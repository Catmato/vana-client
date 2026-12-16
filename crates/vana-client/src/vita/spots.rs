//! Test spots (the debug menu's "Test spots"): the first-person sweep's worst view in each zone over the 60 fps
//! budget (sweep 001: estimated console CPU ms, zone, position, facing), worst first, after the spots used before.
//! Apollyon and Temenos left out (user: their Limbus content is still being redone in LSB).
//! Picking one warps there (`!pos x y z zone`), faces the sweep's way, turns first person on and logs a measurement
//! (`spot ...` lines around one status window).

/// (label, zone, x, y, z, facing: LSB rot, 0..255).
pub const SPOTS: &[(&str, u16, f32, f32, f32, u8)] = &[
    ("Al'Taieu: the open view (run 081)", 33, -22.6, 0.0, -624.0, 0),
    ("Sea Serpent Grotto: the haze (run 077)", 176, -61.3, 0.3, 406.0, 0),
    ("32 ms Norg", 252, -19.2, -0.3, -64.0, 192),
    ("29 ms Abyssea-Uleguerand", 253, -238.0, -40.0, -520.5, 0),
    ("29 ms Kazham", 250, -4.0, -2.5, 14.0, 64),
    ("29 ms Western Adoulin", 256, 1.4, -0.8, -143.3, 0),
    ("29 ms Windurst Waters", 238, 161.0, -2.7, -53.7, 192),
    ("27 ms AlTaieu", 33, -25.0, 0.0, -620.0, 192),
    ("27 ms Walk of Echoes", 182, -420.0, 14.0, -49.0, 64),
    ("26 ms Ship bound for Mhaura Pirates", 228, 1.1, -2.1, 3.2, 64),
    ("26 ms West Sarutabaruta [S]", 95, 320.0, -4.0, -45.2, 192),
    ("26 ms Dynamis-Jeuno", 188, 48.9, 10.0, -71.0, 128),
    ("26 ms Ship bound for Selbina Pirates", 227, 2.2, -2.1, 3.2, 64),
    ("26 ms Nashmau", 53, 40.7, -6.0, -24.0, 128),
    ("25 ms The Garden of RuHmet", 35, -351.1, -2.2, -380.0, 128),
    ("25 ms Bastok Markets", 235, -177.0, -8.0, -29.4, 128),
    ("24 ms Sea Serpent Grotto", 176, -60.6, -0.3, 412.0, 64),
    ("24 ms Promyvion-Dem", 18, 185.9, 0.0, -52.3, 192),
    ("24 ms Heavens Tower", 242, -0.0, -0.2, 21.6, 64),
    ("24 ms RoMaeve", 122, -0.0, -32.0, 123.5, 64),
    ("24 ms Chocobo Circuit", 70, -59.0, -14.5, -124.0, 128),
    ("24 ms Abyssea-La Theine", 132, -480.5, 0.1, 794.0, 64),
    ("23 ms Eastern Adoulin", 257, -55.4, -0.1, -127.0, 192),
    ("23 ms Aht Urhgan Whitegate", 50, -101.0, 0.0, -79.1, 0),
    ("23 ms Mhaura", 249, 0.0, -4.0, 118.0, 64),
    ("22 ms Yahse Hunting Grounds", 260, 361.0, 4.0, -211.0, 128),
    ("22 ms Sealions Den", 32, 600.1, 133.0, 797.6, 64),
    ("22 ms Abyssea-Altepa", 218, 435.0, 0.0, 320.0, 128),
    ("22 ms RuAun Gardens", 130, -1.0, -55.4, -637.0, 192),
    ("22 ms Al Zahbi", 48, 41.3, 0.0, -61.0, 192),
    ("22 ms Abyssea-Misareaux", 216, 670.0, -15.7, 318.0, 128),
    ("22 ms Abyssea-Attohwa", 215, -134.0, 20.3, -182.0, 128),
    ("21 ms Metalworks", 237, -9.2, -0.0, 0.0, 128),
    ("21 ms Selbina", 248, 18.0, -14.6, 99.8, 64),
    ("20 ms Den of Rancor", 160, 196.4, 36.5, -60.3, 128),
    ("20 ms Southern San dOria [S]", 80, 149.4, -2.0, 116.0, 128),
    ("20 ms Abyssea-Vunkerl", 217, -351.0, -46.3, 699.5, 64),
    ("20 ms Port San dOria", 232, 78.8, -16.0, -135.9, 128),
    ("20 ms Provenance", 222, -640.0, -20.0, -520.0, 0),
    ("20 ms Bastok Markets [S]", 87, -177.0, -8.0, -29.5, 128),
    ("20 ms Abyssea-Grauberg", 254, -555.0, 31.8, -760.0, 0),
    ("20 ms Phanauet Channel", 1, 2.2, -2.0, -1.0, 64),
    ("20 ms The Colosseum", 71, 0.0, 0.0, 0.0, 64),
    ("20 ms Promyvion-Vahzl", 22, -14.7, 0.0, -119.7, 0),
    ("19 ms Chateau dOraguille", 233, 14.9, 10.5, 24.0, 64),
    ("19 ms Promyvion-Mea", 20, -93.3, 0.0, 170.7, 64),
    ("19 ms RuLude Gardens", 243, 44.8, 10.0, -73.0, 128),
    ("19 ms Riverne-Site A01", 30, 732.5, -32.5, -506.5, 128),
    ("19 ms Windurst-Jeuno Airship", 225, 16.0, 12.0, -117.0, 0),
    ("19 ms Port Windurst", 240, 199.9, -15.6, 258.0, 64),
    ("18 ms Promyvion-Holla", 16, 92.0, 0.0, 80.4, 64),
    ("18 ms Riverne-Site B01", 29, 729.7, -20.3, 407.2, 128),
    ("18 ms Carpenters Landing", 2, -303.2, -2.0, 505.0, 64),
    ("18 ms Bibiki Bay", 4, 489.8, -3.0, 708.9, 192),
    ("18 ms Celennia Memorial Library", 284, -96.0, -2.1, -87.0, 128),
    ("17 ms Arrapago Reef", 54, -456.0, -3.0, -405.0, 192),
    ("17 ms Southern San dOria", 230, 159.5, -2.0, 158.6, 64),
    ("17 ms North Gustaberg [S]", 88, 380.0, 0.8, 147.6, 192),
    ("17 ms Windurst Walls", 239, -249.0, -2.7, -121.8, 0),
    // User's spots (console run 151): the shore at night (GPU, shoreline wave meshes gya6 x30), Port Jeuno's crowd.
    ("35 fps Valkurm Dunes shore (night)", 103, 268.7, 4.0, -169.7, 50),
    ("48 fps Port Jeuno crowd", 246, -74.3, 0.0, -4.1, 70),
    // User's request (2026-12-16): a complex zone with lots of geometry and high-level monsters; the !zone landing
    // spot on the entrance walkway (sweep 001).
    ("Ra'Kaznar Inner Court entrance", 276, -476.0, -520.5, 20.0, 0),
    // User's spot (console run 208 shot 13, first person): central, monsters near, zone effects (the waterfalls).
    ("Ra'Kaznar Inner Court centre", 276, -251.2, -490.5, 179.7, 228),
    // User's spot (console run 208 shots 14-15): a covered path's walls (area env ev01) beside doors lit by the zone's.
    ("Nashmau covered path (area light)", 53, -15.9, -6.0, 7.6, 12),
    ("Nashmau covered path (overlays)", 53, -15.8, -6.0, 7.1, 64),
    ("Whitegate covered path (overlays)", 50, -80.8, 0.0, -55.0, 230),
    // User's spot (console run 215 shot 9): frame drops from build 247's per-frame lighting of effect meshes.
    ("Nashmau square by the covered path (lit meshes)", 53, 0.4, 0.0, -13.5, 68),
    // Cutscene tests (builds 261+): inside Michea's shop's interior trigger (m6jd), where events 322 and the
    // Rhapsodies of Vana'diel intro 30035 run.
    ("Bastok Markets, Michea's shop (cutscenes)", 235, -295.9, -16.0, -149.4, 0),
];
