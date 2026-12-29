//! The main menu's Map row (client/map.rs: FUN_101ee8f0 -> FUN_101f0af0 mode 0, mapframe): the map of where we stand,
//! with our marker. The region records are FFXiMain's table (client/map.rs regions: zone, sub-map key, scale, the key item
//! it needs, the image file, its origin in map pixels); the record is the one for the collision map id under us, else
//! the zone's key-0 one. Without the map's key item the "NO MAP" image shows. Where there is no record, or the record
//! has no map (key item byte 0: retail opens an empty frame), we print "There is no map of this area." instead. The
//! image (512 x 512, a menumap UI file's first image) is read on its own thread.
//! CIRCLE or START closes it. Not done: markers, Change Map, Wide Scan, the map list, zoom and scrolling.

use super::*;
use std::sync::mpsc::Receiver;

/// client/map.rs: the table's records at most, and the "NO MAP" image's file.
const REGIONS_MAX: usize = 765;
const NO_MAP: u32 = 0x1592;
/// Where the 512 x 512 map is drawn (the screen's middle, 16 from the top).
const AT: (f32, f32) = (224.0, 16.0);
const SIZE: f32 = 512.0;
/// The marker's icon ids (eight facings) in the HUD's icon atlas.
const MARKER_ICON: u16 = 0xe200;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Region {
    zone: i16,
    key: i8,
    flags: u8,
    scale: i8,
    ki: i8,
    file: i16,
    ox: i16,
    oy: i16,
}

impl Region {
    /// FUN_101ef690: the map DAT by the low nibble of the flags.
    fn file_id(&self) -> u32 {
        let i = self.file as i32;
        match self.flags & 0xf {
            0 => (i + 0x14c0) as u32,
            1 => (i + 0xd02f) as u32,
            2 => (i + 0xd417) as u32,
            _ => NO_MAP,
        }
    }

    /// FUN_101ee560: None needs no map (none to show), Some(None) always shown, Some(Some(id)) needs key item `id`.
    fn need(&self) -> Option<Option<u16>> {
        match self.ki {
            k if k < 0 => Some(None),
            0 => None,
            k => Some(Some(
                k as u16
                    + match self.flags & 0xf0 {
                        0x10 => 0x73f,
                        0x20 => 0x8fd,
                        _ => 0x180,
                    },
            )),
        }
    }

    /// FUN_101ee650: world (x, z) to map pixels, k = 2560 / |scale|; C truncation.
    fn px(&self, x: f32, z: f32) -> (f32, f32) {
        let s = self.scale.unsigned_abs() as f32;
        if s == 0.0 {
            return (0.0, 0.0);
        }
        let k = 2560.0 / s;
        ((x / k * 512.0 + 0.5) as i32 as f32, -((z / k * 512.0 + 0.5) as i32) as f32)
    }

    /// FUN_101f1a60: "(%c-%d)" from 32-pixel cells 16 in from the origin.
    fn grid(&self, px: f32, py: f32) -> String {
        let col = (b'A' as i32 + (px as i32 - self.ox as i32 - 16) / 32) as u8 as char;
        format!("({col}-{})", 1 + (py as i32 - self.oy as i32 - 16) / 32)
    }
}

/// FFXiMain's region table (client/map.rs regions): 14-byte records until a scale of 0.
pub(super) fn regions(ffximain: &[u8]) -> Vec<Region> {
    let Some(at) = dat::tables::of(ffximain).map_err(|e| log::warn!("map regions: {e:#}")).ok().map(|t| t.regions)
    else {
        return Vec::new();
    };
    let Some(b) = dat::battle::va_bytes(ffximain, at, REGIONS_MAX * 14) else { return Vec::new() };
    let s16 = |r: &[u8], o: usize| i16::from_le_bytes([r[o], r[o + 1]]);
    b.chunks(14)
        .map(|r| Region {
            zone: s16(r, 0),
            key: r[2] as i8,
            flags: r[4],
            scale: r[5] as i8,
            ki: r[6] as i8,
            file: s16(r, 8),
            ox: s16(r, 10),
            oy: s16(r, 12),
        })
        .take_while(|r| r.scale != 0)
        .collect()
}

#[derive(Default)]
pub(super) struct MapState {
    pub regions: Vec<Region>,
    /// The window: its record, whether the map is ours (else NO MAP).
    pub open: Option<(Region, bool)>,
    /// The image file in the HUD's picture slot, and the one being read.
    pub shown: Option<u32>,
    pub loading: Option<(u32, Receiver<Option<(u32, u32, Vec<u8>)>>)>,
}

impl World {
    /// The record for where we stand: the collision map id under us, else the zone's key 0.
    fn map_here(&self) -> Option<Region> {
        let zone = self.zone.as_ref()?;
        let me = self.me.as_ref()?;
        let key = zone.ground.map_key(me.pos);
        let find = |k: u8| self.map.regions.iter().find(|r| r.zone == zone.id as i16 && r.key == k as i8).copied();
        find(key).or_else(|| find(0))
    }

    /// The Map row: the window, or "There is no map of this area." (no record, or one with no map: our line).
    pub(super) fn map_open(&mut self) {
        let Some(r) = self.map_here().filter(|r| r.need().is_some()) else {
            self.print("There is no map of this area.", [0xff, 0x90, 0x90, 0xff]);
            self.refused = true;
            return;
        };
        let owned = match r.need() {
            Some(Some(ki)) => self.has_key_item(ki),
            _ => true,
        };
        let file = if owned { r.file_id() } else { NO_MAP };
        log::info!(
            "map: zone {} key {} file {file} (owned {owned}, scale {}, origin {} {})",
            r.zone,
            r.key,
            r.scale,
            r.ox,
            r.oy
        );
        self.menu = None;
        self.map.open = Some((r, owned));
        if self.map.shown != Some(file) && self.map.loading.as_ref().is_none_or(|l| l.0 != file) {
            let (tx, rx) = std::sync::mpsc::channel();
            let index = self.index.clone();
            let _ = std::thread::Builder::new().name("map".into()).stack_size(256 << 10).spawn(move || {
                super::sys::pin("map", 0b110);
                let img = index
                    .read(file)
                    .ok()
                    .and_then(|b| dat::ui::UiFile::parse(&b).map_err(|e| log::warn!("map {file}: {e:#}")).ok())
                    .and_then(|ui| ui.images.into_values().next())
                    .map(|i| (i.width, i.height, i.rgba));
                let _ = tx.send(img);
            });
            self.map.loading = Some((file, rx));
        }
    }

    /// CIRCLE / START close the window; it takes every button while open.
    pub(super) fn map_buttons(&mut self, tap: &dyn Fn(u32) -> bool) -> bool {
        if self.map.open.is_none() {
            return false;
        }
        if tap(button::CIRCLE) || tap(button::START) {
            self.map.open = None;
        }
        true
    }

    pub(super) fn draw_map(&mut self, hud: &mut Hud) {
        if let Some((file, rx)) = &self.map.loading
            && let Ok(img) = rx.try_recv()
        {
            let file = *file;
            self.map.loading = None;
            match img {
                Some((w, h, px)) => {
                    hud.set_image(w, h, &px);
                    self.map.shown = Some(file);
                }
                None => log::warn!("map {file}: no image"),
            }
        }
        let Some((r, owned)) = self.map.open else { return };
        let (x, y) = AT;
        hud.panel(x - 8.0, y - 8.0, SIZE + 16.0, SIZE + 16.0, 1.0);
        let want = if owned { r.file_id() } else { NO_MAP };
        if self.map.shown != Some(want) {
            hud.say("Reading the map...", x + 16.0, y + 16.0, [200, 200, 200, 255]);
            return;
        }
        hud.image(x, y, SIZE, SIZE, [0.0, 0.0, 1.0, 1.0], 255);
        if !owned {
            return;
        }
        let Some(me) = self.me.as_ref() else { return };
        let (px, py) = r.px(me.pos.x, me.pos.z);
        let grid = r.grid(px, py);
        hud.say(&grid, x + SIZE - hud.say_width(&grid) - 8.0, y + 4.0, [40, 30, 20, 255]);
        let (mx, my) = (x + px - r.ox as f32, y + py - r.oy as f32);
        if !(x..x + SIZE).contains(&mx) || !(y..y + SIZE).contains(&my) {
            return;
        }
        // Eight facings, 45 degrees apart, turning clockwise as dir grows (as client/map.rs marker turns its sprite);
        // dir 0 drawn pointing east: assumed, not yet checked against the scene.
        let k = ((me.dir as u32 + 16) / 32 % 8) as u16;
        if !hud.has_icon(MARKER_ICON + k) {
            hud.add_icon(MARKER_ICON + k, 32, 32, &arrow(k as f32 * std::f32::consts::FRAC_PI_4));
        }
        hud.icon(MARKER_ICON + k, mx - 12.0, my - 12.0, 24.0, 255);
    }
}

/// A 32 x 32 arrow (an atlas cell; drawn at 24) pointing at `angle` (0 = right, growing clockwise on screen): red,
/// outlined white.
fn arrow(angle: f32) -> Vec<u8> {
    let (s, c) = angle.sin_cos();
    let mut px = vec![0u8; 32 * 32 * 4];
    // The triangle in its own frame: tip (12, 0), base corners (-9, +-9).
    let inside = |u: f32, v: f32, grow: f32| {
        let tri = [(12.0 + grow, 0.0), (-9.0 - grow, 9.0 + grow), (-9.0 - grow, -9.0 - grow)];
        let side = |a: (f32, f32), b: (f32, f32)| (b.0 - a.0) * (v - a.1) - (b.1 - a.1) * (u - a.0);
        let d = [side(tri[0], tri[1]), side(tri[1], tri[2]), side(tri[2], tri[0])];
        d.iter().all(|&x| x >= 0.0) || d.iter().all(|&x| x <= 0.0)
    };
    for y in 0..32 {
        for x in 0..32 {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            // Into the arrow's frame (screen y down, so clockwise is +angle).
            let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
            let at = (y * 32 + x) * 4;
            if inside(u, v, 0.0) {
                px[at..at + 4].copy_from_slice(&[230, 40, 30, 255]);
            } else if inside(u, v, 2.5) {
                px[at..at + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    px
}
