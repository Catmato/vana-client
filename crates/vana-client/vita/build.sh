#!/usr/bin/env bash
# Builds the PS Vita VPK (target armv7-sony-vita-newlibeabihf). Run on Linux / WSL with VitaSDK (vdpm, vitaGL
# installed), a nightly rustup toolchain with rust-src, and `cargo install --locked cargo-vita`.
#
# Two things the desktop build never sees:
# - vita.x (here) is binutils' default arm-vita-eabi linker script with 8 KiB more between the text and data
#   segments: rustc's links can end text just short of a 64 KiB boundary, and vita-elf-create then fails with
#   "Cannot allocate N bytes for SCE data at end of segment 0; segment 1 overlaps".
# - ring 0.17.14 builds its ARM assembly only for the targets in its build.rs LINUX_ABI list, which lacks "vita"
#   (the link is then short of bn_mul_mont_nohw and the rest). A copy of the registry's ring, with "vita" added, is
#   patched in for this build only (cargo --config), outside the repository; Cargo.lock is put back afterwards.
#
# Arguments go to cargo-vita (`--update --vita-ip <ip>` sends eboot.bin to the console over its FTP server).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
crate=$(cd "$here/.." && pwd)
workspace=$(cd "$crate/../.." && pwd)
export VITASDK=${VITASDK:-$HOME/vitasdk}
export PATH=$VITASDK/bin:$PATH
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/vana-vita/target}
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-T,$here/vita.x"

ring_version=0.17.14
ring_src=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/ring-$ring_version 2>/dev/null | head -1 || true)
if [ -z "$ring_src" ]; then
    (cd "$workspace" && cargo fetch)
    ring_src=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/ring-$ring_version | head -1)
fi
ring_vita=$(dirname "$CARGO_TARGET_DIR")/ring-$ring_version-vita
mkdir -p "$CARGO_TARGET_DIR"
if [ ! -f "$ring_vita/.patched" ]; then
    rm -rf "$ring_vita"
    cp -r "$ring_src" "$ring_vita"
    # After "solaris", in LINUX_ABI: the Vita is ELF with the Linux ARM EABI.
    sed -i 's|^    "solaris",$|    "solaris",\n    // vana-client vita/build.sh: the PS Vita (armv7-sony-vita-newlibeabihf), ELF with the Linux ARM EABI.\n    "vita",|' \
        "$ring_vita/build.rs"
    grep -q '^    "vita",$' "$ring_vita/build.rs" || { echo "ring's build.rs: LINUX_ABI not found" >&2; exit 1; }
    touch "$ring_vita/.patched"
fi

# Lua 5.4 for mlua (Cargo.toml's Vita mlua has no "vendored": lua-src refuses targets it doesn't know). The sources
# are lua-src's own copy, compiled as it would for any other target (LUA_COMPAT_5_3, LUA_UCID, no OS defines: ANSI C
# only), into a static library mlua-sys links through LUA_LIB / LUA_LIB_NAME / LUA_LINK.
lua_src=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/lua-src-*/lua-5.4.* 2>/dev/null | sort -V | tail -1 || true)
if [ -z "$lua_src" ]; then
    (cd "$workspace" && cargo fetch)
    lua_src=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/lua-src-*/lua-5.4.* | sort -V | tail -1)
fi
lua_vita=$(dirname "$CARGO_TARGET_DIR")/$(basename "$lua_src")-vita
if [ ! -f "$lua_vita/liblua54.a" ]; then
    rm -rf "$lua_vita.tmp"
    mkdir -p "$lua_vita.tmp"
    for c in "$lua_src"/*.c; do
        arm-vita-eabi-gcc -O2 -fno-common -DLUA_COMPAT_5_3 -DLUA_UCID -I"$lua_src" -c "$c"             -o "$lua_vita.tmp/$(basename "${c%.c}").o"
    done
    arm-vita-eabi-ar rcs "$lua_vita.tmp/liblua54.a" "$lua_vita.tmp"/*.o
    rm -rf "$lua_vita"
    mv "$lua_vita.tmp" "$lua_vita"
fi
export LUA_LIB=$lua_vita LUA_LIB_NAME=lua54 LUA_LINK=static

# The SDK's libarchive (the installer's RAR5 reader, vita/rar5.rs) with its malloc / calloc / realloc / free renamed
# to vana_c_* (vita/alloc.rs): its 32 MiB dictionary windows then come from the big-block region like Rust's big
# blocks. newlib's own side holds only what the region leaves (~34 MiB in use at the install screen), so its callocs
# failed and the first decode answered ARCHIVE_FATAL with no message (emulator runs 341-344). Linked through build.rs's
# VANA_ARCHIVE_DIR.
archive_dir=$(dirname "$CARGO_TARGET_DIR")/libarchive-vana
archive_sdk=$VITASDK/arm-vita-eabi/lib/libarchive.a
if [ ! -f "$archive_dir/libarchive.a" ] || [ "$archive_sdk" -nt "$archive_dir/libarchive.a" ]; then
    mkdir -p "$archive_dir"
    arm-vita-eabi-objcopy --redefine-sym malloc=vana_c_malloc --redefine-sym calloc=vana_c_calloc \
        --redefine-sym realloc=vana_c_realloc --redefine-sym free=vana_c_free "$archive_sdk" "$archive_dir/libarchive.a.tmp"
    mv "$archive_dir/libarchive.a.tmp" "$archive_dir/libarchive.a"
fi
export VANA_ARCHIVE_DIR=$archive_dir

# vitaGL with its vertex layout cache (HAVE_VERTEX_LAYOUT_CACHE): the SDK's package is built without it, so every
# draw re-derived its vertex attributes and looked up a patched vertex program (console, 2026-12-14: scenery 8-13%
# faster, Al'Taieu's open view 12.1 -> 10.8 ms). The same commit and NO_DEBUG as vitasdk's package otherwise; built
# once beside the target dir and linked through build.rs's VANA_VITAGL_DIR. Set VANA_VITAGL_DIR yourself to use
# another (empty: the SDK's).
vitagl_commit=a226645aa83088ec6824b3e2c695c9bdf5b51217
vitagl_dir=$(dirname "$CARGO_TARGET_DIR")/vitagl-${vitagl_commit:0:7}-layoutcache
if [ -z "${VANA_VITAGL_DIR+set}" ] && [ ! -f "$vitagl_dir/libvitaGL.a" ]; then
    rm -rf "$vitagl_dir.src"
    git clone -q https://github.com/Rinnegatamante/vitaGL "$vitagl_dir.src"
    git -C "$vitagl_dir.src" checkout -q "$vitagl_commit"
    make -C "$vitagl_dir.src" NO_DEBUG=1 HAVE_VERTEX_LAYOUT_CACHE=1 -j"$(nproc)" > "$vitagl_dir.log" 2>&1
    mkdir -p "$vitagl_dir"
    cp "$vitagl_dir.src/libvitaGL.a" "$vitagl_dir/"
    rm -rf "$vitagl_dir.src"
fi
if [ -z "${VANA_VITAGL_DIR+set}" ]; then
    export VANA_VITAGL_DIR=$vitagl_dir
elif [ -z "$VANA_VITAGL_DIR" ]; then
    unset VANA_VITAGL_DIR
fi

# The USB keyboard plugin (vita/usbkbd, C, CMake + VitaSDK): built each time (a second or two) beside the target
# dir and copied into vita/static, the VPK's assets folder (Cargo.toml), as ux0:app/VANACLI01/usbkbd.skprx.
usbkbd_build=$(dirname "$CARGO_TARGET_DIR")/usbkbd-build
mkdir -p "$usbkbd_build" "$here/static"
cmake -S "$here/usbkbd" -B "$usbkbd_build" > "$usbkbd_build.log" 2>&1 || { cat "$usbkbd_build.log" >&2; exit 1; }
make -C "$usbkbd_build" >> "$usbkbd_build.log" 2>&1 || { cat "$usbkbd_build.log" >&2; exit 1; }
cp "$usbkbd_build/usbkbd.skprx" "$here/static/usbkbd.skprx"

cp "$workspace/Cargo.lock" "$CARGO_TARGET_DIR.Cargo.lock"
trap 'cp "$CARGO_TARGET_DIR.Cargo.lock" "$workspace/Cargo.lock"' EXIT
cd "$crate"
# The build number the app shows (vita/mod.rs BUILD): `VANA_BUILD=060 bash vita/build.sh`.
export VANA_BUILD=${VANA_BUILD:-}
[ -n "$VANA_BUILD" ] || echo "note: VANA_BUILD not set: the app will show build dev" >&2
cargo vita build vpk "$@" -- --release --no-default-features --config "patch.crates-io.ring.path=\"$ring_vita\""
ls -la "$CARGO_TARGET_DIR/armv7-sony-vita-newlibeabihf/release/"*.vpk
