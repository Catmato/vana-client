//! Cutscene staging for the Vita's events: a port of the parts of client/event.rs that are not tied to the desktop's
//! World. The scheduler tasks an event starts (their camera paths and screen fades: Screen / Sched / Shot), the bound
//! actors drawn where the script moves them (sync / Pose), and the camera the frame is drawn from while the script
//! holds it (camera / camera_frame / follow_key). The VM itself is the shared event_vm.rs.

use crate::dat::DatIndex;
use crate::dat::title::{Key, Title, focal_of, fov_y, sample_from};
use crate::event_vm::PLAYER;
use crate::fx::sched::Who;
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

/// The camera a frame is drawn from: eye, target, up and the vertical field of view in radians.
#[derive(Clone, Copy, Debug)]
pub struct Cam {
    pub eye: Vec3,
    pub target: Vec3,
    pub up: Vec3,
    pub fov_y: f32,
}

fn key_of(c: Cam) -> Key {
    Key { eye: c.eye, focal: focal_of(c.fov_y), target: c.target, roll: 0.0 }
}

/// client/event.rs follow_key (FUN_10020450, a path's bit-20 end point): 3 units behind us at our height, looking at
/// our body lifted 0.6 x the height, focal 350. The Vita has no model height here: 2 units (the desktop's fallback).
pub fn follow_key(pos: Vec3, face: f32) -> Key {
    let f = Vec3::new(face.cos(), 0.0, -face.sin());
    let h = 2.0;
    Key {
        eye: pos + Vec3::new(0.0, -h, 0.0) - f * 3.0,
        focal: 350.0,
        target: pos - Vec3::new(0.0, h * 0.6, 0.0),
        roll: 0.0,
    }
}

fn angle_to(a: f32, b: f32) -> f32 {
    (b - a + PI).rem_euclid(TAU) - PI
}

/// A scheduler file (0x77f0 + n, ...): raw bytes for its ops and the camera paths.
struct SchedFile {
    bytes: Vec<u8>,
    title: Option<Title>,
}

/// One scheduler op: u8 op, u8 words, u16 wait @4, u16 duration @6, then its data.
struct SOp {
    op: u8,
    wait: u16,
    ticks: u16,
    data: Vec<u8>,
}

fn sched_ops(file: &[u8], tag: &str) -> Option<Vec<SOp>> {
    let c = crate::dat::chunks(file).ok()?.into_iter().find(|c| c.kind == 0x07 && c.name() == tag)?;
    let (pay, mut p, mut out) = (c.data, 0x40, Vec::new());
    while p + 2 <= pay.len() {
        let (op, len) = (pay[p], pay[p + 1] as usize);
        if len == 0 || p + 4 * len > pay.len() {
            break;
        }
        let b = &pay[p..p + 4 * len];
        let (wait, ticks) =
            if len >= 2 { (u16::from_le_bytes([b[4], b[5]]), u16::from_le_bytes([b[6], b[7]])) } else { (0, 0) };
        out.push(SOp { op, wait, ticks, data: b.to_vec() });
        p += 4 * len;
        if op == 0 {
            break;
        }
    }
    Some(out)
}

/// A running CMoSchedularTask (FUN_10056e60): ops run when the previous op's wait is over. `actor` / `target` are
/// the VM's ids (PLAYER for us), as the VM's waits name them.
struct Sched {
    file: u32,
    tag: String,
    actor: u32,
    target: u32,
    who: [Who; 2],
    ops: Vec<SOp>,
    cursor: usize,
    next_at: f32,
    start: f32,
    /// Ticks until it is done (None = loops until stopped).
    len: Option<f32>,
    speed: f32,
}

struct Shot {
    file: Arc<SchedFile>,
    file_id: u32,
    tag: String,
    path: usize,
    start: f32,
    ticks: f32,
    /// The camera when it started (flag bit 19) and our follow camera (bit 20), FUN_1003be40.
    from: Option<Key>,
    follow: Option<Key>,
    who: [Who; 2],
    /// The frame (task +0x20) the keys are placed in, once the actors have been placed (camera_frame).
    frame: Option<Mat4>,
}

/// A bound actor as drawn while the event runs (client/event.rs Pose): the VM body, the rotation eased toward it,
/// and how far it walked this frame (the walk motion's input).
#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub pos: Vec3,
    pub yaw: f32,
    /// Horizontal distance walked over the last VM step, drawn across the tick after it.
    pub walked: f32,
    dir: f32,
    from: (Vec3, f32),
    since: f32,
}

impl Pose {
    fn new(pos: Vec3, yaw: f32) -> Pose {
        Pose { pos, yaw, walked: 0.0, dir: yaw, from: (pos, yaw), since: 1.0 }
    }

    /// Where it is drawn now: each VM step drawn across the tick after it, from where it was drawn (not retail: it
    /// draws whole ticks; at 30-60 fps a step a frame would shake against a camera path sampled every frame).
    pub fn drawn(&self) -> (Vec3, f32) {
        let t = self.since.clamp(0.0, 1.0);
        let (pos, yaw) = self.from;
        (pos.lerp(self.pos, t), yaw + angle_to(yaw, self.yaw) * t)
    }
}

/// What waits for a scheduler file the reader has not brought yet.
enum Deferred {
    Start { file: u32, tag: String, ids: (u32, u32), who: [Who; 2], param: i32 },
    Camera(crate::fx::EventCamera),
}

/// The scheduler files' reader: one thread for the stage's life. On the console a file read waits behind the
/// loaders' (ux0 is a USB stick): 8 KiB took 2.6 s on the main thread while a cutscene's models loaded (run 229).
struct Reader {
    ask: std::sync::mpsc::Sender<u32>,
    got: std::sync::mpsc::Receiver<(u32, Option<Arc<SchedFile>>)>,
}

impl Reader {
    fn new(index: Arc<DatIndex>) -> Option<Reader> {
        let (ask, rx) = std::sync::mpsc::channel::<u32>();
        let (tx, got) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("event-sched".into())
            .stack_size(256 << 10)
            .spawn(move || {
                super::sys::pin("event-sched", 0b110);
                while let Ok(id) = rx.recv() {
                    let t = std::time::Instant::now();
                    let file =
                        index.read(id).map_err(|e| log::warn!("event scheduler file {id}: {e:#}")).ok().map(|bytes| {
                            let title =
                                Title::parse(&bytes).map_err(|e| log::warn!("event scheduler file {id}: {e:#}")).ok();
                            log::info!(
                                "event scheduler file {id}: {} KiB read in {:.1?} ({} camera paths)",
                                bytes.len() / 1024,
                                t.elapsed(),
                                title.as_ref().map_or(0, |t| t.paths.len())
                            );
                            Arc::new(SchedFile { bytes, title })
                        });
                    if tx.send((id, file)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| log::warn!("event scheduler reader: {e}"))
            .ok()?;
        Some(Reader { ask, got })
    }
}

/// The staging of one event: its scheduler tasks, camera, screen fades and the drawn bodies of its actors.
pub struct Stage {
    tick: f32,
    files: HashMap<u32, Option<Arc<SchedFile>>>,
    reader: Option<Reader>,
    /// Files asked for and not here yet, and what waits for them.
    asked: HashSet<u32>,
    deferred: Vec<Deferred>,
    scheds: Vec<Sched>,
    shot: Option<Shot>,
    /// Op 0x0f: the scene colour multiply, 2 * RGB / 255 (0x80 = 1.0): from, to, start tick, length.
    fade: ([f32; 3], [f32; 3], f32, f32),
    /// Op 0x51: the level over everything, scene and windows, as the fade.
    level: ([f32; 3], [f32; 3], f32, f32),
    /// Op 0x72: the flash colour (RGBA / 255) from the last one's target; op 0x0e: the feedback blur (RGB, alpha,
    /// zoom), and how many have started (a new one restarts the capture). From, to, start tick, length.
    flash: ([f32; 4], [f32; 4], f32, f32),
    blur: ([f32; 5], [f32; 5], f32, f32),
    blur_starts: u32,
    /// Op 0x10 (the runner's, or an effect task's): the last frame held and faded out: start tick, length; `cross_new`
    /// until the renderer has held it.
    cross: Option<(f32, f32)>,
    cross_new: bool,
    fx_crosses: Vec<f32>,
    /// Op 0x46's camera mode: free (true, ours) until the script takes it (false).
    pub camera_free: bool,
    /// Op 0x34 / 0x35: the scene (area) the script asks for; the world swaps it in (World::switch_area). The op
    /// waits (Busy::Op) until the swap is done.
    pub area_want: Option<u16>,
    pub area_busy: bool,
    /// Op 0x75 (FUN_10178900 from an event): sub 0 loads the area's interior id (0 unloads), sub 2 tells the
    /// server (0x0F2 state 2); `sub_busy` while the load asked runs (the op waits).
    pub sub_asks: Vec<(u8, u32)>,
    pub sub_busy: bool,
    /// The event's audio for the world's sound (client/event.rs): op 0x5c music slots (slot, track, volume), music
    /// fades (ops 0x5c 0xa0 / 0xa1, 0x5d: volume, ticks), 0x5c 0xb1 the track again, Effect::Volume (mask, level,
    /// ticks) on the effect / ambient / music groups.
    pub music_slots: Vec<(u16, u16, u16)>,
    pub music_fades: Vec<(i32, i32)>,
    pub music_restart: bool,
    pub volumes: Vec<(i32, f32, f32)>,
    /// The music is changing (op 0x9a waits on it), from the sound each frame.
    pub music_changing: bool,
    /// Ops 0x77 / 0xa9 (and scheduler op 0x7d): the clock held at this minute while the event runs; 0x78 / 0xc9 let
    /// it run again (client/event.rs HeldClock; the day the ops also hold is not used here).
    pub clock: Option<f32>,
    /// Op 0x77's weather, in force while the event runs (client/event.rs st.weather); `weather_set` asks the world to
    /// switch the effects to it at once, `weather_back` (op 0x78) to the server's.
    pub weather: Option<u16>,
    pub weather_set: bool,
    pub weather_back: bool,
    /// Op 0xae 0 (and scheduler op 0x7c without a held weather): weather blended in over seconds, kept after the end.
    pub weather_blends: Vec<(u16, f32)>,
    /// Op 0xab 9 / 10: the weather density held at full whatever the setting (until the next zone load).
    pub weather_full: bool,
    /// Event motions for the world to play (ops 0x2c / 0x5b / 0x66: World::event_motions), the actor's latest only.
    pub motions: Vec<EvMotion>,
    /// Op 0x6b: an actor's standing motion while the event runs.
    pub idles: Vec<(u32, String)>,
    /// Op 0x5f 2 / 0xc1: an actor's event motion stops and its files go.
    pub motion_stops: Vec<u32>,
    /// Filled by the world each frame: actors whose event scheduler `name` is loading or still playing (op 0x53).
    pub motion_busy: HashMap<u32, String>,
    /// Bound actors the script hides (ops 0x22 / 0x4e with 1, 0x90; +0x120 bit 17), from the start those the server
    /// had hidden.
    pub hidden: HashSet<u32>,
    /// Bound actors' model alpha (0x80 = opaque) and op 0x6c's fades toward a target: (target, step a tick, ticks
    /// left; FUN_100b5800 / actmotion.rs Fade).
    pub alpha: HashMap<u32, f32>,
    pub fades: HashMap<u32, (f32, f32, f32)>,
    /// Op 0x46 sub 1: the status icons hidden until the event ends.
    pub buffs_hidden: bool,
    /// Bound actors' drawn bodies, by world id (ours by our id).
    pub poses: HashMap<u32, Pose>,
    /// Ops 0x36 / 0x37 this tick: the next sync places these at once.
    pub snap: HashSet<u32>,
    /// Effect tasks of the event's schedulers to start / stop (the world hands them to the effects).
    pub fx_starts: Vec<(u32, u32, Who, Who)>,
    pub fx_stops: Vec<(u32, u32, Who, Who)>,
    /// Camera paths the effect tasks asked for, started at the next advance.
    fx_shots: Vec<(Arc<SchedFile>, u32, String, String, f32, [Who; 2])>,
    /// The camera drawn last frame and our follow camera now (the paths' bit-19 / bit-20 ends).
    pub last: Option<Cam>,
    pub follow: Option<Key>,
}

/// An event motion op (client/event.rs Effect::Motion): `name` from the actor's schedulers once `files` (bank 0 / 1
/// motion files: dat::motionfile) are in; an empty name only loads them.
#[derive(Clone, Debug)]
pub struct EvMotion {
    pub id: u32,
    pub op: u8,
    pub file: i32,
    pub name: String,
    pub since: std::time::Instant,
}

impl Default for Stage {
    fn default() -> Self {
        Stage {
            tick: 0.0,
            files: HashMap::new(),
            reader: None,
            asked: HashSet::new(),
            deferred: Vec::new(),
            scheds: Vec::new(),
            shot: None,
            fade: ([1.0; 3], [1.0; 3], 0.0, 0.0),
            level: ([1.0; 3], [1.0; 3], 0.0, 0.0),
            flash: ([0.0; 4], [0.0; 4], 0.0, 0.0),
            blur: ([0.0; 5], [0.0; 5], 0.0, 0.0),
            blur_starts: 0,
            cross: None,
            cross_new: false,
            fx_crosses: Vec::new(),
            camera_free: true,
            area_want: None,
            area_busy: false,
            sub_asks: Vec::new(),
            sub_busy: false,
            music_slots: Vec::new(),
            music_fades: Vec::new(),
            music_restart: false,
            volumes: Vec::new(),
            music_changing: false,
            clock: None,
            weather: None,
            weather_set: false,
            weather_back: false,
            weather_blends: Vec::new(),
            weather_full: false,
            motions: Vec::new(),
            idles: Vec::new(),
            motion_stops: Vec::new(),
            motion_busy: HashMap::new(),
            hidden: HashSet::new(),
            alpha: HashMap::new(),
            fades: HashMap::new(),
            buffs_hidden: false,
            poses: HashMap::new(),
            snap: HashSet::new(),
            fx_starts: Vec::new(),
            fx_stops: Vec::new(),
            fx_shots: Vec::new(),
            last: None,
            follow: None,
        }
    }
}

impl Stage {
    /// A scheduler file if it is here; if not, asked of the reader (None until it comes: the caller defers).
    fn file(&mut self, index: &Arc<DatIndex>, id: u32) -> Option<Option<Arc<SchedFile>>> {
        if let Some(f) = self.files.get(&id) {
            return Some(f.clone());
        }
        if self.reader.is_none() {
            self.reader = Reader::new(index.clone());
        }
        match &self.reader {
            Some(r) => {
                if self.asked.insert(id) && r.ask.send(id).is_err() {
                    self.asked.remove(&id);
                }
                None
            }
            // No thread to read with: on this one, as before.
            None => {
                let f = index.read(id).ok().map(|bytes| {
                    let title = Title::parse(&bytes).ok();
                    Arc::new(SchedFile { bytes, title })
                });
                self.files.insert(id, f.clone());
                Some(f)
            }
        }
    }

    /// A zone change: the scheduler files kept so far go (read again when an event wants them).
    pub fn forget_files(&mut self) {
        self.files.clear();
        self.files.shrink_to_fit();
    }

    /// The reader's files in; what waited for them runs (at the tick they came: retail also loads before playing).
    fn take_files(&mut self, index: &Arc<DatIndex>) {
        let mut came = false;
        while let Some(Ok((id, f))) = self.reader.as_ref().map(|r| r.got.try_recv()) {
            self.asked.remove(&id);
            self.files.insert(id, f);
            came = true;
        }
        if !came {
            return;
        }
        for d in std::mem::take(&mut self.deferred) {
            match d {
                Deferred::Start { file, tag, ids, who, param } => self.begin(index, file, tag, ids, who, param),
                Deferred::Camera(c) => self.fx_camera(index, &c),
            }
        }
    }

    /// Effect::Scheduler (client/event.rs): the task's effects side to the effects, its camera / fade ops here.
    /// `who` are the world's actors for `actor` / `target`.
    pub fn start(&mut self, index: &Arc<DatIndex>, file: u32, tag: String, ids: (u32, u32), who: [Who; 2], param: i32) {
        self.fx_starts.push((file, u32::from_le_bytes(crate::dat::generator::fourcc(&tag)), who[0], who[1]));
        // A start again before the file came replaces the waiting one, as a running one is replaced.
        self.deferred.retain(
            |d| !matches!(d, Deferred::Start { file: f, tag: t, ids: i, .. } if *f == file && *t == tag && *i == ids),
        );
        self.begin(index, file, tag, ids, who, param);
    }

    fn begin(&mut self, index: &Arc<DatIndex>, file: u32, tag: String, ids: (u32, u32), who: [Who; 2], param: i32) {
        let t = std::time::Instant::now();
        let (actor, target) = ids;
        let f = match self.file(index, file) {
            Some(Some(f)) => f,
            Some(None) => return,
            None => {
                self.deferred.push(Deferred::Start { file, tag, ids, who, param });
                return;
            }
        };
        let Some(ops) = sched_ops(&f.bytes, &tag) else {
            log::warn!("event: no scheduler {tag} in {file}");
            return;
        };
        let total: f32 = ops.iter().map(|o| o.wait as f32).sum();
        let len = crate::event_vm::scheduler_ticks(&f.bytes, &tag, param);
        let speed = match (param, len) {
            (p, Some(l)) if p > 1 && total > 0.0 => l / total,
            _ => 1.0,
        };
        let now = self.tick;
        self.scheds.retain(|x| !(x.file == file && x.tag == tag && x.actor == actor && x.target == target));
        self.scheds.push(Sched { file, tag, actor, target, who, ops, cursor: 0, next_at: now, start: now, len, speed });
        self.advance();
        if t.elapsed().as_secs_f32() > 0.01 {
            log::info!("event scheduler {file} start took {:.1?}", t.elapsed());
        }
    }

    pub fn stop(&mut self, file: u32, tag: &str, ids: (u32, u32), who: [Who; 2]) {
        let (actor, target) = ids;
        self.deferred.retain(
            |d| !matches!(d, Deferred::Start { file: f, tag: t, ids: i, .. } if *f == file && t == tag && *i == ids),
        );
        self.fx_stops.push((file, u32::from_le_bytes(crate::dat::generator::fourcc(tag)), who[0], who[1]));
        self.scheds.retain(|x| !(x.file == file && x.tag == tag && x.actor == actor && x.target == target));
        self.end_shot(|s| s.file_id == file && s.tag == tag);
    }

    /// The VM's wait on a scheduler (Busy::Scheduler).
    pub fn running(&self, file: u32, tag: &str, actor: u32, target: u32) -> bool {
        self.scheds.iter().any(|s| s.file == file && s.tag == tag && s.actor == actor && s.target == target)
            || self.deferred.iter().any(|d| {
                matches!(d, Deferred::Start { file: f, tag: t, ids, .. } if *f == file && t == tag && *ids == (actor, target))
            })
    }

    /// Op 0x46: sub 1 gives the camera back (and puts it behind us), sub 0 takes it; giving it back ends a shot.
    pub fn set_camera(&mut self, free: bool) {
        self.camera_free = free;
        if free {
            self.shot = None;
        }
    }

    /// An effect task's camera op (fx EventCamera), played from the next advance.
    pub fn fx_camera(&mut self, index: &Arc<DatIndex>, c: &crate::fx::EventCamera) {
        let four = |v: [u8; 4]| String::from_utf8_lossy(&v).trim_end_matches('\0').to_string();
        let got = self.file(index, c.file);
        if got.is_none() {
            self.deferred.push(Deferred::Camera(c.clone()));
        }
        if let Some(Some(f)) = got {
            self.fx_shots.push((f, c.file, four(c.tag), four(c.path.to_le_bytes()), c.ticks.max(1.0), c.who));
        }
    }

    /// An effect task's screen op: 0x0f the multiply, 0x51 the level (the flash and blur are not drawn yet).
    pub fn fx_op(&mut self, code: u8, c: [u8; 4], zoom: f32, ticks: f32) {
        let m = [c[0], c[1], c[2]].map(|v| v as f32 * 2.0 / 255.0);
        let f = |v: u8| v as f32 / 255.0;
        let now = self.tick;
        match code {
            0x0f => {
                log::info!("event fade to {m:?} over {ticks} ticks");
                self.fade = (self.lerp(self.fade), m, now, (ticks - 1.0).max(0.0))
            }
            0x51 => self.level = (self.lerp(self.level), m, now, (ticks - 1.0).max(0.0)),
            0x72 => {
                log::info!("event flash {c:?} over {ticks} ticks");
                self.flash = (self.flash.1, c.map(f), now, (ticks - 1.0).max(0.0))
            }
            0x0e => {
                log::info!("event blur {c:?} zoom {zoom} over {ticks} ticks");
                self.blur = (self.blur.1, [f(c[0]), f(c[1]), f(c[2]), f(c[3]), zoom], now, ticks.max(0.0));
                self.blur_starts += 1;
            }
            _ => {}
        }
    }

    /// A zone change: the screen back to normal (the desktop's `world.screen = Default::default()` at zone-in). An
    /// event that faded the scene out (op 0x0f) and zoned us before its fade back (the Cavernous Maw's warp to
    /// Abyssea) left the multiply at black for every zone after: the world drawn black under the HUD.
    pub fn clear_screen(&mut self) {
        let d = Stage::default();
        (self.fade, self.level, self.flash, self.blur) = (d.fade, d.level, d.flash, d.blur);
        (self.cross, self.cross_new) = (None, false);
        self.fx_crosses.clear();
    }

    /// Op 0x10 in an event's effect task: a crossfade over `ticks`.
    pub fn fx_cross(&mut self, ticks: f32) {
        self.fx_crosses.push(ticks.max(1.0));
    }

    /// client/event.rs flash: the flash quad's colour (alpha doubled) when its RGB is not 0; `add` = the effect
    /// elements' flash this frame, added saturating.
    pub fn flash(&self, add: [u8; 3]) -> Option<[f32; 4]> {
        let c = self.lerp(self.flash);
        let own = c[..3].iter().any(|v| *v * 255.0 >= 0.5);
        let a = if own { (2.0 * c[3]).min(1.0) } else { 1.0 };
        let rgb: [f32; 3] = std::array::from_fn(|k| (c[k] + add[k] as f32 / 255.0).min(1.0));
        (rgb.iter().any(|v| *v * 255.0 >= 0.5)).then(|| [rgb[0], rgb[1], rgb[2], a])
    }

    /// The feedback blur while its alpha is not 0: (RGB, alpha doubled, zoom, start count).
    pub fn blur(&self) -> Option<([f32; 3], f32, f32, u32)> {
        let b = self.lerp(self.blur);
        (b[3] * 255.0 >= 0.5).then(|| ([b[0], b[1], b[2]], (2.0 * b[3]).min(1.0), b[4], self.blur_starts))
    }

    /// The crossfade's held frame alpha (remaining / total) and whether it starts this frame.
    pub fn cross(&mut self) -> (Option<f32>, bool) {
        let a = self.cross.map(|(start, len)| 1.0 - (self.tick - start) / len.max(1.0)).filter(|a| *a > 0.0);
        if a.is_none() {
            self.cross = None;
        }
        (a.map(|a| a.min(1.0)), std::mem::take(&mut self.cross_new) && a.is_some())
    }

    fn end_shot(&mut self, matches: impl Fn(&Shot) -> bool) {
        let now = self.tick;
        if let Some(s) = self.shot.as_mut().filter(|s| matches(s)) {
            s.ticks = (now - s.start).max(0.0);
        }
    }

    /// Op 0xb0 (FUN_1003bd70): the camera task playing path `name` ends.
    pub fn stop_path(&mut self, name: &str) {
        let paths = |s: &Shot| s.file.title.as_ref().and_then(|t| t.paths.get(s.path)).map(|p| p.name.clone());
        self.end_shot(|s| paths(s).is_some_and(|p| p == name));
    }

    fn shot_live(&self) -> bool {
        self.shot.as_ref().is_some_and(|s| self.tick - s.start < s.ticks)
    }

    fn lerp<const N: usize>(&self, (from, to, start, len): ([f32; N], [f32; N], f32, f32)) -> [f32; N] {
        let t = if len <= 0.0 { 1.0 } else { ((self.tick - start) / len).clamp(0.0, 1.0) };
        std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
    }

    /// The scene multiply now (1.0 = unchanged): op 0x0f's colour times op 0x51's level.
    pub fn multiply(&self) -> [f32; 3] {
        let (f, l) = (self.lerp(self.fade), self.lerp(self.level));
        std::array::from_fn(|i| f[i] * l[i])
    }

    /// Op 0x51's level for the windows (the mean of its RGB).
    pub fn ui_level(&self) -> f32 {
        let l = self.lerp(self.level);
        ((l[0] + l[1] + l[2]) / 3.0).clamp(0.0, 1.0)
    }

    /// The scene and windows are back to normal: nothing left to draw over them.
    pub fn plain(&self) -> bool {
        self.multiply().iter().all(|v| (*v - 1.0).abs() < 1.0 / 255.0)
    }

    /// The frame's ticks pass, then the scheduler ops due run.
    pub fn step(&mut self, index: &Arc<DatIndex>, ticks: f32) {
        self.tick += ticks;
        // Actor fades (actmotion.rs Fade::tick): the target once the ticks are used up.
        self.fades.retain(|id, (target, step, left)| {
            *left -= ticks;
            let a = self.alpha.entry(*id).or_insert(128.0);
            if *left < 0.0 {
                *a = *target;
                false
            } else {
                *a += *step * ticks;
                true
            }
        });
        self.take_files(index);
        self.advance();
    }

    /// client/event.rs Screen::advance: the scheduler ops due by now, 0x04 camera path, 0x0f fade, 0x51 level,
    /// 0xb0 path end (0x10 crossfade not yet: it needs the last frame kept).
    fn advance(&mut self) {
        let now = self.tick;
        let (mut shot, mut fade, mut level, mut stops) = (None, None, None, Vec::new());
        let mut cross = None;
        for s in &mut self.scheds {
            while s.cursor < s.ops.len() && now >= s.next_at {
                let op = &s.ops[s.cursor];
                s.cursor += 1;
                let at = s.next_at;
                match op.op {
                    0x04 if op.data.len() >= 12 => {
                        let name = String::from_utf8_lossy(&op.data[8..12]).trim_end_matches('\0').to_string();
                        shot = Some((s.file, s.tag.clone(), name, at, op.ticks.max(1) as f32 * s.speed, s.who));
                    }
                    0x0f if op.data.len() >= 12 => {
                        let c = &op.data[8..12];
                        let m = [c[0], c[1], c[2]].map(|v| v as f32 * 2.0 / 255.0);
                        fade = Some((m, at, (op.ticks as f32 * s.speed - 1.0).max(0.0)));
                    }
                    0x51 if op.data.len() >= 12 => {
                        let c = &op.data[8..12];
                        let m = [c[0], c[1], c[2]].map(|v| v as f32 * 2.0 / 255.0);
                        level = Some((m, at, (op.ticks as f32 * s.speed - 1.0).max(0.0)));
                    }
                    0x10 => cross = Some((at, (op.ticks as f32 * s.speed).max(1.0))),
                    0xb0 if op.data.len() >= 12 => {
                        stops.push(String::from_utf8_lossy(&op.data[8..12]).trim_end_matches('\0').to_string())
                    }
                    _ => {}
                }
                s.next_at = at + op.wait as f32 * s.speed;
            }
        }
        let (from, follow) = (self.last.map(key_of), self.follow);
        if let Some((file, tag, name, at, ticks, who)) = shot
            && let Some(Some(f)) = self.files.get(&file).cloned()
            && let Some(path) = f.title.as_ref().and_then(|t| t.paths.iter().position(|p| p.name == name))
        {
            log::info!("event camera {tag}: path {name}, {ticks} ticks");
            self.shot =
                Some(Shot { file: f, file_id: file, tag, path, start: at, ticks, from, follow, who, frame: None });
        }
        for name in stops {
            self.stop_path(&name);
        }
        for len in std::mem::take(&mut self.fx_crosses) {
            cross = Some((now, len));
        }
        if let Some((at, len)) = cross {
            log::info!("event crossfade over {len} ticks");
            self.cross = Some((at, len));
            self.cross_new = true;
        }
        for (f, file_id, tag, name, ticks, who) in std::mem::take(&mut self.fx_shots) {
            let Some(path) = f.title.as_ref().and_then(|t| t.paths.iter().position(|p| p.name == name)) else {
                continue;
            };
            log::info!("event camera {tag} (effect task): path {name}, {ticks} ticks");
            self.shot = Some(Shot { file: f, file_id, tag, path, start: now, ticks, from, follow, who, frame: None });
        }
        if let Some((to, at, ticks)) = fade {
            log::info!("event fade to {to:?} over {ticks} ticks");
            self.fade = (self.lerp(self.fade), to, at, ticks);
        }
        if let Some((to, at, ticks)) = level {
            self.level = (self.lerp(self.level), to, at, ticks);
        }
        let tick = self.tick;
        self.scheds.retain(|s| s.len.is_none_or(|l| tick - s.start <= l + 1.0));
    }

    /// client/event.rs camera_frame: once the actors are placed, the running path's frame on its scheduler's
    /// actors; one key takes it afresh, more move it toward the actors by flags byte 1 / 255 a frame.
    pub fn camera_frame(&mut self, effects: &crate::fx::Effects, actors: &dyn crate::fx::Actors, ticks: f32) {
        let Some(s) = self.shot.as_mut() else { return };
        let Some(path) = s.file.title.as_ref().and_then(|t| t.paths.get(s.path)).filter(|p| framed(p)) else { return };
        let Some(fresh) = effects.camera_frame(path.attach, s.who, actors) else { return };
        let b = ((path.flags >> 8) & 0xff) as f32 / 255.0;
        s.frame = Some(match s.frame {
            Some(m) if path.keys.len() > 1 && b > 0.0 => {
                let k = 1.0 - (1.0 - b).powf(ticks / 2.0);
                Mat4::from_cols_array(&std::array::from_fn(|i| {
                    let (a, f) = (m.to_cols_array()[i], fresh.to_cols_array()[i]);
                    a + (f - a) * k
                }))
            }
            Some(m) if path.keys.len() > 1 => m,
            _ => fresh,
        });
    }

    /// client/event.rs camera: the scheduler's path while it runs; without one the camera holds where it was while
    /// the script has it (None: ours).
    pub fn camera(&self) -> Option<Cam> {
        if !self.shot_live() {
            return if self.camera_free { None } else { self.last };
        }
        let s = self.shot.as_ref()?;
        let path = s.file.title.as_ref()?.paths.get(s.path).filter(|p| !p.keys.is_empty())?;
        let k = sample_from(path, (self.tick - s.start) / s.ticks, s.from, s.follow);
        let (eye, target) = match (framed(path), s.frame) {
            (false, _) => (k.eye, k.target),
            (true, Some(m)) => (m.transform_point3(k.eye), m.transform_point3(k.target)),
            (true, None) => return self.last,
        };
        Some(Cam { eye, target, up: crate::dat::title::up_of(eye, target, k.roll), fov_y: fov_y(k.focal) })
    }

    /// client/event.rs sync: each bound actor's body from the VM, drawn across the next tick; the rotation eased
    /// toward where it walks, or to the body's direction standing. `me` is our world id (the VM's PLAYER).
    pub fn sync<'a>(&mut self, bodies: impl Iterator<Item = (u32, &'a crate::event_vm::Body)>, me: u32, ticks: f32) {
        for (a, b) in bodies {
            let id = if a == PLAYER { me } else { a };
            let p = Vec3::from(b.pos);
            let snap = self.snap.remove(&id);
            let pose = self.poses.entry(id).or_insert(Pose::new(p, b.dir));
            let step = p - pose.pos;
            let flat = Vec3::new(step.x, 0.0, step.z).length();
            let placed = snap || step.length() > 2.0 * ticks.max(1.0);
            let now = pose.drawn();
            pose.from = if placed { (p, now.1) } else { now };
            pose.since = 0.0;
            pose.pos = p;
            let moving = flat >= 0.01 * ticks.max(1e-3);
            let want = if moving { (-step.z).atan2(step.x) } else { b.dir };
            if snap {
                (pose.yaw, pose.from.1) = (b.dir, b.dir);
            } else {
                pose.yaw += angle_to(pose.yaw, want) * (1.0 - (1.0f32 - 0.125).powf(ticks));
            }
            pose.walked = if placed { 0.0 } else { flat };
            pose.dir = b.dir;
        }
    }

    /// A frame drawn: the poses' tick goes on.
    pub fn drawn(&mut self, ticks: f32) {
        for p in self.poses.values_mut() {
            p.since += ticks;
        }
    }

    /// The pose of `id` and how far it walked this frame (its last step's distance a tick times the frame's ticks,
    /// while that step is the latest one drawn).
    pub fn pose(&self, id: u32, ticks: f32) -> Option<(Vec3, f32, f32)> {
        let p = self.poses.get(&id)?;
        let (pos, yaw) = p.drawn();
        Some((pos, yaw, if p.since <= ticks + 1.0 { p.walked * ticks } else { 0.0 }))
    }
}

/// FUN_1003d220: paths of 2 points (with bits 19 / 20) are lerped in the world; one key and 3 or more points are
/// placed in the frame.
fn framed(p: &crate::dat::title::CameraPath) -> bool {
    p.keys.len()
        + (p.flags & crate::dat::title::FROM_CURRENT != 0) as usize
        + (p.flags & crate::dat::title::TO_FOLLOW != 0) as usize
        != 2
}
