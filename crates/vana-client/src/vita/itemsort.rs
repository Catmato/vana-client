//! The inventory's list order and its sort (client/items.rs Inventory.order / auto_sort_c / retail_auto_sort). The
//! list is the client's own view, not the server's slots: a new item (or a slot whose item changed) goes to the end,
//! an emptied slot drops out; sorting reorders the view by the item record's key (+0xc, `resource`) then id (Sort
//! type "By category", config 0xca 0) or pulls identical ids next to their first (0xca 1), then c2s 0x03A {0} makes
//! the server merge split stacks (LSB: merging only). Not saved: a login lists the bag in slot order, sorted at once
//! with Auto-sort on (config 0x9a: a fall in free slots sorts, the login load included). The Items list, Sell,
//! Trade and the synthesis material list show the bag in this order. Manual sort (FUN_101f0b30) moves a row in the
//! view, splits one off a stack (the same row twice) or merges a stack into another of the same item (c2s 0x029).
//! The Recycle Bin (container 17; LSB puts what we drop there, 10 slots, emptied at each zone-in) lists its items:
//! one goes back to the inventory whole (c2s 0x029 to slot 0x52), not a Rare one we already hold nor into a full bag
//! (client/items.rs judge).

use super::*;
use std::sync::atomic::Ordering::Relaxed;

/// Seconds without a new item before a due sort runs (a pickup's or the login's updates come in a burst).
const SORT_DELAY: f32 = 0.5;

/// LSB drops a 0x03A sent within 1 s of the container's last and logs the player out at the 4th it drops
/// (map.LIGHTLUGGAGE_BLOCK); datagrams go every 400 ms at most, so sorts stay this far apart (client/items.rs).
const SORT_SPACING: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub(super) struct ItemView {
    /// The inventory's slots in list order, and the item each had when listed.
    order: Vec<u8>,
    viewed: HashMap<u8, u16>,
    /// A row was added or dropped since Auto-sort last looked (FUN_1021c5b0 / FUN_1021c680 reset +8 to 0x52).
    changed: bool,
    /// The free slots Auto-sort last saw (None before the bag's size is known).
    free_last: Option<u32>,
    /// A sort waiting (for the burst to end or the spacing), since the last inventory change; the last 0x03A.
    due: bool,
    quiet: f32,
    sent: Option<Instant>,
    /// The last sort_tick (its frame time).
    tick: Option<Instant>,
    /// The login's load is in (a second without updates after the first): until then rows are listed in slot order
    /// (LSB sends the worn items first), after it a new one goes to the end.
    settled: bool,
    /// Manual sort's picked row (its slot), and a split sent from it: the new slot it makes doesn't Auto-sort
    /// (FUN_101f0b30 sets the inventory record's +6).
    pub(super) held: Option<u8>,
    hold: bool,
}

/// The recycle bin's container (LSB xi::Container::RecycleBin).
const BIN: u8 = 17;

/// Seconds without updates that end the login's load.
const LOAD_QUIET: f32 = 1.0;

impl World {
    /// s2c 0x01F / 0x020 for the inventory: the same item keeps its row, another one is listed at the end (during
    /// the login's load, at its slot's place). Slot 0 (gil) is not listed.
    pub(super) fn view_set(&mut self, index: u8, id: u16) {
        if index == 0 {
            return;
        }
        let v = &mut self.item_view;
        v.quiet = 0.0;
        if id == 0 {
            self.view_drop(index);
            return;
        }
        if v.viewed.get(&index) == Some(&id) && v.order.contains(&index) {
            return;
        }
        v.order.retain(|&i| i != index);
        if v.settled {
            v.order.push(index);
        } else {
            let at = v.order.partition_point(|&i| i < index);
            v.order.insert(at, index);
        }
        v.viewed.insert(index, id);
        v.changed = true;
    }

    /// An emptied inventory slot (0x01F id 0, 0x01E count 0) leaves the list.
    pub(super) fn view_drop(&mut self, index: u8) {
        let v = &mut self.item_view;
        v.quiet = 0.0;
        v.viewed.remove(&index);
        if let Some(p) = v.order.iter().position(|&i| i == index) {
            v.order.remove(p);
            v.changed = true;
        }
    }

    /// The inventory's held slots (index, id, count) in list order (any held slot the view missed at the end).
    pub(super) fn inv_listed(&self) -> Vec<(u8, u16, u32)> {
        let held = |i: u8| self.inv.get(&(0, i)).filter(|s| s.0 != 0).map(|s| (i, s.0, s.1));
        let mut v: Vec<_> = self.item_view.order.iter().filter_map(|&i| held(i)).collect();
        let mut listed = [false; 256];
        for &i in &self.item_view.order {
            listed[i as usize] = true;
        }
        for (&(_, i), s) in self.inv.range((0u8, 1u8)..=(0, 255)) {
            if s.0 != 0 && !listed[i as usize] {
                v.push((i, s.0, s.1));
            }
        }
        v
    }

    /// FUN_100eb8d0: the inventory's empty slots within its size.
    fn inv_free(&self) -> Option<u32> {
        let size = (self.inv_max[0] as u32).checked_sub(1).filter(|&s| s > 0)?;
        let used = self.inv.range((0u8, 1u8)..=(0, 255)).filter(|(k, s)| s.0 != 0 && k.1 as u32 <= size).count();
        Some(size.saturating_sub(used as u32))
    }

    /// FUN_1021c7e0: the list sorted by Sort type, then c2s 0x03A {0} (paced: SORT_SPACING).
    pub(super) fn sort_inventory(&mut self) {
        let grouped = super::menu::SORT_TYPE.load(Relaxed) == 1;
        let rows = self.inv_listed();
        let order: Vec<u8> = if grouped {
            let mut out: Vec<(u8, u16)> = Vec::new();
            for (i, id, _) in rows {
                match out.iter().rposition(|o| o.1 == id) {
                    Some(p) => out.insert(p + 1, (i, id)),
                    None => out.push((i, id)),
                }
            }
            out.into_iter().map(|o| o.0).collect()
        } else {
            let mut v: Vec<(u16, u16, u8)> =
                rows.iter().map(|&(i, id, _)| (self.item_rec(id).map_or(0xffff, |r| r.resource), id, i)).collect();
            // Stable: equal keys keep their list order.
            v.sort_by_key(|x| (x.0, x.1));
            v.into_iter().map(|x| x.2).collect()
        };
        let v = &mut self.item_view;
        v.order = order;
        v.changed = false;
        v.free_last = None;
        v.due = true;
        log::info!(
            "items: inventory sorted ({} rows, {})",
            v.order.len(),
            if grouped { "grouped" } else { "by category" }
        );
        self.sort_send();
    }

    /// c2s 0x03A {0} now if SORT_SPACING has passed since the last, else when it has (sort_tick).
    fn sort_send(&mut self) {
        let v = &mut self.item_view;
        if v.sent.is_some_and(|t| t.elapsed() < SORT_SPACING) {
            return;
        }
        v.sent = Some(Instant::now());
        v.due = false;
        log::info!("items: c2s 0x03A (merge the inventory's stacks)");
        let _ = self.net.commands.send(NetCommand::PacketHeld { id: 0x03A, body: 0u32.to_le_bytes().to_vec() });
    }

    /// Per frame (FUN_1021c4c0): a 0x03A waiting for the spacing goes; with Auto-sort on, a fall in free slots (or a
    /// row added / dropped since: the login load, a changed slot) sorts once the updates have stopped for SORT_DELAY.
    pub(super) fn sort_tick(&mut self) {
        let t = Instant::now();
        let dt = self.item_view.tick.map_or(0.0, |p| t.duration_since(p).as_secs_f32());
        self.item_view.tick = Some(t);
        self.item_view.quiet += dt;
        if !self.item_view.settled && self.item_view.quiet >= LOAD_QUIET && !self.item_view.order.is_empty() {
            self.item_view.settled = true;
            log::info!("items: inventory loaded ({} rows listed in slot order)", self.item_view.order.len());
        }
        if self.item_view.held.is_some() && self.menu.as_ref().is_none_or(|m| m.page != Page::ItemSortManual) {
            self.item_view.held = None;
        }
        let Some(now) = self.inv_free() else { return };
        let v = &mut self.item_view;
        let last = if v.changed { 0x52 } else { v.free_last.unwrap_or(0x52) };
        // Manual sort's split: its new slot keeps its place at the end.
        if v.hold && now < last {
            v.hold = false;
            v.changed = false;
            v.free_last = Some(now);
            return;
        }
        let auto = super::menu::AUTO_SORT.load(Relaxed);
        if auto && v.settled && now < last && v.quiet >= SORT_DELAY && self.menu.is_none() {
            log::info!("items: Auto-sort ({last} -> {now} free)");
            self.sort_inventory();
            self.item_view.free_last = Some(now);
            return;
        }
        if !auto || now >= last {
            v.changed = false;
            v.free_last = Some(now);
        }
        if self.item_view.due {
            self.sort_send();
        }
    }

    /// The Sort menu's rows (TRIANGLE on Items): Auto sort asks first; the Recycle Bin is greyed. Manual sort lists
    /// the inventory (temporary items can't be moved), the picked row marked.
    pub(super) fn sort_rows(&self, page: Page) -> Vec<(String, Item)> {
        match page {
            Page::ItemSortManual => self
                .inv_listed()
                .into_iter()
                .map(|(i, id, n)| {
                    let count = if n > 1 { format!(" x{n}") } else { String::new() };
                    let mark = if self.item_view.held == Some(i) { "* " } else { "" };
                    (format!("{mark}{}{count}", self.item_name(id)), Item::SortMove(i))
                })
                .collect(),
            Page::ItemSort => vec![
                ("Auto sort".into(), Item::Page(Page::ItemSortAsk)),
                ("Manual sort".into(), Item::Page(Page::ItemSortManual)),
                ("Recycle Bin".into(), Item::Page(Page::RecycleBin)),
            ],
            Page::ItemSortAsk => vec![("Yes".into(), Item::SortNow), ("No".into(), Item::SortCancel)],
            Page::RecycleBin => {
                let full = self.inv_free().is_some_and(|f| f == 0);
                let mut v: Vec<(String, Item)> = self
                    .inv
                    .range((BIN, 1u8)..=(BIN, 255))
                    .filter(|(_, s)| s.0 != 0)
                    .map(|(&(_, i), &(id, n, _))| {
                        let count = if n > 1 { format!(" x{n}") } else { String::new() };
                        let rare = self.item_rec(id).is_some_and(|r| r.flags & 0x8000 != 0)
                            && self.inv.iter().any(|(&(c, _), s)| s.0 == id && c != 3 && c != BIN);
                        let item = match () {
                            _ if rare => Item::BinNo(i, "Rare: you already hold one."),
                            _ if full => Item::BinNo(i, "Your inventory is full."),
                            _ => Item::BinTake(i),
                        };
                        (format!("{}{count}", self.item_name(id)), item)
                    })
                    .collect();
                if v.is_empty() {
                    v.push(("(empty)".into(), Item::Line));
                }
                v
            }
            _ => Vec::new(),
        }
    }

    /// Manual sort's title: what CROSS does now.
    pub(super) fn manual_title(&self) -> String {
        match self.item_view.held.and_then(|i| self.inv.get(&(0, i))) {
            Some(s) => format!("Move {} where?", self.item_name(s.0)),
            None => "Manual sort: pick an item".into(),
        }
    }

    /// FUN_101f0b30 / FUN_101dbed0: the first CROSS holds a row, the second moves it there: the same row splits one
    /// off a stack (0x029 to slot 0x52), a row of the same item takes the stack (0x029: LSB moves what fits).
    fn manual_move(&mut self, to: u8) {
        let Some(from) = self.item_view.held.take() else {
            self.item_view.held = Some(to);
            return;
        };
        let Some(&(id, count, _)) = self.inv.get(&(0, from)) else { return };
        let stack = self.item_rec(id).map_or(1, |r| r.stack.max(1) as u32);
        let mv = |w: &World, n: u32, to: u8| {
            let mut b = vec![0u8; 8];
            b[0..4].copy_from_slice(&n.to_le_bytes());
            (b[4], b[5], b[6], b[7]) = (0, 0, from, to);
            let _ = w.net.commands.send(NetCommand::Packet { id: 0x029, body: b });
        };
        if to == from {
            if count > 1 && stack > 1 {
                log::info!("items: manual sort splits one off slot {from} (c2s 0x029)");
                mv(self, 1, 0x52);
                self.item_view.hold = true;
            }
            return;
        }
        if self.inv.get(&(0, to)).is_some_and(|s| s.0 == id) {
            log::info!("items: manual sort merges slot {from} into slot {to} (c2s 0x029)");
            mv(self, count, to);
        }
        let o = &mut self.item_view.order;
        if let (Some(a), Some(b)) = (o.iter().position(|&i| i == from), o.iter().position(|&i| i == to)) {
            let x = o.remove(a);
            o.insert(b, x);
            log::info!("items: manual sort moved slot {from} to row {b}");
        }
    }

    /// The Recycle Bin's title with its count.
    pub(super) fn bin_title(&self) -> String {
        let n = self.inv.range((BIN, 1u8)..=(BIN, 255)).filter(|(_, s)| s.0 != 0).count();
        let size = (self.inv_max[BIN as usize] as usize).saturating_sub(1);
        if size > 0 { format!("Recycle Bin ({n}/{size}): take back") } else { "Recycle Bin: take back".into() }
    }

    pub(super) fn sort_pick(&mut self, item: Item) {
        if let Item::SortMove(i) = item {
            self.manual_move(i);
            return;
        }
        if let Item::BinNo(_, why) = item {
            self.refused = true;
            self.print(why, [0x80, 0x80, 0x80, 0x80]);
            return;
        }
        if let Item::BinTake(i) = item {
            let Some(&(id, count, _)) = self.inv.get(&(BIN, i)) else { return };
            let mut b = vec![0u8; 8];
            b[0..4].copy_from_slice(&count.to_le_bytes());
            (b[4], b[5], b[6], b[7]) = (BIN, 0, i, 0x52);
            log::info!("items: recycle bin slot {i} (item {id:#x} x{count}) back to the inventory (c2s 0x029)");
            let _ = self.net.commands.send(NetCommand::Packet { id: 0x029, body: b });
            return;
        }
        if matches!(item, Item::SortNow) {
            self.sort_inventory();
        }
        // Back to the list (its cursor at the top: the rows have moved).
        if let Some(m) = &mut self.menu {
            while m.page != Page::Items && m.back() {}
            m.cursor = 0;
        }
    }
}
