//! Reading and changing nodes as JSON, the way agents and files see them.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::{Color, Document, Kind, Node, NodeId, Paint, Problem, Sizing, Text, problem};

static PLAIN: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    let mut plain = as_map(&Node::default());
    // The kind is always worth stating.
    plain.remove("type");
    plain
});

fn as_map(node: &Node) -> Map<String, Value> {
    match serde_json::to_value(node) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// A node as JSON without the properties still at their defaults.
pub fn compact(node: &Node) -> Value {
    let mut map = as_map(node);
    map.retain(|key, value| PLAIN.get(key) != Some(value));
    Value::Object(map)
}

/// A node with its contents nested inside, down to `depth` levels.
pub fn describe(document: &Document, id: NodeId, depth: usize) -> Value {
    let Some(node) = document.node(id) else {
        return Value::Null;
    };
    let mut value = compact(node);
    if let Value::Object(map) = &mut value {
        map.remove("parent");
        for (key, amount) in [("x", node.x), ("y", node.y)] {
            map.insert(key.to_owned(), json!(amount));
        }
        for (key, amount) in [("width", node.width), ("height", node.height)] {
            map.insert(key.to_owned(), json!(amount));
        }
        if !node.children.is_empty() {
            let inside = if depth == 0 {
                json!(format!("{} not shown", node.children.len()))
            } else {
                node.children
                    .iter()
                    .map(|child| describe(document, *child, depth - 1))
                    .collect()
            };
            map.insert("children".to_owned(), inside);
        }
    }
    value
}

impl Node {
    /// What a newly drawn node of this kind looks like.
    pub fn starter(kind: Kind) -> Self {
        let solid = |channels| {
            vec![Paint::Solid {
                color: Color(channels),
            }]
        };
        let mut node = Self::new(kind);
        match kind {
            Kind::Frame | Kind::Component => {
                node.fills = solid([255; 4]);
                node.clip = true;
            }
            Kind::Section => {
                node.fills = solid([128, 128, 128, 31]);
                node.stroke = Some(super::Stroke {
                    paint: Paint::Solid {
                        color: Color([128, 128, 128, 102]),
                    },
                    ..super::Stroke::default()
                });
                node.radius = [8.0; 4];
            }
            Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Boolean => {
                node.fills = solid([217, 217, 217, 255]);
            }
            Kind::Line => {
                node.height = 0.0;
                node.stroke = Some(super::Stroke {
                    align: super::StrokeAlign::Center,
                    ..super::Stroke::default()
                });
            }
            Kind::Text => {
                node.fills = solid([17, 17, 17, 255]);
                node.text = Some(Text::default());
                node.sizing_x = Sizing::Hug;
                node.sizing_y = Sizing::Hug;
            }
            _ => {}
        }
        node
    }
}

/// Fields that describe the tree itself and only change through their own operations.
const STRUCTURE: [(&str, &str); 7] = [
    ("id", "ids never change"),
    ("type", "a node's type can't change"),
    ("parent", "move the node instead"),
    ("children", "create, move or delete the children instead"),
    ("scale", "use the scale_nodes tool"),
    ("source", "it is managed by Newton"),
    ("overrides", "it is managed by Newton"),
];

/// Applies a partial JSON description. Objects merge, and `null` restores a default.
pub fn patch(document: &mut Document, id: NodeId, changes: Value) -> Result<(), Problem> {
    let Value::Object(mut changes) = changes else {
        return problem("expected an object of properties to change");
    };
    let node = document.get(id)?;
    let name = node.name.clone();
    for (key, why) in STRUCTURE {
        if changes.contains_key(key) {
            return problem(format!("\"{key}\" can't be set on \"{name}\": {why}"));
        }
    }
    shorthand(&mut changes);
    if let Some(component) = changes.remove("component") {
        let component = serde_json::from_value(component)
            .map_err(|_| Problem("\"component\" should be the id of a component".to_owned()))?;
        document.swap(id, component)?;
    }
    let before = document.get(id)?.clone();
    let sized = ["width", "height"].map(|key| changes.contains_key(key));
    let set_sizing = ["sizing_x", "sizing_y"].map(|key| changes.contains_key(key));
    let mut merged = as_map(&before);
    merge(&mut merged, changes, Some(&PLAIN));
    let mut after: Node = serde_json::from_value(Value::Object(merged))
        .map_err(|e| Problem(format!("can't change \"{name}\": {e}")))?;
    validate(document, &after)?;
    let size = (after.width, after.height);
    // Resizing goes through `resize`, so pinned contents move along.
    (after.width, after.height) = (before.width, before.height);
    document.update(id, |node| *node = after)?;
    if sized.contains(&true) {
        document.resize(id, size.0, size.1)?;
        let sizing = document.get(id)?.clone();
        document.update(id, |node| {
            // An explicit number means fixed, unless the same change says otherwise.
            for (axis, field) in [&mut node.sizing_x, &mut node.sizing_y]
                .into_iter()
                .enumerate()
            {
                if sized[axis] && !set_sizing[axis] {
                    *field = Sizing::Fixed;
                } else if set_sizing[axis] {
                    *field = [before_sizing(&sizing, 0), before_sizing(&sizing, 1)][axis];
                }
            }
        })?;
    }
    Ok(())
}

const fn before_sizing(node: &Node, axis: usize) -> Sizing {
    if axis == 0 {
        node.sizing_x
    } else {
        node.sizing_y
    }
}

/// `"text": "Hi"` for `{"content": "Hi"}`, and `"width": "fill"` for `"sizing_x": "fill"`.
fn shorthand(changes: &mut Map<String, Value>) {
    if let Some(Value::String(content)) = changes.get("text") {
        let content = content.clone();
        changes.insert("text".to_owned(), json!({ "content": content }));
    }
    for (size, sizing) in [("width", "sizing_x"), ("height", "sizing_y")] {
        if let Some(Value::String(mode)) = changes.get(size) {
            let mode = mode.clone();
            changes.remove(size);
            changes.insert(sizing.to_owned(), json!(mode));
        }
    }
}

fn merge(
    into: &mut Map<String, Value>,
    changes: Map<String, Value>,
    plain: Option<&Map<String, Value>>,
) {
    for (key, value) in changes {
        match (into.get_mut(&key), value) {
            (_, Value::Null) => {
                match plain.and_then(|p| p.get(&key)) {
                    Some(default) => into.insert(key, default.clone()),
                    None => into.remove(&key),
                };
            }
            (Some(Value::Object(old)), Value::Object(new))
                // A different "type" means a different set of properties, so nothing carries over.
                if new.get("type").is_none_or(|t| Some(t) == old.get("type")) =>
            {
                merge(old, new, None);
            }
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

fn validate(document: &Document, node: &Node) -> Result<(), Problem> {
    let name = &node.name;
    let numbers = [node.x, node.y, node.width, node.height, node.rotation];
    if numbers.iter().any(|n| !n.is_finite() || n.abs() > 1e6) {
        return problem(format!("\"{name}\" has a position or size out of range"));
    }
    if node.width < 0.0 || node.height < 0.0 {
        return problem(format!("\"{name}\" can't have a negative size"));
    }
    if !(0.0..=1.0).contains(&node.opacity) {
        return problem(format!("\"opacity\" of \"{name}\" should be from 0 to 1"));
    }
    if node.text.is_some() != (node.kind == Kind::Text) {
        return problem(format!(
            "\"text\" only belongs on text nodes, not \"{name}\""
        ));
    }
    if node.outline.is_some() && !matches!(node.kind, Kind::Path | Kind::Text) {
        return problem(format!(
            "\"outline\" only belongs on path and text nodes, not \"{name}\""
        ));
    }
    if let Some(text) = &node.text
        && !(0.0..=1.0).contains(&text.path_start)
    {
        return problem(format!(
            "\"path_start\" of \"{name}\" should be from 0 to 1"
        ));
    }
    if node.layout.is_some() && !node.kind.is_frame() {
        return problem(format!(
            "\"layout\" only belongs on frames and components, not \"{name}\""
        ));
    }
    if !node.variant.is_empty() && node.kind != Kind::Component {
        return problem(format!(
            "\"variant\" only belongs on components, not \"{name}\""
        ));
    }
    for paint in node
        .fills
        .iter()
        .chain(node.stroke.as_ref().map(|s| &s.paint))
    {
        match paint {
            Paint::Saved { name } if !document.colors.contains_key(name) => {
                return problem(format!("there is no saved color called \"{name}\""));
            }
            Paint::Image { asset, .. } if !document.assets.contains_key(asset) => {
                return problem(format!(
                    "there is no image \"{asset}\"; import it first to get its id"
                ));
            }
            Paint::Linear { stops, .. } | Paint::Radial { stops, .. } if stops.is_empty() => {
                return problem("a gradient needs at least one stop");
            }
            _ => {}
        }
    }
    if let Some(style) = node.text.as_ref().and_then(|t| t.saved_style.as_ref())
        && !document.text_styles.contains_key(style)
    {
        return problem(format!("there is no text style called \"{style}\""));
    }
    for interaction in &node.interactions {
        if let Some(target) = interaction.action.target() {
            document.get(target)?;
        }
    }
    Ok(())
}

/// Creates a node and everything nested in its `children`.
pub fn insert_tree(
    document: &mut Document,
    parent: NodeId,
    index: Option<usize>,
    tree: Value,
) -> Result<NodeId, Problem> {
    let Value::Object(mut tree) = tree else {
        return problem("each node should be an object with a \"type\"");
    };
    let kind: Kind = match tree.remove("type") {
        Some(kind) => {
            serde_json::from_value(kind).map_err(|e| Problem(format!("bad \"type\": {e}")))?
        }
        None => return problem("each node needs a \"type\", such as \"frame\" or \"text\""),
    };
    let children = match tree.remove("children") {
        Some(Value::Array(children)) => children,
        None => Vec::new(),
        Some(_) => return problem("\"children\" should be a list of nodes"),
    };
    if kind == Kind::Instance {
        return insert_instance(document, parent, index, tree, &children);
    }
    let mut node = Node::starter(kind);
    if tree.get("layout").is_some_and(Value::is_object) {
        // Auto layout frames size themselves unless told otherwise.
        for (size, sizing, field) in [
            ("width", "sizing_x", &mut node.sizing_x),
            ("height", "sizing_y", &mut node.sizing_y),
        ] {
            if !tree.contains_key(size) && !tree.contains_key(sizing) {
                *field = Sizing::Hug;
            }
        }
    }
    if kind == Kind::Boolean && children.len() < 2 {
        return problem("a boolean needs at least two shapes in \"children\"");
    }
    let id = document.insert(parent, index, node)?;
    patch(document, id, Value::Object(tree))?;
    for child in children {
        insert_tree(document, id, None, child)?;
    }
    Ok(id)
}

fn insert_instance(
    document: &mut Document,
    parent: NodeId,
    index: Option<usize>,
    mut tree: Map<String, Value>,
    children: &[Value],
) -> Result<NodeId, Problem> {
    if !children.is_empty() {
        return problem(
            "an instance can't have \"children\"; use \"contents\" to change its layers",
        );
    }
    let component = tree
        .remove("component")
        .and_then(|id| serde_json::from_value(id).ok())
        .ok_or_else(|| Problem("an instance needs the id of its \"component\"".to_owned()))?;
    let contents = tree.remove("contents");
    let id = document.add_instance(component, parent, index, (0.0, 0.0))?;
    patch(document, id, Value::Object(tree))?;
    if let Some(contents) = contents {
        patch_contents(document, id, contents)?;
    }
    Ok(id)
}

/// The first layer called `name`, or one reached through others as in `Confirm/Label`.
fn layer_called(document: &Document, root: NodeId, name: &str) -> Option<NodeId> {
    let inside = document.subtree(root);
    let called = |name: &str| {
        let is = |id: &&NodeId| document.node(**id).is_some_and(|n| n.name == name);
        inside.iter().skip(1).find(is).copied()
    };
    called(name).or_else(|| {
        let (first, rest) = name.split_once('/')?;
        layer_called(document, called(first.trim())?, rest.trim())
    })
}

/// Changes layers inside an instance by name, such as `{"Label": {"text": "Save"}}`.
pub fn patch_contents(
    document: &mut Document,
    instance: NodeId,
    contents: Value,
) -> Result<(), Problem> {
    let Value::Object(contents) = contents else {
        return problem("\"contents\" should map layer names to changes");
    };
    let node = document.get(instance)?;
    if node.kind != Kind::Instance {
        return problem(format!(
            "\"contents\" only works on instances; change the layers inside \"{}\" by their ids",
            node.name
        ));
    }
    for (name, changes) in contents {
        let Some(id) = layer_called(document, instance, &name) else {
            let inside = document.subtree(instance);
            let names = inside.iter().skip(1).filter_map(|id| document.node(*id));
            let known: Vec<&str> = names.map(|n| n.name.as_str()).collect();
            return problem(format!(
                "the instance has no layer \"{name}\"; it has {}",
                known.join(", ")
            ));
        };
        patch(document, id, changes)?;
    }
    Ok(())
}
