//! The character creator in the lobby, as the desktop's with Simple Character Creation on (config tool 0023,
//! client/mod.rs LobbyScreen::Create with creator_simple): a 2D portrait of the race, face and hair in place of the
//! dancer, and retail's step windows: race, face, hair, size, job (chmkrace .. chmkjobs), the name (chmkname, a
//! random one from the client's tables), the world list and the Gold World Pass (worldsel / chmkpass, then the
//! server's name check, view 0x22), the nation (chmktown) and "Register this character?" (ptc6yesn), then the
//! create (view 0x21) and the login with the new character.
//!
//! Pad: UP / DOWN choose, CROSS goes on, CIRCLE goes back (from the race step: out of the creator). On the name:
//! CROSS types it (or goes on once there is one), TRIANGLE types it again, SQUARE rolls a random one. On the pass:
//! CROSS checks, TRIANGLE types a pass.

use super::lobby_ui::{self as art, Art, WHITE, printf};
use crate::audio::Ui as Se;
use crate::dat::DatIndex;
use crate::net::lobby::{Character, LEAVES_LOBBY, NAME_REFUSALS, NewCharacter};
use crate::render::hud::Hud;
use crate::render::ui2d::Quads;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;

const W: f32 = crate::render::W as f32;
const H: f32 = crate::render::H as f32;

/// Step menus and their item counts, race .. nation (client/creator.rs STEPS).
const STEPS: [(&str, usize); 7] = [
    ("menu    chmkrace", 8),
    ("menu    chmkface", 8),
    ("menu    chmkhair", 2),
    ("menu    chmksize", 3),
    ("menu    chmkjobs", 6),
    ("menu    chmkname", 0),
    ("menu    chmktown", 3),
];
/// worldsel's visible rows.
const WORLD_ROWS: usize = 14;
const NAME: usize = 5;
const NATION: usize = 6;
const CONFIRM: usize = 7;
const CREATING: usize = 8;

/// Where an OK popup goes when closed (client/mod.rs CreatorNext).
#[derive(Clone)]
enum Next {
    Step(usize),
    World,
    Then(String, Box<Next>),
    Leave,
    LeaveLobby,
    Login(Character),
}

/// What the lobby is to do for the creator.
pub enum Act {
    None,
    /// Out of the creator, to the title menu.
    Leave,
    /// Out of the lobby, to the login form.
    LeaveLobby,
    /// The keyboard for the name (true) or the pass (false), with its text.
    Keyboard(bool, String),
    /// The server's name check (view 0x22).
    Check {
        name: String,
        world: String,
        pass: String,
    },
    /// The create (view 0x21).
    Create(NewCharacter),
    /// Log in with the new character.
    Login(Character),
}

struct WorldStep {
    rows: Vec<String>,
    cursor: usize,
    top: usize,
    /// The pass window, open: its digits.
    pass: Option<String>,
}

impl WorldStep {
    /// Worlds 1..=200 not "unknown", in a random order (FUN_1023d6c0 mode 0).
    fn new(worlds: &[(u32, String)]) -> Option<Self> {
        let mut rows: Vec<String> =
            worlds.iter().filter(|(id, n)| (1..=200).contains(id) && n != "unknown").map(|(_, n)| n.clone()).collect();
        if rows.is_empty() {
            return None;
        }
        for i in (1..rows.len()).rev() {
            rows.swap(i, rand() as usize % (i + 1));
        }
        Some(Self { rows, cursor: 0, top: 0, pass: None })
    }
}

fn rand() -> u32 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b)
}

/// The portrait (client/creator.rs Portrait): file 39631 + face + (race + hair x 8) x 8, read on a thread after a
/// 10-frame settle, faded out and in 8 levels a 30 Hz frame.
struct Portrait {
    want: Option<u32>,
    shown: Option<u32>,
    state: u32,
    level: i32,
    up: Option<(f32, f32)>,
    rx: Option<Receiver<Option<(u32, u32, Vec<u8>)>>>,
    /// A picture to send to the Hud's image.
    pending: Option<(u32, u32, Vec<u8>)>,
    ticks: f32,
    last: Option<std::time::Instant>,
}

impl Default for Portrait {
    fn default() -> Self {
        Self {
            want: None,
            shown: None,
            state: 0,
            level: 0x80,
            up: None,
            rx: None,
            pending: None,
            ticks: 0.0,
            last: None,
        }
    }
}

fn portrait_picture(index: &DatIndex, file: u32) -> Option<(u32, u32, Vec<u8>)> {
    let ui = crate::dat::ui::UiFile::parse(&index.read(file).ok()?).ok()?;
    let cell = ui.libs.first()?.sprites.first()?.cells.first()?.clone();
    let img = ui.images.get(&cell.texture)?;
    let (u, v, w, h) = (cell.uv[0] as u32, cell.uv[1] as u32, cell.size[0] as u32, cell.size[1] as u32);
    if u + w > img.width || v + h > img.height {
        return None;
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in v..v + h {
        let at = ((y * img.width + u) * 4) as usize;
        rgba.extend_from_slice(&img.rgba[at..at + (w * 4) as usize]);
    }
    Some((w, h, rgba))
}

impl Portrait {
    fn update(&mut self, want: u32, index: &Arc<DatIndex>) {
        let now = std::time::Instant::now();
        let dt = self.last.map_or(0.0, |t| (now - t).as_secs_f32().min(0.1));
        self.last = Some(now);
        self.want = Some(want);
        self.ticks += dt * 30.0;
        while self.ticks >= 1.0 {
            self.ticks -= 1.0;
            self.frame(index);
        }
    }

    fn frame(&mut self, index: &Arc<DatIndex>) {
        match self.state {
            0 if self.want != self.shown => (self.shown, self.state) = (self.want, 1),
            1..=9 => self.state += 1,
            10 => self.state = if self.want != self.shown { 0 } else { 0xb },
            _ => {}
        }
        match self.state {
            0xb if self.level != 0 => self.level -= 8,
            0xb => self.state += 1,
            0xc => {
                let Some(n) = self.shown else { return };
                let (index, (tx, rx)) = (index.clone(), channel());
                let _ = std::thread::Builder::new().name("portrait".into()).stack_size(128 << 10).spawn(move || {
                    let _ = tx.send(portrait_picture(&index, 39631 + n));
                });
                self.rx = Some(rx);
                self.state += 1;
            }
            0xd => {
                if let Some(got) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
                    self.rx = None;
                    match got {
                        Some((w, h, rgba)) => {
                            self.up = Some((w as f32, h as f32));
                            self.pending = Some((w, h, rgba));
                        }
                        None => log::warn!("creator: portrait {} did not load", 39631 + self.shown.unwrap_or(0)),
                    }
                    self.state += 1;
                }
            }
            0xe if self.level != 0x80 => self.level += 8,
            0xe => self.state += 1,
            0xf => self.state = 0,
            _ => {}
        }
    }

    /// The picture at the origin, colour (0x80, 0x80, 0x80, 0xc0) x the level (a grey level: the Hud's image is
    /// alpha only, so a lower level fades it toward the black behind).
    fn draw(&mut self, hud: &mut Hud) {
        if let Some((w, h, rgba)) = self.pending.take() {
            hud.set_image(w, h, &rgba);
        }
        let Some((w, h)) = self.up else { return };
        let k = self.level as f32 / 128.0;
        hud.image(0.0, 0.0, w, h, [0.0, 0.0, 1.0, 1.0], ((1.5 * k).min(1.0) * k * 255.0) as u8);
    }
}

pub struct Creator {
    pub step: usize,
    race: usize,
    face: usize,
    hair: usize,
    size: usize,
    job: usize,
    nation: usize,
    pub name: String,
    world: Option<WorldStep>,
    yes: bool,
    /// The last (name, world, pass) the server passed, and one it refused (name, world, code).
    passed: Option<(String, String, String)>,
    refused: Option<(String, String, u16)>,
    checking: Option<(String, String, String)>,
    ok: Option<(String, Next)>,
    portrait: Portrait,
    index: Arc<DatIndex>,
    filter: Option<crate::poldic::NameFilter>,
    filter_load: Option<JoinHandle<crate::poldic::NameFilter>>,
    tables: Option<crate::client::randname::Tables>,
    tables_load: Option<JoinHandle<Option<crate::client::randname::Tables>>>,
    opened: std::time::Instant,
}

impl Creator {
    /// The creator opened: the name filter (the folder holding "FINAL FANTASY XI") and the random-name tables
    /// (FFXiMain) load on threads.
    pub fn open(index: Arc<DatIndex>, game: &std::path::Path) -> Self {
        let dir = game.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let ffxi = game.to_path_buf();
        let spawn = |name: &str| std::thread::Builder::new().name(name.into()).stack_size(256 << 10);
        let filter_load = spawn("name-filter").spawn(move || crate::poldic::NameFilter::load(&dir)).ok();
        let tables_load = spawn("name-tables").spawn(move || crate::client::randname::Tables::load(&ffxi)).ok();
        Self {
            step: 0,
            race: 0,
            face: 0,
            hair: 0,
            size: 0,
            job: 0,
            nation: 0,
            name: String::new(),
            world: None,
            yes: false,
            passed: None,
            refused: None,
            checking: None,
            ok: None,
            portrait: Portrait::default(),
            index,
            filter: None,
            filter_load,
            tables: None,
            tables_load,
            opened: std::time::Instant::now(),
        }
    }

    /// The loads joined once done (or from the name step on, waited for).
    fn loads(&mut self) {
        let wait = self.step >= NAME;
        if let Some(h) = self.filter_load.take_if(|h| wait || h.is_finished()) {
            self.filter = Some(h.join().unwrap_or(crate::poldic::NameFilter::Damaged));
        }
        if let Some(h) = self.tables_load.take_if(|h| wait || h.is_finished()) {
            self.tables = h.join().ok().flatten();
        }
    }

    fn refuses(&self, name: &[u8]) -> bool {
        self.filter.as_ref().is_some_and(|f| f.creator_refuses(name))
    }

    /// A random name for the race and face (client/creator.rs roll_name; no PlayOnline handle), first letter upper
    /// case; none when the filter refuses it.
    fn random_name(&self) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        let index = &self.index;
        let mut read = |file: u32, record: u32| {
            let mut f = std::fs::File::open(index.path(file)?).ok()?;
            f.seek(SeekFrom::Start(record as u64 * 16)).ok()?;
            let mut r = vec![0u8; 16];
            f.read_exact(&mut r).ok()?;
            Some(r)
        };
        let mut rnd = || rand() & 0x7fff;
        let name = crate::client::randname::roll(self.tables.as_ref(), self.race, self.face, b"", &mut read, &mut rnd)?;
        let name: String = name.iter().all(u8::is_ascii_alphabetic).then(|| {
            name.iter()
                .enumerate()
                .map(|(i, &c)| if i == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() } as char)
                .collect()
        })?;
        (!self.refuses(name.as_bytes())).then_some(name)
    }

    /// A typed name: letters only, at most 15, first upper case and the rest lower (FUN_1022dc60).
    pub fn set_name(&mut self, text: &str) {
        self.name = text
            .chars()
            .filter(char::is_ascii_alphabetic)
            .take(15)
            .enumerate()
            .map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() })
            .collect();
    }

    /// A typed pass: digits only, at most 10.
    pub fn set_pass(&mut self, text: &str) {
        if let Some(w) = self.world.as_mut()
            && w.pass.is_some()
        {
            w.pass = Some(text.chars().filter(char::is_ascii_digit).take(10).collect());
        }
    }

    /// Whether a request is under way (no input then).
    pub fn waiting(&self) -> bool {
        self.checking.is_some() || self.step == CREATING && self.ok.is_none()
    }

    /// The pad's presses this frame.
    pub fn input(
        &mut self,
        pressed: u32,
        art: &Art,
        chars: &[Character],
        worlds: &[(u32, String)],
        sounds: &mut Vec<Se>,
    ) -> Act {
        use super::sys::button;
        self.loads();
        let p = |b: u32| pressed & b != 0;
        if self.waiting() {
            return Act::None;
        }
        // An OK popup takes the input until closed.
        if let Some((_, then)) = self.ok.clone() {
            if !(p(button::CROSS) || p(button::CIRCLE)) {
                return Act::None;
            }
            self.ok = None;
            sounds.push(Se::Select);
            return match then {
                Next::Step(k) => {
                    self.step = k;
                    Act::None
                }
                Next::World => {
                    self.step = NAME;
                    self.world = WorldStep::new(worlds);
                    Act::None
                }
                Next::Then(text, then) => {
                    self.ok = Some((text, *then));
                    Act::None
                }
                Next::Leave => Act::Leave,
                Next::LeaveLobby => Act::LeaveLobby,
                Next::Login(c) => Act::Login(c),
            };
        }
        // The world step over the name step.
        if self.step == NAME
            && let Some(w) = self.world.as_mut()
        {
            match &w.pass {
                Some(pass) => {
                    if p(button::TRIANGLE) {
                        return Act::Keyboard(false, pass.clone());
                    }
                    if p(button::CIRCLE) {
                        w.pass = None;
                        (w.cursor, w.top) = (0, 0);
                        sounds.push(Se::Cancel);
                    } else if p(button::CROSS) {
                        let world = w.rows[w.cursor].clone();
                        let pass = pass.clone();
                        self.world = None;
                        return self.check(art, world, pass, sounds);
                    }
                }
                None => {
                    let n = w.rows.len();
                    if p(button::DOWN) {
                        if w.cursor + 1 < n {
                            w.cursor += 1;
                            if w.cursor >= w.top + WORLD_ROWS {
                                w.top += 1;
                            }
                        } else {
                            (w.cursor, w.top) = (0, 0);
                        }
                        sounds.push(Se::Cursor);
                    }
                    if p(button::UP) {
                        if w.cursor > 0 {
                            w.cursor -= 1;
                            w.top = w.top.min(w.cursor);
                        } else {
                            w.cursor = n - 1;
                            w.top = n.saturating_sub(WORLD_ROWS);
                        }
                        sounds.push(Se::Cursor);
                    }
                    if p(button::CIRCLE) {
                        self.world = None;
                        sounds.push(Se::Cancel);
                    } else if p(button::CROSS) {
                        w.pass = Some(String::new());
                        sounds.push(Se::Select);
                    }
                }
            }
            return Act::None;
        }
        match self.step {
            CONFIRM => {
                if p(button::LEFT) || p(button::RIGHT) {
                    self.yes = !self.yes;
                    sounds.push(Se::Cursor);
                }
                if p(button::CROSS) {
                    sounds.push(Se::Select);
                    if !self.yes {
                        self.step = NATION;
                        return Act::None;
                    }
                    self.step = CREATING;
                    // LSB: race 1..8, face byte = face x 2 + hair, job 1..6.
                    return Act::Create(NewCharacter {
                        race: self.race as u8 + 1,
                        face: (self.face * 2 + self.hair) as u8,
                        size: self.size as u8,
                        job: self.job as u8 + 1,
                        nation: self.nation as u8,
                    });
                }
                Act::None
            }
            NAME => {
                if p(button::SQUARE) {
                    match self.random_name() {
                        Some(n) => {
                            self.name = n;
                            sounds.push(Se::Cursor);
                        }
                        None => sounds.push(Se::Error),
                    }
                    return Act::None;
                }
                if p(button::TRIANGLE) || p(button::CROSS) && self.name.is_empty() {
                    return Act::Keyboard(true, self.name.clone());
                }
                if p(button::CIRCLE) {
                    self.step -= 1;
                    sounds.push(Se::Cancel);
                } else if p(button::CROSS) {
                    sounds.push(Se::Select);
                    self.world = WorldStep::new(worlds);
                    if self.world.is_none() {
                        self.ok = Some((art.error_text(3103), Next::Leave));
                    }
                }
                Act::None
            }
            step => {
                let n = STEPS[step].1;
                let sel = self.sel();
                if p(button::DOWN) {
                    self.set_sel((sel + 1) % n);
                    sounds.push(Se::Cursor);
                }
                if p(button::UP) {
                    self.set_sel((sel + n - 1) % n);
                    sounds.push(Se::Cursor);
                }
                if p(button::CIRCLE) {
                    sounds.push(Se::Cancel);
                    if step == 0 {
                        return Act::Leave;
                    }
                    // Back on the nation step starts over at the race, the choices kept.
                    self.step = if step == NATION { 0 } else { step - 1 };
                } else if p(button::CROSS) {
                    sounds.push(Se::Select);
                    let free = chars.iter().any(|c| c.status == 1 && c.is_empty_slot());
                    if step == 4 && !free {
                        let id = if chars.len() >= 16 { 0xc6 } else { 0xd8 };
                        self.ok = Some((art.msg(8, id, "There is no room for another character."), Next::Step(4)));
                    } else {
                        self.step += 1;
                        self.yes = false;
                    }
                }
                Act::None
            }
        }
    }

    /// The checks before the server's (FUN_10239720's order), then the request; a triple passed before goes straight
    /// to the nation step.
    fn check(&mut self, art: &Art, world: String, pass: String, sounds: &mut Vec<Se>) -> Act {
        let name = self.name.clone();
        let triple = (name.clone(), world.clone(), pass.clone());
        if self.passed.as_ref() == Some(&triple) {
            self.step = NATION;
            self.yes = false;
            sounds.push(Se::Select);
            return Act::None;
        }
        sounds.push(Se::Select);
        let refused = self.refused.as_ref().filter(|r| r.0 == name && r.1 == world).map(|r| 3000 + r.2 as u32);
        let popup = if (1..10).contains(&pass.len()) {
            Some((3111, Next::World))
        } else if name.len() < 3 {
            Some((3110, Next::Step(NAME)))
        } else if self.refuses(name.as_bytes()) {
            Some((3322, Next::Step(NAME)))
        } else {
            refused.map(|code| (code, Next::Step(NAME)))
        };
        match popup {
            Some((code, then)) => {
                self.ok = Some((art.error_text(code), then));
                Act::None
            }
            None => {
                self.checking = Some(triple);
                Act::Check { name, world, pass }
            }
        }
    }

    /// The name check's answer: passed, the nation step; refused, the error, then the name (its code remembered with
    /// the world), out of the lobby, or the world list again.
    pub fn checked(&mut self, art: &Art, refused: Option<u16>) {
        let checked = self.checking.take();
        match refused {
            None => {
                self.passed = checked;
                self.step = NATION;
                self.yes = false;
            }
            Some(code) => {
                let next = match code {
                    c if NAME_REFUSALS.contains(&c) => {
                        self.refused = checked.map(|(n, w, _)| (n, w, code));
                        Next::Step(NAME)
                    }
                    LEAVES_LOBBY => Next::LeaveLobby,
                    _ => Next::World,
                };
                self.ok = Some((art.error_text(3000 + code as u32), next));
            }
        }
    }

    /// The check or create failed outright (the link): the error, then out of the lobby.
    pub fn failed(&mut self, text: String) {
        self.checking = None;
        self.ok = Some((text, Next::LeaveLobby));
    }

    /// The create's answer: "Player data registered." then the login with the new character (not in the list:
    /// FFXI-3117 and out); refused, the error and the race step with the name cleared.
    pub fn created(&mut self, art: &Art, refused: Option<u16>, list: &[Character]) {
        match refused {
            None => {
                let made = list.iter().find(|c| c.name.eq_ignore_ascii_case(&self.name)).cloned();
                let next = match made {
                    Some(c) => Next::Login(c),
                    None => Next::Then(art.error_text(3117), Box::new(Next::Leave)),
                };
                self.ok = Some((art.msg(8, 0x82, "Player data registered."), next));
            }
            Some(code) => {
                self.passed = None;
                self.name.clear();
                let next = if code == LEAVES_LOBBY { Next::LeaveLobby } else { Next::Step(0) };
                self.ok = Some((art.error_text(3000 + code as u32), next));
            }
        }
    }

    fn sel(&self) -> usize {
        match self.step {
            0 => self.race,
            1 => self.face,
            2 => self.hair,
            3 => self.size,
            4 => self.job,
            NATION => self.nation,
            _ => 0,
        }
    }

    fn set_sel(&mut self, v: usize) {
        match self.step {
            0 => self.race = v,
            1 => self.face = v,
            2 => self.hair = v,
            3 => self.size = v,
            4 => self.job = v,
            NATION => self.nation = v,
            _ => {}
        }
    }

    /// The help line (client/creator.rs help_text, our pad's keys added on the name and pass).
    pub fn help(&self, art: &Art) -> String {
        match (&self.world, self.step) {
            (Some(w), _) if w.pass.is_some() => {
                format!("{} (CROSS: go on. TRIANGLE: type a pass.)", art.msg(8, 0x71, "Enter your Gold World Pass."))
            }
            (Some(_), _) => art.msg(8, 0x70, "Select a world."),
            (None, 0..=4) => art.msg(8, 0x6b + self.step, ""),
            // Retail's line names the numeric keypad's + key: ours, with the pad's buttons.
            (None, NAME) if self.name.is_empty() => {
                "Please enter a name. CROSS: type it. SQUARE: a random name.".to_string()
            }
            (None, NAME) => "CROSS: use this name. TRIANGLE: change it. SQUARE: another random name.".to_string(),
            (None, NATION) => art.msg(8, 0x72, "Select a country to start in."),
            _ => String::new(),
        }
    }

    /// The look the 3-D preview shows: race, face, hair, and whether the dancer is up (race .. name steps; the
    /// nation step and after show the zone alone, FUN_10246f10(.., 0)).
    pub fn look(&self) -> (usize, usize, usize, bool) {
        (self.race, self.face, self.hair, self.step < NATION)
    }

    /// The portrait (under everything: drawn into the Hud's first pass).
    pub fn draw_portrait(&mut self, hud: &mut Hud) {
        if self.step <= NAME {
            let index = self.index.clone();
            self.portrait.update((self.face % 8 + (self.race + self.hair * 8) * 8) as u32, &index);
            self.portrait.draw(hud);
        }
    }

    /// The step's windows into `q`, popups into `top`; their text into the Hud (`text`: under `top`, `over`: after).
    pub fn draw(
        &self,
        q: &mut Quads,
        top: &mut Quads,
        hud: &mut Hud,
        art: &Art,
        frame: usize,
        over: &mut Vec<(String, f32, f32)>,
    ) {
        let modal = self.ok.is_some() || self.waiting();
        let hand = (!modal).then_some(frame);
        let step = self.step.min(CREATING);
        match step {
            NAME if self.world.is_some() => {
                // chmkserv's draw hides chmkname's children: its frame only.
                art::window(q, art, STEPS[NAME].0, W, H, false, None, None, &[1, 2, 3, 4, 5, 6, 7, 8]);
            }
            NAME if self.checking.is_some() || self.ok.is_some() => {}
            s if s < CONFIRM => {
                art::menu(q, art, STEPS[s].0, W, H, self.sel(), if s == NAME { None } else { hand });
            }
            _ => {}
        }
        if step <= NAME {
            art::bare_window(q, art, &format!("menu    race{}", self.race.min(7) + 1), W, H);
            art::creator_stats(q, art, self.race, self.face, self.hair, self.size, self.job);
        }
        if step >= NATION {
            art::bare_window(q, art, &format!("menu    nation{}", self.nation.min(2) + 1), W, H);
        }
        if step == NATION {
            nation_text(hud, art, self.nation.min(2));
        }
        if step == NAME && self.checking.is_none() && self.ok.is_none() {
            self.name_entry(q, hud, art, self.world.is_none() && !modal);
        }
        if let Some(w) = &self.world {
            self.world_step(q, hud, art, w, hand);
        }
        if step == CONFIRM
            && let Some(r) = art::yes_no(top, art, self.yes, W, H, frame)
        {
            let text =
                format!("{}\n{}", printf(&art.msg(8, 0xaf, "Register %s?"), &[&self.name]), art.msg(8, 0xb0, ""));
            block(hud, &text, r, over);
        }
        if let Some((text, _)) = &self.ok
            && let Some(r) = art::ok(top, art, W, H, frame)
        {
            block(hud, text, r, over);
        }
    }

    /// chmkname's contents: the name at window + (16, 4), the caret blinking while it has the focus, and the
    /// Namingway pointer (lobbywin 140) at child 2.
    fn name_entry(&self, q: &mut Quads, hud: &mut Hud, art: &Art, active: bool) {
        let Some(m) = art.menu(STEPS[NAME].0) else { return };
        let Some((x, y)) = art::place(art, STEPS[NAME].0, W, H) else { return };
        let end = hud.say(&self.name, x + 16.0, y + 4.0, WHITE);
        if !active {
            return;
        }
        // The caret on for frames 16..29 of every 30.
        if (self.opened.elapsed().as_secs_f32() * 30.0) as u32 % 30 > 15 {
            hud.rect(end, y + 5.0, 2.0, 14.0, [255, 255, 255, 230]);
        }
        if let Some(c) = m.elements.iter().find(|e| e.id == 2)
            && let Some(lib) = art.ui.lib("menu    lobbywin")
        {
            q.sprite(&art.ui, lib, 140, x + c.x as f32, y + c.y as f32, 1.0, 1.0, 0x8080_8080);
        }
    }

    /// The world step (client/game_ui.rs world_step): chmkserv 4 px below its layout with the cursor row's world,
    /// then worldsel 8 px below with the rows, or chmkpass with the pass (or 8 0x3e).
    fn world_step(&self, q: &mut Quads, hud: &mut Hud, art: &Art, w: &WorldStep, hand: Option<usize>) {
        let at = |name: &str, dy: f32| art::place(art, name, W, H).map(|(x, y)| (x + 16.0, y + dy + 4.0));
        if art::window_off(q, art, "menu    chmkserv", W, H, (0.0, 4.0), None, None, &[]).is_some()
            && let Some((x, y)) = at("menu    chmkserv", 4.0)
        {
            hud.say(&w.rows[w.cursor], x, y, WHITE);
        }
        match &w.pass {
            None => {
                let sel = (w.cursor - w.top + 1) as u16;
                if art::window_off(q, art, "menu    worldsel", W, H, (0.0, 8.0), Some(sel), hand, &[]).is_some()
                    && let Some((x, y)) = at("menu    worldsel", 8.0)
                {
                    for (i, world) in w.rows.iter().skip(w.top).take(WORLD_ROWS).enumerate() {
                        hud.say(world, x, y + 16.0 * i as f32, WHITE);
                    }
                }
            }
            Some(pass) => {
                if art::window_off(q, art, "menu    chmkpass", W, H, (0.0, 8.0), None, None, &[]).is_some()
                    && let Some((x, y)) = at("menu    chmkpass", 8.0)
                {
                    let t = if pass.is_empty() { art.msg(8, 0x3e, "") } else { pass.clone() };
                    hud.say(&t, x, y, WHITE);
                }
            }
        }
    }
}

/// The nation's description (chmktown draw FUN_1022e7b0): the body centred as a block, lines 20 px apart; the title
/// centred 24 px above it.
fn nation_text(hud: &mut Hud, art: &Art, nation: usize) {
    let (title, body) = ([0x1d, 0x28, 0x33][nation], [0x1e, 0x29, 0x34][nation]);
    let body = art.msg(8, body, "");
    let lines: Vec<String> = body.split('\n').flat_map(|l| super::lobby::wrap(hud, l, W - 32.0)).collect();
    let n = lines.len().max(1) as f32;
    let bh = n * 16.0 + (n - 1.0) * 4.0;
    let widest = lines.iter().map(|l| hud.say_width(l)).fold(0.0, f32::max);
    let (x, y) = (((W - widest) / 2.0).trunc(), ((H - bh) / 2.0).trunc());
    for (i, l) in lines.iter().enumerate() {
        hud.say(l, x, y + 20.0 * i as f32, WHITE);
    }
    let t = art.msg(8, title, "");
    let c = (H / 2.0).trunc() - (bh / 2.0).trunc();
    hud.say(&t, ((W - hud.say_width(&t)) / 2.0).trunc(), c - 24.0, WHITE);
}

/// A window's text block (lobby.rs pending_block), queued in `over` for after the popups.
fn block(hud: &Hud, text: &str, r: [f32; 4], over: &mut Vec<(String, f32, f32)>) {
    let (bw, bh) = (r[2] - r[0], r[3] - r[1]);
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let widest = |l: &[String]| l.iter().map(|s| hud.say_width(s)).fold(0.0, f32::max);
    let fits = widest(&lines) <= bw;
    if !fits {
        lines = lines.iter().flat_map(|l| super::lobby::wrap(hud, l, bw)).collect();
    }
    let th = lines.len() as f32 * 16.0;
    let x = if fits { r[0] + ((bw - widest(&lines)) / 2.0).trunc() } else { r[0] };
    let y = if th <= bh { r[1] + ((bh - th) / 2.0).trunc() } else { r[1] };
    for (i, l) in lines.into_iter().enumerate() {
        over.push((l, x, y + 16.0 * i as f32));
    }
}
