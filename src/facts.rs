//! `pud facts`: what a machine has, before a run or a session fails for want of it: toolchains with their versions,
//! whether git has an identity, which git hosts it reaches, disk, and what lies in `/usr/local/bin`.
//!
//! Asked with one script, over the PATH that commands of pud get there, and kept in `$XDG_STATE_HOME/pud/facts/<machine>`
//! as `key=value` lines, so that a machine that is off still has a sheet. `pud login` asks anew, and so does
//! `pud facts` when the sheet is a day old. Never kept: a key, a token, the git identity itself, or a remote's
//! URL, which can hold a password: only its host leaves this machine.

use crate::config::{self, Machine};
use crate::read::quote;
use crate::{send, ssh, trend};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// A sheet older than this is asked anew.
const FRESH_MS: u64 = 24 * 3600 * 1000;
/// Most git hosts asked about.
const HOSTS: usize = 12;

/// What is asked for, and how it says its version.
const TOOLS: &[(&str, &str)] = &[
    ("cargo", "--version"), ("rustc", "--version"), ("java", "-version"), ("node", "--version"), ("npm", "--version"), ("pnpm", "--version"),
    ("python3", "--version"), ("uv", "--version"), ("go", "version"), ("cc", "--version"), ("git", "--version"), ("gh", "--version"),
    ("claude", "--version"), ("tmux", "-V"), ("bwrap", "--version"), ("srt", "--version"),
];

/// Asking for a version must not install one: the exports keep the shims of mise, corepack, rustup and go from it, and
/// the owner's cargo wrapper from starting sccache; on a Mac without the command line tools some programs open a dialog.
/// `tries` opens a port: bash has a way to, and nc is the other.
const SCRIPT: &str = r#"cd "$HOME" 2>/dev/null || cd /
export MISE_NOT_FOUND_AUTO_INSTALL=false MISE_EXEC_AUTO_INSTALL=false MISE_AUTO_INSTALL=false COREPACK_ENABLE_NETWORK=0 RUSTUP_AUTO_INSTALL=0 GOTOOLCHAIN=local RUSTC_WRAPPER=
if command -v timeout >/dev/null; then t() { timeout -k 2 8 "$@"; }
else t() { "$@" & p=$!; ( sleep 8; kill -9 $p ) >/dev/null 2>&1 & w=$!; wait $p; c=$?; kill $w 2>/dev/null; return $c; }; fi
tool() {
  command -v "$1" >/dev/null 2>&1 || { echo "missing=$1"; return; }
  if [ "$(uname -s)" = Darwin ]; then
    case $1 in
      git|cc|python3) xcode-select -p >/dev/null 2>&1 || { echo "missing=$1"; return; };;
      java) /usr/libexec/java_home >/dev/null 2>&1 || { echo missing=java; return; };;
    esac
  fi
  if v=$(t "$1" "$2" 2>&1 </dev/null); then echo "tool=$1 $(printf '%s\n' "$v" | grep -m 1 '[0-9]' | cut -c1-100)"; else echo "broken=$1"; fi
}
tries() {
  # macOS kills its bash for this.
  if [ "$(uname -s)" != Darwin ] && command -v bash >/dev/null; then t bash -c 'exec 3<>"/dev/tcp/$0/$1"' "$1" "$2"
  elif command -v nc >/dev/null; then t nc -z -w 5 "$1" "$2"
  else return 3; fi >/dev/null 2>&1 </dev/null
}
remote() {
  a=$2 q=$3
  if [ "$1" = ssh ]; then
    # The name may be an alias in the ssh config there.
    g=$(t ssh -G -- "$2" 2>/dev/null </dev/null)
    if printf '%s\n' "$g" | grep -v '^proxy[a-z]* none$' | grep -q '^proxy\(jump\|command\) '; then echo "remote=$2 proxy"; return; fi
    r=$(printf '%s\n' "$g" | sed -n 's/^hostname //p' | head -n 1); a=${r:-$a}
    [ "$q" != 0 ] || { q=$(printf '%s\n' "$g" | sed -n 's/^port //p' | head -n 1); q=${q:-22}; }
  fi
  tries "$a" "$q"
  case $? in 0) echo "remote=$2 yes";; 3|137) echo "remote=$2 unknown";; *) echo "remote=$2 no";; esac
}
android() {
  for d in "$ANDROID_HOME" "$ANDROID_SDK_ROOT" "$HOME/Android/Sdk" "$HOME/Library/Android/sdk" /opt/android-sdk; do
    [ -n "$d" ] && [ -d "$d" ] || continue
    echo "tool=android-sdk $(ls "$d/platforms" 2>/dev/null | sort -V | tail -n 1)"
    return
  done
  echo missing=android-sdk
}
echo "os=$(uname -sr) $(uname -m)"
if command -v git >/dev/null && { [ "$(uname -s)" != Darwin ] || xcode-select -p >/dev/null 2>&1; }; then
  for k in user.name user.email; do [ -n "$(t git config --get $k 2>/dev/null)" ] || echo "unset=$k"; done
fi
echo "disk=$(df -Pk "$HOME" 2>/dev/null | awk 'NR == 2 { print $4 }')"
for f in /usr/local/bin/*; do
  # Links are a package manager's, such as Homebrew's.
  [ -f "$f" ] && [ ! -L "$f" ] && [ -x "$f" ] && echo "local=${f##*/} $(date -r "$f" +%Y-%m-%d 2>/dev/null)"
done | head -n 30
"#;

/// The script, for these remotes (`remotes`). Everything slow runs side by side.
fn script(remotes: &[Remote]) -> String {
    let mut s = SCRIPT.to_string();
    for (name, flag) in TOOLS {
        s += &format!("tool {name} {flag} &\n");
    }
    s += "android &\n";
    for r in remotes {
        s += &format!("remote {} {} {} &\n", if r.ssh { "ssh" } else { "tcp" }, quote(&r.host), r.port);
    }
    s + "wait\necho end=1\n"
}

/// Where a git remote is. `port` 0 is what the ssh config there says.
#[derive(Debug, Clone, PartialEq)]
struct Remote {
    ssh: bool,
    host: String,
    port: u16,
}

/// The host in a git URL; `None` for a path, or a host with an odd name.
fn remote(url: &str) -> Option<Remote> {
    let (ssh, rest, default) = match url.split_once("://") {
        Some(("ssh" | "git+ssh", r)) => (true, r, 0),
        Some(("https", r)) => (false, r, 443),
        Some(("http", r)) => (false, r, 80),
        Some(_) => return None,
        // `[user@]host:path`
        None => (true, url.split_once(':').map(|(h, _)| h).filter(|h| !h.contains('/'))?, 0),
    };
    let at = rest.split('/').next()?;
    let at = at.rsplit_once('@').map_or(at, |(_, h)| h);
    let (host, port) = at.split_once(':').map_or(Some((at, default)), |(h, p)| Some((h, p.parse().ok()?)))?;
    let good = !host.is_empty() && !host.starts_with('-') && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c));
    good.then(|| Remote { ssh, host: host.into(), port })
}

/// Hosts that may be tried from anywhere.
const PUBLIC: &[&str] = &["github.com", "gitlab.com", "codeberg.org", "bitbucket.org", "git.sr.ht"];

/// Whether the owner knows this host: a public one, one in `known` (`git_hosts`), or a name their ssh config gives an
/// address to. An agent can write any remote into its checkout, and trying one tells its name to whoever runs it.
fn owners(r: &Remote, known: &[String]) -> bool {
    let alias = || {
        let out = std::process::Command::new("ssh").args(["-G", "--", &r.host]).stdin(Stdio::null()).stderr(Stdio::null()).output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.strip_prefix("hostname ").is_some_and(|h| !h.eq_ignore_ascii_case(&r.host))))
    };
    PUBLIC.contains(&r.host.as_str()) || known.contains(&r.host) || r.ssh && alias()
}

/// The git hosts of the checkout around `cwd` and of those in `~/r`, where `pud start <name>` looks.
fn remotes(cwd: &Path, home: &Path) -> Vec<Remote> {
    let mut commons: Vec<PathBuf> = crate::snap::find(cwd).into_iter().map(|c| c.common).collect();
    let mut repos: Vec<PathBuf> = std::fs::read_dir(home.join("r")).into_iter().flatten().flatten().map(|e| e.path().join(".git")).collect();
    repos.sort();
    commons.extend(repos);
    let mut out: Vec<Remote> = vec![];
    for text in commons.iter().filter_map(|c| crate::snap::read_small(&c.join("config"), 256 * 1024)) {
        for url in text.lines().filter_map(|l| l.trim().strip_prefix("url")?.trim_start().strip_prefix('=')) {
            out.extend(remote(url.trim().trim_matches('"')).filter(|r| !out.contains(r)));
        }
    }
    out.truncate(HOSTS);
    out
}

fn path(machine: &str) -> PathBuf {
    crate::session::seen_path().with_file_name("facts").join(trend::file_name(machine))
}

/// Asks `m` and writes the sheet down.
pub fn ask(m: &Machine, now_ms: u64) -> Result<Sheet, String> {
    if let Some(why) = ssh::needs_login(m) {
        return Err(why);
    }
    // In a sandbox the network here is not the machine's.
    let boxed = m.is_local() && crate::sweep::sandboxed();
    let all = remotes(&std::env::current_dir().unwrap_or_default(), &config::home());
    let (list, odd): (Vec<Remote>, Vec<Remote>) = all.into_iter().partition(|r| !boxed && owners(r, &m.git_hosts));
    let out = ssh::output(m, None, || send::command(m, &script(&list))).map_err(|e| format!("cannot run ssh: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !text.lines().any(|l| l == "end=1") {
        return Err(ssh::failure(m, &out, "did not answer in full"));
    }
    let mut sheet = Sheet::parse(&text);
    sheet.at = now_ms;
    sheet.remotes.extend(odd.into_iter().map(|r| (r.host, "untried".to_string())));
    sheet.remotes.sort();
    if !boxed {
        // Only what was read out of it: a shell's startup files can print anything.
        trend::replace(&path(&m.name), &sheet.text());
    }
    Ok(sheet)
}

/// The sheet kept of `machine`.
pub fn kept(machine: &str) -> Option<Sheet> {
    std::fs::read_to_string(path(machine)).ok().map(|t| Sheet::parse(&t)).filter(|s| s.at > 0)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sheet {
    /// When it was asked for, in ms.
    pub at: u64,
    pub os: String,
    /// (name, version, or empty)
    pub tools: Vec<(String, String)>,
    pub missing: Vec<String>,
    /// There, but asking for its version failed.
    pub broken: Vec<String>,
    /// What git has no value for: `user.name`, `user.email`.
    pub unset: Vec<String>,
    /// (host, yes, no, proxy, unknown or untried)
    pub remotes: Vec<(String, String)>,
    pub disk_kb: Option<u64>,
    /// (file, date) in `/usr/local/bin`.
    pub local: Vec<(String, String)>,
}

/// The version in a tool's own line: `openjdk version "21.0.4" 2024-07-16` is `21.0.4`, and `"21"` is `21`.
fn version(line: &str) -> String {
    let digit = |w: &&str| w.chars().any(|c| c.is_ascii_digit());
    let word = line.split_whitespace().find(|w| w.contains('.') && digit(w)).or_else(|| line.split_whitespace().find(digit));
    word.unwrap_or("").trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string()
}

impl Sheet {
    fn parse(text: &str) -> Sheet {
        let mut s = Sheet::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let (a, b) = v.split_once(' ').unwrap_or((v, ""));
            let pair = || (a.to_string(), b.trim().to_string());
            match k {
                "at" => s.at = v.parse().unwrap_or(0),
                "os" => s.os = v.into(),
                "tool" if a == "android-sdk" => s.tools.push(pair()),
                "tool" => s.tools.push((a.into(), version(b))),
                "missing" => s.missing.push(a.into()),
                "broken" => s.broken.push(a.into()),
                "unset" => s.unset.push(a.into()),
                "remote" => s.remotes.push(pair()),
                "disk" => s.disk_kb = v.parse().ok(),
                "local" => s.local.push(pair()),
                _ => {}
            }
        }
        // They come in the order they finished.
        s.tools.sort();
        s.missing.sort();
        s.broken.sort();
        s.remotes.sort();
        s
    }

    /// What `parse` reads back.
    fn text(&self) -> String {
        let mut out = vec![format!("at={}", self.at), format!("os={}", self.os)];
        for (key, list) in [("tool", &self.tools), ("remote", &self.remotes), ("local", &self.local)] {
            out.extend(list.iter().map(|(a, b)| format!("{key}={a} {b}")));
        }
        for (key, list) in [("missing", &self.missing), ("broken", &self.broken), ("unset", &self.unset)] {
            out.extend(list.iter().map(|a| format!("{key}={a}")));
        }
        out.extend(self.disk_kb.map(|kb| format!("disk={kb}")));
        out.join("\n") + "\n"
    }

    pub fn stale(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.at) > FRESH_MS
    }

    /// The sheet of `m`, a line for each kind of fact.
    pub fn lines(&self, m: &Machine, now_ms: u64) -> Vec<String> {
        let two = |l: &[(String, String)]| l.iter().map(|(a, b)| if b.is_empty() { a.clone() } else { format!("{a} {b}") }).collect::<Vec<_>>().join(", ");
        let mut out = vec![format!("{}: {}, looked {} ago", m.name, self.os, crate::session::age(now_ms.saturating_sub(self.at)))];
        out.push(format!("  has      {}", two(&self.tools)));
        if !self.missing.is_empty() {
            out.push(format!("  lacks    {}{}", self.missing.join(", "), ssh::path_hint(m)));
        }
        if !self.broken.is_empty() {
            out.push(format!("  BROKEN   {}: there, but it cannot say its version", self.broken.join(", ")));
        }
        out.push(match &self.unset[..] {
            _ if self.missing.iter().any(|t| t == "git") => "  git      not there".into(),
            [] => "  git      has a global identity".into(),
            keys => format!("  git      NO GLOBAL IDENTITY: without {} a commit may fail in a repo that does not set them itself", keys.join(" and ")),
        });
        let of = |state: &str| self.remotes.iter().filter(|r| r.1 == state).map(|r| r.0.as_str()).collect::<Vec<_>>().join(", ");
        for (state, word) in [("yes", "reaches "), ("no", "CANNOT REACH"), ("proxy", "by proxy"), ("unknown", "not known"), ("untried", "not tried")] {
            let hosts = of(state);
            if !hosts.is_empty() {
                let note = match state {
                    "yes" => " (whether it may log in there is not tried)",
                    "proxy" => " (its ssh config goes through one; not tried)",
                    "unknown" => " (no program there could try)",
                    "untried" => " (not known as the owner's; git_hosts in machines.toml adds one)",
                    _ => "",
                };
                out.push(format!("  {word} {hosts}{note}"));
            }
        }
        if let Some(kb) = self.disk_kb {
            out.push(format!("  disk     {} GB free", kb >> 20));
        }
        if !self.local.is_empty() {
            out.push(format!("  /usr/local/bin has {}: by hand, so perhaps old", two(&self.local)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn only_a_remotes_host_is_kept() {
        let r = |ssh, host: &str, port| Some(Remote { ssh, host: host.into(), port });
        assert_eq!(remote("https://me:ghp_secret@github.com/a/b.git"), r(false, "github.com", 443));
        assert_eq!(remote("git@github.com:a/b.git"), r(true, "github.com", 0));
        assert_eq!(remote("forge:git/pud.git"), r(true, "forge", 0));
        assert_eq!(remote("ssh://git@10.0.0.2:2222/x"), r(true, "10.0.0.2", 2222));
        for no in ["/srv/git/x.git", "../x", "file:///x", "ssh://-oProxyCommand=x/y", "$(id):x", "./a:b"] {
            assert_eq!(remote(no), None, "{no}");
        }
    }

    #[test]
    fn only_hosts_the_owner_knows_are_tried() {
        let r = |ssh, host: &str| Remote { ssh, host: host.into(), port: 0 };
        assert!(owners(&r(false, "github.com"), &[]) && owners(&r(false, "git.mine"), &["git.mine".into()]));
        assert!(!owners(&r(false, "c2VjcmV0.evil.example"), &[]) && !owners(&r(true, "c2VjcmV0.evil.example"), &[]));
    }

    #[test]
    fn a_tool_that_fails_is_broken() {
        let dir = Scratch::new("facts");
        let tool = dir.join("node");
        std::fs::write(&tool, "#!/bin/sh\necho \"mise ERROR node@22.1.0 is not installed, auto $MISE_AUTO_INSTALL\"\nexit 1\n").unwrap();
        std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(script(&[])).env("HOME", &dir).env("PATH", format!("{}:/usr/bin:/bin", dir.display())).output().unwrap();
        let s = Sheet::parse(&String::from_utf8_lossy(&out.stdout));
        // npm, where there is one, runs on node.
        assert!(s.broken.contains(&"node".to_string()), "{s:?}");
    }

    #[test]
    fn takes_the_version_out_of_each_tools_line() {
        for (line, v) in [("cargo 1.95.0 (abc 2026-01-01)", "1.95.0"), ("openjdk version \"21.0.4\" 2024-07-16", "21.0.4"), ("go version go1.23.1 linux/amd64", "go1.23.1"), ("v24.1.0", "v24.1.0"), ("tmux 3.5a", "3.5a"), ("openjdk version \"21\" 2023-09-19", "21"), ("", "")] {
            assert_eq!(version(line), v, "{line}");
        }
    }

    #[test]
    fn the_sheet_says_what_is_missing() {
        let s = Sheet::parse("at=1000\nos=Linux 7 x86_64\ntool=node v24.1.0\ntool=cargo cargo 1.95.0 (x)\nmissing=java\nbroken=npm\nnoise from a profile\nunset=user.name\nunset=user.email\nremote=github.com yes\nremote=forge no\ndisk=12582912\nlocal=mytool 2025-03-01\nend=1\n");
        let m = config::parse("[[machine]]\nname = \"desktop\"\nssh = \"d\"\n").unwrap().machines.remove(0);
        let l = s.lines(&m, 61_000);
        assert_eq!(l[0], "desktop: Linux 7 x86_64, looked 1m ago");
        assert_eq!(l[1], "  has      cargo 1.95.0, node v24.1.0");
        let all = l.join("\n");
        for want in ["lacks    java, or outside the PATH that pud's commands get there (path in machines.toml adds folders)", "BROKEN   npm", "NO GLOBAL IDENTITY", "user.name and user.email", "reaches  github.com", "CANNOT REACH forge", "12 GB free", "mytool 2025-03-01"] {
            assert!(all.contains(want), "{want}: {all}");
        }
        assert_eq!(Sheet::parse(&s.text()), s);
        assert!(!s.stale(1000 + FRESH_MS) && s.stale(1001 + FRESH_MS));
    }
}
