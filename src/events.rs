//! `pud events`: the watch's events in a log that outlives whoever listens, with a cursor per consumer.
//!
//! `$XDG_STATE_HOME/pud/events/` holds the log (`log`), what the last look at the machines saw (`record`,
//! `load`, as `watch` keeps them) and a `consumer-<name>` file each. No daemon is needed: every call looks at the
//! machines itself, one at a time (`lock`), and appends what is new; `--record` (`recorder`) goes on doing so. So an event belongs to nobody: a consumer is
//! given everything after the last id it acknowledged, again and again until it does, and a listener left over
//! from before takes nothing from the next one.
//!
//! The log is written before the record, so a crash between the two repeats an event and never loses one. An id
//! is never used twice, also when the log is deleted: a cursor from before would then hide what is new.

use crate::watch::{self, Level, Record};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The log is cut to this many events once it holds a fifth more.
const KEEP: usize = 5000;

/// One line of the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub id: u64,
    /// When it happened, or was first seen where nothing says when (ms).
    pub at: u64,
    /// As `watch --stdout` prints it (`watch::line`).
    pub line: String,
}

impl Event {
    fn parse(l: &str) -> Option<Event> {
        let (id, rest) = l.split_once('\t')?;
        let (at, line) = rest.split_once('\t')?;
        Some(Event { id: id.parse().ok()?, at: at.parse().ok()?, line: line.to_string() })
    }

    /// `<id>\t<time>\t<line>`.
    pub fn shown(&self) -> String {
        format!("{}\t{}\t{}", self.id, utc(self.at), self.line)
    }

    /// The session it is about; `-` for a machine's load.
    pub fn session(&self) -> &str {
        self.line.split('\t').nth(2).unwrap_or("-")
    }
}

/// `2026-12-24T04:40:12Z`.
pub fn utc(ms: u64) -> String {
    let (days, s) = (ms / 86_400_000, ms / 1000 % 86400);
    // Days to a date in the proleptic Gregorian calendar, with years that start in March.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// The time (ms) that `--since` names: so long ago (`90m`, `8h`, `2d`), or a UTC date or time as `utc` prints it,
/// `2026-12-24` or `2026-12-24T22:00`.
pub fn since(s: &str, now: u64) -> Option<u64> {
    if let Some((n, unit)) = s.char_indices().last().and_then(|(i, u)| Some((s[..i].parse::<u64>().ok()?, u))) {
        let ms = match unit {
            'm' => Some(60_000),
            'h' => Some(3_600_000),
            'd' => Some(86_400_000),
            _ => None,
        };
        if let Some(ms) = ms {
            return n.checked_mul(ms).map(|ago| now.saturating_sub(ago));
        }
    }
    let shape = "0000-00-00T00:00:00";
    let t = s.trim_end_matches('Z').replace(' ', "T");
    if ![10, 16, 19].contains(&t.len()) || !t.bytes().zip(shape.bytes()).all(|(c, s)| if s == b'0' { c.is_ascii_digit() } else { c == s }) {
        return None;
    }
    let n = |at: usize, len: usize| t.get(at..at + len).map_or(Some(0), |d| d.parse::<u64>().ok());
    let (y, m, d) = (n(0, 4)?, n(5, 2)?, n(8, 2)?);
    let (h, min, sec) = (n(11, 2)?, n(14, 2)?, n(17, 2)?);
    if y < 1970 || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || sec > 59 {
        return None;
    }
    // The reverse of `utc`.
    let (y, mp) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let (era, yoe) = (y / 400, y % 400);
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + d - 1;
    Some((days.checked_sub(719_468)? * 86400 + h * 3600 + min * 60 + sec) * 1000)
}

/// How far a consumer is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Cursor {
    pub acked: u64,
    /// The last event it was given, or was about to be: only a limit on what it may acknowledge.
    pub given: u64,
}

pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The directory all of it is in.
pub struct Store {
    dir: PathBuf,
}

fn err(p: &Path, e: std::io::Error) -> String {
    format!("cannot use {}: {e}", p.display())
}

/// `text` in `path`, whole or not at all.
fn replace(path: &Path, text: &str) -> Result<(), String> {
    let new = path.with_extension("new");
    let mut f = File::create(&new).map_err(|e| err(&new, e))?;
    f.write_all(text.as_bytes()).and_then(|()| f.sync_data()).map_err(|e| err(&new, e))?;
    std::fs::rename(&new, path).map_err(|e| err(path, e))
}

impl Store {
    /// The same without making the directory: for one that only reads.
    pub fn at(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn open(dir: PathBuf) -> Result<Store, String> {
        std::fs::create_dir_all(&dir).map_err(|e| err(&dir, e))?;
        Ok(Store { dir })
    }

    /// `$XDG_STATE_HOME/pud/events`.
    pub fn default_dir() -> PathBuf {
        crate::session::seen_path().with_file_name("events")
    }

    /// The lock `name`, waiting up to `max` for it.
    fn lock(&self, name: &str, max: Duration) -> Result<Option<File>, String> {
        let path = self.dir.join(name);
        let f = File::options().append(true).create(true).open(&path).map_err(|e| err(&path, e))?;
        let start = Instant::now();
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(Some(f)),
                Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < max => std::thread::sleep(Duration::from_millis(50)),
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(e)) => return Err(err(&path, e)),
            }
        }
    }

    /// The right to look at the machines and append, held until dropped; `None` when another `pud events` has it.
    pub fn turn(&self, max: Duration) -> Result<Option<File>, String> {
        self.lock("lock", max)
    }

    /// The right to be the one that records, held until dropped; `None` when another process has it.
    /// `how` is what `recording` gives to others.
    pub fn recorder(&self, how: &str) -> Result<Option<File>, String> {
        // `recording` of a check holds it for a moment, which must not end one that starts.
        let mut f = self.lock("recorder", Duration::from_secs(1))?;
        if let Some(f) = &mut f {
            f.set_len(0).and_then(|()| f.write_all(how.as_bytes())).map_err(|e| err(&self.dir.join("recorder"), e))?;
        }
        Ok(f)
    }

    /// What the process that records said of itself; `None` when none does.
    pub fn recording(&self) -> Option<String> {
        let mut f = File::open(self.dir.join("recorder")).ok()?;
        if f.try_lock_shared().is_ok() {
            return None;
        }
        let mut how = String::new();
        f.read_to_string(&mut how).ok()?;
        Some(how)
    }

    /// Another thing that a look keeps, as text: `stalls` or `slow`. Written only while holding [`Store::turn`].
    pub fn keep(&self, name: &str, text: &str) -> Result<(), String> {
        replace(&self.dir.join(name), text)
    }

    /// What [`Store::keep`] wrote last, or nothing.
    pub fn kept(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    /// How long ago the last look was.
    pub fn looked(&self) -> Option<Duration> {
        self.looked_at()?.elapsed().ok()
    }

    /// When it was, which tells one look from another.
    pub fn looked_at(&self) -> Option<SystemTime> {
        std::fs::metadata(self.dir.join("record")).ok()?.modified().ok()
    }

    pub fn record(&self) -> (Vec<Record>, Vec<Level>) {
        (watch::load(&self.dir.join("record")), watch::load_levels(&self.dir.join("load")))
    }

    /// Appends `new` (time, line), then keeps what this look saw. Only while holding [`Store::turn`].
    pub fn add(&self, new: &[(u64, String)], record: &[Record], levels: &[Level]) -> Result<(), String> {
        if !new.is_empty() {
            self.append(new)?;
        }
        replace(&self.dir.join("load"), &watch::levels_text(levels))?;
        replace(&self.dir.join("record"), &watch::text(record))
    }

    /// The highest id a consumer knows of, which the log may not reach any more.
    fn known(&self) -> Result<u64, String> {
        let mut top = 0;
        for f in std::fs::read_dir(&self.dir).map_err(|e| err(&self.dir, e))?.flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if let Some(name) = name.strip_prefix("consumer-").filter(|n| valid_name(n))
                && let Some(c) = self.read(name)?
            {
                top = top.max(c.acked).max(c.given);
            }
        }
        Ok(top)
    }

    fn append(&self, new: &[(u64, String)]) -> Result<(), String> {
        let path = self.dir.join("log");
        let mut f = File::options().read(true).append(true).create(true).open(&path).map_err(|e| err(&path, e))?;
        let mut bytes = vec![];
        f.read_to_end(&mut bytes).map_err(|e| err(&path, e))?;
        // A line that a crash cut short was not recorded, so what it said is in `new` again.
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if whole < bytes.len() {
            f.set_len(whole as u64).and_then(|()| f.seek(SeekFrom::End(0))).map_err(|e| err(&path, e))?;
        }
        let old = parse(&bytes[..whole]);
        let first = old.last().map_or(0, |e| e.id).max(self.known()?) + 1;
        let text: String = (first..).zip(new).map(|(id, (at, l))| format!("{id}\t{at}\t{l}\n")).collect();
        if old.len() + new.len() > KEEP + KEEP / 5 {
            let skip = (old.len() + new.len()).saturating_sub(KEEP).min(old.len());
            let kept: String = old[skip..].iter().map(|e| format!("{}\t{}\t{}\n", e.id, e.at, e.line)).collect();
            return replace(&path, &(kept + &text));
        }
        f.write_all(text.as_bytes()).and_then(|()| f.sync_data()).map_err(|e| err(&path, e))
    }

    pub fn log(&self) -> Result<Vec<Event>, String> {
        let path = self.dir.join("log");
        match std::fs::read(&path) {
            Ok(b) => Ok(parse(&b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(err(&path, e)),
        }
    }

    fn read(&self, name: &str) -> Result<Option<Cursor>, String> {
        let path = self.dir.join(format!("consumer-{name}"));
        match std::fs::read_to_string(&path) {
            Ok(t) => {
                let mut n = t.split_whitespace().map(|w| w.parse::<u64>().ok());
                match (n.next().flatten(), n.next().flatten()) {
                    (Some(acked), Some(given)) => Ok(Some(Cursor { acked, given })),
                    _ => Err(format!("{} is damaged; delete it, and {name} starts at the end of the log", path.display())),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(err(&path, e)),
        }
    }

    /// `name`'s cursor after `change`, which gets `None` for a name that is not a consumer yet, kept.
    fn cursor(&self, name: &str, change: impl FnOnce(Option<Cursor>) -> Result<Cursor, String>) -> Result<Cursor, String> {
        let _held = self.lock("consumers.lock", Duration::from_secs(10))?.ok_or("another pud events holds the cursors; try again")?;
        let path = self.dir.join(format!("consumer-{name}"));
        let old = self.read(name)?;
        let c = change(old)?;
        if old != Some(c) {
            replace(&path, &format!("{} {}\n", c.acked, c.given))?;
        }
        Ok(c)
    }

    /// Makes `name` a consumer if it is not one yet, from the end of the log on.
    pub fn join(&self, name: &str) -> Result<Cursor, String> {
        let last = self.log()?.last().map_or(0, |e| e.id).max(self.known()?);
        self.cursor(name, |c| Ok(c.unwrap_or(Cursor { acked: last, given: last })))
    }

    /// What `name` has not acknowledged, and how many of those the log no longer has.
    pub fn owed(&self, name: &str) -> Result<(Vec<Event>, u64), String> {
        let c = self.join(name)?;
        let all = self.log()?;
        let lost = all.first().map_or(0, |e| e.id.saturating_sub(c.acked + 1));
        Ok((all.into_iter().filter(|e| e.id > c.acked).collect(), lost))
    }

    /// `name` is about to be given everything up to `id`, and may acknowledge it from now on.
    pub fn given(&self, name: &str, id: u64) -> Result<(), String> {
        self.join(name)?;
        self.cursor(name, |c| {
            let c = c.unwrap_or_default();
            Ok(Cursor { given: c.given.max(id), ..c })
        })
        .map(|_| ())
    }

    /// `name` is done with everything up to `id`, which it must have been given. An older one changes nothing.
    pub fn ack(&self, name: &str, id: u64) -> Result<Cursor, String> {
        self.cursor(name, |c| {
            let c = c.ok_or_else(|| format!("no consumer {name} yet, so it has nothing to acknowledge; start it with pud events --consumer {name}"))?;
            if id > c.given {
                return Err(format!("{name} was given nothing after {}, so it cannot acknowledge {id}", c.given));
            }
            Ok(Cursor { acked: c.acked.max(id), ..c })
        })
    }
}

/// The whole lines of a log. One that does not parse is skipped, and so is a last one still being written.
fn parse(bytes: &[u8]) -> Vec<Event> {
    let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    String::from_utf8_lossy(&bytes[..whole]).lines().filter_map(Event::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    /// Keep the folder as long as the store.
    fn store(name: &str) -> (Scratch, Store) {
        let dir = Scratch::new(name);
        let s = Store::open(dir.join("x")).unwrap();
        (dir, s)
    }

    fn add(s: &Store, lines: &[&str]) {
        let new: Vec<(u64, String)> = lines.iter().map(|l| (1000, l.to_string())).collect();
        s.add(&new, &[], &[]).unwrap();
    }

    fn owed(s: &Store, name: &str) -> Vec<(u64, String)> {
        s.owed(name).unwrap().0.into_iter().map(|e| (e.id, e.line)).collect()
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_798_087_212_999), "2026-12-24T04:40:12Z");
        assert_eq!(utc(1_798_761_599_000), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn since_takes_an_age_or_a_utc_time() {
        let now = 1_798_087_212_000;
        assert_eq!([since("90m", now), since("8h", now), since("2d", now)], [90, 480, 2880].map(|m| Some(now - m * 60_000)));
        for t in ["1970-01-01T00:00:00Z", "2000-02-29T00:00:00Z", "2026-12-24T04:40:12Z", "2027-03-01T23:59:59Z"] {
            assert_eq!(since(t, now).map(utc).as_deref(), Some(t));
        }
        assert_eq!(since("2026-12-24", now), since("2026-12-24T00:00", now));
        for bad in ["", "h", "8", "8w", "yesterday", "2026-13-01", "2026-12-24T25:00", "2026-1-1", "é", "24-12-2026"] {
            assert_eq!(since(bad, now), None, "{bad}");
        }
    }

    #[test]
    fn who_records_is_seen_only_while_it_does() {
        let (_dir, s) = store("recording");
        assert_eq!(s.recording(), None);
        // A check that looks at this moment.
        std::fs::write(s.dir.join("recorder"), "").unwrap();
        let check = File::open(s.dir.join("recorder")).unwrap();
        check.lock_shared().unwrap();
        let end = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(check);
        });
        let held = s.recorder("notify").unwrap();
        end.join().unwrap();
        assert_eq!(s.recording().as_deref(), Some("notify"));
        drop(held);
        // Not at once: see `only_one_looks_at_a_time`.
        assert!((0..100).any(|_| s.recording().is_none() || { std::thread::sleep(Duration::from_millis(50)); false }));
    }

    #[test]
    fn each_consumer_is_owed_all_it_has_not_acknowledged() {
        let (_dir, s) = store("owed");
        add(&s, &["before"]);
        // New, it starts at the end; the past is not news.
        assert!(owed(&s, "a").is_empty());
        add(&s, &["x", "y"]);
        let xy = vec![(2, "x".to_string()), (3, "y".to_string())];
        assert_eq!(owed(&s, "a"), xy);
        assert!(owed(&s, "b").is_empty());
        // Asked again, also after it was given them, it is still owed them.
        s.given("a", 3).unwrap();
        assert_eq!(owed(&s, "a"), xy);
        s.ack("a", 2).unwrap();
        add(&s, &["z"]);
        assert_eq!(owed(&s, "a"), [(3, "y".into()), (4, "z".into())]);
        // One that missed z cannot acknowledge it, and an old acknowledgement takes nothing back.
        assert!(s.ack("a", 4).unwrap_err().contains("given nothing after 3"));
        assert_eq!(s.ack("a", 1).unwrap(), Cursor { acked: 2, given: 3 });
        // The other one has its own.
        assert_eq!(owed(&s, "b"), [(4, "z".into())]);
    }

    #[test]
    fn a_line_cut_short_is_dropped_and_its_id_used_again() {
        let (_dir, s) = store("cut");
        s.join("a").unwrap();
        add(&s, &["x"]);
        File::options().append(true).open(s.dir.join("log")).unwrap().write_all(b"2\t1000\twaiti").unwrap();
        assert_eq!(owed(&s, "a"), [(1, "x".into())]);
        add(&s, &["waiting"]);
        assert_eq!(owed(&s, "a"), [(1, "x".into()), (2, "waiting".into())]);
    }

    #[test]
    fn the_log_is_cut_and_says_what_is_gone() {
        let (_dir, s) = store("trim");
        s.join("a").unwrap();
        for _ in 0..7 {
            add(&s, &["e"; 1000]);
        }
        let (e, lost) = s.owed("a").unwrap();
        assert_eq!((e.len(), lost, e[0].id, e.last().unwrap().id), (5000, 2000, 2001, 7000));
    }

    #[test]
    fn ids_go_on_when_the_log_is_lost() {
        let (_dir, s) = store("lost");
        s.join("a").unwrap();
        s.join("slow").unwrap();
        add(&s, &["x", "y", "z"]);
        s.given("a", 3).unwrap();
        s.ack("a", 2).unwrap();
        std::fs::remove_file(s.dir.join("log")).unwrap();
        // Somebody else fills the new log past a's cursor before a comes back.
        s.join("b").unwrap();
        add(&s, &["1", "2", "3", "4", "5"]);
        assert_eq!(owed(&s, "a").iter().map(|(id, _)| *id).collect::<Vec<_>>(), [4, 5, 6, 7, 8]);
        assert_eq!(owed(&s, "b").len(), 5);
        assert_eq!((s.owed("a").unwrap().1, s.owed("slow").unwrap().1, s.owed("b").unwrap().1), (1, 3, 0));
        // A name that never asked for events has none to acknowledge, and is not made up.
        assert!(s.ack("aa", 4).unwrap_err().contains("start it with pud events --consumer aa"));
        assert!(!s.dir.join("consumer-aa").exists());
    }

    #[test]
    fn only_one_looks_at_a_time() {
        let (_dir, s) = store("turn");
        let held = s.turn(Duration::ZERO).unwrap();
        assert!(held.is_some() && s.turn(Duration::ZERO).unwrap().is_none());
        drop(held);
        // Not at once: a child that another test starts holds a copy of the lock until it has become its program.
        assert!(s.turn(Duration::from_secs(5)).unwrap().is_some());
        assert!(valid_name("over-sight_2") && !valid_name("") && !valid_name("../x") && !valid_name("a.new"));
    }
}
