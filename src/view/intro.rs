//! The "GROOVY CLI" logo and its five startup animations. Each animation is a
//! pure function of the time passed, so a resize just draws the next frame anew.
use super::{BARS, BOLD, CYAN, DIM, GREEN, Line, MAGENTA, PLAIN, RED, YELLOW, bar};
use std::{
    hash::{BuildHasher, RandomState},
    time::Duration,
};

const GROOVY: [&str; 2] = ["▄▀▀ █▀▄ ▄▀▄ ▄▀▄ █ █ ▀▄▀", "▀▄█ █▀▄ ▀▄▀ ▀▄▀ ▀▄▀  █ "];
const CLI: [&str; 2] = ["▄▀▀ █   ▀█▀", "▀▄▄ █▄▄ ▄█▄"];
pub const NAME: &str = "GROOVY CLI";

// Spectrum, Tuner, Playhead, Stereo and Scope, with their lengths in seconds.
type Draw = fn(&mut Canvas, &[Vec<char>], f64, f64);
const ANIMATIONS: [(Draw, f64); 5] = [
    (spectrum, 1.3),
    (tuner, 1.4),
    (playhead, 1.25),
    (stereo, 1.2),
    (scope, 1.45),
];

// Side by side from 60 terminal columns, stacked below that, plain text when
// tiny. `columns` is one less than the terminal's.
pub fn wordmark(columns: usize) -> Vec<String> {
    if columns >= 59 {
        let rows = GROOVY.iter().zip(CLI);
        rows.map(|(a, b)| format!("{a}   {b}")).collect()
    } else if columns >= GROOVY[0].chars().count() {
        [GROOVY, CLI].concat().into_iter().map(Into::into).collect()
    } else {
        vec![NAME.into()]
    }
}

// A random animation per launch. For tests, GROOVY_CLI_DEBUG_INTRO=1..5 picks
// one and 0 turns it off.
pub fn pick() -> Option<usize> {
    let asked = std::env::var("GROOVY_CLI_DEBUG_INTRO")
        .ok()
        .and_then(|number| number.parse::<usize>().ok())
        .filter(|&number| number <= ANIMATIONS.len());
    match asked {
        Some(number) => number.checked_sub(1),
        // The std hasher is randomly keyed, so no random crate is needed.
        None => Some((RandomState::new().hash_one(0) % ANIMATIONS.len() as u64) as usize),
    }
}

pub fn duration(index: usize) -> Duration {
    Duration::from_secs_f64(ANIMATIONS[index].1)
}

// The frame `time` after launch, for a block logo no wider than `width`.
pub(super) fn frame(index: usize, logo: &[String], time: Duration, width: usize) -> Vec<Line> {
    let (draw, length) = ANIMATIONS[index];
    // Animations draw a rectangle, including the empty space beside stacked CLI.
    let logo_width = logo[0].chars().count();
    let logo: Vec<Vec<char>> = logo
        .iter()
        .map(|row| {
            let mut cells: Vec<char> = row.chars().collect();
            cells.resize(logo_width, ' ');
            cells
        })
        .collect();
    // A row below the logo for a dial or line; the scope's wave needs four.
    let mut canvas = Canvas {
        width,
        cells: vec![vec![(' ', PLAIN); width]; (logo.len() + 1).max(4)],
    };
    let seconds = time.as_secs_f64();
    draw(&mut canvas, &logo, (seconds / length).min(1.0), seconds);
    canvas.lines()
}

struct Canvas {
    width: usize,
    cells: Vec<Vec<(char, &'static str)>>,
}

impl Canvas {
    // Whatever falls outside is clipped.
    fn put(&mut self, x: isize, y: usize, char: char, style: &'static str) {
        let cell = usize::try_from(x)
            .ok()
            .and_then(|x| self.cells.get_mut(y)?.get_mut(x));
        if let Some(cell) = cell {
            *cell = (char, if char == ' ' { PLAIN } else { style });
        }
    }

    fn text(&mut self, x: usize, y: usize, text: &str, style: &'static str) {
        for (i, char) in text.chars().enumerate() {
            self.put((x + i) as isize, y, char, style);
        }
    }

    fn lines(self) -> Vec<Line> {
        let row = |cells: Vec<(char, &'static str)>| {
            let mut line = Line::new();
            for (char, style) in cells {
                match line.last_mut() {
                    Some((last, text)) if *last == style => text.push(char),
                    _ => line.push((style, char.into())),
                }
            }
            line
        };
        self.cells.into_iter().map(row).collect()
    }
}

fn ease_out(u: f64) -> f64 {
    1.0 - (1.0 - u.clamp(0.0, 1.0)).powi(3)
}

fn ease_in_out(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

// A small integer hash, 0..1000.
fn noise(x: usize, y: usize, n: usize) -> u32 {
    let h = (x as u32)
        .wrapping_mul(374_761_393)
        .wrapping_add((y as u32).wrapping_mul(668_265_263))
        .wrapping_add((n as u32).wrapping_mul(2_246_822_519));
    let h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    (h >> 16) % 1000
}

// Draws half-block pixels, two per cell vertically.
fn blit(
    canvas: &mut Canvas,
    on: impl Fn(usize, usize) -> bool,
    width: usize,
    rows: usize,
    style: &'static str,
) {
    for y in 0..rows {
        for x in 0..width {
            let index = usize::from(on(x, 2 * y)) + 2 * usize::from(on(x, 2 * y + 1));
            if index > 0 {
                canvas.put(x as isize, y, [' ', '▀', '▄', '█'][index], style);
            }
        }
    }
}

// Spectrum bars that lock into the letters from left to right.
fn spectrum(canvas: &mut Canvas, logo: &[Vec<char>], t: f64, seconds: f64) {
    let (height, width) = (logo.len(), logo[0].len());
    for x in 0..width {
        let column = x as f64;
        let lock = 0.48 + 0.42 * column / (width - 1) as f64;
        if t < lock {
            let level = (0.55 + 0.45 * (seconds * 11.0 - column * 0.55).sin())
                * (0.75 + 0.25 * (seconds * 17.0 + column * 1.3).sin());
            let eighths =
                level * (seconds * 5.0).clamp(0.0, 1.0) * (BARS.len() - 1) as f64 * height as f64;
            for y in 0..height {
                let fill = bar(eighths - 8.0 * (height - 1 - y) as f64);
                let style = if y >= height / 2 { CYAN } else { GREEN };
                canvas.put(x as isize, y, fill, style);
            }
        } else {
            let style = if t < lock + 0.08 { BOLD } else { MAGENTA };
            for (y, row) in logo.iter().enumerate() {
                canvas.put(x as isize, y, row[x], style);
            }
        }
    }
}

// Radio static that clears as the needle finds the station.
fn tuner(canvas: &mut Canvas, logo: &[Vec<char>], t: f64, seconds: f64) {
    let (height, width) = (logo.len(), logo[0].len());
    let frame = (seconds * 15.0) as usize; // Static changes at 15 Hz.
    for (y, row) in logo.iter().enumerate() {
        for (x, &char) in row.iter().enumerate() {
            if t / 0.85 > 0.25 + 0.75 * f64::from(noise(x, y, 0)) / 1000.0 {
                canvas.put(x as isize, y, char, MAGENTA);
            } else {
                let grains = if t < 0.55 { 4 } else { 3 };
                let grain = [' ', '░', '▒', '▓'][noise(x, y, frame + 1) as usize % grains];
                canvas.put(x as isize, y, grain, DIM);
            }
        }
    }
    if t < 0.93 {
        let tune = ease_out(t / 0.8);
        let label = format!(" {:5.1} FM ", 88.0 + 10.6 * tune);
        let start = label.len();
        let span = width.saturating_sub(start);
        let dial: String = (0..span)
            .map(|i| if i % 6 == 3 { '┴' } else { '─' })
            .collect();
        canvas.text(0, height, &label, if t >= 0.8 { BOLD } else { PLAIN });
        canvas.text(start, height, &dial, DIM);
        let needle = (span.saturating_sub(1) as f64 * 0.55 * tune).round() as usize;
        canvas.put((start + needle) as isize, height, '┃', RED);
    }
}

// A playhead sweeps across, leaving the letters behind it.
fn playhead(canvas: &mut Canvas, logo: &[Vec<char>], t: f64, _: f64) {
    let (height, width) = (logo.len(), logo[0].len());
    let head = (width as f64 * ease_in_out(t / 0.84)).round() as usize;
    for (y, row) in logo.iter().enumerate() {
        for (x, &char) in row.iter().enumerate().take(head) {
            let fresh = t < 0.84 && head - x <= 4;
            canvas.put(x as isize, y, char, if fresh { BOLD } else { MAGENTA });
        }
        if head < width {
            canvas.put(head as isize, y, '│', CYAN);
        }
    }
    if head < width {
        canvas.text(0, height, &format!("{}╸", "━".repeat(head)), CYAN);
        canvas.text(head + 1, height, &"─".repeat(width - head - 1), DIM);
    } else if t < 0.94 {
        canvas.text(0, height, &"━".repeat(width), DIM);
    }
}

// The two words fly in from the sides and hit.
fn stereo(canvas: &mut Canvas, logo: &[Vec<char>], t: f64, _: f64) {
    const MEET: f64 = 0.62;
    let (width, stacked) = (logo[0].len(), logo.len() == 4);
    let size = GROOVY[0].chars().count() as isize;
    let right = if stacked {
        0
    } else {
        width as isize - CLI[0].chars().count() as isize
    };
    let channels = [
        (GROOVY, 0, -size, 0, CYAN),
        (
            CLI,
            right,
            canvas.width as isize,
            usize::from(stacked) * 2,
            YELLOW,
        ),
    ];
    for (word, target, start, top, color) in channels {
        let at = |moment: f64| {
            start + ((target - start) as f64 * ease_out(moment / MEET)).round() as isize
        };
        let mut draw = |left: isize, smear: Option<char>, style| {
            for (y, row) in word.iter().enumerate() {
                for (i, char) in row.chars().enumerate().filter(|(_, c)| *c != ' ') {
                    canvas.put(left + i as isize, top + y, smear.unwrap_or(char), style);
                }
            }
        };
        let style = if t < MEET {
            draw(at(t - 0.06), Some('░'), color); // Where the word just was.
            color
        } else if t < MEET + 0.08 {
            BOLD
        } else {
            MAGENTA
        };
        draw(at(t), None, style);
    }
    if (MEET..0.95).contains(&t) {
        // The hit: a line bursting out from the middle.
        let half = (ease_out((t - MEET) / 0.2) * width as f64 / 2.0).round_ties_even() as isize;
        let (line, style) = if t < 0.82 {
            ('━', BOLD)
        } else {
            ('─', DIM)
        };
        for x in -half..=half {
            canvas.put(width as isize / 2 + x, logo.len(), line, style);
        }
    }
}

// An oscilloscope wave settles flat, then unfolds into the logo.
fn scope(canvas: &mut Canvas, logo: &[Vec<char>], t: f64, seconds: f64) {
    let (height, width) = (logo.len(), logo[0].len());
    if t < 0.62 {
        let settle = ease_in_out((t - 0.28) / 0.28);
        let center = 4.0 + (height as f64 - 4.0) * settle;
        let amplitude = 3.8 * (t * 8.0).clamp(0.0, 1.0) * (1.0 - settle);
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut previous = None;
        for x in 0..width {
            let column = x as f64;
            let swell = 0.65 + 0.35 * (column * 0.13 + seconds * 3.0).sin();
            let wave = (column * 0.38 - seconds * 14.0).sin();
            let y = (center + amplitude * swell * wave).floor().clamp(0.0, 7.0) as usize;
            let last = previous.replace(y).unwrap_or(y);
            spans.push((y.min(last), y.max(last)));
        }
        let style = if settle == 1.0 { BOLD } else { GREEN };
        let on = |x: usize, p: usize| (spans[x].0..=spans[x].1).contains(&p);
        blit(canvas, on, width, 4, style);
        return;
    }
    let unfold = ease_out((t - 0.62) / 0.3);
    let middle = height;
    if unfold < 0.2 {
        blit(canvas, |_, p| p == middle, width, height, BOLD);
        return;
    }
    let target = |x: usize, p: usize| {
        let source = ((p as f64 + 0.5 - middle as f64) / unfold + middle as f64).floor();
        source >= 0.0 && source < 2.0 * height as f64 && {
            let source = source as usize;
            match logo[source / 2][x] {
                '█' => true,
                '▀' => source.is_multiple_of(2),
                '▄' => !source.is_multiple_of(2),
                _ => false,
            }
        }
    };
    let style = if unfold < 1.0 { BOLD } else { MAGENTA };
    blit(canvas, target, width, height, style);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_animation_finishes_on_the_block_wordmark() {
        for columns in [23, 59] {
            let tail = ["▄▀▀ █   ▀█▀", "▀▄▄ █▄▄ ▄█▄"];
            let logo = wordmark(columns);
            assert_eq!(logo.len(), if columns == 23 { 4 } else { 2 });
            for (row, expected) in logo[logo.len() - 2..].iter().zip(tail) {
                assert!(row.ends_with(expected));
            }
            for index in 0..ANIMATIONS.len() {
                let lines = frame(index, &logo, duration(index), columns);
                for (line, expected) in lines.iter().zip(&logo) {
                    let text: String = line.iter().map(|(_, text)| text.as_str()).collect();
                    assert_eq!(text.trim_end(), expected.trim_end());
                }
            }
        }
    }

    #[test]
    fn every_animation_fits_at_every_moment() {
        for index in 0..ANIMATIONS.len() {
            for columns in [23, 39, 58, 59, 200] {
                let (logo, width) = (wordmark(columns), columns.min(80));
                for millis in (0..1600).step_by(7) {
                    let time = Duration::from_millis(millis);
                    let lines = frame(index, &logo, time, width);
                    assert!(lines.len() <= (logo.len() + 1).max(4));
                    for line in lines {
                        let cells: usize = line.iter().map(|(_, s)| s.chars().count()).sum();
                        assert_eq!(cells, width);
                    }
                }
            }
        }
    }
}
