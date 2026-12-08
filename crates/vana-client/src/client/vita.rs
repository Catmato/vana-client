//! The client modules the PS Vita build shares with the desktop (main.rs puts this file in place of client/mod.rs
//! for target_os = "vita"): the network thread and what it parses into, and the ground. The windows' modules stay
//! out; the payloads net.rs hands them live in wire.rs, reached here by the paths the windows re-export them at.

pub mod actmenu;
pub mod chatline;
pub mod gm;
pub mod ground;
pub mod myroom;
pub mod net;
pub mod party;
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
