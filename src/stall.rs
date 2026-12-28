//! A session that stalled: its turn is over, nothing of it goes on, and it did not say that it is through.
//!
//! It is judged by activity, never by how long it has been silent. Over means that the session file says idle or
//! shell. Going on is a `pud run` of its, a pud that waits for other sessions, a subagent, or CPU time that what its
//! Bash calls started took between two looks. And it must have left something open: a shell that is not a server, or
//! a `pud report working` from this turn. One without either is `done`, which the watch says already, and one whose
//! report is done, blocked or needs-owner has said how it is. A report that leaves a finding for another repo
//! (`digest::finding`) says nothing of its session.
//!
//! [`step`] is the pure part. What it keeps between looks is in `stalls` beside the event log, for `pud ls` and
//! `pud digest` to read.

use crate::digest;
use crate::limits;
use crate::probe::Probe;
use crate::session::Session;
use crate::tree;
use crate::watch::{self, Entry, Record};

/// CPU time is measured over at least this long: in a second or two a tick decides, and a program that only waits for
/// an answer takes none.
const WINDOW_MS: u64 = 60 * 1000;
/// Over more than this nothing is measured: nobody looked, or the machine slept, when a build takes no CPU either.
const GAP_MS: u64 = 3 * WINDOW_MS;
/// Under this share of one core (percent) is none: what waits also wakes up now and then.
const IDLE_PCT: u64 = 1;
/// A report this much older than what is seen of its session now is of another time.
pub const OLD_MS: u64 = 10 * 60 * 1000;

/// What goes on under a session.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Under {
    /// CPU time that its Bash calls took so far (ticks), servers too, as a test suite can start its own; `None` when that is not known.
    pub cpu: Option<u64>,
    /// The Bash calls that still run, `<pid>:<start>`, but for one that serves: something in it listens on a port.
    pub units: Vec<String>,
    /// A pud run, or a pud that waits for others, or a subagent.
    pub goes_on: bool,
}

pub fn under(p: &Probe, s: &Session) -> Under {
    let shells = tree::shells(s.pid, &p.kids);
    let pud = |args: &str| {
        let mut w = args.split_whitespace();
        w.next().is_some_and(|c| c.rsplit('/').next() == Some("pud")) && w.take(3).any(|a| ["run", "run-jailed", "wait", "watch", "events"].contains(&a))
    };
    let work: Vec<_> = shells.iter().filter(|(_, k)| !k.iter().any(|k| k.listen)).collect();
    // One that ended before its time was read is left out.
    let known: Vec<u64> = shells.iter().flat_map(|(_, k)| k).filter_map(|k| k.cpu).collect();
    // The session file can say shell where its processes are out of sight.
    let unknown = if shells.is_empty() { s.word() == "shell" } else { known.is_empty() };
    Under {
        cpu: (!unknown).then(|| known.iter().sum()),
        units: work.iter().map(|(unit, k)| format!("{unit}:{}", k.iter().find(|k| k.pid == *unit).map_or(0, |k| k.start))).collect(),
        goes_on: shells.iter().flat_map(|(_, k)| k).any(|k| pud(&k.args)) || limits::running(p, &s.session_id) > 0,
    }
}

/// What is kept of a session between looks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Quiet {
    pub machine: String,
    pub session_id: String,
    /// Its `statusUpdatedAt`.
    pub at: u64,
    /// The turn before the last one was over by then, so an older report is not of the last one.
    pub turn: u64,
    /// Where the measured time starts (ms), 0 when it is not measured, and the CPU time by then.
    mark: u64,
    cpu: u64,
    /// Since when it is stalled (ms), or 0.
    pub since: u64,
    /// What a line was about: the `Under::units` and `r<time>` of the report. The same is not said again, so a
    /// `tail -f` that stays for hours is said once and not every turn.
    told: Vec<String>,
}

fn over(word: &str) -> bool {
    word == "idle" || word == "shell"
}

/// One look: the `stalled` lines, and what to keep. `prev` is the record of the last look, `runs` the ids of the
/// sessions with a pud run in flight that was asked for on this machine. What is kept of a machine that did not answer stays.
pub fn step(old: &[Quiet], prev: &[Record], cur: &[Entry], answered: &[String], runs: &[String], now: u64) -> (Vec<String>, Vec<Quiet>) {
    let mut next: Vec<Quiet> = old.iter().filter(|q| !answered.contains(&q.machine)).cloned().collect();
    let mut lines = vec![];
    for e in cur.iter().filter(|e| answered.contains(&e.machine) && !e.session.session_id.is_empty()) {
        let s = &e.session;
        // When the turn of a session seen first began is not known, unless it is in it. A report near its end is of it.
        let first = || Quiet { turn: if s.word() == "busy" { s.status_updated_at } else { s.status_updated_at.saturating_sub(OLD_MS) }, ..Default::default() };
        let was = old.iter().find(|q| q.machine == e.machine && q.session_id == s.session_id).cloned().unwrap_or_else(first);
        let mut q = Quiet { machine: e.machine.clone(), session_id: s.session_id.clone(), at: s.status_updated_at, turn: was.turn, told: was.told, ..Default::default() };
        // A shell that ended is no turn.
        if let Some(r) = prev.iter().find(|r| r.machine == e.machine && r.session_id == s.session_id)
            && over(&r.status)
            && r.status_updated_at != s.status_updated_at
            && !(r.status == "shell" && s.word() == "idle")
        {
            q.turn = r.status_updated_at;
        }
        let same = was.at == q.at && was.mark > 0;
        let said = s.report.as_ref().filter(|r| r.at >= q.turn && digest::finding(&r.text).is_none());
        let open = said.map_or(!e.under.units.is_empty(), |r| r.state == "working");
        let goes_on = e.under.goes_on || runs.contains(&s.session_id);
        // Where it does not count as over, or goes on, nothing is kept of the measuring.
        if over(s.word()) && !goes_on {
            let passed = now.saturating_sub(was.mark);
            match e.under.cpu {
                // Not known this time: the next look goes on from what there was.
                None if same => (q.mark, q.cpu, q.since) = (was.mark, was.cpu, was.since),
                None => {}
                Some(_) if !open => {}
                Some(cpu) if !same => (q.mark, q.cpu) = (now, cpu),
                Some(cpu) if passed > GAP_MS => (q.mark, q.cpu) = (now, cpu),
                Some(_) if passed < WINDOW_MS => (q.mark, q.cpu, q.since) = (was.mark, was.cpu, was.since),
                Some(cpu) => {
                    (q.mark, q.cpu) = (now, cpu);
                    // Less than before: something ended. A tick is 10 ms.
                    if cpu.checked_sub(was.cpu).is_some_and(|t| t * 10 * 100 <= passed * IDLE_PCT) {
                        q.since = if was.since == 0 { was.mark } else { was.since };
                        let about: Vec<String> = e.under.units.iter().cloned().chain(said.map(|r| format!("r{}", r.at))).collect();
                        if about.iter().any(|a| !q.told.contains(a)) {
                            q.told = about;
                            lines.push(line(e, said.map(|r| r.text.as_str())));
                        }
                    }
                }
            }
        }
        next.push(q);
    }
    (lines, next)
}

fn line(e: &Entry, working: Option<&str>) -> String {
    let s = &e.session;
    let what = match working {
        Some(text) => format!("its turn is over and nothing runs, but it reported working: {text}"),
        None if s.why.is_empty() => "its turn is over, and what it left running uses no CPU".into(),
        None => format!("its turn is over, and what it left running uses no CPU: {}", s.why),
    };
    let what: String = what.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    watch::line("stalled", &e.machine, &s.session_id, s.word(), &s.cwd, &s.name) + "\t" + &what
}

/// Since when `s` is stalled, by what the last look kept.
pub fn since(all: &[Quiet], machine: &str, s: &Session) -> Option<u64> {
    all.iter().find(|q| q.machine == machine && q.session_id == s.session_id && q.at == s.status_updated_at && q.since > 0).map(|q| q.since)
}

pub fn text(all: &[Quiet]) -> String {
    let field = |s: &str| s.replace(['\t', '\n'], " ");
    all.iter().map(|q| format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", field(&q.machine), field(&q.session_id), q.at, q.turn, q.mark, q.cpu, q.since, q.told.join(","))).collect()
}

/// What [`text`] wrote; a bad line is skipped.
pub fn parse(text: &str) -> Vec<Quiet> {
    let read = |l: &str| {
        let [machine, id, n @ .., told] = &l.split('\t').collect::<Vec<_>>()[..] else { return None };
        let n: Vec<u64> = n.iter().map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let [at, turn, mark, cpu, since] = n[..] else { return None };
        let told = told.split(',').filter(|t| !t.is_empty()).map(String::from).collect();
        Some(Quiet { machine: machine.to_string(), session_id: id.to_string(), at, turn, mark, cpu, since, told })
    };
    text.lines().filter_map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Report;

    /// Looks at one session on machine `m` half a minute apart, as `events` does.
    #[derive(Default)]
    struct Looks {
        now: u64,
        kept: Vec<Quiet>,
        record: Vec<Record>,
    }

    impl Looks {
        fn look(&mut self, s: Session, under: Under, runs: &[String]) -> Vec<String> {
            self.now += 30_000;
            let cur = [Entry { machine: "m".into(), session: s, task: None, under }];
            let (lines, next) = step(&self.kept, &self.record, &cur, &["m".to_string()], runs, self.now);
            self.record = watch::step(&self.record, &cur, &["m".to_string()], &[], self.now).1;
            assert_eq!(parse(&text(&next)), next);
            self.kept = next;
            lines
        }
    }

    fn session(status: &str, at: u64, said: Option<(&str, u64)>) -> Session {
        let report = said.map(|(state, at)| Report { state: state.into(), at, text: "the parser".into() });
        Session { session_id: "s".into(), status: status.into(), status_updated_at: at, cwd: "/w/x".into(), name: "tidy".into(), report, ..Default::default() }
    }

    fn unit(id: &str, cpu: u64) -> Under {
        Under { cpu: Some(cpu), units: vec![id.into()], goes_on: false }
    }

    fn shell(cpu: u64) -> Under {
        unit("12:1", cpu)
    }

    fn none() -> Under {
        Under { cpu: Some(0), ..Default::default() }
    }

    #[test]
    fn a_shell_that_uses_no_cpu_is_said_once() {
        let mut l = Looks::default();
        let s = || Session { why: "background shell: sh wait.sh".into(), ..session("shell", 5, None) };
        // A build: a core for half a minute.
        for cpu in [100, 3100, 6100] {
            assert!(l.look(s(), shell(cpu), &[]).is_empty());
        }
        assert!(l.look(s(), shell(6100), &[]).is_empty(), "not measured long enough");
        let mut out = l.look(s(), shell(6110), &[]);
        assert_eq!(out.pop().as_deref(), Some("stalled\tm\ts\tshell\t/w/x\ttidy\tits turn is over, and what it left running uses no CPU: background shell: sh wait.sh"));
        assert_eq!(since(&l.kept, "m", &s()), Some(90_000));
        assert!((0..4).all(|_| l.look(s(), shell(6110), &[]).is_empty()));
        // It wakes up, and sleeps again: shown as it is, but not said again.
        l.look(s(), shell(9000), &[]);
        l.look(s(), shell(9000), &[]);
        assert_eq!(since(&l.kept, "m", &s()), None);
        assert!((0..4).all(|_| l.look(s(), shell(9000), &[]).is_empty()));
        assert!(since(&l.kept, "m", &s()).is_some());
        // Another turn over the same shell is no news, but one that leaves another shell is.
        l.look(session("busy", 500_000, None), shell(9000), &[]);
        assert_eq!(l.kept[0].since, 0);
        assert!((0..4).all(|_| l.look(session("shell", 600_000, None), shell(9000), &[]).is_empty()));
        assert!(since(&l.kept, "m", &session("shell", 600_000, None)).is_some());
        l.look(session("busy", 700_000, None), shell(9000), &[]);
        let two = || Under { units: vec!["12:1".into(), "30:7".into()], ..shell(9000) };
        assert_eq!((0..4).map(|_| l.look(session("shell", 800_000, None), two(), &[]).len()).sum::<usize>(), 1);
        assert!((0..4).all(|_| l.look(session("shell", 900_000, None), shell(9000), &[]).is_empty()), "one of them ended");
        // The same pid, but another process.
        assert_eq!((0..4).map(|_| l.look(session("shell", 950_000, None), unit("12:9", 9000), &[]).len()).sum::<usize>(), 1);
    }

    #[test]
    fn a_machine_that_slept_is_measured_anew() {
        let mut l = Looks::default();
        l.look(session("shell", 5, None), shell(100), &[]);
        l.now += 8 * 3_600_000;
        assert!(l.look(session("shell", 5, None), shell(100), &[]).is_empty());
        assert!(l.look(session("shell", 5, None), shell(3000), &[]).is_empty() && l.look(session("shell", 5, None), shell(6000), &[]).is_empty());
        assert_eq!(l.kept[0].since, 0);
    }

    #[test]
    fn a_look_that_cannot_tell_changes_nothing() {
        let mut l = Looks::default();
        let dark = || Under { cpu: None, ..shell(1) };
        l.look(session("shell", 5, None), shell(1), &[]);
        l.look(session("shell", 5, None), dark(), &[]);
        assert_eq!(l.look(session("shell", 5, None), shell(1), &[]).len(), 1);
        let since = l.kept[0].since;
        l.look(session("shell", 5, None), dark(), &[]);
        assert!(since > 0 && l.kept[0].since == since);
    }

    #[test]
    fn a_finding_is_no_state() {
        let mut l = Looks::default();
        let mut s = session("idle", 5, Some(("working", 4)));
        s.report.as_mut().unwrap().text = "for web: its lockfile is old".into();
        assert!((0..5).all(|_| l.look(s.clone(), none(), &[]).is_empty()));
    }

    #[test]
    fn a_session_seen_first_does_not_count_an_old_report() {
        let at = 5 * OLD_MS;
        let mut l = Looks { now: at, ..Default::default() };
        assert!((0..5).all(|_| l.look(session("idle", at, Some(("working", OLD_MS))), none(), &[]).is_empty()));
        let mut l = Looks { now: at, ..Default::default() };
        assert_eq!((0..5).map(|_| l.look(session("shell", at, Some(("done", OLD_MS))), shell(1), &[]).len()).sum::<usize>(), 1);
        let mut l = Looks { now: at, ..Default::default() };
        assert!((0..5).all(|_| l.look(session("shell", at, Some(("done", at - 9))), shell(1), &[]).is_empty()), "of its last turn");
    }

    #[test]
    fn what_goes_on_or_said_how_it_is_never_stalls() {
        let never = |s: Session, u: Under, runs: &[String]| {
            let mut l = Looks::default();
            (0..6).all(|_| l.look(s.clone(), u.clone(), runs).is_empty()) && since(&l.kept, "m", &s).is_none()
        };
        assert!(never(session("shell", 5, None), shell(1), &["s".to_string()]), "a pud run is in flight");
        assert!(never(session("shell", 5, None), Under { goes_on: true, ..shell(1) }, &[]));
        assert!(never(session("busy", 5, None), shell(1), &[]) && never(session("waiting", 5, None), shell(1), &[]));
        assert!(never(session("shell", 5, None), Under { cpu: None, ..shell(1) }, &[]), "unknown is not idle");
        assert!(never(session("idle", 5, None), none(), &[]), "that is done");
        assert!(never(session("shell", 5, Some(("blocked", 4))), shell(1), &[]));
        assert!(never(session("idle", 5, Some(("done", 4))), none(), &[]));
        assert!(!never(session("idle", 5, Some(("working", 4))), none(), &[]));
    }

    #[test]
    fn a_report_from_an_earlier_turn_says_nothing_of_this_one() {
        let mut l = Looks::default();
        l.look(session("busy", 100, None), none(), &[]);
        l.look(session("idle", 200, Some(("done", 190))), none(), &[]);
        l.look(session("busy", 300, Some(("done", 190))), none(), &[]);
        assert_eq!((0..4).map(|_| l.look(session("shell", 400, Some(("done", 190))), shell(1), &[]).len()).sum::<usize>(), 1);
        // The shell ends: no turn, so what this one reported stands.
        assert!((0..4).all(|_| l.look(session("idle", 500, Some(("done", 390))), none(), &[]).is_empty()));
    }

    #[test]
    fn only_what_bash_started_counts() {
        let probe = |kids: &[&str]| {
            let head = "os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=100\nsessions=0\npud_sessions=0\nclaude=1\nmem_avail_kb=90\n";
            crate::probe::parse(&format!("{head}{}\n", kids.join("\n"))).unwrap()
        };
        let s = Session { pid: 10, status: "idle".into(), session_id: "s".into(), ..Default::default() };
        let mcp = ["kid=11 10 9 9 - node mcp.js", "cpu=11 5000 1"];
        assert_eq!(under(&probe(&mcp), &s), none());
        let sh = "kid=12 10 9 9 s /bin/zsh && eval 'x' < /dev/null";
        let p = probe(&[&mcp[..], &[sh, "cpu=12 3 70", "kid=13 12 9 9 - sleep 9", "cpu=13 4 80"]].concat());
        assert_eq!(under(&p, &s), unit("12:70", 7));
        let p = probe(&[sh, "cpu=12 3 70", "kid=13 12 9 9 - sleep 9"]);
        assert_eq!(under(&p, &s).cpu, Some(3), "one ended before it was read");
        assert_eq!(under(&probe(&[sh]), &s).cpu, None);
        let p = probe(&[sh, "cpu=12 3 70", "kid=13 12 9 9 - /home/u/bin/pud run-jailed -- cargo test", "cpu=13 4 80"]);
        assert!(under(&p, &s).goes_on);
        // A dev server is meant to stay.
        for server in ["node server.js", "cargo run", "chrome --headless --remote-debugging-port=1"] {
            let u = under(&probe(&[sh, "cpu=12 3 70", &format!("kid=13 12 9 9 l {server}"), "cpu=13 900 80"]), &s);
            // What it does counts, as a suite can start its own server, but it is nothing left open.
            assert_eq!((u.units.len(), u.cpu), (0, Some(903)), "{server}");
        }
        assert_eq!(under(&probe(&[]), &Session { status: "shell".into(), ..s }).cpu, None);
    }
}
