//! NPC talk and the zone's event scripts: the shared VM (event_vm.rs) with a slim host: the dialogue window,
//! choices, the packets the script sends, and the cutscene staging in vita/cutscene.rs (scheduler tasks, their
//! camera paths and fades, the bound actors' bodies). What is not done yet (event motions, actor fades and hiding,
//! the crossfade) is logged and let pass, so the script carries on and the server hears its end.

use super::cutscene::{EvMotion, Stage};
use crate::client::net::{EventStart, NetCommand};
use crate::dat::DatIndex;
use crate::dat::dialog::Dialog;
use crate::dat::event::Block;
use crate::event_vm::{self, Busy, Effect, Host, Memory, PLAYER, Packet, Runtime, Start};
use std::time::Instant;

/// c2s 0x01A talk reaches this far (client/event.rs TALK_RANGE).
pub const TALK_RANGE: f32 = 6.0;

/// The dialogue window's text.
pub struct Msg {
    pub lines: Vec<String>,
    /// Waits for a button (7f 31); else it closes after `wait` ticks.
    pub prompt: bool,
    pub wait: f32,
    pub open: f32,
}

pub struct Choice {
    pub question: String,
    pub options: Vec<(u32, String)>,
    pub cursor: usize,
}

/// What the host gathers during a VM tick, for the world to act on.
#[derive(Default)]
struct Ui {
    msg: Option<Msg>,
    choice: Option<Choice>,
    /// Lines for the chat log.
    log: Vec<String>,
    sends: Vec<NetCommand>,
}

/// A running event.
pub struct Event {
    pub start: EventStart,
    rt: Runtime,
    ui: Ui,
    vm_ticks: f32,
    idle_since: Option<Instant>,
    /// The server's 0x052 came: an idle script is over.
    released: bool,
}

/// What the host asks the world for.
pub struct Who<'a> {
    pub me: u32,
    pub my_name: &'a str,
    pub female: bool,
    /// An entity's shown name.
    pub name: &'a dyn Fn(u32) -> Option<String>,
    /// Where an entity (or we, by our id) stands now and its direction byte: the event's actors start there.
    pub place: &'a dyn Fn(u32) -> Option<([f32; 3], u8)>,
    /// The game files, for the scheduler files the staging reads.
    pub index: &'a std::sync::Arc<DatIndex>,
}

struct VitaHost<'a> {
    ui: &'a mut Ui,
    index: u16,
    who: &'a Who<'a>,
    stage: &'a mut Stage,
}

/// An op's integer operand `i`.
fn int(args: &[event_vm::Arg], i: usize) -> Option<i32> {
    match args.get(i) {
        Some(event_vm::Arg::Int(v)) => Some(*v),
        _ => None,
    }
}

impl VitaHost<'_> {
    /// The VM's actor id as the world's (PLAYER is us).
    fn wid(&self, a: u32) -> u32 {
        if a == PLAYER { self.who.me } else { a }
    }

    fn hide(&mut self, id: u32, v: Option<i32>) {
        log::info!("event actor {id:#x}: {}", if v == Some(0) { "shown" } else { "hidden" });
        match v {
            Some(0) => {
                self.stage.hidden.remove(&id);
            }
            Some(_) => {
                self.stage.hidden.insert(id);
            }
            None => {}
        }
    }

    fn fx_who(&self, a: u32) -> crate::fx::sched::Who {
        if a == 0 { crate::fx::sched::Who::None } else { crate::fx::sched::Who::Actor(self.wid(a)) }
    }
}

impl Host for VitaHost<'_> {
    fn busy(&mut self, b: &Busy) -> bool {
        match b {
            Busy::Scheduler { file, tag, actor, target } => self.stage.running(*file, tag, *actor, *target),
            Busy::Op { op: 0x34 | 0x35, .. } => self.stage.area_busy || self.stage.area_want.is_some(),
            Busy::Op { op: 0x9a, .. } => self.stage.music_changing,
            Busy::Op { op: 0x75, .. } => self.stage.sub_busy,
            // Op 0x6c: until the actor's fade is over.
            Busy::Op { op: 0x6c, actor, .. } => {
                let id = self.wid(*actor);
                self.stage.fades.contains_key(&id)
            }
            // FUN_100b5210: the motion's files still load (the world starts it once they are in).
            Busy::MotionLoad { actor, .. } => {
                let id = self.wid(*actor);
                self.stage.motions.iter().any(|m| m.id == id)
            }
            // FUN_10084d40 (op 0x53): the scheduler of that name still waits or plays on the actor.
            Busy::Playing { actor, name } => {
                let id = self.wid(*actor);
                let n = name.trim_end_matches('?');
                self.stage.motions.iter().any(|m| m.id == id && m.name == *name)
                    || self.stage.motion_busy.get(&id).is_some_and(|b| b == name || (n.len() < 4 && b.starts_with(n)))
            }
            _ => false,
        }
    }

    fn camera_free(&self) -> bool {
        self.stage.camera_free
    }

    fn effect(&mut self, e: Effect) {
        match e {
            Effect::Scheduler { file, tag, actor, target, param } => {
                let who = [self.fx_who(actor), self.fx_who(target)];
                self.stage.start(self.who.index, file, tag, (actor, target), who, param);
            }
            Effect::SchedulerStop { file, tag, actor, target } => {
                let who = [self.fx_who(actor), self.fx_who(target)];
                self.stage.stop(file, &tag, (actor, target), who);
            }
            Effect::Camera { flag, .. } => self.stage.set_camera(flag),
            // FUN_10184380: op 0x34 loads an event area (another scene) like a zone; 0x35 with the zone's id brings
            // its scene back (client/event.rs). The world swaps it after this tick.
            Effect::Op { op: 0x34 | 0x35, args, .. } => {
                if let Some(event_vm::Arg::Int(v)) = args.first()
                    && (0..0x10000).contains(v)
                {
                    self.stage.area_want = Some(*v as u16);
                }
            }
            // FUN_100b5070: sub 0..7 music slot = val@2; 0x80..0x87 the same with a volume (client/event.rs).
            Effect::Op { op: 0x5c, sub: Some(sub), args, .. } if sub < 8 || (0x80..0x88).contains(&sub) => {
                let int = |i: usize| match args.get(i) {
                    Some(event_vm::Arg::Int(v)) => Some(*v),
                    _ => None,
                };
                if let Some(id) = int(1) {
                    let vol = if sub >= 0x80 { int(2).unwrap_or(0x7f) } else { 0x7f };
                    self.stage.music_slots.push(((sub & 7) as u16, id as u16, vol.clamp(0, 0xff) as u16));
                }
            }
            Effect::Op { op: 0x5c, sub: Some(0xa0 | 0xa1), args, .. } => {
                if let (Some(event_vm::Arg::Int(v)), Some(event_vm::Arg::Int(t))) = (args.get(1), args.get(2)) {
                    self.stage.music_fades.push((*v, *t));
                }
            }
            Effect::Op { op: 0x5c, sub: Some(0xb1), .. } => self.stage.music_restart = true,
            Effect::Op { op: 0x5d, args, .. } => {
                if let (Some(event_vm::Arg::Int(v)), Some(event_vm::Arg::Int(t))) = (args.first(), args.get(1)) {
                    self.stage.music_fades.push((*v, *t));
                }
            }
            Effect::Volume { mask, level, ticks } => self.stage.volumes.push((mask, level, ticks)),
            // FUN_100b5800: from the model's alpha to u8 val@5 over val@7 frames (0x80 = opaque).
            Effect::ActorFade { actor, alpha, frames } => {
                let id = self.wid(actor);
                let from = self.stage.alpha.get(&id).copied().unwrap_or(128.0);
                let (target, n) = (alpha.clamp(0, 0xff) as f32, frames.max(1) as f32);
                log::info!("event fade: {id:#x} alpha {from} -> {target} over {n} ticks");
                self.stage.fades.insert(id, (target, (target - from) / n, n));
            }
            // Ops 0x22 / 0x4e: u8@1 = 1 hides the actor while the event runs, 0 shows it; 0x90 hides it.
            Effect::Op { op: 0x22, actor, args, .. } => {
                let id = self.wid(actor);
                self.hide(id, int(&args, 0));
            }
            Effect::Op { op: 0x4e, args, .. } => {
                if let Some(event_vm::Arg::Actor(a)) = args.get(1) {
                    let id = self.wid(*a);
                    self.hide(id, int(&args, 0));
                }
            }
            Effect::Op { op: 0x75, sub: Some(s @ (0 | 2)), args, .. } => {
                if let Some(id) = int(&args, 0) {
                    log::info!("event: sub-area {id} {}", if s == 0 { "asked for" } else { "told to the server" });
                    self.stage.sub_asks.push((s, id as u32));
                    self.stage.sub_busy |= s == 0;
                }
            }
            Effect::Op { op: 0x90, actor, .. } => {
                let id = self.wid(actor);
                log::info!("event actor {id:#x}: hidden (op 0x90)");
                self.stage.hidden.insert(id);
            }
            // FUN_100b8710: the hour val@1 held (minute 0); weather val@3 at once, also with hour 0xff.
            Effect::Op { op: 0x77, args, .. } => {
                if let (Some(h), Some(wt)) = (int(&args, 0), int(&args, 1)) {
                    if h != 0xff {
                        self.stage.clock = Some(h as f32 * 60.0);
                    }
                    if wt != 0xff {
                        self.stage.weather = Some(wt as u16);
                        self.stage.weather_set = true;
                    }
                }
            }
            // FUN_100bab50: a day held at 00:30.
            Effect::Op { op: 0xa9, .. } => self.stage.clock = Some(30.0),
            // FUN_100b87e0: the clock runs again; 0x78 (FUN_100b87b0) also brings back the server's weather.
            Effect::Op { op: op @ (0x78 | 0xc9), .. } => {
                self.stage.clock = None;
                if op == 0x78 {
                    self.stage.weather_back = true;
                }
            }
            // FUN_100bb620 sub 0: weather val@2 blended in over val@4 / 25 s; kept after the event.
            Effect::Op { op: 0xae, sub: Some(0), args, .. } => {
                if let (Some(wt), Some(t)) = (int(&args, 0), int(&args, 1)) {
                    self.stage.weather_blends.push((wt as u16, t.max(0) as f32 / 25.0));
                }
            }
            // FUN_100bac90 9 / 10: the weather density held at 1.0.
            Effect::Op { op: 0xab, sub: Some(s @ (9 | 10)), .. } => self.stage.weather_full = s == 9,
            // Ops 0x2c / 0x5b / 0x66 (FUN_100b4c20 / FUN_100b5210): a scheduler of the actor's, after its motion files.
            // A new one replaces one still waiting (the actor's pending slot).
            Effect::Motion { op, actor, file, name, .. } => {
                let id = self.wid(actor);
                let name = if name == "xxxx" { String::new() } else { name.trim_matches('\0').to_string() };
                log::info!("event motion {op:#x}: {id:#x} {name:?} (file {file})");
                self.stage.motions.retain(|m| m.id != id);
                self.stage.motions.push(EvMotion { id, op, file, name, since: std::time::Instant::now() });
            }
            // Op 0x6b (FUN_100b53b0): the standing motion's name while the event runs; the motion playing is cut.
            Effect::IdleMotion { actor, name } => {
                let id = self.wid(actor);
                self.stage.idles.push((id, name));
            }
            // FUN_100b5510 (0x5f sub 2; 0xc1): the actor's event scheduler stops, its event motion files go.
            Effect::Op { op: op @ (0x5f | 0xc1), sub, args, .. } if op == 0xc1 || sub == Some(2) => {
                if let Some(event_vm::Arg::Actor(a)) = args.get(if op == 0xc1 { 0 } else { 1 }) {
                    let id = self.wid(*a);
                    self.stage.motion_stops.push(id);
                }
            }
            Effect::HideBuffs => self.stage.buffs_hidden = true,
            Effect::Position { op: 0x36 | 0x37, actor, .. } => {
                let id = self.wid(actor);
                self.stage.snap.insert(id);
            }
            Effect::Message { text, prompt, wait, .. } => {
                let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
                self.ui.log.extend(lines.iter().filter(|l| !l.trim().is_empty()).cloned());
                self.ui.msg =
                    Some(Msg { lines, prompt: prompt && wait.is_none(), wait: wait.unwrap_or(0) as f32, open: 0.0 });
            }
            Effect::Choice { question, options, cursor, .. } => {
                log::info!("event choice: {question:?} {:?}", options.iter().map(|o| &o.1).collect::<Vec<_>>());
                self.ui.choice = Some(Choice { question, options, cursor });
            }
            Effect::Send(p) => {
                let index = self.index;
                let c = match p {
                    Packet::EventUpdate { head, option } => NetCommand::EventEnd {
                        target: head.target,
                        index,
                        option,
                        zone: head.zone,
                        event: head.event,
                        mode: 1,
                    },
                    Packet::EventEnd { head, option } => NetCommand::EventEnd {
                        target: head.target,
                        index,
                        option,
                        zone: head.zone,
                        event: head.event,
                        mode: 0,
                    },
                    Packet::EventPos { head, x, y, z, dir, option } => NetCommand::EventPos {
                        pos: [x, y, z],
                        dir: dir_of(dir),
                        target: head.target,
                        index,
                        option,
                        zone: head.zone,
                        event: head.event,
                    },
                    Packet::Passwords { head, text } => {
                        let mut body = Vec::with_capacity(24);
                        body.extend_from_slice(&head.target.to_le_bytes());
                        body.extend_from_slice(&index.to_le_bytes());
                        body.extend_from_slice(&[0, 0]);
                        body.extend_from_slice(&text);
                        NetCommand::Packet { id: 0x060, body }
                    }
                    Packet::Raw { id, body } => NetCommand::Packet { id, body },
                };
                log::info!("event sends {c:?}");
                self.ui.sends.push(c);
            }
            Effect::End { option, cancelled } => log::info!("event end: option {option:#x}, cancelled {cancelled}"),
            Effect::Fault { actor, pc, op } => log::warn!("event fault: actor {actor:#x} pc {pc:#x} op {op:#x}"),
            other => log::debug!("event: {}", event_vm::describe(&other)),
        }
    }

    fn name(&self, actor: u32) -> String {
        let id = if actor == PLAYER { self.who.me } else { actor };
        if id == self.who.me {
            return self.who.my_name.to_string();
        }
        (self.who.name)(id).unwrap_or_default()
    }

    fn female(&self) -> bool {
        self.who.female
    }

    /// A bound actor's start (client/event.rs place). Without it every actor began at (0, 0, 0) and a script's walk
    /// to a spot (op 0x1e / 0x1f) took its whole way from there: Lucia's ferry event (0xdd) walked the guard and us
    /// ~44 units each, over a minute, before sending us to the pier (console run 034).
    fn place(&self, actor: u32) -> ([f32; 3], f32) {
        let id = if actor == PLAYER { self.who.me } else { actor };
        (self.who.place)(id).map_or(([0.0; 3], 0.0), |(p, d)| (p, d as f32 / 256.0 * std::f32::consts::TAU))
    }
}

/// Radians to the packets' direction byte (client/event.rs dir_of).
fn dir_of(rad: f32) -> u8 {
    ((rad / std::f32::consts::TAU * 256.0).round().rem_euclid(256.0)) as u8
}

/// A block bound to the event (client/event.rs bound_block).
pub fn bound_block(b: &Block, event: u16) -> bool {
    b.events.iter().any(|(id, _)| *id == event || *id == 0xfffe)
}

/// A zone's event scripts and dialogue, read once (World::event_files): read at every event start, they cost the
/// main thread ~310 ms in Lower Jeuno (console run 042, a door's event 0x40).
pub struct Files {
    pub blocks: std::sync::Arc<Vec<crate::dat::event::Block>>,
    pub dialog: Option<std::sync::Arc<Dialog>>,
}

impl Files {
    pub fn load(index: &DatIndex, fz: u16) -> Files {
        let blocks = crate::dat::event::load(index, fz)
            .map_err(|e| log::warn!("event file of zone {fz}: {e:#}"))
            .unwrap_or_default();
        let dialog = Dialog::load(index, fz).map_err(|e| log::warn!("dialogue of zone {fz}: {e:#}")).ok();
        Files { blocks: std::sync::Arc::new(blocks), dialog: dialog.map(std::sync::Arc::new) }
    }
}

/// The zone whose event and dialogue files the event reads (client/event.rs file_zone).
pub fn file_zone(s: &EventStart, current: u16) -> u16 {
    if (1000..=0x513).contains(&current) {
        current + 1000
    } else if s.zone == s.zone2 {
        s.zone
    } else {
        s.zone2 + 1000
    }
}

impl Event {
    /// Loads the event's script; None when the zone's file has nothing for it (the caller ends it at once).
    pub fn start(
        files: &Files,
        s: EventStart,
        zone: u16,
        mem: Memory,
        names: Option<std::sync::Arc<dyn crate::dat::names::NameSource>>,
        who: &Who,
        stage: &mut Stage,
    ) -> Option<Event> {
        let fz = file_zone(&s, zone);
        if !files.blocks.iter().any(|b| bound_block(b, s.event)) {
            log::warn!("event {:#x}: no script in zone {fz}", s.event);
            return None;
        }
        // Shared with the VM, not copied (a copy cost ~31 ms on the console, run 043).
        let (blocks, dialog) = (files.blocks.clone(), files.dialog.clone());
        let start =
            Start { zone: s.zone, event: s.event, target: s.target, params: s.params, strings: s.strings.clone() };
        let mut ui = Ui::default();
        let rt = {
            let mut host = VitaHost { ui: &mut ui, index: s.index, who, stage };
            let mut rt = Runtime::start_shared(blocks, dialog, start, mem, &mut host);
            if let Some(n) = names {
                rt.set_names(n);
            }
            rt
        };
        Some(Event { start: s, rt, ui, vm_ticks: 0.0, idle_since: None, released: false })
    }

    pub fn msg(&self) -> Option<&Msg> {
        self.ui.msg.as_ref()
    }

    pub fn choice(&self) -> Option<&Choice> {
        self.ui.choice.as_ref()
    }

    pub fn params(&mut self, num: [u32; 8]) {
        self.rt.params(num);
    }

    pub fn strings(&mut self, s: Vec<String>) {
        self.rt.set_strings(s);
    }

    pub fn release(&mut self, mode: u8, event: u16) {
        self.released = true;
        self.rt.release(mode, event);
    }

    /// s2c 0x05B / 0x065 position modes 1 and 2 end the event's 0x05C round trip (client/event.rs position_ack,
    /// FUN_1009d500). Without it an event that moves us (Selbina's ferry, Lucia's event 0xdd: "Please proceed to the
    /// pier") waited for ever with its window up (console run 034).
    pub fn position_ack(&mut self) {
        self.rt.position_ack();
    }

    /// The window's button: the message goes on.
    pub fn advance(&mut self) {
        if self.ui.msg.take().is_some() {
            self.rt.close_message();
        }
    }

    pub fn move_cursor(&mut self, by: isize) {
        if let Some(c) = &mut self.ui.choice {
            let n = c.options.len().max(1) as isize;
            c.cursor = (c.cursor as isize + by).rem_euclid(n) as usize;
        }
    }

    /// Picks the cursor's option, or cancels (None) when the script allows it.
    pub fn choose(&mut self, pick: bool) {
        if let Some(c) = self.ui.choice.take() {
            let id = if pick { c.options.get(c.cursor).map(|o| o.0) } else { None };
            log::info!("event choice: {id:?}");
            self.rt.choose(id);
        }
    }

    /// Runs the VM for `dt` (in 60 Hz ticks, at most 4 a frame). Returns the packets to send and the log lines;
    /// `done` set once the event is over (the server has been told).
    pub fn tick(&mut self, dt: f32, who: &Who, stage: &mut Stage) -> (Vec<NetCommand>, Vec<String>, bool) {
        let ticks = dt * 60.0;
        if let Some(m) = &mut self.ui.msg {
            m.open += ticks;
            if !m.prompt && m.open >= m.wait.max(1.0) {
                self.ui.msg = None;
                self.rt.close_message();
            }
        }
        self.vm_ticks = (self.vm_ticks + ticks).min(4.0);
        while self.vm_ticks >= 1.0 && !self.rt.done() {
            self.vm_ticks -= 1.0;
            stage.step(who.index, 1.0);
            let mut host = VitaHost { ui: &mut self.ui, index: self.start.index, who, stage: &mut *stage };
            self.rt.tick(&mut host, 1.0);
            stage.sync(self.rt.actors(), who.me, 1.0);
        }
        stage.drawn(ticks);
        let mut done = self.rt.done();
        if !done && self.rt.idle() && self.ui.msg.is_none() && self.ui.choice.is_none() {
            // Every thread ended without an end op: the server ends these (0x052), else we cancel.
            let since = *self.idle_since.get_or_insert_with(Instant::now);
            if self.released || since.elapsed().as_secs_f32() > 10.0 {
                let s = &self.start;
                log::info!("event {:#x}: idle, cancelled", s.event);
                self.ui.sends.push(NetCommand::EventEnd {
                    target: s.target,
                    index: s.index,
                    option: 0x4000_0000,
                    zone: s.zone,
                    event: s.event,
                    mode: 0,
                });
                done = true;
            }
        } else {
            self.idle_since = None;
        }
        (std::mem::take(&mut self.ui.sends), std::mem::take(&mut self.ui.log), done)
    }

    /// The actors the event binds, as the world's ids.
    pub fn bound(&self, me: u32) -> Vec<u32> {
        self.rt.actors().map(|(a, _)| if a == PLAYER { me } else { a }).collect()
    }

    /// The VM's M / G registers and name slots, kept between events.
    pub fn memory(&self) -> Memory {
        self.rt.mem.clone()
    }
}
