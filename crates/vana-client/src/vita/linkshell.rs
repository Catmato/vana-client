//! The main menu's Linkshell row (client/linkshell.rs, MODLOG "Linkshell menu"): the linkshell items in the
//! inventory, Mog Satchel, Sack and Case (record type 6, not on bazaar), the worn ones green with their number. A worn
//! shell: Unequip (c2s 0x0C4 ActiveFlg 0), Create Linkpearl (holder / pearlsack, c2s 0x0C3), the linkshell message
//! (c2s 0x0E1, s2c 0x0CC prints it). One not worn: Equip as Linkshell 1 / 2 (0x0C4; asked first over a worn one), Drop
//! (asked first; a holder twice). s2c 0x0E0 says which slot each linkshell is; the message is asked for once at login
//! and after our equip (client/linkshell.rs on_equip). Not done: the member list (the search server's), naming a new
//! linkshell (its name and colour editor), setting the message.

use super::*;

/// The 15 name bytes an equip sends (FUN_101e5d60): "dummy" and what follows it at 0x1037f448.
const DUMMY: [u8; 15] = [b'd', b'u', b'm', b'm', b'y', 0, 0, 0, 0x0b, 0, 0, 0, 0xc0, 0x14, 0xa8];

/// The bags linkshell items are listed from (FUN_101e3b40).
const BAGS: [u8; 4] = [0, 5, 6, 7];

/// One listed shell: bag, slot, item, extdata Flag @8 (0 new, 1 holder, 2 pearlsack, 3 pearl, 4 broken), its
/// linkshell's name, worn as linkshell 1 / 2 (0 not), open (not greyed).
pub(super) struct LsRow {
    pub bag: u8,
    pub slot: u8,
    pub item: u16,
    pub state: u8,
    pub name: String,
    pub num: u8,
    pub ok: bool,
}

#[derive(Default)]
pub(super) struct LsState {
    /// s2c 0x0E0: linkshell n's (slot, bag), 0 none.
    pub worn: [(u8, u8); 3],
    /// Per linkshell: the message asked for (0 fresh, 1 after our equip, 2 asked) and why the reply prints (0 asked
    /// by us, 1 / 2 by the client: only a message, not "no message").
    ask: [u8; 3],
    reason: [u8; 3],
    /// Asked by us (reason 0) and not answered yet: since when. LSB sends no 0x0CC for a shell without a message
    /// (its PushLinkshellMessage has a TODO for it), so after ASK_WAIT we print retail's "no message" line.
    waiting: [Option<Instant>; 3],
}

/// How long a message we asked for may take before we call it "none".
const ASK_WAIT: Duration = Duration::from_secs(3);

impl World {
    fn ls_ext(&self, bag: u8, slot: u8) -> [u8; 24] {
        self.inv.get(&(bag, slot)).and_then(|s| s.2).unwrap_or([0; 24])
    }

    fn ls_group(e: &[u8; 24]) -> u32 {
        u32::from_le_bytes([e[0], e[1], e[2], e[3]])
    }

    /// FUN_100e9730: linkshell n's (slot, bag, extdata) while its item is still there.
    fn ls_equipped(&self, n: usize) -> Option<(u8, u8, [u8; 24])> {
        let &(slot, bag) = self.ls.worn.get(n)?;
        (slot != 0 && self.inv.get(&(bag, slot)).is_some_and(|s| s.0 != 0)).then(|| (slot, bag, self.ls_ext(bag, slot)))
    }

    /// The Items list's green for a worn linkshell item (FUN_100e9730 for n = 1 / 2).
    pub(super) fn ls_worn_at(&self, bag: u8, slot: u8) -> bool {
        (1..=2).any(|n| self.ls.worn[n] == (slot, bag) && slot != 0)
    }

    /// FUN_101e3b40: the listed shells.
    pub(super) fn ls_rows(&self) -> Vec<LsRow> {
        let worn = [self.ls_equipped(1), self.ls_equipped(2)];
        let mut out = Vec::new();
        for bag in BAGS {
            let slots: Vec<(u8, u16)> = if bag == 0 {
                self.inv_listed().into_iter().map(|(i, id, _)| (i, id)).collect()
            } else {
                self.inv.range((bag, 1u8)..=(bag, 255)).filter(|(_, s)| s.0 != 0).map(|(&(_, i), s)| (i, s.0)).collect()
            };
            for (slot, id) in slots {
                let locked = self.inv_locks.get(&(bag, slot)) == Some(&0x19);
                if locked || self.item_rec(id).is_none_or(|r| r.item_type != 6) {
                    continue;
                }
                let e = self.ls_ext(bag, slot);
                let num = worn
                    .iter()
                    .position(|x| x.is_some_and(|(s, b, _)| (s, b) == (slot, bag)))
                    .map_or(0, |k| k as u8 + 1);
                // FUN_101e3a20: another item of its group worn makes it grey.
                let g = Self::ls_group(&e);
                let elsewhere =
                    worn.iter().flatten().any(|&(s, b, we)| (s, b) != (slot, bag) && Self::ls_group(&we) == g);
                // A new shell (flag 0, not yet named) is open only without a linkshell 1.
                let (state, name, mut ok) = match e[8] {
                    0 => (0, String::new(), worn[0].is_none()),
                    f @ 1..=3 => (f, crate::client::wire::ls_name(&e[9..24]), true),
                    _ => (4, "Broken".to_string(), true),
                };
                ok &= num != 0 || !elsewhere;
                out.push(LsRow { bag, slot, item: id, state, name, num, ok });
            }
        }
        out
    }

    pub(super) fn ls_page_rows(&self, page: Page) -> Vec<(String, Item)> {
        match page {
            Page::Linkshell => {
                let mut v: Vec<(String, Item)> = self
                    .ls_rows()
                    .into_iter()
                    .map(|r| {
                        let worn = if r.num != 0 { format!("  [{}]", r.num) } else { String::new() };
                        let ls = if r.name.is_empty() { String::new() } else { format!("\t{}", r.name) };
                        let label = format!("{}{worn}{ls}", self.item_name(r.item));
                        (label, if r.ok { Item::LsRow(r.bag, r.slot) } else { Item::LsNo(r.bag, r.slot) })
                    })
                    .collect();
                if v.is_empty() {
                    v.push(("(no linkshell items)".into(), Item::Line));
                }
                v
            }
            Page::LinkshellSub(bag, slot) => {
                let Some(r) = self.ls_rows().into_iter().find(|r| (r.bag, r.slot) == (bag, slot)) else {
                    return vec![("(gone)".into(), Item::Line)];
                };
                let mut v = Vec::new();
                if r.num != 0 {
                    v.push(("Linkshell message".into(), Item::LsMessage(r.num)));
                    v.push(("Unequip".into(), Item::LsSet(0, bag, slot)));
                    if matches!(r.state, 1 | 2) {
                        let item = if self.synth_free_slot() {
                            Item::LsPearl(r.num)
                        } else {
                            Item::LsWhy("Your inventory is full.")
                        };
                        v.push(("Create Linkpearl".into(), item));
                    }
                    v.push(("Members".into(), Item::NotYet("The member list")));
                    return v;
                }
                match r.state {
                    0 => v.push(("Name the linkshell".into(), Item::NotYet("Naming a new linkshell"))),
                    4 => {}
                    _ => {
                        v.push(("Equip as Linkshell 1".into(), Item::LsSet(1, bag, slot)));
                        v.push(("Equip as Linkshell 2".into(), Item::LsSet(2, bag, slot)));
                    }
                }
                v.push(("Drop".into(), Item::Page(Page::LinkshellDrop(bag, slot, if r.state == 1 { 1 } else { 0 }))));
                v
            }
            Page::LinkshellSwitch(..) => vec![("Yes".into(), Item::LsSwitchYes), ("No".into(), Item::LsCancel)],
            Page::LinkshellDrop(..) => vec![("No".into(), Item::LsCancel), ("Yes".into(), Item::LsDropYes)],
            _ => Vec::new(),
        }
    }

    /// The pages' titles: a switch over a worn linkshell (group 9 0x07), a drop (9 0x08; a holder 0x157 then 0x158),
    /// a shell's own page its item name.
    pub(super) fn ls_title(&self, page: Page) -> Option<String> {
        let id = match page {
            Page::LinkshellSwitch(..) => 0x07,
            Page::LinkshellDrop(_, _, 0) => 0x08,
            Page::LinkshellDrop(_, _, 1) => 0x157,
            Page::LinkshellDrop(..) => 0x158,
            Page::LinkshellSub(bag, slot) => {
                return self.inv.get(&(bag, slot)).map(|s| self.item_name(s.0));
            }
            _ => return None,
        };
        self.battle.as_ref().and_then(|b| b.group9(id))
    }

    /// FUN_100e95e0: c2s 0x0C4 {colour 0xf000, ItemIndex, Category, ActiveFlg, name (15), LinkshellId}; an equip has
    /// the message asked for when 0x0E0 confirms it.
    fn ls_send_active(&mut self, n: u8, bag: u8, slot: u8, active: bool) {
        let mut b = vec![0u8; 0x18];
        b[0..2].copy_from_slice(&0xf000u16.to_le_bytes());
        (b[2], b[3], b[4]) = (slot, bag, active as u8);
        b[8..23].copy_from_slice(&DUMMY);
        b[0x17] = n;
        log::info!("linkshell: c2s 0x0C4 {} linkshell {n} ({bag}/{slot})", if active { "equip" } else { "unequip" });
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x0C4, body: b });
        if active {
            self.ls.ask[n as usize] = 1;
        }
    }

    /// FUN_100eaab0: c2s 0x0E1 {@1 bits 6..7 = n - 1, @2 bag, @3 slot}, keeping why it was asked.
    fn ls_ask_message(&mut self, n: u8, bag: u8, slot: u8, reason: u8) {
        self.ls.reason[n as usize] = reason;
        self.ls.waiting[n as usize] = (reason == 0).then(Instant::now);
        let mut b = vec![0u8; 0x8c];
        b[1] = 0x3f ^ n.wrapping_mul(0x40).wrapping_sub(1);
        (b[2], b[3]) = (bag, slot);
        log::info!("linkshell: c2s 0x0E1 ask linkshell {n}'s message ({bag}/{slot}, reason {reason})");
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x0E1, body: b });
    }

    /// s2c 0x0E0 (LAB_100ea780): linkshell n's slot; the message asked for at login and after our equip.
    pub(super) fn on_ls_equip(&mut self, n: u8, index: u8, bag: u8) {
        log::info!("linkshell: 0x0E0 linkshell {n} = {bag}/{index}");
        let Some(w) = self.ls.worn.get_mut(n as usize) else { return };
        *w = (index, bag);
        let state = self.ls.ask[n as usize];
        if index != 0 && state < 2 {
            self.ls_ask_message(n, bag, index, state + 1);
        }
        self.ls.ask[n as usize] = 2;
    }

    fn ls_line(&mut self, line: &str, n: u8) {
        let mode = match n {
            2 => 0xd9,
            3 => 0xda,
            _ => 0xcd,
        };
        let Some(c) = self.battle.as_ref().map(|b| b.colour_in(mode, &self.cfg)) else { return };
        self.print(line, c);
    }

    /// LAB_10080390: "[n]< LS: poster >" and the text with its Earth date; no text "No linkshell message exists."
    /// (group 7 0x9d); n 7 stands for an error (group 7 0x9c).
    fn ls_message_line(&mut self, n: u8, time: u32, ls: &str, poster: &str, text: Option<&str>) {
        use crate::dat::msgfmt;
        if n == 7 {
            return self.refuse(0x9c);
        }
        let Some(text) = text else { return self.refuse(0x9d) };
        let Some(bt) = self.battle.as_ref() else { return };
        let head = printf(&bt.group10(0x34).unwrap_or_default(), &[ls.to_string(), poster.to_string()]);
        let g = |id: u16| bt.group10_raw(id as usize);
        let (date_key, h12) = ((self.cfg.get(0x95) & 3) as usize, self.cfg.get(0x96) & 1 != 0);
        let date = dat::font::decode_sjis(&msgfmt::earth_datetime(&g, time as i64, 1, date_key, h12));
        self.ls_line(&format!("[{n}]{head}"), n);
        self.ls_line(&format!("{} ({date})", text.trim()), n);
    }

    /// s2c 0x0CC (LAB_100ea810): @4 stat / posted, @5 the slot's linkshell (bits 6..7 = n - 1), @8 text, @0x88 time,
    /// @0x8c poster, @0x9c opType, @0xa0 the LS name. A load (2) prints by the reason it was asked; a post (1) only a
    /// message. The edit-level replies are not printed (setting them is not done).
    pub(super) fn on_ls_message(&mut self, p: &[u8]) {
        let at = |o: usize| p.get(o).copied().unwrap_or(0);
        let n = ((at(5) >> 6) + 1).min(2);
        let (stat, posted) = (at(4) & 0xf, at(4) & 0x40 != 0);
        let str_at = |o: usize, len: usize| {
            let b = p.get(o..(o + len).min(p.len())).unwrap_or_default();
            dat::font::decode_sjis(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
        };
        let (text, poster) = (str_at(8, 128), str_at(0x8c, 16));
        let time = u32::from_le_bytes([at(0x88), at(0x89), at(0x8a), at(0x8b)]);
        let ls = crate::client::wire::ls_name(p.get(0xa0..).unwrap_or_default());
        let reason = self.ls.reason[n as usize];
        self.ls.waiting[n as usize] = None;
        let op = u16::from_le_bytes([at(0x9c), at(0x9d)]);
        log::info!("linkshell: 0x0CC op {op} stat {stat} linkshell {n} ({} bytes of text)", text.len());
        match op {
            1 => match stat {
                0 if !posted => {}
                0 | 5 if !text.is_empty() => self.ls_message_line(n, time, &ls, &poster, Some(&text)),
                0 | 5 => {}
                3 => self.refuse(0x9e),
                _ => self.ls_message_line(7, 0, "", "", None),
            },
            2 => {
                let shown = match stat {
                    0 if posted => Some(text.clone()),
                    0 => return,
                    5 => None,
                    _ => return self.ls_message_line(7, 0, "", "", None),
                };
                let shown = shown.filter(|t| !t.is_empty());
                match (reason, shown) {
                    (0, s) => self.ls_message_line(n, time, &ls, &poster, s.as_deref()),
                    (1 | 2, Some(s)) => self.ls_message_line(n, time, &ls, &poster, Some(&s)),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Each frame: a message we asked for that never came is "No linkshell message exists." (group 7 0x9d).
    pub(super) fn ls_update(&mut self) {
        for n in 1..3 {
            if self.ls.waiting[n].is_some_and(|t| t.elapsed() >= ASK_WAIT) {
                self.ls.waiting[n] = None;
                self.refuse(0x9d);
            }
        }
    }

    pub(super) fn ls_pick(&mut self, item: Item) {
        let page = self.menu.as_ref().map(|m| m.page);
        let open = |w: &mut World, p: Page| {
            if let Some(m) = &mut w.menu {
                m.open(p);
            }
        };
        let back_to_list = |w: &mut World| {
            if let Some(m) = &mut w.menu {
                while m.page != Page::Linkshell && m.back() {}
            }
        };
        match item {
            Item::LsRow(bag, slot) => open(self, Page::LinkshellSub(bag, slot)),
            Item::LsNo(..) => self.refused = true,
            Item::LsWhy(why) => {
                self.print(why, [0xff, 0x90, 0x90, 0xff]);
                self.refused = true;
            }
            Item::LsMessage(n) => {
                if let Some((slot, bag, _)) = self.ls_equipped(n as usize) {
                    self.ls_ask_message(n, bag, slot, 0);
                }
                back_to_list(self);
            }
            Item::LsSet(0, bag, slot) => {
                let n = self.ls_rows().iter().find(|r| (r.bag, r.slot) == (bag, slot)).map_or(0, |r| r.num);
                if n != 0 {
                    self.ls_send_active(n, bag, slot, false);
                }
                back_to_list(self);
            }
            Item::LsSet(n, bag, slot) => {
                // FUN_101e5d60: over a worn linkshell n, asked first.
                if self.ls_equipped(n as usize).is_some() {
                    open(self, Page::LinkshellSwitch(n, bag, slot));
                    return;
                }
                self.ls_send_active(n, bag, slot, true);
                back_to_list(self);
            }
            Item::LsSwitchYes => {
                if let Some(Page::LinkshellSwitch(n, bag, slot)) = page {
                    self.ls_send_active(n, bag, slot, true);
                }
                back_to_list(self);
            }
            // FUN_101e5c10: c2s 0x0C3 {State 0, LinkshellId n}.
            Item::LsPearl(n) => {
                log::info!("linkshell: c2s 0x0C3 create a pearl of linkshell {n}");
                let _ = self.net.commands.send(NetCommand::Packet { id: 0x0C3, body: vec![0, n] });
                back_to_list(self);
            }
            Item::LsDropYes => {
                let Some(Page::LinkshellDrop(bag, slot, stage)) = page else { return };
                if stage == 1 {
                    if let Some(m) = &mut self.menu {
                        (m.page, m.cursor) = (Page::LinkshellDrop(bag, slot, 2), 1);
                    }
                    return;
                }
                // FUN_100eb6c0(bag, slot, 1): c2s 0x028 {count 1, bag, slot}.
                let mut b = vec![0u8; 8];
                b[0..4].copy_from_slice(&1u32.to_le_bytes());
                (b[4], b[5]) = (bag, slot);
                log::info!("linkshell: c2s 0x028 drop {bag}/{slot}");
                let _ = self.net.commands.send(NetCommand::Packet { id: 0x028, body: b });
                back_to_list(self);
            }
            Item::LsCancel => back_to_list(self),
            _ => self.refused = true,
        }
    }
}
