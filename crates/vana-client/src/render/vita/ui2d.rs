//! The retail 2D art of the lobby screens (title logo and buttons, window frames, the select list): the cells of a
//! UI file's sprites (dat/ui.rs) as textured quads, as the desktop's render/ui.rs UiBatch collects them (same corner,
//! texel, tint and blend rules, its push_cell / push_cell_rect / push_sprite / push_frame), drawn here with GL. Text
//! is the Hud's (render/vita/hud.rs), drawn after these quads.
//!
//! Each image a quad uses is sent to the GPU the first time it is drawn and kept until the Ui2d is dropped.

use super::gl::*;
use super::{as_bytes, compile, link, uniform};
use crate::dat::ui::{Cell, SpriteLib, UiFile};
use anyhow::Result;
use std::collections::HashMap;
use std::ffi::c_void;

/// D3D8 blending as FFXiMain maps the PS2 (A - B) * As + D fields (render/ui.rs Blend).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Blend {
    Alpha,
    Add,
    Subtract,
    Opaque,
    Replace,
}

impl Blend {
    /// From the cell's (A, B, D) with 0 = source, 1 = frame, 2 = zero.
    fn from_ps2(a: u8, b: u8, d: u8) -> Self {
        match (a, b, d) {
            (0, 2, 1) => Blend::Add,
            (2, 0, 1) => Blend::Subtract,
            (0, 2, 2) => Blend::Opaque,
            (0, 2, 0) => Blend::Replace,
            _ => Blend::Alpha,
        }
    }

    /// A draw call's blend word: A bits 0-1, B bits 2-3, D bits 6-7.
    fn from_word(w: u32) -> Self {
        Self::from_ps2((w & 3) as u8, (w >> 2 & 3) as u8, (w >> 6 & 3) as u8)
    }

    fn apply(self) {
        unsafe {
            match self {
                Blend::Alpha => {
                    glEnable(GL_BLEND);
                    glBlendEquation(GL_FUNC_ADD);
                    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                }
                Blend::Add => {
                    glEnable(GL_BLEND);
                    glBlendEquation(GL_FUNC_ADD);
                    glBlendFunc(GL_SRC_ALPHA, GL_ONE);
                }
                Blend::Subtract => {
                    glEnable(GL_BLEND);
                    glBlendEquation(GL_FUNC_REVERSE_SUBTRACT);
                    glBlendFunc(GL_SRC_ALPHA, GL_ONE);
                }
                Blend::Opaque => {
                    glEnable(GL_BLEND);
                    glBlendEquation(GL_FUNC_ADD);
                    glBlendFunc(GL_SRC_ALPHA, GL_ZERO);
                }
                Blend::Replace => {
                    glDisable(GL_BLEND);
                }
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Vert {
    pos: [f32; 2],
    uv: [f32; 2],
    /// 1.0 = as drawn (the PS2 scale's 0x80); up to 2.
    color: [f32; 4],
}
const STRIDE: i32 = std::mem::size_of::<Vert>() as i32;

/// Quads in one batch at most (16-bit indices, 4 corners each).
const MAX_QUADS: usize = 4096;

struct Run {
    texture: Option<String>,
    blend: Blend,
    first: usize,
    count: usize,
}

/// Quads collected in draw order, split into runs by texture and blend.
#[derive(Default)]
pub struct Quads {
    verts: Vec<Vert>,
    runs: Vec<Run>,
    /// Multiplied into every alpha pushed (a window fading in), 1 = as drawn.
    pub alpha: f32,
}

fn ps2(c: u8) -> f32 {
    c as f32 / 128.0
}

impl Quads {
    pub fn new() -> Self {
        Self { alpha: 1.0, ..Default::default() }
    }

    pub fn clear(&mut self) {
        self.verts.clear();
        self.runs.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.verts.is_empty()
    }

    /// Corners TL, TR, BL, BR.
    fn quad(
        &mut self,
        texture: Option<&str>,
        blend: Blend,
        corners: [[f32; 2]; 4],
        uvs: [[f32; 2]; 4],
        colors: [[f32; 4]; 4],
    ) {
        if self.verts.len() / 4 >= MAX_QUADS {
            return;
        }
        let first = self.verts.len();
        for k in 0..4 {
            let mut c = colors[k];
            c[3] *= self.alpha;
            self.verts.push(Vert { pos: corners[k], uv: uvs[k], color: c });
        }
        if let Some(r) = self.runs.last_mut()
            && r.texture.as_deref() == texture
            && r.blend == blend
        {
            r.count += 1;
            return;
        }
        self.runs.push(Run { texture: texture.map(str::to_string), blend, first: first / 4, count: 1 });
    }

    /// A solid rectangle, colour 0..1 (straight alpha).
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgba: [f32; 4]) {
        let (x1, y1) = (x + w, y + h);
        self.quad(None, Blend::Alpha, [[x, y], [x1, y], [x, y1], [x1, y1]], [[0.0; 2]; 4], [rgba; 4]);
    }

    /// One cell at (x, y) scaled by (sx, sy); `tint` ARGB with 0x80 = 1.0, as the client passes it.
    pub fn cell(&mut self, ui: &UiFile, cell: &Cell, x: f32, y: f32, sx: f32, sy: f32, tint: u32, blend_word: u32) {
        let corners = cell.corners.map(|c| [x + c[0] as f32 * sx, y + c[1] as f32 * sy]);
        self.cell_quad(ui, cell, corners, [cell.size[0] as f32, cell.size[1] as f32], tint, blend_word);
    }

    /// A cell's texture placed at (x, y) over w x h texels, tiled (window frame pieces): screen size (w sx, h sy);
    /// the cell's corners are ignored.
    pub fn cell_rect(
        &mut self,
        ui: &UiFile,
        cell: &Cell,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        sx: f32,
        sy: f32,
        tint: u32,
        blend_word: u32,
    ) {
        let (x1, y1) = (x + w * sx, y + h * sy);
        self.cell_quad(ui, cell, [[x, y], [x1, y], [x, y1], [x1, y1]], [w, h], tint, blend_word);
    }

    fn cell_quad(
        &mut self,
        ui: &UiFile,
        cell: &Cell,
        corners: [[f32; 2]; 4],
        texels: [f32; 2],
        tint: u32,
        blend_word: u32,
    ) {
        let image = ui.images.get(&cell.texture);
        let (tw, th) = image.map(|i| (i.width as f32, i.height as f32)).unwrap_or((1.0, 1.0));
        let (mut u0, mut u1) = (cell.uv[0] as f32, cell.uv[0] as f32 + texels[0]);
        let (mut v0, mut v1) = (cell.uv[1] as f32, cell.uv[1] as f32 + texels[1]);
        if cell.flip & 1 != 0 {
            std::mem::swap(&mut u0, &mut u1);
        }
        if cell.flip & 2 != 0 {
            std::mem::swap(&mut v0, &mut v1);
        }
        let uvs = [[u0 / tw, v0 / th], [u1 / tw, v0 / th], [u0 / tw, v1 / th], [u1 / tw, v1 / th]];
        let t = [(tint >> 16) as u8, (tint >> 8) as u8, tint as u8, (tint >> 24) as u8];
        // FUN_1011c9c0: channel * tint >> 7, clamped to 255.
        let colors = cell.colors.map(|c| [0, 1, 2, 3].map(|i| ps2(((c[i] as u32 * t[i] as u32) >> 7).min(255) as u8)));
        let blend = if blend_word != 0 {
            Blend::from_word(blend_word)
        } else if cell.blend[0] != 0 {
            Blend::from_ps2(cell.blend[1], cell.blend[2], cell.blend[3])
        } else {
            Blend::Replace
        };
        self.quad(image.map(|_| cell.texture.as_str()), blend, corners, uvs, colors);
    }

    /// The cells of sprite `index` of `lib` from `skip` on.
    pub fn sprite_from(
        &mut self,
        ui: &UiFile,
        lib: &SpriteLib,
        index: usize,
        skip: usize,
        x: f32,
        y: f32,
        sx: f32,
        sy: f32,
        tint: u32,
        blend_word: u32,
    ) {
        if let Some(s) = lib.sprites.get(index) {
            for c in s.cells.iter().skip(skip) {
                self.cell(ui, c, x, y, sx, sy, tint, blend_word);
            }
        }
    }

    pub fn sprite(&mut self, ui: &UiFile, lib: &SpriteLib, index: usize, x: f32, y: f32, sx: f32, sy: f32, tint: u32) {
        self.sprite_from(ui, lib, index, 0, x, y, sx, sy, tint, 0);
    }

    /// A window-style frame (render/ui.rs push_frame): the back tiled over w x h, edges and corners.
    pub fn frame(
        &mut self,
        ui: &UiFile,
        style: &SpriteLib,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tint: u32,
        blend_word: u32,
    ) {
        let mut piece = |k: usize, ox: f32, oy: f32, pw: f32, ph: f32| {
            if let Some(c) = style.sprites.get(k).and_then(|s| s.cells.first()) {
                self.cell_rect(ui, c, x + ox, y + oy, pw, ph, 1.0, 1.0, tint, blend_word);
            }
        };
        piece(0, 0.0, 0.0, w, h);
        piece(2, 24.0, 0.0, w - 48.0, 5.0);
        piece(7, 24.0, h - 5.0, w - 48.0, 5.0);
        if h > 48.0 {
            piece(4, 0.0, 24.0, 5.0, h - 48.0);
            piece(5, w - 5.0, 24.0, 5.0, h - 48.0);
        }
        piece(1, 0.0, 0.0, 24.0, 24.0);
        piece(3, w - 24.0, 0.0, 24.0, 24.0);
        piece(6, 0.0, h - 24.0, 24.0, 24.0);
        piece(8, w - 24.0, h - 24.0, 24.0, 24.0);
    }
}

const VS: &str = r#"
void main(float2 position, float2 texcoord, float4 color,
          float2 out vTex : TEXCOORD0, float4 out vColor : COLOR, float4 out gl_Position : POSITION)
{
    gl_Position = float4(position.x / 480.0f - 1.0f, 1.0f - position.y / 272.0f, 0.0f, 1.0f);
    vTex = texcoord;
    vColor = color;
}
"#;

// The UI runs with ALPHATESTENABLE, ALPHAFUNC GREATER, ALPHAREF 0 (render/ui.rs's shader).
const FS: &str = r#"
uniform sampler2D tex;
float4 main(float2 vTex : TEXCOORD0, float4 vColor : COLOR)
{
    float4 c = saturate(tex2D(tex, vTex) * vColor);
    if (c.a <= 0.0f) discard;
    return c;
}
"#;

/// The GL side: the program, the index list, the images sent so far.
pub struct Ui2d {
    prog: GLuint,
    vbo: GLuint,
    ibo: GLuint,
    white: GLuint,
    textures: HashMap<String, GLuint>,
}

impl Ui2d {
    pub fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "ui2d vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, FS, "ui2d fragment")?;
        let prog = link(vs, fs, "ui2d", &["position", "texcoord", "color"])?;
        unsafe {
            glUseProgram(prog);
            glUniform1i(uniform(prog, "tex"), 0);
        }
        let idx: Vec<u16> = (0..MAX_QUADS as u16).flat_map(|q| [0, 1, 2, 2, 1, 3].map(|k| q * 4 + k)).collect();
        let ibo = super::buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&idx));
        let mut vbo = 0;
        unsafe { glGenBuffers(1, &mut vbo) };
        let white = Self::texture(4, 4, &[255u8; 4 * 16]);
        Ok(Self { prog, vbo, ibo, white, textures: HashMap::new() })
    }

    fn texture(w: u32, h: u32, rgba: &[u8]) -> GLuint {
        let mut t = 0;
        unsafe {
            glGenTextures(1, &mut t);
            glBindTexture(GL_TEXTURE_2D, t);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_REPEAT);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_REPEAT);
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
        t
    }

    fn texture_for(&mut self, ui: &UiFile, name: &str) -> GLuint {
        if let Some(&t) = self.textures.get(name) {
            return t;
        }
        let t = match ui.images.get(name) {
            Some(i) if i.rgba.len() >= (i.width * i.height * 4) as usize => Self::texture(i.width, i.height, &i.rgba),
            _ => self.white,
        };
        self.textures.insert(name.to_string(), t);
        t
    }

    /// Draws the quads over what is on screen (no depth), then leaves blending as the Hud expects it.
    pub fn draw(&mut self, ui: &UiFile, q: &Quads) {
        if q.verts.is_empty() {
            return;
        }
        let tex: Vec<GLuint> =
            q.runs.iter().map(|r| r.texture.as_deref().map_or(self.white, |n| self.texture_for(ui, n))).collect();
        unsafe {
            glDisable(GL_DEPTH_TEST);
            glDisable(GL_CULL_FACE);
            glUseProgram(self.prog);
            for i in 0..3 {
                glEnableVertexAttribArray(i);
            }
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, self.ibo);
            glBindBuffer(GL_ARRAY_BUFFER, self.vbo);
            glBufferData(
                GL_ARRAY_BUFFER,
                std::mem::size_of_val(&q.verts[..]) as _,
                q.verts.as_ptr().cast(),
                GL_STREAM_DRAW,
            );
            glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, STRIDE, std::ptr::null());
            glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, STRIDE, 8 as *const c_void);
            glVertexAttribPointer(2, 4, GL_FLOAT, GL_FALSE, STRIDE, 16 as *const c_void);
            for (r, &t) in q.runs.iter().zip(&tex) {
                r.blend.apply();
                glBindTexture(GL_TEXTURE_2D, t);
                glDrawElements(
                    GL_TRIANGLES,
                    (r.count * 6) as i32,
                    GL_UNSIGNED_SHORT,
                    (r.first * 6 * 2) as *const c_void,
                );
            }
            for i in 0..3 {
                glDisableVertexAttribArray(i);
            }
            glBlendEquation(GL_FUNC_ADD);
            glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            glDisable(GL_BLEND);
            glEnable(GL_DEPTH_TEST);
        }
    }
}

impl Drop for Ui2d {
    fn drop(&mut self) {
        let ids: Vec<GLuint> =
            self.textures.values().copied().filter(|&t| t != self.white).chain([self.white]).collect();
        unsafe {
            glDeleteTextures(ids.len() as GLsizei, ids.as_ptr());
            let b = [self.vbo, self.ibo];
            glDeleteBuffers(2, b.as_ptr());
        }
    }
}
