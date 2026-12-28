use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use vello_gpu::kurbo::{Affine, BezPath, Point, Rect, Vec2};

use super::{
    Action, Asset, BooleanOperation, Color, Document, Kind, Node, NodeId, Outline, Paint, Pin,
    Problem, Sizing, Text, TextStyle, problem,
};

/// Nodes lifted out of a document, ready to paste into any other.
#[derive(Clone, Debug, Default)]
pub struct Fragment {
    /// The document it came from; ids mean nothing anywhere else.
    origin: u64,
    pub roots: Vec<NodeId>,
    nodes: Vec<Node>,
    assets: BTreeMap<String, Arc<Asset>>,
    colors: BTreeMap<String, Color>,
    text_styles: BTreeMap<String, TextStyle>,
}

impl Fragment {
    pub fn has_section(&self) -> bool {
        self.nodes.iter().any(|node| node.kind == Kind::Section)
    }
}

/// Layout and drawing recurse, and run out of stack somewhere past 256.
pub const DEEPEST: usize = 200;

impl Document {
    /// Adds a node under `parent`. `index` counts from the back; `None` puts it in front.
    pub fn insert(
        &mut self,
        parent: NodeId,
        index: Option<usize>,
        node: Node,
    ) -> Result<NodeId, Problem> {
        self.check_accepts(parent, node.kind)?;
        if node.kind == Kind::Page {
            return problem("pages can't go inside other nodes");
        }
        let id = self.fresh_id();
        self.put(Node {
            id,
            parent: Some(parent),
            children: Vec::new(),
            ..node
        });
        self.link(parent, index, id);
        Ok(id)
    }

    /// Changes a node's properties, keeping its place in the tree.
    pub fn update(&mut self, id: NodeId, change: impl FnOnce(&mut Node)) -> Result<(), Problem> {
        let before = self.get(id)?.clone();
        let mut node = before.clone();
        change(&mut node);
        if node == before {
            return Ok(());
        }
        node.id = before.id;
        node.kind = before.kind;
        node.parent = before.parent;
        node.children.clone_from(&before.children);
        node.source = before.source;
        if node.kind == Kind::Instance || node.source.is_some() {
            node.note_overrides(&before);
        }
        self.put(node);
        Ok(())
    }

    /// Resizes a node and moves what's inside according to each child's pins.
    pub fn resize(&mut self, id: NodeId, width: f64, height: f64) -> Result<(), Problem> {
        let node = self.get(id)?;
        let (width, height) = (width.max(0.0), height.max(0.0));
        let changed = (
            (width - node.width).abs() > 1e-6,
            (height - node.height).abs() > 1e-6,
        );
        if changed == (false, false) {
            return Ok(());
        }
        let before = node.clone();
        self.stretch(id, width, height);
        if let Some(node) = self.raw(id) {
            if changed.0 {
                node.sizing_x = Sizing::Fixed;
            }
            if changed.1 {
                node.sizing_y = Sizing::Fixed;
            }
            if node.kind == Kind::Instance || node.source.is_some() {
                node.note_overrides(&before);
            }
        }
        Ok(())
    }

    pub(crate) fn stretch(&mut self, id: NodeId, width: f64, height: f64) {
        let Some(node) = self.raw(id) else { return };
        let old = (node.width, node.height);
        (node.width, node.height) = (width, height);
        if node.layout.is_some() || old == (width, height) {
            return;
        }
        if node.kind == Kind::Section {
            return;
        }
        let scales = node.kind.fits_children();
        for child in node.children.clone() {
            let Some(inner) = self.node(child) else {
                continue;
            };
            let pins = if scales {
                (Pin::Scale, Pin::Scale)
            } else {
                (inner.pin_x, inner.pin_y)
            };
            let across = pinned(pins.0, inner.x, inner.width, old.0, width);
            let down = pinned(pins.1, inner.y, inner.height, old.1, height);
            let moved = (inner.x, inner.y) != (across.0, down.0);
            self.stretch(child, across.1, down.1);
            if moved && let Some(inner) = self.raw(child) {
                (inner.x, inner.y) = (across.0, down.0);
            }
        }
    }

    pub fn remove(&mut self, id: NodeId) -> Result<(), Problem> {
        let node = self.get(id)?;
        if node.source.is_some() {
            return problem("parts of an instance can't be deleted; hide them or detach it");
        }
        if node.kind == Kind::Page && self.pages.len() == 1 {
            return problem("a document needs at least one page");
        }
        let parent = node.parent;
        let doomed = self.subtree(id);
        let components: Vec<NodeId> = doomed
            .iter()
            .copied()
            .filter(|id| self.node(*id).is_some_and(|n| n.kind == Kind::Component))
            .collect();
        for component in components {
            for instance in self.instances_of(component) {
                if !doomed.contains(&instance) && self.owning_instance(instance).is_none() {
                    self.detach(instance)?;
                }
            }
        }
        if let Some(parent) = parent.and_then(|p| self.raw(p)) {
            parent.children.retain(|child| *child != id);
        }
        self.pages.retain(|page| *page != id);
        for id in &doomed {
            self.drop_node(*id);
        }
        self.start = self.start.filter(|start| !doomed.contains(start));
        self.drop_dangling_actions();
        self.prune_empty(parent);
        Ok(())
    }

    /// Groups that lost their last child disappear with it.
    fn prune_empty(&mut self, parent: Option<NodeId>) {
        if let Some(parent) = parent
            && let Some(node) = self.node(parent)
            && node.children.is_empty()
            && (node.kind.fits_children() || node.kind == Kind::VariantSet)
        {
            // Nothing else can fail here: the group is empty and not part of an instance.
            let _ = self.remove(parent);
        }
    }

    fn drop_dangling_actions(&mut self) {
        let broken: Vec<NodeId> = self
            .nodes
            .values()
            .filter(|node| node.interactions.iter().any(|i| self.dangles(i.action)))
            .map(|node| node.id)
            .collect();
        for id in broken {
            let kept: Vec<_> = self.nodes[&id]
                .interactions
                .iter()
                .filter(|i| !self.dangles(i.action))
                .copied()
                .collect();
            if let Some(node) = self.raw(id) {
                node.interactions = kept;
            }
        }
    }

    fn dangles(&self, action: Action) -> bool {
        action
            .target()
            .is_some_and(|target| !self.nodes.contains_key(&target))
    }

    /// Moves nodes to another parent without them visibly shifting on the page.
    pub fn reparent(
        &mut self,
        ids: &[NodeId],
        parent: NodeId,
        index: Option<usize>,
    ) -> Result<(), Problem> {
        for id in ids {
            let node = self.get(*id)?;
            if node.source.is_some() {
                return problem("parts of an instance can't be moved out of it");
            }
            if self.contains(*id, parent) {
                return problem("a node can't be moved inside itself");
            }
            self.check_accepts(parent, node.kind)?;
            self.check_no_cycle(*id, parent)?;
        }
        let mut slot = index;
        for id in ids {
            let node = self.get(*id)?;
            let (old_parent, size) = (node.parent, (node.width, node.height));
            let center = self.world(*id) * Point::new(size.0 / 2.0, size.1 / 2.0);
            let turn = angle(self.world(*id)) - angle(self.world(parent));
            if let Some(old) = old_parent {
                if old == parent
                    && let Some(place) = slot
                    && let Some(now) = self.get(old)?.children.iter().position(|c| c == id)
                    && now < place
                {
                    slot = Some(place - 1);
                }
                if let Some(old) = self.raw(old) {
                    old.children.retain(|child| child != id);
                }
            }
            let inside = self.world(parent).inverse() * center;
            if let Some(node) = self.raw(*id) {
                node.parent = Some(parent);
                node.x = tidy(inside.x - size.0 / 2.0);
                node.y = tidy(inside.y - size.1 / 2.0);
                node.rotation = tidy(turn);
            }
            self.link(parent, slot, *id);
            slot = slot.map(|place| place + 1);
            if old_parent != Some(parent) {
                self.prune_empty(old_parent);
            }
        }
        Ok(())
    }

    fn link(&mut self, parent: NodeId, index: Option<usize>, id: NodeId) {
        if let Some(parent) = self.raw(parent) {
            let end = parent.children.len();
            parent.children.insert(index.unwrap_or(end).min(end), id);
        }
    }

    fn check_accepts(&self, parent: NodeId, kind: Kind) -> Result<(), Problem> {
        let node = self.get(parent)?;
        // shortcut: ignores how deep a moved node's own contents go, count them if that ever overflows
        if self.ancestors(parent).count() >= DEEPEST {
            return problem(format!("nodes can't be nested more than {DEEPEST} deep"));
        }
        if !node.kind.holds_children() {
            return problem(format!(
                "\"{}\" is a {} and can't contain other nodes",
                node.name,
                node.kind.label().to_lowercase()
            ));
        }
        if node.kind == Kind::Instance || node.source.is_some() {
            return problem("an instance's contents come from its component; edit that instead");
        }
        if kind == Kind::Section && !matches!(node.kind, Kind::Page | Kind::Section) {
            return problem("a section can only go on a page or in another section");
        }
        if node.kind == Kind::VariantSet && kind != Kind::Component {
            return problem("a variant set only holds components");
        }
        if kind == Kind::Component
            && (node.kind == Kind::Component
                || self.ancestors(parent).any(|n| n.kind == Kind::Component))
        {
            return problem("a component can't contain another component; use an instance of it");
        }
        Ok(())
    }

    /// Front-to-back order can't be read off ids, so sort by position in the tree.
    pub fn in_order(&self, ids: &[NodeId]) -> Vec<NodeId> {
        let mut keyed: Vec<(Vec<usize>, NodeId)> = ids
            .iter()
            .map(|id| {
                let mut key = Vec::new();
                let mut at = *id;
                while let Some(parent) = self.node(at).and_then(|n| n.parent) {
                    let place = self
                        .node(parent)
                        .and_then(|p| p.children.iter().position(|c| *c == at));
                    key.push(place.unwrap_or_default());
                    at = parent;
                }
                key.reverse();
                (key, *id)
            })
            .collect();
        keyed.sort();
        keyed.dedup();
        keyed.into_iter().map(|(_, id)| id).collect()
    }

    /// Drops ids whose parent is also in the list, so an operation touches each node once.
    pub fn outermost(&self, ids: &[NodeId]) -> Vec<NodeId> {
        let kept: Vec<NodeId> = ids
            .iter()
            .copied()
            .filter(|id| !self.ancestors(*id).any(|parent| ids.contains(&parent.id)))
            .collect();
        self.in_order(&kept)
    }

    /// Wraps nodes in a new group, frame or boolean shape that takes their place.
    pub fn wrap(&mut self, ids: &[NodeId], wrapper: Node) -> Result<NodeId, Problem> {
        let ids = self.outermost(ids);
        let Some(front) = ids.last().copied() else {
            return problem("nothing to wrap");
        };
        let parent = self
            .get(front)?
            .parent
            .ok_or_else(|| Problem("pages can't be grouped".to_owned()))?;
        let area = self.bounds_of(&ids).unwrap_or(Rect::ZERO);
        let origin = self.world(parent).inverse() * area.origin();
        let place = self
            .get(parent)?
            .children
            .iter()
            .position(|c| *c == front)
            .map(|p| p + 1);
        let id = self.insert(
            parent,
            place,
            Node {
                x: origin.x,
                y: origin.y,
                width: area.width(),
                height: area.height(),
                ..wrapper
            },
        )?;
        self.reparent(&ids, id, None)?;
        Ok(id)
    }

    pub fn combine(
        &mut self,
        ids: &[NodeId],
        operation: BooleanOperation,
    ) -> Result<NodeId, Problem> {
        let ids = self.outermost(ids);
        if ids.len() < 2 {
            return problem("combining shapes needs at least two of them");
        }
        for id in &ids {
            let node = self.get(*id)?;
            let shape = matches!(
                node.kind,
                Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Boolean | Kind::Text
            );
            if !shape {
                return problem(format!(
                    "\"{}\" is not a shape, so it can't be combined",
                    node.name
                ));
            }
        }
        // Subtract keeps the back shape, so the result should look like it too.
        let looks = self.get(ids[0])?.clone();
        self.wrap(
            &ids,
            Node {
                name: format!("{operation:?}"),
                operation,
                fills: looks.fills,
                stroke: looks.stroke,
                effects: looks.effects,
                ..Node::new(Kind::Boolean)
            },
        )
    }

    /// Dissolves a group or frame, leaving its children where they were.
    pub fn unwrap(&mut self, id: NodeId) -> Result<Vec<NodeId>, Problem> {
        let node = self.get(id)?;
        if !matches!(
            node.kind,
            Kind::Group | Kind::Frame | Kind::Section | Kind::Boolean
        ) {
            return problem(format!(
                "\"{}\" is a {} and can't be ungrouped",
                node.name,
                node.kind.label().to_lowercase()
            ));
        }
        let children = node.children.clone();
        let parent = node
            .parent
            .ok_or_else(|| Problem("pages can't be ungrouped".to_owned()))?;
        let place = self.get(parent)?.children.iter().position(|c| *c == id);
        self.reparent(&children, parent, place)?;
        // Moving the last child out already removed a group.
        if self.node(id).is_some() {
            self.remove(id)?;
        }
        Ok(children)
    }

    pub fn copy(&self, ids: &[NodeId]) -> Fragment {
        let roots = self.outermost(ids);
        let mut fragment = Fragment {
            origin: self.key,
            ..Fragment::default()
        };
        for root in &roots {
            for id in self.subtree(*root) {
                let Some(node) = self.node(id) else { continue };
                let mut node = node.clone();
                if id == *root {
                    let at = local_on_page(self, id);
                    (node.x, node.y) = (at.x, at.y);
                    node.rotation = tidy(angle(self.world(id)));
                }
                for paint in node
                    .fills
                    .iter()
                    .chain(node.stroke.as_ref().map(|s| &s.paint))
                {
                    match paint {
                        Paint::Image { asset, .. } => {
                            if let Some(found) = self.assets.get(asset) {
                                fragment.assets.insert(asset.clone(), Arc::clone(found));
                            }
                        }
                        Paint::Saved { name } => {
                            if let Some(color) = self.colors.get(name) {
                                fragment.colors.insert(name.clone(), *color);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(name) = node.text.as_ref().and_then(|t| t.saved_style.clone())
                    && let Some(style) = self.text_styles.get(&name)
                {
                    fragment.text_styles.insert(name, style.clone());
                }
                fragment.nodes.push(node);
            }
        }
        fragment.roots = roots;
        fragment
    }

    /// Pastes under `parent`, keeping each root's position on the page plus `offset`.
    pub fn paste(
        &mut self,
        fragment: &Fragment,
        parent: NodeId,
        index: Option<usize>,
        offset: (f64, f64),
    ) -> Result<Vec<NodeId>, Problem> {
        let new_ids: HashMap<NodeId, NodeId> = fragment
            .nodes
            .iter()
            .map(|node| (node.id, self.fresh_id()))
            .collect();
        for (name, asset) in &fragment.assets {
            self.assets
                .entry(name.clone())
                .or_insert_with(|| Arc::clone(asset));
        }
        for (name, color) in &fragment.colors {
            self.colors.entry(name.clone()).or_insert(*color);
        }
        for (name, style) in &fragment.text_styles {
            self.text_styles
                .entry(name.clone())
                .or_insert_with(|| style.clone());
        }
        let into = self.world(parent).inverse();
        let mut roots = Vec::new();
        for original in &fragment.nodes {
            let id = new_ids[&original.id];
            let root = fragment.roots.contains(&original.id);
            let mut node = original.clone();
            node.id = id;
            node.children = original.children.iter().map(|c| new_ids[c]).collect();
            if root {
                self.check_accepts(parent, node.kind)?;
                node.parent = Some(parent);
                let half = (node.width / 2.0, node.height / 2.0);
                let center = Point::new(node.x + offset.0 + half.0, node.y + offset.1 + half.1);
                let at = into * center - Vec2::new(half.0, half.1);
                (node.x, node.y) = (tidy(at.x), tidy(at.y));
                node.rotation = tidy(node.rotation - angle(self.world(parent)));
                // A copied part of an instance stands on its own.
                if node.source.is_some() {
                    node.source = None;
                }
                roots.push(id);
            } else {
                node.parent = node.parent.and_then(|p| new_ids.get(&p)).copied();
            }
            let home = fragment.origin == self.key;
            node.interactions.retain(|i| {
                i.action
                    .target()
                    .is_none_or(|target| home || new_ids.contains_key(&target))
            });
            for interaction in &mut node.interactions {
                interaction.action = retarget(interaction.action, &new_ids);
            }
            if node.kind == Kind::Instance {
                let copied = node.component.and_then(|c| new_ids.get(&c)).copied();
                node.component = copied
                    .or(node.component)
                    .filter(|c| copied.is_some() || (home && self.is_component(*c)));
                // Without its component there is nothing left to follow.
                if node.component.is_none() {
                    node.kind = Kind::Frame;
                    node.scale = 1.0;
                }
            }
            node.source = node.source.map(|s| new_ids.get(&s).copied().unwrap_or(s));
            self.put(node);
        }
        self.release_orphans(&new_ids.values().copied().collect::<Vec<_>>());
        let mut place = index;
        for id in &roots {
            self.check_no_cycle(*id, parent)?;
            self.link(parent, place, *id);
            place = place.map(|p| p + 1);
        }
        self.drop_dangling_actions();
        Ok(roots)
    }

    /// Puts another node where `id` was, for changes to what kind of node it is.
    pub fn replace(&mut self, id: NodeId, with: Node) -> Result<NodeId, Problem> {
        let old = self.get(id)?;
        if old.source.is_some() {
            return problem("parts of an instance can't be replaced; detach it first");
        }
        let Some(parent) = old.parent else {
            return problem("pages can't be replaced");
        };
        let place = self.get(parent)?.children.iter().position(|c| *c == id);
        // Removing the old one first could take an emptied group along.
        let new = self.insert(parent, place, with)?;
        self.remove(id)?;
        Ok(new)
    }

    /// Turns a shape into text running along `path`, given in the shape's own coordinates.
    pub fn text_on_path(
        &mut self,
        id: NodeId,
        path: BezPath,
        content: &str,
        start: f64,
    ) -> Result<NodeId, Problem> {
        let node = self.get(id)?.clone();
        if !node.kind.carries_text() {
            return problem(format!(
                "\"{}\" is a {} and has no path for text",
                node.name,
                node.kind.label().to_lowercase()
            ));
        }
        if path.segments().next().is_none() {
            return problem(format!("\"{}\" has no path for text", node.name));
        }
        // The text looks like what it replaces, so it shows wherever the shape did.
        let plain = Node::starter(Kind::Text);
        let fills = match (node.fills.is_empty(), node.stroke) {
            (false, _) => node.fills,
            (true, Some(stroke)) => vec![stroke.paint],
            (true, None) => plain.fills.clone(),
        };
        self.replace(
            id,
            Node {
                fills,
                name: content.to_owned(),
                text: Some(Text {
                    content: content.to_owned(),
                    path_start: start.clamp(0.0, 1.0),
                    ..Text::default()
                }),
                // A line has no height, so its view is kept from collapsing.
                outline: Some(Outline {
                    path,
                    view: [node.width.max(1.0), node.height.max(1.0)],
                    even_odd: false,
                }),
                x: node.x,
                y: node.y,
                width: node.width.max(1.0),
                height: node.height.max(1.0),
                rotation: node.rotation,
                opacity: node.opacity,
                sizing_x: Sizing::Fixed,
                sizing_y: Sizing::Fixed,
                floating: node.floating,
                pin_x: node.pin_x,
                pin_y: node.pin_y,
                interactions: node.interactions,
                ..plain
            },
        )
    }

    /// A node with every measurement in it multiplied, its position included.
    pub(super) fn scaled(&self, node: &Node, by: f64) -> Node {
        let mut node = node.clone();
        if (by - 1.0).abs() < 1e-9 {
            return node;
        }
        for value in [&mut node.x, &mut node.y, &mut node.width, &mut node.height]
            .into_iter()
            .chain(&mut node.radius)
        {
            *value *= by;
        }
        if let Some(stroke) = &mut node.stroke {
            stroke.width *= by;
            stroke.dash.iter_mut().for_each(|dash| *dash *= by);
        }
        node.effects.iter_mut().for_each(|effect| effect.scale(by));
        if let Some(layout) = &mut node.layout {
            layout.gap *= by;
            layout.padding.iter_mut().for_each(|side| *side *= by);
        }
        if let Some(text) = &mut node.text {
            // A saved style has one size, so scaled text keeps a copy of its own.
            text.style = self.text_style(text).clone();
            text.saved_style = None;
            text.style.size *= by;
            text.style.letter_spacing *= by;
        }
        if node.kind == Kind::Instance {
            node.scale *= by;
        }
        node
    }

    /// Scales nodes with everything in them: sizes, text, strokes, corners, effects and spacing.
    /// The point `from` on the page ends up at `to`.
    pub fn scale(
        &mut self,
        ids: &[NodeId],
        by: f64,
        from: Point,
        to: Point,
    ) -> Result<(), Problem> {
        if !(0.01..=100.0).contains(&by) {
            return problem("scaling goes from 0.01 to 100 times");
        }
        let middle = |document: &Self, id| {
            let at = document.get(id)?;
            Ok(document.world(id) * Point::new(at.width / 2.0, at.height / 2.0))
        };
        for id in self.outermost(ids) {
            let node = self.get(id)?;
            if node.source.is_some() {
                return problem("parts of an instance can't be scaled; scale the whole instance");
            }
            let Some(parent) = node.parent else {
                return problem("pages can't be scaled");
            };
            let center = to + (middle(self, id)? - from) * by;
            for inner in self.subtree(id) {
                let scaled = self.scaled(self.get(inner)?, by);
                if scaled.width.max(scaled.height) > 1e6 {
                    return problem("that would be too large");
                }
                self.put(scaled);
            }
            let inside = self.world(parent).inverse() * center;
            if let Some(node) = self.raw(id) {
                node.x = tidy(inside.x - node.width / 2.0);
                node.y = tidy(inside.y - node.height / 2.0);
                for sizing in [&mut node.sizing_x, &mut node.sizing_y] {
                    if *sizing == Sizing::Fill {
                        *sizing = Sizing::Fixed;
                    }
                }
            }
        }
        Ok(())
    }

    /// Copies nodes in place, each directly in front of its original.
    pub fn duplicate(&mut self, ids: &[NodeId]) -> Result<Vec<NodeId>, Problem> {
        let mut copies = Vec::new();
        for id in self.outermost(ids) {
            let parent = self
                .get(id)?
                .parent
                .ok_or_else(|| Problem("pages can't be duplicated this way".to_owned()))?;
            let place = self.get(parent)?.children.iter().position(|c| *c == id);
            let fragment = self.copy(&[id]);
            copies.extend(self.paste(&fragment, parent, place.map(|p| p + 1), (0.0, 0.0))?);
        }
        Ok(copies)
    }

    pub fn rename_color(&mut self, from: &str, to: &str) -> Result<(), Problem> {
        if self.colors.contains_key(to) {
            return problem(format!("there is already a color called \"{to}\""));
        }
        let Some(color) = self.colors.remove(from) else {
            return problem(format!("there is no saved color called \"{from}\""));
        };
        self.colors.insert(to.to_owned(), color);
        self.replace_saved(
            from,
            &Paint::Saved {
                name: to.to_owned(),
            },
        );
        Ok(())
    }

    /// Removes a saved color; whatever used it keeps the color it had.
    pub fn remove_color(&mut self, name: &str) -> Result<(), Problem> {
        let Some(color) = self.colors.remove(name) else {
            return problem(format!("there is no saved color called \"{name}\""));
        };
        self.replace_saved(name, &Paint::Solid { color });
        Ok(())
    }

    fn replace_saved(&mut self, saved: &str, with: &Paint) {
        let uses = |paint: &Paint| matches!(paint, Paint::Saved { name } if name == saved);
        for node in self.nodes.values_mut() {
            let found =
                node.fills.iter().any(uses) || node.stroke.as_ref().is_some_and(|s| uses(&s.paint));
            if found {
                let node = Arc::make_mut(node);
                let paints = node
                    .fills
                    .iter_mut()
                    .chain(node.stroke.as_mut().map(|s| &mut s.paint));
                for paint in paints.filter(|p| uses(p)) {
                    *paint = with.clone();
                }
            }
        }
    }

    /// Removes a saved text style; text that used it keeps its look.
    pub fn remove_text_style(&mut self, name: &str) -> Result<(), Problem> {
        let Some(style) = self.text_styles.remove(name) else {
            return problem(format!("there is no text style called \"{name}\""));
        };
        for node in self.nodes.values_mut() {
            let saved = node.text.as_ref().and_then(|t| t.saved_style.as_deref());
            if saved == Some(name)
                && let Some(text) = &mut Arc::make_mut(node).text
            {
                text.saved_style = None;
                text.style = style.clone();
            }
        }
        Ok(())
    }
}

fn retarget(action: Action, ids: &HashMap<NodeId, NodeId>) -> Action {
    let new = |target: NodeId| ids.get(&target).copied().unwrap_or(target);
    match action {
        Action::GoTo { target } => Action::GoTo {
            target: new(target),
        },
        Action::OpenOverlay { target } => Action::OpenOverlay {
            target: new(target),
        },
        Action::ChangeVariant { target } => Action::ChangeVariant {
            target: new(target),
        },
        other => other,
    }
}

fn pinned(pin: Pin, at: f64, size: f64, old: f64, new: f64) -> (f64, f64) {
    match pin {
        Pin::End => (at + new - old, size),
        Pin::Both => (at, (size + new - old).max(0.0)),
        Pin::Center => (at + (new - old) / 2.0, size),
        Pin::Scale if old > 0.0 => (at * new / old, size * new / old),
        Pin::Start | Pin::Scale => (at, size),
    }
}

fn angle(transform: Affine) -> f64 {
    let [a, b, ..] = transform.as_coeffs();
    b.atan2(a).to_degrees()
}

/// Rounds away floating point dust from going through matrices.
fn tidy(value: f64) -> f64 {
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn local_on_page(document: &Document, id: NodeId) -> Point {
    let Some(node) = document.node(id) else {
        return Point::ZERO;
    };
    let center = document.world(id) * Point::new(node.width / 2.0, node.height / 2.0);
    Point::new(center.x - node.width / 2.0, center.y - node.height / 2.0)
}
