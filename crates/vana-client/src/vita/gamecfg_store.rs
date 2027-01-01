//! Retail's option store (crate::gamecfg, the Config menu's retail pages) kept between launches, as the desktop keeps
//! it in config.json's `game`: `gamecfg.json` in the app's data folder, the same JSON (the shared PlayOnline kinds in
//! `global`, the character's own under `characters`, by name). Written to a temporary file first, which then replaces
//! the old one, the old one kept as `gamecfg.bak.json`; a file that does not read is passed over for the backup.

use crate::gamecfg::GameConfig;
use std::path::PathBuf;

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("{}/{name}", super::ROOT))
}

const FILE: &str = "gamecfg.json";
const BACKUP: &str = "gamecfg.bak.json";
const TEMP: &str = "gamecfg.tmp";

/// The saved store: the file, else its backup, else nothing saved yet.
pub fn load() -> GameConfig {
    for name in [FILE, BACKUP] {
        match std::fs::read_to_string(path(name)) {
            Ok(text) => match serde_json::from_str::<GameConfig>(&text) {
                Ok(g) => {
                    log::info!("retail config: {name} read ({} characters)", g.characters.len());
                    return g;
                }
                Err(e) => log::warn!("retail config: {name} does not read: {e}"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("retail config: {name}: {e}"),
        }
    }
    GameConfig::default()
}

/// Writes the store (temporary file, then the old file becomes the backup and the new one takes its place).
pub fn save(g: &GameConfig) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(g).map_err(std::io::Error::other)?;
    std::fs::write(path(TEMP), text)?;
    if path(FILE).exists() {
        let _ = std::fs::remove_file(path(BACKUP));
        std::fs::rename(path(FILE), path(BACKUP))?;
    }
    std::fs::rename(path(TEMP), path(FILE))
}
