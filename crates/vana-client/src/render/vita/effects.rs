//! Effect elements on the Vita: the desktop's render/effects.rs without compute. Each frame the element update runs
//! on the CPU (fxupdate.rs, the port of effects.wgsl `update`), its readback goes straight to the effect manager,
//! then the drawn elements go back to front with their blend mode and the desktop's colour stages (effects.wgsl
//! `fs` variants 0..4).
//!
//! Drawn: D3m / MMB meshes, D3a sprites and batched particles (CMoVuAnmElem), ground projections, CMoDist. Not yet:
//! morphs (D3b), rings, the other distortions (DistModel / DistMorph / VuDist / DistRing), lens flares, damage numbers, after-images, the specular stage,
//! lit meshes (op-1 flag 16), the glows' soft edge and the projection depth bias.

use super::fxupdate::{self, Tables};
use super::gl::*;
use super::{H, W, as_bytes, compile, link, uniform};
use crate::fx::elem::{BACK_WORDS, OUT_WORDS, PART_WORDS, w};
use crate::fx::{Draw, Effects, Frame, Owner, TRAIL_ITEM, Write};
use anyhow::Result;
use glam::{Mat3, Mat4, Vec3};
use std::collections::HashMap;
use std::time::{Duration, Instant};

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
// BRANCH-FREE (build 199): the choices that depend on the blend mode, the vertex-alpha flag and the fog are made on
// the CPU per draw (EffectsGl::prep: sw, fogk) and the shader only blends between them; the Vita's GPU ran the
// uniform branches per pixel (console run 154, Valkurm's sea `uma1`..`uma4`: four layers over most of the screen
// 26-28 ms a frame, 17.2 with a stripped-down shader = the sea hidden). `sw`: y = vertex-alpha only (flag
// 0x10000000), z = V 0: white (mode 0x49), V 1: the alpha scale (2 for mode 0x44, else 4), V 4 / 5: alpha = tf's
// (mode 0x40). `fogk`: x = fog on, y = the fog colour's scale (0: black fog, additive). The same results as the
// branches they replace for those 0 / 1 factors (lerp by exactly 0 or 1). V 2's order is a program of its own
// (ORDER1: mode 0x64 or vertex-alpha only, texture x vertex colour first; build 205: blending the two orders per
// pixel cost Valkurm's sea ~2.7 ms of its ~10, console run 163); its fog is the rest of that sea's cost (~3 ms).
const FS: &str = r#"
uniform sampler2D tex;
uniform float4 tf;
uniform float4 sw;
uniform float2 fogk;
uniform float3 fogColor;

float4 main(float4 vColor : COLOR, float2 vTex : TEXCOORD0, float vFog : TEXCOORD1
#if V == 5
            , float4 vTf : TEXCOORD2
#endif
            )
{
    float4 dd = vColor;
#if V == 5
    float4 f = vTf;
#else
    float4 f = tf;
#endif
    float3 rgb;
    float a;
#if V == 0
    float4 t = tex2D(tex, vTex);
    rgb = lerp(saturate(saturate(2.0f * dd.rgb * t.rgb) * 2.0f * f.rgb), float3(1.0f, 1.0f, 1.0f), sw.z);
    a = saturate(lerp(saturate(dd.a * t.a), dd.a, sw.y) * 4.0f * f.a);
#elif V == 1
    rgb = saturate(2.0f * dd.rgb * f.rgb);
    a = saturate(sw.z * dd.a * f.a);
#elif V == 2 && defined(ORDER1)
    float4 t = tex2D(tex, vTex);
    rgb = saturate(saturate(t.rgb * dd.rgb) * f.rgb * 4.0f);
    a = saturate(f.a * dd.a * 4.0f);
#elif V == 2
    float4 t = tex2D(tex, vTex);
    rgb = saturate(saturate(t.rgb * f.rgb) * dd.rgb * 4.0f);
    a = saturate(saturate(t.a * f.a) * dd.a * 4.0f);
#elif V == 3
    rgb = saturate(2.0f * dd.rgb * f.rgb);
    a = saturate(4.0f * dd.a * f.a);
#elif V == 9
    float4 t = tex2D(tex, vTex);
    rgb = saturate(2.0f * dd.rgb * t.rgb);
    a = saturate(dd.a * (128.0f / 255.0f) * 4.0f);
#elif V == 15
    float4 t = tex2D(tex, vTex);
    rgb = saturate(2.0f * dd.rgb * t.rgb);
    a = saturate(saturate(dd.a * t.a) * f.a * 2.0f);
#elif V == 13
    float4 t = tex2D(tex, vTex);
    rgb = saturate(2.0f * saturate(2.0f * dd.rgb * t.rgb) * f.rgb);
    a = saturate(4.0f * saturate(2.0f * dd.a * t.a) * f.a);
#else
    float4 t = tex2D(tex, vTex);
    float3 s0 = saturate(2.0f * dd.rgb * t.rgb);
    float s0a = lerp(saturate(dd.a * t.a), dd.a, sw.y);
    rgb = saturate(2.0f * s0 * f.rgb);
    a = lerp(saturate(4.0f * s0a * f.a), f.a, sw.z);
#endif
#if V < 4 || V == 13
    rgb = lerp(rgb, fogColor * fogk.y, vFog * fogk.x);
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
    w: i32,
    h: i32,
}

impl Layer {
    /// A `w` x `h` target.
    fn new(w: i32, h: i32) -> Result<Self> {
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
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null());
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
        let l = Layer { fbo, tex, prog, vbo, w, h };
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

/// GROUND PROJECTIONS (D3m + 0x200000, FUN_10040e70 / FUN_10182700): each one's mesh is drawn top-down into an
/// image of its own (the desktop's 256 x 256; ours GP_SIZE), then painted onto the collision's decal faces around
/// it. GP_MAX images a frame (the nearest projections first); beyond that a projection is not drawn.
const GP_SIZE: i32 = 128;
const GP_MAX: usize = 8;
/// CMoDist's scene copy: the whole scene once a frame at the first distortion, half size, then halved twice more
/// (MIRROR). Retail and the desktop copy each element's screen box into a 256 x 256 image before it (a scene break
/// each was too much here); that copy's blur IS most of the look (the Cavernous Maw's purple fringe: its dark edge
/// smeared onto the wall), so each fan samples the level whose texel is nearest its box's extent / 256.
const DIST_W: i32 = W / 2;
const DIST_H: i32 = H / 2;
const DIST_LEVELS: usize = 3;
/// A CMoVuDist's scene copies at most; its offset is scaled by n / copies. 1: each copy is a scene break costing
/// ~2.5 ms on the console (run 315, Firaga's 17-18 VuDists: 8 extra copies a frame 26-30 fps, none 54-60, the same
/// look under the fire), so a VuDist draws once on the frame's copy with the whole offset.
const VU_COPIES: u32 = 1;

/// FUN_10063c80 (render/effects.rs vu_dist_count): a CMoVuDist's draws each frame. N under 20 as is; from 20 up on
/// a weather generator N x the weather density x 0.5, truncated.
fn vu_dist_count(n: u32, weather: bool, density: f32) -> u32 {
    if n < 20 || !weather { n } else { (n as f32 * density * 0.5) as u32 }
}

struct GpTarget {
    fbo: GLuint,
    tex: GLuint,
}

impl GpTarget {
    fn new() -> Option<Self> {
        Self::sized(GP_SIZE, GP_SIZE, GL_CLAMP_TO_EDGE)
    }

    fn sized(w: i32, h: i32, wrap: GLint) -> Option<Self> {
        let (mut fbo, mut tex) = (0, 0);
        let status = unsafe {
            glGenTextures(1, &mut tex);
            glBindTexture(GL_TEXTURE_2D, tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, wrap);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, wrap);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA as GLint, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null());
            glGenFramebuffers(1, &mut fbo);
            glBindFramebuffer(GL_FRAMEBUFFER, fbo);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
            let status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            status
        };
        let g = GpTarget { fbo, tex };
        if status != GL_FRAMEBUFFER_COMPLETE {
            log::warn!("effects image {w} x {h}: framebuffer status {status:#x}");
            return None;
        }
        Some(g)
    }
}

impl Drop for GpTarget {
    fn drop(&mut self) {
        unsafe {
            glDeleteFramebuffers(1, &self.fbo);
            glDeleteTextures(1, &self.tex);
        }
    }
}

/// The late layer (MODEL GLOWS) at 1/16 of the screen's pixels (240 x 136) instead of a quarter (script
/// `latelayer quarter|sixteenth`; a test switch: console run 121, the conflux haze in the quarter layer still cost
/// ~21 ms of GPU with six confluxes in view and ~40 with the camera inside one).
/// Default on (user, 2026-12-12: "looks fine"; console run 122, six confluxes: 46.5 -> 30.1 ms, GPU wait 16.7 -> 0.2).
pub static LATE_SIXTEENTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Programs: one a variant (0..=BATCHED), then ORDER1 (variant 2's other order).
const ORDER1: usize = BATCHED + 1;
/// The ground decal's program (effects.wgsl variant 13).
const GROUND: usize = BATCHED + 2;
/// CMoDist's program (effects.wgsl variant 9).
const DIST: usize = BATCHED + 3;
/// Lens flares and their glare (effects.wgsl variant 5: colour 2 x diffuse x texture, alpha diffuse x texture x
/// TFACTOR x 2), drawn in clip space (its projection uniform set to the identity for the draw).
const FLARE: usize = BATCHED + 4;
/// Damage numbers (effects.wgsl variant 10: fs's last branch, no fog), drawn in clip space as the flares.
const DAMV: usize = BATCHED + 5;
const PROGS: usize = BATCHED + 6;
/// A flare's visibility: 3 x 3 sight lines toward points around its light (+- 2/3 of retail's W/32 x H/32 box),
/// one a frame each FLARE_EVERY frames in turn, against the zone's collision (retail counts 8 x 8 sky pixels of
/// the scene's depth there: the Vita can't read its depth back cheaply), at most FLARE_REACH long.
const FLARE_EVERY: u32 = 1;
const FLARE_REACH: f32 = 400.0;
/// MODEL GLOWS (a model's own generators, Owner::Actor: Walk of Echoes' conflux haze `lit0`) go to a second
/// quarter-resolution layer laid on AFTER the characters: in the first one (laid on before them) the conflux's own
/// crystal model covered its haze and showed dark (console run 117 shot 3). A character in front of such a glow gets
/// its tint. The conflux's haze (mesh `ligt`: 9 panels crossing at the middle, 4 copies, additive, ~36 layers a
/// pixel) cost one conflux on screen 47 ms a frame at full size, 25 in the layer (console run 117).

/// The weather generators that are a mist, not drops (see EffectsGl::mist).
const MIST: [[u8; 4]; 1] = [*b"rai2"];

/// The NDC nudge for the overlays on the scenery (flag 0x8000000): ~0.03 units at 40 from the eye, ~0.8 at 200.
const OVERLAY_NUDGE: f32 = 4e-6;

/// A hidden element updates one frame in this many (EffectsGl::update).
const HIDDEN_EVERY: usize = 4;
/// One behind walls (the wall check) one frame in this many: it is updated every frame again as soon as it shows (the
/// grotto: ~400 walled elements, a quarter of them updated a frame before).
const WALLED_EVERY: usize = 8;
/// A shown element farther than FAR_UPDATE from the eye (its view depth, out word 14) updates one frame in FAR_EVERY.
const FAR_UPDATE: f32 = 30.0;
const FAR_EVERY: usize = 2;

/// The effects budget (debug menu "Effects budget"; 0 = none): at most this many shown elements, the nearest, are
/// drawn and updated each frame; those beyond the cut-off distance are left out and update as hidden ones do. In the
/// XI on Anything 3DS client's manner (its weather shares a particle pool thinned when the frame runs short). Sea
/// Serpent Grotto ~550 shown elements, ~15 ms of the console's CPU (runs 084-089).
/// OFF by default: console run 091 (user): with it, the grotto's far torches went out (each torch is two small
/// generators, `tk??` / `ti??`, of 5-6 sprites; ~300 of its 550 elements) and its puddles' water (meshes) was cut:
/// a mesh's view depth is its origin's, often far from what it draws. Meshes are never cut now.
pub static FX_BUDGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The budget's choices, cycled by the menu row (0 = none).
pub const FX_BUDGETS: [usize; 5] = [0, 400, 300, 200, 150];
/// How often the cut-off distance is set again (a cut-off moving every frame would make far elements flicker).
const CUT_EVERY: Duration = Duration::from_secs(1);
/// Threads the per-element update runs on (the debug menu's "Effects update threads", script `fxthreads N`): 3 =
/// the main thread (core 0) and two workers (cores 1, 2; render/vita/fxpool.rs), 1 = the main thread alone. The
/// update was ~5 ms of a 22 ms frame in the Sea Serpent Grotto on the console (run 092), all on core 0.
pub static FX_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(3);
pub const FX_THREAD_CHOICES: [usize; 2] = [3, 1];
/// Elements a thread takes at a time from the update's list.
const CHUNK: usize = 8;

/// The element buffers' starts, shared by the update's threads (each writes only its own elements' words).
struct Bufs(*mut u32, *mut f32, *mut u32);
unsafe impl Sync for Bufs {}

/// Effect shells around the camera drawn into the quarter-resolution layer (the debug menu's "Near effects at
/// quarter resolution", script `nearlayer on|off`). Al'Taieu's pink haze (console run 090: 60 -> 30 fps walking in,
/// swap 36-45 ms) is `flt0` .. `flt6`: meshes that follow the camera, 12-40 units round it, three over the whole
/// screen and two over 60-70% (emulator run 204): five full-screen blends a frame. See EffectsGl::near_shell.
pub static NEAR_LAYER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Damage numbers over their targets (retail's own Config option; Config "Damage numbers", script `damagenumbers`).
pub static DAMAGE_NUMBERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Big glows at quarter resolution (script `test.set("glowlayer", "off")` to compare): a zone effect mesh that adds
/// or blends by alpha, writes no depth and covers much of the screen goes to the layer when nothing solid lies between
/// the eye and its middle (the layer has no scene depth). Windurst's lantern halos `ml11`..`ml14` (console run 098):
/// four nested glows a lantern at night, 32 fps by a tunnel lantern, 60 without them; pure fill. See
/// EffectsGl::pick_glows.
pub static GLOW_LAYER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// With GLOW_LAYER on: let the frame times decide (GlowAuto) instead of always using the layer for glows. Default on:
/// the same glows cost 15 fps in the layer by one Windurst Walls lamp post and saved 15 in its tunnel (console runs
/// 106 / 107), and no rule from the glows' own sizes told the two apart.
pub static GLOW_AUTO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// GLOW_AUTO's trial: frames left out after each switch (the queue drains), frames timed in each mode, the time
/// between trials while glows stay in view, how long without glows starts afresh, and the layer's required lead.
const GLOW_SETTLE: u32 = 6;
const GLOW_WINDOW: u32 = 30;
const GLOW_RECHECK: Duration = Duration::from_secs(12);
/// Build 210: 2 -> 10 s (console run 167, Mhaura pirate ferry: panning lost the lanterns for a few seconds at a
/// time, and each return started a fresh trial).
const GLOW_GONE: Duration = Duration::from_secs(10);
const GLOW_LEAD: f32 = 0.95;
/// Between trials: frames averaged, and the rise over the last trial's figure for the mode in use that starts a new
/// trial at once (no sooner than GLOW_SOON after the last), above GLOW_SLOW ms a frame (console run 109 shot 6: tried
/// outside the Windurst Walls tunnel, both 16.7 ms, then 16 fps on its stairs at full size until the next trial).
const GLOW_AVG: u32 = 30;
const GLOW_RISE: f32 = 1.25;
const GLOW_SOON: Duration = Duration::from_secs(2);
const GLOW_SLOW: f32 = 18.0;
/// A trial's second mode stops early when it is clearly the slower one: its frames (switch frames included) over
/// GLOW_CUT_ALL x the first mode's mean after GLOW_CUT_FRAMES, or its settled ones over GLOW_CUT x after as many.
/// Console run 120 (three confluxes in a row): 38 ms a frame with the layer, 185 at full size, and every recheck
/// spent 36 frames (~6 s) at 5 fps. A clear outcome (loser over GLOW_CLEAR x) doubles the time to the next
/// recheck, up to GLOW_RECHECK_MAX (build 207, console run 164, Mhaura pirate ferry: 19-21 ms with the layer vs
/// 26-31 without was "close" at 1.5, so every 12 s a recheck ran 15-21 slow frames).
const GLOW_CUT_ALL: f32 = 2.0;
const GLOW_CUT: f32 = 1.5;
const GLOW_CLEAR: f32 = 1.2;
/// A trial whose modes both average under this many ms a frame ran at the display's full rate either way.
const GLOW_FULL_RATE: f32 = 17.5;
const GLOW_CUT_FRAMES: u32 = 5;
const GLOW_RECHECK_MAX: Duration = Duration::from_secs(96);

/// GLOW_AUTO's state: whether glows go to the layer now, the trial under way, when the next is due.
#[derive(Default)]
struct GlowAuto {
    layer: bool,
    trial: Option<GlowTrial>,
    next: Option<Instant>,
    gone: Option<Instant>,
    /// The last trial's mean frame ms with the layer and without.
    last: Option<(f32, f32)>,
    /// When the last trial ended; frame times since the last look (their median: single spikes made means "rise",
    /// console run 170, Port Windurst: ten trials in a minute).
    ended: Option<Instant>,
    avg: Vec<f32>,
    /// The time to the next recheck (GLOW_RECHECK, doubled after one-sided outcomes).
    recheck: Option<Duration>,
}

struct GlowTrial {
    /// The mode it started in (timed first), the step (0 first mode, 1 the other), frames in this step, each step's
    /// settled frame times.
    first: bool,
    step: usize,
    frames: u32,
    times: [Vec<f32>; 2],
    /// The second step's frames, switch frames included.
    all: Vec<f32>,
}

/// The middle value (a trial's steps are compared by their median frame: console run 169, Mhaura pirate ferry, single
/// 40-100 ms frames in either mode made means of 3-30 frames say 32-56 ms at full size, which held 25).
fn median(v: &[f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut v = v.to_vec();
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// The wall check (debug menu "Effects behind walls", script `wallcheck on|off`): a zone or sub-area effect on screen
/// whose middle and four points round it (WALL_R across the view) all have the zone's collision between them and the
/// eye is not drawn and updates as a hidden one. Retail draws them (its only switches are generator ops 0x0a, a
/// distance, and 0x15, a view box: PS2 YmGenerater::Idle); the Sea Serpent Grotto runs ~25 torches of ~15 sprites
/// each, a third of its elements from generators over 200 units off through the rock (zone DAT 276).
/// The effects laid on the scenery (flag 0x8000000: Nashmau's covered-path light `ft01` / `fu01`, Port San d'Oria's
/// tunnel walls `ent2`, Zi'Tah's crystal glow `la67`) drawn (default) or left out: debug menu "Scenery overlays",
/// script `overlays on|off`, to compare with retail.
pub static OVERLAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub static WALL_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// The wall check's time a frame: generators are taken in turn until it is spent (a collision ray costs more the
/// longer it is), so a full pass takes as many frames as it needs.
const WALL_BUDGET: std::time::Duration = std::time::Duration::from_micros(700);
/// Nearer than this a generator is never hidden; WALL_R: how far round its middle the other four points are; a ray
/// stopping within WALL_MARGIN of its point counts as reaching it (a torch hangs on its wall).
const WALL_NEAR: f32 = 4.0;
const WALL_R: f32 = 1.5;
const WALL_MARGIN: f32 = 1.5;
/// A generator whose box is wider than this share of its distance from the eye is never hidden.
const WALL_BIG: f32 = 0.1;
/// The wall check prepares its boxes over this many frames (a share of the element slots each).
const WALL_PREP_PARTS: usize = 4;
/// A layer pick's sight outcome is reused while the eye and the element's middle stay within GLOW_SEEN_MOVE of where
/// they were and for GLOW_SEEN_AGE (console run 132, the grotto: the picks' rays took 8.6 ms a frame, re-walked every
/// frame for ~3 glows and the candidates their walls reject).
const GLOW_SEEN_MOVE: f32 = 0.25;
const GLOW_SEEN_AGE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Default)]
struct GlowSeen {
    faces: [u32; 5],
    last: Option<(Vec3, Vec3, Instant, bool)>,
}

/// A generator found in sight is not re-tested while the eye and its middle stay within WALL_CLEAR_MOVE of where they
/// were and for WALL_CLEAR_AGE: a clear line walks every cell to its end (console run 125, Walk of Echoes: 2 rays in
/// 1.8 ms, re-walked every pass); a blocked one ends at its cached face and is cheap.
const WALL_CLEAR_MOVE: f32 = 0.5;
const WALL_CLEAR_AGE: Duration = Duration::from_millis(1000);
/// An element's own reach counts up to this (a bigger one is tested at this size round its middle).
const WALL_SIZE_MAX: f32 = 64.0;

/// The wall check's state for one instance slot.
#[derive(Clone, Copy, Default)]
struct Wall {
    /// The generator in the slot when last seen (a new one starts in sight).
    src: Option<crate::fx::Ref>,
    hidden: bool,
    /// An element of it (or of what it emitted) was on screen last update, and the box round those elements
    /// (world positions as last updated).
    on_screen: bool,
    lo: Vec3,
    hi: Vec3,
    /// The box being gathered over WALL_PREP_PARTS frames (becomes on_screen / lo / hi when complete).
    b_on: bool,
    b_lo: Vec3,
    b_hi: Vec3,
    /// Per test point, the face that blocked its line last time, + 1 (0 none).
    faces: [u32; 9],
    /// Last found in sight: the eye, its middle and when (WALL_CLEAR_*: not re-tested until one moves or it ages).
    clear: Option<(Vec3, Vec3, Instant)>,
}
/// A glow goes to the layer from this size on screen: its reach over its distance (0.25: about a fifth of the screen's
/// height across, and bigger).
const GLOW_MIN: f32 = 0.25;
/// How far in front of a glow's middle a wall may stand and still count as its own (pick_glows).
const GLOW_WALL: f32 = 3.0;
/// FRONT BILLBOARDS: a billboard sprite covering the whole view, nearer than `front_max` (draw_layer: at most
/// GLOW_FRONT, short of our character in third person), with nothing between the eye and its plane along the view's
/// middle and corners, lies in front of everything on screen: to the late layer (1/16), laid on last. Windurst
/// Waters' evening `efc1`..`efc5`: ~20 sprites 90 units across, 0.4 (first person) to 3 (third) ahead of the eye
/// beside it, whose own corners behind the tunnel's walls failed the glow test; ~20 ms of fill a frame at full size
/// for next to nothing seen (console run 146: 36.2 ms, 16.7 with them hidden).
pub const GLOW_FRONT: f32 = 4.0;

/// Generators whose elements are not drawn, for measuring (script `test.set("fxhide", "lt17,ml11")`; "*" hides every
/// effect, "" none). Updates still run.
pub static FX_HIDE: std::sync::Mutex<Vec<[u8; 4]>> = std::sync::Mutex::new(Vec::new());
/// VITA-DEBUG: generators the status window's probe lines describe (script `fxprobe a,b`).
pub static FX_PROBE: std::sync::Mutex<Vec<[u8; 4]>> = std::sync::Mutex::new(Vec::new());
/// VITA-DEBUG: which of FX_HIDE's elements are hidden: 0 all, 1 behind the camera (view z > 0), 2 in front, 3 within
/// 10 units of the eye, 4 beyond 10.
pub static FX_HIDE_SIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// A near shell's reach at most (units): the sky's domes round the camera (clouds, 130-200 x their mesh) need the
/// scene's depth, which the layer doesn't have (the grey veil of emulator runs 096-099).
const NEAR_MAX: f32 = 64.0;

/// Element `i` draws a mesh (never left out by the budget).
fn is_mesh(fx: &Effects, i: usize) -> bool {
    matches!(fx.elems.get(i).and_then(|c| c.as_ref()).map(|c| &c.draw), Some(Draw::Mesh(_)))
}

/// Sky elements (flag 0x400000: clouds, sun, moon, stars) are never left out.
const SKY_FLAG: u32 = 0x400000;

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
    u_fogk: GLint,
}

impl Prog {
    /// Program `index` (0..PROGS): variant `index`, or ORDER1 = variant 2 with its other order.
    /// Crashed the console's shader compiler ("fatal internal error", and every compile after it failed, runs 157 /
    /// 161): half precision in the fragment shader; a vertex shader with tf / sw uniforms and six outputs.
    fn new(index: u32) -> Result<Self> {
        let order1 = index == ORDER1 as u32;
        let variant = if order1 {
            2
        } else if index == GROUND as u32 {
            13
        } else if index == DIST as u32 {
            9
        } else if index == FLARE as u32 {
            15
        } else if index == DAMV as u32 {
            10
        } else {
            index
        };
        let defs = if order1 { "#define ORDER1 1\n" } else { "" };
        let batch = variant == BATCHED as u32;
        let vs_src = format!("{}{VS}", if batch { "#define B 1\n" } else { "" });
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, &vs_src, "effects vertex")?;
        let src = format!("{defs}#define V {variant}\n{}", FS);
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
            u_fogk: uniform(prog, "fogk"),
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

/// effects.wgsl morph_vertex (FUN_1003f8a0): corner `k` of a D3b blended over its first five keys by out words
/// 32..36: (position, normal (the packed 10-bit key normals / 512, blended the same way, not renormalised),
/// corner colour, uv).
fn morph_corner(m: &crate::fx::lib::Morph, out: &[f32], k: usize) -> (Vec3, Vec3, [u8; 4], [f32; 2]) {
    let c = m.corners[k];
    let (nv, nn) = (m.v as usize, m.n as usize);
    let (pi, ni) = (c[0] as usize, c[1] as usize);
    let (mut pos, mut normal) = (Vec3::ZERO, Vec3::ZERO);
    for q in 0..(m.k as usize).min(5) {
        let wq = out.get(32 + q).copied().unwrap_or(0.0);
        if let Some(p) = m.positions.get(q * nv + pi) {
            pos += wq * Vec3::from(*p);
        }
        if ni < nn
            && let Some(&w) = m.normals.get(q * nn + ni)
        {
            let f = |s: u32| (((w << s) as i32) >> 22) as f32 / 512.0;
            normal += wq * Vec3::new(f(22), f(12), f(2));
        }
    }
    (pos, normal, c[2].to_le_bytes(), [f32::from_bits(c[3]), f32::from_bits(c[4])])
}

/// A lens flare's light: which of its 3 x 3 sample lines reach the sky, their blocking-face hints, the next to test.
#[derive(Default)]
struct FlareSeen {
    sky: [bool; 9],
    hints: [u32; 9],
    next: usize,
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
    /// The farthest vertex from the mesh's origin (NEAR_LAYER's test).
    radius: f32,
    /// Its box (mesh space): whether a near shell rises above the eye (pick_glows).
    lo: Vec3,
    hi: Vec3,
    /// Per run: its GL texture (resolved at upload; None: untextured, drawn with white), first vertex, count.
    groups: Vec<(Option<GLuint>, i32, i32)>,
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
    /// Ground projections this frame: images made, decals drawn.
    pub ground: [usize; 2],
    /// Morphs (D3b) and rings drawn this frame.
    pub morphs: usize,
    pub rings: usize,
    pub flares: usize,
    pub damage_numbers: usize,
    /// Distortions this frame: scene copies made, CMoDist fans drawn, left out (the scene's depth not kept yet).
    pub dist: [usize; 3],
    /// Fans drawn from each copy level (half, quarter, eighth size) this frame.
    pub dist_levels: [usize; DIST_LEVELS],
    /// Distortions drawn by kind this frame: CMoDist, VuDist, DistModel, DistRing, DistMorph.
    pub dist_kinds: [usize; 5],
    pub elems: usize,
    /// Threads the last element update ran on; elements updated and how many of them the workers did (summed).
    pub threads: usize,
    pub updated: usize,
    pub helped: usize,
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
    /// Model glows drawn into the late layer (last frame).
    pub late: usize,
    /// Shown elements left out by the effects budget (FX_BUDGET) last frame, and its cut-off distance.
    pub culled: usize,
    /// The wall check (WALL_CHECK): elements left out behind walls last frame; generators on screen, hidden among them;
    /// rays and microseconds last frame; frames its last full pass took.
    pub walled: usize,
    pub wall_gens: [usize; 2],
    pub wall_rays: usize,
    /// Generators taken as in sight from last time (WALL_CLEAR_*), last frame.
    pub wall_cached: usize,
    pub wall_us: u32,
    /// Microseconds last frame spent before the rays (roots and boxes of the elements on screen).
    pub wall_prep_us: u32,
    /// Screens the glows picked for the layer would cover (pick_glows; each glow at most 1), and how many glows
    /// qualified (GLOW_AUTO: whether they went in or not).
    pub glow_area: f32,
    pub glow_cands: usize,
    pub wall_pass: u32,
    pub cut: f32,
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
        self.late = 0;
        self.morphs = 0;
        self.rings = 0;
        self.flares = 0;
        self.damage_numbers = 0;
    }
}

pub struct EffectsGl {
    /// The zone's background light for lit meshes (op-1 flag 16, element flag 0x10000): the way it travels, its
    /// colour and the ambient (weather::Lighting dir / diffuse / ambient; the desktop's set_light, no boost). Set by
    /// World each frame; None: unlit (as before build 247).
    pub light: Option<(Vec3, Vec3, Vec3)>,
    /// Per element slot: its lit mesh's vertices in a VBO, with the mesh and the lighting they were made for (key:
    /// the light direction in mesh space, colour and ambient, in 1/1024 steps). Relit only when that changes (build
    /// 247 relit every frame: Nashmau's effect meshes 2 -> 5.5 ms, console run 215).
    lit_vbos: HashMap<usize, (u32, [i32; 9], GLuint)>,
    /// Ground projection images (made as needed, GP_MAX at most), this frame's image slot per element, the frame's
    /// view (decal faces are world points), and the decal vertices being drawn.
    gp_targets: Vec<GpTarget>,
    gp_slot: HashMap<u32, usize>,
    gp_view: Mat4,
    /// Lens flares: each light's sight samples (by parent slot: the sun's, the moon's), and each flare element's
    /// (screen x, y, visibility 0..256) this frame.
    flare_seen: HashMap<u32, FlareSeen>,
    flare_out: HashMap<usize, [f32; 3]>,
    flare_tick: u32,
    /// "menu    dmgnum" (its glyphs '0'..'9', ':'): the GL texture and each glyph's UV rect + (width, height) in
    /// units (render/effects.rs dmgnum_glyphs), once the lobby UI file is read.
    dmgnum: Option<(GLuint, [[f32; 4]; 22])>,
    /// This frame's damage numbers, drawn after the name plates (draw_damage_numbers): their quads, and per number
    /// (first vertex, count, blend class, uniforms).
    dmg_verts: Vec<V>,
    dmg_draws: Vec<(usize, usize, usize, Uniforms)>,
    /// The flares' sight lines this frame: rays, us.
    pub flare_rays: (u32, u32),
    gp_verts: Vec<V>,
    /// The distortions' scene copy (made on first use; None after a failure), and whether a distortion was shown
    /// last frame (render::KEEP_DEPTH).
    dist_copy: Option<Option<Vec<GpTarget>>>,
    /// Distortions drawn by kind (FxStats.dist_kinds), the most in a frame since the status line last took it.
    pub dist_peak: std::cell::Cell<[usize; 5]>,
    /// The most scene copies in a frame since the status line took it, and the current copy's levels made (a copy
    /// goes only as deep as the elements sampling it need).
    pub dist_copy_peak: std::cell::Cell<usize>,
    /// The most morphs and rings drawn in a frame since the status line took it.
    pub morph_peak: std::cell::Cell<usize>,
    pub ring_peak: std::cell::Cell<usize>,
    dist_have: usize,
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
    /// The late layer (MODEL GLOWS), made on first use; what went into it this frame.
    late: Option<Layer>,
    late_failed: bool,
    late_in: usize,
    /// Model glows picked this frame (pick_glows); the late layer is drawn this frame.
    model_glows: usize,
    late_now: bool,
    /// The actors owning this frame's model glows, each with the box (view space) round its glows; the late layer is
    /// on already this frame.
    owners: Vec<(u32, Vec3, Vec3)>,
    late_done: bool,
    /// The target `pass` draws into: 0 the frame, 1 the quarter-resolution layer, 2 the late one.
    target: u8,
    /// What goes into the layer this frame: the weather's precipitation, the near shells (NEAR_LAYER).
    lay: (bool, bool),
    /// Near shells drawn into the layer this frame: then the layer goes on before the characters (composite_early).
    near_in: usize,
    /// This frame's glows for the layer (GLOW_LAYER), by element.
    glow: Vec<bool>,
    /// Of those, the billboards in front of everything (GLOW_FRONT): to the late layer (1/16), laid on last.
    front: Vec<bool>,
    fronts: usize,
    /// Per element, its layer pick's sight tests: the faces that blocked each point last time (+ 1, 0 none) and the
    /// last outcome with the eye, the element's world middle and when (GLOW_SEEN_*: reused while neither moved).
    glow_seen: Vec<GlowSeen>,
    /// The wall check: per instance slot; each element's root zone / sub-area instance (u32::MAX none); the next slot
    /// to test; frames since the last pass began.
    walls: Vec<Wall>,
    /// The slots on screen (the last complete preparation) and those gathered so far in the one under way: the rays and
    /// counts go over these, not every slot (console run 126: walking all slots took the whole 0.7 ms budget, 0 rays).
    wall_on: Vec<u32>,
    wall_touched: Vec<u32>,
    /// The frame's draw order (shown, not culled or hidden elements, back to front), made on its first pass and used by
    /// the rest (the layers' passes and the frame's: up to three a frame, each sorted afresh before, console run 125:
    /// "sort" 1.6 ms), and the update it belongs to.
    order: Vec<(f32, u32)>,
    order_gen: u32,
    order_made: u32,
    root: Vec<u32>,
    wall_next: usize,
    wall_frames: u32,
    /// Which share of the element slots the wall check prepares this frame.
    wall_part: u8,
    glow_auto: GlowAuto,
    /// Each sprite frame's corner reach (NaN not yet measured; elem_size), for the sprite vertex table it was read
    /// from (its address and length: a new zone's table resets it). Measuring it per element per frame cost the
    /// console ~1.7 ms in the grotto (run 105).
    frame_r: Vec<f32>,
    frame_r_key: (usize, usize),
    /// The layer was already laid over the frame this frame (composite_early).
    composited: bool,
    /// The precipitation's alpha scale (weather density below 1: fewer drops, each stronger).
    pub weather_alpha: f32,
    /// FX_BUDGET's cut-off (view distance; infinite: none), set once every CUT_EVERY; per element, left out by it.
    cut: f32,
    cut_at: Option<Instant>,
    culled: Vec<bool>,
    /// By sprite id: its GL texture (white without one) and whether it is a flare, set as it is registered (the
    /// pass looked both up in hash maps for every sprite element, twice for the flare).
    sprite_gl: Vec<Option<(GLuint, bool)>>,
    /// update's per-slot "written whole this frame" flags and its list of elements to update (kept for their
    /// allocations).
    fresh: Vec<bool>,
    todo: Vec<u32>,
    /// The worker threads for the element update (FX_THREADS > 1; made on first use).
    pool: Option<super::fxpool::Pool>,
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
        let progs = (0..PROGS as u32).map(Prog::new).collect::<Result<Vec<_>>>()?;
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
            light: None,
            lit_vbos: HashMap::new(),
            gp_targets: Vec::new(),
            gp_slot: HashMap::new(),
            gp_view: Mat4::IDENTITY,
            flare_seen: HashMap::new(),
            flare_out: HashMap::new(),
            flare_tick: 0,
            dmgnum: None,
            dmg_verts: Vec::new(),
            dmg_draws: Vec::new(),
            flare_rays: (0, 0),
            gp_verts: Vec::new(),
            dist_copy: None,
            dist_peak: Default::default(),
            dist_copy_peak: Default::default(),
            morph_peak: Default::default(),
            ring_peak: Default::default(),
            dist_have: 0,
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
            late: None,
            late_failed: false,
            late_in: 0,
            model_glows: 0,
            late_now: false,
            owners: Vec::new(),
            late_done: false,
            target: 0,
            lay: (false, false),
            near_in: 0,
            glow: Vec::new(),
            front: Vec::new(),
            fronts: 0,
            glow_seen: Vec::new(),
            walls: Vec::new(),
            wall_on: Vec::new(),
            wall_touched: Vec::new(),
            order: Vec::new(),
            order_gen: 1,
            order_made: 0,
            root: Vec::new(),
            wall_next: 0,
            wall_frames: 0,
            wall_part: 0,
            glow_auto: GlowAuto::default(),
            frame_r: Vec::new(),
            frame_r_key: (0, 0),
            composited: false,
            weather_alpha: 1.0,
            cut: f32::INFINITY,
            cut_at: None,
            culled: Vec::new(),
            sprite_gl: Vec::new(),
            fresh: Vec::new(),
            todo: Vec::new(),
            pool: None,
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

    /// The shown elements of kinds the Vita does not draw yet, by generator and kind (status line: what a scene
    /// is missing).
    pub fn skipped_by(&self, fx: &Effects, top: usize) -> Vec<(String, usize)> {
        let mut by: HashMap<String, usize> = HashMap::new();
        for (e, c) in fx.elems.iter().enumerate() {
            let Some(c) = c else { continue };
            if self.outs.get(e * OUT_WORDS + 23).is_none_or(|&d| d < 0.5) {
                continue;
            }
            let kind = match c.draw {
                Draw::DamValue if !DAMAGE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed) => "damage number (off)",
                _ => continue,
            };
            let name = fx.insts.get(c.inst).and_then(|x| x.as_ref()).map_or([b'?'; 4], |x| x.name);
            *by.entry(format!("{} {kind}", String::from_utf8_lossy(&name))).or_default() += 1;
        }
        let mut v: Vec<(String, usize)> = by.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.truncate(top);
        v
    }

    /// Frees every mesh and texture (a new Effects at zone-in: the registry's ids start again).
    pub fn clear(&mut self) {
        unsafe {
            for (_, (_, _, vbo)) in self.lit_vbos.drain() {
                glDeleteBuffers(1, &vbo);
            }
            for m in self.meshes.drain(..).flatten() {
                glDeleteBuffers(1, &m.vbo);
            }
            for (_, t) in self.textures.drain() {
                glDeleteTextures(1, &t);
            }
        }
        // Given back, not just emptied: the element words grow to 8 MiB in a busy zone, and a block kept across the
        // zone change splits the heap's free space (console run 246).
        for v in [&mut self.el, &mut self.back] {
            *v = Vec::new();
        }
        for v in [&mut self.outs, &mut self.parts] {
            *v = Vec::new();
        }
        self.keys = Vec::new();
        self.culled = Vec::new();
        self.sprite_gl = Vec::new();
        (self.cut, self.cut_at) = (f32::INFINITY, None);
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
        let mmb = m.mmb;
        let groups: Vec<_> = m
            .groups
            .iter()
            .map(|g| {
                // A texture that failed to load draws white, textured (the variant stays the textured one).
                let t = g.texture.map(|t| {
                    self.texture(fx, t);
                    self.textures.get(&t).copied().unwrap_or(self.white)
                });
                (t, g.range.start as i32, (g.range.end - g.range.start) as i32)
            })
            .collect();
        let radius = m.verts.iter().map(|v| Vec3::from(v.pos).length()).fold(0.0, f32::max);
        let (lo, hi) = m.verts.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(lo, hi), v| {
            (lo.min(Vec3::from(v.pos)), hi.max(Vec3::from(v.pos)))
        });
        self.meshes[id as usize] = Some(MeshGl { vbo, radius, lo, hi, groups, mmb });
    }

    /// The frame's uploads and element writes, the CPU update of every element, and its readback to `fx`.
    pub fn update(&mut self, fx: &mut Effects, f: &Frame) {
        let t0 = Instant::now();
        self.gp_view = f.view;
        // A new frame's elements: the draw order is made again on its first pass.
        self.order_gen = self.order_gen.wrapping_add(1);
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
            let s = fx.reg.libs[r.0].sprites.get(&r.1);
            let tex = s.and_then(|s| s.texture);
            if let Some(t) = tex {
                self.texture(fx, t);
            }
            let gl = tex.and_then(|t| self.textures.get(&t).copied()).unwrap_or(self.white);
            if self.sprite_gl.len() <= id as usize {
                self.sprite_gl.resize(id as usize + 1, None);
            }
            self.sprite_gl[id as usize] = Some((gl, s.is_some_and(|s| s.flare)));
        }
        for id in std::mem::take(&mut fx.reg.new_morphs) {
            if let Some(t) = fx.reg.morph_data_of(id).and_then(|m| m.texture) {
                self.texture(fx, t);
            }
        }
        let n = fx.elems.len();
        self.el.resize(n * w::WORDS, 0);
        self.outs.resize(n * OUT_WORDS, 0.0);
        self.back.resize(n * BACK_WORDS, 0);
        self.set_cut(fx, n);
        self.culled.resize(n, false);
        // Elements written whole this frame (new ones) update now, hidden or not (a flag a slot: a hash set's
        // lookups, up to two an element, added up on the console).
        let mut fresh = std::mem::take(&mut self.fresh);
        fresh.clear();
        fresh.resize(n, false);
        for wr in std::mem::take(&mut fx.writes) {
            match wr {
                Write::Full(e, x) => {
                    if let Some(f) = fresh.get_mut(e as usize) {
                        *f = true;
                    }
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
        let light = self.light.map(|l| l.0);
        let p = fxupdate::params(f, fx.weather_density, light);
        // An element hidden last frame (out word 23: past its distance, off screen, faded) updates one frame in
        // HIDDEN_EVERY with that many frames' time (Ru'Hmet: ~590 elements, 20-90 shown, 4.7 ms a frame on the
        // console, run 073). Its back record stays as it was, but its flash (which adds up each frame) is cleared.
        let every = HIDDEN_EVERY as f32;
        let slow = Frame { dt: f.dt * every, seconds: f.seconds * every, ..*f };
        let p_slow = fxupdate::params(&slow, fx.weather_density, light);
        // A shown element far off (the Sea Serpent Grotto: ~550 glows in view, 6 ms a frame on the console, run 076)
        // updates every FAR_EVERY frames with that many frames' time; drawn as last updated between.
        let far = Frame { dt: f.dt * FAR_EVERY as f32, seconds: f.seconds * FAR_EVERY as f32, ..*f };
        let p_far = fxupdate::params(&far, fx.weather_density, light);
        let walled_f = Frame { dt: f.dt * WALLED_EVERY as f32, seconds: f.seconds * WALLED_EVERY as f32, ..*f };
        let p_walled = fxupdate::params(&walled_f, fx.weather_density, light);
        self.frame = self.frame.wrapping_add(1);
        let (mut skipped, mut far_skipped, mut culled, mut walls) = (0, 0, 0, 0);
        // The elements to update this frame, each with its time step in the top bits (0 this frame's, 1 hidden's,
        // 2 far's, 3 walled's).
        let mut todo = std::mem::take(&mut self.todo);
        todo.clear();
        for i in 0..n {
            let o = i * OUT_WORDS;
            let mut shown = self.outs[o + 23] >= 0.5;
            // Beyond the budget's cut-off: not drawn, updated as a hidden element (its depth then refreshed).
            let cut = shown
                && -self.outs[o + 14] > self.cut
                && self.el.get(i * w::WORDS + w::FLAGS).is_some_and(|&f| f & SKY_FLAG == 0)
                && !is_mesh(fx, i);
            let walled = shown
                && !cut
                && self.root.get(i).is_some_and(|&r| self.walls.get(r as usize).is_some_and(|w| w.hidden));
            self.culled[i] = cut || walled;
            walls += walled as usize;
            if cut {
                culled += 1;
            }
            if cut || walled {
                shown = false;
            }
            let mut kind = 0u8;
            if walled && !fresh[i] {
                if self.frame.wrapping_add(i) % WALLED_EVERY != 0 {
                    self.back[i * BACK_WORDS + crate::fx::elem::back::FLASH] = 0;
                    skipped += 1;
                    continue;
                }
                kind = 3;
            } else if !shown && !fresh[i] {
                if self.frame.wrapping_add(i) % HIDDEN_EVERY != 0 {
                    self.back[i * BACK_WORDS + crate::fx::elem::back::FLASH] = 0;
                    skipped += 1;
                    continue;
                }
                kind = 1;
            } else if shown && !fresh[i] && self.far(fx, i, f.eye) {
                if self.frame.wrapping_add(i) % FAR_EVERY != 0 {
                    self.back[i * BACK_WORDS + crate::fx::elem::back::FLASH] = 0;
                    far_skipped += 1;
                    continue;
                }
                kind = 2;
            }
            todo.push(i as u32 | (kind as u32) << 30);
        }
        // The updates themselves: each element reads only its own words and the shared tables, so they split
        // across the pool's threads (cores 0-2) in chunks taken from a counter; all done before this returns.
        let threads = FX_THREADS.load(std::sync::atomic::Ordering::Relaxed);
        if threads > 1 && self.pool.is_none() {
            self.pool = Some(super::fxpool::Pool::new(&[1, 2]));
        }
        let pool = self.pool.as_ref().filter(|_| threads > 1);
        {
            let ps = [&p, &p_slow, &p_far, &p_walled];
            let bufs = Bufs(self.el.as_mut_ptr(), self.outs.as_mut_ptr(), self.back.as_mut_ptr());
            let next = std::sync::atomic::AtomicUsize::new(0);
            // Elements the workers updated (the status line's share).
            let helped = std::sync::atomic::AtomicUsize::new(0);
            let todo = &todo;
            let tb = &tb;
            let run = |me: usize| {
                let b = &bufs;
                loop {
                    let start = next.fetch_add(CHUNK, std::sync::atomic::Ordering::Relaxed);
                    if start >= todo.len() {
                        break;
                    }
                    if me != 0 {
                        helped.fetch_add((start + CHUNK).min(todo.len()) - start, std::sync::atomic::Ordering::Relaxed);
                    }
                    for &t in &todo[start..(start + CHUNK).min(todo.len())] {
                        let i = (t & 0x3fff_ffff) as usize;
                        // SAFETY: each index is in `todo` once, so every element's slices go to one thread only;
                        // the buffers hold n elements (resized above) and nothing else touches them meanwhile.
                        let (el, out, bk) = unsafe {
                            (
                                std::slice::from_raw_parts_mut(b.0.add(i * w::WORDS), w::WORDS),
                                std::slice::from_raw_parts_mut(b.1.add(i * OUT_WORDS), OUT_WORDS),
                                std::slice::from_raw_parts_mut(b.2.add(i * BACK_WORDS), BACK_WORDS),
                            )
                        };
                        fxupdate::update(el, out, bk, ps[(t >> 30) as usize], tb);
                    }
                }
            };
            match pool {
                Some(pool) => self.stats.threads = pool.broadcast(&run),
                None => {
                    run(0);
                    self.stats.threads = 1;
                }
            }
            self.stats.helped += helped.load(std::sync::atomic::Ordering::Relaxed);
            self.stats.updated += todo.len();
        }
        self.todo = todo;
        self.fresh = fresh;
        fx.take_back(&self.back);
        self.stats.elems = n;
        self.stats.hidden_skipped = skipped;
        self.stats.far_skipped = far_skipped;
        self.stats.culled = culled;
        self.stats.walled = walls;
        self.stats.cut = self.cut;
        self.stats.update_us = t0.elapsed().as_micros() as u64;
    }

    /// A shown element far enough to update every FAR_EVERY frames: a mesh by its view depth (out word 14, its
    /// origin's: as before), anything else by its world position (back record, last frame) from the eye. Out word 14
    /// read 0 for many sprites (the grotto's torches, emulator run 191), so they updated every frame however far.
    fn far(&self, fx: &Effects, i: usize, eye: Vec3) -> bool {
        if is_mesh(fx, i) {
            return -self.outs[i * OUT_WORDS + 14] > FAR_UPDATE;
        }
        let b = i * BACK_WORDS + crate::fx::elem::back::WORLD;
        let Some(p) = self.back.get(b..b + 3) else { return false };
        let at = Vec3::new(f32::from_bits(p[0]), f32::from_bits(p[1]), f32::from_bits(p[2]));
        at.is_finite() && at.distance_squared(eye) > FAR_UPDATE * FAR_UPDATE
    }

    /// A NEAR_LAYER shell: a zone effect mesh that writes no depth and is not laid on the scenery (flag 0x8000000: Ru'Hmet's
    /// `aau1` haze by the gate, Pso'Xja's `uba1`; in the layer its outline showed over the corridor's walls, emulator
    /// run 207), blends by alpha or adds (the layer is premultiplied:
    /// it can't subtract from or darken the scene under it, so those stay full size), with the camera inside its
    /// bounding sphere (origin = out words 12..14, reach = mesh radius x the largest axis scale, at most NEAR_MAX).
    /// The layer has no scene depth: such a shell's far side shows over scenery nearer than it.
    fn near_shell(&self, fx: &Effects, e: usize, out: &[f32], mode: u32, flags: u32) -> bool {
        if !is_mesh(fx, e) {
            return false;
        }
        let Some(reach) = self.layer_reach(fx, e, out, mode, flags, false) else { return false };
        let at = Vec3::new(out[12], out[13], out[14]);
        // Round the camera, not merely reaching it: its middle within half its reach of the eye. Windurst Walls'
        // `myr2` light shafts (34 units across, the middle 27 up the tunnel, emulator run 237) passed the old
        // "eye inside the sphere" test and were laid over the arch in front of them (console run 100 shot 2).
        let yes = reach <= NEAR_MAX && at.length_squared() < 0.25 * reach * reach;
        yes
    }

    /// Whether mesh element `e` lies wholly below the eye (every corner of its box lower than the eye by SHELL_BELOW;
    /// FFXI's y points down).
    fn below_eye(&self, fx: &Effects, e: usize, out: &[f32], view_inv: &Mat4) -> bool {
        const SHELL_BELOW: f32 = 0.5;
        let Some(Draw::Mesh(id)) = fx.elems.get(e).and_then(|c| c.as_ref()).map(|c| c.draw) else { return false };
        let Some(Some(m)) = self.meshes.get(id as usize) else { return false };
        let mut mv = [0.0f32; 16];
        mv.copy_from_slice(&out[..16]);
        let to_world = *view_inv * Mat4::from_cols_array(&mv);
        let eye_y = view_inv.w_axis.y;
        (0..8).all(|i| {
            let c = Vec3::new(
                if i & 1 == 0 { m.lo.x } else { m.hi.x },
                if i & 2 == 0 { m.lo.y } else { m.hi.y },
                if i & 4 == 0 { m.lo.z } else { m.hi.z },
            );
            to_world.transform_point3(c).y > eye_y + SHELL_BELOW
        })
    }

    /// A mesh or a plain sprite (not a particle set, not a flare) the layer can take: the zone's (or an interior's) own
    /// generators only, followed up through the elements that emitted them (an action's or a spell's effect round us
    /// stays full size: emulator run 208, a Gazer's Burn round our character in first person went in); no depth write, not
    /// laid on the scenery (flag 0x8000000), alpha or additive. Its reach: the mesh radius, or the farthest corner of
    /// the sprite's frame, x the largest axis scale.
    /// Element `e`'s reach round its position for the wall check: a mesh's radius, a sprite frame's farthest corner, a
    /// particle set's PARTS_REACH, x its largest axis scale (WALL_SIZE_MAX at most).
    fn elem_size(&mut self, fx: &Effects, e: usize, o: usize) -> f32 {
        const PARTS_REACH: f32 = 3.0;
        let Some(c) = fx.elems.get(e).and_then(|c| c.as_ref()) else { return 0.0 };
        let radius = match c.draw {
            Draw::Mesh(id) => self.meshes.get(id as usize).and_then(|m| m.as_ref()).map_or(0.0, |m| m.radius),
            Draw::Sprite(_) if c.parts.is_some() => PARTS_REACH,
            Draw::Sprite(_) => {
                let fi = self.el.get(e * w::WORDS + w::SFRAMES).map_or(0, |&f| f as usize) + self.outs[o + 22] as usize;
                match self.frame_r.get(fi) {
                    Some(&r) if !r.is_nan() => r,
                    _ => {
                        let r = fx.reg.sprite_frame_table.get(fi).map_or(0.0, |&[first, quads]| {
                            let at = first as usize;
                            fx.reg.sprite_verts.get(at..at + 6 * quads as usize).map_or(0.0, |vs| {
                                vs.iter()
                                    .map(|v| {
                                        Vec3::new(f32::from_bits(v[0]), f32::from_bits(v[1]), f32::from_bits(v[2]))
                                            .length()
                                    })
                                    .fold(0.0f32, f32::max)
                            })
                        });
                        if let Some(slot) = self.frame_r.get_mut(fi) {
                            *slot = r;
                        }
                        r
                    }
                }
            }
            _ => 0.0,
        };
        let out = &self.outs[o..o + 23];
        let scale = [0, 4, 8].map(|k| Vec3::new(out[k], out[k + 1], out[k + 2]).length());
        let r = radius * scale[0].max(scale[1]).max(scale[2]);
        if r.is_finite() { r.min(WALL_SIZE_MAX) } else { WALL_SIZE_MAX }
    }

    /// VITA-DEBUG: the live elements of generators named `name`: what they draw and how big.
    pub fn probe(&self, fx: &Effects, name: &[u8; 4]) -> String {
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        let mut v = Vec::new();
        for e in 0..n {
            let Some(c) = fx.elems[e].as_ref() else { continue };
            if fx.insts.get(c.inst).and_then(|x| x.as_ref()).is_none_or(|x| &x.name != name) {
                continue;
            }
            let out = &self.outs[e * OUT_WORDS..e * OUT_WORDS + OUT_WORDS];
            let scale = [0, 4, 8].map(|k| Vec3::new(out[k], out[k + 1], out[k + 2]).length());
            let what = match c.draw {
                Draw::Mesh(id) => self.meshes.get(id as usize).and_then(|m| m.as_ref()).map_or("mesh ?".into(), |m| {
                    let (lib, node) = fx.reg.meshes[id as usize];
                    let tex: Vec<String> = fx.reg.libs[lib]
                        .meshes
                        .get(&node)
                        .map(|m| {
                            m.groups
                                .iter()
                                .filter_map(|g| g.texture)
                                .filter_map(|t| fx.reg.libs.get(t.0).and_then(|l| l.textures.get(t.1)))
                                .map(|t| {
                                    format!(
                                        "{} {}x{} fmt {:#x} dxt {}",
                                        t.name,
                                        t.width,
                                        t.height,
                                        t.format,
                                        t.dxt.is_some()
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let uv = fx.reg.libs[lib].meshes.get(&node).map(|m| {
                        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                        for v in &m.verts {
                            for k in 0..2 {
                                lo[k] = lo[k].min(v.uv[k]);
                                hi[k] = hi[k].max(v.uv[k]);
                            }
                        }
                        (lo, hi)
                    });
                    format!(
                        "tex {tex:?} uv {uv:?} mesh r {:.1} verts {} groups {} textured {} mmb {}",
                        m.radius,
                        m.groups.iter().map(|g| g.2).sum::<i32>(),
                        m.groups.len(),
                        m.groups.iter().filter(|g| g.0.is_some()).count(),
                        m.mmb
                    )
                }),
                Draw::Sprite(id) => format!("sprite {id} parts {:?}", c.parts),
                ref d => format!("{d:?}"),
            };
            let flags = self.el[e * w::WORDS + w::FLAGS];
            let mode = self.el[e * w::WORDS + w::BLEND] & 0xff;
            let reach = self.layer_reach(fx, e, out, mode, flags, true);
            let owner = fx.insts.get(c.inst).and_then(|x| x.as_ref()).map(|x| x.owner);
            v.push(format!("[{what}; flags {flags:#x} blend {mode:#x} owner {owner:?} reach {reach:?}]"));
            v.push(format!(
                "({:.1} {:.1} {:.1} s{:.1} {}{}{})",
                out[12],
                out[13],
                out[14],
                scale[0].max(scale[1]).max(scale[2]),
                out[23] as u32,
                if self.culled.get(e).copied().unwrap_or(false) { "c" } else { "" },
                if self.glow.get(e).copied().unwrap_or(false) { " GLOW" } else { "" }
            ));
        }
        format!("{} live: {}", v.len(), v.join(" "))
    }

    /// `models`: a model's own generators (Owner::Actor: a conflux's haze, a furnace's glow) count too (glows only).
    fn layer_reach(&self, fx: &Effects, e: usize, out: &[f32], mode: u32, flags: u32, models: bool) -> Option<f32> {
        let c = fx.elems.get(e)?.as_ref()?;
        if flags & 0x800_1000 != 0 {
            return None;
        }
        let (mut at, mut zone) = (c.inst, false);
        for _ in 0..8 {
            match fx.insts.get(at).and_then(|x| x.as_ref()).map(|x| x.owner) {
                Some(Owner::Zone | Owner::SubArea) => {
                    zone = true;
                    break;
                }
                Some(Owner::Actor(_)) => {
                    zone = models;
                    break;
                }
                Some(Owner::Element(e)) => match fx.elems.get(e).and_then(|c| c.as_ref()) {
                    Some(c) => at = c.inst,
                    None => break,
                },
                _ => break,
            }
        }
        if !zone {
            return None;
        }
        let radius = match c.draw {
            Draw::Mesh(id) => {
                let m = self.meshes.get(id as usize)?.as_ref()?;
                if !matches!(blend_class(mode, !m.mmb), Some(1 | 2)) {
                    return None;
                }
                m.radius
            }
            Draw::Sprite(id) => {
                if c.parts.is_some()
                    || self.sprite_gl.get(id as usize).copied().flatten().is_none_or(|s| s.1)
                    || !matches!(blend_class(mode, false), Some(1 | 2))
                {
                    return None;
                }
                let fi = self.el[e * w::WORDS + w::SFRAMES] as usize + out[22] as usize;
                let &[first, quads] = fx.reg.sprite_frame_table.get(fi)?;
                let at = first as usize;
                fx.reg
                    .sprite_verts
                    .get(at..at + 6 * quads as usize)?
                    .iter()
                    .map(|v| Vec3::new(f32::from_bits(v[0]), f32::from_bits(v[1]), f32::from_bits(v[2])).length())
                    .fold(0.0f32, f32::max)
            }
            _ => return None,
        };
        let scale = [0, 4, 8].map(|k| Vec3::new(out[k], out[k + 1], out[k + 2]).length());
        Some(radius * scale[0].max(scale[1]).max(scale[2]))
    }

    /// The wall check (WALL_CHECK) for this frame, before `update`: which zone / sub-area generators on screen have walls
    /// between them and the eye (`blocked(a, b, stop)`: the zone's collision crosses a -> b short of `stop` from b).
    /// Taken in turn within WALL_BUDGET; a generator stays as last found until its turn comes again (a new one starts
    /// in sight).
    pub fn check_walls(&mut self, fx: &Effects, f: &Frame, blocked: &dyn Fn(Vec3, Vec3, f32, &mut u32) -> bool) {
        let t0 = Instant::now();
        let ni = fx.insts.len();
        self.walls.resize(ni, Wall::default());
        // A slot reused by another generator starts afresh. Only on-screen slots (and those being gathered) carry
        // anything (`hidden` is set by the rays over wall_on), so only they are checked: walking every slot read each
        // ~480-byte instance record every frame.
        for &i in self.wall_on.iter().chain(&self.wall_touched) {
            let i = i as usize;
            let src = fx.insts.get(i).and_then(|x| x.as_ref()).map(|x| x.src);
            if let Some(w) = self.walls.get_mut(i)
                && w.src != src
            {
                *w = Wall { src, ..Wall::default() };
            }
        }
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        self.root.resize(n, u32::MAX);
        self.stats.wall_rays = 0;
        self.stats.wall_cached = 0;
        if !WALL_CHECK.load(std::sync::atomic::Ordering::Relaxed) {
            self.walls.iter_mut().for_each(|w| w.hidden = false);
            self.stats.wall_gens = [0, 0];
            self.stats.wall_us = 0;
            self.stats.wall_prep_us = 0;
            return;
        }
        let key = (fx.reg.sprite_verts.as_ptr() as usize, fx.reg.sprite_verts.len());
        if self.frame_r_key != key {
            self.frame_r_key = key;
            self.frame_r.clear();
        }
        if self.frame_r.len() < fx.reg.sprite_frame_table.len() {
            self.frame_r.resize(fx.reg.sprite_frame_table.len(), f32::NAN);
        }
        // Each element's root generator (its own, or up the chain of elements that emitted it, when the zone's) and the
        // boxes round each root's elements on screen: a quarter of the element slots a frame (WALL_PREP_PARTS), the
        // boxes taking effect when the last quarter is done. All at once cost the console 1.3 ms a frame (run 106).
        let part = self.wall_part as usize;
        for e in (part..n).step_by(WALL_PREP_PARTS) {
            self.root[e] = u32::MAX;
            if self.outs[e * OUT_WORDS + 23] < 0.5 {
                continue;
            }
            let Some(c) = fx.elems[e].as_ref() else { continue };
            if self.el.get(e * w::WORDS + w::FLAGS).is_none_or(|&fl| fl & SKY_FLAG != 0) {
                continue;
            }
            let mut at = c.inst;
            let mut root = None;
            for _ in 0..8 {
                match fx.insts.get(at).and_then(|x| x.as_ref()).map(|x| x.owner) {
                    Some(Owner::Zone | Owner::SubArea) => {
                        root = Some(at);
                        break;
                    }
                    Some(Owner::Element(p)) => match fx.elems.get(p).and_then(|c| c.as_ref()) {
                        Some(c) => at = c.inst,
                        None => break,
                    },
                    _ => break,
                }
            }
            let Some(r) = root else { continue };
            self.root[e] = r as u32;
            let b = e * BACK_WORDS + crate::fx::elem::back::WORLD;
            let Some(p) = self
                .back
                .get(b..b + 3)
                .map(|v| Vec3::new(f32::from_bits(v[0]), f32::from_bits(v[1]), f32::from_bits(v[2])))
            else {
                continue;
            };
            if !p.is_finite() {
                continue;
            }
            // The box takes in the element's own size: a light shaft 34 across shows through an opening while its
            // origin is behind the stone (emulator run 248 shot 9).
            let size = self.elem_size(fx, e, e * OUT_WORDS);
            let (plo, phi) = (p - Vec3::splat(size), p + Vec3::splat(size));
            let src = fx.insts.get(r).and_then(|x| x.as_ref()).map(|x| x.src);
            let w = &mut self.walls[r];
            if w.src != src {
                *w = Wall { src, ..Wall::default() };
            }
            if w.b_on {
                (w.b_lo, w.b_hi) = (w.b_lo.min(plo), w.b_hi.max(phi));
            } else {
                (w.b_on, w.b_lo, w.b_hi) = (true, plo, phi);
                self.wall_touched.push(r as u32);
            }
        }
        self.wall_part = ((part + 1) % WALL_PREP_PARTS) as u8;
        if self.wall_part == 0 {
            // The new boxes take over: the old on-screen slots go off, the gathered ones on.
            for &i in &self.wall_on {
                if let Some(w) = self.walls.get_mut(i as usize) {
                    w.on_screen = false;
                }
            }
            for &i in &self.wall_touched {
                if let Some(w) = self.walls.get_mut(i as usize) {
                    (w.on_screen, w.lo, w.hi) = (w.b_on, w.b_lo, w.b_hi);
                    w.b_on = false;
                }
            }
            std::mem::swap(&mut self.wall_on, &mut self.wall_touched);
            self.wall_touched.clear();
            if self.wall_next >= self.wall_on.len() {
                self.wall_next = 0;
            }
        }
        let inv = f.view.inverse();
        let (right, up) = (inv.x_axis.truncate().normalize_or_zero(), inv.y_axis.truncate().normalize_or_zero());
        // The middle first (most generators on screen are in sight: one ray), then a 3 x 3 grid across the view.
        let around = [Vec3::ZERO, right + up, up - right, right - up, -right - up, up, -up, right, -right];
        let eye = f.eye;
        let mut rays = 0usize;
        let mut cached = 0usize;
        let non = self.wall_on.len();
        let start = self.wall_next.min(non);
        let mut k = 0;
        self.wall_frames += 1;
        self.stats.wall_prep_us = t0.elapsed().as_micros() as u32;
        // The rays' own budget: the preparation above must not use it up (they would never run).
        let t1 = Instant::now();
        while k < non && t1.elapsed() < WALL_BUDGET {
            let j = (start + k) % non;
            k += 1;
            if j + 1 == non {
                // The last on-screen slot: a full pass done.
                self.stats.wall_pass = self.wall_frames;
                self.wall_frames = 0;
            }
            let i = self.wall_on[j] as usize;
            if !self.walls.get(i).is_some_and(|w| w.on_screen) {
                continue;
            }
            // Its place: the box round its elements on screen, where they were drawn (a generator's own position
            // misleads: Al'Taieu's haze sheets follow the camera, emulator run 245).
            let (lo, hi) = (self.walls[i].lo, self.walls[i].hi);
            let p = (lo + hi) * 0.5;
            // Half the box across (the outer points go that far round the middle along the view's axes).
            let size = ((hi - lo).max_element() * 0.5).max(WALL_R);
            let d = (p - eye).length();
            // Big for its distance (a glow or haze over much of the view) is never hidden: seen in part through an
            // opening, its sample points can all land on stone (console run 104 shots 6-8: the Windurst Walls tunnel's
            // lantern glow through the arch went dark), and the quarter-resolution layer takes its fill cost anyway.
            if !d.is_finite() || d < WALL_NEAR + size || size > WALL_BIG * d {
                self.walls[i].hidden = false;
                continue;
            }
            // In sight last time and nothing moved: still in sight (WALL_CLEAR_*).
            if let Some((e0, p0, at)) = self.walls[i].clear
                && e0.distance(eye) < WALL_CLEAR_MOVE
                && p0.distance(p) < WALL_CLEAR_MOVE
                && at.elapsed() < WALL_CLEAR_AGE
            {
                self.walls[i].hidden = false;
                cached += 1;
                continue;
            }
            // Each point's line tries the face that blocked it last time first (stored + 1; 0 none).
            let faces = &mut self.walls[i].faces;
            let hidden = around.iter().zip(faces.iter_mut()).all(|(&a, face)| {
                let q = p + a * size;
                rays += 1;
                let mut hint = face.wrapping_sub(1);
                let hit = blocked(eye, q, WALL_MARGIN, &mut hint);
                *face = hint.wrapping_add(1);
                hit
            });
            self.walls[i].hidden = hidden;
            self.walls[i].clear = (!hidden).then(|| (eye, p, Instant::now()));
        }
        self.stats.wall_cached = cached;
        self.wall_next = if non == 0 { 0 } else { (start + k) % non };
        self.stats.wall_rays = rays;
        self.stats.wall_us = t1.elapsed().as_micros() as u32;
        let on_screen = |i: &&u32| self.walls.get(**i as usize).is_some_and(|w| w.on_screen);
        let on = self.wall_on.iter().filter(on_screen).count();
        let hid = self.wall_on.iter().filter(on_screen).filter(|&&i| self.walls[i as usize].hidden).count();
        self.stats.wall_gens = [on, hid];
    }

    /// GLOW_LAYER's picks for this frame: shown layer meshes and sprites (not sky) at least GLOW_MIN of the view across
    /// that nothing hides: `seen(p, d)` (p in view space; the zone's collision ray from the eye) is true when the ray
    /// to p meets nothing nearer than d. Any other glow stays full size, with the scene's depth. Windurst's lantern halos `ml11`..`ml14` are
    /// additive sprites 3-8 units from the eye there (emulator run 232).
    /// `proj`: the frame's projection (each glow's share of the screen, for the status line). Under GLOW_AUTO the glows
    /// go in only while GlowAuto's last trial found the layer faster (near shells always do).
    fn pick_glows(
        &mut self,
        fx: &Effects,
        seen: &dyn Fn(Vec3, f32, &mut u32) -> bool,
        walls: bool,
        proj: &Mat4,
        view_inv: &Mat4,
        front_max: f32,
    ) {
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        self.glow.clear();
        self.glow.resize(n, false);
        self.front.clear();
        self.front.resize(n, false);
        self.fronts = 0;
        let glow_on = GLOW_LAYER.load(std::sync::atomic::Ordering::Relaxed);
        let near_on = NEAR_LAYER.load(std::sync::atomic::Ordering::Relaxed);
        self.stats.glow_area = 0.0;
        self.stats.glow_cands = 0;
        if !glow_on && !near_on {
            return;
        }
        let auto_full = GLOW_AUTO.load(std::sync::atomic::Ordering::Relaxed)
            && !self.glow_auto.layer
            && self.glow_auto.trial.is_none();
        // Screens covered: a glow's square, half-diagonal `reach` at depth d, in NDC is 2 (reach / d)^2 x p00 x p11
        // of NDC's 4.
        let ndc = proj.x_axis.x.abs() * proj.y_axis.y.abs() * 0.5;
        let mut area = 0.0f32;
        let mut glows = Vec::new();
        // Each glow's middle (view space) and reach, for the owners' extents.
        let mut spans: Vec<(usize, Vec3, f32)> = Vec::new();
        for e in 0..n {
            let o = e * OUT_WORDS;
            if fx.elems[e].is_none() || self.outs[o + 23] < 0.5 {
                continue;
            }
            let flags = self.el[e * w::WORDS + w::FLAGS];
            let mode = self.el[e * w::WORDS + w::BLEND] & 0xff;
            let out = &self.outs[o..o + OUT_WORDS];
            // Model generators' glows too (Walk of Echoes' conflux haze `lit0`: 4 additive layers a conflux, one conflux
            // on screen 42 ms a frame, 18.8 with it hidden, console run 112).
            let Some(reach) = self.layer_reach(fx, e, out, mode, flags, true) else { continue };
            let at = Vec3::new(out[12], out[13], out[14]);
            let d = at.length();
            if !(reach.is_finite() && d.is_finite()) {
                continue;
            }
            // Sky-ordered elements (flag 0x400000) are glows only within NEAR_MAX of the eye: the sky's own (sun, moon,
            // clouds: the weather's, hundreds of units out) need the scene's depth. Al'Taieu's camera-following sheets
            // carry it ~14 units ahead: `flt5` (eisyou3, additive, 7-16 across) ~6 ms and the `kra1` sparkles ~3 ms of
            // fill at full size by the pillar (console runs 129-130).
            // Glows need the zone's collision for their sight tests (`walls`): the ships have none (console runs
            // 165-166, Mhaura pirate ferry: every glow "in sight", lanterns behind the hull drawn in the layer with no
            // depth: 31-34 ms a frame with the glow layer, 23-24 without).
            let glow = glow_on
                && walls
                && (flags & SKY_FLAG == 0 || d <= NEAR_MAX)
                && reach >= GLOW_MIN * d
                && reach <= NEAR_MAX;
            let shell = near_on && self.near_shell(fx, e, out, mode, flags);
            if !glow && !shell {
                continue;
            }
            // Its middle and the corners of its square across the view: the layer has no depth, so a wall nearer
            // than the glow anywhere over it would be painted over (console run 100 shot 2: a lantern's glow up a
            // tunnel laid over the arch in front of it, the middle in sight). Something at the glow's own depth is its
            // wall (lanterns hang on one) and lets it in.
            // Behind walls (the wall check): not drawn at all, so no layer either.
            if self.culled.get(e).copied().unwrap_or(false) {
                continue;
            }
            let (eye, mid) = (view_inv.w_axis.truncate(), view_inv.transform_point3(at));
            if self.glow_seen.len() < n {
                self.glow_seen.resize(n, GlowSeen::default());
            }
            let cached = self.glow_seen[e].last.filter(|&(e0, m0, t, _)| {
                e0.distance(eye) < GLOW_SEEN_MOVE && m0.distance(mid) < GLOW_SEEN_MOVE && t.elapsed() < GLOW_SEEN_AGE
            });
            let r = reach * 0.4;
            // A near shell's points: the three above its middle (up, up-left, up-right). Al'Taieu's haze sheets have
            // their middles under the ground (11 below the eye, emulator run 242): the ground in front of their lower
            // parts is laid over as before. Walls and arches stand beside and above (run 102 shot 1: the tunnel's
            // light shafts over the arch). A glow tests its middle and four corners.
            // A shell wholly below the eye (a ferry's sea foam `awa1` / `awa3` under the deck, 16-37 below: its upper
            // points were open air above the hull, and the layer laid the waves over the deck, console run 149 shots
            // 71 / 89) tests its middle and four corners: the hull hides them.
            let low = shell && self.below_eye(fx, e, out, view_inv);
            let points = if low {
                [Vec3::ZERO, Vec3::new(r, r, 0.0), Vec3::new(-r, r, 0.0), Vec3::new(r, -r, 0.0), Vec3::new(-r, -r, 0.0)]
                    .to_vec()
            } else if shell {
                [Vec3::new(0.0, r, 0.0), Vec3::new(r, r, 0.0), Vec3::new(-r, r, 0.0)].to_vec()
            } else {
                // A glow: its middle and upper corners. The lower ones were under the floor for a glow low over it
                // (the conflux's haze, ~8 from the eye: rejected, console runs 115-117), as for near shells.
                [Vec3::ZERO, Vec3::new(r, r, 0.0), Vec3::new(-r, r, 0.0)].to_vec()
            };
            // A front billboard (GLOW_FRONT): its plane at depth dz, wider than the view there.
            let dz = -at.z;
            let (sx, sy) = (dz / proj.x_axis.x.abs(), dz / proj.y_axis.y.abs());
            let front = !shell
                && matches!(fx.elems[e].as_ref().map(|c| &c.draw), Some(Draw::Sprite(_)))
                && flags & 1 != 0
                && flags & 0x1c0 == 0
                && dz > 0.0
                && dz < front_max
                && (at.x.abs() + sx).hypot(at.y.abs() + sy) <= reach;
            // Auto at full size (no trial under way) drops the glows after this loop anyway: no sight tests for them,
            // only the count (console run 168, Mhaura pirate ferry while the camera panned: they ran every frame, the
            // eye never still long enough for GLOW_SEEN's reuse, layer pass 7-8 ms vs 1).
            let skip = !shell && !front && auto_full;
            let faces = &mut self.glow_seen[e].faces;
            let ok = match cached {
                _ if skip => true,
                _ if front => [
                    Vec3::ZERO,
                    Vec3::new(sx, sy, 0.0),
                    Vec3::new(-sx, sy, 0.0),
                    Vec3::new(sx, -sy, 0.0),
                    Vec3::new(-sx, -sy, 0.0),
                ]
                .iter()
                .all(|&o| {
                    let p = Vec3::new(0.0, 0.0, -dz) + o * 0.95;
                    let mut hint = u32::MAX;
                    seen(p, p.length(), &mut hint)
                }),
                Some((_, _, _, ok)) => ok,
                None => points.iter().zip(faces.iter_mut()).all(|(&o, face)| {
                    // A near shell: nothing nearer than each point itself (console run 102 shot 1: from the stair foot
                    // the tunnel's light shafts passed the glows' looser rule and lay over the arch).
                    // A glow: nothing nearer than its middle's depth less half its reach, at most GLOW_WALL (the wall a
                    // lantern hangs on; a 34-unit light shaft took the arch as "its wall" in third person, emulator
                    // run 249 shot 1).
                    let near = if shell { (at + o).length() - 1.0 } else { d - (reach * 0.5).min(GLOW_WALL) - 1.0 };
                    let mut hint = face.wrapping_sub(1);
                    let yes = seen(at + o, near, &mut hint);
                    *face = hint.wrapping_add(1);
                    yes
                }),
            };
            if cached.is_none() && !skip {
                self.glow_seen[e].last = Some((eye, mid, Instant::now(), ok));
            }
            self.glow[e] = ok;
            if front {
                // Not one of Auto's glows: at 1/16 always cheaper than full size, and no owner to draw around.
                self.front[e] = true;
                self.fronts += 1;
            } else if self.glow[e] {
                if !shell {
                    area += ((reach / d.max(0.1)).powi(2) * ndc).min(1.0);
                    glows.push(e);
                    spans.push((e, at, reach));
                }
            }
        }
        self.stats.glow_area = area;
        self.stats.glow_cands = glows.len();
        // GLOW_AUTO: the glows (not near shells) go to the layer only while its trial says so.
        if GLOW_AUTO.load(std::sync::atomic::Ordering::Relaxed) && !self.glow_auto.layer {
            for e in glows {
                self.glow[e] = false;
            }
        }
        self.owners.clear();
        self.model_glows = 0;
        for &(e, at, reach) in &spans {
            if let Some(id) =
                self.glow[e].then(|| fx.elems[e].as_ref().and_then(|c| Self::model_owner(fx, c))).flatten()
            {
                self.model_glows += 1;
                let (lo, hi) = (at - Vec3::splat(reach), at + Vec3::splat(reach));
                match self.owners.iter_mut().find(|o| o.0 == id) {
                    Some(o) => (o.1, o.2) = (o.1.min(lo), o.2.max(hi)),
                    None => self.owners.push((id, lo, hi)),
                }
            }
        }
    }

    /// GLOW_AUTO's state for the status line.
    pub fn glow_auto_text(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        if !(GLOW_LAYER.load(Relaxed) && GLOW_AUTO.load(Relaxed)) {
            return "off".into();
        }
        let a = &self.glow_auto;
        let now = if a.layer { "in the layer" } else { "full size" };
        match (a.trial.is_some(), a.last) {
            (true, _) => format!("{now}, trying"),
            (false, Some((on, off))) => format!("{now}, last {on:.1} ms with / {off:.1} without"),
            (false, None) => now.into(),
        }
    }

    /// GLOW_AUTO after each frame: `ms`, the frame's time. While glows are in view, now and then a trial: GLOW_WINDOW
    /// frames in each mode (after GLOW_SETTLE), then the layer is kept only if its frames were GLOW_LEAD or less of
    /// the full-size ones (ties go to full size: the sharper picture). Logs each outcome.
    pub fn glow_frame(&mut self, ms: f32) {
        use std::sync::atomic::Ordering::Relaxed;
        let a = &mut self.glow_auto;
        if !(GLOW_LAYER.load(Relaxed) && GLOW_AUTO.load(Relaxed)) {
            (a.trial, a.next, a.gone) = (None, None, None);
            return;
        }
        let now = Instant::now();
        if self.stats.glow_cands == 0 {
            // No glows: a trial under way stops (back to its first mode); after GLOW_GONE the next view starts afresh.
            if let Some(t) = a.trial.take() {
                a.layer = t.first;
            }
            let since = *a.gone.get_or_insert(now);
            if now - since >= GLOW_GONE {
                (a.next, a.recheck) = (None, None);
            }
            return;
        }
        a.gone = None;
        let Some(t) = a.trial.as_mut() else {
            // Slower than the trial found for this mode: the view changed (walked into a tunnel): try again now.
            a.avg.push(ms);
            if a.avg.len() as u32 >= GLOW_AVG {
                let mean = median(&a.avg);
                a.avg.clear();
                let was = a.last.map(|(on, off)| if a.layer { on } else { off });
                // ... and worse than the other mode was then: at 16.7 / 33.3 (vsync steps) the mode in use's median
                // flips between the two, a "rise" every 10 s for no gain (console run 171, Port Windurst at 20:00).
                let other = a.last.map(|(on, off)| if a.layer { off } else { on });
                if was.is_some_and(|w| mean > w * GLOW_RISE && mean > GLOW_SLOW)
                    && other.is_none_or(|o| mean > o)
                    && a.ended.is_none_or(|e| now - e >= GLOW_SOON)
                {
                    (a.next, a.recheck) = (None, None);
                }
            }
            if a.next.is_none_or(|n| now >= n) {
                a.avg.clear();
                // A fresh trial (new glows in view, or the view got slower) starts with the layer: full size, when it
                // is the costly one, then comes second and stops early (GLOW_CUT).
                if a.recheck.is_none() {
                    a.layer = true;
                }
                a.trial = Some(GlowTrial {
                    first: a.layer,
                    step: 0,
                    frames: 0,
                    times: [Vec::new(), Vec::new()],
                    all: Vec::new(),
                });
            }
            return;
        };
        t.frames += 1;
        if t.frames > GLOW_SETTLE {
            t.times[t.step].push(ms);
        }
        let first_mean = median(&t.times[0]);
        let mut cut = false;
        if t.step == 1 {
            t.all.push(ms);
            cut = first_mean > 0.0
                && ms > GLOW_SLOW
                && ((t.all.len() as u32 >= GLOW_CUT_FRAMES && median(&t.all) > first_mean * GLOW_CUT_ALL)
                    || (t.times[1].len() as u32 >= GLOW_CUT_FRAMES && median(&t.times[1]) > first_mean * GLOW_CUT));
        }
        if !cut && t.frames < GLOW_SETTLE + GLOW_WINDOW {
            return;
        }
        if t.step == 0 {
            (t.step, t.frames) = (1, 0);
            a.layer = !t.first;
            return;
        }
        let second = if t.times[1].is_empty() { median(&t.all) } else { median(&t.times[1]) };
        let (on, off) = if t.first { (first_mean, second) } else { (second, first_mean) };
        let layer = on <= off * GLOW_LEAD;
        if layer != a.layer || a.last.is_none() || cut {
            log::info!(
                "glow layer auto: {on:.1} ms a frame with it, {off:.1} without ({} glows) -> {}{}",
                self.stats.glow_cands,
                if layer { "in the layer" } else { "full size" },
                if cut { format!(" (stopped after {} frames)", t.frames) } else { String::new() }
            );
        }
        // Clear, or both at full frame rate (nothing to gain: run 167's ferry, 16.6 vs 16.7 ms rechecked every 12 s,
        // its trials the slow frames there): the next recheck later (doubling); close: back to GLOW_RECHECK.
        let one_sided = on.max(off) > on.min(off) * GLOW_CLEAR || on.max(off) < GLOW_FULL_RATE;
        let recheck =
            if one_sided { a.recheck.map_or(GLOW_RECHECK, |r| (r * 2).min(GLOW_RECHECK_MAX)) } else { GLOW_RECHECK };
        (a.layer, a.trial, a.next, a.last, a.recheck) =
            (layer, None, Some(now + recheck), Some((on, off)), Some(recheck));
        a.ended = Some(now);
        a.avg.clear();
    }

    /// FX_BUDGET's cut-off, once every CUT_EVERY: the view distance of the budget's nearest shown elements (sky
    /// ones apart), from each element's depth as last updated (left-out ones included); none when they fit.
    fn set_cut(&mut self, fx: &Effects, n: usize) {
        let budget = FX_BUDGET.load(std::sync::atomic::Ordering::Relaxed);
        if budget == 0 {
            self.cut = f32::INFINITY;
            return;
        }
        if self.cut_at.is_some_and(|t| t.elapsed() < CUT_EVERY) {
            return;
        }
        self.cut_at = Some(Instant::now());
        let mut depths: Vec<f32> = (0..n)
            .filter(|&i| {
                let o = i * OUT_WORDS;
                (self.outs[o + 23] >= 0.5 || self.culled.get(i).copied().unwrap_or(false))
                    && self.el.get(i * w::WORDS + w::FLAGS).is_some_and(|&f| f & SKY_FLAG == 0)
                    && !is_mesh(fx, i)
            })
            .map(|i| -self.outs[i * OUT_WORDS + 14])
            .filter(|d| d.is_finite())
            .collect();
        self.cut = if depths.len() <= budget {
            f32::INFINITY
        } else {
            let (_, d, _) = depths.select_nth_unstable_by(budget, |a, b| a.total_cmp(b));
            // Never nearer than 10: what is close stays whatever the count.
            d.max(10.0)
        };
    }

    /// Variant `v`'s program in use (switched only when it changes) with the draw's uniforms.
    /// Program `v` with `u`; `last` holds each program's uniforms as last set (a program keeps its own), so a draw
    /// with the same ones sets none (vitaGL's uniform calls, a few per draw, added up on the console).
    /// The distortions' scene copy: the scene so far into the half-size level, then halved twice more (each blit a
    /// GPU draw, in order), and the scene target bound again with the effects pass's state. False when the copy
    /// targets could not be made.
    /// This frame's damage numbers over everything drawn so far (World::draw_hud calls it after the name plates and
    /// windows, before the menus): no depth test (user: over name plates, models and effects), each in its own
    /// blend; then the GL state the HUD expects.
    pub fn draw_damage_numbers(&mut self) {
        let Some((tex, _)) = self.dmgnum else {
            self.dmg_draws.clear();
            self.dmg_verts.clear();
            return;
        };
        if self.dmg_draws.is_empty() {
            self.dmg_verts.clear();
            return;
        }
        let draws = std::mem::take(&mut self.dmg_draws);
        let id = Mat4::IDENTITY.to_cols_array();
        let mut cur = DAMV;
        let mut last: [Option<Uniforms>; PROGS] = [None; PROGS];
        let st = std::mem::size_of::<V>() as GLsizei;
        unsafe {
            glDisable(GL_DEPTH_TEST);
            glDepthMask(GL_FALSE);
            glDisable(GL_CULL_FACE);
            glUseProgram(self.progs[DAMV].prog);
            glUniformMatrix4fv(self.progs[DAMV].u_proj, 1, GL_FALSE, id.as_ptr());
            for i in 0..3 {
                glEnableVertexAttribArray(i);
            }
            glBindBuffer(GL_ARRAY_BUFFER, 0);
            glBindTexture(GL_TEXTURE_2D, tex);
            let base = self.dmg_verts.as_ptr().cast::<u8>();
            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
        }
        for (first, count, class, u) in &draws {
            set_blend(*class, false);
            self.prep(DAMV, &mut cur, u, &mut last);
            unsafe { glDrawArrays(GL_TRIANGLES, *first as GLint, *count as GLsizei) };
        }
        // Depth writes back on: the next frame's depth clear needs them (left off, the scene's depth was never
        // cleared and our character showed as a flat silhouette of the clear colour, console run 328 shots 10-13).
        unsafe {
            glDepthMask(GL_TRUE);
            glBlendEquation(GL_FUNC_ADD);
            glEnable(GL_BLEND);
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        }
        self.dmg_verts.clear();
        self.dmg_draws = draws;
        self.dmg_draws.clear();
    }

    /// The damage number glyph sheet (RGBA, w x h) and its glyph table.
    pub fn set_dmgnum(&mut self, w: u32, h: u32, rgba: &[u8], glyphs: [[f32; 4]; 22]) {
        let mut t = 0;
        unsafe {
            glGenTextures(1, &mut t);
            glBindTexture(GL_TEXTURE_2D, t);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            glTexImage2D(
                GL_TEXTURE_2D,
                0,
                GL_RGBA as GLint,
                w as GLsizei,
                h as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                rgba.as_ptr().cast(),
            );
        }
        self.dmgnum = Some((t, glyphs));
    }

    /// FUN_1006b350's visibility count, here by sight lines (FLARE_EVERY / FLARE_REACH): each shown flare's light
    /// (its parent's translation as a direction from the eye x 65535, else its own position) projected to the screen
    /// (W x H, 1 / |w|), and vis = 4 x 64 x (lines reaching the sky) / 9. Run after `update`.
    pub fn flare_step(&mut self, fx: &Effects, f: &Frame, blocked: &dyn Fn(Vec3, Vec3, f32, &mut u32) -> bool) {
        self.flare_out.clear();
        self.flare_rays = (0, 0);
        let t0 = std::time::Instant::now();
        self.flare_tick = self.flare_tick.wrapping_add(1);
        let fovy = 2.0 * (192.0 / f.focal.max(1.0)).atan();
        let proj = glam::camera::rh::proj::opengl::perspective(fovy, W as f32 / H as f32, 0.1, 1000.0);
        let (w, h) = (W as f32, H as f32);
        let inv_rot = f.view_rot.inverse();
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        let mut used = Vec::new();
        for e in 0..n {
            let Some(c) = fx.elems[e].as_ref() else { continue };
            let Draw::Sprite(id) = c.draw else { continue };
            if !self.sprite_gl.get(id as usize).copied().flatten().is_some_and(|s| s.1) {
                continue;
            }
            if self.outs[e * OUT_WORDS + 23] < 0.5 {
                continue;
            }
            let eb = e * w::WORDS;
            let parent = self.el[eb + w::PARENT];
            let sf = |k: usize| f32::from_bits(self.slots[parent as usize * crate::fx::elem::SLOT_WORDS + k]);
            let has = parent != crate::fx::elem::NONE
                && self
                    .slots
                    .get(parent as usize * crate::fx::elem::SLOT_WORDS + crate::fx::elem::slot::HAS_MATRIX)
                    .is_some_and(|&v| v != 0);
            let dv = if has {
                (Vec3::new(sf(12), sf(13), sf(14)) - f.eye).normalize_or_zero() * 65535.0
            } else {
                Vec3::new(
                    f32::from_bits(self.el[eb + w::POS]),
                    f32::from_bits(self.el[eb + w::POS + 1]),
                    f32::from_bits(self.el[eb + w::POS + 2]),
                )
            };
            let v = f.view_rot.transform_vector3(dv);
            let cl = proj * v.extend(1.0);
            if cl.w < 0.0 {
                continue;
            }
            let k = if cl.w == 0.0 { 1.0 } else { 1.0 / cl.w.abs() };
            let (sx, sy) = ((cl.x * k + 1.0) * w / 2.0, (1.0 - cl.y * k) * h / 2.0);
            let key = if has { parent } else { u32::MAX - e as u32 };
            used.push(key);
            let seen = self.flare_seen.entry(key).or_default();
            if self.flare_tick % FLARE_EVERY == 0 {
                let i = seen.next;
                seen.next = (i + 1) % 9;
                let px = sx + (i % 3) as f32 * (w / 32.0) * (2.0 / 3.0) - (w / 32.0) * (2.0 / 3.0);
                let py = sy + (i / 3) as f32 * (h / 32.0) * (2.0 / 3.0) - (h / 32.0) * (2.0 / 3.0);
                seen.sky[i] = if px < 0.0 || py < 0.0 || px >= w || py >= h {
                    false
                } else {
                    let (nx, ny) = (px / w * 2.0 - 1.0, 1.0 - py / h * 2.0);
                    let d = inv_rot
                        .transform_vector3(Vec3::new(nx / proj.x_axis.x, ny / proj.y_axis.y, -1.0))
                        .normalize_or_zero();
                    let reach = f.draw_distance.clamp(50.0, FLARE_REACH);
                    self.flare_rays.0 += 1;
                    !blocked(f.eye, f.eye + d * reach, 0.0, &mut seen.hints[i])
                };
            }
            let sky = seen.sky.iter().filter(|&&s| s).count() as f32;
            self.flare_out.insert(e, [sx, sy, (4.0 * 64.0 * sky / 9.0).floor()]);
        }
        self.flare_seen.retain(|k, _| used.contains(k));
        self.flare_rays.1 = t0.elapsed().as_micros() as u32;
    }

    /// The scene so far into the copy's levels through `upto` (each from the one above it); `fresh` starts a new
    /// copy, else only the levels the current one lacks are made.
    fn copy_scene(&mut self, fb: GLuint, sw: i32, sh: i32, upto: usize, fresh: bool) -> bool {
        if self.dist_copy.is_none() {
            let levels: Option<Vec<GpTarget>> =
                (0..DIST_LEVELS).map(|l| GpTarget::sized(DIST_W >> l, DIST_H >> l, GL_MIRRORED_REPEAT)).collect();
            self.dist_copy = Some(levels);
        }
        let Some(Some(cp)) = self.dist_copy.as_ref() else { return false };
        let from = if fresh { 0 } else { self.dist_have };
        if from > upto {
            return true;
        }
        unsafe {
            for l in from..=upto.min(cp.len() - 1) {
                let (src, w0, h0) =
                    if l == 0 { (fb, sw, sh) } else { (cp[l - 1].fbo, DIST_W >> (l - 1), DIST_H >> (l - 1)) };
                let (w1, h1) = (DIST_W >> l, DIST_H >> l);
                glBindFramebuffer(GL_READ_FRAMEBUFFER, src);
                glBindFramebuffer(GL_DRAW_FRAMEBUFFER, cp[l].fbo);
                glBlitFramebuffer(0, 0, w0, h0, 0, 0, w1, h1, GL_COLOR_BUFFER_BIT, GL_LINEAR as GLenum);
            }
            glBindFramebuffer(GL_FRAMEBUFFER, fb);
            glViewport(0, 0, sw, sh);
            glEnable(GL_DEPTH_TEST);
            glDepthFunc(GL_LEQUAL);
            glDisable(GL_CULL_FACE);
            glEnable(GL_POLYGON_OFFSET_FILL);
            glPolygonOffset(-15.0, -15.0);
        }
        self.dist_have = upto.min(DIST_LEVELS - 1) + 1;
        true
    }

    fn prep(&self, v: usize, cur: &mut usize, u: &Uniforms, last: &mut [Option<Uniforms>; PROGS]) {
        let (vonly, mode, fog) = (u.sw[0], u.sw[1], u.sw[2]);
        let is = |m: f32| (mode - m).abs() < 0.5;
        let base = v;
        let v = if v == 2 && (is(100.0) || vonly > 0.5) { ORDER1 } else { v };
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
            let z = match base {
                0 => is(73.0) as u32 as f32,
                1 => {
                    if is(68.0) {
                        2.0
                    } else {
                        4.0
                    }
                }
                4 | 5 | DAMV => is(64.0) as u32 as f32,
                _ => 0.0,
            };
            glUniform4f(p.u_sw, 0.0, (vonly > 0.5) as u32 as f32, z, 0.0);
            glUniform2f(p.u_fogk, (fog > 0.5) as u32 as f32, if fog > 1.5 { 0.0 } else { 1.0 });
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
            match Layer::new(LW, LH) {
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

    /// The late layer (MODEL GLOWS), made if not yet; false when it can't be (model glows then go to the first one).
    fn ensure_late(&mut self) -> bool {
        let (w, h) =
            if LATE_SIXTEENTH.load(std::sync::atomic::Ordering::Relaxed) { (LW / 2, LH / 2) } else { (LW, LH) };
        if self.late.as_ref().is_some_and(|l| (l.w, l.h) != (w, h)) {
            self.late = None;
        }
        if self.late.is_none() && !self.late_failed {
            match Layer::new(w, h) {
                Ok(l) => {
                    log::info!("model glow layer: {w} x {h} target made");
                    self.late = Some(l);
                }
                Err(e) => {
                    log::warn!("model glow layer not made: {e:#}");
                    self.late_failed = true;
                }
            }
        }
        self.late.is_some()
    }

    fn late_in_use(&self) -> bool {
        self.late_now
    }

    /// Whether element `c` comes from a model's own generators (Owner::Actor at the root of its owner chain).
    fn model_owned(fx: &Effects, c: &crate::fx::ElemCpu) -> bool {
        Self::model_owner(fx, c).is_some()
    }

    /// The actor whose model's generators element `c` comes from (Owner::Actor at the root of its owner chain).
    fn model_owner(fx: &Effects, c: &crate::fx::ElemCpu) -> Option<u32> {
        let mut at = c.inst;
        for _ in 0..8 {
            match fx.insts.get(at).and_then(|x| x.as_ref()).map(|x| x.owner) {
                Some(Owner::Actor(id)) => return Some(id),
                Some(Owner::Element(e)) => at = fx.elems.get(e).and_then(|c| c.as_ref())?.inst,
                _ => return None,
            }
        }
        None
    }

    /// The actors whose model glows are in the late layer this frame: World::draw_actors draws them, then
    /// `composite_late`, then everyone else (MODEL GLOWS).
    pub fn late_owners(&self) -> &[(u32, Vec3, Vec3)] {
        if self.late_in > 0 && self.layer_ready { &self.owners } else { &[] }
    }

    /// The late layer laid on: after the models that own its glows (the conflux's crystal under its haze), before
    /// the other characters (a character in front of a conflux is not tinted: console run 118 shot 1).
    pub fn composite_late(&mut self) {
        if self.late_in > 0 && self.layer_ready && !self.late_done {
            let t0 = Instant::now();
            if let Some(l) = self.late.as_ref() {
                Self::lay_on(l);
                self.stats.draws += 1;
            }
            self.late_done = true;
            self.stats.draw_us += t0.elapsed().as_micros() as u64;
        }
    }

    /// The weather's precipitation into the quarter-resolution layer, BEFORE the frame starts (render::begin_frame):
    /// the layer needs nothing of the scene, and drawing it here keeps the frame's own scene in one piece (run 063:
    /// switching to the layer after the scenery and back cost 8-10 ms of CPU waiting in Valkurm). Then `draw` with
    /// `lowres` leaves those elements out and lays the layer over the rest. False if the layer can't be made.
    /// `weather` / `near`: the precipitation, the near shells (NEAR_LAYER) go to the layer. False too when nothing
    /// went in (no composite then: it is a full-screen blend).
    pub fn draw_layer(
        &mut self,
        fx: &Effects,
        proj: &Mat4,
        fog_color: [f32; 3],
        fog: [f32; 2],
        weather: bool,
        near: bool,
        seen: &dyn Fn(Vec3, f32, &mut u32) -> bool,
        walls: bool,
        view_inv: &Mat4,
        front_max: f32,
    ) -> bool {
        self.stats.reset_draw();
        self.pick_glows(fx, seen, walls, proj, view_inv, front_max);
        self.lay = (weather, near);
        self.near_in = 0;
        self.composited = false;
        // Nothing for the layers (no falling / blowing weather, no glow or near shell picked): no clear, no pass
        // (console run 133, the grotto with 0 in the layer: ~1 ms a frame).
        if !weather && !self.glow.iter().any(|&g| g) {
            self.late_now = false;
            self.late_in = 0;
            self.layer_ready = false;
            return false;
        }
        if !self.ensure_layer() {
            return false;
        }
        self.late_done = false;
        self.late_now = (self.model_glows > 0 || self.fronts > 0) && self.ensure_late();
        let late_now = self.late_now;
        self.late_in = 0;
        for target in [1u8, 2] {
            let l = if target == 2 {
                if !late_now {
                    continue;
                }
                self.late.as_ref()
            } else {
                self.layer.as_ref()
            };
            let Some(l) = l else { continue };
            let before = self.stats.layered;
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, l.fbo);
                glViewport(0, 0, l.w, l.h);
                glClearColor(0.0, 0.0, 0.0, 0.0);
                glClear(GL_COLOR_BUFFER_BIT);
                glDisable(GL_DEPTH_TEST);
            }
            self.target = target;
            self.pass(fx, proj, fog_color, fog, true, true);
            self.target = 0;
            if target == 2 {
                self.late_in = self.stats.layered - before;
            }
        }
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glViewport(0, 0, W, H);
            glEnable(GL_DEPTH_TEST);
        }
        self.layer_ready = self.stats.layered > 0;
        self.layer_ready
    }

    /// FUN_10040e70 steps 2-4 for this frame's ground projections, BEFORE render::begin_frame (as draw_layer: no
    /// target switch inside the scene): each one's mesh with its local matrix only (out words 32..40, no
    /// translation), scaled 0.25, seen from 2 above looking down through the scene's projection (effects.wgsl
    /// vs_mesh_rt), into an image of its own, cleared to 0, in the element's own blend and stages. No depth in the
    /// image (the desktop clears one and writes it under flag 0x1000; a projection's mesh is a flat pattern).
    pub fn draw_ground(&mut self, fx: &Effects, proj: &Mat4) {
        self.gp_slot.clear();
        self.stats.ground = [0, 0];
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        let mut cands: Vec<(f32, usize)> = Vec::new();
        for (e, c) in fx.elems.iter().enumerate().take(n) {
            let Some(c) = c.as_ref() else { continue };
            if !matches!(c.draw, Draw::GroundProj(_)) || c.gp.as_ref().is_none_or(|g| g.verts.is_empty()) {
                continue;
            }
            let o = e * OUT_WORDS;
            if self.outs[o + 23] < 0.5 || self.culled.get(e).copied().unwrap_or(false) {
                continue;
            }
            let at = Vec3::new(self.outs[o + 25], self.outs[o + 26], self.outs[o + 27]);
            cands.push((self.gp_view.transform_point3(at).length(), e));
        }
        if cands.is_empty() {
            return;
        }
        cands.sort_by(|a, b| a.0.total_cmp(&b.0));
        cands.truncate(GP_MAX);
        while self.gp_targets.len() < cands.len() {
            match GpTarget::new() {
                Some(t) => self.gp_targets.push(t),
                None => break,
            }
        }
        let pc = proj.to_cols_array();
        unsafe {
            for p in &self.progs {
                glUseProgram(p.prog);
                glUniformMatrix4fv(p.u_proj, 1, GL_FALSE, pc.as_ptr());
            }
            glDisable(GL_DEPTH_TEST);
            glDepthMask(GL_FALSE);
            glDisable(GL_CULL_FACE);
            glDisable(GL_POLYGON_OFFSET_FILL);
            glEnableVertexAttribArray(0);
            glEnableVertexAttribArray(1);
            glEnableVertexAttribArray(2);
            glDisableVertexAttribArray(3);
            glDisableVertexAttribArray(4);
        }
        let mut cur = usize::MAX;
        let mut last_u: [Option<Uniforms>; PROGS] = [None; PROGS];
        for (k, &(_, e)) in cands.iter().enumerate().take(self.gp_targets.len()) {
            let Some(Draw::GroundProj(id)) = fx.elems[e].as_ref().map(|c| c.draw) else { continue };
            let Some(Some(m)) = self.meshes.get(id as usize) else { continue };
            let o = e * OUT_WORDS;
            let out = &self.outs[o..o + OUT_WORDS];
            // vp = (-q.x, -q.z, -2 - q.y), q = 0.25 x l3 x pos (l3's columns in out 32..40).
            let col = |j: usize| Vec3::new(out[32 + 3 * j], out[33 + 3 * j], out[34 + 3 * j]) * 0.25;
            let c3 = |v: Vec3| glam::Vec4::new(-v.x, -v.z, -v.y, 0.0);
            let mv = Mat4::from_cols(c3(col(0)), c3(col(1)), c3(col(2)), glam::Vec4::new(0.0, 0.0, -2.0, 1.0));
            let eb = e * w::WORDS;
            let flags = self.el[eb + w::FLAGS];
            let mode = self.el[eb + w::BLEND] & 0xff;
            let mut tf = [out[16], out[17], out[18], out[19]];
            let vonly = if flags & 0x1000_0000 != 0 { 1.0 } else { 0.0 };
            let mut u = Uniforms {
                mv: mv.to_cols_array(),
                uv: [out[20], out[21]],
                zfix: [0.0; 4],
                tf,
                sw: [vonly, mode as f32, 0.0],
            };
            let class = blend_class(mode, !m.mmb).unwrap_or(2);
            let t = &self.gp_targets[k];
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, t.fbo);
                glViewport(0, 0, GP_SIZE, GP_SIZE);
                glClearColor(0.0, 0.0, 0.0, 0.0);
                glClear(GL_COLOR_BUFFER_BIT);
                glBindBuffer(GL_ARRAY_BUFFER, m.vbo);
                let st = std::mem::size_of::<V>() as GLsizei;
                glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, std::ptr::null());
                glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, 24 as *const _);
                glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, 28 as *const _);
            }
            set_blend(class, false);
            for &(tex, first, count) in &m.groups {
                let variant = if m.mmb { 2 } else { 0 } + tex.is_none() as u32;
                if variant <= 1 && mode == 0x44 && tf[3] > 126.0 / 255.0 {
                    tf[3] = 1.0;
                }
                u.tf = tf;
                self.prep(variant as usize, &mut cur, &u, &mut last_u);
                unsafe {
                    glBindTexture(GL_TEXTURE_2D, tex.unwrap_or(self.white));
                    glDrawArrays(GL_TRIANGLES, first, count);
                }
            }
            self.gp_slot.insert(e as u32, k);
            self.stats.ground[0] += 1;
        }
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glViewport(0, 0, W, H);
            glEnable(GL_DEPTH_TEST);
            glDepthMask(GL_TRUE);
            glDisable(GL_BLEND);
        }
    }

    /// The drawn elements back to front, after the scenery and characters (depth tested, no culling). `lowres`: the
    /// weather's precipitation was drawn by `draw_layer` this frame: left out here, the layer laid over the rest.
    pub fn draw(&mut self, fx: &Effects, proj: &Mat4, fog_color: [f32; 3], fog: [f32; 2], lowres: bool) {
        let lowres = lowres && std::mem::take(&mut self.layer_ready);
        if !lowres {
            self.stats.reset_draw();
        }
        self.pass(fx, proj, fog_color, fog, false, lowres);
        if lowres && !std::mem::take(&mut self.composited) {
            self.composite();
        }
        // MODEL GLOWS: World::draw_actors lays the late layer on between the owners and the rest; if it didn't (no
        // owner drawn), now.
        if lowres && self.late_in > 0 && !self.late_done {
            self.layer_ready = true;
            self.composite_late();
            self.layer_ready = false;
        }
    }

    /// With near shells in the layer (Al'Taieu's haze sheets): the layer laid over the frame now, after the scenery and
    /// before the characters. The layer has no depth, and laid on last it covered our character and the grotto's puddles
    /// went over his legs (console run 092): drawn first, the characters cover it, as the shells' own depth test does
    /// at full size when they lie behind us. Characters beyond a sheet miss its tint. Weather only: `draw` lays it on
    /// last, over everything, as before.
    pub fn composite_early(&mut self) {
        if self.layer_ready && self.near_in > 0 {
            self.composite();
            self.composited = true;
        }
    }

    /// The layer laid over the frame (premultiplied).
    fn composite(&mut self) {
        let t0 = Instant::now();
        if let Some(l) = self.layer.as_ref() {
            Self::lay_on(l);
            self.stats.draws += 1;
        }
        self.stats.draw_us += t0.elapsed().as_micros() as u64;
    }

    fn lay_on(l: &Layer) {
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
        // Retail draws every effect with D3DRS_ZBIAS 15 (FUN_10045950; the desktop: render/effects.rs ZBIAS, Wine's
        // d3d8 mapping glPolygonOffset(-15, -15)). Its slope term keeps the overlays laid on the scenery in front at
        // grazing views, which OVERLAY_NUDGE alone did not: Nashmau's covered-path overlays `ft01` / `fu01` (copies
        // of the frame and floor, meshes f_f1 / f_f2) lost to the floor in hard-edged patches that came and went
        // with the camera (console runs 208-211; read as dark shadows).
        unsafe {
            glEnable(GL_POLYGON_OFFSET_FILL);
            glPolygonOffset(-15.0, -15.0);
        }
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
        let mut last_u: [Option<Uniforms>; PROGS] = [None; PROGS];
        // Sprite elements in a row with the same texture, blend and stage switches go out as ONE draw
        // (BATCHED): the Sea Serpent Grotto's glows are ~550 sprite elements a frame on a few sprites (console run
        // 075: effects draw 10.6 ms, a draw each). Anything else drawn flushes the batches first, so the order holds.
        // While every pending sprite adds or subtracts (blend classes 2 / 4, no depth write: the result does not
        // depend on their order), one batch is kept per key, since such runs interleave sprites (grotto: kik? on
        // sprite 0, kic? on 1, in turns of five); any other blend keeps a single batch of consecutive elements.
        let mut pool = std::mem::take(&mut self.batch);
        let mut npend = 0usize;
        // Every pending batch commutes (additive / subtractive), and the slot the last sprite went to: a sprite's
        // batch was found by scanning every pending one twice (the grotto: ~60 pending).
        let mut pend_commute = true;
        let mut last_slot = usize::MAX;
        let mut batches = 0;
        let commutes = |class: usize| matches!(class, 2 | 4);
        let mut split = [0u64; 5];
        let mut meshes = 0usize;
        // CMoDist: a distortion shown this pass, and the scene copied for them.
        let (mut dist_seen, mut dist_copied) = (false, false);
        if !in_layer {
            self.stats.dist = [0; 3];
            self.stats.dist_levels = [0; DIST_LEVELS];
            self.stats.dist_kinds = [0; 5];
        }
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
                pend_commute = true;
                if let Some(t) = tf0 {
                    split[3] += t.elapsed().as_micros() as u64;
                }
            };
        }
        let n = fx.elems.len().min(self.outs.len() / OUT_WORDS);
        // Only what this frame's update shows (out word 23), before the sort: same order as sorting all.
        let outs = &self.outs;
        let t_sort = Instant::now();
        let culled = &self.culled;
        let hide = FX_HIDE.lock().map(|h| h.clone()).unwrap_or_default();
        let side = FX_HIDE_SIDE.load(std::sync::atomic::Ordering::Relaxed);
        let hidden = |e: usize| {
            let o = e * OUT_WORDS;
            let (z, d) = outs.get(o + 12..o + 15).map_or((0.0, 0.0), |p| (p[2], Vec3::new(p[0], p[1], p[2]).length()));
            let side_ok = match side {
                1 => z > 0.0,
                2 => z <= 0.0,
                3 => d < 10.0,
                4 => d >= 10.0,
                _ => true,
            };
            side_ok
                && !hide.is_empty()
                && (hide.contains(&[b'*', 0, 0, 0])
                    || fx
                        .elems
                        .get(e)
                        .and_then(|c| c.as_ref())
                        .and_then(|c| fx.insts.get(c.inst)?.as_ref())
                        .is_some_and(|x| hide.iter().any(|h| h[..] == x.name[..])))
        };
        if self.order_made != self.order_gen {
            self.order = fx.draw_items_keyed_if(|e| {
                outs.get(e as usize * OUT_WORDS + 23).is_some_and(|&v| v >= 0.5)
                    && !culled.get(e as usize).copied().unwrap_or(false)
                    && !hidden(e as usize)
            });
            self.order_made = self.order_gen;
        }
        let items = std::mem::take(&mut self.order);
        // The sort alone; the pass's GL setup before it goes to "other".
        split[0] = t_sort.elapsed().as_micros() as u64;
        split[4] = (t_sort - t0).as_micros() as u64;
        let mut t_el = Instant::now();
        {
            // The time since the last element's start goes to that element's kind (1 mesh, 2 sprite, 4 other),
            // less the flushes it made (counted apart).
            let mut last_kind = 4usize;
            let mut flush_mark = 0u64;
            let overlays = OVERLAYS.load(std::sync::atomic::Ordering::Relaxed);
            for &(_, e) in &items {
                let now = Instant::now();
                split[last_kind] += ((now - t_el).as_micros() as u64).saturating_sub(split[3] - flush_mark);
                (t_el, flush_mark, last_kind) = (now, split[3], 4);
                if e & TRAIL_ITEM != 0 || e as usize >= n {
                    continue;
                }
                let Some(c) = fx.elems[e as usize].as_ref() else { continue };
                if !overlays && self.el[e as usize * w::WORDS + w::FLAGS] & 0x800_0000 != 0 {
                    continue;
                }
                // The weather's precipitation (retail's roofed test: flags 4 / 0x4000000, rain, snow, dust), not its sky
                // (flag 0x400000, sky ordering: clouds, sun, moon, stars, flares), which needs the scene's depth.
                let fl = self.el[e as usize * w::WORDS + w::FLAGS];
                let precip = fl & 0x400_0004 != 0
                    && fl & 0x40_0000 == 0
                    && matches!(
                        fx.insts.get(c.inst).and_then(|x| x.as_ref()).map(|x| x.owner),
                        Some(Owner::Weather(_))
                    );
                let o = e as usize * OUT_WORDS;
                if self.outs[o + 23] < 0.5 {
                    continue;
                }
                if lowres || in_layer {
                    // pick_glows' picks: big glows and near shells that nothing hides; model glows to the late layer.
                    let shell = self.lay.1 && self.glow.get(e as usize).copied().unwrap_or(false);
                    let to = if self.lay.0 && precip {
                        1
                    } else if shell {
                        let front = self.front.get(e as usize).copied().unwrap_or(false);
                        if self.late_in_use() && (front || Self::model_owned(fx, c)) { 2 } else { 1 }
                    } else {
                        0
                    };
                    if to != self.target {
                        continue;
                    }
                    self.near_in += (in_layer && shell) as usize;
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
                // A sprite's texture and flare flag (sprite_gl; looked up the old way if it is missing).
                let sprite = match c.draw {
                    Draw::Sprite(id) => Some(self.sprite_gl.get(id as usize).copied().flatten().unwrap_or_else(|| {
                        let r = fx.reg.sprites[id as usize];
                        let tex = fx.reg.libs[r.0].sprites.get(&r.1).and_then(|s| s.texture);
                        (
                            tex.and_then(|t| self.textures.get(&t).copied()).unwrap_or(self.white),
                            fx.reg.sprite_is_flare(id),
                        )
                    })),
                    _ => None,
                };
                let batchable = c.parts.is_none() && sprite.is_some_and(|s| !s.1);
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
                        // LIT MESHES (flag 0x10000, effects.wgsl fx_lit: D3D8 fixed function, COLORVERTEX, one
                        // directional light): sat(Cv x (ambient + light x max(N.L, 0))), N through the model-view's
                        // inverse transpose unnormalised, L = out words 37..39. Lit on the CPU into client-side
                        // arrays (few such meshes: Nashmau / Whitegate's covered-path overlays ft01 / fu01, ~420
                        // vertices; unlit they drew at full brightness, a glowing floor under a roof at night: user,
                        // console run 214 shot 5).
                        // N.L with N through the model-view's inverse transpose (unnormalised) = n . (IT^T (-L)):
                        // one mesh-space vector q per element, the same while the element and the light hold still
                        // (the camera's rotation cancels), so the lit copy is cached per slot by q.
                        let lit = match self.light {
                            Some((_, col, amb)) if flags & 0x1_0000 != 0 => {
                                let mv = Mat4::from_cols_slice(&out[..16]);
                                let m3 = Mat3::from_mat4(mv);
                                let it = if m3.determinant() != 0.0 { m3.inverse().transpose() } else { Mat3::ZERO };
                                let q = it.transpose() * -Vec3::new(out[37], out[38], out[39]);
                                let a = crate::fx::elem::ambient_ref(amb);
                                let k = |v: f32| (v * 1024.0).round() as i32;
                                let key =
                                    [k(q.x), k(q.y), k(q.z), k(col.x), k(col.y), k(col.z), k(a.x), k(a.y), k(a.z)];
                                Some((q, col, a, key))
                            }
                            _ => None,
                        };
                        let lit_vbo = lit.and_then(|(q, col, a, key)| {
                            if let Some(&(mid, k, vbo)) = self.lit_vbos.get(&(e as usize)) {
                                if mid == id && k == key {
                                    return Some(vbo);
                                }
                            }
                            let (lib, node) = fx.reg.meshes[id as usize];
                            let src = fx.reg.libs[lib].meshes.get(&node)?;
                            let verts: Vec<V> = src
                                .verts
                                .iter()
                                .map(|v| {
                                    let s = a + col * Vec3::from(v.normal).dot(q).max(0.0);
                                    let c = |i: usize| {
                                        ((v.rgba[i] as f32 / 255.0 * s[i]).clamp(0.0, 1.0) * 255.0).round() as u8
                                    };
                                    V { pos: v.pos, normal: v.normal, rgba: [c(0), c(1), c(2), v.rgba[3]], uv: v.uv }
                                })
                                .collect();
                            let vbo = super::buffer(GL_ARRAY_BUFFER, as_bytes(&verts));
                            if let Some((_, _, old)) = self.lit_vbos.insert(e as usize, (id, key, vbo)) {
                                unsafe { glDeleteBuffers(1, &old) };
                            }
                            Some(vbo)
                        });
                        unsafe {
                            glBindBuffer(GL_ARRAY_BUFFER, lit_vbo.unwrap_or(m.vbo));
                            attribs();
                        }
                        for &(tex, first, count) in &m.groups {
                            let variant = if m.mmb { 2 } else { 0 } + tex.is_none() as u32;
                            if variant <= 1 && mode == 0x44 && tf[3] > 126.0 / 255.0 {
                                tf[3] = 1.0;
                            }
                            u.tf = tf;
                            u.sw[2] = fog_on(variant);
                            let t = tex.unwrap_or(self.white);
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
                    Draw::Sprite(_) if sprite.is_some_and(|s| !s.1) => {
                        let t = sprite.map_or(self.white, |s| s.0);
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
                                let all_commute = commutes(class) && pend_commute;
                                let found = if all_commute {
                                    if last_slot < npend && pool[last_slot].0 == key {
                                        Some(last_slot)
                                    } else {
                                        pool[..npend].iter().position(|b| b.0 == key)
                                    }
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
                                        pend_commute &= commutes(class);
                                        npend += 1;
                                        npend - 1
                                    }
                                };
                                last_slot = slot;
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
                    // FUN_10182700: the collision's decal faces around the element (world points, drawn in view
                    // space from client-side arrays), colour 0x80808080, uv (world xz - its xz) x 0.1 + 0.5 over its
                    // image (CLAMP; v turned for GL's bottom-up images), op 0x43's blend, the image draw's TFACTOR.
                    Draw::GroundProj(_) => {
                        let (Some(&k), Some(gp)) =
                            (self.gp_slot.get(&e), c.gp.as_ref().filter(|g| !g.verts.is_empty()))
                        else {
                            continue;
                        };
                        let Some(img) = self.gp_targets.get(k).map(|t| t.tex) else { continue };
                        let cl = blend_class(gp.blend as u32, false).unwrap_or(class);
                        if mode == 0x44 && tf[3] > 126.0 / 255.0 {
                            tf[3] = 1.0;
                        }
                        if invisible(cl, &tf) {
                            clear += 1;
                            continue;
                        }
                        if cl != set_class {
                            set_blend(cl, in_layer);
                            set_class = cl;
                        }
                        if zwrite != Some(z) {
                            unsafe { glDepthMask(if z { GL_TRUE } else { GL_FALSE }) };
                            zwrite = Some(z);
                        }
                        let (cx, cz) = (out[25], out[27]);
                        let view = self.gp_view;
                        self.gp_verts.clear();
                        self.gp_verts.extend(gp.verts.iter().map(|p| V {
                            pos: view.transform_point3(*p).to_array(),
                            normal: [0.0; 3],
                            rgba: [128, 128, 128, 128],
                            uv: [(p.x - cx) * 0.1 + 0.5, 0.5 - (p.z - cz) * 0.1],
                        }));
                        u.mv = Mat4::IDENTITY.to_cols_array();
                        u.uv = [0.0; 2];
                        u.tf = tf;
                        u.sw[2] = fog_on(0);
                        self.prep(GROUND, &mut cur, &u, &mut last_u);
                        let base = self.gp_verts.as_ptr().cast::<u8>();
                        let st = std::mem::size_of::<V>() as GLsizei;
                        unsafe {
                            glBindTexture(GL_TEXTURE_2D, img);
                            glBindBuffer(GL_ARRAY_BUFFER, 0);
                            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                            glDrawArrays(GL_TRIANGLES, 0, self.gp_verts.len() as i32);
                        }
                        draws += 1;
                        drawn += 1;
                        self.stats.ground[1] += 1;
                    }
                    // CMoD3bElem (effects.wgsl vs_morph): the D3b's corners blended on the CPU (morph_corner), the
                    // colour doubled (clamped) and, on a lit element (flag 0x10000), lit as a lit mesh's; drawn with
                    // the D3m program (its stages are the D3b's: texture x diffuse x 2, x TFACTOR x 2, alpha x 4,
                    // fog), mode 0x49's white switch off. Not done: the alpha test (res byte 2 bit 7, GREATER 0x60).
                    Draw::Morph(id) => {
                        let Some(m) = fx.reg.morph_data_of(id) else { continue };
                        class = blend_class(mode, false).unwrap_or(class);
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
                        let light = match self.light {
                            Some((_, col, amb)) if flags & 0x1_0000 != 0 => {
                                let m3 = Mat3::from_mat4(Mat4::from_cols_slice(&out[..16]));
                                let it = if m3.determinant() != 0.0 { m3.inverse().transpose() } else { Mat3::ZERO };
                                let q = it.transpose() * -Vec3::new(out[37], out[38], out[39]);
                                Some((q, col, crate::fx::elem::ambient_ref(amb)))
                            }
                            _ => None,
                        };
                        self.gp_verts.clear();
                        for k in 0..(m.t as usize * 3).min(m.corners.len()) {
                            let (pos, normal, rgba, uv) = morph_corner(m, out, k);
                            let c = |i: usize| (2.0 * rgba[i] as f32 / 255.0).min(1.0);
                            let s = light.map_or(Vec3::ONE, |(q, col, a)| a + col * normal.dot(q).max(0.0));
                            let lit = |i: usize| ((c(i) * s[i]).clamp(0.0, 1.0) * 255.0).round() as u8;
                            self.gp_verts.push(V {
                                pos: pos.to_array(),
                                normal: normal.to_array(),
                                rgba: [lit(0), lit(1), lit(2), (c(3) * 255.0).round() as u8],
                                uv,
                            });
                        }
                        if self.gp_verts.is_empty() {
                            continue;
                        }
                        let img = m.texture.and_then(|t| self.textures.get(&t).copied()).unwrap_or(self.white);
                        u.mv = out[..16].try_into().unwrap();
                        u.tf = tf;
                        u.sw[0] = 0.0;
                        if mode == 0x49 {
                            u.sw[1] = 0.0;
                        }
                        u.sw[2] = fog_on(0);
                        self.prep(0, &mut cur, &u, &mut last_u);
                        let base = self.gp_verts.as_ptr().cast::<u8>();
                        let st = std::mem::size_of::<V>() as GLsizei;
                        unsafe {
                            glBindTexture(GL_TEXTURE_2D, img);
                            glBindBuffer(GL_ARRAY_BUFFER, 0);
                            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                            glDrawArrays(GL_TRIANGLES, 0, self.gp_verts.len() as i32);
                        }
                        draws += 1;
                        drawn += 1;
                        layered += in_layer as usize;
                        self.stats.morphs += 1;
                    }
                    // THE DISTORTIONS sample a copy of the scene so far (render::KEEP_DEPTH keeps the scene's depth
                    // across the copy's scene break; asked for the next frame when one is shown). The copy is made
                    // ONCE a frame at the first one (half size, halved twice more): a distortion does not see the ones
                    // drawn before it this frame (retail and the desktop copy before each). Colour 2 x diffuse x copy,
                    // alpha diffuse a x 0x80 x 4 (effects.wgsl variants 9 / 12; DistModel's 11 folded into its
                    // vertex alpha).
                    // - FUN_100426f0 (CMoDist): a fan of the cross (centre and four tips through the element matrix)
                    //   shifted by (off, off) in view space, sampling the scene at the unshifted points; the centre
                    //   has the element colour, the tips 0x00808080; alpha blend.
                    // - FUN_10063c80 (CMoVuDist): the same fan n times, each over a new copy holding the last (the
                    //   shift compounds): VU_COPIES copies here, the offset scaled by n / copies.
                    // - FUN_10043320 (DistModel): the mesh's dist ranges unshifted, each vertex sampling the copy at
                    //   the screen point of pos + (off, off, 0) (model space), plus the UV scroll; the copy's colour,
                    //   alpha k x 0x80 x sat(2 x vertex a x tf a), k 2 for mode 0x44 else 4; the element's blend.
                    // - FUN_10043720 (DistRing): a closed S-gon strip per ring pair, each vertex sampling the copy at
                    //   its screen point; ring colour per byte x the faded element colour >> 7 (wrapping).
                    // DistModel / DistRing sample retail's whole-scene 256 x 256 squeeze: the quarter-size level.
                    Draw::Dist | Draw::VuDist(..) | Draw::DistModel(_) | Draw::DistRing | Draw::DistMorph(_)
                        if !in_layer =>
                    {
                        dist_seen = true;
                        let (fb, sw, sh, kept) = super::scene_target_now();
                        if !kept {
                            self.stats.dist[2] += 1;
                            continue;
                        }
                        let kind = match c.draw {
                            Draw::Dist => 0,
                            Draw::VuDist(..) => 1,
                            Draw::DistModel(_) => 2,
                            Draw::DistRing => 3,
                            _ => 4,
                        };
                        // DistModel / DistRing take the element's blend; the fans alpha.
                        let cl = if kind >= 2 { blend_class(mode, false).unwrap_or(class) } else { 1 };
                        if invisible(cl, &tf) {
                            clear += 1;
                            continue;
                        }
                        let off = f32::from_bits(self.el[eb + w::DIST_OFF]);
                        let n = match c.draw {
                            Draw::VuDist(n, weather) => vu_dist_count(n, weather, fx.weather_density).min(64),
                            _ => 1,
                        };
                        let copies = if kind == 1 { n.min(VU_COPIES) } else { 1 };
                        if copies == 0 {
                            continue;
                        }
                        let off = off * n as f32 / copies as f32;
                        let mv = Mat4::from_cols_slice(&out[..16]);
                        let screen = |p: Vec3| {
                            let c = *proj * p.extend(1.0);
                            let wc = if c.w == 0.0 { 1.0 } else { c.w.abs() };
                            [c.x / wc * 0.5 + 0.5, c.y / wc * 0.5 + 0.5]
                        };
                        self.gp_verts.clear();
                        let mut level = 1;
                        match c.draw {
                            Draw::DistModel(id) => {
                                let (lib, node) = fx.reg.meshes[id as usize];
                                let Some(m) = fx.reg.libs[lib].meshes.get(&node) else { continue };
                                let mut ta = tf[3];
                                if mode == 0x44 && ta >= 127.0 / 255.0 {
                                    ta = 1.0;
                                }
                                let k = if mode == 0x44 { 2.0 } else { 4.0 };
                                let scroll = [out[20], out[21]];
                                for r in &m.dist {
                                    for i in r.start as usize..(r.end as usize).min(m.verts.len()) {
                                        let v = &m.verts[i];
                                        let p = Vec3::from(v.pos);
                                        let s = screen(mv.transform_point3(p + Vec3::new(off, off, 0.0)));
                                        let a = k / 4.0 * (2.0 * v.rgba[3] as f32 / 255.0 * ta).clamp(0.0, 1.0);
                                        self.gp_verts.push(V {
                                            pos: mv.transform_point3(p).to_array(),
                                            normal: [0.0; 3],
                                            rgba: [128, 128, 128, (a * 255.0).round() as u8],
                                            uv: [s[0] + scroll[0], s[1] + scroll[1]],
                                        });
                                    }
                                }
                            }
                            // FUN_10043590 (vs_distmorph): the morph drawn shifted by (off, off, 0) in model space, each
                            // corner sampling the copy at the screen point of its unshifted position plus the UV
                            // scroll; the stages (copy x raw diffuse x 2, x TFACTOR x 2; alpha 0x80 x diffuse x 2,
                            // x TFACTOR x 4) folded into the vertex colour for the CMoDist program. Not done: the
                            // alpha test.
                            Draw::DistMorph(id) => {
                                let Some(m) = fx.reg.morph_data_of(id) else { continue };
                                let scroll = [out[20], out[21]];
                                for k in 0..(m.t as usize * 3).min(m.corners.len()) {
                                    let (p, _, rgba, _) = morph_corner(m, out, k);
                                    let s = screen(mv.transform_point3(p));
                                    let ch = |i: usize| (rgba[i] as f32 / 255.0 * 2.0 * tf[i]).clamp(0.0, 1.0);
                                    let da = (2.0 * 128.0 / 255.0 * rgba[3] as f32 / 255.0).clamp(0.0, 1.0);
                                    let a = (4.0 * da * tf[3]).clamp(0.0, 1.0) / (4.0 * 128.0 / 255.0);
                                    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                                    self.gp_verts.push(V {
                                        pos: mv.transform_point3(p + Vec3::new(off, off, 0.0)).to_array(),
                                        normal: [0.0; 3],
                                        rgba: [byte(ch(0)), byte(ch(1)), byte(ch(2)), byte(a)],
                                        uv: [s[0] + scroll[0], s[1] + scroll[1]],
                                    });
                                }
                            }
                            Draw::DistRing => {
                                let sr = self.el[eb + w::RING_SR];
                                let (segs, rings) = ((sr & 0xff) as usize, ((sr >> 8) & 0xff) as usize);
                                if segs == 0 || rings < 2 {
                                    continue;
                                }
                                let tfu = tf.map(|v| (v * 255.0).round() as u32);
                                let strip = |p: usize, j: usize| {
                                    let ang = ((j / 2) % segs) as f32 * std::f32::consts::TAU / segs as f32;
                                    let ring = (p + j % 2).min(3);
                                    let r = f32::from_bits(self.el[eb + w::RING_R + ring]);
                                    let vp = mv.transform_point3(Vec3::new(ang.sin() * r, ang.cos() * r, 0.0));
                                    let c = self.el[eb + w::RING_C + ring];
                                    let cb = [(c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff, c >> 24];
                                    V {
                                        pos: vp.to_array(),
                                        normal: [0.0; 3],
                                        rgba: std::array::from_fn(|i| ((cb[i] * tfu[i]) >> 7 & 0xff) as u8),
                                        uv: screen(vp),
                                    }
                                };
                                for p in 0..rings.min(4) - 1 {
                                    for t in 0..2 * segs {
                                        let tri = [strip(p, t), strip(p, t + 1), strip(p, t + 2)];
                                        self.gp_verts.extend(tri);
                                    }
                                }
                            }
                            _ => {
                                let cross = [Vec3::ZERO, Vec3::NEG_X, Vec3::NEG_Y, Vec3::X, Vec3::Y];
                                let centre = tf.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
                                let pts: [V; 5] = std::array::from_fn(|i| {
                                    let p = mv.transform_point3(cross[i]);
                                    V {
                                        pos: (p + Vec3::new(off, off, 0.0)).to_array(),
                                        normal: [0.0; 3],
                                        rgba: if i == 0 { centre } else { [128, 128, 128, 0] },
                                        uv: screen(p),
                                    }
                                });
                                // The box's extent in screen pixels -> the level whose texel (2, 4, 8 pixels) is
                                // nearest extent / 256 (the desktop's copy scale k = 255 / extent past 256).
                                let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                                for p in &pts {
                                    let q = [p.uv[0] * W as f32, p.uv[1] * H as f32];
                                    for k in 0..2 {
                                        lo[k] = lo[k].min(q[k]);
                                        hi[k] = hi[k].max(q[k]);
                                    }
                                }
                                let texel = (hi[0] - lo[0]).max(hi[1] - lo[1]) / 256.0;
                                level = if texel < 2.83 {
                                    0
                                } else if texel < 5.66 {
                                    1
                                } else {
                                    2
                                };
                                for k in 0..4 {
                                    self.gp_verts.extend([pts[0], pts[k + 1], pts[(k + 1) % 4 + 1]]);
                                }
                            }
                        }
                        if self.gp_verts.is_empty() {
                            continue;
                        }
                        for i in 0..copies {
                            // The frame's copy for the first; a VuDist's repeats copy again (holding the last).
                            let fresh = !dist_copied || i > 0;
                            if fresh || self.dist_have <= level {
                                if !self.copy_scene(fb, sw, sh, level, fresh) {
                                    break;
                                }
                                dist_copied = true;
                                if fresh {
                                    self.stats.dist[0] += 1;
                                }
                                (set_class, zwrite, cur) = (usize::MAX, None, usize::MAX);
                            }
                            let Some(Some(cp)) = self.dist_copy.as_ref() else { break };
                            let img = cp[level].tex;
                            if set_class != cl {
                                set_blend(cl, false);
                                set_class = cl;
                            }
                            if zwrite != Some(z) {
                                unsafe { glDepthMask(if z { GL_TRUE } else { GL_FALSE }) };
                                zwrite = Some(z);
                            }
                            u.mv = Mat4::IDENTITY.to_cols_array();
                            u.uv = [0.0; 2];
                            self.prep(DIST, &mut cur, &u, &mut last_u);
                            let base = self.gp_verts.as_ptr().cast::<u8>();
                            let st = std::mem::size_of::<V>() as GLsizei;
                            unsafe {
                                glBindTexture(GL_TEXTURE_2D, img);
                                // DistModel / DistMorph sample with WRAP (their UV scroll), the others MIRROR.
                                let wrap = if kind == 2 || kind == 4 { GL_REPEAT } else { GL_MIRRORED_REPEAT };
                                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, wrap);
                                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, wrap);
                                glBindBuffer(GL_ARRAY_BUFFER, 0);
                                glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                                glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                                glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                                glDrawArrays(GL_TRIANGLES, 0, self.gp_verts.len() as i32);
                            }
                            draws += 1;
                            self.stats.dist_levels[level] += 1;
                        }
                        drawn += 1;
                        self.stats.dist[1] += 1;
                        self.stats.dist_kinds[kind] += 1;
                    }
                    Draw::Dist | Draw::DistModel(_) | Draw::DistMorph(_) | Draw::VuDist(..) | Draw::DistRing => {
                        skipped[1] += 1
                    }
                    // RingProg (FUN_100555f0, effects.wgsl vs_ring): per ring pair p a strip of 2S + 2 vertices as
                    // triangles; strip pair q at angle 0 for q 0 and S, else (q - 1) 2 pi / S; even vertices on ring
                    // p, odd on p + 1, at (sin a r, cos a r, 0) with that ring's colour. Untextured, variant 3
                    // (colour diffuse x TFACTOR x 2, alpha x 4) with TFACTOR the RAW element colour (no fade).
                    Draw::Ring => {
                        let sr = self.el[eb + w::RING_SR];
                        let (segs, rings) = ((sr & 0xff) as usize, ((sr >> 8) & 0xff) as usize);
                        if segs == 0 || rings < 2 {
                            continue;
                        }
                        class = blend_class(mode, true).unwrap_or(class);
                        let c0 = self.el[eb + w::COLOR];
                        let tfr = [(c0 >> 16) & 0xff, (c0 >> 8) & 0xff, c0 & 0xff, c0 >> 24].map(|b| b as f32 / 255.0);
                        if invisible(class, &tfr) {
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
                        let mv = Mat4::from_cols_slice(&out[..16]);
                        let vert = |p: usize, j: usize| {
                            let q = j / 2;
                            let ang = if q == 0 || q == segs {
                                0.0
                            } else {
                                (q - 1) as f32 * std::f32::consts::TAU / segs as f32
                            };
                            let ring = (p + j % 2).min(3);
                            let rr = f32::from_bits(self.el[eb + w::RING_R + ring]);
                            let c = self.el[eb + w::RING_C + ring];
                            V {
                                pos: mv.transform_point3(Vec3::new(ang.sin() * rr, ang.cos() * rr, 0.0)).to_array(),
                                normal: [0.0; 3],
                                rgba: [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8],
                                uv: [0.0; 2],
                            }
                        };
                        self.gp_verts.clear();
                        for p in 0..rings.min(4) - 1 {
                            for tri in 0..2 * segs {
                                for k in 0..3 {
                                    let v = vert(p, tri + k);
                                    self.gp_verts.push(v);
                                }
                            }
                        }
                        u.mv = Mat4::IDENTITY.to_cols_array();
                        u.tf = tfr;
                        u.sw[2] = fog_on(3);
                        self.prep(3, &mut cur, &u, &mut last_u);
                        let base = self.gp_verts.as_ptr().cast::<u8>();
                        let st = std::mem::size_of::<V>() as GLsizei;
                        unsafe {
                            glBindTexture(GL_TEXTURE_2D, self.white);
                            glBindBuffer(GL_ARRAY_BUFFER, 0);
                            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                            glDrawArrays(GL_TRIANGLES, 0, self.gp_verts.len() as i32);
                        }
                        draws += 1;
                        drawn += 1;
                        layered += in_layer as usize;
                        self.stats.rings += 1;
                    }
                    // Lens flare (FUN_1003ddb0, effects.wgsl vs_flare): every group's quads in screen space along
                    // the line from the light (sx, sy) through the centre; file units W / 16 x H / 16 pixels; the
                    // group's t in normal.x; alpha x vis / 256; additive, no depth test. Then its glare
                    // (FUN_100125c0, vs_glare): g = max(0, 1 - 2/3 r) from the centre, f = g x 0.5 x (vis >> 3) / 128,
                    // the op 0x4b colour (else grey) x f added over the whole view.
                    Draw::Sprite(_) if sprite.is_some_and(|s| s.1) && !in_layer => {
                        let Some(&[sx, sy, vis]) = self.flare_out.get(&(e as usize)) else { continue };
                        if vis <= 0.0 {
                            continue;
                        }
                        let t = sprite.map_or(self.white, |s| s.0);
                        let fi = self.el[eb + w::SFRAMES] as usize;
                        let Some(&[first, quads]) = fx.reg.sprite_frame_table.get(fi) else { continue };
                        let (sw_, sh_) = (W as f32, H as f32);
                        self.gp_verts.clear();
                        for sv in fx.reg.sprite_verts.get(first as usize..(first + 6 * quads) as usize).unwrap_or(&[]) {
                            let (px, py, tt) = (f32::from_bits(sv[0]), f32::from_bits(sv[1]), f32::from_bits(sv[3]));
                            let x = px * sw_ / 16.0 + (sw_ - 2.0 * sx) * tt + sx;
                            let y = py * sh_ / 16.0 + (sh_ - 2.0 * sy) * tt + sy;
                            let mut rgba = sv[6].to_le_bytes();
                            rgba[3] = ((rgba[3] as u32 * vis as u32) >> 8).min(255) as u8;
                            self.gp_verts.push(V {
                                pos: [x / sw_ * 2.0 - 1.0, 1.0 - y / sh_ * 2.0, 0.5],
                                normal: [0.0; 3],
                                rgba,
                                uv: [f32::from_bits(sv[7]), f32::from_bits(sv[8])],
                            });
                        }
                        // The glare's triangle over the view.
                        let (hw, hh) = ((sw_ / 2.0).floor(), (sh_ / 2.0).floor());
                        let (nx, ny) = ((hw - sx) / hw, (hh - sy) / hh);
                        let g = (1.0 - (nx * nx + ny * ny).sqrt() * (2.0 / 3.0)).max(0.0);
                        let gf = g * 0.5 * (vis / 8.0).floor() / 128.0;
                        let gc = match self.el[eb + w::GLARE] {
                            0 => 0x8080_8080,
                            c => c,
                        };
                        let gb = |s: u32| ((((gc >> s) & 0xff) as f32 * gf).floor() / 2.0).round() as u8;
                        let glare = gf > 0.0;
                        let nq = self.gp_verts.len();
                        if glare {
                            for p in [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]] {
                                self.gp_verts.push(V {
                                    pos: [p[0], p[1], 0.5],
                                    normal: [0.0; 3],
                                    rgba: [gb(16), gb(8), gb(0), 255],
                                    uv: [0.0; 2],
                                });
                            }
                        }
                        if set_class != 2 {
                            set_blend(2, in_layer);
                            set_class = 2;
                        }
                        if zwrite != Some(false) {
                            unsafe { glDepthMask(GL_FALSE) };
                            zwrite = Some(false);
                        }
                        u.mv = Mat4::IDENTITY.to_cols_array();
                        u.uv = [0.0; 2];
                        u.tf = [out[16], out[17], out[18], out[19]];
                        u.zfix = [0.0; 4];
                        u.sw[2] = 0.0;
                        self.prep(FLARE, &mut cur, &u, &mut last_u);
                        let base = self.gp_verts.as_ptr().cast::<u8>();
                        let st = std::mem::size_of::<V>() as GLsizei;
                        let id = Mat4::IDENTITY.to_cols_array();
                        unsafe {
                            glUniformMatrix4fv(self.progs[FLARE].u_proj, 1, GL_FALSE, id.as_ptr());
                            glDisable(GL_DEPTH_TEST);
                            glBindBuffer(GL_ARRAY_BUFFER, 0);
                            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, st, base.cast());
                            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, st, base.add(24).cast());
                            glVertexAttribPointer(2, 2, GL_FLOAT, GL_FALSE, st, base.add(28).cast());
                            glBindTexture(GL_TEXTURE_2D, t);
                            glDrawArrays(GL_TRIANGLES, 0, nq as i32);
                            if glare {
                                // Its own tf: the glare's colour stands as computed (TFACTOR 1).
                                glUniform4f(self.progs[FLARE].u_tf, 1.0, 1.0, 1.0, 0.5);
                                glBindTexture(GL_TEXTURE_2D, self.white);
                                glDrawArrays(GL_TRIANGLES, nq as i32, 3);
                            }
                            glEnable(GL_DEPTH_TEST);
                        }
                        last_u[FLARE] = None;
                        draws += 1 + glare as usize;
                        drawn += 1;
                        self.stats.flares += 1;
                    }
                    Draw::Sprite(_) => skipped[3] += 1,
                    // DamValueProg (FUN_10041af0 / FUN_10041c20, effects.wgsl vs_damv): the number's glyphs as
                    // screen quads centred on the element's view origin pulled 1 unit toward the camera, each
                    // [x, x + w] x [-h / 2, h / 2] units of (W, H) x scale x 0.00234375 px, shrinking with distance
                    // (the name plate's rule, FUN_100830c0); diffuse = the element colour, the message colour where
                    // that is grey 0x808080. Depth tested, no depth write.
                    Draw::DamValue if !in_layer && DAMAGE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed) => {
                        let Some((_, glyphs)) = self.dmgnum else { continue };
                        let info = self.el[eb + w::GLARE];
                        let n = (info >> 24).min(16) as usize;
                        let vo = Vec3::new(out[12], out[13], out[14]);
                        let dist = -vo.z;
                        if n == 0 || dist < 1.0 {
                            continue;
                        }
                        let zi = (4096.0 * 65535.0 / (65535.0 - 0.1) * (1.0 - 0.1 / dist)) as i32;
                        if zi > 4100 {
                            continue;
                        }
                        let scale = if zi >= 4020 { (4100 - zi) as f32 / 80.0 } else { 1.0 };
                        let (sw_, sh_) = (W as f32, H as f32);
                        let (hw, hh) = ((sw_ / 2.0).floor(), (sh_ / 2.0).floor());
                        let (kx, ky) = (sw_ * scale * 0.00234375, sh_ * scale * 0.00234375);
                        let c = *proj * (vo + Vec3::Z).extend(1.0);
                        if c.w <= 0.0 {
                            continue;
                        }
                        let zn = (c.z / c.w).min(0.999999);
                        if !(-1.0..1.0).contains(&zn) {
                            continue;
                        }
                        let px = (c.x / c.w + 1.0) * hw - 0.5;
                        let py = (1.0 - c.y / c.w) * hh - 0.5;
                        let glyph = |q: usize| {
                            let word = self.el[eb + w::MORPH_W + q / 8];
                            (((word >> (4 * (q % 8))) & 0xf) as usize).min(10)
                        };
                        let total: i32 = (0..n).map(|q| glyphs[2 * glyph(q) + 1][0] as i32).sum();
                        let tf = [out[16], out[17], out[18], out[19]];
                        let grey = tf[..3].iter().all(|&v| (v * 255.0).round() == 128.0);
                        let rgb = if grey {
                            [(info >> 16) as u8, (info >> 8) as u8, info as u8]
                        } else {
                            [(tf[0] * 255.0) as u8, (tf[1] * 255.0) as u8, (tf[2] * 255.0) as u8]
                        };
                        let rgba = [rgb[0], rgb[1], rgb[2], (tf[3] * 255.0).round().clamp(0.0, 255.0) as u8];
                        let first = self.dmg_verts.len();
                        let mut x0 = 0i32;
                        for q in 0..n {
                            let id = glyph(q);
                            let (gw, gh) = (glyphs[2 * id + 1][0] as i32, glyphs[2 * id + 1][1] as i32);
                            let r = glyphs[2 * id];
                            let x = -(total / 2) + x0;
                            x0 += gw;
                            for corner in [0u32, 1, 2, 2, 1, 3] {
                                let (right, bottom) = (corner & 1 != 0, corner >= 2);
                                let ux = if right { x + gw } else { x } as f32;
                                let uy = if bottom { gh / 2 } else { -(gh / 2) } as f32;
                                let (sx, sy) = (px + ux * kx, py + uy * ky);
                                self.dmg_verts.push(V {
                                    pos: [(sx + 0.5) / hw - 1.0, 1.0 - (sy + 0.5) / hh, zn],
                                    normal: [0.0; 3],
                                    rgba,
                                    uv: [if right { r[2] } else { r[0] }, if bottom { r[3] } else { r[1] }],
                                });
                            }
                        }
                        let cl = blend_class(mode, false).unwrap_or(class);
                        let du = Uniforms {
                            mv: Mat4::IDENTITY.to_cols_array(),
                            uv: [0.0; 2],
                            zfix: [0.0; 4],
                            tf,
                            sw: [(flags & 0x1000_0000 != 0) as u32 as f32, mode as f32, 0.0],
                        };
                        self.dmg_draws.push((first, self.dmg_verts.len() - first, cl, du));
                        drawn += 1;
                        self.stats.damage_numbers += 1;
                    }
                    _ => skipped[4] += 1,
                }
            }
            split[last_kind] += (t_el.elapsed().as_micros() as u64).saturating_sub(split[3] - flush_mark);
        }
        if !in_layer {
            super::KEEP_DEPTH.store(dist_seen, std::sync::atomic::Ordering::Relaxed);
            let mut peak = self.dist_peak.get();
            for (p, k) in peak.iter_mut().zip(self.stats.dist_kinds) {
                *p = (*p).max(k);
            }
            self.dist_peak.set(peak);
            self.dist_copy_peak.set(self.dist_copy_peak.get().max(self.stats.dist[0]));
            self.morph_peak.set(self.morph_peak.get().max(self.stats.morphs));
            self.ring_peak.set(self.ring_peak.get().max(self.stats.rings));
        }
        // Kept for the frame's other passes.
        self.order = items;
        flush!();
        let _ = pend_commute;
        let _ = npend; // the last flush!() resets it for nobody
        self.batch = pool;
        let _ = cur;
        unsafe {
            glBlendEquation(GL_FUNC_ADD);
            glDepthMask(GL_TRUE);
            glDisable(GL_BLEND);
            glDisable(GL_POLYGON_OFFSET_FILL);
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
        if self.target == 2 {
            st.late += layered;
        }
        st.precip += precips;
        for (a, b) in st.skipped.iter_mut().zip(skipped) {
            *a += b;
        }
        st.draw_us += t0.elapsed().as_micros() as u64;
    }
}
