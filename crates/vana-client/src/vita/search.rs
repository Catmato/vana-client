//! The main menu's Search row (client/search.rs, MODLOG "Search"; the query is net/search.rs, the desktop's, on its
//! own thread): players in this area, in every area, or by name (typed on the system keyboard). The search server
//! (LSB xi_search) answers with at most 40 records and the number of matches. A found player's choices: a tell (the
//! keyboard opens with "/tell Name ") and a party invitation (c2s 0x06E by the record's id). Not done: retail's other
//! conditions (job, level, race, nation, rank, comment, linkshell), sorting, the party request list.

use super::*;
use crate::net::search::{self as sea, Cond, Record, Reply};
use std::sync::mpsc::Receiver;

#[derive(Default)]
pub(super) struct Search {
    /// The search server (login.search).
    pub addr: Option<(std::net::Ipv4Addr, u16)>,
    /// The query on its way.
    pub rx: Option<Receiver<anyhow::Result<Reply>>>,
    /// The last answer: its records and the number of matches.
    pub found: Vec<Record>,
    pub total: u16,
    /// What was asked, for the results' title.
    pub what: String,
    /// The keyboard is asking for a name.
    pub asking_name: bool,
}

impl World {
    fn search_send(&mut self, cond: Cond, what: String) {
        let Some(addr) = self.search.addr else {
            self.print("No search server.", [0xff, 0x90, 0x90, 0xff]);
            return;
        };
        log::info!("search: {what} ({cond:?})");
        self.search.rx = Some(sea::spawn(addr, cond));
        self.search.what = what;
        self.search.found.clear();
        self.search.total = 0;
        if let Some(m) = &mut self.menu {
            m.open(Page::SearchResults);
        }
    }

    /// Each frame: the answer, when it comes.
    pub(super) fn search_update(&mut self) {
        let Some(rx) = &self.search.rx else { return };
        let Ok(r) = rx.try_recv() else { return };
        self.search.rx = None;
        // Not a network event: the menu's kept rows are rebuilt now.
        self.rows_stale.set(true);
        match r {
            Ok(reply) => {
                log::info!("search: {} of {} found", reply.records.len(), reply.total);
                self.search.total = reply.total;
                self.search.found = reply.records;
            }
            Err(e) => self.print(&format!("The search failed: {e}"), [0xff, 0x90, 0x90, 0xff]),
        }
    }

    pub(super) fn search_rows(&self, page: Page) -> Vec<(String, Item)> {
        match page {
            Page::Search => vec![
                ("This area".into(), Item::SearchArea),
                ("All areas".into(), Item::SearchAll),
                ("By name".into(), Item::SearchName),
            ],
            Page::SearchResults => {
                if self.search.rx.is_some() {
                    return vec![("Searching...".into(), Item::Line)];
                }
                if self.search.found.is_empty() {
                    return vec![("(nobody found)".into(), Item::Line)];
                }
                self.search
                    .found
                    .iter()
                    .enumerate()
                    .map(|(k, r)| (format!("{}\t{}", r.name, self.search_job(r)), Item::SearchRow(k as u16)))
                    .collect()
            }
            Page::SearchPerson(k) => {
                let Some(r) = self.search.found.get(k as usize) else { return Vec::new() };
                let mut v = vec![("Send a tell".into(), Item::SearchTell(k))];
                if r.id != 0 && r.name != self.my_name {
                    v.push(("Invite to the party".into(), Item::SearchInvite(k)));
                }
                v.push((format!("{}", self.search_job(r)), Item::Line));
                v.push((self.area(r.zone), Item::Line));
                v
            }
            _ => Vec::new(),
        }
    }

    /// "WAR75/NIN37" (no sub job: "WAR75"; no job sent, as for anonymous players: "?").
    fn search_job(&self, r: &Record) -> String {
        let job = |j: u8| crate::client::items::JOBS.get(j as usize).copied().unwrap_or("");
        match (job(r.job.0), job(r.job.1)) {
            ("", _) => "?".into(), // LSB search_list.cpp leaves job and level out for anonymous players
            (m, "") => format!("{m}{}", r.level.0),
            (m, s) => format!("{m}{}/{s}{}", r.level.0, r.level.1),
        }
    }

    pub(super) fn search_title(&self, page: Page) -> Option<String> {
        match page {
            Page::SearchResults if self.search.rx.is_none() => {
                Some(format!("{}: {} found", self.search.what, self.search.total))
            }
            Page::SearchResults => Some(self.search.what.clone()),
            Page::SearchPerson(k) => self.search.found.get(k as usize).map(|r| r.name.clone()),
            _ => None,
        }
    }

    pub(super) fn search_pick(&mut self, item: Item) {
        match item {
            Item::SearchArea => {
                let Some(z) = self.zone.as_ref().map(|z| z.id) else { return };
                self.search_send(Cond::zone(z), self.area(z));
            }
            Item::SearchAll => {
                let all = Cond { flags: sea::AREA, last_area: -1, ..Default::default() };
                self.search_send(all, "All areas".into());
            }
            Item::SearchName => {
                self.ime = Ime::open("Search for a name", "");
                self.search.asking_name = self.ime.is_some();
            }
            Item::SearchRow(k) => {
                if let Some(m) = &mut self.menu {
                    m.open(Page::SearchPerson(k));
                }
            }
            Item::SearchTell(k) => {
                let Some(name) = self.search.found.get(k as usize).map(|r| r.name.clone()) else { return };
                self.menu = None;
                self.ime = Ime::open("Tell", &format!("/tell {name} "));
            }
            Item::SearchInvite(k) => {
                let Some(id) = self.search.found.get(k as usize).map(|r| r.id) else { return };
                self.menu = None;
                log::info!("search: invite {id:#x}");
                self.party_packet(0x06E, crate::client::party::invite_body(id, 0, 0));
            }
            _ => self.refused = true,
        }
    }

    /// The keyboard's name: a name search (at most 15 letters, as the condition's field).
    pub(super) fn search_name_typed(&mut self, text: Option<String>) {
        self.search.asking_name = false;
        let Some(name) = text.map(|t| t.trim().chars().take(15).collect::<String>()).filter(|n| !n.is_empty()) else {
            return;
        };
        self.search_send(Cond::name(name.clone()), format!("\"{name}\""));
    }
}
