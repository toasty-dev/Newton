use std::collections::{HashMap, HashSet};

use image::imageops::FilterType;
use vello_gpu::kurbo::{Affine, BezPath, Cap, Join, Point, Rect, Shape, Stroke as Pen, Vec2};
use vello_gpu::peniko::{
    BlendMode, ColorStop, Compose, Extend, Fill, Gradient, ImageQuality, ImageSampler, Mix,
};
use vello_gpu::{Image, ImageSource, PaintType, TextureId, TextureRegion};

use super::canvas::{Canvas, Color as Ink, shrink};
use super::damage::body;
use super::gpu::{Gpu, GpuError};
use super::shaders::Lens;
use crate::document::{
    Color, Document, Effect, Grain, ImageFit, Kind, Node, NodeId, Noise, Paint, Shadow, Stop,
    Stroke, StrokeAlign, StrokeCap, StrokeJoin, Texture, local,
};
use crate::geometry::{Silhouette, box_path, corner_radii, overhang, silhouette, text_layout};
use crate::layout::text::TextEngine;

/// An image scaled down by a power of two, so shrunk photos stay smooth.
type ImageKey = (String, u32);

/// Draws documents. One painter serves the editor, the player, exports and agents alike.
#[derive(Debug)]
pub struct Painter {
    pub canvas: Canvas,
    images: HashMap<ImageKey, (TextureId, u32, u32)>,
    used: HashSet<ImageKey>,
    next_texture: u64,
    /// How many images the last whole picture needed.
    needed: usize,
}

struct Pass<'a> {
    document: &'a Document,
    text: &'a mut TextEngine,
    view: Rect,
    /// Drawing only for its shape, as the source of a shadow.
    shadow: bool,
}

impl Pass<'_> {
    /// Draws with more in view, for what ends up that far from where it is drawn.
    fn widened<T>(&mut self, by: f64, draw: impl FnOnce(&mut Self) -> T) -> T {
        let view = self.view;
        self.view = view.inflate(by, by);
        let drawn = draw(self);
        self.view = view;
        drawn
    }
}

struct Form {
    outline: Silhouette,
    rule: Fill,
}

impl Painter {
    pub fn new(gpu: Gpu) -> Self {
        Self {
            canvas: Canvas::new(gpu, 64, 64),
            images: HashMap::new(),
            used: HashSet::new(),
            next_texture: 1,
            needed: 0,
        }
    }

    pub fn begin(&mut self, width: u16, height: u16, background: Ink) {
        self.used.clear();
        self.canvas.begin(width, height, background);
    }

    /// Draws one node and its contents. `parent` maps its parent's coordinates to pixels.
    pub fn draw(
        &mut self,
        document: &Document,
        text: &mut TextEngine,
        id: NodeId,
        parent: Affine,
    ) -> Result<(), GpuError> {
        let target = self.canvas.target();
        let size = (f64::from(target.width()), f64::from(target.height()));
        self.draw_within(
            document,
            text,
            id,
            parent,
            Rect::new(0.0, 0.0, size.0, size.1),
        )
    }

    /// Like [`Painter::draw`], leaving out what can't show inside `view`.
    pub fn draw_within(
        &mut self,
        document: &Document,
        text: &mut TextEngine,
        id: NodeId,
        parent: Affine,
        view: Rect,
    ) -> Result<(), GpuError> {
        let mut pass = Pass {
            document,
            text,
            view,
            shadow: false,
        };
        self.node(&mut pass, id, parent)
    }

    pub fn finish(&mut self) -> Result<(), GpuError> {
        self.canvas.finish()?;
        let stale: Vec<ImageKey> = self
            .images
            .keys()
            .filter(|key| !self.used.contains(*key))
            .cloned()
            .collect();
        // Keep a few around, so scrolling an image out and back doesn't reload it.
        if stale.len() > 32 {
            for key in stale {
                if let Some((id, ..)) = self.images.remove(&key) {
                    self.canvas.unbind(id);
                }
            }
        }
        self.needed = self.used.len();
        Ok(())
    }

    /// Finishes a picture that was only partly drawn again, so nothing is known to be unused.
    pub fn finish_part(&mut self) -> Result<(), GpuError> {
        self.canvas.finish()
    }

    /// Whether partial pictures have piled up images that a whole one would let go of.
    pub fn is_crowded(&self) -> bool {
        self.images.len() > self.needed + 64
    }

    /// Renders some nodes to straight-alpha RGBA, cropped to them or to a page.
    pub fn snapshot(
        &mut self,
        document: &Document,
        text: &mut TextEngine,
        ids: &[NodeId],
        scale: f64,
    ) -> Result<image::RgbaImage, GpuError> {
        const LARGEST: f64 = 8192.0;
        let nothing = || GpuError("there is nothing to draw".to_owned());
        let page = ids
            .first()
            .and_then(|id| document.node(*id))
            .filter(|node| node.kind == Kind::Page);
        let roots = page.map_or_else(|| ids.to_vec(), |page| page.children.clone());
        let mut area = document.bounds_of(&roots).ok_or_else(nothing)?;
        for id in &roots {
            if let Some(node) = document.node(*id) {
                area = area.union(reach(document, node, document.bounds(*id).unwrap_or(area)));
            }
        }
        if page.is_some() {
            area = area.inflate(40.0, 40.0);
        }
        let scale = scale
            .min(LARGEST / area.width().max(1.0))
            .min(LARGEST / area.height().max(1.0));
        let size = (
            (area.width() * scale).ceil().max(1.0),
            (area.height() * scale).ceil().max(1.0),
        );
        let background = page
            .and_then(|page| page.fills.first())
            .and_then(|paint| document.color(paint))
            .map_or(Ink::TRANSPARENT, ink);
        self.canvas.quick_text = false;
        self.begin(size.0 as u16, size.1 as u16, background);
        let view = Affine::scale(scale) * Affine::translate(-area.origin().to_vec2());
        for id in roots {
            let parent = document
                .node(id)
                .and_then(|node| node.parent)
                .map_or(Affine::IDENTITY, |parent| document.world(parent));
            self.draw(document, text, id, view * parent)?;
        }
        self.finish()?;
        let mut pixels = self.canvas.gpu().read(self.canvas.target())?;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let alpha = u32::from(pixel[3]);
            if alpha > 0 && alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        image::RgbaImage::from_raw(size.0 as u32, size.1 as u32, pixels).ok_or_else(nothing)
    }

    fn node(&mut self, pass: &mut Pass, id: NodeId, parent: Affine) -> Result<(), GpuError> {
        let Some(node) = pass.document.node(id) else {
            return Ok(());
        };
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }
        let transform = parent * local(node);
        let area = body(pass.document, node, pass.text);
        let seen = transform
            .transform_rect_bbox(reach(pass.document, node, area))
            .overlaps(pass.view);
        // Contents may stick out, unless clipped.
        if !seen && (node.clip || node.children.is_empty() || node.kind == Kind::Boolean) {
            return Ok(());
        }
        let blur = node.effects.iter().find_map(|effect| match effect {
            Effect::LayerBlur { radius } if *radius > 0.0 => Some(*radius),
            _ => None,
        });
        let wide = blur.and_then(|radius| {
            let sigma = radius / 2.0 * scale_of(transform);
            shrink(sigma).map(|_| sigma)
        });
        let mut layers = 0;
        if node.opacity < 1.0 {
            self.canvas.push_blend(BlendMode::default(), node.opacity);
            layers += 1;
        }
        if let Some(radius) = blur
            && wide.is_none()
        {
            self.canvas.push_blur((radius / 2.0) as f32, transform);
            layers += 1;
        }
        let texture = node.effects.iter().find_map(|effect| match effect {
            Effect::Texture(texture) if texture.radius > 0.0 => Some(*texture),
            _ => None,
        });
        let inside = |own: &mut Self, pass: &mut Pass, transform| match texture {
            Some(texture) => own.rough(pass, node, transform, texture),
            None => own.body(pass, node, transform),
        };
        if let Some(sigma) = wide {
            let area = if node.clip || node.children.is_empty() {
                Self::extent(pass, node, transform)
            } else {
                // Shadows of what it holds can reach anywhere.
                EVERYWHERE
            };
            self.soften(pass, area, sigma, None, |own, pass, to| {
                inside(own, pass, to * transform)
            })?;
        } else {
            let spill = blur.unwrap_or(0.0) * 1.5 * scale_of(transform);
            pass.widened(spill, |pass| inside(self, pass, transform))?;
        }
        for _ in 0..layers {
            self.canvas.pop();
        }
        Ok(())
    }

    /// Draws a node on its own, then puts it back with its pixels scattered.
    fn rough(
        &mut self,
        pass: &mut Pass,
        node: &Node,
        transform: Affine,
        texture: Texture,
    ) -> Result<(), GpuError> {
        let scale = scale_of(transform);
        let limit = self.canvas.gpu().device.limits().max_texture_dimension_2d;
        let room = (f64::from(limit) - pass.view.width().max(pass.view.height())) / 2.0 - 2.0;
        // shortcut: pixels move at most 1000 canvas pixels, raise it if huge zooms need more
        let spread = (texture.radius * scale + 1.0).clamp(0.0, room.clamp(0.0, 1000.0));
        // Pixels just out of view can be scattered into it.
        let area = Self::extent(pass, node, transform)
            .inflate(spread, spread)
            .intersect(pass.view.inflate(spread, spread))
            .expand();
        if area.width() < 1.0 || area.height() < 1.0 {
            return Ok(());
        }
        let main = self
            .canvas
            .set_aside(area.width() as u16, area.height() as u16);
        let view = std::mem::replace(
            &mut pass.view,
            Rect::new(0.0, 0.0, area.width(), area.height()),
        );
        let moved = Affine::translate(-area.origin().to_vec2()) * transform;
        let drawn = self.body(pass, node, moved);
        pass.view = view;
        let layer = self.canvas.rejoin(main)?;
        drawn?;
        let grain = (texture.size, texture.radius.min(spread / scale.max(1e-6)));
        let rough = self.canvas.roughen(&layer, area.origin(), transform, grain);
        if texture.clip {
            let shape = silhouette(pass.document, node.id, pass.text);
            let rule = if shape.even_odd {
                Fill::EvenOdd
            } else {
                Fill::NonZero
            };
            self.canvas.push_clip(&shape.path, transform, rule);
        }
        self.canvas.picture(&rough, area.origin(), 1.0);
        if texture.clip {
            self.canvas.pop();
        }
        Ok(())
    }

    /// The part of the canvas a node and its contents can reach.
    fn extent(pass: &Pass, node: &Node, transform: Affine) -> Rect {
        let own = Rect::new(0.0, 0.0, node.width, node.height);
        let area = transform.transform_rect_bbox(reach(pass.document, node, own));
        let to_page = pass.document.world(node.id);
        match pass.document.bounds(node.id) {
            // Contents may stick out of a node that doesn't clip them.
            Some(all) if !node.clip => {
                area.union((transform * to_page.inverse()).transform_rect_bbox(all))
            }
            _ => area,
        }
    }

    /// Draws something on its own, smaller, then blurs it by `sigma` canvas pixels. `draw` gets
    /// the way from the canvas to that smaller image. `area` includes the blur.
    fn soften(
        &mut self,
        pass: &mut Pass,
        area: Rect,
        sigma: f64,
        color: Option<Ink>,
        draw: impl FnOnce(&mut Self, &mut Pass, Affine) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        let shrink = shrink(sigma).unwrap_or(1.0);
        let margin = sigma * 3.0 + shrink;
        // What is just out of view still blurs into it.
        let area = area.intersect(pass.view.inflate(margin, margin)).expand();
        if area.width() < 1.0 || area.height() < 1.0 {
            return Ok(());
        }
        let size = (area.width() / shrink).ceil();
        let size = (size, (area.height() / shrink).ceil());
        let main = self.canvas.set_aside(size.0 as u16, size.1 as u16);
        let view = std::mem::replace(&mut pass.view, Rect::new(0.0, 0.0, size.0, size.1));
        let to = Affine::scale(1.0 / shrink) * Affine::translate(-area.origin().to_vec2());
        let drawn = draw(self, pass, to);
        pass.view = view;
        let shape = self.canvas.rejoin(main)?;
        drawn?;
        let soft = self.canvas.soften(&shape, sigma / shrink, color);
        self.canvas.picture(&soft, area.origin(), shrink);
        Ok(())
    }

    fn body(&mut self, pass: &mut Pass, node: &Node, transform: Affine) -> Result<(), GpuError> {
        // Outlining every letter is slow, and plain text never looks at it.
        let plain = node.is_block_text()
            && node.stroke.is_none()
            && node.effects.is_empty()
            && node
                .fills
                .iter()
                .all(|paint| matches!(paint, Paint::Solid { .. } | Paint::Saved { .. }));
        let outline = if plain {
            Silhouette::default()
        } else {
            silhouette(pass.document, node.id, pass.text)
        };
        let shape = Form {
            rule: if outline.even_odd {
                Fill::EvenOdd
            } else {
                Fill::NonZero
            },
            outline,
        };
        let filled = !node.fills.is_empty();
        if !pass.shadow {
            for effect in &node.effects {
                if let Effect::DropShadow(shadow) = effect {
                    self.drop_shadow(pass, node, &shape, transform, shadow, filled)?;
                }
            }
            self.behind(node, &shape, transform)?;
        }
        let noises: Vec<Noise> = node
            .effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Noise(noise) if !pass.shadow => Some(*noise),
                _ => None,
            })
            .collect();
        // Without a fill of its own, the grain goes on whatever the node holds.
        let over_all = !filled && !noises.is_empty();
        if over_all {
            self.canvas.push_blend(BlendMode::default(), 1.0);
        }
        for paint in &node.fills {
            self.fill(pass, node, &shape, transform, paint);
        }
        if filled {
            for noise in &noises {
                self.grain(&shape.outline.path, transform, shape.rule, noise);
            }
        }
        if !pass.shadow {
            for effect in &node.effects {
                if let Effect::InnerShadow(shadow) = effect {
                    self.inner_shadow(pass, node, &shape, transform, shadow)?;
                }
            }
        }
        if !node.children.is_empty() && node.kind != Kind::Boolean {
            if node.clip {
                self.canvas
                    .push_clip(&shape.outline.path, transform, shape.rule);
            }
            let view = pass.view;
            if node.clip {
                let shown = shape.outline.path.bounding_box();
                pass.view = view.intersect(transform.transform_rect_bbox(shown).expand());
            }
            let drawn = node
                .children
                .iter()
                .try_for_each(|child| self.node(pass, *child, transform));
            pass.view = view;
            drawn?;
            if node.clip {
                self.canvas.pop();
            }
        }
        if let Some(stroke) = &node.stroke
            && stroke.width > 0.0
        {
            self.stroke(pass, node, &shape, transform, stroke);
        }
        if over_all {
            let everything = transform.inverse().transform_rect_bbox(pass.view);
            for noise in &noises {
                let onto = BlendMode::new(Mix::Normal, Compose::SrcAtop);
                self.canvas.push_blend(onto, 1.0);
                self.grain(&everything.to_path(0.1), transform, Fill::NonZero, noise);
                self.canvas.pop();
            }
            self.canvas.pop();
        }
        Ok(())
    }

    /// Blurs or bends what is already there. Like in Figma, only the first such effect counts.
    fn behind(&mut self, node: &Node, shape: &Form, transform: Affine) -> Result<(), GpuError> {
        let path = &shape.outline.path;
        let scale = scale_of(transform);
        let effect = node.effects.iter().find(|effect| match effect {
            Effect::BackgroundBlur { radius } => *radius > 0.0,
            Effect::Glass(_) => true,
            _ => false,
        });
        match effect {
            Some(Effect::BackgroundBlur { radius }) => {
                let sigma = (radius / 2.0 * scale) as f32;
                self.canvas.blur_behind(path, transform, shape.rule, sigma)
            }
            Some(Effect::Glass(glass)) => {
                let within = |value: f64| value.clamp(0.0, 1.0);
                let depth = glass.depth.max(0.0) * scale;
                let (across, up) = glass.light_angle.to_radians().sin_cos();
                let lens = Lens {
                    depth,
                    shift: depth * within(glass.refraction),
                    dispersion: within(glass.dispersion),
                    light: (across, -up),
                    strength: within(glass.light_intensity),
                    rim: (1.5 * scale).max(1.0),
                    frost: (glass.frost.max(0.0) / 2.0 * scale) as f32,
                };
                self.canvas.glass(path, transform, shape.rule, &lens)
            }
            _ => Ok(()),
        }
    }

    fn grain(&mut self, path: &BezPath, transform: Affine, rule: Fill, noise: &Noise) {
        let size = noise.size.clamp(0.1, 1000.0);
        let cell = size * scale_of(transform);
        let halvings = (1.0 / cell.max(1e-3)).log2().ceil().clamp(0.0, 8.0) as u32;
        let key = (noise_name(noise), halvings);
        let made = self.keep(key, || {
            let mut tile = noise_tile(noise);
            premultiply(&mut tile);
            let specks = NOISE_SIDE >> halvings;
            Some(if halvings == 0 {
                tile
            } else {
                image::imageops::resize(&tile, specks, specks, FilterType::Triangle)
            })
        });
        let Some((texture, width, _)) = made else {
            return;
        };
        let paint = Image {
            image: ImageSource::external_texture(texture, TextureRegion::Full, true),
            sampler: ImageSampler {
                x_extend: Extend::Repeat,
                y_extend: Extend::Repeat,
                // Specks keep their hard edges up close.
                quality: if cell >= 1.0 {
                    ImageQuality::Low
                } else {
                    ImageQuality::Medium
                },
                alpha: 1.0,
            },
        };
        let spread = Affine::scale(size * f64::from(NOISE_SIDE) / f64::from(width));
        self.canvas.fill_with(path, transform, paint, spread, rule);
    }

    fn fill(
        &mut self,
        pass: &mut Pass,
        node: &Node,
        shape: &Form,
        transform: Affine,
        paint: &Paint,
    ) {
        if let Paint::Image {
            asset,
            fit,
            opacity,
        } = paint
        {
            self.image(pass, node, shape, transform, (asset, *fit, *opacity));
            return;
        }
        let paint = brush(pass.document, node, paint);
        if node.is_block_text() {
            let (layout, shift) = text_layout(pass.document, node, pass.text);
            let place = transform * Affine::translate((0.0, shift));
            // Gradients span the box, not the shifted text.
            if shift == 0.0 || matches!(paint, PaintType::Solid(_)) {
                self.canvas.text(&layout, place, &paint, pass.view);
                return;
            }
        }
        self.canvas.fill_with(
            &shape.outline.path,
            transform,
            paint,
            Affine::IDENTITY,
            shape.rule,
        );
    }

    fn image(
        &mut self,
        pass: &Pass,
        node: &Node,
        shape: &Form,
        transform: Affine,
        (asset, fit, opacity): (&str, ImageFit, f32),
    ) {
        let Some(source) = pass.document.assets.get(asset) else {
            return;
        };
        let own = (f64::from(source.width), f64::from(source.height));
        let ratio = (node.width / own.0, node.height / own.1);
        let scale = match fit {
            ImageFit::Fill => (ratio.0.max(ratio.1), ratio.0.max(ratio.1)),
            ImageFit::Fit => (ratio.0.min(ratio.1), ratio.0.min(ratio.1)),
            ImageFit::Stretch => ratio,
            ImageFit::Tile => (1.0, 1.0),
        };
        let shown = scale.0.min(scale.1) * scale_of(transform);
        let halvings = (1.0 / shown.max(1e-3)).log2().floor().clamp(0.0, 8.0) as u32;
        let Some((texture, width, height)) = self.texture(pass.document, asset, halvings) else {
            return;
        };
        let size = (own.0 * scale.0, own.1 * scale.1);
        let at = match fit {
            ImageFit::Tile => Vec2::ZERO,
            _ => Vec2::new((node.width - size.0) / 2.0, (node.height - size.1) / 2.0),
        };
        let place = Affine::translate(at)
            * Affine::scale_non_uniform(size.0 / f64::from(width), size.1 / f64::from(height));
        let extend = if fit == ImageFit::Tile {
            Extend::Repeat
        } else {
            Extend::Pad
        };
        let paint = Image {
            image: ImageSource::external_texture(texture, TextureRegion::Full, true),
            sampler: ImageSampler {
                x_extend: extend,
                y_extend: extend,
                quality: ImageQuality::Medium,
                alpha: opacity.clamp(0.0, 1.0),
            },
        };
        if fit == ImageFit::Fit {
            // The parts the image doesn't reach stay empty.
            let area = Rect::from_origin_size(at.to_point(), size).to_path(0.1);
            self.canvas
                .push_clip(&shape.outline.path, transform, shape.rule);
            self.canvas
                .fill_with(&area, transform, paint, place, Fill::NonZero);
            self.canvas.pop();
        } else {
            self.canvas
                .fill_with(&shape.outline.path, transform, paint, place, shape.rule);
        }
    }

    fn texture(
        &mut self,
        document: &Document,
        asset: &str,
        halvings: u32,
    ) -> Option<(TextureId, u32, u32)> {
        self.keep((asset.to_owned(), halvings), || {
            let source = document.assets.get(asset)?;
            let picture = image::load_from_memory(&source.bytes).ok()?;
            let mut pixels = if halvings == 0 {
                picture.into_rgba8()
            } else {
                let half = |side: u32| (side >> halvings).max(1);
                let (width, height) = (half(source.width), half(source.height));
                picture
                    .resize_exact(width, height, FilterType::Triangle)
                    .into_rgba8()
            };
            premultiply(&mut pixels);
            Some(pixels)
        })
    }

    /// The texture kept under `key`, made on first use from premultiplied pixels.
    fn keep(
        &mut self,
        key: ImageKey,
        make: impl FnOnce() -> Option<image::RgbaImage>,
    ) -> Option<(TextureId, u32, u32)> {
        self.used.insert(key.clone());
        if let Some(found) = self.images.get(&key) {
            return Some(*found);
        }
        let pixels = make()?;
        let texture = self.canvas.gpu().upload(&pixels);
        let id = TextureId(self.next_texture);
        self.next_texture += 1;
        self.canvas.bind(id, &texture);
        let entry = (id, pixels.width(), pixels.height());
        self.images.insert(key, entry);
        Some(entry)
    }

    fn drop_shadow(
        &mut self,
        pass: &mut Pass,
        node: &Node,
        shape: &Form,
        transform: Affine,
        shadow: &Shadow,
        filled: bool,
    ) -> Result<(), GpuError> {
        let sigma = (shadow.blur / 2.0).max(0.01) as f32;
        let color = ink(shadow.color);
        if !filled {
            // Without a fill of its own, a node casts the shadow of what it holds.
            let bare = Node {
                effects: Vec::new(),
                ..node.clone()
            };
            return self.cast(pass, EVERYWHERE, transform, shadow, |own, pass, place| {
                let before = std::mem::replace(&mut pass.shadow, true);
                let drawn = own.body(pass, &bare, place);
                pass.shadow = before;
                drawn
            });
        }
        let path = &shape.outline.path;
        // See-through nodes would otherwise show their own shadow behind them.
        let hollow = !opaque(pass.document, node) && node.kind != Kind::Text;
        if hollow {
            let area = reach(
                pass.document,
                node,
                Rect::new(0.0, 0.0, node.width, node.height),
            );
            let mut outside = area.inflate(2.0, 2.0).to_path(0.1);
            outside.extend(path.clone());
            self.canvas.push_clip(&outside, transform, Fill::EvenOdd);
        }
        if let Some(radius) = even_corners(node) {
            let area = Rect::new(0.0, 0.0, node.width, node.height)
                .inflate(shadow.spread, shadow.spread)
                + Vec2::new(shadow.x, shadow.y);
            if area.width() > 0.0 && area.height() > 0.0 {
                let radius = if radius > 0.0 {
                    (radius + shadow.spread).max(0.0)
                } else {
                    0.0
                };
                let margin = f64::from(sigma) * 3.0;
                self.canvas.soft_box(
                    &area.inflate(margin, margin).to_path(0.1),
                    transform,
                    (area, radius as f32),
                    sigma,
                    color,
                    false,
                );
            }
        } else {
            let margin = shadow.spread.max(0.0) + shadow.blur * 1.5;
            let area = path.bounding_box().inflate(margin, margin);
            self.cast(pass, area, transform, shadow, |own, _, place| {
                own.canvas
                    .fill_with(path, place, Ink::BLACK, Affine::IDENTITY, shape.rule);
                if shadow.spread > 0.0 {
                    let wide = Pen::new(shadow.spread * 2.0);
                    own.canvas.stroke(path, place, Ink::BLACK, wide);
                }
                Ok(())
            })?;
        }
        if hollow {
            self.canvas.pop();
        }
        Ok(())
    }

    /// Draws only the blurred shadow of what `draw` draws. `area` is what it covers, blur
    /// included, before it is moved.
    fn cast(
        &mut self,
        pass: &mut Pass,
        area: Rect,
        transform: Affine,
        shadow: &Shadow,
        draw: impl FnOnce(&mut Self, &mut Pass, Affine) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        let sigma = (shadow.blur / 2.0).max(0.01);
        let color = ink(shadow.color);
        let wide = sigma * scale_of(transform);
        if shrink(wide).is_some() {
            let moved = transform * Affine::translate((shadow.x, shadow.y));
            let area = moved.transform_rect_bbox(area);
            return self.soften(pass, area, wide, Some(color), |own, pass, to| {
                draw(own, pass, to * moved)
            });
        }
        let offset = (shadow.x as f32, shadow.y as f32);
        self.canvas
            .push_shadow(offset, sigma as f32, color, transform);
        let away = Vec2::new(shadow.x, shadow.y).hypot();
        let spill = away * scale_of(transform) + wide * 3.0;
        let drawn = pass.widened(spill, |pass| draw(self, pass, transform));
        self.canvas.pop();
        drawn
    }

    fn inner_shadow(
        &mut self,
        pass: &mut Pass,
        node: &Node,
        shape: &Form,
        transform: Affine,
        shadow: &Shadow,
    ) -> Result<(), GpuError> {
        let sigma = (shadow.blur / 2.0).max(0.01) as f32;
        let color = ink(shadow.color);
        let path = &shape.outline.path;
        if let Some(radius) = even_corners(node) {
            let area = Rect::new(0.0, 0.0, node.width, node.height).inset(-shadow.spread)
                + Vec2::new(shadow.x, shadow.y);
            if area.width() > 0.0 && area.height() > 0.0 {
                let radius = (radius - shadow.spread).max(0.0) as f32;
                self.canvas
                    .soft_box(path, transform, (area, radius), sigma, color, true);
                return Ok(());
            }
        }
        let margin = shadow.blur * 2.0
            + shadow.x.abs().max(shadow.y.abs())
            + overhang(pass.document, node)
            + 10.0;
        let mut around = Rect::new(0.0, 0.0, node.width, node.height)
            .inflate(margin, margin)
            .to_path(0.1);
        around.extend(path.clone());
        self.canvas.push_clip(path, transform, shape.rule);
        let area = around.bounding_box();
        let drawn = self.cast(pass, area, transform, shadow, |own, _, place| {
            own.canvas
                .fill_with(&around, place, Ink::BLACK, Affine::IDENTITY, Fill::EvenOdd);
            if shadow.spread > 0.0 {
                let wide = Pen::new(shadow.spread * 2.0);
                own.canvas.stroke(path, place, Ink::BLACK, wide);
            }
            Ok(())
        });
        self.canvas.pop();
        drawn
    }

    fn stroke(
        &mut self,
        pass: &mut Pass,
        node: &Node,
        shape: &Form,
        transform: Affine,
        stroke: &Stroke,
    ) {
        let closed = node.kind != Kind::Line && shape.outline.is_closed();
        let align = if closed {
            stroke.align
        } else {
            StrokeAlign::Center
        };
        let paint = match &stroke.paint {
            // Strokes take plain colors and gradients; an image falls back to black.
            Paint::Image { .. } => Ink::BLACK.into(),
            other => brush(pass.document, node, other),
        };
        let boxed = is_box(node);
        let (path, width, clip) = match align {
            StrokeAlign::Center => (shape.outline.path.clone(), stroke.width, None),
            // Boxes can be inset exactly, which is far cheaper than clipping.
            StrokeAlign::Inside if boxed => {
                let most = node.width.min(node.height) / 2.0;
                let width = stroke.width.min(most.max(0.0));
                (box_path(node, width / 2.0), width, None)
            }
            StrokeAlign::Outside if boxed => {
                (box_path(node, -stroke.width / 2.0), stroke.width, None)
            }
            StrokeAlign::Inside => (
                shape.outline.path.clone(),
                stroke.width * 2.0,
                Some((shape.outline.path.clone(), shape.rule)),
            ),
            StrokeAlign::Outside => {
                let margin = stroke.width * 4.0 + overhang(pass.document, node) + 10.0;
                let mut outside = Rect::new(0.0, 0.0, node.width, node.height)
                    .inflate(margin, margin)
                    .to_path(0.1);
                outside.extend(shape.outline.path.clone());
                (
                    shape.outline.path.clone(),
                    stroke.width * 2.0,
                    Some((outside, Fill::EvenOdd)),
                )
            }
        };
        if width <= 0.0 {
            return;
        }
        if let Some((clip, rule)) = &clip {
            self.canvas.push_clip(clip, transform, *rule);
        }
        self.canvas
            .stroke(&path, transform, paint, pen(stroke, width));
        if clip.is_some() {
            self.canvas.pop();
        }
    }
}

fn scale_of(transform: Affine) -> f64 {
    transform.determinant().abs().sqrt()
}

fn premultiply(pixels: &mut image::RgbaImage) {
    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
}

const EVERYWHERE: Rect = Rect::new(-1e9, -1e9, 1e9, 1e9);

/// Specks across; the pattern repeats after this many.
pub(super) const NOISE_SIDE: u32 = 256;

/// Everything that changes the tile, so equal noise shares one texture.
fn noise_name(noise: &Noise) -> String {
    let Noise {
        colors,
        color,
        second_color,
        opacity,
        density,
        ..
    } = noise;
    format!("noise {colors:?} {color:?} {second_color:?} {opacity} {density}")
}

/// One speck per pixel. The same settings always give the same specks.
pub(super) fn noise_tile(noise: &Noise) -> image::RgbaImage {
    let density = noise.density.clamp(0.0, 1.0);
    image::RgbaImage::from_fn(NOISE_SIDE, NOISE_SIDE, |x, y| {
        let bits = scramble(u64::from(y) << 32 | u64::from(x));
        if (bits & 0xffff) as f64 / 65535.0 > density || density <= 0.0 {
            return image::Rgba([0; 4]);
        }
        let color = match noise.colors {
            Grain::One => noise.color,
            Grain::Two if bits & 0x1_0000 == 0 => noise.color,
            Grain::Two => noise.second_color,
            Grain::Many => {
                let [red, green, blue, ..] = (bits >> 24).to_le_bytes();
                let alpha = (noise.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                Color([red, green, blue, alpha])
            }
        };
        image::Rgba(color.0)
    })
}

/// `SplitMix64`'s finisher.
const fn scramble(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// How far a node's own paint reaches, shadows and strokes included.
pub(super) fn reach(document: &Document, node: &Node, area: Rect) -> Rect {
    let letters = overhang(document, node);
    let area = area.inflate(letters, letters);
    let stroke = node.stroke.as_ref().map_or(0.0, |s| s.width * 2.0);
    let mut reach = area.inflate(stroke, stroke);
    for effect in &node.effects {
        reach = match effect {
            Effect::DropShadow(shadow) => {
                let margin = shadow.blur * 1.5 + shadow.spread.max(0.0);
                reach.union(area.inflate(margin, margin) + Vec2::new(shadow.x, shadow.y))
            }
            Effect::LayerBlur { radius } => reach.inflate(radius * 1.5, radius * 1.5),
            Effect::Texture(texture) if !texture.clip => {
                reach.inflate(texture.radius, texture.radius)
            }
            _ => reach,
        };
    }
    reach
}

pub(super) const fn is_box(node: &Node) -> bool {
    node.kind.is_frame() || matches!(node.kind, Kind::Section | Kind::Rectangle | Kind::Ellipse)
}

/// The radius when all four corners share one, which allows a much faster shadow.
fn even_corners(node: &Node) -> Option<f64> {
    if !is_box(node) {
        return None;
    }
    let radii = corner_radii(node, 0.0);
    if node.kind == Kind::Ellipse {
        let circle = (node.width - node.height).abs() < 0.01;
        return circle.then_some(node.width / 2.0);
    }
    radii.as_single_radius()
}

pub fn opaque(document: &Document, node: &Node) -> bool {
    node.opacity >= 1.0
        && node.fills.iter().any(|paint| match paint {
            Paint::Linear { stops, .. } | Paint::Radial { stops, .. } => {
                stops.iter().all(|stop| stop.color.0[3] == 255)
            }
            Paint::Image { .. } => false,
            solid => document.color(solid).is_some_and(|c| c.0[3] == 255),
        })
}

const fn ink(color: Color) -> Ink {
    let [red, green, blue, alpha] = color.0;
    Ink::from_rgba8(red, green, blue, alpha)
}

fn stops(stops: &[Stop]) -> Vec<ColorStop> {
    let mut sorted = stops.to_vec();
    sorted.sort_by(|a, b| a.at.total_cmp(&b.at));
    sorted
        .iter()
        .map(|stop| ColorStop::from((stop.at.clamp(0.0, 1.0), ink(stop.color))))
        .collect()
}

fn brush(document: &Document, node: &Node, paint: &Paint) -> PaintType {
    let place = |[x, y]: [f64; 2]| Point::new(x * node.width, y * node.height);
    match paint {
        Paint::Linear {
            stops: colors,
            from,
            to,
        } => Gradient::new_linear(place(*from), place(*to))
            .with_stops(stops(colors).as_slice())
            .into(),
        Paint::Radial {
            stops: colors,
            center,
            radius,
        } => {
            let reach = (radius * node.width.max(node.height)).max(0.01) as f32;
            Gradient::new_radial(place(*center), reach)
                .with_stops(stops(colors).as_slice())
                .into()
        }
        solid => ink(document.color(solid).unwrap_or(Color::BLACK)).into(),
    }
}

fn pen(stroke: &Stroke, width: f64) -> Pen {
    let cap = match stroke.cap {
        StrokeCap::Butt => Cap::Butt,
        StrokeCap::Round => Cap::Round,
        StrokeCap::Square => Cap::Square,
    };
    let join = match stroke.join {
        StrokeJoin::Miter => Join::Miter,
        StrokeJoin::Round => Join::Round,
        StrokeJoin::Bevel => Join::Bevel,
    };
    let pen = Pen::new(width).with_caps(cap).with_join(join);
    // A zero-length pattern would never advance.
    if stroke.dash.iter().sum::<f64>() > 0.1 && stroke.dash.iter().all(|d| *d >= 0.0) {
        pen.with_dashes(0.0, stroke.dash.iter().copied())
    } else {
        pen
    }
}
