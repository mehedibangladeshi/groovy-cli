//! The config directory, minimal mode marker, and migration from the old name.
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg_attr(unix, path = "config/unix.rs")]
#[cfg_attr(windows, path = "config/windows.rs")]
mod migration;

const OLD: &str = "groovy-play";
const NEW: &str = "groovy-cli";
const SETTINGS: [&str; 2] = ["minimal", "history"];

// Relative values are ignored: they would depend on the current directory.
fn absolute(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.components().collect())
}

fn base() -> Option<PathBuf> {
    if cfg!(windows) {
        absolute("APPDATA")
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))
    }
}

fn plain_dir_or_missing(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(info) => info.is_dir() && !is_link(&info),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

fn is_link(info: &fs::Metadata) -> bool {
    #[cfg(unix)]
    return info.is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

pub fn dir() -> Option<PathBuf> {
    // The user-selected base can be linked; the app directory cannot.
    let path = base()?.join(NEW);
    plain_dir_or_missing(&path).then_some(path)
}

pub(crate) fn uninstall_dir() -> io::Result<Option<PathBuf>> {
    crate::tools::uninstall_path(base(), NEW)
}

pub fn migrate() {
    // Resolve only the base so migration can pin the target, even on Windows
    // where its child operations take paths. App directories are still no-follow.
    if let Some(base) = base().and_then(|path| fs::canonicalize(path).ok()) {
        let _ = migration::run(&base);
    }
}

fn marker() -> Option<PathBuf> {
    Some(dir()?.join("minimal"))
}

pub fn minimal() -> bool {
    marker().is_some_and(|path| is_regular(&path))
}

fn is_regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| info.is_file() && !is_link(&info))
}

// Creates or deletes the marker; never writes into an existing file.
pub fn remember_minimal(on: bool) -> io::Result<()> {
    let path = marker().ok_or(io::ErrorKind::NotFound)?;
    if on {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Err(_) if is_regular(&path) => Ok(()),
            created => created.map(drop),
        }
    } else {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

// 0..=100; anything else there, or nothing, is full volume.
pub fn volume() -> u8 {
    let read = || {
        let path = dir()?.join("volume");
        // Not a link, FIFO or device; open_file also never blocks on one.
        if !is_regular(&path) {
            return None;
        }
        let mut text = String::new();
        let file = crate::platform::open_file(&path).ok()?;
        file.take(8).read_to_string(&mut text).ok()?;
        text.trim().parse().ok().filter(|volume| *volume <= 100)
    };
    read().unwrap_or(100)
}

// Renames a new private file over the old one, so a link there is not followed.
pub fn remember_volume(volume: u8) -> io::Result<()> {
    let dir = dir().ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(&dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".volume")
        .tempfile_in(&dir)?;
    write!(file, "{volume}")?;
    file.persist(dir.join("volume"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_with_a_conflict_keeps_the_old_file() {
        let base = tempfile::tempdir().unwrap();
        let old = base.path().join(OLD);
        let new = base.path().join(NEW);
        fs::create_dir(&old).unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(old.join("minimal"), "").unwrap();
        fs::write(old.join("history"), "old").unwrap();
        fs::write(new.join("history"), "new").unwrap();

        let _ = migration::run(base.path());
        assert_eq!(fs::read(new.join("minimal")).unwrap(), b"");
        assert!(!old.join("minimal").exists());
        assert_eq!(fs::read(old.join("history")).unwrap(), b"old");
        assert_eq!(fs::read(new.join("history")).unwrap(), b"new");

        fs::remove_file(old.join("history")).unwrap();
        migration::run(base.path()).unwrap();
        assert!(!old.exists());
    }
}
