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
    /// The handheld's L / R, and L2 / R2 on a PS TV pad.
    pub const L_TRIGGER: u32 = 0x0100;
    pub const R_TRIGGER: u32 = 0x0200;
    /// L1 / R1 on a PS TV pad.
    pub const L1: u32 = 0x0400;
    pub const R1: u32 = 0x0800;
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
}

impl Pad {
    pub fn held(&self, b: u32) -> bool {
        self.buttons & b != 0
    }
}

pub fn pad_init() {
    unsafe { sceCtrlSetSamplingMode(MODE_ANALOG) };
}

pub fn pad_read() -> Pad {
    let mut d = CtrlData::default();
    if unsafe { sceCtrlPeekBufferPositive(0, &mut d, 1) } < 0 {
        return Pad::default();
    }
    Pad { buttons: d.buttons, left: stick(d.lx, d.ly), right: stick(d.rx, d.ry) }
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
    (m.uordblks as f64 / 1048576.0, m.arena as f64 / 1048576.0)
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
    log::info!("thread {name}: CPU mask {before:#x} -> {:#x} (result {r:#x})", cpu_mask());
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
}

impl Ime {
    /// The longest line the dialog takes (the chat line's limit, c2s 0x0B5).
    pub const MAX_TEXT: usize = 120;

    /// Opens the dialog; None when the system refused it (its error logged).
    pub fn open(title: &str, initial: &str) -> Option<Ime> {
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
        p.kind = 1; // SCE_IME_TYPE_BASIC_LATIN
        p.option = 0x2; // SCE_IME_OPTION_NO_AUTO_CAPITALIZATION
        p.dialog_mode = 1; // SCE_IME_DIALOG_DIALOG_MODE_WITH_CANCEL
        p.text_box_mode = 2; // SCE_IME_DIALOG_TEXTBOX_MODE_WITH_CLEAR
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
