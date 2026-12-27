use eframe::wgpu;
use vello_gpu::color::{AlphaColor, Srgb};
use vello_gpu::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_gpu::kurbo::{Affine, BezPath, Rect, Shape, Stroke};
use vello_gpu::peniko::{BlendMode, Extend, Fill, ImageQuality, ImageSampler};
use vello_gpu::{
    ClearSettings, Image, ImageSource, PaintType, RenderOptions, RenderSettings, RenderTarget,
    RenderTargetConfig, Renderer, ResetOptions, Resources, Scene, TargetInit, TextureBindings,
    TextureId, TextureRegion,
};

use super::gpu::{Gpu, GpuError};

pub type Color = AlphaColor<Srgb>;

const BACKDROP: TextureId = TextureId(0);

#[derive(Clone, Debug)]
enum Layer {
    Clip(BezPath, Affine),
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

    pub fn push_clip(&mut self, path: &BezPath, transform: Affine) {
        self.push(Layer::Clip(path.clone(), transform));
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
        self.scene.set_transform(transform);
        self.scene.push_clip_layer(path);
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
        Layer::Clip(path, transform) => {
            scene.set_transform(*transform);
            scene.push_clip_layer(path);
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
