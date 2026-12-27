use vello_gpu::kurbo::Rect;

use crate::document::{Document, NodeId};

/// A line shown while something is aligned with something else.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guide {
    pub vertical: bool,
    pub at: f64,
    pub from: f64,
    pub to: f64,
}

/// Boxes worth lining up with: what shares a parent with the moving nodes, and that parent.
pub fn targets(document: &Document, parent: NodeId, moving: &[NodeId]) -> Vec<Rect> {
    let Some(node) = document.node(parent) else {
        return Vec::new();
    };
    let own = (node.parent.is_some())
        .then(|| document.bounds(parent))
        .flatten();
    node.children
        .iter()
        .filter(|id| !moving.contains(id))
        .filter(|id| document.node(**id).is_some_and(|node| node.visible))
        .filter_map(|id| document.bounds(*id))
        .chain(own)
        .collect()
}

const fn lines(area: Rect, vertical: bool) -> [f64; 3] {
    if vertical {
        [area.x0, f64::midpoint(area.x0, area.x1), area.x1]
    } else {
        [area.y0, f64::midpoint(area.y0, area.y1), area.y1]
    }
}

/// The smallest shift that lines up one of `own` with a target, within `reach`.
fn closest(own: &[f64], targets: &[Rect], vertical: bool, reach: f64) -> Option<f64> {
    targets
        .iter()
        .flat_map(|target| lines(*target, vertical))
        .flat_map(|line| own.iter().map(move |mine| line - mine))
        .filter(|shift| shift.abs() <= reach)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

/// How far to move so the box lines up. `edges` says which of its lines may snap.
pub fn shift(
    area: Rect,
    targets: &[Rect],
    reach: f64,
    across: &[usize],
    down: &[usize],
) -> (Option<f64>, Option<f64>) {
    let pick = |vertical, which: &[usize]| {
        let own = lines(area, vertical);
        let own: Vec<f64> = which.iter().map(|index| own[*index]).collect();
        closest(&own, targets, vertical, reach)
    };
    (pick(true, across), pick(false, down))
}

/// Every line the box now shares with a target.
pub fn guides(area: Rect, targets: &[Rect]) -> Vec<Guide> {
    let mut found: Vec<Guide> = Vec::new();
    for vertical in [true, false] {
        for mine in lines(area, vertical) {
            let mut reach: Option<(f64, f64)> = None;
            for target in targets {
                if lines(*target, vertical)
                    .iter()
                    .any(|line| (line - mine).abs() < 0.01)
                {
                    let (from, to) = if vertical {
                        (target.y0.min(area.y0), target.y1.max(area.y1))
                    } else {
                        (target.x0.min(area.x0), target.x1.max(area.x1))
                    };
                    reach = Some(reach.map_or((from, to), |(a, b)| (a.min(from), b.max(to))));
                }
            }
            if let Some((from, to)) = reach {
                found.push(Guide {
                    vertical,
                    at: mine,
                    from,
                    to,
                });
            }
        }
    }
    found
}

/// Whole pixels, for whatever didn't line up with anything.
pub fn tidy(position: f64, shift: Option<f64>) -> f64 {
    shift.map_or_else(|| position.round(), |shift| position + shift)
}
