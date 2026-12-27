use eframe::wgpu;
use glifo::Glyph;
use parley::{Layout, PositionedLayoutItem};
use vello_gpu::color::{AlphaColor, Srgb};
use vello_gpu::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_gpu::kurbo::{Affine, BezPath, ParamCurve, Point, Rect, Shape, Stroke, Vec2, flatten};
use vello_gpu::peniko::{BlendMode, Extend, Fill, ImageQuality, ImageSampler};
use vello_gpu::{
    ClearSettings, Image, ImageSource, PaintType, RenderOptions, RenderSettings, RenderTarget,
    RenderTargetConfig, Renderer, ResetOptions, Resources, Scene, TargetInit, TextureBindings,
    TextureId, TextureRegion,
};

use crate::geometry::decorations;

use super::gpu::{Gpu, GpuError};
use super::shaders::{Lens, Placed, Shaders};

pub type Color = AlphaColor<Srgb>;

const BACKDROP: TextureId = TextureId(0);
/// Ids from here up last until the next frame.
const LENT: u64 = 1 << 40;
/// Outlines are simplified until they have at most this many straight pieces.
const MOST_EDGES: usize = 1024;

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
    shaders: Option<Shaders>,
    lent: Vec<TextureId>,
}

/// A drawing put on hold while part of it is drawn separately.
#[derive(Debug)]
pub struct Aside {
    scene: Scene,
    layers: Vec<Layer>,
    target: wgpu::Texture,
    backdrop: Option<wgpu::Texture>,
    started: bool,
    background: Color,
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
            shaders: None,
            lent: Vec::new(),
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
        for id in self.lent.drain(..) {
            self.bindings.remove(id);
        }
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
        let Some(area) = self.look_behind(path, transform)? else {
            return Ok(());
        };
        open(&mut self.scene, &Layer::Clip(path.clone(), transform, rule));
        self.scene.reset_transform();
        self.backdrop_blurred(area, Vec2::ZERO, sigma);
        self.scene.pop_layer();
        Ok(())
    }

    /// Fills `path` with everything drawn so far, seen through glass of that shape.
    pub fn glass(
        &mut self,
        path: &BezPath,
        transform: Affine,
        rule: Fill,
        lens: &Lens,
    ) -> Result<(), GpuError> {
        let Some(area) = self.look_behind(path, transform)? else {
            return Ok(());
        };
        let view = Rect::new(
            0.0,
            0.0,
            f64::from(self.scene.width()),
            f64::from(self.scene.height()),
        );
        let area = area.expand().intersect(view);
        let reach = lens.shift.abs() * 1.35 + 1.0;
        let around = area.inflate(reach, reach).expand().intersect(view);
        let main = self.set_aside(around.width() as u16, around.height() as u16);
        self.backdrop_blurred(around, -around.origin().to_vec2(), lens.frost);
        let behind = self.rejoin(main)?;
        let edges = edges(&(transform * path.clone()));
        let shaders = self.shaders.get_or_insert_with(|| Shaders::new(&self.gpu));
        let seen = shaders.glass(
            &self.gpu,
            Placed {
                texture: &behind,
                origin: around.origin(),
            },
            &edges,
            lens,
            (area.origin(), area.width() as u32, area.height() as u32),
        );
        self.push_clip(path, transform, rule);
        self.picture(&seen, area.origin());
        self.pop();
        Ok(())
    }

    /// Starts drawing on a separate, see-through image, leaving the current one as it is.
    pub fn set_aside(&mut self, width: u16, height: u16) -> Aside {
        let (width, height) = (width.max(1), height.max(1));
        Aside {
            scene: std::mem::replace(&mut self.scene, Scene::new(width, height)),
            layers: std::mem::take(&mut self.layers),
            target: std::mem::replace(
                &mut self.target,
                self.gpu.texture(width.into(), height.into()),
            ),
            backdrop: self.backdrop.take(),
            started: std::mem::replace(&mut self.started, false),
            background: std::mem::replace(&mut self.background, Color::TRANSPARENT),
        }
    }

    /// Finishes the separate image and returns to the one put on hold, even when that fails.
    pub fn rejoin(&mut self, main: Aside) -> Result<wgpu::Texture, GpuError> {
        let finished = self.finish();
        self.scene = main.scene;
        self.layers = main.layers;
        self.backdrop = main.backdrop;
        self.started = main.started;
        self.background = main.background;
        let drawn = std::mem::replace(&mut self.target, main.target);
        // The separate image may have had a backdrop of its own.
        if let Some(backdrop) = &self.backdrop {
            self.bindings.insert(
                BACKDROP,
                backdrop.create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
        finished.map(|()| drawn)
    }

    /// Scatters the pixels of a layer whose own coordinates `transform` maps to the canvas.
    pub fn roughen(
        &mut self,
        layer: &wgpu::Texture,
        origin: Point,
        transform: Affine,
        grain: (f64, f64),
    ) -> wgpu::Texture {
        let shaders = self.shaders.get_or_insert_with(|| Shaders::new(&self.gpu));
        let layer = Placed {
            texture: layer,
            origin,
        };
        shaders.roughen(&self.gpu, layer, transform, grain)
    }

    /// Draws a texture pixel for pixel, with its top left at `origin`.
    pub fn picture(&mut self, texture: &wgpu::Texture, origin: Point) {
        let id = TextureId(LENT + self.lent.len() as u64);
        self.lent.push(id);
        self.bind(id, texture);
        let size = (f64::from(texture.width()), f64::from(texture.height()));
        self.scene.reset_transform();
        self.scene.set_paint(whole(id));
        self.scene
            .set_paint_transform(Affine::translate(origin.to_vec2()));
        self.scene.fill_rect(&Rect::from_origin_size(origin, size));
        self.scene.reset_paint_transform();
    }

    /// Sends what is drawn so far to the backdrop. Returns the part of the canvas `path` covers.
    fn look_behind(&mut self, path: &BezPath, transform: Affine) -> Result<Option<Rect>, GpuError> {
        // Content inside a filter lives in its own buffer, so there is nothing behind it to see.
        if self.layers.iter().any(|l| matches!(l, Layer::Filter(..))) {
            return Ok(None);
        }
        let (width, height) = (
            f64::from(self.scene.width()),
            f64::from(self.scene.height()),
        );
        let view = Rect::new(0.0, 0.0, width, height);
        let area = (transform * path.clone()).bounding_box().intersect(view);
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return Ok(None);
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
        Ok(Some(area))
    }

    /// Draws `area` of the backdrop, blurred and moved by `shift`.
    fn backdrop_blurred(&mut self, area: Rect, shift: Vec2, sigma: f32) {
        if sigma > 0.0 {
            self.scene.push_filter_layer(blur(sigma));
        }
        self.scene.set_paint(whole(BACKDROP));
        self.scene.set_paint_transform(Affine::translate(shift));
        // Reaching past the edge repeats border pixels, so the blur doesn't fade there.
        let reach = f64::from(sigma) * 3.0 + 1.0;
        self.scene.fill_rect(&(area.inflate(reach, reach) + shift));
        self.scene.reset_paint_transform();
        if sigma > 0.0 {
            self.scene.pop_layer();
        }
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

/// Paints with a whole texture, repeating its border beyond it.
fn whole(id: TextureId) -> Image {
    Image {
        image: ImageSource::external_texture(id, TextureRegion::Full, true),
        sampler: ImageSampler {
            x_extend: Extend::Pad,
            y_extend: Extend::Pad,
            quality: ImageQuality::Low,
            alpha: 1.0,
        },
    }
}

/// The straight pieces of an outline.
fn edges(path: &BezPath) -> Vec<[f32; 4]> {
    let mut tolerance = 0.1;
    loop {
        let mut flat = BezPath::new();
        flatten(path, tolerance, |element| flat.push(element));
        let edges: Vec<[f32; 4]> = flat
            .segments()
            .map(|piece| {
                let (a, b) = (piece.start(), piece.end());
                [a.x, a.y, b.x, b.y].map(|v| v as f32)
            })
            .collect();
        if edges.len() <= MOST_EDGES || tolerance > 50.0 {
            return if edges.is_empty() {
                vec![[0.0; 4]]
            } else {
                edges
            };
        }
        tolerance *= 2.0;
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
