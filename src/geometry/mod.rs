use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use i_overlay::core::fill_rule::FillRule as Winding;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use linesweeper::{BinaryOp, FillRule, binary_op};
use parley::{Layout, PositionedLayoutItem};
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use vello_gpu::kurbo::{
    Affine, BezPath, Ellipse, PathEl, Point, Rect, RoundedRect, RoundedRectRadii, Shape, Vec2,
    flatten,
};

use crate::document::{
    BooleanOperation, Document, Kind, Node, NodeId, Text, TextAlign, TextVertical, local,
};
use crate::layout::text::{Shaped, TextEngine};

mod along;

pub use along::Along;

const TOLERANCE: f64 = 0.05;

/// The silhouette of a node in its own coordinates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Silhouette {
    pub path: BezPath,
    pub even_odd: bool,
}

impl Silhouette {
    /// Whether every part of the outline ends where it began.
    pub fn is_closed(&self) -> bool {
        let mut open = false;
        for element in self.path.elements() {
            match element {
                PathEl::MoveTo(_) if open => return false,
                PathEl::MoveTo(_) | PathEl::ClosePath => open = false,
                _ => open = true,
            }
        }
        !open
    }
}

pub fn box_path(node: &Node, inset: f64) -> BezPath {
    let area = Rect::new(0.0, 0.0, node.width, node.height).inset(-inset);
    let area = Rect::new(area.x0, area.y0, area.x1.max(area.x0), area.y1.max(area.y0));
    if node.kind == Kind::Ellipse {
        return Ellipse::from_rect(area).to_path(TOLERANCE);
    }
    if node.radius.iter().all(|r| *r <= 0.0) {
        return area.to_path(TOLERANCE);
    }
    RoundedRect::from_rect(area, corner_radii(node, inset)).to_path(TOLERANCE)
}

/// Corner radii limited to what fits, shrunk along with an inset.
pub fn corner_radii(node: &Node, inset: f64) -> RoundedRectRadii {
    let most = node.width.min(node.height) / 2.0;
    let [top_left, top_right, bottom_right, bottom_left] = node.radius.map(|r| {
        if r <= 0.0 {
            0.0
        } else {
            (r.min(most) - inset).max(0.0)
        }
    });
    RoundedRectRadii::new(top_left, top_right, bottom_right, bottom_left)
}

pub fn silhouette(document: &Document, id: NodeId, text: &mut TextEngine) -> Silhouette {
    let Some(node) = document.node(id) else {
        return Silhouette::default();
    };
    match node.kind {
        Kind::Line => {
            let mut path = BezPath::new();
            path.move_to((0.0, 0.0));
            path.line_to((node.width, node.height));
            Silhouette {
                path,
                even_odd: false,
            }
        }
        Kind::Path => fitted(node).unwrap_or_default(),
        Kind::Text => {
            let (layout, shift) = text_layout(document, node, text);
            let along = Along::new(node, &layout);
            Silhouette {
                path: Affine::translate((0.0, shift)) * glyph_path(&layout, along.as_ref()),
                even_odd: false,
            }
        }
        Kind::Boolean => {
            let parts = document.shared_subtree(id);
            if let Some((known, shape)) = text.booleans.get(&id)
                && known.len() == parts.len()
                && known.iter().zip(&parts).all(|(a, b)| Arc::ptr_eq(a, b))
            {
                return shape.clone();
            }
            let shape = boolean(document, node, text);
            // Text can change through a saved style without its node changing.
            if parts.iter().all(|part| part.text.is_none()) {
                text.booleans.insert(id, (parts, shape.clone()));
            }
            shape
        }
        _ => Silhouette {
            path: box_path(node, 0.0),
            even_odd: false,
        },
    }
}

/// A node's own outline, stretched to its size.
pub fn fitted(node: &Node) -> Option<Silhouette> {
    let outline = node.outline.as_ref()?;
    let scale = |size: f64, view: f64| if view > 0.0 { size / view } else { 1.0 };
    let fit = Affine::scale_non_uniform(
        scale(node.width, outline.view[0]),
        scale(node.height, outline.view[1]),
    );
    Some(Silhouette {
        path: fit * outline.path.clone(),
        even_odd: outline.even_odd,
    })
}

/// How far text on a path can stick out of its node's box.
pub fn overhang(document: &Document, node: &Node) -> f64 {
    match &node.text {
        Some(text) if node.outline.is_some() => document.text_style(text).size * 1.3,
        _ => 0.0,
    }
}

/// Shaped text and how far down it starts inside its box.
pub fn text_layout(
    document: &Document,
    node: &Node,
    engine: &mut TextEngine,
) -> (Arc<Shaped>, f64) {
    let empty = Text::default();
    let text = node.text.as_ref().unwrap_or(&empty);
    let style = document.text_style(text);
    if node.outline.is_some() {
        // One line, and still one byte for each line break, so carets stay in place.
        let line = text.content.replace('\n', " ");
        return (engine.shape(&line, style, TextAlign::Left, None), 0.0);
    }
    // A hair of slack keeps text that measured itself from wrapping through rounding.
    let layout = engine.shape(
        &text.content,
        style,
        text.align,
        Some(node.width as f32 + 0.01),
    );
    let spare = node.height - f64::from(layout.height());
    let shift = match text.vertical {
        TextVertical::Top => 0.0,
        TextVertical::Middle => spare / 2.0,
        TextVertical::Bottom => spare,
    };
    (layout, shift)
}

struct Pen {
    path: BezPath,
    place: Affine,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.place * point(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.place * point(x, y));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path
            .quad_to(self.place * point(cx, cy), self.place * point(x, y));
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        self.path.curve_to(
            self.place * point(ax, ay),
            self.place * point(bx, by),
            self.place * point(x, y),
        );
    }
    fn close(&mut self) {
        self.path.close_path();
    }
}

/// Font outlines point up; the canvas points down.
fn point(x: f32, y: f32) -> Point {
    Point::new(f64::from(x), -f64::from(y))
}

/// Text as outlines, for shadows, boolean shapes and export.
pub fn glyph_path(layout: &Layout<()>, along: Option<&Along>) -> BezPath {
    let mut path = BezPath::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyphs) = item else {
                continue;
            };
            let run = glyphs.run();
            let font = run.font();
            let Ok(face) = FontRef::from_index(font.data.as_ref(), font.index) else {
                continue;
            };
            let coords: Vec<NormalizedCoord> = run
                .normalized_coords()
                .iter()
                .map(|c| NormalizedCoord::from_bits(c.to_bits()))
                .collect();
            let outlines = face.outline_glyphs();
            let slant = run
                .synthesis()
                .skew()
                .map_or(0.0, |angle| f64::from(angle).to_radians().tan());
            for glyph in glyphs.positioned_glyphs() {
                let Some(outline) = outlines.get(GlyphId::new(glyph.id)) else {
                    continue;
                };
                let middle = f64::from(glyph.x + glyph.advance / 2.0);
                let mut pen = Pen {
                    path: BezPath::new(),
                    place: along.map_or(Affine::IDENTITY, |along| along.place(middle))
                        * Affine::translate(Vec2::new(glyph.x.into(), glyph.y.into()))
                        * Affine::skew(-slant, 0.0),
                };
                let settings =
                    DrawSettings::unhinted(Size::new(run.font_size()), LocationRef::new(&coords));
                if outline.draw(settings, &mut pen).is_ok() {
                    path.extend(pen.path);
                }
            }
            for bar in decorations(&glyphs) {
                match along {
                    Some(along) => path.extend(along.bend(bar)),
                    None => path.extend(bar.to_path(TOLERANCE)),
                }
            }
        }
    }
    path
}

/// Underline and strikethrough bars of a run.
pub fn decorations(glyphs: &parley::GlyphRun<'_, ()>) -> Vec<Rect> {
    let metrics = glyphs.run().font_metrics();
    let style = glyphs.style();
    let bar = |offset: f32, size: f32| {
        let top = f64::from(glyphs.baseline() - offset);
        let left = f64::from(glyphs.offset());
        Rect::new(
            left,
            top,
            left + f64::from(glyphs.advance()),
            top + f64::from(size.max(1.0)),
        )
    };
    let mut bars = Vec::new();
    if style.underline.is_some() {
        bars.push(bar(metrics.underline_offset, metrics.underline_size));
    }
    if style.strikethrough.is_some() {
        bars.push(bar(
            metrics.strikethrough_offset,
            metrics.strikethrough_size,
        ));
    }
    bars
}

/// Combines the children, back to front. If the math fails the shapes are simply overlaid,
/// so nothing disappears.
fn boolean(document: &Document, node: &Node, text: &mut TextEngine) -> Silhouette {
    let mut shapes = node
        .children
        .iter()
        .filter_map(|id| document.node(*id))
        .filter(|child| child.visible)
        .map(|child| {
            let shape = silhouette(document, child.id, text);
            Silhouette {
                path: local(child) * shape.path,
                even_odd: shape.even_odd,
            }
        })
        .collect::<Vec<_>>()
        .into_iter();
    let Some(first) = shapes.next() else {
        return Silhouette::default();
    };
    let rest: Vec<Silhouette> = shapes.collect();
    combine(&first, &rest, node.operation).unwrap_or_else(|| {
        let mut path = first.path;
        for shape in rest {
            path.extend(shape.path);
        }
        Silhouette {
            path,
            even_odd: false,
        }
    })
}

// `linesweeper` keeps true curves but gets about one in a hundred tangled shapes wrong;
// `i_overlay` is dependable but only knows straight lines. Curves are used when both agree.
pub fn combine(
    first: &Silhouette,
    rest: &[Silhouette],
    operation: BooleanOperation,
) -> Option<Silhouette> {
    let straight = combine_straight(first, rest, operation);
    // The library is young and may panic on unusual curves; that must not take the app down.
    let curved = catch_unwind(AssertUnwindSafe(|| combine_curved(first, rest, operation)))
        .ok()
        .flatten();
    let path = match (curved, straight) {
        (Some(curved), Some(straight)) if agree(&curved, &straight) => curved,
        (_, Some(straight)) => straight,
        (curved, None) => curved?,
    };
    Some(Silhouette {
        path,
        even_odd: false,
    })
}

fn agree(a: &BezPath, b: &BezPath) -> bool {
    let bounds = |path: &BezPath| {
        if path.elements().is_empty() {
            Rect::ZERO
        } else {
            path.bounding_box()
        }
    };
    let (one, two) = (bounds(a), bounds(b));
    let size = two.width() + two.height();
    let near = |x: f64, y: f64| (x - y).abs() < 0.1 + size * 1e-3;
    // Errors can cancel out in the area, so a grid of points has to match too.
    let mut lines = BezPath::new();
    flatten(a, FLATNESS, |element| lines.push(element));
    let differing = (0..GRID * GRID).filter(|i| {
        let step = |n: u32| (f64::from(n) + 0.5) / f64::from(GRID);
        let at = Point::new(
            two.x0 + two.width() * step(i % GRID),
            two.y0 + two.height() * step(i / GRID),
        );
        (lines.winding(at) == 0) != (b.winding(at) == 0)
    });
    differing.count() < 2
        && (a.area().abs() - b.area().abs()).abs() < 0.1 + size * FLATNESS * 4.0
        && near(one.x0, two.x0)
        && near(one.y0, two.y0)
        && near(one.x1, two.x1)
        && near(one.y1, two.y1)
}

const FLATNESS: f64 = 0.01;
const GRID: u32 = 28;

type Rings = Vec<Vec<[f64; 2]>>;

fn combine_straight(
    first: &Silhouette,
    rest: &[Silhouette],
    operation: BooleanOperation,
) -> Option<BezPath> {
    let rule = match operation {
        BooleanOperation::Union => OverlayRule::Union,
        BooleanOperation::Subtract => OverlayRule::Difference,
        BooleanOperation::Intersect => OverlayRule::Intersect,
        BooleanOperation::Exclude => OverlayRule::Xor,
    };
    catch_unwind(AssertUnwindSafe(|| {
        let mut result = rings(first);
        for shape in rest {
            result = overlay(&result, &rings(shape), rule);
        }
        let mut path = BezPath::new();
        for ring in result {
            for (place, [x, y]) in ring.into_iter().enumerate() {
                if place == 0 {
                    path.move_to((x, y));
                } else {
                    path.line_to((x, y));
                }
            }
            path.close_path();
        }
        path
    }))
    .ok()
}

fn overlay(a: &Rings, b: &Rings, rule: OverlayRule) -> Rings {
    a.overlay(b, rule, Winding::NonZero)
        .into_iter()
        .flatten()
        .collect()
}

fn rings(shape: &Silhouette) -> Rings {
    let mut rings = Rings::new();
    flatten(&shape.path, FLATNESS, |element| match element {
        PathEl::MoveTo(p) => rings.push(vec![[p.x, p.y]]),
        PathEl::LineTo(p) => {
            if let Some(ring) = rings.last_mut() {
                ring.push([p.x, p.y]);
            }
        }
        _ => {}
    });
    let rule = if shape.even_odd {
        Winding::EvenOdd
    } else {
        Winding::NonZero
    };
    rings
        .overlay(&Rings::new(), OverlayRule::Subject, rule)
        .into_iter()
        .flatten()
        .collect()
}

fn combine_curved(
    first: &Silhouette,
    rest: &[Silhouette],
    operation: BooleanOperation,
) -> Option<BezPath> {
    let operation = match operation {
        BooleanOperation::Union => BinaryOp::Union,
        BooleanOperation::Subtract => BinaryOp::Difference,
        BooleanOperation::Intersect => BinaryOp::Intersection,
        BooleanOperation::Exclude => BinaryOp::Xor,
    };
    let mut path = plain(first)?;
    for shape in rest {
        path = join(&path, &plain(shape)?, FillRule::NonZero, operation)?;
    }
    Some(path)
}

fn join(a: &BezPath, b: &BezPath, rule: FillRule, operation: BinaryOp) -> Option<BezPath> {
    let empty = |path: &BezPath| path.elements().is_empty();
    match (empty(a), empty(b)) {
        (true, true) => return Some(BezPath::new()),
        (true, false) if matches!(operation, BinaryOp::Intersection | BinaryOp::Difference) => {
            return Some(BezPath::new());
        }
        (false, true) if matches!(operation, BinaryOp::Intersection) => {
            return Some(BezPath::new());
        }
        _ => {}
    }
    let contours = binary_op(a, b, rule, operation).ok()?;
    let mut path = BezPath::new();
    for contour in contours.into_contours() {
        path.extend(contour.path);
    }
    Some(path)
}

/// Closes every part and settles overlaps, so all inputs follow the same fill rule.
fn plain(shape: &Silhouette) -> Option<BezPath> {
    let mut closed = BezPath::new();
    let mut open = false;
    for element in shape.path.elements() {
        match element {
            PathEl::MoveTo(_) if open => closed.close_path(),
            PathEl::ClosePath if !open => continue,
            _ => {}
        }
        open = !matches!(element, PathEl::MoveTo(_) | PathEl::ClosePath);
        closed.push(*element);
    }
    if open {
        closed.close_path();
    }
    let rule = if shape.even_odd {
        FillRule::EvenOdd
    } else {
        FillRule::NonZero
    };
    join(&closed, &BezPath::new(), rule, BinaryOp::Union)
}
