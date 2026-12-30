//! The PS Vita's renderer, over vitaGL (main.rs puts it in place of render/mod.rs for target_os = "vita"). It keeps
//! the names the shared modules reach for in `crate::render` (NEAR, MaterialMaps, SkinMesh) and draws
//! what milestone 1 needs: the zone's scene (zone.rs) and GPU-skinned characters (actor.rs), as the PoC's tests 3
//! and 4 measured them on the console.

pub mod actor;
pub mod effects;
pub mod fxpool;
pub mod fxupdate;
pub mod gl;
pub mod hud;
pub mod sky;
pub mod ui2d;
pub mod zone;

use crate::dat::character::Character;
use anyhow::{Result, bail};
use gl::*;
use std::collections::HashMap;
use std::ffi::CString;
use std::path::Path;

/// The near clip plane (fx/emit.rs reads it as the desktop's).
pub const NEAR: f32 = 0.1;

/// material::Material::gpu: the material pack's maps are not drawn on the Vita, so nothing is kept.
pub type MaterialMaps = ();

/// The screen.
pub const W: i32 = 960;
pub const H: i32 = 544;

/// Bones the skinning shader takes (rows of 3 x 4 in `bones[300]`, actor.rs), counted in a look's palette (the bones
/// its mesh weights), not its skeleton: a Mithra's skeleton has 108 bones, and an upload of more than 300 rows left
/// the shader with none (run 003: the body collapsed, only the wand showed).
pub const MAX_BONES: usize = 100;

/// One corner for GPU skinning: both influences' weighted position (w = weight) and normal, the two bones, uv.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SkinVertex {
    pub p0: [f32; 4],
    pub p1: [f32; 4],
    pub n0: [f32; 3],
    pub n1: [f32; 3],
    pub bones: [f32; 2],
    pub uv: [f32; 2],
}

/// A mesh part's corners (one per distinct (vertex, uv)), its triangles as 16-bit indices, and its draws by texture
/// name: (texture, first index, index count).
pub struct SkinPart {
    pub verts: Vec<SkinVertex>,
    pub indices: Vec<u16>,
    pub groups: Vec<(String, i32, i32)>,
}

/// A model's skinned bind-pose corners, built on the loader thread (Character::prepare); actor.rs uploads them.
pub struct SkinMesh {
    pub parts: Vec<SkinPart>,
    /// Lowest y of the bind pose (y is down: the top of the model); stub models a few millimetres tall stay hidden.
    pub top: f32,
    /// The skeleton's bones the vertices use, in palette order: a vertex's bone numbers index this.
    pub palette: Vec<u16>,
    /// More bones used than MAX_BONES (the rest drawn on the last).
    pub clamped: bool,
}

impl SkinMesh {
    pub fn build(ch: &Character) -> Self {
        // The palette: every bone an influence names, in skeleton order.
        let mut used = std::collections::BTreeSet::new();
        for mesh in &ch.parts {
            for inf in &mesh.vertices {
                used.insert(inf.first().map_or(0, |i| i.bone));
                used.insert(inf.get(1).map_or(0, |i| i.bone));
            }
        }
        let palette: Vec<u16> = used.iter().map(|&b| b as u16).collect();
        let clamped = palette.len() > MAX_BONES;
        let slot: HashMap<usize, usize> = used.iter().enumerate().map(|(k, &b)| (b, k)).collect();
        let bone = |b: usize| slot.get(&b).copied().unwrap_or(0).min(MAX_BONES - 1) as f32;
        let mut parts = Vec::new();
        let mut top = 0.0f32;
        // `wepN` meshes the model starts with hidden (the range slot's wep2: render/mod.rs hidden_weps) are left
        // out: nothing here shows them yet (retail's shot / song op 0x75), and drawn at rest a bow lay at the feet.
        let hidden = ch.init_hidden_mask();
        let wep =
            |name: &str| name.trim_end_matches(['\0', ' ']).strip_prefix("wep").and_then(|d| d.parse::<u8>().ok());
        for mesh in ch.parts.iter().filter(|m| wep(&m.name).is_none_or(|n| n >= 16 || hidden & 1 << n == 0)) {
            let mut corner_of: HashMap<(u16, u32, u32), u16> = HashMap::new();
            let mut verts: Vec<SkinVertex> = Vec::new();
            let mut indices: Vec<u16> = Vec::new();
            let mut groups = Vec::new();
            let mut full = false;
            for g in &mesh.groups {
                let first = indices.len() as i32;
                for tri in &g.triangles {
                    if tri.iter().any(|c| c.vertex as usize >= mesh.vertices.len()) {
                        continue;
                    }
                    if verts.len() + 3 > 65535 {
                        full = true;
                        break;
                    }
                    for c in tri {
                        let key = (c.vertex, c.uv[0].to_bits(), c.uv[1].to_bits());
                        let i = *corner_of.entry(key).or_insert_with(|| {
                            let inf = &mesh.vertices[c.vertex as usize];
                            let i0 = inf.first().copied().unwrap_or_default();
                            let i1 = inf.get(1).copied().unwrap_or_default();
                            verts.push(SkinVertex {
                                p0: [i0.pos.x, i0.pos.y, i0.pos.z, i0.weight],
                                p1: [i1.pos.x, i1.pos.y, i1.pos.z, i1.weight],
                                n0: i0.normal.to_array(),
                                n1: i1.normal.to_array(),
                                bones: [bone(i0.bone), bone(i1.bone)],
                                uv: c.uv,
                            });
                            (verts.len() - 1) as u16
                        });
                        indices.push(i);
                    }
                }
                let count = indices.len() as i32 - first;
                if count > 0 {
                    groups.push((g.texture.clone(), first, count));
                }
            }
            if full {
                log::warn!("a mesh part of over 65535 corners: cut short");
            }
            if !groups.is_empty() {
                parts.push(SkinPart { verts, indices, groups });
            }
        }
        // The height as it stands: its idle motion's first frame (the client's own CPU skin, once). Not the rest
        // pose: a PC skeleton's rest pose puts a Mithra's top 0.1 above her feet, under the stub-model cut (run 002).
        let idle = ["idl", "chi"].iter().map(|n| ch.find_animations(n)).find(|v| !v.is_empty()).unwrap_or_default();
        let frames: Vec<_> = idle.iter().map(|a| (*a, 0.0)).collect();
        let stand = crate::dat::character::pose(&ch.skeleton, &frames);
        for mesh in &ch.parts {
            for (p, _) in crate::dat::character::skin(mesh, &stand) {
                top = top.min(p.y);
            }
        }
        SkinMesh { parts, top, palette, clamped }
    }
}

/// Compiles a CG shader with vitaGL's runtime compiler (libshacccg). On failure the compiler's own messages are
/// logged: vdpm's vitaGL keeps no info log, so the source is compiled again straight through vitashark.
pub fn compile(kind: GLenum, src: &str, what: &str) -> Result<GLuint> {
    unsafe {
        let s = glCreateShader(kind);
        let c = CString::new(src).unwrap();
        let p = c.as_ptr();
        let len = src.len() as GLint;
        glShaderSource(s, 1, &p, &len);
        glCompileShader(s);
        let gl_error = glGetError();
        let mut ok = 0;
        glGetShaderiv(s, GL_COMPILE_STATUS, &mut ok);
        if ok == 0 {
            // GL_INVALID_OPERATION (0x502) from glCompileShader: the compiler did not load.
            log::error!("{what} shader did not compile; GL error {gl_error:#x}; the compiler's messages:");
            let kind = if kind == GL_CG_FRAGMENT_SHADER_EXT { SHARK_FRAGMENT_SHADER } else { SHARK_VERTEX_SHADER };
            shark_install_log_cb(Some(shark_log));
            let mut size = 0u32;
            let prog = shark_compile_shader(c.as_ptr(), &mut size, kind);
            shark_clear_output();
            log::error!(
                "  (direct compile: {})",
                if prog.is_null() { "failed too".to_string() } else { format!("succeeded, {size} bytes") }
            );
            bail!("{what} shader did not compile");
        }
        Ok(s)
    }
}

unsafe extern "C" fn shark_log(msg: *const std::ffi::c_char, level: i32, line: i32) {
    let msg = if msg.is_null() { "".into() } else { unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy() };
    let level = ["info", "warning", "error"].get(level as usize).copied().unwrap_or("?");
    log::error!("  shader line {line}: {level}: {}", msg.trim_end());
}

/// Links a program, the attributes bound to locations 0.. in order.
pub fn link(vs: GLuint, fs: GLuint, what: &str, attribs: &[&str]) -> Result<GLuint> {
    unsafe {
        let p = glCreateProgram();
        glAttachShader(p, vs);
        glAttachShader(p, fs);
        for (i, name) in attribs.iter().enumerate() {
            let n = CString::new(*name).unwrap();
            glBindAttribLocation(p, i as GLuint, n.as_ptr());
        }
        glLinkProgram(p);
        let mut ok = 0;
        glGetProgramiv(p, GL_LINK_STATUS, &mut ok);
        if ok == 0 {
            bail!("{what} program did not link");
        }
        Ok(p)
    }
}

pub fn uniform(p: GLuint, name: &str) -> GLint {
    let n = CString::new(name).unwrap();
    unsafe { glGetUniformLocation(p, n.as_ptr()) }
}

pub fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

pub fn buffer(target: GLenum, bytes: &[u8]) -> GLuint {
    let mut b = 0;
    unsafe {
        glGenBuffers(1, &mut b);
        glBindBuffer(target, b);
        glBufferData(target, bytes.len() as GLsizeiptr, bytes.as_ptr().cast(), GL_STATIC_DRAW);
    }
    b
}

/// One texture on the GPU (linear, repeat): DXT1 / DXT3 as stored, the rest as RGBA8. Its id and bytes.
pub fn upload_texture(t: &crate::dat::zone::Texture) -> (GLuint, usize) {
    let mut id = 0;
    let mut bytes = 0;
    unsafe {
        glGenTextures(1, &mut id);
        glBindTexture(GL_TEXTURE_2D, id);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_REPEAT);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_REPEAT);
        match &t.dxt {
            Some((dxt3, blocks)) => {
                let fmt = if *dxt3 { GL_COMPRESSED_RGBA_S3TC_DXT3_EXT } else { GL_COMPRESSED_RGBA_S3TC_DXT1_EXT };
                glCompressedTexImage2D(
                    GL_TEXTURE_2D,
                    0,
                    fmt,
                    t.width as GLsizei,
                    t.height as GLsizei,
                    0,
                    blocks.len() as GLsizei,
                    blocks.as_ptr().cast(),
                );
                bytes += blocks.len();
            }
            None => {
                let p = t.rgba();
                glTexImage2D(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    t.width as GLsizei,
                    t.height as GLsizei,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    p.as_ptr().cast(),
                );
                bytes += p.len();
            }
        }
        let e = glGetError();
        if e != 0 {
            log::warn!("texture {} ({}x{}): GL error {e:#x}", t.name, t.width, t.height);
        }
    }
    (id, bytes)
}

/// Textures on the GPU by name, with a white 4 x 4 for names not found; freed on drop.
pub struct TextureSet {
    pub names: HashMap<String, GLuint>,
    pub white: GLuint,
    pub bytes: usize,
}

impl TextureSet {
    /// DXT1 / DXT3 uploaded as stored, the rest as RGBA8.
    pub fn upload(textures: &[crate::dat::zone::Texture]) -> Self {
        let mut names = HashMap::new();
        let mut bytes = 0usize;
        let new_texture = || {
            let mut t = 0;
            unsafe {
                glGenTextures(1, &mut t);
                glBindTexture(GL_TEXTURE_2D, t);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_REPEAT);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_REPEAT);
            }
            t
        };
        let white = new_texture();
        let px = [255u8; 4 * 16];
        unsafe {
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr().cast());
        }
        for t in textures {
            if names.contains_key(&t.name) {
                continue;
            }
            let (id, n) = upload_texture(t);
            bytes += n;
            names.insert(t.name.clone(), id);
        }
        TextureSet { names, white, bytes }
    }

    pub fn get(&self, name: &str) -> GLuint {
        self.names.get(name).copied().unwrap_or(self.white)
    }
}

impl Drop for TextureSet {
    fn drop(&mut self) {
        let ids: Vec<GLuint> = self.names.values().copied().chain([self.white]).collect();
        unsafe { glDeleteTextures(ids.len() as GLsizei, ids.as_ptr()) };
    }
}

/// The six planes of a GL view-projection (Gribb / Hartmann), inward-facing.
pub fn frustum(vp: &glam::Mat4) -> [glam::Vec4; 6] {
    let r = [vp.row(0), vp.row(1), vp.row(2), vp.row(3)];
    let n = |p: glam::Vec4| p / p.truncate().length();
    [n(r[3] + r[0]), n(r[3] - r[0]), n(r[3] + r[1]), n(r[3] - r[1]), n(r[3] + r[2]), n(r[3] - r[2])]
}

pub fn visible(planes: &[glam::Vec4; 6], c: glam::Vec3, r: f32) -> bool {
    planes.iter().all(|p| p.truncate().dot(c) + p.w >= -r)
}

/// Starts vitaGL: the shader compiler module first (its loader's error code logged: 0x80010002 is a safe-mode build,
/// which cannot see ur0:), then the display. vitaGL takes the RAM newlib's heap leaves, all but 16 MiB.
pub fn init(vsync: bool) -> Result<()> {
    let r = unsafe { shark_init(std::ptr::null()) };
    if r < 0 {
        bail!("the shader compiler ur0:data/libshacccg.suprx did not load: error {:#010x}", r as u32);
    }
    // The runtime shader compiler with fast precision on (vitaGL's default is off): console runs 176-177 (build
    // 216) gave Valkurm's sea 23.1 -> 19.7 ms and Ru'Hmet 19.8 -> 17.0 with the same pictures; opt level 4 (unsafe)
    // changed Ru'Hmet's picture and gained nothing more (run 175).
    unsafe { vglSetupRuntimeShaderCompiler(3, 1, 1, 1) };
    // Its result is not success: GL_TRUE means the display could not take W x H and it fell back to its largest.
    if unsafe { vglInitExtended(0x100000, W, H, 16 << 20, MSAA_NONE) } != 0 {
        log::warn!("vitaGL: {W}x{H} not available, fell back to the display's largest size");
    }
    unsafe {
        vglWaitVblankStart(if vsync { GL_TRUE } else { GL_FALSE });
        glViewport(0, 0, W, H);
        glEnable(GL_DEPTH_TEST);
        glDepthFunc(GL_LEQUAL);
        glCullFace(GL_BACK);
    }
    Ok(())
}

/// A plain frame (loading, and the last frame before exit). vitaGL's splash thread runs until the first frame
/// starts: a frame must be drawn before the process exits, or the splash faults in SceGxm (PoC test 3, runs 1-2).
pub fn clear_frame(rgb: [f32; 3]) {
    unsafe {
        glClearColor(rgb[0], rgb[1], rgb[2], 1.0);
        glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        vglSwapBuffers(GL_FALSE);
    }
}

/// The 3D scene's size in percent of W x H (100: drawn straight to the screen). Below 100 the scene goes to a smaller
/// target, stretched to the screen (bilinear) before the HUD, which stays at full size: fewer pixels for the GPU to
/// fill where it is the limit. Set each frame by the World from the debug menu's "Scene resolution" (vita/menu.rs
/// SCENE_MODE: a fixed size or Auto).
pub static SCENE_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);

/// A scaled scene's target (made on first use of its size and kept, so Auto's steps don't remake them).
struct SceneTarget {
    fbo: GLuint,
    tex: GLuint,
    prog: GLuint,
    vbo: GLuint,
    w: i32,
    h: i32,
    /// The frame (FRAME_NO) it was last drawn into.
    used: u32,
}

/// Frames a scene target may go unused before it is deleted (vitaGL gives each full-size framebuffer its own render
/// target + depth buffer, from the same memory the threads' stacks need: console run 242's interiors found no room
/// for their thread with nine kept).
const TARGET_IDLE: u32 = 120;

const SCENE_VS: &str = r#"
void main(float2 position, float2 out vTex : TEXCOORD0, float4 out gl_Position : POSITION)
{
    gl_Position = float4(position, 0.0f, 1.0f);
    vTex = position * 0.5f + 0.5f;
}
"#;
const SCENE_FS: &str = r#"
uniform sampler2D tex;
float4 main(float2 vTex : TEXCOORD0) : COLOR
{
    return tex2D(tex, vTex);
}
"#;

/// Screen effects (client/event.rs Screen, render/screenfx.rs): the crossfade's held frame (SRCALPHA /
/// INVSRCALPHA), op 0x72's flash (SRCALPHA / ONE), op 0x0e's feedback blur (last frame, UV 1 - f .. f, x 2 RGB).
const IMAGE_FS: &str = r#"
uniform sampler2D tex;
uniform float4 color;
float4 main(float2 vTex : TEXCOORD0) : COLOR
{
    return float4(tex2D(tex, vTex).rgb, color.a);
}
"#;
const FLASH_FS: &str = r#"
uniform float4 color;
float4 main(float2 vTex : TEXCOORD0) : COLOR
{
    return color;
}
"#;
const FEEDBACK_FS: &str = r#"
uniform sampler2D tex;
uniform float4 color;
uniform float zoom;
float4 main(float2 vTex : TEXCOORD0) : COLOR
{
    float2 uv = (1.0f - zoom) + vTex * (2.0f * zoom - 1.0f);
    return float4(saturate(2.0f * tex2D(tex, uv).rgb * color.rgb), color.a);
}
"#;

/// Op 0x0e's feedback blur this frame: colour (x 2 in the shader), alpha, the UV zoom, and a count that changes when
/// a new op restarts it (its first frame draws no feedback).
#[derive(Clone, Copy, Debug, Default)]
pub struct Blur {
    pub rgb: [f32; 3],
    pub a: f32,
    pub zoom: f32,
    pub start: u32,
}

/// The event's screen effects for this frame, set before finish_scene (World::frame_fx).
#[derive(Clone, Copy, Debug, Default)]
pub struct ScreenFx {
    /// Every frame drawn offscreen and the last one kept (an event runs): a crossfade can hold it.
    pub keep: bool,
    /// A crossfade starts: the last frame is held.
    pub hold: bool,
    /// The held frame's alpha (remaining / total).
    pub cross: Option<f32>,
    pub flash: Option<[f32; 4]>,
    pub blur: Option<Blur>,
}

struct FxProgs {
    image: (GLuint, GLint),
    flash: (GLuint, GLint),
    feedback: (GLuint, GLint, GLint),
}

thread_local! {
    static SCREEN_FX: std::cell::Cell<ScreenFx> = const { std::cell::Cell::new(ScreenFx {
        keep: false,
        hold: false,
        cross: None,
        flash: None,
        blur: None,
    }) };
    /// The last frame's target and the one a crossfade holds (their framebuffers).
    static LAST: std::cell::Cell<Option<GLuint>> = const { std::cell::Cell::new(None) };
    static HELD: std::cell::Cell<Option<GLuint>> = const { std::cell::Cell::new(None) };
    static FRAME_NO: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static BLUR_SEEN: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static FX_PROGS: std::cell::RefCell<Option<Option<FxProgs>>> = const { std::cell::RefCell::new(None) };
    static SCENE: std::cell::RefCell<Vec<SceneTarget>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The target this frame's scene uses (index into SCENE).
    static SCENE_CUR: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// This frame's scene went to the scaled target and is not on the screen yet.
    static SCALED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The program and quad (kept when the target is remade), or the failure (logged once).
    static SCENE_PROG: std::cell::Cell<Option<(GLuint, GLuint)>> = const { std::cell::Cell::new(None) };
    static SCENE_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The framebuffer whose depth is kept across scene breaks (vglSetFramebufferStoreLoadMode), if any.
    static DEPTH_KEPT: std::cell::Cell<Option<GLuint>> = const { std::cell::Cell::new(None) };
}

/// SCENE COPIES MID-FRAME (the effects' distortions, EffectsGl): set by the effects when the last frame wanted one.
/// While set, begin_frame keeps the scene framebuffer's depth across scene breaks, so the effects can blit the scene
/// so far into a copy and go on drawing into it with its depth intact (vitaGL gives each framebuffer a depth of its
/// own and drops it at a scene's end unless told to store it).
pub static KEEP_DEPTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The framebuffer this frame's scene is drawn into, its size, and whether its depth survives a scene break.
pub fn scene_target_now() -> (GLuint, i32, i32, bool) {
    let (fb, w, h) = if SCALED.get() {
        SCENE.with_borrow(|t| t.get(SCENE_CUR.get()).map_or((0, W, H), |t| (t.fbo, t.w, t.h)))
    } else {
        (0, W, H)
    };
    (fb, w, h, DEPTH_KEPT.get() == Some(fb))
}

/// The stretch program and its quad, made on first use (or by warm_up); None when they failed (logged once).
fn scene_prog() -> Option<(GLuint, GLuint)> {
    if SCENE_FAILED.get() {
        return None;
    }
    if let Some(p) = SCENE_PROG.get() {
        return Some(p);
    }
    let made = (|| -> Result<(GLuint, GLuint)> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, SCENE_VS, "scene scale vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, SCENE_FS, "scene scale fragment")?;
        let prog = link(vs, fs, "scene scale", &["position"])?;
        let quad: [f32; 12] = [-1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0];
        let mut vbo = 0;
        unsafe {
            glGenBuffers(1, &mut vbo);
            glBindBuffer(GL_ARRAY_BUFFER, vbo);
            glBufferData(GL_ARRAY_BUFFER, 48, quad.as_ptr().cast(), GL_STATIC_DRAW);
        }
        Ok((prog, vbo))
    })();
    match made {
        Ok(p) => {
            SCENE_PROG.set(Some(p));
            Some(p)
        }
        Err(e) => {
            log::warn!("scene scale: {e:#}; drawing at full size");
            SCENE_FAILED.set(true);
            None
        }
    }
}

/// The scene stretch and screen effect programs compiled now (at start): compiling them when first needed stalled
/// that frame 0.3 s (the stretch) and 0.9 s (the effects' three) on the console (run 240).
pub fn warm_up() {
    let t = std::time::Instant::now();
    let ok = scene_prog().is_some() && fx_progs(|_| ()).is_some();
    log::info!(
        "screen programs compiled in {:.0} ms{}",
        t.elapsed().as_secs_f32() * 1000.0,
        if ok { "" } else { " (some failed)" }
    );
}

/// A `w` x `h` target made current (made if new), not one in `avoid` (the kept and held frames); false if it can't be.
fn scene_target(w: i32, h: i32, avoid: [Option<GLuint>; 2]) -> bool {
    if SCENE_FAILED.get() {
        return false;
    }
    SCENE.with_borrow_mut(|t| {
        if let Some(i) = (0..t.len()).find(|&i| t[i].w == w && t[i].h == h && !avoid.contains(&Some(t[i].fbo))) {
            t[i].used = FRAME_NO.get();
            SCENE_CUR.set(i);
            return true;
        }
        let Some((prog, vbo)) = scene_prog() else { return false };
        let (mut fbo, mut tex) = (0, 0);
        let status = unsafe {
            glGenTextures(1, &mut tex);
            glBindTexture(GL_TEXTURE_2D, tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null());
            glGenFramebuffers(1, &mut fbo);
            glBindFramebuffer(GL_FRAMEBUFFER, fbo);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
            let status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            status
        };
        if status != GL_FRAMEBUFFER_COMPLETE {
            log::warn!("scene scale: framebuffer status {status:#x}; drawing at full size");
            unsafe {
                glDeleteFramebuffers(1, &fbo);
                glDeleteTextures(1, &tex);
            }
            SCENE_FAILED.set(true);
            return false;
        }
        log::info!("scene scale: {w} x {h} target made");
        t.push(SceneTarget { fbo, tex, prog, vbo, w, h, used: FRAME_NO.get() });
        SCENE_CUR.set(t.len() - 1);
        true
    })
}

/// This frame's screen effects (an event's crossfade, flash, blur), before begin_frame.
pub fn set_screen_fx(fx: ScreenFx) {
    SCREEN_FX.set(fx);
}

pub fn begin_frame(sky: [f32; 3]) {
    let pct = SCENE_SCALE.load(std::sync::atomic::Ordering::Relaxed).clamp(25, 100) as i32;
    let fx = SCREEN_FX.get();
    if fx.hold {
        HELD.set(LAST.get());
    } else if fx.cross.is_none() {
        HELD.set(None);
    }
    if !fx.keep {
        LAST.set(None);
        HELD.set(None);
    }
    // Targets unused for a while (other sizes, a crossfade's) deleted; the kept and held ones stay.
    let frame = FRAME_NO.get().wrapping_add(1);
    FRAME_NO.set(frame);
    let keep = [LAST.get(), HELD.get()];
    SCENE.with_borrow_mut(|t| {
        t.retain(|s| {
            let idle = frame.wrapping_sub(s.used) > TARGET_IDLE && !keep.contains(&Some(s.fbo));
            if idle {
                log::info!("scene target {} x {} deleted (unused)", s.w, s.h);
                if DEPTH_KEPT.get() == Some(s.fbo) {
                    DEPTH_KEPT.set(None);
                }
                unsafe {
                    glDeleteFramebuffers(1, &s.fbo);
                    glDeleteTextures(1, &s.tex);
                }
            }
            !idle
        })
    });
    let offscreen = pct < 100 || fx.keep;
    let (w, h) = if pct < 100 { ((W * pct / 100) & !1, (H * pct / 100) & !1) } else { (W, H) };
    // The last frame is kept apart only while a crossfade could hold it (none held) or a blur reads it: two
    // targets at most, a third only for a blur during a crossfade.
    let last = LAST.get().filter(|_| HELD.get().is_none() || fx.blur.is_some());
    let scaled = offscreen && scene_target(w, h, [last, HELD.get()]);
    SCALED.set(scaled);
    unsafe {
        if scaled {
            SCENE.with_borrow(|t| {
                let t = &t[SCENE_CUR.get()];
                glBindFramebuffer(GL_FRAMEBUFFER, t.fbo);
                glViewport(0, 0, t.w, t.h);
            });
        }
        let fb = if scaled { SCENE.with_borrow(|t| t[SCENE_CUR.get()].fbo) } else { 0 };
        let want = KEEP_DEPTH.load(std::sync::atomic::Ordering::Relaxed).then_some(fb);
        if want != DEPTH_KEPT.get() {
            if let Some(old) = DEPTH_KEPT.get() {
                vglSetFramebufferStoreLoadMode(old, GL_FALSE, GL_FALSE);
            }
            if let Some(f) = want {
                vglSetFramebufferStoreLoadMode(f, GL_TRUE, GL_TRUE);
            }
            DEPTH_KEPT.set(want);
        }
        glClearColor(sky[0], sky[1], sky[2], 1.0);
        glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    }
}

/// The 3D scene done: a scaled one is stretched onto the screen, which the HUD then draws on. Does nothing at full
/// size or when already done (end_frame calls it too, for frames without a HUD).
pub fn finish_scene() {
    if !SCALED.replace(false) {
        return;
    }
    screen_effects();
    let cur = SCENE_CUR.get();
    if SCREEN_FX.get().keep {
        LAST.set(SCENE.with_borrow(|t| t.get(cur).map(|t| t.fbo)));
    }
    SCENE.with_borrow(|t| {
        let Some(t) = t.get(cur) else { return };
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glViewport(0, 0, W, H);
            glDisable(GL_BLEND);
            glDepthMask(GL_FALSE);
            glDisable(GL_DEPTH_TEST);
            glUseProgram(t.prog);
            glBindTexture(GL_TEXTURE_2D, t.tex);
            glBindBuffer(GL_ARRAY_BUFFER, t.vbo);
            glDisableVertexAttribArray(1);
            glDisableVertexAttribArray(2);
            glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 8, std::ptr::null());
            glDrawArrays(GL_TRIANGLES, 0, 6);
            glEnable(GL_DEPTH_TEST);
            glDepthMask(GL_TRUE);
        }
    });
}

/// The screen effects' programs, made on first use (None when they fail: logged once).
fn fx_progs<R>(f: impl FnOnce(&FxProgs) -> R) -> Option<R> {
    FX_PROGS.with_borrow_mut(|p| {
        if p.is_none() {
            let made = (|| -> Result<FxProgs> {
                let one = |fs: &str, name: &str| -> Result<GLuint> {
                    let vs = compile(GL_CG_VERTEX_SHADER_EXT, SCENE_VS, name)?;
                    let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, fs, name)?;
                    let prog = link(vs, fs, name, &["position"])?;
                    Ok(prog)
                };
                let (image, flash, feedback) =
                    (one(IMAGE_FS, "crossfade")?, one(FLASH_FS, "flash")?, one(FEEDBACK_FS, "feedback blur")?);
                unsafe {
                    for prog in [image, feedback] {
                        glUseProgram(prog);
                        glUniform1i(uniform(prog, "tex"), 0);
                    }
                }
                Ok(FxProgs {
                    image: (image, uniform(image, "color")),
                    flash: (flash, uniform(flash, "color")),
                    feedback: (feedback, uniform(feedback, "color"), uniform(feedback, "zoom")),
                })
            })();
            *p = Some(made.map_err(|e| log::warn!("screen effects: {e:#}")).ok());
        }
        p.as_ref().and_then(|p| p.as_ref()).map(f)
    })
}

/// Into the current offscreen target (still bound), as FUN_100132b0 / FUN_10012250 order them: the held frame, the
/// flash, then the feedback blur from the last frame.
fn screen_effects() {
    let fx = SCREEN_FX.get();
    if fx.cross.is_none() && fx.flash.is_none() && fx.blur.is_none() {
        BLUR_SEEN.set(None);
        return;
    }
    let Some((_, vbo)) = SCENE_PROG.get() else { return };
    let tex_of =
        |f: Option<GLuint>| f.and_then(|f| SCENE.with_borrow(|t| t.iter().find(|t| t.fbo == f).map(|t| t.tex)));
    let held = tex_of(HELD.get());
    let last = tex_of(LAST.get());
    let blur_first = fx.blur.is_some_and(|b| BLUR_SEEN.replace(Some(b.start)) != Some(b.start));
    if fx.blur.is_none() {
        BLUR_SEEN.set(None);
    }
    fx_progs(|p| unsafe {
        glDisable(GL_DEPTH_TEST);
        glDepthMask(GL_FALSE);
        glEnable(GL_BLEND);
        glBindBuffer(GL_ARRAY_BUFFER, vbo);
        glDisableVertexAttribArray(1);
        glDisableVertexAttribArray(2);
        glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 8, std::ptr::null());
        if let (Some(a), Some(tex)) = (fx.cross, held) {
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            glUseProgram(p.image.0);
            glUniform4f(p.image.1, 0.0, 0.0, 0.0, a);
            glBindTexture(GL_TEXTURE_2D, tex);
            glDrawArrays(GL_TRIANGLES, 0, 6);
        }
        if let Some(c) = fx.flash {
            glBlendFunc(GL_SRC_ALPHA, GL_ONE);
            glUseProgram(p.flash.0);
            glUniform4f(p.flash.1, c[0], c[1], c[2], c[3]);
            glDrawArrays(GL_TRIANGLES, 0, 6);
        }
        if let (Some(b), Some(tex), false) = (fx.blur, last, blur_first) {
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            glUseProgram(p.feedback.0);
            glUniform4f(p.feedback.1, b.rgb[0], b.rgb[1], b.rgb[2], b.a);
            glUniform1f(p.feedback.2, b.zoom);
            glBindTexture(GL_TEXTURE_2D, tex);
            glDrawArrays(GL_TRIANGLES, 0, 6);
        }
        glEnable(GL_DEPTH_TEST);
        glDepthMask(GL_TRUE);
    });
}

/// `dialog`: a system dialog (the keyboard) is up, which vitaGL updates and draws over the frame.
pub fn end_frame(dialog: bool) {
    finish_scene();
    unsafe { vglSwapBuffers(if dialog { GL_TRUE } else { GL_FALSE }) };
}

/// SCREENSHOTS HELD while a script or remote request runs (World sets it each frame): encoded at once, written to ux0
/// only when it clears, on test.flush_shots() (SHOT_FLUSH) or past SHOT_HOLD_MAX bytes held. ux0 is the PS TV's USB
/// stick: a shot's 786 KiB took ~5 s to write, and every model / effect file read waited behind it (console run 295:
/// a cold effect file 9.4 s), which made the loads a script measures or waits on wrong.
pub static SHOT_HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static SHOT_FLUSH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Shots asked for and not yet on the card.
pub static SHOTS_PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const SHOT_HOLD_MAX: usize = 24 << 20;

/// The back buffer as a PNG (call before end_frame); written on the screenshot thread.
pub fn screenshot(path: &Path) {
    SHOTS_PENDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut px = vec![0u8; (W * H * 4) as usize];
    unsafe { glReadPixels(0, 0, W, H, GL_RGBA, GL_UNSIGNED_BYTE, px.as_mut_ptr().cast()) };
    let sent = SHOTS.get_or_init(spawn_screenshots).as_ref().map(|tx| tx.send((path.to_path_buf(), px)));
    if !matches!(sent, Some(Ok(()))) {
        log::warn!("screenshot {}: no screenshot thread", path.display());
        SHOTS_PENDING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The screenshot thread's queue, made with the first shot. One thread for the run, the shots in turn: a thread a
/// shot failed with "No more processes" when a shot came while the last one was still being written (console runs
/// 211, 220, 221: the console's thread limit is close).
static SHOTS: std::sync::OnceLock<Option<std::sync::mpsc::Sender<(std::path::PathBuf, Vec<u8>)>>> =
    std::sync::OnceLock::new();

fn spawn_screenshots() -> Option<std::sync::mpsc::Sender<(std::path::PathBuf, Vec<u8>)>> {
    let (tx, rx) = std::sync::mpsc::channel::<(std::path::PathBuf, Vec<u8>)>();
    // The PNG encoding and the write to the card took ~2 s a shot on the main thread (run 001): on a thread.
    // 1 MiB, not std's default 2 MiB a thread (the system keeps only a few MiB past vitaGL's pool).
    let spawned = std::thread::Builder::new().name("screenshot".into()).stack_size(1 << 20).spawn(move || {
        // Off the main thread's core: unpinned, the encoding (1-2 s of CPU) could run on core 0 at the main thread's
        // priority and stall the game shortly after each shot (user, 2026-12-11; the same as run 039's loaders).
        crate::vita::sys::pin("screenshot", 0b110);
        use std::sync::atomic::Ordering::Relaxed;
        // Encoded shots waiting for the card: (path, PNG, when taken).
        let mut held: Vec<(std::path::PathBuf, Vec<u8>, std::time::Instant)> = Vec::new();
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok((path, px)) => {
                    if let Some(png) = encode_shot(&path, px) {
                        held.push((path, png, std::time::Instant::now()));
                    } else {
                        SHOTS_PENDING.fetch_sub(1, Relaxed);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let bytes: usize = held.iter().map(|h| h.1.len()).sum();
            let flush = SHOT_FLUSH.swap(false, Relaxed);
            if held.is_empty() || (SHOT_HOLD.load(Relaxed) && !flush && bytes <= SHOT_HOLD_MAX) {
                continue;
            }
            for (path, png, taken) in held.drain(..) {
                let t = std::time::Instant::now();
                match std::fs::write(&path, &png) {
                    Ok(()) => log::info!(
                        "screenshot: {} (held {:.1} s, written in {:.0} ms, {} KiB)",
                        path.display(),
                        (t - taken).as_secs_f32(),
                        t.elapsed().as_secs_f32() * 1e3,
                        png.len() >> 10
                    ),
                    Err(e) => log::warn!("screenshot {}: {e}", path.display()),
                }
                SHOTS_PENDING.fetch_sub(1, Relaxed);
            }
        }
    });
    match spawned {
        Ok(_) => Some(tx),
        Err(e) => {
            log::warn!("screenshot thread: {e}");
            None
        }
    }
}

/// A read-back frame as a PNG in memory (GL rows run bottom to top; RGB: the alpha says nothing).
fn encode_shot(path: &Path, px: Vec<u8>) -> Option<Vec<u8>> {
    let t0 = std::time::Instant::now();
    let row = (W * 4) as usize;
    let mut flipped = Vec::with_capacity(px.len() / 4 * 3);
    for y in (0..H as usize).rev() {
        for p in px[y * row..(y + 1) * row].chunks_exact(4) {
            flipped.extend_from_slice(&p[..3]);
        }
    }
    drop(px);
    let mut png_bytes = Vec::with_capacity(1 << 20);
    let r = (|| -> Result<()> {
        let mut e = png::Encoder::new(&mut png_bytes, W as u32, H as u32);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.set_compression(png::Compression::Fast);
        e.write_header()?.write_image_data(&flipped)?;
        Ok(())
    })();
    match r {
        Ok(()) => {
            log::info!("screenshot {} encoded in {:.0} ms", path.display(), t0.elapsed().as_secs_f32() * 1e3);
            Some(png_bytes)
        }
        Err(e) => {
            log::warn!("screenshot {}: {e:#}", path.display());
            None
        }
    }
}

/// vitaGL's pools, free of total, MiB: (VRAM, RAM, phycont).
pub fn memory() -> [(f64, f64); 3] {
    let mib = |b: usize| b as f64 / 1048576.0;
    unsafe { [VGL_MEM_VRAM, VGL_MEM_RAM, VGL_MEM_PHYCONT].map(|k| (mib(vglMemFree(k)), mib(vglMemTotal(k)))) }
}
