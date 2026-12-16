//! Characters, skinned on the GPU: the bones go to the vertex shader as 3 x 4 rows, two influences a corner (PoC
//! test 4: 30 characters and the zone in 9.8 ms a frame; CPU skinning cost ~2 ms a character). Lighting is a fixed
//! sun on the normals only.

use super::gl::*;
use super::{MAX_BONES, SkinMesh, SkinVertex, TextureSet, as_bytes, buffer, compile, link, uniform};
use crate::dat::character::BoneXf;
use anyhow::Result;
use glam::{Mat4, Vec3};
use std::ffi::c_void;

/// Toward the sun, world space (y down: the sun is above).
pub const SUN: Vec3 = Vec3::new(0.35, -0.85, 0.4);

const VS: &str = r#"
uniform float4x4 mvp;
uniform float3 light;
uniform float3 ambient;
uniform float3 lightColor;
uniform float3 lampDir;
uniform float3 lampColor;
uniform float4 bones[300];
uniform float2 fogRange;
void main(float4 p0, float4 p1, float3 n0, float3 n1, float2 bi, float2 texcoord,
          float2 out vTex : TEXCOORD0, float3 out vLight : TEXCOORD1, float out vFog : TEXCOORD2,
          float4 out gl_Position : POSITION)
{
    int a = (int)bi.x * 3;
    int b = (int)bi.y * 3;
    float3 p = float3(dot(bones[a], p0), dot(bones[a + 1], p0), dot(bones[a + 2], p0))
             + float3(dot(bones[b], p1), dot(bones[b + 1], p1), dot(bones[b + 2], p1));
    float3 n = float3(dot(bones[a].xyz, n0), dot(bones[a + 1].xyz, n0), dot(bones[a + 2].xyz, n0))
             + float3(dot(bones[b].xyz, n1), dot(bones[b + 1].xyz, n1), dot(bones[b + 2].xyz, n1));
    gl_Position = mul(float4(p, 1.0f), mvp);
    vTex = texcoord;
    // Retail (render/zone.wgsl lit_actor, material factor 0x80): saturate(ambient + 0.5 x colour x N.L); the texture
    // stage doubles it.
    // The floor's lit point lights (ff_points, in.point) as one light from where they shine on the character's middle.
    float3 nn = normalize(n);
    vLight = saturate(ambient + 0.5f * (lightColor * max(dot(nn, light), 0.0f) + lampColor * max(dot(nn, lampDir), 0.0f)));
    vFog = saturate((gl_Position.w - fogRange.x) / (fogRange.y - fogRange.x));
}
"#;

const FS: &str = r#"
uniform sampler2D tex;
uniform float alphaRef;
uniform float3 fogColor;
uniform float fade;
float4 main(float2 vTex : TEXCOORD0, float3 vLight : TEXCOORD1, float vFog : TEXCOORD2)
{
    float4 c = tex2D(tex, vTex);
    if (c.a <= alphaRef) discard;
    return float4(lerp(saturate(c.rgb * vLight * 2.0f), fogColor, vFog), fade);
}
"#;

pub struct Program {
    prog: GLuint,
    mvp: GLint,
    light: GLint,
    bones: GLint,
    alpha_ref: GLint,
    fog_range: GLint,
    fog_color: GLint,
    ambient: GLint,
    light_color: GLint,
    lamp_dir: GLint,
    lamp_color: GLint,
    fade: GLint,
    /// The fade set last (1 = opaque, blending off).
    faded: std::cell::Cell<f32>,
    /// Toward the characters' light, world space (set by begin).
    to_light: std::cell::Cell<Vec3>,
}

impl Program {
    pub fn new() -> Result<Self> {
        let vs = compile(GL_CG_VERTEX_SHADER_EXT, VS, "character vertex")?;
        let fs = compile(GL_CG_FRAGMENT_SHADER_EXT, FS, "character fragment")?;
        let prog = link(vs, fs, "character", &["p0", "p1", "n0", "n1", "bi", "texcoord"])?;
        unsafe {
            glUseProgram(prog);
            glUniform1i(uniform(prog, "tex"), 0);
        }
        Ok(Program {
            prog,
            mvp: uniform(prog, "mvp"),
            light: uniform(prog, "light"),
            bones: uniform(prog, "bones"),
            alpha_ref: uniform(prog, "alphaRef"),
            fog_range: uniform(prog, "fogRange"),
            fog_color: uniform(prog, "fogColor"),
            ambient: uniform(prog, "ambient"),
            light_color: uniform(prog, "lightColor"),
            lamp_dir: uniform(prog, "lampDir"),
            lamp_color: uniform(prog, "lampColor"),
            fade: uniform(prog, "fade"),
            faded: std::cell::Cell::new(1.0),
            to_light: std::cell::Cell::new(SUN),
        })
    }

    /// Before a run of `draw`s.
    pub fn begin(&self, atmos: &super::zone::Atmos) {
        unsafe {
            glUseProgram(self.prog);
            glUniform2f(self.fog_range, atmos.fog_range[0], atmos.fog_range[1]);
            glUniform3f(self.fog_color, atmos.fog[0], atmos.fog[1], atmos.fog[2]);
            let [r, g, b] = atmos.actor_ambient;
            glUniform3f(self.ambient, r, g, b);
            let [r, g, b] = atmos.actor_color;
            glUniform3f(self.light_color, r, g, b);
            self.to_light.set(-Vec3::from(atmos.actor_dir));
            glDisable(GL_BLEND);
            glDepthMask(GL_TRUE);
            glDisable(GL_CULL_FACE);
            glUniform1f(self.alpha_ref, 0.25);
            glUniform1f(self.fade, 1.0);
            self.faded.set(1.0);
            for i in 0..6 {
                glEnableVertexAttribArray(i);
            }
        }
    }

    /// The next characters' alpha (an event's op 0x6c fade): below 1 they blend over what is drawn, depth still
    /// written; 1 is opaque again.
    pub fn set_fade(&self, a: f32) {
        let a = a.clamp(0.0, 1.0);
        if (a - self.faded.get()).abs() < 1.0 / 512.0 {
            return;
        }
        unsafe {
            glUniform1f(self.fade, a);
            if a < 1.0 {
                glEnable(GL_BLEND);
                glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            } else {
                glDisable(GL_BLEND);
            }
        }
        self.faded.set(a);
    }

    /// After them: the zone's program takes three attributes.
    pub fn end(&self) {
        self.set_fade(1.0);
        unsafe {
            for i in 3..6 {
                glDisableVertexAttribArray(i);
            }
        }
    }

    /// One character: `model` its model matrix (scale included), `world` its posed bones, `lamp` its floor's point
    /// lights as one (toward them, world space, and the colour). Returns (draws, triangles).
    pub fn draw(
        &self,
        a: &ActorGpu,
        vp: &Mat4,
        model: &Mat4,
        world: &[BoneXf],
        rows: &mut Vec<[f32; 4]>,
        lamp: Option<(Vec3, [f32; 3])>,
    ) -> (u32, u32) {
        rows.clear();
        for &k in a.palette.iter().take(MAX_BONES) {
            let b = world.get(k as usize).copied().unwrap_or(BoneXf::IDENTITY);
            let x = Mat4::from_scale_rotation_translation(b.s, b.q, b.t);
            rows.extend([x.row(0).to_array(), x.row(1).to_array(), x.row(2).to_array()]);
        }
        let mvp = *vp * *model;
        // Toward the sun in model space (the model matrix's rotation, its scale divided out).
        let light = (glam::Mat3::from_mat4(*model).inverse() * self.to_light.get()).normalize_or(Vec3::NEG_Y);
        let (mut draws, mut tris) = (0, 0);
        unsafe {
            glUniformMatrix4fv(self.mvp, 1, GL_FALSE, mvp.to_cols_array().as_ptr());
            glUniform3f(self.light, light.x, light.y, light.z);
            let (dir, [r, g, b]) = lamp.unwrap_or((Vec3::NEG_Y, [0.0; 3]));
            let dir = (glam::Mat3::from_mat4(*model).inverse() * dir).normalize_or(Vec3::NEG_Y);
            glUniform3f(self.lamp_dir, dir.x, dir.y, dir.z);
            glUniform3f(self.lamp_color, r, g, b);
            glUniform4fv(self.bones, rows.len() as GLsizei, rows.as_ptr().cast());
            // The first GL error of each look's bone upload, once (run 003's were silent).
            if !a.checked.get() {
                a.checked.set(true);
                let e = glGetError();
                if e != 0 {
                    log::warn!("bone upload ({} rows): GL error {e:#x}", rows.len());
                }
            }
            let s = std::mem::size_of::<SkinVertex>() as GLsizei;
            // The texture bound last in this character (its parts often share one).
            let mut bound = None;
            for p in &a.parts {
                glBindBuffer(GL_ARRAY_BUFFER, p.vbo);
                glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, s, std::ptr::null());
                glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, s, 16 as *const c_void);
                glVertexAttribPointer(2, 3, GL_FLOAT, GL_FALSE, s, 32 as *const c_void);
                glVertexAttribPointer(3, 3, GL_FLOAT, GL_FALSE, s, 44 as *const c_void);
                glVertexAttribPointer(4, 2, GL_FLOAT, GL_FALSE, s, 56 as *const c_void);
                glVertexAttribPointer(5, 2, GL_FLOAT, GL_FALSE, s, 64 as *const c_void);
                glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, p.ibo);
                for &(tex, first, count) in &p.groups {
                    if bound != Some(tex) {
                        glBindTexture(GL_TEXTURE_2D, tex);
                        bound = Some(tex);
                    }
                    glDrawElements(GL_TRIANGLES, count, GL_UNSIGNED_SHORT, (first as usize * 2) as *const c_void);
                    draws += 1;
                    tris += count as u32 / 3;
                }
            }
        }
        (draws, tris)
    }
}

struct PartGpu {
    vbo: GLuint,
    ibo: GLuint,
    /// (texture, first index, index count).
    groups: Vec<(GLuint, i32, i32)>,
}

/// A loaded look on the GPU: its textures and skinned parts.
pub struct ActorGpu {
    _textures: TextureSet,
    parts: Vec<PartGpu>,
    pub tex_bytes: usize,
    /// SkinMesh::palette: the skeleton bone behind each shader bone.
    palette: Vec<u16>,
    checked: std::cell::Cell<bool>,
}

impl ActorGpu {
    pub fn upload(textures: &[crate::dat::zone::Texture], mesh: &SkinMesh) -> Self {
        let set = TextureSet::upload(textures);
        // The parts merged into one vertex / index buffer, the indices grouped by texture: a character is one set
        // of attribute pointers and a draw per texture (vitaGL copies the program's whole uniform block, the
        // bones included, at every draw; Norg's 16 characters took ~5 ms of GL on the console, run 091). The
        // characters are opaque with an alpha test (no blending), so the draw order among parts does not matter.
        // Parts kept apart only if the merged vertices would not fit 16-bit indices.
        let total: usize = mesh.parts.iter().map(|p| p.verts.len()).sum();
        let parts = if mesh.parts.len() > 1 && total <= u16::MAX as usize + 1 {
            let mut verts = Vec::with_capacity(total);
            // By texture, in first-use order: its indices (rebased).
            let mut by_tex: Vec<(GLuint, Vec<u16>)> = Vec::new();
            for p in &mesh.parts {
                let base = verts.len() as u16;
                verts.extend_from_slice(&p.verts);
                for (name, first, count) in &p.groups {
                    let t = set.get(name);
                    let k = match by_tex.iter().position(|b| b.0 == t) {
                        Some(k) => k,
                        None => {
                            by_tex.push((t, Vec::new()));
                            by_tex.len() - 1
                        }
                    };
                    let range = *first as usize..(*first + *count) as usize;
                    by_tex[k].1.extend(p.indices.get(range).unwrap_or(&[]).iter().map(|&i| i + base));
                }
            }
            let mut indices = Vec::new();
            let mut groups = Vec::new();
            for (t, ix) in by_tex {
                groups.push((t, indices.len() as i32, ix.len() as i32));
                indices.extend(ix);
            }
            vec![PartGpu {
                vbo: buffer(GL_ARRAY_BUFFER, as_bytes(&verts)),
                ibo: buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&indices)),
                groups,
            }]
        } else {
            mesh.parts
                .iter()
                .map(|p| PartGpu {
                    vbo: buffer(GL_ARRAY_BUFFER, as_bytes(&p.verts)),
                    ibo: buffer(GL_ELEMENT_ARRAY_BUFFER, as_bytes(&p.indices)),
                    groups: p.groups.iter().map(|(name, first, count)| (set.get(name), *first, *count)).collect(),
                })
                .collect()
        };
        let tex_bytes = set.bytes;
        ActorGpu { _textures: set, parts, palette: mesh.palette.clone(), checked: Default::default(), tex_bytes }
    }
}

impl Drop for ActorGpu {
    fn drop(&mut self) {
        let bufs: Vec<GLuint> = self.parts.iter().flat_map(|p| [p.vbo, p.ibo]).collect();
        unsafe { glDeleteBuffers(bufs.len() as GLsizei, bufs.as_ptr()) };
    }
}
