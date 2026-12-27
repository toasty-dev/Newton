//! Where designs live, the recent list and its previews.

use std::path::{Path, PathBuf};

use crate::document::file::{EXTENSION, write_safely};
use crate::document::{Problem, fingerprint};

const REMEMBERED: usize = 24;

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(std::env::temp_dir)
}

/// `NEWTON_HOME` moves both folders, which keeps trial runs away from real designs.
fn moved(folder: &str) -> Option<PathBuf> {
    std::env::var_os("NEWTON_HOME").map(|base| PathBuf::from(base).join(folder))
}

pub fn designs_folder() -> PathBuf {
    moved("designs").unwrap_or_else(|| home().join("Documents").join("Newton"))
}

fn data_folder() -> PathBuf {
    let (variable, usual, name) = if cfg!(windows) {
        ("LOCALAPPDATA", "AppData/Local", "Newton")
    } else if cfg!(target_os = "macos") {
        ("XDG_DATA_HOME", "Library/Application Support", "Newton")
    } else {
        ("XDG_DATA_HOME", ".local/share", "newton")
    };
    moved("data").unwrap_or_else(|| {
        std::env::var_os(variable)
            .map_or_else(|| home().join(usual), PathBuf::from)
            .join(name)
    })
}

/// Figma downloads, so importing again within a day doesn't use up another request.
pub fn figma_folder() -> PathBuf {
    data_folder().join("figma")
}

/// A file name nothing uses yet, for a design that was never saved.
pub fn free_path(name: &str) -> Result<PathBuf, Problem> {
    let folder = designs_folder();
    std::fs::create_dir_all(&folder)
        .map_err(|e| Problem(format!("can't create {}: {e}", folder.display())))?;
    let name: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(60)
        .collect();
    let name = name.trim_matches([' ', '.']);
    let name = if name.is_empty() { "Untitled" } else { name };
    let file = |name: &str| folder.join(format!("{name}.{EXTENSION}"));
    let mut path = file(name);
    let mut count = 2;
    while path.exists() {
        path = file(&format!("{name} {count}"));
        count += 1;
    }
    Ok(path)
}

pub fn recent() -> Vec<PathBuf> {
    let list = std::fs::read(data_folder().join("recent.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<PathBuf>>(&bytes).ok())
        .unwrap_or_default();
    list.into_iter().filter(|path| path.is_file()).collect()
}

fn store(list: &[PathBuf]) -> Result<(), Problem> {
    let folder = data_folder();
    std::fs::create_dir_all(&folder)
        .map_err(|e| Problem(format!("can't create {}: {e}", folder.display())))?;
    let bytes = serde_json::to_vec_pretty(list).map_err(|e| Problem(e.to_string()))?;
    write_safely(&folder.join("recent.json"), &bytes)
}

/// One spelling per file. Windows' own version adds a prefix that other programs refuse.
fn settled(path: &Path) -> PathBuf {
    let settled = if cfg!(windows) {
        std::path::absolute(path)
    } else {
        path.canonicalize()
    };
    settled.unwrap_or_else(|_| path.to_owned())
}

pub fn remember(path: &Path) -> Result<(), Problem> {
    let path = settled(path);
    let mut list = recent();
    list.retain(|known| *known != path);
    list.insert(0, path);
    list.truncate(REMEMBERED);
    store(&list)
}

/// Takes a design off the recent list. The file itself stays.
pub fn forget(path: &Path) -> Result<(), Problem> {
    let mut list = recent();
    list.retain(|known| known != path);
    store(&list)
}

pub fn preview_path(path: &Path) -> PathBuf {
    let path = settled(path);
    let name = fingerprint(path.as_os_str().as_encoded_bytes());
    data_folder().join("previews").join(format!("{name}.png"))
}

pub fn store_preview(path: &Path, picture: &image::RgbaImage) -> Result<(), Problem> {
    let target = preview_path(path);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| Problem(format!("can't create {}: {e}", folder.display())))?;
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| Problem(format!("can't store a preview: {e}")))?;
    write_safely(&target, bytes.get_ref())
}
