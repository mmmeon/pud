//! `pud read`: the tail of a session's pane, without attaching.

use crate::config::Machine;
use crate::ssh;
use std::process::Command;

pub const DEFAULT_LINES: u32 = 40;

/// `%N` from `session:@window.%pane`; a target without a pane part is used whole.
pub fn pane(tmux: &str) -> &str {
    match tmux.rsplit_once('.') {
        Some((_, p)) if p.starts_with('%') => p,
        _ => tmux,
    }
}

/// Arguments after `tmux`. `-S -N` starts N lines above the top of the visible pane, into the
/// history; `-J` joins wrapped lines.
pub fn capture_args(target: &str, lines: u32) -> Vec<String> {
    ["capture-pane", "-p", "-J", "-S"]
        .iter()
        .map(|s| s.to_string())
        // tmux reads a number past 2^31 as another one.
        .chain([format!("-{}", lines.min(1_000_000)), "-t".to_string(), target.to_string()])
        .collect()
}

/// POSIX single-quoting, so the remote shell sees one word.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The command that reads the pane on `m`: `tmux` directly here, `ssh` for a remote machine.
pub fn command(m: &Machine, target: &str, lines: u32) -> Command {
    let args = capture_args(target, lines);
    match &m.ssh {
        None => {
            let mut c = Command::new("tmux");
            c.args(&args);
            c
        }
        Some(dest) => {
            let mut c = ssh::command(m, dest, ssh::Mode::Batch);
            let quoted: Vec<String> = args.iter().map(|a| quote(a)).collect();
            c.arg(format!("tmux {}", quoted.join(" ")));
            c
        }
    }
}

/// Runs the capture and returns the pane text.
pub fn capture(m: &Machine, target: &str, lines: u32) -> Result<String, String> {
    let out = ssh::output(m, None, || command(m, target, lines)).map_err(|e| format!("cannot run capture: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "capture failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(c: &Command) -> Vec<String> {
        std::iter::once(c.get_program()).chain(c.get_args()).map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn local_command_runs_tmux_directly() {
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        assert_eq!(argv(&command(&m, "%3", 40)), ["tmux", "capture-pane", "-p", "-J", "-S", "-40", "-t", "%3"]);
    }

    #[test]
    fn remote_command_quotes_for_the_remote_shell() {
        let m = Machine { name: "srv".into(), ssh: Some("me@srv".into()), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        let a = argv(&command(&m, "%3", 10));
        assert_eq!(a[0], "ssh");
        assert_eq!(a[a.len() - 4..], ["--", "me@srv", &ssh::path(&m), "tmux 'capture-pane' '-p' '-J' '-S' '-10' '-t' '%3'"]);
        assert_eq!(quote("a'b c"), r"'a'\''b c'");
    }

    #[test]
    fn pane_part_of_the_target() {
        assert_eq!(pane("pud-x:@1.%7"), "%7");
        assert_eq!(pane("%7"), "%7");
    }
}
