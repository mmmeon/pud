//! Old files inside a cargo target directory that stays: for `pud sweep`.
//!
//! Cargo never deletes what it built. Each version of each crate, feature set and worktree that shares a target
//! directory leaves a *unit* there: files in `.fingerprint`, `deps`, `build` and `examples` with the same 16-digit
//! hash in their names (or, in cargo's newer layout, one directory `build/<package>/<hash>`). Cargo reads a
//! unit's fingerprint on every run that needs it, also when nothing is rebuilt, so the last read of that is its
//! last use. Reads of other files say nothing: a backup reads them all, and running a program only that one.
//! A unit that is gone is built again when it is needed.
//!
//! Age counts from the last use of the whole profile (`debug`, `release`), not from now: after a week away, what the
//! last build used is still fresh. Cargo holds locks in the profile while it builds; a deletion takes them.

use crate::sweep::{Busy, DIR_NOFOLLOW, Found, GOING, Mounted, NOFOLLOW, NONBLOCK, Size, held, loosen, mounts, nanos};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Days behind the profile's last use. Read times move once a day (relatime), so it can be a day less: a use soon
/// after something else read the fingerprint leaves no trace.
pub const DAYS: u32 = 3;
/// No fewer, for the same reason.
pub const LEAST_DAYS: u32 = 2;
/// The same for what only makes the next build of an edited crate faster, and is not read when nothing changed.
const INCREMENTAL_DAYS: u32 = 7;
/// The first is in every profile; the others came with later versions of cargo.
const LOCKS: &[&str] = &[".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];
/// A unit's own directory for it in cargo's newer layout.
const FINGERPRINT: &str = "fingerprint";
/// Fingerprints first: without one cargo builds the unit again, whatever else a killed deletion left.
const SECTIONS: &[&str] = &[".fingerprint", "deps", "examples", "build", "incremental"];

/// The old units of one profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Stale {
    pub profile: PathBuf,
    pub units: usize,
    /// Of how many.
    pub all: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Fingerprinted,
    /// Files that cargo has no record of, and so never uses.
    Stray,
    Incremental,
    /// Left by a deletion that did not finish.
    Going,
}

struct Unit {
    /// Index into `SECTIONS`, and the path below that.
    paths: Vec<(usize, PathBuf)>,
    /// When cargo last read or wrote its fingerprint; without one, when it was made.
    last: i64,
    kind: Kind,
    bytes: u64,
    /// Open, or holding what is not cargo's.
    keep: bool,
}

/// The old units in the target directories among `found` that stay.
pub fn find(found: &[Found], days: u32, now: i64) -> Vec<Stale> {
    let targets: Vec<&Found> = found.iter().filter(|f| f.keep.is_some() && f.cache).collect();
    if targets.is_empty() {
        return vec![];
    }
    let busy = Busy::now();
    let of = |p: PathBuf| {
        let dir = open(&p).ok()?;
        let (all, old) = old(&dir, days, now, &busy);
        (!old.is_empty()).then(|| Stale { profile: p, units: old.len(), all, bytes: old.iter().map(|u| u.bytes).sum() })
    };
    targets.iter().flat_map(|f| profiles(&f.path)).filter_map(of).collect()
}

/// Deletes the old units of `s.profile`, looked for again under cargo's locks. Returns what went, also when it
/// then failed.
pub fn delete(s: &Stale, days: u32, now: i64) -> (Stale, Result<(), String>) {
    let mut gone = Stale { units: 0, bytes: 0, ..s.clone() };
    let done = remove_old(s, days, now, mounts, &mut gone);
    (gone, done)
}

fn remove_old(s: &Stale, days: u32, now: i64, mounts: impl Fn() -> Result<Vec<Mounted>, String>, gone: &mut Stale) -> Result<(), String> {
    let dir = open(&s.profile)?;
    let _locks = lock(&dir)?;
    if mounts()?.iter().any(|m| m.at.starts_with(&s.profile)) {
        return Err("something is mounted in it".into());
    }
    let mut sections = vec![];
    for name in SECTIONS {
        sections.push(OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW).open(held(&dir).join(name)).ok());
    }
    let mut failed: Vec<String> = vec![];
    for u in old(&dir, days, now, &Busy::now()).1 {
        let one = |(section, path): &(usize, PathBuf)| match &sections[*section] {
            Some(d) => remove(d, path).map_err(|e| format!("{}: {e}", path.display())),
            None => Ok(()),
        };
        // One that fails, with its fingerprint gone first, does not hold up the others.
        match u.paths.iter().try_for_each(one) {
            Ok(()) => {
                gone.units += 1;
                gone.bytes += u.bytes;
            }
            Err(e) => failed.push(e),
        }
    }
    match failed.first() {
        None => Ok(()),
        Some(e) => Err(format!("{} units, such as {e}", failed.len())),
    }
}

/// The directory at the canonical path `p`, not one swapped in for it.
fn open(p: &Path) -> Result<File, String> {
    let f = OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW).open(p).map_err(|e| e.to_string())?;
    match std::fs::read_link(held(&f)) {
        Ok(at) if at == p => Ok(f),
        _ => Err("it was replaced meanwhile".into()),
    }
}

fn remove(section: &File, path: &Path) -> io::Result<()> {
    let within;
    let (dir, name) = match (path.parent(), path.file_name()) {
        (Some(p), Some(name)) if p != Path::new("") => {
            within = OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW).open(held(section).join(p))?;
            (&within, Path::new(name))
        }
        _ => (section, path),
    };
    let at = held(dir).join(name);
    let gone = match at.symlink_metadata() {
        Ok(m) if m.is_dir() => {
            // Out of cargo's sight at once: a build script that finds half of what it once made may take it for all.
            let free = |n: &PathBuf| n.symlink_metadata().is_err();
            let going = (0..).map(|n| held(dir).join(format!("{GOING}{}-{n}", std::process::id()))).find(free).expect("a free name");
            std::fs::rename(&at, &going).and_then(|()| match std::fs::remove_dir_all(&going) {
                // A build script can leave read-only directories.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => loosen(&going, 0).and_then(|()| std::fs::remove_dir_all(&going)),
                done => done,
            })
        }
        Ok(_) => std::fs::remove_file(&at),
        Err(e) => Err(e),
    };
    gone.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// Every lock cargo takes there, so that no build runs or starts until they are dropped.
fn lock(profile: &File) -> Result<Vec<File>, String> {
    let mut locks = vec![];
    for name in LOCKS {
        match OpenOptions::new().read(true).custom_flags(NOFOLLOW | NONBLOCK).open(held(profile).join(name)) {
            Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => {
                f.try_lock().map_err(|_| "a cargo build is running there")?;
                locks.push(f);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && *name != LOCKS[0] => {}
            _ => return Err(format!("no usable {name}")),
        }
    }
    Ok(locks)
}

/// The profiles of a target directory: `debug`, or `<triple>/debug`.
fn profiles(target: &Path) -> Vec<PathBuf> {
    let dirs = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    let is = |d: &PathBuf| d.join(LOCKS[0]).symlink_metadata().is_ok_and(|m| m.is_file()) && d.join("build").is_dir();
    let (mut out, rest): (Vec<_>, Vec<_>) = dirs(target).into_iter().partition(is);
    out.extend(rest.iter().flat_map(|d| dirs(d)).filter(is));
    out.sort();
    out
}

/// How many units the profile has, and the old ones.
fn old(profile: &File, days: u32, now: i64, busy: &Busy) -> (usize, Vec<Unit>) {
    let units = units(profile, now, busy);
    let last = units.iter().filter(|u| u.kind == Kind::Fingerprinted).map(|u| u.last).max().unwrap_or(0);
    let behind = |u: &Unit| {
        let days = if u.kind == Kind::Incremental { days.max(INCREMENTAL_DAYS) } else { days };
        u.kind == Kind::Going || last.saturating_sub(u.last) >= i64::from(days) * 86_400_000_000_000
    };
    (units.len(), units.into_iter().filter(|u| !u.keep && behind(u)).collect())
}

/// The latest time of the files in the directory `d`, `d` itself when it is none; reads count when `read`. Not past
/// `now`: one file with a time to come would make all other units old.
fn latest(d: &Path, read: bool, now: i64) -> i64 {
    let now = now.saturating_add(1).saturating_mul(1_000_000_000);
    let of = |p: &Path| {
        let m = p.symlink_metadata().ok()?;
        let read = if read { nanos(m.atime(), m.atime_nsec()) } else { 0 };
        [nanos(m.mtime(), m.mtime_nsec()), nanos(m.ctime(), m.ctime_nsec()), read].into_iter().filter(|t| *t <= now).max()
    };
    match std::fs::read_dir(d) {
        // A directory's own read time moves when it is listed.
        Ok(files) => files.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).filter_map(|e| of(&e.path())).max().unwrap_or(0),
        Err(_) => of(d).unwrap_or(0),
    }
}

/// When the directory or file `at` was made or changed, with what is directly in it.
fn made(at: &Path, now: i64) -> i64 {
    let inner = std::fs::read_dir(at).into_iter().flatten().flatten().map(|e| latest(&e.path(), false, now)).max();
    latest(at, false, now).max(inner.unwrap_or(0))
}

/// What is found of a unit while looking through the sections.
struct Parts<'a> {
    paths: Vec<(usize, PathBuf)>,
    size: Size<'a>,
    print: Option<i64>,
    made: i64,
}

fn units(profile: &File, now: i64, busy: &Busy) -> Vec<Unit> {
    let Ok(dev) = profile.metadata().map(|m| m.dev()) else { return vec![] };
    let mut sizes: BTreeMap<String, Parts> = BTreeMap::new();
    let mut add = |key: String, section: usize, rel: PathBuf, at: &Path| {
        let unit = sizes.entry(key).or_insert_with(|| Parts { paths: vec![], size: Size::new(dev, busy), print: None, made: 0 });
        let print = if SECTIONS[section] == ".fingerprint" { at.to_path_buf() } else { at.join(FINGERPRINT) };
        if print.is_dir() && SECTIONS[section] != "incremental" {
            let last = latest(&print, true, now);
            if last == 0 && std::fs::read_dir(&print).is_ok_and(|mut d| d.next().is_some()) {
                unit.size.holds = Some("a fingerprint without a time");
            }
            unit.print = unit.print.max(Some(last));
        }
        unit.made = unit.made.max(made(at, now));
        unit.paths.push((section, rel));
        match at.symlink_metadata() {
            Ok(m) => unit.size.entry(at, &m),
            Err(_) => unit.size.holds = Some("a file pud cannot read"),
        }
    };
    for (i, section) in SECTIONS.iter().enumerate() {
        let Ok(d) = OpenOptions::new().read(true).custom_flags(DIR_NOFOLLOW).open(held(profile).join(section)) else { continue };
        for e in std::fs::read_dir(held(&d)).into_iter().flatten().flatten() {
            let (name, at) = (e.file_name(), e.path());
            // A name cargo did not make is left alone.
            let Some(text) = name.to_str() else { continue };
            if text.starts_with(GOING) {
                add(format!("going {section} {text}"), i, name.into(), &at);
            } else if *section == "incremental" {
                add(format!("incremental {text}"), i, name.into(), &at);
            } else if let Some(h) = hash(text) {
                add(h.into(), i, name.into(), &at);
            } else if *section == "build" && e.file_type().is_ok_and(|t| t.is_dir()) {
                for inner in std::fs::read_dir(&at).into_iter().flatten().flatten() {
                    let name = inner.file_name();
                    let Some(n) = name.to_str().filter(|n| is_hash(n) || n.starts_with(GOING)) else { continue };
                    let key = if is_hash(n) { n.to_string() } else { format!("going {text} {n}") };
                    add(key, i, Path::new(text).join(n), &inner.path());
                }
            }
        }
    }
    let unit = |(key, Parts { paths, size, print, made }): (String, Parts)| {
        let (last, kind) = match print {
            _ if key.starts_with("going ") => (0, Kind::Going),
            Some(t) => (t, Kind::Fingerprinted),
            None if key.starts_with("incremental ") => (made, Kind::Incremental),
            None => (made, Kind::Stray),
        };
        Unit { paths, last, kind, bytes: size.bytes, keep: size.holds.is_some() || size.open.is_some() }
    };
    sizes.into_iter().map(unit).collect()
}

fn is_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The hash in `libserde-0123456789abcdef.rlib`.
fn hash(name: &str) -> Option<&str> {
    let stem = name.split('.').next()?;
    stem.rsplit_once('-').map(|(_, h)| h).filter(|h| is_hash(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    const DAY: u64 = 86400;

    fn now() -> i64 {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn scratch(name: &str) -> Scratch {
        Scratch::new(name)
    }

    /// Sets the times of everything below `p` so many days ahead: a test cannot set a ctime back.
    fn used(p: &Path, days: u64) {
        let t = SystemTime::now() + Duration::from_secs(days * DAY);
        if p.is_dir() {
            std::fs::read_dir(p).unwrap().for_each(|e| used(&e.unwrap().path(), days));
        }
        File::open(p).unwrap().set_times(std::fs::FileTimes::new().set_accessed(t).set_modified(t)).unwrap();
    }

    /// Tries again while a process that another test is just starting still has a copy of a dropped lock.
    fn delete_soon(s: &Stale, days: u32, now: i64) -> (Stale, Result<(), String>) {
        for _ in 0..100 {
            match delete(s, days, now) {
                (_, Err(e)) if e.contains("running") => std::thread::sleep(Duration::from_millis(20)),
                done => return done,
            }
        }
        delete(s, days, now)
    }

    #[test]
    fn units_go_by_their_last_use_against_the_profiles() {
        let dir = scratch("which");
        let p = dir.join("debug");
        let (a, b, c) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb", "cccccccccccccccc");
        put(&p.join(".cargo-lock"), "");
        for h in [a, b] {
            put(&p.join(format!("deps/libx-{h}.rlib")), "x");
            put(&p.join(format!("deps/x-{h}.x.rcgu.o")), "x");
            put(&p.join(format!(".fingerprint/x-{h}/lib-x")), "x");
        }
        put(&p.join(format!("build/newer/{c}/out/ro/x")), "x");
        put(&p.join(format!("build/newer/{c}/fingerprint/lib-x")), "x");
        put(&p.join("incremental/x-1abc/s/x.o"), "x");
        put(&p.join("deps/notes-of-mine"), "x");
        let find = |ahead: u64| {
            let (all, old) = old(&open(&p).unwrap(), 2, now() + (ahead * DAY) as i64, &Busy::default());
            (all, old.len())
        };
        // All as old as each other: nothing, however long ago.
        assert_eq!(find(30), (4, 0));
        // Only the fingerprint of one was read since.
        used(&p.join(format!(".fingerprint/x-{a}/lib-x")), 3);
        assert_eq!(find(3), (4, 2));
        // Another program read the library, or ran a binary: that is not cargo.
        used(&p.join(format!("deps/libx-{b}.rlib")), 3);
        assert_eq!(find(3), (4, 2));
        used(&p.join(format!("deps/libx-{b}.rlib")), 9);
        assert_eq!(find(9), (4, 2));
        // What only speeds up a build gets longer.
        used(&p.join(format!(".fingerprint/x-{a}/lib-x")), 8);
        assert_eq!(find(8), (4, 3));
        used(&p.join(format!(".fingerprint/x-{a}/lib-x")), 1);
        assert_eq!(find(3), (4, 0));
        // A time to come does not count as the last use.
        put(&p.join(format!(".fingerprint/x-{b}/future")), "x");
        used(&p.join(format!(".fingerprint/x-{b}/future")), 900);
        assert_eq!(find(9), (4, 0));
        std::fs::remove_file(p.join(format!(".fingerprint/x-{b}/future"))).unwrap();
        used(&p.join(format!(".fingerprint/x-{a}/lib-x")), 3);
        let stale = Stale { profile: p.clone(), units: 2, all: 4, bytes: 0 };
        // A build holds the lock.
        let lock = File::open(p.join(".cargo-lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(delete(&stale, 2, now() + 3 * DAY as i64).1.unwrap_err(), "a cargo build is running there");
        drop(lock);
        // What a process has open stays.
        let file = File::open(p.join(format!("build/newer/{c}/out/ro/x"))).unwrap();
        let mut child = Command::new("sleep").arg("60").current_dir("/").stdin(file).spawn().unwrap();
        let (gone, done) = delete_soon(&stale, 2, now() + 3 * DAY as i64);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!((gone.units, done), (1, Ok(())));
        let left = |f: String| p.join(f).exists();
        assert!(left(format!("deps/libx-{a}.rlib")) && left(format!("deps/x-{a}.x.rcgu.o")) && left(format!("build/newer/{c}/out/ro/x")));
        assert!(!left(format!("deps/libx-{b}.rlib")) && !left(format!(".fingerprint/x-{b}")) && left("incremental/x-1abc".into()));
        assert!(left("deps/notes-of-mine".into()) && left(".cargo-lock".into()));
        // Another user's files, or a repo, are not cargo's.
        put(&p.join(format!("build/x-{b}/.git/HEAD")), "x");
        assert_eq!(find(3), (4, 1));
        // A build script's read-only directory does not stop it.
        std::fs::set_permissions(p.join(format!("build/newer/{c}/out/ro")), std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
        let (gone, done) = delete_soon(&stale, 2, now() + 3 * DAY as i64);
        assert_eq!((gone.units, done), (1, Ok(())));
        assert!(!left(format!("build/newer/{c}")));
        // A link for a section leads nowhere, nor does one for the profile.
        put(&dir.join(format!("private/x-{b}/x")), "x");
        std::fs::remove_dir_all(p.join("deps")).unwrap();
        std::os::unix::fs::symlink(dir.join("private"), p.join("deps")).unwrap();
        delete_soon(&stale, 2, now() + 3 * DAY as i64).1.unwrap();
        assert!(dir.join(format!("private/x-{b}/x")).exists());
        std::fs::rename(&p, dir.join("moved")).unwrap();
        std::os::unix::fs::symlink(dir.join("moved"), &p).unwrap();
        assert!(delete(&stale, 2, now()).1.is_err());
    }

    #[test]
    fn a_deletion_cut_short_leaves_nothing_cargo_would_use() {
        let dir = scratch("cut");
        let p = dir.join("debug");
        let (a, b, c) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb", "cccccccccccccccc");
        put(&p.join(".cargo-lock"), "");
        // Too deep to make writable, so its deletion fails halfway: in either layout.
        let deep = format!("out/{}ro", "d/".repeat(250));
        let stuck = [p.join(format!("build/x-{a}")), p.join(format!("build/newer/{b}"))];
        put(&p.join(format!(".fingerprint/x-{a}/run")), "x");
        put(&stuck[1].join("fingerprint/run"), "x");
        put(&p.join(format!("deps/x-{c}.d")), "x");
        put(&p.join(format!(".fingerprint/x-{c}/lib")), "x");
        let mode = |at: &Path, m| std::fs::set_permissions(at, std::os::unix::fs::PermissionsExt::from_mode(m)).unwrap();
        for u in &stuck {
            put(&u.join(&deep).join("x"), "x");
            mode(&u.join(&deep), 0o555);
        }
        put(&p.join(".fingerprint/x-dddddddddddddddd/lib"), "x");
        used(&p.join(".fingerprint/x-dddddddddddddddd/lib"), 5);
        // Those whose times are all to come cannot be judged.
        assert!(units(&open(&p).unwrap(), now() - 5 * DAY as i64, &Busy::default()).iter().all(|u| u.keep));
        let later = now() + 5 * DAY as i64;
        let stale = Stale { profile: p.clone(), units: 3, all: 4, bytes: 0 };
        let mut gone = stale.clone();
        let mounted = || Ok(vec![Mounted { at: p.join("deps/x"), noatime: false }]);
        assert!(remove_old(&stale, 3, later, mounted, &mut gone).unwrap_err().contains("mounted"));
        let (gone, done) = delete_soon(&stale, 3, later);
        // The one after those that failed went.
        assert!(done.unwrap_err().starts_with("2 units") && gone.units == 1);
        assert!(!p.join(format!("deps/x-{c}.d")).exists() && !p.join(format!(".fingerprint/x-{a}")).exists());
        assert!(stuck.iter().all(|u| !u.exists()));
        assert!(p.join(".fingerprint/x-dddddddddddddddd/lib").exists());
        // What is left of them goes the next time, when it can, also with no fingerprint left to go by.
        std::fs::remove_dir_all(p.join(".fingerprint")).unwrap();
        let left = |d: &str| std::fs::read_dir(p.join(d)).unwrap().flatten().map(|e| e.path()).find(|e| e.file_name().unwrap().to_str().unwrap().starts_with(GOING));
        for d in ["build", "build/newer"] {
            mode(&left(d).unwrap().join(&deep), 0o755);
        }
        let (gone, done) = delete_soon(&stale, 3, later);
        assert_eq!((gone.units, done), (2, Ok(())));
        assert!(left("build").is_none() && left("build/newer").is_none());
    }

    /// The real cargo, whatever its layout: it holds the lock, an up-to-date run counts as use, and what went is
    /// built again.
    #[test]
    fn cargo_agrees() {
        let dir = scratch("cargo");
        for (name, more) in [("dep", ""), ("app", "[dependencies]\ndep = { path = \"../dep\" }\n")] {
            put(&dir.join(name).join("Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}"));
        }
        put(&dir.join("dep/src/lib.rs"), "pub fn f() -> u32 { if cfg!(feature = \"x\") { 1 } else { 7 } }\n");
        put(&dir.join("app/src/main.rs"), "fn main() { println!(\"{}\", dep::f()) }\n");
        put(&dir.join("app/build.rs"), "fn main() { std::thread::sleep(std::time::Duration::from_secs(1)); println!(\"cargo:rerun-if-changed=build.rs\"); }\n");
        let target = dir.join("target");
        let cargo = |args: &[&str]| {
            let mut c = Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
            c.args(args).args(["--offline", "-q"]).current_dir(dir.join("app"));
            c.env("CARGO_TARGET_DIR", &target).env("RUSTC_WRAPPER", "").env_remove("RUSTFLAGS").env_remove("CARGO_BUILD_BUILD_DIR");
            c
        };
        let mut first = cargo(&["build"]).spawn().unwrap();
        let p = target.join("debug");
        let running = (0..400).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            open(&p).is_ok_and(|d| lock(&d).is_err_and(|e| e.contains("running")))
        });
        assert!(first.wait().unwrap().success() && running);
        assert_eq!(profiles(&target), std::slice::from_ref(&p));
        // Made as if long ago, but for the times a test cannot set back; so the next run is days ahead.
        let run = || String::from_utf8(cargo(&["run"]).output().unwrap().stdout).unwrap();
        let all = units(&open(&p).unwrap(), now(), &Busy::default()).len();
        let find = || old(&open(&p).unwrap(), 2, now() + 9 * DAY as i64, &Busy::default());
        assert!(all >= 4 && find().1.is_empty());
        let stale = Stale { profile: p.clone(), units: 0, all, bytes: 0 };
        // Every unit old, next to one that is not.
        put(&p.join(".fingerprint/other-dddddddddddddddd/lib-other"), "x");
        used(&p.join(".fingerprint/other-dddddddddddddddd/lib-other"), 9);
        let (gone, done) = delete_soon(&stale, 2, now() + 9 * DAY as i64);
        assert_eq!((gone.units, done), (all, Ok(())));
        assert_eq!(run(), "7\n");
        // An up-to-date run reads something of each unit but the incremental ones.
        let old_time = SystemTime::now() - Duration::from_secs(5 * DAY);
        fn back(p: &Path, t: SystemTime) {
            if p.is_dir() {
                std::fs::read_dir(p).unwrap().for_each(|e| back(&e.unwrap().path(), t));
            } else {
                File::open(p).unwrap().set_times(std::fs::FileTimes::new().set_accessed(t)).unwrap();
            }
        }
        back(&p, old_time);
        assert_eq!(run(), "7\n");
        // The fingerprints alone show it. Their other times are of today, which a test cannot set back.
        let since = SystemTime::now() - Duration::from_secs(DAY);
        let read = |d: PathBuf| std::fs::read_dir(d).unwrap().any(|e| e.unwrap().metadata().unwrap().accessed().unwrap() > since);
        let mut seen = 0;
        for u in units(&open(&p).unwrap(), now(), &Busy::default()) {
            let of = |(s, f): &(usize, PathBuf)| match SECTIONS[*s] {
                ".fingerprint" => Some(p.join(".fingerprint").join(f)),
                "build" => Some(p.join("build").join(f).join(FINGERPRINT)).filter(|d| d.is_dir()),
                _ => None,
            };
            for d in u.paths.iter().filter_map(of).filter(|d| !d.to_string_lossy().contains("dddddddd")) {
                assert!(read(d.clone()), "{}", d.display());
                seen += 1;
            }
            assert!(u.kind != Kind::Stray, "{:?}", u.paths);
        }
        assert!(seen >= 4, "{seen}");
    }
}
