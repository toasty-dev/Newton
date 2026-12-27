//! Figma import over the REST API. Free seats get very few file requests, so nothing is retried
//! and every answer is kept on disk as soon as it arrives.

mod convert;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

pub use convert::convert;

use crate::document::{Document, Problem, file::write_safely, problem};

const API: &str = "https://api.figma.com/v1/files";
const LARGEST_RESPONSE: u64 = 512 << 20;
const LARGEST_IMAGE: u64 = 50 << 20;
const DEEPEST_JSON: usize = 2000;
pub const STACK: usize = 64 << 20;
const FRESH: Duration = Duration::from_hours(24);

#[derive(Debug)]
pub struct Imported {
    pub name: String,
    pub document: Document,
    /// What could not be carried over, in plain sentences.
    pub notes: Vec<String>,
}

/// The key in a Figma file, prototype or branch link, or a key given on its own.
pub fn file_key(link: &str) -> Option<String> {
    let link = link.trim();
    let link = link.split(['?', '#']).next().unwrap_or_default();
    let valid = |key: &&str| {
        (10..=128).contains(&key.len()) && key.chars().all(|c| c.is_ascii_alphanumeric())
    };
    if valid(&link) {
        return Some(link.to_owned());
    }
    let link = link.strip_prefix("https://").unwrap_or(link);
    let link = link.strip_prefix("www.").unwrap_or(link);
    let parts: Vec<&str> = link.strip_prefix("figma.com/")?.split('/').collect();
    if !matches!(parts.first(), Some(&("design" | "file" | "proto"))) {
        return None;
    }
    let at = if parts.get(2) == Some(&"branch") {
        3
    } else {
        1
    };
    parts.get(at).copied().filter(valid).map(str::to_owned)
}

/// Downloads and converts a file. Blocks, so run it on a background thread with room for `STACK`.
pub fn fetch(
    link: &str,
    token: &str,
    cache: &Path,
    progress: &dyn Fn(&str),
) -> Result<Imported, Problem> {
    let Some(key) = file_key(link) else {
        return problem("that doesn't look like a link to a Figma file");
    };
    // Made before asking Figma, so a bad folder doesn't cost a request.
    fs::create_dir_all(cache)
        .map_err(|e| Problem(format!("can't use {}: {e}", cache.display())))?;
    forget_old(cache);
    let file_path = cache.join(format!("{key}.json"));
    let images_path = cache.join(format!("{key}-images.json"));
    let mut notes = Vec::new();
    let kept = fresh(&file_path);
    let downloaded = kept.is_none();
    let file = if let Some(file) = kept {
        notes.push(
            "Used the copy downloaded in the last day, so newer changes in Figma are not included"
                .to_owned(),
        );
        file
    } else {
        progress("Downloading the file from Figma");
        let url = format!("{API}/{key}?geometry=paths");
        let file = ask(&url, token, &file_path, &mut notes)?;
        // Image links kept from an earlier version of the file may lack new images.
        let _ = fs::remove_file(&images_path);
        file
    };
    let mut images = HashMap::new();
    let wanted = image_refs(&file);
    if !wanted.is_empty() {
        let kept = fresh(&images_path).filter(|_| !downloaded);
        let links = kept.map_or_else(
            || {
                progress("Asking Figma for the images");
                ask(
                    &format!("{API}/{key}/images"),
                    token,
                    &images_path,
                    &mut notes,
                )
            },
            Ok,
        );
        match links {
            Ok(links) => images = download(&links, &wanted, progress),
            Err(e) => notes.push(format!("Images were left out: {e}")),
        }
    }
    progress("Converting");
    let mut imported = convert(&file, &images)?;
    notes.append(&mut imported.notes);
    imported.notes = notes;
    Ok(imported)
}

fn fresh(path: &Path) -> Option<Value> {
    let age = fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()?;
    if age >= FRESH {
        return None;
    }
    parse(&fs::read(path).ok()?).ok()
}

fn forget_old(cache: &Path) {
    for entry in fs::read_dir(cache).into_iter().flatten().flatten() {
        let age = entry.metadata().and_then(|about| about.modified());
        let old = age.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= FRESH));
        if old && entry.path().extension().is_some_and(|e| e == "json") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Serde stops at 128 levels, which is only some 60 layers.
fn parse(bytes: &[u8]) -> Result<Value, Problem> {
    let unreadable = || Problem("Figma's answer couldn't be read".to_owned());
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for byte in bytes {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => depth += 1,
            b'}' | b']' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > DEEPEST_JSON {
            return Err(unreadable());
        }
    }
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    reader.disable_recursion_limit();
    Value::deserialize(&mut reader).map_err(|_| unreadable())
}

/// One API request, saved before anything else can go wrong with it.
fn ask(url: &str, token: &str, keep: &Path, notes: &mut Vec<String>) -> Result<Value, Problem> {
    let token = token.trim();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_graphic()) {
        return problem("enter a Figma access token; it has no spaces or line breaks");
    }
    let bytes = get(url, Some(token), LARGEST_RESPONSE, 600)?;
    if write_safely(keep, &bytes).is_err() {
        notes.push(
            "The download couldn't be saved, so importing again will ask Figma again".to_owned(),
        );
    }
    parse(&bytes)
}

/// Errors are fixed sentences, so nothing from the request can leak into them.
fn get(url: &str, token: Option<&str>, limit: u64, seconds: u64) -> Result<Vec<u8>, Problem> {
    let offline = |_| Problem("couldn't reach Figma; check your internet connection".to_owned());
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        // A redirect would carry the token to wherever it points.
        .max_redirects(if token.is_some() { 0 } else { 5 })
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent("Newton")
        .build()
        .into();
    let mut request = agent.get(url);
    if let Some(token) = token {
        request = request.header("X-Figma-Token", token);
    }
    let mut response = request.call().map_err(offline)?;
    let status = response.status().as_u16();
    if status != 200 {
        let wait = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
        return problem(refusal(status, wait));
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| match e {
            ureq::Error::BodyExceedsLimit(_) => Problem("the download is too large".to_owned()),
            other => offline(other),
        })
}

fn refusal(status: u16, wait: Option<u64>) -> String {
    match status {
        403 => "Figma rejected the token, or it lacks access to file_content".to_owned(),
        404 => "Figma can't find the file, or it isn't shared with you".to_owned(),
        429 => {
            let wait = wait.map_or_else(String::new, |s| {
                format!("; try again in {} minutes", s.div_ceil(60))
            });
            format!("Figma's monthly or per-minute request limit is used up{wait}")
        }
        other => format!("Figma answered with error {other}"),
    }
}

fn image_refs(file: &Value) -> HashSet<&str> {
    let mut found = HashSet::new();
    let mut waiting = vec![file];
    while let Some(value) = waiting.pop() {
        match value {
            Value::Object(map) => {
                found.extend(map.get("imageRef").and_then(Value::as_str));
                waiting.extend(map.values());
            }
            Value::Array(list) => waiting.extend(list),
            _ => {}
        }
    }
    found
}

/// Images that fail are left out; the conversion counts them.
fn download(
    links: &Value,
    wanted: &HashSet<&str>,
    progress: &dyn Fn(&str),
) -> HashMap<String, Vec<u8>> {
    let mut images = HashMap::new();
    for (place, name) in wanted.iter().enumerate() {
        progress(&format!(
            "Downloading image {} of {}",
            place + 1,
            wanted.len()
        ));
        let link = links["meta"]["images"][name]
            .as_str()
            .filter(|link| link.starts_with("https://"));
        if let Some(bytes) = link.and_then(|link| get(link, None, LARGEST_IMAGE, 120).ok()) {
            images.insert((*name).to_owned(), bytes);
        }
    }
    images
}
