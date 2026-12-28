//! `pud watch`: push to the owner's phone through a self-hosted ntfy server when a session starts
//! waiting or finishes a turn, and again every 30 minutes while it still waits.
//!
//! Each round compares the pool's live sessions with the record of the last round
//! (`$XDG_STATE_HOME/pud/watch`), so a restart does not repeat a push. [`step`] is the pure part.
//! With `--stdout` each event is one line on stdout as well, or instead ([`line`]), and so are a
//! session's start and end ([`lifecycle`]) and what it says with `pud report` ([`reports`]): an overseeing session reads them as they come.
//! The push itself is `curl`, since std has no TLS: every value, the token included, goes to curl
//! on stdin as a config file (`curl -K -`), so none of it is on a command line.

use crate::config::{Machine, Ntfy};
use crate::limits;
use crate::place::{self, State};
use crate::probe::Probe;
use crate::session::{self, Attention, Json, Session};
use crate::stall::Under;
use crate::trend::Trend;
use std::cmp::Ordering;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Seconds between rounds unless `--interval` says otherwise.
pub const POLL_S: u64 = 30;
/// A session still waiting is pushed again after this long.
pub const REMIND_MS: u64 = 30 * 60 * 1000;
/// Read when set, instead of the token file.
pub const TOKEN_ENV: &str = "PUD_NTFY_TOKEN";

/// One live session in a round, as a row of `pud ls --json` carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub machine: String,
    pub session: Session,
    /// The tmux option `@pud_task`.
    pub task: Option<String>,
    /// What goes on under it; not in a row of `pud ls --json`.
    pub under: Under,
}

/// The rows of `pud ls --json`.
pub fn parse_ls(text: &str) -> Result<Vec<Entry>, String> {
    let Json::Arr(rows) = Json::parse(text)? else { return Err("pud ls --json is not an array".into()) };
    rows.into_iter()
        .map(|row| {
            let Json::Obj(fields) = row else { return Err("a row is not an object".to_string()) };
            let machine = fields.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("machine", Json::Str(m)) => Some(m.clone()),
                _ => None,
            });
            let task = fields.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("task", Json::Str(t)) => Some(t.clone()),
                _ => None,
            });
            let machine = machine.ok_or("a row has no machine")?;
            Ok(Entry { machine, session: Session::from_fields(fields)?, task, under: Under::default() })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Waiting,
    /// Still waiting, `REMIND_MS` after the last push.
    Reminder,
    /// Went idle after the last round saw it in another state.
    Done,
    /// The same, but a background shell still runs. Never posted: `Done` follows when nothing runs.
    TurnDone,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Waiting => "waiting",
            Kind::Reminder => "still-waiting",
            Kind::Done => "done",
            Kind::TurnDone => "turn-done",
        }
    }

    /// Whether it goes to the phone, or only to `--stdout`.
    pub fn posts(self) -> bool {
        self != Kind::TurnDone
    }

    fn from_word(w: &str) -> Option<Kind> {
        [Kind::Waiting, Kind::Reminder, Kind::Done, Kind::TurnDone].into_iter().find(|k| k.word() == w)
    }
}

/// What the last round saw of one session, and its last push.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub machine: String,
    pub session_id: String,
    pub status: String,
    pub status_updated_at: u64,
    /// The kind and time (ms) of the last push for this session.
    pub pushed: Option<(Kind, u64)>,
    /// Kept for the line that says the session ended.
    pub cwd: String,
    pub name: String,
    /// The time of its last `pud report` that a line told of.
    pub reported: u64,
}

/// One message for the phone.
#[derive(Debug, Clone, PartialEq)]
pub struct Push {
    pub kind: Kind,
    pub machine: String,
    pub session_id: String,
    pub title: String,
    pub body: String,
    /// The same event for `--stdout`; see [`line`].
    pub line: String,
    /// When it happened (ms), by its machine's clock; a reminder's is now.
    pub at: u64,
}

/// One round: the pushes to make and the record to keep. `answered` are the machines whose probe
/// succeeded; the records of a silent machine are kept as they were, so its sessions are not
/// news when it answers again. Rules, against the session's record from the last round:
/// - waiting, and the record was not this same wait (another status or `statusUpdatedAt`, or no
///   record at all): push `waiting`;
/// - the same wait, last pushed `REMIND_MS` ago or more: push `still-waiting`;
/// - idle, the record was another status or an older idle (a turn ran between rounds), and the
///   owner has not seen it since: push `done`. A session first seen idle is not pushed;
/// - the same with a background shell still running: `turn-done`, and `done` once that has ended too.
pub fn step(prev: &[Record], cur: &[Entry], answered: &[String], seen: &[(String, u64)], now: u64) -> (Vec<Push>, Vec<Record>) {
    let mut pushes = vec![];
    let mut next: Vec<Record> = prev.iter().filter(|r| !answered.contains(&r.machine)).cloned().collect();
    for e in cur.iter().filter(|e| answered.contains(&e.machine)) {
        let s = &e.session;
        let old = prev.iter().find(|r| r.machine == e.machine && r.session_id == s.session_id);
        let same = old.is_some_and(|r| r.status == s.word() && r.status_updated_at == s.status_updated_at);
        let late = s.word() == "shell" && old.is_some_and(|r| r.status == "idle" && r.status_updated_at == s.status_updated_at);
        let kind = match s.word() {
            "waiting" if !same => Some(Kind::Waiting),
            "waiting" if old.and_then(|r| r.pushed).is_none_or(|(_, at)| now.saturating_sub(at) >= REMIND_MS) => Some(Kind::Reminder),
            "idle" if old.is_some() && !same && s.attention(session::seen_at(seen, &s.session_id)) == Attention::Done => Some(Kind::Done),
            "shell" if old.is_some() && !same && !late => Some(Kind::TurnDone),
            _ => None,
        };
        let pushed = match kind {
            Some(k) => {
                pushes.push(message(k, e, now));
                Some((k, now))
            }
            None => old.and_then(|r| r.pushed),
        };
        next.push(Record {
            machine: e.machine.clone(),
            session_id: s.session_id.clone(),
            // A shell only seen now under a turn that ended before is not the turn's: when it goes, that turn
            // is not done a second time.
            status: if late { "idle" } else { s.word() }.to_string(),
            status_updated_at: s.status_updated_at,
            pushed,
            cwd: s.cwd.clone(),
            name: s.name.clone(),
            reported: s.report.as_ref().map(|r| r.at).or(old.map(|r| r.reported)).unwrap_or(0),
        });
    }
    (pushes, next)
}

/// One event for `--stdout`, tab-separated: event, machine, session id, state, directory, name.
/// The event is a [`Kind`] word, `started`, `ended` or `report`, or of a machine `load` or `machine`; the state is the session's
/// (`Session::word`), `gone` once it ended, or what it reported. An empty field is `-`, and a tab or control character in one is a space.
pub fn line(event: &str, machine: &str, session_id: &str, state: &str, cwd: &str, name: &str) -> String {
    let field = |s: &str| {
        let t: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        if t.trim().is_empty() { "-".to_string() } else { t }
    };
    [event, machine, session_id, state, cwd, name].map(field).join("\t")
}

/// A session's start, end or report, for `--stdout` only; never pushed.
#[derive(Debug, Clone, PartialEq)]
pub struct Life {
    /// When a report was written; 0 for a start or end, of which only the round that saw it is known.
    pub at: u64,
    pub machine: String,
    pub session_id: String,
    pub line: String,
}

/// The sessions that started and that ended since the record of the last round, on the machines
/// that answered: `started` is one in `cur` with no record, `ended` a record with no session.
/// With no record at all, every live session has started. A session without an id is left out.
pub fn lifecycle(prev: &[Record], cur: &[Entry], answered: &[String]) -> (Vec<Life>, Vec<Life>) {
    let live = |e: &&Entry| answered.contains(&e.machine) && !e.session.session_id.is_empty();
    let started = cur
        .iter()
        .filter(live)
        .filter(|e| !prev.iter().any(|r| r.machine == e.machine && r.session_id == e.session.session_id))
        .map(|e| {
            let s = &e.session;
            Life { at: 0, machine: e.machine.clone(), session_id: s.session_id.clone(), line: line("started", &e.machine, &s.session_id, s.word(), &s.cwd, &s.name) }
        })
        .collect();
    let ended = prev
        .iter()
        .filter(|r| answered.contains(&r.machine) && !r.session_id.is_empty())
        .filter(|r| !cur.iter().any(|e| e.machine == r.machine && e.session.session_id == r.session_id))
        .map(|r| Life { at: 0, machine: r.machine.clone(), session_id: r.session_id.clone(), line: line("ended", &r.machine, &r.session_id, "gone", &r.cwd, &r.name) })
        .collect();
    (started, ended)
}

/// The sessions whose last `pud report` is not the one in the record (another time, not a later one: clocks step
/// back): a [`line`] with the state it
/// gives as the state, and one more field, its text. Never pushed.
pub fn reports(prev: &[Record], cur: &[Entry], answered: &[String]) -> Vec<Life> {
    let told = |e: &Entry| prev.iter().find(|r| r.machine == e.machine && r.session_id == e.session.session_id).map_or(0, |r| r.reported);
    cur.iter()
        .filter(|e| answered.contains(&e.machine))
        .filter_map(|e| {
            let (s, r) = (&e.session, e.session.report.as_ref().filter(|r| r.at != told(e))?);
            let line = line("report", &e.machine, &s.session_id, &r.state, &s.cwd, &s.name) + "\t" + &r.text;
            Some(Life { at: r.at, machine: e.machine.clone(), session_id: s.session_id.clone(), line })
        })
        .collect()
}

/// How long a machine must stay at a lower level before a line says so.
pub const CALM_MS: u64 = 10 * 60 * 1000;

/// A machine's level as last said: `Ok`, `Warn` or `Critical` (`place::level`).
#[derive(Debug, Clone, PartialEq)]
pub struct Level {
    pub machine: String,
    pub said: State,
    /// Since when (ms) it has been at a lower level than that, or 0.
    pub lower: u64,
    /// Since when (ms) it has been at a higher level, or 0.
    pub higher: u64,
    /// When (ms) its memory was last on the way to `critical`, or there; 0 when `rising` may be said again.
    pub rising: u64,
    /// The pid of its tmux server at the last look, or 0, and how many sessions were in it.
    pub tmux: u32,
    pub inside: u32,
    /// 0 when it answered, 1 after one look that failed, 2 when that was said, 3 after one good look since.
    pub down: u8,
    /// The sessions that were said to be over their limit of subagents.
    pub over: Vec<String>,
    /// Its low disk was said.
    pub disk: bool,
}

/// `machine`'s place in `levels`, made when it has none.
fn entry<'a>(levels: &'a mut Vec<Level>, machine: &str) -> &'a mut Level {
    let at = levels.iter().position(|l| l.machine == machine).unwrap_or_else(|| {
        levels.push(Level { machine: machine.into(), said: State::Ok, lower: 0, higher: 0, rising: 0, tmux: 0, inside: 0, down: 0, over: vec![], disk: false });
        levels.len() - 1
    });
    &mut levels[at]
}

/// The `machine` lines of a look that was answered: `up` at the second good look after a `down`, so that a bad line does
/// not go back and forth, and `tmux-gone` when the tmux server of the last look is not there any more and had sessions
/// in it, which went with it. A server ends with its last session, so one alone is no news. `runs` says whether a pid still runs,
/// for this machine only: with another `$TMUX` pud asks another server here.
pub fn up_lines(levels: &mut Vec<Level>, machine: &str, p: &Probe, runs: impl Fn(u32) -> bool) -> Vec<String> {
    let last = entry(levels, machine);
    let mut out = vec![];
    match last.down {
        2 => last.down = 3,
        3 => {
            last.down = 0;
            out.push(line("machine", machine, "", "up", "", "answers again"));
        }
        _ => last.down = 0,
    }
    let Some(pid) = p.tmux_pid else { return out };
    if last.tmux != 0 && last.tmux != pid {
        if runs(last.tmux) {
            return out;
        }
        if last.inside > u32::from(pid == 0) {
            let n = if last.inside == 1 { "1 session".into() } else { format!("{} sessions", last.inside) };
            let new = if pid == 0 { "" } else { "; another one runs now" };
            out.push(line("machine", machine, "", "tmux-gone", "", &format!("its tmux server ended with {n} in it{new}")));
        }
    }
    last.tmux = pid;
    last.inside = p.list.iter().chain(&p.others).filter(|s| !s.tmux.is_empty()).count() as u32;
    out
}

/// An `agents` line with the state `over` for each session that runs more subagents than its limit, once until it no
/// longer does. By the number that was set, not the lower one of a busy moment: those that run then were let in before.
pub fn over_lines(levels: &mut Vec<Level>, m: &Machine, p: &Probe, sets: &[limits::Set]) -> Vec<String> {
    let last = entry(levels, &m.name);
    let mut out = vec![];
    for s in p.list.iter().filter(|s| !s.session_id.is_empty()) {
        let (has, most) = (limits::running(p, &s.session_id), limits::agents(m, &s.session_id, sets));
        let was = last.over.iter().position(|i| *i == s.session_id);
        match (most.filter(|n| has > *n), was) {
            (Some(n), None) => {
                last.over.push(s.session_id.clone());
                out.push(line("agents", &m.name, &s.session_id, "over", &s.cwd, &format!("{}: {has} subagents, limit {n}", s.short())));
            }
            (None, Some(i)) => {
                last.over.remove(i);
            }
            _ => {}
        }
    }
    last.over.retain(|i| p.list.iter().any(|s| s.session_id == *i));
    out
}

/// Free disk (KiB) a machine must have over its line before `disk-low` may be said again.
const DISK_CALM_KB: u64 = 2 << 20;

/// The `machine` line `disk-low`, once, when the free disk goes under the line that `pud status` warns at.
pub fn disk_line(levels: &mut Vec<Level>, m: &Machine, p: &Probe) -> Option<String> {
    let last = entry(levels, &m.name);
    let low = place::disk_warning(m, p);
    if low.is_none() && p.disk_free_kb.is_some_and(|kb| kb >= (u64::from(m.min_free_gb.unwrap_or(place::MIN_FREE_GB)) << 20) + DISK_CALM_KB) {
        last.disk = false;
    }
    let why = low.filter(|_| !last.disk)?;
    last.disk = true;
    Some(line("machine", &m.name, "", "disk-low", "", &why))
}

/// The `machine` line `down` of a look that failed with `why`, once, for a machine that answered before: at once when its
/// login is gone, else at the second failure in a row, as one can be a hiccup. In a sandbox nothing is known, and a
/// connection that is full is up.
pub fn down_line(levels: &mut [Level], machine: &str, why: &str) -> Option<String> {
    let last = levels.iter_mut().find(|l| l.machine == machine)?;
    if last.down == 2 || why.starts_with(crate::ssh::SANDBOX) || why.starts_with(crate::ssh::FULL) {
        return None;
    }
    if last.down == 3 {
        last.down = 2;
        return None;
    }
    last.down = if why.starts_with("needs a login") { 2 } else { last.down + 1 };
    (last.down == 2).then(|| line("machine", machine, "", "down", "", why))
}

/// `warn` is said once a machine was there this long, which the next look can tell: a spike is over by then.
const SPIKE_MS: u64 = 20 * 1000;

/// `m`'s level now, and for `--stdout` a [`line`] when it is another one: `load`, the machine, the
/// level as the state, and what makes it so as the name. `critical` is said at once, `warn` at the second look,
/// a lower level after `CALM_MS` of it, so neither a spike nor a machine that sits at a threshold wakes the reader
/// again and again. The state `rising` comes once, before the level does, when the memory of the last ten minutes
/// (`trend`) goes on to `critical` in the next ten; again only after `CALM_MS` without that. A machine not in `levels` was ok.
pub fn load_line(levels: &mut Vec<Level>, machine: &str, p: &Probe, trend: &Trend, now: u64) -> Option<String> {
    let last = entry(levels, machine);
    let level = place::level(p, last.said);
    if level >= last.said {
        last.lower = 0;
    } else if last.lower == 0 {
        last.lower = now.max(1);
    }
    if level <= last.said {
        last.higher = 0;
    } else if last.higher == 0 {
        last.higher = now.max(1);
    }
    let passes = trend.mem_passes(p.mem_used_pct(), place::MEM_CRITICAL);
    let news = passes && last.rising == 0 && level.max(last.said) < State::Critical;
    if passes || level == State::Critical {
        last.rising = now.max(1);
    } else if now.saturating_sub(last.rising) >= CALM_MS {
        last.rising = 0;
    }
    let same = match level.cmp(&last.said) {
        Ordering::Equal => true,
        Ordering::Less => now.saturating_sub(last.lower) < CALM_MS,
        Ordering::Greater => level != State::Critical && now.saturating_sub(last.higher) < SPIKE_MS,
    };
    let why = trend.text().map_or(p.pressure(), |t| format!("{}; {t}", p.pressure()));
    if same {
        return news.then(|| line("load", machine, "", "rising", "", &why));
    }
    (last.said, last.lower, last.higher) = (level, 0, 0);
    Some(line("load", machine, "", level.word(), "", &why))
}

/// `machine` did not answer: whether it stayed as it was is not known, so the waits start again.
pub fn load_unknown(levels: &mut [Level], machine: &str) {
    levels.iter_mut().filter(|l| l.machine == machine).for_each(|l| (l.lower, l.higher) = (0, 0));
}

/// The levels in `path`, one `<level> <lower>/<higher>/<rising>/<tmux>/<inside>/<down>/<over>/<disk> <machine>` a line; an older pud's file is
/// without the slashes. A missing file has none, and a bad line is skipped.
pub fn load_levels(path: &Path) -> Vec<Level> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let read = |l: &str| {
        let mut w = l.splitn(3, ' ');
        let (level, lower, m) = (w.next()?, w.next()?, w.next()?);
        let said = [State::Ok, State::Warn, State::Critical].into_iter().find(|s| s.word() == level)?;
        let disk = lower.split('/').nth(7) == Some("1");
        let over = lower.split('/').nth(6).unwrap_or("").split(',').filter(|i| !i.is_empty()).map(String::from).collect();
        let mut n = lower.split('/').take(6).map(|n| n.parse::<u64>().ok());
        let mut next = || n.next().unwrap_or(Some(0));
        let (lower, higher, rising) = (next()?, next()?, next()?);
        let (tmux, inside, down) = (next()? as u32, next()? as u32, next()?.min(3) as u8);
        Some(Level { machine: m.to_string(), said, lower, higher, rising, tmux, inside, down, over, disk })
    };
    text.lines().filter_map(read).collect()
}

pub fn levels_text(levels: &[Level]) -> String {
    levels.iter().map(|l| format!("{} {}/{}/{}/{}/{}/{}/{}/{} {}\n", l.said.word(), l.lower, l.higher, l.rising, l.tmux, l.inside, l.down, l.over.join(","), u8::from(l.disk), l.machine)).collect()
}

pub fn save_levels(path: &Path, levels: &[Level]) -> Result<(), String> {
    std::fs::write(path, levels_text(levels)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Saves the levels of the machines `mine` looked at, and leaves those of others as another watch wrote them.
pub fn merge_levels(path: &Path, levels: &[Level], mine: &[&str]) -> Result<(), String> {
    let mut all = load_levels(path);
    all.retain(|l| !mine.contains(&l.machine.as_str()));
    all.extend(levels.iter().filter(|l| mine.contains(&l.machine.as_str())).cloned());
    save_levels(path, &all)
}

/// After a push failed: put back that session's record from the last round (or drop it), so the
/// next round sees the same change and tries again.
pub fn revert(next: &mut Vec<Record>, prev: &[Record], p: &Push) {
    let key = |r: &Record| r.machine == p.machine && r.session_id == p.session_id;
    next.retain(|r| !key(r));
    next.extend(prev.iter().filter(|r| key(r)).cloned());
}

/// Title `machine: name`; body a few words from the session file, never transcript text:
/// `waiting for you in pud, task 17, tmux pud-pud-1`.
pub fn message(kind: Kind, e: &Entry, now: u64) -> Push {
    let s = &e.session;
    let short: String = s.session_id.chars().take(8).collect();
    let name = [s.name.as_str(), s.repo(), short.as_str()].into_iter().find(|n| !n.is_empty()).unwrap_or("-");
    let what = match kind {
        Kind::Waiting => "waiting for you".to_string(),
        Kind::Reminder => format!("still waiting, {}", session::age(now.saturating_sub(s.status_updated_at))),
        Kind::Done => "done".to_string(),
        Kind::TurnDone => "turn done, a background shell runs".to_string(),
    };
    let mut body = what;
    if !s.repo().is_empty() {
        body += &format!(" in {}", s.repo());
    }
    if let Some(t) = &e.task {
        body += &format!(", task {t}");
    }
    if let Some(t) = s.tmux.split(':').next().filter(|t| !t.is_empty()) {
        body += &format!(", tmux {t}");
    }
    let clean = |t: String| t.chars().filter(|c| !c.is_control()).collect::<String>();
    let line = line(kind.word(), &e.machine, &s.session_id, s.word(), &s.cwd, &s.name);
    let at = if kind == Kind::Reminder { now } else { s.status_updated_at };
    Push { at, kind, machine: e.machine.clone(), session_id: s.session_id.clone(), title: clean(format!("{}: {name}", e.machine)), body: clean(body), line }
}

// ---- the record, one tab-separated line per session ----

/// `$XDG_STATE_HOME/pud/watch`, beside the seen marks.
pub fn state_path() -> PathBuf {
    session::seen_path().with_file_name("watch")
}

/// The record of a watcher that only prints: apart, so it and the one that pushes each see
/// every event when both run.
pub fn stdout_state_path() -> PathBuf {
    session::seen_path().with_file_name("watch-stdout")
}

/// A missing or unreadable file is an empty record; a bad line is skipped. A line from before
/// the directory and name were kept has six fields, and one from before reports eight; what is missing
/// reads as empty.
pub fn load(path: &Path) -> Vec<Record> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let (&[machine, id, status, at, kind, pushed_at], rest) = f.split_first_chunk::<6>()?;
            let (cwd, name, reported) = match rest {
                [] => ("", "", 0),
                [cwd, name] => (*cwd, *name, 0),
                [cwd, name, reported] => (*cwd, *name, reported.parse().ok()?),
                _ => return None,
            };
            let pushed = match Kind::from_word(kind) {
                Some(k) => Some((k, pushed_at.parse().ok()?)),
                None => None,
            };
            Some(Record {
                machine: machine.into(),
                session_id: id.into(),
                status: status.into(),
                status_updated_at: at.parse().ok()?,
                pushed,
                cwd: cwd.into(),
                name: name.into(),
                reported,
            })
        })
        .collect()
}

/// The record as `load` reads it.
pub fn text(records: &[Record]) -> String {
    let field = |s: &str| s.replace(['\t', '\n'], " ");
    records
        .iter()
        .map(|r| {
            let (kind, at) = r.pushed.map_or(("-", 0), |(k, at)| (k.word(), at));
            format!(
                "{}\t{}\t{}\t{}\t{kind}\t{at}\t{}\t{}\t{}\n",
                field(&r.machine),
                field(&r.session_id),
                field(&r.status),
                r.status_updated_at,
                field(&r.cwd),
                field(&r.name),
                r.reported
            )
        })
        .collect()
}

pub fn save(path: &Path, records: &[Record]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    std::fs::write(path, text(records)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

// ---- ntfy ----

/// Where pushes go: the server, the topic, and the WireGuard address to try first.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub base: String,
    pub topic: String,
    /// (`host:port` of the URL, WireGuard address), for curl's `resolve`.
    pub wg: Option<(String, String)>,
}

/// From `--ntfy`/`--topic`, else the `[ntfy]` table. With a topic given, the URL is the server;
/// without one, the URL's last path segment is the topic. A `--ntfy` URL ignores the table's
/// `url` and `topic`, but `wg_ip` still applies.
pub fn target(flag_url: Option<&str>, flag_topic: Option<&str>, cfg: Option<&Ntfy>) -> Result<Target, String> {
    let (url, topic) = match flag_url {
        Some(u) => (u.to_string(), flag_topic.map(String::from)),
        None => match cfg.and_then(|c| c.url.clone()) {
            Some(u) => (u, flag_topic.map(String::from).or_else(|| cfg.and_then(|c| c.topic.clone()))),
            None => return Err("watch needs a server: --ntfy <url>, or url in the [ntfy] table of machines.toml; or --stdout to print the events".into()),
        },
    };
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("ntfy url {url} must start with https:// or http://"))?;
    let url = url.trim_end_matches('/');
    let (base, topic) = match topic {
        Some(t) => (url.to_string(), t),
        None => match url.rsplit_once('/') {
            Some((b, t)) if rest.trim_end_matches('/').contains('/') => (b.to_string(), t.to_string()),
            _ => return Err("ntfy needs a topic: --topic <t>, topic in [ntfy], or a URL ending /<topic>".into()),
        },
    };
    if topic.is_empty() || !topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("ntfy topic {topic:?} takes letters, digits, _ and - only"));
    }
    let wg = match cfg.and_then(|c| c.wg_ip.clone()).filter(|ip| !ip.is_empty()) {
        None => None,
        Some(ip) => {
            let authority = rest.split('/').next().unwrap_or("");
            let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
            let has_port = authority.rsplit_once(':').is_some_and(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty());
            let port = if url.starts_with("https://") { 443 } else { 80 };
            Some((if has_port { authority.to_string() } else { format!("{authority}:{port}") }, ip))
        }
    };
    Ok(Target { base: base.trim_end_matches('/').to_string(), topic, wg })
}

/// `$PUD_NTFY_TOKEN`, else the token file (`token_file`, default `~/.config/ntfy/pud-token`),
/// which must be mode 0600 or tighter.
pub fn token(cfg: Option<&Ntfy>) -> Result<String, String> {
    if let Some(t) = std::env::var(TOKEN_ENV).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
        return check_token(t);
    }
    let path = match cfg.and_then(|c| c.token_file.clone()) {
        Some(p) => match p.strip_prefix("~/") {
            Some(rest) => crate::config::home().join(rest),
            None => PathBuf::from(p),
        },
        None => crate::config::home().join(".config/ntfy/pud-token"),
    };
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(&path)
        .map_err(|e| format!("no ntfy token: {}: {e}; put it there (chmod 600) or set {TOKEN_ENV}", path.display()))?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} is readable by others; chmod 600 {}", path.display(), path.display()));
    }
    let t = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    check_token(t.trim().to_string())
}

fn check_token(t: String) -> Result<String, String> {
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_graphic()) {
        return Err("the ntfy token is empty or has spaces or control characters".into());
    }
    Ok(t)
}

/// ntfy's JSON publish body, posted to the server's root.
pub fn payload(t: &Target, p: &Push) -> String {
    let (tag, priority) = match p.kind {
        Kind::Waiting => ("question", 4),
        Kind::Reminder => ("hourglass", 4),
        Kind::Done | Kind::TurnDone => ("white_check_mark", 3),
    };
    format!(
        "{{\"topic\":{},\"title\":{},\"message\":{},\"tags\":[\"{tag}\"],\"priority\":{priority}}}",
        session::json_str(&t.topic),
        session::json_str(&p.title),
        session::json_str(&p.body)
    )
}

/// Whether the server answers, by its health page. No token is sent, and nothing is posted.
pub fn reachable(t: &Target) -> Result<(), String> {
    let url = format!("url = \"{}/v1/health\"\n", t.base.replace('\\', "\\\\").replace('"', "\\\""));
    if let Some((hostport, ip)) = &t.wg
        && curl(&format!("{url}resolve = \"{hostport}:{ip}\"\nconnect-timeout = 2\n")).is_ok()
    {
        return Ok(());
    }
    curl(&url)
}

/// The curl config fed on stdin: URL, headers, body, and with `via_wg` the WireGuard address.
pub fn curl_config(t: &Target, token: &str, body: &str, via_wg: bool) -> String {
    let q = |s: &str| {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out += "\\\"",
                '\\' => out += "\\\\",
                '\n' => out += "\\n",
                '\r' => out += "\\r",
                '\t' => out += "\\t",
                c => out.push(c),
            }
        }
        out + "\""
    };
    let mut c = format!(
        "url = {}\nheader = {}\nheader = \"Content-Type: application/json\"\ndata-binary = {}\n",
        q(&format!("{}/", t.base)),
        q(&format!("Authorization: Bearer {token}")),
        q(body)
    );
    if let (true, Some((hostport, ip))) = (via_wg, &t.wg) {
        c += &format!("resolve = {}\nconnect-timeout = 2\n", q(&format!("{hostport}:{ip}")));
    }
    c
}

/// Posts one push: through the WireGuard address first when one is set, then by the URL's name.
pub fn post(t: &Target, token: &str, p: &Push) -> Result<(), String> {
    let body = payload(t, p);
    if t.wg.is_some() && curl(&curl_config(t, token, &body, true)).is_ok() {
        return Ok(());
    }
    curl(&curl_config(t, token, &body, false))
}

fn curl(config: &str) -> Result<(), String> {
    // -q first: no ~/.curlrc. Everything else, the token included, is on stdin.
    let mut child = Command::new("curl")
        .args(["-q", "-sS", "-f", "-m", "10", "-o", "/dev/null", "-K", "-"])
        .env_remove(TOKEN_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run curl: {e}; install curl"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes()).map_err(|e| format!("curl: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().next().unwrap_or("curl failed").trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    /// Two `pud ls --json` snapshots, a minute apart: `a` goes busy to waiting, `b` busy to idle,
    /// `c` stays busy, `d` is new and waiting, `e` is new and idle, `f` turns idle to idle again.
    const BEFORE: &str = r#"[
        {"machine":"laptop","pid":1,"sessionId":"aaaaaaaa-1","cwd":"/h/r/pud","name":"fix ls","status":"busy","statusUpdatedAt":1000,"attention":"busy","tmux":"pud-pud-1:@1.%1","task":"17"},
        {"machine":"server","pid":2,"sessionId":"bbbbbbbb-2","cwd":"/h/r/web","name":"","status":"busy","statusUpdatedAt":1000,"attention":"busy","tmux":"","task":null},
        {"machine":"server","pid":3,"sessionId":"cccccccc-3","cwd":"/h/r/x","name":"c","status":"busy","statusUpdatedAt":1000,"attention":"busy","tmux":"","task":null},
        {"machine":"laptop","pid":6,"sessionId":"ffffffff-6","cwd":"/h/r/f","name":"f","status":"idle","statusUpdatedAt":1000,"attention":"done","tmux":"","task":null}
    ]"#;
    const AFTER: &str = r#"[
        {"machine":"laptop","pid":1,"sessionId":"aaaaaaaa-1","cwd":"/h/r/pud","name":"fix ls","status":"waiting","statusUpdatedAt":50000,"attention":"waiting","tmux":"pud-pud-1:@1.%1","task":"17"},
        {"machine":"server","pid":2,"sessionId":"bbbbbbbb-2","cwd":"/h/r/web","name":"","status":"idle","statusUpdatedAt":50000,"attention":"done","tmux":"","task":null},
        {"machine":"server","pid":3,"sessionId":"cccccccc-3","cwd":"/h/r/x","name":"c","status":"busy","statusUpdatedAt":1000,"attention":"busy","tmux":"","task":null},
        {"machine":"laptop","pid":4,"sessionId":"dddddddd-4","cwd":"/h/r/d","name":"d","status":"waiting","statusUpdatedAt":40000,"attention":"waiting","tmux":"","task":null},
        {"machine":"laptop","pid":5,"sessionId":"eeeeeeee-5","cwd":"/h/r/e","name":"e","status":"idle","statusUpdatedAt":40000,"attention":"done","tmux":"","task":null},
        {"machine":"laptop","pid":6,"sessionId":"ffffffff-6","cwd":"/h/r/f","name":"f","status":"idle","statusUpdatedAt":45000,"attention":"done","tmux":"","task":null}
    ]"#;

    fn both() -> Vec<String> {
        vec!["laptop".into(), "server".into()]
    }

    fn after_first() -> Vec<Record> {
        step(&[], &parse_ls(BEFORE).unwrap(), &both(), &[], 2000).1
    }

    #[test]
    fn a_session_over_its_limit_is_said_once() {
        let cfg = crate::config::parse("[[machine]]\nname = \"m\"\nagents = 1\n").unwrap();
        let look = |n: usize| {
            let mut p = crate::probe::parse("os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=100\nsessions=0\npud_sessions=0\nclaude=1\nmem_avail_kb=90\n").unwrap();
            p.list = vec![Session { session_id: "s-1".into(), name: "tidy".into(), ..Default::default() }];
            p.subs = vec![("s-1".to_string(), Default::default()); n];
            p
        };
        let mut l = vec![];
        let mut count = |n| {
            let out = over_lines(&mut l, &cfg.machines[0], &look(n), &[]);
            let dir = Scratch::new("levels-over");
            let f = dir.join("levels");
            save_levels(&f, &l).unwrap();
            assert_eq!(load_levels(&f), l);
            out
        };
        assert!(count(1).is_empty());
        assert!(count(3)[0].ends_with("tidy: 3 subagents, limit 1"));
        assert_eq!([count(2).len(), count(1).len(), count(2).len()], [0, 0, 1], "again after it was not");
    }

    #[test]
    fn a_low_disk_is_said_once() {
        let cfg = crate::config::parse("[[machine]]\nname = \"m\"\nmin_free_gb = 10\n").unwrap();
        let mut l = vec![];
        let mut look = |gb: u64| {
            let p = crate::probe::parse(&format!("os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=100\nsessions=0\npud_sessions=0\nclaude=1\nmem_avail_kb=90\ndisk_free_kb={}\n", gb << 20)).unwrap();
            let out = disk_line(&mut l, &cfg.machines[0], &p);
            let dir = Scratch::new("levels-disk");
            save_levels(&dir.join("levels"), &l).unwrap();
            assert_eq!(load_levels(&dir.join("levels")), l);
            out
        };
        assert_eq!(look(30), None);
        assert_eq!(look(9).unwrap(), "machine\tm\t-\tdisk-low\t-\tlow disk: 9 GB free, under 10 GB");
        assert_eq!([look(8), look(11), look(9)], [None, None, None], "at the line");
        assert_eq!(look(12), None);
        assert!(look(9).is_some());
    }

    #[test]
    fn a_lost_tmux_server_or_machine_is_said_once() {
        let look = |pid: &str, tmux: &[&str]| {
            let mut p = crate::probe::parse(&format!("os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=100\nsessions=0\npud_sessions=0\nclaude=1\nmem_avail_kb=90\n{pid}")).unwrap();
            p.list = tmux.iter().map(|t| Session { tmux: t.to_string(), ..Default::default() }).collect();
            p
        };
        let mut l = vec![];
        let words = |v: Vec<String>| v.iter().map(|l| l.split('\t').skip(3).collect::<Vec<_>>().join("|")).collect::<Vec<_>>();
        assert_eq!(down_line(&mut l, "m", "unreachable"), None, "it never answered");
        let up = |l: &mut Vec<Level>, p: &Probe, runs: bool| words(up_lines(l, "m", p, |_| runs));
        assert!(up(&mut l, &look("tmuxpid=70\n", &["a:@1.%1", "b:@2.%2", ""]), false).is_empty());
        assert!(up(&mut l, &look("tmuxpid=90\n", &[]), true).is_empty(), "pud asked another server");
        assert_eq!(up(&mut l, &look("tmuxpid=0\n", &[]), false), ["tmux-gone|-|its tmux server ended with 2 sessions in it"]);
        assert!(up(&mut l, &look("tmuxpid=0\n", &[]), false).is_empty(), "said once");
        assert!(up(&mut l, &look("tmuxpid=80\n", &["a:@1.%1"]), false).is_empty(), "a new one");
        assert!(up(&mut l, &look("", &[]), false).is_empty(), "no tmux on PATH says nothing");
        assert_eq!(up(&mut l, &look("tmuxpid=81\n", &[]), false), ["tmux-gone|-|its tmux server ended with 1 session in it; another one runs now"]);
        assert!(up(&mut l, &look("tmuxpid=0\n", &[]), false).is_empty(), "it was empty");
        assert!(up(&mut l, &look("tmuxpid=82\n", &["a:@1.%1"]), false).is_empty());
        assert!(up(&mut l, &look("tmuxpid=0\n", &[]), false).is_empty(), "its last session ended, and it with it");
        let down = |l: &mut Vec<Level>, why: &str| words(down_line(l, "m", why).into_iter().collect());
        assert!(down(&mut l, "connection full: x").is_empty() && down(&mut l, "connection full: x").is_empty(), "it is up");
        assert!(down(&mut l, "not reachable from inside this sandbox (x)").is_empty() && down(&mut l, "unreachable").is_empty(), "once can be a hiccup");
        assert_eq!(down(&mut l, "unreachable"), ["down|-|unreachable"]);
        assert!(down(&mut l, "unreachable").is_empty());
        assert!(up(&mut l, &look("tmuxpid=0\n", &[]), false).is_empty() && down(&mut l, "unreachable").is_empty(), "back and forth");
        assert!(up(&mut l, &look("tmuxpid=0\n", &[]), false).is_empty());
        assert_eq!(up(&mut l, &look("tmuxpid=0\n", &[]), false), ["up|-|answers again"]);
        assert_eq!(down(&mut l, "needs a login: run pud login m"), ["down|-|needs a login: run pud login m"], "at once");
        let dir = Scratch::new("levels-old");
        let old = dir.join("levels");
        std::fs::write(&old, "warn 5/6/7 m\n").unwrap();
        assert_eq!(load_levels(&old)[0].down, 0);
    }

    #[test]
    fn a_spike_is_no_warning_and_a_rise_is_one_before_it_is_critical() {
        let base = "os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=100\nsessions=0\npud_sessions=0\nclaude=1\n";
        let used = |pct: u64| crate::probe::parse(&format!("{base}mem_avail_kb={}\n", 100 - pct)).unwrap();
        let mut levels = vec![];
        let still = Trend::default();
        let up = Trend { mem: Some((60.0, 77.0)), load: None };
        let mut look = |pct, trend: &Trend, s: u64| {
            let l = load_line(&mut levels, "m", &used(pct), trend, 1_000_000 + s * 1000);
            // Every look goes through the file.
            let dir = Scratch::new("levels");
            let f = dir.join("levels");
            save_levels(&f, &levels).unwrap();
            assert_eq!(load_levels(&f), levels);
            l.map(|l| l.split('\t').nth(3).unwrap().to_string())
        };
        assert_eq!([look(85, &still, 0), look(50, &still, 30), look(85, &still, 60)], [None, None, None], "two spikes");
        assert_eq!(look(85, &still, 90).as_deref(), Some("warn"));
        assert_eq!(look(95, &still, 95).as_deref(), Some("critical"), "at once");
        assert_eq!([look(60, &still, 100), look(60, &still, 690)], [None, None]);
        assert_eq!(look(60, &still, 701).as_deref(), Some("ok"));
        assert_eq!(look(77, &up, 800).as_deref(), Some("rising"));
        assert_eq!([look(78, &up, 830), look(78, &still, 860), look(78, &up, 890)], [None, None, None], "said once");
        assert_eq!(look(93, &up, 920).as_deref(), Some("critical"));
        assert_eq!([look(79, &up, 950), look(93, &up, 980), look(12, &up, 1010)], [None, None, None]);
        assert_eq!(look(12, &still, 1700).as_deref(), Some("ok"));
        assert_eq!(look(78, &up, 1730).as_deref(), Some("rising"), "again after a calm");
    }

    #[test]
    fn reads_ls_json_rows() {
        let rows = parse_ls(AFTER).unwrap();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].machine, "laptop");
        assert_eq!(rows[0].task.as_deref(), Some("17"));
        assert_eq!(rows[1].task, None);
        assert_eq!((rows[0].session.status.as_str(), rows[0].session.status_updated_at), ("waiting", 50000));
        assert!(parse_ls("{}").is_err());
        assert!(parse_ls(r#"[{"pid":1}]"#).is_err());
    }

    #[test]
    fn pushes_new_waits_and_finished_turns_only() {
        let (pushes, _) = step(&after_first(), &parse_ls(AFTER).unwrap(), &both(), &[], 60_000);
        let got: Vec<(&str, &str)> = pushes.iter().map(|p| (p.session_id.as_str(), p.kind.word())).collect();
        assert_eq!(got, [("aaaaaaaa-1", "waiting"), ("bbbbbbbb-2", "done"), ("dddddddd-4", "waiting"), ("ffffffff-6", "done")]);
    }

    #[test]
    fn the_first_round_pushes_what_already_waits() {
        let (pushes, records) = step(&[], &parse_ls(AFTER).unwrap(), &both(), &[], 60_000);
        let got: Vec<&str> = pushes.iter().map(|p| p.session_id.as_str()).collect();
        assert_eq!(got, ["aaaaaaaa-1", "dddddddd-4"]);
        assert_eq!(records.len(), 6);
    }

    #[test]
    fn a_restart_does_not_repeat_and_reminds_after_30_minutes() {
        let dir = Scratch::new("watch");
        let path = dir.join("pud/watch");
        let after = parse_ls(AFTER).unwrap();
        let (_, records) = step(&after_first(), &after, &both(), &[], 60_000);
        save(&path, &records).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded, records);
        let (pushes, records) = step(&loaded, &after, &both(), &[], 60_000 + REMIND_MS - 1);
        assert!(pushes.is_empty(), "{pushes:?}");
        let (pushes, records) = step(&records, &after, &both(), &[], 60_000 + REMIND_MS);
        let got: Vec<(&str, &str)> = pushes.iter().map(|p| (p.session_id.as_str(), p.kind.word())).collect();
        assert_eq!(got, [("aaaaaaaa-1", "still-waiting"), ("dddddddd-4", "still-waiting")]);
        assert!(pushes[0].body.starts_with("still waiting, 30m"), "{}", pushes[0].body);
        let (pushes, _) = step(&records, &after, &both(), &[], 60_000 + REMIND_MS + 1000);
        assert!(pushes.is_empty(), "{pushes:?}");
    }

    #[test]
    fn a_silent_machine_keeps_its_record() {
        let first = after_first();
        let laptop_only: Vec<Entry> = parse_ls(AFTER).unwrap().into_iter().filter(|e| e.machine == "laptop").collect();
        let (pushes, records) = step(&first, &laptop_only, &["laptop".into()], &[], 60_000);
        assert!(pushes.iter().all(|p| p.machine == "laptop"));
        let server: Vec<&Record> = records.iter().filter(|r| r.machine == "server").collect();
        assert_eq!(server.len(), 2);
        assert!(server.iter().all(|r| r.status == "busy"));
        // Back, it is news once.
        let (pushes, _) = step(&records, &parse_ls(AFTER).unwrap(), &both(), &[], 61_000);
        let got: Vec<&str> = pushes.iter().map(|p| p.session_id.as_str()).collect();
        assert_eq!(got, ["bbbbbbbb-2"]);
    }

    #[test]
    fn a_seen_turn_is_not_pushed_and_a_failed_push_is_retried() {
        let seen = vec![("bbbbbbbb-2".to_string(), 50000)];
        let first = after_first();
        let after = parse_ls(AFTER).unwrap();
        let (pushes, mut records) = step(&first, &after, &both(), &seen, 60_000);
        assert!(!pushes.iter().any(|p| p.session_id == "bbbbbbbb-2"));
        let failed = pushes.iter().find(|p| p.session_id == "aaaaaaaa-1").unwrap();
        revert(&mut records, &first, failed);
        let (pushes, _) = step(&records, &after, &both(), &seen, 61_000);
        let got: Vec<&str> = pushes.iter().map(|p| p.session_id.as_str()).collect();
        assert_eq!(got, ["aaaaaaaa-1"]);
    }

    #[test]
    fn messages_name_the_machine_and_session_in_a_few_words() {
        let (pushes, _) = step(&after_first(), &parse_ls(AFTER).unwrap(), &both(), &[], 60_000);
        assert_eq!(pushes[0].title, "laptop: fix ls");
        assert_eq!(pushes[0].body, "waiting for you in pud, task 17, tmux pud-pud-1");
        // Unnamed: the directory names it.
        assert_eq!(pushes[1].title, "server: web");
        assert_eq!(pushes[1].body, "done in web");
    }

    #[test]
    fn stdout_lines_carry_machine_id_state_directory_and_name() {
        let first = after_first();
        let after = parse_ls(AFTER).unwrap();
        let (pushes, records) = step(&first, &after, &both(), &[], 60_000);
        assert_eq!(pushes[0].line, "waiting\tlaptop\taaaaaaaa-1\twaiting\t/h/r/pud\tfix ls");
        // Unnamed: a dash holds the field's place.
        assert_eq!(pushes[1].line, "done\tserver\tbbbbbbbb-2\tidle\t/h/r/web\t-");
        assert_eq!(line("started", "m", "id", "busy", "/a\tb", "x\ny"), "started\tm\tid\tbusy\t/a b\tx y");
        let (started, ended) = lifecycle(&first, &after, &both());
        let got: Vec<&str> = started.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(got, ["started\tlaptop\tdddddddd-4\twaiting\t/h/r/d\td", "started\tlaptop\teeeeeeee-5\tidle\t/h/r/e\te"]);
        assert!(ended.is_empty(), "{ended:?}");
        // c is gone, and the server answered: it ended, with the name and directory last seen.
        let without_c: Vec<Entry> = after.iter().filter(|e| e.session.session_id != "cccccccc-3").cloned().collect();
        let (started, ended) = lifecycle(&records, &without_c, &both());
        assert!(started.is_empty(), "{started:?}");
        let got: Vec<&str> = ended.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(got, ["ended\tserver\tcccccccc-3\tgone\t/h/r/x\tc"]);
        assert!(!step(&records, &without_c, &both(), &[], 61_000).1.iter().any(|r| r.session_id == "cccccccc-3"));
        // A silent machine's sessions have not ended.
        let (_, ended) = lifecycle(&records, &without_c, &["laptop".into()]);
        assert!(ended.is_empty(), "{ended:?}");
    }

    #[test]
    fn a_record_from_before_the_directory_was_kept_still_reads() {
        let dir = Scratch::new("watch-old");
        let path = dir.join("watch");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "laptop\taaaaaaaa-1\twaiting\t50000\twaiting\t60000\nbad\tline\n").unwrap();
        let old = load(&path);
        assert_eq!(old.len(), 1);
        assert_eq!((old[0].pushed, old[0].cwd.as_str()), (Some((Kind::Waiting, 60_000)), ""));
        let (pushes, _) = step(&old, &parse_ls(AFTER).unwrap()[..1], &both(), &[], 61_000);
        assert!(pushes.is_empty(), "{pushes:?}");
    }

    #[test]
    fn a_turn_that_ends_with_a_shell_running_is_told_apart_from_done() {
        let at = |status: &str, at: u64, why: &str| {
            let mut e = parse_ls(BEFORE).unwrap().remove(0);
            (e.session.status, e.session.status_updated_at, e.session.why) = (status.into(), at, why.into());
            vec![e]
        };
        let on = ["laptop".to_string()];
        let kinds = |prev: &[Record], cur: &[Entry]| {
            let (p, r) = step(prev, cur, &on, &[], 9000);
            (p.iter().map(|p| p.kind.word()).collect::<Vec<_>>(), r)
        };
        let (_, busy) = kinds(&[], &at("busy", 1000, ""));
        // What Claude Code writes now, and idle with a shell under it, as before.
        for (status, why) in [("shell", ""), ("idle", "background shell: x")] {
            let (k, r) = kinds(&busy, &at(status, 2000, why));
            assert_eq!(k, ["turn-done"], "{status}");
            assert!(step(&busy, &at(status, 2000, why), &on, &[], 9000).0[0].line.starts_with("turn-done\tlaptop\taaaaaaaa-1\tshell\t"));
            assert!(kinds(&r, &at(status, 2000, why)).0.is_empty());
            // The shell ends, with a new time or the old one.
            assert_eq!(kinds(&r, &at("idle", 2000, "")).0, ["done"]);
            assert_eq!(kinds(&r, &at("idle", 3000, "")).0, ["done"]);
            assert_eq!(kinds(&r, &at(status, 4000, why)).0, ["turn-done"]);
        }
        let (_, idle) = kinds(&busy, &at("idle", 2000, ""));
        // A shell seen late under a turn that was done already, and gone again: nothing new.
        let (k, r) = kinds(&idle, &at("idle", 2000, "background shell: x"));
        assert!(k.is_empty() && kinds(&r, &at("idle", 2000, "")).0.is_empty());
        assert!(!Kind::TurnDone.posts() && Kind::Done.posts());
    }

    #[test]
    fn a_report_is_told_once_and_again_when_it_changes() {
        let on = both();
        let mut cur = parse_ls(BEFORE).unwrap();
        let none = step(&[], &cur, &on, &[], 1).1;
        let say = |at: u64, text: &str| Some(crate::report::Report { state: "blocked".into(), at, text: text.into() });
        cur[0].session.report = say(5000, "needs a key");
        let told = reports(&none, &cur, &on);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].line, "report\tlaptop\taaaaaaaa-1\tblocked\t/h/r/pud\tfix ls\tneeds a key");
        assert!(reports(&none, &cur, &["server".into()]).is_empty());
        let next = step(&none, &cur, &on, &[], 1).1;
        assert!(reports(&next, &cur, &on).is_empty());
        cur[0].session.report = say(6000, "still");
        assert_eq!(reports(&next, &cur, &on).len(), 1);
        // A clock that was ahead, or a time that somebody made up, silences nothing after it.
        cur[0].session.report = say(u64::MAX, "odd");
        let odd = step(&next, &cur, &on, &[], 1).1;
        cur[0].session.report = say(7000, "real");
        assert_eq!(reports(&odd, &cur, &on).len(), 1);
        // A probe that missed the file does not make the same report news again.
        cur[0].session.report = None;
        assert_eq!(step(&next, &cur, &on, &[], 1).1[0].reported, 5000);
    }

    fn ntfy(url: &str, topic: Option<&str>, wg: Option<&str>) -> Ntfy {
        Ntfy { url: Some(url.into()), topic: topic.map(String::from), token_file: None, wg_ip: wg.map(String::from) }
    }

    #[test]
    fn target_comes_from_flags_or_the_table() {
        let t = target(Some("https://n.example/agents"), None, None).unwrap();
        assert_eq!((t.base.as_str(), t.topic.as_str(), t.wg), ("https://n.example", "agents", None));
        let t = target(Some("https://n.example/ntfy/"), Some("x"), None).unwrap();
        assert_eq!((t.base.as_str(), t.topic.as_str()), ("https://n.example/ntfy", "x"));
        let cfg = ntfy("https://n.example", Some("agents"), Some("192.0.2.1"));
        let t = target(None, None, Some(&cfg)).unwrap();
        assert_eq!((t.base.as_str(), t.topic.as_str()), ("https://n.example", "agents"));
        assert_eq!(t.wg, Some(("n.example:443".into(), "192.0.2.1".into())));
        let t = target(None, None, Some(&ntfy("http://n.example:8080/t", None, Some("192.0.2.1")))).unwrap();
        assert_eq!(t.wg, Some(("n.example:8080".into(), "192.0.2.1".into())));
        assert!(target(None, None, None).unwrap_err().contains("--ntfy <url>"));
        assert!(target(Some("n.example/agents"), None, None).unwrap_err().contains("https://"));
        assert!(target(Some("https://n.example"), None, None).unwrap_err().contains("topic"));
        assert!(target(Some("https://n.example/a b"), None, None).unwrap_err().contains("letters"));
    }

    #[test]
    fn the_curl_config_carries_token_and_body_quoted() {
        let t = target(None, None, Some(&ntfy("https://n.example", Some("agents"), Some("192.0.2.1")))).unwrap();
        let p = Push { at: 0, kind: Kind::Waiting, machine: "m".into(), session_id: "s".into(), title: "m: say \"hi\"".into(), body: "waiting for you".into(), line: String::new() };
        let body = payload(&t, &p);
        assert_eq!(body, r#"{"topic":"agents","title":"m: say \"hi\"","message":"waiting for you","tags":["question"],"priority":4}"#);
        let c = curl_config(&t, "tk_secret", &body, true);
        assert!(c.contains("url = \"https://n.example/\"\n"), "{c}");
        assert!(c.contains("header = \"Authorization: Bearer tk_secret\"\n"), "{c}");
        assert!(c.contains(r#"data-binary = "{\"topic\":\"agents\",\"title\":\"m: say \\\"hi\\\"\""#), "{c}");
        assert!(c.contains("resolve = \"n.example:443:192.0.2.1\"\nconnect-timeout = 2\n"), "{c}");
        assert!(!curl_config(&t, "tk_secret", &body, false).contains("resolve"));
    }
}
