//! The START menu: typing a line (the system keyboard), lines sent before, GM commands (LSB's
//! server/scripts/commands, sent as say lines starting with '!'), warps, the home point, /logout, and the raise offer.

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
    Main,
    Recent,
    Gm,
    Warp,
    /// Forcing the zone's weather on our side only (user request, for testing the weather's looks).
    Weather,
    /// Setting the time of day on our side only (user request, for testing the light).
    Time,
    /// s2c 0x0F9 type 1: someone offers a raise.
    Raise,
    /// The Mog House door with no exit bit (client/mod.rs open_mogdoor: Confirm::LeaveRoom); `city`: a nation's
    /// house, where the moogle asks.
    LeaveRoom {
        city: bool,
    },
}

/// What a row does.
#[derive(Clone, Debug)]
pub enum Item {
    /// Opens the keyboard.
    Type,
    Page(Page),
    /// A line to send as if typed.
    Send(String),
    HomePoint,
    Logout,
    Raise(bool),
    /// Out of the Mog House to where we came in (0x05E 'zmrq' mode 0).
    LeaveRoom,
    Close,
    Disengage,
    /// /check on the target.
    Check,
    /// Our weather forced to this number (LSB's xi.weather), None: the server's again.
    Weather(Option<u16>),
    /// Our clock set to this hour (and running on from it), None: the server's again.
    Time(Option<u16>),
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
    pub target: bool,
    /// The server's weather and ours forced, if any.
    pub weather: (u16, Option<u16>),
    /// The weathers the zone has data for.
    pub weathers: &'a [u16],
    /// Our clock is set (not the server's).
    pub time_set: bool,
}

impl Menu {
    pub fn new(page: Page) -> Menu {
        Menu { page, cursor: 0, back: Vec::new() }
    }

    pub fn title(&self) -> &'static str {
        match self.page {
            Page::Main => "Menu",
            Page::Recent => "Lines sent before",
            Page::Gm => "GM commands",
            Page::Warp => "Warp (!zone)",
            Page::Weather => "Weather (this client only)",
            Page::Time => "Time of day (this client only)",
            Page::Raise => "You are offered a raise.",
            // client/mod.rs: lobby message 0x0c 0x2e / 0x2f (the desktop's fallback text).
            Page::LeaveRoom { city: true } => "Moogle: Heading outside, kupo?",
            Page::LeaveRoom { city: false } => "Exit your Mog House?",
        }
    }

    pub fn items(&self, c: &Ctx) -> Vec<(String, Item)> {
        let send = |label: &str, line: String| (label.to_string(), Item::Send(line));
        match self.page {
            Page::Main => {
                let mut v = vec![("Type a line...".to_string(), Item::Type)];
                if c.engaged {
                    v.push(("Disengage".into(), Item::Disengage));
                }
                if c.target {
                    v.push(("Check target".into(), Item::Check));
                }
                if !c.history.is_empty() {
                    v.push(("Lines sent before".into(), Item::Page(Page::Recent)));
                }
                v.push(("GM commands".into(), Item::Page(Page::Gm)));
                v.push(("Warp (!zone)".into(), Item::Page(Page::Warp)));
                v.push(("Weather (this client only)".into(), Item::Page(Page::Weather)));
                v.push(("Time of day (this client only)".into(), Item::Page(Page::Time)));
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
