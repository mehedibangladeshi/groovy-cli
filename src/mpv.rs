use crate::platform::{self, Endpoint, IpcStream, Process};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

const LOAD_ID: u64 = 1;
const MAX_FRAME: usize = 64 * 1024;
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
const DEBUG_LINK_TIMEOUT_ENV: &str = "GROOVY_DEBUG_LINK_TIMEOUT_MS";

// Returns (initial load, each later item) waits for a link.
fn link_timeouts(debug_override: Option<Duration>) -> (Duration, Duration) {
    match debug_override {
        Some(wait) => (wait, wait),
        None => (LINK_LIST_TIMEOUT, LINK_TIMEOUT),
    }
}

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
    File(File),
    Link(String),
}

impl From<crate::Source> for Source {
    fn from(source: crate::Source) -> Self {
        match source {
            crate::Source::File(file) => Self::File(file),
            crate::Source::Link(url) => Self::Link(url),
        }
    }
}

pub struct Player {
    process: Process,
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
    pub fn open(sources: Vec<Source>) -> io::Result<Self> {
        let endpoint = Endpoint::new()?;
        let mut files = Vec::new();
        let mut url = None;
        for source in sources {
            match source {
                Source::File(file) if url.is_none() => files.push(file),
                Source::Link(link) if url.is_none() && files.is_empty() => url = Some(link),
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        Self::with_command(url, files, endpoint)
    }

    fn with_command(url: Option<String>, files: Vec<File>, endpoint: Endpoint) -> io::Result<Self> {
        let mut command = platform::player_command()?;
        let link = url.is_some();
        let (initial_timeout, load_timeout) = if link {
            link_timeouts(debug_link_timeout())
        } else {
            (FILE_TIMEOUT, FILE_TIMEOUT)
        };
        let ytdl = platform::ytdl_option(endpoint.dir());
        if link {
            // Some of these options are unknown to older mpv, which lacks the scripts
            // too. Unknown command-line options are fatal; in an included file they aren't.
            let optional = endpoint.dir().join("optional.conf");
            std::fs::write(&optional, OPTIONAL_LINK_OPTIONS)?;
            command.arg(format!("--include={}", optional.display()));
            command.args([
                "--no-config",
                "--load-scripts=yes",
                "--osc=no",
                "--load-stats-overlay=no",
                "--load-auto-profiles=no",
                "--resume-playback=no",
                "--no-terminal",
                "--input-terminal=no",
                "--no-video",
                "--idle=yes",
                "--prefetch-playlist=no",
                "--autoload-files=no",
                "--ytdl=yes",
                "--ytdl-format=bestaudio/best",
                // yes-playlist= drops mpv's --no-playlist, so a video+list link queues the list.
                "--ytdl-raw-options=ignore-config=,no-cache-dir=,yes-playlist=",
                ytdl.as_str(),
            ]);
        } else {
            command.args([
                "--no-config",
                "--load-scripts=no",
                "--resume-playback=no",
                "--ytdl=no",
                "--no-terminal",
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
        command
            .arg(format!("--input-ipc-server={}", endpoint.path().display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (play, held) = match url {
            Some(url) => (vec![url], Vec::new()),
            None => platform::pass_files(&mut command, files)?,
        };
        let process = Process::spawn(command)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let socket = loop {
            if let Ok(socket) = endpoint.connect(&process) {
                break socket;
            }
            if process.exited()? || Instant::now() >= deadline {
                return Err(io::Error::other("mpv startup failed"));
            }
            thread::sleep(Duration::from_millis(20));
        };
        let mut player = Self {
            process,
            _endpoint: endpoint,
            _files: held,
            socket: BufReader::new(socket),
            frame: Vec::new(),
            load_deadline: Some(Instant::now() + initial_timeout),
            load_timeout,
            link,
            loaded: false,
        };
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
            player.command(json!(["observe_property", id, property]))?;
        }
        if play.len() == 1 {
            player.send(json!(["loadfile", play[0], "replace"]), LOAD_ID)?;
        } else {
            // Stage the entire mpv queue before playback, even for very short files.
            let mut batch = Vec::new();
            for source in play {
                encode(&mut batch, json!(["loadfile", source, "append"]), LOAD_ID)?;
            }
            encode(&mut batch, json!(["playlist-play-index", 0]), LOAD_ID)?;
            player.socket.get_mut().write_all(&batch)?;
        }
        Ok(player)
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

    pub fn get(&mut self, property: String, request_id: u64) -> io::Result<()> {
        self.send(json!(["get_property", property]), request_id)
    }

    fn send(&mut self, command: Value, request_id: u64) -> io::Result<()> {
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
        if self.frame.len() + len > MAX_FRAME {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.frame.extend_from_slice(&bytes[..len]);
        self.socket.consume(len + usize::from(newline.is_some()));
        if newline.is_none() {
            return Ok(None);
        }
        let event: Value = serde_json::from_slice(&self.frame)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.frame.clear();
        if event["request_id"] == LOAD_ID && event["error"] != "success" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mpv rejected file",
            ));
        }
        match event["event"].as_str() {
            Some("start-file") => {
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
            Some("end-file") => self.load_deadline = None,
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
    fn link_initial_load_waits_longer_than_later_items() {
        assert_eq!(
            link_timeouts(None),
            (Duration::from_secs(120), Duration::from_secs(30))
        );
        let fast = Duration::from_millis(3000);
        assert_eq!(link_timeouts(Some(fast)), (fast, fast));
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
