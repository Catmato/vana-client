//! The client modules the PS Vita build shares with the desktop (main.rs puts this file in place of client/mod.rs
//! for target_os = "vita"): the network thread and what it parses into, and the ground. The windows' modules stay
//! out; the payloads net.rs hands them live in wire.rs, reached here by the paths the windows re-export them at.

pub mod actmenu;
// The item info window's text (the Vita draws it its own way): augments and the builder.
#[allow(dead_code)]
pub mod augment;
pub mod chatline;
pub mod gm;
pub mod ground;
#[allow(dead_code)]
pub mod input;
pub mod iteminfo;
// The quest and mission store and its rules (the Vita's Missions / Quests rows).
pub mod journal;
pub mod myroom;
pub mod net;
pub mod party;
// The name plate icons (the target window's glyph is the desktop's).
#[allow(dead_code)]
pub mod plate;
// The creator's random names (vita/creator.rs).
pub mod randname;
pub mod widescan;
pub mod wire;

pub mod aepoints {
    pub use super::wire::AeData;
}
pub mod auction {
    pub use super::wire::AucPacket;
}
pub mod celestite {
    pub use super::wire::CelData;
}
pub mod event {
    pub use super::wire::mode;
}
pub mod fishing {
    pub use super::wire::FishParams;
}
pub mod items {
    pub use super::wire::CharStats;
    /// The job abbreviations by job number (client/items.rs JOBS).
    pub const JOBS: [&str; 23] = [
        "", "WAR", "MNK", "WHM", "BLM", "RDM", "THF", "PLD", "DRK", "BST", "BRD", "RNG", "SAM", "NIN", "DRG", "SMN",
        "BLU", "COR", "PUP", "DNC", "SCH", "GEO", "RUN",
    ];
}
pub mod linkshell {
    pub use super::wire::ls_name;
}
pub mod moogle {
    pub use super::wire::JobInfo;
}
pub mod post {
    pub use super::wire::{Pbx, Slot};
}
pub mod synth {
    pub use super::wire::Answer;
}
