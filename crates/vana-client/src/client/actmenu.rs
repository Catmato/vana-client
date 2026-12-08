//! The action menu's rules (FUN_10127790 / FUN_1012af30 / FUN_1012b2d0): the command layouts and which commands
//! show for what is known of the target and us. Shared by the desktop (client/combat.rs) and the Vita (vita/actions.rs).

/// Command layouts at FFXiMain 0x10363648 (13 bytes each, 0x1c ends).
pub const LAYOUTS: [&[u8]; 8] = [
    &[4, 8, 7, 0x19, 9, 0xc, 0xd, 0x16, 0x18],
    &[4, 0xe, 0xc, 0xf],
    &[4, 8, 7, 0x19, 9, 0x13, 0x10, 0xc, 0x16, 0x18, 0x1b, 0xa],
    &[4, 0xe, 0x10, 0xc, 0xf, 0x1b, 0xa],
    &[1, 8, 7, 0x19, 9, 0xc, 0x16, 0x18, 0xb],
    &[0x15, 0xe, 0xc, 0xb],
    &[0x12, 8, 7, 0x19, 9, 3, 0xc, 0x18, 0xb],
    &[6, 8, 7, 0x19, 9, 0x14, 0x11, 0xc, 0x1a],
];

pub mod cmd {
    pub const ATTACK: u8 = 1;
    pub const TALK: u8 = 6;
    pub const ITEMS: u8 = 9;
    pub const DISENGAGE: u8 = 3;
    pub const CHAT: u8 = 4;
    pub const TELL: u8 = 5;
    pub const CHECK: u8 = 0xb;
    pub const SWITCH_TARGET: u8 = 0x12;
    pub const CALL_HELP: u8 = 2;
    pub const MAGIC: u8 = 8;
    pub const TREASURE: u8 = 0xc;
    pub const TRADE_NPC: u8 = 0x14;
    pub const TRADE: u8 = 0x13;
    pub const RELEASE: u8 = 0x1a;
}

/// What FUN_1012af30's tests read about the target and us.
#[derive(Default)]
pub struct Facts {
    pub target: Option<u32>,
    /// The target is us.
    pub me: bool,
    /// The riding layouts' flag (FUN_1012b4b0 passes it to FUN_1012b2d0).
    pub riding: bool,
    /// FUN_1008e150 on the target.
    pub ally: bool,
    /// +0x1d0 bit 8: a player owns the target (pet, trust, fellow).
    pub owned: bool,
    /// FUN_101cc550: the target is our adventuring fellow (our +0x2a0), and it is not engaged (+0x170).
    pub fellow: bool,
    /// +0x124 bits 20 / 21 (0x00D flags1 bit 11 seeking party, flags2 bit 31 auto-party).
    pub invitable: bool,
    /// +0x140 bit 3 (0x00D flags3 bit 1): recruiting party members.
    pub recruiting: bool,
    /// FUN_1012aed0: one of our trusts.
    pub our_trust: bool,
    /// FUN_1013eff0: the treasure pool holds items.
    pub treasure: bool,
    /// Our team byte (+0x1ff).
    pub team: u8,
    /// FUN_10177730 (water ahead) outside zone 0xd3 (FUN_101cc320).
    pub water: bool,
    /// We are mounted (FUN_100956a0: status 0x55).
    pub mounted: bool,
    /// FUN_10201f00: our party is us and trusts only.
    pub trusts_only: bool,
}

/// FUN_101cc350(conflict, ballista): we are on a team (+0x1d0 bit 10: 2..99), Belligerency's 8 / 9 only with
/// `conflict` off, the Ballista sides 0x28..0x2b only with `ballista` off.
pub fn on_team(team: u8, conflict: bool, ballista: bool) -> bool {
    (2..=99).contains(&team) && !(conflict && matches!(team, 8 | 9)) && !(ballista && matches!(team, 0x28..=0x2b))
}

/// FUN_1012af30: whether command `c` shows, and as which command.
pub fn shown(f: &Facts, c: u8) -> Option<u8> {
    let npc = f.target.is_some_and(|t| t >> 24 == 1);
    match c {
        // Case 0: Disengage (Call for help while toggled: current_items).
        // Case 1: Chat; Tell on a target that is not an NPC; none on an NPC.
        cmd::CHAT if npc => None,
        cmd::CHAT if f.target.is_some() => Some(cmd::TELL),
        // Case 2: Talk, Disband and NPC Trade on our adventuring fellow while it is not engaged.
        cmd::TALK | 0x11 | cmd::TRADE_NPC => f.fellow.then_some(c),
        // Case 3: the player layouts' Check; on us, none while riding and Fish where we could fish; not on an ally.
        0xa => match f.target {
            None => Some(c),
            Some(_) if f.me && f.riding => None,
            Some(_) if f.me && f.water => Some(0xd),
            Some(_) => (!f.ally).then_some(c),
        },
        // Case 4: Check on a target that no player owns and is not an ally.
        cmd::CHECK => (f.target.is_some() && !f.owned && !f.ally).then_some(c),
        // Case 5: Treasure while the pool holds items, not on a team (Ballista's count).
        cmd::TREASURE => (f.treasure && !on_team(f.team, true, false)).then_some(c),
        // Case 6: Fish where we could fish, not on a team.
        0xd => (f.water && !on_team(f.team, false, false)).then_some(c),
        // Case 7: Dig, not mounted (its zone and ground tests are not done).
        0xe => (!f.mounted).then_some(c),
        // Case 8: Invite a player other than us who seeks a party, unless ours is us and trusts.
        0x10 => (!f.trusts_only && f.target.is_some() && !f.me && f.invitable).then_some(c),
        // Case 9: player Trade, not on a team.
        cmd::TRADE => (f.target.is_some() && !npc && !on_team(f.team, false, false)).then_some(c),
        // Cases 10 / 11: Quarry / Scout / Sprint on a Conflict team (Sprint becomes Scout with Petra: not parsed).
        0x16..=0x18 => on_team(f.team, true, true).then_some(c),
        // Case 12: Release on our trust.
        cmd::RELEASE => f.our_trust.then_some(c),
        // Case 13: Request to join a target that is recruiting.
        0x1b => (f.target.is_some() && f.recruiting).then_some(c),
        _ => Some(c),
    }
}

/// The commands of a layout (0..8) for a target id, with nothing else known about it.
pub fn menu_items(layout: usize, target: Option<u32>) -> Vec<u8> {
    let f = Facts { target, riding: layout & 1 == 1 && layout != 7, ..Facts::default() };
    menu_rows(layout, &f)
}

pub fn menu_rows(layout: usize, f: &Facts) -> Vec<u8> {
    LAYOUTS[layout.min(7)].iter().filter_map(|&c| shown(f, c)).collect()
}
