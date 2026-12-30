# pud

pud starts coding agent sessions on whichever of your machines has room, and keeps any one machine
from taking on more than it can hold. It uses plain SSH, tmux and git: no server or service to
set up, no cloud. It is one Rust program that uses no crates.

## Build and install

You need Rust 1.89 or newer (only tried with 1.99). Then:

```sh
git clone https://github.com/mmmeon/pud && cd pud
cargo build --release      # the binary is target/release/pud
cargo install --path .     # or install it, by default to ~/.cargo/bin
```

On the machines pud works with, you need what you use there: git, tmux and Claude Code for
sessions, and an SSH login from the machine you run pud on. pud itself does not have to be
installed on them to be in the pool, only for a session there to run pud commands itself.

## The machines

pud reads `~/.config/pud/machines.toml` (or `$XDG_CONFIG_HOME/pud/machines.toml`). Without the
file, the pool is this machine alone. To start from, with your own names:

```toml
# A machine with no ssh is this one.
[[machine]]
name = "laptop"
budget = 1            # how many pud sessions it takes
heavy = 1             # how many builds or headless browsers at once
tags = ["local"]      # --needs local picks this machine

[[machine]]
name = "desktop"
ssh = "desktop"       # a Host from ssh_config, or user@host
login = "manual"      # for a key that needs a touch: only pud login connects, the rest share that
run_mem_gb = 12       # most memory one pud run may use there
budget = 1

[[machine]]
name = "server"
ssh = "server"
# path = ["~/.local/bin"]    # if tools there are not on the PATH that ssh gets
```

[examples/machines.toml](examples/machines.toml) has more settings, such as push notifications
and `allow`, which lets a phone's SSH key ask for a few things and nothing else.

## First commands

```sh
pud status                       # every machine: state, sessions, load, memory, disk
pud login desktop                # open the SSH connection to a "manual" machine
pud pick                         # which machine a new session should go to
pud start ~/r/myproject "fix the failing test"   # claude in tmux on that machine
pud ls                           # every live agent session, those that need you first
pud read <session>               # its last lines
pud attach <session>             # its tmux pane
pud send <session> "go on"       # type into it
pud stop <session>               # end a session that pud started
pud --help                       # everything else
```

`<session>` is a name from `pud ls`. `pud start` without a text starts a session with no prompt.
On another machine it expects the repository at the same path under the home directory, and
clones it from `origin` if it is not there; `--send` sends its commits from here instead.

## Builds on the machine with room

```sh
pud run -- cargo test
pud run-jailed --offline -- cargo build --release
```

`pud run` sends the checkout you are in, uncommitted files too, to the machine that suits best,
runs the command there and returns its exit code. `--get <path>` copies a result back.
`run-jailed` runs it in a sandbox and waits for room. Of your home directory the sandbox sees only toolchains: rustup, mise,
uv, pnpm, and the folders on your `PATH` that are named `bin`, `sbin` or `shims`. A build can read all in those, so
keep no secrets there. `run-jailed` reads only `~/.config/pud/machines.toml`, whatever `XDG_CONFIG_HOME` says.
`--offline` gives it no network; without it, it reaches package registries only.

## How agents use it

An agent calls pud from its shell, and reads the exit code and a short line of output.

```sh
pud room                          # is there room for one more session here? exit 0 yes, 1 no
pud room --heavy                  # and for one that builds or runs a browser?
pud report working "the parser"   # from a session, shown in pud ls
pud card '{"type":"choices","title":"Which one?","answers":["A","B"]}'   # from a session, a question
pud card --hook                   # from Claude Code: its question dialog as a card too, docs/dialog-hook.md
pud answer <session> <card> <answer>   # from outside, with the ids in pud ls --json
pud watch --stdout                # one line when a session waits or is done, until stopped
pud events --consumer lead --wait 60   # the same from a log, kept until --ack
```

- For Claude Code, a session in its sandbox cannot reach SSH keys. To let it build elsewhere,
  add `"pud run-jailed *"` to `sandbox.excludedCommands` in its settings. Do not exclude `pud run`:
  that would run any command outside the sandbox.
- `pud send`, `interrupt` and `stop` are for you, or for a session you told to steer the others.
- [docs/preamble.md](docs/preamble.md) is a text to put before a new session's prompt
  (`pud start --preamble`).
- [docs/agent-limit-hook.md](docs/agent-limit-hook.md): a hook that holds a limit on subagents,
  and the status line that tells pud how much of the Claude usage limit is gone.
- [docs/list-order.md](docs/list-order.md): why a session stands where it does in the list, and what moves it.
- [docs/events-record.md](docs/events-record.md): a watcher that keeps the event log going and says
  when a session needs you. `pud digest` is one page of what happened.

## Linux only

pud is made for Linux.

- `pud run` and `run-jailed` take Linux machines only.
- The jail needs [bubblewrap](https://github.com/containers/bubblewrap) on the machine that runs
  the command. Reaching package registries from it also needs Node and
  [sandbox-runtime](https://github.com/anthropic-experimental/sandbox-runtime) (`srt`);
  `--offline` does not.
- The memory cap on a run needs a systemd user session; without one, the run warns and goes
  uncapped.
- A Mac can be in the pool to watch its sessions. `pud start` on one is untested.

## Licence

pud is under the [MIT licence](LICENSE), except for what comes from
[Heeler](https://github.com/ZingerLittleBee/heeler), which is under the Apache License 2.0:
`src/agent.rs` is a changed Rust port of part of it, and the test cases in `third_party/heeler/`
are derived from its own. See [third_party/heeler](third_party/heeler/README.md) and its
[licence](third_party/heeler/LICENSE).
