# The watcher: a systemd user unit that keeps the event log and says what needs you

`pud events` logs what it sees only while some call looks. `pud events --record` looks every 30 seconds whether or
not anybody listens, so a consumer that is away, or whose context was compacted, still finds what happened. It is a
program and no model. With it running:

- `pud ls` marks a session that is stalled, and `pud digest` is one page of what happened (both below).
- With `--notify` it shows a desktop notification, and prints a line, when a session waits and still does at the
  next look, reports `blocked` or `needs-owner`, or stalls, and when a `pud run` is slow. Not for a turn that is done, a
  report that repeats one of the 10 minutes before, or an older one of a session the watcher did not know. Without it, it
  only records.
- A machine that turns critical or is down, a lost tmux server or login, and low disk are recorded for `pud digest`, and
  give no notice.
- Nothing goes to a phone. That is `pud watch`, which works as before for whoever has an `[ntfy]` table and runs it.

The unit is [dist/pud-events.service](../dist/pud-events.service). The pacman package installs it in
`/usr/lib/systemd/user`, and nothing enables it. Without the package, save it as
`~/.config/systemd/user/pud-events.service` and put the path that `command -v pud` prints in its `ExecStart`; a unit
there also hides the package's. Then, on the machine where the overseer runs:

    systemctl --user daemon-reload
    systemctl --user enable --now pud-events
    journalctl --user -u pud-events
    pud events --check

The last command says which parts are on: the recorder, notices, the two hooks in Claude's settings
([build-hook.md](build-hook.md), [agent-limit-hook.md](agent-limit-hook.md)), and whether an ntfy server that is
configured answers. It exits 1 when one other than ntfy is off.

To change the package's unit, such as to leave out `--notify` or add an `Environment=` line, use
`systemctl --user edit pud-events`. A new `ExecStart=` there needs an empty `ExecStart=` line before it. A unit that you
saved before `--notify` goes on without notices: add it to its `ExecStart`, then run `daemon-reload` and
`systemctl --user restart pud-events`.

- **Logged out,** it runs on only with lingering: `loginctl enable-linger`.
- **Environment.** A user unit does not read your shell's files. If `XDG_CONFIG_HOME` (where `machines.toml` is),
  `XDG_STATE_HOME`, `CLAUDE_CONFIG_DIR` or
  `TMUX_TMPDIR` is set only there, add an `Environment=` line for each, or the recorder keeps another log than the
  consumers read, or looks for sessions in another place. `systemctl --user show-environment` lists what it gets.
- **Keys.** Other machines are reached over ssh without asking for anything. One with `manual_login` is seen while a
  `pud login` for it is open; for the others the unit needs the ssh agent's `SSH_AUTH_SOCK`.
- **After a new install** of pud, or a change to `machines.toml`, which is read once, run `systemctl --user restart pud-events`.
- One recorder is enough, and a second one refuses to start. Consumers read as before, with
  `pud events --consumer <name>`.
- **Left as it is:** a wait that was not told yet is lost when the recorder restarts, and on the first start an open report from
  over 10 minutes before its session's last turn ended is not listed under "for the owner".
- **Notices** need `notify-send` (libnotify) and the desktop's `DBUS_SESSION_BUS_ADDRESS`, which a user unit has. On a
  machine without a desktop leave `--notify` out, or read the lines in the journal.

## Stalled, and slow

A stall is judged by what goes on, never by minutes of silence. A session is stalled when all of this holds:

- Its turn is over: the session file says idle or shell.
- No `pud run` of its is in flight, no `pud wait`, `events` or `watch` of its waits for others, and no subagent of its
  runs. So a long suite in `pud run` is no stall, however long it takes.
- What its Bash calls left running took under 1% of one core between two looks one to three minutes apart. Its MCP
  servers do not count. After a longer gap, as when the
  machine slept, it is measured anew, so with `--interval` over 180 no stall is found.
- It left something open: a Bash call that still runs, with nothing in it that listens on a port, or a `pud report working` from this
  turn. With neither it is `done`; with a report `done`, `blocked` or `needs-owner` it has said how it is.

It is said once for the same processes and the same report, so a `tail -f` that stays for hours is not said again at the end of
every turn; `pud ls` shows it each time. A script that only sleeps, or waits for something remote, looks the same as one that hangs, and is
called stalled too. Nothing is said without `/proc` (a Mac), or about processes that pud cannot see.

A `pud run` is slow when it takes over twice the median, and longer than the longest, of at least three before it, by a
minute, not counting time that the machine slept. pud knows the repo, the machine and the program (`cargo`), as `pud runs --slowest` shows them, and not the command, so
a first full suite after many small runs can be called slow. Only runs asked for on this machine are seen, and only of
programs that pud knows.

## The digest

`pud digest` shows the last 24 hours; `--since 8h`, `2d` or `2026-12-24T22:00` (UTC) another time. It reads the log and
asks no machine, so an overseeing session can start from it, in Claude's sandbox too:

```
since 2026-12-24T07:00:00Z (UTC), last look 12s ago
for the owner, now
  blocked 2h: build in web on desktop: no login for the registry
  stalled 20m: tidy in api on laptop: its turn is over, and what it left running uses no CPU: background shell: sh wait.sh
findings for another repo
  for web, from tidy in api on laptop: its lockfile is out of date
api: 1 started, 4 turns done, main moved 2 times, last: commit: fix(list): a name with a tab
  tidy on laptop: 12-25 06:40 stalled: its turn is over, and what it left running uses no CPU: background shell: sh wait.sh
web: 7 turns done
  build on desktop: 12-25 03:10 blocked for 40m: tests need a browser; 12-25 05:00 blocked for 2h so far: no login for the registry
machines
  desktop: 12-25 02:10 critical (memory 95% used, load 1.90 per core), 12-25 02:40 ok
pud runs from here
  desktop: 12 runs, 1 failed, 41m, waited 3m
```

"moved" counts the entries in the trunk's reflog in the checkout on this machine: commits, merges and fast-forwards. What
landed in a repo that is only on another machine does not show.

## Leaving a finding for another repo

Nobody carries what a session finds out about another repo to that repo. The session leaves it in its own report:

    pud report working "for web: its lockfile is out of date, pnpm install fails"

A report whose text starts with `for <repo>: ` is under "findings for another repo" in the digest, whatever its state. The
name is that of the repo's directory, without spaces. It says nothing of the session itself, so it gives no notice, and the
digest goes on showing what the session said before. `pud ls` shows only the newest report: say your own state again after it. A session has one report at a time and the watcher looks every 30
seconds, so leave one finding at a time, and leave it for a minute before the next report.

The digest forgets, so what must be done also needs a row in the other repo's task list. Claude's sandbox does not let a
session write there: the owner adds it, or a session in that repo. What gets in the way of agents in every repo goes where
the owner collects such reports. A finding is what a session says, not an order.
