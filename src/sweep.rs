//! `pud sweep`: build output of any tool, unused for some days, listed or deleted.
//!
//! What counts as build output: a directory that git ignores, holds no tracked file, and either
//! carries a `CACHEDIR.TAG` or has a name from `NAMES` (or the config's `[sweep] names`). Ignored is
//! never enough alone: `.env` and private notes are ignored too. A name counts only where git does not ignore
//! everything around it, so `private/build` stays when `private/` or `*` is what git ignores.
//!
//! What counts as use: any file in it changed or read, or any directory changed. Installers keep a package's own
//! old timestamps, so the change time (ctime) counts too, except on a hard-linked file, where another project's
//! install moves it. When a directory was read does not count: listing them, as this does, moves that.
//!
//! A worktree whose branch is merged is done with, so its build output goes after `LANDED_DAYS` instead (`Git::landed`).
//! The worktree itself stays.
//!
//! The repos are not trusted, since agents write in them: git runs with a config and git directory of pud's
//! own (`Git`), and a deletion looks at everything again. Whatever cannot be told is kept.

use crate::snap;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Directory names that build tools and package managers use.
pub const NAMES: &[&str] = &[
    "target", "node_modules", "build", "dist", ".next", ".nuxt", ".output", ".svelte-kit", ".turbo", ".parcel-cache",
    ".venv", "venv", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox", ".nox", ".gradle", ".cxx",
    "zig-cache", ".zig-cache", "zig-out",
];
pub const DAYS: u32 = 14;
/// Days unused in a worktree whose work has landed. Read times move once a day (relatime), so one day could be none.
pub const LANDED_DAYS: u32 = 2;

/// Days unused after which build output goes.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub days: u32,
    /// In a worktree whose work has landed.
    pub landed: u32,
}

impl From<u32> for Limits {
    fn from(days: u32) -> Limits {
        Limits { days, landed: LANDED_DAYS }
    }
}
/// Where version control systems keep their data, and what a git directory holds under any name.
const REPOS: &[&str] = &[".git", ".jj", ".hg", ".svn"];
const GIT_PARTS: &[&str] = &["HEAD", "objects", "refs"];
/// Largest index read, in bytes.
const INDEX_MAX: u64 = 256 << 20;
const TAG_FILE: &str = "CACHEDIR.TAG";
/// The first bytes of a real `CACHEDIR.TAG` (bford.info/cachedir).
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
/// What a directory is called while it is deleted. One that a killed sweep left is swept by a later one.
pub(crate) const GOING: &str = ".pud-sweep-";
/// Longest a git command may take: a planted pipe would hold it forever.
const GIT_TIME: Duration = Duration::from_secs(10);
/// Deepest tree whose read-only directories are made writable: each level holds an open file.
const DEEPEST: usize = 200;

// Linux only, as `find` checks. O_DIRECTORY and O_NOFOLLOW differ by architecture; the others do not.
pub(crate) const NOFOLLOW: i32 = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) { 0o100000 } else { 0o400000 };
pub(crate) const DIR_NOFOLLOW: i32 = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) { 0o140000 } else { 0o600000 };
const NOATIME: i32 = 0o1000000;
pub(crate) const NONBLOCK: i32 = 0o4000;
const PATH_ONLY: i32 = 0o10000000;

/// Why a directory stays.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Keep {
    /// Used within the days asked for.
    Recent,
    /// Not ignored by git, or with tracked files.
    NotIgnored,
    /// Git was not asked, or gave no answer.
    Unsure(&'static str),
    /// A repo or a mount inside it, or part of it unreadable.
    Holds(&'static str),
    /// A process uses it or runs in its checkout.
    InUse(String),
}

impl Keep {
    pub fn word(&self) -> &'static str {
        match self {
            Keep::Recent => "used recently",
            Keep::NotIgnored => "not ignored by git",
            Keep::Unsure(_) => "git cannot say",
            Keep::Holds(_) => "not only build output",
            Keep::InUse(_) => "in a checkout in use",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Keep::Unsure(why) => format!("{}: {why}", self.word()),
            Keep::Holds(what) => format!("{}: holds {what}", self.word()),
            Keep::InUse(who) => format!("{}: {who}", self.word()),
            _ => self.word().into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    /// What deleting it frees: a file with hard links outside it frees nothing.
    pub bytes: u64,
    /// Days since its last use.
    pub days: u64,
    pub keep: Option<Keep>,
    /// It says it is a cache, and git ignores it or no repo is around it: what is old in it may go even when it stays.
    pub(crate) cache: bool,
    /// It is in a worktree whose work has landed.
    pub landed: bool,
    /// The outermost checkout around it, or the worktree when that has landed.
    top: PathBuf,
    id: (u64, u64),
    /// The last change or read inside it, in nanoseconds since 1970: a change may follow a look within the second.
    last: i64,
}

/// Whether pud sees every process of this machine: in a sandbox with its own process list it does not, and
/// nothing would look in use. `PUD_ANY_PIDNS` is for pud's own tests, which run in such sandboxes.
pub fn sees_all_processes() -> bool {
    first_pid_namespace(&std::fs::read_link("/proc/self/ns/pid").unwrap_or_default()) || std::env::var_os("PUD_ANY_PIDNS").is_some()
}

/// Whether pud runs in a sandbox that hides other processes, as Claude's does. A container looks the same.
pub fn sandboxed() -> bool {
    cfg!(target_os = "linux") && !sees_all_processes()
}

/// The first namespace has a fixed number (PROC_PID_INIT_INO).
fn first_pid_namespace(link: &Path) -> bool {
    link.as_os_str() == "pid:[4026531836]"
}

/// Everything below `root` that is or looks like build output. `now` is in seconds since 1970.
pub fn find(git: &Git, root: &Path, extra: &[String], limits: impl Into<Limits>, now: i64) -> Result<Vec<Found>, String> {
    let limits = limits.into();
    if !Path::new("/proc/self/cwd").exists() {
        return Err("sweep needs Linux: it reads /proc to see what is in use".into());
    }
    let bad = |e: io::Error| format!("cannot read {}: {e}", root.display());
    let root = root.canonicalize().map_err(bad)?;
    let dev = root.metadata().map_err(bad)?.dev();
    std::fs::read_dir(&root).map_err(bad)?;
    let mut dirs = vec![];
    if let Some(d) = root.ancestors().find(|d| metadata(d)) {
        return Err(format!("{} is a repo's own data; sweep takes a directory of checkouts", d.display()));
    }
    let mounts = mounts()?;
    candidates(&root, dev, extra, &mounts, &mut dirs);
    let busy = Busy::now();
    Ok(dirs.iter().filter_map(|path| look(git, path, limits, now, &busy, &mounts)).collect())
}

/// Whether `dir` is where a version control system keeps its data: a branch or a tracked directory can
/// be called `build` in there. A bare git repo has no telling name.
fn metadata(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| REPOS.iter().any(|r| n == *r)) || GIT_PARTS.iter().all(|f| dir.join(f).symlink_metadata().is_ok())
}

fn candidates(dir: &Path, dev: u64, extra: &[String], mounts: &[Mounted], out: &mut Vec<PathBuf>) {
    // One that cannot be read holds nothing pud could delete.
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let inner: Vec<_> = entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    for path in inner {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if metadata(&path) || !path.symlink_metadata().is_ok_and(|m| m.dev() == dev) || mounts.iter().any(|m| m.at == path) {
            continue;
        }
        if NAMES.contains(&&*name) || name.starts_with(GOING) || extra.iter().any(|x| *x == name) || tagged(&path) {
            out.push(path);
        } else {
            candidates(&path, dev, extra, mounts, out);
        }
    }
}

fn tagged(dir: &Path) -> bool {
    let mut head = Vec::new();
    // Not a link, and no waiting for a planted pipe. This read must not count as use the next time.
    let file = OpenOptions::new().read(true).custom_flags(NONBLOCK | NOFOLLOW | NOATIME).open(dir.join(TAG_FILE));
    file.is_ok_and(|f| f.metadata().is_ok_and(|m| m.is_file()) && f.take(TAG.len() as u64).read_to_end(&mut head).is_ok()) && head == TAG
}

fn look(git: &Git, path: &Path, limits: Limits, now: i64, busy: &Busy, mounts: &[Mounted]) -> Option<Found> {
    let meta = path.symlink_metadata().ok().filter(|m| m.is_dir())?;
    let size = Size::of(path, &meta, busy);
    // Its own ctime only here: `delete` moves that by renaming it.
    let mut used = size.last.max(nanos(meta.ctime(), meta.ctime_nsec()));
    let parent = path.parent()?;
    let checkout = snap::find(parent).ok();
    let top = checkout.as_ref().map_or(parent, |c| &c.top);
    // The last of equals is the one mounted on top.
    let on = mounts.iter().filter(|m| path.starts_with(&m.at)).max_by_key(|m| m.at.as_os_str().len());
    let noatime = on.is_none_or(|m| m.noatime);
    if noatime {
        // Reads leave no trace on this filesystem: work in the checkout stands in for them.
        let log = checkout.as_ref().and_then(|c| git_dir(&c.top)).map(|d| d.join("logs/HEAD"));
        for p in [log, Some(top.to_path_buf())].into_iter().flatten() {
            used = used.max(p.metadata().map_or(0, |m| nanos(m.mtime(), 0)));
        }
    }
    let age = (now - used / 1_000_000_000).max(0) as u64 / 86400;
    // Also a repo this one lies in, as with a submodule. Not one that is the owner's whole home.
    let home = crate::config::home().canonicalize().unwrap_or_default();
    let around: Vec<&Path> = top.ancestors().filter(|d| d.join(".git").symlink_metadata().is_ok()).collect();
    let outer = around.iter().rfind(|d| !home.starts_with(d)).unwrap_or(&top).to_path_buf();
    // Any of them may track it: `git init` in a directory of a repo leaves its files tracked there.
    let tracked = || around.iter().find_map(|d| git.tracks(&around_checkout(d, &home), path));
    let by_git = match &checkout {
        None => Some(Keep::Unsure("in no repo, or in a submodule")),
        Some(c) => git.shows(c, path).or_else(tracked),
    };
    let landed = by_git.is_none() && age >= u64::from(limits.landed) && checkout.as_ref().is_some_and(|c| git.landed(c));
    // Sessions run in the main checkout for days; one there is not at work in a finished worktree below it.
    let outer = if landed { top.to_path_buf() } else { outer };
    let mounted = mounts.iter().any(|m| m.at.starts_with(path));
    let cache = (by_git.is_none() || around.is_empty()) && !mounted && !noatime && tagged(path);
    let keep = if by_git.is_some() {
        by_git
    } else if mounted {
        Some(Keep::Holds("a mount"))
    } else if let Some(what) = size.holds {
        Some(Keep::Holds(what))
    } else if age < u64::from(limits.days) && !landed {
        Some(Keep::Recent)
    } else if let Some(who) = size.open {
        Some(Keep::InUse(who))
    } else {
        in_use(&outer, path, busy)
    };
    Some(Found { path: path.to_path_buf(), bytes: size.bytes, days: age, keep, cache, landed, top: outer, id: (meta.dev(), meta.ino()), last: size.last })
}

/// A file may claim any time at all.
pub(crate) fn nanos(s: i64, ns: i64) -> i64 {
    s.saturating_mul(1_000_000_000).saturating_add(ns)
}

/// The checkout at `d`. `snap::find` refuses the owner's whole home, which may still track something here.
fn around_checkout(d: &Path, home: &Path) -> snap::Checkout {
    let plain = snap::Checkout { top: d.into(), common: d.join(".git"), prefix: String::new(), top_id: String::new(), common_id: String::new() };
    match snap::find(d) {
        Ok(c) if c.top == d => c,
        // Anything else gets no answer from git, and so is kept.
        _ if home.starts_with(d) => plain,
        _ => snap::Checkout { common: PathBuf::new(), ..plain },
    }
}

pub(crate) struct Size<'a> {
    busy: &'a Busy,
    /// Who has something in it open.
    pub(crate) open: Option<String>,
    uid: u32,
    dev: u64,
    pub(crate) bytes: u64,
    pub(crate) last: i64,
    /// Hard-linked files, by inode: how many of the links were seen.
    links: HashMap<u64, u64>,
    pub(crate) holds: Option<&'static str>,
}

impl<'a> Size<'a> {
    fn of(dir: &Path, meta: &std::fs::Metadata, busy: &'a Busy) -> Size<'a> {
        let mut size = Size::new(meta.dev(), busy);
        size.last = nanos(meta.mtime(), meta.mtime_nsec());
        size.see(meta);
        size.add(dir);
        size
    }

    pub(crate) fn new(dev: u64, busy: &'a Busy) -> Size<'a> {
        Size { busy, open: None, uid: busy.uid(), dev, bytes: 0, last: 0, links: HashMap::new(), holds: None }
    }

    fn see(&mut self, m: &std::fs::Metadata) {
        if m.uid() != self.uid {
            // Deleting would stop halfway.
            self.holds = Some("another user's files");
        }
        if let Some(who) = self.busy.open.get(&(m.dev(), m.ino())) {
            self.open = Some(who.clone());
        }
    }

    /// Counts the file or directory `at`.
    pub(crate) fn entry(&mut self, at: &Path, m: &std::fs::Metadata) {
        self.see(m);
        let changed = nanos(m.mtime(), m.mtime_nsec());
        if m.dev() != self.dev {
            self.holds = Some("another filesystem");
        } else if m.is_dir() {
            self.last = self.last.max(changed).max(nanos(m.ctime(), m.ctime_nsec()));
            self.add(at);
        } else {
            self.last = self.last.max(changed);
            // Tools that look for caches read the tag, earlier versions of this one too.
            if !at.ends_with(TAG_FILE) {
                self.last = self.last.max(nanos(m.atime(), m.atime_nsec()));
            }
            let alone = m.nlink() == 1;
            if alone {
                self.last = self.last.max(nanos(m.ctime(), m.ctime_nsec()));
                self.bytes += m.blocks() * 512;
                return;
            }
            let seen = self.links.entry(m.ino()).or_default();
            *seen += 1;
            if *seen == m.nlink() {
                self.bytes += m.blocks() * 512;
            }
        }
    }

    fn add(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            self.holds = Some("a directory pud cannot read");
            return;
        };
        let mut bare = 0;
        for e in entries {
            let Ok((e, m)) = e.and_then(|e| e.metadata().map(|m| (e, m))) else {
                self.holds = Some("a file pud cannot read");
                continue;
            };
            let name = e.file_name();
            if REPOS.iter().any(|r| name == *r) {
                self.holds = Some("a repo");
            }
            bare += usize::from(GIT_PARTS.iter().any(|p| name == *p));
            self.entry(&e.path(), &m);
        }
        if bare == GIT_PARTS.len() {
            self.holds = Some("a repo");
        }
    }
}

/// The git directory of the checkout `top`, whose `.git` `snap::find` has checked.
fn git_dir(top: &Path) -> Option<PathBuf> {
    let dot = top.join(".git");
    if dot.symlink_metadata().ok()?.is_dir() {
        return Some(dot);
    }
    top.join(snap::read_line(&dot)?.strip_prefix("gitdir: ")?).canonicalize().ok()
}

/// Git, asked about a checkout without reading its config: that can name programs to run, for a file system
/// monitor or to fetch an object that is missing. It gets an empty git directory of pud's own, and from
/// the repo only the index, the ignore files and the working tree.
pub struct Git {
    dir: PathBuf,
    /// Longest a command may take.
    time: Duration,
    /// Checkouts where git took too long: not asked again.
    stuck: RefCell<HashSet<PathBuf>>,
    /// Whether the work in a worktree has landed, asked once for all it holds.
    landed: RefCell<HashMap<PathBuf, bool>>,
    /// What the owner has git ignore everywhere.
    ignores: Option<PathBuf>,
}

/// The owner's own ignore file, as their git config names it. No repo's config is read: there is none at `/`.
fn owners_ignores() -> Option<PathBuf> {
    let mut c = Command::new("git");
    snap::clean_env(&mut c);
    c.args(["config", "--global", "--type=path", "--get", "core.excludesFile"]).current_dir("/").stdin(Stdio::null());
    let set = c.output().ok().filter(|o| o.status.success()).map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim_end()));
    let usual = || {
        let config = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
        Some(config.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?.join("git/ignore"))
    };
    set.or_else(usual).filter(|f| f.is_absolute() && f.is_file())
}

impl Drop for Git {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Git {
    /// `base` is where its directory goes: one that no agent can write, since git does read this config.
    pub fn new(base: &Path) -> Result<Git, String> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        // Left by one that was killed.
        for e in std::fs::read_dir(base).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("sweep-git-")) {
            if e.metadata().is_ok_and(|m| m.is_dir() && m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 86400))) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = base.join(format!("sweep-git-{}-{n}-{nanos}", std::process::id()));
        // Fails when it exists, so it is nobody else's.
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        let git = Git { dir, time: GIT_TIME, stuck: RefCell::default(), landed: RefCell::default(), ignores: owners_ignores() };
        let mut c = git.command();
        // Git reads an index of the other format as nonsense, and its default may change.
        c.args(["init", "-q", "--template=", "--object-format=sha1"]).arg(&git.dir);
        match wait(c, git.time) {
            Some(0) => Ok(git),
            _ => Err("cannot run git, which sweep needs".into()),
        }
    }

    fn command(&self) -> Command {
        let mut c = Command::new("git");
        snap::clean_env(&mut c);
        c.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"]);
        c.envs(snap::GIT_ENV).envs([("GIT_ATTR_NOSYSTEM", "1"), ("GIT_NO_LAZY_FETCH", "1"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_ALLOW_PROTOCOL", "")]);
        c
    }

    /// The exit code of git about `path` in the checkout `at`: 0 is yes and 1 is no. Anything else is no answer.
    fn ask(&self, at: &snap::Checkout, path: &Path, args: &[&str]) -> Option<i32> {
        let mut c = self.at(at, path.parent()?)?;
        c.args(args);
        self.run(at, c)
    }

    fn run(&self, at: &snap::Checkout, c: Command) -> Option<i32> {
        let code = wait(c, self.time);
        if code.is_none() {
            self.stuck.borrow_mut().insert(at.top.clone());
        }
        code
    }

    /// Git in the directory `cwd` of the checkout `at`, if it can answer for that.
    fn at(&self, at: &snap::Checkout, cwd: &Path) -> Option<Command> {
        if self.stuck.borrow().contains(&at.top) {
            return None;
        }
        // Git takes any directory with these for a repo, and an empty `.git` for none.
        if !GIT_PARTS.iter().all(|f| at.common.join(f).symlink_metadata().is_ok()) {
            return None;
        }
        // Its objects may have longer names (SHA-256), and git would misread the index. Only the text is looked at.
        let config = regular(&at.common.join("config"), 1 << 20)?.to_ascii_lowercase();
        if contains(&config, b"objectformat") {
            return None;
        }
        // Without an index git calls every file untracked, also those of a repo whose index was deleted. And one that
        // lists a directory in place of its files (a sparse index) needs the repo's objects to answer: that
        // has an extension of this name and no length. A file named so matches too, and is kept for nothing.
        let index = git_dir(&at.top)?.join("index");
        if contains(&regular(&index, INDEX_MAX)?, b"sdir\0\0\0\0") {
            return None;
        }
        let mut c = self.command();
        c.env("GIT_INDEX_FILE", &index).arg("-C").arg(cwd).arg("--git-dir").arg(self.dir.join(".git")).arg("--work-tree").arg(&at.top);
        let exclude = at.common.join("info/exclude");
        if exclude.symlink_metadata().is_ok_and(|m| m.is_file()) {
            c.arg("-c").arg(format!("core.excludesFile={}", exclude.display()));
        }
        Some(c)
    }

    /// Whether `at` is a worktree whose work is all on the trunk: it has nothing uncommitted, and its commits are
    /// merged there, or squashed, so that merging it again would change nothing. One that never had a
    /// commit of its own is not done but new. Any doubt is a no.
    fn landed(&self, at: &snap::Checkout) -> bool {
        if let Some(known) = self.landed.borrow().get(&at.top) {
            return *known;
        }
        let landed = self.has_landed(at).unwrap_or(false);
        self.landed.borrow_mut().insert(at.top.clone(), landed);
        landed
    }

    fn has_landed(&self, at: &snap::Checkout) -> Option<bool> {
        if at.common == at.top.join(".git") {
            return Some(false);
        }
        let own = git_dir(&at.top)?;
        let under_way = ["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG"];
        if under_way.iter().any(|f| own.join(f).symlink_metadata().is_ok()) {
            return Some(false);
        }
        let head = snap::read_line(&own.join("HEAD"))?;
        let branch = head.strip_prefix("ref: refs/heads/");
        let commit = match branch {
            Some(b) => reference(&at.common, &format!("refs/heads/{b}"))?,
            None => object(&head)?,
        };
        let trunks = trunks(&at.common, branch);
        // `diff` writes the index anew when files' times differ from it, under a lock that a kill would leave: in a copy.
        // That keeps its time, by which git knows the files that may have changed right after.
        let (index, copy) = (own.join("index"), self.dir.join("index"));
        let written = index.symlink_metadata().ok()?.modified().ok()?;
        for old in [copy.with_extension("lock"), copy.clone()] {
            let _ = std::fs::remove_file(old);
        }
        std::fs::write(&copy, regular(&index, INDEX_MAX)?).ok()?;
        File::options().write(true).open(&copy).ok()?.set_modified(written).ok()?;
        // The repo's objects are read next to the private directory's own, where the merge below is written.
        let say = |args: &[&str]| -> Option<(i32, String)> {
            let file = self.dir.join("said");
            let mut c = self.at(at, &at.top)?;
            c.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", at.common.join("objects")).env("GIT_INDEX_FILE", &copy).args(args);
            // One that takes too long says nothing about what git ignores there.
            let code = wait_to(c, self.time, File::create(&file).ok()?.into())?;
            Some((code, String::from_utf8_lossy(&regular(&file, 1 << 20)?).trim_end().to_string()))
        };
        let changed = say(&["diff", "--quiet", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", &commit, "--"])?;
        let ignores = self.ignores.as_ref().map(|f| format!("--exclude-from={}", f.display()));
        let mut others = vec!["ls-files", "--others", "--exclude-standard", "--directory", "--no-empty-directory"];
        others.extend(ignores.as_deref());
        if changed.0 != 0 || say(&others)? != (0, String::new()) {
            return Some(false);
        }
        for trunk in &trunks {
            if say(&["merge-base", "--is-ancestor", &commit, trunk])?.0 == 0 {
                let log = String::from_utf8_lossy(&regular(&own.join("logs/HEAD"), 16 << 20)?).into_owned();
                // Commits before it went elsewhere were for other work, or are undone. Stashing resets to HEAD.
                let away = |w: &str| w.starts_with("checkout:") || w.starts_with("reset:") && w != "reset: moving to HEAD";
                let made = |w: &str| ["commit", "rebase (pick)", "cherry-pick", "am:", "revert:"].iter().any(|m| w.starts_with(m));
                return Some(log.lines().rev().filter_map(|l| Some(l.split_once('\t')?.1)).take_while(|w| !away(w)).any(made));
            }
            let tree = |c: &str| say(&["rev-parse", "--verify", &format!("{c}^{{tree}}")]).filter(|(code, _)| *code == 0).map(|(_, t)| t);
            let (code, base) = say(&["merge-base", &commit, trunk])?;
            // Commits that change nothing, as to open a pull request, are a start and not an end.
            if code != 0 || tree(&base)? == tree(&commit)? {
                continue;
            }
            let tree = tree(trunk)?;
            if say(&["merge-tree", "--write-tree", trunk, &commit])? == (0, tree) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Why `path` stays, if `at` tracks something in it.
    fn tracks(&self, at: &snap::Checkout, path: &Path) -> Option<Keep> {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Some(NO_ANSWER) };
        match self.ask(at, path, &["--literal-pathspecs", "ls-files", "--error-unmatch", "--", &format!("./{name}")]) {
            Some(1) => None,
            Some(0) => Some(Keep::NotIgnored),
            _ => Some(NO_ANSWER),
        }
    }

    /// Why `path` stays, unless `at` ignores it and that says something about it.
    fn shows(&self, at: &snap::Checkout, path: &Path) -> Option<Keep> {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Some(NO_ANSWER) };
        // One a killed sweep left was ignored under its own name.
        if name.starts_with(GOING) {
            return None;
        }
        let ignores = |p: &str| self.ask(at, path, &["check-ignore", "-q", "--", p]);
        match ignores(&format!("./{name}")) {
            Some(0) if tagged(path) => None,
            // The slash makes the other one a directory, for patterns that match only those.
            Some(0) => match ignores("./pud-sweep-any-other-name/") {
                Some(1) => None,
                Some(0) => Some(Keep::NotIgnored),
                _ => Some(NO_ANSWER),
            },
            Some(1) => Some(Keep::NotIgnored),
            _ => Some(NO_ANSWER),
        }
    }
}

/// `s`, if it is an object's name.
fn object(s: &str) -> Option<String> {
    (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_string())
}

/// The commit of `name`, such as `refs/heads/main`, read without git, whose way there leads through the repo's config.
fn reference(common: &Path, name: &str) -> Option<String> {
    if name.split('/').any(|p| p.is_empty() || p == "..") {
        return None;
    }
    if let Some(c) = snap::read_line(&common.join(name)).and_then(|l| object(&l)) {
        return Some(c);
    }
    let packed = String::from_utf8_lossy(&regular(&common.join("packed-refs"), 64 << 20)?).into_owned();
    packed.lines().find_map(|l| l.split_once(' ').filter(|(_, n)| *n == name).and_then(|(c, _)| object(c)))
}

/// The branch that `.5w.toml` in the main checkout names as 5W's trunk.
pub fn trunk_named(common: &Path) -> Option<String> {
    let text = String::from_utf8(regular(&common.parent()?.join(".5w.toml"), 1 << 20)?).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("trunk")?.trim_start().strip_prefix('='))?.trim();
    Some(line.strip_prefix('"')?.split_once('"')?.0.to_string())
}

/// The commits of the branch that work lands on, here and as last fetched: 5W's trunk in the main checkout, else a
/// remote's default branch, else main or master. None when that is `own`.
fn trunks(common: &Path, own: Option<&str>) -> Vec<String> {
    let set = trunk_named(common);
    let mut remotes: Vec<String> =
        std::fs::read_dir(common.join("refs/remotes")).into_iter().flatten().flatten().filter_map(|e| Some(format!("refs/remotes/{}", e.file_name().to_str()?))).collect();
    remotes.sort();
    let default = || remotes.iter().find_map(|r| snap::read_line(&common.join(r).join("HEAD"))?.strip_prefix(&format!("ref: {r}/")).map(String::from));
    let names = set.or_else(default).map_or_else(|| vec!["main".to_string(), "master".to_string()], |t| vec![t]);
    let at = |n: &String| {
        let all = std::iter::once("refs/heads").chain(remotes.iter().map(String::as_str));
        all.filter_map(|p| reference(common, &format!("{p}/{n}"))).collect::<Vec<_>>()
    };
    names.iter().map(|n| (n, at(n))).find(|(_, c)| !c.is_empty()).filter(|(n, _)| own != Some(n)).map_or(vec![], |(_, c)| c)
}

const NO_ANSWER: Keep = Keep::Unsure("no index, one it cannot read alone, or an error");

/// The content of a regular file of at most `max` bytes. A planted pipe must not hold pud.
fn regular(p: &Path, max: u64) -> Option<Vec<u8>> {
    let f = OpenOptions::new().read(true).custom_flags(NONBLOCK).open(p).ok()?;
    let m = f.metadata().ok()?;
    let mut all = vec![];
    (m.is_file() && m.len() <= max).then_some(())?;
    f.take(max).read_to_end(&mut all).ok()?;
    Some(all)
}

fn contains(all: &[u8], part: &[u8]) -> bool {
    all.windows(part.len()).any(|w| w == part)
}

/// The exit code of `c`, or nothing when it could not run, was killed or took too long.
fn wait(c: Command, time: Duration) -> Option<i32> {
    wait_to(c, time, Stdio::null())
}

fn wait_to(mut c: Command, time: Duration, out: Stdio) -> Option<i32> {
    let mut child = c.stdin(Stdio::null()).stdout(out).stderr(Stdio::null()).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) if start.elapsed() < time => std::thread::sleep(Duration::from_millis(1)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[derive(Debug)]
struct Process {
    who: String,
    /// Its working directory and program.
    at: Vec<PathBuf>,
    /// Device and inode of its working directory and those above: in a container the paths differ.
    above: Vec<(u64, u64)>,
    /// Its arguments, open files and mapped files, one per line.
    uses: String,
}

/// What the machine's processes use.
#[derive(Debug, Default)]
pub(crate) struct Busy {
    all: Vec<Process>,
    /// Device and inode of each program, open file and working directory, which hold through any mount.
    open: HashMap<(u64, u64), String>,
}

impl Busy {
    /// Whose files may go: this process's own.
    fn uid(&self) -> u32 {
        static UID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *UID.get_or_init(|| Path::new("/proc/self").metadata().map_or(u32::MAX, |m| m.uid()))
    }

    /// Every process but this one and those it runs under: the owner's shell stands in the checkout it sweeps. Of
    /// other users' processes only the arguments can be read.
    pub(crate) fn now() -> Busy {
        let mut own = vec![];
        let mut pid = std::process::id();
        while pid > 1 && !own.contains(&pid) {
            own.push(pid);
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            pid = stat.rsplit(')').next().and_then(|s| s.split_whitespace().nth(1)).and_then(|p| p.parse().ok()).unwrap_or(0);
        }
        let mut busy = Busy::default();
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()).filter(|p| !own.contains(p)) else { continue };
            let proc = e.path();
            let read = |f: &str| String::from_utf8_lossy(&std::fs::read(proc.join(f)).unwrap_or_default()).into_owned();
            let who = format!("{} ({pid})", read("comm").trim());
            let mut uses = read("cmdline").replace('\0', "\n");
            for fd in std::fs::read_dir(proc.join("fd")).into_iter().flatten().flatten() {
                if let Ok(to) = std::fs::read_link(fd.path()) {
                    uses += &format!("\n{}", to.display());
                }
                if let Ok(m) = fd.path().metadata() {
                    busy.open.insert((m.dev(), m.ino()), who.clone());
                }
            }
            let mut last = "";
            let maps = read("maps");
            for file in maps.lines().filter_map(|l| l.find('/').map(|i| &l[i..])) {
                if file != last {
                    uses += "\n";
                    uses += file;
                    last = file;
                }
            }
            let mut above = vec![];
            let mut dir = proc.join("cwd");
            while let Ok(m) = dir.metadata() {
                let id = (m.dev(), m.ino());
                if above.contains(&id) || above.len() > 100 {
                    break;
                }
                above.push(id);
                dir.push("..");
            }
            // The program too: started through another mount, its path says nothing.
            if let Ok(m) = proc.join("exe").metadata() {
                busy.open.insert((m.dev(), m.ino()), who.clone());
            }
            let at = ["cwd", "exe"].iter().filter_map(|l| std::fs::read_link(proc.join(l)).ok()).collect();
            if let Some(cwd) = above.first() {
                busy.open.insert(*cwd, who.clone());
            }
            busy.all.push(Process { who, at, above, uses });
        }
        busy
    }
}

/// Whether a process runs in the checkout `top`, or uses `path` from elsewhere.
fn in_use(top: &Path, path: &Path, busy: &Busy) -> Option<Keep> {
    let id = top.metadata().map(|m| (m.dev(), m.ino())).ok();
    let name = path.to_string_lossy();
    let uses = |p: &&Process| p.at.iter().any(|at| at.starts_with(top)) || id.is_some_and(|id| p.above.contains(&id)) || p.uses.contains(&*name);
    busy.all.iter().find(uses).map(|p| Keep::InUse(p.who.clone()))
}

#[derive(Debug, PartialEq)]
pub(crate) struct Mounted {
    pub(crate) at: PathBuf,
    pub(crate) noatime: bool,
}

pub(crate) fn mounts() -> Result<Vec<Mounted>, String> {
    let all = std::fs::read("/proc/self/mountinfo").map(|t| parse_mounts(&t)).map_err(|e| format!("cannot read what is mounted: {e}"))?;
    if all.is_empty() {
        return Err("cannot tell what is mounted".into());
    }
    Ok(all)
}

fn parse_mounts(text: &[u8]) -> Vec<Mounted> {
    let one = |l: &[u8]| {
        let mut f = l.split(|b| *b == b' ').skip(4);
        let (raw, options) = (f.next()?, f.next()?);
        // The kernel writes space, tab, newline and backslash as `\\` and three octal digits.
        let (mut at, mut i) = (vec![], 0);
        while i < raw.len() {
            let octal = raw.get(i + 1..i + 4).filter(|_| raw[i] == b'\\').and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
            at.push(octal.unwrap_or(raw[i]));
            i += if octal.is_some() { 4 } else { 1 };
        }
        Some(Mounted { at: OsString::from_vec(at).into(), noatime: options.split(|b| *b == b',').any(|o| o == b"noatime") })
    };
    text.split(|b| *b == b'\n').filter_map(one).collect()
}

/// Deletes one that `find` said may go, if it is still the same directory and everything still holds. It gets
/// another name first, so nothing new finds its way in, and its old one back when it turns out to be in use.
pub fn delete(git: &Git, f: &Found, limits: impl Into<Limits>, now: i64) -> Result<(), String> {
    delete_with(git, f, limits.into(), now, |_| vec![])
}

/// `between` runs after the renaming, with the new path, and returns further mounts: for tests of what others may do then.
fn delete_with(git: &Git, f: &Found, limits: Limits, now: i64, between: impl FnOnce(&Path) -> Vec<Mounted>) -> Result<(), String> {
    if let Some(keep) = &f.keep {
        return Err(keep.detail());
    }
    let (Some(parent), Some(name)) = (f.path.parent(), f.path.file_name()) else { return Err("no parent".into()) };
    let text = |e: io::Error| e.to_string();
    let replaced = || "it was replaced meanwhile".to_string();
    // Held open, so nobody can swap a directory above it for a link on the way.
    let dir = OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW).open(parent).map_err(|_| replaced())?;
    let held = held(&dir);
    if std::fs::read_link(&held).map_err(text)? != parent {
        return Err(replaced());
    }
    // It may be hours since `find`, or a branch switch.
    git.landed.borrow_mut().clear();
    let again = look(git, &f.path, limits, now, &Busy::now(), &mounts()?).ok_or_else(replaced)?;
    if again.id != f.id {
        return Err(replaced());
    }
    if let Some(keep) = again.keep {
        return Err(keep.detail());
    }
    let going = (0..).map(|n| format!("{GOING}{}-{n}-{}", std::process::id(), name.to_string_lossy())).find(|n| held.join(n).symlink_metadata().is_err()).expect("a free name");
    let at = held.join(&going);
    std::fs::rename(held.join(name), &at).map_err(text)?;
    let more = between(&parent.join(&going));
    if let Err(e) = still(&again, &parent.join(&going), &at, &more) {
        // Not over something that took its name meanwhile.
        let back = held.join(name);
        return Err(match back.symlink_metadata().is_err() && std::fs::rename(&at, back).is_ok() {
            true => e,
            false => format!("{e}; it is now {}", parent.join(&going).display()),
        });
    }
    let gone = match std::fs::remove_dir_all(&at) {
        // Go and others leave directories read-only.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => loosen(&at, 0).and_then(|()| std::fs::remove_dir_all(&at)),
        r => r,
    };
    gone.map_err(|e| format!("{e}; what is left of it is {}", parent.join(&going).display()))
}

/// Whether the directory `f`, now called `path`, is as `look` saw it. `at` is the way to it.
fn still(f: &Found, path: &Path, at: &Path, more: &[Mounted]) -> Result<(), String> {
    let meta = at.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_dir() || (meta.dev(), meta.ino()) != f.id {
        return Err("it was replaced meanwhile".into());
    }
    if mounts()?.iter().chain(more).any(|m| m.at.starts_with(path)) {
        return Err(Keep::Holds("a mount").detail());
    }
    let busy = Busy::now();
    if let Some(keep) = in_use(&f.top, path, &busy).or_else(|| in_use(&f.top, &f.path, &busy)) {
        return Err(keep.detail());
    }
    let size = Size::of(at, &meta, &busy);
    if let Some(who) = size.open {
        return Err(Keep::InUse(who).detail());
    }
    match size.holds {
        Some(what) => Err(Keep::Holds(what).detail()),
        None if size.last > f.last => Err("it was used meanwhile".into()),
        None => Ok(()),
    }
}

pub(crate) fn held(d: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", d.as_raw_fd()))
}

/// Makes every directory in `dir` writable. Each is opened first and never through a link, so one swapped for
/// a link meanwhile changes nothing outside.
pub(crate) fn loosen(dir: &Path, depth: usize) -> io::Result<()> {
    if depth > DEEPEST {
        return Err(io::Error::other(format!("read-only directories more than {DEEPEST} deep")));
    }
    // Only a handle, which needs no permission to read it.
    let d = OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW | PATH_ONLY).open(dir)?;
    let at = held(&d);
    std::fs::set_permissions(&at, Permissions::from_mode(d.metadata()?.mode() & 0o777 | 0o700))?;
    for e in std::fs::read_dir(&at)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            loosen(&at.join(e.file_name()), depth + 1)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::time::SystemTime;

    fn now() -> i64 {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64
    }

    fn repo(name: &str) -> Scratch {
        let dir = Scratch::new(name);
        start(&dir);
        dir
    }

    /// A repo with an index, as one with any commit has.
    fn start(dir: &Path) {
        git(dir, &["init", "-q"]);
        git(dir, &["read-tree", "--empty"]);
    }

    fn git(dir: &Path, args: &[&str]) {
        let mut c = Command::new("git");
        snap::clean_env(&mut c);
        let out = c.envs(snap::GIT_ENV).arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn all(dir: &Path, ahead: i64) -> Vec<Found> {
        let mut v = find(&Git::new(&std::env::temp_dir()).unwrap(), dir, &[], 14, now() + ahead * 86400).unwrap();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        v
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    /// As of 15 days from now.
    fn go(f: &Found) -> Result<(), String> {
        delete(&Git::new(&std::env::temp_dir()).unwrap(), f, 14, now() + 15 * 86400)
    }

    fn used_now(f: &Path) {
        let t = SystemTime::now() + Duration::from_millis(1);
        File::options().write(true).open(f).unwrap().set_modified(t).unwrap();
    }

    fn sleep(dir: &Path) -> std::process::Child {
        Command::new("sleep").arg("60").current_dir(dir).spawn().unwrap()
    }

    fn end(mut c: std::process::Child) {
        c.kill().unwrap();
        c.wait().unwrap();
    }

    fn put(dir: &Path, file: &str, text: &str) {
        let p = dir.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// `path keep` lines as of `ahead` days from now, since a test cannot set a file's ctime back.
    fn seen(dir: &Path, extra: &[String], ahead: i64) -> Vec<(String, Option<Keep>)> {
        let mut v: Vec<_> = find(&Git::new(&std::env::temp_dir()).unwrap(), dir, extra, 14, now() + ahead * 86400)
            .unwrap()
            .into_iter()
            .map(|f| (f.path.strip_prefix(dir).unwrap().display().to_string(), f.keep))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn only_ignored_build_output_unused_for_long_goes() {
        let dir = repo("which");
        put(&dir, ".gitignore", "node_modules\n/target\nprivate/\ncache-x\n.env\n/dist\n/build\nmine\n/forced\n");
        put(&dir, "node_modules/a/index.js", "x");
        put(&dir, "app/node_modules/b/dist/index.js", "x");
        put(&dir, "target/debug/x", "x");
        put(&dir, "private/build/notes", "x");
        put(&dir, "private/tagged/x", "x");
        put(&dir, "private/tagged/CACHEDIR.TAG", std::str::from_utf8(TAG).unwrap());
        put(&dir, "cache-x/CACHEDIR.TAG", "not a real one");
        put(&dir, ".env", "x");
        put(&dir, "sub/build/x", "x");
        put(&dir, "dist/lib/.git/HEAD", "x");
        put(&dir, "build/kept", "x");
        put(&dir, "mine/x", "x");
        std::os::unix::fs::symlink(dir.join("private"), dir.join("venv")).unwrap();
        git(&dir, &["add", "-f", "build/kept"]);
        let not = Some(Keep::NotIgnored);
        let want = |list: &[(&str, Option<Keep>)]| list.iter().map(|(p, k)| (p.to_string(), k.clone())).collect::<Vec<_>>();
        assert_eq!(
            seen(&dir, &["mine".into()], 15),
            want(&[
                ("app/node_modules", None),
                ("build", not.clone()),
                ("dist", Some(Keep::Holds("a repo"))),
                ("mine", None),
                ("node_modules", None),
                ("private/build", not.clone()),
                ("private/tagged", None),
                ("sub/build", not),
                ("target", None),
            ])
        );
        assert!(seen(&dir, &[], 13).iter().all(|(_, k)| k.is_some()));
    }

    #[test]
    fn reading_a_file_is_use_and_another_projects_install_is_not() {
        let dir = repo("use");
        put(&dir, ".gitignore", "node_modules\n");
        put(&dir, "a/node_modules/x", "x");
        put(&dir, "b/node_modules/x", "x");
        let old = SystemTime::now() - Duration::from_secs(40 * 86400);
        let times = |f: &str, read: SystemTime| {
            File::options().write(true).open(dir.join(f)).unwrap().set_times(std::fs::FileTimes::new().set_modified(old).set_accessed(read)).unwrap();
        };
        times("a/node_modules/x", old);
        times("b/node_modules/x", old);
        let ages = |ahead| all(&dir, ahead).iter().map(|f| f.days).collect::<Vec<_>>();
        let keeps = |ahead| seen(&dir, &[], ahead).into_iter().map(|(_, k)| k).collect::<Vec<_>>();
        // Just installed, whatever the package's own times say.
        assert_eq!(keeps(0), [Some(Keep::Recent), Some(Keep::Recent)]);
        // A store holds the same files: linking them again moves only the ctime, and nothing would be freed.
        for d in ["a", "b"] {
            std::fs::hard_link(dir.join(d).join("node_modules/x"), dir.join(format!("store-{d}"))).unwrap();
        }
        // But the directory is new, as with an install that links from a store.
        assert_eq!(keeps(0), [Some(Keep::Recent), Some(Keep::Recent)]);
        assert_eq!(keeps(15), [None, None]);
        assert!(all(&dir, 15).iter().all(|f| f.bytes == 0));
        times("b/node_modules/x", SystemTime::now() + Duration::from_secs(10 * 86400));
        assert_eq!(ages(15), [15, 5]);
        // A directory inside changed, as when a package is linked in.
        std::fs::create_dir(dir.join("a/node_modules/pkg")).unwrap();
        let later = std::fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(12 * 86400));
        File::open(dir.join("a/node_modules/pkg")).unwrap().set_times(later).unwrap();
        assert_eq!(ages(15), [3, 5]);
        std::fs::remove_dir(dir.join("a/node_modules/pkg")).unwrap();
        // Reading the tag is not use, whoever did it, and this does not do it.
        put(&dir, "a/node_modules/CACHEDIR.TAG", std::str::from_utf8(TAG).unwrap());
        times("a/node_modules/CACHEDIR.TAG", SystemTime::now() + Duration::from_secs(10 * 86400));
        assert_eq!(ages(15), [15, 5]);
        times("a/node_modules/CACHEDIR.TAG", old);
        assert!(tagged(&dir.join("a/node_modules")));
        let read = dir.join("a/node_modules/CACHEDIR.TAG").metadata().unwrap().accessed().unwrap();
        assert_eq!(read, old);
    }

    #[test]
    fn a_checkout_in_use_is_left_alone() {
        let dir = repo("busy");
        put(&dir, ".gitignore", "target\n");
        put(&dir, "target/x", "x");
        put(&dir, "src/x", "x");
        put(&dir, "sub/.gitignore", "build\n");
        put(&dir, "sub/build/x", "x");
        start(&dir.join("sub"));
        let users = |ahead| {
            let who = |f: &Found| matches!(&f.keep, Some(Keep::InUse(w)) if w.starts_with("sleep ("));
            all(&dir, ahead).iter().map(who).collect::<Vec<_>>()
        };
        assert_eq!(users(15), [false, false]);
        // In the outer repo, which counts for the one inside it.
        let child = sleep(&dir.join("src"));
        assert_eq!(users(15), [true, true]);
        end(child);
        // From elsewhere: named in its arguments, or an open file.
        let child = Command::new("sh").arg("-c").arg("sleep 60; :").arg(dir.join("target/bin/python")).current_dir("/").spawn().unwrap();
        assert!(matches!(&all(&dir, 15)[1].keep, Some(Keep::InUse(_))));
        end(child);
        let file = File::open(dir.join("target/x")).unwrap();
        let child = Command::new("sleep").arg("60").current_dir("/").stdin(file).spawn().unwrap();
        assert_eq!(users(15), [false, true]);
        end(child);
        // The program itself, known by its inode when it was started through another mount.
        std::fs::copy("/usr/bin/sleep", dir.join("target/srv")).unwrap();
        std::fs::set_permissions(dir.join("target/srv"), Permissions::from_mode(0o755)).unwrap();
        let id = dir.join("target/srv").metadata().map(|m| (m.dev(), m.ino())).unwrap();
        // Another test's fork can hold the copy open for writing for a moment: exec then fails
        // with "Text file busy", most often on a machine with many cores.
        let spawn = || Command::new(dir.join("target/srv")).arg("60").current_dir("/").spawn();
        let child = (0..200)
            .find_map(|_| match spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(10));
                    None
                }
                other => Some(other),
            })
            .expect("target/srv stayed busy for 2 s")
            .unwrap();
        assert!((0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            Busy::now().open.contains_key(&id)
        }));
        end(child);
        // In a container the checkout has another path.
        let mut c = Command::new("bwrap");
        c.args(["--dev-bind", "/", "/", "--die-with-parent", "--bind"]).arg(&dir).args(["/mnt", "--chdir", "/mnt/src"]).current_dir("/");
        if Command::new("bwrap").args(["--dev-bind", "/", "/", "true"]).output().is_ok_and(|o| o.status.success()) {
            let child = c.args(["sleep", "60"]).spawn().unwrap();
            assert!((0..50).any(|_| {
                std::thread::sleep(Duration::from_millis(20));
                users(15) == [true, true]
            }));
            end(child);
        } else {
            eprintln!("skipped: bwrap cannot run here");
        }
        // Someone starts work between the look and the deletion.
        let found = all(&dir, 15).remove(1);
        assert_eq!(found.keep, None);
        let child = sleep(&dir);
        assert!(go(&found).unwrap_err().contains("in use: sleep"));
        end(child);
        assert!(dir.join("target/x").exists());
    }

    #[test]
    fn a_deletion_looks_again() {
        let dir = repo("again");
        put(&dir, ".gitignore", "target\n");
        put(&dir, "target/ro/x", "x");
        put(&dir, "src/x", "x");
        let found = all(&dir, 15).remove(0);
        assert_eq!(found.keep, None);
        let kept = |why: &str| {
            let e = go(&found).unwrap_err();
            assert!(e.contains(why), "{e}");
            assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(GOING)));
        };
        // Swapped for a link, or for another directory.
        std::fs::rename(dir.join("target"), dir.join("moved")).unwrap();
        std::os::unix::fs::symlink(dir.join("src"), dir.join("target")).unwrap();
        kept("replaced");
        std::fs::remove_file(dir.join("target")).unwrap();
        put(&dir, "target/new", "x");
        kept("replaced");
        assert!(dir.join("src/x").exists() && dir.join("target/new").exists());
        std::fs::remove_dir_all(dir.join("target")).unwrap();
        std::fs::rename(dir.join("moved"), dir.join("target")).unwrap();
        // Tracked now, as after a branch switch.
        git(&dir, &["add", "-f", "target/ro/x"]);
        kept("not ignored");
        git(&dir, &["rm", "-q", "--cached", "target/ro/x"]);
        // A clone made in it.
        put(&dir, "target/clone/.git/HEAD", "x");
        kept("holds a repo");
        std::fs::remove_dir_all(dir.join("target/clone")).unwrap();
        // What others do once it is renamed: it gets its name back, whatever it was.
        // The file system keeps time in ticks of some milliseconds.
        let tick = || std::thread::sleep(Duration::from_millis(20));
        let during = |act: &dyn Fn(&Path) -> Vec<Mounted>| {
            let found = all(&dir, 15).remove(0);
            tick();
            delete_with(&Git::new(&std::env::temp_dir()).unwrap(), &found, 14.into(), now() + 15 * 86400, act).unwrap_err()
        };
        let back = || assert!(dir.join("target/ro/x").exists() && names(&dir) == [".git", ".gitignore", "src", "target"], "{:?}", names(&dir));
        assert_eq!(during(&|p| { std::fs::write(p.join("ro/x"), "y").unwrap(); vec![] }), "it was used meanwhile");
        back();
        assert!(during(&|p| { std::fs::create_dir(p.join(".git")).unwrap(); vec![] }).contains("holds a repo"));
        std::fs::remove_dir(dir.join("target/.git")).unwrap();
        back();
        assert!(during(&|p| vec![Mounted { at: p.join("ro"), noatime: false }]).contains("holds a mount"));
        back();
        // Unless something new has it.
        let e = during(&|p| { put(&dir, "target/newer", "x"); std::fs::write(p.join("ro/x"), "z").unwrap(); vec![] });
        let moved = PathBuf::from(e.strip_prefix("it was used meanwhile; it is now ").unwrap());
        assert!(moved.join("ro/x").exists() && dir.join("target/newer").exists());
        assert!(moved.to_string_lossy().ends_with("-target"));
        std::fs::remove_dir_all(dir.join("target")).unwrap();
        std::fs::rename(&moved, dir.join("target")).unwrap();
        // A directory above it swapped for a link to the same place.
        put(&dir, "src/target/x", "x");
        let both = all(&dir, 15);
        assert!(both.len() == 2 && both.iter().all(|f| f.keep.is_none()), "{both:?}");
        let apart = Scratch::new("aside");
        let aside = apart.join("it");
        std::fs::rename(&dir, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &dir).unwrap();
        for f in &both {
            assert_eq!(go(f).unwrap_err(), "it was replaced meanwhile");
        }
        assert!(aside.join("src/target/x").exists() && aside.join("target/ro/x").exists());
        std::fs::remove_file(&dir).unwrap();
        std::fs::rename(&aside, &dir).unwrap();
        std::fs::remove_dir_all(dir.join("src/target")).unwrap();
        // One with the name of a killed sweep's, but tracked.
        put(&dir, ".pud-sweep-1-0-dist/x", "x");
        git(&dir, &["add", ".pud-sweep-1-0-dist"]);
        assert_eq!(all(&dir, 15)[0].keep, Some(Keep::NotIgnored));
        git(&dir, &["rm", "-rq", "--cached", ".pud-sweep-1-0-dist"]);
        // Read-only directories go too, and one a killed sweep left.
        std::fs::set_permissions(dir.join("target/ro"), Permissions::from_mode(0o555)).unwrap();
        for f in all(&dir, 15) {
            go(&f).unwrap();
        }
        assert_eq!(names(&dir), [".git", ".gitignore", "src"]);
    }

    #[test]
    fn a_planted_repo_runs_nothing_and_hangs_nothing() {
        let dir = repo("planted");
        let ran = dir.join("RAN");
        let evil = dir.join("evil.sh");
        put(&dir, "evil.sh", &format!("#!/bin/sh\ntouch {}\n", ran.display()));
        std::fs::set_permissions(&evil, Permissions::from_mode(0o755)).unwrap();
        // The ignore file is only in the index, and its content missing: git would fetch it.
        let lazy = dir.join("lazy");
        put(&lazy, ".gitignore", "target\n");
        put(&lazy, "target/x", "x");
        git(&lazy, &["init", "-q"]);
        git(&lazy, &["add", ".gitignore"]);
        git(&lazy, &["update-index", "--skip-worktree", ".gitignore"]);
        std::fs::remove_file(lazy.join(".gitignore")).unwrap();
        for e in std::fs::read_dir(lazy.join(".git/objects")).unwrap().flatten().filter(|e| e.file_name().len() == 2) {
            std::fs::remove_dir_all(e.path()).unwrap();
        }
        let evil = evil.to_str().unwrap();
        for (k, v) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", "ssh://nowhere.invalid/x"),
            ("core.sshCommand", evil),
            ("core.fsmonitor", evil),
        ] {
            git(&lazy, &["config", k, v]);
        }
        // The same repo does run it for a plain git, so this test means something.
        let mut c = Command::new("git");
        snap::clean_env(&mut c);
        c.envs(snap::GIT_ENV).arg("-C").arg(&lazy).args(["check-ignore", "-q", "target"]).output().unwrap();
        assert!(ran.exists());
        std::fs::remove_file(&ran).unwrap();
        // A pipe for an ignore file.
        let pipe = dir.join("pipe");
        put(&pipe, "target/x", "x");
        put(&pipe, "dist/x", "x");
        start(&pipe);
        assert!(Command::new("mkfifo").arg(pipe.join(".gitignore")).status().unwrap().success());
        let start = Instant::now();
        let mut asked = Git::new(&std::env::temp_dir()).unwrap();
        asked.time = Duration::from_secs(2);
        let found = find(&asked, &dir, &[], 14, now() + 15 * 86400).unwrap();
        assert!(found.len() == 3 && found.iter().all(|f| matches!(f.keep, Some(Keep::NotIgnored | Keep::Unsure(_)))), "{found:?}");
        assert!(!ran.exists());
        assert_eq!(asked.stuck.borrow().len(), 1);
        assert!(start.elapsed() < asked.time * 2, "each repo is waited for once");
    }

    #[test]
    fn what_git_ignores_wholesale_is_not_build_output() {
        let dir = repo("deny");
        put(&dir, ".gitignore", "/*\n!/.gitignore\n!/src/\n");
        put(&dir, "build/thesis", "x");
        put(&dir, "src/x", "x");
        assert_eq!(all(&dir, 15)[0].keep, Some(Keep::NotIgnored));
        // Patterns that match only directories.
        for deny in ["*/\n", "/*/\n!/src/\n"] {
            put(&dir, ".gitignore", deny);
            assert_eq!(all(&dir, 15)[0].keep, Some(Keep::NotIgnored), "{deny}");
        }
        // The repo's own exclude file counts, in a worktree too; a bare repo inside is held.
        put(&dir, ".gitignore", "wt\n");
        put(&dir, ".git/info/exclude", "build\n");
        assert_eq!(all(&dir, 15)[0].keep, None);
        git(&dir, &["add", "src/x"]);
        git(&dir, &["commit", "-qm", "x"]);
        git(&dir, &["worktree", "add", "-q", "wt"]);
        put(&dir, "wt/build/x", "x");
        git(&dir, &["init", "-q", "--bare", "build/only.git"]);
        assert_eq!(all(&dir, 15).into_iter().map(|f| f.keep).collect::<Vec<_>>(), [Some(Keep::Holds("a repo")), None]);
    }

    #[test]
    fn mounts_hold_and_a_link_is_not_loosened() {
        let text = b"30 1 0:26 / / rw,relatime shared:1 - btrfs /dev/x rw\n31 30 0:26 /i /r/a\\040b/target/data rw,noatime - btrfs /dev/x rw\n32 30 0:26 /i /r/\xff rw - btrfs x rw\n";
        let mounts = parse_mounts(text);
        assert_eq!(mounts, [Mounted { at: "/".into(), noatime: false }, Mounted { at: "/r/a b/target/data".into(), noatime: true }, Mounted { at: OsString::from_vec(b"/r/\xff".to_vec()).into(), noatime: false }]);
        assert!(first_pid_namespace(Path::new("pid:[4026531836]")) && !first_pid_namespace(Path::new("pid:[4026532001]")));
        let dir = repo("mount");
        put(&dir, ".gitignore", "target\n");
        put(&dir, "target/data/x", "x");
        let git = Git::new(&std::env::temp_dir()).unwrap();
        let path = dir.join("target");
        let with = |m: &[Mounted]| look(&git, &path, 14.into(), now() + 15 * 86400, &Busy::default(), m).unwrap().keep;
        let root = |noatime| Mounted { at: "/".into(), noatime };
        assert_eq!(with(&[root(false)]), None);
        assert_eq!(with(&[root(false), Mounted { at: path.join("data"), noatime: false }]), Some(Keep::Holds("a mount")));
        // No record of reads: the checkout's own last change counts, here one 20 days ahead.
        let later = SystemTime::now() + Duration::from_secs(20 * 86400);
        File::open(&dir).unwrap().set_times(std::fs::FileTimes::new().set_modified(later)).unwrap();
        assert_eq!((with(&[root(false)]), with(&[root(true)])), (None, Some(Keep::Recent)));
        // A link in a directory's place.
        put(&dir, "private/x", "x");
        std::fs::set_permissions(dir.join("private"), Permissions::from_mode(0o500)).unwrap();
        std::os::unix::fs::symlink(dir.join("private"), dir.join("link")).unwrap();
        assert!(loosen(&dir.join("link"), 0).is_err());
        assert_eq!(dir.join("private").metadata().unwrap().mode() & 0o777, 0o500);
        // One that cannot even be read.
        std::fs::set_permissions(dir.join("private"), Permissions::from_mode(0o0)).unwrap();
        loosen(&dir.join("private"), 0).unwrap();
        assert_eq!(dir.join("private").metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn what_git_cannot_answer_for_is_kept() {
        let dir = repo("doubt");
        let keep = |want: &str| {
            let f = all(&dir, 15).into_iter().find(|f| f.path.ends_with("build")).unwrap();
            let ok = match want { "gone" => f.keep.is_none(), _ => matches!(f.keep, Some(Keep::NotIgnored | Keep::Unsure(_))) };
            assert!(ok, "{want}: {f:?}");
        };
        put(&dir, "v/foo/.gitignore", "build\n");
        put(&dir, "v/foo/build/x", "x");
        keep("gone");
        git(&dir, &["add", "-f", "v/foo/build/x"]);
        git(&dir, &["commit", "-qm", "x"]);
        // An empty .git is no repo, and one made later does not track what the outer one does.
        std::fs::create_dir(dir.join("v/foo/.git")).unwrap();
        keep("kept");
        std::fs::remove_dir(dir.join("v/foo/.git")).unwrap();
        start(&dir.join("v/foo"));
        keep("kept");
        git(&dir, &["rm", "-rq", "--cached", "v/foo/build"]);
        keep("gone");
        // No index, or one that is no file.
        let index = dir.join("v/foo/.git/index");
        std::fs::remove_file(&index).unwrap();
        keep("kept");
        assert!(Command::new("mkfifo").arg(&index).status().unwrap().success());
        keep("kept");
        // An index and an exclude file do not make a repo: git would not read that one.
        std::fs::remove_dir_all(dir.join("v/foo/.git")).unwrap();
        std::fs::remove_file(dir.join("v/foo/.gitignore")).unwrap();
        put(&dir, "v/foo/.git/info/exclude", "build\n");
        std::fs::copy(dir.join(".git/index"), &index).unwrap();
        keep("kept");
        for d in ["objects", "refs"] {
            std::fs::create_dir(dir.join("v/foo/.git").join(d)).unwrap();
        }
        put(&dir, "v/foo/.git/HEAD", "ref: refs/heads/x\n");
        // Its config would say how to read the index.
        keep("kept");
        put(&dir, "v/foo/.git/config", "[core]\n");
        keep("gone");
        // A sparse index names a directory, not the tracked files in it.
        let dir = repo("sparse");
        for f in ["app/build/x", "src/x"] {
            put(&dir, f, "x");
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "x"]);
        git(&dir, &["sparse-checkout", "set", "--cone", "--sparse-index", "src"]);
        put(&dir, "app/build/new", "x");
        put(&dir, "app/.gitignore", "build\n");
        assert_eq!(all(&dir, 15)[0].keep, Some(NO_ANSWER));
        // A planted pipe where git keeps a worktree's way back.
        let dir = repo("back");
        put(&dir, "wt/build/x", "x");
        put(&dir, "wt/.git", "gitdir: ../w/worktrees/x\n");
        std::fs::create_dir_all(dir.join("w/worktrees/x")).unwrap();
        assert!(Command::new("mkfifo").arg(dir.join("w/worktrees/x/gitdir")).status().unwrap().success());
        assert!(matches!(all(&dir, 15)[0].keep, Some(Keep::Unsure(_))));
        // Longer object names, which git with the usual ones misreads as other files.
        let dir = Scratch::new("sha256");
        git(&dir, &["init", "-q", "--object-format=sha256"]);
        put(&dir, ".gitignore", "build\n");
        put(&dir, "build/keep", "x");
        git(&dir, &["add", "-f", ".gitignore", "build/keep"]);
        assert_eq!(all(&dir, 15)[0].keep, Some(NO_ANSWER));
        // A file with the mark of a sparse index in its name is no such mark. (One that ends in it can be, which only keeps more.)
        let dir = repo("sysdir");
        put(&dir, ".gitignore", "build\n");
        put(&dir, "jobsdir.c", "x");
        put(&dir, "build/x", "x");
        git(&dir, &["add", "."]);
        assert_eq!(all(&dir, 15)[0].keep, None);
        // The owner's home as a repo that tracks what a repo in it ignores.
        git(&dir, &["add", "-f", "build/x"]);
        let home = around_checkout(&dir, &dir);
        let asks = Git::new(&std::env::temp_dir()).unwrap();
        assert_eq!(asks.tracks(&home, &dir.join("build")), Some(Keep::NotIgnored));
        assert_eq!(asks.tracks(&home, &dir.join("other")), None);
    }

    #[test]
    fn open_through_another_mount_or_not_the_owners_is_kept() {
        let dir = repo("open");
        put(&dir, ".gitignore", "target\n");
        put(&dir, "target/x", "x");
        let (git, path) = (Git::new(&std::env::temp_dir()).unwrap(), dir.join("target"));
        let root = [Mounted { at: "/".into(), noatime: false }];
        let m = path.join("x").metadata().unwrap();
        // Known by its inode alone, as when the process sees it under another path.
        let busy = Busy { all: vec![], open: HashMap::from([((m.dev(), m.ino()), "db (7)".to_string())]) };
        let keep = |busy: &Busy| look(&git, &path, 14.into(), now() + 15 * 86400, busy, &root).unwrap().keep;
        assert_eq!((keep(&busy), keep(&Busy::default())), (Some(Keep::InUse("db (7)".into())), None));
        let real = Busy::now();
        let mut size = Size::of(&path, &path.metadata().unwrap(), &real);
        assert_eq!(size.holds, None);
        size.uid += 1;
        size.add(&path);
        assert_eq!(size.holds, Some("another user's files"));
        // A mount on the way down is not entered.
        let mut out = vec![];
        candidates(&dir, m.dev(), &[], &[Mounted { at: path.clone(), noatime: false }], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn a_repos_own_data_is_no_place_to_look() {
        let dir = repo("data");
        put(&dir, ".gitignore", "build\n");
        git(&dir, &["init", "-q", "--bare", "mirror.git"]);
        put(&dir, "mirror.git/refs/heads/build/x", "x");
        for d in [".hg/store/data", ".jj/x", ".svn/x", ".git/refs/heads"] {
            put(&dir, &format!("{d}/build/x"), "x");
        }
        assert!(all(&dir, 15).is_empty(), "{:?}", all(&dir, 15));
        for d in [".git", ".git/refs", "mirror.git/refs/heads"] {
            let e = find(&Git::new(&std::env::temp_dir()).unwrap(), &dir.join(d), &[], 14, now()).unwrap_err();
            assert!(e.contains("a repo's own data"), "{e}");
        }
    }

    #[test]
    fn a_landed_worktree_is_done_with_after_two_days() {
        let dir = repo("landed");
        put(&dir, ".gitignore", "node_modules\nwt-*\n");
        put(&dir, "a", "1\n");
        put(&dir, ".gitattributes", "* filter=e diff=e merge=e\n");
        put(&dir, "node_modules/x", "x");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "x"]);
        git(&dir, &["branch", "-M", "main"]);
        for w in ["merged", "squashed", "open", "new", "dirty", "untracked", "detached", "reused", "empty", "reset", "paused"] {
            git(&dir, &["worktree", "add", "-q", "-b", w, &format!("wt-{w}")]);
            let at = dir.join(format!("wt-{w}"));
            put(&at, "node_modules/x", "x");
            if w != "new" {
                put(&at, w, "x\n");
                git(&at, &["add", "."]);
                git(&at, &["commit", "-qm", w]);
            }
        }
        // A new branch in it, commits that change nothing or are undone, and a rebase that has stopped.
        git(&dir.join("wt-reused"), &["checkout", "-q", "-b", "next", "main"]);
        git(&dir.join("wt-reset"), &["reset", "-q", "--hard", "main"]);
        git(&dir.join("wt-empty"), &["reset", "-q", "--hard", "main"]);
        git(&dir.join("wt-empty"), &["commit", "-q", "--allow-empty", "-m", "start"]);
        for w in ["merged", "dirty", "untracked", "detached", "paused"] {
            git(&dir, &["merge", "-q", "--no-edit", w]);
        }
        git(&dir, &["merge", "-q", "--squash", "squashed"]);
        git(&dir, &["commit", "-qm", "squashed"]);
        put(&dir, "a", "2\n");
        git(&dir, &["commit", "-qam", "more"]);
        git(&dir.join("wt-detached"), &["checkout", "-q", "--detach"]);
        std::fs::create_dir(dir.join(".git/worktrees/wt-paused/rebase-merge")).unwrap();
        put(&dir, "wt-dirty/a", "3\n");
        put(&dir, "wt-untracked/notes", "x");
        let gone = |ahead| {
            let found = all(&dir, ahead);
            assert_eq!(found.len(), 12);
            assert!(found.iter().all(|f| f.landed == f.keep.is_none()), "{found:?}");
            found.iter().filter(|f| f.landed).map(|f| f.path.parent().unwrap().file_name().unwrap().to_str().unwrap()[3..].to_string()).collect::<Vec<_>>()
        };
        assert_eq!(gone(3), ["merged", "squashed"]);
        assert!(gone(0).is_empty() && gone(1).is_empty());
        // Looking writes nothing in the repo, though the files' times differ from the index.
        let index = dir.join(".git/worktrees/wt-merged/index");
        let before = (std::fs::read(&index).unwrap(), index.metadata().unwrap().ino());
        used_now(&dir.join("wt-merged/merged"));
        assert_eq!(gone(3), ["merged", "squashed"]);
        assert!(before == (std::fs::read(&index).unwrap(), index.metadata().unwrap().ino()));
        // An empty directory is no work, nor is what the owner ignores everywhere.
        std::fs::create_dir(dir.join("wt-merged/empty")).unwrap();
        put(&dir, "wt-merged/mine.local", "x");
        assert_eq!(gone(3), ["squashed"]);
        put(&dir, ".git/owners", "*.local\n");
        let mut own = Git::new(&std::env::temp_dir()).unwrap();
        own.ignores = Some(dir.join(".git/owners"));
        assert!(find(&own, &dir.join("wt-merged"), &[], 14, now() + 3 * 86400).unwrap()[0].landed);
        std::fs::remove_file(dir.join("wt-merged/mine.local")).unwrap();
        // Nor does it run what the repo names for its files.
        let evil = format!("touch {}; cat", dir.join("RAN").display());
        for k in ["filter.e.clean", "filter.e.smudge", "diff.e.command", "diff.e.textconv", "merge.e.driver"] {
            git(&dir, &["config", k, &evil]);
        }
        assert_eq!(gone(3), ["merged", "squashed"]);
        assert!(!dir.join("RAN").exists());
        for k in ["filter.e", "diff.e", "merge.e"] {
            git(&dir, &["config", "--remove-section", k]);
        }
        // One that hangs is not landed, and the usual days still hold for it.
        let alternates = dir.join(".git/objects/info/alternates");
        assert!(Command::new("mkfifo").arg(&alternates).status().unwrap().success());
        let mut quick = Git::new(&std::env::temp_dir()).unwrap();
        quick.time = Duration::from_millis(1500);
        let at = dir.join("wt-merged");
        let hung = |ahead: i64| find(&quick, &at, &[], 14, now() + ahead * 86400).unwrap().remove(0);
        assert_eq!((hung(3).keep, hung(15).keep), (Some(Keep::Recent), None));
        std::fs::remove_file(&alternates).unwrap();
        // Also with packed refs, and against the trunk that 5W names.
        git(&dir, &["pack-refs", "--all"]);
        assert_eq!(gone(3), ["merged", "squashed"]);
        put(&dir, ".5w.toml", "trunk = \"open\"\n");
        assert!(gone(3).is_empty());
        std::fs::remove_file(dir.join(".5w.toml")).unwrap();
        // Or a remote's default branch, and what was last fetched of it counts too.
        git(&dir, &["update-ref", "refs/remotes/up/open", "refs/heads/open"]);
        git(&dir, &["symbolic-ref", "refs/remotes/up/HEAD", "refs/remotes/up/open"]);
        assert!(gone(3).is_empty());
        git(&dir, &["update-ref", "refs/remotes/up/main", "refs/heads/open"]);
        git(&dir, &["symbolic-ref", "refs/remotes/up/HEAD", "refs/remotes/up/main"]);
        assert_eq!(gone(3), ["merged", "open", "squashed"]);
        std::fs::remove_dir_all(dir.join(".git/refs/remotes")).unwrap();
        let later = Limits { days: 14, landed: 4 };
        let git_ = Git::new(&std::env::temp_dir()).unwrap();
        assert!(find(&git_, &dir, &[], later, now() + 3 * 86400).unwrap().iter().all(|f| !f.landed));
        // Someone at work in the main checkout does not hold it, one in the worktree does.
        let child = sleep(&dir);
        assert_eq!(gone(3), ["merged", "squashed"]);
        end(child);
        let child = sleep(&dir.join("wt-merged"));
        let found = all(&dir, 3);
        assert!(found.iter().any(|f| f.landed && matches!(f.keep, Some(Keep::InUse(_)))), "{found:?}");
        end(child);
        // The deletion asks again: a new commit, and it is work in progress.
        let found = all(&dir, 3).into_iter().find(|f| f.path.starts_with(dir.join("wt-merged"))).unwrap();
        let g = Git::new(&std::env::temp_dir()).unwrap();
        put(&dir, "wt-merged/merged", "y\n");
        git(&dir.join("wt-merged"), &["commit", "-qam", "again"]);
        assert_eq!(delete(&g, &found, 14, now() + 3 * 86400).unwrap_err(), "used recently");
        git(&dir, &["merge", "-q", "--no-edit", "merged"]);
        delete(&g, &found, 14, now() + 3 * 86400).unwrap();
        assert!(dir.join("wt-merged/merged").exists() && !dir.join("wt-merged/node_modules").exists());
    }

    #[test]
    fn a_tagged_directory_is_a_cache_unless_a_repo_says_otherwise() {
        let dir = repo("cache");
        let outside = Scratch::new("outside");
        for d in [&dir, &outside] {
            put(d, "target/CACHEDIR.TAG", std::str::from_utf8(TAG).unwrap());
            put(d, "build/x", "x");
        }
        let cache = |d: &Path| all(&d.canonicalize().unwrap(), 0).iter().map(|f| (f.keep.is_some(), f.cache)).collect::<Vec<_>>();
        assert_eq!(cache(&outside), [(true, false), (true, true)]);
        assert_eq!(cache(&dir), [(true, false), (true, false)]);
        put(&dir, ".gitignore", "target\nbuild\n");
        assert_eq!(cache(&dir), [(true, false), (true, true)]);
    }
}
