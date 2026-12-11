//! A scripted test driver for unattended runs (Vita3K overnight tests): `ux0:data/vana-client/autotest.txt`, read
//! at start; without the file nothing here runs. Its clock starts at the first frame in the world (zoned in). Lines:
//!
//! ```text
//! # comment
//! 5     tap CROSS            # press for a tenth of a second (buttons joined by +: tap L1+CROSS)
//! +2    hold UP 1.5          # hold for the seconds given ('+' times count from the line before)
//! +1    stick 0 -1 2         # left stick x y (-1..1, y -1 forward) for the seconds given
//! +1    rstick 1 0 0.5       # right stick
//! +1    type !zone 103       # a typed line, as the START menu's (World::send_line)
//! +5    shot                 # a screenshot (run_NNN_shot_N.png)
//! +1    target Lucia         # target the nearest actor of that name (no view or wall test; "none" clears)
//! +1    weather 12           # force our weather to that number (the menu's Weather page; "server" ends it)
//! +1    weatherfx 60         # weather effects off / 25 / 50 / 60 / 75 / on / auto (the menu's Weather effects row)
//! +1    nearlayer off        # effect shells round the camera at quarter resolution on / off
//! +1    fxthreads 1          # the effects' element update on 1 thread / 3 (cores 0-2; the debug menu's row)
//! +1    scenery perdraw      # scenery buffers set per draw / `shared` (the debug menu's Scenery buffers row)
//! +1    chars 20             # draw at most the 20 nearest other characters (0: all; the Characters drawn row)
//! +1    fxbudget 300         # the effects budget in elements (0: none; the Effects budget row)
//! +1    spot 3               # go to test spot 3 (vita/spots.rs; the debug menu's Test spots)
//! +1    stats                # the status lines now, and their window starts again (a measurement per view)
//! +1    firstperson on       # first-person view on / off (level, along our facing: with !pos, facing 0, a view
//!                            # that repeats exactly)
//! +1    time 18              # set our clock to that hour, running on (the menu's Time page; "server" ends it)
//! +1    note engaged now     # a marker in the run log
//! +40   quit                 # /logout; the app exits when the server lets us go (about 30 s)
//! ```
//!
//! Every step is logged as it runs ("autotest: ...").

use super::sys::{Pad, button};
use std::time::Instant;

enum Act {
    Press(u32, f32),
    Stick(bool, [f32; 2], f32),
    Type(String),
    Shot,
    Target(String),
    Weather(Option<u16>),
    WeatherFx(u8),
    NearLayer(bool),
    FxThreads(usize),
    FirstPerson(bool),
    Stats,
    Scenery(bool),
    CharCap(usize),
    FxBudget(usize),
    Spot(usize),
    Time(Option<u16>),
    Note(String),
    Quit,
}

struct Step {
    at: f32,
    act: Act,
    text: String,
}

/// What a frame's steps ask of the world besides the pad.
pub enum Out {
    Type(String),
    Shot,
    Target(String),
    Weather(Option<u16>),
    WeatherFx(u8),
    FirstPerson(bool),
    Stats,
    Spot(usize),
    Time(Option<u16>),
    Quit,
}

pub struct Script {
    steps: Vec<Step>,
    next: usize,
    start: Option<Instant>,
    /// Presses and stick pushes running: (buttons or stick, until seconds).
    held: Vec<(u32, f32)>,
    sticks: [Option<([f32; 2], f32)>; 2],
}

fn button_of(name: &str) -> Option<u32> {
    Some(match name.to_ascii_uppercase().as_str() {
        "SELECT" => button::SELECT,
        "START" => button::START,
        "UP" => button::UP,
        "RIGHT" => button::RIGHT,
        "DOWN" => button::DOWN,
        "LEFT" => button::LEFT,
        "L" | "L1" | "LTRIGGER" => button::L_TRIGGER,
        "R" | "R1" | "RTRIGGER" => button::R_TRIGGER,
        "L2" => button::L2,
        "R2" => button::R2,
        "L3" => button::L3,
        "R3" => button::R3,
        "TRIANGLE" => button::TRIANGLE,
        "CIRCLE" => button::CIRCLE,
        "CROSS" => button::CROSS,
        "SQUARE" => button::SQUARE,
        _ => return None,
    })
}

fn buttons_of(s: &str) -> Option<u32> {
    s.split('+').try_fold(0, |m, b| button_of(b).map(|v| m | v))
}

impl Script {
    /// The script beside the logs, if there is one; a bad line is logged and skipped.
    pub fn load(path: &std::path::Path) -> Option<Script> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut steps = Vec::new();
        let mut t = 0.0f32;
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split(" #").next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (time, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim();
            let at = match time.strip_prefix('+') {
                Some(d) => d.parse::<f32>().ok().map(|d| t + d),
                None => time.parse::<f32>().ok(),
            };
            let (verb, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let args = args.trim();
            let nums: Vec<f32> = args.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let act = match verb {
                "tap" => buttons_of(args).map(|b| Act::Press(b, 0.1)),
                "hold" => {
                    let mut it = args.split_whitespace();
                    match (it.next().and_then(buttons_of), it.next().and_then(|x| x.parse().ok())) {
                        (Some(b), Some(s)) => Some(Act::Press(b, s)),
                        _ => None,
                    }
                }
                "stick" | "rstick" if nums.len() == 3 => {
                    Some(Act::Stick(verb == "rstick", [nums[0], nums[1]], nums[2]))
                }
                "type" if !args.is_empty() => Some(Act::Type(args.to_string())),
                "shot" => Some(Act::Shot),
                "target" if !args.is_empty() => Some(Act::Target(args.to_string())),
                "weather" if !args.is_empty() => Some(Act::Weather(args.trim().parse().ok())),
                "weatherfx" => Some(Act::WeatherFx(match args.trim() {
                    "off" => 0,
                    "25" => 1,
                    "50" => 2,
                    "60" => 3,
                    "75" => 4,
                    "auto" => 6,
                    _ => 5,
                })),
                "nearlayer" => Some(Act::NearLayer(args.trim() != "off")),
                "fxthreads" => Some(Act::FxThreads(args.trim().parse().unwrap_or(3))),
                "firstperson" => Some(Act::FirstPerson(args.trim() != "off")),
                "stats" => Some(Act::Stats),
                "spot" => args.trim().parse().ok().map(Act::Spot),
                "scenery" => Some(Act::Scenery(args.trim() != "perdraw")),
                "chars" => Some(Act::CharCap(args.trim().parse().unwrap_or(0))),
                "fxbudget" => Some(Act::FxBudget(args.trim().parse().unwrap_or(0))),
                "time" if !args.is_empty() => Some(Act::Time(args.trim().parse().ok())),
                "note" => Some(Act::Note(args.to_string())),
                "quit" => Some(Act::Quit),
                _ => None,
            };
            match (at, act) {
                (Some(at), Some(act)) => {
                    t = at;
                    steps.push(Step { at, act, text: line.to_string() });
                }
                _ => log::warn!("autotest.txt line {}: {raw:?} not understood", n + 1),
            }
        }
        log::info!("autotest: {} steps from {}", steps.len(), path.display());
        Some(Script { steps, next: 0, start: None, held: Vec::new(), sticks: [None, None] })
    }

    /// This frame's pad with the script's presses and pushes on top, and what else its due steps ask.
    pub fn frame(&mut self, mut pad: Pad, out: &mut Vec<Out>) -> Pad {
        let now = self.start.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        while let Some(s) = self.steps.get(self.next).filter(|s| s.at <= now) {
            log::info!("autotest {:.1}s: {}", now, s.text);
            match &s.act {
                Act::Press(b, d) => self.held.push((*b, now + d)),
                Act::Stick(right, v, d) => self.sticks[*right as usize] = Some((*v, now + d)),
                Act::Type(l) => out.push(Out::Type(l.clone())),
                Act::Shot => out.push(Out::Shot),
                Act::Target(n) => out.push(Out::Target(n.clone())),
                Act::Weather(w) => out.push(Out::Weather(*w)),
                Act::WeatherFx(l) => out.push(Out::WeatherFx(*l)),
                Act::FirstPerson(on) => out.push(Out::FirstPerson(*on)),
                Act::Stats => out.push(Out::Stats),
                Act::Spot(i) => out.push(Out::Spot(*i)),
                Act::Scenery(on) => {
                    crate::render::zone::SHARED_BUFFERS.store(*on, std::sync::atomic::Ordering::Relaxed);
                    log::info!("scenery buffers {}", if *on { "shared" } else { "per draw" });
                }
                Act::CharCap(c) => {
                    super::world::CHAR_CAP.store(*c, std::sync::atomic::Ordering::Relaxed);
                    log::info!(
                        "characters drawn: {}",
                        if *c == 0 { "all".to_string() } else { format!("nearest {c}") }
                    );
                }
                Act::FxThreads(t) => {
                    crate::render::effects::FX_THREADS.store(*t, std::sync::atomic::Ordering::Relaxed);
                    log::info!("effects update threads: {t}");
                }
                Act::NearLayer(on) => {
                    crate::render::effects::NEAR_LAYER.store(*on, std::sync::atomic::Ordering::Relaxed);
                    log::info!("near effects at quarter resolution {}", if *on { "on" } else { "off" });
                }
                Act::FxBudget(b) => {
                    crate::render::effects::FX_BUDGET.store(*b, std::sync::atomic::Ordering::Relaxed);
                    log::info!(
                        "effects budget: {}",
                        if *b == 0 { "none".to_string() } else { format!("{b} elements") }
                    );
                }
                Act::Time(h) => out.push(Out::Time(*h)),
                Act::Note(_) => {}
                Act::Quit => out.push(Out::Quit),
            }
            self.next += 1;
        }
        self.held.retain(|&(_, until)| until > now);
        for &(b, _) in &self.held {
            pad.buttons |= b;
        }
        for (k, s) in self.sticks.iter_mut().enumerate() {
            match s {
                Some((v, until)) if *until > now => {
                    if k == 0 {
                        pad.left = *v;
                    } else {
                        pad.right = *v;
                    }
                }
                _ => *s = None,
            }
        }
        pad
    }
}
