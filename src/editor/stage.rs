use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Painter, PointerButton, Pos2, Rect as Area,
    Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2,
};
use vello_gpu::kurbo::{Affine, Point, Rect, Vec2};

use super::commands::Command;
use super::pick::{
    chain_at, choose, container_at, deeper, is_screen, path_at, section_at, touching,
};
use super::snap::{self, Guide};
use super::state::{Mode, State, Tool, View};
use super::{pen, theme, write};
use crate::document::{
    Action, Document, Interaction, Kind, Node, NodeId, Problem, Sizing, Transition, Trigger,
    problem,
};
use crate::geometry::{Along, silhouette};
use crate::mcp::workspace::Workspace;

const GRAB: f64 = 7.0;
const SNAP: f64 = 6.0;

#[derive(Debug, Default)]
pub enum Gesture {
    #[default]
    None,
    Pan,
    Marquee {
        from: Point,
        to: Point,
        kept: Vec<NodeId>,
    },
    Change(Change),
    /// Dragging a prototype arrow out of a node.
    Connect {
        from: NodeId,
        to: Point,
    },
}

/// A drag that edits. Every frame starts over from `start`, so nothing adds up along the way.
#[derive(Debug)]
pub struct Change {
    start: Arc<Document>,
    from: Point,
    /// What the document should still be at; anything else means an agent edited it meanwhile.
    revision: u64,
    what: What,
    guides: Vec<Guide>,
}

#[derive(Clone, Debug)]
enum What {
    Move { ids: Vec<NodeId> },
    Resize { ids: Vec<NodeId>, x: i8, y: i8 },
    Scale { ids: Vec<NodeId>, x: i8, y: i8 },
    LineEnd { id: NodeId, last: bool },
    Rotate { ids: Vec<NodeId>, center: Point },
    Draw { kind: Kind, parent: NodeId },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Handle {
    Resize(i8, i8),
    LineEnd(bool),
    Rotate,
    Connect,
}

#[derive(Clone, Copy)]
struct Keys {
    shift: bool,
    alt: bool,
    command: bool,
}

/// Handles everything the pointer and keys do on the canvas.
pub fn interact(ui: &Ui, area: Area, state: &mut State, workspace: &mut Workspace) -> Response {
    let resized = state.view.area.size() != area.size();
    state.view.area = area;
    let untouched = state.fitted == Some((state.view.origin, state.view.zoom));
    if state.fit || (resized && untouched) {
        state.fit = false;
        fit(state, workspace);
        state.fitted = Some((state.view.origin, state.view.zoom));
    }
    let id = ui.scope_id().with("canvas");
    let response = ui.interact(area, id, Sense::click_and_drag());
    navigate(ui, &response, state);
    if response.clicked() || response.drag_started() {
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    if state.writing.is_some() {
        write::input(ui, id, state, workspace);
    } else {
        keys(ui, state, workspace);
    }
    let panning = matches!(state.gesture, Gesture::Pan);
    if !panning && pen::interact(ui, &response, state, workspace) {
        return response;
    }
    point(ui, &response, state, workspace);
    response
}

fn fit(state: &mut State, workspace: &Workspace) {
    let document = workspace.session.document();
    let children = document.node(workspace.page).map(|page| &page.children);
    if let Some(area) = children.and_then(|children| document.bounds_of(children)) {
        state.view.show(area, 1.0);
    } else {
        state.view.zoom = 1.0;
        state.view.origin = Point::ZERO;
    }
}

fn navigate(ui: &Ui, response: &Response, state: &mut State) {
    let space = ui.input(|input| input.key_down(Key::Space)) && state.writing.is_none();
    let hand = space || state.tool == Tool::Hand;
    if response.drag_started_by(PointerButton::Middle)
        || (hand && response.drag_started_by(PointerButton::Primary))
    {
        state.gesture = Gesture::Pan;
    }
    if matches!(state.gesture, Gesture::Pan) {
        state.view.pan(response.drag_delta());
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        if response.drag_stopped() {
            state.gesture = Gesture::None;
        }
    } else if hand && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    if response.contains_pointer() {
        let (scroll, zoom, at) = ui.input(|input| {
            (
                input.smooth_scroll_delta(),
                input.zoom_delta(),
                input.pointer.hover_pos(),
            )
        });
        if let Some(at) = at {
            let zoom = f64::from(zoom);
            if (zoom - 1.0).abs() > 1e-6 {
                state.view.zoom_to(state.view.zoom * zoom, at);
            } else {
                state.view.pan(scroll);
            }
        }
    }
}

fn keys(ui: &Ui, state: &mut State, workspace: &mut Workspace) {
    if ui.ctx().text_edit_focused() || state.pen.is_some() {
        return;
    }
    let (escape, enter, shift) = ui.input(|input| {
        (
            input.key_pressed(Key::Escape),
            input.key_pressed(Key::Enter) && !input.modifiers.command,
            input.modifiers.shift,
        )
    });
    let document = Arc::clone(workspace.session.document());
    let first = workspace
        .selection
        .first()
        .and_then(|id| document.node(*id));
    if escape {
        if state.tool == Tool::Select {
            workspace.selection.clear();
        }
        state.tool = Tool::Select;
        state.gesture = Gesture::None;
    }
    let Some(node) = first.filter(|_| enter) else {
        return;
    };
    if shift {
        if let Some(parent) = node.parent.filter(|parent| *parent != workspace.page) {
            state.select(workspace, vec![parent]);
        }
    } else if node.kind == Kind::Text {
        write::start(state, workspace, node.id);
    } else if node.kind == Kind::Path {
        pen::open(state, workspace, node.id);
    } else if !node.children.is_empty() {
        state.select(workspace, node.children.clone());
    }
}

fn point(ui: &Ui, response: &Response, state: &mut State, workspace: &mut Workspace) {
    let held = ui.input(|input| Keys {
        shift: input.modifiers.shift,
        alt: input.modifiers.alt,
        command: input.modifiers.command,
    });
    let pointer = ui.input(|input| input.pointer.latest_pos());
    let Some(at) = pointer else { return };
    let place = state.view.to_page(at);
    let hovering = response.hovered() && matches!(state.gesture, Gesture::None);
    if hovering && state.tool.picks() {
        let handle = handle_at(state, workspace, at);
        if let Some(handle) = handle {
            ui.ctx().set_cursor_icon(cursor(handle, workspace));
        } else {
            state.hovered = target(ui, state, workspace, at, held);
        }
    } else if hovering && state.tool.draws().is_some() {
        ui.ctx().set_cursor_icon(if state.tool == Tool::Text {
            CursorIcon::Text
        } else {
            CursorIcon::Crosshair
        });
    } else if hovering && state.tool == Tool::PathText {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
        let under = chain(state, workspace, place, &[]);
        state.hovered = path_at(workspace.session.document(), &under);
    }
    if response.drag_started_by(PointerButton::Primary) && matches!(state.gesture, Gesture::None) {
        let origin = ui.input(|input| input.pointer.press_origin()).unwrap_or(at);
        begin(ui, state, workspace, origin, held);
    }
    if !matches!(state.gesture, Gesture::None | Gesture::Pan) {
        drag(state, workspace, place, held);
        if response.drag_stopped() || !ui.input(|input| input.pointer.any_down()) {
            finish(state, workspace, place);
        }
    }
    if response.double_clicked() {
        double_click(state, workspace, place);
    } else if response.clicked() {
        click(ui, state, workspace, at, held);
    }
    if response.secondary_clicked()
        && let Some(id) = target(ui, state, workspace, at, held)
        && !workspace.selection.contains(&id)
    {
        state.select(workspace, vec![id]);
    }
}

fn chain(state: &State, workspace: &mut Workspace, at: Point, skip: &[NodeId]) -> Vec<NodeId> {
    let document = Arc::clone(workspace.session.document());
    let reach = 3.0 / state.view.zoom;
    chain_at(
        &document,
        &mut workspace.session.text,
        workspace.page,
        at,
        reach,
        skip,
    )
}

/// What a click at this place would select.
fn target(
    ui: &Ui,
    state: &State,
    workspace: &mut Workspace,
    at: Pos2,
    held: Keys,
) -> Option<NodeId> {
    let labelled = labels(ui.painter(), state.view, workspace)
        .into_iter()
        .find(|label| label.area.contains(at));
    if let Some(label) = labelled {
        return Some(label.id);
    }
    let chain = chain(state, workspace, state.view.to_page(at), &[]);
    if held.command {
        return chain.last().copied();
    }
    choose(workspace.session.document(), &chain, &workspace.selection)
}

fn click(ui: &Ui, state: &mut State, workspace: &mut Workspace, at: Pos2, held: Keys) {
    let place = state.view.to_page(at);
    if let Some(kind) = state.tool.draws() {
        if kind == Kind::Text {
            let under = chain(state, workspace, place, &[]);
            let existing = under.last().copied().filter(|id| {
                let node = workspace.session.document().node(*id);
                node.is_some_and(|node| node.kind == Kind::Text)
            });
            if let Some(id) = existing {
                state.tool = Tool::Select;
                write::start(state, workspace, id);
                return;
            }
        }
        draw_default(state, workspace, kind, place);
        return;
    }
    if state.tool == Tool::PathText {
        write_along(state, workspace, place);
        return;
    }
    if !state.tool.picks() {
        return;
    }
    match target(ui, state, workspace, at, held) {
        Some(id) if held.shift => {
            let mut selection = workspace.selection.clone();
            if selection.contains(&id) {
                selection.retain(|other| *other != id);
            } else {
                selection.push(id);
            }
            state.select(workspace, selection);
        }
        Some(id) => state.select(workspace, vec![id]),
        None if !held.shift => workspace.selection.clear(),
        None => {}
    }
}

/// Turns the shape under the pointer into text along it, starting where it was clicked.
fn write_along(state: &mut State, workspace: &mut Workspace, place: Point) {
    let under = chain(state, workspace, place, &[]);
    let document = Arc::clone(workspace.session.document());
    let found = path_at(&document, &under).and_then(|id| {
        let shape = silhouette(&document, id, &mut workspace.session.text);
        let at = document.world(id).inverse() * place;
        Along::closest_part(&shape.path, at).map(|part| (id, part))
    });
    let Some((id, part)) = found else {
        state.attempt::<()>(problem("there is no shape here to put text on"));
        return;
    };
    // An open path has a beginning of its own.
    let start = if part.closed { part.fraction } else { 0.0 };
    let result = workspace
        .session
        .edit(|document| document.text_on_path(id, part.path, "Text on a path", start));
    state.tool = Tool::Select;
    if let Some(id) = state.attempt(result) {
        write::start(state, workspace, id);
    }
}

fn double_click(state: &mut State, workspace: &mut Workspace, place: Point) {
    if !state.tool.picks() {
        return;
    }
    let chain = chain(state, workspace, place, &[]);
    let document = Arc::clone(workspace.session.document());
    let picked = workspace
        .selection
        .first()
        .and_then(|id| document.node(*id));
    let deepest = picked.is_some_and(|node| chain.last() == Some(&node.id));
    if let Some(node) = picked.filter(|_| deepest) {
        match node.kind {
            Kind::Text => return write::start(state, workspace, node.id),
            Kind::Path => return pen::open(state, workspace, node.id),
            _ => {}
        }
    }
    let Some(next) = deeper(&chain, &workspace.selection) else {
        return;
    };
    state.select(workspace, vec![next]);
    // Text has nothing deeper to reach, so there is no reason to ask for another double click.
    if document
        .node(next)
        .is_some_and(|node| node.kind == Kind::Text)
    {
        write::start(state, workspace, next);
    }
}

fn draw_default(state: &mut State, workspace: &mut Workspace, kind: Kind, place: Point) {
    let under = chain(state, workspace, place, &[]);
    let parent = parent_for(workspace, kind, &under);
    let size = match kind {
        Kind::Text => Vec2::ZERO,
        Kind::Line => Vec2::new(100.0, 0.0),
        _ => Vec2::new(100.0, 100.0),
    };
    let result = workspace.session.edit(|document| {
        draw(
            document,
            kind,
            parent,
            place.round(),
            place.round() + size,
            false,
        )
    });
    state.tool = Tool::Select;
    if let Some(id) = state.attempt(result) {
        state.select(workspace, vec![id]);
        if kind == Kind::Text {
            write::start(state, workspace, id);
        }
    }
}

/// Where something newly drawn goes.
fn parent_for(workspace: &Workspace, kind: Kind, under: &[NodeId]) -> NodeId {
    let document = workspace.session.document();
    if kind == Kind::Section {
        section_at(document, under, workspace.page)
    } else {
        container_at(document, under, workspace.page, &[])
    }
}

/// Adds a node whose box or line spans two points on the page.
fn draw(
    document: &mut Document,
    kind: Kind,
    parent: NodeId,
    from: Point,
    to: Point,
    sized: bool,
) -> Result<NodeId, Problem> {
    let into = document.world(parent).inverse();
    let (from, to) = (into * from, into * to);
    let area = Rect::from_points(from, to);
    let mut node = Node {
        x: area.x0,
        y: area.y0,
        width: area.width(),
        height: area.height(),
        ..Node::starter(kind)
    };
    if kind == Kind::Line {
        set_line(&mut node, from, to);
    }
    if kind == Kind::Text && sized {
        node.sizing_x = Sizing::Fixed;
        node.sizing_y = Sizing::Hug;
    }
    document.insert(parent, None, node)
}

/// Lines are flat boxes turned to point the right way, so any direction works.
fn set_line(node: &mut Node, from: Point, to: Point) {
    let along = to - from;
    let middle = from.midpoint(to);
    node.width = along.hypot();
    node.height = 0.0;
    node.rotation = along.atan2().to_degrees();
    (node.x, node.y) = (middle.x - node.width / 2.0, middle.y);
}

fn begin(ui: &Ui, state: &mut State, workspace: &mut Workspace, origin: Pos2, held: Keys) {
    let from = state.view.to_page(origin);
    let change = |workspace: &Workspace, what| {
        Gesture::Change(Change {
            start: Arc::clone(workspace.session.document()),
            from,
            revision: workspace.session.revision(),
            what,
            guides: Vec::new(),
        })
    };
    if let Some(kind) = state.tool.draws() {
        let under = chain(state, workspace, from, &[]);
        let parent = parent_for(workspace, kind, &under);
        workspace.session.end_merge();
        state.gesture = change(workspace, What::Draw { kind, parent });
        return;
    }
    if state.tool == Tool::PathText {
        // A slow click counts as a drag.
        write_along(state, workspace, from);
        return;
    }
    if !state.tool.picks() {
        return;
    }
    let ids = workspace.session.document().outermost(&workspace.selection);
    if let Some(handle) = handle_at(state, workspace, origin) {
        let what = match handle {
            Handle::Resize(x, y) if state.tool == Tool::Scale => What::Scale { ids, x, y },
            Handle::Resize(x, y) => What::Resize { ids, x, y },
            Handle::LineEnd(last) => What::LineEnd { id: ids[0], last },
            Handle::Rotate => {
                let whole = workspace.session.document().bounds_of(&ids);
                let center = whole.unwrap_or_default().center();
                What::Rotate { ids, center }
            }
            Handle::Connect => {
                state.gesture = Gesture::Connect {
                    from: ids[0],
                    to: from,
                };
                return;
            }
        };
        state.gesture = change(workspace, what);
        return;
    }
    let document = Arc::clone(workspace.session.document());
    let on_label = labels(ui.painter(), state.view, workspace)
        .iter()
        .any(|label| label.area.contains(origin));
    let mut picked = target(ui, state, workspace, origin, held);
    let under = chain(state, workspace, from, &[]);
    // Dragging anywhere on something already selected moves it, even through its children.
    if !held.shift
        && let Some(own) = under.iter().find(|id| ids.contains(id))
    {
        picked = Some(*own);
    }
    let backdrop =
        picked.is_some_and(|id| !on_label && !ids.contains(&id) && is_screen(&document, id));
    if let Some(id) = picked.filter(|_| !backdrop) {
        let mut ids = ids;
        if !ids.contains(&id) {
            ids = if held.shift {
                [ids, vec![id]].concat()
            } else {
                vec![id]
            };
            state.select(workspace, ids.clone());
        }
        // Parts of an instance sit where their component puts them.
        if ids
            .iter()
            .any(|id| document.node(*id).is_none_or(|node| node.source.is_some()))
        {
            return;
        }
        if held.alt {
            let copies = workspace
                .session
                .edit_merged("change", |document| document.duplicate(&ids));
            let Some(copies) = state.attempt(copies) else {
                return;
            };
            state.select(workspace, copies.clone());
            ids = copies;
        } else {
            workspace.session.end_merge();
        }
        state.gesture = change(workspace, What::Move { ids });
    } else {
        let kept = if held.shift {
            workspace.selection.clone()
        } else {
            Vec::new()
        };
        state.gesture = Gesture::Marquee {
            from,
            to: from,
            kept,
        };
    }
}

fn drag(state: &mut State, workspace: &mut Workspace, at: Point, held: Keys) {
    let mut gesture = std::mem::take(&mut state.gesture);
    match &mut gesture {
        Gesture::None | Gesture::Pan => {}
        Gesture::Connect { to, .. } => *to = at,
        Gesture::Marquee { from, to, kept } => {
            *to = at;
            let area = Rect::from_points(*from, at);
            let mut found = kept.clone();
            for id in touching(workspace.session.document(), workspace.page, area) {
                if !found.contains(&id) {
                    found.push(id);
                }
            }
            workspace.selection = found;
        }
        Gesture::Change(change) => {
            if workspace.session.revision() != change.revision {
                return;
            }
            let result = apply(state, workspace, change, at, held);
            if state.attempt(result).is_none() {
                return;
            }
            change.revision = workspace.session.revision();
        }
    }
    state.gesture = gesture;
}

fn apply(
    state: &State,
    workspace: &mut Workspace,
    change: &mut Change,
    at: Point,
    held: Keys,
) -> Result<(), Problem> {
    let start = Arc::clone(&change.start);
    let reach = if held.command {
        0.0
    } else {
        SNAP / state.view.zoom
    };
    change.guides.clear();
    match change.what.clone() {
        What::Move { ids } => {
            let mut by = at - change.from;
            if held.shift {
                if by.x.abs() > by.y.abs() {
                    by.y = 0.0;
                } else {
                    by.x = 0.0;
                }
            }
            let under = chain(state, workspace, at, &ids);
            let parent = home(&start, &ids, &under, workspace.page);
            let flows = start.node(parent).is_some_and(|node| node.layout.is_some());
            let area = start.bounds_of(&ids).unwrap_or_default();
            if !flows {
                let targets = snap::targets(&start, parent, &ids);
                let (x, y) = snap::shift(area + by, &targets, reach, &[0, 1, 2], &[0, 1, 2]);
                by.x = snap::tidy(area.x0 + by.x, x) - area.x0;
                by.y = snap::tidy(area.y0 + by.y, y) - area.y0;
                change.guides = snap::guides(area + by, &targets);
            }
            workspace.session.edit_merged("change", |document| {
                document.clone_from(&start);
                relocate(document, &ids, parent, at, by)
            })
        }
        What::Resize { ids, x, y } => {
            let resized = resized(&start, &ids, (x, y), change, at, reach, held);
            workspace.session.edit_merged("change", |document| {
                document.clone_from(&start);
                stretch(document, &ids, resized)
            })
        }
        What::Scale { ids, x, y } => scale(workspace, change, (&ids, (x, y)), at, reach, held),
        What::LineEnd { id, last } => {
            let node = start.get(id)?;
            let world = start.world(id);
            let ends = [world * Point::ZERO, world * Point::new(node.width, 0.0)];
            let fixed = ends[usize::from(!last)];
            let moved = if held.shift {
                straight(fixed, at)
            } else {
                at.round()
            };
            let into = node
                .parent
                .map_or(Affine::IDENTITY, |p| start.world(p))
                .inverse();
            let (from, to) = if last { (fixed, moved) } else { (moved, fixed) };
            workspace.session.edit_merged("change", |document| {
                document.clone_from(&start);
                document.update(id, |node| set_line(node, into * from, into * to))
            })
        }
        What::Rotate { ids, center } => rotate(workspace, change, (&ids, center), at, held),
        What::Draw { kind, parent } => {
            let targets = snap::targets(&start, parent, &[]);
            let line_up = |point: Point| {
                let spot = Rect::from_points(point, point);
                let (x, y) = snap::shift(spot, &targets, reach, &[0], &[0]);
                Point::new(snap::tidy(point.x, x), snap::tidy(point.y, y))
            };
            let from = line_up(change.from);
            let mut to = line_up(at);
            if held.shift {
                to = if kind == Kind::Line {
                    straight(from, at)
                } else {
                    let side = (to.x - from.x).abs().max((to.y - from.y).abs());
                    from + Vec2::new(side.copysign(to.x - from.x), side.copysign(to.y - from.y))
                };
            }
            let from = if held.alt { from - (to - from) } else { from };
            let id = workspace.session.edit_merged("change", |document| {
                document.clone_from(&start);
                draw(document, kind, parent, from, to, true)
            })?;
            workspace.selection = vec![id];
            Ok(())
        }
    }
}

fn scale(
    workspace: &mut Workspace,
    change: &mut Change,
    (ids, sides): (&[NodeId], (i8, i8)),
    at: Point,
    reach: f64,
    held: Keys,
) -> Result<(), Problem> {
    let start = Arc::clone(&change.start);
    let held = Keys {
        shift: true,
        ..held
    };
    let Resized { before, after } = resized(&start, ids, sides, change, at, reach, held);
    let by = if before.width() > 0.0 {
        after.width() / before.width()
    } else if before.height() > 0.0 {
        after.height() / before.height()
    } else {
        1.0
    };
    let within = match ids {
        [id] => start.world(*id),
        _ => Affine::IDENTITY,
    };
    let (from, to) = (within * before.center(), within * after.center());
    workspace.session.edit_merged("change", |document| {
        document.clone_from(&start);
        document.scale(ids, by.clamp(0.01, 100.0), from, to)
    })
}

fn rotate(
    workspace: &mut Workspace,
    change: &Change,
    (ids, center): (&[NodeId], Point),
    at: Point,
    held: Keys,
) -> Result<(), Problem> {
    let start = Arc::clone(&change.start);
    let turn = (at - center).atan2() - (change.from - center).atan2();
    let mut degrees = turn.to_degrees();
    if let ([id], false) = (ids, held.command) {
        let own = start.get(*id)?.rotation;
        let step = if held.shift { 15.0 } else { 1.0 };
        degrees = ((own + degrees) / step).round() * step - own;
    }
    workspace.session.edit_merged("change", |document| {
        document.clone_from(&start);
        let spin = Affine::rotate_about(degrees.to_radians(), center);
        for id in ids {
            let middle = spin * middle(&start, *id);
            document.update(*id, |node| {
                node.rotation = wrapped(node.rotation + degrees);
            })?;
            center_on(document, *id, middle)?;
        }
        Ok(())
    })
}

fn wrapped(degrees: f64) -> f64 {
    let turned = (degrees + 180.0).rem_euclid(360.0) - 180.0;
    (turned * 100.0).round() / 100.0
}

/// The nearest point at a multiple of 45 degrees.
fn straight(from: Point, to: Point) -> Point {
    let along = to - from;
    let step = std::f64::consts::FRAC_PI_4;
    let angle = (along.atan2() / step).round() * step;
    let direction = Vec2::from_angle(angle);
    from + direction * along.dot(direction)
}

fn middle(document: &Document, id: NodeId) -> Point {
    document.node(id).map_or(Point::ZERO, |node| {
        document.world(id) * Point::new(node.width / 2.0, node.height / 2.0)
    })
}

/// Places a node so its middle is at a point on the page.
fn center_on(document: &mut Document, id: NodeId, at: Point) -> Result<(), Problem> {
    let parent = document.get(id)?.parent;
    let inside = parent
        .map_or(Affine::IDENTITY, |parent| document.world(parent))
        .inverse()
        * at;
    document.update(id, |node| {
        node.x = inside.x - node.width / 2.0;
        node.y = inside.y - node.height / 2.0;
    })
}

/// Where dragged nodes belong now: the frame under the pointer, unless they are part of a shape
/// or group that would fall apart.
fn home(document: &Document, ids: &[NodeId], under: &[NodeId], page: NodeId) -> NodeId {
    let parents: Vec<&Node> = ids
        .iter()
        .filter_map(|id| document.node(*id)?.parent)
        .filter_map(|parent| document.node(parent))
        .collect();
    let bound = parents
        .iter()
        .find(|parent| parent.kind.fits_children() || parent.kind == Kind::VariantSet);
    let has_component = ids.iter().any(|id| {
        document
            .node(*id)
            .is_some_and(|node| node.kind == Kind::Component)
    });
    let has_section = ids
        .iter()
        .any(|id| document.node(*id).is_some_and(|n| n.kind == Kind::Section));
    match bound {
        Some(parent) => parent.id,
        None if has_section => section_at(document, under, page),
        None if has_component => parents.first().map_or(page, |parent| parent.id),
        None => container_at(document, under, page, ids),
    }
}

fn relocate(
    document: &mut Document,
    ids: &[NodeId],
    parent: NodeId,
    at: Point,
    by: Vec2,
) -> Result<(), Problem> {
    let middles: Vec<Point> = ids.iter().map(|id| middle(document, *id) + by).collect();
    let frame = document.get(parent)?;
    if let Some(layout) = frame.layout {
        let place = frame.children.iter().position(|id| {
            let after = |own: Rect| match (layout.direction, layout.wrap) {
                (crate::document::Direction::Row, false) => at.x < own.center().x,
                (crate::document::Direction::Column, _) => at.y < own.center().y,
                (crate::document::Direction::Row, true) => {
                    at.y < own.y0 || (at.y <= own.y1 && at.x < own.center().x)
                }
            };
            let flows = document.node(*id).is_some_and(|node| !node.floating);
            flows && !ids.contains(id) && document.bounds(*id).is_some_and(after)
        });
        if ids.iter().any(|id| {
            document
                .node(*id)
                .is_some_and(|n| !n.floating || n.parent != Some(parent))
        }) {
            return document.reparent(ids, parent, place);
        }
    }
    for id in ids {
        if document.get(*id)?.parent != Some(parent) {
            document.reparent(&[*id], parent, None)?;
        }
    }
    for (id, at) in ids.iter().zip(middles) {
        center_on(document, *id, at)?;
    }
    Ok(())
}

/// The new box of a resize, in the frame of `within`.
#[derive(Clone, Copy)]
struct Resized {
    before: Rect,
    after: Rect,
}

fn resized(
    start: &Document,
    ids: &[NodeId],
    sides: (i8, i8),
    change: &mut Change,
    at: Point,
    reach: f64,
    held: Keys,
) -> Resized {
    let single = ids
        .first()
        .filter(|_| ids.len() == 1)
        .and_then(|id| start.node(*id));
    let within = single.map_or(Affine::IDENTITY, |node| start.world(node.id));
    let before = single.map_or_else(
        || start.bounds_of(ids).unwrap_or_default(),
        |node| Rect::new(0.0, 0.0, node.width, node.height),
    );
    let (from, to) = (within.inverse() * change.from, within.inverse() * at);
    let by = to - from;
    let mut after = before;
    let turned = within.as_coeffs()[1].abs() > 1e-9;
    let targets = if turned {
        Vec::new()
    } else {
        ids.first()
            .and_then(|id| start.node(*id)?.parent)
            .map(|parent| snap::targets(start, parent, ids))
            .unwrap_or_default()
    };
    let shift = within.translation();
    let edge = |side: i8, low: f64, high: f64, by: f64, across: bool| {
        if side == 0 {
            return (low, high);
        }
        let moved = if side < 0 { low } else { high } + by;
        let offset = if turned {
            0.0
        } else if across {
            shift.x
        } else {
            shift.y
        };
        let page = moved + offset;
        let spot = Rect::from_points((page, page), (page, page));
        let found = snap::shift(spot, &targets, reach, &[0], &[0]);
        let line = snap::tidy(page, if across { found.0 } else { found.1 }) - offset;
        if side < 0 { (line, high) } else { (low, line) }
    };
    (after.x0, after.x1) = edge(sides.0, before.x0, before.x1, by.x, true);
    (after.y0, after.y1) = edge(sides.1, before.y0, before.y1, by.y, false);
    if held.shift && before.width() > 0.0 && before.height() > 0.0 {
        let grow = |new: f64, old: f64| new / old;
        let scale = match sides {
            (0, _) => grow(after.height(), before.height()),
            (_, 0) => grow(after.width(), before.width()),
            _ => grow(after.width(), before.width()).max(grow(after.height(), before.height())),
        };
        let (width, height) = (before.width() * scale, before.height() * scale);
        (after.x0, after.x1) = keep(sides.0, before.x0, before.x1, width);
        (after.y0, after.y1) = keep(sides.1, before.y0, before.y1, height);
    }
    if held.alt {
        let center = before.center();
        let half = |side: i8, low: f64, high: f64, middle: f64| {
            let reach = if side < 0 {
                middle - low
            } else {
                high - middle
            };
            if side == 0 {
                (low, high)
            } else {
                (middle - reach, middle + reach)
            }
        };
        (after.x0, after.x1) = half(sides.0, after.x0, after.x1, center.x);
        (after.y0, after.y1) = half(sides.1, after.y0, after.y1, center.y);
    }
    let after = after.abs();
    if !turned {
        change.guides = snap::guides(after + shift, &targets);
    }
    Resized { before, after }
}

/// Grows a side of a box to a size while the opposite side stays put.
fn keep(edge: i8, low: f64, high: f64, size: f64) -> (f64, f64) {
    match edge {
        -1 => (high - size, high),
        1 => (low, low + size),
        _ => {
            let middle = f64::midpoint(low, high);
            (middle - size / 2.0, middle + size / 2.0)
        }
    }
}

fn stretch(document: &mut Document, ids: &[NodeId], to: Resized) -> Result<(), Problem> {
    if let [id] = ids {
        let center = document.world(*id) * to.after.center();
        let corner = document.world(*id) * Point::ZERO;
        document.resize(*id, to.after.width(), to.after.height())?;
        center_on(document, *id, center)?;
        return hold_contents(document, *id, corner);
    }
    let ratio = |new: f64, old: f64| if old > 0.0 { new / old } else { 1.0 };
    let scale = (
        ratio(to.after.width(), to.before.width()),
        ratio(to.after.height(), to.before.height()),
    );
    for id in ids {
        let old = middle(document, *id);
        let center = Point::new(
            (old.x - to.before.x0).mul_add(scale.0, to.after.x0),
            (old.y - to.before.y0).mul_add(scale.1, to.after.y0),
        );
        let (width, height) = document.get(*id).map(|node| (node.width, node.height))?;
        let corner = document.world(*id) * Point::ZERO;
        document.resize(*id, width * scale.0, height * scale.1)?;
        center_on(document, *id, center)?;
        hold_contents(document, *id, corner)?;
    }
    Ok(())
}

/// Leaves what a section holds where it was on the page. `corner` is where its top left was.
fn hold_contents(document: &mut Document, id: NodeId, corner: Point) -> Result<(), Problem> {
    let node = document.get(id)?;
    if node.kind != Kind::Section {
        return Ok(());
    }
    let moved = document.world(id).inverse() * corner;
    for child in node.children.clone() {
        document.update(child, |node| {
            node.x += moved.x;
            node.y += moved.y;
        })?;
    }
    Ok(())
}

fn finish(state: &mut State, workspace: &mut Workspace, at: Point) {
    match std::mem::take(&mut state.gesture) {
        Gesture::Connect { from, .. } => connect(state, workspace, from, at),
        Gesture::Change(Change {
            what: What::Draw { kind, .. },
            from,
            ..
        }) => {
            // A long press that never went anywhere is a click.
            if (at - from).hypot() * state.view.zoom < 4.0 {
                Command::Undo.run(state, workspace);
                draw_default(state, workspace, kind, from);
                return;
            }
            state.tool = Tool::Select;
            let Some(id) = workspace.selection.first().copied() else {
                return;
            };
            state.select(workspace, vec![id]);
            if kind == Kind::Text {
                write::start(state, workspace, id);
            } else if matches!(kind, Kind::Frame | Kind::Section) {
                adopt(state, workspace, id);
            }
        }
        _ => {}
    }
}

/// A frame or section drawn around things takes them in.
fn adopt(state: &mut State, workspace: &mut Workspace, frame: NodeId) {
    let document = workspace.session.document();
    let Some(own) = document.bounds(frame) else {
        return;
    };
    let siblings = document
        .node(frame)
        .and_then(|node| document.node(node.parent?))
        .map(|parent| parent.children.clone())
        .unwrap_or_default();
    let covered: Vec<NodeId> = siblings
        .into_iter()
        .filter(|id| *id != frame)
        .filter(|id| {
            let kind = |id| document.node(id).map(|node| node.kind);
            kind(*id) != Some(Kind::Section) || kind(frame) == Some(Kind::Section)
        })
        .filter(|id| {
            document
                .bounds(*id)
                .is_some_and(|area| own.union(area) == own)
        })
        .collect();
    if !covered.is_empty() {
        let result = workspace.session.edit_merged("change", |document| {
            document.reparent(&covered, frame, None)
        });
        state.attempt(result);
    }
}

fn connect(state: &mut State, workspace: &mut Workspace, from: NodeId, at: Point) {
    let under = chain(state, workspace, at, &[]);
    let document = workspace.session.document();
    let own = document
        .ancestors(from)
        .map(|node| node.id)
        .collect::<Vec<_>>();
    let sections = |id: &&NodeId| document.node(**id).is_some_and(|n| n.kind == Kind::Section);
    let target = under.iter().find(|id| !sections(id)).copied().filter(|id| {
        *id != from && !own.contains(id) && document.node(*id).is_some_and(|n| n.kind.is_frame())
    });
    let Some(target) = target else { return };
    let result = workspace.session.edit(|document| {
        document.update(from, |node| {
            node.interactions.push(Interaction {
                trigger: Trigger::Click,
                delay_ms: 0,
                action: Action::GoTo { target },
                transition: Transition::default(),
            });
        })
    });
    state.attempt(result);
}

/// A selected node's corners in the window, clockwise from its top left.
fn corners(document: &Document, view: View, id: NodeId) -> Option<[Pos2; 4]> {
    let node = document.node(id)?;
    let world = document.world(id);
    Some(
        [
            (0.0, 0.0),
            (node.width, 0.0),
            (node.width, node.height),
            (0.0, node.height),
        ]
        .map(|corner| view.to_screen(world * Point::from(corner))),
    )
}

fn connector(document: &Document, view: View, id: NodeId) -> Option<Pos2> {
    let area = document.bounds(id)?;
    Some(view.to_screen(Point::new(area.x1, area.center().y)) + vec2(14.0, 0.0))
}

fn handle_at(state: &State, workspace: &Workspace, at: Pos2) -> Option<Handle> {
    let document = workspace.session.document();
    let ids = document.outermost(&workspace.selection);
    let first = document.node(*ids.first()?)?;
    if state.mode == Mode::Prototype
        && ids.len() == 1
        && connector(document, state.view, first.id)?.distance(at) < 9.0
    {
        return Some(Handle::Connect);
    }
    if ids
        .iter()
        .any(|id| document.node(*id).is_none_or(|node| node.locked))
    {
        return None;
    }
    let zoom = state.view.zoom;
    let place = state.view.to_page(at);
    if ids.len() == 1 && first.kind == Kind::Line {
        let world = document.world(first.id);
        let near = |x: f64| (world * Point::new(x, 0.0)).distance(place) * zoom <= GRAB;
        return match (near(first.width), near(0.0)) {
            (true, _) => Some(Handle::LineEnd(true)),
            (_, true) => Some(Handle::LineEnd(false)),
            _ => None,
        };
    }
    let (local, width, height) = if ids.len() == 1 {
        let local = document.world(first.id).inverse() * place;
        (local, first.width, first.height)
    } else {
        let area = document.bounds_of(&ids)?;
        (
            (place - area.origin()).to_point(),
            area.width(),
            area.height(),
        )
    };
    let side = |at: f64, size: f64| {
        let (low, high) = (at * zoom, (at - size) * zoom);
        // Small nodes keep their middle free for dragging them around.
        let inner = GRAB.min(size * zoom / 4.0);
        if low >= -GRAB && low <= inner {
            Some(-1)
        } else if high >= -inner && high <= GRAB {
            Some(1)
        } else if low > 0.0 && high < 0.0 {
            Some(0)
        } else {
            None
        }
    };
    match (side(local.x, width), side(local.y, height)) {
        (Some(0), Some(0)) => None,
        (Some(x), Some(y)) => Some(Handle::Resize(x, y)),
        _ => {
            let beyond = |at: f64, size: f64| (-at).max(at - size) * zoom;
            let (x, y) = (beyond(local.x, width), beyond(local.y, height));
            let turns = |part: f64| (-GRAB..=20.0).contains(&part);
            (turns(x) && turns(y)).then_some(Handle::Rotate)
        }
    }
}

fn cursor(handle: Handle, workspace: &Workspace) -> CursorIcon {
    match handle {
        Handle::Connect => CursorIcon::PointingHand,
        Handle::LineEnd(_) => CursorIcon::Move,
        Handle::Rotate => CursorIcon::Alias,
        Handle::Resize(x, y) => {
            let document = workspace.session.document();
            let turn = match workspace.selection.as_slice() {
                [id] => {
                    let [a, b, ..] = document.world(*id).as_coeffs();
                    b.atan2(a)
                }
                _ => 0.0,
            };
            let angle = f64::from(y).atan2(f64::from(x)) + turn;
            let step = (angle / std::f64::consts::FRAC_PI_4).round() as i64;
            match step.rem_euclid(4) {
                0 => CursorIcon::ResizeHorizontal,
                1 => CursorIcon::ResizeNwSe,
                2 => CursorIcon::ResizeVertical,
                _ => CursorIcon::ResizeNeSw,
            }
        }
    }
}

struct Label {
    id: NodeId,
    area: Area,
    text: Arc<egui::Galley>,
}

/// Names above the frames that sit directly on the page.
fn labels(painter: &Painter, view: View, workspace: &Workspace) -> Vec<Label> {
    let document = workspace.session.document();
    let Some(page) = document.node(workspace.page) else {
        return Vec::new();
    };
    let mut named = Vec::new();
    let mut waiting = page.children.clone();
    while let Some(node) = waiting.pop().and_then(|id| document.node(id)) {
        if node.kind == Kind::Section && node.visible {
            // What a section holds is in front of it, so its labels are too.
            named.extend(document.on_page(node.id).into_iter().rev());
        }
        named.push(node.id);
    }
    named
        .iter()
        .filter_map(|id| document.node(*id))
        .filter(|node| node.kind == Kind::Section || node.kind.is_frame())
        .filter(|node| node.kind != Kind::Instance && node.visible)
        .filter_map(|node| {
            let area = document.bounds(node.id)?;
            let at = view.to_screen(area.origin());
            let room = (area.width() * view.zoom) as f32;
            let on_screen = view.area.expand(20.0).contains(at)
                || (at.y > view.area.top() - 20.0 && at.x < view.area.right());
            if room < 24.0 || !on_screen {
                return None;
            }
            let color = match node.kind {
                Kind::Component | Kind::VariantSet => theme::COMPONENT,
                _ if workspace.selection.contains(&node.id) => theme::ACCENT,
                _ => theme::MUTED,
            };
            let mut job = egui::text::LayoutJob::simple_singleline(
                node.name.clone(),
                FontId::proportional(11.0),
                color,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(room);
            let text = painter.layout_job(job);
            let area = Area::from_min_size(at - vec2(0.0, text.size().y + 5.0), text.size());
            Some(Label {
                id: node.id,
                area: area.expand2(vec2(2.0, 3.0)),
                text,
            })
        })
        .collect()
}

/// Draws selection, handles and guides over the picture of the document.
pub fn overlay(ui: &Ui, state: &State, workspace: &mut Workspace) {
    let painter = ui.painter().with_clip_rect(state.view.area);
    let view = state.view;
    for label in labels(&painter, view, workspace) {
        let at = label.area.min + vec2(2.0, 3.0);
        painter.galley(at, label.text, theme::MUTED);
    }
    let document = Arc::clone(workspace.session.document());
    if state.mode == Mode::Prototype {
        arrows(&painter, view, &document, workspace);
    }
    if state.pen.is_some() {
        pen::overlay(ui, &painter, state);
        return;
    }
    if state.writing.is_some() {
        write::overlay(&painter, state, workspace);
        return;
    }
    if let Some(id) = state.hovered.filter(|id| !workspace.selection.contains(id)) {
        outline(&painter, view, &document, id, 1.5);
    }
    let moving = matches!(
        &state.gesture,
        Gesture::Change(Change {
            what: What::Move { .. },
            ..
        })
    );
    for id in &workspace.selection {
        outline(
            &painter,
            view,
            &document,
            *id,
            if moving { 1.0 } else { 1.5 },
        );
    }
    if !moving {
        handles(&painter, state, &document, &workspace.selection);
    }
    match &state.gesture {
        Gesture::Change(change) => {
            for guide in &change.guides {
                draw_guide(&painter, view, *guide);
            }
        }
        Gesture::Marquee { from, to, .. } => {
            let area = Area::from_two_pos(view.to_screen(*from), view.to_screen(*to));
            painter.rect(
                area,
                0,
                theme::ACCENT.gamma_multiply(0.12),
                Stroke::new(1.0, theme::ACCENT),
                StrokeKind::Middle,
            );
        }
        Gesture::Connect { from, to } => {
            if let Some(start) = connector(&document, view, *from) {
                arrow(&painter, start, view.to_screen(*to), theme::ACCENT);
            }
        }
        Gesture::None | Gesture::Pan => {}
    }
}

fn tint(document: &Document, id: NodeId) -> Color32 {
    let part_of_component = document
        .node(id)
        .into_iter()
        .chain(document.ancestors(id))
        .any(|node| {
            matches!(
                node.kind,
                Kind::Component | Kind::VariantSet | Kind::Instance
            )
        });
    if part_of_component {
        theme::COMPONENT
    } else {
        theme::ACCENT
    }
}

fn outline(painter: &Painter, view: View, document: &Document, id: NodeId, width: f32) {
    let stroke = Stroke::new(width, tint(document, id));
    let Some(corners) = corners(document, view, id) else {
        return;
    };
    if document
        .node(id)
        .is_some_and(|node| node.kind == Kind::Line)
    {
        painter.line_segment([corners[0], corners[1]], stroke);
    } else {
        painter.add(Shape::closed_line(corners.to_vec(), stroke));
    }
}

fn handles(painter: &Painter, state: &State, document: &Document, selection: &[NodeId]) {
    let ids = document.outermost(selection);
    let Some(first) = ids.first().and_then(|id| document.node(*id)) else {
        return;
    };
    let color = tint(document, first.id);
    let points = if ids.len() == 1 {
        corners(document, state.view, first.id)
    } else {
        document.bounds_of(&ids).map(|area| {
            let whole = Area::from_two_pos(
                state.view.to_screen(area.origin()),
                state.view.to_screen(Point::new(area.x1, area.y1)),
            );
            painter.rect_stroke(whole, 0, Stroke::new(1.0, color), StrokeKind::Middle);
            [
                whole.left_top(),
                whole.right_top(),
                whole.right_bottom(),
                whole.left_bottom(),
            ]
        })
    };
    let Some(points) = points else { return };
    let shown = if first.kind == Kind::Line && ids.len() == 1 {
        2
    } else {
        4
    };
    for at in &points[..shown] {
        painter.rect(
            Area::from_center_size(*at, vec2(7.0, 7.0)),
            1,
            Color32::WHITE,
            Stroke::new(1.0, color),
            StrokeKind::Middle,
        );
    }
    if state.mode == Mode::Prototype
        && ids.len() == 1
        && let Some(at) = connector(document, state.view, first.id)
    {
        painter.circle_filled(at, 8.0, theme::ACCENT);
        painter.text(
            at,
            Align2::CENTER_CENTER,
            theme::icon::PLUS,
            theme::icon_font(11.0),
            Color32::WHITE,
        );
    }
    let size = if ids.len() == 1 {
        Some((first.width, first.height))
    } else {
        document
            .bounds_of(&ids)
            .map(|area| (area.width(), area.height()))
    };
    let whole = Area::from_points(&points);
    if let Some((width, height)) = size {
        badge(
            painter,
            whole.center_bottom() + vec2(0.0, 16.0),
            &format!("{} × {}", short(width), short(height)),
            color,
        );
    }
}

/// At most two decimals, without trailing zeros.
pub fn short(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    format!("{}", if rounded == 0.0 { 0.0 } else { rounded })
}

fn badge(painter: &Painter, center: Pos2, text: &str, color: Color32) {
    let text = painter.layout_no_wrap(text.to_owned(), FontId::proportional(11.0), Color32::WHITE);
    let area = Area::from_center_size(center, text.size() + vec2(10.0, 4.0));
    painter.rect_filled(area, 4, color.gamma_multiply(0.92));
    painter.galley(area.min + vec2(5.0, 2.0), text, Color32::WHITE);
}

fn draw_guide(painter: &Painter, view: View, guide: Guide) {
    let point = |along: f64| {
        view.to_screen(if guide.vertical {
            Point::new(guide.at, along)
        } else {
            Point::new(along, guide.at)
        })
    };
    painter.line_segment(
        [point(guide.from), point(guide.to)],
        Stroke::new(1.0, theme::GUIDE),
    );
}

fn arrow(painter: &Painter, from: Pos2, to: Pos2, color: Color32) {
    let bend = ((to.x - from.x).abs() / 2.0).clamp(30.0, 160.0);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [from, from + vec2(bend, 0.0), to - vec2(bend, 0.0), to],
        false,
        Color32::TRANSPARENT,
        Stroke::new(1.5, color),
    ));
    painter.add(Shape::convex_polygon(
        vec![to, to - vec2(8.0, 4.5), to - vec2(8.0, -4.5)],
        color,
        Stroke::NONE,
    ));
}

fn arrows(painter: &Painter, view: View, document: &Document, workspace: &Workspace) {
    if let Some(id) = document
        .start
        .filter(|id| document.page_of(*id) == Some(workspace.page))
        && let Some(area) = document.bounds(id)
    {
        let corner = view.to_screen(area.origin());
        let middle = pos2(corner.x - 16.0, corner.y + 10.0);
        painter.circle_filled(middle, 10.0, theme::ACCENT);
        painter.text(
            middle,
            Align2::CENTER_CENTER,
            theme::icon::PLAY,
            theme::icon_font(10.0),
            Color32::WHITE,
        );
    }
    for id in document.subtree(workspace.page) {
        let Some(node) = document.node(id) else {
            continue;
        };
        let targets = node.interactions.iter().filter_map(|i| i.action.target());
        for target in targets {
            let (Some(own), Some(area)) = (document.bounds(id), document.bounds(target)) else {
                continue;
            };
            let strong = workspace.selection.contains(&id) || workspace.selection.contains(&target);
            let color = if strong {
                theme::ACCENT
            } else {
                theme::ACCENT.gamma_multiply(0.55)
            };
            let from = view.to_screen(Point::new(own.x1, own.center().y));
            let to = view.to_screen(Point::new(area.x0, area.center().y));
            painter.circle_filled(from, 3.5, color);
            arrow(painter, from, to, color);
        }
    }
}

/// Entries for the menu on a right click.
pub const MENU: [&[Command]; 5] = {
    use super::commands::Step;
    use crate::document::BooleanOperation as Op;
    [
        &[
            Command::Cut,
            Command::Copy,
            Command::Paste,
            Command::Duplicate,
            Command::Delete,
        ],
        &[
            Command::Group,
            Command::Ungroup,
            Command::Frame,
            Command::AutoLayout,
        ],
        &[Command::Component, Command::Variants, Command::Detach],
        &[
            Command::Combine(Op::Union),
            Command::Combine(Op::Subtract),
            Command::Combine(Op::Intersect),
            Command::Combine(Op::Exclude),
            Command::Flatten,
        ],
        &[
            Command::Order(Step::Front),
            Command::Order(Step::Forward),
            Command::Order(Step::Backward),
            Command::Order(Step::Back),
            Command::Hide,
            Command::Lock,
        ],
    ]
};
