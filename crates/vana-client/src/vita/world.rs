//! The game, milestone 1: the zone, the actors the network thread reports (NPCs and players, their looks loaded on
//! a thread of their own and drawn GPU-skinned with their idle / walk / run motions), our own movement on the zone's
//! collision (the desktop's ground.rs, its 30 Hz steps), an orbit camera, and the 0x015 position updates through the
//! network thread's shared SelfState.
//!
//! Milestone 2 adds zoning through the zone lines (the server moves us; the old zone and looks are dropped, the new
//! zone loaded) and a HUD in the game's own font: the zone's name, our name / job / HP / MP / TP, and name plates.
//!
//! Milestone 3 adds targeting (D-pad right / left cycle through what is in view, nearest first; the target goes to
//! the server in 0x015) with a target panel, and the chat log: chat, system and battle messages in the game's own
//! text and colours (dat/battle.rs).
//!
//! Milestone 4 adds talking to NPCs and doors (CROSS on the target, c2s 0x01A): the server's event scripts run on
//! the shared VM (vita/event.rs) with a dialogue window and choices; doors' boxes open in the collision as their
//! state changes and swing (vita/doors.rs); the server's zone lines (0x036 and friends) go to the log. Building
//! interiors (sub-areas) load as we walk in; the Mog House is its own scene with its door's exit menu. The debug
//! menu (vita/menu.rs) types lines through the system keyboard: chat, emotes, and the server's GM commands.
//!
//! Milestone 5, combat: engaging, melee swings with their lines held to the hit, draw / sheathe, hit reactions
//! (fading single-frame poses) and knockback, motion blends posed region by region, cast poses and monster TP move
//! motions from their effect files (World::action_motion), our status icons with their timers and the effects that
//! stop our movement, and the retail action menu (vita/actions.rs). An FPS counter sits top right; a scripted run
//! (vita/autotest.rs) drives the pad for unattended tests.
//!
//! Since then: retail's main menu (Status, Equipment, Items, Key Items, Config...) with item descriptions; draw
//! distance, fog, sun / ambient / point lights and the sky dome (update_atmos, vita/lamps.rs); weather and effects
//! (render/vita/effects.rs on the shared fx/) with their quarter-resolution layers, wall check and Auto levels;
//! music and sounds (audio/); ships (vita/ships.rs); name plates with their icons; first person and the test
//! spots; Lua scripts and the remote control for test runs (vita/script.rs, vita/remote.rs).

use super::Settings;
use super::chat::Log;
use super::event::{self, Event};
use super::lamps::{self, Lamp};
use super::menu::{self, Item, Menu, Page};
use super::script;
use super::sys::{self, Ime, Pad, button};
use crate::client::ground::{self, Ground};
use crate::client::myroom;
use crate::client::net::BattleMessage;
use crate::client::net::{EntityKind, EventStart, MotionState, NetCommand, NetEvent, NetHandle, ZoneText};
use crate::dat::battle::{self, BattleText, Ctx, Relation, Who};
use crate::dat::character::{Animation, Character, Look};
use crate::dat::collision::Collision;
use crate::dat::npc::NpcLook;
use crate::dat::zone::{Keys, Region};
use crate::dat::{self, DatIndex};
use crate::render::actor::{ActorGpu, Program as CharProgram};
use crate::render::hud::Hud;
use crate::render::zone::{Atmos, PointLight, Programs, ZoneGpu};
use crate::render::{self, SkinMesh};
use anyhow::{Context, Result, bail};
use glam::{Mat4, Vec2, Vec3};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

/// D3DRS_AMBIENT from an env's ambient colour (render/zone.wgsl ambient_rs): bytes floor(min(a, 1) x 128), / 255.
fn ambient_rs(a: Vec3) -> [f32; 3] {
    ((a.min(Vec3::ONE) * 128.0).floor() / 255.0).to_array()
}

/// An area environment's scenery light and fog (render/zone.wgsl lit_zone's area branch: ambient, the two lights,
/// fog colour and range); the rest of Atmos (sky, reach, characters) stays the zone's and is not read for areas.
fn area_atmos(l: &dat::weather::Lighting) -> Atmos {
    Atmos {
        fog: l.fog.to_array(),
        fog_range: [l.fog_start, l.fog_end],
        ambient: ambient_rs(l.ambient),
        lights: [((-l.two[0]).to_array(), l.two[1].to_array()), ((-l.two[2]).to_array(), l.two[3].to_array())],
        ..Atmos::default()
    }
}

const LOADING: [f32; 3] = [0.08, 0.08, 0.12];
/// Characters further than this are not posed or drawn.
const CHAR_FAR: f32 = 80.0;
/// The most other characters drawn (debug menu "Characters drawn"; 0 = all): the nearest in view, our target and
/// battle target always. Their motions run whether drawn or not. Characters cost ~0.5-0.8 ms each on the console
/// (Norg, 20 drawn: 13.4 ms, run 086); the XI on Anything 3DS client draws the 60 nearest, as retail leaves out
/// some of a crowd.
pub static CHAR_CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(30);
/// Point lights (lamps) on scenery and characters; off only to measure their cost (script `test.set("lamps", "off")`).
pub static LAMPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// The cap's choices, cycled by the menu row (0 = all).
pub const CHAR_CAPS: [usize; 5] = [0, 40, 30, 20, 15];

/// How often a character drawn at distance `d` is posed again (frames): every frame near, every 2nd beyond
/// POSE_MID, every 3rd beyond POSE_FAR (anyone engaged and our targets: every frame, draw_actors). The budget
/// pass: posing was the biggest part of the characters' cost in crowds (console runs 035-041: up to 3.2 ms of ~6;
/// run 045 with 073's 12 / 25: 1.6). The motion still advances every frame and the body still moves and turns
/// every frame; only the limbs update less often. User, run 046 (073): a Damselfly's wings beat near the frame
/// rate, so posing every 2nd / 3rd frame slowed the flutter (aliasing: expected, an observation); 12 yalms was too close for players
/// fighting near us: then 25 / 40 (see POSE_MID).
fn pose_every(d: f32) -> u32 {
    if d < POSE_MID {
        1
    } else if d < POSE_FAR {
        2
    } else {
        3
    }
}
/// 12 again since build 143 (25 from 074 to 142): anyone engaged and our targets are posed every frame at any
/// distance (074 added that with the 25 / 40), which covers the fighting players of run 046; the XI on Anything 3DS
/// client poses past 10 every second frame. Norg's 16 characters: posing ~4 ms on the console (run 091).
const POSE_MID: f32 = 12.0;
const POSE_FAR: f32 = 40.0;
/// A remote actor this far from where it is drawn jumps there.
const SNAP: f32 = 20.0;
const WHITE: [u8; 4] = [255, 255, 255, 255];
/// Name plates show this close.
const PLATE_FAR: f32 = 25.0;
/// A name plate's line of sight is cast again every this many frames (draw_hud).
const PLATE_RECHECK: u32 = 4;
/// First person's focal length (client/camera.rs FIRST_FOCAL, retail's 280).
const FIRST_FOCAL: f32 = 280.0;
/// The zone's name in large letters for this long after a zone-in.
const BANNER: Duration = Duration::from_secs(5);
/// No zone-in this long after logging in or zoning: give up.
const ZONE_IN_WAIT: Duration = Duration::from_secs(90);
/// Targets are picked this close to us, and dropped past the second distance.
const TARGET_FAR: f32 = 30.0;
const TARGET_DROP: f32 = 50.0;
const NPC_GREEN: [u8; 4] = [150, 240, 150, 255];

/// Job abbreviations by job id (the 0x061 main / sub job).
use crate::client::items::JOBS;

/// How long after the first frame in the world autotest.lua starts (World::run_script).
const AUTO_LUA_DELAY: Duration = Duration::from_secs(5);
/// What a script sends the server, one at a time SEND_GAP apart: a typed line, or a test spot (its `!pos`).
enum ScriptSend {
    Line(String),
    Spot(usize),
}

/// The least time between a script's typed lines (World.script_sends).
const SEND_GAP: Duration = Duration::from_millis(1000);

#[path = "bazaar.rs"]
mod bazaar;
#[path = "guild.rs"]
mod guild;
#[path = "itemsort.rs"]
mod itemsort;
#[path = "journal.rs"]
mod journal;
#[path = "linkshell.rs"]
mod linkshell;
#[path = "map.rs"]
mod map;
#[path = "moneyctr.rs"]
mod moneyctr;
/// The game side of the Lua API (vita/script.rs runs the scripts).
#[path = "script_api.rs"]
mod script_api;
#[path = "search.rs"]
mod search;
#[path = "shop.rs"]
mod shop;
#[path = "synth.rs"]
mod synth;
#[path = "trade.rs"]
mod trade;

/// A look, loaded: what posing needs, its GPU side, and its region chunks by motion name.
struct Model {
    ch: Character,
    gpu: ActorGpu,
    /// Stub models (a few millimetres tall) stay hidden, as the desktop's Actor::shown.
    shown: bool,
    /// The idle pose's top (y is down: negative), model units.
    top: f32,
    skirtless: bool,
    chunks: RefCell<HashMap<String, Rc<Vec<usize>>>>,
}

impl Model {
    /// FUN_100cb500's region chunks of a motion: the first chunk per region 0..6 named with its 3 letters (the skirt
    /// region 2 left out of a skirtless look), indices into the animations.
    fn find(&self, name: &str) -> Vec<usize> {
        let prefix = name.get(..3).unwrap_or(name).as_bytes();
        let mut regions = [false; 7];
        let mut out = Vec::new();
        for (i, a) in self.ch.animations.iter().enumerate() {
            let n = a.name.trim_end().as_bytes();
            if n.len() == 4 && n.starts_with(prefix) && (b'0'..=b'6').contains(&n[3]) {
                let r = (n[3] - b'0') as usize;
                if !regions[r] && !(r == 2 && self.skirtless) {
                    regions[r] = true;
                    out.push(i);
                }
            }
        }
        out
    }

    /// The chunks for a motion, falling back to the stand motion, then `idl`, then `chi` (IDLE_STAND_INS).
    fn chunks(&self, name: &str) -> Rc<Vec<usize>> {
        if let Some(v) = self.chunks.borrow().get(name) {
            return v.clone();
        }
        let v = Rc::new(
            [name, self.ch.motions.idle, "idl", "chi"]
                .iter()
                .map(|n| self.find(n))
                .find(|v| !v.is_empty())
                .unwrap_or_default(),
        );
        self.chunks.borrow_mut().insert(name.to_string(), v.clone());
        v
    }

    /// A motion's chunks with a motion set on top (actmotion.rs find: the set first, a region it fills is not taken
    /// from the model), falling back as `chunks` does.
    fn chunks_with<'m>(&'m self, set: Option<&'m MotionSet>, name: &str) -> Vec<&'m Animation> {
        let Some(set) = set else {
            return self.chunks(name).iter().map(|&i| &self.ch.animations[i]).collect();
        };
        for n in [name, self.ch.motions.idle, "idl", "chi"] {
            let prefix = n.get(..3).unwrap_or(n).as_bytes();
            let mut regions = [false; 7];
            let mut out = Vec::new();
            for anims in [&set.animations, &self.ch.animations] {
                for a in anims.iter() {
                    let b = a.name.trim_end().as_bytes();
                    if b.len() == 4 && b.starts_with(prefix) && (b'0'..=b'6').contains(&b[3]) {
                        let r = (b[3] - b'0') as usize;
                        if !regions[r] && !(r == 2 && self.skirtless) {
                            regions[r] = true;
                            out.push(a);
                        }
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        Vec::new()
    }

    /// Its type-0x07 schedulers, the set's first (actmotion.rs scheduler_names).
    fn schedulers<'m>(&'m self, set: Option<&'m MotionSet>) -> impl Iterator<Item = &'m (String, Vec<u8>)> {
        set.into_iter().flat_map(|s| s.schedulers.iter()).chain(self.ch.schedulers.iter())
    }
}

/// Motion files on top of a model (actmotion.rs, the battle kind): a PC's weapon battle set
/// (dat::motionfile::battle_files), asked for while it is engaged.
struct MotionSet {
    animations: Vec<Animation>,
    schedulers: Vec<(String, Vec<u8>)>,
}

/// The battle set's files of a PC look (none for a monster or NPC model, which carry their own).
fn battle_files(m: &Model) -> Vec<u32> {
    m.ch.pc.as_ref().map(dat::motionfile::battle_files).unwrap_or_default()
}

enum SetSlot {
    Loading,
    Ready(Rc<MotionSet>),
    Failed,
}

enum Slot {
    Loading,
    Ready(Rc<Model>),
    Failed,
}

/// What the loader makes.
enum Job {
    Look(NpcLook),
    /// A rider (status 5 / 0x55): the look with its riding motions (client/ride.rs motion_files, variant 0, 3 in
    /// the [S] zones, 5 on a mount) ahead of its own, and the riding names of the mount's variant digit
    /// (ride.rs names: chi / wlk / run for 0).
    Ride(NpcLook, u32, u8),
    /// A self-contained riding animal's model file: the rental chocobo (39275, 39276 in the [S] zones), a mount.
    File(u32),
    /// Motion files only (a MotionSet): a PC's battle set.
    Motions(Vec<u32>),
}

/// client/ride.rs FILES / SKIRT: the riding motion files by race (+ the variant), and the skirt's.
const RIDE_FILES: [u32; 9] = [38603, 38603, 38699, 38795, 38891, 38987, 38987, 39083, 39179];
const RIDE_SKIRT: [u32; 18] = [
    38635, 38667, 38635, 38667, 38731, 38763, 38827, 38859, 38923, 38955, 39019, 39051, 39019, 39051, 39115, 39147,
    39211, 39243,
];

/// The longest a rider waits hidden for its mount and riding look (ticks; retail: 150 updates).
const MOUNT_WAIT: f32 = 900.0;

/// client/ride.rs names (FUN_100c8bb0 / FUN_100c83c0): stand chi, walk wlk, run run while riding; a mount's
/// variant digit replaces the first letter ("6hi", "6un").
fn ride_names(k: u8) -> crate::motion::MotionNames {
    const N: [[&str; 3]; 10] = [
        ["chi", "wlk", "run"],
        ["1hi", "1lk", "1un"],
        ["2hi", "2lk", "2un"],
        ["3hi", "3lk", "3un"],
        ["4hi", "4lk", "4un"],
        ["5hi", "5lk", "5un"],
        ["6hi", "6lk", "6un"],
        ["7hi", "7lk", "7un"],
        ["8hi", "8lk", "8un"],
        ["9hi", "9lk", "9un"],
    ];
    let [idle, walk, run] = N[if k > 9 { 0 } else { k as usize }];
    crate::motion::MotionNames { idle, battle: idle, walk, run }
}

/// A riding animal's scale (client/ride.rs, FUN_100cf210): its size info[10 + the rider's info[13]] / 100 x the
/// rider's scale.
fn animal_scale(animal: &Model, rider: &Model, graph_size: u8) -> f32 {
    let big = if rider.ch.size_info[3] <= 3 { rider.ch.size_info[3] } else { 0 };
    animal.ch.scale(big) * rider.ch.scale(graph_size)
}

/// FUN_100c9330 on a mount: the rider drawn at `pos` + (the mount's saddle point 0x2f + race (0x30 for race 0) -
/// the rider's point 0x6b), each from its last pose in world axes (client/ride.rs points), facing `face` + the
/// mount's yaw for the race (FUN_100222b0). A chocobo (no mount info): as it is.
fn seat(animal: &Model, a_anim: &Anim, rider: &Model, r_anim: &Anim, pos: Vec3, face: f32, gs: u8) -> (Vec3, f32) {
    let Some(mi) = animal.ch.mount else { return (pos, face) };
    let race = rider.ch.pc.as_ref().map_or(0, |p| p.race);
    let r_face = face + mi.yaw(race);
    let point = |m: &Model, anim: &Anim, k: usize, f: f32, s: f32| {
        let &(bone, off) = m.ch.skeleton.points.get(k)?;
        let p = anim.posed.get(bone as usize)?.at(off);
        Some(actor_matrix(Vec3::ZERO, f, s).transform_point3(p))
    };
    let saddle = point(animal, a_anim, 0x2f + race.max(1) as usize, face, animal_scale(animal, rider, gs));
    let at = point(rider, r_anim, 0x6b, r_face, rider.ch.scale(gs));
    match (saddle, at) {
        (Some(s), Some(a)) => (pos + s - a, r_face),
        _ => (pos, r_face),
    }
}

/// The [S] zones (client/ride.rs past).
fn past(zone: u16) -> bool {
    matches!(zone, 80..=99 | 136 | 137)
}

fn load_job(index: &DatIndex, job: &Job) -> Result<Character> {
    match job {
        Job::Motions(_) => anyhow::bail!("a motion set is not a character"),
        Job::Look(look) => dat::npc::load_npc(index, look),
        // Riding animals only: client/ride.rs gives the animal names(0) (chi / wlk / run).
        Job::File(id) => dat::npc::load_file_model(index, *id).map(|mut ch| {
            ch.motions = ride_names(0);
            ch
        }),
        Job::Ride(look, v, k) => {
            let mut ch = dat::npc::load_npc(index, look)?;
            let pc = ch.pc.clone().context("a rider without a PC skeleton")?;
            let race = (pc.race as usize).min(8);
            let mut files = vec![RIDE_FILES[race] + v];
            if pc.skirt > 0 {
                files.push(RIDE_SKIRT[race * 2 + if pc.skirt == 1 { 0 } else { 1 }] + v);
            }
            // Ahead of the look's own: "run" is in both, and the first of a name wins (Model::find).
            let mut riding = Vec::new();
            for id in files {
                let f = index.read(id).with_context(|| format!("riding motions, file {id}"))?;
                riding.extend(dat::character::load_file(&f)?.animations);
            }
            ch.animations.splice(0..0, riding);
            ch.motions = ride_names(*k);
            Ok(ch)
        }
    }
}

/// The loader thread: looks in, characters (with their skinned vertices built) out.
struct Loader {
    tx: Sender<(String, Job)>,
    rx: Receiver<(String, Result<Character>)>,
    sets: Receiver<(String, Result<MotionSet>)>,
}

fn load_set(index: &DatIndex, ids: &[u32]) -> Result<MotionSet> {
    let mut set = MotionSet { animations: Vec::new(), schedulers: Vec::new() };
    for &id in ids {
        let f = dat::motionfile::MotionFile::load(index, id).with_context(|| format!("motion file {id}"))?;
        set.animations.extend(f.animations);
        set.schedulers.extend(f.schedulers);
    }
    Ok(set)
}

/// The main loop's step (watchdog): set as each part of a frame starts; FRAMES counts finished frames.
static PHASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const PHASES: [&str; 11] = [
    "starting",
    "network events",
    "update and input",
    "effects tick",
    "effects element update",
    "weather / near layer",
    "scenery draw",
    "characters",
    "effects draw",
    "HUD",
    "frame end (swap)",
];
fn phase(p: usize) {
    PHASE.store(p, std::sync::atomic::Ordering::Relaxed);
}

/// A thread (cores 1-2) that logs where the main thread is when it has not finished a frame for 3 s, again at 10 and
/// 30 s (console run 093: build 146 froze a few frames after zone-in with nothing in the log to say where). Zone
/// loads take that long too: those name "network events".
fn spawn_watchdog() {
    let _ = std::thread::Builder::new().name("watchdog".into()).stack_size(32 << 10).spawn(|| {
        super::sys::pin("watchdog", 0b110);
        let (mut last, mut since, mut told) = (u32::MAX, Instant::now(), 0usize);
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let f = FRAMES.load(std::sync::atomic::Ordering::Relaxed);
            if f != last {
                (last, since, told) = (f, Instant::now(), 0);
                continue;
            }
            let secs = since.elapsed().as_secs();
            let marks = [3u64, 10, 30];
            if told < marks.len() && secs >= marks[told] {
                told += 1;
                let p = PHASES.get(PHASE.load(std::sync::atomic::Ordering::Relaxed)).copied().unwrap_or("?");
                log::warn!("watchdog: no frame finished for {secs} s (frame {f}); the main thread is in: {p}");
            }
        }
    });
}

/// A thread that drops what it is sent (cores 1-2): big frees off the main thread.
fn spawn_trash() -> Sender<Box<dyn Send>> {
    let (tx, rx) = channel::<Box<dyn Send>>();
    let _ = std::thread::Builder::new().name("trash".into()).stack_size(64 << 10).spawn(move || {
        super::sys::pin("trash", 0b110);
        for thing in rx {
            drop(thing);
        }
    });
    tx
}

/// How long a finish waits for its effect file before its motion is dropped.
const FX_WAIT_MAX: Duration = Duration::from_millis(1500);

/// The "fx-plans" thread (cores 1-2): reads and parses a finish's effect file (fx_plan) off the main thread
/// (console run 087: Provoke's file read on the main thread came with a 2.6 s freeze). Answers (file, plan, ms).
fn spawn_fx_plans(index: Arc<DatIndex>) -> (Sender<u32>, Receiver<(u32, Option<FxPlan>, f32)>) {
    let (tx, jobs) = channel::<u32>();
    let (done, rx) = channel();
    let _ = std::thread::Builder::new().name("fx-plans".into()).stack_size(256 << 10).spawn(move || {
        super::sys::pin("fx-plans", 0b110);
        for file in jobs {
            let t = Instant::now();
            let plan = fx_plan(&index, file);
            if done.send((file, plan, t.elapsed().as_secs_f32() * 1000.0)).is_err() {
                break;
            }
        }
    });
    (tx, rx)
}

/// The "item-recs" thread (cores 1-2): reads item records off the main thread as the inventory arrives, so the
/// menus find them cached (each first read opens the item file: console run 088's 88-444 ms Equipment-menu hitches
/// were the menu's first reads of every bag item on the main thread). Answers (id, record).
fn spawn_item_recs(names: Option<Arc<dat::names::Names>>) -> (Sender<u16>, Receiver<(u16, Option<dat::items::Item>)>) {
    let (tx, jobs) = channel::<u16>();
    let (done, rx) = channel();
    let _ = std::thread::Builder::new().name("item-recs".into()).stack_size(256 << 10).spawn(move || {
        super::sys::pin("item-recs", 0b110);
        let Some(names) = names else { return };
        for id in jobs {
            if done.send((id, names.items.peek(id as u32))).is_err() {
                break;
            }
        }
    });
    (tx, rx)
}

/// An actor's plate inputs (client/mod.rs entity_plate).
fn actor_plate(id: u32, a: &Actor) -> crate::client::plate::Plate {
    crate::client::plate::Plate {
        pc: id >> 24 == 0,
        npc: id >> 24 == 1,
        marks: a.marks,
        extra: a.plate_extra,
        monstrosity: a.monstrosity,
        sync: a.sync,
        mon_stat: a.sub[0],
    }
}

/// A name plate centred on `cx` with its text's top at `top`: the icon bytes before the name (client/plate.rs prefix)
/// and the job master stars above it, laid out as render/screens.rs push_name_plate / push_plate_stars at scale 1
/// (FUN_10086210 / FUN_10086900): a glyph 15 x 15 (corner extent - 1), badges after the first at 0.8 overlapping it,
/// a rank's stars at half size; icons in 0x80808080 or the linkshell's colour (the pearl). Without the glyphs (not
/// read yet) the name alone.
#[allow(clippy::too_many_arguments)]
fn draw_plate(
    hud: &mut Hud,
    glyph_at: &[Option<i16>; 36],
    font: &[[f32; 5]],
    p: &crate::client::plate::Plate,
    name: &str,
    cx: f32,
    top: f32,
    color: [u8; 4],
) {
    enum G {
        Space,
        Icon(u8),
    }
    let (prefix, icon) = crate::client::plate::prefix(p);
    let slot = |c: u8| (0x8e..=0xb1).contains(&c).then(|| (c - 0x8e) as usize);
    let mut glyphs = Vec::new();
    for &c in &prefix {
        match c {
            0xc8..=0xcd => {
                glyphs.push(G::Icon(0xa9));
                glyphs.extend((0..(c - 0xc8) % 3).map(|_| G::Icon(0xaa)));
            }
            0xac => glyphs.extend([G::Icon(0xac), G::Icon(0xad)]),
            0x8e..=0xb1 => glyphs.push(G::Icon(c)),
            b' ' => glyphs.push(G::Space),
            _ => {}
        }
    }
    if glyphs.iter().any(|g| matches!(g, G::Icon(c) if slot(*c).is_none_or(|s| glyph_at[s].is_none()))) {
        glyphs.clear();
    }
    const GW: f32 = 15.0 * PLATE_SCALE;
    let space = hud.say_width(" ");
    let mut total = 0.0f32;
    let mut sizes = Vec::with_capacity(glyphs.len());
    for (i, g) in glyphs.iter().enumerate() {
        sizes.push(match *g {
            G::Space => {
                total += space;
                [space, 0.0]
            }
            G::Icon(0xad) => [GW, GW],
            G::Icon(_) if i == 0 => {
                total += GW;
                [GW, GW]
            }
            G::Icon(0x8e..=0xa8) => {
                total += (GW / 2.0).trunc();
                [(GW * 0.8).trunc(), (GW * 0.8).trunc()]
            }
            G::Icon(0xaa) => {
                let s = [(GW / 2.0).trunc(), (GW / 2.0).trunc()];
                total = (total + s[0] / 2.0).trunc();
                s
            }
            G::Icon(_) => {
                total += GW;
                [GW, GW]
            }
        });
    }
    // The name in fontshp's letters (each advancing its full width), else the chat font until they are read.
    let letters = if font.len() == LETTERS { plate_letters(&dat::font::encode_sjis(name)) } else { Vec::new() };
    let name_w = if font.len() == LETTERS {
        letters.iter().map(|&k| font[k][0] * PLATE_SCALE).sum()
    } else {
        hud.say_width(name)
    };
    total += name_w;
    let x0 = (cx - total / 2.0).round();
    let ps2 = |v: u32| ((v & 0xff) * 2).min(255) as u8;
    let tint = [ps2(icon >> 16), ps2(icon >> 8), ps2(icon), 255];
    let mut pen = 0.0f32;
    for (i, (g, [w, h])) in glyphs.iter().zip(sizes).enumerate() {
        match *g {
            G::Space => pen += w,
            G::Icon(c) => {
                let Some(s) = slot(c) else { continue };
                let off = glyph_at[s].unwrap_or(0) as f32 * PLATE_SCALE;
                let (k, dx, dy, adv) = match c {
                    0xad => (0.5, -2.0 - w, -2.0, 0.0),
                    _ if i == 0 => (1.0, 0.0, 0.0, w),
                    0x8e..=0xa8 => (0.8, -(w / 2.0), h / 2.0, w * 0.625),
                    0xaa => (1.0, -w, h, w / 2.0),
                    _ => (1.0, 0.0, 0.0, w),
                };
                hud.glyph(s, x0 + pen + dx, top + off + dy, w * k + 1.0, h * k + 1.0, tint);
                pen += adv;
            }
        }
    }
    if font.len() == LETTERS {
        for &k in &letters {
            let [adv, w, h, ox, oy] = font[k];
            let s = PLATE_SCALE;
            hud.glyph_part(LETTER_SLOT + k, x0 + pen + ox * s, top + oy * s, w * s, h * s, w, h, color);
            pen += adv * s;
        }
    } else {
        hud.say(name, x0 + pen, top, color);
    }
    if crate::client::plate::stars(p)
        && let Some(s) = slot(0xad).filter(|&s| glyph_at[s].is_some())
    {
        let k = PLATE_SCALE;
        let (x, y) = (cx.round(), top - 16.0 * k);
        for (l, t, r, b) in [(-14.5, 5.0, -7.5, 12.0), (-7.5, -2.0, 7.5, 13.0), (7.5, 5.0, 14.5, 12.0)] {
            hud.glyph(s, x + l * k, y + t * k, (r - l) * k, (b - t) * k, [255; 4]);
        }
    }
}

/// /bell's notes (client/textcmd.rs BELL, table 0x1032ca18): the param.
const BELL: [(&str, u16); 51] = [
    ("c3", 19),
    ("c3+", 26),
    ("d3-", 26),
    ("d3", 20),
    ("d3+", 27),
    ("e3-", 27),
    ("e3", 21),
    ("f3-", 21),
    ("f3", 22),
    ("e3+", 22),
    ("f3+", 28),
    ("g3-", 28),
    ("g3", 23),
    ("g3+", 29),
    ("a3-", 29),
    ("a3", 24),
    ("a3+", 30),
    ("b3-", 30),
    ("b3", 25),
    ("c4-", 25),
    ("b3+", 6),
    ("c4", 6),
    ("c4+", 14),
    ("d4-", 14),
    ("d4", 7),
    ("d4+", 15),
    ("e4-", 15),
    ("e4", 8),
    ("f4-", 8),
    ("e4+", 9),
    ("f4", 9),
    ("f4+", 16),
    ("g4-", 16),
    ("g4", 10),
    ("g4+", 17),
    ("a4-", 17),
    ("a4", 11),
    ("a4+", 18),
    ("b4-", 18),
    ("b4", 12),
    ("c5-", 12),
    ("b4+", 13),
    ("c5", 13),
    ("1", 6),
    ("2", 7),
    ("3", 8),
    ("4", 9),
    ("5", 10),
    ("6", 11),
    ("7", 12),
    ("8", 13),
];

/// How long a file's action waits for its effect to print its lines (fx_unprinted) before they print anyway.
const FX_PRINT_WAIT: Duration = Duration::from_secs(10);

/// What spawn_plate_glyphs sends: the plate glyphs, and the damage number sheet (w, h, RGBA, glyph table).
type PlateGlyphs =
    (Vec<(u8, i16, Vec<u8>)>, Option<(u32, u32, Vec<u8>, [[f32; 4]; 22])>, Vec<PlateLetter>, Option<[u8; 4]>);

/// A name plate letter ("font    fontshp" sprite k = byte - 0x20, screens::push_name_plate): k, its advance (the first
/// cell's corner extent - 1), its image's size and offset (the sprite's top-left corner), the image in a PLATE_GLYPH
/// square (RGBA).
type PlateLetter = (usize, [f32; 5], Vec<u8>);

/// Name plates drawn 1.2 x the game's glyph size (user, after build 362: a bit bigger on the Vita's screen).
const PLATE_SCALE: f32 = 1.2;

/// The plate letters' glyph slots start after the icons' 36.
const LETTER_SLOT: usize = 36;
/// fontshp's letters: bytes 0x20..0xac (screens::shape_glyphs), sprites 0..0x8c.
const LETTERS: usize = 0x8c;

/// screens::shape_glyphs: a name's bytes as fontshp sprites (0x85 0xda / 0x85 0xc8 the two two-byte ones).
fn plate_letters(s: &[u8]) -> Vec<usize> {
    let mut out = Vec::with_capacity(s.len());
    for (i, &c) in s.iter().enumerate() {
        let prev = if i > 0 { s[i - 1] } else { 0 };
        out.push(match (prev, c) {
            (_, 0x85) => continue,
            (0x85, 0xda) => 95,
            (0x85, 0xc8) => 96,
            _ if (0x20..0x20 + LETTERS as u8).contains(&c) => (c - 0x20) as usize,
            _ => continue,
        });
    }
    out
}

/// The name plate glyphs (client/plate.rs bytes 0x8e..0xb1: "font    fontshp" sprite byte - 0x20, 16 x 16 cells of
/// "menu    ustatshd", as screens::push_name_plate draws them) read from the lobby UI file and its companions on a
/// short-lived thread: (byte, the cell's top corner y, PLATE_GLYPH square RGBA). The files' images are dropped there.
/// The damage numbers' sheet ("menu    dmgnum": its texture and glyph table) comes with them.
fn spawn_plate_glyphs(index: Arc<DatIndex>) -> Receiver<PlateGlyphs> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("plate-glyphs".into()).stack_size(256 << 10).spawn(move || {
        super::sys::pin("plate-glyphs", 0b110);
        let t = Instant::now();
        let parse = |id: u32| index.read(id).ok().and_then(|f| dat::ui::UiFile::parse(&f).ok());
        let Some(mut ui) = parse(dat::ui::LOBBY_US) else {
            log::warn!("name plate glyphs: the lobby UI file did not load");
            return;
        };
        for &c in dat::ui::companions(dat::ui::LOBBY_US) {
            if let Some(f) = parse(c) {
                ui.absorb(f, true);
            }
        }
        const LIB: &str = "font    fontshp";
        let g = crate::render::hud::PLATE_GLYPH;
        let mut out = Vec::new();
        for b in 0x8eu8..=0xb1 {
            let k = b as usize - 0x20;
            let top = ui.lib(LIB).and_then(|l| l.sprites.get(k)).and_then(|s| s.cells.first()).map(|c| c.corners[0][1]);
            let (Some(top), Some((w, h, px))) = (top, ui.sprite_rgba(LIB, k)) else { continue };
            // 16 x 16 as drawn (0xac's second cell makes it 17: its top-left 16 kept).
            let mut cell = vec![0u8; g * g * 4];
            for y in 0..g.min(h as usize) {
                for x in 0..g.min(w as usize) {
                    let (s, d) = ((y * w as usize + x) * 4, (y * g + x) * 4);
                    cell[d..d + 4].copy_from_slice(&px[s..s + 4]);
                }
            }
            out.push((b, top, cell));
        }
        // The letters (user: retail and the desktop draw plates in fontshp, not the chat font).
        let mut letters: Vec<PlateLetter> = Vec::new();
        let mut biggest = (0u32, 0u32);
        for k in 0..LETTERS {
            let Some(sp) = ui.lib(LIB).and_then(|l| l.sprites.get(k)) else { continue };
            let Some(c) = sp.cells.first() else { continue };
            let adv = (c.corners[1][0] - c.corners[0][0] - 1) as f32;
            let off = sp
                .cells
                .iter()
                .flat_map(|c| c.corners)
                .fold([f32::MAX; 2], |m, p| [m[0].min(p[0] as f32), m[1].min(p[1] as f32)]);
            let Some((w, h, px)) = ui.sprite_rgba(LIB, k) else { continue };
            biggest = (biggest.0.max(w), biggest.1.max(h));
            let (cw, ch) = ((w as usize).min(g), (h as usize).min(g));
            let mut cell = vec![0u8; g * g * 4];
            for y in 0..ch {
                for x in 0..cw {
                    let (s, d) = ((y * w as usize + x) * 4, (y * g + x) * 4);
                    cell[d..d + 4].copy_from_slice(&px[s..s + 4]);
                }
            }
            letters.push((k, [adv, cw as f32, ch as f32, off[0], off[1]], cell));
        }
        log::info!("name plate letters: {} (largest image {} x {})", letters.len(), biggest.0, biggest.1);
        // render/effects.rs dmgnum_glyphs (FUN_10120730): sprites 0..10's UV rects and sizes.
        let dmg = ui.lib("menu    dmgnum").and_then(|lib| {
            let tex = lib.sprites.first()?.cells.first()?.texture.as_str();
            let img = ui.images.get(tex)?;
            let (tw, th) = (img.width as f32, img.height as f32);
            let mut g = [[0.0f32; 4]; 22];
            for k in 0..11 {
                let Some(c) = lib.sprites.get(k).and_then(|s| s.cells.first()) else { continue };
                let (u, v) = (c.uv[0] as f32, c.uv[1] as f32);
                g[2 * k] = [u / tw, v / th, (u + c.size[0] as f32) / tw, (v + c.size[1] as f32) / th];
                g[2 * k + 1] = [
                    (c.corners[1][0] - c.corners[0][0] - 1) as f32,
                    (c.corners[2][1] - c.corners[0][1] - 1) as f32,
                    0.0,
                    0.0,
                ];
            }
            Some((img.width, img.height, img.rgba.clone(), g))
        });
        log::info!(
            "name plate glyphs: {} read in {:.0?}; damage number sheet {}",
            out.len(),
            t.elapsed(),
            dmg.as_ref().map_or("missing".to_string(), |d| format!("{} x {}", d.0, d.1))
        );
        // "menu    ncol" 9 (screens::sprite_tint): the dead's plate colour (client/mod.rs name_colour, status 2 / 3),
        // as shown: channel x 2 (the tint's x / 128 over the glyph's, PS2 doubled).
        let dead = ui.lib("menu    ncol").and_then(|l| l.sprites.get(9)).and_then(|s| s.cells.first()).map(|c| {
            let [r, g, b, _] = c.colors[0];
            [r, g, b].map(|v| (v as u32 * 2).min(255) as u8)
        });
        log::info!("dead plate colour (ncol 9): {dead:?}");
        let _ = tx.send((out, dmg, letters, dead.map(|[r, g, b]| [r, g, b, 255])));
    });
    rx
}

/// An effect file's motions on the caster: its `main` scheduler's op 0x05 motions, op 0x03 calls into the file's
/// own schedulers followed (they keep the actors: fx tasks op 0x03); calls the file doesn't have (`stnm`, `mdam`,
/// `proc`: the hit and its lines) and ops on actor 2 (0x09) are left out. Its own motion chunks come too (parsed
/// once per file, kept for the run), and the op 0x3c calls (fx tasks: the caster's own scheduler, call-and-wait; a
/// spell's `shwh` / `shbk`, whose `sswh`... play the release `mw1?` and the recovery `mw2?`) with their ticks.
fn fx_plan(index: &DatIndex, file: u32) -> Option<FxPlan> {
    let data = index.read(file).ok()?;
    let chunks = dat::chunks(&data).ok()?;
    let fx: &'static [Animation] = Box::leak(
        chunks
            .iter()
            .filter(|c| c.kind == dat::generator::kind::MOTION)
            .filter_map(|c| dat::character::parse_animation(c.name(), c.data).ok())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let find =
        |n: &str| chunks.iter().find(|c| c.kind == dat::generator::kind::SCHEDULER && c.name() == n).map(|c| c.data);
    let mut motions: Vec<dat::sched::Motion> = Vec::new();
    let mut calls: Vec<(String, u32)> = Vec::new();
    let mut todo = vec![("main".to_string(), 0u32, 0)];
    while let Some((n, at, depth)) = todo.pop() {
        let Some(d) = find(&n) else { continue };
        let mut t = 0u32;
        for op in dat::sched::ops(d) {
            if let (0x3c, Some(call)) = (op.code, op.name()) {
                calls.push((call.to_string(), at + t));
            }
            t += op.wait as u32;
        }
        motions.extend(dat::sched::plan(d, &[]).motions.into_iter().map(|x| dat::sched::Motion { at: x.at + at, ..x }));
        if depth < 3 {
            let mut t = 0u32;
            for op in dat::sched::ops(d) {
                if let (0x03, Some(call)) = (op.code, op.name()) {
                    todo.push((call.to_string(), at + t, depth + 1));
                }
                t += op.wait as u32;
            }
        }
    }
    motions.sort_by_key(|x| x.at);
    (!motions.is_empty() || !calls.is_empty()).then_some(FxPlan { fx, motions, calls })
}

fn spawn_loader(index: Arc<DatIndex>) -> Loader {
    let (tx, jobs) = channel::<(String, Job)>();
    let (done, rx) = channel();
    let (sets_done, sets) = channel();
    std::thread::Builder::new()
        .name("loader".into())
        .stack_size(1 << 20)
        .spawn(move || {
            // Off the main thread's core (core 0): sys::pin.
            super::sys::pin("loader", 0b110);
            for (key, look) in jobs {
                let t = Instant::now();
                if let Job::Motions(ids) = &look {
                    let r = load_set(&index, ids);
                    if let Err(e) = &r {
                        log::warn!("motions {key}: {e:#}");
                    }
                    if sets_done.send((key, r)).is_err() {
                        break;
                    }
                    continue;
                }
                let r = load_job(&index, &look).map(|mut ch| {
                    // A part file that failed is only noted in the character's log ("{part} {id}: {error}"), and the
                    // look loads without it: a missing DAT drew a character as its wand alone (runs 001-004).
                    let fine = |l: &str| {
                        l.contains(" mesh copies, ")
                            || l.ends_with(" animations")
                            || l.starts_with("skeleton ")
                            || l.starts_with("attach points")
                    };
                    for line in ch.log.iter().filter(|l| !fine(l)) {
                        log::warn!("look {key}: {line}");
                    }
                    ch.skin = Some(Arc::new(SkinMesh::build(&ch)));
                    ch
                });
                if let Err(e) = &r {
                    log::warn!("look {key}: {e:#}");
                } else if t.elapsed() > Duration::from_millis(500) {
                    log::info!("look {key}: loaded in {:.2?}", t.elapsed());
                }
                if done.send((key, r)).is_err() {
                    break;
                }
            }
        })
        .expect("spawning the loader thread");
    Loader { tx, rx, sets }
}

/// The motion an actor plays: its movement ratio, the motion and how far into it.
#[derive(Default)]
struct Anim {
    ratio: f32,
    name: &'static str,
    /// Frames played at speed 1 since the motion started.
    phase: f32,
    /// A motion played once over the status motion: a swing (combat.rs start_attack) or the fall (die).
    once: Option<Once>,
    /// The status last seen: a fall to 2 / 3 plays `ded` before the corpse loop.
    status: Option<u8>,
    /// The swing scheduler played last (combat.rs: not twice running when there is another).
    last_swing: String,
    /// The playing `once` is a swing (Anim::swing): leaving engaged waits for it (user: the sheathe cut the last
    /// attack short on a kill).
    swinging: Option<String>,
    /// A melee round of ours is still queued (World.rounds, set each frame): leaving engaged waits for it too.
    round_due: bool,
    /// One-shots waiting their turn after `once`: a dual wield draw / sheathe's second hand ("in 0" op 0x84).
    queue: VecDeque<Once>,
    /// The weapon is drawn (actmotion.rs `drawn`, from the draw's start to the sheathe's): a carry bone rides its
    /// grip once no draw motion still carries it (actmotion::draw_pins).
    drawn: bool,
    /// Engaged, the draw waiting for the battle set to load.
    draw_wait: bool,
    /// A hit reaction (combat.rs react_op / guard_op: `dfi?` / `dbi?`, `gdi?`, `pyi?`, moving `?m`), over the rest.
    react: Option<React>,
    /// The motion shown last frame (name, phase, looping, the ticks its end blends out over).
    shown: Option<(String, f32, bool, f32)>,
    /// The motion being blended away from, held where it was (FUN_100c6380's switch): (name, phase, looping, ticks
    /// left, ticks in all).
    from: Option<(String, f32, bool, f32, f32)>,
    /// The last pose computed and the model it was for (address): a far character reuses it between re-poses
    /// (draw_actors, pose_every).
    posed: Vec<crate::dat::character::BoneXf>,
    posed_for: usize,
    /// Schedulers to start through the effects for their sounds and particles (World::draw_actors hands them over;
    /// their motions are ours): the draw / sheathe (actmotion.rs fx_too), a model's `ntob` / `bton` and the death
    /// (combat.rs status_schedulers).
    fx: Vec<[u8; 4]>,
    /// Op 0xac's death pick (combat.rs death_scheduler: `dead`, `1ead`..`3ead`).
    death_pick: u8,
    /// The event scheduler playing (op 0x53 waits on it by name), and op 0x6b's standing motion.
    event: Option<String>,
    idle: Option<&'static str>,
}

/// One hit of a melee round: its record's (kind, animation) for the hand, its battle lines, and its target with the
/// record's outcome (0 hit, 1 miss, 2 guard, 3 parry, 4 block) for the target's reaction.
struct Hit {
    record: (u8, u16),
    lines: Vec<(u16, u32, u32, [i32; 5], Option<u8>)>,
    target: u32,
    miss: u8,
    /// The record's scale: hit distortion (bits 0..1, the reaction's strength) and knockback level (bits 2..4).
    scale: u8,
}

struct Once {
    name: String,
    phase: f32,
    /// Frames a tick of 30 (op_rate: the motion stretched over its op's length).
    rate: f32,
    kind: OnceKind,
    /// Ticks it blends in over and back out to what follows (op 0x05 u16 @0x18 / @0x1c; 0 = at once).
    blend: f32,
    out: f32,
    /// Held until this many ticks have passed, looping (a knockback's single-frame `bf0?` for its constant phase; a
    /// cast's pose until end_cast).
    hold: Option<f32>,
    ticks: f32,
    /// An effect file's own motion chunks, looked in before the model's (a TP move's motions: fx_plan).
    fx: Option<&'static [Animation]>,
    /// Kept on its last frame until something replaces it (a worm's `sp1?` sink: retail's op 0x05 motion stays until
    /// op 0x28 or another motion; it stays underground until `init` brings it up).
    stay: bool,
}

impl Once {
    fn new(name: &str, rate: f32, kind: OnceKind) -> Self {
        let b = crate::motion::BLEND_TICKS;
        Once {
            name: name.into(),
            phase: 0.0,
            rate,
            kind,
            blend: b,
            out: b,
            hold: None,
            ticks: 0.0,
            fx: None,
            stay: false,
        }
    }

    /// One of a scheduler's motions, with its op's rate and blends.
    fn op(m: &Model, set: Option<&MotionSet>, x: &dat::sched::Motion, kind: OnceKind) -> Self {
        Once { blend: x.blend as f32, out: x.out as f32, ..Once::new(&x.name, op_rate(m, set, x), kind) }
    }
}

/// A reaction overlay (motionq's counted overlay as combat.rs react_op queues it): its pose blends in over
/// REACT_IN ticks to `peak`, plays REACT_COUNT times, then fades over REACT_FADE. The values are op 0x21's in every
/// `damg` scheduler checked (models 0x00c, 0x154, 0x1c0, 0x1e5, 0x1ee): amount 1, rate 1, count 2, blend-in 1, fade
/// 24. The reaction motions are single-frame poses.
struct React {
    name: String,
    peak: f32,
    ticks: f32,
}

const REACT_IN: f32 = 1.0;
const REACT_COUNT: f32 = 2.0;
const REACT_FADE: f32 = 24.0;

#[derive(Clone, Copy, PartialEq)]
enum OnceKind {
    Other,
    Draw,
    Sheathe,
    /// A cast's pose (`ma0`...): looped and held until the cast finishes or is interrupted (Anim::end_cast).
    Cast,
    /// An event's motion (ops 0x2c / 0x5b / 0x66, or an event scheduler's op 0x05): dropped at the event's end.
    Event,
    /// An emote's (s2c 0x05A, World::pump_emotes): its files stay the actor's motion set while one plays.
    Emote,
}

/// An event motion's loop (op 0x05 count 0): held until another motion, op 0x28 or the event's end replaces it.
const EVENT_LOOP: f32 = f32::MAX;

/// An event's idle motion name (op 0x6b) as Anim's `&'static str`: each distinct name kept once for the run.
fn event_name(s: &str) -> &'static str {
    use std::sync::{Mutex, OnceLock};
    static NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut names = NAMES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.get(s) {
        return n;
    }
    let n: &'static str = Box::leak(s.to_string().into_boxed_str());
    names.insert(n);
    n
}

/// A cast pose's longest hold, when no finish comes (combat.rs's 1800-tick action safety).
const CAST_SAFETY: f32 = 1800.0;

/// motionq::Queues::layers' order for the poser: a chunk's region is its name's last digit; regions 4 down to 0 each
/// open a group (a bone a higher region wrote is taken: a Damselfly's `idl1` keeps its wings from `idl0`), within one
/// the first chunk sets a bone and the later ones blend over by their weights; then the overlay regions 5 and 6, their
/// first chunk at full weight and the region blended over the body by its strongest weight (the `over` returned).
fn region_layers<'m>(anims: &[(&'m Animation, f32, f32)]) -> (Vec<crate::dat::character::PoseLayer<'m>>, [f32; 2]) {
    let region = |a: &Animation| {
        a.name.trim_end().as_bytes().get(3).filter(|b| b.is_ascii_digit()).map_or(0, |b| (b - b'0').min(6) as usize)
    };
    let mut layers = Vec::new();
    let mut over = [0.0f32; 2];
    for r in [4, 3, 2, 1, 0, 5, 6] {
        let group: Vec<_> = anims.iter().filter(|x| region(x.0) == r).collect();
        let top = group.iter().map(|x| x.2).fold(0.0f32, f32::max);
        if r > 4 {
            over[r - 5] = top;
        }
        let mut start = true;
        for (i, &&(anim, frame, weight)) in group.iter().enumerate() {
            let weight = if r > 4 { if i == 0 { 1.0 } else { weight / top.max(1e-4) } } else { weight };
            if weight < 1e-4 {
                continue;
            }
            layers.push(crate::dat::character::PoseLayer {
                anim,
                frame,
                weight,
                start,
                over: r.saturating_sub(4) as u8,
            });
            start = false;
        }
    }
    (layers, over)
}

/// A one-shot's own chunks: its motion's (no fallback to the stand pose).
fn own_chunks<'m>(m: &'m Model, set: Option<&'m MotionSet>, name: &str) -> Vec<&'m Animation> {
    let p = &name[..name.len().min(3)];
    m.chunks_with(set, name).into_iter().filter(|a| a.name.trim_end().starts_with(p)).collect()
}

/// An effect file's chunks for a motion name: the 3-character prefix and a region digit (as Model::chunks_with).
fn fx_chunks(fx: &'static [Animation], name: &str) -> Vec<&'static Animation> {
    let p = name.as_bytes().get(..3).unwrap_or(name.as_bytes());
    fx.iter()
        .filter(|a| {
            let b = a.name.trim_end().as_bytes();
            b.len() == 4 && b.starts_with(p) && (b'0'..=b'6').contains(&b[3])
        })
        .collect()
}

/// An effect file's part on the caster (fx_plan).
#[derive(Clone)]
struct FxPlan {
    fx: &'static [Animation],
    motions: Vec<dat::sched::Motion>,
    /// Op 0x3c: the caster's own schedulers, at their ticks.
    calls: Vec<(String, u32)>,
}

/// FUN_100a7380 (fx/tasks.rs effect_base, not built here): a finish's effect file by its category and animation.
/// Weapon skills (3, 0xe, 0xf) get the generic file; retail swaps in per-race files for PCs (not done).
fn effect_file(category: u8, anim: u32) -> Option<u32> {
    let base = match category {
        3 | 0xe | 0xf => 0xd48,
        4 | 8 => 0xaf0,
        5 | 9 if anim > 99 => 0xdca5,
        5 | 9 => 0x1330,
        6 | 10 => 0x113c,
        7 | 11 => match anim {
            0x800.. => 0x14b07,
            0x600.. => 0xe739,
            0x200.. => 0xc1ef,
            _ => 0xf3c,
        },
        0xd => 0xc0ef,
        _ => return None,
    };
    Some(base + anim)
}

/// A model's scheduler `name` as motions, following op 0x03 calls into its own schedulers (three deep), each motion
/// at its tick from the start.
fn sched_motions(m: &Model, set: Option<&MotionSet>, name: &str) -> Vec<dat::sched::Motion> {
    let find = |n: &str| m.schedulers(set).find(|(s, _)| s == n).map(|(_, d)| d.clone());
    let mut motions: Vec<dat::sched::Motion> = Vec::new();
    let mut todo = vec![(name.to_string(), 0u32, 0)];
    while let Some((n, at, depth)) = todo.pop() {
        let Some(data) = find(&n) else { continue };
        motions.extend(
            dat::sched::plan(&data, &[]).motions.into_iter().map(|x| dat::sched::Motion { at: x.at + at, ..x }),
        );
        if depth < 3 {
            let mut t = 0u32;
            for op in dat::sched::ops(&data) {
                if let (0x03, Some(call)) = (op.code, op.name()) {
                    todo.push((call.to_string(), at + t, depth + 1));
                }
                t += op.wait as u32;
            }
        }
    }
    motions.sort_by_key(|x| x.at);
    motions
}

/// The chunks of a one-shot at its phase, None once past their last frame.
fn once_frames<'m>(m: &'m Model, set: Option<&'m MotionSet>, o: &Once) -> Option<Vec<(&'m Animation, f32)>> {
    let own = match o.fx.map(|fx| fx_chunks(fx, &o.name)) {
        Some(v) if !v.is_empty() => v,
        _ => own_chunks(m, set, &o.name),
    };
    let left = match o.hold {
        _ if o.stay => !own.is_empty(),
        Some(h) => o.ticks < h && !own.is_empty(),
        None => own.iter().any(|a| o.phase * a.speed.max(0.01) < a.frames.saturating_sub(1) as f32),
    };
    // A held motion loops (a cast's pose; a knockback's single frame stays put), else it stops on its last frame.
    left.then(|| {
        own.into_iter()
            .map(|a| {
                let f = o.phase * a.speed.max(0.01);
                let last = a.frames.saturating_sub(1);
                (a, if o.hold.is_some() { crate::motion::loop_frame(f, last) } else { f.min(last as f32) })
            })
            .collect()
    })
}

/// An event motion's one-shots: `count` plays (0: one looped, held until replaced).
fn event_steps(m: &Model, set: Option<&MotionSet>, x: &dat::sched::Motion) -> VecDeque<Once> {
    if own_chunks(m, set, &x.name).is_empty() {
        return VecDeque::new();
    }
    let one = || Once::op(m, set, x, OnceKind::Event);
    if x.count == 0 {
        let mut o = one();
        o.hold = Some(EVENT_LOOP);
        VecDeque::from([o])
    } else {
        (0..x.count).map(|_| one()).collect()
    }
}

/// Op 0x05's rate: the motion's frames stretched over its op's ticks.
fn op_rate(m: &Model, set: Option<&MotionSet>, motion: &dat::sched::Motion) -> f32 {
    match m.chunks_with(set, &motion.name).into_iter().next() {
        Some(a) if motion.ticks > 0 && a.speed > 0.0 => 2.0 * a.frames as f32 / (a.speed * motion.ticks as f32),
        _ => 1.0,
    }
}

impl Anim {
    /// This frame's chunks and frames (FUN_100c68f0 ratio, FUN_100c6b70 motion; frame += ticks x speed x 0.5 x rate).
    /// `set`: motion files over the model's own (a PC's battle set while engaged).
    fn step<'m>(
        &mut self,
        m: &'m Model,
        set: Option<&'m MotionSet>,
        motion: &MotionState,
        moved: f32,
        dt: f32,
    ) -> Vec<(&'m Animation, f32, f32)> {
        // combat.rs die: falling dead plays `ded` once, then the corpse loop (`cor`, motion::choose).
        let dead = matches!(motion.status, 2 | 3);
        if dead && self.status.is_some_and(|s| !matches!(s, 2 | 3)) {
            self.fx.push(*[b"dead", b"1ead", b"2ead", b"3ead"][(self.death_pick & 3) as usize]);
            self.once = Some(Once::new("ded", 1.0, OnceKind::Other));
            self.queue.clear();
            self.react = None;
            self.drawn = false;
            self.draw_wait = false;
        } else if !dead && self.once.as_ref().is_some_and(|o| o.name == "ded") {
            self.once = None;
        }
        if m.ch.pc.is_none()
            && let Some(was) = self.status
            && was != motion.status
        {
            if was == 1 {
                self.fx.push(*b"bton");
            }
            if motion.status == 1 {
                self.fx.push(*b"ntob");
            }
        }
        // Leaving engaged (not by death) waits for the round's swings: the status stays 1 for the draw / sheathe
        // machine (and a monster's bton) until the last one has played out.
        if self.swinging.is_some() && self.once.as_ref().map(|o| &o.name) != self.swinging.as_ref() {
            self.swinging = None;
        }
        let status = if self.status == Some(1)
            && motion.status != 1
            && !matches!(motion.status, 2 | 3)
            && (self.round_due || self.swinging.is_some())
        {
            1
        } else {
            motion.status
        };
        self.weapon(m, set, status);
        self.status = Some(status);
        self.ratio = crate::motion::move_ratio(self.ratio, moved, dt, motion.speed, motion.speed_base, motion.status);
        let mut cur = Vec::new();
        // What shows now: (name, phase, looping, its blend in, its blend out).
        let mut src = None;
        while let Some(o) = &mut self.once {
            o.phase += dt * 30.0 * o.rate;
            o.ticks += dt * 60.0;
            if let Some(f) = once_frames(m, set, o) {
                cur = f;
                src = Some((o.name.clone(), o.phase, false, o.blend, o.out));
                break;
            }
            self.once = self.queue.pop_front();
            self.name = "";
        }
        if src.is_none() {
            let (mut name, mut rate) = crate::motion::choose(&m.ch.motions, motion.status, self.ratio);
            // A mount's status motions at its rate (client/ride.rs rate_scale, FUN_10022380: info[15] / 100; a
            // chocobo keeps step).
            rate *= m.ch.mount.map_or(1.0, |mi| mi.rate());
            // Op 0x6b: the event's standing motion in place of the status one.
            if let Some(i) = self.idle.filter(|i| name == m.ch.motions.idle && !m.chunks_with(set, i).is_empty()) {
                (name, rate) = (i, 1.0);
            }
            if name != self.name {
                self.name = name;
                self.phase = 0.0;
            }
            self.phase += dt * 30.0 * rate;
            cur = m
                .chunks_with(set, name)
                .into_iter()
                .map(|a| (a, crate::motion::loop_frame(self.phase * a.speed.max(0.01), a.frames)))
                .collect();
            let b = crate::motion::BLEND_TICKS;
            src = Some((name.to_string(), self.phase, true, b, b));
        }
        let (name, phase, looping, blend_in, blend_out) = src.unwrap();
        // FUN_100c6380: a new motion (or the same one started over) blends in from where the last one was: a
        // one-shot over its op's blend-in, back from one over its blend-out, else 16 ticks.
        let tick = dt * 60.0;
        if let Some((n, p, l, out)) = self.shown.take() {
            if n != name || phase + 0.01 < p {
                let len = if looping { out } else { blend_in };
                self.from = (len >= 1.0).then_some((n, p, l, len, len));
            }
        }
        self.shown = Some((name, phase, looping, blend_out));
        let mut layers = Vec::new();
        let mut w = 1.0;
        if let Some((n, p, l, left, len)) = &mut self.from {
            *left -= tick;
            if *left <= 0.0 {
                self.from = None;
            } else {
                w = 1.0 - *left / *len;
                let chunks = if *l { m.chunks_with(set, n) } else { own_chunks(m, set, n) };
                for a in chunks {
                    let f = if *l {
                        crate::motion::loop_frame(*p * a.speed.max(0.01), a.frames)
                    } else {
                        (*p * a.speed.max(0.01)).min(a.frames.saturating_sub(1) as f32)
                    };
                    layers.push((a, f, 1.0));
                }
            }
        }
        layers.extend(cur.into_iter().map(|(a, f)| (a, f, w)));
        // The reaction last, blended over the rest by its weight.
        if let Some(r) = &mut self.react {
            r.ticks += tick;
            let chunks = own_chunks(m, set, &r.name);
            // A play of the motion in ticks (frames / (speed x 0.5)).
            let len = chunks.iter().map(|a| a.frames.max(1) as f32 / (a.speed.max(0.01) * 0.5)).fold(1.0, f32::max);
            let hold = REACT_COUNT * len;
            let t = r.ticks;
            let w = if t < REACT_IN {
                t / REACT_IN
            } else if t < REACT_IN + hold {
                1.0
            } else {
                1.0 - (t - REACT_IN - hold) / REACT_FADE
            };
            if w <= 0.0 || chunks.is_empty() {
                self.react = None;
            } else {
                let into = (t - REACT_IN).max(0.0);
                for a in chunks {
                    let f = (into * a.speed.max(0.01) * 0.5)
                        .rem_euclid(a.frames.max(1) as f32)
                        .min(a.frames.saturating_sub(1) as f32);
                    layers.push((a, f, w * r.peak));
                }
            }
        }
        layers
    }

    /// actmotion.rs's battle machine for a PC look: becoming engaged plays the draw ("in N", a dual wield's hands one
    /// after the other) once the battle set is in; leaving it (not for death) plays the sheathe ("out N"), the battle
    /// set kept for it (`wants_set`). An actor first seen engaged is drawn already.
    fn weapon(&mut self, m: &Model, set: Option<&MotionSet>, status: u8) {
        let Some(pc) = &m.ch.pc else { return };
        let was = self.status;
        if status == 1 && was != Some(1) {
            if was.is_none() {
                self.drawn = true;
            } else if !self.drawn {
                self.draw_wait = true;
            }
        }
        if self.draw_wait
            && status == 1
            && let Some(set) = set
        {
            self.draw_wait = false;
            self.drawn = true;
            let name = dat::motionfile::draw_scheduler(pc, false);
            let n = self.play_scheduler(m, set, pc, &name, OnceKind::Draw);
            log::info!("draw {name:?}: {n} motion(s)");
            if let Ok(f) = <[u8; 4]>::try_from(name.as_bytes()) {
                self.fx.push(f);
            }
        } else if status != 1 {
            self.draw_wait = false;
        }
        if was == Some(1) && status != 1 && !matches!(status, 2 | 3) && self.drawn {
            self.drawn = false;
            if let Some(set) = set {
                let name = dat::motionfile::draw_scheduler(pc, true);
                let n = self.play_scheduler(m, set, pc, &name, OnceKind::Sheathe);
                log::info!("sheathe {name:?}: {n} motion(s)");
                if let Ok(f) = <[u8; 4]>::try_from(name.as_bytes()) {
                    self.fx.push(f);
                }
            }
        }
    }

    /// A draw or sheathe scheduler's motions as one-shots in turn (its own, then op 0x84's hand schedulers').
    fn play_scheduler(
        &mut self,
        m: &Model,
        set: &MotionSet,
        pc: &dat::motionfile::PcMotion,
        name: &str,
        kind: OnceKind,
    ) -> usize {
        let find = |n: &str| m.schedulers(Some(set)).find(|(s, _)| s == n).map(|(_, d)| d.clone());
        let Some(data) = find(name) else { return 0 };
        let mut motions: Vec<dat::sched::Motion> = dat::sched::plan(&data, &[]).motions;
        // An emote's scheduler reaches its motions through op 0x03 calls into the file's own (a job emote's `em01` ->
        // `blm0` -> `motb`'s `jb4?`), each at its op's time.
        // A name can come twice in one file (the SMN / BLU emote file: a `cst0`, `kil0` and `tgt0` in each job's
        // folder, SMN's `cst0` holding the summoning motions); retail looks from the caller's folder out (FUN_10071310,
        // fx Library::find), and a folder's schedulers lie together, so the same name nearest the caller is taken.
        if kind == OnceKind::Emote {
            let list: Vec<(&str, &Vec<u8>)> = m.schedulers(Some(set)).map(|(n, d)| (n.as_str(), d)).collect();
            let near = |n: &str, from: usize| {
                list.iter()
                    .enumerate()
                    .filter(|(_, (s, _))| *s == n)
                    .min_by_key(|(i, _)| i.abs_diff(from))
                    .map(|(i, (_, d))| (i, (*d).clone()))
            };
            let Some(top) = list.iter().position(|(s, _)| *s == name) else { return 0 };
            let mut calls = vec![(data.clone(), top, 0u32, 0u8)];
            while let Some((d, from, at, depth)) = calls.pop() {
                let mut t = at;
                for op in dat::sched::ops(&d) {
                    if op.code == 0x03
                        && depth < 4
                        && let Some((i, sub)) = op.name().and_then(|n| near(n, from))
                    {
                        let base = t;
                        motions.extend(
                            dat::sched::plan(&sub, &[])
                                .motions
                                .into_iter()
                                .map(|x| dat::sched::Motion { at: x.at + base, ..x }),
                        );
                        calls.push((sub, i, base, depth + 1));
                    }
                    t += op.wait as u32;
                }
            }
        }
        for (t, out, sub) in dat::sched::hand_calls(&data) {
            if let Some(hd) = find(&dat::motionfile::hand_scheduler(pc, out, sub)) {
                motions.extend(
                    dat::sched::plan(&hd, &[]).motions.into_iter().map(|x| dat::sched::Motion { at: x.at + t, ..x }),
                );
            }
        }
        motions.sort_by_key(|x| x.at);
        self.queue.clear();
        let mut steps = motions.iter().map(|x| Once::op(m, Some(set), x, kind)).collect::<VecDeque<_>>();
        let n = steps.len();
        self.once = steps.pop_front();
        self.queue = steps;
        self.name = "";
        n
    }

    /// An action start's scheduler on the actor (fx on_action, categories 7..0xa / 0xc: the cmd_arg scheduler on the
    /// caster itself), its op 0x03 calls into the actor's own schedulers followed (a monster's `cabk` calls `ner1`, a
    /// particle effect we don't have, and `cast`, which loops `ma0`). A cast (`ca??`) holds its last motion, looped,
    /// until end_cast; anything else plays its motions once each. Returns the motions found.
    fn start_action(&mut self, m: &Model, set: Option<&MotionSet>, name: &str) -> usize {
        let motions = sched_motions(m, set, name);
        if motions.is_empty() {
            return 0;
        }
        let cast = name.starts_with("ca");
        let n = motions.len();
        let mut steps: VecDeque<Once> = motions
            .iter()
            .map(|x| {
                if cast {
                    // The pose at its own rate (the op's count of plays runs on while the cast lasts).
                    Once {
                        blend: x.blend as f32,
                        out: x.out as f32,
                        hold: Some(CAST_SAFETY),
                        ..Once::new(&x.name, 1.0, OnceKind::Cast)
                    }
                } else {
                    Once::op(m, set, x, OnceKind::Other)
                }
            })
            .collect();
        if cast {
            // Only the last pose is held (the others would wait behind it).
            steps = steps.split_off(steps.len() - 1);
        }
        self.queue.clear();
        self.once = steps.pop_front();
        self.queue = steps;
        self.name = "";
        n
    }

    /// Synthesis's `res0` (vita/synth.rs): its motions in turn, the kneel held until `res2` replaces it: a motion
    /// with play count 0 loops (as event_steps), else the last one stays on its last frame. Returns the motions as
    /// (name, count) for the log, and the ticks until the held one is reached (a held last motion's own included).
    fn start_held(&mut self, m: &Model, set: Option<&MotionSet>, name: &str) -> (Vec<(String, u8)>, f32) {
        let motions = sched_motions(m, set, name);
        let found = motions.iter().map(|x| (x.name.clone(), x.count)).collect();
        let mut steps: VecDeque<Once> = VecDeque::new();
        let mut wait = 0.0;
        for x in &motions {
            let mut o = Once::op(m, set, x, OnceKind::Other);
            if x.count == 0 {
                o.hold = Some(EVENT_LOOP);
                steps.push_back(o);
                break;
            }
            wait += x.ticks as f32 * x.count.max(1) as f32;
            steps.push_back(o);
        }
        if let Some(last) = steps.back_mut()
            && last.hold.is_none()
        {
            last.stay = true;
        }
        self.queue.clear();
        self.once = steps.pop_front();
        self.queue = steps;
        self.name = "";
        (found, wait)
    }

    /// An effect file's motions on this actor, one after another (fx_plan): each stretched over its op's
    /// ticks, from the file's own chunks when it has them, else the model's.
    fn play_fx(
        &mut self,
        m: &Model,
        set: Option<&MotionSet>,
        fx: &'static [Animation],
        motions: &[dat::sched::Motion],
    ) {
        let mut steps: VecDeque<Once> = motions
            .iter()
            .map(|x| {
                let own = fx_chunks(fx, &x.name);
                let rate = match own.first() {
                    Some(a) if x.ticks > 0 && a.speed > 0.0 => 2.0 * a.frames as f32 / (a.speed * x.ticks as f32),
                    Some(_) => 1.0,
                    None => op_rate(m, set, x),
                };
                Once {
                    blend: x.blend as f32,
                    out: x.out as f32,
                    fx: Some(fx),
                    ..Once::new(&x.name, rate, OnceKind::Other)
                }
            })
            .collect();
        self.queue.clear();
        self.once = steps.pop_front();
        self.queue = steps;
        self.name = "";
    }

    /// A sub-animation scheduler's op 0x05 (`init` / `ini1`..`ini3`, World::model_inits): it plays now, over what
    /// played; `stay` keeps its last frame.
    fn play_sub(&mut self, m: &Model, x: &dat::sched::Motion, stay: bool) {
        if own_chunks(m, None, &x.name).is_empty() {
            return;
        }
        self.queue.clear();
        self.once = Some(Once { stay, ..Once::op(m, None, x, OnceKind::Other) });
        self.name = "";
    }

    /// A cast ends (its finish, an interrupt, a new action): a held cast pose fades out over its op's out.
    fn end_cast(&mut self) -> bool {
        match self.once.as_mut() {
            Some(o) if o.kind == OnceKind::Cast => {
                o.hold = Some(o.ticks);
                true
            }
            _ => false,
        }
    }

    /// An event motion op's scheduler `name` (FUN_100b4c20 / FUN_100b5210: model vtable +0x298): its motions, op 0x03
    /// calls followed, one after another at their ops' rates; a count-0 motion loops until replaced, a counted one
    /// plays that many times. Returns the motions found.
    fn play_event(&mut self, m: &Model, set: Option<&MotionSet>, name: &str) -> usize {
        let motions = sched_motions(m, set, name);
        let mut steps = VecDeque::new();
        for x in &motions {
            steps.extend(event_steps(m, set, x));
        }
        if steps.is_empty() {
            return 0;
        }
        self.queue = steps;
        self.once = self.queue.pop_front();
        self.name = "";
        self.event = Some(name.to_string());
        motions.len()
    }

    /// An event scheduler's op 0x05 on this actor (fx motions; client/actmotion.rs play_op): it plays now, over what
    /// played; None (op 0x28) goes back to the standing motion.
    fn play_event_op(&mut self, m: &Model, set: Option<&MotionSet>, x: Option<&dat::sched::Motion>) {
        self.queue.retain(|o| o.kind != OnceKind::Event);
        if self.once.as_ref().is_some_and(|o| o.kind == OnceKind::Event) {
            self.once = self.queue.pop_front();
        }
        let Some(x) = x else { return };
        let mut steps = event_steps(m, set, x);
        if let Some(first) = steps.pop_front() {
            self.queue = steps.into_iter().chain(std::mem::take(&mut self.queue)).collect();
            self.once = Some(first);
            self.name = "";
        }
    }

    /// The event scheduler is loading or still playing: an event one-shot that isn't a loop.
    fn event_busy(&self) -> bool {
        self.once.iter().chain(self.queue.iter()).any(|o| o.kind == OnceKind::Event && o.hold.is_none())
    }

    /// The event's motions end (op 0x5f 2 / 0xc1, the event's end): the standing motion again.
    fn end_event(&mut self, idle_too: bool) {
        self.queue.retain(|o| o.kind != OnceKind::Event);
        if self.once.as_ref().is_some_and(|o| o.kind == OnceKind::Event) {
            self.once = self.queue.pop_front();
        }
        self.event = None;
        if idle_too {
            self.idle = None;
        }
    }

    /// The battle set is still wanted: drawn, waiting to draw, or sheathing.
    /// An emote's motion plays or waits its turn.
    fn emoting(&self) -> bool {
        self.once.iter().chain(self.queue.iter()).any(|o| o.kind == OnceKind::Emote)
    }

    fn wants_set(&self) -> bool {
        self.drawn || self.draw_wait || self.once.iter().chain(self.queue.iter()).any(|o| o.kind == OnceKind::Sheathe)
    }

    /// The drawn weapons' (carry, grip) bones this frame (actmotion::draw_pins, FUN_10029320): a carry the playing
    /// draw / sheathe motion keys follows it; one a later step keys stays where that step starts it (in the hand
    /// before a sheathe, at the carry before a draw); else it rides the grip while drawn.
    fn grips(&self, m: &Model, set: Option<&MotionSet>) -> Vec<(u16, u16)> {
        let keys = |o: &Once, c: u16| {
            own_chunks(m, set, &o.name).iter().any(|a| a.tracks.iter().any(|t| t.bone == c as usize))
        };
        m.ch.grips
            .iter()
            .flatten()
            .copied()
            .filter(|&(c, _)| {
                if let Some(o) = self.once.as_ref().filter(|o| !matches!(o.kind, OnceKind::Other | OnceKind::Emote))
                    && keys(o, c)
                {
                    return false;
                }
                if let Some(o) = self.queue.iter().find(|o| keys(o, c)) {
                    return o.kind == OnceKind::Sheathe;
                }
                self.drawn
            })
            .collect()
    }

    /// combat.rs react_op / guard_op: the reaction to a hit's outcome, `moving` or standing; none for a miss, while
    /// dead or riding, or without the motion.
    fn react(
        &mut self,
        m: &Model,
        set: Option<&MotionSet>,
        status: u8,
        miss: u8,
        front: bool,
        moving: bool,
        scale: u8,
    ) {
        if matches!(status, 2 | 3 | 5 | 0x55) {
            return;
        }
        // combat.rs react_op: a hit's weight is its distortion's (scale & 3: none, light, medium, heavy); guard and
        // parry (op 0x5a) play at full weight.
        let peak = if miss == 0 { [0.0, 0.25, 0.5, 1.0][(scale & 3) as usize] } else { 1.0 };
        if peak == 0.0 {
            return;
        }
        let name = match (miss, moving, front) {
            (0, true, true) => "dfm",
            (0, true, false) => "dbm",
            (0, false, true) => "dfi",
            (0, false, false) => "dbi",
            (2 | 4, false, _) => "gdi",
            (2 | 4, true, _) => "gdm",
            (3, false, _) => "pyi",
            (3, true, _) => "pym",
            _ => return,
        };
        if own_chunks(m, set, name).is_empty() {
            return;
        }
        self.react = Some(React { name: name.into(), peak, ticks: 0.0 });
    }

    /// combat.rs start_attack: a swing scheduler from the patterns (FUN_100d46f0: the record's hand first; standing
    /// `a?i?` before `a?f?`, moving the other way round), not the last one when there is another; its first motion
    /// plays once, stretched over its op length. The ticks to its hit (op 0x03 `dada` / `dcnt`) and to its end come
    /// back.
    fn swing(
        &mut self,
        m: &Model,
        set: Option<&MotionSet>,
        moving: bool,
        record: Option<(u8, u16)>,
        seed: usize,
    ) -> Option<(u32, u32)> {
        let (first, other) = if moving { ("atf?", "ati?") } else { ("ati?", "atf?") };
        let hand = match record {
            Some((1, 1)) => Some('b'),
            Some((1, 2)) => Some('c'),
            Some((1, 3)) => Some('d'),
            _ => None,
        };
        let with = |p: &str| hand.map(|h| format!("{h}{}", &p[1..]));
        let names: Vec<&str> = m.schedulers(set).map(|(n, _)| n.as_str()).collect();
        let mut pool = Vec::new();
        for p in [with(first), Some(first.to_string()), with(other), Some(other.to_string())].into_iter().flatten() {
            pool = dat::sched::matching(names.iter().copied(), &p);
            if !pool.is_empty() {
                break;
            }
        }
        if pool.len() > 1 && !moving {
            pool.retain(|n| *n != self.last_swing);
        }
        let name = if moving { *pool.first()? } else { *pool.get(seed % pool.len().max(1))? };
        let data = m.schedulers(set).find(|(n, _)| n == name).map(|(_, d)| d.as_slice())?;
        let plan = dat::sched::plan(data, &["dada", "dcnt"]);
        let motion = plan.motions.first()?;
        self.last_swing = name.to_string();
        // A swing cuts a draw short: the weapon is in hand from here (drawn was set at the draw's start).
        self.queue.clear();
        self.once = Some(Once::op(m, set, motion, OnceKind::Other));
        self.swinging = self.once.as_ref().map(|o| o.name.clone());
        let len = if plan.length > 0 { plan.length } else { motion.ticks as u32 };
        Some((plan.hit_at.unwrap_or(0), len))
    }
}

struct Actor {
    kind: EntityKind,
    name: String,
    /// Where the server says it is, and where it is drawn (slid toward it linearly: move_others).
    target: Vec3,
    drawn: Vec3,
    placed: bool,
    dir: u8,
    /// Drawn facing, radians (forward = (cos, 0, -sin)).
    face: f32,
    motion: MotionState,
    look: Option<String>,
    anim: Anim,
    /// No name plate: the server's hide bit (0x00E mask 4, @0x2B bit 0x20), an untargetable NPC, or an object (a
    /// door, lift, ship or fixed model id: the 0x00E look handler's +0x128 bit 3). client/mod.rs's plate filter.
    no_plate: bool,
    /// The server's hide or sleep bit (0x00D / 0x00E status @0x20 bits 1 / 2: Entity::server_hidden): not drawn,
    /// no plate, not a target, unless an event binds it (then its script decides: Stage.hidden).
    server_hidden: bool,
    untargetable: bool,
    object: bool,
    /// The ActIndex (the target the server is told of).
    index: u16,
    hpp: u8,
    /// A monster, and who claimed it (0 nobody).
    mob: bool,
    claim: u32,
    /// Never a target (TargetOffFlag).
    target_off: bool,
    /// For the message text: no article, plural verbs, her.
    named: bool,
    plural: bool,
    female: bool,
    /// The chocobo it rides (status 5).
    ride_anim: Anim,
    /// A door (0x00E SubKind 2): its id in the zone's collision boxes, 0 for anything else.
    door: u32,
    /// The door state last applied to the collision.
    door_state: Option<u8>,
    /// FUN_1008b680's slide: ticks left to reach `target` (the 0x00E counter's delta + 8), the last counter, and how
    /// far it was drawn this frame (the movement ratio's input).
    remain: f32,
    counter: u16,
    moved: f32,
    /// The mount id it rides at status 0x55 (0x00D's Ride, LSB m_mountId), 0 none.
    mount: u8,
    /// net.rs EntityUpdate::ground: an NPC the client stands on the collision floor (client/mod.rs slide_frame).
    grounded: bool,
    /// The goal's height as the server sent it, and the server's height along the slide (unsnapped).
    server_y: f32,
    raw_y: f32,
    /// 0x00E's look kind (@0x30 & 7): 2..4 doors, lifts, ships (no `init`).
    look_kind: u8,
    /// client/mod.rs Entity.sub: the sub-animation wanted (0x00E), applied (8 = none yet) and the model's (+0x8a5);
    /// the applied one before its last change; the server's sub-animation flag (+0x130 bit 2).
    sub: [u8; 3],
    sub_prev: u8,
    sub_flag: bool,
    /// The model's `init` ran (+0x128 bit 29), and its file's 0x1000 generators are off (+0x130 bit 1, op 0x9a; the
    /// Synergy Furnaces' `ids0` sets it while idle: console run 099 shot 11, their glows always on before).
    init_done: bool,
    gens_off: bool,
    /// Name plate icons (client/plate.rs): 0x00D / 0x00E mask 0x04's marks and plate bytes, the Monstrosity word
    /// (radar .2) and 0x067's level sync byte.
    marks: crate::client::net::Marks,
    plate_extra: crate::client::net::PlateExtra,
    monstrosity: u16,
    sync: u8,
}

/// Our own character: the physics position (30 Hz steps), the one before, the time into the next step.
struct Me {
    id: u32,
    pos: Vec3,
    prev: Vec3,
    acc: f32,
    drawn: Vec3,
    dir: u8,
    face: f32,
    motion: MotionState,
    look: Option<String>,
    anim: Anim,
    /// The chocobo or mount we ride (status 5 / 0x55).
    ride_anim: Anim,
    /// Our mount id at status 0x55 (0x037 u8 @0x5b), 0 none.
    mount: u8,
    index: u16,
    moving: bool,
    /// FUN_10096c00's tick count while moving (SelfState.move_time).
    move_acc: f32,
    /// A knockback pushing us (World::knock); others are pushed by the server's positions.
    push: Option<Push>,
    /// An event moves our body (cutscene staging): how far it walked this frame, for the walk motion.
    staged: Option<f32>,
}

/// combat.rs KnockState for ourselves: velocity a tick, decay, constant-phase ticks left, part tick carried.
struct Push {
    vel: Vec3,
    decay: f32,
    left: f32,
    carry: f32,
}

impl Push {
    /// combat.rs knock_step: whole ticks move by the velocity, which decays each tick once the constant phase is
    /// over. The pushed-to point, and whether the push is over (|v|^2 < 9e-6).
    fn step(&mut self, pos: Vec3, ticks: f32) -> (Vec3, bool) {
        self.left -= ticks;
        self.carry += ticks;
        let mut p = pos;
        while self.carry >= 1.0 {
            self.carry -= 1.0;
            p += self.vel;
            if self.left <= 1e-3 {
                self.vel -= self.vel * self.decay;
            }
        }
        (p, self.vel.length_squared() < 9e-6)
    }
}

/// The lines sent before, newest first.
fn history_path() -> std::path::PathBuf {
    Path::new(super::ROOT).join("history.txt")
}

fn load_history() -> Vec<String> {
    std::fs::read_to_string(history_path())
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).take(menu::HISTORY).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The typed lines written out on a thread of their own ("history"): a write to ux0 (the PS TV's USB stick) on the
/// main thread stalled every typed line 50-90 ms, and seconds while a screenshot or a file read had the stick (console
/// run 293: a 4.1 s frame on a script's `/ja`). Only the newest list is written when several wait.
fn save_history(h: &[String]) {
    static TX: std::sync::OnceLock<Option<Sender<String>>> = std::sync::OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        std::thread::Builder::new()
            .name("history".into())
            .stack_size(64 << 10)
            .spawn(move || {
                super::sys::pin("history", 0b110);
                while let Ok(mut text) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        text = newer;
                    }
                    let t = Instant::now();
                    if let Err(e) = std::fs::write(history_path(), text) {
                        log::warn!("history.txt: {e}");
                    }
                    if t.elapsed() > Duration::from_millis(20) {
                        log::info!(
                            "history.txt written in {:.1} ms (off the main thread)",
                            t.elapsed().as_secs_f32() * 1e3
                        );
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });
    let text = h.join("\n") + "\n";
    match tx {
        Some(tx) => {
            let _ = tx.send(text);
        }
        None => {
            if let Err(e) = std::fs::write(history_path(), text) {
                log::warn!("history.txt: {e}");
            }
        }
    }
}

/// A list box on the left: its title and rows (each in its colour), the cursor's row lit; past 20 rows it scrolls.
fn draw_list(hud: &mut Hud, title: &str, rows: &[(String, [u8; 4])], cursor: usize) {
    draw_list_at(hud, 24.0, 340.0, title, rows, Some(cursor));
}

/// A character as the effects see it (client/mod.rs FxActors' actor branches): its model and battle set, where it
/// stands, and this frame's pose (`posed`, model space; empty before its first draw).
struct FxChar<'a> {
    /// The model's sub-animation and the applied one before its last change (Actor.sub[2] / sub_prev), and its
    /// file's 0x1000 generators off (Actor.gens_off).
    sub: u8,
    sub_prev: Option<u8>,
    gens_off: bool,
    model: Rc<Model>,
    set: Option<Rc<MotionSet>>,
    pos: Vec3,
    face: f32,
    scale: f32,
    status: u8,
    moving: bool,
    posed: &'a [crate::dat::character::BoneXf],
    /// Hidden by the game (World::actor_alpha 0: event hides, fades): not a stub model, whose effects still run.
    hidden: bool,
}

/// The world's actors for the effects (fx::Actors): the ships (vita/ships.rs) and the characters, so the actions'
/// schedulers (swings, hits, spells) play their sounds and particles on them.
struct FxWorld<'a> {
    ships: Vec<(u32, u32, Mat4, Vec3, bool, bool)>,
    chars: HashMap<u32, FxChar<'a>>,
    me: u32,
    /// The weapon skill files the effects asked to put on each character (World.fx_skill_files).
    skill: &'a HashMap<u32, Vec<u32>>,
    /// The emote files on each character (World.fx_emote_files).
    emote: &'a HashMap<u32, Vec<u32>>,
    /// World.contacts: the last foot contacts (in the actor's frame) and floor normals.
    contacts: &'a HashMap<u32, (Vec3, Vec3)>,
    /// The zone's collision: the ground projections' decal faces.
    ground: Option<&'a Ground>,
}

impl FxWorld<'_> {
    fn ship(&self, id: u32) -> Option<&(u32, u32, Mat4, Vec3, bool, bool)> {
        self.ships.iter().find(|s| s.0 == id)
    }
}

impl crate::fx::Actors for FxWorld<'_> {
    fn decal_cell(&self, c: Vec3) -> Option<(usize, usize)> {
        self.ground?.decal_cell(c)
    }
    fn decal_tris(&self, c: Vec3) -> Vec<Vec3> {
        self.ground.map(|g| g.decal_tris(c)).unwrap_or_default()
    }
    /// Actor+0x63c is kept relative to its actor: the step dust (attach mode 1 at point 0x34, re-read every frame)
    /// stays under the feet as the actor moves on (retail; a world point left it a stride behind).
    fn foot(&self, id: u32) -> Option<Vec3> {
        let c = self.chars.get(&id)?;
        self.contacts.get(&id).map(|k| actor_matrix(c.pos, c.face, 1.0).transform_point3(k.0))
    }

    fn floor(&self, id: u32) -> Option<Vec3> {
        self.contacts.get(&id).map(|c| c.1)
    }

    fn matrix(&self, id: u32) -> Option<Mat4> {
        if let Some(s) = self.ship(id) {
            return Some(s.2);
        }
        let c = self.chars.get(&id)?;
        Some(actor_matrix(c.pos, c.face, 1.0))
    }

    fn rotation(&self, id: u32) -> Option<Vec3> {
        if let Some(s) = self.ship(id) {
            return Some(s.3);
        }
        self.chars.get(&id).map(|c| Vec3::new(0.0, c.face, 0.0))
    }

    /// client/mod.rs FxActors::point: point 2 is the root plus its offset; the others ride the drawn pose's bones.
    /// A model actor's (ship's) every point is its position.
    fn point(&self, id: u32, k: u16) -> Option<Vec3> {
        if self.ship(id).is_some() {
            return Some(Vec3::ZERO);
        }
        let c = self.chars.get(&id)?;
        let &(bone, off) = c.model.ch.skeleton.points.get(k as usize)?;
        if k == 2 {
            return Some(off * c.scale);
        }
        c.posed.get(bone as usize).map(|b| b.at(off) * c.scale)
    }

    /// client/mod.rs point_frame: the bone, then the point's translation and rotations z, y, x.
    fn point_frame(&self, id: u32, k: u16) -> Option<Mat4> {
        if self.ship(id).is_some() {
            return Some(Mat4::IDENTITY);
        }
        let c = self.chars.get(&id)?;
        let skel = &c.model.ch.skeleton;
        let (bone, off) = *skel.points.get(k as usize)?;
        let r = skel.point_rots.get(k as usize).copied().unwrap_or(Vec3::ZERO);
        let b = *c.posed.get(bone as usize)?;
        let local = Mat4::from_translation(off)
            * Mat4::from_rotation_z(r.z)
            * Mat4::from_rotation_y(r.y)
            * Mat4::from_rotation_x(r.x);
        let mut f = Mat4::from_scale_rotation_translation(b.s, b.q, b.t) * local;
        f.w_axis = (f.w_axis.truncate() * c.scale).extend(1.0);
        Some(f)
    }

    fn scale(&self, id: u32) -> f32 {
        self.chars.get(&id).map_or(1.0, |c| c.scale)
    }

    fn sizes(&self, id: u32) -> [f32; 3] {
        let Some(c) = self.chars.get(&id) else { return [1.0; 3] };
        let Some(&[b0, b1, b2, b3, b4, b5]) = c.model.ch.skeleton.boxes.first() else { return [1.0; 3] };
        [c.scale * (b2 - b3) / 1.7, c.scale * (b1 - b0) / 1.9, c.scale * (b4 - b5) / 1.9]
    }

    fn files(&self, id: u32) -> (Vec<u32>, Vec<u32>) {
        if let Some(s) = self.ship(id) {
            return (Vec::new(), vec![s.1]);
        }
        let Some(c) = self.chars.get(&id) else { return (Vec::new(), Vec::new()) };
        let ch = &c.model.ch;
        let battle = if c.set.is_some() { battle_files(&c.model) } else { Vec::new() };
        let skill = self.skill.get(&id).into_iter().flatten().copied();
        let emote = self.emote.get(&id).into_iter().flatten().copied();
        (ch.part_files.clone(), battle.into_iter().chain(ch.files.iter().copied()).chain(skill).chain(emote).collect())
    }

    fn model_files(&self, id: u32) -> Vec<u32> {
        if let Some(s) = self.ship(id) {
            return vec![s.1];
        }
        self.chars.get(&id).map_or(Vec::new(), |c| c.model.ch.files.clone())
    }

    fn ready(&self, id: u32) -> Option<bool> {
        (self.ship(id).is_some() || self.chars.contains_key(&id)).then_some(true)
    }

    fn posed(&self, id: u32) -> bool {
        self.chars.get(&id).is_some_and(|c| !c.posed.is_empty())
    }

    fn hidden(&self, id: u32) -> bool {
        if let Some(s) = self.ship(id) {
            return s.4;
        }
        self.chars.get(&id).is_none_or(|c| c.hidden)
    }

    /// The model generators' files: the character's own model files only. The desktop adds every equipment part
    /// file (gear glows), each a whole library kept until the zone changes: too much for a crowd on the Vita.
    fn models(&self) -> Vec<(u32, Vec<u32>)> {
        let chars = self.chars.iter().map(|(id, c)| (*id, c.model.ch.files.clone()));
        chars.chain(self.ships.iter().map(|s| (s.0, vec![s.1]))).collect()
    }

    fn pc(&self, id: u32) -> Option<(u8, i8)> {
        let c = self.chars.get(&id)?;
        Some(c.model.ch.pc.as_ref().map_or((0, -1), |pc| (pc.race, pc.skirt)))
    }

    fn status(&self, id: u32) -> u8 {
        self.chars.get(&id).map_or(0, |c| c.status)
    }

    fn moving(&self, id: u32) -> bool {
        self.chars.get(&id).is_some_and(|c| c.moving)
    }

    fn cib(&self, id: u32) -> Option<[i8; 3]> {
        self.chars.get(&id).map(|c| c.model.ch.cib)
    }

    fn player(&self) -> Option<u32> {
        Some(self.me)
    }

    fn ranged_class(&self, id: u32) -> Option<i8> {
        self.chars.get(&id).map(|c| c.model.ch.ranged)
    }

    fn hand_draw(&self, id: u32, sub: bool) -> Option<i8> {
        let pc = self.chars.get(&id)?.model.ch.pc.as_ref()?;
        Some(if sub { pc.sub_draw } else { pc.draw })
    }

    fn model_gens_off(&self, id: u32) -> bool {
        self.ship(id).is_some_and(|s| s.5) || self.chars.get(&id).is_some_and(|c| c.gens_off)
    }

    fn sub_anim(&self, id: u32) -> u8 {
        self.chars.get(&id).map_or(0, |c| c.sub)
    }

    // We are an entity in retail too; ours never has a sub-animation change, so its previous stays 8.
    fn sub_prev(&self, id: u32) -> Option<u8> {
        if id == self.me { Some(8) } else { self.chars.get(&id).and_then(|c| c.sub_prev) }
    }

    /// Anim::swing's pool (combat.rs swing_patterns without the strafe quarters).
    fn swings(&self, id: u32, moving: bool) -> Option<Vec<String>> {
        let c = self.chars.get(&id)?;
        let names: Vec<&str> = c.model.schedulers(c.set.as_deref()).map(|(n, _)| n.as_str()).collect();
        let (first, other) = if moving { ("atf?", "ati?") } else { ("ati?", "atf?") };
        let mut pool = dat::sched::matching(names.iter().copied(), first);
        if pool.is_empty() {
            pool = dat::sched::matching(names.iter().copied(), other);
        }
        Some(pool.into_iter().map(str::to_string).collect())
    }
}

/// client/footsteps.rs POINTS: the front feet, then the hind feet (four-legged models, Cib leg mode 2).
const FOOT_POINTS: [usize; 4] = [9, 8, 0xb, 0xa];

/// A foot point this frame: whose, which, its height relative to the root (model space, y down), where the actor
/// stands, its movement ratio and its Cib (leg mode, footstep kind, shoe).
struct Foot {
    id: u32,
    slot: usize,
    y: f32,
    pos: Vec3,
    /// The foot point in the world (the contact a step leaves: attach point 0x34).
    at: Vec3,
    /// The model's first file, whose own footstep folder serves when the zone's lacks the step (fx footstep).
    model: Option<u32>,
    ratio: f32,
    cib: [i8; 3],
    face: f32,
}

/// The atlas id of the item info window's icon (one cell, replaced per item shown).
const INFO_ICON: u16 = 0xe000;
/// The worn item's icon beside an Equip row.
const INFO_ICON_WORN: u16 = 0xe001;

/// The item info window's texts (game_ui.rs: lobby groups 9..0xc, file slot 0x1c's formats) and augment data (slot
/// 0x1b texts, group 0x16 server names, FFXiMain's tables, file 81's mnc2 chunk), loaded once at start.
#[derive(Default)]
struct ItemTexts {
    groups: HashMap<u8, dat::msg::Messages>,
    fmt: Option<dat::msg::Messages>,
    aug_text: Option<dat::msg::Messages>,
    servers: Option<dat::msg::Messages>,
    tables: Option<crate::client::augment::AugTables>,
    mnc2: Option<Vec<u8>>,
}

impl ItemTexts {
    fn load(index: &DatIndex, dll: &[u8]) -> Self {
        use dat::msg::{Messages, group_file, slot_file};
        let load = |what: &str, f: Option<u32>| {
            f.and_then(|f| Messages::load(index, f).map_err(|e| log::warn!("{what}: {e:#}")).ok())
        };
        let groups = [9u8, 10, 0x0b, 0x0c]
            .into_iter()
            .filter_map(|g| Some((g, load("item info texts", group_file(dll, 1, g))?)))
            .collect();
        let t = ItemTexts {
            groups,
            fmt: load("item info formats", slot_file(dll, 1, 0x1c)),
            aug_text: load("augment texts", slot_file(dll, 1, 0x1b)),
            servers: load("server names", group_file(dll, 1, 0x16)),
            tables: crate::client::augment::AugTables::find(dll),
            mnc2: index.read(81).ok().as_deref().and_then(crate::client::augment::mnc2),
        };
        log::info!(
            "item info: {} text groups, formats {}, augment texts {}, tables {}, mnc2 {}",
            t.groups.len(),
            t.fmt.is_some(),
            t.aug_text.is_some(),
            t.tables.is_some(),
            t.mnc2.is_some()
        );
        t
    }

    /// game_ui.rs item_msg.
    fn msg(&self, group: u8, id: usize) -> Option<String> {
        let m = if group == 0x1c { self.fmt.as_ref() } else { self.groups.get(&group) };
        m.and_then(|m| m.get(id)).filter(|s| !s.is_empty())
    }

    /// game_ui.rs aug_ctx.
    fn aug_ctx(&self) -> Option<crate::client::augment::AugCtx<'_>> {
        Some(crate::client::augment::AugCtx {
            tables: self.tables.as_ref()?,
            mnc2: self.mnc2.as_deref(),
            text: self.aug_text.as_ref()?,
            fmt88: self.fmt.as_ref(),
            servers: self.servers.as_ref(),
        })
    }
}

/// keyitems.rs categories (FUN_1022a360): each '-' row closes the entries before it, titled by its name.
fn key_categories(list: &[(u32, String)]) -> Vec<(String, Vec<(u16, String)>)> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for (id, name) in list {
        match name.strip_prefix('-') {
            Some(title) => out.push((title.to_string(), std::mem::take(&mut cur))),
            None => cur.push((*id as u16, name.clone())),
        }
    }
    out
}

/// Status effects counted as harmful for the party list's "Debuffs first / only" (Config "Party member icons").
/// LSB data/status_effects.yaml has no such flag: these are its erasable / waltzable effects (the curable ones) and
/// the harmful ones nothing cures (KO, sleep, petrification, charm, doom, terror, the dazes, Geo downs...).
const DEBUFFS: &[u16] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 28, 29, 30, 31, 128, 129,
    130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 144, 145, 146, 147, 148, 149, 156, 167, 168, 174,
    175, 177, 186, 189, 192, 193, 194, 217, 223, 259, 260, 261, 262, 263, 291, 298, 378, 379, 380, 386, 387, 388, 389,
    390, 391, 392, 393, 394, 395, 396, 397, 398, 399, 400, 404, 448, 449, 450, 451, 452, 473, 536, 540, 557, 558, 559,
    560, 561, 562, 563, 564, 565, 566, 567, 571, 572, 576, 597, 630, 631,
];

/// A party list name's colour: grey in another area, orange for the alliance's leader, gold for a party's leader
/// (`p`: its window party, 0 ours).
fn party_colour(slots: &crate::client::party::Slots, id: u32, p: usize, here: bool) -> [u8; 4] {
    if !here {
        [150, 150, 150, 255]
    } else if slots.alliance_leader == id && slots.counts[1] + slots.counts[2] > 0 {
        [255, 170, 90, 255]
    } else if slots.leaders[p] == id {
        [255, 230, 140, 255]
    } else {
        WHITE
    }
}

/// Greyed rows (not usable now).
const GREY: [u8; 4] = [128, 128, 128, 255];
/// Items list rows: worn items, usable items.
const WORN_GREEN: [u8; 4] = [130, 230, 130, 255];
const USABLE_YELLOW: [u8; 4] = [240, 220, 110, 255];
const HELD_BLUE: [u8; 4] = [130, 200, 255, 255];

/// World::menu_rows' cache: the (page, cursor) it was built for, when, the rows.
type RowsCache = (Option<(Page, usize)>, Instant, std::rc::Rc<Vec<(String, Item)>>);
/// The longest a menu's rows go unbuilt.
const ROWS_MAX_AGE: Duration = Duration::from_millis(250);

/// Breaks text into lines of at most `n` characters at spaces (the menu's '\n' rows); its own newlines kept.
fn wrap_words(text: &str, n: usize) -> String {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for w in para.split(' ') {
            if !line.is_empty() && line.chars().count() + 1 + w.chars().count() > n {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(w);
        }
        out.push(line);
    }
    out.join("\n")
}

fn i_line(i: &Item) -> bool {
    matches!(i, Item::Line)
}

/// textcmd.rs printf: %s / %d take the arguments in turn, %% is a percent sign.
fn printf(f: &str, args: &[String]) -> String {
    let (mut out, mut k, mut it) = (String::new(), 0, f.chars().peekable());
    while let Some(c) = it.next() {
        match (c, it.peek()) {
            ('%', Some('%')) => {
                it.next();
                out.push('%');
            }
            ('%', Some('s' | 'd')) => {
                it.next();
                out.push_str(args.get(k).map_or("", |a| a.as_str()));
                k += 1;
            }
            _ => out.push(c),
        }
    }
    out
}

/// A list box at `x`, `w` wide; no cursor: a panel of lines.
/// Returns the panel's bottom.
fn draw_list_at(hud: &mut Hud, x: f32, w: f32, title: &str, rows: &[(String, [u8; 4])], cursor: Option<usize>) -> f32 {
    draw_list_n(hud, x, w, title, rows, cursor, 20)
}

/// draw_list_at showing at most `shown` rows (scrolling).
fn draw_list_n(
    hud: &mut Hud,
    x: f32,
    w: f32,
    title: &str,
    rows: &[(String, [u8; 4])],
    cursor: Option<usize>,
    shown: usize,
) -> f32 {
    let line_h = 18.0;
    let at = cursor.unwrap_or(0);
    let first = at.saturating_sub(shown - 1);
    let visible = &rows[first..rows.len().min(first + shown)];
    // A row may hold several lines ('\n'); a line's text after a '\t' is right-aligned (the volume sliders).
    let lines = |s: &str| s.split('\n').count();
    let h = (visible.iter().map(|r| lines(&r.0)).sum::<usize>() + 1) as f32 * line_h + 20.0;
    // Left-side boxes start under the status icons' first row; the main menu's column at the right edge has none.
    let y0 = if x < render::W as f32 / 2.0 { 72.0 } else { 40.0 };
    let cursor = cursor.unwrap_or(usize::MAX);
    hud.panel(x, y0, w, h, 1.0);
    hud.text(&dat::font::encode_sjis(title), x + 12.0, y0 + 8.0, [200, 200, 255, 255]);
    let mut y = y0 + 8.0 + line_h + 4.0;
    for (i, (label, colour)) in visible.iter().enumerate() {
        let sel = first + i == cursor;
        let n = lines(label);
        if sel {
            hud.rect(x + 6.0, y - 1.0, w - 12.0, line_h * n as f32, [80, 90, 160, 160]);
            hud.say(">", x + 12.0, y, [255, 240, 160, 255]);
        }
        // A greyed row keeps a dim highlight under the cursor, so it still reads as unavailable.
        // A coloured row (the Items list's green / yellow) keeps its colour under the cursor (user: the highlight
        // looks like the yellow); white rows take the highlight.
        let c = match sel {
            true if *colour == GREY => [150, 145, 120, 255],
            true if *colour == WHITE => [255, 240, 160, 255],
            _ => *colour,
        };
        for line in label.split('\n') {
            let (left, right) = line.split_once('\t').unwrap_or((line, ""));
            hud.text(&dat::font::encode_sjis(left), x + 28.0, y, c);
            if !right.is_empty() {
                let s = dat::font::encode_sjis(right);
                let rw = hud.width(&s) as f32;
                hud.text(&s, x + w - 14.0 - rw, y, c);
            }
            y += line_h;
        }
    }
    if rows.len() > shown {
        hud.say(&format!("{}/{}", cursor + 1, rows.len()), x + w - 60.0, y0 + 8.0, [160, 160, 200, 255]);
    }
    y0 + h
}

/// SendResRdy's wait (client/mod.rs res_rdy, FUN_10096640): in the Mog House 20 ticks (the server then sends the
/// moogle); elsewhere until the zone-in's SendCount of KingFlag actors came, or 600 ticks.
#[derive(Default)]
struct ResRdy {
    since: Option<Instant>,
    send_count: u16,
    kings: std::collections::HashSet<u32>,
    sent: bool,
}

/// A door's box for its state: open (false), shut (true), or left as it is. A door first seen in a state not
/// listed is shut, unless 0x2d.
fn door_solid(s: u8, first: bool) -> Option<bool> {
    match s {
        8 | 0x1a | 0x1d => Some(false),
        9 | 0x1b | 0x1e | 0x2e => Some(true),
        _ if first && s != 0x2d => Some(true),
        _ => None,
    }
}

struct Zone {
    id: u16,
    /// The map number loaded (0x00A scene_of): the zone's, or in a Mog House the room's (MyroomMapNumber).
    scene: u16,
    /// In a Mog House: where its door stands (RID `_720`, client/myroom.rs DOOR_RECT).
    mog_door: Option<Vec3>,
    /// Its weather and time-of-day environments (dat/weather.rs), None if it has none (retail's default env).
    weather: Option<dat::weather::ZoneWeather>,
    gpu: ZoneGpu,
    /// In use: the zone's, or with a sub-area in, the two merged.
    ground: Ground,
    lines: Vec<Region>,
    /// The zone's sub-area triggers ('m' / 'M'): building interiors, each its own file (client/subarea.rs).
    subs: Vec<Region>,
    /// What a sub-area's collision and lights merge into; kept only when the zone has sub-areas.
    collision: Option<Arc<Collision>>,
    light_keys: Vec<u32>,
    /// The light table keys of the ground in use (its floors' light slots index them): the zone's, or with an
    /// interior in, the merged list.
    ground_keys: Vec<u32>,
    /// Its point lights (vita/lamps.rs).
    lamps: Vec<Lamp>,
    sub: Option<Sub>,
    /// The sub-area loading off the main thread.
    sub_loading: Option<(u32, Receiver<Result<SubLoaded>>)>,
    /// The interior last refused for want of heap: not tried again until we step off its trigger.
    sub_refused: Option<u32>,
    /// An event's op 0x75: the interior it asked for (0 = out), loaded before any trigger's; and whether the one
    /// loading was asked by an event (no 0x0F2 then, FUN_10178900).
    sub_asked: Option<u32>,
    sub_event: bool,
    /// The door groups' swing schedulers (the zone's file, and each interior's as it loads).
    scripts: super::doors::Scripts,
    /// An event's area (op 0x34) is shown instead of the zone: the zone's own scene number, to bring it back.
    home: Option<u16>,
}

/// A loaded sub-area: its scene on the GPU, drawn after the zone's, and the zone's own ground meanwhile.
struct Sub {
    id: u32,
    gpu: ZoneGpu,
    /// The interior's box (ZoneGpu::extent): the eye inside it keeps the zone's last camera list.
    extent: Option<(Vec3, Vec3)>,
    lamps: Vec<Lamp>,
}

/// A sub-area off its thread: the scene for the GPU (meshes and textures) and the merged ground; or, for id 0 (the
/// interior unloading), the zone's own ground rebuilt from its collision copy. The zone's ground is not kept while
/// an interior is in: in Western Adoulin it is 24 MiB (run 021 ran out of heap with it kept).
struct SubLoaded {
    scene: Option<dat::zone::ZoneScene>,
    ground: Ground,
    /// The interior's door groups' swing schedulers.
    scripts: super::doors::Scripts,
    /// The interior's point lights, and the light keys the ground's floors index.
    lamps: Vec<Lamp>,
    keys: Vec<u32>,
}

/// Heap a merge with a zone collision of `tris` triangles needs at its peak, MiB: the merged collision (about 46
/// bytes a triangle since build 058's shared corners; 75 before, Western Adoulin's 243k: 17.3 MiB) and the ground
/// built over it (up to 27 more: its cell lists).
fn merge_mib(tris: usize) -> f64 {
    (tris as f64 + 10_000.0) * 75.0 / 1048576.0
}

/// There is room in the heap for `need` MiB more, with 8 MiB spare (the arena is also fragmented).
fn heap_room(need: f64) -> bool {
    let (used, _) = sys::heap_mib();
    used + need + 8.0 <= sys::_newlib_heap_size_user as f64 / 1048576.0
}

/// How long an event motion waits for its actor's model and motion files before it is skipped.
const EVENT_MOTION_WAIT: Duration = Duration::from_secs(10);

/// Heap an event area loaded beside the scene in use needs (else it is read after the scene is freed).
const AREA_ROOM_MIB: f64 = 48.0;

/// An event area's scene read and parsed off the main thread (World::switch_area): all but the GPU upload.
struct AreaParts {
    scene: dat::zone::ZoneScene,
    scripts: super::doors::Scripts,
    weather: Option<dat::weather::ZoneWeather>,
    lamps: Vec<Lamp>,
    lib: Option<crate::fx::lib::Library>,
    ground: Ground,
    lines: Vec<Region>,
    subs: Vec<Region>,
    collision: Option<Arc<Collision>>,
    light_keys: Vec<u32>,
}

/// Scene `want`'s file made ready to draw: its interiors (at home the zone's, in an area for the event's op 0x75)
/// and, at home, the zone lines.
fn area_parts(index: &DatIndex, keys: &Keys, want: u16, at_home: bool) -> Result<AreaParts> {
    let t = Instant::now();
    let fid = dat::zone::file_id(want as u32);
    let file = index.read(fid).with_context(|| format!("event area {want}, file id {fid}"))?;
    let read = t.elapsed();
    let mut scene = dat::zone::load_scene(keys, &file)?;
    for w in &scene.warnings {
        log::warn!("event area {want}: {w}");
    }
    let scripts = super::doors::Scripts::parse(&file);
    let weather = dat::weather::ZoneWeather::parse(&file).ok();
    let lamps = lamps::scan(&file, &format!("area {want}"));
    let lib = crate::fx::lib::Library::load(fid, crate::fx::lib::hollow(&file, &[0x1c]))
        .map_err(|e| log::warn!("effects: area {want}: {e:#}"))
        .ok();
    drop(file);
    let subs: Vec<Region> = scene.regions.iter().filter(|r| r.is_sub_area()).cloned().collect();
    let collision =
        scene.collision.as_ref().filter(|_| !subs.is_empty()).and_then(|c| c.try_clone().ok().map(Arc::new));
    let ground = match scene.collision.take() {
        Some(c) => Ground::from_collision_owned(c, &scene.light_keys),
        None => Ground::build(&scene),
    };
    let lines: Vec<Region> = if at_home {
        scene.regions.iter().filter(|r| r.name.starts_with(['z', 'Z']) && r.name.len() == 8).cloned().collect()
    } else {
        Vec::new()
    };
    let light_keys = std::mem::take(&mut scene.light_keys);
    log::info!("event area: scene {want} read in {read:.1?}, made ready in {:.1?}", t.elapsed());
    Ok(AreaParts { scene, scripts, weather, lamps, lib, ground, lines, subs, collision, light_keys })
}

/// client/subarea.rs load without the desktop renderer: the file of sub-area `id`, its collision merged into the zone's
/// (the zone's stand-ins for it dropped), its light keys after the zone's.
fn load_sub(index: &DatIndex, keys: &Keys, id: u32, zone: &Collision, zone_keys: &[u32]) -> Result<SubLoaded> {
    let file = index.read(dat::zone::file_id(id))?;
    let mut scene = dat::zone::load_scene(keys, &file)?;
    let scripts = super::doors::Scripts::parse(&file);
    let lamps = lamps::scan(&file, &format!("sub-area {id}"));
    drop(file);
    let mut all = zone_keys.to_vec();
    for &k in &scene.light_keys {
        if k != 0 && !all.contains(&k) {
            all.push(k);
        }
    }
    // The merge's own arrays allocate infallibly too (console run 145: Al'Taieu's interior 551 aborted inside
    // Collision::merged after 37 zone loads, 124 MiB in use): each of its big arrays is taken at its size, all at once,
    // and given back before the merge (which then finds those holes), or the interior doesn't load.
    {
        let sub = scene.collision.as_ref();
        let t = zone.idx.len() + sub.map_or(0, |c| c.idx.len());
        let v = zone.verts.len() + sub.map_or(0, |c| c.verts.len());
        let mut held: Vec<Vec<u8>> = Vec::new();
        for bytes in [t * 12, t * 12, v * 12, t * 4, t * 2, t, t, t] {
            let mut b: Vec<u8> = Vec::new();
            if b.try_reserve_exact(bytes).is_err() {
                anyhow::bail!("not enough memory left to merge {t} collision triangles");
            }
            held.push(b);
        }
    }
    let merged = match scene.collision.take() {
        Some(c) => zone.merged(&c, id),
        None => zone.merged(&Collision::empty(zone.grid), id),
    };
    // The ground's cell index and flags allocate infallibly (console run 078: Al'Taieu's interior 551 aborted in
    // TriCells::build after eight zones, 125 MiB in use, the heap fragmented): one block of 32 bytes a triangle must
    // be free first (dat/collision.rs's probe for a zone), else the interior doesn't load ("not enough memory").
    let tris = merged.idx.len();
    let mut room: Vec<u8> = Vec::new();
    if room.try_reserve_exact(tris * 32).is_err() {
        anyhow::bail!("not enough memory left to build the ground for {tris} collision triangles");
    }
    drop(room);
    let ground = Ground::from_collision_owned(merged, &all);
    scene.regions = Vec::new();
    Ok(SubLoaded { scene: Some(scene), ground, scripts, lamps, keys: all })
}

struct Cam {
    yaw: f32,
    pitch: f32,
    dist: f32,
}

/// The locked camera (client/target.rs step_camera): its eased look and eye, the target, and the target's height
/// (point 7, or 5 x 0.8 for a legged model body; read from its first posed frame and then held, as retail).
struct Lock {
    target: u32,
    look: Vec3,
    eye: Vec3,
    height: Option<f32>,
}

/// FUN_100a6210 (client/target.rs locked_step): locked movement relative to the target. Side input circles it at the
/// same radius, forward / back changes the radius (at least 0.8).
fn locked_step(pos: Vec3, target: Vec3, fwd: f32, side: f32, dist: f32) -> Vec3 {
    let r = Vec3::new(pos.x - target.x, 0.0, pos.z - target.z);
    let radius = r.length().max(1e-3);
    let facing = -r / radius;
    let right = facing.cross(Vec3::NEG_Y);
    let moved = r + right * side * dist;
    let new_r = (radius - fwd * dist).max(0.8);
    let p = target + moved.normalize_or(r / radius) * new_r;
    Vec3::new(p.x, pos.y, p.z)
}

/// Frame figures, logged every 10 s.
/// What one frame did before drawing (the budget pass's hitch hunt, console run 037: 88-199 ms frames in West
/// Adoulin); logged with the frame's split when the frame takes HITCH or more.
#[derive(Default)]
struct Hitch {
    /// The network's news: events and time.
    net: (u32, Duration),
    /// take_loaded: its time, motion sets taken in, and the look sent to the GPU (key, upload time, textures,
    /// their pixels in thousands).
    loaded: Duration,
    sets: u32,
    upload: Option<(String, Duration, usize, u32)>,
    /// The upload's whole step (GPU upload, handing off the freed data, the model in).
    upload_rest: Duration,
    /// The slowest network event: its start (Debug, cut short) and time.
    slowest: (String, Duration),
    /// update_sub_area and move_others.
    sub: Duration,
    others: Duration,
    /// Characters drawn this frame for the first time (a look's first pose).
    first_drawn: u32,
}

/// `v`'s Debug text, at most `max` bytes: the writer refuses more, so a big value is not formatted whole.
fn short_debug(v: &impl std::fmt::Debug, max: usize) -> String {
    struct Cap(String, usize);
    impl std::fmt::Write for Cap {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let room = self.1 - self.0.len();
            if s.len() > room {
                let mut end = room;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                self.0.push_str(&s[..end]);
                return Err(std::fmt::Error);
            }
            self.0.push_str(s);
            Ok(())
        }
    }
    let mut c = Cap(String::new(), max);
    let _ = std::fmt::write(&mut c, format_args!("{v:?}"));
    c.0
}

/// A frame this long or longer is logged as a hitch.
const HITCH: Duration = Duration::from_millis(50);

/// Which frames the hitch line is written for: HITCH or more AND over HITCH_JUMP x the median of the last HITCH_SPAN
/// frames (a frame out of step with its neighbours, not every frame of a slow view: console run 109 wrote 1,660 lines
/// for 16-20 fps views, every frame over 50 ms), at most one each HITCH_GAP; the frames passed over since are counted.
const HITCH_JUMP: f32 = 2.0;
const HITCH_SPAN: usize = 31;
const HITCH_GAP: Duration = Duration::from_millis(500);

/// Frames a shot line averages (the ones before the shot).
const SHOT_SPAN: usize = 30;

#[derive(Default)]
struct HitchLog {
    recent: std::collections::VecDeque<f32>,
    last: Option<Instant>,
    passed: u32,
}

impl HitchLog {
    /// Takes the frame's time; Some(text to append to the line) when this frame gets a hitch line.
    fn frame(&mut self, took: Duration) -> Option<String> {
        let ms = took.as_secs_f32() * 1000.0;
        let mut sorted: Vec<f32> = self.recent.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
        if self.recent.len() == HITCH_SPAN {
            self.recent.pop_front();
        }
        self.recent.push_back(ms);
        if took < HITCH || ms < median * HITCH_JUMP {
            return None;
        }
        if self.last.is_some_and(|t| t.elapsed() < HITCH_GAP) {
            self.passed += 1;
            return None;
        }
        self.last = Some(Instant::now());
        let quiet = std::mem::take(&mut self.passed);
        Some(if quiet > 0 {
            format!(" ({quiet} more over {HITCH_JUMP} x the median {median:.1} ms not written since)")
        } else {
            format!(" (median of the last frames {median:.1} ms)")
        })
    }
}

#[derive(Default)]
struct Stats {
    frames: u32,
    worst: Duration,
    cpu: Duration,
    draws: u64,
    chars: u64,
    /// The frame's parts (the budget pass): network news, our and others' movement, the camera (update); typing,
    /// buttons and the event (input); the zone and interior (zone); characters' motions, posing and drawing (actors);
    /// the HUD, name plates and text (hud); end_frame, the GPU's finish and the swap (swap).
    parts: [Duration; 6],
    /// The zone's placements in the view, those the camera list left out, and the frames with a list in force.
    placed: u64,
    unlisted: u64,
    lowered: u64,
    beyond: u64,
    lamplit: u64,
    listed_frames: u32,
    /// The scenery's time (us): selection, GL passes, glDrawElements (estimated).
    zone_us: [u64; 3],
}

/// Stats::parts' names, in order.
const PARTS: [&str; 6] = ["update", "input", "zone", "actors", "hud", "swap"];

/// The world until we are out: Ok(true) to go back to the lobby (Log out), Ok(false) to end the app (Shutdown, a
/// script's test.quit).
pub fn run(
    game: &Path,
    s: &Settings,
    entered: super::lobby::Entered,
    server: Option<std::rc::Rc<super::remote::Server>>,
) -> Result<bool> {
    // The main thread gets core 0 to itself (sys::pin): the loader, sub-area and network threads take 1 and 2.
    super::sys::pin("main", 0b001);
    render::clear_frame(LOADING);
    dat::use_ffxi_dir(game);
    let index = Arc::new(DatIndex::open(game).with_context(|| format!("the game files at {}", game.display()))?);
    let ffximain = std::fs::read(dat::ffximain(game))?;
    let keys = Keys::from_ffximain(&ffximain)?;
    let keyboard = super::keyboard::Keyboard::new(&ffximain);
    // The status icons (dat/statusinfo.rs): 640 entries, about 4 MiB, kept for the icons as they are wanted.
    let status_file = dat::msg::current_slot_file(&ffximain, 1, 0x3a).and_then(|f| index.read(f).ok());
    if status_file.is_none() {
        log::warn!("status icon file not found: no status icons");
    }
    // FUN_100aa8e0's knockback (speed a tick, decay, constant ticks) by level.
    let knock_table = dat::tables::knockback(&ffximain).unwrap_or_else(|e| {
        log::warn!("knockback table: {e:#}");
        [[0.0; 3]; 8]
    });
    // The HUD's font (English); without it the game runs without the HUD.
    let hud = match dat::font::Font::load(&index, &ffximain, 1, dat::font::Quality::Compressed).and_then(Hud::new) {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("no HUD: the font: {e:#}");
            None
        }
    };
    // The message tables: battle, system and emote lines and the log's colours.
    let cfg = crate::gamecfg::Values::default();
    let before = super::heap_line();
    let t = Instant::now();
    let battle = BattleText::load(&index, &ffximain).map_err(|e| log::warn!("message tables: {e:#}")).ok();
    if let Some(bt) = &battle {
        let (ids, modes) = bt.code_tables(&cfg);
        dat::font::set_code_tables(ids, modes);
    }
    log::info!("message tables loaded in {:.2?}: {before} before, {} after", t.elapsed(), super::heap_line());
    // The emotes by name ("wave"), from the text command table (client/textcmd.rs's, FUN_10080dc0).
    let emotes: HashMap<String, u16> = dat::tables::text_commands(&ffximain)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, id, _)| crate::client::wire::is_emote(*id))
        .map(|(n, id, _)| (n.trim_start_matches('/').to_ascii_lowercase(), id))
        .collect();
    log::info!("{} emotes", emotes.len());
    let item_texts = ItemTexts::load(&index, &ffximain);
    // The map window's region records (FFXiMain's table).
    let map_regions = map::regions(&ffximain);
    log::info!("{} map region records", map_regions.len());
    // Group 0xd: the mission logs' titles.
    let titles = dat::msg::group_file(&ffximain, 1, 0x0d).and_then(|f| dat::msg::Messages::load(&index, f).ok());
    drop(ffximain);
    // Zone names: the place names ("La Theine Plateau", dat/names.rs PLACES, English), else the short ones of message
    // group 4 ("LaTheine", the desktop's info panel).
    let places = dat::names::DMsg::load(&index, dat::names::PLACES[dat::items::Lang::En as usize])
        .map_err(|e| log::warn!("place names: {e:#}"))
        .ok();
    let areas = dat::msg::Messages::load(&index, 0xd8aa).map_err(|e| log::warn!("zone names: {e:#}")).ok();
    // Item, key item, spell and other names for event, zone and battle text (items are read from their DATs on demand).
    let t = Instant::now();
    let names = dat::names::Names::load(&index, dat::items::Lang::En)
        .map_err(|e| log::warn!("name tables: {e:#}"))
        .ok()
        .map(Arc::new);
    log::info!("name tables loaded in {:.2?}: {}", t.elapsed(), super::heap_line());
    // The spell and ability records (the action menu's lists, costs and targets).
    let t = Instant::now();
    let acts =
        dat::actions::Actions::load(&index).map_err(|e| log::warn!("spell / ability tables: {e:#}")).ok().map(Arc::new);
    log::info!("spell / ability tables loaded in {:.2?}: {}", t.elapsed(), super::heap_line());
    let progs = Programs::new()?;
    let chars = CharProgram::new()?;
    let super::lobby::Entered { net, search: search_addr, expansions } = entered;
    let keys = Arc::new(keys);
    let effects = new_effects(&index, &keys);
    let fx_gl = crate::render::effects::EffectsGl::new()?;
    // Music and sound (src/audio, the desktop's; output_vita.rs feeds SceAudio): the levels are the game's
    // defaults for now (config 10 music, 9 effects), no menu yet.
    let audio =
        crate::audio::Audio::open(game.to_path_buf(), None, cfg.get(10) as f32 / 100.0, cfg.get(9) as f32 / 100.0);
    // Retail's key item categories, built once.
    let ki_cats = names.as_ref().map(|n| key_categories(&n.key_item_list())).unwrap_or_default();
    let mut emote_list: Vec<String> = emotes.keys().cloned().collect();
    emote_list.sort();
    let mut w = World {
        audio,
        music: Default::default(),
        volumes: (cfg.get(10).min(100) as u8, cfg.get(9).min(100) as u8),
        net,
        index: index.clone(),
        keys,
        zone: None,
        me: None,
        actors: HashMap::new(),
        models: HashMap::new(),
        looks: HashMap::new(),
        uploads: VecDeque::new(),
        fx_plan_jobs: spawn_fx_plans(index.clone()),
        item_jobs: spawn_item_recs(names.clone()),
        item_asked: Default::default(),
        loader: spawn_loader(index.clone()),
        trash: spawn_trash(),
        cam: Cam { yaw: 0.0, pitch: 0.35, dist: 6.0 },
        invert_y: s.invert_y,
        zone_line_at: None,
        emotes,
        names,
        res_rdy: ResRdy::default(),
        myroom: None,
        leave_at: None,
        mh: (0, false),
        sets: HashMap::new(),
        battle_target: None,
        held_lines: Vec::new(),
        fx_unprinted: Vec::new(),
        held_vitals: HashMap::new(),
        fx_prints: Vec::new(),
        reacts: Vec::new(),
        rounds: HashMap::new(),
        acts,
        spells_known: Vec::new(),
        commands_known: Vec::new(),
        spell_recast: HashMap::new(),
        ability_recast: HashMap::new(),
        recasts_seen: false,
        cast_bar: None,
        pet: false,
        actmenu: None,
        mogdoor: None,
        swings: Default::default(),
        started: Instant::now(),
        waiting_since: Instant::now(),
        hud,
        npc_names: HashMap::new(),
        trouble: None,
        cam_list: 0,
        actor_parts: Default::default(),
        input_parts: Default::default(),
        zone_parts: Default::default(),
        hitch: Hitch::default(),
        drawn_looks: Default::default(),
        pose_frame: 0,
        pose_skipped: 0,
        chars_capped: 0,
        plate_sight: HashMap::new(),
        plate_frame: 0,
        places,
        areas,
        my_name: String::new(),
        my_plate: Default::default(),
        fx_skill_files: HashMap::new(),
        emote_asks: Vec::new(),
        emoting: HashMap::new(),
        fx_emote_files: HashMap::new(),
        my_sync: 0,
        plate_glyphs: Some(spawn_plate_glyphs(index.clone())),
        glyph_at: [None; 36],
        plate_font: Vec::new(),
        dead_plate: [160, 160, 160, 255],
        script: None,
        remote: server.and_then(|srv| script::Host::remote(script_api::install).map(|h| (srv, h))),
        awake_until: None,
        script_start: None,
        script_chat: Vec::new(),
        script_zone: None,
        script_list: Vec::new(),
        auto_lua_tried: false,
        auto_lua_at: None,
        script_sends: VecDeque::new(),
        script_sent: None,
        vitals: None,
        party: Default::default(),
        party_asked: false,
        invite: None,
        party_buffs: HashMap::new(),
        jobs: None,
        stats: None,
        inv: Default::default(),
        inv_locks: HashMap::new(),
        equip: [None; 16],
        key_items: vec![0; 128],
        ki_seen: vec![0; 128],
        ki_cats,
        item_recs: Default::default(),
        item_texts,
        feet: HashMap::new(),
        contacts: HashMap::new(),
        step_models: HashMap::new(),
        step_count: 0,
        se_started: Default::default(),
        item_info: Default::default(),
        item_info_worn: Default::default(),
        info_icon_worn: Default::default(),
        info_page: Default::default(),
        info_icon: Default::default(),
        emote_list,
        refused: false,
        banner_at: None,
        logout_at: None,
        shutdown: false,
        start_held: None,
        start_used: false,
        menu: None,
        ime: None,
        ime_answer: None,
        history: load_history(),
        home_at: None,
        me_drawn: 0,
        battle,
        knock_table,
        fps: (0.0, 0, Instant::now()),
        buffs: [0xffff; 32],
        buff_timers: None,
        frozen: false,
        clock: None,
        weather: 0,
        weather_chain: Vec::new(),
        forced_weather: None,
        weather_badges: [None; 8],
        atmos: Atmos::default(),
        points: HashMap::new(),
        ships: super::ships::Ships::new(),
        effects,
        fx_gl,
        fx_sum: [0; 5],
        weather_fx: 6,
        first_person: false,
        fp_look: (0.0, 0.0),
        fp_height: 1.5,
        ride_look: None,
        lock: None,
        lock_mid: 1.5,
        bodies: Vec::new(),
        fov_deg: 50.0,
        mounting: HashMap::new(),
        stats_now: false,
        spot_face: None,
        spot_label: String::new(),
        spot_measure: None,
        call_at: None,
        weather_auto: super::menu::AutoWeather::new(),
        scene_auto: super::menu::SceneAuto::new(),
        last_swap: 0.0,
        atmos_bad: false,
        time_offset: None,
        light_ease: Default::default(),
        area_ease: HashMap::new(),
        area_atmos: HashMap::new(),
        area_zone: u16::MAX,
        light_acc: 0.0,
        light_at: None,
        status_file,
        fx_anims: HashMap::new(),
        fx_plans: HashMap::new(),
        fx_plan_asked: Default::default(),
        fx_waiting: Vec::new(),
        act_ms: Vec::new(),
        cfg,
        keyboard,
        key_target: None,
        autorun: false,
        autorun_dir: Vec3::ZERO,
        log: Log::default(),
        target: None,
        pad_was: 0,
        my_race: 0,
        event: None,
        stage: Default::default(),
        colour_alpha: HashMap::new(),
        colour_fades: HashMap::new(),
        sub_plays: Vec::new(),
        area_loading: None,
        event_ending: false,
        event_sets: HashMap::new(),
        event_pending: None,
        event_wait: None,
        event_files: HashMap::new(),
        event_prefetch: None,
        event_mem: Default::default(),
        settings_dirty: false,
        gamecfg: super::gamecfg_store::load(),
        cfg_dirty: false,
        focus: 0,
        focus_cursor: 0,
        focus_was: 0,
        focus_big: false,
        chat_prefix: "/say ".into(),
        chat_prev: "/say ".into(),
        tell_sound: true,
        emote_motion: false,
        muted: (false, false),
        vol_repeat: None,
        trade: Default::default(),
        shop: None,
        rows_cache: RefCell::new(None),
        rows_stale: Cell::new(true),
        guild: Default::default(),
        ls: Default::default(),
        bazaar: Default::default(),
        search: search::Search { addr: Some(search_addr), ..Default::default() },
        map: map::MapState { regions: map_regions, ..Default::default() },
        money: None,
        journal: journal::Journal {
            expansions,
            titles,
            loading: Some(journal::preload(index.clone())),
            ..Default::default()
        },
        synth: Default::default(),
        inv_max: [0; 18],
        item_view: Default::default(),
    };
    // The Config menu's settings from settings.txt (vita/settings.rs; made with these defaults when missing).
    super::menu::STICK_UD.store(w.invert_y, std::sync::atomic::Ordering::Relaxed);
    let (kept, notes) = super::settings::at_start(w.settings());
    w.apply_settings(&kept);
    for n in notes {
        w.print(&n, [0x80, 0x80, 0x80, 0x80]);
    }
    let mut sky = crate::render::sky::Sky::new()?;
    // The far plane: retail's at the draw distance D (render/cull.rs's seventh plane), the settings' `far` while
    // there is none (D 0, or before the zone's env). Before 078 it was `far` (200) always, nearer than every D.
    let proj = |far: f32, fov: f32| {
        glam::camera::rh::proj::opengl::perspective(
            fov.to_radians(),
            render::W as f32 / render::H as f32,
            render::NEAR,
            far,
        )
    };
    let mut last = Instant::now();
    let mut stats = Stats::default();
    let mut stats_at = Instant::now();
    spawn_watchdog();
    let mut select_was = false;
    // The hitch log's view of the recent frames (HitchLog).
    let mut hitch_log = HitchLog::default();
    // The last SHOT_SPAN frames (time, then the six parts in ms), for the shot lines: a shot's own frame waits on its
    // read-back (swap 65-110 ms on the console, run 111), so it says nothing about the view.
    let mut before_shot: std::collections::VecDeque<[f32; 7]> = std::collections::VecDeque::new();
    // An unattended run's script (vita/autotest.rs), if its file is there.
    let mut script = super::autotest::Script::load(&Path::new(super::ROOT).join("autotest.txt"));
    let mut script_out = Vec::new();
    let mut rows = Vec::new();
    loop {
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().min(0.1);
        last = now;
        w.hitch = Hitch::default();
        let t = Instant::now();
        FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        phase(1);
        // The network's news.
        loop {
            match w.net.events.try_recv() {
                Ok(e) => {
                    w.hitch.net.0 += 1;
                    let label = short_debug(&e, 48);
                    let t = Instant::now();
                    let quit = w.event(e)?;
                    let took = t.elapsed();
                    if took > w.hitch.slowest.1 {
                        w.hitch.slowest = (label, took);
                    }
                    if quit {
                        return Ok(!w.shutdown);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => bail!("the network thread ended"),
            }
        }
        w.hitch.net.1 = t.elapsed();
        let t = Instant::now();
        w.take_loaded();
        w.hitch.loaded = t.elapsed();
        let pad = sys::pad_read();
        if w.quit(&pad)? {
            return Ok(!w.shutdown);
        }
        if w.zone.is_none() || w.me.is_none() {
            if w.zone.is_none() && w.waiting_since.elapsed() > ZONE_IN_WAIT && w.logout_at.is_none() {
                bail!("no zone-in within {} s", ZONE_IN_WAIT.as_secs());
            }
            w.draw_waiting();
            continue;
        }
        let mut shot_now: Vec<u32> = Vec::new();
        let mut pad = w.run_script(pad, &mut script, &mut script_out, &mut shot_now);
        w.keyboard_frame(&mut pad, dt);
        w.move_me(&pad, dt);
        let t = Instant::now();
        w.update_sub_area();
        w.hitch.sub = t.elapsed();
        w.send_res_rdy();
        w.print_held();
        w.pump_emotes();
        let t = Instant::now();
        w.move_others(dt);
        w.hitch.others = t.elapsed();
        w.turn_camera(&pad, dt);

        let cpu_start = Instant::now();
        w.update_atmos();
        let far = if w.atmos.reach > 0.0 { w.atmos.reach } else { s.far };
        w.stage_bodies(dt);
        let (eye, target, up, fov) = match w.cut_camera() {
            Some(c) => (c.eye, c.target, c.up, c.fov_y.to_degrees()),
            None => {
                let (eye, target) = w.camera();
                w.fov_deg = s.fov;
                (eye, target, Vec3::NEG_Y, w.fov(s.fov))
            }
        };
        w.stage.last = Some(super::cutscene::Cam { eye, target, up, fov_y: fov.to_radians() });
        let view = glam::camera::rh::view::look_at_mat4(eye, target, up);
        let vp = proj(far, fov) * view;
        w.update_points(&view);
        phase(3);
        w.tick_effects(&view, eye, dt, fov);
        phase(2);
        let t_audio = Instant::now();
        w.update_audio(dt);
        w.input_parts[2] += t_audio.elapsed();
        w.keyboard();
        w.buttons(&pad, &vp, eye);
        w.run_event(dt);
        let t_input = Instant::now();
        phase(5);
        let near = crate::render::effects::NEAR_LAYER.load(std::sync::atomic::Ordering::Relaxed);
        let tz0 = Instant::now();
        // The weather always goes to the layer in weathers that fall or blow (user, 2026-12-11: the toggle removed).
        let layer = {
            // A point of a glow (view space) in sight: the zone's collision meets nothing on the way nearer than
            // `near` (EffectsGl::pick_glows).
            let to_world = view.inverse();
            let ground = w.zone.as_ref().map(|z| &z.ground);
            let seen = |at: Vec3, near: f32, hint: &mut u32| {
                let p = to_world.transform_point3(at);
                ground.is_none_or(|g| !g.sight_blocked(eye, p, (p - eye).length() - near, hint))
            };
            w.fx_gl.draw_ground(&w.effects, &proj(far, fov));
            w.fx_gl.draw_layer(
                &w.effects,
                &proj(far, fov),
                w.atmos.fog,
                w.atmos.fog_range,
                super::menu::layer_weather(w.shown_weather()),
                near,
                &seen,
                ground.is_some_and(|g| !g.is_empty()),
                &to_world,
                // Front billboards: nearer than our character in third person (laid on after the characters).
                if w.first_person {
                    crate::render::effects::GLOW_FRONT
                } else {
                    w.me.as_ref().map_or(0.0, |m| (eye.distance(m.drawn) - 1.5).min(crate::render::effects::GLOW_FRONT))
                },
            )
        };
        let tz1 = Instant::now();
        // The event's crossfade, flash and blur (client/event.rs Screen): while an event runs, every frame is drawn
        // offscreen and the last one kept, for a crossfade to hold.
        let (cross, hold) = w.stage.cross();
        let (blur, flash) = (w.stage.blur(), w.stage.flash(w.effects.flash));
        render::set_screen_fx(render::ScreenFx {
            keep: w.event.is_some() || blur.is_some() || flash.is_some(),
            hold,
            cross,
            flash,
            blur: blur.map(|(rgb, a, zoom, start)| render::Blur { rgb, a, zoom, start }),
        });
        render::begin_frame(w.atmos.clear);
        let tz2 = Instant::now();
        phase(6);
        if let Some(rings) = &w.atmos.sky {
            sky.draw(&vp, eye, far * 0.9, rings);
        }
        // VITA-DEBUG
        w.zone_parts[0] += tz1 - tz0;
        w.zone_parts[1] += tz2 - tz1;
        w.zone_parts[2] += tz2.elapsed();
        let tick = w.ticks();
        w.swings.update(tick);
        let pose = |door: u32, part: usize| w.swings.pose(door, part, tick);
        let zone = w.zone.as_ref().unwrap();
        // The camera list under the eye (client/mod.rs: retail's potentially visible set). An interior's floor names
        // none (its objects carry no list), so while the eye is inside the loaded interior's extent the last list
        // from the zone holds: the doorway's, which has what shows through the doors (open doors,
        // others' too). Ours: retail's own rule here is not traced. Anywhere else no list = all draws (the desktop's
        // rule): an interior stays loaded after we walk out, and holding the list then left Lower Jeuno's streets
        // undrawn where the floor under the camera names none (console run 036, build 063-064).
        let under = zone.ground.camera_list(eye);
        let inside =
            zone.sub.as_ref().and_then(|s| s.extent).is_some_and(|(lo, hi)| eye.cmpge(lo).all() && eye.cmple(hi).all());
        if under != 0 || !inside {
            w.cam_list = under;
        }
        let mut drawn = zone.gpu.draw(
            &progs,
            &vp,
            eye,
            zone.sub.as_ref().map(|s| s.id),
            w.cam_list,
            &pose,
            &w.atmos,
            &w.points,
            None,
            &w.area_atmos,
        );
        if let Some(s) = &zone.sub {
            let d = s.gpu.draw(&progs, &vp, eye, None, 0, &pose, &w.atmos, &w.points, None, &w.area_atmos);
            (drawn.draws, drawn.tris) = (drawn.draws + d.draws, drawn.tris + d.tris);
            drawn.lamplit += d.lamplit;
            drawn.lowered += d.lowered;
            drawn.beyond += d.beyond;
            drawn.select_us += d.select_us;
            drawn.passes_us += d.passes_us;
            drawn.calls_us += d.calls_us;
        }
        w.ships.draw(&progs, &vp, eye, &w.atmos, &w.points, &mut drawn);
        let t_zone = Instant::now();
        if layer {
            w.fx_gl.composite_early();
        }
        phase(7);
        let (d, n) = w.draw_actors(&chars, &vp, &view, eye, dt, &mut rows);
        phase(8);
        w.fx_gl.draw(&w.effects, &proj(far, fov), w.atmos.fog, w.atmos.fog_range, layer);
        let fs = w.fx_gl.stats;
        for (k, v) in [fs.update_us, fs.draw_us, fs.drawn as u64, fs.particles as u64, 1].into_iter().enumerate() {
            w.fx_sum[k] += v;
        }
        let t_actors = Instant::now();
        phase(9);
        render::finish_scene();
        w.draw_hud(&vp, eye);
        let t_hud = Instant::now();
        let cpu = cpu_start.elapsed();
        let select = pad.held(button::SELECT);
        // SELECT: a screenshot at its release.
        if !select && select_was {
            shot_now.push(super::next_shot());
        }
        // Each number asked for this frame gets this frame.
        for &n in &shot_now {
            render::screenshot(&super::run_file(&format!("shot_{n}.png")));
        }
        select_was = select;
        let t_swap = Instant::now();
        phase(10);
        render::end_frame(w.ime.is_some());
        let marks = [now, cpu_start, t_input, t_zone, t_actors, t_hud, t_swap, Instant::now()];
        w.last_swap = (marks[7] - marks[6]).as_secs_f32();
        for (k, part) in stats.parts.iter_mut().enumerate() {
            // The screenshot between the HUD and the swap counts in neither.
            let (from, to) = if k == 5 { (marks[6], marks[7]) } else { (marks[k], marks[k + 1]) };
            *part += to - from;
        }

        let took = now.elapsed();
        w.fx_gl.glow_frame(took.as_secs_f32() * 1000.0);
        // The frames before a shot, for reading a screenshot later (user: the 10 s status lines only bracket it).
        let ms = |a: Instant, b: Instant| (b - a).as_secs_f32() * 1000.0;
        for &n in &shot_now {
            let k = before_shot.len().max(1) as f32;
            let mut sum = [0.0f32; 7];
            for f in &before_shot {
                for (s, v) in sum.iter_mut().zip(f) {
                    *s += v;
                }
            }
            let p: Vec<String> = (0..6).map(|i| format!("{} {:.1}", PARTS[i], sum[i + 1] / k)).collect();
            let worst = before_shot.iter().map(|f| f[0]).fold(0.0, f32::max);
            log::info!(
                "shot {n}: the {} frames before it {:.1} ms a frame ({:.0} fps; worst {:.1}; {}); {}",
                before_shot.len(),
                sum[0] / k,
                1000.0 * k / sum[0].max(1e-3),
                worst,
                p.join(", "),
                w.shot_state()
            );
        }
        if w.script.is_some() || w.remote.is_some() {
            let ms = |a: Instant, b: Instant| (b - a).as_secs_f32() * 1000.0;
            let mut parts = [0.0; 6];
            for (k, p) in parts.iter_mut().enumerate() {
                *p = if k == 5 { ms(marks[6], marks[7]) } else { ms(marks[k], marks[k + 1]) };
            }
            let sample = script::Sample {
                ms: took.as_secs_f32() * 1000.0,
                parts,
                cpu: cpu.as_secs_f32() * 1000.0,
                fx_update: fs.update_us as f32 / 1000.0,
                fx_draw: fs.draw_us as f32 / 1000.0,
                fx_drawn: fs.drawn as u32,
                particles: fs.particles as u32,
                draws: (drawn.draws + d) as u32,
                chars: n as u32,
                placed: drawn.placed as u32,
            };
            let busy = w.models.values().any(|m| matches!(m, Slot::Loading));
            if let Some(h) = w.script.as_mut() {
                h.sample(sample, busy);
            }
            if let Some((_, h)) = w.remote.as_mut() {
                h.sample(sample, busy);
            }
        }
        if shot_now.is_empty() {
            let mut f = [took.as_secs_f32() * 1000.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
            for k in 0..6 {
                f[k + 1] = ms(marks[k], marks[if k == 5 { 7 } else { k + 1 }]);
            }
            if before_shot.len() == SHOT_SPAN {
                before_shot.pop_front();
            }
            before_shot.push_back(f);
        }
        if let Some(quiet) = hitch_log.frame(took) {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let h = &w.hitch;
            let up = h.upload.as_ref().map_or("none".to_string(), |(k, d, n, px)| {
                format!("{k} {:.1} ms (whole step {:.1}), {n} textures {px}k px", ms(*d), ms(h.upload_rest))
            });
            let p: Vec<String> = (0..6)
                .map(|k| {
                    let (from, to) = if k == 5 { (marks[6], marks[7]) } else { (marks[k], marks[k + 1]) };
                    format!("{} {:.1}", PARTS[k], ms(to - from))
                })
                .collect();
            log::info!(
                "hitch: {:.1} ms: {} (zone: layer pass {:.1}, select {:.1}, GL passes {:.1}); net {} events {:.1} ms (slowest {:.1} ms: {}), loaded {:.1} ms (sets {}, upload {up}), sub-area {:.1} ms, others {:.1} ms, {} looks drawn first time; {} actors{quiet}",
                ms(took),
                p.join(", "),
                ms(tz1 - tz0),
                drawn.select_us as f64 / 1000.0,
                drawn.passes_us as f64 / 1000.0,
                h.net.0,
                ms(h.net.1),
                ms(h.slowest.1),
                h.slowest.0,
                ms(h.loaded),
                h.sets,
                ms(h.sub),
                ms(h.others),
                h.first_drawn,
                w.actors.len()
            );
        }
        stats.frames += 1;
        stats.worst = stats.worst.max(took);
        stats.cpu += cpu;
        stats.draws += (drawn.draws + d) as u64;
        stats.placed += drawn.placed as u64;
        stats.unlisted += drawn.unlisted as u64;
        stats.lowered += drawn.lowered as u64;
        stats.zone_us[0] += drawn.select_us as u64;
        stats.zone_us[1] += drawn.passes_us as u64;
        stats.zone_us[2] += drawn.calls_us as u64;
        stats.beyond += drawn.beyond as u64;
        stats.lamplit += drawn.lamplit as u64;
        stats.listed_frames += (w.cam_list != 0) as u32;
        stats.chars += n as u64;
        w.pump_fx_plans();
        w.pump_item_recs();
        w.spot_tick(took);
        if stats_at.elapsed() >= Duration::from_secs(10) || std::mem::take(&mut w.stats_now) {
            w.report(&stats, stats_at.elapsed());
            stats = Stats::default();
            stats_at = Instant::now();
        }
    }
}

/// An effect manager with DAT 0 (the shared meshes and keyframes every file falls back to) and the zone keys; the
/// zone's library follows at load. A fresh one each zone-in: the desktop keeps every zone's library for the session.
fn new_effects(index: &Arc<DatIndex>, keys: &Arc<Keys>) -> crate::fx::Effects {
    let t = Instant::now();
    let mut fx = crate::fx::Effects::new();
    fx.set_keys(keys.clone());
    // Files the effects ask for later (a ship's sequences) load on their own thread.
    fx.set_index(index.clone());
    // Characters' and skills' files load without what the effects never read (skeletons 0x29, skinned meshes 0x2a,
    // motion data 0x2b: only their names are looked up): about 70% of a monster's model file.
    fx.hollow_kinds = vec![0x29, 0x2a, 0x2b];
    // Zone generators far past the draw distance run one frame in 4 (Ru'Hmet: ~970 of them cost 8 ms a frame), those
    // beyond 30 units one in 2 (the Sea Serpent Grotto: ~900 within D, 5 ms).
    fx.far_every = 4;
    fx.mid_every = (2, 30.0);
    // One loader thread for this Effects' files (it ends when the Effects goes at the next zone-in), not one each:
    // a crowd's files at once ran the Vita out of threads (console run 070, "failed to spawn thread").
    let (jobs, queue) = std::sync::mpsc::channel::<crate::fx::LoadJob>();
    // 1 MiB, not std's default 2 MiB a thread (the system keeps only a few MiB past vitaGL's pool).
    match std::thread::Builder::new().name("fx-load".into()).stack_size(1 << 20).spawn(move || {
        super::sys::pin("fx-load", 0b110);
        for job in queue {
            job();
        }
    }) {
        Ok(_) => fx.load_jobs = Some(jobs),
        Err(e) => {
            // A queue nobody reads: the files never load (no sounds or particles from actors), rather than a thread
            // each.
            log::warn!("effects: no loader thread ({e}): actors' effect files will not load");
            fx.load_jobs = Some(std::sync::mpsc::channel().0);
        }
    }
    match index.read(0).and_then(|f| crate::fx::lib::Library::load(0, f)) {
        Ok(lib) => fx.set_global(lib),
        Err(e) => log::warn!("effects: DAT 0: {e:#}"),
    }
    fx.reg.aspect = render::W as f32 / render::H as f32;
    log::info!("effects: DAT 0 in {:.1?}", t.elapsed());
    fx
}

struct World {
    /// The Lua script running (vita/script.rs), one asked for by the menu or `/lua run` (started by the loop), the
    /// chat lines since its last slice (its chat_message events), the zone it last saw (zone_change), the scripts
    /// folder as the menu lists it, and whether autotest.lua was looked for.
    script: Option<script::Host>,
    /// The remote control (vita/remote.rs; only with remote.txt) and its own script host.
    remote: Option<(std::rc::Rc<super::remote::Server>, script::Host)>,
    /// Until when a script or remote request keeps the console out of automatic standby (sys::stay_awake).
    awake_until: Option<Instant>,
    script_start: Option<String>,
    script_chat: Vec<String>,
    script_zone: Option<u16>,
    script_list: Vec<String>,
    auto_lua_tried: bool,
    auto_lua_at: Option<Instant>,
    /// A script's typed lines wait here and go out SEND_GAP apart: two GM commands in one outgoing packet ran only the
    /// first on LSB (emulator runs 224-225: `!godmode` then `!zone 104` in the same frame, no zone change).
    script_sends: VecDeque<ScriptSend>,
    script_sent: Option<Instant>,
    /// Music and sound effects (None: no output, the game runs silent), and the zone's music choice.
    audio: Option<crate::audio::Audio>,
    music: crate::audio::ZoneMusic,
    /// Music and sound effects volumes, percent (the START menu; the game's defaults at start, not saved).
    volumes: (u8, u8),
    net: NetHandle,
    index: Arc<DatIndex>,
    keys: Arc<Keys>,
    zone: Option<Zone>,
    me: Option<Me>,
    actors: HashMap<u32, Actor>,
    models: HashMap<String, Slot>,
    /// What each look key was made from (the riding variants are made from the rider's).
    looks: HashMap<String, NpcLook>,
    uploads: VecDeque<(String, Character)>,
    loader: Loader,
    /// Things to free off the main thread (a "trash" thread drops what it is sent; spawn_trash).
    trash: Sender<Box<dyn Send>>,
    cam: Cam,
    invert_y: bool,
    zone_line_at: Option<Instant>,
    names: Option<Arc<dat::names::Names>>,
    /// The emote commands by name, without the slash: their command ids.
    emotes: HashMap<String, u16>,
    /// c2s 0x01A action 0x14 (SendResRdy) once per zone-in.
    res_rdy: ResRdy,
    /// In a Mog House (0x00A LoginState 1): its map, floor and exit bit.
    myroom: Option<crate::client::net::MyRoom>,
    /// Asked to leave the Mog House (0x05E 'zmrq'), once in 5 s.
    leave_at: Option<Instant>,
    /// s2c 0x067 @0x20 / @0x27 bit 0: the owner of the Mog House we visit (0: ours) and its 2F unlocked.
    mh: (u32, bool),
    /// The battle motion sets by key ("btl:" and the files).
    sets: HashMap<String, SetSlot>,
    /// What we attack: our engage or switch, our swings' target, the server's 0x058 while engaged.
    battle_target: Option<u32>,
    /// Battle lines held for their swing's hit (combat.rs Pending: the hit tick + 4).
    held_lines: Vec<(Instant, Vec<(u16, u32, u32, [i32; 5], Option<u8>)>)>,
    /// Skill, magic, item and mob TP actions (category::by_file) whose lines and numbers wait for their effect file:
    /// its ops 0x2b / 0x71 and the action's end print them (fx action_prints, as combat.rs print_record). Keyed by
    /// (actor, seq) with a deadline: if no print came by then (no file, or it never played) the lines print at once.
    fx_unprinted: Vec<(Instant, crate::net::action::Action, bool, Vec<bool>)>,
    /// Targets' HP percent and status from entity updates held while a hit on them is still to land (a melee round's
    /// or an fx_unprinted record's): applied with that hit (user: the grey plate and the death motion at the damage
    /// number's time).
    held_vitals: HashMap<u32, (Option<u8>, Option<u8>)>,
    /// fx action_prints taken this frame: (action, record, message 0 main / 1 proc / 2 react).
    fx_prints: Vec<(crate::net::action::Action, usize, u8)>,
    /// Hit reactions due at their swing's hit: (when, attacker, target, outcome, scale).
    reacts: Vec<(Instant, u32, u32, u8, u8)>,
    /// A melee round's hits still to swing, by attacker: when the next starts (the last swing's end) and the hits
    /// (combat.rs on_action: retail replays the swing per record, the off hand's with its `b...` schedulers).
    rounds: HashMap<u32, (Instant, std::collections::VecDeque<Hit>)>,
    /// The spell and ability tables (dat/actions.rs), loaded at start.
    acts: Option<Arc<dat::actions::Actions>>,
    /// s2c 0x0AA / 0x0AC: learned spells, known abilities (bits).
    spells_known: Vec<u8>,
    commands_known: Vec<u8>,
    /// Recasts: spells by id (our 0x028 category 4), abilities by 0x119 timer id; 0x119 seen.
    spell_recast: HashMap<u16, Instant>,
    ability_recast: HashMap<u16, Instant>,
    recasts_seen: bool,
    /// Our cast (0x028 category 8 "ca"): its start, length in seconds and spell.
    cast_bar: Option<(Instant, f32, u16)>,
    /// We have a pet (s2c 0x068 type 4).
    pet: bool,
    /// The action menu (vita/actions.rs) while it is open.
    actmenu: Option<super::actions::Menu>,
    /// The Mog House door's exit menu.
    mogdoor: Option<myroom::Menu>,
    /// The doors' parts as they swing, on the clock from `started`.
    swings: super::doors::Swings,
    started: Instant,
    /// Since logging in or the last zoning: the zone-in we wait for.
    waiting_since: Instant,
    hud: Option<Hud>,
    /// The zone's NPC names by id (dat/npc.rs zone_names), for updates that carry none.
    npc_names: HashMap<u32, String>,
    /// What went wrong, shown while we log out because of it.
    trouble: Option<String>,
    /// The camera list the zone draws with (ZoneGpu::draw; 0 all), kept while the eye is inside an interior.
    cam_list: u32,
    /// The actors part's split since the last report: motions stepped, posing, GL (draw_actors).
    actor_parts: [Duration; 3],
    /// The input step's parts: the effects' actor list, the effects' tick, the audio's update.
    input_parts: [Duration; 3],
    /// VITA-DEBUG: the zone step's parts (summed over the status window): the quarter-resolution layer's pass (its
    /// picks' sight tests included), begin_frame, the sky.
    zone_parts: [Duration; 3],
    /// This frame's hitch record (the main loop logs it when the frame is long).
    hitch: Hitch,
    /// draw_actors' frame count (pose_every's spread) and the poses reused since the last report.
    pose_frame: u32,
    pose_skipped: u64,
    /// Characters left out by CHAR_CAP last frame.
    chars_capped: usize,
    /// Models drawn at least once, by address (Hitch.first_drawn).
    drawn_looks: std::collections::HashSet<usize>,
    /// Name plates: each actor's last line-of-sight answer (hidden behind the zone), and the HUD's frame count that
    /// spreads the rechecks (draw_hud).
    plate_sight: HashMap<u32, bool>,
    plate_frame: u32,
    places: Option<dat::names::DMsg>,
    areas: Option<dat::msg::Messages>,
    my_name: String,
    /// Our name plate's icons: 0x00A's flags, then 0x037's (client/net.rs SelfPlate), and 0x067's level sync byte.
    my_plate: crate::client::net::SelfPlate,
    /// Weapon skill files counted as on each character for the effects (FxWorld.skill); cleared at a zone drop.
    fx_skill_files: HashMap<u32, Vec<u32>>,
    /// Emotes from s2c 0x05A waiting for their actor's model and files (pump_emotes): (actor, motion index, the
    /// effects' second actor, when).
    emote_asks: Vec<(u32, u32, u32, Instant)>,
    /// Actors playing an emote: the motion set key their event_sets entry holds while it plays.
    emoting: HashMap<u32, String>,
    /// The emote files each actor last played from, for the effects' look-up of its scheduler (FxWorld.files: the
    /// job emotes' effects).
    fx_emote_files: HashMap<u32, Vec<u32>>,
    my_sync: u8,
    /// The name plate glyphs (font fontshp, client/plate.rs bytes 0x8e..0xb1) read on a thread at start: until they
    /// are in the HUD's atlas, plates show the name only.
    plate_glyphs: Option<std::sync::mpsc::Receiver<PlateGlyphs>>,
    /// Per glyph byte - 0x8e: its slot's top offset from the name's top (corner y), None not loaded.
    glyph_at: [Option<i16>; 36],
    /// The plate letters' metrics by fontshp sprite (plate_letters): advance, image w, h, offset x, y; empty until
    /// read (plates fall back to the chat font).
    plate_font: Vec<[f32; 5]>,
    /// A dead monster's plate colour ("menu    ncol" 9 once read; grey before).
    dead_plate: [u8; 4],
    /// A Config row was changed: settings.txt is written when its menu page closes.
    settings_dirty: bool,
    /// Retail's saved options (vita/gamecfg_store.rs) and whether World.cfg changed since the last save.
    gamecfg: crate::gamecfg::GameConfig,
    cfg_dirty: bool,
    /// The keyboard's focus (Num+, client/mod.rs log_focus): 0 none, 1 the chat log (held large; arrows scroll),
    /// 2 our status icons (arrows pick one, Enter cancels it if it can be, Esc leaves).
    focus: u8,
    /// The status icon picked while `focus` is 2.
    focus_cursor: usize,
    /// The keys' buttons held last frame while focused (their presses only act).
    focus_was: u32,
    /// The log's size before the focus held it large.
    focus_big: bool,
    /// The chat mode's prefix for a line typed without one (client/textcmd.rs set_chat_mode: "/say ", "/party ",
    /// "/tell Name "...), set by /chatmode; a shout goes back to `chat_prev` after one line (FUN_101adb80).
    chat_prefix: String,
    chat_prev: String,
    /// Config > Sound: a received tell plays its tone (retail's config 0x47).
    tell_sound: bool,
    /// Music and sound effects muted (volumes kept).
    muted: (bool, bool),
    /// The menu's held LEFT / RIGHT / L / R: the button and when it next repeats.
    vol_repeat: Option<(u32, Instant)>,
    /// Player trade (vita/trade.rs).
    trade: trade::Trade,
    /// The open NPC shop (vita/shop.rs).
    shop: Option<shop::Shop>,
    /// The menu's rows kept between frames, and whether they must be built again (World::menu_rows).
    rows_cache: RefCell<Option<RowsCache>>,
    rows_stale: Cell<bool>,
    /// The guild shop's window and lists (vita/guild.rs).
    guild: guild::Guild,
    /// Which linkshells are worn and their message state (vita/linkshell.rs).
    ls: linkshell::LsState,
    /// Set Bazaar: our prices, the list's state, customers (vita/bazaar.rs).
    bazaar: bazaar::Bazaar,
    /// The Search menu's query and answer (vita/search.rs).
    search: search::Search,
    /// Missions and Quests: s2c 0x056's store, the name files (vita/journal.rs).
    journal: journal::Journal,
    /// The map window (vita/map.rs).
    map: map::MapState,
    /// The gil selector while it asks for a value (vita/moneyctr.rs).
    money: Option<moneyctr::MoneyCtr>,
    /// Synthesis: the window's crystal and slots, the request, the animations (vita/synth.rs).
    synth: synth::Synth,
    /// s2c 0x01C: each container's ItemNum (1 + its size; 0 before the packet).
    inv_max: [u8; 18],
    /// The inventory's list order and its sort (vita/itemsort.rs).
    item_view: itemsort::ItemView,
    /// The Emotes page's Motion box: emotes go out as "/<emote> motion" (motion only).
    emote_motion: bool,
    /// 0x0DF: (hp, mp, tp, hp%, mp%).
    vitals: Option<(u32, u32, u32, u8, u8)>,
    /// The party / alliance roster (client/party.rs: s2c 0x0C8 / 0x0DD / 0x0E2 / 0x0DF), and whether a member with
    /// no name has asked c2s 0x076 for the list since the last table (client/mod.rs party_asked).
    party: crate::client::party::Roster,
    party_asked: bool,
    /// s2c 0x0DC: a pending invitation (alliance, inviter's name) until answered or the roster changes.
    invite: Option<(bool, String)>,
    /// s2c 0x076: the other party members' status icons (0xffff none), by character id, in the server's order.
    party_buffs: HashMap<u32, [u16; 32]>,
    /// 0x061: ((main job, level), (sub job, level)).
    jobs: Option<((u8, u8), (u8, u8))>,
    /// Our items (s2c 0x01C / 0x01E / 0x01F / 0x020 / 0x050; client/items.rs Inventory): (container, index) ->
    /// (id, count, 0x020's extdata), equipment slot -> (container, index), and the key item bits (0x055, tables
    /// 0..7).
    inv: std::collections::BTreeMap<(u8, u8), (u16, u32, Option<[u8; 24]>)>,
    /// Each slot's lock byte (0x01F / 0x020 LockFlg; 0 = free, left out): a locked stack can't be dropped.
    inv_locks: HashMap<(u8, u8), u8>,
    equip: [Option<(u8, u8)>; 16],
    key_items: Vec<u32>,
    /// The key items' seen bits (0x055; ours marked by c2s 0x064 added) and retail's ten categories (keyitems.rs
    /// categories: each '-' row of the key item table closes the entries before it, titled by its name).
    ki_seen: Vec<u32>,
    ki_cats: Vec<(String, Vec<(u16, String)>)>,
    /// Item records read (the file is read per record): by id.
    item_recs: std::cell::RefCell<HashMap<u16, Option<Arc<dat::items::Item>>>>,
    /// What the item info window needs (texts, augment tables), and the window shown: its item (container,
    /// index, id), the built lines and the page (L / R turn it).
    item_texts: ItemTexts,
    /// Each stepping actor's last foot heights (footsteps), and the steps played since the last status line.
    feet: HashMap<u32, [f32; 4]>,
    /// Each stepping actor's last foot contact in its own frame (actor_matrix without scale) and the floor normal
    /// under it (client/mod.rs contacts: fx foot /
    /// floor, where a step's dust starts).
    contacts: HashMap<u32, (Vec3, Vec3)>,
    /// The model file each actor last stepped with: a rider and its chocobo / mount share the actor's id here, so a
    /// change (on foot, on a chocobo, on mount N) empties its footstep folder (fx forget_steps), as retail's new
    /// animal actor starts without one.
    step_models: HashMap<u32, Option<u32>>,
    step_count: u32,
    /// Sound effects started by the effects since the last status line: se number -> times.
    se_started: std::collections::BTreeMap<u32, u32>,
    item_info: RefCell<Option<((u8, u8, u16, bool, u32), Rc<crate::client::iteminfo::Info>)>>,
    /// The same for the worn item shown beside an Equip row (its own cache, so the two don't rebuild each frame).
    /// (Two: a full ear / ring pair shows both.)
    item_info_worn: [RefCell<Option<((u8, u8, u16, bool, u32), Rc<crate::client::iteminfo::Info>)>>; 2],
    /// The worn items' icons (INFO_ICON_WORN + k).
    info_icon_worn: [std::cell::Cell<Option<(u16, u32)>>; 2],
    info_page: std::cell::Cell<usize>,
    /// The item whose icon is in the atlas as INFO_ICON (its id and tint).
    info_icon: std::cell::Cell<Option<(u16, u32)>>,
    /// s2c 0x061 whole, for the Status panel.
    stats: Option<crate::client::items::CharStats>,
    /// The emote names, sorted (the Communication page).
    emote_list: Vec<String>,
    refused: bool,
    /// The last zone-in, for the zone name's banner.
    banner_at: Option<Instant>,
    logout_at: Option<Instant>,
    /// Shutdown (or a script's test.quit) asked for the logout: the app ends after it, not back to the lobby.
    shutdown: bool,
    /// While no zone is shown (logging in, zoning): START held this long logs out (in the world, the menu's /logout).
    start_held: Option<Instant>,
    /// This hold of START has done its action.
    start_used: bool,
    /// The START menu, the keyboard dialog, and the lines sent before (ux0:data/vana-client/history.txt).
    menu: Option<Menu>,
    ime: Option<Ime>,
    /// test.keyboard's text for the keyboard being closed.
    ime_answer: Option<String>,
    history: Vec<String>,
    /// When we asked to go to our home point (KO'd).
    home_at: Option<Instant>,
    /// Frames we were drawn in since the last report.
    me_drawn: u32,
    battle: Option<BattleText>,
    /// Knockback rows by level (dat::tables::knockback).
    knock_table: [[f32; 3]; 8],
    /// The FPS counter's (shown value, frames counted, since): frames over each half second, drawn top right.
    fps: (f32, u32, Instant),
    /// Our status icons (0x037, 0xffff none) and the 0x063 sub 9 copy with their end times (client/buffs.rs).
    buffs: [u16; 32],
    buff_timers: Option<([u16; 32], [u32; 32])>,
    /// The server's freeze flag (0x037 flags1 bit 13).
    frozen: bool,
    /// The game clock: 0x00A GameTime (Earth seconds since the Vana'diel epoch) and when it came.
    clock: Option<(u32, Instant)>,
    /// The zone's weather (0x00A, s2c 0x057) and this frame's fog, draw distance and clear colour (update_atmos).
    weather: u16,
    /// Weather changes blending in (client/mod.rs weather_chain): number, when, seconds (0: at once).
    weather_chain: Vec<(u16, Instant, f32)>,
    /// Forced from the menu (this client only) until the menu's "Server's" or the next zone-in.
    forced_weather: Option<u16>,
    /// The weather badges drawn into the HUD's icon atlas (usgaiji 0..8): their size in pixels.
    weather_badges: [Option<Option<(u32, u32)>>; 8],
    atmos: Atmos,
    /// The zone's and interior's point lights lit this frame, by key (update_points).
    points: HashMap<u32, PointLight>,
    /// The ships (0x00E SubKind 4: vita/ships.rs).
    ships: super::ships::Ships,
    /// The effects (the shared fx/: zone and weather generators so far) and their CPU update and drawing
    /// (render/vita/effects.rs); a fresh manager each zone-in. Sums for the status line: update us, draw us,
    /// elements drawn, particles, frames.
    effects: crate::fx::Effects,
    fx_gl: crate::render::effects::EffectsGl,
    fx_sum: [u64; 5],
    /// Weather effects level (the START menu; menu::WEATHER_LEVELS: retail's Misc. setting 0x3b is density 1 / 0)
    /// Per session. (The weather is always drawn at quarter resolution in weathers that fall or blow.)
    weather_fx: u8,
    /// First-person view (client/camera.rs first_person: L3, the debug menu, script `firstperson`): the eye at our
    /// head, turned with our facing, so !pos (facing 0) gives the same view each time (user, 2026-12-09).
    first_person: bool,
    /// Its eased look offsets (pitch, yaw: the right stick's, springing back) and the eye's height over our feet
    /// (from our pose's point 12 or 6, as the desktop).
    fp_look: (f32, f32),
    fp_height: f32,
    /// Riding (client/ride.rs look_height, FUN_1001ee60): the rider's riding box height plus the mount's camera add;
    /// the third-person camera looks at 0.6 of it (else 1.5 above our feet). Set as we are drawn.
    ride_look: Option<f32>,
    /// LOCK-ON (retail's key function, numpad * / H on the PC; R3 here, script `lockon`): the camera and our facing
    /// held on the target (client/target.rs step_camera / locked_step).
    lock: Option<Lock>,
    /// Our attach point 13's height over our feet (posed, every frame we are drawn): the lock's look.
    lock_mid: f32,
    /// Last frame's drawn characters as (feet, height, width): they hide a lens flare's light (retail counts sky pixels of
    /// the scene's depth, which they cover).
    bodies: Vec<(Vec3, f32, f32)>,
    /// The settings' field of view (degrees), for the lock's distances.
    fov_deg: f32,
    /// client/ride.rs Phase::Mounting (FUN_1008b460 state 0xe) per rider on a mount: ticks waited hidden, then the
    /// load fade's progress (None while hidden).
    mounting: HashMap<u32, (f32, Option<f32>)>,
    /// A script's `stats`: the status lines this frame, their window restarted.
    stats_now: bool,
    /// A test spot picked (vita/spots.rs): its facing, put on us when the server places us there; then its
    /// measurement (label, placed at, stage: 0 settling, 1 measuring).
    spot_face: Option<u8>,
    spot_label: String,
    spot_measure: Option<(Instant, u8)>,
    /// The last chat call's start (one at a time).
    call_at: Option<Instant>,
    /// The Auto level's frame-rate controller (menu::AutoWeather), and the last frame's wait in end_frame (GPU finish
    /// + vsync: long when the GPU made the frame late).
    weather_auto: super::menu::AutoWeather,
    /// Auto scene resolution's controller (menu::SceneAuto), used while menu::SCENE_MODE is an Auto.
    scene_auto: super::menu::SceneAuto,
    last_swap: f32,
    /// A non-finite env has been logged once (update_atmos keeps the last good one).
    atmos_bad: bool,
    /// Our clock set from the menu: minutes added to the server's (vana_minute), until "Server's".
    time_offset: Option<f32>,
    /// The eased light (dat::weather::LightEase) and its 2-tick step clock.
    light_ease: dat::weather::LightEase,
    /// The zone's area environments (dat::weather::ZoneWeather.areas): each one's eased light and its Atmos this
    /// frame by area 4cc (scenery placements with that area are lit by it), and the zone they are for.
    area_ease: HashMap<u32, dat::weather::LightEase>,
    area_atmos: HashMap<u32, Atmos>,
    area_zone: u16,
    light_acc: f32,
    light_at: Option<Instant>,
    /// The 32 x 32 status icon file (language slot 0x3a: English file 87), read at start.
    status_file: Option<Vec<u8>>,
    /// Effect files' own motion chunks by file, parsed once and kept for the run (most TP move files have none:
    /// they play the monster's own motions).
    fx_anims: HashMap<u32, &'static [Animation]>,
    /// Finishes' effect file plans by file (None: nothing for the caster), read on the fx-plans thread; the files
    /// asked for; finishes waiting for theirs (played when they come within FX_WAIT_MAX, else dropped).
    fx_plans: HashMap<u32, Option<FxPlan>>,
    fx_plan_jobs: (Sender<u32>, Receiver<(u32, Option<FxPlan>, f32)>),
    /// The item-recs thread (spawn_item_recs) and the ids asked of it.
    item_jobs: (Sender<u16>, Receiver<(u16, Option<dat::items::Item>)>),
    item_asked: std::collections::HashSet<u16>,
    fx_plan_asked: std::collections::HashSet<u32>,
    fx_waiting: Vec<(Instant, crate::net::action::Action)>,
    /// An action's steps' times (ms), logged when the whole took over HITCH.
    act_ms: Vec<(&'static str, f32)>,
    /// The game's settings, at their defaults (the log colours).
    cfg: crate::gamecfg::Values,
    /// The USB keyboard (vita/keyboard.rs): retail's key layer and the typed chat line.
    keyboard: super::keyboard::Keyboard,
    /// This frame's target key (F1..F12), for press (which has the view for "nearest").
    key_target: Option<super::keyboard::TargetKey>,
    /// Autorun (World::autorun_frame) and its world-space way (zero until the first move).
    autorun: bool,
    autorun_dir: Vec3,
    log: Log,
    /// The target's entity id.
    target: Option<u32>,
    /// The buttons held last frame (presses are the new ones).
    pad_was: u32,
    my_race: u8,
    /// The running event, and one the server started that waits for the zone.
    event: Option<Event>,
    /// Cutscene staging (vita/cutscene.rs): the events' scheduler tasks, camera, fades and bound actors' bodies. It
    /// outlives an event, as retail's scheduler tasks do (a fade started near the end runs on).
    stage: super::cutscene::Stage,
    /// Scheduler ops 0x29 / 0x2a / 0xa0 (fx ColorOp) on actors no event binds: the model colour's alpha (0x80 =
    /// opaque) and fades toward a target (target, step a tick, ticks left), as Stage's. A worm's `ini1` takes it to 0
    /// once it has sunk, its `init` brings it back up. Drawn, targeted and plated by it (World::actor_alpha).
    colour_alpha: HashMap<u32, f32>,
    colour_fades: HashMap<u32, (f32, f32, f32)>,
    /// The motions of the sub-animation schedulers model_inits started: (actor, ticks until it plays, motion, stays
    /// on its last frame).
    sub_plays: Vec<(u32, f32, dat::sched::Motion, bool)>,
    /// An event area's scene being read off the main thread (World::switch_area): which scene, its result.
    area_loading: Option<(u16, Receiver<Result<AreaParts>>)>,
    /// The event is done but held (World::run_event) while its swap back to the zone's scene loads.
    event_ending: bool,
    /// Event motion files (ops 0x5b / 0x66) by actor: the set key (World.sets) played from instead of the battle set
    /// while the event runs.
    event_sets: HashMap<u32, String>,
    event_pending: Option<EventStart>,
    /// The pending event's wait for its bound actors (client/event.rs actors_ready): since when, the indexes asked
    /// for with c2s 0x016, the re-ask timer in ticks.
    event_wait: Option<(Instant, HashSet<u16>, f32)>,
    /// Event scripts and dialogue by file zone (event::Files), the current zone's read at zone-in off the main
    /// thread (event_prefetch), others on first use.
    event_files: HashMap<u16, Arc<event::Files>>,
    event_prefetch: Option<(u16, Receiver<event::Files>)>,
    /// The event VM's memory, kept between events.
    event_mem: crate::event_vm::Memory,
}

/// Where a point lands on the screen, None behind the camera or past `margin` (1.0 = the screen's edge, NDC).
fn to_screen(vp: &Mat4, p: Vec3, margin: f32) -> Option<(f32, f32)> {
    let (sw, sh) = (render::W as f32, render::H as f32);
    let c = *vp * p.extend(1.0);
    if c.w <= 0.1 {
        return None;
    }
    let n = c.truncate() / c.w;
    (n.x.abs() <= margin && n.y.abs() <= margin).then(|| ((n.x + 1.0) * 0.5 * sw, (1.0 - n.y) * 0.5 * sh))
}

/// The top of a character's head, a little above it (y is down).
fn head_of(m: &Model, pos: Vec3, size: u8) -> Vec3 {
    pos + Vec3::new(0.0, m.top * m.ch.scale(size) - 0.3, 0.0)
}

/// A player look table (0x00A, 0x00D, 0x051) as a look: range 0xFFFF makes slot 0 one model id (client/mod.rs
/// look_source / look_from).
fn look_of(tbl: [u16; 9]) -> NpcLook {
    if tbl[8] == 0xFFFF {
        return NpcLook::Model(tbl[0]);
    }
    let id = |i: usize| tbl[i] & 0x0FFF;
    NpcLook::Equipped(Look {
        race: (tbl[0] >> 8) as u8,
        face: tbl[0] & 0xFF,
        head: id(1),
        body: id(2),
        hands: id(3),
        legs: id(4),
        feet: id(5),
        main: id(6),
        sub: id(7),
        range: id(8),
    })
}

fn face_of(dir: u8) -> f32 {
    dir as f32 / 256.0 * std::f32::consts::TAU
}

use crate::client::actmenu::cmd;

/// Call for Help is not offered on the Vita yet (its row only swaps in from Disengage).
fn cmd_call_help() -> u8 {
    cmd::CALL_HELP
}

/// 60 Hz ticks as a duration.
fn ticks(t: u32) -> Duration {
    Duration::from_secs_f32(t as f32 / 60.0)
}

/// client/mod.rs dir_from_forward: 0 east, 64 south, 128 west, 192 north.
fn dir_from_forward(f: Vec3) -> u8 {
    let theta = (-f.z).atan2(f.x);
    ((theta / std::f32::consts::TAU * 256.0).rem_euclid(256.0)) as u8
}

/// Eases an angle toward another the short way round, `k` of the gap.
fn ease_angle(from: f32, to: f32, k: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let d = (to - from + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI;
    from + d * k
}

/// Model space faces +x (client/mod.rs actor_matrix): placed at `pos` facing `face`, scaled.
fn actor_matrix(pos: Vec3, face: f32, scale: f32) -> Mat4 {
    let f = Vec3::new(face.cos(), 0.0, -face.sin());
    Mat4::from_cols(f.extend(0.0), Vec3::Y.extend(0.0), f.cross(Vec3::Y).extend(0.0), pos.extend(1.0))
        * Mat4::from_scale(Vec3::splat(scale))
}

/// What the interface sounds follow: each menu's (depth, cursor) while open, an event choice's cursor, the target.
#[derive(Clone, Copy, PartialEq)]
struct UiSnap {
    menu: Option<(usize, usize)>,
    act: Option<(usize, usize)>,
    door: Option<(usize, usize)>,
    choice: Option<usize>,
    target: Option<u32>,
    /// The gil selector is up.
    money: bool,
}

/// The interface sound for a change (audio::Ui; client/mod.rs plays the same ids): a menu opened (START menu and door
/// menu 0014, the action menu 0011), closed or a page back (CIRCLE: cancel 0003, else the pick 0002), a page deeper
/// or a row chosen in place (0002), the cursor moved (0001), the gil selector closed (0002 / 0003); a target set (0009), switched (0010), cleared (0003).
fn ui_sound(a: &UiSnap, b: &UiSnap, pressed: u32) -> Option<crate::audio::Ui> {
    use crate::audio::Ui;
    let back = pressed & button::CIRCLE != 0;
    let pick = pressed & button::CROSS != 0;
    let menu = |x: Option<(usize, usize)>, y: Option<(usize, usize)>, opened: Ui| match (x, y) {
        (None, Some(_)) => Some(opened),
        (Some(_), None) => Some(if back { Ui::Cancel } else { Ui::Select }),
        (Some(p), Some(q)) if q.0 > p.0 => Some(Ui::Select),
        (Some(p), Some(q)) if q.0 < p.0 => Some(Ui::Cancel),
        (Some(p), Some(q)) if q.1 != p.1 => Some(Ui::Cursor),
        (Some(_), Some(_)) if pick => Some(Ui::Select),
        _ => None,
    };
    // The gil selector: nothing on its arrows (FUN_10140bc0), the pick or cancel when it closes.
    if a.money && !b.money {
        return Some(if back { Ui::Cancel } else { Ui::Select });
    }
    menu(a.menu, b.menu, Ui::Open)
        .or_else(|| menu(a.act, b.act, Ui::ActionMenu))
        .or_else(|| menu(a.door, b.door, Ui::Open))
        .or_else(|| match (a.choice, b.choice) {
            (Some(_), None) => Some(if back { Ui::Cancel } else { Ui::Select }),
            (Some(p), Some(q)) if p != q => Some(Ui::Cursor),
            _ => None,
        })
        .or_else(|| match (a.target, b.target) {
            (None, Some(_)) => Some(Ui::Target),
            (Some(p), Some(q)) if p != q => Some(Ui::Switch),
            (Some(_), None) if back => Some(Ui::Cancel),
            _ => None,
        })
}

impl World {
    /// Handles one event; true when we are logged out.
    fn event(&mut self, e: NetEvent) -> Result<bool> {
        // An event may change what a menu row shows (the bag, a list, the party); not the frequent ones (positions,
        // actions, battle and chat lines, schedulers, emotes): what rows take from those is picked up within
        // ROWS_MAX_AGE.
        let frequent = matches!(
            e,
            NetEvent::Entity(_)
                | NetEvent::Action(_)
                | NetEvent::Battle(_)
                | NetEvent::Chat { .. }
                | NetEvent::Scheduler { .. }
                | NetEvent::Emote { .. }
                | NetEvent::Wpos { .. }
        );
        if !frequent {
            self.rows_stale.set(true);
        }
        match e {
            NetEvent::ZoneIn {
                zone,
                pos,
                dir,
                char_id,
                index,
                name,
                look,
                motion,
                event,
                scene,
                myroom,
                send_count,
                game_time,
                weather,
                music,
                plate,
                ..
            } => {
                self.my_plate = plate;
                self.clock = Some((game_time, Instant::now()));
                // The zone's music slots (client/mod.rs: 0x00A MusicNum; the Mog House's slot 6).
                self.music.zone_in(music);
                if myroom.is_some() {
                    self.music.myroom();
                }
                log::info!("zone music {music:?}");
                self.weather = weather;
                // A forced weather ends with the zone (console run 050: Sunshine forced in Port Jeuno hid Qufim's
                // thunder and its badge; the next zone may not have that weather at all).
                if let Some(f) = self.forced_weather.take() {
                    log::info!("weather forced {f} ended by the zone change");
                }
                self.weather_chain = vec![(weather, Instant::now(), 0.0)];
                self.res_rdy = ResRdy { send_count, ..ResRdy::default() };
                log::info!(
                    "zone-in: {name} in zone {zone} ({}) at ({:.1}, {:.1}, {:.1})",
                    self.area(zone),
                    pos[0],
                    pos[1],
                    pos[2]
                );
                if let Some(r) = &myroom {
                    log::info!("Mog House: map {:#x}, floor {}, exit bit {}", r.map, r.floor + 1, r.exit_bit);
                }
                self.myroom = myroom;
                if self.my_name != *name {
                    self.load_cfg(&name);
                }
                self.my_name = name.clone();
                self.my_race = (look[0] >> 8) as u8;
                self.banner_at = Some(Instant::now());
                // The log's "=== Area: ... ===" line (group 10 0x62 in the desktop's area_line).
                let area = format!("=== Area: {} ===", self.area(zone));
                self.print(&area, [0x80; 4]);
                if self.zone.as_ref().is_none_or(|z| z.id != zone || z.scene != scene)
                    && let Err(e) = self.load_zone(zone, scene)
                {
                    // Most likely its DAT is not on the card yet: say so and log out rather than quit while logged in.
                    log::error!("zone {zone}: {e:#}");
                    self.trouble = Some(format!("Can't load {} (zone {zone}): logging out", self.area(zone)));
                    self.logout();
                    return Ok(false);
                }
                let mut p = Vec3::from(pos);
                if let Some(z) = &self.zone
                    && let Some(y) = z.ground.snap(p.x, p.z, p.y)
                {
                    p.y = y;
                }
                let look = self.request(look_of(look));
                self.party.refresh_self(char_id, index, &name, zone);
                self.me = Some(Me {
                    id: char_id,
                    pos: p,
                    prev: p,
                    acc: 0.0,
                    drawn: p,
                    dir,
                    face: face_of(dir),
                    motion,
                    look: Some(look),
                    anim: Anim::default(),
                    ride_anim: Anim::default(),
                    mount: 0,
                    index,
                    moving: false,
                    move_acc: 0.0,
                    push: None,
                    staged: None,
                });
                // The camera behind us.
                let f = Vec3::new(face_of(dir).cos(), 0.0, -face_of(dir).sin());
                self.cam.yaw = f.z.atan2(f.x);
                if let Ok(mut me) = self.net.me.lock() {
                    me.pos = p.to_array();
                    me.dir = dir;
                }
                self.spot_arrived();
                self.zone_line_at = None;
                // A zone-in that carries an event (a cutscene on arrival) runs it now the zone is here.
                if let Some(s) = event {
                    self.event_pending = Some(s);
                }
                // Retail's zone-in asks for our stats (FUN_10093db0's c2s 0x061): the 0x061 answer has our jobs.
                let _ = self.net.commands.send(NetCommand::StatusRequest(0));
            }
            NetEvent::Zoning => {
                log::info!("zoning");
                // A zone change ends a logout under way on the server (run 011: a GM warp out of a zone that failed
                // to load cancelled it, and our 45 s timer then quit with the character still in the game).
                if self.logout_at.take().is_some() {
                    log::info!("zoning cancels the logout");
                }
                self.trouble = None;
                if let Some(e) = self.event.take() {
                    log::info!("zoning drops event {:#x}", e.start.event);
                    self.event_mem = e.memory();
                }
                self.event_pending = None;
                self.event_ending = false;
                if !self.stage.plain() {
                    log::info!("zoning clears the event's screen fade {:?}", self.stage.multiply());
                }
                self.stage.clear_screen();
                self.area_loading = None;
                self.stage.area_busy = false;
                self.waiting_since = Instant::now();
                self.zone = None;
                self.me = None;
                self.set_target(None);
                self.actors.clear();
                self.ships.clear();
                self.uploads.clear();
                self.models.clear();
                self.looks.clear();
                // The effects hold the old zone's library and every actor's files: freed now, before the next zone's
                // collision needs the room (console run 072: West Altepa after Zi'Tah went without collision, 78 MiB
                // still in use here). new_effects makes the next zone's.
                // The old effects' voices (a looping one never ends otherwise: console run 074, sound 2323 from West
                // Adoulin playing on in West Altepa): faded out; the ambient loop and music (handles from 0xffffff00)
                // change with the zone themselves.
                if let Some(a) = self.audio.as_mut() {
                    for h in a.alive().into_iter().filter(|&h| h < 0xffff_ff00) {
                        a.voice_stop(h, 15);
                    }
                }
                self.effects = crate::fx::Effects::new();
                self.fx_gl.clear();
                self.fx_skill_files.clear();
                self.emote_asks.clear();
                self.emoting.clear();
                self.fx_emote_files.clear();
                // PCs' battle motion sets, one per weapon combination seen: reloaded on the next engage.
                let sets = self.sets.len();
                self.sets.clear();
                // The old zone's event scripts and dialogue (load_zone cleared them only after the new zone's
                // collision was built: console run 073, Ru'Hmet without collision after Zi'Tah).
                self.event_files.clear();
                self.event_prefetch = None;
                // Caches that would otherwise sit in the middle of the next zone's big blocks (console run 246's heap
                // map): the loader's sound effects, the event scheduler files, the NPC names (read before the next
                // scene now, so they land low).
                if let Some(a) = self.audio.as_mut() {
                    a.forget_effects();
                }
                self.stage.forget_files();
                self.npc_names = HashMap::new();
                self.colour_alpha.clear();
                self.colour_fades.clear();
                self.held_vitals.clear();
                self.sub_plays.clear();
                log::info!("zone dropped ({sets} battle sets freed); {}", super::heap_line());
                (self.autorun, self.autorun_dir) = (false, Vec3::ZERO);
            }
            NetEvent::Entity(u) => {
                if u.king && u.kind == EntityKind::Npc {
                    self.res_rdy.kings.insert(u.id);
                }
                let my_id = self.me.as_ref().map_or(0, |m| m.id);
                if u.id == my_id {
                    if let Some(tbl) = u.look {
                        let key = self.request(look_of(tbl));
                        if let Some(me) = &mut self.me {
                            me.look = Some(key);
                        }
                    }
                    return Ok(false);
                }
                if u.despawn {
                    if self.actors.remove(&u.id).is_some() {
                        self.effects.forget_actor(u.id);
                    }
                    self.colour_alpha.remove(&u.id);
                    self.colour_fades.remove(&u.id);
                    self.held_vitals.remove(&u.id);
                    self.emoting.remove(&u.id);
                    self.fx_emote_files.remove(&u.id);
                    self.sub_plays.retain(|p| p.0 != u.id);
                    self.ships.remove(&mut self.effects, u.id);
                    if self.target == Some(u.id) {
                        self.set_target(None);
                    }
                    return Ok(false);
                }
                let look = match (u.npc, u.look) {
                    (Some(npc), _) => Some(self.request(npc)),
                    (None, Some(tbl)) => Some(self.request(look_of(tbl))),
                    _ => None,
                };
                let fresh = !self.actors.contains_key(&u.id);
                let hold = !fresh && self.hit_waiting(u.id);
                let a = self.actors.entry(u.id).or_insert_with(|| Actor {
                    kind: u.kind,
                    name: String::new(),
                    target: Vec3::ZERO,
                    drawn: Vec3::ZERO,
                    placed: false,
                    dir: u.dir,
                    face: face_of(u.dir),
                    motion: u.motion,
                    look: None,
                    anim: Anim::default(),
                    no_plate: false,
                    server_hidden: false,
                    untargetable: false,
                    object: false,
                    index: u.index,
                    hpp: 100,
                    mob: false,
                    claim: 0,
                    target_off: false,
                    named: false,
                    plural: false,
                    female: false,
                    ride_anim: Anim::default(),
                    door: 0,
                    door_state: None,
                    remain: 0.0,
                    counter: u.counter,
                    moved: 0.0,
                    mount: u.ride.map_or(0, |r| r.mount),
                    grounded: u.ground,
                    server_y: u.pos.map_or(0.0, |p| p[1]),
                    raw_y: u.pos.map_or(0.0, |p| p[1]),
                    look_kind: u.look_kind,
                    sub: [0, 8, 0],
                    sub_prev: 8,
                    sub_flag: false,
                    init_done: false,
                    gens_off: false,
                    marks: Default::default(),
                    plate_extra: Default::default(),
                    monstrosity: 0,
                    sync: 0,
                });
                if let Some(m) = u.marks {
                    a.marks = m;
                }
                if let Some(p) = u.plate {
                    a.plate_extra = p;
                }
                if let Some((_, _, m)) = u.radar {
                    a.monstrosity = m;
                }
                if let Some(s) = u.sub_anim {
                    a.sub[0] = s;
                }
                if let Some(f) = u.sub_flag {
                    a.sub_flag = f;
                }
                a.index = u.index;
                if let Some(r) = u.ride {
                    a.mount = r.mount;
                }
                if let Some(h) = u.hpp {
                    if hold {
                        self.held_vitals.entry(u.id).or_default().0 = Some(h);
                    } else {
                        a.hpp = h;
                    }
                }
                if let Some(m) = u.mob {
                    a.mob = m;
                }
                if let Some(c) = u.claim {
                    a.claim = c;
                }
                if let Some(t) = u.target_off {
                    a.target_off = t;
                }
                if let Some((named, plural)) = u.name_flags {
                    (a.named, a.plural) = (named, plural);
                }
                if let Some(male) = u.male {
                    a.female = !male;
                }
                // Its own name, or for a listed NPC the zone list's (else "NPC").
                if let Some(n) = u.name_for(&self.npc_names) {
                    a.name = n.to_string();
                }
                if let Some((_, b3)) = u.hp_bits {
                    a.no_plate = b3;
                }
                if u.mask & 7 != 0 {
                    a.server_hidden = u.status & 6 != 0;
                }
                if let Some(t) = u.untargetable {
                    a.untargetable = t;
                }
                if u.kind == EntityKind::Npc {
                    let model_object = |m: u16| matches!(m, 0x32..=0x3b | 0x32e..=0x331 | 0x3c0..=0x3c9 | 0x737..=0x746 | 0x974..=0x97d | 0x9ba..=0x9c3);
                    a.object |= matches!(u.look_kind, 2..=4)
                        || (u.look_kind == 0 && matches!(u.npc, Some(NpcLook::Model(m)) if model_object(m)));
                }
                if look.is_some() {
                    a.look = look;
                }
                // Fields outside this update's mask are zero, not news (client/mod.rs's entity update).
                if !fresh {
                    if u.pos.is_some() {
                        (a.motion.speed, a.motion.speed_base) = (u.motion.speed, u.motion.speed_base);
                    }
                    if u.hpp.is_some() {
                        if hold {
                            self.held_vitals.entry(u.id).or_default().1 = Some(u.motion.status);
                        } else {
                            a.motion.status = u.motion.status;
                        }
                    }
                    if u.mask & 0x04 != 0 {
                        a.motion.graph_size = u.motion.graph_size;
                    }
                }
                if let Some(d) = u.door {
                    a.door = d;
                }
                if let Some(p) = u.pos {
                    a.target = Vec3::from(p);
                    (a.server_y, a.grounded) = (p[1], u.ground);
                    a.dir = u.dir;
                    // FUN_1008b610: slide over the counter's delta + 8 ticks (a smaller counter restarts it).
                    let c = u.counter;
                    a.remain = if c < a.counter { c } else { c - a.counter } as f32 + 8.0;
                    a.counter = c;
                    if !a.placed || (a.target - a.drawn).length() > SNAP {
                        a.drawn = a.target;
                        a.raw_y = p[1];
                        a.face = face_of(u.dir);
                        a.placed = true;
                        a.remain = 0.0;
                    }
                }
                self.door_state(u.id);
                if let Some(ship) = u.ship {
                    let state = self.actors.get(&u.id).map_or(u.motion.status, |a| a.motion.status);
                    let pose = u.pos.map(|p| (Vec3::from(p), face_of(u.dir)));
                    let hidden = (u.mask & 7 != 0).then_some(u.status & 2 != 0);
                    let now = self.vana_secs();
                    self.ships.update(&self.index, &self.keys, &mut self.effects, now, u.id, ship, state, pose, hidden);
                }
            }
            // The zone's weather changing (s2c 0x057), as client/mod.rs: FUN_101874f0 makes a new weather object
            // only for a new number; it blends from the current mix over the change's time (a Vana'diel minute is
            // 2.4 s), at once with none (the chain goes).
            NetEvent::Music { slot, id } => self.music.set_slot(slot, id),
            NetEvent::Item { container, index, id, count, ext, lock, price } => {
                if container == 0 {
                    self.bazaar_item(index, id, price);
                }
                if lock == 0 {
                    self.inv_locks.remove(&(container, index));
                } else {
                    self.inv_locks.insert((container, index), lock);
                }
                if container == 0 {
                    self.view_set(index, id);
                }
                if id == 0 {
                    self.inv.remove(&(container, index));
                } else {
                    // 0x01F carries no extdata: the same item keeps what 0x020 gave.
                    let ext = ext.or_else(|| self.inv.get(&(container, index)).filter(|s| s.0 == id).and_then(|s| s.2));
                    self.inv.insert((container, index), (id, count, ext));
                    // Its record read ahead, off the main thread (spawn_item_recs).
                    if !self.item_recs.borrow().contains_key(&id) && self.item_asked.insert(id) {
                        let _ = self.item_jobs.0.send(id);
                    }
                }
            }
            // The LockFlg (@0xa) marks a stack in use (synthesis, trade, bazaar): it can't be dropped then.
            NetEvent::ItemNum { container, index, count, lock } => {
                if lock == 0 {
                    self.inv_locks.remove(&(container, index));
                } else {
                    self.inv_locks.insert((container, index), lock);
                }
                if count == 0 {
                    self.inv.remove(&(container, index));
                    if container == 0 {
                        self.view_drop(index);
                    }
                } else if let Some(s) = self.inv.get_mut(&(container, index)) {
                    s.1 = count;
                }
            }
            NetEvent::Equip { slot, index, container } => {
                if let Some(e) = self.equip.get_mut(slot as usize) {
                    *e = (index != 0).then_some((container, index));
                }
            }
            NetEvent::EquipClear => self.equip = [None; 16],
            NetEvent::KeyItems { table, bits, seen } if table <= 7 => {
                let at = table as usize * 16;
                self.key_items[at..at + 16].copy_from_slice(&bits);
                for (k, s) in seen.iter().enumerate() {
                    self.ki_seen[at + k] |= s;
                }
            }
            NetEvent::Weather(w, minutes) => {
                let secs = minutes as f32 * 2.4;
                if self.forced_weather.is_none() && self.weather_chain.last().is_none_or(|c| c.0 != w) {
                    log::info!("weather {} -> {w} ({}) over {secs:.1} s", self.weather, dat::weather::weather_tag(w));
                    if secs <= 0.0 {
                        self.weather_chain.clear();
                    }
                    self.weather_chain.push((w, Instant::now(), secs));
                    self.effects.set_weather(dat::weather::weather_tag(w), secs);
                }
                self.weather = w;
            }
            NetEvent::SelfLook(tbl) => {
                let key = self.request(look_of(tbl));
                if let Some(me) = &mut self.me {
                    me.look = Some(key);
                }
            }
            NetEvent::SelfStatus { speed, status, icons, plate, ride, .. } => {
                if let Some(me) = &mut self.me {
                    me.mount = ride.1;
                }
                self.frozen = plate.frozen;
                self.my_plate = plate;
                if icons != self.buffs {
                    let has = |l: &[u16; 32], id: u16| l.contains(&id);
                    let gained: Vec<u16> =
                        icons.iter().copied().filter(|&i| i != 0xffff && !has(&self.buffs, i)).collect();
                    let lost: Vec<u16> =
                        self.buffs.iter().copied().filter(|&i| i != 0xffff && !has(&icons, i)).collect();
                    log::info!("status icons: +{gained:?} -{lost:?}");
                    self.buffs = icons;
                }
                let mut was = None;
                if let Some(me) = &mut self.me {
                    (me.motion.speed, me.motion.speed_base) = speed;
                    if me.motion.status != status {
                        was = Some(me.motion.status);
                    }
                    me.motion.status = status;
                }
                if status != 1 {
                    self.battle_target = None;
                }
                if let Some(was) = was {
                    log::info!("our status: {was} -> {status}");
                    // Healing (33) ended during a logout: the server cancelled it.
                    if was == 33 && self.logout_at.is_some() {
                        log::info!("the logout was cancelled");
                        self.logout_at = None;
                        self.print("The logout was cancelled.", [0x80, 0x80, 0x40, 0x80]);
                    }
                    if !matches!(status, 2 | 3) {
                        self.home_at = None;
                    }
                    // Up again after a KO: the stats request at the zone-in went unanswered while we were dead (run
                    // 014: no jobs in the panel), so ask again.
                    if matches!(was, 2 | 3) && !matches!(status, 2 | 3) {
                        let _ = self.net.commands.send(NetCommand::StatusRequest(0));
                    }
                }
            }
            NetEvent::Vitals { hp, mp, tp, hpp, mpp } => self.vitals = Some((hp, mp, tp, hpp, mpp)),
            NetEvent::CharStats(s) => {
                self.jobs = Some((s.main, s.sub));
                self.stats = Some(s);
            }
            NetEvent::Chat { kind, attr, data, from, text } => self.on_chat(kind, attr, data, &from, &text),
            // s2c 0x067 kind 2 on us: whose Mog House we are in and whether its 2F is unlocked (client/mod.rs).
            NetEvent::CharSync { id, sync, .. } if id != self.my_id() => {
                if let Some(a) = self.actors.get_mut(&id) {
                    a.sync = sync;
                }
            }
            NetEvent::CharSync { id, owner, floors, sync, .. } if id == self.my_id() => {
                self.my_sync = sync;
                if self.mh != (owner, floors) {
                    log::info!("char sync: Mog House owner {owner:#x}, 2F {floors}");
                    self.mh = (owner, floors);
                }
            }
            NetEvent::MagicKnown(bits) => self.spells_known = bits,
            NetEvent::CommandsKnown(bits) => self.commands_known = bits,
            NetEvent::PetSync(p) => self.pet = p.is_some(),
            // s2c 0x119: the ability timers (client/mod.rs: (timer id, seconds, ..)).
            NetEvent::AbilityRecasts(timers) => {
                self.recasts_seen = true;
                let now = Instant::now();
                self.ability_recast =
                    timers.iter().filter(|t| t.1 > 0).map(|t| (t.0, now + Duration::from_secs(t.1 as u64))).collect();
            }
            // s2c 0x058: the server's pick of our next target while engaged (client/target.rs assist, simplified: it becomes
            // the target and the battle target).
            NetEvent::Assist { player, target } if player == self.my_id() && self.engaged() => {
                log::info!("0x058 assist: {target:#x}");
                if self.actors.contains_key(&target) {
                    self.set_target(Some(target));
                    self.battle_target = Some(target);
                }
            }
            // The party roster (client/party.rs); a member with no name asks for the list once a table.
            NetEvent::PartyTable(entries) => {
                log::info!("party: table of {} ({:?})", entries.len(), entries.iter().map(|e| e.0).collect::<Vec<_>>());
                self.party.table(&entries);
                self.party_asked = false;
                if self.invite.is_some() && self.party.slots().leaders[0] != 0 {
                    // Joined (or a party formed round us): the invitation is spent.
                    self.invite = None;
                }
                self.party_names();
            }
            NetEvent::PartyList(u, create) => {
                let me = self.my_id();
                self.party.list(&u, me, create);
                self.party_names();
            }
            NetEvent::PartyAttr(u) => self.party.attr(&u),
            // s2c 0x076 carries the whole party (us left out) each time.
            NetEvent::PartyEffects(rows) => self.party_buffs = rows.into_iter().collect(),
            // s2c 0x0DC: an invitation; the line in the log, then the menu asks (client/partymenu.rs invited).
            NetEvent::Invite { anon, kind, name, .. } => {
                log::info!("party: invited by {name} (kind {kind}, anon {anon})");
                if matches!(kind, 0 | 5) {
                    let what = if kind == 0 { "party" } else { "alliance" };
                    let who = if anon & 2 != 0 { "Someone".to_string() } else { name.clone() };
                    self.print(&format!("{who} invites you to join their {what}."), [0xff, 0xc0, 0x80, 0xff]);
                    self.invite = Some((kind != 0, name));
                    // Not over an event: LSB refuses the answer (c2s 0x074) while we are in one and keeps the
                    // invitation pending, which blocks every new one (emulator run 296); START, Party has it.
                    if self.menu.is_none() && self.event.is_none() && self.event_pending.is_none() {
                        self.menu = Some(Menu::new(Page::Invite { alliance: kind != 0 }));
                    }
                }
            }
            // s2c 0x0F9 type 1: a raise is offered; the menu asks (client/mod.rs answer_raise).
            NetEvent::ResOffer { kind } => {
                log::info!("0x0F9: offer type {kind}");
                if kind == 1 {
                    self.menu = Some(Menu::new(Page::Raise));
                }
            }
            NetEvent::SystemMessage { id, para, para2 } => {
                // s2c 0x053: a system line about us (combat.rs on_system_message).
                let me = self.my_id();
                let ctx = Ctx {
                    actor: self.who(me),
                    target: self.who(me),
                    work: [para as i32, para2 as i32, 0, 0, 0],
                    ..self.ctx()
                };
                self.print_system(id, &ctx);
            }
            NetEvent::MessageStd { id, cas, para, strings } => {
                // s2c 0x009 (combat.rs on_message_std): the actor from CasUniqueNo, no target.
                let ctx = Ctx {
                    actor: if cas != 0 { self.who(cas) } else { None },
                    work: [para[0], para[1], para[2], para[3], 0],
                    strings,
                    ..self.ctx()
                };
                self.print_system(id, &ctx);
            }
            NetEvent::Battle(m) => self.on_battle(&m),
            NetEvent::Action(a) => self.on_action(&a),
            NetEvent::Emote { caster, target, emote, param, mode } => self.on_emote(caster, target, emote, param, mode),
            NetEvent::TradeRequest { id, index } => self.on_trade_request(id, index),
            NetEvent::ShopOpen { count } => self.on_shop_open(count),
            NetEvent::SynthResult(a) => self.on_synth_result(a),
            NetEvent::ItemMax(n, _) => self.inv_max = n,
            NetEvent::SynthOthers(a) => self.on_synth_others(a),
            NetEvent::SynthEffect { id, effect, kind, timer, .. } => self.on_synth_effect(id, effect, kind, timer),
            NetEvent::ShopList { last, entries } => self.on_shop_list(last, &entries),
            NetEvent::ShopBuy { index, count } => self.on_shop_buy(index, count),
            NetEvent::ShopSell { price, slot, kind, count } => self.on_shop_sell(price, slot, kind, count),
            NetEvent::GuildOpen { stat, time } => self.on_guild_open(stat, time),
            NetEvent::LinkshellEquip { num, index, bag } => self.on_ls_equip(num, index, bag),
            NetEvent::LinkshellMessage(p) => self.on_ls_message(&p),
            NetEvent::MissionLog { port, data } => self.on_mission_log(port, data),
            NetEvent::BazaarShopper { state, hide, name } => self.on_bazaar_shopper(state, hide, &name),
            NetEvent::BazaarSale { count, item, name } => self.on_bazaar_sale(count, item, name),
            NetEvent::GuildList { sell, stat, entries } => self.on_guild_list(sell, stat, &entries),
            NetEvent::GuildResult { sell, item, count, trade } => self.on_guild_result(sell, item, count, trade),
            NetEvent::TradeResponse { id, kind, index } => self.on_trade_response(id, kind, index),
            NetEvent::TradeTheirs { n, counter, item, slot, attr } => {
                self.on_trade_theirs(n, counter, item, slot, attr)
            }
            NetEvent::TradeMine { n, item, slot, inv } => self.on_trade_mine(n, item, slot, inv),
            NetEvent::Logout { state } => {
                log::info!("logged out (state {state})");
                return Ok(true);
            }
            NetEvent::Event(s) => {
                log::info!(
                    "event start: zone {} event {:#x} target {:#x} index {} mode {:#x} params {:?}",
                    s.zone,
                    s.event,
                    s.target,
                    s.index,
                    s.mode,
                    s.params
                );
                if let Some(e) = &self.event {
                    log::warn!("event {:#x} ignored: event {:#x} is running", s.event, e.start.event);
                } else {
                    self.event_pending = Some(s);
                }
            }
            NetEvent::EventParams(num) => {
                if let Some(e) = &mut self.event {
                    e.params(num);
                }
            }
            NetEvent::EventStrings(v) => {
                if let Some(e) = &mut self.event {
                    e.strings(v);
                }
            }
            NetEvent::EventRelease { mode, event } => {
                log::info!("event release: mode {mode} event {event:#x}");
                match &mut self.event {
                    Some(e) => e.release(mode, event),
                    // client/event.rs release (FUN_10087030): only a mode 2 naming the event that waits for its actors
                    // ends it before it began. Any other is the answer to the last event's end, which can come after the
                    // next one's start: it cleared the Rhapsodies intro's start behind event 322 (console run 230).
                    None if mode == 2 && self.event_pending.as_ref().is_some_and(|p| p.event == event) => {
                        self.event_pending = None;
                        self.event_wait = None;
                    }
                    None => {}
                }
            }
            NetEvent::ZoneText(t) => self.zone_text(&t),
            NetEvent::Wpos { id, pos, dir, mode } => {
                // Modes 1 and 2, for anyone, answer a running event's position update (client/event.rs).
                if matches!(mode, 1 | 2)
                    && let Some(ev) = &mut self.event
                {
                    ev.position_ack();
                }
                // The server places us (POSMODE 0 normal, 1 event, 3 pop, 5 reset, 6, 7; 0x0a only turns us).
                if id == self.my_id() && matches!(mode, 0 | 1 | 3 | 5 | 6 | 7 | 0x0a) {
                    log::info!("server places us: mode {mode} at ({:.1}, {:.1}, {:.1})", pos[0], pos[1], pos[2]);
                    if let Some(me) = &mut self.me {
                        if mode != 0x0a {
                            let p = Vec3::from(pos);
                            (me.pos, me.prev, me.drawn, me.acc) = (p, p, p, 0.0);
                        }
                        me.dir = dir;
                        me.face = face_of(dir);
                    }
                    if let Ok(mut me) = self.net.me.lock() {
                        if mode != 0x0a {
                            me.pos = pos;
                        }
                        me.dir = dir;
                    }
                    if mode == 0 {
                        self.spot_arrived();
                    }
                } else if let Some(a) = self.actors.get_mut(&id) {
                    a.target = Vec3::from(pos);
                    a.server_y = pos[1];
                    a.dir = dir;
                }
            }
            NetEvent::StatusTimers { ids, ends } => self.buff_timers = Some((ids, ends)),
            NetEvent::Error(msg) => bail!("network: {msg}"),
            _ => {}
        }
        Ok(false)
    }

    /// A look's key, its load asked for unless it is loaded or on the way.
    fn request(&mut self, look: NpcLook) -> String {
        let key = format!("{look:?}");
        self.looks.entry(key.clone()).or_insert_with(|| look.clone());
        self.request_job(key, Job::Look(look))
    }

    fn request_job(&mut self, key: String, job: Job) -> String {
        if !self.models.contains_key(&key) {
            self.models.insert(key.clone(), Slot::Loading);
            let _ = self.loader.tx.send((key.clone(), job));
        }
        key
    }

    /// A rider's (status 5 / 0x55) look with its riding motions, and its chocobo's or mount's, their loads asked
    /// for; None for anyone else or a look that is not a PC's. On a mount the rider's look waits for the mount (its
    /// variant digit names the motions) and loses its weapons (FUN_100d60c0(0)); until then the rider key is empty.
    fn ride_keys(&mut self, look: &Option<String>, status: u8, mount: u8) -> Option<(String, String)> {
        let l = self.looks.get(look.as_ref()?)?.clone();
        let NpcLook::Equipped(pc_look) = &l else { return None };
        match status {
            5 => {
                let old = self.zone.as_ref().is_some_and(|z| past(z.id));
                let v = if old { 3 } else { 0 };
                let file = if old { 39_276 } else { 39_275 };
                let rider = self.request_job(format!("ride{v}:{l:?}"), Job::Ride(l, v, 0));
                let bird = self.request_job(format!("file:{file}"), Job::File(file));
                Some((rider, bird))
            }
            // client/ride.rs Model::Mount: FUN_100c51c0(4, id - 1) = 0x19131 + n.
            0x55 if mount != 0 => {
                let file = 102_705 + mount as u32 - 1;
                let animal = self.request_job(format!("file:{file}"), Job::File(file));
                let Some(mi) = self.model(&Some(animal.clone())).and_then(|m| m.ch.mount) else {
                    return Some((String::new(), animal));
                };
                let k = mi.variant(pc_look.race);
                let bare = NpcLook::Equipped(Look { main: 0, sub: 0, range: 0, ..pc_look.clone() });
                let rider = self.request_job(format!("ride5.{k}:{bare:?}"), Job::Ride(bare, 5, k));
                Some((rider, animal))
            }
            _ => None,
        }
    }

    /// Zone `zone`'s scene `scene` (its own map number, or a Mog House's).
    fn load_zone(&mut self, zone: u16, scene_no: u16) -> Result<()> {
        render::clear_frame(LOADING);
        // An event area still being read belongs to the zone we leave.
        self.area_loading = None;
        self.stage.area_busy = false;
        if std::mem::take(&mut self.event_ending) {
            self.event = None;
        }
        // FUN_10093720: a zone load ends op 0xab 9's full weather density.
        self.stage.weather_full = false;
        // Where the heap stands first: running out of it aborts without a word (run 012, Quicksand Caves).
        log::info!("loading zone {zone} (scene {scene_no}); {}", super::heap_line());
        // Before the scene's big blocks: kept for the zone's life, they would otherwise split the heap above them.
        self.npc_names = dat::npc::zone_names(&self.index, zone);
        let t = Instant::now();
        let id = dat::zone::file_id(scene_no as u32);
        let file = self.index.read(id).with_context(|| format!("zone {zone}'s scene {scene_no}, file id {id}"))?;
        let mut scene = dat::zone::load_scene(&self.keys, &file)?;
        // The loader's soft failures (a collision too big for the heap is one).
        for w in &scene.warnings {
            log::warn!("zone {zone}: {w}");
        }
        let scripts = super::doors::Scripts::parse(&file);
        // Its weather folders: each weather's environments by time of day (fog, draw distance; the lighting step).
        let weather =
            dat::weather::ZoneWeather::parse(&file).map_err(|e| log::warn!("zone {zone} weather: {e:#}")).ok();
        let lamps = lamps::scan(&file, &format!("zone {zone}"));
        // The effects: a new manager with this zone's library (its auto-start world generators start) and the
        // weather's generators. The library keeps the file.
        let t_fx = Instant::now();
        self.fx_gl.clear();
        self.effects = new_effects(&self.index, &self.keys);
        // Its collision (0x1c, several MiB) is the ground's, not the effects'.
        let file = crate::fx::lib::hollow(&file, &[0x1c]);
        match crate::fx::lib::Library::load(id, file) {
            Ok(lib) => {
                self.effects.load_zone(lib);
                self.effects.set_weather(dat::weather::weather_tag(self.shown_weather()), 0.0);
            }
            Err(e) => log::warn!("effects: zone {zone}: {e:#}"),
        }
        log::info!("effects: zone {zone}'s library in {:.1?}; {}", t_fx.elapsed(), super::heap_line());
        self.swings.clear();
        let parsed = t.elapsed();
        let gpu = ZoneGpu::upload(&scene);
        // The meshes and textures are on the GPU; free them before the collision grid is built, and hand it the
        // scene's collision rather than a copy: an outdoor zone's grid is 30-57 MiB (run 006, West Ronfaure: the heap
        // peaked at 110 of 128 MiB with both).
        scene.meshes = Vec::new();
        scene.textures = Vec::new();
        scene.placements = Vec::new();
        let subs: Vec<Region> = scene.regions.iter().filter(|r| r.is_sub_area()).cloned().collect();
        // A sub-area's collision merges into the zone's: keep a copy only where there are any (towns, small).
        // Copied fallibly: no block for it in a fragmented heap leaves the zone without sub-area merges, not aborted.
        let collision = scene.collision.as_ref().filter(|_| !subs.is_empty()).and_then(|c| match c.try_clone() {
            Ok(c) => Some(Arc::new(c)),
            Err(e) => {
                log::warn!("zone {zone}: {e:#}: its interiors won't load");
                None
            }
        });
        let ground = match scene.collision.take() {
            Some(c) => Ground::from_collision_owned(c, &scene.light_keys),
            None => Ground::build(&scene),
        };
        let lines: Vec<Region> =
            scene.regions.iter().filter(|r| r.name.starts_with(['z', 'Z']) && r.name.len() == 8).cloned().collect();
        let light_keys = std::mem::take(&mut scene.light_keys);
        let mog_door = scene
            .regions
            .iter()
            .find(|r| r.name == crate::client::myroom::DOOR_RECT)
            .filter(|_| self.myroom.is_some())
            .map(|r| Vec3::from(r.pos));
        drop(scene);
        let (tex, models, placed) = gpu.sizes();
        log::info!(
            "zone {zone}: parsed in {parsed:.2?}, on the GPU in {:.2?}: {models} models, {placed} placements, {:.1} MiB \
             of textures, {} zone lines, {} sub-area triggers, {} door schedulers, collision {}; {}",
            t.elapsed() - parsed,
            tex as f64 / 1048576.0,
            lines.len(),
            subs.len(),
            scripts.len(),
            if ground.is_empty() { "none" } else { "yes" },
            super::heap_line()
        );
        // The zone's event scripts and dialogue, read off the main thread for the first talk (event::Files).
        self.event_files.clear();
        let (tx, rx) = channel();
        let index = self.index.clone();
        let spawned = std::thread::Builder::new().name("event-files".into()).stack_size(256 << 10).spawn(move || {
            super::sys::pin("event-files", 0b110);
            let _ = tx.send(event::Files::load(&index, zone));
        });
        self.event_prefetch = spawned.is_ok().then_some((zone, rx));
        self.cam_list = 0;
        self.zone = Some(Zone {
            id: zone,
            scene: scene_no,
            mog_door,
            weather,
            gpu,
            ground,
            lines,
            subs,
            collision,
            ground_keys: light_keys.clone(),
            light_keys,
            lamps,
            sub: None,
            sub_loading: None,
            sub_refused: None,
            sub_asked: None,
            sub_event: false,
            scripts,
            home: None,
        });
        Ok(())
    }

    /// Event op 0x34 / 0x35 (client/mod.rs switch_area): area `area` drawn instead of the zone, or the zone's id
    /// bringing its own scene back. The scene is read and parsed on a thread while the one in use stays drawn
    /// (behind the script's fade) and the op waits (Busy::Op); without heap for both, the scene in use is freed first
    /// and the other read here. The effects keep the event's tasks (Effects::switch_zone with area set); the zone's
    /// library stays registered, so coming back reuses it.
    fn switch_area(&mut self, area: u16) {
        let Some(z) = self.zone.as_ref() else {
            self.stage.area_busy = false;
            return;
        };
        let home = z.home.unwrap_or(z.scene);
        let want = if area == z.id { home } else { area };
        if want == z.scene || self.area_loading.as_ref().is_some_and(|(w, _)| *w == want) {
            self.stage.area_busy = self.area_loading.is_some();
            return;
        }
        self.stage.area_busy = true;
        log::info!("event area: scene {want} for zone {} (home scene {home}); {}", z.id, super::heap_line());
        let (index, keys) = (self.index.clone(), self.keys.clone());
        let at_home = want == home;
        // Room for both scenes at once (a town's and a cutscene's: ~15-30 MiB each on the console, run 233).
        if heap_room(AREA_ROOM_MIB) {
            let (tx, rx) = channel();
            let (index, keys) = (index.clone(), keys.clone());
            let spawned = std::thread::Builder::new().name("event-area".into()).stack_size(1 << 20).spawn(move || {
                super::sys::pin("event-area", 0b110);
                let _ = tx.send(area_parts(&index, &keys, want, at_home));
            });
            match spawned {
                Ok(_) => {
                    self.area_loading = Some((want, rx));
                    return;
                }
                Err(e) => log::warn!("event area: its thread did not start: {e}"),
            }
        }
        log::info!("event area: scene {want} read on the main thread (no heap for two scenes, or no thread)");
        let old = self.zone.take();
        if old.as_ref().is_some_and(|z| z.sub.is_some()) {
            self.effects.drop_sub_area();
        }
        let (id, mog_door) = old.as_ref().map_or((0, None), |z| (z.id, z.mog_door));
        drop(old);
        let t = Instant::now();
        let parts = area_parts(&self.index, &self.keys, want, at_home);
        self.install_area(id, mog_door, home, want, parts, t);
    }

    /// The area loading off the main thread, once it is in.
    fn pump_area(&mut self) {
        let Some((want, rx)) = &self.area_loading else { return };
        let want = *want;
        let parts = match rx.try_recv() {
            Ok(p) => p,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("its thread ended")),
        };
        self.area_loading = None;
        let Some(old) = self.zone.take() else { return };
        let (id, mog_door, home) = (old.id, old.mog_door, old.home.unwrap_or(old.scene));
        if old.sub.is_some() {
            self.effects.drop_sub_area();
        }
        let t = Instant::now();
        drop(old);
        self.install_area(id, mog_door, home, want, parts, t);
    }

    /// The new scene on the GPU and in use (or, if it failed, the zone's own scene again).
    fn install_area(
        &mut self,
        id: u16,
        mog_door: Option<Vec3>,
        home: u16,
        want: u16,
        parts: Result<AreaParts>,
        t: Instant,
    ) {
        match parts {
            Ok(mut p) => {
                if let Some(lib) = p.lib.take() {
                    self.effects.load_area(lib);
                }
                let gpu = ZoneGpu::upload(&p.scene);
                drop(p.scene);
                self.zone = Some(Zone {
                    id,
                    scene: want,
                    mog_door,
                    weather: p.weather,
                    gpu,
                    ground: p.ground,
                    lines: p.lines,
                    subs: p.subs,
                    collision: p.collision,
                    ground_keys: p.light_keys.clone(),
                    light_keys: p.light_keys,
                    lamps: p.lamps,
                    sub: None,
                    sub_loading: None,
                    sub_refused: None,
                    sub_asked: None,
                    sub_event: false,
                    scripts: p.scripts,
                    home: (want != home).then_some(home),
                });
                log::info!("event area: scene {want} in, swapped in {:.1?}; {}", t.elapsed(), super::heap_line());
            }
            Err(e) => {
                log::warn!("event area {want}: {e:#}; the zone's scene again");
                if let Err(e) = self.load_zone(id, home) {
                    log::warn!("zone {id}: {e:#}");
                }
            }
        }
        self.stage.area_busy = false;
        self.effects.set_weather(dat::weather::weather_tag(self.shown_weather()), 0.0);
        self.cam_list = 0;
        self.reapply_doors();
    }

    /// The loader's finished looks; one goes up to the GPU a frame, so a crowd arriving does not stall a frame.
    fn take_loaded(&mut self) {
        while let Ok((key, r)) = self.loader.sets.try_recv() {
            let slot = match r {
                Ok(set) => {
                    log::info!(
                        "motions {key} in: {} motions, {} schedulers; {}",
                        set.animations.len(),
                        set.schedulers.len(),
                        super::heap_line()
                    );
                    SetSlot::Ready(Rc::new(set))
                }
                Err(_) => SetSlot::Failed,
            };
            self.hitch.sets += 1;
            self.sets.insert(key, slot);
        }
        while let Ok((key, r)) = self.loader.rx.try_recv() {
            // A look asked for before a zone change: no longer wanted.
            if !matches!(self.models.get(&key), Some(Slot::Loading)) {
                continue;
            }
            match r {
                Ok(ch) => self.uploads.push_back((key, ch)),
                Err(_) => {
                    self.models.insert(key, Slot::Failed);
                }
            }
        }
        if let Some((key, mut ch)) = self.uploads.pop_front() {
            let Some(mesh) = ch.skin.take() else { return };
            let t = Instant::now();
            let gpu = ActorGpu::upload(&ch.textures, &mesh);
            let px = ch.textures.iter().map(|t| t.width * t.height).sum::<u32>() / 1000;
            self.hitch.upload = Some((key.clone(), t.elapsed(), ch.textures.len(), px));
            if mesh.clamped {
                log::warn!(
                    "look {key}: its mesh uses {} bones, drawn with the first {}",
                    mesh.palette.len(),
                    render::MAX_BONES
                );
            }
            // Posing keeps the skeleton and motions; the meshes and textures are on the GPU now. Freed on the trash
            // thread: freeing them here was most of a 42-44 ms frame around a 2 ms upload (console run 043).
            let (top, bones_used) = (mesh.top, mesh.palette.len());
            let freed = (std::mem::take(&mut ch.parts), std::mem::take(&mut ch.textures), mesh);
            let _ = self.trash.send(Box::new(freed));
            let skirtless = ch.pc.as_ref().is_some_and(|pc| pc.skirt == 0);
            let model = Model { ch, gpu, shown: top < -0.1, top, skirtless, chunks: Default::default() };
            if !model.shown {
                log::info!("look {key}: hidden, a stub model (top {top:.3})");
            }
            if key.starts_with("ride") || key.starts_with("file:") {
                log::info!("riding look is up: {key}; {} motions, top {top:.2}", model.ch.animations.len());
            }
            if self.me.as_ref().is_some_and(|m| m.look.as_deref() == Some(key.as_str())) {
                let size = self.me.as_ref().map_or(0, |m| m.motion.graph_size);
                log::info!(
                    "our look is up: {key}; size {size} scale {:.2}, top {:.2}, {}shown, {} motions, {} of {} bones used",
                    model.ch.scale(size),
                    top,
                    if model.shown { "" } else { "not " },
                    model.ch.animations.len(),
                    bones_used,
                    model.ch.skeleton.bones.len()
                );
            }
            self.models.insert(key, Slot::Ready(Rc::new(model)));
            self.hitch.upload_rest = t.elapsed();
        }
    }

    fn model(&self, key: &Option<String>) -> Option<Rc<Model>> {
        match self.models.get(key.as_ref()?)? {
            Slot::Ready(m) => Some(m.clone()),
            _ => None,
        }
    }

    /// An engaged PC's battle set (status 1), its load asked for; None until it is in, or for a model with its own.
    fn battle_set(&mut self, look: &Option<String>) -> Option<Rc<MotionSet>> {
        let m = self.model(look)?;
        let files = battle_files(&m);
        if files.is_empty() {
            return None;
        }
        let key = format!("btl:{files:?}");
        match self.sets.get(&key) {
            Some(SetSlot::Ready(s)) => Some(s.clone()),
            Some(_) => None,
            None => {
                self.sets.insert(key.clone(), SetSlot::Loading);
                let _ = self.loader.tx.send((key, Job::Motions(files)));
                None
            }
        }
    }

    /// A 0x028 melee round's attacker swings (combat.rs start_attack); the ticks to its hit, None when it has no
    /// swing to play.
    fn start_swing(&mut self, id: u32, record: Option<(u8, u16)>) -> Option<(u32, u32)> {
        let mine = id == self.my_id();
        let look = if mine { self.me.as_ref()?.look.clone() } else { self.actors.get(&id)?.look.clone() };
        let m = self.model(&look)?;
        let set = self.battle_set(&look);
        let seed = self.started.elapsed().subsec_nanos() as usize;
        let (anim, moving) = if mine {
            let me = self.me.as_mut()?;
            (&mut me.anim, me.moving)
        } else {
            let a = self.actors.get_mut(&id)?;
            let moving = a.moved > 1e-3;
            (&mut a.anim, moving)
        };
        anim.swing(&m, set.as_deref(), moving, record, seed)
    }

    /// The held battle lines whose hit has come.
    fn print_held(&mut self) {
        self.next_hits();
        // The effects' record prints (combat.rs print_record), then waiting actions past their deadline.
        for (a, k, which) in std::mem::take(&mut self.fx_prints) {
            if let Some(w) = self.fx_unprinted.iter_mut().find(|w| w.1.actor == a.actor && w.1.seq == a.seq) {
                w.2 = true;
                if let Some(p) = w.3.get_mut(k) {
                    *p = true;
                }
            }
            self.print_record(&a, k, which);
            if let Some(&(target, _)) = a.records().get(k) {
                self.release_vitals(target);
            }
        }
        let now = Instant::now();
        let (late, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.fx_unprinted).into_iter().partition(|w| w.0 <= now || w.3.iter().all(|&p| p));
        self.fx_unprinted = rest;
        for (_, a, seen, _) in late {
            if !seen {
                log::info!(
                    "action {:#x} category {}: no effect print in time, its lines print now",
                    a.actor,
                    a.category
                );
                for k in 0..a.records().len() {
                    for which in 0..3 {
                        self.print_record(&a, k, which);
                    }
                }
            }
            for (target, _) in a.records() {
                self.release_vitals(target);
            }
        }
        let now = Instant::now();
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.reacts).into_iter().partition(|r| r.0 <= now);
        self.reacts = rest;
        for (_, attacker, target, miss, scale) in due {
            self.react(attacker, target, miss, scale);
        }
        let (due, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.held_lines).into_iter().partition(|(t, _)| *t <= now);
        self.held_lines = rest;
        for (_, lines) in due {
            let targets: Vec<u32> = lines.iter().map(|l| l.2).collect();
            for (id, actor, target, work, which) in lines {
                self.print_battle(id, actor, target, work, which);
            }
            for t in targets {
                self.release_vitals(t);
            }
        }
    }

    /// A monster we may attack: alive and not a pet's or a trust's (the server checks the rest).
    fn attackable(&self, id: u32) -> bool {
        self.actors.get(&id).is_some_and(|a| a.mob && !matches!(a.motion.status, 2 | 3))
    }

    fn engaged(&self) -> bool {
        self.me.as_ref().is_some_and(|m| m.motion.status == 1)
    }

    /// The action menu's Attack (c2s 0x01A action 2), engaged a switch (0x0F, textcmd.rs /attack <target>).
    fn attack(&mut self, id: u32) {
        let Some(a) = self.actors.get(&id) else { return };
        if self.me.as_ref().is_some_and(|m| matches!(m.motion.status, 5 | 0x55)) {
            self.print("You cannot do that while mounted. (SQUARE dismounts.)", [0x80, 0x80, 0x40, 0x80]);
            return;
        }
        let engaged = self.engaged();
        if engaged && self.battle_target == Some(id) {
            return;
        }
        let action = if engaged { 0x0f } else { 2 };
        log::info!("{} {} ({id:#x}, index {:#x})", if engaged { "switch to" } else { "attack" }, a.name, a.index);
        let _ = self.net.commands.send(NetCommand::Act { target: id, index: a.index, action });
        self.battle_target = Some(id);
    }

    /// Disengage (c2s 0x01A action 4, combat.rs cmd::DISENGAGE): on the target, else ourselves.
    fn disengage(&mut self) {
        let (target, index) =
            match self.battle_target.or(self.target).and_then(|t| self.actors.get(&t).map(|a| (t, a.index))) {
                Some(t) => t,
                None => (self.my_id(), 0),
            };
        log::info!("disengage");
        let _ = self.net.commands.send(NetCommand::Act { target, index, action: 4 });
    }

    /// /logout, once; the app ends when the server says we are out.
    fn logout(&mut self) {
        if self.logout_at.is_none() {
            let _ = self.net.commands.send(NetCommand::Logout { mode: 1, kind: 1 });
            self.logout_at = Some(Instant::now());
        }
    }

    /// Logging in or zoning (no world shown): START held two seconds logs out, a way out of a zoning that never ends.
    /// In the world, the START menu has /logout (or, KO'd, the home point: the game refuses /logout then, as retail's
    /// client blocks it; run 013). The app ends when the server says we are out (45 s at most).
    fn quit(&mut self, pad: &Pad) -> Result<bool> {
        let waiting = self.zone.is_none() || self.me.is_none();
        if waiting && pad.held(button::START) {
            let since = *self.start_held.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(2) && !self.start_used && self.logout_at.is_none() {
                self.start_used = true;
                log::info!("START held while no world is shown: /logout");
                self.logout();
            }
        } else {
            self.start_held = None;
            self.start_used = false;
        }
        if self.logout_at.is_some_and(|t| t.elapsed() > Duration::from_secs(45)) {
            // In a zone we can carry on: say so rather than quit with the character still in the game.
            if self.zone.is_some() && self.trouble.is_none() {
                log::warn!("no logout within 45 s: carrying on");
                self.logout_at = None;
                self.print("The logout did not complete. START: menu, /logout to try again.", [0x80, 0x80, 0x40, 0x80]);
            } else {
                log::warn!("no logout within 45 s: quitting");
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The menu's context: our state, the history, the zone names.
    /// The open page's rows, kept between frames (a long list's rows cost ~3 ms to build on the Vita, and up to
    /// five callers a frame read them): built again for another page or cursor, after a network event or a button
    /// (rows_stale), and at least every ROWS_MAX_AGE for what changes on its own (the clock, item names read in).
    fn menu_rows(&self) -> std::rc::Rc<Vec<(String, Item)>> {
        let key = self.menu.as_ref().map(|m| (m.page, m.cursor));
        if !self.rows_stale.get()
            && let Some(c) = self.rows_cache.borrow().as_ref()
            && c.0 == key
            && c.1.elapsed() < ROWS_MAX_AGE
        {
            return c.2.clone();
        }
        let r = std::rc::Rc::new(self.menu_rows_built());
        *self.rows_cache.borrow_mut() = Some((key, Instant::now(), r.clone()));
        self.rows_stale.set(false);
        r
    }

    fn menu_rows_built(&self) -> Vec<(String, Item)> {
        let Some(m) = &self.menu else { return Vec::new() };
        let area = |z: u16| self.area(z);
        // The weathers the zone has environments for (its `weat` folders): forcing another one gives odd results
        // in retail (user), so the menu offers only these.
        let weathers: Vec<u16> = self
            .zone
            .as_ref()
            .and_then(|z| z.weather.as_ref())
            .map(|zw| (0..20).filter(|&n| zw.keys.contains_key(dat::weather::weather_tag(n))).collect())
            .unwrap_or_default();
        match m.page {
            Page::Items => return self.item_rows(),
            Page::Equipment => return self.equipment_rows(),
            Page::EquipFor(slot) => return self.equip_rows(slot),
            Page::KeyItems => return self.key_cat_rows(),
            Page::KeyCat(c) => return self.key_item_rows(c),
            Page::KeyAsk(id) => {
                let name = self.key_name(id);
                return vec![
                    (format!("Examine {name}?"), Item::Line),
                    ("Yes".into(), Item::MarkSeen(id)),
                    ("No".into(), Item::Close),
                ];
            }
            Page::KeyDesc(id) => return self.key_desc_rows(id),
            Page::ItemSub(c, i) => return self.item_sub_rows(c, i),
            Page::DropAsk(c, i, stage) => return self.drop_ask_rows(c, i, stage),
            Page::EquipPick(c, i, first) => {
                return (first..first + 2)
                    .map(|s| {
                        let worn = self.equip[s as usize].and_then(|k| self.inv.get(&k)).map(|w| self.item_name(w.0));
                        let label = format!("{}: {}", menu::SLOTS[s as usize], worn.unwrap_or_else(|| "-".into()));
                        (label, Item::Equip(s, c, i))
                    })
                    .collect();
            }
            Page::Party
            | Page::PartyKick
            | Page::PartyLeader
            | Page::AllianceKick
            | Page::AllianceLeader
            | Page::Invite { .. } => return self.party_rows(m.page),
            Page::Trade | Page::TradePick(_) | Page::TradeCount(..) => return self.trade_rows(m.page),
            Page::Shop | Page::ShopBuy | Page::ShopSell | Page::ShopCount(..) => return self.shop_rows(m.page),
            p if p.is_guild() => return self.guild_rows(p),
            Page::Bazaar => return self.bazaar_rows(),
            Page::BazaarConfirm(..) => return vec![("Yes".into(), Item::BazaarYes), ("No".into(), Item::BazaarBack)],
            Page::Search | Page::SearchResults | Page::SearchPerson(_) => return self.search_rows(m.page),
            Page::Missions | Page::MissionLog(_) | Page::Quests | Page::QuestArea(_) | Page::JournalDesc(..) => {
                return self.journal_rows(m.page);
            }
            Page::Linkshell | Page::LinkshellSub(..) | Page::LinkshellSwitch(..) | Page::LinkshellDrop(..) => {
                return self.ls_page_rows(m.page);
            }
            p if p.is_synth() => return self.synth_rows(p),
            Page::ItemSort | Page::ItemSortAsk | Page::ItemSortManual | Page::RecycleBin => {
                return self.sort_rows(m.page);
            }
            _ => {}
        }
        m.items(&menu::Ctx {
            ko: self.ko(),
            me: &self.my_name,
            history: &self.history,
            area: &area,
            engaged: self.engaged(),
            weather: (self.weather, self.forced_weather),
            weathers: &weathers,
            time_set: self.time_offset.is_some(),
            weather_fx: self.weather_fx,
            weather_auto: self.weather_auto.density,
            first_person: self.first_person,
            scene_pct: crate::render::SCENE_SCALE.load(std::sync::atomic::Ordering::Relaxed),
            volumes: self.audio.as_ref().map(|_| self.volumes),
            muted: self.muted,
            emotes: &self.emote_list,
            emote_motion: self.emote_motion,
            tell_sound: self.tell_sound,
            status: &if m.page == Page::Status { self.status_lines() } else { Vec::new() },
            scripts: &self.script_list,
            script_running: self.script.as_ref().map(|h| h.name.as_str()),
            remote: self.remote.is_some(),
            game: &self.cfg,
        })
    }

    /// The menu's buttons: D-pad moves, CROSS picks, CIRCLE goes back (and closes it from the first page; a raise
    /// offer closed so is declined).
    fn menu_buttons(&mut self, tap: &dyn Fn(u32) -> bool, repeat: u32) {
        let rows = self.menu_rows();
        let pressed = tap(!0) || repeat != 0;
        self.menu_buttons_with(&rows, tap, repeat);
        // A press may change anything a row shows (a pick, a count, a setting).
        if pressed {
            self.rows_stale.set(true);
        }
    }

    fn menu_buttons_with(&mut self, rows: &[(String, Item)], tap: &dyn Fn(u32) -> bool, repeat: u32) {
        // The trade page: LEFT / RIGHT go between our window and the partner's (user); there UP / DOWN move over
        // their slots and gil, and CIRCLE comes back to ours (on Cancel).
        if self.trade.is_open()
            && self.menu.as_ref().is_some_and(|m| m.page == Page::Trade)
            && self.trade_window_buttons(tap, rows.len())
        {
            return;
        }
        let Some(m) = &mut self.menu else { return };
        // A list that got shorter under the cursor (a drop, a take-back): the cursor to its last row.
        if !rows.is_empty() && m.cursor >= rows.len() {
            m.cursor = rows.len() - 1;
        }
        // TRIANGLE on the Items list: its Sort menu (retail's itmsort2).
        if m.page == Page::Items && tap(button::TRIANGLE) {
            m.open(Page::ItemSort);
            return;
        }
        // Manual sort: CIRCLE lets go of the held row first.
        if m.page == Page::ItemSortManual && self.item_view.held.is_some() && tap(button::CIRCLE) {
            self.item_view.held = None;
            return;
        }
        if tap(button::UP) {
            m.move_cursor(-1, rows.len());
        }
        if tap(button::DOWN) {
            m.move_cursor(1, rows.len());
        }
        // On the main menu left / right turn the page (retail's arrows), elsewhere they move by 5.
        if m.is_main() && tap(button::LEFT | button::RIGHT) {
            m.flip();
            let n = self.menu_rows().len();
            if let Some(m) = &mut self.menu {
                m.cursor = m.cursor.min(n.saturating_sub(1));
            }
            return;
        }
        // The shop / trade count pages: LEFT / RIGHT 1, L / R 10 (held, they repeat; user).
        if let Page::SynthCount(..) = m.page {
            let step: i32 = [(button::LEFT, -1), (button::RIGHT, 1), (button::L_TRIGGER, -10), (button::R_TRIGGER, 10)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if step != 0 {
                self.synth_count_step(step);
                return;
            }
        }
        if let Page::ShopCount(sell, idx) = m.page {
            let step: i32 = [(button::LEFT, -1), (button::RIGHT, 1), (button::L_TRIGGER, -10), (button::R_TRIGGER, 10)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if step != 0 {
                self.shop_count_step(sell, idx, step);
                return;
            }
        }
        if let Page::GuildCount(sell, key) = m.page {
            let step: i32 = [(button::LEFT, -1), (button::RIGHT, 1), (button::L_TRIGGER, -10), (button::R_TRIGGER, 10)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if step != 0 {
                self.guild_count_step(sell, key, step);
                return;
            }
        }
        if let Page::TradeCount(_, inv) = m.page {
            let step: i32 = [(button::LEFT, -1), (button::RIGHT, 1), (button::L_TRIGGER, -10), (button::R_TRIGGER, 10)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if step != 0 {
                self.trade_count_step(inv, step);
                return;
            }
        }
        // A highlighted retail slider (Config's retail pages): LEFT / RIGHT one step.
        if let Some(m) = &self.menu
            && let Some((_, Item::CfgSlide(id))) = rows.get(m.cursor)
            && let Some((lo, hi, step)) = super::retailcfg::slider(*id)
        {
            let d: i32 = [(button::LEFT, -step), (button::RIGHT, step)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if d != 0 {
                let id = *id;
                let v = (self.cfg.get_i(id) + d).clamp(lo, hi);
                self.set_cfg(id, v as u32);
                return;
            }
        }
        let Some(m) = &mut self.menu else { return };
        // A highlighted volume slider: LEFT / RIGHT 10%, L / R 1% (unmuting it).
        if let Some((_, Item::Volume(music))) = rows.get(m.cursor) {
            let step: i32 = [(button::LEFT, -10), (button::RIGHT, 10), (button::L_TRIGGER, -1), (button::R_TRIGGER, 1)]
                .iter()
                .filter(|(b, _)| tap(*b) || repeat & *b != 0)
                .map(|b| b.1)
                .sum();
            if step != 0 {
                let (v, mute) = if *music {
                    (&mut self.volumes.0, &mut self.muted.0)
                } else {
                    (&mut self.volumes.1, &mut self.muted.1)
                };
                *v = (*v as i32 + step).clamp(0, 100) as u8;
                *mute = false;
                self.volumes_changed();
                return;
            }
        }
        let Some(m) = &mut self.menu else { return };
        if tap(button::LEFT) {
            m.move_cursor(-5, rows.len());
        }
        if tap(button::RIGHT) {
            m.move_cursor(5, rows.len());
        }
        // L / R turn the item info window's pages (long descriptions, augments).
        if tap(button::L_TRIGGER | button::R_TRIGGER) {
            let pages = self.item_info.borrow().as_ref().map_or(1, |i| i.1.pages.len().max(1));
            let p = self.info_page.get();
            self.info_page.set(if tap(button::R_TRIGGER) { (p + 1) % pages } else { (p + pages - 1) % pages });
            return;
        }
        let Some(m) = &mut self.menu else { return };
        // The trade page: CIRCLE moves to Cancel (retail's Escape); its sub-pages go back as usual.
        if tap(button::CIRCLE) && m.page == Page::Trade {
            m.cursor = rows.len().saturating_sub(1);
            return;
        }
        if tap(button::CIRCLE) && !m.back() {
            if m.page == Page::Raise {
                self.answer_raise(false);
            }
            self.menu = None;
            return;
        }
        if !tap(button::CROSS) {
            return;
        }
        let Some((_, item)) = rows.get(m.cursor).cloned() else { return };
        let page = m.page;
        // DEBUG MENU (user, 2026-12-16): a pick leaves the menu open (the row shows the new value), except where the
        // menu would be in the way: the keyboard, logging out / home point, a test spot (its first-person view and
        // measurement) and a script (its screenshots).
        match item {
            Item::Trade => self.trade_start(),
            Item::TradeSlot(_)
            | Item::TradeGil
            | Item::TradeOk
            | Item::TradeCancel
            | Item::TradePut(..)
            | Item::TradeNo
            | Item::TradeCountOk => self.trade_pick(item),
            Item::ShopRow(..) | Item::ShopNo | Item::ShopCountOk => self.shop_pick(item),
            Item::GuildList(_) | Item::GuildRow(..) | Item::GuildSlot(_) | Item::GuildNo | Item::GuildCountOk => {
                self.guild_pick(item)
            }
            Item::LsRow(..)
            | Item::LsNo(..)
            | Item::LsWhy(_)
            | Item::LsMessage(_)
            | Item::LsSet(..)
            | Item::LsSwitchYes
            | Item::LsPearl(_)
            | Item::LsDropYes
            | Item::LsCancel => self.ls_pick(item),
            Item::BazaarOpen => self.bazaar_open(),
            Item::MapOpen => self.map_open(),
            Item::JournalOpen(quests) => self.journal_open(if quests { Page::Quests } else { Page::Missions }),
            Item::MissionLog(_) | Item::QuestArea(_) | Item::JournalEntry(..) => self.journal_pick(item),
            Item::SearchArea
            | Item::SearchAll
            | Item::SearchName
            | Item::SearchRow(_)
            | Item::SearchTell(_)
            | Item::SearchInvite(_) => self.search_pick(item),
            Item::BazaarSlot(_) | Item::BazaarNo | Item::BazaarYes | Item::BazaarBack => self.bazaar_pick(item),
            Item::SynthCrystalPick(_)
            | Item::SynthSlot(_)
            | Item::SynthPut(..)
            | Item::SynthCountOk
            | Item::SynthGo
            | Item::SynthNo => self.synth_pick(item),
            Item::SortNow | Item::SortCancel | Item::SortMove(_) | Item::BinTake(_) | Item::BinNo(..) => {
                self.sort_pick(item)
            }
            Item::AutoSort(on) => {
                self.settings_dirty = true;
                super::menu::AUTO_SORT.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("auto-sort {}", if on { "on" } else { "off" });
            }
            Item::SortType(n) => {
                self.settings_dirty = true;
                super::menu::SORT_TYPE.store(n % 2, std::sync::atomic::Ordering::Relaxed);
                log::info!("sort type: {}", super::menu::SORT_TYPE_NAMES[n as usize % 2]);
            }
            Item::Page(p) => {
                m.open(p);
                if p == Page::Scripts {
                    self.script_list = script::list();
                }
            }
            Item::Line => {}
            Item::NotYet(name) => {
                self.refused = true;
                self.print(&format!("{name} is not on the Vita yet."), [0x80, 0x80, 0x80, 0x80]);
            }
            Item::NotVita(label, why) => {
                self.refused = true;
                self.print(&format!("{label}: {why}."), [0x80, 0x80, 0x80, 0x80]);
            }
            // The menu stays open (the row shows the new value).
            Item::Cfg(id, v) => self.set_cfg(id, v),
            Item::CfgSlide(id) => {
                if let Some((lo, hi, step)) = super::retailcfg::slider(id) {
                    let now = self.cfg.get_i(id);
                    self.set_cfg(id, if now >= hi { lo } else { (now + step).min(hi) } as u32);
                }
            }
            Item::Cats(magic) => {
                let Some(k) = self.known() else { return };
                let cats = if magic { k.magic_cats() } else { k.ability_cats() };
                if cats.is_empty() {
                    self.refused = true;
                    if magic {
                        self.refuse(0x57);
                    }
                    return;
                }
                self.menu = None;
                self.actmenu =
                    Some(super::actions::Menu { stack: vec![(super::actions::Screen::Cats(magic, cats), 0)] });
            }
            Item::UseItem(c, i) => {
                self.menu = None;
                self.use_item(c, i);
            }
            Item::DropItem(c, i) => self.drop_item(c, i),
            Item::EquipFrom(c, i) => self.equip_from(c, i),
            Item::DropYes(c, i, stage) => {
                let linkshell = self.inv.get(&(c, i)).is_some_and(|s| s.0 == 0x201);
                if linkshell && stage < 2 {
                    if let Some(m) = &mut self.menu {
                        (m.page, m.cursor) = (Page::DropAsk(c, i, stage + 1), 2);
                    }
                } else {
                    self.drop_now(c, i);
                }
            }
            Item::Off => {}
            Item::Back => {
                if let Some(m) = &mut self.menu {
                    m.back();
                }
            }
            Item::Describe(..) => {}
            Item::KeyItem(id) => {
                let id = id as u16;
                let seen = self.has_seen(id);
                if let Some(m) = &mut self.menu {
                    m.open(if seen { Page::KeyDesc(id) } else { Page::KeyAsk(id) });
                    // The question's cursor on Yes.
                    if !seen {
                        m.cursor = 1;
                    }
                }
            }
            Item::MarkSeen(id) => {
                self.mark_seen(id);
                if let Some(m) = &mut self.menu {
                    m.back();
                    m.open(Page::KeyDesc(id));
                }
            }
            Item::Equip(slot, c, i) => {
                if let Some(m) = &mut self.menu {
                    m.back();
                    // From the Items list (an item's sub-menu, or its slot question): back to the list.
                    while matches!(m.page, Page::ItemSub(..)) && m.back() {}
                }
                log::info!("equip slot {slot}: container {c} index {i}");
                let _ = self.net.commands.send(NetCommand::Equip { index: i, slot, container: c });
            }
            Item::Clock => {
                self.menu = None;
                self.clock_lines();
            }
            Item::Shutdown => {
                self.menu = None;
                log::info!("menu: shutdown");
                self.shutdown = true;
                self.logout();
            }
            Item::Type => {
                self.menu = None;
                self.ime = Ime::open("Say, /command or !GM command", "");
                if self.ime.is_none() {
                    self.print("The keyboard could not open (see the log).", [0x80, 0x80, 0x40, 0x80]);
                }
            }
            Item::Send(line) => {
                // GM commands and warps: the menu stays open; elsewhere (emotes, lines sent before) it closes.
                if !matches!(page, Page::Gm | Page::Warp) {
                    self.menu = None;
                }
                self.send_line(&line);
            }
            Item::HomePoint => {
                self.menu = None;
                if self.ko() && self.home_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                    log::info!("menu: home point");
                    let _ = self.net.commands.send(NetCommand::HomePoint(0));
                    self.home_at = Some(Instant::now());
                    self.print("Returning to your home point...", [0x80; 4]);
                }
            }
            Item::Logout => {
                self.menu = None;
                log::info!("menu: /logout");
                self.logout();
            }
            Item::Raise(yes) => {
                self.menu = None;
                self.answer_raise(yes);
            }
            // client/partymenu.rs enter: 0x06E invite (kind 0), 0x06F leave, 0x070 disband (leader only), 0x071
            // remove by name, 0x077 change 0 = the lead, 0x074 the answer to an invitation.
            Item::PartyInvite(id, index) => {
                self.menu = None;
                self.party_packet(0x06E, crate::client::party::invite_body(id, index, 0));
            }
            Item::PartyLeave => {
                self.menu = None;
                self.party_packet(0x06F, vec![0, 0, 0, 0]);
            }
            Item::PartyDisband => {
                self.menu = None;
                self.party_packet(0x070, vec![0, 0, 0, 0]);
            }
            Item::PartyKick(name) => {
                self.menu = None;
                self.party_packet(0x071, crate::client::party::kick_body(0, &name));
            }
            Item::PartyLeader(name) => {
                self.menu = None;
                self.party_packet(0x077, crate::client::party::change_body(&name, 0, 0));
            }
            // The same packets with kind 5 (client/partymenu.rs PRTY4 / PRTY7; LSB packet_system.cpp 0x06E..0x071).
            Item::AllianceInvite(id, index) => {
                self.menu = None;
                self.party_packet(0x06E, crate::client::party::invite_body(id, index, 5));
            }
            Item::AllianceLeave => {
                self.menu = None;
                self.party_packet(0x06F, vec![5, 0, 0, 0]);
            }
            Item::AllianceDisband => {
                self.menu = None;
                self.party_packet(0x070, vec![5, 0, 0, 0]);
            }
            Item::AllianceKick(name) => {
                self.menu = None;
                self.party_packet(0x071, crate::client::party::kick_body(5, &name));
            }
            Item::AllianceLeader(name) => {
                self.menu = None;
                // Kind 5 with change 1 (LSB 0x077_group_change2.cpp: SetAllianceLeader needs Kind Alliance; Kind 0 is
                // refused as "Invalid operation", console run 225).
                self.party_packet(0x077, crate::client::party::change_body(&name, 5, 1));
            }
            Item::Join(_) if self.event.is_some() || self.event_pending.is_some() => {
                self.menu = None;
                self.print("Finish the conversation first, then answer (START, Party).", [0x80, 0x80, 0x80, 0x80]);
            }
            Item::Join(yes) => {
                self.menu = None;
                self.invite = None;
                self.party_packet(0x074, vec![yes as u8, 0, 0, 0]);
            }
            Item::LeaveRoom => {
                self.menu = None;
                self.leave_room(0);
            }
            Item::Disengage => {
                self.disengage();
            }
            Item::Close => self.menu = None,
            Item::Weather(w) => {
                self.force_weather(w);
            }
            Item::Time(h) => {
                self.set_time(h);
            }
            Item::StickCam(ud, inverted) => {
                self.settings_dirty = true;
                let s = if ud { &super::menu::STICK_UD } else { &super::menu::STICK_LR };
                s.store(inverted, std::sync::atomic::Ordering::Relaxed);
                let (axis, sense) =
                    (if ud { "up / down" } else { "left / right" }, if inverted { "inverted" } else { "normal" });
                log::info!("stick camera {axis} {sense}");
            }
            Item::TellSound(on) => {
                self.settings_dirty = true;
                self.tell_sound = on;
                log::info!("tell notification sound {}", if on { "on" } else { "off" });
            }
            Item::EmoteMotion(on) => {
                self.emote_motion = on;
            }
            Item::WeatherFx(l) => {
                self.settings_dirty = true;
                self.set_weather_fx(l);
            }
            Item::FirstPerson(on) => {
                self.set_first_person(on);
            }
            Item::Spot(i) => {
                self.menu = None;
                self.go_to_spot(i);
            }
            Item::RunScript(name) => {
                self.menu = None;
                self.script_start = Some(name);
            }
            Item::RemoteOff => {
                if let Some((srv, _)) = self.remote.take() {
                    srv.close();
                }
            }
            Item::StopScript => {
                if let Some(h) = self.script.as_mut() {
                    h.end("stopped from the menu");
                }
            }
            // The menu stays open (the row shows the new value): cycle on.
            Item::CharCap(c) => {
                CHAR_CAP.store(c, std::sync::atomic::Ordering::Relaxed);
                log::info!("characters drawn: {}", if c == 0 { "all".to_string() } else { format!("nearest {c}") });
            }
            Item::SceneRes(m) => {
                self.settings_dirty = true;
                super::menu::SCENE_MODE.store(m, std::sync::atomic::Ordering::Relaxed);
                log::info!("scene resolution: {}", super::menu::scene_mode_text(m));
            }
            Item::FxBudget(b) => {
                crate::render::effects::FX_BUDGET.store(b, std::sync::atomic::Ordering::Relaxed);
                log::info!("effects budget: {}", if b == 0 { "none".to_string() } else { format!("{b} elements") });
            }
            Item::FxThreads(t) => {
                crate::render::effects::FX_THREADS.store(t, std::sync::atomic::Ordering::Relaxed);
                log::info!("effects update threads: {t}");
            }
            Item::WallCheck(on) => {
                crate::render::effects::WALL_CHECK.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("effects behind walls left out: {}", if on { "on" } else { "off" });
            }
            Item::PartyIcons(n) => {
                self.settings_dirty = true;
                super::menu::PARTY_ICONS.store(n, std::sync::atomic::Ordering::Relaxed);
                log::info!("party member icons: {}", super::menu::PARTY_ICON_NAMES[n as usize % 4]);
            }
            Item::DamageNumbers(on) => {
                self.settings_dirty = true;
                crate::render::effects::DAMAGE_NUMBERS.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("damage numbers {}", if on { "on" } else { "off" });
            }
            Item::NearLayer(on) => {
                self.settings_dirty = true;
                crate::render::effects::NEAR_LAYER.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("near effects at quarter resolution {}", if on { "on" } else { "off" });
            }
            Item::Overlays(on) => {
                crate::render::effects::OVERLAYS.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("scenery overlays {}", if on { "on" } else { "off" });
            }
            Item::SceneryMerge(on) => {
                crate::render::zone::MERGE.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("scenery merge {}", if on { "on" } else { "off" });
            }
            Item::SceneryShared(on) => {
                crate::render::zone::SHARED_BUFFERS.store(on, std::sync::atomic::Ordering::Relaxed);
                log::info!("scenery buffers {}", if on { "shared" } else { "per draw" });
            }
            // The menu stays open: the change is heard at once.
            Item::Volume(music) => {
                if music {
                    self.muted.0 = !self.muted.0;
                } else {
                    self.muted.1 = !self.muted.1;
                }
                self.volumes_changed();
            }
        }
    }

    /// The Config menu's settings as they are now.
    fn settings(&self) -> super::settings::Settings {
        use std::sync::atomic::Ordering::Relaxed;
        super::settings::Settings {
            weather_fx: self.weather_fx,
            near_layer: crate::render::effects::NEAR_LAYER.load(Relaxed),
            scene: super::menu::SCENE_MODE.load(Relaxed),
            damage_numbers: crate::render::effects::DAMAGE_NUMBERS.load(Relaxed),
            party_icons: super::menu::PARTY_ICONS.load(Relaxed),
            music: self.volumes.0,
            effects: self.volumes.1,
            music_muted: self.muted.0,
            effects_muted: self.muted.1,
            tell_sound: self.tell_sound,
            auto_sort: super::menu::AUTO_SORT.load(Relaxed),
            sort_type: super::menu::SORT_TYPE.load(Relaxed),
            stick_ud_inverted: super::menu::STICK_UD.load(Relaxed),
            stick_lr_inverted: super::menu::STICK_LR.load(Relaxed),
        }
    }

    fn apply_settings(&mut self, s: &super::settings::Settings) {
        use std::sync::atomic::Ordering::Relaxed;
        self.weather_fx = s.weather_fx.min(super::menu::WEATHER_LEVELS.len() as u8 - 1);
        crate::render::effects::NEAR_LAYER.store(s.near_layer, Relaxed);
        super::menu::SCENE_MODE.store(s.scene, Relaxed);
        crate::render::effects::DAMAGE_NUMBERS.store(s.damage_numbers, Relaxed);
        super::menu::PARTY_ICONS.store(s.party_icons % 4, Relaxed);
        self.volumes = (s.music.min(100), s.effects.min(100));
        self.muted = (s.music_muted, s.effects_muted);
        self.tell_sound = s.tell_sound;
        super::menu::AUTO_SORT.store(s.auto_sort, Relaxed);
        super::menu::SORT_TYPE.store(s.sort_type % 2, Relaxed);
        super::menu::STICK_UD.store(s.stick_ud_inverted, Relaxed);
        super::menu::STICK_LR.store(s.stick_lr_inverted, Relaxed);
        self.volumes_out();
    }

    /// A volume or mute changed in the menu: heard at once, saved when the page closes.
    fn volumes_changed(&mut self) {
        self.settings_dirty = true;
        log::info!(
            "volumes: music {}%{}, effects {}%{}",
            self.volumes.0,
            if self.muted.0 { " (muted)" } else { "" },
            self.volumes.1,
            if self.muted.1 { " (muted)" } else { "" }
        );
        self.volumes_out();
    }

    /// The volumes to the mixer (a muted one at 0).
    fn volumes_out(&mut self) {
        let out = |v: u8, m: bool| if m { 0.0 } else { v as f32 / 100.0 };
        let (m, e) = (out(self.volumes.0, self.muted.0), out(self.volumes.1, self.muted.1));
        if let Some(a) = self.audio.as_mut() {
            a.set_volumes(m, e);
        }
    }

    /// settings.txt written after a Config change, once its menu page has closed (user, 2026-12-28).
    /// A retail option set (Config's retail pages); logged, saved when its page closes. Ids the Vita reads where it
    /// uses them (keyboard 0x42, clipping 0x3e, footsteps 0x3f, area name 0xc0, party icons 0xc2, icon timers 0xc3,
    /// camera senses 0x8b..0x8e) need nothing more.
    fn set_cfg(&mut self, id: u16, v: u32) {
        if self.cfg.set(id, v) {
            self.cfg_dirty = true;
            log::info!("config {id:#04x} = {}", self.cfg.get_i(id));
        }
    }

    /// Writes retail's options (vita/gamecfg_store.rs), this character's under their name.
    fn save_cfg(&mut self) {
        self.cfg_dirty = false;
        let name = (!self.my_name.is_empty()).then_some(self.my_name.as_str());
        self.gamecfg.store(name, &self.cfg);
        match super::gamecfg_store::save(&self.gamecfg) {
            Ok(()) => log::info!("retail config saved"),
            Err(e) => {
                log::warn!("retail config not saved: {e}");
                self.print(&format!("The Config settings could not be saved ({e})."), [0x80, 0x80, 0x80, 0x80]);
            }
        }
    }

    /// Our name known (the zone-in): retail's options for this character. A character with none saved yet starts
    /// with the first-person up / down from vita.txt's invert_y (retail's defaults are invert_y 1; the third-person
    /// stick's is settings.txt's, whose default follows invert_y too).
    fn load_cfg(&mut self, name: &str) {
        let first = !self.gamecfg.characters.contains_key(name);
        self.cfg = self.gamecfg.for_character(Some(name));
        if first && !self.invert_y {
            self.cfg.set(0x8e, 1);
        }
        log::info!("retail config for this character{}", if first { ": none saved yet, defaults" } else { "" });
    }

    fn save_settings(&mut self) {
        self.settings_dirty = false;
        let s = self.settings();
        match super::settings::save(&s) {
            Ok(()) => log::info!("settings saved: {s:?}"),
            Err(e) => {
                log::warn!("settings not saved: {e}");
                self.print(&format!("The settings could not be saved ({e})."), [0x80, 0x80, 0x80, 0x80]);
            }
        }
    }

    /// The weather effects level (menu and scripts).
    fn set_weather_fx(&mut self, level: u8) {
        self.weather_fx = level.min(super::menu::WEATHER_LEVELS.len() as u8 - 1);
        log::info!("weather effects {}", super::menu::level_name(self.weather_fx, self.weather_auto.density));
    }

    /// Our weather forced (menu, user request: testing the looks), or the server's again: blended in over
    /// FORCED_BLEND as a server change would be (LSB: 4..28 Vana'diel minutes, zone.cpp).
    fn force_weather(&mut self, w: Option<u16>) {
        const FORCED_BLEND: f32 = 10.0 * 2.4;
        let was = self.shown_weather();
        self.forced_weather = w;
        let now = self.shown_weather();
        log::info!("weather forced: {w:?} ({} -> {now})", was);
        if now != was {
            self.weather_chain.push((now, Instant::now(), FORCED_BLEND));
            self.effects.set_weather(dat::weather::weather_tag(now), FORCED_BLEND);
        }
    }

    /// Our clock set to `hour` and running on from it (menu, user request: testing the light), or the server's
    /// again. Only the light, sky and clock follow it (status timers keep the server's).
    fn set_time(&mut self, hour: Option<u16>) {
        self.time_offset = None;
        let server = self.vana_minute();
        self.time_offset = hour.map(|h| (h as f32 * 60.0 - server).rem_euclid(1440.0));
        log::info!("time set: {hour:?} (server's {:02}:{:02})", server as u32 / 60, server as u32 % 60);
        // The sky's sun / moon elements keep the place they were made at (their parent snapshot), so a jump in
        // the time restarts the weather folder's generators: the sun, moon and flares come back where the new time
        // puts them.
        self.effects.drop_weathers(usize::MAX);
        self.effects.set_weather(dat::weather::weather_tag(self.shown_weather()), 0.0);
    }

    /// The Vana'diel minute of the day we show: the server's clock (dat::weather::vana_minute in integer
    /// milliseconds: its f64 rem_euclid came out NaN on some frames on the Vita, emulator run 076), plus our set
    /// offset; noon before the clock is known.
    /// The point lights lit this frame (vita/lamps.rs): the zone's and the interior's, at the shown time of day.
    fn update_points(&mut self, view: &Mat4) {
        let day = self.vana_minute() / 1440.0;
        self.points.clear();
        if !LAMPS.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(z) = &self.zone else { return };
        for l in z.lamps.iter().chain(z.sub.iter().flat_map(|s| s.lamps.iter())) {
            if let Some(p) = l.light(day, view) {
                self.points.insert(l.key, p);
            }
        }
    }

    /// The effects' frame (client/mod.rs's fx::Frame): ticks, the shown time of day, the camera, the moon and
    /// weekday from the server's clock; then the CPU update of the elements.
    fn tick_effects(&mut self, view: &Mat4, eye: Vec3, dt: f32, fov: f32) {
        let mut view_rot = *view;
        view_rot.w_axis = glam::Vec4::W;
        // Vana'diel days since the epoch (one Vana minute = 2.4 s).
        let days = self.clock.map(|(t, at)| (t as f64 + at.elapsed().as_secs_f64()) / 2.4 / 1440.0);
        let f = crate::fx::Frame {
            dt: dt * 60.0,
            seconds: dt,
            dayfrac: self.vana_minute() / 1440.0,
            view: *view,
            view_rot,
            eye,
            draw_distance: if self.atmos.reach > 0.0 { self.atmos.reach } else { 2000.0 },
            area_light: Vec3::ONE,
            focal: 192.0 / (fov.to_radians() * 0.5).tan(),
            moon_phase: days.map_or(0, |d| ((d + 0.5) as u64 / 7 % 12) as u32),
            weekday: days.map_or(0, |d| (d as u64 & 7) as u32),
        };
        // Only weathers that fall or blow adapt: a clear night's few weather specks drew Auto down to 35% for slow
        // frames that were the lamps' (console run 109 shot 10).
        let precip = self.fx_gl.stats.precip > 0 && super::menu::layer_weather(self.shown_weather());
        if let Some(line) = self.weather_auto.step(dt, self.last_swap, self.shown_weather(), precip) {
            log::info!("{line}");
        }
        let mode = super::menu::SCENE_MODE.load(std::sync::atomic::Ordering::Relaxed);
        let pct = if mode >= 1000 {
            let zone = self.zone.as_ref().map_or(0, |z| z.id as u32);
            if let Some(line) = self.scene_auto.step(dt, self.last_swap, mode - 1000, zone) {
                log::info!("{line}");
            }
            self.scene_auto.pct()
        } else {
            mode
        };
        crate::render::SCENE_SCALE.store(pct, std::sync::atomic::Ordering::Relaxed);
        // Op 0xab 9: the event holds the weather at full density whatever the setting.
        let density = if self.stage.weather_full {
            1.0
        } else {
            super::menu::level_fixed(self.weather_fx).unwrap_or(self.weather_auto.density)
        };
        self.effects.weather_density = density;
        // Fewer drops at a lower density, each drawn stronger (1 / density: 75% x1.33, 60% x1.67; the user found
        // 1 / sqrt too weak), so the weather still reads while the GPU covers fewer pixels. Not the rain's mist.
        self.fx_gl.weather_alpha = if density > 0.0 { density.recip() } else { 1.0 };
        let now = self.vana_secs();
        self.ships.take_loaded(&mut self.effects, now);
        self.model_inits();
        self.pump_sub_plays(dt * 60.0);
        // The characters with their models in (and engaged PCs' battle sets), for the actions' schedulers.
        let t0 = Instant::now();
        let my_id = self.my_id();
        let looks: Vec<(u32, Option<String>, bool)> = self
            .actors
            .iter()
            .map(|(id, a)| (*id, a.look.clone(), a.motion.status == 1 || a.anim.wants_set()))
            .chain(self.me.as_ref().map(|m| (my_id, m.look.clone(), m.motion.status == 1 || m.anim.wants_set())))
            .collect();
        let mut models = Vec::with_capacity(looks.len());
        for (id, look, engaged) in looks {
            let Some(m) = self.model(&look) else { continue };
            let set = if engaged { self.battle_set(&look) } else { None };
            models.push((id, m, set));
        }
        // Sounds (client/mod.rs): the voices still playing, and under a roof (rain sounds are muffled there).
        if let Some(a) = &self.audio {
            self.effects.set_alive(a.alive());
        }
        if let Some(z) = &self.zone {
            self.effects.set_covered(z.ground.covered(eye));
        }
        let mut chars = HashMap::with_capacity(models.len());
        for (id, model, set) in models {
            let (pos, face, motion, anim, sub, sub_prev, gens_off) = if id == my_id {
                let Some(me) = self.me.as_ref() else { continue };
                (me.drawn, me.face, &me.motion, &me.anim, 0, None, false)
            } else {
                let Some(a) = self.actors.get(&id) else { continue };
                (a.drawn, a.face, &a.motion, &a.anim, a.sub[2], Some(a.sub_prev), a.gens_off)
            };
            let scale = model.ch.scale(motion.graph_size);
            let (status, moving, posed) = (motion.status, anim.ratio > 1e-4, anim.posed.as_slice());
            // The server's / an event's hide only (the desktop's model_hidden): a model faded out by its colour still
            // runs its effects (a worm's `init` starts while it is at alpha 0).
            let hidden = self.shown_alpha(id) <= 0.0;
            chars.insert(
                id,
                FxChar { sub, sub_prev, gens_off, model, set, pos, face, scale, status, moving, posed, hidden },
            );
        }
        // The event's scheduler tasks' effects side (generators, sounds: client/event.rs on_event_scheduler).
        for (file, name, a1, a2) in std::mem::take(&mut self.stage.fx_starts) {
            self.effects.on_event_scheduler(file, name, a1, a2);
        }
        for (file, name, a1, a2) in std::mem::take(&mut self.stage.fx_stops) {
            self.effects.stop_event_scheduler(file, name, a1, a2);
        }
        let actors = FxWorld {
            ships: self.ships.fx_actors(),
            chars,
            me: my_id,
            skill: &self.fx_skill_files,
            emote: &self.fx_emote_files,
            contacts: &self.contacts,
            ground: self.zone.as_ref().map(|z| &z.ground),
        };
        let t1 = Instant::now();
        self.effects.tick(&f, &actors);
        // The cutscene camera's frame on its actors, now that they are placed.
        self.stage.camera_frame(&self.effects, &actors, dt * 60.0);
        drop(actors);
        // The event tasks' camera paths and screen ops (client/mod.rs hands them to its Screen the same way).
        for c in std::mem::take(&mut self.effects.event_cameras) {
            self.stage.fx_camera(&self.index, &c);
        }
        for (code, c, zoom, ticks) in std::mem::take(&mut self.effects.screen_ops) {
            self.stage.fx_op(code, c, zoom, ticks);
        }
        for ticks in std::mem::take(&mut self.effects.event_crosses) {
            self.stage.fx_cross(ticks);
        }
        for name in std::mem::take(&mut self.effects.event_path_stops) {
            self.stage.stop_path(String::from_utf8_lossy(&name.to_le_bytes()).trim_end_matches('\0'));
        }
        // Scheduler ops 0x7c / 0x7d (client/event.rs env_op): the clock an event holds, the weather it holds or
        // blends in. Outside an event the clock op is not applied (as the desktop).
        for op in std::mem::take(&mut self.effects.env_ops) {
            match op {
                crate::fx::EnvOp::Clock(v) if self.event.is_some() => {
                    self.stage.clock = Some(((v % 0x4f_1a00) / 3600) as f32);
                }
                crate::fx::EnvOp::Weather { tag, blend } => {
                    let name = String::from_utf8_lossy(&tag.to_le_bytes()).trim_end_matches('\0').to_string();
                    let secs = blend.max(0) as f32 / 1500.0;
                    match dat::weather::WEATHER_TAGS.iter().position(|t| *t == name) {
                        Some(n) if self.stage.weather.is_some() => {
                            self.stage.weather = Some(n as u16);
                            self.stage.weather_set = true;
                        }
                        Some(n) => self.stage.weather_blends.push((n as u16, secs)),
                        None => log::info!("scheduler weather {name:?}: not a weather tag"),
                    }
                }
                _ => {}
            }
        }
        // Scheduler ops 0x29 / 0x2a / 0xa0 / 0x88 / 0xb1 / 0xb2 (fx ColorOp, client/mod.rs): the model colour's alpha
        // toward its target (the RGB tint not drawn yet). Read for bound actors only (World::actor_alpha).
        for op in std::mem::take(&mut self.effects.fades) {
            use crate::fx::ColorOp;
            let (id, argb, ticks) = match op {
                ColorOp::Drive { actor, argb, ticks } => (actor, argb, ticks),
                ColorOp::Snap(actor, argb) => (actor, argb, 0.0),
                ColorOp::Freeze(actor) => {
                    self.stage.fades.remove(&actor);
                    continue;
                }
            };
            let target = (argb >> 24) as f32;
            // A bound actor's goes to the event's staging, anyone else's to their own colour.
            let (alpha, fades) = if self.event.is_some() && self.stage.poses.contains_key(&id) {
                (&mut self.stage.alpha, &mut self.stage.fades)
            } else {
                (&mut self.colour_alpha, &mut self.colour_fades)
            };
            if ticks <= 0.0 {
                fades.remove(&id);
                alpha.insert(id, target);
            } else {
                let from = alpha.get(&id).copied().unwrap_or(128.0);
                let n = ticks.round().max(1.0);
                fades.insert(id, (target, (target - from) / n, n));
            }
        }
        // The colour fades run on (cutscene.rs Stage::step's rule); back at opaque, the entry goes.
        let ticks = dt * 60.0;
        let alpha = &mut self.colour_alpha;
        self.colour_fades.retain(|id, (target, step, left)| {
            *left -= ticks;
            let a = alpha.entry(*id).or_insert(128.0);
            if *left < 0.0 {
                *a = *target;
                false
            } else {
                *a += *step * ticks;
                true
            }
        });
        let fading = &self.colour_fades;
        self.colour_alpha.retain(|id, a| *a < 128.0 || fading.contains_key(id));
        // An event scheduler's op 0x05 / 0x28 on an actor the event binds (outside events, and for others, the
        // Vita's own motions stand: the actions' are played by World::action_motion).
        let motions = std::mem::take(&mut self.effects.motions);
        if self.event.is_some() {
            for (id, x) in motions {
                if !self.stage.poses.contains_key(&id) {
                    continue;
                }
                let look = if Some(id) == self.me.as_ref().map(|m| m.id) {
                    self.me.as_ref().and_then(|m| m.look.clone())
                } else {
                    self.actors.get(&id).and_then(|a| a.look.clone())
                };
                let Some(model) = self.model(&look) else { continue };
                let set = match self.event_sets.get(&id).and_then(|k| self.sets.get(k)) {
                    Some(SetSlot::Ready(s)) => Some(s.clone()),
                    _ => None,
                };
                if let Some(a) = self.anim_of(id) {
                    a.play_event_op(&model, set.as_deref(), x.as_ref());
                }
            }
        }
        self.input_parts[0] += t1 - t0;
        self.input_parts[1] += t1.elapsed();
        // Op 0xac's death pick, for the death scheduler (client/mod.rs takes it the same way).
        for (id, pick) in std::mem::take(&mut self.effects.death_picks) {
            if let Some(a) = self.actors.get_mut(&id) {
                a.anim.death_pick = pick;
            }
        }
        // Op 0x9a: a model file's 0x1000 generators off / on (client/mod.rs takes them the same way).
        for (id, off) in std::mem::take(&mut self.effects.gens_off) {
            if let Some(a) = self.actors.get_mut(&id) {
                a.gens_off = off;
            }
        }
        // WEAPON SKILLS (user: no effects or sounds): a PC's skill `main` waits until its race skill files are on the
        // caster as motion files (fx tasks run_pending, FUN_100a9230 -> FUN_100d25e0). The Vita plays the motions itself
        // (action_motion, fx::skill_files), so the files only need to count as there; dropped again when the caster's
        // last skill `main` ends. Before, the request was cleared and the effect gave up after 600 ticks.
        for (id, files) in std::mem::take(&mut self.effects.motion_files) {
            log::info!("effects: weapon skill files {files:?} counted as on {id:#x}");
            let v = self.fx_skill_files.entry(id).or_default();
            for f in files {
                if !v.contains(&f) {
                    v.push(f);
                }
            }
        }
        for id in std::mem::take(&mut self.effects.skill_files_done) {
            self.fx_skill_files.remove(&id);
        }
        self.drop_fx_outputs();
        // The effects' sound commands and the zone's ambient loop to the sound thread (dropped without audio).
        let cmds = std::mem::take(&mut self.effects.sound_cmds);
        let ambient = self.effects.ambient(self.vana_minute());
        if let Some(a) = &mut self.audio {
            use crate::fx::sound::SoundCmd;
            for c in cmds {
                match c {
                    SoundCmd::Play { handle, se, vol, pan, stream } => {
                        *self.se_started.entry(se).or_default() += 1;
                        a.play_voice(handle, se, vol, pan, stream);
                    }
                    SoundCmd::Level { handle, vol } => a.voice_level(handle, vol),
                    SoundCmd::Pan { handle, pan } => a.voice_pan(handle, pan),
                    SoundCmd::Stop { handle, ticks } => a.voice_stop(handle, ticks),
                }
            }
            a.ambient(ambient, self.zone.as_ref().map(|z| z.scene));
        }
        self.ships.apply(&mut self.effects, f.dt);
        phase(4);
        {
            let ground = self.zone.as_ref().map(|z| &z.ground);
            let blocked =
                |a: Vec3, b: Vec3, stop: f32, hint: &mut u32| ground.is_some_and(|g| g.sight_blocked(a, b, stop, hint));
            self.fx_gl.check_walls(&self.effects, &f, &blocked);
        }
        self.fx_gl.update(&mut self.effects, &f);
        {
            let ground = self.zone.as_ref().map(|z| &z.ground);
            let bodies = &self.bodies;
            // A character in the line hides it too: an upright cylinder from its feet up its height (y points
            // down), as wide as its bones reach; the line tested at the point nearest the body's axis.
            let blocked = |a: Vec3, b: Vec3, stop: f32, hint: &mut u32| {
                let d = (b - a).normalize_or_zero();
                bodies.iter().any(|&(p, h, w)| {
                    let flat = Vec2::new(d.x, d.z);
                    let to = Vec2::new(p.x - a.x, p.z - a.z);
                    let t = if flat.length_squared() > 1e-6 { to.dot(flat) / flat.length_squared() } else { 0.0 };
                    if t <= 0.0 {
                        return false;
                    }
                    let q = a + d * t;
                    Vec2::new(q.x - p.x, q.z - p.z).length() < w && q.y <= p.y && q.y >= p.y - h
                }) || ground.is_some_and(|g| g.sight_blocked(a, b, stop, hint))
            };
            self.fx_gl.flare_step(&self.effects, &f, &blocked);
        }
    }

    /// client/mod.rs's model schedulers for the others: FUN_1008c480's `init` once a model is in (`inte` for status
    /// 0x22; none seated, none fishing), seeing the wanted sub-animation; FUN_1008ef60's `ini<n>` when a flagged
    /// actor's (monster bit or the server's flag) sub-animation changes. A model's `init` picks its idle state:
    /// the Synergy Furnace's (file 52643) `init` -> `mse0` -> `ids0` .. `ids3` by sub-animation, `ids0` (idle)
    /// switching its glow generators off. Not ported: the weapon glows (wepfx), our own `init`.
    fn model_inits(&mut self) {
        const SUB: [[u8; 4]; 8] = [*b"init", *b"ini1", *b"ini2", *b"ini3", *b"init", *b"ini1", *b"ini2", *b"ini3"];
        let ready: HashSet<u32> =
            self.actors.iter().filter(|(_, a)| self.model(&a.look).is_some()).map(|(id, _)| *id).collect();
        let (mut starts, mut stops, mut inits): (Vec<(u32, [u8; 4])>, Vec<(u32, [u8; 4])>, Vec<(u32, u8)>) =
            (Vec::new(), Vec::new(), Vec::new());
        // The schedulers whose op 0x05 motions we play (Anim): every start but `inte`, and a monster's first `init`.
        let mut plays: Vec<(u32, [u8; 4])> = Vec::new();
        for (id, a) in self.actors.iter_mut() {
            if !ready.contains(id) || a.door != 0 || matches!(a.look_kind, 2..=4) {
                continue;
            }
            let status = a.motion.status;
            let mut queued = false;
            if !a.init_done {
                a.init_done = true;
                if !matches!(status, 6 | 0x32 | 0x38 | 0x3f..=0x53) {
                    queued = true;
                    if status == 0x22 {
                        inits.push((*id, a.sub[2]));
                        starts.push((*id, *b"inte"));
                    } else {
                        inits.push((*id, a.sub[0]));
                        if a.mob || a.sub_flag {
                            plays.push((*id, *b"init"));
                        }
                    }
                }
            }
            let (want, applied, own) = (a.sub[0], a.sub[1], a.sub[2]);
            if (want == 4 && applied == 0) || (want == 0 && applied == 4) {
                a.sub_prev = applied;
                a.sub = [want, want, want];
                continue;
            }
            let flagged = a.mob || a.sub_flag;
            let effects = &self.effects;
            let running = |name: [u8; 4]| {
                (queued && name == *b"init") || effects.actor_scheduler_running(*id, u32::from_le_bytes(name))
            };
            if want < 4 {
                if want == own && want == applied {
                    continue;
                }
                a.sub_prev = applied;
                a.sub[2] = want;
                if flagged && applied != 8 && !running(SUB[want as usize]) {
                    starts.push((*id, SUB[want as usize]));
                }
                a.sub[1] = want;
            } else if flagged && !(want == own && want == applied) && !running(SUB[want as usize & 7]) {
                a.sub_prev = applied;
                a.sub[2] = want;
                if applied != 8 {
                    stops.push((*id, SUB[applied as usize & 7]));
                }
                starts.push((*id, SUB[want as usize & 7]));
                a.sub[1] = want;
            }
        }
        for (id, name) in stops {
            self.effects.stop_actor_scheduler(id, u32::from_le_bytes(name));
        }
        for (id, sub) in inits {
            self.effects.on_init(id, sub);
        }
        for (id, name) in starts {
            self.effects.on_scheduler(id, id, u32::from_le_bytes(name));
            if name != *b"inte" {
                plays.push((id, name));
            }
        }
        // Their op 0x05 motions are ours to play (drop_fx_outputs drops the effects' own): a new one replaces the last
        // one's (op 0x5f stops it). `ini?`'s last motion stays (the sunk worm stays down).
        for (id, name) in plays {
            let Some(m) = self.actors.get(&id).and_then(|a| self.model(&a.look)) else { continue };
            let n = std::str::from_utf8(&name).unwrap_or("");
            let motions = sched_motions(&m, None, n);
            self.sub_plays.retain(|p| p.0 != id);
            let last = motions.len().saturating_sub(1);
            for (i, x) in motions.into_iter().enumerate() {
                let stay = n != "init" && i == last;
                self.sub_plays.push((id, x.at as f32, x, stay));
            }
        }
    }

    /// The sub-animation schedulers' motions whose tick has come (World::sub_plays).
    fn pump_sub_plays(&mut self, ticks: f32) {
        if self.sub_plays.is_empty() {
            return;
        }
        let mut due = Vec::new();
        self.sub_plays.retain_mut(|p| {
            p.1 -= ticks;
            if p.1 <= 0.0 {
                due.push((p.0, p.2.clone(), p.3));
                false
            } else {
                true
            }
        });
        for (id, x, stay) in due {
            let Some(m) = self.actors.get(&id).and_then(|a| self.model(&a.look)) else { continue };
            if let Some(a) = self.actors.get_mut(&id) {
                a.anim.play_sub(&m, &x, stay);
            }
        }
    }

    /// The effects' per-frame requests the Vita does not act on (client/mod.rs takes each): motions, battle lines,
    /// reactions and knockbacks are the Vita's own (Anim, print_battle, react, knock); the rest (event cameras, door
    /// and lift moves, model spawns...) are not ported. Cleared so they do not pile up.
    fn drop_fx_outputs(&mut self) {
        self.fx_prints.append(&mut self.effects.action_prints);
        let e = &mut self.effects;
        e.motions.clear();
        e.self_moves.clear();
        e.anchor_points.clear();
        e.gens_off.clear();
        e.locks.clear();
        e.status_restarts.clear();
        e.weapons.clear();
        e.releases.clear();
        e.loads.clear();
        e.reacts.clear();
        e.guards.clear();
        e.knocks.clear();
        e.entity_scales.clear();
        e.action_prints.clear();
        e.motion_files.clear();
        e.effect_motions.clear();
        e.effect_motions_done.clear();
        e.skill_files_done.clear();
        e.door_moves.clear();
        e.screen_ops.clear();
        e.event_cameras.clear();
        e.event_path_stops.clear();
        e.motion_sets.clear();
        e.look_holds.clear();
        e.motion_locks.clear();
        e.draw_overrides.clear();
        e.step_holds.clear();
        e.weapon_shows.clear();
        e.camera_rigs.clear();
        e.bg_lits.clear();
        e.model_spawns.clear();
        e.model_places.clear();
        e.model_drops.clear();
        e.plate_lifts.clear();
        e.base_resets.clear();
        e.death_picks.clear(); // taken first by tick_effects
        e.races.clear();
        e.lift_moves.clear();
    }

    /// The server's clock now: Vana'diel-epoch seconds (client/mod.rs vana_now).
    fn vana_secs(&self) -> u32 {
        self.clock.map_or(0, |(t, at)| (t as u64 + at.elapsed().as_secs()) as u32)
    }

    fn vana_minute(&self) -> f32 {
        let server = self.clock.map_or(720.0, |(t, at)| {
            let ms = t as u64 * 1000 + at.elapsed().as_millis() as u64;
            let (whole, part) = (ms / 2400, ms % 2400);
            (whole % 1440) as f32 + part as f32 / 2400.0
        });
        // Ops 0x77 / 0xa9 hold the clock while the event runs; an area's `@ini` op 0xc0 fixes its lighting's time
        // (client/mod.rs world_lighting).
        if let Some(m) = self.stage.clock.filter(|_| self.event.is_some()) {
            return m;
        }
        if let Some(v) = self.effects.zone_clock {
            return (v % 5_184_000) as f32 / 3600.0;
        }
        (server + self.time_offset.unwrap_or(0.0)) % 1440.0
    }

    /// The zone's music for what we are doing (client/mod.rs update_audio's world part), and the music task.
    fn update_audio(&mut self, dt: f32) {
        let hour = self.vana_minute() as u32 / 60;
        let Some(a) = self.audio.as_mut() else { return };
        let me = self.me.as_ref();
        let status = me.map_or(0, |m| m.motion.status);
        let my_id = me.map_or(0, |m| m.id);
        let at = me.map(|m| m.drawn);
        // party_battle without a party: a live monster we claimed within 45.
        let battle = !matches!(status, 2 | 3)
            && at.is_some_and(|p| {
                self.actors.values().any(|x| {
                    x.mob
                        && x.claim != 0
                        && x.claim == my_id
                        && !matches!(x.motion.status, 2 | 3)
                        && (x.drawn - p).length() < 45.0
                })
            });
        let cx = crate::audio::MusicContext {
            status,
            hour,
            party: 1,
            party_battle: battle,
            myroom: self.myroom.is_some_and(|r| r.map != 0x2d4),
            basket: false,
        };
        // The event's music slots first, so this frame's choice takes them; then its fades and volumes.
        for (slot, id, vol) in std::mem::take(&mut self.stage.music_slots) {
            log::info!("event music: slot {slot} = {id} (volume {vol})");
            self.music.set_slot_vol(slot, id, vol);
        }
        if let Some(c) = self.music.select(cx) {
            log::info!("music: {c:?}");
            if c.clear {
                a.clear_positions();
            }
            a.change_music(c.id, c.vol, c.vol, c.fade_in, 0x3c, c.save);
        }
        for (mask, level, ticks) in std::mem::take(&mut self.stage.volumes) {
            log::info!("event volume: mask {mask:#x} to {level} over {ticks} ticks");
            a.event_volume(mask, level, ticks);
        }
        for (v, t) in std::mem::take(&mut self.stage.music_fades) {
            a.music_fade(v, t);
        }
        if std::mem::take(&mut self.stage.music_restart) {
            a.restart_music();
        }
        self.stage.music_changing = a.music_changing();
        a.update(dt);
    }

    /// The weather we show: forced, else the server's.
    /// Where we are and what is set, for a screenshot's log line: position, facing, camera, game time, weather, the
    /// effects counts of this frame, and every performance setting (the user often has some changed).
    fn shot_state(&self) -> String {
        use crate::render::effects as fx;
        use std::sync::atomic::Ordering::Relaxed;
        let (id, name) = self.zone.as_ref().map_or((0, String::new()), |z| (z.id, self.area(z.id as u16)));
        let (at, dir) = self.me.as_ref().map_or((Vec3::ZERO, 0), |m| (m.pos, m.dir));
        let min = self.vana_minute();
        let s = &self.fx_gl.stats;
        let on = |b: bool| if b { "on" } else { "off" };
        let budget = fx::FX_BUDGET.load(Relaxed);
        let cap = CHAR_CAP.load(Relaxed);
        format!(
            "{name} ({id}) at ({:.1}, {:.1}, {:.1}) facing {dir}, camera {} (yaw {:.2}, pitch {:.2}, distance {:.1}), {:02}:{:02}{}, weather {}; effects {} drawn, {} in the layer, {} behind walls, glows {} ({}), {} model glows in the late layer; settings: walls {}, near layer {}, glow layer {}, weather {}, budget {}, characters {}, effect threads {}, scene {} ({}%)",
            at.x,
            at.y,
            at.z,
            if self.first_person { "first person" } else { "third person" },
            self.cam.yaw,
            self.cam.pitch,
            self.cam.dist,
            (min / 60.0) as u32 % 24,
            min as u32 % 60,
            if self.time_offset.is_some() { " (set)" } else { "" },
            self.shown_weather(),
            s.drawn,
            s.layered,
            s.walled,
            s.glow_cands,
            self.fx_gl.glow_auto_text(),
            s.late,
            on(fx::WALL_CHECK.load(Relaxed)),
            on(fx::NEAR_LAYER.load(Relaxed)),
            if !fx::GLOW_LAYER.load(Relaxed) {
                "off"
            } else if fx::GLOW_AUTO.load(Relaxed) {
                "auto"
            } else {
                "on"
            },
            super::menu::WEATHER_LEVELS.get(self.weather_fx as usize).map_or("?", |l| l.0),
            if budget == 0 { "none".to_string() } else { budget.to_string() },
            if cap == 0 { "all".to_string() } else { cap.to_string() },
            fx::FX_THREADS.load(Relaxed),
            super::menu::scene_mode_text(super::menu::SCENE_MODE.load(Relaxed)),
            crate::render::SCENE_SCALE.load(Relaxed),
        )
    }

    fn shown_weather(&self) -> u16 {
        self.stage.weather.filter(|_| self.event.is_some()).or(self.forced_weather).unwrap_or(self.weather)
    }

    /// c2s 0x01A on ourselves, action 0x0D, StatusId 0 accept / 1 decline (client/mod.rs send_menu_answer).
    /// FUN_100e9550: a listed member with no name asks for the roster (c2s 0x076), once per table. Not for trusts
    /// (ActIndex >= 0x700): LSB sends their names in the 0x0DD right after its table, and answers 0x076 with a table
    /// that leaves them out (CParty::ReloadPartyMembers: CPartyDefinePacket without loadTrust), which removed them
    /// as soon as they were listed (console run 219).
    fn party_names(&mut self) {
        let nameless = self.party.members().skip(1).any(|m| m.name.is_empty() && m.index < 0x700);
        if nameless && !self.party_asked {
            self.party_asked = true;
            let _ = self.net.commands.send(NetCommand::GroupListReq);
        }
    }

    /// The party window's table with us from our own state (name, vitals and jobs as our panel shows them).
    fn party_slots(&self) -> crate::client::party::Slots {
        let mut me = self.party.own().clone();
        if me.id == 0 {
            me.id = self.my_id();
        }
        me.name = self.my_name.clone();
        if let Some((hp, mp, tp, hpp, mpp)) = self.vitals {
            (me.hp, me.mp, me.tp, me.hpp, me.mpp) = (hp, mp, tp, hpp, mpp);
        }
        self.party.slots_with(&me)
    }

    /// The Party menu's rows (client/partymenu.rs PRTY1 / PRTY2 / PRTY3, cut to what the Vita does now): answering an
    /// invitation, inviting the target, leaving, and the leader's rows.
    fn party_rows(&self, page: Page) -> Vec<(String, Item)> {
        let slots = self.party_slots();
        let me = self.my_id();
        let leader = slots.leaders[0] != 0 && slots.leaders[0] == me;
        // Our party's members other than us: (name, trust).
        let others: Vec<(String, bool)> = slots.slots[..6]
            .iter()
            .flatten()
            .filter(|m| m.id != me && !m.name.is_empty())
            .map(|m| (m.name.clone(), m.index >= 0x700))
            .collect();
        // The alliance: the other parties' leaders by name, whether we are in one and lead it.
        let in_alliance = slots.slots[6..].iter().any(|m| m.is_some());
        let leads_alliance = in_alliance && slots.alliance_leader == me;
        let other_leaders: Vec<String> = slots.leaders[1..]
            .iter()
            .filter(|&&id| id != 0)
            .filter_map(|&id| slots.slots[6..].iter().flatten().find(|m| m.id == id))
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .collect();
        match page {
            Page::Invite { alliance } => {
                let name = self.invite.as_ref().map_or("?".to_string(), |i| i.1.clone());
                let what = if alliance { "alliance" } else { "party" };
                // No text row first: the cursor starts on row 0 (an invitation opens the menu by itself).
                vec![
                    (format!("Join {name}'s {what}"), Item::Join(true)),
                    ("Decline".into(), Item::Join(false)),
                    ("Decide later (START, Party)".into(), Item::Close),
                ]
            }
            // Players only: a trust is released from the action menu (Release), as retail.
            Page::PartyKick => {
                others.into_iter().filter(|(_, trust)| !trust).map(|(n, _)| (n.clone(), Item::PartyKick(n))).collect()
            }
            Page::PartyLeader => {
                others.into_iter().filter(|(_, trust)| !trust).map(|(n, _)| (n.clone(), Item::PartyLeader(n))).collect()
            }
            Page::AllianceKick => other_leaders.into_iter().map(|n| (n.clone(), Item::AllianceKick(n))).collect(),
            Page::AllianceLeader => other_leaders.into_iter().map(|n| (n.clone(), Item::AllianceLeader(n))).collect(),
            _ => {
                let mut v = Vec::new();
                if let Some((alliance, name)) = &self.invite {
                    let what = if *alliance { "alliance" } else { "party" };
                    v.push((format!("Join {name}'s {what}"), Item::Join(true)));
                    v.push((format!("Decline {name}'s invitation"), Item::Join(false)));
                }
                // Invite: a player targeted, not us, not already with us; solo or as the leader.
                let pc = self
                    .target
                    .and_then(|id| self.actors.get(&id).map(|a| (id, a)))
                    .filter(|(id, a)| a.kind == EntityKind::Player && *id != me);
                let in_party = |id: u32| slots.slots.iter().flatten().any(|m| m.id == id);
                let may_invite = slots.leaders[0] == 0 || leader;
                let mut hint = None;
                match pc {
                    Some((id, a)) if may_invite && !in_party(id) => {
                        v.push((format!("Invite {}", a.name), Item::PartyInvite(id, a.index)));
                        // Another party's leader into an alliance: we lead our party, and lead the alliance if we
                        // are in one that has room (LSB refuses a target that leads no party).
                        let room = slots.counts[1] == 0 || slots.counts[2] == 0;
                        if leader && (!in_alliance || (leads_alliance && room)) {
                            v.push((
                                format!("Invite {}'s party to an alliance", a.name),
                                Item::AllianceInvite(id, a.index),
                            ));
                        }
                    }
                    // The hint goes last: the cursor starts on row 0, which must be a choice.
                    None if may_invite => hint = Some(("Invite: target a player first".to_string(), Item::Line)),
                    _ => {}
                }
                if slots.leaders[0] != 0 {
                    if leader && others.iter().any(|o| !o.1) {
                        v.push(("Remove a member".into(), Item::Page(Page::PartyKick)));
                        v.push(("Hand over the lead".into(), Item::Page(Page::PartyLeader)));
                    }
                    v.push(("Leave the party".into(), Item::PartyLeave));
                    // LSB disbands no party in an alliance (0x070 kind 0 needs none).
                    if leader && !in_alliance {
                        v.push(("Disband the party".into(), Item::PartyDisband));
                    }
                    if leader && in_alliance {
                        if leads_alliance && !other_leaders.is_empty() {
                            v.push(("Remove a party from the alliance".into(), Item::Page(Page::AllianceKick)));
                            v.push(("Hand over the alliance lead".into(), Item::Page(Page::AllianceLeader)));
                        }
                        v.push(("Leave the alliance".into(), Item::AllianceLeave));
                        if leads_alliance {
                            v.push(("Disband the alliance".into(), Item::AllianceDisband));
                        }
                    }
                }
                v.extend(hint);
                v
            }
        }
    }

    /// A party packet (client/partymenu.rs packet).
    fn party_packet(&mut self, id: u16, body: Vec<u8>) {
        log::info!("party: c2s 0x{id:03X} {body:02x?}");
        let _ = self.net.commands.send(NetCommand::Packet { id, body });
    }

    fn answer_raise(&mut self, yes: bool) {
        let Some(me) = &self.me else { return };
        log::info!("raise {}", if yes { "accepted" } else { "declined" });
        let mut body = crate::client::net::action_body(me.id, me.index, 0x0D);
        body[8..12].copy_from_slice(&(!yes as u32).to_le_bytes());
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x01A, body });
    }

    /// The USB keyboard's frame (vita/keyboard.rs): its keys into retail's key layer, its movement / camera keys into
    /// the pad's sticks where they are idle, and the typed chat line.
    /// Autorun (key function 0x1c; client/mod.rs's port of FUN_10151910 / FUN_100a6240): the key toggles it; the
    /// first move while it is on becomes its way (a world-space vector), so pressed standing still it ends at once
    /// and does nothing. Running on, sideways input steers it 2 degrees a tick, input against it ends it (free
    /// camera: within 23.6 degrees of straight back; first person dot < -0.5; locked on dot < 0.3), and an event,
    /// being KO'd or held, resting / seated and the like, no speed (Bind), logging out and a zone change end it.
    /// Locked on, it closes in on the target. The stick is replaced by the run's way for move_me.
    fn autorun_frame(&mut self, pad: &mut Pad, toggle: bool, dt: f32) {
        if toggle && self.event.is_none() {
            self.autorun = !self.autorun;
            self.autorun_dir = Vec3::ZERO;
        }
        if !self.autorun {
            return;
        }
        let (status, speed) = self.me.as_ref().map_or((0, 0), |m| (m.motion.status, m.motion.speed));
        let ends = self.event.is_some()
            || self.ko()
            || self.effect_held()
            || self.logout_at.is_some()
            || speed == 0
            || matches!(status, 6 | 7 | 0x21 | 0x26..=0x2c | 0x2f | 0x30 | 0x32..=0x35 | 0x38..=0x53);
        let f = Vec3::new(self.cam.yaw.cos(), 0.0, self.cam.yaw.sin());
        let right = f.cross(Vec3::NEG_Y);
        let [x, y] = if pad.left[0].hypot(pad.left[1]) >= 0.05 { pad.left } else { [0.0, 0.0] };
        let step = f * -y + right * x;
        let locked = self.lock.is_some();
        if !ends && self.autorun_dir != Vec3::ZERO && step != Vec3::ZERO {
            let (i, r) = (step.normalize(), self.autorun_dir);
            let dot = i.dot(r);
            let against = if self.first_person {
                dot < -0.5
            } else if locked {
                dot < 0.3
            } else {
                dot < 0.0 && i.cross(r).y.abs() < 0.4
            };
            if against {
                self.autorun = false;
                self.autorun_dir = Vec3::ZERO;
                pad.left = [0.0, 0.0];
                log::info!("keys: autorun ended by input against it");
                return;
            }
        }
        if self.autorun_dir == Vec3::ZERO && step != Vec3::ZERO {
            self.autorun_dir = step.normalize();
            log::info!("keys: autorun on");
        }
        if ends || self.autorun_dir == Vec3::ZERO {
            self.autorun = false;
            self.autorun_dir = Vec3::ZERO;
            return;
        }
        if locked {
            pad.left = [0.0, -1.0];
            return;
        }
        if x != 0.0 {
            let d = self.autorun_dir;
            let a = d.x.atan2(d.z) + 2.0 * x * dt * 60.0 * 0.017452778;
            self.autorun_dir = Vec3::new(a.sin(), 0.0, a.cos());
        }
        let d = self.autorun_dir;
        pad.left = [d.dot(right), -d.dot(f)];
    }

    fn keyboard_frame(&mut self, pad: &mut Pad, dt: f32) {
        let can_open = self.ime.is_none() && self.logout_at.is_none();
        let window = self.menu.is_some()
            || self.actmenu.is_some()
            || self.mogdoor.is_some()
            || self.money.is_some()
            || self.event.as_ref().is_some_and(|e| e.choice().is_some())
            || self.focus != 0;
        let k = self.keyboard.frame(dt, &self.cfg, &self.history, can_open, window);
        // While typing the movement keys give nothing (Input: typing), but autorun runs on, as retail's.
        pad.right_keys = self.keyboard.sticks(&mut pad.left, &mut pad.right);
        let acts = self.keyboard.acts(window);
        self.autorun_frame(pad, acts.autorun, dt);
        // Walking: a third of full speed (move_me's tier 1 / 3; retail caps a walk there).
        if self.keyboard.walk {
            let m = pad.left[0].hypot(pad.left[1]);
            if m > 0.5 {
                pad.left = [pad.left[0] * 0.5 / m, pad.left[1] * 0.5 / m];
            }
        }
        if acts.focus && self.event.is_none() {
            self.focus_cycle();
        }
        let mut buttons = acts.buttons;
        if self.focus != 0 {
            // The focused element takes the arrows, Enter and Esc; the rest (the pad too) act as before.
            let keys =
                buttons & (button::UP | button::DOWN | button::LEFT | button::RIGHT | button::CROSS | button::CIRCLE);
            let pressed = keys & !self.focus_was;
            self.focus_was = keys;
            buttons &= !keys;
            self.focus_keys(pressed);
        } else {
            self.focus_was = 0;
        }
        pad.buttons |= buttons;
        self.key_target = acts.target;
        if acts.heal && self.event.is_none() {
            self.send_line("/heal");
        }
        let sound = if k.send.is_some() {
            Some(crate::audio::Ui::Select)
        } else if k.closed {
            Some(crate::audio::Ui::Cancel)
        } else {
            None
        };
        if let Some(s) = sound
            && let Some(a) = self.audio.as_mut()
        {
            a.ui(s);
        }
        if let Some(line) = k.send {
            self.send_line(&line);
        }
    }

    /// Num+ (client/mod.rs log_cycle, FUN_10151550): SE 0013 and the next of none / chat log / status icons; the
    /// icons only while we have some.
    fn focus_cycle(&mut self) {
        let was = self.focus;
        self.focus = (self.focus + 1) % 3;
        if self.focus == 2 && self.status_icons().is_empty() {
            self.focus = 0;
        }
        if was == 1 {
            self.log.big = self.focus_big;
            self.log.scroll = 0;
        }
        if self.focus == 1 {
            self.focus_big = self.log.big;
            self.log.big = true;
        }
        self.focus_cursor = 0;
        self.ui_se(crate::audio::Ui::Close);
    }

    /// A focused element's keys (client/buffs.rs key; logwindo's messages): the log scrolls (Up / Down a line,
    /// Left / Right three); the icons move the cursor (13 a row, as drawn), Enter cancels a cancellable effect
    /// (c2s 0x0F1, the icon goes at once); Esc leaves either.
    fn focus_keys(&mut self, pressed: u32) {
        use crate::audio::Ui as Se;
        if pressed & button::CIRCLE != 0 {
            if self.focus == 1 {
                self.log.big = self.focus_big;
                self.log.scroll = 0;
            }
            self.focus = 0;
            return self.ui_se(Se::Cancel);
        }
        if self.focus == 1 {
            for (b, n) in [(button::UP, 1), (button::DOWN, -1), (button::LEFT, 3), (button::RIGHT, -3)] {
                if pressed & b != 0 {
                    self.log.scroll_by(n);
                }
            }
            return;
        }
        let list = self.status_icons();
        if list.is_empty() {
            self.focus = 0;
            return;
        }
        const ROW: usize = 13;
        let n = list.len();
        let at = self.focus_cursor.min(n - 1);
        let mut to = at;
        if pressed & button::LEFT != 0 {
            to = (at + n - 1) % n;
        } else if pressed & button::RIGHT != 0 {
            to = (at + 1) % n;
        } else if pressed & button::UP != 0 && at >= ROW {
            to = at - ROW;
        } else if pressed & button::DOWN != 0 && at + ROW < n {
            to = at + ROW;
        }
        if to != at {
            self.ui_se(Se::Cursor);
        }
        self.focus_cursor = to;
        if pressed & button::CROSS != 0 {
            let id = list[to].0;
            let can = self.status_file.as_deref().and_then(|f| dat::statusinfo::flags(f, id)).is_some_and(|f| f.0);
            if can {
                let _ = self.net.commands.send(NetCommand::CancelStatus(id));
                if let Some(b) = self.buffs.iter_mut().find(|b| **b == id) {
                    *b = 0xffff;
                }
                log::info!("status {id} cancelled");
                self.ui_se(Se::Select);
            } else {
                self.ui_se(Se::Error);
            }
        }
    }

    fn ui_se(&mut self, s: crate::audio::Ui) {
        if let Some(a) = self.audio.as_mut() {
            a.ui(s);
        }
    }

    /// The keyboard's line, once it is closed.
    fn keyboard(&mut self) {
        let Some(ime) = &mut self.ime else { return };
        let Some(r) = ime.poll() else { return };
        self.ime = None;
        // A script's answer (test.keyboard): the dialog was aborted, the text stands in for what was typed.
        let r = self.ime_answer.take().map(Some).unwrap_or(r);
        // The keyboard's buttons are still down this frame: they must not act again in the world.
        self.pad_was = u32::MAX;
        if self.search.asking_name {
            self.search_name_typed(r);
            return;
        }
        if let Some(line) = r {
            self.send_line(&line);
        }
    }

    /// A typed (or remembered) line: `!...` goes to the server's GM commands, `/...` is one of ours, else a say.
    fn send_line(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        log::info!("typed: {line}");
        let t_line = Instant::now();
        menu::remember(&mut self.history, line);
        save_history(&self.history);
        self.send_line_rest(line);
        if t_line.elapsed() > Duration::from_millis(20) {
            log::info!("slow typed line: {:.1} ms", t_line.elapsed().as_secs_f32() * 1e3);
        }
    }

    fn send_line_rest(&mut self, line: &str) {
        let grey = [0x80, 0x80, 0x80, 0x80];
        if let Some(args) = line.strip_prefix("/lua ").or((line == "/lua").then_some("")) {
            self.lua_command(args);
            return;
        }
        if line.starts_with('!') {
            self.print(&format!("> {line}"), grey);
            let _ = self.net.commands.send(NetCommand::Chat { kind: 0, text: line.to_string() });
            return;
        }
        let Some(cmd) = line.strip_prefix('/') else {
            // A line without a command goes out in the chat mode (client/textcmd.rs: chat_prefix + line).
            let moded = format!("{}{line}", self.chat_prefix);
            if self.chat_prefix == "/shout " {
                self.chat_prefix = self.chat_prev.clone();
            }
            return self.send_line_rest(&moded);
        };
        let (verb, rest) = cmd.split_once(' ').map_or((cmd, ""), |(v, r)| (v, r.trim()));
        match verb.to_ascii_lowercase().as_str() {
            "logout" | "logoff" | "quit" => self.logout(),
            "s" | "say" => self.say(0, rest),
            "sh" | "shout" => self.say(1, rest),
            "p" | "party" => self.say(4, rest),
            "l" | "linkshell" => self.say(5, rest),
            "l2" | "linkshell2" => self.say(0x1b, rest),
            "y" | "yell" => self.say(0x1a, rest),
            "t" | "tell" => match rest.split_once(' ') {
                Some((to, text)) if !text.trim().is_empty() => {
                    self.print(&format!(">>{to} : {}", text.trim()), [0x80, 0x60, 0x80, 0x80]);
                    let _ = self.net.commands.send(NetCommand::Tell { name: to.to_string(), text: text.trim().into() });
                }
                _ => self.print("/tell <name> <message>", grey),
            },
            "chatmode" => self.chat_mode(rest),
            "heal" => {
                let _ = self.net.commands.send(NetCommand::Heal(0));
            }
            // FUN_1007a7a0: /attack toggles (on the target), "on" / "off".
            "attack" | "a" => {
                let off = rest.trim() == "off" || (rest.trim() != "on" && self.engaged());
                match self.target {
                    _ if off => self.disengage(),
                    Some(t) if self.attackable(t) => self.attack(t),
                    _ => self.print("/attack: target a monster first.", grey),
                }
            }
            "check" | "c" => self.check(),
            "ma" | "magic" | "nin" | "ninjutsu" | "so" | "song" | "ja" | "jobability" | "ws" | "weaponskill"
            | "pet" => self.typed_action(&verb.to_ascii_lowercase(), rest),
            "dismount" => {
                if let Some(me) = &self.me {
                    let _ = self.net.commands.send(NetCommand::Act { target: me.id, index: me.index, action: 0x12 });
                }
            }
            v if self.emotes.contains_key(v) => self.emote(self.emotes[v], rest),
            _ => self.print(
                &format!(
                    "/{verb}: not known here (/say /shout /party /linkshell /linkshell2 /yell /tell /chatmode /heal /attack /check /ma /ja /ws /pet /dismount /logout, emotes)"
                ),
                grey,
            ),
        }
    }

    /// An emote (client/textcmd.rs emote, FUN_1007fcc0): "text" / "motion" first picks the mode, the target is the
    /// current one (not ourselves). The server's 0x05A prints and plays it (on_emote). /bell takes a note, /jobemote
    /// a job (ours when none is given).
    fn emote(&mut self, cid: u16, rest: &str) {
        let number = ((cid + 0x5e) & 0xff) as u8;
        let param: u16 = match number {
            43 => 1,
            65..=68 => (number - 63) as u16,
            96 => 0x35,
            73 => {
                // client/textcmd.rs emote: the note (BELL), C4 without one; no target, mode 0.
                let note = rest.split_whitespace().next();
                let Some(param) = (match note {
                    None => Some(6),
                    Some(n) => BELL.iter().find(|(b, _)| b.eq_ignore_ascii_case(n)).map(|b| b.1),
                }) else {
                    self.print("/bell: an unknown note.", [0x80, 0x80, 0x80, 0x80]);
                    return;
                };
                let body = crate::client::wire::emote_body(0, 0, number, 0, param);
                let _ = self.net.commands.send(NetCommand::Packet { id: 0x05D, body });
                return;
            }
            74 => {
                // The job first (its abbreviation; ours from a menu, which gives none), param job + 0x1e, mode 0.
                let job = rest.split_whitespace().next();
                let j = match job {
                    Some(n) => {
                        crate::client::items::JOBS.iter().position(|j| !j.is_empty() && j.eq_ignore_ascii_case(n))
                    }
                    None => self.jobs.map(|((main, _), _)| main as usize),
                };
                let Some(j) = j.filter(|&j| j > 0) else {
                    self.print("/jobemote <job>", [0x80, 0x80, 0x80, 0x80]);
                    return;
                };
                j as u16 + 0x1e
            }
            _ => 0,
        };
        let rest = if number == 74 { rest.split_once(' ').map_or("", |r| r.1) } else { rest };
        let mode = match rest.split_whitespace().next() {
            Some(w) if w.starts_with("text") => 1,
            Some(w) if w.starts_with("motion") => 2,
            _ => 0,
        };
        let my_id = self.my_id();
        let (target, index) = self
            .target
            .filter(|&t| t != my_id)
            .and_then(|t| self.actors.get(&t).map(|a| (t, a.index)))
            .unwrap_or((0, 0));
        let mode = if number == 74 { 0 } else { mode };
        log::info!("emote {number} (mode {mode}, param {param}) at {target:#x}");
        let body = crate::client::wire::emote_body(target, index, number, mode, param);
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x05D, body });
    }

    /// /chatmode (client/textcmd.rs chat_mode, the modes the Vita can send): no word prints the mode; say,
    /// shout, party, linkshell, yell, or tell with a name set it. Shout is for one line (set_chat_mode keeps the mode
    /// before it).
    fn chat_mode(&mut self, rest: &str) {
        let mut words = rest.split_whitespace();
        let prefix = match words.next().map(str::to_ascii_lowercase).as_deref() {
            None => return self.print(&format!("(chatmode : {})", self.chat_prefix), [0x80, 0x80, 0x80, 0x80]),
            Some("say" | "s") => "/say ".to_string(),
            Some("shout" | "sh") => "/shout ".to_string(),
            Some("party" | "p") => "/party ".to_string(),
            Some("linkshell" | "l") => "/linkshell ".to_string(),
            Some("linkshell2" | "l2") => "/linkshell2 ".to_string(),
            Some("yell" | "y") => "/yell ".to_string(),
            Some("tell" | "t") => match words.next() {
                Some(name) => format!("/tell {name} "),
                None => return self.print("/chatmode tell <name>", [0x80, 0x80, 0x80, 0x80]),
            },
            Some(w) => return self.print(&format!("/chatmode {w}: not on the Vita"), [0x80, 0x80, 0x80, 0x80]),
        };
        if self.chat_prefix != "/shout " {
            self.chat_prev = self.chat_prefix.clone();
        }
        self.chat_prefix = prefix;
    }

    /// c2s 0x0B5 of `kind`, echoed to our log as the server does not send our own lines back.
    fn say(&mut self, kind: u8, text: &str) {
        if text.is_empty() {
            return;
        }
        // Echoed as the server's own lines of that kind read (client/chatline.rs): format and log colour by mode
        // ("[2]<name>" for linkshell 2, the area for a yell).
        let zone_id = self.zone.as_ref().map_or(0, |z| z.id);
        let zone = if kind == 0x1a { self.area(zone_id) } else { String::new() };
        let me = self.my_name.clone();
        let Some((line, mode)) = crate::client::chatline::chat_line(kind, 0, zone_id, &me, text, &zone, false) else {
            return;
        };
        let colour = self.battle.as_ref().map_or([0x80; 4], |bt| bt.colour_in(mode, &self.cfg));
        self.chat_call(&line, mode);
        self.print(&line, colour);
        let _ = self.net.commands.send(NetCommand::Chat { kind, text: text.to_string() });
    }

    /// The menu, or the Mog House door's: a list box on the left.
    fn draw_menu(&self, hud: &mut Hud) {
        if let Some(m) = &self.mogdoor {
            let (title, rows) = self.mogdoor_rows();
            draw_list(hud, &title, &rows, m.sel);
        }
        if let Some(m) = &self.actmenu {
            let (title, rows) = self.actmenu_rows();
            let rows: Vec<(String, [u8; 4])> =
                rows.into_iter().map(|(t, ok)| (t, if ok { WHITE } else { [128, 128, 128, 255] })).collect();
            draw_list(hud, &title, &rows, m.top().1);
        }
        let Some(m) = &self.menu else { return };
        let rows: Vec<(String, [u8; 4])> = self
            .menu_rows()
            .iter()
            .cloned()
            .map(|(l, i)| {
                let colour = match i {
                    // The Items list (user): worn green, usable yellow.
                    Item::Page(Page::ItemSub(c, k)) if self.equip.contains(&Some((c, k))) => WORN_GREEN,
                    // A worn linkshell item, in the Items and Linkshell lists.
                    Item::Page(Page::ItemSub(c, k)) | Item::LsRow(c, k) if self.ls_worn_at(c, k) => WORN_GREEN,
                    // Manual sort: the held row light blue, else the Items list's colours.
                    Item::SortMove(k) if self.item_view.held == Some(k) => HELD_BLUE,
                    Item::SortMove(k) if self.equip.contains(&Some((0, k))) => WORN_GREEN,
                    Item::SortMove(k) if self.item_usable(0, k) || self.synth_crystal_at(0, k) => USABLE_YELLOW,
                    // Crystals too (their Use opens synthesis; retail FUN_101e2a40 colours type 8 yellow).
                    Item::Page(Page::ItemSub(c, k)) if self.item_usable(c, k) || self.synth_crystal_at(c, k) => {
                        USABLE_YELLOW
                    }
                    _ if menu::usable(&i) || i_line(&i) => WHITE,
                    _ => GREY,
                };
                (l, colour)
            })
            .collect();
        if m.is_main() {
            // Retail's main menu stands at the right edge, a narrow column.
            draw_list_at(hud, render::W as f32 - 224.0, 200.0, m.title(), &rows, Some(m.cursor));
        } else if m.page == Page::Status || matches!(m.page, Page::KeyDesc(_) | Page::JournalDesc(..)) {
            draw_list_at(hud, 24.0, 520.0, m.title(), &rows, None);
        } else {
            // An item's sub-menu is titled with its name.
            let title = match m.page {
                Page::ItemSub(c, i) => self.inv.get(&(c, i)).map(|s| self.item_name(s.0)),
                // A hand-over is titled with the NPC's name.
                Page::Trade => self.trade.npc.map(|(n, _)| format!("Trade: {}", self.trade_name(n))),
                p if p.is_guild() => self.guild_title(p),
                Page::LinkshellSub(..) | Page::LinkshellSwitch(..) | Page::LinkshellDrop(..) => self.ls_title(m.page),
                Page::Bazaar => Some(self.bazaar_title()),
                Page::BazaarConfirm(slot, price) => Some(self.bazaar_confirm_title(slot, price)),
                Page::SearchResults | Page::SearchPerson(_) => self.search_title(m.page),
                Page::MissionLog(_) | Page::QuestArea(_) => self.journal_title(m.page),
                p if p.is_shop() => self.shop_title(p),
                Page::Items => Some("Items   (TRIANGLE: Sort)".into()),
                Page::ItemSortManual => Some(self.manual_title()),
                Page::RecycleBin => Some(self.bin_title()),
                _ => None,
            };
            let theirs = m.page == Page::Trade && self.trade.theirs_at.is_some();
            // A shop's lists show 16 rows, so its gil window below stays clear of the chat log.
            let shown = if m.page.is_shop() { 16 } else { 20 };
            let title = title.as_deref().unwrap_or(m.title());
            let bottom = draw_list_n(hud, 24.0, 340.0, title, &rows, (!theirs).then_some(m.cursor), shown);
            // A shop's own gil window under its list (retail's "Current Gil").
            if m.page.is_shop() {
                // inventory.rs gil_text (desktop-only module): thousands separated, "  G".
                let g = self.inv.get(&(0, 0)).map_or(0, |s| s.1).min(999_999_999);
                let gil = match g {
                    0..1000 => format!("{g}  G"),
                    1000..1_000_000 => format!("{},{:03}  G", g / 1000, g % 1000),
                    _ => format!("{},{:03},{:03}  G", g / 1_000_000, g / 1000 % 1000, g % 1000),
                };
                hud.panel(24.0, bottom + 4.0, 200.0, 44.0, 1.0);
                hud.say("Current Gil", 36.0, bottom + 8.0, [200, 200, 255, 255]);
                hud.say(&gil, 24.0 + 200.0 - 12.0 - hud.say_width(&gil), bottom + 26.0, WHITE);
            }
            if m.page == Page::Trade && self.trade.is_open() {
                self.draw_trade_theirs(hud);
            }
            // A shop's ware (not ours yet): its description by id.
            if let Some((idx, id)) = self.shop_hovered_ware(m) {
                self.draw_item_panel(hud, (0xfe, idx), id, None, None, false, 24.0 + 340.0 + 8.0, 72.0, None);
            }
            if let Some(id) = self.guild_hovered_ware(m) {
                let at = (0xfd, m.cursor.min(255) as u8);
                self.draw_item_panel(hud, at, id, None, None, false, 24.0 + 340.0 + 8.0, 72.0, None);
            }
            if let Some(key) = self.hovered_item(m) {
                let x = 24.0 + 340.0 + 8.0;
                let mut y = self.draw_item_info(hud, key, x, 72.0, None);
                // The worn item(s) it would replace, below, while room is left on screen.
                for (k, worn) in self.worn_for_equip(m).into_iter().enumerate() {
                    if y + 22.0 + 8.0 + 48.0 > render::H as f32 - 80.0 {
                        break;
                    }
                    hud.panel(x, y + 4.0, 370.0, 20.0, 1.0);
                    hud.say("Equipped now:", x + 8.0, y + 6.0, [160, 160, 200, 255]);
                    y = self.draw_item_info(hud, worn, x, y + 24.0, Some(k));
                }
            }
        }
    }

    /// The item under the menu's cursor: an Items row, an equipment slot's worn item, or a candidate for a slot.
    fn hovered_item(&self, m: &Menu) -> Option<(u8, u8)> {
        let rows = self.menu_rows();
        match rows.get(m.cursor)?.1 {
            _ if matches!(m.page, Page::ItemSub(..) | Page::DropAsk(..) | Page::EquipPick(..)) => match m.page {
                Page::ItemSub(c, i) | Page::DropAsk(c, i, _) | Page::EquipPick(c, i, _) => Some((c, i)),
                _ => None,
            },
            _ if matches!(m.page, Page::ShopCount(true, _) | Page::GuildCount(true, _)) => match m.page {
                Page::ShopCount(true, i) | Page::GuildCount(true, i) => Some((0, i)),
                _ => None,
            },
            Item::ShopRow(true, i) | Item::SynthCrystalPick(i) | Item::SynthPut(_, i) | Item::SortMove(i) => {
                Some((0, i))
            }
            Item::BinTake(i) | Item::BinNo(i, _) => Some((17, i)),
            Item::GuildSlot(i) | Item::BazaarSlot(i) => Some((0, i)),
            Item::SynthSlot(k) => Some(self.synth_slot_inv(k)?),
            Item::UseItem(c, i) | Item::Describe(c, i) | Item::Page(Page::ItemSub(c, i)) => Some((c, i)),
            Item::Equip(_, c, i) if i != 0 => Some((c, i)),
            Item::Page(Page::EquipFor(k)) => self.equip[k as usize],
            _ => None,
        }
    }

    /// Retail's item info window (client/iteminfo.rs build: name, Rare / Ex / Aug / Temp marks, skill or slot and
    /// races, description, level and jobs, augments, charges / signature / item level) beside the list; a long one
    /// in pages that L / R turn.
    /// The item's description panel at (x, y); `worn` Some(k): the k-th worn item beside an Equip row (its own cache
    /// and icon, always its first page). Returns the panel's bottom.
    fn draw_item_info(&self, hud: &mut Hud, (c, i): (u8, u8), x: f32, y: f32, worn: Option<usize>) -> f32 {
        let Some(&(id, _, ext)) = self.inv.get(&(c, i)) else { return y };
        let equipped = self.equip.contains(&Some((c, i)));
        self.draw_item_panel(hud, (c, i), id, ext, Some(c), equipped, x, y, worn)
    }

    /// draw_item_info for any item: `key` names it in the cache (an inventory slot, or (0xff, k) a trade partner's
    /// slot k), `container` None for items not ours.
    #[allow(clippy::too_many_arguments)]
    fn draw_item_panel(
        &self,
        hud: &mut Hud,
        (c, i): (u8, u8),
        id: u16,
        ext: Option<[u8; 24]>,
        container: Option<u8>,
        equipped: bool,
        x: f32,
        y: f32,
        worn: Option<usize>,
    ) -> f32 {
        use crate::client::iteminfo;
        let (cache, icon_of, icon_id) = match worn {
            Some(k) => (&self.item_info_worn[k], &self.info_icon_worn[k], INFO_ICON_WORN + k as u16),
            None => (&self.item_info, &self.info_icon, INFO_ICON),
        };
        let worn = worn.is_some();
        let Some(rec) = self.item_rec(id) else { return y };
        // Worn or not is part of the key (the name's tint), so an Equip / Unequip redraws it.
        // A charged item's timer (time to reuse / until ready) counts down: its key takes the second, so the panel
        // is rebuilt once a second (user) and not every frame.
        let now = self.vana_secs();
        let key = (c, i, id, equipped, if rec.max_charges != 0 { now } else { 0 });
        let fresh = cache.borrow().as_ref().is_none_or(|(k, _)| *k != key);
        if fresh {
            let cx = iteminfo::Ctx { now, equipped, container, ..Default::default() };
            let t = &self.item_texts;
            let aug = t.aug_ctx();
            let info =
                iteminfo::build(&rec, ext.as_ref(), &cx, &|g, k| t.msg(g, k), &|s| hud.say_width(s), aug.as_ref());
            *cache.borrow_mut() = Some((key, Rc::new(info)));
            if !worn {
                self.info_page.set(0);
            }
        }
        let Some(info) = cache.borrow().as_ref().map(|i| i.1.clone()) else { return y };
        let page = if worn { 0 } else { self.info_page.get().min(info.pages.len().saturating_sub(1)) };
        let Some(codes) = info.pages.get(page) else { return y };
        // The icon, tinted (a linkshell's colour), into the atlas once per item shown.
        if icon_of.get() != Some((id, info.icon_tint))
            && let Some((w, h, mut px)) = rec.icon_rgba()
        {
            let [b, g, r, _] = info.icon_tint.to_le_bytes().map(|v| v as u32);
            for p in px.chunks_mut(4) {
                for (k, m) in [r, g, b].into_iter().enumerate() {
                    p[k] = (p[k] as u32 * m / 0x80).min(255) as u8;
                }
            }
            hud.set_icon(icon_id, w, h, &px);
            icon_of.set(Some((id, info.icon_tint)));
        }
        const W: f32 = 370.0;
        let rows = codes.len().clamp(3, 12);
        hud.panel(x, y, W, 8.0 + 16.0 * rows as f32, 1.0);
        let col = |c: u32| c.to_le_bytes();
        let white = 0x8080_8080u32;
        let more = [0x81u8, 0xa5];
        // Right-aligned text ending at rx.
        let right = |hud: &mut Hud, s: &[u8], rx: f32, ry: f32, c: u32| {
            let w = hud.width(s) as f32;
            hud.text_bgra(s, rx - w, ry, col(c));
        };
        for (k, &code) in codes.iter().enumerate() {
            let ry = y + 4.0 + 16.0 * k as f32;
            let text = |hud: &mut Hud, s: &str, c: u32| {
                hud.text_bgra(&dat::font::encode_sjis(s), x + 51.0, ry, col(c));
            };
            match code {
                1 => {
                    hud.icon(icon_id, x + 8.0, y + 12.0, 32.0, 255);
                    text(hud, &info.name, info.name_tint);
                    // The marks (windowps 293 Aug, 294 Rare, 295 Ex, 296 Temp; 842 Alt) as tags at the right.
                    let mut tags: Vec<&str> = info
                        .marks
                        .iter()
                        .map(|m| match m {
                            293 => "Aug",
                            294 => "Rare",
                            295 => "Ex",
                            _ => "Temp",
                        })
                        .collect();
                    if info.alt {
                        tags.insert(0, "Alt");
                    }
                    let mut tx = x + W - 8.0;
                    for t in tags.iter().rev() {
                        let w = hud.say_width(t) + 6.0;
                        tx -= w;
                        hud.rect(tx, y + 4.0, w - 2.0, 15.0, [70, 60, 110, 255]);
                        hud.say(t, tx + 2.0, y + 4.0, [255, 230, 160, 255]);
                        tx -= 2.0;
                    }
                    let mut lx = x + 51.0;
                    for part in &info.line2 {
                        lx = hud.text_bgra(&dat::font::encode_sjis(part), lx, y + 20.0, col(white));
                    }
                }
                10..=29 => {
                    if let Some(l) = info.desc.get(code as usize - 10) {
                        text(hud, l, white);
                    }
                }
                0x1e..=0x31 => {
                    if let Some(l) = info.augs.get(code as usize - 0x1e) {
                        text(hud, l.trim_end_matches('\n'), 0x8080_8050);
                    }
                }
                0x32..=0x3b => {
                    if let Some(l) = info.jobs.get(code as usize - 0x32) {
                        text(hud, l, white);
                    }
                }
                0x3c..=0x3e | 0x46..=0x48 => {
                    let (s, tint) = match code % 10 {
                        0 => (&info.extra, info.extra_tint),
                        1 => (&info.sig, white),
                        _ => (&info.ilvl, white),
                    };
                    let s = dat::font::encode_sjis(s);
                    if code >= 0x46 {
                        right(hud, &s, x + W - 30.0, ry, tint);
                        right(hud, &more, x + W - 10.0, ry, white);
                    } else {
                        right(hud, &s, x + W - 10.0, ry, tint);
                    }
                }
                0x50 => right(hud, &more, x + W - 10.0, ry, white),
                _ => {}
            }
        }
        let bottom = y + 8.0 + 16.0 * rows as f32;
        if info.pages.len() > 1 && !worn {
            let s = format!("L / R  page {} of {}", page + 1, info.pages.len());
            let w = hud.say_width(&s);
            hud.rect(x, bottom, W, 20.0, [10, 10, 30, 225]);
            hud.say(&s, x + W - 8.0 - w, bottom + 2.0, [160, 160, 200, 255]);
            return bottom + 20.0;
        }
        bottom
    }

    /// The worn items an Equip row would replace (user): on an item's Equip row its slot's (a pair: none while one
    /// of the two is empty, both when full, as equip_from), on the slot question the highlighted slot's.
    fn worn_for_equip(&self, m: &Menu) -> Vec<(u8, u8)> {
        let rows = self.menu_rows();
        // The Equip row, greyed or not (a greyed one still shows what's worn there, for reference).
        let on_equip = rows.get(m.cursor).is_some_and(|r| r.0 == "Equip");
        match (m.page, rows.get(m.cursor).map(|r| &r.1)) {
            (Page::ItemSub(c, i), Some(_)) if on_equip => {
                let Some(r) = self.inv.get(&(c, i)).and_then(|s| self.item_rec(s.0)) else { return Vec::new() };
                let first = r.slots.trailing_zeros() as usize;
                if first >= 16 {
                    return Vec::new();
                }
                if matches!(first, 11 | 13) && r.slots & (1 << (first + 1)) != 0 {
                    match (self.equip[first], self.equip[first + 1]) {
                        (Some(a), Some(b)) => vec![a, b],
                        _ => Vec::new(),
                    }
                } else {
                    self.equip[first].into_iter().collect()
                }
            }
            (Page::EquipPick(..), Some(&Item::Equip(s, ..))) => self.equip[s as usize].into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The Status panel (retail's persona / statcom2 windows, as lines): name, jobs, HP / MP, EXP, attributes, attack
    /// and defence, resistances, rank and nation.
    fn status_lines(&self) -> Vec<String> {
        let job = |j: (u8, u8)| {
            let n = JOBS.get(j.0 as usize).copied().unwrap_or("?");
            format!("{n}{}", j.1)
        };
        let mut v = vec![self.my_name.clone()];
        let Some(s) = &self.stats else {
            v.push("(waiting for the server's status)".into());
            return v;
        };
        v.push(format!("{} / {}", job(s.main), if s.sub.0 == 0 { "---".into() } else { job(s.sub) }));
        let (hp, mp) = self.vitals.map_or((0, 0), |v| (v.0, v.1));
        v.push(format!("HP {hp} / {}    MP {mp} / {}", s.hp_max, s.mp_max));
        v.push(format!("EXP {} / {}", s.exp.0, s.exp.1));
        if s.ml.0 > 0 {
            v.push(format!("Master Level {}", s.ml.0));
        }
        v.push(String::new());
        const ATTR: [&str; 7] = ["STR", "DEX", "VIT", "AGI", "INT", "MND", "CHR"];
        let attr = |k: usize| {
            let adj = s.adj[k];
            let extra = if adj > 0 {
                format!(" +{adj}")
            } else if adj < 0 {
                format!(" {adj}")
            } else {
                String::new()
            };
            format!("{} {}{extra}", ATTR[k], s.base[k])
        };
        v.push((0..4).map(attr).collect::<Vec<_>>().join("   "));
        v.push((4..7).map(attr).collect::<Vec<_>>().join("   "));
        v.push(format!("Attack {}    Defense {}", s.atk, s.def));
        const ELEM: [&str; 8] = ["Fire", "Ice", "Wind", "Earth", "Lightning", "Water", "Light", "Dark"];
        v.push(format!(
            "Resist  {}",
            (0..4).map(|k| format!("{} {}", ELEM[k], s.elem[k])).collect::<Vec<_>>().join("  ")
        ));
        v.push(format!(
            "        {}",
            (4..8).map(|k| format!("{} {}", ELEM[k], s.elem[k])).collect::<Vec<_>>().join("  ")
        ));
        v.push(String::new());
        const NATIONS: [&str; 3] = ["San d'Oria", "Bastok", "Windurst"];
        v.push(format!(
            "{} rank {} ({} points)",
            NATIONS.get(s.nation as usize).copied().unwrap_or("?"),
            s.rank,
            s.rank_points
        ));
        v
    }

    /// An item's record (cached: the item files are read per record).
    fn item_rec(&self, id: u16) -> Option<Arc<dat::items::Item>> {
        let names = self.names.as_ref()?;
        self.item_recs
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| {
                let t = Instant::now();
                let rec = names.items.peek(id as u32).map(Arc::new);
                // Not read ahead (an item looked up that we don't hold): read here, on the main thread.
                if t.elapsed() > Duration::from_millis(5) {
                    log::info!("item record {id:#x} read on the main thread in {:.1?}", t.elapsed());
                }
                rec
            })
            .clone()
    }

    fn item_name(&self, id: u16) -> String {
        self.item_rec(id).map_or_else(|| format!("item {id:#x}"), |r| r.name.clone())
    }

    /// The Items page: gil, then the temporary items and the inventory in slot order; usable items (a target kind
    /// in the record) are used, the rest describe themselves.
    fn item_rows(&self) -> Vec<(String, Item)> {
        // Gil is not listed (user: it isn't an item to pick; Status / Trade show it).
        let mut v = Vec::new();
        // Temporary items, then the inventory in its list order (vita/itemsort.rs).
        let temp = self.inv.range((3u8, 1u8)..=(3, 255)).map(|(&(_, i), &(id, n, _))| (3u8, i, id, n));
        let listed: Vec<_> = temp.chain(self.inv_listed().into_iter().map(|(i, id, n)| (0u8, i, id, n))).collect();
        {
            for (c, i, id, count) in listed {
                let rec = self.item_rec(id);
                // Worn items show green (draw_menu), no "(worn)" mark (user).
                let label =
                    format!("{}{}", self.item_name(id), if count > 1 { format!(" x{count}") } else { String::new() });
                let _ = rec;
                v.push((label, Item::Page(Page::ItemSub(c, i))));
            }
        }
        if v.is_empty() {
            v.push(("(nothing yet: the server sends the bag at zone-in)".into(), Item::Line));
        }
        v
    }

    /// The containers equipment comes from: the inventory and the wardrobes (LSB LOC_WARDROBE..8).
    const WEAR_FROM: [u8; 9] = [0, 8, 10, 11, 12, 13, 14, 15, 16];

    fn equipment_rows(&self) -> Vec<(String, Item)> {
        menu::SLOTS
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let worn = self.equip[k].and_then(|key| self.inv.get(&key)).map(|s| self.item_name(s.0));
                (format!("{s:<7} {}", worn.unwrap_or_else(|| "-".into())), Item::Page(Page::EquipFor(k as u8)))
            })
            .collect()
    }

    /// What can go in a slot: our items whose record names the slot and our main job, at our level; first "take
    /// it off" when something is worn.
    fn equip_rows(&self, slot: u8) -> Vec<(String, Item)> {
        let (job, level) = self.stats.as_ref().map_or((0, 0), |s| s.main);
        let mut v = Vec::new();
        if self.equip[slot as usize].is_some() {
            v.push(("(take it off)".to_string(), Item::Equip(slot, 0, 0)));
        }
        for c in Self::WEAR_FROM {
            for (&(_, i), &(id, ..)) in self.inv.range((c, 1)..=(c, 255)) {
                let Some(r) = self.item_rec(id) else { continue };
                let fits = r.slots & (1 << slot) != 0
                    && r.jobs & (1 << job) != 0
                    && r.level <= level as u16
                    && self.race_fits(r.races);
                if fits && self.equip[slot as usize] != Some((c, i)) {
                    v.push((r.name.clone(), Item::Equip(slot, c, i)));
                }
            }
        }
        if v.is_empty() {
            v.push(("(nothing to wear here)".into(), Item::Line));
        }
        v
    }

    fn has_key_item(&self, id: u16) -> bool {
        self.key_items.get(id as usize >> 5).is_some_and(|w| w >> (id & 31) & 1 != 0)
    }

    fn has_seen(&self, id: u16) -> bool {
        self.ki_seen.get(id as usize >> 5).is_some_and(|w| w >> (id & 31) & 1 != 0)
    }

    fn key_name(&self, id: u16) -> String {
        self.names
            .as_ref()
            .and_then(|n| dat::names::NameSource::key_item(&**n, id as u32))
            .map_or(format!("key item {id}"), |k| k.bare)
    }

    /// The ten categories with how many of each we hold (and how many are new); empty ones greyed.
    fn key_cat_rows(&self) -> Vec<(String, Item)> {
        self.ki_cats
            .iter()
            .enumerate()
            .map(|(k, (title, list))| {
                let held: Vec<u16> = list.iter().map(|e| e.0).filter(|&id| self.has_key_item(id)).collect();
                let new = held.iter().filter(|&&id| !self.has_seen(id)).count();
                let label = match (held.len(), new) {
                    (0, _) => title.clone(),
                    (n, 0) => format!("{title}  ({n})"),
                    (n, m) => format!("{title}  ({n}, {m} new)"),
                };
                (label, if held.is_empty() { Item::NotYet("That category") } else { Item::Page(Page::KeyCat(k as u8)) })
            })
            .collect()
    }

    /// A category's key items we hold, in the table's order; new ones (not yet examined) marked.
    fn key_item_rows(&self, cat: u8) -> Vec<(String, Item)> {
        let Some((_, list)) = self.ki_cats.get(cat as usize) else { return Vec::new() };
        list.iter()
            .filter(|e| self.has_key_item(e.0))
            .map(|(id, name)| {
                let label = if self.has_seen(*id) { name.clone() } else { format!("{name}  (new)") };
                (label, Item::KeyItem(*id as u32))
            })
            .collect()
    }

    /// The description panel: the name, then the text wrapped to the box.
    fn key_desc_rows(&self, id: u16) -> Vec<(String, Item)> {
        let text = self.names.as_ref().and_then(|n| n.key_item_description(id as u32)).unwrap_or_default();
        let mut v = vec![(self.key_name(id), Item::Line), (String::new(), Item::Line)];
        for para in text.split('\n') {
            let mut line = String::new();
            for word in para.split_whitespace() {
                if !line.is_empty() && line.len() + 1 + word.len() > 34 {
                    v.push((std::mem::take(&mut line), Item::Line));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            v.push((line, Item::Line));
        }
        v
    }

    /// c2s 0x064 (keyitems.rs mark_seen, FUN_10097f10): our id, the table's 16 seen words, our index, the table.
    fn mark_seen(&mut self, id: u16) {
        let word = id as usize >> 5;
        let Some(me) = &self.me else { return };
        if word >= self.ki_seen.len() {
            return;
        }
        self.ki_seen[word] |= 1 << (id & 31);
        let table = word >> 4;
        let mut b = vec![0u8; 0x48];
        b[0..4].copy_from_slice(&me.id.to_le_bytes());
        for k in 0..16 {
            b[4 + 4 * k..8 + 4 * k].copy_from_slice(&self.ki_seen[table * 16 + k].to_le_bytes());
        }
        b[0x44..0x46].copy_from_slice(&me.index.to_le_bytes());
        b[0x46..0x48].copy_from_slice(&(table as u16).to_le_bytes());
        log::info!("key item {id} examined (c2s 0x064, table {table})");
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x064, body: b });
    }

    /// An Items row's sub-menu (client/items.rs iuse_states): Use for items the record marks usable (flag 0x400, not
    /// equipment) and charged gear that is worn and ready; a crystal's opens synthesis; maze tabulae have none (their
    /// window is not on the Vita).
    /// Drop while the slot's lock byte is 0 and it isn't worn.
    fn item_sub_rows(&self, c: u8, i: u8) -> Vec<(String, Item)> {
        let Some(&(id, ..)) = self.inv.get(&(c, i)) else { return vec![("(gone)".into(), Item::Off)] };
        let worn = self.equip.contains(&Some((c, i)));
        let usable = self.item_usable(c, i);
        let free = !self.inv_locks.contains_key(&(c, i)) && !worn;
        // A crystal's Use opens the synthesis window with it (retail).
        let crystal = self.synth_crystal_at(c, i);
        let use_item = match () {
            _ if crystal => Item::SynthCrystalPick(i),
            _ if usable => Item::UseItem(c, i),
            _ => Item::Off,
        };
        let mut v =
            vec![("Use".into(), use_item), ("Drop".into(), if free { Item::DropItem(c, i) } else { Item::Off })];
        // Equipment can be put on or taken off from here too (ours, not retail's; user: last row). Worn: Unequip
        // (its slot emptied). Else Equip, greyed when not for our main job / level / race, or in a container we
        // don't wear from.
        if let Some(slot) = self.equip.iter().position(|&e| e == Some((c, i))) {
            v.push(("Unequip".into(), Item::Equip(slot as u8, 0, 0)));
        } else if self.item_rec(id).is_some_and(|r| r.slots != 0) {
            v.push(("Equip".into(), if self.wearable(c, id) { Item::EquipFrom(c, i) } else { Item::Off }));
        }
        v
    }

    /// Whether the item in (container, index) has Use now: the record marks it usable (flag 0x400, not equipment),
    /// or it is charged gear, worn and ready (extdata kind 1, u16 @2 bit 0x4000). Not crystals (8: their Use is
    /// synthesis, item_sub_rows) nor maze tabulae (0x16 / 0x17: a window the Vita doesn't have).
    fn item_usable(&self, c: u8, i: u8) -> bool {
        let Some(&(id, _, ext)) = self.inv.get(&(c, i)) else { return false };
        let worn = self.equip.contains(&Some((c, i)));
        self.item_rec(id).is_some_and(|r| {
            let gear = matches!(r.item_type, 4 | 5);
            let elsewhere = matches!(r.item_type, 8 | 0x16 | 0x17);
            (!gear && !elsewhere && r.flags & 0x400 != 0)
                || (gear
                    && r.max_charges != 0
                    && worn
                    && ext.is_some_and(|e| e[0] == 1 && u16::from_le_bytes([e[2], e[3]]) & 0x4000 != 0))
        })
    }

    /// Whether item `id` in container `c` can go on now (equip_rows' rule: our main job and level, a container we
    /// wear from).
    fn wearable(&self, c: u8, id: u16) -> bool {
        let (job, level) = self.stats.as_ref().map_or((0, 0), |s| s.main);
        Self::WEAR_FROM.contains(&c)
            && self.item_rec(id).is_some_and(|r| {
                r.slots != 0 && r.jobs & (1 << job) != 0 && r.level <= level as u16 && self.race_fits(r.races)
            })
    }

    /// The record's race bits (1 << race, races 1..8; client/shop.rs) hold ours; unknown race (0) passes.
    fn race_fits(&self, races: u16) -> bool {
        self.my_race == 0 || races & (1 << self.my_race) != 0
    }

    /// Items list Equip: the record's slot; a pair (ears 11 / 12, rings 13 / 14) takes its empty slot (the first when
    /// both are), and asks which when both are full (user's choice); other several-slot items (Main / Sub) take the
    /// first.
    fn equip_from(&mut self, c: u8, i: u8) {
        let Some(r) = self.inv.get(&(c, i)).and_then(|s| self.item_rec(s.0)) else { return };
        let first = r.slots.trailing_zeros() as u8;
        if first >= 16 {
            return;
        }
        let slot = if matches!(first, 11 | 13) && r.slots & (1 << (first + 1)) != 0 {
            match (self.equip[first as usize], self.equip[first as usize + 1]) {
                (None, _) => first,
                (_, None) => first + 1,
                _ => {
                    if let Some(m) = &mut self.menu {
                        m.open(Page::EquipPick(c, i, first));
                    }
                    return;
                }
            }
        } else {
            first
        };
        log::info!("equip slot {slot}: container {c} index {i} (from the Items list)");
        let _ = self.net.commands.send(NetCommand::Equip { index: i, slot, container: c });
        if let Some(m) = &mut self.menu {
            while m.page != Page::Items && m.back() {}
        }
    }

    /// The drop question (client/mod.rs Confirm::Drop): group 0xa 0x30 "Really dispose of the %s?", then for the
    /// Linkshell group 9 0x157 / 0x158. The cursor starts on No.
    fn drop_ask_rows(&self, c: u8, i: u8, stage: u8) -> Vec<(String, Item)> {
        let name = self.inv.get(&(c, i)).map(|s| self.item_name(s.0)).unwrap_or_default();
        let text = match stage {
            0 => self
                .item_texts
                .msg(0x0a, 0x30)
                .unwrap_or_else(|| "Really dispose of the %s?".into())
                .replacen("%s", &name, 1),
            s => self.item_texts.msg(9, if s == 1 { 0x157 } else { 0x158 }).unwrap_or_default(),
        };
        vec![(wrap_words(&text, 38), Item::Line), ("Yes".into(), Item::DropYes(c, i, stage)), ("No".into(), Item::Back)]
    }

    /// Drop (client/items.rs drop_entry): Ex / Rare (record flags 0xc000), augmented (extdata kind 2 / 3) and the
    /// Linkshell are asked first; anything else goes at once.
    fn drop_item(&mut self, c: u8, i: u8) {
        let Some(&(id, _, ext)) = self.inv.get(&(c, i)) else { return };
        let rare = self.item_rec(id).is_some_and(|r| r.flags & 0xc000 != 0);
        let aug = ext.is_some_and(|e| matches!(e[0], 2 | 3));
        if rare || aug || id == 0x201 {
            if let Some(m) = &mut self.menu {
                m.open(Page::DropAsk(c, i, 0));
                m.cursor = 2;
            }
        } else {
            self.drop_now(c, i);
        }
    }

    /// client/items.rs drop_now: c2s 0x028 {count = the whole stack, container, index}; back to the Items list.
    fn drop_now(&mut self, c: u8, i: u8) {
        if let Some(&(id, count, _)) = self.inv.get(&(c, i)) {
            log::info!("drop item {id:#x} x{count} from {c}/{i} (c2s 0x028)");
            let mut b = vec![0u8; 8];
            b[0..4].copy_from_slice(&count.to_le_bytes());
            (b[4], b[5]) = (c, i);
            let _ = self.net.commands.send(NetCommand::Packet { id: 0x028, body: b });
        }
        if let Some(m) = &mut self.menu {
            while m.page != Page::Items && m.back() {}
        }
    }

    /// Uses an item (client/items.rs use_slot, c2s 0x037): on the target when the record allows others and one is
    /// set, else on us when it allows us.
    fn use_item(&mut self, c: u8, i: u8) {
        let Some(&(id, ..)) = self.inv.get(&(c, i)) else { return };
        let Some(r) = self.item_rec(id) else { return };
        let Some(me) = &self.me else { return };
        let (my_id, my_index) = (me.id, me.index);
        let target = match self.target.filter(|&t| t != my_id) {
            Some(t) if r.targets & 0xfe != 0 => t,
            _ if r.targets & 1 != 0 => my_id,
            _ => {
                self.print("Choose a target for that first.", [0x80; 4]);
                return;
            }
        };
        let tindex = if target == my_id { my_index } else { self.actors.get(&target).map_or(0, |a| a.index) };
        log::info!("use item {id:#x} ({}) from {c}/{i} on {target:#x}", r.name);
        let mut b = vec![0u8; 16];
        b[0..4].copy_from_slice(&target.to_le_bytes());
        b[8..10].copy_from_slice(&tindex.to_le_bytes());
        b[10] = i;
        b[12..16].copy_from_slice(&(c as u32).to_le_bytes());
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x037, body: b });
    }

    /// Current Time (textcmd.rs clock, FUN_1007cba0): "Vana'diel: date, weekday, time / moon (percent)" and "Earth:
    /// date time" in mode 0x8c.
    fn clock_lines(&mut self) {
        use crate::dat::msgfmt;
        let Some(bt) = self.battle.as_ref() else { return };
        let g = |id: u16| bt.group10_raw(id as usize);
        let (date_key, h12) = ((self.cfg.get(0x95) & 3) as usize, self.cfg.get(0x96) & 1 != 0);
        let t = self.clock.map_or(0, |(t, at)| t as u64 + at.elapsed().as_secs());
        let p = msgfmt::VanaParts::of(t);
        let dec = |b: Vec<u8>| dat::font::decode_sjis(&b);
        let date = dec(msgfmt::vana_datetime(&g, t, 2, date_key));
        let time =
            dec(g(0x46).map(|s| msgfmt::format(&s[..], &[], &[p.hour, p.minute], &|_, _, _| None)).unwrap_or_default());
        let vana = printf(
            &bt.group10(0x42).unwrap_or_default(),
            &[
                date,
                bt.day_name(p.weekday).unwrap_or_default(),
                time,
                bt.moon_name(p.phase).unwrap_or_default(),
                p.moon.to_string(),
            ],
        );
        // The console's local time (its own time zone setting; the C library's clock is UTC).
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
            + sys::local_offset();
        let earth =
            printf(&bt.group10(0x3a).unwrap_or_default(), &[dec(msgfmt::earth_datetime(&g, unix, 1, date_key, h12))]);
        let colour = bt.colour_in(0x8c, &self.cfg);
        let _ = bt;
        self.print(&vana, colour);
        self.print(&earth, colour);
    }

    /// Our cast's bar (magic.rs draw_cast_bar: the fraction done), centred above the log; it goes at the finish
    /// (category 4) or an interrupt, else a second past its time.
    /// A party member's status icons (s2c 0x076) left of their panel: 16 px, two rows of 8 from the panel outward
    /// (`right` = the strip's right edge, `top` its first row), in the server's order or with debuffs first / only
    /// (Config "Party member icons"); past 16 the last cell shows "+N". 0x076 has no times, as retail's list.
    fn member_icons(&self, hud: &mut Hud, id: u32, right: f32, top: f32) {
        use super::menu::{PARTY_ICONS, PARTY_ICONS_DEBUFFS_FIRST, PARTY_ICONS_DEBUFFS_ONLY, PARTY_ICONS_OFF};
        let mode = PARTY_ICONS.load(std::sync::atomic::Ordering::Relaxed);
        // Config > Misc. 3's party status icons (retail 0xc2) off hides them as the Vita's own Off does.
        let Some(row) = self.party_buffs.get(&id).filter(|_| mode != PARTY_ICONS_OFF && self.cfg.get(0xc2) != 0) else {
            return;
        };
        let mut list: Vec<u16> = row.iter().copied().filter(|&i| i != 0xffff).collect();
        match mode {
            PARTY_ICONS_DEBUFFS_FIRST => list.sort_by_key(|i| !DEBUFFS.contains(i)),
            PARTY_ICONS_DEBUFFS_ONLY => list.retain(|i| DEBUFFS.contains(i)),
            _ => {}
        }
        const SIZE: f32 = 16.0;
        const STEP: f32 = 17.0;
        const SHOWN: usize = 16;
        let more = list.len().saturating_sub(SHOWN);
        for (k, &icon) in list.iter().take(if more > 0 { SHOWN - 1 } else { SHOWN }).enumerate() {
            let (x, y) = (right - STEP * (k % 8 + 1) as f32, top + STEP * (k / 8) as f32);
            if !hud.has_icon(icon)
                && let Some((w, h, px)) = self.status_file.as_deref().and_then(|f| dat::statusinfo::icon(f, icon))
            {
                hud.add_icon(icon, w, h, &px);
            }
            if !hud.icon(icon, x, y, SIZE, 255) {
                hud.rect(x, y, SIZE, SIZE, [80, 80, 80, 200]);
            }
        }
        if more > 0 {
            let (x, y) = (right - STEP * 8.0, top + STEP);
            let text = format!("+{}", more + 1);
            hud.rect(x, y, SIZE, SIZE, [10, 10, 30, 200]);
            let w = hud.say_width(&text);
            hud.say(&text, (x + SIZE / 2.0 - w / 2.0).round(), y, WHITE);
        }
    }

    fn draw_cast_bar(&mut self, hud: &mut Hud) {
        let Some((start, secs, spell)) = self.cast_bar else { return };
        let f = start.elapsed().as_secs_f32() / secs;
        if f > 1.0 + 1.0 / secs {
            self.cast_bar = None;
            return;
        }
        let name =
            self.names.as_ref().and_then(|n| dat::names::NameSource::spell(&**n, spell as u32)).unwrap_or_default();
        let (w, h) = (200.0, 8.0);
        let x = ((render::W as f32 - w) / 2.0).round();
        let y = render::H as f32 - 250.0;
        hud.rect(x - 2.0, y - 20.0, w + 4.0, h + 24.0, [10, 10, 30, 190]);
        hud.say(&format!("{name}  {}%", (f.min(1.0) * 100.0) as u32), x, y - 18.0, WHITE);
        hud.rect(x, y, w, h, [60, 60, 80, 255]);
        hud.rect(x, y, w * f.min(1.0), h, [120, 200, 255, 255]);
    }

    /// The event's dialogue window (bottom middle, over the log) and its choice box above it.
    fn draw_event(&self, hud: &mut Hud) {
        let Some(e) = &self.event else { return };
        let (sw, sh) = (render::W as f32, render::H as f32);
        let (bw, line_h) = (sw - 160.0, 18.0);
        let bx = ((sw - bw) / 2.0).round();
        let mut bottom = sh - 110.0;
        if let Some(m) = e.msg() {
            let lines: Vec<String> =
                m.lines.iter().flat_map(|l| super::chat::wrap(hud, l, bw - 24.0)).filter(|l| !l.is_empty()).collect();
            let shown = &lines[lines.len().saturating_sub(8)..];
            let h = shown.len().max(1) as f32 * line_h + 16.0;
            let top = bottom - h;
            hud.rect(bx, top, bw, h, [10, 10, 30, 210]);
            hud.rect(bx, top, bw, 1.0, [200, 200, 220, 160]);
            for (i, l) in shown.iter().enumerate() {
                hud.text(&dat::font::encode_sjis(l), bx + 12.0, top + 8.0 + i as f32 * line_h, WHITE);
            }
            if m.prompt {
                // The "more" arrow, bobbing.
                let t = self.banner_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
                let (ax, ay) = (bx + bw - 20.0, top + h - 12.0 + (t * 6.0).sin() * 1.5);
                for (i, half) in [5.0f32, 4.0, 3.0, 2.0, 1.0].into_iter().enumerate() {
                    hud.rect(ax - half, ay + i as f32, half * 2.0, 1.0, WHITE);
                }
            }
            bottom = top - 6.0;
        }
        if let Some(c) = e.choice() {
            let q: Vec<String> =
                super::chat::wrap(hud, &c.question, bw - 24.0).into_iter().filter(|l| !l.is_empty()).collect();
            let rows = q.len() + c.options.len();
            let h = rows as f32 * line_h + 16.0;
            let top = bottom - h;
            hud.rect(bx, top, bw, h, [10, 10, 30, 220]);
            hud.rect(bx, top, bw, 1.0, [200, 200, 220, 160]);
            let mut y = top + 8.0;
            for l in &q {
                hud.text(&dat::font::encode_sjis(l), bx + 12.0, y, WHITE);
                y += line_h;
            }
            for (i, (_, o)) in c.options.iter().enumerate() {
                let sel = i == c.cursor;
                if sel {
                    hud.rect(bx + 6.0, y - 1.0, bw - 12.0, line_h, [80, 90, 160, 160]);
                    hud.say(">", bx + 12.0, y, [255, 240, 160, 255]);
                }
                hud.text(&dat::font::encode_sjis(o), bx + 28.0, y, if sel { [255, 240, 160, 255] } else { WHITE });
                y += line_h;
            }
        }
    }

    /// KO'd: our status is dead (2 / 3).
    fn ko(&self) -> bool {
        self.me.as_ref().is_some_and(|m| matches!(m.motion.status, 2 | 3))
    }

    /// The left stick against the camera's heading: |v| > 0.9 runs, 0.05..0.9 walks at a third (FUN_100a5f60), in the
    /// game's 30 Hz steps on the zone's collision; then the shared SelfState the network thread sends from.
    /// client/mod.rs effect_held (FUN_100964f0): sleep (2), petrification (7), stun (10), charm (14), terror (28) or
    /// 633 among our effects, or the server's freeze flag: the move input is not read. Sleep's other ids (19,
    /// lullaby 193) are left to the server, as retail does.
    fn effect_held(&self) -> bool {
        self.frozen || self.buffs.iter().any(|&b| matches!(b, 2 | 7 | 10 | 14 | 28 | 633))
    }

    /// Our status icons (client/buffs.rs icons): the 0x037 ids in order, 0xffff and 0 (KO) skipped, each with its
    /// 0x063 end time when the timer copy has the same id at that index; and the seconds left (None: no timer).
    fn status_icons(&self) -> Vec<(u16, Option<i32>)> {
        let now = self.clock.map_or(0, |(t, at)| t.wrapping_add(at.elapsed().as_secs() as u32)).wrapping_mul(60);
        (0..32)
            .filter_map(|i| {
                let id = self.buffs[i];
                if id == 0xffff || id == 0 {
                    return None;
                }
                let end = self.buff_timers.as_ref().filter(|t| t.0[i] == id).map_or(0x7fff_ffff, |t| t.1[i]);
                let left = (end != 0x7fff_ffff && self.clock.is_some())
                    .then(|| (end.wrapping_sub(now).wrapping_add(59) as i32) / 60);
                Some((id, left))
            })
            .collect()
    }

    fn move_me(&mut self, pad: &Pad, dt: f32) {
        // KO'd, we lie where we fell.
        let ko = self.ko();
        // Engaged, we turn to what we attack while we stand (target.rs: engaged, the lock-on keeps us facing it; the
        // server's melee wants us facing).
        let face_at = if self.engaged() {
            self.battle_target.or(self.target).and_then(|t| self.actors.get(&t)).map(|a| a.drawn)
        } else {
            None
        };
        // Synthesizing holds us too (retail locks movement for the whole synthesis).
        let held = self.effect_held() || self.synth_busy();
        let (Some(me), Some(zone)) = (self.me.as_mut(), self.zone.as_ref()) else { return };
        let [x, y] = pad.left;
        let mag = x.hypot(y);
        // A push holds the stick (combat.rs: a running knockback holds the actor).
        let tier = if self.logout_at.is_some() || ko || self.event.is_some() || held || me.push.is_some() {
            0.0
        } else if mag > 0.9 {
            1.0
        } else if mag >= 0.05 {
            1.0 / 3.0
        } else {
            0.0
        };
        // Locked: we face the target, and the stick circles it / closes in (locked_step).
        let lock_at = self.lock.as_ref().and_then(|l| self.actors.get(&l.target)).map(|a| a.drawn);
        let face_at = lock_at.or(face_at);
        let f = Vec3::new(self.cam.yaw.cos(), 0.0, self.cam.yaw.sin());
        let right = f.cross(Vec3::NEG_Y);
        let step = (f * -y + right * x).normalize_or_zero();
        let moving = tier > 0.0 && step != Vec3::ZERO;
        let (lx, ly) = if mag > 0.0 { (x / mag, y / mag) } else { (0.0, 0.0) };
        let speed = {
            let s = me.motion.speed as f32 * 0.1;
            (if matches!(me.motion.status, 5 | 0x55) { s * 2.0 } else { s }).min(30.0)
        };
        let ticks = ground::STEP_TICKS;
        me.acc += dt * 60.0;
        while me.acc >= ticks {
            me.acc -= ticks;
            me.prev = me.pos;
            let dist = speed * tier * ticks / 60.0;
            let mut to = match lock_at {
                Some(t) if moving => locked_step(me.pos, t, -ly, lx, dist),
                _ if moving => me.pos + step * dist,
                _ => me.pos,
            };
            if let Some(push) = me.push.as_mut() {
                let (p, done) = push.step(me.pos, ticks);
                to = p;
                if done {
                    me.push = None;
                }
            }
            me.pos = if zone.ground.is_empty() { to } else { zone.ground.walk_player(me.pos, to, ticks, None) };
            // A zone line crossed: ask the server to move us, once in 5 s.
            if self.zone_line_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5))
                && let Some(line) = zone.lines.iter().find(|r| r.touches(me.prev.to_array(), me.pos.to_array()))
            {
                log::info!("zone line {}", line.name);
                let _ = self.net.commands.send(NetCommand::ZoneLine { tag: line.tag(), pos: me.pos.to_array() });
                self.zone_line_at = Some(Instant::now());
            }
        }
        me.drawn = me.prev.lerp(me.pos, me.acc / ticks);
        if moving && lock_at.is_none() {
            me.dir = dir_from_forward(step);
        } else if let Some(p) = face_at {
            let d = Vec3::new(p.x - me.pos.x, 0.0, p.z - me.pos.z);
            if d.length() > 0.1 {
                me.dir = dir_from_forward(d.normalize());
            }
        }
        me.face = ease_angle(me.face, face_of(me.dir), 1.0 - 0.875f32.powf(dt * 60.0));
        me.moving = moving;
        // FUN_10096c00: moving, the ticks add up; the frame after a stop sends the total, then it starts over.
        let flame = if moving {
            me.move_acc += dt * 60.0;
            me.move_acc
        } else {
            let v = dt * 60.0 + me.move_acc;
            me.move_acc = 0.0;
            v
        };
        if me.move_acc >= 8192.0 {
            me.move_acc -= 8192.0;
        }
        if let Ok(mut s) = self.net.me.lock() {
            s.pos = me.pos.to_array();
            s.dir = me.dir;
            s.moving = moving;
            s.move_time = (flame.round() as u32 & 0xffff) as u16;
        }
    }

    /// Others are drawn easing toward where the server last put them, turning toward their facing.
    /// client/mod.rs slide_frame (FUN_1008b680): each actor moves linearly to its goal over the ticks left (a goal
    /// over 12 away taken at once); the facing eases 0.125 a tick.
    /// While an event runs, its bound actors (us too) are drawn where the script has them (vita/cutscene.rs Pose),
    /// over the server's places; and our follow camera is kept for the camera paths that end behind us.
    fn stage_bodies(&mut self, dt: f32) {
        if let Some(me) = self.me.as_ref() {
            self.stage.follow = Some(super::cutscene::follow_key(me.drawn, me.face));
        }
        if self.event.is_none() {
            return;
        }
        let ticks = dt * 60.0;
        let my_id = self.my_id();
        for (&id, _) in self.stage.poses.iter() {
            let Some((pos, yaw, walked)) = self.stage.pose(id, ticks) else { continue };
            if id == my_id {
                if let Some(me) = self.me.as_mut() {
                    (me.drawn, me.face, me.staged) = (pos, yaw, Some(walked));
                }
            } else if let Some(a) = self.actors.get_mut(&id) {
                (a.drawn, a.face, a.moved) = (pos, yaw, walked);
            }
        }
    }

    /// The cutscene camera while an event runs and holds it (None: ours).
    fn cut_camera(&self) -> Option<super::cutscene::Cam> {
        self.event.as_ref()?;
        self.stage.camera()
    }

    fn move_others(&mut self, dt: f32) {
        let ticks = dt * 60.0;
        let k = 1.0 - 0.875f32.powf(ticks);
        let floor = self.zone.as_ref().map(|z| &z.ground).filter(|g| !g.is_empty());
        for a in self.actors.values_mut() {
            let was = a.drawn;
            if a.remain > ticks && (a.target - a.drawn).length_squared() <= 144.0 {
                a.drawn += (a.target - a.drawn) / a.remain * ticks;
                a.raw_y += (a.server_y - a.raw_y) / a.remain * ticks;
                a.remain -= ticks;
            } else {
                a.drawn = a.target;
                a.raw_y = a.server_y;
                a.remain = 0.0;
            }
            // client/mod.rs slide_frame: a grounded NPC stands on the floor under its slide, and its goal takes that
            // height; more than 8 under the server's height, the floor nearest that height (or that height).
            if a.grounded
                && let Some(g) = floor
                && let Some(mut y) = g.snap(a.drawn.x, a.drawn.z, a.drawn.y)
            {
                if y - a.raw_y > 8.0 {
                    y = g.nearest(a.drawn.x, a.drawn.z, a.raw_y, 3.0).unwrap_or(a.raw_y);
                }
                (a.drawn.y, a.target.y) = (y, y);
            }
            a.moved = Vec3::new(a.drawn.x - was.x, 0.0, a.drawn.z - was.z).length();
            a.face = ease_angle(a.face, face_of(a.dir), k);
        }
    }

    /// Right stick: x turns, y raises / lowers; D-pad up / down zoom.
    fn turn_camera(&mut self, pad: &Pad, dt: f32) {
        // Config > Mouse/Cam. (retail 0x8b / 0x8c third person, 0x8d / 0x8e first person): a value other than
        // retail's default turns that axis round from the Vita's own sense (right turns right, up lowers the camera).
        // In third person retail's pair is the keyboard's; the stick has its own (menu::STICK_UD / STICK_LR, user,
        // 2027-01-02: the two felt opposite under one label), Inverted up / down and Normal left / right being the
        // Vita's own sense.
        let (ix, iy) = if self.first_person { (0x8d, 0x8e) } else { (0x8b, 0x8c) };
        let flip = |id: u16| self.cfg.get(id) != crate::gamecfg::def(id).map_or(0, |d| d.default);
        let (fx, fy) = if self.first_person || pad.right_keys {
            (flip(ix), flip(iy))
        } else {
            use std::sync::atomic::Ordering::Relaxed;
            (super::menu::STICK_LR.load(Relaxed), !super::menu::STICK_UD.load(Relaxed))
        };
        let x = if fx { -pad.right[0] } else { pad.right[0] };
        let y = if fy { pad.right[1] } else { -pad.right[1] };
        if self.lock.is_some() {
            // The target gone, changed or no longer drawn: the lock ends.
            let t = self.lock.as_ref().map(|l| l.target);
            if self.target != t || t.and_then(|t| self.actors.get(&t)).is_none_or(|a| a.server_hidden) {
                self.set_lock(false);
            } else {
                self.step_lock(-x * 2.5 * dt, -y * 4.0 * dt, dt);
                return;
            }
        }
        if self.first_person {
            // client/camera.rs first_person: the stick's look (up to 1.41 rad pitch, 1.88 yaw) eased 0.25 of the gap
            // every 2 ticks, back to straight ahead when let go; moves go the way we look.
            let k = 1.0 - 0.75f32.powf(dt * 30.0);
            self.fp_look.0 += (y * 1.413675 - self.fp_look.0) * k;
            self.fp_look.1 += (-x * 1.8849 - self.fp_look.1) * k;
            if let Some(me) = &self.me {
                self.cam.yaw = -me.face + self.fp_look.1;
            }
            return;
        }
        self.cam.yaw -= x * 2.5 * dt;
        self.cam.pitch = (self.cam.pitch + y * 1.5 * dt).clamp(-0.5, 1.3);
        // The D-pad moves a choice's or a menu's cursor instead.
        if self.event.as_ref().is_some_and(|e| e.choice().is_some())
            || self.menu.is_some()
            || self.actmenu.is_some()
            || self.mogdoor.is_some()
        {
            return;
        }
        if pad.held(button::UP) {
            self.cam.dist = (self.cam.dist - 8.0 * dt).max(2.0);
        }
        if pad.held(button::DOWN) {
            self.cam.dist = (self.cam.dist + 8.0 * dt).min(25.0);
        }
    }

    /// A test spot (vita/spots.rs): there by `!pos` (with the zone when it is another), first person on; its facing
    /// and measurement follow when the server places us (spot_arrived).
    fn go_to_spot(&mut self, i: usize) {
        let Some(&(label, zone, x, y, z, face)) = super::spots::SPOTS.get(i) else { return };
        let here = self.zone.as_ref().map(|z| z.id as u16) == Some(zone);
        let line = if here { format!("!pos {x} {y} {z}") } else { format!("!pos {x} {y} {z} {zone}") };
        log::info!("spot {i} picked: {label} (zone {zone}, facing {face})");
        (self.spot_face, self.spot_label, self.spot_measure) = (Some(face), label.to_string(), None);
        if !self.first_person {
            self.set_first_person(true);
        }
        self.send_line(&line);
    }

    /// The server put us at a picked spot: its facing on us (sent with our next position), the measurement started.
    fn spot_arrived(&mut self) {
        let Some(face) = self.spot_face.take() else { return };
        self.turn_to(face);
        self.spot_measure = Some((Instant::now(), 0));
    }

    /// Our facing set (LSB rot, 0..255), sent with our next position; first person looks straight ahead again.
    fn turn_to(&mut self, dir: u8) {
        if let Some(me) = &mut self.me {
            me.dir = dir;
            me.face = face_of(dir);
        }
        if let Ok(mut me) = self.net.me.lock() {
            me.dir = dir;
        }
        self.fp_look = (0.0, 0.0);
        log::info!("facing set to {dir}");
    }

    /// A spot's measurement: 3 s to settle (the window restarted then), the window logged 8 s later.
    /// Settling waits for 3 s with nothing loading (models, sub-areas) and no frame over 100 ms (a zone-in's or
    /// an effect file's load), so the window holds the view alone (user, run 086: a first window caught loading).
    fn spot_tick(&mut self, frame: Duration) {
        let Some((at, stage)) = self.spot_measure else { return };
        let busy = frame > Duration::from_millis(100) || self.models.values().any(|m| matches!(m, Slot::Loading));
        if stage == 0 && busy {
            self.spot_measure = Some((Instant::now(), 0));
            return;
        }
        let t = at.elapsed();
        if stage == 0 && t >= Duration::from_secs(3) {
            log::info!("spot measuring: {}", self.spot_label);
            self.stats_now = true;
            self.spot_measure = Some((Instant::now(), 1));
        } else if stage == 1 && t >= Duration::from_secs(8) {
            log::info!("spot measured: {} (the status lines below)", self.spot_label);
            self.stats_now = true;
            self.spot_measure = None;
            let line = format!("Measured: {}", self.spot_label);
            self.print(&line, [0x40, 0x80, 0x80, 0x80]);
            self.ready_call();
        }
    }

    /// The frame's scripts: a Lua script (vita/script.rs: autotest.lua at the first frame in the world, or one the menu
    /// or `/lua run` asked for), else autotest.txt's steps (vita/autotest.rs). The pad comes back with their presses.
    fn run_script(
        &mut self,
        pad: Pad,
        txt: &mut Option<super::autotest::Script>,
        out: &mut Vec<super::autotest::Out>,
        shot: &mut Vec<u32>,
    ) -> Pad {
        // autotest.lua starts AUTO_LUA_DELAY after the first frame in the world: on the first frame the server is still
        // sending the zone-in (a `!zone` then did nothing, emulator run 224) and our HP had not come.
        let first = *self.auto_lua_at.get_or_insert_with(Instant::now);
        if !self.auto_lua_tried && first.elapsed() >= AUTO_LUA_DELAY {
            self.auto_lua_tried = true;
            let auto = Path::new(super::ROOT).join("autotest.lua");
            if auto.exists() {
                self.script = script::Host::start("autotest", &auto, script_api::install);
                // A Lua script replaces the text one.
                *txt = None;
            }
        }
        if let Some(name) = self.script_start.take() {
            if let Some(h) = self.script.as_mut() {
                h.end("stopped for another script");
            }
            let path = script::dir().join(format!("{name}.lua"));
            self.script = script::Host::start(&name, &path, script_api::install);
            let line = match &self.script {
                Some(_) => format!("Script {name} started."),
                None => format!("Script {name} could not start (see the run log)."),
            };
            self.print(&line, [0x40, 0x80, 0x80, 0x80]);
            self.script_chat.clear();
        }
        if self.script_sent.is_none_or(|t| t.elapsed() >= SEND_GAP)
            && let Some(next) = self.script_sends.pop_front()
        {
            self.script_sent = Some(Instant::now());
            match next {
                ScriptSend::Line(l) => self.send_line(&l),
                ScriptSend::Spot(i) => self.go_to_spot(i),
            }
        }
        let pad = self.run_remote(pad, shot);
        if let Some(mut h) = self.script.take() {
            let zone = self.zone.as_ref().map(|z| z.id);
            let mut events = Vec::new();
            for line in self.script_chat.drain(..) {
                if let Ok(s) = h.lua().create_string(&line) {
                    events.push(("chat_message", mlua::Value::String(s)));
                }
            }
            if zone != self.script_zone {
                if self.script_zone.is_some() {
                    events.push(("zone_change", zone.map_or(mlua::Value::Nil, |z| mlua::Value::Integer(z as i64))));
                }
                self.script_zone = zone;
            }
            script_api::bind(h.lua(), self);
            let pad = h.frame(pad, &events);
            script_api::unbind(h.lua());
            for c in h.take_cmds() {
                script_api::apply(self, c, shot);
            }
            if h.ended {
                let line = format!("Script {} ended.", h.name);
                self.print(&line, [0x40, 0x80, 0x80, 0x80]);
            } else {
                self.script = Some(h);
            }
            return pad;
        }
        let Some(s) = txt.as_mut() else { return pad };
        let pad = s.frame(pad, out);
        for o in out.drain(..) {
            match o {
                super::autotest::Out::Type(l) => self.send_line(&l),
                super::autotest::Out::Shot => shot.push(super::next_shot()),
                super::autotest::Out::Target(n) => self.target_named(&n),
                super::autotest::Out::Weather(x) => self.force_weather(x),
                super::autotest::Out::WeatherFx(l) => self.set_weather_fx(l),
                super::autotest::Out::FirstPerson(on) => self.set_first_person(on),
                super::autotest::Out::Stats => self.stats_now = true,
                super::autotest::Out::Spot(i) => self.go_to_spot(i),
                super::autotest::Out::Time(h) => self.set_time(h),
                // A real /logout, so the server lets the character go (closing at once left it logged in for
                // minutes); the app ends when the logout completes, as for the menu's.
                super::autotest::Out::Quit => self.send_line("/logout"),
            }
        }
        pad
    }

    /// The remote control's frame: its requests start, its coroutines run (as a script's), answers and prints go back.
    fn run_remote(&mut self, pad: Pad, shot: &mut Vec<u32>) -> Pad {
        // A running script or a remote request in the last AWAKE_AFTER keeps the console out of standby (ticked once
        // a second).
        const AWAKE_AFTER: Duration = Duration::from_secs(600);
        let now = Instant::now();
        if self.script.is_some() {
            self.awake_until = Some(now + AWAKE_AFTER);
        }
        if let Some(until) = self.awake_until {
            if now >= until {
                self.awake_until = None;
            } else if self.pose_frame % 60 == 0 {
                super::sys::stay_awake();
            }
        }
        let busy = self.script.is_some() || self.remote.as_ref().is_some_and(|r| r.1.busy());
        crate::render::SHOT_HOLD.store(busy, std::sync::atomic::Ordering::Relaxed);
        let Some((srv, mut h)) = self.remote.take() else { return pad };
        let reqs = srv.poll();
        if !reqs.is_empty() {
            self.awake_until = Some(now + AWAKE_AFTER);
        }
        for r in reqs {
            match r {
                super::remote::Req::Lua { id, src } => h.spawn(id, &src),
            }
        }
        script_api::bind(h.lua(), self);
        let pad = h.frame(pad, &[]);
        script_api::unbind(h.lua());
        for c in h.take_cmds() {
            script_api::apply(self, c, shot);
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
        self.remote = Some((srv, h));
        pad
    }

    /// `/lua run <name>`, `/lua stop`, `/lua list` (the desktop's /lua command's verbs that apply here).
    fn lua_command(&mut self, args: &str) {
        let grey = [0x80, 0x80, 0x80, 0x80];
        let mut it = args.split_whitespace();
        match (it.next(), it.next()) {
            (Some("run"), Some(name)) => self.script_start = Some(name.trim_end_matches(".lua").to_string()),
            (Some("stop"), _) => match self.script.as_mut() {
                Some(h) => h.end("stopped (/lua stop)"),
                None => self.print("No script is running.", grey),
            },
            (Some("list"), _) => {
                let l = script::list();
                let line = if l.is_empty() { "No scripts in scripts/.".to_string() } else { l.join(", ") };
                self.print(&line, grey);
            }
            _ => self.print("/lua run <name> | stop | list", grey),
        }
    }

    /// First person on / off (client/camera.rs toggle_first: the look offsets reset; SE 0014).
    fn set_first_person(&mut self, on: bool) {
        self.first_person = on;
        self.fp_look = (0.0, 0.0);
        if let Some(a) = self.audio.as_mut() {
            a.ui(crate::audio::Ui::Open);
        }
        log::info!("first-person view {}", if on { "on" } else { "off" });
    }

    /// Lock-on on / off (client/target.rs: the lock needs a target; first person ends). Off, the free camera takes
    /// the locked one's direction and distance, so the view doesn't jump.
    fn set_lock(&mut self, on: bool) {
        if on {
            let Some(t) = self.target.filter(|t| self.actors.contains_key(t)) else {
                log::info!("lock-on: no target");
                return;
            };
            if self.first_person {
                self.set_first_person(false);
            }
            let (eye, look) = self.camera();
            self.lock = Some(Lock { target: t, look, eye, height: None });
            log::info!("lock-on: on ({:#x})", t);
        } else if let Some(l) = self.lock.take() {
            let v = l.look - l.eye;
            let dist = v.length();
            if dist > 1e-3 {
                let d = v / dist;
                self.cam.yaw = d.z.atan2(d.x);
                self.cam.pitch = d.y.clamp(-1.0, 1.0).asin().clamp(-0.5, 1.3);
                self.cam.dist = dist.clamp(2.0, 25.0);
            }
            log::info!("lock-on: off");
        }
    }

    /// client/target.rs step_camera (FUN_1001e030's locked branch), in 1/60 s ticks: look at the midpoint of our point
    /// 13 and the target's lock height (eased 25% a tick); keep the eye within atan(4 / (near + d)) of the
    /// target-to-us line and ease its distance into [near + d / 2, far + d / 2]; a ray from us (1 up) to the eye
    /// pulls it 0.2 in front of a hit. `turn` orbits (x 6 / |eye - look|), `rise` lifts the eye.
    fn step_lock(&mut self, turn: f32, rise: f32, dt: f32) {
        let (Some(me), Some(l)) = (self.me.as_ref(), self.lock.as_ref()) else { return };
        let Some(tpos) = self.actors.get(&l.target).map(|a| a.drawn) else { return };
        let me = me.drawn;
        let ticks = dt * 60.0;
        let p = me - Vec3::new(0.0, self.lock_mid, 0.0);
        let q = tpos - Vec3::new(0.0, l.height.unwrap_or(1.5), 0.0);
        let k = 1.0 - 0.75f32.powf(ticks);
        let look = l.look + (p.lerp(q, 0.5) - l.look) * k;
        let d = (me - tpos).length();
        let e = (me - tpos).normalize_or(Vec3::X);
        let mut dv = l.eye - look;
        if turn != 0.0 {
            let len = dv.length().max(0.01);
            dv = glam::Quat::from_rotation_y(turn * 6.0 / len) * dv;
        }
        dv.y += rise;
        // near / far by the focal length (FUN_100145d0): ours from the field of view as the effects' (192 / tan).
        let f = 192.0 / (self.fov_deg.to_radians() * 0.5).tan();
        let near = (7.2 + 0.125 * d) * f * 0.001;
        let far = (8.6 + 0.125 * d) * f * 0.001;
        let allowed = (4.0 / (near + d)).atan();
        let len = dv.length().max(1e-3);
        let dir = dv / len;
        let angle = dir.dot(e).clamp(-1.0, 1.0).acos();
        let dir = if angle > allowed {
            let axis = dir.cross(e).normalize_or(Vec3::Y);
            glam::Quat::from_axis_angle(axis, angle - allowed) * dir
        } else {
            dir
        };
        let goal = len.clamp(near + d / 2.0, far + d / 2.0);
        let len = len + (goal - len) * k;
        let mut eye = look + dir * len;
        let from = me + Vec3::new(0.0, -1.0, 0.0);
        if let Some(z) = &self.zone
            && let Some(h) = z.ground.cam_ray(from, eye)
        {
            eye = h + (h - eye).normalize_or_zero() * 0.2;
        }
        if let Some(l) = self.lock.as_mut() {
            (l.look, l.eye) = (look, eye);
        }
    }

    /// The vertical field of view in degrees: the settings', or first person's focal 280.
    fn fov(&self, settings: f32) -> f32 {
        if self.first_person { crate::dat::title::fov_y(FIRST_FOCAL).to_degrees() } else { settings }
    }

    /// (eye, target): behind and above us, pulled in where the zone's camera collision is hit. First person
    /// (client/camera.rs first_person): 0.5 behind the head at fp_height, looking along our facing turned by the
    /// look offsets, 0.25 down over 5 ahead.
    fn camera(&self) -> (Vec3, Vec3) {
        let me = self.me.as_ref().unwrap();
        if self.first_person {
            let f = Vec3::new(me.face.cos(), 0.0, -me.face.sin());
            let eye = me.drawn - f * 0.5 - Vec3::new(0.0, self.fp_height, 0.0);
            let (p, y) = (self.fp_look.0, -me.face + self.fp_look.1);
            let fwd = Vec3::new(y.cos(), 0.0, y.sin());
            return (eye, eye + fwd * 5.0 * p.cos() + Vec3::new(0.0, 5.0 * p.sin() + 0.25, 0.0));
        }
        if let Some(l) = &self.lock {
            return (l.eye, l.look);
        }
        let (p, y) = (self.cam.pitch, self.cam.yaw);
        let dir = Vec3::new(p.cos() * y.cos(), p.sin(), p.cos() * y.sin());
        let target = me.drawn + Vec3::new(0.0, -self.ride_look.map_or(1.5, |h| h * 0.6), 0.0);
        let mut eye = target - dir * self.cam.dist;
        if let Some(z) = &self.zone
            && let Some(hit) = z.ground.cam_ray(target, eye)
        {
            eye = target.lerp(hit, 0.9);
        }
        (eye, target)
    }

    /// Every actor with a loaded look, in range and in view, posed and drawn; us last. (draws, characters).
    fn draw_actors(
        &mut self,
        prog: &CharProgram,
        vp: &Mat4,
        view: &Mat4,
        eye: Vec3,
        dt: f32,
        rows: &mut Vec<[f32; 4]>,
    ) -> (u32, u32) {
        // Riders first ask for their riding looks (drawn as they are until those are in).
        let mut rides: HashMap<u32, (Option<Rc<Model>>, Option<Rc<Model>>)> = HashMap::new();
        let riders: Vec<(u32, Option<String>, u8, u8)> = self
            .actors
            .iter()
            .filter(|(_, a)| matches!(a.motion.status, 5 | 0x55))
            .map(|(id, a)| (*id, a.look.clone(), a.motion.status, a.mount))
            .chain(
                self.me
                    .as_ref()
                    .filter(|m| matches!(m.motion.status, 5 | 0x55))
                    .map(|m| (m.id, m.look.clone(), m.motion.status, m.mount)),
            )
            .collect();
        let ticks = dt * 60.0;
        let mut mounted = Vec::new();
        for (id, look, status, mount) in riders {
            if let Some((rk, bk)) = self.ride_keys(&look, status, mount) {
                let failed = [&rk, &bk].iter().any(|k| matches!(self.models.get(*k), Some(Slot::Failed)));
                let (r, b) = (self.model(&Some(rk)), self.model(&Some(bk)));
                // State 0xe on a mount: the rider waits hidden for its mount, then its load fade restarts (+0x59c =
                // 0) and runs 32 ticks (FUN_100c63d0). Retail's wait ends after 150 updates at most; here it also
                // waits for the riding look, which our one loader reads after the mount (~0.5 s on the console; far
                // longer while screenshots are being written on the same cores), so it ends when both are in, a load
                // fails, or after MOUNT_WAIT.
                if status == 0x55 {
                    let m = self.mounting.entry(id).or_insert((0.0, None));
                    m.0 += ticks;
                    m.1 = match m.1 {
                        Some(a) => Some((a + ticks / 32.0).min(1.0)),
                        None if (r.is_some() && b.is_some()) || failed || m.0 >= MOUNT_WAIT => Some(0.0),
                        None => None,
                    };
                    mounted.push(id);
                }
                rides.insert(id, (r, b));
            }
        }
        self.mounting.retain(|id, _| mounted.contains(id));
        let mount_alpha: HashMap<u32, f32> =
            self.mounting.iter().map(|(id, m)| (*id, m.1.unwrap_or(0.0))).filter(|m| m.1 < 1.0).collect();
        // Actors with a melee round still queued hold their engaged motions (Anim.round_due).
        for (id, a) in self.actors.iter_mut() {
            a.anim.round_due = self.rounds.contains_key(id);
        }
        if let Some(me) = self.me.as_mut() {
            me.anim.round_due = self.rounds.contains_key(&me.id);
        }
        // Engaged PCs (status 1) play from their weapon's battle set, kept through the sheathe.
        let engaged: Vec<(u32, Option<String>)> = self
            .actors
            .iter()
            .filter(|(_, a)| a.motion.status == 1 || a.anim.wants_set())
            .map(|(id, a)| (*id, a.look.clone()))
            .chain(
                self.me.as_ref().filter(|m| m.motion.status == 1 || m.anim.wants_set()).map(|m| (m.id, m.look.clone())),
            )
            .collect();
        let mut sets: HashMap<u32, Rc<MotionSet>> = HashMap::new();
        for (id, look) in engaged {
            if let Some(s) = self.battle_set(&look) {
                sets.insert(id, s);
            }
        }
        for (id, key) in &self.event_sets {
            if let Some(SetSlot::Ready(s)) = self.sets.get(key) {
                sets.insert(*id, s.clone());
            }
        }
        let planes = render::frustum(vp);
        let (mut draws, mut n) = (0, 0);
        let mut feet_at: Vec<Foot> = Vec::new();
        // The budget pass's split of this part: motions stepped (all), posing and GL (those drawn).
        let mut t = [Duration::ZERO; 3];
        let mut seen = std::mem::take(&mut self.drawn_looks);
        let mut first = 0;
        prog.begin(&self.atmos);
        // Characters past the draw distance are not drawn either (actors take the scenery's D: dat/weather.rs).
        let char_far = if self.atmos.reach > 0.0 { self.atmos.reach.min(CHAR_FAR) } else { CHAR_FAR };
        self.pose_frame = self.pose_frame.wrapping_add(1);
        let frame = self.pose_frame;
        let mut skipped = 0u32;
        let targets = [self.target, self.battle_target];
        // The floor's point lights (client/mod.rs g.lights: ground info +0x20..+0x23) at the character's middle.
        let (ground, ground_keys, points) = match &self.zone {
            Some(z) => (Some(&z.ground), z.ground_keys.as_slice(), &self.points),
            None => (None, &[][..], &self.points),
        };
        let lamp_at = |feet: Vec3, mid: Vec3| {
            let slots = ground.map_or([0; 4], |g| g.lights(feet));
            lamps::gather(
                mid,
                slots
                    .iter()
                    .filter_map(|&s| ground_keys.get((s as usize).checked_sub(1)?))
                    .filter_map(|k| points.get(k)),
            )
        };
        let (fp, my_id) = (self.first_person, self.my_id());
        // CHAR_CAP: the nearest characters in view (by their drawn position) get drawn; the rest only move.
        let cap = CHAR_CAP.load(std::sync::atomic::Ordering::Relaxed);
        let mut capped: std::collections::HashSet<u32> = std::collections::HashSet::new();
        if cap > 0 {
            let mut near: Vec<(f32, u32)> = self
                .actors
                .iter()
                .filter(|(id, _)| !targets.contains(&Some(**id)))
                .map(|(id, a)| ((a.drawn - eye).length(), *id))
                .filter(|&(d, id)| d <= char_far && render::visible(&planes, self.actors[&id].drawn - Vec3::Y, 3.0))
                .collect();
            if near.len() > cap {
                near.select_nth_unstable_by(cap, |a, b| a.0.total_cmp(&b.0));
                capped.extend(near[cap..].iter().map(|&(_, id)| id));
            }
        }
        self.chars_capped = capped.len();
        // Hidden or faded actors (World::actor_alpha): not drawn at 0, blended below 1.
        let me_id = self.me.as_ref().map(|m| m.id);
        let alphas: HashMap<u32, f32> = self
            .actors
            .keys()
            .copied()
            .chain(me_id)
            .map(|id| (id, self.actor_alpha(id)))
            .filter(|(_, a)| *a < 1.0)
            .collect();
        let mut my_eye = None;
        // The lock's heights (client/target.rs point_height / lock_height): our point 13 every frame, the target's
        // point 7 once, from its first posed frame (the legged-model rule, point 5 x 0.8, not ported).
        let lock_want = self.lock.as_ref().filter(|l| l.height.is_none()).map(|l| l.target);
        let (mut my_mid, mut lock_h) = (None, None);
        let mut bodies: Vec<(Vec3, f32, f32)> = Vec::new();
        let mut draw = |m: &Model,
                        set: Option<&MotionSet>,
                        anim: &mut Anim,
                        motion: &MotionState,
                        pos: Vec3,
                        face: f32,
                        moved: f32,
                        salt: u32,
                        feet: bool,
                        rider: Option<&Model>| {
            // The motion runs whether or not it is drawn, so it is where it should be when it comes into view.
            let t0 = Instant::now();
            let anims = anim.step(m, set, motion, moved, dt);
            t[0] += t0.elapsed();
            // A riding animal (client/ride.rs, FUN_100cf210): its size info[10 + the rider's info[13]] / 100 x the
            // rider's scale.
            let scale = rider.map_or_else(|| m.ch.scale(motion.graph_size), |r| animal_scale(m, r, motion.graph_size));
            // A rider on a mount waits hidden and fades in (ride.rs hidden); ours keeps its mount with it, so a mount
            // never stands empty while the riding look is still loading.
            let fade = alphas.get(&salt).copied().unwrap_or(1.0) * mount_alpha.get(&salt).copied().unwrap_or(1.0);
            // A stub model (a home point crystal's 51, helpers' 50 / 52: a few millimetres tall) isn't drawn, but it is
            // posed (as the desktop's): its effects ride its points.
            let stub = !m.shown;
            if fade <= 0.0
                || capped.contains(&salt)
                || (pos - eye).length() > char_far
                || !render::visible(&planes, pos + Vec3::new(0.0, -scale, 0.0), 3.0 * scale)
            {
                return false;
            }
            let t1 = Instant::now();
            let model_at = m as *const Model as usize;
            let fighting = motion.status == 1 || targets.contains(&Some(salt));
            let every = if fighting { 1 } else { pose_every((pos - eye).length()) };
            if anim.posed.is_empty() || anim.posed_for != model_at || frame.wrapping_add(salt) % every == 0 {
                let grips = anim.grips(m, set);
                let (layers, over) = region_layers(&anims);
                anim.posed = crate::dat::character::pose_layers(&m.ch.skeleton, &layers, over, &grips);
                anim.posed_for = model_at;
            } else {
                skipped += 1;
            }
            if stub {
                t[1] += t1.elapsed();
                return false;
            }
            // Footsteps (client/footsteps.rs wanted / POINTS): the foot points of a stepping actor near the eye, from
            // the pose (the desktop reads them back from the GPU).
            if feet
                && m.ch.cib[1] >= 1
                && matches!(motion.status, 0 | 1 | 4 | 0x1c | 0x1f | 5 | 0x55)
                && pos.distance_squared(eye) < 900.0
            {
                let n = if m.ch.cib[0] == 2 { 4 } else { 2 };
                for (slot, &k) in FOOT_POINTS.iter().enumerate().take(n) {
                    if let Some(&(bone, off)) = m.ch.skeleton.points.get(k)
                        && let Some(b) = anim.posed.get(bone as usize)
                    {
                        let at = actor_matrix(pos, face, scale).transform_point3(b.at(off));
                        feet_at.push(Foot {
                            id: salt,
                            slot,
                            y: b.at(off).y,
                            pos,
                            at,
                            model: m.ch.files.first().copied(),
                            ratio: anim.ratio,
                            cib: m.ch.cib,
                            face,
                        });
                    }
                }
            }
            // First person: our eye's height (client/camera.rs first_person: point 6 resting or seated, else 0.91 x
            // point 12, at most 2), and we aren't drawn (the desktop fades us out).
            let height = |k: usize| {
                let &(bone, off) = m.ch.skeleton.points.get(k)?;
                anim.posed.get(bone as usize).map(|b| -b.at(off).y * scale)
            };
            if salt == my_id {
                my_mid = height(13).or(my_mid);
            } else if Some(salt) == lock_want {
                lock_h = height(7).or(lock_h);
            }
            if salt == my_id && fp {
                let k = if matches!(motion.status, 7 | 0x21 | 0x2c | 0x2f | 0x30 | 0x3f..=0x53) { 6 } else { 12 };
                if let Some(&(bone, off)) = m.ch.skeleton.points.get(k)
                    && let Some(b) = anim.posed.get(bone as usize)
                {
                    let h = -b.at(off).y * scale;
                    my_eye = Some(if k == 12 { (h * 0.91).min(2.0) } else { h });
                }
                t[1] += t1.elapsed();
                return false;
            }
            let t2 = Instant::now();
            let lamp = if points.is_empty() { None } else { lamp_at(pos, pos - Vec3::Y * scale) };
            prog.set_fade(fade);
            let (d, _) = prog.draw(&m.gpu, vp, &actor_matrix(pos, face, scale), &anim.posed, rows, lamp);
            // Its posed bones' reach: the highest one's height, the widest one's distance from the feet (point 7
            // sits low on some monsters' skeletons: a Quadav's never hid the flare, console run 323 shot 6).
            let (h, w) = anim.posed.iter().fold((0.5f32, 0.3f32), |(h, w), b| {
                (h.max(-b.t.y * scale), w.max(Vec2::new(b.t.x, b.t.z).length() * scale))
            });
            bodies.push((pos, h, w + 0.3));
            first += seen.insert(m as *const Model as usize) as u32;
            t[1] += t2 - t1;
            t[2] += t2.elapsed();
            draws += d;
            n += 1;
            true
        };
        // MODEL GLOWS (render/vita/effects.rs): the models owning glows in the late layer first, with any character
        // BEHIND one of those glows (farther than its middle, overlapping it on screen: console run 122 shot 5, our
        // character behind a conflux showed through its haze), then that layer, then everyone else (in front: not
        // tinted, run 118 shot 1).
        let owners = self.fx_gl.late_owners().to_vec();
        let behind = |p: Vec3| {
            // Its middle in view space (FFXI's y points down: the body is above its feet), and ~1.5 round it.
            let v = view.transform_point3(p - Vec3::Y);
            let dv = v.length();
            owners.iter().any(|&(_, lo, hi)| {
                let (c, r) = ((lo + hi) * 0.5, (hi - lo).length() * 0.5);
                let dc = c.length();
                if dv <= dc {
                    return false;
                }
                if dc <= r || dv < 1e-3 {
                    return true;
                }
                let gap = v.angle_between(c);
                gap < (r / dc).min(1.0).asin() + (1.5 / dv).atan()
            })
        };
        let before: std::collections::HashSet<u32> = self
            .actors
            .iter()
            .filter(|(id, a)| owners.iter().any(|o| o.0 == **id) || (!owners.is_empty() && behind(a.drawn)))
            .map(|(id, _)| *id)
            .collect();
        let me_first = self.me.as_ref().is_some_and(|m| !owners.is_empty() && behind(m.drawn));
        let mut ids: Vec<u32> = self.actors.keys().copied().collect();
        ids.sort_by_key(|id| !before.contains(id));
        let split = before.len();
        // The order: those before the layer, then (None) us when behind a glow, the layer, the rest, us last otherwise.
        let mut order: Vec<Option<u32>> = ids.iter().map(|&id| Some(id)).collect();
        let at = if me_first { split } else { order.len() };
        order.insert(at, None);
        let layer_at = split + me_first as usize;
        let my_id = self.my_id();
        for (k, who) in order.into_iter().enumerate() {
            if k == layer_at && layer_at > 0 {
                prog.end();
                self.fx_gl.composite_late();
                prog.begin(&self.atmos);
            }
            let Some(id) = who else {
                let (rider, bird) = rides.remove(&my_id).unwrap_or_default();
                let Some(m) = rider.or_else(|| self.me.as_ref().and_then(|me| self.model(&me.look))) else { continue };
                let me = self.me.as_mut().unwrap();
                let moved = if let Some(m) = me.staged {
                    m
                } else if me.moving {
                    Vec3::new(me.pos.x - me.prev.x, 0.0, me.pos.z - me.prev.z).length() / 2.0
                } else {
                    0.0
                };
                let rider = bird.is_some();
                let (mut at, mut face) = (me.drawn, me.face);
                self.ride_look = bird.as_ref().and_then(|b| {
                    let x = m.ch.skeleton.boxes.get(1)?;
                    Some(x[1] - x[0] + b.ch.mount.map_or(0.0, |mi| mi.cam_add()))
                });
                if let Some(b) = bird {
                    let _ =
                        draw(&b, None, &mut me.ride_anim, &me.motion, me.drawn, me.face, moved, my_id, true, Some(&m));
                    (at, face) = seat(&b, &me.ride_anim, &m, &me.anim, at, face, me.motion.graph_size);
                }
                let set = sets.get(&my_id).map(|s| &**s);
                if draw(&m, set, &mut me.anim, &me.motion, at, face, moved, my_id, !rider, None) {
                    self.me_drawn += 1;
                }
                continue;
            };
            let a = &self.actors[&id];
            let (rider, bird) = rides.remove(&id).unwrap_or_default();
            let Some(m) = rider.or_else(|| self.model(&a.look)) else { continue };
            let a = self.actors.get_mut(&id).unwrap();
            let moved = a.moved;
            let rider = bird.is_some();
            let (mut at, mut face) = (a.drawn, a.face);
            if let Some(b) = bird {
                let _ = draw(&b, None, &mut a.ride_anim, &a.motion, a.drawn, a.face, moved, id, true, Some(&m));
                (at, face) = seat(&b, &a.ride_anim, &m, &a.anim, at, face, a.motion.graph_size);
            }
            let _ = draw(&m, sets.get(&id).map(|s| &**s), &mut a.anim, &a.motion, at, face, moved, id, !rider, None);
        }
        prog.end();
        self.bodies = bodies;
        if let Some(h) = my_mid {
            self.lock_mid = h;
        }
        if let (Some(h), Some(l)) = (lock_h, self.lock.as_mut()) {
            l.height = Some(h);
        }
        if let Some(h) = my_eye {
            self.fp_height = h;
        }
        for (k, d) in t.into_iter().enumerate() {
            self.actor_parts[k] += d;
        }
        self.hitch.first_drawn += first;
        self.pose_skipped += skipped as u64;
        self.drawn_looks = seen;
        // The schedulers the motions started, through the effects for their sounds (motions dropped there).
        let mut calls = Vec::new();
        for (&id, a) in self.actors.iter_mut() {
            calls.extend(a.anim.fx.drain(..).map(|n| (id, n)));
        }
        if let Some(me) = self.me.as_mut() {
            calls.extend(me.anim.fx.drain(..).map(|n| (my_id, n)));
        }
        for (id, n) in calls {
            self.effects.on_scheduler_quiet(id, u32::from_le_bytes(n));
        }
        self.footsteps(feet_at);
        (draws, n)
    }

    /// client/footsteps.rs steps: a foot point that came down to the root's level (height < 0 -> >= 0) on a moving
    /// actor plays the step of the floor's surface from the zone's footstep folder (`fses`, `fser` in the rain).
    /// Missing there, the model file's own folder becomes the actor's (mounts' and flyers' steps). Then the
    /// surface's step effect (`w?00` walking, `0?00` running) from that folder at the foot. Not here yet: footprints
    /// (no decals drawn), the wading ripple, event op 0x61 and Sneak silencing.
    fn footsteps(&mut self, at: Vec<Foot>) {
        // Config > Misc. 2's footstep effects (retail 0x3f: 0 on).
        if self.cfg.get(0x3f) != 0 {
            return;
        }
        let my_id = self.my_id();
        let actors = &self.actors;
        self.feet.retain(|id, _| *id == my_id || actors.contains_key(id));
        self.contacts.retain(|id, _| *id == my_id || actors.contains_key(id));
        self.step_models.retain(|id, _| *id == my_id || actors.contains_key(id));
        let mut hits: HashMap<u32, Foot> = HashMap::new();
        for f in at {
            let prev = self.feet.entry(f.id).or_insert([0.0; 4]);
            // The step is the foot LEAVING the floor (y down: >= 0 -> < 0), as it pushes off a little behind the
            // body: retail's puff comes then (user). Client/footsteps.rs's touch-down crossing put it under the body
            // mid-stride (run 288: 0.42 ahead of the body; run 291: 0.4-0.5 behind).
            let down = prev[f.slot.min(3)] >= 0.0 && f.y < 0.0;
            prev[f.slot.min(3)] = f.y;
            if down {
                hits.insert(f.id, f);
            }
        }
        let Some(z) = &self.zone else { return };
        let rain = matches!(dat::weather::weather_tag(self.weather), "rain" | "squl" | "bolt");
        for (id, f) in hits {
            if f.ratio <= 1e-4 && f.cib[0] != 3 {
                continue;
            }
            let (surface, covered) = z.ground.surface(f.pos);
            let kind = f.cib[1] as i32;
            if surface == 0 || kind < 1 {
                continue;
            }
            let c = if kind < 10 { b'0' + kind as u8 } else { b'a' + (kind - 10) as u8 };
            // Scene +0x1cf: in areas 704..706 surface 3 sounds as 2 (footsteps.rs step_sound).
            let sound = if (704..=706).contains(&z.id) && surface == 3 { 2 } else { surface };
            let name = [b'0', b'0' + sound, c, b'1' + f.cib[2].max(0) as u8];
            // Walking (ratio < 0.5) a little softer than running.
            let level = if f.ratio < 0.5 { 101 } else { 127 };
            let local = actor_matrix(f.pos, f.face, 1.0).inverse().transform_point3(f.at);
            self.contacts.insert(id, (local, z.ground.floor_normal(f.pos).unwrap_or(Vec3::Y)));
            if self.step_models.insert(id, f.model).is_some_and(|was| was != f.model) {
                self.effects.forget_steps(id);
            }
            // client/footsteps.rs: the dust unless leg mode 3.
            let dust = (f.cib[0] != 3).then_some([if level == 101 { b'w' } else { b'0' }, b'0' + surface, b'0', b'0']);
            // Footprints ('fmrk') on surfaces 3, 4 and 8, unless leg mode 3.
            let print = f.cib[0] != 3 && matches!(surface, 3 | 4 | 8);
            self.effects.footstep(id, f.model, f.pos, Some(name), dust, print, rain && !covered, level);
            self.step_count += 1;
        }
    }

    /// This frame's button presses, then the interface sound for what they changed (client/mod.rs's ui_snap rule:
    /// the menus, cursors and target before and after).
    fn buttons(&mut self, pad: &Pad, vp: &Mat4, eye: Vec3) {
        let before = self.ui_snap();
        let pressed = pad.buttons & !self.pad_was;
        self.press(pad, vp, eye);
        let after = self.ui_snap();
        let sound = if std::mem::take(&mut self.refused) {
            Some(crate::audio::Ui::Error)
        } else {
            ui_sound(&before, &after, pressed)
        };
        if let Some(s) = sound
            && let Some(a) = self.audio.as_mut()
        {
            a.ui(s);
        }
    }

    fn ui_snap(&self) -> UiSnap {
        UiSnap {
            menu: self.menu.as_ref().map(|m| (m.depth(), m.cursor + if m.page == Page::Social { 1000 } else { 0 })),
            act: self.actmenu.as_ref().map(|m| (m.stack.len() - 1, m.top().1)),
            door: self.mogdoor.as_ref().map(|m| (m.list as usize, m.sel)),
            choice: self.event.as_ref().and_then(|e| e.choice()).map(|c| c.cursor),
            target: self.target,
            money: self.money.is_some(),
        }
    }

    /// This frame's button presses: targeting, /check, the chat log.
    fn press(&mut self, pad: &Pad, vp: &Mat4, eye: Vec3) {
        let pressed = pad.buttons & !self.pad_was;
        self.pad_was = pad.buttons;
        let tap = |b: u32| pressed & b != 0;
        // The target goes when it is gone too far, hidden, or a monster turned untargetable (target.rs invalid /
        // drop_rule, FUN_10152c70: a worm going underground hides its name, 0x00E @0x2B bit 3; that one also
        // disengages, here only while we fight).
        if let Some(id) = self.target {
            let me = self.me.as_ref().map_or(Vec3::ZERO, |m| m.drawn);
            let hidden = self.shown_alpha(id) <= 0.0;
            let off = self.actors.get(&id).is_some_and(|a| a.mob && (a.untargetable || a.target_off));
            if hidden || off || self.actors.get(&id).is_none_or(|a| (a.drawn - me).length() > TARGET_DROP) {
                log::info!("target {id:#x} dropped (hidden {hidden}, untargetable monster {off})");
                self.set_target(None);
                if off && !hidden && self.engaged() {
                    self.disengage();
                }
            }
        }
        if self.logout_at.is_some() || self.ime.is_some() {
            return;
        }
        // An event waiting for its actors (event_actors_ready): the buttons are its already (a CROSS here opened the
        // action menu, which then kept the input from the cutscene: console run 230).
        if self.event_pending.is_some() && self.event.is_none() {
            return;
        }
        // The map window has the buttons while it is open.
        if self.map_buttons(&tap) {
            return;
        }
        // So does the gil selector.
        if self.money_buttons(pressed, pad.buttons) {
            return;
        }
        // L3: first person on / off (retail's key function 0x10; the desktop's toggle_first).
        if tap(button::L3) {
            self.set_first_person(!self.first_person);
        }
        // R3: lock-on (retail's numpad * / H).
        if tap(button::R3) {
            self.set_lock(self.lock.is_none());
        }
        // START opens and closes the menu; while it is up it has the D-pad, CROSS and CIRCLE. The debug menu is its
        // first row (user: the START + SELECT combo was easy to miss and took screenshots).
        if tap(button::START) && self.menu.take().is_none() {
            self.menu = Some(Menu::new(Page::Commands));
        }
        self.trade_update();
        self.shop_update();
        self.guild_update();
        self.ls_update();
        self.bazaar_update();
        self.search_update();
        self.journal_update();
        self.synth_update();
        self.sort_tick();
        let on_config =
            self.menu.as_ref().is_some_and(|m| matches!(m.page, Page::ConfigVita | Page::Debug | Page::Retail(_)));
        if self.settings_dirty && !on_config {
            self.save_settings();
        }
        if self.cfg_dirty && !on_config {
            self.save_cfg();
        }
        if self.menu.is_some() {
            // Held LEFT / RIGHT / L / R repeat (the volume sliders): VOL_DELAY after the press, then every VOL_EVERY.
            const VOL_DELAY: Duration = Duration::from_millis(400);
            const VOL_EVERY: Duration = Duration::from_millis(60);
            let keys = button::LEFT | button::RIGHT | button::L_TRIGGER | button::R_TRIGGER;
            let held = pad.buttons & keys;
            let now = Instant::now();
            let mut repeat = 0;
            match self.vol_repeat {
                Some((b, next)) if held & b != 0 && pressed & keys == 0 => {
                    if now >= next {
                        repeat = b;
                        self.vol_repeat = Some((b, next + VOL_EVERY));
                    }
                }
                _ => {
                    let b = pressed & keys;
                    self.vol_repeat = (b != 0).then(|| (b & b.wrapping_neg(), now + VOL_DELAY));
                }
            }
            self.menu_buttons(&tap, repeat);
            return;
        }
        if self.mogdoor.is_some() {
            self.mogdoor_buttons(&tap);
            return;
        }
        if self.actmenu.is_some() {
            self.actmenu_buttons(&tap);
            return;
        }
        if tap(button::TRIANGLE) {
            self.log.big = !self.log.big;
            self.log.scroll = 0;
        }
        // D-pad left / right scroll the large log, else pick the previous / next target (below).
        if self.log.big {
            if tap(button::LEFT) {
                self.log.scroll_by(3);
            }
            if tap(button::RIGHT) {
                self.log.scroll_by(-3);
            }
        }
        // In an event: CROSS / CIRCLE go on with the dialogue; on a choice the D-pad moves, CROSS picks, CIRCLE
        // cancels.
        if let Some(e) = &mut self.event {
            if e.choice().is_some() {
                if tap(button::UP) {
                    e.move_cursor(-1);
                }
                if tap(button::DOWN) {
                    e.move_cursor(1);
                }
                if tap(button::CROSS) {
                    e.choose(true);
                } else if tap(button::CIRCLE) {
                    e.choose(false);
                }
            } else if e.msg().is_some_and(|m| m.prompt) && tap(button::CROSS | button::CIRCLE) {
                e.advance();
            }
            return;
        }
        // L2 + D-pad left / right: a quarter turn (user, for first-person checks: exactly 90 degrees each).
        if pad.held(button::L2) {
            let dir = self.me.as_ref().map_or(0, |m| m.dir);
            // A larger rot turns right (as the right stick pushed right: cam.yaw = -face falls).
            let turn = if tap(button::RIGHT) {
                Some(dir.wrapping_add(64))
            } else if tap(button::LEFT) {
                Some(dir.wrapping_sub(64))
            } else {
                None
            };
            if let Some(d) = turn {
                self.turn_to(d);
                // A measurement of the new view, as a test spot's (3 s, then 8 s; a call when logged).
                let (id, name) = self.zone.as_ref().map_or((0, String::new()), |z| (z.id, self.area(z.id as u16)));
                let at = self.me.as_ref().map_or(Vec3::ZERO, |m| m.pos);
                self.spot_label = format!("{name} ({id}) at ({:.1}, {:.1}, {:.1}) facing {d}", at.x, at.y, at.z);
                self.spot_measure = Some((Instant::now(), 0));
            }
        } else {
            if !self.log.big && tap(button::RIGHT) {
                self.cycle_target(vp, eye, 1);
            }
            if !self.log.big && tap(button::LEFT) {
                self.cycle_target(vp, eye, -1);
            }
        }
        if let Some(k) = self.key_target.take() {
            self.target_key(k, vp, eye);
        }
        if tap(button::CIRCLE) && self.target.is_some() {
            self.set_target(None);
        }
        // SQUARE while riding: /dismount (textcmd.rs: category 0x12 on ourselves).
        if tap(button::SQUARE)
            && let Some(me) = &self.me
            && matches!(me.motion.status, 5 | 0x55)
        {
            log::info!("SQUARE: /dismount");
            let _ = self.net.commands.send(NetCommand::Act { target: me.id, index: me.index, action: 0x12 });
        } else if tap(button::SQUARE) && self.engaged() {
            self.disengage();
        }
        // CROSS by the Mog House door: its exit menu (client/myroom.rs, LAB_101d6040).
        if tap(button::CROSS) && self.near_mog_door() {
            self.open_mogdoor();
            return;
        }
        // CROSS: talk to an NPC or a door, check a player or a monster.
        if tap(button::CROSS)
            && let Some(t) = self.target
        {
            if self.talks_to(t) {
                self.talk(t);
            } else {
                self.open_actmenu();
            }
        } else if tap(button::CROSS) && self.event.is_none() {
            self.open_actmenu();
        }
    }

    /// What the action menu knows of the target.
    fn target_info(&self) -> super::actions::TargetInfo {
        let id = self.target;
        let a = id.and_then(|t| self.actors.get(&t));
        super::actions::TargetInfo {
            id,
            me: id.is_some() && id == Some(self.my_id()),
            hostile: a.is_some_and(|a| a.mob),
            npc: a.is_some_and(|a| a.kind == EntityKind::Npc && !a.mob),
            trust: a.is_some_and(|a| a.marks.trust),
            our_trust: a.is_some_and(|a| a.marks.trust) && id.is_some_and(|t| self.party.members().any(|m| m.id == t)),
        }
    }

    /// The lists' view of us; None before the tables are in.
    fn known(&self) -> Option<super::actions::Known<'_>> {
        let ((main, sub), status) = (self.jobs?, self.me.as_ref()?.motion.status);
        let (mp, tp) = self.vitals.map_or((0, 0), |v| (v.1, v.2));
        Some(super::actions::Known {
            acts: self.acts.as_deref()?,
            names: self.names.as_deref().map(|n| n as &dyn dat::names::NameSource),
            spells: &self.spells_known,
            commands: &self.commands_known,
            main,
            sub,
            mp,
            tp,
            status,
            pet: self.pet,
            spell_recast: &self.spell_recast,
            ability_recast: &self.ability_recast,
            recasts_seen: self.recasts_seen,
        })
    }

    /// CROSS on a target that is not an NPC, or on nothing: the action menu (FUN_10127790).
    fn open_actmenu(&mut self) {
        let status = self.me.as_ref().map_or(0, |m| m.motion.status);
        let items: Vec<u8> = super::actions::commands(&self.target_info(), status)
            .into_iter()
            .filter(|&c| c != 0x15 && c != cmd_call_help())
            .collect();
        log::info!("action menu: {:?}", items);
        self.actmenu = Some(super::actions::Menu::new(items));
    }

    /// The action menu's rows now: (text, usable) per row of the shown screen, and its title.
    fn actmenu_rows(&self) -> (String, Vec<(String, bool)>) {
        use super::actions::{self as act, Screen};
        let Some(m) = &self.actmenu else { return (String::new(), Vec::new()) };
        let k = self.known();
        match &m.top().0 {
            Screen::Commands(items) => {
                let title = match self.target.and_then(|t| self.actors.get(&t)) {
                    Some(a) => self.shown_name(a).to_string(),
                    None if self.target.is_some() => self.my_name.clone(),
                    None => "Commands".into(),
                };
                let ready = |c: u8| match c {
                    cmd::MAGIC => k.as_ref().is_some_and(|k| !k.magic_cats().is_empty()),
                    7 => k.as_ref().is_some_and(|k| !k.ability_cats().is_empty()),
                    0x19 => k.as_ref().is_some_and(|k| !k.spell_rows(8).is_empty()),
                    _ => act::command_done(c),
                };
                (title, items.iter().map(|&c| (act::command_name(c).to_string(), ready(c))).collect())
            }
            Screen::Cats(magic, cats) => {
                let name = |t: u16| if *magic { act::magic_type_name(t) } else { act::ability_type_name(t) };
                let title = if *magic { "Magic" } else { "Abilities" };
                (title.into(), cats.iter().map(|&t| (name(t).to_string(), true)).collect())
            }
            Screen::Target(spell, id, to) => {
                let title = match &k {
                    Some(k) if *spell => k.spell_name(*id),
                    Some(k) => k.ability_name(*id),
                    None => String::new(),
                };
                let me = self.my_id();
                let rows = to
                    .iter()
                    .map(|&t| {
                        let name = match self.actors.get(&t) {
                            _ if t == me => format!("{} (you)", self.my_name),
                            Some(a) => self.shown_name(a).to_string(),
                            None => format!("{t:#x}"),
                        };
                        (name, true)
                    })
                    .collect();
                (format!("{title}: on whom?"), rows)
            }
            Screen::List(spells, ty, rows) => {
                let title = if *spells { act::magic_type_name(*ty) } else { act::ability_type_name(*ty) };
                let rows = match &k {
                    Some(k) => rows.iter().map(|&id| k.row(*spells, id)).collect(),
                    None => Vec::new(),
                };
                (title.into(), rows)
            }
        }
    }

    /// The action menu's buttons: D-pad moves (left / right by 5), CROSS picks, CIRCLE goes back and closes it from
    /// the commands.
    fn actmenu_buttons(&mut self, tap: &dyn Fn(u32) -> bool) {
        use super::actions::Screen;
        let n = self.actmenu_rows().1.len();
        let Some(m) = &mut self.actmenu else { return };
        let c = m.cursor();
        let step = |c: &mut usize, by: isize| *c = (*c as isize + by).rem_euclid(n.max(1) as isize) as usize;
        if tap(button::UP) {
            step(c, -1);
        }
        if tap(button::DOWN) {
            step(c, 1);
        }
        if tap(button::LEFT) {
            step(c, -5);
        }
        if tap(button::RIGHT) {
            step(c, 5);
        }
        if tap(button::CIRCLE) {
            m.stack.pop();
            if m.stack.is_empty() {
                self.actmenu = None;
            }
            return;
        }
        if !tap(button::CROSS) {
            return;
        }
        let (screen, at) = m.top().clone();
        match screen {
            Screen::Commands(items) => {
                let Some(&c) = items.get(at) else { return };
                self.command(c);
            }
            Screen::Cats(magic, cats) => {
                let Some(&ty) = cats.get(at) else { return };
                let Some(k) = self.known() else { return };
                let rows = if magic { k.spell_rows(ty) } else { k.ability_rows(ty) };
                if let Some(m) = &mut self.actmenu {
                    m.stack.push((Screen::List(magic, ty, rows), 0));
                }
            }
            Screen::List(true, _, rows) => {
                if let Some(&s) = rows.get(at) {
                    self.use_action(true, s, false);
                }
            }
            Screen::Target(spell, id, to) => {
                if let Some(&t) = to.get(at) {
                    self.send_action(spell, id, t);
                }
            }
            Screen::List(false, _, rows) => {
                let Some(&i) = rows.get(at) else { return };
                let sub = self.acts.as_ref().and_then(|a| a.abilities.get(i as usize)).map_or(0, |a| a.sub);
                // A row opening a sub-list (Phantom Roll, Rune Enchantment, Blood Pact: Rage...).
                if sub != 0 {
                    let rows = self.known().map(|k| k.sub_rows(sub)).unwrap_or_default();
                    if let Some(m) = &mut self.actmenu {
                        m.stack.push((Screen::List(false, sub as u16, rows), 0));
                    }
                } else {
                    self.use_action(false, i, false);
                }
            }
        }
    }

    /// A command row (combat.rs choose).
    fn command(&mut self, c: u8) {
        use super::actions::Screen;
        let Some(k) = self.known() else { return };
        let push = |w: &mut Self, s: Screen| {
            if let Some(m) = &mut w.actmenu {
                m.stack.push((s, 0));
            }
        };
        match c {
            cmd::MAGIC => {
                let cats = k.magic_cats();
                if cats.is_empty() {
                    self.refuse(0x57);
                } else {
                    push(self, Screen::Cats(true, cats));
                }
            }
            7 => {
                let cats = k.ability_cats();
                push(self, Screen::Cats(false, cats));
            }
            0x19 => {
                let rows = k.spell_rows(8);
                push(self, Screen::List(true, 8, rows));
            }
            cmd::ATTACK | cmd::SWITCH_TARGET => {
                self.actmenu = None;
                match self.target {
                    Some(t) if self.attackable(t) => self.attack(t),
                    _ => self.print("Target a monster first.", [0x80, 0x80, 0x80, 0x80]),
                }
            }
            cmd::DISENGAGE => {
                self.actmenu = None;
                self.disengage();
            }
            // combat.rs: Talk with 1 in the action's parameter (c2s 0x01A @0x0C); LSB releases the trust.
            cmd::RELEASE => {
                self.actmenu = None;
                if let Some((id, index)) = self.target.and_then(|t| self.actors.get(&t).map(|a| (t, a.index))) {
                    let mut body = crate::client::net::action_body(id, index, 0);
                    body[8..12].copy_from_slice(&1u32.to_le_bytes());
                    log::info!("party: releasing trust {id:#x}");
                    let _ = self.net.commands.send(NetCommand::Packet { id: 0x01A, body });
                }
            }
            0xa | cmd::CHECK => {
                self.actmenu = None;
                self.check();
            }
            // A player's trade or an NPC's hand-over (vita/trade.rs). The adventuring fellow's Trade (cmd::TRADE_NPC)
            // is not done: it falls to the line below.
            cmd::TRADE => {
                self.actmenu = None;
                self.trade_start();
            }
            0xf => {
                self.actmenu = None;
                if let Some(me) = &self.me {
                    let _ = self.net.commands.send(NetCommand::Act { target: me.id, index: me.index, action: 0x12 });
                }
            }
            _ => self
                .print(&format!("{}: not on the Vita yet.", super::actions::command_name(c)), [0x80, 0x80, 0x80, 0x80]),
        }
    }

    /// A group 7 refusal line (textcmd.rs refuse).
    fn refuse(&mut self, id: usize) {
        let line = self.battle.as_ref().and_then(|b| b.group7(id));
        log::info!("refused: group 7 {id:#x} {line:?}");
        if let Some(l) = line {
            self.print(&l, [0xff, 0x90, 0x90, 0xff]);
        }
    }

    /// A spell or ability chosen: refused by its check, else sent to its one possible target, or a choice between
    /// the target and us (`direct`: a typed line, which takes the first).
    fn use_action(&mut self, spell: bool, id: u16, direct: bool) {
        let Some(k) = self.known() else { return };
        let check = if spell { k.spell_check(id) } else { k.ability_check(id) };
        if let Some(m) = check {
            self.refuse(m);
            return;
        }
        let bits = if spell {
            k.acts.spell(id).map_or(0, |r| r.targets)
        } else {
            k.acts.abilities.get(id as usize).map_or(0, |a| a.targets)
        };
        let to = super::actions::candidates(bits, &self.target_info(), self.my_id());
        match to.len() {
            0 => self.print("Choose a target for that first.", [0x80, 0x80, 0x80, 0x80]),
            1 => self.send_action(spell, id, to[0]),
            _ if direct => self.send_action(spell, id, to[0]),
            _ => {
                if let Some(m) = &mut self.actmenu {
                    m.stack.push((super::actions::Screen::Target(spell, id, to), 0));
                }
            }
        }
    }

    /// Magic: c2s 0x01A category 3 with the spell id (textcmd.rs magic); weapon skills (table 0..0x1ff) category 7
    /// with the id, job abilities and pet commands category 9 with id - 0x200 (weapon_skill / ability).
    fn send_action(&mut self, spell: bool, id: u16, t: u32) {
        let index =
            if t == self.my_id() { self.me.as_ref().map(|m| m.index) } else { self.actors.get(&t).map(|a| a.index) };
        let Some(index) = index else { return };
        let Some(k) = self.known() else { return };
        let (category, param, name) = if spell {
            (3, id as u32, k.spell_name(id))
        } else {
            let Some(a) = k.acts.abilities.get(id as usize) else { return };
            let (c, p) = if a.id < 0x200 { (7, a.id as u32) } else { (9, (a.id - 0x200) as u32) };
            (c, p, k.ability_name(id))
        };
        log::info!(
            "{name} ({}, category {category}, param {param}) on {t:#x}",
            if spell { "spell" } else { "ability" }
        );
        self.actmenu = None;
        let body = super::actions::act_body(t, index, category, param);
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x01A, body });
    }

    /// /ma, /ja, /ws, /pet "Name" [<t> | <me>]: the named spell or ability among those known (textcmd.rs magic /
    /// ability / weapon_skill; the target as the menu picks it unless <me>).
    fn typed_action(&mut self, verb: &str, rest: &str) {
        let rest = rest.trim();
        let (name, me) = match rest.rfind('<') {
            Some(i) => (rest[..i].trim(), rest[i..].eq_ignore_ascii_case("<me>")),
            None => (rest, false),
        };
        let name = name.trim_matches('"').trim();
        if me {
            self.set_target(Some(self.my_id()));
        }
        let Some(k) = self.known() else { return };
        let found = if matches!(verb, "ma" | "magic" | "nin" | "ninjutsu" | "so" | "song") {
            k.spell_rows(0)
                .into_iter()
                .chain(k.spell_rows(8))
                .find(|&s| k.spell_name(s).eq_ignore_ascii_case(name))
                .map(|s| (true, s))
        } else {
            [1u16, 3, 2]
                .into_iter()
                .flat_map(|t| k.ability_rows(t))
                .chain((6u8..0x18).flat_map(|t| k.sub_rows(t)))
                .find(|&i| k.ability_name(i).eq_ignore_ascii_case(name))
                .map(|i| (false, i))
        };
        match found {
            Some((true, s)) => self.use_action(true, s, true),
            Some((false, i)) => self.use_action(false, i, true),
            None => self.print(&format!("/{verb}: \"{name}\" is not one you know."), [0x80, 0x80, 0x80, 0x80]),
        }
    }

    /// We stand within talk range of the Mog House's door.
    fn near_mog_door(&self) -> bool {
        let (Some(me), Some(door)) = (&self.me, self.zone.as_ref().and_then(|z| z.mog_door)) else { return false };
        self.myroom.is_some() && (me.drawn - door).length() <= event::TALK_RANGE
    }

    /// c2s 0x05E 'zmrq' mode 0 (FUN_1008aec0, client/mod.rs leave_room): LSB re-zones us to the area we entered from.
    fn leave_room(&mut self, mode: u8) {
        let Some(r) = self.myroom else { return };
        if self.event.is_some() || self.leave_at.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        let bit = myroom::exit_bit(&r);
        log::info!("leaving the Mog House (exit bit {bit}, mode {mode:#x})");
        self.print("Leaving the Mog House...", [0x80, 0x80, 0x80, 0x80]);
        self.leave_at = Some(Instant::now());
        let _ = self.net.commands.send(NetCommand::MyRoomExit { bit, mode });
    }

    /// LAB_101d6040 (client/mod.rs open_mogdoor): the exit menu when the house has an exit bit, else straight out.
    /// "Change floors" only when 2F is unlocked (s2c 0x067); the Garden is always offered: its key item is the
    /// server's to check (LSB refuses an exit it does not allow, and turns a disabled Garden
    /// into the area entered from).
    fn open_mogdoor(&mut self) {
        let Some(r) = self.myroom else { return };
        let bit = myroom::exit_bit(&r);
        let zone = self.zone.as_ref().map(|z| z.id);
        if bit == 0 {
            // LSB sends no exit bit until the nation's exit quest sets it (0x00A GetMogHouseLeavingFlag, mhflag).
            self.menu = Some(Menu::new(Page::LeaveRoom { city: myroom::in_city(zone) }));
            return;
        }
        // +0x1a (client/mod.rs open_mogdoor): our own house, in a city with floors, 2F unlocked (LSB: mhflag 0x20).
        let floors = myroom::in_city(zone) && self.mh.0 == 0 && myroom::has_floors(&r) && self.mh.1;
        self.mogdoor = Some(myroom::Menu { bit, sel: 0, list: false, floors, garden: true, floor: r.floor });
    }

    /// The door menu's title (group 9 0x45) and rows (client/mod.rs mogdoor_rows): the four choices, or the areas.
    fn mogdoor_rows(&self) -> (String, Vec<(String, [u8; 4])>) {
        let g9 = |id: usize| self.battle.as_ref().and_then(|b| b.group9(id)).unwrap_or_default();
        let Some(m) = &self.mogdoor else { return (String::new(), Vec::new()) };
        let rows = if m.list {
            myroom::areas(m.bit).iter().map(|&z| (self.area(z), WHITE)).collect()
        } else {
            myroom::ROWS
                .iter()
                .enumerate()
                .map(|(k, &(_, id))| (g9(id), if k == 2 && !m.floors { [128, 128, 128, 255] } else { WHITE }))
                .collect()
        };
        (g9(0x45), rows)
    }

    /// The door menu's buttons: D-pad moves, CROSS picks (FUN_101d6540), CIRCLE goes back or closes.
    fn mogdoor_buttons(&mut self, tap: &dyn Fn(u32) -> bool) {
        let Some(m) = &mut self.mogdoor else { return };
        let n = m.rows().max(1);
        if tap(button::UP) {
            m.sel = (m.sel + n - 1) % n;
        }
        if tap(button::DOWN) {
            m.sel = (m.sel + 1) % n;
        }
        if tap(button::CIRCLE) && m.back() {
            self.mogdoor = None;
            return;
        }
        if !tap(button::CROSS) {
            return;
        }
        match m.pick() {
            myroom::Pick::Close => self.mogdoor = None,
            myroom::Pick::Exit(mode) => {
                self.mogdoor = None;
                self.leave_room(mode);
            }
            myroom::Pick::Refused(id) => {
                if let Some(line) = id.and_then(|id| self.battle.as_ref().and_then(|b| b.group9(id))) {
                    self.print(&line, [0x80, 0x80, 0x80, 0x80]);
                }
            }
            myroom::Pick::None => {}
        }
    }

    /// An NPC (id high byte 1, not the Mog House door 0x1000000), not a monster (target.rs talks_to).
    /// Not a trust: LSB takes any Talk on our trust as its release (packet_system.cpp 0x01A action 0), and retail
    /// offers trusts no Talk (the action menu's Release does it).
    fn talks_to(&self, id: u32) -> bool {
        id >> 24 == 1
            && id != 0x0100_0000
            && self.actors.get(&id).is_some_and(|a| a.kind == EntityKind::Npc && !a.mob && !a.marks.trust)
    }

    /// c2s 0x01A action 0 (Talk) on the target; the server answers with an event or a zone line (client/event.rs
    /// talk_with).
    fn talk(&mut self, id: u32) {
        let Some(a) = self.actors.get(&id) else { return };
        let me = self.me.as_ref().map_or(Vec3::ZERO, |m| m.drawn);
        if a.index == 0 || matches!(a.motion.status, 2 | 3) || self.event.is_some() || self.event_pending.is_some() {
            return;
        }
        // Not while mounted (talk_with: FUN_101cbe50's refusal; run 015's door talks on a chocobo went unanswered).
        if self.me.as_ref().is_some_and(|m| matches!(m.motion.status, 5 | 0x55)) {
            self.print("You cannot do that while mounted. (SQUARE dismounts.)", [0x80, 0x80, 0x40, 0x80]);
            return;
        }
        if (a.drawn - me).length() > event::TALK_RANGE {
            self.print("Target out of range.", [0x80, 0x80, 0x80, 0x80]);
            return;
        }
        log::info!(
            "talk: {} ({id:#x}, index {:#x}){}",
            self.shown_name(a),
            a.index,
            if a.door != 0 { ", a door" } else { "" }
        );
        let _ = self.net.commands.send(NetCommand::Act { target: id, index: a.index, action: 0 });
    }

    /// The name shown for an actor: doors and other hidden names (a leading '_') as "Door" or nothing.
    fn shown_name<'a>(&self, a: &'a Actor) -> &'a str {
        if a.name.starts_with('_') || a.name.is_empty() { if a.door != 0 { "Door" } else { "" } } else { &a.name }
    }

    /// A door's state into the collision (client/doors.rs): 8 / 0x1a / 0x1d open and let us through, 9 / 0x1b /
    /// 0x1e / 0x2e close; 0x2d opens but stays solid. A door first seen in another state is closed.
    fn door_state(&mut self, id: u32) {
        let Some(a) = self.actors.get_mut(&id) else { return };
        let s = a.motion.status;
        if a.door == 0 || a.door_state == Some(s) {
            return;
        }
        let first = a.door_state.is_none();
        let solid = door_solid(s, first);
        a.door_state = Some(s);
        let door = a.door;
        let Some(z) = &self.zone else { return };
        if let Some(solid) = solid {
            z.ground.set_door(door, solid);
            log::info!("door {door:#x} ({}): state {s:#x}, {}", a.name, if solid { "closed" } else { "open" });
        }
        // The swing (client/doors.rs update): at first sight the instant pose, then open / clos on each change.
        let opens = matches!(s, 8 | 0x1a | 0x1d | 0x2d);
        let shuts = matches!(s, 9 | 0x1b | 0x1e | 0x2e);
        let name = match (first, opens) {
            (true, true) => "into",
            (true, false) => "intc",
            (false, true) => "open",
            (false, false) if shuts => "clos",
            _ => return,
        };
        let now = self.ticks();
        let played = self.swings.play(&z.scripts, door, name, now)
            || (first && opens && self.swings.play(&z.scripts, door, "open", now));
        if !first && !played && (z.gpu.has_door(door) || z.sub.as_ref().is_some_and(|s| s.gpu.has_door(door))) {
            log::info!("door {door:#x}: no {name} scheduler");
        }
    }

    /// The world's clock in 60 Hz ticks (door swings).
    fn ticks(&self) -> f32 {
        self.started.elapsed().as_secs_f32() * 60.0
    }

    /// c2s 0x01A action 0x14 once the zone and we are in (client/mod.rs res_rdy).
    fn send_res_rdy(&mut self) {
        let Some(me) = &self.me else { return };
        if self.res_rdy.sent || self.zone.is_none() {
            return;
        }
        let since = *self.res_rdy.since.get_or_insert_with(Instant::now);
        let ticks = since.elapsed().as_secs_f32() * 60.0;
        let r = &self.res_rdy;
        let go = if self.myroom.is_some() {
            ticks >= 20.0
        } else {
            r.kings.len() >= r.send_count as usize || ticks >= 600.0
        };
        if go {
            log::info!(
                "0x01A SendResRdy sent after {:.0} ticks ({} of {} king actors)",
                ticks,
                r.kings.len(),
                r.send_count
            );
            let body = crate::client::net::action_body(me.id, me.index, 0x14);
            let _ = self.net.commands.send(NetCommand::Packet { id: 0x01A, body });
            self.res_rdy.sent = true;
        }
    }

    /// Every door's box as its last state has it, on a ground just swapped in (client/doors.rs reapply).
    fn reapply_doors(&self) {
        let Some(z) = &self.zone else { return };
        for a in self.actors.values().filter(|a| a.door != 0) {
            if let Some(solid) = a.door_state.and_then(|s| door_solid(s, false)) {
                z.ground.set_door(a.door, solid);
            }
        }
    }

    /// FUN_10178a20 / FUN_101787c0 each frame (client/mod.rs update_sub_area): the sub-area trigger under us loads
    /// its interior (building's walls and collision) off this thread, or one for id 0 unloads it.
    fn update_sub_area(&mut self) {
        let Some(feet) = self.me.as_ref().map(|m| m.pos) else { return };
        let Some(z) = self.zone.as_mut() else { return };
        // The event's op 0x75 waits while its ask is pending or loading.
        self.stage.sub_busy = z.sub_asked.is_some() || (z.sub_event && z.sub_loading.is_some());
        if z.subs.is_empty() {
            if z.sub_asked.take().is_some() {
                log::info!("event: this area has no interiors");
                self.stage.sub_busy = false;
            }
            return;
        }
        if let Some((id, rx)) = &z.sub_loading {
            let id = *id;
            let r = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("its thread ended")),
            };
            z.sub_loading = None;
            match r {
                Ok(l) => {
                    // The budget pass: each step's time (sub-area timing line below).
                    let t = Instant::now();
                    l.ground.keep_body(&z.ground);
                    let t_keep = t.elapsed();
                    // The ground in use goes before the interior's meshes come: the two at once is the peak.
                    drop(std::mem::replace(&mut z.ground, l.ground));
                    let t_drop = t.elapsed();
                    z.scripts.extend(l.scripts);
                    z.ground_keys = l.keys;
                    let (mut t_up, mut t_scene) = (t_drop, t_drop);
                    let t_old;
                    match l.scene {
                        Some(scene) => {
                            let gpu = ZoneGpu::upload_with(&scene, Some(z.gpu.textures()));
                            t_up = t.elapsed();
                            drop(scene);
                            t_scene = t.elapsed();
                            let (tex, models, placed) = gpu.sizes();
                            let extent = gpu.extent();
                            // The interior before it (if any) goes here: its GL objects deleted.
                            z.sub = Some(Sub { id, gpu, extent, lamps: l.lamps });
                            t_old = t.elapsed();
                            log::info!(
                                "sub-area {id} in (zone {}): on the GPU in {:.2?}: {models} models, {placed} placements, {:.1} MiB of textures; {}",
                                z.id,
                                t.elapsed(),
                                tex as f64 / 1048576.0,
                                super::heap_line()
                            );
                        }
                        None => {
                            let was = z.sub.take().map(|s| s.id);
                            t_old = t.elapsed();
                            log::info!("sub-area {was:?} out: the zone's ground is back; {}", super::heap_line());
                        }
                    }
                    if !std::mem::take(&mut z.sub_event) {
                        let _ = self.net.commands.send(NetCommand::SubMap { state: 1, id: id as u16 });
                    }
                    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
                    let t_log = t.elapsed();
                    self.reapply_doors();
                    log::info!(
                        "sub-area {id} timing, swap (ms, cumulative): keep_body {:.1}, old ground freed {:.1}, upload {:.1}, scene freed {:.1}, old interior freed {:.1}, logged {:.1}, doors {:.1}",
                        ms(t_keep),
                        ms(t_drop),
                        ms(t_up),
                        ms(t_scene),
                        ms(t_old),
                        ms(t_log),
                        ms(t.elapsed())
                    );
                    return;
                }
                Err(e) => {
                    // Not tried again until we leave its trigger (sub_refused), as a refusal for room.
                    log::warn!("sub-area {id}: {e:#}; {}", super::heap_line());
                    z.sub_refused = Some(id);
                    z.sub_event = false;
                    self.reapply_doors();
                    self.print("Not enough memory to load this area.", [0x80, 0x80, 0x40, 0x80]);
                    return;
                }
            }
        }
        // FUN_10178a20: one asked for (an event's), else the trigger under us (in an event's area too).
        let asked = z.sub_asked.take();
        let Some(want) = asked.or_else(|| dat::zone::sub_area_at(&z.subs, feet.to_array())) else {
            z.sub_refused = None;
            return;
        };
        let current = z.sub.as_ref().map(|s| s.id);
        let unload = want == 0 && current.is_some();
        if !unload && (want == 0 || current == Some(want) || !dat::zone::declares_sub_area(&z.subs, want)) {
            if asked.is_some() {
                log::info!("event: sub-area {want} not loaded (in already, or not this area's)");
                self.stage.sub_busy = false;
            }
            return;
        }
        if z.sub_refused == Some(want) && asked.is_none() {
            return;
        }
        z.sub_event = asked.is_some();
        let t = Instant::now();
        let Some(collision) = z.collision.clone() else { return };
        // The PS2's way (EmergencyCreateMcb): no load without room for it. Here: say so, and stay as we are.
        let need = merge_mib(collision.idx.len());
        let room = heap_room(need);
        let t_room = t.elapsed();
        if !room {
            log::warn!("sub-area {want}: needs {need:.1} MiB more heap, not loaded; {}", super::heap_line());
            z.sub_refused = Some(want);
            z.sub_event = false;
            self.stage.sub_busy = false;
            self.print("Not enough memory to load this area.", [0x80, 0x80, 0x40, 0x80]);
            return;
        }
        log::info!(
            "sub-area {want} {} (zone {}); {}",
            if unload { "unloading" } else { "loading" },
            z.id,
            super::heap_line()
        );
        let t_logged = t.elapsed();
        // FUN_10176dd0(0): every door box solid while a trigger's load runs.
        z.ground.close_all_doors();
        let t_doors = t.elapsed();
        let (tx, rx) = channel();
        let (index, keys, zone_keys) = (self.index.clone(), self.keys.clone(), z.light_keys.clone());
        let spawned = std::thread::Builder::new().name("sub-area".into()).stack_size(1 << 20).spawn(move || {
            super::sys::pin("sub-area", 0b110);
            let r = if want == 0 {
                Ok(SubLoaded {
                    scene: None,
                    ground: Ground::from_collision(&collision, &zone_keys),
                    scripts: Default::default(),
                    lamps: Vec::new(),
                    keys: zone_keys,
                })
            } else {
                load_sub(&index, &keys, want, &collision, &zone_keys)
            };
            let _ = tx.send(r);
        });
        let t_spawn = t.elapsed();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        log::info!(
            "sub-area {want} timing, start (ms, cumulative): heap check {:.1}, logged {:.1}, doors closed {:.1}, thread spawned {:.1}",
            ms(t_room),
            ms(t_logged),
            ms(t_doors),
            ms(t_spawn)
        );
        match spawned {
            Ok(_) => z.sub_loading = Some((want, rx)),
            Err(e) => {
                // Not tried again until we step off its trigger (run 242 retried every frame).
                log::warn!("sub-area {want}: no thread: {e}");
                z.sub_refused = Some(want);
                z.sub_event = false;
                self.stage.sub_busy = false;
                self.reapply_doors();
            }
        }
    }

    /// The server's zone lines (s2c 0x036 talk, 0x02A, 0x027, 0x043, 0x03B): the zone's dialogue text into the log
    /// (client/event.rs zone_text, without its event window for 0x03B).
    fn zone_text(&mut self, t: &ZoneText) {
        let Some(zone) = self.zone.as_ref().map(|z| z.id) else { return };
        // The zone's dialogue read at zone-in (event::Files; a read here on the first line cost 191 ms, run 043).
        let files = self.files_for(zone);
        let id = (t.mes & 0x7fff) as u32;
        let Some(raw) = files.dialog.as_ref().and_then(|d| d.raw(id)) else {
            log::info!("zone text {id} is not in zone {zone}'s dialogue");
            return;
        };
        let named = t.mes & 0x8000 == 0;
        let entity = self.actors.get(&t.actor).filter(|a| a.index == t.index);
        let entity_name = entity.map(|a| self.shown_name(a).to_string());
        let by_name = !t.name.is_empty() && (t.actor == 0 || !named);
        let speaker =
            if by_name || entity_name.is_none() { t.name.clone() } else { entity_name.clone().unwrap_or_default() };
        let speaker_female = if t.actor == self.my_id() {
            matches!(self.my_race, 2 | 4 | 6 | 7)
        } else {
            entity.is_some_and(|a| a.female)
        };
        let prefix = match t.packet {
            0x027 if named && !t.name2.is_empty() => t.name2.clone(),
            0x027 if named => t.strings.first().cloned().unwrap_or_default(),
            _ if named || by_name => speaker.clone(),
            _ => String::new(),
        };
        let ctx = crate::dat::dialog::Ctx {
            player: self.my_name.clone(),
            speaker,
            num: t.num,
            g: self.event_mem.g.map(|v| v as i32),
            strings: t.strings.clone(),
            female: matches!(self.my_race, 2 | 4 | 6 | 7),
            actors: (t.packet != 0x027).then_some([speaker_female; 2]),
            msg_name: if t.packet == 0x027 { String::new() } else { entity_name.unwrap_or_else(|| t.name.clone()) },
            slots: self.event_mem.names,
            me: self.my_id(),
            names: self.names.clone().map(|n| n as Arc<dyn dat::names::NameSource>),
            ..Default::default()
        };
        let e = crate::dat::dialog::expand(&raw, &ctx);
        // The log mode: Type below 8 by table 0x1035b944, else 0; a 1f code in the text overrides it.
        const MODES: [u8; 8] = [0x8e, 0xa1, 0x90, 0x91, 0x92, 0xa1, 0x94, 0x95];
        let mode = e.mode.unwrap_or(MODES.get(t.kind as usize).copied().unwrap_or(0));
        let colour = self.battle.as_ref().map_or([0x80; 4], |bt| bt.colour_in(mode, &self.cfg));
        for (k, l) in e.lines.iter().enumerate() {
            let text = dat::font::decode_sjis(l);
            let text = if k == 0 && !prefix.is_empty() { format!("{prefix} : {text}") } else { text };
            self.print(&text, colour);
        }
    }

    /// Where an entity (or we) stands, by the server, and its direction byte (the event host's place).
    fn place_of(&self, id: u32) -> Option<([f32; 3], u8)> {
        if id == self.my_id() {
            return self.me.as_ref().map(|m| (m.pos.to_array(), m.dir));
        }
        self.actors.get(&id).map(|a| (a.target.to_array(), a.dir))
    }

    /// Starts an event the server asked for once the zone is here (ending at once one the zone's file has no script
    /// for), then runs the one going: its packets out, its lines into the log.
    fn run_event(&mut self, dt: f32) {
        self.pump_area();
        // A finished event whose scene swap home is still loading keeps the screen (no HUD, no input) until it is in.
        if self.event_ending {
            if self.area_loading.is_some() {
                self.stage.step(&self.index, dt * 60.0);
                return;
            }
            self.event_ending = false;
            self.event = None;
        }
        if self.event.is_none()
            && self.zone.is_some()
            && let Some(s) = self.event_pending.take()
        {
            let zone = self.zone.as_ref().map_or(s.zone, |z| z.id);
            let files = self.files_for(event::file_zone(&s, zone));
            if !self.event_actors_ready(&files, &s, dt) {
                self.event_pending = Some(s);
                return;
            }
            self.event_wait = None;
            let mut stage = std::mem::take(&mut self.stage);
            // Speakers not spawned near us (a house's owner behind its door): the zone's NPC list, as client/event.rs.
            let names = |id: u32| {
                self.actors
                    .get(&id)
                    .map(|a| self.shown_name(a).to_string())
                    .filter(|n| !n.is_empty())
                    .or_else(|| self.npc_names.get(&id).cloned())
            };
            let place = |id: u32| self.place_of(id);
            let who = event::Who {
                me: self.my_id(),
                my_name: &self.my_name,
                female: matches!(self.my_race, 2 | 4 | 6 | 7),
                name: &names,
                place: &place,
                index: &self.index,
            };
            let names = self.names.clone().map(|n| n as Arc<dyn dat::names::NameSource>);
            let t = Instant::now();
            let started = Event::start(&files, s.clone(), zone, self.event_mem.clone(), names, &who, &mut stage);
            self.stage = stage;
            log::info!("event {:#x}: started in {:.1} ms", s.event, t.elapsed().as_secs_f64() * 1000.0);
            match started {
                Some(e) => {
                    log::info!("event {:#x} running", s.event);
                    // FUN_100bb300 -> FUN_1008cda0: a bound actor the server hides starts the event hidden; model
                    // colours back to opaque.
                    self.stage.hidden.clear();
                    self.stage.alpha.clear();
                    self.stage.fades.clear();
                    let my_id = self.my_id();
                    for id in e.bound(my_id) {
                        let hid = if id == my_id {
                            self.my_plate.hide
                        } else {
                            self.actors.get(&id).is_some_and(|a| a.server_hidden)
                        };
                        if hid {
                            self.stage.hidden.insert(id);
                        }
                    }
                    if !self.stage.hidden.is_empty() {
                        log::info!("event {:#x}: {} bound actors start hidden", s.event, self.stage.hidden.len());
                    }
                    // The event takes the screen and the buttons: open menus close.
                    self.actmenu = None;
                    self.menu = None;
                    self.event = Some(e);
                }
                None => {
                    let _ = self.net.commands.send(NetCommand::EventEnd {
                        target: s.target,
                        index: s.index,
                        option: 0,
                        zone: s.zone,
                        event: s.event,
                        mode: 0,
                    });
                }
            }
        }
        let Some(mut e) = self.event.take() else {
            // Scheduler tasks outlive their event (a script's last `fdi2` fade-in starts just before its end).
            self.stage.step(&self.index, dt * 60.0);
            return;
        };
        let mut stage = std::mem::take(&mut self.stage);
        let (sends, lines, done) = {
            // Speakers not spawned near us (a house's owner behind its door): the zone's NPC list, as client/event.rs.
            let names = |id: u32| {
                self.actors
                    .get(&id)
                    .map(|a| self.shown_name(a).to_string())
                    .filter(|n| !n.is_empty())
                    .or_else(|| self.npc_names.get(&id).cloned())
            };
            let place = |id: u32| self.place_of(id);
            let who = event::Who {
                me: self.my_id(),
                my_name: &self.my_name,
                female: matches!(self.my_race, 2 | 4 | 6 | 7),
                name: &names,
                place: &place,
                index: &self.index,
            };
            e.tick(dt, &who, &mut stage)
        };
        self.stage = stage;
        if let Some(area) = self.stage.area_want.take() {
            self.switch_area(area);
        }
        for (s, id) in std::mem::take(&mut self.stage.sub_asks) {
            if s == 2 {
                let _ = self.net.commands.send(NetCommand::SubMap { state: 2, id: id as u16 });
            } else if let Some(z) = self.zone.as_mut() {
                z.sub_asked = Some(id);
            }
        }
        self.event_motions();
        self.event_weather();
        for c in sends {
            let _ = self.net.commands.send(c);
        }
        let colour = self.battle.as_ref().map_or([0x80; 4], |bt| bt.colour_in(0x96, &self.cfg));
        for l in lines {
            self.print(&l, colour);
        }
        if done {
            log::info!("event {:#x} done", e.start.event);
            self.event_mem = e.memory();
            // The bound actors go back to the server's places; the scheduler tasks (a fade running on) stay.
            self.stage.poses.clear();
            self.stage.snap.clear();
            self.stage.buffs_hidden = false;
            // FUN_100ac9c0: event motions and their files go, the clock runs again; op 0x77's weather without its
            // 0x78 goes with the event (client/event.rs finish).
            self.stage.motions.clear();
            self.stage.motion_busy.clear();
            self.event_sets.clear();
            // Their motion sets are freed with them (an event's files are rarely wanted again soon).
            let before = self.sets.len();
            self.sets.retain(|k, _| !k.starts_with("evt:"));
            if self.sets.len() < before {
                log::info!("event motion sets freed: {}; {}", before - self.sets.len(), super::heap_line());
            }
            let me = self.me.as_mut().map(|m| &mut m.anim);
            for a in self.actors.values_mut().map(|a| &mut a.anim).chain(me) {
                a.end_event(true);
            }
            self.stage.clock = None;
            self.stage.hidden.clear();
            self.stage.alpha.clear();
            self.stage.fades.clear();
            if self.stage.weather.take().is_some() {
                self.effects.set_weather(dat::weather::weather_tag(self.shown_weather()), 0.0);
            }
            if let Some(me) = self.me.as_mut() {
                me.staged = None;
            }
            // An area still up at the end (no op 0x35): the zone's own scene back.
            if let Some(z) = self.zone.as_ref().filter(|z| z.home.is_some()) {
                let id = z.id;
                self.switch_area(id);
            }
            if self.area_loading.is_some() {
                self.event = Some(e);
                self.event_ending = true;
            }
        } else {
            self.event = Some(e);
        }
    }

    /// The event's motion ops on their actors (Stage.motions / idles / motion_stops), then which actors still play or
    /// wait for one (Stage.motion_busy: op 0x53). A motion waits for its actor's model and motion files, at most
    /// EVENT_MOTION_WAIT.
    fn event_motions(&mut self) {
        let mut wait = Vec::new();
        for m in std::mem::take(&mut self.stage.motions) {
            if self.start_event_motion(&m) {
                continue;
            }
            if m.since.elapsed() < EVENT_MOTION_WAIT {
                wait.push(m);
            } else {
                log::warn!("event motion {:#x} {:?}: its model or files never came; skipped", m.id, m.name);
            }
        }
        self.stage.motions = wait;
        for (id, name) in std::mem::take(&mut self.stage.idles) {
            if let Some(a) = self.anim_of(id) {
                a.end_event(false);
                a.idle = Some(event_name(&name));
            }
        }
        for id in std::mem::take(&mut self.stage.motion_stops) {
            if let Some(a) = self.anim_of(id) {
                a.end_event(false);
            }
            self.event_sets.remove(&id);
        }
        let mut busy: HashMap<u32, String> = self.stage.motions.iter().map(|m| (m.id, m.name.clone())).collect();
        let me = self.me.as_ref().map(|m| (m.id, &m.anim));
        for (id, a) in self.actors.iter().map(|(id, a)| (*id, &a.anim)).chain(me) {
            if let Some(n) = a.event.as_ref().filter(|_| a.event_busy()) {
                busy.insert(id, n.clone());
            }
        }
        self.stage.motion_busy = busy;
    }

    /// One event motion op: true once it is done with (played, only loaded, or impossible), false to try again.
    fn start_event_motion(&mut self, m: &super::cutscene::EvMotion) -> bool {
        let my_id = self.my_id();
        let look = if m.id == my_id {
            self.me.as_ref().map(|x| x.look.clone())
        } else {
            self.actors.get(&m.id).map(|a| a.look.clone())
        };
        let Some(look) = look else { return true };
        // A door: the zone file's scheduler of that name on it (client/event.rs: `open` / `clos` swing it, its state
        // and box left as they were).
        if m.op == 0x2c
            && !m.name.is_empty()
            && let Some(door) = self.actors.get(&m.id).filter(|a| a.door_state.is_some()).map(|a| a.door)
        {
            let now = self.ticks();
            if let Some(z) = &self.zone
                && !self.swings.play(&z.scripts, door, &m.name, now)
            {
                log::info!("event motion: door {door:#x} has no {:?} scheduler", m.name);
            }
            return true;
        }
        let Some(model) = self.model(&look) else { return false };
        // client/event.rs motion_files: 0x5b's bank-0 file for an NPC, 0x66's bank-1 files (and skirt) for a PC look.
        let files = match m.op {
            0x5b if m.id >> 24 != 0 => vec![dat::motionfile::bank0_file(m.file)],
            0x66 => model.ch.pc.as_ref().map_or(Vec::new(), |p| dat::motionfile::bank1_files(m.file, p.skirt)),
            _ => Vec::new(),
        };
        let key = if files.is_empty() {
            self.event_sets.get(&m.id).cloned()
        } else {
            let key = format!("evt:{files:?}");
            match self.sets.get(&key) {
                Some(SetSlot::Loading) => return false,
                Some(_) => {}
                None => {
                    self.sets.insert(key.clone(), SetSlot::Loading);
                    let _ = self.loader.tx.send((key, Job::Motions(files)));
                    return false;
                }
            }
            self.event_sets.insert(m.id, key.clone());
            Some(key)
        };
        let set = match key.and_then(|k| self.sets.get(&k)) {
            Some(SetSlot::Ready(s)) => Some(s.clone()),
            _ => None,
        };
        if m.name.is_empty() {
            return true;
        }
        let Some(a) = self.anim_of(m.id) else { return true };
        let n = a.play_event(&model, set.as_deref(), &m.name);
        if n > 0
            && let Ok(f) = <[u8; 4]>::try_from(m.name.as_bytes())
        {
            // Its sounds and particles through the effects (their motions are ours).
            a.fx.push(f);
        }
        log::info!(
            "event motion {:#x}: {:?} plays {n} motion(s){}",
            m.id,
            m.name,
            if set.is_some() { " (event files)" } else { "" }
        );
        true
    }

    /// How an actor (or we) is drawn: 0 hidden, else its alpha (1 opaque). A bound actor follows its event's
    /// script (ops 0x22 / 0x4e / 0x90, op 0x6c's fade); others the server's hide bits (client/event.rs HideRule).
    fn actor_alpha(&self, id: u32) -> f32 {
        let shown = self.shown_alpha(id);
        let bound = self.event.is_some() && self.stage.poses.contains_key(&id);
        match self.colour_alpha.get(&id) {
            Some(a) if !bound => shown * (a / 128.0).clamp(0.0, 1.0),
            _ => shown,
        }
    }

    /// [`World::actor_alpha`] without the model colour of actors outside events: the server's or an event's hide,
    /// and an event's fades.
    fn shown_alpha(&self, id: u32) -> f32 {
        let bound = self.event.is_some() && self.stage.poses.contains_key(&id);
        let hidden = if bound {
            self.stage.hidden.contains(&id)
        } else if self.me.as_ref().is_some_and(|m| m.id == id) {
            self.my_plate.hide && self.event.is_none()
        } else {
            self.actors.get(&id).is_some_and(|a| a.server_hidden)
        };
        if hidden {
            0.0
        } else if bound {
            self.stage.alpha.get(&id).map_or(1.0, |a| (a / 128.0).clamp(0.0, 1.0))
        } else {
            1.0
        }
    }

    /// An actor's (or our) motion state.
    fn anim_of(&mut self, id: u32) -> Option<&mut Anim> {
        if self.me.as_ref().is_some_and(|m| m.id == id) {
            return self.me.as_mut().map(|m| &mut m.anim);
        }
        self.actors.get_mut(&id).map(|a| &mut a.anim)
    }

    /// The event's clock and weather ops (client/event.rs 0x77 / 0x78 / 0xae 0, scheduler 0x7c / 0x7d) on the
    /// weather and its effects.
    fn event_weather(&mut self) {
        if std::mem::take(&mut self.stage.weather_set)
            && let Some(wt) = self.stage.weather
        {
            log::info!("event weather {wt} held (op 0x77)");
            self.effects.set_weather(dat::weather::weather_tag(wt), 0.0);
        }
        if std::mem::take(&mut self.stage.weather_back) {
            let wt = self.weather;
            let off = self.weather_chain.last().is_some_and(|c| c.0 != wt);
            if off {
                self.weather_chain = vec![(wt, Instant::now(), 0.0)];
            }
            if self.stage.weather.take().is_some() || off {
                self.effects.set_weather(dat::weather::weather_tag(self.shown_weather()), 0.0);
            }
        }
        for (wt, secs) in std::mem::take(&mut self.stage.weather_blends) {
            log::info!("event weather {wt} over {secs:.1} s");
            if self.weather_chain.last().is_none_or(|c| c.0 != wt) {
                if secs <= 0.0 {
                    self.weather_chain.clear();
                }
                self.weather_chain.push((wt, Instant::now(), secs));
            }
            self.effects.set_weather(dat::weather::weather_tag(wt), secs);
        }
    }

    /// client/event.rs actors_ready (FUN_100ad460): every actor bound to the event must be here with its model
    /// settled before it starts. Each missing one is asked for with c2s 0x016 (all at once, as the desktop: one at a
    /// time froze the San d'Oria opening for 12 s), again after 120 ticks. Ours: after 15 s it starts without them.
    fn event_actors_ready(&mut self, files: &event::Files, s: &EventStart, dt: f32) -> bool {
        const ASK_AGAIN: f32 = 120.0;
        let (me, my_index) = (self.my_id(), (self.my_id() & 0x3ff) as u16);
        let (since, asked, timer) = self.event_wait.get_or_insert_with(|| (Instant::now(), HashSet::new(), ASK_AGAIN));
        let mut missing = 0;
        let mut loading = 0;
        let mut ask = Vec::new();
        for b in files.blocks.iter().filter(|b| event::bound_block(b, s.event)) {
            let (id, index) = match b.actor {
                0x7fff_ffc0 | crate::event_vm::PLAYER => (me, my_index),
                0x7fff_ffc1..=0x7fff_fff5 => continue,
                a => (a, (a & 0x3ff) as u16),
            };
            if id == me {
                continue;
            }
            match self.actors.get(&id) {
                None => {
                    missing += 1;
                    if asked.insert(index) {
                        ask.push(index);
                    }
                }
                Some(a) => {
                    if a.look.as_ref().is_some_and(|k| matches!(self.models.get(k), Some(Slot::Loading))) {
                        loading += 1;
                    }
                }
            }
        }
        if !ask.is_empty() {
            log::info!(
                "event {:#x}: asking for {} actors after {:.2} s",
                s.event,
                ask.len(),
                since.elapsed().as_secs_f32()
            );
            for index in ask {
                let _ = self.net.commands.send(NetCommand::CharReq(index));
            }
            *timer = ASK_AGAIN;
        }
        if missing + loading == 0 {
            if since.elapsed().as_secs_f32() > 0.05 {
                log::info!("event {:#x}: its actors are in after {:.2} s", s.event, since.elapsed().as_secs_f32());
            }
            return true;
        }
        *timer -= dt * 60.0;
        if *timer < 0.0 {
            asked.clear();
            *timer = ASK_AGAIN;
        }
        if since.elapsed().as_secs_f32() > 15.0 {
            log::warn!("event {:#x}: starting without {missing} actors ({loading} models loading) after 15 s", s.event);
            return true;
        }
        false
    }

    /// What can be targeted now, nearest first: a character with a name plate (not an object, not
    /// untargetable), within TARGET_FAR of us, on the screen and not behind the zone's walls.
    fn candidates(&self, vp: &Mat4, eye: Vec3) -> Vec<u32> {
        let Some(me) = &self.me else { return Vec::new() };
        let zone = self.zone.as_ref();
        let mut v: Vec<(f32, u32)> = self
            .actors
            .iter()
            .filter_map(|(&id, a)| {
                // Doors have no model (and a hidden name), but are targets: the desktop's candidate test has no name
                // test, only the plate does.
                let door = a.door != 0;
                let m = self.model(&a.look);
                if a.untargetable || a.target_off || self.actor_alpha(id) <= 0.0 {
                    return None;
                }
                if !door {
                    let m = m.as_ref()?;
                    // Objects and stub models (a home point: model 51, both) are targets too, as on the desktop
                    // (target.rs candidate): they only have no plate or gauge.
                    if a.name.is_empty() || a.name.starts_with('_') {
                        return None;
                    }
                }
                let d = (a.drawn - me.drawn).length();
                let mid = match &m {
                    Some(m) if !door => a.drawn.lerp(head_of(m, a.drawn, a.motion.graph_size), 0.5),
                    _ => a.drawn + Vec3::new(0.0, -1.0, 0.0),
                };
                // A door's own box is in the way of its middle: allow for it.
                let slack = if door { 2.0 } else { 0.5 };
                if d > TARGET_FAR
                    || to_screen(vp, mid, 1.0).is_none()
                    || zone.and_then(|z| z.ground.cam_ray(eye, mid)).is_some_and(|hit| (hit - mid).length() > slack)
                {
                    return None;
                }
                Some((d, id))
            })
            .collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v.into_iter().map(|(_, id)| id).collect()
    }

    /// The next (`step` 1) or previous (-1) target from the current one; the nearest when there is none.
    fn cycle_target(&mut self, vp: &Mat4, eye: Vec3, step: isize) {
        let c = self.candidates(vp, eye);
        if c.is_empty() {
            return;
        }
        let next = match self.target.and_then(|t| c.iter().position(|&x| x == t)) {
            Some(i) => c[(i as isize + step).rem_euclid(c.len() as isize) as usize],
            None => c[0],
        };
        self.set_target(Some(next));
    }

    /// A target key (vita/keyboard.rs TargetKey; client/mod.rs's F-keys): ourselves, a party slot, or the nearest
    /// candidate in view of a kind (candidates are nearest first).
    fn target_key(&mut self, k: super::keyboard::TargetKey, vp: &Mat4, eye: Vec3) {
        use super::keyboard::TargetKey as T;
        let id = match k {
            T::Me => Some(self.my_id()),
            T::Slot(s) => self.party.party().nth(s).map(|m| m.id),
            kind => self.candidates(vp, eye).into_iter().find(|id| {
                self.actors.get(id).is_some_and(|a| match kind {
                    T::Enemy => a.mob && a.hpp > 0,
                    T::Player => a.kind == EntityKind::Player,
                    _ => a.kind != EntityKind::Player,
                })
            }),
        };
        if id.is_some() {
            self.set_target(id);
        }
    }

    /// A scripted run's `target <name>`: the nearest actor of that name, whatever the view; "none" clears.
    fn target_named(&mut self, name: &str) {
        let me = self.me.as_ref().map_or(Vec3::ZERO, |m| m.drawn);
        let id = self
            .actors
            .iter()
            .filter(|(_, a)| a.name.eq_ignore_ascii_case(name))
            .min_by(|a, b| (a.1.drawn - me).length().total_cmp(&(b.1.drawn - me).length()))
            .map(|(&id, _)| id);
        if id.is_none() && !name.eq_ignore_ascii_case("none") {
            log::warn!("autotest: no actor named {name:?}");
        }
        self.set_target(id);
    }

    /// The target, and the server's cursor target (c2s 0x015's ActIndex).
    fn set_target(&mut self, id: Option<u32>) {
        if self.target == id {
            return;
        }
        self.target = id;
        let index = id.and_then(|id| self.actors.get(&id)).map_or(0, |a| a.index);
        if let Some(a) = id.and_then(|id| self.actors.get(&id)) {
            log::info!(
                "target: {} ({:#x}, index {:#x}, hp {}%{})",
                a.name,
                id.unwrap_or(0),
                a.index,
                a.hpp,
                if a.door != 0 { format!(", door {:#x}", a.door) } else { String::new() }
            );
        } else {
            log::info!("target: none");
        }
        if let Ok(mut me) = self.net.me.lock() {
            me.target = index;
        }
    }

    /// /check on the target: a monster or a player (combat.rs check); the answer is a battle message.
    fn check(&mut self) {
        let Some(id) = self.target else { return };
        let Some(a) = self.actors.get(&id) else { return };
        if a.kind == EntityKind::Player || a.mob {
            log::info!("check: {}", a.name);
            let _ = self.net.commands.send(NetCommand::Check { target: id, index: a.index, kind: 0 });
        }
    }

    /// A name's colour: players white, NPCs green, monsters yellow unclaimed, red claimed by us, purple by others,
    /// grey once dead (client/mod.rs name_colour: status 2 / 3 -> ncol 9) or at 0 HP until they despawn (user).
    fn name_colour(&self, a: &Actor) -> [u8; 4] {
        if a.mob && (a.hpp == 0 || matches!(a.motion.status, 2 | 3)) {
            return self.dead_plate;
        }
        match a.kind {
            EntityKind::Player => WHITE,
            EntityKind::Npc if a.mob => match a.claim {
                0 => [255, 255, 140, 255],
                c if c == self.my_id() => [255, 110, 110, 255],
                _ => [210, 140, 255, 255],
            },
            EntityKind::Npc => NPC_GREEN,
        }
    }

    /// Ours, from 0x00A / 0x037 and our 0x067 (client/mod.rs self_plate).
    fn self_plate(&self) -> crate::client::plate::Plate {
        let p = &self.my_plate;
        crate::client::plate::Plate {
            pc: true,
            npc: false,
            marks: p.marks,
            extra: p.extra,
            monstrosity: p.monstrosity,
            sync: self.my_sync,
            mon_stat: 0,
        }
    }

    fn my_id(&self) -> u32 {
        self.me.as_ref().map_or(0, |m| m.id)
    }

    /// An actor as the message text sees it (combat.rs who).
    /// Zone `fz`'s event files: the zone-in's read (waited for if it is still running), else read now.
    fn files_for(&mut self, fz: u16) -> Arc<event::Files> {
        if let Some(f) = self.event_files.get(&fz) {
            return f.clone();
        }
        let t = Instant::now();
        let (files, how) = match self.event_prefetch.take() {
            Some((z, rx)) if z == fz => match rx.recv() {
                Ok(f) => (f, "read at zone-in"),
                Err(_) => (event::Files::load(&self.index, fz), "read now (the zone-in's read failed)"),
            },
            other => {
                self.event_prefetch = other;
                (event::Files::load(&self.index, fz), "read now")
            }
        };
        log::info!("event files of zone {fz}: {how}, {:.1} ms waited", t.elapsed().as_secs_f64() * 1000.0);
        let files = Arc::new(files);
        self.event_files.insert(fz, files.clone());
        files
    }

    fn who(&self, id: u32) -> Option<Who> {
        if id != 0 && id == self.my_id() {
            return Some(Who {
                name: self.my_name.clone(),
                pc: true,
                female: matches!(self.my_race, 2 | 4 | 6 | 7),
                ..Default::default()
            });
        }
        self.actors.get(&id).map(|a| Who {
            name: a.name.clone(),
            pc: id < 0x0100_0000,
            named: a.named,
            plural: a.plural,
            female: a.female,
            ..Default::default()
        })
    }

    fn ctx(&self) -> Ctx {
        Ctx { me: self.my_name.clone(), names: self.names.clone().map(battle::Tables), ..Default::default() }
    }

    /// combat.rs relation without a party: us, else others; an actor not here counts as others.
    fn relation(&self, actor: u32, target: u32) -> Relation {
        let me = self.my_id();
        let present = |id: u32| id == me || self.actors.contains_key(&id);
        if !present(actor) || !present(target) {
            Relation::Other
        } else if target == me {
            Relation::TargetIsMe
        } else if actor == me {
            Relation::CasterIsMe
        } else {
            Relation::Other
        }
    }

    /// combat.rs filter_relation without a party or pet: [1] target us, [0] caster us, [6] / [7] a monster we
    /// claimed, [8] / [9] a player, [10] otherwise or an actor not here.
    fn filter_relation(&self, actor: u32, target: u32) -> usize {
        let me = self.my_id();
        let present = |id: u32| id == me || self.actors.contains_key(&id);
        let ours = |id: u32| self.actors.get(&id).is_some_and(|a| a.mob && a.claim != 0 && a.claim == me);
        let pc = |id: u32| id < 0x0100_0000;
        if !present(actor) || !present(target) {
            10
        } else if target == me {
            1
        } else if actor == me {
            0
        } else if ours(actor) {
            6
        } else if ours(target) {
            7
        } else if pc(actor) {
            8
        } else if pc(target) {
            9
        } else {
            10
        }
    }

    /// A line into the chat log (and the run's log), its colour BGRA on the font's scale.
    fn print(&mut self, text: &str, bgra: [u8; 4]) {
        log::info!("chat: {}", dat::font::strip_codes(text));
        if self.script.is_some() && self.script_chat.len() < 256 {
            self.script_chat.push(dat::font::strip_codes(text).to_string());
        }
        let width = render::W as f32 - 230.0 - 8.0 - 16.0 - 12.0;
        self.log.push(self.hud.as_ref(), text, bgra, width);
    }

    /// File 7031's message `id`, coloured by its own mode code (s2c 0x053 / 0x009).
    fn print_system(&mut self, id: u16, ctx: &Ctx) {
        let Some(bt) = &self.battle else { return };
        log::info!("system message {id}");
        let Some(line) = bt.system(id, ctx) else {
            log::info!("system message {id} has no text");
            return;
        };
        let colour = bt.colour_in(line.mode.unwrap_or(0), &self.cfg);
        for l in line.lines.into_iter().filter(|l| !l.is_empty()) {
            self.print(&l, colour);
        }
    }

    /// s2c 0x017 (client/mod.rs's chat handler, less the block list, filters and GM prompt window).
    fn on_chat(&mut self, kind: u8, attr: u8, data: u16, from: &str, text: &str) {
        if kind == 0x0c {
            return;
        }
        let zone = if kind == 0x1a { self.area(data) } else { String::new() };
        let Some((line, mode)) = crate::client::chatline::chat_line(kind, attr, data, from, text, &zone, false) else {
            return;
        };
        let (line, colour) = match &self.battle {
            Some(bt) => (
                bt.phrases.as_ref().map_or_else(|| line.clone(), |d| d.expand(&line, None)),
                bt.colour_in(mode, &self.cfg),
            ),
            None => (line, [0x80; 4]),
        };
        self.chat_call(&line, mode);
        self.print(&line, colour);
    }

    /// FUN_10127990 (client/mod.rs call_sound): a party line (log modes 5 / 0x0d) with a call tag outside quotes
    /// plays that tag's sound (the first that matches), one call at a time (FUN_100380f0's task: 120 ticks).
    fn chat_call(&mut self, line: &str, mode: u8) {
        // A received tell's tone (client/mod.rs call_sound: SeSep "0040", config 0x47; no rumble).
        if mode == 0x0c {
            if self.tell_sound {
                log::info!("tell: notification sound");
                self.play_call(40);
            }
            return;
        }
        if !matches!(mode, 5 | 0x0d) || self.call_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        let Some(bt) = self.battle.as_ref() else { return };
        let b = line.as_bytes();
        let mut i = 0;
        while let Some(open) = b[i..].iter().position(|&c| c == b'<').map(|p| p + i) {
            let Some(close) = b[open..].iter().position(|&c| c == b'>').map(|p| p + open) else { break };
            let quoted = open > 0 && b[open - 1] == b'"' && b.get(close + 1) == Some(&b'"');
            if !quoted && let Some(&(_, n, _)) = bt.calls.iter().find(|(t, ..)| line[open..].starts_with(t.as_str())) {
                log::info!("chat call: sound {n}");
                self.play_call(n);
                return;
            }
            i = open + 1;
        }
    }

    /// A call's sound (Audio::play_call: the call level, not the interface sounds').
    fn play_call(&mut self, n: u32) {
        self.call_at = Some(Instant::now());
        if let Some(a) = self.audio.as_mut() {
            a.play_call(n);
        }
    }

    /// The test measurement's done signal: `<call14>`'s sound, here only (nothing sent).
    fn ready_call(&mut self) {
        let n = self.battle.as_ref().and_then(|bt| bt.calls.iter().find(|(t, ..)| t == "<call14>").map(|c| c.1));
        if let Some(n) = n {
            self.play_call(n);
        }
    }

    /// 0x029 / 0x02D, printed at once (combat.rs print / render, without the queue, filters and effects).
    fn on_battle(&mut self, m: &BattleMessage) {
        self.print_battle(m.message, m.actor, m.target, [m.data[0], m.data[1], 0, 0, 0], None);
    }

    /// 0x028, an action's results (combat.rs one_action / record_messages): each record's message, then its added
    /// effect's and reaction's, printed at once. The desktop holds a melee line until the swing lands and lets the
    /// effect files print the rest; the Vita runs no effects yet.
    fn on_action(&mut self, a: &crate::net::action::Action) {
        let t = Instant::now();
        self.act_ms.clear();
        self.on_action_steps(a, t);
        let ms = t.elapsed().as_secs_f32() * 1000.0;
        if ms >= 50.0 {
            let steps: Vec<String> = self.act_ms.iter().map(|(n, ms)| format!("{n} {ms:.1}")).collect();
            log::info!(
                "slow action: category {} from {:#x}, {ms:.1} ms (cumulative: {})",
                a.category,
                a.actor,
                steps.join(", ")
            );
        }
    }

    fn act_step(&mut self, name: &'static str, t: Instant) {
        self.act_ms.push((name, t.elapsed().as_secs_f32() * 1000.0));
    }

    fn on_action_steps(&mut self, a: &crate::net::action::Action, t0: Instant) {
        let records = a.records();
        log::info!("action: category {} from {:#x}, {} records", a.category, a.actor, records.len());
        self.track_cast(a);
        self.act_step("cast state", t0);
        self.action_motion(a, false);
        self.act_step("motions", t0);
        let mut hits = std::collections::VecDeque::new();
        for &(target, r) in &records {
            if r.scale >> 2 != 0 {
                self.knock(a.actor, target, r.scale >> 2);
            }
            let mut lines = Vec::new();
            // FUN_1009e090: a record's line needs its caster and target here still.
            if self.who(a.actor).is_none() || self.who(target).is_none() {
                hits.push_back(Hit { record: (r.kind, r.animation), lines, target, miss: r.miss, scale: r.scale });
                continue;
            }
            let work = [
                a.arg as i32,
                r.value as i32,
                r.proc.as_ref().map_or(0, |p| p.value as i32),
                r.react.as_ref().map_or(0, |p| p.value as i32),
                r.bit as i32,
            ];
            let ids = [Some(r.message), r.proc.as_ref().map(|p| p.message), r.react.as_ref().map(|p| p.message)];
            for (which, id) in ids.into_iter().enumerate() {
                let Some(id) = id.filter(|&id| id != 0) else { continue };
                lines.push((id, a.actor, target, work, Some(which as u8)));
            }
            hits.push_back(Hit { record: (r.kind, r.animation), lines, target, miss: r.miss, scale: r.scale });
        }
        if a.category != crate::net::action::category::BASIC_ATTACK {
            // A file's action prints from its effect (retail: the lines and numbers as its hit plays out).
            if crate::net::action::category::by_file(a.category) {
                self.fx_unprinted.push((
                    Instant::now() + FX_PRINT_WAIT,
                    a.clone(),
                    false,
                    vec![false; a.records().len()],
                ));
            } else {
                for (id, actor, target, work, which) in hits.into_iter().flat_map(|h| h.lines) {
                    self.print_battle(id, actor, target, work, which);
                }
            }
            self.act_step("lines", t0);
            // The action's schedulers in the effects (fx/tasks.rs on_action): its sounds and particles.
            self.effects.on_action(a, None);
            self.act_step("effects", t0);
            return;
        }
        if a.actor == self.my_id() {
            self.battle_target = records.first().map(|r| r.0);
        }
        // A new round prints what is left of the last one at once (combat.rs on_action).
        if let Some((_, rest)) = self.rounds.remove(&a.actor) {
            for (id, actor, target, work, which) in rest.into_iter().flat_map(|h| h.lines) {
                self.print_battle(id, actor, target, work, which);
            }
        }
        // A melee round: a swing per hit, each after the last ends, its lines at its hit (combat.rs one_action).
        let mut swing = None;
        if let Some(first) = hits.pop_front() {
            let len = self.play_hit(a.actor, first);
            if len > 0 {
                swing = self.last_swing(a.actor);
            }
            if !hits.is_empty() {
                self.rounds.insert(a.actor, (Instant::now() + ticks(len), hits));
            }
        }
        self.act_step("swings", t0);
        // The round's schedulers in the effects with the swing picked (op 0x24): its sounds and particles.
        self.effects.on_action(a, swing);
        self.act_step("effects", t0);
    }

    /// The swing scheduler an actor last started (Anim::swing).
    fn last_swing(&self, id: u32) -> Option<String> {
        let anim = if id == self.my_id() { &self.me.as_ref()?.anim } else { &self.actors.get(&id)?.anim };
        Some(anim.last_swing.clone()).filter(|s| !s.is_empty())
    }

    /// combat.rs one_action / magic.rs: our cast starts (category 8 "ca": the cast bar for the spell in the result's
    /// value; anything else there interrupts), finishes (category 4: the spell's recast, the header's info seconds or
    /// the record's x 15 ticks).
    fn track_cast(&mut self, a: &crate::net::action::Action) {
        if a.actor != self.my_id() {
            return;
        }
        let value = a.targets.first().and_then(|t| t.results.first()).map_or(0, |r| r.value as u16);
        match a.category {
            8 if a.arg & 0xffff == 0x6163 => {
                let secs = self.acts.as_ref().and_then(|x| x.spell(value)).map_or(0.0, |r| r.cast as f32 / 3.0);
                if secs > 0.0 {
                    self.cast_bar = Some((Instant::now(), secs, value));
                }
            }
            8 => self.cast_bar = None,
            4 => {
                self.cast_bar = None;
                let spell = a.arg as u16;
                if let Some(r) = self.acts.as_ref().and_then(|x| x.spell(spell)) {
                    let secs = if a.info == 0 { r.recast as f32 * 15.0 / 60.0 } else { a.info as f32 };
                    self.spell_recast.insert(spell, Instant::now() + Duration::from_secs_f32(secs));
                }
            }
            _ => {}
        }
    }

    /// One hit of a round: its swing, its lines held to the hit (printed now without a swing); the swing's ticks.
    fn play_hit(&mut self, actor: u32, hit: Hit) -> u32 {
        match self.start_swing(actor, Some(hit.record)) {
            Some((at, len)) => {
                self.held_lines.push((Instant::now() + ticks(at + 4), hit.lines));
                self.reacts.push((Instant::now() + ticks(at), actor, hit.target, hit.miss, hit.scale));
                len
            }
            None => {
                for (id, actor, target, work, which) in hit.lines {
                    self.print_battle(id, actor, target, work, which);
                }
                self.react(actor, hit.target, hit.miss, hit.scale);
                0
            }
        }
    }

    /// The actor's own motions for an action (fx on_action without the effects): a start (categories 7..0xa, 0xc)
    /// runs its cmd_arg scheduler (`ca??` a cast: its pose held until the finish); a finish (3..6, 0xb, 0xd..0xf)
    /// or any other start ends a held cast pose. The finishes' effect files play no motions on the caster (magic
    /// files checked: particles and op 0x03 `mdam`, the targets' reactions).
    /// `replay`: a finish that waited for its file (World::pump_fx_plans): its cast pose was ended already.
    fn action_motion(&mut self, a: &crate::net::action::Action, replay: bool) {
        let start = matches!(a.category, 7..=0xa | 0xc);
        let finish = matches!(a.category, 3..=6 | 0xb | 0xd..=0xf);
        if !start && !finish {
            return;
        }
        let look = if a.actor == self.my_id() {
            self.me.as_ref().and_then(|m| m.look.clone())
        } else {
            self.actors.get(&a.actor).and_then(|x| x.look.clone())
        };
        let Some(m) = self.model(&look) else { return };
        let set = self.battle_set(&look);
        let anim = if a.actor == self.my_id() {
            let Some(me) = self.me.as_mut() else { return };
            &mut me.anim
        } else {
            let Some(x) = self.actors.get_mut(&a.actor) else { return };
            &mut x.anim
        };
        if !replay && anim.end_cast() {
            log::info!("cast pose on {:#x} ends (category {})", a.actor, a.category);
        }
        // A finish (a spell's release, a TP move): its effect file's motions on the caster (fx on_action: file
        // base + animation, "main"), with the caster's own schedulers it calls (op 0x3c); the cast pose ended above.
        if finish {
            let anim = a.targets.first().and_then(|t| t.results.first()).map_or(0, |r| r.animation as u32);
            // A weapon skill, dance or rune on a PC skeleton: retail's per-race file (fx skill_files, FUN_100d25e0),
            // with the skirt's when the look has one; the generic 0xd48 file is a monster's (console run 075: Hexa
            // Strike from it called `shbl`, a Blue Magic release, on our character).
            let race = m.ch.pc.as_ref().map(|pc| (pc.race, pc.skirt));
            let skill = match (a.category, race) {
                (3 | 0xe | 0xf, Some((race, skirt))) => {
                    crate::fx::skill_files(a.category, anim.min(0xffff) as u16, race, skirt)
                }
                _ => None,
            };
            let (file, skirt_file) = match skill {
                Some(f) => f,
                None => match effect_file(a.category, anim) {
                    Some(f) => (f, None),
                    None => return,
                },
            };
            // Its files' plans come from the fx-plans thread; until they have, the finish waits (pump_fx_plans).
            let need: Vec<u32> =
                [Some(file), skirt_file].into_iter().flatten().filter(|f| !self.fx_plans.contains_key(f)).collect();
            if !need.is_empty() {
                for f in need {
                    if self.fx_plan_asked.insert(f) {
                        let _ = self.fx_plan_jobs.0.send(f);
                    }
                }
                if !replay {
                    self.fx_waiting.push((Instant::now(), a.clone()));
                }
                return;
            }
            let Some(mut plan) = self.fx_plans[&file].clone() else { return };
            if let Some(sf) = skirt_file {
                // Both files' chunks, as one list kept for the run (beside each file's own).
                let key = file | 0x8000_0000;
                if !self.fx_anims.contains_key(&key) {
                    let extra = self.fx_plans[&sf].as_ref().map_or(&[][..], |p| p.fx);
                    let v: Vec<Animation> = plan.fx.iter().chain(extra).cloned().collect();
                    self.fx_anims.insert(key, Box::leak(v.into_boxed_slice()));
                }
                plan.fx = self.fx_anims[&key];
            }
            let mut motions = plan.motions;
            for (call, at) in &plan.calls {
                motions.extend(
                    sched_motions(&m, set.as_deref(), call)
                        .into_iter()
                        .map(|x| dat::sched::Motion { at: x.at + at, ..x }),
                );
            }
            motions.sort_by_key(|x| x.at);
            let names: Vec<&str> = motions.iter().map(|x| x.name.as_str()).collect();
            let calls: Vec<&str> = plan.calls.iter().map(|(c, _)| c.as_str()).collect();
            log::info!(
                "finish (category {}) file {file} (skirt file {skirt_file:?}) on {:#x}: calls {calls:?}, motions {names:?} ({} own chunks)",
                a.category,
                a.actor,
                plan.fx.len()
            );
            if motions.is_empty() {
                return;
            }
            let anim = if a.actor == self.my_id() {
                self.me.as_mut().map(|me| &mut me.anim)
            } else {
                self.actors.get_mut(&a.actor).map(|x| &mut x.anim)
            };
            if let Some(anim) = anim {
                anim.play_fx(&m, set.as_deref(), plan.fx, &motions);
            }
            return;
        }
        let anim = if a.actor == self.my_id() {
            let Some(me) = self.me.as_mut() else { return };
            &mut me.anim
        } else {
            let Some(x) = self.actors.get_mut(&a.actor) else { return };
            &mut x.anim
        };
        if start {
            let raw = a.arg.to_le_bytes();
            if !raw.iter().all(|b| b.is_ascii_alphanumeric()) {
                return;
            }
            let name = String::from_utf8_lossy(&raw).to_string();
            let n = anim.start_action(&m, set.as_deref(), &name);
            log::info!("action start {name:?} on {:#x}: {n} motion(s)", a.actor);
        }
    }

    /// Finishes' effect plans read on the fx-plans thread: kept, and the finishes waiting for them played (when
    /// they came within FX_WAIT_MAX: later, the motion would be out of step with its lines and sounds).
    /// Records the item-recs thread read, into the cache (a record the main thread read meanwhile stays).
    fn pump_item_recs(&mut self) {
        let mut recs = self.item_recs.borrow_mut();
        let mut got = 0;
        while let Ok((id, rec)) = self.item_jobs.1.try_recv() {
            recs.entry(id).or_insert_with(|| rec.map(Arc::new));
            got += 1;
        }
        if got > 0 && recs.len() >= self.item_asked.len() {
            log::info!("item records read ahead: {} cached", recs.len());
        }
    }

    fn pump_fx_plans(&mut self) {
        while let Ok((file, plan, ms)) = self.fx_plan_jobs.1.try_recv() {
            log::info!("effect file {file} read for its motions in {ms:.1} ms (off the main thread)");
            self.fx_plans.insert(file, plan);
        }
        if self.fx_waiting.is_empty() {
            return;
        }
        let waiting = std::mem::take(&mut self.fx_waiting);
        for (at, a) in waiting {
            if at.elapsed() > FX_WAIT_MAX {
                log::info!("finish motion of {:#x} dropped: its file came too late", a.actor);
            } else if self.fx_plan_asked.iter().any(|f| !self.fx_plans.contains_key(f)) {
                self.fx_waiting.push((at, a));
            } else {
                self.action_motion(&a, true);
            }
        }
    }

    /// The target's reaction to a hit at its time (combat.rs react_op: facing the attacker or not decides front /
    /// back; guard and parry have one each).
    fn react(&mut self, attacker: u32, target: u32, miss: u8, scale: u8) {
        let pos = |w: &Self, id: u32| -> Option<(Vec3, f32)> {
            if id == w.my_id() {
                w.me.as_ref().map(|m| (m.drawn, m.face))
            } else {
                w.actors.get(&id).map(|a| (a.drawn, a.face))
            }
        };
        let (Some((tp, face)), Some((ap, _))) = (pos(self, target), pos(self, attacker)) else { return };
        let front = Vec3::new(face.cos(), 0.0, -face.sin()).dot(ap - tp) >= 0.0;
        let look = if target == self.my_id() {
            self.me.as_ref().and_then(|m| m.look.clone())
        } else {
            self.actors.get(&target).and_then(|a| a.look.clone())
        };
        let Some(m) = self.model(&look) else { return };
        let set = self.battle_set(&look);
        let (anim, status, moving) = if target == self.my_id() {
            let Some(me) = self.me.as_mut() else { return };
            (&mut me.anim, me.motion.status, me.moving)
        } else {
            let Some(a) = self.actors.get_mut(&target) else { return };
            let moving = a.moved > 1e-3;
            (&mut a.anim, a.motion.status, moving)
        };
        anim.react(&m, set.as_deref(), status, miss, front, moving, scale);
    }

    /// combat.rs knock (op 0x5e by the record's level, scale >> 2): `bf0?` (the attacker in front of the target's
    /// facing) or `bb0?` held for the level's constant ticks, then `bf1?` / `bb1?` once (blend 12, out 24). Ours
    /// leaves the push itself to the server's position (the slide); not while dead or riding.
    fn knock(&mut self, attacker: u32, target: u32, level: u8) {
        let row = self.knock_table[level.min(7) as usize];
        let pos = |w: &Self, id: u32| -> Option<(Vec3, f32)> {
            if id == w.my_id() {
                w.me.as_ref().map(|m| (m.drawn, m.face))
            } else {
                w.actors.get(&id).map(|a| (a.drawn, a.face))
            }
        };
        let (Some((tp, face)), Some((ap, _))) = (pos(self, target), pos(self, attacker)) else { return };
        let front = Vec3::new(face.cos(), 0.0, -face.sin()).dot(ap - tp) >= 0.0;
        let look = if target == self.my_id() {
            self.me.as_ref().and_then(|m| m.look.clone())
        } else {
            self.actors.get(&target).and_then(|a| a.look.clone())
        };
        let Some(m) = self.model(&look) else { return };
        let set = self.battle_set(&look);
        let status = if target == self.my_id() {
            let Some(me) = self.me.as_ref() else { return };
            me.motion.status
        } else {
            let Some(a) = self.actors.get(&target) else { return };
            a.motion.status
        };
        if matches!(status, 2 | 3 | 5 | 6 | 0x55) {
            return;
        }
        let (hold, after) = if front { ("bf0", "bf1") } else { ("bb0", "bb1") };
        if own_chunks(&m, set.as_deref(), hold).is_empty() {
            return;
        }
        log::info!("knockback level {level} on {target:#x}: {hold} for {} ticks", row[2]);
        // Ours: pushed away from the attacker (combat.rs knock), through the walking collision in move_me.
        if target == self.my_id()
            && let Some(me) = self.me.as_mut()
        {
            me.push = Some(Push {
                vel: (tp - ap).normalize_or_zero() * row[0],
                decay: row[1],
                left: if row[2] == 0.0 { 1.0 } else { row[2] },
                carry: 0.0,
            });
        }
        let anim = if target == self.my_id() {
            let Some(me) = self.me.as_mut() else { return };
            &mut me.anim
        } else {
            let Some(a) = self.actors.get_mut(&target) else { return };
            &mut a.anim
        };
        anim.queue.clear();
        anim.once =
            Some(Once { blend: 12.0, out: 12.0, hold: Some(row[2].max(1.0)), ..Once::new(hold, 1.0, OnceKind::Other) });
        anim.queue.push_back(Once { blend: 12.0, out: 24.0, ..Once::new(after, 1.0, OnceKind::Other) });
        anim.name = "";
    }

    /// The rounds' next hits whose time has come.
    fn next_hits(&mut self) {
        let now = Instant::now();
        let due: Vec<u32> = self.rounds.iter().filter(|(_, (t, _))| *t <= now).map(|(id, _)| *id).collect();
        for actor in due {
            let Some((_, mut rest)) = self.rounds.remove(&actor) else { continue };
            let Some(hit) = rest.pop_front() else { continue };
            let target = hit.target;
            let len = self.play_hit(actor, hit);
            if !rest.is_empty() {
                self.rounds.insert(actor, (now + ticks(len), rest));
            }
            // A swing's lines wait in held_lines (released when they print); one without lines releases now.
            self.release_vitals(target);
        }
    }

    /// Whether a hit on `id` is still to land: a melee round's, or a file's action record not printed yet.
    fn hit_waiting(&self, id: u32) -> bool {
        self.rounds.values().any(|(_, hits)| hits.iter().any(|h| h.target == id))
            || self.held_lines.iter().any(|(_, lines)| lines.iter().any(|l| l.2 == id))
            || self.fx_unprinted.iter().any(|w| {
                w.1.records().iter().enumerate().any(|(k, (t, _))| *t == id && !w.3.get(k).copied().unwrap_or(true))
            })
    }

    /// `id`'s held HP percent and status, once no hit on it is still to land.
    fn release_vitals(&mut self, id: u32) {
        if self.hit_waiting(id) {
            return;
        }
        let Some((h, s)) = self.held_vitals.remove(&id) else { return };
        if let Some(a) = self.actors.get_mut(&id) {
            if let Some(h) = h {
                a.hpp = h;
            }
            if let Some(s) = s {
                a.motion.status = s;
            }
        }
    }

    /// combat.rs print_record: message `which` (0 main, 1 proc, 2 react) of record `k`.
    fn print_record(&mut self, a: &crate::net::action::Action, k: usize, which: u8) {
        let Some((target, r)) = a.records().get(k).map(|(id, r)| (*id, (*r).clone())) else { return };
        let work = [
            a.arg as i32,
            r.value as i32,
            r.proc.as_ref().map_or(0, |p| p.value as i32),
            r.react.as_ref().map_or(0, |p| p.value as i32),
            r.bit as i32,
        ];
        let id = match which {
            0 => Some(r.message),
            1 => r.proc.as_ref().map(|p| p.message),
            _ => r.react.as_ref().map(|p| p.message),
        };
        if let Some(id) = id.filter(|&id| id != 0) {
            self.print_battle(id, a.actor, target, work, Some(which));
        }
    }

    /// A battle message (combat.rs print / render): hidden for its relation or by the default Chat Filters, else its
    /// lines in its mode's colour. A record's message (`which`: main 0, proc 1, react 2) also puts up its damage
    /// number (combat.rs damage_number) while Config "Damage numbers" is on (retail's screen mode 0x13 = 1: the
    /// number and the line; off = 0, the line alone).
    fn print_battle(&mut self, id: u16, actor: u32, target: u32, work: [i32; 5], which: Option<u8>) {
        let Some(bt) = &self.battle else { return };
        let rel = self.relation(actor, target);
        let mode = bt.mode(id, rel);
        if mode == battle::HIDDEN || bt.filtered(id, self.filter_relation(actor, target), &self.cfg) {
            log::info!("battle message {id} ({actor:#x} -> {target:#x}) not shown: mode {mode:#x}");
            return;
        }
        // FUN_1009e090: the number needs its caster and target to exist still.
        let here = |id: u32| id == self.my_id() || self.actors.contains_key(&id);
        if let Some(which) = which
            && crate::render::effects::DAMAGE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed)
            && here(actor)
            && here(target)
        {
            let kind = bt.screen_kind(id);
            if kind != 0 {
                let [b, g, r, _] = bt.colour_in(mode, &self.cfg);
                let rgb = u32::from_le_bytes([b, g, r, 0]);
                let (a1, a2) = if which == 2 { (target, actor) } else { (actor, target) };
                self.effects.on_damage_number(kind, a1, a2, work[1 + which.min(2) as usize], rgb);
            }
        }
        let Some(bt) = &self.battle else { return };
        let ctx = Ctx { actor: self.who(actor), target: self.who(target), work, ..self.ctx() };
        let Some(line) = bt.expand(id, &ctx) else {
            log::info!("battle message {id} has no text");
            return;
        };
        let colour = bt.colour_in(line.mode.unwrap_or(mode), &self.cfg);
        for l in line.lines.into_iter().filter(|l| !l.is_empty()) {
            self.print(&l, colour);
        }
    }

    /// s2c 0x05A's line (combat.rs on_emote, without the motion).
    /// The main weapon's motion class (client/combat.rs main_weapon_class: item record byte 0x28); 6 bare-handed.
    fn main_weapon_class(&self) -> u8 {
        let Some(slot) = self.equip[0] else { return 6 };
        let Some(&(id, ..)) = self.inv.get(&slot) else { return 6 };
        self.item_rec(id).map_or(6, |r| r.max_charges as u8)
    }

    /// Emotes waiting on their files (client/actmotion.rs emote / start_ready): the actor's PC look's emote files
    /// (motionfile::emote_files) load as a motion set, which becomes its set while the `em0N` scheduler plays its
    /// motions, and the effects get the scheduler too (the job emotes' particles and sounds). Then, once an actor's
    /// emote is over, its set goes.
    fn pump_emotes(&mut self) {
        for (id, key) in std::mem::take(&mut self.emoting) {
            let bound = self.event.is_some() && self.stage.poses.contains_key(&id);
            let playing = match self.anim_of(id) {
                Some(a) => a.emoting(),
                None => false,
            };
            if playing {
                self.emoting.insert(id, key);
            } else if !bound && self.event_sets.get(&id) == Some(&key) {
                self.event_sets.remove(&id);
            }
        }
        let mut wait = Vec::new();
        for (id, m, on, since) in std::mem::take(&mut self.emote_asks) {
            match self.start_emote(id, m, on) {
                Some(true) => {}
                Some(false) if since.elapsed() < EVENT_MOTION_WAIT => wait.push((id, m, on, since)),
                Some(false) => log::warn!("emote {m} on {id:#x}: its model or files never came; skipped"),
                None => {}
            }
        }
        self.emote_asks = wait;
    }

    /// One emote: Some(true) started, Some(false) still loading, None impossible (not a PC look, gone, in an event).
    fn start_emote(&mut self, id: u32, motion: u32, on: u32) -> Option<bool> {
        if self.event.is_some() && self.stage.poses.contains_key(&id) {
            return None;
        }
        let look = if id == self.my_id() {
            self.me.as_ref().map(|x| x.look.clone())?
        } else {
            self.actors.get(&id).map(|a| a.look.clone())?
        };
        let Some(model) = self.model(&look) else { return Some(false) };
        let Some(pc) = model.ch.pc.clone() else {
            log::info!("emote {motion} on {id:#x}: not a PC look");
            return None;
        };
        let (files, name) = dat::motionfile::emote_files(&pc, motion);
        let key = format!("emo:{files:?}");
        let set = match self.sets.get(&key) {
            Some(SetSlot::Ready(s)) => s.clone(),
            Some(SetSlot::Loading) => return Some(false),
            Some(_) => {
                log::info!("emote {motion} on {id:#x}: files {files:?} unusable");
                return None;
            }
            None => {
                self.sets.insert(key.clone(), SetSlot::Loading);
                let _ = self.loader.tx.send((key, Job::Motions(files)));
                return Some(false);
            }
        };
        let known = model.schedulers(Some(&set)).any(|(s, _)| *s == name);
        let a = self.anim_of(id)?;
        let n = a.play_scheduler(&model, &set, &pc, &name, OnceKind::Emote);
        // Its particles and sounds through the effects (a job emote's `cas0`, `se00`...; motions are ours), with the
        // targeted player as actor2.
        if known && let Ok(f) = <[u8; 4]>::try_from(name.as_bytes()) {
            self.effects.on_scheduler_quiet_on(id, on, u32::from_le_bytes(f));
        }
        log::info!("emote {motion} on {id:#x}: {name} from files {files:?}, {n} motion(s), effects' actor2 {on:#x}");
        if known {
            self.fx_emote_files.insert(id, files.clone());
        }
        if n > 0 {
            self.event_sets.insert(id, key.clone());
            self.emoting.insert(id, key);
        }
        Some(true)
    }

    fn on_emote(&mut self, caster: u32, target: u32, emote: u16, param: u16, mode: u8) {
        let here = |id: u32| id == self.my_id() || self.actors.contains_key(&id);
        if emote >= 0x61 || !here(caster) || (target != 0 && !here(target)) {
            return;
        }
        // client/combat.rs on_emote: the caster plays it (FUN_100a0b90) unless Mode 1, busy with one, or not idle /
        // resting / seated; /aim failing prints group 9 0x66 instead of the line.
        let my_id = self.my_id();
        let (status, busy) = if caster == my_id {
            self.me.as_ref().map_or((0, true), |m| (m.motion.status, m.anim.emoting()))
        } else {
            self.actors.get(&caster).map_or((0, true), |a| (a.motion.status, a.anim.emoting()))
        };
        let busy = busy || self.emoting.contains_key(&caster) || self.emote_asks.iter().any(|q| q.0 == caster);
        let class = if caster == my_id { self.main_weapon_class() } else { 6 };
        let mut failed = false;
        if mode != 1 && !busy && matches!(status, 0 | 4 | 0x2f | 0x30 | 0x3f..=0x53) {
            match dat::motionfile::emote_index(emote as u32, param, status, class) {
                Ok(Some(m)) => {
                    // The effects' actor2: the targeted player, else the caster (user, retail: /jobemote whm and smn
                    // play on a targeted player; the desktop plays them on the caster).
                    let on = if target != 0 && target != caster && target >> 24 == 0 { target } else { caster };
                    self.emote_asks.push((caster, m, on, Instant::now()))
                }
                Ok(None) => log::info!("emote {emote}: no motion"),
                Err(()) => failed = true,
            }
        }
        if mode > 1 {
            return;
        }
        let Some(bt) = &self.battle else { return };
        if failed {
            let colour = bt.colour_in(0x79, &self.cfg);
            let line = bt.group9(0x66).unwrap_or_default();
            self.print(&line, colour);
            return;
        }
        let ctx =
            Ctx { actor: self.who(caster), target: if target != 0 { self.who(target) } else { None }, ..self.ctx() };
        let Some(line) = bt.emote(emote as u32 * 2 + (target == 0) as u32, &ctx) else { return };
        let colour = bt.colour_in(if target == 0 && caster == self.my_id() { 7 } else { 0x0f }, &self.cfg);
        for l in line.lines.into_iter().filter(|l| !l.is_empty()) {
            self.print(&l, colour);
        }
    }

    /// A zone's place name, else its short name (message group 4), else its number.
    fn area(&self, zone: u16) -> String {
        self.places
            .as_ref()
            .and_then(|p| p.text(zone as usize))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.areas
                    .as_ref()
                    .and_then(|m| m.raw(zone as usize))
                    .map(|r| dat::font::decode_sjis(&r))
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| format!("Zone {zone}"))
    }

    /// A frame with no zone: logging in, zoning or logging out, said in the middle of the screen.
    fn draw_waiting(&mut self) {
        render::begin_frame(LOADING);
        let msg = if let Some(t) = &self.trouble {
            t.as_str()
        } else if self.logout_at.is_some() {
            "Logging out..."
        } else if self.my_name.is_empty() {
            "Logging in..."
        } else {
            "Zoning..."
        };
        if let Some(h) = &mut self.hud {
            let w = h.say_width(msg);
            h.say(msg, ((render::W as f32 - w) / 2.0).round(), render::H as f32 / 2.0 - 8.0, WHITE);
            h.draw();
        }
        render::end_frame(false);
    }

    /// Name plates, the zone's name and our status panel, over the scene.
    fn draw_hud(&mut self, vp: &Mat4, eye: Vec3) {
        let Some(mut hud) = self.hud.take() else { return };
        if let Some(rx) = &self.plate_glyphs {
            match rx.try_recv() {
                Ok((glyphs, dmg, letters, dead)) => {
                    if let Some(c) = dead {
                        self.dead_plate = c;
                    }
                    if letters.len() == LETTERS {
                        self.plate_font = vec![[0.0; 5]; LETTERS];
                        for (k, m, px) in letters {
                            hud.set_glyph(LETTER_SLOT + k, &px);
                            self.plate_font[k] = m;
                        }
                    }
                    if let Some((w, h, px, g)) = dmg {
                        self.fx_gl.set_dmgnum(w, h, &px, g);
                    }
                    for (b, top, px) in glyphs {
                        let slot = (b - 0x8e) as usize;
                        hud.set_glyph(slot, &px);
                        self.glyph_at[slot] = Some(top);
                    }
                    self.plate_glyphs = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.plate_glyphs = None,
                Err(_) => {}
            }
        }
        let (sw, sh) = (render::W as f32, render::H as f32);
        let to_screen = |p: Vec3| to_screen(vp, p, 1.1);
        // An event's fade (scheduler ops 0x0f / 0x51, vita/cutscene.rs): the scene darkened by the colour multiply,
        // drawn as black over it before the HUD. A multiply above 1 (brightening) and colour tints are not drawn yet.
        // A done event held for its scene swap home (World.event_ending) keeps the screen black: the camera is ours
        // again, but the cutscene's area is still the one drawn.
        if !self.stage.plain() || self.event_ending {
            let m = self.stage.multiply();
            let dark = if self.event_ending { 1.0 } else { 1.0 - ((m[0] + m[1] + m[2]) / 3.0).clamp(0.0, 1.0) };
            if dark > 0.0 {
                hud.rect(0.0, 0.0, sw, sh, [0, 0, 0, (dark * 255.0).round() as u8]);
            }
        }

        // A cutscene (an event holding the camera): the world's windows and plates go, as retail's; the event's own
        // window and the chat log stay.
        let cut = self.event.is_some() && (!self.stage.camera_free || self.event_ending);
        // Name plates: characters near and in sight (the zone's collision between the camera and the head hides
        // them), the far ones first so the near ones are on top; the target's comes last, whatever its distance.
        let zone = self.zone.as_ref();
        self.plate_frame = self.plate_frame.wrapping_add(1);
        let mut sight = std::mem::take(&mut self.plate_sight);
        if sight.len() > self.actors.len() * 2 + 16 {
            sight.retain(|id, _| self.actors.contains_key(id));
        }
        let mut plates: Vec<(f32, &str, Vec3, [u8; 4], crate::client::plate::Plate)> = Vec::new();
        for (id, a) in &self.actors {
            let Some(m) = self.model(&a.look) else { continue };
            if a.name.is_empty()
                || a.name.starts_with('_')
                || a.no_plate
                || a.untargetable
                || a.object
                || !m.shown
                || self.actor_alpha(*id) <= 0.0
            {
                continue;
            }
            if self.target == Some(*id) {
                continue;
            }
            let head = head_of(&m, a.drawn, a.motion.graph_size);
            let d = (head - eye).length();
            // Off screen or too far: no plate, and no ray (the budget pass, console run 035: a ray for every actor
            // in range every frame was the HUD's 4-12 ms in towns).
            if d > PLATE_FAR || to_screen(head).is_none() {
                continue;
            }
            // Behind the zone's walls: the ray is cast again every PLATE_RECHECK frames per actor, spread by id, so
            // a plate shows or hides at most a few frames late.
            let due = (self.plate_frame.wrapping_add(*id)) % PLATE_RECHECK == 0;
            let hidden = match sight.get(id) {
                Some(&h) if !due => h,
                _ => {
                    let h =
                        zone.and_then(|z| z.ground.cam_ray(eye, head)).is_some_and(|hit| (hit - head).length() > 0.5);
                    sight.insert(*id, h);
                    h
                }
            };
            if hidden {
                continue;
            }
            plates.push((d, &a.name, head, self.name_colour(a), actor_plate(*id, a)));
        }
        if let Some(me) = &self.me
            && let Some(m) = self.model(&me.look)
            && !self.my_name.is_empty()
            && !self.first_person
        {
            let head = head_of(&m, me.drawn, me.motion.graph_size);
            plates.push(((head - eye).length(), &self.my_name, head, WHITE, self.self_plate()));
        }
        plates.sort_by(|a, b| b.0.total_cmp(&a.0));
        if cut {
            plates.clear();
        }
        for (_, name, head, color, p) in plates {
            if let Some((x, y)) = to_screen(head) {
                draw_plate(
                    &mut hud,
                    &self.glyph_at,
                    &self.plate_font,
                    &p,
                    name,
                    x,
                    (y - 16.0 * PLATE_SCALE).round(),
                    color,
                );
            }
        }
        self.plate_sight = sight;
        // The target: its plate with a marker above it that pulses.
        let target = self.target.and_then(|id| self.actors.get(&id)).map(|a| (a, self.model(&a.look)));
        let above = |a: &Actor, m: &Option<Rc<Model>>| match m {
            Some(m) => head_of(m, a.drawn, a.motion.graph_size),
            None => a.drawn + Vec3::new(0.0, -2.0, 0.0),
        };
        if let Some((a, m)) = &target
            && !cut
            && let Some((x, y)) = to_screen(above(a, m))
        {
            let color = self.name_colour(a);
            let name = self.shown_name(a);
            let (x, y) = (x.round(), (y - 16.0 * PLATE_SCALE).round());
            let id = self.target.unwrap_or(0);
            draw_plate(&mut hud, &self.glyph_at, &self.plate_font, &actor_plate(id, a), name, x, y, color);
            let t = self.banner_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
            let alpha = (200.0 + 55.0 * (t * 5.0).sin()) as u8;
            let bob = (t * 4.0).sin() * 2.0;
            for (i, half) in [5.0f32, 4.0, 3.0, 2.0, 1.0].into_iter().enumerate() {
                hud.rect(x - half, y - 12.0 + i as f32 + bob, half * 2.0, 1.0, [color[0], color[1], color[2], alpha]);
            }
        }

        // The zone's name and id (user request): a band across the top for a few seconds after a zone-in, then small
        // in the corner.
        if let Some(z) = zone.filter(|_| !cut) {
            let name = format!("{} ({})", self.area(z.id), z.id);
            let w = hud.say_width(&name);
            // Config > Misc. 3's area name display (retail 0xc0): off, no banner.
            match self.banner_at.map(|t| t.elapsed()).filter(|e| *e < BANNER && self.cfg.get(0xc0) != 0) {
                Some(e) => {
                    let fade = ((BANNER - e).as_secs_f32()).min(1.0);
                    let a = |v: f32| (v * fade) as u8;
                    hud.rect(0.0, 56.0, sw, 32.0, [0, 0, 0, a(140.0)]);
                    hud.say(&name, ((sw - w) / 2.0).round(), 64.0, [255, 255, 255, a(255.0)]);
                }
                None => {
                    // The Vana'diel time beside the name (user request): yellow while our clock is set.
                    let m = self.vana_minute() as u32;
                    let clock = format!("{:02}:{:02}", m / 60, m % 60);
                    let cw = hud.say_width(&clock);
                    let w = w + 14.0 + cw;
                    hud.rect(6.0, 6.0, w + 16.0, 24.0, [0, 0, 0, 120]);
                    hud.say(&name, 14.0, 10.0, WHITE);
                    let tint = if self.time_offset.is_some() { [255, 230, 120, 255] } else { WHITE };
                    hud.say(&clock, 14.0 + w - cw, 10.0, tint);
                    // The weather badge right of it (user request; retail's by the compass clock, client/hudtop.rs):
                    // weather 4..19 as usgaiji 8 + (w - 4) / 2 -> shape 0, 5, 3, 2, 1, 4, 6, 7, twice for a double
                    // weather (odd numbers); none for 0..3, as retail.
                    let wx = self.shown_weather();
                    if (4..20).contains(&wx) {
                        let b = [0u8, 5, 3, 2, 1, 4, 6, 7][((wx - 4) / 2) as usize];
                        let id = 0xf000 + b as u16;
                        // Drawn into the atlas once (again if its cell went to another icon); a shape that draws
                        // nothing is not tried again.
                        let size = match self.weather_badges[b as usize] {
                            Some(None) => None,
                            Some(Some(s)) if hud.has_icon(id) => Some(s),
                            _ => {
                                let s = hud.add_gaiji(id, b);
                                log::info!("weather badge {b}: {s:?}");
                                self.weather_badges[b as usize] = Some(s);
                                s
                            }
                        };
                        if let Some((bw, bh)) = size {
                            let side = bw.max(bh) as f32;
                            let x = 6.0 + w + 16.0 + 6.0;
                            for i in 0..1 + (wx % 2) as usize {
                                hud.icon(id, x + i as f32 * (bw as f32 + 2.0), (18.0 - side / 2.0).round(), side, 255);
                            }
                        }
                    }
                }
            }
        }

        // Our panel, bottom right: name and jobs, HP and MP bars, TP.
        let (pw, ph) = (230.0, 76.0);
        let (px, py) = (sw - pw - 8.0, sh - ph - 8.0);
        // Our party above it (retail's party window, bottom right): the other members bottom-up in the roster's
        // order, each with name, jobs, HP / MP bars, HP and TP; members in another zone greyed.
        let slots = self.party_slots();
        let my_zone = self.party.own().zone;
        let mut top = py;
        if !cut {
            for s in (1..6).rev() {
                let Some(m) = &slots.slots[s] else { continue };
                let mh = 38.0;
                let my = top - mh - 4.0;
                top = my;
                hud.panel(px, my, pw, mh, 1.0);
                let here = slots.here(s, my_zone).is_some();
                let colour = party_colour(&slots, m.id, 0, here);
                let name = if m.name.is_empty() { "..." } else { m.name.as_str() };
                hud.say(name, px + 8.0, my + 3.0, colour);
                if m.jobs[0] != 0 {
                    let job = |j: u8| JOBS.get(j as usize).copied().unwrap_or("?");
                    let (mj, ml, sj, sl) = (m.jobs[0], m.jobs[1], m.jobs[2], m.jobs[3]);
                    let text = match (ml, sj) {
                        (0, 0) => job(mj).to_string(),
                        (0, _) => format!("{}/{}", job(mj), job(sj)),
                        (_, 0) => format!("{}{ml}", job(mj)),
                        _ => format!("{}{ml}/{}{sl}", job(mj), job(sj)),
                    };
                    let w = hud.say_width(&text);
                    hud.say(&text, px + pw - 8.0 - w, my + 3.0, [200, 210, 255, 255]);
                }
                if !here {
                    hud.say("(another area)", px + 8.0, my + 19.0, [150, 150, 150, 255]);
                    continue;
                }
                let (bx, bw) = (px + 8.0, 130.0);
                hud.rect(bx, my + 23.0, bw, 5.0, [40, 40, 40, 220]);
                hud.rect(bx, my + 23.0, bw * m.hpp.min(100) as f32 / 100.0, 5.0, [230, 120, 110, 255]);
                hud.rect(bx, my + 30.0, bw, 4.0, [40, 40, 40, 220]);
                hud.rect(bx, my + 30.0, bw * m.mpp.min(100) as f32 / 100.0, 4.0, [120, 170, 240, 255]);
                if m.tp > 0 {
                    let tp = m.tp.to_string();
                    let c = if m.tp >= 1000 { [230, 220, 120, 255] } else { [170, 170, 170, 255] };
                    hud.say(&tp, bx + bw + 6.0, my + 19.0, c);
                }
                let hp = m.hp.to_string();
                let w = hud.say_width(&hp);
                hud.say(&hp, px + pw - 8.0 - w, my + 19.0, WHITE);
                self.member_icons(&mut hud, m.id, px - 4.0, my + 2.0);
            }
            // The alliance's other parties above it (retail's alliance windows): each a compact panel of its members, two
            // columns of three, name and HP bar.
            for p in (1..3).rev() {
                if slots.counts[p] == 0 {
                    continue;
                }
                let (rows, rh) = (slots.counts[p].div_ceil(2), 19.0);
                let ah = rows as f32 * rh + 6.0;
                let ay = top - ah - 4.0;
                top = ay;
                hud.panel(px, ay, pw, ah, 1.0);
                let cw = (pw - 16.0) / 2.0;
                for k in 0..6 {
                    let Some(m) = &slots.slots[p * 6 + k] else { continue };
                    let here = slots.here(p * 6 + k, my_zone).is_some();
                    let (cx, cy) = (px + 8.0 + (k % 2) as f32 * cw, ay + 3.0 + (k / 2) as f32 * rh);
                    // Names cut to the column.
                    let mut name: String = if m.name.is_empty() { "...".into() } else { m.name.clone() };
                    while name.len() > 1 && hud.say_width(&name) > cw - 6.0 {
                        name.pop();
                    }
                    hud.say(&name, cx, cy - 1.0, party_colour(&slots, m.id, p, here));
                    if here {
                        hud.rect(cx, cy + 14.0, cw - 6.0, 3.0, [40, 40, 40, 220]);
                        hud.rect(cx, cy + 14.0, (cw - 6.0) * m.hpp.min(100) as f32 / 100.0, 3.0, [230, 120, 110, 255]);
                    }
                }
            }
            // The target's above them: its name, and the HP gauge of a monster or player.
            if let Some((a, _)) = &target {
                let th = if a.mob || a.kind == EntityKind::Player { 34.0 } else { 22.0 };
                let ty = top - th - 6.0;
                hud.panel(px, ty, pw, th, 1.0);
                hud.say(self.shown_name(a), px + 8.0, ty + 3.0, self.name_colour(a));
                if th > 22.0 {
                    let (bx, bw) = (px + 8.0, pw - 60.0);
                    hud.rect(bx, ty + 23.0, bw, 6.0, [40, 40, 40, 220]);
                    hud.rect(bx, ty + 23.0, bw * a.hpp.min(100) as f32 / 100.0, 6.0, [230, 120, 110, 255]);
                    let pct = format!("{}%", a.hpp);
                    let w = hud.say_width(&pct);
                    hud.say(&pct, px + pw - 8.0 - w, ty + 17.0, WHITE);
                }
            }
        }
        // The chat log, bottom left beside the panel (across the screen in a cutscene); the typed line under it.
        let log_w = if cut { sw - 16.0 } else { px - 16.0 };
        let mut log_bottom = sh - 8.0;
        if let Some(line) = &self.keyboard.line {
            let h = super::chat::LINE_H + 8.0;
            hud.panel(8.0, sh - 8.0 - h, log_w, h, 1.0);
            // The line's mode first (client/chatctrl.rs line_mode: its own prefix, else the chat mode).
            // Coloured as that mode's lines in the log (the log mode client/chatline.rs gives the kind; a tell as
            // our own tell's echo, mode 4).
            let (tag, kind) = line_mode(&line.text, &self.chat_prefix);
            let colour = match (kind, &self.battle) {
                (None, _) => [0x60, 0x60, 0x60, 0x80],
                (Some(k), Some(bt)) => {
                    let mode = if k == 3 {
                        Some(4)
                    } else {
                        crate::client::chatline::chat_line(k, 0, 0, "", "", "", false).map(|(_, m)| m)
                    };
                    mode.map_or([0x80; 4], |m| bt.colour_in(m, &self.cfg))
                }
                (Some(_), None) => [0x80; 4],
            };
            let tag = format!("[{tag}] ");
            let tag_w = hud.say_width(&tag);
            hud.text_bgra(&dat::font::encode_sjis(&tag), 14.0, sh - 8.0 - h + 4.0, colour);
            let shown = format!("{}_", line.text);
            // The end of a long line shows (what is being typed).
            let mut from = 0;
            while from < shown.len() && hud.say_width(&shown[from..]) > log_w - 12.0 - tag_w {
                from += shown[from..].chars().next().map_or(1, char::len_utf8);
            }
            hud.say(&shown[from..], 14.0 + tag_w, sh - 8.0 - h + 4.0, WHITE);
            log_bottom -= h + 4.0;
        }
        self.log.draw(&mut hud, 8.0, log_bottom, log_w);
        if !cut {
            hud.panel(px, py, pw, ph, 1.0);
            // Coloured while we lead, as the leaders in the lists above (a party of us alone: white).
            let me = self.my_id();
            let shown =
                if slots.counts[0] > 1 || slots.counts[1] > 0 { party_colour(&slots, me, 0, true) } else { WHITE };
            hud.say(&self.my_name, px + 8.0, py + 4.0, shown);
            if let Some(((mj, ml), (sj, sl))) = self.jobs {
                let job = |j: u8| JOBS.get(j as usize).copied().unwrap_or("?");
                let text =
                    if sj != 0 { format!("{}{ml}/{}{sl}", job(mj), job(sj)) } else { format!("{}{ml}", job(mj)) };
                let w = hud.say_width(&text);
                hud.say(&text, px + pw - 8.0 - w, py + 4.0, [200, 210, 255, 255]);
            }
            let bar = |hud: &mut Hud, y: f32, label: &str, value: String, pct: u8, color: [u8; 4]| {
                hud.say(label, px + 8.0, y, WHITE);
                let (bx, bw) = (px + 40.0, 120.0);
                hud.rect(bx, y + 6.0, bw, 6.0, [40, 40, 40, 220]);
                hud.rect(bx, y + 6.0, bw * pct.min(100) as f32 / 100.0, 6.0, color);
                let w = hud.say_width(&value);
                hud.say(&value, px + pw - 8.0 - w, y, WHITE);
            };
            match self.vitals {
                Some((hp, mp, tp, hpp, mpp)) => {
                    bar(&mut hud, py + 22.0, "HP", hp.to_string(), hpp, [230, 120, 110, 255]);
                    bar(&mut hud, py + 38.0, "MP", mp.to_string(), mpp, [120, 170, 240, 255]);
                    bar(&mut hud, py + 54.0, "TP", tp.to_string(), (tp / 30).min(100) as u8, [230, 220, 120, 255]);
                }
                None => {
                    hud.say("...", px + 8.0, py + 22.0, WHITE);
                }
            }
        }
        self.draw_event(&mut hud);
        self.draw_cast_bar(&mut hud);
        if self.ko() && self.logout_at.is_none() {
            let msg = if self.home_at.is_some() {
                "Returning to your home point..."
            } else {
                "KO'd. START: menu, Return to home point."
            };
            let w = hud.say_width(msg);
            hud.rect(0.0, sh / 2.0 - 16.0, sw, 32.0, [0, 0, 0, 140]);
            hud.say(msg, ((sw - w) / 2.0).round(), sh / 2.0 - 8.0, WHITE);
        }
        if self.logout_at.is_some() {
            let msg = "Logging out...";
            let w = hud.say_width(msg);
            hud.rect(0.0, sh / 2.0 - 16.0, sw, 32.0, [0, 0, 0, 140]);
            hud.say(msg, ((sw - w) / 2.0).round(), sh / 2.0 - 8.0, WHITE);
        }
        // Our status icons, top left under the area name: 13 a row 34 px apart, 24 px, the time left under each (client/buffs.rs;
        // the last 15 s blink, as the modern panel's).
        let hidden = self.event.is_some() && (self.stage.buffs_hidden || self.event_ending);
        let list = if hidden { Vec::new() } else { self.status_icons() };
        for (k, &(id, left)) in list.iter().enumerate() {
            if !hud.has_icon(id)
                && let Some((w, h, px)) = self.status_file.as_deref().and_then(|f| dat::statusinfo::icon(f, id))
            {
                hud.add_icon(id, w, h, &px);
            }
            let (x, y) = (8.0 + (k % 13) as f32 * 34.0, 36.0 + (k / 13) as f32 * 40.0);
            let blink = left.is_some_and(|l| l <= 15) && self.started.elapsed().as_millis() / 250 % 2 == 1;
            let alpha = if blink { 110 } else { 255 };
            if !hud.icon(id, x, y, 24.0, alpha) {
                hud.rect(x, y, 24.0, 24.0, [80, 80, 80, 200]);
            }
            // The keyboard's focus on the icons (Num+): a frame round the picked one.
            if self.focus == 2 && k == self.focus_cursor.min(list.len() - 1) {
                let c = [255, 230, 140, 255];
                hud.rect(x - 2.0, y - 2.0, 28.0, 2.0, c);
                hud.rect(x - 2.0, y + 24.0, 28.0, 2.0, c);
                hud.rect(x - 2.0, y, 2.0, 24.0, c);
                hud.rect(x + 24.0, y, 2.0, 24.0, c);
            }
            // Config > Misc. 3's status icon timers (retail 0xc3).
            if let Some(l) = left.filter(|_| self.cfg.get(0xc3) != 0) {
                let t = match l.max(0) {
                    l if l < 60 => format!("{l}"),
                    l if l < 3600 => format!("{}m", l / 60),
                    l => format!("{}h", l / 3600),
                };
                let w = hud.say_width(&t);
                hud.say(&t, (x + 12.0 - w / 2.0).round(), y + 25.0, WHITE);
            }
        }
        // The picked icon's name and description (client/buffs.rs bars: retail's title / help bars), under the icons.
        if self.focus == 2
            && let Some(&(id, _)) = list.get(self.focus_cursor.min(list.len().saturating_sub(1)))
        {
            let name = self.battle.as_ref().map(|bt| bt.status_title(id)).unwrap_or_default();
            let desc = self.status_file.as_deref().and_then(|f| dat::statusinfo::entry(f, id)).map(|e| e.desc);
            let w = 13.0 * 34.0 - 10.0;
            let mut lines = vec![name];
            lines.extend(super::chat::wrap(&hud, &desc.unwrap_or_default(), w - 12.0));
            let y = 36.0 + list.len().div_ceil(13) as f32 * 40.0 + 4.0;
            let h = lines.len() as f32 * 16.0 + 8.0;
            hud.panel(8.0, y, w, h, 1.0);
            for (i, l) in lines.iter().enumerate() {
                hud.say(l, 14.0, y + 4.0 + i as f32 * 16.0, if i == 0 { [255, 230, 140, 255] } else { WHITE });
            }
        }
        // The FPS counter (user request), top right.
        self.fps.1 += 1;
        let span = self.fps.2.elapsed().as_secs_f32();
        if span >= 0.5 {
            self.fps = (self.fps.1 as f32 / span, 0, Instant::now());
        }
        let fps = dat::font::encode_sjis(&format!("{:.0} FPS", self.fps.0));
        let w = hud.width(&fps) as f32;
        hud.text(&fps, sw - w - 8.0, 6.0, [255, 255, 160, 255]);
        // The distance to the target (user request, 2026-12-08): top, two thirds across.
        if let (Some(me), Some(a)) = (&self.me, self.target.and_then(|id| self.actors.get(&id)).filter(|_| !cut)) {
            let t = dat::font::encode_sjis(&format!("{:.1}", (a.drawn - me.drawn).length()));
            let w = hud.width(&t) as f32;
            hud.text(&t, (sw * 2.0 / 3.0 - w / 2.0).round(), 6.0, WHITE);
        }
        // The build number under it (user request; vita/build.sh's VANA_BUILD).
        let build = dat::font::encode_sjis(&format!("build {}", super::BUILD));
        let w = hud.width(&build) as f32;
        hud.text(&build, sw - w - 8.0, 22.0, [200, 200, 200, 255]);
        hud.draw();
        // Damage numbers over the name plates (user: over plates, models and effects), under the menus.
        self.fx_gl.draw_damage_numbers();
        // The menus as a second layer: the HUD draws its rectangles before its text, so name plates and the log
        // would show through the boxes.
        self.draw_map(&mut hud);
        self.draw_menu(&mut hud);
        self.draw_money(&mut hud);
        hud.draw();
        self.hud = Some(hud);
    }

    /// This frame's fog, draw distance and clear colour from the zone's environment for its weather and the time of
    /// day (client/mod.rs's lighting update, cut to what the Vita draws: no easing, no weather blends, no areas; the
    /// Clipping setting at retail's default, 25 = factor 1). The interior's own environments: not yet.
    fn update_atmos(&mut self) {
        let Some(z) = &self.zone else { return };
        let minute = self.vana_minute();
        // thunk_FUN_1018ade0 (client/mod.rs): each weather blends its chain's output into its env by its elapsed
        // share; a finished one drops the chain before it.
        if let Some(k) = self.weather_chain.iter().rposition(|c| c.2 <= 0.0 || c.1.elapsed().as_secs_f32() >= c.2) {
            self.weather_chain.drain(..k);
        }
        let chain: Vec<(&str, f32)> = if self.weather_chain.is_empty() {
            vec![(dat::weather::weather_tag(self.shown_weather()), 1.0)]
        } else {
            self.weather_chain
                .iter()
                .map(|c| {
                    let t = if c.2 <= 0.0 { 1.0 } else { (c.1.elapsed().as_secs_f32() / c.2).min(1.0) };
                    (dat::weather::weather_tag(c.0), t)
                })
                .collect()
        };
        let mix = |zw: &dat::weather::ZoneWeather| {
            let mut env = zw.at(chain[0].0, minute)?;
            for &(tag, t) in &chain[1..] {
                if let Some(e) = zw.at(tag, minute) {
                    env = dat::weather::Env::lerp(&env, &e, t);
                }
            }
            Some(env)
        };
        let mixed = z.weather.as_ref().and_then(mix);
        let env = dat::weather::Env::scene(mixed, None);
        let x = dat::weather::clipping_factor(self.cfg.get(0x3e));
        let (d, k) = dat::weather::clipping(env.draw_dist, x, z.id);
        // The light's direction and colour eased toward the env's (FUN_10187720 once a 2-tick retail frame, as
        // client/mod.rs), so the 6:00 / 18:00 sun-moon switch turns instead of jumping.
        let now = Instant::now();
        let dt = now.duration_since(self.light_at.unwrap_or(now)).as_secs_f32().min(0.5);
        self.light_at = Some(now);
        self.light_acc += dt * 60.0;
        let mut steps = 0;
        while self.light_acc >= 2.0 && steps < 8 {
            self.light_acc -= 2.0;
            steps += 1;
        }
        self.light_acc = self.light_acc.min(2.0);
        for _ in 0..steps {
            self.light_ease.step(&env, minute);
        }
        // The area environments (client/mod.rs: each with its own eased light; FUN_101889c0 finds the area by 4cc).
        if self.area_zone != z.id as u16 {
            self.area_zone = z.id as u16;
            self.area_ease.clear();
        }
        self.area_atmos.clear();
        for (&id, aw) in z.weather.iter().flat_map(|zw| zw.areas.iter()) {
            let Some(e) = mix(aw) else { continue };
            let ease = self.area_ease.entry(id).or_default();
            for _ in 0..steps {
                ease.step(&e, minute);
            }
            let l = dat::weather::Lighting::from_env_eased(&e, minute, ease, k);
            if [l.fog_start, l.fog_end].iter().all(|v| v.is_finite()) && l.fog.is_finite() {
                self.area_atmos.insert(id, area_atmos(&l));
            }
        }
        let l = dat::weather::Lighting::from_env_eased(&env, minute, &self.light_ease, k);
        // The clear colour: the sky dome's horizon ring when the env has a dome (the dome itself: the lighting
        // step), else its clear colour.
        let clear = l.sky.map_or(l.clear, |(rings, _)| rings[0]);
        if ![d, k, l.fog_start, l.fog_end].iter().all(|v| v.is_finite()) || !(clear + l.fog).is_finite() {
            if !self.atmos_bad {
                log::warn!(
                    "env at minute {minute} is not finite: draw distance {d}, fog {}-{}",
                    l.fog_start,
                    l.fog_end
                );
                self.atmos_bad = true;
            }
            return;
        }
        // Lit effect meshes (flag 0x10000) take the zone's light, as the desktop's set_light (no boost on the Vita).
        self.fx_gl.light = Some((l.dir, l.diffuse, l.ambient));
        self.atmos = Atmos {
            clear: clear.to_array(),
            fog: l.fog.to_array(),
            fog_range: [l.fog_start, l.fog_end],
            reach: d,
            k,
            sky: l.sky,
            ambient: ambient_rs(l.ambient),
            lights: [((-l.two[0]).to_array(), l.two[1].to_array()), ((-l.two[2]).to_array(), l.two[3].to_array())],
            actor_ambient: ambient_rs(l.actor_ambient),
            actor_color: l.actor_diffuse.to_array(),
            actor_dir: l.actor_dir.to_array(),
        };
    }

    fn report(&mut self, s: &Stats, over: Duration) {
        let a = &self.atmos;
        log::info!(
            "light: ambient {:.2?}, sun {:.2?} toward {:.2?}, moon {:.2?} toward {:.2?}; characters ambient {:.2?}, light {:.2?} travelling {:.2?}",
            a.ambient,
            a.lights[0].1,
            a.lights[0].0,
            a.lights[1].1,
            a.lights[1].0,
            a.actor_ambient,
            a.actor_color,
            a.actor_dir
        );
        let n = s.frames.max(1) as f64;
        let loading = self.models.values().filter(|m| matches!(m, Slot::Loading)).count();
        let ready = self.models.values().filter(|m| matches!(m, Slot::Ready(_))).count();
        let [vram, ram, _] = render::memory();
        let me = self.me.as_ref().map_or(Vec3::ZERO, |m| m.pos);
        log::info!(
            "{:.1} fps (worst {:.1} ms), CPU {:.1} ms a frame, {:.0} draws, {:.1} characters drawn; {} actors, looks {ready} \
             loaded {loading} loading; at ({:.1}, {:.1}, {:.1}), us {}, drawn in {} frames; VRAM {:.1} of {:.1} MiB free, GPU RAM {:.1} of {:.1} free; {}",
            n / over.as_secs_f64(),
            s.worst.as_secs_f64() * 1000.0,
            s.cpu.as_secs_f64() * 1000.0 / n,
            s.draws as f64 / n,
            s.chars as f64 / n,
            self.actors.len(),
            me.x,
            me.y,
            me.z,
            match self.me.as_ref().and_then(|m| m.look.as_ref()).and_then(|k| self.models.get(k)) {
                Some(Slot::Ready(_)) => "loaded",
                Some(Slot::Loading) => "loading",
                Some(Slot::Failed) => "failed",
                None => "no look",
            },
            self.me_drawn,
            vram.0,
            vram.1,
            ram.0,
            ram.1,
            super::heap_line()
        );
        let split: Vec<String> =
            PARTS.iter().zip(&s.parts).map(|(k, t)| format!("{k} {:.1}", t.as_secs_f64() * 1000.0 / n)).collect();
        let (chunks, free) = sys::heap_free();
        {
            // VITA-DEBUG: the effects tick's stages (ms a frame).
            let n = self.effects.dbg_frames.max(1) as f64;
            let v: Vec<String> =
                self.effects.dbg_split.iter().map(|&u| format!("{:.2}", u as f64 / n / 1000.0)).collect();
            log::info!(
                "fx tick split (ms a frame: setup, model gens, equip+pending, tasks, drives+trails, dust, lives, models+decals, instances, first runs, quakes+sounds, kills): {}",
                v.join(" ")
            );
            self.effects.dbg_split = [0; 12];
            let mut own = [(0u64, 0u64); 5];
            for (k, v) in &self.effects.dbg_by {
                own[k.1 as usize].0 += v.0;
                own[k.1 as usize].1 += v.1;
            }
            let mut top: Vec<_> = self.effects.dbg_by.drain().collect();
            top.sort_by_key(|x| std::cmp::Reverse(x.1.0));
            let kind = ["zone", "sub-area", "weather", "model", "other"];
            let t: Vec<String> = top
                .iter()
                .take(12)
                .map(|(k, v)| {
                    format!(
                        "{} ({}) {:.2} ms x{:.0}",
                        String::from_utf8_lossy(&k.0),
                        kind[k.1 as usize],
                        v.0 as f64 / n / 1000.0,
                        v.1 as f64 / n
                    )
                })
                .collect();
            let o: Vec<String> = own
                .iter()
                .zip(kind)
                .map(|(v, k)| format!("{k} {:.2} ms x{:.0}", v.0 as f64 / n / 1000.0, v.1 as f64 / n))
                .collect();
            log::info!("fx instances by owner (a frame): {}; most: {}", o.join(", "), t.join(", "));
            let names = crate::render::effects::FX_PROBE.lock().map(|v| v.clone()).unwrap_or_default();
            for n in &names {
                let p = self.fx_gl.probe(&self.effects, n);
                log::info!("fx probe {}: {}", String::from_utf8_lossy(n), &p[..p.len().min(3000)]);
            }
            self.effects.dbg_frames = 0;
        }
        log::info!(
            "frame ms: {} (zone: layer pass {:.2}, begin_frame {:.2}, sky {:.2}, select {:.2}, GL passes {:.2}, of which draw calls ~{:.2}; clocks MHz {:?}; input: effects' actors {:.1}, effects {:.1}, audio {:.1}; actors: motions {:.1}, posing {:.1} ({:.1} poses a frame reused), GL {:.1}, {} characters left out by the cap (now)); heap {free:.1} MiB free inside in {chunks} pieces; zone placements in view {:.0} ({:.0} at lower detail, {:.0} beyond the draw distance {:.0}; fog {:.0}-{:.0}, weather {}; {:.0} lamp-lit, {} lamps lit), camera list left out {:.0} (a list in {:.0}% of frames, now {:#x})",
            split.join(", "),
            self.zone_parts[0].as_secs_f64() * 1000.0 / n,
            self.zone_parts[1].as_secs_f64() * 1000.0 / n,
            self.zone_parts[2].as_secs_f64() * 1000.0 / n,
            s.zone_us[0] as f64 / 1000.0 / n,
            s.zone_us[1] as f64 / 1000.0 / n,
            s.zone_us[2] as f64 / 1000.0 / n,
            super::sys::clocks(),
            self.input_parts[0].as_secs_f64() * 1000.0 / n,
            self.input_parts[1].as_secs_f64() * 1000.0 / n,
            self.input_parts[2].as_secs_f64() * 1000.0 / n,
            self.actor_parts[0].as_secs_f64() * 1000.0 / n,
            self.actor_parts[1].as_secs_f64() * 1000.0 / n,
            self.pose_skipped as f64 / n,
            self.actor_parts[2].as_secs_f64() * 1000.0 / n,
            self.chars_capped,
            s.placed as f64 / n,
            s.lowered as f64 / n,
            s.beyond as f64 / n,
            self.atmos.reach,
            self.atmos.fog_range[0],
            self.atmos.fog_range[1],
            dat::weather::weather_tag(self.weather),
            s.lamplit as f64 / n,
            self.points.len(),
            s.unlisted as f64 / n,
            s.listed_frames as f64 * 100.0 / n,
            self.cam_list
        );
        let [up, dr, drawn, parts, frames] = self.fx_sum;
        let k = frames.max(1) as f64;
        let [t, g, e] = self.effects.counts();
        log::info!(
            "effects: update {:.2} ms on {} threads (workers did {:.0}% of it), draw {:.2} ms, {:.0} elements drawn (last frame: {} GL draws, {} of them sprite batches; draw ms: sort {:.2}, {} meshes {:.2}, sprites {:.2}, batch flushes {:.2}, other {:.2}), {:.0} particles, {} invisible left out, {} hidden not updated, {} far not updated, {} left out by the budget (beyond {:.0}), {} behind walls (generators on screen {}, hidden {}; last frame {} us preparing, {} rays in {} us, {} in sight from last time, a pass in {} frames), {} in the quarter-resolution layer ({} glows covering {:.1} screens; auto: {}), not drawn yet (morph, distortion, ring, flare, other) {:?} ({}); ground projections (images, decals) {:?}; morphs {} (most in a frame since the last line {}); rings {} (most {}); flares {} ({} sight lines in {} us); damage numbers {}; distortions (scene copies, drawn, waiting for the depth) {:?} by copy level {:?} most in a frame since the last line by kind (dist, vudist, distmodel, distring, distmorph) {:?}, scene copies {}; drawn most (last frame): {}; tasks {}/{}, generators {}/{}, elements {}/{}; textures {:.1} MiB; most: {}",
            up as f64 / k / 1000.0,
            self.fx_gl.stats.threads,
            self.fx_gl.stats.helped as f64 * 100.0 / self.fx_gl.stats.updated.max(1) as f64,
            dr as f64 / k / 1000.0,
            drawn as f64 / k,
            self.fx_gl.stats.draws,
            self.fx_gl.stats.batches,
            self.fx_gl.stats.split[0] as f64 / 1000.0,
            self.fx_gl.stats.meshes,
            self.fx_gl.stats.split[1] as f64 / 1000.0,
            self.fx_gl.stats.split[2] as f64 / 1000.0,
            self.fx_gl.stats.split[3] as f64 / 1000.0,
            self.fx_gl.stats.split[4] as f64 / 1000.0,
            parts as f64 / k,
            self.fx_gl.stats.clear,
            self.fx_gl.stats.hidden_skipped,
            self.fx_gl.stats.far_skipped,
            self.fx_gl.stats.culled,
            self.fx_gl.stats.cut,
            self.fx_gl.stats.walled,
            self.fx_gl.stats.wall_gens[0],
            self.fx_gl.stats.wall_gens[1],
            self.fx_gl.stats.wall_prep_us,
            self.fx_gl.stats.wall_rays,
            self.fx_gl.stats.wall_us,
            self.fx_gl.stats.wall_cached,
            self.fx_gl.stats.wall_pass,
            self.fx_gl.stats.layered,
            self.fx_gl.stats.glow_cands,
            self.fx_gl.stats.glow_area,
            self.fx_gl.glow_auto_text(),
            self.fx_gl.stats.skipped,
            self.fx_gl
                .skipped_by(&self.effects, 6)
                .into_iter()
                .map(|(n, c)| format!("{n} x{c}"))
                .collect::<Vec<_>>()
                .join(", "),
            self.fx_gl.stats.ground,
            self.fx_gl.stats.morphs,
            self.fx_gl.morph_peak.take(),
            self.fx_gl.stats.rings,
            self.fx_gl.ring_peak.take(),
            self.fx_gl.stats.flares,
            self.fx_gl.flare_rays.0,
            self.fx_gl.flare_rays.1,
            self.fx_gl.stats.damage_numbers,
            self.fx_gl.stats.dist,
            self.fx_gl.stats.dist_levels,
            self.fx_gl.dist_peak.take(),
            self.fx_gl.dist_copy_peak.take(),
            self.fx_gl
                .drawn_by(&self.effects, 6)
                .into_iter()
                .map(|(n, c)| format!("{n} x{c}"))
                .collect::<Vec<_>>()
                .join(", "),
            t.0,
            t.1,
            g.0,
            g.1,
            e.0,
            e.1,
            self.fx_gl.stats.tex_bytes as f64 / 1048576.0,
            self.effects.census().into_iter().take(6).map(|(n, c)| format!("{n} x{c}")).collect::<Vec<_>>().join(", ")
        );
        (self.fx_gl.stats.updated, self.fx_gl.stats.helped) = (0, 0);
        // The effects' libraries (each a whole DAT kept until the zone changes): how many, their size, and the chunk
        // kinds that take the most.
        let mut kinds: HashMap<u8, usize> = HashMap::new();
        let mut total = 0usize;
        for l in &self.effects.reg.libs {
            total += l.tree.nodes.iter().map(|n| n.data.end).max().unwrap_or(0);
            for n in &l.tree.nodes {
                *kinds.entry(n.kind).or_default() += n.data.len();
            }
        }
        let mut kinds: Vec<(u8, usize)> = kinds.into_iter().collect();
        kinds.sort_by_key(|k| std::cmp::Reverse(k.1));
        log::info!(
            "effect libraries: {}, {:.1} MiB (kinds: {})",
            self.effects.reg.libs.len(),
            total as f64 / 1048576.0,
            kinds
                .iter()
                .take(6)
                .map(|(k, b)| format!("{k:#x} {:.1}", *b as f64 / 1048576.0))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let eye = self.me.as_ref().map_or(Vec3::ZERO, |m| m.drawn);
        for line in self.ships.status(&self.effects, eye) {
            log::info!("{line}");
        }
        if let Some(a) = &self.audio {
            let st = &a.status;
            log::info!(
                "sound: music {}, {} voices playing ({:?}), {} footsteps, started {:?}",
                st.bgm.load(std::sync::atomic::Ordering::Relaxed) as i64 - 1,
                st.voices.load(std::sync::atomic::Ordering::Relaxed),
                a.alive(),
                std::mem::take(&mut self.step_count),
                std::mem::take(&mut self.se_started)
            );
        }
        self.fx_sum = [0; 5];
        self.me_drawn = 0;
        self.actor_parts = Default::default();
        self.input_parts = Default::default();
        self.zone_parts = Default::default();
        self.pose_skipped = 0;
    }
}

/// The typed line's chat mode for its label (client/chatctrl.rs line_mode): a mode prefix of its own, any other
/// command (kind None), or else the chat mode's `prefix`; with the chat kind it sends as (c2s 0x0B5; 3 a tell).
fn line_mode(line: &str, prefix: &str) -> (String, Option<u8>) {
    const MODES: [(&str, &str, u8); 14] = [
        ("/say ", "Say", 0),
        ("/s ", "Say", 0),
        ("/shout ", "Shout", 1),
        ("/sh ", "Shout", 1),
        ("/party ", "Party", 4),
        ("/p ", "Party", 4),
        ("/linkshell ", "Linkshell", 5),
        ("/l ", "Linkshell", 5),
        ("/linkshell2 ", "Linkshell 2", 0x1b),
        ("/l2 ", "Linkshell 2", 0x1b),
        ("/yell ", "Yell", 0x1a),
        ("/y ", "Yell", 0x1a),
        ("/tell ", "Tell", 3),
        ("/t ", "Tell", 3),
    ];
    let of = |l: &str| MODES.iter().find(|(p, _, _)| l.starts_with(p));
    let tell = |p: &str, rest: &str| {
        let to = rest[p.len()..].split(' ').next().unwrap_or("").trim();
        if to.is_empty() { "Tell".to_string() } else { format!("Tell {to}") }
    };
    match of(line) {
        Some(&(p, "Tell", k)) => (tell(p, line), Some(k)),
        Some(&(_, name, k)) => (name.to_string(), Some(k)),
        None if line.starts_with('/') => ("Command".to_string(), None),
        None => match of(prefix) {
            Some(&(p, "Tell", k)) => (tell(p, prefix), Some(k)),
            Some(&(_, name, k)) => (name.to_string(), Some(k)),
            None => ("Say".to_string(), Some(0)),
        },
    }
}
