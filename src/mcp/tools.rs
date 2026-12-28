//! The tools agents can call. The same code runs inside the app and headless.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use vello_gpu::kurbo::Rect;

use super::workspace::Workspace;
use crate::document::patch::{describe, insert_tree, patch, patch_contents};
use crate::document::{
    BooleanOperation, Color, Document, Interaction, Kind, Node, NodeId, Problem, Session,
    TextStyle, file, problem,
};
use crate::geometry::silhouette;
use crate::import;
use crate::layout::text::TextEngine;
use crate::render::gpu::Gpu;
use crate::render::painter::Painter;
use crate::starters;

const LARGEST_SHOT: f64 = 1600.0;

pub struct Tool {
    pub name: &'static str,
    pub about: &'static str,
    pub writes: bool,
    pub destroys: bool,
    pub properties: fn() -> Value,
    pub required: &'static [&'static str],
}

fn ids(about: &str) -> Value {
    json!({"type": "array", "items": {"type": "integer"}, "description": about})
}

fn id(about: &str) -> Value {
    json!({"type": "integer", "description": about})
}

fn text(about: &str) -> Value {
    json!({"type": "string", "description": about})
}

const fn read(
    name: &'static str,
    about: &'static str,
    properties: fn() -> Value,
    required: &'static [&'static str],
) -> Tool {
    Tool {
        name,
        about,
        writes: false,
        destroys: false,
        properties,
        required,
    }
}

const fn write(
    name: &'static str,
    about: &'static str,
    properties: fn() -> Value,
    required: &'static [&'static str],
) -> Tool {
    Tool {
        name,
        about,
        writes: true,
        destroys: false,
        properties,
        required,
    }
}

pub const TOOLS: &[Tool] = &[
    read(
        "list_documents",
        "Lists documents open in the app.",
        || json!({}),
        &[],
    ),
    write(
        "create_document",
        "Creates an empty .newton file.",
        || json!({"file": text("Path of the new file, ending in .newton")}),
        &["file"],
    ),
    read(
        "get_tree",
        "Shows pages and their contents as nested nodes. Properties at their defaults are left out.",
        || {
            json!({
                "node": id("Start here instead of showing every page"),
                "depth": {"type": "integer", "description": "Levels to show, 3 by default"}
            })
        },
        &[],
    ),
    read(
        "get_nodes",
        "Shows full details of some nodes and everything in them.",
        || json!({"nodes": ids("Node ids")}),
        &["nodes"],
    ),
    read(
        "get_selection",
        "Shows what the user has selected in the app.",
        || json!({}),
        &[],
    ),
    read(
        "list_components",
        "Lists components and variants, with the layers whose contents can be changed.",
        || json!({}),
        &[],
    ),
    read(
        "list_styles",
        "Lists saved colors and text styles.",
        || json!({}),
        &[],
    ),
    read(
        "list_fonts",
        "Lists installed font families.",
        || json!({"search": text("Only families containing this")}),
        &[],
    ),
    read(
        "screenshot",
        "Draws nodes, or the whole current page, as an image.",
        || {
            json!({
                "nodes": ids("Nodes to draw. Leave out for the whole page"),
                "scale": {"type": "number", "description": "1 by default. The image is limited to 1600 pixels a side"}
            })
        },
        &[],
    ),
    write(
        "create_nodes",
        "Creates nodes, each with its own nested children, so a whole screen fits in one call. Returns the ids by name.",
        || {
            json!({
                "parent": id("Where to put them. The current page if left out"),
                "index": {"type": "integer", "description": "Position from the back. In front of everything if left out"},
                "nodes": {"type": "array", "items": {"type": "object"}, "description": "Nodes as described in the instructions"}
            })
        },
        &["nodes"],
    ),
    write(
        "update_nodes",
        "Changes properties of existing nodes. Objects merge with what is there; null restores a default.",
        || {
            json!({"changes": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "node": id("Node id"),
                    "set": {"type": "object", "description": "Properties to change"},
                    "contents": {"type": "object", "description": "For instances: changes to layers inside, by layer name"}
                },
                "required": ["node"]
            }}})
        },
        &["changes"],
    ),
    Tool {
        name: "delete_nodes",
        about: "Deletes nodes and everything in them.",
        writes: true,
        destroys: true,
        properties: || json!({"nodes": ids("Node ids")}),
        required: &["nodes"],
    },
    write(
        "move_nodes",
        "Moves nodes into another parent or changes their stacking order. They keep their place on the page.",
        || {
            json!({
                "nodes": ids("Node ids"),
                "parent": id("New parent"),
                "index": {"type": "integer", "description": "Position from the back. In front if left out"}
            })
        },
        &["nodes", "parent"],
    ),
    write(
        "group_nodes",
        "Puts nodes in a group.",
        || json!({"nodes": ids("Node ids"), "name": text("Name of the group")}),
        &["nodes"],
    ),
    write(
        "ungroup_nodes",
        "Dissolves groups or frames, keeping their contents.",
        || json!({"nodes": ids("Node ids")}),
        &["nodes"],
    ),
    write(
        "create_component",
        "Turns a frame, or several nodes together, into a reusable component.",
        || json!({"nodes": ids("Node ids"), "name": text("Name of the component")}),
        &["nodes"],
    ),
    write(
        "add_starter_kit",
        "Adds a page of ready components (buttons, inputs, cards, bars, dialogs) with colors and text styles, and lists them.",
        || json!({}),
        &[],
    ),
    write(
        "create_variant_set",
        "Combines components into variants of one component. Names like Button/Hover become the values.",
        || json!({"components": ids("Component ids"), "property": text("What differs between them, such as State")}),
        &["components"],
    ),
    write(
        "create_instance",
        "Places a copy of a component.",
        || {
            json!({
                "component": id("Component id"),
                "parent": id("Where to put it. The current page if left out"),
                "x": {"type": "number"}, "y": {"type": "number"},
                "contents": {"type": "object", "description": "Changes to layers inside, by layer name"}
            })
        },
        &["component"],
    ),
    write(
        "scale_nodes",
        "Resizes nodes with everything in them in proportion: text, strokes, corners, effects and spacing. Their top left corner stays in place.",
        || {
            json!({
                "nodes": ids("Node ids"),
                "by": {"type": "number", "description": "2 doubles the size, 0.5 halves it"}
            })
        },
        &["nodes", "by"],
    ),
    write(
        "text_on_path",
        "Turns a shape, line or path into text that runs along its outline. Returns the id of the text.",
        || {
            json!({
                "node": id("Rectangle, ellipse, line, path or boolean"),
                "text": text("What it says"),
                "start": {"type": "number", "description": "Where on the outline the text begins, 0 to 1. 0 by default"}
            })
        },
        &["node", "text"],
    ),
    write(
        "boolean_operation",
        "Combines shapes into one. The originals stay editable inside it.",
        || {
            json!({
                "nodes": ids("Two or more shapes"),
                "operation": {"type": "string", "enum": ["union", "subtract", "intersect", "exclude"]}
            })
        },
        &["nodes", "operation"],
    ),
    write(
        "set_styles",
        "Saves colors and text styles for use by name. null removes one.",
        || {
            json!({
                "colors": {"type": "object", "description": "Name to #rrggbb"},
                "text_styles": {"type": "object", "description": "Name to a text style, such as {\"size\":24,\"weight\":700}"}
            })
        },
        &[],
    ),
    write(
        "set_interactions",
        "Replaces a node's prototype interactions, or marks the frame the prototype starts on.",
        || {
            json!({
                "node": id("Node id"),
                "interactions": {"type": "array", "items": {"type": "object"}},
                "start": {"type": "boolean", "description": "Start the prototype on this frame"}
            })
        },
        &["node"],
    ),
    write(
        "add_page",
        "Adds a page.",
        || json!({"name": text("Page name")}),
        &["name"],
    ),
    write(
        "import_svg",
        "Adds an SVG as editable vectors. Good for icons.",
        || {
            json!({
                "svg": text("SVG source, or the path of an .svg file"),
                "name": text("Name for the frame around it"),
                "parent": id("Where to put it. The current page if left out"),
                "x": {"type": "number"}, "y": {"type": "number"}
            })
        },
        &["svg"],
    ),
    write(
        "import_image",
        "Loads an image and returns the asset id to use in an image fill.",
        || json!({"path": text("Path of a PNG, JPEG, WebP or GIF file"), "base64": text("The image itself, instead of a path")}),
        &[],
    ),
    read(
        "export",
        "Saves nodes to a PNG or SVG file.",
        || {
            json!({
                "nodes": ids("Nodes to export. Leave out for the whole page"),
                "path": text("Where to save, ending in .png or .svg"),
                "scale": {"type": "number", "description": "For PNG, 2 by default"}
            })
        },
        &["path"],
    ),
    write("undo", "Takes back the last change.", || json!({}), &[]),
    write(
        "redo",
        "Brings back a change that was undone.",
        || json!({}),
        &[],
    ),
];

#[derive(Debug, Default)]
pub struct Reply {
    pub value: Value,
    pub png: Option<Vec<u8>>,
}

impl From<Value> for Reply {
    fn from(value: Value) -> Self {
        Self { value, png: None }
    }
}

/// Creates the painter on first use, since most calls never draw.
#[derive(Debug, Default)]
pub struct Studio {
    painter: Option<Painter>,
    /// Its own, so drawing doesn't need the open design's.
    text: Option<TextEngine>,
}

impl Studio {
    fn painter(&mut self) -> Result<&mut Painter, Problem> {
        if self.painter.is_none() {
            let gpu = Gpu::headless().map_err(|e| Problem(e.0))?;
            self.painter = Some(Painter::new(gpu));
        }
        self.painter
            .as_mut()
            .ok_or_else(|| Problem("drawing is not available".to_owned()))
    }

    pub fn png(
        &mut self,
        document: &Document,
        nodes: &[NodeId],
        scale: f64,
    ) -> Result<Vec<u8>, Problem> {
        let mut text = self.text.take().unwrap_or_default();
        let picture = self.painter().and_then(|painter| {
            painter
                .snapshot(document, &mut text, nodes, scale)
                .map_err(|e| Problem(e.0))
        });
        self.text = Some(text);
        let picture = picture?;
        let mut png = Vec::new();
        picture
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| Problem(format!("can't write the image: {e}")))?;
        Ok(png)
    }
}

fn read_arguments<T: DeserializeOwned>(arguments: Value) -> Result<T, Problem> {
    serde_json::from_value(arguments).map_err(|e| Problem(format!("bad arguments: {e}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nodes {
    nodes: Vec<NodeId>,
    name: Option<String>,
}

pub fn call(
    workspace: &mut Workspace,
    studio: &mut Studio,
    name: &str,
    arguments: Value,
) -> Result<Reply, Problem> {
    let reply = match name {
        "get_tree" | "get_nodes" | "get_selection" | "list_components" | "list_styles"
        | "list_fonts" => look(workspace, name, arguments)?.into(),
        name if draws(name) => {
            let document = Arc::clone(workspace.session.document());
            return picture(&document, workspace.page, studio, name, arguments);
        }
        "create_nodes" | "create_instance" | "import_svg" | "import_image" | "add_page" => {
            create(workspace, name, arguments)?.into()
        }
        "undo" | "redo" => {
            let done = if name == "undo" {
                workspace.session.undo()
            } else {
                workspace.session.redo()
            };
            if !done {
                return problem(format!("there is nothing to {name}"));
            }
            json!({"done": true}).into()
        }
        "add_starter_kit" => {
            workspace.session.edit(starters::add_kit)?;
            look(workspace, "list_components", Value::Null)?.into()
        }
        _ => change(workspace, name, arguments)?.into(),
    };
    workspace.tidy();
    Ok(reply)
}

fn look(workspace: &Workspace, name: &str, arguments: Value) -> Result<Value, Problem> {
    let document = workspace.session.document();
    Ok(match name {
        "get_tree" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                node: Option<NodeId>,
                depth: Option<usize>,
            }
            let wanted: Arguments = read_arguments(arguments)?;
            let depth = wanted.depth.unwrap_or(3);
            if let Some(node) = wanted.node {
                document.get(node)?;
                describe(document, node, depth)
            } else {
                let pages: Vec<Value> = document
                    .pages
                    .iter()
                    .map(|page| describe(document, *page, depth))
                    .collect();
                json!({"current_page": workspace.page, "start": document.start, "pages": pages})
            }
        }
        "get_nodes" => {
            let wanted: Nodes = read_arguments(arguments)?;
            wanted
                .nodes
                .iter()
                .map(|id| {
                    document.get(*id)?;
                    let mut value = describe(document, *id, 64);
                    if let (Value::Object(map), Some(area)) = (&mut value, document.bounds(*id)) {
                        map.insert("on_page".to_owned(), corners(area));
                    }
                    Ok(value)
                })
                .collect::<Result<Vec<_>, Problem>>()?
                .into()
        }
        "get_selection" => workspace
            .selection
            .iter()
            .map(|id| describe(document, *id, 2))
            .collect(),
        "list_components" => document
            .components()
            .iter()
            .filter_map(|id| document.node(*id))
            .map(|node| {
                let layers: Vec<&str> = document
                    .subtree(node.id)
                    .iter()
                    .skip(1)
                    .filter_map(|id| document.node(*id))
                    .map(|n| n.name.as_str())
                    .collect();
                json!({
                    "id": node.id,
                    "name": document.display_name(node.id),
                    "variant": node.variant,
                    "size": [node.width, node.height],
                    "layers": layers,
                })
            })
            .collect(),
        "list_styles" => json!({
            "colors": document.colors,
            "text_styles": document.text_styles,
        }),
        _ => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                search: Option<String>,
            }
            let wanted: Arguments = read_arguments(arguments)?;
            let search = wanted.search.unwrap_or_default().to_lowercase();
            workspace
                .session
                .text
                .families()
                .iter()
                .filter(|family| family.to_lowercase().contains(&search))
                .map(|family| json!(family))
                .collect()
        }
    })
}

fn corners(area: Rect) -> Value {
    json!({"x": area.x0, "y": area.y0, "width": area.width(), "height": area.height()})
}

/// Whether a tool only draws, which can take a while and doesn't need to hold up the app.
pub fn draws(tool: &str) -> bool {
    matches!(tool, "screenshot" | "export")
}

pub fn picture(
    document: &Document,
    page: NodeId,
    studio: &mut Studio,
    name: &str,
    arguments: Value,
) -> Result<Reply, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        nodes: Option<Vec<NodeId>>,
        scale: Option<f64>,
        path: Option<PathBuf>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let nodes = wanted
        .nodes
        .filter(|nodes| !nodes.is_empty())
        .unwrap_or_else(|| vec![page]);
    for id in &nodes {
        document.get(*id)?;
    }
    let scale = wanted
        .scale
        .unwrap_or(if name == "export" { 2.0 } else { 1.0 });
    if !(0.01..=16.0).contains(&scale) {
        return problem("\"scale\" should be from 0.01 to 16");
    }
    if name == "export" {
        let path = wanted
            .path
            .ok_or_else(|| Problem("\"path\" is missing".to_owned()))?;
        let kind = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let bytes = match kind.as_str() {
            "png" => studio.png(document, &nodes, scale)?,
            "svg" => {
                let text = studio.text.get_or_insert_default();
                crate::render::svg::export(document, text, &nodes)?.into_bytes()
            }
            _ => return problem("\"path\" should end in .png or .svg"),
        };
        file::write_safely(&path, &bytes)?;
        return Ok(json!({"saved": path, "bytes": bytes.len()}).into());
    }
    // Shots go into an agent's context, so they stay a sensible size.
    let roots = document
        .node(nodes[0])
        .filter(|n| n.kind == Kind::Page)
        .map_or_else(|| nodes.clone(), |page| page.children.clone());
    let area = document
        .bounds_of(&roots)
        .ok_or_else(|| Problem("the page is empty, so there is nothing to draw".to_owned()))?;
    let longest = area.width().max(area.height()).max(1.0) + 80.0;
    let scale = scale.min(LARGEST_SHOT / longest);
    let png = studio.png(document, &nodes, scale)?;
    Ok(Reply {
        value: json!({"area": corners(area), "scale": scale}),
        png: Some(png),
    })
}

fn names(document: &Document, roots: &[NodeId]) -> Value {
    roots
        .iter()
        .map(|root| {
            let mut value = json!({"id": root, "name": document.node(*root).map(|n| &n.name)});
            let inside: Map<String, Value> = document
                .subtree(*root)
                .iter()
                .skip(1)
                .filter_map(|id| document.node(*id))
                // An instance's insides are changed by name, so their ids are noise.
                .filter(|node| node.source.is_none())
                .map(|node| (node.id.to_string(), json!(node.name)))
                .collect();
            if !inside.is_empty() {
                value["inside"] = Value::Object(inside);
            }
            value
        })
        .collect()
}

fn create(workspace: &mut Workspace, name: &str, arguments: Value) -> Result<Value, Problem> {
    match name {
        "create_nodes" => create_nodes(workspace, arguments),
        "create_instance" => create_instance(workspace, arguments),
        "import_svg" => import_svg(workspace, arguments),
        "import_image" => import_image(workspace, arguments),
        _ => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                name: String,
            }
            let wanted: Arguments = read_arguments(arguments)?;
            workspace.page = workspace
                .session
                .edit(|document| Ok(document.add_page(&wanted.name)))?;
            Ok(json!({"page": workspace.page}))
        }
    }
}

fn create_nodes(workspace: &mut Workspace, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        parent: Option<NodeId>,
        index: Option<usize>,
        nodes: Vec<Value>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let parent = wanted.parent.unwrap_or(workspace.page);
    let roots = workspace.session.edit(|document| {
        let mut index = wanted.index;
        let mut made = Vec::new();
        for tree in wanted.nodes {
            made.push(insert_tree(document, parent, index, tree)?);
            index = index.map(|i| i + 1);
        }
        Ok(made)
    })?;
    Ok(names(workspace.session.document(), &roots))
}

fn create_instance(workspace: &mut Workspace, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        component: NodeId,
        parent: Option<NodeId>,
        #[serde(default)]
        x: f64,
        #[serde(default)]
        y: f64,
        contents: Option<Value>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let parent = wanted.parent.unwrap_or(workspace.page);
    let id = workspace.session.edit(|document| {
        let id = document.add_instance(wanted.component, parent, None, (wanted.x, wanted.y))?;
        if let Some(contents) = wanted.contents {
            patch_contents(document, id, contents)?;
        }
        Ok(id)
    })?;
    Ok(names(workspace.session.document(), &[id]))
}

fn import_svg(workspace: &mut Workspace, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        svg: String,
        name: Option<String>,
        parent: Option<NodeId>,
        #[serde(default)]
        x: f64,
        #[serde(default)]
        y: f64,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let source = if wanted.svg.contains('<') {
        wanted.svg
    } else {
        std::fs::read_to_string(&wanted.svg)
            .map_err(|e| Problem(format!("can't read {}: {e}", wanted.svg)))?
    };
    let name = wanted.name.unwrap_or_else(|| "Icon".to_owned());
    let parent = wanted.parent.unwrap_or(workspace.page);
    let id = workspace.session.edit(|document| {
        let id = import::svg::import(document, parent, None, &source, &name)?;
        document.update(id, |node| (node.x, node.y) = (wanted.x, wanted.y))?;
        Ok(id)
    })?;
    Ok(names(workspace.session.document(), &[id]))
}

fn import_image(workspace: &mut Workspace, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        path: Option<PathBuf>,
        base64: Option<String>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let bytes = match (wanted.path, wanted.base64) {
        (Some(path), None) => std::fs::read(&path)
            .map_err(|e| Problem(format!("can't read {}: {e}", path.display())))?,
        (None, Some(data)) => STANDARD
            .decode(data.trim())
            .map_err(|e| Problem(format!("\"base64\" is not valid: {e}")))?,
        _ => return problem("give either \"path\" or \"base64\""),
    };
    let asset = workspace
        .session
        .edit(|document| document.add_asset(bytes))?;
    let source = &workspace.session.document().assets[&asset];
    Ok(json!({"asset": asset, "width": source.width, "height": source.height}))
}

fn change(workspace: &mut Workspace, name: &str, arguments: Value) -> Result<Value, Problem> {
    let session = &mut workspace.session;
    match name {
        "update_nodes" => update_nodes(session, arguments),
        "delete_nodes" => {
            let wanted: Nodes = read_arguments(arguments)?;
            session.edit(|document| {
                for id in &wanted.nodes {
                    document.get(*id)?;
                }
                for id in document.outermost(&wanted.nodes) {
                    // Deleting the last child of a group already removed the group.
                    if document.node(id).is_some() {
                        document.remove(id)?;
                    }
                }
                Ok(())
            })?;
            Ok(json!({"deleted": wanted.nodes.len()}))
        }
        "move_nodes" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                nodes: Vec<NodeId>,
                parent: NodeId,
                index: Option<usize>,
            }
            let wanted: Arguments = read_arguments(arguments)?;
            session.edit(|d| d.reparent(&wanted.nodes, wanted.parent, wanted.index))?;
            Ok(json!({"moved": wanted.nodes.len()}))
        }
        "group_nodes" | "create_component" => {
            let wanted: Nodes = read_arguments(arguments)?;
            let id = session.edit(|document| {
                let id = if name == "group_nodes" {
                    document.wrap(&wanted.nodes, Node::new(Kind::Group))?
                } else {
                    document.make_component(&wanted.nodes)?
                };
                if let Some(name) = wanted.name {
                    document.update(id, |node| node.name = name)?;
                }
                Ok(id)
            })?;
            Ok(json!({"id": id}))
        }
        "ungroup_nodes" => {
            let wanted: Nodes = read_arguments(arguments)?;
            let freed = session.edit(|document| {
                let mut freed = Vec::new();
                for id in &wanted.nodes {
                    freed.extend(document.unwrap(*id)?);
                }
                Ok(freed)
            })?;
            Ok(json!({"nodes": freed}))
        }
        "create_variant_set" => create_variant_set(session, arguments),
        "scale_nodes" => scale_nodes(session, arguments),
        "text_on_path" => text_on_path(session, arguments),
        "boolean_operation" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                nodes: Vec<NodeId>,
                operation: BooleanOperation,
            }
            let wanted: Arguments = read_arguments(arguments)?;
            let id = session.edit(|d| d.combine(&wanted.nodes, wanted.operation))?;
            Ok(json!({"id": id}))
        }
        "set_styles" => set_styles(session, arguments),
        "set_interactions" => set_interactions(session, arguments),
        _ => problem(format!("there is no tool called \"{name}\"")),
    }
}

fn update_nodes(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Change {
        node: NodeId,
        set: Option<Value>,
        contents: Option<Value>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        changes: Vec<Change>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let count = wanted.changes.len();
    session.edit(|document| {
        for change in wanted.changes {
            if let Some(set) = change.set {
                patch(document, change.node, set)?;
            }
            if let Some(contents) = change.contents {
                patch_contents(document, change.node, contents)?;
            }
        }
        Ok(())
    })?;
    Ok(json!({"updated": count}))
}

fn scale_nodes(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        nodes: Vec<NodeId>,
        by: f64,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    session.edit(|document| {
        for id in &wanted.nodes {
            document.get(*id)?;
        }
        let area = document.bounds_of(&wanted.nodes).unwrap_or_default();
        document.scale(&wanted.nodes, wanted.by, area.origin(), area.origin())
    })?;
    Ok(json!({"scaled": wanted.nodes.len()}))
}

fn text_on_path(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        node: NodeId,
        text: String,
        #[serde(default)]
        start: f64,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let document = session.document().clone();
    let shape = silhouette(&document, wanted.node, &mut session.text);
    let id = session.edit(|document| {
        document.text_on_path(wanted.node, shape.path, &wanted.text, wanted.start)
    })?;
    Ok(json!({"id": id}))
}

fn create_variant_set(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        components: Vec<NodeId>,
        property: Option<String>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    let property = wanted.property.as_deref().unwrap_or("State");
    let id = session.edit(|d| d.make_variant_set(&wanted.components, property))?;
    let document = session.document();
    let variants: Value = wanted
        .components
        .iter()
        .filter_map(|id| document.node(*id))
        .map(|node| json!({"id": node.id, "variant": node.variant}))
        .collect();
    Ok(json!({"id": id, "variants": variants}))
}

fn set_styles(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        #[serde(default)]
        colors: BTreeMap<String, Option<Color>>,
        #[serde(default)]
        text_styles: BTreeMap<String, Option<TextStyle>>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    session.edit(|document| {
        for (name, color) in wanted.colors {
            if let Some(color) = color {
                document.colors.insert(name, color);
            } else {
                document.remove_color(&name)?;
            }
        }
        for (name, style) in wanted.text_styles {
            if let Some(style) = style {
                document.text_styles.insert(name, style);
            } else {
                document.remove_text_style(&name)?;
            }
        }
        Ok(())
    })?;
    Ok(json!({"done": true}))
}

fn set_interactions(session: &mut Session, arguments: Value) -> Result<Value, Problem> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        node: NodeId,
        interactions: Option<Vec<Interaction>>,
        start: Option<bool>,
    }
    let wanted: Arguments = read_arguments(arguments)?;
    session.edit(|document| {
        document.get(wanted.node)?;
        if let Some(interactions) = wanted.interactions {
            patch(document, wanted.node, json!({"interactions": interactions}))?;
        }
        match wanted.start {
            Some(true) => document.start = Some(wanted.node),
            Some(false) if document.start == Some(wanted.node) => document.start = None,
            _ => {}
        }
        Ok(())
    })?;
    Ok(json!({"done": true}))
}
