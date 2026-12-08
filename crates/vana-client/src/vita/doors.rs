//! Door swings: a door group's parts (up to four placements with the door's id) move by its folder's schedulers
//! (client/doors.rs, FUN_100acba0: `open` / `clos` on a change, `into` / `intc` at first sight). The desktop runs them
//! through the effects engine (fx/, not built here); a door's schedulers only move its parts (ops 0x0c translate /
//! 0x0d rotate, FUN_10043bb0 / FUN_100439c0: to vec @8 over i16 @6 ticks, part u32 @0x14), so here they are read
//! straight from the file as timed steps.

use crate::dat::generator::{Tree, kind};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

/// One part move: `at` ticks after the scheduler starts, part `part` goes to `to` over `ticks`.
#[derive(Clone, Copy, Debug)]
pub struct Step {
    at: f32,
    part: usize,
    rotate: bool,
    to: Vec3,
    ticks: f32,
}

/// Each door's schedulers by name: door id -> name -> steps.
#[derive(Default)]
pub struct Scripts(HashMap<u32, HashMap<[u8; 4], Vec<Step>>>);

impl Scripts {
    /// The door folders ('_' names) of a zone or sub-area file and their schedulers' part moves.
    pub fn parse(file: &[u8]) -> Scripts {
        let Ok(tree) = Tree::build(file) else { return Scripts::default() };
        let mut out: HashMap<u32, HashMap<[u8; 4], Vec<Step>>> = HashMap::new();
        for n in tree.nodes.iter().filter(|n| n.kind == kind::SCHEDULER) {
            // The folder it sits in, at any depth, named for the door.
            let mut up = n.parent;
            let folder = loop {
                match up {
                    Some(p) if tree.nodes[p].kind == kind::FOLDER && tree.nodes[p].name[0] == b'_' => break Some(p),
                    Some(p) => up = tree.nodes[p].parent,
                    None => break None,
                }
            };
            let Some(f) = folder else { continue };
            let Some(data) = file.get(n.data.clone()) else { continue };
            let mut t = 0.0;
            let mut steps = Vec::new();
            for op in crate::dat::sched::ops(data) {
                if matches!(op.code, 0x0c | 0x0d) && op.raw.len() >= 0x18 {
                    let f32_at = |o: usize| f32::from_le_bytes(op.raw[o..o + 4].try_into().unwrap());
                    steps.push(Step {
                        at: t,
                        part: u32::from_le_bytes(op.raw[0x14..0x18].try_into().unwrap()) as usize,
                        rotate: op.code == 0x0d,
                        to: Vec3::new(f32_at(8), f32_at(0xc), f32_at(0x10)),
                        ticks: i16::from_le_bytes([op.raw[6], op.raw[7]]).max(0) as f32,
                    });
                }
                t += op.wait as f32;
            }
            if !steps.is_empty() {
                out.entry(u32::from_le_bytes(tree.nodes[f].name)).or_default().insert(n.name, steps);
            }
        }
        Scripts(out)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn extend(&mut self, other: Scripts) {
        self.0.extend(other.0);
    }

    fn get(&self, door: u32, name: &str) -> Option<&[Step]> {
        self.0.get(&door)?.get(&crate::dat::generator::fourcc(name)).map(Vec::as_slice)
    }
}

/// A value easing linearly from `from` to `to` over `ticks` from `start` (render/mod.rs PartGpu::at).
#[derive(Clone, Copy, Default)]
struct Ease {
    from: Vec3,
    to: Vec3,
    start: f32,
    ticks: f32,
}

impl Ease {
    fn at(&self, now: f32) -> Vec3 {
        let k = if self.ticks <= 0.0 { 1.0 } else { ((now - self.start) / self.ticks).clamp(0.0, 1.0) };
        self.from + (self.to - self.from) * k
    }
}

#[derive(Clone, Copy, Default)]
struct Part {
    pos: Ease,
    rot: Ease,
}

/// The doors' parts as they move, and the steps still to come.
#[derive(Default)]
pub struct Swings {
    parts: HashMap<(u32, usize), Part>,
    pending: Vec<(f32, u32, Step)>,
}

impl Swings {
    /// Starts door `door`'s scheduler `name` at `now` (ticks); false when the door has none.
    pub fn play(&mut self, scripts: &Scripts, door: u32, name: &str, now: f32) -> bool {
        let Some(steps) = scripts.get(door, name) else { return false };
        self.pending.extend(steps.iter().map(|s| (now + s.at, door, *s)));
        true
    }

    /// The steps whose time has come take hold (render/mod.rs move_part: from where the part is now; rotations
    /// wrapped into one turn).
    pub fn update(&mut self, now: f32) {
        let parts = &mut self.parts;
        self.pending.retain(|&(t, door, s)| {
            if t > now {
                return true;
            }
            let p = parts.entry((door, s.part)).or_default();
            let wrap = |a: f32| if (-3.1415..=3.1415).contains(&a) { a } else { a - (a / 6.283).round() * 6.283 };
            let e = if s.rotate { &mut p.rot } else { &mut p.pos };
            let to = if s.rotate { Vec3::new(wrap(s.to.x), wrap(s.to.y), wrap(s.to.z)) } else { s.to };
            *e = Ease { from: e.at(t), to, start: t, ticks: s.ticks };
            false
        });
    }

    /// Part `part` of door `door` in its placement's space (FUN_100acef0: T * Rx * Ry * Rz), None while unmoved.
    pub fn pose(&self, door: u32, part: usize, now: f32) -> Option<Mat4> {
        let p = self.parts.get(&(door, part))?;
        let (t, a) = (p.pos.at(now), p.rot.at(now));
        Some(
            Mat4::from_translation(t)
                * Mat4::from_rotation_x(a.x)
                * Mat4::from_rotation_y(a.y)
                * Mat4::from_rotation_z(a.z),
        )
    }

    pub fn clear(&mut self) {
        self.parts.clear();
        self.pending.clear();
    }
}
