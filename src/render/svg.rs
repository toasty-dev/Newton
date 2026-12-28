//! SVG export, painting in the same order as the painter.

use std::fmt::Write as _;

use std::io::Cursor;

use base64::prelude::{BASE64_STANDARD, Engine as _};
use vello_gpu::kurbo::{Affine, BezPath, Rect, Shape, Vec2};

use super::painter::{NOISE_SIDE, is_box, noise_tile, opaque, reach};
use crate::document::{
    Color, Document, Effect, ImageFit, Kind, Node, NodeId, Noise, Paint, Problem, Shadow, Stop,
    Stroke, StrokeAlign, StrokeCap, StrokeJoin, local,
};
use crate::geometry::{Silhouette, box_path, overhang, silhouette};
use crate::layout::text::TextEngine;

/// Starts the id of every group of effect helper shapes, so import can leave them out.
pub(crate) const EFFECT: &str = "newton-effect-";

struct Writer<'a> {
    document: &'a Document,
    text: &'a mut TextEngine,
    out: String,
    ids: u32,
    /// The whole picture, and the current node's place in it; filter regions need both.
    view: Rect,
    world: Affine,
    /// Writing only for its shape, as the source of a shadow.
    shadow: bool,
}

/// Writes some nodes as an SVG picture, cropped to them or to a page.
pub fn export(
    document: &Document,
    text: &mut TextEngine,
    ids: &[NodeId],
) -> Result<String, Problem> {
    let page = ids
        .first()
        .and_then(|id| document.node(*id))
        .filter(|node| node.kind == Kind::Page);
    let roots = page.map_or_else(|| ids.to_vec(), |page| page.children.clone());
    let mut area: Option<Rect> = None;
    for id in &roots {
        let node = document.get(*id)?;
        let own = reach(document, node, document.bounds(*id).unwrap_or_default());
        area = Some(area.map_or(own, |area| area.union(own)));
    }
    let mut view = area.ok_or_else(|| Problem("there is nothing to draw".to_owned()))?;
    if page.is_some() {
        view = view.inflate(40.0, 40.0);
    }
    let (x, y) = (view.x0, view.y0);
    let (width, height) = (view.width().max(1.0), view.height().max(1.0));
    let mut writer = Writer {
        document,
        text,
        out: format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="{x} {y} {width} {height}">"#
        ),
        ids: 0,
        view,
        world: Affine::IDENTITY,
        shadow: false,
    };
    if let Some(color) = page
        .and_then(|page| page.fills.first())
        .and_then(|paint| document.color(paint))
    {
        let fill = ink("fill", "fill-opacity", color);
        let _ = write!(
            writer.out,
            r#"<rect x="{x}" y="{y}" width="{width}" height="{height}" {fill}/>"#
        );
    }
    for id in roots {
        if let Some(node) = document.node(id) {
            let parent = node
                .parent
                .map_or(Affine::IDENTITY, |parent| document.world(parent));
            writer.node(node, parent * local(node));
        }
    }
    writer.out.push_str("</svg>");
    Ok(writer.out)
}

impl Writer<'_> {
    const fn fresh(&mut self) -> u32 {
        self.ids += 1;
        self.ids
    }

    fn node(&mut self, node: &Node, transform: Affine) {
        if !node.visible || node.opacity <= 0.0 {
            return;
        }
        let before = self.world;
        self.world = before * transform;
        let blur = node.effects.iter().find_map(|effect| match effect {
            Effect::LayerBlur { radius } if *radius > 0.0 => Some(*radius),
            _ => None,
        });
        let mut steps = String::new();
        let mut margin = 0.0;
        for effect in &node.effects {
            if let Effect::Texture(texture) = effect
                && texture.radius > 0.0
            {
                let _ = write!(
                    steps,
                    r#"<feTurbulence type="fractalNoise" baseFrequency="{}" numOctaves="2" result="grain"/><feDisplacementMap in="SourceGraphic" in2="grain" scale="{}" xChannelSelector="R" yChannelSelector="G"/>"#,
                    0.5 / texture.size.max(0.1),
                    texture.radius * 2.0
                );
                if texture.clip {
                    steps.push_str(r#"<feComposite operator="in" in2="SourceGraphic"/>"#);
                }
                margin += texture.radius;
                break;
            }
        }
        if let Some(radius) = blur {
            let _ = write!(
                steps,
                r#"<feGaussianBlur stdDeviation="{}"/>"#,
                radius / 2.0
            );
            margin += radius * 1.5;
        }
        let blur = (!steps.is_empty()).then(|| self.filter(margin, &steps));
        let matrix = transform.as_coeffs().map(|v| v.to_string()).join(" ");
        let _ = write!(self.out, r#"<g transform="matrix({matrix})""#);
        if node.opacity < 1.0 {
            let _ = write!(self.out, r#" opacity="{}""#, node.opacity);
        }
        if let Some(id) = blur {
            let _ = write!(self.out, r#" filter="url(#n{id})""#);
        }
        self.out.push('>');
        self.body(node);
        self.out.push_str("</g>");
        self.world = before;
    }

    fn body(&mut self, node: &Node) {
        let document = self.document;
        let shape = silhouette(document, node.id, self.text);
        if !self.shadow {
            for effect in &node.effects {
                if let Effect::DropShadow(shadow) = effect {
                    self.drop_shadow(node, &shape, shadow);
                }
            }
            if node
                .effects
                .iter()
                .any(|effect| matches!(effect, Effect::BackgroundBlur { radius } if *radius > 0.0))
            {
                self.out
                    .push_str("<!-- background blur left out: SVG has no equivalent -->");
            }
            if node.effects.iter().any(|e| matches!(e, Effect::Glass(_))) {
                self.out
                    .push_str("<!-- glass left out: SVG has no equivalent -->");
            }
        }
        for paint in &node.fills {
            self.fill(node, &shape, paint);
        }
        if !self.shadow && !node.fills.is_empty() {
            for effect in &node.effects {
                if let Effect::Noise(noise) = effect {
                    self.grain(&shape, noise);
                }
            }
        }
        if !self.shadow {
            for effect in &node.effects {
                if let Effect::InnerShadow(shadow) = effect {
                    self.inner_shadow(node, &shape, shadow);
                }
            }
        }
        if !node.children.is_empty() && node.kind != Kind::Boolean {
            let clip = node.clip.then(|| self.clip(&shape.path, shape.even_odd));
            if let Some(id) = clip {
                let _ = write!(self.out, r#"<g clip-path="url(#n{id})">"#);
            }
            for child in node.children.iter().filter_map(|id| document.node(*id)) {
                self.node(child, local(child));
            }
            if clip.is_some() {
                self.out.push_str("</g>");
            }
        }
        if let Some(stroke) = &node.stroke
            && stroke.width > 0.0
        {
            self.stroke(node, &shape, stroke);
        }
    }

    fn path(&mut self, path: &BezPath, attributes: &str) {
        let _ = write!(self.out, r#"<path d="{}" {attributes}/>"#, path.to_svg());
    }

    fn clip(&mut self, path: &BezPath, even_odd: bool) -> u32 {
        let id = self.fresh();
        let rule = if even_odd {
            r#" clip-rule="evenodd""#
        } else {
            ""
        };
        let _ = write!(
            self.out,
            r#"<clipPath id="n{id}"><path d="{}"{rule}/></clipPath>"#,
            path.to_svg()
        );
        id
    }

    /// The region covers the whole picture, so nothing the filter spreads gets cut off.
    fn filter(&mut self, margin: f64, steps: &str) -> u32 {
        let id = self.fresh();
        let area = self
            .world
            .inverse()
            .transform_rect_bbox(self.view)
            .inflate(margin, margin);
        let _ = write!(
            self.out,
            r#"<filter id="n{id}" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB" x="{}" y="{}" width="{}" height="{}">{steps}</filter>"#,
            area.x0,
            area.y0,
            area.width(),
            area.height()
        );
        id
    }

    /// A filter that shows only the shadow of what it is given.
    fn shadow_filter(&mut self, shadow: &Shadow) -> u32 {
        let steps = format!(
            r#"<feGaussianBlur in="SourceAlpha" stdDeviation="{}"/><feOffset dx="{}" dy="{}" result="moved"/><feFlood {}/><feComposite in2="moved" operator="in"/>"#,
            (shadow.blur / 2.0).max(0.01),
            shadow.x,
            shadow.y,
            ink("flood-color", "flood-opacity", shadow.color)
        );
        let margin = shadow.blur * 1.5 + shadow.x.abs().max(shadow.y.abs());
        self.filter(margin, &steps)
    }

    fn open_effect(&mut self, filter: u32, clip: Option<u32>) {
        let id = self.fresh();
        let _ = write!(self.out, r#"<g id="{EFFECT}{id}" filter="url(#n{filter})""#);
        if let Some(clip) = clip {
            let _ = write!(self.out, r#" clip-path="url(#n{clip})""#);
        }
        self.out.push('>');
    }

    /// The black shape a shadow is made from.
    fn caster(&mut self, path: &BezPath, even_odd: bool, spread: f64) {
        let mut attributes = format!(r##"fill="#000000"{}"##, rule(even_odd));
        if spread > 0.0 {
            let _ = write!(
                attributes,
                r##" stroke="#000000" stroke-width="{}" stroke-linejoin="round""##,
                spread * 2.0
            );
        }
        self.path(path, &attributes);
    }

    fn drop_shadow(&mut self, node: &Node, shape: &Silhouette, shadow: &Shadow) {
        let filter = self.shadow_filter(shadow);
        if node.fills.is_empty() {
            // Without a fill of its own, a node casts the shadow of what it holds.
            self.open_effect(filter, None);
            self.shadow = true;
            self.body(node);
            self.shadow = false;
        } else {
            // See-through nodes would otherwise show their own shadow behind them.
            let hollow = (node.kind != Kind::Text && !opaque(self.document, node)).then(|| {
                let area = reach(
                    self.document,
                    node,
                    Rect::new(0.0, 0.0, node.width, node.height),
                );
                let mut outside = area.inflate(2.0, 2.0).to_path(0.1);
                outside.extend(shape.path.clone());
                self.clip(&outside, true)
            });
            self.open_effect(filter, hollow);
            if is_box(node) {
                self.caster(&box_path(node, -shadow.spread), shape.even_odd, 0.0);
            } else {
                self.caster(&shape.path, shape.even_odd, shadow.spread);
            }
        }
        self.out.push_str("</g>");
    }

    /// The shadow of everything around the shape, seen only inside it.
    fn inner_shadow(&mut self, node: &Node, shape: &Silhouette, shadow: &Shadow) {
        let margin = shadow.blur * 2.0
            + shadow.x.abs().max(shadow.y.abs())
            + overhang(self.document, node)
            + 10.0;
        let mut around = Rect::new(0.0, 0.0, node.width, node.height)
            .inflate(margin, margin)
            .to_path(0.1);
        let spread = if is_box(node) {
            around.extend(box_path(node, shadow.spread));
            0.0
        } else {
            around.extend(shape.path.clone());
            shadow.spread
        };
        let filter = self.shadow_filter(shadow);
        let clip = self.clip(&shape.path, shape.even_odd);
        self.open_effect(filter, Some(clip));
        self.caster(&around, true, spread);
        self.out.push_str("</g>");
    }

    fn fill(&mut self, node: &Node, shape: &Silhouette, paint: &Paint) {
        if let Paint::Image {
            asset,
            fit,
            opacity,
        } = paint
        {
            self.image(node, shape, asset, *fit, *opacity);
            return;
        }
        let paint = self.paint(node, paint, "fill", "fill-opacity");
        self.path(&shape.path, &format!("{paint}{}", rule(shape.even_odd)));
    }

    /// The attributes that paint with a color or gradient, writing the gradient first.
    fn paint(&mut self, node: &Node, paint: &Paint, name: &str, opacity: &str) -> String {
        let (width, height) = (node.width, node.height);
        let id = match paint {
            Paint::Linear { stops, from, to } => {
                let ends = format!(
                    r#"x1="{}" y1="{}" x2="{}" y2="{}""#,
                    from[0] * width,
                    from[1] * height,
                    to[0] * width,
                    to[1] * height
                );
                self.gradient("linearGradient", &ends, stops)
            }
            Paint::Radial {
                stops,
                center,
                radius,
            } => {
                let circle = format!(
                    r#"cx="{}" cy="{}" r="{}""#,
                    center[0] * width,
                    center[1] * height,
                    (radius * width.max(height)).max(0.01)
                );
                self.gradient("radialGradient", &circle, stops)
            }
            // Images only reach here from strokes, which fall back to black.
            other => {
                let color = self.document.color(other).unwrap_or(Color::BLACK);
                return ink(name, opacity, color);
            }
        };
        format!(r#"{name}="url(#n{id})""#)
    }

    fn gradient(&mut self, tag: &str, place: &str, stops: &[Stop]) -> u32 {
        let id = self.fresh();
        let _ = write!(
            self.out,
            r#"<{tag} id="n{id}" gradientUnits="userSpaceOnUse" {place}>"#
        );
        let mut sorted = stops.to_vec();
        sorted.sort_by(|a, b| a.at.total_cmp(&b.at));
        for stop in sorted {
            let color = ink("stop-color", "stop-opacity", stop.color);
            let at = stop.at.clamp(0.0, 1.0);
            let _ = write!(self.out, r#"<stop offset="{at}" {color}/>"#);
        }
        let _ = write!(self.out, "</{tag}>");
        id
    }

    // shortcut: grain on a layer without its own fill is left out, wrap it in a mask if asked for
    fn grain(&mut self, shape: &Silhouette, noise: &Noise) {
        let mut png = Cursor::new(Vec::new());
        // Writing a small image to memory can't fail in a way anyone could act on.
        if noise_tile(noise)
            .write_to(&mut png, image::ImageFormat::Png)
            .is_err()
        {
            return;
        }
        let id = self.fresh();
        let side = noise.size.max(0.1) * f64::from(NOISE_SIDE);
        let _ = write!(
            self.out,
            r#"<pattern id="n{id}" patternUnits="userSpaceOnUse" width="{side}" height="{side}"><image width="{side}" height="{side}" style="image-rendering:pixelated" href="data:image/png;base64,{}"/></pattern>"#,
            BASE64_STANDARD.encode(png.into_inner())
        );
        let fill = format!(r#"fill="url(#n{id})"{}"#, rule(shape.even_odd));
        self.path(&shape.path, &fill);
    }

    fn image(&mut self, node: &Node, shape: &Silhouette, asset: &str, fit: ImageFit, opacity: f32) {
        let document = self.document;
        let Some(source) = document.assets.get(asset) else {
            return;
        };
        let Ok(format) = image::guess_format(&source.bytes) else {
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
        let size = (own.0 * scale.0, own.1 * scale.1);
        let at = match fit {
            ImageFit::Tile => Vec2::ZERO,
            _ => Vec2::new((node.width - size.0) / 2.0, (node.height - size.1) / 2.0),
        };
        let picture = format!(
            r#"<image x="{}" y="{}" width="{}" height="{}" preserveAspectRatio="none" opacity="{}" href="data:{};base64,{}"/>"#,
            at.x,
            at.y,
            size.0,
            size.1,
            opacity.clamp(0.0, 1.0),
            format.to_mime_type(),
            BASE64_STANDARD.encode(&source.bytes)
        );
        if fit == ImageFit::Tile {
            let id = self.fresh();
            let _ = write!(
                self.out,
                r#"<pattern id="n{id}" patternUnits="userSpaceOnUse" width="{}" height="{}">{picture}</pattern>"#,
                size.0, size.1
            );
            let fill = format!(r#"fill="url(#n{id})"{}"#, rule(shape.even_odd));
            self.path(&shape.path, &fill);
        } else {
            let id = self.clip(&shape.path, shape.even_odd);
            let _ = write!(self.out, r#"<g clip-path="url(#n{id})">{picture}</g>"#);
        }
    }

    fn stroke(&mut self, node: &Node, shape: &Silhouette, stroke: &Stroke) {
        let closed = node.kind != Kind::Line && shape.is_closed();
        let align = if closed {
            stroke.align
        } else {
            StrokeAlign::Center
        };
        let boxed = is_box(node);
        let (path, width, clip) = match align {
            StrokeAlign::Center => (shape.path.clone(), stroke.width, None),
            StrokeAlign::Inside if boxed => {
                let most = node.width.min(node.height) / 2.0;
                let width = stroke.width.min(most.max(0.0));
                (box_path(node, width / 2.0), width, None)
            }
            StrokeAlign::Outside if boxed => {
                (box_path(node, -stroke.width / 2.0), stroke.width, None)
            }
            StrokeAlign::Inside => (
                shape.path.clone(),
                stroke.width * 2.0,
                Some((shape.path.clone(), shape.even_odd)),
            ),
            StrokeAlign::Outside => {
                let margin = stroke.width * 4.0 + overhang(self.document, node) + 10.0;
                let mut outside = Rect::new(0.0, 0.0, node.width, node.height)
                    .inflate(margin, margin)
                    .to_path(0.1);
                outside.extend(shape.path.clone());
                (
                    shape.path.clone(),
                    stroke.width * 2.0,
                    Some((outside, true)),
                )
            }
        };
        if width <= 0.0 {
            return;
        }
        let paint = self.paint(node, &stroke.paint, "stroke", "stroke-opacity");
        let cap = match stroke.cap {
            StrokeCap::Butt => "butt",
            StrokeCap::Round => "round",
            StrokeCap::Square => "square",
        };
        let join = match stroke.join {
            StrokeJoin::Miter => "miter",
            StrokeJoin::Round => "round",
            StrokeJoin::Bevel => "bevel",
        };
        let mut attributes = format!(
            r#"fill="none" {paint} stroke-width="{width}" stroke-linecap="{cap}" stroke-linejoin="{join}""#
        );
        if stroke.dash.iter().sum::<f64>() > 0.1 && stroke.dash.iter().all(|d| *d >= 0.0) {
            let dash: Vec<String> = stroke.dash.iter().map(ToString::to_string).collect();
            let _ = write!(attributes, r#" stroke-dasharray="{}""#, dash.join(" "));
        }
        let clip = clip.map(|(clip, even_odd)| self.clip(&clip, even_odd));
        if let Some(id) = clip {
            let _ = write!(self.out, r#"<g clip-path="url(#n{id})">"#);
        }
        self.path(&path, &attributes);
        if clip.is_some() {
            self.out.push_str("</g>");
        }
    }
}

const fn rule(even_odd: bool) -> &'static str {
    if even_odd {
        r#" fill-rule="evenodd""#
    } else {
        ""
    }
}

/// A color as two attributes, since not every SVG reader takes `#rrggbbaa`.
fn ink(name: &str, opacity: &str, color: Color) -> String {
    let [red, green, blue, alpha] = color.0;
    format!(
        r##"{name}="#{red:02x}{green:02x}{blue:02x}" {opacity}="{}""##,
        f32::from(alpha) / 255.0
    )
}
