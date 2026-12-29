//! The 2D layer: solid rectangles, status icons (a 32 x 32 atlas filled as they are wanted) and text in the game's
//! own bitmap font (dat/font.rs, "font    moji" of the English menu DAT), in screen pixels with the origin top-left. Everything is alpha blended over the scene, so a
//! glyph's dark outline shows over bright ground (the desktop adds glyphs, ONE / ONE, over its dark windows).
//!
//! Colours given here are ordinary RGBA; the font's own quads carry BGRA with 0x80 = 1.0 (MODULATE2X), so vertex
//! colours are kept on that scale and the shader doubles them.

use super::gl::*;
use super::{H, TextureSet, W, as_bytes, compile, link, uniform};
use crate::dat::font::{Font, Quad, Source};
use anyhow::Result;
use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Vert {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
}
const STRIDE: i32 = std::mem::size_of::<Vert>() as i32;

/// Quads one frame may hold (16-bit indices, 4 corners each).
const MAX_QUADS: usize = 4096;

/// The status icon atlas: 8 x 8 cells of 32 x 32 (dat/statusinfo.rs icons), filled as icons are first wanted.
const ICON_CELL: usize = 32;
const ICON_GRID: usize = 8;
const ICON_SIZE: usize = ICON_CELL * ICON_GRID;
/// The atlas's height: the status cells, then name plate glyphs (16 x 16, ICON_SIZE / PLATE_GLYPH a row) below them.
const ICON_H: usize = 2 * ICON_SIZE;
pub const PLATE_GLYPH: usize = 16;

const VS: &str = r#"
void main(float2 position, float2 texcoord, float4 color,
          float2 out vTex : TEXCOORD0, float4 out vColor : COLOR, float4 out gl_Position : POSITION)
{
    gl_Position = float4(position.x / 480.0f - 1.0f, 1.0f - position.y / 272.0f, 0.0f, 1.0f);
    vTex = texcoord;
    vColor = color;
}
"#;

const FS: &str = r#"
uniform sampler2D tex;
uniform float alphaMul;
float4 main(float2 vTex : TEXCOORD0, float4 vColor : COLOR)
{
    float4 c = tex2D(tex, vTex) * vColor * 2.0f;
    c.a = saturate(c.a * alphaMul);
    if (c.a <= 0.0f) discard;
    return saturate(c);
}
"#;

/// RGBA (0..255) to the vertex scale (0x80 = 1.0).
fn half(c: [u8; 4]) -> [u8; 4] {
    c.map(|v| v.div_ceil(2))
}

pub struct Hud {
    prog: GLuint,
    alpha_mul: GLint,
    _textures: TextureSet,
    atlas: GLuint,
    /// The atlas is DXT3 on the GPU, its alpha at half (dat/zone.rs Texture::dxt): doubled when sampled.
    atlas_alpha: f32,
    white: GLuint,
    /// Status icons: the atlas texture, its pixels (re-sent whole when a cell changes: rare), the ids by cell.
    icon_tex: GLuint,
    icon_px: Vec<u8>,
    icon_ids: Vec<u16>,
    /// Each cell's last use (icon_draws when drawn): a full atlas replaces the one used longest ago.
    icon_used: Vec<u32>,
    /// Bumped by every draw(): cells used since the last draw are never replaced.
    icon_draws: u32,
    icon_dirty: bool,
    icons: Vec<Vert>,
    /// One large picture (the map window's map): its texture, set by set_image, and this frame's quads of it.
    image_tex: GLuint,
    images: Vec<Vert>,
    vbo: GLuint,
    ibo: GLuint,
    /// This frame's rectangles (white texture) and glyphs (atlas), each drawn in the order given.
    rects: Vec<Vert>,
    glyphs: Vec<Vert>,
    quads: Vec<Quad>,
    pub font: Font,
}

impl Hud {
    pub fn new(font: Font) -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "hud vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, FS, "hud fragment")?;
        let prog = link(vs, fs, "hud", &["position", "texcoord", "color"])?;
        let alpha_mul = uniform(prog, "alphaMul");
        unsafe {
            glUseProgram(prog);
            glUniform1i(uniform(prog, "tex"), 0);
        }
        let textures = TextureSet::upload(std::slice::from_ref(&font.atlas));
        let atlas = textures.get(&font.atlas.name);
        let atlas_alpha = if font.atlas.dxt.as_ref().is_some_and(|(dxt3, _)| *dxt3) { 2.0 } else { 1.0 };
        let white = textures.white;
        let idx: Vec<u16> = (0..MAX_QUADS as u16).flat_map(|q| [0, 1, 2, 2, 1, 3].map(|k| q * 4 + k)).collect();
        let ibo = super::buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&idx));
        let mut vbo = 0;
        let mut icon_tex = 0;
        let mut image_tex = 0;
        unsafe {
            glGenBuffers(1, &mut vbo);
            glGenTextures(1, &mut icon_tex);
            glBindTexture(GL_TEXTURE_2D, icon_tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glGenTextures(1, &mut image_tex);
            glBindTexture(GL_TEXTURE_2D, image_tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        }
        Ok(Hud {
            prog,
            alpha_mul,
            _textures: textures,
            atlas,
            atlas_alpha,
            white,
            icon_tex,
            icon_px: vec![0; ICON_SIZE * ICON_H * 4],
            icon_ids: Vec::new(),
            icon_used: Vec::new(),
            icon_draws: 1,
            icon_dirty: true,
            icons: Vec::new(),
            image_tex,
            images: Vec::new(),
            vbo,
            ibo,
            rects: Vec::new(),
            glyphs: Vec::new(),
            quads: Vec::new(),
            font,
        })
    }

    fn quad(out: &mut Vec<Vert>, x: f32, y: f32, w: f32, h: f32, uv: [f32; 4], color: [u8; 4]) {
        if out.len() / 4 >= MAX_QUADS {
            return;
        }
        let [u0, v0, u1, v1] = uv;
        out.extend([
            Vert { pos: [x, y], uv: [u0, v0], color },
            Vert { pos: [x + w, y], uv: [u1, v0], color },
            Vert { pos: [x, y + h], uv: [u0, v1], color },
            Vert { pos: [x + w, y + h], uv: [u1, v1], color },
        ]);
    }

    /// A filled rectangle, RGBA.
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
        Self::quad(&mut self.rects, x, y, w, h, [0.0, 0.0, 1.0, 1.0], half(rgba));
    }

    /// A window's background, the menus' style: dark blue with a light line along its top; `fade` 0..1 scales both
    /// (the chat log fades out with its lines).
    pub fn panel(&mut self, x: f32, y: f32, w: f32, h: f32, fade: f32) {
        let a = |v: f32| (v * fade.clamp(0.0, 1.0)) as u8;
        self.rect(x, y, w, h, [10, 10, 30, a(225.0)]);
        self.rect(x, y, w, 1.0, [200, 200, 220, a(160.0)]);
    }

    /// Shift-JIS text's width in pixels.
    pub fn width(&self, sjis: &[u8]) -> i32 {
        self.font.text_width(sjis)
    }

    /// One line of Shift-JIS text with its pen at (x, y), RGBA; returns where the pen ends. Inline colour codes
    /// apply as in the game; usgaiji shapes (icons) are left out.
    pub fn text(&mut self, sjis: &[u8], x: f32, y: f32, rgba: [u8; 4]) -> f32 {
        let [r, g, b, a] = half(rgba);
        self.text_bgra(sjis, x, y, [b, g, r, a])
    }

    /// `text` in a colour on the font's own scale: BGRA with 0x80 = 1.0, as the game's log colours are
    /// (dat/battle.rs colour_in).
    pub fn text_bgra(&mut self, sjis: &[u8], x: f32, y: f32, bgra: [u8; 4]) -> f32 {
        self.quads.clear();
        let end = self.font.layout_line(sjis, x.round() as i32, y.round() as i32, bgra, [1.0, 1.0], &mut self.quads);
        for q in &self.quads {
            if q.source != Source::Atlas {
                continue;
            }
            let [b, g, r, a] = q.color;
            Self::quad(&mut self.glyphs, q.x, q.y, q.w, q.h, q.uv, [r, g, b, a]);
        }
        end as f32
    }

    /// A status icon is in the atlas already.
    pub fn has_icon(&self, id: u16) -> bool {
        self.icon_ids.contains(&id)
    }

    /// A status icon's RGBA pixels (at most 32 x 32) into the atlas. A full atlas replaces the icon used longest
    /// ago; when every cell was used since the last draw (64 icons on screen) it is left out (false) and the caller
    /// draws its stand-in, so a crowded frame doesn't overwrite icons already placed.
    pub fn add_icon(&mut self, id: u16, w: u32, h: u32, rgba: &[u8]) -> bool {
        let cell = if self.icon_ids.len() < ICON_GRID * ICON_GRID {
            self.icon_ids.push(id);
            self.icon_used.push(0);
            self.icon_ids.len() - 1
        } else {
            let (cell, &used) = self.icon_used.iter().enumerate().min_by_key(|&(_, &u)| u).unwrap();
            if used >= self.icon_draws {
                return false;
            }
            self.icon_ids[cell] = id;
            cell
        };
        let (cx, cy) = (cell % ICON_GRID * ICON_CELL, cell / ICON_GRID * ICON_CELL);
        for y in 0..ICON_CELL {
            let at = ((cy + y) * ICON_SIZE + cx) * 4;
            self.icon_px[at..at + ICON_CELL * 4].fill(0);
        }
        let (w, h) = ((w as usize).min(ICON_CELL), (h as usize).min(ICON_CELL));
        for y in 0..h {
            let src = &rgba[y * w * 4..(y + 1) * w * 4];
            let at = ((cy + y) * ICON_SIZE + cx) * 4;
            self.icon_px[at..at + w * 4].copy_from_slice(src);
        }
        self.icon_dirty = true;
        true
    }

    /// An icon that changes (the item info window's): replaced in its cell when it is there, else added.
    pub fn set_icon(&mut self, id: u16, w: u32, h: u32, rgba: &[u8]) {
        let Some(cell) = self.icon_ids.iter().position(|&i| i == id) else {
            self.add_icon(id, w, h, rgba);
            return;
        };
        let (cx, cy) = (cell % ICON_GRID * ICON_CELL, cell / ICON_GRID * ICON_CELL);
        let (w, h) = ((w as usize).min(ICON_CELL), (h as usize).min(ICON_CELL));
        for y in 0..ICON_CELL {
            let at = ((cy + y) * ICON_SIZE + cx) * 4;
            self.icon_px[at..at + ICON_CELL * 4].fill(0);
            if y < h {
                self.icon_px[at..at + w * 4].copy_from_slice(&rgba[y * w * 4..(y + 1) * w * 4]);
            }
        }
        self.icon_dirty = true;
    }

    /// The font's usgaiji shape `index` (SJIS 0xEF1F + index: the weather badges, client/hudtop.rs) into the icon
    /// atlas as icon `id`, drawn once on the CPU with the font's compositor (dat/font.rs Font::draw) over black and
    /// over white, the alpha read from the difference. Returns its size in pixels, None if the shape draws nothing.
    pub fn add_gaiji(&mut self, id: u16, index: u8) -> Option<(u32, u32)> {
        const C: u32 = 64;
        self.quads.clear();
        self.font.layout_line(&[0xef, 0x1f + index], 16, 16, [0x80; 4], [1.0, 1.0], &mut self.quads);
        let quads: Vec<_> = self.quads.iter().filter(|q| q.source != Source::Atlas).cloned().collect();
        let mut black = vec![0u8; (C * C * 4) as usize];
        let mut white = vec![255u8; (C * C * 4) as usize];
        self.font.draw(&quads, &mut black, C, C, true);
        self.font.draw(&quads, &mut white, C, C, true);
        let (mut lo, mut hi) = ([C, C], [0u32, 0u32]);
        let mut px = vec![0u8; (C * C * 4) as usize];
        for y in 0..C {
            for x in 0..C {
                let o = ((y * C + x) * 4) as usize;
                let a = 255 - (white[o..o + 3].iter().zip(&black[o..o + 3]).map(|(w, b)| w - b.min(w)).max().unwrap());
                if a == 0 {
                    continue;
                }
                for k in 0..3 {
                    px[o + k] = ((black[o + k] as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                }
                px[o + 3] = a;
                (lo, hi) = ([lo[0].min(x), lo[1].min(y)], [hi[0].max(x + 1), hi[1].max(y + 1)]);
            }
        }
        if hi[0] <= lo[0] {
            return None;
        }
        // Cropped into a square, centred, then scaled (nearest) to fill the atlas cell: an icon draws its whole
        // cell (build 078's first try left a 16-pixel badge in a 32 cell, drawn at half size).
        let (w, h) = (hi[0] - lo[0], hi[1] - lo[1]);
        let side = w.max(h);
        let (ox, oy) = ((side - w) / 2, (side - h) / 2);
        let cell = ICON_CELL as u32;
        let mut out = vec![0u8; (cell * cell * 4) as usize];
        for y in 0..cell {
            for x in 0..cell {
                let (sx, sy) = (x * side / cell, y * side / cell);
                if sx < ox || sy < oy || sx >= ox + w || sy >= oy + h {
                    continue;
                }
                let s = (((lo[1] + sy - oy) * C + lo[0] + sx - ox) * 4) as usize;
                let d = ((y * cell + x) * 4) as usize;
                out[d..d + 4].copy_from_slice(&px[s..s + 4]);
            }
        }
        // Left out when the atlas is full this frame: has_icon stays false, so the caller tries again.
        self.add_icon(id, cell, cell, &out);
        Some((w, h))
    }

    /// A status icon (added before) at (x, y), `size` pixels square, `alpha` 0..255; false when it isn't there.
    pub fn icon(&mut self, id: u16, x: f32, y: f32, size: f32, alpha: u8) -> bool {
        let Some(cell) = self.icon_ids.iter().position(|&i| i == id) else { return false };
        self.icon_used[cell] = self.icon_draws;
        let (f, g) = (ICON_CELL as f32 / ICON_SIZE as f32, ICON_CELL as f32 / ICON_H as f32);
        let (u, v) = ((cell % ICON_GRID) as f32 * f, (cell / ICON_GRID) as f32 * g);
        Self::quad(&mut self.icons, x, y, size, size, [u, v, u + f, v + g], half([255, 255, 255, alpha]));
        true
    }

    /// A name plate glyph (PLATE_GLYPH square RGBA) into slot `slot` of the rows below the status cells.
    pub fn set_glyph(&mut self, slot: usize, rgba: &[u8]) {
        let per = ICON_SIZE / PLATE_GLYPH;
        let (gx, gy) = (slot % per * PLATE_GLYPH, ICON_SIZE + slot / per * PLATE_GLYPH);
        if gy + PLATE_GLYPH > ICON_H || rgba.len() < PLATE_GLYPH * PLATE_GLYPH * 4 {
            return;
        }
        for y in 0..PLATE_GLYPH {
            let at = ((gy + y) * ICON_SIZE + gx) * 4;
            self.icon_px[at..at + PLATE_GLYPH * 4]
                .copy_from_slice(&rgba[y * PLATE_GLYPH * 4..(y + 1) * PLATE_GLYPH * 4]);
        }
        self.icon_dirty = true;
    }

    /// Glyph `slot` drawn at (x, y), w x h pixels, in `rgba` (0..255; 255 = the glyph's own colour).
    pub fn glyph(&mut self, slot: usize, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
        let per = ICON_SIZE / PLATE_GLYPH;
        let (u, v) = (
            (slot % per * PLATE_GLYPH) as f32 / ICON_SIZE as f32,
            (ICON_SIZE + slot / per * PLATE_GLYPH) as f32 / ICON_H as f32,
        );
        let (du, dv) = (PLATE_GLYPH as f32 / ICON_SIZE as f32, PLATE_GLYPH as f32 / ICON_H as f32);
        Self::quad(&mut self.icons, x, y, w, h, [u, v, u + du, v + dv], half(rgba));
    }

    /// Glyph slot `slot`'s top-left `sw` x `sh` texels (a smaller cell than PLATE_GLYPH) at (x, y), w x h.
    #[allow(clippy::too_many_arguments)]
    pub fn glyph_part(&mut self, slot: usize, x: f32, y: f32, w: f32, h: f32, sw: f32, sh: f32, rgba: [u8; 4]) {
        let per = ICON_SIZE / PLATE_GLYPH;
        let (u, v) = (
            (slot % per * PLATE_GLYPH) as f32 / ICON_SIZE as f32,
            (ICON_SIZE + slot / per * PLATE_GLYPH) as f32 / ICON_H as f32,
        );
        let (du, dv) = (sw / ICON_SIZE as f32, sh / ICON_H as f32);
        Self::quad(&mut self.icons, x, y, w, h, [u, v, u + du, v + dv], half(rgba));
    }

    /// The large picture's pixels (RGBA, w x h), sent to the GPU now; it stays until the next set_image.
    pub fn set_image(&mut self, w: u32, h: u32, rgba: &[u8]) {
        if rgba.len() < (w * h * 4) as usize {
            return;
        }
        unsafe {
            glBindTexture(GL_TEXTURE_2D, self.image_tex);
            glTexImage2D(
                GL_TEXTURE_2D,
                0,
                GL_RGBA as GLint,
                w as i32,
                h as i32,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                rgba.as_ptr().cast(),
            );
        }
    }

    /// The large picture at (x, y), w x h, its texels `uv` (0..1), drawn over the rectangles and under icons and text.
    pub fn image(&mut self, x: f32, y: f32, w: f32, h: f32, uv: [f32; 4], alpha: u8) {
        Self::quad(&mut self.images, x, y, w, h, uv, half([255, 255, 255, alpha]));
    }

    /// Plain text (UTF-8, ASCII mostly), as `text`.
    pub fn say(&mut self, s: &str, x: f32, y: f32, rgba: [u8; 4]) -> f32 {
        self.text(&crate::dat::font::encode_sjis(s), x, y, rgba)
    }

    /// Plain text's width.
    pub fn say_width(&self, s: &str) -> f32 {
        self.width(&crate::dat::font::encode_sjis(s)) as f32
    }

    fn batch(&self, verts: &[Vert], tex: GLuint, alpha_mul: f32) {
        if verts.is_empty() {
            return;
        }
        unsafe {
            glUniform1f(self.alpha_mul, alpha_mul);
            glBindTexture(GL_TEXTURE_2D, tex);
            glBindBuffer(GL_ARRAY_BUFFER, self.vbo);
            glBufferData(GL_ARRAY_BUFFER, std::mem::size_of_val(verts) as _, verts.as_ptr().cast(), GL_STREAM_DRAW);
            glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, STRIDE, std::ptr::null());
            glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, STRIDE, 8 as *const c_void);
            glVertexAttribPointer(2, 4, GL_UNSIGNED_BYTE, GL_TRUE, STRIDE, 16 as *const c_void);
            glDrawElements(GL_TRIANGLES, (verts.len() / 4 * 6) as i32, GL_UNSIGNED_SHORT, std::ptr::null());
        }
    }

    /// Draws this frame's rectangles, then its text, over the scene; clears them for the next.
    pub fn draw(&mut self) {
        self.icon_draws += 1;
        unsafe {
            glDisable(GL_DEPTH_TEST);
            glDisable(GL_CULL_FACE);
            glEnable(GL_BLEND);
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            glUseProgram(self.prog);
            for i in 0..3 {
                glEnableVertexAttribArray(i);
            }
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, self.ibo);
        }
        if self.icon_dirty && !self.icons.is_empty() {
            self.icon_dirty = false;
            let (n, nh) = (ICON_SIZE as i32, ICON_H as i32);
            unsafe {
                glBindTexture(GL_TEXTURE_2D, self.icon_tex);
                glTexImage2D(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    n,
                    nh,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    self.icon_px.as_ptr().cast(),
                );
            }
        }
        self.batch(&self.rects, self.white, 1.0);
        self.batch(&self.images, self.image_tex, 1.0);
        self.batch(&self.icons, self.icon_tex, 1.0);
        self.batch(&self.glyphs, self.atlas, self.atlas_alpha);
        unsafe {
            for i in 0..3 {
                glDisableVertexAttribArray(i);
            }
            glDisable(GL_BLEND);
            glEnable(GL_DEPTH_TEST);
        }
        self.rects.clear();
        self.images.clear();
        self.icons.clear();
        self.glyphs.clear();
    }
}

impl Drop for Hud {
    fn drop(&mut self) {
        let b = [self.vbo, self.ibo];
        unsafe {
            glDeleteBuffers(2, b.as_ptr());
            glDeleteTextures(1, &self.icon_tex);
            glDeleteTextures(1, &self.image_tex);
        }
    }
}

/// The screen's size in pixels.
pub const SCREEN: [f32; 2] = [W as f32, H as f32];
