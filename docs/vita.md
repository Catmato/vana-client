# vana-client on the PS Vita and PS TV

A native port of vana-client to the PlayStation Vita and PlayStation TV. It runs on the console itself, reading
the game's data from the memory card and talking to a [LandSandBoat](https://github.com/LandSandBoat/server) (LSB)
server, the same as the desktop client. It is an early, playable build: you can log in, walk, fight, cast, talk
to NPCs and enter towns' interiors, with music, sound and most effects.

## What you need

- **A PS Vita or PS TV with custom firmware** (HENkaku / Ensō or h-encore) and **VitaShell**.
- **`libshacccg.suprx`** in `ur0:data/`. vitaGL, the graphics library the client uses, compiles its shaders with
  it at start. Extract it from your own console with [ShaRKF00D](https://github.com/Rinnegatamante/ShaRKF00D);
  most homebrew made with vitaGL needs the same file, so you may have it already. Without it the client stops at
  start with a message naming the file.
- **About 15 GB free** on `ux0:` (a memory card, SD2Vita, or USB storage on a PS TV): the game is 14.4 GB once
  installed, the PlayOnline Viewer's files another 0.3 GB.
- **A network connection.** The client installs the game's files itself (see below). The client contains no game
  data.
- **An account on an LSB server.** You can make one from the login screen if the server allows it, and make
  characters from the title menu.
- A DualShock controller on a PS TV is recommended: L2, R2, L3 and R3 exist only there (see Controls).

## Installing

1. Download `vana-client-vita-buildNNN.vpk` from this fork's
   [releases page](https://github.com/Catmato/vana-client/releases) and install it with VitaShell (copy it to the
   console, open it, confirm). The app's title id is `VANACLI01`.
2. Put `libshacccg.suprx` in `ur0:data/` if it is not there yet (above).
3. Start vana-client from the LiveArea. With no game on the memory card it opens the install screen, which offers:
   - **Download from Square Enix's servers**: the full installer's five volumes, the same files the desktop
     client's installer downloads (about 7.4 GB).
   - **Download from my own server...**: an address you type (the system keyboard), for a copy you host yourself,
     e.g. on a PC on your network. It must end in `FFXISetup.exe` (an extracted installer folder, with its
     `FINAL_FANTASY_XI` folder beside it) or in `.exe` / `.rar` (the full installer's volumes: give the first,
     e.g. `FFXIFullSetup_US.part1.exe`, with the others beside it). The address is
     remembered for next time.

   The files are unpacked straight onto the memory card as they arrive; nothing is kept but the game. Expect
   **several hours**: storage speed is the limit (a full install took about 3.6 hours on a PS TV with a USB
   stick). CIRCLE stops the install; starting the app again offers to resume where it stopped. The client keeps
   the console awake while it installs, and checks every file it wrote before it finishes.

   Already have the files? Copy the whole `FINAL FANTASY XI` folder from a PC install to
   `ux0:data/vana-client/FINAL FANTASY XI` instead (VitaShell's FTP server or USB; ~14 GB). The client looks for
   `ux0:data/vana-client/FINAL FANTASY XI/VTABLE.DAT` and skips the install screen when it is there.
4. **Update the game.** On the login screen, pick **Update**. It checks the game's files and the PlayOnline
   Viewer's against Square Enix's patch servers, lists what is behind, and **Update now** fetches it. The screen
   shows how many files it has checked and the one it is reading.
   - After the client's own install the check is quick (well under a minute): the install recorded every file's
     signature, so only files changed since then are read. A game copied from a PC has no such record, so its
     first check reads every file once (about 65 minutes on a PS TV with a USB stick). Later checks only look at
     what changed since the version last applied.
   - **Check Files** reads every file again, whatever was recorded: use it if the memory card may be damaged or
     you changed files by hand.
   - Fetching is slow: Square Enix's patch servers send roughly 80 KB/s to the console. A fresh install's first
     update (about 520 MB of game files and 274 MB of PlayOnline Viewer files) took about 3 hours on a PS TV.
     The Viewer's files are only needed for a PlayOnline log-in, not for an LSB server.
   - CIRCLE stops a check. A stopped or failed update keeps the files it already fetched, and the next one
     carries on from there. A connection that fails is tried again three times (after 5, 15 and 30 s) before
     the update stops with an error.
5. **Log in.** Fill in the server's address, your account and password (CROSS on a field opens the keyboard; LEFT
   / RIGHT on Server and Account go through those used before), then **Log in** (START logs in from anywhere on the
   form). **Create account** makes a new account on the server with those details. "Remember password" keeps the
   password on the memory card, sealed, for next time. Then pick a character, or make one (Create Character).

If the console's DNS servers do not answer (some custom-firmware setups point them at a server that blocks system
updates), the client asks 1.1.1.1, then 8.8.8.8, for the patch servers' and download servers' addresses itself.
System updates stay blocked: the client resolves names only for its own connections.

### Optional files

All in `ux0:data/vana-client/`:

- `settings.txt`: the Config menu's settings, written by the client (plain `name = value` lines, with notes, to
  edit off the console). `settings.bak1.txt` / `settings.bak2.txt` keep the last two good copies.
- `vita.txt`: values that fill the login form at start, one `key=value` a line. Other keys set what the menus do
  not:

  | Key | Default | Meaning |
  |---|---|---|
  | `host`, `user` | | Server address and account for the form |
  | `password` | | Kept in plain text: prefer "Remember password" |
  | `character` | | The character to pick |
  | `auth_port` | 54231 | The server's login port |
  | `far` | 200 | Draw distance limit |
  | `fov` | 50 | Field of view, degrees |
  | `vsync` | 1 | 0 lets the frame rate run unsynced |
  | `invert_y` | 1 | The stick camera's up / down until set in Config > Mouse/Cam.: 1 Inverted (stick up looks down), 0 Normal |

- `config.json`: the desktop client's config file, for other server ports or another client version string (its
  server ports and version are read from there). The client keeps its own logins in it too.

## Controls

| Button | What it does |
|---|---|
| Left stick | Move (pushed far: run) |
| Right stick | Camera (Config > Mouse/Cam.: the stick's and the keyboard's up / down and left / right are set apart) |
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
A USB keyboard on a PS TV (a plain wired one, plugged into the console or a hub; the app loads its driver,
usbkbd, at start): Space or `/` opens the chat line, Enter sends it, Esc closes it, Up / Down go back through the
lines sent before. W / A / S / D or the numpad move, the arrows or I / J / K / L turn the camera. Retail's other
keys (targeting, menus, macros) are still to come.

## Not there yet

Macros (the Macro Palette), View House, Region Info, the Help Desk, and the title menu's Config. Partly done: the
map (no markers, Wide Scan or other maps), linkshells (no member list, naming or setting the message), the bazaar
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

1. Install [VitaSDK](https://vitasdk.org/) and, with `vdpm`, vitaGL and its dependencies. (`vita/build.sh` builds
   its own copy of vitaGL, with its vertex layout cache, and Lua 5.4 the first time; the SDK's packages provide the
   rest.)
2. Install a nightly Rust toolchain with `rust-src` (`rustup toolchain install nightly --component rust-src`) and
   `cargo install --locked cargo-vita`.
3. From the repository: `VANA_BUILD=123 bash crates/vana-client/vita/build.sh` (`VANA_BUILD` is the number the app
   shows; without it, "dev"). The VPK lands in `$CARGO_TARGET_DIR/armv7-sony-vita-newlibeabihf/release/`
   (default `~/vana-vita/target`).

`vita/build.sh` explains the two Vita-only build steps: a linker script with room between segments, and a local
copy of `ring` patched to build its ARM assembly for the Vita (outside the repository; `Cargo.lock` is restored).
The Vita code lives in `crates/vana-client/src/vita` (the app) and `src/render/vita` (vitaGL rendering); the rest
is the desktop client's shared code.
