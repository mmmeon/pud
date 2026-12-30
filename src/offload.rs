//! `pud run`: one command on the machine that suits it, on this checkout as it is now.
//!
//! The working tree (uncommitted and untracked files too, ignored ones not) becomes a temporary
//! commit in a store of pud's own (`snap`), so nothing in the repo here changes. It is pushed over
//! the shared ssh connection into a checkout only pud uses, `~/.cache/pud/run/<name>-<hash>` there,
//! never to `origin`. A jailed run on this machine works the same way, in a copy here, with no ssh; an
//! unjailed one here (`run_here`) needs no copy. Ignored files there, such as `target/`, stay between runs, so builds are
//! incremental. Runs in one checkout take turns.
//!
//! `--get` brings files back after a command that succeeded, then deletes the ignored and untracked
//! files there unless `--keep`. They wait in a tar file outside the tree, made under the lock, so
//! the cleaning and the next run cannot touch them before they have arrived. `--clean` deletes them
//! after any command, failed ones too. `pud clean` deletes the whole checkout there, and with `--all` every one no run uses.

use crate::config::{self, Machine};
use crate::jail::{self, Net};
use crate::place_files;
use crate::read::quote;
use crate::repofile::{self, Setup};
use crate::send;
use crate::sha;
use crate::snap::{self, Checkout, GIT_ENV, Guard, Mount, Snapshot, first_line};
use crate::slot::{self, TAKEN};
use crate::ssh;
use crate::start::session_part;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::Duration;

/// What comes back after the command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Get {
    /// Relative to the directory the command runs in, as `get_path` leaves them.
    pub paths: Vec<String>,
    /// Leave the build files there, for a faster next build.
    pub keep: bool,
    /// They come from the repo's file and not from the caller: `get_script`.
    pub default: bool,
}

/// Which checkout a directory was in when the run was asked for: `snap::Checkout`'s identities.
#[derive(Debug, Clone, PartialEq)]
pub struct Ids {
    pub top: String,
    pub common: String,
}

impl Ids {
    pub fn of(c: &Checkout) -> Ids {
        Ids { top: c.top_id.clone(), common: c.common_id.clone() }
    }
}

/// How to run the command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct How {
    pub get: Get,
    /// Delete the build files there after the command, even when it failed. Never done here, where they are
    /// the owner's own.
    pub clean: bool,
    /// In a jail (`jail`), in a checkout apart from the one unjailed runs use: a build there could leave
    /// programs that a later `cargo` run outside the jail would start.
    pub jail: bool,
    /// What the jail can reach.
    pub net: Net,
    /// The checkout asked for. A jailed run refuses another one: an agent can swap the directory for a link to
    /// a repo it may not read while the run waits for room.
    pub ids: Option<Ids>,
    /// Whose slot it is, for `pud status` there: `who`.
    pub who: String,
    /// The most slots that may be held there with this run's (`place::slots_max`).
    pub slots: u32,
    /// Its place in the queue there (`slot::Ticket`).
    pub ticket: Option<u64>,
    /// The memory cap; 0 is none.
    pub mem_mb: u64,
    /// The folders of the machine's `path` setting, as shell words: a jailed run may read them.
    pub path: Vec<String>,
    /// Most seconds to wait for another run in the same copy; `None` is as long as it takes.
    pub lock_secs: Option<u64>,
    /// What the repo's file wants run in the copy first.
    pub setup: Option<Setup>,
    /// The caller asked for the setup. An unjailed run does it only then: the command may be harmless, and the repo chose the setup.
    pub setup_asked: bool,
}

/// What became of a command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ran {
    pub code: i32,
    /// `supervise`'s peak; 0 is unknown.
    pub peak_mb: u64,
}

/// A `--get` path, tidied: below the current directory, on both machines.
pub fn get_path(s: &str) -> Result<String, String> {
    let mut parts = vec![];
    for c in Path::new(s).components() {
        match c {
            Component::CurDir => {}
            Component::Normal(p) if p != ".git" => parts.push(p.to_string_lossy().into_owned()),
            _ => parts.clear(),
        }
        if !matches!(c, Component::CurDir) && parts.is_empty() {
            break;
        }
    }
    if parts.is_empty() {
        return Err(format!("--get takes a file or directory below the current one, not {s}"));
    }
    Ok(parts.join("/"))
}

/// The checkout's directory name there: readable, and one per checkout of this machine. The hash is one
/// nobody can make collide, or an agent could name a directory so that it shares another checkout's copy.
pub fn key(host: &str, top: &Path) -> String {
    let name = session_part(&top.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let hash = sha::sha256(&[host.as_bytes(), b":", top.as_os_str().as_encoded_bytes()].concat());
    format!("{name}-{}", &hash[..32])
}

/// The name of `cwd`'s copy for a run like `how`, if `cwd` is in a checkout.
pub fn copy_name(cwd: &Path, how: &How) -> Option<String> {
    Some(key(&config::hostname(), &snap::find(cwd).ok()?.top) + kind(how))
}

/// For the probe: a `built=<name>` line per copy whose last command left its build files. `run_script`
/// marks them; a jailed command cannot, since `.git` is read-only to it. And what the copies took in all when `TIDY` last
/// looked (`copies_kb=`), since measuring them takes long.
pub const BUILT_SCRIPT: &str = r#"for f in "${XDG_CACHE_HOME:-$HOME/.cache}"/pud/run/*/.git/pud-built; do
  [ -e "$f" ] && { f=${f%/.git/pud-built}; echo "built=${f##*/}"; }
done
k=$(cat "${XDG_CACHE_HOME:-$HOME/.cache}/pud/run.size" 2>/dev/null) && echo "copies_kb=$k"
"#;

/// A checkout there that no run has used for this long is deleted by the next run on that machine.
pub const EXPIRE_DAYS: u32 = 7;
/// The disk (GB) pud's copies may use on a machine in all, unless it sets `run_disk_gb`.
pub const DISK_GB: u32 = 10;

/// Git for the scripts, without the config or variables of the account it runs in: the files are an
/// agent's, and their attributes could name a filter, such as LFS, that the owner's config defines.
const GIT: &str = "pgit() { env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_COMMON_DIR GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_ATTR_NOSYSTEM=1 git \"$@\"; }\n";

/// `prepare_script`, after the line that sets `key`, `from`, `mins`, `cap` and `tidy`. The values stay in variables: put
/// into the text one after another, a directory named like a placeholder would run as part of the script.
const PREPARE: &str = r#"for t in git flock setsid; do command -v $t >/dev/null || { echo "$t is not installed there" >&2; exit 1; }; done
b="${XDG_CACHE_HOME:-$HOME/.cache}/pud/run"
# The files of the copies are as open as the command makes them, so others on the machine are kept out here.
mkdir -p "$b" && chmod 700 "${b%/run}"
d="$b/$key"
l="$d/.git/pud-lock"
# A deletion looks at the time of the lock and moves the copy away while it holds it, so it is touched under the lock
# too: either the deletion sees a copy in use, or this sees that the copy went and makes it again. A run holds the lock
# for longer, and touches it when it ends.
for try in 1 2 3; do
  if [ ! -e "$d/.git/pud-ready" ]; then
    mkdir -p "$d" && pgit -c init.defaultBranch=main init -q "$d" &&
    pgit -C "$d" config core.hooksPath /dev/null && pgit -C "$d" config receive.shallowUpdate true &&
    : > "$d/.git/pud-ready" || exit 1
    echo new=
  fi
  ( flock -w 1 9; touch "$l" && [ "$l" -ef /dev/fd/9 ] ) 9>>"$l" && break
  [ $try -lt 3 ] || { echo "cannot lock $d" >&2; exit 1; }
done
[ -z "$from" ] || printf '%s\n' "$from" > "$d/.git/pud-from"
# Left by a push that was killed; a push holds them for a moment only.
find "$d/.git/refs/pud" "$d/.git/packed-refs.lock" "$d/.git/shallow.lock" -name '*.lock' -mmin +10 -exec rm -f {} + 2>/dev/null
echo "dir=$d"
old() { [ -n "$(find "$1/.git/pud-lock" -mmin "+$mins" 2>/dev/null)" ]; }
for x in "$b"/*; do
  [ -e "$x/.git/pud-ready" ] && old "$x" || continue
  ( flock -n 9 && old "$x" && mv "$x" "$b/.expired-$$-${x##*/}" && echo "expired=${x##*/}" ) 9>>"$x/.git/pud-lock"
done
setsid sh -c "$tidy" sh "$b" "$cap" </dev/null >/dev/null 2>&1 &
exit 0
"#;

/// Run in the background by `prepare_script`, since both measuring and deleting a `target/` take time: `$1`
/// is the directory of copies, `$2` the most KiB they may use, 0 for no cap. Deletes what expired, then
/// the least recently used copies until the rest fit.
///
/// A copy that a run holds stays, and so does one used in the last 10 minutes: a run touches its copy
/// before it pushes to it, and locks it only after. One process does this at a time.
const TIDY: &str = r#"b=$1 cap=$2
gone() {
  for x in "$b"/.expired-*; do
    [ -e "$x" ] && [ ! -L "$x" ] || continue
    chmod -R u+w "$x"
    rm -rf "$x"
  done
}
gone
exec 7<"$b"
flock -n 7 || exit 0
all=$(for x in "$b"/*; do
  [ -e "$x/.git/pud-ready" ] && [ -e "$x/.git/pud-lock" ] || continue
  echo "$(stat -c %Y "$x/.git/pud-lock") $(du -sk "$x" 2>/dev/null | cut -f1) ${x##*/}"
done | sort -n)
used=$(echo "$all" | awk '{s += $2} END {print s + 0}')
echo "$used" > "$b.size"
[ "$cap" -gt 0 ] || exit 0
echo "$all" | while read -r _ size name; do
  [ "$used" -gt "$cap" ] || break
  x=$b/$name
  ( flock -n 9 && [ -n "$(find "$x/.git/pud-lock" -mmin +10)" ] && mv "$x" "$b/.expired-$$-$name" ) 9>>"$x/.git/pud-lock" || continue
  used=$((used - size))
  echo "$used" > "$b.size"
done
gone
"#;

/// Makes the checkout there if it is missing, and prints `new=` if so and `dir=<absolute path>`.
/// Then deletes expired checkouts, with an `expired=<name>` line each. The time of `.git/pud-lock` is
/// the last use, and a held lock is a run still going. An expired one is renamed first, so a deletion
/// cut short is finished by the next run, and deleted in the background (`TIDY`), with what is over `disk_gb`.
///
/// `top` is the checkout here: the copy keeps it with `here()` in `.git/pud-from`, for `clean_gone`.
pub fn prepare_script(key: &str, top: &Path, disk_gb: u32) -> String {
    let top = top.to_str().filter(|t| !t.chars().any(char::is_control));
    let from = top.map(|t| format!("{}\t{t}", here())).unwrap_or_default();
    let (mins, cap) = (EXPIRE_DAYS * 24 * 60, u64::from(disk_gb) << 20);
    format!("key={} from={} mins={mins} cap={cap} tidy={}\n{GIT}{PREPARE}", quote(key), quote(&from), quote(TIDY))
}

/// This machine, as a copy keeps it: two may have the same host name.
fn here() -> String {
    let id = std::fs::read("/etc/machine-id").map(|b| sha::sha256(&b)[..16].to_string()).unwrap_or_default();
    format!("{}:{id}", config::hostname())
}

/// `clean_script`, after the line that sets the names as `$@`, `idle`, `all` and `dry`.
const CLEAN: &str = r#"b="${XDG_CACHE_HOME:-$HOME/.cache}/pud/run"
if [ -n "$all" ]; then
  for f in "$b"/*/.git/pud-ready; do
    k=${f%/.git/pud-ready}
    [ -e "$f" ] && set -- "$@" "${k##*/}"
  done
fi
kb() { du -sk "$1" 2>/dev/null | cut -f1; }
idle() {
  # A push may take longer than that, and only its objects show it. They come first: looking at them takes time, in
  # which a run may start and touch the lock, though it waits only a second to hold it.
  new=$(find "$1/.git/objects" ! -mmin +10) && [ -z "$new" ] || return 1
  [ -n "$(find "$1/.git/pud-lock" -mmin +10)" ]
}
for k; do
  x="$b/$k"
  # Not through a link: chmod would follow it.
  [ -e "$x/.git/pud-ready" ] && [ ! -L "$x" ] || continue
  # Opening a lock that is not there would make it.
  [ -z "$dry" ] || [ -e "$x/.git/pud-lock" ] || { echo "busy=$k"; continue; }
  t="$b/.expired-$$-$k"
  [ -z "$dry" ] || t=$x
  ( flock -n 9 && { [ -z "$idle" ] || idle "$x"; } || { echo "busy=$k"; exit 3; }
    [ -n "$dry" ] || mv "$x" "$t" || { echo "left=$k"; exit 3; } ) 9>>"$x/.git/pud-lock"
  case $? in
  0) ;;
  3) continue ;;
  # The lock did not open. Without the copy, another deletion was faster.
  *) [ ! -e "$x" ] || echo "left=$k"; continue ;;
  esac
  [ -z "$all" ] || printf 'size=%s\t%s\t%s\n' "$(kb "$t")" "$k" "$(head -n 1 "$t/.git/pud-from" 2>/dev/null)"
  [ -z "$dry" ] || { echo "gone=$k"; continue; }
  chmod -R u+w "$t" 2>/dev/null
  if rm -rf "$t"; then echo "gone=$k"; else echo "left=$k"; fi
  rm -f "$b.size"
done
# Deletions cut short. The next run finishes them, but a machine short of disk gets none.
[ -z "$all" ] || for x in "$b"/.expired-*; do
  [ -e "$x" ] && [ ! -L "$x" ] || continue
  # Its own were tried and named above.
  case $x in "$b/.expired-$$-"*) continue ;; esac
  n=$(kb "$x")
  if [ -z "$dry" ]; then
    chmod -R u+w "$x" 2>/dev/null
    rm -rf "$x" || { echo "left=${x##*/}"; continue; }
  fi
  echo "rest=$n"
done
echo done=
"#;

/// Deletes the checkouts `keys` there, with a `gone=<name>` line each, `busy=<name>` for one a run holds, or
/// `left=<name>`. Renamed first, as in `prepare_script`, so a run finishes a deletion cut short. With `idle` one used in
/// the last 10 minutes is busy too, as is one that got objects since then, by a long push: a run touches its copy before it pushes to it,
/// and locks it only after.
pub fn clean_script(keys: &[String], idle: bool) -> String {
    let names: String = keys.iter().map(|k| format!(" {}", quote(k))).collect();
    format!("set --{names}; idle={} all= dry=\n{CLEAN}", if idle { "1" } else { "" })
}

/// `clean_script` for every copy there, idle ones only, with a `size=<KiB>\t<name>\t<pud-from>` line before each `gone=`
/// and a `rest=<KiB>` for each deletion cut short before. With `dry` nothing changes.
fn clean_all_script(dry: bool) -> String {
    format!("set --; idle=1 all=1 dry={}\n{CLEAN}", if dry { "1" } else { "" })
}

const KILLED: &str = "pud: the command was killed (SIGKILL), perhaps by the memory cap; run_mem_gb in machines.toml sets it";

/// Whether `at`, the checkout here, has a `Cargo.lock` that wants crates from a registry.
fn wants_crates(at: &Checkout) -> bool {
    [at.top.clone(), at.top.join(&at.prefix)].iter().map(|d| d.join("Cargo.lock")).any(|f| {
        f.symlink_metadata().is_ok_and(|m| m.is_file()) && std::fs::read_to_string(&f).is_ok_and(|t| t.contains("\nsource = \"registry+"))
    })
}

/// After a failed run without a network: cargo's own error names no way out. Such a run shares its copy with
/// those that reach the registries. Only looks whether the directory is there: what is in the copy may be the build's work.
fn crates_note(dir: &str, machine: &str) -> String {
    let fetch = quote(&format!("pud: --offline: this copy has no crates yet, which may be why; fetch them once with pud run-jailed --on {machine} -- cargo fetch"));
    format!("[ $c = 0 ] || [ -d {}/.git/pud-home/.cargo/registry/cache ] || echo {fetch} >&2\n", quote(dir))
}

/// The endings of a checkout's copies: unjailed, jailed, and jailed with the whole network. The last is
/// apart because an agent's runs share the second, and what they leave in it must not get that network.
const KINDS: [&str; 3] = ["", "-jail", "-jail-net"];

fn kind(how: &How) -> &'static str {
    KINDS[match (how.jail, &how.net) {
        (false, _) => 0,
        (true, Net::All) => 2,
        (true, _) => 1,
    }]
}

/// Deletes the copies on `m`, of every kind, of the checkout around `cwd`. Returns how many there were.
pub fn clean(m: &Machine, cwd: &Path) -> Result<usize, String> {
    if let Some(e) = ssh::needs_login(m) {
        return Err(e);
    }
    let key = key(&config::hostname(), &snap::find(cwd)?.top);
    let (gone, busy) = delete(m, &clean_script(&KINDS.map(|k| format!("{key}{k}")), false))?;
    if busy > 0 { Err("a pud run is using a copy there; try again when it ends".into()) } else { Ok(gone.len()) }
}

/// The checkout a copy called `name` was made from, by `from` (its `.git/pud-from`), if that was one of `here`, this
/// machine, and is gone. The name holds a hash of the path, so a damaged `from` fits no copy. The directory it was in must
/// be there with something in it: a disk that is not mounted leaves nothing, or an empty directory.
fn orphan<'a>(name: &str, from: &'a str, here: &str) -> Option<&'a str> {
    let (h, path) = from.split_once('\t')?;
    let (host, _) = here.rsplit_once(':')?;
    let top = Path::new(path);
    let own = h == here && top.is_absolute() && name.strip_prefix(&key(host, top)).is_some_and(|k| KINDS.contains(&k));
    let missing = || top.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let around = || top.parent().and_then(|p| p.read_dir().ok()).is_some_and(|mut d| d.next().is_some());
    (own && missing() && around()).then_some(path)
}

/// Deletes the copies on `m` of checkouts that are gone from this machine, such as worktrees whose work has landed.
/// Returns the paths those had, and how many copies are left as in use. Copies made before pud wrote down where they come
/// from stay until they expire.
pub fn clean_gone(m: &Machine) -> Result<(Vec<String>, usize), String> {
    if crate::sweep::sandboxed() {
        return Err("--gone in a sandbox, where a checkout may only be out of sight; run it outside".into());
    }
    if let Some(e) = ssh::needs_login(m) {
        return Err(e);
    }
    let list = r#"for f in "${XDG_CACHE_HOME:-$HOME/.cache}"/pud/run/*/.git/pud-from; do
  [ -f "$f" ] && { n=${f%/.git/pud-from}; printf '%s\t%s\n' "${n##*/}" "$(head -n 1 "$f")"; }
done
true"#;
    let out = ssh::output(m, None, || send::command(m, list)).map_err(|e| format!("cannot run ssh: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "cannot list the copies there"));
    }
    let (here, text) = (here(), String::from_utf8_lossy(&out.stdout));
    let lost: Vec<(&str, &str)> = text.split('\n').filter_map(|l| l.split_once('\t')).filter_map(|(n, from)| Some((n, orphan(n, from, &here)?))).collect();
    if lost.is_empty() {
        return Ok((vec![], 0));
    }
    let (gone, busy) = delete(m, &clean_script(&lost.iter().map(|(n, _)| n.to_string()).collect::<Vec<_>>(), true))?;
    Ok((lost.iter().filter(|(n, _)| gone.iter().any(|g| g == n)).map(|(_, p)| p.to_string()).collect(), busy))
}

/// What `clean_all` deleted, or would.
#[derive(Debug, Default, PartialEq)]
pub struct Cleaned {
    /// The checkout each copy was made from, or its name when it does not say, and its size in KiB.
    pub gone: Vec<(String, u64)>,
    /// Copies left as in use.
    pub busy: usize,
    /// Copies that could not be deleted.
    pub left: usize,
    /// KiB of deletions cut short before.
    pub rest: u64,
}

/// Deletes every copy on `m` that no run is using, whatever checkout or machine it is from. Only the locks there say so,
/// so unlike `clean_gone` it needs to know nothing about the checkouts.
pub fn clean_all(m: &Machine, dry: bool) -> Result<Cleaned, String> {
    if let Some(e) = ssh::needs_login(m) {
        return Err(e);
    }
    let out = ssh::output(m, None, || send::command(m, &clean_all_script(dry))).map_err(|e| format!("cannot run ssh: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !text.lines().any(|l| l == "done=") {
        return Err(ssh::failure(m, &out, "cannot delete the copies there"));
    }
    Ok(cleaned(&text))
}

/// Reads what `clean_all_script` printed.
fn cleaned(text: &str) -> Cleaned {
    let mut c = Cleaned::default();
    let mut last = None;
    for (what, v) in text.lines().filter_map(|l| l.split_once('=')) {
        match what {
            "size" => {
                let mut f = v.splitn(4, '\t');
                let (kb, name, _, path) = (f.next(), f.next(), f.next(), f.next());
                last = Some((path.or(name).unwrap_or_default().to_string(), kb.and_then(|k| k.parse().ok()).unwrap_or(0)));
            }
            "gone" => c.gone.push(last.take().unwrap_or((v.to_string(), 0))),
            "busy" => c.busy += 1,
            "left" => c.left += 1,
            "rest" => c.rest += v.parse().unwrap_or(0),
            _ => {}
        }
    }
    c
}

/// Runs a `clean_script` on `m`: which copies went, and how many are in use.
fn delete(m: &Machine, script: &str) -> Result<(Vec<String>, usize), String> {
    let out = ssh::output(m, None, || send::command(m, script)).map_err(|e| format!("cannot run ssh: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let with = |what: &str| text.lines().filter_map(|l| l.strip_prefix(what)).map(String::from).collect::<Vec<_>>();
    if !out.status.success() || with("done=").is_empty() || !with("left=").is_empty() {
        return Err(ssh::failure(m, &out, "cannot delete a copy there"));
    }
    Ok((with("gone="), with("busy=").len()))
}

/// The refspecs that carry a snapshot. HEAD goes too, so a later push still shares history with the
/// checkout there after git here has dropped the old snapshots.
pub fn refspecs(s: &Snapshot) -> Vec<String> {
    let mut v = vec![format!("+{}:refs/pud/snapshot", s.commit)];
    v.extend(s.head.as_ref().map(|h| format!("+{h}:refs/pud/head")));
    v
}

/// `script` on `m`, for a run in a copy. Here it gets none of this session's git variables.
fn there(m: &Machine, script: &str) -> Command {
    let mut c = send::command(m, script);
    if m.is_local() {
        snap::clean_env(&mut c);
    }
    c
}

/// The command as shell: words as given, or one word as a line for `sh`.
fn words(command: &[String]) -> String {
    match command {
        [one] => format!("sh -c {}", quote(one)),
        many => many.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "),
    }
}

/// Runs `command`, wrapped (`jail::wrap`), in its own session (`setsid`) with no input, and leaves its exit code in `$c`.
///
/// The script's stdin is the line to pud: when it closes (Ctrl-C, or a dropped connection), the
/// command's whole process group is ended. The locks on fds 8 and 9 stay with the script's shell
/// alone, so a daemon the build leaves cannot keep them.
///
/// Meanwhile it looks every second at how much memory the command's scope (`jail::cap`) holds, and keeps the most
/// (MiB) in the file `peak`. Not the kernel's own peak, which counts the files it has read too.
fn supervise(command: &[String], wrap: &str, peak: &str) -> String {
    format!(
        "exec 3<&0\n\
         rm -f {peak}\n\
         setsid sh -c {} sh {} </dev/null 3<&- 8>&- 9>&- &\n\
         p=$!\n\
         trap 'kill -s TERM -- -$p 2>/dev/null' HUP INT TERM\n\
         ( while read -r _ <&3; do :; done; kill -s TERM -- -$p; sleep 5; kill -s KILL -- -$p ) >/dev/null 2>&1 8>&- 9>&- &\n\
         w=$!\n\
         ( own=$(sed -n 's/^0:://p' /proc/self/cgroup); g=$own; m=0\n\
         \x20 while [ -d /proc/$p ]; do\n\
         \x20   [ \"$g\" != \"$own\" ] || g=$(sed -n 's/^0:://p' /proc/$p/cgroup)\n\
         \x20   if [ \"$g\" != \"$own\" ]; then\n\
         \x20     n=0; while read -r k v; do case $k in anon|shmem) n=$((n+v));; esac; done <\"/sys/fs/cgroup$g/memory.stat\"\n\
         \x20     [ $n -le $m ] || {{ m=$n; echo $((m/1048576)) >{peak}; }}\n\
         \x20   fi\n\
         \x20   sleep 1\n\
         \x20 done ) >/dev/null 2>&1 </dev/null 3<&- 8>&- 9>&- &\n\
         s=$!\n\
         wait $p 2>/dev/null\n\
         c=$?\n\
         kill $w $s 2>/dev/null; wait $w $s 2>/dev/null\n\
         if kill -s TERM -- -$p 2>/dev/null; then\n\
         \x20 n=0; while [ $n -lt 5 ] && kill -s 0 -- -$p 2>/dev/null; do sleep 1; n=$((n+1)); done\n\
         \x20 kill -s KILL -- -$p 2>/dev/null\n\
         fi\n\
         [ $c -ne {TAKEN} ] || c=1\n",
        quote(wrap),
        words(command)
    )
}

/// The part of `run_script` that runs the repo's setup at the top of the copy, under the same `wrap` as the command, when it is due.
/// `.git/pud-setup` keeps the command and the blobs of the lockfiles of the last one that succeeded; a jailed command cannot write
/// it. It goes before the setup starts, and before a `clean` that deletes what the setup made.
///
/// What it writes must be ignored by git, or the next checkout undoes it: then no mark is left, and it runs each time. The next
/// one goes by its own ignore rules, so `run_script` drops the mark when they are not those of `.git/pud-ignores`.
const IGNORES: &str = "pgit ls-files -s -- ':(top,glob)**/.gitignore'";

fn setup_script(dir: &str, setup: &Setup, how: &How, wrap: &str, clean: &str) -> String {
    let d = quote(dir);
    let file = repofile::NAME;
    let line = quote(&setup.command);
    let list = |paths: &mut dyn Iterator<Item = String>| paths.map(|p| quote(&p)).collect::<Vec<_>>().join(" ");
    let blobs = if setup.lock.is_empty() {
        format!("pgit -C {d} ls-files -s -- {}", list(&mut repofile::LOCKS.iter().map(|l| format!(":(top,glob)**/{l}"))))
    } else {
        format!("pgit --literal-pathspecs -C {d} ls-files -s --error-unmatch -- {}", list(&mut setup.lock.iter().cloned()))
    };
    let redo = if how.clean { clean } else { "" };
    let due = if how.jail || how.setup_asked {
        format!(
            "rm -f {d}/.git/pud-setup\n\
             printf 'pud: setup of {file}: %s\\n' {line} >&2\n\
             {{ {run}}} >&2\n\
             if [ $c -ne 0 ]; then\n\
             \x20 [ $c -ne 137 ] || echo {killed} >&2\n\
             \x20 echo \"pud: the setup of {file} failed (exit $c), so the command did not run; the next run tries it again\" >&2\n\
             {redo}\x20 exit 125\n\
             fi\n\
             more=$(pgit -C {d} ls-files -o -m --exclude-standard --directory 2>/dev/null | head -n 1)\n\
             if [ -z \"$more\" ]; then {IGNORES} >{d}/.git/pud-ignores && printf '%s\\n' \"$want\" >{d}/.git/pud-setup\n\
             else printf 'pud: warning: the setup runs each time, as it writes files that git does not ignore, such as %s\\n' \"$more\" >&2; fi\n",
            run = supervise(std::slice::from_ref(&setup.command), wrap, &format!("{d}/.git/{}", peak_name())),
            killed = quote(KILLED),
        )
    } else {
        format!("printf 'pud: not run, as this run has no jail: the setup of {file}; --setup runs it: %s\\n' {line} >&2\n")
    };
    format!(
        "want=$(printf '%s\\n' {line}; {blobs} 2>/dev/null) || {{ echo 'pud: {file}: lock names a file that was not sent; is it there, and not ignored?' >&2; exit 125; }}\n\
         if [ \"$(cat {d}/.git/pud-setup 2>/dev/null)\" != \"$want\" ]; then\n{due}fi\n"
    )
}

/// The part of `run_script` that leaves what `--get` asked for in the tar, after a command that succeeded; `inner` runs a command as
/// the build ran, in the jail if it had one.
///
/// Paths that the repo's file gives are narrower, since the caller may not have thought of them: only the files this run wrote (by
/// `mark`, and the change time, which a build cannot set), or a lint would bring back the build of last week; never where a file
/// was sent from, so no source is overwritten; and not below a link. The rest is named. The numbers of those in the tar go to `list_name`.
/// Failing to bring them back is no failure of the run.
fn get_script(dir: &str, prefix: &str, get: &Get, inner: &str) -> String {
    let d = quote(dir);
    let tar = quote(&format!("{dir}/.git/{}", tar_name()));
    if !get.default {
        let paths = get.paths.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ");
        return format!("{inner}tar -cf - -- {paths} </dev/null >{tar} || {{ rm -f {tar}; echo 'pud: the command succeeded but --get failed; its files are still there' >&2; exit 125; }}\n");
    }
    let (files, part) = (quote(&format!("{dir}/.git/{}.files", tar_name())), quote(&format!("{dir}/.git/{}.part", tar_name())));
    let mut s = format!("got= old=\n: >{files}\n");
    for (i, p) in get.paths.iter().enumerate() {
        let top = if prefix.is_empty() { p.clone() } else { format!("{prefix}/{p}") };
        let links: String = top.match_indices('/').map(|(n, _)| format!("[ -L {} ] || ", quote(&format!("{dir}/{}", &top[..n])))).collect();
        s += &format!(
            "if [ -n \"$(pgit --literal-pathspecs -C {d} ls-files -- {top} | head -n 1)\" ]; then printf 'pud: not copied back: %s holds files that were sent; --get takes it anyway\\n' {q} >&2\n\
             elif {links}{{ {inner}find {at} ! -type d -cnewer {d}/.git/{mark} -print0 </dev/null >{part} 2>/dev/null; [ ! -s {part} ]; }}; then old=\"$old \"{q}\n\
             else cat {part} >>{files}; got=\"$got {i}\"; fi\n",
            top = quote(&top),
            q = quote(p),
            at = quote(&format!("./{p}")),
            mark = mark_name(),
        );
    }
    s + &format!(
        "[ -z \"$old\" ] || printf 'pud: not copied back, as this run did not write it:%s; --get takes it anyway\\n' \"$old\" >&2\n\
         [ -z \"$got\" ] || {inner}tar -cf - --null -T - <{files} >{tar} || {{ rm -f {tar}; got=; echo 'pud: warning: could not pack the get of {}' >&2; }}\n\
         rm -f {files} {part}\n\
         echo \"$got\" >{d}/.git/{}\n",
        repofile::NAME,
        list_name()
    )
}

/// The script that takes a heavy slot, checks the snapshot out in `dir` and runs `command` there.
/// It waits for the checkout before it takes the slot, so a waiting run holds none. If the copy was
/// deleted or moved away meanwhile it exits `TAKEN`, so that pud starts over with a new one.
///
/// With `get`, a command that succeeded leaves those paths in `tar_name`'s file under `.git`. After a
/// jailed one tar runs in the jail too, so a link it left cannot bring back a file from outside.
///
/// The repo's setup runs first (`setup_script`), once the snapshot is there.
///
/// With `clean`, the build files go whatever the command's code, but not when `get` failed: they are the
/// only copy of what was asked for.
pub fn run_script(dir: &str, s: &Snapshot, command: &[String], how: &How) -> String {
    let get = &how.get;
    let jailed = how.jail.then_some((dir, &how.net));
    let (d, commit) = (quote(dir), quote(&s.commit));
    let reset = s.head.as_ref().map(|h| format!(" && pgit reset -q --soft {}", quote(h))).unwrap_or_default();
    // The setup's mark first: what it made goes too, all or in part.
    let clean = format!("rm -f {d}/.git/pud-setup; pgit -C {d} clean -ffdxq >&2 && rm -f {d}/.git/pud-built || echo 'pud: warning: could not delete every build file there' >&2\n");
    let mut after = String::new();
    if !get.paths.is_empty() {
        let inner = jailed.map_or(String::new(), |_| format!("sh -c {} sh ", quote(&jail::wrap(Some((dir, &Net::None)), 0, &how.path))));
        after = format!(
            "if [ $c -eq 0 ]; then\n{}{}fi\n{}",
            get_script(dir, &s.prefix, get, &inner),
            if get.keep || how.clean { "" } else { &clean },
            if get.default { format!("rm -f {d}/.git/{}\n", mark_name()) } else { String::new() },
        );
    }
    if how.clean {
        after += &clean;
    }
    let wrap = jail::wrap(jailed, how.mem_mb, &how.path);
    let setup = how.setup.as_ref().map_or(String::new(), |s| setup_script(dir, s, how, &wrap, &clean));
    // The pause is longer than the steps in which a file's time goes, or the first files would look as old as the mark.
    let mark = if get.default { format!(": >{d}/.git/{}; sleep 0.05\n", mark_name()) } else { String::new() };
    let cd = if s.prefix.is_empty() {
        String::new()
    } else {
        let p = quote(&s.prefix);
        format!("cd ./{p} || {{ echo \"pud: that directory is not in the snapshot; is it ignored?\" >&2; exit 125; }}\n")
    };
    format!(
        "{GIT}cd {d} || exit {TAKEN}\n\
         exec 9>>.git/pud-lock\n\
         flock -n 9 || {{ echo 'pud: waiting for another pud run of this checkout' >&2\n{leave}flock{wait} 9 || {{ echo 'pud: it is still running; gave up' >&2; exit 125; }}; }}\n\
         [ .git/pud-lock -ef {d}/.git/pud-lock ] || exit {TAKEN}\n\
         {take}\
         find .git -maxdepth 1 '(' -name 'pud-get-*' -o -name 'pud-peak-*' -o -name 'pud-start-*' ')' -mtime +0 -exec rm -f {{}} +\n\
         rm -f .git/index.lock .git/HEAD.lock\n\
         {{ pgit checkout -qf --detach {commit} && {{ [ \"$({IGNORES})\" = \"$(cat .git/pud-ignores 2>/dev/null)\" ] || rm -f .git/pud-setup; }} && pgit clean -ffdq{reset}; }} </dev/null >&2 || {{ echo 'pud: cannot check out the snapshot there; pud clean deletes the copy' >&2; exit 125; }}\n\
         {setup}{cd}{mark}{run}\
         touch {d}/.git/pud-lock {d}/.git/pud-built\n\
         {after}exit $c\n",
        wait = how.lock_secs.map_or(String::new(), |s| format!(" -w {}", s.max(1))),
        // Others need not wait for that one too.
        leave = slot::leave_script(how.ticket),
        take = slot::take_script(how.slots, how.ticket, &how.who),
        run = supervise(command, &wrap, &format!("{d}/.git/{}", peak_name())),
    )
}

/// `<this machine>/<directory>`, for the checkout or directory `cwd` is in.
pub fn who(cwd: &Path) -> String {
    let top = snap::find(cwd).map_or_else(|_| cwd.to_path_buf(), |c| c.top);
    let name = top.file_name().unwrap_or(top.as_os_str()).to_string_lossy().into_owned();
    format!("{}/{name}", config::hostname()).chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

/// Runs a script with our output, holding its stdin open for as long as pud lives.
fn attend(mut script: Command) -> Result<i32, String> {
    let mut child = script.stdin(Stdio::piped()).spawn().map_err(|e| format!("cannot run the command: {e}"))?;
    ended(&mut child)
}

fn ended(child: &mut Child) -> Result<i32, String> {
    let line = child.stdin.take();
    let status = child.wait().map_err(|e| format!("cannot wait for the command: {e}"))?;
    drop(line);
    Ok(status.code().unwrap_or(1))
}

/// `attend`, with the output through pipes: a terminal is open for reading too, so a jailed command that has it
/// could take what the owner types there.
fn attend_apart(mut script: Command) -> Result<i32, String> {
    let mut child = script.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("cannot run the command: {e}"))?;
    // How often something came, how many streams are passing it on right now, and how many are open.
    let counts = Arc::new([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(2)]);
    let pass = |mut from: Box<dyn Read + Send>, mut to: Box<dyn Write + Send>| {
        let counts = counts.clone();
        std::thread::spawn(move || {
            let [came, passing, open] = &*counts;
            let mut buf = vec![0; 1 << 16];
            loop {
                let n = match from.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(n) if n > 0 => n,
                    _ => break,
                };
                passing.fetch_add(1, SeqCst);
                came.fetch_add(1, SeqCst);
                let gone = to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err();
                passing.fetch_sub(1, SeqCst);
                // Whoever read it is gone. So is `from` then, which tells the command.
                if gone {
                    break;
                }
            }
            drop(from);
            open.fetch_sub(1, SeqCst);
        });
    };
    pass(Box::new(child.stdout.take().expect("piped stdout")), Box::new(std::io::stdout()));
    pass(Box::new(child.stderr.take().expect("piped stderr")), Box::new(std::io::stderr()));
    let code = ended(&mut child);
    // What it left running may keep the pipes open, so only until nothing more comes.
    let [came, passing, open] = &*counts;
    let mut seen = came.load(SeqCst);
    let mut quiet = 0;
    while open.load(SeqCst) > 0 && quiet < 20 {
        std::thread::sleep(Duration::from_millis(10));
        let now = came.load(SeqCst);
        quiet = if now == seen && passing.load(SeqCst) == 0 { quiet + 1 } else { 0 };
        seen = now;
    }
    code
}

/// Runs `command` on this machine, in the current directory as it is, holding a heavy slot. `None`
/// when there is no slot for it any more. Never jailed.
pub fn run_here(m: &Machine, command: &[String], how: &How) -> Result<Option<Ran>, String> {
    let state = crate::session::seen_path().with_file_name("");
    let _ = std::fs::create_dir_all(&state);
    // Ctrl-C ends pud before it deletes its own.
    let old = |f: &std::fs::DirEntry| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 86400));
    for f in std::fs::read_dir(&state).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("pud-peak-") && old(f)) {
        let _ = std::fs::remove_file(f.path());
    }
    let peak = state.join(peak_name());
    let script = format!("{}{}exit $c\n", slot::take_script(how.slots, how.ticket, &how.who), supervise(command, &jail::wrap(None, how.mem_mb, &[]), &quote(&peak.to_string_lossy())));
    let code = attend(send::command(m, &script))?;
    let mb = std::fs::read_to_string(&peak).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    let _ = std::fs::remove_file(&peak);
    if code == 137 {
        eprintln!("{KILLED}");
    }
    Ok((code != TAKEN).then_some(Ran { code, peak_mb: mb }))
}

/// The file under `.git` there that holds what `--get` asked for. One a failed copy leaves is deleted
/// by a run a day or more later.
fn tar_name() -> String {
    format!("pud-get-{}.tar", std::process::id())
}

/// Beside it, for paths from the repo's file: which of them are in the tar, by number.
fn list_name() -> String {
    format!("pud-get-{}.list", std::process::id())
}

/// The file whose time says when the command started (`get_script`).
fn mark_name() -> String {
    format!("pud-start-{}", std::process::id())
}

/// The file that holds the peak of this run (`supervise`): in the copy's `.git`, or in pud's own state directory for a
/// run here. Its own for each run, as the copy's lock is free again when it is read.
fn peak_name() -> String {
    format!("pud-peak-{}", std::process::id())
}

/// Unpacks what `run_script` set aside into the current directory, then deletes it there. For a jailed
/// run, and for paths the caller did not name, by way of a directory of pud's own (`place_files`). Returns whether anything came.
fn fetch(m: &Machine, dir: &str, at: &Checkout, get: &Get, guard: Guard) -> Result<bool, String> {
    if guard == Guard::Plain && !get.default {
        return fetch_into(m, dir, &at.top.join(&at.prefix), &get.paths, guard, || Ok(())).map(|()| true);
    }
    // As the tar has them.
    let packed = if get.default { get.paths.iter().map(|p| format!("./{p}")).collect() } else { get.paths.clone() };
    let mut placed = place_files::Placed::default();
    let stage = snap::stage()?;
    let done = fetch_into(m, dir, &stage, &packed, guard, || {
        let mut record = None;
        if get.default {
            let path = crate::session::seen_path().with_file_name("placed").join(key(&config::hostname(), &at.top));
            let mut r = place_files::Record::open(&path).map_err(|e| format!("cannot use {}: {e}", path.display()))?;
            placed.ours = Some(r.read());
            record = Some(r);
        }
        let done = place_files::place(&stage, &snap::open(at)?, Path::new(&at.prefix), &get.paths, &mut placed);
        if let (Some(r), Some(ours)) = (&mut record, &placed.ours)
            && let Err(e) = r.write(&at.top, ours)
        {
            eprintln!("pud: warning: cannot note what was copied back, so the next run leaves it: {e}");
        }
        done
    });
    snap::unstage(&stage);
    let names = |v: &[PathBuf]| {
        let shown: Vec<String> = v.iter().take(5).map(|p| p.display().to_string().replace(char::is_control, "?")).collect();
        shown.join(", ") + if v.len() > 5 { ", ..." } else { "" }
    };
    if !placed.skipped.is_empty() {
        eprintln!("pud: warning: not copied back, since a --get that is jailed or from {} writes no special files or names starting with a dot: {}", repofile::NAME, names(&placed.skipped));
    }
    if !placed.kept.is_empty() {
        eprintln!("pud: not copied back, as what is here is not from an earlier get of {} or changed since, or is a link or a repo: {}; --get <path> brings files anyway", repofile::NAME, names(&placed.kept));
    }
    done.map(|()| placed.files > 0)
}

/// `fetch` for paths of the repo's file: only those that `get_script` packed. Returns them, or none when nothing was written here.
fn fetch_default(m: &Machine, dir: &str, at: &Checkout, get: &Get, guard: Guard) -> Result<Vec<String>, String> {
    let list = quote(&format!("{dir}/.git/{}", list_name()));
    let out = ssh::output(m, None, || there(m, &format!("cat {list} && rm -f {list}"))).map_err(|e| format!("cannot run ssh: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "what the run wrote is not known"));
    }
    let paths: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|n| get.paths.get(n.parse::<usize>().ok()?).cloned()).collect();
    let came = !paths.is_empty() && fetch(m, dir, at, &Get { paths: paths.clone(), ..get.clone() }, guard)?;
    Ok(if came { paths } else { vec![] })
}

/// `fetch` into `into`; `then` runs before the files there are deleted.
fn fetch_into(m: &Machine, dir: &str, into: &Path, paths: &[String], guard: Guard, then: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let path = format!("{dir}/.git/{}", tar_name());
    let failed = |e: String| format!("the command succeeded but copying back failed: {e}; the files are in {path} there");
    let mut unpacked = None;
    // The files go to tar, so what is left of the output here is empty.
    let sent = ssh::tries(m, || {
        let mut from = there(m, &format!("cat {}", quote(&path))).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let pipe = from.stdout.take().expect("piped stdout");
        unpacked = Some(snap::unpack(into, paths, guard).stdin(pipe).output());
        from.wait_with_output()
    });
    let sent = sent.map_err(|e| failed(format!("cannot run ssh: {e}")))?;
    let unpacked = unpacked.expect("set by the last try").map_err(|e| failed(format!("cannot run tar: {e}")))?;
    // First, as tar then failed over an empty archive. A tar that failed by itself ends the other end without a word.
    if !sent.status.success() && !ssh::past_config(&String::from_utf8_lossy(&sent.stderr)).is_empty() {
        return Err(failed(ssh::failure(m, &sent, "the connection ended early")));
    }
    if !unpacked.status.success() {
        return Err(failed(first_line(&unpacked.stderr, "tar failed")));
    }
    if !sent.status.success() {
        return Err(failed(ssh::failure(m, &sent, "the connection ended early")));
    }
    then().map_err(failed)?;
    let gone = ssh::output(m, None, || send::command(m, &format!("rm -f {}", quote(&path))));
    if !gone.is_ok_and(|o| o.status.success()) {
        eprintln!("pud: warning: could not delete {path} on {}", m.name);
    }
    Ok(())
}

/// The push of `refs` from a store of `snap` to `path` on `m`, over the shared connection and no other way; to
/// `path` here when `m` is this machine, where git runs in a jail too. No hook runs, here or there.
///
/// The store is the one thing the jailed git calls could write (`snap`), so it is not trusted to say
/// where its config is: a `commondir` file in it would, and that config could name a program to run.
pub fn push(m: &Machine, path: &str, from: &Path, opts: &[&str], refs: &[String], guard: Guard) -> Command {
    let dest = m.ssh.as_deref();
    let store = from.to_string_lossy();
    let mut env = GIT_ENV.to_vec();
    env.push(("GIT_COMMON_DIR", &store));
    let mut c = match dest {
        Some(_) => Guard::Plain.command("git", &[], &env),
        None => guard.command("git", &[Mount::Read(from), Mount::Write(Path::new(path))], &env),
    };
    c.stdin(Stdio::null()).arg("--git-dir").arg(from).args(["-c", "core.hooksPath=/dev/null", "-c", "protocol.allow=never", "-c"]);
    c.arg(if dest.is_some() { "protocol.ssh.allow=always" } else { "protocol.file.allow=always" });
    c.args(["push", "-q", "--no-verify", "--no-follow-tags", "--no-signed", "--recurse-submodules=no"]).args(opts);
    let Some(dest) = dest else {
        c.arg(path).args(refs);
        return c;
    };
    // git there may be outside the PATH that ssh gives too. An agent there may have written the config of the checkout, so
    // what in it names a program is off, as in `carry::GIT`; git 2.56 runs core.alternateRefsCommand on every push.
    c.arg(format!("--receive-pack={} git {RECEIVE} receive-pack", ssh::path(m)));
    c.arg(format!("{dest}:{path}")).args(refs);
    c.envs(git_ssh(m, dest));
    c
}

const RECEIVE: &str = "-c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.alternateRefsCommand=true -c receive.autogc=false";

/// Why a push to `m` failed. For a ref that the other side refused git says where to first, and then which and why.
pub fn push_error(m: &Machine, stderr: &[u8]) -> String {
    ssh::git_failure(m, stderr).unwrap_or_else(|| push_words(stderr))
}

fn push_words(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = ssh::past_config(&text);
    let line = |f: &dyn Fn(&str) -> bool| text.lines().find(|l| f(l)).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    match (line(&|l| l.contains("rejected]")), line(&|l| l.starts_with("remote: error:"))) {
        (Some(which), Some(why)) => format!("{which}: {why}"),
        (Some(which), None) => which,
        _ => line(&|l| !l.trim().is_empty() && !l.starts_with("To ")).unwrap_or_else(|| "git push failed".into()),
    }
}

/// For git to reach `dest` over the shared connection.
pub fn git_ssh(m: &Machine, dest: &str) -> [(&'static str, String); 2] {
    let mut args = ssh::options(m, dest, ssh::Mode::Batch);
    // git adds the destination itself.
    args.truncate(args.len() - 2);
    let words: Vec<String> = std::iter::once("ssh".to_string()).chain(args.iter().map(|a| quote(a))).collect();
    [("GIT_SSH_COMMAND", words.join(" ")), ("GIT_SSH_VARIANT", "ssh".into())]
}

/// Sends the checkout around `cwd` to a copy on `m` (this machine too, when jailed) and runs `command` there, its output going straight to
/// ours, then brings `get` back. Returns the command's exit code; `Err` when it never started or
/// its files did not arrive, with `ssh::FULL` first when the connection was full before it started; `None` when there is no slot for it any more.
pub fn run(m: &Machine, cwd: &Path, command: &[String], how: &How) -> Result<Option<Ran>, String> {
    if m.is_local() && !how.jail {
        return Err("an unjailed run here makes no copy".into());
    }
    let guard = if how.jail { Guard::Jail } else { Guard::Plain };
    let at = snap::find(cwd)?;
    if how.jail && how.ids.as_ref() != Some(&Ids::of(&at)) {
        return Err(format!("{} is not the checkout it was when this run started; run it again", cwd.display()));
    }
    let mut how = how.clone();
    how.path = ssh::folders(m);
    if (how.jail || how.get.default) && !how.get.paths.is_empty() {
        let real = |p: PathBuf| p.canonicalize().unwrap_or(p);
        let conf = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(|v| real(v.into()));
        if place_files::off_limits(&at.top, Path::new(&at.prefix), &real(config::home()), conf.as_deref()) {
            if !how.get.default {
                return Err(format!("a jailed --get does not write in {}, which is in a dot directory or Claude's own", at.top.join(&at.prefix).display()));
            }
            eprintln!("pud: get of {} left out: it does not write in a dot directory", repofile::NAME);
            how.get = Get::default();
        }
    }
    let snap = snap::take(&at, guard)?;
    if snap.skipped > 0 {
        eprintln!("pud: warning: not sent: {} submodules or other repos inside this one", snap.skipped);
    }
    let key = key(&config::hostname(), &at.top) + kind(&how);
    let out = ssh::output(m, None, || there(m, &prepare_script(&key, &at.top, m.run_disk_gb.unwrap_or(DISK_GB))))
        .map_err(|e| format!("cannot run ssh: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "cannot make the checkout there"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let dir = text.lines().find_map(|l| l.strip_prefix("dir=")).ok_or("no checkout path came back")?;
    if text.lines().any(|l| l == "new=") {
        eprintln!("pud: first run of this checkout on {}: sending its history", m.name);
    }
    let expired = text.lines().filter(|l| l.starts_with("expired=")).count();
    if expired > 0 {
        eprintln!("pud: deleting {expired} of pud's copies on {}, unused for {EXPIRE_DAYS} days", m.name);
    }
    let sent = ssh::tries(m, || push(m, dir, &snap.store, &[], &refspecs(&snap), guard).output()).map_err(|e| format!("cannot run git: {e}"))?;
    if !sent.status.success() {
        let why = push_error(m, &sent.stderr);
        // As it is, so that a run that waits knows that this passes.
        return Err(if why.starts_with(ssh::FULL) { why } else { format!("sending the checkout failed: {why}") });
    }
    if how.get.default && !how.get.paths.is_empty() {
        eprintln!("pud: from {}: --get {}", repofile::NAME, how.get.paths.join(","));
    }
    let cap = if how.mem_mb == 0 { String::new() } else { format!(", at most {:.1} GB of memory", how.mem_mb as f64 / 1024.0) };
    eprintln!("pud: running on {} in {dir}{}{cap}", m.name, if how.jail { ", jailed" } else { "" });
    let mut script = run_script(dir, &snap, command, &how);
    if how.jail && matches!(how.net, jail::Net::None) && wants_crates(&at) {
        let end = script.rfind("exit $c\n").unwrap_or(script.len());
        script.insert_str(end, &crates_note(dir, &m.name));
    }
    let code = ssh::attended(m, there(m, &script), if how.jail { attend_apart } else { attend })?;
    // Not over a connection that is gone.
    let peak_mb = if [TAKEN, 255].contains(&code) {
        0
    } else {
        let read = ssh::output(m, None, || there(m, &format!("cd {}/.git && cat {1} 2>/dev/null; rm -f {1}", quote(dir), peak_name())));
        read.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0)
    };
    let get = &how.get;
    match code {
        TAKEN => return Ok(None),
        127 if m.is_local() => eprintln!("pud: if a program was not found, the jail has only /usr, /opt and the directories on your PATH"),
        127 if how.jail => eprintln!("pud: if a program was not found, the jail has only /usr, /opt and the directories on the PATH ssh commands get on {} (path in machines.toml adds folders under ~)", m.name),
        137 => eprintln!("{KILLED}"),
        127 => eprintln!("pud: if a program was not found, add its folder to path in machines.toml for {}", m.name),
        255 if !m.is_local() => match ssh::needs_login(m) {
            Some(why) => eprintln!("pud: {}: the connection ended during the run; {why}", m.name),
            None => eprintln!("pud: the connection to {} failed, or the command exited 255", m.name),
        },
        _ => {}
    }
    if code == 0 && get.default && !get.paths.is_empty() {
        match fetch_default(m, dir, &at, get, guard) {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => eprintln!("pud: copied back {}", paths.join(", ")),
            Err(e) => eprintln!("pud: warning: the get of {} failed: {e}", repofile::NAME),
        }
    } else if code == 0 && !get.paths.is_empty() {
        fetch(m, dir, &at, get, guard)?;
        let cleaned = if get.keep { "" } else { ", build files there deleted" };
        eprintln!("pud: copied back {}{cleaned}", get.paths.join(", "));
    }
    Ok(Some(Ran { code, peak_mb }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn a_copy_is_an_orphan_only_when_its_checkout_here_is_gone() {
        let dir = Scratch::new("orphan");
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        let is = |copy_of: &Path, path: &Path, machine: &str| {
            orphan(&(key("me", copy_of) + "-jail"), &format!("{machine}\t{}", path.display()), "me:1").is_some()
        };
        let gone = dir.join("gone");
        assert!(is(&gone, &gone, "me:1"));
        assert!(!is(&gone, &gone, "me:2") && !is(&gone, &gone, "other:1"), "another machine's");
        assert!(!is(&dir, &dir, "me:1"), "still there");
        assert!(!is(&dir.join("gone-10"), &gone, "me:1"), "a path that is not what the copy was named for");
        for unmounted in [dir.join("empty/x"), dir.join("no/x")] {
            assert!(!is(&unmounted, &unmounted, "me:1"), "{unmounted:?}");
        }
        assert!(orphan("x", "me:1", "me:1").is_none() && orphan("x", "", "me:1").is_none());
    }

    #[test]
    fn a_run_that_starts_while_its_copy_is_deleted_gets_a_new_one_or_keeps_it() {
        use std::time::{Duration, SystemTime};
        let dir = Scratch::new("race");
        let copy = dir.join("pud/run/k");
        let sh = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]).env("XDG_CACHE_HOME", &dir).stdout(Stdio::piped()).stderr(Stdio::piped());
            c
        };
        let text = |c: &mut Command| String::from_utf8(c.output().unwrap().stdout).unwrap();
        let prepare = prepare_script("k", Path::new("/w/k"), 0);
        let age = || {
            assert!(Command::new("find").arg(copy.join(".git/objects")).args(["-exec", "touch", "-d", "1 hour ago", "{}", "+"]).status().unwrap().success());
            let lock = std::fs::File::options().append(true).open(copy.join(".git/pud-lock")).unwrap();
            lock.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
            lock
        };
        assert!(text(&mut sh(&prepare)).starts_with("new=\n"));
        // A deletion has looked at the time and moves the copy only now.
        let lock = age();
        lock.lock().unwrap();
        let run = sh(&prepare).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        std::fs::rename(&copy, dir.join("pud/run/.expired-1-k")).unwrap();
        drop(lock);
        let out = run.wait_with_output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("new=\n"), "{out:?}");
        assert!(copy.join(".git/pud-ready").exists() && copy.join(".git/pud-lock").exists());
        // The run came first: its copy counts as in use before anything is sent.
        age();
        assert!(!text(&mut sh(&prepare)).contains("new="));
        let clean = || text(&mut sh(&clean_all_script(false)));
        assert_eq!(clean().lines().filter(|l| !l.starts_with("rest=")).collect::<Vec<_>>(), ["busy=k", "done="]);
        // It comes while a deletion is slow to look at the objects, and does not wait for it.
        age();
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let stub = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(bin.join(name), format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        stub("find", "PATH=${PATH#*:}\nfind \"$@\"\nc=$?\ncase $1 in */objects) sleep 2.5;; esac\nexit $c\n");
        let slow = sh(&clean_all_script(false)).env("PATH", &path).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(!text(&mut sh(&prepare)).contains("new="));
        assert_eq!(String::from_utf8(slow.wait_with_output().unwrap().stdout).unwrap(), "busy=k\ndone=\n");
        std::fs::remove_file(bin.join("find")).unwrap();
        // A long push that has just ended: the lock is old, its objects are not.
        age();
        std::fs::write(copy.join(".git/objects/pack/x"), "").unwrap();
        assert_eq!(clean(), "busy=k\ndone=\n");
        // What cannot be deleted is named: a lock that does not open, and what a deletion cut short left.
        std::fs::create_dir_all(dir.join("pud/run/odd/.git/pud-lock")).unwrap();
        std::fs::write(dir.join("pud/run/odd/.git/pud-ready"), "").unwrap();
        std::fs::create_dir_all(dir.join("pud/run/.expired-1-x")).unwrap();
        stub("rm", "exit 1\n");
        assert_eq!(text(sh(&clean_all_script(false)).env("PATH", &path)), "busy=k\nleft=odd\nleft=.expired-1-x\ndone=\n");
        // Nothing goes through a link.
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("f"), "").unwrap();
        let mut ro = std::fs::metadata(real.join("f")).unwrap().permissions();
        ro.set_readonly(true);
        std::fs::set_permissions(real.join("f"), ro).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("pud/run/.expired-1-link")).unwrap();
        clean();
        assert!(std::fs::metadata(real.join("f")).unwrap().permissions().readonly() && !dir.join("pud/run/.expired-1-x").exists());
        // A run whose copy went after all starts over.
        let run = run_script(&dir.join("none").to_string_lossy(), &snap("", None), &["true".into()], &How::default());
        assert_eq!(sh(&run).output().unwrap().status.code(), Some(TAKEN));
        age();
        let gone = text(&mut sh(&clean_all_script(false)));
        assert!(gone.contains("\ngone=k\n") && !copy.exists(), "{gone}");
    }

    /// Runs the script for real, with names that are words of it or shell code.
    #[test]
    fn a_directory_name_never_becomes_part_of_the_script() {
        let dir = Scratch::new("prepare");
        for name in ["FROM", "KEY", "TIDY", "DISK", "MINUTES", "$from", "a'b", "$(touch owned)"] {
            let top = PathBuf::from(format!("/w/$(touch owned)/`touch owned`/{name}"));
            let key = key("me", &top);
            let out = std::process::Command::new("sh").arg("-c").arg(prepare_script(&key, &top, 0)).current_dir(&dir).env("XDG_CACHE_HOME", &dir).output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{name}: {out:?}");
            let from = std::fs::read_to_string(dir.join("pud/run").join(&key).join(".git/pud-from")).unwrap();
            assert_eq!(from, format!("{}\t{}\n", here(), top.display()));
        }
        assert!(!dir.join("owned").exists());
        assert!(prepare_script("k", Path::new("/w/a\nb"), 0).contains(" from='' "), "no line for a path that needs two");
    }

    fn snap(prefix: &str, head: Option<&str>) -> Snapshot {
        Snapshot { store: "/c/x.git".into(), prefix: prefix.into(), commit: "c1".into(), head: head.map(String::from), skipped: 0 }
    }

    #[test]
    fn the_probe_lists_the_copies_with_build_files() {
        let dir = Scratch::new("built");
        for (copy, built) in [("a b-1", true), ("c-2-jail", true), ("d-3", false)] {
            let git = dir.join("pud/run").join(copy).join(".git");
            std::fs::create_dir_all(&git).unwrap();
            std::fs::write(git.join(if built { "pud-built" } else { "pud-ready" }), "").unwrap();
        }
        let run = |cache: &Path| {
            let out = Command::new("sh").args(["-c", BUILT_SCRIPT]).env("XDG_CACHE_HOME", cache).output().unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(run(&dir), "built=a b-1\nbuilt=c-2-jail\n");
        assert_eq!(run(&dir.join("none")), "");
    }

    #[test]
    fn a_checkout_keeps_its_own_directory_name() {
        let a = key("laptop", Path::new("/h/r/my.proj"));
        assert!(a.starts_with("my_proj-") && a.len() == "my_proj-".len() + 32, "{a}");
        assert_eq!(a, key("laptop", Path::new("/h/r/my.proj")));
        assert_ne!(a, key("desktop", Path::new("/h/r/my.proj")));
        assert_ne!(a, key("laptop", Path::new("/h/wt/my.proj")));
    }

    #[test]
    fn head_is_sent_when_there_is_one() {
        assert_eq!(refspecs(&snap("", None)), ["+c1:refs/pud/snapshot"]);
        assert_eq!(refspecs(&snap("", Some("h1"))), ["+c1:refs/pud/snapshot", "+h1:refs/pud/head"]);
    }

    #[test]
    fn words_stay_words_and_one_argument_is_a_shell_line() {
        let words = |c: &[&str]| words(&c.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(words(&["cargo", "test", "a b"]), "'cargo' 'test' 'a b'");
        assert_eq!(words(&["cargo test | tail"]), "sh -c 'cargo test | tail'");
    }

    #[test]
    fn get_paths_stay_below_the_current_directory() {
        assert_eq!(get_path("./target/release/pud").unwrap(), "target/release/pud");
        assert_eq!(get_path("dist/").unwrap(), "dist");
        for bad in ["", ".", "/etc/passwd", "../x", "a/../../x", "a/..", ".git", ".git/config", "sub/.git/config"] {
            assert!(get_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_refused_push_says_which_ref_and_why() {
        let e = b"To far:/x\n ! [remote rejected] main -> main (shallow update not allowed)\nerror: failed to push some refs to 'far:/x'\n";
        assert_eq!(push_words(e), "! [remote rejected] main -> main (shallow update not allowed)");
        assert_eq!(push_words(b"\nssh: no route\nfatal: x\n"), "ssh: no route");
        let e = b"remote: error: cannot lock ref 'x': File exists        \nTo far:/x\n ! [remote rejected] a -> b (failed)\n";
        assert_eq!(push_words(e), "! [remote rejected] a -> b (failed): remote: error: cannot lock ref 'x': File exists");
        assert_eq!(push_words(b"/h/.ssh/config line 1: Unsupported option \"x\"\nssh: no route\n"), "ssh: no route");
        assert_eq!(push_words(b""), "git push failed");
    }

    #[test]
    fn the_push_names_no_remote_and_leaves_the_destination_to_git() {
        let m = config::parse("[[machine]]\nname = \"srv\"\nssh = \"me@srv\"\npath = [\"~/bin\"]\n").unwrap().machines.remove(0);
        let c = push(&m, "/c/x", Path::new("/c/x.git"), &[], &refspecs(&snap("", None)), Guard::Jail);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&"me@srv:/c/x".to_string()) && args.contains(&"--no-verify".to_string()), "{args:?}");
        assert!(args.contains(&"--receive-pack=PATH=\"$HOME\"'/bin':$PATH:/usr/local/bin:/opt/homebrew/bin git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.alternateRefsCommand=true -c receive.autogc=false receive-pack".to_string()), "{args:?}");
        let ssh = c.get_envs().find(|(k, _)| *k == "GIT_SSH_COMMAND").unwrap().1.unwrap().to_string_lossy().into_owned();
        assert!(ssh.starts_with("ssh '-o' 'BatchMode=yes'") && !ssh.contains("me@srv") && !ssh.contains("'--'"), "{ssh}");
    }

    #[test]
    fn copies_over_the_disk_cap_go_least_recently_used_first() {
        use std::time::{Duration, SystemTime};
        let dir = Scratch::new("tidy");
        // The script locks it, as the folder of a test is.
        let base = dir.join("run");
        // 600 KB each.
        let copy = |name: &str, minutes: u64| {
            let git = base.join(name).join(".git");
            std::fs::create_dir_all(&git).unwrap();
            std::fs::write(git.join("pud-ready"), "").unwrap();
            std::fs::write(base.join(name).join("big"), vec![1; 600 << 10]).unwrap();
            let lock = std::fs::File::create(git.join("pud-lock")).unwrap();
            lock.set_modified(SystemTime::now() - Duration::from_secs(minutes * 60)).unwrap();
            lock
        };
        let busy = copy("busy", 400);
        busy.lock().unwrap();
        for (name, minutes) in [("oldest", 300), ("older", 200), ("old", 100), ("just-used", 5)] {
            copy(name, minutes);
        }
        std::fs::create_dir_all(base.join("not-puds")).unwrap();
        std::fs::create_dir_all(base.join(".expired-1-x/y")).unwrap();
        let tidy = |cap_kb: u32| {
            let status = Command::new("sh").args(["-c", TIDY, "sh"]).arg(&base).arg(cap_kb.to_string()).stderr(Stdio::null()).status().unwrap();
            assert!(status.success());
            let mut left: Vec<String> = std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            left.sort();
            left.join(" ")
        };
        // No cap still finishes a deletion cut short.
        assert_eq!(tidy(0), "busy just-used not-puds old older oldest");
        assert_eq!(tidy(4000), "busy just-used not-puds old older oldest");
        // 3 MB in five: one has to go, and the one longest unused is held.
        assert_eq!(tidy(2800), "busy just-used not-puds old older");
        // Another tidy-up at work: this one leaves it alone.
        let held = std::fs::File::open(&base).unwrap();
        held.lock().unwrap();
        assert_eq!(tidy(1), "busy just-used not-puds old older");
        drop(held);
        assert_eq!(tidy(1), "busy just-used not-puds");
        // The cap reaches the script in KiB.
        assert!(prepare_script("k", Path::new("/r/x"), 10).contains(" cap=10485760 "));
    }
}
