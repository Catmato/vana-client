//! The title screen's 3-D backdrop, as the desktop's client/flyover.rs: one random field movie (mov1..mov8 of file
//! 23's "loop") played behind the login form and the title menu, with its camera paths, fades, clock, weather and
//! environment ops and the zone's effects (as the desktop's LobbyFx: auto-start generators and the weather's, the sea
//! and clouds among them); the next movie of the pass follows. Silent: retail plays no zone sounds there (user), so
//! the effects' sound commands are dropped. Not on the Vita yet: op 0x0e's blur, op 0x10's crossfade (a cut here).

use super::select3d::{self, Gl};
use crate::client::ground::Ground;
use crate::dat::title::{Op, TITLE_FILE, Title, fov_y, hour_of, sample, up_of};
use crate::dat::weather::{Env, ZoneWeather};
use crate::dat::zone::{self, Keys, ZoneScene};
use crate::dat::{DatIndex, chunks};
use crate::render;
use crate::render::zone::ZoneGpu;
use anyhow::{Context, Result};
use glam::Vec3;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// A parsed movie: its ops, camera paths and zone; loaded off the main thread.
pub struct Data {
    title: Title,
    ops: Vec<Op>,
    scene: ZoneScene,
    /// The zone's collision, for the camera list under the movie camera.
    ground: Ground,
    weather: Option<ZoneWeather>,
    /// The title DAT's 0x2f blocks that op 0x7e applies.
    envs: Vec<(String, Env)>,
    /// The rest of this pass of "loop", played next.
    rest: Vec<String>,
    zone: u32,
    name: String,
    /// DAT 0 and the zone's effect library (None: no effects, logged).
    fx: Option<(crate::fx::lib::Library, crate::fx::lib::Library)>,
}

impl Data {
    /// The next movie of "loop": `queue`'s first, or a new pass's (`enabled`: the content bits op 0xaf tests).
    /// `stop`: the lobby has moved on (checked between the reads: the one under way finishes).
    pub fn load_next(
        index: &DatIndex,
        keys: &Keys,
        queue: Vec<String>,
        enabled: u32,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<Self> {
        let go = || -> Result<()> {
            anyhow::ensure!(!stop.load(std::sync::atomic::Ordering::Relaxed), "abandoned");
            Ok(())
        };
        let mut q = queue;
        if q.is_empty() {
            let title = Title::parse(&index.read(TITLE_FILE)?)?;
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64 | 1);
            q = title.playlist(enabled, |n| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % n.max(1) as u64) as u32
            });
        }
        anyhow::ensure!(!q.is_empty(), "loop plays no movie");
        let movie = q.remove(0);
        let t = std::time::Instant::now();
        let file = index.read(TITLE_FILE)?;
        let title = Title::parse(&file)?;
        let envs = chunks(&file)?
            .into_iter()
            .filter(|c| c.kind == 0x2f)
            .filter_map(|c| Env::parse(c.data).map(|e| (c.name(), e)))
            .collect();
        go()?;
        let ops = title.scheduler(&movie)?.to_vec();
        let zone_of = |ops: &[Op]| ops.iter().find_map(|o| if let Op::Zone(z) = o { Some(*z) } else { None });
        let zone = zone_of(&ops)
            .or_else(|| title.scheduler("main").ok().and_then(zone_of))
            .with_context(|| format!("{movie} loads no zone"))?;
        go()?;
        let zone_file = index.read(zone::file_id(zone))?;
        go()?;
        let mut scene = zone::load_scene(keys, &zone_file)?;
        go()?;
        let weather = ZoneWeather::parse(&zone_file).ok();
        let lib = crate::fx::lib::Library::load;
        let fx = index
            .read(0)
            .and_then(|g| Ok((lib(0, g)?, lib(zone::file_id(zone), zone_file)?)))
            .map_err(|e| log::warn!("title flyover {movie}: effects: {e:#}"))
            .ok();
        go()?;
        let ground = match scene.collision.take() {
            Some(c) => Ground::from_collision_owned(c, &scene.light_keys),
            None => Ground::build(&scene),
        };
        log::info!(
            "title flyover {movie}: zone {zone}, {} ops, loaded in {:.2?}; {}",
            ops.len(),
            t.elapsed(),
            super::heap_line()
        );
        Ok(Self { title, ops, scene, ground, weather, envs, rest: q, zone, name: movie, fx })
    }
}

#[derive(Clone, Copy)]
struct Shot {
    path: usize,
    start: f32,
    ticks: f32,
}

pub struct Movie {
    data: Data,
    zone: Option<ZoneGpu>,
    /// Movie clock in ticks (1/60 s), when the next op runs, and the op cursor.
    tick: f32,
    next_at: f32,
    cursor: usize,
    shot: Option<Shot>,
    /// Colour multiply (1.0 per channel = unchanged): from, to, start tick, length.
    fade: ([f32; 3], [f32; 3], f32, f32),
    /// Lighting state: clock (minutes), weather tag, and an op 0x7e override.
    minute: f32,
    weather: String,
    env: Option<Env>,
    cam_list: u32,
    effects: Option<crate::fx::Effects>,
    pub done: bool,
}

impl Movie {
    pub fn new(mut data: Data, index: &Arc<DatIndex>, keys: &Arc<Keys>) -> Self {
        let effects = data.fx.take().map(|(global, zone)| {
            let mut fx = crate::fx::Effects::new();
            fx.set_keys(keys.clone());
            fx.set_index(index.clone());
            fx.hollow_kinds = vec![0x29, 0x2a, 0x2b];
            // As the world's (vita/world.rs new_effects): far generators run less often.
            fx.far_every = 4;
            fx.mid_every = (2, 30.0);
            fx.set_global(global);
            fx.load_zone(zone);
            fx.set_weather("suny", 0.0);
            fx.reg.aspect = render::W as f32 / render::H as f32;
            fx
        });
        Self {
            effects,
            data,
            zone: None,
            tick: 0.0,
            next_at: 0.0,
            cursor: 0,
            shot: None,
            fade: ([0.0; 3], [0.0; 3], 0.0, 0.0),
            // The lobby clock starts at 12:30 (FUN_1023b3f0).
            minute: 12.5 * 60.0,
            weather: "suny".into(),
            env: None,
            cam_list: 0,
            done: false,
        }
    }

    /// The rest of this pass, for the next movie.
    pub fn rest(&self) -> Vec<String> {
        self.data.rest.clone()
    }

    /// Runs the ops due by now (each op waits its `wait` ticks before the next one starts).
    pub fn advance(&mut self, dt: f32) {
        self.tick += dt * 60.0;
        while !self.done && self.tick >= self.next_at {
            let Some(op) = self.data.ops.get(self.cursor).cloned() else {
                self.done = true;
                break;
            };
            self.cursor += 1;
            let now = self.next_at;
            match op {
                Op::Camera { path, wait, ticks } => {
                    if let Some(i) = self.data.title.paths.iter().position(|p| p.name == path) {
                        self.shot = Some(Shot { path: i, start: now, ticks: ticks.max(1) as f32 });
                    }
                    self.next_at = now + wait as f32;
                }
                Op::Fade { rgba, wait, ticks } => {
                    let to = [rgba[0], rgba[1], rgba[2]].map(|c| c as f32 / 128.0);
                    self.fade = (self.fade_colour(), to, now, ticks as f32);
                    self.next_at = now + wait as f32;
                }
                Op::Blur { wait, .. } | Op::Crossfade { wait, .. } => self.next_at = now + wait as f32,
                Op::Time(t) => self.minute = hour_of(t) * 60.0,
                Op::Env(name) => self.env = self.data.envs.iter().find(|e| e.0 == name).map(|e| e.1),
                Op::Weather { tag, .. } => {
                    if let Some(fx) = &mut self.effects {
                        fx.set_weather(&tag, 0.0);
                    }
                    self.weather = tag;
                    self.env = None;
                }
                Op::Other(0) if self.cursor > 1 => self.done = true,
                _ => {}
            }
        }
    }

    fn fade_colour(&self) -> [f32; 3] {
        let (from, to, start, len) = self.fade;
        let t = if len <= 0.0 { 1.0 } else { ((self.tick - start) / len).clamp(0.0, 1.0) };
        [0, 1, 2].map(|i| from[i] + (to[i] - from[i]) * t)
    }

    /// How dark the fade makes the scene now (0 = not at all): drawn as black over it.
    pub fn dim(&self) -> f32 {
        let f = self.fade_colour();
        (1.0 - (f[0] + f[1] + f[2]) / 3.0).clamp(0.0, 1.0)
    }

    /// The current camera on its path: eye, target, up, fov_y.
    fn camera(&self) -> Option<(Vec3, Vec3, Vec3, f32)> {
        let s = self.shot?;
        let path = &self.data.title.paths[s.path];
        if path.keys.is_empty() {
            return None;
        }
        let k = sample(path, (self.tick - s.start) / s.ticks);
        Some((k.eye, k.target, up_of(k.eye, k.target, k.roll), fov_y(k.focal)))
    }

    fn env(&self) -> Env {
        let env = self.env.or_else(|| self.data.weather.as_ref().and_then(|w| w.at(&self.weather, self.minute)));
        Env::scene(env, None)
    }

    fn atmos(&self) -> crate::render::zone::Atmos {
        select3d::atmos_of(self.env(), self.data.zone, self.minute)
    }

    /// The clear colour for render::begin_frame (black before the first camera).
    pub fn clear(&self) -> [f32; 3] {
        if self.shot.is_none() { [0.0; 3] } else { self.atmos().clear }
    }

    /// The zone through the movie camera, after render::begin_frame. False: nothing drawn (no camera yet).
    pub fn draw(&mut self, gl: &mut Gl, fx_gl: &mut crate::render::effects::EffectsGl, dt: f32) -> bool {
        let Some((eye, target, up, fov)) = self.camera() else { return false };
        if self.zone.is_none() {
            let t = std::time::Instant::now();
            self.zone = Some(ZoneGpu::upload(&self.data.scene));
            self.data.scene.meshes = Vec::new();
            self.data.scene.textures = Vec::new();
            self.data.scene.placements = Vec::new();
            log::info!("title flyover {}: on the GPU in {:.2?}; {}", self.data.name, t.elapsed(), super::heap_line());
        }
        let atmos = self.atmos();
        let far = if atmos.reach > 0.0 { atmos.reach } else { 1000.0 };
        let aspect = render::W as f32 / render::H as f32;
        let proj = glam::camera::rh::proj::opengl::perspective(fov, aspect, render::NEAR, far);
        let vp = proj * glam::camera::rh::view::look_at_mat4(eye, target, up);
        if let Some(rings) = &atmos.sky {
            gl.sky.draw(&vp, eye, far * 0.9, rings);
        }
        // The lobby probes under its camera each frame and puts that camera list in force (FUN_101829c0 /
        // FUN_1017a960), as the world does: a zone placing a detailed mesh and a stand-in at one spot draws both
        // without it.
        // As the desktop's flyover: the list under the eye, none (all drawn) where the floor names none: holding the
        // last one left a camera high over Pashhow with no ground drawn (console run 409 shots 9-10).
        self.cam_list = self.data.ground.camera_list(eye);
        let none = |_: u32, _: usize| None;
        if let Some(z) = &self.zone {
            z.draw(&gl.progs, &vp, eye, None, self.cam_list, &none, &atmos, &HashMap::new(), None, &HashMap::new());
        }
        let env = self.env();
        if let Some(fx) = &mut self.effects {
            let view = glam::camera::rh::view::look_at_mat4(eye, target, up);
            let mut view_rot = view;
            view_rot.w_axis = glam::Vec4::W;
            let f = crate::fx::Frame {
                dt: (dt * 60.0).max(1e-3),
                seconds: dt,
                dayfrac: self.minute / 1440.0,
                view,
                view_rot,
                eye,
                draw_distance: if atmos.reach > 0.0 { atmos.reach } else { 2000.0 },
                area_light: Vec3::ONE,
                focal: 192.0 / (fov * 0.5).tan(),
                moon_phase: 0,
                weekday: 0,
            };
            fx.tick(&f, &crate::fx::NoActors);
            // No zone sounds on the title screen (retail's, per the user).
            fx.sound_cmds.clear();
            let k = crate::dat::weather::clipping(
                env.draw_dist,
                crate::dat::weather::clipping_factor(25),
                self.data.zone as u16,
            )
            .1;
            let l = crate::dat::weather::Lighting::from_env_k(&env, self.minute, k);
            fx_gl.light = Some((l.dir, l.diffuse, l.ambient));
            fx_gl.update(fx, &f);
            fx_gl.draw(fx, &proj, atmos.fog, atmos.fog_range, false);
        }
        true
    }
}

/// The movie playing, the next one loading, and the queue of this pass.
pub struct Flyover {
    movie: Option<Movie>,
    loading: Option<Receiver<Result<Data>>>,
    failed: bool,
    index: Arc<DatIndex>,
    keys: Arc<Keys>,
    enabled: u32,
    /// The effects' GL side (made on the first draw; cleared between movies), and the time since the last draw.
    fx_gl: Option<crate::render::effects::EffectsGl>,
    dt: f32,
    /// Entering the world: no further movie is loaded (World entry waits for `busy` to clear).
    stopped: bool,
    /// Set to abandon the load under way (`pause`).
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Off the title screens: no movie loads until `resume`.
    paused: bool,
}

impl Flyover {
    pub fn new(index: Arc<DatIndex>, keys: Arc<Keys>, enabled: u32) -> Self {
        Self {
            movie: None,
            loading: None,
            failed: false,
            index,
            keys,
            enabled,
            fx_gl: None,
            dt: 0.0,
            stopped: false,
            stop: Default::default(),
            paused: false,
        }
    }

    fn load(&mut self, queue: Vec<String>) {
        let (tx, rx) = channel();
        let (index, keys, enabled) = (self.index.clone(), self.keys.clone(), self.enabled);
        self.stop = Default::default();
        let stop = self.stop.clone();
        let spawned = std::thread::Builder::new().name("title-flyover".into()).stack_size(256 << 10).spawn(move || {
            super::sys::pin("title-flyover", 0b110);
            let _ = tx.send(Data::load_next(&index, &keys, queue, enabled, &stop));
        });
        match spawned {
            Ok(_) => self.loading = Some(rx),
            Err(e) => {
                log::warn!("title flyover: no thread: {e}");
                self.failed = true;
            }
        }
    }

    /// Entering the world: no more movies load; true while one is still being read (its result is dropped when it
    /// comes). The world waits for this: reads on several threads at once from the USB stick (ux0 on a PS TV) were
    /// the common factor of a whole-system hang (run 445), so the lobby's loads end before the world's start.
    pub fn busy(&mut self) -> bool {
        self.stopped = true;
        if let Some(rx) = &self.loading
            && !matches!(rx.try_recv(), Err(TryRecvError::Empty))
        {
            self.loading = None;
        }
        self.loading.is_some()
    }

    /// Off the title screens (user's idea after runs 450 / 453: two scene loads at once hung the system): the movie
    /// load under way is abandoned at its next step and no other starts until `resume`.
    pub fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            if self.loading.is_some() {
                log::info!("title flyover: load abandoned (left the title screen)");
            }
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// A movie's load thread still running (an abandoned one until it returns).
    pub fn loading(&mut self) -> bool {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(Err(_)) | Err(TryRecvError::Disconnected) if self.paused => self.loading = None,
                Ok(Ok(d)) if !self.paused => {
                    self.loading = None;
                    self.movie = Some(Movie::new(d, &self.index, &self.keys));
                }
                _ => self.loading = None,
            }
        }
        false
    }

    /// While shown: the movie runs; a finished one makes way for the next (loaded on a thread).
    pub fn advance(&mut self, dt: f32) {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    self.loading = None;
                    self.movie = Some(Movie::new(d, &self.index, &self.keys));
                }
                Ok(Err(e)) => {
                    self.loading = None;
                    log::warn!("title flyover: {e:#}");
                    self.failed = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.loading = None;
                    self.failed = true;
                }
            }
        }
        if let Some(m) = &mut self.movie {
            m.advance(dt);
            self.dt += dt;
        }
        if self.movie.as_ref().is_some_and(|m| m.done) {
            // The old zone goes before the next one loads.
            let rest = self.movie.take().map(|m| m.rest()).unwrap_or_default();
            if let Some(g) = &mut self.fx_gl {
                g.clear();
            }
            if !self.stopped && !self.paused {
                self.load(rest);
            }
        } else if self.movie.is_none() && self.loading.is_none() && !self.failed && !self.stopped && !self.paused {
            self.load(Vec::new());
        }
    }

    pub fn clear(&self) -> [f32; 3] {
        self.movie.as_ref().map_or([0.0; 3], |m| m.clear())
    }

    /// The zone (after begin_frame); the fade's darkness to lay over it, or None when nothing was drawn.
    pub fn draw(&mut self, gl: &mut Gl) -> Option<f32> {
        let m = self.movie.as_mut()?;
        if self.fx_gl.is_none() {
            match crate::render::effects::EffectsGl::new() {
                Ok(g) => self.fx_gl = Some(g),
                Err(e) => {
                    log::warn!("title flyover: effects GL: {e:#}");
                    self.failed = true;
                    return None;
                }
            }
        }
        let fx_gl = self.fx_gl.as_mut()?;
        let dt = std::mem::take(&mut self.dt);
        m.draw(gl, fx_gl, dt).then(|| m.dim())
    }
}
