//! Works out which part of a page looks different after an edit.

use std::collections::HashSet;

use vello_gpu::kurbo::Rect;

use super::painter::reach;
use crate::document::{Document, Effect, Kind, Node, NodeId, Sizing, local};
use crate::geometry::text_layout;
use crate::layout::text::TextEngine;

/// Beyond this many changed nodes, comparing costs more than drawing everything.
const MOST: usize = 1000;

/// The area of the page to draw again, or nothing when that is all of it. No change at all gives
/// an empty area.
pub fn damage(
    before: &Document,
    after: &Document,
    page: NodeId,
    text: &mut TextEngine,
) -> Option<Rect> {
    if before.colors != after.colors || before.text_styles != after.text_styles {
        return None;
    }
    let changed = after.differing(before);
    if changed.len() > MOST {
        return None;
    }
    let mut area: Option<Rect> = None;
    for document in [before, after] {
        let mut seen = HashSet::new();
        for id in &changed {
            if document.page_of(*id) != Some(page) {
                continue;
            }
            if *id == page {
                if !same_order(before.node(page)?, after.node(page)?) {
                    return None;
                }
                continue;
            }
            let root = outermost_look(document, *id);
            if seen.insert(root)
                && let Some(own) = on_page(document, text, root)
            {
                area = Some(area.map_or(own, |area| area.union(own)));
            }
        }
    }
    Some(area.unwrap_or(Rect::ZERO))
}

/// Whether anything on the page shows what is behind it, which needs the whole page drawn in order.
pub fn looks_behind(document: &Document, page: NodeId) -> bool {
    document.subtree(page).iter().any(|id| {
        document.node(*id).is_some_and(|node| {
            node.effects
                .iter()
                .any(|effect| matches!(effect, Effect::BackgroundBlur { .. } | Effect::Glass(_)))
        })
    })
}

/// Whether what stayed on the page kept its order. What came or went counts as changed itself.
fn same_order(before: &Node, after: &Node) -> bool {
    let (old, new): (HashSet<_>, HashSet<_>) = (
        before.children.iter().collect(),
        after.children.iter().collect(),
    );
    before
        .children
        .iter()
        .filter(|id| new.contains(id))
        .eq(after.children.iter().filter(|id| old.contains(id)))
}

/// The outermost node whose look depends on this one: shadows and blurs follow what they hold.
fn outermost_look(document: &Document, id: NodeId) -> NodeId {
    document
        .ancestors(id)
        .filter(|node| !node.effects.is_empty() || node.kind == Kind::Boolean)
        .last()
        .map_or(id, |node| node.id)
}

fn on_page(document: &Document, text: &mut TextEngine, id: NodeId) -> Option<Rect> {
    let node = document.node(id)?;
    let parent = node.parent.map(|parent| document.world(parent));
    let own = painted(document, text, node)?;
    Some((parent.unwrap_or_default() * local(node)).transform_rect_bbox(own))
}

/// Everything a node and its contents paint, in its own coordinates.
fn painted(document: &Document, text: &mut TextEngine, node: &Node) -> Option<Rect> {
    if !node.visible {
        return None;
    }
    let mut area = body(document, node, text);
    if !node.clip {
        for child in node.children.iter().filter_map(|id| document.node(*id)) {
            if let Some(own) = painted(document, text, child) {
                area = area.union(local(child).transform_rect_bbox(own));
            }
        }
    }
    Some(reach(document, node, area))
}

/// What a node covers before strokes and effects. Letters and outlines can leave its box.
pub(super) fn body(document: &Document, node: &Node, text: &mut TextEngine) -> Rect {
    let own = Rect::new(0.0, 0.0, node.width, node.height);
    if let Some(outline) = &node.outline {
        let fit = |size: f64, view: f64| if view > 0.0 { size / view } else { 1.0 };
        let (x, y) = (
            fit(node.width, outline.view[0]),
            fit(node.height, outline.view[1]),
        );
        let path = outline.path.control_box();
        return own.union(Rect::new(
            path.x0 * x,
            path.y0 * y,
            path.x1 * x,
            path.y1 * y,
        ));
    }
    let Some(content) = node.text.as_ref().filter(|_| node.kind == Kind::Text) else {
        return own;
    };
    let size = document.text_style(content).size;
    let fits = node.sizing_x == Sizing::Hug && node.sizing_y == Sizing::Hug;
    let area = if fits {
        own
    } else {
        let (layout, shift) = text_layout(document, node, text);
        let lines = Rect::new(
            0.0,
            shift,
            layout.width().into(),
            shift + f64::from(layout.height()),
        );
        own.union(lines)
    };
    area.inflate(size, size)
}
