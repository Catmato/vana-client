//! Effect elements on the Vita: the desktop's render/effects.rs without compute. Each frame the element update runs
//! on the CPU (fxupdate.rs, the port of effects.wgsl `update`), its readback goes straight to the effect manager,
//! then the drawn elements go back to front with their blend mode and the desktop's colour stages (effects.wgsl
//! `fs` variants 0..4).
//!
//! Drawn: D3m / MMB meshes, D3a sprites and batched particles (CMoVuAnmElem). Not yet: morphs (D3b), rings,
//! distortion (CMoDist and kin), ground projections, lens flares, damage numbers, after-images, the specular stage,
//! lit meshes (op-1 flag 16), the glows' soft edge and the projection depth bias.

use super::fxupdate::{self, Tables};
use super::gl::*;
use super::{H, W, as_bytes, compile, link, uniform};
use crate::fx::elem::{BACK_WORDS, OUT_WORDS, PART_WORDS, w};
use crate::fx::{Draw, Effects, Frame, Owner, TRAIL_ITEM, Write};
use anyhow::Result;
use glam::{Mat3, Mat4, Vec3};
use std::collections::HashMap;
use std::time::Instant;

/// render/effects.rs view_set: the camera matrices of FUN_100691d0 from the view V, as column-major glam matrices:
/// b90 = rotation only; d50 = world x / z kept as unit axes, V's image of world y kept; d10 = yaw only with world y
/// as view y; c10 = d10 · d50.
pub fn view_set(v: Mat4) -> [Mat4; 4] {
    let mut b90 = v;
    b90.w_axis = glam::Vec4::W;
    let mut d50 = v;
    d50.x_axis = glam::Vec4::new(1.0, 0.0, 0.0, 0.0);
    d50.z_axis = glam::Vec4::new(0.0, 0.0, 1.0, 0.0);
    let mut d10 = v;
    d10.y_axis = glam::Vec4::new(0.0, 1.0, 0.0, 0.0);
    d10.x_axis.y = 0.0;
    d10.z_axis.y = 0.0;
    let c10 = d50 * d10;
    [b90, d10, d50, c10]
}

// The element's model-view (out words 0..16) then the scene projection; sky meshes past the far plane are kept at
// it (effects.wgsl to_clip). `zfix`: x = 1 with the projection depth bias (FUN_10045230 step 4: near and far moved
// by out word 24, y / z = that projection's z row), w = an NDC depth nudge toward the eye for the overlays laid on
// the scenery (flag 0x8000000: Port San d'Oria's tunnel walls `ent2`, Zi'Tah's crystal glow `la67`), which the
// Vita's matrices put a hair off their surface (z-fighting; the desktop's coincide). Fog on the view depth.
const VS: &str = r#"
uniform float4x4 proj;
uniform float4x4 mv;
uniform float2 uvOff;
uniform float2 fogRange;
#ifndef B
uniform float4 zfix;
#endif
void main(float3 position, float4 color, float2 texcoord,
#ifdef B
          float4 tfv, float4 zfix, float4 out vTf : TEXCOORD2,
#endif
          float4 out vColor : COLOR, float2 out vTex : TEXCOORD0, float out vFog : TEXCOORD1,
          float4 out gl_Position : POSITION)
{
    float4 vp = mul(float4(position, 1.0f), mv);
    float4 c = mul(vp, proj);
    if (zfix.x > 0.5f) { c.z = vp.z * zfix.y + zfix.z; }
    c.z = min(c.z - zfix.w * c.w, c.w * 0.999999f);
    gl_Position = c;
    vColor = color;
#ifdef B
    vTf = tfv;
#endif
    vTex = texcoord + uvOff;
    vFog = saturate((-vp.z - fogRange.x) / (fogRange.y - fogRange.x));
}
"#;

// effects.wgsl `fs`, one program a variant (V: 0 D3m, 1 D3m untextured, 2 MMB, 3 MMB untextured, 4 D3a, 5 D3a
// batched: several sprite elements in one draw, each one's tf in its vertices (`B` in the VS)), so a pixel
// runs only its own stage (one program with every stage behind uniform branches cost the console a lot of fill in
// the rain, run 060). `sw`: y = vertex-alpha only (flag 0x10000000), z = blend mode byte, w = fog on (1) / black
// fog (2) / none.
const FS: &str = r#"
uniform sampler2D tex;
uniform float4 tf;
uniform float4 sw;
uniform float3 fogColor;
#if V == 5
float4 main(float4 vColor : COLOR, float2 vTex : TEXCOORD0, float vFog : TEXCOORD1, float4 vTf : TEXCOORD2)
#else
float4 main(float4 vColor : COLOR, float2 vTex : TEXCOORD0, float vFog : TEXCOORD1)
#endif
{
    float4 dd = vColor;
#if V == 5
    float4 f = vTf;
#else
    float4 f = tf;
#endif
    float3 rgb;
    float a;
    float mode = sw.z;
#if V == 0
    float4 t = tex2D(tex, vTex);
    rgb = saturate(saturate(2.0f * dd.rgb * t.rgb) * 2.0f * f.rgb);
    a = sw.y > 0.5f ? saturate(dd.a * 4.0f * f.a) : saturate(saturate(dd.a * t.a) * 4.0f * f.a);
    if (abs(mode - 73.0f) < 0.5f) { rgb = float3(1.0f, 1.0f, 1.0f); }
#elif V == 1
    rgb = saturate(2.0f * dd.rgb * f.rgb);
    a = saturate((abs(mode - 68.0f) < 0.5f ? 2.0f : 4.0f) * dd.a * f.a);
#elif V == 2
    float4 t = tex2D(tex, vTex);
    if (abs(mode - 100.0f) < 0.5f || sw.y > 0.5f) {
        rgb = saturate(saturate(t.rgb * dd.rgb) * f.rgb * 4.0f);
        a = saturate(4.0f * dd.a * f.a);
    } else {
        rgb = saturate(saturate(t.rgb * f.rgb) * dd.rgb * 4.0f);
        a = saturate(saturate(t.a * f.a) * dd.a * 4.0f);
    }
#elif V == 3
    rgb = saturate(2.0f * dd.rgb * f.rgb);
    a = saturate(4.0f * dd.a * f.a);
#else
    float4 t = tex2D(tex, vTex);
    float3 s0 = saturate(2.0f * dd.rgb * t.rgb);
    float s0a = sw.y > 0.5f ? dd.a : saturate(dd.a * t.a);
    rgb = saturate(2.0f * s0 * f.rgb);
    a = saturate(4.0f * s0a * f.a);
    if (abs(mode - 64.0f) < 0.5f) { a = f.a; }
#endif
#if V < 4
    if (sw.w > 0.5f) {
        float3 fc = sw.w > 1.5f ? float3(0.0f, 0.0f, 0.0f) : fogColor;
        rgb = lerp(rgb, fc, vFog);
    }
#endif
    return float4(rgb, a);
}
"#;

// The quarter-resolution weather layer (a Vita option for fill rate): the weather's precipitation drawn into a half x half
// size target holding premultiplied colour (alpha blends: rgb src.a / 1 - src.a, alpha 1 / 1 - src.a; additive:
// rgb src.a / 1, alpha unchanged), then laid over the frame as ONE / ONE_MINUS_SRC_ALPHA. The target has no depth of
// the scene, so the weather in it is not hidden behind nearer walls; darken / subtractive / 'I' blends have nothing
// under them there and show nothing.
const LAYER_VS: &str = r#"
void main(float2 position, float2 out vTex : TEXCOORD0, float4 out gl_Position : POSITION)
{
    gl_Position = float4(position, 0.0f, 1.0f);
    vTex = position * 0.5f + 0.5f;
}
"#;
const LAYER_FS: &str = r#"
uniform sampler2D tex;
float4 main(float2 vTex : TEXCOORD0) : COLOR
{
    return tex2D(tex, vTex);
}
"#;
const LW: i32 = W / 2;
const LH: i32 = H / 2;

struct Layer {
    fbo: GLuint,
    tex: GLuint,
    prog: GLuint,
    vbo: GLuint,
}

impl Layer {
    fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, LAYER_VS, "weather layer vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, LAYER_FS, "weather layer fragment")?;
        let prog = link(vs, fs, "weather layer", &["position"])?;
        let (mut fbo, mut tex, mut vbo) = (0, 0, 0);
        let quad: [f32; 12] = [-1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0];
        let status = unsafe {
            glGenTextures(1, &mut tex);
            glBindTexture(GL_TEXTURE_2D, tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, LW, LH, 0, GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null());
            glGenFramebuffers(1, &mut fbo);
            glBindFramebuffer(GL_FRAMEBUFFER, fbo);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
            let status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glGenBuffers(1, &mut vbo);
            glBindBuffer(GL_ARRAY_BUFFER, vbo);
            glBufferData(GL_ARRAY_BUFFER, 48, quad.as_ptr().cast(), GL_STATIC_DRAW);
            status
        };
        let l = Layer { fbo, tex, prog, vbo };
        if status != GL_FRAMEBUFFER_COMPLETE {
            anyhow::bail!("framebuffer status {status:#x}");
        }
        Ok(l)
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            glDeleteFramebuffers(1, &self.fbo);
            glDeleteTextures(1, &self.tex);
            glDeleteBuffers(1, &self.vbo);
        }
    }
}

/// The weather generators that are a mist, not drops (see EffectsGl::mist).
const MIST: [[u8; 4]; 1] = [*b"rai2"];

/// The NDC nudge for the overlays on the scenery (flag 0x8000000): ~0.03 units at 40 from the eye, ~0.8 at 200.
const OVERLAY_NUDGE: f32 = 4e-6;

/// A hidden element updates one frame in this many (EffectsGl::update).
const HIDDEN_EVERY: usize = 4;
/// A shown element farther than FAR_UPDATE from the eye (its view depth, out word 14) updates one frame in FAR_EVERY.
const FAR_UPDATE: f32 = 30.0;
const FAR_EVERY: usize = 2;

/// One variant's program and its uniforms.
struct Prog {
    prog: GLuint,
    u_proj: GLint,
    u_mv: GLint,
    u_uv: GLint,
    u_fog_range: GLint,
    u_zfix: GLint,
    u_tf: GLint,
    u_sw: GLint,
    u_fog_color: GLint,
}

impl Prog {
    fn new(variant: u32) -> Result<Self> {
        let batch = variant == BATCHED as u32;
        let vs_src = if batch { format!("#define B 1\n{VS}") } else { VS.to_string() };
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, &vs_src, "effects vertex")?;
        let src = format!("#define V {variant}\n{FS}");
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, &src, "effects fragment")?;
        let prog =
            link(vs, fs, "effects", &["position", "color", "texcoord", "tfv", "zfix"][..if batch { 5 } else { 3 }])?;
        Ok(Prog {
            prog,
            u_proj: uniform(prog, "proj"),
            u_mv: uniform(prog, "mv"),
            u_uv: uniform(prog, "uvOff"),
            u_fog_range: uniform(prog, "fogRange"),
            u_zfix: uniform(prog, "zfix"),
            u_tf: uniform(prog, "tf"),
            u_sw: uniform(prog, "sw"),
            u_fog_color: uniform(prog, "fogColor"),
        })
    }
}

/// The 36-byte vertex of fx/lib.rs MeshVertex and the sprite table (pos, normal, rgba, uv).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V {
    pos: [f32; 3],
    normal: [f32; 3],
    rgba: [u8; 4],
    uv: [f32; 2],
}

/// A batched sprite vertex (program BATCHED): already in view space, the uv offset added, the element's tf and
/// depth fix (VS zfix: the projection depth bias differs element to element).
#[repr(C)]
#[derive(Clone, Copy)]
struct BV {
    pos: [f32; 3],
    rgba: [u8; 4],
    uv: [f32; 2],
    tf: [f32; 4],
    zfix: [f32; 4],
}

/// The program variant drawing batched sprites.
const BATCHED: usize = 5;

struct MeshGl {
    vbo: GLuint,
    /// Per run: texture, first vertex, count.
    groups: Vec<(Option<(usize, usize)>, i32, i32)>,
    mmb: bool,
}

/// FUN_10045950's blend modes: 0 opaque, 1 alpha, 2 additive, 3 darken, 4 subtractive, 5 D3m 'I'; None = no case,
/// the previous element's blend stays (render/effects.rs blend_class).
fn blend_class(mode: u32, d3m: bool) -> Option<usize> {
    Some(match mode & 0xff {
        0x00 => 0,
        0x03 | 0x44 | 0x64 => 1,
        0x48 | 0x68 => 2,
        0x49 if d3m => 5,
        0x49 => 2,
        0x46 | 0x47 => 3,
        0x41 | 0x42 | 0x43 | 0x62 => 4,
        _ => return None,
    })
}

/// `layer`: drawing into the weather layer (premultiplied: see LAYER_VS).
fn set_blend(class: usize, layer: bool) {
    unsafe {
        let (s, d, eq) = match class {
            0 => (GL_ONE, GL_ZERO, GL_FUNC_ADD),
            1 => (GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_FUNC_ADD),
            3 => (GL_ZERO, GL_ONE_MINUS_SRC_ALPHA, GL_FUNC_ADD),
            4 => (GL_SRC_ALPHA, GL_ONE, GL_FUNC_REVERSE_SUBTRACT),
            5 => (GL_DST_COLOR, GL_SRC_ALPHA, GL_FUNC_ADD),
            _ => (GL_SRC_ALPHA, GL_ONE, GL_FUNC_ADD),
        };
        if class == 0 {
            glDisable(GL_BLEND);
        } else {
            glEnable(GL_BLEND);
        }
        glBlendEquation(eq);
        if layer {
            let (sa, da) = if class == 1 { (GL_ONE, GL_ONE_MINUS_SRC_ALPHA) } else { (GL_ZERO, GL_ONE) };
            glBlendFuncSeparate(s, d, sa, da);
        } else {
            glBlendFunc(s, d);
        }
    }
}

/// One draw's uniforms: model-view, uv offset, depth fix (VS zfix), tf, and sw's y z w.
#[derive(Clone, Copy, PartialEq)]
struct Uniforms {
    mv: [f32; 16],
    uv: [f32; 2],
    zfix: [f32; 4],
    tf: [f32; 4],
    sw: [f32; 3],
}

/// What the last frame did.
#[derive(Default, Clone, Copy)]
pub struct FxStats {
    pub elems: usize,
    pub drawn: usize,
    pub draws: usize,
    /// Batched sprite draws (each several sprite elements).
    pub batches: usize,
    /// Where a frame's draw time goes (us): the sort, mesh elements, sprite elements (batched: their vertices), the
    /// batch flushes, the rest (particles, skips); and the mesh element count.
    pub split: [u64; 5],
    pub meshes: usize,
    /// Elements hidden last frame not updated this frame (HIDDEN_EVERY).
    pub hidden_skipped: usize,
    /// Shown elements beyond FAR_UPDATE not updated this frame (FAR_EVERY).
    pub far_skipped: usize,
    pub particles: usize,
    pub update_us: u64,
    pub draw_us: u64,
    pub tex_bytes: usize,
    /// Elements to draw of the kinds not drawn here yet: morphs, distortion (all its kinds), rings, flares, others.
    pub skipped: [usize; 5],
    /// Elements left out as invisible: alpha 0 under a blend that then changes nothing.
    pub clear: usize,
    /// Elements drawn into the quarter-resolution weather layer.
    pub layered: usize,
    /// Precipitation elements drawn (the Auto weather level adapts only while there are some).
    pub precip: usize,
}

impl FxStats {
    /// The draw counts zeroed (a frame's first pass).
    fn reset_draw(&mut self) {
        (self.drawn, self.draws, self.particles, self.skipped, self.clear, self.layered, self.precip, self.draw_us) =
            (0, 0, 0, [0; 5], 0, 0, 0, 0);
        self.batches = 0;
        self.split = [0; 5];
        self.meshes = 0;
    }
}

pub struct EffectsGl {
    /// Frames updated, for HIDDEN_EVERY's stagger.
    frame: usize,
    /// By variant (0..4).
    progs: Vec<Prog>,
    white: GLuint,
    meshes: Vec<Option<MeshGl>>,
    textures: HashMap<(usize, usize), GLuint>,
    sprite_vbo: GLuint,
    scratch: Vec<V>,
    /// The sprite batches of a pass, by key (texture, blend class, stage switches; `pass`'s flush draws
    /// them), kept for their buffers.
    batch: Vec<((GLuint, usize, [f32; 3]), Vec<BV>)>,
    el: Vec<u32>,
    outs: Vec<f32>,
    back: Vec<u32>,
    parts: Vec<f32>,
    keys: Vec<[u32; 2]>,
    slots: Vec<u32>,
    /// The quarter-resolution weather layer, made on first use; `layer_failed`: it could not be (logged once).
    layer: Option<Layer>,
    layer_failed: bool,
    /// The layer was drawn this frame (draw_layer), for `draw`.
    layer_ready: bool,
    /// The precipitation's alpha scale (weather density below 1: fewer drops, each stronger).
    pub weather_alpha: f32,
    pub stats: FxStats,
}

impl Drop for EffectsGl {
    fn drop(&mut self) {
        self.clear();
        unsafe {
            glDeleteTextures(1, &self.white);
            glDeleteBuffers(1, &self.sprite_vbo);
        }
    }
}

impl EffectsGl {
    pub fn new() -> Result<Self> {
        let progs = (0..=BATCHED as u32).map(Prog::new).collect::<Result<Vec<_>>>()?;
        let mut white = 0;
        let mut sprite_vbo = 0;
        unsafe {
            glGenTextures(1, &mut white);
            glBindTexture(GL_TEXTURE_2D, white);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            let px = [255u8; 4 * 16];
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, px.as_ptr().cast());
            glGenBuffers(1, &mut sprite_vbo);
        }
        Ok(EffectsGl {
            progs,
            white,
            meshes: Vec::new(),
            textures: HashMap::new(),
            sprite_vbo,
            scratch: Vec::new(),
            batch: Vec::new(),
            el: Vec::new(),
            outs: Vec::new(),
            back: Vec::new(),
            parts: Vec::new(),
            keys: Vec::new(),
            slots: Vec::new(),
            layer: None,
            layer_failed: false,
            layer_ready: false,
            weather_alpha: 1.0,
            frame: 0,
            stats: FxStats::default(),
        })
    }

    /// The generators owning the most elements drawn last frame (the status line: what a heavy frame was made of).
    pub fn drawn_by(&self, fx: &Effects, top: usize) -> Vec<(String, usize)> {
        let mut by: HashMap<[u8; 4], usize> = HashMap::new();
        for (e, c) in fx.elems.iter().enumerate() {
            let Some(c) = c else { continue };
            if self.outs.get(e * OUT_WORDS + 23).is_none_or(|&d| d < 0.5) {
                continue;
            }
            if let Some(x) = fx.insts.get(c.inst).and_then(|x| x.as_ref()) {
                *by.entry(x.name).or_default() += 1;
            }
        }
        let mut v: Vec<(String, usize)> =
            by.into_iter().map(|(n, k)| (String::from_utf8_lossy(&n).into_owned(), k)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.truncate(top);
        v
    }

    /// Frees every mesh and texture (a new Effects at zone-in: the registry's ids start again).
    pub fn clear(&mut self) {
        unsafe {
            for m in self.meshes.drain(..).flatten() {
                glDeleteBuffers(1, &m.vbo);
            }
            for (_, t) in self.textures.drain() {
                glDeleteTextures(1, &t);
            }
        }
        self.el.clear();
        self.outs.clear();
        self.back.clear();
        self.parts.clear();
        self.keys.clear();
        self.stats = FxStats::default();
    }

    fn texture(&mut self, fx: &Effects, t: (usize, usize)) {
        if self.textures.contains_key(&t) {
            return;
        }
        let Some(src) = fx.reg.libs.get(t.0).and_then(|l| l.textures.get(t.1)) else { return };
        let (id, bytes) = super::upload_texture(src);
        self.stats.tex_bytes += bytes;
        self.textures.insert(t, id);
    }

    fn upload_mesh(&mut self, fx: &Effects, id: u32) {
        let (lib, node) = fx.reg.meshes[id as usize];
        let Some(m) = fx.reg.libs[lib].meshes.get(&node) else { return };
        if self.meshes.len() <= id as usize {
            self.meshes.resize_with(id as usize + 1, || None);
        }
        if m.verts.is_empty() {
            return;
        }
        let verts: Vec<V> =
            m.verts.iter().map(|v| V { pos: v.pos, normal: v.normal, rgba: v.rgba, uv: v.uv }).collect();
        let vbo = super::buffer(GL_ARRAY_BUFFER, as_bytes(&verts));
        let groups: Vec<_> =
            m.groups.iter().map(|g| (g.texture, g.range.start as i32, (g.range.end - g.range.start) as i32)).collect();
        let mmb = m.mmb;
        for t in groups.iter().filter_map(|g| g.0) {
            self.texture(fx, t);
        }
        self.meshes[id as usize] = Some(MeshGl { vbo, groups, mmb });
    }

    /// The frame's uploads and element writes, the CPU update of every element, and its readback to `fx`.
    pub fn update(&mut self, fx: &mut Effects, f: &Frame) {
        let t0 = Instant::now();
        let reg = &mut fx.reg;
        if reg.keys_dirty || self.keys.is_empty() {
            self.keys = fxupdate::key_pairs(&reg.key_desc, &reg.key_data);
            reg.keys_dirty = false;
        }
        (reg.ops_dirty, reg.paths_dirty, reg.morphs_dirty) = (false, false, false);
        if reg.sprites_dirty {
            let bytes = as_bytes(&reg.sprite_verts);
            unsafe {
                glBindBuffer(GL_ARRAY_BUFFER, self.sprite_vbo);
                glBufferData(GL_ARRAY_BUFFER, bytes.len().max(4) as _, bytes.as_ptr().cast(), GL_STATIC_DRAW);
            }
            reg.sprites_dirty = false;
        }
        fx.trails_dirty = false;
        for id in std::mem::take(&mut fx.reg.new_meshes) {
            self.upload_mesh(fx, id);
        }
        for id in std::mem::take(&mut fx.reg.new_sprites) {
            let r = fx.reg.sprites[id as usize];
            if let Some(t) = fx.reg.libs[r.0].sprites.get(&r.1).and_then(|s| s.texture) {
                self.texture(fx, t);
            }
        }
        fx.reg.new_morphs.clear();
        let n = fx.elems.len();
        self.el.resize(n * w::WORDS, 0);
        self.outs.resize(n * OUT_WORDS, 0.0);
        self.back.resize(n * BACK_WORDS, 0);
        // Elements written whole this frame (new ones) update now, hidden or not.
        let mut fresh = std::collections::HashSet::new();
        for wr in std::mem::take(&mut fx.writes) {
            match wr {
                Write::Full(e, x) => {
                    fresh.insert(e as usize);
                    let b = e as usize * w::WORDS;
                    if b + w::WORDS <= self.el.len() {
                        self.el[b..b + w::WORDS].copy_from_slice(&x.0);
                    }
                }
                Write::Word(e, off, v) => {
                    if let Some(x) = self.el.get_mut(e as usize * w::WORDS + off) {
                        *x = v;
                    }
                }
                Write::Parts(first, recs) => {
                    let b = first as usize * PART_WORDS;
                    let need = b + recs.len() * PART_WORDS;
                    if self.parts.len() < need {
                        self.parts.resize(need, 0.0);
                    }
                    for (k, r) in recs.iter().enumerate() {
                        self.parts[b + k * PART_WORDS..b + (k + 1) * PART_WORDS].copy_from_slice(r);
                    }
                }
                Write::LightOff(_) => {}
            }
        }
        self.slots.clear();
        self.slots.extend(fx.slots.iter().flatten().copied());
        let tb = Tables { ops: &fx.reg.ops, keys: &self.keys, slots: &self.slots, paths: &fx.reg.path_data };
        let p = fxupdate::params(f, fx.weather_density, None);
        // An element hidden last frame (out word 23: past its distance, off screen, faded) updates one frame in
        // HIDDEN_EVERY with that many frames' time (Ru'Hmet: ~590 elements, 20-90 shown, 4.7 ms a frame on the
        // console, run 073). Its back record stays as it was, but its flash (which adds up each frame) is cleared.
        let every = HIDDEN_EVERY as f32;
        let slow = Frame { dt: f.dt * every, seconds: f.seconds * every, ..*f };
        let p_slow = fxupdate::params(&slow, fx.weather_density, None);
        // A shown element far off (the Sea Serpent Grotto: ~550 glows in view, 6 ms a frame on the console, run 076)
        // updates every FAR_EVERY frames with that many frames' time; drawn as last updated between.
        let far = Frame { dt: f.dt * FAR_EVERY as f32, seconds: f.seconds * FAR_EVERY as f32, ..*f };
        let p_far = fxupdate::params(&far, fx.weather_density, None);
        self.frame = self.frame.wrapping_add(1);
        let (mut skipped, mut far_skipped) = (0, 0);
        for i in 0..n {
            let mut p = &p;
            let o = i * OUT_WORDS;
            let shown = self.outs[o + 23] >= 0.5;
            if !shown && !fresh.contains(&i) {
                if self.frame.wrapping_add(i) % HIDDEN_EVERY != 0 {
                    self.back[i * BACK_WORDS + crate::fx::elem::back::FLASH] = 0;
                    skipped += 1;
                    continue;
                }
                p = &p_slow;
            } else if shown && -self.outs[o + 14] > FAR_UPDATE && !fresh.contains(&i) {
                if self.frame.wrapping_add(i) % FAR_EVERY != 0 {
                    self.back[i * BACK_WORDS + crate::fx::elem::back::FLASH] = 0;
                    far_skipped += 1;
                    continue;
                }
                p = &p_far;
            }
            fxupdate::update(
                &mut self.el[i * w::WORDS..(i + 1) * w::WORDS],
                &mut self.outs[i * OUT_WORDS..(i + 1) * OUT_WORDS],
                &mut self.back[i * BACK_WORDS..(i + 1) * BACK_WORDS],
                &p,
                &tb,
            );
        }
        fx.take_back(&self.back);
        self.stats.elems = n;
        self.stats.hidden_skipped = skipped;
        self.stats.far_skipped = far_skipped;
        self.stats.update_us = t0.elapsed().as_micros() as u64;
    }

    /// Variant `v`'s program in use (switched only when it changes) with the draw's uniforms.
    /// Program `v` with `u`; `last` holds each program's uniforms as last set (a program keeps its own), so a draw
    /// with the same ones sets none (vitaGL's uniform calls, a few per draw, added up on the console).
    fn prep(&self, v: usize, cur: &mut usize, u: &Uniforms, last: &mut [Option<Uniforms>; BATCHED + 1]) {
        let p = &self.progs[v];
        unsafe {
            if *cur != v {
                glUseProgram(p.prog);
                *cur = v;
            }
            if last[v].as_ref() == Some(u) {
                return;
            }
            last[v] = Some(*u);
            glUniformMatrix4fv(p.u_mv, 1, GL_FALSE, u.mv.as_ptr());
            glUniform2f(p.u_uv, u.uv[0], u.uv[1]);
            if v != BATCHED {
                glUniform4f(p.u_zfix, u.zfix[0], u.zfix[1], u.zfix[2], u.zfix[3]);
                glUniform4f(p.u_tf, u.tf[0], u.tf[1], u.tf[2], u.tf[3]);
            }
            glUniform4f(p.u_sw, 0.0, u.sw[0], u.sw[1], u.sw[2]);
        }
    }

    /// A rain's mist (emulator run 101, Jugner: hiding `rai2` cleared the grey haze, `~1ra` are the drops): kept at
    /// its own strength when a lower weather density strengthens the drops.
    fn mist(&self, fx: &Effects, inst: usize) -> bool {
        fx.insts.get(inst).and_then(|x| x.as_ref()).is_some_and(|x| MIST.contains(&x.name))
    }

    /// The weather layer, made if not yet; false when it can't be.
    fn ensure_layer(&mut self) -> bool {
        if self.layer.is_none() && !self.layer_failed {
            match Layer::new() {
                Ok(l) => {
                    log::info!("weather layer: {LW} x {LH} target made");
                    self.layer = Some(l);
                }
                Err(e) => {
                    log::warn!("weather layer not made, drawing the weather at full size: {e:#}");
                    self.layer_failed = true;
                }
            }
        }
        self.layer.is_some()
    }

    /// The weather's precipitation into the quarter-resolution layer, BEFORE the frame starts (render::begin_frame):
    /// the layer needs nothing of the scene, and drawing it here keeps the frame's own scene in one piece (run 063:
    /// switching to the layer after the scenery and back cost 8-10 ms of CPU waiting in Valkurm). Then `draw` with
    /// `lowres` leaves those elements out and lays the layer over the rest. False if the layer can't be made.
    pub fn draw_layer(&mut self, fx: &Effects, proj: &Mat4, fog_color: [f32; 3], fog: [f32; 2]) -> bool {
        self.stats.reset_draw();
        if !self.ensure_layer() {
            return false;
        }
        let Some(l) = self.layer.as_ref() else { return false };
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, l.fbo);
            glViewport(0, 0, LW, LH);
            glClearColor(0.0, 0.0, 0.0, 0.0);
            glClear(GL_COLOR_BUFFER_BIT);
            glDisable(GL_DEPTH_TEST);
        }
        self.pass(fx, proj, fog_color, fog, true, true);
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glViewport(0, 0, W, H);
            glEnable(GL_DEPTH_TEST);
        }
        self.layer_ready = true;
        true
    }

    /// The drawn elements back to front, after the scenery and characters (depth tested, no culling). `lowres`: the
    /// weather's precipitation was drawn by `draw_layer` this frame: left out here, the layer laid over the rest.
    pub fn draw(&mut self, fx: &Effects, proj: &Mat4, fog_color: [f32; 3], fog: [f32; 2], lowres: bool) {
        let lowres = lowres && std::mem::take(&mut self.layer_ready);
        if !lowres {
            self.stats.reset_draw();
        }
        self.pass(fx, proj, fog_color, fog, false, lowres);
        if lowres && let Some(l) = self.layer.as_ref() {
            let t0 = Instant::now();
            // The layer laid over the frame (premultiplied).
            unsafe {
                glEnable(GL_BLEND);
                glBlendEquation(GL_FUNC_ADD);
                glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
                glDepthMask(GL_FALSE);
                glDisable(GL_DEPTH_TEST);
                glUseProgram(l.prog);
                glBindTexture(GL_TEXTURE_2D, l.tex);
                glBindBuffer(GL_ARRAY_BUFFER, l.vbo);
                glDisableVertexAttribArray(1);
                glDisableVertexAttribArray(2);
                glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 8, std::ptr::null());
                glDrawArrays(GL_TRIANGLES, 0, 6);
                glEnableVertexAttribArray(1);
                glEnableVertexAttribArray(2);
                glEnable(GL_DEPTH_TEST);
                glDepthMask(GL_TRUE);
                glDisable(GL_BLEND);
            }
            self.stats.draws += 1;
            self.stats.draw_us += t0.elapsed().as_micros() as u64;
        }
    }

    /// One pass over the drawn elements. `in_layer`: drawing into the layer (only precipitation, premultiplied
    /// blends); `lowres`: the precipitation goes to the layer (left out of the frame's pass).
    fn pass(&mut self, fx: &Effects, proj: &Mat4, fog_color: [f32; 3], fog: [f32; 2], in_layer: bool, lowres: bool) {
        let t0 = Instant::now();
        let mut layered = 0;
        let mut precips = 0;
        let (mut drawn, mut draws, mut particles) = (0, 0, 0);
        let mut skipped = [0usize; 5];
        let mut clear = 0;
        // Alpha, additive and subtractive blends scale the source by its alpha, and every stage's alpha is a product
        // with tf's: tf alpha 0 draws nothing.
        let invisible = |class: usize, tf: &[f32; 4]| tf[3] <= 0.0 && matches!(class, 1 | 2 | 4);
        // The projection's near / far, for the depth bias's moved planes (GL: z row = -(f+n)/(f-n), -2fn/(f-n)).
        let (za, zb) = (proj.z_axis.z, proj.w_axis.z);
        let (near, far) = (zb / (za - 1.0), zb / (za + 1.0));
        let pc = proj.to_cols_array();
        unsafe {
            for p in &self.progs {
                glUseProgram(p.prog);
                glUniformMatrix4fv(p.u_proj, 1, GL_FALSE, pc.as_ptr());
                glUniform2f(p.u_fog_range, fog[0], fog[1].max(fog[0] + 1.0));
                glUniform3f(p.u_fog_color, fog_color[0], fog_color[1], fog_color[2]);
            }
            if in_layer {
                glDisable(GL_DEPTH_TEST);
            } else {
                glEnable(GL_DEPTH_TEST);
            }
            glDepthFunc(GL_LEQUAL);
            glDisable(GL_CULL_FACE);
            glEnableVertexAttribArray(0);
            glEnableVertexAttribArray(1);
            glEnableVertexAttribArray(2);
            glDisableVertexAttribArray(3);
        }
        let attribs = || unsafe {
            let st = std::mem::size_of::<V>() as GLsizei;
            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, std::ptr::null());
            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, 24 as *const _);
            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, 28 as *const _);
        };
        // Unknown modes keep the previous element's blend (additive before the first).
        let mut class = 2usize;
        let mut set_class = usize::MAX;
        let mut zwrite: Option<bool> = None;
        let mut cur = usize::MAX;
        let mut last_u: [Option<Uniforms>; BATCHED + 1] = [None; BATCHED + 1];
        // Sprite elements in a row with the same texture, blend and stage switches go out as ONE draw
        // (BATCHED): the Sea Serpent Grotto's glows are ~550 sprite elements a frame on a few sprites (console run
        // 075: effects draw 10.6 ms, a draw each). Anything else drawn flushes the batches first, so the order holds.
        // While every pending sprite adds or subtracts (blend classes 2 / 4, no depth write: the result does not
        // depend on their order), one batch is kept per key, since such runs interleave sprites (grotto: kik? on
        // sprite 0, kic? on 1, in turns of five); any other blend keeps a single batch of consecutive elements.
        let mut pool = std::mem::take(&mut self.batch);
        let mut npend = 0usize;
        let mut batches = 0;
        let commutes = |class: usize| matches!(class, 2 | 4);
        let mut split = [0u64; 5];
        let mut meshes = 0usize;
        macro_rules! flush {
            () => {
                let tf0 = (npend > 0).then(Instant::now);
                for (key, verts) in pool.iter_mut().take(npend) {
                    let (t, bclass, sw) = *key;
                    if bclass != set_class {
                        set_blend(bclass, in_layer);
                        set_class = bclass;
                    }
                    if zwrite != Some(false) {
                        unsafe { glDepthMask(GL_FALSE) };
                        zwrite = Some(false);
                    }
                    let u =
                        Uniforms { mv: Mat4::IDENTITY.to_cols_array(), uv: [0.0; 2], zfix: [0.0; 4], tf: [1.0; 4], sw };
                    self.prep(BATCHED, &mut cur, &u, &mut last_u);
                    // Client-side arrays: vitaGL copies them into its per-frame scratch pool at the draw (a bump
                    // allocation). A glBufferData a batch made it allocate and retire a buffer each time (console
                    // run 088: ~25 us a flush, 119 flushes on the pirate ferry).
                    let base = verts.as_ptr().cast::<u8>();
                    let st = std::mem::size_of::<BV>() as GLsizei;
                    unsafe {
                        glBindTexture(GL_TEXTURE_2D, t);
                        glBindBuffer(GL_ARRAY_BUFFER, 0);
                        glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                        glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(12).cast());
                        glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(16).cast());
                        glVertexAttribPointer(3, 4, GL_FLOAT, GL_FALSE, st, base.add(24).cast());
                        glVertexAttribPointer(4, 4, GL_FLOAT, GL_FALSE, st, base.add(40).cast());
                        glEnableVertexAttribArray(3);
                        glEnableVertexAttribArray(4);
                        glDrawArrays(GL_TRIANGLES, 0, verts.len() as i32);
                        glDisableVertexAttribArray(3);
                        glDisableVertexAttribArray(4);
                    }
                    draws += 1;
                    batches += 1;
                    verts.clear();
                }
                npend = 0;
                if let Some(t) = tf0 {
                    split[3] += t.elapsed().as_micros() as u64;
                }
            };
        }
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        // Only what this frame's update shows (out word 23), before the sort: same order as sorting all.
        let outs = &self.outs;
        let t_sort = Instant::now();
        let items = fx.draw_items_keyed_if(|e| outs.get(e as usize * OUT_WORDS + 23).is_some_and(|&v| v >= 0.5));
        // The sort alone; the pass's GL setup before it goes to "other".
        split[0] = t_sort.elapsed().as_micros() as u64;
        split[4] = (t_sort - t0).as_micros() as u64;
        let mut t_el = Instant::now();
        {
            // The time since the last element's start goes to that element's kind (1 mesh, 2 sprite, 4 other),
            // less the flushes it made (counted apart).
            let mut last_kind = 4usize;
            let mut flush_mark = 0u64;
            for &(_, e) in &items {
                let now = Instant::now();
                split[last_kind] += ((now - t_el).as_micros() as u64).saturating_sub(split[3] - flush_mark);
                (t_el, flush_mark, last_kind) = (now, split[3], 4);
                if e & TRAIL_ITEM != 0 || e as usize >= n {
                    continue;
                }
                let Some(c) = fx.elems[e as usize].as_ref() else { continue };
                // The weather's precipitation (retail's roofed test: flags 4 / 0x4000000, rain, snow, dust), not its sky
                // (flag 0x400000, sky ordering: clouds, sun, moon, stars, flares), which needs the scene's depth.
                let fl = self.el[e as usize * w::WORDS + w::FLAGS];
                let precip = fl & 0x400_0004 != 0
                    && fl & 0x40_0000 == 0
                    && matches!(
                        fx.insts.get(c.inst).and_then(|x| x.as_ref()).map(|x| x.owner),
                        Some(Owner::Weather(_))
                    );
                if (lowres || in_layer) && precip != in_layer {
                    continue;
                }
                let o = e as usize * OUT_WORDS;
                if self.outs[o + 23] < 0.5 {
                    continue;
                }
                precips += precip as usize;
                let eb = e as usize * w::WORDS;
                let flags = self.el[eb + w::FLAGS];
                let mode = self.el[eb + w::BLEND] & 0xff;
                let out = &self.outs[o..o + OUT_WORDS];
                let mut tf = [out[16], out[17], out[18], out[19]];
                if precip && self.weather_alpha != 1.0 && !self.mist(fx, c.inst) {
                    tf[3] = (tf[3] * self.weather_alpha).min(1.0);
                }
                let vonly = if flags & 0x1000_0000 != 0 { 1.0 } else { 0.0 };
                let fog_on = |variant: u32| -> f32 {
                    if variant >= 4 || flags & 0x200_0000 != 0 {
                        0.0
                    } else if mode == 0x48 {
                        2.0
                    } else {
                        1.0
                    }
                };
                let z = flags & 0x1000 != 0;
                let pbias = out[24];
                let mut zfix = [0.0, 0.0, 0.0, if flags & 0x800_0000 != 0 { OVERLAY_NUDGE } else { 0.0 }];
                if pbias != 0.0 && near - pbias > 1e-4 {
                    let (n2, f2) = (near - pbias, far - pbias);
                    zfix[..3].copy_from_slice(&[1.0, -(f2 + n2) / (f2 - n2), -2.0 * f2 * n2 / (f2 - n2)]);
                }
                let mut u = Uniforms { mv: [0.0; 16], uv: [out[20], out[21]], zfix, tf, sw: [vonly, mode as f32, 0.0] };
                u.mv.copy_from_slice(&out[..16]);
                let batchable = c.parts.is_none() && matches!(c.draw, Draw::Sprite(id) if !fx.reg.sprite_is_flare(id));
                if !batchable {
                    flush!();
                }
                last_kind = match c.draw {
                    Draw::Mesh(_) => 1,
                    Draw::Sprite(_) if batchable => 2,
                    _ => 4,
                };
                match c.draw {
                    Draw::Mesh(id) => {
                        meshes += 1;
                        let Some(Some(m)) = self.meshes.get(id as usize) else { continue };
                        class = blend_class(mode, !m.mmb).unwrap_or(class);
                        if invisible(class, &tf) {
                            clear += 1;
                            continue;
                        }
                        if class != set_class {
                            set_blend(class, in_layer);
                            set_class = class;
                        }
                        if zwrite != Some(z) {
                            unsafe { glDepthMask(if z { GL_TRUE } else { GL_FALSE }) };
                            zwrite = Some(z);
                        }
                        unsafe {
                            glBindBuffer(GL_ARRAY_BUFFER, m.vbo);
                            attribs();
                        }
                        for &(tex, first, count) in &m.groups {
                            let variant = if m.mmb { 2 } else { 0 } + tex.is_none() as u32;
                            if variant <= 1 && mode == 0x44 && tf[3] > 126.0 / 255.0 {
                                tf[3] = 1.0;
                            }
                            u.tf = tf;
                            u.sw[2] = fog_on(variant);
                            let t = tex.and_then(|t| self.textures.get(&t).copied()).unwrap_or(self.white);
                            self.prep(variant as usize, &mut cur, &u, &mut last_u);
                            unsafe {
                                glBindTexture(GL_TEXTURE_2D, t);
                                glDrawArrays(GL_TRIANGLES, first, count);
                            }
                            draws += 1;
                        }
                        drawn += 1;
                        layered += in_layer as usize;
                    }
                    Draw::Sprite(id) if !fx.reg.sprite_is_flare(id) => {
                        let r = fx.reg.sprites[id as usize];
                        let tex = fx.reg.libs[r.0].sprites.get(&r.1).and_then(|s| s.texture);
                        let t = tex.and_then(|t| self.textures.get(&t).copied()).unwrap_or(self.white);
                        let fi = self.el[eb + w::SFRAMES] as usize + out[22] as usize;
                        let Some(&[first, quads]) = fx.reg.sprite_frame_table.get(fi) else { continue };
                        class = blend_class(mode, false).unwrap_or(class);
                        if invisible(class, &tf) {
                            clear += 1;
                            continue;
                        }
                        // (A batched one's state is set by the flush.)
                        if c.parts.is_some() {
                            if class != set_class {
                                set_blend(class, in_layer);
                                set_class = class;
                            }
                            if zwrite != Some(false) {
                                unsafe { glDepthMask(GL_FALSE) };
                                zwrite = Some(false);
                            }
                            unsafe { glBindTexture(GL_TEXTURE_2D, t) };
                        }
                        match c.parts {
                            None => {
                                let key = (t, class, u.sw);
                                // The pending batch to add to: the one with this key when everything pending (and
                                // this) commutes, else the last if it has this key; otherwise a new one (after a
                                // flush unless all commute).
                                let all_commute = commutes(class) && pool[..npend].iter().all(|b| commutes(b.0.1));
                                let found = if all_commute {
                                    pool[..npend].iter().position(|b| b.0 == key)
                                } else {
                                    npend.checked_sub(1).filter(|&l| pool[l].0 == key)
                                };
                                let slot = match found {
                                    Some(i) => i,
                                    None => {
                                        if !all_commute {
                                            flush!();
                                        }
                                        if npend == pool.len() {
                                            pool.push((key, Vec::new()));
                                        }
                                        pool[npend].0 = key;
                                        npend += 1;
                                        npend - 1
                                    }
                                };
                                let batch = &mut pool[slot].1;
                                let mv = Mat4::from_cols_slice(&out[..16]);
                                let at = first as usize;
                                for sv in fx.reg.sprite_verts.get(at..at + 6 * quads as usize).unwrap_or(&[]) {
                                    let p = mv.transform_point3(Vec3::new(
                                        f32::from_bits(sv[0]),
                                        f32::from_bits(sv[1]),
                                        f32::from_bits(sv[2]),
                                    ));
                                    batch.push(BV {
                                        pos: p.to_array(),
                                        rgba: sv[6].to_le_bytes(),
                                        uv: [f32::from_bits(sv[7]) + u.uv[0], f32::from_bits(sv[8]) + u.uv[1]],
                                        tf: u.tf,
                                        zfix: u.zfix,
                                    });
                                }
                                drawn += 1;
                                layered += in_layer as usize;
                                continue;
                            }
                            Some(_) => {
                                // CMoVuAnmElem: the frame's first quad at every particle (effects.wgsl vs_sprite).
                                let shown = out[25] as usize;
                                if shown == 0 || quads == 0 {
                                    continue;
                                }
                                let quad: Vec<V> = (0..6)
                                    .filter_map(|k| fx.reg.sprite_verts.get(first as usize + k))
                                    .map(|s| V {
                                        pos: [f32::from_bits(s[0]), f32::from_bits(s[1]), f32::from_bits(s[2])],
                                        normal: [0.0; 3],
                                        rgba: s[6].to_le_bytes(),
                                        uv: [f32::from_bits(s[7]), f32::from_bits(s[8])],
                                    })
                                    .collect();
                                if quad.len() < 6 {
                                    continue;
                                }
                                let mv = Mat4::from_cols_slice(&out[..16]);
                                let r = Mat3::from_mat4(mv);
                                let tr = mv.w_axis.truncate();
                                let (tp, d) = (out[26], out[27]);
                                let tt = 0.5 * tp * tp;
                                let g = Vec3::new(out[28], out[29], out[30]);
                                let m1 = Mat3::from_cols(
                                    Vec3::new(out[32], out[33], out[34]),
                                    Vec3::new(out[36], out[37], out[38]),
                                    Vec3::new(out[40], out[41], out[42]),
                                );
                                let base = self.el[eb + w::PART_BASE] as usize;
                                self.scratch.clear();
                                for pi in 0..shown {
                                    let pb = (base + pi) * PART_WORDS;
                                    let Some(pr) = self.parts.get(pb..pb + PART_WORDS) else { break };
                                    let p0 = Vec3::new(pr[0], pr[1], pr[2]);
                                    let dir = Vec3::new(pr[3], pr[4], pr[5]);
                                    let vel = Vec3::new(pr[6], pr[7], pr[8]);
                                    let pp = p0 + vel * tp + g * tt + dir * (tt * d);
                                    let at = m1 * pp + tr;
                                    for q in &quad {
                                        let vp = r * Vec3::from(q.pos) + at;
                                        self.scratch.push(V { pos: vp.to_array(), ..*q });
                                    }
                                }
                                particles += self.scratch.len() / 6;
                                u.mv = Mat4::IDENTITY.to_cols_array();
                                self.prep(4, &mut cur, &u, &mut last_u);
                                // Client-side arrays, as the batches.
                                let base = self.scratch.as_ptr().cast::<u8>();
                                let st = std::mem::size_of::<V>() as GLsizei;
                                unsafe {
                                    glBindBuffer(GL_ARRAY_BUFFER, 0);
                                    glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                                    glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                                    glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                                    glDrawArrays(GL_TRIANGLES, 0, self.scratch.len() as i32);
                                }
                            }
                        }
                        draws += 1;
                        drawn += 1;
                        layered += in_layer as usize;
                    }
                    Draw::Morph(_) => skipped[0] += 1,
                    Draw::Dist | Draw::DistModel(_) | Draw::DistMorph(_) | Draw::VuDist(..) => skipped[1] += 1,
                    Draw::Ring => skipped[2] += 1,
                    Draw::Sprite(_) => skipped[3] += 1,
                    _ => skipped[4] += 1,
                }
            }
            split[last_kind] += (t_el.elapsed().as_micros() as u64).saturating_sub(split[3] - flush_mark);
        }
        flush!();
        let _ = npend; // the last flush!() resets it for nobody
        self.batch = pool;
        let _ = cur;
        unsafe {
            glBlendEquation(GL_FUNC_ADD);
            glDepthMask(GL_TRUE);
            glDisable(GL_BLEND);
        }
        if in_layer {
            unsafe { glEnable(GL_DEPTH_TEST) };
        }
        let st = &mut self.stats;
        st.drawn += drawn;
        st.draws += draws;
        st.batches += batches;
        st.meshes += meshes;
        for (a, b) in st.split.iter_mut().zip(split) {
            *a += b;
        }
        st.particles += particles;
        st.clear += clear;
        st.layered += layered;
        st.precip += precips;
        for (a, b) in st.skipped.iter_mut().zip(skipped) {
            *a += b;
        }
        st.draw_us += t0.elapsed().as_micros() as u64;
    }
}
