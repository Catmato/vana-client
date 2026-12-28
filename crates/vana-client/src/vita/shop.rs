//! NPC shops (client/shop.rs, MODLOG "NPC shops"): s2c 0x03E opens the shop (Buy / Sell), 0x03C fills the stock
//! by ShopIndex; c2s 0x083 buys (s2c 0x03F answers), 0x084 appraises a slot (s2c 0x03D Type 0 its price) and 0x084 +
//! 0x085 sell it (0x03D Type 1). The Vita's pages: Shop (Buy / Sell), ShopBuy (the stock, priced), ShopSell (the
//! inventory, appraised prices shown), ShopCount (how many: LEFT / RIGHT 10, L / R 1; CROSS buys or sells). Closing
//! sends nothing. Guild shops (0x086) are not done.

use super::*;

/// FUN_10210b70: walking 6.0 from where it opened closes the shop.
const SHOP_REACH: f32 = 6.0;

pub(super) struct Shop {
    /// By ShopIndex: (price, item); a price of 0 is not listed.
    stock: Vec<Option<(u32, u16)>>,
    /// ShopListNum (rows listed), a complete list seen, a second complete list (closes the shop).
    count: u16,
    complete: bool,
    again: bool,
    origin: (f32, f32),
    /// Appraised unit prices by item id.
    prices: HashMap<u16, u32>,
    /// The item last sold (0x03D's line names it; the slot may be empty by then).
    sold: u16,
    /// The count page's quantity.
    pub(super) qty: u32,
}

impl World {
    /// s2c 0x03E: the shop opens where we stand (not over a trade).
    pub(super) fn on_shop_open(&mut self, count: u16) {
        if self.trade.is_open() || self.trade.npc.is_some() {
            return;
        }
        let at = self.me.as_ref().map_or((0.0, 0.0), |m| (m.pos.x, m.pos.z));
        self.shop = Some(Shop {
            stock: vec![None; 80],
            count,
            complete: false,
            again: false,
            origin: at,
            prices: HashMap::new(),
            sold: 0,
            qty: 1,
        });
        log::info!("shop: opened ({count} rows)");
        self.menu = Some(Menu::new(Page::Shop));
    }

    /// s2c 0x03C: entries by ShopIndex; Flags bit 0 the last packet; a second complete list closes the shop.
    pub(super) fn on_shop_list(&mut self, last: bool, entries: &[(u32, u16, u8, u16, u16)]) {
        let Some(s) = &mut self.shop else { return };
        for &(price, item, index, _, _) in entries {
            if let Some(e) = s.stock.get_mut(index as usize) {
                *e = (price != 0).then_some((price, item));
            }
        }
        if last {
            s.again |= s.complete;
            s.complete = true;
        }
    }

    /// s2c 0x03F: 7031 0xe6 "You buy N ... from the shop." for 2 or more, else 0xe7.
    pub(super) fn on_shop_buy(&mut self, index: u16, count: u32) {
        let Some(item) = self.shop.as_ref().and_then(|s| s.stock.get(index as usize).copied().flatten()).map(|e| e.1)
        else {
            return;
        };
        let ctx = Ctx { work: [item as i32, count as i32, 0, 0, 0], ..self.ctx() };
        self.print_system(if count >= 2 { 0xe6 } else { 0xe7 }, &ctx);
    }

    /// s2c 0x03D: Type 0 an appraisal (the slot's item takes the price, shown on its row); else a sale (7031 0xe8 /
    /// 0xe9).
    pub(super) fn on_shop_sell(&mut self, price: u32, slot: u8, kind: u8, count: u32) {
        let item = self.inv.get(&(0, slot)).map_or(0, |s| s.0);
        let Some(s) = &mut self.shop else { return };
        if kind == 0 {
            if item != 0 {
                s.prices.insert(item, price);
            }
            return;
        }
        let item = if s.sold != 0 { s.sold } else { item };
        let ctx = Ctx { work: [item as i32, count as i32, 0, 0, 0], ..self.ctx() };
        self.print_system(if count >= 2 { 0xe8 } else { 0xe9 }, &ctx);
    }

    /// Per frame: the shop closes 6.0 from where it opened, on a second complete list, or with its pages closed.
    pub(super) fn shop_update(&mut self) {
        let Some(s) = &self.shop else { return };
        let me = self.me.as_ref().map_or((0.0, 0.0), |m| (m.pos.x, m.pos.z));
        let (dx, dz) = (me.0 - s.origin.0, me.1 - s.origin.1);
        let shown = self.menu.as_ref().is_some_and(|m| m.page.is_shop());
        if s.again || dx * dx + dz * dz > SHOP_REACH * SHOP_REACH || !shown {
            log::info!("shop: closed");
            self.shop = None;
            if shown {
                self.menu = None;
            }
        }
    }

    /// The most of a stock row we can buy (the stack, the gil) and of a slot we can sell (what it holds).
    fn shop_max(&self, sell: bool, idx: u8) -> u32 {
        if sell {
            return self.inv.get(&(0, idx)).map_or(1, |s| s.1.max(1));
        }
        let Some((price, item)) = self.shop.as_ref().and_then(|s| s.stock.get(idx as usize).copied().flatten()) else {
            return 1;
        };
        let stack = self.item_rec(item).map_or(1, |r| r.stack.max(1) as u32);
        let gil = self.inv.get(&(0, 0)).map_or(0, |s| s.1);
        gil.checked_div(price).map_or(stack, |n| stack.min(n)).max(1)
    }

    /// Not sellable (client/shop.rs unsellable): linkshell items, worn, locked (bazaar, trade) or flagged No Sale.
    fn shop_unsellable(&self, slot: u8, id: u16) -> bool {
        let no_sale = self.item_rec(id).is_some_and(|r| r.flags & 0x1000 != 0);
        let locked = self.inv_locks.get(&(0, slot)).is_some_and(|&l| l != 0);
        (0x201..=0x203).contains(&id) || self.equip.contains(&Some((0, slot))) || locked || no_sale
    }

    pub(super) fn shop_rows(&self, page: Page) -> Vec<(String, Item)> {
        let Some(s) = &self.shop else { return Vec::new() };
        let gil = self.inv.get(&(0, 0)).map_or(0, |s| s.1);
        match page {
            Page::Shop => vec![("Buy".into(), Item::Page(Page::ShopBuy)), ("Sell".into(), Item::Page(Page::ShopSell))],
            Page::ShopBuy => {
                let mut v: Vec<(String, Item)> = s
                    .stock
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.map(|e| (i, e)))
                    .take(s.count.max(1) as usize)
                    .map(|(i, (price, item))| {
                        let label = format!("{}\t{price} gil", self.item_name(item));
                        (label, if price > gil { Item::ShopNo } else { Item::ShopRow(false, i as u8) })
                    })
                    .collect();
                if v.is_empty() {
                    v.push(("(no wares)".into(), Item::ShopNo));
                }
                v
            }
            Page::ShopSell => {
                let mut v = Vec::new();
                for (&(_, i), &(id, count, _)) in self.inv.range((0u8, 1u8)..=(0, 255)) {
                    if id == 0 {
                        continue;
                    }
                    let n = if count > 1 { format!(" x{count}") } else { String::new() };
                    let price = s.prices.get(&id).map_or(String::new(), |p| format!("\t{p} gil"));
                    let label = format!("{}{n}{price}", self.item_name(id));
                    v.push((label, if self.shop_unsellable(i, id) { Item::ShopNo } else { Item::ShopRow(true, i) }));
                }
                if v.is_empty() {
                    v.push(("(nothing to sell)".into(), Item::ShopNo));
                }
                v
            }
            Page::ShopCount(sell, idx) => {
                let id = if sell {
                    self.inv.get(&(0, idx)).map_or(0, |s| s.0)
                } else {
                    s.stock.get(idx as usize).copied().flatten().map_or(0, |e| e.1)
                };
                let max = self.shop_max(sell, idx);
                let verb = if sell { "Sell" } else { "Buy" };
                vec![(format!("{verb} {} x{}\t{} / {max}", self.item_name(id), s.qty, s.qty), Item::ShopCountOk)]
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn shop_pick(&mut self, item: Item) {
        let page = self.menu.as_ref().map(|m| m.page);
        match item {
            Item::ShopRow(false, idx) => {
                if let Some(s) = &mut self.shop {
                    s.qty = 1;
                }
                if let Some(m) = &mut self.menu {
                    m.open(Page::ShopCount(false, idx));
                }
            }
            Item::ShopRow(true, slot) => {
                let Some(&(id, _, _)) = self.inv.get(&(0, slot)) else { return };
                let Some(s) = &mut self.shop else { return };
                if s.prices.contains_key(&id) {
                    s.qty = 1;
                    if let Some(m) = &mut self.menu {
                        m.open(Page::ShopCount(true, slot));
                    }
                } else {
                    // Appraise first (retail): the price shows on the row; picking it again asks how many.
                    self.shop_sell_req(slot, id, 1);
                }
            }
            Item::ShopCountOk => {
                let Some(Page::ShopCount(sell, idx)) = page else { return };
                let qty = self.shop.as_ref().map_or(1, |s| s.qty);
                if sell {
                    let Some(&(id, held, _)) = self.inv.get(&(0, idx)) else { return };
                    if qty > held {
                        self.refused = true;
                        return;
                    }
                    if let Some(s) = &mut self.shop {
                        s.sold = id;
                    }
                    self.shop_sell_req(idx, id, qty);
                    log::info!("shop: c2s 0x085 sell {qty} of item {id} (slot {idx})");
                    self.shop_packet(0x085, vec![1, 0, 0, 0]);
                } else {
                    // c2s 0x083 (FUN_100f8970): ItemNum, ShopNo 0, ShopItemIndex, PropertyItemIndex 0.
                    let mut b = vec![0u8; 0xc];
                    b[0..4].copy_from_slice(&qty.to_le_bytes());
                    b[6..8].copy_from_slice(&(idx as u16).to_le_bytes());
                    log::info!("shop: c2s 0x083 buy {qty} of row {idx}");
                    self.shop_packet(0x083, b);
                }
                if let Some(m) = &mut self.menu {
                    m.back();
                }
            }
            _ => self.refused = true,
        }
    }

    fn shop_packet(&self, id: u16, body: Vec<u8>) {
        let _ = self.net.commands.send(NetCommand::Packet { id, body });
    }

    /// c2s 0x084 (FUN_100f89d0): ItemNum, the slot's ItemNo, the slot.
    fn shop_sell_req(&self, slot: u8, item: u16, qty: u32) {
        let mut b = vec![0u8; 8];
        b[0..4].copy_from_slice(&qty.to_le_bytes());
        b[4..6].copy_from_slice(&item.to_le_bytes());
        b[6] = slot;
        log::info!("shop: c2s 0x084 {qty} of item {item} (slot {slot})");
        self.shop_packet(0x084, b);
    }

    /// The shop pages' titles with the gil: Buy and Sell the gil held, the count page the total.
    pub(super) fn shop_title(&self, page: Page) -> Option<String> {
        let s = self.shop.as_ref()?;
        let gil = self.inv.get(&(0, 0)).map_or(0, |s| s.1);
        match page {
            Page::ShopBuy => Some(format!("Buy  (you have {gil} gil)")),
            Page::ShopSell => Some(format!("Sell  (you have {gil} gil)")),
            Page::ShopCount(sell, idx) => {
                let unit = if sell {
                    let id = self.inv.get(&(0, idx)).map_or(0, |s| s.0);
                    s.prices.get(&id).copied().unwrap_or(0)
                } else {
                    s.stock.get(idx as usize).copied().flatten().map_or(0, |e| e.0)
                };
                Some(format!("How many?  ({} gil)", unit as u64 * s.qty as u64))
            }
            _ => None,
        }
    }

    /// The count page's LEFT / RIGHT (10) and L / R (1), from 1 to the most allowed.
    pub(super) fn shop_count_step(&mut self, sell: bool, idx: u8, step: i32) {
        let max = self.shop_max(sell, idx) as i32;
        if let Some(s) = &mut self.shop {
            s.qty = (s.qty as i32 + step).clamp(1, max) as u32;
        }
    }

    /// A buy row's (or its count page's) item, for the description panel: (stock index, item).
    pub(super) fn shop_hovered_ware(&self, m: &Menu) -> Option<(u8, u16)> {
        if !matches!(m.page, Page::ShopBuy | Page::ShopCount(false, _)) {
            return None;
        }
        let rows = self.menu_rows();
        let idx = match (m.page, rows.get(m.cursor).map(|r| &r.1)) {
            (Page::ShopCount(false, idx), _) => idx,
            (Page::ShopBuy, Some(Item::ShopRow(false, idx))) => *idx,
            (Page::ShopBuy, Some(Item::ShopNo)) => {
                // A greyed (too dear) row: its index is the m.cursor-th listed one.
                let s = self.shop.as_ref()?;
                s.stock.iter().enumerate().filter(|(_, e)| e.is_some()).nth(m.cursor)?.0 as u8
            }
            _ => return None,
        };
        let item = self.shop.as_ref()?.stock.get(idx as usize).copied().flatten()?.1;
        Some((idx, item))
    }
}
