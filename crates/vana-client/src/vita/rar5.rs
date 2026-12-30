//! The installer's RAR5 archives read over HTTP as one forward stream: SE's FFXIFullSetup_US.part1.exe (a
//! self-extractor) + part2.rar.., or a single .rar. Every entry in them is STORED (method 0), so an entry's bytes are
//! plain runs in the volumes, between its headers. `Walker` reads the volumes front to back, one GET each: headers
//! are parsed from the stream, entries' data handed out (`Walker::data`) or passed over. Passing over a long entry
//! reopens the volume past it with a range request when the server takes ranges; a stopped install resumes at a
//! header with one (`Walker::resume`).
//!
//! A first version walked the headers with a range request each (~170 in 4 s on SE's volumes): SE's CDN (Akamai)
//! then refused every request from that address with 403 "Access Denied" (2026-12-30). Keep the requests few.

use super::http::{Body, Client, Url};
use anyhow::{Result, anyhow, bail};
use std::io::{self, Read};

const SIGNATURE: &[u8; 8] = b"Rar!\x1a\x07\x01\x00";
/// How far into the first volume the archive may start (the self-extractor's stub before it).
const SFX_SEARCH: usize = 4 << 20;
/// Data longer than this is passed over by a range request, shorter is read through.
const JUMP: u64 = 16 << 20;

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
    pub stored: bool,
    /// Where its header starts, for `Walker::resume`.
    pub at: Place,
}

/// A place in the archive: a volume and an offset in it.
pub type Place = (usize, u64);

pub struct Walker {
    client: Client,
    first: Url,
    vol: usize,
    /// The offset in `vol` of the next byte read.
    pos: u64,
    body: Option<Body>,
    /// Bytes read ahead (the self-extractor search), served first.
    ahead: Vec<u8>,
    /// The volume can be reopened at an offset (a range answered 206).
    ranges: bool,
    /// The current entry's data left in this volume, and whether it goes on in the next.
    left: u64,
    split_after: bool,
    pub requests: u32,
}

fn vint(b: &[u8], p: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for k in 0..10 {
        let byte = *b.get(*p).ok_or_else(|| anyhow!("header cut short"))?;
        *p += 1;
        v |= ((byte & 0x7f) as u64) << (7 * k);
        if byte & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!("a bad number in a header")
}

/// A parsed header: kind, flags, data size, and its bytes with where the common fields end.
struct Header {
    kind: u64,
    flags: u64,
    data: u64,
    bytes: Vec<u8>,
    rest: usize,
}

impl Walker {
    /// The archive whose first volume is `first`, from its start.
    pub fn open(client: &Client, first: &Url) -> Result<Walker> {
        let mut w = Walker::new(client, first);
        w.reopen(0, 0)?;
        // The archive's start: the signature after the self-extractor's code.
        let mut seen = Vec::new();
        let mut buf = vec![0u8; 64 << 10];
        loop {
            let n = w.raw_read(&mut buf)?;
            if n == 0 {
                bail!("{first} is not a RAR5 archive");
            }
            seen.extend_from_slice(&buf[..n]);
            if let Some(i) = memchr::memmem::find(&seen, SIGNATURE) {
                w.ahead = seen.split_off(i + 8);
                w.pos = (i + 8) as u64;
                return Ok(w);
            }
            if seen.len() > SFX_SEARCH {
                bail!("{first} is not a RAR5 archive");
            }
        }
    }

    /// Picks up at a header found before (`Entry::at`, `place`).
    pub fn resume(client: &Client, first: &Url, at: Place) -> Result<Walker> {
        let mut w = Walker::new(client, first);
        w.reopen(at.0, at.1)?;
        if !w.ranges && at.1 > 0 {
            bail!("the server does not answer byte ranges, so the install can't resume");
        }
        Ok(w)
    }

    fn new(client: &Client, first: &Url) -> Walker {
        Walker {
            client: client.clone(),
            first: first.clone(),
            vol: 0,
            pos: 0,
            body: None,
            ahead: Vec::new(),
            ranges: false,
            left: 0,
            split_after: false,
            requests: 0,
        }
    }

    fn volume(&self, v: usize) -> Result<Url> {
        if v == 0 {
            return Ok(self.first.clone());
        }
        next_volume(&self.first, v)
            .ok_or_else(|| anyhow!("{}: more volumes follow, but its name has no .partN", self.first))
    }

    /// Volume `vol` from `pos`. A range is asked for from 0 too ("bytes=0-"): a 206 says later jumps can use them.
    fn reopen(&mut self, vol: usize, pos: u64) -> Result<()> {
        self.body = None;
        self.ahead.clear();
        let url = self.volume(vol)?;
        let (head, body) = self.client.get(&url, Some((pos, None)))?;
        self.requests += 1;
        self.ranges = head.status == 206;
        self.body = Some(body);
        self.vol = vol;
        self.pos = pos;
        Ok(())
    }

    fn raw_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.ahead.is_empty() {
            let n = buf.len().min(self.ahead.len());
            buf[..n].copy_from_slice(&self.ahead[..n]);
            self.ahead.drain(..n);
            self.pos += n as u64;
            return Ok(n);
        }
        let Some(b) = self.body.as_mut() else { return Ok(0) };
        let n = b.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let n = self.raw_read(buf)?;
            if n == 0 {
                bail!("the archive ends inside a header");
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    fn skip(&mut self, n: u64) -> Result<()> {
        if n > JUMP && self.ranges {
            let (v, p) = (self.vol, self.pos + n);
            return self.reopen(v, p);
        }
        let mut left = n;
        let mut buf = vec![0u8; 64 << 10];
        while left > 0 {
            let k = self.raw_read(&mut buf[..left.min(64 << 10) as usize])?;
            if k == 0 {
                bail!("the archive ends inside an entry");
            }
            left -= k as u64;
        }
        Ok(())
    }

    fn header(&mut self) -> Result<Header> {
        let mut crc = [0u8; 4];
        self.read_exact(&mut crc)?;
        // The header's size (a vint), then that many bytes; the CRC covers both.
        let mut all = Vec::new();
        let mut size = 0u64;
        for k in 0..4 {
            let mut b = [0u8];
            self.read_exact(&mut b)?;
            all.push(b[0]);
            size |= ((b[0] & 0x7f) as u64) << (7 * k);
            if b[0] & 0x80 == 0 {
                break;
            }
            if k == 3 {
                bail!("a header size too large: not a RAR5 archive");
            }
        }
        let at = all.len();
        all.resize(at + size as usize, 0);
        self.read_exact(&mut all[at..])?;
        if crc32(&all) != u32::from_le_bytes(crc) {
            bail!("a header in {} failed its checksum", self.volume(self.vol)?.file_name());
        }
        let bytes = all.split_off(at);
        let mut p = 0;
        let kind = vint(&bytes, &mut p)?;
        let flags = vint(&bytes, &mut p)?;
        if flags & 1 != 0 {
            vint(&bytes, &mut p)?;
        }
        let data = if flags & 2 != 0 { vint(&bytes, &mut p)? } else { 0 };
        Ok(Header { kind, flags, data, bytes, rest: p })
    }

    fn file_fields(h: &Header) -> Result<(String, u64, bool, bool)> {
        let (b, mut p) = (&h.bytes, h.rest);
        let file_flags = vint(b, &mut p)?;
        let size = vint(b, &mut p)?;
        vint(b, &mut p)?; // attributes
        if file_flags & 2 != 0 {
            p += 4;
        }
        if file_flags & 4 != 0 {
            p += 4;
        }
        let comp = vint(b, &mut p)?;
        vint(b, &mut p)?; // host OS
        let n = vint(b, &mut p)? as usize;
        let name = String::from_utf8_lossy(b.get(p..p + n).ok_or_else(|| anyhow!("a name past its header"))?)
            .replace('\\', "/");
        Ok((name, size, file_flags & 1 != 0, (comp >> 7) & 7 == 0))
    }

    /// Onto the next volume after an end header that says more follow.
    fn next_vol(&mut self) -> Result<()> {
        let v = self.vol + 1;
        let url = self.volume(v)?;
        self.reopen(v, 0)?;
        let mut sig = [0u8; 8];
        self.read_exact(&mut sig)?;
        if &sig != SIGNATURE {
            bail!("{url} is not the next RAR5 volume");
        }
        Ok(())
    }

    /// The next file entry (its data then read with `data`, or passed over by the next call), or None at the end.
    pub fn next(&mut self) -> Result<Option<Entry>> {
        self.pass()?;
        loop {
            let at = (self.vol, self.pos);
            let h = self.header()?;
            match h.kind {
                2 => {
                    if h.flags & 0x8 != 0 {
                        bail!("an entry continues from a volume that did not start it");
                    }
                    let (name, size, dir, stored) = Self::file_fields(&h)?;
                    self.left = h.data;
                    self.split_after = h.flags & 0x10 != 0;
                    return Ok(Some(Entry { name, size, dir, stored, at }));
                }
                4 => bail!("the archive is encrypted"),
                5 => {
                    let mut p = h.rest;
                    if vint(&h.bytes, &mut p).unwrap_or(0) & 1 == 0 {
                        return Ok(None);
                    }
                    self.next_vol()?;
                }
                _ => self.skip(h.data)?,
            }
        }
    }

    /// The current entry's data passed over.
    pub fn pass(&mut self) -> Result<()> {
        loop {
            let n = std::mem::take(&mut self.left);
            self.skip(n)?;
            if !self.split_after {
                return Ok(());
            }
            self.continue_entry()?;
        }
    }

    /// The current entry's next piece, in the next volume.
    fn continue_entry(&mut self) -> Result<()> {
        loop {
            let h = self.header()?;
            match h.kind {
                5 => self.next_vol()?,
                2 if h.flags & 0x8 != 0 => {
                    self.left = h.data;
                    self.split_after = h.flags & 0x10 != 0;
                    return Ok(());
                }
                2 => bail!("an entry split across volumes has no continuation"),
                _ => self.skip(h.data)?,
            }
        }
    }

    /// The current entry's data as a stream.
    pub fn data(&mut self) -> Data<'_> {
        Data { w: self }
    }

    /// Where the walk is now: after an entry is read to its end, its next header's place.
    pub fn place(&self) -> Place {
        (self.vol, self.pos)
    }
}

pub struct Data<'a> {
    w: &'a mut Walker,
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.w.left > 0 {
                let want = buf.len().min(self.w.left as usize);
                let n = self.w.raw_read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the volume ends inside an entry"));
                }
                self.w.left -= n as u64;
                return Ok(n);
            }
            if !self.w.split_after {
                return Ok(0);
            }
            self.w.continue_entry().map_err(|e| io::Error::other(format!("{e:#}")))?;
        }
    }
}

/// CRC-32 (IEEE), as RAR5 headers carry.
fn crc32(b: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb88320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    !b.iter().fold(!0u32, |c, &x| t[((c ^ x as u32) & 0xff) as usize] ^ (c >> 8))
}
