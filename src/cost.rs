//! What work took before, so that the room check can say more than a fixed guess: the memory and time of past
//! `pud run`s (`runs`), and the memory of sessions, both by repo.
//!
//! `$XDG_STATE_HOME/pud/session-costs` has a line per session pud has looked at, tab-separated: its id, machine,
//! repo, when it was first and last seen (s), and the most memory seen (MiB): it and what it started, except for
//! builds and browsers, which count as heavy jobs of their own. That is RSS, which counts shared pages in each
//! process and leaves out what is swapped; and it is only what a look caught. A hint, as `trend`'s is: not written, it is missing.

use crate::probe::Probe;
use crate::runs::{self, Entry};
use crate::snap;
use std::path::{Path, PathBuf};

/// The newest of a kind that an estimate looks at.
const LAST: usize = 10;
const KEEP_S: u64 = runs::KEEP_DAYS * 86400;
const KEEP_LINES: usize = 500;

/// What the last ones of a kind took: the most, or from three on the second most, so that one odd one does not
/// decide for all that come after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub mb: u64,
    /// "a cargo run of pud takes about 3.9 GB for 4m (5 seen)"
    pub text: String,
}

/// What is known of `repo` on a machine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Past {
    pub repo: String,
    pub session: Option<Seen>,
    pub build: Option<Seen>,
}

impl Past {
    pub fn of(&self, build: bool) -> Option<&Seen> {
        if build { self.build.as_ref() } else { self.session.as_ref() }
    }

    /// The history in words, also when there is none.
    pub fn text(&self, build: bool) -> String {
        let what = if build { "a build" } else { "a session" };
        self.of(build).map_or_else(|| format!("no history of {what} in {}", self.repo), |s| s.text.clone())
    }
}

/// The repo a directory on this machine belongs to: its main checkout's name, so that worktrees count together.
pub fn repo_here(dir: &Path) -> String {
    let top = snap::find(dir).ok().and_then(|c| c.common.parent().map(Path::to_path_buf));
    top.map_or_else(|| repo_named(&dir.to_string_lossy()), |t| t.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

/// The same from the path alone, for another machine, where a session in a subdirectory counts as a repo of that name: `x-wt/task-1` (5W's worktrees) and `x/.claude/worktrees/a` are `x`.
pub fn repo_named(cwd: &str) -> String {
    let parts: Vec<&str> = cwd.split('/').filter(|p| !p.is_empty()).collect();
    let claude = parts.iter().position(|p| *p == ".claude").filter(|i| *i > 0).map(|i| parts[i - 1]);
    let wt = parts.iter().rev().skip(1).find_map(|p| p.strip_suffix("-wt")).filter(|p| !p.is_empty());
    claude.or(wt).or(parts.last().copied()).unwrap_or("/").to_string()
}

/// See `Seen`.
fn usual<T: Copy>(last: &[T], mb: impl Fn(T) -> u64) -> Option<T> {
    let mut all = last.to_vec();
    all.sort_by_key(|t| std::cmp::Reverse(mb(*t)));
    all.get(usize::from(all.len() >= 3)).copied()
}

fn gb(mb: u64) -> String {
    format!("{:.1} GB", mb as f64 / 1024.0)
}

/// From the runs of `repo` that succeeded: those on `machine`, or else those anywhere.
fn build(entries: &[Entry], machine: &str, repo: &str) -> Option<Seen> {
    let all: Vec<&Entry> = entries.iter().filter(|e| e.repo == repo && e.peak_mb > 0 && e.code == 0).collect();
    let here: Vec<&Entry> = all.iter().filter(|e| e.machine == machine).copied().collect();
    let last = if here.is_empty() { all } else { here };
    let last = &last[last.len().saturating_sub(LAST)..];
    let top = usual(last, |e| e.peak_mb)?;
    let place = if top.machine == machine { String::new() } else { format!(" on {}", top.machine) };
    let kind = if top.kind.is_empty() { "run".to_string() } else { format!("{} run", top.kind) };
    Some(Seen { mb: top.peak_mb, text: format!("a {kind} of {repo} takes about {}{place} for {} ({} seen)", gb(top.peak_mb), crate::session::age(top.ran * 1000), last.len()) })
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: String,
    machine: String,
    repo: String,
    first: u64,
    last: u64,
    mb: u64,
}

fn parse(text: &str) -> Vec<Row> {
    let row = |l: &str| {
        let [id, machine, repo, first, last, mb] = l.split('\t').collect::<Vec<_>>()[..] else { return None };
        Some(Row { id: id.into(), machine: machine.into(), repo: repo.into(), first: first.parse().ok()?, last: last.parse().ok()?, mb: mb.parse().ok()? })
    };
    text.lines().filter_map(row).collect()
}

/// From the sessions in `repo`, wherever they ran: a session takes much the same on each machine.
fn session(rows: &[Row], repo: &str) -> Option<Seen> {
    let mut all: Vec<&Row> = rows.iter().filter(|r| r.repo == repo && r.mb > 0).collect();
    all.sort_by_key(|r| std::cmp::Reverse(r.last));
    all.truncate(LAST);
    let top = usual(&all, |r| r.mb)?;
    Some(Seen { mb: top.mb, text: format!("a session in {repo} takes about {} without its builds, seen over {} ({} seen)", gb(top.mb), crate::session::age((top.last - top.first.min(top.last)) * 1000), all.len()) })
}

fn path() -> PathBuf {
    crate::session::seen_path().with_file_name("session-costs")
}

/// `rows` with the sessions of this look, and whether that is worth writing down.
fn with(mut rows: Vec<Row>, machine: &str, seen: &[(String, String, u64)], now: u64) -> (Vec<Row>, bool) {
    let mut news = false;
    for (id, repo, mb) in seen {
        match rows.iter_mut().find(|r| r.id == *id && r.machine == machine) {
            Some(r) => {
                news |= *mb > r.mb + r.mb / 20 || now.saturating_sub(r.last) >= 300;
                (r.mb, r.last) = (r.mb.max(*mb), now);
            }
            None => {
                news = true;
                rows.push(Row { id: id.clone(), machine: machine.into(), repo: repo.clone(), first: now, last: now, mb: *mb });
            }
        }
    }
    rows.retain(|r| now.saturating_sub(r.last) <= KEEP_S);
    rows.sort_by_key(|r| r.last);
    let extra = rows.len().saturating_sub(KEEP_LINES);
    rows.drain(..extra);
    (rows, news)
}

/// Writes down what the sessions of `p` take now.
pub fn note(machine: &str, local: bool, p: &Probe, now_ms: u64) {
    let clean = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    let seen: Vec<(String, String, u64)> = p
        .list
        .iter()
        .filter(|s| !s.session_id.is_empty() && !s.cwd.is_empty())
        .filter_map(|s| {
            let kb = p.session_kb.iter().find(|(pid, _)| *pid == s.pid)?.1;
            let repo = if local { repo_here(Path::new(&s.cwd)) } else { repo_named(&s.cwd) };
            Some((clean(&s.session_id), clean(&repo), kb >> 10))
        })
        .collect();
    if seen.is_empty() {
        return;
    }
    let path = path();
    let (rows, news) = with(parse(&std::fs::read_to_string(&path).unwrap_or_default()), machine, &seen, now_ms / 1000);
    if news {
        let text: String = rows.iter().map(|r| format!("{}\t{}\t{}\t{}\t{}\t{}\n", r.id, r.machine, r.repo, r.first, r.last, r.mb)).collect();
        crate::trend::replace(&path, &text);
    }
}

/// What is known of `repo` on each of `machines`, put into its probe for `place`.
pub fn fill<'a>(probes: impl Iterator<Item = (&'a str, &'a mut Probe)>, repo: &str, now_ms: u64) {
    let entries = runs::load(&runs::path(), now_ms / 1000, runs::KEEP_DAYS as u32).unwrap_or_default();
    let rows = parse(&std::fs::read_to_string(path()).unwrap_or_default());
    for (machine, p) in probes {
        p.past = Some(Past { repo: repo.into(), session: session(&rows, repo), build: build(&entries, machine, repo) });
    }
}

/// A line per repo, for `pud runs`: "a cargo run of pud takes about …; a session in pud …".
pub fn summary(entries: &[Entry]) -> Vec<String> {
    let rows = parse(&std::fs::read_to_string(path()).unwrap_or_default());
    let mut repos: Vec<&str> = entries.iter().filter(|e| e.peak_mb > 0 && e.code == 0).map(|e| e.repo.as_str()).chain(rows.iter().filter(|r| r.mb > 0).map(|r| r.repo.as_str())).collect();
    repos.sort();
    repos.dedup();
    let line = |repo: &&str| build(entries, "", repo).into_iter().chain(session(&rows, repo)).map(|s| s.text).collect::<Vec<_>>().join("; ");
    repos.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_count_as_their_repo() {
        for (cwd, repo) in [("/h/r/pud", "pud"), ("/h/r/pud-wt/task-62", "pud"), ("/h/r/pud-wt/task-62/src", "pud"), ("/h/r/x/.claude/worktrees/a", "x"), ("/h/r/pud-wt", "pud-wt"), ("/", "/")] {
            assert_eq!(repo_named(cwd), repo, "{cwd}");
        }
    }

    #[test]
    fn a_build_is_judged_by_the_worst_of_the_last_here_or_else_elsewhere() {
        let e = |machine: &str, mb, code| Entry { repo: "pud".into(), machine: machine.into(), kind: "cargo".into(), peak_mb: mb, ran: 240, code, ..Default::default() };
        let all = [e("desktop", 4000, 0), e("laptop", 1000, 0), e("laptop", 9000, 1), e("laptop", 2048, 0), e("laptop", 0, 0)];
        assert_eq!(build(&all, "laptop", "pud"), Some(Seen { mb: 2048, text: "a cargo run of pud takes about 2.0 GB for 4m (2 seen)".into() }));
        assert!(build(&all, "server", "pud").unwrap().text.contains("2.0 GB on laptop for 4m (3 seen)"));
        assert_eq!(build(&all, "laptop", "web"), None);
        let old = [vec![e("m", 8000, 0)], vec![e("m", 500, 0); LAST]].concat();
        assert_eq!(build(&old, "m", "pud").unwrap().mb, 500, "what is long past does not count");
        let odd = [e("m", 900, 0), e("m", 30_000, 0), e("m", 1000, 0)];
        assert_eq!(build(&odd, "m", "pud").unwrap().mb, 1000, "one odd one does not decide");
        let none = Past { repo: "x".into(), ..Default::default() };
        assert_eq!(none.text(true), "no history of a build in x");
    }

    #[test]
    fn a_session_keeps_its_peak() {
        let s = |mb| [("a".to_string(), "pud".to_string(), mb)];
        let (rows, news) = with(vec![], "m", &s(700), 1000);
        assert!(news);
        let (rows, news) = with(rows, "m", &s(400), 1030);
        assert!(!news && rows[0].mb == 700);
        let (rows, news) = with(rows, "m", &s(900), 1060);
        assert!(news && (rows[0].first, rows[0].last, rows[0].mb) == (1000, 1060, 900));
        assert!(session(&rows, "pud").unwrap().text.starts_with("a session in pud takes about 0.9 GB"));
        assert!(with(rows, "m", &[], 2000 + KEEP_S).0.is_empty());
        assert_eq!(parse("a\tm\tpud\t1\t2\t3\nx\n").len(), 1);
    }
}
