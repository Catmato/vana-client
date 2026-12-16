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
    // Shadow models ('msk' meshes: 7 in the install, Aht Urhgan towns; e.g. Nashmau's msk_path_frm, a dark box
    // round a covered path's frame lying on the floor): the PS2 client keeps them apart (KO_MapLocation::DrawParts
    // -> AddShadowCache) and draws them after the solid scenery and doors, before the transparent models
    // (KO_BgDraw -> DrawShadowModel -> DrawShadowBGModel), alpha blended (GS ALPHA 0x44: (Cs - Cd) x As + Cd;
    // solid scenery uses 0x80_00000064, a fixed 1.0). Drawn solid they were hard-edged dark patches on the floor that
    // came and went with the camera (tied in depth with it; console run 209 shots 9-11).
    if mesh.starts_with("msk") {
        return (Pass::Blend, 0.0);
    }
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
    vert_at(v, v.pos, v.normal)
}

/// A vertex with its position and normal given (a merged group's, already in world space).
fn vert_at(v: &Vertex, pos: [f32; 3], normal: [f32; 3]) -> Vert {
    let [b, g, r, a] = v.color.to_le_bytes();
    let n = |x: f32| (x * 63.5).round().clamp(-127.0, 127.0) as i8;
    Vert { pos, color: [r, g, b, a], uv: v.uv, normal: [n(normal[0]), n(normal[1]), n(normal[2]), 0] }
}

/// Area environments light their placements (default); off, everything takes the zone's light (the look before
/// build 240). VITA-DEBUG script `arealight on|off`, for A/B shots.
pub static AREA_LIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// SCENERY MERGE (a trial; debug menu "Scenery merge", script `scenemerge on|off`): small static placements are
/// also uploaded per MERGE_CELL square, their models' vertices put in world space (normals through each one's
/// normal matrix, mirrored ones' windings turned) and joined by texture / pass / culling into one draw each. While
/// on, the groups draw and their members don't; off, the members draw as before (both stay loaded). Desktop census
/// (2026-12-15): West Adoulin 6350 of 9580 scenery draws -> 862 groups. Not merged: doors, interior stand-ins,
/// LOD-banded, lamp-lit, animated, deferred, voyage-world placements and any with a blended model. A group draws when
/// any member is in the camera list, and while its nearest member origin is within the draw distance.
pub static MERGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Largest member (world bounding-sphere radius).
const MERGE_RADIUS: f32 = 16.0;
/// A group's square (units, x / y / z of the member's sphere centre).
const MERGE_CELL: f32 = 64.0;
/// Bytes of merged geometry a scene takes at most (Ru'Hmet would take ~100 MiB): the squares saving the most draws
/// per byte first.
const MERGE_CAP: usize = 12 << 20;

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

    /// One program's fog and light from `atmos` (the zone's, or an area's: FUN_10183da0 lights an instance with an
    /// area by that area's environment: FUN_10188ca0 lights, FUN_10188e00 ambient, FUN_10189120 fog).
    fn light(p: &Prog, atmos: &Atmos) {
        unsafe {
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

    /// Sets the pass's blending and depth writes, and fog and light in both its programs; the plain one left in use.
    fn begin(&self, pass: Pass, atmos: &Atmos) {
        unsafe {
            match pass {
                Pass::Opaque | Pass::Cutout => {
                    glDisable(GL_BLEND);
                    glDisable(GL_POLYGON_OFFSET_FILL);
                    glDepthMask(GL_TRUE);
                }
                Pass::Blend => {
                    glEnable(GL_BLEND);
                    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                    glDepthMask(GL_FALSE);
                    // Pulled toward the eye, as the desktop's blended scenery (depth bias -8): decals and shadow
                    // models lie on the surfaces under them and must not tie with them.
                    glEnable(GL_POLYGON_OFFSET_FILL);
                    glPolygonOffset(-1.0, -8.0);
                }
            }
            let (plain, lamp) = self.of(pass);
            for p in [lamp, plain] {
                glUseProgram(p.id);
                Self::light(p, atmos);
            }
        }
    }
}

/// Scenery draws with shared buffers (the default): each model's vertices and indices live in one of the zone's
/// chunk buffers (up to 65,536 vertices, u16 indices rebased), and the buffers and attribute pointers are set only
/// when a draw's chunk differs from the last one's. Off: set before every draw, as before build 130 (console A/B:
/// the debug menu's "Scenery buffers" row; Al'Taieu run 081: 18 ms of CPU for 1121 scenery draws).
pub static SHARED_BUFFERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Vertices a chunk buffer holds at most (u16 indices).
const CHUNK_VERTS: usize = 65536;

struct ModelGpu {
    /// Its chunk (ZoneGpu.chunks), the byte offset of its first index there, and its index count.
    chunk: usize,
    first: usize,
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
    /// With the passes its models are in (Pass::bit).
    bands: Vec<(std::ops::Range<usize>, f32, f32, u8)>,
    matrix: Mat4,
    /// The normals' matrix (the inverse transpose of `matrix`), made once: placements don't move.
    nmat: Mat4,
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
    /// A merged group's members' records (camera lists), empty otherwise.
    recs: Vec<u32>,
    /// Its area environment (record +0x4c) as a slot: 0 the zone's, else ZoneGpu.area_keys[slot - 1].
    area: u8,
}

/// A placement's few words the selection tests (view sphere, distance to its origin), apart from its record: the
/// console's selection reads ~1,700 candidates a frame in Western Adoulin (3.0 ms, run 135), and a Placed record (two
/// matrices and a heap list) per test was most of it.
#[derive(Clone, Copy)]
struct Hot {
    center: Vec3,
    radius: f32,
    origin: Vec3,
    /// Its own draw distance (Placed.own_dist), NaN for none.
    own: f32,
    link: u32,
    door: u32,
    /// MERGE: 0 not merged, 1 a group's member (skipped while merging is on), 2 a group (skipped while off).
    merge: u8,
    /// A group's: half the diagonal of its members' origins' box (`origin` is its middle): the draw distance is
    /// tested against the nearest possible member.
    spread: f32,
}

/// The normals' matrix: the inverse transpose of the placement's (D3D8 fixed function), scale and all: N.L / s on a
/// placement scaled by s, as retail.
fn normal_matrix(m: Mat4) -> Mat4 {
    Mat4::from_mat3(glam::Mat3::from_mat4(m).inverse().transpose())
}

impl Pass {
    fn bit(self) -> u8 {
        match self {
            Pass::Opaque => 1,
            Pass::Cutout => 2,
            Pass::Blend => 4,
        }
    }
}

/// A placement shown this frame: its models, lights, matrices and the passes its models are in.
/// Kept small (console run 082: selection 15.8 ms in Al'Taieu, the copies and sorts of 200-byte entries a part):
/// lights and a moved placement's matrices live in side lists.
struct Shown<'a> {
    /// Its index (file order: the blend pass keeps it).
    i: u32,
    p: &'a Placed,
    models: std::ops::Range<usize>,
    /// Its lights (an index into the frame's lit list), u16::MAX none.
    lit: u16,
    /// A moved placement's (door part, ship) world and normal matrices (an index into the frame's list), u16::MAX:
    /// its own.
    moved: u16,
    passes: u8,
    mvp: Mat4,
}

/// A square of the placement grid: the sphere around its members' spheres, the box around their origins, the
/// farthest draw distance any of them can have (None: the zone's D), its members in file order.
struct Cell {
    center: Vec3,
    radius: f32,
    origins: (Vec3, Vec3),
    own_max: f32,
    any_zone_reach: bool,
    members: Vec<u32>,
}

/// The placement grid's square (units).
const CELL: f32 = 48.0;

/// A zone on the GPU.
pub struct ZoneGpu {
    textures: TextureSet,
    models: Vec<ModelGpu>,
    /// The shared vertex and index buffers (vbo, ibo) the models are in.
    chunks: Vec<(GLuint, GLuint)>,
    /// The placements by CELL-unit squares (x, z) of their sphere centres: a square out of the view or beyond its
    /// members' farthest draw distance skips them all (console run 082: Al'Taieu tested all 7384 a frame).
    cells: Vec<Cell>,
    placed: Vec<Placed>,
    /// Per placement (same index), the words the selection tests.
    hot: Vec<Hot>,
    /// The MZB's camera lists by offset (dat/zone.rs camera_lists): placement records.
    lists: HashMap<u32, Vec<u32>>,
    /// dat/zone.rs list_base: placements before it (a voyage's world: the sea under a ferry) are in no list's slot
    /// and always draw (FUN_1017b510; render/mod.rs set_camera_list). Without it the deck's list left the sea out.
    list_base: u32,
    /// The list the mask below is for, and per placement whether it draws.
    shown_by: std::cell::RefCell<(u32, Vec<bool>, Vec<u32>)>,
    /// The area environments its placements are lit by (4ccs, slot - 1).
    area_keys: Vec<u32>,
}

/// What a frame drew.
#[derive(Default, Clone, Copy)]
pub struct Drawn {
    pub draws: u32,
    pub tris: u32,
    /// Placements in the view (listed ones, under a camera list), and candidates the list left out before the view
    /// test (none when only the list's own placements were taken).
    pub placed: u32,
    pub unlisted: u32,
    /// Placements drawn at a lower level of detail (medium or low).
    pub lowered: u32,
    /// Placements in the view beyond the draw distance (not drawn).
    pub beyond: u32,
    /// Placements drawn with point lights.
    pub lamplit: u32,
    /// Microseconds: picking the placements (culling, bands, lights, matrices), the GL passes, and of those the
    /// glDrawElements calls (every 8th timed, x 8: an estimate).
    pub select_us: u32,
    pub passes_us: u32,
    pub calls_us: u32,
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
        let mut chunks: Vec<(GLuint, GLuint)> = Vec::new();
        let (mut cv, mut ci): (Vec<Vert>, Vec<u16>) = (Vec::new(), Vec::new());
        let flush = |cv: &mut Vec<Vert>, ci: &mut Vec<u16>, chunks: &mut Vec<(GLuint, GLuint)>| {
            if !cv.is_empty() {
                chunks.push((buffer(GL_ARRAY_BUFFER, as_bytes(cv)), buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(ci))));
                cv.clear();
                ci.clear();
            }
        };
        let mut mesh_models: Vec<std::ops::Range<usize>> = Vec::new();
        // Each GPU model's source (mesh, model) and indices as a list (a merge copies them).
        let mut model_src: Vec<(usize, usize)> = Vec::new();
        let mut mesh_bounds: Vec<(Vec3, f32)> = Vec::new();
        for (mesh_i, mesh) in scene.meshes.iter().enumerate() {
            let start = models.len();
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for (model_i, model) in mesh.models.iter().enumerate() {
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
                if cv.len() + model.vertices.len() > CHUNK_VERTS {
                    flush(&mut cv, &mut ci, &mut chunks);
                }
                let base = cv.len() as u16;
                let first = ci.len() * 2;
                cv.extend(model.vertices.iter().map(vert));
                ci.extend(idx.iter().map(|&i| base + i));
                let (pass, alpha_ref) = pass_of(&mesh.name, model.blending);
                model_src.push((mesh_i, model_i));
                models.push(ModelGpu {
                    chunk: chunks.len(),
                    first,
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
        let mut area_keys: Vec<u32> = Vec::new();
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
                bands: bands
                    .iter()
                    .map(|&(i, a, b)| {
                        let r = mesh_models[i].clone();
                        let passes = models[r.clone()].iter().fold(0, |a, m: &ModelGpu| a | m.pass.bit());
                        (r, a, b, passes)
                    })
                    .collect(),
                matrix: m,
                nmat: normal_matrix(m),
                mirrored: m.determinant() < 0.0,
                center: m.transform_point3(c),
                radius: r * k,
                link: p.link,
                door,
                own_dist: p.own_dist,
                part,
                rec: if door != 0 { u32::MAX } else { pi as u32 },
                lights: p.lights.map(|k| if k as u8 == b'c' { 0 } else { k }),
                recs: Vec::new(),
                area: match area_keys.iter().position(|&k| k == p.area) {
                    _ if p.area == 0 => 0,
                    Some(s) => s as u8 + 1,
                    None if area_keys.len() < 255 => {
                        area_keys.push(p.area);
                        area_keys.len() as u8
                    }
                    None => 0,
                },
            });
        }
        let mut merge_of = vec![0u8; placed.len()];
        let mut origins: Vec<(Vec3, f32)> = placed.iter().map(|p| (p.matrix.w_axis.truncate(), 0.0)).collect();
        merge_scenery(
            scene,
            &models.iter().map(|m| (m.tex, m.pass, m.alpha_ref, m.cull)).collect::<Vec<_>>(),
            &model_src,
            &mut placed,
            &mut merge_of,
            &mut origins,
            &mut models,
            (&mut cv, &mut ci, &mut chunks),
            &flush,
        );
        merge_of.resize(placed.len(), 2);
        flush(&mut cv, &mut ci, &mut chunks);
        drop((cv, ci));
        let lists = scene.camera_lists.clone();
        let list_base = scene.list_base;
        let mut grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        for (i, p) in placed.iter().enumerate() {
            let key = ((p.center.x / CELL).floor() as i32, (p.center.z / CELL).floor() as i32);
            grid.entry(key).or_default().push(i as u32);
        }
        let mut cells: Vec<Cell> = grid
            .into_values()
            .map(|members| {
                let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
                let (mut olo, mut ohi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
                let (mut own_max, mut any_zone_reach) = (0.0f32, false);
                for &i in &members {
                    let p: &Placed = &placed[i as usize];
                    lo = lo.min(p.center - Vec3::splat(p.radius));
                    hi = hi.max(p.center + Vec3::splat(p.radius));
                    let (o, spread) = origins[i as usize];
                    (olo, ohi) = (olo.min(o - Vec3::splat(spread)), ohi.max(o + Vec3::splat(spread)));
                    match p.own_dist {
                        Some(d) => own_max = own_max.max(d),
                        None => any_zone_reach = true,
                    }
                }
                Cell {
                    center: (lo + hi) / 2.0,
                    radius: (hi - lo).length() / 2.0,
                    origins: (olo, ohi),
                    own_max,
                    any_zone_reach,
                    members,
                }
            })
            .collect();
        cells.sort_by_key(|c| c.members[0]);
        let hot = placed
            .iter()
            .enumerate()
            .map(|(i, p)| Hot {
                center: p.center,
                radius: p.radius,
                origin: origins[i].0,
                own: p.own_dist.unwrap_or(f32::NAN),
                link: p.link,
                door: p.door,
                merge: merge_of[i],
                spread: origins[i].1,
            })
            .collect();
        ZoneGpu {
            textures,
            models,
            chunks,
            cells,
            placed,
            hot,
            lists,
            list_base,
            shown_by: Default::default(),
            area_keys,
        }
    }

    /// The placements a camera list lets draw (FUN_1017b510: retail's potentially visible sets, picked by the
    /// collision object under the eye, client/ground.rs camera_list); None (draw all) for 0 or a list we lack. Kept
    /// for the list in force.
    /// The camera list's mask over the placements and the allowed placements' indices (in file order), made once per
    /// list.
    fn allowed(&self, list: u32) -> Option<std::cell::Ref<'_, (u32, Vec<bool>, Vec<u32>)>> {
        let l = self.lists.get(&list)?;
        if self.shown_by.borrow().0 != list {
            let listed: std::collections::HashSet<u32> = l.iter().copied().collect();
            let mask: Vec<bool> = self
                .placed
                .iter()
                .map(|p| {
                    let ok = |r: u32| r == u32::MAX || r < self.list_base || listed.contains(&r);
                    if p.recs.is_empty() { ok(p.rec) } else { p.recs.iter().any(|&r| ok(r)) }
                })
                .collect();
            let idx = (0..mask.len() as u32).filter(|&i| mask[i as usize]).collect();
            *self.shown_by.borrow_mut() = (list, mask, idx);
        }
        Some(self.shown_by.borrow())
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
    /// `list`: the camera list in force (0: none, all draw). `points`: the lit point lights by key. `world`: a model
    /// actor's matrix (a ship, client/ships.rs) put before every placement's; such a model has no draw distance
    /// (retail's XiModelActor has no distance test) and no lamps.
    #[allow(clippy::too_many_arguments)]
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
        world: Option<Mat4>,
        areas: &HashMap<u32, Atmos>,
    ) -> Drawn {
        let mut out = Drawn::default();
        // Each area slot's lighting (None: the zone's; an area without data for this time and weather too).
        let on = AREA_LIGHT.load(std::sync::atomic::Ordering::Relaxed);
        let area_light: Vec<Option<&Atmos>> =
            std::iter::once(None).chain(self.area_keys.iter().map(|k| areas.get(k).filter(|_| on))).collect();
        let t_select = std::time::Instant::now();
        let planes = frustum(vp);
        let allowed = self.allowed(list);
        // The candidates: members of the grid squares in view and within reach (every placement for a moved model, a
        // ship: its spheres are in its own space), in file order.
        let mut cand: Vec<u32> = Vec::with_capacity(self.placed.len() / 2);
        // A camera list naming few placements: just those (Western Adoulin: 1101 placements in view, the list leaving
        // out 1017 of them after each had its six plane tests, emulator run 289).
        let few = allowed.as_ref().filter(|a| a.2.len() * 4 <= self.placed.len());
        if world.is_some() {
            cand.extend(0..self.placed.len() as u32);
        } else if let Some(a) = few {
            cand.extend_from_slice(&a.2);
        } else {
            // Members marked in a bit set (file order without a sort; unlisted ones counted here, never tested): the
            // console spent 0.70 ms gathering + sorting ~1,800 candidates in Western Adoulin (run 138).
            let mut bits = vec![0u32; self.placed.len().div_ceil(32)];
            for c in &self.cells {
                if !visible(&planes, c.center, c.radius) {
                    continue;
                }
                // The farthest any member may draw (as below): own distances x K, the zone's D for the rest (D 0:
                // no limit).
                let zone_reach = if atmos.reach > 0.0 { atmos.reach } else { f32::INFINITY };
                let reach = (c.own_max * atmos.k).max(if c.any_zone_reach { zone_reach } else { 0.0 });
                let near = eye.clamp(c.origins.0, c.origins.1);
                if near.distance_squared(eye) > reach * reach {
                    out.beyond += c.members.len() as u32;
                    continue;
                }
                match allowed.as_ref() {
                    Some(a) => {
                        for &i in &c.members {
                            if a.1[i as usize] {
                                bits[i as usize >> 5] |= 1 << (i & 31);
                            } else {
                                out.unlisted += 1;
                            }
                        }
                    }
                    None => {
                        for &i in &c.members {
                            bits[i as usize >> 5] |= 1 << (i & 31);
                        }
                    }
                }
            }
            for (w, &word) in bits.iter().enumerate() {
                let mut word = word;
                while word != 0 {
                    cand.push((w as u32) << 5 | word.trailing_zeros());
                    word &= word - 1;
                }
            }
        }
        let dbg_t1 = std::time::Instant::now(); // VITA-DEBUG
        let mut lits: Vec<[Option<PointLight>; 4]> = Vec::new();
        let mut moves: Vec<(Mat4, Mat4)> = Vec::new();
        let mut shown: Vec<Shown> = Vec::with_capacity(cand.len());
        let skip = if MERGE.load(std::sync::atomic::Ordering::Relaxed) { 1 } else { 2 };
        for &i in &cand {
            if self.hot[i as usize].merge == skip {
                continue;
            }
            // The list first: a lookup, before the plane tests (the grid's candidates are listed already).
            if few.is_some() || world.is_some() {
                if allowed.as_ref().is_some_and(|a| !a.1[i as usize]) {
                    out.unlisted += 1;
                    continue;
                }
            }
            let h = &self.hot[i as usize];
            if h.link != 0 && Some(h.link) == hide {
                continue;
            }
            let center = world.map_or(h.center, |w| w.transform_point3(h.center));
            if !visible(&planes, center, h.radius) {
                continue;
            }
            out.placed += 1;
            // Its band for the eye's distance to its origin (the low mesh far away; none in a gap).
            let mut d2 = world.map_or(h.origin, |w| w.transform_point3(h.origin)).distance_squared(eye);
            if h.spread > 0.0 {
                d2 = (d2.sqrt() - h.spread).max(0.0).powi(2);
            }
            // Retail's draw distance to the placement's origin (FUN_1017c9c0, as render/zone.wgsl cull_visible): its
            // own times K, a door group's within both that and the zone's D, else D (0: none).
            let reach = match (!h.own.is_nan()).then_some(h.own) {
                Some(o) if h.door != 0 && atmos.reach > 0.0 => (o * atmos.k).min(atmos.reach),
                Some(o) => o * atmos.k,
                None => atmos.reach,
            };
            if world.is_none() && reach > 0.0 && d2 > reach * reach {
                out.beyond += 1;
                continue;
            }
            let p = &self.placed[i as usize];
            let Some((k, b)) = p.bands.iter().enumerate().find(|(_, b)| d2 >= b.1 && d2 < b.2) else { continue };
            out.lowered += (k > 0) as u32;
            // Its lit lights that reach its bounding sphere (no lookups without lights).
            let mut lit = u16::MAX;
            if !points.is_empty() && world.is_none() && p.lights != [0; 4] {
                let l = p.lights.map(|k| {
                    (k != 0)
                        .then(|| points.get(&k))
                        .flatten()
                        .filter(|l| l.pos.distance(p.center) <= p.radius + l.range)
                        .copied()
                });
                if l.iter().any(|l| l.is_some()) {
                    lit = lits.len() as u16;
                    lits.push(l);
                }
            }
            // Its matrices once a frame; a moved one's (door part, ship) world and normal matrices made here, the
            // rest use their own.
            // A door part's pose (the closure only for doors).
            let m = match (p.door != 0).then(|| pose(p.door, p.part)).flatten() {
                Some(local) => p.matrix * local,
                None => p.matrix,
            };
            let m = world.map_or(m, |w| w * m);
            let moved = if p.door != 0 || world.is_some() {
                moves.push((m, normal_matrix(m)));
                (moves.len() - 1) as u16
            } else {
                u16::MAX
            };
            shown.push(Shown { i, p, models: b.0.clone(), lit, moved, passes: b.3, mvp: *vp * m });
        }
        drop(allowed);
        let dbg_t2 = std::time::Instant::now(); // VITA-DEBUG
        // Draw order (indices into shown, not the entries moved): lamp-lit last in each pass (one program switch), by
        // area (fewer light switches), by chunk within (fewer buffer switches); the blend pass in file order, lamp-lit
        // last.
        // One integer key each (lit, chunk, index), sorted as plain u64s.
        let mut keys: Vec<u64> = shown
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let chunk = self.models.get(s.models.start).map_or(0, |m| m.chunk) as u64;
                let area = if area_light[s.p.area as usize].is_some() { s.p.area as u64 } else { 0 };
                ((s.lit != u16::MAX) as u64) << 63 | area << 55 | (chunk & 0x7f_ffff) << 32 | k as u64
            })
            .collect();
        keys.sort_unstable();
        let order: Vec<u32> = keys.iter().map(|&k| k as u32).collect();
        // shown is in file order: unlit blended ones, then lit ones (a partition, no sort).
        let blended = |lit: bool| {
            shown
                .iter()
                .enumerate()
                .filter(move |(_, s)| s.passes & Pass::Blend.bit() != 0 && (s.lit != u16::MAX) == lit)
                .map(|(k, _)| k as u32)
        };
        let blend_order: Vec<u32> = blended(false).chain(blended(true)).collect();
        let shared = SHARED_BUFFERS.load(std::sync::atomic::Ordering::Relaxed);
        out.select_us = t_select.elapsed().as_micros() as u32;
        // VITA-DEBUG: selection's parts (candidates, the loop, the sorts), logged every 300 draws of the zone.
        {
            use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
            static SEL: [AtomicU64; 4] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
            SEL[0].fetch_add((dbg_t1 - t_select).as_micros() as u64, Relaxed);
            SEL[1].fetch_add((dbg_t2 - dbg_t1).as_micros() as u64, Relaxed);
            SEL[2].fetch_add(dbg_t2.elapsed().as_micros() as u64, Relaxed);
            if SEL[3].fetch_add(1, Relaxed) % 300 == 299 && world.is_none() && hide.is_some() == false {
                let n = 300.0 * 1000.0;
                log::info!(
                    "scenery select ms (last 300): candidates {:.2}, loop {:.2} ({} candidates, {} shown), sorts {:.2}",
                    SEL[0].swap(0, Relaxed) as f64 / n,
                    SEL[1].swap(0, Relaxed) as f64 / n,
                    cand.len(),
                    shown.len(),
                    SEL[2].swap(0, Relaxed) as f64 / n
                );
            }
        }
        let t_passes = std::time::Instant::now();
        out.lamplit = lits.len() as u32;
        unsafe {
            for i in 0..4 {
                glEnableVertexAttribArray(i);
            }
        }
        for pass in [Pass::Opaque, Pass::Cutout, Pass::Blend] {
            progs.begin(pass, atmos);
            let (plain, lamp) = progs.of(pass);
            let mut prog = plain;
            // The area slot each program's light is set for (begin set the zone's).
            let mut lit_for = [0u8; 2];
            // GL state already set this pass (the budget pass: vitaGL's calls cost CPU): culling, alpha reference,
            // texture.
            let (mut cull_on, mut aref, mut bound, mut front, mut chunk) = (None, f32::NAN, None, None, None);
            let ord = if pass == Pass::Blend { &blend_order } else { &order };
            for &k in ord {
                let s = &shown[k as usize];
                if s.passes & pass.bit() == 0 {
                    continue;
                }
                let (p, models, mvp) = (s.p, &s.models, s.mvp);
                let lit = (s.lit != u16::MAX).then(|| &lits[s.lit as usize]);
                let (world, nmat) = if s.moved != u16::MAX { moves[s.moved as usize] } else { (p.matrix, p.nmat) };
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
                            let a = if area_light[p.area as usize].is_some() { p.area } else { 0 };
                            let slot = (prog.id == lamp.id) as usize;
                            if lit_for[slot] != a {
                                Programs::light(prog, area_light[a as usize].unwrap_or(atmos));
                                lit_for[slot] = a;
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
                            if front != Some(p.mirrored) {
                                glFrontFace(if p.mirrored { GL_CCW } else { GL_CW });
                                front = Some(p.mirrored);
                            }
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
                        if !shared || chunk != Some(m.chunk) {
                            let (vbo, ibo) = self.chunks[m.chunk];
                            glBindBuffer(GL_ARRAY_BUFFER, vbo);
                            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, ibo);
                            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, STRIDE, std::ptr::null());
                            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, STRIDE, 12 as *const c_void);
                            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, STRIDE, 16 as *const c_void);
                            glVertexAttribPointer(3, 4, GL_BYTE, GL_TRUE, STRIDE, 24 as *const c_void);
                            chunk = Some(m.chunk);
                        }
                        if out.draws & 7 == 0 {
                            let t = std::time::Instant::now();
                            glDrawElements(GL_TRIANGLES, m.count, GL_UNSIGNED_SHORT, m.first as *const c_void);
                            out.calls_us += t.elapsed().as_micros() as u32 * 8;
                        } else {
                            glDrawElements(GL_TRIANGLES, m.count, GL_UNSIGNED_SHORT, m.first as *const c_void);
                        }
                    }
                    out.draws += 1;
                    out.tris += m.count as u32 / 3;
                }
            }
        }
        unsafe {
            glDisable(GL_CULL_FACE);
            glDisable(GL_BLEND);
            glDisable(GL_POLYGON_OFFSET_FILL);
            glDepthMask(GL_TRUE);
        }
        out.passes_us = t_passes.elapsed().as_micros() as u32;
        out
    }
}

/// MERGE: picks the merge members among `placed`, joins them into groups (new GPU models in the chunk buffers, a new
/// Placed each), marks members 1 in `merge_of`, and gives each group its origin box (`origins`: middle, spread).
/// `gpu`: each GPU model's (texture, pass, alpha reference, culling); `src`: its (mesh, model) in the scene.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn merge_scenery(
    scene: &ZoneScene,
    gpu: &[(GLuint, Pass, f32, bool)],
    src: &[(usize, usize)],
    placed: &mut Vec<Placed>,
    merge_of: &mut [u8],
    origins: &mut Vec<(Vec3, f32)>,
    models: &mut Vec<ModelGpu>,
    (cv, ci, chunks): (&mut Vec<Vert>, &mut Vec<u16>, &mut Vec<(GLuint, GLuint)>),
    flush: &dyn Fn(&mut Vec<Vert>, &mut Vec<u16>, &mut Vec<(GLuint, GLuint)>),
) {
    let t = std::time::Instant::now();
    // Members by (square, own draw distance bits).
    let mut squares: HashMap<(i32, i32, i32, u32, u8), Vec<usize>> = HashMap::new();
    for (k, p) in placed.iter().enumerate() {
        if p.door != 0 || p.link != 0 || p.rec == u32::MAX || p.radius <= 0.0 || p.radius > MERGE_RADIUS {
            continue;
        }
        let [(r, lo, hi, _)] = p.bands.as_slice() else { continue };
        if *lo >= 0.0 || *hi != f32::MAX || r.is_empty() {
            continue;
        }
        let sp = &scene.placements[p.rec as usize];
        if sp.world || sp.deferred || sp.normalize || sp.lights.iter().any(|&l| l != 0) {
            continue;
        }
        if scene.meshes[src[r.start].0].animated || gpu[r.clone()].iter().any(|g| g.1 == Pass::Blend) {
            continue;
        }
        let c = (p.center / MERGE_CELL).floor();
        let own = p.own_dist.map_or(u32::MAX, f32::to_bits);
        squares.entry((c.x as i32, c.y as i32, c.z as i32, own, p.area)).or_default().push(k);
    }
    // Each square's draws saved and bytes; the best per byte first, under the cap.
    let mut plan: Vec<(f64, usize, Vec<usize>)> = squares
        .into_values()
        .filter(|m| m.len() >= 2)
        .filter_map(|mut members| {
            members.sort_unstable();
            let (mut draws, mut bytes) = (0usize, 0usize);
            let mut keys = std::collections::HashSet::new();
            for &k in &members {
                for g in placed[k].bands[0].0.clone() {
                    draws += 1;
                    keys.insert((gpu[g].0, gpu[g].1.bit(), gpu[g].2.to_bits(), gpu[g].3));
                    let (mi, j) = src[g];
                    let m = &scene.meshes[mi].models[j];
                    bytes += m.vertices.len() * STRIDE as usize + m.indices.len() * 6;
                }
            }
            let saved = draws.saturating_sub(keys.len());
            (saved > 0).then(|| (saved as f64 / bytes.max(1) as f64, bytes, members))
        })
        .collect();
    plan.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut used, mut members_n, mut draws_before, mut groups_n, mut capped) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let draws_first = models.len();
    for (_, bytes, members) in plan {
        if used + bytes > MERGE_CAP {
            capped += 1;
            continue;
        }
        used += bytes;
        // Per key, every member model's triangles in world space.
        let mut by_key: Vec<((GLuint, u8, u32, bool), Vec<(usize, usize)>)> = Vec::new();
        for &k in &members {
            for g in placed[k].bands[0].0.clone() {
                let key = (gpu[g].0, gpu[g].1.bit(), gpu[g].2.to_bits(), gpu[g].3);
                match by_key.iter_mut().find(|e| e.0 == key) {
                    Some(e) => e.1.push((k, g)),
                    None => by_key.push((key, vec![(k, g)])),
                }
                draws_before += 1;
            }
        }
        let start = models.len();
        let mut passes = 0u8;
        for (_, list) in &by_key {
            let g0 = list[0].1;
            let (tex, pass, alpha_ref, cull) = gpu[g0];
            passes |= pass.bit();
            let mut open: Option<usize> = None;
            for &(k, g) in list {
                let p = &placed[k];
                let (mi, j) = src[g];
                let model = &scene.meshes[mi].models[j];
                let idx = if model.strip { strip_to_list(&model.indices) } else { model.indices.clone() };
                let n = model.vertices.len();
                if n > CHUNK_VERTS {
                    continue;
                }
                if cv.len() + n > CHUNK_VERTS {
                    flush(cv, ci, chunks);
                    open = None;
                }
                let m = match open {
                    Some(m) => m,
                    None => {
                        models.push(ModelGpu {
                            chunk: chunks.len(),
                            first: ci.len() * 2,
                            count: 0,
                            tex,
                            pass,
                            alpha_ref,
                            cull,
                        });
                        open = Some(models.len() - 1);
                        models.len() - 1
                    }
                };
                let base = cv.len() as u16;
                let n3 = glam::Mat3::from_mat4(p.nmat);
                cv.extend(model.vertices.iter().map(|v| {
                    let pos = p.matrix.transform_point3(Vec3::from(v.pos)).to_array();
                    vert_at(v, pos, (n3 * Vec3::from(v.normal)).to_array())
                }));
                let before = ci.len();
                for t in idx.chunks_exact(3).filter(|t| t.iter().all(|&i| (i as usize) < n)) {
                    // Front faces are clockwise; a mirrored placement's turn the other way.
                    if p.mirrored {
                        ci.extend([base + t[0], base + t[2], base + t[1]]);
                    } else {
                        ci.extend([base + t[0], base + t[1], base + t[2]]);
                    }
                }
                models[m].count += (ci.len() - before) as i32;
            }
        }
        // The group's sphere round its members' spheres, the box round their origins.
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let (mut olo, mut ohi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for &k in &members {
            let p = &placed[k];
            lo = lo.min(p.center - Vec3::splat(p.radius));
            hi = hi.max(p.center + Vec3::splat(p.radius));
            let o = p.matrix.w_axis.truncate();
            (olo, ohi) = (olo.min(o), ohi.max(o));
            merge_of[k] = 1;
        }
        let first = &placed[members[0]];
        let group = Placed {
            bands: vec![(start..models.len(), -1.0, f32::MAX, passes)],
            matrix: Mat4::IDENTITY,
            nmat: Mat4::IDENTITY,
            mirrored: false,
            center: (lo + hi) / 2.0,
            radius: (hi - lo).length() / 2.0,
            link: 0,
            door: 0,
            own_dist: first.own_dist,
            part: 0,
            rec: first.rec,
            lights: [0; 4],
            recs: members.iter().map(|&k| placed[k].rec).collect(),
            area: first.area,
        };
        placed.push(group);
        origins.push(((olo + ohi) / 2.0, (ohi - olo).length() / 2.0));
        members_n += members.len();
        groups_n += 1;
    }
    if groups_n > 0 || capped > 0 {
        log::info!(
            "scenery merge: {members_n} placements ({draws_before} draws) -> {groups_n} groups ({} draws), {:.1} MiB, \
             {capped} squares left out by the cap, {:.0} ms",
            models.len() - draws_first,
            used as f64 / 1048576.0,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
}

impl Drop for ZoneGpu {
    fn drop(&mut self) {
        let bufs: Vec<GLuint> = self.chunks.iter().flat_map(|&(v, i)| [v, i]).collect();
        unsafe { glDeleteBuffers(bufs.len() as GLsizei, bufs.as_ptr()) };
    }
}
