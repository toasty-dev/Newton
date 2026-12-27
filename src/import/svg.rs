//! SVG import. usvg settles styles, references and text; this turns its tree into nodes.

use usvg::tiny_skia_path::PathSegment;
use vello_gpu::kurbo::{Affine, BezPath, Point, Rect, Shape, Vec2};

use crate::document::{
    Color, Document, ImageFit, Kind, Node, NodeId, Outline, Paint, Problem, Stop, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, local, problem,
};
use crate::render::svg::EFFECT;

const LARGEST_FILE: usize = 20 << 20;
/// Matches the range the document accepts for positions and sizes.
const FARTHEST: f64 = 1e6;

/// A node about to be inserted, placed in the frame's coordinates.
struct Item {
    node: Node,
    children: Vec<Self>,
}

/// Adds an SVG under `parent` as a frame of editable layers.
pub fn import(
    document: &mut Document,
    parent: NodeId,
    index: Option<usize>,
    svg: &str,
    name: &str,
) -> Result<NodeId, Problem> {
    if svg.len() > LARGEST_FILE {
        return problem("the SVG is larger than 20 MB");
    }
    let tree = parse(svg)?;
    let (width, height) = (
        f64::from(tree.size().width()),
        f64::from(tree.size().height()),
    );
    if width > FARTHEST || height > FARTHEST {
        return problem("can't read the SVG: it is too large to place");
    }
    let frame = Node {
        name: name.to_owned(),
        width,
        height,
        ..Node::new(Kind::Frame)
    };
    let frame = document.insert(parent, index, frame)?;
    let items = collect(document, tree.root());
    place(document, frame, Vec2::ZERO, items)?;
    Ok(frame)
}

fn parse(svg: &str) -> Result<usvg::Tree, Problem> {
    // Loads the system fonts only once some text asks for them.
    let fonts = usvg::FontdbResolver::system();
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            // An SVG must not be able to read files from this computer.
            resolve_string: Box::new(|_, _, _| None),
        },
        font: &fonts,
    };
    let options = usvg::Options {
        // Deep nesting would overflow the stack here and in everything that walks the layers.
        max_depth: 256,
        ..usvg::Options::default()
    };
    usvg::Tree::from_str(svg, &options, &resolvers)
        .map_err(|e| Problem(format!("can't read the SVG: {e}")))
}

fn place(
    document: &mut Document,
    parent: NodeId,
    origin: Vec2,
    items: Vec<Item>,
) -> Result<(), Problem> {
    for Item { mut node, children } in items {
        let at = Vec2::new(node.x, node.y);
        node.x -= origin.x;
        node.y -= origin.y;
        let id = document.insert(parent, None, node)?;
        place(document, id, at, children)?;
    }
    Ok(())
}

fn collect(document: &mut Document, group: &usvg::Group) -> Vec<Item> {
    let mut items = Vec::new();
    for child in group.children() {
        match child {
            usvg::Node::Group(group) => self::group(document, group, &mut items),
            // shortcut: color emoji glyphs may land misplaced, fix if imported text needs them.
            usvg::Node::Text(text) => self::group(document, text.flattened(), &mut items),
            usvg::Node::Path(path) => items.extend(shape(path)),
            usvg::Node::Image(image) => items.extend(picture(document, image)),
        }
    }
    items
}

fn group(document: &mut Document, group: &usvg::Group, into: &mut Vec<Item>) {
    if group.id().starts_with(EFFECT) {
        return;
    }
    let mut children = collect(document, group);
    let opacity = group.opacity().get();
    let matters = !group.transform().is_identity()
        || opacity < 1.0
        || group.clip_path().is_some()
        || !group.filters().is_empty();
    if children.len() < 2 || !matters {
        // Only a lone child can have opacity left to take over, or a name to inherit.
        if let [only] = children.as_mut_slice() {
            only.node.opacity *= opacity;
            let unnamed = ["Vector", "Image"].contains(&only.node.name.as_str());
            if unnamed && !group.id().is_empty() {
                group.id().clone_into(&mut only.node.name);
            }
        }
        into.append(&mut children);
        return;
    }
    let Some(area) = children
        .iter()
        .map(|item| {
            let size = Rect::new(0.0, 0.0, item.node.width, item.node.height);
            local(&item.node).transform_rect_bbox(size)
        })
        .reduce(|a, b| a.union(b))
    else {
        return;
    };
    let node = Node {
        name: named(group.id(), "Group"),
        opacity,
        ..boxed(Kind::Group, area)
    };
    into.push(Item { node, children });
}

fn named(id: &str, fallback: &str) -> String {
    if id.is_empty() { fallback } else { id }.to_owned()
}

fn boxed(kind: Kind, area: Rect) -> Node {
    Node {
        x: area.x0,
        y: area.y0,
        width: area.width(),
        height: area.height(),
        ..Node::new(kind)
    }
}

fn reachable(area: Rect) -> bool {
    [area.x0, area.y0, area.x1, area.y1]
        .iter()
        .all(|v| v.abs() <= FARTHEST)
}

fn affine(t: usvg::Transform) -> Affine {
    Affine::new([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f64::from))
}

fn point(p: usvg::tiny_skia_path::Point) -> Point {
    Point::new(f64::from(p.x), f64::from(p.y))
}

fn shape(source: &usvg::Path) -> Option<Item> {
    if !source.is_visible() {
        return None;
    }
    let mut path = BezPath::new();
    for segment in source.data().segments() {
        match segment {
            PathSegment::MoveTo(p) => path.move_to(point(p)),
            PathSegment::LineTo(p) => path.line_to(point(p)),
            PathSegment::QuadTo(a, p) => path.quad_to(point(a), point(p)),
            PathSegment::CubicTo(a, b, p) => path.curve_to(point(a), point(b), point(p)),
            PathSegment::Close => path.close_path(),
        }
    }
    let transform = affine(source.abs_transform());
    path.apply_affine(transform);
    let area = path.bounding_box();
    if !path.is_finite() || !reachable(area) {
        return None;
    }
    // From the path's own coordinates to the node's.
    let start = Affine::translate(-area.origin().to_vec2());
    path.apply_affine(start);
    let into = start * transform;
    let size = (area.width(), area.height());
    let fill = source.fill();
    let node = Node {
        name: named(source.id(), "Vector"),
        fills: fill
            .and_then(|fill| paint(fill.paint(), fill.opacity().get(), into, size))
            .into_iter()
            .collect(),
        stroke: source
            .stroke()
            .and_then(|stroke| outline_stroke(stroke, into, size)),
        outline: Some(Outline {
            path,
            view: size.into(),
            even_odd: fill.is_some_and(|fill| fill.rule() == usvg::FillRule::EvenOdd),
        }),
        ..boxed(Kind::Path, area)
    };
    Some(Item {
        node,
        children: Vec::new(),
    })
}

fn outline_stroke(source: &usvg::Stroke, into: Affine, size: (f64, f64)) -> Option<Stroke> {
    let scale = into.determinant().abs().sqrt();
    Some(Stroke {
        paint: paint(source.paint(), source.opacity().get(), into, size)?,
        width: (f64::from(source.width().get()) * scale).min(FARTHEST),
        align: StrokeAlign::Center,
        cap: match source.linecap() {
            usvg::LineCap::Butt => StrokeCap::Butt,
            usvg::LineCap::Round => StrokeCap::Round,
            usvg::LineCap::Square => StrokeCap::Square,
        },
        join: match source.linejoin() {
            usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => StrokeJoin::Miter,
            usvg::LineJoin::Round => StrokeJoin::Round,
            usvg::LineJoin::Bevel => StrokeJoin::Bevel,
        },
        dash: source.dasharray().map_or_else(Vec::new, |dash| {
            dash.iter().map(|d| f64::from(*d) * scale).collect()
        }),
    })
}

fn color(color: usvg::Color, opacity: f32) -> Color {
    let alpha = (opacity * 255.0).round() as u8;
    Color([color.red, color.green, color.blue, alpha])
}

fn stops(stops: &[usvg::Stop], opacity: f32) -> Vec<Stop> {
    stops
        .iter()
        .map(|stop| Stop {
            at: stop.offset().get(),
            color: color(stop.color(), stop.opacity().get() * opacity),
        })
        .collect()
}

/// `into` maps the gradient's user space to the node's; Newton wants fractions of its box.
fn paint(source: &usvg::Paint, opacity: f32, into: Affine, size: (f64, f64)) -> Option<Paint> {
    let fraction = |p: Point| {
        // A flat box has no fractions along its flat side.
        let part = |value: f64, side: f64| Some(value / side).filter(|f| f.is_finite());
        [
            part(p.x, size.0).unwrap_or(0.0),
            part(p.y, size.1).unwrap_or(0.0),
        ]
    };
    match source {
        usvg::Paint::Color(solid) => Some(Paint::Solid {
            color: color(*solid, opacity),
        }),
        usvg::Paint::LinearGradient(gradient) => {
            let into = into * affine(gradient.transform());
            let start = Point::new(f64::from(gradient.x1()), f64::from(gradient.y1()));
            let end = Point::new(f64::from(gradient.x2()), f64::from(gradient.y2()));
            let from = into * start;
            // Skewing turns the bands of color, so the end point has to stay square to them.
            let band = into * (start + (end - start).turn_90()) - from;
            let across = band.turn_90();
            let along = across * ((into * end - from).dot(across) / across.hypot2());
            let to = if along.is_finite() {
                from + along
            } else {
                into * end
            };
            Some(Paint::Linear {
                stops: stops(gradient.stops(), opacity),
                from: fraction(from),
                to: fraction(to),
            })
        }
        usvg::Paint::RadialGradient(gradient) => {
            let into = into * affine(gradient.transform());
            let center = Point::new(f64::from(gradient.cx()), f64::from(gradient.cy()));
            let radius = f64::from(gradient.r().get()) * into.determinant().abs().sqrt();
            let radius = radius / size.0.max(size.1);
            Some(Paint::Radial {
                stops: stops(gradient.stops(), opacity),
                center: fraction(into * center),
                radius: if radius.is_finite() { radius } else { 0.5 },
            })
        }
        usvg::Paint::Pattern(_) => None,
    }
}

fn picture(document: &mut Document, source: &usvg::Image) -> Option<Item> {
    let bytes = match source.kind() {
        usvg::ImageKind::JPEG(bytes)
        | usvg::ImageKind::PNG(bytes)
        | usvg::ImageKind::GIF(bytes)
        | usvg::ImageKind::WEBP(bytes) => bytes.to_vec(),
        usvg::ImageKind::SVG(_) => return None,
    };
    if !source.is_visible() {
        return None;
    }
    let transform = affine(source.abs_transform());
    let [a, b, c, d, ..] = transform.as_coeffs();
    let own = (
        f64::from(source.size().width()),
        f64::from(source.size().height()),
    );
    let center = transform * Point::new(own.0 / 2.0, own.1 / 2.0);
    let area = Rect::from_center_size(center, (own.0 * a.hypot(b), own.1 * c.hypot(d)));
    if !reachable(area) {
        return None;
    }
    // Too large or broken pictures are left out like any other unsupported part.
    let asset = document.add_asset(bytes).ok()?;
    let node = Node {
        name: named(source.id(), "Image"),
        rotation: b.atan2(a).to_degrees(),
        fills: vec![Paint::Image {
            asset,
            fit: ImageFit::Stretch,
            opacity: 1.0,
        }],
        ..boxed(Kind::Rectangle, area)
    };
    Some(Item {
        node,
        children: Vec::new(),
    })
}
