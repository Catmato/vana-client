//! The character select screen's 3-D scene (client/select.rs SelectData / SelectScene, retail FUN_10238ea0): the
//! lobby zone 744 at 15:30 'suny' with the account's characters on the radius-4 ring (FUN_10238580), each in its
//! idle motion facing the centre, and the camera curving from one to the next as the cursor moves (FUN_10237a80 /
//! FUN_10238250). Loaded on a thread; put on the GPU and drawn under the list on the main thread.

use crate::client::ground::Ground;
use crate::dat::DatIndex;
use crate::dat::character::{BoneXf, Character as Model, Look};
use crate::dat::npc::NpcLook;
use crate::dat::weather::{self, Lighting, ZoneWeather};
use crate::dat::zone::{self, Keys, ZoneScene};
use crate::render;
use crate::render::SkinMesh;
use crate::render::actor::{ActorGpu, Program as CharProgram};
use crate::render::zone::{Atmos, Programs, ZoneGpu};
use anyhow::Result;
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

pub const SLOTS: usize = 16;
/// The lobby zone (retail FUN_10242cd0).
pub const ZONE: u32 = 744;
/// FUN_1023b360(15, 30).
const MINUTE: f32 = 15.5 * 60.0;
/// A lobby frame: two 60 Hz ticks.
const FRAME: f32 = 1.0 / 30.0;
/// Head offset without a model point and the lift over the ring centre.
const HEAD: Vec3 = Vec3::new(0.0, -1.0, 0.0);
const LIFT: Vec3 = Vec3::new(0.0, -2.0, 0.0);
/// FUN_102372c0 retries the camera move on the 150th frame without input.
const REFRESH: u32 = 0x95;
/// The skeleton point the camera aims at: the upper chest.
const POINT: usize = 7;

/// A ring slot: feet, the close and far eyes (1.4 / 2.8 toward the centre), point 7 minus the feet.
#[derive(Clone, Copy)]
struct Slot {
    feet: Vec3,
    near: Vec3,
    far: Vec3,
    point: Option<Vec3>,
}

/// Zone, ring and models, made off the main thread.
pub struct Data {
    scene: ZoneScene,
    atmos: Atmos,
    centre: Vec3,
    slots: [Slot; SLOTS],
    models: Vec<Option<(Model, u8)>>,
}

/// Facing the ring centre (model +x toward it), scaled by the model's size.
fn placement(feet: Vec3, scale: f32) -> Mat4 {
    let f = Vec3::new(-feet.x, 0.0, -feet.z).normalize_or(Vec3::X);
    Mat4::from_cols(f.extend(0.0), Vec3::Y.extend(0.0), f.cross(Vec3::Y).extend(0.0), feet.extend(1.0))
        * Mat4::from_scale(Vec3::splat(scale))
}

/// Skeleton point `k` in world space at rest.
fn rest_point(model: &Model, k: usize, place: Mat4) -> Option<Vec3> {
    let (bone, off) = model.skeleton.points.get(k)?;
    let rest = crate::dat::character::pose(&model.skeleton, &[]);
    Some(place.transform_point3(rest.get(*bone as usize)?.at(*off)))
}

fn ambient_rs(a: Vec3) -> [f32; 3] {
    ((a.min(Vec3::ONE) * 128.0).floor() / 255.0).to_array()
}

/// A zone's light, fog and draw distance at `minute` in `tag` weather, with no easing (vita/world.rs update_atmos).
pub fn atmos_at(file: &[u8], zone: u32, tag: &str, minute: f32) -> Atmos {
    let env = ZoneWeather::parse(file).ok().and_then(|w| w.at(tag, minute));
    atmos_of(weather::Env::scene(env, None), zone, minute)
}

/// An environment's light, fog and draw distance at `minute` (Clipping at retail's 25).
pub fn atmos_of(env: weather::Env, zone: u32, minute: f32) -> Atmos {
    let (d, k) = weather::clipping(env.draw_dist, weather::clipping_factor(25), zone as u16);
    let l = Lighting::from_env_k(&env, minute, k);
    let clear = l.sky.map_or(l.clear, |(rings, _)| rings[0]);
    if ![d, k, l.fog_start, l.fog_end].iter().all(|v| v.is_finite()) || !(clear + l.fog).is_finite() {
        log::warn!("lobby zone {zone}: env at minute {minute} is not finite");
        return Atmos::default();
    }
    Atmos {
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
    }
}

impl Data {
    /// `looks[i]`: the character in list slot i and its size, if any.
    /// `stop`: the lobby has moved on (checked between the reads).
    pub fn load(
        index: &DatIndex,
        keys: &Keys,
        looks: &[Option<(Look, u8)>],
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<Self> {
        let go = || -> Result<()> {
            anyhow::ensure!(!stop.load(std::sync::atomic::Ordering::Relaxed), "abandoned");
            Ok(())
        };
        let t = std::time::Instant::now();
        let file = index.read(zone::file_id(ZONE))?;
        go()?;
        let mut scene = zone::load_scene(keys, &file)?;
        go()?;
        let atmos = atmos_at(&file, ZONE, "suny", MINUTE);
        drop(file);
        let models: Vec<Option<(Model, u8)>> = looks
            .iter()
            .map(|l| {
                l.as_ref().filter(|_| !stop.load(std::sync::atomic::Ordering::Relaxed)).and_then(|(look, size)| {
                    crate::dat::npc::load_npc(index, &NpcLook::Equipped(look.clone()))
                        .map_err(|e| log::warn!("select model: {e:#}"))
                        .ok()
                        .map(|mut m| {
                            m.skin = Some(Arc::new(SkinMesh::build(&m)));
                            (m, *size)
                        })
                })
            })
            .collect();
        go()?;
        // FUN_10238580: the centre and (4, 0, 0) turned by pi/8 per slot, each dropped onto the ground.
        let ground = Ground::build(&scene);
        let centre = Vec3::new(0.0, ground.settle(0.0, 0.0, -1.0).unwrap_or(0.0), 0.0);
        let slots = std::array::from_fn(|i| {
            let a = std::f32::consts::PI / 8.0 * (i + 1) as f32;
            let (x, z) = (4.0 * a.cos(), -4.0 * a.sin());
            let feet = Vec3::new(x, ground.settle(x, z, -1.0).unwrap_or(0.0), z);
            let out = Vec3::new(x, 0.0, z).normalize() * 1.4;
            let point = models
                .get(i)
                .and_then(Option::as_ref)
                .and_then(|(m, size)| rest_point(m, POINT, placement(feet, m.scale(*size))))
                .map(|p| p - feet);
            Slot { feet, near: feet - out, far: feet - out * 2.0, point }
        });
        // The ground was only for the ring: its collision is not needed after.
        drop(ground);
        scene.collision = None;
        log::info!(
            "select scene: zone {ZONE} and {} characters loaded in {:.2?}; {}",
            models.iter().flatten().count(),
            t.elapsed(),
            super::heap_line()
        );
        Ok(Self { scene, atmos, centre, slots, models })
    }
}

/// A camera curve (FUN_10238250): control points 2 from - mid, mid, 2 to - mid as a uniform quadratic B-spline,
/// stepped so it moves an arc of L / 75 a frame.
#[derive(Clone, Copy)]
struct Curve {
    p: [Vec3; 3],
    t: f64,
}

impl Curve {
    fn new(from: Vec3, mid: Vec3, to: Vec3) -> Self {
        Self { p: [from * 2.0 - mid, mid, to * 2.0 - mid], t: 0.0 }
    }

    fn at(&self) -> Vec3 {
        let t = self.t as f32;
        let u = 1.0 - t;
        self.p[0] * (0.5 * u * u) + self.p[1] * (0.5 + t * u) + self.p[2] * (0.5 * t * t)
    }

    fn step(&mut self) {
        if self.t >= 1.0 {
            return;
        }
        let l0 = (self.p[0] - self.p[1]).length() as f64;
        let l = l0 + (self.p[2] - self.p[1]).length() as f64;
        let a = 0.5 * l - l0;
        let b = l0 + 2.0 * a * self.t;
        let c = l / 75.0;
        if a.abs() >= 0.01 {
            self.t += ((b * b + 4.0 * a * c).max(0.0).sqrt() - b) / (2.0 * a);
        } else if b > 0.0 {
            self.t += c / b;
        }
        self.t = self.t.min(1.0);
    }
}

/// The GL side, made once a lobby run (the programs have no Drop).
pub struct Gl {
    pub(super) progs: Programs,
    chars: CharProgram,
    pub(super) sky: crate::render::sky::Sky,
    /// The creator dancer's programs (vita/dancer3d.rs), made on its first draw.
    pub(super) dancer: Option<super::dancer3d::Programs>,
}

impl Gl {
    pub fn new() -> Result<Self> {
        Ok(Self {
            progs: Programs::new()?,
            chars: CharProgram::new()?,
            sky: crate::render::sky::Sky::new()?,
            dancer: None,
        })
    }
}

pub struct Scene {
    data: Data,
    zone: Option<ZoneGpu>,
    actors: Vec<Option<ActorGpu>>,
    cam_slot: usize,
    latched: [bool; SLOTS],
    eye: Vec3,
    target: Vec3,
    curves: Option<(Curve, Curve)>,
    idle: u32,
    acc: f32,
    time: f32,
    rows: Vec<[f32; 4]>,
}

impl Scene {
    pub fn new(data: Data, cursor: usize) -> Self {
        let s = data.slots[0];
        let mut scene = Self {
            data,
            zone: None,
            actors: Vec::new(),
            cam_slot: 0,
            latched: [false; SLOTS],
            eye: s.far + HEAD,
            target: s.feet + HEAD,
            curves: None,
            idle: 0,
            acc: 0.0,
            time: 0.0,
            rows: Vec::new(),
        };
        // FUN_10238580 opens on slot 0's far shot; the list cursor may start elsewhere (vita.txt's character).
        if cursor != 0 && scene.used(cursor) {
            scene.glide(cursor, false);
        }
        scene
    }

    fn used(&self, i: usize) -> bool {
        self.data.models.get(i).is_some_and(Option::is_some)
    }

    fn head(&mut self, i: usize) -> (Vec3, bool) {
        self.latched[i] = self.data.slots[i].point.is_some();
        self.data.slots[i].point.map_or((HEAD, false), |p| (p, true))
    }

    /// FUN_10237a80. `force` (the refresh) only while the camera's slot has no point read yet.
    fn glide(&mut self, cursor: usize, force: bool) {
        let (old, new) = (self.cam_slot, cursor % SLOTS);
        if (!force && old == new) || (force && (!self.used(old) || self.latched[old])) {
            return;
        }
        let oh = if self.used(old) { self.head(old).0 } else { HEAD };
        let (nh, valid) = if self.used(new) { self.head(new) } else { (HEAD, false) };
        let (a, b, c) = (self.data.slots[old], self.data.slots[new], self.data.centre);
        let d = new as i32 - old as i32;
        let close = matches!(d.abs(), 0 | 1 | 15);
        let eye_mid = if close { (a.far + b.far + oh + nh) * 0.5 } else { c + LIFT };
        let eye_end = if valid { b.near } else { b.far } + nh;
        let x = if close {
            (self.target + b.feet + nh) * 0.5
        } else {
            self.data.slots[old.min(new) + d.unsigned_abs() as usize / 2].feet
        };
        let target_mid = c + (x - c) * 0.8;
        self.curves = Some((Curve::new(self.target, target_mid, b.feet + nh), Curve::new(self.eye, eye_mid, eye_end)));
        self.cam_slot = new;
    }

    /// Any input to the list zeroes the refresh count.
    pub fn input(&mut self) {
        self.idle = 0;
    }

    /// The cursor moved: the camera follows only onto a slot with a character.
    pub fn cursor_moved(&mut self, cursor: usize) {
        self.idle = 0;
        if self.used(cursor) {
            self.glide(cursor, false);
        }
    }

    /// Real time in whole lobby frames.
    pub fn advance(&mut self, dt: f32, cursor: usize) {
        self.time += dt;
        self.acc = (self.acc + dt).min(FRAME * 8.0);
        while self.acc >= FRAME {
            self.acc -= FRAME;
            self.idle += 1;
            if self.idle > REFRESH {
                if self.used(cursor) {
                    self.glide(cursor, true);
                }
                self.idle = 0;
            }
            if let Some((t, e)) = &mut self.curves {
                t.step();
                e.step();
                (self.target, self.eye) = (t.at(), e.at());
            }
        }
    }

    /// The scene, after render::begin_frame (with `clear()`) and before the 2-D layer. The first call puts the
    /// zone and the characters on the GPU.
    pub fn draw(&mut self, gl: &mut Gl) {
        if self.zone.is_none() {
            let t = std::time::Instant::now();
            self.zone = Some(ZoneGpu::upload(&self.data.scene));
            self.data.scene.meshes = Vec::new();
            self.data.scene.textures = Vec::new();
            self.data.scene.placements = Vec::new();
            self.actors = self
                .data
                .models
                .iter_mut()
                .map(|m| {
                    m.as_mut().and_then(|(model, _)| {
                        let mesh = model.skin.take()?;
                        Some(ActorGpu::upload(&model.textures, &mesh))
                    })
                })
                .collect();
            log::info!("select scene: on the GPU in {:.2?}; {}", t.elapsed(), super::heap_line());
        }
        let atmos = self.data.atmos;
        let far = if atmos.reach > 0.0 { atmos.reach } else { 1000.0 };
        let fov = crate::dat::title::fov_y(350.0);
        let proj =
            glam::camera::rh::proj::opengl::perspective(fov, render::W as f32 / render::H as f32, render::NEAR, far);
        let view = glam::camera::rh::view::look_at_mat4(self.eye, self.target, Vec3::NEG_Y);
        let vp = proj * view;
        if let Some(rings) = &atmos.sky {
            gl.sky.draw(&vp, self.eye, far * 0.9, rings);
        }
        let none = |_: u32, _: usize| None;
        if let Some(z) = &self.zone {
            z.draw(&gl.progs, &vp, self.eye, None, 0, &none, &atmos, &HashMap::new(), None, &HashMap::new());
        }
        gl.chars.begin(&atmos);
        for (i, (m, a)) in self.data.models.iter().zip(&self.actors).enumerate() {
            let (Some((model, size)), Some(actor)) = (m, a) else { continue };
            let ticks = self.time * 60.0 + i as f32 * 17.0;
            let idle = model.find_animations("idl");
            let anims: Vec<_> = idle
                .iter()
                .map(|x| {
                    let f = if x.frames == 0 { 0.0 } else { (ticks * x.speed * 0.5).rem_euclid(x.frames as f32) };
                    (*x, f)
                })
                .collect();
            let bones: Vec<BoneXf> = crate::dat::character::pose(&model.skeleton, &anims);
            let place = placement(self.data.slots[i % SLOTS].feet, model.scale(*size));
            gl.chars.draw(actor, &vp, &place, &bones, &mut self.rows, None);
        }
        gl.chars.end();
    }

    /// The clear colour for render::begin_frame.
    pub fn clear(&self) -> [f32; 3] {
        self.data.atmos.clear
    }
}

/// The scene's loading thread and what it was asked for.
pub struct Loader {
    pub key: String,
    rx: Receiver<Result<Data>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Loader {
    pub fn start(index: Arc<DatIndex>, keys: Arc<Keys>, looks: Vec<Option<(Look, u8)>>, key: String) -> Self {
        let (tx, rx) = channel();
        let stop: Arc<std::sync::atomic::AtomicBool> = Default::default();
        let halt = stop.clone();
        let spawned = std::thread::Builder::new().name("select-scene".into()).stack_size(256 << 10).spawn(move || {
            super::sys::pin("select-scene", 0b110);
            let _ = tx.send(Data::load(&index, &keys, &looks, &halt));
        });
        if let Err(e) = spawned {
            log::warn!("select scene: no thread: {e}");
        }
        Self { key, rx, stop }
    }

    /// Abandons the load at its next step (poll then gives Err "abandoned").
    pub fn abandon(&self) {
        if !self.stop.swap(true, std::sync::atomic::Ordering::Relaxed) {
            log::info!("select scene: load abandoned");
        }
    }

    /// The data once loaded (Some(Err) on a failure).
    pub fn poll(&self) -> Option<Result<Data>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("the select scene's thread stopped"))),
        }
    }
}

/// The ring's looks from the list: slot i holds list entry i.
pub fn looks(chars: &[crate::net::lobby::Character], entries: &[usize]) -> (Vec<Option<(Look, u8)>>, String) {
    let looks: Vec<Option<(Look, u8)>> = (0..SLOTS)
        .map(|i| {
            entries.get(i).and_then(|&k| chars.get(k)).map(|c| {
                let l = &c.looks;
                (
                    Look {
                        race: c.race as u8,
                        face: c.face,
                        head: l[1],
                        body: l[2],
                        hands: l[3],
                        legs: l[4],
                        feet: l[5],
                        main: l[6],
                        sub: l[7],
                        range: 0,
                    },
                    c.size,
                )
            })
        })
        .collect();
    let key = entries.iter().filter_map(|&k| chars.get(k)).map(|c| format!("{}:{:?};", c.name, c.looks)).collect();
    (looks, key)
}
