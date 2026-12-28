use eframe::wgpu;
use glifo::Glyph;
use vello_gpu::color::{AlphaColor, Srgb};
use vello_gpu::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_gpu::kurbo::{
    Affine, BezPath, ParamCurve, PathEl, Point, Rect, Shape, Stroke, Vec2, flatten,
};
use vello_gpu::peniko::{BlendMode, Extend, Fill, ImageQuality, ImageSampler};
use vello_gpu::{
    ClearSettings, Image, ImageSource, PaintType, RenderOptions, RenderSettings, RenderTarget,
    RenderTargetConfig, Renderer, ResetOptions, Resources, Scene, TargetInit, TextureBindings,
    TextureId, TextureRegion,
};

use crate::layout::text::Shaped;

use super::gpu::{DEEP, Gpu, GpuError};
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
    draft: wgpu::Texture,
    backdrop: Option<wgpu::Texture>,
    /// Trades places with `draft` when the picture moves.
    spare: Option<wgpu::Texture>,
    started: bool,
    /// The finished picture in 8 bits.
    target: wgpu::Texture,
    background: Color,
    /// Reuses drawn letters: several times faster, but they snap to whole pixels vertically.
    pub quick_text: bool,
    shaders: Shaders,
    lent: Vec<TextureId>,
}

/// A finished picture, put away so the canvas can draw something else in between.
#[derive(Debug)]
pub struct Kept {
    draft: wgpu::Texture,
    target: wgpu::Texture,
    background: Color,
}

/// A drawing put on hold while part of it is drawn separately.
#[derive(Debug)]
pub struct Aside {
    scene: Scene,
    layers: Vec<Layer>,
    draft: wgpu::Texture,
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
                format: DEEP,
                width,
                height,
            },
            RenderSettings::default(),
        );
        let draft = gpu.deep_texture(width.into(), height.into());
        let target = gpu.texture(width.into(), height.into());
        Self {
            target,
            renderer,
            resources,
            bindings: TextureBindings::new(),
            scene: Scene::new(width, height),
            layers: Vec::new(),
            draft,
            backdrop: None,
            spare: None,
            started: false,
            background: Color::TRANSPARENT,
            quick_text: false,
            shaders: Shaders::new(&gpu),
            lent: Vec::new(),
            gpu,
        }
    }

    /// The picture as of the last `finish`.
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
            self.draft.width() != u32::from(width) || self.draft.height() != u32::from(height);
        if resized {
            self.draft = self.gpu.deep_texture(width.into(), height.into());
            self.target = self.gpu.texture(width.into(), height.into());
            self.resize_scene();
        }
        self.clean();
        self.started = false;
        self.background = background;
        resized
    }

    fn resize_scene(&mut self) {
        self.backdrop = None;
        self.spare = None;
        self.scene.reset_with(ResetOptions {
            size: Some((self.draft.width() as u16, self.draft.height() as u16)),
            ..Default::default()
        });
    }

    fn clean(&mut self) {
        self.scene.reset();
        self.layers.clear();
        for id in self.lent.drain(..) {
            self.bindings.remove(id);
        }
    }

    /// Starts from the last finished picture, moved by whole pixels. What that uncovers still
    /// has to be drawn, see [`Canvas::renew`].
    pub fn resume(&mut self, across: i32, down: i32) {
        self.clean();
        self.started = true;
        if (across, down) == (0, 0) {
            return;
        }
        let size = self.draft.size();
        let spare = self
            .spare
            .take()
            .unwrap_or_else(|| self.gpu.deep_texture(size.width, size.height));
        let place = |x: i32, y: i32| wgpu::Origin3d {
            x: x.max(0).unsigned_abs(),
            y: y.max(0).unsigned_abs(),
            z: 0,
        };
        let part = wgpu::Extent3d {
            width: size.width.saturating_sub(across.unsigned_abs()),
            height: size.height.saturating_sub(down.unsigned_abs()),
            depth_or_array_layers: 1,
        };
        if part.width > 0 && part.height > 0 {
            let mut encoder = self
                .gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    origin: place(-across, -down),
                    ..self.draft.as_image_copy()
                },
                wgpu::TexelCopyTextureInfo {
                    origin: place(across, down),
                    ..spare.as_image_copy()
                },
                part,
            );
            self.gpu.queue.submit([encoder.finish()]);
        }
        self.spare = Some(std::mem::replace(&mut self.draft, spare));
    }

    /// Wipes a part of the canvas and keeps what is drawn until the matching `pop` inside it.
    pub fn renew(&mut self, area: Rect) {
        self.scene.reset_transform();
        self.scene.set_paint(self.background);
        self.scene.fill_rect(&area);
        self.push_clip(&area.to_path(0.1), Affine::IDENTITY, Fill::NonZero);
    }

    /// Puts the picture away. What comes next gets textures of its own, whatever its size.
    pub fn keep(&mut self) -> Kept {
        let kept = Kept {
            draft: std::mem::replace(&mut self.draft, self.gpu.deep_texture(1, 1)),
            target: std::mem::replace(&mut self.target, self.gpu.texture(1, 1)),
            background: self.background,
        };
        self.resize_scene();
        kept
    }

    pub fn restore(&mut self, kept: Kept) {
        self.draft = kept.draft;
        self.target = kept.target;
        self.background = kept.background;
        self.clean();
        self.resize_scene();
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
        // The renderer's edge is a square root of two steeper than a real blur of that sigma.
        let wide = sigma * std::f32::consts::SQRT_2;
        self.scene
            .fill_blurred_rounded_rect_in(within, &area, radius, wide, hollow);
    }

    /// Draws the letters that can show inside `view`, which is in canvas pixels.
    pub fn text(&mut self, text: &Shaped, transform: Affine, paint: &PaintType, view: Rect) {
        let seen = transform.inverse().transform_rect_bbox(view);
        for run in text.runs() {
            // Letters can reach well past their own advance and line.
            let margin = f64::from(run.size) * 3.0;
            let seen = seen.inflate(margin, margin);
            if !run.area.inflate(0.01, 0.01).overlaps(seen) {
                continue;
            }
            self.scene.set_transform(transform);
            self.scene.set_paint(paint.clone());
            let mut builder = self
                .scene
                .glyph_run(&mut self.resources, &run.font)
                .font_size(run.size)
                .hint(false)
                .atlas_cache(self.quick_text)
                .normalized_coords(&run.coords);
            if let Some(slant) = run.slant {
                builder = builder.glyph_transform(Affine::skew(-slant, 0.0));
            }
            let (from, to) = (seen.x0 as f32, seen.x1 as f32);
            let letters = run
                .letters
                .iter()
                .filter(|letter| letter.x <= to && letter.x + letter.advance >= from)
                .map(|letter| Glyph {
                    id: letter.id,
                    x: letter.x,
                    y: letter.y,
                });
            // Glyphs the font can't draw are left blank, like everywhere else.
            let _ = builder.fill_glyphs(letters);
            for bar in &run.bars {
                self.scene.fill_rect(bar);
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
        let Some(layer) = self.layers.pop() else {
            return;
        };
        close(&mut self.scene, &layer);
        if matches!(layer, Layer::Filter(..)) {
            let clips = clips(&self.layers);
            for _ in &clips {
                self.scene.pop_layer();
            }
            for clip in clips {
                open(&mut self.scene, clip);
            }
        }
    }

    fn push(&mut self, layer: Layer) {
        if matches!(layer, Layer::Filter(..)) {
            // Plain clips would cut the shape before it is blurred, instead of the result.
            let clips = clips(&self.layers);
            for _ in &clips {
                self.scene.pop_clip();
            }
            for clip in clips {
                if let Layer::Clip(path, transform, rule) = clip {
                    self.scene.set_transform(*transform);
                    self.scene.set_fill_rule(*rule);
                    self.scene.push_clip_layer(path);
                    self.scene.set_fill_rule(Fill::NonZero);
                }
            }
        }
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
        let backdrop = self.backdrop.clone();
        self.push_clip(path, transform, rule);
        self.backdrop_blurred(backdrop, area, Vec2::ZERO, sigma);
        self.pop();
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
        let backdrop = self.backdrop.clone();
        let main = self.set_aside(around.width() as u16, around.height() as u16);
        self.backdrop_blurred(backdrop, around, -around.origin().to_vec2(), lens.frost);
        let behind = self.rejoin(main)?;
        let edges = edges(&(transform * path.clone()));
        let seen = self.shaders.glass(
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
        self.picture(&seen, area.origin(), 1.0);
        self.pop();
        Ok(())
    }

    /// Starts drawing on a separate, see-through image, leaving the current one as it is.
    pub fn set_aside(&mut self, width: u16, height: u16) -> Aside {
        let (width, height) = (width.max(1), height.max(1));
        Aside {
            scene: std::mem::replace(&mut self.scene, Scene::new(width, height)),
            layers: std::mem::take(&mut self.layers),
            draft: std::mem::replace(
                &mut self.draft,
                self.gpu.deep_texture(width.into(), height.into()),
            ),
            backdrop: self.backdrop.take(),
            started: std::mem::replace(&mut self.started, false),
            background: std::mem::replace(&mut self.background, Color::TRANSPARENT),
        }
    }

    /// Finishes the separate image and returns to the one put on hold, even when that fails.
    pub fn rejoin(&mut self, main: Aside) -> Result<wgpu::Texture, GpuError> {
        let finished = self.close();
        self.scene = main.scene;
        self.layers = main.layers;
        self.backdrop = main.backdrop;
        self.started = main.started;
        self.background = main.background;
        let drawn = std::mem::replace(&mut self.draft, main.draft);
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
        let layer = Placed {
            texture: layer,
            origin,
        };
        self.shaders.roughen(&self.gpu, layer, transform, grain)
    }

    /// Blurs a texture, see `Shaders::blur`.
    pub fn soften(
        &self,
        texture: &wgpu::Texture,
        sigma: f64,
        color: Option<Color>,
    ) -> wgpu::Texture {
        self.shaders.blur(&self.gpu, texture, sigma, color)
    }

    /// Draws a texture enlarged `scale` times, with its top left at `origin`.
    pub fn picture(&mut self, texture: &wgpu::Texture, origin: Point, scale: f64) {
        let id = TextureId(LENT + self.lent.len() as u64);
        self.lent.push(id);
        self.bind(id, texture);
        let size = (
            f64::from(texture.width()) * scale,
            f64::from(texture.height()) * scale,
        );
        self.scene.reset_transform();
        let mut paint = whole(id);
        if scale > 1.0 {
            paint.sampler.quality = ImageQuality::Medium;
        }
        self.scene.set_paint(paint);
        self.scene
            .set_paint_transform(Affine::translate(origin.to_vec2()) * Affine::scale(scale));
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
        for layer in self.layers.iter().rev() {
            close(&mut self.scene, layer);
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
    fn backdrop_blurred(
        &mut self,
        backdrop: Option<wgpu::Texture>,
        area: Rect,
        shift: Vec2,
        sigma: f32,
    ) {
        if let Some(mut small) = backdrop
            && let Some(shrink) = shrink(f64::from(sigma))
        {
            let margin = f64::from(sigma) * 3.0 + shrink;
            let around = area.inflate(margin, margin).expand();
            let mut size = (around.width(), around.height());
            let mut origin = around.origin();
            for _ in 0..shrink.log2() as u32 {
                size = ((size.0 / 2.0).ceil(), (size.1 / 2.0).ceil());
                let whole = (size.0 as u32, size.1 as u32);
                small = self.shaders.halve(&self.gpu, &small, origin, whole);
                origin = Point::ZERO;
            }
            let soft = self.soften(&small, f64::from(sigma) / shrink, None);
            self.picture(&soft, around.origin() + shift, shrink);
            return;
        }
        if sigma > 0.0 {
            self.push_blur(sigma, Affine::IDENTITY);
        }
        self.scene.reset_transform();
        self.scene.set_paint(whole(BACKDROP));
        self.scene.set_paint_transform(Affine::translate(shift));
        // Reaching past the edge repeats border pixels, so the blur doesn't fade there.
        let reach = f64::from(sigma) * 3.0 + 1.0;
        self.scene.fill_rect(&(area.inflate(reach, reach) + shift));
        self.scene.reset_paint_transform();
        if sigma > 0.0 {
            self.pop();
        }
    }

    /// Draws whatever is pending and readies `target`.
    pub fn finish(&mut self) -> Result<(), GpuError> {
        self.close()?;
        self.shaders.settle(&self.gpu, &self.draft, &self.target);
        Ok(())
    }

    fn close(&mut self) -> Result<(), GpuError> {
        while !self.layers.is_empty() {
            self.pop();
        }
        self.flush()
    }

    fn copy_backdrop(&mut self) {
        let size = self.draft.size();
        let backdrop = self
            .backdrop
            .get_or_insert_with(|| self.gpu.deep_texture(size.width, size.height));
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_texture(self.draft.as_image_copy(), backdrop.as_image_copy(), size);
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
                        .draft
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

/// How many times smaller a wide blur is worked out, or nothing when the built-in one is fine.
pub fn shrink(sigma: f64) -> Option<f64> {
    (sigma >= 8.0).then(|| (sigma / 4.0).log2().floor().exp2())
}

/// The clips in force for what is drawn next, outermost first.
fn clips(layers: &[Layer]) -> Vec<&Layer> {
    let start = layers
        .iter()
        .rposition(|layer| matches!(layer, Layer::Filter(..)))
        .map_or(0, |filter| filter + 1);
    layers[start..]
        .iter()
        .filter(|layer| matches!(layer, Layer::Clip(..)))
        .collect()
}

fn close(scene: &mut Scene, layer: &Layer) {
    if matches!(layer, Layer::Clip(..)) {
        scene.pop_clip();
    } else {
        scene.pop_layer();
    }
}

/// The box an outline is, when it is nothing more than an upright one.
fn plain_box(path: &BezPath) -> Option<Rect> {
    let [
        PathEl::MoveTo(a),
        PathEl::LineTo(b),
        PathEl::LineTo(c),
        PathEl::LineTo(d),
        PathEl::ClosePath,
    ] = path.elements()
    else {
        return None;
    };
    let corners = [Point::new(c.x, a.y), Point::new(a.x, c.y)];
    (corners == [*b, *d] || corners == [*d, *b]).then(|| Rect::from_points(*a, *c))
}

fn open(scene: &mut Scene, layer: &Layer) {
    match layer {
        Layer::Clip(path, transform, rule) => {
            scene.set_transform(*transform);
            // Letters under anything but a plain box go through a much slower route.
            if let Some(area) = plain_box(path) {
                scene.push_clip_rect(&area);
                return;
            }
            scene.set_fill_rule(*rule);
            // Unlike a clip layer, this doesn't squeeze what it holds through 8 bits.
            scene.push_clip_path(path);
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
