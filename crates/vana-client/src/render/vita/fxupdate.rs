//! The effect element update on the CPU: render/effects.wgsl `update` (the desktop's compute pass: the element
//! update stream FUN_100499d0 and the transforms FUN_10043f00 / FUN_100440d0 / FUN_10044f00), op for op and in the
//! same order, over the same words (fx/elem.rs). The Vita's GPU has no compute stage. Not here: op 0x53's occlusion
//! test (no scene depth is read back: the op leaves the element as it is, as the desktop without a depth) and the
//! point-light table writes (vita/lamps.rs lights the scenery).

use crate::fx::elem::{BACK_WORDS, NONE, OUT_WORDS, SLOT_WORDS, back, ctl, dk, slot, st, w};
use glam::{Mat3, Mat4, Vec2, Vec3, Vec4};

/// effects.wgsl's PI (retail's float constant).
#[allow(clippy::approx_constant)]
const PI: f32 = 3.141592;

/// The frame's inputs (effects.wgsl Params).
pub struct Params {
    pub dt: f32,
    pub seconds: f32,
    pub dayfrac: f32,
    pub view: Mat4,
    pub view_rot: Mat4,
    pub d10: Mat4,
    pub d50: Mat4,
    pub c10: Mat4,
    pub inv_view_rot: Mat4,
    pub eye: Vec3,
    pub moon_phase: f32,
    pub weekday: f32,
    pub density: f32,
    pub area: Vec3,
    /// FUN_100467e0's background light travel direction, when there is one.
    pub light: Option<Vec3>,
    pub focal: f32,
}

/// The registry's tables as the shader reads them: ops, keyframes (render/effects.rs key_words layout as pairs),
/// matrix slots, paths.
pub struct Tables<'a> {
    pub ops: &'a [u32],
    pub keys: &'a [[u32; 2]],
    pub slots: &'a [u32],
    pub paths: &'a [[f32; 4]],
}

/// One element's words.
struct E<'a> {
    el: &'a mut [u32],
}

impl E<'_> {
    fn u(&self, i: usize) -> u32 {
        self.el[i]
    }
    fn f(&self, i: usize) -> f32 {
        f32::from_bits(self.el[i])
    }
    fn set(&mut self, i: usize, v: f32) {
        self.el[i] = v.to_bits();
    }
    fn v3(&self, i: usize) -> Vec3 {
        Vec3::new(self.f(i), self.f(i + 1), self.f(i + 2))
    }
    fn set_v3(&mut self, i: usize, v: Vec3) {
        self.set(i, v.x);
        self.set(i + 1, v.y);
        self.set(i + 2, v.z);
    }
    fn sl(&self, s: usize) -> u32 {
        self.el[w::SLOTS + s.min(w::SLOT_COUNT - 1)]
    }
    fn slf(&self, s: usize) -> f32 {
        f32::from_bits(self.sl(s))
    }
    fn set_sl(&mut self, s: usize, v: u32) {
        if s < w::SLOT_COUNT {
            self.el[w::SLOTS + s] = v;
        }
    }
    fn set_slf(&mut self, s: usize, v: f32) {
        self.set_sl(s, v.to_bits());
    }
    fn slv3(&self, s: usize) -> Vec3 {
        Vec3::new(self.slf(s), self.slf(s + 1), self.slf(s + 2))
    }
    fn set_slv3(&mut self, s: usize, v: Vec3) {
        self.set_slf(s, v.x);
        self.set_slf(s + 1, v.y);
        self.set_slf(s + 2, v.z);
    }
    fn cb(&self, k: u32) -> u32 {
        (self.el[w::COLOR] >> (8 * k)) & 0xff
    }
    fn set_cb(&mut self, k: u32, v: u32) {
        let sh = 8 * k;
        self.el[w::COLOR] = (self.el[w::COLOR] & !(0xff << sh)) | ((v & 0xff) << sh);
    }
    fn set_sb(&mut self, k: u32, v: u32) {
        let sh = 8 * k;
        self.el[w::SPEC_COL] = (self.el[w::SPEC_COL] & !(0xff << sh)) | ((v & 0xff) << sh);
    }
}

fn fract(x: f32) -> f32 {
    x - x.floor()
}

/// FUN_1004e220: negative values store 0, larger ones wrap.
fn pos_byte(v: f32) -> u32 {
    let x = v * 255.0;
    if x < 0.0 { 0 } else { (x as u32) & 0xff }
}

fn fmod2(v: f32) -> f32 {
    v - 2.0 * (v / 2.0).trunc()
}

fn wrap_pi(a: f32) -> f32 {
    if a > PI {
        a - 2.0 * PI
    } else if a < -PI {
        a + 2.0 * PI
    } else {
        a
    }
}

/// FUN_1003d040: fmod(v, 2) * pi, wrapped into [-pi, pi].
fn half_turns(v: f32) -> f32 {
    wrap_pi((v - 2.0 * (v / 2.0).trunc()) * PI)
}

fn rot_x(a: f32) -> Mat3 {
    Mat3::from_rotation_x(a)
}
fn rot_y(a: f32) -> Mat3 {
    Mat3::from_rotation_y(a)
}
fn rot_z(a: f32) -> Mat3 {
    Mat3::from_rotation_z(a)
}
/// Math vtable +0x58 (fx/math.rs euler): Rz·Ry·Rx in row vectors, i.e. Z first, X last.
fn euler(r: Vec3) -> Mat3 {
    rot_x(r.x) * rot_y(r.y) * rot_z(r.z)
}

fn s16(v: u32, hi: bool) -> i32 {
    let x = if hi { v >> 16 } else { v & 0xffff };
    ((x as i32) << 16) >> 16
}

fn m3(m: &Mat4) -> Mat3 {
    Mat3::from_mat4(*m)
}

fn m4(m: Mat3, t: Vec3) -> Mat4 {
    Mat4::from_cols(m.x_axis.extend(0.0), m.y_axis.extend(0.0), m.z_axis.extend(0.0), t.extend(1.0))
}

impl Tables<'_> {
    fn opf(&self, i: usize) -> f32 {
        f32::from_bits(self.ops[i])
    }
    fn opv3(&self, i: usize) -> Vec3 {
        Vec3::new(self.opf(i), self.opf(i + 1), self.opf(i + 2))
    }
    fn slot_u(&self, s: u32, k: usize) -> u32 {
        self.slots.get(s as usize * SLOT_WORDS + k).copied().unwrap_or(0)
    }
    fn slot_f(&self, s: u32, k: usize) -> f32 {
        f32::from_bits(self.slot_u(s, k))
    }
    fn slot_v3(&self, s: u32, k: usize) -> Vec3 {
        Vec3::new(self.slot_f(s, k), self.slot_f(s, k + 1), self.slot_f(s, k + 2))
    }
    fn slot_mat(&self, s: u32) -> Mat4 {
        Mat4::from_cols_array(&std::array::from_fn(|k| self.slot_f(s, k)))
    }
    fn key_at(&self, i: u32) -> Vec2 {
        let k = self.keys.get(i as usize).copied().unwrap_or([0, 0]);
        Vec2::new(f32::from_bits(k[0]), f32::from_bits(k[1]))
    }

    /// FUN_10053520 / FUN_10053740 (and without `ov` FUN_10053550 / FUN_100537f0).
    fn key_ov(&self, id: u32, x_in: f32, eased: bool, ov: bool, v0: f32) -> f32 {
        let Some(head) = self.keys.first() else { return 0.0 };
        if id == NONE || id >= head[0] {
            return 0.0;
        }
        let d = self.keys[1 + id as usize];
        if d[1] == 0 {
            return 0.0;
        }
        if d[1] == 1 {
            return if ov { v0 } else { self.key_at(d[0]).y };
        }
        let x = if eased { x_in } else { x_in.clamp(0.0, 1.0) };
        let mut i = 0u32;
        while !(i + 2 >= d[1] || x <= self.key_at(d[0] + i + 1).x) {
            i += 1;
        }
        let mut a = self.key_at(d[0] + i);
        if ov && i == 0 {
            a.y = v0;
        }
        let c = self.key_at(d[0] + i + 1);
        if c.x == a.x {
            return c.y;
        }
        let f = (x - a.x) / (c.x - a.x);
        if !eased {
            return a.y + (c.y - a.y) * f;
        }
        if f < 0.5 {
            let g = 2.0 * f * f;
            return c.y * g + a.y * (1.0 - g);
        }
        let g = 2.0 * (1.0 - f) * (1.0 - f);
        a.y * g + c.y * (1.0 - g)
    }

    /// FUN_10062c80 (fx/spline.rs eval): path `at` (first vec4 + 1) at u.
    fn path_at(&self, at: u32, u: f32) -> Vec3 {
        let h = (at - 1) as usize;
        let p = |i: usize| self.paths.get(i).copied().unwrap_or([0.0; 4]);
        let n = p(h)[0].to_bits() as usize;
        if n == 0 {
            return Vec3::ZERO;
        }
        let mut acc = 0.0;
        let (mut j, mut t) = (n - 1, 1.0);
        for k in 0..n {
            let len = p(h + 1 + 4 * k + 1)[3];
            acc += len;
            if u <= acc {
                j = k;
                t = (u - (acc - len)) / len;
                break;
            }
        }
        let q = h + 1 + 4 * j;
        let v = |i: usize| Vec3::new(p(i)[0], p(i)[1], p(i)[2]);
        let (t2, t3) = (t * t, t * t * t);
        v(q) * (2.0 * t3 - 3.0 * t2 + 1.0)
            + v(q + 1) * (t3 - 2.0 * t2 + t)
            + v(q + 2) * (3.0 * t2 - 2.0 * t3)
            + v(q + 3) * (t3 - t2)
    }
}

/// Runs element `e` (its words) for this frame; writes its draw record `out` and its readback `bk`.
pub fn update(el: &mut [u32], out: &mut [f32], bk: &mut [u32], p: &Params, tb: &Tables) {
    debug_assert!(el.len() >= w::WORDS && out.len() >= OUT_WORDS && bk.len() >= BACK_WORDS);
    let mut e = E { el };
    if e.u(w::STATE) & st::ALIVE == 0 {
        out[23] = 0.0;
        bk[1] = 0;
        bk[19] = 0;
        return;
    }
    let dt = p.dt;
    // FUN_10043ca0: life counts down unless the CPU set it this frame.
    if e.u(w::CTRL) & ctl::LIFE_SET == 0 && e.f(w::MAX_LIFE) != 0.0 {
        e.set(w::LIFE, e.f(w::LIFE) - dt);
        if e.f(w::LIFE) < 1.0 {
            e.el[w::CTRL] = 0;
            out[23] = 0.0;
            bk[19] = 0;
            return;
        }
    }
    let born = e.u(w::CTRL) & ctl::BORN != 0 && e.f(w::MAX_LIFE) != 0.0 && e.f(w::LIFE) - dt >= 1.0;
    e.el[w::CTRL] = 0;
    e.set(w::FADE, 1.0);
    let parent = e.u(w::PARENT);
    let old_pos = e.v3(w::POS);
    let mut kill = 0u32;
    let mut flash = [0u32; 3];
    let mut drag = 0.0f32;
    let mut drag_set = false;

    let world_of = |e: &E| -> Vec3 {
        if parent == NONE {
            return e.v3(w::POS);
        }
        let wp = e.v3(w::POS) * tb.slot_v3(parent, slot::SCALE_A);
        if tb.slot_u(parent, slot::HAS_MATRIX) == 0 {
            return wp;
        }
        tb.slot_mat(parent).transform_point3(wp)
    };
    let view_pos = |e: &E| -> Vec3 {
        let flags = e.u(w::FLAGS);
        let pos = e.v3(w::POS);
        if flags & 0x20000 != 0 {
            let mut t = Vec3::ZERO;
            if parent != NONE && tb.slot_u(parent, slot::HAS_MATRIX) != 0 {
                t = tb.slot_mat(parent).w_axis.truncate();
            }
            let bboard = flags & 1 != 0 && flags & 0x1c0 == 0;
            return p.view.transform_point3(t) + Vec3::new(pos.x, if bboard { -pos.y } else { pos.y }, pos.z);
        }
        if flags & 4 != 0 {
            if flags & 8 != 0 {
                return pos;
            }
            return p.view_rot.transform_vector3(pos);
        }
        p.view.transform_point3(world_of(e))
    };
    let fade_dist = |e: &E| -> f32 {
        let fl = e.u(w::FLAGS);
        let v = if fl & 4 != 0 {
            if fl & 8 != 0 { e.v3(w::POS) } else { p.view_rot.transform_vector3(e.v3(w::POS)) }
        } else {
            p.view.transform_point3(world_of(e))
        };
        let kind = e.u(w::KIND);
        if kind == dk::MESH || kind == dk::GROUND_PROJ {
            let mut kx = 1.0;
            if parent != NONE && tb.slot_u(parent, slot::SIZE_SCALED) != 0 {
                kx = tb.slot_v3(parent, slot::SCALE_B).x;
            }
            return v.length() + (e.f(w::RADIUS) * e.f(w::SCALE) * kx).abs();
        }
        if v.z > 0.0 { 0.0 } else { v.length() }
    };
    let cam_dist = |e: &E| -> f32 {
        let wp = world_of(e);
        if p.view.transform_point3(wp).z > 0.0 {
            return 0.0;
        }
        p.eye.distance(wp)
    };
    let key_t = |e: &E, s: usize, x: f32| tb.key_ov(e.sl(s), x, e.sl(s + 1) & 0xf != 0, true, e.slf(s + 2));
    let key_0 = |e: &E, s: usize, x: f32| tb.key_ov(e.sl(s), x, e.sl(s + 1) & 0xf != 0, true, 0.0);
    let key_n = |e: &E, s: usize, x: f32| tb.key_ov(e.sl(s), x, e.sl(s + 1) & 0xf != 0, false, 0.0);
    let key_g = |e: &E, s: usize| key_n(e, s, p.dayfrac);
    let key_rep = |e: &E, s: usize| {
        let n = (e.sl(s + 1) >> 5) & 0x1ff;
        key_n(e, s, if n != 0 { fract(p.dayfrac * n as f32) } else { p.dayfrac })
    };
    let color_step = |e: &mut E, d: [i32; 4], dt: f32| {
        for (i, k) in [2u32, 1, 0, 3].into_iter().enumerate() {
            let c = e.cb(k) as i32 * 256 + (d[i] as f32 * dt) as i32;
            e.set_cb(k, (c >> 8).clamp(0, 255) as u32);
        }
    };

    let mut ip = e.u(w::STREAM) as usize;
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 256 || ip >= tb.ops.len() {
            break;
        }
        let w0 = tb.ops[ip];
        let code = w0 & 0xff;
        let len = ((w0 >> 8) & 0x1f) as usize;
        if code == 0 || len == 0 {
            break;
        }
        let s = ((w0 >> 13) & 0x3f) as usize;
        let r = ip + 1;
        let life = e.f(w::LIFE);
        let maxl = e.f(w::MAX_LIFE);
        let t = e.f(w::T);
        let kind = e.u(w::KIND);
        match code {
            0x01 => e.set_v3(w::POS, e.v3(w::POS) + tb.opv3(r) * dt),
            0x02 => e.set_v3(w::POS, e.v3(w::POS) + e.slv3(s) * dt),
            0x34 => {
                let at = e.sl(s + 7);
                if at != 0 {
                    let mut u = t;
                    if e.sl(s) != NONE {
                        u = key_n(&e, s, t);
                        if u > 1.0 {
                            u = fract(u);
                        }
                    }
                    let pp = tb.path_at(at, u);
                    e.set_v3(w::POS, e.v3(w::POS) + pp - e.slv3(s + 3));
                    e.set_slv3(s + 3, pp);
                }
            }
            0x03 => {
                if e.u(w::STATE) & st::BATCHED == 0 {
                    e.set_slv3(s, e.slv3(s) + tb.opv3(r) * dt);
                }
            }
            0x04 => e.set_v3(w::ROT, e.v3(w::ROT) + tb.opv3(r) * dt),
            0x05 => e.set_v3(w::ROT, e.v3(w::ROT) + e.slv3(s) * dt),
            0x06 | 0x09 => e.set_slv3(s, e.slv3(s) + tb.opv3(r) * dt),
            0x07 => e.set_v3(w::SCALE, e.v3(w::SCALE) + tb.opv3(r) * dt),
            0x08 => e.set_v3(w::SCALE, e.v3(w::SCALE) + e.slv3(s) * dt),
            0x0a => {
                let (a, b) = (tb.ops[r], tb.ops[r + 1]);
                color_step(&mut e, [s16(a, false), s16(a, true), s16(b, false), s16(b, true)], dt);
            }
            0x0b => {
                let (a, b) = (e.sl(s), e.sl(s + 1));
                color_step(&mut e, [s16(a, false), s16(a, true), s16(b, false), s16(b, true)], dt);
            }
            0x0c => {
                let sec = p.seconds;
                for k in 0..4usize {
                    let word = s + k / 2;
                    let hi = k % 2 == 1;
                    let cur = s16(e.sl(word), hi);
                    let d = s16(tb.ops[r + k / 2], hi);
                    let nv = (cur.wrapping_add((d as f32 * sec) as i32) as u32) & 0xffff;
                    let sh = if hi { 16 } else { 0 };
                    e.set_sl(word, (e.sl(word) & !(0xffff << sh)) | (nv << sh));
                }
            }
            0x0d => {
                if e.u(w::STATE) & st::HAS_RES != 0 {
                    let mut cd = e.f(w::FRAME_CD) - dt;
                    let period = e.f(w::FRAME_PERIOD);
                    let mut frame = e.u(w::FRAME);
                    let mut n = 0;
                    while !(cd >= 0.0 || period == 0.0 || n > 64) {
                        cd += period;
                        frame = frame.wrapping_add(1);
                        n += 1;
                    }
                    e.set(w::FRAME_CD, cd);
                    e.el[w::FRAME] = frame;
                }
            }
            0x0e => e.set(w::T, if maxl == 0.0 { 0.0 } else { 1.0 - life / maxl }),
            0x0f..=0x11 => {
                let v = e.slf(s + 2) + key_0(&e, s, t);
                e.set(w::POS + (code - 0x0f) as usize, v);
            }
            0x12..=0x14 => {
                let v = half_turns(key_t(&e, s, t));
                e.set(w::ROT + (code - 0x12) as usize, v);
            }
            0x15..=0x17 => {
                let v = key_t(&e, s, t);
                e.set(w::SCALE + (code - 0x15) as usize, v);
            }
            0x18..=0x1b => {
                let v = pos_byte(key_t(&e, s, t));
                e.set_cb([2, 1, 0, 3][(code - 0x18) as usize], v);
            }
            0x1c => {
                let v = fmod2(key_t(&e, s, t));
                e.set(w::UV, v);
                e.el[w::STATE] |= st::SCROLL_U;
            }
            0x1d => {
                let v = fmod2(key_t(&e, s, t));
                e.set(w::UV + 1, v);
                e.el[w::STATE] |= st::SCROLL_V;
            }
            0x54 => {
                let v = fmod2(e.f(w::UV) + key_n(&e, s, t) * dt);
                e.set(w::UV, v);
                e.el[w::STATE] |= st::SCROLL_U;
            }
            0x55 => {
                let v = fmod2(e.f(w::UV + 1) + key_n(&e, s, t) * dt);
                e.set(w::UV + 1, v);
                e.el[w::STATE] |= st::SCROLL_V;
            }
            0x1e..=0x22 => {
                if kind == dk::MORPH {
                    let prm = e.sl(s + 1);
                    let n = (prm >> 5) & 0x1ff;
                    let x = if prm & 0x10 != 0 {
                        p.dayfrac
                    } else if n != 0 {
                        fract(t * n as f32)
                    } else {
                        t
                    };
                    let v = key_t(&e, s, x);
                    e.set(w::MORPH_W + (code - 0x1e) as usize, v);
                }
            }
            0x6e => {
                if kind == dk::MORPH {
                    let dd = cam_dist(&e);
                    if dd != 0.0 {
                        let f = crossfade(dd, tb.opf(r), tb.opf(r + 1), tb.opf(r + 2), tb.opf(r + 3));
                        e.set(w::MORPH_W, f);
                        e.set(w::MORPH_W + 1, 1.0 - f);
                    }
                }
            }
            0x64 => {
                let dv = e.v3(w::POS) - e.slv3(s);
                let a = -e.slf(s + 5).atan2(e.slf(s + 3));
                let tt = (dv.x * a.sin() + dv.z * a.cos()).atan2(dv.x * a.cos() - dv.z * a.sin());
                for k in 0..3 {
                    if tb.opf(r + k) != 0.0 {
                        e.set(w::ROT + k, wrap_pi(tt * tb.opf(r + k)));
                    }
                }
                e.set_slv3(s, e.v3(w::POS));
                e.set_slf(s + 3, dv.x);
                e.set_slf(s + 4, dv.y);
                e.set_slf(s + 5, dv.z);
            }
            0x45 => {
                if e.u(w::STATE) & st::HAS_RES != 0 {
                    e.el[w::FRAME] = p.moon_phase as u32;
                    e.set(w::ROT + 2, PI / 2.0);
                }
            }
            0x4e | 0x4f => {
                let n = if code == 0x4f { 12 } else { 8 };
                let idx = (if code == 0x4f { p.moon_phase } else { p.weekday }) as u32 % n;
                let prev = (idx + n - 1) % n;
                let minute = p.dayfrac * 1440.0;
                let lerp = minute < 1.0;
                let cur = tb.ops[r + 1 + idx as usize];
                let old = tb.ops[r + 1 + prev as usize];
                for (q, k) in [2u32, 1, 0, 3].into_iter().enumerate() {
                    let q = q as u32;
                    let cv = ((cur >> (8 * q)) & 0xff) as f32;
                    let ov = ((old >> (8 * q)) & 0xff) as f32;
                    let v = if lerp { ov + (cv - ov) * minute } else { cv };
                    if code == 0x4e {
                        e.set_cb(k, v as u32);
                    } else {
                        let c = (e.cb(k) as f32 * v / 128.0).max(0.0) as u32;
                        e.set_cb(k, c);
                    }
                }
            }
            0x26 => {
                let m = euler(Vec3::new(tb.opf(r + 2), tb.opf(r + 1), tb.opf(r)));
                e.set_slv3(s, m * e.slv3(s));
            }
            0x27 => {
                e.set(w::UV, e.f(w::UV) + tb.opf(r) * dt);
                e.el[w::STATE] |= st::SCROLL_U;
            }
            0x28 => {
                e.set(w::UV + 1, e.f(w::UV + 1) + tb.opf(r) * dt);
                e.el[w::STATE] |= st::SCROLL_V;
            }
            0x29..=0x2b => {
                let v =
                    ((maxl - life) * tb.opf(r) / 60.0 + tb.opf(r + 1)).sin() * e.slf(s + (code - 0x29) as usize) * dt;
                let h = e.slf(s + 3);
                let d = match code {
                    0x29 => Vec3::new(h.cos(), 0.0, h.sin()) * v,
                    0x2b => Vec3::new(h.sin(), 0.0, h.cos()) * v,
                    _ => Vec3::new(0.0, v, 0.0),
                };
                e.set_v3(w::POS, e.v3(w::POS) + d);
            }
            // Op 0x53: the occlusion test needs the scene depth (none here: left as it is).
            0x53 => {}
            0x60 => {
                let near = tb.opf(r);
                let far = tb.opf(r + 1);
                let kp = e.f(w::KEY_PREV);
                let wp = world_of(&e);
                let v = view_pos(&e);
                let mut z = -v.z;
                if far >= kp && kp >= 0.0 && e.f(w::FADE) != 0.0 && z >= 0.0 {
                    z = z.max(1.0);
                    let k = p.focal / z;
                    let (sx, sy) = (k * v.x, k * -v.y);
                    let r2 = sx * sx + sy * sy;
                    let (rin, rout) = (tb.opf(r + 2), tb.opf(r + 3));
                    let mut f = -1.0;
                    if r2 <= rin {
                        f = 1.0;
                    } else if r2 <= rout {
                        f = 1.0 - (r2 - rin) / (rout - rin);
                    }
                    let d = wp.distance(p.eye);
                    if d > far {
                        f = -1.0;
                    } else if f >= 0.0 && d > near {
                        f *= 1.0 - (d - near) / (far - near);
                    }
                    if f > 0.0 {
                        let fl = tb.ops[r + 5];
                        let me = e.u(w::ME);
                        let isme = (fl & 2 == 0 && me & 1 != 0) || (fl & 4 == 0 && me & 2 != 0);
                        let pf = tb.opf(r + 4);
                        let mut pl = 1.0;
                        if fl & 1 == 0 {
                            if !isme {
                                pl = if pf != 0.0 { pf } else { 0.5 };
                            }
                        } else if isme && pf != 0.0 {
                            pl = pf;
                        }
                        f *= pl;
                        for (k, fk) in flash.iter_mut().enumerate() {
                            let add = (e.cb(k as u32) as f32 * f).max(0.0) as u32;
                            *fk = (*fk + add).min(255);
                        }
                    }
                }
            }
            0x2e => {
                let d = fade_dist(&e);
                let (near, far) = (tb.opf(r), tb.opf(r + 1));
                if d == 0.0 {
                    e.set(w::FADE, 0.0);
                } else if d >= near {
                    if d <= far {
                        e.set(w::FADE, e.f(w::FADE) * (1.0 - (d - near) / (far - near)));
                    } else {
                        e.set(w::FADE, 0.0);
                        if tb.ops[r + 2] & 1 != 0 {
                            kill = 1;
                        }
                    }
                }
            }
            0x48 => {
                let d = fade_dist(&e);
                let o = |k: usize| tb.opf(r + k);
                if d == 0.0 {
                    e.set(w::FADE, 0.0);
                } else if d >= o(0) && d < o(1) {
                    e.set(w::FADE, e.f(w::FADE) * (1.0 - (d - o(1)) / (o(0) - o(1))));
                } else if d >= o(0) && d >= o(2) && d < o(3) {
                    e.set(w::FADE, e.f(w::FADE) * (1.0 - (d - o(2)) / (o(3) - o(2))));
                } else if d < o(0) || d >= o(3) {
                    e.set(w::FADE, 0.0);
                    if tb.ops[r + 4] & 1 != 0 {
                        kill = 1;
                    }
                }
            }
            0x2c => {
                let k = if drag_set { drag } else { tb.opf(r) };
                e.set_slv3(s, e.slv3(s) * k.powf(dt));
            }
            0x44 => {
                if e.sl(s) != NONE && e.sl(s + 2) != 0 {
                    drag = key_n(&e, s, t);
                    drag_set = true;
                }
            }
            0x2f => {
                let v = euler(e.v3(w::ROT)) * Vec3::new(e.slv3(s).length(), 0.0, 0.0);
                e.set_slv3(s, v);
            }
            0x5b if kind == dk::LIGHT => {
                let v = key_t(&e, s, t);
                e.set(w::L_INT, v);
            }
            0x5c if kind == dk::LIGHT => {
                let v = key_t(&e, s, t);
                e.set(w::L_RANGE, v);
            }
            0x5d if kind == dk::LIGHT => {
                let v = key_n(&e, s, t);
                e.set(w::L_ISCALE, v);
            }
            0x5e if kind == dk::LIGHT => {
                let v = key_n(&e, s, t);
                e.set(w::L_RSCALE, v);
            }
            0x49 if kind == dk::LIGHT => {
                let v = key_g(&e, s);
                e.set(w::L_INT, v);
            }
            0x69 => {
                let sc = e.sl(s);
                e.set_cb(2, (((sc >> 16) & 0xff) as f32 * p.area.x).max(0.0) as u32 & 0xff);
                e.set_cb(1, (((sc >> 8) & 0xff) as f32 * p.area.y).max(0.0) as u32 & 0xff);
                e.set_cb(0, ((sc & 0xff) as f32 * p.area.z).max(0.0) as u32 & 0xff);
            }
            0x24 => {
                if kind == dk::DIST || kind == dk::DIST_MODEL || kind == dk::DIST_MORPH {
                    let v = if e.sl(s) != NONE { key_t(&e, s, t) } else { 0.0 };
                    e.set(w::DIST_OFF, v);
                }
            }
            0x30..=0x32 => {
                let k = e.u(w::OP2_SLOT);
                if k != NONE {
                    let v = e.slf(s + 2) + key_t(&e, s, t);
                    e.set_slf(k as usize + (code - 0x30) as usize, v);
                }
            }
            0x3c..=0x3e => {
                let v = pos_byte(key_g(&e, s));
                e.set_cb([2, 1, 0][(code - 0x3c) as usize], v);
            }
            0x3f => {
                let v = e.f(w::FADE) * key_rep(&e, s);
                e.set(w::FADE, v);
            }
            0x40..=0x42 => {
                let v = key_g(&e, s);
                e.set(w::SCALE + (code - 0x40) as usize, v);
            }
            0x35..=0x37 => {
                if kind == dk::MESH {
                    let v = if e.sl(s) != NONE { half_turns(key_t(&e, s, t)) } else { 0.0 };
                    e.set(w::SPEC_ANG + (code - 0x35) as usize, v);
                }
            }
            0x38..=0x3b => {
                if kind == dk::MESH {
                    let v = pos_byte(key_t(&e, s, t));
                    e.set_sb([2, 1, 0, 3][(code - 0x38) as usize], v);
                }
            }
            0x4a..=0x4d => {
                if kind == dk::MESH {
                    let v = pos_byte(key_g(&e, s));
                    e.set_sb([2, 1, 0, 3][(code - 0x4a) as usize], v);
                }
            }
            0x50 => {
                if parent != NONE {
                    e.set(w::FADE, e.f(w::FADE) * tb.slot_f(parent, slot::WEATHER));
                }
            }
            0x56..=0x58 => {
                let k = w::ROT + (code - 0x56) as usize;
                let v = wrap_pi(e.f(k) + half_turns(key_n(&e, s, t)) * dt);
                e.set(k, v);
            }
            0x61..=0x63 => {
                let k = w::ROT + (code - 0x61) as usize;
                let v = wrap_pi(e.f(k) + half_turns(key_g(&e, s)) * dt);
                e.set(k, v);
            }
            0x66..=0x68 => {
                let v = half_turns(key_g(&e, s));
                e.set(w::ROT + (code - 0x66) as usize, v);
            }
            #[allow(clippy::approx_constant)]
            0x59 => e.set(w::ROT + 2, (e.f(w::KEY_PREV) * tb.opf(r) + tb.opf(r + 1)) % 6.283184 - PI),
            0x5a => {
                let k = e.f(w::KEY_PREV) - tb.opf(r + 3);
                let wv = tb.opv3(r);
                let sc = if k > 0.0 { wv + Vec3::splat(k * tb.opf(r + 4)) } else { wv };
                e.set_v3(w::SCALE, sc);
            }
            0x6b..=0x6d => {
                let v = e.slf(s + 2) + key_0(&e, s, p.dayfrac);
                e.set(w::POS + (code - 0x6b) as usize, v);
            }
            _ => {}
        }
        ip += len;
    }

    // Transforms (MODLOG "Effect generators"). Local L = scale then rotation; orientation modes; world and view
    // position.
    let flags = e.u(w::FLAGS);
    let mut a = Vec3::ONE;
    let mut ks = Vec3::ONE;
    let mut pm = Mat4::IDENTITY;
    let mut has_p = false;
    if parent != NONE {
        a = tb.slot_v3(parent, slot::SCALE_A);
        if tb.slot_u(parent, slot::SIZE_SCALED) != 0 {
            ks = tb.slot_v3(parent, slot::SCALE_B);
        }
        if tb.slot_u(parent, slot::HAS_MATRIX) != 0 {
            pm = tb.slot_mat(parent);
            has_p = true;
        }
    }
    let rv = e.v3(w::ROT);
    let mut rot = euler(rv);
    if flags & 0x200 != 0 {
        rot = rot_z(rv.z) * rot_y(rv.y) * rot_x(rv.x);
    }
    let sc = e.v3(w::SCALE) * ks;
    let ssc = Mat3::from_diagonal(sc);
    let mut l3 = rot * ssc;
    if flags & 2 != 0 {
        l3 = ssc * rot;
    }
    if e.u(w::STATE) & st::GROUND != 0 {
        l3 = Mat3::from_cols(e.v3(w::GROUND), e.v3(w::GROUND + 3), e.v3(w::GROUND + 6)) * l3;
    }
    let pos = e.v3(w::POS);
    let omode = (flags >> 6) & 7;
    let mut degenerate = false;
    let pn = Mat4::from_cols(
        pm.x_axis.truncate().normalize().extend(0.0),
        pm.y_axis.truncate().normalize().extend(0.0),
        pm.z_axis.truncate().normalize().extend(0.0),
        Vec4::W,
    );
    if (1..=3).contains(&omode) {
        let mut dv = pos - old_pos;
        let am = (e.u(w::GEN_BITS) >> 16) & 0x1f;
        if omode != 3 && (am == 3 || am == 6) && has_p {
            dv = (pn.inverse() * (m3(&pm) * (dv * a)).extend(0.0)).truncate();
        }
        if omode == 3 {
            let mut eye_l = p.eye;
            if has_p {
                eye_l = pm.inverse().transform_point3(eye_l) / a;
            }
            dv = eye_l - pos;
        }
        if omode != 3 && flags & 1 != 0 {
            let v0 = Vec4::new(0.0, 0.0, -1.0, 1.0);
            let v = if am == 3 || am == 6 {
                let pn4 = if has_p { pn } else { Mat4::IDENTITY };
                let q = (pn4 * p.view).inverse() * v0;
                q.truncate() / q.w
            } else if am == 0 || am == 0xe || am == 0xf || am == 0x14 {
                let q = p.c10 * v0;
                q.truncate() / q.w
            } else {
                let pr = if has_p { Mat4::from_cols(pm.x_axis, pm.y_axis, pm.z_axis, Vec4::W) } else { Mat4::IDENTITY };
                let q = (pr * p.view_rot).inverse() * v0;
                q.truncate() / q.w
            };
            let c = dv.cross(v);
            if dv.dot(dv) > 0.0 && c.dot(c) > 0.0 {
                let x = dv.normalize();
                l3 = Mat3::from_cols(x, c.normalize(), Vec3::new(-x.y, x.x, 0.0)) * l3;
            } else {
                degenerate = true;
            }
        } else if dv.dot(dv) > 0.0 {
            let yaw = -dv.z.atan2(dv.x);
            let mut o = rot_y(yaw);
            if omode != 2 {
                o = rot_y(yaw) * rot_z(dv.y.atan2(Vec2::new(dv.x, dv.z).length()));
            }
            l3 = o * l3;
        }
    }
    let wpos = if has_p { pm.transform_point3(pos * a) } else { pos };
    let bboard = flags & 1 != 0 && flags & 0x1c0 == 0;
    let screen = flags & 4 != 0 && flags & 8 != 0;
    let ev = if flags & 0x20000 != 0 {
        let t = if has_p { pm.w_axis.truncate() } else { Vec3::ZERO };
        p.view.transform_point3(t) + Vec3::new(pos.x, if bboard { -pos.y } else { pos.y }, pos.z)
    } else if flags & 4 != 0 {
        if flags & 8 != 0 { pos } else { p.view_rot.transform_vector3(pos) }
    } else {
        p.view.transform_point3(wpos)
    };
    let sel = (flags >> 13) & 3;
    let xm = if flags & 8 != 0 {
        Mat4::IDENTITY
    } else {
        match sel {
            1 => p.d10,
            2 => p.d50,
            3 => p.c10,
            _ => p.view_rot,
        }
    };
    let mv = if bboard || screen {
        let m = if !screen { rot_x(PI) * l3 } else { Mat3::from_cols(l3.x_axis, -l3.y_axis, l3.z_axis) };
        let mut t = ev;
        let (mut c0, mut c1) = (m.x_axis, m.y_axis);
        if screen && t.z.abs() >= 0.2 {
            t.z = -t.z;
            t.y = -t.y;
        } else if t.z.abs() < 0.2 && t.z != 0.0 {
            let q = 0.2 / t.z;
            t.z = -0.2;
            c0.x *= q;
            c1.y *= q;
            t.x *= q;
            t.y *= -q;
        }
        m4(Mat3::from_cols(c0, c1, m.z_axis), t)
    } else if flags & 4 != 0 {
        xm * m4(l3, pos)
    } else if flags & 0x20000 != 0 {
        m4(l3, ev)
    } else {
        let base = if sel == 0 && has_p { m3(&pm) * l3 } else { l3 };
        m4(m3(&xm) * base, ev)
    };
    // Sort key +0x12c (FUN_100440d0).
    let bias = e.f(w::BIAS);
    let mut key = bias;
    if flags & 0x400000 == 0 {
        key = bias - ev.z;
        if screen && bias.abs() > 0.03 {
            key = (1.0 - bias) - ev.z;
        }
    }
    if flags & 0x8000000 != 0 {
        key = bias - ev.z + 400.0;
    }
    let mut pbias = 0.0;
    if bias != 0.0 && flags & 0x8400000 == 0 {
        let z = mv.w_axis.z.abs();
        if z <= 32.0 {
            let tt = 1.0 - z / 32.0;
            pbias = tt * tt * tt * 0.03 * bias;
        }
    }
    let fade = e.f(w::FADE);
    let drawn = fade >= 0.01 && !degenerate;
    let kind = e.u(w::KIND);
    if drawn && (kind == dk::SPRITE || kind == dk::BATCHED) && e.u(w::FRAME) >= e.u(w::FRAMES) {
        e.el[w::FRAME] = 0;
    }
    out[..16].copy_from_slice(&mv.to_cols_array());
    // TFACTOR (FUN_1003d4f0).
    let kf = fade * e.f(w::ALPHA);
    let mut alpha = e.cb(3);
    if kf < 1.0 {
        alpha = ((alpha as f32 * kf).max(0.0) as u32) & 0xff;
    }
    let mode = e.u(w::BLEND);
    if mode & 0xff == 0x62 {
        alpha = (mode >> 8) & 0xff;
    }
    if mode & 0xff == 0x64 || mode & 0xff == 0x68 {
        alpha = (2 * ((mode >> 8) & 0xff)).min(255);
    }
    out[16] = e.cb(2) as f32 / 255.0;
    out[17] = e.cb(1) as f32 / 255.0;
    out[18] = e.cb(0) as f32 / 255.0;
    out[19] = alpha as f32 / 255.0;
    let stt = e.u(w::STATE);
    out[20] = if stt & st::SCROLL_U != 0 { e.f(w::UV) } else { 0.0 };
    out[21] = if stt & st::SCROLL_V != 0 { e.f(w::UV + 1) } else { 0.0 };
    out[22] = e.u(w::FRAME) as f32;
    let weather_off = e.u(w::GEN_BITS) & 0x8000 != 0
        && p.density == 0.0
        && (kind == dk::MESH || kind == dk::MORPH || kind == dk::DIST_MODEL);
    out[23] = if drawn && !weather_off && !born { 1.0 } else { 0.0 };
    out[24] = pbias;
    if kind == dk::MORPH || kind == dk::DIST_MORPH {
        let kk = e.u(w::FRAMES).min(5) as usize;
        let sum: f32 = (0..kk).map(|q| e.f(w::MORPH_W + q)).sum();
        let mut best = 0;
        for q in 1..kk {
            if e.f(w::MORPH_PREV + q) > e.f(w::MORPH_PREV + best) {
                best = q;
            }
        }
        for q in 0..5 {
            let mut wq = 0.0;
            if q < kk {
                wq = if sum < 1.17549435e-38 { if q == best { 1.0 } else { 0.0 } } else { e.f(w::MORPH_W + q) / sum };
            }
            out[32 + q] = wq;
            e.set(w::MORPH_PREV + q, e.f(w::MORPH_W + q));
        }
    }
    if flags & 0x10000 != 0 && (kind == dk::MORPH || kind == dk::MESH) {
        if let Some(light) = p.light {
            let mut bm = Mat4::from_mat3(m3(&xm));
            let r3 = rot_y(4.712389);
            if has_p && e.u(w::GEN_BITS) & 2 == 0 {
                bm = pm.inverse() * Mat4::from_mat3(r3) * bm;
            }
            if (1..=2).contains(&omode) && flags & 1 != 0 {
                bm = Mat4::from_mat3(rot_y(PI) * m3(&p.view));
            }
            let l = bm.transform_point3(light).normalize();
            out[37] = l.x;
            out[38] = l.y;
            out[39] = l.z;
        }
    }
    if kind == dk::GROUND_PROJ {
        for k in 0..3 {
            let c = l3.col(k);
            out[32 + 3 * k] = c.x;
            out[33 + 3 * k] = c.y;
            out[34 + 3 * k] = c.z;
        }
        out[25] = wpos.x;
        out[26] = wpos.y;
        out[27] = wpos.z;
    }
    if kind == dk::BATCHED {
        let nn = e.u(w::PART_N);
        let mut n = nn;
        if nn >= 20 && (e.u(w::GEN_BITS) >> 8) & 1 != 0 {
            n = (nn as f32 * p.density * 0.5) as u32;
        }
        let shown = if n > 0 { (2 * n + 1) / 3 } else { 0 };
        out[25] = shown as f32;
        out[26] = e.f(w::PART_T);
        out[27] = e.f(w::DRAG);
        let g = e.v3(w::GRAVITY);
        out[28] = g.x;
        out[29] = g.y;
        out[30] = g.z;
        let prot = if has_p { Mat4::from_cols(pm.x_axis, pm.y_axis, pm.z_axis, Vec4::W) } else { Mat4::IDENTITY };
        let m1 = p.inv_view_rot * prot;
        for k in 0..3 {
            let c = m1.col(k);
            out[32 + 4 * k] = c.x;
            out[33 + 4 * k] = c.y;
            out[34 + 4 * k] = c.z;
        }
        if drawn && n > 0 {
            e.set(w::PART_T, e.f(w::PART_T) + dt);
        }
    }
    bk[back::KEY] = key.to_bits();
    bk[back::STATUS] = kill | if drawn { back::DRAWN } else { 0 };
    for k in 0..3 {
        bk[back::WORLD + k] = wpos[k].to_bits();
        bk[back::ROT + k] = rv[k].to_bits();
        bk[back::SCALE + k] = sc[k].to_bits();
    }
    bk[back::COLOR] = e.u(w::COLOR);
    bk[back::SERIAL] = e.u(w::SERIAL);
    let lp = e.v3(w::POS);
    let k2 = e.u(w::OP2_SLOT);
    let vel = if k2 != NONE { e.slv3(k2 as usize) } else { Vec3::ZERO };
    for k in 0..3 {
        bk[back::LPOS + k] = lp[k].to_bits();
        bk[back::VEL + k] = vel[k].to_bits();
    }
    bk[back::FLASH] = flash[0] | (flash[1] << 8) | (flash[2] << 16);
    bk[back::UV] = e.u(w::UV);
    bk[back::UV + 1] = e.u(w::UV + 1);
    bk[back::BIAS] = e.u(w::BIAS);
    let lit = kind == dk::LIGHT;
    bk[back::L_INT] = if lit { e.u(w::L_INT) } else { 0 };
    bk[back::L_RANGE] = if lit { e.u(w::L_RANGE) } else { 0 };
    let gb = e.u(w::GEN_BITS);
    let mut bst = 0;
    if gb & (1 << 23) != 0 {
        let k = ((gb >> 24) & 0x3f) as usize;
        let n = (gb >> 30) as usize;
        bk[back::SLOT_A] = e.sl(k + n);
        bk[back::SLOT_B] = e.sl(k + 3);
        bst = back::SLOTS | ((n as u32) << 8);
    }
    if lit {
        bst |= back::LIGHT;
    }
    bk[back::STATUS] |= bst;
    e.set(w::KEY_PREV, key);
}

/// The op-0x6e crossfade factor (weight of key 0; key 1 gets 1 - f), the retail order of tests.
fn crossfade(dd: f32, a: f32, nb: f32, c: f32, ee: f32) -> f32 {
    if dd < a {
        0.0
    } else if dd < nb {
        1.0 - (dd - nb) / (a - nb)
    } else if dd < c {
        1.0
    } else if dd < ee {
        1.0 - (dd - c) / (ee - c)
    } else {
        0.0
    }
}

/// render/effects.rs key_words as pairs: the number of curves, each curve's (start past the table, count), then the
/// keys (time, value).
pub fn key_pairs(desc: &[[u32; 2]], keys: &[[f32; 2]]) -> Vec<[u32; 2]> {
    let base = 1 + desc.len() as u32;
    let mut out = Vec::with_capacity(base as usize + keys.len());
    out.push([desc.len() as u32, 0]);
    out.extend(desc.iter().map(|&[start, count]| [start + base, count]));
    out.extend(keys.iter().map(|&[t, v]| [t.to_bits(), v.to_bits()]));
    out
}

/// The frame's Params from the view (render/effects.rs update / view_set).
pub fn params(f: &crate::fx::Frame, density: f32, light: Option<Vec3>) -> Params {
    let [b90, d10, d50, c10] = super::effects::view_set(f.view);
    Params {
        dt: f.dt,
        seconds: f.seconds,
        dayfrac: f.dayfrac,
        view: f.view,
        view_rot: b90,
        d10,
        d50,
        c10,
        inv_view_rot: b90.inverse(),
        eye: f.eye,
        moon_phase: f.moon_phase as f32,
        weekday: f.weekday as f32,
        density,
        area: f.area_light,
        light,
        focal: f.focal,
    }
}
