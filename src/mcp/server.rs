//! `newton mcp`: the server agents start. It finds the open app, or edits files directly.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool as Listing,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};

use super::live;
use super::tools::{self, Reply, Studio, TOOLS};
use super::workspace::Workspace;
use crate::document::file::{self, EXTENSION};
use crate::document::{Document, Problem, fingerprint, problem};

/// A document edited without the app. Kept between calls so undo works, and reread whenever the
/// file changed underneath.
struct Kept {
    workspace: Workspace,
    contents: String,
}

#[derive(Default)]
struct Desk {
    studio: Studio,
    kept: HashMap<PathBuf, Kept>,
}

#[derive(Clone, Default)]
struct Server {
    desk: Arc<Mutex<Desk>>,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("newton", env!("CARGO_PKG_VERSION")))
            .with_instructions(include_str!("guide.md"))
    }

    fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        let tools = TOOLS.iter().map(listing).collect();
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let desk = Arc::clone(&self.desk);
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let outcome = tokio::task::spawn_blocking(move || {
            let mut desk = desk.lock().unwrap_or_else(PoisonError::into_inner);
            desk.call(&request.name, arguments)
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(match outcome {
            Ok(reply) => {
                let mut content = vec![ContentBlock::text(reply.value.to_string())];
                if let Some(png) = reply.png {
                    content.push(ContentBlock::image(STANDARD.encode(png), "image/png"));
                }
                CallToolResult::success(content)
            }
            Err(problem) => CallToolResult::error(vec![ContentBlock::text(problem.0)]),
        }
        .into())
    }
}

fn listing(tool: &tools::Tool) -> Listing {
    let mut properties = (tool.properties)();
    let picks_file = !matches!(tool.name, "create_document" | "list_documents");
    if picks_file && let Value::Object(map) = &mut properties {
        map.insert(
            "file".to_owned(),
            json!({
                "type": "string",
                "description": "Path of a .newton file. Leave out to use the document open in the app"
            }),
        );
    }
    let schema = json!({
        "type": "object",
        "properties": properties,
        "required": tool.required,
        "additionalProperties": false,
    });
    let schema = match schema {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    Listing::new(Cow::Borrowed(tool.name), Cow::Borrowed(tool.about), schema).with_annotations(
        ToolAnnotations::new()
            .read_only(!tool.writes)
            .destructive(tool.destroys)
            .open_world(false),
    )
}

impl Desk {
    fn call(&mut self, tool: &str, mut arguments: Value) -> Result<Reply, Problem> {
        if !TOOLS.iter().any(|known| known.name == tool) {
            return problem(format!("there is no tool called \"{tool}\""));
        }
        let file = match arguments.as_object_mut().and_then(|map| map.remove("file")) {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) => Some(absolute(&path)?),
            Some(_) => return problem("\"file\" should be a path"),
        };
        if tool == "create_document" {
            let path = file.ok_or_else(|| Problem("\"file\" is missing".to_owned()))?;
            return create(&path);
        }
        let opened = live::opened();
        if tool == "list_documents" {
            let list: Vec<_> = opened.into_iter().map(|(_, opened)| opened).collect();
            return Ok(json!({"open_in_app": list}).into());
        }
        let Some(path) = file else {
            return match opened.as_slice() {
                [(socket, _)] => live::call(socket, tool, &arguments),
                [] => problem(
                    "Newton has no document open. Open one in the app, or pass \"file\" with the path of a .newton file",
                ),
                several => problem(format!(
                    "several documents are open, so pass \"file\" to pick one: {}",
                    several
                        .iter()
                        .map(|(_, o)| o.file.as_ref().map_or_else(
                            || format!("{} (not saved yet)", o.name),
                            |file| file.display().to_string()
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            };
        };
        let mut opened = opened;
        // The app may be opening or closing the file this very moment, so look a few times.
        for _ in 0..20 {
            let live = opened
                .iter()
                .find(|(_, o)| o.file.as_deref().is_some_and(|f| same_file(f, &path)));
            if let Some((socket, _)) = live {
                return live::call(socket, tool, &arguments);
            }
            match file::Lock::take(&path)? {
                Some(_lock) => return self.headless(&path, tool, arguments),
                None => std::thread::sleep(Duration::from_millis(100)),
            }
            opened = live::opened();
        }
        problem(format!("{} is in use by another program", path.display()))
    }

    fn headless(&mut self, path: &Path, tool: &str, arguments: Value) -> Result<Reply, Problem> {
        let bytes = std::fs::read(path)
            .map_err(|e| Problem(format!("can't open {}: {e}", path.display())))?;
        let contents = fingerprint(&bytes);
        let mut kept = match self.kept.remove(path) {
            Some(kept) if kept.contents == contents => kept,
            _ => {
                let document = file::from_bytes(&bytes)
                    .map_err(|e| Problem(format!("can't open {}: {e}", path.display())))?;
                let mut workspace = Workspace::new(document);
                workspace.path = Some(path.to_owned());
                Kept {
                    workspace,
                    contents,
                }
            }
        };
        let result = tools::call(&mut kept.workspace, &mut self.studio, tool, arguments);
        if !kept.workspace.is_saved() {
            // An unsaved copy is dropped here, so the next call sees what is really on disk.
            kept.workspace.save()?;
            let written = std::fs::read(path)
                .map_err(|e| Problem(format!("can't read {} back: {e}", path.display())))?;
            kept.contents = fingerprint(&written);
        }
        self.kept.insert(path.to_owned(), kept);
        result
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    real(a) == real(b)
}

fn absolute(path: &str) -> Result<PathBuf, Problem> {
    let path = PathBuf::from(path);
    let expanded = path
        .strip_prefix("~")
        .ok()
        .and_then(|rest| Some(PathBuf::from(std::env::var_os("HOME")?).join(rest)))
        .unwrap_or(path);
    std::path::absolute(&expanded)
        .map_err(|e| Problem(format!("can't use {}: {e}", expanded.display())))
}

fn create(path: &Path) -> Result<Reply, Problem> {
    if path.extension().is_none_or(|e| e != EXTENSION) {
        return problem("\"file\" should end in .newton");
    }
    let bytes = file::to_bytes(&Document::default())?;
    // Refuses to replace anything, even a file that appears between checking and writing.
    let made = std::fs::File::create_new(path).and_then(|mut f| {
        use std::io::Write;
        f.write_all(&bytes)
    });
    made.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Problem(format!("{} already exists", path.display()))
        } else {
            Problem(format!("can't create {}: {e}", path.display()))
        }
    })?;
    Ok(json!({"file": path}).into())
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let transport = rmcp::transport::stdio();
            Server::default().serve(transport).await?.waiting().await?;
            Ok(())
        })
}
