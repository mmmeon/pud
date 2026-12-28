# A hook that sends builds and tests to pud

CLAUDE.md tells sessions to run heavy builds with `pud run-jailed`, and sometimes one does not. `pud hook` is a
`PreToolUse` hook for Claude Code: it runs before each Bash call, and refuses a heavy build or test with the
`pud run-jailed` command to use instead. With `pud room --agent --hook` ([agent-limit-hook.md](agent-limit-hook.md)) for
subagents, both follow what the machine has room for. They are two questions: a build costs memory, a subagent mostly
usage.

The owner puts this into `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`), merged with the hooks that
are there. The second entry is the one of agent-limit-hook.md; leave it out if it is there already.

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [{ "type": "command", "command": "pud hook 2>/dev/null || true", "timeout": 20 }]
      },
      {
        "matcher": "Agent|Task",
        "hooks": [{ "type": "command", "command": "pud room --agent --hook 2>/dev/null || true", "timeout": 20 }]
      }
    ]
  }
}
```

It needs a pud that has `pud hook` on the hook's PATH. An older one lets everything go, as below. To try it, without
installing anything, in a checkout:

```sh
echo '{"tool_name":"Bash","tool_input":{"command":"cargo test"}}' | pud hook
```

## What it does

| Call | Answer |
|---|---|
| `cargo build`, `test`, `clippy`, `nextest run`; `npm`, `pnpm`, `yarn` or `bun` `test`, `build` and `test:…`, `build:…` scripts; `vitest`; `pytest`; `go test` | refused, with the `pud run-jailed` command |
| `cargo check`; one test by name (`cargo test <name>`, `-k`, `-t`, `go test -run`), or one test file for the others; lists of tests; what edits the checkout (`clippy --fix`, `-u`, `--update`) | goes, unless the machine is critical: then refused, with the `pud run-jailed` command, or to wait for what edits the checkout |
| Gradle; a browser (`agentjail browser`, `agent-browser open`, `playwright test`, chromium, firefox, chrome) | goes, unless the machine is critical or its heavy budget is spent. pud has no command for them yet, so the refusal names `pud room --build` or `--heavy`, to ask again |
| anything under `pud`, watchers and dev servers, everything else | goes |

- It sees them after `cd x &&`, `;` or a pipe, with variables in front, under `timeout`, `nice`, `env` and the like, in
  `sh -c`, `$(…)`, loops and groups. Quoted text, comments and here-documents are text.
- It gives a command to paste only when that surely does the same: builds and nothing else, at most behind `cd` to a plain
  directory (as `-C`) and before `tail`, `grep` and the like, with no variable, file or path outside the checkout. A
  lockfile there puts the install in front, since `node_modules` is not sent. Not when the `setup` in the repo's `pud.toml`,
  which `run-jailed` runs by itself, names npm, pnpm, yarn or bun. For anything else it says to run the build
  alone with `pud run-jailed` and the rest separately. What a build leaves stays in pud's copy unless `--get`.
- `run-jailed` takes only a directory of the repo that the session is in, so for another repo it says where to go.
- A build outside any git checkout goes as Gradle does, since pud sends a checkout.
- What a build starts itself is no tool call, so nothing in a `pud run` is stopped. A Claude session whose directory is in
  one of pud's copies (`~/.cache/pud/run`, or under `$XDG_CACHE_HOME`) is let alone too.
- Only Gradle, browsers and the quick ones need a look at the machine, so other calls cost a few milliseconds.
- An agent that asks `pud room --build` or `--heavy` sees the jobs outside its sandbox only when `pud room *` is an
  excluded command, as `pud run-jailed *` is; without that it may be told yes while the hook, which runs unsandboxed,
  still says no.

## When it fails, the call goes

With no pud on the PATH, a pud without `hook`, a config it cannot read, a look at the machine that fails or takes over 20
seconds, or input it does not know, the call is let go. The other way, one typing error in `machines.toml` would stop every
Bash call in every session, those that would repair it too, while letting a build go costs what it did before
the hook. `pud hook` itself always exits 0; the `|| true` is for exit 2, which blocks a call and is how an older pud reports
a command it does not know. So do not set `onFailure` to `block`. The reason is on stderr; to see it, run the `echo` above.

**It is a guard against accidents, not a security boundary.** A script, a Makefile, a `just` recipe, an alias or a variable
that holds the command hides a build from it, and so does the Monitor tool. What confines a build is the jail of
`run-jailed` and the sandbox.

Known to slip through: `yarn workspace <name> test`, `coverage run -m pytest`, `rustup run <toolchain> cargo test`, and a
`cd` into a directory that is not made yet, which looks like one outside any checkout.

Hook input and output as in <https://code.claude.com/docs/en/hooks>, read 2026-12-24: `tool_name`, `tool_input.command` and
`cwd` on stdin, and `hookSpecificOutput` with `permissionDecision: "deny"` on stdout, exit 0. Hooks run outside the sandbox.
