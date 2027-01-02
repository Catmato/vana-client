//! The Windows exe: its icon (assets/vana-client.rc) linked into the binaries, through rc.exe (MSVC) or windres (MinGW,
//! cross builds too; RC_<target> or RC names another compiler), and a 16 MB main-thread stack. The PS Vita's
//! (vita/build.sh): vitaGL and the SCE libraries it needs.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => windows(),
        Ok("vita") => vita(),
        _ => {}
    }
}

/// vitaGL and what it needs (its samples' LIBS) and the pad, as one group so their order doesn't matter.
fn vita() {
    let libs = [
        "vitaGL",
        "vitashark",
        "SceShaccCgExt",
        "mathneon",
        "stdc++",
        "taihen_stub",
        "SceShaccCg_stub",
        "SceKernelDmacMgr_stub",
        "SceGxm_stub",
        "SceDisplay_stub",
        "SceAppMgr_stub",
        "SceCommonDialog_stub",
        "SceCtrl_stub",
        "SceAudio_stub",
        "ScePower_stub",
        "SceRtc_stub",
        "SceLibKernel_stub",
        "SceKernelThreadMgr_stub",
        "SceSysmodule_stub",
        "SceSysmem_stub",
        "SceIme_stub",
        "SceHid_stub",
        // The installer's RAR5 reader (vita/rar5.rs) and what the SDK's libarchive was built with.
        "archive",
        "zstd",
        "bz2",
        "z",
        "c",
        "m",
    ];
    // VANA_VITAGL_DIR: a folder holding another libvitaGL.a (e.g. one built with other vitaGL Makefile flags), searched
    // before the SDK's.
    println!("cargo:rerun-if-env-changed=VANA_VITAGL_DIR");
    if let Ok(dir) = std::env::var("VANA_VITAGL_DIR") {
        println!("cargo:rerun-if-changed={dir}/libvitaGL.a");
        println!("cargo:rustc-link-arg-bins=-L{dir}");
    }
    // VANA_ARCHIVE_DIR (vita/build.sh): libarchive with its allocator renamed to vita/alloc.rs's vana_c_*.
    println!("cargo:rerun-if-env-changed=VANA_ARCHIVE_DIR");
    if let Ok(dir) = std::env::var("VANA_ARCHIVE_DIR") {
        println!("cargo:rerun-if-changed={dir}/libarchive.a");
        println!("cargo:rustc-link-arg-bins=-L{dir}");
    }
    println!("cargo:rustc-link-arg-bins=-Wl,--start-group");
    for l in libs {
        println!("cargo:rustc-link-arg-bins=-l{l}");
    }
    println!("cargo:rustc-link-arg-bins=-Wl,--end-group");
}

fn windows() {
    // Windows gives the main thread 1 MB of stack (Linux 8): a debug build's frames overflow it at start.
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => println!("cargo:rustc-link-arg-bins=/STACK:16777216"),
        Ok("gnu") => println!("cargo:rustc-link-arg-bins=-Wl,--stack,16777216"),
        _ => {}
    }
    println!("cargo:rerun-if-changed=assets/vana-client.rc");
    println!("cargo:rerun-if-changed=assets/vana-client.ico");
    // rc.exe looks for the icon in its include dirs, not beside the .rc.
    let assets = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    if let Err(e) = embed_resource::compile("assets/vana-client.rc", embed_resource::ParamsIncludeDirs([assets]))
        .manifest_optional()
    {
        println!("cargo:warning=no exe icon: {e}");
    }
}
