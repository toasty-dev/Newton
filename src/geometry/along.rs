use parley::Layout;
use vello_gpu::kurbo::{Affine, BezPath, PathEl, Point, Rect, Vec2, flatten};

use crate::document::{Node, TextAlign, TextVertical};

/// Fine enough that neighbouring letters turn smoothly.
const FLATNESS: f64 = 0.0005;

/// Bends a line of text along a path. Text too long for an open path runs straight on, so
/// nothing that was typed disappears.
#[derive(Clone, Debug)]
pub struct Along {
    points: Vec<Point>,
    /// How far along the path each point is.
    lengths: Vec<f64>,
    closed: bool,
    /// Where on the path the line's left end goes.
    start: f64,
    width: f64,
    /// The height in the line that lies on the path.
    level: f64,
}

/// One stretch of a path, and where a point is beside it.
#[derive(Clone, Debug)]
pub struct Part {
    pub path: BezPath,
    pub closed: bool,
    /// How far along the point is, 0 to 1.
    pub fraction: f64,
    /// How far from the path the point is.
    pub away: f64,
}

impl Along {
    /// `None` for text without a usable path.
    pub fn new(node: &Node, layout: &Layout<()>) -> Option<Self> {
        let text = node.text.as_ref()?;
        let (mut points, closed) = first_part(&super::fitted(node)?.path);
        if text.path_flip {
            points.reverse();
        }
        let mut along = Self::through(points, closed)?;
        let total = along.total();
        // On a closed shape a flip keeps the text where it is.
        let fraction = if closed && text.path_flip {
            1.0 - text.path_start
        } else {
            text.path_start
        };
        let from = fraction * total;
        let width = f64::from(layout.width());
        along.width = width;
        along.start = match (text.align, closed) {
            (TextAlign::Left | TextAlign::Justify, _) => from,
            (TextAlign::Center, true) => from - width / 2.0,
            (TextAlign::Center, false) => f64::midpoint(from, total) - width / 2.0,
            (TextAlign::Right, true) => from - width,
            (TextAlign::Right, false) => total - width,
        };
        let line = layout.lines().next()?;
        let baseline = f64::from(line.metrics().baseline);
        let (ascent, descent) = line.runs().next().map_or((0.0, 0.0), |run| {
            let metrics = run.font_metrics();
            (f64::from(metrics.ascent), f64::from(metrics.descent))
        });
        along.level = match text.vertical {
            TextVertical::Top => baseline,
            TextVertical::Middle => baseline - (ascent - descent) / 2.0,
            TextVertical::Bottom => baseline - ascent,
        };
        Some(along)
    }

    fn through(mut points: Vec<Point>, closed: bool) -> Option<Self> {
        points.dedup_by(|a, b| a.distance(*b) < 1e-9);
        let mut lengths = vec![0.0];
        let mut total = 0.0;
        for pair in points.windows(2) {
            total += pair[0].distance(pair[1]);
            lengths.push(total);
        }
        (total > 1e-6 && total.is_finite()).then_some(Self {
            points,
            lengths,
            closed,
            start: 0.0,
            width: 0.0,
            level: 0.0,
        })
    }

    fn total(&self) -> f64 {
        self.lengths.last().copied().unwrap_or_default()
    }

    /// The point some way along the path, and the direction there.
    fn at(&self, distance: f64) -> (Point, Vec2) {
        let distance = if self.closed {
            distance.rem_euclid(self.total())
        } else {
            distance
        };
        let next = self
            .lengths
            .partition_point(|length| *length <= distance)
            .clamp(1, self.points.len() - 1);
        let (from, to) = (self.points[next - 1], self.points[next]);
        let direction = (to - from).normalize();
        (
            from + direction * (distance - self.lengths[next - 1]),
            direction,
        )
    }

    /// Moves what is around `x` in the line of text to its place on the path.
    pub fn place(&self, x: f64) -> Affine {
        let (at, direction) = self.at(self.start + x);
        Affine::translate(at.to_vec2())
            * Affine::rotate(direction.atan2())
            * Affine::translate((-x, -self.level))
    }

    /// A box in the line of text, curved to follow the path.
    pub fn bend(&self, area: Rect) -> BezPath {
        let steps = (area.width() / 2.0).ceil().clamp(1.0, 2000.0) as u32;
        let across = |step: u32| {
            let x = area
                .width()
                .mul_add(f64::from(step) / f64::from(steps), area.x0);
            (self.place(x), x)
        };
        let top = (0..=steps)
            .map(across)
            .map(|(to, x)| to * Point::new(x, area.y0));
        let bottom = (0..=steps).rev().map(across);
        let points = top.chain(bottom.map(|(to, x)| to * Point::new(x, area.y1)));
        let mut path = BezPath::new();
        for (index, point) in points.enumerate() {
            if index == 0 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
        path.close_path();
        path
    }

    /// Where a point beside the path is in the line of text, and how far it is from the path.
    pub fn locate(&self, at: Point) -> (Point, f64) {
        let (length, away) = self.nearest(at);
        let mut x = length - self.start;
        if self.closed {
            x = x.rem_euclid(self.total());
            // The gap between the text's end and its start belongs to whichever is closer.
            if x > f64::midpoint(self.width, self.total()) {
                x -= self.total();
            }
        }
        (Point::new(x, self.level), away)
    }

    fn nearest(&self, at: Point) -> (f64, f64) {
        let mut best = (0.0, f64::INFINITY);
        for (pair, length) in self.points.windows(2).zip(&self.lengths) {
            let span = pair[1] - pair[0];
            let part = ((at - pair[0]).dot(span) / span.hypot2()).clamp(0.0, 1.0);
            let away = at.distance(pair[0] + span * part);
            if away < best.1 {
                best = (span.hypot().mul_add(part, *length), away);
            }
        }
        best
    }

    /// The part of a path closest to a point.
    pub fn closest_part(path: &BezPath, at: Point) -> Option<Part> {
        let mut parts: Vec<BezPath> = Vec::new();
        for element in path.elements() {
            if matches!(element, PathEl::MoveTo(_)) || parts.is_empty() {
                parts.push(BezPath::new());
            }
            if let Some(part) = parts.last_mut() {
                part.push(*element);
            }
        }
        parts
            .into_iter()
            .filter_map(|part| {
                let (points, closed) = first_part(&part);
                let along = Self::through(points, closed)?;
                let (length, away) = along.nearest(at);
                Some(Part {
                    path: part,
                    closed,
                    fraction: length / along.total(),
                    away,
                })
            })
            .min_by(|a, b| a.away.total_cmp(&b.away))
    }
}

/// The first stretch of a path as points, and whether it ends where it began.
fn first_part(path: &BezPath) -> (Vec<Point>, bool) {
    let mut points: Vec<Point> = Vec::new();
    let mut closed = false;
    let mut over = false;
    flatten(path, FLATNESS, |element| match element {
        _ if over => {}
        PathEl::MoveTo(at) if points.is_empty() => points.push(at),
        PathEl::MoveTo(_) => over = true,
        PathEl::LineTo(at) => points.push(at),
        PathEl::ClosePath => {
            points.extend(points.first().copied());
            closed = true;
            over = true;
        }
        _ => {}
    });
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        closed |= points.len() > 2 && first.distance(*last) < 1e-6;
    }
    (points, closed)
}
