# vana-client on the PS Vita and PS TV

A native port of vana-client to the PlayStation Vita and PlayStation TV. It runs on the console itself, reading
the game's data from the memory card and talking to a [LandSandBoat](https://github.com/LandSandBoat/server) (LSB)
server, the same as the desktop client. It is an early, playable build: you can log in, walk, fight, cast, talk
to NPCs and enter towns' interiors, with music, sound and most effects.

## What you need

- **A PS Vita or PS TV with custom firmware** (HENkaku / Ensō or h-encore) and **VitaShell**.
- **`libshacccg.suprx`** in `ur0:data/`. vitaGL, the graphics library the client uses, compiles its shaders with
  it at start. Extract it from your own console with [ShaRKF00D](https://github.com/Rinnegatamante/ShaRKF00D);
  most homebrew made with vitaGL needs the same file, so you may have it already.
- **About 14 GB free** on `ux0:` for the game files (a memory card, SD2Vita, or USB storage on a PS TV).
- **The game's files from a PC install of FINAL FANTASY XI** (Windows; the `FINAL FANTASY XI` folder, with
  `VTABLE.DAT`, the `ROM` folders and the `sound` folders). The client contains no game data.
- **An account on an LSB server** and a character already made on it. The Vita client has no character creation:
  make the character with the desktop client first.
- A DualShock controller on a PS TV is recommended: L2, R2, L3 and R3 exist only there (see Controls).

## Installing

1. Download `vana-client-vita-buildNNN.vpk` from this fork's
   [releases page](https://github.com/Catmato/vana-client/releases) and install it with VitaShell (copy it to the
   console, open it, confirm). The app's title id is `VANACLI01`.
2. Copy the whole `FINAL FANTASY XI` folder from the PC to `ux0:data/vana-client/FINAL FANTASY XI` (VitaShell's
   FTP server or a USB connection; it is ~13.6 GB, so FTP takes several hours). The client looks for
   `ux0:data/vana-client/FINAL FANTASY XI/VTABLE.DAT`.
3. Create `ux0:data/vana-client/vita.txt` with your server and login, one `key=value` a line:

   ```text
   host=your.server.address
   user=your_account
   password=your_password
   character=YourCharacter
   ```

   The password is kept in plain text on the memory card: delete the line, or the file, if others use the console.
   `character` is optional (default: the first on the account). Other keys, all optional:

   | Key | Default | Meaning |
   |---|---|---|
   | `auth_port` | 54231 | The server's login port |
   | `far` | 200 | Draw distance limit |
   | `fov` | 50 | Field of view, degrees |
   | `vsync` | 1 | 0 lets the frame rate run unsynced |
   | `invert_y` | 1 | Right stick up looks up (0: the opposite) |

   For other server ports or another client version string, copy the desktop client's `config.json` beside it
   (`ux0:data/vana-client/config.json`); its server ports and version are read from there.
4. Start vana-client from the LiveArea.

## Controls

| Button | What it does |
|---|---|
| Left stick | Move (pushed far: run) |
| Right stick | Camera |
| D-pad up / down | Zoom |
| D-pad right / left | Next / previous target (scroll the large chat log while it is open) |
| CROSS | Talk to an NPC or door; otherwise the action menu (attack, magic, abilities, weapon skills) |
| CIRCLE | Clear the target; back out of a menu |
| SQUARE | Dismount, or disengage while engaged |
| TRIANGLE | Large chat log |
| START | Main menu (Status, Equipment, Magic, Items, Abilities, Key Items, Config, Communication, Log out...) |
| SELECT | Screenshot (saved in `ux0:data/vana-client/logs/`) |
| L3 (PS TV + DualShock) | First-person view on / off |
| R3 (PS TV + DualShock) | Lock-on: the camera and your facing stay on the target; the left stick circles it and closes in |
| L2 + D-pad left / right (PS TV + DualShock) | Turn exactly 90 degrees |

On a handheld Vita, first person is also in the debug menu (the main menu's first row). The debug menu also has
the on-screen keyboard for chat lines and `/` commands, a history of lines sent, GM commands and warps (GM
accounts only), forced weather and time of day (this client only), volumes and test spots.

Typing: the system keyboard, from the debug menu's "Type a line". Lines starting with `/` are commands (`/say`,
`/party`, `/tell`, `/ma "Cure" <me>`, emotes...), `!` lines are the server's GM commands, anything else is said.
A USB keyboard does not type on a PS TV.

## Not there yet

Macros (the Macro Palette), View House, Region Info, the Help Desk and character creation. Partly done: the map
(no markers, Wide Scan or other maps), linkshells (no member list, naming or setting the message), the bazaar
(setting prices only, not buying from others), search (area and name only). Long zone loads (a few seconds, up to
~12 in the biggest zones) freeze the screen while they run.

Performance: 60 fps in most towns and fields on a PS TV. The slowest places are those with heavy scenery or
effects (The Garden of Ru'Hmet, Walk of Echoes' confluxes, Al'Taieu, Western Adoulin), at roughly 25-50 fps. Large
translucent effects right in front of the camera can still halve the frame rate while they fill the screen. The
Config menu's "Scene resolution" (Auto by default) lowers the 3D view's resolution when the GPU falls behind.

## Reporting problems

Every run writes a log, `ux0:data/vana-client/logs/run_NNN.txt`, with screenshots beside it. A crash also leaves
`ux0:data/psp2core-*.psp2dmp`. Attach the log (and the dump, with the build number shown under the FPS counter)
to an issue on this fork. Logs never contain your password.

## Building from source

On Linux or WSL (Ubuntu 22.04 tested):

1. Install [VitaSDK](https://vitasdk.org/) and, with `vdpm`, vitaGL and its dependencies.
2. Install a nightly Rust toolchain with `rust-src` (`rustup toolchain install nightly --component rust-src`) and
   `cargo install --locked cargo-vita`.
3. From the repository: `VANA_BUILD=123 bash crates/vana-client/vita/build.sh` (`VANA_BUILD` is the number the app
   shows; without it, "dev"). The VPK lands in `$CARGO_TARGET_DIR/armv7-sony-vita-newlibeabihf/release/`
   (default `~/vana-vita/target`).

`vita/build.sh` explains the two Vita-only build steps: a linker script with room between segments, and a local
copy of `ring` patched to build its ARM assembly for the Vita (outside the repository; `Cargo.lock` is restored).
The Vita code lives in `crates/vana-client/src/vita` (the app) and `src/render/vita` (vitaGL rendering); the rest
is the desktop client's shared code.
