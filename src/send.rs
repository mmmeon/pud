//! `pud send` and `pud interrupt`: type into a session's pane through a send gate (herdr-core's,
//! over tmux).
//!
//! Nothing in the library calls these on its own: only `cli` and `ui` do, on the owner's typed command.
//! A watcher must never send.

use crate::config::Machine;
use crate::read::quote;
use crate::ssh;
use std::process::Command;
use std::time::{Duration, Instant};

/// A client that typed into the pane less than this long ago holds the send.
pub const QUIET_SECS: u64 = 3;
/// How long a hold lasts before giving up, unless `PUD_SEND_HOLD_MS` says otherwise (tests lower it).
pub const HOLD_MS: u64 = 30_000;
/// The gap between the paste and Enter, as herdr's `PASTE_GAP`.
pub const PASTE_GAP: &str = "0.2";
/// How long a send looks for its effect, unless `PUD_SEND_READ_MS` says otherwise (tests lower it).
const READ_MS: u64 = 4000;
const RECHECK: Duration = Duration::from_millis(1000);

pub fn hold_cap() -> Duration {
    let ms = std::env::var("PUD_SEND_HOLD_MS").ok().and_then(|v| v.parse().ok());
    Duration::from_millis(ms.unwrap_or(HOLD_MS))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Opts {
    pub force: bool,
    pub if_idle: bool,
    /// Look afterwards what the text did ([`Effect`]), for up to [`READ_MS`].
    pub read: bool,
}

#[derive(Debug, PartialEq)]
pub enum Gate {
    Send,
    Hold,
    GiveUp,
    Skip(String),
    Refuse(String),
}

/// One fresh look at a session and its pane, from `check_script`.
#[derive(Debug, PartialEq, Default)]
pub struct Look {
    /// The raw session-file status (empty when the file is gone).
    pub status: String,
    /// Its `statusUpdatedAt`, 0 when it has none.
    pub since: u64,
    /// Seconds since a client looking at the pane last had activity, `None` when none is.
    pub typed: Option<u64>,
    /// The pane is in copy mode or another tmux mode (`#{pane_in_mode}`).
    pub in_mode: bool,
    /// The pane's foreground process group (`tpgid`), `None` when it could not be read.
    pub fg: Option<u32>,
    /// The process group of the session file's pid, `None` when that process is gone.
    pub group: Option<u32>,
}

impl Look {
    /// Why the session no longer leads its pane: its process is gone or another group holds
    /// the foreground (claude exited to a shell, or something else took the terminal). Reads
    /// as fine when the foreground could not be read.
    pub fn lost_pane(&self, pid: u32) -> Option<String> {
        let fg = self.fg?;
        if self.group == Some(fg) {
            return None;
        }
        Some(match self.group {
            None => format!("its process (pid {pid}) is gone and the pane's foreground is {fg}; see pud ls"),
            Some(_) => format!("its process (pid {pid}) no longer leads the pane, the foreground is {fg} (it exited to a shell or was backgrounded); see pud ls"),
        })
    }
}

/// The send gate over one fresh look at a session. `pid` is the session's own pid; `held` is
/// how long this send has already held.
pub fn gate(look: &Look, pid: u32, opts: Opts, held: Duration, cap: Duration) -> Gate {
    let status = look.status.as_str();
    if status.is_empty() {
        return Gate::Refuse("its session file is gone; see pud ls".into());
    }
    if let Some(why) = look.lost_pane(pid) {
        return Gate::Refuse(why);
    }
    if status == "waiting" && !opts.force {
        return Gate::Refuse("waiting on a question, typing would answer it; pud read it, or --force".into());
    }
    // `shell`: the turn is done, only a background shell still runs.
    if opts.if_idle && !["idle", "shell"].contains(&status) {
        return Gate::Skip(format!("{status}, not idle"));
    }
    if look.typed.is_some_and(|s| s < QUIET_SECS) {
        return if held >= cap { Gate::GiveUp } else { Gate::Hold };
    }
    Gate::Send
}

/// What a delivered text did, as far as the session file tells. Delivered only means that tmux took the keys.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Effect {
    /// Nobody looked.
    NotRead,
    /// The session went to work after the send: it took the text up.
    Started,
    /// It was waiting on a question (`--force`) and is no more: the text may have been the answer.
    Answered,
    /// Nothing was typed: its question dialog took the answer up (`dialog.rs`).
    Dialog,
    /// It was in a turn, so the text should wait in its queue.
    Queued,
    /// Nothing changed while it was looked at. A `/` command may need no turn; other text may sit in the prompt box.
    Nothing { command: bool },
    /// The session file could not be read again.
    Unknown,
}

impl Effect {
    fn words(self) -> &'static str {
        match self {
            Effect::NotRead => "",
            Effect::Started => "; it took it up",
            Effect::Answered => "; it was waiting on a question, which this may have answered: see pud read",
            Effect::Queued => "; it was in a turn, so the text should wait in its queue",
            Effect::Nothing { command: true } => "; no turn started, which a command may not need: pud read shows what it did",
            Effect::Nothing { command: false } => "; NO TURN STARTED: it may sit in the prompt box, see pud read",
            Effect::Dialog => ", and its question dialog took it",
            Effect::Unknown => "; whether it had an effect is not known",
        }
    }
}

/// What the send did, from the look before it and one after; `None` when it cannot be told yet.
fn effect(before: &Look, after: &Look) -> Option<Effect> {
    if after.status.is_empty() || after.since == before.since && after.status == before.status {
        return None;
    }
    match (before.status.as_str(), after.status.as_str()) {
        ("waiting", _) => Some(Effect::Answered),
        // The background shell ended, which has nothing to do with the text; a turn that was over at once would
        // look the same.
        ("shell", "idle") => None,
        _ => Some(Effect::Started),
    }
}

/// Looks at the session after a send until it shows an effect.
fn read_back(m: &Machine, pane: &str, session_id: &str, pid: u32, text: &str, before: &Look) -> Effect {
    if session_id.is_empty() {
        return Effect::Unknown;
    }
    if before.status == "busy" {
        return Effect::Queued;
    }
    let cap = Duration::from_millis(std::env::var("PUD_SEND_READ_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(READ_MS));
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(400).min(cap));
        let after = run(m, &check_script(m, session_id, pane, pid), None).map(|out| parse_check(&out, pane)).unwrap_or_default();
        if let Some(e) = effect(before, &after) {
            return e;
        }
        // An empty status may be a file that is just being written.
        if start.elapsed() >= cap {
            let still = after.status == before.status && after.since == before.since;
            return if still { Effect::Nothing { command: is_command(text.split_whitespace().next().unwrap_or("")) } } else { Effect::Unknown };
        }
    }
}

/// What happened to one session.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Sent, after holding this long (zero when it did not hold).
    Sent(Duration, Effect),
    Skipped(String),
    Refused(String),
    /// Its [`Guard`] held it back, with this word.
    HeldBack(String),
    GaveUp(Duration),
    Failed(String),
}

impl Outcome {
    pub fn ok(&self) -> bool {
        matches!(self, Outcome::Sent(..) | Outcome::Skipped(_))
    }

    pub fn line(&self, label: &str) -> String {
        match self {
            Outcome::Sent(h, e) if h.is_zero() => format!("{label}: sent{}", e.words()),
            Outcome::Sent(h, e) => format!("{label}: held {}s while someone typed, then sent{}", h.as_secs(), e.words()),
            Outcome::Skipped(why) => format!("{label}: skipped: {why}"),
            Outcome::Refused(why) => format!("{label}: refused: {why}"),
            Outcome::HeldBack(why) => format!("{label}: held back: {why}"),
            Outcome::GaveUp(h) => format!("{label}: gave up after holding {}s, someone is typing in it; retry later", h.as_secs()),
            Outcome::Failed(why) => format!("{label}: failed: {why}"),
        }
    }
}

/// Shell that prints `now=`, a `client=<activity> <pane>` line per tmux client, and `status=` and `since=`
/// from the session file holding `session_id`, in any of `m`'s Claude config dirs (claudejail's
/// too). For `pane` it prints `mode=` (`#{pane_in_mode}`), `fg=` (the foreground group, field 8
/// of the pane process's `/proc` stat, as the probe reads it) and `group=` (the group of host
/// process `pid`). The bare `echo` ends the status line: sed adds no newline when the file has
/// none, and `waitingmode=0` would slip past the gate. A missing tmux server, file or `/proc` prints nothing for that part.
pub fn check_script(m: &Machine, session_id: &str, pane: &str, pid: u32) -> String {
    let p = quote(pane);
    format!(
        "{}echo now=$(date +%s); tmux list-clients -F 'client=#{{client_activity}} #{{pane_id}}' 2>/dev/null; \
         {}; \
         [ -n \"$f\" ] && sed -n 'h; s/.*\"status\":\"\\([^\"]*\\)\".*/status=\\1/p; g; s/.*\"statusUpdatedAt\":\\([0-9]*\\).*/since=\\1/p' \"$f\"; echo; \
         tmux display-message -p -t {p} 'mode=#{{pane_in_mode}} pp=#{{pane_pid}}' 2>/dev/null | {{ read -r l; echo \"${{l%% *}}\"; pp=${{l##*pp=}}; \
         [ -r \"/proc/$pp/stat\" ] && echo fg=$(sed 's/.*) //' \"/proc/$pp/stat\" | cut -d' ' -f6); }}; \
         [ -r /proc/{pid}/stat ] && echo group=$(sed 's/.*) //' /proc/{pid}/stat | cut -d' ' -f3); true",
        m.dirs_sh(),
        file_sh(session_id)
    )
}

/// Shell that sets `$f` to the file of the session `session_id`, after `Machine::dirs_sh`.
fn file_sh(session_id: &str) -> String {
    let key = quote(&format!("\"sessionId\":\"{session_id}\""));
    format!("f=$(printf '%s\\n' \"$PUD_CLAUDE_DIRS\" | while IFS= read -r d; do [ -n \"$d\" ] && grep -l -F {key} \"$d\"/sessions/*.json 2>/dev/null; done | head -n 1)")
}

/// Shell for `asks`: whether the session waits on a question now. The scripts below ask it again right before they type and right
/// before Enter, as a question may have come up since the look, and Enter would answer it. What is left is the
/// moment in which Claude writes its file.
pub fn asks_sh(m: &Machine, session_id: &str) -> String {
    format!("{}asks() {{ {}; [ -n \"$f\" ] && grep -q '\"status\":\"waiting\"' \"$f\"; }}\n", m.dirs_sh(), file_sh(session_id))
}

/// What a script says that typed nothing, or no Enter, because of `asks`.
const ASKS: &str = "pud-asks=";

fn not_typed() -> String {
    format!("if asks; then cat >/dev/null; echo {ASKS}before; exit 0; fi\n")
}

fn enter(p: &str, checks: bool) -> String {
    let enter = format!("tmux send-keys -t {p} Enter");
    if checks { format!("if asks; then echo {ASKS}after; else {enter}; fi") } else { enter }
}

fn asked(out: &str) -> Option<Outcome> {
    let why = match out.lines().find_map(|l| l.strip_prefix(ASKS))?.trim() {
        "before" => "a question came up meanwhile, and typing would answer it, so nothing was typed; pud read it, or --force",
        _ => "a question came up while the text went in, so Enter was not pressed; the text may be in its prompt box: see pud read",
    };
    Some(Outcome::Refused(why.into()))
}

/// A `/` command with arguments, as its word and the rest. Claude Code folds a long paste into a block of its own,
/// so a command pasted whole is one no more: it arrives as text.
fn split_command(text: &str) -> Option<(&str, &str)> {
    let (word, rest) = text.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    (is_command(word) && !rest.is_empty()).then_some((word, rest))
}

/// Whether `word` is a `/` command. A path is none.
fn is_command(word: &str) -> bool {
    word.strip_prefix('/').is_some_and(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c)))
}

/// Load the buffer from stdin, type `word` and a space, if there is one, paste the buffer, bracketed, wait the
/// gap, press Enter. Loaded first, so that a send that fails there leaves no command word in the prompt box, which
/// would swallow the next text. The named buffer is
/// deleted by the paste (`-d`), or by hand when a step fails. A pane in a tmux mode first has
/// the mode cancelled: keys and the paste would go to the mode, not the program.
/// `asks` is `asks_sh`, unless the text may answer a question.
pub fn send_script(pane: &str, buffer: &str, in_mode: bool, word: Option<&str>, asks: Option<&str>) -> String {
    let (p, b) = (quote(pane), quote(buffer));
    let typed = word.map_or(String::new(), |w| format!("tmux send-keys -t {p} -l {} && sleep {PASTE_GAP} && ", quote(&format!("{w} "))));
    format!(
        "{}{}tmux load-buffer -b {b} - && {typed}tmux paste-buffer -p -d -b {b} -t {p} && sleep {PASTE_GAP} && {} \
         || {{ tmux delete-buffer -b {b} 2>/dev/null; exit 1; }}",
        asks.map_or(String::new(), |a| a.to_string() + &not_typed()),
        cancel_prefix(pane, in_mode),
        enter(&p, asks.is_some())
    )
}

/// Shell around the paste, in the same script, so that nothing comes between what it checks and the text.
#[derive(Debug, PartialEq)]
pub struct Guard {
    /// Before anything is typed. To hold the text back it prints [`HELD_BACK`] and a word, reads stdin empty and exits 0.
    pub before: String,
    /// When the text did not get into the pane.
    pub undo: String,
    /// After Enter.
    pub after: String,
}

pub const HELD_BACK: &str = "pud-held-back=";

/// [`send_script`] with a guard, for text that is no command. When only Enter fails, the text is in the prompt box, so that
/// is not undone.
pub(crate) fn guarded_script(pane: &str, buffer: &str, in_mode: bool, g: &Guard, asks: Option<&str>) -> String {
    let (p, b) = (quote(pane), quote(buffer));
    format!(
        "{}{}\n{}tmux load-buffer -b {b} - && tmux paste-buffer -p -d -b {b} -t {p} || {{ tmux delete-buffer -b {b} 2>/dev/null; {}; exit 1; }}\n\
         sleep {PASTE_GAP}; {} || exit 1\n{}\nexit 0",
        asks.map_or(String::new(), |a| a.to_string() + &not_typed()),
        g.before,
        cancel_prefix(pane, in_mode),
        g.undo,
        if asks.is_some() { format!("if asks; then echo {ASKS}after; exit 0; fi; tmux send-keys -t {p} Enter") } else { enter(&p, false) },
        g.after
    )
}

pub fn interrupt_script(pane: &str, in_mode: bool) -> String {
    format!("{}tmux send-keys -t {} Escape", cancel_prefix(pane, in_mode), quote(pane))
}

fn cancel_prefix(pane: &str, in_mode: bool) -> String {
    if in_mode { format!("tmux send-keys -t {} -X cancel && ", quote(pane)) } else { String::new() }
}

/// Runs `script` on `m`: `sh -c` here, `ssh … sh -c` there, so the remote login shell does not matter.
pub fn command(m: &Machine, script: &str) -> Command {
    match &m.ssh {
        None => {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        }
        Some(dest) => {
            let mut c = ssh::command(m, dest, ssh::Mode::Batch);
            c.arg(format!("sh -c {}", quote(script)));
            c
        }
    }
}

/// The `Look` at `pane` from `check_script` output.
pub fn parse_check(out: &str, pane: &str) -> Look {
    let mut now = None;
    let mut look = Look::default();
    let mut last: Option<u64> = None;
    for line in out.lines() {
        if let Some(v) = line.strip_prefix("now=") {
            now = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("status=") {
            look.status = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("since=") {
            look.since = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("mode=") {
            look.in_mode = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("fg=") {
            // 0 and -1 are no foreground group (no terminal).
            look.fg = v.trim().parse().ok().filter(|&g| g > 0);
        } else if let Some(v) = line.strip_prefix("group=") {
            look.group = v.trim().parse().ok();
        } else if let Some((at, p)) = line.strip_prefix("client=").and_then(|v| v.trim().split_once(' '))
            && p == pane
        {
            last = last.max(at.parse().ok());
        }
    }
    look.typed = match (now, last) {
        (Some(n), Some(l)) => Some(n.saturating_sub(l)),
        _ => None,
    };
    look
}

/// Runs `script` on `m`, with `input` on stdin when given. Returns stdout, or the last stderr line.
pub(crate) fn run(m: &Machine, script: &str, input: Option<&str>) -> Result<String, String> {
    let out = ssh::output(m, input.map(str::as_bytes), || command(m, script)).map_err(|e| format!("cannot run: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "tmux failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Sends `text` to `pane` (session `session_id`, process `pid`) on `m` through the gate, holding
/// up to `cap`. `buffer` names the tmux buffer, unique per send. With no `session_id` the session has no
/// file yet: it may be at a first-run dialog, so it counts as waiting on a question.
#[allow(clippy::too_many_arguments)]
pub fn deliver(m: &Machine, pane: &str, session_id: &str, pid: u32, text: &str, buffer: &str, opts: Opts, cap: Duration) -> Outcome {
    deliver_guarded(m, pane, session_id, pid, text, buffer, opts, cap, None)
}

/// [`deliver`], with a [`Guard`] around the paste. Guarded text is pasted whole, never typed as a command.
#[allow(clippy::too_many_arguments)]
pub fn deliver_guarded(m: &Machine, pane: &str, session_id: &str, pid: u32, text: &str, buffer: &str, opts: Opts, cap: Duration, guard: Option<&Guard>) -> Outcome {
    let start = Instant::now();
    let mut holding = false;
    loop {
        let look = match run(m, &check_script(m, session_id, pane, pid), None) {
            Ok(out) => parse_check(&out, pane),
            Err(e) => return Outcome::Failed(e),
        };
        let look = if session_id.is_empty() {
            if !opts.force {
                return Outcome::Refused("it has no session file yet, and may be at a first-run dialog that typing would answer; pud read or attach it, or --force".into());
            }
            Look { status: "waiting".into(), ..look }
        } else {
            look
        };
        let held = start.elapsed();
        match gate(&look, pid, opts, held, cap) {
            Gate::Send => {
                // Forced text may be the answer.
                let asks = (!opts.force && !session_id.is_empty()).then(|| asks_sh(m, session_id));
                let asks = asks.as_deref();
                let (script, input) = match (guard, split_command(text)) {
                    (Some(g), _) => (guarded_script(pane, buffer, look.in_mode, g, asks), text),
                    (None, Some((word, rest))) => (send_script(pane, buffer, look.in_mode, Some(word), asks), rest),
                    (None, None) => (send_script(pane, buffer, look.in_mode, None, asks), text),
                };
                return match run(m, &script, Some(input)) {
                    Ok(out) => {
                        if let Some(o) = asked(&out) {
                            return o;
                        }
                        if let Some(why) = out.lines().find_map(|l| l.strip_prefix(HELD_BACK)).filter(|_| guard.is_some()) {
                            return Outcome::HeldBack(why.trim().into());
                        }
                        let effect = if opts.read { read_back(m, pane, session_id, pid, text, &look) } else { Effect::NotRead };
                        Outcome::Sent(if holding { held } else { Duration::ZERO }, effect)
                    }
                    Err(e) => Outcome::Failed(e),
                };
            }
            Gate::Hold => {
                holding = true;
                std::thread::sleep(RECHECK.min(cap.saturating_sub(held)).max(Duration::from_millis(10)))
            }
            Gate::GiveUp => return Outcome::GaveUp(held),
            Gate::Skip(why) => return Outcome::Skipped(why),
            Gate::Refuse(why) => return Outcome::Refused(why),
        }
    }
}

/// Presses Escape in `pane` to stop the turn; a waiting session is refused unless `force`.
pub fn interrupt(m: &Machine, pane: &str, session_id: &str, pid: u32, force: bool) -> Outcome {
    let look = match run(m, &check_script(m, session_id, pane, pid), None) {
        Ok(out) => parse_check(&out, pane),
        Err(e) => return Outcome::Failed(e),
    };
    // No hold: stopping a turn is meant to cut in.
    if look.status.is_empty() {
        return Outcome::Refused("its session file is gone; see pud ls".into());
    }
    if let Some(why) = look.lost_pane(pid) {
        return Outcome::Refused(why);
    }
    if look.status == "waiting" && !force {
        return Outcome::Refused("waiting on a question, Escape would dismiss it; pud read it, or --force".into());
    }
    match run(m, &interrupt_script(pane, look.in_mode), None) {
        Ok(_) => Outcome::Sent(Duration::ZERO, Effect::NotRead),
        Err(e) => Outcome::Failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const CAP: Duration = Duration::from_secs(30);

    fn opts(force: bool, if_idle: bool) -> Opts {
        Opts { force, if_idle, read: false }
    }

    fn look(status: &str, typed: Option<u64>) -> Look {
        Look { status: status.into(), typed, ..Look::default() }
    }

    fn g(l: &Look, o: Opts, held: Duration) -> Gate {
        gate(l, 41, o, held, CAP)
    }

    #[test]
    fn waiting_is_refused_unless_forced() {
        let z = Duration::ZERO;
        assert!(matches!(g(&look("waiting", None), opts(false, false), z), Gate::Refuse(_)));
        assert_eq!(g(&look("waiting", None), opts(true, false), z), Gate::Send);
        assert!(matches!(g(&look("", None), opts(true, false), z), Gate::Refuse(_)));
    }

    #[test]
    fn if_idle_skips_any_other_status() {
        let z = Duration::ZERO;
        assert_eq!(g(&look("busy", None), opts(false, true), z), Gate::Skip("busy, not idle".into()));
        assert_eq!(g(&look("waiting", None), opts(true, true), z), Gate::Skip("waiting, not idle".into()));
        assert_eq!(g(&look("idle", None), opts(false, true), z), Gate::Send);
        assert_eq!(g(&look("busy", None), opts(false, false), z), Gate::Send);
    }

    #[test]
    fn recent_client_activity_holds_until_the_cap() {
        let o = opts(false, false);
        assert_eq!(g(&look("idle", Some(0)), o, Duration::ZERO), Gate::Hold);
        assert_eq!(g(&look("idle", Some(2)), o, Duration::from_secs(10)), Gate::Hold);
        assert_eq!(g(&look("idle", Some(3)), o, Duration::ZERO), Gate::Send);
        assert_eq!(g(&look("idle", Some(1)), o, CAP), Gate::GiveUp);
        // --force answers a question; it does not type over a person.
        assert_eq!(g(&look("waiting", Some(1)), opts(true, false), Duration::ZERO), Gate::Hold);
    }

    #[test]
    fn a_session_that_no_longer_leads_the_pane_is_refused() {
        let with = |fg, group| Look { fg, group, ..look("idle", None) };
        let z = Duration::ZERO;
        // Leads: its group is the foreground. Even --force and --if-idle do not change it.
        assert_eq!(g(&with(Some(41), Some(41)), opts(false, false), z), Gate::Send);
        // Foreground unreadable: no refusal.
        assert_eq!(g(&with(None, Some(41)), opts(false, false), z), Gate::Send);
        assert_eq!(g(&with(None, None), opts(false, false), z), Gate::Send);
        // Claude exited to a shell (group gone), or a shell holds the terminal.
        for l in [with(Some(900), None), with(Some(900), Some(41))] {
            for o in [opts(false, false), opts(true, false), opts(false, true)] {
                match g(&l, o, z) {
                    Gate::Refuse(why) => assert!(why.contains("pid 41") && why.contains("900"), "{why}"),
                    other => panic!("{other:?}"),
                }
            }
        }
        assert!(with(Some(900), Some(41)).lost_pane(41).unwrap().contains("no longer leads"));
        assert!(with(Some(900), None).lost_pane(41).unwrap().contains("is gone"));
    }

    #[test]
    fn check_output_counts_only_clients_on_the_pane() {
        let out = "now=1000\nclient=990 %1\nclient=999 %2\nclient=995 %1\nstatus=idle\n";
        assert_eq!(parse_check(out, "%1"), look("idle", Some(5)));
        assert_eq!(parse_check(out, "%9"), look("idle", None));
        assert_eq!(parse_check("now=5\n", "%1"), look("", None));
    }

    #[test]
    fn check_output_carries_the_mode_and_the_groups() {
        let l = parse_check("status=busy\nmode=1\nfg=700\ngroup=700\n", "%1");
        assert_eq!((l.in_mode, l.fg, l.group), (true, Some(700), Some(700)));
        let l = parse_check("status=busy\nmode=0\nfg=-1\n", "%1");
        assert_eq!((l.in_mode, l.fg, l.group), (false, None, None));
        assert_eq!(parse_check("", "%1"), look("", None));
    }

    #[test]
    fn check_script_reads_the_status_from_the_session_file() {
        let dir = Scratch::new("send");
        // s-1 is a claudejail session: its file is in the second dir.
        std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
        std::fs::create_dir_all(dir.join("jail/sessions")).unwrap();
        std::fs::write(dir.join("claude/sessions/41.json"), "{\"pid\":41,\"sessionId\":\"s-0\",\"status\":\"idle\"}").unwrap();
        std::fs::write(dir.join("jail/sessions/2.json"), "{\"pid\":2,\"sessionId\":\"s-1\",\"status\":\"waiting\",\"statusUpdatedAt\":7}").unwrap();
        let dirs = vec![dir.join("claude").to_string_lossy().into_owned(), dir.join("jail").to_string_lossy().into_owned()];
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: Some(dirs), manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        // A scratch tmux socket, never the owner's: their pane %1 has a foreground.
        let status = |id: &str| {
            let out = Command::new("sh").args(["-c", &check_script(&m, id, "%1", std::process::id())]).env_remove("TMUX").env("TMUX_TMPDIR", &dir).output().unwrap();
            parse_check(&String::from_utf8_lossy(&out.stdout), "%1")
        };
        let (a, b, c) = (status("s-0"), status("s-1"), status("s-9"));
        assert_eq!((a.status.as_str(), b.status.as_str(), c.status.as_str()), ("idle", "waiting", ""));
        assert_eq!((a.since, b.since), (0, 7));
        assert!(!a.in_mode && a.fg.is_none() && a.group.is_some(), "{a:?}");
    }

    fn argv(c: &Command) -> Vec<String> {
        std::iter::once(c.get_program()).chain(c.get_args()).map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn local_send_pastes_bracketed_then_enter() {
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        assert_eq!(
            argv(&command(&m, &send_script("%3", "pud-send-1-0", false, None, None))),
            [
                "sh",
                "-c",
                "tmux load-buffer -b 'pud-send-1-0' - && tmux paste-buffer -p -d -b 'pud-send-1-0' -t '%3' && sleep 0.2 && tmux send-keys -t '%3' Enter \
                 || { tmux delete-buffer -b 'pud-send-1-0' 2>/dev/null; exit 1; }"
            ]
        );
        assert_eq!(argv(&command(&m, &interrupt_script("%3", false))), ["sh", "-c", "tmux send-keys -t '%3' Escape"]);
        assert_eq!(
            argv(&command(&m, &interrupt_script("%3", true))),
            ["sh", "-c", "tmux send-keys -t '%3' -X cancel && tmux send-keys -t '%3' Escape"]
        );
        let c = argv(&command(&m, &send_script("%3", "b", true, None, None)));
        assert!(c[2].starts_with("tmux send-keys -t '%3' -X cancel && tmux load-buffer -b 'b' - && tmux paste-buffer -p"), "{}", c[2]);
    }

    #[test]
    fn remote_send_quotes_the_script_and_keeps_the_text_off_the_command_line() {
        let m = Machine { name: "srv".into(), ssh: Some("me@srv".into()), budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        let c = argv(&command(&m, &interrupt_script("%3", false)));
        assert_eq!(c[0], "ssh");
        assert_eq!(c[c.len() - 4..], ["--", "me@srv", &ssh::path(&m), r"sh -c 'tmux send-keys -t '\''%3'\'' Escape'"]);
        let c = argv(&command(&m, &send_script("%3", "b", false, None, None)));
        let last = c.last().unwrap();
        assert!(last.starts_with("sh -c 'tmux load-buffer -b "), "{last}");
        assert!(last.contains(" - && "), "the text comes on stdin: {last}");
    }

    #[test]
    fn a_command_is_typed_and_only_its_arguments_are_pasted() {
        assert_eq!(split_command("/compact  Keep: x\ny "), Some(("/compact", "Keep: x\ny")));
        assert_eq!(split_command("/plugin:skill a"), Some(("/plugin:skill", "a")));
        for whole in ["/compact", "/compact ", "do it", "/home/me/x fails", "/ x", "/a'b x"] {
            assert_eq!(split_command(whole), None, "{whole}");
        }
        let s = send_script("%3", "b", false, Some("/compact"), None);
        assert!(s.starts_with("tmux load-buffer -b 'b' - && tmux send-keys -t '%3' -l '/compact ' && sleep 0.2 && tmux paste-buffer "), "{s}");
    }

    #[test]
    fn an_effect_is_a_change_of_the_session_file() {
        let at = |status: &str, since| Look { since, ..look(status, None) };
        assert_eq!(effect(&at("idle", 5), &at("idle", 5)), None);
        assert_eq!(effect(&at("idle", 5), &at("busy", 9)), Some(Effect::Started));
        assert_eq!(effect(&at("idle", 5), &at("idle", 9)), Some(Effect::Started), "a short turn, over already");
        assert_eq!(effect(&at("idle", 5), &at("", 0)), None, "perhaps just being written");
        assert_eq!(effect(&at("waiting", 5), &at("busy", 9)), Some(Effect::Answered), "with --force");
        assert_eq!(effect(&at("shell", 5), &at("idle", 9)), None, "its background shell ended");
        assert_eq!(effect(&at("shell", 5), &at("busy", 9)), Some(Effect::Started));
        assert!(is_command("/compact") && !is_command("/home/me/x") && !is_command("/") && !is_command("fix"));
        assert_eq!(parse_check("status=idle\nsince=1234\n", "%1").since, 1234);
    }

    #[test]
    fn outcome_lines() {
        assert_eq!(Outcome::Sent(Duration::ZERO, Effect::NotRead).line("m:a"), "m:a: sent");
        assert_eq!(Outcome::Sent(Duration::from_secs(4), Effect::NotRead).line("m:a"), "m:a: held 4s while someone typed, then sent");
        assert!(Outcome::GaveUp(CAP).line("m:a").starts_with("m:a: gave up after holding 30s"));
        assert!(!Outcome::Refused("x".into()).ok() && Outcome::Skipped("x".into()).ok());
    }
}
