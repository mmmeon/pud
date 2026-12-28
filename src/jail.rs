//! What `pud run` wraps a command in: a memory cap, and with `--jail` a bubblewrap jail.
//!
//! Both are shell that ends in `exec`, run as `sh -c <wrap> sh <command>...`, so the command's
//! words are never quoted again. The rules follow agentjail (pri), cut down to what a build needs.
//!
//! In the jail the command can write only the checkout (`.git` is read-only), a home of its own kept in
//! `.git/pud-home`, and a throwaway `/tmp`. It sees the system and the toolchains read-only, and not the
//! real home, `/run/user` (ssh and gpg agents, D-Bus, Wayland) or other processes. It guards the machine and its secrets from the build, not from a kernel bug.

//!
//! Its network (`Net`) is package registries by default: srt (Anthropic's sandbox-runtime) runs inside the
//! jail and starts the command in a second one with no network but srt's proxy, which knows the hosts.
//! Registries take uploads too, so this narrows where a build can send what it reads; it does not end it.

use crate::read::quote;
use crate::session::json_str;

/// What a jailed build may reach. No code hosts: anyone can push there. `run_hosts` adds to it.
pub const REGISTRIES: [&str; 11] = [
    "crates.io", "index.crates.io", "static.crates.io", "static.rust-lang.org", "registry.npmjs.org", "registry.yarnpkg.com",
    "nodejs.org", "pypi.org", "files.pythonhosted.org", "proxy.golang.org", "sum.golang.org",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Net {
    #[default]
    None,
    /// `REGISTRIES` and these.
    Registries(Vec<String>),
    /// The machine's own network, its local services included.
    All,
}

/// Ends the wrap: runs the words in a systemd scope whose memory, swap included, is capped at `mb`, so a
/// build that grows too big is killed there instead of taking the machine down. 0 is no cap.
/// Without a working user systemd it warns and runs uncapped. No `--slice`, so also a run that a session calls is
/// outside the slice of pud's sessions (`slice`): its cap is its own, and it does not take from theirs.
fn cap(mb: u64) -> String {
    if mb == 0 {
        return "exec \"$@\"\n".to_string();
    }
    format!(
        "if w=$(systemd-run --user --scope -q true 2>&1); then\n\
         \x20 e=; systemd-run --help 2>/dev/null | grep -q -e --expand-environment && e=--expand-environment=no\n\
         \x20 exec systemd-run --user --scope -q $e -p MemoryMax={mb}M -p MemorySwapMax=0 -p CPUWeight=50 -- \"$@\"\n\
         fi\n\
         echo \"pud: warning: no memory cap, systemd-run --user failed: $(printf '%s\\n' \"$w\" | head -n 1)\" >&2\n\
         exec \"$@\"\n"
    )
}

/// The jail's home and `PATH`. The home outlives a run, so anything in it may be the work of an earlier
/// one. `$jp` therefore names only directories the jail mounts read-only: one that is on `PATH` but does
/// not exist could be made in there, and srt would run its `bwrap` from it with the network. And `real`
/// deletes links on the way to a mount point, which could lead bwrap elsewhere. `~` itself is left out however it is
/// spelled (`~/.`, a link to it), since mounting it would show the jail every credential. The folders of the
/// machine's `path` setting are on `PATH` here like any other, so those under `~` are mounted too.
const HOME: &str = r#"h="$d/.git/pud-home"
mkdir -p "$h" || exit 125
real() {
  case $1 in "$HOME"/*) ;; *) return 0;; esac
  ( cd "$h" && set -f && IFS=/ && p=. && for c in ${1#"$HOME"/}; do p=$p/$c; [ ! -L "$p" ] || rm -f "$p" || exit 1; done ) || exit 125
}
real "$d"
jp=
tools() {
  r=$(cd "$1" 2>/dev/null && pwd -P) || return 1
  case ${r##*/} in bin|sbin|shims|pnpm) return 0;; esac
  # Mounted whole anyway, and not every tool in there has a bin.
  case $r in "$(cd "$HOME" && pwd -P)/.local/share/mise/installs/"?*) return 0;; esac
  for o in OWN; do [ ! "$1" -ef "$o" ] || return 0; done
  return 1
}
set -f
IFS=:
for t in $PATH; do
  case $t in */../*|*/..) continue;; /usr/*|/opt/*|/bin|/sbin) ;; "$HOME"/?*) tools "$t" && ! [ "$t" -ef "$HOME" ] || continue;; *) continue;; esac
  jp=${jp:+$jp:}$t
done
unset IFS
set +f
jp=${jp:-/usr/bin:/bin}
"#;

/// Puts srt in front of the words. srt finds its own helpers in the system first. It is looked for where npm puts it under mise first, since a mise shim
/// on PATH is not it. Its settings lie under `.git`, read-only in the jail; `/tmp/claude` is its TMPDIR.
const SRT: &str = r#"srt=
for t in "$HOME/.local/share/mise/installs/node/latest/bin/srt" "$(command -v srt)"; do
  [ -x "$t" ] || continue
  srt=$(readlink -f "$t")
  case $srt in */node_modules/@anthropic-ai/sandbox-runtime/*) break;; esac
  srt=
done
if [ -z "$srt" ]; then
  echo "pud: a jailed run needs srt there for its network; install it with npm i -g --ignore-scripts @anthropic-ai/sandbox-runtime, or give --offline" >&2
  exit 125
fi
node="${t%/*}/node"
[ -x "$node" ] || node=$(command -v node) || { echo "pud: srt needs node there" >&2; exit 125; }
node=$(readlink -f "$node")
printf '%s\n' SETTINGS >"$d/.git/pud-srt.json" || exit 125
set -- "$node" "$srt" --settings "$d/.git/pud-srt.json" -- /usr/bin/env "PATH=$jp" "$@"
real "$node"
real "${srt%/@anthropic-ai/*}"
"#;

/// Puts the jail in front of the words in `$@`. Each `set --` goes before the last, and bwrap mounts in
/// order, so this reads backwards: the system and home first, then toolchains, then the checkout.
const JAIL: &str = r#"command -v bwrap >/dev/null || { echo "pud: --jail needs bubblewrap there; install it" >&2; exit 125; }
set -- --setenv HOME "$HOME" --setenv USER "$(id -un)" --setenv PATH "${srt:+/usr/bin:/bin:}$jp" --setenv LANG "${LANG:-C.UTF-8}" \
  --setenv TERM dumb --setenv CARGO_HOME "$HOME/.cargo" --chdir "$PWD" -- "$@"
# The variable is whoever's started pud too.
rh=$(cd "${RUSTUP_HOME:-/nonexistent}" 2>/dev/null && pwd -P)
case ${rh##*/} in rustup|.rustup) ;; *) rh=;; esac
for r in "${rh:+$RUSTUP_HOME}" "$HOME/.rustup" "$HOME/.local/share/rustup"; do
  [ -n "$r" ] && [ -d "$r" ] || continue
  real "$r"
  set -- --setenv RUSTUP_HOME "$r" "$@"
  break
done
set -- --bind "$d" "$d" --ro-bind "$d/.git" "$d/.git" --clearenv "$@"
if [ -n "$srt" ]; then
  set -- --ro-bind "${srt%/@anthropic-ai/*}" "${srt%/@anthropic-ai/*}" --ro-bind "$node" "$node" --dir /tmp/claude "$@"
fi
[ -n "$r" ] && [ -d "$r" ] && set -- --ro-bind "$r" "$r" "$@"
# Not all of uv: it keeps logins in uv/credentials.
for t in mise/installs mise/shims mise/plugins uv/python uv/tools pnpm; do
  t="$HOME/.local/share/$t"
  [ -d "$t" ] && real "$t" && set -- --ro-bind "$t" "$t" "$@"
done
set -f
IFS=:
for t in $jp; do
  case $t in "$HOME"/?*) real "$t"; set -- --ro-bind "$t" "$t" "$@";; esac
done
unset IFS
set +f
for t in /bin /sbin /lib /lib64; do
  if [ -L "$t" ]; then set -- --symlink "$(readlink "$t")" "$t" "$@"
  elif [ -d "$t" ]; then set -- --ro-bind "$t" "$t" "$@"; fi
done
set -- bwrap --unshare-all --unshare-user NET --die-with-parent --new-session \
  --ro-bind /usr /usr --ro-bind-try /opt /opt --ro-bind /etc /etc --proc /proc --dev /dev \
  --tmpfs /tmp --tmpfs /run RESOLV \
  --bind "$h" "$HOME" "$@"
"#;

/// Where `/etc/resolv.conf` may lead. The files alone: next to them is the resolver's socket, which would
/// answer, and so carry data out, whatever the network flags say.
const RESOLV: [&str; 3] = ["/run/systemd/resolve/stub-resolv.conf", "/run/systemd/resolve/resolv.conf", "/run/NetworkManager/resolv.conf"];

/// The wrap for a command in the current directory. `jail` is the checkout and its network, `own` the folders of the
/// machine's `path` setting, as shell words.
pub fn wrap(jail: Option<(&str, &Net)>, mb: u64, own: &[String]) -> String {
    let Some((dir, net)) = jail else { return cap(mb) };
    let mut s = format!("d={}\nsrt=\n{}", quote(dir), HOME.replace("OWN", &own.join(" ")));
    // srt makes namespaces of its own, and keeps the command from making more.
    let flags = match net {
        Net::None => "--disable-userns",
        Net::Registries(_) => "--share-net",
        Net::All => "--disable-userns --share-net",
    };
    if let Net::Registries(more) = net {
        s += &SRT.replace("SETTINGS", &quote(&settings(dir, more)));
    }
    let resolv = match net {
        Net::None => String::new(),
        _ => RESOLV.map(|f| format!("--ro-bind-try {f} {f}")).join(" "),
    };
    s + &JAIL.replace(" NET ", &format!(" {flags} ")).replace("RESOLV", &resolv) + &cap(mb)
}

/// srt's settings. The jail around it already decides what can be read and written.
fn settings(dir: &str, more: &[String]) -> String {
    let hosts: Vec<String> = REGISTRIES.iter().map(|h| json_str(h)).chain(more.iter().map(|h| json_str(h))).collect();
    format!(
        "{{\"network\":{{\"allowedDomains\":[{}],\"deniedDomains\":[]}},\"filesystem\":{{\"denyRead\":[],\"allowWrite\":[{},\"~\",\"/tmp\"],\"denyWrite\":[]}}}}",
        hosts.join(","),
        json_str(dir)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn the_jails_path_has_folders_under_home_but_never_home() {
        let home = Scratch::new("jail-path");
        for d in ["a/bin", "b c/bin", "repo", ".ssh", "x", "pnpm", "own", ".local/share/mise/installs/rg/14"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(&home, home.join("me")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("x/bin")).unwrap();
        let h = home.display().to_string();
        let path = format!("{h}/a/bin:{h}/none/bin:{h}:{h}/:{h}/.:{h}//:{h}/./:{h}/me:{h}/a/..:{h}/b c/bin:{h}/.ssh:{h}/x/bin:{h}/pnpm:{h}/own:{h}/x:{h}/.local/share/mise/installs/rg/14:/usr/bin:/bin");
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("d={h}/repo\n{}printf %s \"$jp\"", HOME.replace("OWN", &format!("'{h}/own'")))])
            .envs([("HOME", h.as_str()), ("PATH", &path)])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{h}/a/bin:{h}/b c/bin:{h}/pnpm:{h}/own:{h}/.local/share/mise/installs/rg/14:/usr/bin:/bin"));
    }

    /// The variable is whoever's started pud, and what it names is mounted.
    #[test]
    fn only_a_rustup_folder_is_mounted_for_rustup_home() {
        use std::os::unix::fs::PermissionsExt;
        let home = Scratch::new("jail-rustup");
        for d in [".ssh", "repo/.git", "bin", ".rustup", "opt/rustup", "l"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("l/rustup")).unwrap();
        std::fs::write(home.join("bin/bwrap"), "#!/bin/sh\necho \"$*\"\n").unwrap();
        std::fs::set_permissions(home.join("bin/bwrap"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let h = home.display().to_string();
        let args = |rustup: &str| {
            let script = wrap(Some((&format!("{h}/repo"), &Net::None)), 0, &[]);
            let path = format!("{h}/bin:/usr/bin:/bin");
            let out = std::process::Command::new("/bin/sh").args(["-c", &script, "sh", "true"]).envs([("HOME", h.as_str()), ("PATH", &path), ("RUSTUP_HOME", rustup)]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let mount = |d: &str| format!("--ro-bind {d} {d} ");
        for bad in [h.clone(), format!("{h}/.ssh"), format!("{h}/l/rustup"), "/home".into(), "/".into()] {
            let a = args(&bad);
            assert!(!a.contains(&mount(&bad)) && a.contains(&mount(&format!("{h}/.rustup"))), "{bad}: {a}");
        }
        let own = format!("{h}/opt/rustup");
        assert!(args(&own).contains(&mount(&own)));
    }

    #[test]
    fn each_network_has_its_flags_and_no_cap_is_plain() {
        assert_eq!(wrap(None, 0, &[]), "exec \"$@\"\n");
        assert!(wrap(None, 900, &[]).contains("-p MemoryMax=900M -p MemorySwapMax=0"));
        let of = |net: Net| wrap(Some(("/c/x", &net)), 0, &[]);
        let (none, some, all) = (of(Net::None), of(Net::Registries(vec!["github.com".into()])), of(Net::All));
        assert!(none.contains("--unshare-user --disable-userns --die") && !none.contains("--settings"), "{none}");
        assert!(all.contains("--disable-userns --share-net --die") && !all.contains("--settings"), "{all}");
        assert!(!none.contains("/run/systemd") && !all.contains("resolve ") && all.contains("/run/systemd/resolve/resolv.conf"), "{all}");
        // The jail around srt has the network, so srt must be there or nothing runs.
        assert!(some.contains("--unshare-user --share-net --die") && some.contains("--settings") && some.contains("exit 125"), "{some}");
        assert!(some.contains("\"sum.golang.org\",\"github.com\"]") && !none.contains("NET ") && !some.contains("SETTINGS"), "{some}");
    }
}
