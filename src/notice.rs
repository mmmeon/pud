//! The notice of `pud events --record --notify`: the few events that need the owner, as a line where the recorder runs
//! and as one desktop notification a look. Nothing here reaches a phone, and nothing tells of a machine's state: that
//! is in `pud status`, the log and `pud digest`.

use crate::digest;
use crate::events::Event;
use crate::report;
use crate::stall::OLD_MS;
use crate::watch::Record;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// The most events one notification names.
const NAMED: usize = 5;

/// What was looked at already, and the waits that are too new to tell of.
pub struct Notices {
    /// The id of the last event seen.
    last: u64,
    waits: Vec<Wait>,
}

/// A wait that the look at `seen` found.
struct Wait {
    machine: String,
    id: String,
    at: u64,
    seen: SystemTime,
    text: String,
}

impl Notices {
    /// For what is logged after the event `last`: what came before is in the digest.
    pub fn new(last: u64) -> Notices {
        Notices { last, waits: vec![] }
    }

    /// What to say now, given the log and the record of the look at `looked`, together of one time. A wait is told at the
    /// next look that still finds it, as many are answered at once. Not told: an old report of a session that
    /// was not known before (resumed, or the first recorder starts), one that says again what one of the ten minutes before it did, and one that leaves a finding for another repo.
    pub fn next(&mut self, log: &[Event], record: &[Record], looked: SystemTime, now: u64) -> Vec<String> {
        // A log that was deleted begins again at a lower id.
        let last = log.last().map_or(self.last, |e| e.id);
        let from = if last < self.last { 0 } else { self.last };
        self.last = last;
        let mut out = vec![];
        for (i, e) in log.iter().enumerate().filter(|(_, e)| e.id > from) {
            let Some(text) = text(&e.line) else { continue };
            let text = report::clean(&text);
            let f: Vec<&str> = e.line.split('\t').collect();
            match f[0] {
                "waiting" => {
                    self.waits.retain(|w| (w.machine.as_str(), w.id.as_str()) != (f[1], f[2]));
                    self.waits.push(Wait { machine: f[1].into(), id: f[2].into(), at: e.at, seen: looked, text });
                }
                "report" => {
                    let what = |l: &str| l.split('\t').skip(6).collect::<Vec<_>>().join(" ");
                    let state = |l: &str| l.split('\t').nth(3).unwrap_or("").to_string();
                    let mine = |l: &str| l.starts_with(&format!("report\t{}\t{}\t", f[1], f[2])) && digest::finding(&what(l)).is_none();
                    let again = log[..i].iter().rev().find(|p| mine(&p.line)).is_some_and(|p| e.at.saturating_sub(p.at) <= OLD_MS && state(&p.line) == f[3] && what(&p.line) == what(&e.line));
                    // One of a session that was known is news however late it is seen: the machine slept, or was away.
                    let known = !log[..i].iter().any(|p| p.id > from && p.line.starts_with(&format!("started\t{}\t{}\t", f[1], f[2])));
                    if !again && (known || now.saturating_sub(e.at) <= OLD_MS) && digest::finding(&what(&e.line)).is_none() {
                        out.push(text);
                    }
                }
                _ => out.push(text),
            }
        }
        for w in std::mem::take(&mut self.waits) {
            if w.seen == looked {
                self.waits.push(w);
            } else if record.iter().any(|r| r.machine == w.machine && r.session_id == w.id && r.status == "waiting" && r.status_updated_at >= w.at) {
                out.push(w.text);
            }
        }
        out
    }
}

/// What to say of an event line (`watch::line`), if it needs the owner.
pub fn text(line: &str) -> Option<String> {
    let f: Vec<&str> = line.split('\t').collect();
    let [event, machine, id, state, cwd, name, ..] = f[..] else { return None };
    let more = f.get(6).copied().unwrap_or("");
    let short: String = id.chars().take(8).collect();
    let who = format!("{} in {} on {machine}", if name == "-" { &short } else { name }, crate::cost::repo_named(cwd));
    match (event, state) {
        ("waiting", _) => Some(format!("{who} waits for an answer")),
        ("report", "blocked" | "needs-owner") => Some(format!("{who} is {state}: {more}")),
        ("stalled", _) => Some(format!("{who} is stalled: {more}")),
        ("run", "slow") => Some(format!("slow: {name}")),
        _ => None,
    }
}

/// Title and body for all of a look. The body holds what sessions wrote, and notify-send reads it twice: escapes such as
/// `\\n` and `\\074` first, and then the desktop reads markup.
fn message(all: &[String]) -> (String, String) {
    let mut body: Vec<String> = all.iter().take(NAMED).map(|l| l.replace('\\', "\\\\").replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")).collect();
    if all.len() > NAMED {
        body.push(format!("and {} more: pud digest", all.len() - NAMED));
    }
    (format!("pud: {} for you", if all.len() == 1 { "something".into() } else { format!("{} things", all.len()) }), body.join("\n"))
}

/// Shows them with `notify-send`, which a desktop that does not answer must not hold up for long.
pub fn desktop(all: &[String]) -> Result<(), String> {
    let (title, body) = message(all);
    let mut child = Command::new("notify-send")
        .args(["-a", "pud", "--", &title, &body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("no desktop notice: cannot run notify-send: {e}; install libnotify"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(_)) => return Err("no desktop notice: notify-send failed; is a desktop running, and DBUS_SESSION_BUS_ADDRESS set?".into()),
            Ok(None) if start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("no desktop notice: notify-send did not answer".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_needs_the_owner_and_never_a_machines_state() {
        let t = |l: &str| text(l);
        assert_eq!(t("waiting\tm\tabcdefghij\twaiting\t/w/x-wt/task-1\t-").unwrap(), "abcdefgh in x on m waits for an answer");
        assert_eq!(t("report\tm\ta\tblocked\t/w/x\ttidy\tno login").unwrap(), "tidy in x on m is blocked: no login");
        assert_eq!(t("stalled\tm\ta\tshell\t/w/x\ttidy\tno CPU").unwrap(), "tidy in x on m is stalled: no CPU");
        assert_eq!(t("run\tm\ta\tslow\t/w/x\tcargo run of x on m for 9m").unwrap(), "slow: cargo run of x on m for 9m");
        for l in ["done\tm\ta\tidle\t/w/x\tt", "still-waiting\tm\ta\twaiting\t/w/x\tt", "report\tm\ta\tdone\t/w/x\tt\tall", "load\tm\t-\tcritical\t-\tmemory", "machine\tm\t-\tdown\t-\tx", "machine\tm\t-\tdisk-low\t-\tx"] {
            assert_eq!(t(l), None, "{l}");
        }
    }

    fn log(lines: &[&str]) -> Vec<Event> {
        lines.iter().enumerate().map(|(i, l)| Event { id: i as u64 + 1, at: OLD_MS, line: l.replace('|', "\t") }).collect()
    }

    fn look(n: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(n)
    }

    #[test]
    fn a_wait_is_told_when_the_next_look_still_finds_it() {
        let rec = |id: &str, status: &str, at: u64| Record { machine: "m".into(), session_id: id.into(), status: status.into(), status_updated_at: at, pushed: None, cwd: String::new(), name: String::new(), reported: 0 };
        let all = log(&["started|m|a|waiting|/w/x|na", "waiting|m|a|waiting|/w/x|na", "waiting|m|b|waiting|/w/x|nb"]);
        let mut n = Notices::new(1);
        let first = [rec("a", "waiting", OLD_MS), rec("b", "waiting", OLD_MS)];
        assert!(n.next(&all, &first, look(1), OLD_MS).is_empty() && n.next(&all, &first, look(1), OLD_MS).is_empty());
        let then = [rec("a", "waiting", OLD_MS), rec("b", "busy", OLD_MS + 5)];
        assert_eq!(n.next(&all, &then, look(2), OLD_MS), ["na in x on m waits for an answer"]);
        assert!(n.next(&all, &then, look(3), OLD_MS).is_empty());
    }

    #[test]
    fn a_report_is_told_once_and_only_while_it_is_new() {
        let all = log(&["report|m|a|blocked|/w/x|na|no login", "report|m|a|done|/w/x|na|for web: a typo", "report|m|a|blocked|/w/x|na|no login", "report|m|a|blocked|/w/x|na|no key", "report|m|b|blocked|/w/x|nb|for web: a typo"]);
        assert_eq!(Notices::new(0).next(&all, &[], look(1), OLD_MS), ["na in x on m is blocked: no login", "na in x on m is blocked: no key"]);
        assert_eq!(Notices::new(1).next(&all, &[], look(1), OLD_MS), ["na in x on m is blocked: no key"]);
        let late = 3 * OLD_MS;
        assert_eq!(Notices::new(0).next(&all[..1], &[], look(1), late).len(), 1, "seen late");
        let first = log(&["started|m|a|idle|/w/x|na", "report|m|a|blocked|/w/x|na|no login"]);
        assert!(Notices::new(0).next(&first, &[], look(1), late).is_empty(), "from before it was known");
        assert_eq!(Notices::new(0).next(&first, &[], look(1), OLD_MS).len(), 1);
        assert_eq!(Notices::new(1).next(&first, &[], look(1), late).len(), 1, "known since an earlier look");
        // Answered, and hours later the same again.
        let mut twice = log(&["report|m|a|blocked|/w/x|na|no login", "report|m|a|blocked|/w/x|na|no login"]);
        assert!(Notices::new(1).next(&twice, &[], look(1), late).is_empty());
        twice[1].at = late;
        assert_eq!(Notices::new(1).next(&twice, &[], look(1), late).len(), 1);
        // The log was deleted.
        assert_eq!(Notices::new(99).next(&all, &[], look(1), OLD_MS).len(), 2);
    }

    #[test]
    fn one_message_for_many_with_no_markup_from_a_session() {
        let (title, body) = message(&["a <b>&".to_string()]);
        assert_eq!((title.as_str(), body.as_str()), ("pud: something for you", "a &lt;b&gt;&amp;"));
        assert_eq!(message(&[r"a\nb \074a\076".to_string()]).1, r"a\\nb \\074a\\076");
        let (title, body) = message(&vec!["x".to_string(); 7]);
        assert!(title == "pud: 7 things for you" && body.ends_with("x\nand 2 more: pud digest"), "{body}");
    }
}
