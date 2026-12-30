//! The character creator's 3-D preview, as the desktop's client/creator.rs: the "dancer" performance (or its idle
//! loop with an orbit camera) drawn over the lobby zone 744 lit at 11:00 'suny' (FUN_1022ef00), the zone drawn
//! from the dancer's camera (FUN_102451f0). The dancer is skinned and shaded on the CPU once a 30 Hz frame
//! (render/dancer.rs build_draws, copied here: the Vita has no wgpu), then drawn with the matching blend states
//! over a cleared depth buffer (FUN_10245ab0), its planar shadow first.

use super::select3d::{self, Gl};
use crate::dat::DatIndex;
use crate::dat::dancer::{
    self, Channels, Model, SkinPrep, Skinned,
    creator::{BODY_SCALE, LIGHTS, MODEL_GROUP, MOTION_GROUP},
};
use crate::dat::zone::{self, Keys, ZoneScene};
use crate::render;
use crate::render::gl::*;
use crate::render::zone::{Atmos, ZoneGpu};
use crate::render::{TextureSet, compile, link, uniform};
use anyhow::{Context, Result};
use glam::{Mat3, Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// Lobby clock for the creator (FUN_1022ef00: FUN_10184f30(0xb)).
const MINUTE: f32 = 11.0 * 60.0;
/// Dancer units per zone unit: FUN_102451f0 scales the camera translation by 0.1.
const ZONE_SCALE: f32 = 0.1;
/// Shadow light 4 (FUN_10245bc0: not camera-attached): 72 degrees up toward +x.
const SHADOW_LIGHT: Vec3 = Vec3::new(0.30902, 0.95106, 0.0);
const BAD: u32 = 0xEFBE_DDBA;

/// The zone behind the dancer, loaded on a thread.
pub struct Backdrop {
    scene: ZoneScene,
    atmos: Atmos,
    /// Shadow colour c = background sun colour / 4 (light 4, FUN_10245bc0 / FUN_1017ff50).
    shadow_c: Vec3,
}

impl Backdrop {
    pub fn load(index: &DatIndex, keys: &Keys) -> Result<Self> {
        let t = std::time::Instant::now();
        let file = index.read(zone::file_id(select3d::ZONE))?;
        let mut scene = zone::load_scene(keys, &file)?;
        scene.collision = None;
        let atmos = select3d::atmos_at(&file, select3d::ZONE, "suny", MINUTE);
        let env = crate::dat::weather::ZoneWeather::parse(&file).ok().and_then(|w| w.at("suny", MINUTE));
        let shadow_c = env.map_or(Vec3::splat(0.2), |e| {
            Vec3::new(e.bg.sun[0] as f32, e.bg.sun[1] as f32, e.bg.sun[2] as f32) / 255.0 / 4.0
        });
        log::info!("creator backdrop: zone {} loaded in {:.2?}; {}", select3d::ZONE, t.elapsed(), super::heap_line());
        Ok(Self { scene, atmos, shadow_c })
    }
}

/// One race / face's dancer models, performance and idle channels and the two recorded cameras.
pub struct Dancer {
    race: usize,
    face: usize,
    body: Model,
    head: Model,
    body_prep: SkinPrep,
    head_prep: SkinPrep,
    perf: (Channels, Channels),
    idle: (Channels, Channels),
    cams: [(Channels, Channels); 2],
    /// Performance foley: (body frame, se id).
    foley: Vec<(f32, u32)>,
}

/// Creator foley (client/creator.rs load_foley): "OC:01.00" trigger tracks {type, frame, value}; type 0 plays the
/// "SeSep" resource named "%04d" (value) from 31736 + race, whose u32 @8 is the se id.
fn load_foley(index: &DatIndex, race: usize) -> Result<Vec<(f32, u32)>> {
    let trig = index.read(31728 + race as u32)?;
    let sounds = index.read(31736 + race as u32)?;
    let ids: HashMap<String, u32> = crate::dat::chunks(&sounds)?
        .iter()
        .filter(|c| c.kind == 0x3d && c.data.len() >= 12 && c.data.starts_with(b"SeSep"))
        .map(|c| (c.name(), u32::from_le_bytes(c.data[8..12].try_into().unwrap())))
        .collect();
    let u = |o: usize| trig.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    anyhow::ensure!(trig.starts_with(b"OC:01.00"), "not a trigger file");
    let tracks = u(16).unwrap_or(0);
    let mut out = Vec::new();
    let mut at = 24;
    for t in 0..tracks {
        let n = u(at + 4).context("short trigger file")? as usize;
        at += 12;
        for e in 0..n {
            let (kind, frame, value) =
                (u(at + e * 12).unwrap_or(1), u(at + e * 12 + 4).unwrap_or(0), u(at + e * 12 + 8).unwrap_or(0));
            if t == 0
                && kind == 0
                && let Some(&id) = ids.get(&format!("{value:04}"))
            {
                out.push((frame as f32, id));
            }
        }
        at += n * 12;
    }
    Ok(out)
}

impl Dancer {
    pub fn load(index: &DatIndex, race: usize, face: usize) -> Result<Self> {
        let t = std::time::Instant::now();
        let (mg, mo) = (MODEL_GROUP[race], MOTION_GROUP[race]);
        let load = |id: u32, tag: &str| -> Result<Model> {
            dancer::load_model(&index.read(id)?, &index.read(id + 1)?, tag)
                .with_context(|| format!("dancer model {id}"))
        };
        let chan = |id: u32| -> Result<Channels> {
            dancer::parse_channels(&index.read(id)?).with_context(|| format!("channels {id}"))
        };
        let f = face as u32;
        let (body, head) = (load(mg + 2, "b:")?, load(mg + 4 + 2 * f, "h:")?);
        let d = Self {
            race,
            face,
            body_prep: dancer::skin_prep(&body),
            head_prep: dancer::skin_prep(&head),
            body,
            head,
            perf: (chan(mo + 8)?, chan(mo + 0xe + 6 * f)?),
            idle: (chan(mo + 9)?, chan(mo + 0xf + 6 * f)?),
            cams: [(chan(mo)?, chan(mo + 1)?), (chan(mo + 2)?, chan(mo + 3)?)],
            foley: load_foley(index, race).unwrap_or_else(|e| {
                log::warn!("creator foley {race}: {e:#}");
                Vec::new()
            }),
        };
        let verts: usize = d.body.shapes.iter().chain(&d.head.shapes).map(|s| s.pos.len()).sum();
        log::info!(
            "creator dancer: race {race} face {face} loaded in {:.2?} ({verts} vertices, {} textures); {}",
            t.elapsed(),
            d.body.textures.len() + d.head.textures.len(),
            super::heap_line()
        );
        Ok(d)
    }
}

/// Hair A / B: a head shape's "CHG1" material switched to "CHG2" (creatorshot.rs apply_hair, as a lookup so the
/// model stays shared between the pose threads).
fn hair_shader(m: &Model, s: &dancer::Shape, hair: usize) -> usize {
    let want = (b'1' + hair.min(1) as u8) as char;
    let Some(name) = m.materials.get(s.shader) else { return s.shader };
    let Some(at) = name.find("CHG") else { return s.shader };
    let mut alt = name.clone();
    alt.replace_range(at + 3..at + 4, &want.to_string());
    m.materials.iter().position(|n| *n == alt).unwrap_or(s.shader)
}

// ---- The shading passes (render/dancer.rs build_draws, unchanged in logic) ----

#[derive(Clone, Copy)]
struct Light {
    dir: Vec3,
    color: f32,
    frame: Mat3,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blend {
    Opaque,
    Alpha,
    Add,
    DstAlphaAdd,
    AlphaOnly,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DVertex {
    pos: [f32; 3],
    uv0: [f32; 2],
    uv1: [f32; 2],
    col: [u8; 4],
}

fn col8(c: [f32; 4]) -> [u8; 4] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

struct DDraw {
    verts: Vec<DVertex>,
    /// Index into Posed.indices (the shape's triangle corners, shared by its passes).
    indices: usize,
    tex0: Option<String>,
    tex1: Option<String>,
    blend: Blend,
    zwrite: bool,
    op0: u32,
    op1: u32,
    aref: f32,
}

fn wf(w: &[u32], i: usize) -> f32 {
    f32::from_bits(w[i])
}
fn wt(w: &[u32], i: usize) -> Option<usize> {
    (w[i] != BAD).then_some(w[i] as usize)
}

fn d3d_light(n: Vec3, emissive: Vec3, diffuse: Vec3, lights: &[Light]) -> Vec3 {
    let mut c = emissive;
    for l in lights {
        c += diffuse * l.color * n.dot(l.dir).max(0.0);
    }
    c.clamp(Vec3::ZERO, Vec3::ONE)
}

fn reflect(p: Vec3, n: Vec3, eye: Vec3) -> Vec3 {
    let v = (p - eye).normalize_or_zero();
    v - 2.0 * v.dot(n) * n
}

fn env_uv(p: Vec3, n: Vec3, eye: Vec3) -> [f32; 2] {
    let r = reflect(p, n, eye);
    [(r.x + 1.0) * 0.5, (r.y + 1.0) * 0.5]
}

fn phong_uv(p: Vec3, n: Vec3, eye: Vec3, l0: &Light, size: f32) -> ([f32; 2], f32) {
    let q = l0.frame.transpose() * reflect(p, n, eye);
    let k = (1.0 - size) + 0.3;
    ([(q.x * k + 1.0) * 0.5, (q.y * k + 1.0) * 0.5], if q.z < 0.0 { 0.0 } else { 1.0 })
}

/// Every shape's passes of one model (file order); "_sort" shapes' triangle runs back to front along `fwd`.
fn build_draws(
    m: &Model,
    sk: &[Skinned],
    eye: Vec3,
    fwd: Vec3,
    lights: &[Light],
    out: &mut Vec<DDraw>,
    indices: &mut Vec<Vec<u16>>,
    hair: Option<usize>,
) {
    let has_alpha = |t: Option<usize>| t.and_then(|i| m.textures.get(i)).is_some_and(|t| t.format == 1);
    let tname = |t: Option<usize>| t.and_then(|i| m.textures.get(i)).map(|t| t.name.clone());
    for (s, k) in m.shapes.iter().zip(sk) {
        let Some(sh) = m.shaders.get(hair.map_or(s.shader, |h| hair_shader(m, s, h))) else { continue };
        let w = &sh.words;
        let n = k.pos.len();
        if n == 0 || n > 65536 {
            continue;
        }
        let mut tris = s.tris.clone();
        if s.sorted {
            let key = |t: &[u32; 3]| {
                (k.pos[t[0] as usize] + k.pos[t[1] as usize] + k.pos[t[2] as usize] - 3.0 * eye).dot(fwd)
            };
            for &(a, c) in &s.list_runs {
                tris[a..a + c].sort_by(|x, y| key(y).total_cmp(&key(x)));
            }
        }
        let idx = indices.len();
        indices.push(tris.iter().flatten().map(|&i| i as u16).collect());
        let vert = |i: usize, uv1: [f32; 2], col: [f32; 4]| DVertex {
            pos: k.pos[i].to_array(),
            uv0: s.uv[i],
            uv1,
            col: col8(col),
        };
        let push = |out: &mut Vec<DDraw>, verts, tex0, tex1, blend, zwrite, op0, op1, aref| {
            out.push(DDraw { verts, indices: idx, tex0, tex1, blend, zwrite, op0, op1, aref })
        };
        let col = Vec3::new(wf(w, 0xa), wf(w, 0xb), wf(w, 0xc));
        let (amb, kd) = (wf(w, 0xd), wf(w, 0xe));
        match sh.kind {
            0xF0001 => {
                if w[0x23] == 0 || wf(w, 0x11) >= 0.999 {
                    continue;
                }
                let uam = w[0x28];
                let alpha = 1.0 - wf(w, 0x11);
                let lit: Vec<[f32; 4]> = (0..n)
                    .map(|i| {
                        let c =
                            if w[0x26] != 0 { d3d_light(k.normal[i], col * amb, col * kd, lights) } else { Vec3::ONE };
                        [c.x, c.y, c.z, alpha]
                    })
                    .collect();
                let ct = wt(w, 0x13);
                let blend = if has_alpha(ct) && uam & 1 != 0 { Blend::Alpha } else { Blend::Opaque };
                push(
                    out,
                    (0..n).map(|i| vert(i, [0.0; 2], lit[i])).collect(),
                    tname(ct),
                    None,
                    blend,
                    true,
                    0,
                    0,
                    -1.0,
                );
                let mut op = 0;
                if let Some(env) = wt(w, 0x14) {
                    let b = if uam & 4 != 0 { Blend::DstAlphaAdd } else { Blend::Add };
                    let v = (0..n)
                        .map(|i| DVertex { uv0: env_uv(k.pos[i], k.normal[i], eye), ..vert(i, [0.0; 2], [1.0; 4]) })
                        .collect();
                    push(out, v, tname(Some(env)), None, b, true, 1, 0, -1.0);
                    op = 1;
                }
                let mask = wt(w, 0x17);
                if mask.is_some() {
                    let v = (0..n).map(|i| vert(i, [0.0; 2], [1.0; 4])).collect();
                    push(out, v, tname(mask), None, Blend::AlphaOnly, true, 1, 0, -1.0);
                    op = 1;
                }
                if let Some(ph) = wt(w, 0x16) {
                    let b = if uam & 2 == 0 && mask.is_none() { Blend::Add } else { Blend::DstAlphaAdd };
                    let v = (0..n)
                        .map(|i| {
                            let (uv, h) = phong_uv(k.pos[i], k.normal[i], eye, &lights[0], wf(w, 0x20));
                            DVertex { uv0: uv, ..vert(i, [0.0; 2], [h; 4]) }
                        })
                        .collect();
                    push(out, v, tname(Some(ph)), None, b, false, op, 0, -1.0);
                }
            }
            0xF0002 => {
                if w[0x13] & 6 == 6 {
                    continue;
                }
                let uam = w[0x59];
                let back = wf(w, 0x16);
                let sc = 15.0 / (back + 1.0001);
                let ramp = |j: usize| Vec3::new(wf(w, 0x17 + 4 * j), wf(w, 0x18 + 4 * j), wf(w, 0x19 + 4 * j));
                let lit: Vec<[f32; 4]> = (0..n)
                    .map(|i| {
                        let mut c = Vec3::ZERO;
                        for l in lights {
                            let x = (sc * k.normal[i].dot(l.dir) + sc * back).max(0.0);
                            let j = (x as usize).min(14);
                            let f = x - j as f32;
                            c += (ramp(j) * (1.0 - f) + ramp(j + 1) * f) * l.color;
                        }
                        let c = c.clamp(Vec3::ZERO, Vec3::ONE);
                        [c.x, c.y, c.z, 1.0]
                    })
                    .collect();
                let ct = wt(w, 0x14);
                let blend = if has_alpha(ct) && uam & 1 != 0 { Blend::Alpha } else { Blend::Opaque };
                push(
                    out,
                    (0..n).map(|i| vert(i, [0.0; 2], lit[i])).collect(),
                    tname(ct),
                    None,
                    blend,
                    true,
                    0,
                    0,
                    -1.0,
                );
                if let Some(ph) = wt(w, 0x15).filter(|_| wf(w, 0x58) > 0.001) {
                    let b = if uam & 2 != 0 { Blend::DstAlphaAdd } else { Blend::Add };
                    let v = (0..n)
                        .map(|i| {
                            let (uv, h) = phong_uv(k.pos[i], k.normal[i], eye, &lights[0], wf(w, 0x57));
                            DVertex { uv0: uv, ..vert(i, [0.0; 2], [h; 4]) }
                        })
                        .collect();
                    push(out, v, tname(Some(ph)), None, b, false, 0, 0, -1.0);
                }
            }
            0xF0005 => {
                if w[0x14] == 0 || w[0x13] & 6 == 6 {
                    continue;
                }
                let mode = w[0x16];
                let by_v = mode != 1;
                let l0 = lights[0].dir;
                let ct = wt(w, 0x18);
                let v = (0..n)
                    .map(|i| {
                        let (p, nn) = (k.pos[i], k.normal[i]);
                        let t = if by_v { k.binormal[i] } else { k.tangent[i] };
                        let vv = (p - eye).normalize_or_zero();
                        let uv1 = [if by_v { s.uv[i][0] } else { s.uv[i][1] }, vv.dot(t) - l0.dot(t)];
                        let c = d3d_light(nn, col * amb, col * kd, lights);
                        vert(i, uv1, [c.x, c.y, c.z, nn.dot(l0).max(0.0)])
                    })
                    .collect();
                let blend = if has_alpha(ct) { Blend::Alpha } else { Blend::Opaque };
                let aref = if w[0x15] != 0 { 0x5f as f32 / 255.0 } else { -1.0 };
                push(out, v, tname(ct), tname(wt(w, 0x19)), blend, true, 0, 1, aref);
            }
            _ => {}
        }
    }
}

// ---- GL ----

const VS: &str = r#"
uniform float4x4 vp;
void main(float3 pos, float2 uv0, float2 uv1, float4 col,
          float2 out vUv0 : TEXCOORD0, float2 out vUv1 : TEXCOORD1, float4 out vCol : TEXCOORD2,
          float4 out gl_Position : POSITION)
{
    gl_Position = mul(float4(pos, 1.0f), vp);
    vUv0 = uv0;
    vUv1 = uv1;
    vCol = col;
}
"#;

const FS: &str = r#"
uniform sampler2D t0;
uniform sampler2D t1;
uniform float4 op;
float4 main(float2 vUv0 : TEXCOORD0, float2 vUv1 : TEXCOORD1, float4 vCol : TEXCOORD2)
{
    float4 c0 = tex2D(t0, vUv0);
    float4 c1 = tex2D(t1, vUv1);
    if (op.w < 0.5f) c0 = float4(1.0f, 1.0f, 1.0f, 1.0f);
    float4 o = float4(c0.rgb * vCol.rgb, c0.a);
    if (op.x > 1.5f) o = float4(0.0f, 0.0f, 0.0f, 1.0f);
    else if (op.x > 0.5f) o = c0;
    if (op.y > 0.5f) o = float4(min(o.rgb + vCol.a * c1.rgb, float3(1.0f, 1.0f, 1.0f)), o.a);
    if (op.z >= 0.0f && o.a < op.z) discard;
    return o;
}
"#;

/// Planar shadow (FUN_10297e20): flattened onto y = 0 along the light, depth pinned near the far plane so a
/// pixel is darkened once; colour multiplied into the target.
const SHADOW_VS: &str = r#"
uniform float4x4 vp;
uniform float3 light;
void main(float3 pos, float4 out gl_Position : POSITION)
{
    float3 p = float3(pos.x - pos.y * light.x / light.y, 0.0f, pos.z - pos.y * light.z / light.y);
    float4 c = mul(float4(p, 1.0f), vp);
    c.z = c.w * 0.99999f;
    gl_Position = c;
}
"#;

const SHADOW_FS: &str = r#"
uniform float3 mult;
float4 main()
{
    return float4(mult, 1.0f);
}
"#;

pub struct Programs {
    prog: GLuint,
    vp: GLint,
    op: GLint,
    shadow: GLuint,
    s_vp: GLint,
    s_light: GLint,
    s_mult: GLint,
}

impl Programs {
    pub fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "dancer vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, FS, "dancer fragment")?;
        let prog = link(vs, fs, "dancer", &["pos", "uv0", "uv1", "col"])?;
        let svs = compile(GL_CG_VERTEX_SHADER_EXT, SHADOW_VS, "dancer shadow vertex")?;
        let sfs = compile(GL_CG_FRAGMENT_SHADER_EXT, SHADOW_FS, "dancer shadow fragment")?;
        let shadow = link(svs, sfs, "dancer shadow", &["pos"])?;
        unsafe {
            glUseProgram(prog);
            glUniform1i(uniform(prog, "t0"), 0);
            glUniform1i(uniform(prog, "t1"), 1);
        }
        Ok(Self {
            vp: uniform(prog, "vp"),
            op: uniform(prog, "op"),
            prog,
            s_vp: uniform(shadow, "vp"),
            s_light: uniform(shadow, "light"),
            s_mult: uniform(shadow, "mult"),
            shadow,
        })
    }
}

/// A 30 Hz frame's passes and the camera they were made for.
struct Posed {
    /// (dancer generation, frame, view, hair).
    tick: (u32, i64, u8, usize),
    draws: Vec<DDraw>,
    indices: Vec<Vec<u16>>,
    cam: Mat4,
    fov: f32,
    /// The posed model's box (the idle view's orbit camera).
    bounds: (Vec3, Vec3),
    ms: f32,
}

/// What the pose thread is asked.
enum Req {
    Dancer(u32, Arc<Dancer>),
    Pose { tick: (u32, i64, u8, usize), orbit: f32 },
}

/// The idle view's orbit camera round the posed box.
fn orbit_cam(bounds: (Vec3, Vec3), orbit: f32) -> Mat4 {
    let (lo, hi) = bounds;
    let c = (lo + hi) / 2.0;
    let dist = (hi.y - lo.y).max(1.0) * 2.4;
    let eye = c + Vec3::new(orbit.sin() * dist, 0.0, orbit.cos() * dist);
    glam::camera::rh::view::look_at_mat4(eye, c, Vec3::Y).inverse()
}

/// One frame's skinning, camera and passes (the desktop's Creator::render up to the GPU upload).
fn pose(d: &Dancer, tick: (u32, i64, u8, usize), orbit: f32) -> Posed {
    let t0 = std::time::Instant::now();
    let frame = tick.1 as f32;
    let view = tick.2;
    let idle = view == 2;
    let (bc, hc) = if idle { (&d.idle.0, &d.idle.1) } else { (&d.perf.0, &d.perf.1) };
    let fr = |c: &Channels| frame.min(c.frames as f32 - 1.0).max(0.0);
    let (bf, hf) = (bc.sample(fr(bc)), hc.sample(fr(hc)));
    // Body scale by race and face about the body root (FUN_102460b0 / FUN_10245500); the head is not scaled.
    let s = BODY_SCALE[d.race.min(7)][d.face.min(7)];
    let root = dancer::pose(&d.body.bones, Some(&bf)).first().map_or(Vec3::ZERO, |m| m.w_axis.truncate());
    let mut bs = dancer::skin_shapes_with(&d.body, &d.body_prep, Some(&bf));
    let hs = dancer::skin_shapes_with(&d.head, &d.head_prep, Some(&hf));
    for sk in &mut bs {
        for p in &mut sk.pos {
            *p = root + (*p - root) * s;
        }
    }
    let bounds = bs
        .iter()
        .chain(&hs)
        .flat_map(|k| k.pos.iter())
        .fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let (cam, fov) = if !idle {
        let (fc, cc) = &d.cams[view as usize];
        let f = frame.min(cc.frames as f32 - 1.0).max(0.0);
        let (fov, m) = (fc.sample(f)[0], cc.sample(f));
        (
            Mat4::from_cols_array(&[
                m[0], m[4], m[8], m[12], m[1], m[5], m[9], m[13], m[2], m[6], m[10], m[14], m[3], m[7], m[11], m[15],
            ]),
            fov,
        )
    } else {
        (orbit_cam(bounds, orbit), 30.0)
    };
    // Lights ride on the camera (FUN_10266820).
    let rcam = Mat3::from_mat4(cam);
    let lights: Vec<Light> = LIGHTS
        .iter()
        .map(|(q, c)| {
            let frame = rcam * Mat3::from_quat(Quat::from_array(*q).normalize());
            Light { dir: frame.z_axis.normalize(), color: *c, frame }
        })
        .collect();
    let (eye, fwd) = (cam.w_axis.truncate(), -cam.z_axis.truncate().normalize());
    let mut draws = Vec::new();
    let mut indices = Vec::new();
    build_draws(&d.body, &bs, eye, fwd, &lights, &mut draws, &mut indices, None);
    build_draws(&d.head, &hs, eye, fwd, &lights, &mut draws, &mut indices, Some(tick.3));
    Posed { tick, draws, indices, cam, fov, bounds, ms: t0.elapsed().as_secs_f32() * 1000.0 }
}

/// A pose thread: it answers one pose request at a time. A pose takes 36-45 ms on the console, more than a 30 Hz
/// frame, so two of them take frames in turn (and off the main thread).
fn pose_thread(rx: Receiver<Req>, tx: std::sync::mpsc::Sender<(usize, Posed)>, me: usize) {
    let mut dancer: Option<(u32, Arc<Dancer>)> = None;
    while let Ok(req) = rx.recv() {
        match req {
            Req::Dancer(generation, d) => dancer = Some((generation, d)),
            Req::Pose { tick, orbit } => {
                let posed = match &dancer {
                    Some((generation, d)) if *generation == tick.0 => Some(pose(d, tick, orbit)),
                    _ => None,
                };
                // An answer always goes back, so the thread counts as free again.
                let p = posed.unwrap_or(Posed {
                    tick,
                    draws: Vec::new(),
                    indices: Vec::new(),
                    cam: Mat4::IDENTITY,
                    fov: 30.0,
                    bounds: (Vec3::ZERO, Vec3::ZERO),
                    ms: -1.0,
                });
                if tx.send((me, p)).is_err() {
                    break;
                }
            }
        }
    }
}

/// What the main thread keeps of the dancer shown.
struct Shown {
    race: usize,
    face: usize,
    generation: u32,
    foley: Vec<(f32, u32)>,
    perf_len: usize,
    idle_len: usize,
}

pub struct Scene {
    backdrop: Option<Backdrop>,
    backdrop_rx: Option<Receiver<Result<Backdrop>>>,
    zone: Option<ZoneGpu>,
    shown: Option<Shown>,
    generation: u32,
    dancer_rx: Option<(Receiver<Result<Dancer>>, (usize, usize))>,
    /// The dancer's textures, for its generation.
    textures: Option<(u32, TextureSet)>,
    hair: usize,
    /// The pose threads and the request each has out.
    to_pose: Vec<std::sync::mpsc::Sender<Req>>,
    from_pose: Receiver<(usize, Posed)>,
    asked: Vec<Option<(u32, i64, u8, usize)>>,
    /// Performance frame (30 a second), view mode and the idle view's orbit angle.
    frame: f32,
    view: u8,
    orbit: f32,
    posed: Option<Posed>,
    /// The race whose music should start now (a new race, or the performance looped).
    pub restarted: Option<usize>,
    /// Foley se ids due this frame.
    pub sounds: Vec<u32>,
    /// Off on the nation step: only the zone stays.
    pub show_dancer: bool,
    index: Arc<DatIndex>,
    /// The dancer's programs failed: the zone alone.
    failed: bool,
    pose_ms: f32,
    /// Main-loop frames and poses taken since the last log line.
    frames: u32,
    poses: u32,
    logged: std::time::Instant,
}

impl Scene {
    pub fn open(index: Arc<DatIndex>, keys: Arc<Keys>) -> Self {
        let (tx, rx) = channel();
        let i2 = index.clone();
        let spawned = std::thread::Builder::new().name("creator-zone".into()).stack_size(256 << 10).spawn(move || {
            super::sys::pin("creator-zone", 0b110);
            let _ = tx.send(Backdrop::load(&i2, &keys));
        });
        if let Err(e) = spawned {
            log::warn!("creator backdrop: no thread: {e}");
        }
        let (posed_tx, from_pose) = channel();
        let mut to_pose = Vec::new();
        for (me, core) in [(0usize, 0b010u8), (1, 0b100)] {
            let (req_tx, req_rx) = channel();
            let posed_tx = posed_tx.clone();
            let name = format!("dancer-pose{me}");
            let spawned = std::thread::Builder::new().name(name.clone()).stack_size(512 << 10).spawn(move || {
                super::sys::pin(&name, core);
                pose_thread(req_rx, posed_tx, me);
            });
            match spawned {
                Ok(_) => to_pose.push(req_tx),
                Err(e) => log::warn!("creator dancer: no pose thread {me}: {e}"),
            }
        }
        let asked = vec![None; to_pose.len()];
        Self {
            backdrop: None,
            backdrop_rx: Some(rx),
            zone: None,
            shown: None,
            generation: 0,
            dancer_rx: None,
            textures: None,
            hair: 0,
            to_pose,
            from_pose,
            asked,
            frame: 0.0,
            view: 0,
            orbit: 0.0,
            posed: None,
            restarted: None,
            sounds: Vec::new(),
            show_dancer: true,
            index,
            failed: false,
            pose_ms: 0.0,
            frames: 0,
            poses: 0,
            logged: std::time::Instant::now(),
        }
    }

    /// Whether anything can be drawn yet (the zone loaded).
    pub fn ready(&self) -> bool {
        self.backdrop.is_some()
    }

    /// Views cycle 0 -> 1 -> 2 -> 0 (FUN_10243450).
    pub fn next_view(&mut self) {
        self.view = (self.view + 1) % 3;
        self.frame = 0.0;
    }

    /// The creator's look: a new race / face loads on a thread; hair switches the head's materials.
    pub fn want(&mut self, race: usize, face: usize, hair: usize) {
        let want = (race.min(7), face.min(7));
        self.hair = hair.min(1);
        if let Some(r) = self.backdrop_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("the backdrop thread stopped"))),
        }) {
            self.backdrop_rx = None;
            match r {
                Ok(b) => self.backdrop = Some(b),
                Err(e) => log::warn!("creator backdrop: {e:#}"),
            }
        }
        if let Some((rx, key)) = &self.dancer_rx {
            let key = *key;
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    self.dancer_rx = None;
                    if key == want {
                        self.set_dancer(d);
                    }
                }
                Ok(Err(e)) => {
                    self.dancer_rx = None;
                    log::warn!("creator dancer {key:?}: {e:#}");
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.dancer_rx = None,
            }
        }
        let shown = self.shown.as_ref().map(|d| (d.race, d.face));
        if shown != Some(want) && self.dancer_rx.as_ref().is_none_or(|(_, k)| *k != want) {
            // A newer pick replaces a load still running (its answer is dropped).
            let (tx, rx) = channel();
            let index = self.index.clone();
            let spawned = std::thread::Builder::new().name("dancer".into()).stack_size(256 << 10).spawn(move || {
                super::sys::pin("dancer", 0b110);
                let _ = tx.send(Dancer::load(&index, want.0, want.1));
            });
            match spawned {
                Ok(_) => self.dancer_rx = Some((rx, want)),
                Err(e) => log::warn!("creator dancer: no thread: {e}"),
            }
        }
    }

    /// A new race restarts the performance and its music (FUN_10242a70); a new face of the same race only swaps
    /// the face and the dance carries on (FUN_10242eb0). Its textures go up here; the model to the pose thread.
    fn set_dancer(&mut self, d: Dancer) {
        if self.shown.as_ref().is_none_or(|o| o.race != d.race) {
            self.restarted = Some(d.race);
            self.frame = 0.0;
        }
        self.generation += 1;
        let t: Vec<_> = d.body.textures.iter().chain(&d.head.textures).cloned().collect();
        self.textures = Some((self.generation, TextureSet::upload(&t)));
        self.shown = Some(Shown {
            race: d.race,
            face: d.face,
            generation: self.generation,
            foley: d.foley.clone(),
            perf_len: d.perf.0.frames,
            idle_len: d.idle.0.frames,
        });
        self.posed = None;
        let d = Arc::new(d);
        for tx in &self.to_pose {
            let _ = tx.send(Req::Dancer(self.generation, d.clone()));
        }
    }

    pub fn advance(&mut self, dt: f32) {
        let before = self.frame;
        self.frames += 1;
        self.frame += dt * 30.0;
        self.orbit += if self.view == 2 { dt * 0.25 } else { 0.0 };
        if let Some(d) = self.shown.as_ref().filter(|_| self.show_dancer) {
            if self.view != 2 {
                let first = before == 0.0;
                self.sounds.extend(
                    d.foley
                        .iter()
                        .filter(|(f, _)| (*f > before || (first && *f == 0.0)) && *f <= self.frame)
                        .map(|&(_, id)| id),
                );
            }
            let len = if self.view == 2 { d.idle_len } else { d.perf_len } as f32;
            if len > 1.0 && self.frame >= len - 1.0 {
                self.frame = 0.0;
                if self.view != 2 {
                    self.restarted = Some(d.race);
                }
            }
        }
        self.pump_poses();
    }

    /// Takes finished poses (the newest frame wins) and gives the current frame to a free pose thread.
    fn pump_poses(&mut self) {
        let Some(shown) = &self.shown else { return };
        let want = (shown.generation, self.frame.floor() as i64, self.view, self.hair);
        while let Ok((me, p)) = self.from_pose.try_recv() {
            if let Some(a) = self.asked.get_mut(me) {
                *a = None;
            }
            if p.tick.0 != shown.generation || p.ms < 0.0 {
                continue;
            }
            // A pose for an earlier frame of the same run finished late: keep the later one.
            let older = self.posed.as_ref().is_some_and(|q| {
                (q.tick.0, q.tick.2, q.tick.3) == (p.tick.0, p.tick.2, p.tick.3)
                    && q.tick.1 > p.tick.1
                    && p.tick.1 + 30 > q.tick.1
            });
            self.pose_ms = self.pose_ms.max(p.ms);
            if !older {
                self.poses += 1;
                self.posed = Some(p);
            }
        }
        if self.logged.elapsed().as_secs() >= 10 && self.pose_ms > 0.0 {
            let n: usize = self.posed.as_ref().map_or(0, |p| p.draws.iter().map(|d| d.verts.len()).sum());
            let secs = self.logged.elapsed().as_secs_f32();
            log::info!(
                "creator dancer: {:.1} frames a second, {:.1} poses shown a second, posing up to {:.1} ms ({} threads), \
                 {n} pass vertices",
                self.frames as f32 / secs,
                self.poses as f32 / secs,
                self.pose_ms,
                self.to_pose.len()
            );
            self.pose_ms = 0.0;
            (self.frames, self.poses) = (0, 0);
            self.logged = std::time::Instant::now();
        }
        let done = self.posed.as_ref().is_some_and(|p| p.tick == want);
        if done || !self.show_dancer || self.asked.contains(&Some(want)) {
            return;
        }
        if let Some(me) = self.asked.iter().position(Option::is_none) {
            let _ = self.to_pose[me].send(Req::Pose { tick: want, orbit: self.orbit });
            self.asked[me] = Some(want);
        }
    }

    /// The clear colour for render::begin_frame.
    pub fn clear(&self) -> [f32; 3] {
        self.backdrop.as_ref().map_or([0.0; 3], |b| b.atmos.clear)
    }

    /// The zone and the dancer, after render::begin_frame and before the 2-D layer.
    pub fn draw(&mut self, gl: &mut Gl) {
        let Some(bd) = &self.backdrop else { return };
        if self.zone.is_none() {
            let t = std::time::Instant::now();
            self.zone = Some(ZoneGpu::upload(&bd.scene));
            if let Some(b) = self.backdrop.as_mut() {
                b.scene.meshes = Vec::new();
                b.scene.textures = Vec::new();
                b.scene.placements = Vec::new();
            }
            log::info!("creator backdrop: on the GPU in {:.2?}; {}", t.elapsed(), super::heap_line());
        }
        if gl.dancer.is_none() && !self.failed {
            match Programs::new() {
                Ok(p) => gl.dancer = Some(p),
                Err(e) => {
                    log::warn!("creator dancer: programs: {e:#}");
                    self.failed = true;
                }
            }
        }
        let aspect = render::W as f32 / render::H as f32;
        // The idle view's camera follows the orbit every frame; the others are the pose's.
        let cam = self
            .posed
            .as_ref()
            .map(|p| if p.tick.2 == 2 { (orbit_cam(p.bounds, self.orbit), p.fov) } else { (p.cam, p.fov) });
        // The zone from the dancer camera: rotation rows 1 and 2 and the translation negated, x 0.1
        // (zone_camera); before the first dancer, FUN_1022ef00's opening camera, eye (0, -5, 40) on the origin.
        let (eye, target, up, fov) = match cam {
            Some((c, fov)) => {
                let f = Vec3::new(1.0, -1.0, -1.0);
                let eye = c.w_axis.truncate() * f * ZONE_SCALE;
                let fwd = -c.z_axis.truncate() * f;
                (eye, eye + fwd, c.y_axis.truncate() * f, fov.to_radians())
            }
            None => (Vec3::new(0.0, -5.0, 40.0), Vec3::ZERO, Vec3::NEG_Y, crate::dat::title::fov_y(350.0)),
        };
        let atmos = self.backdrop.as_ref().map(|b| b.atmos).unwrap_or_default();
        let far = if atmos.reach > 0.0 { atmos.reach } else { 1000.0 };
        let proj = glam::camera::rh::proj::opengl::perspective(fov, aspect, render::NEAR, far);
        let vp = proj * glam::camera::rh::view::look_at_mat4(eye, target, up);
        if let Some(rings) = &atmos.sky {
            gl.sky.draw(&vp, eye, far * 0.9, rings);
        }
        let none = |_: u32, _: usize| None;
        if let Some(z) = &self.zone {
            z.draw(&gl.progs, &vp, eye, None, 0, &none, &atmos, &HashMap::new(), None, &HashMap::new());
        }
        if !self.show_dancer {
            return;
        }
        let (Some(p), Some(progs), Some((generation, tex)), Some((c, fov))) =
            (&self.posed, &gl.dancer, &self.textures, cam)
        else {
            return;
        };
        if *generation != p.tick.0 {
            return;
        }
        let vp = glam::camera::rh::proj::opengl::perspective(fov.to_radians(), aspect, 0.5, 4000.0) * c.inverse();
        let shadow_c = self.backdrop.as_ref().map_or(Vec3::splat(0.2), |b| b.shadow_c);
        unsafe { draw_dancer(progs, tex, p, &vp, Vec3::ONE - shadow_c) };
    }
}

/// The passes over a cleared depth buffer (FUN_10245ab0), the shadow first.
unsafe fn draw_dancer(progs: &Programs, tex: &TextureSet, p: &Posed, vp: &Mat4, shadow: Vec3) {
    unsafe {
        glDepthMask(GL_TRUE);
        glClear(GL_DEPTH_BUFFER_BIT);
        glEnable(GL_DEPTH_TEST);
        glDisable(GL_CULL_FACE);
        glBindBuffer(GL_ARRAY_BUFFER, 0);
        glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, 0);
        let st = std::mem::size_of::<DVertex>() as GLsizei;
        let vpa = vp.to_cols_array();
        // The shadow: every caster shape's first pass, dest x (1 - c).
        glUseProgram(progs.shadow);
        glUniformMatrix4fv(progs.s_vp, 1, GL_FALSE, vpa.as_ptr());
        glUniform3f(progs.s_light, SHADOW_LIGHT.x, SHADOW_LIGHT.y, SHADOW_LIGHT.z);
        glUniform3f(progs.s_mult, shadow.x, shadow.y, shadow.z);
        glEnable(GL_BLEND);
        glBlendFunc(GL_ZERO, GL_SRC_COLOR);
        glDepthFunc(GL_LESS);
        glEnableVertexAttribArray(0);
        for i in 1..4 {
            glDisableVertexAttribArray(i);
        }
        for d in p.draws.iter().filter(|d| d.zwrite && d.op0 == 0 && d.blend != Blend::AlphaOnly) {
            let idx = &p.indices[d.indices];
            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, d.verts.as_ptr().cast());
            glDrawElements(GL_TRIANGLES, idx.len() as GLsizei, GL_UNSIGNED_SHORT, idx.as_ptr().cast());
        }
        // The model.
        glDepthFunc(GL_LEQUAL);
        glUseProgram(progs.prog);
        glUniformMatrix4fv(progs.vp, 1, GL_FALSE, vpa.as_ptr());
        for i in 0..4 {
            glEnableVertexAttribArray(i);
        }
        let mut state: Option<(Blend, bool)> = None;
        for d in &p.draws {
            if d.verts.is_empty() {
                continue;
            }
            if state != Some((d.blend, d.zwrite)) {
                glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
                match d.blend {
                    Blend::Opaque => glDisable(GL_BLEND),
                    Blend::AlphaOnly => {
                        glDisable(GL_BLEND);
                        glColorMask(GL_FALSE, GL_FALSE, GL_FALSE, GL_TRUE);
                    }
                    Blend::Alpha => {
                        glEnable(GL_BLEND);
                        glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                    }
                    Blend::Add => {
                        glEnable(GL_BLEND);
                        glBlendFunc(GL_ONE, GL_ONE);
                    }
                    Blend::DstAlphaAdd => {
                        glEnable(GL_BLEND);
                        glBlendFunc(GL_DST_ALPHA, GL_ONE);
                    }
                }
                glDepthMask(if d.zwrite { GL_TRUE } else { GL_FALSE });
                state = Some((d.blend, d.zwrite));
            }
            let t0 = d.tex0.as_deref().and_then(|n| tex.names.get(n).copied());
            let t1 = d.tex1.as_deref().map_or(tex.white, |n| tex.get(n));
            glActiveTexture(GL_TEXTURE0 + 1);
            glBindTexture(GL_TEXTURE_2D, t1);
            glActiveTexture(GL_TEXTURE0);
            glBindTexture(GL_TEXTURE_2D, t0.unwrap_or(tex.white));
            glUniform4f(progs.op, d.op0 as f32, d.op1 as f32, d.aref, if t0.is_some() { 1.0 } else { 0.0 });
            let base = d.verts.as_ptr() as *const u8;
            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
            glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, st, base.add(12).cast());
            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(20).cast());
            glVertexAttribPointer(3, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(28).cast());
            let idx = &p.indices[d.indices];
            glDrawElements(GL_TRIANGLES, idx.len() as GLsizei, GL_UNSIGNED_SHORT, idx.as_ptr().cast());
        }
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        glDepthMask(GL_TRUE);
        glDisable(GL_BLEND);
        // As the other renderers leave them: 0..2 on.
        glDisableVertexAttribArray(3);
    }
}
