# The order of the session list

For `pud ls`, `pud ls --json` and `pud ui`, which share one order.

**In short:** the sessions that need you are at the top, all others below. In both parts a session keeps its place
whatever it does, so a row moves only when it starts or stops needing you.

## The rules

1. **What needs you is first.** That is a session that
   - is `waiting`: it asks something and cannot go on;
   - is `done`: its turn ended, and you have not looked since;
   - has a card up with a question that is not answered;
   - last reported `blocked` or `needs-owner`. That counts until its next report, also while it works again.
2. **In both parts:** by machine, as in `machines.toml`; then by directory; then by when the session was started, oldest first.
   One whose directory pud cannot tell is last on its machine. One without a start is before the others of its directory, by its
   process number.

`pud ui` says `[card]`, `[blocked]` or `[needs-owner]` on a row that is at the top for that.

The other states are words on the row and move nothing: `busy`, `shell` (its turn ended, but a command it started still
runs), `idle` (its turn ended, and you have looked) and `unknown` (an agent other than Claude, whose state pud cannot read).

`--by repo` puts the repos with a session that needs you first, and both parts go by the alphabet. It is for the text only,
and `--json` keeps the plain order. There, `needsOwner` says which part a session is in.

## What moves a row

- **It starts to need you:** its turn ends, it asks something, or it says so. It goes up.
- **It stops needing you:** you look at it, you answer it, or it goes on. It goes down to its place.
- **A session starts or ends:** a row comes, beside the others of its directory, or goes. A new conversation in the same
  session, as after `/clear`, may count as a start.
- **An agent other than Claude changes its directory.**
- **A machine does not answer:** its rows are gone until it does.

Rows in between shift by one when that happens, so the numbers in `pud ui` can change at a refresh.

## What counts as looking

- `pud attach`, `pud read`, `pud chat`, and opening or showing a session in `pud ui`.
- The phone app, all the time, for the conversation that is open in it. It can open one by itself when it starts.
- **Not** looking at the session in its own tmux window: pud cannot know of it, so it stays `done`.
- **Not** `pud read`, `chat` or `attach` by an agent, or typed as `! pud read` inside a Claude session (from #113 on).

Each machine keeps its own marks, so what is `idle` in the laptop's list can be `done` in the desktop's.

## How it was before

Until #117 the list went by six states, and in each by how long. Every turn that started or ended, every background
command and every look moved a row: in a few minutes the order changed about every 20 seconds, though no real session
started or ended.
