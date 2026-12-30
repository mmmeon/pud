//! Sessions from every harness: claude, claudejail, pi-run, opencode, and any other agent
//! process, joined from the facts the probe prints.
//!
//! - **claude:** a session file in one of the machine's Claude config dirs whose pid runs here.
//! - **claudejail:** a session file whose `pidDomain` names another pid namespace
//!   (`…pid:[<inode>]`). It is live when a host process sits in that namespace (`nsproc=` lines,
//!   from `/proc/<p>/ns/pid`) with the file's pid as the last field of its `NSpid`; the row then
//!   carries the host pid, and the file's pid as `ns_pid`.
//! - **pi-run:** a run directory under `pi-run/runs/<id>-<agent>/` whose systemd scope
//!   (`pi-run-<id>-<n>.scope`) still holds a process. The row shows the agent, the repo, the
//!   age and the task's first line, never the task in full. Status is busy: `pi -p` takes no input.
//! - **Agent processes:** opencode, and any process named claude, pi, opencode, codex, gemini,
//!   goose or aider that nothing above claimed (not one of theirs, nor a wrapper around one).
//!   Status unknown. opencode's row takes its session title when the probe could read one.
//! - **tmux panes:** a pane holding none of the rows above is named from its foreground process
//!   by `agent::kind_of` (Heeler's rule); a known agent there is a row, status unknown. A pane
//!   holding a row gives it its tmux target when it had none. A `pud-` tmux session with no row at
//!   all gets one, status unknown, so that the name `pud start` printed finds it.
//!
//! `pud start --agent` sets `@pud_agent` on a tmux session; rows in that session carry it.

use crate::agent;
use crate::session::Session;

/// Process names that show up even when no source claims them.
pub const FALLBACK: &[&str] = &["claude", "pi", "opencode", "codex", "gemini", "goose", "aider"];

/// A process in another pid namespace: host pid, namespace inode, pid inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct NsProc {
    pub pid: u32,
    pub ns: u64,
    pub ns_pid: u32,
}

/// A pi-run run directory whose scope is live.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PiRun {
    /// `<id>-<agent>`, the directory's name.
    pub dir: String,
    /// Seconds since the epoch, from task.md.
    pub started: u64,
    /// The working directory of the pi-run process.
    pub cwd: String,
    /// `repo` from meta.json, written once the run ends.
    pub repo: String,
    pub first_line: String,
}

impl PiRun {
    /// (run id, agent) from `<yyyymmdd>-<hhmmss>-<hex>-<agent>`.
    pub fn split(&self) -> (&str, &str) {
        let mut cut = 0;
        for _ in 0..3 {
            match self.dir[cut..].find('-') {
                Some(i) => cut += i + 1,
                None => return (&self.dir, ""),
            }
        }
        (&self.dir[..cut - 1], &self.dir[cut..])
    }
}

/// A process the probe's name filter let through.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentProc {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    pub cwd: String,
    /// opencode's session title for the cwd, when sqlite3 could read one.
    pub title: String,
    pub argv: Vec<String>,
}

/// A tmux pane and its foreground process.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pane {
    /// `session:@window.%pane`, as a session file's `tmux` field.
    pub target: String,
    pub pane_pid: u32,
    pub cwd: String,
    /// The foreground process group's leader (`tpgid`).
    pub fg: u32,
    pub fg_comm: String,
    pub fg_argv: Vec<String>,
}

/// What the probe saw, before it is joined.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    pub jails: Vec<Session>,
    pub nsprocs: Vec<NsProc>,
    /// (pid, run id) for each process in a `pi-run-<id>-<n>.scope`.
    pub scopes: Vec<(u32, String)>,
    pub runs: Vec<PiRun>,
    pub procs: Vec<AgentProc>,
    pub panes: Vec<Pane>,
    /// (tmux session, `@pud_harness`, `@pud_agent`).
    pub options: Vec<(String, String, String)>,
    /// (pid, ppid) of every process.
    pub tree: Vec<(u32, u32)>,
}

/// Arguments as the probe sends them: `\x1f` between words (from `/proc/<p>/cmdline`, with
/// newlines as `\x1e`), else one line of `ps` args split at spaces.
pub fn split_argv(s: &str) -> Vec<String> {
    if s.contains('\x1f') {
        s.split('\x1f').map(|w| w.replace('\x1e', "\n")).filter(|w| !w.is_empty()).collect()
    } else {
        s.split(' ').filter(|w| !w.is_empty()).map(String::from).collect()
    }
}

/// `nsproc=<host pid> <ns inode> <ns pid>`.
pub fn parse_nsproc(v: &str) -> Option<NsProc> {
    let mut w = v.split_whitespace();
    Some(NsProc { pid: w.next()?.parse().ok()?, ns: w.next()?.parse().ok()?, ns_pid: w.next()?.parse().ok()? })
}

/// `piscope=<pid> <run id>`.
pub fn parse_scope(v: &str) -> Option<(u32, String)> {
    let (pid, id) = v.split_once(' ')?;
    Some((pid.parse().ok()?, id.trim().to_string()))
}

/// `pirun=<dir>\t<started>\t<cwd>\t<repo>\t<first line>`.
pub fn parse_run(v: &str) -> Option<PiRun> {
    let f: Vec<&str> = v.splitn(5, '\t').collect();
    let [dir, started, cwd, repo, line] = f.as_slice() else { return None };
    Some(PiRun {
        dir: dir.to_string(),
        started: started.parse().unwrap_or(0),
        cwd: cwd.to_string(),
        repo: repo.to_string(),
        first_line: line.trim().to_string(),
    })
}

/// `agentproc=<pid> <ppid>\t<comm>\t<cwd>\t<title>\t<argv>`.
pub fn parse_proc(v: &str) -> Option<AgentProc> {
    let f: Vec<&str> = v.splitn(5, '\t').collect();
    let [ids, comm, cwd, title, argv] = f.as_slice() else { return None };
    let (pid, ppid) = ids.split_once(' ')?;
    Some(AgentProc {
        pid: pid.parse().ok()?,
        ppid: ppid.trim().parse().ok()?,
        comm: comm.to_string(),
        cwd: cwd.to_string(),
        title: title.to_string(),
        argv: split_argv(argv),
    })
}

/// `pane=<target>\t<pane pid>\t<cwd>\t<fg pid>\t<fg comm>\t<fg argv>`.
pub fn parse_pane(v: &str) -> Option<Pane> {
    let f: Vec<&str> = v.splitn(6, '\t').collect();
    let [target, pane_pid, cwd, fg, comm, argv] = f.as_slice() else { return None };
    Some(Pane {
        target: target.to_string(),
        pane_pid: pane_pid.parse().ok()?,
        cwd: cwd.to_string(),
        fg: fg.parse().ok()?,
        fg_comm: comm.to_string(),
        fg_argv: split_argv(argv),
    })
}

/// `agent=<tmux session>\t<@pud_harness>\t<@pud_agent>`; none when both are empty.
pub fn parse_option(v: &str) -> Option<(String, String, String)> {
    let f: Vec<&str> = v.splitn(3, '\t').collect();
    let [name, harness, agent] = f.as_slice() else { return None };
    let (h, a) = (harness.trim(), agent.trim());
    if h.is_empty() && a.is_empty() {
        return None;
    }
    Some((name.to_string(), h.to_string(), a.to_string()))
}

/// The inode in a session file's `pidDomain`, `…pid:[<inode>]`.
pub fn domain_inode(domain: &str) -> Option<u64> {
    domain.strip_suffix(']')?.rsplit_once("pid:[")?.1.parse().ok()
}

struct Tree<'a>(&'a [(u32, u32)]);

impl Tree<'_> {
    fn parent(&self, pid: u32) -> Option<u32> {
        self.0.iter().find(|(p, _)| *p == pid).map(|(_, pp)| *pp).filter(|pp| *pp != pid && *pp != 0)
    }

    /// Whether `a` is `pid` or one of its ancestors.
    fn holds(&self, a: u32, pid: u32) -> bool {
        let mut cur = Some(pid);
        for _ in 0..256 {
            match cur {
                Some(p) if p == a => return true,
                Some(p) => cur = self.parent(p),
                None => return false,
            }
        }
        false
    }
}

/// Joins `facts` into the machine's rows. Matched claudejail sessions join `list` (they have a
/// session file and a status); every other harness's row is returned.
pub fn assemble(list: &mut Vec<Session>, facts: &Facts) -> Vec<Session> {
    let tree = Tree(&facts.tree);

    for j in &facts.jails {
        let Some(ns) = j.pid_ns else { continue };
        let Some(host) = facts.nsprocs.iter().find(|p| p.ns == ns && p.ns_pid == j.pid) else { continue };
        if list.iter().any(|s| s.pid == host.pid) {
            continue;
        }
        let mut s = j.clone();
        s.ns_pid = Some(j.pid);
        s.pid = host.pid;
        s.harness = "claudejail".into();
        list.push(s);
    }

    let mut others: Vec<Session> = vec![];
    for run in &facts.runs {
        let (id, name) = run.split();
        let Some(pid) = facts.scopes.iter().filter(|(_, i)| i == id).map(|(p, _)| *p).min() else { continue };
        others.push(Session {
            pid,
            cwd: if run.repo.is_empty() { run.cwd.clone() } else { run.repo.clone() },
            name: run.first_line.chars().take(80).collect(),
            status: "busy".into(),
            status_updated_at: run.started * 1000,
            started_at: run.started * 1000,
            harness: "pi-run".into(),
            agent: name.to_string(),
            ..Default::default()
        });
    }

    // A process is claimed when it is a row's process, inside one, or a wrapper around one.
    let mut roots: Vec<u32> = list.iter().chain(&others).map(|s| s.pid).collect();
    roots.extend(facts.scopes.iter().map(|(p, _)| *p));
    let claimed = |roots: &[u32], pid: u32| roots.iter().any(|&r| tree.holds(r, pid) || tree.holds(pid, r));

    let candidates: Vec<(&AgentProc, String)> = facts
        .procs
        .iter()
        .filter_map(|p| agent::kind_of(&p.comm, &p.argv).filter(|k| FALLBACK.contains(&k.as_str())).map(|k| (p, k)))
        .collect();
    for (p, kind) in &candidates {
        if claimed(&roots, p.pid) {
            continue;
        }
        // Only the outermost of a nest: `npx claude` and the claude under it are one row.
        if candidates.iter().any(|(q, _)| q.pid != p.pid && tree.holds(q.pid, p.pid)) {
            continue;
        }
        others.push(Session {
            pid: p.pid,
            cwd: p.cwd.clone(),
            name: p.title.clone(),
            status: "unknown".into(),
            harness: kind.clone(),
            ..Default::default()
        });
        roots.push(p.pid);
    }

    for pane in &facts.panes {
        let holder = list.iter_mut().chain(others.iter_mut()).find(|s| tree.holds(pane.pane_pid, s.pid) || s.pid == pane.fg);
        if let Some(s) = holder {
            if s.tmux.is_empty() {
                s.tmux = pane.target.clone();
            }
            continue;
        }
        let Some(kind) = agent::kind_of(&pane.fg_comm, &pane.fg_argv) else { continue };
        others.push(Session {
            pid: pane.fg,
            cwd: pane.cwd.clone(),
            status: "unknown".into(),
            harness: kind,
            tmux: pane.target.clone(),
            ..Default::default()
        });
    }

    // A session pud started is a row by its tmux name whatever it shows now, such as a program this
    // module does not know: `pud start` printed that name.
    for pane in facts.panes.iter().filter(|p| p.target.starts_with("pud-")) {
        let of = |target: &str| target.split(':').next().unwrap_or("").to_string();
        let name = of(&pane.target);
        if list.iter().chain(&others).any(|s| of(&s.tmux) == name) {
            continue;
        }
        others.push(Session {
            pid: pane.fg,
            cwd: pane.cwd.clone(),
            status: "unknown".into(),
            // Not `@pud_harness`: that is what was started, which this pane no longer shows.
            harness: "unknown".into(),
            tmux: pane.target.clone(),
            ..Default::default()
        });
    }

    for s in list.iter_mut().chain(others.iter_mut()) {
        let name = s.tmux.split(':').next().unwrap_or("");
        if let Some((_, _, a)) = facts.options.iter().find(|(n, _, _)| !name.is_empty() && n == name)
            && s.agent.is_empty()
        {
            s.agent = a.clone();
        }
    }
    others
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jail(pid: u32, domain: &str, tmux: &str) -> Session {
        let text = format!("{{\"pid\":{pid},\"sessionId\":\"j-{pid}\",\"cwd\":\"/w/jailed\",\"pidDomain\":\"{domain}\",\"status\":\"idle\",\"tmux\":\"{tmux}\"}}");
        Session::parse(&text).unwrap()
    }

    #[test]
    fn reads_the_namespace_inode() {
        assert_eq!(domain_inode("linux:bcb92803:pid:[4026531836]"), Some(4026531836));
        assert_eq!(domain_inode("pid:[7]"), Some(7));
        assert_eq!(domain_inode("linux:x"), None);
        assert_eq!(jail(2, "linux:b:pid:[4026532999]", "").pid_ns, Some(4026532999));
    }

    #[test]
    fn a_jail_session_is_live_by_namespace_and_nspid() {
        // Two jails share pid 2 inside; only the one in namespace 99 holds this file's.
        let facts = Facts {
            jails: vec![jail(2, "linux:b:pid:[99]", "pud-x-1:@1.%3"), jail(5, "linux:b:pid:[99]", "")],
            nsprocs: vec![
                NsProc { pid: 7001, ns: 98, ns_pid: 2 },
                NsProc { pid: 7002, ns: 99, ns_pid: 1 },
                NsProc { pid: 7003, ns: 99, ns_pid: 2 },
            ],
            ..Default::default()
        };
        let mut list = vec![];
        let others = assemble(&mut list, &facts);
        assert!(others.is_empty());
        assert_eq!(list.len(), 1, "pid 5 has no process: not live");
        assert_eq!((list[0].pid, list[0].ns_pid, list[0].harness.as_str()), (7003, Some(2), "claudejail"));
        assert_eq!(list[0].tmux, "pud-x-1:@1.%3");
    }

    #[test]
    fn a_pi_run_is_live_while_its_scope_holds_a_process() {
        let facts = Facts {
            scopes: vec![(812, "20261211-101500-ab12cd".into()), (800, "20261211-101500-ab12cd".into())],
            runs: vec![
                parse_run("20261211-101500-ab12cd-review-free\t1797000000\t/home/u/r/demo\t\tReview the parser\t(tabs kept)").unwrap(),
                parse_run("20261211-090000-ffffff-general-free\t1796990000\t/home/u/r/other\t\tgone").unwrap(),
            ],
            procs: vec![
                // pi inside the scope: claimed, not a fallback row.
                parse_proc("830 812\tpi\t/work\t\tpi\x1f-p\x1f--mode\x1fjson\x1f").unwrap(),
            ],
            panes: vec![parse_pane("pud-demo-2:@2.%4\t700\t/home/u/r/demo\t760\tpython3\t/usr/bin/python3\x1f/home/u/.local/bin/pi-run\x1f-C\x1f/home/u/r/demo\x1freview-free\x1f").unwrap()],
            options: vec![("pud-demo-2".into(), "pi-run".into(), "review-free".into())],
            tree: vec![(700, 1), (760, 700), (800, 760), (812, 800), (830, 812)],
            ..Default::default()
        };
        let mut list = vec![];
        let others = assemble(&mut list, &facts);
        assert_eq!(others.len(), 1, "{others:?}");
        let r = &others[0];
        assert_eq!((r.harness.as_str(), r.agent.as_str(), r.pid), ("pi-run", "review-free", 800));
        assert_eq!((r.cwd.as_str(), r.status.as_str(), r.status_updated_at), ("/home/u/r/demo", "busy", 1_797_000_000_000));
        assert_eq!(r.name, "Review the parser\t(tabs kept)");
        assert_eq!(r.tmux, "pud-demo-2:@2.%4");
        assert_eq!(r.repo(), "demo");
    }

    #[test]
    fn splits_a_run_dir() {
        let r = PiRun { dir: "20261204-122549-35771e-general-free".into(), ..Default::default() };
        assert_eq!(r.split(), ("20261204-122549-35771e", "general-free"));
    }

    #[test]
    fn unclaimed_agent_processes_fall_back_to_their_name() {
        let claude = Session::parse(r#"{"pid":100,"sessionId":"c","status":"busy","tmux":"main:@1.%1"}"#).unwrap();
        let facts = Facts {
            procs: vec![
                // claude's own child named claude: claimed by the session.
                parse_proc("101 100\tclaude\t/w\t\tclaude\x1f--child\x1f").unwrap(),
                // npx wrapping codex: one row, the outer one.
                parse_proc("200 1\tnode\t/w/c\t\tnpm exec @openai/codex\x1f").unwrap(),
                parse_proc("201 200\tcodex\t/w/c\t\t/opt/bin/codex\x1f").unwrap(),
                parse_proc("300 1\topencode\t/w/o\tFix the tests\topencode\x1f").unwrap(),
                // ps args without cmdline (fake ps): split at spaces.
                parse_proc("400 1\t\t/w/g\t\tgoose session start").unwrap(),
                // Not an agent: a path that only mentions one.
                parse_proc("500 1\tbash\t/w\t\t/bin/bash\x1f/home/u/src/claude/setup.sh\x1f").unwrap(),
            ],
            panes: vec![
                parse_pane("main:@1.%1\t90\t/w\t100\tclaude\tclaude\x1f").unwrap(),
                parse_pane("o:@3.%9\t290\t/w/o\t300\topencode\topencode\x1f").unwrap(),
                // A pane whose foreground is a known agent with no other source: amp.
                parse_pane("amp:@4.%10\t390\t/w/a\t391\tnode\tnode\x1f/opt/bin/amp.js\x1f").unwrap(),
                parse_pane("sh:@5.%11\t490\t/w\t490\tzsh\t-zsh\x1f").unwrap(),
            ],
            tree: vec![(90, 1), (100, 90), (101, 100), (200, 1), (201, 200), (290, 1), (300, 290), (390, 1), (391, 390), (400, 1), (500, 1)],
            ..Default::default()
        };
        let mut list = vec![claude];
        let others = assemble(&mut list, &facts);
        let rows: Vec<(u32, &str, &str, &str)> = others.iter().map(|s| (s.pid, s.harness.as_str(), s.status.as_str(), s.tmux.as_str())).collect();
        assert_eq!(
            rows,
            [(200, "codex", "unknown", ""), (300, "opencode", "unknown", "o:@3.%9"), (400, "goose", "unknown", ""), (391, "amp", "unknown", "amp:@4.%10")]
        );
        assert_eq!(others[1].name, "Fix the tests");
        assert_eq!(others[1].cwd, "/w/o");
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn options_name_the_agent() {
        assert_eq!(parse_option("pud-r-1\tclaude\treviewer"), Some(("pud-r-1".into(), "claude".into(), "reviewer".into())));
        assert_eq!(parse_option("main\t\t"), None);
        let s = Session::parse(r#"{"pid":1,"tmux":"pud-r-1:@1.%1"}"#).unwrap();
        let mut list = vec![s];
        let facts = Facts { options: vec![("pud-r-1".into(), "claude".into(), "reviewer".into())], ..Default::default() };
        assemble(&mut list, &facts);
        assert_eq!(list[0].agent, "reviewer");
    }
}
