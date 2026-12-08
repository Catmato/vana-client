//! A zone's point lights (lamps, fires, windows) without the effects system: the zone file's auto-start
//! generators whose emission makes a CMoPointLightProgElem (op 0x01 kind 0x47), read once at load. The desktop runs
//! them as effect elements (fx/emit.rs, render/effects.wgsl's light output); the ops these generators use are few
//! (emission 0x01 0x16 0x58 0x6c 0x09 0x0f, update 0x0e 0x49 0x2e, surveyed over towns and fields), so each light's
//! value is worked out here per frame: position, colour, range, and the intensity, from a keyframe over the day when
//! the generator has one (update op 0x49), times its distance fade (update op 0x2e).

use crate::dat::generator::{Generator, KeyFrame, Tree, fourcc_u32, kind, stream};
use glam::{Mat4, Vec3};

/// A lit point light this frame (D3D8 POINT light, FUN_10171640: attenuation 1 / (d^2 / I)): world position,
/// range, and colour x intensity.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PointLight {
    pub pos: Vec3,
    pub range: f32,
    pub col: [f32; 3],
}

/// One light generator's element as it was emitted.
pub struct Lamp {
    /// The generator's 4cc: the light table key placements and floors name.
    pub key: u32,
    pos: Vec3,
    /// Op 0x16's colour / 128 (black is no light).
    rgb: [f32; 3],
    /// Op 0x58: range x (scale + 1), and the intensity base and scale + 1.
    range: f32,
    int: f32,
    iscale: f32,
    /// Update op 0x49: the intensity from this keyframe at the day fraction (eased: op 0x6c's word 3 & 0xf).
    curve: Option<(Vec<(f32, f32)>, bool)>,
    /// Update op 0x2e: faded out from `near` to `far` from the eye (and off behind it, as fade_dist).
    fade: Option<(f32, f32)>,
}

/// The light generators of a zone or sub-area file; logs what it skips.
pub fn scan(file: &[u8], what: &str) -> Vec<Lamp> {
    let Ok(tree) = Tree::build(file) else { return Vec::new() };
    let mut out = Vec::new();
    let (mut skipped, mut no_key) = (0, 0);
    for node in tree.of_kind(kind::GENERATOR) {
        let Ok(g) = Generator::parse(&tree, node, file) else { continue };
        let Some(op1) = g.streams[stream::EMISSION].first().filter(|o| o.code == 0x01 && o.byte(0x21) == 0x47) else {
            continue;
        };
        // Not started with the zone, or placed in camera space: not a fixed lamp.
        if g.flags & 0x1000 == 0 || op1.u32(1) & 0x400_0000 != 0 {
            skipped += 1;
            continue;
        }
        let mut lamp = Lamp {
            key: u32::from_le_bytes(g.name),
            pos: Vec3::new(op1.f32(5), op1.f32(6), op1.f32(7)),
            rgb: [0.0; 3],
            range: 0.0,
            int: 0.0,
            iscale: 0.0,
            curve: None,
            fade: None,
        };
        let mut slots: Vec<(u8, u32, bool)> = Vec::new();
        for op in &g.streams[stream::EMISSION][1..] {
            match op.code {
                0x16 => {
                    let [r, g, b, _] = op.u32(1).to_le_bytes();
                    lamp.rgb = [r as f32 / 128.0, g as f32 / 128.0, b as f32 / 128.0];
                }
                0x58 => {
                    lamp.range = op.f32(1) * (op.f32(3) + 1.0);
                    lamp.int = op.f32(2);
                    lamp.iscale = op.f32(4) + 1.0;
                }
                0x6c => slots.push((op.slot, op.u32(2), op.u32(3) & 0xf != 0)),
                _ => {}
            }
        }
        for op in &g.streams[stream::ELEMENT] {
            match op.code {
                0x49 => {
                    let Some(&(_, name, eased)) = slots.iter().find(|s| s.0 == op.slot) else { continue };
                    match tree.find(node, kind::KEYFRAME, fourcc_u32(name)) {
                        Some(k) => lamp.curve = Some((KeyFrame::parse(&file[tree.nodes[k].data.clone()]).keys, eased)),
                        None => no_key += 1,
                    }
                }
                0x2e => lamp.fade = Some((op.f32(1), op.f32(2))),
                _ => {}
            }
        }
        out.push(lamp);
    }
    log::info!(
        "{what}: {} point lights ({} with a day curve, {} with a distance fade); {skipped} skipped, {no_key} keyframes missing",
        out.len(),
        out.iter().filter(|l| l.curve.is_some()).count(),
        out.iter().filter(|l| l.fade.is_some()).count()
    );
    out
}

/// FUN_10053520 (render/effects.wgsl key_ov without the override): the keyframe at x; eased keys ease in and out
/// between keys and x is not clamped.
fn sample(keys: &[(f32, f32)], x: f32, eased: bool) -> f32 {
    match keys.len() {
        0 => return 0.0,
        1 => return keys[0].1,
        _ => {}
    }
    let x = if eased { x } else { x.clamp(0.0, 1.0) };
    let mut i = 0;
    while i + 2 < keys.len() && x > keys[i + 1].0 {
        i += 1;
    }
    let (a, c) = (keys[i], keys[i + 1]);
    if c.0 == a.0 {
        return c.1;
    }
    let f = (x - a.0) / (c.0 - a.0);
    if !eased {
        a.1 + (c.1 - a.1) * f
    } else if f < 0.5 {
        let g = 2.0 * f * f;
        c.1 * g + a.1 * (1.0 - g)
    } else {
        let g = 2.0 * (1.0 - f) * (1.0 - f);
        a.1 * g + c.1 * (1.0 - g)
    }
}

impl Lamp {
    /// Its light this frame (render/effects.wgsl: I = max(0, intensity) x scale x fade, colour black when I <= 0);
    /// None when dark. `day`: the day fraction (minute / 1440); `view`: the camera's.
    pub fn light(&self, day: f32, view: &Mat4) -> Option<PointLight> {
        let base = match &self.curve {
            Some((keys, eased)) => sample(keys, day, *eased),
            None => self.int,
        };
        let mut i = base.max(0.0) * self.iscale;
        if let Some((near, far)) = self.fade {
            let v = view.transform_point3(self.pos);
            let d = if v.z > 0.0 { 0.0 } else { v.length() };
            if d == 0.0 || d > far {
                i = 0.0;
            } else if d >= near {
                i *= 1.0 - (d - near) / (far - near);
            }
        }
        if i <= 0.0 || self.range <= 0.0 || self.rgb == [0.0; 3] {
            return None;
        }
        Some(PointLight { pos: self.pos, range: self.range, col: self.rgb.map(|c| c * i) })
    }
}

/// Point lights at `p` as one (an actor's floor lights, drawn per character, not per vertex): the colours / d^2
/// summed, from the direction they come from weighted by their strength; None when none reaches.
pub fn gather<'a>(p: Vec3, lights: impl Iterator<Item = &'a PointLight>) -> Option<(Vec3, [f32; 3])> {
    let (mut dir, mut col) = (Vec3::ZERO, Vec3::ZERO);
    for l in lights {
        let d = l.pos - p;
        let d2 = d.length_squared().max(1e-12);
        if d2 > l.range * l.range {
            continue;
        }
        let c = Vec3::from(l.col) / d2;
        dir += d.normalize_or_zero() * (c.x + c.y + c.z);
        col += c;
    }
    (col != Vec3::ZERO).then(|| (dir.normalize_or(Vec3::NEG_Y), col.to_array()))
}
