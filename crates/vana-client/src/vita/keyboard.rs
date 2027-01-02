//! The USB keyboard in the world (PS TV, vita/usbkbd.rs): retail's key layer (client/input.rs, the binding tables
//! from FFXiMain) fed with the keys' DirectInput codes, and the chat line typed straight from the keyboard. Space or
//! '/' opens it as on the PC (FUN_101ab630 / FUN_101aa930); Enter sends it, Esc closes it, Up / Down walk the lines
//! sent before. Without a keyboard nothing here does anything: the pad and the on-screen keyboard as before.

use super::sys::button;
use super::usbkbd;
use crate::client::input::{Frame, Input, mode};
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
    /// Walking (key function 0x45), toggled.
    pub walk: bool,
    /// Left / right Shift held (usages 0xE1 / 0xE5): Shift + arrows turn the camera, not a menu's cursor.
    shift: [bool; 2],
}

/// A target key (FUN_101587f0's F-keys: client/mod.rs's target keys).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TargetKey {
    Me,
    /// A party slot (1..5: F2..F6; 6 / 12: F11 / F12, the other parties' first members).
    Slot(usize),
    /// F8; with `only` (Ctrl+F8) enemies alone, else monsters first.
    Enemy,
    Player,
    NpcOrMonster,
}

/// What the key functions ask for this frame, beside the chat line.
#[derive(Default)]
pub struct Acts {
    /// Pad buttons the keys hold this frame (sys::button bits): the menus' and the field's own handling, so a key
    /// does what its retail function does through the same code as the pad.
    pub buttons: u32,
    pub target: Option<TargetKey>,
    /// Num*: /heal.
    pub heal: bool,
    /// Num7 (0x1c): autorun toggled (the world decides what that does: World::autorun_frame).
    pub autorun: bool,
    /// Num+ (0x78, also Ctrl / Alt + F): the focus steps none -> chat log -> status icons (client/mod.rs log_cycle).
    pub focus: bool,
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
        Keyboard {
            kb: usbkbd::Keyboard::default(),
            clock: Instant::now(),
            input,
            line: None,
            seen: false,
            walk: false,
            shift: [false; 2],
        }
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
            match e.usage {
                0xE1 => self.shift[0] = e.down,
                0xE5 => self.shift[1] = e.down,
                _ => {}
            }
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
            // Space or '/' (not the numpad's, not with Ctrl / Alt) opens the chat line; '/' is typed into it. On the
            // Full keyboard (config 0x42 = 0) a letter, main-row digit or punctuation key opens it too and is typed
            // (client/mod.rs: FUN_101aa930 / FUN_101ac1b0, typed_key).
            let typed = game.get(0x42) == 0 && matches!(e.usage, 0x04..=0x27 | 0x2D..=0x38 | 0x64) && e.text.is_some();
            let opens = e.down
                && !e.repeat
                && can_open
                && e.mods & (usbkbd::CTRL | usbkbd::ALT) == 0
                && (matches!(e.usage, 0x2C | 0x38) || typed);
            if opens {
                let mut line = Line::default();
                if e.usage == 0x38 {
                    line.text.push('/');
                } else if let Some(c) = e.text.filter(|_| typed) {
                    line.text.push(c);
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

    /// The frame's key functions (after `frame`; not while typing). `window`: a menu, the action menu or an event's
    /// choice has the keys. Retail's bindings decide the keys (Input's tables from FFXiMain): in a window the arrows
    /// (0x00..0x03), Enter (0x0e) and Esc (0x0f); in the field Enter (0x91: talk / the action menu), Esc (0x92: the
    /// target), Tab / Num0 (0x84 / 0x97: cycle), the F-keys, zoom (0x4f / 0x50), first person (0x10), Num- (0x18:
    /// the main menu), Num* (0x44: /heal), Num7 (0x1c: autorun), Num/ (0x45: walk / run).
    pub fn acts(&mut self, window: bool) -> Acts {
        let mut a = Acts::default();
        if self.line.is_some() {
            return a;
        }
        let i = &mut self.input;
        let hold = |id: usize, b: u32, i: &mut Input| if i.test(id, mode::HELD) { b } else { 0 };
        // Shift + arrows turn the camera in a window (Input::axis); the cursor leaves them alone.
        let arrows = !(self.shift[0] || self.shift[1]);
        if window && arrows {
            for (id, b) in [(0x00, button::UP), (0x01, button::DOWN), (0x02, button::RIGHT), (0x03, button::LEFT)] {
                a.buttons |= hold(id, b, i);
            }
        }
        if window {
            a.buttons |= hold(0x0e, button::CROSS, i);
            a.buttons |= hold(0x0f, button::CIRCLE, i);
        } else {
            a.buttons |= hold(0x91, button::CROSS, i);
            a.buttons |= hold(0x92, button::CIRCLE, i);
            a.buttons |= hold(0x84, button::RIGHT, i);
            a.buttons |= hold(0x97, button::LEFT, i);
            a.buttons |= hold(0x4f, button::UP, i);
            a.buttons |= hold(0x50, button::DOWN, i);
            a.buttons |= hold(0x10, button::L3, i);
            let press = |id: usize, i: &mut Input| i.test(id, mode::PRESS);
            a.target = if press(0x46, i) || press(0x4c, i) {
                Some(TargetKey::Me)
            } else if press(0x4d, i) || press(0xab, i) {
                Some(TargetKey::Enemy)
            } else if press(0x4e, i) {
                Some(TargetKey::Player)
            } else if press(0x52, i) || press(0xac, i) {
                Some(TargetKey::NpcOrMonster)
            } else {
                [(0x47, 1), (0x48, 2), (0x49, 3), (0x4a, 4), (0x4b, 5), (0x53, 6), (0x54, 12)]
                    .into_iter()
                    .find(|(k, _)| press(*k, i))
                    .map(|(_, s)| TargetKey::Slot(s))
            };
            a.heal = press(0x44, i);
            a.autorun = press(0x1c, i);
            if press(0x45, i) {
                self.walk = !self.walk;
                log::info!("keys: {}", if self.walk { "walking" } else { "running" });
            }
        }
        a.buttons |= hold(0x18, button::START, &mut self.input);
        a.focus = self.input.test(0x78, mode::PRESS);
        a
    }

    /// Movement (left) and camera (right) from the keys, where the pad's sticks are idle: numpad / arrows and the
    /// compact keyboard's W / A / S / D and I / J / K / L (Input::axis, down and right positive as the sticks).
    /// True when the camera's came from the keys.
    pub fn sticks(&mut self, left: &mut [f32; 2], right: &mut [f32; 2]) -> bool {
        let idle = |s: &[f32; 2]| s[0] == 0.0 && s[1] == 0.0;
        if idle(left) {
            *left = [self.input.axis(4), self.input.axis(5)];
        }
        if idle(right) {
            *right = [self.input.axis(6), self.input.axis(7)];
            return !idle(right);
        }
        false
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
