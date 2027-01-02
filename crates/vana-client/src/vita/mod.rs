//! The PS Vita client (main.rs for target_os = "vita"): log in with the settings in `vita.txt`, zone in, draw the
//! zone (its interiors as we walk in) with its NPCs and players (GPU-skinned), move, target, read the chat log, talk
//! to NPCs and doors, fight and cast, with music, sound and effects; type lines and GM commands. The milestones are
//! in world.rs. Users' guide: docs/vita.md.
//!
//! Its files live under ux0:data/vana-client: `vita.txt` (below), config.json (the desktop's settings file, read
//! for the server's ports and the client version), the game in `FINAL FANTASY XI`, and every run's log as
//! logs/run_NNN.txt, never written over (screenshots beside it as run_NNN_shot_N.png), and `autotest.txt` when an
//! unattended run is wanted (vita/autotest.rs; without it nothing scripted runs).
//!
//! `vita.txt`, `key=value` lines: `host`, `user`, `password` (kept in plain text: delete the file when done),
//! `character` (default the first), `auth_port` (default 54231), `far` (draw distance, default 200), `fov` (degrees,
//! default 50), `vsync` (1 default), `invert_y` (the stick camera's up / down until Config sets it: 1
//! Inverted, the default). Without a password there, an old `login.txt` (host, user and password lines) still gives
//! the login; the login form's "Remember password" is the way now.
//!
//! Pad: left stick moves (pushed past 90% runs, else walks), right stick turns the camera, D-pad up / down zooms
//! (not while a menu has it), D-pad right / left pick the next / previous target, CIRCLE drops it, CROSS talks to an
//! NPC or door (else opens the action menu, vita/actions.rs), SQUARE dismounts or disengages, TRIANGLE makes the
//! chat log large (D-pad left / right scroll it then), SELECT takes a screenshot.
//! START opens retail's main menu (vita/menu.rs); its first row is the debug menu: type a line, lines sent before,
//! GM commands, warps, test spots, forced weather / time, volumes, /logout (KO'd: the home point). L3 toggles first
//! person, L2 + D-pad left / right turn 90 degrees (PS TV with a DualShock). Only while logging in or zoning, with
//! no world shown, START held two seconds logs out.

mod actions;
pub mod alloc;
mod autotest;
mod chat;
mod creator;
mod cutscene;
mod doors;
pub(crate) mod dns;
mod event;
mod font8x8;
mod http;
mod install;
mod rar5;
pub(crate) mod lamps;
mod menu;
mod lobby;
mod lobby_ui;
mod dancer3d;
mod flyover3d;
mod gamecfg_store;
mod select3d;
mod remote;
mod retailcfg;
mod script;
mod settings;
mod setup;
mod keyboard;
mod update;
mod usbkbd;
mod ships;
mod spots;
pub(crate) mod sys;
mod world;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const ROOT: &str = "ux0:data/vana-client";

pub struct Settings {
    pub host: String,
    pub user: String,
    pub password: String,
    pub character: Option<String>,
    pub auth_port: u16,
    pub view_port: u16,
    pub data_port: u16,
    pub version: String,
    pub far: f32,
    pub fov: f32,
    pub vsync: bool,
    /// Right stick y inverted (pushing up lowers the camera to look up).
    pub invert_y: bool,
}

impl Settings {
    fn read(path: &Path, cfg: &crate::config::Config) -> Self {
        let mut s = Settings {
            host: cfg.server.clone(),
            user: cfg.username.clone(),
            password: String::new(),
            character: None,
            auth_port: cfg.auth_port,
            view_port: cfg.view_port,
            data_port: cfg.data_port,
            version: cfg.client_version.clone(),
            far: 200.0,
            fov: 50.0,
            vsync: true,
            invert_y: true,
        };
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            match k.trim() {
                "host" => s.host = v.to_string(),
                "user" => s.user = v.to_string(),
                "password" => s.password = v.to_string(),
                "character" => s.character = Some(v.to_string()),
                "auth_port" => s.auth_port = v.parse().unwrap_or(s.auth_port),
                "far" => s.far = v.parse().unwrap_or(s.far),
                "fov" => s.fov = v.parse().unwrap_or(s.fov),
                "vsync" => s.vsync = v != "0",
                "invert_y" => s.invert_y = v != "0",
                // Never logged: the line may hold the password.
                _ => log::warn!("vita.txt: unknown key {:?} ignored", k.trim()),
            }
        }
        // The PoC's login file, moved beside it: host, user, password, one a line (optional fourth: the auth port).
        if s.password.is_empty()
            && let Ok(text) = std::fs::read_to_string(path.with_file_name("login.txt"))
        {
            let l: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if l.len() >= 3 {
                (s.host, s.user, s.password) = (l[0].to_string(), l[1].to_string(), l[2].to_string());
                s.auth_port = l.get(3).and_then(|p| p.parse().ok()).unwrap_or(s.auth_port);
                log::info!("login from login.txt");
            }
        }
        if s.password.is_empty() {
            log::info!("no saved password: the login form asks for it (\"Remember password\" keeps it, sealed)");
        }
        s
    }
}

/// The log's writer thread's mailbox (start_log). Lines are written off the calling thread: the memory card's writes
/// stall now and then for 50-250 ms, and with every line written and flushed in place, under one lock, the main
/// thread waited on the network thread's lines (console runs 038-040, the hitch log: stalls in any part of a frame
/// that logged).
static LOG_TX: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<LogMsg>>> = std::sync::OnceLock::new();

enum LogMsg {
    Line(String),
    /// Everything before it written; then the answer.
    Flush(std::sync::mpsc::Sender<()>),
}

/// The log's lines so far onto the card, waiting up to a second (a panic, the exit).
pub fn log_flush() {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(l) = LOG_TX.get() {
        let _ = l.lock().unwrap_or_else(|e| e.into_inner()).send(LogMsg::Flush(tx));
        let _ = rx.recv_timeout(std::time::Duration::from_secs(1));
    }
}

/// A copy of every log line for the remote control's live log (vita/remote.rs `tail`), while one is connected.
pub static LOG_TAP: Mutex<Option<std::sync::mpsc::Sender<String>>> = Mutex::new(None);

/// logs/run_NNN: this run's other files are named after it, `run_NNN_<what>`.
static RUN_PREFIX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The build number, shown under the FPS counter and in the run log: `VANA_BUILD` at compile time (vita/build.sh
/// passes it on; e.g. `VANA_BUILD=060 bash vita/build.sh`), "dev" without it.
pub const BUILD: &str = match option_env!("VANA_BUILD") {
    Some(b) => b,
    None => "dev",
};

/// A file of this run's, beside its log: logs/run_NNN_<what>.
/// Screenshots taken this run: SELECT's and scripts' share the numbers (run_NNN_shot_N.png). A script's `test.shot`
/// takes its number when it asks, so the name it returns is the file's (console run 104: a separate count gave a
/// remote client the names of the user's own shots).
static SHOTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The next screenshot's number.
pub fn next_shot() -> u32 {
    SHOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

pub fn run_file(what: &str) -> PathBuf {
    let p = RUN_PREFIX.get().cloned().unwrap_or_else(|| PathBuf::from(ROOT).join("run"));
    let mut s = p.into_os_string();
    s.push(format!("_{what}"));
    PathBuf::from(s)
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let line = format!("[{:5}] {}: {}\n", r.level(), r.target(), r.args());
        if let Some(l) = LOG_TX.get() {
            let _ = l.lock().unwrap_or_else(|e| e.into_inner()).send(LogMsg::Line(line));
        }
    }
    fn flush(&self) {}
}

/// Every run its own log, logs/run_NNN.txt, the next number free: a run never writes over an earlier one.
/// The next run number: one past `logs/last_run.txt`'s when that file is free (two lookups), else one past the
/// highest `run_NNN.txt` of one listing. Each lookup in a folder of thousands of logs and shots costs a scan of it
/// on the USB stick, and after a restart nothing is cached: testing run_001.txt, run_002.txt... one by one took
/// ~3.5 minutes at run 449 (4,197 files).
fn next_run(logs: &Path) -> u32 {
    let counter = logs.join("last_run.txt");
    let free = |n: u32| !logs.join(format!("run_{n:03}.txt")).exists();
    let run = std::fs::read_to_string(&counter)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(|n| n + 1)
        .filter(|&n| free(n))
        .unwrap_or_else(|| {
            let top = std::fs::read_dir(logs)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name();
                    let name = name.to_str()?;
                    name.strip_prefix("run_")?.strip_suffix(".txt")?.parse::<u32>().ok()
                })
                .max()
                .unwrap_or(0);
            top + 1
        });
    let _ = std::fs::write(&counter, run.to_string());
    run
}

fn start_log(root: &Path) -> u32 {
    let logs = root.join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let run = next_run(&logs);
    let file =
        std::fs::OpenOptions::new().create_new(true).write(true).open(logs.join(format!("run_{run:03}.txt"))).ok();
    let (tx, rx) = std::sync::mpsc::channel::<LogMsg>();
    let _ = LOG_TX.set(Mutex::new(tx));
    let _ = std::thread::Builder::new().name("log".into()).stack_size(64 << 10).spawn(move || {
        sys::pin("log", 0b110);
        let mut out = file.map(|f| std::io::BufWriter::with_capacity(32 << 10, f));
        // Each wake-up writes all that waits, then flushes once: lines reach the card within a moment of being
        // logged, in batches.
        while let Ok(first) = rx.recv() {
            let mut acks = Vec::new();
            let tap = LOG_TAP.lock().ok().and_then(|t| t.clone());
            for m in std::iter::once(first).chain(rx.try_iter()) {
                match m {
                    LogMsg::Line(line) => {
                        print!("{line}");
                        if let Some(t) = &tap {
                            let _ = t.send(line.clone());
                        }
                        if let Some(o) = out.as_mut() {
                            let _ = o.write_all(line.as_bytes());
                        }
                    }
                    LogMsg::Flush(a) => acks.push(a),
                }
            }
            if let Some(o) = out.as_mut() {
                let _ = o.flush();
            }
            for a in acks {
                let _ = a.send(());
            }
        }
    });
    let _ = RUN_PREFIX.set(logs.join(format!("run_{run:03}")));
    let _ = log::set_logger(&Logger);
    log::set_max_level(log::LevelFilter::Info);
    run
}

/// The heap's two sides (alloc.rs): newlib's small blocks, the region's big ones.
#[global_allocator]
static ALLOC: alloc::Split = alloc::Split;

pub fn heap_line() -> String {
    let (used, taken) = sys::heap_mib();
    let (main, cdram, phycont) = sys::free_mib();
    // The region's largest piece or newlib's, whichever is bigger.
    let big = alloc::newlib_largest_mib().max(alloc::region_stats().map_or(0.0, |s| s.2));
    let region = match alloc::region_stats() {
        Some((size, used, free, pieces, blocks)) => {
            let spilled = alloc::SPILLED.each_ref().map(|s| s.load(std::sync::atomic::Ordering::Relaxed));
            format!(
                " (big blocks {used:.1} of {size:.0} in {blocks}, largest free {free:.1} in {pieces} pieces; spilled \
                 {} big to newlib, {} small to the region)",
                spilled[0], spilled[1]
            )
        }
        None => " (no big-block region)".into(),
    };
    format!(
        "heap {used:.1} MiB in use of {taken:.1}{region}, largest free block {big:.1}; system free: main {main:.2}, \
         CDRAM {cdram:.1}, phycont {phycont:.1}"
    )
}

/// A few seconds of red, so a failure is seen before the app closes or goes back to the lobby; the log says why.
fn red() {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < until {
        crate::render::clear_frame([0.5, 0.05, 0.05]);
    }
}

pub fn main() {
    let root = PathBuf::from(ROOT);
    let _ = std::fs::create_dir_all(&root);
    let run = start_log(&root);
    std::panic::set_hook(Box::new(|p| {
        log::error!("panic: {p}");
        log_flush();
    }));
    // The client's own files (config.json, the TLS certificate pins) beside it under ROOT.
    unsafe { std::env::set_var("FFXI_CONFIG", root.join("config.json")) };
    log::info!(
        "vana-client {} build {BUILD} on the PS Vita, run {run:03}, started {} (console clock, UTC); {}",
        env!("CARGO_PKG_VERSION"),
        jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S"),
        heap_line()
    );
    let mut cfg = crate::config::Config::load();
    // Where the game is, or goes on a first run: `game_root.txt` (one line) may name another folder than ROOT.
    let game_root = std::fs::read_to_string(root.join("game_root.txt"))
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| root.clone());
    let game = if game_root == root && cfg.ffxi_dir().join("VTABLE.DAT").is_file() {
        cfg.ffxi_dir()
    } else {
        game_root.join("FINAL FANTASY XI")
    };
    let settings = Settings::read(&root.join("vita.txt"), &cfg);

    if let Err(e) = crate::render::init(settings.vsync) {
        log::error!("graphics: {e:#}");
        return;
    }
    sys::clocks_up();
    crate::render::warm_up();
    sys::pad_init();
    // The USB keyboard plugin (PS TV; vita/usbkbd): shipped in the VPK, loaded unless already there (it stays until
    // the console restarts). Without it the game runs on the pad alone.
    match usbkbd::load(c"ux0:app/VANACLI01/usbkbd.skprx") {
        Ok(()) => log::info!(
            "usb keyboard: plugin {} running, a keyboard {}",
            usbkbd::version().map_or("?".into(), |v| format!("{}.{}", v / 10, v % 10)),
            if usbkbd::seen() { "seen" } else { "not seen yet" }
        ),
        Err(e) => log::info!("usb keyboard: plugin not loaded ({:#010x}): the pad only", e as u32),
    }
    // The remote control (remote.txt): one listener for the lobby and the world in turn.
    let server = remote::Server::start().map(std::rc::Rc::new);
    let result = (|| -> anyhow::Result<()> {
        // No game yet, or an install stopped part way: the install screen first (vita/setup.rs).
        if !game.join("VTABLE.DAT").is_file() || install::unfinished(&game_root).is_some() {
            if !setup::run(&game_root, server.as_ref())? {
                return Ok(());
            }
        }
        crate::dat::use_ffxi_dir(&game);
        loop {
            // The lobby's game data is dropped before the world loads its own.
            let entered = {
                let index = std::sync::Arc::new(
                    crate::dat::DatIndex::open(&game)
                        .map_err(|e| anyhow::anyhow!("the game files at {}: {e:#}", game.display()))?,
                );
                lobby::run(&game, &index, &settings, &mut cfg, server.as_ref())?
            };
            let entered = match entered {
                lobby::Outcome::Enter(e) => e,
                lobby::Outcome::Exit => return Ok(()),
                // The files may change: the lobby reads them afresh after it.
                lobby::Outcome::Update => {
                    if !update::run(&game, server.as_ref())? {
                        return Ok(());
                    }
                    continue;
                }
            };
            log::info!("world: starting; {}", heap_line());
            match world::run(&game, &settings, entered, server.clone()) {
                Ok(true) => log::info!("logged out: back to the lobby; {}", heap_line()),
                Ok(false) => return Ok(()),
                Err(e) => {
                    log::error!("{e:#}");
                    red();
                }
            }
        }
    })();
    if let Err(e) = &result {
        log::error!("{e:#}");
        red();
    }
    // vitaGL's splash thread must have seen a frame before the process ends (render/vita clear_frame).
    crate::render::clear_frame([0.0; 3]);
    log::info!("exit; {}", heap_line());
    log_flush();
}
