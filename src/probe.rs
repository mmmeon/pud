//! What a machine has free right now, read by a shell snippet so nothing needs installing there.

use crate::card;
use crate::config::Machine;
use crate::harness;
use crate::heavy;
use crate::place;
use crate::report;
use crate::session::Session;
use crate::slot;
use crate::ssh;
use crate::tree;
use crate::usage;
use std::collections::HashMap;
use std::process::Command;

/// For another machine: `own_heavy=<n>`, or `own_heavy=default`, from the table that its own machines.toml has for
/// itself, the first without `ssh` or `allow`. Nothing else of that file is sent.
const OWN_HEAVY: &str = r#"awk '
function fin() { if (t && !s) { print "own_heavy=" (h == "" ? "default" : h); f = 1 } }
/^[ \t]*\[/ { fin(); if (f) exit; t = ($0 ~ /^[ \t]*\[\[machine\]\]/); s = 0; h = ""; next }
t && /^[ \t]*(ssh|allow)[ \t]*=/ { s = 1 }
t && /^[ \t]*heavy[ \t]*=/ { sub(/^[^=]*=[ \t]*/, ""); sub(/[^0-9].*/, ""); h = $0 }
END { if (!f) fin() }' "${XDG_CONFIG_HOME:-$HOME/.config}/pud/machines.toml" 2>/dev/null
"#;

/// POSIX sh, Linux `/proc`. Prints `key=value` lines. A live Claude session is a
/// `<dir>/sessions/<pid>.json` in one of the Claude config dirs (`$PUD_CLAUDE_DIRS`, one per line,
/// which `run` sets first with `Machine::dirs_sh`) whose
/// pid is running; `pud_sessions` counts only those whose `tmux` field names a tmux session
/// starting `pud-` (started by pud). A `report=` line follows a session that has one (`report::SCRIPT`), and `card=` and `answered=` lines one that has a card (`card::SCRIPT`). Each live session file is also printed whole as one
/// `session=<json>` line. A file whose `pidDomain` names another pid namespace (claudejail) is
/// printed as `jail=<json>`, with an `nsproc=<host pid> <inode> <ns pid>` line per process in
/// that namespace, and `harness::assemble` decides which are live. `linger=` is `yes`, `no`, or
/// empty without loginctl; a `task=<tmux session> <@pud_task>` line comes per tmux session, and an
/// `agent=` line with `@pud_harness` and `@pud_agent`. Then the other harnesses' facts:
/// `piscope=`/`pirun=` for live pi-run runs, `agentproc=` for processes whose args name an agent
/// (`PUD_PS` stands in for `ps` here too), `pane=` for each tmux pane and its foreground process
/// (`/proc/<pane_pid>/stat` field 8, then that process's comm and cmdline); `tmux -u`, as without a UTF-8 locale it
/// prints a tab as `_`. `run` follows it with
/// `heavy::script()`, the process list for heavy jobs (`proc=` lines), which also gives the tree.
///
/// For `tree`: a `kid=<pid> <ppid> <rss_kb> <secs> <flags> <args>` line for every process
/// under an agent process (by the agentproc name filter, or a live session's pid), leaving out
/// the probe itself, its descendants and its ancestors; flag `s` marks a shell from Claude's Bash
/// tool (its args cut to the program and `&& eval '<command>'…`), `l` a listening TCP socket
/// (`/proc/<p>/fd` against `/proc/<p>/net/tcp*`). `PUD_PS_TREE`, set to a file, stands in for
/// `ps -e -o pid=,ppid=,rss=,etimes=,args=`; with only `PUD_PS` set (tests) there are no `kid=`
/// lines. A `cpu=<pid> <ticks> <start>` line follows with the CPU time it and its ended children took, and when it
/// started (ticks since boot), where `/proc` says.
/// `disk_free_kb=` is what `df` says is free where `$HOME` is, `cache_free_kb=` where pud's copies are.
/// `tmp_kb=` is what `/tmp` holds, only where it is a tmpfs of its own; `PUD_TMP_KB` stands in for it beside `PUD_LOAD`.
/// `usage=` is a line of pud's `usage` file there, and `usage_dir=` the inode of the Claude config directory that a new
/// session would use, found as `start` does.
/// With `PUD_TREE` set (`run_tree`), each session file's subagents follow it as
/// `sub=<session id>\t<agent-id>\t<meta.json>` lines, then `subt=<session id>\t<agent-id>\tstart|wrote\t<when>`: the time of
/// its first prompt (ISO 8601) and when its transcript was last written (s). Not with `PUD_LEAN`.
/// Without `PUD_TREE` or `PUD_LEAN`, `subn=<session id>\t<agent-id>` is only which of them run.
///
/// Without `/proc` (macOS), or with `PUD_NOPROC` set (tests): load and memory come from `sysctl`
/// and `vm_stat`, a session is live when `kill -0` says so, and panes are read with `ps`. Sessions
/// in another pid namespace, pi-run runs, listening sockets and agents' directories are not seen.
pub const SCRIPT: &str = r##"
echo os=$(uname -s)
echo arch=$(uname -m)
echo cores=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN)
df -Pk "$HOME" 2>/dev/null | awk 'NR == 2 {print "disk_free_kb=" $4}'
c=${XDG_CACHE_HOME:-$HOME/.cache}
[ -d "$c" ] || c=$HOME
df -Pk "$c" 2>/dev/null | awk 'NR == 2 {print "cache_free_kb=" $4}'
noproc=
et=etimes
if [ -n "$PUD_LOAD" ]; then
  printf 'load=%s\nmem_total_kb=%s\nmem_avail_kb=%s\n' "$PUD_LOAD" "${PUD_MEM_KB:-16000000}" "$((${PUD_MEM_KB:-16000000} - 2000000))"
  [ -z "$PUD_TMP_KB" ] || echo "tmp_kb=$PUD_TMP_KB"
elif [ -r /proc/loadavg ] && [ -z "$PUD_NOPROC" ]; then
  awk '$2 == "/tmp" {t = $3} END {exit t != "tmpfs"}' /proc/mounts 2>/dev/null && df -Pk /tmp 2>/dev/null | awk 'NR == 2 {print "tmp_kb=" $3}'
  read l1 rest < /proc/loadavg && echo load=$l1
  awk '/^MemTotal:/{print "mem_total_kb=" $2} /^MemAvailable:/{print "mem_avail_kb=" $2} /^SwapTotal:/{t = $2} /^SwapFree:/{print "swap_used_kb=" t - $2} /^Zswap:/{print "zswap_kb=" $2}' /proc/meminfo
  for k in memory cpu io; do
    awk -v k=$k '{split($3, a, "="); v[$1] = a[2]} END {if (NR) print "stall=" k, v["some"] + 0, v["full"] + 0}' /proc/pressure/$k 2>/dev/null
  done
  cat /sys/block/zram*/mm_stat 2>/dev/null | awk '{n += $3} END {printf "zram_kb=%d\n", n / 1024}'
else
  noproc=1
  et=etime
  sysctl -n vm.loadavg | tr , . | awk '{print "load=" $2}'
  sysctl -n hw.memsize | awk '{printf "mem_total_kb=%d\n", $1 / 1024}'
  vm_stat | awk '/page size of/{for (i = 1; i < NF; i++) if ($i == "of") s = $(i + 1)} /^Pages (free|inactive|speculative):/{n += $NF} END {printf "mem_avail_kb=%d\n", n * s / 1024}'
fi
alive() { if [ -n "$noproc" ]; then kill -0 "$1" 2>/dev/null; else [ -d "/proc/$1" ]; fi; }
n=0
q=0
T=$(printf '\t')
myns=$(readlink /proc/$$/ns/pid 2>/dev/null | sed -n 's/^pid:\[\([0-9]*\)\]$/\1/p')
want=
dirs=
roots=
subs() {
  [ -n "$PUD_TREE" ] || { [ -n "$PUD_LEAN" ] || subn "$1" "$2"; return 0; }
  sid=$(sed -n 's/.*"sessionId":"\([^"/]*\)".*/\1/p' "$2")
  # An agent can write these names, and a line break in one would start a line of its own here.
  case $sid in ''|*[!A-Za-z0-9_-]*) return 0;; esac
  for m in "$1"/projects/*/"$sid"/subagents/agent-*.meta.json; do
    [ -f "$m" ] || continue
    a=${m##*/}
    a=${a%.meta.json}
    case $a in *[!A-Za-z0-9_-]*) continue;; esac
    t=$(tr -d '\n\t' < "$m" | head -c 65536)
    # One that a dead session left never says finished: its transcript is quiet, unlike that of one at work.
    case $t in *'"finished":true'*|*'"stoppedByUser":true'*) ;; *) [ -z "$(find "${m%.meta.json}.jsonl" -mmin +30 2>/dev/null)" ] || a="$a quiet";; esac
    printf 'sub=%s\t%s\t%s\n' "$sid" "$a" "$t"
  done
  [ -z "$PUD_LEAN" ] || return 0
  # One grep for all, as a session can have hundreds. What was copied in before the first prompt can be older than the agent.
  for m in "$1"/projects/*/"$sid"/subagents; do
    [ -d "$m" ] && [ ! -L "$m" ] || continue
    (cd "$m" 2>/dev/null || exit
     LC_ALL=C grep -D skip -H -m 1 '"type":"user"' agent-*.jsonl 2>/dev/null | LC_ALL=C sed -n "s/^\(agent-[^.:]*\)\.jsonl:.*\"timestamp\":\"\([^\"]*\)\".*/subt=$sid$T\1${T}start$T\2/p"
     { stat -c "subt=$sid$T%n${T}wrote$T%Y" agent-*.jsonl || stat -f "subt=$sid$T%N${T}wrote$T%m" agent-*.jsonl; } 2>/dev/null | grep '^subt=')
  done
}
# Which run, by the same rules: one grep for all, then a look only at those that do not say that they are over.
subn() {
  sid=$(sed -n 's/.*"sessionId":"\([^"/]*\)".*/\1/p' "$2")
  case $sid in ''|*[!A-Za-z0-9_-]*) return 0;; esac
  for m in "$1"/projects/*/"$sid"/subagents; do
    [ -d "$m" ] && [ ! -L "$m" ] || continue
    (cd "$m" 2>/dev/null || exit
     LC_ALL=C grep -D skip -L -e '"finished":true' -e '"stoppedByUser":true' agent-*.meta.json 2>/dev/null | while IFS= read -r a; do
       case $a in agent-*.meta.json) ;; *) continue;; esac
       case ${a%.meta.json} in *[!A-Za-z0-9_-]*) continue;; esac
       # Longer than `subs` reads, so not in the list either.
       [ -f "$a" ] && [ "$(tr -d '\n\t' < "$a" | wc -c)" -le 65536 ] && LC_ALL=C grep -q -e '"agentType":"' -e '"description":"' "$a" || continue
       [ -n "$(find "${a%.meta.json}.jsonl" -mmin +30 2>/dev/null)" ] || printf 'subn=%s\t%s\n' "$sid" "${a%.meta.json}"
     done)
  done
}
while IFS= read -r d; do
  [ -n "$d" ] && [ -d "$d/sessions" ] || continue
  r=$(cd "$d" && pwd -P)
  case "$dirs" in *"|$r|"*) continue;; esac
  dirs="$dirs|$r|"
  for f in "$d"/sessions/*.json; do
    [ -e "$f" ] || continue
    p=$(sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$f")
    [ -n "$p" ] || continue
    i=$(sed -n 's/.*"pidDomain":"[^"]*pid:\[\([0-9]*\)\]".*/\1/p' "$f")
    if [ -n "$i" ] && [ -n "$myns" ] && [ "$i" != "$myns" ]; then
      printf 'jail=%s\n' "$(tr -d '\n' < "$f")"
      subs "$d" "$f"
      case " $want " in *" $i "*) ;; *) want="$want $i";; esac
      continue
    fi
    alive "$p" || continue
    n=$((n+1))
    printf 'session=%s\n' "$(tr -d '\n' < "$f")"
    roots="$roots $p"
    subs "$d" "$f"
    command -v report_of >/dev/null 2>&1 && report_of "$d" "$f"
    t=$(sed -n 's/.*"tmux":"\([^"]*\)".*/\1/p' "$f")
    case "$t" in pud-*) q=$((q+1));; esac
  done
done <<PUD_DIRS
$PUD_CLAUDE_DIRS
PUD_DIRS
if [ -n "$want" ]; then
  ls -l /proc/[0-9]*/ns/pid 2>/dev/null | sed -n 's#.*/proc/\([0-9]*\)/ns/pid -> pid:\[\([0-9]*\)\]$#\1 \2#p' |
  while read -r h i; do
    case " $want " in *" $i "*) printf 'nsproc=%s %s %s\n' "$h" "$i" "$(sed -n 's/^NSpid:.*[[:space:]]\([0-9][0-9]*\)$/\1/p' "/proc/$h/status" 2>/dev/null)";; esac
  done
fi
echo sessions=$n
echo pud_sessions=$q
if command -v claude >/dev/null 2>&1; then echo claude=1; else echo claude=0; fi
if command -v tmux >/dev/null 2>&1; then
  echo tmux=1
  # display-message starts no server. Without an answer 0, but only when no server of ours runs: its socket may be gone.
  s=$(tmux display-message -p '#{pid}' 2>/dev/null)
  if [ -n "$s" ]; then echo "tmuxpid=$s"
  elif ! ps -u "$(id -u)" -o comm= 2>/dev/null | grep -q '^\(.*/\)\{0,1\}tmux: server\|^\(.*/\)\{0,1\}tmux$'; then echo tmuxpid=0; fi
else echo tmux=0; fi
# The rest of this script is read first: pud still writes it when pipes are small, and would take a broken one for a failure.
[ -z "$PUD_LEAN" ] || { cat >/dev/null; exit 0; }
u=${XDG_STATE_HOME:-$HOME/.local/state}/pud/usage
if [ -s "$u" ]; then
  head -c 4096 "$u" | sed 's/^/usage=/'
  echo
  cc=${CLAUDE_CONFIG_DIR:-}
  [ -n "$cc" ] || cc=$(tmux show-environment -g CLAUDE_CONFIG_DIR 2>/dev/null | sed -n 's/^CLAUDE_CONFIG_DIR=//p')
  ls -di "${cc:-$HOME/.claude}/." 2>/dev/null | awk '{print "usage_dir=" $1}'
fi
echo linger=$(loginctl show-user "${USER:-$(id -un)}" -p Linger --value 2>/dev/null)
tmux -u list-sessions -F 'task=#{session_name} #{@pud_task}' 2>/dev/null || true
tmux -u list-sessions -F "agent=#{session_name}$T#{@pud_harness}$T#{@pud_agent}" 2>/dev/null || true
pr="${XDG_STATE_HOME:-$HOME/.local/state}/pi-run/runs"
if [ -d "$pr" ]; then
  s=$(grep -sH 'pi-run-' /proc/[0-9]*/cgroup 2>/dev/null | sed -n 's#^/proc/\([0-9]*\)/cgroup:.*/pi-run-\([0-9]\{8\}-[0-9]\{6\}-[0-9a-f]*\)-[0-9]*\.scope.*#\1 \2#p')
  [ -n "$s" ] && printf '%s\n' "$s" | sed 's/^/piscope=/'
  printf '%s\n' "$s" | awk 'NF && !seen[$2]++ {print $2}' | while read -r id; do
    for d in "$pr/$id"-*; do
      [ -f "$d/task.md" ] || continue
      lo=$(printf '%s\n' "$s" | awk -v id="$id" '$2 == id {print $1}' | sort -n | head -n 1)
      pp=$(sed 's/.*) //' "/proc/$lo/stat" 2>/dev/null | cut -d' ' -f2)
      c=$(readlink "/proc/$pp/cwd" 2>/dev/null)
      g=$(sed -n 's/^ *"repo": *"\([^"]*\)".*/\1/p' "$d/meta.json" 2>/dev/null | head -n 1)
      st=$(stat -c %Y "$d/task.md" 2>/dev/null)
      l=$(head -n 1 "$d/task.md" | tr '\t\r' '  ' | cut -c1-200)
      printf 'pirun=%s\t%s\t%s\t%s\t%s\n' "${d##*/}" "$st" "$c" "$g" "$l"
    done
  done
fi
db="${XDG_DATA_HOME:-$HOME/.local/share}/opencode/opencode.db"
command -v sqlite3 >/dev/null 2>&1 && [ -f "$db" ] || db=
# What the command of a pud run started is that run's, such as the stand-ins of a test suite, and no agent of the owner's.
# One that is the command itself is: between it and the run are only shells and the jail. A run that this probe is in
# itself counts as none, as it has no others to show.
rl=${XDG_CACHE_HOME:-$HOME/.cache}/pud/run
rc=$(cd "$rl" 2>/dev/null && pwd -P)
if [ -n "$PUD_PS" ]; then cat "$PUD_PS"; else ps -e -o pid=,ppid=,rss=,args= 2>/dev/null; fi | PUD_RL=$rl PUD_RC=${rc:-$rl} awk -v me=$$ '
{ a = $0; sub(/^ *[0-9]+ +[0-9]+ +[0-9]+ */, "", a); up[$1] = $2; b = a; sub(/ -- .*/, "", b)
  if (b ~ /^([^ ]*\/)?bwrap / && (index(b, " --chdir " ENVIRON["PUD_RL"] "/") || index(b, " --chdir " ENVIRON["PUD_RC"] "/"))) run[$1] = 1
  # pud here, and the shell that holds the script of a run, on any machine.
  if (a ~ /^([^ ]*\/)?pud (--config [^ ]+ )?run(-jailed)? /) run[$1] = 1
  if (a ~ /^([^ ]*\/)?[a-z]*sh -[a-z]*c /) { thin[$1] = 1; if (index(a, "pud-peak-")) run[$1] = 1 }
  if (b ~ /^([^ ]*\/)?(bwrap|systemd-run|setsid|env|nice|timeout) / || b ~ /^([^ ]*\/node )?[^ ]*\/sandbox-runtime\//) thin[$1] = 1 }
a ~ /(^|[ \/])(claude|pi|opencode|codex|gemini|goose|aider|claude-code|pi-coding-agent|gemini-cli|opencode-ai)([ .\/@]|$)/ { id[++n] = $1; line[n] = substr(a, 1, 400) }
END { for (p = me; (p in up) && d++ < 64; p = up[p]) delete run[p]
  for (i = 1; i <= n; i++) {
    own = far = theirs = d = 0
    for (p = up[id[i]]; (p in up) && d++ < 64; p = up[p]) if (p in run) { own = 1; if (far) theirs = 1 } else if (!(p in thin)) far = 1
    if (!theirs) print id[i], up[id[i]], own, line[i]
  } }' |
{
case $(pwd -P)/ in "$rc"/*) rc=;; esac
while read -r p pp own a; do
  m= c= av=$a
  if [ -z "$PUD_PS" ] && [ -r "/proc/$p/cmdline" ]; then
    m=$(cat "/proc/$p/comm" 2>/dev/null)
    c=$(readlink "/proc/$p/cwd" 2>/dev/null)
    [ -z "$rc" ] || [ "$own" = 1 ] || case $c in "$rc"/*) continue;; esac
    av=$(tr '\0\n\t' '\037\036 ' < "/proc/$p/cmdline" 2>/dev/null | head -c 2048)
  fi
  t=
  case "$av" in *opencode*) [ -n "$db" ] && [ -n "$c" ] && t=$(sqlite3 -readonly -cmd '.timeout 300' "$db" </dev/null "select title from session where directory = '$(printf %s "$c" | sed "s/'/''/g")' order by time_updated desc limit 1;" 2>/dev/null | head -n 1 | tr '\t' ' ');; esac
  printf 'agentproc=%s %s\t%s\t%s\t%s\t%s\n' "$p" "$pp" "$m" "$c" "$t" "$av"
done
}
if [ -n "$PUD_PS_TREE" ]; then cat "$PUD_PS_TREE"; elif [ -z "$PUD_PS" ]; then ps -e -o "pid=,ppid=,rss=,$et=,args=" 2>/dev/null; fi | awk -v me=$$ -v roots=" $roots " '
function secs(t,  d, q, n, i, s) { if (split(t, q, "-") == 2) { d = q[1]; t = q[2] } n = split(t, q, ":"); for (i = 1; i <= n; i++) s = s * 60 + q[i]; return d * 86400 + s }
{ id[++n] = $1; pp[$1] = $2; head[$1] = $1 " " $2 " " $3 " " secs($4); a = $0; sub(/^ *[0-9]+ +[0-9]+ +[0-9]+ +[0-9:-]+ */, "", a); args[$1] = a
  if (a ~ /(^|[ \/])(claude|pi|pi-run|opencode|codex|gemini|goose|aider|claude-code|pi-coding-agent|gemini-cli|opencode-ai)([ .\/@]|$)/) root[$1] = 1 }
END {
  x = me; while ((x in pp) && !(x in up)) { up[x] = 1; x = pp[x] }
  for (i = 1; i <= n; i++) {
    p = id[i]; if (p in up) continue
    q = pp[p]; under = 0; d = 0
    while (q != "" && q != 0 && d++ < 64) {
      if (q == me) { under = 0; break }
      if ((q in root) || index(roots, " " q " ")) under = 1
      if (!(q in pp)) break
      q = pp[q]
    }
    if (!under) continue
    a = args[p]; f = "-"
    if (a ~ /shell-snapshots\/snapshot-/) { f = "s"; k = index(a, "&& eval '\''"); w = a; sub(/ .*/, "", w); a = k ? w " " substr(a, k) : w }
    print head[p], f, substr(a, 1, 600)
  }
}' |
while read -r p pp r e f a; do
  if [ -z "$PUD_PS_TREE$PUD_PS" ]; then
    s=$(ls -l "/proc/$p/fd" 2>/dev/null | sed -n 's/.*socket:\[\([0-9]*\)\]$/\1/p' | tr '\n' ' ')
    if [ -n "$s" ] && cat "/proc/$p/net/tcp" "/proc/$p/net/tcp6" 2>/dev/null | awk -v s=" $s" '$4 == "0A" && index(s, " " $10 " ") { f = 1 } END { exit !f }'; then
      case "$f" in -) f=l;; *) f="${f}l";; esac
    fi
  fi
  printf 'kid=%s %s %s %s %s %s\n' "$p" "$pp" "$r" "$e" "$f" "$a"
  [ -z "$PUD_PS_TREE$PUD_PS" ] || continue
  st=
  { read -r st < "/proc/$p/stat"; } 2>/dev/null
  set -- ${st##*) }
  case "${12}${13}${14}${15}" in ''|*[!0-9]*) ;; *) echo "cpu=$p $((${12} + ${13} + ${14} + ${15})) ${20}";; esac
done
tmux -u list-panes -a -F "#{session_name}:#{window_id}.#{pane_id}$T#{pane_pid}$T#{pane_current_path}" 2>/dev/null |
while IFS="$T" read -r t pp c; do
  if [ -n "$noproc" ]; then
    fg=$(ps -o tpgid= -p "$pp" 2>/dev/null | tr -d ' ')
    case "$fg" in ''|-*|0) fg=$pp;; esac
    m=$(ps -o comm= -p "$fg" 2>/dev/null)
    av=$(ps -o args= -p "$fg" 2>/dev/null | tr ' \n\t' '\037\036 ' | head -c 2048)
    printf 'pane=%s\t%s\t%s\t%s\t%s\t%s\n' "$t" "$pp" "$c" "$fg" "${m##*/}" "$av"
    continue
  fi
  [ -r "/proc/$pp/stat" ] || continue
  fg=$(sed 's/.*) //' "/proc/$pp/stat" | cut -d' ' -f6)
  case "$fg" in ''|-*|0) fg=$pp;; esac
  m=$(cat "/proc/$fg/comm" 2>/dev/null)
  av=$(tr '\0\n\t' '\037\036 ' < "/proc/$fg/cmdline" 2>/dev/null | head -c 2048)
  printf 'pane=%s\t%s\t%s\t%s\t%s\t%s\n' "$t" "$pp" "$c" "$fg" "$m" "$av"
done
"##;

/// Shares of the last 60 s in percent (`avg60`). Memory and I/O are the time when everything that could run
/// waited (`full`); for the CPU, where that says nothing, it is the time when something waited (`some`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Stall {
    pub memory: f64,
    pub cpu: f64,
    pub io: f64,
}

/// Where a stall on `kind` begins to matter.
fn stall_line(kind: &str) -> f64 {
    match kind {
        "memory" => place::STALL_MEM_WARN,
        "io" => place::STALL_IO_WARN,
        _ => place::STALL_CPU_WARN,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub os: String,
    pub arch: String,
    pub cores: u32,
    pub load: f64,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    /// What is swapped out, and the memory that zram and zswap use to hold it: part of the used memory already.
    /// 0 on a Mac, which is not measured.
    pub swap_used_kb: u64,
    pub zram_kb: u64,
    /// What `/tmp` holds where it is a tmpfs, so in memory or swap: `None` elsewhere. Its pages are in the used memory
    /// already, as `MemAvailable` leaves them out, or in `swap_used_kb`: never add it.
    pub tmp_kb: Option<u64>,
    /// How much of the last minute work stood still for want of something, from `/proc/pressure`; zeros where
    /// the kernel does not say (a Mac, or one built without it).
    pub stall: Stall,
    /// Free disk where `$HOME` is; `None` when `df` did not say.
    pub disk_free_kb: Option<u64>,
    /// The same where pud's copies are, for the floor of a run.
    pub cache_free_kb: Option<u64>,
    /// Every live Claude session on the machine.
    pub sessions: u32,
    /// Those started by pud; only these count against the budget.
    pub pud_sessions: u32,
    pub claude: bool,
    pub tmux: bool,
    /// The pid of the tmux server there, 0 when none runs; `None` without tmux, or when it runs and does not answer.
    pub tmux_pid: Option<u32>,
    /// systemd lingering for the user; `None` when unknown (no loginctl).
    pub linger: Option<bool>,
    /// (tmux session, `@pud_task`) for each tmux session that has one, set by `pud start`.
    pub tasks: Vec<(String, String)>,
    /// Every live Claude session, from its session file: claude's own and claudejail's.
    pub list: Vec<Session>,
    /// Every other harness's live sessions: pi-run, opencode, agent processes and tmux panes
    /// whose foreground is a known agent (`harness::assemble`). Shown by `pud ls`, read and
    /// attach; not by wait, send or stop, which need a session file's status.
    pub others: Vec<Session>,
    /// Heavy jobs (automated browsers, builds) that count against the heavy budget, from the `proc=` lines.
    pub heavy: Vec<heavy::Count>,
    /// `heavy` in the machine's own machines.toml: `None` when it has none or was not asked (this machine),
    /// `Some(None)` when that file leaves it to the default.
    pub own_heavy: Option<Option<u32>>,
    /// How many of those jobs run under no `pud run` slot. One slot can hold several.
    pub unasked: u32,
    /// The same jobs one by one, each with who holds it.
    pub heavy_jobs: Vec<heavy::Job>,
    /// The browsers that count against no budget here (`heavy::Job::open`, on a `big` machine), in none of the
    /// lists above. Their memory counts in the machine's as any other.
    pub open_browsers: Vec<heavy::Job>,
    /// The copies of `pud run` there that hold build files, by name (`offload::built_script`).
    pub built: Vec<String>,
    /// What pud's copies there took in all when a run last looked.
    pub copies_kb: Option<u64>,
    /// The held slots of the owner's cargo wrapper there.
    pub cargo_slots: Vec<slot::Cargo>,
    /// The heavy slots held there (`slot`).
    pub slots: u32,
    /// The runs waiting for one, or sending to it, by their number (`slot::Ticket`).
    pub tickets: Vec<u64>,
    /// How many of `tickets` come before the run that asks. `pud run` fills it in.
    pub ahead: u32,
    /// (pid, memory) of each session with what it started, heavy jobs left out (`heavy::beside`).
    pub session_kb: Vec<(u32, u64)>,
    /// What work in the repo asked about took before; whoever asks fills it in (`cost::fill`).
    pub past: Option<crate::cost::Past>,
    /// What sessions there said of the Claude usage limit, and the config directory a new one would have.
    pub readings: Vec<usage::Reading>,
    pub usage_dir: Option<u64>,
    /// The usage of the account that the session asked about has; whoever asks about sessions or subagents fills it in
    /// (`usage::fill`, `usage::here`). `None` is unknown, and holds nothing back.
    pub usage: Option<usage::Usage>,
    /// Processes under agent processes, from `kid=` lines (`tree::groups` sorts them per session).
    pub kids: Vec<tree::Kid>,
    /// (session id, subagent), from `sub=` lines; only from `run_tree`.
    pub subs: Vec<(String, tree::Subagent)>,
    /// (session id, the id of a subagent of its that runs), from `subn=` lines; not from `run_tree`.
    pub subs_running: Vec<(String, String)>,
}

impl Probe {
    /// "memory 96% used with swap, load 0.40 per core, stalled 31% on memory" (the last only when it is over its line).
    pub fn pressure(&self) -> String {
        let swap = if self.mem_swaps() { " with swap" } else { "" };
        let (kind, share) = self.worst_stall();
        let stall = if share > stall_line(kind) { format!(", stalled {share:.0}% on {kind}") } else { String::new() };
        format!("memory {}% used{swap}, load {:.2} per core{stall}", self.mem_used_pct(), self.load_per_core())
    }

    /// What work waits for most, each measured against its own line, as a wait for memory is worse than one for the CPU.
    pub fn worst_stall(&self) -> (&'static str, f64) {
        let s = self.stall;
        let mut all = [("memory", s.memory), ("io", s.io), ("cpu", s.cpu)];
        all.sort_by(|a, b| (b.1 / stall_line(b.0)).total_cmp(&(a.1 / stall_line(a.0))));
        all[0]
    }

    /// 32 GB of memory or more: the default heavy budget is larger, and an open agent-browser takes no slot of it.
    /// Such a machine reports a little under 32 GiB, so the line sits at 30 GiB.
    pub fn big(&self) -> bool {
        self.mem_total_kb >= 30 * 1024 * 1024
    }

    /// Whether swap holds more than the memory it takes to hold it.
    pub fn mem_swaps(&self) -> bool {
        self.swap_used_kb > self.zram_kb
    }

    /// How much of the memory its processes need, what they have in swap included: over 100 when they do not
    /// all fit. Available memory alone looks fine on a machine that keeps going only by swapping.
    pub fn mem_used_pct(&self) -> u32 {
        self.mem_pct_with(0)
    }

    /// `mem_used_pct` once `more_kb` is used too.
    pub fn mem_pct_with(&self, more_kb: u64) -> u32 {
        if self.mem_total_kb == 0 {
            return 100;
        }
        ((self.mem_needed_kb() + more_kb) * 100 / self.mem_total_kb) as u32
    }

    fn mem_needed_kb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_avail_kb) + self.swap_used_kb.saturating_sub(self.zram_kb)
    }

    /// Memory that would still be free with everything in swap back in it.
    pub fn mem_left_kb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_needed_kb())
    }

    pub fn load_per_core(&self) -> f64 {
        self.load / self.cores.max(1) as f64
    }

    /// The `@pud_task` of the tmux session in a `session:@window.%pane` target.
    pub fn task_of(&self, tmux: &str) -> Option<&str> {
        let name = tmux.split(':').next()?;
        self.tasks.iter().find(|(s, _)| s == name).map(|(_, t)| t.as_str())
    }
}

pub fn parse(out: &str) -> Result<Probe, String> {
    let mut p = Probe {
        os: String::new(),
        arch: String::new(),
        cores: 0,
        load: 0.0,
        mem_total_kb: 0,
        mem_avail_kb: 0,
        swap_used_kb: 0,
        zram_kb: 0,
        tmp_kb: None,
        stall: Stall::default(),
        disk_free_kb: None,
        cache_free_kb: None,
        sessions: 0,
        pud_sessions: 0,
        claude: false,
        tmux_pid: None,
        tmux: true, // an older probe output without the key is not held against the machine
        linger: None,
        tasks: vec![],
        list: vec![],
        others: vec![],
        heavy: vec![],
        own_heavy: None,
        unasked: 0,
        heavy_jobs: vec![],
        session_kb: vec![],
        open_browsers: vec![],
        copies_kb: None,
        past: None,
        readings: vec![],
        usage_dir: None,
        usage: None,
        cargo_slots: vec![],
        slots: 0,
        tickets: vec![],
        ahead: 0,
        built: vec![],
        kids: vec![],
        subs: vec![],
        subs_running: vec![],
    };
    let mut slots: Vec<(u32, &str)> = vec![];
    let (mut ages, mut parents) = (HashMap::<u32, u64>::new(), HashMap::<u32, u32>::new());
    let (mut cargo_holders, mut cargo_locks) = (vec![], vec![]);
    let mut cpu = HashMap::new();
    let mut procs: Vec<&str> = vec![];
    let mut facts = harness::Facts::default();
    let mut reports = vec![];
    let mut cards = vec![];
    let mut seen = 0u8;
    for line in out.lines() {
        let Some((k, raw)) = line.split_once('=') else { continue };
        let v = raw.trim();
        let bad = || format!("probe gave {k}={v}");
        match k {
            "os" => p.os = v.to_string(),
            "arch" => p.arch = v.to_string(),
            "cores" => p.cores = v.parse().map_err(|_| bad())?,
            "load" => p.load = v.parse().map_err(|_| bad())?,
            "mem_total_kb" => p.mem_total_kb = v.parse().map_err(|_| bad())?,
            "swap_used_kb" => {
                p.swap_used_kb = v.parse().unwrap_or(0);
                continue;
            }
            "zram_kb" | "zswap_kb" => {
                p.zram_kb += v.parse::<u64>().unwrap_or(0);
                continue;
            }
            "stall" => {
                let mut w = v.split_whitespace();
                let (kind, mut share) = (w.next(), || w.next().and_then(|n| n.parse::<f64>().ok()).filter(|n| (0.0..=100.0).contains(n)).unwrap_or(0.0));
                let (some, full) = (share(), share());
                match kind {
                    Some("memory") => p.stall.memory = full,
                    Some("cpu") => p.stall.cpu = some,
                    Some("io") => p.stall.io = full,
                    _ => {}
                }
                continue;
            }
            "mem_avail_kb" => p.mem_avail_kb = v.parse().map_err(|_| bad())?,
            "sessions" => p.sessions = v.parse().map_err(|_| bad())?,
            "pud_sessions" => p.pud_sessions = v.parse().map_err(|_| bad())?,
            "claude" => p.claude = v == "1",
            "disk_free_kb" => {
                p.disk_free_kb = v.parse().ok();
                continue;
            }
            "tmp_kb" => {
                p.tmp_kb = v.parse().ok();
                continue;
            }
            "cache_free_kb" => {
                p.cache_free_kb = v.parse().ok();
                continue;
            }
            "copies_kb" => {
                p.copies_kb = v.parse().ok();
                continue;
            }
            "usage" => {
                p.readings.extend(usage::Reading::parse(v, crate::session::now_ms() / 1000));
                continue;
            }
            "usage_dir" => {
                p.usage_dir = v.parse().ok();
                continue;
            }
            "own_heavy" => {
                p.own_heavy = Some(v.parse().ok());
                continue;
            }
            "tmuxpid" => {
                p.tmux_pid = v.parse().ok();
                continue;
            }
            "tmux" => {
                p.tmux = v == "1";
                continue; // not counted: `seen` stays the nine original keys
            }
            "linger" => {
                p.linger = match v {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                };
                continue;
            }
            "task" => {
                if let Some((name, task)) = v.split_once(' ')
                    && !task.trim().is_empty()
                {
                    p.tasks.push((name.to_string(), task.trim().to_string()));
                }
                continue;
            }
            "session" => {
                // A file that does not parse is skipped; the count above still includes it.
                p.list.extend(Session::parse(v).ok());
                continue;
            }
            "report" => {
                reports.extend(report::parse(raw));
                continue;
            }
            "card" => {
                cards.extend(card::parse_line(raw));
                continue;
            }
            "answered" => {
                card::mark(&mut cards, raw);
                continue;
            }
            "proc" => {
                procs.push(v);
                let mut w = v.split_whitespace();
                if let (Some(Ok(pid)), Some(Ok(ppid))) = (w.next().map(str::parse), w.next().map(str::parse)) {
                    facts.tree.push((pid, ppid));
                    parents.insert(pid, ppid);
                }
                continue;
            }
            "built" => {
                p.built.push(v.to_string());
                continue;
            }
            "ticket" => {
                p.tickets.extend(v.parse::<u64>().ok());
                continue;
            }
            "age" => {
                if let Some((pid, s)) = v.split_once(' ').and_then(|(p, s)| Some((p.parse().ok()?, s.trim().parse().ok()?))) {
                    ages.insert(pid, s);
                }
                continue;
            }
            "cargoslot" => {
                cargo_holders.push(v);
                continue;
            }
            "cargolock" => {
                cargo_locks.push(v);
                continue;
            }
            "slot" => {
                let (pid, who) = v.split_once(' ').unwrap_or((v, ""));
                slots.extend(pid.parse().ok().map(|pid| (pid, who)));
                continue;
            }
            "jail" => {
                facts.jails.extend(Session::parse(v).ok());
                continue;
            }
            "nsproc" => {
                facts.nsprocs.extend(harness::parse_nsproc(v));
                continue;
            }
            "piscope" => {
                facts.scopes.extend(harness::parse_scope(v));
                continue;
            }
            "pirun" => {
                facts.runs.extend(harness::parse_run(raw));
                continue;
            }
            "agentproc" => {
                facts.procs.extend(harness::parse_proc(raw));
                continue;
            }
            "kid" => {
                p.kids.extend(tree::parse_kid(v));
                continue;
            }
            "cpu" => {
                let n: Vec<u64> = v.split(' ').filter_map(|n| n.parse().ok()).collect();
                if let [pid, ticks, start] = n[..] {
                    cpu.insert(pid as u32, (ticks, start));
                }
                continue;
            }
            "sub" => {
                // Two session files can have one id, as when a jailed one was left by a crash and then resumed.
                if let Some((sid, a)) = tree::parse_sub(raw) {
                    match p.subs.iter_mut().find(|(s, b)| *s == sid && b.id == a.id) {
                        // Of two copies the one that runs.
                        Some(had) if had.1.finished && !a.finished => had.1 = a,
                        Some(_) => {}
                        None => p.subs.push((sid, a)),
                    }
                }
                continue;
            }
            "subn" => {
                let one = raw.trim().split_once('\t').map(|(sid, id)| (sid.to_string(), id.to_string()));
                p.subs_running.extend(one.filter(|one| !p.subs_running.contains(one)));
                continue;
            }
            "subt" => {
                tree::sub_time(&mut p.subs, raw);
                continue;
            }
            "pane" => {
                facts.panes.extend(harness::parse_pane(raw));
                continue;
            }
            "agent" => {
                facts.options.extend(harness::parse_option(raw));
                continue;
            }
            _ => continue,
        }
        seen += 1;
    }
    if p.cores == 0 || p.mem_total_kb == 0 || seen < 9 {
        return Err("probe output incomplete (not Linux?)".to_string());
    }
    let jobs = heavy::list(&procs, &slots.iter().map(|s| s.0).collect::<Vec<_>>());
    (p.open_browsers, p.heavy_jobs) = jobs.into_iter().partition(|j| p.big() && j.open);
    p.heavy = heavy::count(&p.heavy_jobs);
    p.slots = slots.len() as u32;
    p.unasked = p.heavy_jobs.iter().filter(|j| !slots.iter().any(|s| j.pids.contains(&s.0))).count() as u32;
    p.kids.iter_mut().for_each(|k| (k.cpu, k.start) = cpu.get(&k.pid).map_or((None, 0), |c| (Some(c.0), c.1)));
    let before = p.list.len();
    p.others = harness::assemble(&mut p.list, &facts);
    // Matched claudejail sessions, and other harnesses in pud's tmux sessions, count too.
    // One that shows no agent holds no room.
    let pud = |s: &Session| s.tmux.starts_with("pud-") && s.harness != "unknown";
    p.sessions += (p.list.len() - before) as u32;
    p.pud_sessions += p.list[before..].iter().chain(&p.others).filter(|s| pud(s)).count() as u32;
    for j in p.heavy_jobs.iter_mut().chain(&mut p.open_browsers) {
        // The nearest one, so a job under a pi-run that a session started is the pi-run's.
        let live = |pid: &u32| p.list.iter().chain(&p.others).find(|s| s.pid == *pid);
        let slot = |pid: &u32| slots.iter().find(|s| s.0 == *pid).map(|s| s.1.to_string());
        j.by = j.pids.iter().find_map(live).map(Session::short).or_else(|| j.pids.iter().find_map(slot)).unwrap_or_default();
        // A slot is held from before its build shows.
        j.age_s = j.pids.iter().filter(|p| slots.iter().any(|s| s.0 == **p)).chain(j.pids.first()).find_map(|p| ages.get(p)).copied();
    }
    let jobs: Vec<heavy::Job> = p.heavy_jobs.iter().chain(&p.open_browsers).cloned().collect();
    p.session_kb = heavy::beside(&procs, &jobs, &p.list.iter().map(|s| s.pid).collect::<Vec<_>>());
    p.cargo_slots = slot::cargo(&cargo_holders, &cargo_locks);
    for c in &mut p.cargo_slots {
        let up = |pid: &u32| parents.get(pid).copied().filter(|p| *p > 1);
        c.by = c
            .pids
            .iter()
            .flat_map(|&pid| std::iter::successors(Some(pid), up).take(64))
            .find_map(|pid| p.list.iter().chain(&p.others).find(|s| s.pid == pid))
            .map(Session::short)
            .unwrap_or_default();
    }
    // Oldest first, so that none changes its place; those without a time last, in the order of the files.
    p.subs.sort_by_key(|(_, a)| a.started_at.unwrap_or(u64::MAX));
    // A session whose turn is done while a background shell runs under it is not done.
    for s in p.list.iter_mut() {
        if ["idle", "shell"].contains(&s.status.as_str()) {
            s.why = tree::busy_reason(&tree::groups(s.pid, &p.kids)).unwrap_or_default();
        }
        s.report = reports.iter().find(|(id, _)| *id == s.session_id).map(|(_, r)| r.clone());
        s.card = cards.iter().find(|(id, _)| *id == s.session_id).map(|(_, c)| c.clone());
    }
    Ok(p)
}

/// Runs the probe on `m`: locally with `sh`, otherwise over `ssh` (see `ssh::command`).
pub fn run(m: &Machine) -> Result<Probe, String> {
    run_with(m, Look::Plain)
}

/// `run`, plus each session's subagents (`Probe::subs`), for `pud ls --tree`.
pub fn run_tree(m: &Machine) -> Result<Probe, String> {
    run_with(m, Look::Tree)
}

/// Only how strained `m` is, and the sessions with their subagents: for a hook that several ask at once on a busy
/// machine, so no look at processes, sockets or copies.
pub fn run_agents(m: &Machine) -> Result<Probe, String> {
    run_with(m, Look::Agents)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    Plain,
    Tree,
    Agents,
}

fn run_with(m: &Machine, look: Look) -> Result<Probe, String> {
    // Every command but `pud clean` probes first, so this keeps them from asking for a touch.
    if let Some(e) = ssh::needs_login(m) {
        return Err(e);
    }
    let make = || match &m.ssh {
        None => {
            let mut c = Command::new("sh");
            c.arg("-s");
            c
        }
        Some(dest) => {
            let mut c = ssh::command(m, dest, ssh::Mode::Batch);
            c.args(["sh", "-s"]);
            c
        }
    };
    let script = match look {
        Look::Agents => "PUD_TREE=1\nPUD_LEAN=1\n".to_string() + &m.dirs_sh() + SCRIPT,
        _ => if look == Look::Tree { "PUD_TREE=1\n" } else { "" }.to_string() + &m.dirs_sh() + if m.is_local() { "" } else { OWN_HEAVY } + &slot::probe_script() + crate::offload::BUILT_SCRIPT + report::TMP_SH + card::SCRIPT + report::SCRIPT + SCRIPT + &heavy::script(),
    };
    let out = ssh::output(m, Some(script.as_bytes()), make).map_err(|e| format!("cannot run probe: {e}"))?;
    if !out.status.success() {
        return Err(ssh::failure(m, &out, "no output"));
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// Probes every machine at once; results in the same order.
pub fn run_all(machines: &[Machine]) -> Vec<Result<Probe, String>> {
    run_all_with(machines, false)
}

/// `run_all` with `run_tree` when `tree`.
pub fn run_all_with(machines: &[Machine], tree: bool) -> Vec<Result<Probe, String>> {
    let look = if tree { Look::Tree } else { Look::Plain };
    std::thread::scope(|s| {
        let handles: Vec<_> = machines.iter().map(|m| s.spawn(move || run_with(m, look))).collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("probe panicked".to_string())))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::path::Path;

    #[test]
    fn reads_probe_output() {
        let p = parse(
            "os=Linux\narch=x86_64\ncores=12\nload=3.50\nmem_total_kb=14000000\nmem_avail_kb=3500000\nsessions=4\npud_sessions=1\nclaude=1\n",
        )
        .unwrap();
        assert_eq!(p.cores, 12);
        assert_eq!(p.mem_used_pct(), 75);
        // Swap counts, less the part of the used memory that holds it, zram and zswap.
        let swapped = Probe { swap_used_kb: 6_000_000, zram_kb: 2_000_000, ..p.clone() };
        assert_eq!(swapped.mem_used_pct(), 103);
        assert!(swapped.pressure().starts_with("memory 103% used with swap, load"), "{}", swapped.pressure());
        // What /tmp holds is in there already, whether in memory or swapped out.
        let tmp = Probe { tmp_kb: Some(5_000_000), ..swapped.clone() };
        assert_eq!((tmp.mem_used_pct(), tmp.mem_left_kb()), (swapped.mem_used_pct(), swapped.mem_left_kb()));
        assert_eq!(p.stall, Stall::default());
        assert!(p.claude);
        assert_eq!((p.sessions, p.pud_sessions), (4, 1));
        assert!(p.heavy.is_empty());
        assert_eq!(p.linger, None);
    }

    #[test]
    fn reads_the_kernels_stall_figures() {
        let base = "os=Linux\narch=x86_64\ncores=1\nload=0\nmem_total_kb=10\nmem_avail_kb=5\nsessions=0\npud_sessions=0\nclaude=1\n";
        let p = parse(&format!("{base}stall=memory 14.2 9.31\nstall=cpu 40.5 0\nstall=io 3 junk\nstall=disk 1 1\n")).unwrap();
        assert_eq!(p.stall, Stall { memory: 9.31, cpu: 40.5, io: 0.0 });
        assert_eq!(p.pressure(), "memory 50% used, load 0.00 per core, stalled 9% on memory");
        let cpu = |cpu, io| Probe { stall: Stall { memory: 1.0, cpu, io }, ..p.clone() };
        assert!(cpu(61.0, 2.0).pressure().ends_with("stalled 61% on cpu"));
        assert_eq!((cpu(40.0, 2.0).pressure(), cpu(40.0, 2.0).worst_stall()), ("memory 50% used, load 0.00 per core".into(), ("cpu", 40.0)));
        assert!(cpu(55.0, 45.0).pressure().ends_with("stalled 45% on io"), "the one that is over its line");
    }

    #[test]
    fn reads_linger_and_task_labels() {
        let base = "os=Linux\narch=x86_64\ncores=1\nload=0\nmem_total_kb=1\nmem_avail_kb=1\nsessions=0\npud_sessions=0\nclaude=1\n";
        let p = parse(&format!("{base}linger=no\ntask=pud-x-1 14\ntask=main \ntask=pud-y-2 fix the docs\n")).unwrap();
        assert_eq!(p.linger, Some(false));
        assert_eq!(p.task_of("pud-x-1:@1.%2"), Some("14"));
        assert_eq!(p.task_of("pud-y-2:@3.%4"), Some("fix the docs"));
        assert_eq!(p.task_of("main:@0.%0"), None);
        assert_eq!(parse(&format!("{base}linger=yes\n")).unwrap().linger, Some(true));
    }

    #[test]
    fn reads_heavy_jobs_from_proc_lines() {
        let p = parse(
            "os=Linux\narch=x86_64\ncores=12\nload=3.50\nmem_total_kb=14000000\nmem_avail_kb=3500000\nsessions=0\npud_sessions=0\nclaude=1\n\
             proc=1 0 9000\nproc=600 1 50000 cargo test\nproc=601 600 900000 rustc --crate-name pud\nproc=700 1 60000 cargo build\n",
        )
        .unwrap();
        assert_eq!(heavy::summary(&p.heavy), "2 builds");
        assert_eq!(p.heavy[0].rss_kb, 1_010_000);
    }

    #[test]
    fn an_open_agent_browser_takes_no_slot_on_a_big_machine() {
        let at = |kb: u64| {
            parse(&format!(
                "os=Linux\narch=x86_64\ncores=16\nload=0.5\nmem_total_kb={kb}\nmem_avail_kb=9000000\nsessions=0\npud_sessions=0\nclaude=1\n\
                 proc=1 0 9\nproc=5 1 9 agent-browser\nproc=6 5 300 /usr/lib/chromium/chromium --headless=new\nproc=7 6 200 --type=\n\
                 proc=8 1 40 node /n/.bin/playwright test\nproc=9 8 70 /p/headless_shell --headless\nage=6 7300\n"
            ))
            .unwrap()
        };
        let list = |jobs: &[heavy::Job]| jobs.iter().map(|j| (j.name, j.rss_kb, j.age_s)).collect::<Vec<_>>();
        let (shell, test) = (("headless_shell", 70, None), ("playwright", 40, None));
        // The 30 GiB line, and a 32 GB machine, which reports less than 32 GiB.
        for kb in [30 * 1024 * 1024, 32_500_000] {
            let p = at(kb);
            assert_eq!((list(&p.heavy_jobs), heavy::summary(&p.heavy)), (vec![shell, test], "1 browser, 1 build".into()));
            assert_eq!(list(&p.open_browsers), [("chromium", 500, Some(7300))]);
        }
        for kb in [16_000_000, 30 * 1024 * 1024 - 1] {
            let p = at(kb);
            assert_eq!((list(&p.heavy_jobs), heavy::summary(&p.heavy)), (vec![("chromium", 500, Some(7300)), shell, test], "2 browsers, 1 build".into()));
            assert!(p.open_browsers.is_empty());
        }
    }

    #[test]
    fn counts_only_pud_tmux_sessions() {
        let dir = Scratch::new("probe");
        let sessions = dir.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let me = std::process::id();
        for (name, tmux) in [("a", "\"tmux\":\"pud-x:@1.%2\","), ("b", "\"tmux\":\"main:@1.%2\","), ("c", "")] {
            std::fs::write(sessions.join(format!("{name}.json")), format!("{{\"pid\":{me},{tmux}\"kind\":\"interactive\"}}")).unwrap();
        }
        // The script lists tmux sessions: keep it off the owner's server ($TMUX outranks TMUX_TMPDIR).
        let out = Command::new("sh")
            .arg("-c")
            .arg(SCRIPT)
            .env("PUD_CLAUDE_DIRS", &dir)
            .env("TMUX_TMPDIR", &dir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        let p = parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!((p.sessions, p.pud_sessions), (3, 1));
        assert_eq!(p.list.len(), 3);
        assert!(p.list.iter().all(|s| s.pid == me));
    }

    #[test]
    fn joins_every_harness_and_counts_pud_ones() {
        let out = "os=Linux\narch=x86_64\ncores=4\nload=0\nmem_total_kb=1\nmem_avail_kb=1\nsessions=1\npud_sessions=0\nclaude=1\n\
             session={\"pid\":500,\"sessionId\":\"host\",\"status\":\"idle\",\"tmux\":\"main:@1.%1\"}\n\
             jail={\"pid\":3,\"sessionId\":\"jailed\",\"pidDomain\":\"linux:b:pid:[4026532100]\",\"status\":\"waiting\",\"tmux\":\"pud-x-1:@2.%2\"}\n\
             jail={\"pid\":4,\"sessionId\":\"dead\",\"pidDomain\":\"linux:b:pid:[4026532100]\",\"status\":\"idle\"}\n\
             nsproc=610 4026532100 1\nnsproc=611 4026532100 3\n\
             agent=pud-x-1\tclaude\treviewer\nagent=main\t\t\n\
             piscope=720 20261211-101500-ab12cd\n\
             pirun=20261211-101500-ab12cd-review-free\t1797000000\t/r/demo\t\tReview it\n\
             agentproc=800 1\topencode\t/r/o\t\topencode\x1f\n\
             pane=pud-pi-2:@3.%3\t700\t/r/demo\t710\tpython3\tpython3\x1f/bin/pi-run\x1f\n\
             proc=500 1 10\nproc=600 1 10\nproc=610 600 10\nproc=611 610 10\nproc=700 1 10\nproc=710 700 10\nproc=720 710 10\nproc=800 1 10\n";
        let p = parse(out).unwrap();
        let ids: Vec<(&str, &str, u32, Option<u32>)> = p.list.iter().map(|s| (s.session_id.as_str(), s.harness.as_str(), s.pid, s.ns_pid)).collect();
        assert_eq!(ids, [("host", "claude", 500, None), ("jailed", "claudejail", 611, Some(3))]);
        assert_eq!(p.list[1].agent, "reviewer");
        let others: Vec<(&str, &str, &str)> = p.others.iter().map(|s| (s.harness.as_str(), s.agent.as_str(), s.tmux.as_str())).collect();
        assert_eq!(others, [("pi-run", "review-free", "pud-pi-2:@3.%3"), ("opencode", "", "")]);
        // The jailed session and the pi-run in pud-* tmux sessions join the count.
        assert_eq!((p.sessions, p.pud_sessions), (2, 2));
    }

    #[test]
    fn a_lean_probe_reads_its_script_to_the_end() {
        // More left after its exit than any pipe holds, as with less in a small one.
        let script = format!("PUD_TREE=1\nPUD_LEAN=1\nPUD_CLAUDE_DIRS=\n{SCRIPT}\n# {}\n", "x".repeat(2_000_000));
        let cfg = crate::config::parse("[[machine]]\nname = \"here\"\n").unwrap();
        let sh = || {
            let mut c = std::process::Command::new("sh");
            c.arg("-s");
            c
        };
        let out = crate::ssh::output(&cfg.machines[0], Some(script.as_bytes()), sh).unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("\npud_sessions=0\n") && !text.contains("\nlinger="), "{text}");
    }

    #[test]
    fn what_a_pud_run_started_is_no_agent_of_the_owners() {
        let dir = Scratch::new("runs-agents");
        let copy = dir.join("cache/pud/run/x-1");
        std::fs::create_dir_all(copy.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        let agents = |ps: Option<&Path>, at: &Path| {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(SCRIPT).env("PUD_CLAUDE_DIRS", "").env("XDG_CACHE_HOME", dir.join("cache")).env("PUD_PS_TREE", "/dev/null").env_remove("PUD_PS").env_remove("PUD_NOPROC").current_dir(at);
            if let Some(ps) = ps {
                c.env("PUD_PS", ps);
            }
            let text = String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned();
            text.lines().filter_map(|l| l.strip_prefix("agentproc=")?.split(' ').next()?.parse().ok()).collect::<Vec<u32>>()
        };
        // Under a run, by its jail, its pud here or its script, one that something else there started is left out, and one
        // that is the command itself is not. No run: another program's jail that only names the folder, a folder that is
        // only called the same, and pud's other commands.
        let ps = dir.join("ps");
        let x = copy.display();
        // Process numbers that none has, as the probe's own ancestors count as no run.
        let lines = [
            format!("90000010 1 9 /usr/bin/bwrap --unshare-all --bind {x} {x} --chdir {x} -- cargo test"),
            "90000011 90000010 9 target/debug/cli".into(),
            "90000012 90000011 9 /tmp/bin/claude".into(),
            "90000020 1 9 /usr/bin/codex".into(),
            format!("90000030 1 9 bwrap --ro-bind {x} /x --chdir /h/r/x -- claude see --chdir {x}"),
            "90000031 90000030 9 claude".into(),
            "90000040 1 9 bwrap --unshare-all --chdir /h/x/pud/run/y -- claude".into(),
            "90000050 1 9 /usr/bin/pud --config /h/m.toml run --on here -- cargo test".into(),
            "90000051 90000050 9 claude".into(),
            "90000052 90000050 9 cargo test".into(),
            "90000053 90000052 9 claude".into(),
            "90000060 1 9 pud runs".into(),
            "90000061 90000060 9 codex".into(),
            format!("90000070 1 9 /usr/bin/bwrap --unshare-all --chdir {x} -- sh -c codex"),
            "90000071 90000070 9 bash -lc codex; true".into(),
            "90000073 90000071 9 timeout 60 codex".into(),
            "90000072 90000073 9 codex".into(),
            "90000080 1 9 sh -c exec 3<&0 rm -f /h/pud-peak-7 setsid sh -c x".into(),
            "90000081 90000080 9 /usr/bin/node /h/lib/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js --settings x -- opencode".into(),
            "90000082 90000081 9 opencode".into(),
            "90000083 90000080 9 /bin/sh ./test.sh".into(),
            "90000084 90000083 9 opencode".into(),
            // A run that a run's test started.
            "90000090 90000083 9 pud run -- codex".into(),
            "90000091 90000090 9 codex".into(),
        ];
        std::fs::write(&ps, lines.join("\n") + "\n").unwrap();
        let seen = agents(Some(&ps), &dir);
        // Rows are made of the outermost of a nest, so the wrappers that name an agent do not matter here.
        let is = |pid: u32| seen.contains(&pid);
        assert!([20, 31, 40, 51, 61, 72, 82].iter().all(|n| is(90000000 + n)), "{seen:?}");
        assert!(![12, 53, 84, 91].iter().any(|n| is(90000000 + n)), "{seen:?}");
        // By the directory it runs in, but not to a probe that is in a copy itself.
        let claude = dir.join("claude");
        let cat = ["/usr/bin/cat", "/bin/cat"].into_iter().find(|p| Path::new(p).exists()).unwrap();
        std::os::unix::fs::symlink(cat, &claude).unwrap();
        let mut running = [copy.join("sub"), dir.join("elsewhere")].map(|at| std::process::Command::new(&claude).current_dir(at).stdin(std::process::Stdio::piped()).spawn().unwrap());
        // And one there that is the run's own command.
        let mut run = std::process::Command::new("sh").arg("-c").arg(format!(": pud-peak-7; cd '{}'; exec 3<&0; '{}' <&3 & echo $!; wait", copy.display(), claude.display())).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut pid = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(run.stdout.take().unwrap()), &mut pid).unwrap();
        let found = [agents(None, &dir), agents(None, &copy)];
        // Its input ends, and so does it.
        drop(run.stdin.take());
        let _ = run.wait();
        let own = found[0].contains(&pid.trim().parse().unwrap());
        let is = found.map(|f| running.each_ref().map(|c| f.contains(&c.id())));
        for c in &mut running {
            let _ = c.kill();
            let _ = c.wait();
        }
        assert!(own, "{pid}");
        // Without /proc the directory is not known.
        assert_eq!(is, [[!Path::new("/proc/self").exists(), true], [true, true]]);
    }

    #[test]
    fn lists_processes_under_agents_but_not_the_probe_and_reads_subagents() {
        let dir = Scratch::new("probe-tree");
        let subs = dir.join("claude/projects/-r-x/s1/subagents");
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
        let me = std::process::id();
        std::fs::write(dir.join("claude/sessions/1.json"), format!("{{\"pid\":{me},\"sessionId\":\"s1\",\"status\":\"idle\"}}")).unwrap();
        std::fs::write(subs.join("agent-a1.meta.json"), "{\"agentType\":\"general\",\n\"description\":\"x\"}").unwrap();
        // Older than a1, though its file sorts after. The first record was copied in and is older than both.
        std::fs::write(subs.join("agent-b2.meta.json"), "{\"agentType\":\"second\",\"parentAgentId\":\"a1\"}").unwrap();
        let said = |at: &str| format!("{{\"type\":\"attachment\",\"timestamp\":\"2026-01-01T00:00:00.000Z\"}}\n{{\"type\":\"user\",\"message\":{{\"content\":\"\\\"timestamp\\\":\\\"x\\\"\"}},\"timestamp\":\"{at}\",\"cwd\":\"/\"}}\n{{\"type\":\"user\",\"timestamp\":\"2026-12-28T00:00:00.000Z\"}}\n");
        std::fs::write(subs.join("agent-a1.jsonl"), said("2026-12-24T22:00:00.900Z")).unwrap();
        std::fs::write(subs.join("agent-b2.jsonl"), said("2026-12-24T22:00:00.500Z")).unwrap();
        // Names that would be lines of their own.
        std::fs::write(subs.join("agent-c\ncores=zz\nx.meta.json"), "{\"agentType\":\"planted\"}").unwrap();
        std::fs::write(subs.join("agent-c\ncores=zz\nx.jsonl"), said("2026-12-24T22:00:00.000Z")).unwrap();
        // claude 5000001 runs the shell that runs the probe (its pid is $$, written by the outer
        // sh, which then execs the script under that pid) and a sleep; 5000009 is under nothing.
        let outer = "printf '5000001 1 100 9 claude\\n5000002 5000001 100 9 /bin/zsh -c x shell-snapshots/snapshot-zsh-1.sh && eval '\\''pud ls'\\'' < /dev/null\\n%s 5000002 100 1 sh -s\\n5000003 %s 100 1 ps -e\\n5000004 5000001 100 9 /bin/zsh -c y shell-snapshots/snapshot-zsh-1.sh && eval '\\''sleep 9'\\'' < /dev/null\\n5000005 5000004 100 9 sleep 9\\n5000009 1 100 9 sleep 1\\n' $$ $$ > \"$PUD_PS_TREE\"; exec sh -c \"$0\"";
        let out = Command::new("sh")
            .arg("-c")
            .arg(outer)
            .arg(SCRIPT)
            .env("PUD_PS_TREE", dir.join("tree"))
            .env("PUD_TREE", "1")
            .env("PUD_CLAUDE_DIRS", dir.join("claude"))
            .env("TMUX_TMPDIR", &dir)
            .env_remove("PUD_PS")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let kids: Vec<&str> = text.lines().filter(|l| l.starts_with("kid=")).collect();
        assert_eq!(kids, ["kid=5000004 5000001 100 9 s /bin/zsh && eval 'sleep 9' < /dev/null", "kid=5000005 5000004 100 9 - sleep 9"], "{text}");
        let p = parse(&format!("os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=1\nmem_avail_kb=1\nsessions=0\npud_sessions=0\nclaude=1\n{text}")).unwrap();
        let listed: Vec<_> = p.subs.iter().map(|(sid, a)| (sid.as_str(), a.agent_type.as_str(), a.parent.as_str(), a.started_at)).collect();
        assert_eq!(listed, [("s1", "second", "agent-a1", Some(1_798_149_600_500)), ("s1", "general", "", Some(1_798_149_600_900))], "{text}");
        assert!(p.subs.iter().all(|(_, a)| a.updated_at.is_some_and(|t| t.abs_diff(crate::session::now_ms()) < 600_000)), "{text}");
        // Without the tree only their number, by the same rules.
        std::fs::write(subs.join("agent-d.meta.json"), "{\"agentType\":\"over\",\"finished\":true}").unwrap();
        std::fs::write(subs.join("agent-e.meta.json"), "{\"agentType\":\"stopped\",\"stoppedByUser\":true}").unwrap();
        std::fs::write(subs.join("agent-f.meta.json"), "{\"agentType\":").unwrap();
        std::fs::write(subs.join("agent-g.meta.json"), "{\"agentType\":\"left by a dead session\"}").unwrap();
        std::fs::write(subs.join("agent-g.jsonl"), "").unwrap();
        std::fs::File::options().write(true).open(subs.join("agent-g.jsonl")).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
        // One whose task is long counts and is listed; one past all measure is neither.
        std::fs::write(subs.join("agent-h.meta.json"), format!("{{\"agentType\":\"wordy\",\"description\":\"{}\"}}", "x".repeat(9_000))).unwrap();
        std::fs::write(subs.join("agent-i.meta.json"), format!("{{\"agentType\":\"endless\",\"description\":\"{}\"}}", "x".repeat(70_000))).unwrap();
        // A second session file with the same id, and one in another directory, with a copy of one that runs and another.
        std::fs::write(dir.join("claude/sessions/2.json"), format!("{{\"pid\":{me},\"sessionId\":\"s1\",\"status\":\"idle\"}}")).unwrap();
        let other = dir.join("jailed/projects/-r-x/s1/subagents");
        std::fs::create_dir_all(dir.join("jailed/sessions")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::copy(dir.join("claude/sessions/2.json"), dir.join("jailed/sessions/3.json")).unwrap();
        for (id, kind) in [("a1", "general"), ("d", "over"), ("k", "elsewhere")] {
            std::fs::write(other.join(format!("agent-{id}.meta.json")), format!("{{\"agentType\":\"{kind}\"}}")).unwrap();
        }
        let both = format!("{}\n{}", dir.join("claude").display(), dir.join("jailed").display());
        std::fs::write(other.join("agent-a1.jsonl"), said("2026-12-20T22:00:00.000Z")).unwrap();
        // a1, b2 and h; then a1, k, and d, which is over in the first directory only.
        for (tree, lines) in [("", 3 + 3 + 3), ("1", 0)] {
            let out = std::process::Command::new("sh").arg("-c").arg(SCRIPT).env("PUD_CLAUDE_DIRS", &both).env("PUD_TREE", tree).env("PUD_PS", "/dev/null").env("PUD_PS_TREE", "/dev/null").output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert_eq!(text.lines().filter(|l| l.starts_with("subn=s1\tagent-")).count(), lines, "{text}");
            let p = parse(&format!("os=Linux\narch=x\ncores=1\nload=0\nmem_total_kb=1\nmem_avail_kb=1\nsessions=0\npud_sessions=0\nclaude=1\n{text}")).unwrap();
            assert_eq!(crate::limits::running(&p, "s1"), 5, "{text}");
            // The time is that of the copy which is listed.
            assert!(p.subs.iter().filter(|(_, a)| a.id == "agent-a1").all(|(_, a)| a.started_at == Some(1_798_149_600_900)), "{text}");
        }
        // The session's pid is this test process, not the fake claude: its file stays idle.
        assert_eq!(p.list[0].why, "");
        let groups = tree::groups(5000001, &p.kids);
        assert_eq!(tree::busy_reason(&groups).as_deref(), Some("background shell: sleep 9"));
    }

    #[test]
    fn refuses_partial_output() {
        assert!(parse("os=Darwin\narch=arm64\ncores=10\n").is_err());
    }

    #[test]
    fn probes_this_machine() {
        let p = run(&Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: None, manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None }).unwrap();
        assert!(p.cores >= 1);
        assert!(p.mem_avail_kb <= p.mem_total_kb);
        assert!(p.disk_free_kb.is_some() && p.cache_free_kb.is_some());
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let last = mounts.lines().map(|l| l.split(' ').collect::<Vec<_>>()).rfind(|w| w[1] == "/tmp");
        assert_eq!(p.tmp_kb.is_some(), last.is_some_and(|w| w[2] == "tmpfs"));
    }
}
