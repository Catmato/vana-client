//! The sky dome (FUN_1003cd20 / FUN_1003c800; the desktop's fs_sky in render/zone.wgsl): the env's 8 ring colours at
//! elevations stop x 90 degrees, linear between rings. The desktop works it out per pixel; here a dome mesh around
//! the eye carries the colours at its rings (as retail's own dome does), so the GPU only interpolates them. Drawn
//! first, without depth, over the clear colour. The vertices (positions and colours) are built on the CPU each
//! frame (~250): build 078's first try placed the rings in the shader from a float uniform array, and in Vita3K
//! the dome never showed (emulator run 080).

use super::gl::*;
use super::{as_bytes, buffer, compile, link, uniform};
use anyhow::Result;
use glam::{Mat4, Vec3};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::ffi::c_void;

/// Rings the mesh has: the 8 data rings at most, a skirt below the horizon and a cap at the zenith.
const RINGS: usize = 10;
/// Steps around.
const SEGMENTS: usize = 24;

const VS: &str = r#"
uniform float4x4 mvp;
void main(float3 position, float4 color, float4 out vColor : COLOR, float4 out gl_Position : POSITION)
{
    gl_Position = mul(float4(position, 1.0f), mvp);
    vColor = color;
}
"#;

const FS: &str = r#"
float4 main(float4 vColor : COLOR)
{
    return float4(vColor.rgb, 1.0f);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct Vert {
    pos: [f32; 3],
    color: [u8; 4],
}

pub struct Sky {
    prog: GLuint,
    mvp: GLint,
    vbo: GLuint,
    ibo: GLuint,
    count: i32,
    verts: Vec<Vert>,
}

impl Sky {
    pub fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "sky vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, FS, "sky fragment")?;
        let prog = link(vs, fs, "sky", &["position", "color"])?;
        let mut idx: Vec<u16> = Vec::new();
        let row = SEGMENTS + 1;
        for r in 0..RINGS - 1 {
            for s in 0..SEGMENTS {
                let a = (r * row + s) as u16;
                let b = a + 1;
                let (c, d) = (a + row as u16, b + row as u16);
                idx.extend([a, b, c, b, d, c]);
            }
        }
        let verts = vec![Vert { pos: [0.0; 3], color: [0; 4] }; RINGS * row];
        Ok(Sky {
            prog,
            mvp: uniform(prog, "mvp"),
            vbo: buffer(GL_ARRAY_BUFFER, as_bytes(&verts)),
            ibo: buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&idx)),
            count: idx.len() as i32,
            verts,
        })
    }

    /// The dome for `rings` (the env's colours and stops, Lighting::sky), centred on `eye` with radius `radius`
    /// (inside the far plane).
    pub fn draw(&mut self, vp: &Mat4, eye: Vec3, radius: f32, rings: &([Vec3; 8], [f32; 8])) {
        let (colors, stops) = rings;
        // The rings the desktop's loop shows: ring 0, then each whose stop rises above the last kept (a ring that
        // does not rise is skipped there); a skirt to straight down in ring 0's colour and a cap to the zenith in
        // the last kept one's. Unused rings repeat the cap (no area).
        let mut kept: Vec<(f32, Vec3)> = vec![(-1.0, colors[0]), (stops[0], colors[0])];
        for k in 1..8 {
            if stops[k] > kept.last().unwrap().0 {
                kept.push((stops[k], colors[k]));
            }
        }
        let top = *kept.last().unwrap();
        while kept.len() < RINGS {
            kept.push((top.0.max(1.0), top.1));
        }
        let row = SEGMENTS + 1;
        for (r, (stop, c)) in kept.iter().take(RINGS).enumerate() {
            let e = stop.clamp(-1.0, 1.0) * FRAC_PI_2;
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let color = [byte(c.x), byte(c.y), byte(c.z), 255];
            for s in 0..row {
                let a = s as f32 / SEGMENTS as f32 * TAU;
                // World y is down: up is -y.
                let d = Vec3::new(e.cos() * a.cos(), -e.sin(), e.cos() * a.sin()) * radius + eye;
                self.verts[r * row + s] = Vert { pos: d.to_array(), color };
            }
        }
        let bytes = as_bytes(&self.verts);
        unsafe {
            glUseProgram(self.prog);
            glDisable(GL_DEPTH_TEST);
            glDepthMask(GL_FALSE);
            glDisable(GL_BLEND);
            glDisable(GL_CULL_FACE);
            glUniformMatrix4fv(self.mvp, 1, GL_FALSE, vp.to_cols_array().as_ptr());
            glEnableVertexAttribArray(0);
            glEnableVertexAttribArray(1);
            glDisableVertexAttribArray(2);
            glBindBuffer(GL_ARRAY_BUFFER, self.vbo);
            glBufferData(GL_ARRAY_BUFFER, bytes.len() as _, bytes.as_ptr().cast(), GL_DYNAMIC_DRAW);
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, self.ibo);
            glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 16, std::ptr::null());
            glVertexAttribPointer(1, 4, GL_UNSIGNED_BYTE, GL_TRUE, 16, 12 as *const c_void);
            glDrawElements(GL_TRIANGLES, self.count, GL_UNSIGNED_SHORT, std::ptr::null());
            glEnable(GL_DEPTH_TEST);
            glDepthMask(GL_TRUE);
        }
    }
}
