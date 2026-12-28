//! `pud stop`: end a pud-started session. `/exit` through the send gate first, so Claude exits
//! cleanly; `tmux kill-session` only with `--force`.
//!
//! Nothing in the library calls this on its own: only `cli` does, on the owner's command line.
//! A watcher must never stop.

use crate::config::Machine;
use crate::read::quote;
use crate::send::{self, Opts, Outcome as Sent};
use std::time::{Duration, Instant};

/// How long to wait for the tmux session to go after `/exit`, unless `PUD_STOP_WAIT_MS` says otherwise.
pub const WAIT_MS: u64 = 8_000;
const POLL: Duration = Duration::from_millis(500);

pub fn wait_cap() -> Duration {
    let ms = std::env::var("PUD_STOP_WAIT_MS").ok().and_then(|v| v.parse().ok());
    Duration::from_millis(ms.unwrap_or(WAIT_MS))
}

/// What happened to one session.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Exited,
    Killed(String),
    Refused(String),
    Failed(String),
}

impl Outcome {
    pub fn ok(&self) -> bool {
        matches!(self, Outcome::Exited | Outcome::Killed(_))
    }

    pub fn line(&self, label: &str) -> String {
        match self {
            Outcome::Exited => format!("{label}: exited"),
            Outcome::Killed(why) => format!("{label}: killed: {why}"),
            Outcome::Refused(why) => format!("{label}: refused: {why}"),
            Outcome::Failed(why) => format!("{label}: failed: {why}"),
        }
    }
}

/// The tmux session name in a `session:@window.%pane` target.
pub fn tmux_session(tmux: &str) -> &str {
    tmux.split(':').next().unwrap_or("")
}

/// Only sessions pud started (`pud-*`) are stopped, forced or not.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.starts_with("pud-") {
        Ok(())
    } else {
        Err(format!("{name} was not started by pud, so pud leaves it alone; end it yourself"))
    }
}

/// What to do when `/exit` did not end the session: kill with `--force`, else refuse naming the fix.
pub fn fallback(why: &str, force: bool, name: &str) -> Result<(), String> {
    if force { Ok(()) } else { Err(format!("{why}; pud stop {name} --force kills it")) }
}

/// Shell that kills the tmux session `name`. `=name:` is an exact session target; a bare `=name`
/// is read as a window name by some commands.
pub fn kill_script(name: &str) -> String {
    format!("tmux kill-session -t {}", quote(&format!("={name}:")))
}

/// Shell that prints `up` while the tmux session `name` exists, else `gone`.
pub fn alive_script(name: &str) -> String {
    format!("if tmux has-session -t {} 2>/dev/null; then echo up; else echo gone; fi", quote(&format!("={name}:")))
}

fn gone(m: &Machine, name: &str, cap: Duration) -> Result<bool, String> {
    let start = Instant::now();
    loop {
        if send::run(m, &alive_script(name), None)?.trim() == "gone" {
            return Ok(true);
        }
        let left = cap.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(POLL.min(left));
    }
}

fn kill(m: &Machine, name: &str, why: &str) -> Outcome {
    match send::run(m, &kill_script(name), None) {
        Ok(_) => Outcome::Killed(why.into()),
        Err(e) => Outcome::Failed(e),
    }
}

/// The session to stop: tmux session `name`, its `pane`, the Claude `session_id`, and a unique tmux `buffer` name.
pub struct Target<'a> {
    pub name: &'a str,
    pub pane: &'a str,
    pub session_id: &'a str,
    pub pid: u32,
    pub buffer: &'a str,
}

/// Stops `t` on `m`: `/exit` through the send gate (holding up to `hold`), then waiting up to `wait` for it to go.
pub fn stop(m: &Machine, t: &Target, force: bool, hold: Duration, wait: Duration) -> Outcome {
    let Target { name, pane, session_id, pid, buffer } = *t;
    if let Err(why) = check_name(name) {
        return Outcome::Refused(why);
    }
    let why = match send::deliver(m, pane, session_id, pid, "/exit", buffer, Opts::default(), hold) {
        Sent::Sent(..) => match gone(m, name, wait) {
            Ok(true) => return Outcome::Exited,
            Ok(false) => "still running after /exit".to_string(),
            Err(e) => return Outcome::Failed(e),
        },
        Sent::Skipped(w) | Sent::Refused(w) | Sent::HeldBack(w) => w,
        Sent::GaveUp(_) => "someone is typing in it".into(),
        Sent::Failed(e) => return Outcome::Failed(e),
    };
    match fallback(&why, force, name) {
        Ok(()) => kill(m, name, &why),
        Err(e) => Outcome::Refused(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn argv(c: &Command) -> Vec<String> {
        std::iter::once(c.get_program()).chain(c.get_args()).map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn only_pud_sessions_are_stopped() {
        assert_eq!(check_name("pud-proj-1"), Ok(()));
        assert!(check_name("main").unwrap_err().contains("not started by pud"));
        assert!(check_name("pudding").is_err());
        assert_eq!(tmux_session("pud-x-2:@1.%3"), "pud-x-2");
        // Even forced, a foreign session is refused.
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        let t = Target { name: "main", pane: "%1", session_id: "id", pid: 1, buffer: "b" };
        let o = stop(&m, &t, true, Duration::ZERO, Duration::ZERO);
        assert!(matches!(o, Outcome::Refused(_)), "{o:?}");
    }

    #[test]
    fn kill_needs_force_and_the_refusal_names_it() {
        assert_eq!(fallback("waiting on a question", true, "pud-x-1"), Ok(()));
        assert_eq!(fallback("waiting on a question", false, "pud-x-1"), Err("waiting on a question; pud stop pud-x-1 --force kills it".into()));
    }

    #[test]
    fn local_commands_target_the_exact_session() {
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        assert_eq!(argv(&send::command(&m, &kill_script("pud-x-1"))), ["sh", "-c", "tmux kill-session -t '=pud-x-1:'"]);
        let a = argv(&send::command(&m, &alive_script("pud-x-1")));
        assert_eq!(a[2], "if tmux has-session -t '=pud-x-1:' 2>/dev/null; then echo up; else echo gone; fi");
    }

    #[test]
    fn remote_commands_go_through_ssh_batch() {
        let m = Machine { name: "srv".into(), ssh: Some("me@srv".into()), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        let c = argv(&send::command(&m, &kill_script("pud-x-1")));
        assert_eq!(c[0], "ssh");
        assert!(c.iter().any(|a| a == "BatchMode=yes"), "{c:?}");
        assert_eq!(c[c.len() - 4..], ["--", "me@srv", &crate::ssh::path(&m), r"sh -c 'tmux kill-session -t '\''=pud-x-1:'\'''"]);
    }

    #[test]
    fn outcome_lines() {
        assert_eq!(Outcome::Exited.line("m:a"), "m:a: exited");
        assert_eq!(Outcome::Killed("still running after /exit".into()).line("m:a"), "m:a: killed: still running after /exit");
        assert!(Outcome::Exited.ok() && Outcome::Killed("x".into()).ok());
        assert!(!Outcome::Refused("x".into()).ok() && !Outcome::Failed("x".into()).ok());
    }
}
