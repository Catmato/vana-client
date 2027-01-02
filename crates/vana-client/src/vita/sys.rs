//! The Vita's system side: C functions the client's dependencies call that newlib lacks, the heap's size, the pad
//! (SceCtrl) and newlib's heap figures.

use std::ffi::{c_char, c_int, c_void};

/// newlib's heap (Rust's allocator) as one block of this size, taken at start (sbrk.c reads this weak symbol).
/// vitaGL then takes the RAM left over for its own pools (render/vita init). 200 MiB since build 059 (chosen over 240):
/// at 128 every big zone's collision was refused; vitaGL's pool, ~200 MiB then, never had more than ~37 in use (console
/// run 032), so it keeps ~128 for effects to come. The emulator loaded the 14 biggest zones with 240 (run 034).
#[unsafe(no_mangle)]
pub static _newlib_heap_size_user: c_int = 200 << 20;

/// `dirs` (config.rs data_dir) looks up the home directory with getpwuid_r. The Vita has no user database, so the
/// answer is "no such user": `*result` NULL with a 0 return, which dirs reads as no home directory (the files the
/// client writes go beside FFXI_CONFIG, set by vita::main).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpwuid_r(
    _uid: u32,
    _pwd: *mut c_void,
    _buf: *mut c_char,
    _buflen: usize,
    result: *mut *mut c_void,
) -> c_int {
    if !result.is_null() {
        unsafe { *result = std::ptr::null_mut() };
    }
    0
}

/// newlib for the Vita has no readlink, but std links one in once the event VM is in (std's fs::read_link /
/// current_exe paths). The Vita has no symbolic links: always "not a link" (-1, EINVAL is not set: std reads the
/// return only as an error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readlink(_path: *const c_char, _buf: *mut c_char, _len: usize) -> isize {
    -1
}

/// SceCtrlData (psp2/ctrl.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CtrlData {
    time_stamp: u64,
    buttons: u32,
    lx: u8,
    ly: u8,
    rx: u8,
    ry: u8,
    pressure: [u8; 12],
    reserved: [u8; 4],
}

unsafe extern "C" {
    fn sceCtrlSetSamplingMode(mode: c_int) -> c_int;
    fn sceCtrlPeekBufferPositive(port: c_int, data: *mut CtrlData, count: c_int) -> c_int;
    fn sceCtrlPeekBufferPositive2(port: c_int, data: *mut CtrlData, count: c_int) -> c_int;
    fn sceCtrlGetControllerPortInfo(info: *mut [u8; 16]) -> c_int;
    fn mallinfo() -> MallInfo;
}

/// SCE_CTRL_MODE_ANALOG.
const MODE_ANALOG: c_int = 1;

pub mod button {
    pub const SELECT: u32 = 0x0001;
    pub const START: u32 = 0x0008;
    pub const UP: u32 = 0x0010;
    pub const RIGHT: u32 = 0x0020;
    pub const DOWN: u32 = 0x0040;
    pub const LEFT: u32 = 0x0080;
    /// The handheld's L / R; L1 / R1 on a PS TV's DualShock (pad_read maps them here).
    pub const L_TRIGGER: u32 = 0x0100;
    pub const R_TRIGGER: u32 = 0x0200;
    /// A PS TV DualShock's L2 / R2 (the wireless read's 0x100 / 0x200, moved by pad_read) and L3 / R3 (stick
    /// clicks, as read). The handheld has none of these.
    pub const L2: u32 = 0x0100_0000;
    pub const R2: u32 = 0x0200_0000;
    pub const L3: u32 = 0x0002;
    pub const R3: u32 = 0x0004;
    pub const TRIANGLE: u32 = 0x1000;
    pub const CIRCLE: u32 = 0x2000;
    pub const CROSS: u32 = 0x4000;
    pub const SQUARE: u32 = 0x8000;
}

/// One reading of the pad: buttons held, and both sticks in -1..1 (x right, y down), dead zone taken out.
#[derive(Clone, Copy, Default, Debug)]
pub struct Pad {
    pub buttons: u32,
    pub left: [f32; 2],
    pub right: [f32; 2],
    /// `right` came from the USB keyboard's camera keys (vita/keyboard.rs), not the stick: the camera takes the
    /// keyboard's up / down and left / right senses then.
    pub right_keys: bool,
}

impl Pad {
    pub fn held(&self, b: u32) -> bool {
        self.buttons & b != 0
    }
}

unsafe extern "C" {
    fn scePowerSetArmClockFrequency(freq: i32) -> i32;
    fn scePowerSetBusClockFrequency(freq: i32) -> i32;
    fn scePowerSetGpuClockFrequency(freq: i32) -> i32;
    fn scePowerSetGpuXbarClockFrequency(freq: i32) -> i32;
    fn scePowerGetArmClockFrequency() -> i32;
    fn scePowerGetBusClockFrequency() -> i32;
    fn scePowerGetGpuClockFrequency() -> i32;
    fn scePowerGetGpuXbarClockFrequency() -> i32;
}

/// The clocks every homebrew on vitaGL raises (user-mode power API): an app starts at the system's defaults (CPU 333
/// MHz, GPU 111), and console run 077's Sea Serpent Grotto spent ~28 ms a frame of CPU at those. Logs before -> after.
pub fn clocks_up() {
    let get = || unsafe {
        [
            scePowerGetArmClockFrequency(),
            scePowerGetBusClockFrequency(),
            scePowerGetGpuClockFrequency(),
            scePowerGetGpuXbarClockFrequency(),
        ]
    };
    let before = get();
    let rc = unsafe {
        [
            scePowerSetArmClockFrequency(444),
            scePowerSetBusClockFrequency(222),
            scePowerSetGpuClockFrequency(222),
            scePowerSetGpuXbarClockFrequency(166),
        ]
    };
    log::info!("clocks (MHz: CPU, bus, GPU, GPU crossbar): {before:?} -> {:?} (results {rc:x?})", get());
}

/// The clocks now (MHz: CPU, bus, GPU, GPU crossbar), for the status lines: a plugin can set them behind our back.
pub fn clocks() -> [i32; 4] {
    unsafe {
        [
            scePowerGetArmClockFrequency(),
            scePowerGetBusClockFrequency(),
            scePowerGetGpuClockFrequency(),
            scePowerGetGpuXbarClockFrequency(),
        ]
    }
}

pub fn pad_init() {
    unsafe { sceCtrlSetSamplingMode(MODE_ANALOG) };
    // What is plugged in (SceCtrlPortInfo: per port 0 none, 1 the Vita's own, 2 PS TV virtual, 4 DS3, 8 DS4).
    let mut info = [0u8; 16];
    let r = unsafe { sceCtrlGetControllerPortInfo(&mut info) };
    log::info!("pad: controller ports {:?} (0 none, 1 Vita, 2 PS TV virtual, 4 DS3, 8 DS4; result {r:#x})", &info[..5]);
    // Port 0 too: on a PS TV the wireless read's port 0 may be the pads merged.
    WIRELESS.store(info[0] == 2, std::sync::atomic::Ordering::Relaxed);
}

/// A PS TV (port 0 is its virtual pad): read the DualShock with sceCtrlPeekBufferPositive2, which reports L2 / R2 /
/// L3 / R3 (console run 073's probe: the handheld read showed only L1 / R1, as L / R, and nothing for the others;
/// the touchpad click shows nowhere).
static WIRELESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The wireless read's bits as the handheld's: L1 / R1 (0x400 / 0x800) -> L / R (0x100 / 0x200), L2 / R2 (0x100 /
/// 0x200) -> button::L2 / R2; the rest (L3 / R3 0x2 / 0x4 included) as they are.
fn from_wireless(b: u32) -> u32 {
    let keep = b & !0x0f00;
    let l1r1 = (b >> 2) & 0x0300;
    let l2r2 = (b & 0x0300) << 16;
    keep | l1r1 | l2r2
}

pub fn pad_read() -> Pad {
    let mut d = CtrlData::default();
    if WIRELESS.load(std::sync::atomic::Ordering::Relaxed) {
        if unsafe { sceCtrlPeekBufferPositive2(0, &mut d, 1) } < 0 {
            return Pad::default();
        }
        d.buttons = from_wireless(d.buttons);
    } else if unsafe { sceCtrlPeekBufferPositive(0, &mut d, 1) } < 0 {
        return Pad::default();
    }
    Pad { buttons: d.buttons, left: stick(d.lx, d.ly), right: stick(d.rx, d.ry), right_keys: false }
}

/// A stick's two bytes (128 centred) as -1..1, with a radial dead zone and the range rescaled past it.
fn stick(x: u8, y: u8) -> [f32; 2] {
    const DEAD: f32 = 0.15;
    let v = glam::Vec2::new((x as f32 - 128.0) / 127.0, (y as f32 - 128.0) / 127.0);
    let m = v.length();
    if m < DEAD {
        return [0.0; 2];
    }
    let k = ((m - DEAD) / (1.0 - DEAD)).min(1.0) / m;
    (v * k).to_array()
}

/// newlib's mallinfo.
#[repr(C)]
struct MallInfo {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
}

/// The heap: (in use, taken from the system), MiB.
pub fn heap_mib() -> (f64, f64) {
    let m = unsafe { mallinfo() };
    let mut used = m.uordblks as f64 / 1048576.0;
    // newlib counts the big-block region as one block in use: what is in use inside it instead.
    if let Some((size, in_use, ..)) = super::alloc::region_stats() {
        used += in_use - size;
    }
    (used, m.arena as f64 / 1048576.0)
}

/// The heap's free space inside what it has taken: (free chunks, MiB). Many chunks for the MiB = fragmented: a big
/// block may fail with room overall.
pub fn heap_free() -> (usize, f64) {
    let m = unsafe { mallinfo() };
    (m.ordblks, m.fordblks as f64 / 1048576.0)
}

#[repr(C)]
struct FreeMemory {
    size: i32,
    user: i32,
    cdram: i32,
    phycont: i32,
}

unsafe extern "C" {
    fn sceKernelGetFreeMemorySize(info: *mut FreeMemory) -> i32;
}

/// The system's free memory outside our heap: (main, CDRAM, physically contiguous), MiB.
pub fn free_mib() -> (f64, f64, f64) {
    let mut m = FreeMemory { size: std::mem::size_of::<FreeMemory>() as i32, user: 0, cdram: 0, phycont: 0 };
    if unsafe { sceKernelGetFreeMemorySize(&mut m) } < 0 {
        return (-1.0, -1.0, -1.0);
    }
    let mib = |v: i32| v as f64 / 1048576.0;
    (mib(m.user), mib(m.cdram), mib(m.phycont))
}

/// SceDateTime (psp2/rtc.h).
#[repr(C)]
#[derive(Default)]
struct DateTime {
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    microsecond: u32,
}

unsafe extern "C" {
    fn sceRtcGetCurrentClockLocalTime(time: *mut DateTime) -> i32;
}

/// The console's time zone offset in seconds (its local clock minus UTC), 0 when it can't be read.
pub fn local_offset() -> i64 {
    let mut t = DateTime::default();
    if unsafe { sceRtcGetCurrentClockLocalTime(&mut t) } < 0 {
        return 0;
    }
    let Ok(local) = jiff::civil::DateTime::new(
        t.year as i16,
        t.month as i8,
        t.day as i8,
        t.hour as i8,
        t.minute as i8,
        t.second as i8,
        0,
    ) else {
        return 0;
    };
    let Ok(as_utc) = local.to_zoned(jiff::tz::TimeZone::UTC) else { return 0 };
    let offset = as_utc.timestamp().as_second() - jiff::Timestamp::now().as_second();
    // Rounded to whole minutes: the two reads are a moment apart.
    (offset as f64 / 60.0).round() as i64 * 60
}

unsafe extern "C" {
    fn sceKernelPowerTick(kind: i32) -> i32;
}

/// Restarts every idle timer (SCE_KERNEL_POWER_TICK_DEFAULT: auto suspend AND the screen dimmer / screen saver):
/// a script's or the remote control's pad input is ours, unseen by the system, so the console went to standby in
/// the middle of a remote run (2026-12-13) and woke to a failed login; with tick 1 (suspend only) the PS TV's
/// screen saver still dimmed the screen during remote runs (user, 2026-12-15).
pub fn stay_awake() {
    unsafe { sceKernelPowerTick(0) };
}

unsafe extern "C" {
    fn sceKernelChangeThreadCpuAffinityMask(thid: i32, mask: i32) -> i32;
    fn sceKernelGetThreadCpuAffinityMask(thid: i32) -> i32;
}

/// The calling thread's CPU affinity mask (0 = the default: any of the game's three cores).
pub fn cpu_mask() -> i32 {
    unsafe { sceKernelGetThreadCpuAffinityMask(0) }
}

/// Pins the calling thread to the given user cores (bits 0..2 = cores 0..2; SCE_KERNEL_CPU_MASK_USER_n =
/// 0x10000 << n). The budget pass (console run 039): with every thread free to run anywhere, the loader's model
/// decodes and the sub-area's ground builds shared the main thread's core and stalled frames 40-85 ms (the
/// scheduler runs a thread of the same priority until it blocks). Logs the mask before and after.
pub fn pin(name: &str, cores: u8) {
    let before = cpu_mask();
    let r = unsafe { sceKernelChangeThreadCpuAffinityMask(0, ((cores & 7) as i32) << 16) };
    let (main, ..) = free_mib();
    log::info!(
        "thread {name}: CPU mask {before:#x} -> {:#x} (result {r:#x}); system free: main {main:.2} MiB",
        cpu_mask()
    );
}

/// The system's text-entry dialog (SceImeDialog, a common dialog: vitaGL draws it over our frame while the swap is
/// told so, render::end_frame(true)). One line of Basic Latin text, up to MAX_TEXT characters.
pub struct Ime {
    title: Box<[u16]>,
    initial: Box<[u16]>,
    text: Box<[u16]>,
}

/// SceImeDialogParam (vitasdk psp2/ime_dialog.h, 0xA8 bytes) and its SceCommonDialogParam (0x4C).
#[repr(C)]
struct ImeDialogParam {
    sdk_version: u32,
    input_method: u32,
    supported_languages: u64,
    languages_forced: i32,
    kind: u32,
    option: u32,
    filter: usize,
    dialog_mode: u32,
    text_box_mode: u32,
    title: *const u16,
    max_text_length: u32,
    initial_text: *mut u16,
    input_text_buffer: *mut u16,
    common: CommonDialogParam,
    enter_label: u8,
    reserved: [u8; 35],
}

#[repr(C)]
struct CommonDialogParam {
    infobar: usize,
    bg_color: usize,
    dimmer_color: usize,
    reserved: [u8; 60],
    magic: u32,
}

#[repr(C)]
#[derive(Default)]
struct ImeDialogResult {
    result: i32,
    button: i32,
    reserved: [u8; 28],
}

const _: () = assert!(std::mem::size_of::<ImeDialogParam>() == 0xA8);
const _: () = assert!(std::mem::size_of::<CommonDialogParam>() == 0x4C);
const _: () = assert!(std::mem::size_of::<ImeDialogResult>() == 0x24);

unsafe extern "C" {
    fn sceImeDialogInit(param: *const ImeDialogParam) -> i32;
    fn sceImeDialogGetStatus() -> i32;
    fn sceImeDialogGetResult(result: *mut ImeDialogResult) -> i32;
    fn sceImeDialogTerm() -> i32;
    fn sceImeDialogAbort() -> i32;
}

impl Ime {
    /// The longest line the dialog takes (the chat line's limit, c2s 0x0B5).
    pub const MAX_TEXT: usize = 120;

    /// Opens the dialog; None when the system refused it (its error logged).
    pub fn open(title: &str, initial: &str) -> Option<Ime> {
        Self::open_kind(title, initial, 1)
    }

    /// A dialog for digits (SCE_IME_TYPE_NUMBER).
    pub fn open_number(title: &str, initial: &str) -> Option<Ime> {
        Self::open_kind(title, initial, 2)
    }

    /// A password's dialog: the text shown as dots while typed (SCE_IME_DIALOG_TEXTBOX_MODE_PASSWORD).
    pub fn open_secret(title: &str, initial: &str) -> Option<Ime> {
        Self::open_mode(title, initial, 1, 1)
    }

    /// `kind`: SceImeType (1 basic Latin, 2 number).
    fn open_kind(title: &str, initial: &str, kind: u32) -> Option<Ime> {
        Self::open_mode(title, initial, kind, 2)
    }

    /// `text_box`: SceImeDialogTextboxMode (1 password, 2 with a clear button).
    fn open_mode(title: &str, initial: &str, kind: u32, text_box: u32) -> Option<Ime> {
        let utf16 = |s: &str, n: usize| {
            let mut v: Vec<u16> = s.encode_utf16().take(n).collect();
            v.resize(n + 1, 0);
            v.into_boxed_slice()
        };
        let mut ime = Ime {
            title: utf16(title, 127),
            initial: utf16(initial, Self::MAX_TEXT),
            text: vec![0u16; Self::MAX_TEXT + 1].into_boxed_slice(),
        };
        let mut p: ImeDialogParam = unsafe { std::mem::zeroed() };
        p.sdk_version = 0x0357_0011;
        p.supported_languages = 0x4; // SCE_IME_LANGUAGE_ENGLISH
        p.kind = kind as _; // SCE_IME_TYPE_BASIC_LATIN 1, SCE_IME_TYPE_NUMBER 2
        p.option = if kind == 1 { 0x2 } else { 0 }; // SCE_IME_OPTION_NO_AUTO_CAPITALIZATION
        p.dialog_mode = 1; // SCE_IME_DIALOG_DIALOG_MODE_WITH_CANCEL
        p.text_box_mode = text_box as _; // SCE_IME_DIALOG_TEXTBOX_MODE_PASSWORD 1, _WITH_CLEAR 2
        p.title = ime.title.as_ptr();
        p.max_text_length = Self::MAX_TEXT as u32;
        p.initial_text = ime.initial.as_mut_ptr();
        p.input_text_buffer = ime.text.as_mut_ptr();
        // _sceCommonDialogSetMagicNumber: the magic plus the parameter's own address.
        let at = &p.common as *const CommonDialogParam as usize as u32;
        p.common.magic = 0xC0D1_A109u32.wrapping_add(at);
        let r = unsafe { sceImeDialogInit(&p) };
        if r < 0 {
            log::warn!("keyboard dialog: sceImeDialogInit {:#010x}", r as u32);
            return None;
        }
        Some(ime)
    }

    /// Closes the dialog as if cancelled (a script answering it: test.keyboard); poll then finishes it.
    pub fn abort(&mut self) {
        unsafe { sceImeDialogAbort() };
    }

    /// While it runs, None; then Some(the text), or Some(None) when cancelled.
    pub fn poll(&mut self) -> Option<Option<String>> {
        // SCE_COMMON_DIALOG_STATUS_FINISHED
        if unsafe { sceImeDialogGetStatus() } != 2 {
            return None;
        }
        let mut r = ImeDialogResult::default();
        unsafe { sceImeDialogGetResult(&mut r) };
        unsafe { sceImeDialogTerm() };
        // SCE_IME_DIALOG_BUTTON_ENTER
        if r.button != 2 {
            return Some(None);
        }
        let n = self.text.iter().position(|&c| c == 0).unwrap_or(self.text.len());
        Some(Some(String::from_utf16_lossy(&self.text[..n])))
    }
}
