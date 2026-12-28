//! A short history of each machine's memory and load, so that status and the watch can say that it has been
//! rising for ten minutes, and not only how it is now.
//!
//! `$XDG_STATE_HOME/pud/load/<machine>` has a line per look, `<ms> <memory %> <load per core>`, of the last hour.
//! Every pud that looks adds one, at most three a minute. It is a hint: one that cannot be written (in a sandbox)
//! is left out, and of two that write at once one line may be lost.

use crate::probe::Probe;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub at: u64,
    pub mem: f64,
    pub load: f64,
}

/// What a trend is judged over.
const WINDOW_MS: u64 = 10 * 60 * 1000;
const KEEP_MS: u64 = 60 * 60 * 1000;
const EVERY_MS: u64 = 20 * 1000;
/// Without a look for this long, nobody knows what happened between.
const GAP_MS: u64 = 3 * 60 * 1000;
/// Less than this in the window is no trend: points of memory, and load per core.
const MEM_POINTS: f64 = 8.0;
const LOAD_STEP: f64 = 0.3;

/// `machine` as a file name.
pub fn file_name(machine: &str) -> String {
    machine.chars().map(|c| if c.is_ascii_alphanumeric() || "-_".contains(c) { c } else { '_' }).collect()
}

fn path(machine: &str) -> PathBuf {
    crate::session::seen_path().with_file_name("load").join(file_name(machine))
}

fn parse(text: &str) -> Vec<Sample> {
    let read = |l: &str| {
        let mut w = l.split(' ');
        let s = Sample { at: w.next()?.parse().ok()?, mem: w.next()?.parse().ok()?, load: w.next()?.parse().ok()? };
        (s.mem.is_finite() && s.load.is_finite()).then_some(s)
    };
    text.lines().filter_map(read).collect()
}

/// `all` with `new`, of the last hour and in order. Unchanged when the last one is of just now. A clock that was
/// set back drops what is of a time to come.
fn with(mut all: Vec<Sample>, new: Sample) -> (Vec<Sample>, bool) {
    all.retain(|s| s.at <= new.at && new.at - s.at <= KEEP_MS);
    all.sort_by_key(|s| s.at);
    let fresh = all.last().is_none_or(|s| new.at - s.at >= EVERY_MS);
    if fresh {
        all.push(new);
    }
    (all, fresh)
}

/// Adds this look at `machine` to its history, and says how it has gone.
pub fn note(machine: &str, p: &Probe, now: u64) -> Trend {
    let path = path(machine);
    let old = parse(&std::fs::read_to_string(&path).unwrap_or_default());
    let (all, fresh) = with(old, Sample { at: now, mem: f64::from(p.mem_used_pct()), load: p.load_per_core() });
    if fresh {
        let text: String = all.iter().map(|s| format!("{} {:.0} {:.2}\n", s.at, s.mem, s.load)).collect();
        replace(&path, &text);
    }
    of(&all, now)
}

/// Writes `text` to `path` in one step. A failure is no matter: these files are hints.
pub fn replace(path: &std::path::Path, text: &str) {
    let tmp = path.with_extension(format!("new{}", std::process::id()));
    let done = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&tmp, text)).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// From what to what a figure went in the window, when it went one way.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Trend {
    pub mem: Option<(f64, f64)>,
    pub load: Option<(f64, f64)>,
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// The trend at `now`. The window is cut in three and each part stands for its median, so a spike is none, and
/// neither is a step that is long over. `None` when the looks do not cover the window.
pub fn of(all: &[Sample], now: u64) -> Trend {
    let from = now.saturating_sub(WINDOW_MS);
    let inside: Vec<Sample> = all.iter().filter(|s| s.at >= from && s.at <= now).copied().collect();
    let edges: Vec<u64> = std::iter::once(from).chain(inside.iter().map(|s| s.at)).chain([now]).collect();
    if edges.windows(2).any(|w| w[1] - w[0] > GAP_MS) {
        return Trend::default();
    }
    let part = |i: u64, f: fn(&Sample) -> f64| {
        let (a, b) = (from + WINDOW_MS * i / 3, from + WINDOW_MS * (i + 1) / 3);
        let v: Vec<f64> = inside.iter().filter(|s| s.at >= a && (s.at < b || i == 2)).map(f).collect();
        // Of fewer, one odd look would be the median.
        if v.len() < 3 { None } else { median(v) }
    };
    let went = |f: fn(&Sample) -> f64, step: f64| {
        let (a, b, c) = (part(0, f)?, part(1, f)?, part(2, f)?);
        // The middle on its way from one to the other, a quarter of it in each half at least: on a straight line it is
        // half, and after one step nearly nothing.
        let part = (b - a) / (c - a);
        ((c - a).abs() >= step && (0.25..=0.75).contains(&part)).then_some((a, c))
    };
    Trend { mem: went(|s| s.mem, MEM_POINTS), load: went(|s| s.load, LOAD_STEP) }
}

impl Trend {
    /// "memory rising for 10m, 52% to 71%; load falling for 10m, 1.40 to 0.60 per core", or nothing.
    pub fn text(&self) -> Option<String> {
        let way = |(a, b): (f64, f64)| if b > a { "rising" } else { "falling" };
        let mem = self.mem.map(|t| format!("memory {} for 10m, {:.0}% to {:.0}%", way(t), t.0, t.1));
        let load = self.load.map(|t| format!("load {} for 10m, {:.2} to {:.2} per core", way(t), t.0, t.1));
        let all: Vec<String> = mem.into_iter().chain(load).collect();
        (!all.is_empty()).then(|| all.join("; "))
    }

    /// Whether memory, `now` percent, that goes on like this passes `limit` within the next ten minutes. Not when it
    /// went back down since.
    pub fn mem_passes(&self, now: u32, limit: u32) -> bool {
        // The medians stand for the middles of their thirds, two thirds of the window apart.
        self.mem.is_some_and(|(a, b)| b > a && f64::from(now) >= b - 2.0 && f64::from(now) + (b - a) * 1.5 > f64::from(limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look every 30 s for ten minutes, `f` giving memory by minute.
    fn looks(f: impl Fn(f64) -> f64) -> Vec<Sample> {
        (0..=20).map(|i| Sample { at: 1_000_000 + i * 30_000, mem: f(i as f64 / 2.0), load: 0.5 }).collect()
    }

    fn mem(s: &[Sample]) -> Option<(f64, f64)> {
        of(s, s.last().unwrap().at).mem
    }

    #[test]
    fn a_rise_is_a_trend_and_a_spike_a_step_or_a_wobble_is_none() {
        let up = looks(|m| 50.0 + 2.0 * m);
        let t = of(&up, up.last().unwrap().at);
        assert!(t.text().unwrap().starts_with("memory rising for 10m, 5") && t.load.is_none(), "{t:?}");
        assert!(t.mem_passes(70, 85) && !t.mem_passes(70, 92) && !t.mem_passes(40, 50), "{t:?}");
        assert!(of(&looks(|m| 90.0 - 2.0 * m), 1_600_000).text().unwrap().contains("falling"));
        for (what, s) in [
            ("flat", looks(|_| 70.0)),
            ("a spike now", looks(|m| if m >= 9.5 { 95.0 } else { 50.0 })),
            ("a spike before", looks(|m| if (4.0..5.0).contains(&m) { 95.0 } else { 50.0 })),
            ("a step long over", looks(|m| if m >= 2.0 { 80.0 } else { 50.0 })),
            ("a step that wobbles on", looks(|m| if m < 4.0 { 50.0 } else if m < 7.0 { 80.0 } else { 82.0 })),
            ("a wobble", looks(|m| 60.0 + 6.0 * (m as u64 % 2) as f64)),
        ] {
            assert_eq!(mem(&s), None, "{what}");
        }
    }

    #[test]
    fn no_trend_without_looks_all_along() {
        let mut s = looks(|m| 50.0 + 2.0 * m);
        assert_eq!(mem(&s[14..]), None, "too short a time");
        s.drain(5..13);
        assert_eq!(mem(&s), None, "four minutes unseen");
        let few: Vec<Sample> = looks(|m| 50.0 + 2.0 * m).into_iter().step_by(4).collect();
        assert_eq!(mem(&few), None, "two looks in a third");
        assert_eq!(of(&[], 5), Trend::default());
        let old = looks(|m| 50.0 + 2.0 * m);
        assert_eq!(of(&old, 9_000_000), Trend::default());
    }

    #[test]
    fn keeps_an_hour_and_at_most_three_a_minute() {
        let at = |at| Sample { at, mem: 1.0, load: 0.0 };
        let (all, fresh) = with(vec![at(1_000), at(5_000_000), at(9_000_000)], at(5_010_000));
        assert_eq!((all, fresh), (vec![at(5_000_000)], false), "an old one, one of the future, one of just now");
        assert!(with(vec![at(5_000_000)], at(5_020_000)).1);
        assert_eq!(parse("5 60 0.25\njunk\n6 nan 1\n"), [Sample { at: 5, mem: 60.0, load: 0.25 }]);
    }
}
