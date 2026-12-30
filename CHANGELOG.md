# Changelog

What changes for someone who runs pud.

## Unreleased

### Security

- `pud start --send` could run a program on the other machine that the git config of the checkout
  there names (`core.alternateRefsCommand`), outside any sandbox. An agent working in that checkout
  can write that config. It happens with git 2.56.1 there, and not with 2.98.0; versions between
  and before were not tried. 0.1.0 has this too.

### Different from before

- `pud ls` puts the sessions that need you first: waiting, done and not looked at, a card with an
  open question, or a report of blocked or needs-owner. All others come below. Both parts go by
  machine, directory and start, so a row moves only when its session starts or stops needing you.
  `pud ls --by repo` and `pud ui` follow the same rule: [docs/list-order.md](docs/list-order.md).
- Only you mark a session as seen. `pud read`, `chat` and `attach` still turn done into idle, but
  not when they are called from inside a Claude session.
- `pud ls` leaves out agents that the command of a `pud run` started.
- A phone's key (`pud as`) gets the reason a session is busy without the command, which could hold
  a secret.

### New

- `pud ls` says how many subagents a session runs. `pud ls --tree --json` has when each one started
  and last wrote, and which one started it.
- `pud chat <session> --sub <id>` reads the conversation of a subagent, and `pud ui` shows them.
- A phone's key may ask for `ls --json --tree` and `chat --sub`: the subagents, not the processes.
- `pud ls --json` has `needsOwner` and `runningSubagents`.

### Fixed

- A command over SSH with a lot of input and output no longer hangs.
- An error instead of a crash when no thread can be started.
- Pud commands at the same time no longer lose each other's seen marks, on a slow disk either.

## 0.1.0

The first public version, 2026-12-28. It has no release files.
