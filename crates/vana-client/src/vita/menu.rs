//! The START menu: retail's main menu (Commands / Social pages in retail's order; Region Info, View House, Macro
//! Palette and Help Desk are greyed, not on the Vita yet) and its first row, the debug menu: typing a line (the
//! system keyboard), lines sent before, GM commands (LSB's server/scripts/commands, sent as say lines starting with
//! '!'), warps, test spots, scripts, forced weather / time, test settings, the home point, /logout, and the raise
//! offer.

/// The zones the warp page offers (`!zone <id>`): towns with interiors, big outdoor zones (memory), the caves that once
/// ran the heap out (run 012), the budget pass's heavy ones (the most collision, the biggest crowds; user request
/// 2026-12-07: typing is slow), and GM Home. LSB lands at the zone's listed spot, else (0, 0, 0).
const WARPS: &[u16] = &[
    235, // Bastok Markets
    230, // Southern San d'Oria
    241, // Windurst Woods
    246, // Port Jeuno
    243, // Ru'Lude Gardens
    248, // Selbina
    252, // Norg
    26,  // Tavnazian Safehold
    50,  // Aht Urhgan Whitegate
    256, // Western Adoulin
    87,  // Bastok Markets [S]
    100, // West Ronfaure
    103, // Valkurm Dunes
    104, // Jugner Forest
    105, // Batallia Downs
    108, // Konschtat Highlands
    123, // Yuhtunga Jungle
    143, // Palborough Mines
    208, // Quicksand Caves
    245, // Lower Jeuno (crowds)
    125, // Western Altepa Desert (810k collision triangles)
    9,   // Pso'Xja (831k)
    34,  // Grand Palace of Hu'Xzoi (1.21 M)
    35,  // The Garden of Ru'Hmet (1.52 M, the most)
    196, // Gusgen Mines
    121, // The Sanctuary of Zi'Tah
    177, // Ve'Lugannon Palace (1.29 M)
    270, // Cirdas Caverns (1.22 M)
    274, // Outer Ra'Kaznar (1.01 M)
    210, // GM Home
];

/// The most lines kept in the history (ux0:data/vana-client/history.txt).
pub const HISTORY: usize = 15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    /// Player trade (vita/trade.rs): our offer (the panel beside it shows theirs), the inventory for slot k, the
    /// count of a stack (slot, inventory slot).
    Trade,
    TradePick(u8),
    TradeCount(u8, u8),
    /// NPC shops (vita/shop.rs): Buy / Sell, the stock, the inventory, how many (sell?, stock index or inventory slot).
    Shop,
    ShopBuy,
    ShopSell,
    ShopCount(bool, u8),
    /// A guild shop (vita/guild.rs): Buy / Sell, its stock, what it buys, our stacks of one item, how many.
    Guild,
    GuildBuy,
    GuildSell,
    GuildSellPick(u16),
    GuildCount(bool, u8),
    /// Synthesis (vita/synth.rs): our crystals, the window (crystal + 8 slots), slot k's inventory, how many of a
    /// stack (slot, inventory slot).
    /// Missions and Quests (vita/journal.rs): the logs, one log (its index), the quest areas, one area, an entry's
    /// description (quest?, log or area, entry).
    Missions,
    MissionLog(u8),
    Quests,
    QuestArea(u8),
    JournalDesc(bool, u8, u16),
    /// Search (vita/search.rs): what to look for, the players found, one of them.
    Search,
    SearchResults,
    SearchPerson(u16),
    /// Set Bazaar's price list (vita/bazaar.rs).
    Bazaar,
    /// The Linkshell menu (vita/linkshell.rs): the shells, one shell's choices (bag, slot), "take off the worn one?"
    /// (linkshell n, bag, slot), "drop it?" (bag, slot, stage: a holder asks twice).
    Linkshell,
    LinkshellSub(u8, u8),
    LinkshellSwitch(u8, u8, u8),
    LinkshellDrop(u8, u8, u8),
    /// Set Bazaar's "put it up at this price?" (inventory slot, price): retail's shopsell, the cursor on No.
    BazaarConfirm(u8, u32),
    /// The Items list's Sort menu (TRIANGLE; vita/itemsort.rs) and Auto sort's Yes / No.
    ItemSort,
    ItemSortAsk,
    ItemSortManual,
    RecycleBin,
    SynthCrystal,
    Synth,
    SynthPick(u8),
    SynthCount(u8, u8),
    /// Retail's main menu (START): page 1 the commands, page 2 the rest (FUN_10140400 / FUN_1014e7b0's children).
    Commands,
    Social,
    /// Status (persona / statcom2): drawn as a panel, its rows are lines (World::status_lines, World::draw_menu).
    Status,
    /// Config: the Vita's own settings, in Graphics (weather effects, near effects, scene resolution), UI (damage
    /// numbers, party member icons, Auto-sort, Sort type) and Sound (volumes, the tell's sound).
    Config,
    /// Config's retail pages (vita/retailcfg.rs PAGES index) and the Vita's own settings (Graphics / UI / Sound).
    Retail(u8),
    ConfigVita,
    /// Items (the inventory), Equipment (the 16 slots), what can go in one slot, Key Items: rows built by the world.
    Items,
    Equipment,
    EquipFor(u8),
    /// Key Items (retail's evitem, client/keyitems.rs): the categories, one category's key items, "Examine?" on a new
    /// one, a description.
    KeyItems,
    KeyCat(u8),
    KeyAsk(u16),
    KeyDesc(u16),
    /// An Items row's sub-menu (client/items.rs iuse: Use, Drop) for (container, index).
    ItemSub(u8, u8),
    /// "Really dispose of the X?" for (container, index); the Linkshell asks twice more (stage 1, 2).
    DropAsk(u8, u8, u8),
    /// Which of two full slots (ears, rings) the item in (container, index) goes to; the pair's first slot.
    EquipPick(u8, u8, u8),
    /// Communication: the keyboard, lines sent before, Emotes (a Motion checkbox first: "motion" = motion only),
    /// Job Emotes.
    Communication,
    Emotes,
    JobEmotes,
    /// The debug menu (the main menu's first row): the keyboard, GM commands, warps, forced weather and time, settings.
    Debug,
    Recent,
    Gm,
    Warp,
    /// Test spots (vita/spots.rs: the sweep's slow views).
    Spots,
    /// Lua scripts in ux0:data/vana-client/scripts (vita/script.rs).
    Scripts,
    /// Forcing the zone's weather on our side only (user request, for testing the weather's looks).
    Weather,
    /// Setting the time of day on our side only (user request, for testing the light).
    Time,
    /// s2c 0x0F9 type 1: someone offers a raise.
    Raise,
    /// Party (client/partymenu.rs, cut down): invite the target, leave, disband, remove a member, hand over the lead.
    /// The world builds its rows (World::party_rows).
    Party,
    PartyKick,
    PartyLeader,
    /// The alliance leader's lists: another party's leader, whose party leaves the alliance / who leads it next.
    AllianceKick,
    AllianceLeader,
    /// s2c 0x0DC: an invitation to a party (`alliance` false) or an alliance; the world builds the rows.
    Invite {
        alliance: bool,
    },
    /// The Mog House door with no exit bit (client/mod.rs open_mogdoor: Confirm::LeaveRoom); `city`: a nation's
    /// house, where the moogle asks.
    LeaveRoom {
        city: bool,
    },
}

/// What a row does.
#[derive(Clone, Debug)]
pub enum Item {
    /// The main menu's Trade: accept a request, else ask the target (vita/trade.rs trade_start).
    Trade,
    /// Trade page rows: slot 1..8 (pick an item / take it back), gil (the gil selector), OK, Cancel.
    TradeSlot(u8),
    TradeGil,
    TradeOk,
    TradeCancel,
    /// The inventory row for a slot (slot, inventory slot); TradeNo an Ex or worn item (grey).
    TradePut(u8, u8),
    TradeNo,
    /// The count page's row: offer that many.
    TradeCountOk,
    /// Shop rows: a stock row (false, index) or an inventory slot (true, slot); a greyed one; the count page's row.
    ShopRow(bool, u8),
    ShopNo,
    ShopCountOk,
    /// Guild shop: ask for a list (true: what it buys), a list row, one of our slots to sell, buy / sell now.
    GuildList(bool),
    GuildRow(bool, u8),
    GuildSlot(u8),
    GuildNo,
    GuildCountOk,
    /// Synthesis rows: a crystal (inventory slot), a material slot, an inventory slot for slot k, the count page's
    /// row, Synthesize, a greyed one.
    SynthCrystalPick(u8),
    SynthSlot(u8),
    SynthPut(u8, u8),
    SynthCountOk,
    SynthGo,
    SynthNo,
    /// The Map row (vita/map.rs): the map window.
    MapOpen,
    /// Missions / Quests rows (vita/journal.rs): open the list (quests?), a log, an area, an entry (quest?, log or
    /// area, entry).
    JournalOpen(bool),
    MissionLog(u8),
    QuestArea(u8),
    JournalEntry(bool, u8, u16),
    /// Search rows (vita/search.rs): this area, all areas, by name (the keyboard), a player found, a tell to them, a
    /// party invitation.
    SearchArea,
    SearchAll,
    SearchName,
    SearchRow(u16),
    SearchTell(u16),
    SearchInvite(u16),
    /// Set Bazaar (vita/bazaar.rs): open the price list (c2s 0x10B), price this inventory slot, a greyed row.
    BazaarOpen,
    BazaarSlot(u8),
    BazaarNo,
    /// Page::BazaarConfirm's Yes (send the price) and No (back to the list).
    BazaarYes,
    BazaarBack,
    /// Linkshell rows (vita/linkshell.rs): a shell (bag, slot), a greyed one, a refusal with why, ask for linkshell
    /// n's message, equip as n (0 unequip) the shell in (bag, slot), Yes over a worn one, create a pearl of n, drop
    /// Yes, back to the list.
    LsRow(u8, u8),
    LsNo(u8, u8),
    LsWhy(&'static str),
    LsMessage(u8),
    LsSet(u8, u8, u8),
    LsSwitchYes,
    LsPearl(u8),
    LsDropYes,
    LsCancel,
    /// Sort now / back (vita/itemsort.rs); the Config rows Auto-sort and Sort type (the setting to change to).
    SortNow,
    SortCancel,
    /// Manual sort: pick / move to this inventory slot.
    SortMove(u8),
    /// The Recycle Bin: take this slot back; or refused, with why.
    BinTake(u8),
    BinNo(u8, &'static str),
    AutoSort(bool),
    SortType(u8),
    /// Opens the keyboard.
    Type,
    /// Config > Mouse/Cam.: a stick camera sense (menu::STICK index) to change to (true: Inverted).
    StickCam(u8, bool),
    /// Config > Sound: the /tell notification sound on / off.
    TellSound(bool),
    /// Emotes: the Motion box (motion only).
    EmoteMotion(bool),
    Page(Page),
    /// A line to send as if typed.
    Send(String),
    HomePoint,
    Logout,
    Raise(bool),
    /// c2s 0x06E: invite (UniqueNo, ActIndex) into our party.
    PartyInvite(u32, u16),
    /// c2s 0x06F: leave the party.
    PartyLeave,
    /// c2s 0x070: break up the party (leader only).
    PartyDisband,
    /// c2s 0x071: remove the named member (leader only).
    PartyKick(String),
    /// c2s 0x077 change 0: the named member leads.
    PartyLeader(String),
    /// c2s 0x06E kind 5: invite (UniqueNo, ActIndex), another party's leader, into an alliance.
    AllianceInvite(u32, u16),
    /// c2s 0x06F kind 5: our party leaves the alliance (party leader).
    AllianceLeave,
    /// c2s 0x070 kind 5: break up the alliance (alliance leader).
    AllianceDisband,
    /// c2s 0x071 kind 5: the named party leader's party leaves the alliance (alliance leader).
    AllianceKick(String),
    /// c2s 0x077 kind 5, change 1: the named party leader leads the alliance.
    AllianceLeader(String),
    /// c2s 0x074: an invitation answered (true: join).
    Join(bool),
    /// Out of the Mog House to where we came in (0x05E 'zmrq' mode 0).
    LeaveRoom,
    Close,
    Disengage,
    /// Our weather forced to this number (LSB's xi.weather), None: the server's again.
    Weather(Option<u16>),
    /// Our clock set to this hour (and running on from it), None: the server's again.
    Time(Option<u16>),
    /// Weather effects level, an index into WEATHER_LEVELS (retail's Misc. setting 0x3b is on / off: density 1 / 0;
    /// the Vita adds 25 / 50 / 60 / 75% and Auto (by weather) for fill rate). The weather generators' particles only; the sky stays.
    WeatherFx(u8),
    /// Effect shells round the camera drawn at quarter resolution (render::effects::NEAR_LAYER).
    NearLayer(bool),
    /// Damage numbers over their targets (render::effects::DAMAGE_NUMBERS): the setting to change to.
    DamageNumbers(bool),
    /// Party members' status icons (PARTY_ICONS): the setting to change to.
    PartyIcons(u8),
    /// Effects behind walls left out (render::effects::WALL_CHECK) or drawn.
    WallCheck(bool),
    /// Threads the effects' element update runs on (render::effects::FX_THREADS).
    FxThreads(usize),
    /// First-person view on / off (a test view: level, along our facing when turned on or placed by the server).
    FirstPerson(bool),
    /// A test spot (vita/spots.rs SPOTS index).
    Spot(usize),
    /// Runs scripts/<name>.lua; stops the running script.
    RunScript(String),
    StopScript,
    /// Closes the remote control for the session (vita/remote.rs).
    RemoteOff,
    /// Scenery draws with shared buffers (render/vita/zone.rs SHARED_BUFFERS) or buffers set per draw (A/B test).
    SceneryShared(bool),
    /// Small static scenery merged into groups (render/vita/zone.rs MERGE) or drawn one by one (A/B test).
    SceneryMerge(bool),
    Overlays(bool),
    /// Characters drawn at most (world.rs CHAR_CAP; 0 = all).
    CharCap(usize),
    /// The effects budget (render/vita/effects.rs FX_BUDGET; 0 = none).
    FxBudget(usize),
    /// Scene resolution (SCENE_MODE): a fixed percent, or 1000 + Auto's lowest percent.
    SceneRes(u32),
    /// The music (true) or sound effects volume's slider: CROSS mutes / unmutes; while highlighted LEFT / RIGHT move it
    /// 10%, L / R 1% (World::menu_buttons).
    Volume(bool),
    /// Main menu rows that open what the action menu has: Magic (true) or Abilities (false) categories.
    Cats(bool),
    /// Current Time: the /clock line.
    Clock,
    /// Shutdown (retail /shutdown): out of the game, the app closes.
    Shutdown,
    /// A row of retail's menu not on the Vita yet (greyed; picking it says so).
    NotYet(&'static str),
    /// Config's retail rows (vita/retailcfg.rs): set an id to a value; a slider (LEFT / RIGHT); a greyed option
    /// (label, why).
    Cfg(u16, u32),
    CfgSlide(u16),
    NotVita(&'static str, &'static str),
    /// A line of a panel (Status), not a choice.
    Line,
    /// Use the item in (container, index).
    UseItem(u8, u8),
    /// Drop the item in (container, index): at once, or asked first (Ex / Rare / augmented / the Linkshell).
    DropItem(u8, u8),
    /// The drop question's Yes (container, index, stage).
    DropYes(u8, u8, u8),
    /// Equip the item in (container, index) from the Items list (ours, not retail's): its slot, the empty one of a
    /// pair, else a question.
    EquipFrom(u8, u8),
    /// A sub-menu row that can't be picked (greyed).
    Off,
    /// The page before (a question's No).
    Back,
    /// An item in (container, index) that is not used here (its description shows beside the list).
    Describe(u8, u8),
    /// A key item: its description (after "Examine?" when it is new).
    KeyItem(u32),
    /// "Examine?" answered yes: marked seen (c2s 0x064), then its description.
    MarkSeen(u16),
    /// Equipment slot `0` gets (container, index); index 0: take it off.
    Equip(u8, u8, u8),
}

/// The equipment slots' names (0x050 slot numbers).
pub const SLOTS: [&str; 16] = [
    "Main", "Sub", "Range", "Ammo", "Head", "Body", "Hands", "Legs", "Feet", "Neck", "Waist", "Ear 1", "Ear 2",
    "Ring 1", "Ring 2", "Back",
];

/// The main menu's rows (retail's order, English labels; the client reads them from its layout files): page 1 then
/// page 2.
pub const COMMANDS: [&str; 12] = [
    "Status",
    "Equipment",
    "Magic",
    "Items",
    "Abilities",
    "Party",
    "Trade",
    "Search",
    "Linkshell",
    "Synthesis",
    "Region Info",
    "Map",
];
pub const SOCIAL: [&str; 12] = [
    "Missions",
    "Quests",
    "Key Items",
    "View House",
    "Set Bazaar",
    "Macro Palette",
    "Config",
    "Help Desk",
    "Communication",
    "Current Time",
    "Shutdown",
    "Log out",
];

/// Whether a row can be picked (the greyed rows are not).
pub fn usable(item: &Item) -> bool {
    !matches!(
        item,
        Item::NotYet(_)
            | Item::NotVita(..)
            | Item::Line
            | Item::LsNo(..)
            | Item::LsWhy(_)
            | Item::BazaarNo
            | Item::TradeNo
            | Item::Off
            | Item::ShopNo
            | Item::SynthNo
            | Item::BinNo(..)
            | Item::GuildNo
    )
}

/// Every Vita setting (the debug menu's list): those on retail's pages too.
fn setting_rows(c: &Ctx, v: &mut Vec<(String, Item)>) {
    weather_rows(c, v);
    damage_rows(c, v);
    sort_rows(c, v);
    sound_volume_rows(c, v);
    vita_rows(c, v);
}

/// Config > PS Vita settings: what no retail page holds (near effects, scene resolution, party member icons, the
/// tell's sound).
fn vita_rows(c: &Ctx, v: &mut Vec<(String, Item)>) {
    let near = crate::render::effects::NEAR_LAYER.load(std::sync::atomic::Ordering::Relaxed);
    v.push((
        format!("Near effects at quarter resolution: {}", if near { "On" } else { "Off" }),
        Item::NearLayer(!near),
    ));
    let mode = SCENE_MODE.load(std::sync::atomic::Ordering::Relaxed);
    let next_mode = SCENE_MODES[(SCENE_MODES.iter().position(|&m| m == mode).unwrap_or(0) + 1) % SCENE_MODES.len()];
    v.push((
        format!(
            "Scene resolution: {}{}",
            scene_mode_text(mode),
            if mode >= 1000 { format!(" (now {}%)", c.scene_pct) } else { String::new() }
        ),
        Item::SceneRes(next_mode),
    ));
    let icons = PARTY_ICONS.load(std::sync::atomic::Ordering::Relaxed);
    v.push((
        format!("Party member icons: {}", PARTY_ICON_NAMES[icons as usize % 4]),
        Item::PartyIcons((icons + 1) % 4),
    ));
    v.push((
        format!("/tell notification sound: {}", if c.tell_sound { "On" } else { "Off" }),
        Item::TellSound(!c.tell_sound),
    ));
}

/// The weather effects row (Graphics; retail's Misc. weather 0x3b).
pub fn weather_rows(c: &Ctx, v: &mut Vec<(String, Item)>) {
    let lvl = (c.weather_fx as usize).min(WEATHER_LEVELS.len() - 1);
    v.push((
        format!("Weather effects: {}", level_name(lvl as u8, c.weather_auto)),
        Item::WeatherFx(((lvl + WEATHER_LEVELS.len() - 1) % WEATHER_LEVELS.len()) as u8),
    ));
}

/// The damage numbers row (UI; retail's Misc. damage display 0x13).
pub fn damage_rows(_: &Ctx, v: &mut Vec<(String, Item)>) {
    let dmg = crate::render::effects::DAMAGE_NUMBERS.load(std::sync::atomic::Ordering::Relaxed);
    v.push((format!("Damage numbers: {}", if dmg { "On" } else { "Off" }), Item::DamageNumbers(!dmg)));
}

/// Auto-sort and Sort type (UI; retail's Gameplay 0x9a / 0xca).
pub fn sort_rows(_: &Ctx, v: &mut Vec<(String, Item)>) {
    let auto = AUTO_SORT.load(std::sync::atomic::Ordering::Relaxed);
    v.push((format!("Auto-sort: {}", if auto { "On" } else { "Off" }), Item::AutoSort(!auto)));
    let ty = SORT_TYPE.load(std::sync::atomic::Ordering::Relaxed);
    v.push((format!("Sort type: {}", SORT_TYPE_NAMES[ty as usize % 2]), Item::SortType((ty + 1) % 2)));
}

/// The right stick's camera senses (settings.txt; world.rs turn_camera), true = Inverted: [third-person up / down,
/// left / right, first-person up / down, left / right]. Defaults: up / down Inverted (up raises the view, vita.txt's
/// invert_y 1), left / right Normal (user, 2027-01-02: the stick's behaviour before it had rows of its own).
pub static STICK: [std::sync::atomic::AtomicBool; 4] = [
    std::sync::atomic::AtomicBool::new(true),
    std::sync::atomic::AtomicBool::new(false),
    std::sync::atomic::AtomicBool::new(true),
    std::sync::atomic::AtomicBool::new(false),
];
pub const STICK_ROWS: [&str; 4] = [
    "Stick camera up / down",
    "Stick camera left / right",
    "Stick first-person up / down",
    "Stick first-person left / right",
];

/// Config > Mouse/Cam.: the right stick's rows for third person (`first` false) or first person (retail's pair
/// above each is the keyboard's).
fn stick_rows(first: bool, v: &mut Vec<(String, Item)>) {
    for i in if first { 2..4 } else { 0..2 } {
        let inv = STICK[i].load(std::sync::atomic::Ordering::Relaxed);
        v.push((
            format!("{}: {}", STICK_ROWS[i], if inv { "Inverted" } else { "Normal" }),
            Item::StickCam(i as u8, !inv),
        ));
    }
}

pub fn stick_cam_rows(_: &Ctx, v: &mut Vec<(String, Item)>) {
    stick_rows(false, v)
}

pub fn stick_fp_rows(_: &Ctx, v: &mut Vec<(String, Item)>) {
    stick_rows(true, v)
}

/// Config "Auto-sort" (retail 0x9a): the inventory sorts itself when it fills a slot (vita/itemsort.rs). Off by
/// default.
pub static AUTO_SORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Config "Sort type" (retail 0xca): 0 by category (the item record's key, then id), 1 identical items together.
pub static SORT_TYPE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub const SORT_TYPE_NAMES: [&str; 2] = ["By category", "Same items together"];

/// The volume rows, when there is sound output (Sound; retail's Gameplay 9 / 10).
pub fn sound_volume_rows(c: &Ctx, v: &mut Vec<(String, Item)>) {
    if let Some((m, e)) = c.volumes {
        v.push((slider("Music volume", m, c.muted.0), Item::Volume(true)));
        v.push((slider("Sound effects volume", e, c.muted.1), Item::Volume(false)));
    }
}

/// The checkbox rows' mark (user: "[•] Motion"). The HUD's text is Shift-JIS, which has no U+2022: its full-width
/// black circle, and a full-width space when clear so both are as wide.
fn checkbox(on: bool, label: &str) -> String {
    format!("[{}] {label}", if on { "\u{25cf}" } else { "\u{3000}" })
}

/// A volume row on two lines (draw_list_at: '\n' a new line, '\t' right-aligns the rest): the label with the
/// percent (or "Muted") at the right, then `[` ten boxes (filled per 10%, rounded; user: boxes over bars) `]` at the
/// right.
fn slider(label: &str, v: u8, muted: bool) -> String {
    let n = ((v.min(100) as usize) + 5) / 10;
    let cells = "\u{25a0}".repeat(n) + &"\u{25a1}".repeat(10 - n);
    let value = if muted { format!("Muted ({v}%)") } else { format!("{v}%") };
    format!("{label}\t{value}\n\t[{cells}]")
}

/// The weather effects levels: label, weather density (fx Effects::weather_density; negative = Auto: by weather,
/// `auto_density`). The last is the default.
pub const WEATHER_LEVELS: [(&str, f32); 7] =
    [("Off", 0.0), ("25%", 0.25), ("50%", 0.5), ("60%", 0.6), ("75%", 0.75), ("Full", 1.0), ("Auto", -1.0)];

/// The Auto level's density for a weather (LSB's xi.weather number), from the user's console tests at quarter
/// resolution (runs 063-065, 2026-12-09): rain / squall (and thunder, which rains) 75%, dust / sand storm 60%, the
/// rest (snow and blizzards held 60 fps at Full) Full.
pub fn auto_density(weather: u16) -> f32 {
    match weather {
        6 | 7 | 14 | 15 => 0.75,
        8 | 9 => 0.6,
        _ => 1.0,
    }
}

/// Weathers whose precipitation goes to the quarter-resolution layer (LSB's xi.weather number): fog, rain / squall,
/// dust / sand storm, wind / gales, snow / blizzards, thunder (rains). The layer has no scene depth, which is fine for
/// a screen of falling streaks but not for the few small weather-folder elements of other weathers: a clear night in
/// Windurst Walls drew a 3-pixel weather speck (flags 4) over the trees with it (console run 106 shots 15-20).
pub fn layer_weather(weather: u16) -> bool {
    matches!(weather, 3 | 6..=15)
}

/// The highest density Auto climbs to for a weather (user, console run 068: dust / sand storm at most 66%).
pub fn auto_max(weather: u16) -> f32 {
    match weather {
        8 | 9 => 0.66,
        _ => 1.0,
    }
}

/// A level's fixed density, None for Auto.
pub fn level_fixed(level: u8) -> Option<f32> {
    let d = WEATHER_LEVELS[(level as usize).min(WEATHER_LEVELS.len() - 1)].1;
    (d >= 0.0).then_some(d)
}

/// A level's name, Auto with the density it is at now.
pub fn level_name(level: u8, auto_now: f32) -> String {
    let (name, d) = WEATHER_LEVELS[(level as usize).min(WEATHER_LEVELS.len() - 1)];
    if d < 0.0 { format!("{name} ({:.0}%)", auto_now * 100.0) } else { name.to_string() }
}

/// The Auto level follows the frame rate (user request, 2026-12-09): it starts at `auto_density` for the weather,
/// and once a second, while precipitation is drawn, drops 15% when over a tenth of the frames missed 60 fps, and
/// climbs 5% (to `auto_max`) after 5 seconds without one slow frame (console run 068 on build 096: 10% at a fifth sat
/// at 54-57 fps; user: "more aggressive when lowering"). After a drop it waits 2 s for the fewer drops to show (old
/// particles live on), and the climb is capped just under the level that dropped for 60 s, doubled (to 4 minutes)
/// each time the retry after a cap fails again, so it does not climb back into the same stutter every few seconds.
/// Frames over 250 ms (loading, hitches) are not counted, and a slow frame counts only when the GPU made it late (its
/// end-of-frame wait over 15 ms): console run 069 cut Jugner's rain 90% -> 35% on CPU-side slow frames (combat
/// events, a screenshot save) while the GPU wait stayed ~9 ms.
/// The 3D scene's resolution (render::SCENE_SCALE, set each frame by the World): below 1000 a fixed percent of
/// 960 x 544, else Auto (SceneAuto) going no lower than (mode - 1000) percent. Config / debug "Scene resolution", script
/// `scenescale 100|85|75|67|50|auto67|auto50`. Default Auto (min 67%): the user's pick after console run 206.
/// Party members' status icons beside their panels (Config "Party member icons"): PARTY_ICONS_* in turn. Default
/// all in the server's (retail's) order (user: a red mage needs to see buffs as much as debuffs).
pub static PARTY_ICONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(PARTY_ICONS_RETAIL);
pub const PARTY_ICONS_RETAIL: u8 = 0;
pub const PARTY_ICONS_DEBUFFS_FIRST: u8 = 1;
pub const PARTY_ICONS_DEBUFFS_ONLY: u8 = 2;
pub const PARTY_ICONS_OFF: u8 = 3;
/// The row's names, by setting.
pub const PARTY_ICON_NAMES: [&str; 4] = ["Retail order", "Debuffs first", "Debuffs only", "Off"];

pub static SCENE_MODE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1067);
/// The menu row's choices in turn.
pub const SCENE_MODES: [u32; 7] = [100, 85, 75, 67, 50, 1067, 1050];
/// Auto's steps (percent), full size first.
pub const SCENE_LEVELS: [u32; 5] = [100, 85, 75, 67, 50];

/// A scene mode as the menu shows it.
pub fn scene_mode_text(mode: u32) -> String {
    if mode >= 1000 { format!("Auto (min {}%)", mode - 1000) } else { format!("{mode}%") }
}

/// Auto scene resolution: AutoWeather's rules on discrete steps. Each 1 s window counts the frames the GPU made
/// late (slower than 55 fps with over 3 ms of end-of-frame wait: CPU-bound views wait under 1 ms, so a slow CPU never
/// lowers the resolution; Windurst Waters at dusk missed 60 fps with a 6.7 ms mean wait, run 202). Over 1 in 10 late
/// -> one step down (not below the floor), 2 windows to settle; 5 clean windows -> one step up, except back to a step
/// that just failed for 60 s (doubling to 240 s while retries fail within 20 s). Each zone starts at full size.
pub struct SceneAuto {
    level: usize,
    /// The highest step (lowest index) a climb may reach while `cap_secs` runs.
    cap: usize,
    cap_secs: f32,
    hold: f32,
    since_cap: f32,
    settle: u32,
    window: f32,
    frames: u32,
    slow: u32,
    good: u32,
    key: (u32, u32),
}

impl SceneAuto {
    const SLOW: f32 = 1.0 / 55.0;
    const GPU_WAIT: f32 = 0.003;

    pub fn new() -> Self {
        SceneAuto {
            level: 0,
            cap: 0,
            cap_secs: 0.0,
            hold: 60.0,
            since_cap: f32::MAX,
            settle: 0,
            window: 0.0,
            frames: 0,
            slow: 0,
            good: 0,
            key: (u32::MAX, 0),
        }
    }

    /// The percent in use.
    pub fn pct(&self) -> u32 {
        SCENE_LEVELS[self.level]
    }

    /// One frame: `dt` seconds, the last frame's end-of-frame wait `swap` (seconds), Auto's floor `min` (percent),
    /// the zone. Returns a log line when the step changed.
    pub fn step(&mut self, dt: f32, swap: f32, min: u32, zone: u32) -> Option<String> {
        if self.key != (zone, min) {
            *self = SceneAuto { key: (zone, min), ..SceneAuto::new() };
        }
        if dt > 0.25 {
            return None;
        }
        self.window += dt;
        self.frames += 1;
        self.slow += (dt > Self::SLOW && swap > Self::GPU_WAIT) as u32;
        if self.window < 1.0 {
            return None;
        }
        let (frames, slow, secs) = (self.frames, self.slow, self.window);
        (self.window, self.frames, self.slow) = (0.0, 0, 0);
        if self.cap_secs > 0.0 {
            self.cap_secs = (self.cap_secs - secs).max(0.0);
            if self.cap_secs == 0.0 {
                self.cap = 0;
                self.since_cap = 0.0;
            }
        } else if self.since_cap < f32::MAX {
            self.since_cap += secs;
        }
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        let floor = SCENE_LEVELS.iter().position(|&p| p <= min).unwrap_or(SCENE_LEVELS.len() - 1);
        let before = self.level;
        if slow * 10 > frames {
            self.good = 0;
            if self.level < floor {
                self.hold = if self.since_cap < 20.0 { (self.hold * 2.0).min(240.0) } else { 60.0 };
                self.level += 1;
                self.cap = self.level;
                self.cap_secs = self.hold;
                self.since_cap = f32::MAX;
                self.settle = 2;
            }
        } else if slow == 0 {
            self.good += 1;
            if self.good >= 5 && self.level > self.cap {
                self.good = 0;
                self.level -= 1;
                self.settle = 2;
            }
        } else {
            self.good = 0;
        }
        (self.level != before).then(|| {
            format!(
                "scene auto: {}% -> {}% ({slow} of {frames} frames late on the GPU; climb held at {}% for {:.0} s)",
                SCENE_LEVELS[before],
                self.pct(),
                SCENE_LEVELS[self.cap],
                self.cap_secs
            )
        })
    }
}

pub struct AutoWeather {
    pub density: f32,
    weather: Option<u16>,
    cap: f32,
    cap_secs: f32,
    /// The next cap's length, and seconds since the last cap ended (a drop soon after = a failed retry).
    hold: f32,
    since_cap: f32,
    /// Windows to wait after a drop.
    settle: u32,
    window: f32,
    frames: u32,
    slow: u32,
    good: u32,
}

impl AutoWeather {
    const FLOOR: f32 = 0.35;
    const DOWN: f32 = 0.15;
    const UP: f32 = 0.05;
    /// A frame slower than this missed vsync at 60 (16.7 ms, with slack for timer jitter).
    const SLOW: f32 = 1.0 / 50.0;
    /// ... and was the GPU's when its end-of-frame wait (GPU finish + vsync) was longer than this: the CPU's own
    /// ~8 ms leaves ~9 ms of wait at 60 fps, ~25 when the GPU misses the vblank; a CPU hitch leaves little.
    const GPU_WAIT: f32 = 0.015;

    pub fn new() -> Self {
        AutoWeather {
            density: 1.0,
            weather: None,
            cap: 1.0,
            cap_secs: 0.0,
            hold: 60.0,
            since_cap: f32::MAX,
            settle: 0,
            window: 0.0,
            frames: 0,
            slow: 0,
            good: 0,
        }
    }

    /// One frame: `dt` seconds, the last frame's end-of-frame wait `swap` (seconds), the weather shown, whether
    /// precipitation was drawn last frame. Returns a log line when the density changed for the frame rate.
    pub fn step(&mut self, dt: f32, swap: f32, weather: u16, precip: bool) -> Option<String> {
        if self.weather != Some(weather) {
            *self = AutoWeather { density: auto_density(weather), weather: Some(weather), ..AutoWeather::new() };
        }
        if dt > 0.25 {
            return None;
        }
        self.window += dt;
        self.frames += 1;
        self.slow += (dt > Self::SLOW && swap > Self::GPU_WAIT) as u32;
        if self.window < 1.0 {
            return None;
        }
        let (frames, slow, secs) = (self.frames, self.slow, self.window);
        (self.window, self.frames, self.slow) = (0.0, 0, 0);
        if self.cap_secs > 0.0 {
            self.cap_secs = (self.cap_secs - secs).max(0.0);
            if self.cap_secs == 0.0 {
                self.cap = 1.0;
                self.since_cap = 0.0;
            }
        } else if self.since_cap < f32::MAX {
            self.since_cap += secs;
        }
        if !precip {
            self.good = 0;
            return None;
        }
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        let before = self.density;
        if slow * 10 > frames {
            self.hold = if self.since_cap < 20.0 { (self.hold * 2.0).min(240.0) } else { 60.0 };
            self.cap = (before - Self::UP).max(Self::FLOOR);
            self.cap_secs = self.hold;
            self.since_cap = f32::MAX;
            self.density = (before - Self::DOWN).max(Self::FLOOR);
            self.settle = 2;
            self.good = 0;
        } else if slow == 0 {
            self.good += 1;
            if self.good >= 5 {
                self.good = 0;
                let top = self.cap.min(auto_max(weather));
                self.density = (before + Self::UP).min(top).max(before.min(top));
            }
        } else {
            self.good = 0;
        }
        ((self.density - before).abs() > 1e-4).then(|| {
            format!(
                "weather auto: {:.0}% -> {:.0}% ({slow} of {frames} frames slow; climb capped at {:.0}% for {:.0} s)",
                before * 100.0,
                self.density * 100.0,
                self.cap * 100.0,
                self.cap_secs
            )
        })
    }
}

/// LSB's xi.weather names by number (client/gm.rs WEATHER).
pub const WEATHER_NAMES: [&str; 20] = [
    "None",
    "Sunshine",
    "Clouds",
    "Fog",
    "Hot spell",
    "Heat wave",
    "Rain",
    "Squall",
    "Dust storm",
    "Sand storm",
    "Wind",
    "Gales",
    "Snow",
    "Blizzards",
    "Thunder",
    "Thunderstorms",
    "Auroras",
    "Stellar glare",
    "Gloom",
    "Darkness",
];

pub struct Menu {
    pub page: Page,
    pub cursor: usize,
    /// The pages we came through, and their cursors.
    back: Vec<(Page, usize)>,
}

/// What the menu needs from the world to build its rows.
pub struct Ctx<'a> {
    pub ko: bool,
    pub me: &'a str,
    pub history: &'a [String],
    pub area: &'a dyn Fn(u16) -> String,
    pub engaged: bool,
    /// The server's weather and ours forced, if any.
    pub weather: (u16, Option<u16>),
    /// The weathers the zone has data for.
    pub weathers: &'a [u16],
    /// Our clock is set (not the server's).
    pub time_set: bool,
    /// Weather effects level (WEATHER_LEVELS) and the quarter-resolution layer; Auto's density now.
    pub weather_fx: u8,
    pub weather_auto: f32,
    pub first_person: bool,
    /// The scene resolution in use (percent; Auto's current step).
    pub scene_pct: u32,
    /// Music and sound effects volumes, percent (None: no sound output, the rows are left out).
    pub volumes: Option<(u8, u8)>,
    /// Music and sound effects muted (their levels kept).
    pub muted: (bool, bool),
    /// The emote names (text command table), sorted, and the Emotes page's Motion box (motion only).
    pub emotes: &'a [String],
    pub emote_motion: bool,
    /// Config > Sound's /tell notification sound.
    pub tell_sound: bool,
    /// The Status panel's lines.
    pub status: &'a [String],
    /// The scripts folder's scripts, and the one running.
    pub scripts: &'a [String],
    pub script_running: Option<&'a str>,
    /// The remote control is listening (remote.txt was there).
    pub remote: bool,
    /// Retail's option store (Config's retail pages).
    pub game: &'a crate::gamecfg::Values,
}

impl Page {
    pub fn is_trade(&self) -> bool {
        matches!(self, Page::Trade | Page::TradePick(_) | Page::TradeCount(..))
    }

    pub fn is_synth(&self) -> bool {
        matches!(self, Page::SynthCrystal | Page::Synth | Page::SynthPick(_) | Page::SynthCount(..))
    }

    /// NPC and guild shops (the gil window, 16 rows).
    pub fn is_shop(&self) -> bool {
        matches!(self, Page::Shop | Page::ShopBuy | Page::ShopSell | Page::ShopCount(..)) || self.is_guild()
    }

    pub fn is_guild(&self) -> bool {
        matches!(self, Page::Guild | Page::GuildBuy | Page::GuildSell | Page::GuildSellPick(_) | Page::GuildCount(..))
    }
}

impl Menu {
    pub fn new(page: Page) -> Menu {
        Menu { page, cursor: 0, back: Vec::new() }
    }

    /// Page `p` is one we came through.
    pub fn came_from(&self, p: Page) -> bool {
        self.back.iter().any(|b| b.0 == p)
    }

    pub fn title(&self) -> &'static str {
        match self.page {
            Page::Commands => "Main Menu  < 1/2 >",
            Page::Social => "Main Menu  < 2/2 >",
            Page::Status => "Status",
            Page::Config => "Config",
            Page::Trade => "Trade",
            Page::TradePick(_) => "Trade: choose an item",
            Page::TradeCount(..) => "Trade: how many?",
            Page::Shop => "Shop",
            Page::ShopBuy => "Buy",
            Page::ShopSell => "Sell",
            Page::ShopCount(..) => "How many?",
            Page::SynthCrystal => "Synthesis: choose a crystal",
            Page::Synth => "Synthesis",
            Page::SynthPick(_) => "Synthesis: choose a material",
            Page::SynthCount(..) => "Synthesis: how many?",
            Page::ItemSort => "Sort",
            Page::Linkshell => "Linkshell",
            Page::Bazaar => "Set Bazaar",
            Page::BazaarConfirm(..) => "Set this price?",
            Page::Search => "Search",
            Page::Missions | Page::MissionLog(_) => "Missions",
            Page::Quests | Page::QuestArea(_) => "Quests",
            Page::JournalDesc(quest, ..) => {
                if quest {
                    "Quests"
                } else {
                    "Missions"
                }
            }
            Page::SearchResults => "Search",
            Page::SearchPerson(_) => "Search",
            Page::LinkshellSub(..) => "Linkshell",
            Page::LinkshellSwitch(..) => "Take off the worn one?",
            Page::LinkshellDrop(..) => "Drop it?",
            Page::Guild => "Guild",
            Page::GuildBuy => "Guild: buy",
            Page::GuildSell => "Guild: sell",
            Page::GuildSellPick(_) => "Guild: sell which?",
            Page::GuildCount(..) => "How many?",
            Page::ItemSortAsk => "Sort the inventory?",
            Page::ItemSortManual => "Manual sort",
            Page::RecycleBin => "Recycle Bin",
            Page::Retail(i) => super::retailcfg::PAGES.get(i as usize).map_or("Config", |p| p.0),
            Page::ConfigVita => "PS Vita settings",
            Page::Emotes => "Emotes",
            Page::JobEmotes => "Job Emotes",
            Page::Items => "Items",
            Page::Equipment => "Equipment",
            Page::EquipFor(_) => "Equip",
            Page::KeyItems | Page::KeyCat(_) | Page::KeyDesc(_) => "Key Items",
            Page::KeyAsk(_) => "Examine?",
            Page::ItemSub(..) => "Item",
            Page::DropAsk(..) => "Drop",
            Page::EquipPick(..) => "Equip to",
            Page::Communication => "Communication",
            Page::Debug => "Debug menu",
            Page::Recent => "Lines sent before",
            Page::Gm => "GM commands",
            Page::Warp => "Warp (!zone)",
            Page::Spots => "Test spots",
            Page::Scripts => "Scripts",
            Page::Weather => "Weather (this client only)",
            Page::Time => "Time of day (this client only)",
            Page::Raise => "You are offered a raise.",
            Page::Party => "Party",
            Page::PartyKick => "Remove a member",
            Page::PartyLeader => "Hand over the lead",
            Page::AllianceKick => "Remove a party",
            Page::AllianceLeader => "Hand over the alliance lead",
            Page::Invite { alliance: false } => "Party invitation",
            Page::Invite { alliance: true } => "Alliance invitation",
            // client/mod.rs: lobby message 0x0c 0x2e / 0x2f (the desktop's fallback text).
            Page::LeaveRoom { city: true } => "Moogle: Heading outside, kupo?",
            Page::LeaveRoom { city: false } => "Exit your Mog House?",
        }
    }

    pub fn items(&self, c: &Ctx) -> Vec<(String, Item)> {
        let send = |label: &str, line: String| (label.to_string(), Item::Send(line));
        match self.page {
            Page::Commands => {
                let mut v = Vec::new();
                // Not retail's: the debug menu, first (user; was START + SELECT).
                v.push(("Debug menu".into(), Item::Page(Page::Debug)));
                // Not retail's (a K.O. window there): the way home when KO'd.
                if c.ko {
                    v.push(("Return to home point".into(), Item::HomePoint));
                }
                for (k, &name) in COMMANDS.iter().enumerate() {
                    let item = match k {
                        0 => Item::Page(Page::Status),
                        1 => Item::Page(Page::Equipment),
                        3 => Item::Page(Page::Items),
                        2 => Item::Cats(true),
                        4 => Item::Cats(false),
                        5 => Item::Page(Page::Party),
                        6 => Item::Trade,
                        7 => Item::Page(Page::Search),
                        8 => Item::Page(Page::Linkshell),
                        9 => Item::Page(Page::SynthCrystal),
                        11 => Item::MapOpen,
                        _ => Item::NotYet(name),
                    };
                    v.push((name.into(), item));
                }
                v
            }
            Page::Social => SOCIAL
                .iter()
                .enumerate()
                .map(|(k, &name)| {
                    let item = match k {
                        0 => Item::JournalOpen(false),
                        1 => Item::JournalOpen(true),
                        2 => Item::Page(Page::KeyItems),
                        4 => Item::BazaarOpen,
                        6 => Item::Page(Page::Config),
                        8 => Item::Page(Page::Communication),
                        9 => Item::Clock,
                        10 => Item::Shutdown,
                        11 => Item::Logout,
                        _ => Item::NotYet(name),
                    };
                    (name.into(), item)
                })
                .collect(),
            Page::Status => c.status.iter().map(|l| (l.clone(), Item::Line)).collect(),
            // The world builds these (World::menu_rows).
            Page::Trade
            | Page::TradePick(_)
            | Page::TradeCount(..)
            | Page::Shop
            | Page::ShopBuy
            | Page::ShopSell
            | Page::ShopCount(..)
            | Page::Guild
            | Page::GuildBuy
            | Page::GuildSell
            | Page::GuildSellPick(_)
            | Page::GuildCount(..)
            | Page::SynthCrystal
            | Page::Synth
            | Page::SynthPick(_)
            | Page::SynthCount(..)
            | Page::ItemSort
            | Page::Bazaar
            | Page::BazaarConfirm(..)
            | Page::Missions
            | Page::MissionLog(_)
            | Page::Quests
            | Page::QuestArea(_)
            | Page::JournalDesc(..)
            | Page::Search
            | Page::SearchResults
            | Page::SearchPerson(_)
            | Page::Linkshell
            | Page::LinkshellSub(..)
            | Page::LinkshellSwitch(..)
            | Page::LinkshellDrop(..)
            | Page::ItemSortAsk
            | Page::ItemSortManual
            | Page::RecycleBin
            | Page::Party
            | Page::PartyKick
            | Page::PartyLeader
            | Page::AllianceKick
            | Page::AllianceLeader
            | Page::Invite { .. }
            | Page::Items
            | Page::Equipment
            | Page::EquipFor(_)
            | Page::KeyItems
            | Page::KeyCat(_)
            | Page::KeyAsk(_)
            | Page::KeyDesc(_)
            | Page::ItemSub(..)
            | Page::DropAsk(..)
            | Page::EquipPick(..) => Vec::new(),
            Page::Config => {
                let mut v: Vec<(String, Item)> = super::retailcfg::PAGES
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.0.to_string(), Item::Page(Page::Retail(i as u8))))
                    .collect();
                v.push(("PS Vita settings".into(), Item::Page(Page::ConfigVita)));
                v
            }
            Page::Retail(i) => {
                let mut v = Vec::new();
                super::retailcfg::rows(i as usize, c, &mut v);
                v
            }
            Page::ConfigVita => {
                let mut v = Vec::new();
                vita_rows(c, &mut v);
                v
            }
            Page::Communication => {
                let mut v = vec![("Type a line...".to_string(), Item::Type)];
                if !c.history.is_empty() {
                    v.push(("Lines sent before".into(), Item::Page(Page::Recent)));
                }
                v.push(("Emotes".into(), Item::Page(Page::Emotes)));
                v.push(("Job Emotes".into(), Item::Page(Page::JobEmotes)));
                v
            }
            Page::Emotes => {
                let mut v = vec![(checkbox(c.emote_motion, "Motion"), Item::EmoteMotion(!c.emote_motion))];
                let tail = if c.emote_motion { " motion" } else { "" };
                v.extend(
                    c.emotes
                        .iter()
                        .filter(|e| e.as_str() != "jobemote")
                        .map(|e| (format!("/{e}"), Item::Send(format!("/{e}{tail}")))),
                );
                v
            }
            // Every job (LSB drops a job emote unless the job is unlocked: jobs.unlocked, c2s 0x05D).
            Page::JobEmotes => crate::client::items::JOBS
                .iter()
                .skip(1)
                .filter(|j| !j.is_empty())
                .map(|j| {
                    let j = j.to_ascii_lowercase();
                    (format!("/jobemote {j}"), Item::Send(format!("/jobemote {j}")))
                })
                .collect(),
            Page::Debug => {
                let mut v = vec![("Type a line...".to_string(), Item::Type)];
                if c.engaged {
                    v.push(("Disengage".into(), Item::Disengage));
                }
                if !c.history.is_empty() {
                    v.push(("Lines sent before".into(), Item::Page(Page::Recent)));
                }
                v.push(("GM commands".into(), Item::Page(Page::Gm)));
                v.push(("Warp (!zone)".into(), Item::Page(Page::Warp)));
                v.push(("Test spots (first person)".into(), Item::Page(Page::Spots)));
                v.push(("Scripts (Lua)".into(), Item::Page(Page::Scripts)));
                if c.remote {
                    v.push((
                        format!("Remote control: listening on port {} (close it)", super::remote::PORT),
                        Item::RemoteOff,
                    ));
                }
                v.push(("Weather (this client only)".into(), Item::Page(Page::Weather)));
                v.push(("Time of day (this client only)".into(), Item::Page(Page::Time)));
                v.push((
                    format!("First-person view: {}", if c.first_person { "On" } else { "Off" }),
                    Item::FirstPerson(!c.first_person),
                ));
                let shared = crate::render::zone::SHARED_BUFFERS.load(std::sync::atomic::Ordering::Relaxed);
                v.push((
                    format!("Scenery buffers: {}", if shared { "Shared" } else { "Per draw" }),
                    Item::SceneryShared(!shared),
                ));
                let merge = crate::render::zone::MERGE.load(std::sync::atomic::Ordering::Relaxed);
                v.push((format!("Scenery merge: {}", if merge { "On" } else { "Off" }), Item::SceneryMerge(!merge)));
                let ov = crate::render::effects::OVERLAYS.load(std::sync::atomic::Ordering::Relaxed);
                v.push((format!("Scenery overlays: {}", if ov { "On" } else { "Off" }), Item::Overlays(!ov)));
                let next = |list: &[usize], now: usize| {
                    list[(list.iter().position(|&v| v == now).unwrap_or(0) + 1) % list.len()]
                };
                let cap = super::world::CHAR_CAP.load(std::sync::atomic::Ordering::Relaxed);
                v.push((
                    format!(
                        "Characters drawn: {}",
                        if cap == 0 { "All".to_string() } else { format!("nearest {cap}") }
                    ),
                    Item::CharCap(next(&super::world::CHAR_CAPS, cap)),
                ));
                let fx = crate::render::effects::FX_BUDGET.load(std::sync::atomic::Ordering::Relaxed);
                v.push((
                    format!("Effects budget: {}", if fx == 0 { "None".to_string() } else { format!("{fx} elements") }),
                    Item::FxBudget(next(&crate::render::effects::FX_BUDGETS, fx)),
                ));
                let th = crate::render::effects::FX_THREADS.load(std::sync::atomic::Ordering::Relaxed);
                v.push((
                    format!("Effects update threads: {th}"),
                    Item::FxThreads(next(&crate::render::effects::FX_THREAD_CHOICES, th)),
                ));
                let walls = crate::render::effects::WALL_CHECK.load(std::sync::atomic::Ordering::Relaxed);
                v.push((
                    format!("Effects behind walls: {}", if walls { "Left out" } else { "Drawn" }),
                    Item::WallCheck(!walls),
                ));
                setting_rows(c, &mut v);
                if c.ko {
                    v.push(("Return to home point".into(), Item::HomePoint));
                } else {
                    v.push(("/logout".into(), Item::Logout));
                }
                v
            }
            Page::Recent => c.history.iter().map(|l| (l.clone(), Item::Send(l.clone()))).collect(),
            Page::Gm => vec![
                send("!godmode  (toggle)", "!godmode".into()),
                send("!wallhack  (toggle)", "!wallhack".into()),
                send("!hide  (toggle)", "!hide".into()),
                send("!togglegm  (GM flag)", "!togglegm".into()),
                send("!speed 120  (fast)", "!speed 120".into()),
                send("!speed 0  (normal speed)", "!speed 0".into()),
                send("!hp 0  (KO yourself)", format!("!hp 0 {}", c.me)),
                send("!raise  (raise yourself)", format!("!raise 3 {}", c.me)),
                send("!hp 9999  (full HP)", format!("!hp 9999 {}", c.me)),
                send("!mp 9999  (full MP)", format!("!mp 9999 {}", c.me)),
                send("!homepoint  (warp home)", format!("!homepoint {}", c.me)),
                send("!return  (previous zone)", format!("!return {}", c.me)),
                send("!where  (position)", "!where".into()),
                send("!up 5", "!up 5".into()),
                send("!down 5", "!down 5".into()),
                send("!time", "!time".into()),
                send("!gmhome  (GM Home)", "!gmhome".into()),
            ],
            Page::Spots => super::spots::SPOTS
                .iter()
                .enumerate()
                .map(|(i, s)| (format!("{}  ({}, facing {})", s.0, s.1, s.5), Item::Spot(i)))
                .collect(),
            Page::Scripts => {
                let mut v: Vec<(String, Item)> = Vec::new();
                if let Some(r) = c.script_running {
                    v.push((format!("Stop {r} (running)"), Item::StopScript));
                }
                v.extend(c.scripts.iter().map(|n| (n.clone(), Item::RunScript(n.clone()))));
                if v.is_empty() {
                    v.push(("(no scripts in ux0:data/vana-client/scripts)".into(), Item::Close));
                }
                v
            }
            Page::Warp => {
                WARPS.iter().map(|&z| (format!("{}  ({z})", (c.area)(z)), Item::Send(format!("!zone {z}")))).collect()
            }
            Page::Weather => {
                let name = |w: u16| WEATHER_NAMES.get(w as usize).copied().unwrap_or("?");
                let (server, forced) = c.weather;
                let mut v = vec![(
                    format!("Server's: {}{}", name(server), if forced.is_none() { "  (now)" } else { "" }),
                    Item::Weather(None),
                )];
                for &w in c.weathers {
                    let now = if forced == Some(w) { "  (now)" } else { "" };
                    v.push((format!("{}{now}", name(w)), Item::Weather(Some(w))));
                }
                v
            }
            Page::Time => {
                let mut v = vec![(format!("Server's{}", if c.time_set { "" } else { "  (now)" }), Item::Time(None))];
                v.extend((0..24).map(|h| (format!("{h:02}:00"), Item::Time(Some(h)))));
                v
            }
            Page::Raise => vec![("Accept".into(), Item::Raise(true)), ("Decline".into(), Item::Raise(false))],
            Page::LeaveRoom { .. } => vec![("Yes".into(), Item::LeaveRoom), ("No".into(), Item::Close)],
        }
    }

    pub fn move_cursor(&mut self, by: isize, n: usize) {
        self.cursor = (self.cursor as isize + by).rem_euclid(n.max(1) as isize) as usize;
    }

    pub fn open(&mut self, page: Page) {
        self.back.push((self.page, self.cursor));
        (self.page, self.cursor) = (page, 0);
    }

    /// The main menu's other page (D-pad left / right on either), the cursor kept within its rows.
    pub fn flip(&mut self) {
        self.page = match self.page {
            Page::Commands => Page::Social,
            Page::Social => Page::Commands,
            p => p,
        };
    }

    /// The main menu's own pages (drawn at the right edge, as retail's).
    pub fn is_main(&self) -> bool {
        matches!(self.page, Page::Commands | Page::Social)
    }

    /// How many pages deep (0 = the first).
    pub fn depth(&self) -> usize {
        self.back.len()
    }

    /// CIRCLE: the page before; false when this is the first (the menu closes).
    pub fn back(&mut self) -> bool {
        match self.back.pop() {
            Some((p, c)) => {
                (self.page, self.cursor) = (p, c);
                true
            }
            None => false,
        }
    }
}

/// A line into the history: newest first, once, at most HISTORY.
pub fn remember(history: &mut Vec<String>, line: &str) {
    history.retain(|l| l != line);
    history.insert(0, line.to_string());
    history.truncate(HISTORY);
}
