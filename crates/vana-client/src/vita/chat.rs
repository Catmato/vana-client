//! The chat log (milestone 3): lines in the game's log colours, wrapped to the box's width as they arrive, drawn
//! bottom-left. Small, it shows the last few lines while they are fresh; large (TRIANGLE), more of them, scrolled
//! with the D-pad's left / right.

use crate::render::hud::Hud;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A text line's height in pixels (the font's 16 px cells).
pub const LINE_H: f32 = 16.0;
/// Wrapped lines kept.
const KEEP: usize = 300;
/// Lines shown, small and large.
const SMALL: usize = 5;
const LARGE: usize = 14;
/// Small, a line shows this long, then fades out over the last second.
const FRESH: Duration = Duration::from_secs(20);

struct Line {
    text: String,
    /// BGRA with 0x80 = 1.0 (the font's scale).
    bgra: [u8; 4],
    at: Instant,
}

#[derive(Default)]
pub struct Log {
    lines: VecDeque<Line>,
    pub big: bool,
    /// Lines scrolled back from the newest, while large.
    pub scroll: usize,
}

impl Log {
    /// A message, broken at its newlines and wrapped to `width` pixels (by `hud`'s font; unwrapped without one).
    pub fn push(&mut self, hud: Option<&Hud>, text: &str, bgra: [u8; 4], width: f32) {
        let at = Instant::now();
        let parts = match hud {
            Some(h) => wrap(h, text, width),
            None => text.split('\n').map(str::to_string).collect(),
        };
        for text in parts {
            self.lines.push_back(Line { text, bgra, at });
            if self.big && self.scroll > 0 {
                // Keep the view where it is while new lines come in.
                self.scroll += 1;
            }
        }
        while self.lines.len() > KEEP {
            self.lines.pop_front();
        }
        self.scroll = self.scroll.min(self.lines.len().saturating_sub(LARGE));
    }

    /// Back (positive) or forward through the lines, while large.
    pub fn scroll_by(&mut self, n: isize) {
        let max = self.lines.len().saturating_sub(LARGE) as isize;
        self.scroll = (self.scroll as isize + n).clamp(0, max) as usize;
    }

    /// The box with its bottom-left corner at (x, bottom), `w` wide.
    pub fn draw(&self, hud: &mut Hud, x: f32, bottom: f32, w: f32) {
        let (count, skip) = if self.big { (LARGE, self.scroll) } else { (SMALL, 0) };
        let end = self.lines.len() - skip.min(self.lines.len());
        let start = end.saturating_sub(count);
        // Small, the faded lines go and the box shrinks to what is left.
        let shown: Vec<(&Line, f32)> = self
            .lines
            .range(start..end)
            .map(|l| {
                let fade =
                    if self.big { 1.0 } else { (FRESH.as_secs_f32() - l.at.elapsed().as_secs_f32()).clamp(0.0, 1.0) };
                (l, fade)
            })
            .filter(|(_, f)| *f > 0.0)
            .collect();
        if shown.is_empty() && !self.big {
            return;
        }
        let rows = if self.big { count } else { shown.len() };
        let h = rows as f32 * LINE_H + 8.0;
        let top = bottom - h;
        let box_fade = shown.iter().map(|s| s.1).fold(if self.big { 1.0 } else { 0.0 }, f32::max);
        hud.rect(x, top, w, h, [0, 0, 0, (130.0 * box_fade) as u8]);
        let first_row = rows - shown.len();
        for (i, (l, fade)) in shown.iter().enumerate() {
            let mut c = l.bgra;
            c[3] = (c[3] as f32 * fade) as u8;
            let y = top + 4.0 + (first_row + i) as f32 * LINE_H;
            hud.text_bgra(&crate::dat::font::encode_sjis(&l.text), x + 6.0, y, c);
        }
        if self.big && self.scroll > 0 {
            let more = format!("-{}", self.scroll);
            let mw = hud.say_width(&more);
            hud.say(&more, x + w - mw - 6.0, top + 4.0, [160, 160, 160, 255]);
        }
    }
}

/// A message's lines: its newlines, then words wrapped to `width`; a word wider than that is broken by characters
/// (Japanese text has no spaces).
pub(super) fn wrap(hud: &Hud, text: &str, width: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let joined = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if hud.say_width(&joined) <= width {
                line = joined;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for ch in word.chars() {
                line.push(ch);
                if hud.say_width(&line) > width && line.chars().count() > 1 {
                    line.pop();
                    out.push(std::mem::take(&mut line));
                    line.push(ch);
                }
            }
        }
        out.push(line);
    }
    out
}
