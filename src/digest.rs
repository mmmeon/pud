//! `pud digest`: one page of what happened, by repo and machine, from the event log and what the last look kept. It
//! looks at no machine itself, so it needs no ssh and shows the same to everybody; it says how old that look is.
//!
//! What sessions wrote in their reports is shown as what it is: their words, cleaned and cut.

use crate::cost;
use crate::events::{self, Event};
use crate::report;
use crate::runs::{self, Entry, Going};
use crate::session::age;
use crate::snap;
use crate::stall::{self, Quiet};
use crate::sweep;
use crate::watch::Record;
use std::collections::BTreeMap;
use std::path::Path;

/// The most lines of one kind; what is left out is counted.
const LINES: usize = 12;
/// The most characters of what a session wrote.
const TEXT: usize = 120;
/// Seconds after which what the last look kept says nothing of now.
const OLD_S: u64 = 300;

/// What it is made from. Times are ms.
pub struct Look<'a> {
    pub from: u64,
    pub now: u64,
    pub events: &'a [Event],
    pub record: &'a [Record],
    pub quiet: &'a [Quiet],
    pub going: &'a [Going],
    /// The runs that `Going::slow` compares with.
    pub past: &'a [Entry],
    /// The machine this is, for the repos that are here.
    pub here: &'a str,
}

/// A log line in its fields.
struct Ev<'a> {
    at: u64,
    kind: &'a str,
    machine: &'a str,
    id: &'a str,
    state: &'a str,
    cwd: &'a str,
    name: &'a str,
    text: &'a str,
}

fn read(e: &Event) -> Option<Ev<'_>> {
    let mut f = e.line.splitn(7, '\t');
    Some(Ev { at: e.at, kind: f.next()?, machine: f.next()?, id: f.next()?, state: f.next()?, cwd: f.next()?, name: f.next()?, text: f.next().unwrap_or("") })
}

/// `12-24 04:40`.
fn when(ms: u64) -> String {
    events::utc(ms)[5..16].replace('T', " ")
}

/// Cleaned as a report is, and cut.
fn cut(s: &str) -> String {
    let s = report::clean(s);
    if s.chars().count() <= TEXT { s } else { s.chars().take(TEXT - 1).collect::<String>() + "…" }
}

fn who(name: &str, id: &str) -> String {
    if name.is_empty() || name == "-" { id.chars().take(8).collect() } else { cut(name) }
}

/// The repo a report leaves a finding for, and the finding: its text starts with `for <repo>: `.
pub fn finding(text: &str) -> Option<(&str, &str)> {
    let (repo, what) = text.strip_prefix("for ")?.split_once(": ")?;
    (!repo.is_empty() && !repo.contains(char::is_whitespace) && !what.trim().is_empty()).then_some((repo, what))
}

fn times(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Adds `lines` under `title`, at most `LINES` of them, and nothing when there are none.
fn section(out: &mut Vec<String>, title: &str, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    out.push(title.to_string());
    let more = lines.len().saturating_sub(LINES);
    out.extend(lines.into_iter().take(LINES).map(|l| format!("  {l}")));
    if more > 0 {
        out.push(format!("  and {more} more"));
    }
}

pub fn page(l: &Look) -> Vec<String> {
    let all: Vec<Ev> = l.events.iter().filter_map(read).collect();
    let new: Vec<&Ev> = all.iter().filter(|e| e.at >= l.from).collect();
    let mut out = vec![];
    section(&mut out, "for the owner, now", owner(l, &all));
    let mut found: Vec<String> = vec![];
    for e in new.iter().filter(|e| e.kind == "report") {
        if let Some((repo, what)) = finding(e.text) {
            let f = format!("for {}, from {} in {} on {}: {}", cut(repo), who(e.name, e.id), repo_of(l, e.machine, e.cwd), e.machine, cut(what));
            if !found.contains(&f) {
                found.push(f);
            }
        }
    }
    section(&mut out, "findings for another repo", found);
    let mut repos: BTreeMap<String, Vec<&Ev>> = BTreeMap::new();
    let of_session = |e: &&&Ev| e.id != "-" && e.kind != "run" && e.kind != "agents";
    for e in new.iter().filter(of_session) {
        repos.entry(repo_of(l, e.machine, e.cwd)).or_default().push(e);
    }
    for (repo, evs) in &repos {
        repo_lines(&mut out, l, repo, evs);
    }
    let machine = |e: &&&Ev| ["load", "machine"].contains(&e.kind);
    let mut machines: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for e in new.iter().filter(machine) {
        let why = if ["ok", "up"].contains(&e.state) { String::new() } else { format!(" ({})", cut(e.name)) };
        machines.entry(e.machine).or_default().push(format!("{} {}{why}", when(e.at), e.state));
    }
    let shown = |(m, v): (&str, Vec<String>)| {
        // The newest, as the last state counts most.
        let skip = v.len().saturating_sub(5);
        format!("{m}: {}{}", if skip > 0 { format!("{skip} before, then ") } else { String::new() }, v[skip..].join(", "))
    };
    section(&mut out, "machines", machines.into_iter().map(shown).collect());
    let slow = new.iter().filter(|e| e.kind == "run").map(|e| format!("{} slow: {}", when(e.at), cut(e.name)));
    let ran: Vec<Entry> = l.past.iter().filter(|e| e.at.saturating_mul(1000) >= l.from).cloned().collect();
    section(&mut out, "pud runs from here", runs::summary(&ran).into_iter().chain(slow).collect());
    out
}

/// What waits for the owner as of the last look: waits, sessions that said so, stalls, and slow runs in flight.
fn owner(l: &Look, all: &[Ev]) -> Vec<String> {
    let mut rows: Vec<(u64, String)> = vec![];
    for r in l.record.iter().filter(|r| !r.session_id.is_empty()) {
        let row = |what: &str, at: u64, more: &str| (at, format!("{what} {}: {} in {} on {}{more}", age(l.now.saturating_sub(at)), who(&r.name, &r.session_id), repo_of(l, &r.machine, &r.cwd), r.machine));
        if r.status == "waiting" {
            rows.push(row("waiting", r.status_updated_at, ""));
            continue;
        }
        let mine = |e: &&Ev| e.machine == r.machine && e.id == r.session_id;
        let kept = l.quiet.iter().find(|q| q.machine == r.machine && q.session_id == r.session_id);
        // Of the last turn, or of the one it is in: what it said before that was answered, or is over.
        let said = all.iter().rev().filter(mine).find(|e| e.kind == "report" && finding(e.text).is_none()).filter(|e| kept.is_none_or(|q| e.at >= q.turn));
        if let Some(e) = said.filter(|e| ["blocked", "needs-owner"].contains(&e.state)) {
            rows.push(row(e.state, e.at, &format!(": {}", cut(e.text))));
        } else if let Some(q) = kept.filter(|q| q.since > 0) {
            let why = all.iter().rev().filter(mine).find(|e| e.kind == "stalled").map_or(String::new(), |e| format!(": {}", cut(e.text)));
            rows.push(row("stalled", q.since, &why));
        }
    }
    rows.extend(l.going.iter().filter_map(|g| Some((g.since * 1000, format!("slow: {}", g.slow(l.past)?)))));
    rows.sort();
    rows.into_iter().map(|r| r.1).collect()
}

/// Worktrees count as their repo.
fn repo_of(l: &Look, machine: &str, cwd: &str) -> String {
    cut(&if machine == l.here && Path::new(cwd).is_dir() { cost::repo_here(Path::new(cwd)) } else { cost::repo_named(cwd) })
}

fn repo_lines(out: &mut Vec<String>, l: &Look, repo: &str, evs: &[&Ev]) {
    let mut ids: Vec<(&str, &str)> = vec![];
    for e in evs {
        if !ids.contains(&(e.machine, e.id)) {
            ids.push((e.machine, e.id));
        }
    }
    let mut lines = vec![];
    let (mut turns, mut plain) = (0, 0);
    for (machine, id) in ids {
        let mine: Vec<&&Ev> = evs.iter().filter(|e| (e.machine, e.id) == (machine, id)).collect();
        let (n, story) = session_story(l, &mine);
        turns += n;
        if story.is_empty() {
            plain += 1;
            continue;
        }
        let name = mine.last().map_or("", |e| e.name);
        lines.push(format!("{} on {machine}: {}", who(name, id), story.join("; ")));
    }
    if plain > 0 && !lines.is_empty() {
        lines.push(format!("and {} with nothing else to tell", times(plain, "session", "sessions")));
    }
    let count = |k: &str| evs.iter().filter(|e| e.kind == k).count();
    let mut head: Vec<String> = vec![];
    for (n, word) in [(count("started"), "started"), (count("ended"), "ended")] {
        if n > 0 {
            head.push(format!("{n} {word}"));
        }
    }
    if turns > 0 {
        head.push(times(turns, "turn done", "turns done"));
    }
    let dir = evs.iter().rev().filter(|e| e.machine == l.here).find_map(|e| snap::find(Path::new(e.cwd)).ok());
    head.extend(dir.and_then(|c| landed(&c.common, l.from)));
    let title = if head.is_empty() { format!("{repo}:") } else { format!("{repo}: {}", head.join(", ")) };
    out.push(title);
    let more = lines.len().saturating_sub(LINES);
    out.extend(lines.into_iter().take(LINES).map(|s| format!("  {s}")));
    if more > 0 {
        out.push(format!("  and {more} more; pud ls has the live ones"));
    }
}

/// How many turns a session finished, and what else is to tell of it, oldest first.
fn session_story(l: &Look, mine: &[&&Ev]) -> (usize, Vec<String>) {
    let (mut turns, mut waits, mut ended) = (0, 0, None);
    let mut story = vec![];
    let mut last_done = None;
    let mut shell = false;
    for (i, e) in mine.iter().enumerate() {
        match (e.kind, e.state) {
            ("turn-done", _) => (turns, shell) = (turns + 1, true),
            // The shell of a turn that was counted has ended.
            ("done", _) => turns += usize::from(!std::mem::take(&mut shell)),
            ("waiting", _) => waits += 1,
            ("ended", _) => ended = Some(e.at),
            ("stalled", _) => story.push(format!("{} stalled: {}", when(e.at), cut(e.text))),
            ("report", _) if finding(e.text).is_some() => {}
            ("report", "blocked" | "needs-owner") => {
                // Until it says something else or ends. That it said so again is still the same.
                if mine[..i].iter().rev().find(|p| p.kind == "report" && finding(p.text).is_none()).is_some_and(|p| p.state == e.state) {
                    continue;
                }
                let until = mine[i + 1..].iter().find(|n| n.kind == "ended" || n.kind == "report" && n.state != e.state && finding(n.text).is_none()).map(|n| n.at);
                let long = until.map_or(format!("for {} so far", age(l.now.saturating_sub(e.at))), |u| format!("for {}", age(u.saturating_sub(e.at))));
                story.push(format!("{} {} {long}: {}", when(e.at), e.state, cut(e.text)));
            }
            ("report", "done") => last_done = Some(format!("{} finished: {}", when(e.at), cut(e.text))),
            _ => {}
        }
    }
    if waits > 0 {
        story.push(format!("asked the owner {}", times(waits, "time", "times")));
    }
    story.extend(last_done);
    if !story.is_empty() && let Some(at) = ended {
        story.push(format!("{} ended", when(at)));
    }
    (turns, story)
}

/// "main moved 3 times, last: commit: fix it", from the trunk's reflog: what landed there, by whatever way. Read as a
/// file, since git is never run on a repo that an agent may have written.
fn landed(common: &Path, from: u64) -> Option<String> {
    let names = sweep::trunk_named(common).map_or_else(|| vec!["main".to_string(), "master".into()], |t| vec![t]);
    let plain = |n: &&String| !n.split('/').any(|p| p.is_empty() || p == "..");
    let (name, log) = names.iter().filter(plain).find_map(|n| Some((n, snap::read_small(&common.join("logs/refs/heads").join(n), 16 << 20)?)))?;
    let new: Vec<&str> = log
        .lines()
        .filter_map(|l| {
            let (head, what) = l.split_once('\t')?;
            let at: u64 = head.rsplit(' ').nth(1)?.parse().ok()?;
            (at.saturating_mul(1000) >= from).then_some(what)
        })
        .collect();
    let last = new.last()?;
    Some(format!("{} moved {}, last: {}", cut(name), times(new.len(), "time", "times"), cut(last)))
}

/// Why the page may be out of date, and what to do; `None` when somebody looks.
pub fn stale(looked: Option<u64>, recorded: bool) -> Option<String> {
    let on = "docs/events-record.md in pud's repo has the unit that keeps looking";
    match looked {
        None => Some(format!("nobody ever looked, so there is no log; {on}")),
        Some(s) if s > OLD_S => Some(format!("the last look was {} ago{}; {on}", age(s * 1000), if recorded { ", though one records" } else { "" })),
        Some(_) => None,
    }
}


/// Since when a session is stalled by the last look, if that is recent.
pub fn stalled(quiet: &[Quiet], looked: Option<u64>, machine: &str, s: &crate::session::Session) -> Option<u64> {
    looked.filter(|l| *l <= OLD_S)?;
    stall::since(quiet, machine, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const H: u64 = 3_600_000;

    fn ev(id: u64, at: u64, line: &str) -> Event {
        Event { id, at, line: line.replace('|', "\t") }
    }

    fn rec(id: &str, status: &str, at: u64) -> Record {
        Record { machine: "far".into(), session_id: id.into(), status: status.into(), status_updated_at: at, pushed: None, cwd: "/w/web".into(), name: format!("n{id}"), reported: 0 }
    }

    #[test]
    fn one_page_by_repo_and_machine() {
        let events: Vec<Event> = [
            (H, "started|far|a|busy|/w/web|na"),
            (10 * H, "started|far|c|busy|/w/pud-wt/task-3|-"),
            (10 * H, "report|far|a|blocked|/w/web|na|no login"),
            (10 * H, "turn-done|far|a|shell|/w/web|na"),
            (10 * H, "done|far|a|idle|/w/web|na"),
            (11 * H, "report|far|a|working|/w/web|na|the parser"),
            (12 * H, "done|far|a|idle|/w/web|na"),
            (12 * H, "stalled|far|a|idle|/w/web|na|nothing runs"),
            (12 * H, "report|far|b|needs-owner|/w/web|nb|a key to touch"),
            (12 * H, "report|far|c|working|/w/pud-wt/task-3|-|for web: its lockfile is old"),
            (12 * H, "load|far|-|critical|-|memory 97% used"),
            (13 * H, "load|far|-|ok|-|memory 40% used"),
            (13 * H, "waiting|far|w|waiting|/w/web|nw"),
            (13 * H, "run|far|a|slow|/w/web|cargo run of web on far for 9m"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (at, l))| ev(i as u64 + 1, *at, l))
        .collect();
        let record = [rec("a", "idle", 12 * H), rec("b", "idle", 12 * H), rec("w", "waiting", 13 * H), rec("z", "busy", 1)];
        let quiet = stall::parse(&format!("far\ta\t{}\t0\t1\t0\t{}\t1\n", 12 * H, 12 * H));
        let run = |ran| Entry { at: 10 * H / 1000, repo: "web".into(), kind: "cargo".into(), machine: "far".into(), ran, ..Default::default() };
        let past = [run(60), run(60), run(60)];
        let going = [Going { pid: 1, repo: "web".into(), kind: "cargo".into(), machine: "far".into(), since: 13 * H / 1000, ran: 3600, ..Default::default() }];
        let l = Look { from: 9 * H, now: 14 * H, events: &events, record: &record, quiet: &quiet, going: &going, past: &past, here: "here" };
        assert_eq!(
            page(&l).join("\n"),
            "\
for the owner, now
  needs-owner 2h: nb in web on far: a key to touch
  stalled 2h: na in web on far: nothing runs
  slow: cargo run of web on far for 1h, usually 1m00s, at most 1m00s (3 seen)
  waiting 1h: nw in web on far
findings for another repo
  for web, from c in pud on far: its lockfile is old
pud: 1 started
web: 2 turns done
  na on far: 01-01 10:00 blocked for 1h: no login; 01-01 12:00 stalled: nothing runs
  nb on far: 01-01 12:00 needs-owner for 2h so far: a key to touch
  nw on far: asked the owner 1 time
machines
  far: 01-01 12:00 critical (memory 97% used), 01-01 13:00 ok
pud runs from here
  far: 3 runs, 3m
  01-01 13:00 slow: cargo run of web on far for 9m"
        );
        assert!(page(&Look { from: 14 * H, record: &[], going: &[], ..l }).is_empty());
    }

    #[test]
    fn the_owner_sees_what_was_said_in_this_turn() {
        let events = [
            ev(1, H, "report|far|a|blocked|/w/web|na|answered since"),
            ev(2, 3 * H, "report|far|b|needs-owner|/w/web|nb|a key"),
            ev(3, 4 * H, "report|far|b|working|/w/web|nb|for api: a typo"),
        ];
        let quiet = stall::parse(&format!("far\ta\t1\t{}\t0\t0\t0\t\nfar\tb\t1\t{}\t0\t0\t0\t\n", 2 * H, 2 * H));
        let record = [rec("a", "idle", 3 * H), rec("b", "busy", 3 * H)];
        let l = Look { from: 0, now: 5 * H, events: &events, record: &record, quiet: &quiet, going: &[], past: &[], here: "here" };
        let p = page(&l).join("\n");
        assert!(p.starts_with("for the owner, now\n  needs-owner 2h: nb in web on far: a key\nfindings"), "{p}");
        assert!(p.contains("needs-owner for 2h so far: a key"), "a finding does not end it: {p}");
    }

    #[test]
    fn a_page_stays_a_page() {
        let events: Vec<Event> = (0..100).map(|i| ev(i, H, &format!("report|far|s{i}|done|/w/web|-|{}", "x".repeat(300)))).collect();
        let l = Look { from: 0, now: H, events: &events, record: &[], quiet: &[], going: &[], past: &[], here: "here" };
        let p = page(&l);
        assert!(p.len() == LINES + 2 && p.last().unwrap().starts_with("  and 88 more"), "{p:?}");
        assert!(p.iter().all(|l| l.chars().count() < TEXT + 60));
    }

    #[test]
    fn what_landed_is_read_from_the_trunks_reflog() {
        let dir = Scratch::new("digest-landed");
        let logs = dir.join("x/.git/logs/refs/heads");
        std::fs::create_dir_all(&logs).unwrap();
        let line = |at: u64, what: &str| format!("0 1 A B <a@example.org> {at} +0100\t{what}\n");
        std::fs::write(logs.join("main"), [line(5, "commit: old"), line(10, "commit: one"), line(12, "merge b: Fast-forward")].concat()).unwrap();
        let common = dir.join("x/.git");
        assert_eq!(landed(&common, 10_000).unwrap(), "main moved 2 times, last: merge b: Fast-forward");
        assert_eq!(landed(&common, 20_000), None);
        std::fs::write(dir.join("x/.5w.toml"), "trunk = \"../../secret\"\n").unwrap();
        assert_eq!(landed(&common, 0), None);
    }

    #[test]
    fn it_says_when_nobody_looks() {
        assert!(stale(None, false).unwrap().starts_with("nobody ever looked"));
        assert!(stale(Some(7200), false).unwrap().starts_with("the last look was 2h ago; "));
        assert_eq!(stale(Some(20), true), None);
        assert_eq!((finding("for web: x"), finding("for a while: x"), finding("web: x")), (Some(("web", "x")), None, None));
    }
}
