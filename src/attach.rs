//! `pud attach`: put the owner's terminal on a session's tmux session.

use crate::config::Machine;
use crate::read::quote;
use crate::session::{self, Session};
use crate::ssh;
use std::process::Command;

/// The tmux session name in a `session:@window.%pane` target.
pub fn tmux_session(s: &Session) -> Option<&str> {
    s.tmux.split(':').next().filter(|n| !n.is_empty())
}

/// The one session `query` names: what `pud read` accepts (`session::find`), else a unique prefix
/// of the Claude name, the tmux session name or the directory's last component.
pub fn resolve<'a>(all: &'a [(String, Session)], query: &str, machines: &[Machine]) -> Result<&'a (String, Session), String> {
    let mut hits = session::find(all, query);
    if hits.is_empty() && !query.is_empty() {
        hits = session::on_machine(all, query, |s, q| s.name.starts_with(q) || tmux_session(s).is_some_and(|n| n.starts_with(q)) || s.repo().starts_with(q));
    }
    session::only(&hits, query, machines)
}

/// Arguments after `tmux`. `session` is a whole `session:@window.%pane` target, which lands on that
/// pane, or a bare name. `=name:` is the session by exact name; a bare `=name` is read as a window
/// name by commands that take a pane target.
pub fn tmux_args(session: &str, ro: bool, inside_tmux: bool) -> Vec<String> {
    let target = if session.contains(':') { format!("={session}") } else { format!("={session}:") };
    if inside_tmux {
        vec!["switch-client".into(), "-t".into(), target]
    } else if ro {
        vec!["attach".into(), "-r".into(), "-t".into(), target]
    } else {
        vec!["attach".into(), "-t".into(), target]
    }
}

/// The attach on `m`: `tmux` here, `ssh -t` for a remote machine. `inside_tmux` is whether pud
/// runs in a local tmux client; it only matters for a local machine.
pub fn command(m: &Machine, session: &str, ro: bool, inside_tmux: bool) -> Command {
    match &m.ssh {
        None => {
            let mut c = Command::new("tmux");
            c.args(tmux_args(session, ro, inside_tmux));
            c
        }
        Some(dest) => {
            let mut c = ssh::command(m, dest, ssh::Mode::Attach);
            let quoted: Vec<String> = tmux_args(session, ro, false).iter().map(|a| quote(a)).collect();
            c.arg(format!("tmux {}", quoted.join(" ")));
            c
        }
    }
}

/// Runs the attach and returns its exit code; `Err` when it could not run, or a connection that needs a login ended.
pub fn run(m: &Machine, session: &str, ro: bool, inside_tmux: bool) -> Result<i32, String> {
    let go = |mut c: Command| c.status().map(|s| s.code().unwrap_or(1)).map_err(|e| format!("cannot run attach: {e}"));
    let code = ssh::attended(m, command(m, session, ro, inside_tmux), go)?;
    if code == 255
        && let Some(why) = ssh::needs_login(m)
    {
        return Err(why);
    }
    Ok(code)
}

/// `$TMUX` (`socket,pid,session`) as the server's socket and the session's id, `$3`.
pub fn here(tmux: &str) -> Option<(&str, String)> {
    let mut parts = tmux.rsplitn(3, ',');
    let session = parts.next()?;
    let _pid = parts.next()?;
    let socket = parts.next().filter(|s| !s.is_empty())?;
    session.parse::<u32>().ok()?;
    Some((socket, format!("${session}")))
}

/// Shell for the terminal of a client that left its tmux: the remote attach, then back to the
/// session it came from. A failure waits for Enter, or tmux would redraw over the reason.
pub fn hop_script(m: &Machine, target: &str, ro: bool, socket: &str, back: &str) -> String {
    let c = command(m, target, ro, false);
    let mut words: Vec<String> = std::iter::once(c.get_program()).chain(c.get_args()).map(|a| quote(&a.to_string_lossy())).collect();
    let back_to = format!("exec tmux -S {} attach -t {}", quote(socket), quote(back));
    if let Some(dest) = m.ssh.as_deref().filter(|_| ssh::rides(m)) {
        words.insert(1, "-E \"$l\"".into());
        return format!("l=$(mktemp) || l=/dev/null; {} || {{ {}; echo 'press Enter'; read -r x; }}; [ \"$l\" = /dev/null ] || rm -f \"$l\"; {back_to}", words.join(" "), ssh::why_sh(m, dest));
    }
    format!(
        "{} || {{ echo 'pud: the connection to {} ended; press Enter'; read -r x; }}; {back_to}",
        words.join(" "),
        m.name.replace('\'', "")
    )
}

/// Opens a remote session from inside a local tmux without nesting the two: this client detaches
/// and its terminal runs `hop_script`. `tmux` is `$TMUX`.
pub fn hop(m: &Machine, target: &str, ro: bool, tmux: &str) -> Result<(), String> {
    let (socket, stale) = here(tmux).ok_or("cannot read $TMUX")?;
    // $TMUX names the session a pane started in; ask where the client is now.
    let now = Command::new("tmux").args(["display-message", "-p", "#{session_id}"]).output().ok();
    let now = now.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| s.starts_with('$'));
    let script = hop_script(m, target, ro, socket, &now.unwrap_or(stale));
    let out = Command::new("tmux").args(["detach-client", "-E", &script]).output().map_err(|e| format!("cannot run tmux: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(c: &Command) -> Vec<String> {
        std::iter::once(c.get_program()).chain(c.get_args()).map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn machine(ssh: Option<&str>) -> Machine {
        Machine { name: "m".into(), ssh: ssh.map(String::from), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }
    }

    #[test]
    fn local_attach_and_read_only() {
        let m = machine(None);
        assert_eq!(argv(&command(&m, "pud-x-1", false, false)), ["tmux", "attach", "-t", "=pud-x-1:"]);
        assert_eq!(argv(&command(&m, "pud-x-1", true, false)), ["tmux", "attach", "-r", "-t", "=pud-x-1:"]);
    }

    #[test]
    fn a_full_target_lands_on_the_pane() {
        assert_eq!(argv(&command(&machine(None), "net:@10.%12", false, false)), ["tmux", "attach", "-t", "=net:@10.%12"]);
    }

    #[test]
    fn a_hop_runs_the_remote_attach_then_comes_back() {
        assert_eq!(here("/tmp/tmux-1000/default,77,3"), Some(("/tmp/tmux-1000/default", "$3".to_string())));
        assert_eq!(here("nonsense"), None);
        let s = hop_script(&machine(Some("srv")), "net:@1.%2", false, "/tmp/t/default", "$3");
        assert!(s.starts_with("'ssh' ") && s.contains(" '-t' '--' 'srv' "), "{s}");
        assert!(s.contains("=net:@1.%2") && s.ends_with("; exec tmux -S '/tmp/t/default' attach -t '$3'"), "{s}");
    }

    #[test]
    fn a_failed_hop_to_a_manual_machine_says_which_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::scratch::Scratch::new("hop");
        let stub = |name: &str, body: &str| {
            std::fs::write(dir.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        stub("tmux", "echo back");
        let script = hop_script(&Machine { manual_login: true, ..machine(Some("srv")) }, "net:@1.%2", false, "/tmp/t/default", "$3");
        assert!(script.contains("ControlMaster=no") && script.contains("ProxyCommand=false"), "{script}");
        for (up, said, want) in [
            (0, ssh::REFUSED, "pud: m: connection full: "),
            (0, "", "pud: m: the attach ended\n"),
            (255, "Connection closed by UNKNOWN port 65535", "pud: m: needs a login: run pud login m\n"),
        ] {
            stub("ssh", &format!("[ \"$1\" != -O ] || exit {up}\n[ \"$1\" = -E ] && echo '{said}' >\"$2\"\nexit 255"));
            let out = Command::new("sh").args(["-c", &script]).env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap())).stdin(std::process::Stdio::null()).output().unwrap();
            let out = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.starts_with(want) && out.ends_with("\npress Enter\nback\n"), "{out}");
        }
    }

    #[test]
    fn local_inside_tmux_switches_the_client() {
        assert_eq!(argv(&command(&machine(None), "pud-x-1", false, true)), ["tmux", "switch-client", "-t", "=pud-x-1:"]);
    }

    #[test]
    fn remote_attach_has_t_before_the_separator() {
        let m = machine(Some("me@srv"));
        for (ro, want) in [(false, "tmux 'attach' '-t' '=pud-x-1:'"), (true, "tmux 'attach' '-r' '-t' '=pud-x-1:'")] {
            // Inside a local tmux makes no difference to a remote attach.
            let a = argv(&command(&m, "pud-x-1", ro, true));
            assert_eq!(a[0], "ssh");
            let sep = a.iter().position(|x| x == "--").unwrap();
            assert!(a[..sep].contains(&"-t".to_string()), "{a:?}");
            assert_eq!(a[sep..], ["--", "me@srv", &ssh::path(&m), want]);
            assert!(!a.iter().any(|x| x.contains("BatchMode") || x.contains("ControlMaster=auto")), "{a:?}");
        }
    }

    fn sess(id: &str, name: &str, tmux: &str, cwd: &str) -> (String, Session) {
        ("m".into(), Session { session_id: id.into(), name: name.into(), tmux: tmux.into(), cwd: cwd.into(), ..Default::default() })
    }

    fn pool() -> Vec<(String, Session)> {
        vec![
            sess("aaa", "fix-ls", "pud-demo-1:@1.%2", "/home/x/r/demo"),
            sess("bbb", "fix-read", "pud-demo-2:@1.%3", "/home/x/r/demo"),
            sess("ccc", "other", "main:@1.%5", "/home/x/r/widget"),
        ]
    }

    #[test]
    fn resolves_exact_names_like_read() {
        let all = pool();
        assert_eq!(resolve(&all, "fix-ls", &[]).unwrap().1.session_id, "aaa");
        assert_eq!(resolve(&all, "pud-demo-2", &[]).unwrap().1.session_id, "bbb");
        assert_eq!(resolve(&all, "ccc", &[]).unwrap().1.session_id, "ccc");
    }

    #[test]
    fn resolves_a_unique_prefix_of_name_tmux_or_directory() {
        let all = pool();
        assert_eq!(resolve(&all, "fix-r", &[]).unwrap().1.session_id, "bbb");
        assert_eq!(resolve(&all, "pud-demo-2", &[]).unwrap().1.session_id, "bbb");
        assert_eq!(resolve(&all, "mai", &[]).unwrap().1.session_id, "ccc");
        assert_eq!(resolve(&all, "wid", &[]).unwrap().1.session_id, "ccc");
        assert_eq!(resolve(&all, "m:fix-r", &[]).unwrap().1.session_id, "bbb");
    }

    #[test]
    fn refuses_an_ambiguous_or_unknown_name_in_one_line() {
        let all = pool();
        let e = resolve(&all, "fix", &[]).unwrap_err();
        assert_eq!(e, "fix matches m:fix-ls, m:fix-read; use one of these names");
        let e = resolve(&all, "dem", &[]).unwrap_err();
        assert!(e.contains("m:fix-ls") && e.contains("m:fix-read") && !e.contains('\n'), "{e}");
        assert!(resolve(&all, "nope", &[]).unwrap_err().starts_with("no session matches nope"));
        assert!(resolve(&all, "", &[]).is_err());
    }
}
