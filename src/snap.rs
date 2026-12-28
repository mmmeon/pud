//! The working tree as a commit, taken without trusting the repo it is in.
//!
//! An agent may have written the repo, its `.git` included, while pud runs outside the agent's sandbox. So
//! pud never runs git on the repo's own git directory, whose config can name programs to run or another
//! directory to read: it finds the checkout by hand, and copies HEAD and the working tree into a store
//! of its own, `~/.cache/pud/snapshots/<name>-<hash>.git`, with no config but git's defaults. For a jailed
//! run git does that in bubblewrap (`Guard`), seeing the repo read-only, the store, and nothing else. A link
//! inside the repo leads nowhere there, and the repo itself is mounted from an open file that was checked
//! to be the directory `find` saw (`Mount::Pin`), so swapping it for a link gets an error. The push then
//! reads the store alone.

use crate::config;
use crate::offload::key;
use crate::place_files;
use crate::read::quote;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// A store no run has used for this long is deleted by the next run.
const EXPIRE: Duration = Duration::from_secs(7 * 86400);

/// A checkout, found without running git.
#[derive(Debug, Clone, PartialEq)]
pub struct Checkout {
    pub top: PathBuf,
    /// The git directory that holds its history: `top/.git`, or the main checkout's for a worktree.
    pub common: PathBuf,
    /// The directory the command runs in, relative to `top`, or empty.
    pub prefix: String,
    /// `identity` of `top` and `common`.
    pub top_id: String,
    pub common_id: String,
}

/// The working tree as a commit in `store`.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub store: PathBuf,
    pub prefix: String,
    pub commit: String,
    /// The real HEAD, which the checkout there is left on; `None` before the first commit.
    pub head: Option<String>,
    /// Submodules and other repos inside this one, which are left out.
    pub skipped: usize,
}

/// The checkout around `cwd`. A `.git` file is followed only to a worktree directory that names this
/// checkout back, so a planted one cannot make pud read another repo.
pub fn find(cwd: &Path) -> Result<Checkout, String> {
    let cwd = cwd.canonicalize().map_err(|e| format!("cannot read {}: {e}", cwd.display()))?;
    if cwd.to_str().is_none() {
        return Err(format!("{} is not UTF-8, which pud run needs", cwd.display()));
    }
    let (top, meta) = cwd
        .ancestors()
        .find_map(|d| d.join(".git").symlink_metadata().ok().map(|m| (d.to_path_buf(), m)))
        .ok_or_else(|| format!("{} is not in a git checkout; pud run sends one", cwd.display()))?;
    if top.parent().is_none() || config::home().canonicalize().is_ok_and(|h| h.starts_with(&top)) {
        return Err(format!("{} holds your whole home; pud run does not send that", top.display()));
    }
    let dot = top.join(".git");
    let common = if meta.is_dir() {
        dot
    } else {
        let odd = || format!("{} does not lead to a worktree of this checkout; pud run takes a plain checkout or a worktree", dot.display());
        if !meta.is_file() {
            return Err(odd());
        }
        let line = |f: &Path| read_line(f);
        let gitdir = line(&dot).and_then(|s| top.join(s.strip_prefix("gitdir: ")?).canonicalize().ok()).ok_or_else(odd)?;
        let back = line(&gitdir.join("gitdir")).and_then(|s| gitdir.join(s).canonicalize().ok());
        let trees = gitdir.parent().filter(|p| p.ends_with("worktrees")).and_then(Path::parent);
        match trees {
            Some(common) if back.as_deref() == Some(&dot) => common.to_path_buf(),
            _ => return Err(odd()),
        }
    };
    let prefix = cwd.strip_prefix(&top).expect("an ancestor").to_string_lossy().into_owned();
    let (top_id, common_id) = (identity(&top)?.1, identity(&common)?.1);
    Ok(Checkout { top, common, prefix, top_id, common_id })
}

/// A small file of the repo's, such as a `.git` file. A planted pipe or device must not hold pud or fill its memory.
pub fn read_line(f: &Path) -> Option<String> {
    Some(read_small(f, 8192)?.trim_end().to_string())
}

/// The first `max` bytes of a file an agent may have put there.
pub fn read_small(f: &Path, max: u64) -> Option<String> {
    let nonblock = if cfg!(target_os = "macos") { 0x4 } else { 0o4000 };
    let file = std::fs::OpenOptions::new().read(true).custom_flags(nonblock).open(f).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut s = String::new();
    file.take(max).read_to_string(&mut s).ok()?;
    Some(s)
}

/// How the programs that touch the repo are run here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Guard {
    /// As they are: the owner's own run.
    Plain,
    /// In bubblewrap, for a run an agent may have asked for.
    Jail,
}

/// What a guarded program sees besides the system. Later ones lie over earlier ones.
#[derive(Debug, Clone, Copy)]
pub enum Mount<'a> {
    /// A directory of the agent's, which it could swap for a link at any time: opened once, checked to be
    /// the one `find` saw, and mounted from the open file, never by name. Read-only.
    Pin { path: &'a Path, id: &'a str },
    Read(&'a Path),
    Write(&'a Path),
}

impl Guard {
    /// `program`, seeing only the system and `mounts`.
    pub fn command(self, program: &str, mounts: &[Mount], env: &[(&str, &str)]) -> Command {
        if self == Guard::Plain {
            let mut c = Command::new(program);
            clean_env(&mut c);
            c.envs(env.iter().copied());
            return c;
        }
        let (mut script, mut args, mut fd) = (String::new(), Vec::<OsString>::new(), 3);
        for m in mounts {
            let (how, from, to) = match m {
                Mount::Pin { path, id } => {
                    script += &format!(
                        "exec {fd}<{} && [ \"$(stat -L -c %d:%i /proc/self/fd/{fd})\" = {} ] || {{ echo {} >&2; exit 1; }}\n",
                        quote(&path.to_string_lossy()),
                        quote(id),
                        quote(&format!("{} was replaced while pud was using it", path.display())),
                    );
                    fd += 1;
                    ("--ro-bind-fd", OsString::from((fd - 1).to_string()), path)
                }
                Mount::Read(p) => ("--ro-bind", p.as_os_str().to_owned(), p),
                Mount::Write(p) => ("--bind", p.as_os_str().to_owned(), p),
            };
            args.extend([how.into(), from, to.as_os_str().to_owned()]);
        }
        let mut c = Command::new("sh");
        c.arg("-c").arg(script + "exec \"$@\"").args(["sh", "bwrap"]);
        c.args(["--unshare-all", "--unshare-user", "--disable-userns", "--die-with-parent", "--new-session", "--ro-bind", "/usr", "/usr"]);
        for d in ["/bin", "/sbin", "/lib", "/lib64"] {
            match std::fs::read_link(d) {
                Ok(to) => c.arg("--symlink").arg(to).arg(d),
                Err(_) => c.args(["--ro-bind-try", d, d]),
            };
        }
        c.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]).args(args);
        c.args(["--clearenv", "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/nonexistent"]);
        for (k, v) in env {
            c.args(["--setenv", k, v]);
        }
        c.args(["--", program]);
        c
    }
}

/// Device and inode of the directory `p`, which must be a canonical path. Opened first: `p` could be
/// swapped for a link to some other directory, and then the open file's own path says so.
fn identity(p: &Path) -> Result<(File, String), String> {
    let bad = |e: &str| format!("cannot use {}: {e}", p.display());
    let f = File::open(p).map_err(|e| bad(&e.to_string()))?;
    if cfg!(target_os = "linux") && !std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).is_ok_and(|r| r == p) {
        return Err(bad("it was replaced while pud was using it"));
    }
    let m = f.metadata().map_err(|e| bad(&e.to_string()))?;
    let id = format!("{}:{}", m.dev(), m.ino());
    Ok((f, id))
}

/// The checkout, open: the directory `find` saw, or an error.
pub fn open(at: &Checkout) -> Result<File, String> {
    match identity(&at.top)? {
        (f, id) if id == at.top_id => Ok(f),
        _ => Err(format!("{} was replaced while pud was using it", at.top.display())),
    }
}

/// Git's own variables would send it to another repo or config.
pub fn clean_env(c: &mut Command) {
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("GIT_")) {
        c.env_remove(k);
    }
}

/// No config but the store's, and messages this module can read.
pub const GIT_ENV: [(&str, &str); 7] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("LC_ALL", "C"),
    ("GIT_AUTHOR_NAME", "pud"),
    ("GIT_AUTHOR_EMAIL", "pud@localhost"),
    ("GIT_COMMITTER_NAME", "pud"),
    ("GIT_COMMITTER_EMAIL", "pud@localhost"),
];

fn output(c: Command) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&raw(c, &[])?).trim_end_matches('\n').to_string())
}

/// The output of `c`, given `input`, as bytes: a file name need not be UTF-8.
fn raw(mut c: Command, input: &[u8]) -> Result<Vec<u8>, String> {
    let name = c.get_program().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| format!("cannot run {name}: {e}");
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
    // The commands given input print nothing before they have read it. One that fails early says why below.
    let _ = child.stdin.take().expect("piped stdin").write_all(input);
    let out = child.wait_with_output().map_err(failed)?;
    if !out.status.success() {
        return Err(first_line(&out.stderr, "git failed"));
    }
    Ok(out.stdout)
}

pub fn first_line(stderr: &[u8], default: &str) -> String {
    let s = String::from_utf8_lossy(stderr);
    crate::ssh::past_config(&s).lines().find(|l| !l.trim().is_empty()).map_or(default.to_string(), |l| l.trim().to_string())
}

/// pud's cache on this machine: `run` has the copies, `snapshots` the stores.
pub fn cache() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()).map_or_else(|| config::home().join(".cache"), PathBuf::from).join("pud")
}

/// Where the stores are, for one who is about to write there: only the owner may look into the cache, as the sources in it are theirs.
fn stores() -> PathBuf {
    let cache = cache();
    let _ = std::fs::create_dir_all(&cache).and_then(|()| std::fs::set_permissions(&cache, PermissionsExt::from_mode(0o700)));
    cache.join("snapshots")
}

/// The owner's ignore file, which git would not find from the store. The repo's `info/exclude` is not read
/// here: it could be a link to any file of the owner's. Git reads it, in the guard (`take`).
fn excludes() -> String {
    let mut c = Command::new("git");
    clean_env(&mut c);
    c.args(["config", "--global", "--type=path", "--get", "core.excludesFile"]).current_dir("/");
    let global = output(c).ok().map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map_or_else(|| config::home().join(".config"), PathBuf::from).join("git/ignore")
    });
    std::fs::read_to_string(global).unwrap_or_default()
}

/// Deletes stores unused for a week, never `mine`. `pud-lock`'s time is the last use.
fn expire(base: &Path, mine: &Path) {
    for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let old = std::fs::metadata(e.path().join("pud-lock")).and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d > EXPIRE));
        if old && e.path() != mine {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The store of `at`'s repo, made if it is missing, locked for as long as the file is open: worktrees of one repo share it.
fn store(at: &Checkout) -> Result<(PathBuf, File), String> {
    let host = config::hostname();
    let main = if at.common.ends_with(".git") { at.common.parent().unwrap_or(&at.common) } else { &at.common };
    let base = stores();
    let store = base.join(format!("{}.git", key(&host, main)));
    let io = |e: std::io::Error| format!("cannot write {}: {e}", store.display());
    std::fs::create_dir_all(&store).map_err(io)?;
    let lock = std::fs::File::options().create(true).append(true).open(store.join("pud-lock")).map_err(io)?;
    if lock.try_lock().is_err() {
        eprintln!("pud: waiting for another pud that reads or sends this repo");
        lock.lock().map_err(io)?;
    }
    lock.set_modified(SystemTime::now()).map_err(io)?;
    expire(&base, &store);
    if !store.join("HEAD").exists() {
        let mut c = Guard::Plain.command("git", &[], &GIT_ENV);
        output({
            c.args(["init", "-q", "--bare", "--template="]).arg(&store);
            c
        })?;
    }
    Ok((store, lock))
}

/// Where `gather` puts the branches (`heads/`) and tags (`tags/`) in the store.
pub const SENT: &str = "refs/send";

/// A repo's branches and tags in its store, which stays locked while this lives.
#[derive(Debug)]
pub struct Gathered {
    pub store: PathBuf,
    pub branches: usize,
    pub tags: usize,
    _lock: File,
}

/// Copies every branch and tag of `at`'s repo into its store. Nothing in the repo changes.
pub fn gather(at: &Checkout) -> Result<Gathered, String> {
    let (store, _lock) = store(at)?;
    // With what a killed git left there: a lock file would stop every later one.
    let _ = std::fs::remove_dir_all(store.join(SENT));
    for left in ["packed-refs.lock", "shallow.lock"] {
        let _ = std::fs::remove_file(store.join(left));
    }
    let dir = store.to_string_lossy().into_owned();
    let git = |args: &[&str]| {
        let mut env = GIT_ENV.to_vec();
        env.push(("GIT_COMMON_DIR", &dir));
        let mut c = Guard::Plain.command("git", &[], &env);
        c.arg("--git-dir").arg(&store).args(["-c", "core.hooksPath=/dev/null", "-c", "gc.autoDetach=false", "-c", "maintenance.autoDetach=false"]).args(args);
        output(c)
    };
    let failed = |e: String| format!("cannot read the branches of {}: {e}", at.top.display());
    let refs = ["heads", "tags"].map(|k| format!("+refs/{k}/*:{SENT}/{k}/*"));
    git(&["fetch", "-q", "--prune", "--no-tags", "--no-write-fetch-head", "--no-recurse-submodules", "--update-shallow", &at.top.to_string_lossy(), &refs[0], &refs[1]]).map_err(failed)?;
    let count = |k: &str| git(&["for-each-ref", "--format=x", &format!("{SENT}/{k}/")]).map(|t| t.lines().count()).map_err(failed);
    Ok(Gathered { branches: count("heads")?, tags: count("tags")?, store, _lock })
}

/// Commits the working tree of `at` into its store. Nothing in the repo changes.
pub fn take(at: &Checkout, guard: Guard) -> Result<Snapshot, String> {
    let host = config::hostname();
    // Held until the snapshot is made.
    let (store, _lock) = store(at)?;
    let io = |e: std::io::Error| format!("cannot write {}: {e}", store.display());
    std::fs::create_dir_all(store.join("info")).map_err(io)?;
    std::fs::write(store.join("info/exclude"), excludes()).map_err(io)?;

    let me = key(&host, &at.top);
    let index = store.join(format!("index-{me}.work"));
    // Worked on under another name, so that a run cut short leaves none: an index may name an inner repo
    // for a moment, and git runs programs from such a repo's config when it finds it there.
    let done = store.join(format!("index-{me}"));
    for left in [&index, &store.join(format!("index-{me}.work.lock"))] {
        let _ = std::fs::remove_file(left);
    }
    // Nor may git's locks, left by a run that was killed, stop every later one.
    for left in ["head.lock", "snapshot.lock"].map(|f| store.join("refs/pud").join(&me).join(f)).iter().chain(&[store.join("packed-refs.lock"), store.join("shallow.lock")]) {
        let _ = std::fs::remove_file(left);
    }
    let _ = std::fs::rename(&done, &index);
    let index = index.to_string_lossy().into_owned();
    let (store_dir, exclude) = (store.to_string_lossy(), format!("core.excludesFile={}", at.common.join("info/exclude").display()));
    let failed = |e: String| format!("cannot snapshot {}: {e}", at.top.display());
    // What pud itself reads or writes in the store stays read-only for git.
    let keep = ["config", "info/exclude", "pud-lock"].map(|f| store.join(f));
    let command = |args: &[&str]| {
        let mut env = GIT_ENV.to_vec();
        env.extend([("GIT_INDEX_FILE", index.as_str()), ("GIT_COMMON_DIR", &store_dir)]);
        let mut mounts = vec![
            Mount::Pin { path: &at.common, id: &at.common_id },
            Mount::Pin { path: &at.top, id: &at.top_id },
            Mount::Write(&store),
        ];
        mounts.extend(keep.iter().map(|p| Mount::Read(p)));
        let mut c = guard.command("git", &mounts, &env);
        c.arg("--git-dir").arg(&store).arg("--work-tree").arg(&at.top);
        c.args(["-c", "gc.autoDetach=false", "-c", "maintenance.autoDetach=false", "-c", "advice.addEmbeddedRepo=false", "-c", &exclude]).args(args);
        c
    };
    let git = |args: &[&str]| output(command(args));
    let (head_ref, snap_ref) = (format!("refs/pud/{me}/head"), format!("refs/pud/{me}/snapshot"));
    let top = at.top.to_string_lossy();
    let head = match git(&["fetch", "-q", "--no-tags", "--no-write-fetch-head", "--no-recurse-submodules", "--update-shallow", &top, &format!("+HEAD:{head_ref}")]) {
        Ok(_) => Some(git(&["rev-parse", "--verify", &head_ref]).map_err(failed)?),
        Err(e) if e.contains("couldn't find remote ref HEAD") => None,
        Err(e) if guard == Guard::Jail && at.common.join("objects/info/alternates").exists() => {
            return Err(failed(format!("{e}; it borrows history from another repo, which a jailed run cannot see: git repack -a -d, then delete .git/objects/info/alternates")));
        }
        Err(e) => return Err(failed(e)),
    };
    git(&["add", "-A", "--", &top]).map_err(failed)?;
    // Other repos inside this one: only a commit name would arrive, and an index that holds one makes
    // the next `git add` run git in there, with that repo's config.
    let inner = || -> Result<Vec<Vec<u8>>, String> {
        let staged = raw(command(&["ls-files", "-s", "-z"]), &[]).map_err(failed)?;
        let path = |l: &[u8]| l.iter().position(|b| *b == b'\t').map(|i| l[i + 1..].to_vec());
        Ok(staged.split(|b| *b == 0).filter(|l| l.starts_with(b"160000 ")).filter_map(path).collect())
    };
    let repos = inner()?;
    if !repos.is_empty() {
        raw(command(&["update-index", "--force-remove", "-z", "--stdin"]), &[repos.join(&0), vec![0]].concat()).map_err(failed)?;
        if !inner()?.is_empty() {
            return Err(failed("a repo inside it could not be left out".into()));
        }
    }
    let tree = git(&["write-tree"]).map_err(failed)?;
    let mut args = vec!["commit-tree", &tree, "-m", "pud run"];
    if let Some(h) = &head {
        args.extend(["-p", h]);
    }
    let commit = git(&args).map_err(failed)?;
    git(&["update-ref", &snap_ref, &commit]).map_err(failed)?;
    std::fs::rename(&index, &done).map_err(io)?;
    Ok(Snapshot { store, prefix: at.prefix.clone(), commit, head, skipped: repos.len() })
}

/// The command that unpacks a tar from its stdin into `dir`, only `paths`. In a jail it sees `dir` alone.
pub fn unpack(dir: &Path, paths: &[String], guard: Guard) -> Command {
    let mut c = guard.command("tar", &[Mount::Write(dir)], &[]);
    c.args(["-xf", "-", "-C"]).arg(dir).arg("--").args(paths);
    c
}

/// A new directory of pud's own, for what a jailed `--get` brings back. Old ones are of runs that died.
pub fn stage() -> Result<PathBuf, String> {
    let base = stores().with_file_name("get");
    let dir = base.join(std::process::id().to_string());
    for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d > EXPIRE));
        if old || e.path() == dir {
            unstage(&e.path());
        }
    }
    std::fs::create_dir_all(&base).and_then(|()| std::fs::create_dir(&dir)).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    Ok(dir)
}

pub fn unstage(dir: &Path) {
    let _ = place_files::loosen(dir);
    if std::fs::remove_dir_all(dir).is_ok() {
        return;
    }
    // rm goes deeper: it needs neither whole paths nor a descriptor per level.
    let mut rm = Command::new("rm");
    rm.arg("-rf").arg("--").arg(dir);
    if let Err(e) = output(rm) {
        eprintln!("pud: warning: could not delete {}: {e}", dir.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn scratch(name: &str) -> Scratch {
        Scratch::new(name)
    }

    #[test]
    fn a_git_file_is_followed_only_to_a_worktree_that_names_it_back() {
        let d = scratch("find");
        let (main, wt, bad) = (d.join("main/.git/worktrees/wt"), d.join("wt/sub"), d.join("bad"));
        for p in [&main, &wt, &bad] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(d.join("wt/.git"), format!("gitdir: {}\n", main.display())).unwrap();
        std::fs::write(main.join("gitdir"), format!("{}\n", d.join("wt/.git").display())).unwrap();
        let c = find(&wt).unwrap();
        assert_eq!((c.top, c.common, c.prefix.as_str()), (d.join("wt"), d.join("main/.git"), "sub"));
        // Another directory's file pointing at the same worktree, or a link for a .git.
        std::fs::write(bad.join(".git"), format!("gitdir: {}\n", main.display())).unwrap();
        assert!(find(&bad).unwrap_err().contains("does not lead to a worktree"));
        std::fs::remove_file(bad.join(".git")).unwrap();
        std::os::unix::fs::symlink(d.join("main/.git"), bad.join(".git")).unwrap();
        assert!(find(&bad).is_err());
    }

    /// The check runs before bwrap, so this holds where bwrap cannot run.
    #[test]
    fn a_repo_swapped_for_a_link_is_refused() {
        let d = scratch("swap");
        for p in ["repo/.git", "private"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        let at = find(&d.join("repo")).unwrap();
        std::fs::rename(d.join("repo"), d.join("old")).unwrap();
        std::os::unix::fs::symlink("private", d.join("repo")).unwrap();
        assert!(open(&at).unwrap_err().contains("was replaced"));
        for (path, id) in [(&at.top, &at.top_id), (&at.common, &at.common_id)] {
            let e = output(Guard::Jail.command("true", &[Mount::Pin { path, id }], &[])).unwrap_err();
            assert!(e.contains("was replaced") || e.contains("No such file"), "{e}");
        }
        // A real directory in its place is not the one that was checked either.
        std::fs::remove_file(d.join("repo")).unwrap();
        std::fs::create_dir(d.join("repo")).unwrap();
        assert!(open(&at).unwrap_err().contains("was replaced"));
        let e = output(Guard::Jail.command("true", &[Mount::Pin { path: &at.top, id: &at.top_id }], &[])).unwrap_err();
        assert!(e.contains("was replaced"), "{e}");
    }
}
