//! Drawing and reshaping vector paths point by point.

use eframe::egui::{
    Color32, CursorIcon, Key, Painter, Pos2, Rect as Area, Response, Stroke, StrokeKind, Ui, vec2,
};
use vello_gpu::kurbo::{
    Affine, BezPath, CubicBez, ParamCurve, ParamCurveNearest, PathEl, Point, Shape, Vec2,
};

use super::pick::{chain_at, container_at};
use super::state::{State, Tool, View};
use super::theme;
use crate::document::{Document, Kind, Node, NodeId, Outline, Problem, StrokeAlign};
use crate::geometry::fitted;
use crate::mcp::workspace::Workspace;

const GRAB: f32 = 7.0;

/// A point on a path. The handles are offsets from it, and zero for a sharp corner.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Anchor {
    pub at: Point,
    pub before: Vec2,
    pub after: Vec2,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trail {
    pub anchors: Vec<Anchor>,
    pub closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Point,
    Before,
    After,
}

type Spot = (usize, usize);

/// The path being edited, in page coordinates.
#[derive(Debug)]
pub struct Pen {
    id: Option<NodeId>,
    trails: Vec<Trail>,
    /// The trail new points extend.
    active: Option<usize>,
    picked: Option<Spot>,
    dragging: Option<(Spot, Part)>,
    revision: u64,
}

pub fn trails(path: &BezPath) -> Vec<Trail> {
    let mut trails: Vec<Trail> = Vec::new();
    let curve = |before: Vec2, after: Vec2, at: Point, trails: &mut Vec<Trail>| {
        if let Some(trail) = trails.last_mut() {
            if let Some(last) = trail.anchors.last_mut() {
                last.after = after;
            }
            trail.anchors.push(Anchor {
                at,
                before,
                after: Vec2::ZERO,
            });
        }
    };
    let mut last = Point::ZERO;
    for element in path.elements() {
        match *element {
            PathEl::MoveTo(at) => {
                trails.push(Trail {
                    anchors: vec![Anchor {
                        at,
                        ..Anchor::default()
                    }],
                    closed: false,
                });
                last = at;
            }
            PathEl::LineTo(at) => {
                curve(Vec2::ZERO, Vec2::ZERO, at, &mut trails);
                last = at;
            }
            PathEl::QuadTo(control, at) => {
                let pull = 2.0 / 3.0;
                curve(
                    (control - at) * pull,
                    (control - last) * pull,
                    at,
                    &mut trails,
                );
                last = at;
            }
            PathEl::CurveTo(first, second, at) => {
                curve(second - at, first - last, at, &mut trails);
                last = at;
            }
            PathEl::ClosePath => {
                if let Some(trail) = trails.last_mut() {
                    trail.closed = true;
                    // Most paths draw back to the start before closing; that is one point, not two.
                    let ends = (
                        trail.anchors.first().copied(),
                        trail.anchors.last().copied(),
                    );
                    if let (Some(first), Some(end)) = ends
                        && trail.anchors.len() > 1
                        && first.at.distance(end.at) < 1e-6
                    {
                        trail.anchors.pop();
                        trail.anchors[0].before = end.before;
                    }
                    last = trail.anchors[0].at;
                }
            }
        }
    }
    trails
}

/// Every stretch between neighbouring points, with the index of the point it starts from.
fn stretches(trail: &Trail) -> impl Iterator<Item = (usize, CubicBez)> + '_ {
    let count = trail.anchors.len();
    let total = if trail.closed && count > 1 {
        count
    } else {
        count.saturating_sub(1)
    };
    (0..total).map(move |index| {
        let (from, to) = (trail.anchors[index], trail.anchors[(index + 1) % count]);
        let curve = CubicBez::new(from.at, from.at + from.after, to.at + to.before, to.at);
        (index, curve)
    })
}

pub fn outline(trails: &[Trail]) -> BezPath {
    let mut path = BezPath::new();
    for trail in trails {
        let Some(first) = trail.anchors.first() else {
            continue;
        };
        path.move_to(first.at);
        for (_, curve) in stretches(trail) {
            if curve.p1 == curve.p0 && curve.p2 == curve.p3 {
                path.line_to(curve.p3);
            } else {
                path.curve_to(curve.p1, curve.p2, curve.p3);
            }
        }
        if trail.closed {
            path.close_path();
        }
    }
    path
}

/// Fits a node's box around a new outline without the rest of the drawing moving.
pub fn reshape(document: &mut Document, id: NodeId, trails: &[Trail]) -> Result<(), Problem> {
    let node = document.get(id)?;
    let turn = Affine::rotate(node.rotation.to_radians());
    let parent = node
        .parent
        .map_or(Affine::IDENTITY, |parent| document.world(parent));
    let mut path = outline(trails);
    path.apply_affine(turn.inverse() * parent.inverse());
    let area = path.bounding_box();
    path.apply_affine(Affine::translate(-area.origin().to_vec2()));
    let center = turn * area.center();
    document.update(id, |node| {
        (node.width, node.height) = (area.width(), area.height());
        node.x = center.x - area.width() / 2.0;
        node.y = center.y - area.height() / 2.0;
        let even_odd = node.outline.as_ref().is_some_and(|o| o.even_odd);
        node.outline = Some(Outline {
            path,
            view: [area.width(), area.height()],
            even_odd,
        });
    })
}

/// Starts editing the points of an existing path.
pub fn open(state: &mut State, workspace: &mut Workspace, id: NodeId) {
    if workspace
        .session
        .document()
        .node(id)
        .is_none_or(|node| node.source.is_some())
    {
        return;
    }
    state.select(workspace, vec![id]);
    state.tool = Tool::Select;
    let mut pen = Pen {
        id: Some(id),
        trails: Vec::new(),
        active: None,
        picked: None,
        dragging: None,
        revision: 0,
    };
    pen.reload(workspace);
    state.pen = Some(pen);
}

impl Pen {
    /// Reads the points back, after an undo or an agent changed the path.
    fn reload(&mut self, workspace: &Workspace) -> bool {
        self.revision = workspace.session.revision();
        let document = std::sync::Arc::clone(workspace.session.document());
        let Some(id) = self.id else { return true };
        if document.node(id).is_none() {
            return false;
        }
        // The path itself, also for text that runs along it.
        let shape = document.node(id).and_then(fitted).unwrap_or_default();
        self.trails = trails(&(document.world(id) * shape.path));
        self.active = self
            .active
            .filter(|index| self.trails.get(*index).is_some_and(|trail| !trail.closed));
        self.picked = self.picked.filter(|(trail, at)| {
            self.trails
                .get(*trail)
                .is_some_and(|t| *at < t.anchors.len())
        });
        self.dragging = None;
        true
    }

    fn anchor(&mut self, (trail, at): Spot) -> Option<&mut Anchor> {
        self.trails.get_mut(trail)?.anchors.get_mut(at)
    }

    fn part_at(&self, view: View, at: Pos2) -> Option<(Spot, Part)> {
        let near = |point: Point| view.to_screen(point).distance(at) <= GRAB;
        if let Some(spot) = self.picked
            && let Some(anchor) = self.trails.get(spot.0).and_then(|t| t.anchors.get(spot.1))
        {
            for (handle, part) in [(anchor.after, Part::After), (anchor.before, Part::Before)] {
                if handle != Vec2::ZERO && near(anchor.at + handle) {
                    return Some((spot, part));
                }
            }
        }
        self.trails.iter().enumerate().find_map(|(index, trail)| {
            let at = trail.anchors.iter().position(|anchor| near(anchor.at))?;
            Some(((index, at), Part::Point))
        })
    }

    fn save(&mut self, state: &mut State, workspace: &mut Workspace, parent: NodeId) {
        let trails = &self.trails;
        let id = self.id;
        let result = workspace.session.edit_merged("pen", |document| {
            let id = match id {
                Some(id) => id,
                None => document.insert(parent, None, starter())?,
            };
            reshape(document, id, trails)?;
            Ok(id)
        });
        if let Some(id) = state.attempt(result) {
            self.id = Some(id);
            workspace.selection = vec![id];
        }
        self.revision = workspace.session.revision();
    }

    fn drag(&mut self, to: Point, keep_apart: bool) {
        let Some((spot, part)) = self.dragging else {
            return;
        };
        let Some(anchor) = self.anchor(spot) else {
            return;
        };
        let offset = to - anchor.at;
        match part {
            Part::Point => anchor.at = to,
            Part::Before => {
                let mirrored = (anchor.after + anchor.before).hypot() < 0.5;
                anchor.before = offset;
                if mirrored && !keep_apart {
                    anchor.after = -offset;
                }
            }
            Part::After => {
                let mirrored = (anchor.after + anchor.before).hypot() < 0.5;
                anchor.after = offset;
                if mirrored && !keep_apart {
                    anchor.before = -offset;
                }
            }
        }
    }

    /// Splits the stretch under the pointer without changing its shape.
    fn split(&mut self, view: View, at: Pos2) -> bool {
        let place = view.to_page(at);
        let reach = f64::from(GRAB) / view.zoom;
        for (index, trail) in self.trails.iter_mut().enumerate() {
            let hit = stretches(trail).find_map(|(start, curve)| {
                let near = curve.nearest(place, 0.1);
                (near.distance_sq <= reach * reach).then_some((start, curve, near.t))
            });
            let Some((start, curve, t)) = hit else {
                continue;
            };
            let straight = curve.p1 == curve.p0 && curve.p2 == curve.p3;
            let (left, right) = (curve.subsegment(0.0..t), curve.subsegment(t..1.0));
            let next = (start + 1) % trail.anchors.len();
            let mut middle = Anchor {
                at: left.p3,
                ..Anchor::default()
            };
            if !straight {
                trail.anchors[start].after = left.p1 - left.p0;
                trail.anchors[next].before = right.p2 - right.p3;
                middle.before = left.p2 - left.p3;
                middle.after = right.p1 - right.p0;
            }
            trail.anchors.insert(start + 1, middle);
            self.picked = Some((index, start + 1));
            return true;
        }
        false
    }

    /// Turns a corner into a smooth point and back.
    fn toggle(&mut self, (trail, at): Spot) {
        let Some(line) = self.trails.get_mut(trail) else {
            return;
        };
        let count = line.anchors.len();
        let anchor = line.anchors[at];
        let smooth = if anchor.before != Vec2::ZERO || anchor.after != Vec2::ZERO {
            Vec2::ZERO
        } else {
            let before = line.anchors[(at + count - 1) % count].at;
            let after = line.anchors[(at + 1) % count].at;
            (after - before) / 6.0
        };
        line.anchors[at].before = -smooth;
        line.anchors[at].after = smooth;
    }
}

fn starter() -> Node {
    let mut node = Node::starter(Kind::Path);
    node.fills.clear();
    node.stroke = Some(crate::document::Stroke {
        width: 2.0,
        align: StrokeAlign::Center,
        ..crate::document::Stroke::default()
    });
    node
}

/// Returns true while the pen has the canvas to itself.
pub fn interact(
    ui: &Ui,
    response: &Response,
    state: &mut State,
    workspace: &mut Workspace,
) -> bool {
    if state.pen.is_none() {
        if state.tool != Tool::Pen {
            return false;
        }
        state.pen = Some(Pen {
            id: None,
            trails: Vec::new(),
            active: None,
            picked: None,
            dragging: None,
            revision: workspace.session.revision(),
        });
    }
    let Some(mut pen) = state.pen.take() else {
        return false;
    };
    if pen.revision != workspace.session.revision() && !pen.reload(workspace) {
        state.tool = Tool::Select;
        return true;
    }
    if edit(ui, response, &mut pen, state, workspace) {
        state.pen = Some(pen);
    } else {
        state.tool = Tool::Select;
        // A single point draws nothing.
        let points: usize = pen.trails.iter().map(|trail| trail.anchors.len()).sum();
        if let Some(id) = pen.id.filter(|_| points < 2) {
            let result = workspace
                .session
                .edit_merged("pen", |document| document.remove(id));
            state.attempt(result);
            workspace.tidy();
        }
        workspace.session.end_merge();
    }
    true
}

/// One frame of editing. Returns false when it is over.
fn edit(
    ui: &Ui,
    response: &Response,
    pen: &mut Pen,
    state: &mut State,
    workspace: &mut Workspace,
) -> bool {
    let drawing = state.tool == Tool::Pen;
    if !drawing && state.tool != Tool::Select {
        return false;
    }
    if !ui.ctx().text_edit_focused() {
        let (done, delete) = ui.input(|input| {
            (
                input.key_pressed(Key::Escape) || input.key_pressed(Key::Enter),
                input.key_pressed(Key::Delete) || input.key_pressed(Key::Backspace),
            )
        });
        if done {
            return false;
        }
        if delete && let Some((trail, at)) = pen.picked.take() {
            pen.trails[trail].anchors.remove(at);
            if pen.trails[trail].anchors.len() < 2 {
                pen.trails.remove(trail);
                pen.active = None;
            }
            if pen.trails.is_empty() {
                return false;
            }
            workspace.session.end_merge();
            pen.save(state, workspace, NodeId(0));
        }
    }
    let Some(at) = ui.input(|input| input.pointer.latest_pos()) else {
        return true;
    };
    let view = state.view;
    let place = if view.zoom < 8.0 {
        view.to_page(at).round()
    } else {
        view.to_page(at)
    };
    let apart = ui.input(|input| input.modifiers.alt);
    if response.hovered() {
        let over = pen.part_at(view, at).is_some();
        ui.ctx().set_cursor_icon(match (over, drawing) {
            (true, _) => CursorIcon::PointingHand,
            (false, true) => CursorIcon::Crosshair,
            (false, false) => CursorIcon::Default,
        });
    }
    let pressed = response.contains_pointer() && ui.input(|input| input.pointer.primary_pressed());
    if response.double_clicked() && !drawing {
        if let Some((spot, Part::Point)) = pen.part_at(view, at) {
            pen.toggle(spot);
            pen.picked = Some(spot);
            workspace.session.end_merge();
            pen.save(state, workspace, NodeId(0));
        }
        return true;
    }
    if pressed {
        workspace.session.end_merge();
        if !press(pen, view, at, place, drawing) {
            return false;
        }
        if drawing {
            let parent = parent_for(workspace, place);
            pen.save(state, workspace, parent);
        }
    }
    let moved = ui.input(|input| input.pointer.delta() != vec2(0.0, 0.0));
    if pen.dragging.is_some() && ui.input(|input| input.pointer.primary_down()) {
        if moved && !pressed {
            pen.drag(place, apart);
            pen.save(state, workspace, NodeId(0));
        }
    } else {
        pen.dragging = None;
    }
    true
}

fn parent_for(workspace: &mut Workspace, at: Point) -> NodeId {
    let document = std::sync::Arc::clone(workspace.session.document());
    let text = &mut workspace.session.text;
    let under = chain_at(&document, text, workspace.page, at, 0.0, &[]);
    container_at(&document, &under, workspace.page, &[])
}

/// Handles a press. Returns false when it landed on nothing while only editing points.
fn press(pen: &mut Pen, view: View, at: Pos2, place: Point, drawing: bool) -> bool {
    let hit = pen.part_at(view, at);
    if let (Some(active), Some(((trail, 0), Part::Point)), true) = (pen.active, hit, drawing)
        && active == trail
        && pen.trails[trail].anchors.len() > 1
    {
        pen.trails[trail].closed = true;
        pen.active = None;
        pen.picked = Some((trail, 0));
        pen.dragging = Some(((trail, 0), Part::Before));
        return true;
    }
    if let Some((spot, part)) = hit {
        pen.picked = Some(spot);
        pen.dragging = Some((spot, part));
        let trail = &mut pen.trails[spot.0];
        let last = trail.anchors.len() - 1;
        if drawing && !trail.closed && (spot.1 == last || spot.1 == 0) {
            if spot.1 == 0 && last > 0 {
                trail.anchors.reverse();
                for anchor in &mut trail.anchors {
                    std::mem::swap(&mut anchor.before, &mut anchor.after);
                }
            }
            pen.active = Some(spot.0);
            pen.picked = Some((spot.0, last));
            pen.dragging = Some(((spot.0, last), Part::Point));
        }
        return true;
    }
    if pen.active.is_none() && pen.split(view, at) {
        pen.dragging = pen.picked.map(|spot| (spot, Part::Point));
        return true;
    }
    if !drawing {
        return false;
    }
    let trail = pen.active.unwrap_or_else(|| {
        pen.trails.push(Trail::default());
        pen.trails.len() - 1
    });
    pen.active = Some(trail);
    pen.trails[trail].anchors.push(Anchor {
        at: place,
        ..Anchor::default()
    });
    let spot = (trail, pen.trails[trail].anchors.len() - 1);
    pen.picked = Some(spot);
    pen.dragging = Some((spot, Part::After));
    true
}

pub fn overlay(ui: &Ui, painter: &Painter, state: &State) {
    let Some(pen) = &state.pen else { return };
    let view = state.view;
    let line = Stroke::new(1.0, theme::ACCENT);
    for trail in &pen.trails {
        for (_, curve) in stretches(trail) {
            let points = [curve.p0, curve.p1, curve.p2, curve.p3].map(|p| view.to_screen(p));
            painter.add(eframe::egui::epaint::CubicBezierShape::from_points_stroke(
                points,
                false,
                Color32::TRANSPARENT,
                line,
            ));
        }
    }
    let hover = ui.input(|input| input.pointer.hover_pos());
    if let (Some(active), Some(at), None) = (pen.active, hover, pen.dragging)
        && let Some(last) = pen.trails[active].anchors.last()
        && state.tool == Tool::Pen
    {
        let to = view.to_page(at);
        let points = [last.at, last.at + last.after, to, to].map(|p| view.to_screen(p));
        painter.add(eframe::egui::epaint::CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6)),
        ));
    }
    for (index, trail) in pen.trails.iter().enumerate() {
        for (place, anchor) in trail.anchors.iter().enumerate() {
            let picked = pen.picked == Some((index, place));
            let at = view.to_screen(anchor.at);
            if picked {
                for handle in [anchor.before, anchor.after] {
                    if handle != Vec2::ZERO {
                        let end = view.to_screen(anchor.at + handle);
                        painter.line_segment([at, end], line);
                        painter.circle(end, 3.5, Color32::WHITE, line);
                    }
                }
            }
            painter.rect(
                Area::from_center_size(at, vec2(7.0, 7.0)),
                1,
                if picked {
                    theme::ACCENT
                } else {
                    Color32::WHITE
                },
                line,
                StrokeKind::Middle,
            );
        }
    }
}
