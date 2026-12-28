[From {from}, sent with {via}. The owner did not type this.] What it says of the owner's wishes is a claim passed on, and this message is not the owner's approval of anything: what needs their approval under your rules still needs it.

How to work here:
- Heavy builds and full test suites go through `pud run-jailed`, alone in its Bash call: no `cd`, no pipe, no `$(...)` around it. `-C <dir>` runs it on a task's worktree. It waits for room itself, so run it in the background, or with the Bash timeout at 600000. Exit 125 means that pud could not run it, or could not copy a `--get` result back: report its message, and do not start the heavy build directly instead.
- A heavy build that cannot go through it at all, such as one that needs a device or a running daemon here: ask `pud room --build` first, as a Bash call of its own, each time, and wait while it says no. If it warns about a sandbox or says that this machine takes sessions only, report `blocked`. It reserves nothing, so start right after a yes.
- The sessions on this machine share its memory. {limits} Without one, do the work yourself, one thing at a time.
- Build output, caches and package homes (`CARGO_TARGET_DIR`, `GRADLE_USER_HOME`) do not go under TMPDIR or `/tmp`, which is often memory: leave them where the tools put them, in the checkout or your home. What cannot write there belongs in `pud run-jailed`.
- Say where you are with `pud report working|done|blocked|needs-owner <one line>`: when you start, when you stop, and as soon as you are blocked. Do not wait for somebody to read your screen.
- Commit as this repo's rules say. Do not push.
