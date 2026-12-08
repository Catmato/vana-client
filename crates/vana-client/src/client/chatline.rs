//! s2c 0x017's chat lines as the log prints them: the text and its log mode by the chat kind. Shared by the
//! desktop's log and the PS Vita's.

/// s2c 0x017 (LAB_100e37a0 -> FUN_100d9b20): the line and its log mode by Kind (byte table 0x100e3de8, jump table
/// 0x100e3da0); None for the kinds retail drops (2, 9..0xb, 0xc the GM prompt menu, past 0x23). Attr bit 0 adds
/// "[GM]"; the yell takes the zone's name; assist (0x22 / 0x23) the rank icon 0xEF (mentor x 10 + mastery + 0x24,
/// 0x2f..0x4c) when Data is set. The name and text arrive already cut at a control byte (net.rs chat_text). Not done:
/// PvP (s2c 0x0B4) dropping the linkshell's "[n]", the profanity mask.
///
/// `filtered`: the Misc. 4 chat filter swapped the text (FUN_100da5e0 gave 2). The shout (FUN_100da170), the yell
/// (FUN_100da200) and the assist lines (FUN_100da2a0 / FUN_100da380) then put the icon 0xEF 0x4D in front of the name,
/// after the rank icon when there is one.
pub fn chat_line(
    kind: u8,
    attr: u8,
    data: u16,
    from: &str,
    text: &str,
    zone: &str,
    filtered: bool,
) -> Option<(String, u8)> {
    let gm = if attr & 1 != 0 { "[GM]" } else { "" };
    let mark = if filtered { crate::dat::font::decode_sjis(&[0xef, 0x4d]) } else { String::new() };
    let n = from;
    let say = || format!("{gm}{n} : {text}");
    Some(match kind {
        0 | 0x18 => (say(), 9),
        0x19 if n.is_empty() => (text.to_string(), 9),
        0x19 => (say(), 9),
        1 => (format!("{gm}{mark}{n} : {text}"), 10),
        3 => (format!("{gm}{n}>> {text}"), 0xc),
        4 => (format!("({gm}{n}) {text}"), 0xd),
        5 => (format!("[1]<{gm}{n}> {text}"), 0xe),
        0x1b => (format!("[2]<{gm}{n}> {text}"), 0xd6),
        0x1e => (format!("[3]<{gm}{n}> {text}"), 0x79),
        6 | 7 => (format!("----== SystemMessage ==----\n{text}"), 0xc8),
        8 => (format!("{gm}{n} {text}"), 0xf),
        0x1a => (format!("{gm}{mark}{n}[{zone}]: {text}"), 0xb),
        0x21 => (format!("{{{gm}{n}}} {text}"), 0xd4),
        0x22 | 0x23 => {
            let c = if kind == 0x22 { 'J' } else { 'E' };
            let [mastery, mentor] = data.to_le_bytes();
            let rank = if data != 0 { rank_icon(mentor, mastery) } else { String::new() };
            (format!("{gm}{rank}{mark}{n}({c}) : {text}"), if kind == 0x22 { 0xdc } else { 0xde })
        }
        // "NS" kinds: the text alone.
        0xd => (text.to_string(), 9),
        0xe => (text.to_string(), 10),
        0xf => (text.to_string(), 0xd),
        0x10 => (text.to_string(), 0xe),
        0x1c => (text.to_string(), 0xd6),
        0x11..=0x17 | 0x1d | 0x1f | 0x20 => (text.to_string(), 0x79),
        _ => return None,
    })
}

/// The assist channels' rank icon: SJIS 0xEF R, R = mentor x 10 + mastery + 0x24, 0x2f outside 0x2f..0x4c.
pub fn rank_icon(mentor: u8, mastery: u8) -> String {
    let r = mentor.wrapping_mul(10).wrapping_add(mastery).wrapping_add(0x24);
    crate::dat::font::decode_sjis(&[0xef, if (0x2f..=0x4c).contains(&r) { r } else { 0x2f }])
}
