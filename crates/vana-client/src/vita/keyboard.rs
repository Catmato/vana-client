//! The USB keyboard in the world (PS TV, vita/usbkbd.rs): retail's key layer (client/input.rs, the binding tables
//! from FFXiMain) fed with the keys' DirectInput codes, and the chat line typed straight from the keyboard. Space or
//! '/' opens it as on the PC (FUN_101ab630 / FUN_101aa930); Enter sends it, Esc closes it, Up / Down walk the lines
//! sent before. Without a keyboard nothing here does anything: the pad and the on-screen keyboard as before.

use super::usbkbd;
use crate::client::input::{Frame, Input};
use std::time::Instant;

/// The longest typed line (the chat line's limit, as the on-screen keyboard's).
const MAX_LINE: usize = super::sys::Ime::MAX_TEXT;

pub struct Keyboard {
    kb: usbkbd::Keyboard,
    clock: Instant,
    pub input: Input,
    /// The chat line, open.
    pub line: Option<Line>,
    /// A key went down this frame (a keyboard is in use: the log line once).
    seen: bool,
}

#[derive(Default)]
pub struct Line {
    pub text: String,
    /// Which line of the history is shown (0 the newest), and what was typed before walking into it.
    hist: Option<usize>,
    typed: String,
}

/// What the keys did this frame.
#[derive(Default)]
pub struct Keys {
    /// A line to send (Enter).
    pub send: Option<String>,
    /// The chat line opened / closed without sending.
    pub opened: bool,
    pub closed: bool,
}

impl Keyboard {
    pub fn new(ffximain: &[u8]) -> Keyboard {
        let mut input = Input::default();
        input.load(ffximain);
        Keyboard { kb: usbkbd::Keyboard::default(), clock: Instant::now(), input, line: None, seen: false }
    }

    /// Once a frame: the keyboard's events, then retail's key state for the frame. `history`: the lines sent, newest
    /// first (menu::remember). `can_open`: the chat line may open (not while the on-screen keyboard or a logout
    /// runs). `window`: a menu has the keys (the arrows go to it).
    pub fn frame(
        &mut self,
        dt: f32,
        game: &crate::gamecfg::Values,
        history: &[String],
        can_open: bool,
        window: bool,
    ) -> Keys {
        let mut out = Keys::default();
        let now = self.clock.elapsed().as_micros() as u64;
        while let Some(e) = self.kb.next_event(now) {
            if !self.seen {
                self.seen = true;
                log::info!("usb keyboard: first key");
            }
            self.input.set_numlock(e.locks & usbkbd::NUM_LOCK != 0);
            if let Some(line) = &mut self.line {
                // Modifiers still reach the key layer (their releases too).
                if (0xE0..=0xE7).contains(&e.usage)
                    && let Some(k) = usbkbd::dik(e.usage)
                {
                    self.input.set(k, e.down);
                }
                if !e.down {
                    continue;
                }
                match e.usage {
                    0x28 | 0x58 if !e.repeat => {
                        let text = std::mem::take(&mut line.text);
                        self.line = None;
                        out.send = Some(text);
                    }
                    0x29 if !e.repeat => {
                        self.line = None;
                        out.closed = true;
                    }
                    0x2A => {
                        line.text.pop();
                        line.hist = None;
                    }
                    // Up / Down: the history (FUN_101ac2c0 / FUN_101ac3d0: no wrap).
                    0x52 | 0x51 => line.walk(history, e.usage == 0x52),
                    _ => {
                        if let Some(c) = e.text
                            && line.text.len() < MAX_LINE
                        {
                            line.text.push(c);
                            line.hist = None;
                        }
                    }
                }
                continue;
            }
            // Space or '/' (not the numpad's, not with Ctrl / Alt) opens the chat line; '/' is typed into it.
            let opens = e.down
                && !e.repeat
                && can_open
                && e.mods & (usbkbd::CTRL | usbkbd::ALT) == 0
                && matches!(e.usage, 0x2C | 0x38);
            if opens {
                let mut line = Line::default();
                if e.usage == 0x38 {
                    line.text.push('/');
                }
                self.line = Some(line);
                // The keys held for the game let go: the character would walk on.
                self.input.clear();
                out.opened = true;
                continue;
            }
            if e.repeat {
                continue;
            }
            if let Some(k) = usbkbd::dik(e.usage) {
                self.input.set(k, e.down);
            }
        }
        self.input.assign(game);
        self.input.context = 0xffff;
        self.input.begin_frame(Frame {
            ticks: dt * 60.0,
            typing: self.line.is_some(),
            keyboard: game.get(0x42),
            window,
            ..Default::default()
        });
        out
    }

    /// Movement (left) and camera (right) from the keys, where the pad's sticks are idle: numpad / arrows and the
    /// compact keyboard's W / A / S / D and I / J / K / L (Input::axis, down and right positive as the sticks).
    pub fn sticks(&self, left: &mut [f32; 2], right: &mut [f32; 2]) {
        let idle = |s: &[f32; 2]| s[0] == 0.0 && s[1] == 0.0;
        if idle(left) {
            *left = [self.input.axis(4), self.input.axis(5)];
        }
        if idle(right) {
            *right = [self.input.axis(6), self.input.axis(7)];
        }
    }
}

impl Line {
    fn walk(&mut self, history: &[String], older: bool) {
        let next = match (self.hist, older) {
            (None, true) if !history.is_empty() => Some(0),
            (Some(i), true) if i + 1 < history.len() => Some(i + 1),
            (Some(0), false) => None,
            (Some(i), false) => Some(i - 1),
            (h, _) => return self.hist = h,
        };
        if self.hist.is_none() {
            self.typed = self.text.clone();
        }
        self.hist = next;
        self.text = match next {
            Some(i) => history[i].clone(),
            None => std::mem::take(&mut self.typed),
        };
    }
}
