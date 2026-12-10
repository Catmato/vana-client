//! Packet payloads the network thread (net.rs) parses and hands to the windows: here, apart from the windows, so a
//! build without the desktop UI (the Vita's) has the network thread whole. Each window's module re-exports its own.
// ---- from post.rs ----
/// A box slot (FUN_100f80f0's 0x48-byte record): Stat, To / From, OpponentPBoxNo (AH gil: item id and sold count),
/// ItemNo (0xffff gil), Stack, extdata.
#[derive(Clone, Debug, Default)]
pub struct Slot {
    pub stat: u32,
    pub name: String,
    pub work_no: u32,
    pub item: u16,
    pub stack: u32,
    pub ext: [u8; 24],
}

/// s2c 0x04B: Command @4, BoxNo @5, PostWorkNo @6, Result @0xc, ResParam1..3 @0xd, the slot from @0x10.
#[derive(Clone, Debug)]
pub struct Pbx {
    pub cmd: u8,
    pub box_no: i8,
    pub post: i8,
    pub result: i8,
    pub res: [i8; 3],
    pub slot: Slot,
}

// ---- from moogle.rs ----
/// s2c 0x01B: the jobs we have (bit n = job n), each job's level, and whether a support job is unlocked.
#[derive(Clone, Copy, Debug)]
pub struct JobInfo {
    /// @8 / @0xb: the main and support job (s2c 0x044 is kept only for these, FUN_100f1050).
    pub main: u8,
    pub sub: u8,
    pub flags: u32,
    pub levels: [u8; 24],
    pub sub_ok: bool,
    /// Encumbered equipment slots (low 16 bits) and stat debilitations (player +0x40df0, s2c 0x01B @0x60).
    pub encumbrance: u32,
    /// @0x64 can_thumbs_up_mentor (player +0x40dea: 1..3 let charlnk thumb up a ranked mentor).
    pub thumbs: u8,
    /// @0x65 mentor, @0x66 mastery rank, @0x68 the jobs with a master level (bit n), @0x6c + n their levels.
    pub mentor: u8,
    pub mastery: u8,
    pub ml_jobs: u32,
    pub ml_levels: [u8; 24],
}

// ---- from items.rs ----
/// s2c 0x061 (GP_SERV_COMMAND_CLISTATUS) fields the status panel shows.
#[derive(Clone, Debug, Default)]
pub struct CharStats {
    pub hp_max: u32,
    pub mp_max: u32,
    pub main: (u8, u8),
    pub sub: (u8, u8),
    pub base: [i32; 7],
    pub adj: [i32; 7],
    pub atk: i32,
    pub def: i32,
    pub elem: [i32; 8],
    pub su: u8,
    pub ilvl: u8,
    /// u32 @0x58 (faction bits 0..4, rank, points; FUN_100994a0) and @0x60 (bit 0: in the Unity chat, FUN_100a3680).
    pub unity: u32,
    pub unity_flag: u32,
    /// u32 @0x5c: the Unity evaluation, this week (low u16) and the previous one (high u16).
    pub unity_eval: u32,
    /// EXP / to the next level (u16 @0x10 / @0x12), title @0x44, rank @0x46, rank points @0x48, home point zone @0x4a,
    /// nation @0x50; master level @0x65, its flags @0x66 (bit 0 unlocked), exemplar points @0x68 / next @0x6c.
    pub exp: (u16, u16),
    pub title: u16,
    pub rank: u16,
    pub rank_points: u16,
    pub home: u16,
    pub nation: u8,
    pub ml: (u8, u8),
    pub ml_exp: (u32, u32),
}

// ---- from fishing.rs ----
/// s2c 0x115 (LAB_1009fd30), packet offsets 4..0x17.
#[derive(Clone, Copy, Debug)]
pub struct FishParams {
    pub stamina: u16,
    pub delay: u16,
    pub regen: u16,
    pub moves: u16,
    pub damage: u16,
    pub heal: u16,
    pub time: u16,
    pub sense: u8,
    pub special: u32,
}

// ---- from aepoints.rs ----
/// s2c 0x08E (FUN_100e5140): the points, the upgrades and the next costs by attribute id.
#[derive(Clone, Copy, Debug)]
pub struct AeData {
    pub points: u16,
    pub upgrades: [u8; 32],
    pub costs: [u16; 32],
}

// ---- from synth.rs ----
/// s2c 0x06F / 0x070: Result @4, Grade @5, Count @6, ItemNo @8, BreakNo[8] @0xa; 0x070 the name @0x1e.
#[derive(Clone, Debug)]
pub struct Answer {
    pub result: u8,
    pub grade: i8,
    pub count: u8,
    pub item: u16,
    pub breaks: [u16; 8],
    pub name: String,
    /// 0x06F CrystalNo @0x22, MaterialNo[8] @0x24.
    pub crystal: u16,
    pub materials: [u16; 8],
}

// ---- from auction.rs ----
/// One parcel slot (S+0x2cc8c + 0x28 k): a listing or a bid, as the server last sent it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parcel {
    pub stat: u8,
    pub name: String,
    pub item: u16,
    pub qty: u8,
    pub cat: u8,
    pub price: u32,
    pub market: u32,
    pub lot: u32,
    pub time: u32,
}

/// s2c 0x04C (and the c2s 0x04E layout): command, slot, result, status, the parameters and the parcel.
#[derive(Clone, Debug, Default)]
pub struct AucPacket {
    pub cmd: u8,
    pub slot: i8,
    pub result: u8,
    #[allow(dead_code)] // format field, not read
    pub status: i8,
    pub p8: u32,
    pub pc: u16,
    pub pe: u16,
    pub p10: u32,
    pub parcel: Parcel,
}

impl AucPacket {
    /// From the packet bytes (offsets with the header).
    pub fn parse(p: &[u8]) -> Self {
        let b = |o: usize| p.get(o).copied().unwrap_or(0);
        let w = |o: usize| u16::from_le_bytes([b(o), b(o + 1)]);
        let d = |o: usize| u32::from_le_bytes([b(o), b(o + 1), b(o + 2), b(o + 3)]);
        let name: String = (0x18..0x28).map(b).take_while(|&c| c != 0).map(|c| c as char).collect();
        AucPacket {
            cmd: b(4),
            slot: b(5) as i8,
            result: b(6),
            status: b(7) as i8,
            p8: d(8),
            pc: w(0xc),
            pe: w(0xe),
            p10: d(0x10),
            parcel: Parcel {
                stat: b(0x14),
                name,
                item: w(0x28),
                qty: b(0x2a),
                cat: b(0x2b),
                price: d(0x2c),
                market: d(0x30),
                lot: d(0x34),
                time: d(0x38),
            },
        }
    }
}

// ---- from celestite.rs (its window's methods stay there) ----
/// s2c 0x08F (FUN_100e5290): 0x2b dwords to session +0x2d67c. The first eight are the owned bits (FUN_10118110: bit
/// n = celestite n), then seven 0x14-byte records by set number (FUN_10117b10: set 0..5 is record 1..6, record 0
/// is never read): ten slot bytes (FUN_10117a90: 0 a closed slot, else its label) and the ten celestites worn
/// (FUN_10117a30).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CelData {
    pub owned: [u32; 8],
    pub sets: [[u8; 20]; 7],
}

impl CelData {
    /// The packet from its header on (0xb0 bytes).
    pub fn parse(p: &[u8]) -> Option<Self> {
        let b = p.get(4..0xb0)?;
        Some(Self {
            owned: std::array::from_fn(|i| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())),
            sets: std::array::from_fn(|s| b[0x20 + 0x14 * s..0x34 + 0x14 * s].try_into().unwrap()),
        })
    }
}

// ---- from event.rs ----
/// LSB's event Mode bits (`EVENT_MODE`), as FUN_100aeea0 and the packet handlers read them.
pub mod mode {
    /// FUN_100983f0: with it a bound player's c2s 0x015 still goes out, carrying the event body's place.
    pub const SEND_POSITION: u32 = 0x04;
    pub const NO_PARTICIPANT_ANIM: u32 = 0x20;
    pub const NO_DIALOGUE: u32 = 0x40;
    pub const NO_IDLE_WAIT: u32 = 0x100;
    pub const NO_BATTLE_ANIM: u32 = 0x400;
    pub const NO_MAGIC_ANIM: u32 = 0x800;
    pub const ALLOW_OWN_ACTION: u32 = 0x1000;
    /// Set by the 0x032 / 0x033 / 0x034 handlers; a 0x052 mode 0 does nothing while it holds.
    pub const PACKET_START: u32 = 0x2000;
    pub const GROUND_SNAP_ON_END: u32 = 0x8000;
}

// ---- from textcmd.rs ----
/// FUN_1007fcc0's command ids: the emotes (number = (id + 0x5e) & 0xff).
pub fn is_emote(c: u16) -> bool {
    matches!(c, 0xa2..=0xc8 | 0xcd | 0xce | 0xe3..=0xe6 | 0xeb | 0xec | 0x102)
}

/// c2s 0x05D {u32 id, u16 ActIndex, u8 emote, u8 mode, u16 param}.
pub fn emote_body(target: u32, index: u16, number: u8, mode: u8, param: u16) -> Vec<u8> {
    let mut b = vec![0u8; 12];
    b[0..4].copy_from_slice(&target.to_le_bytes());
    b[4..6].copy_from_slice(&index.to_le_bytes());
    (b[6], b[7]) = (number, mode);
    b[8..10].copy_from_slice(&param.to_le_bytes());
    b
}

/// FUN_100ed650: the 6-bit name (MSB first): 0x3f or past 0x34 ends it, 0x3e is a space, 0..26 '`'..'z', 27..52
/// 'A'..'Z'; 20 characters at most.
pub fn ls_name(b: &[u8]) -> String {
    let at = |i: usize| b.get(i).copied().unwrap_or(0) as u16;
    let mut out = String::new();
    if at(0) == 0 {
        return out;
    }
    for k in 0..20 {
        let bit = k * 6;
        let v = ((at(bit / 8) << 8 | at(bit / 8 + 1)) >> (10 - bit % 8)) & 0x3f;
        out.push(match v {
            0x3e => ' ',
            0..=0x1a => (v as u8 + 0x60) as char,
            0x1b..=0x34 => (v as u8 + 0x26) as char,
            _ => break,
        });
    }
    out
}
