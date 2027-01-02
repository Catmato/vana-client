//! The Config menu's settings kept between launches (user, 2026-12-28): `settings.txt` in the app's data folder, plain
//! `name = value` lines with notes, for editing off the console. At start the file is written only when it does not
//! exist. A file is good when every line is a note, blank, or a known name with an allowed value, and its last line
//! is `end` (a file cut off by a failed write is not good). A good file is used, and becomes backup 1 (the old backup
//! 1 becoming backup 2) when it differs from backup 1, so the backups always hold the two last good launches'
//! settings. A file that is not good leaves every file as it is: backup 1, else backup 2, else the defaults are used,
//! and the chat log says why. Changes are written when the menu page that made them closes (World::save_settings),
//! to a temporary file first, which then replaces settings.txt.

use std::path::PathBuf;

/// What is kept: the Config menu's rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// menu::WEATHER_LEVELS index (6 = Auto).
    pub weather_fx: u8,
    pub near_layer: bool,
    /// menu::SCENE_MODES value (1000 + floor = Auto).
    pub scene: u32,
    pub damage_numbers: bool,
    /// menu::PARTY_ICON_NAMES index.
    pub party_icons: u8,
    pub music: u8,
    pub effects: u8,
    pub tell_sound: bool,
    pub music_muted: bool,
    pub effects_muted: bool,
    /// Items: Auto-sort, Sort type (menu::SORT_TYPE_NAMES index).
    pub auto_sort: bool,
    pub sort_type: u8,
    /// The stick camera (Config > Mouse/Cam.), menu::STICK's order: Inverted.
    pub stick: [bool; 4],
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("{}/{name}", super::ROOT))
}

const FILE: &str = "settings.txt";
const BACKUPS: [&str; 2] = ["settings.bak1.txt", "settings.bak2.txt"];
const TEMP: &str = "settings.tmp";

const WEATHER: [&str; 7] = ["off", "25", "50", "60", "75", "full", "auto"];
const SCENE: [(&str, u32); 7] =
    [("100", 100), ("85", 85), ("75", 75), ("67", 67), ("50", 50), ("auto67", 1067), ("auto50", 1050)];
const ICONS: [&str; 4] = ["retail", "debuffs-first", "debuffs-only", "off"];
const SORTS: [&str; 2] = ["category", "same-items"];

const STICK_KEYS: [&str; 4] =
    ["stick_camera_up_down", "stick_camera_left_right", "stick_first_person_up_down", "stick_first_person_left_right"];

fn sense(inverted: bool) -> &'static str {
    if inverted { "inverted" } else { "normal" }
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

impl Settings {
    /// The file's text.
    pub fn text(&self) -> String {
        let scene = SCENE.iter().find(|s| s.1 == self.scene).map_or("auto67", |s| s.0);
        format!(
            "# vana-client settings (PS Vita / PS TV): the Config menu's, written when its page closes.\n\
             # One \"name = value\" a line; the allowed values are in the note above each. A line left out takes\n\
             # its default. Keep \"end\" as the last line: without it the file counts as cut off, and the game\n\
             # uses its backup (settings.bak1.txt / settings.bak2.txt: the two last good launches' settings).\n\
             \n\
             # -- Graphics --\n\
             # Weather effects: off, 25, 50, 60, 75, full, auto\n\
             weather_effects = {}\n\
             # Near effects at quarter resolution: on, off\n\
             near_effects_quarter_resolution = {}\n\
             # Scene resolution (percent): 100, 85, 75, 67, 50, auto67 (Auto, min 67%), auto50 (Auto, min 50%)\n\
             scene_resolution = {scene}\n\
             \n\
             # -- UI --\n\
             # Damage numbers: on, off\n\
             damage_numbers = {}\n\
             # Party member icons: retail, debuffs-first, debuffs-only, off\n\
             party_member_icons = {}\n\
             \n\
             # -- Camera (the right stick; the keyboard's are in gamecfg.json) --\n\
             # Stick camera up / down and left / right, third person then first person: normal, inverted\n\
             stick_camera_up_down = {}\n\
             stick_camera_left_right = {}\n\
             stick_first_person_up_down = {}\n\
             stick_first_person_left_right = {}\n\
             \n\
             # -- Items --\n\
             # Auto-sort (the inventory sorts itself when it fills a slot): on, off\n\
             auto_sort = {}\n\
             # Sort type: category, same-items\n\
             sort_type = {}\n\
             \n\
             # -- Sound --\n\
             # Music volume and sound effects volume: 0 (off) to 100\n\
             music_volume = {}\n\
             sound_effects_volume = {}\n\
             # Muted (the volume above kept): on, off\n\
             music_muted = {}\n\
             sound_effects_muted = {}\n\
             # /tell notification sound: on, off\n\
             tell_notification_sound = {}\n\
             \n\
             end\n",
            WEATHER[self.weather_fx as usize % WEATHER.len()],
            on_off(self.near_layer),
            on_off(self.damage_numbers),
            ICONS[self.party_icons as usize % ICONS.len()],
            sense(self.stick[0]),
            sense(self.stick[1]),
            sense(self.stick[2]),
            sense(self.stick[3]),
            on_off(self.auto_sort),
            SORTS[self.sort_type as usize % SORTS.len()],
            self.music.min(100),
            self.effects.min(100),
            on_off(self.music_muted),
            on_off(self.effects_muted),
            on_off(self.tell_sound),
        )
    }

    /// A file's text over `defaults`, or the first line that is wrong (1-based, with why).
    pub fn parse(text: &str, defaults: Settings) -> Result<Settings, String> {
        let mut s = defaults;
        let mut ended = false;
        for (k, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if ended {
                return Err(format!("line {}: something after \"end\"", k + 1));
            }
            if line == "end" {
                ended = true;
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                return Err(format!("line {}: not \"name = value\"", k + 1));
            };
            let (name, value) = (name.trim(), value.trim().to_ascii_lowercase());
            let bad = || format!("line {}: {name} cannot be \"{value}\"", k + 1);
            let flag = |v: &str| match v {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            };
            if let Some(i) = STICK_KEYS.iter().position(|k| *k == name) {
                s.stick[i] = match value.as_str() {
                    "inverted" => true,
                    "normal" => false,
                    _ => return Err(bad()),
                };
                continue;
            }
            match name {
                "weather_effects" => {
                    s.weather_fx = WEATHER.iter().position(|w| *w == value).ok_or_else(bad)? as u8;
                }
                "near_effects_quarter_resolution" => s.near_layer = flag(&value).ok_or_else(bad)?,
                "scene_resolution" => {
                    s.scene = SCENE.iter().find(|m| m.0 == value).ok_or_else(bad)?.1;
                }
                "damage_numbers" => s.damage_numbers = flag(&value).ok_or_else(bad)?,
                "auto_sort" => s.auto_sort = flag(&value).ok_or_else(bad)?,
                "sort_type" => s.sort_type = SORTS.iter().position(|w| *w == value).ok_or_else(bad)? as u8,
                "tell_notification_sound" => s.tell_sound = flag(&value).ok_or_else(bad)?,
                "music_muted" => s.music_muted = flag(&value).ok_or_else(bad)?,
                "sound_effects_muted" => s.effects_muted = flag(&value).ok_or_else(bad)?,
                "party_member_icons" => {
                    s.party_icons = ICONS.iter().position(|w| *w == value).ok_or_else(bad)? as u8;
                }
                "music_volume" | "sound_effects_volume" => {
                    let v = value.parse::<u8>().ok().filter(|&v| v <= 100).ok_or_else(bad)?;
                    if name == "music_volume" {
                        s.music = v;
                    } else {
                        s.effects = v;
                    }
                }
                _ => return Err(format!("line {}: no setting called \"{name}\"", k + 1)),
            }
        }
        if !ended {
            return Err("no \"end\" line (the file looks cut off)".into());
        }
        Ok(s)
    }
}

/// The start: the settings to use and what the chat log should say about them.
pub fn at_start(defaults: Settings) -> (Settings, Vec<String>) {
    let mut notes = Vec::new();
    let main = path(FILE);
    let text = match std::fs::read(&main) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(_) => {
            // Created only when it does not exist.
            match std::fs::write(&main, defaults.text()) {
                Ok(()) => log::info!("settings: {FILE} made with the defaults"),
                Err(e) => log::warn!("settings: {FILE} could not be made: {e}"),
            }
            return (defaults, notes);
        }
    };
    match Settings::parse(&text, defaults) {
        Ok(s) => {
            log::info!("settings: {FILE} read: {s:?}");
            // A good launch: it becomes backup 1 (the old backup 1 backup 2) unless backup 1 already says the same.
            let b1 = std::fs::read(path(BACKUPS[0])).ok();
            if b1.as_deref() != Some(text.as_bytes()) {
                if let Some(old) = b1
                    && let Err(e) = std::fs::write(path(BACKUPS[1]), old)
                {
                    log::warn!("settings: {} could not be written: {e}", BACKUPS[1]);
                }
                if let Err(e) = std::fs::write(path(BACKUPS[0]), text.as_bytes()) {
                    log::warn!("settings: {} could not be written: {e}", BACKUPS[0]);
                }
                log::info!("settings: backups moved on ({FILE} -> {} -> {})", BACKUPS[0], BACKUPS[1]);
            }
            (s, notes)
        }
        Err(why) => {
            log::warn!("settings: {FILE} not used: {why}");
            for b in BACKUPS {
                let Ok(t) = std::fs::read(path(b)) else { continue };
                if let Ok(s) = Settings::parse(&String::from_utf8_lossy(&t), defaults) {
                    notes.push(format!("settings.txt has an error ({why}): using {b}."));
                    log::info!("settings: {b} used: {s:?}");
                    return (s, notes);
                }
            }
            notes.push(format!("settings.txt has an error ({why}) and no backup is usable: using the defaults."));
            (defaults, notes)
        }
    }
}

/// Writes `s` (the temporary file first, then it replaces settings.txt).
pub fn save(s: &Settings) -> Result<(), String> {
    let (tmp, main) = (path(TEMP), path(FILE));
    std::fs::write(&tmp, s.text()).map_err(|e| format!("{TEMP}: {e}"))?;
    let back = std::fs::read(&tmp).map_err(|e| format!("{TEMP}: {e}"))?;
    if back != s.text().as_bytes() {
        return Err(format!("{TEMP} read back different"));
    }
    let _ = std::fs::remove_file(&main);
    std::fs::rename(&tmp, &main).map_err(|e| format!("{TEMP} -> {FILE}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d() -> Settings {
        Settings {
            weather_fx: 6,
            near_layer: true,
            scene: 1067,
            damage_numbers: true,
            party_icons: 0,
            music: 100,
            effects: 100,
            tell_sound: true,
            music_muted: false,
            effects_muted: false,
            auto_sort: false,
            sort_type: 0,
            stick: [true, false, true, false],
        }
    }

    #[test]
    fn text_reads_back() {
        let s = Settings {
            weather_fx: 2,
            near_layer: false,
            scene: 85,
            damage_numbers: false,
            party_icons: 3,
            music: 25,
            effects: 0,
            tell_sound: false,
            music_muted: true,
            effects_muted: false,
            auto_sort: true,
            sort_type: 1,
            stick: [false, true, true, false],
        };
        assert_eq!(Settings::parse(&s.text(), d()), Ok(s));
    }

    #[test]
    fn bad_files() {
        let t = d().text();
        assert!(Settings::parse(&t.replace("end\n", ""), d()).is_err());
        assert!(Settings::parse(&t.replace("= auto67", "= 33"), d()).is_err());
        assert!(Settings::parse(&t.replace("music_volume", "musik_volume"), d()).is_err());
        assert!(Settings::parse(&format!("{t}damage_numbers = on\n"), d()).is_err());
        // A line left out takes its default; case and spaces don't matter.
        let s = Settings::parse(&t.replace("damage_numbers = on\n", "").replace("= auto\n", "=FULL\n"), d()).unwrap();
        assert_eq!((s.damage_numbers, s.weather_fx), (true, 5));
    }
}
