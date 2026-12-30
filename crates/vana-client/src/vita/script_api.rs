//! The game side of the Vita's Lua API (vita/script.rs is the runtime): a child of world.rs, so it reads the World's
//! fields as they are. Names follow the desktop mod API (client/lua/api.rs, docs/lua-mods.md 4.6): `game.player()`,
//! `game.zone()`, `game.target()`, `game.entity(id)`, `game.entities{distance, kinds}`, `chat.send(line)`,
//! `chat.add(text)`. A call reads the World during the script's slice only: the World is reached through a pointer set
//! around it (bind / unbind), and anything that changes the game goes through script::Cmd, applied after the slice.

use super::super::script::{self, Cmd};
use super::*;
use mlua::{Lua, Table, Value};

/// The World for the slice (null outside it).
struct WorldRef(*const World);

pub(super) fn bind(lua: &Lua, w: &World) {
    lua.set_app_data(WorldRef(w as *const World));
}

pub(super) fn unbind(lua: &Lua) {
    lua.set_app_data(WorldRef(std::ptr::null()));
}

fn world(lua: &Lua) -> mlua::Result<&World> {
    let p = lua.app_data_ref::<WorldRef>().map_or(std::ptr::null(), |r| r.0);
    if p.is_null() {
        return Err(mlua::Error::runtime("the game is read only while the script runs (not from another thread)"));
    }
    // SAFETY: bind sets it from a live &World for the length of the slice; nothing changes the World until unbind.
    Ok(unsafe { &*p })
}

fn pos(lua: &Lua, p: Vec3) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("x", p.x)?;
    t.set("y", p.y)?;
    t.set("z", p.z)?;
    Ok(t)
}

fn kind_name(a: &Actor) -> &'static str {
    match a.kind {
        EntityKind::Player => "player",
        _ if a.mob => "mob",
        _ => "npc",
    }
}

fn my_pos(w: &World) -> Vec3 {
    w.me.as_ref().map_or(Vec3::ZERO, |m| m.pos)
}

fn player(lua: &Lua, w: &World) -> mlua::Result<Option<Table>> {
    let Some(me) = &w.me else { return Ok(None) };
    let t = lua.create_table()?;
    t.set("name", w.my_name.as_str())?;
    t.set("id", me.id)?;
    t.set("index", me.index)?;
    t.set("zone", w.zone.as_ref().map(|z| z.id))?;
    t.set("pos", pos(lua, me.pos)?)?;
    t.set("heading", me.face)?;
    t.set("status", me.motion.status)?;
    t.set("moving", me.moving)?;
    t.set("me", true)?;
    t.set("kind", "player")?;
    if let Some((hp, mp, tp, hpp, mpp)) = w.vitals {
        t.set("hp", hp)?;
        t.set("mp", mp)?;
        t.set("tp", tp)?;
        t.set("hpp", hpp)?;
        t.set("mpp", mpp)?;
    }
    Ok(Some(t))
}

fn entity(lua: &Lua, w: &World, id: u32, a: &Actor) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", id)?;
    t.set("index", a.index)?;
    t.set("name", a.name.as_str())?;
    t.set("kind", kind_name(a))?;
    t.set("pos", pos(lua, a.target)?)?;
    t.set("heading", a.face)?;
    t.set("status", a.motion.status)?;
    t.set("hpp", a.hpp)?;
    t.set("claim", a.claim)?;
    t.set("targetable", !a.untargetable && !a.target_off)?;
    t.set("distance", a.target.distance(my_pos(w)))?;
    // The server's hide state (0x00E status 2 / 3, worms underground), its "not a target" bit, the sub-animation (a
    // worm's 1 = burrowed), and how much of it is drawn (0 hidden or faded out).
    t.set("hidden", a.server_hidden)?;
    t.set("target_off", a.target_off)?;
    t.set("sub", a.sub[0])?;
    t.set("drawn", pos(lua, a.drawn)?)?;
    t.set("alpha", w.actor_alpha(id))?;
    Ok(t)
}

/// game / chat and the World's parts of `test` (test.target, test.heap, test.spot_label, test.scripts).
pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    let game = lua.create_table()?;
    game.set("player", lua.create_function(|lua, ()| player(lua, world(lua)?))?)?;
    game.set("zone", lua.create_function(|lua, ()| Ok(world(lua)?.zone.as_ref().map(|z| z.id)))?)?;
    game.set(
        "zone_name",
        lua.create_function(|lua, id: Option<u16>| {
            let w = world(lua)?;
            let id = id.or(w.zone.as_ref().map(|z| z.id));
            Ok(id.map(|z| w.area(z)))
        })?,
    )?;
    game.set(
        "entity",
        lua.create_function(|lua, id: u32| {
            let w = world(lua)?;
            if w.me.as_ref().is_some_and(|m| m.id == id) {
                return player(lua, w);
            }
            w.actors.get(&id).map(|a| entity(lua, w, id, a)).transpose()
        })?,
    )?;
    game.set(
        "entities",
        lua.create_function(|lua, opts: Option<Table>| {
            let w = world(lua)?;
            let max = opts.as_ref().map(|o| o.get::<Option<f32>>("distance")).transpose()?.flatten();
            let kinds = opts.as_ref().map(|o| o.get::<Option<Vec<String>>>("kinds")).transpose()?.flatten();
            let out = lua.create_table()?;
            if kinds.as_ref().is_none_or(|k| k.iter().any(|k| k == "player"))
                && let Some(p) = player(lua, w)?
            {
                out.push(p)?;
            }
            let me = my_pos(w);
            let mut list: Vec<(&u32, &Actor)> = w.actors.iter().collect();
            list.sort_by_key(|(_, a)| a.index);
            for (id, a) in list {
                if max.is_some_and(|m| a.target.distance(me) > m) {
                    continue;
                }
                if kinds.as_ref().is_some_and(|k| !k.iter().any(|k| k == kind_name(a))) {
                    continue;
                }
                out.push(entity(lua, w, *id, a)?)?;
            }
            Ok(out)
        })?,
    )?;
    game.set(
        "target",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            match w.target {
                Some(id) if w.me.as_ref().is_some_and(|m| m.id == id) => player(lua, w),
                Some(id) => w.actors.get(&id).map(|a| entity(lua, w, id, a)).transpose(),
                None => Ok(None),
            }
        })?,
    )?;
    game.set("weather", lua.create_function(|lua, ()| Ok(world(lua)?.weather))?)?;
    game.set(
        "buffs",
        lua.create_function(|lua, ()| {
            Ok(world(lua)?.buffs.iter().copied().filter(|&b| b != 0xffff).collect::<Vec<u16>>())
        })?,
    )?;
    g.set("game", game)?;

    let chat = lua.create_table()?;
    chat.set(
        "send",
        lua.create_function(|lua, line: String| {
            script::push(lua, Cmd::Send(line));
            Ok(())
        })?,
    )?;
    chat.set(
        "add",
        lua.create_function(|lua, text: String| {
            script::push(lua, Cmd::Add(text));
            Ok(())
        })?,
    )?;
    g.set("chat", chat)?;

    let test: Table = g.get("test")?;
    test.set(
        "target",
        lua.create_function(|lua, name: String| {
            script::push(lua, Cmd::Target(name));
            Ok(())
        })?,
    )?;
    test.set(
        "heap",
        lua.create_function(|lua, ()| {
            let (used, taken) = super::super::sys::heap_mib();
            let t = lua.create_table()?;
            t.set("in_use_mib", used)?;
            t.set("taken_mib", taken)?;
            Ok(t)
        })?,
    )?;
    test.set("spot_label", lua.create_function(|lua, ()| Ok(world(lua)?.spot_label.clone()))?)?;
    test.set("spots", lua.create_function(|_, ()| Ok(super::super::spots::SPOTS.len()))?)?;
    test.set("scripts", lua.create_function(|_, ()| Ok(script::list()))?)?;
    Ok(())
}

/// Applies a script's command; `shot` asks for this frame's screenshot.
pub(super) fn apply(w: &mut World, c: Cmd, shot: &mut Vec<u32>) {
    match c {
        Cmd::Send(l) => w.script_sends.push_back(ScriptSend::Line(l)),
        Cmd::Add(t) => w.print(&t, [0x80, 0x80, 0x80, 0x80]),
        Cmd::Shot(n) => shot.push(n),
        Cmd::Stats => w.stats_now = true,
        Cmd::Spot(i) => w.script_sends.push_back(ScriptSend::Spot(i)),
        Cmd::Target(n) => w.target_named(&n),
        Cmd::Quit => {
            w.shutdown = true;
            w.script_sends.push_back(ScriptSend::Line("/logout".into()));
        }
        Cmd::Set(name, v) => set_setting(w, &name, &v),
        Cmd::Keyboard(text) => {
            if let Some(ime) = &mut w.ime {
                ime.abort();
                w.ime_answer = Some(text);
            }
        }
    }
}

/// test.set(name, value): the debug menu's settings by their script names (as autotest.txt's verbs).
fn set_setting(w: &mut World, name: &str, v: &Value) {
    use std::sync::atomic::Ordering::Relaxed;
    let text = match v {
        Value::String(s) => s.to_string_lossy().to_string(),
        Value::Boolean(b) => if *b { "on" } else { "off" }.to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => format!("{n}"),
        _ => String::new(),
    };
    let on = !matches!(text.as_str(), "off" | "false" | "0");
    let num = text.parse::<usize>().ok();
    match name {
        "weatherfx" => w.set_weather_fx(match text.as_str() {
            "off" | "0" => 0,
            "25" => 1,
            "50" => 2,
            "60" => 3,
            "75" => 4,
            "auto" => 6,
            _ => 5,
        }),
        "damagenumbers" => {
            crate::render::effects::DAMAGE_NUMBERS.store(on, Relaxed);
            log::info!("damage numbers {}", if on { "on" } else { "off" });
        }
        "nearlayer" => {
            crate::render::effects::NEAR_LAYER.store(on, Relaxed);
            log::info!("near effects at quarter resolution {}", if on { "on" } else { "off" });
        }
        "wallcheck" => {
            crate::render::effects::WALL_CHECK.store(on, Relaxed);
            log::info!("effects behind walls left out: {}", if on { "on" } else { "off" });
        }
        "latelayer" => {
            let small = text.trim() == "sixteenth";
            crate::render::effects::LATE_SIXTEENTH.store(small, Relaxed);
            log::info!("model glow layer at {}", if small { "1/16 resolution" } else { "quarter resolution" });
        }
        "glowlayer" => {
            // on / off, or auto: the frame times decide (render::effects::GLOW_AUTO).
            let auto = text.trim() == "auto";
            crate::render::effects::GLOW_LAYER.store(on || auto, Relaxed);
            crate::render::effects::GLOW_AUTO.store(auto, Relaxed);
            log::info!(
                "big glows at quarter resolution {}",
                if auto {
                    "auto"
                } else if on {
                    "on"
                } else {
                    "off"
                }
            );
        }
        "fxthreads" => {
            let t = num.unwrap_or(3);
            crate::render::effects::FX_THREADS.store(t, Relaxed);
            log::info!("effects update threads: {t}");
        }
        "fxbudget" => {
            crate::render::effects::FX_BUDGET.store(num.unwrap_or(0), Relaxed);
            log::info!("effects budget: {}", num.unwrap_or(0));
        }
        "chars" => {
            CHAR_CAP.store(num.unwrap_or(0), Relaxed);
            log::info!("characters drawn: {}", num.unwrap_or(0));
        }
        // VITA-DEBUG: area environments' light on scenery (A/B).
        "arealight" => {
            crate::render::zone::AREA_LIGHT.store(on, Relaxed);
            log::info!("area light {}", if on { "on" } else { "off" });
        }
        "overlays" => {
            crate::render::effects::OVERLAYS.store(on, Relaxed);
            log::info!("scenery overlays {}", if on { "on" } else { "off" });
        }
        "scenemerge" => {
            crate::render::zone::MERGE.store(on, Relaxed);
            log::info!("scenery merge {}", if on { "on" } else { "off" });
        }
        "scenery" => {
            let shared = text != "perdraw" && on;
            crate::render::zone::SHARED_BUFFERS.store(shared, Relaxed);
            log::info!("scenery buffers {}", if shared { "shared" } else { "per draw" });
        }
        // VITA-DEBUG: the per-generator timers of the "fx instances by owner" line.
        "fxtimers" => {
            crate::fx::DBG_BY_INSTANCE.store(on, Relaxed);
            log::info!("fx timers {}", if on { "on" } else { "off" });
        }
        "scenescale" => {
            let mode = match text.strip_prefix("auto") {
                Some(min) => 1000 + min.parse::<u32>().unwrap_or(67).clamp(25, 100),
                None => num.unwrap_or(100).clamp(25, 100) as u32,
            };
            crate::vita::menu::SCENE_MODE.store(mode, Relaxed);
            log::info!("scene resolution: {}", crate::vita::menu::scene_mode_text(mode));
        }
        "fxhideside" => {
            crate::render::effects::FX_HIDE_SIDE.store(text.parse().unwrap_or(0), std::sync::atomic::Ordering::Relaxed)
        }
        "fxhide" | "fxprobe" => {
            let names: Vec<[u8; 4]> = text
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|n| {
                    let mut k = [b'*', 0, 0, 0];
                    if n != "*" {
                        k = [b' '; 4];
                        for (d, c) in k.iter_mut().zip(n.bytes()) {
                            *d = c;
                        }
                    }
                    k
                })
                .collect();
            // VITA-DEBUG: fxprobe names the generators the 10 s probe lines describe.
            let to =
                if name == "fxprobe" { &crate::render::effects::FX_PROBE } else { &crate::render::effects::FX_HIDE };
            log::info!("{name}: {text:?}");
            if let Ok(mut h) = to.lock() {
                *h = names;
            }
        }
        "lamps" => {
            LAMPS.store(on, Relaxed);
            log::info!("lamps {}", if on { "on" } else { "off" });
        }
        "firstperson" => w.set_first_person(on),
        "lockon" => w.set_lock(on),
        "weather" => w.force_weather(text.parse().ok()),
        "time" => w.set_time(text.parse().ok()),
        _ => log::warn!(
            "script: no setting {name:?} (weatherfx, nearlayer, damagenumbers, glowlayer, latelayer, wallcheck, fxthreads, fxbudget, chars, arealight, overlays, scenemerge, scenery, scenescale, lamps, fxhide, firstperson, lockon, weather, time)"
        ),
    }
}
