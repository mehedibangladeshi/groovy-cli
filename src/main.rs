use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    terminal,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, IsTerminal, Read, Write},
    path::Path,
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

mod commands;
mod config;
mod history;
mod install;
mod log;
mod mpv;
mod platform;
mod tools;
mod view;

use mpv::{Repeat, Sound, Source};

// request_id base for queue title lookups; LOAD_ID and commands stay below it.
const TITLE_ID: u64 = 1000;
// request_id for the queue's order, asked after a shuffle.
const ORDER_ID: u64 = 2;
// Shorter items are not resumed; nor is anything this close to either end.
const RESUME_MIN_DURATION: f64 = 600.0;
const RESUME_START: u64 = 10;
const RESUME_END: f64 = 30.0;
// Playback between position writes.
const RESUME_STEP: u64 = 30;

fn diagnostic(message: std::fmt::Arguments<'_>) {
    platform::write_diagnostic(message.to_string().as_bytes());
}

// The alternate screen without autowrap, so an overlong line can't scroll it, and
// with the cursor hidden; then the way back to the user's screen.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?7l\x1b[?25l";
// It also ends synchronized output, which a frame cut off by exiting left open.
const LEAVE: &[u8] = b"\x1b[?2026l\x1b[?25h\x1b[?7h\x1b[?1049l";

// Set once any of ENTER has been written; leaving a screen that was not entered
// would move the user's cursor.
static ENTERED: AtomicBool = AtomicBool::new(false);

fn leave_screen() {
    if !ENTERED.swap(false, Ordering::Relaxed) {
        return;
    }
    // Never block, even after an installer got the terminal back in blocking mode.
    let Ok(_output) = platform::nonblocking_stdout() else {
        return;
    };
    // Output may still be busy with the last frame; retry, but never for long.
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut rest = LEAVE;
    while !rest.is_empty() && Instant::now() < deadline {
        match platform::write_stdout(rest) {
            Ok(0) => thread::sleep(Duration::from_millis(5)),
            Ok(written) => rest = &rest[written..],
            Err(_) => break,
        }
    }
    // Still on the alternate screen: the next caller tries again.
    ENTERED.store(!rest.is_empty(), Ordering::Relaxed);
}

struct Terminal;

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        leave_screen();
    }
}

// A panic message printed on the alternate screen would vanish with it.
fn handle_panics() {
    let main = thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if thread::current().id() == main {
            let _ = terminal::disable_raw_mode();
            leave_screen();
        }
        log::event(&format!("panic: {info}"));
        previous(info);
    }));
}

// What the user typed. A link's secrets reach past whitespace here, and may
// follow a link without a scheme.
fn loggable(text: &str) -> String {
    if text.contains("//") {
        let link: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        return log::redact(&link);
    }
    text.split('?').next().unwrap_or_default().to_owned()
}

fn start_log(debug: bool) {
    log::init(debug);
    handle_panics();
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| loggable(&arg.to_string_lossy()))
        .collect();
    let size = if io::stdout().is_terminal() {
        let (columns, rows) = view::terminal_size();
        format!("{}x{rows}", columns + 1)
    } else {
        "none".into()
    };
    log::event(&format!(
        "start: groovy-cli {} on {} {}; terminal {size}, TERM={}; args: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::var_os("TERM")
            .unwrap_or_default()
            .to_string_lossy(),
        args.join(" "),
    ));
}

fn log_tools(system_tools: bool) {
    for name in ["mpv", "yt-dlp", "deno"] {
        match tools::resolve(name, system_tools) {
            Some(path) => log::event(&format!("tool: {name} at {}", path.display())),
            None => log::event(&format!("tool: {name} missing")),
        }
    }
}

const MAX_PLAYLIST_BYTES: u64 = 64 * 1024;
const MAX_PLAYLIST_ENTRIES: usize = 64;
// A checked queue, its display labels, and how to remember it once it plays.
type Checked = (Source, Vec<String>, Option<Origin>);

struct Origin {
    // The link as typed, or the local file's absolute path.
    source: String,
    // The name of an .m3u playlist.
    playlist: Option<String>,
}

// A path that can't be stored as text is not remembered.
fn origin(path: &Path, playlist: Option<String>) -> Option<Origin> {
    let source = std::path::absolute(path).ok()?.into_os_string();
    let source = source.into_string().ok()?;
    Some(Origin { source, playlist })
}

fn local_path(text: &str) -> Option<&Path> {
    if text.is_empty() || !platform::is_local_path(text) || text.chars().any(char::is_control) {
        return None;
    }
    Some(Path::new(text))
}

fn media_file(path: &Path) -> Option<File> {
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    if matches!(
        extension.to_str(),
        Some("m3u" | "m3u8" | "pls" | "xspf" | "cue" | "asx" | "edl")
    ) {
        return None;
    }
    regular_file(path)
}

fn playlist_media_file(path: &Path) -> Option<File> {
    let file = media_file(path)?; // Still reject known playlist extensions.
    // Check a fixed-size signature on the already validated descriptor without
    // advancing its offset. This is not decoding; mpv still detects corrupt media.
    let mut header = [0; 12];
    platform::read_start(&file, &mut header).ok()?;
    let id3 = header.starts_with(b"ID3")
        && (2..=4).contains(&header[3])
        && header[6..10].iter().all(|byte| byte & 0x80 == 0);
    let mp3 = header[0] == 0xff
        && header[1] & 0xe6 == 0xe2 // Frame sync and Layer III.
        && header[1] & 0x18 != 0x08 // Reserved MPEG version.
        && header[2] & 0xf0 != 0xf0 // Reserved bitrate.
        && header[2] & 0x0c != 0x0c; // Reserved sample rate.
    let aac = header[0] == 0xff && header[1] & 0xf6 == 0xf0; // ADTS sync and layer.
    let wave = matches!(&header[..4], b"RIFF" | b"RF64" | b"RIFX") && &header[8..] == b"WAVE";
    let aiff = header.starts_with(b"FORM") && matches!(&header[8..], b"AIFF" | b"AIFC");
    let supported = id3
        || mp3
        || aac
        || wave
        || aiff
        || header.starts_with(b"fLaC")
        || header.starts_with(b"OggS")
        || &header[4..8] == b"ftyp";
    supported.then_some(file)
}

fn regular_file(path: &Path) -> Option<File> {
    // Check the open descriptor, not a pathname mpv would have to resolve again.
    let file = platform::open_file(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn is_m3u(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u"))
}

fn local_input(path: &Path) -> Result<Checked, String> {
    if !is_m3u(path) {
        let file = media_file(path).ok_or("Check the local file path")?;
        return Ok((
            Source::Files(vec![file]),
            vec![file_name(path)],
            origin(path, None),
        ));
    }

    let playlist =
        regular_file(path).ok_or("Check that the .m3u playlist is a readable local file")?;
    let mut bytes = Vec::new();
    playlist
        .take(MAX_PLAYLIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read playlist; check the file")?;
    if bytes.len() as u64 > MAX_PLAYLIST_BYTES {
        return Err("Playlist exceeds 64 KiB; split it into smaller .m3u files".into());
    }
    let contents = std::str::from_utf8(&bytes).map_err(|_| "Save the playlist as UTF-8 text")?;
    // Windows editors often save UTF-8 with a byte order mark.
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let base = path.parent().unwrap_or_else(|| Path::new(""));
    let mut entries = Vec::new();
    let mut labels = Vec::new();
    let mut name = None;
    for (index, line) in contents.lines().enumerate() {
        let entry = line.trim_matches([' ', '\t']);
        if let Some(title) = entry.strip_prefix("#PLAYLIST:") {
            let title = title.trim();
            name = name.or((!title.is_empty()).then(|| title.to_owned()));
        }
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        if entries.len() == MAX_PLAYLIST_ENTRIES {
            return Err("Playlist exceeds 64 entries; split it into smaller .m3u files".into());
        }
        let file = local_path(entry)
            .and_then(|entry| playlist_media_file(&base.join(entry)))
            .ok_or_else(|| {
                format!("Playlist line {}: use a readable local audio file with a supported header (e.g. MP3, FLAC or WAV)", index + 1)
            })?;
        entries.push(file);
        labels.push(file_name(Path::new(entry)));
    }
    if entries.is_empty() {
        return Err("Playlist is empty; add local file paths".into());
    }
    let name = name.unwrap_or_else(|| file_name(path));
    Ok((Source::Files(entries), labels, origin(path, Some(name))))
}

fn link_url(text: &str) -> Option<&str> {
    let (scheme, rest) = text.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('\\') {
        return None;
    }
    let host_port = authority.rsplit('@').next()?;
    let port = if let Some(literal) = host_port.strip_prefix('[') {
        let (host, suffix) = literal.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        if suffix.is_empty() {
            ""
        } else {
            suffix.strip_prefix(':')?
        }
    } else {
        let (host, port) = host_port.split_once(':').unwrap_or((host_port, ""));
        if host.is_empty() || host.contains(['[', ']']) {
            return None;
        }
        port
    };
    port.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(text)
}

fn input_queue(text: &str) -> Result<Checked, String> {
    if let Some(path) = local_path(text) {
        return local_input(path);
    }
    if let Some(url) = link_url(text) {
        let origin = Origin {
            source: url.to_owned(),
            playlist: None,
        };
        return Ok((
            Source::Link(url.to_owned()),
            vec![url.to_owned()],
            Some(origin),
        ));
    }
    if text.contains("://") {
        Err("Unsupported link; use an http(s) URL or a local path".into())
    } else {
        Err("Check the local file path".into())
    }
}

fn clock(seconds: f64) -> String {
    let n = seconds as u64;
    format!("{:02}:{:02}", n / 60, n % 60)
}

#[derive(Default)]
struct Status {
    title: Option<String>,
    // mpv's media-title; used for web items when no tag title exists.
    media: Option<String>,
    // Display labels only; mpv tracks the queue and its current position.
    labels: Vec<String>,
    position: Option<u64>,
    count: u64,
    elapsed: f64,
    duration: Option<f64>,
    loaded: bool,
    paused: bool,
    seekable: bool,
    link: bool,
    cache: bool,
    // Start of the current loading or buffering wait.
    since: Option<Instant>,
    message: &'static str,
    // Queue titles by index, fetched only for rows that were on screen.
    queue: HashMap<usize, String>,
    // Title kept for the Finished and Stopped screens.
    previous: String,
    // What to remember once it plays, and what has been written for it.
    origin: Option<Origin>,
    saved: Option<history::Entry>,
    // The queue position that first played, and a web playlist's own title.
    first: Option<u64>,
    playlist: Option<String>,
    // A missing program and how to install it.
    offer: Option<install::Offer>,
    // Why it failed, in mpv's or yt-dlp's words.
    reason: String,
    // When the error screen first appeared.
    failed_at: Option<Instant>,
    // Shuffled, and then each queue position's index into `labels`.
    shuffled: bool,
    order: Vec<usize>,
    // Repeating the whole queue: the end of the last item is not the end.
    looping: bool,
    // A saved position still to seek to, the one on disk, and whether it was used.
    resume: Option<u64>,
    stored: Option<u64>,
    resumed: bool,
}

impl Status {
    fn update(&mut self, event: Value) {
        let data = &event["data"];
        let text = data.as_str().filter(|s| !s.trim().is_empty());
        if let Some(index) = event["request_id"]
            .as_u64()
            .and_then(|id| id.checked_sub(TITLE_ID))
        {
            if let Some(title) = text {
                self.queue.insert(index as usize, title.to_owned());
            }
            return;
        }
        if event["request_id"] == ORDER_ID {
            if let Some(entries) = data.as_array() {
                // Entry ids count the loads from 1.
                self.order = entries
                    .iter()
                    .map(|e| e["id"].as_u64().unwrap_or_default().saturating_sub(1) as usize)
                    .collect();
            }
            return;
        }
        match event["event"].as_str() {
            Some("start-file") => {
                self.loaded = false;
                self.cache = false;
                self.title = None;
                self.media = None;
                self.since = Some(Instant::now());
                self.message = "";
                self.reason.clear();
                self.failed_at = None;
            }
            Some("file-loaded") => self.loaded = true,
            Some("end-file") => {
                if event["reason"] == "eof" {
                    self.previous = self.display_title().to_owned();
                    // Finished: start from the beginning next time.
                    if self.stored.take().is_some()
                        && let Some(origin) = &self.origin
                    {
                        history::set_position(&origin.source, None);
                    }
                }
                // A redirect replaces the queue, so its cached titles are stale.
                if event["reason"] == "redirect" {
                    self.queue.clear();
                }
                self.loaded = false;
                // Never carry an earlier queue item's title into the next one.
                self.title = None;
                self.media = None;
                self.message = match event["reason"].as_str() {
                    // Between queue items mpv starts the next one; show it as loading.
                    Some("eof") if self.can_next() || self.looping => {
                        self.since = Some(Instant::now());
                        ""
                    }
                    Some("eof") => "Finished",
                    Some("stop" | "redirect") => "",
                    _ if event["file_error"] == "audio output initialization failed" => {
                        "Cannot open audio output"
                    }
                    _ if self.link => "Cannot play link; check URL and yt-dlp",
                    _ => "Cannot play file; check audio format",
                };
            }
            Some("property-change") => match event["name"].as_str() {
                Some("metadata/by-key/title") => self.title = text.map(str::to_owned),
                Some("metadata/by-key/ytdl_playlist_title") => {
                    if let Some(title) = text {
                        self.playlist = Some(title.to_owned());
                    }
                }
                Some("media-title") => self.media = text.map(str::to_owned),
                Some("playlist-pos") => self.position = data.as_u64(),
                Some("playlist-count") => self.count = data.as_u64().unwrap_or_default(),
                Some("time-pos") => self.elapsed = data.as_f64().unwrap_or_default(),
                Some("seekable") => self.seekable = data == true,
                Some("pause") => self.paused = data == true,
                Some("paused-for-cache") => {
                    let buffering = data == true;
                    if buffering && !self.cache {
                        self.since = Some(Instant::now());
                    }
                    self.cache = buffering;
                }
                Some("duration") => self.duration = data.as_f64(),
                _ => (),
            },
            _ => (),
        }
        if let Some(reason) = event["groovy_reason"].as_str() {
            self.reason = reason.to_owned();
        }
    }

    // Whether the error screen is up.
    fn failed(&self) -> bool {
        self.offer.is_some()
            || !self.loaded && !matches!(self.message, "" | "Ready" | "Finished" | "Stopped")
    }

    fn can_next(&self) -> bool {
        self.position
            .is_some_and(|pos| pos < self.count.saturating_sub(1))
    }

    fn can_previous(&self) -> bool {
        self.position.is_some_and(|pos| pos > 0 && pos < self.count)
    }

    fn ended(&self) -> bool {
        !self.loaded && !self.can_next() && matches!(self.message, "Finished" | "Stopped")
    }

    // Tag title, then mpv's web title.
    fn track_title(&self) -> Option<&str> {
        self.title
            .as_deref()
            // Before loading, mpv reports the URL's tail as the title; skip that.
            .or(self.media.as_deref().filter(|media| {
                self.link && !self.labels.first().is_some_and(|url| url.ends_with(media))
            }))
    }

    // Writes the history once something plays, and again if its name improves.
    // True if the file may have changed.
    fn remember(&mut self) -> bool {
        if !self.loaded {
            return false;
        }
        self.first = self.first.or(self.position);
        let Some(origin) = &self.origin else {
            return false;
        };
        let title = self.track_title();
        let fallback = title.unwrap_or(&origin.source);
        let (kind, name) = if let Some(name) = &origin.playlist {
            ("playlist", name.as_str())
        } else if !self.link {
            ("file", fallback)
        } else if let Some(name) = &self.playlist {
            ("playlist", name.as_str())
        } else if self.count < 2 {
            ("link", fallback)
        } else {
            // An untitled playlist is named after its first track only.
            match &self.saved {
                Some(saved) if self.position != self.first || title.is_none() => {
                    ("playlist", saved.name.as_str())
                }
                _ => ("playlist", fallback),
            }
        };
        let entry = history::Entry {
            source: origin.source.clone(),
            kind,
            name: name.to_owned(),
            position: None,
        };
        if self.saved.as_ref() == Some(&entry) {
            return false;
        }
        if self.saved.is_some() {
            history::update(entry.clone());
        } else {
            history::add(entry.clone());
        }
        self.saved = Some(entry);
        true
    }

    // One long file or link; playlists are not resumed.
    fn resumable(&self) -> Option<(&str, f64)> {
        let origin = self.origin.as_ref()?;
        let single = origin.playlist.is_none() && self.playlist.is_none() && self.count < 2;
        let duration = self.duration.filter(|d| *d >= RESUME_MIN_DURATION)?;
        single.then_some((origin.source.as_str(), duration))
    }

    // Where to seek to, once, when the loaded item can take it.
    fn take_resume(&mut self) -> Option<u64> {
        if !self.loaded || !self.seekable || self.duration.is_none() {
            return None;
        }
        let at = self.resume.take()?;
        let (_, duration) = self.resumable()?;
        (at as f64 + RESUME_END < duration).then(|| {
            self.elapsed = at as f64;
            self.resumed = true;
            at
        })
    }

    // Writes the position now and then, and always when `leaving` the item.
    fn save_position(&mut self, leaving: bool) {
        if !self.loaded || self.resume.is_some() {
            return;
        }
        let Some((source, duration)) = self.resumable() else {
            return;
        };
        let ending = self.elapsed >= duration - RESUME_END;
        let at = self.elapsed as u64;
        let position = (at >= RESUME_START && !ending).then_some(at);
        let write = if leaving {
            position != self.stored
        } else if ending {
            self.stored.is_some()
        } else {
            position.is_some_and(|at| at.abs_diff(self.stored.unwrap_or(0)) >= RESUME_STEP)
        };
        if write {
            history::set_position(source, position);
            self.stored = position;
        }
    }

    fn label(&self, position: usize) -> Option<&String> {
        let index = self.order.get(position).copied().unwrap_or(position);
        self.labels.get(index)
    }

    // The track's title, else the queue entry or input label.
    fn display_title(&self) -> &str {
        let position = self.position.unwrap_or_default() as usize;
        self.track_title()
            .or_else(|| self.queue.get(&position).map(String::as_str))
            .or_else(|| {
                self.label(position)
                    .or_else(|| self.labels.first())
                    .map(String::as_str)
            })
            .unwrap_or_default()
    }
}

const USAGE: &str = "Usage: groovy-cli [--color | --no-color] [--minimal] [--system-tools] [--debug] [[--] <link|file|m3u>]\n       groovy-cli [-h | --help | -v | --version]\n       groovy-cli setup | doctor [--report] | update [--check] | uninstall\n";

const HELP: &str = "
Options:
  --color       use color, even if NO_COLOR is set
  --no-color    no color
  --minimal     minimal mode for this run (or GROOVY_CLI_MINIMAL=1)
  --system-tools  use tools on PATH only (or GROOVY_CLI_SYSTEM_TOOLS=1)
  --debug       log more, with full paths and links (or GROOVY_CLI_DEBUG=1)
  -h, --help    show this help
  -v, --version show the app version
  --            play a file whose name would be parsed as a command or option

Commands:
  setup         install pinned playback tools where available
  doctor        report playback tool locations and versions
  doctor --report  write a diagnostics report to share
  update        update the standalone app and private playback tools
  update --check  check for an app update without installing it
  uninstall     remove the standalone app and private tools after confirmation

Keys:
  l        open a file or link
  space    pause / replay
  ← →      seek
  s        stop
  n / p    next / previous track
  tab      queue (↑ ↓ select, enter play)
  m        minimal mode (remembered)
  r        recent history (enter play, d remove, x clear)
  + - 0    volume / mute (volume is remembered; = is +)
  z / o    shuffle / repeat: off, all, one
  b        start over (long items resume where you left them)
  h        help on / off (esc also closes)
  q        quit
";

fn main() -> ExitCode {
    let usage = || {
        diagnostic(format_args!("{USAGE}"));
        ExitCode::FAILURE
    };
    let mut args = std::env::args_os().skip(1);
    // NO_COLOR (https://no-color.org) sets the default; the flags override it.
    let mut color = std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    let mut minimal = std::env::var_os("GROOVY_CLI_MINIMAL").is_some_and(|value| value == "1");
    let mut system_tools =
        std::env::var_os("GROOVY_CLI_SYSTEM_TOOLS").is_some_and(|value| value == "1");
    let mut debug = std::env::var_os("GROOVY_CLI_DEBUG").is_some_and(|value| value == "1");
    let mut source = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--system-tools") => system_tools = true,
            Some("--debug") => debug = true,
            Some("--color") => color = true,
            Some("--no-color") => color = false,
            Some("--minimal") => minimal = true,
            Some("-h" | "--help") => {
                // A closed pipe (`groovy-cli -h | head`) is not an error.
                let description = env!("CARGO_PKG_DESCRIPTION");
                let _ = write!(io::stdout(), "Groovy CLI\n{description}\n\n{USAGE}{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("-v" | "--version") => {
                if args.next().is_some() {
                    return usage();
                }
                let _ = writeln!(io::stdout(), "groovy-cli {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some(command @ ("setup" | "doctor" | "update" | "uninstall")) => {
                let option = match args.next() {
                    None => false,
                    Some(flag) if command == "update" && flag == "--check" => true,
                    Some(flag) if command == "doctor" && flag == "--report" => true,
                    _ => return usage(),
                };
                if args.next().is_some() {
                    return usage();
                }
                // The log is among the files to uninstall.
                if command != "uninstall" {
                    start_log(debug);
                }
                let result = match command {
                    "doctor" => {
                        let ready = commands::doctor(system_tools, option);
                        return ExitCode::from(u8::from(!ready));
                    }
                    "setup" => tools::setup(),
                    "update" => commands::update(option, system_tools),
                    _ => commands::uninstall(),
                };
                return match result {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        log::event(&format!("{command} failed: {error}"));
                        eprintln!("{command} failed: {error}");
                        ExitCode::FAILURE
                    }
                };
            }
            Some("--") => {
                let Some(arg) = args.next() else {
                    return usage();
                };
                source = Some(arg);
                break;
            }
            Some(value) if value.starts_with('-') => return usage(),
            _ => {
                source = Some(arg);
                break;
            }
        }
    }
    if args.next().is_some() {
        return usage();
    }
    start_log(debug);
    match run(color, minimal, system_tools, debug, source) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::event(&format!("error: {error}"));
            let log = log::path().map_or_else(String::new, |path| {
                format!("Log: {}\n", log::redact(&path.to_string_lossy()))
            });
            diagnostic(format_args!("Error: {error}\n{log}"));
            ExitCode::FAILURE
        }
    }
}

type Check = mpsc::Receiver<Result<Checked, String>>;

fn start_check(text: String, preflight: &mut Option<(Check, Instant)>, error: &mut Option<String>) {
    log::detail(&format!("open: {}", loggable(&text)));
    match check_input(move || input_queue(&text)) {
        Ok(result) => *preflight = Some((result, Instant::now())),
        Err(cause) => {
            log::event(&format!("cannot start file check: {cause}"));
            *error = Some("Cannot start file check; retry".into());
        }
    }
}

fn lost_mpv(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("Lost mpv IPC: {error}"))
}

fn check_input(
    job: impl FnOnce() -> Result<Checked, String> + Send + 'static,
) -> io::Result<Check> {
    let (send, result) = mpsc::sync_channel(1);
    // File/map/playlist I/O can stall on an authorized mount. The UI owns
    // only the receiver and never waits for or joins a stalled preflight.
    thread::Builder::new().spawn(move || {
        let _ = send.send(job());
    })?;
    Ok(result)
}

// Windows delivers Alt codes and pasted characters missing from the keyboard
// layout only as a release. An ordinary release follows its press, though its
// character can differ (Shift let go first), so any outstanding press claims it.
fn accept_key(kind: KeyEventKind, code: KeyCode, held: &mut Vec<char>) -> bool {
    let KeyCode::Char(c) = code else {
        return kind != KeyEventKind::Release;
    };
    if kind != KeyEventKind::Release {
        if !held.contains(&c) {
            held.push(c);
        }
        return true;
    }
    let pressed = held.iter().position(|&down| down == c);
    match pressed.or(held.len().checked_sub(1)) {
        Some(index) => {
            held.remove(index);
            false
        }
        None => true,
    }
}

// How long the confirm prompt must be on screen before `y` counts, so that
// pasted or buffered keys can't run an installer.
const CONFIRM_DELAY: Duration = Duration::from_millis(300);

fn pressed(key: KeyEvent, held: &mut Vec<char>) -> bool {
    if cfg!(windows) {
        accept_key(key.kind, key.code, held)
    } else {
        key.kind != KeyEventKind::Release
    }
}

// Discards the input already waiting; true if any of it was typed. Only call
// while the key reader is parked.
fn drain_input(held: &mut Vec<char>) -> io::Result<bool> {
    let mut typed = false;
    while event::poll(Duration::ZERO)? {
        match event::read()? {
            Event::Key(key) => typed |= pressed(key, held),
            Event::Paste(_) => typed = true,
            _ => (),
        }
    }
    Ok(typed)
}

fn run(
    color: bool,
    minimal_override: bool,
    system_tools: bool,
    debug: bool,
    source: Option<std::ffi::OsString>,
) -> io::Result<()> {
    // Declared first so it outlives the terminal guard; released for installers.
    let mut stdout = Some(platform::nonblocking_stdout()?);
    config::migrate();
    let mut minimal = minimal_override || config::minimal();
    platform::install_shutdown_handlers()?;
    terminal::enable_raw_mode()?;
    // Declared before the guard so it drops after it: a failure to stop mpv is
    // then reported on the user's screen.
    let mut player: Option<mpv::Player> = None;
    let _terminal = Terminal;
    // Native single-line paste arrives as keys; don't enable an emulator
    // mode that needs a reset write after the output queue has filled.
    let mut frame = ENTER.to_vec();
    let mut written = 0;
    let (send_event, events) = mpsc::sync_channel(1);
    // The reader touches the terminal only when asked for the next event, so
    // it can't take an installer's (or sudo's) input.
    let (ask, asked) = mpsc::sync_channel(1);
    let mut reading = false;
    // Crossterm's Mio reader can spin on a hung-up tty. Keep it off the
    // cleanup thread and don't join it on exit. Only this thread reads keys.
    thread::Builder::new().spawn(move || {
        while asked.recv().is_ok() {
            let event = event::read();
            let failed = event.is_err();
            if send_event.send(event).is_err() || failed {
                break;
            }
        }
    })?;
    let mut input: Option<String> = None;
    // Keys awaiting their release; only Windows needs them.
    let mut held = Vec::new();
    // When the confirm prompt was fully written.
    let mut confirm_shown: Option<Instant> = None;
    let mut input_error: Option<String> = None;
    let mut last_input: Option<String> = None;
    let mut preflight: Option<(Check, Instant)> = None;
    let mut intro = source.is_none();
    if let Some(source) = source {
        match source.into_string() {
            Ok(text) => {
                last_input = Some(text.clone());
                start_check(text, &mut preflight, &mut input_error);
            }
            Err(_) => input_error = Some("Check the local file path".into()),
        }
    }
    // The Recent screen while it is open.
    let mut recent: Option<view::Recent> = None;
    let mut sound = Sound {
        volume: config::volume(),
        muted: false,
        repeat: Repeat::Off,
    };
    // A short-lived message and when it goes.
    let mut note: Option<(String, Instant)> = None;
    let mut status = Status {
        message: "Ready",
        ..Default::default()
    };
    let mut last = String::new();
    let mut size = (0, 0);
    // Selected queue row while the queue is open.
    let mut selected: Option<usize> = None;
    let mut requested = HashSet::new();
    let mut requested_count = 0;
    let mut help = false;
    // The last minimal mode toggle could not be saved.
    let mut unsaved = false;
    let started = Instant::now();
    let animation = view::intro::pick();
    let mut beat = Duration::ZERO;
    while !platform::shutdown_requested() && !platform::terminal_gone() {
        let mut delay = Duration::from_millis(50);
        if let Some(p) = &mut player {
            match p.event() {
                Ok(Some(event)) => {
                    // The order changed: fetch the queue titles again.
                    if event["request_id"] == ORDER_ID {
                        requested_count = 0;
                    }
                    status.update(event);
                    delay = Duration::ZERO;
                }
                Ok(None) => (),
                Err(error) => {
                    let message = match error.kind() {
                        io::ErrorKind::TimedOut if status.link => {
                            "Loading timed out; check link and network"
                        }
                        io::ErrorKind::TimedOut => "Loading timed out; retry file",
                        io::ErrorKind::InvalidInput if status.link => {
                            "Cannot load link; check URL and yt-dlp"
                        }
                        io::ErrorKind::InvalidInput => "Cannot load file; check audio format",
                        io::ErrorKind::InvalidData => "Lost mpv; retry file",
                        _ => {
                            let lost = lost_mpv(error);
                            return Err(match p.record_output() {
                                Ok(()) => lost,
                                Err(error) => {
                                    io::Error::other(format!("{lost}; failed to stop mpv: {error}"))
                                }
                            });
                        }
                    };
                    let reason = p.reason(&error.to_string());
                    log::event(&format!("{message}: {reason}"));
                    let stopped = p.record_output();
                    status.save_position(true);
                    stopped?;
                    player = None;
                    status.loaded = false;
                    status.message = message;
                    status.reason = reason;
                }
            }
        }
        if let Some((result, _)) = &preflight {
            let checked = match result.try_recv() {
                Ok(checked) => Some(checked),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Cannot check file; retry".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(checked) = checked {
                preflight = None;
                match checked {
                    Ok((source, labels, origin)) => {
                        let link = matches!(&source, Source::Link(_));
                        status.save_position(true);
                        mpv::Player::stop(&mut player)?;
                        selected = None;
                        requested_count = 0;
                        note = None;
                        let position = origin
                            .as_ref()
                            .filter(|origin| origin.playlist.is_none())
                            .and_then(|origin| history::position(&origin.source));
                        status = Status {
                            labels,
                            link,
                            origin,
                            looping: sound.repeat == Repeat::All,
                            resume: position,
                            stored: position,
                            ..Default::default()
                        };
                        log_tools(system_tools);
                        // mpv starts without yt-dlp and then can't load the link.
                        if link && tools::resolve("yt-dlp", system_tools).is_none() {
                            let mpv = tools::resolve("mpv", system_tools).is_none();
                            status.offer = Some(install::Offer::new(mpv, true, system_tools));
                        } else {
                            match mpv::Player::open(source, system_tools, sound, debug) {
                                Ok(p) => player = Some(p),
                                Err(mpv::OpenError::Missing) => {
                                    status.offer =
                                        Some(install::Offer::new(true, false, system_tools));
                                }
                                Err(mpv::OpenError::Failed(reason)) => {
                                    log::event(&format!("cannot start mpv: {reason}"));
                                    status.message = "Cannot start mpv; check installation";
                                    status.reason = reason;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        log::event(&format!("input rejected: {error}"));
                        input_error = Some(error);
                    }
                }
            }
        }
        if status.remember()
            && let Some(recent) = &mut recent
        {
            recent.reload(history::load());
        }
        if let Some(at) = status.take_resume()
            && let Some(p) = &mut player
        {
            p.command(serde_json::json!(["seek", at, "absolute"]))
                .map_err(lost_mpv)?;
            let text = format!("Resumed at {} · b start over", clock(at as f64));
            note = Some((text, Instant::now() + Duration::from_secs(5)));
        }
        status.save_position(false);
        if note
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            note = None;
        }
        let (columns, rows) = view::terminal_size();
        // The terminal may have rewrapped what is on screen: draw it again.
        if size != (columns, rows) {
            size = (columns, rows);
            last.clear();
        }
        let count = status.count as usize;
        if count < 2 {
            selected = None;
        }
        selected = selected.map(|row| row.min(count - 1));
        let window = selected.map(|row| view::window(row, count, rows));
        // A changed length means the indices moved: forget what was fetched.
        if requested_count != count {
            requested_count = count;
            requested.clear();
            status.queue.clear();
        }
        // Ask only after a file loaded, when a link's list has been expanded.
        if let (Some(window), Some(p), true) = (window.clone(), &mut player, status.loaded) {
            for index in window {
                if requested.insert(index) {
                    let property = format!("playlist/{index}/title");
                    p.send(
                        serde_json::json!(["get_property", property]),
                        TITLE_ID + index as u64,
                    )
                    .map_err(lost_mpv)?;
                }
            }
        }
        if status.failed() {
            status.failed_at.get_or_insert_with(Instant::now);
        }
        intro &= !minimal
            && animation.is_some_and(|which| started.elapsed() < view::intro::duration(which));
        if !status.paused {
            beat = started.elapsed();
        }
        let screen = view::Screen {
            status: &status,
            input: input.as_deref(),
            checking: preflight.as_ref().map(|(_, since)| since.elapsed()),
            active: player.is_some(),
            error: input_error.as_deref(),
            replay: (status.ended() || status.offer.is_some()) && last_input.is_some(),
            last_input: last_input.as_deref(),
            selected,
            help,
            recent: recent.as_ref(),
            minimal,
            unsaved,
            muted: sound.muted,
            repeat: sound.repeat,
            note: note.as_ref().map(|(text, _)| text.as_str()),
            intro: animation
                .filter(|_| intro)
                .map(|which| (which, started.elapsed())),
            beat,
        };
        let lines = screen.render(columns, rows, color);
        // Repaint in place: each line erases its own leftovers, and whatever a
        // longer frame left below goes after the last one. Nothing is blanked first.
        let mut text = lines.join("\x1b[K\r\n") + "\x1b[K\x1b[J";
        // Only the input screen shows the cursor. Writing its line last lets the
        // terminal place it after the typed text, whatever the character widths.
        if input.is_some()
            && let Some(row) = lines.iter().position(|line| line.starts_with("   File: "))
        {
            text.push_str(&format!("\x1b[{};1H{}\x1b[?25h", row + 1, lines[row]));
        }
        // Keep at most one frame in flight. Finish it before rendering the
        // latest state, since it can end mid-escape or mid-UTF-8 character.
        if text != last && written == frame.len() {
            frame.clear();
            // Synchronized output shows the frame at once where supported.
            write!(frame, "\x1b[?2026h\x1b[?25l\x1b[H{text}\x1b[?2026l")?;
            written = 0;
            last.clone_from(&text);
        }
        if written < frame.len() {
            written += platform::write_stdout(&frame[written..])?;
            if written > 0 && frame.starts_with(ENTER) {
                ENTERED.store(true, Ordering::Relaxed);
            }
        }
        // A terminal may take a large frame in pieces (1 KiB on a macOS PTY):
        // send the rest soon, not after the next input poll.
        if written < frame.len() {
            delay = delay.min(Duration::from_millis(5));
        }
        // About 30 frames a second, only while the startup animation runs.
        if intro {
            delay = delay.min(Duration::from_millis(33));
        }
        #[cfg(debug_assertions)]
        if status.loaded && std::env::var_os("GROOVY_CLI_DEBUG_PANIC").is_some() {
            panic!("debug panic");
        }
        if status.offer.as_ref().is_some_and(|offer| offer.confirm)
            && written == frame.len()
            && text == last
        {
            confirm_shown.get_or_insert_with(Instant::now);
        }
        if !reading {
            reading = ask.send(()).is_ok();
        }
        let event = match events.recv_timeout(delay) {
            Ok(event) => {
                reading = false;
                event?
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let key = match event {
            Event::Key(key) if pressed(key, &mut held) => key,
            Event::Paste(text) => {
                intro = false;
                if let Some(input) = &mut input {
                    input.push_str(&text);
                }
                if let Some(recent) = &mut recent {
                    recent.confirm = false;
                }
                continue;
            }
            // The size may be back to what it was by now, after the terminal
            // already rewrapped or scrolled the screen.
            Event::Resize(..) => {
                last.clear();
                continue;
            }
            _ => continue,
        };
        intro = false;
        // In raw mode Ctrl-C arrives as a key, not as SIGINT.
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            break;
        }
        if let Some(offer) = status.offer.as_mut().filter(|offer| offer.confirm) {
            offer.confirm = false;
            let chord = KeyModifiers::CONTROL | KeyModifiers::ALT;
            if !matches!(key.code, KeyCode::Char('y' | 'Y'))
                || key.modifiers.intersects(chord)
                || confirm_shown.is_none_or(|shown| shown.elapsed() < CONFIRM_DELAY)
            {
                continue;
            }
            // Finish the frame in flight, then give the child an ordinary,
            // blocking terminal.
            let deadline = Instant::now() + Duration::from_millis(500);
            while written < frame.len() && Instant::now() < deadline {
                written += platform::write_stdout(&frame[written..])?;
                thread::sleep(Duration::from_millis(1));
            }
            // The installer and sudo talk on the user's screen.
            leave_screen();
            terminal::disable_raw_mode()?;
            drop(stdout.take());
            offer.done = Some(offer.run());
            // A hung-up terminal would never finish polling below.
            if platform::shutdown_requested() || platform::terminal_gone() {
                break;
            }
            stdout = Some(platform::nonblocking_stdout()?);
            terminal::enable_raw_mode()?;
            // Don't replay what was typed during the install.
            drain_input(&mut held)?;
            held.clear();
            // Back to the app, which reports the result; the installer's output
            // stays on the user's screen.
            frame = ENTER.to_vec();
            written = 0;
            last.clear();
            continue;
        }
        if let Some(list) = &mut recent {
            let chord = key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if list.confirm {
                list.confirm = false;
                if matches!(key.code, KeyCode::Char('y' | 'Y')) && !chord {
                    history::clear();
                    list.reload(Vec::new());
                }
                continue;
            }
            match key.code {
                KeyCode::Char('q' | 'Q') => break,
                KeyCode::Char('m' | 'M') => {
                    minimal = !minimal;
                    unsaved = config::remember_minimal(minimal).is_err();
                }
                KeyCode::Char('r' | 'R') | KeyCode::Esc => recent = None,
                KeyCode::Up => list.selected = list.selected.saturating_sub(1),
                KeyCode::Down => {
                    list.selected = (list.selected + 1).min(list.entries.len().saturating_sub(1));
                }
                KeyCode::Char('d' | 'D') if !list.entries.is_empty() => {
                    let entry = list.entries.remove(list.selected);
                    history::remove(&entry.source);
                    list.selected = list.selected.min(list.entries.len().saturating_sub(1));
                }
                KeyCode::Char('x' | 'X') => list.confirm = !list.entries.is_empty(),
                // The same checks as typed input.
                KeyCode::Enter if !list.entries.is_empty() => {
                    let text = list.entries.swap_remove(list.selected).source;
                    recent = None;
                    input_error = None;
                    last_input = Some(text.clone());
                    start_check(text, &mut preflight, &mut input_error);
                }
                _ => (),
            }
            continue;
        }
        match (&mut input, key.code) {
            (None, KeyCode::Char('q' | 'Q')) => break,
            (None, KeyCode::Char('h' | 'H')) => help = !help,
            (None, KeyCode::Char('m' | 'M')) => {
                minimal = !minimal;
                unsaved = config::remember_minimal(minimal).is_err();
            }
            (None, KeyCode::Char('r' | 'R')) => {
                help = false;
                selected = None;
                recent = Some(view::Recent {
                    entries: history::load(),
                    ..Default::default()
                });
            }
            (None, KeyCode::Esc) if help => help = false,
            // Help hides the screen, so no other key may act on it.
            (None, _) if help => (),
            (None, KeyCode::Char(c @ ('+' | '=' | '-' | '0'))) => {
                let mut saved = true;
                if c == '0' {
                    sound.muted = !sound.muted;
                } else {
                    sound.muted = false;
                    sound.volume = if c == '-' {
                        sound.volume.saturating_sub(5)
                    } else {
                        (sound.volume + 5).min(100)
                    };
                    saved = config::remember_volume(sound.volume).is_ok();
                }
                if let Some(p) = &mut player {
                    if c != '0' {
                        p.command(serde_json::json!(["set_property", "volume", sound.volume]))
                            .map_err(lost_mpv)?;
                    }
                    p.command(serde_json::json!(["set_property", "mute", sound.muted]))
                        .map_err(lost_mpv)?;
                }
                let text = if sound.muted {
                    "Muted · 0 to unmute".into()
                } else {
                    let unsaved = if saved { "" } else { " (not saved)" };
                    format!("Volume {}%{unsaved}", sound.volume)
                };
                note = Some((text, Instant::now() + Duration::from_secs(2)));
            }
            (None, KeyCode::Char('z' | 'Z')) if status.loaded && status.count > 1 => {
                if let Some(p) = &mut player {
                    status.shuffled = !status.shuffled;
                    let (command, text) = if status.shuffled {
                        ("playlist-shuffle", "Shuffle on")
                    } else {
                        ("playlist-unshuffle", "Shuffle off")
                    };
                    // Positions no longer say which track was first.
                    status.first = Some(u64::MAX);
                    p.command(serde_json::json!([command])).map_err(lost_mpv)?;
                    p.send(serde_json::json!(["get_property", "playlist"]), ORDER_ID)
                        .map_err(lost_mpv)?;
                    note = Some((text.into(), Instant::now() + Duration::from_secs(2)));
                }
            }
            (None, KeyCode::Char('o' | 'O')) => {
                let (repeat, text) = match sound.repeat {
                    Repeat::Off => (Repeat::All, "Repeat all"),
                    Repeat::All => (Repeat::One, "Repeat one"),
                    Repeat::One => (Repeat::Off, "Repeat off"),
                };
                sound.repeat = repeat;
                status.looping = repeat == Repeat::All;
                if let Some(p) = &mut player {
                    for (name, value) in repeat.loops() {
                        p.command(serde_json::json!(["set_property", name, value]))
                            .map_err(lost_mpv)?;
                    }
                }
                note = Some((text.into(), Instant::now() + Duration::from_secs(2)));
            }
            (None, KeyCode::Char('b' | 'B')) if status.loaded && status.seekable => {
                if let Some(p) = &mut player {
                    p.command(serde_json::json!(["seek", 0, "absolute"]))
                        .map_err(lost_mpv)?;
                    status.resume = None;
                    status.resumed = false;
                    status.elapsed = 0.0;
                    status.save_position(true);
                    note = None;
                }
            }
            (None, KeyCode::Char('l' | 'L')) if preflight.is_none() => {
                input_error = None;
                input = Some(String::new());
            }
            (None, KeyCode::Char('s' | 'S')) if player.is_some() || preflight.is_some() => {
                preflight = None;
                input_error = None;
                status.save_position(true);
                mpv::Player::stop(&mut player)?;
                note = None;
                let previous = if status.ended() || status.message.is_empty() {
                    let title = status.display_title();
                    if title.is_empty() {
                        status.previous
                    } else {
                        title.to_owned()
                    }
                } else {
                    String::new()
                };
                status = Status {
                    previous,
                    message: "Stopped",
                    ..Default::default()
                };
            }
            (None, KeyCode::Char('i' | 'I')) if preflight.is_none() => {
                if let Some(offer) = &mut status.offer
                    && !offer.commands.is_empty()
                    && offer.done != Some(true)
                    && !drain_input(&mut held)?
                {
                    offer.confirm = true;
                    confirm_shown = None;
                }
            }
            (None, KeyCode::Char(' '))
                if (status.ended() || status.offer.is_some()) && preflight.is_none() =>
            {
                let Some(text) = last_input.clone() else {
                    continue;
                };
                input_error = None;
                start_check(text, &mut preflight, &mut input_error);
            }
            (None, KeyCode::Tab) if status.count > 1 => {
                selected = match selected {
                    Some(_) => None,
                    None => Some(status.position.unwrap_or_default() as usize),
                };
            }
            (None, KeyCode::Esc) => selected = None,
            (None, KeyCode::Up) => selected = selected.map(|row| row.saturating_sub(1)),
            (None, KeyCode::Down) => selected = selected.map(|row| row + 1),
            (None, code) => {
                let command = match code {
                    KeyCode::Char(' ') if status.loaded => serde_json::json!(["cycle", "pause"]),
                    KeyCode::Left if status.loaded && status.seekable => {
                        serde_json::json!(["seek", -5, "relative"])
                    }
                    KeyCode::Right if status.loaded && status.seekable => {
                        serde_json::json!(["seek", 5, "relative"])
                    }
                    KeyCode::Char('n' | 'N') if status.can_next() => {
                        serde_json::json!(["playlist-next", "weak"])
                    }
                    KeyCode::Char('p' | 'P') if status.can_previous() => {
                        serde_json::json!(["playlist-prev", "weak"])
                    }
                    KeyCode::Enter if selected.is_some() => {
                        serde_json::json!(["playlist-play-index", selected])
                    }
                    _ => continue,
                };
                if let Some(p) = &mut player {
                    input_error = None;
                    p.command(command).map_err(lost_mpv)?;
                }
            }
            (Some(_), KeyCode::Esc) => input = None,
            (Some(text), KeyCode::Backspace) => {
                text.pop();
            }
            (Some(text), KeyCode::Char(c)) if !c.is_control() => text.push(c),
            (Some(_), KeyCode::Enter) => {
                let text = input.take().unwrap();
                last_input = Some(text.clone());
                start_check(text, &mut preflight, &mut input_error);
            }
            _ => (),
        }
    }
    status.save_position(true);
    mpv::Player::stop(&mut player)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unpressed_char_releases_are_typed() {
        use KeyEventKind::{Press, Release};
        let mut held = Vec::new();
        let mut key = |kind, c| accept_key(kind, KeyCode::Char(c), &mut held);
        assert!(key(Release, 'é')); // Alt code: no press.
        assert!(key(Press, 'a') && key(Press, 'a') && key(Press, 'b'));
        assert!(!key(Release, 'a') && !key(Release, 'b'));
        assert!(key(Press, '!'));
        assert!(!key(Release, '1')); // Shift was let go first.
        assert!(key(Release, 'é'));
        assert!(!accept_key(Release, KeyCode::Enter, &mut held));
    }

    #[test]
    fn playlist_may_start_with_a_byte_order_mark() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"RIFF\0\0\0\0WAVE").unwrap();
        let list = dir.path().join("list.m3u");
        std::fs::write(&list, "\u{feff}a.wav\r\n").unwrap();
        assert!(matches!(local_input(&list).unwrap().0, Source::Files(files) if files.len() == 1));
    }

    #[test]
    fn a_stalled_preflight_can_be_abandoned() {
        let bound = Duration::from_secs(3);
        let (started, active) = mpsc::channel();
        let (release, stalled) = mpsc::channel();
        let (finish, finished) = mpsc::channel();
        let result = check_input(move || {
            started.send(()).unwrap();
            // Stand in for a stalled filesystem call, with a failure deadline.
            stalled.recv_timeout(bound).unwrap();
            finish.send(()).unwrap();
            Ok((Source::Files(Vec::new()), Vec::new(), None))
        })
        .unwrap();
        active.recv_timeout(bound).unwrap();
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(result); // Exercise the exit path while the job is still stalled.
        release.send(()).unwrap();
        finished.recv_timeout(bound).unwrap();
    }
}
