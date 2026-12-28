# A hook that holds the limit on subagents

`pud limit <session> agents 3` sets a number, and `pud room --agent` answers whether one more may start. pud cannot
stop a session from starting one anyway. Claude Code can: a `PreToolUse` hook runs before each call of the Agent
tool and can deny it, with a reason that the session reads.

[build-hook.md](build-hook.md) has the hook for builds and tests, and a snippet with both.

The owner puts this into `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`), merged with the hooks that
are there:

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Agent|Task",
        "hooks": [{ "type": "command", "command": "pud room --agent --hook 2>/dev/null || true", "timeout": 20 }]
      }
    ]
  }
}
```

- `--hook` reads the session from the JSON that Claude Code gives a hook. A no is JSON on stdout
  that denies the call: the limit is reached, or fewer go now, because the machine is short of memory or the Claude
  usage limit is near (below).
- Keep the `|| true`. Exit 2 from a hook blocks the call, and that is also how pud, an older one too, reports an
  argument or a line in `machines.toml` that it does not know: without it such a mistake stops every subagent.
- Several agents asked for in one message ask at once, before any of them shows. Each yes is written down for ten
  seconds, so they count.
- When pud cannot tell (a config it cannot read, a look that failed), the call goes. So it does when `pud` is not on the
  hook's PATH or takes over 20 seconds. Without a `machines.toml` there is no number, but a busy machine still lets
  one go, and a critical one none.
- A subagent that wrote nothing for half an hour does not count, since a session that died leaves some that never end.
  One that waits that long for a build is missed.
- A subagent that starts another counts for the same session.
- `SendMessage` to a finished agent starts it again and does not go through this hook.

Suggested numbers for `~/.config/pud/machines.toml`; the owner decides:

```toml
# laptop: 14 GB, and the owner's own programs
working = 3
agents = 3    # a ceiling: pud room --agent allows one while memory is short
quick = 1

# desktop: leave agents and working out; its heavy slots are what counts
```

`agents = 1` on the laptop, and `pud limit <session> agents 3` for one that is told to use more, is the stricter way.

## The Claude usage limit

Claude Code tells its status line command how much of the plan's 5-hour and weekly windows is used. `pud statusline` keeps
that and prints it as the status line: `5h 82% (2h05m)  7d 41% (3d04h)`, with the time until each resets.

- From 75% of the 5-hour window, a session gets one subagent at a time. From 90% it gets none, and `pud room`,
  `pick` and `start` take no new session.
- The weekly window is only shown, by `pud status` and `pud room`.
- `pud run` goes on: a build uses none of it.

The owner adds this beside `"hooks"` in `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`), on each machine
where sessions run:

```json
{
  "statusLine": { "type": "command", "command": "pud statusline", "refreshInterval": 60 }
}
```

`refreshInterval` runs it every 60 seconds too, from Claude Code 2.1.97 on: without it, it may not run while a session
waits for its background subagents.
Give the full path of `pud` if it is not on the PATH that Claude Code has. It takes the place of any status line that is
there. To undo it, remove that entry, and `~/.local/state/pud/usage`, `usage.lock` and `usage.new` if they are there; without
the entry the last figures end with their windows anyway. If a figure is wrong, for example after a change of plan, delete
`~/.local/state/pud/usage`: the sessions say it anew.

- **Kept:** the two percentages, their resets, the time, and the inode of the Claude config directory, in
  `$XDG_STATE_HOME/pud/usage`, for the owner only. Nothing else of what Claude Code sends, such as paths, names or cost.
- **Unknown holds nothing back.** So it is before a session's first response, once a window is past its reset,
  without a Pro, Max or Ultra plan, with `disableAllHooks`, and in a folder that is not trusted yet. `pud status` and
  `pud room --agent` say so.
- **Accounts:** Claude Code does not say which account it is. pud goes by the config directory, which has one login at a
  time, and takes two directories, here or on two machines, for one account only when their weeks reset within two minutes of
  each other, and their 5 hours too where both are known. A directory that never ran `pud statusline` is unknown, so set it on each machine. After a login with
  another account, that directory is unknown for up to five hours.
- **Other machines:** `status`, `pick`, `start` and `room --on` ask them and join the figures. The hook and plain
  `pud room` look only here, at what sessions on this machine last said. That is seldom old, since the session that asks is
  at work, but it can lag while others spend.
- `pud limit` still sets a ceiling and does not go past this one: whoever set a number did not know the usage of
  now. `pud start --force` starts a session anyway when no machine has usage left, for the owner to decide; it goes past
  nothing else. `pud start --jail` is never held back, since claudejail's config directory is another. A pi-run agent is
  held back, though it uses none of the plan: pud learns which program runs an agent only on the machine it chose. `--force`
  starts it.
