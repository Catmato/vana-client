//! The first-run screen: shown when the memory card has no game (or an install was stopped), before anything reads
//! the game's data. It offers Square Enix's servers or an address the player types (vita/install.rs says what each
//! means), runs the install on its thread with its progress, and returns when the game is in place. Its text is
//! drawn with a built-in 8 x 8 font (vita/font8x8.rs): the game's own font is in the files being installed.
//!
//! Pad: up / down choose, CROSS picks, CIRCLE goes back (during the install: stops it; it resumes from the menu).
//! The remote control (vita/remote.rs) sees `setup.state()` and drives the pad and keyboard as in the lobby.

use super::install::{self, Job, Route};
use super::sys::{Ime, button};
use crate::dat::font::{COLUMNS, Font, ROWS};
use crate::render::hud::Hud;
use anyhow::Result;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const W: f32 = crate::render::W as f32;
const CELL: u32 = 16;
/// Where the last typed address is kept, for the next install.
const ADDRESS_FILE: &str = "install_address.txt";

/// The built-in font as the HUD's: each glyph drawn 2x into the 16 px cell of its index (ASCII - 0x20), as the game
/// font's atlas lays them out.
pub(super) fn builtin_font() -> Font {
    let (w, h) = (COLUMNS as u32 * CELL, ROWS as u32 * CELL);
    // Only the first rows of cells hold glyphs; the atlas keeps the game font's grid so layout_line's uv work.
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for (i, g) in super::font8x8::GLYPHS.iter().enumerate() {
        let (cx, cy) = ((i as u32 % COLUMNS as u32) * CELL, (i as u32 / COLUMNS as u32) * CELL);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..8u32 {
                if bits & (0x80 >> col) == 0 {
                    continue;
                }
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (x, y) = (cx + col * 2 + dx, cy + row as u32 * 2 + dy);
                    let o = ((y * w + x) * 4) as usize;
                    rgba[o..o + 4].copy_from_slice(&[255; 4]);
                }
            }
        }
    }
    Font {
        atlas: crate::dat::zone::Texture::new("builtin 8x8".into(), 0, w, h, rgba),
        cell_px: CELL,
        widths: vec![15; 0x440],
        gaiji: Vec::new(),
        textures: Default::default(),
        lang: 1,
        codes: [0; 17],
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Choice {
    Resume,
    Se,
    Own,
    Exit,
}

enum Screen {
    Menu,
    Typing(Ime),
    Running { job: Job, started: Instant, samples: Vec<(Instant, u64)>, stopping: bool },
    Failed(String),
    Done,
}

#[derive(Default, Clone)]
struct Snap {
    screen: &'static str,
    choices: Vec<String>,
    cursor: usize,
    phase: String,
    got: u64,
    to_get: u64,
    written: u64,
    to_write: u64,
    error: String,
    keyboard: bool,
}

fn api(lua: &mlua::Lua, snap: Rc<std::cell::RefCell<Snap>>) -> mlua::Result<()> {
    let setup = lua.create_table()?;
    setup.set(
        "state",
        lua.create_function(move |lua, ()| {
            let s = snap.borrow().clone();
            let t = lua.create_table()?;
            t.set("screen", s.screen)?;
            t.set("choices", s.choices)?;
            t.set("cursor", s.cursor + 1)?;
            t.set("phase", s.phase)?;
            t.set("got", s.got)?;
            t.set("to_get", s.to_get)?;
            t.set("written", s.written)?;
            t.set("to_write", s.to_write)?;
            t.set("error", s.error)?;
            t.set("keyboard", s.keyboard)?;
            Ok(t)
        })?,
    )?;
    lua.globals().set("setup", setup)
}

fn label(c: Choice, resume: &Option<String>) -> String {
    match c {
        Choice::Resume => match resume.as_deref() {
            Some("") | None => "Resume the install (Square Enix's servers)".into(),
            Some(a) => format!("Resume the install ({})", short(a, 34)),
        },
        Choice::Se => "Download from Square Enix's servers".into(),
        Choice::Own => "Download from my own server...".into(),
        Choice::Exit => "Exit".into(),
    }
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("...{}", &s[s.len() - (n - 3)..]) }
}

/// Lines of at most `n` characters, split at spaces.
pub(super) fn wrap(s: &str, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in s.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            if !line.is_empty() && line.len() + 1 + word.len() > n {
                out.push(std::mem::take(&mut line));
            }
            let mut word = word;
            while word.len() > n {
                out.push(word[..n].to_string());
                word = &word[n..];
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(line);
    }
    out
}

pub(super) fn gb(b: u64) -> String {
    format!("{:.2} GB", b as f64 / 1e9)
}

/// Runs the screen until the game is installed (true) or the player leaves (false).
pub fn run(root: &Path, remote: Option<&Rc<super::remote::Server>>) -> Result<bool> {
    crate::render::SCENE_SCALE.store(100, Ordering::Relaxed);
    let mut hud = Hud::new(builtin_font())?;
    let mut address = std::fs::read_to_string(root.join(ADDRESS_FILE)).unwrap_or_default().trim().to_string();
    let mut screen = Screen::Menu;
    let mut cursor = 0usize;
    let mut ime_answer: Option<String> = None;
    let snap = Rc::new(std::cell::RefCell::new(Snap::default()));
    let mut host = remote.and_then(|_| {
        let snap = snap.clone();
        super::script::Host::remote(move |lua| api(lua, snap))
    });
    let mut pad_was = super::sys::pad_read().buttons;
    let mut pad_keys = super::usbkbd::PadKeys::default();
    let mut last_awake = Instant::now();
    let mut last_rate_log = Instant::now();
    log::info!(
        "setup: no game in {}: the install screen ({} free there)",
        root.display(),
        install::free_space(root).map_or("unknown".into(), gb)
    );
    loop {
        let resume = install::unfinished(root);
        let choices: Vec<Choice> = [Choice::Resume, Choice::Se, Choice::Own, Choice::Exit]
            .into_iter()
            .filter(|&c| c != Choice::Resume || resume.is_some())
            .collect();
        cursor = cursor.min(choices.len() - 1);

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
                    Screen::Menu => "menu",
                    Screen::Typing(_) => "typing",
                    Screen::Running { .. } => "running",
                    Screen::Failed(_) => "failed",
                    Screen::Done => "done",
                };
                s.choices = choices.iter().map(|&c| label(c, &resume)).collect();
                s.cursor = cursor;
                s.keyboard = matches!(screen, Screen::Typing(_));
                s.error = if let Screen::Failed(e) = &screen { e.clone() } else { String::new() };
                if let Screen::Running { job, .. } = &screen {
                    let p = &job.progress;
                    s.phase = p.phase.lock().unwrap().clone();
                    s.got = p.got.load(Ordering::Relaxed);
                    s.to_get = p.to_get.load(Ordering::Relaxed);
                    s.written = p.written.load(Ordering::Relaxed);
                    s.to_write = p.to_write.load(Ordering::Relaxed);
                }
            }
            pad = h.frame(pad, &[]);
            for c in h.take_cmds() {
                use super::script::Cmd;
                match c {
                    Cmd::Keyboard(text) => {
                        if let Screen::Typing(ime) = &mut screen {
                            ime.abort();
                            ime_answer = Some(text);
                        }
                    }
                    Cmd::Quit => return Ok(false),
                    _ => {}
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
        if last_awake.elapsed() >= Duration::from_secs(1) {
            // A long download with no pad input: the system's auto standby would stop it.
            if matches!(screen, Screen::Running { .. }) {
                super::sys::stay_awake();
            }
            last_awake = Instant::now();
        }

        // Input and the job.
        let mut next: Option<Screen> = None;
        match &mut screen {
            Screen::Menu => {
                if pressed & button::UP != 0 {
                    cursor = (cursor + choices.len() - 1) % choices.len();
                }
                if pressed & button::DOWN != 0 {
                    cursor = (cursor + 1) % choices.len();
                }
                if pressed & button::CROSS != 0 {
                    match choices[cursor] {
                        Choice::Resume => {
                            let a = resume.clone().filter(|a| !a.is_empty());
                            next = Some(start(root, a));
                        }
                        Choice::Se => next = Some(start(root, None)),
                        Choice::Own => {
                            if let Some(ime) =
                                Ime::open("Address of FFXISetup.exe or FFXIFullSetup_US.part1.exe", &address)
                            {
                                next = Some(Screen::Typing(ime));
                            }
                        }
                        Choice::Exit => return Ok(false),
                    }
                }
            }
            Screen::Typing(ime) => {
                if let Some(answer) = ime.poll() {
                    let answer = ime_answer.take().or(answer);
                    next = Some(match answer.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                        None => Screen::Menu,
                        Some(text) => match Route::of(&text) {
                            Ok(_) => {
                                address = text.clone();
                                let _ = std::fs::write(root.join(ADDRESS_FILE), &address);
                                start(root, Some(text))
                            }
                            Err(e) => Screen::Failed(format!("{e:#}")),
                        },
                    });
                }
            }
            Screen::Running { job, samples, stopping, .. } => {
                if pressed & button::CIRCLE != 0 && !*stopping {
                    log::info!("setup: install stopped by the player");
                    job.progress.cancel.store(true, Ordering::Relaxed);
                    *stopping = true;
                }
                let got = job.progress.got.load(Ordering::Relaxed);
                // Every 10 s in the log: the rate, and how much of the time went to the network.
                if let Some(&(t0, g0)) = samples.first()
                    && t0.elapsed() >= Duration::from_secs(10)
                    && last_rate_log.elapsed() >= Duration::from_secs(10)
                {
                    let net = job.progress.net_us.swap(0, Ordering::Relaxed) as f64 / 1e6;
                    let secs = last_rate_log.elapsed().as_secs_f64();
                    let cab =
                        crate::cabx::TIMES.each_ref().map(|t| 100.0 * t.swap(0, Ordering::Relaxed) as f64 / 1e6 / secs);
                    log::info!(
                        "install: {:.2} MB/s received over the last {:.0} s, written {}, {:.0}% of the time waiting \
                         on the network; inflating {:.0}%, MD5 {:.0}%, writing {:.0}%, creating {:.0}%, closing {:.0}%",
                        (got - g0) as f64 / t0.elapsed().as_secs_f64() / 1e6,
                        t0.elapsed().as_secs_f64(),
                        gb(job.progress.written.load(Ordering::Relaxed)),
                        100.0 * net / secs,
                        cab[0],
                        cab[1],
                        cab[2],
                        cab[3],
                        cab[4]
                    );
                    last_rate_log = Instant::now();
                }
                // The count starts again at a new stage (the file list, then the cabinets): older readings no longer
                // apply (they made the rate wrap round).
                if samples.last().is_some_and(|s| got < s.1) {
                    samples.clear();
                }
                samples.push((Instant::now(), got));
                samples.retain(|s| s.0.elapsed() < Duration::from_secs(15));
                if let Some(r) = job.poll() {
                    next = Some(match r {
                        Ok(()) => Screen::Done,
                        Err(_) if *stopping => Screen::Menu,
                        Err(e) => Screen::Failed(format!("{e:#}")),
                    });
                }
            }
            Screen::Failed(_) => {
                if pressed & (button::CROSS | button::CIRCLE) != 0 {
                    next = Some(Screen::Menu);
                }
            }
            Screen::Done => {
                if pressed & button::CROSS != 0 {
                    log::info!("setup: the game is installed");
                    return Ok(true);
                }
            }
        }
        if let Some(n) = next {
            screen = n;
        }

        // The frame.
        crate::render::begin_frame([0.02, 0.03, 0.08]);
        crate::render::finish_scene();
        let white = [255, 255, 255, 255];
        let grey = [170, 170, 190, 255];
        let gold = [255, 220, 130, 255];
        hud.say("vana-client", 40.0, 30.0, gold);
        hud.say("Install FINAL FANTASY XI", 40.0, 54.0, white);
        let mut y = 110.0;
        let line = |hud: &mut Hud, s: &str, c: [u8; 4], y: &mut f32| {
            hud.say(s, 40.0, *y, c);
            *y += 22.0;
        };
        match &screen {
            Screen::Menu => {
                for l in wrap(
                    "The game's files are not on this memory card yet. They come from FINAL FANTASY XI's installer: \
                     about 7.7 GB to download, 14 GB on the card. The update runs afterwards, from the title screen.",
                    54,
                ) {
                    line(&mut hud, &l, grey, &mut y);
                }
                y += 20.0;
                for (i, &c) in choices.iter().enumerate() {
                    let sel = i == cursor;
                    if sel {
                        hud.rect(30.0, y - 4.0, W - 60.0, 24.0, [60, 70, 130, 200]);
                    }
                    line(&mut hud, &label(c, &resume), if sel { white } else { grey }, &mut y);
                    y += 8.0;
                }
                y += 12.0;
                if !address.is_empty() {
                    line(&mut hud, "Your server (last typed):", grey, &mut y);
                    line(&mut hud, &short(&address, 56), grey, &mut y);
                }
                hud.say("Up / down: choose    Cross: select", 40.0, 500.0, grey);
            }
            Screen::Typing(_) => line(&mut hud, "Type the address...", grey, &mut y),
            Screen::Running { job, started, samples, stopping } => {
                let p = &job.progress;
                let phase = p.phase.lock().unwrap().clone();
                for l in wrap(&phase, 54) {
                    line(&mut hud, &l, white, &mut y);
                }
                y += 16.0;
                let (got, to_get) = (p.got.load(Ordering::Relaxed), p.to_get.load(Ordering::Relaxed));
                let rate = match (samples.first(), samples.last()) {
                    (Some(a), Some(b)) if b.0 > a.0 + Duration::from_secs(2) => {
                        (b.1 - a.1) as f64 / (b.0 - a.0).as_secs_f64()
                    }
                    _ => 0.0,
                };
                let mut s = if to_get > 0 {
                    format!("Received {} of {}", gb(got), gb(to_get))
                } else {
                    format!("Received {}", gb(got))
                };
                if rate > 0.0 {
                    s += &format!(" ({:.1} MB/s", rate / 1e6);
                    if to_get > got {
                        let mins = ((to_get - got) as f64 / rate / 60.0).ceil();
                        s += &format!(", about {mins:.0} min left");
                    }
                    s += ")";
                }
                line(&mut hud, &s, grey, &mut y);
                line(
                    &mut hud,
                    &format!("Written to the card: {}", gb(p.written.load(Ordering::Relaxed))),
                    grey,
                    &mut y,
                );
                let frac = if to_get > 0 { got as f32 / to_get as f32 } else { 0.0 };
                y += 14.0;
                hud.rect(40.0, y, W - 80.0, 18.0, [40, 40, 60, 255]);
                hud.rect(40.0, y, (W - 80.0) * frac.clamp(0.0, 1.0), 18.0, [90, 140, 230, 255]);
                y += 40.0;
                let secs = started.elapsed().as_secs();
                line(&mut hud, &format!("Running for {}:{:02}", secs / 60, secs % 60), grey, &mut y);
                hud.say(
                    if *stopping { "Stopping..." } else { "Circle: stop (the install resumes from the menu)" },
                    40.0,
                    500.0,
                    grey,
                );
            }
            Screen::Failed(e) => {
                line(&mut hud, "The install stopped:", gold, &mut y);
                for l in wrap(e, 54).into_iter().take(14) {
                    line(&mut hud, &l, white, &mut y);
                }
                hud.say("Cross: back to the menu", 40.0, 500.0, grey);
            }
            Screen::Done => {
                line(&mut hud, "The game is installed.", white, &mut y);
                line(&mut hud, "Update it from the title screen before playing online.", grey, &mut y);
                hud.say("Cross: continue", 40.0, 500.0, grey);
            }
        }
        hud.draw();
        crate::render::end_frame(matches!(screen, Screen::Typing(_)));
    }
}

fn start(root: &Path, address: Option<String>) -> Screen {
    log::info!("setup: install from {}", address.as_deref().unwrap_or("Square Enix's servers"));
    Screen::Running { job: Job::start(root, address), started: Instant::now(), samples: Vec::new(), stopping: false }
}
