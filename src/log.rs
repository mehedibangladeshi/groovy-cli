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

/// Removes control characters except line feeds, credentials, and the private
/// parts of every link and path. Pass whole messages: a link cut at its start isn't recognized.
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
    let spaced = |home: &&String| home.contains(char::is_whitespace);
    if !debug {
        // Below, links end at whitespace, which would leave half of these.
        for home in homes.iter().filter(spaced) {
            text = hide_home(&text, home);
        }
    }
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let header = secret_header(line);
        for piece in line[..header.unwrap_or(line.len())].split_inclusive(char::is_whitespace) {
            let word = piece.trim_end();
            out.push_str(&hide_word(word, debug));
            out.push_str(&piece[word.len()..]);
        }
        if header.is_some() {
            out.push(' ');
            out.push_str(HIDDEN);
        }
    }
    // After links, whose hosts and paths can look like the home path.
    if !debug {
        for home in homes {
            out = hide_home(&out, home);
        }
    }
    out
}

// Where the value of a credential header starts; it takes the rest of the line.
fn secret_header(line: &str) -> Option<usize> {
    line.match_indices([':', '=']).find_map(|(at, _)| {
        let name = line[..at].trim_end_matches([' ', '"', '\'', '\\']);
        let start = name
            .rfind(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .map_or(0, |i| {
                i + name[i..].chars().next().map_or(1, char::len_utf8)
            });
        let name = name[start..].to_ascii_lowercase().replace('_', "-");
        let secret = name.ends_with("authorization")
            || name.ends_with("cookie")
            || (name.starts_with("x-") && secret_name(&name));
        secret.then_some(at + 1)
    })
}

fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token", "sig", "key", "auth", "pass", "secret", "session", "cookie",
    ]
    .iter()
    .any(|secret| name.contains(secret))
}

fn hide_word(word: &str, debug: bool) -> String {
    let link = link_start(word);
    let plain = &word[..link.unwrap_or(word.len())];
    if plain
        .split_once('=')
        .filter(|(name, _)| !name.contains(['/', '\\', '?']))
        .is_some_and(|(name, _)| plain.contains('&') || secret_name(name))
    {
        return HIDDEN.into();
    }
    if let Some((path, query)) = word.split_once('?')
        && path.len() < plain.len()
        && !query.is_empty()
        && (path.contains('/') || query.contains('='))
    {
        return format!("{}?{HIDDEN}", hide_plain(path));
    }
    match link {
        Some(_) => hide_link(word, debug),
        None => hide_plain(word),
    }
}

// Text without a `//host`: user info and credentials in a path.
fn hide_plain(word: &str) -> String {
    let drive = |text: &str| {
        let text = text.trim_start_matches(|c: char| !c.is_alphanumeric());
        matches!(text.as_bytes(), [_, b':', b'/' | b'\\', ..])
    };
    if let Some((user, rest)) = word.rsplit_once('@')
        && user.contains(':')
        && !drive(user)
    {
        let rest = rest.split('#').next().unwrap_or_default();
        return format!("{HIDDEN}@{}", hide_segments(rest));
    }
    hide_segments(word)
}

// Path segments that follow or carry a credential's name, or look like one.
fn hide_segments(path: &str) -> String {
    let separators = ['/', '\\'];
    if !path.contains(separators) {
        return path.to_owned();
    }
    let mut named = false;
    let mut out = String::with_capacity(path.len());
    for piece in path.split_inclusive(separators) {
        let segment = piece.trim_end_matches(separators);
        if !segment.is_empty() {
            let has = |test: fn(&char) -> bool| segment.chars().any(|c| test(&c));
            // This also catches long file names with digits: better than a leak.
            let opaque = segment.len() >= 32
                && segment.is_ascii()
                && has(char::is_ascii_digit)
                && has(char::is_ascii_alphabetic);
            let hidden = named
                || opaque
                || segment
                    .split_once('=')
                    .is_some_and(|(name, _)| segment.contains('&') || secret_name(name));
            named = !segment.contains('=') && secret_name(segment);
            out.push_str(if hidden { HIDDEN } else { segment });
        }
        out.push_str(&piece[segment.len()..]);
    }
    out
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

// The `//` before a host, with or without a scheme, but not one inside a path.
fn link_start(word: &str) -> Option<usize> {
    word.match_indices("//").map(|(at, _)| at).find(|&at| {
        !word[..at].ends_with(|c: char| {
            c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '-' | '_' | '~')
        })
    })
}

// Links run up to whitespace: any other character may be part of a secret.
fn hide_link(word: &str, debug: bool) -> String {
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while let Some(at) = link_start(rest) {
        let link = &rest[at + 2..];
        out.push_str(&hide_segments(&rest[..at]));
        out.push_str("//");
        rest = link;
        let end = link.find(['/', '?', '#']).unwrap_or(link.len());
        let (authority, after) = link.split_at(end);
        // A link inside a link, as in ytdl://https://…
        if authority.ends_with(':') && after.starts_with("//") {
            continue;
        }
        // With an unescaped delimiter in a password, this is not the host.
        let host = if authority.contains(':') && after.contains('@') {
            None
        } else {
            host(authority)
        };
        let Some(host) = host else {
            return out + HIDDEN;
        };
        out.push_str(host);
        if debug {
            let path = after.split(['?', '#']).next().unwrap_or_default();
            let (path, nested) = match path.split_once("//") {
                Some((path, _)) => (path, true),
                None => (path, false),
            };
            out.push_str(&hide_segments(path));
            if nested {
                out.push_str("//");
                out.push_str(HIDDEN);
            }
        }
        return out;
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

#[cfg(unix)]
fn links(_: &File, info: &fs::Metadata) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(info.nlink())
}

#[cfg(windows)]
fn links(file: &File, _: &fs::Metadata) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks.into())
}

// ponytail: the folder is checked by path, so whoever can already write to the
// user's config folder could swap it before this opens the file.
fn open(path: &Path, write: bool) -> io::Result<File> {
    // The same private ACL as the report; an existing file is left alone.
    #[cfg(windows)]
    if write && fs::symlink_metadata(path).is_err() {
        crate::commands::create_report(path)?;
    }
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
    // A second name could expose it, or be a file this must not change.
    if !info.is_file() || tools::is_reparse(&info) || links(&file, &info)? > 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if info.uid() != unsafe { libc::geteuid() } {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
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
            // Links without a scheme, but not doubled slashes in a path.
            ("a //u:p@h.test/x#f b", "a //h.test b", "a //h.test/x b"),
            ("url='//u:p@h.test/x'", "url='//h.test", "url='//h.test/x'"),
            ("u:p@h.test/x#f", "***@h.test/x", "***@h.test/x"),
            ("h.test/x?t=1 x?t=1 why? a/b?", "h.test/x?*** x?*** why? a/b?", "h.test/x?*** x?*** why? a/b?"),
            ("/a//b/c.mp3 // x", "/a//b/c.mp3 // x", "/a//b/c.mp3 // x"),
            (r"C:\a:b@c.mp3", r"C:\a:b@c.mp3", r"C:\a:b@c.mp3"),
            ("access_token=S/S a=1&b=S k\x1bey=S", "*** *** ***", "*** *** ***"),
            // Not the home path.
            ("https://home/me?token", "https://home", "https://home/me"),
            ("//home/me?token=1", "//home", "//home/me"),
            // Credentials in paths.
            ("https://h.test/a/sig/S1/b/x_token/S2/c", "https://h.test", "https://h.test/a/sig/***/b/x_token/***/c"),
            ("https://h.test/v/0123456789abcdef0123456789abcdef/a.ts", "https://h.test", "https://h.test/v/***/a.ts"),
            ("v/signature/S1/a.ts /v/key=S2/b", "v/signature/***/a.ts /v/***/b", "v/signature/***/a.ts /v/***/b"),
            // Headers, whatever their form.
            ("GET Authorization: Bearer S1 S2\nnext", "GET Authorization: ***\nnext", "GET Authorization: ***\nnext"),
            ("Set-Cookie: a=b; c=d", "Set-Cookie: ***", "Set-Cookie: ***"),
            (r#"{'x-goog-token' : 'S', "b": 1}"#, "{'x-goog-token' : ***", "{'x-goog-token' : ***"),
            ("cookies: none", "cookies: none", "cookies: none"),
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
    fn windows_paths_have_two_separators() {
        for (text, default, debug) in [
            (
                r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpA1b2C3\home/song.mp3",
                r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpA1b2C3\home/song.mp3",
                r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpA1b2C3\home/song.mp3",
            ),
            (
                r"\\?\C:\Users\Me\AppData\Local\groovy-cli\tools\mpv\v0.41.0\mpv.exe",
                r"\\?\~\AppData\Local\groovy-cli\tools\mpv\v0.41.0\mpv.exe",
                r"\\?\C:\Users\Me\AppData\Local\groovy-cli\tools\mpv\v0.41.0\mpv.exe",
            ),
            (
                r"C:\Users\Me\sig\S1/a",
                r"~\sig\***/a",
                r"C:\Users\Me\sig\***/a",
            ),
            (r"v/token\S1\a", r"v/token\***\a", r"v/token\***\a"),
            (r"v\\key\\S1\\a", r"v\\key\\***\\a", r"v\\key\\***\\a"),
            (
                r"v\0123456789abcdef0123456789abcdef\a",
                r"v\***\a",
                r"v\***\a",
            ),
            (r"C:\auth.d\x=1.mp3", r"C:\auth.d\***", r"C:\auth.d\***"),
            (r"C:\a\x=1.mp3", r"C:\a\x=1.mp3", r"C:\a\x=1.mp3"),
            (r"C:\a=1&token=S1", r"C:\***", r"C:\***"),
        ] {
            assert_eq!(both(text), [default, debug], "{text}");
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
        let homes = ["/home/My Name".to_owned()];
        let text = redact_for("file:///home/My Name/a /home/My Name/b", false, &homes);
        assert!(!text.contains("Name"), "{text}");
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
