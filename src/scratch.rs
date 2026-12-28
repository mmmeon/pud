//! The folder of one test, removed with everything in it when the test ends, also by a panic. Only for tests:
//! `lib.rs` has it for the unit tests, and `tests/cli.rs` includes this file.
//!
//! A test that a signal kills removes nothing, so the first folder of a process also removes what such ones left.
//! Whose process is gone is told by a lock on the folder, which the kernel drops with the process: a pid says
//! nothing across pid namespaces, and is used again. Folders with other names are never touched.

use std::ffi::OsStr;
use std::fs::{File, Permissions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::ops::Deref;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

/// Only folders that take the lock have this name: those of an older pud's tests were `pud-test-…`.
const PREFIX: &str = "pud-scratch-";

/// Keep it in a variable that outlives the processes that use the folder: `_` would drop it at once.
pub struct Scratch {
    dir: PathBuf,
    _lock: File,
}

impl Scratch {
    /// A new, empty folder under `$TMPDIR`, its path without links.
    pub fn new(name: &str) -> Scratch {
        static SWEPT: Once = Once::new();
        let base = std::env::temp_dir().canonicalize().unwrap();
        SWEPT.call_once(|| sweep(&base));
        for n in 0..1000 {
            let dir = base.join(format!("{PREFIX}{}-{n}-{name}", std::process::id()));
            match std::fs::create_dir(&dir) {
                // Another test's, or that of a process with the same pid in another namespace.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                other => other.unwrap_or_else(|e| panic!("cannot make {}: {e}", dir.display())),
            }
            match lock(&dir) {
                Ok(Some(lock)) => return Scratch { dir, _lock: lock },
                // Another process is sweeping it, or has.
                Ok(None) => {}
                Err(e) => {
                    // Still empty; to look into it would take a file descriptor, which may be what is missing.
                    let _ = std::fs::remove_dir(&dir);
                    panic!("cannot lock {}: {e}", dir.display());
                }
            }
        }
        panic!("no scratch folder to be had in {}", base.display());
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Something a test started in the background may still be writing.
        for _ in 0..100 {
            if remove(&self.dir) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Not eprintln, which panics when stderr is closed.
        let _ = writeln!(std::io::stderr(), "scratch folder not removed: {}", self.dir.display());
    }
}

impl Deref for Scratch {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.dir
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.dir
    }
}

impl AsRef<OsStr> for Scratch {
    fn as_ref(&self) -> &OsStr {
        self.dir.as_os_str()
    }
}

/// The lock on the folder at `dir`: `None` when another has it, or the folder is gone or no longer the one at that path.
fn lock(dir: &Path) -> io::Result<Option<File>> {
    let at = |m: std::fs::Metadata| (m.dev(), m.ino());
    let take = || {
        if !dir.symlink_metadata()?.is_dir() {
            return Ok(None);
        }
        let f = File::open(dir)?;
        match f.try_lock() {
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e),
            Ok(()) => {}
        }
        Ok((at(f.metadata()?) == at(dir.symlink_metadata()?)).then_some(f))
    };
    match take() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        other => other,
    }
}

/// Removes the folders in `base` whose process is gone.
fn sweep(base: &Path) {
    for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(PREFIX)
            && let Ok(Some(_lock)) = lock(&e.path())
        {
            remove(&e.path());
        }
    }
}

/// Whether nothing is at `dir` any more. A link there, or in it, is removed and not followed.
fn remove(dir: &Path) -> bool {
    let gone = || match std::fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(e) => e.kind() == ErrorKind::NotFound && dir.symlink_metadata().is_err(),
    };
    gone() || {
        loosen(dir);
        gone()
    }
}

/// Lets the owner write in every folder of `dir`, so that what is in it can be removed.
fn loosen(dir: &Path) {
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let _ = std::fs::set_permissions(dir, Permissions::from_mode(0o700));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        loosen(&e.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_goes_with_a_panic_whatever_is_in_it_and_no_link_is_followed() {
        let apart = Scratch::new("apart");
        std::fs::write(apart.join("kept"), "x").unwrap();
        std::fs::set_permissions(&apart, Permissions::from_mode(0o500)).unwrap();
        let mut was = PathBuf::new();
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let dir = Scratch::new("panics");
            was = dir.clone();
            std::fs::create_dir_all(dir.join("a/b")).unwrap();
            std::fs::write(dir.join("a/b/x"), "x").unwrap();
            std::os::unix::fs::symlink(&apart, dir.join("a/link")).unwrap();
            for (d, mode) in [("a/b", 0o000), ("a", 0o500), ("", 0o500)] {
                std::fs::set_permissions(dir.join(d), Permissions::from_mode(mode)).unwrap();
            }
            // A panic that prints nothing.
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(end.is_err() && was.symlink_metadata().is_err(), "{}", was.display());
        assert!(apart.join("kept").exists() && apart.metadata().unwrap().mode() & 0o777 == 0o500);
    }

    #[test]
    fn only_folders_of_tests_that_are_gone_are_swept() {
        let base = Scratch::new("sweep");
        let made = |name: &str| {
            let d = base.join(name);
            std::fs::create_dir_all(d.join("in")).unwrap();
            d
        };
        let (dead, live, other) = (made("pud-scratch-1-0-dead"), made("pud-scratch-1-0-live"), made("pud-test-1-other"));
        let link = base.join("pud-scratch-1-0-link");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        std::fs::set_permissions(&dead, Permissions::from_mode(0o500)).unwrap();
        let held = lock(&live).unwrap().unwrap();
        assert!(lock(&live).unwrap().is_none() && lock(&base.join("none")).unwrap().is_none());
        sweep(&base);
        assert_eq!([&dead, &live, &other, &link].map(|d| d.symlink_metadata().is_ok()), [false, true, true, true]);
        drop(held);
        // Another test's fork can hold a copy of the lock for a moment.
        assert!((0..100).any(|_| {
            sweep(&base);
            std::thread::sleep(Duration::from_millis(10));
            !live.exists()
        }));
        assert!(other.join("in").exists());
    }
}
