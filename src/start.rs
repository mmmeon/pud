//! `pud start`: claude in a detached tmux session `pud-<repo>-<n>` on the picked machine.
//!
//! Everything on the target is one `sh -c` script (inside `ssh` for a remote machine): clone or
//! update the repo, write the brief, start the session, label it. The brief never crosses ssh or a
//! command line on its way: `5w delegate` writes it to a file on the target, and the pane's own
//! shell reads it, deletes it and hands it to claude as the initial prompt.

use crate::carry;
use crate::config::Machine;
use crate::read::quote;
use crate::send;
use crate::slice;
use crate::ssh;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Unsets `CLAUDECODE` and every `CLAUDE_CODE_*`, so a claude started from inside a Claude
/// session (or a tmux server one started) does not think it is nested.
pub const SCRUB: &str = "for v in $(env | sed -n -e 's/^\\(CLAUDECODE\\)=.*/\\1/p' -e 's/^\\(CLAUDE_CODE_[A-Za-z0-9_]*\\)=.*/\\1/p'); do unset \"$v\"; done";

/// Claude Code's grey suggested next prompt reads like typed, unsent text in `pud read` and may hold
/// the send gate, so sessions pud starts have none. A variable, which an older claude ignores; set
/// after `SCRUB`, which would drop it. claudejail clears the environment, so not under `--jail`.
const NO_SUGGESTIONS: &str = "export CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false";

/// Clones a repo that is not there yet; `FRESHEN` is the rest of the `if`.
const CLONE: &str = r#"if [ ! -e "$dir/.git" ]; then
  [ -e "$dir" ] && { echo "$show exists and is not a git checkout; move it aside" >&2; exit 1; }
  [ -n "$url" ] || { echo "$show is not there and the repo here has no origin to clone; pud start --send sends it from here" >&2; exit 1; }
  mkdir -p "$(dirname "$dir")" && e=$(git clone -q "$url" "$dir" 2>&1) || { printf 'git clone %s failed (pud start --send sends the repo from here instead): %s\n' "$at" "$(printf '%s\n' "$e" | tr -d '\r' | paste -sd ' ' -)" >&2; exit 1; }
"#;

/// The rest of the clone-or-update `if` for an existing checkout on a remote machine: fetch, then
/// fast-forward only when that cannot lose anything (clean tree, on a branch with an upstream that
/// is ahead). Otherwise the tree is left alone and a `warn=` line says why and what to do there.
///
/// A checkout that came with `--send` follows no remote, so it is only as new as the last send.
const FRESHEN: &str = r#"elif ! safe "$dir"; then
  echo "warn=the git config of $show names a program, which pud does not run, starting on what is there; update it there"
elif b=$(git -C "$dir" symbolic-ref -q --short HEAD) && [ "$(git -C "$dir" config "branch.$b.remote")" = . ] &&
  case $(git -C "$dir" config "branch.$b.merge") in refs/remotes/pud-*) ;; *) false;; esac; then
  git -C "$dir" cat-file -e "$tip^{commit}" 2>/dev/null || echo "warn=$show was sent from here and has not got the newest commit, starting on what is there; pud start --send sends again"
elif ! e=$(git -C "$dir" fetch -q 2>&1); then
  printf 'warn=git fetch failed in %s, starting on what is there (--send sends the commits from here): %s\n' "$show" "$(printf '%s\n' "$e" | tr -d '\r' | paste -sd ' ' -)"
elif [ -n "$(git -C "$dir" status --porcelain --ignore-submodules=dirty 2>/dev/null)" ]; then
  echo "warn=$show has local changes, starting on what is there; commit or stash them there"
elif ! git -C "$dir" symbolic-ref -q HEAD >/dev/null; then
  echo "warn=$show is on a detached HEAD, starting on what is there; check out a branch there"
elif ! git -C "$dir" rev-parse -q --verify '@{u}' >/dev/null 2>&1; then
  echo "warn=$show's branch has no upstream, starting on what is there; set one with git branch -u origin/<branch> there"
elif ! git -C "$dir" merge -q --ff-only '@{u}' >/dev/null 2>&1; then
  echo "warn=$show has diverged from its upstream, starting on what is there; merge or rebase it there"
fi
"#;

/// What the pane runs, as `sh -c LAUNCH sh <program> <brief file or ""> <config dir or ""> <slice or ""> [args...]`: the
/// program gets the args, then the brief (read from the file, which is deleted) as the last one.
///
/// With a slice (`slice`) the program runs in a scope there. `systemd-run --scope` execs it, so it stays the pane's
/// process and its exit is the pane's. That is tried first, since a failure after the exec would end the session.
pub fn launch() -> String {
    format!(
        "p=$1 f=$2 c=$3 l=$4\nshift 4\n[ -z \"$c\" ] || export CLAUDE_CONFIG_DIR=\"$c\"\n{SCRUB}\n{NO_SUGGESTIONS}\n\
         if [ -n \"$f\" ]; then b=$(cat \"$f\"); rm -f \"$f\"; set -- \"$@\" \"$b\"; fi\n{}\
         if [ -n \"$l\" ]; then\n  sc \"$l\" && exec systemd-run $o -- \"$p\" \"$@\"\n  echo \"pud: warning: no CPU or memory limit, systemd-run --user failed: $(printf '%s\n' \"$e\" | head -n 1)\" >&2\nfi\nexec \"$p\" \"$@\"",
        slice::SCOPE
    )
}

/// Where claude finds its agents on the target: `agents` in its config directory, `$cd`, which
/// is `$CLAUDE_CONFIG_DIR` as the script has it, else as the tmux server there has it (a pane
/// gets the server's environment, not the script's), else unset for `~/.claude`. The pane is
/// given `$cd`, so the session's claude reads the directory that was looked in. claudejail binds
/// it read-only into its own home; when there is none, the jail's home's own.
fn agents_dir(jail: bool) -> String {
    let mut s = "cd=${CLAUDE_CONFIG_DIR:-}\n[ -n \"$cd\" ] || cd=$(tmux show-environment -g CLAUDE_CONFIG_DIR 2>/dev/null | sed -n 's/^CLAUDE_CONFIG_DIR=//p')\nad=\"${cd:-$HOME/.claude}/agents\"\n".to_string();
    if jail {
        s += "[ -d \"$ad\" ] || ad=\"${CLAUDEJAIL_HOME:-${XDG_STATE_HOME:-$HOME/.local/state}/claude-home}/.claude/agents\"\n";
    }
    s
}

/// An agent name: letters, digits, `-`, `_` and `.`, not starting with `-` or `.`.
pub fn valid_agent(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The repo to start in, found on this machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    /// For the session name: the directory's last component, with what tmux refuses replaced.
    pub name: String,
    /// The checkout's top level here.
    pub dir: PathBuf,
    /// `dir` relative to `$HOME`, where other machines keep it; `None` when outside home.
    pub rel: Option<String>,
    /// `origin`, which other machines clone from; not needed where the repo already is.
    pub url: Option<String>,
    /// The commit checked out here, and its branch, if any.
    pub tip: Option<String>,
    pub branch: Option<String>,
}

impl Repo {
    /// Shell that sets where the repo is on another machine: `$dir`, and `$show` for messages.
    pub fn place(&self, m: &Machine) -> Result<String, String> {
        let Some(rel) = &self.rel else {
            return Err(format!("{} is outside ~, so {} has no path for it; move it under ~/r", self.dir.display(), m.name));
        };
        Ok(format!("dir=\"$HOME\"/{}\nshow={}\n", quote(rel), quote(&format!("~/{rel}"))))
    }
}

/// `tmux` turns `.` and `:` into `_` itself; anything but letters, digits, `-` and `_` goes too.
pub fn session_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// A path (`.`, `~/r/x`, anything with `/`), or a bare name for `~/r/<name>`.
pub fn resolve(arg: &str, home: &Path) -> Result<Repo, String> {
    let path = if let Some(rest) = arg.strip_prefix("~/") {
        home.join(rest)
    } else if arg.contains('/') || arg.starts_with('.') {
        PathBuf::from(arg)
    } else {
        home.join("r").join(arg)
    };
    if !path.is_dir() {
        return Err(format!("no repo at {}; give a path, or a name under ~/r", path.display()));
    }
    let top = git(&path, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} is not a git repo; pud start takes a repo", path.display()))?;
    let name = session_part(&top.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let rel = top
        .strip_prefix(home)
        .ok()
        .map(|r| r.to_string_lossy().into_owned())
        .filter(|r| !r.is_empty() && !home.as_os_str().is_empty());
    let url = git(&top, &["remote", "get-url", "origin"]);
    let tip = git(&top, &["rev-parse", "-q", "--verify", "HEAD"]);
    let branch = git(&top, &["symbolic-ref", "-q", "--short", "HEAD"]);
    Ok(Repo { name, dir: top, rel, url, tip, branch })
}

/// A model as claude's `--model` takes it: an alias (`opus`) or an id (`claude-opus-5-6[1m]`).
pub fn valid_model(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:[]".contains(c))
}

/// What to start.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    /// A 5W id: the brief is `5w delegate <id>`, and it is the label.
    pub task: Option<String>,
    /// The `@pud_task` label without a brief.
    pub label: Option<String>,
    /// The first prompt as given, when there is no `--task`.
    pub text: Option<String>,
    /// Goes before the brief of `--task`; `text` holds its own.
    pub preamble: Option<String>,
    pub jail: bool,
    /// A Claude agent in the Claude config directory's `agents` there, else a `pi-run --list` agent there.
    pub agent: Option<String>,
    /// For claude's `--model`; without it the session runs on claude's default there, or the
    /// agent's own.
    pub model: Option<String>,
    /// `--send`: the branches of this repo have just been sent there (`carry::send`), under this name.
    pub sent: Option<String>,
    /// What the sessions there may use together; `None` starts it outside the slice.
    pub limits: Option<slice::Limits>,
}

/// Why a repo without a branch checked out is not sent.
pub fn detached(repo: &Repo) -> String {
    format!("{} has no commit yet, or is on a detached HEAD; --send needs a branch to start on", repo.dir.display())
}

/// The script that starts the session on `m`. A remote machine gets the repo at the same path
/// under its `$HOME`, cloned once from `origin` and fast-forwarded after when safe, or takes what was sent
/// (`Spec::sent`); the local one uses it as is.
pub fn script(m: &Machine, repo: &Repo, spec: &Spec) -> Result<String, String> {
    let mut s = format!("{SCRUB}\nexport GIT_TERMINAL_PROMPT=0\n");
    if m.is_local() {
        let d = quote(&repo.dir.to_string_lossy());
        s += &format!("dir={d}\nshow={d}\n");
    } else {
        s += &repo.place(m)?;
        s += carry::GIT;
        // An empty url matters only when the repo is not there yet.
        let url = repo.url.as_deref().unwrap_or_default();
        if let Some(space) = &spec.sent {
            let branch = repo.branch.as_deref().ok_or_else(|| detached(repo))?;
            s += &format!("url={}\n{}", quote(&carry::plain_url(url)), carry::adopt(space, branch, &m.name));
        } else {
            // A login in the URL would be on command lines and in the config there. The machine may have one of its own.
            let plain = carry::plain_url(url);
            let at = if plain == url { plain.clone() } else { format!("{plain}, without the login in its URL here,") };
            s += &format!("url={}\nat={}\ntip={}\n", quote(&plain), quote(&at), quote(repo.tip.as_deref().unwrap_or_default()));
            s += CLONE;
            s += FRESHEN;
        }
    }
    let hint = ssh::path_hint(m);
    let (prog, fix) = if spec.jail { ("claudejail", "install it, or drop --jail") } else { ("claude", "install claude there") };
    let find = format!("p=$(command -v {prog}) || {{ echo \"{prog} is not on PATH; {fix}{hint}\" >&2; exit 1; }}\n");
    // The program's args before the brief: none, `--agent NAME`, or pi-run's `-C DIR NAME`.
    s += "cd=\nset --\n";
    match &spec.agent {
        None => s += &find,
        Some(name) => {
            let a = quote(name);
            let pi = "pi-run --list 2>/dev/null | awk '{print $1}'";
            let refuse = if spec.jail {
                "  echo \"$a is a pi-run agent, which has its own sandbox; drop --jail\" >&2; exit 1\n".to_string()
            } else if spec.task.is_none() && spec.text.is_none() {
                "  echo \"$a is a pi-run agent and needs a task; give --task <id> or a task text\" >&2; exit 1\n".to_string()
            } else {
                String::new()
            };
            s += &format!("a={a}\nh=claude\n{}", agents_dir(spec.jail));
            s += &format!(
                "if [ -f \"$ad/$a.md\" ]; then\n\
                 \x20 {find}\
                 \x20 set -- --agent \"$a\"\n\
                 elif command -v pi-run >/dev/null 2>&1 && {pi} | grep -qxF -- \"$a\"; then\n\
                 {refuse}\
                 \x20 h=pi-run p=$(command -v pi-run)\n\
                 \x20 set -- -C \"$dir\" \"$a\"\n\
                 else\n\
                 \x20 c=$(ls \"$ad\" 2>/dev/null | sed -n 's/\\.md$//p' | paste -sd ' ' -)\n\
                 \x20 q=$(command -v pi-run >/dev/null 2>&1 && {pi} | paste -sd ' ' -)\n\
                 \x20 echo \"no agent $a there; claude agents in $ad: ${{c:-none}}; pi-run agents: ${{q:-none}}\" >&2; exit 1\n\
                 fi\n"
            );
        }
    }
    if let Some(model) = &spec.model {
        if spec.agent.is_some() {
            s += "[ \"$h\" = pi-run ] && { echo \"$a is a pi-run agent, and its definition names its model; drop --model\" >&2; exit 1; }\n";
        }
        s += &format!("set -- \"$@\" --model {}\n", quote(model));
    }
    s += "b=\n";
    if let Some(id) = &spec.task {
        let id = quote(id);
        // The agent's name goes into the brief, so 5w's report can say who did the task.
        let who = if spec.agent.is_some() { " --agent \"$a\"" } else { "" };
        let (write, to) = match &spec.preamble {
            Some(p) => (format!("printf '%s\\n\\n' {} >\"$b\" || {{ rm -f \"$b\"; echo \"cannot write the brief on {}\" >&2; exit 1; }}\n", quote(p), m.name), ">>"),
            None => (String::new(), ">"),
        };
        s += &format!(
            "command -v 5w >/dev/null 2>&1 || {{ echo \"5w is not on PATH; install it there, or start without --task{hint}\" >&2; exit 1; }}\n\
             b=$(mktemp \"${{TMPDIR:-/tmp}}/pud-brief.XXXXXX\") || exit 1\n\
             {write}\
             e=$(cd \"$dir\" && FIVEW_AGENT=1 5w delegate {id}{who} 2>&1 {to}\"$b\") || {{ rm -f \"$b\"; echo \"5w delegate {id} failed in $show: $(printf '%s\\n' \"$e\" | tail -n 1)\" >&2; exit 1; }}\n"
        );
    } else if let Some(text) = &spec.text {
        s += &format!("b=$(mktemp \"${{TMPDIR:-/tmp}}/pud-brief.XXXXXX\") || exit 1\nprintf '%s' {} >\"$b\"\n", quote(text));
    }
    s += &slice::setup(spec.limits.as_ref());
    // The lowest free number; a name taken between the check and the start moves on to the next.
    s += &format!(
        "n=1\n\
         while :; do\n\
         \x20 s=pud-{name}-$n\n\
         \x20 if ! tmux has-session -t \"=$s\" 2>/dev/null; then\n\
         \x20   e=$(nt -d -s \"$s\" -c \"$dir\" sh -c {launch} sh \"$p\" \"$b\" \"$cd\" \"$sl\" \"$@\" 2>&1) && break\n\
         \x20   tmux has-session -t \"=$s\" 2>/dev/null || {{ [ -n \"$b\" ] && rm -f \"$b\"; echo \"tmux new-session failed: $e\" >&2; exit 1; }}\n\
         \x20 fi\n\
         \x20 n=$((n+1))\n\
         done\n",
        name = repo.name,
        launch = quote(&launch()),
    );
    // Labels on the session for pud ls: the task, and the agent with what runs it (claude or
    // pi-run). A pi-run pane stays when it ends, so its answer can still be read.
    let mut opts = vec![];
    if let Some(label) = spec.task.as_ref().or(spec.label.as_ref()) {
        opts.push(format!("@pud_task {}", quote(label)));
    }
    if spec.agent.is_some() {
        opts.push("@pud_agent \"$a\"".to_string());
        opts.push("@pud_harness \"$h\"".to_string());
    }
    if !opts.is_empty() {
        let set: Vec<String> = opts.iter().map(|o| format!("tmux set-option -t \"=$s:\" {o} 2>/dev/null")).collect();
        let shown = if spec.agent.is_some() { "$h".to_string() } else { prog.to_string() };
        s += &format!("{} || echo \"warn=$s ended at once; run {shown} in $show to see why\"\n", set.join(" && "));
    }
    if spec.agent.is_some() {
        s += "[ \"$h\" = pi-run ] && tmux set-option -w -t \"=$s:\" remain-on-exit on 2>/dev/null\n";
    }
    s += "echo session=$s\n";
    Ok(s)
}

#[derive(Debug, PartialEq)]
pub struct Started {
    pub session: String,
    pub warnings: Vec<String>,
}

pub fn parse(out: &str) -> Result<Started, String> {
    let mut session = None;
    let mut warnings = vec![];
    for line in out.lines() {
        if let Some(v) = line.strip_prefix("session=") {
            session = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("warn=") {
            warnings.push(v.trim().to_string());
        }
    }
    let session = session.filter(|s| !s.is_empty()).ok_or("start printed no session name")?;
    Ok(Started { session, warnings })
}

/// Runs the start script on `m`.
pub fn run(m: &Machine, script: &str) -> Result<Started, String> {
    let out = ssh::output(m, None, || send::command(m, script)).map_err(|e| format!("cannot run start: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "start failed"));
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// The warning for a machine whose user does not linger, `None` when it does or nobody knows.
pub fn linger_warning(m: &Machine, linger: Option<bool>) -> Option<String> {
    (linger == Some(false)).then(|| {
        let fix = match &m.ssh {
            Some(dest) => format!("ssh {dest} loginctl enable-linger"),
            None => "loginctl enable-linger".to_string(),
        };
        format!("lingering is off on {}, so its tmux sessions may end at logout; run {fix}", m.name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn local() -> Machine {
        Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }
    }

    fn remote() -> Machine {
        Machine { name: "srv".into(), ssh: Some("me@srv".into()), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }
    }

    fn repo() -> Repo {
        Repo {
            name: "pud".into(),
            dir: "/home/me/r/pud".into(),
            rel: Some("r/pud".into()),
            url: Some("git@github.com:me/pud's.git".into()),
            tip: Some("c1".into()),
            branch: Some("main".into()),
        }
    }

    fn argv(c: &Command) -> Vec<String> {
        std::iter::once(c.get_program()).chain(c.get_args()).map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn remote_start_clones_at_the_same_path_and_runs_in_one_ssh_call() {
        let spec = Spec { task: Some("14".into()), ..Spec::default() };
        let s = script(&remote(), &repo(), &spec).unwrap();
        assert!(s.contains("dir=\"$HOME\"/'r/pud'\n"), "{s}");
        assert!(s.contains("url='git@github.com:me/pud'\\''s.git'\n"), "{s}");
        assert!(s.contains("git clone -q \"$url\" \"$dir\""), "{s}");
        assert!(s.contains("git -C \"$dir\" fetch -q"), "{s}");
        assert!(s.contains("5w delegate '14' 2>&1 >\"$b\""), "{s}");
        assert!(s.contains("p=$(command -v claude)"), "{s}");
        assert!(s.contains("s=pud-pud-$n\n"), "{s}");
        assert!(s.contains("tmux set-option -t \"=$s:\" @pud_task '14'"), "{s}");
        assert!(s.starts_with(SCRUB), "{s}");
        let a = argv(&send::command(&remote(), &s));
        assert_eq!(a[0], "ssh");
        assert_eq!(a[a.len() - 3], "me@srv");
        assert_eq!(a[a.len() - 1], format!("sh -c {}", quote(&s)));
    }

    #[test]
    fn local_start_uses_the_checkout_here_without_git() {
        let spec = Spec { label: Some("try it".into()), jail: true, ..Spec::default() };
        let s = script(&local(), &repo(), &spec).unwrap();
        assert!(s.contains("dir='/home/me/r/pud'\n"), "{s}");
        assert!(!s.contains("git clone") && !s.contains("fetch") && !s.contains("5w"), "{s}");
        assert!(s.contains("p=$(command -v claudejail)"), "{s}");
        assert!(s.contains("@pud_task 'try it'"), "{s}");
        assert_eq!(argv(&send::command(&local(), &s))[..2], ["sh", "-c"]);
    }

    #[test]
    fn remote_start_refuses_a_repo_it_cannot_place() {
        let outside = Repo { rel: None, ..repo() };
        assert!(script(&remote(), &outside, &Spec::default()).unwrap_err().contains("move it under ~/r"));
        // It does not matter here.
        assert!(script(&local(), &Repo { rel: None, url: None, ..repo() }, &Spec::default()).is_ok());
    }

    fn agent(name: &str) -> Spec {
        Spec { agent: Some(name.into()), ..Spec::default() }
    }

    #[test]
    fn agent_start_looks_for_a_claude_agent_then_a_pi_run_one_there() {
        let spec = Spec { task: Some("18".into()), ..agent("reviewer") };
        let s = script(&remote(), &repo(), &spec).unwrap();
        assert!(s.contains("a='reviewer'\nh=claude\ncd=${CLAUDE_CONFIG_DIR:-}\n") && s.contains("\nad=\"${cd:-$HOME/.claude}/agents\"\n"), "{s}");
        assert!(s.contains("if [ -f \"$ad/$a.md\" ]; then\n  p=$(command -v claude)"), "{s}");
        assert!(s.contains("  set -- --agent \"$a\"\n"), "{s}");
        assert!(s.contains("elif command -v pi-run >/dev/null 2>&1 && pi-run --list 2>/dev/null | awk '{print $1}' | grep -qxF -- \"$a\"; then\n  h=pi-run"), "{s}");
        assert!(s.contains("  set -- -C \"$dir\" \"$a\"\n"), "{s}");
        assert!(s.contains("no agent $a there; claude agents in $ad: ${c:-none}; pi-run agents: ${q:-none}"), "{s}");
        // Found before the brief is written, so a refusal leaves no file behind.
        assert!(s.find("fi\nb=\n").unwrap() < s.find("5w delegate").unwrap(), "{s}");
        assert!(s.contains("5w delegate '18' --agent \"$a\" 2>&1 >\"$b\""), "{s}");
        assert!(s.contains("sh \"$p\" \"$b\" \"$cd\" \"$sl\" \"$@\" 2>&1"), "{s}");
        assert!(s.contains("@pud_task '18' 2>/dev/null && tmux set-option -t \"=$s:\" @pud_agent \"$a\" 2>/dev/null && tmux set-option -t \"=$s:\" @pud_harness \"$h\""), "{s}");
        assert!(s.contains("[ \"$h\" = pi-run ] && tmux set-option -w -t \"=$s:\" remain-on-exit on"), "{s}");
    }

    #[test]
    fn agent_start_refusals_for_pi_run_are_built_in() {
        let jail = script(&remote(), &repo(), &Spec { jail: true, task: Some("1".into()), ..agent("review-free") }).unwrap();
        assert!(jail.contains("is a pi-run agent, which has its own sandbox; drop --jail"), "{jail}");
        assert!(jail.contains("p=$(command -v claudejail)"), "{jail}");
        assert!(jail.contains("[ -d \"$ad\" ] || ad=\"${CLAUDEJAIL_HOME:-${XDG_STATE_HOME:-$HOME/.local/state}/claude-home}/.claude/agents\""), "{jail}");
        let bare = script(&remote(), &repo(), &agent("review-free")).unwrap();
        assert!(bare.contains("needs a task; give --task <id> or a task text"), "{bare}");
        let text = script(&remote(), &repo(), &Spec { text: Some("look at it's diff".into()), ..agent("review-free") }).unwrap();
        assert!(!text.contains("needs a task") && !text.contains("drop --jail"), "{text}");
        assert!(text.contains("printf '%s' 'look at it'\\''s diff' >\"$b\""), "{text}");
        // Without --agent nothing changes but the empty args.
        let plain = script(&remote(), &repo(), &Spec::default()).unwrap();
        assert!(!plain.contains("@pud_agent") && !plain.contains("pi-run") && plain.contains("set --\n"), "{plain}");
    }

    #[test]
    fn a_model_is_passed_to_claude_and_refused_for_pi_run() {
        let plain = script(&local(), &repo(), &Spec { model: Some("opus".into()), ..Spec::default() }).unwrap();
        assert!(plain.contains("set --\n") && plain.contains("\nset -- \"$@\" --model 'opus'\nb=\n"), "{plain}");
        assert!(!plain.contains("pi-run"), "{plain}");
        let s = script(&remote(), &repo(), &Spec { model: Some("claude-opus-5-6[1m]".into()), text: Some("x".into()), ..agent("reviewer") }).unwrap();
        assert!(s.contains("fi\n[ \"$h\" = pi-run ] && { echo \"$a is a pi-run agent, and its definition names its model; drop --model\" >&2; exit 1; }\nset -- \"$@\" --model 'claude-opus-5-6[1m]'\nb=\n"), "{s}");
        assert!(!script(&local(), &repo(), &Spec::default()).unwrap().contains("--model"));
        assert!(valid_model("opus") && valid_model("claude-opus-5-6[1m]") && valid_model("a.b:c_d"));
        for bad in ["", "-x", "a b", "a;b", "$(x)", "a'b"] {
            assert!(!valid_model(bad), "{bad}");
        }
    }

    #[test]
    fn agent_names_are_plain() {
        assert!(valid_agent("general-opus-medium") && valid_agent("review_free.2"));
        for bad in ["", "-x", ".hidden", "a/b", "../x", "a b", "a;b"] {
            assert!(!valid_agent(bad), "{bad}");
        }
    }

    /// The local script, run under a scratch `$HOME` with stub tmux, claude and pi-run: each case
    /// starts the right program with the right args, or refuses naming the agents there.
    #[test]
    fn agent_script_runs_the_agent_it_finds() {
        let d = scratch("agent");
        let (home, bin, proj) = (d.join("home"), d.join("bin"), d.join("proj"));
        for p in [&home.join(".claude/agents"), &bin, &proj] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(home.join(".claude/agents/reviewer.md"), "---\nname: reviewer\n---\n").unwrap();
        stub(&bin, "tmux", "case $1 in\n show-environment) [ -n \"$SERVER_CONF\" ] && echo \"CLAUDE_CONFIG_DIR=$SERVER_CONF\"; exit 0;;\nesac\necho \"$*\" >> \"$LOG\"\ncase $1 in\n new-session) d=$6; shift 6; (cd \"$d\" && \"$@\"); exit 0;;\n set-option) ;;\n *) exit 1;;\nesac\n");
        let record = "{ echo \"prog=$(basename \"$0\")\"; for a; do echo \"arg=$a\"; done; [ -z \"$CLAUDE_CONFIG_DIR\" ] || echo \"conf=$CLAUDE_CONFIG_DIR\"; } > \"$OUT\"\n";
        stub(&bin, "claude", record);
        stub(&bin, "pi-run", &format!("[ \"$1\" = --list ] && {{ printf '%-24s %s\\n' review-free m/free general-free m/free; exit 0; }}\n{record}"));
        let repo = Repo { name: "proj".into(), dir: proj.clone(), rel: None, url: None, tip: None, branch: None };
        let conf = std::cell::Cell::new(None::<PathBuf>);
        let server = std::cell::Cell::new(false);
        let run = |spec: &Spec| {
            let _ = std::fs::remove_file(d.join("out"));
            let _ = std::fs::remove_file(d.join("log"));
            let mut c = Command::new("sh");
            c.args(["-c", &script(&local(), &repo, spec).unwrap()])
                .env("HOME", &home)
                .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
                .env("TMPDIR", &d)
                .env("LOG", d.join("log"))
                .env("OUT", d.join("out"));
            let set = conf.take();
            match &set {
                Some(dir) => c.env("CLAUDE_CONFIG_DIR", dir),
                None => c.env_remove("CLAUDE_CONFIG_DIR"),
            };
            conf.set(set);
            if server.get() {
                c.env("SERVER_CONF", d.join("conf"));
            } else {
                c.env_remove("SERVER_CONF");
            }
            let out = c.output().unwrap();
            let got = std::fs::read_to_string(d.join("out")).unwrap_or_default();
            let log = std::fs::read_to_string(d.join("log")).unwrap_or_default();
            (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned(), got, log)
        };
        let (ok, err, got, log) = run(&Spec { text: Some("check it".into()), ..agent("reviewer") });
        assert!(ok, "{err}");
        assert_eq!(got, "prog=claude\narg=--agent\narg=reviewer\narg=check it\n");
        assert!(log.contains("@pud_agent reviewer") && log.contains("@pud_harness claude"), "{log}");
        assert!(!log.contains("remain-on-exit"), "{log}");
        let (ok, err, got, log) = run(&Spec { text: Some("review the diff".into()), ..agent("review-free") });
        assert!(ok, "{err}");
        assert_eq!(got, format!("prog=pi-run\narg=-C\narg={}\narg=review-free\narg=review the diff\n", proj.display()));
        assert!(log.contains("@pud_harness pi-run") && log.contains("remain-on-exit on"), "{log}");
        let (ok, err, got, _) = run(&Spec { text: Some("check it".into()), model: Some("opus".into()), ..agent("reviewer") });
        assert!(ok, "{err}");
        assert_eq!(got, "prog=claude\narg=--agent\narg=reviewer\narg=--model\narg=opus\narg=check it\n");
        let (ok, err, _, _) = run(&Spec { text: Some("x".into()), model: Some("opus".into()), ..agent("review-free") });
        assert!(!ok && err.contains("review-free is a pi-run agent, and its definition names its model; drop --model"), "{err}");
        let (ok, err, _, log) = run(&agent("review-free"));
        assert!(!ok && err.contains("review-free is a pi-run agent and needs a task"), "{err}");
        assert!(log.is_empty(), "{log}");
        let (ok, err, _, _) = run(&agent("nope"));
        assert!(!ok, "{err}");
        assert_eq!(err, format!("no agent nope there; claude agents in {}/.claude/agents: reviewer; pi-run agents: review-free general-free\n", home.display()));
        // With CLAUDE_CONFIG_DIR set, as on the laptop, the agents are in that directory.
        std::fs::create_dir_all(d.join("conf/agents")).unwrap();
        std::fs::write(d.join("conf/agents/general.md"), "---\nname: general\n---\n").unwrap();
        conf.set(Some(d.join("conf")));
        let (ok, err, got, _) = run(&Spec { text: Some("do it".into()), ..agent("general") });
        assert!(ok, "{err}");
        assert_eq!(got, format!("prog=claude\narg=--agent\narg=general\narg=do it\nconf={}/conf\n", d.display()));
        let (ok, err, _, _) = run(&agent("reviewer"));
        assert!(!ok && err.contains(&format!("claude agents in {}/conf/agents: general;", d.display())), "{err}");
        // Not in the script's environment but in the tmux server's, which is what a pane gets:
        // the agent is looked for there, and the pane is told the same directory.
        conf.set(None);
        server.set(true);
        let (ok, err, got, _) = run(&Spec { text: Some("do it".into()), ..agent("general") });
        assert!(ok, "{err}");
        assert_eq!(got, format!("prog=claude\narg=--agent\narg=general\narg=do it\nconf={}/conf\n", d.display()));
        // No brief file is left behind by any of them.
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with("pud-brief")));
    }

    /// The local script with stubs for systemd: the session is a scope in the limited slice, and starts the same without one.
    #[test]
    fn a_session_runs_in_the_slice_or_warns_and_runs_without() {
        let d = scratch("slice");
        let (bin, proj) = (d.join("bin"), d.join("proj"));
        for p in [&bin, &proj] {
            std::fs::create_dir_all(p).unwrap();
        }
        stub(&bin, "tmux", "case $1 in\n new-session) echo \"tmux ${UNDER:-direct}\" >> \"$LOG\"; d=$6; shift 6; (cd \"$d\" && IN_PANE=1 \"$@\"); echo \"pane ended $?\" >> \"$LOG\"; exit 0;;\n set-option) ;;\n *) exit 1;;\nesac\n");
        stub(&bin, "claude", "for a; do printf 'claude <%s>\\n' \"$a\"; done >> \"$LOG\"\nexit 7\n");
        // Fails as FAIL says: always, in the pane alone, or for a property that an older systemd does not know.
        stub(&bin, "systemd-run", "[ \"$1\" != --help ] || { echo ' --expand-environment=BOOL'; exit 0; }\n\
             case \"$FAIL$IN_PANE $*\" in all*|pane1*|old*OOMPolicy*) printf 'Failed to connect to bus: No medium found\\nmore\\n' >&2; exit 1;; esac\n\
             case $* in *\" true\") exit 0;; esac\n\
             u=; while [ \"$1\" != -- ]; do u=\"$u $1\"; shift; done; shift\necho \"scope$u\" >> \"$LOG\"\nUNDER=scope exec \"$@\"\n");
        stub(&bin, "systemctl", "echo \"systemctl $*\" >> \"$LOG\"\n[ \"$FAIL\" != set ] || { echo 'Unknown assignment' >&2; exit 1; }\n");
        // Whether the caller is in the slice itself.
        stub(&bin, "grep", "case $* in *pud*slice*/proc/self/cgroup) [ -n \"$INSIDE\" ]; exit;; esac\nPATH=${PATH#*:} exec grep \"$@\"\n");
        let repo = Repo { name: "proj".into(), dir: proj.clone(), rel: None, url: None, tip: None, branch: None };
        let on = slice::Limits { cpu: 1000, mem_mb: 8000 };
        let run = |limits: Option<slice::Limits>, fail: &str, inside: &str| {
            let _ = std::fs::remove_file(d.join("log"));
            let spec = Spec { text: Some("cost: $HOME ${X}".into()), limits, ..Spec::default() };
            let out = Command::new("sh")
                .args(["-c", &script(&local(), &repo, &spec).unwrap()])
                .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
                .envs([("TMPDIR", d.as_path()), ("LOG", &d.join("log"))])
                .envs([("FAIL", fail), ("INSIDE", inside)])
                .env_remove("IN_PANE")
                .env_remove("UNDER")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            (parse(&String::from_utf8_lossy(&out.stdout)).unwrap(), std::fs::read_to_string(d.join("log")).unwrap())
        };
        let set = "systemctl --user set-property --runtime pud.slice CPUWeight=50 CPUQuota=1000% MemoryMax=8000M MemorySwapMax=2000M\n";
        let scope = "scope --user --scope -q --slice=pud.slice --description=pud -p OOMPolicy=continue --expand-environment=no\n";
        let old = "scope --user --scope -q --slice=pud.slice --description=pud --expand-environment=no\n";
        // The brief is not expanded, and the exit is claude's own either way.
        let end = "claude <cost: $HOME ${X}>\npane ended 7\n";
        let (s, log) = run(Some(on.clone()), "", "");
        assert_eq!((s.session.as_str(), s.warnings.len()), ("pud-proj-1", 0));
        assert_eq!(log, format!("{set}tmux direct\n{scope}{end}"));
        assert_eq!(run(Some(on.clone()), "old", "").1, format!("{set}tmux direct\n{old}{end}"));
        for (fail, first, why) in [("all", "", "Failed to connect to bus: No medium found"), ("set", set, "Unknown assignment")] {
            let (s, log) = run(Some(on.clone()), fail, "");
            assert_eq!(log, format!("{first}tmux direct\n{end}"));
            assert_eq!(s.warnings, [format!("the session starts without a CPU or memory limit, as the systemd of the user there does not do it: {why}")]);
        }
        assert_eq!(run(Some(on.clone()), "pane", "").1, format!("{set}tmux direct\n{end}"));
        for off in [None, Some(slice::Limits::default())] {
            let (s, log) = run(off, "all", "");
            assert_eq!((s.warnings.len(), log), (0, format!("tmux direct\n{end}")));
        }
        // From a session in the slice, tmux, which may start its server, is called from outside it.
        let out = scope.replace("pud.slice", "app.slice");
        assert_eq!(run(Some(on), "", "1").1, format!("{set}{out}tmux scope\n{scope}{end}"));
        assert_eq!(run(None, "", "1").1, format!("{out}tmux scope\n{end}"));
    }

    /// git wraps its reason over several lines: all of them reach the owner, on one line, without
    /// the carriage return ssh ends its own with, which would write the rest over the reason.
    #[test]
    fn a_failed_clone_shows_all_of_gits_error() {
        let d = scratch("clone");
        let (home, bin) = (d.join("home"), d.join("bin"));
        for p in [&home, &bin] {
            std::fs::create_dir_all(p).unwrap();
        }
        stub(&bin, "git", "printf 'git@host: Permission denied (publickey).\\r\\n' >&2\necho 'fatal: Could not read from remote repository.' >&2\necho >&2\necho 'Please make sure you have the correct access rights' >&2\necho 'and the repository exists.' >&2\nexit 128\n");
        let out = Command::new("sh")
            .args(["-c", &script(&remote(), &repo(), &Spec::default()).unwrap()])
            .env("HOME", &home)
            .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "git clone git@github.com:me/pud's.git failed (pud start --send sends the repo from here instead): git@host: Permission denied (publickey). fatal: Could not read from remote repository.  Please make sure you have the correct access rights and the repository exists.\n"
        );
    }

    #[test]
    fn session_names_keep_to_what_tmux_takes() {
        assert_eq!(session_part("my.repo:x y"), "my_repo_x_y");
        assert_eq!(session_part("A1-wt_1"), "A1-wt_1");
    }

    #[test]
    fn reads_the_session_and_warnings() {
        let s = parse("warn=git fetch failed\nsession=pud-x-2\n").unwrap();
        assert_eq!(s, Started { session: "pud-x-2".into(), warnings: vec!["git fetch failed".into()] });
        assert!(parse("").is_err());
    }

    #[test]
    fn warns_only_when_lingering_is_known_off() {
        assert_eq!(
            linger_warning(&remote(), Some(false)).unwrap(),
            "lingering is off on srv, so its tmux sessions may end at logout; run ssh me@srv loginctl enable-linger"
        );
        assert_eq!(linger_warning(&remote(), None), None);
        assert_eq!(linger_warning(&local(), Some(true)), None);
    }

    fn scratch(name: &str) -> Scratch {
        Scratch::new(name)
    }

    fn stub(dir: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The remote script, run here under a scratch `$HOME` with stub tmux and claude: it clones
    /// once, fast-forwards after (or warns and leaves a dirty tree alone), and the pane gets the brief and a clean environment. No ssh, no tmux.
    #[test]
    fn remote_script_clones_once_then_fast_forwards() {
        let d = scratch("remote");
        let (home, bin, origin) = (d.join("home"), d.join("bin"), d.join("origin"));
        for p in [&home, &bin, &origin] {
            std::fs::create_dir_all(p).unwrap();
        }
        let ok = |c: &mut Command| assert!(c.output().unwrap().status.success());
        ok(Command::new("git").args(["init", "-q"]).arg(&origin));
        ok(Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]));
        // new-session runs the pane's command at once, in its directory.
        stub(&bin, "tmux", "echo \"$*\" >> \"$LOG\"\ncase $1 in\n new-session) d=$6; shift 6; (cd \"$d\" && \"$@\"); exit 0;;\n set-option) ;;\n *) exit 1;;\nesac\n");
        stub(&bin, "claude", "{ pwd; for a; do echo \"arg=$a\"; done; env | grep -E '^CLAUDE(CODE|_CODE_)' ; } > \"$OUT\"\n");
        stub(&bin, "5w", "printf 'Do #%s.\\nQuote: '\\''$HOME'\\'' \"x\"\\n' \"$2\"\n");
        let repo = Repo { name: "proj".into(), dir: "/elsewhere/proj".into(), rel: Some("r/proj".into()), url: Some(origin.to_string_lossy().into()), tip: None, branch: None };
        let spec = Spec { task: Some("7".into()), ..Spec::default() };
        let s = script(&remote(), &repo, &spec).unwrap();
        let run = || {
            let out = Command::new("sh")
                .args(["-c", &s])
                .env("HOME", &home)
                .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
                .env("TMPDIR", &d)
                .env("LOG", d.join("log"))
                .env("OUT", d.join("out"))
                .env("CLAUDECODE", "1")
                .env("CLAUDE_CODE_ENTRYPOINT", "cli")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(run(), "session=pud-proj-1\n");
        let got = std::fs::read_to_string(d.join("out")).unwrap();
        // Of the CLAUDE_CODE_* the script had, none is left; the one pud sets is there.
        let want = format!("{}\narg=Do #7.\nQuote: '$HOME' \"x\"\nCLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false\n", home.join("r/proj").display());
        assert_eq!(got, want);
        // The brief file is gone once read.
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with("pud-brief")));
        let log = std::fs::read_to_string(d.join("log")).unwrap();
        assert!(log.contains("set-option -t =pud-proj-1: @pud_task 7"), "{log}");
        // A commit reaches origin after the clone: the next start fetches and fast-forwards to it.
        let commit = |file: &str, text: &str| {
            std::fs::write(origin.join(file), text).unwrap();
            ok(Command::new("git").arg("-C").arg(&origin).args(["add", file]));
            ok(Command::new("git")
                .arg("-C")
                .arg(&origin)
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", file]));
        };
        commit("new.txt", "from origin\n");
        let checkout = home.join("r/proj");
        assert_eq!(run(), "session=pud-proj-1\n");
        assert_eq!(std::fs::read_to_string(checkout.join("new.txt")).unwrap(), "from origin\n");
        // Local changes there: warned about and left alone, and nothing is merged.
        std::fs::write(checkout.join("new.txt"), "local edit\n").unwrap();
        commit("later.txt", "later\n");
        assert_eq!(
            run(),
            "warn=~/r/proj has local changes, starting on what is there; commit or stash them there\nsession=pud-proj-1\n"
        );
        assert_eq!(std::fs::read_to_string(checkout.join("new.txt")).unwrap(), "local edit\n");
        assert!(!checkout.join("later.txt").exists());
        // No origin here: a checkout already there still starts, a missing one is refused.
        let start = |rel: &str| {
            let r = Repo { rel: Some(rel.into()), url: None, ..repo.clone() };
            let mut c = Command::new("sh");
            c.args(["-c", &script(&remote(), &r, &Spec::default()).unwrap()])
                .env("HOME", &home)
                .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
                .env("LOG", d.join("log"))
                .env("OUT", d.join("out"));
            c.output().unwrap()
        };
        let out = start("r/proj");
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).ends_with("session=pud-proj-1\n"), "{out:?}");
        let out = start("r/absent");
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("pud start --send"), "{out:?}");
        assert!(!home.join("r/absent").exists());
    }
}
