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

cp "$workspace/Cargo.lock" "$CARGO_TARGET_DIR.Cargo.lock"
trap 'cp "$CARGO_TARGET_DIR.Cargo.lock" "$workspace/Cargo.lock"' EXIT
cd "$crate"
# The build number the app shows (vita/mod.rs BUILD): `VANA_BUILD=060 bash vita/build.sh`.
export VANA_BUILD=${VANA_BUILD:-}
[ -n "$VANA_BUILD" ] || echo "note: VANA_BUILD not set: the app will show build dev" >&2
cargo vita build vpk "$@" -- --release --no-default-features --config "patch.crates-io.ring.path=\"$ring_vita\""
ls -la "$CARGO_TARGET_DIR/armv7-sony-vita-newlibeabihf/release/"*.vpk
