//! The config directory, and the one remembered setting: a minimal mode marker.
use std::{fs, io, path::PathBuf};

// Relative values are ignored: they would depend on the current directory.
fn absolute(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub fn dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        absolute("APPDATA")
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))
    };
    Some(base?.join("groovy-cli"))
}

fn marker() -> Option<PathBuf> {
    Some(dir()?.join("minimal"))
}

pub fn minimal() -> bool {
    marker().is_some_and(|path| path.is_file())
}

// Creates or deletes the marker; never writes into an existing file.
pub fn remember_minimal(on: bool) -> io::Result<()> {
    let path = marker().ok_or(io::ErrorKind::NotFound)?;
    if on {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        match fs::File::create_new(&path) {
            Err(_) if path.is_file() => Ok(()),
            created => created.map(drop),
        }
    } else {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}
