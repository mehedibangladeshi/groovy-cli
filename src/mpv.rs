use crate::{
    log,
    platform::{self, Endpoint, IpcStream, Process},
    tools,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const LOAD_ID: u64 = 1;
const MAX_FRAME: usize = 64 * 1024;
// An oversized one of these is dropped; anything else that big ends the session.
const LOG_MESSAGE: &[u8] = br#"{"event":"log-message""#;
// Bounds on what is logged from a chatty mpv: errors and other messages, per
// queue item and in all.
const ITEM_LINES: [u32; 2] = [20, 30];
const PLAYER_LINES: u32 = 300;
// Failed queue items are counted apart, so noise can't crowd their reasons out.
const PLAYER_FAILURES: u32 = 128;
// Newest bytes kept of what mpv prints.
const OUTPUT_BYTES: usize = 4 * 1024;
const REASON_CHARS: usize = 240;
const FILE_TIMEOUT: Duration = Duration::from_secs(5);
// Each later playlist item's start-file (and a link load without a list).
const LINK_TIMEOUT: Duration = Duration::from_secs(30);
// The initial link load includes yt-dlp list expansion; large lists took ~34s.
const LINK_LIST_TIMEOUT: Duration = Duration::from_secs(120);
// mpv builtin scripts to keep unloaded for links; names vary between releases.
const OPTIONAL_LINK_OPTIONS: &str = "load-console=no
load-osd-console=no
load-commands=no
load-select=no
load-context-menu=no
load-positioning=no
";
// Debug builds only: shortens link waits so the terminal tests stay fast.
const DEBUG_LINK_TIMEOUT_ENV: &str = "GROOVY_CLI_DEBUG_LINK_TIMEOUT_MS";

fn debug_link_timeout() -> Option<Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(DEBUG_LINK_TIMEOUT_ENV)
        .ok()?
        .parse::<u64>()
        .ok()
        .map(Duration::from_millis)
}

// Before a link's first load, keep the list-expansion wait; later start-files re-arm it.
fn start_file_deadline(
    link: bool,
    loaded: bool,
    current: Option<Instant>,
    now: Instant,
    timeout: Duration,
) -> Option<Instant> {
    if !link || loaded || current.is_none() {
        Some(now + timeout)
    } else {
        current
    }
}

pub enum Source {
    Files(Vec<File>),
    Link(String),
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    // The values of mpv's loop-playlist and loop-file.
    pub fn loops(self) -> [(&'static str, &'static str); 2] {
        let value = |on| if on { "inf" } else { "no" };
        [
            ("loop-playlist", value(self == Self::All)),
            ("loop-file", value(self == Self::One)),
        ]
    }
}

// What the user has set, for mpv to start with.
#[derive(Clone, Copy)]
pub struct Sound {
    pub volume: u8,
    pub muted: bool,
    pub repeat: Repeat,
}

// mpv and yt-dlp text. log.rs redacts links that have a scheme; this also hides
// queries and credentials in what is left, and control characters.
fn scrub(text: &str) -> String {
    log::redact(text)
        .split_inclusive(char::is_whitespace)
        .map(|piece| {
            let word = piece.trim_end();
            let space = &piece[word.len()..];
            if word.contains("://") {
                return piece.to_owned();
            }
            if let Some((path, query)) = word.split_once('?')
                && (path.contains('/') || query.contains('='))
            {
                return format!("{path}?***{space}");
            }
            let lower = word.to_ascii_lowercase();
            let secret = lower.split_once('=').is_some_and(|(key, _)| {
                word.contains('&')
                    || [
                        "token", "sig", "key", "auth", "pass", "secret", "session", "cookie",
                    ]
                    .iter()
                    .any(|name| key.contains(name))
            });
            if secret {
                format!("***{space}")
            } else {
                piece.to_owned()
            }
        })
        .collect()
}

// One short line for the screen.
fn brief(text: &str) -> String {
    let text = scrub(text);
    let words: Vec<&str> = text.split_whitespace().collect();
    let text = words.join(" ");
    let text = text.strip_prefix("ERROR: ").unwrap_or(&text);
    text.chars().take(REASON_CHARS).collect()
}

// What mpv and its children print. A thread drains the pipe, so they never wait
// on it, and only the newest bytes are kept.
struct Output {
    bytes: Arc<Mutex<(Vec<u8>, bool)>>,
    closed: mpsc::Receiver<()>,
}

impl Output {
    fn capture(command: &mut Command) -> io::Result<Self> {
        let (mut reader, writer) = io::pipe()?;
        command.stdout(writer.try_clone()?).stderr(writer);
        let bytes = Arc::new(Mutex::new((Vec::new(), false)));
        let (done, closed) = mpsc::sync_channel(1);
        let shared = Arc::clone(&bytes);
        thread::Builder::new().spawn(move || {
            let mut chunk = [0; 1024];
            while let Ok(read @ 1..) = reader.read(&mut chunk) {
                let Ok(mut kept) = shared.lock() else { break };
                kept.0.extend_from_slice(&chunk[..read]);
                let excess = kept.0.len().saturating_sub(OUTPUT_BYTES);
                if excess > 0 {
                    kept.0.drain(..excess);
                    kept.1 = true;
                }
            }
            let _ = done.send(());
        })?;
        Ok(Self { bytes, closed })
    }

    // Whole lines only: a link cut at its start would not be redacted.
    fn text(&self) -> String {
        let Ok(kept) = self.bytes.lock() else {
            return String::new();
        };
        let text = String::from_utf8_lossy(&kept.0);
        let text = if kept.1 {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        } else {
            &text
        };
        text.trim().to_owned()
    }

    // After mpv was stopped; never waits long for a straggler holding the pipe.
    fn last_words(&self) -> String {
        let _ = self.closed.recv_timeout(Duration::from_millis(200));
        let text = self.text();
        if !text.is_empty() {
            log::event(&format!("mpv output: {}", scrub(&text)));
        }
        text
    }
}

pub enum OpenError {
    // There is no mpv to run.
    Missing,
    // Why it did not start, fit for the screen.
    Failed(String),
}

fn failed(step: &str, error: io::Error) -> OpenError {
    OpenError::Failed(brief(&format!("{step}: {error}")))
}

// What mpv has said about the current queue item.
#[derive(Default)]
struct Trouble {
    ytdl: Option<String>,
    mpv: Option<String>,
    file: Option<String>,
    // The item ended with an error.
    ended: bool,
    // Logged messages: errors and others for this item, and all of them.
    lines: [u32; 2],
    total: u32,
    failures: u32,
    last: String,
}

impl Trouble {
    fn next_item(&mut self) {
        *self = Self {
            total: self.total,
            failures: self.failures,
            last: std::mem::take(&mut self.last),
            ..Default::default()
        };
    }

    fn message(&mut self, event: &Value) {
        let field = |name: &str| event[name].as_str().unwrap_or_default().trim();
        let (level, prefix, text) = (field("level"), field("prefix"), field("text"));
        let error = matches!(level, "error" | "fatal");
        if error {
            if text.starts_with("ERROR:") {
                self.ytdl.get_or_insert_with(|| text.to_owned());
            } else {
                self.mpv.get_or_insert_with(|| text.to_owned());
            }
        }
        let kind = usize::from(!error);
        let line = format!("mpv {level} [{prefix}] {text}");
        if line != self.last && self.lines[kind] < ITEM_LINES[kind] && self.total < PLAYER_LINES {
            self.lines[kind] += 1;
            self.total += 1;
            log::event(&scrub(&line));
            self.last = line;
        }
    }

    // The most telling of what is known.
    fn reason(&self, output: &str, fallback: &str) -> String {
        let printed = output.lines().find(|line| line.starts_with("ERROR:"));
        let file = self.file.as_deref();
        brief(
            self.ytdl
                .as_deref()
                .or(printed)
                // mpv's "loading failed" says nothing.
                .or(file.filter(|&file| file != "loading failed"))
                .or(self.mpv.as_deref())
                .or(file)
                .unwrap_or(fallback),
        )
    }
}

pub struct Player {
    process: Process,
    output: Output,
    trouble: Trouble,
    // Inside an oversized log message.
    skipping: bool,
    _endpoint: Endpoint,
    // Files mpv opens by path, locked while it runs (Windows playlists).
    _files: Vec<File>,
    socket: BufReader<IpcStream>,
    frame: Vec<u8>,
    load_deadline: Option<Instant>,
    load_timeout: Duration,
    link: bool,
    // A file has loaded at least once; list expansion has finished.
    loaded: bool,
}

impl Player {
    pub fn open(
        source: Source,
        system_tools: bool,
        sound: Sound,
        debug: bool,
    ) -> Result<Self, OpenError> {
        let mpv = tools::resolve("mpv", system_tools).ok_or(OpenError::Missing)?;
        let endpoint = Endpoint::new().map_err(|e| failed("cannot create the IPC endpoint", e))?;
        let mut command =
            platform::player_command(mpv).map_err(|e| failed("cannot use mpv's folder", e))?;
        let link = matches!(&source, Source::Link(_));
        let (initial_timeout, load_timeout) = if link {
            debug_link_timeout().map_or((LINK_LIST_TIMEOUT, LINK_TIMEOUT), |wait| (wait, wait))
        } else {
            (FILE_TIMEOUT, FILE_TIMEOUT)
        };
        if link {
            let ytdlp = tools::resolve("yt-dlp", system_tools)
                .ok_or_else(|| OpenError::Failed("yt-dlp disappeared before playback".into()))?;
            // ytdl_hook splits this option into executable candidates using
            // the platform path-list separator, not the path component separator.
            let separator = if cfg!(windows) { ';' } else { ':' };
            let ytdlp = ytdlp
                .to_str()
                .filter(|path| !path.contains(separator))
                .ok_or_else(|| OpenError::Failed("yt-dlp path cannot be passed to mpv".into()))?;
            // -append takes one key/value pair; commas in paths are not list delimiters.
            command.arg(format!("--script-opts-append=ytdl_hook-ytdl_path={ytdlp}"));
            // Some of these options are unknown to older mpv, which lacks the scripts
            // too. Unknown command-line options are fatal; in an included file they aren't.
            let optional = endpoint.dir().join("optional.conf");
            std::fs::write(&optional, OPTIONAL_LINK_OPTIONS)
                .map_err(|e| failed("cannot write mpv settings", e))?;
            command.arg(format!("--include={}", optional.display()));
            command.args([
                "--no-config",
                "--load-scripts=yes",
                "--osc=no",
                "--load-stats-overlay=no",
                "--load-auto-profiles=no",
                "--resume-playback=no",
                // Errors only, on a pipe: the reason if mpv can't start.
                "--quiet",
                "--msg-level=all=error",
                "--input-terminal=no",
                "--no-video",
                "--idle=yes",
                "--prefetch-playlist=no",
                "--autoload-files=no",
                "--ytdl=yes",
                "--ytdl-format=bestaudio/best",
                // yes-playlist= drops mpv's --no-playlist, so a video+list link queues the list.
                "--ytdl-raw-options=ignore-config=,no-cache-dir=,yes-playlist=",
            ]);
            // System Deno is already on PATH; don't pass a newer yt-dlp flag
            // to a possibly older system yt-dlp unless a private path is needed.
            if !system_tools && let Some(deno) = tools::private("deno") {
                let deno = deno
                    .to_str()
                    .ok_or_else(|| OpenError::Failed("deno path cannot be passed to mpv".into()))?;
                command.arg(format!("--ytdl-raw-options-append=js-runtimes=deno:{deno}"));
            }
        } else {
            command.args([
                "--no-config",
                "--load-scripts=no",
                "--resume-playback=no",
                "--ytdl=no",
                // Errors only, on a pipe: the reason if mpv can't start.
                "--quiet",
                "--msg-level=all=error",
                "--input-terminal=no",
                "--no-video",
                "--idle=yes",
                "--prefetch-playlist=no",
                "--access-references=no",
                "--autoload-files=no",
                // Don't let file contents select mpv's playlist demuxer, or let
                // libavformat open nested streams. mpv supplies the file itself.
                "--demuxer=lavf",
                "--demuxer-lavf-o=protocol_whitelist=none",
                "--demuxer-lavf-o-append=format_whitelist=mp3,flac,wav,aac,ogg,mov,mp4,m4a,3gp,3g2,mj2,aiff,matroska,webm",
            ]);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("GROOVY_CLI_DEBUG_NULL_AUDIO").is_some_and(|value| value == "1") {
            command.arg("--ao=null");
        }
        command.arg(format!("--volume={}", sound.volume));
        if sound.muted {
            command.arg("--mute=yes");
        }
        for (option, value) in sound.repeat.loops() {
            command.arg(format!("--{option}={value}"));
        }
        command
            .arg(format!("--input-ipc-server={}", endpoint.path().display()))
            .stdin(Stdio::null());
        let output =
            Output::capture(&mut command).map_err(|e| failed("cannot read mpv's output", e))?;
        let (play, held) = match source {
            Source::Link(url) => (vec![url], Vec::new()),
            Source::Files(files) => platform::pass_files(&mut command, files)
                .map_err(|e| failed("cannot pass files to mpv", e))?,
        };
        let mut process = Process::spawn(command).map_err(|e| failed("cannot run mpv", e))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let socket = loop {
            let error = match endpoint.connect(&process) {
                Ok(socket) => break socket,
                Err(error) => error,
            };
            let exited = process
                .exited()
                .map_err(|e| failed("cannot watch mpv", e))?;
            if exited || Instant::now() >= deadline {
                log::event(&format!("cannot connect to mpv: {error}"));
                let _ = process.stop();
                let printed = output.last_words();
                let line = printed.lines().next().unwrap_or_default();
                let cause = match process.status().filter(|_| exited) {
                    Some(status) => format!("mpv stopped while starting ({status})"),
                    None => "mpv did not answer within 3 s".into(),
                };
                let reason = if line.is_empty() {
                    cause
                } else {
                    format!("{cause}: {line}")
                };
                return Err(OpenError::Failed(brief(&reason)));
            }
            thread::sleep(Duration::from_millis(20));
        };
        let mut player = Self {
            process,
            output,
            trouble: Trouble::default(),
            skipping: false,
            _endpoint: endpoint,
            _files: held,
            socket: BufReader::new(socket),
            frame: Vec::new(),
            load_deadline: Some(Instant::now() + initial_timeout),
            load_timeout,
            link,
            loaded: false,
        };
        player
            .start(play, debug)
            .map_err(|e| failed("cannot talk to mpv", e))?;
        Ok(player)
    }

    fn start(&mut self, play: Vec<String>, debug: bool) -> io::Result<()> {
        let level = if debug { "info" } else { "warn" };
        self.command(json!(["request_log_messages", level]))?;
        for (id, property) in [
            "metadata/by-key/title",
            "media-title",
            "time-pos",
            "duration",
            "pause",
            "seekable",
            "playlist-pos",
            "playlist-count",
            "paused-for-cache",
            "metadata/by-key/ytdl_playlist_title",
        ]
        .iter()
        .enumerate()
        {
            self.command(json!(["observe_property", id, property]))?;
        }
        if play.len() == 1 {
            self.send(json!(["loadfile", play[0], "replace"]), LOAD_ID)?;
        } else {
            // Stage the entire mpv queue before playback, even for very short files.
            let mut batch = Vec::new();
            for source in play {
                encode(&mut batch, json!(["loadfile", source, "append"]), LOAD_ID)?;
            }
            encode(&mut batch, json!(["playlist-play-index", 0]), LOAD_ID)?;
            self.socket.get_mut().write_all(&batch)?;
        }
        Ok(())
    }

    // Why the current item can't play, fit for the screen.
    pub fn reason(&self, fallback: &str) -> String {
        self.trouble.reason(&self.output.text(), fallback)
    }

    // Stops mpv and records what it printed.
    pub fn record_output(&mut self) {
        let _ = self.process.stop();
        self.output.last_words();
    }

    pub fn stop(player: &mut Option<Self>) -> io::Result<()> {
        if let Some(mut player) = player.take() {
            player.process.stop()?;
        }
        Ok(())
    }

    pub fn command(&mut self, command: Value) -> io::Result<()> {
        self.send(command, 0)
    }

    pub(crate) fn send(&mut self, command: Value, request_id: u64) -> io::Result<()> {
        let mut bytes = Vec::new();
        encode(&mut bytes, command, request_id)?;
        self.socket.get_mut().write_all(&bytes)
    }

    pub fn event(&mut self) -> io::Result<Option<Value>> {
        if self.load_deadline.is_some_and(|t| Instant::now() >= t) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // One buffer fill and at most one message before checking terminal input.
        let bytes = match self.socket.fill_buf() {
            Ok([]) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        };
        let newline = bytes.iter().position(|&c| c == b'\n');
        let len = newline.unwrap_or(bytes.len());
        if !self.skipping && self.frame.len() + len > MAX_FRAME {
            let start = if self.frame.is_empty() {
                bytes
            } else {
                &self.frame
            };
            if !start.starts_with(LOG_MESSAGE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "mpv's reply is too large",
                ));
            }
            log::event("mpv message too large to log");
            self.skipping = true;
            self.frame.clear();
        }
        if !self.skipping {
            self.frame.extend_from_slice(&bytes[..len]);
        }
        self.socket.consume(len + usize::from(newline.is_some()));
        if newline.is_none() {
            return Ok(None);
        }
        if std::mem::take(&mut self.skipping) {
            return Ok(None);
        }
        let mut event: Value = serde_json::from_slice(&self.frame)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.frame.clear();
        if event["request_id"] == LOAD_ID && event["error"] != "success" {
            let error = event["error"].as_str().unwrap_or("unknown error");
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("mpv rejected it: {error}"),
            ));
        }
        match event["event"].as_str() {
            Some("start-file") => {
                self.trouble.next_item();
                self.load_deadline = start_file_deadline(
                    self.link,
                    self.loaded,
                    self.load_deadline,
                    Instant::now(),
                    self.load_timeout,
                );
            }
            // Keep the deadline while mpv expands a playlist before its next start-file.
            Some("end-file") if event["reason"] == "redirect" => (),
            Some("file-loaded") => {
                self.loaded = true;
                self.load_deadline = None;
            }
            Some("end-file") => {
                self.load_deadline = None;
                if event["reason"] == "error" {
                    self.trouble.ended = true;
                    self.trouble.file = event["file_error"].as_str().map(str::to_owned);
                    let reason = self.reason("mpv gave no reason");
                    // Logged now: the queue may move on and clear the screen.
                    if self.trouble.failures < PLAYER_FAILURES {
                        self.trouble.failures += 1;
                        let file = self.trouble.file.as_deref().unwrap_or("no error");
                        log::event(&format!(
                            "cannot play item: {reason} (mpv: {})",
                            scrub(file)
                        ));
                    }
                    event["groovy_reason"] = reason.into();
                }
            }
            Some("log-message") => {
                self.trouble.message(&event);
                // mpv sends these after the events they explain.
                if self.trouble.ended {
                    event["groovy_reason"] = self.reason("mpv gave no reason").into();
                }
            }
            _ => (),
        }
        Ok(Some(event))
    }
}

fn encode(bytes: &mut Vec<u8>, command: Value, request_id: u64) -> io::Result<()> {
    serde_json::to_writer(
        &mut *bytes,
        &json!({"command": command, "request_id": request_id}),
    )?;
    bytes.push(b'\n');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_text_loses_secrets_without_a_scheme() {
        let text = "url: /v/a?sig=S1 //h.test/x?t=S2 access_token=S3 a=1&b=S4 why? k\x1bey=S5";
        let clean = scrub(text);
        assert_eq!(clean, "url: /v/a?*** //h.test/x?*** *** *** why? ***");
    }

    #[test]
    fn start_file_keeps_initial_deadline_until_first_load() {
        let now = Instant::now();
        let initial = now + Duration::from_secs(120);
        let item = Duration::from_secs(30);
        // Before the first load, the list-expansion wait must not shrink.
        assert_eq!(
            start_file_deadline(true, false, Some(initial), now, item),
            Some(initial)
        );
        // After a loaded item, each later start-file gets the item wait.
        assert_eq!(
            start_file_deadline(true, true, Some(initial), now, item),
            Some(now + item)
        );
        // Local files always get a fresh wait.
        assert_eq!(
            start_file_deadline(false, false, Some(initial), now, FILE_TIMEOUT),
            Some(now + FILE_TIMEOUT)
        );
        // With no deadline pending, a link must always arm one.
        assert_eq!(
            start_file_deadline(true, false, None, now, item),
            Some(now + item)
        );
    }
}
