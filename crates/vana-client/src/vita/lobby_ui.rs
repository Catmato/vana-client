//! The lobby screens' retail art (the desktop's render/screens.rs and client/game_ui.rs pieces the login, title and
//! select screens use, drawn through render/vita/ui2d.rs): the title logo and its five buttons, the help strip, window
//! frames, the Config pages' buttons and captions, the hand cursor and the select screen's name list. Their game
//! data: lobby UI file 39541 with its companions, the window style, the lobby message groups.

use crate::dat::DatIndex;
use crate::dat::msg::Messages;
use crate::dat::ui::{Cell, LOBBY_US, Menu, SpriteLib, UiFile, WINDOW_STYLE_BASE, companions};
use crate::render::ui2d::Quads;
use anyhow::{Context, Result};
use std::collections::HashMap;

/// Title buttons, top to bottom (Select, Create, Delete, Config, Back), as children 1..5 of "menu    loby2win"
/// (1-based sprite ids, enabled / disabled; render/screens.rs TITLE_BUTTONS).
const TITLE_BUTTONS: [(u16, u16); 5] = [(0x7f, 0x80), (0x81, 0x82), (0x83, 0x84), (0x85, 0x85), (0xb8, 0xb8)];
/// Expansion logos (0-based sprite ids): RoZ, CoP, ToAU, WotG, ACP, MKD, ASA, Visions, Scars, Abyssea, Adoulin.
const TITLE_LOGOS: [u16; 11] = [0x8d, 0x9d, 0x9f, 0xac, 0xad, 0xae, 0xaf, 0xb1, 0xb2, 0xb3, 0xb4];
/// Wardrobe 3..8 icons on the title (sprites 227 + i).
const WARDROBE_ICONS: usize = 227;
/// Design-space shift that centres the logo art when no expansion logos show.
const CENTRE_SHIFT: f32 = 100.0;

pub const WHITE: [u8; 4] = [255, 255, 255, 255];
pub const GREY: [u8; 4] = [150, 150, 150, 255];
pub const YELLOW: [u8; 4] = [255, 255, 110, 255];

/// What the lobby screens draw from, loaded once at start.
pub struct Art {
    pub ui: UiFile,
    pub style: SpriteLib,
    msgs: HashMap<u8, Messages>,
    areas: Option<Messages>,
    /// FFXiMain's error table: (code, kind, group, id) rows.
    errors: Vec<[u32; 4]>,
    /// The creator's STR..CHR by race and job (8 x 6 x 7, FUN_102306d0's table).
    pub stats: Vec<u8>,
}

impl Art {
    pub fn load(index: &DatIndex, ffximain: &[u8]) -> Result<Self> {
        let parse = |id: u32| -> Result<UiFile> { UiFile::parse(&index.read(id)?) };
        let mut ui = parse(LOBBY_US)?;
        for &c in companions(LOBBY_US) {
            ui.absorb(parse(c)?, true);
        }
        let style =
            parse(WINDOW_STYLE_BASE)?.libs.into_iter().next().context("window style file has no sprite library")?;
        let msgs = [1u8, 3, 6, 7, 8, 10, 0x1b]
            .into_iter()
            .filter_map(|g| {
                let f = crate::dat::msg::group_file(ffximain, 1, g)?;
                Some((g, Messages::load(index, f).map_err(|e| log::warn!("lobby message group {g:#x}: {e:#}")).ok()?))
            })
            .collect();
        let areas = Messages::load(index, 0xd8aa).map_err(|e| log::warn!("area names: {e:#}")).ok();
        let t = crate::dat::tables::of(ffximain)?;
        let errors = crate::dat::battle::va_bytes(ffximain, t.errors, 16 * 128)
            .map(|b| {
                b.chunks(16)
                    .map(|r| std::array::from_fn(|k| u32::from_le_bytes(r[k * 4..k * 4 + 4].try_into().unwrap())))
                    .take_while(|r: &[u32; 4]| r[0] != 9999)
                    .collect()
            })
            .unwrap_or_default();
        let stats = crate::dat::battle::va_bytes(ffximain, t.stats, 8 * 6 * 7).map(<[u8]>::to_vec).unwrap_or_default();
        Ok(Self { ui, style, msgs, areas, errors, stats })
    }

    /// A lobby message's Shift-JIS bytes (group, id), else the fallback's.
    pub fn msg_raw(&self, group: u8, id: usize, fallback: &str) -> Vec<u8> {
        self.msgs.get(&group).and_then(|m| m.raw(id)).unwrap_or_else(|| crate::dat::font::encode_sjis(fallback))
    }

    pub fn msg(&self, group: u8, id: usize, fallback: &str) -> String {
        crate::dat::font::decode_sjis(&self.msg_raw(group, id, fallback))
    }

    /// The area's name (group 4).
    pub fn area_raw(&self, zone: u16) -> Vec<u8> {
        self.areas.as_ref().and_then(|m| m.raw(zone as usize)).unwrap_or_else(|| b"unknown".to_vec())
    }

    /// "FFXI-NNNN" and its second line from the error table (client/game_ui.rs error_text).
    pub fn error_text(&self, code: u32) -> String {
        let head = printf(&self.msg(7, 1, "FFXI-%04d"), &[&code.to_string()]);
        match self.errors.iter().find(|r| r[0] == code) {
            Some(&[_, 2, g, id]) => format!("{head}\n{}", self.msg(g as u8, id as usize, "")),
            _ => head,
        }
    }

    fn lib(&self, name: &str) -> Option<&SpriteLib> {
        self.ui.lib(name)
    }

    pub fn menu(&self, name: &str) -> Option<&Menu> {
        self.ui.menu(name)
    }
}

/// printf for the client's formats: %s, %c and %d with an optional width (client/select.rs printf).
pub fn printf(fmt: &str, args: &[&str]) -> String {
    let (mut out, mut it, mut chars) = (String::new(), args.iter(), fmt.chars().peekable());
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut spec = String::new();
        while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit()) {
            spec.push(d);
            chars.next();
        }
        match chars.next() {
            Some('s' | 'c') => out.push_str(it.next().copied().unwrap_or("")),
            Some('d') => {
                let v = it.next().copied().unwrap_or("0");
                let w: usize = spec.parse().unwrap_or(0);
                out.push_str(&if spec.starts_with('0') { format!("{v:0>w$}") } else { format!("{v:>w$}") });
            }
            Some(o) => out.push(o),
            None => out.push('%'),
        }
    }
    out
}

/// Where text goes over the art (screen pixels; `centre`: x is the middle).
#[derive(Clone, Copy, Default)]
pub struct Slot {
    pub x: f32,
    pub y: f32,
}

/// What the title draws (render/screens.rs TitleState, without the modern layer).
pub struct Title {
    /// The five buttons, the highlighted one and which are enabled; None on the login screen.
    pub buttons: Option<(usize, [bool; 5])>,
    /// Expansions the server enables (lobby bits, bit 1 Zilart ..).
    pub owned: u32,
    /// The account's features word (bits 2..7: mog wardrobes 3..8).
    pub wardrobes: u32,
    /// The hand's animation frame, or None while a window over the title has the focus.
    pub hand: Option<usize>,
}

/// The title screen (render/screens.rs title_screen): the logo art in the 1024 x 768 design stretched to the screen,
/// the help strip, the buttons and logos. Returns the help line's and the version's places.
pub fn title(q: &mut Quads, art: &Art, w: f32, h: f32, st: &Title) -> (Option<Slot>, Slot) {
    let ui = &art.ui;
    let (sx, sy) = (w / 1024.0, h / 768.0);
    let owned = st.owned >> 1;
    let shift = if owned == 0 { CENTRE_SHIFT } else { 0.0 };
    let version = Slot { x: w - 512.0 + 370.0, y: h - 448.0 + 364.0 };
    let Some(lib) = art.lib("menu    lobbywin") else { return (None, version) };
    if st.buttons.is_some() {
        q.sprite(ui, lib, 0xba, (shift * sx).trunc(), 0.0, sx, sy, 0xf080_8080);
    }
    if let Some(c) = lib.sprites.first().and_then(|s| s.cells.first()) {
        q.cell_rect(ui, c, -15.0, -15.0, w / 2.0 + 15.0, h / 2.0 + 15.0, 2.0, 2.0, 0x4080_8080, 0);
    }
    if let Some(s) = lib.sprites.first() {
        for c in s.cells.iter().skip(1) {
            q.cell(ui, c, shift * sx, 0.0, sx, sy, 0xf080_8080, 0);
        }
    }
    let help = help_frame(q, art, w, h);
    if let (Some(m), Some((selected, enabled))) = (art.menu("menu    loby2win"), st.buttons) {
        for (i, &(on, off)) in TITLE_BUTTONS.iter().enumerate() {
            let Some(c) = m.elements.iter().find(|e| e.id as usize == i + 1) else { continue };
            let sprite = if enabled[i] { on } else { off };
            let cx = (((m.elements[0].x + c.x) as f32 + shift) * sx).trunc();
            let cy = ((m.elements[0].y + c.y) as f32 * sy).trunc();
            let chosen = i == selected;
            let tint = if chosen { 0x8080_5020 } else { 0x8080_8080 };
            let d = if chosen { -1.0 } else { 0.0 };
            q.sprite(ui, lib, sprite as usize - 1, cx + d, cy + d, sx, sy, tint);
            if chosen && let (Some(frame), Some(anc)) = (st.hand, art.lib("anc     anc_s")) {
                let hx = |e: &crate::dat::ui::MenuElement| i16::from_le_bytes([e.head[6], e.head[7]]);
                let hy = |e: &crate::dat::ui::MenuElement| i16::from_le_bytes([e.head[8], e.head[9]]);
                let (ox, oy) = ((hx(c) + hx(&m.elements[0])) as f32, (hy(c) + hy(&m.elements[0])) as f32);
                q.sprite(ui, anc, frame % anc.sprites.len().max(1), cx + ox, cy + oy, 1.0, 1.0, 0x8080_8080);
            }
        }
    }
    for (_, &logo) in TITLE_LOGOS.iter().enumerate().filter(|(i, _)| owned & (1 << i) != 0) {
        q.sprite(ui, lib, logo as usize, 0.0, 0.0, sx, sy, 0xff80_8080);
    }
    if st.buttons.is_some() {
        for i in 0..6 {
            let on = st.wardrobes >> (i + 2) & 1 != 0;
            let (x, y) = (((74 + 21 * i) as f32 * w / 640.0).trunc(), (360.0 * h / 480.0).trunc());
            let (tint, blend) = if on { (0xff80_8080, 0) } else { (0x5040_4040, 0x44) };
            q.sprite_from(ui, lib, WARDROBE_ICONS + i, 0, x, y, sx * 1.7, sy * 1.8, tint, blend);
        }
    }
    (help, version)
}

/// Window placement (FUN_101160d0): file pos, shifted by W - 512 / H - 448 when anchored right / bottom.
fn window_pos(m: &Menu, w: f32, h: f32) -> (f32, f32) {
    let e = &m.elements[0];
    let (mut x, mut y) = (e.x as f32, e.y as f32);
    let anchor = e.head[0x13];
    if anchor & 1 != 0 {
        x += w - 512.0;
    }
    if anchor & 2 != 0 {
        y += h - 448.0;
    }
    (x, y)
}

/// The frame rectangle: window pos + header (+0x0e, +0x10), size from the header.
pub fn frame_rect(m: &Menu, w: f32, h: f32) -> (f32, f32, f32, f32) {
    let e = &m.elements[0];
    let (x, y) = window_pos(m, w, h);
    let ox = i16::from_le_bytes([e.head[0x0e], e.head[0x0f]]) as f32;
    let oy = i16::from_le_bytes([e.head[0x10], e.head[0x11]]) as f32;
    (x + ox, y + oy, e.w as f32, e.h as f32)
}

/// The help strip (lobyhelp, the screen's width); its line's place (centred at x).
pub fn help_frame(q: &mut Quads, art: &Art, w: f32, h: f32) -> Option<Slot> {
    let m = art.menu("menu    lobyhelp")?;
    let (fx, fy, _, fh) = frame_rect(m, w, h);
    q.frame(&art.ui, &art.style, fx, fy, w, fh, 0x8080_8080, 0);
    Some(Slot { x: w / 2.0, y: fy + 5.0 })
}

/// A window-style frame at window alpha `a` (alpha blended below 1).
pub fn frame(q: &mut Quads, art: &Art, x: f32, y: f32, w: f32, h: f32) {
    q.frame(&art.ui, &art.style, x, y, w, h, 0x8080_8080, 0);
}

/// The hand cursor (anc_s, six frames) at (x, y).
pub fn hand(q: &mut Quads, art: &Art, x: f32, y: f32, frame: usize) {
    if let Some(anc) = art.lib("anc     anc_s") {
        q.sprite(&art.ui, anc, frame % anc.sprites.len().max(1), x, y, 1.0, 1.0, 0x8080_8080);
    }
}

/// The Config pages' caption glyphs (render/screens.rs CAPTION_GLYPHS): the bold set at the top of "font    font",
/// (char, u, v, w, h, top within the 13-px line).
const CAPTION_GLYPHS: [(char, u8, u8, u8, u8, u8); 92] = [
    ('!', 12, 0, 6, 11, 0),
    ('"', 21, 0, 8, 5, 0),
    ('#', 30, 0, 10, 11, 0),
    ('$', 40, 0, 10, 11, 0),
    ('%', 50, 0, 10, 11, 0),
    ('&', 60, 0, 10, 11, 0),
    ('\'', 73, 1, 4, 6, 1),
    ('(', 80, 0, 6, 12, 0),
    (')', 93, 0, 6, 12, 0),
    ('*', 100, 0, 10, 11, 0),
    ('+', 111, 1, 8, 10, 1),
    (',', 2, 17, 5, 7, 4),
    ('-', 11, 13, 8, 11, 0),
    ('.', 23, 13, 4, 11, 0),
    ('/', 30, 16, 9, 8, 3),
    ('0', 40, 13, 9, 12, 0),
    ('1', 51, 13, 7, 11, 0),
    ('2', 61, 13, 8, 11, 0),
    ('3', 70, 13, 9, 11, 0),
    ('4', 80, 13, 9, 11, 0),
    ('5', 91, 13, 8, 11, 0),
    ('6', 101, 13, 8, 11, 0),
    ('7', 111, 13, 8, 11, 0),
    ('8', 0, 26, 9, 11, 0),
    ('9', 10, 26, 8, 11, 0),
    (':', 19, 28, 4, 8, 2),
    (';', 24, 26, 6, 11, 0),
    ('<', 30, 26, 8, 11, 0),
    ('=', 39, 26, 8, 10, 0),
    ('>', 48, 26, 8, 11, 0),
    ('?', 56, 26, 9, 11, 0),
    ('@', 66, 26, 9, 11, 0),
    ('A', 77, 26, 9, 11, 0),
    ('B', 87, 26, 9, 11, 0),
    ('C', 97, 26, 9, 12, 0),
    ('D', 107, 26, 9, 11, 0),
    ('E', 0, 39, 9, 11, 0),
    ('F', 10, 39, 9, 11, 0),
    ('G', 20, 39, 9, 12, 0),
    ('H', 31, 39, 9, 11, 0),
    ('I', 42, 39, 6, 11, 0),
    ('J', 48, 39, 9, 12, 0),
    ('K', 58, 39, 9, 11, 0),
    ('L', 69, 39, 9, 11, 0),
    ('M', 80, 39, 9, 11, 0),
    ('N', 91, 39, 9, 11, 0),
    ('O', 102, 39, 9, 12, 0),
    ('P', 113, 39, 9, 11, 0),
    ('Q', 0, 52, 9, 12, 0),
    ('R', 11, 52, 10, 11, 0),
    ('S', 22, 52, 9, 12, 0),
    ('T', 31, 52, 9, 11, 0),
    ('U', 41, 52, 9, 12, 0),
    ('V', 52, 52, 10, 11, 0),
    ('W', 63, 52, 9, 11, 0),
    ('X', 76, 52, 9, 11, 0),
    ('Y', 88, 52, 9, 11, 0),
    ('Z', 99, 52, 9, 11, 0),
    ('[', 114, 52, 7, 11, 0),
    ('\\', 1, 65, 9, 11, 0),
    (']', 12, 65, 7, 11, 0),
    ('^', 21, 65, 8, 7, 0),
    ('_', 31, 65, 8, 11, 0),
    ('`', 42, 65, 5, 7, 0),
    ('a', 49, 67, 8, 9, 2),
    ('b', 58, 65, 9, 11, 0),
    ('c', 68, 67, 9, 9, 2),
    ('d', 78, 65, 9, 11, 0),
    ('e', 89, 67, 9, 9, 2),
    ('f', 99, 65, 7, 11, 0),
    ('g', 107, 67, 9, 12, 2),
    ('h', 0, 78, 9, 11, 0),
    ('i', 10, 78, 5, 11, 0),
    ('j', 16, 78, 8, 14, 0),
    ('k', 25, 78, 9, 11, 0),
    ('l', 35, 78, 6, 11, 0),
    ('m', 42, 80, 9, 9, 2),
    ('n', 56, 80, 9, 9, 2),
    ('o', 66, 80, 9, 9, 2),
    ('p', 76, 80, 9, 12, 2),
    ('q', 87, 80, 9, 13, 2),
    ('r', 98, 80, 7, 9, 2),
    ('s', 106, 80, 9, 9, 2),
    ('t', 0, 92, 6, 10, 1),
    ('u', 7, 93, 9, 9, 2),
    ('v', 17, 93, 9, 9, 2),
    ('w', 27, 93, 9, 9, 2),
    ('x', 39, 93, 9, 9, 2),
    ('y', 50, 93, 9, 12, 2),
    ('z', 60, 93, 8, 9, 2),
    ('{', 70, 92, 8, 11, 1),
    ('}', 91, 92, 8, 11, 1),
];

/// A space between caption words.
const CAPTION_SPACE: f32 = 5.0;

/// A button caption as the Config pages' sprites build theirs (render/screens.rs push_label with the shadow): the
/// glyphs at (+2, +2), alpha 49, subtracted, then additive. Returns the end x.
pub fn label(q: &mut Quads, art: &Art, s: &str, x: f32, y: f32, tint: u32) -> f32 {
    let glyph = |c: char| CAPTION_GLYPHS.iter().find(|g| g.0 == c);
    let cell = |g: &(char, u8, u8, u8, u8, u8), alpha: u8, blend: [u8; 4]| {
        let (w, h) = (g.3 as i16, g.4 as i16);
        Cell {
            corners: [[0, 0], [w, 0], [0, h], [w, h]],
            size: [g.3 as u16, g.4 as u16],
            uv: [g.1 as u16, g.2 as u16],
            flip: 0,
            colors: [[0x80, 0x80, 0x80, alpha]; 4],
            blend,
            texture: "font    font".into(),
        }
    };
    let mut pass = |ox: f32, oy: f32, alpha: u8, blend: [u8; 4], tint: u32| {
        let mut cx = x + ox;
        for c in s.chars() {
            match glyph(c) {
                Some(g) => {
                    q.cell(&art.ui, &cell(g, alpha, blend), cx, y + oy + g.5 as f32, 1.0, 1.0, tint, 0);
                    cx += g.3 as f32;
                }
                None => cx += CAPTION_SPACE,
            }
        }
        cx
    };
    pass(2.0, 2.0, 49, [1, 2, 0, 1], 0x8080_8080);
    pass(0.0, 0.0, 192, [1, 0, 2, 1], tint)
}

pub fn label_width(s: &str) -> f32 {
    s.chars().map(|c| CAPTION_GLYPHS.iter().find(|g| g.0 == c).map_or(CAPTION_SPACE, |g| g.3 as f32)).sum()
}

/// A sprite's cells not taken from the font texture (a button's blank body).
fn sprite_base(q: &mut Quads, art: &Art, k: usize, x: f32, y: f32, tint: u32, blend_word: u32) {
    let Some(s) = art.lib("menu    windowps").and_then(|l| l.sprites.get(k)) else { return };
    for c in s.cells.iter().filter(|c| !c.texture.starts_with("font")) {
        q.cell(&art.ui, c, x, y, 1.0, 1.0, tint, blend_word);
    }
}

fn cell_stretch(
    q: &mut Quads,
    art: &Art,
    k: usize,
    cell: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    tint: u32,
    blend: u32,
) {
    let Some(c) = art.lib("menu    windowps").and_then(|l| l.sprites.get(k)).and_then(|s| s.cells.get(cell)) else {
        return;
    };
    let (cw, ch) = (c.size[0] as f32, c.size[1] as f32);
    q.cell_rect(&art.ui, c, x, y, cw, ch, w / cw.max(1.0), h / ch.max(1.0), tint, blend);
}

/// A blank Config page button (client/settings.rs button): windowps 105 (88 px) or 379 (64 px) over its dark copy
/// at (+2, +2); other widths stretch 105's two cells.
pub fn button(q: &mut Quads, art: &Art, r: [f32; 4], tint: u32) {
    let k = match r[2] as u32 {
        88 => Some(105),
        64 => Some(379),
        _ => None,
    };
    if let Some(k) = k {
        sprite_base(q, art, k, r[0] + 2.0, r[1] + 2.0, 0x8001_0101, 0x44);
        sprite_base(q, art, k, r[0], r[1], tint, 0);
        return;
    }
    let left = (r[2] - 40.0).max(8.0);
    for (dx, t, blend) in [(2.0, 0x8001_0101, 0x44), (0.0, tint, 0)] {
        cell_stretch(q, art, 105, 0, r[0] + dx, r[1] + dx, left, r[3], t, blend);
        cell_stretch(q, art, 105, 1, r[0] + dx + left, r[1] + dx, r[2] - left, r[3], t, blend);
    }
}

/// A button with its caption centred, as the login form's (client/mod.rs login_window): gold one pixel up-left
/// when chosen, grey when off.
pub fn captioned(q: &mut Quads, art: &Art, r: [f32; 4], name: &str, on: bool, enabled: bool) {
    let d = if on { -1.0 } else { 0.0 };
    let tint = if !enabled {
        0x8040_4040
    } else if on {
        0x8080_5020
    } else {
        0x8080_8080
    };
    button(q, art, [r[0] + d, r[1] + d, r[2], r[3]], tint);
    let lx = r[0] + ((r[2] - label_width(name)) / 2.0).round();
    label(q, art, name, lx + d, r[1] + 1.0 + d, tint);
}

/// The select screen's list ("menu    dbnamese", render/screens.rs select_list): the 640 x 480 window at
/// (W - 640, H - 480), its grid sprite 78, each slot's sprite 77 (used / empty, the cursor's gold a pixel up-left).
/// Returns the 16 slot rects.
pub fn select_list(
    q: &mut Quads,
    art: &Art,
    w: f32,
    h: f32,
    cursor: usize,
    used: &[bool],
    hand_frame: Option<usize>,
) -> Vec<[f32; 4]> {
    let (Some(lib), Some(m)) = (art.lib("menu    lobbywin"), art.menu("menu    dbnamese")) else {
        return Vec::new();
    };
    let ui = &art.ui;
    let (ox, oy) = (w - 640.0, h - 480.0);
    q.sprite(ui, lib, 78, ox, oy, 1.0, 1.0, 0x8080_8080);
    let mut rects = vec![[0.0f32; 4]; 16];
    for c in m.elements.iter().skip(1).filter(|c| (1..=16).contains(&c.id)) {
        let i = c.id as usize - 1;
        let (x, y) = (ox + c.x as f32, oy + c.y as f32);
        rects[i] = [x, y, c.w as f32, c.h as f32];
        let (tint, d) = match (used.get(i).copied().unwrap_or(false), i == cursor) {
            (true, false) => (0x8080_8080, 0.0),
            (true, true) => (0x8080_5020, -1.0),
            (false, false) => (0x3080_8080, 0.0),
            (false, true) => (0x4040_2810, 1.0),
        };
        q.sprite(ui, lib, 77, x + d, y + d, 1.0, 1.0, tint);
        if i == cursor
            && let (Some(frame), Some(anc)) = (hand_frame, art.lib("anc     anc_s"))
        {
            q.sprite(ui, anc, frame % anc.sprites.len().max(1), x, y, 1.0, 1.0, 0x8080_8080);
        }
    }
    rects
}

/// The select screen's overlay sprite 143 (from its second cell) and the faint frame over the whole screen
/// (client/select.rs draw).
pub fn select_overlay(q: &mut Quads, art: &Art, w: f32, h: f32) {
    if let Some(lib) = art.lib("menu    lobbywin") {
        q.sprite_from(&art.ui, lib, 143, 1, 0.0, 0.0, 1.0, 1.0, 0x8080_8080, 0);
    }
    q.frame(&art.ui, &art.style, 0.0, -16.0, w, h + 32.0, 0x2080_8080, 0);
}

/// The links of a window's child (up, down, right, left = 0, 1, 4, 5): where the cursor moves.
pub fn link(art: &Art, menu: &str, child: u16, dir: usize) -> Option<u16> {
    let m = art.menu(menu)?;
    let e = m.elements.iter().skip(1).find(|e| e.id == child)?;
    e.links.get(dir).map(|&l| l as u16).filter(|&c| c != 0 && c != 0xff)
}

/// A lobby window (client/game_ui.rs lobby_window): the style frame over its frame rect, its window sprite (first
/// cell skipped), its children's sprites (the selected one gold a pixel up-left, the hand on it). `centred`: moved by
/// ((W - 512) / 2, (H - 448) / 2). Returns the frame rect.
pub fn window(
    q: &mut Quads,
    art: &Art,
    name: &str,
    w: f32,
    h: f32,
    centred: bool,
    sel: Option<u16>,
    hand_frame: Option<usize>,
    hide: &[u16],
) -> Option<[f32; 4]> {
    let off = if centred { (((w - 512.0) / 2.0).trunc(), ((h - 448.0) / 2.0).trunc()) } else { (0.0, 0.0) };
    window_off(q, art, name, w, h, off, sel, hand_frame, hide)
}

/// `window` moved by `off`.
pub fn window_off(
    q: &mut Quads,
    art: &Art,
    name: &str,
    w: f32,
    h: f32,
    off: (f32, f32),
    sel: Option<u16>,
    hand_frame: Option<usize>,
    hide: &[u16],
) -> Option<[f32; 4]> {
    let ui = &art.ui;
    let m = art.menu(name)?;
    let (dx, dy) = off;
    let (x, y) = window_pos(m, w, h);
    let (fx, fy, fw, fh) = frame_rect(m, w, h);
    let (x, y, fx, fy) = (x + dx, y + dy, fx + dx, fy + dy);
    q.frame(ui, &art.style, fx, fy, fw, fh, 0x8080_8080, 0);
    if let Some(r) = m.elements[0].refs.iter().find(|r| r.kind == 0)
        && let Some(lib) = ui.lib(&r.lib)
    {
        q.sprite_from(ui, lib, r.index as usize, 1, x, y, 1.0, 1.0, 0x8080_8080, 0);
    }
    for c in m.elements.iter().skip(1).filter(|c| !hide.contains(&c.id)) {
        let (cx, cy) = (x + c.x as f32, y + c.y as f32);
        if let Some(r) = c.refs.iter().find(|r| r.kind == 0)
            && let Some(lib) = ui.lib(&r.lib)
        {
            let on = sel == Some(c.id);
            let d = if on { -1.0 } else { 0.0 };
            q.sprite(ui, lib, r.index as usize, cx + d, cy + d, 1.0, 1.0, if on { 0x8080_5020 } else { 0x8080_8080 });
            if on && let (Some(f), Some(anc)) = (hand_frame, ui.lib("anc     anc_s")) {
                q.sprite(ui, anc, f % anc.sprites.len().max(1), cx, cy, 1.0, 1.0, 0x8080_8080);
            }
        }
    }
    Some([fx, fy, fw, fh])
}

/// FUN_10231750: a text rect kept 16 px inside the screen, as (x0, y0, x1, y1).
pub fn clamp_rect(f: [f32; 4], w: f32, h: f32) -> [f32; 4] {
    [f[0].max(16.0), f[1].max(16.0), (f[0] + f[2]).min(w - 16.0), (f[1] + f[3]).min(h - 16.0)]
}

/// ptc6yesn, centred: Yes / No (children 1 / 2), the warning icon (child 3). Returns the text rect (x0, y0, x1, y1).
pub fn yes_no(q: &mut Quads, art: &Art, yes: bool, w: f32, h: f32, hand_frame: usize) -> Option<[f32; 4]> {
    let f = window(q, art, "menu    ptc6yesn", w, h, true, Some(if yes { 1 } else { 2 }), Some(hand_frame), &[])?;
    let r = clamp_rect(f, w, h);
    Some([r[0] + 48.0, r[1], r[2], r[3] - 28.0])
}

/// ptc9dele, centred: Delete / Cancel (children 1 / 2), the warning icon (child 3), the delete confirmation's
/// window. Returns the text rect (x0, y0, x1, y1).
pub fn delete_cancel(q: &mut Quads, art: &Art, delete: bool, w: f32, h: f32, hand_frame: usize) -> Option<[f32; 4]> {
    let f = window(q, art, "menu    ptc9dele", w, h, true, Some(if delete { 1 } else { 2 }), Some(hand_frame), &[])?;
    let r = clamp_rect(f, w, h);
    Some([r[0] + 48.0, r[1], r[2], r[3] - 28.0])
}

/// menu ok, centred, with its OK child. Returns the text rect (x0, y0, x1, y1).
pub fn ok(q: &mut Quads, art: &Art, w: f32, h: f32, hand_frame: usize) -> Option<[f32; 4]> {
    let f = window(q, art, "menu    ok", w, h, true, Some(1), Some(hand_frame), &[])?;
    let r = clamp_rect(f, w, h);
    Some([r[0], r[1], r[2], r[3] - 28.0])
}

/// Script-font text from lobbywin glyph sprites (client/game_ui.rs script_text, FUN_102308d0). Returns the end x.
pub fn script_text(q: &mut Quads, art: &Art, s: &[u8], x: f32, y: f32) -> f32 {
    let Some(lib) = art.lib("menu    lobbywin") else { return x };
    let width = |g: usize| {
        let Some(sp) = lib.sprites.get(g) else { return 0.0 };
        let xs = sp.cells.iter().flat_map(|c| c.corners.iter().map(|p| p[0]));
        let (lo, hi) = xs.fold((i16::MAX, i16::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
        if lo > hi { 0.0 } else { (hi - lo) as f32 }
    };
    let mut x = x;
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        let glyph = match b {
            b'0'..=b'9' => Some(b as usize - 0x24),
            b'A'..=b'Z' => Some(b as usize - 0x2b),
            b'a'..=b'z' => Some(b as usize - 0x31),
            0x81..=0x9f | 0xe0..=0xef | 0xfa..=0xfc => {
                i += 1;
                match s.get(i) {
                    Some(0xbe) => Some(0xa0),
                    Some(0xc3) => Some(0xa1),
                    Some(0xc7) => Some(0xa2),
                    Some(0xce) => Some(0xa3),
                    Some(0xd5) => Some(0xa4),
                    Some(0xc8) => Some(0xa7),
                    _ => {
                        i += 1;
                        continue;
                    }
                }
            }
            _ => None,
        };
        match glyph {
            Some(g) => {
                q.sprite(&art.ui, lib, g, x, y, 1.0, 1.0, 0x8080_8080);
                x += width(g);
            }
            None => x += 6.0,
        }
        i += 1;
    }
    x
}

/// A creator step's menu window (render/screens.rs push_menu): the frame and sprite, each child's sprite, the
/// `sel`th label child (windowps) gold a pixel up-left with the hand. Returns the label rects.
pub fn menu(
    q: &mut Quads,
    art: &Art,
    name: &str,
    w: f32,
    h: f32,
    sel: usize,
    hand_frame: Option<usize>,
) -> Vec<[f32; 4]> {
    let ui = &art.ui;
    let Some(m) = art.menu(name) else { return Vec::new() };
    let (x, y) = window_pos(m, w, h);
    let (fx, fy, fw, fh) = frame_rect(m, w, h);
    q.frame(ui, &art.style, fx, fy, fw, fh, 0x8080_8080, 0);
    if let Some(r) = m.elements[0].refs.iter().find(|r| r.kind == 0)
        && let Some(lib) = ui.lib(&r.lib)
    {
        q.sprite_from(ui, lib, r.index as usize, 1, x, y, 1.0, 1.0, 0x8080_8080, 0);
    }
    let mut rects = Vec::new();
    for c in m.elements.iter().skip(1) {
        let Some(r) = c.refs.iter().find(|r| r.kind == 0) else { continue };
        let Some(lib) = ui.lib(&r.lib) else { continue };
        let (cx, cy) = (x + c.x as f32, y + c.y as f32);
        let label = r.lib.ends_with("windowps");
        let on = label && rects.len() == sel;
        let d = if on { -1.0 } else { 0.0 };
        q.sprite(ui, lib, r.index as usize, cx + d, cy + d, 1.0, 1.0, if on { 0x8080_5020 } else { 0x8080_8080 });
        if on && let (Some(f), Some(anc)) = (hand_frame, ui.lib("anc     anc_s")) {
            q.sprite(ui, anc, f % anc.sprites.len().max(1), cx, cy, 1.0, 1.0, 0x8080_8080);
        }
        if label {
            rects.push([cx, cy, c.w as f32, c.h as f32]);
        }
    }
    rects
}

/// A frameless window (race1..8, nation1..3): its sprite, every cell. Returns its place.
pub fn bare_window(q: &mut Quads, art: &Art, name: &str, w: f32, h: f32) -> Option<(f32, f32)> {
    let m = art.menu(name)?;
    let (x, y) = window_pos(m, w, h);
    let r = m.elements[0].refs.iter().find(|r| r.kind == 0)?;
    let lib = art.ui.lib(&r.lib)?;
    q.sprite(&art.ui, lib, r.index as usize, x, y, 1.0, 1.0, 0x8080_8080);
    Some((x, y))
}

/// A window's place (layout pos with its anchor).
pub fn place(art: &Art, name: &str, w: f32, h: f32) -> Option<(f32, f32)> {
    art.menu(name).map(|m| window_pos(m, w, h))
}

/// The creator's race name, stat labels and values, and Face / Hair / Size line (client/game_ui.rs creator_stats,
/// FUN_102306d0).
pub fn creator_stats(q: &mut Quads, art: &Art, race: usize, face: usize, hair: usize, size: usize, job: usize) {
    if let Some(s) = art.lib("menu    lobbywin").and_then(|l| l.sprites.get(11)) {
        for c in s.cells.iter().take(0x14) {
            q.cell(&art.ui, c, 56.0, 216.0, 1.0, 1.0, 0x8080_8080, 0);
        }
    }
    script_text(q, art, &art.msg_raw(6, race, ""), 40.0, 184.0);
    let fill = |f: Vec<u8>, arg: &[u8]| -> Vec<u8> {
        let at = f.windows(2).position(|p| p[0] == b'%' && (p[1] == b'c' || p[1] == b's'));
        at.map_or(f.clone(), |a| [&f[..a], arg, &f[a + 2..]].concat())
    };
    let face_t = fill(art.msg_raw(1, 5, "Face %c "), &[b'1' + face as u8]);
    let hair_t = fill(art.msg_raw(1, 6, "Hair %s "), &art.msg_raw(1, 0xb + hair.min(1), "A"));
    let size_t = fill(art.msg_raw(1, 7, "Size %s "), &art.msg_raw(1, 8 + size.min(2), "S"));
    let mut x = script_text(q, art, &face_t, 30.0, 342.0);
    x = script_text(q, art, &hair_t, x + 10.0, 342.0);
    script_text(q, art, &size_t, x + 10.0, 342.0);
    let base = (job.min(5) + race.min(7) * 6) * 7;
    for (i, n) in art.stats.iter().skip(base).take(7).enumerate() {
        script_text(q, art, format!("{n:4}").as_bytes(), 84.0, 216.0 + 16.0 * i as f32);
    }
}
