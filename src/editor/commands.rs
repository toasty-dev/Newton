use std::sync::Arc;

use eframe::egui::{Context, Key, KeyboardShortcut, Modifiers};
use vello_gpu::kurbo::{Affine, Point, Rect, Vec2};

use super::state::{Request, State, Tool, View};
use crate::document::{
    AutoLayout, BooleanOperation, Direction, Document, Kind, Node, NodeId, Outline, Problem,
    Sizing, problem,
};
use crate::geometry::{Silhouette, silhouette};
use crate::mcp::workspace::Workspace;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Front,
    Forward,
    Backward,
    Back,
}

/// Everything reachable from a menu, a button or a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Undo,
    Redo,
    Copy,
    Cut,
    Paste,
    Duplicate,
    Delete,
    SelectAll,
    Group,
    Ungroup,
    Frame,
    AutoLayout,
    Component,
    Variants,
    Detach,
    Order(Step),
    Align(Side),
    Distribute(Direction),
    Combine(BooleanOperation),
    Flatten,
    Hide,
    Lock,
    ZoomIn,
    ZoomOut,
    ZoomActual,
    ZoomFit,
    ZoomSelection,
    Save,
    SaveAs,
    Open,
    Play,
}

const PLAIN: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;
const SHIFT: Modifiers = Modifiers::SHIFT;
const CTRL_SHIFT: Modifiers = CTRL.plus(SHIFT);
const CTRL_ALT: Modifiers = CTRL.plus(Modifiers::ALT);

const fn keys(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(modifiers, key)
}

/// Longer combinations first, since egui lets Ctrl+Shift+G also match Ctrl+G.
const SHORTCUTS: [(Command, KeyboardShortcut); 28] = [
    (Command::Redo, keys(CTRL_SHIFT, Key::Z)),
    (Command::Ungroup, keys(CTRL_SHIFT, Key::G)),
    (Command::Frame, keys(CTRL_ALT, Key::G)),
    (Command::Component, keys(CTRL_ALT, Key::K)),
    (Command::Detach, keys(CTRL_ALT, Key::B)),
    (Command::SaveAs, keys(CTRL_SHIFT, Key::S)),
    (Command::Hide, keys(CTRL_SHIFT, Key::H)),
    (Command::Lock, keys(CTRL_SHIFT, Key::L)),
    (
        Command::Order(Step::Front),
        keys(CTRL_SHIFT, Key::CloseBracket),
    ),
    (
        Command::Order(Step::Back),
        keys(CTRL_SHIFT, Key::OpenBracket),
    ),
    (Command::Undo, keys(CTRL, Key::Z)),
    (Command::Redo, keys(CTRL, Key::Y)),
    (Command::Duplicate, keys(CTRL, Key::D)),
    (Command::SelectAll, keys(CTRL, Key::A)),
    (Command::Group, keys(CTRL, Key::G)),
    (Command::Flatten, keys(CTRL, Key::E)),
    (Command::Order(Step::Forward), keys(CTRL, Key::CloseBracket)),
    (Command::Order(Step::Backward), keys(CTRL, Key::OpenBracket)),
    (Command::Save, keys(CTRL, Key::S)),
    (Command::Open, keys(CTRL, Key::O)),
    (Command::Play, keys(CTRL, Key::Enter)),
    (Command::ZoomActual, keys(CTRL, Key::Num0)),
    (Command::AutoLayout, keys(SHIFT, Key::A)),
    (Command::ZoomFit, keys(SHIFT, Key::Num1)),
    (Command::ZoomSelection, keys(SHIFT, Key::Num2)),
    (Command::Delete, keys(PLAIN, Key::Delete)),
    (Command::Delete, keys(PLAIN, Key::Backspace)),
    (Command::ZoomOut, keys(CTRL, Key::Minus)),
];

const TOOLS: [(Tool, KeyboardShortcut); 11] = [
    (Tool::Select, keys(PLAIN, Key::V)),
    (Tool::Scale, keys(PLAIN, Key::K)),
    (Tool::Hand, keys(PLAIN, Key::H)),
    (Tool::Frame, keys(PLAIN, Key::F)),
    (Tool::Section, keys(SHIFT, Key::S)),
    (Tool::Rectangle, keys(PLAIN, Key::R)),
    (Tool::Ellipse, keys(PLAIN, Key::O)),
    (Tool::Line, keys(PLAIN, Key::L)),
    (Tool::Text, keys(PLAIN, Key::T)),
    (Tool::PathText, keys(SHIFT, Key::T)),
    (Tool::Pen, keys(PLAIN, Key::P)),
];

pub fn tool_key(ctx: &Context, tool: Tool) -> String {
    TOOLS
        .iter()
        .find(|(other, _)| *other == tool)
        .map_or_else(String::new, |(_, keys)| ctx.format_shortcut(keys))
}

impl Command {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Paste => "Paste",
            Self::Duplicate => "Duplicate",
            Self::Delete => "Delete",
            Self::SelectAll => "Select all",
            Self::Group => "Group",
            Self::Ungroup => "Ungroup",
            Self::Frame => "Wrap in frame",
            Self::AutoLayout => "Auto layout",
            Self::Component => "Create component",
            Self::Variants => "Combine as variants",
            Self::Detach => "Detach from component",
            Self::Order(Step::Front) => "Bring to front",
            Self::Order(Step::Forward) => "Bring forward",
            Self::Order(Step::Backward) => "Send backward",
            Self::Order(Step::Back) => "Send to back",
            Self::Align(Side::Left) => "Align left",
            Self::Align(Side::CenterX) => "Align horizontal centers",
            Self::Align(Side::Right) => "Align right",
            Self::Align(Side::Top) => "Align top",
            Self::Align(Side::CenterY) => "Align vertical centers",
            Self::Align(Side::Bottom) => "Align bottom",
            Self::Distribute(Direction::Row) => "Even horizontal gaps",
            Self::Distribute(Direction::Column) => "Even vertical gaps",
            Self::Combine(BooleanOperation::Union) => "Unite",
            Self::Combine(BooleanOperation::Subtract) => "Subtract",
            Self::Combine(BooleanOperation::Intersect) => "Intersect",
            Self::Combine(BooleanOperation::Exclude) => "Exclude",
            Self::Flatten => "Flatten to vector",
            Self::Hide => "Show or hide",
            Self::Lock => "Lock or unlock",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ZoomActual => "Zoom to 100%",
            Self::ZoomFit => "Zoom to fit",
            Self::ZoomSelection => "Zoom to selection",
            Self::Save => "Save",
            Self::SaveAs => "Save as",
            Self::Open => "Open",
            Self::Play => "Play prototype",
        }
    }

    pub fn shortcut(self, ctx: &Context) -> String {
        match self {
            Self::Copy => ctx.format_shortcut(&keys(CTRL, Key::C)),
            Self::Cut => ctx.format_shortcut(&keys(CTRL, Key::X)),
            Self::Paste => ctx.format_shortcut(&keys(CTRL, Key::V)),
            _ => SHORTCUTS
                .iter()
                .find(|(command, _)| *command == self)
                .map_or_else(String::new, |(_, keys)| {
                    let text = ctx.format_shortcut(keys);
                    let text = text.replace("OpenBracket", "[");
                    text.replace("CloseBracket", "]")
                }),
        }
    }

    pub fn applies(self, workspace: &Workspace) -> bool {
        let document = workspace.session.document();
        let picked: Vec<&Node> = workspace
            .selection
            .iter()
            .filter_map(|id| document.node(*id))
            .collect();
        let one = (picked.len() == 1).then(|| picked[0]);
        let owned = |node: &Node| node.source.is_none();
        let free = !picked.is_empty() && picked.iter().all(|node| owned(node));
        // Sections only go on a page, so nothing can be wrapped around them.
        let wraps = free && picked.iter().all(|node| node.kind != Kind::Section);
        match self {
            Self::Undo => workspace.session.can_undo(),
            Self::Redo => workspace.session.can_redo(),
            Self::Copy | Self::Hide | Self::Lock | Self::ZoomSelection => !picked.is_empty(),
            Self::Cut | Self::Duplicate | Self::Delete | Self::Order(_) => free,
            Self::Group | Self::Frame => wraps,
            Self::AutoLayout => {
                wraps && one.is_none_or(|node| node.layout.is_none() && node.kind != Kind::Instance)
            }
            Self::Component => {
                wraps
                    && picked
                        .iter()
                        .all(|node| !matches!(node.kind, Kind::Component | Kind::VariantSet))
            }
            Self::Variants => {
                picked.len() > 1 && picked.iter().all(|node| node.kind == Kind::Component)
            }
            Self::Ungroup => one.is_some_and(|n| {
                owned(n)
                    && matches!(
                        n.kind,
                        Kind::Group | Kind::Boolean | Kind::Frame | Kind::Section
                    )
                    && !n.children.is_empty()
            }),
            Self::Detach => one.is_some_and(|n| owned(n) && n.kind == Kind::Instance),
            Self::Align(_) => {
                free && (picked.len() > 1
                    || one.is_some_and(|node| {
                        node.parent
                            .and_then(|p| document.node(p))
                            .is_some_and(|p| p.kind.is_frame() && p.layout.is_none())
                    }))
            }
            Self::Distribute(_) => free && picked.len() > 2,
            Self::Combine(_) => {
                wraps
                    && picked.len() > 1
                    && picked.iter().all(|node| {
                        !node.kind.is_frame() && !matches!(node.kind, Kind::Group | Kind::Line)
                    })
            }
            Self::Flatten => one.is_some_and(|node| {
                owned(node)
                    && matches!(
                        node.kind,
                        Kind::Boolean | Kind::Rectangle | Kind::Ellipse | Kind::Text
                    )
            }),
            Self::Paste
            | Self::SelectAll
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomActual
            | Self::ZoomFit
            | Self::Save
            | Self::SaveAs
            | Self::Open
            | Self::Play => true,
        }
    }

    pub fn run(self, state: &mut State, workspace: &mut Workspace) {
        if !self.applies(workspace) {
            return;
        }
        let ids = workspace.selection.clone();
        let middle = state.view.area.center();
        match self {
            Self::Undo | Self::Redo => {
                if self == Self::Undo {
                    workspace.session.undo();
                } else {
                    workspace.session.redo();
                }
                workspace.tidy();
            }
            Self::ZoomIn => state.view.zoom_to(state.view.zoom * 1.25, middle),
            Self::ZoomOut => state.view.zoom_to(state.view.zoom / 1.25, middle),
            Self::ZoomActual => state.view.zoom_to(1.0, middle),
            Self::ZoomFit => state.fit = true,
            Self::ZoomSelection => {
                if let Some(area) = workspace.session.document().bounds_of(&ids) {
                    state.view.show(area, View::CLOSEST);
                }
            }
            Self::Save => state.requests.push(Request::Save),
            Self::SaveAs => state.requests.push(Request::SaveAs),
            Self::Open => state.requests.push(Request::PickFile),
            Self::Play => state.requests.push(Request::Play),
            Self::Copy => state.clipboard = workspace.session.document().copy(&ids),
            Self::Cut => {
                Self::Copy.run(state, workspace);
                Self::Delete.run(state, workspace);
            }
            Self::Paste => paste(state, workspace),
            Self::SelectAll => {
                let document = workspace.session.document();
                let parent = ids
                    .first()
                    .and_then(|id| document.node(*id))
                    .and_then(|node| node.parent)
                    .unwrap_or(workspace.page);
                let all = document.node(parent).map(|p| p.children.clone());
                state.select(workspace, all.unwrap_or_default());
            }
            _ => self.change(state, workspace, &ids),
        }
    }

    fn change(self, state: &mut State, workspace: &mut Workspace, ids: &[NodeId]) {
        let shape = (self == Self::Flatten).then(|| {
            let document = Arc::clone(workspace.session.document());
            silhouette(&document, ids[0], &mut workspace.session.text)
        });
        let result = workspace.session.edit(|document| {
            let one = |id: Result<NodeId, Problem>| id.map(|id| Some(vec![id]));
            match self {
                Self::Duplicate => document.duplicate(ids).map(Some),
                Self::Delete => {
                    for id in document.outermost(ids) {
                        if document.node(id).is_some() {
                            document.remove(id)?;
                        }
                    }
                    Ok(Some(Vec::new()))
                }
                Self::Group => one(document.wrap(ids, Node::new(Kind::Group))),
                Self::Frame => one(document.wrap(
                    ids,
                    Node {
                        clip: false,
                        fills: Vec::new(),
                        ..Node::starter(Kind::Frame)
                    },
                )),
                Self::AutoLayout => one(add_layout(document, ids)),
                Self::Component => one(document.make_component(ids)),
                Self::Variants => one(document.make_variant_set(ids, "State")),
                Self::Combine(operation) => one(document.combine(ids, operation)),
                Self::Ungroup => document.unwrap(ids[0]).map(Some),
                Self::Detach => document.detach(ids[0]).map(|()| None),
                Self::Flatten => one(flatten(document, ids[0], shape.unwrap_or_default())),
                Self::Order(step) => reorder(document, ids, step).map(|()| None),
                Self::Align(side) => align(document, ids, side).map(|()| None),
                Self::Distribute(way) => distribute(document, ids, way).map(|()| None),
                Self::Hide | Self::Lock => {
                    let on = |node: &Node| {
                        if self == Self::Hide {
                            node.visible
                        } else {
                            node.locked
                        }
                    };
                    let any = ids.iter().filter_map(|id| document.node(*id)).any(on);
                    for id in ids {
                        document.update(*id, |node| {
                            if self == Self::Hide {
                                node.visible = !any;
                            } else {
                                node.locked = !any;
                            }
                        })?;
                    }
                    Ok(None)
                }
                _ => Ok(None),
            }
        });
        if let Some(Some(selection)) = state.attempt(result) {
            state.select(workspace, selection);
        }
        workspace.tidy();
    }
}

pub fn keyboard(ctx: &Context, state: &mut State, workspace: &mut Workspace) {
    if ctx.text_edit_focused() || state.writing.is_some() {
        return;
    }
    for (command, keys) in SHORTCUTS {
        if ctx.input_mut(|input| input.consume_shortcut(&keys)) {
            command.run(state, workspace);
        }
    }
    let plus = |key| ctx.input_mut(|input| input.consume_shortcut(&keys(CTRL, key)));
    if plus(Key::Plus) || plus(Key::Equals) {
        Command::ZoomIn.run(state, workspace);
    }
    for (tool, keys) in TOOLS {
        let pressed = ctx.input(|input| {
            input.modifiers == keys.modifiers && input.key_pressed(keys.logical_key)
        });
        if pressed && state.pen.is_none() {
            state.tool = tool;
            state.type_scale = tool == Tool::Scale;
        }
    }
    nudge(ctx, state, workspace);
}

fn nudge(ctx: &Context, state: &mut State, workspace: &mut Workspace) {
    let shift = ctx.input(|input| {
        if input.modifiers.command || input.modifiers.alt {
            return Vec2::ZERO;
        }
        let step = if input.modifiers.shift { 10.0 } else { 1.0 };
        let count = |key| f64::from(u8::from(input.key_pressed(key)));
        Vec2::new(
            count(Key::ArrowRight) - count(Key::ArrowLeft),
            count(Key::ArrowDown) - count(Key::ArrowUp),
        ) * step
    });
    if shift == Vec2::ZERO || workspace.selection.is_empty() || state.pen.is_some() {
        return;
    }
    let ids = workspace.session.document().outermost(&workspace.selection);
    let result = workspace.session.edit_merged("nudge", |document| {
        for id in &ids {
            slide(document, *id, shift)?;
        }
        Ok(())
    });
    state.attempt(result);
}

/// Moves a node by a distance on the page, whatever its parents' rotation.
pub fn slide(document: &mut Document, id: NodeId, shift: Vec2) -> Result<(), Problem> {
    let parent = document
        .get(id)?
        .parent
        .map_or(Affine::IDENTITY, |parent| document.world(parent));
    let turned = parent.inverse() * shift.to_point() - parent.inverse() * Point::ZERO;
    document.update(id, |node| {
        node.x += turned.x;
        node.y += turned.y;
    })
}

fn paste(state: &mut State, workspace: &mut Workspace) {
    if state.clipboard.roots.is_empty() {
        return;
    }
    let document = workspace.session.document();
    let target = workspace
        .selection
        .first()
        .and_then(|id| document.node(*id))
        .and_then(|node| {
            let holds = matches!(node.kind, Kind::Frame | Kind::Component | Kind::Section)
                && node.source.is_none()
                && !state.clipboard.roots.contains(&node.id);
            if holds { Some(node.id) } else { node.parent }
        })
        .filter(|parent| document.owning_instance(*parent).is_none())
        .filter(|parent| {
            let section = document
                .node(*parent)
                .is_some_and(|p| p.kind == Kind::Section);
            section || !state.clipboard.has_section()
        })
        .unwrap_or(workspace.page);
    let clipboard = &state.clipboard;
    let result = workspace
        .session
        .edit(|document| document.paste(clipboard, target, None, (16.0, 16.0)));
    if let Some(ids) = state.attempt(result) {
        state.select(workspace, ids);
    }
}

fn reorder(document: &mut Document, ids: &[NodeId], step: Step) -> Result<(), Problem> {
    let mut ids = document.outermost(ids);
    if matches!(step, Step::Forward | Step::Back) {
        ids.reverse();
    }
    for id in ids {
        let Some(parent) = document.get(id)?.parent else {
            continue;
        };
        let siblings = &document.get(parent)?.children;
        let place = siblings.iter().position(|c| *c == id).unwrap_or_default();
        let next = match step {
            Step::Front => siblings.len(),
            Step::Forward => (place + 2).min(siblings.len()),
            Step::Backward => place.saturating_sub(1),
            Step::Back => 0,
        };
        document.reparent(&[id], parent, Some(next))?;
    }
    Ok(())
}

fn align(document: &mut Document, ids: &[NodeId], side: Side) -> Result<(), Problem> {
    let ids = document.outermost(ids);
    let whole = if let [only] = ids.as_slice() {
        document.get(*only)?.parent.and_then(|p| document.bounds(p))
    } else {
        document.bounds_of(&ids)
    };
    let Some(whole) = whole else { return Ok(()) };
    for id in ids {
        let Some(own) = document.bounds(id) else {
            continue;
        };
        let shift = match side {
            Side::Left => Vec2::new(whole.x0 - own.x0, 0.0),
            Side::CenterX => Vec2::new(whole.center().x - own.center().x, 0.0),
            Side::Right => Vec2::new(whole.x1 - own.x1, 0.0),
            Side::Top => Vec2::new(0.0, whole.y0 - own.y0),
            Side::CenterY => Vec2::new(0.0, whole.center().y - own.center().y),
            Side::Bottom => Vec2::new(0.0, whole.y1 - own.y1),
        };
        slide(document, id, shift)?;
    }
    Ok(())
}

/// Start, end and size of a box along one direction.
const fn span(area: Rect, way: Direction) -> (f64, f64) {
    match way {
        Direction::Row => (area.x0, area.x1),
        Direction::Column => (area.y0, area.y1),
    }
}

fn along(document: &Document, ids: &[NodeId], way: Direction) -> Vec<(NodeId, Rect)> {
    let mut boxes: Vec<(NodeId, Rect)> = ids
        .iter()
        .filter_map(|id| Some((*id, document.bounds(*id)?)))
        .collect();
    boxes.sort_by(|a, b| span(a.1, way).0.total_cmp(&span(b.1, way).0));
    boxes
}

fn distribute(document: &mut Document, ids: &[NodeId], way: Direction) -> Result<(), Problem> {
    let boxes = along(document, &document.outermost(ids), way);
    let (Some(first), Some(last)) = (boxes.first(), boxes.last()) else {
        return Ok(());
    };
    let filled: f64 = boxes
        .iter()
        .map(|b| span(b.1, way).1 - span(b.1, way).0)
        .sum();
    let room = span(last.1, way).1 - span(first.1, way).0;
    let gap = (room - filled) / (boxes.len().max(2) - 1) as f64;
    let mut at = span(first.1, way).0;
    for (id, area) in boxes {
        let (start, end) = span(area, way);
        let shift = match way {
            Direction::Row => Vec2::new(at - start, 0.0),
            Direction::Column => Vec2::new(0.0, at - start),
        };
        slide(document, id, shift)?;
        at += end - start + gap;
    }
    Ok(())
}

/// Turns a loose arrangement into auto layout that looks the same.
pub fn add_layout(document: &mut Document, ids: &[NodeId]) -> Result<NodeId, Problem> {
    let single = match ids {
        [id] if matches!(document.get(*id)?.kind, Kind::Frame | Kind::Component) => Some(*id),
        _ => None,
    };
    let frame = match single {
        Some(id) => id,
        None => document.wrap(
            ids,
            Node {
                clip: false,
                fills: Vec::new(),
                ..Node::starter(Kind::Frame)
            },
        )?,
    };
    let children = document.get(frame)?.children.clone();
    let gaps = |way| -> Vec<f64> {
        along(document, &children, way)
            .windows(2)
            .map(|pair| span(pair[1].1, way).0 - span(pair[0].1, way).1)
            .collect()
    };
    let (across, down) = (gaps(Direction::Row), gaps(Direction::Column));
    let smallest = |list: &[f64]| list.iter().copied().fold(f64::INFINITY, f64::min);
    let direction = if smallest(&across) > smallest(&down) {
        Direction::Row
    } else {
        Direction::Column
    };
    let gaps = match direction {
        Direction::Row => across,
        Direction::Column => down,
    };
    let gap = if gaps.is_empty() {
        8.0
    } else {
        (gaps.iter().sum::<f64>() / gaps.len() as f64)
            .max(0.0)
            .round()
    };
    let (outer, inner) = (document.bounds(frame), document.bounds_of(&children));
    let padding = match (single, outer, inner) {
        (Some(_), Some(outer), Some(inner)) => [
            inner.y0 - outer.y0,
            outer.x1 - inner.x1,
            outer.y1 - inner.y1,
            inner.x0 - outer.x0,
        ]
        .map(|side| side.max(0.0).round()),
        _ => [0.0; 4],
    };
    let order: Vec<NodeId> = along(document, &children, direction)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    document.reparent(&order, frame, None)?;
    document.update(frame, |node| {
        node.layout = Some(AutoLayout {
            direction,
            gap,
            padding,
            ..AutoLayout::default()
        });
        if !children.is_empty() && single.is_none() {
            node.sizing_x = Sizing::Hug;
            node.sizing_y = Sizing::Hug;
        }
    })?;
    Ok(frame)
}

fn flatten(document: &mut Document, id: NodeId, shape: Silhouette) -> Result<NodeId, Problem> {
    let node = document.get(id)?.clone();
    if shape.path.elements().is_empty() {
        return problem("there is nothing to flatten");
    }
    let flat = Node {
        kind: Kind::Path,
        outline: Some(Outline {
            path: shape.path,
            view: [node.width.max(1.0), node.height.max(1.0)],
            even_odd: shape.even_odd,
        }),
        text: None,
        radius: [0.0; 4],
        sizing_x: Sizing::Fixed,
        sizing_y: Sizing::Fixed,
        ..node
    };
    document.replace(id, flat)
}

/// Scales nodes and everything in them, keeping their top left corner in place.
pub fn scale(document: &mut Document, ids: &[NodeId], percent: f64) -> Result<(), Problem> {
    let corner = document.bounds_of(ids).unwrap_or_default().origin();
    document.scale(ids, percent / 100.0, corner, corner)
}
