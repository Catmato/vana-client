# Lua scripts on the PS Vita

The Vita build runs Lua 5.4 scripts (`src/vita/script.rs`, `src/vita/script_api.rs`). It uses the same Lua and the
same conventions as the desktop's mod layer ([lua-mods.md](lua-mods.md)): the same restricted standard library,
coroutines that wait with `sleep`, `sleep_frames` and `wait_until`, `print` and `log.*`, `events.on`, and the `game`
and `chat` tables under the desktop's names. Only part of the desktop's API is here so far (below). The `test` table
is the Vita's own: it holds the pad, settings, measurements and results that unattended test runs need.

## Running a script

- **`ux0:data/vana-client/autotest.lua`** runs by itself 5 s after the first frame in the world. Earlier, the server
  is still sending the zone-in: a `!zone` sent then did nothing. It replaces
  `autotest.txt`: when both are there, only the Lua script runs.
- **`ux0:data/vana-client/scripts/<name>.lua`** starts from the debug menu's **Scripts (Lua)** page, or from a typed
  line:
  - `/lua run <name>` starts a script;
  - `/lua stop` stops the running one;
  - `/lua list` lists the folder.

One script runs at a time; starting another stops the first. A script ends when its main code returns and it has no
event handlers left.

**Limits:**
- 16 MiB of memory.
- 50 ms of Lua time per resume. A loop that runs longer is stopped with an error, and the game keeps running: yield
  in long work (`sleep_frames(1)`).
- A `wait_until` test gets 5 ms each frame.
- An error in the main code stops the script. The error is logged, as is every step that starts or ends a script
  (`script <name>: ...`).

Scripts pause while the game is zoning (no world to read), and `clock()` keeps running during that time.

## Waiting (as the desktop)

| Call | Waits for |
|---|---|
| `sleep(seconds)` | that long |
| `sleep_frames(n)` | n frames (1 by default) |
| `wait_until(test[, timeout])` | `test()` to return true, checked once a frame. Returns true, or false when `timeout` seconds pass first. |
| `clock()` / `os.clock()` | seconds since the script started (wall time) |

## Game state (desktop names)

| Call | Returns |
|---|---|
| `game.player()` | `{name, id, index, kind = "player", zone, pos = {x, y, z}, heading, status, moving, hp, mp, tp, hpp, mpp, me = true}`, or nil before zone-in (hp..mpp: nil until the server's first 0x0DF) |
| `game.zone()` | the zone id |
| `game.zone_name([id])` | the zone's name |
| `game.target()` | the target as an entity (below), or nil |
| `game.entity(id)` | an entity by its id |
| `game.entities{distance = n, kinds = {"player", "npc", "mob"}}` | the list, ourselves first |
| `game.weather()` | the weather number |
| `game.buffs()` | our status effect ids |

An entity is `{id, index, name, kind, pos, heading, status, hpp, claim, targetable, distance, hidden, target_off, sub,
drawn, alpha}` (`hidden`: the server hides it; `target_off`: its "not a target" bit; `sub`: its sub-animation, a worm's 1 =
underground; `drawn`: where it is drawn; `alpha`: how much of it shows, 0 = not drawn). Positions are FFXI's,
so y points down.

## Acting (desktop names)

- **`chat.send(line)`** sends a typed line, as the keyboard does:
  - `!` GM commands;
  - `/ma "Cure" <me>`, `/ja`, `/ws`, `/attack`, `/check`, emotes, `/p` and the other chat modes;
  - anything else goes out as a say line.
  Lines go out in order, at least 1 s apart (test spots' `!pos` and `test.quit()` too): LSB ran only the first of two
  GM commands that went out in the same packet.
- **`chat.add(text)`** adds a line to our own chat log only.

## Events

`events.on(name, function)` returns an id; `events.off(id)` removes the handler. Each handler runs as its own
coroutine, so it may sleep.

| Event | Argument |
|---|---|
| `chat_message` | the line's text, without its colour codes (every line the chat log shows) |
| `zone_change` | the new zone id |

## The `test` table (Vita only)

**Pad:**
- `test.tap(buttons[, seconds])` presses, 0.1 s by default. Buttons are joined with `+`: `"L2+RIGHT"`, `"CROSS"`.
  The names are UP, DOWN, LEFT, RIGHT, CROSS, CIRCLE, SQUARE, TRIANGLE, L (L1), R (R1), L2, R2, L3, R3, START,
  SELECT.
- `test.hold(buttons[, seconds])` holds, 1 s by default.
- `test.stick(x, y[, seconds])` pushes the left stick, from -1 to 1; y -1 is forward.
- `test.rstick(x, y[, seconds])` pushes the right stick (camera; invert_y applies).
- `test.release()` lets go of everything the script holds.

**Settings:** `test.set(name, value)` sets a debug-menu setting.

| Name | Values |
|---|---|
| `weatherfx` | `"off"`, 25, 50, 60, 75, `"on"`, `"auto"` |
| `nearlayer`, `damagenumbers`, `glowlayer`, `wallcheck`, `firstperson`, `lockon`, `lamps` | true / false (`lockon`: the camera locked on the target, as R3); `glowlayer` also takes `auto` (the default: frame times decide). The weather is always drawn at quarter resolution in fog, rain, dust, wind, snow and thunder weathers (no setting) |
| `fxthreads` | 1 / 3 |
| `fxbudget` | an element count, 0 for none |
| `chars` | a character count, 0 for all |
| `fxhide` | generator names not drawn, comma-separated (`"lt17,ml11"`), `"*"` for every effect, `""` for none |
| `scenery` | `"shared"` / `"perdraw"` |
| `scenemerge`, `overlays` | true / false (merged small scenery; the effect overlays laid on the scenery) |
| `latelayer` | `"quarter"` / `"sixteenth"` (the model glow layer's size; the default is `"sixteenth"`) |
| `scenescale` | 100, 85, 75, 67, 50, `"auto67"`, `"auto50"` (the scene's resolution in percent; the default is `"auto67"`) |
| `weather` | a weather number / `"server"` |
| `time` | an hour / `"server"` |

**Places:**
- `test.spot(i)` goes to test spot i. The spots are the debug menu's list, and `test.spots()` gives their count.
- `test.spot_label()` gives the label of the last spot.
- `test.target(name)` targets the nearest actor with that name.

**Measuring:**
- `test.frame()` gives the last frame:
  - `ms`, `cpu_ms`;
  - the frame's parts: `update`, `input`, `zone`, `actors`, `hud`, `swap`;
  - effects: `fx_update`, `fx_draw`, `fx_drawn`, `particles`;
  - counts: `draws`, `chars`, `placed`.
- `test.measure(seconds)` returns the same fields averaged over that window, plus:
  - `frames`, `seconds`, `fps`, `worst_ms`;
  - `slow`: frames over 17.5 ms;
  - `very_slow`: frames over 34 ms;
  - `gpu_late`: frames whose swap was over 15 ms, so the GPU was the limit.

  `test.measure_start()` / `test.measure_stop()` do the same around anything.
- `test.busy()` says whether a model is loading or the last frame took over 100 ms.
- `test.settle([quiet = 3[, timeout = 60]])` waits until nothing has been busy for `quiet` seconds.
- `test.wait_zone(id[, timeout = 90])` waits for that zone and then settles.
- `test.heap()` gives `{in_use_mib, taken_mib}`.

**Output:**
- `test.record(name, value)` adds a JSON line `{"name": ..., "data": ...}` to `logs/run_NNN_results.jsonl`, and to
  the run log.
- `test.shot()` takes a screenshot (`run_NNN_shot_N.png`) and returns its number.
- `test.keyboard(text)` closes the open system keyboard as if `text` had been typed (nothing when none is open).
- `test.note(text)` puts a marker in the run log.
- `test.stats()` writes the status lines now and starts their window again.
- `test.quit()` logs out (a real /logout); the app closes when the server lets the character go.
- `test.scripts()` lists the scripts folder.

## Remote control (testing)

`src/vita/remote.rs`. The game listens on TCP port 7780 for one client at a time, and only while
`ux0:data/vana-client/remote.txt` exists. That file's first line is a token of at least 8 characters, which the client
must send first. Delete the file to turn this off from the next start; the debug menu's **Remote control** row closes
it for the session.

**Protocol:** JSON lines both ways, each request with an `id` that its answer repeats.

- `{"token": "..."}` must be the first line.
- `{"id": 1, "lua": "game.player()"}` runs a chunk as a coroutine in the remote control's own script host, with the
  API above (`test` included). It may sleep or measure, and several chunks may run at once. An expression alone is
  returned. The answer is `{"id": 1, "ok": true, "result": ...}` (several return values come as a list) or
  `{"id": 1, "ok": false, "error": "..."}`. Lines it prints arrive as `{"print": "..."}`.
- `{"id": 2, "get": "logs/run_095_shot_1.png"}` reads a file under `logs/` or `scripts/` (8 MiB at most). The answer
  is `{"id": 2, "ok": true, "size": N}`, followed by N raw bytes. `test.shot()` returns the shot's number and this
  path; take it a few frames later, once it has been saved.
- `{"id": 3, "put": "scripts/x.lua", "size": N}` followed by N bytes writes a file into `scripts/` (only there).
- `{"id": 4, "tail": true}` sends every log line from then on as `{"log": "..."}`; `false` stops it.

Lua requests run only while the character is in the world: they wait through zoning and the login screens. File
requests and the log work at any time.

## Example

```lua
-- Effects update threads, 1 against 3, at the grotto's test spot.
test.spot(1)
test.settle()
for _, n in ipairs({1, 3, 1, 3}) do
  test.set("fxthreads", n)
  sleep(1)
  local m = test.measure(8)
  m.threads = n
  test.record("fxthreads", m)
end
chat.add("Done: results in run_NNN_results.jsonl")
```
