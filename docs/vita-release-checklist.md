# PS Vita: debug code to remove or settle before 1.0

Test and measurement code that built up during the port. Each item says where it lives and what to do with it.
"Decide" items are features someone might want to keep; the rest should go. Tick an item off by deleting it here
in the same commit that removes the code.

## 1. Code marked VITA-DEBUG (remove)

`git grep -n VITA-DEBUG` must come back empty.

- `fx/mod.rs` (shared with the desktop): the tick stage timers (`dbg_split`, `dbg_frames`), the per-generator
  timers (`DBG_BY_INSTANCE`, `dbg_by`), and the timing calls in `tick`. They cost a little on every frame even when
  off: stage clock reads.
- `fx/tasks.rs` (shared, desktop test suite): the `conflux_meshes` and `conflux_cost` tests.
- `render/vita/effects.rs`: `FX_PROBE` + `EffectsGl::probe` (the "fx probe" lines), `FX_HIDE_SIDE` and its branch
  in the draw.
- `render/vita/zone.rs`: the selection timers (`dbg_t1` / `dbg_t2`, the "scenery select ms" line every 300 draws);
  `AREA_LIGHT` is marked too (see 3).
- `vita/world.rs`: `zone_parts` (the frame line's "layer pass, begin_frame, sky" split); the "fx tick split" and
  "fx instances by owner" lines in `report`.
- `vita/script_api.rs`: the `fxtimers`, `fxprobe` and `fxhideside` settings, and `arealight` (see 3).

## 2. Test drivers (remove)

- **Remote control** (`vita/remote.rs`, TCP 7780 while `remote.txt` holds a token): its debug-menu row, `World.remote`,
  `vita/mod.rs`'s `LOG_TAP`, and the stay-awake ticks it triggers (`sys::stay_awake`, `World.awake_until`).
- **autotest.txt** (`vita/autotest.rs`) and the `autotest.lua` start (`AUTO_LUA_DELAY`, `World::run_script`'s
  autotest path).
- **The Lua `test` table** (`vita/script.rs`): pad injection, `test.keyboard`, `test.set`, measurements, `test.record`
  (`run_NNN_results.jsonl`), `test.shot`, spots, `test.quit`. LUA SCRIPTING ITSELF STAYS as a feature (decided
  2026-12-16): keep the runtime, `game` / `chat` / `events`, `/lua run|stop|list` and the scripts list; drop only
  `test`. Rewrite `docs/vita-scripts.md` for players (no test API).
- **Test spots** (`vita/spots.rs`, the debug menu's "Test spots", `test.spot`) and the spot / L2-turn measurement
  around them: `spot_arrived`, `spot_tick`, the "Measured:" line and its `<call14>` sound (`ready_call`), and the
  L2 + D-pad quarter turn (`World::turn_to`; a debug feature, decided 2026-12-16). Take it out of docs/vita.md's
  controls table and vita/mod.rs's pad notes too.
- **Per-frame sample for scripts** (`script::Sample`, filled in `world.rs` `run` while a script or the remote runs).

## 3. A/B switches and their second code paths (remove the switch; keep the winning path)

Each exists so two ways could be compared on the console. Delete the switch, its menu row, its script setting and
the losing path.

| Switch (script name) | Where | Keep |
|---|---|---|
| Scenery buffers (`scenery`) | `render/vita/zone.rs` `SHARED_BUFFERS`, menu row | shared |
| Scenery merge (`scenemerge`) | `render/vita/zone.rs` `MERGE`, menu row | merged. With the switch gone, the merged members' own draws can be freed instead of kept loaded for the A/B (GPU memory). |
| Scenery overlays (`overlays`) | `render/vita/effects.rs` `OVERLAYS`, menu row | on (retail draws them; since build 248 lights them, they look as intended day and night) |
| Area light (`arealight`) | `render/vita/zone.rs` `AREA_LIGHT` | on |
| Lamps (`lamps`) | `world.rs` `LAMPS` | on |
| Effects behind walls (`wallcheck`) | `render/vita/effects.rs` `WALL_CHECK`, menu row | on |
| Effects update threads (`fxthreads`) | `FX_THREADS`, menu row | 3 |
| Effects budget (`fxbudget`) | `FX_BUDGET`, menu row (off by default since it cut torches) | remove the budget |
| Characters drawn (`chars`) | `world.rs` `CHAR_CAP`, menu row | stays, debug menu only (decided); players get the default, 30 |
| Model glow layer size (`latelayer`) | `LATE_SIXTEENTH` | 1/16 |
| Big glows at quarter resolution (`glowlayer`) | `GLOW_LAYER`, `GLOW_AUTO` | auto |
| Hide generators (`fxhide`) | `FX_HIDE` | remove |

Player settings to keep (Config menu): weather effects level, near effects at quarter resolution, scene
resolution, volumes.

## 4. Debug menu (decide what players see)

The main menu's first row is the debug menu. For 1.0, remove it, or keep a slimmer "Tools" page.

- Keep somewhere (players need them): "Type a line...", "Lines sent before", "Return to home point" / "/logout"
  (also in the main menu), first-person view (handhelds have no L3).
- GM-only: "GM commands", "Warp (!zone)". Show them only to GM accounts, or drop them.
- Keep: "Scripts (Lua)" (scripting is a feature): move it out of the debug menu if the debug menu goes.
- Remove: "Test spots", the remote-control row, and every switch in section 3.
- Debug only (decided): "Weather (this client only)", "Time of day (this client only)", "Characters drawn".

## 5. Logging (cut down)

- The 10-second status lines (`World::report`: frame ms split, effects, effect libraries, sound, light, clocks,
  heap, ships). Keep at most one short line (fps, heap), or put the rest behind a setting.
- Screenshot state lines (`World::shot_state`) on every SELECT.
- "slow action", "item record N read on the main thread", "effect file N read for its motions", "effects: weapon
  skill files ... counted as on ..." and similar per-event info lines: move them to debug level.
- Keep: the run log itself, the watchdog lines, hitch lines (rate-limited), warnings and errors, the build number
  on the first line.

## 6. HUD extras added for testing

Decided (2026-12-16):
- Build number under the FPS counter: debug only. Remove it from the HUD (the run log's first line keeps it).
- FPS counter, zone name (the banner after a zone-in and the corner name) and the distance-to-target counter:
  each a Config On / Off row for every player, OFF by default, saved between sessions.
- Zone id after the zone name ("Selbina (248)"): remove.
- Vana'diel time and weather badge: ON by default. Retail shows them by the compass; where they sit on the Vita
  is left for the UI pass at the end of the project.

## 7. Settings and files

- Login: the whole login process gets reworked near the end of the project (decided 2026-12-16); the
  `login.txt` fallback (`vita/mod.rs`, the proof-of-concept's login file) is part of that.
- `vita/build.sh`: the custom vitaGL build (`VANA_VITAGL_DIR`) stays, but the escape hatches for test builds
  (pointing it at other vitaGL variants) can go from the docs.
- Make sure release builds use the path-remapped release recipe, so no build-machine home paths ship in the eboot.

## 8. Before tagging 1.0

- `git grep -n VITA-DEBUG` is empty, and so is a search for test-only names (`remote.txt`, `autotest`, `spots`).
- The desktop build is unchanged and warning-free; desktop tests pass. Section 1's shared-file changes in `fx/`
  are the ones the desktop sees.
- `docs/vita.md` and `docs/vita-scripts.md` describe only what ships.
- No names, addresses or paths from test machines in code, comments, docs or the eboot.
