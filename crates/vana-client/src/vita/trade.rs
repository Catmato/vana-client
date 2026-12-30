//! Player trade on the Vita (user, 2026-12-28): client/trade.rs's P2p rules (FUN_10151040 and its packets) with
//! list pages instead of "menu    trade" / "menu    gift". c2s 0x032 asks, the other side accepts by choosing Trade
//! (c2s 0x033 Start), s2c 0x022 Start opens Page::Trade (our eight slots, gil, OK, Cancel; their offer in a panel
//! beside it); offers go as c2s 0x034 and come back as s2c 0x025 (ours) / 0x023 (theirs); both OKs (0x033 Make) end it
//! with 0x022 End. While a trade is open the page stays up (retail's window is modal); CIRCLE moves to Cancel. An
//! NPC target gets the hand-over window instead (the same page; items and gil go in one c2s 0x036).

use super::*;

/// FUN_10152490: 6.0 between the two actors.
const REACH: f32 = 6.0;
const GIL: u16 = 0xffff;

/// DAT_10578484's player trade (client/trade.rs P2p): our state (0 idle, 1 asked or asked by someone, 3 trading, 4
/// our OK), the partner's OK, the partner and the pending requester, the times, the last 0x023's TradeCounter, our
/// list (0x025: count, item, inventory slot; entry 0 gil) and theirs (0x023: count, item).
#[derive(Default)]
pub(super) struct Trade {
    state: u8,
    partner_ok: bool,
    partner: Option<(u32, u16)>,
    incoming: Option<(u32, u16)>,
    asked_at: Option<Instant>,
    cancelled_at: Option<Instant>,
    counter: u16,
    mine: [(u32, u16, u8); 9],
    theirs: [(u32, u16); 9],
    /// Their slots' extdata (0x023 attr; all zero = none), for the description.
    theirs_ext: [[u8; 24]; 9],
    /// The cursor is in the partner's window (LEFT / RIGHT), on row k (0..8 their slots 1..8, 8 gil).
    pub(super) theirs_at: Option<usize>,
    /// The trade window is open (s2c 0x022 Start came).
    open: bool,
    /// An NPC hand-over (client/trade.rs Handover): the NPC (id, index). `mine` then holds our picks locally
    /// (nothing goes out until OK sends c2s 0x036).
    pub(super) npc: Option<(u32, u16)>,
    /// The count asked on Page::TradeCount.
    pub(super) count: u32,
}

impl Trade {
    fn reset(&mut self) {
        let (incoming, cancelled_at) = (self.incoming, self.cancelled_at);
        *self = Trade { incoming, cancelled_at, ..Default::default() };
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }
}

/// An offered slot: count, item, inventory slot (not empty, not the gil).
fn offered(e: &(u32, u16, u8)) -> bool {
    e.2 != 0 && e.0 > 0 && e.1 != 0 && e.1 != GIL
}

impl World {
    fn trade_packet(&self, id: u16, body: Vec<u8>) {
        let _ = self.net.commands.send(NetCommand::Packet { id, body });
    }

    /// c2s 0x033: Kind (0 Start, 1 Cancel, 2 Make, 3 MakeCancell), the last TradeCounter.
    fn trade_respond(&self, kind: u32) {
        let mut b = vec![0u8; 8];
        b[0..4].copy_from_slice(&kind.to_le_bytes());
        b[4..6].copy_from_slice(&self.trade.counter.to_le_bytes());
        log::info!("trade: c2s 0x033 kind {kind}");
        self.trade_packet(0x033, b);
    }

    /// c2s 0x034: ItemNum (0 clears), ItemNo, inventory slot, trade slot (0 = gil); after our OK a MakeCancell first.
    fn trade_offer(&mut self, n: u32, item: u16, inv: u8, slot: u8) {
        if self.trade.state != 3 {
            self.trade_respond(3);
            self.trade.state = 3;
        }
        let mut b = vec![0u8; 8];
        b[0..4].copy_from_slice(&n.to_le_bytes());
        b[4..6].copy_from_slice(&item.to_le_bytes());
        b[6] = inv;
        b[7] = slot;
        log::info!("trade: offer {n} of item {item} (inventory {inv}) in slot {slot}");
        self.trade_packet(0x034, b);
    }

    /// A 7031 line with an actor's name (s2c 0x009's way).
    fn trade_line(&mut self, id: u16, actor: u32) {
        let ctx = Ctx { actor: if actor != 0 { self.who(actor) } else { None }, ..self.ctx() };
        self.print_system(id, &ctx);
    }

    fn trade_in_reach(&self, id: u32) -> bool {
        let (Some(me), Some(a)) = (self.me.as_ref(), self.actors.get(&id)) else { return false };
        a.drawn.distance_squared(me.pos) <= REACH * REACH
    }

    pub(super) fn trade_name(&self, id: u32) -> String {
        self.actors.get(&id).map(|a| a.name.clone()).unwrap_or_default()
    }

    /// The main menu's Trade (FUN_1013fe70 / FUN_1013fd30): a pending request wins (Start, if the requester is
    /// still in reach); else the target: a monster refuses (7031 0x1c), none 0x1d, an NPC in reach gets the hand-over
    /// window (out of reach 7031 9), a player is asked (FUN_10151e40).
    pub(super) fn trade_start(&mut self) {
        if let Some((id, _)) = self.trade.incoming {
            if self.trade_in_reach(id) {
                self.trade_respond(0);
            } else {
                self.trade.incoming = None;
                self.trade_line(9, 0);
            }
            self.menu = None;
            return;
        }
        let me = self.my_id();
        let Some((t, index, mob)) =
            self.target.filter(|&t| t != me).and_then(|t| self.actors.get(&t).map(|a| (t, a.index, a.mob)))
        else {
            self.trade_line(0x1d, 0);
            return;
        };
        if mob {
            self.trade_line(0x1c, 0);
            return;
        }
        if t >= 0x0100_0000 {
            // FUN_1013fd30's NPC side: out of reach 7031 9, else the hand-over window.
            if !self.trade_in_reach(t) {
                self.trade_line(9, 0);
                return;
            }
            if self.event.is_some() {
                self.refused = true;
                return;
            }
            self.trade.reset();
            self.trade.npc = Some((t, index));
            self.menu = Some(Menu::new(Page::Trade));
            return;
        }
        self.menu = None;
        self.trade_request(t, index);
    }

    /// FUN_10151e40 on a player: someone already asked gets a cancel (within 60 s and in reach); out of reach 7031 9;
    /// within 3 s of a cancel nothing; else c2s 0x032 and group 10 0x14 "You offer to trade with %s.".
    fn trade_request(&mut self, t: u32, index: u16) {
        let now = Instant::now();
        let since = |at: Option<Instant>, s: u64| at.is_none_or(|a| now.duration_since(a) > Duration::from_secs(s));
        if let Some((p, _)) = self.trade.partner {
            // The desktop asks first (group 0xc 0x2d); the Vita cancels the request at once.
            if self.trade_in_reach(p) && since(self.trade.asked_at, 1) && since(self.trade.cancelled_at, 5) {
                self.trade_cancel_request();
                self.print("Trade request cancelled.", [0x80, 0x80, 0x80, 0x80]);
            }
            return;
        }
        if !self.trade_in_reach(t) {
            self.trade_line(9, 0);
            return;
        }
        if !since(self.trade.cancelled_at, 3) {
            return;
        }
        let mut b = vec![0u8; 8];
        b[0..4].copy_from_slice(&t.to_le_bytes());
        b[4..6].copy_from_slice(&index.to_le_bytes());
        log::info!("trade: c2s 0x032 to {t:#x}");
        self.trade_packet(0x032, b);
        (self.trade.partner, self.trade.asked_at, self.trade.state) = (Some((t, index)), Some(now), 1);
        let name = self.trade_name(t);
        let line = self.battle.as_ref().and_then(|bt| Some((bt.group10(0x14)?, bt.colour_in(0x79, &self.cfg))));
        if let Some((f, colour)) = line {
            self.print(&f.replacen("%s", &name, 1), colour);
        }
    }

    /// c2s 0x033 Cancel, no partner (FUN_10151340).
    fn trade_cancel_request(&mut self) {
        self.trade_respond(1);
        self.trade.reset();
        self.trade.cancelled_at = Some(Instant::now());
    }

    /// s2c 0x021 (FUN_10152150): only while idle or asked; 7031 0x18 "{name} wishes to trade with you.". The player
    /// accepts by choosing Trade.
    pub(super) fn on_trade_request(&mut self, id: u32, index: u16) {
        log::info!("trade: s2c 0x021 from {id:#x}");
        if !matches!(self.trade.state, 0 | 1) {
            return;
        }
        (self.trade.incoming, self.trade.state) = (Some((id, index)), 1);
        self.trade_line(0x18, id);
    }

    /// s2c 0x022 (FUN_101521c0 / FUN_10152240): 0 Start opens the window (unless out of reach or in an event:
    /// then Cancel); 1 Cancell and the errors 4 / 5 / 7 / 8 print 7031 0x1a and close; 2 the partner's OK; 6 closes
    /// quietly; 9 End "Trade complete.".
    pub(super) fn on_trade_response(&mut self, id: u32, kind: u32, index: u16) {
        log::info!("trade: s2c 0x022 kind {kind} from {id:#x}");
        let partner = self.trade.partner.map(|p| p.0);
        let incoming = self.trade.incoming.map(|p| p.0);
        let trading = self.trade.open;
        match kind {
            0 => {
                if incoming == Some(id) {
                    (self.trade.partner, self.trade.incoming) = (Some((id, index)), None);
                }
                if self.trade.partner.map(|p| p.0) != Some(id) {
                    return;
                }
                if !self.trade_in_reach(id) || self.event.is_some() {
                    self.trade_respond(1);
                    self.trade.reset();
                    return;
                }
                self.trade.open = true;
                (self.trade.state, self.trade.partner_ok, self.trade.mine, self.trade.theirs) =
                    (3, false, Default::default(), Default::default());
                (self.trade.theirs_ext, self.trade.theirs_at) = (Default::default(), None);
                self.menu = Some(Menu::new(Page::Trade));
            }
            2 => self.trade.partner_ok = true,
            9 => {
                self.trade_line(0x1e, id);
                self.trade_close();
            }
            6 if trading => self.trade_close(),
            1 | 4 | 5 | 7 | 8 => {
                if Some(id) == partner || Some(id) == incoming {
                    self.trade_line(0x1a, id);
                }
                if Some(id) == incoming {
                    self.trade.incoming = None;
                }
                if !trading && kind == 7 {
                    (self.trade.partner, self.trade.state) = (None, 0);
                } else if Some(id) == partner || trading {
                    self.trade_close();
                }
            }
            _ => {}
        }
    }

    fn trade_close(&mut self) {
        self.trade.reset();
        if self.money.as_ref().is_some_and(|m| m.ask == moneyctr::Ask::TradeGil) {
            self.money = None;
        }
        if self.menu.as_ref().is_some_and(|m| m.page.is_trade()) {
            self.menu = None;
        }
    }

    /// s2c 0x023: their slot; any change voids both OKs.
    pub(super) fn on_trade_theirs(&mut self, n: u32, counter: u16, item: u16, slot: u8, attr: [u8; 24]) {
        self.trade.counter = counter;
        if let Some(e) = self.trade.theirs.get_mut(slot as usize) {
            *e = (n, item);
            self.trade.theirs_ext[slot as usize] = attr;
        }
        if self.trade.open {
            (self.trade.state, self.trade.partner_ok) = (3, false);
        }
    }

    /// s2c 0x025: our slot as the server took it. Any change voids both OKs (LSB player_trade.cpp setSlot clears
    /// both sides' Make; the partner hears it by 0x023, we only by this), so the partner's OK goes too.
    pub(super) fn on_trade_mine(&mut self, n: u32, item: u16, slot: u8, inv: u8) {
        if let Some(e) = self.trade.mine.get_mut(slot as usize) {
            *e = (n, item, inv);
        }
        if self.trade.open {
            (self.trade.state, self.trade.partner_ok) = (3, false);
        }
    }

    /// Per frame (FUN_101518b0): the partner out of reach cancels (7031 9); an event cancels (7031 0x1a). The
    /// trade page comes back if the menu was closed.
    pub(super) fn trade_update(&mut self) {
        // A hand-over ends out of reach (7031 9), in an event, or when its window is closed.
        if let Some((n, _)) = self.trade.npc {
            if !self.trade_in_reach(n) {
                self.trade_line(9, 0);
                self.trade_close();
            } else if self.event.is_some() || !self.menu.as_ref().is_some_and(|m| m.page.is_trade()) {
                self.trade_close();
            }
            return;
        }
        let Some((p, _)) = self.trade.partner.filter(|_| self.trade.open) else { return };
        if !self.trade_in_reach(p) {
            self.trade_line(9, 0);
            self.trade_respond(1);
            self.trade_close();
        } else if self.event.is_some() {
            self.trade_line(0x1a, p);
            self.trade_respond(1);
            self.trade_close();
        } else if !self.menu.as_ref().is_some_and(|m| m.page.is_trade()) {
            self.menu = Some(Menu::new(Page::Trade));
        }
    }

    /// The trade pages' rows: Trade (our slots, gil, OK / Cancel), TradePick (the inventory: Ex and worn items
    /// grey, offered ones marked), TradeCount (the count).
    pub(super) fn trade_rows(&self, page: Page) -> Vec<(String, Item)> {
        let locked = self.trade.state == 4;
        match page {
            Page::Trade => {
                let mut v: Vec<(String, Item)> = (1..=8u8)
                    .map(|k| {
                        let e = self.trade.mine[k as usize];
                        let label = if offered(&e) {
                            format!(
                                "{k}. {}{}",
                                self.item_name(e.1),
                                if e.0 > 1 { format!(" x{}", e.0) } else { String::new() }
                            )
                        } else {
                            format!("{k}. -")
                        };
                        (label, Item::TradeSlot(k))
                    })
                    .collect();
                let gil = if self.trade.mine[0].1 == GIL { self.trade.mine[0].0 } else { 0 };
                v.push((format!("Gil: {gil}"), Item::TradeGil));
                let ok = if locked {
                    format!("OK (waiting for {})", self.trade.partner.map(|p| self.trade_name(p.0)).unwrap_or_default())
                } else {
                    "OK".into()
                };
                v.push((ok, Item::TradeOk));
                v.push(("Cancel".into(), Item::TradeCancel));
                v
            }
            Page::TradePick(slot) => {
                let mut v = Vec::new();
                for (i, id, count) in self.inv_listed() {
                    if id == 0 {
                        continue;
                    }
                    // A hand-over takes Ex items (quests); linkshell items (0x201..0x203) never (FUN_10139750).
                    let ex = match self.trade.npc {
                        Some(_) => (0x201..=0x203).contains(&id),
                        None => self.item_rec(id).is_some_and(|r| r.flags & 0x4000 != 0),
                    };
                    let worn = self.equip.contains(&Some((0, i)));
                    let on = self.trade.mine.iter().any(|e| offered(e) && e.2 == i);
                    let label = format!(
                        "{}{}{}",
                        self.item_name(id),
                        if count > 1 { format!(" x{count}") } else { String::new() },
                        if worn {
                            "  (worn)"
                        } else if ex && self.trade.npc.is_some() {
                            "  (linkshell)"
                        } else if ex {
                            "  (Ex)"
                        } else if on {
                            "  (offered)"
                        } else {
                            ""
                        }
                    );
                    v.push((label, if ex || worn { Item::TradeNo } else { Item::TradePut(slot, i) }));
                }
                if v.is_empty() {
                    v.push(("(nothing to trade)".into(), Item::Line));
                }
                v
            }
            Page::TradeCount(_, inv) => {
                let max = self.inv.get(&(0, inv)).map_or(1, |s| s.1.max(1));
                vec![(
                    format!(
                        "{}\t{} / {max}",
                        self.item_name(self.inv.get(&(0, inv)).map_or(0, |s| s.0)),
                        self.trade.count
                    ),
                    Item::TradeCountOk,
                )]
            }
            _ => Vec::new(),
        }
    }

    /// The trade pages' picks (World::pick's share).
    pub(super) fn trade_pick(&mut self, item: Item) {
        let locked = self.trade.state == 4;
        let page = self.menu.as_ref().map(|m| m.page);
        match item {
            Item::TradeSlot(k) if !locked => {
                let e = self.trade.mine[k as usize];
                if offered(&e) {
                    self.trade_set(0, e.1, e.2, k);
                } else if let Some(m) = &mut self.menu {
                    m.open(Page::TradePick(k));
                }
            }
            Item::TradeGil if !locked => {
                let current = if self.trade.mine[0].1 == GIL { self.trade.mine[0].0 } else { 0 };
                let gil = self.inv.get(&(0, 0)).map_or(0, |s| s.1);
                self.money =
                    Some(moneyctr::MoneyCtr::new(moneyctr::Ask::TradeGil, "Gil to offer".into(), gil, current));
            }
            Item::TradeOk if self.trade.npc.is_some() => {
                if self.handover_send() {
                    self.trade_close();
                } else {
                    self.refused = true;
                }
            }
            Item::TradeOk if !locked => {
                self.trade_respond(2);
                self.trade.state = 4;
            }
            Item::TradeCancel => {
                if self.trade.npc.is_none() {
                    self.trade_respond(1);
                }
                self.trade_close();
            }
            Item::TradeNo => self.refused = true,
            Item::TradePut(slot, inv) => {
                let Some(&(id, count, _)) = self.inv.get(&(0, inv)) else { return };
                if count > 1 {
                    self.trade.count = 1;
                    if let Some(m) = &mut self.menu {
                        m.open(Page::TradeCount(slot, inv));
                    }
                } else {
                    self.trade_place(slot, inv, id, 1);
                }
            }
            Item::TradeCountOk => {
                if let Some(Page::TradeCount(slot, inv)) = page {
                    let id = self.inv.get(&(0, inv)).map_or(0, |s| s.0);
                    let n = self.trade.count;
                    self.trade_place(slot, inv, id, n);
                }
            }
            _ => self.refused = true,
        }
    }

    /// FUN_101511a0: an inventory slot already offered is taken back; else the slot takes it. Back to the trade page.
    fn trade_place(&mut self, slot: u8, inv: u8, item: u16, n: u32) {
        if let Some(k) = self.trade.mine.iter().position(|e| offered(e) && e.2 == inv) {
            self.trade_set(0, item, inv, k as u8);
        } else {
            self.trade_set(n, item, inv, slot);
        }
        self.menu = Some(Menu::new(Page::Trade));
    }

    /// A slot's change: a player trade offers it (c2s 0x034; the server's 0x025 fills `mine`); a hand-over keeps it.
    fn trade_set(&mut self, n: u32, item: u16, inv: u8, slot: u8) {
        if self.trade.npc.is_some() {
            if let Some(e) = self.trade.mine.get_mut(slot as usize) {
                *e = if n == 0 { Default::default() } else { (n, item, inv) };
            }
        } else {
            self.trade_offer(n, item, inv, slot);
        }
    }

    /// c2s 0x036 (FUN_10139cd0): UniqueNo, counts, inventory slots, ActIndex, the number of entries; gil first
    /// (inventory slot 0). False with nothing picked.
    fn handover_send(&self) -> bool {
        let Some((id, index)) = self.trade.npc else { return false };
        let g = self.trade.mine[0];
        let gil = (g.1 == GIL && g.0 > 0).then_some((g.0, 0u8));
        let entries: Vec<(u32, u8)> =
            gil.into_iter().chain(self.trade.mine[1..].iter().filter(|e| offered(e)).map(|e| (e.0, e.2))).collect();
        if entries.is_empty() {
            return false;
        }
        let mut b = vec![0u8; 0x3c];
        b[0..4].copy_from_slice(&id.to_le_bytes());
        for (k, (n, inv)) in entries.iter().enumerate() {
            b[4 + 4 * k..8 + 4 * k].copy_from_slice(&n.to_le_bytes());
            b[0x2c + k] = *inv;
        }
        b[0x36..0x38].copy_from_slice(&index.to_le_bytes());
        b[0x38] = entries.len() as u8;
        log::info!("trade: c2s 0x036 to {id:#x}: {entries:?}");
        self.trade_packet(0x036, b);
        true
    }

    /// The count page's LEFT / RIGHT (10) and L / R (1), from 1 to the stack.
    pub(super) fn trade_count_step(&mut self, inv: u8, step: i32) {
        let max = self.inv.get(&(0, inv)).map_or(1, |s| s.1.max(1)) as i32;
        self.trade.count = (self.trade.count as i32 + step).clamp(1, max) as u32;
    }

    /// The gil selector's gil (our gil at most; 0 takes it back; None: left as it was).
    pub(super) fn trade_gil_set(&mut self, n: Option<u32>) {
        let Some(n) = n else { return };
        if !(self.trade.open || self.trade.npc.is_some()) || self.trade.state == 4 {
            return;
        }
        let gil = self.inv.get(&(0, 0)).map_or(0, |s| s.1);
        self.trade_set(n.min(gil), GIL, 0, 0);
    }

    /// Page::Trade's buttons while the window focus matters: LEFT / RIGHT switch windows; in theirs UP / DOWN move,
    /// CIRCLE returns to ours on Cancel, CROSS does nothing. True when the press was taken.
    pub(super) fn trade_window_buttons(&mut self, tap: &dyn Fn(u32) -> bool, our_rows: usize) -> bool {
        const THEIR_ROWS: usize = 9;
        if tap(button::LEFT | button::RIGHT) {
            self.trade.theirs_at = match self.trade.theirs_at {
                Some(_) => None,
                None => Some(self.menu.as_ref().map_or(0, |m| m.cursor).min(THEIR_ROWS - 1)),
            };
            return true;
        }
        let Some(k) = self.trade.theirs_at else { return false };
        if tap(button::UP) {
            self.trade.theirs_at = Some((k + THEIR_ROWS - 1) % THEIR_ROWS);
        } else if tap(button::DOWN) {
            self.trade.theirs_at = Some((k + 1) % THEIR_ROWS);
        } else if tap(button::CIRCLE) {
            self.trade.theirs_at = None;
            if let Some(m) = &mut self.menu {
                m.cursor = our_rows.saturating_sub(1);
            }
        }
        // Everything else (CROSS, L / R) is taken too while in their window.
        true
    }

    /// Their offer beside our list (Page::Trade); with the cursor in it, the highlighted item's description below.
    pub(super) fn draw_trade_theirs(&self, hud: &mut Hud) {
        let name = self.trade.partner.map(|p| self.trade_name(p.0)).unwrap_or_default();
        let mut rows: Vec<(String, [u8; 4])> = (1..=8)
            .map(|k| {
                let (n, item) = self.trade.theirs[k];
                let label = if n > 0 && item != 0 && item != GIL {
                    format!("{k}. {}{}", self.item_name(item), if n > 1 { format!(" x{n}") } else { String::new() })
                } else {
                    format!("{k}. -")
                };
                (label, WHITE)
            })
            .collect();
        let gil = if self.trade.theirs[0].1 == GIL { self.trade.theirs[0].0 } else { 0 };
        rows.push((format!("Gil: {gil}"), WHITE));
        rows.push(if self.trade.partner_ok {
            (format!("{name} pressed OK"), [140, 255, 140, 255])
        } else {
            (format!("{name} is choosing"), GREY)
        });
        let x = 24.0 + 340.0 + 8.0;
        draw_list_at(hud, x, 300.0, &format!("{name}'s offer"), &rows, self.trade.theirs_at);
        if let Some(k) = self.trade.theirs_at.filter(|&k| k < 8) {
            let (n, item) = self.trade.theirs[k + 1];
            if n > 0 && item != 0 && item != GIL {
                let ext = self.trade.theirs_ext[k + 1];
                let ext = ext.iter().any(|&b| b != 0).then_some(ext);
                self.draw_item_panel(hud, (0xff, k as u8 + 1), item, ext, None, false, x, 300.0, Some(0));
            }
        }
    }
}
