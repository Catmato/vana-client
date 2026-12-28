//! The action menu (FUN_10127790): the retail command window on a target, its rows from the shared rules
//! (client/actmenu.rs), and the lists it opens: Magic by type (magselec), Abilities by type (abiselec: Job Abilities,
//! Weapon Skills, Pet Commands) and Trust, as client/magic.rs builds them. Rows are drawn as text (retail's are
//! sprites); the list order is by id (retail's follows mix.dat / aix.dat, not read here).

use crate::client::actmenu::{self, Facts, cmd};
use crate::dat::actions::Actions;
use crate::dat::names::NameSource;
use std::collections::HashMap;
use std::time::Instant;

/// One screen of the menu.
#[derive(Clone, Debug)]
pub enum Screen {
    /// The command rows (actmenu command ids).
    Commands(Vec<u8>),
    /// Magic (true) or ability (false) categories: spell types 1..8, ability types 1 / 3 / 2.
    Cats(bool, Vec<u16>),
    /// A list of spells (true: ids) or abilities (false: table indices) of a type.
    List(bool, u16, Vec<u16>),
    /// Who a spell (true) or ability `id` goes to (retail's sub-target cursor, <st>): the candidates' ids.
    Target(bool, u16, Vec<u32>),
}

pub struct Menu {
    /// The screens opened, each with its cursor; the last is shown.
    pub stack: Vec<(Screen, usize)>,
}

impl Menu {
    pub fn new(items: Vec<u8>) -> Menu {
        Menu { stack: vec![(Screen::Commands(items), 0)] }
    }

    pub fn top(&self) -> &(Screen, usize) {
        self.stack.last().unwrap()
    }

    pub fn cursor(&mut self) -> &mut usize {
        &mut self.stack.last_mut().unwrap().1
    }
}

/// What the lists and checks read of us.
pub struct Known<'a> {
    pub acts: &'a Actions,
    pub names: Option<&'a dyn NameSource>,
    /// s2c 0x0AA: one bit per spell id.
    pub spells: &'a [u8],
    /// s2c 0x0AC: one bit per ability table index (weapon skills, job abilities, pet commands).
    pub commands: &'a [u8],
    pub main: (u8, u8),
    pub sub: (u8, u8),
    /// (MP, TP).
    pub mp: u32,
    pub tp: u32,
    /// Our status (0x037): engaged 1, mounted 5 / 0x55...
    pub status: u8,
    pub pet: bool,
    /// Seconds left: spells by id, abilities by 0x119 timer id.
    pub spell_recast: &'a HashMap<u16, Instant>,
    pub ability_recast: &'a HashMap<u16, Instant>,
    /// 0x119 has come (FUN_1022c3a0: no castable list before it).
    pub recasts_seen: bool,
}

fn bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

fn left(map: &HashMap<u16, Instant>, id: u16) -> f32 {
    map.get(&id).map_or(0.0, |t| t.saturating_duration_since(Instant::now()).as_secs_f32())
}

impl Known<'_> {
    /// magic.rs magic_rows in cast mode: known spells of the type (0 every type) our jobs can cast now (by level;
    /// SCH / GEO main for flags 8 / 0x20); Trust (8) only when asked for.
    pub fn spell_rows(&self, ty: u16) -> Vec<u16> {
        if !self.recasts_seen {
            return Vec::new();
        }
        (0..self.spells.len() as u16 * 8)
            .filter(|&s| {
                let Some(r) = self.acts.spell(s) else { return false };
                bit(self.spells, s as usize)
                    && (if ty == 0 { r.kind != 8 } else { r.kind == ty })
                    && self.acts.can_cast(s, self.main, self.sub, 0)
                    && !(0x200..0x2e0).contains(&s)
                    && (r.flags & 8 == 0 || self.main.0 == 20)
                    && (r.flags & 0x20 == 0 || self.main.0 == 21)
            })
            .collect()
    }

    /// magic.rs ability_rows: known abilities (0x0AC bits by table index) of the type; pet commands with a pet.
    pub fn ability_rows(&self, ty: u16) -> Vec<u16> {
        if ty == 2 && !self.pet {
            return Vec::new();
        }
        (0..0x700u16)
            .filter(|&i| {
                bit(self.commands, i as usize)
                    && self.acts.abilities.get(i as usize).is_some_and(|a| a.id != 0 && a.kind as u16 == ty)
                    && self.named(i)
            })
            .collect()
    }

    /// magselec (FUN_1013f680): White, Black, Songs, Ninjutsu, Summoning, Blue, Geomancy, those with spells.
    pub fn magic_cats(&self) -> Vec<u16> {
        [1, 2, 5, 4, 3, 6, 7].into_iter().filter(|&t| !self.spell_rows(t).is_empty()).collect()
    }

    /// abiselec (FUN_1013f7f0): Job Abilities, Weapon Skills, Pet Commands, those with rows (Ranged Attack and Mounts
    /// are not here yet).
    pub fn ability_cats(&self) -> Vec<u16> {
        [1, 3, 2].into_iter().filter(|&t| !self.ability_rows(t).is_empty()).collect()
    }

    /// magic.rs status_check: the group 7 line our status refuses any action with.
    pub fn status_check(&self) -> Option<usize> {
        match self.status {
            6 => Some(0x4d),
            5 | 0x55 => Some(0x4b),
            0x21 | 7 => Some(0x51),
            0x2f | 0x3f..=0x53 => Some(0xa0),
            _ => None,
        }
    }

    /// magic.rs magic_check (without effects and blue magic): the group 7 line refusing a spell.
    pub fn spell_check(&self, s: u16) -> Option<usize> {
        if let Some(m) = self.status_check() {
            return Some(m);
        }
        if left(self.spell_recast, s) > 0.0 {
            return Some(if (0x380..0x400).contains(&s) { 0xbf } else { 0x59 });
        }
        let r = self.acts.spell(s)?;
        if self.mp < r.mp as u32 {
            return Some(0x58);
        }
        None
    }

    /// magic.rs ability_check (without effects): weapon skills engaged with 1000 TP; a running timer; a TP cost.
    pub fn ability_check(&self, i: u16) -> Option<usize> {
        let a = self.acts.abilities.get(i as usize)?;
        if let Some(m) = self.status_check() {
            return Some(m);
        }
        if a.kind == 3 {
            if self.status != 1 {
                return Some(0x52);
            }
            if self.tp < 1000 {
                return Some(0x5f);
            }
            return None;
        }
        if a.timer != 900 && left(self.ability_recast, a.timer) > 0.0 {
            return Some(0x5c);
        }
        if a.tp != 255 && self.tp < a.tp as u32 {
            return Some(0x5f);
        }
        if a.kind == 1 && a.cost > 0 && self.mp < a.cost as u32 && a.sub == 0 {
            return Some(0x58);
        }
        None
    }

    /// Not one of the table's unused records (named "." or nothing).
    fn named(&self, i: u16) -> bool {
        let id = self.acts.abilities.get(i as usize).map_or(i, |a| a.id);
        self.names.is_none_or(|n| n.ability(id as u32).is_some_and(|t| !t.trim().is_empty() && t.trim() != "."))
    }

    pub fn spell_name(&self, s: u16) -> String {
        self.names.and_then(|n| n.spell(s as u32)).unwrap_or_else(|| format!("Spell {s}"))
    }

    pub fn ability_name(&self, i: u16) -> String {
        let id = self.acts.abilities.get(i as usize).map_or(i, |a| a.id);
        self.names.and_then(|n| n.ability(id as u32)).unwrap_or_else(|| format!("Ability {i}"))
    }

    /// A list row: its text and whether it can be used now.
    pub fn row(&self, spells: bool, id: u16) -> (String, bool) {
        if spells {
            let mp = self.acts.spell(id).map_or(0, |r| r.mp);
            let t = left(self.spell_recast, id);
            let wait = if t > 0.0 { format!("  [{}]", clock(t)) } else { String::new() };
            (format!("{}  {mp} MP{wait}", self.spell_name(id)), self.spell_check(id).is_none())
        } else {
            let a = &self.acts.abilities[id as usize];
            let mut text = self.ability_name(id);
            if a.sub != 0 {
                text.push_str("  >");
            } else if a.kind == 3 {
                text.push_str("  1000 TP");
            } else if a.tp != 255 && a.tp > 0 {
                text.push_str(&format!("  {} TP", a.tp));
            }
            let t = if a.timer != 900 { left(self.ability_recast, a.timer) } else { 0.0 };
            if t > 0.0 {
                text.push_str(&format!("  [{}]", clock(t)));
            }
            (text, self.ability_check(id).is_none())
        }
    }

    /// The rows of a sub-list (a row with +0xe set opens the abilities of that type: rolls, runes, blood pacts).
    pub fn sub_rows(&self, ty: u8) -> Vec<u16> {
        (0..0x700u16)
            .filter(|&i| {
                self.acts.abilities.get(i as usize).is_some_and(|a| a.id != 0 && a.kind == ty)
                    && bit(self.commands, i as usize)
                    && self.named(i)
            })
            .collect()
    }
}

/// Seconds as m:ss.
fn clock(t: f32) -> String {
    let s = t.ceil() as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

/// What the action menu knows of its target (combat.rs layout / facts, from what the Vita tracks).
pub struct TargetInfo {
    pub id: Option<u32>,
    pub me: bool,
    /// A monster (combat.rs: target::hostile).
    pub hostile: bool,
    /// An NPC that is not a monster.
    pub npc: bool,
    /// A trust (0x00E mark), and one of ours (in our party: trusts are their caller's, the leader's).
    pub trust: bool,
    pub our_trust: bool,
}

/// combat.rs layout (FUN_1012b4b0): engaged 6; by the target, hostile 4, an NPC 0, us or a player 2, none 0; riding the
/// odd one.
pub fn layout(t: &TargetInfo, status: u8) -> usize {
    // A trust: the owned-character layout 7 (combat.rs layout's charm branch, ahead of the engaged test).
    if t.trust && !t.me {
        return 7;
    }
    if status == 1 {
        return 6;
    }
    let base = match t.id {
        None => 0,
        Some(_) if t.me => 2,
        Some(_) if t.hostile => 4,
        Some(_) if t.npc => 0,
        Some(_) => 2,
    };
    if matches!(status, 5 | 0x55) { base + 1 } else { base }
}

/// The command rows now (actmenu::menu_rows with what is known; ally, ownership and teams are not tracked here).
pub fn commands(t: &TargetInfo, status: u8) -> Vec<u8> {
    let l = layout(t, status);
    let f = Facts {
        target: t.id,
        me: t.me,
        riding: l & 1 == 1 && l != 7,
        mounted: status == 0x55,
        owned: t.trust,
        our_trust: t.our_trust,
        ..Facts::default()
    };
    actmenu::menu_rows(l, &f)
}

/// A command's name (the desktop draws sprites; these are its palette's and the PS2 manual's words).
pub fn command_name(c: u8) -> &'static str {
    match c {
        cmd::ATTACK => "Attack",
        cmd::CALL_HELP => "Call for Help",
        cmd::DISENGAGE => "Disengage",
        cmd::CHAT => "Chat",
        cmd::TELL => "Tell",
        cmd::TALK => "Talk",
        7 => "Abilities",
        cmd::MAGIC => "Magic",
        cmd::ITEMS => "Items",
        0xa | cmd::CHECK => "Check",
        cmd::TREASURE => "Treasure",
        0xd => "Fish",
        0xe => "Dig",
        0xf => "Dismount",
        0x10 => "Invite",
        0x11 => "Disband",
        cmd::SWITCH_TARGET => "Switch Target",
        cmd::TRADE | cmd::TRADE_NPC => "Trade",
        0x16 => "Quarry",
        0x17 => "Scout",
        0x18 => "Sprint",
        0x19 => "Trust",
        cmd::RELEASE => "Release",
        0x1b => "Request",
        _ => "?",
    }
}

/// The commands the Vita carries out; the others show dimmed.
pub fn command_done(c: u8) -> bool {
    matches!(
        c,
        cmd::ATTACK
            | cmd::DISENGAGE
            | 7
            | cmd::MAGIC
            | 0xa
            | cmd::CHECK
            | cmd::SWITCH_TARGET
            | 0x19
            | 0xf
            | cmd::RELEASE
            | cmd::TRADE
    )
}

pub fn magic_type_name(ty: u16) -> &'static str {
    match ty {
        1 => "White Magic",
        2 => "Black Magic",
        3 => "Summoning Magic",
        4 => "Ninjutsu",
        5 => "Songs",
        6 => "Blue Magic",
        7 => "Geomancy",
        8 => "Trust",
        _ => "Magic",
    }
}

pub fn ability_type_name(ty: u16) -> &'static str {
    match ty {
        1 => "Job Abilities",
        2 => "Pet Commands",
        3 => "Weapon Skills",
        _ => "Abilities",
    }
}

/// Who a spell or ability may go to (retail's sub-target cursor over the valid ones; ours offers the current target
/// and us): valid target bits 1 self, 2 player, 4 party, 8 alliance, 0x10 PC, 0x20 enemy, 0x40 NPC. The target first;
/// empty when it needs a target we do not have.
pub fn candidates(bits: u16, t: &TargetInfo, me: u32) -> Vec<u32> {
    let mut v = Vec::new();
    match t.id {
        Some(id) if t.hostile && bits & 0x20 != 0 => v.push(id),
        Some(id) if !t.me && !t.hostile && !t.npc && bits & 0x1e != 0 => v.push(id),
        Some(id) if t.npc && bits & 0x40 != 0 => v.push(id),
        _ => {}
    }
    if bits & 1 != 0 {
        v.push(me);
    }
    v
}

/// c2s 0x01A {id, ActIndex, category, param} (textcmd.rs act).
pub fn act_body(target: u32, index: u16, category: u16, param: u32) -> Vec<u8> {
    let mut body = crate::client::net::action_body(target, index, category);
    body[8..12].copy_from_slice(&param.to_le_bytes());
    body
}
