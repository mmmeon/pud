# A leak in the cargo wrapper's build slots, and its fix

`cargo-slots` is a small shell wrapper around cargo that limits how many builds run at once: each takes a lock on one of
a few files in `$CARGO_SLOTS_DIR` (or `$XDG_RUNTIME_DIR/cargo-slots`). It is not part of pud. If you do not use such a
wrapper, none of this applies. pud only reports the leak (`pud status`: `cargo slot 1 STUCK`) and does not change the wrapper.

**What goes wrong.** The wrapper locks an open file and then becomes cargo with `exec`. A lock goes with the open
file, and every process cargo starts inherits that file: compilers, test binaries, and what a test leaves running.
The slot is free only when the last of them ends. Two git processes left by a test suite once held both
slots of a laptop for four hours, and every cargo build on it waited behind them.

**The fix.** Let a small process hold the lock in cargo's place, for as long as cargo runs. In the wrapper, after
`export CARGO_SLOT_HELD=$i`:

```bash
					# The lock is held by a watcher, not by cargo: whatever cargo starts would inherit it and
					# keep the slot for as long as it lives. The watcher ends with this process, which cargo becomes.
					(trap '' TERM HUP; exec tail -s 0.5 --pid=$$ -f /dev/null) </dev/null >/dev/null 2>&1 &
					exec {fd}>&-
```

`exec "$real" "$@"` at the end stays, so cargo keeps its pid, its terminal, its signals and its exit status. The slot
is free at most half a second after cargo ends. The `trap` keeps the watcher when the whole process group is told to
end and cargo takes its time.

- It needs GNU `tail` for `--pid`. Any other `tail` ends at once, and then nothing holds the slot: no limit, and no word.
- A cargo that ended but was not collected by its parent still counts as running, so the slot waits for that too.
- `pud status` knows the watcher and shows the cargo it stands for.

**Tried** on a scratch copy with a stand-in cargo that leaves a detached `sleep` behind and exits 3: with the fix the
slot was held while cargo ran, also after a TERM to its whole group, and free after it, and the exit status was 3; without it the slot was
still held after cargo ended. Not tried with a real build.

**Until then,** `kill` the pids that `pud status` names, on the machine it names, once you know what they are.
