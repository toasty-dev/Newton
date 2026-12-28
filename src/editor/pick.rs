use vello_gpu::kurbo::{ParamCurveNearest, Point, Rect, Shape};

use crate::document::{Document, Kind, Node, NodeId, local};
use crate::geometry::{Along, fitted, overhang, silhouette};
use crate::layout::text::TextEngine;

/// Finds what is under a point, from the page's own child down to the innermost node.
pub fn chain_at(
    document: &Document,
    text: &mut TextEngine,
    page: NodeId,
    at: Point,
    reach: f64,
    skip: &[NodeId],
) -> Vec<NodeId> {
    let mut chain = Vec::new();
    if let Some(page) = document.node(page) {
        inside(document, text, page, at, reach, skip, &mut chain);
    }
    chain
}

/// `at` is in the parent's own coordinates.
fn inside(
    document: &Document,
    text: &mut TextEngine,
    parent: &Node,
    at: Point,
    reach: f64,
    skip: &[NodeId],
    chain: &mut Vec<NodeId>,
) -> bool {
    parent.children.iter().rev().any(|id| {
        let Some(node) = document.node(*id) else {
            return false;
        };
        if !node.visible || node.locked || skip.contains(id) {
            return false;
        }
        let at = local(node).inverse() * at;
        let letters = reach + overhang(document, node);
        let in_box = Rect::new(0.0, 0.0, node.width, node.height)
            .inflate(letters, letters)
            .contains(at);
        if node.clip && !in_box {
            return false;
        }
        chain.push(*id);
        let hit = inside(document, text, node, at, reach, skip, chain)
            || (in_box && touches(document, text, node, at, reach));
        if !hit {
            chain.pop();
        }
        hit
    })
}

fn touches(document: &Document, text: &mut TextEngine, node: &Node, at: Point, reach: f64) -> bool {
    match node.kind {
        Kind::Group => false,
        Kind::Ellipse | Kind::Path | Kind::Boolean | Kind::Line => {
            let shape = silhouette(document, node.id, text);
            let winding = shape.path.winding(at);
            let within = if shape.even_odd {
                winding % 2 != 0
            } else {
                winding != 0
            };
            let edge = reach + node.stroke.as_ref().map_or(0.0, |s| s.width / 2.0);
            (within && !node.fills.is_empty())
                || shape
                    .path
                    .segments()
                    .any(|segment| segment.nearest(at, 0.1).distance_sq <= edge * edge)
        }
        Kind::Text if node.outline.is_some() => {
            let path = fitted(node).unwrap_or_default().path;
            Along::closest_part(&path, at)
                .is_none_or(|part| part.away <= reach + overhang(document, node))
        }
        _ => true,
    }
}

/// Picks which node of a chain a click means: siblings of the selection first, then the
/// outermost useful node.
pub fn choose(document: &Document, chain: &[NodeId], selection: &[NodeId]) -> Option<NodeId> {
    let first = *chain.first()?;
    // Sections only gather things, so clicks go to what is in them.
    if chain.len() > 1 && document.node(first)?.kind == Kind::Section {
        return choose(document, &chain[1..], selection);
    }
    let parents: Vec<Option<NodeId>> = selection
        .iter()
        .filter_map(|id| document.node(*id))
        .map(|node| node.parent)
        .collect();
    let beside = chain.iter().rev().find(|id| {
        selection.contains(id)
            || document
                .node(**id)
                .is_some_and(|node| parents.contains(&node.parent))
    });
    let first = *chain.first()?;
    // A screen is mostly a backdrop, so clicks go to what is on it.
    if chain.len() > 1 && is_screen(document, first) {
        return beside
            .copied()
            .filter(|id| *id != first)
            .or_else(|| chain.get(1).copied());
    }
    beside.copied().or(Some(first))
}

pub fn is_screen(document: &Document, id: NodeId) -> bool {
    document.node(id).is_some_and(|node| {
        matches!(node.kind, Kind::Frame | Kind::VariantSet | Kind::Section)
            && !node.children.is_empty()
            && node
                .parent
                .and_then(|parent| document.node(parent))
                .is_some_and(|parent| matches!(parent.kind, Kind::Page | Kind::Section))
    })
}

/// One level further in than the current selection, for double clicks.
pub fn deeper(chain: &[NodeId], selection: &[NodeId]) -> Option<NodeId> {
    let at = chain.iter().rposition(|id| selection.contains(id));
    at.map_or_else(
        || chain.first().copied(),
        |place| chain.get(place + 1).copied(),
    )
}

/// The innermost frame under a point that new or dragged nodes can go into.
pub fn container_at(
    document: &Document,
    chain: &[NodeId],
    page: NodeId,
    moving: &[NodeId],
) -> NodeId {
    chain
        .iter()
        .take_while(|id| {
            !moving.contains(id)
                && document
                    .node(**id)
                    .is_some_and(|node| node.kind != Kind::Instance && node.kind != Kind::Boolean)
        })
        .filter(|id| {
            document.node(**id).is_some_and(|node| {
                matches!(node.kind, Kind::Frame | Kind::Component | Kind::Section)
            })
        })
        .last()
        .copied()
        .unwrap_or(page)
}

/// The innermost section under a point, the only thing besides the page another can go into.
pub fn section_at(document: &Document, chain: &[NodeId], page: NodeId) -> NodeId {
    let section = |id: &&NodeId| {
        document
            .node(**id)
            .is_some_and(|node| node.kind == Kind::Section)
    };
    chain
        .iter()
        .take_while(section)
        .last()
        .copied()
        .unwrap_or(page)
}

/// The shape under a point that text can run along. A boolean counts as one shape.
pub fn path_at(document: &Document, chain: &[NodeId]) -> Option<NodeId> {
    let node = |id: &NodeId| document.node(*id);
    chain
        .iter()
        .copied()
        .find(|id| node(id).is_some_and(|node| node.kind == Kind::Boolean))
        .or_else(|| chain.last().copied())
        .filter(|id| node(id).is_some_and(|n| n.kind.carries_text() && n.source.is_none()))
}

/// Unlocked, visible nodes touching a dragged rectangle.
pub fn touching(document: &Document, page: NodeId, area: Rect) -> Vec<NodeId> {
    let mut found = Vec::new();
    let Some(page) = document.node(page) else {
        return found;
    };
    let usable = |id: &NodeId| {
        document
            .node(*id)
            .is_some_and(|node| node.visible && !node.locked)
    };
    let hits = |id: &NodeId| {
        document.bounds(*id).is_some_and(|own| {
            own.x0 <= area.x1 && own.x1 >= area.x0 && own.y0 <= area.y1 && own.y1 >= area.y0
        })
    };
    for id in page.children.iter().filter(|id| usable(id) && hits(id)) {
        let covered = document.bounds(*id).is_some_and(|own| {
            area.x0 <= own.x0 && area.y0 <= own.y0 && area.x1 >= own.x1 && area.y1 >= own.y1
        });
        let section = document
            .node(*id)
            .is_some_and(|node| node.kind == Kind::Section);
        if section && !covered {
            found.extend(touching(document, *id, area));
        } else if is_screen(document, *id) && !covered {
            let children = document.node(*id).map(|node| node.children.clone());
            found.extend(
                children
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|id| usable(id) && hits(id)),
            );
        } else {
            found.push(*id);
        }
    }
    found
}
