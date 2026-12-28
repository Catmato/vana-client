//! Guild shops (client/shop.rs, MODLOG "Guild shops"): s2c 0x086 opens the guild's window (Stat 0) or says it is
//! closed (1, with the hours) / on holiday (2, with the weekday); Buy asks for the guild's stock (c2s 0x0AB, s2c 0x083
//! lists), Sell for the items it wants (0x0AD, 0x085); c2s 0x0AA buys, 0x0AC sells a slot, s2c 0x082 / 0x084 answer
//! with the guild's new stock. The Vita's pages: Guild (Buy / Sell), GuildBuy (its stock with price and count),
//! GuildSell (what it buys: price, its stock / ceiling), GuildSellPick (our stacks of that item), GuildCount (how many:
//! LEFT / RIGHT 1, L / R 10). Closing sends nothing. The wanted list's hidden entries (price bit 31) and its "Select
//! from your inventory" row are left out.

use super::*;

/// FUN_10210b70: walking 6.0 from where it opened closes the window.
const GUILD_REACH: f32 = 6.0;

/// FUN_100eb0b0: a list is asked for again only 5 s after the last began.
const LIST_AGAIN: Duration = Duration::from_secs(5);

/// A guild list (DAT_104dfd98 + 0x19de4, 0 buy / 1 sell): {item, the guild's stock, its ceiling, unit price}.
#[derive(Default)]
struct GuildTable {
    items: Vec<(u16, u8, u8, u32)>,
    /// 0 never asked, 3 coming, 1 complete (FUN_100eb1e0: buying / selling waits for 1).
    state: u8,
    stamp: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Guild {
    tables: [GuildTable; 2],
    /// Where the window opened (None: closed).
    origin: Option<(f32, f32)>,
    /// The count page's quantity.
    qty: u32,
}

impl World {
    fn guild_packet(&self, id: u16, body: Vec<u8>) {
        log::info!("guild: c2s {id:#05x} {body:02x?}");
        let _ = self.net.commands.send(NetCommand::Packet { id, body });
    }

    fn guild_line(&mut self, text: Option<String>) {
        let colour = self.battle.as_ref().map(|b| b.colour_in(0x79, &self.cfg));
        if let (Some(t), Some(c)) = (text, colour) {
            self.print(&t, c);
        }
    }

    /// s2c 0x086 (LAB_100eae80 / LAB_101ed810): both lists empty first; Stat 0 opens the window (refused group 7 0x45
    /// over another one); 1 closed: group 10 0x19 with the open hours; 2 holiday: group 10 0x1a with the weekday; both
    /// silent when Time bit 31 is set and no guild window is open; then the window closes.
    pub(super) fn on_guild_open(&mut self, stat: u8, time: u32) {
        for t in self.guild.tables.iter_mut() {
            *t = GuildTable::default();
        }
        let open = self.guild.origin.is_some();
        log::info!("guild: 0x086 stat {stat} time {time:#x}");
        if stat == 0 {
            if self.trade.is_open() || self.trade.npc.is_some() || self.shop.is_some() {
                self.refuse(0x45);
                return;
            }
            let at = self.me.as_ref().map_or((0.0, 0.0), |m| (m.pos.x, m.pos.z));
            (self.guild.origin, self.guild.qty) = (Some(at), 1);
            self.menu = Some(Menu::new(Page::Guild));
            return;
        }
        if !open && time & 0x8000_0000 != 0 {
            return;
        }
        let line = self.battle.as_ref().and_then(|bt| match stat {
            1 => {
                let from = (0..24).find(|h| time & (1 << h) != 0)?;
                let to = (from..24).find(|h| time & (1 << h) == 0).unwrap_or(24);
                Some(bt.group10(0x19)?.replacen("%d", &from.to_string(), 1).replacen("%d", &to.to_string(), 1))
            }
            2 if time & 0x7fff_ffff < 8 => {
                Some(bt.group10(0x1a)?.replacen("%s", &bt.day_name((time & 7) as usize)?, 1))
            }
            _ => None,
        });
        self.guild_line(line);
        if open {
            self.guild_close();
        }
    }

    /// s2c 0x083 / 0x085 (FUN_100eaf00): Stat 0x40 starts the table, entries are added unless already there, 0x80
    /// completes it.
    pub(super) fn on_guild_list(&mut self, sell: bool, stat: u8, entries: &[(u16, u8, u8, u32)]) {
        let t = &mut self.guild.tables[sell as usize];
        if stat & 0x40 != 0 {
            (t.items, t.stamp, t.state) = (Vec::new(), Some(Instant::now()), 3);
        }
        for &e in entries {
            if !t.items.iter().any(|g| g.0 == e.0) {
                t.items.push(e);
            }
        }
        if stat & 0x80 != 0 {
            t.state = 1;
            log::info!("guild: {} list complete ({} entries)", if sell { "sell" } else { "buy" }, t.items.len());
        }
    }

    /// s2c 0x082 / 0x084 (FUN_100eafc0 / FUN_100eb060): the entry's stock takes Count; ItemNo 0 a refusal (group 7
    /// 0xa3 no room / 0x9a gil / 0x9b), Trade 0 none traded (0x81 / 0x82), else 7031 0xa5 / 0xa6 bought, 0xa7 / 0xa8
    /// sold, and a negative Trade (only part of it) group 7 0x83 / 0x84 after.
    pub(super) fn on_guild_result(&mut self, sell: bool, item: u16, count: u8, trade: i8) {
        log::info!("guild: {} result item {item:#x} stock {count} traded {trade}", if sell { "sell" } else { "buy" });
        if let Some(g) = self.guild.tables[sell as usize].items.iter_mut().find(|g| g.0 == item) {
            g.1 = count;
        }
        if item == 0 {
            self.refuse(match (sell, trade as u8) {
                (false, 0xfb) => 0xa3,
                (false, 0xfd) => 0x9a,
                _ => 0x9b,
            });
            return;
        }
        if trade == 0 {
            self.refuse(if sell { 0x82 } else { 0x81 });
            return;
        }
        let n = trade.unsigned_abs() as i32;
        let id = match (sell, n >= 2) {
            (false, true) => 0xa5,
            (false, false) => 0xa6,
            (true, true) => 0xa7,
            (true, false) => 0xa8,
        };
        let ctx = Ctx { work: [item as i32, n, 0, 0, 0], ..self.ctx() };
        self.print_system(id, &ctx);
        if trade < 0 {
            self.refuse(if sell { 0x84 } else { 0x83 });
        }
    }

    fn guild_close(&mut self) {
        log::info!("guild: closed");
        self.guild.origin = None;
        if self.menu.as_ref().is_some_and(|m| m.page.is_guild()) {
            self.menu = None;
        }
    }

    /// Per frame: the window closes 6.0 from where it opened or with its pages closed.
    pub(super) fn guild_update(&mut self) {
        let Some(o) = self.guild.origin else { return };
        let me = self.me.as_ref().map_or((0.0, 0.0), |m| (m.pos.x, m.pos.z));
        let (dx, dz) = (me.0 - o.0, me.1 - o.1);
        let shown = self.menu.as_ref().is_some_and(|m| m.page.is_guild());
        if dx * dx + dz * dz > GUILD_REACH * GUILD_REACH || !shown {
            self.guild_close();
        }
    }

    /// FUN_100eb0b0: c2s 0x0AB (buy) / 0x0AD (sell), no body, unless the last list began within 5 s.
    fn guild_ask(&mut self, sell: bool) {
        let t = &self.guild.tables[sell as usize];
        if t.state == 3 || t.stamp.is_some_and(|s| s.elapsed() < LIST_AGAIN) {
            return;
        }
        self.guild_packet(if sell { 0x0AD } else { 0x0AB }, Vec::new());
    }

    fn gil(&self) -> u32 {
        self.inv.get(&(0, 0)).map_or(0, |s| s.1)
    }

    /// The most of a stock row we can buy (its stock, the stack, the gil) or of a slot we can sell (what it holds,
    /// the room under the guild's ceiling); 255 at most (the packet's byte).
    fn guild_max(&self, sell: bool, key: u8) -> u32 {
        let n = if sell {
            let Some(&(id, held, _)) = self.inv.get(&(0, key)) else { return 0 };
            let room = self.guild.tables[1].items.iter().find(|g| g.0 == id).map_or(0, |g| g.2.saturating_sub(g.1));
            held.min(room as u32)
        } else {
            let Some(&(id, stock, _, price)) = self.guild.tables[0].items.get(key as usize) else { return 0 };
            let stack = self.item_rec(id).map_or(1, |r| r.stack.max(1) as u32);
            let price = price & 0x7fff_ffff;
            let afford = self.gil().checked_div(price).unwrap_or(stack);
            (stock as u32).min(stack).min(afford)
        };
        n.min(255)
    }

    pub(super) fn guild_rows(&self, page: Page) -> Vec<(String, Item)> {
        let waiting = |t: &GuildTable| t.state != 1 && t.items.is_empty();
        match page {
            Page::Guild => vec![("Buy".into(), Item::GuildList(false)), ("Sell".into(), Item::GuildList(true))],
            Page::GuildBuy => {
                let t = &self.guild.tables[0];
                if waiting(t) {
                    return vec![("(asking the guild)".into(), Item::GuildNo)];
                }
                let mut v: Vec<(String, Item)> = t
                    .items
                    .iter()
                    .enumerate()
                    .map(|(k, &(id, stock, _, price))| {
                        let label = format!("{} ({stock})\t{} gil", self.item_name(id), price & 0x7fff_ffff);
                        (
                            label,
                            if self.guild_max(false, k as u8) == 0 {
                                Item::GuildNo
                            } else {
                                Item::GuildRow(false, k as u8)
                            },
                        )
                    })
                    .collect();
                if v.is_empty() {
                    v.push(("(no wares)".into(), Item::GuildNo));
                }
                v
            }
            Page::GuildSell => {
                let t = &self.guild.tables[1];
                if waiting(t) {
                    return vec![("(asking the guild)".into(), Item::GuildNo)];
                }
                // The ids we hold, once (the list runs to ~120 rows).
                let ours: std::collections::HashSet<u16> = self.inv_listed().into_iter().map(|r| r.1).collect();
                let mut v: Vec<(String, Item)> = t
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.3 & 0x8000_0000 == 0)
                    .map(|(k, &(id, stock, max, price))| {
                        let held = ours.contains(&id);
                        let label = format!("{} ({stock}/{max})\t{price} gil", self.item_name(id));
                        (label, if held && stock < max { Item::GuildRow(true, k as u8) } else { Item::GuildNo })
                    })
                    .collect();
                if v.is_empty() {
                    v.push(("(the guild buys nothing now)".into(), Item::GuildNo));
                }
                v
            }
            Page::GuildSellPick(id) => self
                .inv_listed()
                .into_iter()
                .filter(|&(_, i, _)| i == id)
                .map(|(slot, i, n)| {
                    let count = if n > 1 { format!(" x{n}") } else { String::new() };
                    let ok = !self.shop_unsellable(slot, i) && self.guild_max(true, slot) > 0;
                    (format!("{}{count}", self.item_name(i)), if ok { Item::GuildSlot(slot) } else { Item::GuildNo })
                })
                .collect(),
            Page::GuildCount(sell, key) => {
                let id = if sell {
                    self.inv.get(&(0, key)).map_or(0, |s| s.0)
                } else {
                    self.guild.tables[0].items.get(key as usize).map_or(0, |g| g.0)
                };
                let (q, max) = (self.guild.qty, self.guild_max(sell, key));
                let verb = if sell { "Sell" } else { "Buy" };
                vec![(format!("{verb} {} x{q}\t{q} / {max}", self.item_name(id)), Item::GuildCountOk)]
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn guild_pick(&mut self, item: Item) {
        let page = self.menu.as_ref().map(|m| m.page);
        match item {
            Item::GuildList(sell) => {
                self.guild_ask(sell);
                if let Some(m) = &mut self.menu {
                    m.open(if sell { Page::GuildSell } else { Page::GuildBuy });
                }
            }
            Item::GuildRow(false, k) => {
                self.guild.qty = 1;
                if let Some(m) = &mut self.menu {
                    m.open(Page::GuildCount(false, k));
                }
            }
            Item::GuildRow(true, k) => {
                let Some(&(id, ..)) = self.guild.tables[1].items.get(k as usize) else { return };
                if let Some(m) = &mut self.menu {
                    m.open(Page::GuildSellPick(id));
                }
            }
            Item::GuildSlot(slot) => {
                self.guild.qty = 1;
                if let Some(m) = &mut self.menu {
                    m.open(Page::GuildCount(true, slot));
                }
            }
            Item::GuildCountOk => {
                let Some(Page::GuildCount(sell, key)) = page else { return };
                let qty = self.guild.qty.min(self.guild_max(sell, key));
                let id = if sell {
                    self.inv.get(&(0, key)).map_or(0, |s| s.0)
                } else {
                    self.guild.tables[0].items.get(key as usize).map_or(0, |g| g.0)
                };
                // FUN_100eb230 / FUN_100eb270: ItemNo, slot (0 to buy), quantity; only with the list complete.
                if qty == 0 || id == 0 || self.guild.tables[sell as usize].state != 1 {
                    self.refused = true;
                    return;
                }
                let mut b = vec![0u8; 4];
                b[0..2].copy_from_slice(&id.to_le_bytes());
                b[2] = if sell { key } else { 0 };
                b[3] = qty as u8;
                self.guild_packet(if sell { 0x0AC } else { 0x0AA }, b);
                if let Some(m) = &mut self.menu {
                    m.back();
                    if sell {
                        m.back();
                    }
                }
            }
            _ => self.refused = true,
        }
    }

    /// The count page's title with the total.
    pub(super) fn guild_title(&self, page: Page) -> Option<String> {
        let Page::GuildCount(sell, key) = page else { return None };
        let unit = if sell {
            let id = self.inv.get(&(0, key)).map_or(0, |s| s.0);
            self.guild.tables[1].items.iter().find(|g| g.0 == id).map_or(0, |g| g.3)
        } else {
            self.guild.tables[0].items.get(key as usize).map_or(0, |g| g.3)
        } & 0x7fff_ffff;
        Some(format!("How many?  ({} gil)", unit as u64 * self.guild.qty as u64))
    }

    /// The count page's LEFT / RIGHT (1) and L / R (10), from 1 to the most allowed.
    pub(super) fn guild_count_step(&mut self, sell: bool, key: u8, step: i32) {
        let max = self.guild_max(sell, key).max(1) as i32;
        self.guild.qty = (self.guild.qty as i32 + step).clamp(1, max) as u32;
    }

    /// The guild's item under the cursor (not ours): its id, for the description panel.
    pub(super) fn guild_hovered_ware(&self, m: &Menu) -> Option<u16> {
        if !matches!(m.page, Page::GuildBuy | Page::GuildSell | Page::GuildCount(false, _)) {
            return None;
        }
        let rows = self.menu_rows();
        let table = |sell: bool, k: u8| self.guild.tables[sell as usize].items.get(k as usize).map(|g| g.0);
        match (m.page, rows.get(m.cursor).map(|r| &r.1)) {
            (Page::GuildCount(false, k), _) => table(false, k),
            (Page::GuildBuy | Page::GuildSell, Some(Item::GuildRow(sell, k))) => table(*sell, *k),
            (Page::GuildBuy, Some(Item::GuildNo)) => self.guild.tables[0].items.get(m.cursor).map(|g| g.0),
            (Page::GuildSell, Some(Item::GuildNo)) => {
                self.guild.tables[1].items.iter().filter(|g| g.3 & 0x8000_0000 == 0).nth(m.cursor).map(|g| g.0)
            }
            _ => None,
        }
    }
}
