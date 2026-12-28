//! How much of the Claude usage limit is gone: `pud statusline` hears it from Claude Code, and `limits::agents_now` and
//! `place::state` hold back subagents and sessions as the 5-hour window fills. The weekly window is only shown.
//!
//! Claude Code gives its `statusLine` command a JSON on stdin with `rate_limits.five_hour` and `.seven_day`, each with
//! `used_percentage` and `resets_at` (epoch seconds), on claude.ai plans and after a session's first response; each may
//! be missing (https://code.claude.com/docs/en/statusline). `$XDG_STATE_HOME/pud/usage` keeps the two windows and
//! the time, nothing else of it, a line per Claude config directory:
//! `<inode of the directory> <5-hour percent> <reset> <weekly percent> <reset> <seen (s)>`, `-` for what is missing.
//!
//! The limit is per account, and which account a session uses is not in that JSON. A config directory has one login at a
//! time, so its lines are its account's. Two directories, here or on two machines, are taken for one account only
//! when their weekly windows reset at the same time, and never with two live 5-hour windows that do not: weeks may
//! well end on the same hour. One directory whose lines reset at two times has changed its login.
//! What cannot be told is unknown, and unknown holds nothing back.

use crate::config;
use crate::probe::Probe;
use crate::session::{self, Json};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Percent of the 5-hour window from which a session gets one subagent at a time.
pub const ONE_AT: u8 = 75;
/// From here on it gets none, and no session starts.
pub const NONE_AT: u8 = 90;

/// Resets this close are one window's. The docs show whole seconds and say nothing of a spread, so this only allows for rounding.
const SAME_S: u64 = 120;
/// A reset further off than the window is long, and some, is no reset.
const FIVE_MAX_S: u64 = 6 * 3600;
const WEEK_MAX_S: u64 = 8 * 86400;
/// Lines kept, and the bytes that a probe reads of them.
const KEEP: usize = 16;
/// A line that says nothing new is written again only after this time.
const AGAIN_S: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Rounded down, at most 100.
    pub pct: u8,
    /// Epoch seconds.
    pub resets: u64,
}

impl Window {
    /// `None` for what is past its reset or makes no sense: it comes from a file, or another machine.
    fn new(pct: f64, resets: f64, now: u64, max: u64) -> Option<Window> {
        let ok = pct.is_finite() && pct >= 0.0 && resets > now as f64 && resets <= (now + max) as f64;
        ok.then_some(Window { pct: pct.min(100.0) as u8, resets: resets as u64 })
    }

    /// The newer window, and of one window the higher figure: a session that has not asked for a while still says the old one.
    fn newer(a: Option<Window>, b: Option<Window>) -> Option<Window> {
        match (a, b) {
            (Some(a), Some(b)) if same(a, b) => Some(Window { pct: a.pct.max(b.pct), resets: a.resets.max(b.resets) }),
            (Some(a), Some(b)) => Some(if a.resets > b.resets { a } else { b }),
            _ => a.or(b),
        }
    }

    fn text(&self, now: u64) -> String {
        format!("{}%, resets in {}", self.pct, left(self.resets.saturating_sub(now)))
    }
}

fn same(a: Window, b: Window) -> bool {
    a.resets.abs_diff(b.resets) <= SAME_S
}

/// `9m`, `2h05m`, `3d04h`.
fn left(s: u64) -> String {
    match s {
        0..=3599 => format!("{}m", s.div_ceil(60)),
        3600..=86399 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d{:02}h", s / 86400, s % 86400 / 3600),
    }
}

/// One line of the file, with a live window at least.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// The inode of the Claude config directory: tells the directories of one machine apart without naming them.
    dir: u64,
    five: Option<Window>,
    week: Option<Window>,
    at: u64,
}

impl Reading {
    fn line(&self) -> String {
        let of = |w: Option<Window>| w.map_or("- -".into(), |w| format!("{} {}", w.pct, w.resets));
        format!("{} {} {} {}\n", self.dir, of(self.five), of(self.week), self.at)
    }

    pub fn parse(line: &str, now: u64) -> Option<Reading> {
        let [dir, five, five_at, week, week_at, at] = line.split_whitespace().collect::<Vec<_>>()[..] else { return None };
        let of = |pct: &str, at: &str, max| Window::new(pct.parse().ok()?, at.parse().ok()?, now, max);
        let r = Reading { dir: dir.parse().ok()?, five: of(five, five_at, FIVE_MAX_S), week: of(week, week_at, WEEK_MAX_S), at: at.parse::<u64>().ok()?.min(now) };
        r.live().then_some(r)
    }

    fn live(&self) -> bool {
        self.five.is_some() || self.week.is_some()
    }

    /// Their weekly windows say that both are of one account, and nothing speaks against it.
    fn one(&self, o: &Reading) -> bool {
        matches!((self.week, o.week), (Some(a), Some(b)) if same(a, b)) && !self.apart(o)
    }

    /// An account has one live window of a kind, so two are two accounts. What is missing says nothing.
    fn apart(&self, o: &Reading) -> bool {
        let differ = |a, b| matches!((a, b), (Some(a), Some(b)) if !same(a, b));
        differ(self.week, o.week) || differ(self.five, o.five)
    }

    fn join(&self, o: &Reading) -> Reading {
        Reading { dir: self.dir, five: Window::newer(self.five, o.five), week: Window::newer(self.week, o.week), at: self.at.max(o.at) }
    }
}

/// What is known of one account, as of `now`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    pub five: Option<Window>,
    pub week: Option<Window>,
    /// When a session last said so.
    pub at: u64,
    pub now: u64,
}

impl Usage {
    fn of(r: Reading, now: u64) -> Usage {
        Usage { five: r.five, week: r.week, at: r.at, now }
    }

    /// The most subagents a session may have by the 5-hour window, if that says so.
    pub fn agents(&self) -> Option<u32> {
        match self.five?.pct {
            NONE_AT.. => Some(0),
            ONE_AT.. => Some(1),
            _ => None,
        }
    }

    /// No new session.
    pub fn spent(&self) -> bool {
        self.five.is_some_and(|w| w.pct >= NONE_AT)
    }

    /// "5-hour usage 92%, resets in 1h10m"
    pub fn why(&self) -> String {
        self.five.map_or("5-hour usage unknown".into(), |w| format!("5-hour usage {}", w.text(self.now)))
    }

    /// Both windows.
    pub fn text(&self) -> String {
        format!("{}; weekly {}", self.why(), self.week.map_or("unknown".into(), |w| w.text(self.now)))
    }

    pub fn json(&self) -> String {
        let of = |w: Option<Window>| w.map_or("null".into(), |w| format!("{{\"used_pct\":{},\"resets_at\":{}}}", w.pct, w.resets));
        format!("{{\"five_hour\":{},\"seven_day\":{},\"seen_at\":{}}}", of(self.five), of(self.week), self.at)
    }
}

/// The lines of directory `dir` that say which account it has now. One with a live 5-hour window outweighs those
/// without: after another login, or once Anthropic resets a week early, the old line goes with its 5 hours and not with its week.
fn current(list: &[Reading], dir: u64) -> Vec<Reading> {
    let mut own: Vec<Reading> = list.iter().filter(|r| r.dir == dir).copied().collect();
    if own.iter().any(|r| r.five.is_some()) {
        own.retain(|r| r.five.is_some());
    }
    own
}

/// The usage of the account that directory `dir` of the machine with the lines `own` has, from `all` that any machine saw.
/// `None` when that directory said nothing, or its account cannot be told.
fn usage_of(all: &[Reading], own: &[Reading], dir: Option<u64>, now: u64) -> Option<Usage> {
    let [mine] = current(own, dir?)[..] else { return None };
    let like: Vec<&Reading> = all.iter().filter(|r| mine.one(r)).collect();
    // Without 5 hours of its own it could be any of two whose weeks end together.
    if like.iter().any(|a| like.iter().any(|b| a.apart(b))) {
        return None;
    }
    Some(Usage::of(like.into_iter().fold(mine, |a, r| a.join(r)), now))
}

/// Puts `r` into `list` and returns what its account is known to have used.
fn add(list: &mut Vec<Reading>, r: Reading) -> Reading {
    let near: Vec<usize> = (0..list.len()).filter(|&i| list[i].dir == r.dir && !list[i].apart(&r)).collect();
    let got = match near[..] {
        [i] => {
            list[i] = list[i].join(&r);
            list[i]
        }
        [] => {
            list.push(r);
            r
        }
        // It names one window only, and could be of either.
        _ => return r,
    };
    let keep = current(list, r.dir);
    list.retain(|x| x.dir != r.dir || keep.contains(x));
    while list.len() > KEEP {
        let oldest = (0..list.len()).min_by_key(|&i| list[i].at).unwrap_or(0);
        list.remove(oldest);
    }
    got
}

fn path() -> PathBuf {
    session::seen_path().with_file_name("usage")
}

fn read(path: &Path, now: u64) -> Vec<Reading> {
    let mut text = vec![];
    let _ = std::fs::File::open(path).map(|f| f.take(4096).read_to_end(&mut text));
    String::from_utf8_lossy(&text).lines().filter_map(|l| Reading::parse(l, now)).collect()
}

/// Adds `r` to the file and returns what its account is known to have used, also when nothing can be written. The lock is
/// asked for `tries` times, 5 ms apart: Claude Code cancels a status line that takes long, and the next one says it again.
fn store(path: &Path, r: Reading, now: u64, tries: u32) -> Reading {
    let make = |p: &Path| std::fs::File::options().write(true).create(true).truncate(false).mode(0o600).open(p);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(path));
    let lock = make(&path.with_file_name("usage.lock")).ok().filter(|f| {
        (0..tries).any(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            f.try_lock().is_ok()
        })
    });
    let before = read(path, now);
    let mut list = before.clone();
    let got = add(&mut list, r);
    let still = |a: &Reading, b: &Reading| Reading { at: 0, ..*a } == Reading { at: 0, ..*b } && b.at < a.at + AGAIN_S;
    let news = before.len() != list.len() || !before.iter().zip(&list).all(|(a, b)| still(a, b));
    if lock.is_some() && news {
        let new = path.with_file_name("usage.new");
        let text: String = list.iter().map(Reading::line).collect();
        let _ = make(&new).and_then(|mut f| f.set_len(0).and_then(|()| f.write_all(text.as_bytes()))).and_then(|()| std::fs::rename(&new, path));
    }
    got
}

fn field<'a>(j: &'a Json, key: &str) -> Option<&'a Json> {
    match j {
        Json::Obj(f) => f.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// The two windows in the JSON of a status line.
fn windows(j: &Json, now: u64) -> (Option<Window>, Option<Window>) {
    let of = |name: &str, max| {
        let w = field(field(j, "rate_limits")?, name)?;
        let num = |key: &str| match field(w, key)? {
            Json::Num(n) => n.parse::<f64>().ok(),
            _ => None,
        };
        Window::new(num("used_percentage")?, num("resets_at")?, now, max)
    };
    (of("five_hour", FIVE_MAX_S), of("seven_day", WEEK_MAX_S))
}

/// The config directory of a session, by its inode: from the `transcript_path` in what Claude Code sent, which is
/// `<dir>/projects/<project>/<session>.jsonl`, else from the environment, where `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` leaves no
/// `CLAUDE_CONFIG_DIR`. `tmux` asks tmux then, as the probe does, but only for a session inside one: another did not get
/// its environment from there.
fn dir_of(sent: Option<&Json>, tmux: bool) -> Option<u64> {
    let said = sent.and_then(|j| field(j, "transcript_path")).and_then(|t| match t {
        Json::Str(t) => Path::new(t).ancestors().nth(2).filter(|p| p.ends_with("projects"))?.parent(),
        _ => None,
    });
    let set = |k| std::env::var_os(k).filter(|v| !v.is_empty());
    let from_tmux = || {
        let out = Command::new("tmux").args(["show-environment", "-g", "CLAUDE_CONFIG_DIR"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let dir = String::from_utf8_lossy(&out.stdout).trim_end().strip_prefix("CLAUDE_CONFIG_DIR=")?.to_string();
        (!dir.is_empty()).then(|| PathBuf::from(dir))
    };
    let dir = said.map(Path::to_path_buf).or_else(|| set("CLAUDE_CONFIG_DIR").map(PathBuf::from)).or_else(|| if tmux && set("TMUX").is_some() { from_tmux() } else { None });
    std::fs::metadata(dir.unwrap_or_else(|| config::home().join(".claude"))).ok().map(|m| m.ino())
}

/// `pud statusline`. It stands in the place of the owner's status line and runs in every session after each message: no
/// config, no probe, no ssh, and never an error.
pub fn statusline() -> i32 {
    let mut text = vec![];
    let _ = std::io::stdin().take(1 << 20).read_to_end(&mut text);
    let now = session::now_ms() / 1000;
    let Ok(j) = Json::parse(&String::from_utf8_lossy(&text)) else { return 0 };
    let (five, week) = windows(&j, now);
    let mut r = Reading { dir: 0, five, week, at: now };
    if !r.live() {
        return 0;
    }
    if let Some(dir) = dir_of(Some(&j), false) {
        r = store(&path(), Reading { dir, ..r }, now, 20);
    }
    let of = |name: &str, w: Option<Window>| w.map(|w| format!("{name} {}% ({})", w.pct, left(w.resets.saturating_sub(now))));
    let line = [of("5h", r.five), of("7d", r.week)].into_iter().flatten().collect::<Vec<_>>().join("  ");
    let _ = writeln!(std::io::stdout(), "{line}");
    0
}

/// What the session that asks has used, by what sessions here said, itself among them. No other machine is asked.
pub(crate) fn here(sent: Option<&Json>) -> Option<Usage> {
    let now = session::now_ms() / 1000;
    let all = read(&path(), now);
    usage_of(&all, &all, dir_of(sent, true), now)
}

/// Fills in `Probe::usage` for a new session on each machine, from what any of them and this one saw.
pub fn fill(probes: &mut [Result<Probe, String>]) {
    let now = session::now_ms() / 1000;
    let mut all = read(&path(), now);
    all.extend(probes.iter().flatten().flat_map(|p| p.readings.iter().copied()));
    for p in probes.iter_mut().flatten() {
        p.usage = usage_of(&all, &p.readings, p.usage_dir, now);
    }
}

/// A line per account for `pud status`, with the machines that saw it.
pub fn lines(seen: &[(&str, &Probe)]) -> Vec<String> {
    let now = session::now_ms() / 1000;
    let mut out: Vec<(Vec<&str>, Reading)> = vec![];
    for (name, r) in seen.iter().flat_map(|(n, p)| p.readings.iter().map(move |r| (*n, r))) {
        match out.iter_mut().find(|(_, o)| o.one(r)) {
            Some((names, o)) => {
                *o = o.join(r);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            None => out.push((vec![name], *r)),
        }
    }
    if out.is_empty() {
        return vec!["Claude usage unknown: no session said it lately through pud statusline (docs/agent-limit-hook.md)".into()];
    }
    out.iter().map(|(names, r)| format!("Claude {}; seen on {} {} ago", Usage::of(*r, now).text(), names.join(", "), session::age((now - r.at.min(now)) * 1000))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const NOW: u64 = 1_800_000_000;
    const FIVE: u64 = NOW + 2 * 3600 + 300;
    const WEEK: u64 = NOW + 3 * 86400 + 4 * 3600;

    fn w(pct: u8, resets: u64) -> Option<Window> {
        Some(Window { pct, resets })
    }

    fn r(dir: u64, five: Option<Window>, week: Option<Window>) -> Reading {
        Reading { dir, five, week, at: NOW }
    }

    #[test]
    fn reads_the_windows_and_nothing_that_is_no_window() {
        let of = |limits: &str| windows(&Json::parse(&format!("{{\"cwd\":\"/r/x\",\"rate_limits\":{limits}}}")).unwrap(), NOW);
        assert_eq!(of(&format!("{{\"five_hour\":{{\"used_percentage\":74.9,\"resets_at\":{FIVE}}},\"seven_day\":{{\"used_percentage\":120,\"resets_at\":{WEEK}.5}}}}")), (w(74, FIVE), w(100, WEEK)));
        assert_eq!(of(&format!("{{\"seven_day\":{{\"used_percentage\":0,\"resets_at\":{WEEK}}},\"spend_limit\":{{\"used_percentage\":9}}}}")), (None, w(0, WEEK)));
        for bad in ["null".to_string(), "[]".into(), "{\"five_hour\":null}".into(), format!("{{\"five_hour\":{{\"used_percentage\":null,\"resets_at\":{FIVE}}}}}"), format!("{{\"five_hour\":{{\"used_percentage\":-1,\"resets_at\":{FIVE}}}}}"), format!("{{\"five_hour\":{{\"used_percentage\":95,\"resets_at\":{NOW}}}}}"), format!("{{\"five_hour\":{{\"used_percentage\":95,\"resets_at\":{WEEK}}}}}"), "{\"five_hour\":{\"used_percentage\":1e999,\"resets_at\":1e999}}".into()] {
            assert_eq!(of(&bad), (None, None), "{bad}");
        }
    }

    #[test]
    fn a_line_is_read_back_and_anything_else_is_not() {
        for x in [r(7, w(82, FIVE), w(41, WEEK)), r(7, None, w(41, WEEK)), r(7, w(82, FIVE), None)] {
            assert_eq!(Reading::parse(x.line().trim(), NOW), Some(x));
        }
        assert_eq!(Reading::parse(&r(7, w(82, FIVE), w(41, WEEK)).line(), FIVE), Some(Reading { at: NOW, ..r(7, None, w(41, WEEK)) }), "past its reset");
        assert_eq!(Reading::parse(&format!("7 5 {FIVE} - - {}", NOW + 999), NOW).unwrap().at, NOW);
        for bad in ["", "7 - - - - 5", "x 5 1 5 1 5", &format!("7 NaN {FIVE} - - 5"), &format!("7 95 {} - - 5", NOW + 30 * 86400), &format!("7 95 {FIVE} - - 5 \x1b[2J")] {
            assert_eq!(Reading::parse(bad, NOW), None, "{bad}");
        }
    }

    #[test]
    fn a_stale_session_does_not_lower_the_figure_and_a_new_window_does() {
        let mut list = vec![];
        add(&mut list, r(7, w(60, FIVE), w(40, WEEK)));
        add(&mut list, r(7, w(82, FIVE + 1), w(41, WEEK - 1)));
        assert_eq!(add(&mut list, r(7, w(60, FIVE), w(40, WEEK))), r(7, w(82, FIVE + 1), w(41, WEEK)));
        assert_eq!(list.len(), 1);
        // Once its 5 hours are over, as `read` leaves it.
        list[0].five = None;
        let next = r(7, w(3, FIVE + 5000), w(42, WEEK));
        assert_eq!((add(&mut list, next), list.len()), (next, 1));
    }

    #[test]
    fn two_live_5_hour_windows_are_two_accounts_whatever_the_week_says() {
        // Another login, after one that named no week.
        let mut list = vec![r(7, w(95, FIVE), None)];
        let new = r(7, w(3, FIVE - 1200), w(1, WEEK));
        assert_eq!(add(&mut list, new), new);
        assert_eq!((list.len(), usage_of(&list, &list, Some(7), NOW)), (2, None));
        // Two directories whose weeks reset on the same hour.
        let (full, free) = (r(7, w(95, FIVE), w(41, WEEK)), r(8, w(3, FIVE - 1200), w(1, WEEK + 60)));
        let of = |own: Reading, dir| usage_of(&[full, free, own], &[own], Some(dir), NOW).and_then(|u| u.five).map(|w| w.pct);
        assert_eq!((of(full, 7), of(free, 8)), (Some(95), Some(3)));
        assert_eq!(of(r(9, None, w(2, WEEK)), 9), None, "a directory without a live one could be either's");
    }

    #[test]
    fn accounts_are_told_apart_by_directory_and_by_week() {
        let other = WEEK + 86400;
        let of = |all: &[Reading], own: &[Reading], dir| usage_of(all, own, Some(dir), NOW).and_then(|u| u.five).map(|w| w.pct);
        let here = [r(7, w(95, FIVE), w(41, WEEK)), r(8, w(10, FIVE), w(5, other))];
        assert_eq!((of(&here, &here, 7), of(&here, &here, 8), of(&here, &here, 9)), (Some(95), Some(10), None));
        // A directory on another machine: its week says whose it is, also when its own 5 hours are over.
        let there = |week| [r(7, None, w(1, week))];
        let from = |there: &[Reading]| of(&[&here[..], there].concat(), there, 7);
        assert_eq!((from(&there(WEEK + 5)), from(&there(other)), from(&there(WEEK + 999)), from(&[])), (Some(95), Some(10), None, None));
        assert_eq!(from(&[r(7, w(20, FIVE), None)]), Some(20), "without a week it speaks for itself");
        assert_eq!(usage_of(&here, &here, None, NOW), None);
    }

    #[test]
    fn another_login_in_one_directory_is_unknown_until_the_old_windows_are_over() {
        let (old, new) = (r(7, w(95, FIVE), w(41, WEEK)), r(7, w(5, FIVE + 900), w(1, WEEK + 86400)));
        let mut list = vec![old];
        assert_eq!(add(&mut list, new), new);
        assert_eq!((list.len(), usage_of(&list, &list, Some(7), NOW)), (2, None));
        assert_eq!(add(&mut list, r(7, w(95, FIVE), None)), old, "without a week its 5 hours say whose it is");
        assert_eq!(list, [old, new]);
        // The 5 hours of the old one end first; its week does not keep it.
        list[0].five = None;
        assert_eq!(usage_of(&list, &list, Some(7), NOW).unwrap().five, new.five);
        add(&mut list, new);
        assert_eq!(list, [new]);
        add(&mut list, Reading { five: None, ..old });
        assert_eq!(list, [new]);
        for dir in 100..200 {
            add(&mut list, Reading { at: NOW + dir, ..r(dir, w(1, FIVE), None) });
        }
        assert_eq!((list.len(), list[0].dir), (KEEP, 184));
    }

    #[test]
    fn the_file_is_the_owners_alone_and_survives_many_at_once() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("usage");
        let path = dir.join("state/usage");
        std::thread::scope(|s| {
            for n in 1..=8u8 {
                let path = &path;
                s.spawn(move || store(path, r(7, w(n * 10, FIVE), w(41, WEEK)), NOW, 6000));
            }
        });
        // Whichever wrote last, the highest is there: the ones that waited read what was written before them.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("7 80 {FIVE} 41 {WEEK} {NOW}\n"));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // Nothing new is not written again.
        let ino = || std::fs::metadata(&path).unwrap().ino();
        let before = ino();
        store(&path, Reading { at: NOW + 59, ..r(7, w(70, FIVE), w(41, WEEK)) }, NOW + 59, 6000);
        assert_eq!(ino(), before);
        store(&path, Reading { at: NOW + 60, ..r(7, w(70, FIVE), w(41, WEEK)) }, NOW + 60, 6000);
        assert!(std::fs::read_to_string(&path).unwrap().ends_with(&format!(" {}\n", NOW + 60)));
    }

    #[test]
    fn says_the_percentage_the_window_and_the_reset() {
        let u = |five| Usage { five, week: w(41, WEEK), at: NOW, now: NOW };
        assert_eq!(u(w(92, FIVE)).text(), "5-hour usage 92%, resets in 2h05m; weekly 41%, resets in 3d04h");
        assert_eq!(u(None).text(), "5-hour usage unknown; weekly 41%, resets in 3d04h");
        assert_eq!([74, 75, 89, 90, 100].map(|n| u(w(n, FIVE)).agents()), [None, Some(1), Some(1), Some(0), Some(0)]);
        assert_eq!((u(w(89, FIVE)).spent(), u(w(90, FIVE)).spent(), u(None).spent(), u(None).agents()), (false, true, false, None));
        assert_eq!(Usage { week: w(100, WEEK), ..u(w(10, FIVE)) }.agents(), None, "the week is only shown");
        assert_eq!(left(61), "2m");
    }
}
