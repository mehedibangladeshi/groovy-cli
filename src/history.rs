//! The last things played, newest first, in a `history` file beside the settings.
use crate::{config, platform};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

const MAX_ENTRIES: usize = 10;
// Larger than any file this module writes.
const MAX_BYTES: u64 = 256 * 1024;
const MAX_SOURCE: usize = 4096;
const MAX_NAME: usize = 300;

#[derive(Clone, PartialEq)]
pub struct Entry {
    // What preflight is given to play it again.
    pub source: String,
    // "file", "link" or "playlist".
    pub kind: &'static str,
    pub name: String,
    // Seconds to resume a long item from.
    pub position: Option<u64>,
}

fn path() -> Option<PathBuf> {
    Some(config::dir()?.join("history"))
}

// Names come from tags, pages and playlist files: no control characters.
fn clean(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    name.trim().chars().take(MAX_NAME).collect()
}

fn valid_source(source: &str) -> bool {
    !source.is_empty() && source.len() <= MAX_SOURCE && !source.chars().any(char::is_control)
}

fn entry(value: &Value) -> Option<Entry> {
    let source = value["source"].as_str().filter(|s| valid_source(s))?;
    let kind = ["file", "link", "playlist"]
        .into_iter()
        .find(|kind| value["kind"] == *kind)?;
    let name = clean(value["name"].as_str()?);
    Some(Entry {
        source: source.to_owned(),
        kind,
        name,
        position: value["position"].as_u64(),
    })
}

// A missing, unreadable, oversized or malformed file is an empty history.
pub fn load() -> Vec<Entry> {
    let read = || {
        let path = path()?;
        // Not a link, FIFO or device; open_file also never blocks on one.
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let file = platform::open_file(&path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        serde_json::from_slice::<Vec<Value>>(&bytes).ok()
    };
    let values = read().unwrap_or_default();
    values.iter().filter_map(entry).take(MAX_ENTRIES).collect()
}

// Replaces the file by renaming a new private one over it, so a link there is
// never written through.
fn save(entries: &[Entry]) -> io::Result<()> {
    let path = path().ok_or(io::ErrorKind::NotFound)?;
    let dir = path.parent().ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(dir)?;
    let values: Vec<Value> = entries
        .iter()
        .map(|e| {
            let mut value = json!({"source": e.source, "kind": e.kind, "name": e.name});
            if let Some(position) = e.position {
                value["position"] = position.into();
            }
            value
        })
        .collect();
    let mut file = tempfile::Builder::new()
        .prefix(".history")
        .tempfile_in(dir)?;
    file.write_all(&serde_json::to_vec(&values)?)?;
    file.persist(path)?;
    Ok(())
}

fn named(mut entry: Entry) -> Entry {
    entry.name = clean(&entry.name);
    if entry.name.is_empty() {
        entry.name = clean(&entry.source);
    }
    entry
}

// Write failures are ignored: history is a convenience.
pub fn add(entry: Entry) {
    if !valid_source(&entry.source) {
        return;
    }
    let mut entries = load();
    let position = position_in(&entries, &entry.source);
    entries.retain(|e| e.source != entry.source);
    entries.insert(
        0,
        Entry {
            position,
            ..named(entry)
        },
    );
    entries.truncate(MAX_ENTRIES);
    let _ = save(&entries);
}

// A better name found later; an entry removed meanwhile stays removed.
pub fn update(entry: Entry) {
    let mut entries = load();
    if let Some(old) = entries.iter_mut().find(|e| e.source == entry.source) {
        let position = old.position;
        *old = Entry {
            position,
            ..named(entry)
        };
        let _ = save(&entries);
    }
}

fn position_in(entries: &[Entry], source: &str) -> Option<u64> {
    entries.iter().find(|e| e.source == source)?.position
}

pub fn position(source: &str) -> Option<u64> {
    position_in(&load(), source)
}

pub fn set_position(source: &str, position: Option<u64>) {
    let mut entries = load();
    if let Some(entry) = entries.iter_mut().find(|e| e.source == source)
        && entry.position != position
    {
        entry.position = position;
        let _ = save(&entries);
    }
}

pub fn remove(source: &str) {
    let mut entries = load();
    entries.retain(|e| e.source != source);
    let _ = save(&entries);
}

pub fn clear() {
    let _ = save(&[]);
}
