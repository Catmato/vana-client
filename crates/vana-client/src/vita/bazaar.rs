//! Set Bazaar (client/bazaar.rs + shop.rs's price source, MODLOG "Set Bazaar"): the inventory with our prices.
//! Opening it sends c2s 0x10B (LSB: prices may be set, browsers are sent away); a row's price is set with the gil
//! selector (vita/moneyctr.rs, retail's moneyctr; 0 takes the item off) and sent as c2s 0x10A; leaving with a priced
//! row sends c2s
//! 0x109, which opens the bazaar. A priced stack is locked (0x19) and carries its price in s2c 0x020. The seller's
//! lines: s2c 0x108 (a customer comes or goes) and 0x10A (a sale). Not done: the comment editor, buying from
//! another player's bazaar.

use super::*;

/// The highest price (LSB 0x10a_bazaar_itemset.cpp's range check).
const PRICE_MAX: u32 = 99_999_999;
/// The lock byte of a stack on sale.
const ON_SALE: u8 = 0x19;

#[derive(Default)]
pub(super) struct Bazaar {
    /// Set Prices is up (0x10B sent); 0x109 is owed when it closes with a priced row.
    pub open: bool,
    /// s2c 0x020's price per inventory slot (0 none).
    pub prices: HashMap<u8, u32>,
    /// Customers browsing (s2c 0x108).
    pub customers: u32,
}

impl World {
    /// s2c 0x01F / 0x020 for the inventory: the price kept (0x01F carries none: the last stays for the same item).
    pub(super) fn bazaar_item(&mut self, index: u8, id: u16, price: Option<u32>) {
        match price {
            Some(p) if id != 0 => _ = self.bazaar.prices.insert(index, p),
            _ if id == 0 => _ = self.bazaar.prices.remove(&index),
            _ => {}
        }
    }

    fn on_sale(&self, slot: u8) -> bool {
        self.inv_locks.get(&(0, slot)) == Some(&ON_SALE)
    }

    /// FUN_101de790's grey rows (an augmented item marked so, worn, a linkshell, Exclusive 0x4000), and a stack
    /// locked by anything but the bazaar (LSB refuses a busy item).
    fn bazaar_barred(&self, slot: u8, id: u16) -> bool {
        let rec = self.item_rec(id);
        let ext = self.inv.get(&(0, slot)).and_then(|s| s.2);
        let aug = rec
            .as_ref()
            .zip(ext)
            .is_some_and(|(r, e)| crate::client::augment::applies(id, r.item_type, &e) && e[1] & 2 != 0);
        let exclusive = rec.is_some_and(|r| r.flags & 0x4000 != 0);
        let busy = self.inv_locks.get(&(0, slot)).is_some_and(|&l| l != 0 && l != ON_SALE);
        aug || exclusive || busy || (0x201..=0x203).contains(&id) || self.equip.contains(&Some((0, slot)))
    }

    /// Set Bazaar's row (FUN_101de740): c2s 0x10B {0}, then the price list.
    pub(super) fn bazaar_open(&mut self) {
        log::info!("bazaar: c2s 0x10B (setting prices)");
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x10B, body: vec![0; 4] });
        self.bazaar.open = true;
        if let Some(m) = &mut self.menu {
            m.open(Page::Bazaar);
        }
    }

    /// Each frame: Set Prices left (the page gone, the menu closed) sends 0x109 when a row is priced (FUN_101de6f0).
    pub(super) fn bazaar_update(&mut self) {
        let up = self.menu.as_ref().is_some_and(|m| matches!(m.page, Page::Bazaar | Page::BazaarConfirm(..)))
            || self.money.is_some();
        if !self.bazaar.open || up {
            return;
        }
        self.bazaar.open = false;
        let priced = self.inv_listed().iter().any(|&(i, _, _)| self.on_sale(i));
        log::info!("bazaar: closed ({})", if priced { "c2s 0x109: open for business" } else { "nothing priced" });
        if priced {
            let _ = self.net.commands.send(NetCommand::Packet { id: 0x109, body: Vec::new() });
        }
    }

    pub(super) fn bazaar_rows(&self) -> Vec<(String, Item)> {
        self.inv_listed()
            .into_iter()
            .map(|(i, id, n)| {
                let name = if n > 1 { format!("{} x{n}", self.item_name(id)) } else { self.item_name(id) };
                let price = self.bazaar.prices.get(&i).copied().unwrap_or(0);
                let label = if self.on_sale(i) && price > 0 {
                    format!("{name}\t{} G", moneyctr::gil_text(price))
                } else {
                    name
                };
                (label, if self.bazaar_barred(i, id) { Item::BazaarNo } else { Item::BazaarSlot(i) })
            })
            .collect()
    }

    pub(super) fn bazaar_title(&self) -> String {
        let n = self.inv_listed().iter().filter(|&&(i, _, _)| self.on_sale(i)).count();
        format!("Set Bazaar: {n} priced")
    }

    pub(super) fn bazaar_pick(&mut self, item: Item) {
        let page = self.menu.as_ref().map(|m| m.page);
        let slot = match item {
            Item::BazaarSlot(slot) => slot,
            Item::BazaarYes => {
                if let Some(Page::BazaarConfirm(slot, price)) = page {
                    self.bazaar_send(slot, price);
                }
                if let Some(m) = &mut self.menu {
                    m.back();
                }
                return;
            }
            Item::BazaarBack => {
                if let Some(m) = &mut self.menu {
                    m.back();
                }
                return;
            }
            _ => {
                self.refused = true;
                return;
            }
        };
        let current = if self.on_sale(slot) { self.bazaar.prices.get(&slot).copied().unwrap_or(0) } else { 0 };
        let name = self.inv.get(&(0, slot)).map(|s| self.item_name(s.0)).unwrap_or_default();
        let title = format!("Price for {name} (0: not for sale)");
        self.money = Some(moneyctr::MoneyCtr::new(moneyctr::Ask::Bazaar(slot), title, PRICE_MAX, current));
    }

    /// The selector closed (LAB_101deba0): a price asks first (shopsell, the cursor on No), 0 takes the item off
    /// sale at once; nothing when it was left.
    pub(super) fn bazaar_priced(&mut self, slot: u8, price: Option<u32>) {
        match price {
            Some(0) => self.bazaar_send(slot, 0),
            Some(p) => {
                if let Some(m) = &mut self.menu {
                    m.open(Page::BazaarConfirm(slot, p));
                    m.cursor = 1;
                }
            }
            None => {}
        }
    }

    pub(super) fn bazaar_confirm_title(&self, slot: u8, price: u32) -> String {
        let name = self.inv.get(&(0, slot)).map(|s| self.item_name(s.0)).unwrap_or_default();
        format!("Sell {name} for {} G?", moneyctr::gil_text(price))
    }

    /// c2s 0x10A {slot, price} (FUN_100e0250).
    fn bazaar_send(&mut self, slot: u8, price: u32) {
        let mut b = vec![0u8; 8];
        b[0] = slot;
        b[4..8].copy_from_slice(&price.to_le_bytes());
        log::info!("bazaar: c2s 0x10A slot {slot} price {price}");
        let _ = self.net.commands.send(NetCommand::Packet { id: 0x10A, body: b });
    }

    /// s2c 0x108 (LAB_101dcd80): group 10 0x0e "%s begins to browse ..." / 0x0f "%s leaves ...", in mode 0x79,
    /// unless HideLevel is set.
    pub(super) fn on_bazaar_shopper(&mut self, state: u32, hide: u16, name: &str) {
        if state == 0 {
            self.bazaar.customers += 1;
        } else {
            self.bazaar.customers = self.bazaar.customers.saturating_sub(1);
        }
        log::info!("bazaar: 0x108 state {state} ({} browsing)", self.bazaar.customers);
        if hide != 0 {
            return;
        }
        let Some(bt) = self.battle.as_ref() else { return };
        let line = bt.group10(if state == 0 { 0x0e } else { 0x0f }).unwrap_or_default().replacen("%s", name, 1);
        let colour = bt.colour_in(0x79, &self.cfg);
        self.print(&line, colour);
    }

    /// s2c 0x10A (LAB_100e0500): system message 0x5c with the item, the count and the buyer's name.
    pub(super) fn on_bazaar_sale(&mut self, count: u32, item: u16, name: String) {
        log::info!("bazaar: 0x10A sold {count} of {item}");
        let ctx = Ctx { work: [item as i32, count as i32, 0, 0, 0], strings: [name, String::new()], ..self.ctx() };
        self.print_system(0x5c, &ctx);
    }
}
