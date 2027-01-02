//! The installer's RAR5 archives read over HTTP as one forward stream: SE's FFXIFullSetup_US.part1.exe (a
//! self-extractor) + part2.rar.., or a single .rar. libarchive (the SDK's, BSD licence) walks and decodes them: SE's
//! volumes are COMPRESSED (method 3; checked 2027-01-01), an entry's data split across volumes. It reads the volumes
//! through our callbacks, one GET each from the front; passing over a long entry reopens the volume past it with a
//! range request when the server takes ranges. Nothing of the volumes is kept on the card.
//!
//! A first version walked the headers with a range request each (~170 in 4 s on SE's volumes): SE's CDN (Akamai)
//! then refused every request from that address with 403 "Access Denied" (2026-12-30). Keep the requests few.

use super::http::{Body, Client, Url};
use anyhow::{Result, anyhow, bail};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{self, Read};
use std::time::Instant;

const SIGNATURE: &[u8; 8] = b"Rar!\x1a\x07\x01\x00";
/// How far into the first volume the archive may start (the self-extractor's stub before it).
const SFX_SEARCH: usize = 4 << 20;
/// A skip longer than this is a range request, shorter is read through.
const JUMP: i64 = 16 << 20;
/// Volumes offered to libarchive (it opens one only when the archive says more follow).
const MAX_VOLUMES: usize = 64;
const READ_BUF: usize = 256 << 10;

/// The volume after `url`: "X.part1.exe" -> "X.part2.rar" (the digits' width kept: part01 -> part02).
pub fn next_volume(url: &Url, n: usize) -> Option<Url> {
    let name = url.file_name();
    let lower = name.to_ascii_lowercase();
    let at = lower.rfind(".part")?;
    let digits: String = lower[at + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let stem = &name[..at];
    Some(url.sibling(&format!("{stem}.part{:0w$}.rar", n + 1, w = digits.len())))
}

/// A file entry's header.
#[derive(Debug, Clone)]
pub struct Entry {
    /// '/' separated.
    pub name: String,
    pub size: u64,
    pub dir: bool,
}

#[allow(non_camel_case_types)]
type archive = c_void;
const ARCHIVE_OK: c_int = 0;
const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_WARN: c_int = -20;
const AE_IFMT: u32 = 0o170000;
const AE_IFDIR: u32 = 0o040000;

type ReadCb = unsafe extern "C" fn(*mut archive, *mut c_void, *mut *const c_void) -> isize;
type SkipCb = unsafe extern "C" fn(*mut archive, *mut c_void, i64) -> i64;
type SwitchCb = unsafe extern "C" fn(*mut archive, *mut c_void, *mut c_void) -> c_int;

unsafe extern "C" {
    fn archive_read_new() -> *mut archive;
    fn archive_read_support_format_rar5(a: *mut archive) -> c_int;
    fn archive_read_set_read_callback(a: *mut archive, cb: ReadCb) -> c_int;
    fn archive_read_set_skip_callback(a: *mut archive, cb: SkipCb) -> c_int;
    fn archive_read_set_switch_callback(a: *mut archive, cb: SwitchCb) -> c_int;
    fn archive_read_append_callback_data(a: *mut archive, data: *mut c_void) -> c_int;
    fn archive_read_open1(a: *mut archive) -> c_int;
    fn archive_read_next_header(a: *mut archive, entry: *mut *mut c_void) -> c_int;
    fn archive_read_data(a: *mut archive, buf: *mut c_void, len: usize) -> isize;
    fn archive_read_free(a: *mut archive) -> c_int;
    fn archive_error_string(a: *mut archive) -> *const c_char;
    fn archive_errno(a: *mut archive) -> c_int;
    fn archive_entry_pathname_utf8(e: *mut c_void) -> *const c_char;
    fn archive_entry_pathname(e: *mut c_void) -> *const c_char;
    fn archive_entry_size(e: *mut c_void) -> i64;
    fn archive_entry_filetype(e: *mut c_void) -> u32;
}

/// What the callbacks share: the volumes' connection, and the reads' meter (bytes, microseconds; false stops).
struct Vols<'a> {
    client: Client,
    first: Url,
    /// The volume open now, its connection, the offset of its next byte, its length, whether it takes ranges.
    vol: usize,
    body: Option<Body>,
    pos: u64,
    len: Option<u64>,
    ranges: bool,
    /// Bytes read ahead (the self-extractor search), served first.
    ahead: Vec<u8>,
    buf: Vec<u8>,
    meter: Box<dyn FnMut(usize, u64) -> bool + 'a>,
    /// A callback's failure, reported in place of libarchive's own text.
    err: Option<anyhow::Error>,
    requests: u32,
}

/// One volume's callback data: which volume, and the shared state.
struct Slot<'a> {
    vols: *mut Vols<'a>,
    index: usize,
}

impl Vols<'_> {
    fn url(&self, v: usize) -> Result<Url> {
        if v == 0 {
            return Ok(self.first.clone());
        }
        next_volume(&self.first, v)
            .ok_or_else(|| anyhow!("{}: more volumes follow, but its name has no .partN", self.first))
    }

    /// Volume `vol` from `pos`. A range is asked for from 0 too ("bytes=0-"): a 206 says later skips can use them.
    fn open(&mut self, vol: usize, pos: u64) -> Result<()> {
        self.body = None;
        self.ahead.clear();
        let url = self.url(vol)?;
        let (head, body) = self.client.get(&url, Some((pos, None)))?;
        self.requests += 1;
        self.ranges = head.status == 206;
        self.len = head.total.or(head.length.map(|l| l + pos));
        self.body = Some(body);
        self.vol = vol;
        self.pos = pos;
        if vol == 0 && pos == 0 {
            self.find_signature()?;
        }
        Ok(())
    }

    /// The first volume's archive start: the signature after the self-extractor's code; what follows it is read
    /// ahead and served first.
    fn find_signature(&mut self) -> Result<()> {
        let mut seen = Vec::new();
        loop {
            let n = self.raw_read(READ_BUF)?;
            if n == 0 {
                bail!("{} is not a RAR5 archive", self.first);
            }
            seen.extend_from_slice(&self.buf[..n]);
            if let Some(i) = memchr::memmem::find(&seen, SIGNATURE) {
                self.ahead = seen.split_off(i);
                return Ok(());
            }
            if seen.len() > SFX_SEARCH {
                bail!("{} is not a RAR5 archive", self.first);
            }
        }
    }

    /// Up to `max` bytes of the open volume into `buf`.
    fn raw_read(&mut self, max: usize) -> Result<usize> {
        self.buf.resize(max.max(1), 0);
        let body = self.body.as_mut().ok_or_else(|| anyhow!("no volume open"))?;
        let t = Instant::now();
        let n = body.read(&mut self.buf[..max])?;
        if !(self.meter)(n, t.elapsed().as_micros() as u64) {
            bail!("stopped");
        }
        self.pos += n as u64;
        Ok(n)
    }

    /// The next bytes of volume `v` (opened if it isn't): the slice's length, 0 at its end.
    fn next_bytes(&mut self, v: usize) -> Result<usize> {
        if self.vol != v || self.body.is_none() {
            self.open(v, 0)?;
        }
        if !self.ahead.is_empty() {
            self.buf = std::mem::take(&mut self.ahead);
            return Ok(self.buf.len());
        }
        self.raw_read(READ_BUF)
    }
}

unsafe extern "C" fn on_read(_a: *mut archive, data: *mut c_void, out: *mut *const c_void) -> isize {
    let slot = unsafe { &*(data as *const Slot) };
    let v = unsafe { &mut *slot.vols };
    match v.next_bytes(slot.index) {
        Ok(n) => {
            unsafe { *out = v.buf.as_ptr() as *const c_void };
            n as isize
        }
        Err(e) => {
            v.err.get_or_insert(e);
            -1
        }
    }
}

unsafe extern "C" fn on_skip(_a: *mut archive, data: *mut c_void, want: i64) -> i64 {
    let slot = unsafe { &*(data as *const Slot) };
    let v = unsafe { &mut *slot.vols };
    // Short skips, a server without ranges, or bytes still read ahead: libarchive reads through itself.
    if want < JUMP || !v.ranges || !v.ahead.is_empty() || v.vol != slot.index || v.body.is_none() {
        return 0;
    }
    let room = v.len.map_or(0, |l| l.saturating_sub(v.pos)) as i64;
    let n = want.min(room);
    if n < JUMP {
        return 0;
    }
    match v.open(slot.index, v.pos + n as u64) {
        Ok(()) => n,
        Err(e) => {
            v.err.get_or_insert(e);
            -1
        }
    }
}

unsafe extern "C" fn on_switch(_a: *mut archive, _old: *mut c_void, _new: *mut c_void) -> c_int {
    // The next volume is opened by its first read.
    ARCHIVE_OK
}

/// A RAR5 archive over HTTP, entry by entry.
pub struct Archive<'a> {
    a: *mut archive,
    vols: Box<Vols<'a>>,
    _slots: Vec<Box<Slot<'a>>>,
    /// The current entry's data ended or failed; its bytes decoded and reads made so far.
    done: bool,
    decoded: u64,
    reads: u64,
}

impl<'a> Archive<'a> {
    /// The archive whose first volume is `first`; `meter` sees every read (bytes, microseconds waited) and stops the
    /// walk by answering false.
    pub fn open(client: &Client, first: &Url, meter: impl FnMut(usize, u64) -> bool + 'a) -> Result<Archive<'a>> {
        let mut vols = Box::new(Vols {
            client: client.clone(),
            first: first.clone(),
            vol: usize::MAX,
            body: None,
            pos: 0,
            len: None,
            ranges: false,
            ahead: Vec::new(),
            buf: Vec::new(),
            meter: Box::new(meter),
            err: None,
            requests: 0,
        });
        let count = if next_volume(first, 1).is_some() { MAX_VOLUMES } else { 1 };
        let ptr: *mut Vols = &mut *vols;
        let slots: Vec<Box<Slot>> = (0..count).map(|index| Box::new(Slot { vols: ptr, index })).collect();
        let a = unsafe { archive_read_new() };
        if a.is_null() {
            bail!("libarchive: no memory");
        }
        let mut ar = Archive { a, vols, _slots: Vec::new(), done: true, decoded: 0, reads: 0 };
        unsafe {
            archive_read_support_format_rar5(a);
            archive_read_set_read_callback(a, on_read);
            archive_read_set_skip_callback(a, on_skip);
            archive_read_set_switch_callback(a, on_switch);
            for s in &slots {
                archive_read_append_callback_data(a, &**s as *const Slot as *mut c_void);
            }
        }
        ar._slots = slots;
        let r = unsafe { archive_read_open1(a) };
        if r != ARCHIVE_OK {
            return Err(ar.error("opening the archive"));
        }
        Ok(ar)
    }

    fn error(&mut self, what: &str) -> anyhow::Error {
        if let Some(e) = self.vols.err.take() {
            return e.context(what.to_string());
        }
        let s = unsafe { archive_error_string(self.a) };
        let text = if s.is_null() {
            "unknown error".to_string()
        } else {
            unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
        };
        let errno = unsafe { archive_errno(self.a) };
        anyhow!("{what}: {text} (errno {errno})")
    }

    /// The next file entry (its data then read with `data`, or passed over by the next call), or None at the end.
    pub fn next(&mut self) -> Result<Option<Entry>> {
        let mut e = std::ptr::null_mut();
        let r = unsafe { archive_read_next_header(self.a, &mut e) };
        match r {
            ARCHIVE_EOF => return Ok(None),
            ARCHIVE_OK | ARCHIVE_WARN => {}
            _ => return Err(self.error("reading the archive")),
        }
        let mut name = unsafe { archive_entry_pathname_utf8(e) };
        if name.is_null() {
            name = unsafe { archive_entry_pathname(e) };
        }
        let name = if name.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(name) }.to_string_lossy().replace('\\', "/")
        };
        let size = unsafe { archive_entry_size(e) }.max(0) as u64;
        let dir = unsafe { archive_entry_filetype(e) } & AE_IFMT == AE_IFDIR;
        self.done = false;
        (self.decoded, self.reads) = (0, 0);
        log::info!("rar5: entry {name}, {size} bytes");
        Ok(Some(Entry { name, size, dir }))
    }

    /// The current entry's data, decoded.
    pub fn data(&mut self) -> Data<'_, 'a> {
        Data { ar: self }
    }

    /// GET requests made so far.
    pub fn requests(&self) -> u32 {
        self.vols.requests
    }
}

impl Drop for Archive<'_> {
    fn drop(&mut self) {
        unsafe { archive_read_free(self.a) };
    }
}

pub struct Data<'b, 'a> {
    ar: &'b mut Archive<'a>,
}

impl Read for Data<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ar.done || buf.is_empty() {
            return Ok(0);
        }
        let n = unsafe { archive_read_data(self.ar.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n < 0 {
            self.ar.done = true;
            let what = format!(
                "decoding (libarchive answered {n} to read {} of {} bytes, after {} bytes decoded)",
                self.ar.reads + 1,
                buf.len(),
                self.ar.decoded
            );
            log::warn!("rar5: decoding failed; {}", super::heap_line());
            return Err(io::Error::other(format!("{:#}", self.ar.error(&what))));
        }
        if n == 0 {
            self.ar.done = true;
            // A failed read (the install stopped) can end the data as if it were whole.
            if let Some(e) = self.ar.vols.err.take() {
                return Err(io::Error::other(format!("{e:#}")));
            }
        }
        self.ar.reads += 1;
        self.ar.decoded += n as u64;
        Ok(n as usize)
    }
}
