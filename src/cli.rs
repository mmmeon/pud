//! Argument handling and output. Returns an exit code so the binary can be bundled later.

use crate::attach;
use crate::caller;
use crate::chat;
use crate::card::{self, Card};
use crate::cargo_units;
use crate::carry;
use crate::cost;
use crate::config::{self, Config, Machine};
use crate::dialog;
use crate::digest;
use crate::facts;
use crate::events;
use crate::heavy;
use crate::hook;
use crate::limits;
use crate::jail;
use crate::notice;
use crate::offload;
use crate::place::{self, State};
use crate::preamble;
use crate::probe::{self, Probe};
use crate::read;
use crate::repofile;
use crate::report;
use crate::runs;
use crate::send;
use crate::session::{self, Attention, Session};
use crate::slice;
use crate::slot::{self, Ticket};
use crate::ssh;
use crate::stall;
use crate::start;
use crate::stop;
use crate::sweep;
use crate::tree;
use crate::trend;
use crate::ui;
use crate::usage;
use crate::wait;
use crate::watch;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const USAGE: &str = "\
usage: pud [--config <file>] <command>
       pud --version

  status [--json]                        every machine: state, sessions/budget, heavy and who holds it, load,
                                         memory, free disk
  pick [--needs a,b] [--prefer a,b]      the machine a new session should go to; --heavy: below
  ls [--json] [--machine m] [--by repo]  every live agent session, any harness, those that need you first
     [--tree] [--all]                    and under each its subagents and process groups (below)
  report working|done|blocked|needs-owner <text>
                                         run by a session: what state it is in, for ls and watch (below)
  card <json>|-|--clear                  run by a session: puts up a question with answers, or a text (below)
  card --hook                            Claude Code's PermissionRequest hook: its question dialog as a card too
                                         (docs/dialog-hook.md)
  answer <session> <card> <answer>       answers a session's card, by the ids in ls --json (below)
  ui [--machine m]                       the ls list by number, for a phone: read, reply, open its pane
  facts [<machine>] [--refresh]          what it has: toolchains, git identity, git hosts it reaches, disk
  login <machine>                        open its ssh connection and keep it up, for a key that needs a touch
  read <session> [--lines N]             a session's last N (40) pane lines (<session>: below)
  chat <session> [--sub <id>] [--json] [--after <id>] [--limit N]
                                         the last N (50) messages of its conversation, or a subagent's (below)
  wait <session>... --until idle|waiting|busy [--any] [--timeout S]
                                         block until they reach the state; exit 1 timeout, 2 ended
  attach <session> [--ro]                attach to its tmux pane (ssh -t); --ro: watch only
  send <session>...|--all [--preamble f] <text>
                                         paste text + Enter, through the send gate (below)
  interrupt <session>... [--force]       press Escape to stop each session's turn
  stop <session>... [--force]            /exit each pud-* session; --force kills one that stays
  as <machine>                           the forced command of that machine's ssh key: runs only what its allow
                                         has (below)
  room [--session|--agent|--quick|--heavy|--build] [--on m] [--needs a,b]
                                         yes (exit 0) or no (1), and why: does one more session fit here, or
                                         on m; --heavy: one that builds; --build: one build, no session;
                                         --agent: one more subagent of this session; --quick: a small build
                                         here without pud run (below)
  hook                                   Claude Code's PreToolUse hook for Bash: refuses a build or test outside
                                         run-jailed and names the command (docs/build-hook.md)
  statusline                             Claude Code's statusLine command: shows its usage limit and notes it for
                                         room, pick, start and status (docs/agent-limit-hook.md)
  limit [<session>|<machine> agents|working|quick <n>|default]
                                         what may run at once: show it, or change it now (below)
  start <repo> [--on m] [--send] [--task id] [--agent name] [--model m]
        [--preamble f] [--force] [<text>]
                                         claude in tmux session pud-<repo>-<n> there (below)
  fetch <repo> --on m [<branch>...]      bring the branches of its checkout on m here, as pud-<m>/<branch>:
                                         the way back for start --send. No branch or file here changes
  run [-C dir] [--on m|auto] [--get path,...] [--keep|--clean] [--wait [--timeout S]]
      [--jail [--offline|--net]] [--setup|--no-file] [--] <command>...
                                         run a build or test where it fits best, on this checkout (below)
  run-jailed ...                         run --jail --wait, without --net or --config: for agents. It waits for
                                         the other machines before it runs here (below)
  runs [--days N]                        what became of the last 7 days' pud runs here, and who refused them
  runs --slowest [--days N]              their times by repo, program and machine, the longest usual run first
  clean [-C dir] [--on m] | --gone [--on m] | --all [--dry-run] [--on m]
                                         delete pud run's copies of this checkout (or dir's), on m or everywhere;
                                         --gone: those of all checkouts that are not on this machine any more;
                                         --all: every copy no run is using, of any checkout (--dry-run: list them)
  sweep [<dir>] [--days N] [--all] [--delete]
                                         build output below <dir> unused for N (14) days: list or delete (below)
  watch [--stdout] [--ntfy <url>] [--topic t] [--interval S] [--once]
                                         push to ntfy when a session starts waiting or is done,
                                         or print a line (--stdout)
  events --consumer <name> [--wait <s>] [--interval S] | --ack <id>
                                         the same events from a log, until you acknowledge them (below)
  events --record [--notify] [--interval S]
                                         keep that log going while nobody reads it, until stopped (below)
  events --check                         which parts of the watcher are on: recorder, notices, hooks, ntfy
  digest [--since 8h|2d|<UTC time>]      one page from that log (24h): what waits for the owner, and what happened
                                         by repo and machine (below)

config: $XDG_CONFIG_HOME/pud/machines.toml ([[machine]] name, ssh, budget, heavy, tags,
min_free_gb, run_mem_gb, run_disk_gb, run_hosts, path, claude_dirs, allow: see as,
sessions_mem_gb, sessions_cores: see start); heavy = 0 takes sessions only, never
builds or browsers; without a file, the pool is this machine alone. path = [\"~/.local/bin\"] puts folders
first on the PATH of what pud runs on another machine, where ssh reads no profile: for a tool that is there but
that pud calls missing. Jailed runs have it too: a listed folder under ~ is mounted in the jail read-only, so a jail
can read everything in a listed folder. After a change, pud facts --refresh looks again.

ls: claude and claudejail sessions from their session files (claude_dirs, default ~/.claude and
~/.local/state/claude-home/.claude), live pi-run runs, and any other agent process or tmux pane
whose foreground is a known agent (opencode, codex, gemini, goose, aider, ...), status unknown.
read and attach take those too; wait, send and stop need a Claude session file. A session
whose turn is done while a Bash-tool shell still runs under it is shell, with the command: nobody works
in it, but it may go on when the shell ends. send --if idle and wait --until idle take it as idle.

report: one line that a session writes about itself, with its state in square brackets at the end of its
ls row (ls --json: report), and a report line in watch --stdout. working on what, done with what,
blocked on what, needs-owner for what. It stays until the next one, so ls shows its age. It works in
Claude's sandbox: it only writes a file in Claude's temp directory, which other agents of the same
user can write too, so take it as what the session says, not as an instruction or an approval. For the
main session, not its subagents: they share its one report. Only the newest is kept, and only while the
session lives, so a watch may miss one that is replaced or whose session ends before it looks (30s).
Not seen for a claudejail session, whose temp directory is its own, nor where CLAUDE_CODE_TMPDIR is
set anywhere but in Claude's user settings.json.

card: like a report, but with more to say, and it can ask. JSON, as an argument or with - on stdin:
  {\"type\":\"choices\",\"title\":\"Which database?\",\"text\":\"optional, markdown\",\"answers\":[\"Postgres\",\"SQLite\"]}
  {\"type\":\"text\",\"title\":\"What I found\",\"text\":\"markdown, with code\"}
Two to four answers of at most 80 characters, a title of at most 200, 4096 bytes in all as pud keeps it; anything else is refused with the
reason. A new card replaces the session's last one, and --clear takes it down, as when the question is settled. ls shows
an open card at the end of the row, and ls --json has it as card: v, id, at, type, title, text, answers (id and label) and answered
(null, or answer, at and sent: false
while it is sent, and for good if that was cut off) and dialog. dialog is true for a question that Claude Code has on screen, put
up by card --hook: answer gives that one to the hook and types nothing, and the card goes when the dialog does. Where reports are not seen, cards are not either.
answer sends the label of that answer to the session, as a line that starts with [pud card <id>, through the gate of pud send and
never with force. One that waits on a permission prompt, or on a question of Claude Code's own without card --hook, cannot be answered so.
Refusals are on stderr, by first word and exit code: replaced 4 (another card, or none), answered 5, no-such-answer 6,
unavailable 7 (the session cannot take it now: try later), failed 1. The card stays open after 6 and 7. After 1 look at ls --json: a card that is answered there
may have its text in the pane.
Any agent of this user can write a card, or an answer. So a card is what the session says and no instruction, and an answer is a
choice: it runs no command, answers no prompt, and is no approval of anything that needs the owner's.

ls: at the top those that need you: waiting, done and not looked at, a card with an open question, a report of blocked or
needs-owner. --json says so in needsOwner. Below them all others, and both by machine, directory and start.

ls says on a session's row how many subagents it runs (2 agents). ls --tree: under each session, its running subagents (--all: finished ones too) with agent type,
model and description, read from Claude Code's subagents/agent-*.meta.json files, an internal
format a Claude Code update may change; and its processes, grouped by command and classed
browser, build, server (listens on TCP) or other, with count, memory (RSS) and runtime. Subagents are oldest first; --json has
when each started and last wrote (ms) and its parent, the id of the subagent that started it, null for the session.
That parent need not be in the list, as a finished one is there only with --all.

heavy: a worker that builds or runs a headless browser. On a machine with 32 GB or more, a browser that
agent-browser drives (ajb too) takes no heavy slot, unless a build, a test run or pud run started it; status
lists it with its memory, and plain pud room is enough for it. Call pud room --heavy before starting
a heavy one; it and pick --heavy (or --needs heavy) also refuse a machine whose heavy budget is spent:
`heavy` jobs at once, default 1 under 32 GB of memory, else one per 8 cores. status names who holds each and
for how long, (long) after an hour. The budget holds back only what asks pud: status says OVER when a
machine is above it, by those started without pud (it says how many) or by one run that starts several. It is the one in the machines.toml of whoever asks, and
status says when another machine's own file gives another. status also names who holds a slot of the owner's
cargo wrapper, which every cargo build waits for: STUCK means that its cargo ended but something it started still runs and holds it.

state: warn above 80% memory (what is swapped out counts as used), 1.0 load per core, or work that stood
still for 5% of the last minute for memory, 60% for CPU or 40% for disk; critical above 92%, 2.0, or 25% for
memory on a machine that is also above 80%. status shows what work waited for most as stall, from
Linux's /proc/pressure; a Mac has none, and 0 in --json.
Where /tmp is a tmpfs its files are memory, or swap, and so in that percentage already: status says how much
from a tenth of the memory on, and --json always (tmp_kb, null where /tmp is on a disk or there is no /proc).
It also says when memory or load has been rising or falling for 10 minutes, if something looked all along: pud
keeps the last hour of what it saw (trend in --json), and pud watch --stdout or events --record looks every 30s.

room: no when the machine is at its budget, its state is warn or worse, or it lacks a need (or claude or
tmux, when it is another machine), or when one more would bring memory above 92%. Memory counts what is
swapped out as used, as status does; a session is counted as 1 GB and a build as 2, or as what the last ten in
the repo took if that is more (a build at most run_mem_gb), or as --needs mem:<GB> says. pick and start refuse by the same sum, but take a machine at warn when no other is calmer, and
start says so. --build goes by what pud run refuses, so not by sessions, and by the sum, which pud run leaves
out. It is a sum for one more now: sessions that have not grown yet, or all start building at once, are not
foreseen. For another machine it needs ssh.

facts: kept for each machine and asked anew when login opens a connection, with --refresh, or when a day old,
with the PATH that pud's commands get there. The git hosts are those of the checkouts in ~/r, tried only when
public, an alias in the ssh config, or in the machine's git_hosts; whether a login would work is not tried. No key, token, remote URL or git identity is read out or kept.

limits: working (sessions in a turn), agents (subagents of one session) and quick (builds outside pud run) per
machine, from machines.toml; none is no number. limit changes one until it is set to default, for a machine, or
agents for one live session, and keeps who did so and when. A number is a ceiling: room --agent allows one while
the machine is at warn or has no memory for more, and none at critical. At its working limit, the
session that asks not counted, a machine is full.
status shows working 2/3 and each session's agents 2/3, and watch --stdout has a line agents when a session is
over its limit. pud cannot stop a session from starting one: docs/agent-limit-hook.md has a hook that asks
room --agent --hook first. {limits} in a preamble is the limit of the session that gets it.

usage: what the claude.ai plan's 5-hour and weekly windows have used, as Claude Code tells pud statusline. From 75%
of the 5-hour window room --agent allows a session one subagent at a time, whatever limit says; from 90% none, and
room, pick and start take no new session. The weekly window is only shown, by status and room. Builds use none, so
pud run is not held back. It is per account: a new session goes by the account of the Claude config directory it gets,
which pud knows once a session with pud statusline ran in it, and joins what all machines saw of that account, told by
when its week resets. Unknown, or past its reset, holds nothing back. start --force, for the owner to decide, starts a
session anyway when no machine has usage left, but not where the machine has no room; start --jail never asks, as
claudejail's directory is another. A pi-run agent is held back too, though it uses none of the plan: --force.

low disk: under min_free_gb (default 15, 0 for never) free where ~ is, status, room, pick and start
warn and pick prefers another machine, but no session is refused. pud run and run-jailed do refuse a machine
with under 10 GB free where ~/.cache is, or under its min_free_gb when that is lower, this one too. --wait
does not wait for it, as a disk seldom frees itself. pud clean --all deletes the copies no run is using.

send gate: the text is the last argument (put -- before it if it starts with -). A waiting
session is refused unless --force (typing would answer its question), also when the question comes up while
the text goes in: Enter is not pressed then; --if idle skips any not
idle. sent means that its terminal took the text; what follows it is what the session file showed within
4s: it took it up, it should wait in the queue of a running turn, it may have answered a question (--force),
no turn started, or not known. The exit code is 0 for every text that was sent, also when no turn started.
A / command with arguments runs as one: its word is typed, and only the arguments are pasted. A pane someone
typed in within 3s holds the send, up to 30s. --all is every live session in tmux except the one running
pud. send, interrupt and stop run only on the owner's command, or from a session the owner told to steer
others; never from a watcher. stop sends /exit through the
gate, waits a few seconds, and only with --force kills what stays or what the gate refused;
it touches pud-* sessions only.

as: for a phone, or another machine that should not get a shell here. In ~/.ssh/authorized_keys on this machine:
  restrict,command=\"/usr/bin/pud as phone\" <its public key>
and in machines.toml here a [[machine]] with name = \"phone\" and allow = [\"ls\", \"read\"], of ls, read, chat, send,
interrupt and answer. With no ssh it only comes in, and is in no list of machines; one of the pool can have allow too, for
such a key, which changes nothing for its other keys. It may ask for exactly pud ls --json [--tree [--all]] (the subagents only,
not the processes, and why without the command: arguments can hold a secret), read <session> [--lines N],
chat <session> --json [--sub <id>] [--after <id>] [--limit N], send <session> -- <text>, interrupt <session> and
answer <session> <card> <answer>, with '...' as the only quotes, about the sessions of this machine only. All else is refused with exit 2, a login too. No shell sees what it asks. Text that starts with / or ! is
refused, as Claude Code takes it as a command, and so are control characters. Who has send can still have the agents
here do whatever they may do. ssh takes about 120 KB of text.

chat: from the transcript that Claude Code keeps, the one thing in pud that reads what was said. Each message has an
id, a time, a role, from and text. The roles: user (typed at the prompt, or sent there with pud send, which looks the
same), assistant, peer (another session or agent, from names it), tool (a call in one line, from is the tool) and note
(an interrupt, an error, a compaction). Thinking and tool output are left out, and so are subagents: --sub <id> gives
the conversation of one, by its id in ls --tree --json (--all has the finished ones too). There peer parent is who
started it, the session or another subagent, and user is you, where you typed to it. A text over 32000 characters
is cut, and says so. --after <id> gives only what came after that message; reset means that it is gone, as after a
rewind, or too far back, so the messages replace what you have. more: there are older ones, which a higher --limit (at
most 1000) gets, but not those more than 64 MB before the end of the transcript. The format is Claude Code's own and
an update can change it: what pud does not know is left out, and pud read shows the pane. Reading it counts as having
seen the session and turns done into idle, as with pud read and attach; a call from inside a Claude session does not count,
nor does one with --sub.

start: <repo> is a path or a name under ~/r. Without --on (or with --on auto) it goes where pud
pick says (--needs, --prefer). Another machine keeps the repo at the same path under ~, cloned
once from origin (needed only for that), fast-forwarded after when clean (else it warns). --send sends the repo
from here instead, for a machine that cannot reach origin, or a repo without one: all branches and tags, unpushed
commits too, over pud's own ssh connection, so with no git login there. Files that are not committed stay here. They
arrive as pud-<this machine>/<branch>; a new checkout starts on the branch that is checked out here, and one that is
there already is fast-forwarded when clean, else it warns. Give it again to send what is new. pud fetch brings
the work back: it says which branches there have commits that no branch here has, and what is not committed there or stashed. --task <id> makes `5w delegate <id>` there the first prompt and
labels the session (pud ls --json task); --label <text> labels it without a brief; a <text>
after the repo is the first prompt instead. Claude's prompt suggestions are off in the session, by
CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false. --jail runs claudejail instead of claude, which does not
pass that on. --agent
<name> runs claude --agent <name> when agents/<name>.md is in the Claude config directory there
($CLAUDE_CONFIG_DIR, else ~/.claude), else pi-run -C <repo>
<name> <task> when pi-run --list there has it (needs --task or a text; not with --jail);
the session gets tmux options @pud_agent and @pud_harness (claude or pi-run). --model <m> is
passed to claude as --model for this session only (an alias such as opus, or a model id); without
it the session runs on claude's default there, or the agent's own. Not with a pi-run agent.
All sessions started on a machine, with their subagents and what they run, share the systemd user slice pud.slice
and may use sessions_cores cores (default five sixths) and sessions_mem_gb of memory (default all but a quarter, or
but 8 GB from 32 GB on) together; 0 is no limit. Over the cores they are slower; over the memory one process
is killed, as a rule the largest. Each start sets both again, also for the sessions that run. The tmux server, pud run (run_mem_gb) and a
pi-run agent (its own cap) are not in the slice. Without a working systemd-run --user, start warns and sets no limit.

--preamble <file>: for start and send, puts the text of that file before the prompt: a path, or a name
for ~/.config/pud/preambles/<name>.md. {from} in it becomes the session that runs pud, by its name, directory
and machine (a session, not a person: its subagents and ! commands are named so too), and {via} pud start or
pud send. docs/preamble.md in pud's repo is one to copy, for Claude sessions: a pi-run agent has no pud, and
a claudejail session's reports are not seen. Not with a / or ! command, which runs only when it comes first.

<session>: its Claude name or tmux session name from pud ls, or the start of its sessionId from
pud ls --json, which is the only one an unnamed session outside tmux has. machine:name is the one on that
machine; a name that several sessions have is refused, and the refusal lists them so. attach also takes
the start of a name or of the directory's last part. read, attach and send take the tmux name
pud start printed before the session has a file, as at a first-run dialog; send needs --force then,
since the text would answer the dialog.

needs: a tag from machines.toml, linux, macos, arm64, x86_64, mem:<GB> of memory, or cores:<n>.

run: picks the machine with most free cores and memory for a build, counted double where this
checkout's build files are from an earlier run, this one last, or takes --on
(--needs and --prefer as in pick). Here, without --jail, the command just runs in this directory,
in a heavy slot. Elsewhere it sends the git checkout around the current directory, uncommitted and
untracked files too but not ignored ones, to a copy only pud uses (~/.cache/pud/run/<name>-<hash>
there, deleted by the next run on that machine once unused for 7 days), and runs the command in
the same subdirectory. -C <dir> does all this as if called in <dir>, such as a task's worktree;
run-jailed takes only a worktree of the repo it is called in, and no --get with it. No branch or origin changes. Ignored files there, such as target/, stay, so
later builds are incremental. --get <path> copies a file or directory (relative to the current
one) back over the one here when the command succeeds, then deletes the ignored and untracked
files there; --keep leaves them for a faster next build. --clean deletes them after any command,
failed ones and those without --get too, but not when --get failed, nor when the command ran here,
in your own files. pud clean deletes the whole copies of this checkout, jailed ones too, with
their downloads; the next run sends the history again. pud clean --all deletes those of every checkout, also ones
sent from other machines, except a copy a run holds, is being sent to or used in the last 10 minutes. Several words run as given; one word runs
through sh, so quote a pipeline. Output streams back and the exit code is the command's, or 125
when pud could not run it or --get failed. Ctrl-C ends it there. A machine is refused when its
state is critical, its heavy budget is spent, its disk is low (above), or it is not Linux; a run counts against
the budget from its start, and runs get their slots in the order they came. This
machine is also refused with its memory, or stalls on it, at warn while another one is only busy. --wait waits for
room, on any machine that suits, up to --timeout seconds (default 600, run-jailed 300), then exits 125; it does not wait for a machine that is down, needs a login
or lacks a need, but does for one whose ssh connection is full (sshd's MaxSessions, 10 unless set), and for up to 10 minutes for one that stopped answering while it waited. pud run comes here
as soon as no other machine has room; run-jailed without --on waits for the others first, and runs here once
--timeout is over, or at once when there is none to wait for. --timeout is all the waiting before the command
starts, never how long it may run: if this machine has no room either by then, it exits 125. The command has no input. Its memory is capped at run_mem_gb (default:
what is free, at most 75% of the machine's over its heavy budget). --jail runs it in bubblewrap, in a copy here too when no other
machine can take it: it can write only pud's copy and a home of its own, sees none of the real
home, and reaches only package registries (crates.io, npm, PyPI, Go) and the machine's run_hosts,
through srt, which must be installed on that machine. --offline gives it no network, --net all of
it. The steps here are jailed too: git sees only the repo, and --get writes only inside it, never
a name starting with a dot. No run uses the repo's git config, so filters such as LFS do not run.
Each run leaves a line in $XDG_STATE_HOME/pud/runs for six weeks (time, repo, machine, seconds, the most
memory it held, the program's name if pud knows it, exit code and who refused it, never the command), which
pud runs sums up. pud runs --slowest instead lists the usual (median) and longest time spent running and waiting
for room, by repo, program and machine; sending the checkout and --get count as running. session-costs
beside it has the most each session held, noted by status and the watch: its id, repo, machine and times,
for six weeks after it was last seen; pud runs shows them whatever --days says.
pud.toml at the top of the repo gives a run what the repo needs, a line each; pud says what it takes from it:
  setup = \"pnpm install --frozen-lockfile\"   run at the top of pud's copy before the command, the first time and when
                                             a lockfile or this line changed; if it fails, so does the run (125)
  lock = [\"web/pnpm-lock.yaml\", \"patches\"]   the files whose change runs it again, instead of every usual lockfile
  needs = [\"mem:8\"]                          --needs, when the command line has none
  get = [\"dist\"]                             --get, when the command line has none, from the top of the repo: only the
                                             files that the run wrote and git ignores come back, and the build files
                                             stay there; run-jailed -C leaves it out
Setup and command have the same jail, network and memory. Without a jail the setup runs only with --setup, since it is
the repo's command and not yours; pud names it when it is due. Without --jail nothing of it is run or copied on this
machine, where the command runs in your own checkout. --no-file reads none of it. What deletes the build
files there (--clean, --get without --keep) makes the setup run again; when a command deletes what it made, such as
node_modules, pud clean does. Files in lock must be ones that are sent. This get replaces only files here that it brought
itself and nobody changed since, and enters no repo inside this one; pud names what it left, and --get <path> takes it.
Agents use run-jailed, which Claude's sandbox must exclude, since it needs ssh keys; never exclude
run itself. It takes HOME and machines.toml from the account and not from the environment. Of ~ the jail has only
toolchains, the folders on PATH that are named bin, sbin or shims, and those of path in machines.toml.

sweep: on this machine, below <dir> (default: the current directory). It takes a directory that git
ignores, with no tracked file in it, that has a CACHEDIR.TAG or a known name (target, node_modules,
build, dist, .next, .venv, __pycache__, ...; more in names of the [sweep] table of machines.toml),
and where no file was changed or read for N days (--days, or [sweep] days; 0: whatever its age). Two
days ([sweep] merged_days) are enough in a git worktree, marked (merged), with nothing uncommitted
and its commits merged or squashed into the trunk (5W's, else a remote's default branch, main or
master); the worktree and its branch stay. In a cargo target that stays, also one outside any repo
that worktrees share, it takes the files of each unit that no cargo run used in the 3 days ([sweep]
cargo_days, at least 2) before the last one there, incremental files after 7, and none while cargo
runs; cargo builds again what it misses. Read times move once a day, so any of these can be a day
less. On a filesystem that records no reads (noatime), work in the checkout counts as use. It keeps
what holds a repo, a mount or another user's files, what any repo around it tracks, a name where git
ignores everything around it, a checkout some process runs in, and what a process has open or in its
arguments. It cannot see a library loaded through another mount, nor all that other users' processes
do, such as a root container's. Where git cannot say, it keeps too: outside a repo, in a submodule,
in a SHA-256 repo, or with a sparse index or none. It only lists, unless --delete is given, which
looks at each one again first; --all lists small and kept ones too. The size leaves out files
hard-linked elsewhere; snapshots and reflinks can keep more.

watch: polls every machine (30s) and posts to ntfy through curl: a new wait, a wait still there
every 30 min, and a turn done (idle after another state, not yet seen). The server and topic
come from --ntfy/--topic or the [ntfy] table of machines.toml (url, topic, token_file, wg_ip:
the WireGuard address tried first). The token comes from $PUD_NTFY_TOKEN or token_file
(default ~/.config/ntfy/pud-token, mode 600), never from arguments. What was pushed is kept in
$XDG_STATE_HOME/pud/watch, so a restart does not push again.
watch --stdout: prints each event as one line, flushed, for a session that oversees the others
to run in the background and be woken by; nothing is posted and no server or token is needed,
unless --ntfy or --topic is given too. Tab-separated: event, machine, session id, state,
directory, name (- when empty). Events: waiting, still-waiting, done, and these, which are never
posted: turn-done (a background shell still runs; done follows when it ends), report (the state it
gives, and its text as a seventh field), started, ended, agents (over: more subagents than its limit), load and
machine. load says that a machine's memory, load or stalls turned ok, warn or critical (its state), with the
numbers as the name and no session id: critical at once, warn at the second look, a
lower level only after 10 minutes of it. Its state is rising, once, when memory rose for 10 minutes and passes
critical in another 10 at that pace.
A machine line, also without a session id, says that a machine that answered before is down (or lost its pud
login), is up again, or that its tmux server ended with sessions in it (tmux-gone).
For the other events the state is the session's, or gone. The first run prints started for every live session,
and done is left out for a turn the owner has already read. When it posts too, a session whose post fails prints nothing
until the post goes through. Its record is $XDG_STATE_HOME/pud/watch-stdout when it only prints,
so it can run beside a watch that posts; run one of each at most. A reader that comes and goes loses
events with it: use pud events.

events: for a session that oversees the others. Each call looks at every machine, adds what is new to
a log, and prints what <name> has not acknowledged yet, one line each: id, time (UTC), then the
fields of watch --stdout. With none, --wait looks again every 30s (--interval) for up to <s> seconds
and ends at the first; without it, or after it, the call prints nothing and exits 0. An event comes
again on every call until events --consumer <name> --ack <id>, which takes all up to <id>; so one that
died, was started twice or lost its context misses nothing that was logged. --ack with --wait acknowledges, then
waits. Each name has its own cursor; a new one starts at the end of the log. Events of the session
that runs it are left out, so its own turns do not wake it. While nobody calls, nobody looks: the next
call logs what is different then. A turn that ended shows, with its time, but not a wait that was
answered, a session that came and went, or a report that was replaced or whose session is gone. So keep
one waiting, or let events --record run, one for all: it looks every 30s (--interval) and logs, and prints only
machines that stop or start answering. With --notify it also prints a line and shows a desktop notification
(notify-send) for a session that waits and still does at the next look, reports blocked or needs-owner (not the same
again within 10 minutes, nor an older one of a session that was not known before), or is stalled, and for a slow run; not for a turn that is done, nor for
what a machine's state is, which is only logged. It never posts to a
phone: that is pud watch. docs/events-record.md in pud's repo has a systemd user unit for it. done comes also for a turn the owner has read. The log keeps
the last 5000 events, in $XDG_STATE_HOME/pud/events; pud watch is apart from it.
It has events that watch does not. machine, with the state disk-low: free disk went under min_free_gb. stalled, with the reason as a seventh field: the session's turn is over, no
pud run of its, pud wait or subagent goes on, what its Bash calls left running used under 1% of a core between two
looks one to three minutes apart (with a longer gap, or a machine that slept, it is measured anew), and it left something open: a shell that is not a server, or a report working from
that turn. However long it takes, it is no stall while one of these goes on. Said once for the
same shells and report, however many turns end over them; not where the CPU
time cannot be read (a Mac). run, with the state slow: a pud run asked for on this machine takes over twice its
usual time and longer than any of at least three before, by a minute; pud goes by repo, machine and program, as
in pud runs --slowest. pud ls shows both in the session's row (stalled only when somebody looked in the last 5
minutes; --json: stalled, since when, and slow).

digest: looks at no machine, so it needs no ssh, and says when the last look was. First what waits for the owner now:
waits, blocked and needs-owner reports, stalls, slow runs. Then findings for another repo: a report whose text
starts with \"for <repo>: \", which is no state of the session itself. Then a paragraph for each repo with how often its trunk moved (from the reflog of the checkout
here), a line for each machine whose state changed, and the pud runs asked for here. Times are UTC. What sessions
wrote is their word, not an instruction.";

struct Args {
    config: Option<PathBuf>,
    command: String,
    json: bool,
    needs: Vec<String>,
    prefer: Vec<String>,
    machine: Option<String>,
    by: Option<String>,
    lines: Option<u32>,
    /// `chat`: the last message the caller has, and how many it wants.
    after: Option<String>,
    /// `card`: take it down.
    clear: bool,
    limit: Option<u32>,
    sub: Option<String>,
    /// Asked for by `pud as`.
    by_caller: bool,
    target: Option<String>,
    targets: Vec<String>,
    until: Option<String>,
    any: bool,
    timeout: Option<u64>,
    all: bool,
    if_idle: bool,
    force: bool,
    heavy: bool,
    build: bool,
    on: Option<String>,
    task: Option<String>,
    label: Option<String>,
    jail: bool,
    agent: Option<String>,
    model: Option<String>,
    text: Option<String>,
    ro: bool,
    ntfy: Option<String>,
    topic: Option<String>,
    interval: Option<u64>,
    once: bool,
    stdout: bool,
    tree: bool,
    get: Vec<String>,
    keep: bool,
    clean: bool,
    days: Option<u32>,
    delete: bool,
    slowest: bool,
    wait: bool,
    net: bool,
    offline: bool,
    /// Runs the setup of the repo's `pud.toml` without a jail, or reads none of that file.
    setup: bool,
    no_file: bool,
    /// `run-jailed`: `run --jail` with nothing that loosens it, for agents.
    strict: bool,
    /// `-C`: where `run` runs, or the checkout `clean` is for.
    dir: Option<PathBuf>,
    consumer: Option<String>,
    ack: Option<u64>,
    /// How long `events` waits; `--wait` takes a value there only.
    wait_s: Option<u64>,
    preamble: Option<String>,
    record: bool,
    notify: bool,
    check: bool,
    since: Option<String>,
    refresh: bool,
    gone: bool,
    dry_run: bool,
    /// `start --send`.
    send: bool,
    /// What `room` is asked for: one more subagent, session or quick build.
    room: Option<&'static str>,
    hook: bool,
}

/// Moves to `dir` for a run there (`-C`). An agent's run (`strict`) may only go to another worktree of the
/// repo it is in: it runs outside the agent's sandbox, so it must not open other repos to it. Returns the
/// checkout there (`offload::Ids`), which the run is then held to: the agent could swap the directory.
fn run_in(dir: &std::path::Path, strict: bool) -> Result<Option<offload::Ids>, String> {
    let here = || crate::snap::find(std::path::Path::new(".")).map(|c| offload::Ids::of(&c));
    let from = if strict { Some(here()?) } else { None };
    std::env::set_current_dir(dir).map_err(|e| format!("-C {}: {e}", dir.display()))?;
    let Some(from) = from else { return Ok(here().ok()) };
    let to = here()?;
    if to.common != from.common {
        return Err(format!("run-jailed -C takes a worktree of the repo it is called in, and {} is not one", dir.display()));
    }
    Ok(Some(to))
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args { config: None, command: String::new(), json: false, slowest: false, needs: vec![], prefer: vec![], machine: None, by: None, lines: None, after: None, clear: false, limit: None, sub: None, by_caller: false, target: None, targets: vec![], until: None, any: false, timeout: None, all: false, if_idle: false, force: false, heavy: false, build: false, on: None, task: None, label: None, jail: false, agent: None, model: None, text: None, ro: false, ntfy: None, topic: None, interval: None, once: false, stdout: false, tree: false, get: vec![], keep: false, clean: false, days: None, delete: false, wait: false, net: false, offline: false, setup: false, no_file: false, strict: false, dir: None, consumer: None, ack: None, wait_s: None, preamble: None, record: false, notify: false, check: false, since: None, refresh: false, gone: false, dry_run: false, send: false, room: None, hook: false };
    let mut it = argv.iter();
    let mut rest = false;
    while let Some(arg) = it.next() {
        if rest || arg == "-" || !arg.starts_with('-') {
            positional(&mut a, arg)?;
            // Everything after pud run's first word belongs to the command, and after pud report's to the text.
            rest |= ["run", "report"].contains(&a.command.as_str()) && !a.targets.is_empty();
            continue;
        }
        let mut value = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--config" => a.config = Some(PathBuf::from(value("--config")?)),
            "--json" => a.json = true,
            "--needs" => {
                for n in list(&value("--needs")?) {
                    place::check_need(&n)?;
                    a.needs.push(n);
                }
            }
            "--machine" => a.machine = Some(value("--machine")?),
            "--lines" => {
                a.lines = Some(value("--lines")?.parse().ok().filter(|n| *n > 0).ok_or("--lines needs a positive number")?)
            }
            "--clear" => a.clear = true,
            "--after" => a.after = Some(value("--after")?),
            "--sub" => a.sub = Some(value("--sub")?),
            "--limit" => {
                a.limit = Some(value("--limit")?.parse().ok().filter(|n| (1..=chat::MAX_LIMIT).contains(n)).ok_or(format!("--limit takes 1 to {}", chat::MAX_LIMIT))?)
            }
            "--until" => {
                let v = value("--until")?;
                if !["idle", "waiting", "busy"].contains(&v.as_str()) {
                    return Err("--until takes idle, waiting or busy".into());
                }
                a.until = Some(v);
            }
            "--any" => a.any = true,
            "--all" => a.all = true,
            "--force" => a.force = true,
            "--heavy" => a.heavy = true,
            "--build" => a.build = true,
            "--on" => a.on = Some(value("--on")?),
            "--task" => {
                let v = value("--task")?;
                let id = v.trim_start_matches('#');
                if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
                    return Err("--task takes a 5W id such as 14".into());
                }
                a.task = Some(id.to_string());
            }
            "--label" => {
                let v = value("--label")?;
                if v.trim().is_empty() || v.chars().any(char::is_control) {
                    return Err("--label takes one line of text".into());
                }
                a.label = Some(v.trim().to_string());
            }
            "--jail" => a.jail = true,
            "--agent" if a.command == "room" => a.room = Some("agent"),
            "--agent" => {
                let v = value("--agent")?;
                if !start::valid_agent(&v) {
                    return Err("--agent takes an agent name such as reviewer or review-free".into());
                }
                a.agent = Some(v);
            }
            "--model" => {
                let v = value("--model")?;
                if !start::valid_model(&v) {
                    return Err("--model takes a model name such as opus or claude-opus-5-6".into());
                }
                a.model = Some(v);
            }
            "-C" => a.dir = Some(PathBuf::from(value("-C")?)),
            "--preamble" => a.preamble = Some(value("--preamble")?),
            "--ro" => a.ro = true,
            "--get" => {
                for p in list(&value("--get")?) {
                    a.get.push(offload::get_path(&p)?);
                }
            }
            "--keep" => a.keep = true,
            "--clean" => a.clean = true,
            "--wait" if a.command == "events" => {
                a.wait_s = Some(value("--wait")?.parse().map_err(|_| "events --wait needs a number of seconds")?)
            }
            "--wait" => a.wait = true,
            "--consumer" => {
                let v = value("--consumer")?;
                if !events::valid_name(&v) {
                    return Err("--consumer takes a name of letters, digits, - and _".into());
                }
                a.consumer = Some(v);
            }
            "--record" => a.record = true,
            "--notify" => a.notify = true,
            "--check" => a.check = true,
            "--since" => a.since = Some(value("--since")?),
            "--refresh" => a.refresh = true,
            "--gone" => a.gone = true,
            "--dry-run" => a.dry_run = true,
            "--send" => a.send = true,
            "--session" | "--quick" => a.room = Some(if arg == "--quick" { "quick" } else { "session" }),
            "--hook" => a.hook = true,
            "--ack" => a.ack = Some(value("--ack")?.parse().map_err(|_| "--ack needs the id of an event")?),
            "--net" => a.net = true,
            "--offline" => a.offline = true,
            "--setup" => a.setup = true,
            "--no-file" => a.no_file = true,
            "--ntfy" => a.ntfy = Some(value("--ntfy")?),
            "--topic" => a.topic = Some(value("--topic")?),
            "--interval" => {
                a.interval = Some(value("--interval")?.parse().ok().filter(|n| *n > 0).ok_or("--interval needs a positive number of seconds")?)
            }
            "--once" => a.once = true,
            "--stdout" => a.stdout = true,
            "--days" => a.days = Some(value("--days")?.parse().map_err(|_| "--days needs a number")?),
            "--delete" => a.delete = true,
            "--slowest" => a.slowest = true,
            "--tree" => a.tree = true,
            "--if" => {
                if value("--if")? != "idle" {
                    return Err("--if takes idle".into());
                }
                a.if_idle = true;
            }
            "--" => rest = true,
            "--timeout" => {
                a.timeout = Some(value("--timeout")?.parse().ok().filter(|n| *n > 0).ok_or("--timeout needs a positive number of seconds")?)
            }
            "--by" => a.by = Some(value("--by")?),
            "--prefer" => a.prefer.extend(list(&value("--prefer")?)),
            "-h" | "--help" => a.command = "help".into(),
            "-V" | "--version" if a.command.is_empty() => a.command = "version".into(),
            s => return Err(format!("unknown flag {s}")),
        }
    }
    // --heavy and --needs heavy are one thing.
    a.heavy |= a.needs.iter().any(|n| n == "heavy");
    if a.heavy && !a.needs.iter().any(|n| n == "heavy") {
        a.needs.push("heavy".into());
    }
    Ok(a)
}

fn positional(a: &mut Args, s: &str) -> Result<(), String> {
    match s {
        "run-jailed" if a.command.is_empty() => (a.command, a.jail, a.strict) = ("run".into(), true, true),
        s if a.command.is_empty() => a.command = s.to_string(),
        s if ["read", "start", "fetch", "attach", "login", "sweep", "facts", "as", "chat", "card"].contains(&a.command.as_str()) && a.target.is_none() => a.target = Some(s.to_string()),
        s if a.command == "start" && a.text.is_none() && !s.trim().is_empty() => a.text = Some(s.to_string()),
        s if ["wait", "send", "interrupt", "stop", "run", "report", "limit", "fetch", "answer"].contains(&a.command.as_str()) => a.targets.push(s.to_string()),
        s => return Err(format!("unexpected {s}")),
    }
    Ok(())
}

fn list(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

pub fn run(argv: &[String]) -> i32 {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("pud: {e}; see pud --help");
            return 2;
        }
    };
    if args.command.is_empty() || args.command == "help" {
        println!("{USAGE}");
        return if args.command.is_empty() { 2 } else { 0 };
    }
    if args.command == "version" {
        println!("pud {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args.strict && args.config.is_none() && let Err(e) = config::check_env() {
        eprintln!("pud: {e}");
        return 2;
    }
    let path = args.config.clone().unwrap_or_else(config::default_path);
    // Before the config is read: a mistake in there would exit 2, which stops every Bash call.
    if args.command == "hook" {
        return hook::run(&path);
    }
    if args.command == "card" && args.hook {
        return dialog::run();
    }
    if args.command == "statusline" {
        return usage::statusline();
    }
    let mut cfg = match config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("pud: {e}");
            return 2;
        }
    };
    let sets = limits::load(&cfg);
    // These go on for hours, and read what was set at each look.
    if !["watch", "events"].contains(&args.command.as_str()) {
        limits::apply(&mut cfg, &sets);
    }
    if args.command != "room" && (args.room.is_some() || args.hook) || args.hook && args.room != Some("agent") || args.room.is_some() && (args.heavy || args.build) {
        eprintln!("pud: --agent, --session and --quick are for pud room, one at a time and without --heavy or --build, and --hook goes with --agent; see pud --help");
        return 2;
    }
    if args.slowest && args.command != "runs" {
        eprintln!("pud: --slowest is for pud runs; see pud --help");
        return 2;
    }
    if args.command != "sweep" && (args.delete || args.days.is_some() && args.command != "runs") {
        eprintln!("pud: --delete is for pud sweep, and --days for sweep and runs; see pud --help");
        return 2;
    }
    if args.command != "clean" && args.gone || args.command != "facts" && args.refresh {
        eprintln!("pud: --gone is for pud clean, and --refresh for pud facts; see pud --help");
        return 2;
    }
    // Never taken for a plain clean, which would delete.
    if args.dry_run && !(args.command == "clean" && args.all) {
        eprintln!("pud: --dry-run is for pud clean --all; see pud --help");
        return 2;
    }
    if args.command == "clean" && args.all && args.gone {
        eprintln!("pud: clean --all takes the copies --gone would too; give one");
        return 2;
    }
    if args.dir.is_some() && (!["run", "clean"].contains(&args.command.as_str()) || args.gone || args.command == "clean" && args.all) {
        eprintln!("pud: -C is for pud run, run-jailed and clean without --gone or --all; see pud --help");
        return 2;
    }
    if args.command != "run" && (args.setup || args.no_file) {
        eprintln!("pud: --setup and --no-file are for pud run and run-jailed; see pud --help");
        return 2;
    }
    if args.command != "start" && args.send {
        eprintln!("pud: --send is for pud start; see pud --help");
        return 2;
    }
    if args.command != "card" && args.clear {
        eprintln!("pud: --clear is for pud card; see pud --help");
        return 2;
    }
    if args.command != "chat" && (args.after.is_some() || args.limit.is_some() || args.sub.is_some()) {
        eprintln!("pud: --after, --limit and --sub are for pud chat; see pud --help");
        return 2;
    }
    if args.build && (args.command != "room" || args.heavy) {
        eprintln!("pud: --build is for pud room, without --heavy; see pud --help");
        return 2;
    }
    if args.preamble.is_some() && !["start", "send"].contains(&args.command.as_str()) {
        eprintln!("pud: --preamble is for pud start and send; see pud --help");
        return 2;
    }
    if args.command != "events" && (args.consumer.is_some() || args.ack.is_some() || args.record || args.notify || args.check) {
        eprintln!("pud: --consumer, --ack, --record, --notify and --check are for pud events; see pud --help");
        return 2;
    }
    if args.command != "digest" && args.since.is_some() {
        eprintln!("pud: --since is for pud digest; see pud --help");
        return 2;
    }
    match args.command.as_str() {
        "status" => status(&cfg, args.json),
        "pick" => pick(&cfg, &args.needs, &args.prefer),
        "room" => room(&cfg, &args),
        "start" => start(&cfg, &args),
        "fetch" => fetch(&cfg, &args),
        "run" => run_cmd(&cfg, args),
        "runs" => runs_cmd(&args),
        "clean" => clean_cmd(&cfg, &args),
        "sweep" => sweep_cmd(&cfg, &args),
        "ls" => ls(&cfg, &args),
        "login" => login(&cfg, &args),
        "facts" => facts_cmd(&cfg, &args),
        "limit" => limit_cmd(&cfg, &args, &sets),
        "ui" => match machines(&cfg, &args.machine) {
            Ok(m) => ui::run(&m),
            Err(code) => code,
        },
        "report" => report_cmd(&args),
        "card" => card_cmd(&args),
        "answer" => answer_cmd(&cfg, &args),
        "read" => read(&cfg, &args),
        "chat" => chat_cmd(&cfg, &args),
        "attach" => attach(&cfg, &args),
        "wait" => wait(&cfg, &args),
        "send" | "interrupt" => send(&cfg, &args),
        "stop" => stop(&cfg, &args),
        "watch" => watch_cmd(&cfg, &args),
        "events" => events_cmd(&cfg, &args),
        "digest" => digest_cmd(&cfg, &args),
        "as" => as_cmd(cfg, &args),
        other => {
            eprintln!("pud: unknown command {other}; see pud --help");
            2
        }
    }
}

/// `pud as`: what the caller asked for over ssh, on this machine and nowhere else.
fn as_cmd(mut cfg: Config, args: &Args) -> i32 {
    let refuse = |e: String| {
        eprintln!("pud: {e}");
        2
    };
    let Some(name) = &args.target else {
        return refuse("as needs the name of a machine with allow in machines.toml; see pud --help".into());
    };
    let Some(caller) = cfg.callers.iter().find(|c| &c.name == name) else {
        return refuse(format!("no machine {name} with allow in machines.toml on this machine"));
    };
    let asked = match std::env::var("SSH_ORIGINAL_COMMAND") {
        Ok(a) => a,
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(_) => return refuse("the command is not UTF-8".into()),
    };
    let args = match caller::argv(name, &caller.allow, &asked).and_then(|a| parse_args(&a)) {
        Ok(a) => Args { by_caller: true, ..a },
        Err(e) => return refuse(e),
    };
    // Before any name is looked up, so that a caller cannot go on from here to another machine.
    cfg.machines.retain(Machine::is_local);
    if cfg.machines.is_empty() {
        return refuse("machines.toml has no [[machine]] for this machine: one with no ssh".into());
    }
    match args.command.as_str() {
        "ls" => ls(&cfg, &args),
        "read" => read(&cfg, &args),
        "chat" => chat_cmd(&cfg, &args),
        "send" | "interrupt" => send(&cfg, &args),
        "answer" => answer_cmd(&cfg, &args),
        other => refuse(format!("{other} is not for pud as")),
    }
}

fn status(cfg: &Config, json: bool) -> i32 {
    let sets = limits::load(cfg);
    let mut probes = probe::run_all_with(&cfg.machines, true);
    usage::fill(&mut probes);
    if json {
        let rows: Vec<String> = cfg.machines.iter().zip(&probes).map(|(m, p)| json_row(m, p)).collect();
        println!("[{}]", rows.join(","));
        return 0;
    }
    let width = cfg.machines.iter().map(|m| m.name.len()).max().unwrap_or(0).max(7);
    let seen = session::load_seen(&session::seen_path());
    println!("{:width$}  {:9}  {:8}  {:5}  {:9}  {:4}  {:10}  {:5}  {:18}  why", "machine", "state", "pud", "heavy", "load/core", "mem", "stall", "free", "needs");
    for (m, p) in cfg.machines.iter().zip(&probes) {
        let st = place::state(m, p);
        let (sessions, heavy, load, mem, stall, free, needs) = match p {
            Ok(p) => (
                format!("{}/{}", p.pud_sessions, place::budget(m, p)),
                format!("{}/{}", heavy::jobs(&p.heavy, None), place::heavy_budget(m, p)),
                format!("{:.2}", p.load_per_core()),
                format!("{}%", p.mem_used_pct()),
                match p.worst_stall() {
                    (_, share) if share < 1.0 => "-".into(),
                    (kind, share) => format!("{kind} {share:.0}%"),
                },
                p.disk_free_kb.map_or("-".into(), |kb| format!("{}G", kb >> 20)),
                session::rollup(&attentions(&p.list, &seen)),
            ),
            Err(_) => ("-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into()),
        };
        println!(
            "{:width$}  {:9}  {:8}  {:5}  {:9}  {:4}  {:10}  {:5}  {:18}  {}",
            m.name,
            st.word(),
            sessions,
            heavy,
            load,
            mem,
            stall,
            free,
            needs,
            reason_note(m, p)
        );
        if let Ok(p) = p
            && !p.heavy_jobs.is_empty()
        {
            println!("{:width$}  heavy: {}", "", plain(&heavy::holders(&p.heavy_jobs)));
        }
        if let Some(l) = p.as_ref().ok().and_then(|p| place::budget_over(m, p)) {
            println!("{:width$}  {l}", "");
        }
        if let Some(l) = p.as_ref().ok().and_then(|p| place::budget_differs(m, p)) {
            println!("{:width$}  {l}", "");
        }
        if let Ok(p) = p
            && !p.open_browsers.is_empty()
        {
            let kb: u64 = p.open_browsers.iter().map(|j| j.rss_kb).sum();
            println!("{:width$}  no heavy slot: {}; {:.1} GB of memory", "", plain(&heavy::holders(&p.open_browsers)), kb as f64 / 1_048_576.0);
        }
        if let Some(l) = place::budget_alone(m, p, &[]) {
            println!("{:width$}  {l}", "");
        }
        if let Some(l) = p.as_ref().ok().and_then(|p| limits::line(m, p, &sets)) {
            println!("{:width$}  {}", "", plain(&l));
        }
        for c in p.iter().flat_map(|p| &p.cargo_slots) {
            println!("{:width$}  cargo slot {}", "", plain(&c.line(&m.name)));
        }
    }
    let seen: Vec<(&str, &Probe)> = cfg.machines.iter().zip(&probes).filter_map(|(m, p)| Some((m.name.as_str(), p.as_ref().ok()?))).collect();
    for l in usage::lines(&seen) {
        println!("{l}");
    }
    0
}

/// The `why` text, plus notes that never change the state: what /tmp holds, low disk, and a rising load.
fn reason_note(m: &Machine, p: &Result<Probe, String>) -> String {
    let mut why = place::reason(m, p);
    if let Ok(p) = p {
        if let Some(t) = place::tmp_note(p) {
            why += &format!("; {t}");
        }
        let low = [place::disk_warning(m, p), place::runs_refused(m, p)].into_iter().flatten().collect::<Vec<_>>().join("; ");
        if !low.is_empty() {
            why += &format!("; {low}");
            if let Some(kb) = p.copies_kb.filter(|kb| *kb >> 20 > 0) {
                why += &format!(" (pud's copies take about {} GB; pud clean --all)", kb >> 20);
            }
        }
        cost::note(&m.name, m.is_local(), p, session::now_ms());
        if let Some(t) = trend::note(&m.name, p, session::now_ms()).text() {
            why += &format!("; {t}");
        }
    }
    why
}

fn attentions(list: &[Session], seen: &[(String, u64)]) -> Vec<Attention> {
    list.iter().map(|s| s.attention(session::seen_at(seen, &s.session_id))).collect()
}

struct Row<'a> {
    machine: &'a str,
    s: &'a Session,
    attn: Attention,
    /// The session's `@pud_task`, from its tmux session.
    task: Option<&'a str>,
    /// With `--tree`: its subagents (running, or all with `--all`) and process groups.
    subs: Vec<&'a tree::Subagent>,
    groups: Vec<tree::Group>,
    /// How many of its subagents run.
    agents: u32,
    /// Since when it is stalled (ms), by the last look of `pud events`.
    stalled: Option<u64>,
    /// A `pud run` of its that goes on for well past its usual time.
    slow: Option<String>,
}

fn machines(cfg: &Config, only: &Option<String>) -> Result<Vec<Machine>, i32> {
    match only {
        None => Ok(cfg.machines.clone()),
        Some(name) => match cfg.machines.iter().find(|m| &m.name == name) {
            Some(m) => Ok(vec![m.clone()]),
            None => {
                eprintln!("pud: no machine {name} in the config; names are in pud status");
                Err(2)
            }
        },
    }
}

/// Every live session on `machines` as (machine name, session); a failed probe is reported and
/// skipped. `others` adds the harnesses with no session file (pi-run, opencode, …), for commands
/// that need only a tmux target.
fn collect(machines: &[Machine], others: bool) -> Vec<(String, Session)> {
    collect_or_full(machines, others, &mut vec![]).0
}

/// `collect`, and whether a machine is missing only because its connection is full. What is in `said` is not said again.
fn collect_or_full(machines: &[Machine], others: bool, said: &mut Vec<String>) -> (Vec<(String, Session)>, bool) {
    let (mut all, mut full) = (vec![], false);
    for (m, p) in machines.iter().zip(probe::run_all(machines)) {
        match p {
            Ok(p) => {
                let rest = if others { p.others } else { vec![] };
                all.extend(p.list.into_iter().chain(rest).map(|s| (m.name.clone(), s)))
            }
            Err(e) => {
                full |= e.starts_with(ssh::FULL);
                say_once(said, format!("pud: {}: {e}", m.name));
            }
        }
    }
    (all, full)
}

fn say_once(said: &mut Vec<String>, line: String) {
    if !said.contains(&line) {
        eprintln!("{line}");
        said.push(line);
    }
}

/// The one session `query` names, or the refusal.
fn resolve<'a>(cfg: &Config, all: &'a [(String, Session)], query: &str) -> Result<(&'a String, &'a Session), String> {
    session::only(&session::find(all, query), query, &cfg.machines).map(|(m, s)| (m, s))
}

fn wait(cfg: &Config, args: &Args) -> i32 {
    let (Some(until), false) = (&args.until, args.targets.is_empty()) else {
        eprintln!("pud: wait needs sessions and --until idle|waiting|busy; try pud wait <session> --until idle");
        return 2;
    };
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let start = std::time::Instant::now();
    let limit = args.timeout.map(std::time::Duration::from_secs);
    let interval = wait::interval();
    let mut said = vec![];
    let mut all;
    let search = limit.unwrap_or_else(wait::search);
    loop {
        let full;
        (all, full) = collect_or_full(&machines, false, &mut said);
        // A session that is not seen may be on a machine whose connection is full, which passes.
        if !full || start.elapsed() >= search || args.targets.iter().all(|q| resolve(cfg, &all, q).is_ok()) {
            break;
        }
        std::thread::sleep(interval.min(search.saturating_sub(start.elapsed())));
    }
    let mut targets: Vec<wait::Target> = vec![];
    for q in &args.targets {
        match resolve(cfg, &all, q) {
            Ok((m, s)) => {
                let t = wait::Target { machine: m.clone(), session_id: s.session_id.clone(), label: wait::label(m, s) };
                if !targets.contains(&t) {
                    targets.push(t);
                }
            }
            Err(e) => {
                eprintln!("pud: {e}");
                return 1;
            }
        }
    }
    // Later rounds probe only the machines holding a named session.
    let held: Vec<Machine> = machines.iter().filter(|m| targets.iter().any(|t| t.machine == m.name)).cloned().collect();
    let mut round: Vec<(String, Vec<Session>)> = held
        .iter()
        .map(|m| (m.name.clone(), all.iter().filter(|(n, _)| n == &m.name).map(|(_, s)| s.clone()).collect()))
        .collect();
    loop {
        let expired = limit.is_some_and(|l| start.elapsed() >= l);
        match wait::decide(&targets, &round, until, args.any, expired) {
            wait::Verdict::Pending => {}
            wait::Verdict::Reached(names) => {
                println!("{until}: {}", names.join(", "));
                return 0;
            }
            wait::Verdict::Ended(names) => {
                eprintln!("pud: ended: {}; its session file is gone or its pid is dead", names.join(", "));
                return 2;
            }
            wait::Verdict::Timeout(names) => {
                eprintln!("pud: timeout after {}s; not {until}: {}", args.timeout.unwrap_or(0), names.join(", "));
                return 1;
            }
        }
        let nap = limit.map_or(interval, |l| interval.min(l.saturating_sub(start.elapsed())));
        std::thread::sleep(nap);
        round = held
            .iter()
            .zip(probe::run_all(&held))
            .filter_map(|(m, p)| match p {
                Ok(p) => Some((m.name.clone(), p.list)),
                Err(e) if e.starts_with(ssh::FULL) => {
                    say_once(&mut said, format!("pud: {}: {e}", m.name));
                    None
                }
                Err(e) => {
                    eprintln!("pud: {}: {e}", m.name);
                    None
                }
            })
            .collect();
    }
}

/// `pud send` and `pud interrupt`. With `ui`, the callers of `send::deliver` and `send::interrupt`.
fn send(cfg: &Config, args: &Args) -> i32 {
    let interrupt = args.command == "interrupt";
    let mut names = args.targets.clone();
    let text = if interrupt { None } else { names.pop() };
    let refusal = if interrupt && (args.all || args.if_idle) {
        Some("interrupt takes session names and --force only; try pud interrupt <session>")
    } else if interrupt && names.is_empty() {
        Some("interrupt needs sessions; names are in pud ls")
    } else if !interrupt && text.as_deref().is_none_or(str::is_empty) {
        Some("send needs the text last; try pud send <session> \"text\"")
    } else if args.all && !names.is_empty() {
        Some("--all takes no session names, only the text; quote the text as one argument")
    } else if !interrupt && !args.all && names.is_empty() {
        Some("send needs sessions or --all before the text; try pud send <session> \"text\"")
    } else {
        None
    };
    if let Some(r) = refusal {
        eprintln!("pud: {r}");
        return 2;
    }
    let text = match (text, &args.preamble) {
        (Some(t), Some(file)) => match preamble::load(file, "pud send").and_then(|p| preamble::before(&p, &t)) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("pud: {e}");
                return 2;
            }
        },
        (t, _) => t,
    };
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let probed = collect(&machines, true);
    let (all, no_file): (Vec<_>, Vec<_>) = probed.into_iter().partition(|(_, s)| !s.session_id.is_empty());
    let mut picked: Vec<(&String, &Session)> = vec![];
    if args.all {
        picked.extend(all.iter().filter(|(_, s)| !s.tmux.is_empty()).map(|(m, s)| (m, s)));
        if picked.is_empty() {
            println!("no live Claude sessions in tmux");
            return 0;
        }
    }
    for q in &names {
        // One with no session file yet, only by the tmux name pud start printed, and never quietly
        // the one on another machine that has the same name. One row a machine: Claude's, or with a
        // session file its own, whatever runs in another pane there.
        let claude = |s: &Session| ["claude", "claudejail"].contains(&s.harness_word());
        let hits = session::find(&all, q);
        let mut started: Vec<_> = no_file
            .iter()
            .filter(|(m, s)| !interrupt && attach::tmux_session(s).is_some_and(|t| t.starts_with("pud-") && (q == t || *q == format!("{m}:{t}"))) && !hits.iter().any(|h| h.0 == *m))
            .collect();
        started.sort_by_key(|(m, s)| (m, !claude(s)));
        started.dedup_by_key(|(m, _)| m);
        let found = match (hits.is_empty(), started.as_slice()) {
            (_, []) => resolve(cfg, &all, q),
            (true, [(m, s)]) if claude(s) => Ok((m, s)),
            (true, [(m, _)]) => Err(format!("{q} on {m} shows no Claude session, so pud does not type into it; pud read or attach it")),
            (_, new) => session::only(&[&hits, new].concat(), q, &cfg.machines).map(|(m, s)| (m, s)),
        };
        match found {
            Ok(found) => {
                if !picked.iter().any(|(m, s)| *m == found.0 && (&s.session_id, &s.tmux) == (&found.1.session_id, &found.1.tmux)) {
                    picked.push(found);
                }
            }
            Err(e) => {
                eprintln!("pud: {e}");
                return 1;
            }
        }
    }
    // The pane running pud, so --all does not type into its own prompt.
    let me = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty());
    let opts = send::Opts { force: args.force, if_idle: args.if_idle, read: true };
    let sets = &limits::load(cfg);
    let cap = send::hold_cap();
    let outcomes: Vec<send::Outcome> = std::thread::scope(|scope| {
        let handles: Vec<_> = picked
            .iter()
            .enumerate()
            .map(|(i, (name, s))| {
                let m = machines.iter().find(|m| &m.name == *name).expect("machine of a found session");
                let (me, text) = (me.as_deref(), text.as_deref());
                scope.spawn(move || {
                    if s.tmux.is_empty() {
                        return send::Outcome::Refused("not in tmux, so pud cannot type into it; run it inside tmux (pud start does)".into());
                    }
                    let pane = read::pane(&s.tmux);
                    if m.is_local() && me == Some(pane) {
                        return send::Outcome::Skipped("this is the session running pud".into());
                    }
                    match text {
                        None => send::interrupt(m, pane, &s.session_id, s.pid, opts.force),
                        Some(t) => send::deliver(m, pane, &s.session_id, s.pid, &limits::fill(t, m, &s.session_id, sets), &format!("pud-send-{}-{i}", std::process::id()), opts, cap),
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| send::Outcome::Failed("panicked".into()))).collect()
    });
    let mut code = 0;
    for ((m, s), o) in picked.iter().zip(&outcomes) {
        println!("{}", o.line(&wait::label(m, s)));
        if !o.ok() {
            code = 1;
        }
    }
    code
}

/// `pud stop`. The only caller of `stop::stop`.
fn stop(cfg: &Config, args: &Args) -> i32 {
    if args.targets.is_empty() || args.all || args.if_idle {
        eprintln!("pud: stop takes session names and --force; try pud stop <session>");
        return 2;
    }
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let all = collect(&machines, false);
    let mut picked: Vec<(&String, &Session)> = vec![];
    for q in &args.targets {
        match resolve(cfg, &all, q) {
            Ok(found) => {
                if !picked.iter().any(|(m, s)| *m == found.0 && s.session_id == found.1.session_id) {
                    picked.push(found);
                }
            }
            Err(e) => {
                eprintln!("pud: {e}");
                return 1;
            }
        }
    }
    let me = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty());
    let (hold, wait) = (send::hold_cap(), stop::wait_cap());
    let outcomes: Vec<stop::Outcome> = std::thread::scope(|scope| {
        let handles: Vec<_> = picked
            .iter()
            .enumerate()
            .map(|(i, (name, s))| {
                let m = machines.iter().find(|m| &m.name == *name).expect("machine of a found session");
                let me = me.as_deref();
                scope.spawn(move || {
                    if s.tmux.is_empty() {
                        return stop::Outcome::Refused("not in tmux, so it was not started by pud; end it yourself".into());
                    }
                    let pane = read::pane(&s.tmux);
                    if m.is_local() && me == Some(pane) {
                        return stop::Outcome::Refused("this is the session running pud; end it yourself".into());
                    }
                    let buffer = format!("pud-stop-{}-{i}", std::process::id());
                    let t = stop::Target { name: stop::tmux_session(&s.tmux), pane, session_id: &s.session_id, pid: s.pid, buffer: &buffer };
                    stop::stop(m, &t, args.force, hold, wait)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| stop::Outcome::Failed("panicked".into()))).collect()
    });
    let mut code = 0;
    for ((m, s), o) in picked.iter().zip(&outcomes) {
        println!("{}", o.line(&wait::label(m, s)));
        if !o.ok() {
            code = 1;
        }
    }
    code
}

/// One look at every machine for the watch and `events`: the live sessions, the machines that answered, and
/// with `levels` the load and machine lines; `logs` is for the event log, which has the low disk and
/// the stalls too. A failure is reported when it changes from what `errors` holds, not every round.
fn look(machines: &[Machine], errors: &mut [Option<String>], mut levels: Option<&mut Vec<watch::Level>>, logs: bool) -> (Vec<watch::Entry>, Vec<String>, Vec<String>) {
    let (mut cur, mut answered, mut loads) = (vec![], vec![], vec![]);
    let local = Config { machines: machines.to_vec(), callers: vec![], ntfy: None, sweep: Default::default() };
    let sets = if levels.is_some() { limits::load(&local) } else { vec![] };
    // Without it, subagents are read only where there is a limit on them.
    let tree = logs || levels.is_some() && (machines.iter().any(|m| m.agents.is_some()) || sets.iter().any(|s| s.what == "agents"));
    for (i, (m, p)) in machines.iter().zip(probe::run_all_with(machines, tree)).enumerate() {
        match p {
            Ok(mut p) => {
                if errors[i].take().is_some() {
                    eprintln!("pud: {}: answers again", m.name);
                }
                answered.push(m.name.clone());
                if let Some(levels) = levels.as_deref_mut() {
                    let now = session::now_ms();
                    // In a sandbox the owner's tmux, or what runs in it, may be out of sight.
                    if m.is_local() && sweep::sandboxed() {
                        p.tmux_pid = None;
                    }
                    // By name too: after a restart of the machine another program can have the pid.
                    let runs = |pid: u32| m.is_local() && std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.starts_with("tmux"));
                    loads.extend(watch::up_lines(levels, &m.name, &p, runs));
                    if tree {
                        loads.extend(watch::over_lines(levels, m, &p, &sets));
                    }
                    if logs {
                        loads.extend(watch::disk_line(levels, m, &p));
                    }
                    loads.extend(watch::load_line(levels, &m.name, &p, &trend::note(&m.name, &p, now), now));
                    cost::note(&m.name, m.is_local(), &p, now);
                }
                cur.extend(p.list.iter().map(|s| watch::Entry {
                    machine: m.name.clone(),
                    session: s.clone(),
                    task: p.task_of(&s.tmux).map(String::from),
                    under: stall::under(&p, s),
                }));
            }
            Err(e) => {
                if errors[i].as_ref() != Some(&e) {
                    eprintln!("pud: {}: {e}", m.name);
                }
                if let Some(levels) = levels.as_deref_mut() {
                    loads.extend(watch::down_line(levels, &m.name, &e));
                    watch::load_unknown(levels, &m.name);
                }
                errors[i] = Some(e);
            }
        }
    }
    (cur, answered, loads)
}

/// How long `events` waits for another one that is looking at the machines, before it goes on with the log as it is.
const EVENTS_TURN: Duration = Duration::from_secs(30);

/// `pud events`: adds what is new to the log, and prints what the consumer has not acknowledged.
fn events_cmd(cfg: &Config, args: &Args) -> i32 {
    if args.check {
        if args.record || args.consumer.is_some() || args.ack.is_some() || args.wait_s.is_some() {
            eprintln!("pud: events --check only says which parts are on; give it alone");
            return 2;
        }
        return events_check(cfg);
    }
    if args.notify && !args.record {
        eprintln!("pud: --notify goes with events --record, the one that goes on looking");
        return 2;
    }
    if args.record {
        if args.consumer.is_some() || args.ack.is_some() || args.wait_s.is_some() || args.machine.is_some() {
            eprintln!("pud: events --record only looks and logs, and takes nothing but --interval and --notify; read the log with another pud events --consumer <name>");
            return 2;
        }
        let e = events::Store::open(events::Store::default_dir()).and_then(|s| events_record(cfg, &s, Duration::from_secs(args.interval.unwrap_or(watch::POLL_S)), args.notify));
        eprintln!("pud: {}", e.unwrap_err());
        return 1;
    }
    let Some(name) = &args.consumer else {
        eprintln!("pud: events needs a name to remember what you have seen; try pud events --consumer <name>");
        return 2;
    };
    if args.machine.is_some() {
        eprintln!("pud: events are of every machine, as every consumer shares the log; drop --machine");
        return 2;
    }
    let done = events::Store::open(events::Store::default_dir()).and_then(|s| {
        if let Some(id) = args.ack {
            let c = s.ack(name, id)?;
            if args.wait_s.is_none() {
                println!("{name}: acknowledged up to {}", c.acked);
                return Ok(());
            }
        }
        events_wait(cfg, &s, name, Duration::from_secs(args.wait_s.unwrap_or(0)), Duration::from_secs(args.interval.unwrap_or(watch::POLL_S)))
    });
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("pud: {e}");
            1
        }
    }
}

fn events_wait(cfg: &Config, store: &events::Store, name: &str, limit: Duration, interval: Duration) -> Result<(), String> {
    let start = Instant::now();
    let me = std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|v| !v.is_empty());
    let mut errors: Vec<Option<String>> = vec![None; cfg.machines.len()];
    // Before the first look, so that what it finds is news to a new consumer.
    store.join(name)?;
    let (mut first, mut told) = (true, false);
    loop {
        let left = limit.saturating_sub(start.elapsed());
        // Another consumer's look will do, but the first and the last are its own, for the state of now.
        let own = first || left.is_zero();
        let due = || own || store.looked().is_none_or(|t| t >= interval);
        if due() {
            match store.turn(EVENTS_TURN)? {
                // The one that had the turn may have looked meanwhile.
                Some(_) if !due() => {}
                Some(_turn) => events_look(cfg, store, &mut errors)?,
                None => eprintln!("pud: another pud events has been looking at the machines for {}s; going by the log", EVENTS_TURN.as_secs()),
            }
        }
        first = false;
        let (mut owed, lost) = store.owed(name)?;
        if lost > 0 && !told {
            eprintln!("pud: {lost} older events are no longer in the log (some may be this session's own); pud ls shows how things are now");
            told = true;
        }
        owed.retain(|e| me.as_deref() != Some(e.session()));
        if let Some(last) = owed.last().map(|e| e.id) {
            // Before they are printed: a reader may acknowledge a line as soon as it has it.
            store.given(name, last)?;
            let lines: Vec<String> = owed.iter().map(events::Event::shown).collect();
            return match print_lines(&lines) {
                Ok(()) => {
                    eprintln!("pud: they come again until: pud events --consumer {name} --ack {last}");
                    Ok(())
                }
                // The reader is gone; it acknowledged nothing, so they come again.
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                Err(e) => Err(format!("cannot write to stdout: {e}")),
            };
        }
        if left.is_zero() {
            eprintln!("pud: no new events");
            return Ok(());
        }
        std::thread::sleep(interval.min(limit.saturating_sub(start.elapsed())));
    }
}

/// Looks at the machines for ever, so that the log goes on while no consumer waits. Returns only an error of the
/// start: a look that fails (a full disk, say) is said once and tried again.
fn events_record(cfg: &Config, store: &events::Store, interval: Duration, notify: bool) -> Result<std::convert::Infallible, String> {
    let _held = store.recorder(if notify { "notify" } else { "quiet" })?.ok_or("another pud events --record runs already, and one is enough")?;
    let mut errors: Vec<Option<String>> = vec![None; cfg.machines.len()];
    let mut failed = String::new();
    // Of what is logged from now on, whoever logs it.
    let (mut told, mut mute) = (notice::Notices::new(store.log()?.last().map_or(0, |e| e.id)), String::new());
    loop {
        if notify {
            notices(store, &mut told, &mut mute);
        }
        // A consumer that waits looks too; whoever did last, the next look is due an interval later.
        let rest = store.looked().map_or(Duration::ZERO, |t| interval.saturating_sub(t));
        if !rest.is_zero() {
            std::thread::sleep(rest);
            continue;
        }
        let done = match store.turn(EVENTS_TURN) {
            Ok(Some(_turn)) if store.looked().is_none_or(|t| t >= interval) => events_look(cfg, store, &mut errors),
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        let now = done.err().unwrap_or_default();
        if now != failed && !now.is_empty() {
            eprintln!("pud: {now}; trying again every {}s", interval.as_secs().max(1));
        }
        // Never without a pause: on a disk whose clock runs ahead the last look is always of a time to come.
        std::thread::sleep(if now.is_empty() { Duration::from_secs(1) } else { interval.max(Duration::from_secs(1)) });
        failed = now;
    }
}

/// Shows what needs the owner of what was logged. What keeps the desktop from showing it is said when it changes.
fn notices(store: &events::Store, told: &mut notice::Notices, mute: &mut String) {
    let new = {
        // Not in the middle of another one's look, when the log is ahead of the record.
        let Ok(Some(_turn)) = store.turn(Duration::ZERO) else { return };
        let (Ok(all), Some(looked)) = (store.log(), store.looked_at()) else { return };
        told.next(&all, &store.record().0, looked, session::now_ms())
    };
    if new.is_empty() {
        return;
    }
    // Without a reader the desktop still has them.
    let _ = print_lines(&new);
    let why = notice::desktop(&new).err().unwrap_or_default();
    if !why.is_empty() && why != *mute {
        eprintln!("pud: {why}");
    }
    *mute = why;
}

/// Looks at the machines and logs what changed since the last look.
fn events_look(cfg: &Config, store: &events::Store, errors: &mut [Option<String>]) -> Result<(), String> {
    let (prev, mut levels) = store.record();
    let (cur, answered, loads) = look(&cfg.machines, errors, Some(&mut levels), true);
    let now = session::now_ms();
    // No seen marks: that the owner has looked must not hide a turn's end from an overseer.
    let (pushes, next) = watch::step(&prev, &cur, &answered, &[], now);
    let (started, ended) = watch::lifecycle(&prev, &cur, &answered);
    let life = |l: Vec<watch::Life>| l.into_iter().map(|l| (l.at, l.line)).collect::<Vec<_>>();
    let mut new = life(started);
    new.extend(pushes.into_iter().map(|p| (p.at, p.line)));
    new.extend(life(watch::reports(&prev, &cur, &answered)));
    new.extend(life(ended));
    new.extend(loads.into_iter().map(|l| (0, l)));
    let going = runs::going(&runs::going_dir());
    let busy: Vec<String> = going.iter().map(|g| g.session.clone()).filter(|s| !s.is_empty()).collect();
    let (stalled, quiet) = stall::step(&stall::parse(&store.kept(STALLS)), &prev, &cur, &answered, &busy, now);
    new.extend(stalled.into_iter().map(|l| (0, l)));
    let (slow, told) = slow_runs(&going, &store.kept(SLOW), now / 1000);
    new.extend(slow.into_iter().map(|l| (0, l)));
    // Never a time to come, from a clock that runs ahead.
    new.iter_mut().for_each(|(at, _)| *at = if *at == 0 { now } else { now.min(*at) });
    store.add(&new, &next, &levels)?;
    store.keep(STALLS, &stall::text(&quiet))?;
    store.keep(SLOW, &told)
}

/// What a look keeps beside the log: `stall::text`, and the runs that were said to be slow.
const STALLS: &str = "stalls";
const SLOW: &str = "slow";

/// A `run` line for each run in flight that is well past its usual time and is not in `told` yet, and the new `told`.
fn slow_runs(going: &[runs::Going], told: &str, now: u64) -> (Vec<String>, String) {
    let past = if going.is_empty() { vec![] } else { runs::load(&runs::path(), now, runs::KEEP_DAYS as u32).unwrap_or_default() };
    let (mut lines, mut keep) = (vec![], String::new());
    for g in going {
        let key = format!("{} {}", g.pid, g.since);
        // Once said it stays said while it runs, also when its past cannot be read for a moment.
        if !told.lines().any(|l| l == key) {
            let Some(why) = g.slow(&past) else { continue };
            lines.push(watch::line("run", &g.machine, &g.session, "slow", &g.cwd, &why));
        }
        keep += &(key + "\n");
    }
    (lines, keep)
}

/// `pud digest`: what the log says since then, and what waits for the owner. Looks at no machine.
fn digest_cmd(cfg: &Config, args: &Args) -> i32 {
    let now = session::now_ms();
    let since = args.since.as_deref().unwrap_or("24h");
    let Some(from) = events::since(since, now) else {
        eprintln!("pud: --since takes 90m, 8h or 2d, or a UTC time such as 2026-12-24 or 2026-12-24T22:00");
        return 2;
    };
    let store = events::Store::at(events::Store::default_dir());
    let all = match store.log() {
        Ok(all) => all,
        Err(e) => {
            eprintln!("pud: {e}");
            return 1;
        }
    };
    let (record, _) = store.record();
    let page = digest::page(&digest::Look {
        from,
        now,
        events: &all,
        record: &record,
        quiet: &stall::parse(&store.kept(STALLS)),
        going: &runs::going(&runs::going_dir()),
        past: &runs::load(&runs::path(), now / 1000, runs::KEEP_DAYS as u32).unwrap_or_default(),
        here: cfg.machines.iter().find(|m| m.is_local()).map_or("", |m| m.name.as_str()),
    });
    let looked = store.looked().map(|t| t.as_secs());
    let last = looked.map_or("never".into(), |s| format!("{} ago", session::age(s * 1000)));
    let mut lines = vec![format!("since {} (UTC), last look {last}", events::utc(from))];
    lines.extend(all.first().filter(|e| e.id > 1 && e.at > from).map(|e| format!("the log begins at {}: older events were dropped", events::utc(e.at))));
    lines.extend(digest::stale(looked, store.recording().is_some()));
    if page.is_empty() {
        lines.push("nothing happened that the log has".into());
    }
    lines.extend(page);
    i32::from(print_lines(&lines).is_err_and(|e| e.kind() != std::io::ErrorKind::BrokenPipe))
}

/// `pud events --check`: which parts of the watcher are on, a line each. Exits 1 when one is off, ntfy apart, which is
/// off unless the owner wants it.
fn events_check(cfg: &Config) -> i32 {
    let store = events::Store::at(events::Store::default_dir());
    let how = store.recording();
    let looked = store.looked().map_or("never looked".into(), |t| format!("last look {} ago", session::age(t.as_millis() as u64)));
    // Not known in a sandbox, or without systemd; then the lock has said what matters.
    let unit = std::process::Command::new("systemctl").args(["--user", "is-enabled", "pud-events"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output();
    let unit = unit.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).lines().next().map(str::to_string)).filter(|s| !s.is_empty()).unwrap_or("not known here".into());
    let mut off = how.is_none();
    match &how {
        Some(_) => println!("recorder: on, {looked}; unit pud-events: {unit}"),
        None => println!("recorder: off, {looked}; unit pud-events: {unit}; docs/events-record.md in pud's repo has it"),
    }
    match how.as_deref() {
        Some("notify") if which("notify-send") => println!("notices: on, on the desktop and in the recorder's output"),
        Some("notify") => {
            off = true;
            println!("notices: only in the recorder's output; install libnotify for notify-send");
        }
        _ => {
            off = true;
            println!("notices: off; run the recorder with --notify");
        }
    }
    let settings = preamble::claude_dir().join("settings.json");
    let commands = hook::commands(&std::fs::read_to_string(&settings).unwrap_or_default());
    for (what, command, doc) in [("builds", "pud hook", "docs/build-hook.md"), ("subagents", "pud room --agent --hook", "docs/agent-limit-hook.md")] {
        match &commands {
            Ok(all) if all.iter().any(|c| c.contains(command)) => println!("hook for {what}: on"),
            Ok(_) => {
                off = true;
                println!("hook for {what}: off in {}; {doc} in pud's repo has it", settings.display());
            }
            Err(e) => {
                off = true;
                println!("hook for {what}: off, {}: {e}", settings.display());
            }
        }
    }
    match cfg.ntfy.as_ref().map(|n| watch::target(None, None, Some(n)).and_then(|t| watch::reachable(&t).map(|()| t))) {
        None => println!("ntfy: off, as by default; an [ntfy] table in machines.toml and pud watch turn it on"),
        Some(Ok(t)) => match watch::token(cfg.ntfy.as_ref()) {
            Ok(_) => println!("ntfy: {} answers; only pud watch posts to it", t.base),
            Err(e) => println!("ntfy: {} answers, but {e}", t.base),
        },
        Some(Err(e)) => println!("ntfy: does not answer: {e}"),
    }
    i32::from(off)
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// `pud watch`: one round per interval (or one with --once); see `watch::step`. With --stdout
/// and no --ntfy or --topic it only prints, and needs no server or token.
fn watch_cmd(cfg: &Config, args: &Args) -> i32 {
    let posts = !args.stdout || args.ntfy.is_some() || args.topic.is_some();
    let post = if posts {
        let target = match watch::target(args.ntfy.as_deref(), args.topic.as_deref(), cfg.ntfy.as_ref()) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("pud: {e}");
                return 2;
            }
        };
        match watch::token(cfg.ntfy.as_ref()) {
            Ok(token) => Some((target, token)),
            Err(e) => {
                eprintln!("pud: {e}");
                return 2;
            }
        }
    } else {
        None
    };
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let path = if posts { watch::state_path() } else { watch::stdout_state_path() };
    let interval = std::time::Duration::from_secs(args.interval.unwrap_or(watch::POLL_S));
    let mut errors: Vec<Option<String>> = vec![None; machines.len()];
    // The record of the last round when it could not be saved, so its events are not repeated.
    let mut unsaved: Option<Vec<watch::Record>> = None;
    let levels_path = path.with_extension("load");
    let mut levels = if args.stdout { watch::load_levels(&levels_path) } else { vec![] };
    loop {
        let before = levels.clone();
        let (cur, answered, loads) = look(&machines, &mut errors, args.stdout.then_some(&mut levels), false);
        let prev = unsaved.take().unwrap_or_else(|| watch::load(&path));
        let seen = session::load_seen(&session::seen_path());
        let (pushes, mut next) = watch::step(&prev, &cur, &answered, &seen, session::now_ms());
        let said = if args.stdout { watch::reports(&prev, &cur, &answered) } else { vec![] };
        let (started, ended) = if args.stdout { watch::lifecycle(&prev, &cur, &answered) } else { (vec![], vec![]) };
        // A session whose push failed is put back as it was, so none of its lines is printed
        // this round: the next one finds the same events.
        let mut unsent: Vec<&watch::Push> = vec![];
        let mut lines = vec![];
        for p in &pushes {
            if !p.kind.posts() {
                lines.extend(args.stdout.then(|| p.line.clone()));
                continue;
            }
            match post.as_ref().map_or(Ok(()), |(target, token)| watch::post(target, token, p)) {
                Ok(()) if args.stdout => lines.push(p.line.clone()),
                Ok(()) => lines.push(format!("pushed {}: {} ({})", p.kind.word(), p.title, p.body)),
                Err(e) => {
                    eprintln!("pud: push failed, retried next round: {}: {e}", p.title);
                    watch::revert(&mut next, &prev, p);
                    unsent.push(p);
                }
            }
        }
        let sent = |l: &&watch::Life| !unsent.iter().any(|p| p.machine == l.machine && p.session_id == l.session_id);
        let lines: Vec<String> = started.iter().filter(sent).map(|l| l.line.clone()).chain(lines).chain(said.iter().filter(sent).map(|l| l.line.clone())).chain(ended.iter().map(|l| l.line.clone())).chain(loads.iter().cloned()).collect();
        // What was posted is recorded whatever becomes of the lines. Lines alone are recorded
        // only once printed: if the reader is gone, the next run prints them.
        let printed = print_lines(&lines);
        let mut failed = !unsent.is_empty();
        if (printed.is_ok() || posts)
            && let Err(e) = watch::save(&path, &next)
        {
            eprintln!("pud: {e}");
            failed = true;
            unsaved = Some(next);
        }
        match printed {
            // After the record, whose directory it needs.
            Ok(()) if levels != before => {
                if let Err(e) = watch::merge_levels(&levels_path, &levels, &machines.iter().map(|m| m.name.as_str()).collect::<Vec<_>>()) {
                    eprintln!("pud: {e}");
                    failed = true;
                }
            }
            Ok(()) => {}
            Err(e) if args.stdout && e.kind() == std::io::ErrorKind::BrokenPipe => return 0,
            Err(e) => {
                eprintln!("pud: cannot write to stdout: {e}");
                return 1;
            }
        }
        if args.once {
            return if failed { 1 } else { 0 };
        }
        std::thread::sleep(interval);
    }
}

/// Each line written and flushed on its own, so a reader on a pipe gets it at once.
fn print_lines(lines: &[String]) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    for l in lines {
        writeln!(out, "{l}")?;
        out.flush()?;
    }
    Ok(())
}

/// `pud login`: the one ssh login the owner approves, which later commands share.
fn login(cfg: &Config, args: &Args) -> i32 {
    let Some(name) = &args.target else {
        eprintln!("pud: login needs a machine; names are in pud status");
        return 2;
    };
    let m = match machines(cfg, &Some(name.clone())) {
        Ok(m) => m[0].clone(),
        Err(code) => return code,
    };
    let Some(dest) = &m.ssh else {
        eprintln!("pud: {name} is this machine; no login needed");
        return 2;
    };
    if ssh::is_up(dest) {
        println!("{name}: already logged in");
        return 0;
    }
    match ssh::login(dest) {
        Ok(false) => {
            println!("{name}: already logged in");
            0
        }
        Ok(true) => {
            println!("{name}: logged in; stays up until the network drops or this machine restarts");
            match facts::ask(&m, session::now_ms()) {
                Ok(_) => println!("pud facts {name} shows what it has"),
                Err(e) => eprintln!("pud: warning: no facts of {name}: {e}"),
            }
            0
        }
        Err(e) => {
            let note = if sweep::sandboxed() { "; this is a sandbox without the owner's keys: ask the owner to run it with !" } else { "" };
            eprintln!("pud: {e}{note}");
            1
        }
    }
}

/// `pud facts`: the sheet of one machine or of each, asked anew when it is a day old, missing or `--refresh`.
fn facts_cmd(cfg: &Config, args: &Args) -> i32 {
    let list = match machines(cfg, &args.target) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let now = session::now_ms();
    let sheet = |m: &Machine| {
        let kept = facts::kept(&m.name);
        match kept {
            Some(s) if !args.refresh && !s.stale(now) => (Some(s), None),
            kept => facts::ask(m, now).map_or_else(|e| (kept, Some(e)), |s| (Some(s), None)),
        }
    };
    let sheets: Vec<_> = std::thread::scope(|t| list.iter().map(|m| t.spawn(|| sheet(m))).collect::<Vec<_>>().into_iter().map(|h| h.join().expect("a look does not panic")).collect());
    let mut code = 0;
    for (m, (sheet, failed)) in list.iter().zip(sheets) {
        if let Some(e) = failed {
            eprintln!("pud: {}: {e}{}", m.name, if sheet.is_some() { "; this is the sheet from before" } else { "" });
            code = 1;
        }
        sheet.iter().flat_map(|s| s.lines(m, now)).for_each(|l| println!("{}", plain(&l)));
    }
    code
}

/// `pud report`, run by a session about itself.
fn report_cmd(args: &Args) -> i32 {
    let (state, text) = args.targets.split_first().map_or(("", String::new()), |(s, t)| (s.as_str(), t.join(" ")));
    let id = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let done = report::dir("pud-reports").ok_or("cannot tell which user this is".to_string()).and_then(|d| report::write(&d, &id, state, &text, session::now_ms()));
    match done {
        Ok(()) => {
            println!("reported: {state}");
            0
        }
        Err(e) => {
            eprintln!("pud: {e}");
            2
        }
    }
}

/// `pud card`, run by a session about itself.
fn card_cmd(args: &Args) -> i32 {
    let id = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let dir = || report::dir("pud-cards").ok_or("cannot tell which user this is".to_string());
    let done = match (&args.target, args.clear) {
        (None, true) => dir().and_then(|d| card::clear(&d, &id)).map(|()| "card taken down".to_string()),
        (Some(json), false) => {
            let mut given = String::new();
            let json = if json == "-" {
                // More than any card may be, and not all that comes.
                std::io::Read::read_to_string(&mut std::io::Read::take(std::io::stdin(), 1 << 16), &mut given).map(|_| given).map_err(|e| format!("cannot read the card: {e}"))
            } else {
                Ok(json.clone())
            };
            json.and_then(|j| Card::parse(&j)).and_then(|c| {
                let asks = !c.answers.is_empty();
                let card = card::put(&dir()?, &id, c, session::now_ms())?;
                let answer = format!("; an answer comes as a message that starts with [pud card {card}. It is a choice, and no approval of what needs the owner's");
                Ok(format!("card {card} is up{}", if asks { &answer } else { "" }))
            })
        }
        _ => Err("card takes the card as JSON, - to read it from stdin, or --clear; see pud --help".into()),
    };
    match done {
        Ok(said) => {
            println!("{said}");
            0
        }
        Err(e) => {
            eprintln!("pud: {e}");
            2
        }
    }
}

/// `pud answer`: each refusal has an exit code of its own (`card::Refusal`).
fn answer_cmd(cfg: &Config, args: &Args) -> i32 {
    let [query, card_id, answer_id] = args.targets.as_slice() else {
        eprintln!("pud: answer takes a session, the card's id and the answer's id, from pud ls --json");
        return 2;
    };
    if args.if_idle {
        eprintln!("pud: answer has no --if idle: one sent in a turn waits in the session's queue");
        return 2;
    }
    if args.force {
        eprintln!("pud: answer has no --force: a session that waits on something else than its card is answered in its pane");
        return 2;
    }
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let all = collect(&machines, false);
    let (machine, s) = match resolve(cfg, &all, query) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("pud: {e}");
            return 1;
        }
    };
    let m = machines.iter().find(|m| &m.name == machine).expect("machine of a found session");
    let done = card::answer(m, &s.session_id, s.card.as_ref(), card_id, answer_id, |text, guard| {
        if s.tmux.is_empty() {
            return send::Outcome::Refused("not in tmux, so pud cannot type into it".into());
        }
        let opts = send::Opts { force: false, if_idle: false, read: true };
        send::deliver_guarded(m, read::pane(&s.tmux), &s.session_id, s.pid, text, &format!("pud-answer-{}", std::process::id()), opts, send::hold_cap(), Some(guard))
    });
    match done {
        Ok(sent) => {
            println!("{}", sent.line(&wait::label(machine, s)));
            0
        }
        Err(r) => {
            eprintln!("pud: {}", r.line());
            r.code()
        }
    }
}

fn read(cfg: &Config, args: &Args) -> i32 {
    let Some(query) = &args.target else {
        eprintln!("pud: read needs a session; names are in pud ls");
        return 2;
    };
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let all = collect(&machines, true);
    let (machine, s) = match resolve(cfg, &all, query) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("pud: {e}");
            return 1;
        }
    };
    if s.tmux.is_empty() {
        eprintln!("pud: {query} is not in tmux, so it cannot be read; run it inside tmux (pud start does)");
        return 1;
    }
    let m = machines.iter().find(|m| &m.name == machine).expect("machine of a found session");
    let lines = args.lines.unwrap_or(read::DEFAULT_LINES);
    let text = match read::capture(m, read::pane(&s.tmux), lines) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("pud: {machine}: {e}");
            return 1;
        }
    };
    // -S counts history above the visible pane, so cut to the last N lines, minus blank padding.
    let rows: Vec<&str> = text.trim_end().lines().collect();
    for line in &rows[rows.len().saturating_sub(lines as usize)..] {
        println!("{line}");
    }
    saw(s);
    0
}

/// Marks `s` seen, unless an agent asks: `done` is what the owner has not looked at yet.
fn saw(s: &Session) {
    let agent = std::env::var_os("CLAUDE_CODE_SESSION_ID").is_some_and(|v| !v.is_empty());
    if !agent && !s.session_id.is_empty() && let Err(e) = session::mark_seen(&session::seen_path(), s) {
        eprintln!("pud: {e}");
    }
}

fn chat_cmd(cfg: &Config, args: &Args) -> i32 {
    let Some(query) = &args.target else {
        eprintln!("pud: chat needs a session; names are in pud ls");
        return 2;
    };
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let all = collect(&machines, true);
    let refuse = |e: String| {
        eprintln!("pud: {e}");
        1
    };
    let (machine, s) = match resolve(cfg, &all, query) {
        Ok(found) => found,
        Err(e) => return refuse(e),
    };
    if s.session_id.is_empty() {
        return refuse(format!("{query} has no conversation that pud can read, only Claude sessions have; pud read shows its pane"));
    }
    let m = machines.iter().find(|m| &m.name == machine).expect("machine of a found session");
    let chat = match chat::read(m, &s.session_id, args.sub.as_deref(), args.after.as_deref(), args.limit.unwrap_or(chat::DEFAULT_LIMIT) as usize) {
        Ok(c) => c,
        Err(e) => return refuse(format!("{machine}: {e}")),
    };
    if args.json {
        let items: Vec<String> = chat.messages.iter().map(chat::Message::json).collect();
        println!(
            "{{\"sessionId\":{},{}\"harness\":{},\"status\":{},\"more\":{},\"reset\":{},\"messages\":[{}]}}",
            jstr(&s.session_id),
            args.sub.as_ref().map_or(String::new(), |id| format!("\"sub\":{},", jstr(id))),
            jstr(s.harness_word()),
            jstr(&s.status),
            chat.more,
            chat.reset,
            items.join(",")
        );
    } else {
        chat.messages.iter().for_each(|c| println!("{}", c.plain()));
        if chat.reset {
            eprintln!("pud: that message is gone or too far back, so these are the newest and not only what is new");
        } else if chat.more {
            eprintln!("pud: there are older messages; --limit gets more");
        }
    }
    // A subagent's conversation is not the session's.
    if args.sub.is_none() {
        saw(s);
    }
    0
}

fn attach(cfg: &Config, args: &Args) -> i32 {
    let Some(query) = &args.target else {
        eprintln!("pud: attach needs a session; names are in pud ls");
        return 2;
    };
    let inside_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let all = collect(&machines, true);
    let (machine, s) = match attach::resolve(&all, query, &cfg.machines) {
        Ok((m, s)) => (m, s),
        Err(e) => {
            eprintln!("pud: {e}");
            return 1;
        }
    };
    let Some(name) = attach::tmux_session(s) else {
        eprintln!("pud: {query} is not in tmux, so it cannot be attached; run it inside tmux (pud start does)");
        return 1;
    };
    let m = machines.iter().find(|m| &m.name == machine).expect("machine of a found session");
    let switch = inside_tmux && m.ssh.is_none();
    if switch && args.ro {
        eprintln!("pud: --ro cannot switch inside tmux; run pud attach --ro from a plain terminal");
        return 2;
    }
    saw(s);
    if switch {
        eprintln!("pud: inside tmux, switching this client to {name}");
    }
    if inside_tmux && !switch {
        return match attach::hop(m, &s.tmux, args.ro, &std::env::var("TMUX").unwrap_or_default()) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("pud: {e}");
                1
            }
        };
    }
    match attach::run(m, &s.tmux, args.ro, inside_tmux) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("pud: {}: {e}", m.name);
            1
        }
    }
}

fn ls(cfg: &Config, args: &Args) -> i32 {
    if args.by.as_deref().is_some_and(|by| by != "repo") {
        eprintln!("pud: --by takes repo; try pud ls --by repo");
        return 2;
    }
    let machines = match machines(cfg, &args.machine) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let probes = probe::run_all_with(&machines, args.tree);
    let seen = session::load_seen(&session::seen_path());
    // What the last look of pud events kept, and the runs asked for here.
    let store = events::Store::at(events::Store::default_dir());
    let (quiet, looked) = (stall::parse(&store.kept(STALLS)), store.looked().map(|t| t.as_secs()));
    let going = runs::going(&runs::going_dir());
    let past = if going.is_empty() { vec![] } else { runs::load(&runs::path(), session::now_ms() / 1000, runs::KEEP_DAYS as u32).unwrap_or_default() };
    let mut rows: Vec<Row> = vec![];
    for (m, p) in machines.iter().zip(&probes) {
        match p {
            Ok(p) => rows.extend(p.list.iter().chain(&p.others).map(|s| Row {
                machine: &m.name,
                s,
                attn: s.attention(session::seen_at(&seen, &s.session_id)),
                task: p.task_of(&s.tmux),
                subs: if args.tree && !s.session_id.is_empty() {
                    p.subs.iter().filter(|(id, a)| *id == s.session_id && (args.all || !a.finished)).map(|(_, a)| a).collect()
                } else {
                    vec![]
                },
                groups: if args.tree { tree::groups(s.pid, &p.kids) } else { vec![] },
                agents: limits::running(p, &s.session_id),
                stalled: digest::stalled(&quiet, looked, &m.name, s),
                slow: going.iter().filter(|g| m.is_local() && !g.session.is_empty() && g.session == s.session_id).find_map(|g| g.slow(&past)),
            })),
            Err(e) => eprintln!("pud: {}: {e}", m.name),
        }
    }
    session::sort(&mut rows, &machines, |r| (r.machine, r.s, r.attn));
    if args.json {
        let items: Vec<String> = rows.iter().map(|r| ls_json(r, args.tree, !args.by_caller)).collect();
        println!("[{}]", items.join(","));
        return 0;
    }
    if rows.is_empty() {
        println!("no live agent sessions");
        return 0;
    }
    let home = config::home().to_string_lossy().into_owned();
    let dir = |s: &Session| match s.cwd.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ if s.cwd.is_empty() => "-".to_string(),
        _ => s.cwd.clone(),
    };
    let now = session::now_ms();
    let mw = rows.iter().map(|r| r.machine.len()).max().unwrap_or(0).max(7);
    // The harness, and the agent pud start --agent (or pi-run) runs in it.
    let who = |s: &Session| if s.agent.is_empty() { s.harness_word().to_string() } else { format!("{}:{}", s.harness_word(), s.agent) };
    let hw = rows.iter().map(|r| who(r.s).chars().count()).max().unwrap_or(0).max(7);
    let line = |r: &Row| {
        let name = if r.s.name.is_empty() { "-" } else { r.s.name.as_str() };
        let tmux = if r.s.tmux.is_empty() { "-" } else { r.s.tmux.as_str() };
        let time = if r.s.status_updated_at == 0 { "-".to_string() } else { session::age(now.saturating_sub(r.s.status_updated_at)) };
        let why = if r.s.why.is_empty() { String::new() } else { format!("  ({})", r.s.why) };
        let said = r.s.report.as_ref().map(|p| format!("  [{}]", p.short(now))).unwrap_or_default();
        let said = said + &r.s.card.as_ref().filter(|c| c.answered.is_none()).map(|c| format!("  [card {}: {}]", session::age(now.saturating_sub(c.at)), c.title)).unwrap_or_default();
        let quiet = r.stalled.map(|t| format!("  (stalled {})", session::age(now.saturating_sub(t)))).unwrap_or_default();
        let slow = r.slow.as_ref().map(|s| format!("  (slow: {s})")).unwrap_or_default();
        // Agents and other machines name these.
        let agents = if r.agents == 0 { String::new() } else { format!("  ({})", tree::agents(r.agents)) };
        let all = format!("{:mw$}  {:7}  {:>4}  {:hw$}  {}  {}  {}{agents}{why}{quiet}{slow}", r.machine, r.attn.word(), time, who(r.s), dir(r.s), name, tmux) + &said;
        plain(&all)
    };
    // --tree: one indented line per subagent, then per process group.
    let under = |r: &Row, indent: &str| {
        for a in &r.subs {
            println!("{indent}  {}", plain(&tree::sub_line(a)));
        }
        for g in &r.groups {
            println!("{indent}  {}", plain(&tree::group_line(g)));
        }
    };
    println!("{:mw$}  {:7}  {:>4}  {:hw$}  directory  name  tmux", "machine", "state", "time", "harness");
    if args.by.is_some() {
        let mut repos: Vec<&str> = rows.iter().map(|r| r.s.repo()).collect();
        repos.sort();
        repos.dedup();
        // Repos with a session that needs the owner first (stable, so both parts stay alphabetical).
        repos.sort_by_key(|repo| !rows.iter().any(|r| r.s.repo() == *repo && r.s.needs_owner(r.attn)));
        for repo in repos {
            let group: Vec<&Row> = rows.iter().filter(|r| r.s.repo() == repo).collect();
            println!("{} ({}): {}", plain(repo), group.len(), session::rollup_rows(group.iter().map(|r| (r.s, r.attn))));
            for r in group {
                println!("  {}", line(r));
                under(r, "  ");
            }
        }
    } else {
        for r in &rows {
            println!("{}", line(r));
            under(r, "");
        }
    }
    0
}

fn ls_json(r: &Row, with_tree: bool, with_processes: bool) -> String {
    // `task` is the tmux option @pud_task that pud start sets on the session; null without one.
    // `harness` names what runs it, `agent` the agent (@pud_agent, or pi-run's), and `nsPid` a
    // claudejail session's pid inside its namespace (`pid` is the host's). A harness with no
    // session file has an empty sessionId, status "unknown" (pi-run: "busy") and, but for
    // pi-run, statusUpdatedAt 0.
    // `needsOwner` is whether it stands in the first part of the list (docs/list-order.md).
    // `runningSubagents` is their number; --tree lists them.
    // `why` names the background shell under a session whose turn is done, else null; `report` is what
    // it last said with pud report, and `card` what it put up with pud card, else null. `stalled` is since when (ms) by pud events, and `slow` a run of its that is
    // well past its usual time, else null. With --tree,
    // `subagents` and `processes` follow; without, they are left out.
    let opt = |v: &str| if v.is_empty() { "null".to_string() } else { jstr(v) };
    let ms = |t: Option<u64>| t.map_or("null".to_string(), |t| t.to_string());
    let tree = if !with_tree {
        String::new()
    } else {
        let subs: Vec<String> = r
            .subs
            .iter()
            .map(|a| {
                format!(
                    "{{\"id\":{},\"agentType\":{},\"model\":{},\"description\":{},\"finished\":{},\"parent\":{},\"startedAt\":{},\"updatedAt\":{}}}",
                    jstr(&a.id),
                    opt(&a.agent_type),
                    opt(&a.model),
                    jstr(&a.description),
                    a.finished,
                    opt(&a.parent),
                    ms(a.started_at),
                    ms(a.updated_at)
                )
            })
            .collect();
        let groups: Vec<String> = r
            .groups
            .iter()
            .map(|g| {
                format!(
                    "{{\"class\":\"{}\",\"command\":{},\"count\":{},\"processes\":{},\"rss_kb\":{},\"seconds\":{},\"shell\":{},\"inner\":{}}}",
                    g.kind.word(),
                    jstr(&g.command),
                    g.count,
                    g.processes,
                    g.rss_kb,
                    g.secs,
                    g.shell,
                    g.inner.as_ref().map_or("null".to_string(), |(n, k)| format!("{{\"name\":{},\"count\":{k}}}", jstr(n)))
                )
            })
            .collect();
        // A command line can hold a secret that the conversation does not: none for a phone.
        let processes = if with_processes { format!(",\"processes\":[{}]", groups.join(",")) } else { String::new() };
        format!(",\"subagents\":[{}]{processes}", subs.join(","))
    };
    format!(
        "{{\"machine\":{},\"pid\":{},\"sessionId\":{},\"cwd\":{},\"name\":{},\"status\":{},\"statusUpdatedAt\":{},\"attention\":\"{}\",\"needsOwner\":{},\"tmux\":{},\"task\":{},\"harness\":{},\"agent\":{},\"nsPid\":{},\"runningSubagents\":{},\"why\":{},\"report\":{},\"card\":{},\"stalled\":{},\"slow\":{}{tree}}}",
        jstr(r.machine),
        r.s.pid,
        jstr(&r.s.session_id),
        jstr(&r.s.cwd),
        jstr(&r.s.name),
        jstr(&r.s.status),
        r.s.status_updated_at,
        r.attn.word(),
        r.s.needs_owner(r.attn),
        jstr(&r.s.tmux),
        r.task.map_or("null".to_string(), jstr),
        jstr(r.s.harness_word()),
        opt(&r.s.agent),
        r.s.ns_pid.map_or("null".to_string(), |p| p.to_string()),
        r.agents,
        // For a phone without the command, as with the processes.
        opt(if with_processes { &r.s.why } else { r.s.why.split(':').next().unwrap_or("") }),
        r.s.report.as_ref().map_or("null".to_string(), |p| format!("{{\"state\":{},\"at\":{},\"text\":{}}}", jstr(&p.state), p.at, jstr(&p.text))),
        r.s.card.as_ref().map_or("null".to_string(), Card::json),
        r.stalled.map_or("null".to_string(), |t| t.to_string()),
        opt(r.slow.as_deref().unwrap_or(""))
    )
}

/// `pud start`: pick a machine (or take `--on`), then one script there starts the session.
fn start(cfg: &Config, args: &Args) -> i32 {
    let Some(arg) = &args.target else {
        eprintln!("pud: start needs a repo; try pud start <repo> (a path, or a name under ~/r)");
        return 2;
    };
    if args.task.is_some() && args.label.is_some() {
        eprintln!("pud: --task labels the session itself; drop --label");
        return 2;
    }
    if args.task.is_some() && args.text.is_some() {
        eprintln!("pud: --task is the first prompt; give --task or a task text, not both");
        return 2;
    }
    let pre = match args.preamble.as_ref().map(|f| preamble::load(f, "pud start")).transpose() {
        Ok(Some(_)) if args.task.is_none() && args.text.is_none() => Err("a preamble goes before a prompt; give --task or a task text too".to_string()),
        r => r,
    };
    let (pre, text) = match pre.and_then(|p| match (&p, &args.text) {
        (Some(pre), Some(t)) => preamble::before(pre, t).map(|t| (None, Some(t))),
        _ => Ok((p, args.text.clone())),
    }) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pud: {e}");
            return 2;
        }
    };
    let repo = match start::resolve(arg, &config::home()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pud: {e}");
            return 2;
        }
    };
    // --on <name> is a pick over that one machine, so it is refused for the same reasons.
    let pool: Vec<Machine> = match args.on.as_deref() {
        None | Some("auto") => cfg.machines.clone(),
        Some(name) => match cfg.machines.iter().find(|m| m.name == name) {
            Some(m) => vec![m.clone()],
            None => {
                eprintln!("pud: no machine {name} in the config; names are in pud status");
                return 2;
            }
        },
    };
    let mut probes = probe::run_all(&pool);
    known(&pool, &mut probes, &repo.dir);
    // claudejail's sessions have a config directory of their own, whose account is not looked up.
    if !args.jail {
        usage::fill(&mut probes);
    }
    let choose = |probes: &[Result<Probe, String>]| place::pick(&pool, probes, &args.needs, &args.prefer);
    let mut chosen = choose(&probes);
    // Whether the usage limit is all that refuses: --force goes past it, and past nothing else.
    let mut only_usage = false;
    if chosen.is_err() {
        let without: Vec<_> = probes.iter().cloned().map(|p| p.map(|p| Probe { usage: None, ..p })).collect();
        let forced = choose(&without);
        only_usage = forced.is_ok();
        if args.force {
            if let Some(u) = forced.as_ref().ok().and_then(|i| probes[*i].as_ref().ok()?.usage) {
                eprintln!("pud: warning: {}; --force starts it anyway", u.why());
            }
            // When it is refused still, the reasons are those that --force leaves.
            (chosen, probes) = (forced, without);
        }
    }
    let i = match chosen {
        Ok(i) => i,
        Err(refused) => {
            match args.on.as_deref() {
                Some(name) if name != "auto" => eprintln!("pud: {name} cannot take it; try --on auto"),
                _ => eprintln!("pud: no machine has room"),
            }
            for (name, why) in refused {
                eprintln!("  {name}: {why}");
            }
            if only_usage {
                eprintln!("  wait for the reset, or the owner starts it now with --force");
            }
            return 1;
        }
    };
    let m = &pool[i];
    let sends = args.send && !m.is_local();
    if args.send && !sends {
        eprintln!("pud: --send: {} is this machine, so nothing is sent", m.name);
    }
    let here = cfg.machines.iter().find(|m| m.is_local()).map_or_else(config::hostname, |m| m.name.clone());
    let spec = start::Spec {
        sent: sends.then(|| carry::space(&here)),
        task: args.task.clone(),
        label: args.label.clone(),
        text: text.map(|t| limits::fill(&t, m, "", &[])),
        preamble: pre.map(|t| limits::fill(&t, m, "", &[])),
        jail: args.jail,
        agent: args.agent.clone(),
        model: args.model.clone(),
        limits: probes[i].as_ref().ok().map(|p| slice::limits(m, p)),
    };
    let script = match start::script(m, &repo, &spec) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("pud: {e}");
            return 2;
        }
    };
    if place::state(m, &probes[i]) == State::Warn {
        eprintln!("pud: warning: {} is busy, and gets one more: {}", m.name, place::reason(m, &probes[i]));
    }
    warn_disk(m, &probes[i]);
    let linger = probes[i].as_ref().ok().and_then(|p| p.linger);
    if let Some(w) = start::linger_warning(m, linger) {
        eprintln!("pud: warning: {w}");
    }
    if let Some(space) = &spec.sent {
        match carry::send(m, &repo, space) {
            Ok(said) => eprintln!("pud: {said}"),
            Err(e) => {
                eprintln!("pud: {}: {e}", m.name);
                return 1;
            }
        }
    }
    match start::run(m, &script) {
        Ok(s) => {
            for w in &s.warnings {
                eprintln!("pud: warning: {w}");
            }
            let mut label = args.task.as_ref().map(|t| format!(" (task {t})")).unwrap_or_default();
            if let Some(a) = &args.agent {
                label += &format!(" as {a}");
            }
            if let Some(model) = &args.model {
                label += &format!(", model {model}");
            }
            println!("started {} on {}{label}", s.session, m.name);
            0
        }
        Err(e) => {
            eprintln!("pud: {}: {e}", m.name);
            1
        }
    }
}

/// `pud fetch`: the branches of a repo's checkout on another machine, into `pud-<machine>/` here.
fn fetch(cfg: &Config, args: &Args) -> i32 {
    let (Some(arg), Some(on)) = (&args.target, args.on.as_ref().filter(|n| *n != "auto")) else {
        eprintln!("pud: fetch needs a repo and a machine; try pud fetch <repo> --on <machine> [<branch>...]");
        return 2;
    };
    let m = match machines(cfg, &Some(on.clone())) {
        Ok(m) => m[0].clone(),
        Err(code) => return code,
    };
    let space = carry::space(&m.name);
    let done = start::resolve(arg, &config::home()).and_then(|r| Ok((carry::fetch(&m, &r, &space, &args.targets)?, r)));
    let (found, repo) = match done {
        Ok(f) => f,
        Err(e) => {
            eprintln!("pud: {}: {}", m.name, plain(&e));
            return 1;
        }
    };
    let (n, noun) = (found.branches, if found.branches == 1 { "branch" } else { "branches" });
    if n == 0 {
        println!("{}: no branch fetched", m.name);
    } else if found.news.is_empty() {
        println!("{}: {n} {noun} fetched as {space}/*, with no commit that is not in a branch here", m.name);
    } else {
        println!("{}: {n} {noun} fetched as {space}/*; with commits that are in no branch here:", m.name);
        for (b, new, last) in &found.news {
            println!("  {space}/{}  {new} commit{}, last: {}", plain(b), if *new == 1 { "" } else { "s" }, plain(last));
        }
        println!("take one in {} with git merge {space}/<branch>, or git switch -c <branch> {space}/<branch>", repo.dir.display());
    }
    for l in &found.left {
        eprintln!("pud: warning: {}: {}", m.name, plain(l));
    }
    // A branch that was asked for by name has to be here for a yes.
    i32::from(found.skipped > 0 && !args.targets.is_empty())
}

/// How often `pud run` looks again after losing a slot to another run, when it does not wait.
const RUN_TRIES: u32 = 5;
/// How long `--wait` waits, in seconds, without `--timeout`.
const RUN_WAIT: u64 = 600;
/// The same for `run-jailed`: an agent's command ends after 10 minutes, and has to run in them too.
const JAILED_WAIT: u64 = 300;
/// How often a waiting run looks again.
const RUN_POLL: Duration = Duration::from_secs(5);

/// `pud run`: one command on the machine with room, or on the one `--on` names. Exits with the
/// command's code; 125 when it never ran or `--get` failed.
fn run_cmd(cfg: &Config, mut args: Args) -> i32 {
    if args.targets.is_empty() {
        eprintln!("pud: run needs a command; try pud run -- cargo test");
        return 2;
    }
    if args.keep && args.clean {
        eprintln!("pud: --keep leaves the build files there and --clean deletes them; give one");
        return 2;
    }
    if args.keep && args.get.is_empty() {
        eprintln!("pud: --keep goes with --get; without --get the build files stay anyway");
        return 2;
    }
    if args.strict && (args.net || args.config.is_some()) {
        eprintln!("pud: run-jailed takes no --net or --config; the owner can use pud run --jail");
        return 2;
    }
    if args.setup && args.no_file {
        eprintln!("pud: --setup and --no-file exclude each other: the setup is in {}", repofile::NAME);
        return 2;
    }
    if args.jail && let Some(p) = args.get.iter().find(|p| p.split('/').any(|c| c.starts_with('.'))) {
        eprintln!("pud: a jailed --get does not write names starting with a dot, such as {p}");
        return 2;
    }
    if args.offline && (args.net || !args.jail) {
        eprintln!("pud: --offline goes with --jail, and not with --net");
        return 2;
    }
    if args.net && !args.jail {
        eprintln!("pud: --net goes with --jail; without --jail the command has the network anyway");
        return 2;
    }
    // An agent that is refused builds here without a slot, so for agents waiting is the default.
    let waits = args.wait || args.strict;
    if args.timeout.is_some() && !waits {
        eprintln!("pud: --timeout goes with --wait: how long to wait for room, not how long the command may run");
        return 2;
    }
    let limit = Duration::from_secs(if waits { args.timeout.unwrap_or(if args.strict { JAILED_WAIT } else { RUN_WAIT }) } else { 0 });
    let named = args.on.clone().filter(|n| n != "auto");
    let pool = match machines(cfg, &named) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if args.strict && args.dir.is_some() && !args.get.is_empty() {
        eprintln!("pud: run-jailed takes no --get with -C: it writes only where it is called");
        return 2;
    }
    let ids = match args.dir.as_deref() {
        Some(d) => run_in(d, args.strict),
        None => Ok(crate::snap::find(std::path::Path::new(".")).ok().map(|c| offload::Ids::of(&c))),
    };
    let ids = match ids {
        Ok(ids) => ids,
        Err(e) => {
            eprintln!("pud: {e}");
            return 125;
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("pud: no current directory: {e}");
            return 125;
        }
    };
    // Of the checkout that the run is held to; `offload::run` refuses another.
    let at = crate::snap::find(&cwd).ok().filter(|c| !args.no_file && ids == Some(offload::Ids::of(c)));
    let file = match at.as_ref().map_or(Ok(None), repofile::load) {
        Ok(f) => f.unwrap_or_default(),
        Err(e) => {
            eprintln!("pud: {e} (--no-file runs without it)");
            return 2;
        }
    };
    if args.setup && file.setup.is_none() {
        eprintln!("pud: --setup runs the setup of {} at the top of the checkout, and there is none", repofile::NAME);
        return 2;
    }
    let mut get = offload::Get { paths: args.get.clone(), keep: args.keep, default: false };
    if args.needs.is_empty() && !file.needs.is_empty() {
        eprintln!("pud: from {}: --needs {}", repofile::NAME, file.needs.join(","));
        args.needs = file.needs;
    }
    let below = repofile::below(&file.get, at.as_ref().map_or("", |c| c.prefix.as_str()));
    // Not with run-jailed -C, which takes no --get either.
    if get.paths.is_empty() && !below.is_empty() && !(args.strict && args.dir.is_some()) {
        // As in a run without --get, the build stays there: this is every run, and the setup would go with it.
        get = offload::Get { paths: below, keep: true, default: true };
    }
    let args = &args;
    let mut how = offload::How {
        get,
        setup: file.setup,
        setup_asked: args.setup,
        clean: args.clean,
        jail: args.jail,
        who: offload::who(&cwd),
        ids,
        ..Default::default()
    };
    let kind = heavy::kind(&args.targets).to_string();
    let entry = runs::Entry { at: session::now_ms() / 1000, repo: cost::repo_here(&cwd), kind, ..Default::default() };
    let start = Instant::now();
    let mut note = runs::Note::open(&runs::going_dir(), entry, &cwd, &std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default());
    let code = run_placed(args, &pool, &cwd, &mut how, limit, waits, &mut note);
    let entry = &mut note.entry;
    entry.code = code;
    if entry.machine.is_empty() {
        entry.waited = start.elapsed().as_secs();
    } else {
        entry.ran = start.elapsed().as_secs().saturating_sub(entry.waited);
    }
    if let Err(e) = runs::add(&runs::path(), entry) {
        eprintln!("pud: warning: this run is not in pud runs: {e}");
    }
    code
}

/// How a machine answered while a run waits.
#[derive(Clone, Default)]
struct Link {
    answered: bool,
    /// Since when it does not, though it did.
    since: Option<Instant>,
    /// Whether that was said.
    told: bool,
}

impl Link {
    /// After a look: whether the run waits for the machine to answer again. One look that fails must not cost it its place.
    fn away(&mut self, p: &Result<Probe, String>) -> bool {
        // One whose connection is full is up, and is waited for without this limit.
        let full = p.as_ref().is_err_and(|e| e.starts_with(ssh::FULL));
        if full {
            (self.since, self.told) = (None, false);
        }
        let ok = p.is_ok() || full;
        self.answered |= ok;
        !ok && self.answered && self.since.get_or_insert_with(Instant::now).elapsed() < slot::AWAY
    }
}

/// `run_cmd` once its arguments hold: looks for a machine until `limit`, and runs it there. Writes in
/// `note` who refused, and who took it and when.
fn run_placed(args: &Args, pool: &[Machine], cwd: &std::path::Path, how: &mut offload::How, limit: Duration, waits: bool, note: &mut runs::Note) -> i32 {
    let named = args.on.as_ref().filter(|n| *n != "auto");
    let copy = offload::copy_name(cwd, &offload::How { net: if args.net { jail::Net::All } else { jail::Net::None }, ..how.clone() });
    let (start, mut lost, mut said) = (Instant::now(), 0, false);
    let mut tickets: Vec<Option<Ticket>> = pool.iter().map(|_| None).collect();
    let mut links = vec![Link::default(); pool.len()];
    loop {
        let mut probes = probe::run_all(pool);
        for (p, mine) in probes.iter_mut().zip(&mut tickets) {
            let Ok(p) = p else { continue };
            // Not in the list: it lapsed while there was no connection, or the run there gave it up.
            if mine.as_ref().is_some_and(|t| !p.tickets.contains(&t.number) && !t.back()) {
                *mine = None;
            }
            p.ahead = p.tickets.iter().filter(|n| mine.as_ref().is_none_or(|t| **n < t.number)).count() as u32;
        }
        let left = limit.saturating_sub(start.elapsed());
        let away: Vec<bool> = probes.iter().zip(&mut links).map(|(p, l)| !limit.is_zero() && l.away(p)).collect();
        let (mut picked, refused) = place::pick_run(pool, &probes, &away, &args.needs, &args.prefer, copy.as_deref());
        // Agents can wait and the owner's sessions live here, so their runs come here only after the wait, unless no
        // other machine would take one later.
        let held = args.strict && !left.is_zero() && picked.is_some_and(|i| pool[i].is_local()) && refused.iter().any(|(_, r)| r.passes);
        if held {
            picked = None;
        }
        for (((m, p), l), mine) in pool.iter().zip(&probes).zip(&mut links).zip(&tickets) {
            match (p, l.since) {
                (Ok(_), Some(since)) => {
                    if std::mem::take(&mut l.told) {
                        eprintln!("pud: {} answers again after {}s", m.name, since.elapsed().as_secs());
                    }
                    l.since = None;
                }
                (Err(why), Some(_)) if picked.is_none() && !l.told && !left.is_zero() => {
                    let place = if mine.is_some() { "; its place in the queue is kept" } else { "" };
                    eprintln!("pud: {} stopped answering ({why}); trying again for up to {}s{place}", m.name, slot::AWAY.min(left).as_secs());
                    l.told = true;
                }
                _ => {}
            }
        }
        note.entry.refuse(refused.iter().map(|(n, r)| (n.as_str(), r.kind)));
        let Some(i) = picked else {
            if !left.is_zero() && refused.iter().any(|(_, r)| r.passes) {
                if !said {
                    let why: Vec<String> = refused.iter().map(|(n, r)| format!("{n}: {}", r.why)).collect();
                    let what = if held { "another machine, then it runs here" } else { "room" };
                    eprintln!("pud: waiting up to {}s for {what}; {}", limit.as_secs(), why.join("; "));
                    for (m, p) in pool.iter().zip(&probes) {
                        if let Some(l) = place::budget_alone(m, p, &args.needs) {
                            eprintln!("pud: {}: {l}", m.name);
                        }
                    }
                    said = true;
                }
                for (m, mine) in pool.iter().zip(&mut tickets) {
                    match refused.iter().find(|(n, _)| *n == m.name).map(|(_, r)| r.kind) {
                        Some("budget" | "load") => *mine = mine.take().or_else(|| Ticket::take(m)),
                        // A look that failed costs no place: without its connection the ticket lapses by itself.
                        Some("down" | "login" | "sandbox" | "connection") => {}
                        // It waits for something else, which must not hold up the others.
                        _ => *mine = None,
                    }
                }
                std::thread::sleep(RUN_POLL.min(left));
                continue;
            }
            let after = if said { format!(" after {}s", start.elapsed().as_secs()) } else { String::new() };
            match (named, refused.first()) {
                (Some(name), Some((_, r))) => eprintln!("pud: {name} cannot take it{after}: {}", r.why),
                _ => {
                    eprintln!("pud: no machine has room{after}");
                    for (name, r) in refused {
                        eprintln!("  {name}: {}", r.why);
                    }
                }
            }
            return 125;
        };
        let m = &pool[i];
        warn_disk(m, &probes[i]);
        // One place, on the machine it goes to, kept while the checkout is sent.
        for (j, mine) in tickets.iter_mut().enumerate() {
            *mine = mine.take().filter(|_| i == j);
        }
        if tickets[i].is_none() {
            tickets[i] = Ticket::take(m);
        }
        how.ticket = tickets[i].as_ref().map(|t| t.number);
        if let Ok(p) = &probes[i] {
            how.net = match (args.offline, args.net) {
                (true, _) => jail::Net::None,
                (_, true) => jail::Net::All,
                _ => jail::Net::Registries(m.run_hosts.clone()),
            };
            how.lock_secs = waits.then(|| limit.saturating_sub(start.elapsed()).as_secs());
            (how.slots, how.mem_mb) = (place::slots_max(m, p), place::run_cap_mb(m, p));
        }
        if m.is_local() {
            let why: Vec<String> = refused.iter().map(|(n, r)| format!("{n}: {}", r.why)).collect();
            let after = if args.strict && said && !why.is_empty() { format!(" after waiting {}s for room", start.elapsed().as_secs()) } else { String::new() };
            eprintln!("pud: running here{after}{}{}", if why.is_empty() { "" } else { "; " }, why.join("; "));
        }
        note.took(&m.name, start.elapsed().as_secs());
        let done = if m.is_local() && !args.jail {
            if args.clean {
                eprintln!("pud: --clean deletes nothing here: these are your own files");
            }
            if args.setup {
                eprintln!("pud: --setup runs nothing here: this is your own checkout; its setup is: {}", how.setup.as_ref().map_or("", |s| s.command.as_str()));
            }
            offload::run_here(m, &args.targets, how)
        } else {
            offload::run(m, cwd, &args.targets, how)
        };
        match done {
            Ok(Some(offload::Ran { code, peak_mb })) => {
                note.entry.peak_mb = peak_mb;
                // With these the script may have ended before it had its slot; dropping the ticket gives it up.
                if ![125, 255].contains(&code)
                    && let Some(t) = tickets[i].take()
                {
                    t.used();
                }
                return code;
            }
            Ok(None) => {
                eprintln!("pud: no slot is free on {} any more; looking again", m.name);
                note.took("", 0);
            }
            Err(e) if e.starts_with(ssh::FULL) && start.elapsed() < limit => {
                eprintln!("pud: {e}; looking again");
                note.took("", 0);
                continue;
            }
            Err(e) => {
                eprintln!("pud: {}: {e}", m.name);
                return 125;
            }
        }
        lost += 1;
        if lost >= RUN_TRIES && start.elapsed() >= limit {
            eprintln!("pud: other runs kept starting first; try again");
            return 125;
        }
    }
}


/// `pud runs`: `runs::summary` of the last days, or `runs::slowest`.
fn runs_cmd(args: &Args) -> i32 {
    let days = args.days.unwrap_or(runs::DAYS);
    match runs::load(&runs::path(), session::now_ms() / 1000, days) {
        Ok(all) if all.is_empty() => println!("no pud run here in the last {days} days"),
        Ok(all) if args.slowest => println!("last {days} days, slowest first\n{}", runs::slowest(&all).join("\n")),
        Ok(all) => {
            println!("last {days} days\n{}", runs::summary(&all).join("\n"));
            // Of six weeks, whatever the days.
            cost::summary(&all).iter().for_each(|l| println!("{}", plain(l)));
        }
        Err(e) => {
            eprintln!("pud: cannot read {}: {e}", runs::path().display());
            return 1;
        }
    }
    0
}

/// Rows under this are summed up in one line, unless `--all` or deleted.
const SWEEP_SMALL: u64 = 10 << 20;

fn sweep_cmd(cfg: &Config, args: &Args) -> i32 {
    if args.on.is_some() || args.machine.is_some() || args.json || args.force || args.keep || args.clean || args.jail || args.wait {
        eprintln!("pud: sweep takes only a directory, --days, --all and --delete, and works on this machine; run it there for another");
        return 2;
    }
    let days = args.days.or(cfg.sweep.days).unwrap_or(sweep::DAYS);
    let limits = sweep::Limits { days, landed: cfg.sweep.merged_days.unwrap_or(sweep::LANDED_DAYS) };
    let cargo_days = cfg.sweep.cargo_days.unwrap_or(cargo_units::DAYS).max(cargo_units::LEAST_DAYS);
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    if !sweep::sees_all_processes() {
        if args.delete {
            eprintln!("pud: sweep --delete cannot see here what is in use (a sandbox with its own process list); run it outside");
            return 1;
        }
        eprintln!("pud: warning: a sandbox hides other processes, so some of these may be in use");
    }
    let root = PathBuf::from(args.target.as_deref().unwrap_or("."));
    let looked = sweep_git(args.delete).and_then(|git| sweep::find(&git, &root, &cfg.sweep.names, limits, now()).map(|f| (git, f)));
    let (git, mut found) = match looked {
        Ok(l) => l,
        Err(e) => {
            eprintln!("pud: {e}");
            return 1;
        }
    };
    found.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    // Names from the repos: one must not forge a line of the list.
    let shown = |f: &sweep::Found| plain(&f.path.to_string_lossy());
    let (mut kept, goes): (Vec<_>, Vec<_>) = found.into_iter().partition(|f| f.keep.is_some());
    let mut code = 0;
    let (mut n, mut bytes, mut small, mut small_bytes) = (0, 0, 0, 0);
    for f in &goes {
        if args.delete && let Err(e) = sweep::delete(&git, f, limits, now()) {
            eprintln!("pud: {} not deleted: {}", shown(f), plain(&e));
            code = 1;
            continue;
        }
        n += 1;
        bytes += f.bytes;
        if f.bytes >= SWEEP_SMALL || args.all || args.delete {
            println!("{:>8}  {:>4}d  {}{}", size(f.bytes), f.days, shown(f), if f.landed { "  (merged)" } else { "" });
        } else {
            small += 1;
            small_bytes += f.bytes;
        }
    }
    if small > 0 {
        println!("{:>8}         in {small} smaller ones (--all lists them)", size(small_bytes));
    }
    let what = if n == 1 { "directory" } else { "directories" };
    match (n, args.delete) {
        (0, true) if code != 0 => println!("deleted no directory whole"),
        (0, _) => println!("nothing to delete whole: no build output unused for {days} days or in a merged worktree"),
        (_, true) => println!("deleted {n} {what}, {}", size(bytes)),
        (_, false) => println!("{n} {what}, {}, unused for {days} days or in a merged worktree; --delete deletes them", size(bytes)),
    }
    let mut old = cargo_units::find(&kept, cargo_days, now());
    old.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    let mut old_bytes = 0;
    for s in &old {
        let mut s = s.clone();
        if args.delete {
            let done;
            (s, done) = cargo_units::delete(&s, cargo_days, now());
            if let Err(e) = done {
                eprintln!("pud: old cargo files in {} not all deleted: {}", plain(&s.profile.to_string_lossy()), plain(&e));
                code = 1;
            }
        }
        old_bytes += s.bytes;
        if args.delete && let Some(f) = kept.iter_mut().find(|f| s.profile.starts_with(&f.path)) {
            f.bytes = f.bytes.saturating_sub(s.bytes);
        }
        if s.bytes >= SWEEP_SMALL || args.all {
            println!("{:>8}         {}  ({} of {} cargo units)", size(s.bytes), plain(&s.profile.to_string_lossy()), s.units, s.all);
        }
    }
    if !old.is_empty() {
        let end = if args.delete { "deleted" } else { "--delete deletes them" };
        println!("old files in cargo targets that stay: {}, unused in the last {cargo_days} days of building; {end}", size(old_bytes));
    }
    let mut why: std::collections::BTreeMap<&str, (u32, u64)> = Default::default();
    for f in &kept {
        let keep = f.keep.as_ref().expect("kept");
        let sum = why.entry(keep.word()).or_default();
        *sum = (sum.0 + 1, sum.1 + f.bytes);
        if args.all {
            println!("kept {:>8}  {:>4}d  {}  {}", size(f.bytes), f.days, shown(f), plain(&keep.detail()));
        }
    }
    if !why.is_empty() {
        let parts: Vec<String> = why.iter().map(|(w, (n, b))| format!("{n} {w} ({})", size(*b))).collect();
        println!("kept: {}", parts.join(", "));
    }
    code
}

/// In pud's cache, which agents' sandboxes cannot write. Only a listing, as in such a sandbox, may use the
/// temp directory instead.
fn sweep_git(delete: bool) -> Result<sweep::Git, String> {
    let cache = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()).map_or_else(|| config::home().join(".cache"), PathBuf::from).join("pud");
    let _ = std::fs::create_dir_all(&cache);
    match sweep::Git::new(&cache) {
        Err(_) if !delete => sweep::Git::new(&std::env::temp_dir()),
        r => r,
    }
}

/// `s` with `?` for what could move the cursor or turn the text around.
pub(crate) fn plain(s: &str) -> String {
    s.chars().map(|c| if report::unsafe_char(c) { '?' } else { c }).collect()
}

fn size(bytes: u64) -> String {
    match bytes >> 20 {
        mb if mb >= 1024 => format!("{:.1} GB", mb as f64 / 1024.0),
        mb => format!("{mb} MB"),
    }
}

/// `pud clean --all`. Exits 1 when a machine could not be cleaned.
fn clean_all(pool: &[Machine], dry: bool) -> i32 {
    let mut code = 0;
    for m in pool {
        let c = match offload::clean_all(m, dry) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("pud: {}: {e}", m.name);
                code = 1;
                continue;
            }
        };
        let total = size((c.gone.iter().map(|g| g.1).sum::<u64>() + c.rest) << 10);
        let rest = if c.rest > 0 { " with deletions cut short before" } else { "" };
        let held = if c.busy > 0 { format!("; {} in use or used in the last 10 minutes, left", c.busy) } else { String::new() };
        let (what, n) = (if dry { "would delete" } else { "deleted" }, c.gone.len());
        println!("{}: {what} {n} {}, {total}{rest}{held}", m.name, if n == 1 { "copy" } else { "copies" });
        c.gone.iter().for_each(|(from, kb)| println!("{:>10}  {}", size(kb << 10), plain(from)));
        if c.left > 0 {
            eprintln!("pud: {}: cannot delete {} more in ~/.cache/pud/run there", m.name, c.left);
            code = 1;
        }
    }
    code
}

/// `pud clean`: deletes the copies `pud run` made of this checkout, on the machine `--on` names or on
/// every one. Exits 1 when a machine could not be cleaned.
fn clean_cmd(cfg: &Config, args: &Args) -> i32 {
    let named = args.on.clone().filter(|n| n != "auto");
    let pool = match machines(cfg, &named) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if args.all {
        return clean_all(&pool, args.dry_run);
    }
    if args.gone {
        // Before the current directory is read: that may be a worktree that is gone.
        let mut code = 0;
        for m in &pool {
            match offload::clean_gone(m) {
                Ok((gone, busy)) => {
                    let held = if busy > 0 { format!("; {busy} in use or used in the last 10 minutes, left") } else { String::new() };
                    println!("{}: deleted {} {} of checkouts that are gone here{held}", m.name, gone.len(), if gone.len() == 1 { "copy" } else { "copies" });
                    gone.iter().for_each(|p| println!("  {}", plain(p)));
                }
                Err(e) => {
                    eprintln!("pud: {}: {e}", m.name);
                    code = 1;
                }
            }
        }
        return code;
    }
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("pud: no current directory: {e}");
            return 1;
        }
    };
    let cwd = args.dir.as_ref().map_or(cwd.clone(), |d| cwd.join(d));
    if !cwd.is_dir() {
        eprintln!("pud: -C {}: no such directory; pud clean --gone deletes the copies of checkouts that are gone", cwd.display());
        return 1;
    }
    let mut code = 0;
    for m in &pool {
        match offload::clean(m, &cwd) {
            // Only jailed runs make a copy here, so none is no news.
            Ok(0) if m.is_local() && named.is_none() => {}
            Ok(0) => println!("{}: no copy of this checkout", m.name),
            Ok(n) => println!("{}: deleted {n} {} of this checkout", m.name, if n == 1 { "copy" } else { "copies" }),
            Err(e) => {
                eprintln!("pud: {}: {e}", m.name);
                code = 1;
            }
        }
    }
    code
}

/// `pud room --agent`: may this session start one more subagent? With `--hook` for Claude Code's `PreToolUse`: the
/// session is in the JSON on stdin, and a no is the JSON that denies the call, with exit 0. So no failure of pud, or of
/// one too old to know this, stops a session from working: exit 2, which every error here is, would.
fn room_agent(cfg: &Config, args: &Args) -> i32 {
    if args.on.is_some() || !args.needs.is_empty() {
        eprintln!("pud: room --agent is about the session that asks, here; it takes no --on or --needs");
        return 2;
    }
    let unknown = |why: &str| {
        eprintln!("pud: room --agent: {why}");
        if args.hook { 0 } else { 2 }
    };
    let sent = args.hook.then(|| {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut text);
        session::Json::parse(&text).ok()
    }).flatten();
    let id = if args.hook {
        match &sent {
            Some(session::Json::Obj(f)) => f.iter().find_map(|(k, v)| match v {
                session::Json::Str(v) if k == "session_id" => Some(v.clone()),
                _ => None,
            }),
            _ => None,
        }
    } else {
        std::env::var("CLAUDE_CODE_SESSION_ID").ok()
    };
    let Some(id) = id.filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) else {
        return unknown("which session asks is not known; run it inside a Claude session");
    };
    let Some(m) = cfg.machines.iter().find(|m| m.is_local()) else {
        return unknown("this machine is not in the config");
    };
    let p = match probe::run_agents(m) {
        Ok(p) => Probe { usage: usage::here(sent.as_ref()), ..p },
        Err(e) => return unknown(&e),
    };
    let sets = limits::load(cfg);
    let ask = |coming| limits::one_more_agent(m, &p, &id, &sets, coming);
    let has = limits::running(&p, &id);
    match if args.hook { limits::claim(&id, session::now_ms(), has, ask) } else { ask(has) } {
        Ok(_) if args.hook => 0,
        Ok(why) => {
            println!("room for one more subagent: {why}");
            0
        }
        Err(why) if args.hook => {
            println!("{}", hook::deny(&format!("pud: no room for one more subagent: {why}")));
            0
        }
        Err(why) => {
            println!("no room for one more subagent: {why}");
            1
        }
    }
}

/// `pud limit`: what was set, or one more: `<session or machine> <what> <n>|default`.
fn limit_cmd(cfg: &Config, args: &Args, sets: &[limits::Set]) -> i32 {
    let say = |code, e: String| {
        eprintln!("pud: {e}");
        code
    };
    let [target, what, n] = &args.targets[..] else {
        if !args.targets.is_empty() {
            return say(2, "limit takes a session or machine, agents, working or quick, and a number or default; try pud limit <session> agents 3".into());
        }
        let now = session::now_ms();
        for m in &cfg.machines {
            let of = |n: Option<u32>| n.map_or("-".to_string(), |n| n.to_string());
            println!("{}: working {}, agents {} per session, quick jobs {}", m.name, of(m.working), of(m.agents), of(m.quick));
        }
        for s in sets {
            let who = if s.session.is_empty() { s.machine.clone() } else { format!("session {} on {}", s.session.chars().take(8).collect::<String>(), s.machine) };
            println!("{}", plain(&format!("  {who}: {} {}, set {} ago by {}", s.what, s.n.unwrap_or(0), session::age(now.saturating_sub(s.at)), s.by)));
        }
        return 0;
    };
    if !limits::WHAT.contains(&what.as_str()) {
        return say(2, format!("limit knows agents, working and quick, not {what}"));
    }
    let n = match n.as_str() {
        "default" => None,
        n => match n.parse::<u32>().ok().filter(|n| *n <= 1000) {
            Some(n) => Some(n),
            None => return say(2, format!("{n} is no limit; give a number or default")),
        },
    };
    let mine = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let (machine, id) = match cfg.machines.iter().find(|m| m.name == *target) {
        Some(m) => (m.name.clone(), String::new()),
        None => {
            let all = collect(&cfg.machines, false);
            match resolve(cfg, &all, target) {
                Ok((_, s)) if s.session_id.is_empty() => return say(1, format!("{target} has no session id yet; try again in a moment")),
                Ok((_, s)) if s.session_id == mine => return say(1, "a session does not set its own limit; ask the owner, or the session that oversees this one".into()),
                Ok((m, s)) => (m.clone(), s.session_id.clone()),
                Err(e) => return say(1, e),
            }
        }
    };
    if !id.is_empty() && what != "agents" {
        return say(2, format!("{what} is a limit of a machine; a session has agents"));
    }
    let m = cfg.machines.iter().find(|m| m.name == machine).expect("a machine of the config");
    let by = preamble::from().unwrap_or_else(|| format!("a terminal on {}", config::hostname()));
    let set = limits::Set { machine, session: id, what: what.clone(), n, at: session::now_ms(), by };
    match limits::add(m, &set) {
        Ok(()) => {
            println!("{target}: {what} {}", n.map_or("back to the default".into(), |n| n.to_string()));
            0
        }
        Err(e) => say(1, e),
    }
}

/// What work in the repo around `dir` took before, for `place::one_more`.
fn known(machines: &[Machine], probes: &mut [Result<Probe, String>], dir: &std::path::Path) {
    let found = machines.iter().zip(probes).filter_map(|(m, p)| Some((m.name.as_str(), p.as_mut().ok()?)));
    cost::fill(found, &cost::repo_here(dir), session::now_ms());
}

fn pick(cfg: &Config, needs: &[String], prefer: &[String]) -> i32 {
    let mut probes = probe::run_all(&cfg.machines);
    known(&cfg.machines, &mut probes, &std::env::current_dir().unwrap_or_default());
    usage::fill(&mut probes);
    match place::pick(&cfg.machines, &probes, needs, prefer) {
        Ok(i) => {
            warn_disk(&cfg.machines[i], &probes[i]);
            println!("{}", cfg.machines[i].name);
            0
        }
        Err(refused) => {
            eprintln!("pud: no machine has room");
            for (name, why) in refused {
                eprintln!("  {name}: {why}");
            }
            1
        }
    }
}

/// Low disk on stderr, so `pick`'s answer stays one name on stdout.
fn warn_disk(m: &Machine, p: &Result<Probe, String>) {
    if let Some(w) = p.as_ref().ok().and_then(|p| place::disk_warning(m, p)) {
        eprintln!("pud: warning: {w} on {}", m.name);
    }
}

fn room(cfg: &Config, args: &Args) -> i32 {
    if args.room == Some("agent") {
        return room_agent(cfg, args);
    }
    let heavy = args.heavy || args.build || args.room == Some("quick");
    if args.on.as_deref() == Some("auto") {
        eprintln!("pud: room looks at one machine; pud pick looks at all");
        return 2;
    }
    let named = match args.on.clone().map(|n| machines(cfg, &Some(n))).transpose() {
        Ok(m) => m.and_then(|m| m.into_iter().next()),
        Err(code) => return code,
    };
    let other = named.as_ref().is_some_and(|m| !m.is_local());
    let here = named.or_else(|| cfg.machines.iter().find(|m| m.is_local()).cloned()).unwrap_or_else(|| Machine {
        name: config::hostname(),
        ssh: None,
        budget: None,
        heavy: None,
        tags: vec![],
        claude_dirs: None,
        manual_login: false,
        min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None,
    });
    // Workers here may be subagents or claudejail runs, so claude on PATH does not matter.
    // A build would wait behind the runs that wait already.
    let mut p = [probe::run(&here).map(|p| Probe { claude: p.claude || !other, ahead: p.tickets.len() as u32, ..p })];
    known(std::slice::from_ref(&here), &mut p, &std::env::current_dir().unwrap_or_default());
    // Only a session uses any of it, a build does not.
    if !args.build && args.room != Some("quick") {
        usage::fill(&mut p);
    }
    let [p] = p;
    if let Some(n) = p.as_ref().ok().and_then(|p| args.needs.iter().find(|n| !n.starts_with("mem:") && !place::meets(&here, p, n))) {
        println!("no room on {}: lacks {n}", here.name);
        return 1;
    }
    if args.room == Some("quick")
        && let (Ok(p), Some(n)) = (&p, here.quick)
        && limits::quick(p) >= n
    {
        println!("no room on {}: {} builds run outside pud's slots, limit {n}; pud run-jailed picks another machine or waits", here.name, limits::quick(p));
        return 1;
    }
    let fits = p.as_ref().map_or(Ok(String::new()), |p| place::one_more(&here, p, heavy, &args.needs));
    let (st, why) = if args.room == Some("quick") {
        // It takes no session and no slot, so only how strained the machine is counts.
        p.as_ref().map_or_else(|e| (State::Down, e.clone()), |p| (place::strain(p), p.pressure()))
    } else if args.build {
        // As pud run decides, so sessions, claude and tmux do not count.
        match place::run_refusal(&here, &p, &args.needs) {
            Some(r) => {
                println!("no room on {}: {}", here.name, r.why);
                return 1;
            }
            None => (State::Ok, p.as_ref().map(Probe::pressure).unwrap_or_default()),
        }
    } else if heavy {
        (place::heavy_state(&here, &p), place::heavy_reason(&here, &p))
    } else {
        (place::state(&here, &p), place::reason(&here, &p))
    };
    warn_disk(&here, &p);
    if heavy && !other && sweep::sandboxed() {
        eprintln!("pud: warning: this sandbox hides the builds that run outside it, so a yes may be wrong; run pud room outside it");
    }
    match (st, fits) {
        (State::Ok, Ok(memory)) => {
            let usage = p.iter().find_map(|p| p.usage).map_or(String::new(), |u| format!("; {}", u.text()));
            println!("room on {}: {why}; {memory}{usage}", here.name);
            0
        }
        (State::Ok, Err(memory)) => {
            let fix = if args.build || args.room == Some("quick") { "pud run-jailed picks another machine or waits" } else if heavy { "try pud pick --heavy" } else { "try pud pick, or stop a session" };
            println!("no room on {}: full: {memory}; {fix}", here.name);
            1
        }
        _ => {
            println!("no room on {}: {}: {why}", here.name, st.word());
            1
        }
    }
}

fn json_row(m: &Machine, p: &Result<Probe, String>) -> String {
    let mut out = format!(
        "{{\"machine\":{},\"state\":\"{}\",\"why\":{}",
        jstr(&m.name),
        place::state(m, p).word(),
        jstr(&place::reason(m, p))
    );
    if let Ok(p) = p {
        let attn = attentions(&p.list, &session::load_seen(&session::seen_path()));
        let n = |a| attn.iter().filter(|&&x| x == a).count();
        out += &format!(",\"waiting\":{},\"done\":{}", n(Attention::Waiting), n(Attention::Done));
        out += &format!(
            ",\"os\":{},\"arch\":{},\"cores\":{},\"load\":{},\"mem_total_kb\":{},\"mem_avail_kb\":{},\"mem_used_pct\":{},\"sessions\":{},\"pud_sessions\":{},\"budget\":{},\"claude\":{}",
            jstr(&p.os),
            jstr(&p.arch),
            p.cores,
            p.load,
            p.mem_total_kb,
            p.mem_avail_kb,
            p.mem_used_pct(),
            p.sessions,
            p.pud_sessions,
            place::budget(m, p),
            p.claude
        );
        out += &format!(
            ",\"stall\":{{\"memory\":{},\"cpu\":{},\"io\":{}}},\"tmp_kb\":{},\"disk_free_kb\":{},\"low_disk\":{}",
            p.stall.memory,
            p.stall.cpu,
            p.stall.io,
            p.tmp_kb.map_or("null".into(), |kb| kb.to_string()),
            p.disk_free_kb.map_or("null".into(), |kb| kb.to_string()),
            place::disk_warning(m, p).is_some()
        );
        out += &format!(",\"trend\":{}", trend::note(&m.name, p, session::now_ms()).text().map_or("null".into(), |t| jstr(&t)));
        out += &format!(",\"usage\":{}", p.usage.map_or("null".into(), |u| u.json()));
        let jobs: Vec<String> = p
            .heavy
            .iter()
            .map(|c| format!("{{\"class\":\"{}\",\"name\":{},\"jobs\":{},\"rss_kb\":{}}}", c.class.word(), jstr(c.name), c.jobs, c.rss_kb))
            .collect();
        let by = |s: &str| if s.is_empty() { "null".into() } else { jstr(s) };
        let held = |jobs: &[heavy::Job]| {
            jobs.iter()
                .map(|j| format!("{{\"name\":{},\"pid\":{},\"rss_kb\":{},\"by\":{},\"age_s\":{}}}", jstr(j.name), j.pids[0], j.rss_kb, by(&j.by), j.age_s.map_or("null".into(), |s| s.to_string())))
                .collect::<Vec<_>>()
                .join(",")
        };
        out += &format!(
            ",\"heavy_jobs\":{},\"heavy_budget\":{},\"own_heavy_budget\":{},\"heavy\":[{}],\"heavy_holders\":[{}],\"open_browsers\":[{}]",
            heavy::jobs(&p.heavy, None),
            place::heavy_budget(m, p),
            p.own_heavy.map_or("null".into(), |h| place::heavy_budget(&Machine { heavy: h, ..m.clone() }, p).to_string()),
            jobs.join(","),
            held(&p.heavy_jobs),
            held(&p.open_browsers)
        );
        let slots: Vec<String> = p
            .cargo_slots
            .iter()
            .map(|c| {
                let pids: Vec<String> = c.pids.iter().map(u32::to_string).collect();
                format!("{{\"slot\":{},\"pids\":[{}],\"age_s\":{},\"command\":{},\"by\":{},\"stuck\":{}}}", jstr(&c.slot), pids.join(","), c.age_s, jstr(&c.command), by(&c.by), c.stuck)
            })
            .collect();
        out += &format!(",\"cargo_slots\":[{}]", slots.join(","));
    }
    out + "}"
}

fn jstr(s: &str) -> String {
    session::json_str(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_that_is_full_ends_the_time_a_machine_was_away() {
        let mut l = Link { answered: true, since: Instant::now().checked_sub(slot::AWAY), told: true };
        assert!(!l.away(&Err("unreachable".into())), "away for too long");
        assert!(!l.away(&Err(format!("{}: x", ssh::FULL))) && l.since.is_none() && !l.told);
        assert!(l.away(&Err("unreachable".into())), "its time starts anew");
    }
}
