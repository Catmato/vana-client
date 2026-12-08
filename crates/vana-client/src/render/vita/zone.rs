//! The zone's static scene: each mesh model once on the GPU in its own space, drawn per placement with its matrix;
//! placements outside the view skipped by their bounding sphere (PoC test 3 phase 3: 418 fps in Port San d'Oria).
//! Texture x vertex colour x 2, as the desktop's fs_opaque without its fog and lights.

use super::gl::*;
use super::{TextureSet, as_bytes, buffer, compile, frustum, link, uniform, visible};
use crate::dat::zone::{Vertex, ZoneScene};
pub use crate::vita::lamps::PointLight;
use anyhow::Result;
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Vert {
    pos: [f32; 3],
    color: [u8; 4],
    uv: [f32; 2],
    /// The vertex normal / 2 as signed bytes (normalized: the shader doubles it), so lengths up to 2 survive:
    /// retail's N.L takes the normal as it comes (NORMALIZENORMALS off).
    normal: [i8; 4],
}
const STRIDE: i32 = std::mem::size_of::<Vert>() as i32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pass {
    Opaque,
    /// Alpha-tested ('_' meshes).
    Cutout,
    /// Blended (model blending bit 0x8000), alpha-tested too when '_'.
    Blend,
}

fn pass_of(mesh: &str, blending: u16) -> (Pass, f32) {
    let cut = mesh.starts_with('_');
    if blending & 0x8000 != 0 {
        (Pass::Blend, if cut { 96.0 / 255.0 } else { 0.0 })
    } else if cut {
        (Pass::Cutout, 96.0 / 255.0)
    } else {
        (Pass::Opaque, 0.0)
    }
}

/// render/mod.rs strip_to_list.
fn strip_to_list(strip: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(strip.len() * 3);
    for i in 0..strip.len().saturating_sub(2) {
        let (a, b, c) = (strip[i], strip[i + 1], strip[i + 2]);
        if a == b || b == c || a == c {
            continue;
        }
        if i % 2 == 0 { out.extend([a, b, c]) } else { out.extend([b, a, c]) }
    }
    out
}

fn vert(v: &Vertex) -> Vert {
    let [b, g, r, a] = v.color.to_le_bytes();
    let n = |x: f32| (x * 63.5).round().clamp(-127.0, 127.0) as i8;
    Vert { pos: v.pos, color: [r, g, b, a], uv: v.uv, normal: [n(v.normal[0]), n(v.normal[1]), n(v.normal[2]), 0] }
}

/// The zone env's fog (dat/weather.rs Lighting: colour, start and end with the Clipping factor) and draw distance
/// (clipping(): D, 0 = none, and K for placements' own distances), and the clear colour: the lighting step's first
/// slice (plans/budget_and_prototypes.md). Fog by the eye depth (clip w), as D3D's table fog.
#[derive(Clone, Copy)]
pub struct Atmos {
    pub clear: [f32; 3],
    pub fog: [f32; 3],
    pub fog_range: [f32; 2],
    pub reach: f32,
    pub k: f32,
    /// The sky dome's ring colours and elevations (Lighting::sky), None: the clear colour only.
    pub sky: Option<([glam::Vec3; 8], [f32; 8])>,
    /// Scenery light (Lighting, config 0x17 off: retail's default): D3DRS_AMBIENT as bytes / 255 (ambient_rs:
    /// floor(min(a, 1) x 128)) and the two lights, sun then moon: toward each light (minus the way it travels)
    /// and its colour.
    pub ambient: [f32; 3],
    pub lights: [([f32; 3], [f32; 3]); 2],
    /// Characters: ambient (ambient_rs), the eased light's colour and the way it travels.
    pub actor_ambient: [f32; 3],
    pub actor_color: [f32; 3],
    pub actor_dir: [f32; 3],
}

impl Default for Atmos {
    /// No fog, no draw distance (before a zone's env is known).
    fn default() -> Self {
        Atmos {
            clear: [0.55, 0.66, 0.80],
            fog: [0.55, 0.66, 0.80],
            fog_range: [1.0e6, 2.0e6],
            reach: 0.0,
            k: 1.0,
            sky: None,
            // Unlit: the vertex colour as it is (the look before build 080).
            ambient: [1.0; 3],
            lights: [([0.0, -1.0, 0.0], [0.0; 3]); 2],
            actor_ambient: [0.3; 3],
            actor_color: [0.5; 3],
            actor_dir: [0.0, 1.0, 0.0],
        }
    }
}

// Retail's fixed-function vertex light (D3D8, render/zone.wgsl fs_main with config 0x17 off): the material is the
// vertex colour (0x80 = 1.0), lit = saturate(colour x (ambient + sum of colour_i x max(N.L_i, 0))) with N through
// the placement's inverse transpose, unnormalized; the texture stage then doubles texture x lit.
const VS: &str = r#"
uniform float4x4 mvp;
#ifdef LAMPS
uniform float4x4 model;
uniform float4 lp0;
uniform float4 lp1;
uniform float4 lp2;
uniform float4 lp3;
uniform float3 lc0;
uniform float3 lc1;
uniform float3 lc2;
uniform float3 lc3;
// render/zone.wgsl ff_points: colour x I x max(N.L, 0) / d^2 with N the world normal as it comes, none past the range.
float3 lampTerm(float4 lp, float3 lc, float3 w, float3 n)
{
    float3 l = lp.xyz - w;
    float d2 = max(dot(l, l), 1e-12f);
    float inRange = d2 <= lp.w * lp.w ? 1.0f : 0.0f;
    return lc * (inRange * max(dot(n, l) * rsqrt(d2), 0.0f) / d2);
}
#endif
uniform float4x4 nmat;
uniform float2 fogRange;
uniform float3 ambient;
uniform float3 l1dir;
uniform float3 l1col;
uniform float3 l2dir;
uniform float3 l2col;
void main(float3 position, float4 color, float2 texcoord, float4 normal,
          float4 out vColor : COLOR, float2 out vTex : TEXCOORD0, float out vFog : TEXCOORD1,
          float4 out gl_Position : POSITION)
{
    gl_Position = mul(float4(position, 1.0f), mvp);
    float3 n = mul(float4(normal.xyz * 2.0f, 0.0f), nmat).xyz;
    float3 light = ambient + l1col * max(dot(n, l1dir), 0.0f) + l2col * max(dot(n, l2dir), 0.0f);
#ifdef LAMPS
    float3 w = mul(float4(position, 1.0f), model).xyz;
    light += lampTerm(lp0, lc0, w, n) + lampTerm(lp1, lc1, w, n) + lampTerm(lp2, lc2, w, n) + lampTerm(lp3, lc3, w, n);
#endif
    vColor = float4(saturate(color.rgb * light), color.a);
    vTex = texcoord;
    vFog = saturate((gl_Position.w - fogRange.x) / (fogRange.y - fogRange.x));
}
"#;

const FS_OPAQUE: &str = r#"
uniform sampler2D tex;
uniform float3 fogColor;
float4 main(float4 vColor : COLOR, float2 vTex : TEXCOORD0, float vFog : TEXCOORD1)
{
    float4 c = tex2D(tex, vTex) * vColor * 2.0f;
    return float4(lerp(c.rgb, fogColor, vFog), 1.0f);
}
"#;

const FS_TEST: &str = r#"
uniform sampler2D tex;
uniform float alphaRef;
uniform float3 fogColor;
float4 main(float4 vColor : COLOR, float2 vTex : TEXCOORD0, float vFog : TEXCOORD1)
{
    float4 c = tex2D(tex, vTex) * vColor * 2.0f;
    c.a = saturate(c.a);
    if (c.a <= alphaRef) discard;
    return float4(lerp(c.rgb, fogColor, vFog), c.a);
}
"#;

/// A zone program's uniform locations.
struct Prog {
    id: GLuint,
    mvp: GLint,
    /// -1 in the opaque one.
    alpha_ref: GLint,
    nmat: GLint,
    fog_range: GLint,
    fog_color: GLint,
    ambient: GLint,
    lights: [(GLint, GLint); 2],
    /// The lamp variant's: the model matrix and four point lights (position + range, colour x intensity); -1 in
    /// the plain one.
    model: GLint,
    points: [(GLint, GLint); 4],
}

/// The zone's programs: opaque, and alpha-tested (cutout and blended passes); each again with four point lights
/// for the placements a lit lamp reaches (most draw without: the lamp terms cost per vertex).
pub struct Programs {
    opaque: Prog,
    test: Prog,
    opaque_lamp: Prog,
    test_lamp: Prog,
}

impl Programs {
    pub fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "zone vertex")?;
        let vl = compile(GL_CG_VERTEX_SHADER_EXT, &format!("#define LAMPS\n{VS}"), "zone lamp vertex")?;
        let fo = compile(GL_CG_FRAGMENT_SHADER_EXT, FS_OPAQUE, "zone opaque fragment")?;
        let ft = compile(GL_CG_FRAGMENT_SHADER_EXT, FS_TEST, "zone alpha-test fragment")?;
        const ATTRIBS: [&str; 4] = ["position", "color", "texcoord", "normal"];
        let po = link(vs, fo, "zone opaque", &ATTRIBS)?;
        let pt = link(vs, ft, "zone alpha-test", &ATTRIBS)?;
        let plo = link(vl, fo, "zone lamp opaque", &ATTRIBS)?;
        let plt = link(vl, ft, "zone lamp alpha-test", &ATTRIBS)?;
        unsafe {
            for p in [po, pt, plo, plt] {
                glUseProgram(p);
                glUniform1i(uniform(p, "tex"), 0);
            }
        }
        let locs = |p: GLuint, aref: bool, lamps: bool| Prog {
            id: p,
            mvp: uniform(p, "mvp"),
            alpha_ref: if aref { uniform(p, "alphaRef") } else { -1 },
            nmat: uniform(p, "nmat"),
            fog_range: uniform(p, "fogRange"),
            fog_color: uniform(p, "fogColor"),
            ambient: uniform(p, "ambient"),
            lights: [(uniform(p, "l1dir"), uniform(p, "l1col")), (uniform(p, "l2dir"), uniform(p, "l2col"))],
            model: if lamps { uniform(p, "model") } else { -1 },
            points: std::array::from_fn(|k| {
                if lamps { (uniform(p, &format!("lp{k}")), uniform(p, &format!("lc{k}"))) } else { (-1, -1) }
            }),
        };
        Ok(Programs {
            opaque: locs(po, false, false),
            test: locs(pt, true, false),
            opaque_lamp: locs(plo, false, true),
            test_lamp: locs(plt, true, true),
        })
    }

    /// The pass's two programs (plain, with lamps).
    fn of(&self, pass: Pass) -> (&Prog, &Prog) {
        match pass {
            Pass::Opaque => (&self.opaque, &self.opaque_lamp),
            Pass::Cutout | Pass::Blend => (&self.test, &self.test_lamp),
        }
    }

    /// Sets the pass's blending and depth writes, and fog and light in both its programs; the plain one left in use.
    fn begin(&self, pass: Pass, atmos: &Atmos) {
        unsafe {
            match pass {
                Pass::Opaque | Pass::Cutout => {
                    glDisable(GL_BLEND);
                    glDepthMask(GL_TRUE);
                }
                Pass::Blend => {
                    glEnable(GL_BLEND);
                    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                    glDepthMask(GL_FALSE);
                }
            }
            let (plain, lamp) = self.of(pass);
            for p in [lamp, plain] {
                glUseProgram(p.id);
                glUniform2f(p.fog_range, atmos.fog_range[0], atmos.fog_range[1]);
                glUniform3f(p.fog_color, atmos.fog[0], atmos.fog[1], atmos.fog[2]);
                let v3 = |loc: GLint, v: [f32; 3]| glUniform3f(loc, v[0], v[1], v[2]);
                v3(p.ambient, atmos.ambient);
                for (loc, (dir, col)) in p.lights.iter().zip(&atmos.lights) {
                    v3(loc.0, *dir);
                    v3(loc.1, *col);
                }
            }
        }
    }
}

struct ModelGpu {
    vbo: GLuint,
    ibo: GLuint,
    count: i32,
    tex: GLuint,
    pass: Pass,
    alpha_ref: f32,
    cull: bool,
}

struct Placed {
    /// Its level-of-detail bands (FUN_1017c9c0, as render/mod.rs): each mesh's models and the squared distances from
    /// the eye to the placement's origin it draws between (high, medium, low; one band at any distance for a door
    /// part or a mesh without siblings).
    bands: Vec<(std::ops::Range<usize>, f32, f32)>,
    matrix: Mat4,
    mirrored: bool,
    /// World-space bounding sphere.
    center: Vec3,
    radius: f32,
    /// The sub-area it stands in for (0 none): hidden while that interior is in.
    link: u32,
    /// A door group's part (FUN_10183da0: up to four placements of the group's id, in file order), else 0.
    door: u32,
    /// Its own draw distance (record +0x40 when +0x46 bit 0: scaled by K, not the zone's D; FUN_1017c9c0).
    own_dist: Option<f32>,
    part: usize,
    /// Its MZB record (index into the scene's placements), named by the camera lists; u32::MAX for a door part,
    /// which draws whatever the list (FUN_1017ade0).
    rec: u32,
    /// Its four point lights' keys (record +0x54..: the light table keys; 0 none, and keys starting 'c', which the
    /// scenery path skips, FUN_10175ac0).
    lights: [u32; 4],
}

/// A zone on the GPU.
pub struct ZoneGpu {
    textures: TextureSet,
    models: Vec<ModelGpu>,
    placed: Vec<Placed>,
    /// The MZB's camera lists by offset (dat/zone.rs camera_lists): placement records.
    lists: HashMap<u32, Vec<u32>>,
    /// The list the mask below is for, and per placement whether it draws.
    shown_by: std::cell::RefCell<(u32, Vec<bool>)>,
}

/// What a frame drew.
#[derive(Default, Clone, Copy)]
pub struct Drawn {
    pub draws: u32,
    pub tris: u32,
    /// Placements in the view, and those of them the camera list left out.
    pub placed: u32,
    pub unlisted: u32,
    /// Placements drawn at a lower level of detail (medium or low).
    pub lowered: u32,
    /// Placements in the view beyond the draw distance (not drawn).
    pub beyond: u32,
    /// Placements drawn with point lights.
    pub lamplit: u32,
}

impl ZoneGpu {
    pub fn upload(scene: &ZoneScene) -> Self {
        Self::upload_with(scene, None)
    }

    /// A sub-area's scene: its meshes may name the zone's textures (`zone`), found by name when its own file lacks them.
    pub fn upload_with(scene: &ZoneScene, zone: Option<&TextureSet>) -> Self {
        let textures = TextureSet::upload(&scene.textures);
        let tex_of = |name: &str| {
            textures.names.get(name).or_else(|| zone.and_then(|z| z.names.get(name))).copied().unwrap_or(textures.white)
        };
        let mut models = Vec::new();
        let mut mesh_models: Vec<std::ops::Range<usize>> = Vec::new();
        let mut mesh_bounds: Vec<(Vec3, f32)> = Vec::new();
        for mesh in &scene.meshes {
            let start = models.len();
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for model in &mesh.models {
                let idx = if model.strip { strip_to_list(&model.indices) } else { model.indices.clone() };
                let idx: Vec<u16> = idx
                    .chunks_exact(3)
                    .filter(|t| t.iter().all(|&i| (i as usize) < model.vertices.len()))
                    .flatten()
                    .copied()
                    .collect();
                if idx.is_empty() {
                    continue;
                }
                for v in &model.vertices {
                    lo = lo.min(Vec3::from(v.pos));
                    hi = hi.max(Vec3::from(v.pos));
                }
                let vs: Vec<Vert> = model.vertices.iter().map(vert).collect();
                let (pass, alpha_ref) = pass_of(&mesh.name, model.blending);
                models.push(ModelGpu {
                    vbo: buffer(GL_ARRAY_BUFFER, as_bytes(&vs)),
                    ibo: buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&idx)),
                    count: idx.len() as i32,
                    tex: tex_of(&model.texture),
                    pass,
                    alpha_ref,
                    cull: model.blending & 0x2000 == 0,
                });
            }
            mesh_models.push(start..models.len());
            mesh_bounds.push(if lo.x <= hi.x {
                ((lo + hi) / 2.0, (hi - lo).length() / 2.0)
            } else {
                (Vec3::ZERO, 0.0)
            });
        }
        // The placements drawn, each with its level-of-detail bands (before the budget pass: the high mesh at any
        // distance).
        let by_name: HashMap<&str, usize> =
            scene.meshes.iter().enumerate().map(|(i, m)| (m.name.as_str(), i)).collect();
        let mut placed = Vec::new();
        let mut parts: HashMap<u32, usize> = HashMap::new();
        for (pi, p) in scene.placements.iter().enumerate().filter(|(_, p)| p.drawn()) {
            let [low, mid, high] = p.lod_names(|n| by_name.contains_key(n));
            let Some(&mi) = by_name.get(high.as_ref()) else { continue };
            // FUN_1017c9c0: high to near², medium to far², low beyond (near = +0x38, far = max(+0x38, +0x3c)); door
            // groups always take high (FUN_10183da0). A mesh in two neighbouring bands draws across both.
            let (near, far) = (p.lod[0] * p.lod[0], p.lod[0].max(p.lod[1]).powi(2));
            let mut bands: Vec<(usize, f32, f32)> = if p.id != 0 || (low == mid && mid == high) {
                vec![(mi, -1.0, f32::MAX)]
            } else {
                [(high, -1.0, near), (mid, near, far), (low, far, f32::MAX)]
                    .into_iter()
                    .filter_map(|(n, a, b)| by_name.get(n.as_ref()).map(|&i| (i, a, b)))
                    .collect()
            };
            let mut k = 1;
            while k < bands.len() {
                if bands[k].0 == bands[k - 1].0 {
                    bands[k - 1].2 = bands[k].2;
                    bands.remove(k);
                } else {
                    k += 1;
                }
            }
            let m = Mat4::from_cols_array_2d(&p.matrix());
            // The cull sphere: the biggest of its meshes'.
            let (c, r) =
                bands.iter().map(|b| mesh_bounds[b.0]).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or(mesh_bounds[mi]);
            let (door, part) = match parts.get(&p.id).copied() {
                _ if p.id == 0 => (0, 0),
                Some(n) if n >= 4 => (0, 0),
                n => {
                    let n = n.unwrap_or(0);
                    parts.insert(p.id, n + 1);
                    (p.id, n)
                }
            };
            let k = m.x_axis.truncate().length().max(m.y_axis.truncate().length()).max(m.z_axis.truncate().length());
            placed.push(Placed {
                bands: bands.iter().map(|&(i, a, b)| (mesh_models[i].clone(), a, b)).collect(),
                matrix: m,
                mirrored: m.determinant() < 0.0,
                center: m.transform_point3(c),
                radius: r * k,
                link: p.link,
                door,
                own_dist: p.own_dist,
                part,
                rec: if door != 0 { u32::MAX } else { pi as u32 },
                lights: p.lights.map(|k| if k as u8 == b'c' { 0 } else { k }),
            });
        }
        let lists = scene.camera_lists.clone();
        ZoneGpu { textures, models, placed, lists, shown_by: Default::default() }
    }

    /// The placements a camera list lets draw (FUN_1017b510: retail's potentially visible sets, picked by the
    /// collision object under the eye, client/ground.rs camera_list); None (draw all) for 0 or a list we lack. Kept
    /// for the list in force.
    fn allowed(&self, list: u32) -> Option<std::cell::Ref<'_, Vec<bool>>> {
        let l = self.lists.get(&list)?;
        if self.shown_by.borrow().0 != list {
            let listed: std::collections::HashSet<u32> = l.iter().copied().collect();
            let mask = self.placed.iter().map(|p| p.rec == u32::MAX || listed.contains(&p.rec)).collect();
            *self.shown_by.borrow_mut() = (list, mask);
        }
        Some(std::cell::Ref::map(self.shown_by.borrow(), |s| &s.1))
    }

    /// The box around its placements' bounding spheres (an interior's extent), None when it has none.
    pub fn extent(&self) -> Option<(Vec3, Vec3)> {
        self.placed.iter().filter(|p| p.radius > 0.0).fold(None, |acc, p| {
            let (lo, hi) = (p.center - Vec3::splat(p.radius), p.center + Vec3::splat(p.radius));
            Some(acc.map_or((lo, hi), |(a, b): (Vec3, Vec3)| (a.min(lo), b.max(hi))))
        })
    }

    /// Texture bytes, models, placements.
    pub fn sizes(&self) -> (usize, usize, usize) {
        (self.textures.bytes, self.models.len(), self.placed.len())
    }

    /// The door groups drawn here (their ids).
    pub fn has_door(&self, door: u32) -> bool {
        self.placed.iter().any(|p| p.door == door)
    }

    /// The zone's textures, which a sub-area's meshes may name.
    pub fn textures(&self) -> &TextureSet {
        &self.textures
    }

    /// The placements in the view (and in the camera list), each model with its own matrix, opaque then cut-out then
    /// blended; those standing in for sub-area `hide` (the interior loaded) left out.
    /// `pose`: a door part's move in its placement's space (vita/doors.rs), None while it rests.
    /// `list`: the camera list in force (0: none, all draw). `points`: the lit point lights by key.
    pub fn draw(
        &self,
        progs: &Programs,
        vp: &Mat4,
        eye: Vec3,
        hide: Option<u32>,
        list: u32,
        pose: &dyn Fn(u32, usize) -> Option<Mat4>,
        atmos: &Atmos,
        points: &HashMap<u32, PointLight>,
    ) -> Drawn {
        let mut out = Drawn::default();
        let planes = frustum(vp);
        let allowed = self.allowed(list);
        let mut shown: Vec<(&Placed, std::ops::Range<usize>, Option<[Option<PointLight>; 4]>)> = self
            .placed
            .iter()
            .enumerate()
            .filter(|(_, p)| (p.link == 0 || Some(p.link) != hide) && visible(&planes, p.center, p.radius))
            .filter(|(i, _)| {
                out.placed += 1;
                let listed = allowed.as_ref().is_none_or(|a| a[*i]);
                out.unlisted += !listed as u32;
                listed
            })
            .filter_map(|(_, p)| {
                // Its band for the eye's distance to its origin (the low mesh far away; none in a gap).
                let d2 = p.matrix.w_axis.truncate().distance_squared(eye);
                // Retail's draw distance to the placement's origin (FUN_1017c9c0, as render/zone.wgsl cull_visible): its
                // own times K, a door group's within both that and the zone's D, else D (0: none).
                let reach = match p.own_dist {
                    Some(o) if p.door != 0 && atmos.reach > 0.0 => (o * atmos.k).min(atmos.reach),
                    Some(o) => o * atmos.k,
                    None => atmos.reach,
                };
                if reach > 0.0 && d2 > reach * reach {
                    out.beyond += 1;
                    return None;
                }
                let (k, b) = p.bands.iter().enumerate().find(|(_, b)| d2 >= b.1 && d2 < b.2)?;
                out.lowered += (k > 0) as u32;
                // Its lit lights that reach its bounding sphere.
                let lit = p
                    .lights
                    .map(|k| points.get(&k).filter(|l| l.pos.distance(p.center) <= p.radius + l.range).copied());
                Some((p, b.0.clone(), lit.iter().any(|l| l.is_some()).then_some(lit)))
            })
            .collect();
        drop(allowed);
        // The lamp-lit ones last in each pass: one program switch.
        shown.sort_by_key(|s| s.2.is_some());
        out.lamplit = shown.iter().filter(|s| s.2.is_some()).count() as u32;
        unsafe {
            for i in 0..4 {
                glEnableVertexAttribArray(i);
            }
        }
        for pass in [Pass::Opaque, Pass::Cutout, Pass::Blend] {
            progs.begin(pass, atmos);
            let (plain, lamp) = progs.of(pass);
            let mut prog = plain;
            // GL state already set this pass (the budget pass: vitaGL's calls cost CPU): culling, alpha reference,
            // texture.
            let (mut cull_on, mut aref, mut bound) = (None, f32::NAN, None);
            for (p, models, lit) in &shown {
                let m = match pose(p.door, p.part).filter(|_| p.door != 0) {
                    Some(local) => p.matrix * local,
                    None => p.matrix,
                };
                let mvp = *vp * m;
                let world = m;
                // The normals' matrix: the inverse transpose of the placement's (D3D8 fixed function), scale and
                // all: N.L / s on a placement scaled by s, as retail.
                let nmat = Mat4::from_mat3(glam::Mat3::from_mat4(m).inverse().transpose());
                let mut set = false;
                for m in &self.models[models.clone()] {
                    if m.pass != pass {
                        continue;
                    }
                    unsafe {
                        if !set {
                            let want = if lit.is_some() { lamp } else { plain };
                            if want.id != prog.id {
                                glUseProgram(want.id);
                                prog = want;
                                aref = f32::NAN;
                            }
                            glUniformMatrix4fv(prog.mvp, 1, GL_FALSE, mvp.to_cols_array().as_ptr());
                            glUniformMatrix4fv(prog.nmat, 1, GL_FALSE, nmat.to_cols_array().as_ptr());
                            if let Some(lit) = lit {
                                glUniformMatrix4fv(prog.model, 1, GL_FALSE, world.to_cols_array().as_ptr());
                                for (loc, l) in prog.points.iter().zip(lit) {
                                    let l = l.unwrap_or(PointLight { pos: Vec3::ZERO, range: 0.0, col: [0.0; 3] });
                                    glUniform4f(loc.0, l.pos.x, l.pos.y, l.pos.z, l.range);
                                    glUniform3f(loc.1, l.col[0], l.col[1], l.col[2]);
                                }
                            }
                            // Front faces are clockwise; a mirrored placement flips them.
                            glFrontFace(if p.mirrored { GL_CCW } else { GL_CW });
                            set = true;
                        }
                        if cull_on != Some(m.cull) {
                            if m.cull {
                                glEnable(GL_CULL_FACE)
                            } else {
                                glDisable(GL_CULL_FACE)
                            }
                            cull_on = Some(m.cull);
                        }
                        if prog.alpha_ref >= 0 && aref != m.alpha_ref {
                            glUniform1f(prog.alpha_ref, m.alpha_ref);
                            aref = m.alpha_ref;
                        }
                        if bound != Some(m.tex) {
                            glBindTexture(GL_TEXTURE_2D, m.tex);
                            bound = Some(m.tex);
                        }
                        glBindBuffer(GL_ARRAY_BUFFER, m.vbo);
                        glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, m.ibo);
                        glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, STRIDE, std::ptr::null());
                        glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, STRIDE, 12 as *const c_void);
                        glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, STRIDE, 16 as *const c_void);
                        glVertexAttribPointer(3, 4, GL_BYTE, GL_TRUE, STRIDE, 24 as *const c_void);
                        glDrawElements(GL_TRIANGLES, m.count, GL_UNSIGNED_SHORT, std::ptr::null());
                    }
                    out.draws += 1;
                    out.tris += m.count as u32 / 3;
                }
            }
        }
        unsafe {
            glDisable(GL_CULL_FACE);
            glDisable(GL_BLEND);
            glDepthMask(GL_TRUE);
        }
        out
    }
}

impl Drop for ZoneGpu {
    fn drop(&mut self) {
        let bufs: Vec<GLuint> = self.models.iter().flat_map(|m| [m.vbo, m.ibo]).collect();
        unsafe { glDeleteBuffers(bufs.len() as GLsizei, bufs.as_ptr()) };
    }
}
