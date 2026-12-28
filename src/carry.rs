//! `pud start --send`: a repo's branches and tags to a machine that cannot clone them itself. `pud fetch`: its
//! branches back.
//!
//! For one that cannot reach `origin`, or a repo that has none. The commits go over the ssh connection that pud
//! has, so no git login or key is needed there. All branches and tags go, unpushed commits too, by way of pud's
//! store (`snap::gather`), so that nothing in the repo's own config has a say in where. Files that are not
//! committed stay here.
//!
//! There, a branch arrives as `pud-<this machine>/<branch>`, a remote-tracking ref without a remote. A branch or the
//! work tree of a checkout there is never written by the push: `start::script` takes it from there, and only
//! fast-forwards a clean one. A new checkout is made beside its place and moved there once it is whole, so a send that
//! was cut short leaves nothing that looks like the repo, and goes on where it stopped.
//!
//! `fetch` is the same the other way: the branches of the checkout there become `pud-<that machine>/<branch>` here.

use crate::config::Machine;
use crate::offload;
use crate::read::quote;
use crate::send;
use crate::snap::{self, Guard, first_line};
use crate::ssh;
use crate::start::{Repo, session_part};
use std::path::Path;
use std::process::{Command, Stdio};

/// Where the branches of `machine` go in a checkout elsewhere, under `refs/remotes`.
pub fn space(machine: &str) -> String {
    format!("pud-{}", session_part(machine))
}

/// Shell that sets `$new`: where a checkout for `$dir` is made.
pub const NEW: &str = "new=\"$(dirname \"$dir\")/.$(basename \"$dir\").pud-new\"\n";

/// Prints `dir=<path>`: the checkout at `$dir`, or a new repo at `$new`.
const PREPARE: &str = r#"command -v git >/dev/null || { echo "git is not installed there" >&2; exit 1; }
if [ -e "$dir/.git" ]; then echo "dir=$dir"; exit 0; fi
[ ! -e "$dir" ] || { echo "$show exists and is not a git checkout; move it aside" >&2; exit 1; }
# Left by a git that was killed there.
[ ! -d "$new/.git" ] || find "$new/.git" -name '*.lock' -exec rm -f {} +
mkdir -p "$(dirname "$dir")" && git init -q "$new" && git -C "$new" config receive.shallowUpdate true && echo "dir=$new"
"#;

/// Sends the branches and tags of `repo` to `m`, as `space`. Returns a line that says what went.
pub fn send(m: &Machine, repo: &Repo, space: &str) -> Result<String, String> {
    let place = repo.place(m)?;
    let at = snap::find(&repo.dir)?;
    // Held until the push has ended: another send must not take the refs away under it.
    let sent = snap::gather(&at)?;
    let out = ssh::output(m, None, || send::command(m, &format!("{place}{NEW}{PREPARE}"))).map_err(|e| format!("cannot run ssh: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "cannot make the checkout there"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let dir = text.lines().find_map(|l| l.strip_prefix("dir=")).ok_or("no checkout path came back")?;
    let push = |opts: &[&str], refs: String| {
        let out = ssh::tries(m, || offload::push(m, dir, &sent.store, opts, std::slice::from_ref(&refs), Guard::Plain).output()).map_err(|e| format!("cannot run git: {e}"))?;
        if out.status.success() { Ok(()) } else { Err(offload::push_error(m, &out.stderr)) }
    };
    push(&["--prune"], format!("+{}/heads/*:refs/remotes/{space}/*", snap::SENT)).map_err(|e| format!("sending the repo failed: {e}"))?;
    let mut said = format!("sent {} {} and {} {} to {} as {space}/*; files that are not committed stay here", sent.branches, if sent.branches == 1 { "branch" } else { "branches" }, sent.tags, if sent.tags == 1 { "tag" } else { "tags" }, m.name);
    // Not forced: a tag of the same name there stays what it is.
    if sent.tags > 0 && let Err(e) = push(&[], format!("{}/tags/*:refs/tags/*", snap::SENT)) {
        said += &format!("; but not every tag: {e}");
    }
    Ok(said)
}

/// Shell for scripts that run git in a checkout on another machine, before the first `git`. An agent there may have
/// written its config, and these run outside that agent's sandbox. Hooks, the file system monitor and the lister of borrowed refs
/// are turned off, and submodules are not looked into, as each has a config of its own.
///
/// `safe <dir>` fails when the config of that checkout names another program that git would run, which cannot be turned
/// off without losing the owner's own from their global config, or cannot be read.
pub const GIT: &str = r#"git() {
  GIT_ALLOW_PROTOCOL=${GIT_ALLOW_PROTOCOL:-file:git:http:https:ssh} command git -c core.hooksPath=/dev/null -c core.fsmonitor=false \
    -c core.alternateRefsCommand=true -c submodule.recurse=false -c fetch.recurseSubmodules=false -c log.showSignature=false "$@"
}
safe() {
  more=
  [ "$(git -C "$1" config --type=bool --get extensions.worktreeConfig 2>/dev/null)" != true ] || more=--worktree
  for scope in --local $more; do
    git -C "$1" config "$scope" --includes --name-only --get-regexp '^(core\.(sshcommand|gitproxy|askpass)|credential\.(.*\.)?helper|filter\..*|hook\..*|remote\..*\.(uploadpack|vcs)|gpg\..*program|fetch\.bundleuri)$' >/dev/null 2>&1
    [ $? -eq 1 ] || return 1
  done
}
"#;

/// The script part that takes what `send` left: makes the new checkout on `branch`, or fast-forwards the one there.
/// `$dir`, `$show` and `$url` are set. It warns as `start::FRESHEN` does.
///
/// The branch follows the sent one through the remote `.`, which is the repo itself: a fetch there asks nobody.
pub fn adopt(space: &str, branch: &str, machine: &str) -> String {
    format!("space={} br={} m={}\n{NEW}{ADOPT}", quote(space), quote(branch), quote(machine))
}

const ADOPT: &str = r#"if [ ! -e "$dir/.git" ]; then
  [ ! -e "$dir" ] || { echo "$show exists and is not a git checkout; move it aside" >&2; exit 1; }
  e=$({ git -C "$new" checkout -q -f --no-track -B "$br" "refs/remotes/$space/$br" &&
    git -C "$new" config "branch.$br.remote" . && git -C "$new" config "branch.$br.merge" "refs/remotes/$space/$br" &&
    if [ -n "$url" ]; then git -C "$new" config remote.origin.url "$url" && git -C "$new" config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'; fi &&
    mv "$new" "$dir"; } 2>&1) || { printf 'cannot check out what was sent: %s\n' "$(printf '%s\n' "$e" | paste -sd ' ' -)" >&2; exit 1; }
elif ! safe "$dir"; then
  echo "warn=the git config of $show names a program, which pud does not run, starting on what is there; what was sent is at $space/*"
elif [ -n "$(git -C "$dir" status --porcelain --ignore-submodules=dirty 2>/dev/null)" ]; then
  echo "warn=$show has local changes, starting on what is there; what was sent is at $space/*"
elif ! b=$(git -C "$dir" symbolic-ref -q --short HEAD); then
  echo "warn=$show is on a detached HEAD, starting on what is there; what was sent is at $space/*"
elif ! git -C "$dir" rev-parse -q --verify "refs/remotes/$space/$b" >/dev/null; then
  echo "warn=$show is on $b, which is no branch here, starting on what is there; what was sent is at $space/*"
elif ! git -C "$dir" merge -q --ff-only "refs/remotes/$space/$b" >/dev/null 2>&1; then
  echo "warn=$b in $show has commits that are not here, or files in the way, starting on what is there; pud fetch brings its commits to the machine that sent this, and what was sent is at $space/$b"
elif [ "$b" != "$br" ]; then
  echo "warn=$show is on $b, and the repo here on $br; to switch there: git switch -c $br $space/$br"
fi
"#;

/// What `fetch` found.
#[derive(Debug, Default, PartialEq)]
pub struct Fetched {
    pub branches: usize,
    /// (branch, commits that no branch here has, the last one's subject)
    pub news: Vec<(String, u32, String)>,
    /// Branches that were wanted and did not come.
    pub skipped: usize,
    /// What did not come, and why.
    pub left: Vec<String>,
}

const LOOK: &str = r#"[ -e "$dir/.git" ] || { echo "$show is not there" >&2; exit 1; }
git -C "$dir" for-each-ref --format='ref=%(refname)' refs/heads || exit 1
git -C "$dir" worktree list --porcelain | sed -n 's/^worktree //p' | while IFS= read -r w; do
  [ -d "$w" ] && [ "$(git -C "$w" rev-parse --is-bare-repository 2>/dev/null)" != true ] || continue
  if s=$(safe "$w" && git -C "$w" status --porcelain --ignore-submodules=dirty 2>/dev/null); then [ -z "$s" ] || echo "dirty=$(printf '%s\n' "$s" | wc -l | tr -d ' ') $w"; else echo "unknown=$w"; fi
  [ -z "$(git -C "$w" ls-files -s 2>/dev/null | grep -m 1 "^160000 ")" ] || echo "submodules=$w"
  git -C "$w" symbolic-ref -q HEAD >/dev/null || echo "detached=$w"
done
echo "stash=$(git -C "$dir" stash list | wc -l | tr -d ' ')"
echo "dir=$dir"
"#;

/// Git in the repo here, which can reach only `m`. An agent may have written the config of that repo, so what in it
/// names a program that these commands would run is turned off: hooks, as files and in the config, the lister of borrowed
/// refs, every transport but ssh, bundles (over http, with a credential helper), and fetching a missing object from a
/// remote the config names. Over the environment, as a hook's name can hold a `=`.
fn local(repo: &Path, m: &Machine, dest: &str, args: &[&str]) -> Result<String, String> {
    let no_git = |e: std::io::Error| format!("cannot run git: {e}");
    let run = |args: &[&str], off: &[(String, &str)]| {
        let mut c = Command::new("git");
        snap::clean_env(&mut c);
        c.arg("-C").arg(repo).args(args).envs(offload::git_ssh(m, dest)).env("GIT_ALLOW_PROTOCOL", "ssh").env("LC_ALL", "C");
        c.env("GIT_NO_LAZY_FETCH", "1").env("GIT_ASKPASS", "true").env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
        c.env("GIT_CONFIG_COUNT", off.len().to_string());
        for (i, (k, v)) in off.iter().enumerate() {
            c.env(format!("GIT_CONFIG_KEY_{i}"), k).env(format!("GIT_CONFIG_VALUE_{i}"), v);
        }
        c.output()
    };
    let mut off: Vec<(String, &str)> =
        [("core.hooksPath", "/dev/null"), ("core.alternateRefsCommand", "true"), ("fetch.bundleURI", ""), ("credential.helper", "")].map(|(k, v)| (k.into(), v)).into();
    // Exit 1 is that there are none.
    let hooks = run(&["config", "-z", "--name-only", "--get-regexp", "^hook\\."], &[]).map_err(no_git)?;
    if !hooks.status.success() && hooks.status.code() != Some(1) {
        return Err(first_line(&hooks.stderr, "git config failed"));
    }
    for key in String::from_utf8(hooks.stdout).map_err(|_| "a hook in the git config here has a name that is not UTF-8")?.split('\0') {
        if let Some((hook, _)) = key.rsplit_once('.').filter(|(h, _)| h.contains('.')) {
            off.push((format!("{hook}.enabled"), "false"));
        }
    }
    let out = ssh::tries(m, || run(args, &off)).map_err(no_git)?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    // The others stay in the repo here.
    let far = args[0] == "fetch";
    Err(far.then(|| ssh::git_failure(m, &out.stderr)).flatten().unwrap_or_else(|| first_line(&out.stderr, "git failed")))
}

/// Brings the branches of the checkout of `repo` on `m` here, or only those `named`, as `space`. No branch and no file
/// here changes, and a branch that is gone there stays here as it was last seen.
pub fn fetch(m: &Machine, repo: &Repo, space: &str, named: &[String]) -> Result<Fetched, String> {
    let dest = m.ssh.as_deref().ok_or_else(|| format!("{} is this machine; pud fetch takes another one", m.name))?;
    if let Some(e) = ssh::needs_login(m) {
        return Err(e);
    }
    let look = format!("{}{GIT}{LOOK}", repo.place(m)?);
    let out = ssh::output(m, None, || send::command(m, &look)).map_err(|e| format!("cannot run ssh: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "cannot look at the checkout there"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let value = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
    let dir = value("dir=").ok_or("no checkout path came back")?;
    let all: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("ref=refs/heads/")).collect();
    if let Some(no) = named.iter().find(|n| !all.contains(&n.as_str())) {
        return Err(format!("no branch {no} there; it has {}", if all.is_empty() { "none".into() } else { all.join(", ") }));
    }
    let wanted: Vec<&str> = all.iter().copied().filter(|b| named.is_empty() || named.iter().any(|n| n == b)).collect();
    let mut left = vec![];
    for (key, v) in text.lines().filter_map(|l| l.split_once('=')) {
        match (key, v.split_once(' ')) {
            ("dirty", Some((n, w))) => left.push(format!("{n} {} not committed in {w}, so not fetched", if n == "1" { "file" } else { "files" })),
            ("unknown", _) => left.push(format!("git status fails in {v}, or its git config names a program, which pud does not run, so whether all is committed there is not known")),
            ("submodules", _) => left.push(format!("the submodules in {v} were not looked into")),
            ("detached", _) => left.push(format!("no branch is checked out in {v}, so a commit made on that may be on none; git switch -c <branch> there keeps it")),
            ("stash", _) if v != "0" => left.push(format!("{v} stashed, so not fetched")),
            _ => {}
        }
    }
    let git = |args: &[&str]| local(&repo.dir, m, dest, args);
    // Nothing is pruned, so a branch `a` from before can be where `a/b` has to go.
    let old = git(&["for-each-ref", "--format=%(refname)", &format!("refs/remotes/{space}/")])?;
    let old: Vec<&str> = old.lines().filter_map(|l| l.strip_prefix("refs/remotes/")?.strip_prefix(space)?.strip_prefix('/')).collect();
    let under = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
    let asked = wanted.len();
    let wanted: Vec<&str> = wanted
        .into_iter()
        .filter(|b| {
            if b.contains('\u{fffd}') {
                left.push(format!("branch {b} is not fetched: its name is not UTF-8"));
                return false;
            }
            let stale = old.iter().find(|o| under(o, b) || under(b, o));
            left.extend(stale.map(|o| format!("branch {b} is not fetched: {space}/{o} from an earlier fetch is in its way; if you do not need that, git branch -dr {space}/{o}")));
            stale.is_none()
        })
        .collect();
    let mut found = Fetched { branches: wanted.len(), skipped: asked - wanted.len(), left, ..Default::default() };
    if wanted.is_empty() {
        return Ok(found);
    }
    let pack = format!("--upload-pack={} git upload-pack", ssh::path(m));
    let from = format!("{dest}:{dir}");
    let refs: Vec<String> = wanted.iter().map(|b| format!("+refs/heads/{b}:refs/remotes/{space}/{b}")).collect();
    let mut args = vec!["fetch", "-q", "--no-tags", "--no-write-fetch-head", "--no-recurse-submodules", "--no-auto-maintenance", &pack, &from];
    args.extend(refs.iter().map(String::as_str));
    git(&args).map_err(|e| format!("fetching failed: {e}"))?;
    for b in wanted {
        let at = format!("refs/remotes/{space}/{b}");
        let new: u32 = git(&["rev-list", "--count", &at, "--not", "--branches"])?.parse().unwrap_or(0);
        if new > 0 {
            found.news.push((b.to_string(), new, git(&["log", "-1", "--no-show-signature", "--no-mailmap", "--format=%s", &at])?));
        }
    }
    Ok(found)
}

/// `url` without a secret in it, for the config of a repo elsewhere: over http a token can be the user name too.
pub fn plain_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match host.rsplit_once('@') {
        Some((_, h)) if scheme.to_ascii_lowercase().starts_with("http") => format!("{scheme}://{h}{path}"),
        Some((who, h)) => format!("{scheme}://{}@{h}{path}", who.split(':').next().unwrap_or("")),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_in_a_url_stays_here() {
        for (url, want) in [
            ("https://me:ghp_x@github.com/a/b@c.git", "https://github.com/a/b@c.git"),
            ("https://me:p@ss@host", "https://host"),
            ("HTTPS://ghp_x@host/a", "HTTPS://host/a"),
            ("ssh://git:p@host/x", "ssh://git@host/x"),
            ("https://github.com/a:b@c", "https://github.com/a:b@c"),
            ("ssh://git@host:22/x", "ssh://git@host:22/x"),
            ("git@host:x/y.git", "git@host:x/y.git"),
            ("", ""),
        ] {
            assert_eq!(plain_url(url), want);
        }
    }

    #[test]
    fn a_machine_name_becomes_one_ref_name() {
        assert_eq!(space("my.lap/top x"), "pud-my_lap_top_x");
    }
}
