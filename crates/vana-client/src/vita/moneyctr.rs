//! The gil selector (retail's "menu    moneyctr", FUN_10140bc0; client/shop.rs / post.rs keys): a value stepped by
//! one decimal digit at a time instead of the system keyboard. UP / DOWN add / take the step, RIGHT moves the step a
//! digit down (at 1: the value to 0), LEFT a digit up (when it would pass the most: the value to the most, retail's
//! "All"); held UP / DOWN repeat. CROSS sets the value, CIRCLE leaves it. Used by Set Bazaar's prices and the
//! trade window's gil.

use super::*;

/// Held UP / DOWN: the first repeat after this, then one every REPEAT_EVERY.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(70);
/// The step's digit (retail's 0x80a06040 tint).
const DIGIT: [u8; 4] = [255, 170, 90, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
const DIM: [u8; 4] = [170, 170, 200, 255];
/// The window: right of the left-side list, above the chat log and party panel.
const AT: (f32, f32, f32, f32) = (380.0, 330.0, 480.0, 104.0);

/// What the value is for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Ask {
    /// A Set Bazaar price for this inventory slot.
    Bazaar(u8),
    /// The gil we offer in a trade (at most what we hold).
    TradeGil,
}

pub(super) struct MoneyCtr {
    pub ask: Ask,
    pub title: String,
    pub step: u32,
    pub max: u32,
    pub value: u32,
    /// The held UP / DOWN button and when it repeats next.
    repeat: Option<(u32, Instant)>,
}

impl MoneyCtr {
    /// Starts at `value` (held to `max`) with the step at 1, as retail's opens.
    pub fn new(ask: Ask, title: String, max: u32, value: u32) -> MoneyCtr {
        MoneyCtr { ask, title, step: 1, max, value: value.min(max), repeat: None }
    }

    /// One key, retail's rule.
    fn key(&mut self, b: u32) {
        let (step, max, v) = (self.step, self.max, self.value);
        match b {
            button::DOWN if v >= step => self.value = v - step,
            button::UP if v < max => self.value = (v + step).min(max),
            button::RIGHT if step > 1 => self.step = step / 10,
            button::RIGHT => self.value = 0,
            button::LEFT if max / step.max(1) < 10 => self.value = max,
            button::LEFT => self.step = step * 10,
            _ => {}
        }
    }

    /// The value as drawn: thousands separated, with leading zeros up to the step's digit (FUN_101409f0), split
    /// round that digit.
    fn parts(&self) -> (String, String, String) {
        let shown = if self.value < self.step { self.step + self.value } else { self.value };
        let mut text = gil_text(shown);
        if self.value < self.step {
            text.replace_range(0..1, "0");
        }
        // The step's digit, counted from the right: its power of ten plus a comma every three.
        let d = self.step.max(1).ilog10() as usize;
        let at = text.len() - 1 - (d + d / 3);
        (text[..at].to_string(), text[at..at + 1].to_string(), text[at + 1..].to_string())
    }
}

impl World {
    /// The selector's buttons; it takes every button while open.
    pub(super) fn money_buttons(&mut self, pressed: u32, held: u32) -> bool {
        let Some(m) = &mut self.money else { return false };
        let now = Instant::now();
        for b in [button::UP, button::DOWN, button::LEFT, button::RIGHT] {
            if pressed & b != 0 {
                m.key(b);
                m.repeat = matches!(b, button::UP | button::DOWN).then_some((b, now + REPEAT_DELAY));
            }
        }
        if let Some((b, next)) = m.repeat {
            if held & b == 0 {
                m.repeat = None;
            } else if now >= next && pressed & b == 0 {
                m.key(b);
                m.repeat = Some((b, next + REPEAT_EVERY));
            }
        }
        if pressed & button::CROSS != 0 {
            let m = self.money.take().unwrap();
            self.money_set(m.ask, Some(m.value));
        } else if pressed & button::CIRCLE != 0 {
            let m = self.money.take().unwrap();
            self.money_set(m.ask, None);
        }
        true
    }

    /// The value chosen (None: left).
    fn money_set(&mut self, ask: Ask, value: Option<u32>) {
        match ask {
            Ask::Bazaar(slot) => self.bazaar_priced(slot, value),
            Ask::TradeGil => self.trade_gil_set(value),
        }
        self.rows_stale.set(true);
    }

    pub(super) fn draw_money(&self, hud: &mut Hud) {
        let Some(m) = &self.money else { return };
        let (x, y, w, h) = AT;
        hud.panel(x, y, w, h, 1.0);
        hud.say(&m.title, x + 12.0, y + 8.0, [200, 200, 255, 255]);
        // The value right-aligned in its box, the step's digit tinted, then " G / the most G".
        let (head, digit, tail) = m.parts();
        let enc = dat::font::encode_sjis;
        let (bx, by, bw) = (x + 12.0, y + 32.0, 180.0);
        hud.rect(bx, by - 2.0, bw, 22.0, [120, 50, 40, 200]);
        let right = bx + bw - 8.0;
        let tw = hud.width(&enc(&tail)) as f32;
        let dw = hud.width(&enc(&digit)) as f32;
        let hw = hud.width(&enc(&head)) as f32;
        hud.text(&enc(&head), right - tw - dw - hw, by, WHITE);
        hud.text(&enc(&digit), right - tw - dw, by, DIGIT);
        hud.text(&enc(&tail), right - tw, by, WHITE);
        hud.say(&format!("G  / {} G", gil_text(m.max)), bx + bw + 8.0, by, WHITE);
        let left = if m.max / m.step.max(1) < 10 { "All" } else { "digit up" };
        let right = if m.step > 1 { "digit down" } else { "0" };
        hud.say(
            &format!("UP / DOWN: +/- {}   LEFT: {left}   RIGHT: {right}", gil_text(m.step)),
            x + 12.0,
            y + 58.0,
            DIM,
        );
        hud.say("CROSS: set   CIRCLE: back", x + 12.0, y + 78.0, DIM);
    }
}

/// inventory.rs gil_text (desktop-only): thousands separated.
pub(super) fn gil_text(g: u32) -> String {
    match g {
        0..1000 => format!("{g}"),
        1000..1_000_000 => format!("{},{:03}", g / 1000, g % 1000),
        _ => format!("{},{:03},{:03}", g / 1_000_000, g / 1000 % 1000, g % 1000),
    }
}
