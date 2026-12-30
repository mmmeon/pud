//! How much may run at once: working sessions and quick local jobs per machine, subagents per session.
//!
//! The defaults are `working`, `agents` and `quick` in `machines.toml`; without them there is no number. `pud limit`
//! sets another one for a machine or a live session: a line at the end of `$XDG_STATE_HOME/pud/limits`, tab-separated:
//! the machine, the session id or `-`, what, the number or `default`, when (ms) and who set it. The last line on
//! something holds. For a remote machine the line is also added there, with the machine as `.`, since a session there
//! asks there.
//!
//! A number is a ceiling. `agents_now` is what goes now: when the machine is short, or the Claude usage limit is near
//! (`usage`), it is lower, also for a session with a number of its own: whoever set that did not know the usage of now. pud cannot stop a
//! session from starting a subagent: it answers `pud room --agent`, which a hook can ask (docs/agent-limit-hook.md).

use crate::config::{Config, Machine};
use crate::place::{self, State};
use crate::probe::Probe;
use crate::read::quote;
use crate::session::{self, Session};
use crate::send;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub const WHAT: [&str; 3] = ["agents", "working", "quick"];
/// What one more subagent is counted as, in MiB: it lives in its session's process, and the rest is for what it runs.
const AGENT_MB: u64 = 512;
/// A subagent that was let in shows on disk within this time.
const CLAIM_MS: u64 = 10_000;

/// One line of the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Set {
    pub machine: String,
    /// Empty for the machine itself.
    pub session: String,
    pub what: String,
    /// `None` is back to the default.
    pub n: Option<u32>,
    pub at: u64,
    pub by: String,
}

impl Set {
    fn line(&self, machine: &str) -> String {
        let clean = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
        let id = if self.session.is_empty() { "-" } else { &self.session };
        let n = self.n.map_or("default".into(), |n| n.to_string());
        format!("{}\t{}\t{}\t{n}\t{}\t{}\n", clean(machine), clean(id), self.what, self.at, clean(&self.by))
    }
}

fn path() -> PathBuf {
    session::seen_path().with_file_name("limits")
}

/// The lines that hold, `.` read as `here`.
fn parse(text: &str, here: &str) -> Vec<Set> {
    let mut out: Vec<Set> = vec![];
    for l in text.lines() {
        let [machine, id, what, n, at, by] = l.split('\t').collect::<Vec<_>>()[..] else { continue };
        let (n, Ok(at)) = (if n == "default" { Ok(None) } else { n.parse().map(Some) }, at.parse()) else { continue };
        let Ok(n) = n else { continue };
        let machine = if machine == "." { here } else { machine };
        let s = Set { machine: machine.into(), session: if id == "-" { String::new() } else { id.into() }, what: what.into(), n, at, by: by.into() };
        out.retain(|o| (&o.machine, &o.session, &o.what) != (&s.machine, &s.session, &s.what));
        if s.n.is_some() {
            out.push(s);
        }
    }
    out
}

/// What `pud limit` set and still holds.
pub fn load(cfg: &Config) -> Vec<Set> {
    let here = cfg.machines.iter().find(|m| m.is_local()).map_or("", |m| &m.name);
    parse(&String::from_utf8_lossy(&std::fs::read(path()).unwrap_or_default()), here)
}

/// Puts what was set for a machine in place of its config's numbers. Not for a command that goes on for long: it would
/// keep them after they were set back. `agents` reads `sets` itself.
pub fn apply(cfg: &mut Config, sets: &[Set]) {
    for s in sets.iter().filter(|s| s.session.is_empty()) {
        if let Some(m) = cfg.machines.iter_mut().find(|m| m.name == s.machine) {
            match s.what.as_str() {
                "agents" => m.agents = s.n,
                "working" => m.working = s.n,
                "quick" => m.quick = s.n,
                _ => {}
            }
        }
    }
}

/// Adds `s` to the file here, and to the one on `m` when that is another machine.
pub fn add(m: &Machine, s: &Set) -> Result<(), String> {
    let path = path();
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        std::fs::File::options().append(true).create(true).open(&path)?.write_all(s.line(&m.name).as_bytes())
    };
    write().map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    if m.is_local() {
        return Ok(());
    }
    let script = format!("d=\"${{XDG_STATE_HOME:-$HOME/.local/state}}/pud\"; mkdir -p \"$d\" && printf %s {} >>\"$d/limits\"", quote(&s.line(".")));
    let there = |why: String| format!("set here, but a session on {} that asks there does not see it: {why}", m.name);
    if let Some(why) = crate::ssh::needs_login(m) {
        return Err(there(why));
    }
    let out = crate::ssh::output(m, None, || send::command(m, &script)).map_err(|e| there(e.to_string()))?;
    if out.status.success() { Ok(()) } else { Err(there(crate::ssh::failure(m, &out, "cannot write it there"))) }
}

/// The most subagents session `id` on `m` may run, if there is a number.
pub fn agents(m: &Machine, id: &str, sets: &[Set]) -> Option<u32> {
    let of = |id: &str| sets.iter().find(|s| s.session == id && s.what == "agents" && s.machine == m.name);
    of(id).or_else(|| of("")).map_or(m.agents, |s| s.n)
}

/// How many subagents session `id` runs: `p` has either all of them, from `run_tree`, or those that run.
pub fn running(p: &Probe, id: &str) -> u32 {
    let listed = p.subs.iter().filter(|(sid, a)| sid == id && !a.finished).count() as u32;
    listed + p.subs_running.iter().filter(|(sid, _)| sid == id).count() as u32
}

/// What goes now under the ceiling `most`, and why it is less: one when the machine is busy, one more would not fit in its
/// memory or the 5-hour usage is high, none when the machine is critical or that usage nearly spent.
pub fn agents_now(most: Option<u32>, p: &Probe) -> (Option<u32>, String) {
    let tight = |n: u32| Some(most.map_or(n, |m| m.min(n)));
    let after = p.mem_pct_with(AGENT_MB << 10);
    let used = p.usage.and_then(|u| Some((u.agents()?, u.why())));
    match place::strain(p) {
        State::Critical => (Some(0), format!("critical, {}", p.pressure())),
        _ if let Some((0, why)) = used => (Some(0), why),
        State::Warn => (tight(1), format!("busy, {}", p.pressure())),
        _ if after > place::MEM_CRITICAL => (tight(1), format!("one more makes memory {after}% used")),
        _ if let Some((n, why)) = used => (tight(n), why),
        _ => (most, p.pressure()),
    }
}

/// Whether one more subagent may start in session `id`: a sentence either way. `coming` have been let in and do not show yet.
pub fn one_more_agent(m: &Machine, p: &Probe, id: &str, sets: &[Set], coming: u32) -> Result<String, String> {
    let most = agents(m, id, sets);
    let (now, why) = agents_now(most, p);
    let has = running(p, id).max(coming);
    let of = most.map_or("no fixed limit".to_string(), |n| format!("limit {n}"));
    match now {
        Some(n) if has >= n && Some(n) == most => Err(format!("{has} subagents run, {of}; wait for one to finish, or do the work yourself")),
        Some(n) if has >= n => Err(format!("{has} subagents run, {of}, but only {n} now: {why}; do the work yourself, one thing at a time")),
        _ => {
            let usage = p.usage.map_or("Claude usage unknown".into(), |u| u.text());
            // It may be the reason already.
            let why = if usage.starts_with(&why) { usage } else { format!("{why}; {usage}") };
            Ok(format!("{has} subagents run, {of}; {why}"))
        }
    }
}

/// The working sessions of `p`: those in a turn, without the session that runs pud. One that asks whether another
/// may start is in a turn for that alone.
pub fn working(p: &Probe) -> u32 {
    let me = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    p.list.iter().filter(|s| s.status == "busy" && (me.is_empty() || s.session_id != me)).count() as u32
}

/// Builds on `p` that hold no slot of pud's: started by hand or by a session, in its own checkout.
pub fn quick(p: &Probe) -> u32 {
    crate::heavy::jobs(&p.heavy, Some(crate::heavy::Class::Build)).saturating_sub(p.slots)
}

/// Lets subagents in one at a time: several asked for in one message all ask at once, before any of them shows on
/// disk. Runs `ask` with how many are running or let in, and writes the claim down when it says yes. A file that
/// cannot be used claims nothing.
pub fn claim<T, E>(id: &str, now: u64, running: u32, ask: impl FnOnce(u32) -> Result<T, E>) -> Result<T, E> {
    let path = path().with_file_name("agent-claims");
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
    let mut f = std::fs::File::options().read(true).write(true).create(true).truncate(false).open(&path).ok();
    if f.as_ref().is_some_and(|f| f.lock().is_err()) {
        f = None;
    }
    let mut text = String::new();
    if let Some(f) = &mut f {
        let _ = f.read_to_string(&mut text);
    }
    // `<session id> <ms> <running then>`
    let mut live: Vec<(String, u64, u32)> = text.lines().filter_map(|l| {
        let mut w = l.split(' ');
        Some((w.next()?.to_string(), w.next()?.parse().ok()?, w.next()?.parse().ok()?))
    }).filter(|c| now.abs_diff(c.1) < CLAIM_MS).collect();
    let mine: Vec<&(String, u64, u32)> = live.iter().filter(|c| c.0 == id).collect();
    let coming = mine.first().map_or(0, |c| c.2 + mine.len() as u32);
    let answer = ask(running.max(coming))?;
    live.push((id.to_string(), now, running));
    if let Some(f) = &mut f {
        let text: String = live.iter().map(|(i, t, r)| format!("{i} {t} {r}\n")).collect();
        let _ = f.set_len(0).and_then(|()| f.seek(SeekFrom::Start(0))).and_then(|_| f.write_all(text.as_bytes()));
    }
    Ok(answer)
}

/// The limits of `m` for `pud status`: "working 2/3; quick jobs 1/2; agents tidy 2/3, pud 1/3", from a `run_tree` probe.
pub fn line(m: &Machine, p: &Probe, sets: &[Set]) -> Option<String> {
    let mut out = vec![];
    if let Some(n) = m.working {
        let all = p.list.iter().filter(|s| s.status == "busy").count();
        out.push(format!("working {all}/{n}"));
    }
    if let Some(n) = m.quick {
        out.push(format!("quick jobs {}/{n}", quick(p)));
    }
    let of = |s: &Session| {
        let (has, most) = (running(p, &s.session_id), agents(m, &s.session_id, sets));
        (has > 0).then(|| format!("{} {has}{}", s.short(), most.map_or(String::new(), |n| format!("/{n}{}", if has > n { " OVER" } else { "" }))))
    };
    let each: Vec<String> = p.list.iter().filter(|s| !s.session_id.is_empty()).filter_map(of).collect();
    if !each.is_empty() {
        out.push(format!("agents {}", each.join(", ")));
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// Stands for `{limits}` in a preamble until it is known who gets it; nobody types it.
pub const MARK: &str = "\u{E000}limits\u{E000}";

/// `text` with the limits of session `id` on `m` in place of `MARK`; a new session has no id.
pub fn fill(text: &str, m: &Machine, id: &str, sets: &[Set]) -> String {
    if !text.contains(MARK) {
        return text.to_string();
    }
    let agents = match agents(m, id, sets) {
        Some(0) => "Start no subagents.".to_string(),
        Some(n) => format!("At most {n} subagent{} at once: ask `pud room --agent` before each, which allows fewer while the machine is short of memory or the Claude usage limit is near.", if n == 1 { "" } else { "s" }),
        None => "Ask `pud room --agent` before each subagent, and start none when it says no.".to_string(),
    };
    let quick = m.quick.map_or(String::new(), |n| format!(" At most {n} quick build{} at once on the machine outside `pud run-jailed`: ask `pud room --quick`.", if n == 1 { "" } else { "s" }));
    text.replace(MARK, &(agents + &quick))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Subagent;

    fn cfg(text: &str) -> Config {
        crate::config::parse(text).unwrap()
    }

    fn probe(mem_pct: u64, subs: &[(&str, bool)]) -> Probe {
        let mut p = crate::probe::parse(&format!("os=Linux\narch=x\ncores=10\nload=0\nmem_total_kb=16000000\nmem_avail_kb={}\nsessions=0\npud_sessions=0\nclaude=1\n", 160_000 * (100 - mem_pct))).unwrap();
        p.subs = subs.iter().map(|(id, finished)| (id.to_string(), Subagent { finished: *finished, ..Default::default() })).collect();
        p
    }

    fn set(session: &str, what: &str, n: Option<u32>) -> Set {
        Set { machine: "l".into(), session: session.into(), what: what.into(), n, at: 5, by: "a\tb".into() }
    }

    #[test]
    fn the_last_line_on_something_holds() {
        let text = [set("s1", "agents", Some(3)), set("", "agents", Some(2)), set("s1", "agents", Some(1)), set("", "working", Some(4)), set("", "working", None)].iter().map(|s| s.line("l")).collect::<String>();
        let sets = parse(&(text + "junk\n.\t-\tquick\t2\t9\tme\n"), "l");
        assert_eq!(sets.iter().map(|s| (s.session.as_str(), s.what.as_str(), s.n)).collect::<Vec<_>>(), [("", "agents", Some(2)), ("s1", "agents", Some(1)), ("", "quick", Some(2))]);
        assert_eq!(sets[0].by, "a b");
        let mut c = cfg("[[machine]]\nname = \"l\"\nagents = 5\nworking = 3\n");
        apply(&mut c, &sets);
        let m = &c.machines[0];
        assert_eq!((m.agents, m.working, m.quick), (Some(2), Some(3), Some(2)));
        assert_eq!((agents(m, "s1", &sets), agents(m, "s2", &sets), agents(m, "", &sets)), (Some(1), Some(2), Some(2)));
        let as_configured = &cfg("[[machine]]\nname = \"l\"\nagents = 5\n").machines[0];
        assert_eq!((agents(as_configured, "s2", &sets), agents(as_configured, "s2", &[])), (Some(2), Some(5)), "a watch follows both");
    }

    #[test]
    fn a_limit_is_a_ceiling_that_a_short_machine_lowers() {
        let m = &cfg("[[machine]]\nname = \"l\"\nagents = 3\n").machines[0];
        let two = [("s", false), ("s", false), ("s", true), ("t", false)];
        assert!(one_more_agent(m, &probe(50, &two), "s", &[], 0).unwrap().starts_with("2 subagents run, limit 3; memory 50%"));
        assert!(one_more_agent(m, &probe(50, &two), "s", &[], 3).unwrap_err().starts_with("3 subagents run, limit 3; wait"));
        assert!(one_more_agent(m, &probe(85, &two), "s", &[], 0).unwrap_err().contains("limit 3, but only 1 now: busy, memory 85%"));
        assert!(one_more_agent(m, &probe(85, &[]), "s", &[], 0).is_ok(), "one still goes");
        assert!(one_more_agent(m, &probe(95, &[]), "s", &[], 0).unwrap_err().contains("only 0 now: critical"));
        let free = Machine { agents: None, ..m.clone() };
        assert!(one_more_agent(&free, &probe(50, &two), "s", &[], 9).unwrap().contains("no fixed limit"));
        assert!(one_more_agent(&free, &probe(85, &two), "s", &[], 0).unwrap_err().contains("no fixed limit, but only 1 now"));
    }

    #[test]
    fn a_high_5_hour_usage_lowers_the_ceiling_whoever_set_it() {
        let m = &cfg("[[machine]]\nname = \"l\"\nagents = 3\n").machines[0];
        let at = |pct, mem, subs: &[(&str, bool)], sets: &[Set]| {
            let five = Some(crate::usage::Window { pct, resets: 1000 + 7500 });
            one_more_agent(m, &Probe { usage: Some(crate::usage::Usage { five, week: None, at: 0, now: 1000 }), ..probe(mem, subs) }, "s", sets, 0)
        };
        let two = [("s", false), ("s", false)];
        assert_eq!(at(74, 50, &two, &[]).unwrap(), "2 subagents run, limit 3; memory 50% used, load 0.00 per core; 5-hour usage 74%, resets in 2h05m; weekly unknown");
        assert_eq!(at(75, 50, &two, &[]).unwrap_err(), "2 subagents run, limit 3, but only 1 now: 5-hour usage 75%, resets in 2h05m; do the work yourself, one thing at a time");
        assert_eq!(at(89, 50, &[], &[]).unwrap(), "0 subagents run, limit 3; 5-hour usage 89%, resets in 2h05m; weekly unknown");
        assert!(at(90, 50, &[], &[]).unwrap_err().contains("only 0 now: 5-hour usage 90%"));
        assert!(at(90, 85, &[], &[]).unwrap_err().contains("only 0 now: 5-hour usage 90%"), "over a machine that leaves one");
        assert!(at(90, 50, &[], &[set("s", "agents", Some(9))]).unwrap_err().contains("limit 9, but only 0 now"), "its own number is a ceiling too");
        assert!(at(80, 50, &two[..1], &[set("s", "agents", Some(1))]).unwrap_err().contains("limit 1; wait"));
        assert!(one_more_agent(m, &probe(50, &two), "s", &[], 0).unwrap().ends_with("; Claude usage unknown"));
    }

    #[test]
    fn a_preamble_states_the_limit_of_who_gets_it() {
        let m = &cfg("[[machine]]\nname = \"l\"\nagents = 1\nquick = 2\n").machines[0];
        let said = |id: &str| fill(&format!("- {MARK}\n"), m, id, &[set("s", "agents", Some(3))]);
        assert!(said("").starts_with("- At most 1 subagent at once: ask `pud room --agent`") && said("").contains("At most 2 quick builds"), "{}", said(""));
        assert!(said("s").starts_with("- At most 3 subagents at once"));
        assert!(fill(MARK, &Machine { agents: None, quick: None, ..m.clone() }, "", &[]).ends_with("start none when it says no."));
    }
}
