//! Reaching a document that is open in the app, over a socket only this user can use.

use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use super::tools::{self, Reply, Studio};
use super::workspace::Workspace;
use crate::document::file::runtime_folder;
use crate::document::{Problem, problem};

/// Room for embedded images, while a runaway client still can't use up the memory.
const LARGEST_MESSAGE: u64 = 128 * 1024 * 1024;

/// Keeps two designs in one process from sharing a socket, or closing one would wake the other.
static OPENED: AtomicU32 = AtomicU32::new(0);

/// How long a silent client may keep the others waiting.
const STALLED: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize)]
struct Request {
    tool: String,
    arguments: Value,
}

#[derive(Serialize, Deserialize)]
struct Response {
    value: Option<Value>,
    png: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Opened {
    pub name: String,
    pub file: Option<PathBuf>,
}

/// Stops listening and removes its socket when dropped.
#[derive(Debug)]
pub struct Door {
    path: PathBuf,
    closed: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // The listener only looks up when someone knocks.
        let knocked = UnixStream::connect(&self.path).is_ok();
        let _ = std::fs::remove_file(&self.path);
        // A thread still holding the GPU while the process exits crashes NVIDIA's driver.
        if let Some(listener) = self.listener.take().filter(|_| knocked) {
            let _ = listener.join();
        }
    }
}

/// Answers agents on a background thread, so it works even while the window is hidden.
pub fn listen(
    workspace: &Arc<Mutex<Workspace>>,
    changed: impl Fn() + Send + 'static,
) -> Result<Door, Problem> {
    let path = runtime_folder()?.join(format!(
        "app-{}-{}.sock",
        std::process::id(),
        OPENED.fetch_add(1, Ordering::Relaxed)
    ));
    let failed = |e: std::io::Error| Problem(format!("agents can't connect: {e}"));
    // A crashed app with the same process id may have left one behind.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&path, private).map_err(failed)?;
    }
    let closed = Arc::new(AtomicBool::new(false));
    let shut = Arc::clone(&closed);
    // Holding the workspace itself here would keep a closed design's file locked.
    let workspace = Arc::downgrade(workspace);
    let listener = std::thread::spawn(move || {
        // Never the window's device: wgpu stops the app if one thread draws while the other
        // resizes the window.
        let mut studio = Studio::default();
        for stream in listener.incoming().flatten() {
            let open = workspace.upgrade();
            let Some(workspace) = open.filter(|_| !shut.load(Ordering::Acquire)) else {
                break;
            };
            let _ = stream.set_read_timeout(Some(STALLED));
            let _ = stream.set_write_timeout(Some(STALLED));
            let answered = catch_unwind(AssertUnwindSafe(|| {
                answer(&stream, &workspace, &mut studio, &changed);
            }));
            if answered.is_err() {
                studio = Studio::default();
            }
        }
    });
    Ok(Door {
        path,
        closed,
        listener: Some(listener),
    })
}

fn answer(
    stream: &UnixStream,
    workspace: &Mutex<Workspace>,
    studio: &mut Studio,
    changed: &dyn Fn(),
) {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(LARGEST_MESSAGE));
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return;
    }
    let result = serde_json::from_str::<Request>(&line)
        .map_err(|e| Problem(format!("bad request: {e}")))
        .and_then(|request| {
            let mut workspace = workspace.lock().unwrap_or_else(PoisonError::into_inner);
            if request.tool == "list_documents" {
                let opened = Opened {
                    name: workspace.name(),
                    file: workspace.path.clone(),
                };
                return serde_json::to_value(opened)
                    .map(Reply::from)
                    .map_err(|e| Problem(e.to_string()));
            }
            if tools::draws(&request.tool) {
                let document = Arc::clone(workspace.session.document());
                let page = workspace.page;
                // The window can't draw a frame while this is locked.
                drop(workspace);
                return tools::picture(&document, page, studio, &request.tool, request.arguments);
            }
            let reply = tools::call(&mut workspace, studio, &request.tool, request.arguments);
            drop(workspace);
            reply
        });
    changed();
    let response = match result {
        Ok(reply) => Response {
            value: Some(reply.value),
            png: reply.png.map(|png| STANDARD.encode(png)),
            error: None,
        },
        Err(problem) => Response {
            value: None,
            png: None,
            error: Some(problem.0),
        },
    };
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let mut stream = stream;
        let _ = stream.write_all(&bytes);
    }
}

/// Sends one call to a running app. `None` means nothing is listening there any more.
fn send(socket: &Path, tool: &str, arguments: &Value) -> Option<Result<Reply, Problem>> {
    let mut stream = UnixStream::connect(socket).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let request = Request {
        tool: tool.to_owned(),
        arguments: arguments.clone(),
    };
    let mut bytes = serde_json::to_vec(&request).ok()?;
    bytes.push(b'\n');
    let broken = |e: &dyn std::fmt::Display| problem(format!("Newton stopped answering: {e}"));
    if let Err(e) = stream.write_all(&bytes) {
        return Some(broken(&e));
    }
    let mut line = String::new();
    if let Err(e) = BufReader::new(stream).read_line(&mut line) {
        return Some(broken(&e));
    }
    let response: Response = match serde_json::from_str(&line) {
        Ok(response) => response,
        Err(e) => return Some(broken(&e)),
    };
    Some(match response.error {
        Some(error) => Err(Problem(error)),
        None => Ok(Reply {
            value: response.value.unwrap_or_default(),
            png: response.png.and_then(|png| STANDARD.decode(png).ok()),
        }),
    })
}

/// Every document open in a running app, with the socket that reaches it.
pub fn opened() -> Vec<(PathBuf, Opened)> {
    let Ok(entries) = runtime_folder().and_then(|folder| {
        std::fs::read_dir(folder).map_err(|e| Problem(format!("can't look for Newton: {e}")))
    }) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "sock"))
        .filter_map(|path| {
            let Some(reply) = send(&path, "list_documents", &Value::Null) else {
                // The app is gone without cleaning up.
                let _ = std::fs::remove_file(&path);
                return None;
            };
            let opened = serde_json::from_value(reply.ok()?.value).ok()?;
            Some((path, opened))
        })
        .collect()
}

pub fn call(socket: &Path, tool: &str, arguments: &Value) -> Result<Reply, Problem> {
    send(socket, tool, arguments)
        .unwrap_or_else(|| problem("Newton was closed before it could answer"))
}
