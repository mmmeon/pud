//! `pud runs`: what became of each `pud run` on this machine, how often a machine refused one, and which take longest.
//!
//! One tab-separated line per run in `$XDG_STATE_HOME/pud/runs` (`Entry`). It never holds the command,
//! which can carry a secret, nor its output.

use crate::session;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Lines older than this many days are dropped as new ones are written.
pub const KEEP_DAYS: u64 = 42;
/// How many days `pud runs` sums up without `--days`.
pub const DAYS: u32 = 7;
const DAY: u64 = 86400;

/// One run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    /// When it was asked for, in seconds since the epoch.
    pub at: u64,
    /// The directory name of its checkout.
    pub repo: String,
    /// Where it ran, or empty when no machine took it.
    pub machine: String,
    /// Seconds until a machine took it, or until it gave up.
    pub waited: u64,
    /// Seconds there, sending the checkout and `--get` included.
    pub ran: u64,
    /// What pud exited with. 125: pud could not run it.
    pub code: i32,
    /// Each machine that refused it, with the kind of its first refusal (`place::Refusal`).
    pub refused: Vec<(String, String)>,
    /// What kind of work it was: a name pud knows (`heavy::kind`), or empty.
    pub kind: String,
    /// The most memory it held (MiB), looked at every second; 0 when nobody could.
    pub peak_mb: u64,
}

impl Entry {
    /// Notes the refusals of one look at the pool; a machine's first one stays.
    pub fn refuse<'a>(&mut self, refused: impl Iterator<Item = (&'a str, &'a str)>) {
        for (m, kind) in refused {
            if !self.refused.iter().any(|(n, _)| n == m) {
                self.refused.push((m.to_string(), kind.to_string()));
            }
        }
    }

    fn line(&self) -> String {
        let field = |s: &str| {
            let t: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            if t.is_empty() { "-".to_string() } else { t }
        };
        let refused: Vec<String> = self.refused.iter().map(|(m, k)| format!("{m}:{k}")).collect();
        format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", self.at, field(&self.repo), field(&self.machine), self.waited, self.ran, self.code, field(&refused.join(",")), field(&self.kind), self.peak_mb)
    }

    fn parse(line: &str) -> Option<Entry> {
        let mut f: Vec<&str> = line.split('\t').collect();
        if f.len() == 7 {
            // From an older pud, without the last two fields.
            f.extend(["-", "0"]);
        }
        let [at, repo, machine, waited, ran, code, refused, kind, peak_mb, ..] = f[..] else { return None };
        let text = |s: &str| if s == "-" { String::new() } else { s.to_string() };
        Some(Entry {
            at: at.parse().ok()?,
            repo: text(repo),
            machine: text(machine),
            waited: waited.parse().ok()?,
            ran: ran.parse().ok()?,
            code: code.parse().ok()?,
            refused: text(refused).split(',').filter_map(|r| r.rsplit_once(':')).map(|(m, k)| (m.into(), k.into())).collect(),
            kind: text(kind),
            peak_mb: peak_mb.parse().ok()?,
        })
    }
}

pub fn path() -> PathBuf {
    session::seen_path().with_file_name("runs")
}

/// Adds `e`, under a lock, and drops what is older than `KEEP_DAYS` once the oldest is a week past that.
pub fn add(path: &Path, e: &Entry) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = File::options().read(true).append(true).create(true).open(path)?;
    // A writer holds it for a moment only. A stuck one must not hold up a run that has ended.
    let mut tries = 0;
    while let Err(e) = f.try_lock() {
        if tries == 20 {
            return Err(e.into());
        }
        tries += 1;
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let mut bytes = vec![];
    f.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let age = |l: &str| Entry::parse(l).map_or(u64::MAX, |o| e.at.saturating_sub(o.at) / DAY);
    if text.lines().next().is_some_and(|l| age(l) > KEEP_DAYS + 7) {
        let kept: String = text.lines().filter(|l| age(l) <= KEEP_DAYS).map(|l| format!("{l}\n")).collect();
        f.set_len(0)?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(kept.as_bytes())?;
    }
    f.write_all(e.line().as_bytes())
}

/// A run that has not ended: its line in `runs`, and a file for as long as it goes on (`Going`).
pub struct Note {
    pub entry: Entry,
    /// Shared with the thread that writes how long it has run; `None` when the file could not be made.
    live: Option<Arc<Mutex<Live>>>,
}

struct Live {
    going: Going,
    /// Locked for as long as the run goes on.
    file: File,
    path: PathBuf,
    took: Instant,
}

impl Live {
    fn write(&mut self) {
        if !self.going.machine.is_empty() {
            self.going.ran = self.took.elapsed().as_secs();
        }
        let line = self.going.line();
        // In one go and then cut, so that a reader finds a whole first line at any time.
        let _ = self.file.write_all_at(line.as_bytes(), 0).and_then(|()| self.file.set_len(line.len() as u64));
    }
}

/// How often a run writes how long it has run.
const BEAT: Duration = Duration::from_secs(10);

/// A run in flight, asked for on this machine.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Going {
    pub pid: u32,
    pub repo: String,
    /// The directory it was asked for in.
    pub cwd: String,
    /// The Claude session that asked, or empty.
    pub session: String,
    pub kind: String,
    /// Where it runs, or empty while it waits for room.
    pub machine: String,
    /// When it was asked for, or when that machine took it (s).
    pub since: u64,
    /// How long it has run there (s), by the clock that `Entry::ran` goes by, which stands still while the machine sleeps;
    /// written every `BEAT`.
    pub ran: u64,
}

impl Note {
    /// Shows the run to others (`going`). That is a help and never a reason not to run.
    pub fn open(dir: &Path, entry: Entry, cwd: &Path, session: &str) -> Note {
        let going = Going { pid: std::process::id(), repo: entry.repo.clone(), cwd: cwd.to_string_lossy().into_owned(), session: session.into(), kind: entry.kind.clone(), since: entry.at, ..Default::default() };
        let (path, new) = (dir.join(going.pid.to_string()), dir.join(format!(".{}", going.pid)));
        // Locked before it has its name, so that nobody takes it for one that a dead run left.
        let make = || {
            std::fs::create_dir_all(dir).ok()?;
            let file = File::create(&new).ok()?;
            file.try_lock().ok()?;
            file.write_all_at(going.line().as_bytes(), 0).ok()?;
            let held = File::open(dir).ok()?;
            // Whoever else holds it, for whatever reason, must not hold up a run.
            let mut tries = 0;
            while held.try_lock().is_err() {
                if tries == 20 {
                    let _ = std::fs::remove_file(&new);
                    return None;
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            std::fs::rename(&new, &path).ok()?;
            Some(Arc::new(Mutex::new(Live { going, file, path, took: Instant::now() })))
        };
        let live = make();
        if let Some(l) = &live {
            let l = Arc::downgrade(l);
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(BEAT);
                    let Some(l) = l.upgrade() else { return };
                    l.lock().unwrap_or_else(|e| e.into_inner()).write();
                }
            });
        }
        Note { entry, live }
    }

    /// `machine` takes it after `waited` seconds, or gave it back when that is empty.
    pub fn took(&mut self, machine: &str, waited: u64) {
        (self.entry.machine, self.entry.waited) = (machine.into(), waited);
        if let Some(l) = &self.live {
            let mut l = l.lock().unwrap_or_else(|e| e.into_inner());
            (l.going.machine, l.going.since, l.going.ran, l.took) = (machine.into(), self.entry.at + waited, 0, Instant::now());
            l.write();
        }
    }
}

impl Drop for Note {
    fn drop(&mut self) {
        if let Some(l) = &self.live {
            let _ = std::fs::remove_file(&l.lock().unwrap_or_else(|e| e.into_inner()).path);
        }
    }
}

impl Going {
    fn line(&self) -> String {
        let field = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
        format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", self.since, self.ran, field(&self.repo), field(&self.machine), field(&self.kind), field(&self.session), field(&self.cwd))
    }

    fn parse(pid: u32, text: &str) -> Option<Going> {
        let [since, ran, repo, machine, kind, session, cwd] = text.split_once('\n')?.0.split('\t').collect::<Vec<_>>()[..] else { return None };
        Some(Going { pid, since: since.parse().ok()?, ran: ran.parse().ok()?, repo: repo.into(), machine: machine.into(), kind: kind.into(), session: session.into(), cwd: cwd.into() })
    }

    /// "cargo run of pud on desktop for 25m, usually 4m00s, at most 9m10s (12 seen)" when it goes on for well past its
    /// usual time: over twice the median and over the longest of at least three such runs there, by a minute. The log
    /// knows a command only by its `kind`, so a program pud does not know is never judged.
    pub fn slow(&self, past: &[Entry]) -> Option<String> {
        if self.kind.is_empty() || self.machine.is_empty() {
            return None;
        }
        let mut t: Vec<u64> = past.iter().filter(|e| e.repo == self.repo && e.kind == self.kind && e.machine == self.machine && e.code != 125).map(|e| e.ran).collect();
        t.sort();
        let most = *t.last().filter(|_| t.len() >= 3)?;
        let usual = median(&t);
        let ran = self.ran;
        (ran > (2 * usual).max(most) + 60).then(|| format!("{} run of {} on {} for {}, usually {}, at most {} ({} seen)", self.kind, self.repo, self.machine, session::age(ran * 1000), span(usual), span(most), t.len()))
    }
}

/// Of sorted times, at least one.
fn median(t: &[u64]) -> u64 {
    (t[(t.len() - 1) / 2] + t[t.len() / 2]) / 2
}

/// Where the runs in flight are, a file each.
pub fn going_dir() -> PathBuf {
    session::seen_path().with_file_name("running")
}

/// Removes what a killed run left. A new run with its pid may have put its own file there meanwhile, so it looks again
/// while no run can (`Note::open`).
fn remove_dead(dir: &Path, path: &Path) {
    let Ok(held) = File::open(dir) else { return };
    if held.try_lock().is_ok() && File::open(path).is_ok_and(|f| f.try_lock_shared().is_ok()) {
        let _ = std::fs::remove_file(path);
    }
}

/// The runs in flight, longest first. A file whose lock is free is of a run that was killed, and goes.
pub fn going(dir: &Path) -> Vec<Going> {
    let mut all: Vec<Going> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse().ok()?;
            let mut f = File::open(e.path()).ok()?;
            if f.try_lock_shared().is_ok() {
                remove_dead(dir, &e.path());
                return None;
            }
            let mut text = String::new();
            f.read_to_string(&mut text).ok()?;
            Going::parse(pid, &text)
        })
        .collect();
    all.sort_by_key(|g| (g.since, g.pid));
    all
}

/// The runs of the last `days`. No file is no runs.
pub fn load(path: &Path, now: u64, days: u32) -> std::io::Result<Vec<Entry>> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        r => r?,
    };
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.lines().filter_map(Entry::parse).filter(|e| now.saturating_sub(e.at) <= u64::from(days) * DAY).collect())
}

/// A line per machine, by name: "desktop: 23 runs, 2 failed, 41m, waited 3m; refused 4: 3 login, 1 budget".
/// Then the runs no machine took.
pub fn summary(entries: &[Entry]) -> Vec<String> {
    let mut names: Vec<&str> = entries.iter().flat_map(|e| std::iter::once(e.machine.as_str()).chain(e.refused.iter().map(|r| r.0.as_str()))).filter(|n| !n.is_empty()).collect();
    names.sort();
    names.dedup();
    let runs = |n: usize| if n == 1 { "1 run".to_string() } else { format!("{n} runs") };
    let time = |s: u64| session::age(s * 1000);
    let mut out: Vec<String> = names
        .iter()
        .map(|name| {
            let here: Vec<&Entry> = entries.iter().filter(|e| e.machine == *name).collect();
            let mut s = format!("{name}: {}", runs(here.len()));
            let failed = here.iter().filter(|e| e.code != 0).count();
            if failed > 0 {
                s += &format!(", {failed} failed");
            }
            if !here.is_empty() {
                s += &format!(", {}", time(here.iter().map(|e| e.ran).sum()));
            }
            let waited: u64 = here.iter().map(|e| e.waited).sum();
            if waited > 0 {
                s += &format!(", waited {}", time(waited));
            }
            let mut kinds: Vec<(&str, usize)> = vec![];
            for (_, k) in entries.iter().flat_map(|e| &e.refused).filter(|r| r.0 == *name) {
                match kinds.iter_mut().find(|(n, _)| n == k) {
                    Some(c) => c.1 += 1,
                    None => kinds.push((k, 1)),
                }
            }
            if !kinds.is_empty() {
                kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                let parts: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
                s += &format!("; refused {}: {}", kinds.iter().map(|k| k.1).sum::<usize>(), parts.join(", "));
            }
            s
        })
        .collect();
    let none = entries.iter().filter(|e| e.machine.is_empty()).count();
    if none > 0 {
        out.push(format!("no machine took {}", runs(none)));
    }
    out
}

/// `pud runs --slowest`: a line per repo, command and machine, the longest usual run first. The command is only the
/// `kind` in the log, so `cargo build` and `cargo test` are one. Then what was left out, and what `ran` holds.
pub fn slowest(entries: &[Entry]) -> Vec<String> {
    // 125: it never ran, or not to its end, so its time says nothing about the suite.
    let (ran, out_of): (Vec<&Entry>, Vec<&Entry>) = entries.iter().partition(|e| !e.machine.is_empty() && e.code != 125);
    let mut rows: BTreeMap<(&str, &str, &str), Vec<&Entry>> = BTreeMap::new();
    for e in ran {
        let kind = if e.kind.is_empty() { "other" } else { &e.kind };
        rows.entry((&e.repo, kind, &e.machine)).or_default().push(e);
    }
    // The median and the longest.
    let times = |all: &[&Entry], of: fn(&Entry) -> u64| {
        let mut t: Vec<u64> = all.iter().map(|e| of(e)).collect();
        t.sort();
        (median(&t), t[t.len() - 1])
    };
    let mut rows: Vec<_> = rows.into_iter().map(|(key, all)| (times(&all, |e| e.ran), times(&all, |e| e.waited), key, all)).collect();
    // The sort is stable: ties stay in the order of the map.
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut out: Vec<String> = rows
        .iter()
        .map(|((ran, most), (waited, longest), (repo, kind, machine), all)| {
            let n = all.len();
            let failed = all.iter().filter(|e| e.code != 0).count();
            let failed = if failed > 0 { format!(" ({failed} failed)") } else { String::new() };
            let s = if n == 1 { "" } else { "s" };
            format!("{repo} {kind} on {machine}: {n} run{s}{failed}; ran {} usually, {} at most; waited {} usually, {} at most", span(*ran), span(*most), span(*waited), span(*longest))
        })
        .collect();
    if !out_of.is_empty() {
        out.push(format!("left out, as no machine took them or pud could not run them: {}", out_of.len()));
    }
    if !rows.is_empty() {
        out.push("\"ran\" includes sending the checkout, --get and waiting for another run of it there: the log does not part them".into());
    }
    out
}

/// `45s`, `4m05s`, `2h03m`: finer than `session::age`, for times to be compared.
pub fn span(s: u64) -> String {
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn entry(at: u64, machine: &str, code: i32, refused: &[(&str, &str)]) -> Entry {
        let mut e = Entry { at, repo: "pud".into(), machine: machine.into(), waited: 5, ran: 60, code, refused: vec![], kind: "cargo".into(), peak_mb: 900 };
        e.refuse(refused.iter().copied());
        e
    }

    #[test]
    fn a_line_reads_back_and_cannot_be_forged() {
        let e = entry(1000, "desktop", 0, &[("laptop", "budget"), ("laptop", "load"), ("mini", "os")]);
        assert_eq!(e.line(), "1000\tpud\tdesktop\t5\t60\t0\tlaptop:budget,mini:os\tcargo\t900\n");
        assert_eq!(Entry::parse(e.line().trim_end()), Some(e.clone()));
        let odd = Entry { repo: "a\tb\nc".into(), machine: String::new(), refused: vec![], ..e };
        assert_eq!(odd.line(), "1000\ta b c\t-\t5\t60\t0\t-\tcargo\t900\n");
        assert_eq!(Entry::parse("1\tpud\tm\t0\t9\t0\t-").map(|e| (e.ran, e.peak_mb)), Some((9, 0)), "an old one");
    }

    #[test]
    fn sums_up_per_machine() {
        let all = [
            entry(1, "desktop", 0, &[]),
            entry(2, "desktop", 1, &[("server", "down")]),
            entry(3, "laptop", 0, &[("desktop", "login")]),
            entry(4, "laptop", 0, &[("desktop", "login")]),
            entry(5, "", 125, &[("desktop", "budget"), ("laptop", "load")]),
        ];
        assert_eq!(
            summary(&all),
            [
                "desktop: 2 runs, 1 failed, 2m, waited 10s; refused 3: 2 login, 1 budget",
                "laptop: 2 runs, 2m, waited 10s; refused 1: 1 load",
                "server: 0 runs; refused 1: 1 down",
                "no machine took 1 run",
            ]
        );
        assert!(summary(&[]).is_empty());
    }

    #[test]
    fn slowest_first_per_repo_command_and_machine() {
        let run = |repo: &str, kind: &str, machine: &str, waited, ran, code| Entry { repo: repo.into(), kind: kind.into(), machine: machine.into(), waited, ran, code, ..Default::default() };
        let all = [
            run("pud", "cargo", "desktop", 0, 60, 0),
            run("pud", "cargo", "desktop", 10, 100, 1),
            run("pud", "cargo", "desktop", 200, 7500, 0),
            run("pud", "cargo", "laptop", 0, 300, 0),
            run("web", "", "desktop", 1, 20, 0),
            run("web", "", "desktop", 4, 31, 0),
            run("web", "", "desktop", 0, 9999, 125),
            run("web", "cargo", "", 600, 0, 125),
        ];
        let out = slowest(&all);
        assert_eq!(
            out[..4],
            [
                "pud cargo on laptop: 1 run; ran 5m00s usually, 5m00s at most; waited 0s usually, 0s at most",
                "pud cargo on desktop: 3 runs (1 failed); ran 1m40s usually, 2h05m at most; waited 10s usually, 3m20s at most",
                "web other on desktop: 2 runs; ran 25s usually, 31s at most; waited 2s usually, 4s at most",
                "left out, as no machine took them or pud could not run them: 2",
            ]
        );
        assert!(out.len() == 5 && out[4].starts_with("\"ran\" includes "), "{out:?}");
        assert_eq!(slowest(&all[7..]), ["left out, as no machine took them or pud could not run them: 1"]);
        assert!(slowest(&[]).is_empty());
    }

    #[test]
    fn a_run_in_flight_is_seen_until_it_ends() {
        let dir = Scratch::new("going");
        let d = dir.join("running");
        let mut n = Note::open(&d, entry(1000, "", 0, &[]), Path::new("/w/pud"), "s-1");
        let g = going(&d);
        assert_eq!((g.len(), g[0].machine.as_str(), g[0].session.as_str(), g[0].cwd.as_str(), g[0].since), (1, "", "s-1", "/w/pud", 1000));
        n.took("desktop", 30);
        assert_eq!((going(&d)[0].machine.as_str(), going(&d)[0].since), ("desktop", 1030));
        drop(n);
        assert!(going(&d).is_empty());
        // What a killed one leaves is nobody's.
        std::fs::write(d.join("77"), "1\t5\tpud\tdesktop\tcargo\t\t/w\n").unwrap();
        assert!(going(&d).is_empty() && !d.join("77").exists());
        // One that a live run has put in its place stays.
        let live = File::create(d.join("78")).unwrap();
        live.try_lock().unwrap();
        remove_dead(&d, &d.join("78"));
        assert!(d.join("78").exists());
        // A run goes on without a file when somebody sits on the directory.
        let held = File::open(&d).unwrap();
        held.lock().unwrap();
        let mut n = Note::open(&d, entry(1000, "", 0, &[]), Path::new("/w/pud"), "");
        n.took("desktop", 1);
        assert_eq!((n.live.is_none(), n.entry.machine.as_str(), std::fs::read_dir(&d).unwrap().count()), (true, "desktop", 1));
        // A line that got shorter and is not cut yet.
        assert_eq!(Going::parse(1, "1\t5\tpud\t\tcargo\t\t/w\nrgo\t\t/w\n").unwrap().cwd, "/w");
    }

    #[test]
    fn a_run_is_slow_only_well_past_what_it_took_before() {
        let past: Vec<Entry> = [60, 100, 300].iter().map(|r| Entry { ran: *r, ..entry(1, "desktop", 0, &[]) }).collect();
        let g = Going { pid: 1, repo: "pud".into(), kind: "cargo".into(), machine: "desktop".into(), since: 1000, ran: 360, ..Default::default() };
        let g = |ran| Going { ran, ..g.clone() };
        assert_eq!(g(360).slow(&past), None, "within a minute of the longest");
        assert_eq!(g(361).slow(&past).unwrap(), "cargo run of pud on desktop for 6m, usually 1m40s, at most 5m00s (3 seen)");
        assert_eq!(g(99_999).slow(&past[..2]), None, "too few to say");
        assert_eq!(Going { machine: "laptop".into(), ..g(99_999) }.slow(&past), None);
        assert_eq!(Going { machine: String::new(), ..g(99_999) }.slow(&past), None, "it waits for room");
        assert_eq!(Going { kind: String::new(), ..g(99_999) }.slow(&past), None);
    }

    #[test]
    fn old_lines_go_and_a_bad_one_is_skipped() {
        let dir = Scratch::new("runs");
        // Not there yet, so that `add` makes it.
        let p = dir.join("x/runs");
        for at in [DAY, 9 * DAY, 60 * DAY] {
            add(&p, &entry(at, "desktop", 0, &[])).unwrap();
        }
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        std::fs::write(&p, [b"junk \xff\n", text.as_bytes()].concat()).unwrap();
        assert_eq!(load(&p, 61 * DAY, 7).unwrap().len(), 1);
        assert_eq!(load(&p, 99 * DAY, 7).unwrap().len(), 0);
        add(&p, &entry(61 * DAY, "desktop", 0, &[])).unwrap();
        // Another holds the lock and does not let go: an error, soon.
        let held = File::open(&p).unwrap();
        held.lock().unwrap();
        assert!(add(&p, &entry(61 * DAY, "desktop", 0, &[])).is_err());
        assert_eq!(load(&dir.join("none"), 0, 7).unwrap().len(), 0);
    }
}
