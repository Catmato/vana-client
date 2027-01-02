//! Sequential CAB extraction. The `cab` crate restarts a folder's decompression for
//! every file it opens; MSI cabinets pack thousands of files per folder, so this reads
//! each folder once, front to back. Handles stored and MSZIP folders only.

use anyhow::{Result, bail};
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::fs;
#[cfg(not(target_os = "vita"))]
use std::io::BufWriter;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

struct Folder {
    offset: u32,
    blocks: u16,
    compression: u16,
}

struct Entry {
    name: String,
    size: u32,
    folder_offset: u32,
    folder: u16,
}

pub struct Extracted {
    pub name: String,
    pub path: PathBuf,
    pub md5: [u8; 16],
    // The Vita's install record (vita/install.rs); the desktop's install checks MD5s only.
    #[cfg_attr(not(target_os = "vita"), allow(dead_code))]
    pub size: u64,
    /// The bytes summed as signed (the patch manifest's signature: patch::Sig).
    #[cfg_attr(not(target_os = "vita"), allow(dead_code))]
    pub sum: i32,
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn read_cstr<R: Read>(r: &mut R) -> io::Result<String> {
    let mut s = Vec::new();
    let mut b = [0u8; 1];
    loop {
        r.read_exact(&mut b)?;
        if b[0] == 0 {
            return Ok(String::from_utf8_lossy(&s).into_owned());
        }
        s.push(b[0]);
    }
}

/// Uncompressed bytes of one folder, block by block.
struct FolderStream<'a, R> {
    r: &'a mut R,
    blocks_left: u16,
    data_reserve: usize,
    compression: u16,
    inflate: flate2::Decompress,
    dict: Vec<u8>,
    block: Vec<u8>,
    pos: usize,
}

impl<R: Read> FolderStream<'_, R> {
    fn next_block(&mut self) -> io::Result<bool> {
        if self.blocks_left == 0 {
            return Ok(false);
        }
        self.blocks_left -= 1;
        let mut hdr = [0u8; 8];
        self.r.read_exact(&mut hdr)?;
        let (packed, unpacked) = (u16le(&hdr, 4) as usize, u16le(&hdr, 6) as usize);
        let mut skip = vec![0u8; self.data_reserve];
        self.r.read_exact(&mut skip)?;
        let mut data = vec![0u8; packed];
        self.r.read_exact(&mut data)?;
        self.pos = 0;
        if self.compression == 0 {
            self.block = data;
            return Ok(true);
        }
        if data.len() < 2 || &data[..2] != b"CK" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad MSZIP block signature"));
        }
        // Each MSZIP block is its deflate stream seeded with the previous 32 KiB;
        // a stored block replays that history into the window.
        self.inflate.reset(false);
        if !self.dict.is_empty() {
            let n = self.dict.len() as u16;
            let mut seed = vec![0u8];
            seed.extend_from_slice(&n.to_le_bytes());
            seed.extend_from_slice(&(!n).to_le_bytes());
            seed.extend_from_slice(&self.dict);
            let mut sink = Vec::with_capacity(self.dict.len());
            self.inflate
                .decompress_vec(&seed, &mut sink, flate2::FlushDecompress::Sync)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        let mut out = Vec::with_capacity(unpacked);
        self.inflate
            .decompress_vec(&data[2..], &mut out, flate2::FlushDecompress::Finish)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if out.len() != unpacked {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "MSZIP block size mismatch"));
        }
        let keep = out.len().min(0x8000);
        let total = self.dict.len() + keep;
        if total > 0x8000 {
            self.dict.drain(..total - 0x8000);
        }
        self.dict.extend_from_slice(&out[out.len() - keep..]);
        self.block = out;
        Ok(true)
    }
}

impl<R: Read> Read for FolderStream<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.block.len() {
            if !timed(0, || self.next_block())? {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.block.len() - self.pos);
        buf[..n].copy_from_slice(&self.block[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The Vita's install measures where its time goes (microseconds): inflating, MD5, writing, creating files, closing
/// them, the whole call.
#[cfg(target_os = "vita")]
pub static TIMES: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[inline]
fn timed<T>(_slot: usize, f: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "vita")]
    {
        let t = std::time::Instant::now();
        let r = f();
        TIMES[_slot].fetch_add(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        r
    }
    #[cfg(not(target_os = "vita"))]
    f()
}

/// A file being written: on the desktop straight through a buffer.
#[cfg(not(target_os = "vita"))]
struct Out {
    f: Option<BufWriter<fs::File>>,
}

#[cfg(not(target_os = "vita"))]
impl Out {
    fn new() -> Out {
        Out { f: None }
    }

    fn create(&mut self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.f = Some(BufWriter::with_capacity(1 << 20, timed(3, || fs::File::create(path))?));
        Ok(())
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        match self.f.as_mut() {
            Some(f) => timed(2, || f.write_all(b)),
            None => Err(io::Error::other("no file open")),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.f.take() {
            timed(2, || f.flush())?;
            timed(4, || drop(f));
        }
        Ok(())
    }

    /// Everything written so far is on disk (the desktop writes in place: nothing to wait for).
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file being written: on the Vita by a thread of its own ("cab-write"), in CHUNK pieces, so inflating, the MD5 and
/// the download go on while the card writes (console, 2027-01-01: writing, creating and closing files took 40-65% of
/// the install's time, all of it on the one thread). Files are created, written and closed in the order asked; the
/// writer's first error is answered by the next call.
#[cfg(target_os = "vita")]
struct Out {
    tx: Option<std::sync::mpsc::SyncSender<Msg>>,
    /// Emptied chunks back from the writer, for reuse.
    back: std::sync::mpsc::Receiver<Vec<u8>>,
    err: std::sync::Arc<std::sync::Mutex<Option<io::Error>>>,
    cur: Vec<u8>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "vita")]
enum Msg {
    Create(PathBuf),
    Data(Vec<u8>),
    Close,
    Sync(std::sync::mpsc::SyncSender<()>),
}

/// The writer's piece size, and how many may wait for it (~CHUNK x QUEUE of memory).
#[cfg(target_os = "vita")]
const CHUNK: usize = 1 << 20;
#[cfg(target_os = "vita")]
const QUEUE: usize = 8;

#[cfg(target_os = "vita")]
impl Out {
    fn new() -> Out {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(QUEUE);
        let (back_tx, back) = std::sync::mpsc::sync_channel::<Vec<u8>>(QUEUE + 2);
        let err = std::sync::Arc::new(std::sync::Mutex::new(None));
        let e2 = err.clone();
        let thread = std::thread::Builder::new()
            .name("cab-write".into())
            .stack_size(64 << 10)
            .spawn(move || {
                crate::vita::sys::pin("cab-write", 0b110);
                let mut file: Option<fs::File> = None;
                let mut failed = false;
                let fail = |e: io::Error, failed: &mut bool| {
                    e2.lock().unwrap().get_or_insert(e);
                    *failed = true;
                };
                for m in rx {
                    match m {
                        Msg::Create(path) if !failed => {
                            let r = path
                                .parent()
                                .map_or(Ok(()), fs::create_dir_all)
                                .and_then(|()| timed(3, || fs::File::create(&path)));
                            match r {
                                Ok(f) => file = Some(f),
                                Err(e) => fail(e, &mut failed),
                            }
                        }
                        Msg::Data(mut b) => {
                            if !failed {
                                let r = match file.as_mut() {
                                    Some(f) => timed(2, || f.write_all(&b)),
                                    None => Err(io::Error::other("no file open")),
                                };
                                if let Err(e) = r {
                                    fail(e, &mut failed);
                                }
                            }
                            b.clear();
                            let _ = back_tx.try_send(b);
                        }
                        Msg::Close => {
                            if let Some(f) = file.take() {
                                timed(4, || drop(f));
                            }
                        }
                        Msg::Sync(done) => {
                            let _ = done.send(());
                        }
                        Msg::Create(_) => {}
                    }
                }
            })
            .ok();
        Out { tx: Some(tx), back, err, cur: Vec::new(), thread }
    }

    fn check(&self) -> io::Result<()> {
        match self.err.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn send(&mut self, m: Msg) -> io::Result<()> {
        self.check()?;
        let tx = self.tx.as_ref().ok_or_else(|| io::Error::other("the writer is gone"))?;
        if self.thread.is_none() {
            return Err(io::Error::other("the writer thread did not start"));
        }
        tx.send(m).map_err(|_| io::Error::other("the writer stopped"))
    }

    fn create(&mut self, path: &Path) -> io::Result<()> {
        self.send(Msg::Create(path.to_path_buf()))
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        if self.cur.capacity() == 0 {
            self.cur = self.back.try_recv().unwrap_or_else(|_| Vec::with_capacity(CHUNK));
        }
        self.cur.extend_from_slice(b);
        if self.cur.len() >= CHUNK {
            let full = std::mem::take(&mut self.cur);
            self.send(Msg::Data(full))?;
        }
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        if !self.cur.is_empty() {
            let rest = std::mem::take(&mut self.cur);
            self.send(Msg::Data(rest))?;
        }
        self.send(Msg::Close)
    }

    /// Waits until everything asked so far is written (and answers the writer's error, if any).
    fn sync(&mut self) -> io::Result<()> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.send(Msg::Sync(tx))?;
        rx.recv().map_err(|_| io::Error::other("the writer stopped"))?;
        self.check()
    }
}

#[cfg(target_os = "vita")]
impl Drop for Out {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Extracts every file `dest_for` maps to a path, reporting uncompressed bytes as they are written.
pub fn extract_all<R: Read + Seek>(
    reader: R,
    mut dest_for: impl FnMut(&str) -> Option<PathBuf>,
    mut on_bytes: impl FnMut(u64),
) -> Result<Vec<Extracted>> {
    let mut r = BufReader::with_capacity(1 << 20, reader);
    let mut hdr = [0u8; 36];
    r.read_exact(&mut hdr)?;
    if &hdr[..4] != b"MSCF" {
        bail!("not a cabinet");
    }
    let (files_offset, n_folders, n_files, flags) =
        (u32le(&hdr, 16), u16le(&hdr, 26), u16le(&hdr, 28), u16le(&hdr, 30));
    let (mut folder_reserve, mut data_reserve) = (0usize, 0usize);
    if flags & 4 != 0 {
        let mut res = [0u8; 4];
        r.read_exact(&mut res)?;
        folder_reserve = res[2] as usize;
        data_reserve = res[3] as usize;
        io::copy(&mut (&mut r).take(u16le(&res, 0) as u64), &mut io::sink())?;
    }
    if flags & 3 != 0 {
        bail!("multi-volume cabinets are not supported");
    }
    let mut folders = Vec::new();
    for _ in 0..n_folders {
        let mut f = vec![0u8; 8 + folder_reserve];
        r.read_exact(&mut f)?;
        folders.push(Folder { offset: u32le(&f, 0), blocks: u16le(&f, 4), compression: u16le(&f, 6) & 0x0f });
    }
    if let Some(f) = folders.iter().find(|f| f.compression > 1) {
        bail!("unsupported cabinet compression type {}", f.compression);
    }
    r.seek(SeekFrom::Start(files_offset as u64))?;
    let mut entries = Vec::with_capacity(n_files as usize);
    for _ in 0..n_files {
        let mut f = [0u8; 16];
        r.read_exact(&mut f)?;
        let name = read_cstr(&mut r)?;
        entries.push(Entry { name, size: u32le(&f, 0), folder_offset: u32le(&f, 4), folder: u16le(&f, 8) });
    }

    let mut done = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut out = Out::new();
    for (index, folder) in folders.iter().enumerate() {
        let mut files: Vec<&Entry> = entries.iter().filter(|e| e.folder as usize == index).collect();
        files.sort_by_key(|e| e.folder_offset);
        r.seek(SeekFrom::Start(folder.offset as u64))?;
        let mut stream = FolderStream {
            r: &mut r,
            blocks_left: folder.blocks,
            data_reserve,
            compression: folder.compression,
            inflate: flate2::Decompress::new(false),
            dict: Vec::with_capacity(0x8000),
            block: Vec::new(),
            pos: 0,
        };
        let mut at = 0u64;
        // WiX stores identical files once; later entries point back at the same bytes. A run's bytes go to its
        // first wanted entry, even when an unwanted one comes first.
        let dests: Vec<Option<PathBuf>> = files.iter().map(|e| dest_for(&e.name)).collect();
        let mut first_wanted: HashMap<(u32, u32), PathBuf> = HashMap::new();
        for (e, dest) in files.iter().zip(&dests) {
            if let Some(path) = dest {
                first_wanted.entry((e.folder_offset, e.size)).or_insert_with(|| path.clone());
            }
        }
        // Every run streamed, wanted or not: where its bytes went and their MD5.
        let mut stored: HashMap<(u32, u32), Option<(PathBuf, [u8; 16], i32)>> = HashMap::new();
        for (e, dest) in files.iter().zip(dests) {
            let key = (e.folder_offset, e.size);
            if (e.folder_offset as u64) < at {
                let Some(source) = stored.get(&key) else {
                    bail!("{}: overlaps another file in the cabinet", e.name);
                };
                let (Some(path), Some((src, md5, sum))) = (dest, source.clone()) else { continue };
                if path != src {
                    // The copy reads what the writer has written.
                    out.sync()?;
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::copy(&src, &path)?;
                    on_bytes(e.size as u64);
                }
                done.push(Extracted { name: e.name.clone(), path, md5, size: e.size as u64, sum });
                continue;
            }
            let skip = e.folder_offset as u64 - at;
            io::copy(&mut (&mut stream).take(skip), &mut io::sink())?;
            at = e.folder_offset as u64 + e.size as u64;
            let mut part = (&mut stream).take(e.size as u64);
            let wanted = dest.is_some();
            let Some(path) = dest.or_else(|| first_wanted.get(&key).cloned()) else {
                io::copy(&mut part, &mut io::sink())?;
                stored.insert(key, None);
                continue;
            };
            out.create(&path)?;
            let mut md5 = Md5::new();
            let mut sum = 0i32;
            let mut written = 0u64;
            loop {
                let n = part.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                timed(1, || {
                    md5.update(&buf[..n]);
                    sum = buf[..n].iter().fold(sum, |s, &b| s.wrapping_add(b as i8 as i32));
                });
                out.write(&buf[..n])?;
                written += n as u64;
                on_bytes(n as u64);
            }
            out.close()?;
            if written != e.size as u64 {
                bail!("{}: cabinet ended after {written} of {} bytes", e.name, e.size);
            }
            let md5: [u8; 16] = md5.finalize().into();
            stored.insert(key, Some((path.clone(), md5, sum)));
            if wanted {
                done.push(Extracted { name: e.name.clone(), path, md5, size: written, sum });
            }
        }
    }
    // Every file on the card before the caller records the cabinet as done.
    out.sync()?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A stored one-folder cabinet: `data` in one block, `files` as (name, folder offset, size).
    fn cabinet(data: &[u8], files: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut entries = Vec::new();
        for &(name, offset, size) in files {
            entries.extend(size.to_le_bytes());
            entries.extend(offset.to_le_bytes());
            entries.extend([0u8; 8]); // folder 0, date, time, attributes
            entries.extend(name.as_bytes());
            entries.push(0);
        }
        let files_at = 36 + 8;
        let mut c = vec![0u8; 36];
        c[..4].copy_from_slice(b"MSCF");
        c[16..20].copy_from_slice(&(files_at as u32).to_le_bytes());
        c[26..28].copy_from_slice(&1u16.to_le_bytes());
        c[28..30].copy_from_slice(&(files.len() as u16).to_le_bytes());
        c.extend(((files_at + entries.len()) as u32).to_le_bytes());
        c.extend(1u16.to_le_bytes()); // one block
        c.extend(0u16.to_le_bytes()); // stored
        c.extend(entries);
        c.extend([0u8; 4]); // checksum
        c.extend((data.len() as u16).to_le_bytes());
        c.extend((data.len() as u16).to_le_bytes());
        c.extend(data);
        c
    }

    fn extract(cab: &[u8], dir: &Path, wanted: &[&str]) -> Result<Vec<(String, Vec<u8>, [u8; 16])>> {
        let done = extract_all(io::Cursor::new(cab), |name| wanted.contains(&name).then(|| dir.join(name)), |_| {})?;
        Ok(done.into_iter().map(|x| (x.name, fs::read(&x.path).unwrap(), x.md5)).collect())
    }

    /// WiX shared bytes: a wanted copy whose first entry is not wanted still gets them, as does every wanted one; an
    /// entry that overlaps another without being a copy of it fails, wanted or not.
    #[test]
    fn shared_bytes() {
        let dir = std::env::temp_dir().join(format!("vana-cabx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cab = cabinet(b"abcdwxyz", &[("one", 0, 4), ("two", 0, 4), ("three", 4, 4)]);
        let abcd: [u8; 16] = Md5::digest(b"abcd").into();

        let got = extract(&cab, &dir, &["two"]).unwrap();
        assert_eq!(got, [("two".to_string(), b"abcd".to_vec(), abcd)]);
        assert!(!dir.join("one").exists());

        let got = extract(&cab, &dir, &["one", "two", "three"]).unwrap();
        let names: Vec<(&str, &[u8])> = got.iter().map(|(n, d, _)| (n.as_str(), &d[..])).collect();
        assert_eq!(names, [("one", &b"abcd"[..]), ("two", b"abcd"), ("three", b"wxyz")]);

        let bad = cabinet(b"abcdwxyz", &[("one", 0, 4), ("odd", 2, 4), ("three", 4, 4)]);
        assert!(extract(&bad, &dir, &["one"]).is_err());
        assert!(extract(&bad, &dir, &[]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
