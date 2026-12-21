//! A bounded text histogram. Treat all input as untrusted optimization hints.
use std::collections::{HashMap, HashSet};

pub const PROFILE_LIMIT: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
pub enum Pgo<'a> {
    Off,
    /// Relocatable object. The host must supply __steel_profile_v1.
    Generate,
    /// UTF-8 text beginning with steel-pgo-v1, then name, length and frequency.
    Use(&'a str),
}

#[derive(Default)]
struct Histogram {
    total: u64,
    peak: u64,
    length: u64,
}

pub(super) fn parse(text: &str) -> Result<HashMap<&str, Option<i32>>, String> {
    if text.len() > PROFILE_LIMIT {
        return Err("profile exceeds 1 MiB".into());
    }
    let mut lines = text.lines();
    if lines.next() != Some("steel-pgo-v1") {
        return Err("expected steel-pgo-v1 profile header".into());
    }
    let mut seen = HashSet::new();
    let mut stats = HashMap::<_, Histogram>::new();
    for (i, line) in lines.enumerate() {
        let mut fields = line.split_ascii_whitespace();
        let invalid = || format!("invalid or duplicate profile record on line {}", i + 2);
        let name = fields.next().ok_or_else(invalid)?;
        let mut number = || {
            fields
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(invalid)
        };
        let length = number()?;
        let count = number()?;
        if count == 0 || fields.next().is_some() || !seen.insert((name, length)) {
            return Err(invalid());
        }
        let stats = stats.entry(name).or_default();
        stats.total = stats.total.checked_add(count).ok_or_else(invalid)?;
        if count > stats.peak {
            stats.peak = count;
            stats.length = length;
        }
    }
    if stats.is_empty() {
        return Err("profile has no observations".into());
    }
    Ok(stats
        .into_iter()
        .map(|(name, h)| {
            let hot = h.total >= 16 && 5 * u128::from(h.peak) >= 4 * u128::from(h.total);
            (name, i32::try_from(h.length).ok().filter(|_| hot))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_dominant_count_with_enough_evidence_is_hot() {
        let map = parse("steel-pgo-v1\r\nf 8 16\nf 16 4\ng 8 20\ng 9 20\nh 8 15\ni 4294967304 99")
            .unwrap();
        assert_eq!(map["f"], Some(8));
        for n in ["g", "h", "i"] {
            assert_eq!(map[n], None);
        }
        for s in [
            "",
            "f 8 0",
            "f 1 2\nf 1 3",
            "f 9 18446744073709551615\nf 8 1",
            "x -1 2",
            "x 1 2 3",
        ] {
            assert!(parse(&format!("steel-pgo-v1\n{s}")).is_err());
        }
    }
}
