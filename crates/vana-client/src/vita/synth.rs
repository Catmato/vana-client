//! Synthesis (client/synth.rs, MODLOG "Synthesis"): the main menu's Synthesis lists our crystals, a crystal's Use
//! opens the window with it: the crystal and eight material slots, a slot's inventory list (and how many of a
//! stack), Synthesize sends c2s 0x096. The server times the synthesis itself (LSB CSynthState) and answers s2c 0x06F
//! (ours: the result lines), 0x070 (others' results) and 0x030 (the animation: the actor's res0, the effect file's
//! frst then its end ednn / edmm / edxx, res2). History, /lastsynth and cmbmenu's favourites are not done.

use super::*;
use crate::fx::sched::Who;

/// c2s 0x096's unit limit.
const UNITS: u32 = 8;

#[derive(Default)]
pub(super) struct Synth {
    /// The crystal (inventory slot, item) and the slots (inventory slot, item, count; 0 empty).
    crystal: (u8, u16),
    slots: [(u8, u16, u32); 8],
    /// A request sent, waiting for 0x06F, since when (30 s at most, as client/synth.rs).
    waiting: Option<Instant>,
    /// The count page's quantity.
    pub(super) qty: u32,
    /// The animations running, by actor, and the last frame's time (their ticks).
    anims: HashMap<u32, SynthAnim>,
    last: Option<Instant>,
}

#[derive(Clone, Copy)]
struct SynthAnim {
    /// The effect file, its end scheduler (ednn / edmm / edxx), the state (0 start, 1 res0, 2 frst, 3 end, done),
    /// the server's timer (ticks; 0 none) and when the state began.
    file: u32,
    end: u32,
    state: u8,
    timer: f32,
    since: Instant,
    /// Seconds until res0's kneel is reached (frst waits for it).
    kneel: f32,
}

fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

/// FUN_100e4240's HashNo: the crystal (cluster ids folded), the unit count and the first (lowest) item.
fn hash(crystal: u16, items: u8, first: u16) -> u8 {
    let c = match crystal {
        0x196a..=0x1971 => crystal - 0x96a,
        0x108e..=0x1095 => crystal - 0x8e,
        c => c,
    } as u64;
    ((items as u64 + 5) * (first as u64 + 7) * (c + 3) % 0x7f) as u8
}

impl World {
    fn is_crystal(&self, id: u16) -> bool {
        self.item_rec(id).is_some_and(|r| r.item_type == 8)
    }

    /// We are synthesizing: a request out, our animation playing, or our status 0x2c (movement is locked).
    pub(super) fn synth_busy(&self) -> bool {
        self.synth.waiting.is_some()
            || self.synth.anims.contains_key(&self.my_id())
            || self.me.as_ref().is_some_and(|m| m.motion.status == 0x2c)
    }

    /// A crystal in the inventory (container 0: synthesis takes them from there only).
    pub(super) fn synth_crystal_at(&self, c: u8, i: u8) -> bool {
        c == 0 && self.inv.get(&(0, i)).is_some_and(|e| self.is_crystal(e.0))
    }

    /// A crystal's Use (or a pick in the crystal list): the window with that crystal, its slots empty.
    pub(super) fn synth_open(&mut self, slot: u8) {
        let Some(&(id, ..)) = self.inv.get(&(0, slot)) else { return };
        if !self.synth_free_slot() {
            self.refuse(0x8c);
            return;
        }
        self.synth.crystal = (slot, id);
        self.synth.slots = Default::default();
        match &mut self.menu {
            Some(m) => m.open(Page::Synth),
            None => self.menu = Some(Menu::new(Page::Synth)),
        }
    }

    /// A filled material slot's inventory slot (the description panel).
    pub(super) fn synth_slot_inv(&self, k: u8) -> Option<(u8, u8)> {
        let s = self.synth.slots.get(k as usize)?;
        (s.2 > 0).then_some((0, s.0))
    }

    /// client/synth.rs free_slot: an empty inventory slot within 0x01C's size (unknown size: assumed free).
    fn synth_free_slot(&self) -> bool {
        let size = self.inv_max[0] as usize;
        size == 0 || (1..size).any(|i| self.inv.get(&(0, i as u8)).is_none_or(|e| e.0 == 0))
    }

    fn synth_units(&self) -> u32 {
        self.synth.slots.iter().map(|s| s.2).sum()
    }

    pub(super) fn synth_rows(&self, page: Page) -> Vec<(String, Item)> {
        let s = &self.synth;
        let name_n =
            |id: u16, n: u32| format!("{}{}", self.item_name(id), if n > 1 { format!(" x{n}") } else { String::new() });
        match page {
            Page::SynthCrystal => {
                let mut v: Vec<(String, Item)> = self
                    .inv
                    .range((0u8, 1u8)..=(0, 255))
                    .filter(|&(_, &(id, ..))| id != 0 && self.is_crystal(id))
                    .map(|(&(_, i), &(id, n, _))| (name_n(id, n), Item::SynthCrystalPick(i)))
                    .collect();
                if v.is_empty() {
                    v.push(("(no crystals)".into(), Item::SynthNo));
                }
                v
            }
            Page::Synth => {
                let mut v = vec![(format!("Crystal: {}", self.item_name(s.crystal.1)), Item::Page(Page::SynthCrystal))];
                for (k, &(_, id, n)) in s.slots.iter().enumerate() {
                    let label = if n > 0 { format!("{}. {}", k + 1, name_n(id, n)) } else { format!("{}. -", k + 1) };
                    v.push((label, Item::SynthSlot(k as u8)));
                }
                let ready = self.synth_units() > 0 && s.waiting.is_none();
                v.push(("Synthesize".into(), if ready { Item::SynthGo } else { Item::SynthNo }));
                v
            }
            Page::SynthPick(k) => {
                let mut v = Vec::new();
                for (&(_, i), &(id, n, _)) in self.inv.range((0u8, 1u8)..=(0, 255)) {
                    if id == 0 {
                        continue;
                    }
                    // FUN_101e0580: linkshells, worn items and the crystal grey; a stack already placed marked.
                    let worn = self.equip.contains(&Some((0, i)));
                    let placed = s.slots.iter().any(|x| x.2 > 0 && x.0 == i);
                    let no = (0x201..=0x203).contains(&id) || worn || i == s.crystal.0;
                    let mark = if placed { "  (placed)" } else { "" };
                    v.push((format!("{}{mark}", name_n(id, n)), if no { Item::SynthNo } else { Item::SynthPut(k, i) }));
                }
                if v.is_empty() {
                    v.push(("(nothing)".into(), Item::SynthNo));
                }
                v
            }
            Page::SynthCount(_, inv) => {
                let id = self.inv.get(&(0, inv)).map_or(0, |e| e.0);
                let max = self.synth_count_max(page);
                vec![(format!("{} x{}\t{} / {max}", self.item_name(id), s.qty, s.qty), Item::SynthCountOk)]
            }
            _ => Vec::new(),
        }
    }

    /// A slot's most: what the stack holds, within the eight units with the other slots.
    fn synth_count_max(&self, page: Page) -> u32 {
        let Page::SynthCount(k, inv) = page else { return 1 };
        let held = self.inv.get(&(0, inv)).map_or(1, |e| e.1);
        let others: u32 = self.synth.slots.iter().enumerate().filter(|(j, _)| *j != k as usize).map(|(_, s)| s.2).sum();
        held.min(UNITS.saturating_sub(others)).max(1)
    }

    pub(super) fn synth_count_step(&mut self, step: i32) {
        let Some(page) = self.menu.as_ref().map(|m| m.page) else { return };
        let max = self.synth_count_max(page) as i32;
        self.synth.qty = (self.synth.qty as i32 + step).clamp(1, max) as u32;
    }

    /// FUN_101e0d30: the slot takes the stack (a stack placed elsewhere moves here; the same stack on this slot is
    /// taken out). Back to the window.
    fn synth_place(&mut self, k: u8, inv: u8, n: u32) {
        let id = self.inv.get(&(0, inv)).map_or(0, |e| e.0);
        let k = k as usize;
        if let Some(j) = self.synth.slots.iter().position(|x| x.2 > 0 && x.0 == inv) {
            self.synth.slots[j] = (0, 0, 0);
        }
        self.synth.slots[k] = (inv, id, n);
        if let Some(m) = &mut self.menu {
            while m.page != Page::Synth && m.back() {}
        }
    }

    pub(super) fn synth_pick(&mut self, item: Item) {
        match item {
            Item::SynthCrystalPick(slot) => {
                // From the window's crystal row: back to it with the new crystal, the slots kept.
                let from_window = self.menu.as_ref().is_some_and(|m| m.came_from(Page::Synth));
                if from_window {
                    if let Some(&(id, ..)) = self.inv.get(&(0, slot)) {
                        self.synth.crystal = (slot, id);
                    }
                    if let Some(m) = &mut self.menu {
                        m.back();
                    }
                } else {
                    self.synth_open(slot);
                }
            }
            Item::SynthSlot(k) => {
                if self.synth.slots[k as usize].2 > 0 {
                    self.synth.slots[k as usize] = (0, 0, 0);
                } else if self.synth_units() >= UNITS {
                    self.refused = true;
                } else if let Some(m) = &mut self.menu {
                    m.open(Page::SynthPick(k));
                }
            }
            Item::SynthPut(k, inv) => {
                let held = self.inv.get(&(0, inv)).map_or(0, |e| e.1);
                if held > 1 && self.synth_count_max(Page::SynthCount(k, inv)) > 1 {
                    self.synth.qty = 1;
                    if let Some(m) = &mut self.menu {
                        m.open(Page::SynthCount(k, inv));
                    }
                } else {
                    self.synth_place(k, inv, 1);
                }
            }
            Item::SynthCountOk => {
                if let Some(Page::SynthCount(k, inv)) = self.menu.as_ref().map(|m| m.page) {
                    let n = self.synth.qty;
                    self.synth_place(k, inv, n);
                }
            }
            Item::SynthGo => self.synth_send(),
            _ => self.refused = true,
        }
    }

    /// FUN_101e0770 + the c2s 0x096 body (0x20 bytes): HashNo, crystal id / index, the units sorted ascending by item
    /// id with their inventory indexes. Refused with nothing placed (group 7 0x63), a request in flight (0x64), or a
    /// crystal / material no longer held.
    fn synth_send(&mut self) {
        if self.synth.waiting.is_some() {
            self.refuse(0x64);
            return;
        }
        let (cslot, cid) = self.synth.crystal;
        let held = |w: &World, slot: u8, id: u16, n: u32| w.inv.get(&(0, slot)).is_some_and(|e| e.0 == id && e.1 >= n);
        if !held(self, cslot, cid, 1) || self.synth.slots.iter().any(|&(i, id, n)| n > 0 && !held(self, i, id, n)) {
            self.refused = true;
            return;
        }
        let mut units: Vec<(u16, u8)> = Vec::new();
        for &(i, id, n) in self.synth.slots.iter().filter(|s| s.2 > 0) {
            units.extend((0..n).map(|_| (id, i)));
        }
        if units.is_empty() {
            self.refuse(0x63);
            return;
        }
        if !self.synth_free_slot() {
            self.refuse(0x8c);
            return;
        }
        units.sort_by_key(|u| u.0);
        let mut b = vec![0u8; 0x20];
        b[0] = hash(cid, units.len() as u8, units[0].0);
        b[2..4].copy_from_slice(&cid.to_le_bytes());
        (b[4], b[5]) = (cslot, units.len() as u8);
        for (k, u) in units.iter().enumerate() {
            b[6 + 2 * k..8 + 2 * k].copy_from_slice(&u.0.to_le_bytes());
            b[0x16 + k] = u.1;
        }
        log::info!("synth: c2s 0x096 crystal {cid} (slot {cslot}), units {units:?}");
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x096, body: b });
        self.synth.waiting = Some(Instant::now());
        self.menu = None;
    }

    fn synth_line9(&mut self, id: usize) {
        let Some(bt) = &self.battle else { return };
        let colour = bt.colour_in(0x79, &self.cfg);
        if let Some(l) = bt.group9(id) {
            self.print(&l, colour);
        }
    }

    /// s2c 0x06F (LAB_101e0940 + FUN_101e1850): Result 0 7031 0xa0 + Grade, 0xc 0xa9, 1 group 9 0xa then 0xa4 per
    /// lost item; the refusals' group 9 lines.
    pub(super) fn on_synth_result(&mut self, a: crate::client::synth::Answer) {
        log::info!("synth: result {} grade {} item {} x{} lost {:?}", a.result, a.grade, a.item, a.count, a.breaks);
        self.synth.waiting = None;
        let work = |item: u16, n: u8| [item as i32, n as i32, 0, 0, 0];
        match a.result {
            0 => {
                let ctx = Ctx { work: work(a.item, a.count), ..self.ctx() };
                self.print_system(0xa0 + a.grade.clamp(0, 3) as u16, &ctx);
            }
            0xc => {
                let ctx = Ctx { work: work(a.item, a.count), ..self.ctx() };
                self.print_system(0xa9, &ctx);
            }
            1 => {
                self.synth_line9(0xa);
                for b in a.breaks.into_iter().filter(|b| *b != 0) {
                    let ctx = Ctx { work: work(b, 1), ..self.ctx() };
                    self.print_system(0xa4, &ctx);
                }
            }
            2 | 0xe => self.synth_line9(0xc),
            3 => self.synth_line9(9),
            4 => self.synth_line9(0xe),
            6 => self.synth_line9(0xd),
            7 => self.synth_line9(0x10),
            0xd => self.refuse(0x64),
            _ => self.synth_line9(0xb),
        }
    }

    /// s2c 0x070 (LAB_100e3f70): file 7031 0xc8 + Grade / 0xcc per lost item / 0xcd, the name in string slot 2.
    pub(super) fn on_synth_others(&mut self, a: crate::client::synth::Answer) {
        let ctx = |w: &World, item: u16, n: u8| Ctx {
            work: [item as i32, n as i32, 0, 0, 0],
            strings: [a.name.clone(), String::new()],
            ..w.ctx()
        };
        match a.result {
            0 => {
                let c = ctx(self, a.item, a.count);
                self.print_system(0xc8 + a.grade.clamp(0, 3) as u16, &c);
            }
            1 => {
                for b in a.breaks.into_iter().filter(|b| *b != 0) {
                    let c = ctx(self, b, 1);
                    self.print_system(0xcc, &c);
                }
            }
            0xc => {
                let c = ctx(self, a.item, a.count);
                self.print_system(0xcd, &c);
            }
            _ => {}
        }
    }

    /// s2c 0x030 (FUN_1009f990): the actor starts the synthesis animation (effect file by EffectNum; the end by Type).
    pub(super) fn on_synth_effect(&mut self, id: u32, effect: i16, kind: i8, timer: u16) {
        let file = if effect < 100 { (0x1330 + effect as i32) as u32 } else { (effect as i32 - 0x235b) as u32 };
        let end = fourcc([b"ednn", b"edmm", b"edxx"][kind.clamp(0, 2) as usize]);
        log::info!("synth: animation on {id:#x}: file {file}, type {kind}, timer {timer}");
        let anim = SynthAnim { file, end, state: 0, timer: timer as f32, since: Instant::now(), kneel: 0.0 };
        self.synth.anims.insert(id, anim);
    }

    /// The animation's end: res2, and for us c2s 0x059 {para} (0 done, 1 interrupted; LSB ignores it, retail sends
    /// it).
    fn synth_end(&mut self, id: u32, para: u32) {
        self.synth_motion(id, "res2");
        self.synth.anims.remove(&id);
        if id == self.my_id() {
            let mut b = vec![0u8; 12];
            b[0..4].copy_from_slice(&para.to_le_bytes());
            log::info!("synth: c2s 0x059 {para}");
            let _ = self.net.commands.send(NetCommand::Packet { id: 0x059, body: b });
        }
    }

    /// An actor's scheduler motions (res0 / res2), as an action's start plays them; res0's kneel held (returns the
    /// seconds until it is reached).
    fn synth_motion(&mut self, id: u32, name: &str) -> f32 {
        let look = if id == self.my_id() {
            self.me.as_ref().and_then(|m| m.look.clone())
        } else {
            self.actors.get(&id).and_then(|x| x.look.clone())
        };
        let Some(m) = self.model(&look) else { return 0.0 };
        let set = self.battle_set(&look);
        let anim = if id == self.my_id() {
            self.me.as_mut().map(|me| &mut me.anim)
        } else {
            self.actors.get_mut(&id).map(|x| &mut x.anim)
        };
        if let Some(anim) = anim {
            if name == "res0" {
                let (found, wait) = anim.start_held(&m, set.as_deref(), name);
                log::info!("synth: res0 on {id:#x}: motions (name, count) {found:?}, kneel after {wait} ticks");
                return wait / 60.0;
            }
            anim.start_action(&m, set.as_deref(), name);
        }
        0.0
    }

    /// Per frame: the request's time-out and the animations (FUN_1009f4c0): res0, the file's frst (its timer, or our
    /// status leaving synthesis 0x2c, ends it early: stcr), its end, res2.
    pub(super) fn synth_update(&mut self) {
        let now = Instant::now();
        let dt = self.synth.last.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        self.synth.last = Some(now);
        if self.synth.waiting.is_some_and(|t| t.elapsed() > Duration::from_secs(30)) {
            self.synth.waiting = None;
        }
        let ids: Vec<u32> = self.synth.anims.keys().copied().collect();
        for id in ids {
            let Some(mut a) = self.synth.anims.get(&id).copied() else { continue };
            let me = Who::Actor(id);
            let status = if id == self.my_id() {
                self.me.as_ref().map_or(0, |m| m.motion.status)
            } else {
                self.actors.get(&id).map_or(0, |x| x.motion.status)
            };
            let age = a.since.elapsed();
            let next = |a: &mut SynthAnim, s: u8| (a.state, a.since) = (s, Instant::now());
            match a.state {
                0 => {
                    a.kneel = self.synth_motion(id, "res0").min(3.0);
                    next(&mut a, 1);
                }
                1 if age.as_secs_f32() >= a.kneel => {
                    self.effects.on_event_scheduler(a.file, fourcc(b"frst"), me, me);
                    next(&mut a, 2);
                }
                2 => {
                    let running = self.effects.event_scheduler_running(a.file, fourcc(b"frst"), me, me);
                    if a.timer > 0.0 {
                        a.timer -= dt * 60.0;
                    }
                    let early = status != 0x2c && age > Duration::from_millis(500);
                    if early {
                        self.effects.stop_event_scheduler(a.file, fourcc(b"frst"), me, me);
                        self.effects.on_event_scheduler(a.file, fourcc(b"stcr"), me, me);
                        self.synth_end(id, 1);
                        continue;
                    }
                    if !running || a.timer < 0.0 || age > Duration::from_secs(30) {
                        self.effects.stop_event_scheduler(a.file, fourcc(b"frst"), me, me);
                        self.effects.on_event_scheduler(a.file, a.end, me, me);
                        next(&mut a, 3);
                    }
                }
                3 => {
                    let running = self.effects.event_scheduler_running(a.file, a.end, me, me);
                    if !running || age > Duration::from_secs(10) {
                        self.synth_end(id, 0);
                        continue;
                    }
                }
                _ => {}
            }
            self.synth.anims.insert(id, a);
        }
    }
}
