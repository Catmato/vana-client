//! The lobby before the world, as the desktop's (client/mod.rs Phase::Login / Characters): the login form over the
//! title art (Server, Account, Password, One-time code, Remember password, Trust this computer; Log in, Create
//! account, Exit), then the title menu (Select Character, Create Character, Delete Character, Config, Back), the
//! character list and its "Log in with ...?" prompt, then the world entry. The form's server and account, the logins
//! that worked and a remembered password (sealed, secret.rs) are the desktop's config.json fields; vita.txt's values,
//! when present, fill the form instead.
//!
//! Not on the Vita yet: Create Character and Config (greyed), the account window (password change, two-factor set-up),
//! the title's 3D backdrop. With autotest.lua present (scripted emulator runs) the form logs in by itself and the
//! character is vita.txt's, else the first.
//!
//! Pad: D-pad moves, CROSS picks (on a field: the keyboard), CIRCLE backs out, LEFT / RIGHT on Server and Account
//! go through those used before, START logs in from the form.

use super::Settings;
use super::lobby_ui::{self as art, Art, GREY, Title, WHITE, YELLOW, printf};
use super::sys::{Ime, button};
use crate::audio::Ui as Se;
use crate::client::net::NetHandle;
use crate::config::Config;
use crate::dat::DatIndex;
use crate::dat::font::encode_sjis;
use crate::net::lobby::{Character, Lobby, MapLogin, Session, Watch};
use crate::render::hud::Hud;
use crate::render::ui2d::{Quads, Ui2d};
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

const W: f32 = crate::render::W as f32;
const H: f32 = crate::render::H as f32;

/// What the world starts with.
pub struct Entered {
    pub net: NetHandle,
    pub search: (std::net::Ipv4Addr, u16),
    pub expansions: u32,
}

/// The form's rows: the fields, then Remember password, Trust this computer and the three buttons.
const FIELDS: usize = 4;
const CHECK: usize = FIELDS;
const TRUST: usize = FIELDS + 1;
const FIRST: usize = FIELDS + 2;
const ACTIONS: [&str; 4] = ["Log in", "Create account", "Update", "Exit"];
/// The form's Exit button (the last).
const EXIT: usize = FIRST + ACTIONS.len() - 1;
const LABELS: [&str; FIELDS] = ["Server", "Account", "Password", "One-time code"];
const CAPTION: &str = "Remember password";
const TRUST_CAPTION: &str = "Trust this console";

/// The title menu in screen order (Select, Create, Delete, Config, Back) and loby2win's children for them.
const ITEMS: [(&str, &str); 5] = [
    ("Select Character", "Select a character to log on with."),
    ("Create Character", "Create a new character."),
    ("Delete Character", "Delete a character."),
    ("Config", "Change settings. (Not on the Vita yet.)"),
    ("Back", "Return to the previous screen."),
];
const CHILD: [usize; 5] = [0, 1, 2, 4, 3];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Screen {
    Login,
    Title,
    Select,
    Create,
}

/// A prompt over the list: Log in with / Delete (Yes highlighted or not), then retail's two more steps of a
/// delete (ptc9dele): Erase (Delete highlighted or not; Delete needs L1 held, retail's L3 / "D" key) and the
/// countdown (since when; Cancel stops it, at DELETE_WAIT the character is deleted).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Prompt {
    Login(bool),
    Delete(bool),
    Erase(bool),
    Countdown(Instant, bool),
}

/// Retail's countdown before a delete goes to the server.
const DELETE_WAIT: u64 = 30;

/// Work on a thread: its answer comes back on the channel.
enum Job {
    Login(Receiver<Result<(Lobby, Vec<Character>, Option<String>)>>),
    Create(Receiver<Result<()>>),
    Enter(Receiver<Result<(MapLogin, Lobby)>>),
    Delete(Receiver<Result<(Lobby, Vec<Character>)>>),
    /// The creator's name check: the lobby back and the refusal code.
    NameCheck(Receiver<Result<(Lobby, Option<u16>)>>),
    /// The creator's create: the lobby back, the refusal code, the new list.
    Made(Receiver<Result<(Lobby, Option<u16>, Vec<Character>)>>),
}

/// Which field the keyboard is for.
#[derive(Clone, Copy)]
struct Typing(usize);

struct State {
    screen: Screen,
    focus: usize,
    password: String,
    otp: String,
    menu: usize,
    cursor: usize,
    prompt: Option<Prompt>,
    /// An OK window's text (an error, a notice); it takes the input until closed.
    ok: Option<String>,
    /// The status shown in the help line (yellow) while nothing else is.
    status: String,
    job: Option<Job>,
    lobby: Option<Lobby>,
    chars: Vec<Character>,
    /// The list's entries (client/select.rs List): named slots of status 1 or 2, in packet order.
    entries: Vec<usize>,
    deleting: bool,
    ime: Option<(Ime, Typing)>,
    ime_answer: Option<String>,
    started: Instant,
    /// The login was done by itself (autotest.lua): the character is picked by itself too.
    auto: bool,
    /// A line a remote script put up (chat.add): shown over the screen until the next.
    note: Option<String>,
    /// vita.txt's character, for the login done by itself.
    pick: Option<String>,
    index: Arc<DatIndex>,
    game: std::path::PathBuf,
    /// The character creator, while it is up (Screen::Create).
    creator: Option<super::creator::Creator>,
}

/// The keyboard's field for the creator's name and pass (Typing).
const TYPE_NAME: usize = 100;
const TYPE_PASS: usize = 101;

/// The login done by itself happens once a run (not again after a Log out).
static AUTO_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl State {
    fn frame(&self) -> usize {
        (self.started.elapsed().as_secs_f32() * 20.0) as usize % 6
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn list(&mut self) {
        self.entries = self
            .chars
            .iter()
            .enumerate()
            .take(16)
            .filter(|(_, c)| matches!(c.status, 1 | 2) && !c.is_empty_slot())
            .map(|(i, _)| i)
            .collect();
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
    }

    fn chosen(&self) -> Option<&Character> {
        self.chars.get(*self.entries.get(self.cursor)?)
    }
}

/// What a remote script sees (lobby.state()).
#[derive(Default, Clone)]
struct Snap {
    screen: &'static str,
    focus: usize,
    menu: usize,
    cursor: usize,
    prompt: String,
    ok: String,
    status: String,
    busy: bool,
    keyboard: bool,
    chars: Vec<String>,
    server: String,
    account: String,
    has_password: bool,
    /// The creator's step (0 race .. 5 name, 6 nation, 7 confirm, 8 creating), -1 outside it.
    step: i32,
    /// The creator's name.
    name: String,
}

/// How the lobby ended.
pub enum Outcome {
    /// A character entered the world.
    Enter(Entered),
    /// Update picked: the game files may change, so the lobby's data is read again afterwards (vita/update.rs).
    Update,
    Exit,
}

/// What the form's input asks for.
enum Leave {
    Exit,
    Update,
}

/// The lobby until a character is entered, Update is picked or Exit is.
pub fn run(
    game: &Path,
    index: &Arc<DatIndex>,
    s: &Settings,
    cfg: &mut Config,
    remote: Option<&Rc<super::remote::Server>>,
) -> Result<Outcome> {
    crate::render::SCENE_SCALE.store(100, std::sync::atomic::Ordering::Relaxed);
    crate::render::clear_frame([0.0; 3]);
    let ffximain = std::fs::read(crate::dat::ffximain(game)).context("reading FFXiMain.dll")?;
    let t = Instant::now();
    let art = Art::load(index, &ffximain).context("the lobby's art")?;
    let font = crate::dat::font::Font::load(index, &ffximain, 1, crate::dat::font::Quality::Compressed)?;
    let mut hud = Hud::new(font)?;
    let keys = Arc::new(crate::dat::zone::Keys::from_ffximain(&ffximain)?);
    drop(ffximain);
    // The select screen's 3-D scene (vita/select3d.rs): its GL programs once a run, the scene loaded on a thread
    // for the list it shows.
    let mut gl3d: Option<super::select3d::Gl> = None;
    let mut scene: Option<super::select3d::Scene> = None;
    let mut scene_key = String::new();
    let mut scene_load: Option<super::select3d::Loader> = None;
    let mut scene_cursor = usize::MAX;
    // The creator's 3-D preview (vita/dancer3d.rs): open while the creator is.
    let mut creator3d: Option<super::dancer3d::Scene> = None;
    let mut last_frame = Instant::now();
    let mut ui2d = Ui2d::new()?;
    log::info!("lobby: art loaded in {:.2?}; {}", t.elapsed(), super::heap_line());
    let mut audio = crate::audio::Audio::open(game.to_path_buf(), None, 0.5, 0.9);
    let installed = crate::dat::installed(game);
    // The title flyover (vita/flyover3d.rs) behind the login form and the title menu.
    let mut flyover = super::flyover3d::Flyover::new(index.clone(), keys.clone(), installed);

    // vita.txt's values fill the form, else the config's (the last login); a remembered password fills in.
    if !s.host.is_empty() {
        cfg.server = s.host.clone();
    }
    if !s.user.is_empty() {
        cfg.username = s.user.clone();
    }
    if let Some(l) = cfg.saved_login(&cfg.server, Some(&cfg.username)).cloned() {
        cfg.use_login(&l);
    }
    let mut password = s.password.clone();
    if password.is_empty() && cfg.remember_password {
        password = crate::secret::open(&cfg.server, &cfg.username, &cfg.saved_password).unwrap_or_default();
    }
    let auto = std::path::Path::new(super::ROOT).join("autotest.lua").is_file()
        && !password.is_empty()
        && !AUTO_DONE.swap(true, std::sync::atomic::Ordering::Relaxed);
    let filled = !cfg.server.trim().is_empty() && !cfg.username.trim().is_empty() && !password.is_empty();
    let mut st = State {
        screen: Screen::Login,
        focus: if filled { FIRST } else { (0..FIELDS).find(|&i| field(cfg, &password, "", i).is_empty()).unwrap_or(0) },
        password,
        otp: String::new(),
        menu: 0,
        cursor: 0,
        prompt: None,
        ok: None,
        status: String::new(),
        job: None,
        lobby: None,
        chars: Vec::new(),
        entries: Vec::new(),
        deleting: false,
        ime: None,
        ime_answer: None,
        started: Instant::now(),
        auto,
        note: None,
        pick: s.character.clone(),
        index: index.clone(),
        game: game.to_path_buf(),
        creator: None,
    };
    if auto {
        log::info!("lobby: autotest.lua present: logging in by itself");
        login(&mut st, cfg, game, false);
    }

    let snap = Rc::new(std::cell::RefCell::new(Snap::default()));
    let mut host = remote.and_then(|_| {
        let snap = snap.clone();
        super::script::Host::remote(move |lua| install(lua, snap))
    });
    let mut pad_was = super::sys::pad_read().buttons;
    let mut select_was = false;
    // The USB keyboard (PS TV) drives the lobby as the pad.
    let mut pad_keys = super::usbkbd::PadKeys::default();
    // The world entry, held until the lobby's own loads (title movie, select scene) are done: see Flyover::busy.
    let mut entering: Option<(Entered, Instant)> = None;
    loop {
        // Jobs' answers.
        if let Some(entered) = poll_job(&mut st, cfg, &art, game)? {
            log::info!(
                "lobby: world entry ready; title movie loading {}, select scene loading {}",
                flyover.busy(),
                scene_load.is_some()
            );
            entering = Some((entered, Instant::now()));
        }
        if let Some((_, since)) = &entering
            && (!flyover.busy() && scene_load.is_none() || since.elapsed() > Duration::from_secs(60))
        {
            let (entered, since) = entering.take().expect("held");
            log::info!("lobby: entering after waiting {} ms for the lobby's loads", since.elapsed().as_millis());
            return Ok(Outcome::Enter(entered));
        }
        let mut pad = super::sys::pad_read();
        pad.buttons |= pad_keys.buttons();
        let mut shots = Vec::new();
        if let (Some(srv), Some(h)) = (remote, host.as_mut()) {
            for r in srv.poll() {
                match r {
                    super::remote::Req::Lua { id, src } => h.spawn(id, &src),
                }
            }
            *snap.borrow_mut() = snapshot(&st, cfg);
            pad = h.frame(pad, &[]);
            for c in h.take_cmds() {
                use super::script::Cmd;
                match c {
                    Cmd::Shot(n) => shots.push(n),
                    Cmd::Add(t) => st.note = Some(t),
                    Cmd::Keyboard(text) => {
                        if let Some((ime, _)) = &mut st.ime {
                            ime.abort();
                            st.ime_answer = Some(text);
                        }
                    }
                    Cmd::Quit => return Ok(Outcome::Exit),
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
        let mut sounds = Vec::new();
        if let Some((ime, Typing(i))) = &mut st.ime {
            if let Some(answer) = ime.poll() {
                let i = *i;
                let answer = st.ime_answer.take().or(answer);
                st.ime = None;
                if let Some(text) = answer {
                    set_field(cfg, &mut st, i, text.trim().to_string());
                    sounds.push(Se::Select);
                }
            }
        } else if let Some(leave) = input(&mut st, cfg, game, &art, pressed, pad.buttons, &mut sounds) {
            if let Some(a) = audio.as_mut() {
                for s in sounds.drain(..) {
                    a.ui(s);
                }
            }
            return Ok(match leave {
                Leave::Exit => Outcome::Exit,
                Leave::Update => Outcome::Update,
            });
        }
        if let Some(a) = audio.as_mut() {
            for s in sounds {
                a.ui(s);
            }
        }

        // The select scene: (re)loaded when the list it shows changes, the camera following the cursor.
        let dt = last_frame.elapsed().as_secs_f32().min(0.25);
        last_frame = Instant::now();
        let selecting = st.screen == Screen::Select && !st.chars.is_empty();
        // One scene load at a time (runs 450 / 453: the title movie's and the select scene's reads at once, with the
        // lobby's login, hung the whole system): leaving the title screens abandons the movie's load, logging in
        // abandons the select scene's, and the select scene starts only once the movie's thread has returned.
        let show_fly = matches!(st.screen, Screen::Login | Screen::Title);
        if show_fly {
            flyover.resume();
        } else {
            flyover.pause();
        }
        if let Some(l) = scene_load.as_ref().filter(|_| !selecting || st.busy()) {
            l.abandon();
        }
        if selecting && !st.busy() && !flyover.loading() {
            let (looks, key) = super::select3d::looks(&st.chars, &st.entries);
            if key != scene_key && scene_load.as_ref().is_none_or(|l| l.key != key) {
                log::info!("select scene: loading for {} characters", looks.iter().flatten().count());
                scene_load = Some(super::select3d::Loader::start(st.index.clone(), keys.clone(), looks, key));
            }
        }
        if let Some(r) = scene_load.as_ref().and_then(|l| l.poll()) {
            let key = scene_load.take().map(|l| l.key).unwrap_or_default();
            match r {
                Ok(data) => {
                    scene = Some(super::select3d::Scene::new(data, st.cursor));
                    scene_cursor = st.cursor;
                    scene_key = key;
                }
                // Loaded again when the list is shown next.
                Err(e) if e.to_string() == "abandoned" => {}
                Err(e) => {
                    log::warn!("select scene: {e:#}");
                    scene_key = key;
                }
            }
        }
        let show_scene = selecting && scene.is_some();
        // The creator's preview follows its look; R1 cycles the views (FUN_10243450).
        match st.creator.as_ref().filter(|_| st.screen == Screen::Create) {
            Some(c) => {
                let sc = creator3d.get_or_insert_with(|| {
                    log::info!("creator: loading the 3-D preview");
                    super::dancer3d::Scene::open(st.index.clone(), keys.clone())
                });
                let (race, face, hair, dancing) = c.look();
                sc.want(race, face, hair);
                sc.show_dancer = dancing;
                if pressed & button::R_TRIGGER != 0 && dancing {
                    sc.next_view();
                }
                sc.advance(dt);
                if let Some(a) = audio.as_mut() {
                    if let Some(race) = sc.restarted.take() {
                        a.play_music_now(crate::dat::dancer::creator::BGM[race.min(7)] as u32);
                    }
                    for id in sc.sounds.drain(..) {
                        a.play_se(id, 127);
                    }
                }
            }
            None if creator3d.is_some() && st.creator.is_none() => {
                creator3d = None;
                if let Some(a) = audio.as_mut() {
                    a.stop_music(30);
                }
            }
            None => {}
        }
        let show_creator = st.screen == Screen::Create && creator3d.as_ref().is_some_and(|c| c.ready());
        if show_fly {
            flyover.advance(dt);
        }
        if let Some(sc) = scene.as_mut().filter(|_| show_scene) {
            if st.cursor != scene_cursor {
                sc.cursor_moved(st.cursor);
                scene_cursor = st.cursor;
            }
            if pressed != 0 {
                sc.input();
            }
            sc.advance(dt, st.cursor);
        }

        // The frame.
        let clear = match (&creator3d, &scene) {
            (Some(c), _) if show_creator => c.clear(),
            (_, Some(s)) if show_scene => s.clear(),
            _ if show_fly => flyover.clear(),
            _ => [0.0; 3],
        };
        crate::render::begin_frame(clear);
        if show_fly && gl3d.is_none() {
            gl3d = super::select3d::Gl::new().map_err(|e| log::warn!("title flyover: GL programs: {e:#}")).ok();
        }
        // The movie's fade: black over the scene, under the lobby art.
        let mut fade = Quads::new();
        if let Some(g) = gl3d.as_mut().filter(|_| show_fly)
            && let Some(dim) = flyover.draw(g)
            && dim > 0.0
        {
            fade.rect(0.0, 0.0, W, H, [0.0, 0.0, 0.0, dim]);
        }
        if show_creator && gl3d.is_none() {
            gl3d = super::select3d::Gl::new().map_err(|e| log::warn!("creator scene: GL programs: {e:#}")).ok();
        }
        if let (Some(c), Some(g)) = (creator3d.as_mut().filter(|_| show_creator), gl3d.as_mut()) {
            c.draw(g);
        }
        if let Some(sc) = scene.as_mut().filter(|_| show_scene) {
            if gl3d.is_none() {
                gl3d = super::select3d::Gl::new().map_err(|e| log::warn!("select scene: GL programs: {e:#}")).ok();
            }
            if let Some(g) = gl3d.as_mut() {
                sc.draw(g);
            }
        }
        crate::render::finish_scene();
        let mut q = Quads::new();
        let mut top = Quads::new();
        // The creator's portrait under its windows.
        if let Some(c) = st.creator.as_mut().filter(|_| st.screen == Screen::Create && creator3d.is_none()) {
            c.draw_portrait(&mut hud);
            hud.draw();
        }
        if !fade.is_empty() {
            ui2d.draw(&art.ui, &fade);
        }
        draw(&mut q, &mut top, &mut hud, &st, cfg, &art, installed);
        ui2d.draw(&art.ui, &q);
        hud.draw();
        if !top.is_empty() {
            ui2d.draw(&art.ui, &top);
        }
        draw_top_text(&mut hud, &st, &art);
        hud.draw();
        let select = pad.held(button::SELECT);
        if !select && select_was {
            shots.push(super::next_shot());
        }
        select_was = select;
        for n in shots {
            crate::render::screenshot(&super::run_file(&format!("shot_{n}.png")));
        }
        crate::render::end_frame(st.ime.is_some());
    }
}

/// The form's text for field `i`.
fn field(cfg: &Config, password: &str, otp: &str, i: usize) -> String {
    match i {
        0 => cfg.server.clone(),
        1 => cfg.username.clone(),
        2 => password.to_string(),
        _ => otp.to_string(),
    }
}

fn set_field(cfg: &mut Config, st: &mut State, i: usize, text: String) {
    match i {
        0 => {
            cfg.server = text;
            if let Some(l) = cfg.saved_login(&cfg.server, None).cloned() {
                use_saved(cfg, st, &l);
            }
        }
        1 => {
            cfg.username = text;
            if let Some(l) = cfg.saved_login(&cfg.server, Some(&cfg.username)).cloned() {
                use_saved(cfg, st, &l);
            }
        }
        2 => st.password = text,
        TYPE_NAME => {
            if let Some(c) = st.creator.as_mut() {
                c.set_name(&text);
            }
        }
        TYPE_PASS => {
            if let Some(c) = st.creator.as_mut() {
                c.set_pass(&text);
            }
        }
        _ => st.otp = text,
    }
}

/// A saved login picked or typed: its server, account, boxes and remembered password.
fn use_saved(cfg: &mut Config, st: &mut State, l: &crate::config::SavedLogin) {
    cfg.use_login(l);
    st.password = if l.remember_password {
        crate::secret::open(&l.server, &l.username, &l.saved_password).unwrap_or_default()
    } else {
        String::new()
    };
    st.otp.clear();
}

/// The pad on the screen up; Some when the form asks to leave the lobby (Exit, Update).
fn input(
    st: &mut State,
    cfg: &mut Config,
    game: &Path,
    art: &Art,
    pressed: u32,
    held: u32,
    sounds: &mut Vec<Se>,
) -> Option<Leave> {
    let p = |b: u32| pressed & b != 0;
    if st.busy() {
        return None;
    }
    if st.ok.is_some() {
        if p(button::CROSS) || p(button::CIRCLE) {
            st.ok = None;
            sounds.push(Se::Select);
        }
        return None;
    }
    match st.screen {
        Screen::Login => {
            let filled = (0..FIELDS - 1).all(|i| !field(cfg, &st.password, &st.otp, i).trim().is_empty());
            let was = st.focus;
            if p(button::DOWN) {
                st.focus = match st.focus {
                    f if f < FIELDS => f + 1,
                    TRUST => CHECK,
                    CHECK => FIRST,
                    f => f,
                };
            }
            if p(button::UP) {
                st.focus = match st.focus {
                    0 => 0,
                    f if f <= CHECK => f - 1,
                    TRUST => FIELDS - 1,
                    _ => CHECK,
                };
            }
            if p(button::RIGHT) {
                match st.focus {
                    f if f == FIELDS - 1 => st.focus = TRUST,
                    f if f >= FIRST && f < EXIT => st.focus += 1,
                    0 | 1 => pick_saved(cfg, st, 1, sounds),
                    _ => {}
                }
            }
            if p(button::LEFT) {
                match st.focus {
                    TRUST => st.focus = FIELDS - 1,
                    f if f > FIRST => st.focus -= 1,
                    0 | 1 => pick_saved(cfg, st, -1, sounds),
                    _ => {}
                }
            }
            if p(button::CIRCLE) {
                st.focus = EXIT;
                sounds.push(Se::Cursor);
            }
            if st.focus != was {
                sounds.push(Se::Cursor);
            }
            let enabled = [filled, filled, true, true];
            if p(button::START) {
                if filled {
                    sounds.push(Se::Select);
                    login(st, cfg, game, false);
                } else {
                    sounds.push(Se::Error);
                }
            } else if p(button::CROSS) {
                match st.focus {
                    f if f < FIELDS => {
                        let text = field(cfg, &st.password, &st.otp, f);
                        let ime = if f == 2 { Ime::open_secret(LABELS[f], &text) } else { Ime::open(LABELS[f], &text) };
                        if let Some(ime) = ime {
                            st.ime = Some((ime, Typing(f)));
                        }
                    }
                    CHECK => {
                        cfg.remember_password = !cfg.remember_password;
                        remember_changed(cfg);
                        sounds.push(Se::Select);
                    }
                    TRUST => {
                        cfg.trust_computer = !cfg.trust_computer;
                        sounds.push(Se::Select);
                    }
                    f => {
                        let k = f - FIRST;
                        if !enabled[k] {
                            sounds.push(Se::Error);
                        } else {
                            sounds.push(Se::Select);
                            match k {
                                0 => login(st, cfg, game, false),
                                1 => login(st, cfg, game, true),
                                2 => return Some(Leave::Update),
                                _ => return Some(Leave::Exit),
                            }
                        }
                    }
                }
            }
        }
        Screen::Title => {
            let n = ITEMS.len();
            if p(button::DOWN) {
                st.menu = (st.menu + 1) % n;
                sounds.push(Se::Cursor);
            }
            if p(button::UP) {
                st.menu = (st.menu + n - 1) % n;
                sounds.push(Se::Cursor);
            }
            if p(button::CIRCLE) {
                st.menu = 4;
                sounds.push(Se::Cancel);
            }
            if p(button::CROSS) {
                let enabled = title_enabled(st);
                if !enabled[st.menu] {
                    sounds.push(Se::Error);
                    return None;
                }
                sounds.push(Se::Select);
                match st.menu {
                    0 | 2 => {
                        st.deleting = st.menu == 2;
                        st.screen = Screen::Select;
                        st.prompt = None;
                    }
                    1 => {
                        log::info!("lobby: character creator");
                        st.creator = Some(super::creator::Creator::open(st.index.clone(), &st.game));
                        st.screen = Screen::Create;
                    }
                    4 => back_to_login(st, cfg),
                    _ => {}
                }
            }
        }
        Screen::Create => {
            let Some(c) = st.creator.as_mut() else {
                st.screen = Screen::Title;
                return None;
            };
            let worlds = st.lobby.as_ref().map(|l| l.worlds.clone()).unwrap_or_default();
            match c.input(pressed, art, &st.chars, &worlds, sounds) {
                super::creator::Act::None => {}
                super::creator::Act::Leave => {
                    st.creator = None;
                    st.screen = Screen::Title;
                }
                super::creator::Act::LeaveLobby => {
                    st.creator = None;
                    back_to_login(st, cfg);
                }
                super::creator::Act::Keyboard(name, text) => {
                    let ime = if name {
                        Ime::open("Character name", &text)
                    } else {
                        Ime::open_number("Gold World Pass", &text)
                    };
                    if let Some(ime) = ime {
                        st.ime = Some((ime, Typing(if name { TYPE_NAME } else { TYPE_PASS })));
                    }
                }
                super::creator::Act::Check { name, world, pass } => name_check(st, name, world, pass),
                super::creator::Act::Create(made) => create(st, made),
                super::creator::Act::Login(ch) => {
                    st.creator = None;
                    st.screen = Screen::Select;
                    st.list();
                    st.cursor = st.entries.iter().position(|&i| st.chars[i].content_id == ch.content_id).unwrap_or(0);
                    enter(st, cfg);
                }
            }
        }
        Screen::Select => match st.prompt {
            Some(pr) => {
                let yes = match pr {
                    Prompt::Login(y) | Prompt::Delete(y) | Prompt::Erase(y) | Prompt::Countdown(_, y) => y,
                };
                if let Prompt::Countdown(since, _) = pr
                    && since.elapsed().as_secs() >= DELETE_WAIT
                {
                    st.prompt = None;
                    delete(st);
                    return None;
                }
                if p(button::LEFT) || p(button::RIGHT) {
                    st.prompt = Some(match pr {
                        Prompt::Login(y) => Prompt::Login(!y),
                        Prompt::Delete(y) => Prompt::Delete(!y),
                        Prompt::Erase(y) => Prompt::Erase(!y),
                        Prompt::Countdown(t, y) => Prompt::Countdown(t, !y),
                    });
                    sounds.push(Se::Cursor);
                }
                if p(button::CIRCLE) {
                    if matches!(pr, Prompt::Countdown(..)) {
                        log::info!("lobby: delete cancelled in the countdown");
                    }
                    st.prompt = None;
                    sounds.push(Se::Cancel);
                } else if p(button::CROSS) {
                    match pr {
                        Prompt::Login(_) | Prompt::Delete(_) if !yes => {
                            sounds.push(Se::Cancel);
                            st.prompt = None;
                        }
                        Prompt::Login(_) => {
                            sounds.push(Se::Select);
                            st.prompt = None;
                            enter(st, cfg);
                        }
                        // "Delete character: X? ... Proceed?" Yes: the second confirmation, Delete highlighted.
                        Prompt::Delete(_) => {
                            sounds.push(Se::Select);
                            st.prompt = Some(Prompt::Erase(true));
                        }
                        Prompt::Erase(_) if !yes => {
                            sounds.push(Se::Cancel);
                            st.prompt = None;
                        }
                        // Delete only with L1 held (retail: L3 or the "D" key held); without it nothing happens.
                        Prompt::Erase(_) if held & button::L_TRIGGER == 0 => sounds.push(Se::Error),
                        Prompt::Erase(_) => {
                            sounds.push(Se::Select);
                            log::info!("lobby: delete countdown started ({DELETE_WAIT} s)");
                            st.prompt = Some(Prompt::Countdown(Instant::now(), true));
                        }
                        // Cancel stops it; Delete waits for the countdown.
                        Prompt::Countdown(..) if !yes => {
                            sounds.push(Se::Cancel);
                            log::info!("lobby: delete cancelled in the countdown");
                            st.prompt = None;
                        }
                        // Delete with L1 still held takes a second off the countdown (retail: each press with
                        // L3 / "D" held), so it can be hurried but never runs out without the player.
                        Prompt::Countdown(since, y) if held & button::L_TRIGGER != 0 => {
                            let since = since.checked_sub(std::time::Duration::from_secs(1)).unwrap_or(since);
                            let left = DELETE_WAIT.saturating_sub(since.elapsed().as_secs());
                            log::info!("lobby: delete countdown hurried ({left} s left)");
                            sounds.push(Se::Cursor);
                            st.prompt = Some(Prompt::Countdown(since, y));
                        }
                        Prompt::Countdown(..) => sounds.push(Se::Error),
                    }
                }
            }
            None => {
                let was = st.cursor;
                let dir = [button::UP, button::DOWN, button::RIGHT, button::LEFT]
                    .iter()
                    .position(|&b| p(b))
                    .map(|k| [0, 1, 4, 5][k]);
                if let Some(d) = dir
                    && let Some(c) = art::link(art, "menu    dbnamese", st.cursor as u16 + 1, d)
                {
                    st.cursor = (c as usize - 1).min(15);
                }
                if st.cursor != was {
                    sounds.push(Se::Cursor);
                }
                if p(button::CIRCLE) {
                    st.screen = Screen::Title;
                    sounds.push(Se::Cancel);
                } else if p(button::CROSS) {
                    match st.chosen() {
                        None => sounds.push(Se::Error),
                        Some(c) if c.status == 2 && !st.deleting => {
                            sounds.push(Se::Select);
                            st.ok = Some(art.error_text(3000 + 0x74));
                        }
                        Some(_) => {
                            sounds.push(Se::Select);
                            st.prompt = Some(if st.deleting { Prompt::Delete(false) } else { Prompt::Login(true) });
                        }
                    }
                }
            }
        },
    }
    None
}

/// Select / Delete need a character, Create a free slot (FUN_102333b0); Config is not on the Vita yet.
fn title_enabled(st: &State) -> [bool; 5] {
    let any = !st.entries.is_empty();
    let free = st.chars.iter().any(|c| c.is_empty_slot());
    [any, free, any, false, true]
}

/// The creator's name check (view 0x22) on a thread.
fn name_check(st: &mut State, name: String, world: String, pass: String) {
    let Some(mut lobby) = st.lobby.take() else { return };
    let (tx, rx) = channel();
    st.status = "Checking the name...".into();
    log::info!("lobby: name check on {world}");
    std::thread::spawn(move || {
        let r = crate::net::lobby::refusal(lobby.check_name(&name, &world, &pass)).map(|r| (lobby, r.err()));
        let _ = tx.send(r);
    });
    st.job = Some(Job::NameCheck(rx));
}

/// The create (view 0x21), then the list again when it was taken (client/mod.rs refused_then_refresh).
fn create(st: &mut State, made: crate::net::lobby::NewCharacter) {
    let Some(mut lobby) = st.lobby.take() else { return };
    let (tx, rx) = channel();
    st.status = "Creating the character...".into();
    log::info!("lobby: creating a character (race {}, job {}, nation {})", made.race, made.job, made.nation);
    std::thread::spawn(move || {
        let r = (|| {
            let refused = crate::net::lobby::refusal(lobby.create_character(&made))?.err();
            let list = match refused {
                None => lobby.refresh()?,
                Some(_) => Vec::new(),
            };
            Ok((lobby, refused, list))
        })();
        let _ = tx.send(r);
    });
    st.job = Some(Job::Made(rx));
}

/// LEFT / RIGHT on Server or Account: the next value used before.
fn pick_saved(cfg: &mut Config, st: &mut State, step: i32, sounds: &mut Vec<Se>) {
    let list = if st.focus == 0 { cfg.servers() } else { cfg.accounts(&cfg.server) };
    if list.is_empty() {
        return;
    }
    let now = if st.focus == 0 { &cfg.server } else { &cfg.username };
    let m = list.len() as i32;
    let next = match list.iter().position(|o| o == now) {
        Some(k) => (k as i32 + step).rem_euclid(m),
        None if step > 0 => 0,
        None => m - 1,
    } as usize;
    let l = if st.focus == 0 {
        cfg.saved_login(&list[next], None).cloned()
    } else {
        cfg.saved_login(&cfg.server, Some(&list[next])).cloned()
    };
    if let Some(l) = l {
        use_saved(cfg, st, &l);
        sounds.push(Se::Cursor);
    }
}

/// Remember password is the account's: unticked, its password goes at once.
fn remember_changed(cfg: &mut Config) {
    if !cfg.remember_password {
        cfg.saved_password.clear();
    }
    let (server, user, on) = (cfg.server.clone(), cfg.username.clone(), cfg.remember_password);
    if let Some(l) = cfg.saved_login_mut(&server, &user) {
        l.remember_password = on;
        if !on {
            l.saved_password.clear();
        }
    }
    save(cfg);
}

fn save(cfg: &Config) {
    if let Err(e) = cfg.save() {
        log::warn!("saving the config: {e:#}");
    }
}

/// Log in (or Create account) with the form (client/mod.rs App::login's checks).
fn login(st: &mut State, cfg: &mut Config, game: &Path, create: bool) {
    cfg.server = cfg.server.trim().to_string();
    cfg.username = cfg.username.trim().to_string();
    let printable = |s: &str| s.bytes().all(|b| (0x20..0x7F).contains(&b));
    if cfg.username.is_empty() || cfg.username.len() > 16 || !printable(&cfg.username) {
        st.ok = Some("The account name must be 1-16 plain ASCII characters.".into());
        return;
    }
    if st.password.is_empty() || st.password.len() > 32 || !printable(&st.password) {
        st.ok = Some(if st.password.is_empty() {
            "Enter your password.".into()
        } else {
            "Passwords must be 1-32 plain ASCII characters.".into()
        });
        return;
    }
    let (server, port, user, password) = (cfg.server.clone(), cfg.auth_port, cfg.username.clone(), st.password.clone());
    use crate::net::auth::{Command, Reply, Request};
    if create {
        let (tx, rx) = channel();
        st.status = "Creating the account...".into();
        std::thread::spawn(move || {
            let req = Request { username: &user, password: &password, ..Default::default() };
            let _ = tx.send(crate::net::auth::send(&server, port, Command::CreateAccount, &req).map(|_| ()));
        });
        st.job = Some(Job::Create(rx));
        return;
    }
    // Trust this computer: the kept token stands in for the code; a code typed asks for a (new) token.
    let token = cfg
        .trust_computer
        .then(|| crate::secret::open_token(&cfg.server, &cfg.username, &cfg.trust_token))
        .flatten()
        .unwrap_or_default();
    let otp = st.otp.trim().to_string();
    let ask = cfg.trust_computer && (token.is_empty() || !otp.is_empty());
    let (view_port, data_port, version) = (cfg.view_port, cfg.data_port, cfg.client_version.clone());
    let dll = std::fs::read(crate::dat::ffximain(game)).unwrap_or_default();
    let content = crate::dat::installed(game);
    let (tx, rx) = channel();
    st.status = "Connecting to the server...".into();
    log::info!("lobby: logging in to {server}");
    let spawned = std::thread::Builder::new().name("login".into()).stack_size(256 << 10).spawn(move || {
        let r = (|| {
            let req = Request {
                username: &user,
                password: &password,
                otp: &otp,
                trust_token: &token,
                trust_this_computer: ask,
                ..Default::default()
            };
            let Reply::LoggedIn { account_id, session_hash, lobby_key, trust_token } =
                crate::net::auth::send(&server, port, Command::Login, &req)?
            else {
                bail!("unexpected reply from the login server");
            };
            let session = Session::Lsb { account_id, hash: session_hash, lobby_key };
            let mut lobby = Lobby::connect(
                &server,
                view_port,
                data_port,
                session,
                &dll,
                &version,
                5,
                content,
                Arc::new(Watch::default()),
            )?;
            let chars = lobby.characters()?;
            lobby.worlds()?;
            Ok((lobby, chars, trust_token))
        })();
        let _ = tx.send(r);
    });
    match spawned {
        Ok(_) => st.job = Some(Job::Login(rx)),
        Err(e) => st.ok = Some(format!("Could not start the login: {e}")),
    }
}

/// Back to the form: the lobby link goes.
fn back_to_login(st: &mut State, cfg: &Config) {
    st.lobby = None;
    st.chars.clear();
    st.entries.clear();
    st.screen = Screen::Login;
    st.focus = FIRST;
    st.otp.clear();
    if !cfg.remember_password {
        // The password stays for this session's next login (as the desktop's form keeps it).
    }
}

/// "Log in with X?" answered Yes: lobby.select on a thread.
fn enter(st: &mut State, cfg: &Config) {
    let (Some(mut lobby), Some(c)) = (st.lobby.take(), st.chosen().cloned()) else { return };
    let (tx, rx) = channel();
    st.status = "Logging in...".into();
    log::info!("lobby: entering as {}", c.name);
    let _ = cfg;
    std::thread::spawn(move || {
        let r = lobby.select(&c).map(|m| (m, lobby));
        let _ = tx.send(r);
    });
    st.job = Some(Job::Enter(rx));
}

/// "Delete X?" answered Yes.
fn delete(st: &mut State) {
    let (Some(mut lobby), Some(c)) = (st.lobby.take(), st.chosen().cloned()) else { return };
    let (tx, rx) = channel();
    st.status = "Deleting the character...".into();
    log::info!("lobby: deleting {}", c.name);
    std::thread::spawn(move || {
        let r = (|| {
            lobby.delete_character(&c)?;
            let chars = lobby.characters()?;
            Ok((lobby, chars))
        })();
        let _ = tx.send(r);
    });
    st.job = Some(Job::Delete(rx));
}

/// An error as the OK window says it: a lobby code's FFXI text, else the message.
fn error_text(art: &Art, e: &anyhow::Error) -> String {
    let s = format!("{e:#}");
    let code = s.rsplit_once("(FFXI-").and_then(|(_, c)| c.split(')').next()?.parse::<u32>().ok());
    match code {
        Some(c) => {
            let t = art.error_text(c);
            if t.contains('\n') { t } else { format!("{t}\n{s}") }
        }
        None => s,
    }
}

/// A finished job's answer; Some when the world can start.
fn poll_job(st: &mut State, cfg: &mut Config, art: &Art, game: &Path) -> Result<Option<Entered>> {
    let Some(job) = st.job.take() else { return Ok(None) };
    match job {
        Job::Login(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::Login(rx)),
            Err(TryRecvError::Disconnected) => fail(st, "The login stopped.".into()),
            Ok(Ok((lobby, chars, trust))) => {
                st.status.clear();
                log::info!("lobby: logged in, {} character slot(s)", chars.len());
                if let Some(t) = trust {
                    keep_trust(cfg, &t);
                }
                // A login that worked: the password remembered (sealed) or forgotten as the box says, the login first
                // in the lists.
                cfg.saved_password = if cfg.remember_password {
                    crate::secret::seal(&cfg.server, &cfg.username, &st.password).unwrap_or_else(|e| {
                        log::warn!("remembering the password: {e:#}");
                        String::new()
                    })
                } else {
                    String::new()
                };
                cfg.remember_login();
                save(cfg);
                st.lobby = Some(lobby);
                st.chars = chars;
                st.cursor = 0;
                st.list();
                st.otp.clear();
                st.screen = Screen::Title;
                st.menu = 0;
                // vita.txt's character, when it has one, is where the list's cursor starts.
                st.cursor = st
                    .entries
                    .iter()
                    .position(|&i| st.pick.as_deref().is_none_or(|n| st.chars[i].name.eq_ignore_ascii_case(n)))
                    .unwrap_or(0);
                if st.auto {
                    enter(st, cfg);
                }
            }
            Ok(Err(e)) => {
                log::warn!("lobby: login failed: {e:#}");
                if e.downcast_ref::<crate::net::auth::Refused>()
                    .is_some_and(|r| r.0 == crate::net::auth::TRUST_REJECTED)
                {
                    keep_trust(cfg, "");
                }
                st.auto = false;
                fail(st, error_text(art, &e));
            }
        },
        Job::Create(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::Create(rx)),
            Err(TryRecvError::Disconnected) => fail(st, "The account request stopped.".into()),
            Ok(Ok(())) => {
                st.status.clear();
                st.ok = Some(format!("The account {} was created. Log in to make a character.", cfg.username));
            }
            Ok(Err(e)) => fail(st, error_text(art, &e)),
        },
        Job::Enter(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::Enter(rx)),
            Err(TryRecvError::Disconnected) => {
                back_to_login(st, cfg);
                fail(st, "The world entry stopped.".into());
            }
            Ok(Ok((login, lobby))) => {
                log::info!("lobby: select {}: map server {}:{}", login.name, login.map.0, login.map.1);
                let (search, expansions) = (login.search, lobby.expansions);
                drop(lobby);
                let dll = std::fs::read(crate::dat::ffximain(game)).context("reading FFXiMain.dll")?;
                let codec = crate::net::map::compress::Codec::from_ffximain(&dll)
                    .context("the packet codec from FFXiMain.dll")?;
                let net = crate::client::net::spawn(login, cfg.username.clone(), codec, false);
                return Ok(Some(Entered { net, search, expansions }));
            }
            Ok(Err(e)) => {
                log::warn!("lobby: world entry failed: {e:#}");
                back_to_login(st, cfg);
                fail(st, error_text(art, &e));
            }
        },
        Job::NameCheck(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::NameCheck(rx)),
            Err(TryRecvError::Disconnected) => creator_failed(st, "The name check stopped.".into()),
            Ok(Ok((lobby, refused))) => {
                st.status.clear();
                log::info!("lobby: name check: {}", refused.map_or("passed".into(), |c| format!("refused ({c})")));
                st.lobby = Some(lobby);
                if let Some(c) = st.creator.as_mut() {
                    c.checked(art, refused);
                }
            }
            Ok(Err(e)) => {
                log::warn!("lobby: name check failed: {e:#}");
                creator_failed(st, error_text(art, &e));
            }
        },
        Job::Made(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::Made(rx)),
            Err(TryRecvError::Disconnected) => creator_failed(st, "The create stopped.".into()),
            Ok(Ok((lobby, refused, list))) => {
                st.status.clear();
                log::info!("lobby: create: {}", refused.map_or("done".into(), |c| format!("refused ({c})")));
                st.lobby = Some(lobby);
                if refused.is_none() {
                    st.chars = list.clone();
                    st.list();
                }
                if let Some(c) = st.creator.as_mut() {
                    c.created(art, refused, &list);
                }
            }
            Ok(Err(e)) => {
                log::warn!("lobby: create failed: {e:#}");
                creator_failed(st, error_text(art, &e));
            }
        },
        Job::Delete(rx) => match rx.try_recv() {
            Err(TryRecvError::Empty) => st.job = Some(Job::Delete(rx)),
            Err(TryRecvError::Disconnected) => {
                back_to_login(st, cfg);
                fail(st, "The delete stopped.".into());
            }
            Ok(Ok((lobby, chars))) => {
                st.status.clear();
                st.lobby = Some(lobby);
                st.chars = chars;
                st.list();
                st.screen = Screen::Title;
                st.menu = 0;
            }
            Ok(Err(e)) => {
                back_to_login(st, cfg);
                fail(st, error_text(art, &e));
            }
        },
    }
    Ok(None)
}

/// A creator request lost the lobby link: its error, then (on OK) the login form.
fn creator_failed(st: &mut State, text: String) {
    st.status.clear();
    match st.creator.as_mut() {
        Some(c) => c.failed(text),
        None => fail(st, text),
    }
}

fn fail(st: &mut State, text: String) {
    st.status.clear();
    st.ok = Some(text);
}

/// A trust token from the login: kept sealed for this server and account (empty: dropped).
fn keep_trust(cfg: &mut Config, token: &str) {
    let sealed = if token.is_empty() {
        String::new()
    } else {
        match crate::secret::seal_token(&cfg.server, &cfg.username, token) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("keeping the trust token: {e:#}");
                return;
            }
        }
    };
    let (server, user) = (cfg.server.clone(), cfg.username.clone());
    cfg.set_trust_token(&server, &user, sealed);
    save(cfg);
}

/// The login form's layout (client/mod.rs login_window, 4 fields): (window, field rects, check, trust, buttons).
struct Form {
    win: [f32; 4],
    rows: [f32; FIELDS + 2],
    fields: [[f32; 4]; FIELDS],
    check: [f32; 4],
    trust: [f32; 4],
    buttons: [[f32; 4]; ACTIONS.len()],
}

fn form(hud: &Hud, otp_hint: &str) -> Form {
    let pitch = 22.0;
    let n = FIELDS;
    let base_h = 52.0 + (n + 1) as f32 * pitch;
    let check_w = hud.say_width(&format!("\u{25a1} {CAPTION}")) + 4.0;
    let trust_w = hud.say_width(&format!("\u{25a1} {TRUST_CAPTION}")) + 4.0;
    let code_w = hud.say_width("00000000").max(hud.say_width(otp_hint)) + 12.0;
    let widths = ACTIONS.map(|a| (art::label_width(a) + 14.0).max(88.0).round());
    let gaps = 24.0 * (ACTIONS.len() - 1) as f32;
    let ww = 380.0f32
        .max(148.0 + check_w + 16.0)
        .max(148.0 + code_w + 16.0 + trust_w + 16.0)
        .max(widths.iter().sum::<f32>() + gaps + 32.0);
    let (wx, wy) = (((W - ww) / 2.0).round(), (H * 0.65 - base_h / 2.0).max(H * 0.52).round());
    let row = |i: usize| wy + 14.0 + i as f32 * pitch;
    let fields = std::array::from_fn(|i| {
        let w = if i == n - 1 { code_w } else { ww - 164.0 };
        [wx + 148.0, row(i), w, 18.0]
    });
    let check = [wx + 148.0, row(n), check_w, 18.0];
    let trust = [wx + 148.0 + code_w + 16.0, row(n - 1), trust_w, 18.0];
    let ay = row(n + 1) + 6.0;
    let mut bx = (wx + (ww - widths.iter().sum::<f32>() - gaps) / 2.0).round();
    let buttons = std::array::from_fn(|k| {
        let r = [bx, ay, widths[k], 16.0];
        bx += widths[k] + 24.0;
        r
    });
    Form { win: [wx, wy, ww, base_h], rows: std::array::from_fn(row), fields, check, trust, buttons }
}

fn otp_hint(cfg: &Config) -> &'static str {
    if cfg.trust_computer && !cfg.trust_token.is_empty() { "trusted" } else { "only with 2FA" }
}

/// The screen's art into `q`, windows over it into `top`, text into the Hud.
fn draw(q: &mut Quads, top: &mut Quads, hud: &mut Hud, st: &State, cfg: &Config, art: &Art, installed: u32) {
    let frame = st.frame();
    let modal = st.ok.is_some() || st.prompt.is_some() || st.busy() || st.ime.is_some();
    match st.screen {
        Screen::Login => {
            let (help, version) =
                art::title(q, art, W, H, &Title { buttons: None, owned: 0, wardrobes: 0, hand: None });
            version_text(hud, version);
            let hint = otp_hint(cfg);
            let f = form(hud, hint);
            art::frame(q, art, f.win[0], f.win[1], f.win[2], f.win[3]);
            let filled = (0..FIELDS - 1).all(|i| !field(cfg, &st.password, &st.otp, i).trim().is_empty());
            for i in 0..FIELDS {
                let r = f.fields[i];
                hud.say(LABELS[i], f.win[0] + 16.0, f.rows[i] + 1.0, WHITE);
                let on = st.focus == i && !st.busy();
                q.rect(r[0], r[1], r[2], r[3], if on { [0.16, 0.2, 0.45, 0.6] } else { [0.0, 0.0, 0.0, 0.35] });
                let text = field(cfg, &st.password, &st.otp, i);
                let shown = if i == 2 { "*".repeat(text.chars().count()) } else { text };
                let shown = fit_tail(hud, &shown, r[2] - 10.0);
                if shown.is_empty() && i == FIELDS - 1 && !on {
                    hud.say(hint, r[0] + 4.0, r[1] + 1.0, GREY);
                }
                hud.say(&shown, r[0] + 4.0, r[1] + 1.0, WHITE);
                // Fields with values used before: arrows to say LEFT / RIGHT goes through them.
                let used = if i == 0 {
                    cfg.servers().len()
                } else if i == 1 {
                    cfg.accounts(&cfg.server).len()
                } else {
                    0
                };
                if used > 1 && on {
                    hud.say("<  >", r[0] + r[2] - 26.0, r[1] + 1.0, GREY);
                }
            }
            let boxed = |on: bool, caption: &str| format!("{} {caption}", if on { '\u{25a0}' } else { '\u{25a1}' });
            let colour = if st.busy() { GREY } else { WHITE };
            hud.say(&boxed(cfg.remember_password, CAPTION), f.check[0], f.check[1] + 1.0, colour);
            hud.say(&boxed(cfg.trust_computer, TRUST_CAPTION), f.trust[0], f.trust[1] + 1.0, colour);
            let enabled = [filled, filled, true, true];
            let mut hand = None;
            for k in 0..ACTIONS.len() {
                let on = st.focus == FIRST + k && !st.busy();
                art::captioned(q, art, f.buttons[k], ACTIONS[k], on, enabled[k] && !st.busy());
                if on {
                    hand = Some((f.buttons[k][0] - 1.0, f.buttons[k][1] - 1.0));
                }
            }
            match st.focus {
                // The hand left of the box, or of the field's label.
                CHECK => hand = Some((f.check[0] - 24.0, f.check[1])),
                TRUST => hand = Some((f.trust[0] - 22.0, f.trust[1])),
                i if i < FIELDS => hand = Some((f.win[0] - 10.0, f.rows[i])),
                _ => {}
            }
            if let Some((hx, hy)) = hand.filter(|_| !modal) {
                art::hand(q, art, hx, hy, frame);
            }
            let help = help.unwrap_or_default();
            let text = if !st.status.is_empty() {
                (st.status.clone(), YELLOW)
            } else {
                (login_help(st, cfg, filled).to_string(), WHITE)
            };
            help_text(hud, help, &text.0, text.1);
        }
        Screen::Title => {
            let enabled = title_enabled(st);
            let logos = st.lobby.as_ref().map_or(0, |l| l.expansions) & installed;
            let wardrobes = st.lobby.as_ref().map_or(0, |l| l.features);
            let child_enabled: [bool; 5] = std::array::from_fn(|i| enabled[CHILD[i]]);
            let t = Title {
                buttons: Some((CHILD[st.menu], child_enabled)),
                owned: logos,
                wardrobes,
                hand: (!modal).then_some(frame),
            };
            let (help, version) = art::title(q, art, W, H, &t);
            version_text(hud, version);
            let text =
                if st.status.is_empty() { (ITEMS[st.menu].1.to_string(), WHITE) } else { (st.status.clone(), YELLOW) };
            help_text(hud, help.unwrap_or_default(), &text.0, text.1);
        }
        Screen::Create => {
            let help = art::help_frame(q, art, W, H).unwrap_or_default();
            if let Some(c) = &st.creator {
                let mut over = Vec::new();
                c.draw(q, top, hud, art, frame, &mut over);
                PENDING.with(|p| p.borrow_mut().extend(over));
                let text = if st.status.is_empty() { (c.help(art), WHITE) } else { (st.status.clone(), YELLOW) };
                help_text(hud, help, &text.0, text.1);
            }
        }
        Screen::Select => {
            let used: Vec<bool> = (0..16).map(|i| i < st.entries.len()).collect();
            let help = art::help_frame(q, art, W, H).unwrap_or_default();
            let rects =
                art::select_list(q, art, W, H, st.cursor, &used, (st.prompt.is_none() && !modal).then_some(frame));
            art::select_overlay(q, art, W, H);
            for (i, r) in rects.iter().enumerate() {
                let Some(c) = st.entries.get(i).and_then(|&k| st.chars.get(k)) else { continue };
                let d = if i == st.cursor { -1.0 } else { 0.0 };
                let colour = if c.status == 2 {
                    [160, 160, 160, 255]
                } else if c.rename_required {
                    [254, 254, 0, 255]
                } else {
                    WHITE
                };
                hud.say(&c.name, r[0] + 4.0 + d, r[1] + 2.0 + d, colour);
            }
            if let Some(c) = st.chosen() {
                info_panel(q, art, c);
            }
            counts(hud, st);
            let text = if !st.status.is_empty() {
                (st.status.clone(), YELLOW)
            } else {
                (art.msg(8, if st.deleting { 0x6a } else { 0x69 }, "Select a character."), WHITE)
            };
            help_text(hud, help, &text.0, text.1);
        }
    }
    if let Some(p) = st.prompt {
        let (yes, text) = match p {
            Prompt::Login(y) => {
                (y, printf(&art.msg(10, 0x52, "Log in with %s?"), &[st.chosen().map_or("", |c| c.name.as_str())]))
            }
            Prompt::Delete(y) => {
                let name = st.chosen().map_or("", |c| c.name.as_str());
                (y, format!("{}\n{}", printf(&art.msg(10, 0x29, "Delete %s?"), &[name]), art.msg(8, 0xae, "")))
            }
            // Retail's line names L3 and the "D" key (not in the message files): ours names L1.
            Prompt::Erase(y) => (
                y,
                format!(
                    "{}\nTo delete your character, hold down\nthe L1 button and select the \"Delete\" button.",
                    art.msg(8, 0xbc, "Are you sure you want to erase this data?")
                ),
            ),
            Prompt::Countdown(since, y) => {
                let left = DELETE_WAIT.saturating_sub(since.elapsed().as_secs());
                (
                    y,
                    format!(
                        "{}\n{}",
                        art.msg(10, 0x37, "Your character will be deleted in %d seconds.")
                            .replace("%d", &left.to_string()),
                        art.msg(8, 0xe7, "Select cancel to terminate the deletion process.")
                    ),
                )
            }
        };
        let r = match p {
            Prompt::Login(_) | Prompt::Delete(_) => art::yes_no(top, art, yes, W, H, frame),
            Prompt::Erase(_) | Prompt::Countdown(..) => art::delete_cancel(top, art, yes, W, H, frame),
        };
        if let Some(r) = r {
            pending_block(hud, &text, r);
        }
    }
    if let Some(t) = &st.ok
        && let Some(r) = art::ok(top, art, W, H, frame)
    {
        pending_block(hud, t, r);
    }
}

/// Text that goes over the windows in `top` (their own text), drawn after them.
fn draw_top_text(hud: &mut Hud, st: &State, art: &Art) {
    let _ = art;
    let pending = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    for (s, x, y) in pending {
        hud.say(&s, x, y, WHITE);
    }
    if let Some(n) = &st.note {
        hud.rect(0.0, 0.0, W, 20.0, [0, 0, 0, 160]);
        hud.say(n, 8.0, 2.0, YELLOW);
    }
}

thread_local! {
    /// A window's text lines queued while its frame goes to the top quads (drawn after them).
    static PENDING: std::cell::RefCell<Vec<(String, f32, f32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// client/game_ui.rs text_block: lines centred in the rect (x0, y0, x1, y1), wrapped when too wide; queued for after
/// the window.
fn pending_block(hud: &Hud, text: &str, r: [f32; 4]) {
    let (bw, bh) = (r[2] - r[0], r[3] - r[1]);
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let widest = |l: &[String]| l.iter().map(|s| hud.say_width(s)).fold(0.0, f32::max);
    let fits = widest(&lines) <= bw;
    if !fits {
        lines = lines.iter().flat_map(|l| wrap(hud, l, bw)).collect();
    }
    let th = lines.len() as f32 * 16.0;
    let x = if fits { r[0] + ((bw - widest(&lines)) / 2.0).trunc() } else { r[0] };
    let y = if th <= bh { r[1] + ((bh - th) / 2.0).trunc() } else { r[1] };
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        for (i, l) in lines.into_iter().enumerate() {
            p.push((l, x, y + 16.0 * i as f32));
        }
    });
}

pub(super) fn wrap(hud: &Hud, line: &str, max: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in line.split(' ') {
        let tried = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if hud.say_width(&tried) > max && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            cur = word.to_string();
        } else {
            cur = tried;
        }
    }
    out.push(cur);
    out
}

/// The text's end that fits in `max` px (a long server name shows its end, as typing does).
fn fit_tail(hud: &Hud, s: &str, max: f32) -> String {
    let mut t = s.to_string();
    while !t.is_empty() && hud.say_width(&t) > max {
        t.remove(0);
    }
    t
}

fn version_text(hud: &mut Hud, at: art::Slot) {
    let v = format!("ver.{} build {}", env!("CARGO_PKG_VERSION"), super::BUILD);
    let x = at.x.min(W - hud.say_width(&v) - 8.0);
    hud.say(&v, x, at.y, WHITE);
}

/// The help line, centred in the help strip (cut at the screen's edge when too long).
/// The help line (client/game_ui.rs help_line): centred when it fits in W - 16, else after 30 frames it scrolls left
/// 2 px a 30 Hz frame, drawn twice end to end with a gap.
fn help_text(hud: &mut Hud, at: art::Slot, text: &str, colour: [u8; 4]) {
    let w = hud.say_width(text);
    if w <= W - 16.0 {
        hud.say(text, ((W - w) / 2.0).trunc(), at.y, colour);
        return;
    }
    let since = HELP.with(|h| {
        let mut h = h.borrow_mut();
        if h.0 != text {
            *h = (text.to_string(), Instant::now());
        }
        h.1.elapsed().as_secs_f32()
    });
    let looped = format!("        {text}");
    let cycle = hud.say_width(&looped);
    let off = ((since * 30.0 - 30.0).max(0.0) * 2.0) % cycle;
    hud.say(&looped, -off, at.y, colour);
    if cycle - off < W {
        hud.say(&looped, cycle - off, at.y, colour);
    }
}

thread_local! {
    /// The help line scrolling: its text and since when.
    static HELP: std::cell::RefCell<(String, Instant)> = std::cell::RefCell::new((String::new(), Instant::now()));
}

fn login_help(st: &State, cfg: &Config, filled: bool) -> &'static str {
    match st.focus {
        0 if cfg.servers().len() > 1 => "The server's address. CROSS: type it. LEFT / RIGHT: servers used before.",
        0 => "The server's address. CROSS: type it.",
        1 if cfg.accounts(&cfg.server).len() > 1 => {
            "CROSS: type the account. LEFT / RIGHT: accounts used before on this server."
        }
        1 => "The account name. CROSS: type it.",
        2 => "The account's password. CROSS: type it.",
        3 => "Only for an account with two-factor sign-in: the six digits from the authenticator app.",
        CHECK => "Keep the password on this console, encrypted, and fill it in next time.",
        TRUST => {
            "With two-factor sign-in: log in once with the code, then this console needs none until the server stops trusting it."
        }
        f if f >= FIRST && f < FIRST + 2 && !filled => "Enter the server, account name and password first.",
        f if f == FIRST => "Log in with this account. (START logs in from anywhere on the form.)",
        f if f == FIRST + 1 => "Create a new account on this server with the account name and password above.",
        f if f == FIRST + 2 => "Update the game files and the PlayOnline Viewer's from Square Enix's servers.",
        _ => "Exit the game.",
    }
}

/// FUN_102374f0 (client/select.rs info_panel): the name, then World / Race / Job / Level / Area in the lobbywin glyph
/// font, from y = H * 370 / 448.
fn info_panel(q: &mut Quads, a: &Art, c: &Character) {
    let base = (H * 0.825_892_87).trunc();
    art::script_text(q, a, c.name.as_bytes(), 16.0, base - 144.0);
    let values: [Vec<u8>; 5] = [
        encode_sjis(&c.world),
        a.msg_raw(6, (c.race as usize).saturating_sub(1), ""),
        a.msg_raw(3, c.main_job as usize, ""),
        c.main_level.max(1).to_string().into_bytes(),
        a.area_raw(c.zone),
    ];
    for (k, v) in values.iter().enumerate() {
        let y = base - 108.0 + 18.0 * k as f32;
        art::script_text(q, a, &a.msg_raw(1, k, ""), 16.0, y);
        art::script_text(q, a, v, 60.0, y);
    }
}

/// The slot counts at the top right (client/select.rs counts; in the Hud's font here).
fn counts(hud: &mut Hud, st: &State) {
    let used = st.entries.len();
    let free = st.chars.iter().take(16).filter(|c| c.status == 1 && c.is_empty_slot()).count();
    let lines = [format!("Characters: {used}"), format!("Free slots: {free}")];
    for (k, l) in lines.iter().enumerate() {
        hud.say(l, W - 240.0, 35.0 + 16.0 * k as f32, WHITE);
    }
}

fn snapshot(st: &State, cfg: &Config) -> Snap {
    Snap {
        screen: match st.screen {
            Screen::Login => "login",
            Screen::Title => "title",
            Screen::Select => "select",
            Screen::Create => "create",
        },
        focus: st.focus,
        menu: st.menu,
        cursor: st.cursor,
        prompt: match st.prompt {
            Some(Prompt::Login(y)) => format!("login {}", if y { "yes" } else { "no" }),
            Some(Prompt::Delete(y)) => format!("delete {}", if y { "yes" } else { "no" }),
            Some(Prompt::Erase(y)) => format!("erase {}", if y { "delete" } else { "cancel" }),
            Some(Prompt::Countdown(t, y)) => {
                format!(
                    "countdown {} {}",
                    DELETE_WAIT.saturating_sub(t.elapsed().as_secs()),
                    if y { "delete" } else { "cancel" }
                )
            }
            None => String::new(),
        },
        ok: st.ok.clone().unwrap_or_default(),
        status: st.status.clone(),
        busy: st.busy(),
        keyboard: st.ime.is_some(),
        chars: st.entries.iter().filter_map(|&i| st.chars.get(i)).map(|c| c.name.clone()).collect(),
        server: cfg.server.clone(),
        account: cfg.username.clone(),
        has_password: !st.password.is_empty(),
        step: st.creator.as_ref().map_or(-1, |c| c.step as i32),
        name: st.creator.as_ref().map(|c| c.name.clone()).unwrap_or_default(),
    }
}

/// The remote control's API in the lobby: lobby.state(), chat.add (a note over the screen), game.player() / zone()
/// as nil (scripts that wait for the world keep waiting), plus the script host's own test table.
fn install(lua: &mlua::Lua, snap: Rc<std::cell::RefCell<Snap>>) -> mlua::Result<()> {
    let g = lua.globals();
    let lobby = lua.create_table()?;
    lobby.set(
        "state",
        lua.create_function(move |lua, ()| {
            let s = snap.borrow().clone();
            let t = lua.create_table()?;
            t.set("screen", s.screen)?;
            t.set("focus", s.focus)?;
            t.set("menu", s.menu)?;
            t.set("cursor", s.cursor)?;
            t.set("prompt", s.prompt)?;
            t.set("ok", s.ok)?;
            t.set("status", s.status)?;
            t.set("busy", s.busy)?;
            t.set("keyboard", s.keyboard)?;
            t.set("chars", s.chars)?;
            t.set("server", s.server)?;
            t.set("account", s.account)?;
            t.set("has_password", s.has_password)?;
            t.set("step", s.step)?;
            t.set("name", s.name)?;
            Ok(t)
        })?,
    )?;
    g.set("lobby", lobby)?;
    let chat = lua.create_table()?;
    chat.set(
        "add",
        lua.create_function(|lua, text: String| {
            super::script::push(lua, super::script::Cmd::Add(text));
            Ok(())
        })?,
    )?;
    g.set("chat", chat)?;
    let game = lua.create_table()?;
    game.set("player", lua.create_function(|_, ()| Ok(mlua::Value::Nil))?)?;
    game.set("zone", lua.create_function(|_, ()| Ok(mlua::Value::Nil))?)?;
    g.set("game", game)?;
    Ok(())
}
