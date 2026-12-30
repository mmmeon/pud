//! Every ssh call goes through here: one shared connection per machine, and failures that name the fix.

use crate::config::Machine;
use crate::read::quote;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an idle master stays up after its last rider leaves.
pub const PERSIST_SECS: u32 = 60;

/// First word of every remote command: the machine's `path` setting, then its own PATH, then Homebrew's
/// directories, which macOS leaves out of a non-login shell's.
pub fn path(m: &Machine) -> String {
    let own: String = folders(m).iter().map(|f| format!("{f}:")).collect();
    format!("PATH={own}$PATH:/usr/local/bin:/opt/homebrew/bin")
}

/// The machine's `path` setting, each folder quoted for a shell there.
pub(crate) fn folders(m: &Machine) -> Vec<String> {
    m.path
        .iter()
        .map(|p| match p.strip_prefix("~/") {
            Some(rest) => format!("\"$HOME\"{}", quote(&format!("/{rest}"))),
            None => quote(p),
        })
        .collect()
}

/// What a message about a tool that was not found on `m` ends with: it may only be outside the PATH.
pub fn path_hint(m: &Machine) -> &'static str {
    if m.is_local() { "" } else { ", or outside the PATH that pud's commands get there (path in machines.toml adds folders)" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Non-interactive calls (probe, read, send, start): batch mode, and the first one
    /// starts the shared master that the rest ride, but on a machine with `login = "manual"`.
    Batch,
    /// Interactive `pud attach`: rides an existing master but never starts one, because a master
    /// owned by a short-lived attach would take its riders down with it when it exits.
    Attach,
}

/// The directory for the control sockets, created 0700: `$XDG_RUNTIME_DIR/pud`, else
/// `/tmp/pud-<uid>` (only if it is ours and private). `None` means run without multiplexing.
pub fn control_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x).join("pud"),
        None => PathBuf::from(format!("/tmp/pud-{}", my_uid()?)),
    };
    private_dir(&dir).then_some(dir)
}

/// This user's id: the owner of our own `/proc` entry, or of the home directory where there is no
/// `/proc` (macOS).
pub(crate) fn my_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").or_else(|_| std::fs::metadata(crate::config::home())).ok().map(|m| m.uid())
}

/// Makes `dir` if missing (mode 0700) and checks it is a real directory of ours that nobody else can enter.
pub(crate) fn private_dir(dir: &Path) -> bool {
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    let (Ok(m), Some(me)) = (std::fs::symlink_metadata(dir), my_uid()) else { return false };
    m.is_dir() && m.uid() == me && m.mode() & 0o077 == 0
}

/// The ssh arguments up to and including `--` and `dest` (`-t` for an attach). Pure: `dir` is the control directory.
/// Not for a machine with `login = "manual"`: these can open a connection.
fn args(dest: &str, mode: Mode, dir: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    let mut o = |s: String| {
        a.push("-o".into());
        a.push(s);
    };
    if mode == Mode::Batch {
        o("BatchMode=yes".into());
    }
    o("ConnectTimeout=5".into());
    if mode == Mode::Batch {
        // Else a call hangs for as long as TCP tries when the network goes away without a word.
        o("ServerAliveInterval=15".into());
        o("ServerAliveCountMax=3".into());
    }
    if let Some(d) = dir {
        o(format!("ControlMaster={}", if mode == Mode::Batch { "auto" } else { "no" }));
        o(control_path(d));
        if mode == Mode::Batch {
            o(format!("ControlPersist={PERSIST_SECS}"));
        }
    }
    if mode == Mode::Attach {
        // A terminal for tmux; ssh stops reading options at `--`, so it must come before it.
        a.push("-t".into());
    }
    a.extend(["--".to_string(), dest.to_string()]);
    a
}

/// The options of every call to `m` but a login's, up to and including `--` and `dest`. With `login = "manual"` it rides
/// the shared connection or fails.
pub fn options(m: &Machine, dest: &str, mode: Mode) -> Vec<String> {
    if m.manual_login { ride_args(dest, mode, socket(dest).as_deref()) } else { args(dest, mode, control_dir().as_deref()) }
}

/// `ssh` to `dest`, where `m` is, with its `path`; the caller adds the remote command, which must be a simple one.
pub fn command(m: &Machine, dest: &str, mode: Mode) -> Command {
    let mut c = Command::new("ssh");
    c.args(options(m, dest, mode)).arg(path(m));
    c
}

/// Whether a shared connection to `dest` is up. Asks the local master only; opens nothing.
pub fn is_up(dest: &str) -> bool {
    let up = Command::new("ssh").args(check_args(dest, socket(dest).as_deref())).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !up {
        // The next login may make another, if the ssh config changed.
        sockets().remove(dest);
    }
    up
}

/// `-O check` as a ride: with a `ControlMaster yes` in the owner's config, or a master that ends or hangs as it is asked,
/// ssh goes on to connect.
fn check_args(dest: &str, path: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = vec!["-O".into(), "check".into()];
    a.extend(shared(path));
    a.extend(["--".to_string(), dest.to_string()]);
    a
}

/// The options that keep ssh on the connection behind the socket `path`. A ride that fails still loads the keys, for
/// which a token asks its PIN but in `BatchMode`, and each would ask for the forwards of the owner's config again.
fn shared(path: Option<&str>) -> Vec<String> {
    let path = format!("ControlPath={}", path.map_or("none".into(), |p| p.replace('%', "%%")));
    ["ControlMaster=no", "ProxyCommand=false", &path, "ConnectTimeout=5", "BatchMode=yes", "ClearAllForwardings=yes"].iter().flat_map(|o| ["-o".to_string(), o.to_string()]).collect()
}

/// The control sockets that `ssh -G` named, by destination, so that a process asks once for each.
static SOCKETS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

fn sockets() -> std::sync::MutexGuard<'static, BTreeMap<String, String>> {
    SOCKETS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The path of the socket a login to `dest` makes. `%C` cannot stand for it in a ride: it hashes the `ProxyJump` too,
/// which ssh ignores once there is a `ProxyCommand`. `None` when it cannot be read.
fn socket(dest: &str) -> Option<String> {
    if let Some(path) = sockets().get(dest) {
        return Some(path.clone());
    }
    let out = Command::new("ssh").args(["-G", "-T", "-o", &control_path(&control_dir()?), "--", dest]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let path = String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix("controlpath ").map(String::from))?;
    sockets().insert(dest.to_string(), path.clone());
    Some(path)
}

/// The options that can only use the connection that is up. With any other ssh opens one of its own when that one just
/// ended or has no session left (sshd allows ten), and the key asks for a touch: `BatchMode` does not prevent that.
/// Without a `path` the call fails.
fn ride_args(dest: &str, mode: Mode, path: Option<&str>) -> Vec<String> {
    let mut a = shared(path);
    // The level at which ssh says why a call failed, whatever the owner's config has.
    a.extend(["-o".into(), "LogLevel=INFO".into()]);
    if mode == Mode::Attach {
        a.push("-t".into());
    }
    a.extend(["--".to_string(), dest.to_string()]);
    a
}

/// What a message starts with when the shared connection is up and cannot take one more session. It passes.
pub const FULL: &str = "connection full";

fn full(m: &Machine) -> String {
    format!("{FULL}: every session of the one to {} is in use; try again when a run or attach there ends, or raise MaxSessions in its sshd_config", m.name)
}

/// ssh's words for a session that the other side did not open.
pub const REFUSED: &str = "Session open refused by peer";

/// What ssh says when it goes on to a connection of its own, which `ProxyCommand=false` ends.
const LEFT: &str = "UNKNOWN port 65535";

/// Whether ssh says that the session was never opened, so that no command ran. It says so before anything but its config
/// lines; further down it can be the words of a command there.
fn refused(stderr: &str) -> bool {
    past_config(stderr).lines().next().is_some_and(refusal)
}

fn refusal(line: &str) -> bool {
    line.starts_with("mux_client_request_session: ") && line.contains(REFUSED)
}

/// Whether the session was not even asked for, as the master went away meanwhile.
fn not_asked(line: &str) -> bool {
    ["write packet", "send fds failed"].iter().any(|w| line.strip_prefix("mux_client_request_session: ").is_some_and(|l| l.starts_with(w)))
}

/// `stderr` from the first line that is not ssh's `<file> line <n>: Unsupported option ...`, which it prints at any
/// `LogLevel`, before all else.
pub fn past_config(stderr: &str) -> &str {
    let config = |l: &str| {
        let what = l.split_once(" line ").and_then(|(_, rest)| rest.split_once(": ")).filter(|(n, _)| n.parse::<u32>().is_ok());
        l.trim().is_empty() || what.is_some_and(|(_, w)| w.to_ascii_lowercase().starts_with("unsupported option \""))
    };
    let n: usize = stderr.split_inclusive('\n').take_while(|l| config(l)).map(str::len).sum();
    &stderr[n..]
}

/// Shell that prints which it is when the attach to `m` that logged to the file `$l` failed.
pub fn why_sh(m: &Machine, dest: &str) -> String {
    let check: Vec<String> = check_args(dest, socket(dest).as_deref()).iter().map(|a| quote(a)).collect();
    let say = |s: String| quote(&format!("pud: {}: {s}", m.name));
    format!(
        "if grep -q '{REFUSED}' \"$l\"; then echo {}; elif ssh {} >/dev/null 2>&1; then echo {}; else echo {}; fi",
        say(full(m)),
        check.join(" "),
        say("the attach ended".into()),
        say(login_first(m))
    )
}

/// Whether calls to `m` ride the connection of a login or fail.
pub fn rides(m: &Machine) -> bool {
    m.manual_login && m.ssh.is_some()
}

/// The pauses while a connection is full: most calls end within a second. `PUD_FULL_WAIT_MS` is for the tests.
struct Pauses {
    /// How long, from the first one on: the call before it may have taken its time.
    most: Duration,
    until: Option<Instant>,
    next: Duration,
}

impl Pauses {
    fn new() -> Self {
        let ms = std::env::var("PUD_FULL_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(5000);
        Pauses { most: Duration::from_millis(ms), until: None, next: Duration::from_millis(200) }
    }

    /// Sleeps, or says that it was long enough.
    fn nap(&mut self) -> bool {
        let left = self.until.get_or_insert_with(|| Instant::now() + self.most).saturating_duration_since(Instant::now());
        std::thread::sleep(self.next.min(left));
        self.next = (self.next * 2).min(Duration::from_secs(1));
        !left.is_zero()
    }
}

/// What `go` gives, which calls `m` once: again for a few seconds while the shared connection is full, and only when the
/// command cannot have run.
pub fn tries(m: &Machine, mut go: impl FnMut() -> io::Result<Output>) -> io::Result<Output> {
    let mut pauses = Pauses::new();
    loop {
        let out = go()?;
        let again = rides(m) && !out.status.success() && out.stdout.is_empty() && refused(&String::from_utf8_lossy(&out.stderr));
        if !again || !pauses.nap() {
            return Ok(out);
        }
    }
}

/// Writes `text` to `child` while its output is read: a shell runs a script as it reads it, and once its output fills a pipe
/// that nobody reads, it reads no more, so both would wait for ever (#122). Pipes are small when this user has many. Gives
/// how the writing went, and the output; an error when there can be no thread for it, and then `child` is gone.
fn feed(mut child: Child, pipe: ChildStdin, text: &[u8], thread: std::thread::Builder) -> io::Result<(io::Result<()>, Output)> {
    // Out here, so that it is still open when there is no thread: the child must not take the end of it for the whole input.
    let mut pipe = Some(pipe);
    std::thread::scope(|t| {
        // Dropped after writing, so the command sees the end of it.
        match thread.spawn_scoped(t, || pipe.take().map_or(Ok(()), |mut pipe| pipe.write_all(text))) {
            Ok(sent) => {
                let out = child.wait_with_output();
                Ok((sent.join().expect("writing does not panic"), out?))
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    })
}

/// `tries` with the command that `make` builds, and `input` on its stdin.
pub fn output(m: &Machine, input: Option<&[u8]>, make: impl Fn() -> Command) -> io::Result<Output> {
    tries(m, || {
        let mut child = make().stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let Some((pipe, text)) = child.stdin.take().zip(input) else { return child.wait_with_output() };
        let (sent, out) = feed(child, pipe, text, std::thread::Builder::new())?;
        // An ssh that cannot connect may end before it reads this; its own error says why.
        if out.status.success() { sent.map(|()| out) } else { Ok(out) }
    })
}

/// pud's own line in the log of `attended`.
const LOG_HEAD: &str = "pud: from ssh\n";

/// `go` with the ssh call `c` to `m`, whose output is not read here: it gives the exit code. What ssh itself says goes to
/// a file, as only that tells whether the session was opened; if not, tries again as `tries` does, then says why.
pub fn attended(m: &Machine, c: Command, mut go: impl FnMut(Command) -> Result<i32, String>) -> Result<i32, String> {
    let Some(dir) = control_dir().filter(|_| rides(m)) else { return go(c) };
    // Ctrl-C leaves one. A longer run than that keeps its own open.
    let old = |f: &std::fs::DirEntry| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 86400));
    for f in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("log-") && old(f)) {
        let _ = std::fs::remove_file(f.path());
    }
    let log = dir.join(format!("log-{}", std::process::id()));
    let mut pauses = Pauses::new();
    loop {
        let _ = std::fs::remove_file(&log);
        // Before ssh, which appends: without a log a call that never started would look like one that did.
        std::fs::write(&log, LOG_HEAD).map_err(|e| format!("cannot write {}: {e}", log.display()))?;
        let mut logged = Command::new(c.get_program());
        logged.arg("-E").arg(&log).args(c.get_args());
        let code = go(logged);
        let said = std::fs::read(&log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let said = said.strip_prefix(LOG_HEAD).unwrap_or(&said);
        let _ = std::fs::remove_file(&log);
        // Only ssh writes there, so the line counts wherever it is.
        if code != Ok(255) || !said.lines().any(refusal) {
            if code == Ok(255) && (said.contains(LEFT) || said.lines().any(not_asked)) {
                return Err(classify(m, Some(255), said, "ssh failed"));
            }
            // The command ran, or may have.
            eprint!("{said}");
            return code;
        }
        if !pauses.nap() {
            return Err(full(m));
        }
    }
}

/// The refusal for a machine whose key needs a touch and that has no connection up. Asked before the
/// first call to a machine, so that pud never asks for a touch by itself.
pub fn needs_login(m: &Machine) -> Option<String> {
    let dest = m.ssh.as_deref().filter(|_| m.manual_login)?;
    if is_up(dest) {
        return None;
    }
    Some(if crate::sweep::sandboxed() { unreached("no shared connection") } else { login_first(m) })
}

fn login_first(m: &Machine) -> String {
    format!("needs a login: run pud login {}", m.name)
}

/// What a refusal that comes from a sandbox starts with, whatever ssh said: in there ssh finds neither the
/// owner's connection nor a key, so a login would not help, and whether the machine is up cannot be told.
pub const SANDBOX: &str = "not reachable from inside this sandbox";

/// `why` is what ssh said, for a container that has keys of its own.
fn unreached(why: &str) -> String {
    format!("{SANDBOX} ({why}); a login does not help: pud run-jailed works as a Bash call of its own, anything else the owner runs with !")
}

/// Opens a shared connection to `dest` that stays up in the background with no idle limit, on the
/// owner's terminal so ssh can ask for a PIN or a touch. Keepalives end it within a minute of the
/// network going away, so nothing rides a dead one for long. False when another login opened it meanwhile.
///
/// One at a time: ssh makes the socket only after the touch, and a second one that finds it there then stays up
/// without a socket, where nothing can ride or end it.
pub fn login(dest: &str) -> Result<bool, String> {
    let dir = control_dir().ok_or("no private directory for the ssh control socket; set XDG_RUNTIME_DIR")?;
    let path = dir.join(format!("login-{}", crate::trend::file_name(dest)));
    let lock = std::fs::File::options().append(true).create(true).open(&path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock() {
        eprintln!("pud: another login to {dest} is waiting for its key; this one waits for it");
        lock.lock().map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    }
    // Also when it was free: the other one may have ended since the caller looked.
    if is_up(dest) {
        return Ok(false);
    }
    let ok = Command::new("ssh").args(login_args(dest, &dir)).status().map_err(|e| format!("cannot run ssh: {e}"))?.success();
    if ok && is_up(dest) { Ok(true) } else { Err(format!("login to {dest} failed")) }
}

fn control_path(dir: &Path) -> String {
    format!("ControlPath={}/ssh-%C", dir.display())
}

fn login_args(dest: &str, dir: &Path) -> Vec<String> {
    let path = control_path(dir);
    // `auto` and not `yes`: only then does ssh delete a dead master's socket, which would otherwise
    // fail the login with "ControlSocket already exists". `login` is not called while one is up.
    let options = ["ControlMaster=auto", &path, "ControlPersist=yes", "ConnectTimeout=5", "ServerAliveInterval=15", "ServerAliveCountMax=3"];
    let mut a: Vec<String> = vec!["-f".into(), "-N".into()];
    a.extend(options.iter().flat_map(|o| ["-o".to_string(), o.to_string()]));
    a.extend(["--".to_string(), dest.to_string()]);
    a
}

/// One line for a failed call on `m`: the fix when the stderr is a known failure, else its last line.
pub fn classify(m: &Machine, code: Option<i32>, stderr: &str, default: &str) -> String {
    classify_in(m, code, stderr, default, crate::sweep::sandboxed(), || needs_login(m))
}

/// Why the git command that wrote `stderr` did not reach `m`, if it did not.
pub fn git_failure(m: &Machine, stderr: &[u8]) -> Option<String> {
    if !rides(m) {
        return None;
    }
    if refused(&String::from_utf8_lossy(stderr)) { Some(full(m)) } else { needs_login(m) }
}

fn classify_in(m: &Machine, code: Option<i32>, stderr: &str, default: &str, sandboxed: bool, gone: impl Fn() -> Option<String>) -> String {
    let has = |s: &str| stderr.contains(s);
    if rides(m) && code == Some(255) {
        if refused(stderr) {
            return full(m);
        }
        // What ssh says then is about the connection of its own that it was not let open.
        if let Some(why) = gone() {
            return why;
        }
        if has(LEFT) {
            return "the shared connection did not take the call; try again".to_string();
        }
    }
    if let Some(dest) = &m.ssh
        && code == Some(255)
        && !rides(m)
    {
        // In there ssh may fail before it connects, over the owner of its own config files.
        if sandboxed {
            return unreached(stderr.lines().rev().find(|l| !l.trim().is_empty()).map_or("ssh failed", str::trim));
        }
        if has("Permission denied") || has("Host key verification failed") {
            return format!("needs a login: run ssh {dest} once");
        }
        if has("Could not resolve hostname")
            || has("Connection refused")
            || has("Connection timed out")
            || has("Operation timed out")
            || has("No route to host")
            || has("Network is unreachable")
            || has("Connection closed by")
        {
            return "unreachable".to_string();
        }
    }
    for tool in ["tmux", "claude"] {
        if stderr.lines().any(|l| l.contains(&format!("{tool}: ")) && l.contains("not found")) {
            return missing(m, tool);
        }
    }
    stderr.lines().rev().find(|l| !l.trim().is_empty()).map_or(default.to_string(), |l| l.trim().to_string())
}

/// `tool`, `tmux` or `claude`, was not found on `m`.
pub fn missing(m: &Machine, tool: &str) -> String {
    let what = if tool == "tmux" { "tmux missing" } else { "claude not installed" };
    format!("{what} on {}{}", m.name, path_hint(m))
}

/// `classify` for a finished process.
pub fn failure(m: &Machine, out: &Output, default: &str) -> String {
    classify(m, out.status.code(), &String::from_utf8_lossy(&out.stderr), default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn m(ssh: Option<&str>) -> Machine {
        Machine { name: "srv".into(), ssh: ssh.map(String::from), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }
    }

    #[test]
    fn batch_argv_shares_one_master() {
        let a = args("me@srv", Mode::Batch, Some(Path::new("/run/user/1000/pud")));
        assert_eq!(
            a,
            [
                "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-o", "ControlMaster=auto", "-o",
                "ControlPath=/run/user/1000/pud/ssh-%C", "-o", "ControlPersist=60", "--", "me@srv"
            ]
        );
    }

    /// The word as a login shell there reads it, with names that a shell would take apart.
    #[test]
    fn the_path_setting_comes_first_and_stays_one_word() {
        assert_eq!(path(&m(Some("me@srv"))), "PATH=$PATH:/usr/local/bin:/opt/homebrew/bin");
        let r = Machine { path: vec!["~/.local/bin".into(), "/opt/it's $(id) x".into()], ..m(Some("me@srv")) };
        let out = Command::new("/bin/sh").args(["-c", &format!("{} printenv PATH", path(&r))]).env("HOME", "/h o").env("PATH", "/usr/bin:/bin").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/h o/.local/bin:/opt/it's $(id) x:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin\n");
        let c = command(&r, "me@srv", Mode::Batch);
        assert_eq!(c.get_args().last().unwrap().to_string_lossy(), path(&r));
    }

    #[test]
    fn attach_rides_a_master_but_never_starts_one() {
        let a = args("me@srv", Mode::Attach, Some(Path::new("/run/user/1000/pud"))).join(" ");
        assert!(a.contains("ControlMaster=no") && a.contains("ControlPath=/run/user/1000/pud/ssh-%C"), "{a}");
        assert!(!a.contains("auto") && !a.contains("ControlPersist") && !a.contains("BatchMode"), "{a}");
        assert!(a.ends_with("-t -- me@srv"), "{a}");
    }

    #[test]
    fn a_login_is_a_master_that_replaces_a_dead_one_and_stays() {
        let a = login_args("me@srv", Path::new("/run/user/1000/pud")).join(" ");
        assert!(a.contains("ControlMaster=auto") && a.contains("ControlPersist=yes") && a.ends_with("-- me@srv"), "{a}");
    }

    /// The real ssh, which needs no network for this: it looks at the socket before the host.
    #[test]
    fn ssh_deletes_a_dead_control_socket_at_login() {
        use std::os::unix::net::UnixListener;
        let base = Scratch::new("dead");
        let dir = base.join("ssh");
        assert!(private_dir(&dir));
        let sock = dir.join("ssh-x");
        // Where a sandbox allows no such sockets, or has no ssh, there is nothing to try.
        if UnixListener::bind(&sock).is_ok() && Command::new("ssh").arg("-V").output().is_ok() {
            assert!(sock.exists(), "a closed listener leaves its socket");
            let args: Vec<String> = login_args("pud.invalid", &dir).into_iter().map(|a| a.replace("ssh-%C", "ssh-x")).collect();
            let out = Command::new("ssh").args(["-F", "none"]).args(args).stdin(Stdio::null()).output().unwrap();
            assert!(!out.status.success());
            assert!(!sock.exists(), "{}", String::from_utf8_lossy(&out.stderr));
        } else {
            eprintln!("skipped: no unix socket or no ssh here");
        }
    }

    /// The real ssh: without a connection up it fails at once, and never looks for the host.
    #[test]
    fn a_ride_opens_no_connection_of_its_own() {
        if Command::new("ssh").arg("-V").output().is_err() {
            return;
        }
        let out = Command::new("ssh").args(["-F", "none"]).args(ride_args("pud.invalid", Mode::Batch, Some("/nonexistent/s-100%"))).arg("true").stdin(Stdio::null()).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(255), "{err}");
        assert!(!err.contains("resolve") && !err.contains("percent"), "{err}");
        // Some sandboxes allow no such sockets, and ssh ends there.
        assert!(err.contains(LEFT) || err.contains("socket()"), "{err}");
    }

    fn manual() -> Machine {
        Machine { manual_login: true, ..m(Some("pud.invalid")) }
    }

    #[test]
    fn no_call_to_a_manual_machine_can_open_a_connection() {
        for mode in [Mode::Batch, Mode::Attach] {
            for a in [options(&manual(), "pud.invalid", mode), check_args("pud.invalid", None), ride_args("pud.invalid", mode, Some("/run/s-1%")), ride_args("pud.invalid", mode, None)] {
                let a = a.join(" ");
                assert!(a.contains("ControlMaster=no") && a.contains("ProxyCommand=false") && a.contains("ControlPath=") && !a.contains("auto"), "{a}");
                // No PIN is asked for, and the forwards of the owner's config are the login's.
                assert!(a.contains("BatchMode=yes") && a.contains("ClearAllForwardings=yes"), "{a}");
                assert!(a.ends_with(if mode == Mode::Attach && !a.starts_with("-O") { "-t -- pud.invalid" } else { "-- pud.invalid" }), "{a}");
            }
        }
        assert_eq!(options(&m(Some("me@srv")), "me@srv", Mode::Batch), args("me@srv", Mode::Batch, control_dir().as_deref()));
    }

    const FULL_SAID: &str = "mux_client_request_session: session request failed: Session open refused by peer\nConnection closed by UNKNOWN port 65535\n";

    #[test]
    fn without_a_thread_the_command_is_ended_and_not_given_an_empty_input() {
        let dir = Scratch::new("no-thread");
        let mut child = Command::new("sh").args(["-c", "cat; : > saw-the-end"]).current_dir(&*dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (pid, pipe) = (child.id(), child.stdin.take().unwrap());
        // No system has room for such a stack.
        assert!(feed(child, pipe, b"text", std::thread::Builder::new().stack_size(1 << 60)).is_err());
        assert!(!dir.join("saw-the-end").exists());
        assert!(!Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success(), "it still runs");
    }

    #[test]
    fn a_command_that_answers_before_it_has_read_all_does_not_hang() {
        // More than a pipe holds, both ways. A probe is far less, but a pipe can be as small as 4 KB.
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let make = || {
                let mut c = Command::new("sh");
                c.args(["-c", "head -c 300000 /dev/zero; wc -c"]);
                c
            };
            let _ = tell.send(output(&m(None), Some(&[b'x'; 300_000]), make).map(|o| (o.status.success(), o.stdout.len(), o.stdout.ends_with(b"300000\n"))));
        });
        let got = told.recv_timeout(std::time::Duration::from_secs(20)).expect("it hangs").unwrap();
        assert!(got.0 && got.1 > 300_000 && got.2, "{got:?}");
    }

    #[test]
    fn a_full_or_lost_connection_is_not_an_unreachable_machine() {
        let said = |e: &str, code, login: bool| classify_in(&manual(), Some(code), e, "x", false, || login.then(|| "needs a login".into()));
        assert!(said(FULL_SAID, 255, false).starts_with(FULL));
        assert_eq!(said("Connection closed by UNKNOWN port 65535\n", 255, true), "needs a login");
        assert_eq!(said("Control socket connect(/x): Connection refused\n", 255, true), "needs a login");
        assert!(said("Connection closed by UNKNOWN port 65535\n", 255, false).contains("try again"));
        assert_eq!(said("boom", 1, true), "boom", "the machine answered");
        // Of another machine, or said by a command there.
        assert_eq!(classify_in(&m(Some("me@srv")), Some(255), FULL_SAID, "x", false, || None), "unreachable");
        assert!(!refused(&format!("hello\n{FULL_SAID}")) && !refused("Session open refused by peer"));
        let config = "/home/me/.ssh/config line 3: Unsupported option \"rsaauthentication\"\r\n";
        assert!(refused(&format!("{config}{config}{FULL_SAID}")) && said(&format!("{config}{FULL_SAID}"), 255, false).starts_with(FULL));
        for own in ["sh: line 3: x: not found", "a line b: Unsupported option \"x\"", "x"] {
            assert!(!refused(&format!("{config}{own}\n{FULL_SAID}")), "{own}");
        }
    }

    #[test]
    fn the_pauses_count_from_the_first_refusal() {
        let mut p = Pauses { most: Duration::from_millis(40), until: None, next: Duration::from_millis(1) };
        std::thread::sleep(Duration::from_millis(60));
        assert!(p.nap(), "the call itself took longer than all of them");
        std::thread::sleep(Duration::from_millis(60));
        assert!(!p.nap());
    }

    #[test]
    fn a_call_is_made_again_only_when_its_session_was_never_opened() {
        let sh = |script: &str, m: &Machine| {
            let mut n = 0;
            let out = tries(m, || {
                n += 1;
                Command::new("sh").args(["-c", script, "sh", FULL_SAID]).env("N", n.to_string()).output()
            });
            (n, out.unwrap().status.code())
        };
        assert_eq!(sh("[ $N = 2 ] || { printf %s \"$1\" >&2; exit 255; }", &manual()), (2, Some(0)));
        assert_eq!(sh("echo ran; printf %s \"$1\" >&2; exit 255", &manual()), (1, Some(255)));
        assert_eq!(sh("echo ran >&2; printf %s \"$1\" >&2; exit 255", &manual()), (1, Some(255)));
        assert_eq!(sh("exit 255", &manual()), (1, Some(255)));
        assert_eq!(sh("printf %s \"$1\" >&2; exit 255", &m(Some("me@srv"))), (1, Some(255)));
    }

    /// The real ssh with a master that refuses each session, as it does when sshd's MaxSessions are taken.
    #[test]
    fn ssh_says_when_a_connection_is_full() {
        use std::io::Read;
        use std::os::unix::net::{UnixListener, UnixStream};
        let dir = Scratch::new("full");
        let sock = dir.join("s");
        let master = UnixListener::bind(&sock);
        let (Ok(master), Ok(_)) = (master, Command::new("ssh").arg("-V").output()) else {
            eprintln!("skipped: no unix socket or no ssh here");
            return;
        };
        // Packets of the mux protocol (OpenSSH's PROTOCOL.mux): a length, and then numbers.
        fn packet(to: &mut UnixStream, words: &[u32], text: &str) {
            let mut body: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
            if !text.is_empty() {
                body.extend((text.len() as u32).to_be_bytes());
                body.extend(text.as_bytes());
            }
            let _ = to.write_all(&[&(body.len() as u32).to_be_bytes()[..], &body].concat());
        }
        std::thread::spawn(move || {
            for mut c in master.incoming().flatten() {
                packet(&mut c, &[1, 4], "");
                let mut len = [0; 4];
                while c.read_exact(&mut len).is_ok() {
                    let mut body = vec![0; u32::from_be_bytes(len) as usize];
                    let _ = c.read_exact(&mut body);
                    let word = |i: usize| u32::from_be_bytes(body[i * 4..i * 4 + 4].try_into().unwrap());
                    match word(0) {
                        0x1000_0004 => packet(&mut c, &[0x8000_0005, word(1), 1], ""),
                        0x1000_0002 => {
                            // A byte with each of its three files.
                            let _ = c.read_exact(&mut [0; 3]);
                            packet(&mut c, &[0x8000_0003, word(1)], REFUSED);
                        }
                        // Its hello.
                        1 => {}
                        // As for a forward that cannot be had.
                        _ => packet(&mut c, &[0x8000_0003, word(1)], "no"),
                    }
                }
            }
        });
        // An owner's config that would have ssh connect by itself, and one line of it that ssh complains about.
        let conf = dir.join("config");
        std::fs::write(&conf, "RSAAuthentication yes\nLogLevel QUIET\nControlMaster yes\nLocalForward 1 localhost:1\n").unwrap();
        let check = |path: &Path| Command::new("ssh").arg("-F").arg(&conf).args(check_args("pud.invalid", path.to_str())).output().unwrap();
        let out = check(&sock);
        assert!(out.status.success(), "it asks the master: {}", String::from_utf8_lossy(&out.stderr));
        let out = check(&dir.join("none"));
        assert!(!out.status.success() && !String::from_utf8_lossy(&out.stderr).contains("resolve"), "{}", String::from_utf8_lossy(&out.stderr));
        for mode in [Mode::Batch, Mode::Attach] {
            let log = dir.join("log");
            std::fs::write(&log, LOG_HEAD).unwrap();
            let call = |logged: bool| {
                let mut c = Command::new("ssh");
                if logged {
                    c.arg("-E").arg(&log);
                }
                c.arg("-F").arg(&conf).args(ride_args("pud.invalid", mode, sock.to_str())).arg("true").stdin(Stdio::null()).output().unwrap()
            };
            let out = call(false);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(255), "{err}");
            eprintln!("full, {mode:?}: {err}");
            // An attach with no terminal here says that first.
            assert!(refused(&err) || mode == Mode::Attach && err.contains(REFUSED), "{err}");
            let out = call(true);
            assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stderr).contains(REFUSED)), (Some(255), false));
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(said.starts_with(LOG_HEAD), "ssh appends: {said}");
            assert!(said.lines().any(refusal) && said.contains(LEFT), "{said}");
        }
    }

    #[test]
    fn no_control_dir_means_no_multiplexing() {
        assert_eq!(args("h", Mode::Batch, None), ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "--", "h"]);
    }

    #[test]
    fn control_dir_is_private() {
        let base = Scratch::new("ssh");
        let d = base.join("a").join("pud");
        assert!(private_dir(&d));
        assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
        std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(!private_dir(&d), "a directory others can enter is not used");
    }

    #[test]
    fn needs_a_login() {
        for e in [
            "me@srv: Permission denied (publickey,password).",
            "Warning: Permanently added 'srv' (ED25519) to the list of known hosts.\nme@srv: Permission denied (publickey).",
            "Host key verification failed.",
        ] {
            assert_eq!(classify_in(&m(Some("me@srv")), Some(255), e, "x", false, || None), "needs a login: run ssh me@srv once", "{e}");
        }
    }

    #[test]
    fn a_sandbox_is_named_as_the_cause() {
        for e in ["Bad owner or permissions on /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf", "me@srv: Permission denied (publickey).", "ssh: Could not resolve hostname srv: Name or service not known"] {
            let said = classify_in(&m(Some("me@srv")), Some(255), e, "x", true, || None);
            assert!(said.starts_with(SANDBOX) && said.contains(e) && !said.contains("needs a login"), "{said}");
        }
        assert_eq!(classify_in(&m(Some("me@srv")), Some(1), "boom", "x", true, || None), "boom", "the machine answered");
    }

    #[test]
    fn unreachable() {
        for e in [
            "ssh: Could not resolve hostname srv: Name or service not known",
            "ssh: connect to host 10.0.0.9 port 22: Connection refused",
            "ssh: connect to host 10.0.0.9 port 22: Connection timed out",
            "ssh: connect to host 10.0.0.9 port 22: No route to host",
            "ssh: connect to host fe80::1 port 22: Network is unreachable",
        ] {
            assert_eq!(classify_in(&m(Some("me@srv")), Some(255), e, "x", false, || None), "unreachable", "{e}");
        }
    }

    #[test]
    fn missing_tools_name_the_machine() {
        let r = m(Some("me@srv"));
        let hint = ", or outside the PATH that pud's commands get there (path in machines.toml adds folders)";
        assert_eq!(classify(&r, Some(127), "sh: 1: tmux: not found\n", "x"), format!("tmux missing on srv{hint}"));
        assert_eq!(classify(&r, Some(127), "bash: line 1: tmux: command not found", "x"), format!("tmux missing on srv{hint}"));
        assert_eq!(classify(&r, Some(127), "bash: claude: command not found", "x"), format!("claude not installed on srv{hint}"));
        assert_eq!(classify(&m(None), Some(127), "sh: 1: tmux: not found", "x"), "tmux missing on srv");
    }

    #[test]
    fn other_failures_keep_their_last_line() {
        let r = m(Some("me@srv"));
        assert_eq!(classify(&r, Some(1), "no server running on /tmp/tmux-1000/default\n", "x"), "no server running on /tmp/tmux-1000/default");
        assert_eq!(classify(&r, Some(1), "\n", "capture failed"), "capture failed");
        // A local command that says "Permission denied" is not an ssh login problem.
        assert_eq!(classify(&m(None), Some(255), "Permission denied", "x"), "Permission denied");
    }
}
