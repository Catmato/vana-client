//! Voice chat's settings (config.toml [voice]), apart from the engine: the build without voice chat (the Vita's)
//! keeps them, so its config reads and writes the same file.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Talk {
    #[default]
    Voice,
    Push,
}

/// Push-to-talk keys: (config name, label).
pub const PTT_KEYS: [(&str, &str); 7] = [
    ("mouse4", "Mouse button 4"),
    ("mouse5", "Mouse button 5"),
    ("right_ctrl", "Right Ctrl"),
    ("right_alt", "Right Alt"),
    ("right_shift", "Right Shift"),
    ("backquote", "` (backquote)"),
    ("caps_lock", "Caps Lock"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub talk: Talk,
    /// One of PTT_KEYS' names.
    pub ptt_key: String,
    /// Voice activity opens at this level (dBFS).
    pub threshold_db: i32,
    /// Percent.
    pub mic_gain: u32,
    pub volume: u32,
    pub mic_muted: bool,
    /// RNNoise on the microphone before the gain (voice/mic.rs Denoise).
    pub noise_suppression: bool,
    pub deafened: bool,
    /// cpal input id; empty = the default.
    pub input: String,
    /// Only players on the same channel hear each other (empty is a channel too).
    pub channel: String,
    /// Addresses typed in: a host or IPv4, with or without a port.
    pub peers: Vec<String>,
    /// Players muted, by name (lowercase).
    pub muted: Vec<String>,
    pub show_talking: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            talk: Talk::Voice,
            ptt_key: "mouse4".into(),
            threshold_db: -45,
            mic_gain: 100,
            volume: 100,
            mic_muted: false,
            noise_suppression: true,
            deafened: false,
            input: String::new(),
            channel: String::new(),
            peers: Vec::new(),
            muted: Vec::new(),
            show_talking: true,
        }
    }
}
