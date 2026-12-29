//! Lua scripts on the Vita (Lua 5.4 through mlua, built by vita/build.sh), with the desktop mod layer's conventions
//! (docs/lua-mods.md, client/lua/vm.rs): the same restricted libraries and text-only `load`, `sleep` /
//! `sleep_frames` / `wait_until` yielding from coroutines, `print` / `log.*`, `events.on`, and the `game` / `chat`
//! names. The game side of the API is in world/script_api.rs (it reads the World); this is the runtime: one script at a
//! time, its coroutines, their wake-ups, the pad it holds, its measurements and the results file.
//!
//! Scripts: `ux0:data/vana-client/autotest.lua` runs by itself at the first frame in the world (before autotest.txt,
//! which it replaces); `ux0:data/vana-client/scripts/<name>.lua` run from the debug menu's "Scripts" page or a typed
//! `/lua run <name>` (`/lua stop` ends one). Test scripts also get the `test` table (pad, settings, measurements,
//! results); its reference is in docs/vita-scripts.md.

use super::sys::{Pad, button};
use mlua::thread::ThreadStatus;
use mlua::{Function, HookTriggers, Lua, LuaOptions, MultiValue, RegistryKey, StdLib, Table, Thread, Value, VmState};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Memory a script may hold (the heap is shared with the zone: kept small).
const MEMORY: usize = 16 << 20;
/// One resume past this is stopped with an error (a runaway loop must not freeze the game).
const HARD_CAP: Duration = Duration::from_millis(50);
/// A `wait_until` test's budget each frame.
const TEST_CAP: Duration = Duration::from_millis(5);

/// As client/lua/vm.rs's prelude: our yields carry a token, so a script's own coroutine yields are told apart.
const PRELUDE: &str = r#"
local token = ...
function sleep(seconds) return coroutine.yield(token, "sleep", seconds or 0) end
function sleep_frames(n) return coroutine.yield(token, "frames", n or 1) end
function wait_until(test, timeout) return coroutine.yield(token, "until", test, timeout) end
local setmt, rawget, type, error = setmetatable, rawget, type, error
function setmetatable(t, mt)
  if type(mt) == "table" and rawget(mt, "__gc") ~= nil then
    error("setmetatable: __gc finalizers are not allowed (they would run outside the time budget)", 2)
  end
  return setmt(t, mt)
end
"#;

/// The `test` table's parts written in Lua, over the Rust functions.
const TEST_PRELUDE: &str = r#"
-- Frames measured over `seconds` (test.measure_start / measure_stop): averages, worst, slow-frame counts.
function test.measure(seconds)
  test.measure_start()
  sleep(seconds or 8)
  return test.measure_stop()
end
-- Waits until nothing has been busy (a model loading, a frame over 100 ms, zoning) for `quiet` seconds (3); false if
-- `timeout` seconds (60) pass first.
function test.settle(quiet, timeout)
  quiet, timeout = quiet or 3, timeout or 60
  local t0, since = clock(), clock()
  while true do
    if test.busy() then since = clock() end
    if clock() - since >= quiet then return true end
    if clock() - t0 >= timeout then return false end
    sleep_frames(1)
  end
end
-- Waits for the zone to be `id` (and settled); false after `timeout` seconds (90).
function test.wait_zone(id, timeout)
  if not wait_until(function() return game.zone() == id end, timeout or 90) then return false end
  return test.settle()
end
"#;

/// What a script asks of the game (applied by the World after the script's slice).
pub enum Cmd {
    /// A typed line (World::send_line: GM commands, /commands, say).
    Send(String),
    /// A line in our chat log only.
    Add(String),
    /// A screenshot, numbered (super::next_shot) when asked for.
    Shot(u32),
    Stats,
    Spot(usize),
    Target(String),
    /// A setting by its script name (vita/script_api.rs set_setting).
    Set(String, Value),
    Quit,
    /// test.keyboard(text): the open keyboard closed with this text, as if typed.
    Keyboard(String),
}

/// One frame's measurements (world.rs run fills it after the swap while a script or the remote control runs).
#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub ms: f32,
    /// update, input, zone, actors, hud, swap (the frame-ms line's parts)
    pub parts: [f32; 6],
    pub cpu: f32,
    pub fx_update: f32,
    pub fx_draw: f32,
    pub fx_drawn: u32,
    pub particles: u32,
    pub draws: u32,
    pub chars: u32,
    pub placed: u32,
}

const PART_NAMES: [&str; 6] = ["update", "input", "zone", "actors", "hud", "swap"];

#[derive(Default)]
struct Measure {
    frames: u32,
    sum: Sample,
    worst: f32,
    /// Frames over 17.5 ms (missed 60 fps), over 34 ms (missed 30), and GPU-late ones (swap over 15 ms).
    slow: u32,
    very_slow: u32,
    gpu_late: u32,
    start: Option<Instant>,
}

enum Wake {
    At(Instant),
    Frames(u32),
    Until(RegistryKey, Option<Instant>),
}

struct Sleeper {
    thread: RegistryKey,
    wake: Wake,
    born: u64,
    who: Who,
}

/// Whose coroutine: the script's main code (an error ends the script), an event handler (an error is logged), or a
/// remote request (vita/remote.rs: its result or error is answered).
#[derive(Clone, Copy)]
enum Who {
    Main,
    Handler,
    Req(u64),
}

/// The state the Lua functions reach through app data.
#[derive(Default)]
pub struct State {
    pub cmds: Vec<Cmd>,
    frame_no: u64,
    deadline: Option<Instant>,
    sleepers: Vec<Sleeper>,
    /// events.on handlers: (id, event, function).
    handlers: Vec<(u64, String, RegistryKey)>,
    next_id: u64,
    /// Buttons held until, sticks pushed until (left, right).
    held: Vec<(u32, Instant)>,
    sticks: [Option<([f32; 2], Instant)>; 2],
    measure: Measure,
    /// The last frame's sample, and whether the game counts as busy (test.busy).
    pub last: Sample,
    pub busy: bool,
    results: Option<std::fs::File>,
    pub shots: u32,
    /// What `print` printed, kept for a remote client (None: not kept).
    prints: Option<Vec<String>>,
}

pub struct Host {
    pub name: String,
    /// Runs on when it has nothing left to do (the remote control's host).
    keep: bool,
    /// Remote requests finished: (id, return values as JSON, or the error).
    done: Vec<(u64, Result<serde_json::Value, String>)>,
    lua: Lua,
    st: Rc<RefCell<State>>,
    token: RegistryKey,
    started: Instant,
    pub ended: bool,
    /// Errors so far (the script stops at the first in its main coroutine; handlers' are logged).
    errors: u32,
}

/// The state behind a Lua callback.
pub fn state(lua: &Lua) -> Rc<RefCell<State>> {
    lua.app_data_ref::<Rc<RefCell<State>>>().expect("script state").clone()
}

pub fn push(lua: &Lua, c: Cmd) {
    state(lua).borrow_mut().cmds.push(c);
}

fn button_of(name: &str) -> Option<u32> {
    Some(match name.to_ascii_uppercase().as_str() {
        "SELECT" => button::SELECT,
        "START" => button::START,
        "UP" => button::UP,
        "RIGHT" => button::RIGHT,
        "DOWN" => button::DOWN,
        "LEFT" => button::LEFT,
        "L" | "L1" | "LTRIGGER" => button::L_TRIGGER,
        "R" | "R1" | "RTRIGGER" => button::R_TRIGGER,
        "L2" => button::L2,
        "R2" => button::R2,
        "L3" => button::L3,
        "R3" => button::R3,
        "TRIANGLE" => button::TRIANGLE,
        "CIRCLE" => button::CIRCLE,
        "CROSS" => button::CROSS,
        "SQUARE" => button::SQUARE,
        _ => return None,
    })
}

/// "L2+RIGHT" -> the bits; an unknown name is an error naming it.
fn buttons_of(s: &str) -> mlua::Result<u32> {
    s.split('+').try_fold(0, |m, b| {
        button_of(b.trim()).map(|v| m | v).ok_or_else(|| mlua::Error::runtime(format!("no button {b:?}")))
    })
}

fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s.max(0.0)).unwrap_or(Duration::from_secs(1 << 30))
}

/// A script's scripts folder.
pub fn dir() -> std::path::PathBuf {
    std::path::Path::new(super::ROOT).join("scripts")
}

/// The scripts in the folder (names without .lua), sorted.
pub fn list() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir())
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".lua")).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

impl Host {
    /// A script from `path`, its API installed by `install` (world/script_api.rs); None (logged) if it can't start.
    pub fn start(name: &str, path: &std::path::Path, install: impl FnOnce(&Lua) -> mlua::Result<()>) -> Option<Host> {
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("script {name}: {}: {e}", path.display());
                return None;
            }
        };
        match Self::make(name, Some(&src), install) {
            Ok(h) => {
                log::info!("script {name}: started ({})", path.display());
                Some(h)
            }
            Err(e) => {
                log::warn!("script {name}: {e}");
                None
            }
        }
    }

    fn make(name: &str, src: Option<&str>, install: impl FnOnce(&Lua) -> mlua::Result<()>) -> mlua::Result<Host> {
        let lua = Lua::new_with(
            StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE | StdLib::OS,
            LuaOptions::default(),
        )?;
        lua.set_memory_limit(MEMORY)?;
        let g = lua.globals();
        // os: the clock and the date only (as the desktop's).
        let os: Table = g.get("os")?;
        let keep = lua.create_table()?;
        for n in ["time", "date", "difftime"] {
            keep.raw_set(n, os.get::<Value>(n)?)?;
        }
        let started = Instant::now();
        keep.raw_set("clock", lua.create_function(move |_, ()| Ok(started.elapsed().as_secs_f64()))?)?;
        g.raw_set("os", keep)?;
        g.raw_set("clock", lua.create_function(move |_, ()| Ok(started.elapsed().as_secs_f64()))?)?;
        for n in ["dofile", "loadfile"] {
            g.raw_set(n, Value::Nil)?;
        }
        let load: Function = g.get("load")?;
        g.raw_set(
            "load",
            lua.create_function(move |lua, mut args: MultiValue| {
                while args.len() < 3 {
                    args.push_back(Value::Nil);
                }
                args[2] = Value::String(lua.create_string("t")?);
                load.call::<MultiValue>(args)
            })?,
        )?;
        let string: Table = g.get("string")?;
        string.raw_set("dump", Value::Nil)?;
        g.raw_set(
            "collectgarbage",
            lua.create_function(|lua, opt: Option<String>| match opt.as_deref().unwrap_or("collect") {
                "count" => Ok(lua.used_memory() as f64 / 1024.0),
                _ => Ok(0.0),
            })?,
        )?;
        let st = Rc::new(RefCell::new(State { next_id: 1, ..Default::default() }));
        lua.set_app_data(st.clone());
        let token_table = lua.create_table()?;
        lua.load(PRELUDE).set_name("=prelude").call::<()>(token_table.clone())?;
        let token = lua.create_registry_value(token_table)?;
        let tag = name.to_string();
        g.raw_set(
            "print",
            lua.create_function(move |lua, args: mlua::Variadic<Value>| {
                let text: Vec<String> =
                    args.iter().map(|v| v.to_string().unwrap_or_else(|_| format!("{v:?}"))).collect();
                let text = text.join("\t");
                log::info!("lua {tag}: {text}");
                if let Some(p) = state(lua).borrow_mut().prints.as_mut() {
                    p.push(text);
                }
                Ok(())
            })?,
        )?;
        let log_t = lua.create_table()?;
        for (n, level) in [("info", log::Level::Info), ("warn", log::Level::Warn), ("error", log::Level::Error)] {
            let tag = name.to_string();
            log_t.set(
                n,
                lua.create_function(move |_, text: String| {
                    log::log!(level, "lua {tag}: {text}");
                    Ok(())
                })?,
            )?;
        }
        g.raw_set("log", log_t)?;
        let events = lua.create_table()?;
        events.set(
            "on",
            lua.create_function(|lua, (event, f): (String, Function)| {
                let st = state(lua);
                let mut s = st.borrow_mut();
                let id = s.next_id;
                s.next_id += 1;
                s.handlers.push((id, event, lua.create_registry_value(f)?));
                Ok(id)
            })?,
        )?;
        events.set(
            "off",
            lua.create_function(|lua, id: u64| {
                let st = state(lua);
                let gone: Vec<_> = {
                    let mut s = st.borrow_mut();
                    let (gone, keep) = std::mem::take(&mut s.handlers).into_iter().partition(|h| h.0 == id);
                    s.handlers = keep;
                    gone
                };
                for (_, _, k) in gone {
                    lua.remove_registry_value(k)?;
                }
                Ok(())
            })?,
        )?;
        g.raw_set("events", events)?;
        g.raw_set("test", test_table(&lua)?)?;
        install(&lua)?;
        lua.load(TEST_PRELUDE).set_name("=test").exec()?;
        let st_hook = st.clone();
        lua.set_global_hook(HookTriggers::new().every_nth_instruction(10_000), move |_, _| {
            match st_hook.try_borrow().ok().and_then(|s| s.deadline) {
                Some(d) if Instant::now() > d => Err(mlua::Error::runtime("ran past its time budget (50 ms a slice)")),
                _ => Ok(VmState::Continue),
            }
        })?;
        let host = Host {
            name: name.to_string(),
            keep: false,
            done: Vec::new(),
            lua,
            st,
            token,
            started,
            ended: false,
            errors: 0,
        };
        if let Some(src) = src {
            let main = host
                .lua
                .load(src)
                .set_name(format!("@{name}.lua"))
                .set_mode(mlua::chunk::ChunkMode::Text)
                .into_function()?;
            let t = host.lua.create_thread(main)?;
            host.st.borrow_mut().sleepers.push(Sleeper {
                thread: host.lua.create_registry_value(t)?,
                wake: Wake::Frames(1),
                born: u64::MAX,
                who: Who::Main,
            });
        }
        Ok(host)
    }

    /// The remote control's host (vita/remote.rs): no script of its own, it runs on while idle, keeps what `print`
    /// prints, and runs each request as a coroutine (spawn).
    pub fn remote(install: impl FnOnce(&Lua) -> mlua::Result<()>) -> Option<Host> {
        match Self::make("remote", None, install) {
            Ok(mut h) => {
                h.keep = true;
                h.st.borrow_mut().prints = Some(Vec::new());
                Some(h)
            }
            Err(e) => {
                log::warn!("remote: no Lua: {e}");
                None
            }
        }
    }

    /// A request's chunk, run from the next frame (an expression alone is returned: `game.zone()` as `return game.zone()`).
    pub fn spawn(&mut self, id: u64, src: &str) {
        let load =
            |text: &str| self.lua.load(text).set_name("=remote").set_mode(mlua::chunk::ChunkMode::Text).into_function();
        let f = load(&format!("return {src}")).or_else(|_| load(src));
        let r = f.and_then(|f| {
            let t = self.lua.create_thread(f)?;
            let k = self.lua.create_registry_value(t)?;
            self.st.borrow_mut().sleepers.push(Sleeper {
                thread: k,
                wake: Wake::Frames(1),
                born: u64::MAX,
                who: Who::Req(id),
            });
            Ok(())
        });
        if let Err(e) = r {
            self.done.push((id, Err(e.to_string())));
        }
    }

    /// A coroutine is running or waiting (a request not yet answered, a script not ended).
    pub fn busy(&self) -> bool {
        !self.st.borrow().sleepers.is_empty()
    }

    /// Requests finished since the last call.
    pub fn take_done(&mut self) -> Vec<(u64, Result<serde_json::Value, String>)> {
        std::mem::take(&mut self.done)
    }

    /// Lines printed since the last call (a remote host's).
    pub fn take_prints(&mut self) -> Vec<String> {
        self.st.borrow_mut().prints.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Return values as JSON: none -> null, one -> it, several -> a list; a value JSON can't hold (a function) as its
    /// text.
    fn to_json(&self, vals: MultiValue) -> serde_json::Value {
        let mut v: Vec<serde_json::Value> = vals
            .into_iter()
            .map(|v| {
                mlua::LuaSerdeExt::from_value::<serde_json::Value>(&self.lua, v.clone())
                    .unwrap_or_else(|_| serde_json::Value::String(v.to_string().unwrap_or_else(|_| format!("{v:?}"))))
            })
            .collect();
        match v.len() {
            0 => serde_json::Value::Null,
            1 => v.pop().unwrap(),
            _ => serde_json::Value::Array(v),
        }
    }

    pub fn lua(&self) -> &Lua {
        &self.lua
    }

    /// One frame: the due coroutines run (the API reads the World through `bind`, set around the slice), handlers
    /// for `events` (name, argument) run first. The pad comes back with the script's buttons and sticks on top.
    pub fn frame(&mut self, mut pad: Pad, events: &[(&str, Value)]) -> Pad {
        if self.ended {
            return pad;
        }
        self.st.borrow_mut().frame_no += 1;
        for (ev, arg) in events {
            let fs: Vec<Function> = {
                let s = self.st.borrow();
                s.handlers
                    .iter()
                    .filter(|h| h.1 == *ev)
                    .filter_map(|h| self.lua.registry_value::<Function>(&h.2).ok())
                    .collect()
            };
            for f in fs {
                if let Ok(t) = self.lua.create_thread(f) {
                    self.resume(t, arg.clone(), Who::Handler);
                }
            }
        }
        self.wake();
        let now = Instant::now();
        let mut s = self.st.borrow_mut();
        s.held.retain(|&(_, until)| until > now);
        for &(b, _) in &s.held {
            pad.buttons |= b;
        }
        for (k, stick) in s.sticks.iter_mut().enumerate() {
            match stick {
                Some((v, until)) if *until > now => {
                    if k == 0 {
                        pad.left = *v;
                    } else {
                        pad.right = *v;
                    }
                }
                _ => *stick = None,
            }
        }
        let idle = s.sleepers.is_empty() && s.handlers.is_empty() && !self.keep;
        drop(s);
        if idle && !self.ended {
            self.end("done");
        }
        pad
    }

    /// The commands the slice left.
    pub fn take_cmds(&mut self) -> Vec<Cmd> {
        std::mem::take(&mut self.st.borrow_mut().cmds)
    }

    /// After the frame: its sample (measurements, test.frame) and whether the game was busy.
    pub fn sample(&mut self, f: Sample, busy: bool) {
        let mut s = self.st.borrow_mut();
        s.last = f;
        s.busy = busy || f.ms > 100.0;
        let m = &mut s.measure;
        if m.start.is_some() {
            m.frames += 1;
            m.worst = m.worst.max(f.ms);
            m.slow += (f.ms > 17.5) as u32;
            m.very_slow += (f.ms > 34.0) as u32;
            m.gpu_late += (f.parts[5] > 15.0) as u32;
            let a = &mut m.sum;
            a.ms += f.ms;
            for k in 0..6 {
                a.parts[k] += f.parts[k];
            }
            a.cpu += f.cpu;
            a.fx_update += f.fx_update;
            a.fx_draw += f.fx_draw;
            a.fx_drawn += f.fx_drawn;
            a.particles += f.particles;
            a.draws += f.draws;
            a.chars += f.chars;
            a.placed += f.placed;
        }
    }

    pub fn end(&mut self, why: &str) {
        if self.ended {
            return;
        }
        self.ended = true;
        let mut s = self.st.borrow_mut();
        s.sleepers.clear();
        s.handlers.clear();
        s.held.clear();
        s.sticks = [None, None];
        if let Some(f) = s.results.as_mut() {
            let _ = f.flush();
        }
        log::info!(
            "script {}: {why} after {:.1} s ({} errors)",
            self.name,
            self.started.elapsed().as_secs_f32(),
            self.errors
        );
    }

    fn resume(&mut self, t: Thread, args: impl mlua::IntoLuaMulti, who: Who) {
        self.st.borrow_mut().deadline = Some(Instant::now() + HARD_CAP);
        let r = t.resume::<MultiValue>(args);
        self.st.borrow_mut().deadline = None;
        match (r, who) {
            (Err(e), Who::Req(id)) => self.done.push((id, Err(e.to_string()))),
            (Err(e), _) => {
                self.errors += 1;
                log::warn!("script {}: {e}", self.name);
                if matches!(who, Who::Main) {
                    self.end("stopped by an error");
                }
            }
            (Ok(vals), _) if t.status() == ThreadStatus::Resumable => self.park(t, vals, who),
            (Ok(vals), Who::Req(id)) => {
                let v = self.to_json(vals);
                self.done.push((id, Ok(v)));
            }
            (Ok(_), _) => {}
        }
    }

    fn park(&mut self, t: Thread, vals: MultiValue, who: Who) {
        let main = matches!(who, Who::Main);
        let token: Value = self.lua.registry_value(&self.token).unwrap_or(Value::Nil);
        let mut it = vals.into_iter();
        let ours = it.next().is_some_and(|v| v.to_pointer() == token.to_pointer());
        let num = |v: Option<Value>| v.and_then(|v| v.as_number().or(v.as_integer().map(|i| i as f64)));
        let wake = if ours {
            match it.next().and_then(|v| v.as_string().map(|s| s.to_string_lossy())).as_deref() {
                Some("sleep") => Wake::At(Instant::now() + secs(num(it.next()).unwrap_or(0.0))),
                Some("until") => {
                    let Some(Value::Function(test)) = it.next() else {
                        log::warn!("script {}: wait_until needs a function", self.name);
                        if let Who::Req(id) = who {
                            self.done.push((id, Err("wait_until needs a function".into())));
                        }
                        if main {
                            self.end("stopped by an error");
                        }
                        return;
                    };
                    let limit = num(it.next()).map(|s| Instant::now() + secs(s));
                    match self.lua.create_registry_value(test) {
                        Ok(k) => Wake::Until(k, limit),
                        Err(_) => return,
                    }
                }
                _ => Wake::Frames(num(it.next()).unwrap_or(1.0).clamp(1.0, u32::MAX as f64) as u32),
            }
        } else {
            Wake::Frames(1)
        };
        let born = self.st.borrow().frame_no;
        if let Ok(k) = self.lua.create_registry_value(t) {
            self.st.borrow_mut().sleepers.push(Sleeper { thread: k, wake, born, who });
        }
    }

    fn wake(&mut self) {
        let now = Instant::now();
        let frame = self.st.borrow().frame_no;
        let sleepers = std::mem::take(&mut self.st.borrow_mut().sleepers);
        let mut keep = Vec::new();
        let mut due = Vec::new();
        for mut s in sleepers {
            if s.born == frame {
                keep.push(s);
                continue;
            }
            let ready = match &mut s.wake {
                Wake::At(t) => now >= *t,
                Wake::Frames(n) => {
                    *n = n.saturating_sub(1);
                    *n == 0
                }
                Wake::Until(test, limit) => {
                    let passed = self.lua.registry_value::<Function>(test).and_then(|f| {
                        self.st.borrow_mut().deadline = Some(Instant::now() + TEST_CAP);
                        let r = f.call::<bool>(());
                        self.st.borrow_mut().deadline = None;
                        r
                    });
                    match passed {
                        // wait_until returns whether the test passed (false: timed out).
                        Ok(true) => {
                            due.push((s, true));
                            continue;
                        }
                        Ok(false) => limit.is_some_and(|l| now >= l),
                        Err(e) => {
                            self.errors += 1;
                            log::warn!("script {}: wait_until's test: {e}", self.name);
                            due.push((s, false));
                            continue;
                        }
                    }
                }
            };
            if ready {
                due.push((s, false));
            } else {
                keep.push(s);
            }
        }
        self.st.borrow_mut().sleepers.extend(keep);
        for (s, passed) in due {
            let Ok(t) = self.lua.registry_value::<Thread>(&s.thread) else { continue };
            let _ = self.lua.remove_registry_value(s.thread);
            let arg = match s.wake {
                Wake::Until(k, _) => {
                    let _ = self.lua.remove_registry_value(k);
                    Value::Boolean(passed)
                }
                _ => Value::Nil,
            };
            if self.ended {
                return;
            }
            self.resume(t, arg, s.who);
        }
    }
}

/// The `test` table's Rust side: the pad, measurements, results (the World's parts are in script_api.rs).
fn test_table(lua: &Lua) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let press = |hold: bool| {
        move |lua: &Lua, (b, s): (String, Option<f64>)| {
            let bits = buttons_of(&b)?;
            let until = Instant::now() + secs(s.unwrap_or(if hold { 1.0 } else { 0.1 }));
            state(lua).borrow_mut().held.push((bits, until));
            Ok(())
        }
    };
    t.set("tap", lua.create_function(press(false))?)?;
    t.set("hold", lua.create_function(press(true))?)?;
    for (n, k) in [("stick", 0usize), ("rstick", 1)] {
        t.set(
            n,
            lua.create_function(move |lua, (x, y, s): (f32, f32, Option<f64>)| {
                let until = Instant::now() + secs(s.unwrap_or(1.0));
                state(lua).borrow_mut().sticks[k] = Some(([x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)], until));
                Ok(())
            })?,
        )?;
    }
    t.set(
        "release",
        lua.create_function(|lua, ()| {
            let st = state(lua);
            let mut s = st.borrow_mut();
            s.held.clear();
            s.sticks = [None, None];
            Ok(())
        })?,
    )?;
    t.set(
        "keyboard",
        lua.create_function(|lua, text: String| {
            push(lua, Cmd::Keyboard(text));
            Ok(())
        })?,
    )?;
    t.set(
        "shot",
        lua.create_function(|lua, ()| {
            let n = super::next_shot();
            push(lua, Cmd::Shot(n));
            let st = state(lua);
            let mut s = st.borrow_mut();
            s.shots += 1;
            // Emulator runs capture the window at this line (tools outside the repo follow the log).
            log::info!("script shot {}", s.shots);
            // The file, relative to the data folder (a remote client's `get`): logs/run_NNN_shot_N.png.
            let path = super::run_file(&format!("shot_{n}"));
            let rel =
                path.strip_prefix(super::ROOT).unwrap_or(&path).to_string_lossy().trim_start_matches('/').to_string();
            Ok((n, format!("{rel}.png")))
        })?,
    )?;
    t.set("busy", lua.create_function(|lua, ()| Ok(state(lua).borrow().busy))?)?;
    // Shots are held in memory while a script runs (render::SHOT_HOLD): write them now, and how many are not yet on
    // the card (wait for 0 before fetching them).
    t.set(
        "flush_shots",
        lua.create_function(|_, ()| {
            crate::render::SHOT_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        })?,
    )?;
    t.set(
        "shots_pending",
        lua.create_function(|_, ()| Ok(crate::render::SHOTS_PENDING.load(std::sync::atomic::Ordering::Relaxed)))?,
    )?;
    t.set(
        "frame",
        lua.create_function(|lua, ()| {
            let f = state(lua).borrow().last;
            sample_table(lua, &f, 1.0)
        })?,
    )?;
    t.set(
        "measure_start",
        lua.create_function(|lua, ()| {
            state(lua).borrow_mut().measure = Measure { start: Some(Instant::now()), ..Default::default() };
            Ok(())
        })?,
    )?;
    t.set(
        "measure_stop",
        lua.create_function(|lua, ()| {
            let m = std::mem::take(&mut state(lua).borrow_mut().measure);
            let n = m.frames.max(1) as f32;
            let out = sample_table(lua, &m.sum, 1.0 / n)?;
            let secs = m.start.map_or(0.0, |s| s.elapsed().as_secs_f32());
            out.set("frames", m.frames)?;
            out.set("seconds", secs)?;
            out.set("fps", if secs > 0.0 { m.frames as f32 / secs } else { 0.0 })?;
            out.set("worst_ms", m.worst)?;
            out.set("slow", m.slow)?;
            out.set("very_slow", m.very_slow)?;
            out.set("gpu_late", m.gpu_late)?;
            Ok(out)
        })?,
    )?;
    t.set(
        "record",
        lua.create_function(|lua, (name, data): (String, Value)| {
            let st = state(lua);
            let mut s = st.borrow_mut();
            if s.results.is_none() {
                let path = super::run_file("results.jsonl");
                s.results = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
                log::info!("script results: {}", path.display());
            }
            let data: serde_json::Value = mlua::LuaSerdeExt::from_value(lua, data)?;
            let line = serde_json::json!({ "name": name, "data": data });
            log::info!("result {name}: {data}");
            if let Some(f) = s.results.as_mut() {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
            Ok(())
        })?,
    )?;
    t.set(
        "note",
        lua.create_function(|_, text: String| {
            log::info!("note: {text}");
            Ok(())
        })?,
    )?;
    t.set(
        "quit",
        lua.create_function(|lua, ()| {
            push(lua, Cmd::Quit);
            Ok(())
        })?,
    )?;
    t.set(
        "stats",
        lua.create_function(|lua, ()| {
            push(lua, Cmd::Stats);
            Ok(())
        })?,
    )?;
    t.set(
        "spot",
        lua.create_function(|lua, i: usize| {
            push(lua, Cmd::Spot(i));
            Ok(())
        })?,
    )?;
    t.set(
        "set",
        lua.create_function(|lua, (name, v): (String, Value)| {
            push(lua, Cmd::Set(name, v));
            Ok(())
        })?,
    )?;
    Ok(t)
}

/// A sample (or a sum scaled by `k` to an average) as a table: ms, cpu_ms, the parts by name, effects.
fn sample_table(lua: &Lua, f: &Sample, k: f32) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("ms", f.ms * k)?;
    t.set("cpu_ms", f.cpu * k)?;
    for (n, v) in PART_NAMES.iter().zip(f.parts) {
        t.set(*n, v * k)?;
    }
    t.set("fx_update", f.fx_update * k)?;
    t.set("fx_draw", f.fx_draw * k)?;
    t.set("fx_drawn", f.fx_drawn as f32 * k)?;
    t.set("particles", f.particles as f32 * k)?;
    t.set("draws", f.draws as f32 * k)?;
    t.set("chars", f.chars as f32 * k)?;
    t.set("placed", f.placed as f32 * k)?;
    Ok(t)
}
