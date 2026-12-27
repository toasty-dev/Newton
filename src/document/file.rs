use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::patch::compact;
use super::{Color, Document, Kind, Node, NodeId, Problem, TextStyle, fingerprint, problem};

pub const EXTENSION: &str = "newton";
const VERSION: u32 = 1;
const CONTENT: &str = "document.json";
/// Far above any real design, low enough to refuse a file built to exhaust memory.
const LARGEST_ENTRY: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Content {
    version: u32,
    key: u64,
    next_id: u32,
    pages: Vec<NodeId>,
    #[serde(default)]
    start: Option<NodeId>,
    #[serde(default)]
    colors: BTreeMap<String, Color>,
    #[serde(default)]
    text_styles: BTreeMap<String, TextStyle>,
    nodes: Vec<Value>,
}

pub fn to_bytes(document: &Document) -> Result<Vec<u8>, Problem> {
    let mut ids: Vec<NodeId> = document.ids().collect();
    ids.sort_unstable();
    let content = Content {
        version: VERSION,
        key: document.key,
        next_id: document.next_id,
        pages: document.pages.clone(),
        start: document.start,
        colors: document.colors.clone(),
        text_styles: document.text_styles.clone(),
        nodes: ids
            .iter()
            .filter_map(|id| document.node(*id))
            .map(compact)
            .collect(),
    };
    let failed = |e: &dyn std::fmt::Display| Problem(format!("can't write the document: {e}"));
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let packed = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    archive
        .start_file(CONTENT, packed)
        .map_err(|e| failed(&e))?;
    serde_json::to_writer(&mut archive, &content).map_err(|e| failed(&e))?;
    // Images are compressed already.
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (hash, asset) in &document.assets {
        archive
            .start_file(format!("assets/{hash}"), stored)
            .map_err(|e| failed(&e))?;
        archive.write_all(&asset.bytes).map_err(|e| failed(&e))?;
    }
    Ok(archive.finish().map_err(|e| failed(&e))?.into_inner())
}

pub fn from_bytes(bytes: &[u8]) -> Result<Document, Problem> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|_| Problem("not a Newton file".to_owned()))?;
    let content: Content = serde_json::from_slice(&entry(&mut archive, CONTENT)?)
        .map_err(|e| Problem(format!("the file is damaged: {e}")))?;
    if content.version > VERSION {
        return problem("this file was made with a newer version of Newton");
    }
    let mut document = Document {
        key: content.key,
        pages: content.pages,
        next_id: content.next_id,
        start: content.start,
        colors: content.colors,
        text_styles: content.text_styles,
        ..Document::blank()
    };
    for value in content.nodes {
        let node: Node = serde_json::from_value(value)
            .map_err(|e| Problem(format!("the file is damaged: {e}")))?;
        document.put(node);
    }
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| Some(name.ok()?.into_owned()))
        .collect();
    for name in names {
        if let Some(hash) = name.strip_prefix("assets/") {
            let bytes = entry(&mut archive, &name)?;
            if document.add_asset(bytes)? != hash {
                return problem("the file is damaged: an image doesn't match its name");
            }
        }
    }
    check(&document)?;
    Ok(document)
}

fn entry<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Result<Vec<u8>, Problem> {
    let damaged = |e: &dyn std::fmt::Display| Problem(format!("the file is damaged: {e}"));
    let file = archive.by_name(name).map_err(|e| damaged(&e))?;
    let mut bytes = Vec::new();
    file.take(LARGEST_ENTRY + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| damaged(&e))?;
    if bytes.len() as u64 > LARGEST_ENTRY {
        return problem("the file is too large to open");
    }
    Ok(bytes)
}

/// Everything else trusts the tree to be sound, so a loaded one is checked once here.
fn check(document: &Document) -> Result<(), Problem> {
    let damaged = |what: &str| problem(format!("the file is damaged: {what}"));
    if document.pages.is_empty() {
        return damaged("it has no pages");
    }
    let mut seen = HashSet::new();
    let mut waiting: Vec<(NodeId, Option<NodeId>)> =
        document.pages.iter().map(|page| (*page, None)).collect();
    while let Some((id, parent)) = waiting.pop() {
        let Some(node) = document.node(id) else {
            return damaged("a node is missing");
        };
        if !seen.insert(id) {
            return damaged("a node appears twice");
        }
        if node.parent != parent || (node.kind == Kind::Page) != parent.is_none() {
            return damaged("a node is in the wrong place");
        }
        if !node.children.is_empty() && !node.kind.holds_children() {
            return damaged("a shape has contents");
        }
        let numbers = [node.x, node.y, node.width, node.height, node.rotation];
        if numbers.iter().any(|n| !n.is_finite()) || id.0 >= document.next_id {
            return damaged("a node has impossible values");
        }
        waiting.extend(node.children.iter().map(|child| (*child, Some(id))));
    }
    if seen.len() != document.len() {
        return damaged("a node isn't on any page");
    }
    for component in document.components() {
        let parent = document.get(component)?.parent.unwrap_or_default();
        document.check_no_cycle(component, component)?;
        document.check_no_cycle(component, parent)?;
    }
    Ok(())
}

pub fn load(path: &Path) -> Result<Document, Problem> {
    let bytes =
        fs::read(path).map_err(|e| Problem(format!("can't open {}: {e}", path.display())))?;
    from_bytes(&bytes).map_err(|e| Problem(format!("can't open {}: {e}", path.display())))
}

/// Replaces the file in one step, so an interrupted save leaves the old one intact.
pub fn save(document: &Document, path: &Path) -> Result<(), Problem> {
    write_safely(path, &to_bytes(document)?)
}

pub fn write_safely(path: &Path, bytes: &[u8]) -> Result<(), Problem> {
    let failed = |e: std::io::Error| Problem(format!("can't save {}: {e}", path.display()));
    // Follow links, so saving doesn't replace the link itself.
    let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let mut name = real.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = real.with_file_name(name);
    let written = File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            if let Ok(old) = fs::metadata(&real) {
                file.set_permissions(old.permissions())?;
            }
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, &real));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written.map_err(failed)
}

/// Agent programs often start servers without the variable, so the standard place is the fallback.
#[cfg(not(any(windows, target_os = "macos")))]
fn runtime_base() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let user = fs::metadata("/proc/self").ok()?.uid();
            Some(PathBuf::from(format!("/run/user/{user}")))
        })
}

/// macOS gives every user a private temporary folder.
#[cfg(target_os = "macos")]
fn runtime_base() -> Option<PathBuf> {
    Some(std::env::temp_dir())
}

#[cfg(windows)]
fn runtime_base() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(unix)]
fn make_private(folder: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
        }
        other => other,
    }
}

/// Everything in a Windows user's local data is already closed to other users.
#[cfg(windows)]
fn make_private(folder: &Path) -> std::io::Result<()> {
    fs::create_dir_all(folder)
}

/// A folder for sockets and locks that only this user can use.
pub fn runtime_folder() -> Result<PathBuf, Problem> {
    let base = runtime_base()
        .ok_or_else(|| Problem("there is no private folder for running programs".to_owned()))?;
    let folder = base.join(if cfg!(windows) {
        "Newton/run"
    } else {
        "newton"
    });
    make_private(&folder).map_err(|e| Problem(format!("can't use {}: {e}", folder.display())))?;
    Ok(folder)
}

/// Held while a document is open, so the app and a headless agent never write it at once.
#[derive(Debug)]
pub struct Lock(#[expect(dead_code, reason = "held for its lock")] File);

impl Lock {
    /// Returns `None` when someone else has the document open.
    pub fn take(path: &Path) -> Result<Option<Self>, Problem> {
        let real = path
            .canonicalize()
            .or_else(|_| std::path::absolute(path))
            .map_err(|e| Problem(format!("can't use {}: {e}", path.display())))?;
        let name = fingerprint(real.as_os_str().as_encoded_bytes());
        let file = runtime_folder()?.join(format!("{name}.lock"));
        let opened = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&file)
            .map_err(|e| Problem(format!("can't lock {}: {e}", path.display())))?;
        match opened.try_lock() {
            Ok(()) => Ok(Some(Self(opened))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => problem(format!("can't lock {}: {e}", path.display())),
        }
    }
}

impl Document {
    /// Drops images nothing refers to any more.
    pub fn forget_unused_assets(&mut self) {
        let used: HashSet<&String> = self
            .nodes
            .values()
            .flat_map(|n| n.fills.iter().chain(n.stroke.as_ref().map(|s| &s.paint)))
            .filter_map(|paint| match paint {
                super::Paint::Image { asset, .. } => Some(asset),
                _ => None,
            })
            .collect();
        let kept: BTreeMap<_, _> = self
            .assets
            .iter()
            .filter(|(hash, _)| used.contains(hash))
            .map(|(hash, asset)| (hash.clone(), Arc::clone(asset)))
            .collect();
        self.assets = kept;
    }
}
