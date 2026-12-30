//! What runs under each session: its subagents, and the processes it started, grouped.
//!
//! **Subagents** come from `<claude dir>/projects/<project>/<session id>/subagents/agent-*.meta.json`,
//! which the probe prints as `sub=` lines when asked (`probe::run_tree`). These files are Claude
//! Code internals, not a documented format: a file that does not parse, or has neither
//! `agentType` nor `description`, is skipped, and a Claude Code update may change or drop them.
//! A file without `"finished":true` is a running subagent, unless it says `"stoppedByUser":true` or its transcript was quiet for half an hour: a session
//! that died leaves such files, and one resumed under its id would seem to run them. The model is `pickedEffortModel`
//! (what it ran on), else `model`.
//!
//! **Processes** come from the probe's `kid=` lines: every process under an agent process, with
//! the probe itself, its descendants and its ancestors left out (`pud ls` run from inside a
//! session would otherwise be that session's own background shell). Each child of the session's
//! process is a *unit* (one Bash call, one MCP server, one dev server) with everything under it.
//! A unit is classed by what it holds: a browser or build (by `heavy::classify`),
//! else a server (a process with a listening TCP socket), else other. Units of the same class and
//! command are one group, with count, total RSS and the longest runtime.
//!
//! **Background shells:** a unit started by Claude's Bash tool (its args name Claude's
//! `shell-snapshots/snapshot-` file; the probe marks it `s`) is a shell. A session whose file
//! says idle while it has one is not done: `busy_reason` gives "background shell: <command>".

use crate::heavy;
use crate::session::Json;

/// One process under an agent process, from a `kid=` line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Kid {
    pub pid: u32,
    pub ppid: u32,
    pub rss_kb: u64,
    /// Seconds since it started.
    pub secs: u64,
    /// CPU time it and its ended children took, in ticks (1/100 s); `None` where nobody could say.
    pub cpu: Option<u64>,
    /// When it started, in ticks since the machine did, or 0: with the pid it names a process for good.
    pub start: u64,
    /// Started by Claude's Bash tool (`s` flag).
    pub shell: bool,
    /// Holds a listening TCP socket (`l` flag).
    pub listen: bool,
    /// As `ps` gave them; for a shell, the program and then `&& eval '<command>'…`.
    pub args: String,
}

/// `kid=<pid> <ppid> <rss_kb> <secs> <flags> <args>`; flags are `-`, or letters `s` and `l`.
pub fn parse_kid(v: &str) -> Option<Kid> {
    let mut w = v.trim_start().splitn(6, ' ');
    let mut num = || w.next().and_then(|x| x.parse::<u64>().ok());
    let (pid, ppid, rss_kb, secs) = (num()? as u32, num()? as u32, num()?, num()?);
    let flags = w.next()?;
    let args = w.next().unwrap_or("").trim().to_string();
    Some(Kid { pid, ppid, rss_kb, secs, cpu: None, start: 0, shell: flags.contains('s'), listen: flags.contains('l'), args })
}

/// A subagent of a session, from its meta.json.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Subagent {
    /// The file's `agent-<id>` name.
    pub id: String,
    /// The agent's name (`general-opus-medium`), empty when the file has none.
    pub agent_type: String,
    pub description: String,
    /// What it ran on: `pickedEffortModel`, else `model`.
    pub model: String,
    pub finished: bool,
    /// The subagent that started it, as an `id`; empty when the session did.
    pub parent: String,
    /// When it got its task and when its transcript was last written (ms); `None` where the probe could not say.
    pub started_at: Option<u64>,
    pub updated_at: Option<u64>,
}

/// `sub=<session id>\t<agent-id>\t<meta.json on one line>`: (session id, subagent), or none for
/// a line or file of a shape not known.
pub fn parse_sub(v: &str) -> Option<(String, Subagent)> {
    let mut f = v.splitn(3, '\t');
    let (sid, id, text) = (f.next()?.trim(), f.next()?.trim(), f.next()?);
    if sid.is_empty() {
        return None;
    }
    let Ok(Json::Obj(fields)) = Json::parse(text) else { return None };
    // Marked by the probe: nobody wrote its transcript for half an hour.
    let (id, quiet) = id.strip_suffix(" quiet").map_or((id, false), |id| (id, true));
    let mut s = Subagent { id: id.to_string(), ..Default::default() };
    let mut model = String::new();
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("agentType", Json::Str(v)) => s.agent_type = v,
            ("description", Json::Str(v)) => s.description = v.replace(['\n', '\t'], " "),
            ("pickedEffortModel", Json::Str(v)) => s.model = v,
            ("model", Json::Str(v)) => model = v,
            ("parentAgentId", Json::Str(v)) if !v.is_empty() => s.parent = format!("agent-{v}"),
            // One that was stopped does not always say finished.
            ("finished" | "stoppedByUser", Json::Bool(b)) => s.finished |= b,
            _ => {}
        }
    }
    s.finished |= quiet;
    if s.model.is_empty() {
        s.model = model;
    }
    if s.agent_type.is_empty() && s.description.is_empty() {
        return None;
    }
    Some((sid.to_string(), s))
}

/// `2 agents`, empty when none run.
pub fn agents(n: u32) -> String {
    match n {
        0 => String::new(),
        1 => "1 agent".into(),
        n => format!("{n} agents"),
    }
}

/// Puts the time in `subt=<session id>\t<agent-id>\tstart|wrote\t<when>` on its subagent, which comes before it. The first counts: later ones are of another copy.
pub fn sub_time(subs: &mut [(String, Subagent)], v: &str) {
    let f: Vec<&str> = v.split('\t').collect();
    let [sid, id, what, when] = f[..] else { return };
    let id = id.trim_end_matches(".jsonl");
    let Some((_, s)) = subs.iter_mut().find(|(i, s)| i == sid && s.id == id) else { return };
    match what {
        // With the thousandths: several are often started in one second.
        "start" if s.started_at.is_none() => s.started_at = when.get(..19).and_then(|t| crate::events::since(t, 0)).map(|t| t + when.get(20..23).and_then(|ms| ms.parse().ok()).unwrap_or(0)),
        "wrote" if s.updated_at.is_none() => s.updated_at = when.trim().parse::<u64>().ok().and_then(|t| t.checked_mul(1000)),
        _ => {}
    }
}

/// What a group of processes is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Browser,
    Build,
    Server,
    Other,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Browser => "browser",
            Kind::Build => "build",
            Kind::Server => "server",
            Kind::Other => "other",
        }
    }
}

/// Units of one kind and command under a session.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub kind: Kind,
    /// The command: a shell's, else the unit's program and arguments, shortened.
    pub command: String,
    /// How many units.
    pub count: u32,
    /// The most common program inside, other than the command's own, when it runs more than once:
    /// (`rustc`, 6).
    pub inner: Option<(String, u32)>,
    pub processes: u32,
    pub rss_kb: u64,
    /// The longest runtime of a unit, in seconds.
    pub secs: u64,
    /// Started by Claude's Bash tool.
    pub shell: bool,
}

const COMMAND_CHARS: usize = 60;

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The command a Bash-tool shell runs, from `… && eval '<command>' < /dev/null && pwd -P …`.
pub fn shell_command(args: &str) -> Option<String> {
    let start = args.find("&& eval '")? + "&& eval '".len();
    let rest = &args[start..];
    let end = rest.rfind("' < /dev/null").or_else(|| rest.rfind('\'')).unwrap_or(rest.len());
    let cmd = rest[..end].replace("'\"'\"'", "'");
    let cmd = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if cmd.is_empty() { None } else { Some(cmd) }
}

fn short(s: &str) -> String {
    if s.chars().count() <= COMMAND_CHARS {
        return s.to_string();
    }
    let cut: String = s.chars().take(COMMAND_CHARS - 3).collect();
    format!("{}...", cut.trim_end())
}

/// A program's command as shown: its file name, then its arguments.
fn plain(args: &str) -> String {
    let mut w = args.split_whitespace();
    let first = w.next().map(file_name).unwrap_or("");
    std::iter::once(first).chain(w).collect::<Vec<_>>().join(" ")
}

/// The processes under `root`, each with the child of `root` it sits under (its unit).
fn units(root: u32, kids: &[Kid]) -> Vec<(u32, &Kid)> {
    let index: std::collections::HashMap<u32, &Kid> = kids.iter().map(|k| (k.pid, k)).collect();
    let mut out = vec![];
    for k in kids {
        let mut at = k;
        let mut hops = 0;
        let unit = loop {
            if at.ppid == root {
                break Some(at.pid);
            }
            match index.get(&at.ppid) {
                Some(p) if hops < 64 && p.pid != k.pid => {
                    at = p;
                    hops += 1;
                }
                _ => break None,
            }
        };
        if let Some(u) = unit {
            out.push((u, k));
        }
    }
    out
}

/// The groups of processes under `root` (a session's pid), most memory first.
pub fn groups(root: u32, kids: &[Kid]) -> Vec<Group> {
    let all = units(root, kids);
    let mut heads: Vec<u32> = all.iter().map(|(u, _)| *u).collect();
    heads.sort();
    heads.dedup();
    let mut out: Vec<Group> = vec![];
    for head in heads {
        let procs: Vec<&Kid> = all.iter().filter(|(u, _)| *u == head).map(|(_, k)| *k).collect();
        let Some(top) = procs.iter().find(|k| k.pid == head) else { continue };
        let words: Vec<Vec<&str>> = procs.iter().map(|k| k.args.split_whitespace().collect()).collect();
        let kinds: Vec<_> = words.iter().map(|w| heavy::classify(w)).collect();
        let launcher = kinds.iter().any(|k| matches!(k, Some((_, _, heavy::When::Launcher, _))));
        let counts = |class: heavy::Class| {
            kinds.iter().position(|k| {
                matches!(*k, Some((_, c, w, n)) if c == class && (n || (launcher && w == heavy::When::Automated)))
            })
        };
        let browser = counts(heavy::Class::Browser);
        let build = counts(heavy::Class::Build);
        let kind = if browser.is_some() {
            Kind::Browser
        } else if build.is_some() {
            Kind::Build
        } else if procs.iter().any(|k| k.listen) {
            Kind::Server
        } else {
            Kind::Other
        };
        // A shell's command names the unit, else the unit's own program and arguments.
        let shell = procs.iter().filter(|k| k.shell).find_map(|k| shell_command(&k.args));
        let command = short(&shell.clone().unwrap_or_else(|| plain(&top.args)));
        let own = command.split_whitespace().next().map(file_name).unwrap_or("").to_string();
        // The most common program inside, wrappers and shells left out.
        let mut tally: Vec<(String, u32)> = vec![];
        for k in procs.iter().filter(|k| !k.shell) {
            let name = file_name(k.args.split_whitespace().next().unwrap_or("")).to_string();
            if name.is_empty() || name == own || name.starts_with("--type") {
                continue;
            }
            match tally.iter_mut().find(|(n, _)| *n == name) {
                Some(t) => t.1 += 1,
                None => tally.push((name, 1)),
            }
        }
        let inner = tally.into_iter().filter(|(_, n)| *n > 1).max_by_key(|(_, n)| *n);
        let rss_kb: u64 = procs.iter().map(|k| k.rss_kb).sum();
        let is_shell = shell.is_some() || procs.iter().any(|k| k.shell);
        match out.iter_mut().find(|g| g.kind == kind && g.command == command) {
            Some(g) => {
                g.count += 1;
                g.processes += procs.len() as u32;
                g.rss_kb += rss_kb;
                g.secs = g.secs.max(top.secs);
                g.shell |= is_shell;
                if g.inner.as_ref().map(|i| i.1) < inner.as_ref().map(|i| i.1) {
                    g.inner = inner;
                }
            }
            None => out.push(Group {
                kind,
                command,
                count: 1,
                inner,
                processes: procs.len() as u32,
                rss_kb,
                secs: top.secs,
                shell: is_shell,
            }),
        }
    }
    out.sort_by(|a, b| b.rss_kb.cmp(&a.rss_kb).then(a.kind.cmp(&b.kind)).then(a.command.cmp(&b.command)));
    out
}

/// The units under `root` that Claude's Bash tool started, each with its processes: not the MCP servers.
pub fn shells(root: u32, kids: &[Kid]) -> Vec<(u32, Vec<&Kid>)> {
    let mut out: Vec<(u32, Vec<&Kid>)> = vec![];
    for (unit, k) in units(root, kids) {
        match out.iter_mut().find(|o| o.0 == unit) {
            Some(o) => o.1.push(k),
            None => out.push((unit, vec![k])),
        }
    }
    out.retain(|(_, k)| k.iter().any(|k| k.shell));
    out
}

/// Why a session whose turn has ended is not done: "background shell: <command>", from its groups.
pub fn busy_reason(groups: &[Group]) -> Option<String> {
    groups.iter().filter(|g| g.shell).max_by_key(|g| g.secs).map(|g| format!("background shell: {}", g.command))
}

/// `300 MB`, `1.8 GB`.
pub fn mem(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} MB", kb.div_ceil(1024))
    }
}

/// `build cargo test (rustc x6) 1.8 GB 40s`, one line of `pud ls --tree`.
pub fn group_line(g: &Group) -> String {
    let times = if g.count > 1 { format!(" x{}", g.count) } else { String::new() };
    let inner = g.inner.as_ref().map(|(n, k)| format!(" ({n} x{k})")).unwrap_or_default();
    format!("{} {}{times}{inner} {} {}", g.kind.word(), g.command, mem(g.rss_kb), crate::session::age(g.secs * 1000))
}

/// `agent general-opus-medium opus-5-5: pud task #14`, with ` (finished)` for a finished one.
pub fn sub_line(s: &Subagent) -> String {
    let who = if s.agent_type.is_empty() { "-" } else { s.agent_type.as_str() };
    let model = s.model.strip_prefix("claude-").unwrap_or(&s.model);
    let model = if model.is_empty() { String::new() } else { format!(" {model}") };
    let desc = if s.description.is_empty() { String::new() } else { format!(": {}", short(&s.description)) };
    let done = if s.finished { " (finished)" } else { "" };
    format!("agent {who}{model}{desc}{done}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: &str = "/bin/zsh -c && eval 'cd /r/x && cargo test 2>&1 | tail -'\"'\"'5'\"'\"'' < /dev/null && pwd -P >| /tmp/claude-1000/cwd-ab12";

    #[test]
    fn reads_a_bash_tool_shells_command() {
        assert_eq!(shell_command(SHELL).as_deref(), Some("cd /r/x && cargo test 2>&1 | tail -'5'"));
        assert_eq!(shell_command("/bin/zsh -c 'eval' 'case x'"), None);
    }

    #[test]
    fn reads_kid_lines() {
        let k = parse_kid("601 600 900000 40 - rustc --crate-name pud").unwrap();
        assert_eq!((k.pid, k.ppid, k.rss_kb, k.secs, k.shell, k.listen, k.args.as_str()), (601, 600, 900000, 40, false, false, "rustc --crate-name pud"));
        let k = parse_kid("7 6 10 1 sl node x").unwrap();
        assert!(k.shell && k.listen);
        assert_eq!(parse_kid("7 6 10 - node"), None);
        assert_eq!(parse_kid("x"), None);
    }

    #[test]
    fn reads_subagent_meta_files_and_skips_unknown_shapes() {
        let running = "s1\tagent-a1\t{\"agentType\":\"general-opus-medium\",\"isBuiltIn\":false,\"description\":\"pud task #14\",\"requestShape\":\"background\",\"model\":\"claude-sonnet-5-5\",\"pickedEffortModel\":\"claude-opus-5-5\"}";
        let (sid, s) = parse_sub(running).unwrap();
        assert_eq!((sid.as_str(), s.id.as_str(), s.agent_type.as_str(), s.model.as_str(), s.finished), ("s1", "agent-a1", "general-opus-medium", "claude-opus-5-5", false));
        assert_eq!(sub_line(&s), "agent general-opus-medium opus-5-5: pud task #14");
        let finished = "s1\tagent-a2\t{\"agentType\":\"general\",\"description\":\"look it up\",\"model\":\"claude-sonnet-5-5\",\"finished\":true}";
        let (_, s) = parse_sub(finished).unwrap();
        assert!(s.finished);
        let stopped = "s1\tagent-a4\t{\"agentType\":\"general\",\"finished\":false,\"stoppedByUser\":true}";
        assert!(parse_sub(stopped).unwrap().1.finished);
        let left = "s1\tagent-a3 quiet\t{\"agentType\":\"general\",\"description\":\"x\"}";
        assert_eq!(parse_sub(left).map(|(_, s)| (s.id, s.finished)), Some(("agent-a3".into(), true)));
        assert_eq!(sub_line(&s), "agent general sonnet-5-5: look it up (finished)");
        // Malformed JSON, an object of another shape, a list, no session id.
        assert_eq!(parse_sub("s1\tagent-a3\t{\"agentType\":"), None);
        assert_eq!(parse_sub("s1\tagent-a4\t{\"something\":\"else\"}"), None);
        assert_eq!(parse_sub("s1\tagent-a5\t[1,2]"), None);
        assert_eq!(parse_sub("\tagent-a6\t{\"agentType\":\"x\"}"), None);
        assert_eq!(parse_sub("no tabs"), None);
    }

    /// A fake snapshot of the processes under session 100 (and one under 200).
    fn snapshot() -> Vec<Kid> {
        let lines = format!(
            "\
300 100 4000 40 s /usr/bin/bwrap --new-session {SHELL}
301 300 1000 40 s /usr/bin/apply-seccomp /bin/zsh -c {SHELL}
302 301 3000 40 s {SHELL}
303 302 50000 39 - cargo test
304 303 600000 30 - rustc --crate-name a
305 303 600000 30 - rustc --crate-name b
306 303 600000 20 - rustc --crate-name c
310 100 80000 3600 - node /home/u/.npm/mcp-server.js --stdio
320 100 120000 600 l node /r/app/node_modules/.bin/vite --port 5173
321 320 20000 600 - /r/app/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21.5 --ping
330 100 30000 100 - agent-browser open http://localhost:5173
331 330 400000 100 - /usr/lib/chromium/chromium --user-data-dir=/tmp/ab
332 331 200000 100 - --type=
340 100 80000 3000 - node /home/u/.npm/mcp-server.js --stdio
400 200 1000 5 s /bin/zsh -c && eval 'sleep 120' < /dev/null && pwd -P >| /tmp/x
"
        );
        lines.lines().filter_map(parse_kid).collect()
    }

    #[test]
    fn groups_a_sessions_processes_by_kind_and_command() {
        let kids = snapshot();
        let g = groups(100, &kids);
        let lines: Vec<String> = g.iter().map(group_line).collect();
        assert_eq!(
            lines,
            [
                "build cd /r/x && cargo test 2>&1 | tail -'5' (rustc x3) 1.8 GB 40s",
                "browser agent-browser open http://localhost:5173 616 MB 1m",
                "other node /home/u/.npm/mcp-server.js --stdio x2 157 MB 1h",
                "server node /r/app/node_modules/.bin/vite --port 5173 137 MB 10m",
            ]
        );
        assert!(g[0].shell && !g[1].shell);
        assert_eq!(g[0].processes, 7);
        assert_eq!(busy_reason(&g).as_deref(), Some("background shell: cd /r/x && cargo test 2>&1 | tail -'5'"));
        // The other session's shell is its own; a session with nothing under it has no groups.
        assert_eq!(busy_reason(&groups(200, &kids)).as_deref(), Some("background shell: sleep 120"));
        assert!(groups(999, &kids).is_empty());
        assert_eq!(busy_reason(&[]), None);
    }

    #[test]
    fn memory_reads_short() {
        assert_eq!([mem(1), mem(300 * 1024), mem(1_887_437)], ["1 MB", "300 MB", "1.8 GB"]);
    }
}
