//! Puts what a jailed `--get` brought back into the checkout, which an agent may be changing meanwhile.
//!
//! Tar follows a link that takes a directory's place, so it unpacks into a directory of pud's own. From
//! there each file is placed below the checkout's open directory, one opened directory at a time and never
//! through a link: what is opened stays the same directory, whatever its name is swapped for.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

// O_NOFOLLOW and O_DIRECTORY: std does not name them, and they differ by system.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64", target_arch = "loongarch64")))]
const FLAGS: (i32, i32) = (0o400000, 0o200000);
#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
const FLAGS: (i32, i32) = (0o100000, 0o40000);
#[cfg(target_os = "macos")]
const FLAGS: (i32, i32) = (0x100, 0x100000);
const NO_LINK: i32 = FLAGS.0;
const NO_LINK_DIR: i32 = FLAGS.0 | FLAGS.1;

/// Deepest tree placed: each level holds two open files.
const DEEPEST: usize = 200;

/// `name` in the open directory `d`.
fn at(d: &File, name: &Path) -> PathBuf {
    Path::new("/proc/self/fd").join(d.as_raw_fd().to_string()).join(name)
}

/// Opens the plain file `name` in the open directory `d`, which is `path`, or `None` when there is none. A link is refused, and so is
/// a pipe or a device, without waiting for it.
pub fn open_plain(d: &File, path: &Path, name: &Path) -> Result<Option<File>, String> {
    let nonblock = if cfg!(target_os = "macos") { 0x4 } else { 0o4000 };
    let file = if cfg!(target_os = "linux") { at(d, name) } else { path.join(name) };
    match OpenOptions::new().read(true).custom_flags(NO_LINK | nonblock).open(&file) {
        Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if !file.is_symlink() => Err(format!("cannot read it: {e}")),
        _ => Err("it is not a plain file here; make it one".into()),
    }
}

/// Opens the directory `name` in `d`. A link is refused.
fn enter(d: &File, name: &Path, shown: &Path) -> Result<File, String> {
    let path = at(d, name);
    OpenOptions::new().read(true).custom_flags(NO_LINK_DIR).open(&path).map_err(|e| {
        if path.is_symlink() {
            format!("{} is a link here; such a --get writes only real directories", shown.display())
        } else {
            format!("cannot open {}: {e}", shown.display())
        }
    })
}

/// Makes the directory `name` in `d` unless something has that name. Returns whether it did.
fn make(d: &File, name: &Path, shown: &Path) -> Result<bool, String> {
    match std::fs::create_dir(at(d, name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("cannot make {}: {e}", shown.display())),
    }
}

/// Makes every directory under `dir` writable, so that it can be read and deleted.
pub fn loosen(dir: &Path) -> io::Result<()> {
    let mode = dir.symlink_metadata()?.mode() & 0o777;
    std::fs::set_permissions(dir, Permissions::from_mode(mode | 0o700))?;
    // Listed first, as paths: an entry would keep `dir` open on the way down.
    let mut inner = vec![];
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            inner.push(e.path());
        }
    }
    inner.iter().try_for_each(|d| loosen(d))
}

/// Whether a part of `p` starts with a dot, or would to a file system that folds case: those skip
/// characters that show nothing.
pub fn hidden(p: &Path) -> bool {
    let unseen = |c: char| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
    };
    p.components().any(|c| c.as_os_str().to_string_lossy().trim_start_matches(unseen).starts_with('.'))
}

/// Directories whose files programs trust, wherever they are.
const TRUSTED: [&str; 4] = [".claude", ".git", ".vscode", ".idea"];

/// Whether a jailed `--get` must not write in `prefix` of the checkout `top` (canonical): it is in a dot
/// directory of the checkout, or the checkout is itself in one, of an outer checkout or a `TRUSTED` one. A
/// skill cloned into `.claude/skills` is a checkout of its own, but what it holds is still Claude's. A
/// repo that merely lives under `~/.local` is fine, and so is Claude's worktree, `.claude/worktrees/<name>`.
/// `config` is Claude's directory, which may have a plain name.
pub fn off_limits(top: &Path, prefix: &Path, home: &Path, config: Option<&Path>) -> bool {
    if hidden(prefix) || top.file_name().is_some_and(|n| hidden(Path::new(n))) || config.is_some_and(|c| top.join(prefix).starts_with(c)) {
        return true;
    }
    // The outermost checkout around it. One that holds the home, for dotfiles, says nothing about the rest.
    let outer = top.ancestors().skip(1).filter(|d| !home.starts_with(d) && d.join(".git").symlink_metadata().is_ok()).last();
    let from = outer.map_or(usize::MAX, |d| d.components().count());
    let parts: Vec<&OsStr> = top.components().map(|c| c.as_os_str()).collect();
    let mut i = 0;
    while i < parts.len() {
        if parts[i] == ".claude" && parts.get(i + 1).is_some_and(|p| *p == "worktrees") && i + 2 < parts.len() {
            i += 2;
        } else if TRUSTED.iter().any(|t| parts[i] == *t) || (i >= from && hidden(Path::new(parts[i]))) {
            return true;
        } else {
            i += 1;
        }
    }
    false
}

/// What became of what `place` was given. Paths are from the top of the checkout.
#[derive(Default)]
pub struct Placed {
    /// How many files and links were written.
    pub files: usize,
    /// Left out: special files, and names starting with a dot.
    pub skipped: Vec<PathBuf>,
    /// With `ours`, left as they are here.
    pub kept: Vec<PathBuf>,
    /// For paths that the caller did not name: the files that earlier runs placed, each with its `look`. Only such a file is
    /// replaced, while it looks the same, and no directory with a `.git` in it is entered.
    pub ours: Option<HashMap<PathBuf, String>>,
}

/// What tells a file that was not touched since. No write can set the change time back; the device may differ after a restart.
fn look(m: &std::fs::Metadata) -> String {
    format!("{} {} {}.{}", m.ino(), m.size(), m.ctime(), m.ctime_nsec())
}

/// The files that runs placed in one checkout, in a file of pud's own: `<look>\t<path>\0` for each. Locked while it is open.
pub struct Record(File);

impl Record {
    /// Opens it. Those not used for six weeks go.
    pub fn open(path: &Path) -> io::Result<Record> {
        let dir = path.parent().unwrap_or(Path::new("/"));
        std::fs::create_dir_all(dir)?;
        for e in std::fs::read_dir(dir)?.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d.as_secs() > 42 * 86400));
            if old && e.path() != path {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let f = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        f.lock()?;
        Ok(Record(f))
    }

    /// What cannot be read is no file of pud's.
    pub fn read(&mut self) -> HashMap<PathBuf, String> {
        let mut all = vec![];
        let _ = self.0.read_to_end(&mut all);
        let line = |l: &[u8]| {
            let tab = l.iter().position(|b| *b == b'\t')?;
            Some((PathBuf::from(OsStr::from_bytes(&l[tab + 1..])), String::from_utf8(l[..tab].to_vec()).ok()?))
        };
        all.split(|b| *b == 0).filter_map(line).collect()
    }

    /// Keeps `ours`, without what is gone from the checkout `top` or changed.
    pub fn write(&mut self, top: &Path, ours: &HashMap<PathBuf, String>) -> io::Result<()> {
        let mut all = vec![];
        for (p, l) in ours.iter().filter(|(p, l)| top.join(p).symlink_metadata().is_ok_and(|m| look(&m) == **l)) {
            all.extend([l.as_bytes(), b"\t", p.as_os_str().as_bytes(), b"\0"].concat());
        }
        self.0.set_len(0)?;
        self.0.rewind()?;
        self.0.write_all(&all)
    }
}

/// Places `name` of the open directory `from` as `name` in `d`, over what is there, but for what `Placed` says.
fn put(from: &File, d: &File, name: &Path, shown: &Path, depth: usize, done: &mut Placed) -> Result<(), String> {
    let failed = |e: io::Error| format!("cannot write {}: {e}", shown.display());
    let source = at(from, name);
    let meta = source.symlink_metadata().map_err(failed)?;
    let kind = meta.file_type();
    if hidden(name) || !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
        done.skipped.push(shown.to_path_buf());
        return Ok(());
    }
    let to = at(d, name);
    let meta_here = to.symlink_metadata().ok();
    let here = meta_here.as_ref().map(|m| m.file_type());
    if let (Some(ours), Some(m)) = (&done.ours, &meta_here) {
        let keep = if m.is_dir() { !kind.is_dir() || to.join(".git").symlink_metadata().is_ok() } else { ours.get(shown) != Some(&look(m)) };
        if keep {
            done.kept.push(shown.to_path_buf());
            return Ok(());
        }
    }
    if kind.is_dir() {
        if depth == DEEPEST {
            return Err(format!("{} is more than {DEEPEST} directories deep", shown.display()));
        }
        if here.is_some_and(|k| k.is_file() || k.is_symlink() && done.ours.is_some()) {
            std::fs::remove_file(&to).map_err(failed)?;
        }
        let made = make(d, name, shown)?;
        let (from, into) = (enter(from, name, shown)?, enter(d, name, shown)?);
        let mut names = std::fs::read_dir(&source).and_then(|r| r.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()).map_err(failed)?;
        // The order of a listing is the disk's, and what is said about the files should not be.
        names.sort();
        for n in names {
            put(&from, &into, Path::new(&n), &shown.join(&n), depth + 1, done)?;
        }
        if made {
            into.set_permissions(Permissions::from_mode(meta.mode() & 0o777)).map_err(failed)?;
        }
        return Ok(());
    }
    if here.is_some_and(|k| k.is_dir()) {
        return Err(format!("{} is a directory here and not in the copy; delete it first", shown.display()));
    }
    match std::fs::remove_file(&to) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(failed(e)),
        _ => {}
    }
    if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(&source).map_err(failed)?, &to).map_err(failed)?;
        let m = to.symlink_metadata().map_err(failed)?;
        done.wrote(shown, &m);
        return Ok(());
    }
    let mut read = OpenOptions::new().read(true).custom_flags(NO_LINK).open(&source).map_err(failed)?;
    // create_new never follows a link.
    let mut out = OpenOptions::new().write(true).create_new(true).open(&to).map_err(failed)?;
    io::copy(&mut read, &mut out).map_err(failed)?;
    out.set_permissions(Permissions::from_mode(meta.mode() & 0o777)).map_err(failed)?;
    meta.modified().and_then(|t| out.set_modified(t)).map_err(failed)?;
    done.wrote(shown, &out.metadata().map_err(failed)?);
    Ok(())
}

impl Placed {
    fn wrote(&mut self, shown: &Path, m: &std::fs::Metadata) {
        self.files += 1;
        if let Some(ours) = &mut self.ours {
            ours.insert(shown.to_path_buf(), look(m));
        }
    }
}

/// Places `paths`, found under `stage`, at the same paths under `prefix` in the open checkout `top`, and notes in `done` what
/// became of them, also when it fails halfway. Neither side is reached through a link, nor through a name starting with a dot.
pub fn place(stage: &Path, top: &File, prefix: &Path, paths: &[String], done: &mut Placed) -> Result<(), String> {
    let bad = |e: io::Error| format!("cannot read {}: {e}", stage.display());
    loosen(stage).map_err(bad)?;
    let stage = File::open(stage).map_err(bad)?;
    'paths: for p in paths {
        let p = Path::new(p);
        let (parent, name) = (p.parent().unwrap_or(Path::new("")), Path::new(p.file_name().ok_or("an empty path")?));
        if hidden(prefix) || hidden(p) {
            return Err(format!("{} has a name starting with a dot, which a jailed --get does not write", prefix.join(p).display()));
        }
        let mut from = stage.try_clone().map_err(|e| e.to_string())?;
        let mut dir = top.try_clone().map_err(|e| e.to_string())?;
        let mut shown = PathBuf::new();
        let inside = prefix.components().map(|c| (c, false)).chain(parent.components().map(|c| (c, true)));
        for (part, staged) in inside {
            let Component::Normal(part) = part else { return Err(format!("{} is not a plain path", p.display())) };
            let part = Path::new(part);
            shown.push(part);
            if staged {
                from = enter(&from, part, &shown)?;
            }
            make(&dir, part, &shown)?;
            dir = match enter(&dir, part, &shown) {
                Ok(d) if done.ours.is_none() || at(&d, Path::new(".git")).symlink_metadata().is_err() => d,
                Err(e) if done.ours.is_none() => return Err(e),
                _ => {
                    done.kept.push(prefix.join(p));
                    continue 'paths;
                }
            };
        }
        put(&from, &dir, name, &shown.join(name), 0, done)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::fs;

    /// `place` for paths that the caller named.
    fn place(stage: &Path, top: &File, prefix: &Path, paths: &[String]) -> Result<Vec<PathBuf>, String> {
        let mut done = Placed::default();
        super::place(stage, top, prefix, paths, &mut done).map(|()| done.skipped)
    }

    fn scratch(name: &str) -> Scratch {
        let d = Scratch::new(name);
        for p in ["stage/dist/deep/.claude", "repo/sub/.git", "private"] {
            fs::create_dir_all(d.join(p)).unwrap();
        }
        d
    }

    #[test]
    fn files_land_with_their_modes_and_hidden_names_stay_out() {
        let d = scratch("files");
        for f in ["dist/run", "dist/deep/.envrc", "dist/deep/.claude/settings.json", "dist/over"] {
            fs::write(d.join("stage").join(f), "new").unwrap();
        }
        fs::set_permissions(d.join("stage/dist/run"), Permissions::from_mode(0o4755)).unwrap();
        fs::set_permissions(d.join("stage/dist/deep"), Permissions::from_mode(0o555)).unwrap();
        std::os::unix::fs::symlink("run", d.join("stage/dist/link")).unwrap();
        // A file that is a link here is replaced, not written through.
        fs::create_dir_all(d.join("repo/sub/dist")).unwrap();
        fs::write(d.join("private/x"), "old").unwrap();
        std::os::unix::fs::symlink(d.join("private/x"), d.join("repo/sub/dist/over")).unwrap();
        let top = File::open(d.join("repo")).unwrap();
        let mut skipped = place(&d.join("stage"), &top, Path::new("sub"), &["dist".into()]).unwrap();
        skipped.sort();
        assert_eq!(skipped, [Path::new("sub/dist/deep/.claude"), Path::new("sub/dist/deep/.envrc")]);
        let out = d.join("repo/sub/dist");
        assert_eq!(fs::read_to_string(out.join("over")).unwrap(), "new");
        assert_eq!(fs::read_to_string(d.join("private/x")).unwrap(), "old");
        assert_eq!(fs::metadata(out.join("run")).unwrap().mode() & 0o7777, 0o755);
        assert_eq!(fs::read_link(out.join("link")).unwrap(), Path::new("run"));
        assert_eq!(fs::read_dir(out.join("deep")).unwrap().count(), 0);
    }

    #[test]
    fn what_stays_is_named_in_the_same_order_on_every_disk() {
        let names = ["b", "d", "a", "e", "c"];
        for (n, order) in [names.to_vec(), names.iter().rev().copied().collect(), vec!["a", "b", "c", "d", "e"]].iter().enumerate() {
            let d = scratch(&format!("order-{n}"));
            fs::create_dir(d.join("repo/dist")).unwrap();
            for f in order {
                fs::write(d.join("stage/dist").join(f), "new").unwrap();
                fs::write(d.join("repo/dist").join(f), "mine").unwrap();
            }
            let top = File::open(d.join("repo")).unwrap();
            let mut done = Placed { ours: Some(HashMap::new()), ..Default::default() };
            super::place(&d.join("stage"), &top, Path::new(""), &["dist".into()], &mut done).unwrap();
            assert_eq!(done.kept, ["a", "b", "c", "d", "e"].map(|f| Path::new("dist").join(f)), "{order:?}");
        }
    }

    #[test]
    fn no_directory_is_reached_through_a_link() {
        let d = scratch("links");
        fs::write(d.join("stage/dist/deep/x"), "new").unwrap();
        let top = File::open(d.join("repo")).unwrap();
        // The checkout swapped after it was opened: files go to the one that was opened.
        fs::rename(d.join("repo"), d.join("moved")).unwrap();
        std::os::unix::fs::symlink("private", d.join("repo")).unwrap();
        assert_eq!(place(&d.join("stage"), &top, Path::new(""), &["dist/deep/x".into()]).unwrap(), Vec::<PathBuf>::new());
        assert!(d.join("moved/dist/deep/x").exists());
        for (link, path) in [("moved/dist/deep", "dist"), ("moved/dist", "dist/deep/x")] {
            fs::remove_dir_all(d.join(link)).unwrap();
            std::os::unix::fs::symlink(d.join("private"), d.join(link)).unwrap();
            assert!(place(&d.join("stage"), &top, Path::new(""), &[path.into()]).unwrap_err().contains("is a link here"), "{link}");
            fs::remove_file(d.join(link)).unwrap();
            fs::create_dir(d.join(link)).unwrap();
        }
        assert_eq!(fs::read_dir(d.join("private")).unwrap().count(), 0);
    }

    #[test]
    fn a_dot_directory_is_not_written_from_inside_it_either() {
        let d = scratch("inside");
        fs::write(d.join("stage/settings.json"), "new").unwrap();
        let top = File::open(d.join("repo")).unwrap();
        for (prefix, path) in [(".claude", "settings.json"), ("sub/.git/x", "settings.json"), ("", "a/.claude/settings.json")] {
            assert!(place(&d.join("stage"), &top, Path::new(prefix), &[path.into()]).unwrap_err().contains("starting with a dot"), "{prefix}");
        }
        assert!(!d.join("repo/.claude").exists() && !d.join("repo/a").exists());
    }

    #[test]
    fn a_checkout_inside_a_dot_directory_is_off_limits() {
        let d = scratch("where");
        let (proj, home) = (d.join("proj"), d.join("home"));
        fs::create_dir_all(proj.join(".git")).unwrap();
        let off = |top: PathBuf, prefix: &str| off_limits(&top, Path::new(prefix), &home, Some(&home.join("conf/claude")));
        for bad in [".claude", ".claude/skills/foo", ".claude/worktrees", ".claude/worktrees/w/.claude/hooks/x", ".husky/x", "a/.git/modules/m", ".claude/worktrees/w/.cursor/x"] {
            assert!(off(proj.join(bad), ""), "{bad}");
        }
        for good in ["", "sub", ".claude/worktrees/w", ".claude/worktrees/w/sub"] {
            assert!(!off(proj.join(good), "src"), "{good}");
        }
        assert!(off(proj.clone(), "a/.claude"));
        // Not in a project: only the trusted names, and Claude's own directory.
        assert!(!off(home.join(".local/source/x"), "src") && off(home.join(".local/x/.claude/skills/y"), ""));
        assert!(off(home.join("conf/claude/skills/y"), "") && off(home.join("conf"), "claude/agents"));
        // A home that is a checkout.
        fs::create_dir_all(home.join(".git")).unwrap();
        assert!(!off(home.join(".local/source/x"), ""));
        assert!(hidden(Path::new("a/\u{200b}.claude")) && !hidden(Path::new("a/b.c")));
    }

    #[test]
    fn a_link_in_the_archive_brings_back_nothing_from_outside() {
        let d = scratch("staged-link");
        fs::write(d.join("private/id"), "secret").unwrap();
        std::os::unix::fs::symlink(d.join("private"), d.join("stage/a")).unwrap();
        let top = File::open(d.join("repo")).unwrap();
        assert!(place(&d.join("stage"), &top, Path::new(""), &["a/id".into()]).unwrap_err().contains("is a link"));
        assert!(!d.join("repo/a/id").exists());
    }

    #[test]
    fn what_replaces_what_and_how_deep() {
        let d = scratch("replace");
        let (stage, repo) = (d.join("stage"), d.join("repo"));
        let top = File::open(&repo).unwrap();
        let go = |p: &str| place(&stage, &top, Path::new(""), &[p.into()]);
        fs::set_permissions(stage.join("dist/deep"), Permissions::from_mode(0o750)).unwrap();
        fs::write(repo.join("dist"), "a file").unwrap();
        go("dist").unwrap();
        assert_eq!(fs::metadata(repo.join("dist/deep")).unwrap().mode() & 0o777, 0o750);
        fs::remove_dir_all(stage.join("dist/deep")).unwrap();
        fs::write(stage.join("dist/deep"), "x").unwrap();
        assert!(go("dist").unwrap_err().contains("delete it first"));
        let deep: PathBuf = std::iter::repeat_n("d", DEEPEST + 2).collect();
        fs::create_dir_all(stage.join(deep)).unwrap();
        assert!(go("d").unwrap_err().contains("directories deep"));
    }
}
