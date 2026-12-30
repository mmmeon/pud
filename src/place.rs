//! How full a machine is, and which machine a new session goes to.
//!
//! Thresholds follow Hive's pool: memory `warn` above 80% used and `critical` above 92%. Load per
//! core above 1.0 is `warn` and above 2.0 is `critical`. Beside those levels, how long work stood still for
//! memory, CPU or disk in the last minute (`probe::Stall`): a machine can stall with a harmless percentage, when
//! it swaps, and that is what its sessions feel. `strain` is the one place that puts these together.
//!
//! Heavy work (automated browsers and builds, see `heavy`) has its own budget, `heavy`. A spent
//! heavy budget makes a machine `full` for heavy work only (`heavy_state`, `pick` with the need
//! `heavy`, `pud room --heavy`): an ordinary session that builds nothing still goes there, and
//! memory and load still guard it. `Probe::heavy` holds what counts against it: on a machine with 32 GB or more
//! that leaves out a browser that agent-browser drives (`Probe::open_browsers`).
//!
//! Below those lines, one more session or build must also fit (`one_more`): what it takes is counted before it
//! starts, so that the last one does not push the machine over.
//!
//! Low disk refuses no session: `disk_warning` says so, and `pick` tries roomier machines first. A `pud run`, which is
//! what fills a disk, is refused below a second line (`disk_floor`).

use crate::config::Machine;
use crate::limits;
use crate::heavy;
use crate::probe::Probe;

pub const MEM_WARN: u32 = 80;
pub const MEM_CRITICAL: u32 = 92;
pub const LOAD_WARN: f64 = 1.0;
pub const LOAD_CRITICAL: f64 = 2.0;
/// Percent of the last minute that all work waited for memory. Over the second line it is `critical`, but only
/// on a machine whose memory is over `MEM_WARN` too, with what it has in swap counted: a build that thrashes
/// under its own cap raises the figure of the whole machine, however much is free beside it. systemd-oomd kills at 60 by default; a machine
/// that people and sessions share is in trouble well before. These lines are a judgement, not measured here yet.
pub const STALL_MEM_WARN: f64 = 5.0;
pub const STALL_MEM_CRITICAL: f64 = 25.0;
/// CPU and disk only slow things down, and any build brings them up, so they never say `critical`.
pub const STALL_CPU_WARN: f64 = 60.0;
pub const STALL_IO_WARN: f64 = 40.0;
/// Free disk (GiB) under which `disk_warning` speaks, unless the machine sets `min_free_gb`.
pub const MIN_FREE_GB: u32 = 15;
/// Free disk (GiB) under which a machine takes no `pud run`, unless its `min_free_gb` is lower. A big build from
/// nothing writes up to about this much, as much as all of pud's copies may take (`offload::DISK_GB`). It is lower than
/// `MIN_FREE_GB`, so that the warning comes first and builds do not stop everywhere the moment it does.
pub const RUN_FREE_GB: u32 = 10;

/// The reason when a machine's `heavy` is 0: its owner wants no builds or browsers there.
const SESSIONS_ONLY: &str = "takes sessions only, no builds or browsers (heavy = 0 in machines.toml)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Ok,
    Warn,
    Full,
    Critical,
    NoClaude,
    NoTmux,
    Down,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::Warn => "warn",
            State::Full => "full",
            State::Critical => "critical",
            State::NoClaude => "no-claude",
            State::NoTmux => "no-tmux",
            State::Down => "down",
        }
    }

    pub fn takes_work(self) -> bool {
        matches!(self, State::Ok | State::Warn)
    }
}

/// The configured budget, else 80% of cores capped at one session per 2 GiB of memory, at least 1.
pub fn budget(m: &Machine, p: &Probe) -> u32 {
    m.budget.unwrap_or_else(|| {
        let by_cores = p.cores * 4 / 5;
        let by_mem = (p.mem_total_kb / (2 * 1024 * 1024)) as u32;
        by_cores.min(by_mem).max(1)
    })
}

/// The configured `heavy`, else 1 under 32 GB of memory, else one per 8 cores, at least 1.
pub fn heavy_budget(m: &Machine, p: &Probe) -> u32 {
    m.heavy.unwrap_or(if p.big() { (p.cores / 8).max(1) } else { 1 })
}

/// How strained `p` is by memory, load and stalls, whatever its budgets: `Ok`, `Warn` or `Critical`. `slack`
/// lowers every line, for `level`.
fn strain_with(p: &Probe, slack: bool) -> State {
    let (mem, load, s) = (p.mem_used_pct(), p.load_per_core(), p.stall);
    let (points, share) = if slack { (LEVEL_MEM_SLACK, LEVEL_LOAD_SLACK) } else { (0, 1.0) };
    let short = mem > MEM_WARN - points;
    if mem > MEM_CRITICAL - points || load > LOAD_CRITICAL * share || short && s.memory > STALL_MEM_CRITICAL * share {
        State::Critical
    } else if mem > MEM_WARN - points
        || load > LOAD_WARN * share
        || s.memory > STALL_MEM_WARN * share
        || s.cpu > STALL_CPU_WARN * share
        || s.io > STALL_IO_WARN * share
    {
        State::Warn
    } else {
        State::Ok
    }
}

pub fn strain(p: &Probe) -> State {
    strain_with(p, false)
}

/// Says so when more heavy jobs run on `m` than its budget, and how many of them are under no slot of `pud
/// run`: those were started without asking, and the budget only holds back what asks. One run can start several.
pub fn budget_over(m: &Machine, p: &Probe) -> Option<String> {
    let (jobs, budget) = (heavy::jobs(&p.heavy, None), heavy_budget(m, p));
    let by = if p.unasked > 0 { format!("; {} started outside pud run, which the budget does not stop", p.unasked) } else { String::new() };
    (jobs > budget).then(|| format!("OVER its heavy budget: {}, budget {budget}{by}", heavy::summary(&p.heavy)))
}

/// Says so when `m`'s own machines.toml gives it another heavy budget than the one used here: pud there goes by its own.
pub fn budget_differs(m: &Machine, p: &Probe) -> Option<String> {
    let (own, here) = (heavy_budget(&Machine { heavy: p.own_heavy?, ..m.clone() }, p), heavy_budget(m, p));
    (own != here).then(|| format!("heavy budget {here} is from the machines.toml here; its own says {own}, and pud there goes by that"))
}

fn heavy_spent(m: &Machine, p: &Probe) -> bool {
    heavy::jobs(&p.heavy, None) >= heavy_budget(m, p)
}

/// Says so when the spent heavy budget is all that keeps a run with `needs` from `m`, and nothing else is short, not even
/// nearly: with a higher one, which also makes each run's memory cap smaller, it would go. Never for `heavy = 0`, which
/// the owner chose.
pub fn budget_alone(m: &Machine, probe: &Result<Probe, String>, needs: &[String]) -> Option<String> {
    let p = probe.as_ref().ok()?;
    let calm = strain_with(p, true) == State::Ok && p.mem_left_kb() >> 20 >= CALM_FREE_GB;
    if !calm || !heavy_spent(m, p) || run_refusal(m, probe, needs)?.kind != "budget" {
        return None;
    }
    let raised = Machine { heavy: Some(heavy::jobs(&p.heavy, None).max(heavy_budget(m, p)) + 1), ..m.clone() };
    let first = Ok(Probe { ahead: 0, ..p.clone() });
    run_refusal(&raised, &first, needs).is_none().then(|| {
        format!("only its heavy budget is spent: memory {}%, load {:.2} per core; the owner can raise heavy in machines.toml", p.mem_used_pct(), p.load_per_core())
    })
}

/// Free memory (GB) that leaves room for one more build and then some.
const CALM_FREE_GB: u64 = 8;

/// `state` for work that builds or runs a browser: also `full` when the heavy budget is spent.
pub fn heavy_state(m: &Machine, probe: &Result<Probe, String>) -> State {
    match (state(m, probe), probe) {
        (st, Ok(p)) if st.takes_work() && heavy_spent(m, p) => State::Full,
        (st, _) => st,
    }
}

/// `reason` for `heavy_state`: "2 builds, heavy budget 1" when that is what fills it.
pub fn heavy_reason(m: &Machine, probe: &Result<Probe, String>) -> String {
    let Ok(p) = probe else { return reason(m, probe) };
    let line = format!("{}, heavy budget {}", heavy::summary(&p.heavy), heavy_budget(m, p));
    match (state(m, probe), heavy_state(m, probe)) {
        (State::Ok | State::Warn, State::Full) if heavy_budget(m, p) == 0 => SESSIONS_ONLY.to_string(),
        (State::Ok | State::Warn, State::Full) => line,
        (State::Ok | State::Warn, _) => format!("{}; {line}", reason(m, probe)),
        _ => reason(m, probe),
    }
}

/// What one more session is counted as, in MiB: Claude itself is near 300, and the rest is for what it starts.
const SESSION_MB: u64 = 1024;

/// Whether one more session or build (`heavy`) fits in the memory of `m`, with a sentence either way. What is in swap
/// counts as used: a machine that lives on swap has available memory only until its sessions wake. It fits when
/// the memory used stays at most `MEM_CRITICAL` percent. `needs` may say `mem:<GB>` for what it takes.
pub fn one_more(m: &Machine, p: &Probe, heavy: bool, needs: &[String]) -> Result<String, String> {
    let gb = |mb: u64| format!("{:.1} GB", mb as f64 / 1024.0);
    let said = needs.iter().filter_map(|n| amount(n, "mem:")).max().map(|gb| gb << 10);
    let cap = run_mem_mb(m, p);
    let least = match cap {
        _ if !heavy => SESSION_MB,
        0 => RUN_MIN_MB,
        cap => RUN_MIN_MB.min(cap),
    };
    // History only raises it: the last runs may have been small ones.
    let seen = p.past.as_ref().and_then(|h| h.of(heavy)).map(|s| if heavy && cap > 0 { s.mb.min(cap) } else { s.mb }).filter(|mb| *mb > least);
    let need = said.or(seen).unwrap_or(least);
    let what = match (said, heavy) {
        (Some(_), _) => "this one is said to take",
        _ if seen.is_some() => "by what was seen one takes",
        (None, true) => "a build takes at least",
        (None, false) => "a session takes about",
    };
    let free = if p.mem_swaps() { "would be free with swap back in it" } else { "is free" };
    let past = p.past.as_ref().filter(|_| said.is_none()).map_or(String::new(), |h| format!(" ({})", h.text(heavy)));
    let line = format!("{} of memory {free}, {what} {}{past}", gb(p.mem_left_kb() >> 10), gb(need));
    let after = p.mem_pct_with(need << 10);
    if after <= MEM_CRITICAL {
        return Ok(line);
    }
    let way = if seen.is_some() && said.is_none() { "; if this one takes less, say so with --needs mem:<GB>" } else { "" };
    Err(format!("{line}: that makes {after}% used, over the limit of {MEM_CRITICAL}%{way}"))
}

/// The memory cap for one `pud run`, in MiB: the machine's `run_mem_gb`, else 75% of its memory shared
/// over its heavy budget, so full slots still leave a quarter. 0 is no cap.
pub fn run_mem_mb(m: &Machine, p: &Probe) -> u64 {
    m.run_mem_gb.map_or(p.mem_total_kb * 3 / 4 / 1024 / u64::from(heavy_budget(m, p).max(1)), |g| u64::from(g) << 10)
}

/// Why a machine cannot take a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub why: String,
    /// It may take the run later, when another job ends: `--wait` waits for that. Not for a machine that
    /// is down or wants a login, unless it answered this run before, nor for one that lacks what the run needs.
    pub passes: bool,
    /// One word for `pud runs`: login, sandbox, connection (full), down, os, need, sessions-only, disk, load, budget or memory.
    pub kind: &'static str,
}

/// Why `m` cannot take one heavy command (`pud run`), or `None` when it can. No session starts, so
/// the session budget, claude and tmux do not matter. Linux only: its script needs flock and setsid,
/// and a Mac is not in the pool. What never changes is named before what may pass.
pub fn run_refusal(m: &Machine, probe: &Result<Probe, String>, needs: &[String]) -> Option<Refusal> {
    let never = |kind, why: String| Some(Refusal { why, passes: false, kind });
    let now = |kind, why: String| Some(Refusal { why, passes: true, kind });
    let p = match probe {
        Err(e) if e.starts_with("needs a login") => return never("login", e.clone()),
        Err(e) if e.starts_with(crate::ssh::SANDBOX) => return never("sandbox", e.clone()),
        Err(e) if e.starts_with(crate::ssh::FULL) => return now("connection", e.clone()),
        Err(e) => return never("down", e.clone()),
        Ok(p) => p,
    };
    if p.os != "Linux" {
        return never("os", "not Linux, which pud run needs".to_string());
    }
    let (budget, cap) = (heavy_budget(m, p), run_mem_mb(m, p));
    let mut tight = None;
    for n in needs {
        match amount(n, "mem:") {
            Some(gb) if p.mem_total_kb < gb << 20 => return never("need", format!("lacks {n}")),
            Some(gb) if cap != 0 && cap < gb << 10 => {
                return never("need", format!("caps a run at {:.1} GB, under {n}; run_mem_gb sets it", cap as f64 / 1024.0));
            }
            Some(_) if !meets(m, p, n) => tight = Some(format!("{n} is not free: {:.1} GB is", p.mem_avail_kb as f64 / 1_048_576.0)),
            None if !meets(m, p, n) => return never("need", format!("lacks {n}")),
            _ => {}
        }
    }
    if budget == 0 {
        return never("sessions-only", format!("full: {SESSIONS_ONLY}"));
    }
    // A disk seldom frees itself, so nobody waits for one, not even a run that already waited there for a slot.
    if let Some((free, floor)) = disk_floor(m, p) {
        let fix = format!("pud clean --all --on {} deletes the copies no run uses", m.name);
        return never("disk", format!("low disk: {free} GB free, under the {floor} GB a run needs; {fix}"));
    }
    if strain(p) == State::Critical {
        return now("load", format!("critical: {}", p.pressure()));
    }
    if heavy_spent(m, p) {
        return now("budget", format!("full: {}, heavy budget {budget}", heavy::summary(&p.heavy)));
    }
    if heavy::jobs(&p.heavy, None) + p.ahead >= budget {
        let runs = if p.ahead == 1 { "run waits" } else { "runs wait" };
        return now("budget", format!("full: {}, heavy budget {budget}, {} {runs} before this one", heavy::summary(&p.heavy), p.ahead));
    }
    let free = p.mem_avail_kb >> 10;
    if m.run_mem_gb.is_none() && free < RUN_MIN_MB.min(cap) {
        return now("memory", format!("{:.1} GB of memory is free, too little for a build", free as f64 / 1024.0));
    }
    tight.and_then(|why| now("memory", why))
}

/// Less free memory than this is too little for a run, unless `run_mem_gb` says how much one gets.
const RUN_MIN_MB: u64 = 2048;

/// The cap for a run that starts now: its share, and no more than is free, since the rest would only push
/// the machine into swap. A `run_mem_gb` is taken as it is.
pub fn run_cap_mb(m: &Machine, p: &Probe) -> u64 {
    let share = run_mem_mb(m, p);
    if m.run_mem_gb.is_some() { share } else { share.min((p.mem_avail_kb >> 10).max(1)) }
}

/// The most slots that may be held on `m` when a run takes one: those held now and the free ones. A heavy
/// job that holds none, such as a build started by hand, takes its share of the budget.
pub fn slots_max(m: &Machine, p: &Probe) -> u32 {
    p.slots + heavy_budget(m, p).saturating_sub(heavy::jobs(&p.heavy, None))
}

/// How much of a build `m` can do at once: the cores free now, no more than the share its open heavy
/// slots leave (a job that just started shows no load yet), and no more than one per GiB the run may use.
fn run_room(m: &Machine, p: &Probe) -> f64 {
    let (cores, budget) = (f64::from(p.cores), f64::from(heavy_budget(m, p).max(1)));
    let share = cores * (1.0 - f64::from(heavy::jobs(&p.heavy, None)) / budget);
    let free_gb = p.mem_avail_kb as f64 / 1_048_576.0;
    let gb = match run_mem_mb(m, p) {
        0 => free_gb,
        cap => free_gb.min(cap as f64 / 1024.0),
    };
    (cores - p.load).min(share).min(gb).max(0.0)
}

/// How much more room a machine counts for when it has the build files already.
const BUILT: f64 = 2.0;

/// `pick_run`'s sort key, lowest first.
type RunKey = (bool, bool, bool, bool, f64, f64);

/// Why this machine is no fallback for others that are only busy now: the owner's sessions live here, and short
/// of memory, or stalled for it, they are what gets killed. `--on` still runs it here, and so does a pool where no other can take it later.
fn spare(m: &Machine, probe: &Result<Probe, String>) -> Option<Refusal> {
    let p = probe.as_ref().ok().filter(|p| m.is_local() && (p.mem_used_pct() > MEM_WARN || p.stall.memory > STALL_MEM_WARN))?;
    let stalled = if p.stall.memory > STALL_MEM_WARN && p.worst_stall().0 != "memory" { format!(", {:.0}% on memory", p.stall.memory) } else { String::new() };
    let why = format!("{}{stalled}; the sessions here need it (--on {} runs it anyway)", p.pressure(), m.name);
    Some(Refusal { why, passes: true, kind: "memory" })
}

/// The machine for one heavy command, if any can take it, and why each of the others cannot.
///
/// Order: this machine last, and not at all when it is `spare`, since taking load off it is the point; then one that is
/// not at a `warn` level, one without a `disk_warning`, `prefer`, most `run_room`, and lowest load per core.
/// A machine that has `copy`'s build files (`Probe::built`) counts its room `BUILT` times: a build that starts
/// from them is far shorter, but not worth a machine with next to nothing free.
/// `away` marks machines that answered this run before and are waited for (none when empty).
pub fn pick_run(
    machines: &[Machine],
    probes: &[Result<Probe, String>],
    away: &[bool],
    needs: &[String],
    prefer: &[String],
    copy: Option<&str>,
) -> (Option<usize>, Vec<(String, Refusal)>) {
    let mut refused = vec![];
    let mut best: Option<(usize, RunKey)> = None;
    for (i, (m, probe)) in machines.iter().zip(probes).enumerate() {
        if let Some(mut r) = run_refusal(m, probe, needs) {
            r.passes |= away.get(i) == Some(&true);
            refused.push((m.name.clone(), r));
            continue;
        }
        let Ok(p) = probe else { continue };
        let key = (
            m.is_local(),
            strain(p) != State::Ok,
            disk_warning(m, p).is_some(),
            !prefer.contains(&m.name),
            -run_room(m, p) * if copy.is_some_and(|c| p.built.iter().any(|b| b == c)) { BUILT } else { 1.0 },
            p.load_per_core(),
        );
        if best.as_ref().is_none_or(|(_, b)| key.partial_cmp(b) == Some(std::cmp::Ordering::Less)) {
            best = Some((i, key));
        }
    }
    // This machine is last, so it is the best only when no other can take it now.
    if let Some((i, _)) = best
        && refused.iter().any(|(_, r)| r.passes)
        && let Some(r) = spare(&machines[i], &probes[i])
    {
        refused.push((machines[i].name.clone(), r));
        best = None;
    }
    (best.map(|(i, _)| i), refused)
}

pub fn state(m: &Machine, probe: &Result<Probe, String>) -> State {
    let Ok(p) = probe else { return State::Down };
    if !p.claude {
        return State::NoClaude;
    }
    if !p.tmux {
        return State::NoTmux;
    }
    match strain(p) {
        State::Critical => State::Critical,
        _ if p.pud_sessions >= budget(m, p) || working_spent(m, p) || usage_spent(p) => State::Full,
        st => st,
    }
}

/// The limit on sessions in a turn is reached (`limits`).
fn working_spent(m: &Machine, p: &Probe) -> bool {
    m.working.is_some_and(|n| limits::working(p) >= n)
}

/// The Claude usage limit leaves no new session (`usage`).
fn usage_spent(p: &Probe) -> bool {
    p.usage.is_some_and(|u| u.spent())
}

/// How loaded `p` is, whatever its budgets: `Ok`, `Warn` or `Critical`. `last` is its level before: it
/// leaves that one downwards only once it is well under the line, so that a machine sitting at a
/// line does not go back and forth.
pub fn level(p: &Probe, last: State) -> State {
    // With the slack it can only be held at the level it had, never raised.
    strain(p).max(strain_with(p, true).min(last))
}

/// How far under a line `level` goes back down: points of memory, and a share of the load and of a stall.
const LEVEL_MEM_SLACK: u32 = 5;
const LEVEL_LOAD_SLACK: f64 = 0.8;

/// Why `state` is what it is, in a few words.
pub fn reason(m: &Machine, probe: &Result<Probe, String>) -> String {
    let p = match probe {
        Err(e) => return e.clone(),
        Ok(p) => p,
    };
    match state(m, probe) {
        State::NoClaude => crate::ssh::missing(m, "claude"),
        State::NoTmux => crate::ssh::missing(m, "tmux"),
        State::Full if usage_spent(p) => p.usage.map(|u| format!("{}; no new session from {}%", u.why(), crate::usage::NONE_AT)).unwrap_or_default(),
        State::Full if working_spent(m, p) => format!("{} other sessions working, limit {}", limits::working(p), m.working.unwrap_or(0)),
        State::Full => format!("{} pud sessions, budget {}", p.pud_sessions, budget(m, p)),
        State::Critical | State::Warn => {
            p.pressure()
        }
        State::Ok => format!("{} of {} pud sessions", p.pud_sessions, budget(m, p)),
        State::Down => unreachable!(),
    }
}

/// "low disk: 9 GB free, under 15 GB" when `m` has less free than its `min_free_gb`.
pub fn disk_warning(m: &Machine, p: &Probe) -> Option<String> {
    let min = m.min_free_gb.unwrap_or(MIN_FREE_GB);
    let free = p.disk_free_kb?;
    (free < u64::from(min) << 20).then(|| format!("low disk: {} GB free, under {min} GB", free >> 20))
}

/// Says for `pud status` that files in `/tmp` hold a tenth of the memory or more. That is most of the way from `MEM_WARN` to
/// `MEM_CRITICAL`, enough to decide what the machine is still given; less is seldom what makes it full. It only
/// explains the percentage, which has them already (`Probe::tmp_kb`).
pub fn tmp_note(p: &Probe) -> Option<String> {
    let kb = p.tmp_kb.filter(|kb| kb.saturating_mul(10) >= p.mem_total_kb)?;
    Some(format!("/tmp is memory and holds {:.1} GB, counted in mem: remove only what you put there, other sessions use the rest", kb as f64 / 1_048_576.0))
}

/// The free disk of `m` where pud's copies are, and its floor for a run (GiB), when it is under that. `min_free_gb = 0` is
/// no floor.
fn disk_floor(m: &Machine, p: &Probe) -> Option<(u64, u32)> {
    let floor = m.min_free_gb.map_or(RUN_FREE_GB, |g| g.min(RUN_FREE_GB));
    p.cache_free_kb.or(p.disk_free_kb).filter(|free| *free < u64::from(floor) << 20).map(|free| (free >> 20, floor))
}

/// Says for `pud status` that `m` takes no runs for want of disk.
pub fn runs_refused(m: &Machine, p: &Probe) -> Option<String> {
    disk_floor(m, p).map(|(free, floor)| format!("pud runs refused: {free} GB free for them, under {floor} GB"))
}

/// The number in a need such as `mem:16` or `cores:8`.
fn amount(need: &str, kind: &str) -> Option<u64> {
    need.strip_prefix(kind)?.parse().ok()
}

/// Refuses a `mem:` or `cores:` need whose value is not a sensible number.
pub fn check_need(need: &str) -> Result<(), String> {
    for (kind, what) in [("mem:", "whole GB, such as mem:16"), ("cores:", "a number, such as cores:8")] {
        if need.starts_with(kind) && !amount(need, kind).is_some_and(|n| (1..=65536).contains(&n)) {
            return Err(format!("--needs {kind} takes {what}"));
        }
    }
    Ok(())
}

/// Whether `m` has what a need names: `linux`, `macos`, `arm64`, `x86_64`, `mem:<GB>` available now,
/// `cores:<n>` in all, or one of its tags.
/// `heavy` is met here; `pick` checks it against the heavy budget.
pub fn meets(m: &Machine, p: &Probe, need: &str) -> bool {
    match need {
        "heavy" => true,
        "linux" => p.os == "Linux",
        "macos" => p.os == "Darwin",
        "arm64" | "aarch64" => matches!(p.arch.as_str(), "arm64" | "aarch64"),
        "x86_64" | "amd64" => p.arch == "x86_64",
        _ => match (amount(need, "mem:"), amount(need, "cores:")) {
            (Some(gb), _) => p.mem_avail_kb >= gb << 20,
            (_, Some(n)) => u64::from(p.cores) >= n,
            _ => m.tags.iter().any(|t| t == need),
        },
    }
}

/// `pick`'s sort key, lowest first.
type Key = (bool, bool, bool, f64, f64, f64);

/// The index of the machine a new session should go to, or each machine's reason for refusing.
///
/// The need `heavy` (work that builds or runs a browser) uses `heavy_state`, so a machine whose heavy
/// budget is spent is skipped, and sorts by heavy jobs per heavy budget after `prefer`.
///
/// Order: an `ok` machine before a `warn` one, then one without a `disk_warning`, then `prefer`, then fewest pud sessions per core, then
/// lowest load per core.
pub fn pick(
    machines: &[Machine],
    probes: &[Result<Probe, String>],
    needs: &[String],
    prefer: &[String],
) -> Result<usize, Vec<(String, String)>> {
    let mut refused = Vec::new();
    let heavy = needs.iter().any(|n| n == "heavy");
    // warn, low disk, not preferred, heavy jobs per heavy budget, pud sessions per core, load per core
    let mut best: Option<(usize, Key)> = None;
    for (i, (m, probe)) in machines.iter().zip(probes).enumerate() {
        let st = if heavy { heavy_state(m, probe) } else { state(m, probe) };
        if !st.takes_work() {
            let why = if heavy { heavy_reason(m, probe) } else { reason(m, probe) };
            refused.push((m.name.clone(), format!("{}: {why}", st.word())));
            continue;
        }
        let p = probe.as_ref().expect("a machine that takes work was probed");
        if let Some(n) = needs.iter().find(|n| !n.starts_with("mem:") && !meets(m, p, n)) {
            refused.push((m.name.clone(), format!("lacks {n}")));
            continue;
        }
        // Also for `mem:<GB>`, which `meets` compares with the memory free now.
        if let Err(why) = one_more(m, p, heavy, needs) {
            refused.push((m.name.clone(), format!("full: {why}")));
            continue;
        }
        let key = (
            st == State::Warn,
            disk_warning(m, p).is_some(),
            !prefer.iter().any(|x| x == &m.name),
            if heavy { heavy::jobs(&p.heavy, None) as f64 / heavy_budget(m, p) as f64 } else { 0.0 },
            p.pud_sessions as f64 / p.cores.max(1) as f64,
            p.load_per_core(),
        );
        if best.as_ref().is_none_or(|(_, b)| key.partial_cmp(b) == Some(std::cmp::Ordering::Less)) {
            best = Some((i, key));
        }
    }
    best.map(|(i, _)| i).ok_or(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(name: &str, budget: Option<u32>, tags: &[&str]) -> Machine {
        Machine {
            name: name.into(),
            ssh: Some(name.into()),
            budget,
            heavy: None,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            claude_dirs: None,
            manual_login: false,
            min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None,
        }
    }

    #[test]
    fn a_run_minds_memory_and_heavy_jobs_but_not_sessions_or_claude() {
        let mut m = machine("srv", Some(0), &[]);
        let mut p = probe(8, 0.1, 10, 3).unwrap();
        (p.claude, p.tmux) = (false, false);
        assert_eq!(run_refusal(&m, &Ok(p), &[]), None);
        let r = run_refusal(&m, &probe(8, 0.1, 95, 0), &[]).unwrap();
        assert!(r.why.starts_with("critical: memory 95%") && r.passes);
        assert_eq!(run_refusal(&m, &Err("unreachable".into()), &[]).unwrap(), Refusal { why: "unreachable".into(), passes: false, kind: "down" });
        assert!(run_refusal(&m, &Err(format!("{}: x", crate::ssh::FULL)), &[]).unwrap().passes, "a full connection has room again");
        // A budget of 0 is a choice, not a queue.
        m.heavy = Some(0);
        assert!(!run_refusal(&m, &probe(8, 0.1, 10, 0), &[]).unwrap().passes);
    }

    #[test]
    fn a_nearly_spent_5_hour_usage_refuses_sessions_but_no_run_and_no_other_account() {
        let used = |pct, spare: u64| {
            let w = |pct| Some(crate::usage::Window { pct, resets: 4000 });
            probe(8, 0.1, 100 - spare, 0).map(|p| Probe { usage: Some(crate::usage::Usage { five: w(pct), week: w(100), at: 0, now: 400 }), ..p })
        };
        let pool = [machine("a", None, &[]), machine("b", None, &[])];
        assert_eq!(state(&pool[0], &used(89, 80)), State::Ok, "the week refuses nothing");
        assert_eq!((state(&pool[0], &used(90, 80)), reason(&pool[0], &used(90, 80)).as_str()), (State::Full, "5-hour usage 90%, resets in 1h00m; no new session from 90%"));
        assert_eq!(run_refusal(&pool[0], &used(100, 80), &[]), None);
        assert_eq!(pick(&pool, &[used(95, 80), probe(8, 0.5, 60, 3)], &[], &[]), Ok(1));
        for needs in [&[][..], &["heavy".to_string()]] {
            let refused = pick(&pool, &[used(95, 80), used(90, 80)], needs, &[]).unwrap_err();
            assert!(refused.len() == 2 && refused.iter().all(|r| r.1.starts_with("full: 5-hour usage 9")), "{refused:?}");
        }
    }

    #[test]
    fn a_run_needs_memory_and_cores_and_waits_only_for_what_can_come() {
        // 15.3 GiB in all, a cap of 11.4.
        let mut m = machine("srv", None, &[]);
        let of = |m: &Machine, used, need: &str| run_refusal(m, &probe(8, 0.1, used, 0), &[need.to_string()]).map(|r| (r.why, r.passes));
        assert_eq!(of(&m, 10, "cores:8"), None);
        assert_eq!(of(&m, 10, "cores:9"), Some(("lacks cores:9".into(), false)));
        assert_eq!(of(&m, 10, "mem:11"), None);
        assert_eq!(of(&m, 10, "mem:16"), Some(("lacks mem:16".into(), false)));
        assert_eq!(of(&m, 10, "mem:12"), Some(("caps a run at 11.4 GB, under mem:12; run_mem_gb sets it".into(), false)));
        assert_eq!(of(&m, 60, "mem:11"), Some(("mem:11 is not free: 6.1 GB is".into(), true)));
        m.run_mem_gb = Some(0);
        assert_eq!(of(&m, 10, "mem:12"), None);
        assert!(check_need("gpu").is_ok() && check_need("mem:16").is_ok());
        for bad in ["mem:", "mem:lots", "mem:0", "cores:-1", "mem:99999999999999999"] {
            assert!(check_need(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_goes_to_the_better_hardware_even_when_it_is_busier() {
        let pool = [machine("small", None, &[]), machine("big", None, &[])];
        let big = |load, jobs| {
            let mut p = probe(16, load, 10, 0).unwrap();
            (p.mem_total_kb, p.mem_avail_kb) = (64_000_000, 50_000_000);
            p.heavy = heavy::count(&heavy::list(&["1 0 5 cargo build"][..jobs], &[]));
            Ok(p)
        };
        let pick = |b| pick_run(&pool, &[probe(4, 0.0, 10, 0), b], &[], &[], &[], None).0;
        assert_eq!(pick(big(6.0, 0)), Some(1));
        // One job of its two slots, no load yet: half of it is still more than the small one.
        assert_eq!(pick(big(0.0, 1)), Some(1));
        assert_eq!(pick(big(14.0, 1)), Some(0));
    }

    #[test]
    fn a_run_goes_back_to_its_build_files_unless_that_machine_is_much_busier() {
        let pool = [machine("a", None, &[]), machine("b", None, &[])];
        let pick = |load_a, copy| {
            let mut a = probe(8, load_a, 10, 0).unwrap();
            a.built = vec!["pud-1-jail".into()];
            pick_run(&pool, &[Ok(a), probe(8, 0.0, 10, 0)], &[], &[], &[], copy).0
        };
        assert_eq!(pick(2.0, None), Some(1));
        assert_eq!(pick(2.0, Some("pud-1-jail")), Some(0));
        assert_eq!(pick(2.0, Some("pud-1")), Some(1), "another copy's files do not help");
        assert_eq!(pick(7.0, Some("pud-1-jail")), Some(1));
    }

    #[test]
    fn a_run_waits_for_those_before_it_but_not_when_there_is_a_slot_for_all() {
        let m = Machine { heavy: Some(2), ..machine("m", None, &[]) };
        let with = |jobs: usize, slots, ahead| {
            let mut p = probe(16, 0.0, 10, 0).unwrap();
            p.heavy = heavy::count(&heavy::list(&["1 0 5 cargo build", "2 0 5 cargo build"][..jobs], &[]));
            (p.slots, p.ahead) = (slots, ahead);
            p
        };
        let why = |p: Probe| run_refusal(&m, &Ok(p), &[]).map(|r| (r.kind, r.passes, r.why));
        assert_eq!(why(with(0, 0, 1)), None);
        assert_eq!(why(with(1, 1, 1)), Some(("budget", true, "full: 1 build, heavy budget 2, 1 run waits before this one".into())));
        assert_eq!(why(with(1, 1, 0)), None);
        // Its slot or not, a build takes one of the two.
        assert_eq!((slots_max(&m, &with(1, 1, 0)), slots_max(&m, &with(1, 0, 0)), slots_max(&m, &with(2, 0, 0))), (2, 1, 0));
    }

    #[test]
    fn a_run_does_not_fall_back_to_this_machine_when_it_is_short_of_memory() {
        let pool = [Machine { ssh: None, ..machine("here", None, &[]) }, machine("far", None, &[])];
        let busy = probe(8, 9.0, 95, 0);
        let pick = |used, far: &Result<Probe, String>| pick_run(&pool, &[probe(8, 0.1, used, 0), far.clone()], &[], &[], &[], None);
        assert_eq!(pick(80, &busy).0, Some(0));
        let (none, refused) = pick(85, &busy);
        assert!(none.is_none() && refused[1].1.passes && refused[1].1.why.contains("--on here"), "{refused:?}");
        assert_eq!(pick(85, &Err("down".into())).0, Some(0), "waiting would not help");
        let lost = |used| pick_run(&pool, &[probe(8, 0.1, used, 0), Err("needs a login".into())], &[false, true], &[], &[], None).0;
        assert_eq!((lost(80), lost(85)), (Some(0), None), "it answered before, so it is waited for like a busy one");
        assert_eq!(pick_run(&pool[..1], &[probe(8, 0.1, 85, 0)], &[], &[], &[], None).0, Some(0), "asked for by name");
    }

    #[test]
    fn a_run_gets_its_share_of_memory() {
        let mut m = machine("srv", None, &[]);
        let p = probe(8, 0.1, 10, 0).unwrap();
        assert_eq!(run_mem_mb(&m, &p), 11718);
        m.heavy = Some(2);
        assert_eq!(run_mem_mb(&m, &p), 5859);
        let tight = probe(8, 0.1, 75, 0).unwrap();
        assert_eq!((run_cap_mb(&m, &p), run_cap_mb(&m, &tight)), (5859, 3906));
        // Not critical yet, but a build would only be killed there.
        let full = probe(8, 0.1, 90, 0);
        assert!(run_refusal(&m, &full, &[]).is_some_and(|r| r.passes && r.kind == "memory"));
        m.run_mem_gb = Some(12);
        assert!(run_refusal(&m, &full, &[]).is_none());
        assert_eq!(run_cap_mb(&m, &tight), 12288);
        m.run_mem_gb = Some(3);
        assert_eq!(run_mem_mb(&m, &p), 3072);
        m.run_mem_gb = Some(0);
        assert_eq!(run_mem_mb(&m, &p), 0);
    }

    #[test]
    fn a_run_goes_elsewhere_first_and_never_to_a_mac() {
        let (mut here, a, b, mac) = (machine("here", None, &[]), machine("a", None, &["gpu"]), machine("b", None, &[]), machine("mac", None, &[]));
        here.ssh = None;
        let pool = [here, mac, a, b];
        let mut on_mac = probe(8, 0.0, 10, 0).unwrap();
        on_mac.os = "Darwin".into();
        let probes = |a, b| [probe(8, 0.0, 10, 0), Ok(on_mac.clone()), a, b];
        let pick = |p: &[Result<Probe, String>], needs: &[String], prefer: &[String]| pick_run(&pool, p, &[], needs, prefer, None).0.map(|i| pool[i].name.clone());
        let both = probes(probe(8, 0.8, 10, 0), probe(8, 0.1, 10, 0));
        assert_eq!(pick(&both, &[], &[]).as_deref(), Some("b"));
        assert_eq!(pick(&both, &[], &["a".into()]).as_deref(), Some("a"));
        assert_eq!(pick(&both, &["gpu".into()], &[]).as_deref(), Some("a"));
        assert_eq!(pick(&both, &["tpu".into()], &[]), None);
        // A busy machine elsewhere still comes before an idle one here.
        assert_eq!(pick(&probes(Err("down".into()), probe(8, 10.0, 85, 0)), &[], &[]).as_deref(), Some("b"));
        let (i, refused) = pick_run(&pool, &probes(Err("down".into()), Err("down".into())), &[], &[], &[], None);
        assert_eq!((i, refused.len()), (Some(0), 3));
    }

    fn probe(cores: u32, load: f64, used_pct: u64, sessions: u32) -> Result<Probe, String> {
        Ok(Probe {
            os: "Linux".into(),
            arch: "x86_64".into(),
            cores,
            load,
            mem_total_kb: 16_000_000,
            mem_avail_kb: 16_000_000 * (100 - used_pct) / 100,
            swap_used_kb: 0,
            zram_kb: 0,
            tmp_kb: None,
            stall: Default::default(),
            disk_free_kb: None,
            cache_free_kb: None,
            sessions: sessions + 5, // the owner's own sessions never count
            pud_sessions: sessions,
            claude: true,
            tmux: true,
            linger: None,
            tasks: vec![],
            list: vec![],
            others: vec![],
            heavy: vec![],
            own_heavy: None, unasked: 0, heavy_jobs: vec![],
            tmux_pid: None,
            session_kb: vec![],
            open_browsers: vec![],
            copies_kb: None,
            past: None, readings: vec![], usage_dir: None, usage: None,
            cargo_slots: vec![],
            slots: 0,
            tickets: vec![],
            ahead: 0,
            built: vec![],
            kids: vec![],
            subs: vec![],
            subs_running: vec![],
        })
    }

    fn builds(p: Result<Probe, String>, n: u32) -> Result<Probe, String> {
        let job = heavy::Count { class: heavy::Class::Build, name: "cargo", jobs: n, rss_kb: 1 };
        p.map(|p| Probe { heavy: vec![job], ..p })
    }

    #[test]
    fn a_machine_with_heavy_0_takes_sessions_and_nothing_heavy() {
        let (m, p) = (Machine { heavy: Some(0), ..machine("mini", None, &[]) }, probe(8, 0.1, 20, 0));
        assert_eq!(pick(std::slice::from_ref(&m), std::slice::from_ref(&p), &[], &[]), Ok(0));
        let why = pick(std::slice::from_ref(&m), std::slice::from_ref(&p), &["heavy".into()], &[]).unwrap_err();
        assert_eq!(why[0].1, format!("full: {SESSIONS_ONLY}"));
        let r = run_refusal(&m, &p, &[]).unwrap();
        assert!(r.why.contains("sessions only") && !r.passes, "waiting would not help");
    }

    #[test]
    fn a_level_goes_up_at_once_and_down_only_well_under_the_line() {
        let l = |load, mem, last| level(&probe(10, load, mem, 0).unwrap(), last);
        assert_eq!(l(9.0, 50, State::Ok), State::Ok);
        assert_eq!(l(11.0, 50, State::Ok), State::Warn);
        assert_eq!(l(1.0, 95, State::Ok), State::Critical);
        assert_eq!(l(9.0, 50, State::Warn), State::Warn, "just under the line");
        assert_eq!(l(7.0, 50, State::Warn), State::Ok);
        assert_eq!(l(18.0, 50, State::Critical), State::Critical);
        assert_eq!(l(15.0, 50, State::Critical), State::Warn);
        assert_eq!(l(2.0, 77, State::Critical), State::Warn);
        assert_eq!(l(2.0, 50, State::Critical), State::Ok);
    }

    #[test]
    fn a_machine_that_stalls_is_strained_whatever_its_percentages() {
        let m = machine("a", Some(9), &[]);
        let at = |used, memory, cpu, io| Ok(Probe { swap_used_kb: 1000, stall: crate::probe::Stall { memory, cpu, io }, ..probe(8, 0.1, used, 0).unwrap() });
        let with = |memory, cpu, io| at(40, memory, cpu, io);
        assert_eq!(state(&m, &with(4.0, 50.0, 30.0)), State::Ok);
        for p in [with(6.0, 0.0, 0.0), with(0.0, 70.0, 0.0), with(0.0, 0.0, 50.0), with(0.0, 100.0, 100.0)] {
            assert_eq!(state(&m, &p), State::Warn);
            assert_eq!(run_refusal(&m, &p, &[]), None);
        }
        // A capped build that thrashes, on a machine with room, some of it old pages in swap.
        assert_eq!((state(&m, &with(90.0, 0.0, 0.0)), run_refusal(&m, &with(90.0, 0.0, 0.0), &[])), (State::Warn, None));
        let bad = at(84, 30.0, 0.0, 0.0);
        assert_eq!((state(&m, &bad), reason(&m, &bad)), (State::Critical, "memory 84% used with swap, load 0.01 per core, stalled 30% on memory".into()));
        assert!(run_refusal(&m, &bad, &[]).is_some_and(|r| r.kind == "load" && r.passes));
        assert_eq!(level(&at(84, 21.0, 0.0, 0.0).unwrap(), State::Critical), State::Critical);
        assert_eq!(level(&with(21.0, 0.0, 0.0).unwrap(), State::Critical), State::Warn);
        assert_eq!(level(&with(3.0, 0.0, 0.0).unwrap(), State::Warn), State::Ok);
    }

    #[test]
    fn default_heavy_budget_is_one_under_32_gb() {
        let m = machine("a", None, &[]);
        let laptop = Probe { mem_total_kb: 14_000_000, ..probe(12, 0.0, 0, 0).unwrap() };
        assert_eq!(heavy_budget(&m, &laptop), 1);
        let server = Probe { mem_total_kb: 64 * 1024 * 1024, ..probe(32, 0.0, 0, 0).unwrap() };
        assert_eq!(heavy_budget(&m, &server), 4);
        let small_box = Probe { mem_total_kb: 33_000_000, ..probe(4, 0.0, 0, 0).unwrap() };
        assert_eq!(heavy_budget(&m, &small_box), 1);
        assert_eq!(heavy_budget(&Machine { heavy: Some(3), ..m }, &laptop), 3);
    }

    #[test]
    fn a_spent_heavy_budget_fills_the_machine_for_heavy_work_only() {
        let m = machine("a", Some(4), &[]);
        let p = builds(probe(8, 1.0, 50, 0), 2);
        assert_eq!(state(&m, &p), State::Ok);
        assert_eq!(heavy_state(&m, &p), State::Full);
        assert_eq!(heavy_reason(&m, &p), "2 builds, heavy budget 1");
        let calm = probe(8, 1.0, 50, 1);
        assert_eq!(heavy_state(&m, &calm), State::Ok);
        assert_eq!(heavy_reason(&m, &calm), "1 of 4 pud sessions; no heavy jobs, heavy budget 1");
        // Worse states win over heavy.
        assert_eq!(heavy_state(&m, &builds(probe(8, 1.0, 95, 0), 2)), State::Critical);
        assert_eq!(heavy_state(&m, &Err("timed out".into())), State::Down);
    }

    #[test]
    fn a_budget_that_alone_refuses_is_said() {
        let m = machine("a", None, &[]);
        let says = |m: &Machine, p: Result<Probe, String>| budget_alone(m, &p, &[]);
        let big = |used: u64, load: f64, n: u32| builds(probe(16, load, used, 0), n).map(|p| Probe { mem_total_kb: 32 << 20, mem_avail_kb: (32 << 20) * (100 - used) / 100, ..p });
        let line = says(&m, big(28, 8.0, 2)).unwrap();
        assert!(line.contains("memory 28%, load 0.50 per core") && line.contains("raise heavy"), "{line}");
        assert_eq!(says(&m, big(28, 8.0, 1)), None, "a slot is free");
        assert_eq!(says(&m, big(28, 40.0, 2)), None, "load");
        assert_eq!(says(&m, big(80, 8.0, 2)), None, "memory");
        let with = |need: &str| budget_alone(&m, &big(28, 8.0, 2), &[need.to_string()]);
        assert!(with("mem:4").is_some());
        assert_eq!((with("gpu"), with("mem:11"), with("mem:30")), (None, None, None), "refused with a higher budget too");
        assert_eq!(says(&m, builds(probe(8, 1.0, 60, 0), 1)), None, "too little is free for one more");
        assert_eq!(says(&Machine { heavy: Some(0), ..m }, big(28, 8.0, 2)), None, "the owner's choice");
    }

    #[test]
    fn heavy_work_goes_where_the_heavy_budget_has_room() {
        let ms = vec![machine("laptop", None, &[]), machine("server", None, &[])];
        // 64 GiB, at the same share used.
        let server = |p: Result<Probe, String>| p.map(|p| Probe { mem_total_kb: 64 << 20, mem_avail_kb: p.mem_avail_kb * 4, ..p });
        let ps = vec![builds(probe(12, 0.1, 10, 0), 1), builds(server(probe(32, 1.5, 40, 3)), 3)];
        // Ordinary work: the laptop is calmer.
        assert_eq!(pick(&ms, &ps, &[], &[]), Ok(0));
        // Heavy work: the laptop's one heavy slot is taken; the server has 1 of 4 left.
        assert_eq!(pick(&ms, &ps, &["heavy".into()], &[]), Ok(1));
        let full = vec![ps[0].clone(), builds(server(probe(32, 1.5, 40, 3)), 4)];
        let err = pick(&ms, &full, &["heavy".into()], &[]).unwrap_err();
        assert_eq!(err[0], ("laptop".to_string(), "full: 1 build, heavy budget 1".to_string()));
        assert_eq!(err[1], ("server".to_string(), "full: 4 builds, heavy budget 4".to_string()));
        // Among machines with room, fewer heavy jobs per heavy budget first.
        let two = vec![builds(server(probe(32, 0.1, 10, 0)), 3), builds(server(probe(32, 1.5, 40, 3)), 1)];
        assert_eq!(pick(&ms, &two, &["heavy".into()], &[]), Ok(1));
    }

    #[test]
    fn default_budget_is_bound_by_memory_too() {
        let m = machine("laptop", None, &[]);
        // 12 cores would allow 9; 14 GB allows 6.
        let p = Probe { mem_total_kb: 14_000_000, ..probe(12, 0.0, 0, 0).unwrap() };
        assert_eq!(budget(&m, &p), 6);
        let tiny = Probe { mem_total_kb: 1_000_000, ..probe(1, 0.0, 0, 0).unwrap() };
        assert_eq!(budget(&m, &tiny), 1);
    }

    #[test]
    fn states() {
        let m = machine("a", Some(2), &[]);
        assert_eq!(state(&m, &probe(8, 1.0, 50, 0)), State::Ok);
        assert_eq!(state(&m, &probe(8, 1.0, 85, 0)), State::Warn);
        assert_eq!(state(&m, &probe(8, 1.0, 50, 2)), State::Full);
        // Five other sessions, none pud's: still room.
        assert_eq!(state(&m, &probe(8, 1.0, 50, 1)), State::Ok);
        assert_eq!(state(&m, &probe(8, 1.0, 95, 0)), State::Critical);
        assert_eq!(state(&m, &probe(2, 5.0, 10, 0)), State::Critical);
        assert_eq!(state(&m, &Err("timed out".into())), State::Down);
    }

    #[test]
    fn picks_the_roomiest_and_says_why_others_were_skipped() {
        let ms = vec![machine("laptop", Some(1), &["local"]), machine("desktop", None, &[]), machine("server", None, &[])];
        let ps = vec![probe(12, 1.0, 50, 1), probe(16, 2.0, 40, 2), probe(32, 2.0, 30, 2)];
        assert_eq!(pick(&ms, &ps, &[], &[]), Ok(2));
        assert_eq!(pick(&ms, &ps, &[], &["desktop".into()]), Ok(1));
        let err = pick(&ms, &ps, &["local".into()], &[]).unwrap_err();
        assert_eq!(err[0], ("laptop".to_string(), "full: 1 pud sessions, budget 1".to_string()));
        assert_eq!(err[1], ("desktop".to_string(), "lacks local".to_string()));
    }

    #[test]
    fn a_run_is_refused_under_the_disk_floor_and_not_waited_for() {
        let free = |mb: u64| probe(8, 0.1, 10, 0).map(|p| Probe { disk_free_kb: Some(mb << 10), ..p });
        let set = |g| Machine { min_free_gb: g, ..machine("srv", None, &[]) };
        let why = |g, mb| run_refusal(&set(g), &free(mb), &[]);
        let r = why(None, 4 << 10).unwrap();
        assert_eq!((r.kind, r.passes), ("disk", false));
        assert_eq!(r.why, "low disk: 4 GB free, under the 10 GB a run needs; pud clean --all --on srv deletes the copies no run uses");
        // Between the two lines it only warns, whatever the higher one is.
        assert_eq!((why(None, 10 << 10), why(Some(40), 10 << 10)), (None, None));
        assert!(disk_warning(&set(None), free(10 << 10).as_ref().unwrap()).is_some());
        assert!(why(None, (10 << 10) - 1).is_some() && why(Some(40), 9 << 10).is_some());
        // A lower min_free_gb lowers the floor, and 0 is never. Unknown is not low.
        assert!(why(Some(3), 3 << 10).is_none() && why(Some(3), 2 << 10).unwrap().why.contains("under the 3 GB"));
        assert_eq!((why(Some(0), 0), run_refusal(&set(None), &probe(8, 0.1, 10, 0), &[])), (None, None));
        // Another machine takes it, this one too, and none is waited for.
        let pool = [Machine { ssh: None, ..machine("here", None, &[]) }, machine("far", None, &[])];
        let pick = |here, far| pick_run(&pool, &[here, far], &[], &[], &[], None);
        assert_eq!(pick(free(90 << 10), free(1 << 10)).0, Some(0));
        assert_eq!(pick(free(1 << 10), free(90 << 10)).0, Some(1));
        let (none, refused) = pick(free(1 << 10), free(1 << 10));
        assert!(none.is_none() && refused.iter().all(|(_, r)| r.kind == "disk" && !r.passes), "{refused:?}");
    }

    #[test]
    fn what_tmp_holds_is_said_from_a_tenth_of_the_memory() {
        let note = |kb| tmp_note(&Probe { tmp_kb: kb, ..probe(8, 1.0, 50, 0).unwrap() });
        assert_eq!(note(Some(6_081_741)).as_deref(), Some("/tmp is memory and holds 5.8 GB, counted in mem: remove only what you put there, other sessions use the rest"));
        assert!(note(Some(1_600_000)).is_some() && note(Some(u64::MAX)).is_some() && note(Some(1_599_999)).is_none() && note(None).is_none());
    }

    #[test]
    fn low_disk_warns_and_sorts_later_but_never_refuses_a_session() {
        let free = |gb: u64| probe(8, 1.0, 50, 0).map(|p| Probe { disk_free_kb: Some(gb << 20), ..p });
        let ms = vec![machine("tight", None, &[]), machine("roomy", None, &[])];
        let low = free(9);
        assert_eq!(disk_warning(&ms[0], low.as_ref().unwrap()).as_deref(), Some("low disk: 9 GB free, under 15 GB"));
        assert_eq!(state(&ms[0], &low), State::Ok);
        assert_eq!(disk_warning(&ms[0], free(15).as_ref().unwrap()), None);
        // Unknown is not low, and min_free_gb moves the line or turns it off.
        assert_eq!(disk_warning(&ms[0], probe(8, 1.0, 50, 0).as_ref().unwrap()), None);
        let set = |g| Machine { min_free_gb: Some(g), ..machine("a", None, &[]) };
        assert_eq!(disk_warning(&set(0), free(0).as_ref().unwrap()), None);
        assert!(disk_warning(&set(40), free(39).as_ref().unwrap()).is_some());
        assert_eq!(pick(&ms, &[free(9), free(90)], &[], &["tight".into()]), Ok(1));
        assert_eq!(pick(&ms[..1], &[free(9)], &[], &[]), Ok(0));
    }

    #[test]
    fn one_more_must_fit_with_what_is_in_swap_counted() {
        // 15.3 GiB, so a session is 6% and a build 13%.
        let at = |used, heavy, needs: &[&str]| one_more(&machine("m", None, &[]), &probe(12, 0.1, used, 0).unwrap(), heavy, &needs.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(at(50, false, &[]), Ok("7.6 GB of memory is free, a session takes about 1.0 GB".into()));
        assert!(at(86, false, &[]).is_ok() && at(88, false, &[]).is_err());
        assert_eq!(at(85, true, &[]), Err("2.3 GB of memory is free, a build takes at least 2.0 GB: that makes 98% used, over the limit of 92%".into()));
        assert!(at(70, true, &["mem:4"]).unwrap_err().contains("this one is said to take 4.0 GB"));
        assert!(at(50, true, &["mem:4", "gpu"]).is_ok());
        // The laptop on the night it ran out: half of it available, and 6.4 GB in swap.
        let mut p = probe(12, 0.1, 50, 0).unwrap();
        p.swap_used_kb = 6_700_000;
        let why = one_more(&machine("m", None, &[]), &p, false, &[]).unwrap_err();
        assert!(why.starts_with("1.2 GB of memory would be free with swap back in it, a session"), "{why}");
        let ms = [machine("laptop", None, &[])];
        let refused = pick(&ms, &[probe(12, 0.1, 88, 0)], &[], &[]).unwrap_err();
        assert!(refused[0].1.starts_with("full: 1.8 GB of memory is free, a session"), "{refused:?}");
        assert_eq!(pick(&ms, &[probe(12, 0.1, 84, 0)], &[], &[]), Ok(0), "busy, but it fits");
        assert!(pick(&ms, &[probe(12, 0.1, 50, 0)], &["mem:9".into()], &[]).unwrap_err()[0].1.contains("said to take 9.0 GB"));
        // What work here took before raises the guess and never lowers it.
        let seen = |mb| Some(crate::cost::Seen { mb, text: "a cargo run of x took it".into() });
        let known = |mb| Probe { past: Some(crate::cost::Past { repo: "x".into(), session: None, build: seen(mb) }), ..probe(12, 0.1, 70, 0).unwrap() };
        let m = machine("m", None, &[]);
        assert_eq!(one_more(&m, &known(900), true, &[]), Ok("4.6 GB of memory is free, a build takes at least 2.0 GB (a cargo run of x took it)".into()));
        assert!(one_more(&m, &known(4096), true, &[]).unwrap_err().contains("by what was seen one takes 4.0 GB (a cargo run of x took it): that makes"));
        assert!(one_more(&m, &known(4096), true, &[]).unwrap_err().ends_with("say so with --needs mem:<GB>"));
        let tight = Machine { run_mem_gb: Some(3), ..machine("tight", None, &[]) };
        assert!(one_more(&tight, &known(12_000), true, &[]).unwrap().contains("one takes 3.0 GB"), "a run there is held to its cap");
        assert!(one_more(&m, &known(4096), false, &[]).unwrap().ends_with("a session takes about 1.0 GB (no history of a session in x)"));
        assert!(one_more(&m, &known(4096), true, &["mem:1".into()]).unwrap().ends_with("said to take 1.0 GB"));
        // A small machine whose runs are capped lower takes a build of that size, as pud run does.
        let small = Machine { run_mem_gb: Some(1), ..machine("small", None, &[]) };
        assert!(one_more(&small, &probe(12, 0.1, 84, 0).unwrap(), true, &[]).unwrap().ends_with("a build takes at least 1.0 GB"));
    }

    #[test]
    fn a_warn_machine_comes_after_every_ok_one() {
        let ms = vec![machine("busy", None, &[]), machine("calm", None, &[])];
        let ps = vec![probe(32, 0.0, 85, 0), probe(4, 2.0, 10, 1)];
        assert_eq!(pick(&ms, &ps, &[], &["busy".into()]), Ok(1));
    }
}
