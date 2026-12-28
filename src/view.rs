//! Full-screen player view: a few lines at the top left, plus an optional queue.
use super::{Status, clock, history::Entry, install::Offer, log, mpv::Repeat};
use crossterm::terminal;
use std::{ops::Range, time::Duration};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub mod intro;

const SPINNER: [&str; 10] = [
    "\u{280b}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283c}", "\u{2834}", "\u{2826}", "\u{2827}",
    "\u{2807}", "\u{280f}",
];
// Animations step every 100 ms; bars and wave go while something moves.
const BARS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const WAVE: [char; 11] = ['▂', '▄', '▆', '▄', '▂', '▁', ' ', ' ', ' ', ' ', ' '];
const STUTTER: [&str; 4] = ["▆▃▇▅▄", "▆▃▇▅▄", "▂▆▃▇▁", "▁▃▁▂▁"];
const WIDTH: usize = 80;
const READY: &str = "Ready · Groovy CLI";
const TAGLINE: &str = "   Your CLI, Your audio.";
const QUEUE_ROWS: usize = 7;
const REASON_ROWS: usize = 4;

// The 16 ANSI colors follow the user's terminal theme.
const PLAIN: &str = "";
const BOLD: &str = "1";
const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const MAGENTA: &str = "35";
const CYAN: &str = "36";

type Line = Vec<(&'static str, String)>;

// One column is left free so a full line never triggers terminal autowrap.
pub fn terminal_size() -> (usize, usize) {
    match terminal::size() {
        Ok((columns, rows)) if columns > 0 && rows > 0 => {
            (usize::from(columns) - 1, usize::from(rows))
        }
        _ => (79, 24),
    }
}

// The queue rows that fit, keeping the selection in view.
pub fn window(selected: usize, count: usize, rows: usize) -> Range<usize> {
    let height = rows.saturating_sub(7).clamp(1, QUEUE_ROWS).min(count);
    let start = selected.saturating_sub(height / 2).min(count - height);
    start..start + height
}

// Terminals disagree on some widths; autowrap is off, so an overlong line clips.
// Summed per grapheme cluster, so that it agrees with where `take` cuts.
fn cells(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

// The leading clusters that fit: never splits a letter from its marks or conjunct.
fn take(text: &str, max: usize) -> String {
    let mut used = 0;
    text.graphemes(true)
        .take_while(|cluster| {
            used += cluster.width();
            used <= max
        })
        .collect()
}

// The trailing clusters that fit.
fn tail(text: &str, max: usize) -> &str {
    let mut used = 0;
    let start = text
        .grapheme_indices(true)
        .rev()
        .take_while(|(_, cluster)| {
            used += cluster.width();
            used <= max
        })
        .last()
        .map_or(text.len(), |(at, _)| at);
    &text[start..]
}

// Cut text to at most `max` cells, ending with … when shortened.
fn truncate(text: &str, max: usize) -> String {
    if cells(text) <= max {
        text.into()
    } else if max < 2 {
        String::new()
    } else {
        format!("{}…", take(text, max - 1))
    }
}

// Words on lines of at most `max` cells, breaking only words that don't fit one.
fn wrap(text: &str, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(line) = lines.last_mut()
            && cells(line) + 1 + cells(word) <= max
        {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        let mut rest = word;
        while !rest.is_empty() {
            let part = take(rest, max);
            if part.is_empty() {
                break;
            }
            rest = &rest[part.len()..];
            lines.push(part);
        }
    }
    lines
}

// Why it failed. Errors are read in full, but the
// reason may not crowd out the rest.
fn failure(message: &str, reason: &str, width: usize) -> Vec<Line> {
    let room = width.saturating_sub(3).max(2);
    let line = |style, text: String| vec![(style, format!("   {text}"))];
    let mut lines: Vec<Line> = wrap(message, room)
        .into_iter()
        .map(|text| line(RED, text))
        .collect();
    let mut why = wrap(reason, room);
    if why.len() > REASON_ROWS {
        why.truncate(REASON_ROWS);
        let last = &mut why[REASON_ROWS - 1];
        *last = format!("{}…", take(last, room - 1));
    }
    lines.extend(why.into_iter().map(|text| line(PLAIN, text)));
    lines
}

fn log_path(columns: usize) -> Vec<Line> {
    let Some(path) = log::path() else {
        return Vec::new();
    };
    let path = format!("Log: {}", log::redact(&path.to_string_lossy()));
    // The whole terminal, not just the text width: a path is best unbroken.
    wrap(&path, columns.saturating_sub(3).max(2))
        .into_iter()
        .map(|text| vec![(DIM, format!("   {text}"))])
        .collect()
}

// Drop control characters (titles are untrusted), cut to the width, add color.
fn paint(line: Line, columns: usize, color: bool) -> String {
    let mut out = String::new();
    let mut left = columns;
    for (style, text) in line {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        let part = take(&clean, left);
        left -= cells(&part);
        if color && !style.is_empty() && !part.is_empty() {
            out.push_str(&format!("\x1b[{style}m{part}\x1b[0m"));
        } else {
            out.push_str(&part);
        }
        if part.len() < clean.len() {
            break;
        }
    }
    out
}

// Box-drawing glyphs are one cell wide, so this counts characters.
fn progress(elapsed: f64, duration: Option<f64>, width: usize) -> Line {
    let Some(total) = duration.filter(|total| *total > 0.0) else {
        return vec![(PLAIN, format!("   {}", clock(elapsed)))];
    };
    let (start, end) = (clock(elapsed), clock(total));
    let bar = width.saturating_sub(start.len() + end.len() + 7);
    let filled = ((elapsed / total).clamp(0.0, 1.0) * bar as f64) as usize;
    let filled = filled.min(bar.saturating_sub(1));
    let mut line = vec![(PLAIN, format!("   {start}  "))];
    if bar >= 4 {
        line.push((CYAN, format!("{}╸", "━".repeat(filled))));
        line.push((DIM, "─".repeat(bar - filled - 1)));
        line.push((PLAIN, "  ".into()));
    } else {
        line.push((PLAIN, "/ ".into()));
    }
    line.push((PLAIN, end));
    line
}

// Hints are listed with a rank; the least important are dropped to fit.
fn hints(mut all: Vec<(u8, &str)>, columns: usize) -> Line {
    let width = |all: &[(u8, &str)]| 1 + all.iter().map(|(_, h)| cells(h) + 2).sum::<usize>();
    while all.len() > 1 && width(&all) > columns {
        let worst = (0..all.len()).max_by_key(|&i| all[i].0).unwrap_or_default();
        all.remove(worst);
    }
    let text: Vec<&str> = all.into_iter().map(|(_, h)| h).collect();
    vec![(DIM, format!("   {}", text.join("  ")))]
}

#[derive(Default)]
pub struct Recent {
    pub entries: Vec<Entry>,
    pub selected: usize,
    // Waiting for `y` to clear everything.
    pub confirm: bool,
}

impl Recent {
    // Keeps the selected entry selected if it is still there.
    pub fn reload(&mut self, entries: Vec<Entry>) {
        let source = self.entries.get(self.selected).map(|e| &e.source);
        let found = entries.iter().position(|e| Some(&e.source) == source);
        self.selected = found.unwrap_or(0);
        self.entries = entries;
    }
}

pub struct Screen<'a> {
    pub status: &'a Status,
    // A player process exists (possibly idle after Finished).
    pub active: bool,
    pub input: Option<&'a str>,
    pub checking: Option<Duration>,
    pub error: Option<&'a str>,
    pub replay: bool,
    pub last_input: Option<&'a str>,
    pub selected: Option<usize>,
    pub recent: Option<&'a Recent>,
    pub help: bool,
    pub minimal: bool,
    pub unsaved: bool,
    pub muted: bool,
    pub repeat: Repeat,
    pub note: Option<&'a str>,
    // The startup animation and the time since launch, while it runs.
    pub intro: Option<(usize, Duration)>,
    // Phase of the playing bars; it stands still while paused.
    pub beat: Duration,
}

impl Screen<'_> {
    pub fn render(&self, columns: usize, rows: usize, color: bool) -> Vec<String> {
        let width = columns.min(WIDTH);
        let help = self.help && self.input.is_none();
        let mut lines = if help {
            self.help(width)
        } else if let Some(recent) = self.recent {
            Self::recent(recent, width, rows)
        } else {
            self.player(width, columns)
        };
        if let Some(selected) = self.selected.filter(|_| !help && self.recent.is_none()) {
            lines.extend(self.queue(selected, width, rows));
        }
        // The logo stays on top, but gives way rather than cut the screen short:
        // first to plain text, then altogether.
        let room = rows.saturating_sub(lines.len());
        let mut logo = intro::wordmark(columns);
        if logo.len() > room {
            logo = vec![intro::NAME.into()];
        }
        let mut animating = false;
        if !self.minimal && logo.len() <= room && columns >= cells(&logo[0]) {
            let block = logo.len() > 1;
            match self.intro {
                Some((which, time)) if block => {
                    lines = intro::frame(which, &logo, time, width);
                    animating = true;
                }
                _ => {
                    let style = if block { MAGENTA } else { BOLD };
                    lines.splice(0..0, logo.into_iter().map(|text| vec![(style, text)]));
                }
            }
        }
        if !help
            && self.recent.is_none()
            && self.input.is_none()
            && self.checking.is_none()
            && self.status.offer.is_none()
            && !self.status.loaded
            && self.status.message == "Ready"
            && !animating
            && rows > lines.len()
            && width >= TAGLINE.len()
        {
            lines.push(vec![(DIM, TAGLINE.into())]);
        }
        // A frame taller than the terminal would scroll it.
        lines.truncate(rows);
        lines
            .into_iter()
            .map(|line| paint(line, columns, color))
            .collect()
    }

    // State on the left, queue position and timer on the right.
    fn header(style: &'static str, state: String, right: String, width: usize) -> Line {
        Self::spread(vec![(style, state)], right, width)
    }

    fn spread(state: Line, right: String, width: usize) -> Line {
        let used: usize = state.iter().map(|(_, text)| cells(text)).sum();
        let gap = width.saturating_sub(used + right.len() + 1).max(2);
        let gap = if right.is_empty() { 0 } else { gap };
        let mut line = vec![(PLAIN, " ".into())];
        line.extend(state);
        line.push((DIM, format!("{}{right}", " ".repeat(gap))));
        line
    }

    // A wait: a travelling wave, or the spinner in minimal mode.
    fn waiting(&self, label: &str, elapsed: Duration) -> Line {
        if self.minimal {
            return vec![(YELLOW, format!("{} {label}", spinner(elapsed)))];
        }
        let step = step(elapsed) % WAVE.len();
        let wave = (0..7).map(|i| WAVE[(i + WAVE.len() - step) % WAVE.len()]);
        vec![(CYAN, wave.collect()), (BOLD, format!("  {label}"))]
    }

    fn title(text: &str, width: usize) -> Line {
        vec![(
            BOLD,
            format!("   {}", truncate(text, width.saturating_sub(3))),
        )]
    }

    fn help(&self, width: usize) -> Vec<Line> {
        let mode = format!(
            "minimal mode: {}{}",
            if self.minimal { "on" } else { "off" },
            if self.unsaved { " (not saved)" } else { "" }
        );
        let mut lines = vec![Self::header(BOLD, "Help".into(), mode, width)];
        for (key, action) in [
            ("l", "open a file or link"),
            ("space", "pause / replay"),
            ("← →", "seek"),
            ("s", "stop"),
            ("n / p", "next / previous track"),
            ("tab", "queue (↑ ↓ select, enter play)"),
            ("r", "recent history"),
            ("m", "minimal mode (remembered)"),
            ("+ - 0", "volume / mute"),
            ("z o b", "shuffle / repeat / start over"),
            ("h / q", "close help / quit"),
        ] {
            lines.push(vec![(BOLD, format!("   {key:<7}")), (PLAIN, action.into())]);
        }
        lines
    }

    // What is switched on, before the queue position if both fit beside `state`;
    // abbreviated when the full words don't.
    fn indicators(&self, state: &str, position: String, width: usize) -> String {
        let repeat = match self.repeat {
            Repeat::Off => None,
            Repeat::All => Some(("repeat all", "rep:all")),
            Repeat::One => Some(("repeat one", "rep:one")),
        };
        let on: Vec<(&str, &str)> = [
            self.status.shuffled.then_some(("shuffle", "shfl")),
            repeat,
            self.muted.then_some(("muted", "mute")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let long: Vec<&str> = on.iter().map(|names| names.0).collect();
        let short: Vec<&str> = on.iter().map(|names| names.1).collect();
        for words in [long.join("  "), short.join(" ")] {
            let gap = if words.contains("  ") { "  " } else { " " };
            let both = format!("{words}{gap}{position}");
            let both = both.trim();
            if cells(state) + both.len() + 3 <= width {
                return both.to_owned();
            }
        }
        position
    }

    // A missing program: the exact commands, never cut off, and how to run them.
    fn offer(&self, offer: &Offer, width: usize, columns: usize) -> Vec<Line> {
        let (style, state) = match offer.done {
            Some(true) => (GREEN, "■ Installed"),
            Some(false) => (RED, "✖ Install failed"),
            None => (RED, "✖ Error"),
        };
        let mut lines = vec![Self::header(style, state.into(), String::new(), width)];
        lines.push(match offer.done {
            Some(true) if offer.private_only => vec![(PLAIN, "   Press space to retry".into())],
            Some(true) => vec![(
                PLAIN,
                "   Press space to retry; if still missing, open a new terminal".into(),
            )],
            _ if offer.private_only => {
                vec![(RED, format!("   Install {} with setup", offer.missing))]
            }
            _ => vec![(RED, format!("   Install {} and check PATH", offer.missing))],
        });
        // An input error and the log path take the place of the details, which are
        // always shown before running anything.
        let error = self.error.filter(|_| !offer.confirm);
        if error.is_none() && !offer.commands.is_empty() && offer.done != Some(true) {
            lines.push(vec![(PLAIN, "   Command to install:".into())]);
            for argv in &offer.commands {
                let words: Vec<_> = argv.iter().map(|word| word.to_string_lossy()).collect();
                let mut rest = words.join(" ");
                while !rest.is_empty() {
                    let part = take(&rest, columns.saturating_sub(3).max(2));
                    if part.is_empty() {
                        break;
                    }
                    rest.drain(..part.len());
                    lines.push(vec![(BOLD, format!("   {part}"))]);
                }
            }
        }
        for manual in offer.manual.iter().filter(|_| error.is_none()) {
            lines.push(vec![(PLAIN, format!("   {manual}"))]);
        }
        if let Some(error) = error {
            lines.extend(failure(error, "", width));
            lines.extend(log_path(columns));
        }
        let mut keys = Vec::new();
        if offer.confirm {
            lines.push(vec![(YELLOW, "   Run it now?".into())]);
            keys.extend([(0, "y run"), (1, "any other key cancels")]);
        } else {
            if !offer.commands.is_empty() && offer.done != Some(true) {
                keys.push((1, "i install"));
            }
            if self.replay {
                keys.push((2, "space retry"));
            }
            keys.extend([(3, "l open"), (4, "h help"), (0, "q quit")]);
        }
        lines.push(hints(keys, width));
        lines
    }

    fn player(&self, width: usize, columns: usize) -> Vec<Line> {
        let status = self.status;
        if let Some(text) = self.input {
            // Keep the end of a long input, where typing happens, on screen.
            let room = width.saturating_sub(12);
            let tail = tail(text, room);
            return vec![
                Self::header(BOLD, "Open a file or link".into(), String::new(), width),
                vec![(PLAIN, format!("   File: {tail}"))],
                hints(vec![(1, "enter play"), (0, "esc cancel")], width),
            ];
        }
        if let Some(elapsed) = self.checking {
            return vec![
                Self::spread(
                    self.waiting("Checking file", elapsed),
                    format!("{}s", elapsed.as_secs()),
                    width,
                ),
                Self::title(self.last_input.unwrap_or_default(), width),
                hints(vec![(1, "s cancel"), (2, "h help"), (0, "q quit")], width),
            ];
        }

        // A skipping record, once, as an error appears.
        let failed = status.failed_at.map(|at| at.elapsed());
        let confirming = status.offer.as_ref().is_some_and(|offer| offer.confirm);
        if let Some(time) = failed.filter(|_| !self.minimal && !confirming)
            && let Some(bars) = STUTTER.get(step(time))
        {
            return vec![vec![(PLAIN, "   ".into()), (RED, (*bars).into())]];
        }

        if let Some(offer) = &status.offer {
            return self.offer(offer, width, columns);
        }

        let elapsed = status
            .since
            .map(|since| since.elapsed())
            .unwrap_or_default();
        let idle = !status.loaded && !status.message.is_empty();
        let position = match status.position {
            Some(pos) if status.count > 1 => format!("{} of {}", pos + 1, status.count),
            _ => String::new(),
        };
        let mut lines = Vec::new();
        if idle {
            let (style, state, detail) = match status.message {
                "Ready" if width > cells(READY) => (BOLD, READY, "Press l to open a file or link"),
                "Ready" => (BOLD, "Ready", "Press l to open a file or link"),
                "Finished" => (GREEN, "■ Finished", status.previous.as_str()),
                "Stopped" => (PLAIN, "■ Stopped", status.previous.as_str()),
                message => (RED, "✖ Error", message),
            };
            let right = self.indicators(state, position, width);
            lines.push(Self::header(style, state.into(), right, width));
            match style {
                // A newer input error below takes the room, and names the log.
                RED if self.error.is_some() => lines.extend(failure(detail, "", width)),
                RED => {
                    lines.extend(failure(detail, &status.reason, width));
                    lines.extend(log_path(columns));
                }
                _ => lines.push(Self::title(detail, width)),
            }
        } else {
            let buffering = status.loaded && status.cache && !status.paused;
            let mut state = if !status.loaded {
                self.waiting("Loading", elapsed)
            } else if buffering && self.minimal {
                self.waiting("Buffering", elapsed)
            } else if buffering {
                vec![(CYAN, "… Buffering".into())]
            } else if status.paused {
                vec![(YELLOW, "⏸ Paused".into())]
            } else {
                vec![(GREEN, "▶ Playing".into())]
            };
            let waiting = !status.loaded || buffering;
            let right = if waiting {
                format!("{position}  {}s", elapsed.as_secs())
                    .trim_start()
                    .to_owned()
            } else {
                position
            };
            let words: String = state.iter().map(|(_, text)| text.as_str()).collect();
            let right = self.indicators(&words, right, width);
            if status.loaded && !self.minimal {
                let levels = if buffering {
                    "▁".repeat(5)
                } else {
                    levels(self.beat)
                };
                // The bars are decoration: the queue position goes first.
                let used = cells(&state[0].1) + right.len() + levels.chars().count();
                if used + 5 <= width {
                    let style = state[0].0;
                    state.extend([(PLAIN, "  ".into()), (style, levels)]);
                }
            }
            lines.push(Self::spread(state, right, width));
            lines.push(Self::title(status.display_title(), width));
            lines.push(if status.loaded {
                progress(status.elapsed, status.duration, width)
            } else {
                vec![(DIM, format!("   {}", "─".repeat(width.saturating_sub(6))))]
            });
        }
        if let Some(error) = self.error {
            lines.extend(failure(error, "", width));
            lines.extend(log_path(columns));
        }
        if let Some(note) = self.note {
            lines.push(vec![(YELLOW, format!("   {note}"))]);
        }

        let mut keys = Vec::new();
        if status.loaded {
            keys.push((
                1,
                if status.paused {
                    "space resume"
                } else {
                    "space pause"
                },
            ));
            if status.seekable {
                keys.push((5, "←→ seek"));
            }
        }
        if self.replay {
            keys.push((1, "space replay"));
        }
        if status.can_next() || status.can_previous() {
            keys.push((4, "n/p track"));
        }
        if status.count > 1 {
            keys.push((
                3,
                if self.selected.is_some() {
                    "tab close"
                } else {
                    "tab queue"
                },
            ));
        }
        if self.active {
            keys.push((2, "s stop"));
        }
        keys.push((6, "l open"));
        if idle && status.message == "Ready" {
            keys.push((6, "r recent"));
        }
        keys.push((7, "h help"));
        if status.resumed {
            keys.push((1, "b start over"));
        }
        if status.loaded {
            if status.count > 1 {
                keys.push((8, "z shuffle"));
            }
            keys.push((9, "o repeat"));
            keys.push((10, "+-/0 volume"));
        }
        keys.push((0, "q quit"));
        lines.push(hints(keys, width));
        lines
    }

    fn recent(recent: &Recent, width: usize, rows: usize) -> Vec<Line> {
        let count = recent.entries.len();
        let mut lines = vec![Self::header(BOLD, "Recent".into(), String::new(), width)];
        if count == 0 {
            lines.push(vec![(PLAIN, "   Nothing played yet".into())]);
            lines.push(hints(vec![(0, "esc close")], width));
            return lines;
        }
        // The header and hint take two rows; the selection stays in view.
        let height = rows.saturating_sub(2).clamp(1, count);
        let start = recent
            .selected
            .saturating_sub(height / 2)
            .min(count - height);
        let digits = count.to_string().len();
        for (index, entry) in recent.entries.iter().enumerate().skip(start).take(height) {
            let selected = index == recent.selected;
            let cursor = if selected { "›" } else { " " };
            let head = format!("   {cursor} {:>digits$}  ", index + 1);
            let room = width.saturating_sub(cells(&head) + entry.kind.len() + 2);
            let name = truncate(&entry.name, room);
            let gap = " ".repeat(room.saturating_sub(cells(&name)) + 2);
            let style = if selected { BOLD } else { PLAIN };
            lines.push(vec![
                (style, head),
                (style, name),
                (DIM, format!("{gap}{}", entry.kind)),
            ]);
        }
        lines.push(if recent.confirm {
            vec![(YELLOW, "   Clear all? y yes  other keys cancel".into())]
        } else {
            hints(
                vec![
                    (2, "↑↓ select"),
                    (1, "enter play"),
                    (3, "d remove"),
                    (4, "x clear"),
                    (0, "esc close"),
                ],
                width,
            )
        });
        lines
    }

    fn queue(&self, selected: usize, width: usize, rows: usize) -> Vec<Line> {
        let status = self.status;
        let count = status.count as usize;
        let current = status.position.map(|pos| pos as usize);
        let head = "   ── Queue · ↑↓ select · enter play ";
        let rule = "─".repeat(width.saturating_sub(head.chars().count() + 3));
        let mut lines = vec![vec![(DIM, format!("{head}{rule}"))]];
        for index in window(selected, count, rows) {
            let playing = current == Some(index);
            let title = status
                .queue
                .get(&index)
                // A link's only label is the URL itself, not an entry name.
                .or_else(|| status.label(index).filter(|_| !status.link))
                .map(String::as_str)
                .or_else(|| playing.then(|| status.display_title()))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Track {}", index + 1));
            let cursor = if index == selected { "›" } else { " " };
            let mark = if playing { "▶" } else { " " };
            let head = format!("   {cursor} {mark} {:>3}  ", index + 1);
            let title = truncate(&title, width.saturating_sub(cells(&head)));
            let style = match (index == selected, playing) {
                (true, _) => BOLD,
                (_, true) => GREEN,
                _ => PLAIN,
            };
            lines.push(vec![(style, head), (style, title)]);
        }
        lines
    }
}

fn step(time: Duration) -> usize {
    (time.as_millis() / 100) as usize
}

fn spinner(elapsed: Duration) -> &'static str {
    SPINNER[step(elapsed) % SPINNER.len()]
}

fn bar(level: f64) -> char {
    BARS[level.round().clamp(0.0, 8.0) as usize]
}

// Five decorative bars; they don't follow the audio.
fn levels(beat: Duration) -> String {
    let t = step(beat) as f64 / 10.0;
    [(9.0, 0.0), (13.0, 1.7), (7.0, 3.1), (11.0, 0.9), (8.0, 4.2)]
        .map(|(speed, phase): (f64, f64)| bar(4.5 + 3.5 * (t * speed + phase).sin()))
        .iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLES: [&str; 4] = [
        "কবিতা তুমি স্বপ্নচারিনী হয়ে | Kobita | James",
        "क्षत्रिय हिन्दी",
        "音楽のタイトル 한글 제목",
        "🎵👨‍👩‍👧 e\u{301}🇧🇩👍🏽 mix",
    ];

    fn boundaries(text: &str) -> Vec<usize> {
        let ends = text
            .grapheme_indices(true)
            .map(|(at, part)| at + part.len());
        std::iter::once(0).chain(ends).collect()
    }

    #[test]
    fn truncation_keeps_clusters_and_width() {
        for title in TITLES {
            for max in 0..60 {
                let cut = truncate(title, max);
                assert!(cells(&cut) <= max, "{cut} {max}");
                let kept = cut.strip_suffix('…').unwrap_or(&cut);
                assert!(boundaries(title).contains(&kept.len()), "{kept}");
                assert!(
                    cut == title || !kept.ends_with(['\u{9cd}', '\u{94d}']),
                    "{kept}"
                );
            }
        }
        assert_eq!(truncate(TITLES[0], 76), TITLES[0]);
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(cells("▁▂█▀▄━─╸"), 8);
    }

    #[test]
    fn input_tail_starts_on_a_cluster() {
        for title in TITLES {
            for room in 0..60 {
                let end = tail(title, room);
                assert!(cells(end) <= room, "{end} {room}");
                assert!(
                    boundaries(title).contains(&(title.len() - end.len())),
                    "{end}"
                );
            }
        }
    }
}
