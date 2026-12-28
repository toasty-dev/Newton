use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::{Document, Field, Kind, Node, NodeId, Problem, problem};
use crate::layout::{self, text::TextEngine};

/// Children of an instance before it is rebuilt, findable by what they mirrored or by name.
#[derive(Default)]
struct Previous {
    by_source: HashMap<NodeId, Node>,
    by_path: HashMap<String, Node>,
}

impl Document {
    pub fn is_component(&self, id: NodeId) -> bool {
        self.node(id).is_some_and(|n| n.kind == Kind::Component)
    }

    pub fn instances_of(&self, component: NodeId) -> Vec<NodeId> {
        self.nodes
            .values()
            .filter(|n| n.kind == Kind::Instance && n.component == Some(component))
            .map(|n| n.id)
            .collect()
    }

    pub fn components(&self) -> Vec<NodeId> {
        let found: Vec<NodeId> = self
            .nodes
            .values()
            .filter(|n| n.kind == Kind::Component)
            .map(|n| n.id)
            .collect();
        self.in_order(&found)
    }

    /// Turns a frame into a component, or wraps anything else in one.
    pub fn make_component(&mut self, ids: &[NodeId]) -> Result<NodeId, Problem> {
        let ids = self.outermost(ids);
        let Some(first) = ids.first().copied() else {
            return problem("nothing to turn into a component");
        };
        let inside = self
            .ancestors(first)
            .any(|n| n.kind == Kind::Component || n.kind == Kind::Instance);
        let holds = ids
            .iter()
            .flat_map(|id| self.subtree(*id))
            .any(|id| self.is_component(id));
        if inside || holds {
            return problem("a component can't contain another component; use an instance of it");
        }
        let node = self.get(first)?;
        if ids.len() == 1 && node.kind == Kind::Frame {
            if let Some(node) = self.raw(first) {
                node.kind = Kind::Component;
            }
            return Ok(first);
        }
        let name = if ids.len() == 1 {
            node.name.clone()
        } else {
            Kind::Component.label().to_owned()
        };
        self.wrap(
            &ids,
            Node {
                name,
                ..Node::new(Kind::Component)
            },
        )
    }

    /// Puts components in a set. Names like `Button/Hover` become the values of `property`.
    pub fn make_variant_set(&mut self, ids: &[NodeId], property: &str) -> Result<NodeId, Problem> {
        let ids = self.in_order(ids);
        if ids.is_empty() || !ids.iter().all(|id| self.is_component(*id)) {
            return problem("a variant set is made from one or more components");
        }
        if ids
            .iter()
            .any(|id| self.ancestors(*id).any(|n| n.kind == Kind::VariantSet))
        {
            return problem("one of these components already belongs to a variant set");
        }
        let first = self.get(ids[0])?.name.clone();
        let name = first.split('/').next().unwrap_or(&first).trim().to_owned();
        let mut used = BTreeSet::new();
        for id in &ids {
            let Some(node) = self.raw(*id) else { continue };
            if node.variant.is_empty() {
                let own = node.name.rsplit('/').next().unwrap_or_default().trim();
                let base = if own.is_empty() || own == name {
                    "Default"
                } else {
                    own
                };
                let mut value = base.to_owned();
                let mut count = 2;
                while !used.insert(value.clone()) {
                    value = format!("{base} {count}");
                    count += 1;
                }
                node.variant = BTreeMap::from([(property.to_owned(), value)]);
            }
        }
        let set = self.wrap(
            &ids,
            Node {
                name,
                ..Node::new(Kind::VariantSet)
            },
        )?;
        let margin = 24.0;
        for id in &ids {
            if let Some(node) = self.raw(*id) {
                node.x += margin;
                node.y += margin;
            }
        }
        if let Some(node) = self.raw(set) {
            node.x -= margin;
            node.y -= margin;
            node.width += margin * 2.0;
            node.height += margin * 2.0;
        }
        Ok(set)
    }

    /// Every variant that can replace this one, itself included.
    pub fn variants_of(&self, component: NodeId) -> Vec<NodeId> {
        self.node(component)
            .and_then(|n| n.parent)
            .and_then(|p| self.node(p))
            .filter(|p| p.kind == Kind::VariantSet)
            .map(|set| set.children.clone())
            .unwrap_or_default()
    }

    /// The variant closest to `component` that has `property` set to `value`.
    pub fn variant_with(&self, component: NodeId, property: &str, value: &str) -> Option<NodeId> {
        let wanted = &self.node(component)?.variant;
        self.variants_of(component)
            .into_iter()
            .filter(|id| {
                self.node(*id)
                    .is_some_and(|n| n.variant.get(property).is_some_and(|v| v == value))
            })
            .max_by_key(|id| {
                let shared = |n: &Node| {
                    n.variant
                        .iter()
                        .filter(|(k, v)| wanted.get(*k) == Some(v))
                        .count()
                };
                self.node(*id).map_or(0, shared)
            })
    }

    pub fn add_instance(
        &mut self,
        component: NodeId,
        parent: NodeId,
        index: Option<usize>,
        at: (f64, f64),
    ) -> Result<NodeId, Problem> {
        let source = self.get(component)?;
        if source.kind != Kind::Component {
            return problem(format!("\"{}\" is not a component", source.name));
        }
        let node = Node {
            component: Some(component),
            x: at.0,
            y: at.1,
            name: self.display_name(component),
            width: source.width,
            height: source.height,
            sizing_x: source.sizing_x,
            sizing_y: source.sizing_y,
            ..Node::new(Kind::Instance)
        };
        let id = self.insert(parent, index, node)?;
        self.check_no_cycle(id, parent)?;
        self.rebuild(id);
        Ok(id)
    }

    /// A variant goes by the name of its set.
    pub fn display_name(&self, component: NodeId) -> String {
        let Some(node) = self.node(component) else {
            return String::new();
        };
        node.parent
            .and_then(|p| self.node(p))
            .filter(|p| p.kind == Kind::VariantSet)
            .unwrap_or(node)
            .name
            .clone()
    }

    /// Points an instance at another component, keeping overrides on layers with matching names.
    pub fn swap(&mut self, instance: NodeId, component: NodeId) -> Result<(), Problem> {
        if self.get(instance)?.kind != Kind::Instance {
            return problem("only an instance can change its component");
        }
        if !self.is_component(component) {
            return problem(format!("node {component} is not a component"));
        }
        self.update(instance, |node| node.component = Some(component))?;
        if let Some(parent) = self.get(instance)?.parent {
            self.check_no_cycle(instance, parent)?;
        }
        self.rebuild(instance);
        Ok(())
    }

    /// Turns an instance into ordinary layers.
    pub fn detach(&mut self, instance: NodeId) -> Result<(), Problem> {
        let node = self.get(instance)?;
        if node.kind != Kind::Instance {
            return problem("only an instance can be detached");
        }
        if node.source.is_some() {
            return problem("detach the outer instance first");
        }
        if let Some(node) = self.raw(instance) {
            node.kind = Kind::Frame;
            node.component = None;
            node.scale = 1.0;
            node.overrides.clear();
        }
        let inside = self.subtree(instance);
        self.release_orphans(&inside);
        Ok(())
    }

    /// Drops the mirror link from nodes that are no longer inside any instance.
    pub(super) fn release_orphans(&mut self, ids: &[NodeId]) {
        for id in ids {
            let Some(node) = self.node(*id) else { continue };
            if node.source.is_some() && !self.ancestors(*id).any(|n| n.kind == Kind::Instance) {
                let nested = node.kind == Kind::Instance;
                if let Some(node) = self.raw(*id) {
                    node.source = None;
                    if !nested {
                        node.overrides.clear();
                    }
                }
            }
        }
    }

    /// Refuses a move that would put a component inside itself through its instances.
    pub(super) fn check_no_cycle(&self, moved: NodeId, parent: NodeId) -> Result<(), Problem> {
        let Some(home) = std::iter::once(parent)
            .chain(self.ancestors(parent).map(|n| n.id))
            .find(|id| self.is_component(*id))
        else {
            return Ok(());
        };
        let mut seen = HashSet::new();
        let mut waiting = self.used_by(moved);
        while let Some(component) = waiting.pop() {
            if component == home {
                return problem("a component can't contain an instance of itself");
            }
            if seen.insert(component) {
                waiting.extend(self.used_by(component));
            }
        }
        Ok(())
    }

    /// Components that instances inside `root` are copies of.
    fn used_by(&self, root: NodeId) -> Vec<NodeId> {
        self.subtree(root)
            .into_iter()
            .filter_map(|id| self.node(id))
            .filter(|n| n.kind == Kind::Instance)
            .filter_map(|n| n.component)
            .collect()
    }

    /// Rebuilds an instance's contents from its component, keeping overrides.
    pub(super) fn rebuild(&mut self, instance: NodeId) {
        let Some(old) = self.node(instance).cloned() else {
            return;
        };
        let Some(component) = old.component.and_then(|c| self.node(c)) else {
            return;
        };
        let component = self.scaled(component, old.scale);
        let mut previous = Previous::default();
        for child in &old.children {
            self.collect(*child, "", &mut previous);
        }
        let mut node = Node {
            id: old.id,
            kind: Kind::Instance,
            name: old.name.clone(),
            parent: old.parent,
            children: Vec::new(),
            x: old.x,
            y: old.y,
            rotation: old.rotation,
            locked: old.locked,
            floating: old.floating,
            pin_x: old.pin_x,
            pin_y: old.pin_y,
            component: Some(component.id),
            scale: old.scale,
            variant: BTreeMap::new(),
            source: old.source,
            overrides: BTreeSet::new(),
            ..component.clone()
        };
        node.take_overrides(&old);
        // The size is applied by stretching below, so pinned contents follow it.
        let size = (node.width, node.height);
        (node.width, node.height) = (component.width, component.height);
        node.children = component
            .children
            .iter()
            .map(|child| self.mirror(*child, (instance, old.scale), "", &mut previous))
            .collect();
        self.put(node);
        self.stretch(instance, size.0, size.1);
    }

    fn collect(&mut self, id: NodeId, path: &str, previous: &mut Previous) {
        let Some(node) = self.node(id).cloned() else {
            return;
        };
        let path = format!("{path}/{}", node.name);
        for child in &node.children {
            self.collect(*child, &path, previous);
        }
        self.drop_node(id);
        previous.by_path.entry(path).or_insert_with(|| node.clone());
        if let Some(source) = node.source {
            previous.by_source.insert(source, node);
        }
    }

    fn mirror(
        &mut self,
        source: NodeId,
        (parent, scale): (NodeId, f64),
        path: &str,
        previous: &mut Previous,
    ) -> NodeId {
        let Some(original) = self.node(source) else {
            return source;
        };
        let original = self.scaled(original, scale);
        let path = format!("{path}/{}", original.name);
        let old = previous
            .by_source
            .remove(&source)
            .or_else(|| previous.by_path.get(&path).cloned())
            .filter(|old| old.kind == original.kind && self.node(old.id).is_none());
        let id = old.as_ref().map_or_else(|| self.fresh_id(), |old| old.id);
        let mut node = Node {
            id,
            parent: Some(parent),
            source: Some(source),
            overrides: BTreeSet::new(),
            ..original.clone()
        };
        if let Some(old) = &old {
            node.take_overrides(old);
        }
        let mut inside = original.children;
        let mut scale = scale;
        // A nested instance that was pointed elsewhere mirrors its new component.
        if node.kind == Kind::Instance
            && node.overrides.contains(&Field::Component)
            && let Some(other) = node.component.and_then(|c| self.node(c))
        {
            // Its contents come straight from that component, so they take the whole scale.
            scale = node.scale;
            let other = self.scaled(other, scale);
            inside.clone_from(&other.children);
            let held = Node {
                overrides: node.overrides.clone(),
                ..node.clone()
            };
            node = Node {
                id,
                kind: Kind::Instance,
                name: node.name,
                parent: node.parent,
                x: node.x,
                y: node.y,
                rotation: node.rotation,
                floating: node.floating,
                pin_x: node.pin_x,
                pin_y: node.pin_y,
                component: node.component,
                scale,
                source: node.source,
                variant: BTreeMap::new(),
                ..other
            };
            node.take_overrides(&held);
        }
        let size = (node.width, node.height);
        if node.overrides.contains(&Field::Size) {
            (node.width, node.height) = (original.width, original.height);
        }
        // Claim the id first, so a same-named sibling can't take it too.
        self.put(Node {
            children: Vec::new(),
            ..node.clone()
        });
        node.children = inside
            .iter()
            .map(|child| self.mirror(*child, (id, scale), &path, previous))
            .collect();
        self.put(node);
        self.stretch(id, size.0, size.1);
        id
    }

    /// Brings instances, groups and auto layout up to date with whatever changed since `before`.
    pub(crate) fn settle(&mut self, before: &Self, text: &mut TextEngine) {
        let mut changed: HashSet<NodeId> = self
            .nodes
            .iter()
            .filter(|(id, node)| {
                before
                    .nodes
                    .get(id)
                    .is_none_or(|old| !Arc::ptr_eq(old, node) && !self.only_moved(old, node))
            })
            .map(|(id, _)| *id)
            .collect();
        // Saved styles can affect text anywhere.
        if self.text_styles != before.text_styles {
            changed.extend(
                self.nodes
                    .values()
                    .filter(|n| n.text.is_some())
                    .map(|n| n.id),
            );
        }
        if changed.is_empty() {
            return;
        }
        let mut touched: HashSet<NodeId> = HashSet::new();
        for id in &changed {
            touched.insert(*id);
            touched.extend(self.ancestors(*id).map(|n| n.id));
        }
        for component in self.components_inside_out() {
            if self.refresh_instances(component, &touched) {
                touched.insert(component);
                touched.extend(self.ancestors(component).map(|n| n.id));
            }
            if touched.contains(&component) {
                layout::arrange(self, component, text);
            }
        }
        for page in self.pages.clone() {
            let tops = self.node(page).map(|p| p.children.clone());
            for top in tops.unwrap_or_default() {
                if self.is_component(top) {
                    continue;
                }
                if self.refresh_instances(top, &touched) || touched.contains(&top) {
                    layout::arrange(self, top, text);
                }
            }
        }
    }

    /// Whether a node just sits somewhere else in a place where nothing arranges itself around it.
    fn only_moved(&self, before: &Node, after: &Node) -> bool {
        let free = |node: &Node| {
            node.layout.is_none() && matches!(node.kind, Kind::Page | Kind::Section | Kind::Frame)
        };
        after.parent.is_some()
            && self.ancestors(after.id).all(free)
            && *before
                == Node {
                    x: before.x,
                    y: before.y,
                    ..after.clone()
                }
    }

    /// Rebuilds the outermost instances under `root` whose components changed.
    fn refresh_instances(&mut self, root: NodeId, touched: &HashSet<NodeId>) -> bool {
        let mut any = false;
        let mut waiting = vec![root];
        while let Some(id) = waiting.pop() {
            let Some(node) = self.node(id) else { continue };
            // Components are handled on their own, before anything that uses them.
            if id != root && node.kind == Kind::Component {
                continue;
            }
            if node.kind == Kind::Instance {
                let stale = self
                    .used_by(id)
                    .iter()
                    .any(|component| touched.contains(component));
                if stale {
                    self.rebuild(id);
                    any = true;
                }
            } else {
                waiting.extend(node.children.iter().copied());
            }
        }
        any
    }

    /// Components ordered so each comes after the ones it uses.
    fn components_inside_out(&self) -> Vec<NodeId> {
        fn visit(
            document: &Document,
            id: NodeId,
            seen: &mut HashSet<NodeId>,
            order: &mut Vec<NodeId>,
        ) {
            if !seen.insert(id) {
                return;
            }
            for used in document.used_by(id) {
                visit(document, used, seen, order);
            }
            order.push(id);
        }
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        let all: Vec<NodeId> = self
            .nodes
            .values()
            .filter(|n| n.kind == Kind::Component)
            .map(|n| n.id)
            .collect();
        for id in all {
            visit(self, id, &mut seen, &mut order);
        }
        order
    }
}
