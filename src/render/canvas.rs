use eframe::wgpu;
use glifo::Glyph;
use parley::{Layout, PositionedLayoutItem};
use vello_gpu::color::{AlphaColor, Srgb};
use vello_gpu::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_gpu::kurbo::{Affine, BezPath, Rect, Shape, Stroke};
use vello_gpu::peniko::{BlendMode, Extend, Fill, ImageQuality, ImageSampler};
use vello_gpu::{
    ClearSettings, Image, ImageSource, PaintType, RenderOptions, RenderSettings, RenderTarget,
    RenderTargetConfig, Renderer, ResetOptions, Resources, Scene, TargetInit, TextureBindings,
    TextureId, TextureRegion,
};

use crate::geometry::decorations;

use super::gpu::{Gpu, GpuError};

pub type Color = AlphaColor<Srgb>;

const BACKDROP: TextureId = TextureId(0);

#[derive(Clone, Debug)]
enum Layer {
    Clip(BezPath, Affine, Fill),
    Blend(BlendMode, f32),
    Filter(Filter, Affine),
}

/// Draws vector content into a texture, splitting into passes wherever a background blur
/// needs the pixels underneath it.
#[derive(Debug)]
pub struct Canvas {
    gpu: Gpu,
    renderer: Renderer,
    resources: Resources,
    bindings: TextureBindings,
    scene: Scene,
    layers: Vec<Layer>,
    target: wgpu::Texture,
    backdrop: Option<wgpu::Texture>,
    started: bool,
    background: Color,
    /// Reuses drawn letters: several times faster, but they snap to whole pixels vertically.
    pub quick_text: bool,
}

impl Canvas {
    pub fn new(gpu: Gpu, width: u16, height: u16) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        let (renderer, resources) = Renderer::new_with(
            &gpu.device,
            &gpu.queue,
            &RenderTargetConfig {
                format: wgpu::TextureFormat::Rgba8Unorm,
                width,
                height,
            },
            RenderSettings::default(),
        );
        let target = gpu.texture(width.into(), height.into());
        Self {
            renderer,
            resources,
            bindings: TextureBindings::new(),
            scene: Scene::new(width, height),
            layers: Vec::new(),
            target,
            backdrop: None,
            started: false,
            background: Color::TRANSPARENT,
            quick_text: false,
            gpu,
        }
    }

    pub const fn target(&self) -> &wgpu::Texture {
        &self.target
    }

    pub const fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Starts a new image. Returns true when the target texture was replaced.
    pub fn begin(&mut self, width: u16, height: u16, background: Color) -> bool {
        let (width, height) = (width.max(1), height.max(1));
        let resized =
            self.target.width() != u32::from(width) || self.target.height() != u32::from(height);
        if resized {
            self.target = self.gpu.texture(width.into(), height.into());
            self.backdrop = None;
            self.scene.reset_with(ResetOptions {
                size: Some((width, height)),
                ..Default::default()
            });
        } else {
            self.scene.reset();
        }
        self.layers.clear();
        self.started = false;
        self.background = background;
        resized
    }

    pub fn fill(&mut self, path: &BezPath, transform: Affine, paint: impl Into<PaintType>) {
        self.fill_with(path, transform, paint, Affine::IDENTITY, Fill::NonZero);
    }

    pub fn fill_with(
        &mut self,
        path: &BezPath,
        transform: Affine,
        paint: impl Into<PaintType>,
        paint_transform: Affine,
        rule: Fill,
    ) {
        self.scene.set_transform(transform);
        self.scene.set_paint(paint);
        self.scene.set_paint_transform(paint_transform);
        self.scene.set_fill_rule(rule);
        self.scene.fill_path(path);
        self.scene.reset_paint_transform();
        self.scene.set_fill_rule(Fill::NonZero);
    }

    pub fn stroke(
        &mut self,
        path: &BezPath,
        transform: Affine,
        paint: impl Into<PaintType>,
        stroke: Stroke,
    ) {
        self.scene.set_transform(transform);
        self.scene.set_paint(paint);
        self.scene.set_stroke(stroke);
        self.scene.stroke_path(path);
    }

    /// A soft-edged rounded box, much cheaper than blurring a layer. With `hollow`, everything in
    /// `within` except the box is painted instead.
    pub fn soft_box(
        &mut self,
        within: &BezPath,
        transform: Affine,
        (area, radius): (Rect, f32),
        sigma: f32,
        color: Color,
        hollow: bool,
    ) {
        self.scene.set_transform(transform);
        self.scene.set_paint(color);
        self.scene
            .fill_blurred_rounded_rect_in(within, &area, radius, sigma, hollow);
    }

    pub fn text(&mut self, layout: &Layout<()>, transform: Affine, paint: &PaintType) {
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyphs) = item else {
                    continue;
                };
                self.scene.set_transform(transform);
                self.scene.set_paint(paint.clone());
                let run = glyphs.run();
                let coords: Vec<i16> = run
                    .normalized_coords()
                    .iter()
                    .map(|c| c.to_bits())
                    .collect();
                let mut builder = self
                    .scene
                    .glyph_run(&mut self.resources, run.font())
                    .font_size(run.font_size())
                    .hint(false)
                    .atlas_cache(self.quick_text)
                    .normalized_coords(&coords);
                if let Some(angle) = run.synthesis().skew() {
                    let slant = f64::from(angle).to_radians().tan();
                    builder = builder.glyph_transform(Affine::skew(-slant, 0.0));
                }
                // Glyphs the font can't draw are left blank, like everywhere else.
                let _ = builder.fill_glyphs(glyphs.positioned_glyphs().map(|glyph| Glyph {
                    id: glyph.id,
                    x: glyph.x,
                    y: glyph.y,
                }));
                for bar in decorations(&glyphs) {
                    self.scene.fill_rect(&bar);
                }
            }
        }
    }

    /// Makes a texture available to image paints under `id`.
    pub fn bind(&mut self, id: TextureId, texture: &wgpu::Texture) {
        self.bindings.insert(
            id,
            texture.create_view(&wgpu::TextureViewDescriptor::default()),
        );
    }

    pub fn unbind(&mut self, id: TextureId) {
        self.bindings.remove(id);
    }

    pub fn push_clip(&mut self, path: &BezPath, transform: Affine, rule: Fill) {
        self.push(Layer::Clip(path.clone(), transform, rule));
    }

    pub fn push_blend(&mut self, mode: BlendMode, opacity: f32) {
        self.push(Layer::Blend(mode, opacity));
    }

    pub fn push_blur(&mut self, sigma: f32, transform: Affine) {
        self.push(Layer::Filter(blur(sigma), transform));
    }

    /// Everything drawn until the matching `pop` appears only as its shadow.
    pub fn push_shadow(&mut self, offset: (f32, f32), sigma: f32, color: Color, scale: Affine) {
        let filter = Filter::from_primitive(FilterPrimitive::DropShadowOnly {
            dx: offset.0,
            dy: offset.1,
            std_deviation: sigma,
            color,
            edge_mode: EdgeMode::None,
        });
        self.push(Layer::Filter(filter, scale));
    }

    pub fn pop(&mut self) {
        if self.layers.pop().is_some() {
            self.scene.pop_layer();
        }
    }

    fn push(&mut self, layer: Layer) {
        open(&mut self.scene, &layer);
        self.layers.push(layer);
    }

    /// Fills `path` with a blurred copy of everything drawn so far.
    pub fn blur_behind(
        &mut self,
        path: &BezPath,
        transform: Affine,
        rule: Fill,
        sigma: f32,
    ) -> Result<(), GpuError> {
        // Content inside a filter lives in its own buffer, so there is nothing behind it to blur.
        if self.layers.iter().any(|l| matches!(l, Layer::Filter(..))) {
            return Ok(());
        }
        let (width, height) = (
            f64::from(self.scene.width()),
            f64::from(self.scene.height()),
        );
        let view = Rect::new(0.0, 0.0, width, height);
        let area = (transform * path.clone()).bounding_box().intersect(view);
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return Ok(());
        }
        for _ in &self.layers {
            self.scene.pop_layer();
        }
        self.flush()?;
        self.copy_backdrop();
        self.scene.reset();
        for layer in &self.layers {
            open(&mut self.scene, layer);
        }
        open(&mut self.scene, &Layer::Clip(path.clone(), transform, rule));
        self.scene.reset_transform();
        self.scene.push_filter_layer(blur(sigma));
        self.scene.set_paint(Image {
            image: ImageSource::external_texture(BACKDROP, TextureRegion::Full, true),
            sampler: ImageSampler {
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        });
        // Reaching past the edge repeats border pixels, so the blur doesn't fade there.
        let reach = f64::from(sigma) * 3.0 + 1.0;
        self.scene.fill_rect(&area.inflate(reach, reach));
        self.scene.pop_layer();
        self.scene.pop_layer();
        Ok(())
    }

    /// Draws whatever is pending into the target.
    pub fn finish(&mut self) -> Result<(), GpuError> {
        while !self.layers.is_empty() {
            self.pop();
        }
        self.flush()
    }

    fn copy_backdrop(&mut self) {
        let size = self.target.size();
        let backdrop = self
            .backdrop
            .get_or_insert_with(|| self.gpu.texture(size.width, size.height));
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_texture(
            self.target.as_image_copy(),
            backdrop.as_image_copy(),
            size,
        );
        self.gpu.queue.submit([encoder.finish()]);
        self.bindings.insert(
            BACKDROP,
            backdrop.create_view(&wgpu::TextureViewDescriptor::default()),
        );
    }

    fn flush(&mut self) -> Result<(), GpuError> {
        let mut options = RenderOptions::default();
        options.target_init = if self.started {
            TargetInit::SrcOver
        } else {
            TargetInit::Clear(ClearSettings::Viewport {
                color: self.background,
            })
        };
        // One submission per pass: the renderer uploads through the queue, so passes sharing an
        // encoder would all see the last pass's data.
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.renderer
            .render(
                &self.scene,
                &mut self.resources,
                &mut encoder,
                RenderTarget {
                    view: &self
                        .target
                        .create_view(&wgpu::TextureViewDescriptor::default()),
                    depth_view: None,
                },
                &self.bindings,
                options,
            )
            .map_err(|e| GpuError(format!("drawing failed: {e}")))?;
        self.gpu.queue.submit([encoder.finish()]);
        self.started = true;
        Ok(())
    }
}

fn blur(sigma: f32) -> Filter {
    Filter::from_primitive(FilterPrimitive::gaussian_blur(sigma, EdgeMode::None))
}

fn open(scene: &mut Scene, layer: &Layer) {
    match layer {
        Layer::Clip(path, transform, rule) => {
            scene.set_transform(*transform);
            scene.set_fill_rule(*rule);
            scene.push_clip_layer(path);
            scene.set_fill_rule(Fill::NonZero);
        }
        Layer::Blend(mode, opacity) => {
            scene.push_layer(None, Some(*mode), Some(*opacity), None, None);
        }
        Layer::Filter(filter, transform) => {
            scene.set_transform(*transform);
            scene.push_filter_layer(filter.clone());
        }
    }
}
