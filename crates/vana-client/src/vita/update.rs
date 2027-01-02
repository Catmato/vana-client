//! The Update step (the login form's Update button): the desktop's updater (patch.rs) for the game files and the
//! PlayOnline Viewer's (config::viewer_dir; never run, its patch.ver gates a PlayOnline log-in). First a check: the
//! server's version and manifest, then every listed file on the card read once when no version is recorded (after an
//! install), else only the ones newer than it. Then the player picks Update now or Back, and the files come over
//! patch.rs's connections, staged beside each file and moved into place at the end (a stopped run keeps its staged
//! files: the next check finds them). Drawn with setup.rs's built-in font, so a broken update can still be redone.
//!
//! Pad: up / down choose, CROSS picks, CIRCLE goes back, also from a running check (patch::STOP_CHECK); not while
//! files are written (patch.rs's apply has no stop).
//! The remote control sees `update.state()`.

use super::sys::button;
use crate::patch::{self, Plan};
use crate::render::hud::Hud;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const W: f32 = crate::render::W as f32;

/// One title's check.
enum Part {
    Current,
    Plan(Box<Plan>),
    Failed(String),
}

impl Part {
    fn line(&self, what: &str) -> String {
        match self {
            Part::Current => format!("{what}: up to date."),
            Part::Plan(p) => format!(
                "{what}: version {}, {} files to update ({:.1} MB).",
                p.server.version,
                p.todo.len(),
                bytes(p) as f64 / 1e6
            ),
            Part::Failed(e) => format!("{what}: the check failed: {e}"),
        }
    }
}

fn bytes(p: &Plan) -> u64 {
    p.todo.iter().map(|t| t.2).sum()
}

#[derive(Default)]
struct Progress {
    phase: Mutex<String>,
    files: AtomicUsize,
    total_files: AtomicUsize,
    bytes: AtomicU64,
    total_bytes: AtomicU64,
}

enum Screen {
    Checking(Receiver<(Part, Part)>),
    Ready { game: Part, viewer: Part },
    Applying(Receiver<Result<Vec<String>, String>>),
    Done(Vec<String>),
    Failed(String),
}

/// The choice that reads every file again (a card suspected of damage, files changed by hand); retail's name.
const CHECK_ALL: &str = "Check Files";

fn check(game: PathBuf, p: Arc<Progress>) -> (Part, Part) {
    let part = |r: Result<Option<patch::ServerVersion>>, plan: &dyn Fn(patch::ServerVersion) -> Result<Plan>| match r {
        Ok(None) => Part::Current,
        Ok(Some(server)) => match plan(server) {
            Ok(plan) if plan.todo.is_empty() => {
                // Every file current (a check after an install): the version is recorded, so the next check is quick.
                if let Err(e) = patch::record_current(plan_root(&plan, &game), &plan) {
                    log::warn!("update: recording {}: {e:#}", plan.server.version);
                }
                Part::Current
            }
            Ok(plan) => Part::Plan(Box::new(plan)),
            Err(e) => Part::Failed(format!("{e:#}")),
        },
        Err(e) => Part::Failed(format!("{e:#}")),
    };
    let set = |s: &str| {
        *p.phase.lock().unwrap() = s.to_string();
        // No file count until this part's manifest has come.
        patch::CHECK_TOTAL.store(0, Ordering::Relaxed);
    };
    set(if patch::READ_ALL.load(Ordering::Relaxed) {
        "Checking every game file (each one is read: this takes a while)"
    } else if patch::applied_version(&game).is_none() && !game.join(patch::INSTALL_SIGS).is_file() {
        "Checking the game files (every file is read once after an install: this takes a while)"
    } else {
        "Checking the game files"
    });
    let t = Instant::now();
    let g = part(patch::behind(&game), &|s| patch::plan_against(&game, s));
    log::info!("update: game files checked in {:.1?}: {}", t.elapsed(), g.line("game"));
    if patch::STOP_CHECK.load(Ordering::Relaxed) {
        return (g, Part::Failed("the check was stopped".into()));
    }
    set("Checking the PlayOnline Viewer's files");
    let root = crate::config::viewer_dir();
    let t = Instant::now();
    let v = part(patch::viewer_behind(&root), &|s| patch::plan_viewer(&root, s));
    log::info!("update: Viewer checked in {:.1?}: {}", t.elapsed(), v.line("viewer"));
    (g, v)
}

/// The folder a plan writes: the game's, or the Viewer's.
fn plan_root<'a>(plan: &Plan, game: &'a Path) -> &'a Path {
    static VIEWER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if plan.service == patch::VIEWER { VIEWER.get_or_init(crate::config::viewer_dir) } else { game }
}

fn apply(game: PathBuf, plans: Vec<(Box<Plan>, &'static str)>, p: Arc<Progress>) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for (plan, what) in plans {
        let root = plan_root(&plan, &game).to_path_buf();
        if plan.service == patch::VIEWER {
            std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        }
        *p.phase.lock().unwrap() = format!("Updating {what} to {}", plan.server.version);
        p.total_files.store(plan.todo.len(), Ordering::Relaxed);
        p.total_bytes.store(bytes(&plan), Ordering::Relaxed);
        p.files.store(0, Ordering::Relaxed);
        p.bytes.store(0, Ordering::Relaxed);
        let t = Instant::now();
        patch::apply(&root, &plan, 2, &|f, b| {
            p.files.store(f, Ordering::Relaxed);
            p.bytes.store(b, Ordering::Relaxed);
        })
        .map_err(|e| format!("updating {what}: {e:#}"))?;
        let line = format!("{what} updated to {} ({} files).", plan.server.version, plan.todo.len());
        log::info!("update: {line} in {:.1?}", t.elapsed());
        lines.push(line);
    }
    Ok(lines)
}

#[derive(Default, Clone)]
struct Snap {
    screen: &'static str,
    phase: String,
    lines: Vec<String>,
    choices: Vec<String>,
    cursor: usize,
    files: usize,
    total_files: usize,
    bytes: u64,
    total_bytes: u64,
    error: String,
}

fn api(lua: &mlua::Lua, snap: Rc<std::cell::RefCell<Snap>>) -> mlua::Result<()> {
    let t = lua.create_table()?;
    t.set(
        "state",
        lua.create_function(move |lua, ()| {
            let s = snap.borrow().clone();
            let o = lua.create_table()?;
            o.set("screen", s.screen)?;
            o.set("phase", s.phase)?;
            o.set("lines", s.lines)?;
            o.set("choices", s.choices)?;
            o.set("cursor", s.cursor + 1)?;
            o.set("files", s.files)?;
            o.set("total_files", s.total_files)?;
            o.set("bytes", s.bytes)?;
            o.set("total_bytes", s.total_bytes)?;
            o.set("error", s.error)?;
            Ok(o)
        })?,
    )?;
    lua.globals().set("update", t)
}

/// Runs the Update step; false when the remote control asked the app to quit.
pub fn run(game: &Path, remote: Option<&Rc<super::remote::Server>>) -> Result<bool> {
    crate::render::SCENE_SCALE.store(100, Ordering::Relaxed);
    let mut hud = Hud::new(super::setup::builtin_font())?;
    let progress = Arc::new(Progress::default());
    let started = Instant::now();
    // `all`: "Check Files" (patch::READ_ALL: no applied version, no install record).
    let start = |all: bool| -> Result<Screen> {
        let (tx, rx) = channel();
        let (g, p) = (game.to_path_buf(), progress.clone());
        std::thread::Builder::new().name("update".into()).spawn(move || {
            super::sys::pin("update", 0b110);
            // A check stopped with CIRCLE may still be ending (a network wait): this one starts after it.
            while patch::STOP_CHECK.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
            patch::READ_ALL.store(all, Ordering::Relaxed);
            let r = check(g, p);
            // Cleared by the check that ends, stopped or not: none is left running with it set.
            patch::STOP_CHECK.store(false, Ordering::Relaxed);
            patch::READ_ALL.store(false, Ordering::Relaxed);
            let _ = tx.send(r);
        })?;
        Ok(Screen::Checking(rx))
    };
    let mut screen = start(false)?;
    let mut cursor = 0usize;
    let mut phase_started = Instant::now();
    let snap = Rc::new(std::cell::RefCell::new(Snap::default()));
    let mut host = remote.and_then(|_| {
        let snap = snap.clone();
        super::script::Host::remote(move |lua| api(lua, snap))
    });
    let mut pad_was = super::sys::pad_read().buttons;
    let mut pad_keys = super::usbkbd::PadKeys::default();
    let mut last_awake = Instant::now();
    log::info!("update: checking for updates");
    loop {
        let choices: Vec<String> = match &screen {
            Screen::Ready { game, viewer } => {
                let n = [game, viewer].iter().filter(|p| matches!(p, Part::Plan(_))).count();
                let mut c: Vec<String> = if n > 0 { vec!["Update now".into()] } else { Vec::new() };
                c.extend([CHECK_ALL.into(), "Back".into()]);
                c
            }
            _ => Vec::new(),
        };
        cursor = cursor.min(choices.len().saturating_sub(1));
        let mut pad = super::sys::pad_read();
        pad.buttons |= pad_keys.buttons();
        if let (Some(srv), Some(h)) = (remote, host.as_mut()) {
            for r in srv.poll() {
                match r {
                    super::remote::Req::Lua { id, src } => h.spawn(id, &src),
                }
            }
            {
                let mut s = snap.borrow_mut();
                s.screen = match &screen {
                    Screen::Checking(_) => "checking",
                    Screen::Ready { .. } => "ready",
                    Screen::Applying(_) => "applying",
                    Screen::Done(_) => "done",
                    Screen::Failed(_) => "failed",
                };
                s.phase = progress.phase.lock().unwrap().clone();
                s.lines = match &screen {
                    Screen::Ready { game, viewer } => vec![game.line("Game files"), viewer.line("PlayOnline Viewer")],
                    Screen::Done(l) => l.clone(),
                    _ => Vec::new(),
                };
                s.choices = choices.clone();
                s.cursor = cursor;
                s.files = progress.files.load(Ordering::Relaxed);
                s.total_files = progress.total_files.load(Ordering::Relaxed);
                s.bytes = progress.bytes.load(Ordering::Relaxed);
                s.total_bytes = progress.total_bytes.load(Ordering::Relaxed);
                s.error = if let Screen::Failed(e) = &screen { e.clone() } else { String::new() };
            }
            pad = h.frame(pad, &[]);
            for c in h.take_cmds() {
                if let super::script::Cmd::Quit = c {
                    return Ok(false);
                }
            }
            for p in h.take_prints() {
                srv.send(serde_json::json!({ "print": p }));
            }
            for (id, r) in h.take_done() {
                srv.send(match r {
                    Ok(v) => serde_json::json!({ "id": id, "ok": true, "result": v }),
                    Err(e) => serde_json::json!({ "id": id, "ok": false, "error": e }),
                });
            }
        }
        let pressed = pad.buttons & !pad_was;
        pad_was = pad.buttons;
        let working = matches!(screen, Screen::Checking(_) | Screen::Applying(_));
        if working && last_awake.elapsed() >= Duration::from_secs(1) {
            super::sys::stay_awake();
            last_awake = Instant::now();
        }

        let mut next = None;
        match &mut screen {
            Screen::Checking(rx) => {
                if let Ok((game, viewer)) = rx.try_recv() {
                    next = Some(Screen::Ready { game, viewer });
                } else if pressed & button::CIRCLE != 0 {
                    // The reads stop within one 1 MiB piece; a wait on the network may last longer: the thread then
                    // ends on its own. Nothing was written: the next check starts from the first file.
                    patch::STOP_CHECK.store(true, Ordering::Relaxed);
                    let done = rx.recv_timeout(Duration::from_secs(5)).is_ok();
                    log::info!("update: check stopped ({})", if done { "ended" } else { "still ending" });
                    return Ok(true);
                }
            }
            Screen::Ready { game: g, viewer: v } => {
                if pressed & button::UP != 0 && !choices.is_empty() {
                    cursor = (cursor + choices.len() - 1) % choices.len();
                }
                if pressed & button::DOWN != 0 && !choices.is_empty() {
                    cursor = (cursor + 1) % choices.len();
                }
                if pressed & button::CIRCLE != 0 {
                    return Ok(true);
                }
                if pressed & button::CROSS != 0 {
                    if choices[cursor] == "Back" {
                        return Ok(true);
                    }
                    if choices[cursor] == CHECK_ALL {
                        log::info!("update: checking every file");
                        cursor = 0;
                        phase_started = Instant::now();
                        next = Some(start(true)?);
                    } else {
                        let mut plans = Vec::new();
                        for (part, what) in [(g, "the game files"), (v, "the PlayOnline Viewer")] {
                            if let Part::Plan(_) = part
                                && let Part::Plan(p) = std::mem::replace(part, Part::Current)
                            {
                                plans.push((p, what));
                            }
                        }
                        let (tx, rx) = channel();
                        let (gd, p) = (game.to_path_buf(), progress.clone());
                        std::thread::Builder::new().name("update".into()).spawn(move || {
                            super::sys::pin("update", 0b110);
                            let _ = tx.send(apply(gd, plans, p));
                        })?;
                        phase_started = Instant::now();
                        next = Some(Screen::Applying(rx));
                    }
                }
            }
            Screen::Applying(rx) => {
                if let Ok(r) = rx.try_recv() {
                    next = Some(match r {
                        Ok(lines) => Screen::Done(lines),
                        Err(e) => {
                            log::error!("update: {e}");
                            Screen::Failed(e)
                        }
                    });
                }
            }
            Screen::Done(_) | Screen::Failed(_) => {
                if pressed & (button::CROSS | button::CIRCLE) != 0 {
                    return Ok(true);
                }
            }
        }
        if let Some(n) = next {
            screen = n;
        }

        crate::render::begin_frame([0.02, 0.03, 0.08]);
        crate::render::finish_scene();
        let (white, grey, gold) = ([255, 255, 255, 255], [170, 170, 190, 255], [255, 220, 130, 255]);
        hud.say("vana-client", 40.0, 30.0, gold);
        hud.say("Update FINAL FANTASY XI", 40.0, 54.0, white);
        let mut y = 110.0;
        let line = |hud: &mut Hud, s: &str, c: [u8; 4], y: &mut f32| {
            hud.say(s, 40.0, *y, c);
            *y += 22.0;
        };
        let elapsed = |t: Instant| {
            let s = t.elapsed().as_secs();
            format!("Running for {}:{:02}", s / 60, s % 60)
        };
        match &screen {
            Screen::Checking(_) => {
                for l in super::setup::wrap(&progress.phase.lock().unwrap(), 54) {
                    line(&mut hud, &l, white, &mut y);
                }
                y += 16.0;
                // The manifest's files as they are read (0 of 0 while the manifest itself comes).
                let (done, total) =
                    (patch::CHECKED.load(Ordering::Relaxed), patch::CHECK_TOTAL.load(Ordering::Relaxed));
                if total > 0 {
                    line(&mut hud, &format!("{done} of {total} files"), grey, &mut y);
                    let file = patch::CHECK_FILE.lock().unwrap().clone();
                    for l in super::setup::wrap(&file, 54).into_iter().take(2) {
                        line(&mut hud, &l, grey, &mut y);
                    }
                }
                line(&mut hud, &elapsed(started), grey, &mut y);
                hud.say("Please wait...  (CIRCLE stops the check)", 40.0, 500.0, grey);
            }
            Screen::Ready { game, viewer } => {
                for (part, what) in [(game, "Game files"), (viewer, "PlayOnline Viewer")] {
                    for l in super::setup::wrap(&part.line(what), 54).into_iter().take(5) {
                        line(&mut hud, &l, white, &mut y);
                    }
                    y += 8.0;
                }
                y += 20.0;
                for (i, c) in choices.iter().enumerate() {
                    if i == cursor {
                        hud.rect(30.0, y - 4.0, W - 60.0, 24.0, [60, 70, 130, 200]);
                    }
                    line(&mut hud, c, if i == cursor { white } else { grey }, &mut y);
                    y += 8.0;
                }
                hud.say("Up / down: choose    Cross: select    Circle: back", 40.0, 500.0, grey);
            }
            Screen::Applying(_) => {
                let p = &progress;
                for l in super::setup::wrap(&p.phase.lock().unwrap(), 54) {
                    line(&mut hud, &l, white, &mut y);
                }
                y += 16.0;
                let (f, tf) = (p.files.load(Ordering::Relaxed), p.total_files.load(Ordering::Relaxed));
                let (b, tb) = (p.bytes.load(Ordering::Relaxed), p.total_bytes.load(Ordering::Relaxed));
                line(
                    &mut hud,
                    &format!("{f} of {tf} files, {:.1} of {:.1} MB", b as f64 / 1e6, tb as f64 / 1e6),
                    grey,
                    &mut y,
                );
                let frac = if tb > 0 { b as f32 / tb as f32 } else { 0.0 };
                y += 14.0;
                hud.rect(40.0, y, W - 80.0, 18.0, [40, 40, 60, 255]);
                hud.rect(40.0, y, (W - 80.0) * frac.clamp(0.0, 1.0), 18.0, [90, 140, 230, 255]);
                y += 40.0;
                line(&mut hud, &elapsed(phase_started), grey, &mut y);
                hud.say("Please wait (a stopped update resumes next time)...", 40.0, 500.0, grey);
            }
            Screen::Done(lines) => {
                for l in lines {
                    line(&mut hud, l, white, &mut y);
                }
                if lines.is_empty() {
                    line(&mut hud, "Nothing to update.", white, &mut y);
                }
                hud.say("Cross: back to the login", 40.0, 500.0, grey);
            }
            Screen::Failed(e) => {
                line(&mut hud, "The update stopped:", gold, &mut y);
                for l in super::setup::wrap(e, 54).into_iter().take(14) {
                    line(&mut hud, &l, white, &mut y);
                }
                hud.say("Cross: back to the login (Update again resumes it)", 40.0, 500.0, grey);
            }
        }
        hud.draw();
        crate::render::end_frame(false);
    }
}
