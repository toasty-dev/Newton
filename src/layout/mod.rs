pub mod text;

use taffy::prelude::*;
use vello_gpu::kurbo::Rect as Box2;

use self::text::TextEngine;
use crate::document::{
    self, Direction, Distribute, Document, Kind, Node, NodeId, Sizing, TextStyle, local,
};

struct Leaf {
    content: String,
    style: TextStyle,
}

/// Lays out everything under `root`: auto layout, text that sizes itself, and groups.
pub(crate) fn arrange(document: &mut Document, root: NodeId, text: &mut TextEngine) {
    let Some(node) = document.node(root) else {
        return;
    };
    if node.kind == Kind::Text {
        fit_text(document, root, text);
        return;
    }
    if node.layout.is_some() {
        solve(document, root, text);
        return;
    }
    let fits = node.kind.fits_children();
    for child in node.children.clone() {
        arrange(document, child, text);
    }
    if fits {
        fit_children(document, root);
    }
}

fn fit_text(document: &mut Document, id: NodeId, text: &mut TextEngine) {
    let Some(node) = document.node(id) else {
        return;
    };
    if !node.is_block_text() {
        return;
    }
    let Some(content) = &node.text else { return };
    let style = document.text_style(content);
    let free = node.sizing_x == Sizing::Hug;
    if !free && node.sizing_y != Sizing::Hug {
        return;
    }
    let (width, height) = text.measure(&content.content, style, (!free).then_some(node.width));
    let width = if free { width } else { node.width };
    let height = if node.sizing_y == Sizing::Hug {
        height
    } else {
        node.height
    };
    place(document, id, None, (width, height));
}

/// Shrinks or grows a group to its children without moving them on the page.
fn fit_children(document: &mut Document, id: NodeId) {
    let Some(node) = document.node(id) else {
        return;
    };
    let children = node.children.clone();
    let Some(area) = children
        .iter()
        .filter_map(|c| document.node(*c))
        .map(|c| local(c).transform_rect_bbox(Box2::new(0.0, 0.0, c.width, c.height)))
        .reduce(|a, b| a.union(b))
    else {
        return;
    };
    let same = |a: f64, b: f64| (a - b).abs() < 1e-6;
    if same(area.x0, 0.0)
        && same(area.y0, 0.0)
        && same(area.width(), node.width)
        && same(area.height(), node.height)
    {
        return;
    }
    // Rotation turns around the center, so the new center has to be found through the old one.
    let center = local(node) * area.center();
    if let Some(node) = document.raw(id) {
        node.width = area.width();
        node.height = area.height();
        node.x = center.x - area.width() / 2.0;
        node.y = center.y - area.height() / 2.0;
    }
    for child in children {
        if let Some(child) = document.raw(child) {
            child.x -= area.x0;
            child.y -= area.y0;
        }
    }
}

/// Writes a new place, moving contents along when the size changed.
fn place(document: &mut Document, id: NodeId, at: Option<(f64, f64)>, size: (f64, f64)) {
    let Some(node) = document.node(id) else {
        return;
    };
    let differs = |a: f64, b: f64| (a - b).abs() > 1e-3;
    if differs(node.width, size.0) || differs(node.height, size.1) {
        document.stretch(id, size.0, size.1);
    }
    if let Some((x, y)) = at
        && let Some(node) = document.node(id)
        && (differs(node.x, x) || differs(node.y, y))
        && let Some(node) = document.raw(id)
    {
        (node.x, node.y) = (x, y);
    }
}

fn solve(document: &mut Document, root: NodeId, text: &mut TextEngine) {
    let mut tree: TaffyTree<Leaf> = TaffyTree::new();
    let mut placed = Vec::new();
    let Ok(top) = branch(document, root, None, &mut tree, &mut placed, text) else {
        return;
    };
    let solved = tree.compute_layout_with_measure(
        top,
        Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        },
        |inputs, _, leaf, style| {
            let size = |known: Size<Option<f32>>, available: Size<AvailableSpace>| {
                let Some(leaf) = leaf else { return Size::ZERO };
                let wrap = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                });
                let (width, height) = text.measure(&leaf.content, &leaf.style, wrap.map(f64::from));
                Size {
                    width: known.width.unwrap_or(width as f32),
                    height: known.height.unwrap_or(height as f32),
                }
            };
            taffy::compute_leaf_layout(inputs, style, |_, _| 0.0, size)
        },
    );
    if solved.is_err() {
        return;
    }
    let mut inside = Vec::new();
    for (id, slot) in placed {
        let (Ok(result), Some(node)) = (tree.layout(slot), document.node(id)) else {
            continue;
        };
        // Fixed sizes keep their fractions; only solved ones take the rounded result.
        let parent = (id != root)
            .then(|| node.parent.and_then(|p| document.node(p)))
            .flatten();
        let fixed = (
            holds(node, parent, node.sizing_x),
            holds(node, parent, node.sizing_y),
        );
        let size = (
            if fixed.0 {
                node.width
            } else {
                f64::from(result.size.width)
            },
            if fixed.1 {
                node.height
            } else {
                f64::from(result.size.height)
            },
        );
        let at = (id != root).then(|| (f64::from(result.location.x), f64::from(result.location.y)));
        let plain = node.layout.is_none() && !node.kind.fits_children();
        let floating: Vec<NodeId> = node
            .children
            .iter()
            .copied()
            .filter(|c| node.layout.is_some() && document.node(*c).is_some_and(|c| c.floating))
            .collect();
        place(document, id, at, size);
        if plain && node_has_children(document, id) {
            inside.push(id);
        }
        inside.extend(floating);
    }
    for id in inside {
        arrange(document, id, text);
    }
}

fn node_has_children(document: &Document, id: NodeId) -> bool {
    document.node(id).is_some_and(|n| !n.children.is_empty())
}

/// Whether an axis keeps the node's own number instead of a solved one.
fn holds(node: &Node, parent: Option<&Node>, sizing: Sizing) -> bool {
    match sizing {
        Sizing::Fixed => true,
        Sizing::Hug => node.layout.is_none() && !node.is_block_text(),
        Sizing::Fill => parent.is_none(),
    }
}

fn branch(
    document: &mut Document,
    id: NodeId,
    parent: Option<Direction>,
    tree: &mut TaffyTree<Leaf>,
    placed: &mut Vec<(NodeId, taffy::NodeId)>,
    text: &mut TextEngine,
) -> Result<taffy::NodeId, taffy::TaffyError> {
    if document.node(id).is_some_and(|n| n.kind.fits_children()) {
        // A group's size comes from its contents, so those have to settle first.
        arrange(document, id, text);
    }
    let Some(node) = document.node(id).cloned() else {
        return tree.new_leaf(Style::default());
    };
    let mut style = Style {
        flex_shrink: 0.0,
        ..Style::default()
    };
    let axes = [
        (Direction::Row, node.sizing_x, node.width),
        (Direction::Column, node.sizing_y, node.height),
    ];
    for (axis, sizing, own) in axes {
        let hugs = node.layout.is_some() || node.is_block_text();
        let size = match (sizing, parent) {
            (Sizing::Fill, Some(direction)) => {
                if direction == axis {
                    style.flex_grow = 1.0;
                    style.flex_shrink = 1.0;
                    style.flex_basis = length(0.0);
                    match axis {
                        Direction::Row => style.min_size.width = length(0.0),
                        Direction::Column => style.min_size.height = length(0.0),
                    }
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                }
                auto()
            }
            (Sizing::Hug, _) if hugs => auto(),
            _ => length(own as f32),
        };
        match axis {
            Direction::Row => style.size.width = size,
            Direction::Column => style.size.height = size,
        }
    }
    let slot = if let Some(auto) = node.layout {
        let [top, right, bottom, left] = auto.padding.map(|side| length(side.max(0.0) as f32));
        style.display = Display::Flex;
        style.flex_direction = match auto.direction {
            Direction::Row => FlexDirection::Row,
            Direction::Column => FlexDirection::Column,
        };
        style.flex_wrap = if auto.wrap {
            FlexWrap::Wrap
        } else {
            FlexWrap::NoWrap
        };
        style.padding = Rect {
            left,
            right,
            top,
            bottom,
        };
        style.gap = Size::length(auto.gap.max(0.0) as f32);
        style.justify_content = match auto.distribute {
            Distribute::Start => JustifyContent::START,
            Distribute::Center => JustifyContent::CENTER,
            Distribute::End => JustifyContent::END,
            Distribute::SpaceBetween => JustifyContent::SPACE_BETWEEN,
        };
        style.align_items = match auto.align {
            document::Align::Start => AlignItems::START,
            document::Align::Center => AlignItems::CENTER,
            document::Align::End => AlignItems::END,
        };
        if auto.wrap {
            style.align_content = AlignContent::START;
        }
        let mut children = Vec::new();
        for child in &node.children {
            let skipped = document
                .node(*child)
                .is_none_or(|c| c.floating || !c.visible);
            if !skipped {
                children.push(branch(
                    document,
                    *child,
                    Some(auto.direction),
                    tree,
                    placed,
                    text,
                )?);
            }
        }
        tree.new_with_children(style, &children)?
    } else if let Some(content) = &node.text {
        let leaf = Leaf {
            content: content.content.clone(),
            style: document.text_style(content).clone(),
        };
        tree.new_leaf_with_context(style, leaf)?
    } else {
        tree.new_leaf(style)?
    };
    placed.push((id, slot));
    Ok(slot)
}
