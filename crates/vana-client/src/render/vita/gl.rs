//! The GL / vitaGL entry points the Vita renderer uses (vitaGL.h; vitashark.h for the shader compiler's messages).
//! Linked by build.rs's Vita branch.
#![allow(non_snake_case, non_upper_case_globals)]

use std::ffi::{c_char, c_void};

pub type GLenum = u32;
pub type GLuint = u32;
pub type GLint = i32;
pub type GLsizei = i32;
pub type GLfloat = f32;
pub type GLboolean = u8;
pub type GLbitfield = u32;
pub type GLsizeiptr = isize;

pub const GL_FALSE: GLboolean = 0;
pub const GL_TRUE: GLboolean = 1;

pub const GL_DEPTH_BUFFER_BIT: GLbitfield = 0x0100;
pub const GL_COLOR_BUFFER_BIT: GLbitfield = 0x4000;

pub const GL_TRIANGLES: GLenum = 0x0004;
pub const GL_LEQUAL: GLenum = 0x0203;
pub const GL_LESS: GLenum = 0x0201;
pub const GL_SRC_COLOR: GLenum = 0x0300;
pub const GL_DST_ALPHA: GLenum = 0x0304;
pub const GL_TEXTURE0: GLenum = 0x84C0;
pub const GL_ZERO: GLenum = 0;
pub const GL_ONE: GLenum = 1;
pub const GL_DST_COLOR: GLenum = 0x0306;
pub const GL_FUNC_ADD: GLenum = 0x8006;
pub const GL_FUNC_REVERSE_SUBTRACT: GLenum = 0x800B;
pub const GL_SRC_ALPHA: GLenum = 0x0302;
pub const GL_ONE_MINUS_SRC_ALPHA: GLenum = 0x0303;
pub const GL_CW: GLenum = 0x0900;
pub const GL_CCW: GLenum = 0x0901;
pub const GL_BACK: GLenum = 0x0405;
pub const GL_CULL_FACE: GLenum = 0x0B44;
pub const GL_POLYGON_OFFSET_FILL: GLenum = 0x8037;
pub const GL_DEPTH_TEST: GLenum = 0x0B71;
pub const GL_BLEND: GLenum = 0x0BE2;
pub const GL_TEXTURE_2D: GLenum = 0x0DE1;
pub const GL_BYTE: GLenum = 0x1400;
pub const GL_UNSIGNED_BYTE: GLenum = 0x1401;
pub const GL_UNSIGNED_SHORT: GLenum = 0x1403;
pub const GL_FLOAT: GLenum = 0x1406;
pub const GL_RGBA: GLenum = 0x1908;
pub const GL_LINEAR: GLint = 0x2601;
pub const GL_REPEAT: GLint = 0x2901;
pub const GL_CLAMP_TO_EDGE: GLint = 0x812F;
pub const GL_FRAMEBUFFER: GLenum = 0x8D40;
pub const GL_READ_FRAMEBUFFER: GLenum = 0x8CA8;
pub const GL_DRAW_FRAMEBUFFER: GLenum = 0x8CA9;
pub const GL_MIRRORED_REPEAT: GLint = 0x8370;
pub const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
pub const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
pub const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
pub const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
pub const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
pub const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
pub const GL_ARRAY_BUFFER: GLenum = 0x8892;
pub const GL_ELEMENT_ARRAY_BUFFER: GLenum = 0x8893;
pub const GL_STATIC_DRAW: GLenum = 0x88E4;
pub const GL_DYNAMIC_DRAW: GLenum = 0x88E8;
pub const GL_STREAM_DRAW: GLenum = 0x88E0;
pub const GL_COMPILE_STATUS: GLenum = 0x8B81;
pub const GL_LINK_STATUS: GLenum = 0x8B82;
pub const GL_COMPRESSED_RGBA_S3TC_DXT1_EXT: GLenum = 0x83F1;
pub const GL_COMPRESSED_RGBA_S3TC_DXT3_EXT: GLenum = 0x83F2;
pub const GL_CG_VERTEX_SHADER_EXT: GLenum = 0x890E;
pub const GL_CG_FRAGMENT_SHADER_EXT: GLenum = 0x890F;

/// vglMemType.
pub const VGL_MEM_VRAM: i32 = 0;
pub const VGL_MEM_RAM: i32 = 1;
pub const VGL_MEM_PHYCONT: i32 = 2;
/// SCE_GXM_MULTISAMPLE_NONE.
pub const MSAA_NONE: i32 = 0;

/// vitashark.h shark_type.
pub const SHARK_VERTEX_SHADER: i32 = 0;
pub const SHARK_FRAGMENT_SHADER: i32 = 1;

unsafe extern "C" {
    // vitashark (linked with vitaGL): the runtime CG compiler vitaGL uses, called directly only to get its messages.
    /// Loads ur0:data/libshacccg.suprx (path null). Returns 0, or sceKernelLoadStartModule's error code; once loaded,
    /// later calls (vitaGL's own, at the first glCompileShader) return 0 at once.
    pub fn shark_init(path: *const c_char) -> i32;
    pub fn shark_install_log_cb(cb: Option<unsafe extern "C" fn(msg: *const c_char, level: i32, line: i32)>);
    pub fn shark_compile_shader(src: *const c_char, size: *mut u32, kind: i32) -> *mut c_void;
    pub fn shark_clear_output();
    /// The shader compiler's settings for every shader compiled after it (vitaGL custom_shaders.c: opt level 0..4 =
    /// SHARK_OPT_SLOW..UNSAFE; its defaults 3 (FAST), fastmath 1, fastprecision 0, fastint 1).
    pub fn vglSetupRuntimeShaderCompiler(opt_level: i32, fastmath: i32, fastprecision: i32, fastint: i32);

    /// Returns GL_TRUE when the resolution fell back to the display's maximum, not a success flag (vgl.c).
    pub fn vglInitExtended(pool_size: i32, width: i32, height: i32, ram_threshold: i32, msaa: i32) -> GLboolean;
    pub fn vglSwapBuffers(has_commondialog: GLboolean);
    pub fn vglWaitVblankStart(enable: GLboolean);
    pub fn vglMemFree(kind: i32) -> usize;
    pub fn vglMemTotal(kind: i32) -> usize;
    pub fn glReadPixels(x: GLint, y: GLint, w: GLsizei, h: GLsizei, format: GLenum, kind: GLenum, data: *mut c_void);

    pub fn glGetError() -> GLenum;
    pub fn glClearColor(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat);
    pub fn glClear(mask: GLbitfield);
    pub fn glViewport(x: GLint, y: GLint, w: GLsizei, h: GLsizei);
    pub fn glEnable(cap: GLenum);
    pub fn glDisable(cap: GLenum);
    pub fn glDepthFunc(func: GLenum);
    pub fn glPolygonOffset(factor: GLfloat, units: GLfloat);
    pub fn glDepthMask(flag: GLboolean);
    pub fn glBlendFunc(s: GLenum, d: GLenum);
    pub fn glBlendFuncSeparate(s_rgb: GLenum, d_rgb: GLenum, s_a: GLenum, d_a: GLenum);
    pub fn glGenFramebuffers(n: GLsizei, fbs: *mut GLuint);
    pub fn glDeleteFramebuffers(n: GLsizei, fbs: *const GLuint);
    pub fn glBindFramebuffer(target: GLenum, fb: GLuint);
    pub fn glBlitFramebuffer(
        sx0: GLint,
        sy0: GLint,
        sx1: GLint,
        sy1: GLint,
        dx0: GLint,
        dy0: GLint,
        dx1: GLint,
        dy1: GLint,
        mask: GLbitfield,
        filter: GLenum,
    );
    /// vitaGL: the framebuffer's depth stored at a scene's end and loaded at the next one's start (0: the screen).
    pub fn vglSetFramebufferStoreLoadMode(fb: GLuint, store: GLboolean, load: GLboolean);
    pub fn glFramebufferTexture2D(target: GLenum, attachment: GLenum, textarget: GLenum, tex: GLuint, level: GLint);
    pub fn glCheckFramebufferStatus(target: GLenum) -> GLenum;
    pub fn glCullFace(mode: GLenum);
    pub fn glFrontFace(mode: GLenum);

    pub fn glGenBuffers(n: GLsizei, out: *mut GLuint);
    pub fn glDeleteBuffers(n: GLsizei, bufs: *const GLuint);
    pub fn glBindBuffer(target: GLenum, buf: GLuint);
    pub fn glBufferData(target: GLenum, size: GLsizeiptr, data: *const c_void, usage: GLenum);

    pub fn glGenTextures(n: GLsizei, out: *mut GLuint);
    pub fn glDeleteTextures(n: GLsizei, tex: *const GLuint);
    pub fn glBindTexture(target: GLenum, tex: GLuint);
    pub fn glTexParameteri(target: GLenum, name: GLenum, value: GLint);
    pub fn glTexImage2D(
        target: GLenum,
        level: GLint,
        internal: GLint,
        w: GLsizei,
        h: GLsizei,
        border: GLint,
        format: GLenum,
        kind: GLenum,
        data: *const c_void,
    );
    pub fn glCompressedTexImage2D(
        target: GLenum,
        level: GLint,
        internal: GLenum,
        w: GLsizei,
        h: GLsizei,
        border: GLint,
        size: GLsizei,
        data: *const c_void,
    );

    pub fn glCreateShader(kind: GLenum) -> GLuint;
    pub fn glShaderSource(shader: GLuint, count: GLsizei, src: *const *const c_char, len: *const GLint);
    pub fn glCompileShader(shader: GLuint);
    pub fn glGetShaderiv(shader: GLuint, name: GLenum, out: *mut GLint);
    pub fn glGetShaderInfoLog(shader: GLuint, max: GLsizei, len: *mut GLsizei, log: *mut c_char);
    pub fn glCreateProgram() -> GLuint;
    pub fn glAttachShader(program: GLuint, shader: GLuint);
    pub fn glBindAttribLocation(program: GLuint, index: GLuint, name: *const c_char);
    pub fn glLinkProgram(program: GLuint);
    pub fn glGetProgramiv(program: GLuint, name: GLenum, out: *mut GLint);
    pub fn glUseProgram(program: GLuint);
    pub fn glGetUniformLocation(program: GLuint, name: *const c_char) -> GLint;
    pub fn glUniformMatrix4fv(loc: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    pub fn glUniform1f(loc: GLint, v: GLfloat);
    pub fn glUniform1i(loc: GLint, v: GLint);
    pub fn glUniform3f(loc: GLint, x: GLfloat, y: GLfloat, z: GLfloat);
    pub fn glUniform2f(loc: GLint, x: GLfloat, y: GLfloat);
    pub fn glUniform1fv(loc: GLint, count: GLsizei, value: *const GLfloat);
    pub fn glUniform4f(loc: GLint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat);
    pub fn glUniform4fv(loc: GLint, count: GLsizei, value: *const GLfloat);

    pub fn glEnableVertexAttribArray(index: GLuint);
    pub fn glDisableVertexAttribArray(index: GLuint);
    pub fn glVertexAttribPointer(
        index: GLuint,
        size: GLint,
        kind: GLenum,
        normalized: GLboolean,
        stride: GLsizei,
        offset: *const c_void,
    );
    pub fn glDrawElements(mode: GLenum, count: GLsizei, kind: GLenum, offset: *const c_void);
    pub fn glDrawArrays(mode: GLenum, first: GLint, count: GLsizei);
    pub fn glBlendEquation(mode: GLenum);
    pub fn glActiveTexture(texture: GLenum);
    pub fn glColorMask(r: GLboolean, g: GLboolean, b: GLboolean, a: GLboolean);
}
