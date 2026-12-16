//! Ships (0x00E SubKind 4 -> the model actor, the desktop's client/ships.rs): the boats and airships seen from the
//! docks, the overhead airships, the pirate ship. One MMB from the ship's DAT (`fune`, else `_fun`, else the first),
//! drawn with the scenery's programs, placed where the server first put it and then moved by that file's sequences:
//! states 0x12..0x19 play `seq0`..`seq7` (DAT_1032d42c) from the server's stamp, caught up when 10 s or more late
//! (FUN_10097a80 / FUN_100c4730). The sequences' path drives run in the shared effects (fx/).
//!
//! Not here (the desktop has them): event-bound states and placements, op 0xb6 0x11's model swaps (the Mog Garden).

use crate::dat::DatIndex;
use crate::dat::zone::{Keys, Placement, ZoneScene};
use crate::fx::Effects;
use crate::render::zone::{Atmos, PointLight, Programs, ZoneGpu};
use anyhow::{Result, anyhow};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

/// The model actor (+0x734 / +0x744 / +0xe4 / +0x770..+0x778, +0x170) and its entity's ship data.
struct Ship {
    /// The ship id @0x34 and its sequence's start @0x38 (Vana'diel-epoch seconds).
    ship: u32,
    start: u32,
    /// The model file wanted, and the one drawn (0 before its first load).
    file: u32,
    gpu: Option<ZoneGpu>,
    /// The state in force (+0x170), and whether the model actor exists (its first model is in).
    state: u8,
    made: bool,
    /// Where the server last put it (position, yaw), and that a position came while a path drive held the model:
    /// applied when the drive lets go.
    server: (Vec3, f32),
    held: bool,
    hidden: bool,
    pos: Vec3,
    /// Drawn (+0x744) and wanted (+0xe4) rotation: (x, yaw, pitch).
    rot: Vec3,
    target: Vec3,
    /// +0x778, a `fune` / `_fun` model: the heading eases 1/8 a tick toward the target.
    smooth: bool,
    /// +0x774: the first 4 draws are skipped (FUN_100c4c20).
    skip_draws: u8,
    /// +0x779: the model has had an update since it was set; the first one snaps the heading.
    updated: bool,
    /// The file has an 'init' scheduler the model has not been through yet (+0x77a clear).
    init: bool,
    matrix: Mat4,
    shown: bool,
}

/// A finished load: entity, model file, the mesh name, its one-mesh scene and whether the file has an 'init'.
type Done = (u32, u32, Result<(String, ZoneScene, bool)>);

pub struct Ships {
    ships: HashMap<u32, Ship>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

/// FUN_100c41f0: the model file. State 0x37 at creation takes the furniture table (FUN_100c51c0(2, id): the props),
/// else id + 0x791c.
fn model_file(id: u32, state: u8) -> Option<u32> {
    if state == 0x37 { crate::dat::furniture::model_file(id as u16) } else { Some(id + 0x791c) }
}

/// FUN_100c4410's MMB: `fune`, else `_fun` (alpha tested), else the first.
fn pick_mesh(names: &[String]) -> Option<usize> {
    names
        .iter()
        .position(|n| n == "fune")
        .or_else(|| names.iter().position(|n| n == "_fun"))
        .or((!names.is_empty()).then_some(0))
}

/// DAT_1032d42c: states 0x12..0x19 name `seq0`..`seq7`; the others no sequence.
fn sequence(state: u8) -> Option<u32> {
    (0x12..=0x19).contains(&state).then(|| u32::from_le_bytes([b's', b'e', b'q', b'0' + state - 0x12]))
}

/// FUN_10097a80 / FUN_100c4730's ticks to catch up (client/ships.rs skip_ticks): both clocks x 60 in 32 bits, a
/// start whose product is 0 taken as now, the difference signed; below 600 from the first op.
fn skip_ticks(now: u32, start: u32) -> i32 {
    let now = now.wrapping_mul(60);
    let s = match start.wrapping_mul(60) {
        0 => now,
        s => s,
    };
    let elapsed = now.wrapping_sub(s) as i32;
    if elapsed < 600 { 0 } else { elapsed }
}

/// The loader thread's half of client/ships.rs load: the file's scene cut to its one MMB placed at the origin.
fn load(index: &DatIndex, keys: &Keys, file: u32) -> Result<(String, ZoneScene, bool)> {
    let bytes = index.read(file)?;
    let mut scene = crate::dat::zone::load_scene(keys, &bytes)?;
    let init = crate::dat::chunks(&bytes).is_ok_and(|c| c.iter().any(|c| c.kind == 0x07 && c.name() == "init"));
    drop(bytes);
    let names: Vec<String> = scene.meshes.iter().map(|m| m.name.clone()).collect();
    let k = pick_mesh(&names).ok_or_else(|| anyhow!("ship file {file}: no MMB"))?;
    let mesh = scene.meshes.swap_remove(k);
    let name = mesh.name.clone();
    scene.meshes = vec![mesh];
    scene.collision = None;
    scene.camera_lists.clear();
    scene.placements = vec![Placement {
        name: name.clone(),
        translate: [0.0; 3],
        rotate: [0.0; 3],
        scale: [1.0; 3],
        lights: [0; 4],
        link: 0,
        area: 0,
        id: 0,
        lod: [0.0; 2],
        world: false,
        own_dist: None,
        normalize: false,
        deferred: false,
    }];
    Ok((name, scene, init))
}

/// FUN_100c4b50: T * Rx * Ry * Rz.
fn model_matrix(pos: Vec3, rot: Vec3) -> Mat4 {
    Mat4::from_translation(pos)
        * Mat4::from_rotation_x(rot.x)
        * Mat4::from_rotation_y(rot.y)
        * Mat4::from_rotation_z(rot.z)
}

fn wrap_pi(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// FUN_10097a80: the state's sequence from the server's stamp (`now`: Vana'diel-epoch seconds), or none.
fn start_seq(fx: &mut Effects, id: u32, s: &Ship, now: u32) {
    let Some(name) = sequence(s.state) else {
        fx.kill_sequence(id);
        return;
    };
    let elapsed = skip_ticks(now, s.start);
    log::info!(
        "ship {id:#x}: state {:#x} {}, {elapsed} ticks late",
        s.state,
        String::from_utf8_lossy(&name.to_le_bytes())
    );
    fx.start_sequence(id, s.file, name, elapsed as f32);
}

impl Ships {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Ships { ships: HashMap::new(), tx, rx }
    }

    /// An entity update for a ship (`ship`: id and start; `state`: the entity's status). A new model file starts
    /// its load (another ship id rebuilds the model, asm 0x1009cc43); a new state plays its sequence; a position
    /// moves the model once no path drive holds it.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        index: &Arc<DatIndex>,
        keys: &Arc<Keys>,
        fx: &mut Effects,
        now: u32,
        id: u32,
        (ship, start): (u32, u32),
        state: u8,
        pose: Option<(Vec3, f32)>,
        hidden: Option<bool>,
    ) {
        let s = self.ships.entry(id).or_insert_with(|| Ship {
            ship,
            start,
            file: 0,
            gpu: None,
            state,
            made: false,
            server: pose.unwrap_or((Vec3::ZERO, 0.0)),
            held: false,
            hidden: false,
            pos: Vec3::ZERO,
            rot: Vec3::ZERO,
            target: Vec3::ZERO,
            smooth: false,
            skip_draws: 4,
            updated: false,
            init: false,
            matrix: Mat4::IDENTITY,
            shown: false,
        });
        if let Some(h) = hidden {
            s.hidden = h;
        }
        if let Some(p) = pose {
            s.server = p;
            s.held = true;
        }
        let rebuilt = s.ship != ship;
        (s.ship, s.start) = (ship, start);
        let want = if s.made { model_file(ship, s.state) } else { model_file(ship, state) };
        if rebuilt || (!s.made && s.file == 0) {
            let Some(file) = want else { return };
            log::info!(
                "ship {id:#x}: id {ship}, state {state:#x}, file {file}, at {} yaw {:.3}",
                s.server.0,
                s.server.1
            );
            if rebuilt && s.made {
                fx.kill_sequence(id);
                fx.forget_actor(id);
                s.made = false;
            }
            (s.file, s.gpu, s.state) = (file, None, state);
            let (index, keys, tx) = (index.clone(), keys.clone(), self.tx.clone());
            let _ = std::thread::Builder::new().name("ship".into()).stack_size(256 << 10).spawn(move || {
                super::sys::pin("ship", 0b110);
                let _ = tx.send((id, file, load(&index, &keys, file)));
            });
            return;
        }
        if s.made && s.state != state {
            s.state = state;
            start_seq(fx, id, s, now);
        }
    }

    pub fn remove(&mut self, fx: &mut Effects, id: u32) {
        if self.ships.remove(&id).is_some() {
            log::info!("ship {id:#x}: gone");
            fx.kill_sequence(id);
            fx.forget_actor(id);
        }
    }

    pub fn clear(&mut self) {
        self.ships.clear();
    }

    /// A finished load goes up to the GPU (one a frame) and becomes the model actor (FUN_1008f740 kind 5): at the
    /// server's position and heading, its sequence started; a load for a model since replaced or a ship since gone
    /// is dropped.
    pub fn take_loaded(&mut self, fx: &mut Effects, now: u32) {
        let Ok((id, file, r)) = self.rx.try_recv() else { return };
        let Some(s) = self.ships.get_mut(&id).filter(|s| s.file == file) else { return };
        match r {
            Ok((mesh, scene, init)) => {
                let t = std::time::Instant::now();
                s.gpu = Some(ZoneGpu::upload(&scene));
                drop(scene);
                s.smooth = mesh == "fune" || mesh == "_fun";
                s.init = init;
                (s.pos, s.rot) = (s.server.0, Vec3::new(0.0, s.server.1, 0.0));
                (s.target, s.matrix, s.held, s.made, s.updated, s.skip_draws) =
                    (s.rot, model_matrix(s.pos, s.rot), false, true, false, 4);
                log::info!(
                    "ship {id:#x}: file {file} mesh {mesh} on the GPU in {:.1?}, at {} yaw {:.3}",
                    t.elapsed(),
                    s.pos,
                    s.rot.y
                );
                start_seq(fx, id, s, now);
            }
            Err(e) => log::warn!("ship {id:#x}: {e:#}"),
        }
    }

    /// The ships for the effects (FxActors): entity, model file, matrix, drawn rotation, hidden; and the ids whose
    /// file's model generators stay off (ids 0, 1, 2, 5, 6: the airship docks).
    pub fn fx_actors(&self) -> Vec<(u32, u32, Mat4, Vec3, bool, bool)> {
        self.ships
            .iter()
            .filter(|(_, s)| s.made)
            .map(|(id, s)| {
                (*id, s.file, s.matrix, s.rot, s.hidden, s.state != 0x37 && matches!(s.ship, 0 | 1 | 2 | 5 | 6))
            })
            .collect()
    }

    /// After the effects tick (FUN_100c47f0, client/ships.rs apply): the drives' poses, a held server position
    /// once no drive holds the model, the heading eased toward its target (1/8 a tick on `fune` / `_fun`), the
    /// first update snapping it and the second running a prop's 'init' once.
    pub fn apply(&mut self, fx: &mut Effects, ticks: f32) {
        let mut inits = Vec::new();
        for (id, a) in self.ships.iter_mut().filter(|(_, s)| s.made) {
            if a.held && !fx.driving(*id) {
                let (pos, yaw) = a.server;
                (a.pos, a.target, a.held) = (pos, Vec3::new(0.0, yaw, 0.0), false);
            }
            if let Some(p) = fx.actor_poses.get(id) {
                if let Some(at) = p.pos {
                    a.pos = at;
                }
                if let Some(r) = p.snap {
                    (a.rot, a.target) = (r, r);
                }
                if let Some(r) = p.target {
                    a.target = r;
                }
            }
            let visible = !a.hidden;
            if a.smooth && a.updated {
                let mut d = a.target - a.rot;
                d.y = wrap_pi(d.y);
                a.rot += d * (1.0 - (7.0f32 / 8.0).powf(ticks));
                a.rot = Vec3::new(wrap_pi(a.rot.x), wrap_pi(a.rot.y), wrap_pi(a.rot.z));
            } else {
                if !a.smooth && a.updated && std::mem::take(&mut a.init) && visible {
                    inits.push(*id);
                }
                a.rot = a.target;
            }
            a.updated = true;
            a.matrix = model_matrix(a.pos, a.rot);
            a.shown = visible && a.skip_draws == 0;
            if visible {
                a.skip_draws = a.skip_draws.saturating_sub(1);
            }
        }
        for id in inits {
            fx.on_scheduler_quiet(id, u32::from_le_bytes(*b"init"));
        }
    }

    /// A status line a ship: where it is, its heading, its distance from `eye`, whether it is drawn and whether a
    /// sequence's path drive holds it.
    pub fn status(&self, fx: &Effects, eye: Vec3) -> Vec<String> {
        self.ships
            .iter()
            .map(|(id, s)| {
                format!(
                    "ship {id:#x}: id {} state {:#x}, at ({:.1}, {:.1}, {:.1}) yaw {:.2}, {:.0} away, {}{}",
                    s.ship,
                    s.state,
                    s.pos.x,
                    s.pos.y,
                    s.pos.z,
                    s.rot.y,
                    (s.pos - eye).length(),
                    if s.shown { "shown" } else { "not shown" },
                    if fx.driving(*id) { ", path drive" } else { "" }
                )
            })
            .collect()
    }

    /// Every shown ship with the scenery's programs (no draw distance: retail's model actor has none).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        progs: &Programs,
        vp: &Mat4,
        eye: Vec3,
        atmos: &Atmos,
        points: &HashMap<u32, PointLight>,
        drawn: &mut crate::render::zone::Drawn,
    ) {
        let pose = |_: u32, _: usize| None;
        for s in self.ships.values().filter(|s| s.shown) {
            let Some(gpu) = &s.gpu else { continue };
            let d = gpu.draw(progs, vp, eye, None, 0, &pose, atmos, points, Some(s.matrix), &Default::default());
            (drawn.draws, drawn.tris) = (drawn.draws + d.draws, drawn.tris + d.tris);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FUN_100c4730's arithmetic (client/ships.rs skips).
    #[test]
    fn skips() {
        let now = 780_000_000u32;
        assert_eq!(skip_ticks(now, now), 0);
        assert_eq!(skip_ticks(now, now - 10), 600);
        assert_eq!(skip_ticks(now, now + 30), 0);
        assert_eq!(skip_ticks(now, 0), 0);
    }
}
