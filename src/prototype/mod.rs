//! The prototype player's logic: pointer events and time go in, layers to draw come out.

pub mod motion;

use std::sync::Arc;

use vello_gpu::kurbo::{Affine, Point, Rect, Shape, Size, Vec2};

use self::motion::{between, ease};
use crate::document::{
    Action, Document, Edge, Interaction, Kind, Node, NodeId, Problem, Session, Transition,
    TransitionKind, Trigger, local, problem,
};
use crate::geometry::silhouette;
use crate::layout::text::TextEngine;

/// Positions are in the current screen's own pixels, from its top left corner.
#[derive(Clone, Copy, Debug)]
pub enum Pointer {
    Move(Point),
    Press(Point),
    Release(Point),
    Leave,
}

/// Something to draw: `root` with its top left corner at `offset`.
#[derive(Clone, Debug)]
pub struct Layer {
    pub document: Arc<Document>,
    pub root: NodeId,
    pub offset: Vec2,
    pub opacity: f32,
}

/// Names a node in a way that survives its instance changing variant and back.
type Key = (Option<NodeId>, NodeId);

#[derive(Debug)]
struct Overlay {
    root: NodeId,
    transition: Transition,
}

/// An interaction found on `node`, on the screen or overlay `root`.
#[derive(Clone, Copy, Debug)]
struct Hit {
    root: NodeId,
    node: NodeId,
    interaction: Interaction,
}

/// A variant change that can be put back.
#[derive(Clone, Copy, Debug)]
struct Swap {
    root: NodeId,
    instance: NodeId,
    previous: NodeId,
    transition: Transition,
}

#[derive(Clone, Copy, Debug)]
enum Undo {
    Nothing,
    Variant(Swap),
    Overlay(NodeId),
}

#[derive(Debug)]
struct Hover {
    root: NodeId,
    node: NodeId,
    /// Where the node was on entering, so a smaller variant doesn't flicker back and forth.
    to_local: Affine,
    size: Size,
    undo: Undo,
}

impl Hover {
    fn covers(&self, point: Point) -> bool {
        self.size.to_rect().contains(self.to_local * point)
    }
}

/// What a click would land on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Aim {
    Outside,
    Node(Key),
}

#[derive(Debug)]
struct Press {
    aim: Option<Aim>,
    swap: Option<Swap>,
}

#[derive(Debug)]
struct Timer {
    at: f64,
    root: NodeId,
    node: Key,
    interaction: Interaction,
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Forward,
    Back,
    Open,
    Close(NodeId),
    Variant(NodeId),
}

#[derive(Debug)]
struct Animation {
    before: Vec<Layer>,
    transition: Transition,
    change: Change,
    started: f64,
}

/// Plays a copy of a document, so nothing that happens here reaches the user's file.
#[derive(Debug)]
pub struct Player {
    session: Session,
    original: Arc<Document>,
    start: NodeId,
    screen: NodeId,
    history: Vec<(NodeId, Transition)>,
    overlays: Vec<Overlay>,
    hovers: Vec<Hover>,
    press: Option<Press>,
    timers: Vec<Timer>,
    animation: Option<Animation>,
    pointer: Option<Point>,
    hot: bool,
    now: f64,
}

impl Player {
    /// `now`, here and elsewhere, is in seconds.
    pub fn new(document: &Document, start: NodeId, now: f64) -> Result<Self, Problem> {
        if !document.get(start)?.kind.is_frame() {
            return problem("a prototype has to start on a frame");
        }
        let session = Session::new(document.clone());
        let mut player = Self {
            original: Arc::clone(session.document()),
            session,
            start,
            screen: start,
            history: Vec::new(),
            overlays: Vec::new(),
            hovers: Vec::new(),
            press: None,
            timers: Vec::new(),
            animation: None,
            pointer: None,
            hot: false,
            now,
        };
        player.schedule(start);
        Ok(player)
    }

    pub const fn text(&mut self) -> &mut TextEngine {
        &mut self.session.text
    }

    pub fn screen_name(&self) -> String {
        let screen = self.session.document().node(self.screen);
        screen.map_or_else(String::new, |screen| screen.name.clone())
    }

    pub const fn can_go_back(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn size(&self) -> (f64, f64) {
        let size = self.size_of(self.screen);
        (size.width, size.height)
    }

    pub const fn current(&self) -> NodeId {
        self.screen
    }

    pub const fn is_over_hotspot(&self) -> bool {
        self.hot
    }

    pub fn pointer(&mut self, event: Pointer, now: f64) {
        self.tick(now);
        match event {
            Pointer::Move(point) => {
                self.pointer = Some(point);
                self.hover();
            }
            Pointer::Press(point) => {
                self.animation = None;
                self.pointer = Some(point);
                self.press();
            }
            Pointer::Release(point) => {
                self.animation = None;
                self.pointer = Some(point);
                self.release();
            }
            Pointer::Leave => {
                self.pointer = None;
                self.unpress();
                self.hover();
            }
        }
        self.refresh_hot();
    }

    pub fn advance(&mut self, now: f64) {
        self.tick(now);
        // One timer a call, so zero delays that lead to each other can't spin forever.
        let due = self
            .timers
            .iter()
            .enumerate()
            .filter(|(_, timer)| timer.at <= now)
            .min_by(|a, b| a.1.at.total_cmp(&b.1.at))
            .map(|(place, _)| place);
        let Some(due) = due else { return };
        let timer = self.timers.remove(due);
        let document = self.session.document();
        let node = document
            .subtree(timer.root)
            .into_iter()
            .find(|id| key(document, *id) == timer.node);
        if let Some(node) = node {
            self.perform(Hit {
                root: timer.root,
                node,
                interaction: timer.interaction,
            });
            self.refresh_hot();
        }
    }

    pub fn next_wake(&self) -> Option<f64> {
        if self.animation.is_some() {
            return Some(self.now);
        }
        self.timers
            .iter()
            .map(|timer| timer.at)
            .min_by(f64::total_cmp)
    }

    /// Back to front.
    pub fn layers(&self) -> Vec<Layer> {
        let after = self.still();
        let Some(animation) = &self.animation else {
            return after;
        };
        let t = ease(animation.transition.easing, self.progress(animation));
        let (width, height) = self.size();
        let shift = match animation.transition.from {
            Edge::Left => Vec2::new(-width, 0.0),
            Edge::Right => Vec2::new(width, 0.0),
            Edge::Top => Vec2::new(0.0, -height),
            Edge::Bottom => Vec2::new(0.0, height),
        };
        in_between(animation, after, t, shift)
    }

    pub fn back(&mut self, now: f64) -> bool {
        self.tick(now);
        let went = self.go_back();
        self.refresh_hot();
        went
    }

    pub fn restart(&mut self, now: f64) {
        self.now = now;
        let original = Arc::clone(&self.original);
        // Can't fail: it only puts the first state back.
        let _ = self.session.edit_merged("play", |document| {
            *document = (*original).clone();
            Ok(())
        });
        self.history.clear();
        self.overlays.clear();
        self.hovers.clear();
        self.press = None;
        self.timers.clear();
        self.animation = None;
        self.screen = self.start;
        self.schedule(self.start);
        self.refresh_hot();
    }

    fn progress(&self, animation: &Animation) -> f64 {
        (self.now - animation.started) * 1000.0 / f64::from(animation.transition.duration_ms)
    }

    fn tick(&mut self, now: f64) {
        self.now = now;
        if self
            .animation
            .as_ref()
            .is_some_and(|animation| self.progress(animation) >= 1.0)
        {
            self.animation = None;
        }
    }

    /// Every change passes through here, which also ends whatever was still moving.
    fn animate(&mut self, before: Vec<Layer>, transition: Transition, change: Change) {
        let moves = transition.kind != TransitionKind::Instant && transition.duration_ms > 0;
        self.animation = moves.then_some(Animation {
            before,
            transition,
            change,
            started: self.now,
        });
    }

    fn size_of(&self, id: NodeId) -> Size {
        self.session
            .document()
            .node(id)
            .map_or(Size::ZERO, |node| Size::new(node.width, node.height))
    }

    /// Overlays are centered over the screen.
    fn offset(&self, root: NodeId) -> Vec2 {
        if root == self.screen {
            return Vec2::ZERO;
        }
        (self.size_of(self.screen).to_vec2() - self.size_of(root).to_vec2()) / 2.0
    }

    fn still(&self) -> Vec<Layer> {
        std::iter::once(self.screen)
            .chain(self.overlays.iter().map(|overlay| overlay.root))
            .map(|root| Layer {
                document: Arc::clone(self.session.document()),
                root,
                offset: self.offset(root),
                opacity: 1.0,
            })
            .collect()
    }

    fn is_screen(&self, id: NodeId) -> bool {
        self.session
            .document()
            .node(id)
            .is_some_and(|node| node.kind.is_frame())
    }

    fn schedule(&mut self, root: NodeId) {
        self.schedule_within(root, root);
    }

    fn schedule_within(&mut self, root: NodeId, part: NodeId) {
        let document = self.session.document();
        for id in document.subtree(part) {
            let Some(node) = document.node(id) else {
                continue;
            };
            for interaction in &node.interactions {
                if interaction.trigger == Trigger::Delay {
                    self.timers.push(Timer {
                        at: self.now + f64::from(interaction.delay_ms) / 1000.0,
                        root,
                        node: key(document, id),
                        interaction: *interaction,
                    });
                }
            }
        }
    }

    /// The screen or overlay under the pointer, and the front-most node there.
    fn under(&mut self) -> Option<(NodeId, NodeId)> {
        let point = self.pointer?;
        let document = Arc::clone(self.session.document());
        for overlay in self.overlays.iter().rev() {
            let root = overlay.root;
            let at = point - self.offset(root);
            if let Some(found) = topmost(&document, &mut self.session.text, root, at) {
                return Some((root, found));
            }
            // An overlay opened by hovering leaves its trigger usable; others are modal.
            let tooltip = self.hovers.iter().any(|hover| {
                matches!(hover.undo, Undo::Overlay(open) if open == root) && hover.covers(point)
            });
            if !tooltip {
                return None;
            }
        }
        topmost(&document, &mut self.session.text, self.screen, point)
            .map(|found| (self.screen, found))
    }

    fn hit(&mut self, trigger: Trigger) -> Option<Hit> {
        let (root, found) = self.under()?;
        upward(self.session.document(), root, found).find_map(|node| {
            let own = node.interactions.iter().find(|i| i.trigger == trigger);
            let interaction = *own.or_else(|| self.covered(node.id, trigger))?;
            Some(Hit {
                root,
                node: node.id,
                interaction,
            })
        })
    }

    /// What the variant that hovering replaced would do, so a hover look doesn't have to repeat it.
    fn covered(&self, instance: NodeId, trigger: Trigger) -> Option<&Interaction> {
        let previous = self.hovers.iter().find_map(|hover| match hover.undo {
            Undo::Variant(swap) if swap.instance == instance => Some(swap.previous),
            _ => None,
        })?;
        let replaced = self.session.document().node(previous)?;
        replaced.interactions.iter().find(|i| i.trigger == trigger)
    }

    fn refresh_hot(&mut self) {
        self.hot = self.hit(Trigger::Click).is_some() || self.hit(Trigger::Press).is_some();
    }

    fn hover(&mut self) {
        let under = self.under();
        let chain: Vec<NodeId> = under.map_or_else(Vec::new, |(root, found)| {
            upward(self.session.document(), root, found)
                .map(|node| node.id)
                .collect()
        });
        while let Some(place) = self
            .hovers
            .iter()
            .rposition(|hover| !self.is_over(hover, &chain))
        {
            let hover = self.hovers.remove(place);
            self.leave(hover.undo);
        }
        let Some(hit) = self.hit(Trigger::Hover) else {
            return;
        };
        let instance = match hit.interaction.action {
            Action::ChangeVariant { target } => self.instance_for(hit, target),
            _ => None,
        };
        let entered = self.hovers.iter().any(|hover| {
            hover.node == hit.node
                || matches!(hover.undo, Undo::Variant(swap) if Some(swap.instance) == instance)
        });
        if entered {
            return;
        }
        let document = self.session.document();
        let Some(node) = document.node(hit.node) else {
            return;
        };
        let size = Size::new(node.width, node.height);
        let to_local = document.world(hit.node).inverse()
            * document.world(hit.root)
            * Affine::translate(-self.offset(hit.root));
        let screen = self.screen;
        let undo = self.perform(hit);
        if self.screen == screen {
            self.hovers.push(Hover {
                root: hit.root,
                node: hit.node,
                to_local,
                size,
                undo,
            });
        }
    }

    fn is_over(&self, hover: &Hover, chain: &[NodeId]) -> bool {
        let Some(point) = self.pointer else {
            return false;
        };
        // A trigger that the new variant dropped is stood in for by its instance.
        let kept = match hover.undo {
            Undo::Variant(swap) if self.session.document().node(hover.node).is_none() => {
                swap.instance
            }
            _ => hover.node,
        };
        let on_overlay = matches!(hover.undo, Undo::Overlay(root)
            if self.overlays.iter().any(|o| o.root == root)
                && self.size_of(root).to_rect().contains(point - self.offset(root)));
        hover.covers(point) || chain.contains(&kept) || on_overlay
    }

    fn leave(&mut self, undo: Undo) {
        match undo {
            Undo::Variant(swap) => {
                // A press on top of this hover has to come off first.
                if self
                    .press
                    .as_ref()
                    .and_then(|press| press.swap)
                    .is_some_and(|pressed| pressed.instance == swap.instance)
                {
                    self.unpress();
                }
                self.put_back(swap);
            }
            Undo::Overlay(root) => {
                if let Some(overlay) = self.overlays.iter().find(|o| o.root == root) {
                    self.close(root, overlay.transition);
                }
            }
            Undo::Nothing => {}
        }
    }

    fn click(&mut self) -> Option<(Aim, Option<Hit>)> {
        if let Some(hit) = self.hit(Trigger::Click) {
            return Some((Aim::Node(key(self.session.document(), hit.node)), Some(hit)));
        }
        (!self.overlays.is_empty() && self.under().is_none()).then_some((Aim::Outside, None))
    }

    fn press(&mut self) {
        self.unpress();
        let aim = self.click().map(|(aim, _)| aim);
        let hit = self.hit(Trigger::Press);
        self.press = Some(Press { aim, swap: None });
        if let Some(hit) = hit
            && let Undo::Variant(swap) = self.perform(hit)
            && let Some(press) = &mut self.press
        {
            press.swap = Some(swap);
        }
    }

    fn unpress(&mut self) {
        if let Some(swap) = self.press.take().and_then(|press| press.swap) {
            self.put_back(swap);
        }
    }

    fn release(&mut self) {
        let Some(aim) = self.press.as_ref().map(|press| press.aim) else {
            return;
        };
        self.unpress();
        let Some((landed, hit)) = self.click() else {
            return;
        };
        if aim != Some(landed) {
            return;
        }
        if let Some(hit) = hit {
            self.perform(hit);
        } else if let Some(top) = self.overlays.last() {
            self.close(top.root, top.transition);
        }
    }

    fn perform(&mut self, hit: Hit) -> Undo {
        let transition = hit.interaction.transition;
        match hit.interaction.action {
            Action::GoTo { target } if self.is_screen(target) => {
                self.history.push((self.screen, transition));
                self.show(target, transition, Change::Forward);
            }
            Action::Back => {
                self.go_back();
            }
            Action::OpenOverlay { target }
                if self.is_screen(target) && self.overlays.iter().all(|o| o.root != target) =>
            {
                let before = self.still();
                self.overlays.push(Overlay {
                    root: target,
                    transition,
                });
                self.schedule(target);
                self.animate(before, transition, Change::Open);
                return Undo::Overlay(target);
            }
            Action::CloseOverlay => {
                if let Some(top) = self.overlays.last() {
                    self.close(top.root, transition);
                }
            }
            Action::ChangeVariant { target } => {
                if let Some(instance) = self.instance_for(hit, target)
                    && let Some(previous) = self.swap(hit.root, instance, target, transition)
                {
                    // A lasting change must survive the pointer leaving.
                    if matches!(hit.interaction.trigger, Trigger::Click | Trigger::Delay) {
                        for hover in &mut self.hovers {
                            if matches!(hover.undo, Undo::Variant(s) if s.instance == instance) {
                                hover.undo = Undo::Nothing;
                            }
                        }
                    }
                    return Undo::Variant(Swap {
                        root: hit.root,
                        instance,
                        previous,
                        transition,
                    });
                }
            }
            Action::GoTo { .. } | Action::OpenOverlay { .. } => {}
        }
        Undo::Nothing
    }

    /// The closest instance that has `target` among its variants, or else just the closest one.
    fn instance_for(&self, hit: Hit, target: NodeId) -> Option<NodeId> {
        let document = self.session.document();
        let instances =
            || upward(document, hit.root, hit.node).filter(|node| node.kind == Kind::Instance);
        instances()
            .find(|node| {
                node.component
                    .is_some_and(|c| document.variants_of(c).contains(&target))
            })
            .or_else(|| instances().next())
            .map(|node| node.id)
    }

    /// Changes an instance's variant and returns the one it had.
    fn swap(
        &mut self,
        root: NodeId,
        instance: NodeId,
        component: NodeId,
        transition: Transition,
    ) -> Option<NodeId> {
        let previous = self.session.document().node(instance)?.component?;
        if previous == component {
            return None;
        }
        let before = self.still();
        self.session
            .edit_merged("play", |document| document.swap(instance, component))
            .ok()?;
        // Delays belong to the variant that is showing.
        let own = key(self.session.document(), instance);
        self.timers
            .retain(|timer| timer.node != own && timer.node.0 != Some(instance));
        self.schedule_within(root, instance);
        self.animate(before, transition, Change::Variant(root));
        Some(previous)
    }

    fn put_back(&mut self, swap: Swap) {
        self.swap(swap.root, swap.instance, swap.previous, swap.transition);
    }

    fn show(&mut self, screen: NodeId, transition: Transition, change: Change) {
        let before = self.still();
        self.unpress();
        while let Some(hover) = self.hovers.pop() {
            if let Undo::Variant(swap) = hover.undo {
                self.put_back(swap);
            }
        }
        self.overlays.clear();
        self.timers.clear();
        self.screen = screen;
        self.schedule(screen);
        self.animate(before, transition, change);
    }

    fn go_back(&mut self) -> bool {
        while let Some((screen, transition)) = self.history.pop() {
            if self.is_screen(screen) {
                self.show(screen, transition, Change::Back);
                return true;
            }
        }
        false
    }

    fn close(&mut self, root: NodeId, transition: Transition) {
        let before = self.still();
        while let Some(place) = self.hovers.iter().rposition(|hover| hover.root == root) {
            if let Undo::Variant(swap) = self.hovers.remove(place).undo {
                self.put_back(swap);
            }
        }
        for hover in &mut self.hovers {
            if matches!(hover.undo, Undo::Overlay(open) if open == root) {
                hover.undo = Undo::Nothing;
            }
        }
        self.overlays.retain(|overlay| overlay.root != root);
        self.timers.retain(|timer| timer.root != root);
        self.animate(before, transition, Change::Close(root));
    }
}

/// The layers part way through a transition, where `after` is what it ends on.
fn in_between(animation: &Animation, mut after: Vec<Layer>, t: f64, shift: Vec2) -> Vec<Layer> {
    let mut before = animation.before.clone();
    let kind = animation.transition.kind;
    match animation.change {
        Change::Forward | Change::Back => {
            let back = matches!(animation.change, Change::Back);
            match kind {
                TransitionKind::Instant => after,
                TransitionKind::Dissolve => {
                    fade(&mut after, t);
                    before.append(&mut after);
                    before
                }
                TransitionKind::Slide if back => {
                    slide(&mut before, shift * t);
                    after.append(&mut before);
                    after
                }
                TransitionKind::Slide => {
                    slide(&mut after, shift * (1.0 - t));
                    before.append(&mut after);
                    before
                }
                TransitionKind::Push if back => {
                    slide(&mut after, -shift * (1.0 - t));
                    slide(&mut before, shift * t);
                    after.append(&mut before);
                    after
                }
                TransitionKind::Push => {
                    slide(&mut before, -shift * t);
                    slide(&mut after, shift * (1.0 - t));
                    before.append(&mut after);
                    before
                }
                TransitionKind::Smart => {
                    if let (Some(old), Some(new)) = (before.first(), after.first_mut()) {
                        morph(old, new, t);
                    }
                    let mut leaving = before.split_off(1.min(before.len()));
                    fade(&mut leaving, 1.0 - t);
                    after.splice(1.min(after.len())..1.min(after.len()), leaving);
                    after
                }
            }
        }
        Change::Open => {
            if let Some(layer) = after.last_mut() {
                enter(layer, kind, shift, t);
            }
            after
        }
        Change::Close(root) => {
            if let Some(mut layer) = before.into_iter().find(|layer| layer.root == root) {
                enter(&mut layer, kind, shift, 1.0 - t);
                after.push(layer);
            }
            after
        }
        Change::Variant(root) => {
            let old = before.into_iter().find(|layer| layer.root == root);
            let place = after.iter().position(|layer| layer.root == root);
            if let (Some(old), Some(place)) = (old, place) {
                if kind == TransitionKind::Dissolve {
                    after[place].opacity = t.clamp(0.0, 1.0) as f32;
                    after.insert(place, old);
                } else {
                    morph(&old, &mut after[place], t);
                }
            }
            after
        }
    }
}

fn morph(old: &Layer, new: &mut Layer, t: f64) {
    new.document = Arc::new(between(
        (&old.document, old.root),
        (&new.document, new.root),
        t,
    ));
    new.offset = old.offset.lerp(new.offset, t);
}

/// How an overlay looks when it is `there` of the way in.
fn enter(layer: &mut Layer, kind: TransitionKind, shift: Vec2, there: f64) {
    if matches!(kind, TransitionKind::Slide | TransitionKind::Push) {
        layer.offset += shift * (1.0 - there);
    } else {
        layer.opacity = there.clamp(0.0, 1.0) as f32;
    }
}

fn fade(layers: &mut [Layer], opacity: f64) {
    for layer in layers {
        layer.opacity = opacity.clamp(0.0, 1.0) as f32;
    }
}

fn slide(layers: &mut [Layer], by: Vec2) {
    for layer in layers {
        layer.offset += by;
    }
}

fn key(document: &Document, id: NodeId) -> Key {
    let source = document.node(id).and_then(|node| node.source);
    (document.owning_instance(id), source.unwrap_or(id))
}

/// A node and its parents, as far as the shown root.
fn upward(document: &Document, root: NodeId, from: NodeId) -> impl Iterator<Item = &Node> {
    std::iter::successors(document.node(from), move |node| {
        node.parent
            .filter(|_| node.id != root)
            .and_then(|parent| document.node(parent))
    })
}

/// The front-most node under a point given in the coordinates of `id`.
fn topmost(document: &Document, text: &mut TextEngine, id: NodeId, at: Point) -> Option<NodeId> {
    let node = document.node(id)?;
    if !node.visible || node.opacity <= 0.0 {
        return None;
    }
    let inside = if matches!(node.kind, Kind::Ellipse | Kind::Path | Kind::Boolean) {
        let shape = silhouette(document, id, text);
        let winding = shape.path.winding(at);
        if shape.even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    } else {
        // Lines have no height of their own to click on.
        let reach = if node.kind == Kind::Line { 4.0 } else { 0.0 };
        Rect::new(0.0, 0.0, node.width, node.height)
            .inflate(reach, reach)
            .contains(at)
    };
    // A boolean's children are only its ingredients.
    let child = if node.kind != Kind::Boolean && (inside || !node.clip) {
        node.children.iter().rev().find_map(|child| {
            let at = local(document.node(*child)?).inverse() * at;
            topmost(document, text, *child, at)
        })
    } else {
        None
    };
    child.or_else(|| (inside && node.kind != Kind::Group).then_some(id))
}
