//! Config's retail pages on the Vita (user, 2027-01-01: retail's page names and option order, drawn as the Vita's
//! lists; options that do not fit the Vita greyed for now). The ids, values and order are client/configui.rs's page
//! tables (CONF2WIN, CONF3WIN, CONF6WIN, CONF12WI, CONF13WI, CONF7, CONF4); the values live in World.cfg (retail's
//! store, crate::gamecfg) and are saved by vita/gamecfg_store.rs. A row the Vita already has its own setting for
//! (volumes, weather, damage numbers, sorting) shows that setting's row.

use super::menu::{Ctx, Item};

/// Whether an option does something here.
#[derive(Clone, Copy)]
pub enum On {
    /// Works on the Vita.
    Vita,
    /// Could work, not done yet.
    Later,
    /// Does not fit the Vita (the reason).
    NoFit(&'static str),
}

#[derive(Clone, Copy)]
pub enum Row {
    /// Picking steps to the next choice: (name, value).
    Choice(&'static str, u16, &'static [(&'static str, u32)], On),
    /// A bit of an id: names for clear, set.
    Bit(&'static str, u16, u32, [&'static str; 2], On),
    /// LEFT / RIGHT by the step between lo and hi (CROSS: one step up, round to lo after hi).
    Slider(&'static str, u16, i32, i32, i32, On),
    /// The Vita's own rows for this option (menu.rs).
    Own(fn(&Ctx, &mut Vec<(String, Item)>)),
    /// A row with no setting of its own (a page, an action): greyed until done.
    Todo(&'static str),
}

use On::*;
use Row::*;

const ON_OFF_0: &[(&str, u32)] = &[("On", 0), ("Off", 1)];
const ON_OFF_1: &[(&str, u32)] = &[("On", 1), ("Off", 0)];
const INVERT: &[(&str, u32)] = &[("Normal", 0), ("Inverted", 1)];
/// The third-person keyboard camera's up / down reads the other way round: retail's default 1 is "Normal" (user's
/// check with the arrow keys).
const INVERT_UD: &[(&str, u32)] = &[("Inverted", 0), ("Normal", 1)];
const NO_MOUSE: On = NoFit("no mouse on the Vita");
const PICTURE: On = NoFit("the system sets the picture");

/// The retail pages in configwi's order: (title, rows).
pub const PAGES: &[(&str, &[Row])] = &[
    (
        "Gameplay",
        &[
            Choice("Auto lock-on", 7, ON_OFF_0, Later),
            Own(super::menu::sound_volume_rows),
            Slider("Gamma (red)", 0x37, 0, 100, 1, PICTURE),
            Slider("Gamma (green)", 0x38, 0, 100, 1, PICTURE),
            Slider("Gamma (blue)", 0x39, 0, 100, 1, PICTURE),
            Own(super::menu::sort_rows),
        ],
    ),
    ("Chat Filters", &[Todo("Chat Filters")]),
    ("Font Colors", &[Todo("Font Colors")]),
    ("Windows", &[Todo("Window settings")]),
    ("Log", &[Todo("Log window categories")]),
    (
        "Misc.",
        &[
            Own(super::menu::damage_rows),
            Todo("Anonymous (Show / Hide)"),
            Choice("Shadows", 0x3a, &[("High", 2), ("Normal", 0), ("Off", 1)], Later),
            Own(super::menu::weather_rows),
            Slider("Characters shown", 0x3c, 25, 50, 1, NoFit("the Vita keeps its own limit for speed")),
            Bit("Status icon type", 0x99, 1 << 2, ["Standard", "Small"], Later),
            Choice("PC armor", 0xa5, &[("Show", 0), ("Hide", 1)], Later),
        ],
    ),
    (
        "Misc. 2",
        &[
            Slider("Clipping", 0x3e, 0, 25, 1, Vita),
            Choice("Footstep effects", 0x3f, ON_OFF_0, Vita),
            Slider("Animation frame rate", 0x40, 0, 3, 1, Later),
            Choice("Keyboard (USB)", 0x42, &[("Full", 0), ("Compact type 1", 1), ("Compact type 2", 2)], Vita),
            Slider("Aspect ratio", 0x43, 0, 5, 1, NoFit("the Vita's screen is 16:9")),
            Todo("Key Assignment (Full)"),
            Todo("Key Assignment (Compact)"),
            Choice("Macro palette", 0x9d, &[("Standard", 0), ("Long", 1)], Later),
            Choice("Macro palette position", 0x9e, &[("Top", 0), ("Bottom", 1)], Later),
        ],
    ),
    (
        "Misc. 3",
        &[
            Choice("Weapon effects", 0xbe, ON_OFF_0, Later),
            Choice("Style lock", 0xbf, &[("Off", 0), ("On", 1)], Later),
            Choice("Area name display", 0xc0, ON_OFF_1, Vita),
            Bit("Target expressions", 0x99, 1 << 7, ["On", "Off"], Later),
            Choice("Party status icons", 0xc2, ON_OFF_1, Vita),
            Choice("Status icon timers", 0xc3, ON_OFF_1, Vita),
            Bit("Furniture camera collision", 0x99, 1 << 6, ["On", "Off"], Later),
        ],
    ),
    (
        "Misc. 4",
        &[
            Choice(
                "Software keyboard",
                0xc9,
                &[("Standard", 0), ("Full", 1), ("Compact", 2)],
                NoFit("the Vita uses the system's keyboard"),
            ),
            Choice("Chat filter", 0xce, &[("Off", 0), ("Filter", 1), ("Filter + block", 2)], Later),
        ],
    ),
    ("Effects", &[Todo("Effect message filters")]),
    (
        "Mouse/Cam.",
        &[
            Choice("Mouse control", 0x90, &[("Type 1", 0), ("Type 2", 1)], NO_MOUSE),
            Choice("Screen edge panning", 0x8f, &[("Off", 0), ("On", 1)], NO_MOUSE),
            Choice("Chase camera", 0x91, &[("Off", 0), ("On", 1)], Later),
            Choice("Keyboard camera up / down", 0x8c, INVERT_UD, Vita),
            Choice("Keyboard camera left / right", 0x8b, INVERT, Vita),
            Own(super::menu::stick_cam_rows),
            Choice("Keyboard first-person up / down", 0x8e, INVERT, Vita),
            Choice("Keyboard first-person left / right", 0x8d, INVERT, Vita),
            Own(super::menu::stick_fp_rows),
        ],
    ),
    (
        "Global",
        &[
            Choice("Language filter", 0x18, ON_OFF_0, NoFit("not on the Vita yet (to revisit)")),
            Choice(
                "Auto-disconnect",
                0x41,
                &[
                    ("10 minutes", 10),
                    ("20 minutes", 20),
                    ("30 minutes", 30),
                    ("40 minutes", 40),
                    ("50 minutes", 50),
                    ("60 minutes", 60),
                    ("Off", u32::MAX),
                ],
                NoFit("not on the Vita yet (to revisit)"),
            ),
        ],
    ),
];

/// The note a greyed row ends with.
fn note(on: On) -> Option<&'static str> {
    match on {
        Vita => None,
        Later => Some("not on the Vita yet"),
        NoFit(why) => Some(why),
    }
}

/// A page's rows: "Label: value", greyed (Item::NotVita) where it does nothing here.
pub fn rows(page: usize, c: &Ctx, v: &mut Vec<(String, Item)>) {
    let Some((_, list)) = PAGES.get(page) else { return };
    let g = c.game;
    for row in list.iter() {
        let (label, value, item, on) = match *row {
            Choice(label, id, opts, on) => {
                let now = g.get(id);
                let i = opts.iter().position(|o| o.1 == now);
                let name = i.map_or_else(|| now.to_string(), |i| opts[i].0.to_string());
                let next = opts[i.map_or(0, |i| (i + 1) % opts.len())].1;
                (label, name, Item::Cfg(id, next), on)
            }
            Bit(label, id, mask, names, on) => {
                let set = g.get(id) & mask != 0;
                let next = if set { g.get(id) & !mask } else { g.get(id) | mask };
                (label, names[set as usize].to_string(), Item::Cfg(id, next), on)
            }
            Slider(label, id, lo, hi, _, on) => {
                let now = g.get_i(id);
                (
                    label,
                    if now > lo && now < hi {
                        format!("< {now} >")
                    } else if now <= lo {
                        format!("{now} >")
                    } else {
                        format!("< {now}")
                    },
                    Item::CfgSlide(id),
                    on,
                )
            }
            Own(f) => {
                f(c, v);
                continue;
            }
            Todo(label) => {
                v.push((label.to_string(), Item::NotVita(label, "not on the Vita yet")));
                continue;
            }
        };
        match note(on) {
            None => v.push((format!("{label}: {value}"), item)),
            // Greyed; picking it says why in the log (the panel is too narrow for the reason).
            Some(why) => v.push((format!("{label}: {value}"), Item::NotVita(label, why))),
        }
    }
}

/// A slider's (lo, hi, step), for LEFT / RIGHT and CROSS.
pub fn slider(id: u16) -> Option<(i32, i32, i32)> {
    PAGES.iter().flat_map(|p| p.1.iter()).find_map(|r| match *r {
        Slider(_, i, lo, hi, step, Vita) if i == id => Some((lo, hi, step)),
        _ => None,
    })
}
