// Windows release builds open no console window; main() attaches to the parent one when started from a terminal.
// The modules every build shares, then the desktop's own (desktop.rs, and its tools) and the PS Vita's (vita/).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The Vita build uses a part of the shared modules (milestone 1: no UI, sound or effects).
#![cfg_attr(target_os = "vita", allow(dead_code))]

#[cfg(not(target_os = "vita"))]
mod audio;
#[cfg(not(target_os = "vita"))]
mod cabx;
#[cfg_attr(target_os = "vita", path = "client/vita.rs")]
mod client;
#[cfg(not(target_os = "vita"))]
mod clothshot;
#[cfg(not(target_os = "vita"))]
mod combatshot;
mod config;
#[cfg(not(target_os = "vita"))]
mod creatorshot;
mod dat;
#[cfg(not(target_os = "vita"))]
mod dialogshot;
mod event_vm;
#[cfg(not(target_os = "vita"))]
mod eventdump;
#[cfg(not(target_os = "vita"))]
mod flashshot;
#[cfg(not(target_os = "vita"))]
mod fx;
mod gamecfg;
#[cfg(not(target_os = "vita"))]
mod install;
#[cfg(not(target_os = "vita"))]
mod installs;
#[cfg(not(target_os = "vita"))]
mod itemshot;
#[cfg(not(target_os = "vita"))]
mod mpeg1;
#[cfg(not(target_os = "vita"))]
mod padreg;
mod patch;
#[cfg(not(target_os = "vita"))]
mod poldic;

/// unrar_sys's build script picks its sources by the host (`cfg!(windows)`), so a MinGW cross build from Linux
/// leaves out UnRAR's isnt.cpp; these are its two functions, under their C++ names.
#[cfg(all(windows, target_env = "gnu"))]
mod unrar_isnt {
    /// `DWORD WinNT()`: Windows 10 (WNT_W10), the oldest this client supports.
    #[unsafe(export_name = "_Z5WinNTv")]
    pub extern "C" fn win_nt() -> u32 {
        0x0a00
    }

    /// `bool IsWindows11OrGreater()`: UnRAR's stub answers false.
    #[unsafe(export_name = "_Z20IsWindows11OrGreaterv")]
    pub extern "C" fn is_windows_11_or_greater() -> bool {
        false
    }
}
#[cfg(not(target_os = "vita"))]
mod desktop;
#[cfg(not(target_os = "vita"))]
mod inventory;
#[cfg(not(target_os = "vita"))]
mod invitems;
#[cfg(not(target_os = "vita"))]
mod invshot;
mod material;
#[cfg(not(target_os = "vita"))]
mod modpack;
mod motion;
#[cfg(not(target_os = "vita"))]
mod motionq;
#[cfg(not(target_os = "vita"))]
mod msi_db;
mod net;
#[cfg_attr(target_os = "vita", path = "render/vita/mod.rs")]
mod render;
#[cfg(not(target_os = "vita"))]
mod secret;
#[cfg(not(target_os = "vita"))]
mod sounddump;
#[cfg(not(target_os = "vita"))]
mod texpack;
#[cfg(not(target_os = "vita"))]
mod uishot;
#[cfg(target_os = "vita")]
mod vita;
#[cfg_attr(target_os = "vita", path = "voice/settings.rs")]
mod voice;

#[cfg(not(target_os = "vita"))]
fn main() -> anyhow::Result<()> {
    desktop::main()
}

#[cfg(target_os = "vita")]
fn main() {
    vita::main()
}
