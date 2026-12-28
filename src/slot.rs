//! Heavy slots, and the queue for them: a `pud run` counts against a machine's heavy budget from
//! before its build shows.
//!
//! Each run holds a lock on a file of its own (named after its shell's pid, saying whose it is) in
//! `~/.cache/pud/slots` on the machine it runs on. The probe lists the held ones, and `heavy` counts
//! one whose processes hold no heavy job yet as a build. Slots are taken one at a time, and only while
//! fewer are held than the probe left room for, so two runs that both saw the last one free do not share it.
//!
//! A run that must wait, or that is about to send its checkout, holds a ticket (`Ticket`): a number in
//! `slots/queue`, which its pud touches every `RENEW` and which counts for a minute after that. A slot goes to a
//! run only when there is one for every earlier ticket too, so a checkout that takes long to send is not
//! overtaken for ever. Short calls and no open one: sshd allows ten at once on the connection all puds share.

use crate::config::Machine;
use crate::heavy;
use crate::send;
use crate::ssh;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How often a ticket is renewed; several times in the minute it lasts.
const RENEW: Duration = Duration::from_secs(15);

/// How long a run that waits goes on without an answer from a machine that did answer, such as when its login ended.
/// Its ticket holds nobody up meanwhile, but is kept (`take_script` deletes only older ones), so that it has its
/// place again when the machine is back.
pub const AWAY: Duration = Duration::from_secs(600);

/// What a run's script exits with when there is no slot for it. A command's own
/// 119 is reported as 1, so that it is never run twice.
pub const TAKEN: i32 = 119;

/// `PUD_SLOTS` moves the directory, for the tests: no released pud reads it, since files there are deleted.
const DIR: &str = if cfg!(debug_assertions) {
    "slots=\"${PUD_SLOTS:-${XDG_CACHE_HOME:-$HOME/.cache}/pud/slots}\"\n"
} else {
    "slots=\"${XDG_CACHE_HOME:-$HOME/.cache}/pud/slots\"\n"
};

/// Shell words for the tickets that count, `queue` being the directory they are in.
const LIVE: &str = r#"$(cd "$slots/queue" 2>/dev/null && find . -name '[0-9]*' -mmin -1 2>/dev/null)"#;

/// The probe's part, run before it reads anything else: `ticket=<n>` for each run in the queue, then
/// `slot=<pid> <who>` for each held slot. A run gives up its ticket after it has its slot, so in this order it is
/// never missed. With `PUD_PS` set (tests) real slots are not read, as real processes are not.
pub fn probe_script() -> String {
    format!(
        "{DIR}{}",
        r#"if command -v flock >/dev/null 2>&1 && { [ -z "$PUD_PS" ] || [ -n "$PUD_SLOTS" ]; }; then
  for f in LIVE; do echo "ticket=${f#./}"; done
  for f in "$slots"/[0-9]*; do
    [ -e "$f" ] && ! flock -n -s "$f" true || continue
    echo "slot=${f##*/} $(head -n 1 "$f" 2>/dev/null | cut -c1-200)"
    echo "age=${f##*/} $(ps -o etimes= -p "${f##*/}" 2>/dev/null)"
  done
fi
rd=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
[ -d "$rd" ] || rd=/tmp
cs=$(cd "${CARGO_SLOTS_DIR:-$rd/cargo-slots}" 2>/dev/null && pwd -P)
if [ -n "$cs" ] && [ -d /proc/self/fdinfo ] && find /dev/null -lname x 2>/dev/null && { [ -z "$PUD_PS" ] || [ -n "$CARGO_SLOTS_DIR" ]; }; then
  find /proc/[0-9]*/fd -lname "$cs/*" 2>/dev/null | while read -r l; do
    p=${l#/proc/}
    p=${p%%/*}
    grep -q '^lock:' "/proc/$p/fdinfo/${l##*/}" 2>/dev/null && s=$(readlink "$l") && echo "${s##*/} $p"
  done | sort -u | while read -r s p; do
    held() {
      a=$(ps -o etimes=,args= -p "$2" 2>/dev/null | cut -c1-300)
      [ -n "$a" ] && echo "cargoslot=$1 $2 $(tr -d ' \n' < "/proc/$2/comm" 2>/dev/null) $a"
    }
    held "$s" "$p"
    # The watcher of docs/cargo-slots.md holds it for its parent, the cargo.
    case "$(tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null)" in "tail "*" --pid="*)
      pp=$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' ')
      case "$(cat "/proc/$pp/comm" 2>/dev/null)" in cargo*) held "$s" "$pp";; esac;;
    esac
  done
  if command -v flock >/dev/null 2>&1; then
    for f in "$cs"/[0-9]*; do [ -e "$f" ] && ! flock -n -s "$f" true && echo "cargolock=${f##*/}"; done
  fi
fi
"#
        .replace("LIVE", LIVE)
    )
}

/// A held slot of the owner's cargo wrapper, which lets a few cargos build at once on a machine, whoever starts
/// them. The lock goes with an open file, so everything cargo starts holds it too, and something it leaves
/// running keeps the slot after cargo is gone. `/proc/locks` names only who took it, a `flock` that ended at
/// once; `/proc/<pid>/fdinfo` shows everybody who has it, and that is what the probe reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Cargo {
    pub slot: String,
    /// Those that hold it, longest running first; none when they cannot be seen from there (another user, a sandbox).
    pub pids: Vec<u32>,
    /// How long the first of them has been running, in seconds.
    pub age_s: u64,
    /// The first one's command.
    pub command: String,
    /// No cargo is among them any more, and the first is over `STUCK_S` old.
    pub stuck: bool,
    /// The session it runs under, or empty. The probe fills it in.
    pub by: String,
}

/// A slot without a cargo is called stuck only when its holder is older than this: status names the pids to
/// kill, and a process that is just starting or ending may not look like cargo for a moment.
const STUCK_S: u64 = 60;

/// The cargo slots in the probe's `cargoslot=<slot> <pid> <program> <seconds> <args>` and `cargolock=<slot>` lines
/// (their values). A slot that is locked but has no holder there was taken in between, or its holder cannot be seen.
pub fn cargo(holders: &[&str], locks: &[&str]) -> Vec<Cargo> {
    let mut all: Vec<(&str, u32, u64, &str, bool)> = holders
        .iter()
        .filter_map(|l| {
            let (slot, rest) = l.split_once(' ')?;
            let (pid, rest) = rest.trim_start().split_once(' ')?;
            let (comm, rest) = rest.split_once(' ')?;
            let (age, args) = rest.trim_start().split_once(' ')?;
            let cargo = comm == "cargo" || comm.starts_with("cargo-") || is_cargo(args);
            // `flock` is somebody trying the lock, a wrapper or another pud.
            (comm != "flock").then_some((slot, pid.parse().ok()?, age.parse().ok()?, args, cargo))
        })
        .collect();
    // Of a cargo and the shell or compiler with the same age, cargo names the slot.
    all.sort_by_key(|h| (h.0, std::cmp::Reverse(h.2), !h.4, h.1));
    let mut out: Vec<Cargo> = vec![];
    for slot in all.iter().map(|h| h.0).chain(locks.iter().copied()) {
        if out.iter().any(|c| c.slot == slot) {
            continue;
        }
        let mine: Vec<_> = all.iter().filter(|h| h.0 == slot).collect();
        let cargo = mine.iter().find(|h| h.4);
        let first = cargo.or(mine.first());
        out.push(Cargo {
            slot: slot.to_string(),
            pids: mine.iter().map(|h| h.1).collect(),
            age_s: first.map_or(0, |h| h.2),
            command: first.map_or(String::new(), |h| short_command(h.3)),
            stuck: cargo.is_none() && first.is_some_and(|h| h.2 > STUCK_S),
            by: String::new(),
        });
    }
    out
}

/// `cargo`, a subcommand that replaced it (`cargo-nextest`), or the wrapper's own shell.
fn is_cargo(args: &str) -> bool {
    let mut names = args.split_whitespace().map(|w| w.rsplit('/').next().unwrap_or(w));
    let cargo = |n: &str| n == "cargo" || n.starts_with("cargo-");
    match names.next() {
        Some("bash" | "sh") => names.next().is_some_and(cargo),
        first => first.is_some_and(cargo),
    }
}

/// The command without its program's directory, at most 60 characters.
fn short_command(args: &str) -> String {
    let (program, rest) = args.split_once(' ').unwrap_or((args, ""));
    let s = format!("{} {rest}", program.rsplit('/').next().unwrap_or(program));
    let s = s.trim();
    if s.chars().count() <= 60 { s.to_string() } else { s.chars().take(57).chain("...".chars()).collect() }
}

impl Cargo {
    /// "1 by tidy, 12m: cargo test", or how it is stuck and what frees it, on `machine`.
    pub fn line(&self, machine: &str) -> String {
        if self.pids.is_empty() {
            return format!("{} held, but by what could not be seen", self.slot);
        }
        if self.stuck && self.pids.len() == 1 && self.command.starts_with("tail ") && self.command.contains(" --pid=") {
            // The watcher outlives its cargo by half a second, or for as long as nobody collects the cargo.
            return format!("{} is being freed: its cargo ended; if it stays so, on {machine}: kill {}", self.slot, self.pids[0]);
        }
        if self.stuck {
            let pids: Vec<String> = self.pids.iter().map(u32::to_string).collect();
            return format!("{} STUCK: its cargo ended, but {} still holds it, {}; if it is not wanted, this frees the slot, on {machine}: kill {}", self.slot, self.command, heavy::age(self.age_s), pids.join(" "));
        }
        format!("{} by {}, {}: {}", self.slot, if self.by.is_empty() { "no known session" } else { &self.by }, heavy::age(self.age_s), self.command)
    }
}

/// Takes a slot for this shell in the name of `who` (what `pud status` shows, one line), held on fd 8 until it exits: children must be started with `8>&-`.
/// Exits `TAKEN` when `max` are held, or will be by the runs before `ticket` (all in the queue, without one).
/// Files of runs that ended are deleted here. The number in `seq` is for a pud from before the queue.
pub fn take_script(max: u32, ticket: Option<u64>, who: &str) -> String {
    let who = crate::read::quote(who);
    let before = ticket.map_or(String::new(), |t| format!("[ \"${{f#./}}\" -lt {t} ] || continue; "));
    let done = leave_script(ticket);
    format!(
        "{DIR}mkdir -p \"$slots\" && exec 7>>\"$slots/lock\" && flock 7 || {{ echo \"pud: cannot lock $slots\" >&2; exit 125; }}\n\
         n=0\n\
         for f in \"$slots\"/[0-9]*; do case ${{f##*/}} in *[!0-9]*) continue;; esac; [ ! -e \"$f\" ] || flock -n \"$f\" rm -f \"$f\" || n=$((n + 1)); done\n\
         for f in {LIVE}; do {before}n=$((n + 1)); done\n\
         find \"$slots/queue\" -name '[0-9]*' ! -name '*[!0-9]*' -mmin +{} -exec rm -f {{}} + 2>/dev/null\n\
         [ $n -lt {max} ] || exit {TAKEN}\n\
         exec 8>\"$slots/$$\" && flock 8 || exit 125\n\
         printf '%s\\n' {who} >&8\n\
         q=$(cat \"$slots/seq\" 2>/dev/null)\n\
         echo $((${{q:-0}} + 1)) >\"$slots/seq\"\n\
         {done}\
         exec 7>&-\n",
        AWAY.as_secs() / 60 + 5
    )
}

/// Leaves the queue: once a run has its slot, or while it waits for something else.
pub fn leave_script(ticket: Option<u64>) -> String {
    ticket.map_or(String::new(), |t| format!("{DIR}rm -f \"$slots/queue/{t}\"\n"))
}

/// Puts a new ticket at the end of the queue and prints its number.
fn join_script() -> String {
    format!(
        "{DIR}mkdir -p \"$slots/queue\" && exec 7>>\"$slots/lock\" && flock -w 10 7 || exit 1\n\
         n=$(($(cat \"$slots/ticket\" 2>/dev/null || echo 0) + 1))\n\
         echo $n >\"$slots/ticket\" && : >\"$slots/queue/$n\" && echo $n\n"
    )
}

/// Makes a ticket count for another minute, also one that lapsed; prints `gone` when it was given up.
fn renew_script(ticket: u64) -> String {
    format!("{DIR}if [ -e \"$slots/queue/{ticket}\" ]; then touch -c \"$slots/queue/{ticket}\"; else echo gone; fi\n")
}

/// Runs one of these on `m`; its output if it succeeded. Never asks for a login: these run in the background.
fn call(m: &Machine, script: &str) -> Option<String> {
    let out = ssh::output(m, None, || send::command(m, script)).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A place in a machine's queue, renewed by a thread, and given up when dropped.
pub struct Ticket {
    pub number: u64,
    machine: Machine,
    /// The run there has given it up.
    gone: Arc<AtomicBool>,
    /// Ends the thread when dropped.
    _stop: mpsc::Sender<()>,
}

impl Ticket {
    /// A place at the end of `m`'s queue. `None` when it cannot be had: the run then goes without.
    pub fn take(m: &Machine) -> Option<Ticket> {
        let number = call(m, &join_script())?.trim().parse().ok()?;
        let (stop, stopped) = mpsc::channel::<()>();
        let gone = Arc::new(AtomicBool::new(false));
        let (machine, flag) = (m.clone(), gone.clone());
        std::thread::spawn(move || {
            let mut answered = Instant::now();
            while stopped.recv_timeout(RENEW) == Err(RecvTimeoutError::Timeout) {
                let said = call(&machine, &renew_script(number));
                // Given up by the run there, as when it has its slot; or no connection for too long.
                if said.as_deref().is_some_and(|s| s.trim() == "gone") || said.is_none() && answered.elapsed() > AWAY {
                    flag.store(true, Relaxed);
                    return;
                }
                if said.is_some() {
                    answered = Instant::now();
                }
            }
        });
        Some(Ticket { number, machine: m.clone(), gone, _stop: stop })
    }

    /// Whether the place is still ours, for a ticket that is not in the list: one that lapsed while the machine could not be
    /// reached counts again.
    pub fn back(&self) -> bool {
        if !self.gone.load(Relaxed) && call(&self.machine, &renew_script(self.number)).is_some_and(|s| s.trim() == "gone") {
            self.gone.store(true, Relaxed);
        }
        !self.gone.load(Relaxed)
    }

    /// The run is over, and its script gave the ticket up: nothing is left to do there.
    pub fn used(self) {
        self.gone.store(true, Relaxed);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.gone.load(Relaxed) {
            call(&self.machine, &leave_script(Some(self.number)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn sh(slots: &Path, script: &str) -> (i32, String) {
        let out = Command::new("sh").args(["-c", script]).env("PUD_SLOTS", slots).env("CARGO_SLOTS_DIR", "/nonexistent").output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The folder of the slots comes from the environment, so it may be any.
    #[test]
    fn only_files_named_as_slots_are_deleted() {
        let dir = Scratch::new("slot-names");
        std::fs::create_dir_all(dir.join("queue")).unwrap();
        for f in ["2025-taxes.txt", "4000001", "queue/7-old", "queue/8"] {
            std::fs::write(dir.join(f), "").unwrap();
            let old = std::time::SystemTime::now() - Duration::from_secs(86400);
            std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(old).unwrap();
        }
        assert_eq!(sh(&dir, &take_script(1, None, "me")).0, 0);
        let left = |f: &str| dir.join(f).exists();
        assert!(left("2025-taxes.txt") && left("queue/7-old") && !left("4000001") && !left("queue/8"));
    }

    #[test]
    fn a_cargo_slot_is_stuck_when_only_what_cargo_started_holds_it() {
        let of = |h: &[&str], l: &[&str]| cargo(h, l).iter().map(|c| (c.pids.clone(), c.stuck, c.line("srv"))).collect::<Vec<_>>();
        assert_eq!(
            of(&["1 52 flow 700 /t/debug/deps/flow", "1 51 cargo 720 /a b/bin/cargo test --test flow", "1 53 sleep 720 sleep 60", "2 90 sleep  7300 sleep 9999", "2 91 git 7200 git gc"], &["1", "2"]),
            [
                (vec![51, 53, 52], false, "1 by no known session, 12m: a b/bin/cargo test --test flow".to_string()),
                (vec![90, 91], true, "2 STUCK: its cargo ended, but sleep 9999 still holds it, 2h (long); if it is not wanted, this frees the slot, on srv: kill 90 91".to_string()),
            ]
        );
        assert!(of(&["1 5 bash 3 /usr/bin/bash /home/x/cargo-slots/cargo test"], &[])[0].2.ends_with("3s: bash /home/x/cargo-slots/cargo test"));
        assert!(!of(&["1 5 cargo-nextest 300 /b/cargo-nextest nextest run"], &[])[0].1);
        assert!(!of(&["1 5 sleep 30 sleep 60"], &[])[0].1, "too young to say");
        assert!(of(&["1 5 flock 300 flock -n -s /s/1 true"], &[]).is_empty());
        assert_eq!(of(&["1 5 cargo 3 cargo test"], &["1", "2"])[1].2, "2 held, but by what could not be seen");
        // The watcher of docs/cargo-slots.md: its parent is the cargo.
        let (_, stuck, line) = &of(&["1 6 tail 300 tail -s 0.5 --pid=5 -f /dev/null", "1 5 cargo 300 cargo test"], &["1"])[0];
        assert!(!stuck && line.ends_with("5m: cargo test"), "{line}");
        assert_eq!(of(&["1 6 tail 300 tail -s 0.5 --pid=5 -f /dev/null"], &["1"])[0].2, "1 is being freed: its cargo ended; if it stays so, on srv: kill 6");
        assert!(of(&["junk"], &[]).is_empty());
    }

    /// The probe's part against a real lock, held by a process that inherited it, or by a cargo's watcher.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_probe_finds_who_really_holds_a_cargo_slot() {
        let dir = Scratch::new("cargo-slots");
        std::fs::write(dir.join("2"), "").unwrap();
        let mut held = Command::new("sh")
            .args(["-c", "exec 7>>\"$0/1\" && flock 7 && echo up && exec sleep 60"])
            .arg(&dir)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut up = [0; 3];
        std::io::Read::read_exact(held.stdout.as_mut().unwrap(), &mut up).unwrap();
        let out = Command::new("sh").args(["-c", &probe_script()]).env("PUD_PS", "/dev/null").env("CARGO_SLOTS_DIR", &dir).env_remove("PUD_SLOTS").output().unwrap();
        held.kill().unwrap();
        held.wait().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        let of = |k: &str| out.lines().filter_map(|l| l.strip_prefix(k)).collect::<Vec<_>>();
        let slots = cargo(&of("cargoslot="), &of("cargolock="));
        assert_eq!(slots.len(), 1, "{out}");
        assert!(slots[0].slot == "1" && slots[0].pids == [held.id()] && !slots[0].stuck && slots[0].command == "sleep 60", "{out}");
        assert_eq!(of("cargolock="), ["1"]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_probe_takes_a_watcher_for_its_cargo() {
        let dir = Scratch::new("cargo-watch");
        let cargo_sh = dir.join("cargo");
        // As docs/cargo-slots.md has it.
        std::fs::write(&cargo_sh, "#!/bin/bash\nexec {fd}>>\"$1/1\"; flock \"$fd\"\n(trap '' TERM HUP; exec tail -s 0.5 --pid=$$ -f /dev/null) </dev/null >/dev/null 2>&1 &\nexec {fd}>&-\necho up\nfor i in 1 2 3 4 5 6 7 8 9; do sleep 1; done\n").unwrap();
        std::fs::set_permissions(&cargo_sh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // Another test's fork can hold the script open for writing for a moment: exec then fails with "Text file
        // busy". `bash <script>` would not do: the probe needs the process to be named `cargo`.
        let spawn = || Command::new(&cargo_sh).arg(&dir).stdout(Stdio::piped()).spawn();
        let mut held = (0..200)
            .find_map(|_| match spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(10));
                    None
                }
                other => Some(other),
            })
            .expect("the script stayed busy for 2 s")
            .unwrap();
        std::io::Read::read_exact(held.stdout.as_mut().unwrap(), &mut [0; 3]).unwrap();
        // The watcher is still a shell for a moment.
        std::thread::sleep(Duration::from_millis(500));
        let out = Command::new("sh").args(["-c", &probe_script()]).env("PUD_PS", "/dev/null").env("CARGO_SLOTS_DIR", &dir).env_remove("PUD_SLOTS").output().unwrap();
        held.kill().unwrap();
        held.wait().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        let slots = cargo(&out.lines().filter_map(|l| l.strip_prefix("cargoslot=")).collect::<Vec<_>>(), &[]);
        assert!(slots.len() == 1 && slots[0].pids.contains(&held.id()) && slots[0].command.contains("cargo"), "{out}");
    }

    #[test]
    fn slots_go_in_the_order_of_the_queue() {
        let base = Scratch::new("a slot");
        // Not there yet, so that the scripts make it.
        let dir = base.join("x");
        let take = |max, ticket| sh(&dir, &format!("{}ls \"$slots/queue\" 2>/dev/null; exit 0", take_script(max, ticket, "laptop/x"))).0;
        assert_eq!((take(1, None), take(0, None)), (0, TAKEN));
        assert_eq!((sh(&dir, &join_script()), sh(&dir, &join_script())), ((0, "1".into()), (0, "2".into())));
        assert_eq!(sh(&dir, &probe_script()).1.lines().count(), 2);
        // One slot: not for a run with no ticket, nor the second. Two: for the second, but not for a third run.
        assert_eq!((take(1, None), take(1, Some(2)), take(2, None)), (TAKEN, TAKEN, TAKEN));
        assert_eq!(take(2, Some(2)), 0);
        assert_eq!(sh(&dir, &probe_script()).1, "ticket=1", "the second gave its ticket up");
        assert_eq!((sh(&dir, &renew_script(1)), sh(&dir, &renew_script(2))), ((0, "".into()), (0, "gone".into())));
        // The first one's pud died: it holds nobody up after a minute.
        let old = std::time::SystemTime::now() - Duration::from_secs(70);
        std::fs::File::open(dir.join("queue/1")).unwrap().set_modified(old).unwrap();
        assert_eq!(sh(&dir, &probe_script()).1, "");
        assert_eq!(take(1, None), 0);
        // It was only out of reach: its place is still there, unless that took too long.
        assert_eq!((sh(&dir, &renew_script(1)).1, sh(&dir, &probe_script()).1), ("".into(), "ticket=1".into()));
        let old = std::time::SystemTime::now() - AWAY - Duration::from_secs(400);
        std::fs::File::open(dir.join("queue/1")).unwrap().set_modified(old).unwrap();
        assert_eq!((take(1, None), sh(&dir, &renew_script(1)).1), (0, "gone".into()));
    }
}
