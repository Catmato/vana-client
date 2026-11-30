//! Trusts' main and sub jobs for a server that sends them as 0 (ours: data/trusts.txt, by the trust's model). Only
//! views that show jobs read this; the roster keeps the server's zeros, as FFXiMain's does.

use super::World;
use super::items::JOBS;
use super::party::Member;
use std::collections::HashMap;
use std::sync::LazyLock;

const BUNDLED: &str = include_str!("../../data/trusts.txt");

/// Model id -> (main job, sub job).
static TABLE: LazyLock<HashMap<u16, (u8, u8)>> = LazyLock::new(|| parse(BUNDLED));

fn parse(text: &str) -> HashMap<u16, (u8, u8)> {
    let job = |s: &str| JOBS.iter().position(|j| !j.is_empty() && *j == s).map(|i| i as u8);
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Some((f.get(1)?.parse().ok()?, (job(f.get(2)?)?, job(f.get(3)?)?)))
        })
        .collect()
}

/// A trust's jobs by its model, from the table.
pub fn by_model(model: u16) -> Option<(u8, u8)> {
    TABLE.get(&model).copied()
}

/// The jobs to show for a party member: the server's, else ours from our stats (as the party window's own row), else,
/// for a trust it sent none for, the table's (levels 0).
pub fn shown(w: &World, m: &Member) -> [u8; 5] {
    if m.jobs[0] != 0 {
        return m.jobs;
    }
    if m.id == w.my_id {
        if let Some(s) = &w.stats {
            return [s.main.0, s.main.1, s.sub.0, s.sub.1, m.jobs[4]];
        }
    }
    let found =
        w.entity_at(m.index).filter(|(id, e)| *id == m.id && e.marks.trust).and_then(|(_, e)| by_model(e.model));
    match found {
        Some((main, sub)) => [main, 0, sub, 0, 0],
        None => m.jobs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_parses() {
        let rows = BUNDLED.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).count();
        assert_eq!(TABLE.len(), rows, "a row with a bad model or job, or a repeated model");
        assert_eq!(rows, 122);
    }

    #[test]
    fn known_trusts() {
        // Valaineral, Koru-Moru and Kupofried by the models retail sent; Shantotto II apart from Shantotto.
        assert_eq!(by_model(3014), Some((7, 1)));
        assert_eq!(by_model(3057), Some((5, 3)));
        assert_eq!(by_model(3093), Some((21, 10)));
        assert_eq!(by_model(3000), Some((4, 4)));
        assert_eq!(by_model(3110), Some((4, 3)));
        assert_eq!(by_model(2999), None);
    }
}
