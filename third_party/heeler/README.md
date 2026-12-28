# From Heeler

Heeler (https://github.com/ZingerLittleBee/heeler) at commit 1d3750a, Apache License 2.0
([LICENSE](LICENSE)). Heeler has no NOTICE file.

- `src/agent.rs` is a Rust port of `plugin/helper/core/agent-rule.js` (the part that names a
  program from a process's name and arguments), changed by pud: see the file's header.
- `agent-rule-vectors.json` is derived from `plugin/test-vectors/herdr-core-agent-rule-v1.json`:
  the cases of a live Terminal with a foreground sample (the last non-null `foregroundEvents`
  entry when a case has them) and no title, each cut to the foreground's `name` and `argv` and the
  kind expected when Heeler knows the program (`expected.known`), else null. Cases that depend on
  a launch command, a terminal title or a restarting Terminal are left out, since pud reads only
  the foreground.
