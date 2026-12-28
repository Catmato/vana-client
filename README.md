<p align="center"><img src="assets/vana-client.png" alt="vana-client icon" width="160"></p>

<p align="center"><a href="https://ko-fi.com/K3K51TO6S1"><img src="https://ko-fi.com/img/githubbutton_sm.svg" alt="Support me on Ko-fi"></a></p>

# vana-client

> **This is a fork of [lenonk/vana-client](https://github.com/lenonk/vana-client) that adds a PS Vita / PS TV
> port.** To play on a Vita or PS TV, read the [install guide](docs/vita.md) and get the VPK from this fork's
> [releases page](https://github.com/Catmato/vana-client/releases). Everything after the Vita section below is the
> upstream project's description of the desktop client, which this fork still builds from the same code.
 The Vita port is entirely vibe coded (or cuck coded as I like to call it) so support will be very limited.

## PS Vita / PS TV port (this fork)

A native build for the PlayStation Vita and PlayStation TV (custom firmware). It logs in to an LSB server, draws
zones, characters and effects, plays music and sound, and handles combat, NPC talk and the main menus at up to
60 fps. Installation, controls and what is missing: [docs/vita.md](docs/vita.md).

## The desktop client (Linux, Windows, macOS)

A native client for FINAL FANTASY XI, written in Rust, for [LandSandBoat](https://github.com/LandSandBoat/server)
(LSB) servers. It runs without Wine and without PlayOnline: it reads the game's data files and talks to the
server directly.

The goal is a faithful clone of the retail client first. Its menus, sprites, fonts, motions and cameras are rebuilt
from the game's files and from the behaviour of the original executable. Improvements come after that.
Retail limits that only existed because of 2002 hardware, like the 30 fps cap, become settings.

It runs on Linux (x86-64 and ARM), Windows and macOS (Apple Silicon and Intel); builds of each are on the
upstream [releases page](https://github.com/lenonk/vana-client/releases).

If you're having trouble or just want to chat, join us on [Discord](https://discord.gg/9WNtDsdw9y).

## Two interfaces

The client has two interfaces, switched at any time in Config > Settings > Client > Interface:

- **Classic**: the retail client's windows, drawn from the game's menu files as the original draws them.
- **Modern**: a new interface over the same game rules: movable windows, a command menu, mouse support everywhere,
  tooltips, a minimap, a chat window with tabs, and one consistent set of controls and keys (see
  [docs/modern-ui.md](docs/modern-ui.md)).

| Modern | Classic |
|---|---|
| ![Items in the modern interface](docs/screenshots/modern-items.jpg) | ![Items in the classic interface](docs/screenshots/classic-items.jpg) |
| ![Config in the modern interface](docs/screenshots/modern-config.jpg) | ![Config in the classic interface](docs/screenshots/classic-config.jpg) |

## Status

Playable on a local LSB server: login and the lobby, zones, NPCs and events, combat, the main menu and its windows,
trading and the auction house, music, gamepads and Lua mods. The full list is in [docs/status.md](docs/status.md).

## Documentation

- [Status](docs/status.md): what works today
- [Building](docs/building.md): requirements, build, release builds ([Windows with MSVC](docs/building-windows.md))
- [Game data](docs/game-data.md): installing and updating the game files
- [Playing and configuration](docs/configuration.md): starting the client, accounts, `config.json`
- [Gamepad](docs/gamepad.md): buttons, the Controller window, pad settings
- [Server certificates](docs/certificates.md): how server keys are pinned, `trust-server`
- [Writing mods](docs/modding/README.md)
- [For developers](docs/developers.md): MODLOG, tests, offscreen tools

## Disclaimer

This is an unofficial fan project. It is not affiliated with, endorsed by or supported by Square Enix.
FINAL FANTASY is a registered trademark of Square Enix Holdings Co., Ltd. The repository contains no game data and
no code from the original client. To use it you need the game files from Square Enix's installer.

## License

vana-client is released under the [MIT License](LICENSE).

Bundled third-party files keep their licenses: the Fira Sans, Inter and JetBrains Mono fonts are under the SIL
Open Font License (the texts are beside them in `crates/vana-client/assets/fonts`), and SMAA's area and search textures in
`crates/vana-client/src/render/smaa` are under MIT (Jimenez et al., the text is beside them). The game's files are Square Enix's and are not
covered by this license.
