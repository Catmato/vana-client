//! The first-run install on the Vita: the game's files straight from the installer's cabinets to the memory card,
//! streamed over HTTP (vita/http.rs) with nothing but the installer's file list (FINAL_FANTASY_XI.msi) kept on the
//! card meanwhile. Where the cabinets come from:
//! - Square Enix's servers: the five volumes of FFXIFullSetup_US (part1.exe + part2..5.rar), as the desktop's first
//!   run downloads them (client/firstrun.rs);
//! - an address the player types: one ending in FFXISetup.exe names an extracted installer folder (its
//!   FINAL_FANTASY_XI/ beside it holds the MSI and the cabinets), one ending in .exe or .rar a copy of the volumes
//!   (part1 when there are several).
//!
//! The volumes are decoded as they come (vita/rar5.rs, libarchive): SE's are compressed, split across volumes.
//! Each file is checked against the MSI's MD5 (MsiFileHash). A stopped install resumes at the cabinet it was in:
//! `install/state.json` beside the game folder lists the finished ones. The update (patch.rs) is a separate step,
//! started from the title screen.

use super::http::{Client, Url};
use crate::msi_db::{Database, DirResolver};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// SE's first volume; the others are named from it.
pub const SE_FIRST: &str = "https://gdl.square-enix.com/ffxi/download/us/FFXIFullSetup_US.part1.exe";
const MSI: &str = "FINAL_FANTASY_XI/FINAL_FANTASY_XI.msi";
const CAB_DIR: &str = "FINAL_FANTASY_XI/";
/// Room kept free on the card beyond the files (the MSI, logs, the update's first files).
const SPARE: u64 = 256 << 20;

/// What an address names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// An extracted installer folder: the address of its FFXISetup.exe.
    Folder(Url),
    /// The installer's RAR volumes: the first one's address.
    Rar(Url),
}

impl Route {
    /// The route an address takes, by the file it names.
    pub fn of(address: &str) -> Result<Route> {
        let url = Url::parse(address)?;
        let name = url.file_name().to_ascii_lowercase();
        if name == "ffxisetup.exe" {
            Ok(Route::Folder(url))
        } else if name.ends_with(".exe") || name.ends_with(".rar") {
            if name.contains(".part") && !name.contains(".part1.") && !name.contains(".part01.") {
                bail!("name the first volume (…part1.exe), not {}", url.file_name());
            }
            Ok(Route::Rar(url))
        } else {
            bail!(
                "the address must end in FFXISetup.exe (an extracted installer folder) or FFXIFullSetup_US.part1.exe \
                 (the installer's volumes)"
            )
        }
    }

    pub fn url(&self) -> &Url {
        match self {
            Route::Folder(u) | Route::Rar(u) => u,
        }
    }
}

/// What the screen shows while the job runs.
#[derive(Default)]
pub struct Progress {
    pub phase: Mutex<String>,
    /// Cabinet bytes received / to receive.
    pub got: AtomicU64,
    pub to_get: AtomicU64,
    /// Game bytes written / to write.
    pub written: AtomicU64,
    pub to_write: AtomicU64,
    pub cancel: AtomicBool,
    /// Time spent waiting for the network, in microseconds (the rest is unpacking and writing).
    pub net_us: AtomicU64,
}

impl Progress {
    fn phase(&self, s: impl Into<String>) {
        let s = s.into();
        log::info!("install: {s}");
        *self.phase.lock().unwrap() = s;
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct State {
    /// The address the install began from ("" = Square Enix's).
    source: String,
    /// Cabinets finished.
    done: Vec<String>,
    /// The volumes' route: the MSI saved, the bytes received so far, and every volume read. (A resume walks the
    /// archive from its start again, passing the finished cabinets over by range requests.)
    #[serde(default)]
    msi: bool,
    #[serde(default)]
    got: u64,
    #[serde(default)]
    walked: bool,
}

/// The installer's own files while an install runs: `<root>/install`.
pub fn staging(root: &Path) -> PathBuf {
    root.join("install")
}

/// An install begun and not finished: its address ("" = SE's).
pub fn unfinished(root: &Path) -> Option<String> {
    let s = std::fs::read_to_string(staging(root).join("state.json")).ok()?;
    let st = serde_json::from_str::<State>(&s).ok()?;
    // Only one that got somewhere: a try that failed at once (a wrong address) leaves nothing to resume.
    (!st.done.is_empty() || st.msi || st.got > 0 || staging(root).join("FINAL_FANTASY_XI.msi").is_file())
        .then_some(st.source)
}

fn save_state(root: &Path, st: &State) -> Result<()> {
    let p = staging(root).join("state.json");
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(st)?)?;
    std::fs::rename(&tmp, &p).context("saving the install's state")
}

/// Bytes read through it are counted; a cancel stops it.
struct Counted<'a, R> {
    r: R,
    p: &'a Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.p.cancel.load(Ordering::Relaxed) {
            // Not Interrupted: readers retry that (console run 413 spun on it).
            return Err(io::Error::other("stopped"));
        }
        let t = std::time::Instant::now();
        let n = self.r.read(buf)?;
        self.p.net_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.p.got.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// A stream that seeks: forward by reading on, back within the last HISTORY bytes. The cabinet reader (cabx) seeks
/// to its file table and its folders, all near where its 1 MiB read buffer already is.
struct Rewind<R> {
    r: R,
    /// The logical position of the next byte returned.
    pos: u64,
    /// The bytes before `end` (the stream's own position), newest last.
    hist: VecDeque<u8>,
    end: u64,
}

const HISTORY: usize = 3 << 20;

impl<R: Read> Rewind<R> {
    fn new(r: R) -> Self {
        Rewind { r, pos: 0, hist: VecDeque::with_capacity(HISTORY), end: 0 }
    }

    fn pull(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.r.read(buf)?;
        let over = (self.hist.len() + n).saturating_sub(HISTORY);
        self.hist.drain(..over.min(self.hist.len()));
        self.hist.extend(&buf[n.saturating_sub(HISTORY)..n]);
        self.end += n as u64;
        Ok(n)
    }
}

impl<R: Read> Read for Rewind<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.end {
            let back = (self.end - self.pos) as usize;
            let start = self.hist.len() - back;
            let n = buf.len().min(back);
            let (a, b) = self.hist.as_slices();
            for (k, slot) in buf[..n].iter_mut().enumerate() {
                let i = start + k;
                *slot = if i < a.len() { a[i] } else { b[i - a.len()] };
            }
            self.pos += n as u64;
            return Ok(n);
        }
        let n = self.pull(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read> Seek for Rewind<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(_) => return Err(io::Error::other("a stream has no end to seek from")),
        };
        if target < 0 {
            return Err(io::Error::other("seek before the start"));
        }
        let target = target as u64;
        if target + (self.hist.len() as u64) < self.end {
            return Err(io::Error::other(format!("seek back to {target}, past the kept {} bytes", self.hist.len())));
        }
        let mut skip = vec![0u8; 64 << 10];
        while self.end < target {
            let want = skip.len().min((target - self.end) as usize);
            if self.pull(&mut skip[..want])? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "seek past the end"));
            }
        }
        self.pos = target;
        Ok(target)
    }
}

/// Free bytes on the card the path is on.
pub fn free_space(path: &Path) -> Option<u64> {
    #[repr(C)]
    struct DevInfo {
        max: i64,
        free: i64,
        cluster: u32,
        unk: u32,
    }
    unsafe extern "C" {
        fn sceIoDevctl(
            dev: *const core::ffi::c_char,
            cmd: u32,
            i: *mut core::ffi::c_void,
            il: i32,
            o: *mut DevInfo,
            ol: i32,
        ) -> i32;
    }
    let s = path.to_string_lossy();
    let dev = format!("{}:", s.split(':').next()?);
    let dev = std::ffi::CString::new(dev).ok()?;
    let mut info = DevInfo { max: 0, free: 0, cluster: 0, unk: 0 };
    let r =
        unsafe { sceIoDevctl(dev.as_ptr(), 0x3001, std::ptr::null_mut(), 0, &mut info, size_of::<DevInfo>() as i32) };
    (r >= 0).then_some(info.free.max(0) as u64)
}

fn gb(b: u64) -> String {
    format!("{:.2} GB", b as f64 / 1e9)
}

/// Installs the game into `<root>/FINAL FANTASY XI` from `address` (None = Square Enix's servers). Blocking: run
/// it on its own thread; `p` reports and cancels.
pub fn install(root: &Path, address: Option<&str>, p: &Progress) -> Result<()> {
    let stage = staging(root);
    std::fs::create_dir_all(&stage)?;
    let source = address.unwrap_or("").to_string();
    let saved =
        std::fs::read_to_string(stage.join("state.json")).ok().and_then(|s| serde_json::from_str::<State>(&s).ok());
    let mut st = match saved {
        Some(st) if st.source == source => st,
        _ => {
            // Another source's leftovers go.
            std::fs::remove_dir_all(&stage).ok();
            std::fs::create_dir_all(&stage)?;
            State { source: source.clone(), ..State::default() }
        }
    };
    save_state(root, &st)?;
    let route = Route::of(address.unwrap_or(SE_FIRST))?;
    log::info!("install: from {} into {}", route.url(), root.display());
    let install_root = root.join("FINAL FANTASY XI");
    // The folder's applied update no longer describes it once a file is written (patch.rs).
    crate::patch::forget_applied(&install_root)?;
    let client = Client::default();
    match &route {
        Route::Folder(url) => from_folder(root, &client, url, &mut st, p),
        Route::Rar(url) => from_volumes(root, &client, url, &mut st, p),
    }?;
    log::info!("install: finished");
    p.phase("Installed");
    std::fs::remove_dir_all(&stage).ok();
    Ok(())
}

/// Each file's place, as the desktop's install (install.rs): DIR_FF11 = the game folder. Key -> (path, size).
fn targets(db: &Database, install_root: &Path) -> HashMap<String, (PathBuf, u64)> {
    let resolver = DirResolver::new(db, HashMap::from([("DIR_FF11".to_string(), String::new())]));
    let mut targets = HashMap::new();
    for file in &db.files {
        if !db.component_installed(&file.component) {
            continue;
        }
        let Some(dir) = db.components.get(&file.component).and_then(|c| resolver.resolve(&c.directory).ok()) else {
            continue;
        };
        let mut path = install_root.to_path_buf();
        path.extend(dir.split('\\').filter(|s| !s.is_empty()));
        path.push(&file.name);
        targets.insert(file.key.clone(), (path, file.size));
    }
    targets
}

fn room(root: &Path, need: u64) -> Result<()> {
    if let Some(free) = free_space(root)
        && free < need + SPARE
    {
        bail!("the memory card needs {} free for the game, {} is free", gb(need + SPARE), gb(free));
    }
    Ok(())
}

/// An extracted installer folder: the MSI first (so every file goes straight to its place), then each cabinet.
fn from_folder(root: &Path, client: &Client, setup: &Url, st: &mut State, p: &Progress) -> Result<()> {
    let stage = staging(root);
    let msi_path = stage.join("FINAL_FANTASY_XI.msi");
    let db = match Database::open(&msi_path) {
        Ok((db, _)) if !db.media.is_empty() => db,
        _ => {
            p.phase("Downloading the installer's file list");
            let tmp = msi_path.with_extension("part");
            let (_, body) = client.get(&setup.sibling(MSI), None)?;
            let mut out = std::fs::File::create(&tmp)?;
            io::copy(&mut Counted { r: body, p }, &mut out).context("downloading the installer's file list")?;
            drop(out);
            std::fs::rename(&tmp, &msi_path)?;
            Database::open(&msi_path)?.0
        }
    };
    let install_root = root.join("FINAL FANTASY XI");
    let targets = targets(&db, &install_root);
    let to_write: u64 = targets.values().map(|t| t.1).sum();
    p.to_write.store(to_write, Ordering::Relaxed);
    let mut sizes = Vec::new();
    for m in &db.media {
        if m.cabinet.starts_with('#') {
            bail!("{} is inside the MSI: not this installer", m.cabinet);
        }
        let url = setup.sibling(&format!("{CAB_DIR}{}", m.cabinet));
        sizes.push(client.size(&url).with_context(|| format!("finding {}", m.cabinet))?);
    }
    let left: u64 = db.media.iter().zip(&sizes).filter(|(m, _)| !st.done.contains(&m.cabinet)).map(|(_, &n)| n).sum();
    let all: u64 = sizes.iter().sum();
    p.to_get.store(all, Ordering::Relaxed);
    p.got.store(all - left, Ordering::Relaxed);
    log::info!(
        "install: {} files ({}) from {} cabinets ({}, {} still to fetch)",
        targets.len(),
        gb(to_write),
        db.media.len(),
        gb(all),
        gb(left)
    );
    room(root, to_write.saturating_sub(all - left))?;
    for (m, size) in db.media.iter().zip(&sizes) {
        if st.done.contains(&m.cabinet) {
            continue;
        }
        p.phase(format!("Installing from {} ({})", m.cabinet, gb(*size)));
        let started = std::time::Instant::now();
        let (_, body) = client.get(&setup.sibling(&format!("{CAB_DIR}{}", m.cabinet)), None)?;
        let reader = Rewind::new(Counted { r: body, p });
        let done = crate::cabx::extract_all(
            reader,
            |name| targets.get(name).map(|t| t.0.clone()),
            |n| {
                p.written.fetch_add(n, Ordering::Relaxed);
            },
        )
        .with_context(|| format!("installing from {}", m.cabinet))?;
        check(&db, done.iter().map(|x| (x.name.as_str(), &x.md5, &x.path)), &m.cabinet)?;
        save_sigs(root, &m.cabinet, &done)?;
        log::info!("install: {} done, {} files in {:.0} s", m.cabinet, done.len(), started.elapsed().as_secs_f64());
        st.done.push(m.cabinet.clone());
        save_state(root, st)?;
    }
    let missing: Vec<&PathBuf> = targets.values().map(|t| &t.0).filter(|p| !p.is_file()).collect();
    if let Some(m) = missing.first() {
        bail!("{} files are missing after the install, e.g. {}", missing.len(), m.display());
    }
    record(root, &install_root, db.media.iter().map(|m| m.cabinet.as_str()), &targets)
}

/// A cabinet's files' signatures (key, length, sum, MD5), kept in the staging folder until the install ends: the
/// install record (patch::record_install) is made from them.
fn save_sigs(root: &Path, cab: &str, done: &[crate::cabx::Extracted]) -> Result<()> {
    let list: String =
        done.iter().map(|x| format!("{}\t{}\t{}\t{}\n", x.name, x.size, x.sum, hex::encode(x.md5))).collect();
    std::fs::write(staging(root).join(format!("{cab}.sigs")), list).with_context(|| format!("saving {cab}'s record"))
}

/// The install record for every cabinet's files in their places, so the first update check reads only what it
/// changes. Without it that check reads every file (an hour from a USB stick on a PS TV): a failure here is logged,
/// not an install failure.
fn record<'a>(
    root: &Path,
    install_root: &Path,
    cabs: impl Iterator<Item = &'a str>,
    targets: &HashMap<String, (PathBuf, u64)>,
) -> Result<()> {
    let started = std::time::Instant::now();
    let mut files = Vec::new();
    for cab in cabs {
        let Ok(list) = std::fs::read_to_string(staging(root).join(format!("{cab}.sigs"))) else {
            log::warn!("install: no record of {cab}'s files: the first update check reads them");
            continue;
        };
        for line in list.lines() {
            let mut f = line.split('\t');
            let (Some(key), Some(len), Some(sum), Some(md5)) = (f.next(), f.next(), f.next(), f.next()) else {
                continue;
            };
            let (Some((path, _)), Ok(len), Ok(sum), Ok(md5)) =
                (targets.get(key), len.parse(), sum.parse(), hex::decode(md5))
            else {
                continue;
            };
            let (Ok(rel), Ok(md5)) = (path.strip_prefix(install_root), <[u8; 16]>::try_from(md5)) else { continue };
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            files.push((rel, len, sum, md5));
        }
    }
    match crate::patch::record_install(install_root, files.into_iter()) {
        Ok(n) => log::info!("install: {n} files recorded for the update check in {:.1?}", started.elapsed()),
        Err(e) => log::warn!("install: the record for the update check: {e:#}"),
    }
    Ok(())
}

/// Files against the MSI's MD5s.
fn check<'a>(
    db: &Database,
    items: impl Iterator<Item = (&'a str, &'a [u8; 16], &'a PathBuf)>,
    cab: &str,
) -> Result<()> {
    let bad: Vec<String> = items
        .filter(|(name, md5, _)| db.hashes.get(*name).is_some_and(|want| want != *md5))
        .map(|(_, _, p)| p.display().to_string())
        .collect();
    if let Some(b) = bad.first() {
        bail!("{} files from {cab} failed their MD5 check, e.g. {b}", bad.len());
    }
    Ok(())
}

/// Room the volumes' route needs before it knows the file list (it comes last): the 2019 installer's 61,349 game
/// files (13.70 GB, measured on the PC) plus the MSI.
const VOLUMES_NEED: u64 = 13_750_000_000;

/// The installer's RAR volumes, read front to back (vita/rar5.rs): the cabinets come before the MSI, so each
/// cabinet's files go to `install/raw/<file key>` with their MD5 listed in `install/<cabinet>.list`; when the MSI
/// has come, every file is checked and moved to its place (a rename on the same card).
fn from_volumes(root: &Path, client: &Client, first: &Url, st: &mut State, p: &Progress) -> Result<()> {
    let stage = staging(root);
    let raw = stage.join("raw");
    let msi_path = stage.join("FINAL_FANTASY_XI.msi");
    std::fs::create_dir_all(&raw)?;
    room(root, VOLUMES_NEED.saturating_sub(st.got))?;
    p.got.store(st.got, Ordering::Relaxed);
    if !st.walked {
        p.phase("Connecting");
        // Every read counted; a cancel stops it (not Interrupted: readers retry that, console run 413 spun on it).
        let meter = |n: usize, us: u64| {
            p.net_us.fetch_add(us, Ordering::Relaxed);
            p.got.fetch_add(n as u64, Ordering::Relaxed);
            !p.cancel.load(Ordering::Relaxed)
        };
        let mut w = super::rar5::Archive::open(client, first, meter)?;
        while let Some(e) = w.next()? {
            // Entries of the installer's FINAL_FANTASY_XI folder, wherever the archive puts it.
            let lower = e.name.to_ascii_lowercase();
            let Some(i) = lower.rfind("final_fantasy_xi/") else { continue };
            if i > 0 && !lower[..i].ends_with('/') {
                continue;
            }
            let name = &e.name[i + CAB_DIR.len()..];
            if e.dir || name.contains('/') {
                continue;
            }
            let lname = name.to_ascii_lowercase();
            if lname == "final_fantasy_xi.msi" {
                p.phase("Downloading the installer's file list");
                let tmp = msi_path.with_extension("part");
                let mut out = std::fs::File::create(&tmp)?;
                io::copy(&mut w.data(), &mut out).context("downloading the installer's file list")?;
                drop(out);
                std::fs::rename(&tmp, &msi_path)?;
                st.msi = true;
            } else if lname.ends_with(".cab") && !st.done.iter().any(|d| d.eq_ignore_ascii_case(name)) {
                p.phase(format!("Installing from {name} ({})", gb(e.size)));
                let started = std::time::Instant::now();
                let reader = Rewind::new(w.data());
                let done = crate::cabx::extract_all(
                    reader,
                    |key| Some(raw.join(key)),
                    |n| {
                        p.written.fetch_add(n, Ordering::Relaxed);
                    },
                )
                .with_context(|| format!("installing from {name}"))?;
                let list: String = done.iter().map(|x| format!("{} {}\n", x.name, hex::encode(x.md5))).collect();
                std::fs::write(stage.join(format!("{name}.list")), list)?;
                save_sigs(root, name, &done)?;
                log::info!("install: {name} done, {} files in {:.0} s", done.len(), started.elapsed().as_secs_f64());
                st.done.push(name.to_string());
            } else {
                continue;
            }
            st.got = p.got.load(Ordering::Relaxed);
            save_state(root, st)?;
        }
        log::info!("install: the volumes read ({} requests this time)", w.requests());
        st.walked = true;
        save_state(root, st)?;
    }
    if !st.msi {
        bail!("the archive holds no {MSI}");
    }

    // Every file to its place.
    p.phase("Putting the files in place");
    let db = Database::open(&msi_path)?.0;
    let install_root = root.join("FINAL FANTASY XI");
    let targets = targets(&db, &install_root);
    p.to_write.store(targets.values().map(|t| t.1).sum(), Ordering::Relaxed);
    let mut moved = 0usize;
    for m in &db.media {
        let Some(cab) = st.done.iter().find(|d| d.eq_ignore_ascii_case(&m.cabinet)) else {
            bail!("the archive holds no {}", m.cabinet);
        };
        let list = std::fs::read_to_string(stage.join(format!("{cab}.list")))
            .with_context(|| format!("reading the list of {cab}"))?;
        for line in list.lines() {
            let Some((key, md5)) = line.split_once(' ') else { continue };
            let from = raw.join(key);
            let Some((to, _)) = targets.get(key) else {
                std::fs::remove_file(&from).ok();
                continue;
            };
            if !from.is_file() {
                // Moved before a stop.
                continue;
            }
            if db.hashes.get(key).is_some_and(|want| hex::encode(want) != md5) {
                bail!("{} failed its MD5 check", to.display());
            }
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::remove_file(to).ok();
            std::fs::rename(&from, to).with_context(|| format!("moving {key} to {}", to.display()))?;
            moved += 1;
        }
    }
    let missing: Vec<&PathBuf> = targets.values().map(|t| &t.0).filter(|p| !p.is_file()).collect();
    if let Some(m) = missing.first() {
        bail!("{} files are missing after the install, e.g. {}", missing.len(), m.display());
    }
    log::info!("install: {moved} files put in place");
    let cabs: Vec<&str> = db
        .media
        .iter()
        .filter_map(|m| st.done.iter().find(|d| d.eq_ignore_ascii_case(&m.cabinet)))
        .map(|s| s.as_str())
        .collect();
    record(root, &install_root, cabs.into_iter(), &targets)
}

/// The job on its own thread.
pub struct Job {
    pub progress: Arc<Progress>,
    rx: std::sync::mpsc::Receiver<Result<()>>,
}

impl Job {
    pub fn start(root: &Path, address: Option<String>) -> Job {
        let progress = Arc::new(Progress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let (p, root) = (progress.clone(), root.to_path_buf());
        let _ = std::thread::Builder::new().name("install".into()).stack_size(1 << 20).spawn(move || {
            super::sys::pin("install", 0b110);
            let r = install(&root, address.as_deref(), &p);
            if let Err(e) = &r {
                log::error!("install: {e:#}");
            }
            let _ = tx.send(r);
        });
        Job { progress, rx }
    }

    /// None while it runs.
    pub fn poll(&self) -> Option<Result<()>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err(anyhow!("the install stopped unexpectedly"))),
        }
    }
}
