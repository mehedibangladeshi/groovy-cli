//! The diagnostics log: small, private, redacted, and never in the app's way.
use crate::{config, tools};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Per file; `log` becomes `log.1` when it is full.
const MAX_BYTES: u64 = 128 * 1024;
const MAX_RECORD: usize = 8 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
const HIDDEN: &str = "***";

static ENABLED: AtomicBool = AtomicBool::new(false);
static DEBUG: AtomicBool = AtomicBool::new(false);

/// Starts logging. Without this, `event` and `detail` do nothing.
pub fn init(debug: bool) {
    DEBUG.store(debug, Ordering::Relaxed);
    ENABLED.store(true, Ordering::Relaxed);
}

/// Records a message. Failures are ignored.
pub fn event(message: &str) {
    if ENABLED.load(Ordering::Relaxed)
        && let Some(path) = path()
    {
        let _ = append(&path, &record(&redact(message)));
    }
}

/// Records a message only in debug mode.
pub fn detail(message: &str) {
    if DEBUG.load(Ordering::Relaxed) {
        event(message);
    }
}

/// The current log file, whether or not it exists yet.
pub fn path() -> Option<PathBuf> {
    Some(config::dir()?.join("log"))
}

/// The newest whole records, oldest first, redacted for sharing even in debug mode.
pub fn tail() -> String {
    path().map_or_else(String::new, |path| redact_default(&read_tail(&path)))
}

/// Removes control characters except line feeds, and the private parts of every
/// link and path. Pass whole messages: a link cut at its start isn't recognized.
pub fn redact(text: &str) -> String {
    redact_for(text, DEBUG.load(Ordering::Relaxed), cached_homes())
}

pub fn redact_default(text: &str) -> String {
    redact_for(text, false, cached_homes())
}

fn cached_homes() -> &'static [String] {
    static HOMES: OnceLock<Vec<String>> = OnceLock::new();
    HOMES.get_or_init(homes)
}

// Resolved paths first: they can contain the unresolved one.
fn homes() -> Vec<String> {
    let homes: Vec<PathBuf> = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(tools::absolute_env)
        .collect();
    let resolved = homes.iter().filter_map(|home| home.canonicalize().ok());
    resolved
        .chain(homes.iter().cloned())
        .filter(|home| home.parent().is_some()) // Not the root directory.
        .map(|home| {
            let home: PathBuf = home.components().collect();
            let home = home.to_string_lossy();
            home.strip_prefix(r"\\?\").unwrap_or(&home).to_owned()
        })
        .collect()
}

fn redact_for(text: &str, debug: bool, homes: &[String]) -> String {
    // Removed first, and not replaced, so they can't split a link's secrets off.
    let mut text: String = text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|&c| c == '\n' || !c.is_control())
        .collect();
    if !debug {
        for home in homes {
            text = hide_home(&text, home);
        }
    }
    hide_links(&text, debug)
}

fn hide_home(text: &str, home: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = strip_home(rest, home) {
            out.push('~');
            rest = after;
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

// Ignores case, and the kind and (escaped) number of separators, which Windows
// and macOS paths may vary.
fn strip_home<'a>(text: &'a str, home: &str) -> Option<&'a str> {
    let separator = |c| matches!(c, '/' | '\\');
    let mut rest = text;
    for expected in home.chars() {
        let c = rest.chars().next()?;
        if separator(expected) {
            if !separator(c) {
                return None;
            }
            rest = &rest[1..];
            for _ in 0..3 {
                rest = rest.strip_prefix(separator).unwrap_or(rest);
            }
        } else {
            if c != expected && !c.to_lowercase().eq(expected.to_lowercase()) {
                return None;
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    // Not the start of a longer name.
    (!rest.starts_with(char::is_alphanumeric)).then_some(rest)
}

// Links run up to whitespace: any other character may be part of a secret.
fn hide_links(text: &str, debug: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, link) = rest.split_at(at + 3);
        out.push_str(before);
        rest = link;
        let end = link
            .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .unwrap_or(link.len());
        let authority = &link[..end];
        // A link inside a link, as in ytdl://https://…
        if authority.ends_with(':') && link[end..].starts_with("//") {
            continue;
        }
        let stop = link.find(char::is_whitespace).unwrap_or(link.len());
        rest = &link[stop..];
        let after = &link[end..stop];
        // With an unescaped delimiter in a password, this is not the host.
        let host = if authority.contains(':') && after.contains('@') {
            None
        } else {
            host(authority)
        };
        let Some(host) = host else {
            out.push_str(HIDDEN);
            continue;
        };
        out.push_str(host);
        if debug {
            let path = after.split(['?', '#']).next().unwrap_or_default();
            match path.split_once("://") {
                Some((path, _)) => {
                    out.push_str(path);
                    out.push_str("://");
                    out.push_str(HIDDEN);
                }
                None => out.push_str(path),
            }
        }
    }
    out + rest
}

// The host and port, without user info or trailing punctuation.
fn host(authority: &str) -> Option<&str> {
    let text = authority.rsplit('@').next()?;
    let end = if let Some(literal) = text.strip_prefix('[') {
        let end = literal.find(']')?;
        literal[..end].parse::<std::net::Ipv6Addr>().ok()?;
        end + 2
    } else {
        text.find(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '_' | '%'))
            .unwrap_or(text.len())
    };
    if end == 0 {
        return authority.is_empty().then_some(""); // As in file:///…
    }
    let Some(port) = text[end..].strip_prefix(':') else {
        return Some(&text[..end]);
    };
    let digits = port
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(port.len());
    // Otherwise it may be a user name and password.
    if port[digits..].starts_with(char::is_alphanumeric) {
        return None;
    }
    let port = if digits == 0 { 0 } else { digits + 1 };
    Some(&text[..end + port])
}

// One line: a message can't forge another record.
fn record(message: &str) -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let message = message.trim().replace('\n', " | ");
    let mut record = format!("{} {} {message}", time.as_secs(), process::id());
    let mut end = record.len().min(MAX_RECORD - 1);
    while !record.is_char_boundary(end) {
        end -= 1;
    }
    record.truncate(end);
    record.push('\n');
    record
}

fn open(path: &Path, write: bool) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).append(write).create(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || tools::is_reparse(&info) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    if write {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

// Instances take turns with a lock on the file itself. Rather than wait for long,
// a record is dropped.
fn append(path: &Path, record: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    for _ in 0..20 {
        let mut file = open(path, true)?;
        // Go on without a lock where the file system has none.
        if let Err(TryLockError::WouldBlock) = file.try_lock() {
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        let len = file.metadata()?.len();
        // Another instance rotated the file before this one got the lock.
        if fs::symlink_metadata(path).map_or(true, |info| info.len() != len) {
            continue;
        }
        if len + record.len() as u64 > MAX_BYTES {
            fs::rename(path, path.with_file_name("log.1"))?;
            continue;
        }
        return file.write_all(record.as_bytes());
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn read_tail(path: &Path) -> String {
    let mut bytes = Vec::new();
    for path in [path.with_file_name("log.1"), path.to_owned()] {
        let _ = open(&path, false).and_then(|mut file| {
            let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
            file.seek(SeekFrom::Start(start))?;
            file.take(TAIL_BYTES).read_to_end(&mut bytes)
        });
    }
    let cut = bytes.len().saturating_sub(TAIL_BYTES as usize);
    let text = String::from_utf8_lossy(&bytes[cut..]);
    // Unless everything fits, the first line may be incomplete.
    if bytes.len() < TAIL_BYTES as usize {
        return text.into_owned();
    }
    text.split_once('\n')
        .map_or_else(String::new, |(_, rest)| rest.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(text: &str) -> [String; 2] {
        let homes = ["/home/me".to_owned(), r"C:\Users\Me".to_owned()];
        [false, true].map(|debug| redact_for(text, debug, &homes))
    }

    #[test]
    fn links_keep_only_what_the_mode_allows() {
        #[rustfmt::skip]
        let cases = [
            ("no link", "no link", "no link"),
            (
                "a https://u:p@h.test:80/x/y?t=1#f, b\nHTTP://h.test/z#f c",
                "a https://h.test:80 b\nHTTP://h.test c",
                "a https://h.test:80/x/y b\nHTTP://h.test/z c",
            ),
            ("'https://h.test'", "'https://h.test", "'https://h.test"),
            ("https://h.test: no", "https://h.test no", "https://h.test no"),
            ("https://[::1]:8/a", "https://[::1]:8", "https://[::1]:8/a"),
            // Any character but whitespace can be in a query.
            (r#"https://h.test?a"b'c)d<e"#, "https://h.test", "https://h.test"),
            (r"https://h.test\secret", "https://h.test", "https://h.test"),
            // Nested links.
            ("ytdl://https://u:p@h.test/x?t", "ytdl://https://h.test", "ytdl://https://h.test/x"),
            ("https://h.test/https://u:p@i.test", "https://h.test", "https://h.test/https://***"),
            ("https://h.test/?u=https://u:p@i.test", "https://h.test", "https://h.test/"),
            // Unescaped delimiters in a password.
            ("https://u:p/q@h.test/", "https://***", "https://***"),
            ("https://u:1?q@h.test/", "https://***", "https://***"),
            ("https://u:p@q/r@h.test/", "https://***", "https://***"),
            ("https://u:pass", "https://***", "https://***"),
            // Control characters can't hide or split a link.
            ("\x1b[1mhttps:\0//u:p\x07q@h.test", "[1mhttps://h.test", "[1mhttps://h.test"),
            ("file:///home/you/a", "file://", "file:///home/you/a"),
            ("://", "://", "://"),
        ];
        for (text, default, debug) in cases {
            let result = both(text);
            assert_eq!(result, [default, debug], "{text}");
            // Logged text is redacted again by its readers.
            assert_eq!(both(&result[0])[0], default);
            assert_eq!(both(&result[1])[1], debug);
        }
    }

    #[test]
    fn home_is_hidden_except_in_debug_mode() {
        for (text, hidden) in [
            ("open /home/me/a b.mp3", "open ~/a b.mp3"),
            ("/home/me: /home/me", "~: ~"),
            ("/home/melody /home/you", "/home/melody /home/you"),
            (r"c:\users\me\a", r"~\a"),
            (r#""C:\\Users\\Me\\a""#, r#""~\\a""#),
            ("C:/Users/Me/a", "~/a"),
        ] {
            assert_eq!(both(text), [hidden, text]);
        }
    }

    #[test]
    fn a_record_is_one_bounded_line() {
        let text = record(&redact("a\r\n1 2 forged\x1b[2J"));
        assert!(text.ends_with(" a | 1 2 forged[2J\n"), "{text}");
        let text = record(&"é".repeat(MAX_RECORD));
        assert!(text.len() <= MAX_RECORD && text.ends_with("é\n"));
    }

    #[test]
    fn concurrent_writers_keep_the_cap_and_whole_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..300 {
                        let _ = append(&path, &record(&"x".repeat(500)));
                    }
                });
            }
        });
        let old = path.with_file_name("log.1");
        for path in [&path, &old] {
            assert!(fs::metadata(path).unwrap().len() <= MAX_BYTES);
            let text = fs::read_to_string(path).unwrap();
            assert!(text.lines().all(|line| line.ends_with(&"x".repeat(500))));
        }
        // Rotation happens only when full.
        assert!(fs::metadata(&old).unwrap().len() > MAX_BYTES - 1024);

        append(&path, "0 0 newest\n").unwrap();
        let tail = read_tail(&path);
        assert!(tail.len() <= TAIL_BYTES as usize && tail.len() > TAIL_BYTES as usize - 1024);
        assert!(tail.ends_with("x\n0 0 newest\n"));
        assert!(tail.lines().all(|line| line.split(' ').count() == 3));
    }
}
