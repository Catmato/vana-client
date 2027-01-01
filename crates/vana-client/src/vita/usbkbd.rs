//! A USB keyboard on a PS TV as key events, the way a PC program gets them: press, release, repeat and typed
//! character. Needs the usbkbd plugin (`load`). One file, no dependencies; link `SceHid_stub` and `taihen_stub`.
//! Off the Vita it compiles and finds no keyboard. Public domain. The same as usbkbd_input.h.
//!
//! ```ignore
//! usbkbd::load(c"ux0:app/TITLEID00/usbkbd.skprx");     // once, at start
//! while let Some(e) = keyboard.next_event(now_us) { }  // once a frame; never waits
//! ```
#![allow(dead_code)]

use core::ffi::CStr;

pub const CTRL: u8 = 0x11;
pub const SHIFT: u8 = 0x22;
pub const ALT: u8 = 0x44;
pub const GUI: u8 = 0x88;
pub const NUM_LOCK: u8 = 1;
pub const CAPS_LOCK: u8 = 2;
pub const SCROLL_LOCK: u8 = 4;

/// Microseconds.
const REPEAT_DELAY: u64 = 500_000;
const REPEAT_EVERY: u64 = 33_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// Which key: USB HID usage (0x04 = A, 0x28 = Enter, 0xE0..=0xE7 = modifiers). `dik` gives its DirectInput code.
    pub usage: u8,
    pub down: bool,
    /// Sent again because the key is held.
    pub repeat: bool,
    /// `CTRL`, `SHIFT`, `ALT`, `GUI`: left and right bits.
    pub mods: u8,
    pub locks: u8,
    /// What it types on a US keyboard. Enter, Tab and Backspace are keys, not text.
    pub text: Option<char>,
}

#[derive(Default)]
pub struct Keyboard {
    mods: u8,
    locks: u8,
    keys: [u8; 6],
    repeating: Option<u8>,
    repeat_at: u64,
    queue: [Event; 20],
    at: usize,
    count: usize,
}

impl Keyboard {
    /// The next event, or None when there are no more for now (also without the plugin or a keyboard). `now` is any
    /// steady clock in microseconds.
    pub fn next_event(&mut self, now: u64) -> Option<Event> {
        while self.at == self.count {
            let Some((mods, locks, keys)) = sys::read() else { break };
            self.feed(mods, locks, keys, now);
        }
        self.take(now)
    }

    /// Is this key held? For movement and other things that last.
    pub fn held(&self, usage: u8) -> bool {
        match usage {
            0..=3 => false,
            0xE0..=0xE7 => self.mods >> (usage - 0xE0) & 1 != 0,
            _ => self.keys.contains(&usage),
        }
    }

    fn put(&mut self, usage: u8, down: bool, repeat: bool) {
        let (mods, locks) = (self.mods, self.locks);
        let text = if down { text(usage, mods, locks) } else { None };
        self.queue[self.count] = Event { usage, down, repeat, mods, locks, text };
        self.count += 1;
    }

    /// One report in, events queued. Keys are compared as sets: held keys change places when another is released.
    fn feed(&mut self, mods: u8, locks: u8, keys: [u8; 6], now: u64) {
        let (was, turned) = (self.keys, self.mods ^ mods);
        (self.at, self.count) = (0, 0);
        (self.mods, self.locks, self.keys) = (mods, locks, keys);
        for i in (0..8).filter(|i| turned >> i & 1 != 0) {
            self.put(0xE0 + i, mods >> i & 1 != 0, false);
        }
        for u in was.into_iter().filter(|u| *u > 3 && !keys.contains(u)) {
            self.put(u, false, false);
            if self.repeating == Some(u) {
                self.repeating = None;
            }
        }
        for u in keys.into_iter().filter(|u| *u > 3 && !was.contains(u)) {
            self.put(u, true, false);
            self.repeating = (!matches!(u, 0x39 | 0x47 | 0x53)).then_some(u);
            self.repeat_at = now + REPEAT_DELAY;
        }
    }

    fn take(&mut self, now: u64) -> Option<Event> {
        if self.at == self.count {
            let u = self.repeating.filter(|_| now >= self.repeat_at)?;
            (self.at, self.count) = (0, 0);
            self.put(u, true, true);
            self.repeat_at = now + REPEAT_EVERY;
        }
        self.at += 1;
        Some(self.queue[self.at - 1])
    }
}

/// The keyboard as pad buttons for the screens before the world (title, login, select, setup, update): arrows the
/// D-pad, Enter CROSS, Esc CIRCLE, held while the key is.
#[derive(Default)]
pub struct PadKeys {
    kb: Keyboard,
    held: u32,
    start: Option<std::time::Instant>,
}

impl PadKeys {
    /// The buttons the keyboard holds now (OR them into the pad's).
    pub fn buttons(&mut self) -> u32 {
        use super::sys::button;
        let now = self.start.get_or_insert_with(std::time::Instant::now).elapsed().as_micros() as u64;
        while let Some(e) = self.kb.next_event(now) {
            let b = match e.usage {
                0x52 => button::UP,
                0x51 => button::DOWN,
                0x50 => button::LEFT,
                0x4F => button::RIGHT,
                0x28 | 0x58 => button::CROSS,
                0x29 => button::CIRCLE,
                _ => 0,
            };
            if e.down {
                self.held |= b;
            } else {
                self.held &= !b;
            }
        }
        self.held
    }
}

/// What a key types on a US keyboard; None with Ctrl, Alt or GUI (a shortcut).
pub fn text(usage: u8, mods: u8, locks: u8) -> Option<char> {
    let shift = mods & SHIFT != 0;
    if mods & (CTRL | ALT | GUI) != 0 {
        return None;
    }
    let pick = |plain: &[u8], shifted: &[u8], first: u8| {
        Some((if shift { shifted } else { plain })[(usage - first) as usize] as char)
    };
    match usage {
        0x04..=0x1D => {
            let upper = shift ^ (locks & CAPS_LOCK != 0);
            Some(((if upper { b'A' } else { b'a' }) + usage - 0x04) as char)
        }
        0x1E..=0x27 => pick(b"1234567890", b"!@#$%^&*()", 0x1E),
        0x2C => Some(' '),
        0x2D..=0x38 => pick(b"-=[]\\\\;'`,./", b"_+{}||:\"~<>?", 0x2D),
        0x54..=0x57 => pick(b"/*-+", b"/*-+", 0x54),
        0x59..=0x63 if locks & NUM_LOCK != 0 && !shift => pick(b"1234567890.", b"", 0x59),
        0x64 => pick(b"\\", b"|", 0x64),
        _ => None,
    }
}

/// The key's DirectInput (DIK_*) code, which many PC games use.
pub fn dik(usage: u8) -> Option<u8> {
    #[rustfmt::skip]
    const MAIN: [u8; 0x62] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19,
        0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
        0x08, 0x09, 0x0A, 0x0B, 0x1C, 0x01, 0x0E, 0x0F, 0x39, 0x0C, 0x0D, 0x1A, 0x1B, 0x2B, 0x2B, 0x27,
        0x28, 0x29, 0x33, 0x34, 0x35, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44,
        0x57, 0x58, 0xB7, 0x46, 0xC5, 0xD2, 0xC7, 0xC9, 0xD3, 0xCF, 0xD1, 0xCD, 0xCB, 0xD0, 0xC8, 0x45,
        0xB5, 0x37, 0x4A, 0x4E, 0x9C, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49, 0x52, 0x53,
        0x56, 0xDD,
    ];
    const MODIFIERS: [u8; 8] = [0x1D, 0x2A, 0x38, 0xDB, 0x9D, 0x36, 0xB8, 0xDC];
    match usage {
        0x04..=0x65 => Some(MAIN[usage as usize - 4]),
        0xE0..=0xE7 => Some(MODIFIERS[usage as usize - 0xE0]),
        _ => None,
    }
}

/// The plugin's version (13 = 1.3), or None if it is not loaded.
pub fn version() -> Option<i32> {
    Some(sys::version()).filter(|v| *v > 0)
}

/// Loads the plugin unless it is already there. It then stays, for every program, until the console restarts. Needs a
/// full path such as `ux0:app/TITLEID00/usbkbd.skprx`, not `app0:`. On an error, carry on without a keyboard.
pub fn load(path: &CStr) -> Result<(), i32> {
    if version().is_some() {
        return Ok(());
    }
    match sys::load(path) {
        e if e < 0 => Err(e),
        _ => Ok(()),
    }
}

/// Has a USB keyboard been plugged in since the plugin was loaded? It stays true after unplugging.
pub fn seen() -> bool {
    sys::seen()
}

#[cfg(target_os = "vita")]
mod sys {
    use core::ffi::{CStr, c_char, c_int, c_void};

    const HANDLE: u32 = 0x5553_4B42;

    /// SceHidKeyboardReport.
    #[repr(C)]
    #[derive(Default)]
    struct Report {
        reserved: u8,
        modifiers: [u8; 2],
        keycodes: [u8; 6],
        reserved2: [u8; 7],
        timestamp: u64,
    }
    const _: () = assert!(size_of::<Report>() == 0x18);

    /// tai_module_args_t.
    #[repr(C)]
    struct ModuleArgs {
        size: usize,
        pid: c_int,
        args: usize,
        argp: *mut c_void,
        flags: c_int,
    }

    unsafe extern "C" {
        fn sceHidKeyboardEnumerate(handles: *mut c_int, count: c_int) -> c_int;
        // VitaSDK's header says `SceHidKeyboardReport *reports[]`; it is a plain array of reports.
        fn sceHidKeyboardRead(handle: u32, reports: *mut Report, count: c_int) -> c_int;
        fn sceHidKeyboardPeek(handle: u32, reports: *mut Report, count: c_int) -> c_int;
        fn taiLoadStartKernelModuleForUser(path: *const c_char, args: *mut ModuleArgs) -> c_int;
    }

    pub fn read() -> Option<(u8, u8, [u8; 6])> {
        let mut r = Report::default();
        // SAFETY: room for the one report asked for.
        let n = unsafe { sceHidKeyboardRead(HANDLE, &mut r, 1) };
        (n == 1).then_some((r.modifiers[0], r.modifiers[1], r.keycodes))
    }

    pub fn version() -> i32 {
        // SAFETY: no buffer and no reports: the plugin answers with its version, the system with an error.
        unsafe { sceHidKeyboardPeek(HANDLE, core::ptr::null_mut(), 0) }
    }

    pub fn load(path: &CStr) -> i32 {
        let mut args =
            ModuleArgs { size: size_of::<ModuleArgs>(), pid: 0, args: 0, argp: core::ptr::null_mut(), flags: 0 };
        // SAFETY: a C string and taiHEN's own argument struct, both alive for the call.
        unsafe { taiLoadStartKernelModuleForUser(path.as_ptr(), &mut args) }
    }

    pub fn seen() -> bool {
        let mut h = [0; 8];
        // SAFETY: room for the eight handles asked for.
        let n = unsafe { sceHidKeyboardEnumerate(h.as_mut_ptr(), 8) };
        h.iter().take(n.max(0) as usize).any(|h| *h as u32 == HANDLE)
    }
}

#[cfg(not(target_os = "vita"))]
mod sys {
    pub fn read() -> Option<(u8, u8, [u8; 6])> {
        None
    }
    pub fn version() -> i32 {
        -1
    }
    pub fn load(_: &core::ffi::CStr) -> i32 {
        -1
    }
    pub fn seen() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(k: &mut Keyboard, now: u64) -> Vec<(u8, bool, bool, Option<char>)> {
        std::iter::from_fn(|| k.take(now)).map(|e| (e.usage, e.down, e.repeat, e.text)).collect()
    }

    #[test]
    fn press_release_repeat() {
        let mut k = Keyboard::default();
        k.feed(SHIFT & 0x0F, 0, [4, 5, 0, 0, 0, 0], 0);
        assert_eq!(
            events(&mut k, 0),
            [(0xE1, true, false, None), (4, true, false, Some('A')), (5, true, false, Some('B'))]
        );
        assert!(k.held(4) && k.held(0xE1) && !k.held(0) && !k.held(6));
        // A released while B stays held and moves to A's place.
        k.feed(0, 0, [5, 0, 0, 0, 0, 0], 1);
        assert_eq!(events(&mut k, 1), [(0xE1, false, false, None), (4, false, false, None)]);
        assert_eq!(events(&mut k, 499_999), []);
        assert_eq!(events(&mut k, 500_000), [(5, true, true, Some('b'))]);
        assert_eq!(events(&mut k, 900_000), [(5, true, true, Some('b'))]);
        k.feed(0, 0, [0; 6], 900_001);
        assert_eq!(events(&mut k, 9_000_000), [(5, false, false, None)]);
        // The most one report can make.
        k.feed(0, 0, [4, 5, 6, 7, 8, 9], 0);
        k.feed(0xFF, 0, [10, 11, 12, 13, 14, 15], 0);
        assert_eq!(events(&mut k, 0).len(), 20);
    }

    #[test]
    fn typing() {
        assert_eq!(text(4, 0, CAPS_LOCK), Some('A'));
        assert_eq!(text(4, SHIFT, CAPS_LOCK), Some('a'));
        assert_eq!(text(4, 1, 0), None);
        assert_eq!((text(0x38, 0, 0), text(0x38, 2, 0)), (Some('/'), Some('?')));
        assert_eq!((text(0x62, 0, 0), text(0x62, 0, NUM_LOCK)), (None, Some('0')));
        assert_eq!((text(0x62, 2, NUM_LOCK), text(0x28, 0, 0)), (None, None));
    }
}
