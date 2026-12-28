//! The pool's machines, from `$XDG_CONFIG_HOME/pud/machines.toml`.
//!
//! A TOML subset, hand-written: `[[machine]]` tables whose keys take a string, an integer or an
//! array of strings, and one optional `[ntfy]` table for `pud watch`. A missing file means a pool
//! of one: this machine.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub name: String,
    /// SSH destination; `None` is this machine.
    pub ssh: Option<String>,
    /// Most agent sessions it may run; `None` takes the default from its size.
    pub budget: Option<u32>,
    /// Most heavy jobs (automated browsers and builds) at once; `None` takes the default from its size.
    pub heavy: Option<u32>,
    /// Extra capabilities a `--needs` can ask for, such as `local` or `gpu`.
    pub tags: Vec<String>,
    /// Claude config dirs whose `sessions/` pud reads there, `~/` for that machine's home.
    /// `None` is the default: `~/.claude` (or `$CLAUDE_CONFIG_DIR`) and claudejail's home,
    /// `~/.local/state/claude-home/.claude` (or `$CLAUDEJAIL_HOME`, `$XDG_STATE_HOME`), as
    /// that machine's shell sees them.
    pub claude_dirs: Option<Vec<String>>,
    /// `login = "manual"`: logging in needs the owner (a hardware key's touch), so pud only rides a
    /// connection that `pud login` opened and never starts one.
    pub manual_login: bool,
    /// Free disk (GiB, where `$HOME` is) under which pud warns; `None` is `place::MIN_FREE_GB`, 0 never warns.
    /// Under it, or under `place::RUN_FREE_GB` when that is lower, no run is let in either.
    pub min_free_gb: Option<u32>,
    /// Memory (GiB) one `pud run` may use there; `None` is `place::run_cap_mb`'s share, 0 is no cap.
    pub run_mem_gb: Option<u32>,
    /// Disk (GB) pud's copies may use there in all; the least recently used go first. 0: no cap.
    pub run_disk_gb: Option<u32>,
    /// Hosts a jailed `pud run` may reach there besides `jail::REGISTRIES`.
    pub run_hosts: Vec<String>,
    /// Git hosts of the owner's that `pud facts` may try from there, besides the public ones and ssh aliases.
    pub git_hosts: Vec<String>,
    /// Folders on the PATH of every command pud runs there, before the login shell's own; `~/` for that machine's
    /// home. A shell that ssh starts for one command reads no profile, so what the owner's own login finds may be missing.
    /// Jailed runs mount those under `~` read-only, so a jail can read everything in them.
    pub path: Vec<String>,
    /// Most sessions in a turn at once, most subagents of one session, and most builds outside `pud run`'s slots
    /// (`limits`); `None` is no number.
    pub working: Option<u32>,
    pub agents: Option<u32>,
    pub quick: Option<u32>,
    /// Memory (GiB) and cores that all sessions pud starts there may use together; `None` is `slice::limits`' share, 0 is no limit.
    pub sessions_mem_gb: Option<u32>,
    pub sessions_cores: Option<u32>,
}

impl Machine {
    /// One with nothing set but its name.
    fn named(name: &str) -> Machine {
        Machine { name: name.to_string(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }
    }

    pub fn is_local(&self) -> bool {
        self.ssh.is_none()
    }

    /// Shell that sets `PUD_CLAUDE_DIRS`, one dir per line, for the probe and the send gate. The
    /// default keeps a `PUD_CLAUDE_DIRS` already in the environment (tests set it).
    pub fn dirs_sh(&self) -> String {
        let Some(dirs) = &self.claude_dirs else {
            return "[ -n \"${PUD_CLAUDE_DIRS+x}\" ] || PUD_CLAUDE_DIRS=\"${CLAUDE_CONFIG_DIR:-$HOME/.claude}\n\
                    ${CLAUDEJAIL_HOME:-${XDG_STATE_HOME:-$HOME/.local/state}/claude-home}/.claude\"\n"
                .to_string();
        };
        let words: Vec<String> = dirs
            .iter()
            .map(|d| match d.strip_prefix("~/") {
                Some(rest) => format!("\"$HOME\"{}", crate::read::quote(&format!("/{rest}"))),
                None if d == "~" => "\"$HOME\"".to_string(),
                None => crate::read::quote(d),
            })
            .collect();
        format!("PUD_CLAUDE_DIRS={}\n", words.join("'\n'"))
    }
}

/// Where `pud watch` pushes, from the `[ntfy]` table. Never the token itself.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ntfy {
    /// The server (`https://host`), or a topic URL (`https://host/topic`) when `topic` is unset.
    pub url: Option<String>,
    pub topic: Option<String>,
    /// The token's file; `None` is `~/.config/ntfy/pud-token`.
    pub token_file: Option<String>,
    /// The server's WireGuard address, tried first; the URL's own name is the fallback.
    pub wg_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub machines: Vec<Machine>,
    /// Who may ask this machine for something with a key of its own (`pud as`), from `allow`. One without
    /// `ssh` is only here, never in `machines`.
    pub callers: Vec<Caller>,
    pub ntfy: Option<Ntfy>,
    pub sweep: Sweep,
}

/// A machine that comes in through `pud as <name>`, and the commands it may ask for (`caller::RIGHTS`).
#[derive(Debug, Clone, PartialEq)]
pub struct Caller {
    pub name: String,
    pub allow: Vec<String>,
}

/// What `pud sweep` looks for, from the `[sweep]` table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sweep {
    /// Directory names besides `sweep::NAMES`.
    pub names: Vec<String>,
    /// Days unused; `None` is `sweep::DAYS`.
    pub days: Option<u32>,
    /// Days unused in a worktree whose work is merged; `None` is `sweep::LANDED_DAYS`.
    pub merged_days: Option<u32>,
    /// Days that a cargo unit is behind its target directory's last use; `None` is `cargo_units::DAYS`.
    pub cargo_days: Option<u32>,
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join("pud").join("machines.toml")
}

/// The home that the system has for this user, whatever `HOME` says. `None` when it does not know one. The tests, whose pud
/// is a debug build, give theirs in `PUD_ACCOUNT_HOME`.
fn account_home() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if cfg!(debug_assertions)
        && let Some(h) = std::env::var_os("PUD_ACCOUNT_HOME")
    {
        return Some(h.into());
    }
    let uid = std::fs::metadata("/proc/self").ok()?.uid().to_string();
    let of = |text: &str| text.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 5 && f[2] == uid).map(|f| PathBuf::from(f[5]));
    // Also knows users that are not in the file. By its full path: PATH is the environment's too.
    let asked = std::process::Command::new("/usr/bin/getent").args(["passwd", &uid]).output().ok().and_then(|o| of(&String::from_utf8_lossy(&o.stdout)));
    asked.or_else(|| of(&std::fs::read_to_string("/etc/passwd").ok()?)).filter(|h| h.is_absolute())
}

/// Refuses an environment that names another home or config than the account's, for `run-jailed`: an agent may have set
/// it, and the config says how much memory a run gets, what it reaches and where the checkout goes.
pub fn check_env() -> Result<(), String> {
    let Some(account) = account_home() else { return Ok(()) };
    let real = |p: &Path| p.canonicalize().ok();
    if real(&home()) != real(&account) {
        return Err(format!("run-jailed takes no other HOME than the account's, {}", account.display()));
    }
    let (used, own) = (default_path(), account.join(".config/pud/machines.toml"));
    if used != own && real(&used) != real(&own) {
        return Err(format!("run-jailed reads only {}, and XDG_CONFIG_HOME names another; link that one to it", own.display()));
    }
    Ok(())
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

pub fn load(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config {
            machines: vec![Machine { name: hostname(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }],
            callers: vec![],
            ntfy: None,
            sweep: Sweep::default(),
        }),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(crate) enum Value {
    Str(String),
    Int(u32),
    List(Vec<String>),
}

pub fn parse(text: &str) -> Result<Config, String> {
    let mut machines: Vec<Machine> = Vec::new();
    let mut callers: Vec<Caller> = Vec::new();
    // The table being read, and its `allow`.
    let mut current: Option<(Machine, Option<Vec<String>>)> = None;
    let mut ntfy: Option<Ntfy> = None;
    let mut in_ntfy = false;
    let mut sweep: Option<Sweep> = None;
    let mut in_sweep = false;
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let header = strip_comment(line);
            if !["[[machine]]", "[ntfy]", "[sweep]"].contains(&header) {
                return Err(format!("line {n}: only [[machine]] tables, one [ntfy] and one [sweep] table are known"));
            }
            if let Some((m, allow)) = current.take() {
                add(finish(m, n)?, allow, &mut machines, &mut callers)?;
            }
            in_ntfy = header == "[ntfy]";
            in_sweep = header == "[sweep]";
            if in_ntfy {
                if ntfy.is_some() {
                    return Err(format!("line {n}: [ntfy] is listed twice"));
                }
                ntfy = Some(Ntfy::default());
            } else if header == "[sweep]" {
                if sweep.is_some() {
                    return Err(format!("line {n}: [sweep] is listed twice"));
                }
                sweep = Some(Sweep::default());
            } else {
                current = Some((Machine::named(""), None));
            }
            continue;
        }
        if in_ntfy {
            let t = ntfy.as_mut().expect("[ntfy] opened");
            let (key, rest) = line
                .split_once('=')
                .ok_or_else(|| format!("line {n}: expected key = value"))?;
            let key = key.trim();
            let Value::Str(v) = parse_value(rest.trim()).map_err(|e| format!("line {n}: {e}"))? else {
                return Err(format!("line {n}: wrong type for {key}"));
            };
            match key {
                "url" => t.url = Some(v),
                "topic" => t.topic = Some(v),
                "token_file" => t.token_file = Some(v),
                "wg_ip" => t.wg_ip = Some(v),
                _ => return Err(format!("line {n}: unknown key {key} in [ntfy]")),
            }
            continue;
        }
        if in_sweep {
            let t = sweep.as_mut().expect("[sweep] opened");
            let (key, rest) = line.split_once('=').ok_or_else(|| format!("line {n}: expected key = value"))?;
            match (key.trim(), parse_value(rest.trim()).map_err(|e| format!("line {n}: {e}"))?) {
                ("days", Value::Int(d)) => t.days = Some(d),
                ("merged_days", Value::Int(d)) => t.merged_days = Some(d),
                ("cargo_days", Value::Int(d)) => t.cargo_days = Some(d),
                ("names", Value::List(names)) => {
                    if let Some(bad) = names.iter().find(|x| x.is_empty() || x.contains(['/', '*'])) {
                        return Err(format!("line {n}: names takes plain directory names such as out, not {bad:?}"));
                    }
                    t.names = names;
                }
                (key @ ("days" | "merged_days" | "cargo_days" | "names"), _) => return Err(format!("line {n}: wrong type for {key}")),
                (key, _) => return Err(format!("line {n}: unknown key {key} in [sweep]")),
            }
            continue;
        }
        let Some((m, allow)) = current.as_mut() else {
            return Err(format!("line {n}: key outside a [[machine]] table"));
        };
        let (key, rest) = line
            .split_once('=')
            .ok_or_else(|| format!("line {n}: expected key = value"))?;
        let key = key.trim();
        let value = parse_value(rest.trim()).map_err(|e| format!("line {n}: {e}"))?;
        match (key, value) {
            ("name", Value::Str(s)) => m.name = s,
            ("ssh", Value::Str(s)) => m.ssh = Some(s),
            ("budget", Value::Int(b)) => m.budget = Some(b),
            ("heavy", Value::Int(h)) => m.heavy = Some(h),
            ("working", Value::Int(n)) => m.working = Some(n),
            ("agents", Value::Int(n)) => m.agents = Some(n),
            ("quick", Value::Int(n)) => m.quick = Some(n),
            ("sessions_mem_gb", Value::Int(g)) => m.sessions_mem_gb = Some(g),
            ("sessions_cores", Value::Int(n)) => m.sessions_cores = Some(n),
            ("min_free_gb", Value::Int(g)) => m.min_free_gb = Some(g),
            ("run_mem_gb", Value::Int(g)) => m.run_mem_gb = Some(g),
            ("run_disk_gb", Value::Int(g)) => m.run_disk_gb = Some(g),
            ("run_hosts", Value::List(h)) => {
                if let Some(bad) = h.iter().find(|h| h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || "-.*".contains(c))) {
                    return Err(format!("line {n}: run_hosts takes host names such as github.com, not {bad:?}"));
                }
                m.run_hosts = h;
            }
            ("git_hosts", Value::List(h)) => m.git_hosts = h,
            ("path", Value::List(p)) => {
                if let Some(bad) = p.iter().find(|p| !(p.starts_with('/') || p.starts_with("~/")) || p.contains(|c: char| c == ':' || c.is_control())) {
                    return Err(format!("line {n}: path takes folders such as ~/.local/bin or /opt/x/bin, not {bad:?}"));
                }
                m.path = p;
            }
            ("tags", Value::List(t)) => m.tags = t,
            ("allow", Value::List(a)) => {
                if let Some(bad) = a.iter().find(|a| !crate::caller::RIGHTS.contains(&a.as_str())) {
                    return Err(format!("line {n}: allow takes {}, not {bad:?}", crate::caller::RIGHTS.join(", ")));
                }
                *allow = Some(a);
            }
            ("claude_dirs", Value::List(d)) => m.claude_dirs = Some(d),
            ("login", Value::Str(s)) if s == "manual" || s == "auto" => m.manual_login = s == "manual",
            ("login", _) => return Err(format!("line {n}: login takes \"manual\" or \"auto\"")),
            ("name" | "ssh" | "budget" | "heavy" | "working" | "agents" | "quick" | "sessions_mem_gb" | "sessions_cores" | "min_free_gb" | "run_mem_gb" | "run_disk_gb" | "run_hosts" | "git_hosts" | "path" | "tags" | "allow" | "claude_dirs", _) => {
                return Err(format!("line {n}: wrong type for {key}"));
            }
            _ => return Err(format!("line {n}: unknown key {key}")),
        }
    }
    if let Some((m, allow)) = current.take() {
        add(finish(m, text.lines().count())?, allow, &mut machines, &mut callers)?;
    }
    if machines.is_empty() && callers.is_empty() {
        return Err("no [[machine]] tables".to_string());
    }
    // As when allow is put in this machine's own table, which would quietly take it out of the pool.
    let in_only = callers.iter().find(|c| !machines.iter().any(|m| m.name == c.name));
    if let Some(c) = in_only && !machines.iter().any(Machine::is_local) {
        return Err(format!("no [[machine]] for this machine: it has no ssh and no allow, and {} with allow only comes in", c.name));
    }
    Ok(Config { machines, callers, ntfy, sweep: sweep.unwrap_or_default() })
}

/// Puts a finished table where it belongs: with `ssh`, or as this machine, in the pool; with `allow`, among the callers.
fn add(m: Machine, allow: Option<Vec<String>>, machines: &mut Vec<Machine>, callers: &mut Vec<Caller>) -> Result<(), String> {
    if machines.iter().any(|b| b.name == m.name) || callers.iter().any(|b| b.name == m.name) {
        return Err(format!("machine {} is listed twice", m.name));
    }
    let Some(allow) = allow else {
        machines.push(m);
        return Ok(());
    };
    callers.push(Caller { name: m.name.clone(), allow });
    if m.ssh.is_some() {
        machines.push(m);
    } else if m != Machine::named(&m.name) {
        return Err(format!("{}: a machine with allow and no ssh only comes in, so it takes no other setting; this machine itself needs no allow", m.name));
    }
    Ok(())
}

fn finish(m: Machine, n: usize) -> Result<Machine, String> {
    if m.name.is_empty() {
        return Err(format!("line {n}: a [[machine]] ending here has no name"));
    }
    if m.is_local() && !m.path.is_empty() {
        return Err(format!("{}: path is for a machine with ssh; on this one pud's commands get the PATH that pud has", m.name));
    }
    Ok(m)
}

fn strip_comment(s: &str) -> &str {
    // Only for text with no strings in it: table headers and what follows a value.
    s.split('#').next().unwrap_or("").trim()
}

pub(crate) fn parse_value(s: &str) -> Result<Value, String> {
    if s.starts_with('"') {
        let (v, rest) = parse_str(s)?;
        expect_end(rest)?;
        return Ok(Value::Str(v));
    }
    if let Some(mut rest) = s.strip_prefix('[') {
        let mut items = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                expect_end(after)?;
                return Ok(Value::List(items));
            }
            let (v, after) = parse_str(rest)?;
            items.push(v);
            rest = after.trim_start();
            if let Some(after) = rest.strip_prefix(',') {
                rest = after;
            } else if !rest.starts_with(']') {
                return Err("expected , or ] in array".to_string());
            }
        }
    }
    let word = strip_comment(s);
    word.parse::<u32>()
        .map(Value::Int)
        .map_err(|_| format!("cannot read value {word}"))
}

fn parse_str(s: &str) -> Result<(String, &str), String> {
    let body = s.strip_prefix('"').ok_or("expected a string")?;
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &body[i + 1..])),
            '\\' => match chars.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                _ => return Err("only \\\" and \\\\ escapes are known".to_string()),
            },
            c => out.push(c),
        }
    }
    Err("unterminated string".to_string())
}

fn expect_end(rest: &str) -> Result<(), String> {
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with('#') {
        Ok(())
    } else {
        Err(format!("unexpected {rest}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_pool() {
        let c = parse(
            "# pool\n[[machine]]\nname = \"laptop\"\nbudget = 1 # sits here\nheavy = 2\ntags = [\"local\", \"browser\"]\n\n\
             [[machine]]\nname = \"server\"\nssh = \"me@server\"\nmin_free_gb = 40\nclaude_dirs = [\"~/.claude\", \"/srv/jail/.claude\"]\n",
        )
        .unwrap();
        assert_eq!(c.machines.len(), 2);
        assert_eq!(c.machines[0].budget, Some(1));
        assert_eq!((c.machines[0].heavy, c.machines[1].heavy), (Some(2), None));
        assert_eq!((c.machines[0].min_free_gb, c.machines[1].min_free_gb), (None, Some(40)));
        assert_eq!(c.machines[0].tags, vec!["local", "browser"]);
        assert!(c.machines[0].is_local());
        assert_eq!(c.machines[0].claude_dirs, None);
        assert_eq!(c.machines[1].claude_dirs.as_deref(), Some(&["~/.claude".to_string(), "/srv/jail/.claude".to_string()][..]));
        assert_eq!(c.machines[1].ssh.as_deref(), Some("me@server"));
    }

    #[test]
    fn allow_makes_a_caller_and_only_ssh_puts_it_in_the_pool() {
        let c = parse(
            "[[machine]]\nname = \"laptop\"\n[[machine]]\nname = \"phone\"\nallow = [\"ls\", \"send\"]\n\
             [[machine]]\nname = \"desktop\"\nssh = \"d\"\nbudget = 2\nallow = []\n",
        )
        .unwrap();
        assert_eq!(c.machines.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["laptop", "desktop"]);
        assert_eq!(c.callers, [Caller { name: "phone".into(), allow: vec!["ls".into(), "send".into()] }, Caller { name: "desktop".into(), allow: vec![] }]);
        let phone = "[[machine]]\nname = \"phone\"\nallow = [\"ls\"]\n";
        for (text, want) in [
            ("[[machine]]\nname = \"a\"\nallow = [\"stop\"]\n".to_string(), "allow takes ls, read, chat, send, interrupt, answer, not \"stop\""),
            ("[[machine]]\nname = \"a\"\nallow = \"ls\"\n".into(), "wrong type for allow"),
            ("[[machine]]\nname = \"a\"\nbudget = 1\nallow = [\"ls\"]\n".into(), "this machine itself needs no allow"),
            (phone.into(), "no [[machine]] for this machine"),
            (format!("{phone}[[machine]]\nname = \"desk\"\nssh = \"d\"\n"), "no [[machine]] for this machine"),
            (format!("{phone}[[machine]]\nname = \"phone\"\n"), "phone is listed twice"),
            (format!("[[machine]]\nname = \"phone\"\nssh = \"p\"\n{phone}"), "phone is listed twice"),
        ] {
            let err = parse(&text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn reads_an_ntfy_table_between_machines() {
        let c = parse(
            "[[machine]]\nname = \"a\"\n[ntfy]\nurl = \"https://n.example\" # server\ntopic = \"agents\"\nwg_ip = \"10.0.0.1\"\n\
             [[machine]]\nname = \"b\"\n",
        )
        .unwrap();
        assert_eq!(c.machines.len(), 2);
        let n = c.ntfy.unwrap();
        assert_eq!((n.url.as_deref(), n.topic.as_deref(), n.wg_ip.as_deref()), (Some("https://n.example"), Some("agents"), Some("10.0.0.1")));
        assert_eq!(n.token_file, None);
        assert_eq!(parse("[[machine]]\nname = \"a\"\n").unwrap().ntfy, None);
    }

    #[test]
    fn claude_dirs_become_one_shell_line() {
        let m = |d: Option<Vec<&str>>| Machine {
            name: "m".into(),
            ssh: None,
            budget: None,
            heavy: None,
            tags: vec![],
            claude_dirs: d.map(|d| d.into_iter().map(String::from).collect()),
            manual_login: false,
            min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None,
        };
        let run = |sh: String, env: &[(&str, &str)]| {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(format!("{sh}printf '%s|' \"$PUD_CLAUDE_DIRS\"")).env("HOME", "/h");
            for k in ["PUD_CLAUDE_DIRS", "CLAUDE_CONFIG_DIR", "CLAUDEJAIL_HOME", "XDG_STATE_HOME"] {
                c.env_remove(k);
            }
            c.envs(env.iter().copied());
            String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
        };
        assert_eq!(run(m(None).dirs_sh(), &[]), "/h/.claude\n/h/.local/state/claude-home/.claude|");
        assert_eq!(run(m(None).dirs_sh(), &[("CLAUDEJAIL_HOME", "/j")]), "/h/.claude\n/j/.claude|");
        assert_eq!(run(m(None).dirs_sh(), &[("PUD_CLAUDE_DIRS", "/t")]), "/t|");
        assert_eq!(run(m(Some(vec!["~/.claude", "/srv/it's"])).dirs_sh(), &[("PUD_CLAUDE_DIRS", "/t")]), "/h/.claude\n/srv/it's|");
        assert!(parse("[[machine]]\nname = \"a\"\nclaude_dirs = \"~/.claude\"\n").unwrap_err().contains("wrong type"));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        assert!(parse("[[machine]]\nname = \"a\"\ncolour = \"red\"\n").unwrap_err().contains("unknown key"));
        assert!(parse("[[machine]]\nname = \"a\"\nbudget = \"two\"\n").unwrap_err().contains("wrong type"));
        assert!(parse("[[machine]]\nbudget = 2\n").unwrap_err().contains("no name"));
        assert!(parse("[[machine]]\nname = \"a\"\n[[machine]]\nname = \"a\"\n").unwrap_err().contains("twice"));
        assert!(parse("[pool]\n").unwrap_err().contains("[[machine]]"));
        let m = "[[machine]]\nname = \"a\"\n";
        assert!(parse(&format!("{m}[ntfy]\nport = \"1\"\n")).unwrap_err().contains("unknown key port in [ntfy]"));
        assert!(parse(&format!("{m}[ntfy]\nurl = 1\n")).unwrap_err().contains("wrong type"));
        assert!(parse(&format!("{m}[ntfy]\n[ntfy]\n")).unwrap_err().contains("twice"));
        assert!(parse("name = \"a\"\n").unwrap_err().contains("outside"));
    }

    #[test]
    fn path_takes_folders_of_another_machine() {
        let c = |path: &str| parse(&format!("[[machine]]\nname = \"b\"\nssh = \"b\"\npath = {path}\n"));
        assert_eq!(c("[\"~/.local/bin\", \"/opt/x/bin\"]").unwrap().machines[0].path, ["~/.local/bin", "/opt/x/bin"]);
        for bad in ["[\"bin\"]", "[\"\"]", "[\"~\"]", "[\"/a:/b\"]", "[\"~me/bin\"]"] {
            assert!(c(bad).unwrap_err().starts_with("line 4: path takes folders"), "{bad}");
        }
        assert!(c("\"/a\"").unwrap_err().contains("wrong type for path"));
        assert!(parse("[[machine]]\nname = \"a\"\npath = [\"/x\"]\n").unwrap_err().contains("a: path is for a machine with ssh"));
    }

    #[test]
    fn login_is_auto_unless_manual() {
        let c = parse("[[machine]]\nname = \"a\"\n[[machine]]\nname = \"b\"\nssh = \"b\"\nlogin = \"manual\"\n").unwrap();
        assert!(!c.machines[0].manual_login && c.machines[1].manual_login);
        assert_eq!(parse("[[machine]]\nname = \"a\"\nlogin = \"yes\"\n").unwrap_err(), "line 3: login takes \"manual\" or \"auto\"");
    }
}
