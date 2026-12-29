//! The main menu's Missions and Quests rows (client/missions.rs, client/quests.rs; MODLOG "Missions", "Quests"): the
//! store s2c 0x056 fills and the rules that turn it into rows are client/journal.rs, shared with the desktop; the
//! names and descriptions are the journal files (dat/journal.rs), read on a thread at login (4-6 s on the console).
//! Missions: the logs our expansions allow (TVR once RoV is past 340), each with its current and completed missions;
//! Quests: the areas, each with its current and completed quests. An entry opens its description. Read only.

use super::*;
use crate::client::journal::{self, Row};
use crate::dat::journal::{LogFile, Logs};
use std::sync::Arc;

/// Quest areas 0..10 (dat/journal.rs QUEST_FILES).
const AREAS: [&str; 11] = [
    "San d'Oria",
    "Bastok",
    "Windurst",
    "Jeuno",
    "Other Areas",
    "Outlands",
    "Aht Urhgan",
    "Crystal War",
    "Abyssea",
    "Adoulin",
    "Coalition",
];

/// Characters a description line holds: the files break their own lines (retail's width); only longer ones are
/// wrapped again to fit the 520-pixel panel.
const DESC_WIDTH: usize = 48;

#[derive(Default)]
pub(super) struct Journal {
    /// s2c 0x056's records.
    pub store: journal::Store,
    /// The lobby's expansion bits (the logs and areas they allow).
    pub expansions: u32,
    /// The name files, once read; the thread reading them.
    pub logs: Option<Arc<Logs>>,
    pub loading: Option<std::sync::mpsc::Receiver<Logs>>,
    /// Group 0xd (the logs' titles).
    pub titles: Option<dat::msg::Messages>,
}

impl World {
    fn journal_logs(&self) -> Option<Arc<Logs>> {
        self.journal.logs.clone()
    }

    pub(super) fn journal_open(&mut self, page: Page) {
        if let Some(m) = &mut self.menu {
            m.open(page);
        }
    }

    /// Each frame: takes the name files from the "journal" thread once they are read.
    pub(super) fn journal_update(&mut self) {
        let Some(rx) = &self.journal.loading else { return };
        let Ok(logs) = rx.try_recv() else { return };
        self.journal.loading = None;
        self.journal.logs = Some(Arc::new(logs));
        self.rows_stale.set(true);
    }

    /// client/missions.rs shown_logs: the three nations, then those whose expansion is enabled (TVR once RoV is past
    /// 340).
    fn shown_logs(&self) -> Vec<usize> {
        let (e, s) = (self.journal.expansions, &self.journal.store);
        (0..15).filter(|&l| (l < 3 || e >> journal::MISSION_BITS[l] & 1 != 0) && !(l == 11 && s.rov < 0x154)).collect()
    }

    fn log_title(&self, log: usize) -> String {
        self.journal
            .titles
            .as_ref()
            .and_then(|t| t.get(journal::MISSION_TITLES[log]))
            .unwrap_or_else(|| format!("Missions {log}"))
    }

    fn g12(&self, id: usize) -> String {
        self.battle.as_ref().and_then(|b| b.group12(id)).unwrap_or_default()
    }

    pub(super) fn journal_rows(&self, page: Page) -> Vec<(String, Item)> {
        let Some(logs) = self.journal_logs() else { return vec![("(reading the journal...)".into(), Item::Line)] };
        let empty = LogFile::default();
        match page {
            Page::Missions => {
                self.shown_logs().into_iter().map(|l| (self.log_title(l), Item::MissionLog(l as u8))).collect()
            }
            Page::MissionLog(l) => {
                let l = l as usize;
                if !self.journal.store.complete() {
                    return vec![("(not received yet)".into(), Item::Line)];
                }
                let f = logs.missions.get(l).unwrap_or(&empty);
                let name = |i: usize| f.entries.get(i).map(|e| journal::indent(&e.name)).unwrap_or(("", 0));
                journal::mission_rows(&self.journal.store, l, f)
                    .into_iter()
                    .map(|r| match r {
                        Row::CurHead => (self.g12(0x36), Item::Line),
                        Row::DoneHead => (self.g12(0x37), Item::Line),
                        Row::Current(i) => (format!("  {}", name(i).0), Item::JournalEntry(false, l as u8, i as u16)),
                        Row::Done(i) => {
                            let (n, depth) = name(i);
                            (format!("  {}{n}", " ".repeat(depth)), Item::JournalEntry(false, l as u8, i as u16))
                        }
                        Row::Msg(id) => (format!("  {}", self.g12(id)), Item::Line),
                    })
                    .collect()
            }
            Page::Quests => (0..AREAS.len())
                .filter(|&a| area_on(self.journal.expansions, a))
                .map(|a| (AREAS[a].to_string(), Item::QuestArea(a as u8)))
                .collect(),
            Page::QuestArea(a) => {
                let a = a as usize;
                let f = logs.quests.get(a).unwrap_or(&empty);
                let s = &self.journal.store;
                let mut v = vec![(self.g12(0x36), Item::Line)];
                // client/quests.rs rows: current = held and (repeatable '+' or not completed); completed; file order.
                let list = |done: bool, v: &mut Vec<(String, Item)>| {
                    let at = v.len();
                    for (i, e) in f.entries.iter().enumerate() {
                        let on = if done {
                            has(s, a, e.number, true)
                        } else {
                            has(s, a, e.number, false) && (e.name.starts_with('+') || !has(s, a, e.number, true))
                        };
                        if on {
                            let name = e.name.trim_start_matches('+');
                            v.push((format!("  {name}"), Item::JournalEntry(true, a as u8, i as u16)));
                        }
                    }
                    if v.len() == at {
                        v.push(("  (none)".into(), Item::Line));
                    }
                };
                list(false, &mut v);
                v.push((self.g12(0x37), Item::Line));
                list(true, &mut v);
                v
            }
            Page::JournalDesc(quest, k, i) => {
                let files = if quest { &logs.quests } else { &logs.missions };
                let Some(e) = files.get(k as usize).and_then(|f| f.entries.get(i as usize)) else { return Vec::new() };
                let name = journal::indent(e.name.trim_start_matches('+')).0.to_string();
                let mut v = vec![(name, Item::Line), (String::new(), Item::Line)];
                v.extend(wrap(&e.desc, DESC_WIDTH).into_iter().map(|l| (l, Item::Line)));
                v
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn journal_title(&self, page: Page) -> Option<String> {
        match page {
            Page::MissionLog(l) => Some(self.log_title(l as usize)),
            Page::QuestArea(a) => AREAS.get(a as usize).map(|n| format!("Quests: {n}")),
            _ => None,
        }
    }

    pub(super) fn journal_pick(&mut self, item: Item) {
        let Some(m) = &mut self.menu else { return };
        match item {
            Item::MissionLog(l) => {
                m.open(Page::MissionLog(l));
                // Row 0 is the "Current:" heading, which the cursor doesn't skip: start on the first entry (as
                // client/missions.rs show_log).
                m.cursor = 1;
            }
            Item::QuestArea(a) => {
                m.open(Page::QuestArea(a));
                m.cursor = 1;
            }
            Item::JournalEntry(quest, k, i) => m.open(Page::JournalDesc(quest, k, i)),
            _ => {}
        }
    }

    /// s2c 0x056: one record.
    pub(super) fn on_mission_log(&mut self, port: u16, data: [u32; 8]) {
        self.journal.store.record(port, data);
        if self.journal.store.complete() && port == 0xffff {
            log::info!("journal: every record in (nation {})", self.journal.store.nation);
        }
    }
}

/// The journal's name files, read on their own thread (the ~26 files take seconds on the console).
pub(super) fn preload(index: Arc<dat::DatIndex>) -> std::sync::mpsc::Receiver<Logs> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("journal".into()).stack_size(256 << 10).spawn(move || {
        super::super::sys::pin("journal", 0b110);
        let t = Instant::now();
        let logs = Logs::load(&index);
        log::info!("journal files read in {:.2?}", t.elapsed());
        let _ = tx.send(logs);
    });
    rx
}

/// client/quests.rs has (FUN_102333f0): bit `n` of the area's current or completed record; numbers above 1000 are the
/// Mog Garden quests at bits 39..45 / 47..49 of area 9.
fn has(s: &journal::Store, area: usize, n: u32, done: bool) -> bool {
    let (area, n) = match n {
        0..=255 => (area, n as usize),
        1039..=1045 | 1047..=1049 => (9, n as usize - 1000),
        _ => return false,
    };
    let words = if done { &s.completed[area] } else { &s.current[area] };
    words[n / 32] >> (n % 32) & 1 != 0
}

/// client/quests.rs area_on (DAT_10386998): areas 5..10 need Zilart, ToAU, WotG, Abyssea (any of 8..10), Adoulin.
fn area_on(enabled: u32, area: usize) -> bool {
    match area {
        5 => enabled & 2 != 0,
        6 => enabled & 8 != 0,
        7 => enabled & 0x10 != 0,
        8 => enabled & 0x700 != 0,
        9 | 10 => enabled & 0x800 != 0,
        _ => true,
    }
}

/// Words into lines of at most `width` characters.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut v = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            if !line.is_empty() && line.len() + 1 + word.len() > width {
                v.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        v.push(line);
    }
    v
}
