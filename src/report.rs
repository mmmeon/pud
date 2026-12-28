//! `pud report`: a session says in one line what state it is in, so nobody has to read its pane.
//!
//! One file per session, `<Claude's temp directory>/claude-<uid>/pud-reports/<session id>`, holding
//! `<state>\t<ms>\t<text>`. That directory is the one place every session may write, in Claude's sandbox too; `CLAUDE_CODE_TMPDIR` moves it, and the probe (`SCRIPT`) finds it by the same setting. Any
//! other agent of this user can write there too, so a report is a claim to show, never one to act on by
//! itself, and it is read as such: no link followed, only a line of this shape, control characters out.

use crate::ssh;
use std::path::{Path, PathBuf};

pub const STATES: [&str; 4] = ["working", "done", "blocked", "needs-owner"];
/// The longest text, in characters; the rest is cut.
const MAX: usize = 300;
/// Files not written for this long are deleted by the next report.
const KEEP: std::time::Duration = std::time::Duration::from_secs(30 * 86400);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    /// One of [`STATES`].
    pub state: String,
    /// Milliseconds since the epoch, by the clock of the session's machine.
    pub at: u64,
    pub text: String,
}

impl Report {
    /// `blocked 5m: desktop is down`.
    pub fn short(&self, now: u64) -> String {
        format!("{} {}: {}", self.state, crate::session::age(now.saturating_sub(self.at)), self.text)
    }
}

/// Shell functions: `tmp_of <claude dir>` is Claude's temp directory of this user there, and `head_of <bytes> <file>` the
/// first line of a file. The time limit is for a fifo put there after a test for a file, which would hold the probe for
/// ever; a Mac without `timeout` has none.
pub const TMP_SH: &str = r##"
tmp_of() {
  td=$(sed -n 's/.*"CLAUDE_CODE_TMPDIR"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$1/settings.json" 2>/dev/null | head -n 1)
  printf '%s\n' "${td:-/tmp}/claude-$(id -u)"
}
head_of() {
  if command -v timeout >/dev/null 2>&1; then timeout 2 head -c "$1" "$2" | head -n 1; else head -c "$1" "$2" | head -n 1; fi
}
"##;

/// Shell for the probe: `report_of <claude dir> <session file>` prints `report=<session id>\t<state>\t<ms>\t<text>`.
/// `$T` is a tab. The session's card follows (`card::SCRIPT`). Needs [`TMP_SH`].
pub const SCRIPT: &str = r##"
report_of() {
  sid=$(sed -n 's/.*"sessionId":"\([^"/]*\)".*/\1/p' "$2")
  [ -n "$sid" ] || return 0
  rd=$(tmp_of "$1")
  card_of "$rd/pud-cards" "$sid"
  rd="$rd/pud-reports"
  [ -d "$rd" ] && [ -O "$rd" ] && [ ! -L "$rd" ] && [ -f "$rd/$sid" ] && [ ! -L "$rd/$sid" ] || return 0
  rl=$(head_of 2048 "$rd/$sid")
  case "$rl" in working"$T"[0-9]*|done"$T"[0-9]*|blocked"$T"[0-9]*|needs-owner"$T"[0-9]*) printf 'report=%s\t%s\n' "$sid" "$rl";; esac
}
"##;

/// The session id and report in a `report=` line's value.
pub fn parse(v: &str) -> Option<(String, Report)> {
    let mut f = v.splitn(4, '\t');
    let (id, state, at, text) = (f.next()?, f.next()?, f.next()?, f.next()?);
    let state = STATES.iter().find(|s| **s == state)?.to_string();
    Some((id.to_string(), Report { state, at: at.parse().ok()?, text: clean(text) }))
}

/// One line of at most [`MAX`] characters, with nothing in it that moves the cursor or turns the text around, and
/// no run of spaces, which could wrap into what looks like a row of its own.
pub(crate) fn clean(s: &str) -> String {
    let s: String = s.chars().map(|c| if unsafe_char(c) { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= MAX { s } else { s.chars().take(MAX - 1).collect::<String>() + "…" }
}

/// Whether `c` moves the cursor, turns the text around or is not seen.
pub(crate) fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// Where this session's report goes, or with `pud-cards` its card.
pub fn dir(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CODE_TMPDIR").filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    Some(base.join(format!("claude-{}", ssh::my_uid()?)).join(name))
}

/// Writes the report of session `id` in `dir`, whole or not at all.
pub fn write(dir: &Path, id: &str, state: &str, text: &str, now: u64) -> Result<(), String> {
    if !STATES.contains(&state) {
        return Err(format!("report takes {}, then a line of text", STATES.join(", ")));
    }
    let text = clean(text);
    if text.is_empty() {
        return Err(format!("say what in one line: pud report {state} <text>"));
    }
    put(dir, id, "report", &format!("{state}\t{now}\t{text}\n"))
}

/// Refuses what is no session id, and so no plain file name either. `command` is the one that was given.
pub(crate) fn session_id(id: &str, command: &str) -> Result<(), String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("pud {command} runs inside a Claude session, which sets CLAUDE_CODE_SESSION_ID"));
    }
    Ok(())
}

/// Writes the file of session `id` in `dir`, whole or not at all, and deletes what is long out of use there.
pub(crate) fn put(dir: &Path, id: &str, command: &str, content: &str) -> Result<(), String> {
    session_id(id, command)?;
    if !ssh::private_dir(dir) {
        return Err(format!("{} cannot be used: it must be a directory only you can enter", dir.display()));
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > KEEP)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let (path, new) = (dir.join(id), dir.join(format!(".{id}.{}", std::process::id())));
    // Never through a file, or a link, that is there already.
    let _ = std::fs::remove_file(&new);
    let mut f = std::fs::File::create_new(&new).map_err(|e| format!("cannot write {}: {e}", new.display()))?;
    std::io::Write::write_all(&mut f, content.as_bytes())
        .and_then(|()| std::fs::rename(&new, &path))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn a_report_is_one_clean_line_of_a_known_state() {
        let (id, r) = parse("abc\tblocked\t5000\tdesktop\tis \u{1b}[31mdown\u{202e}").unwrap();
        assert_eq!((id.as_str(), r.state.as_str(), r.at, r.text.as_str()), ("abc", "blocked", 5000, "desktop is [31mdown"));
        assert!(parse("abc\tasleep\t5000\tx").is_none());
        assert!(parse("abc\tdone\tsoon\tx").is_none());
        assert_eq!(parse(&format!("abc\tdone\t1\t{}", "é".repeat(400))).unwrap().1.text.chars().count(), MAX);
    }

    #[test]
    fn writing_refuses_what_the_probe_would_not_read() {
        let dir = Scratch::new("report");
        let d = dir.join("claude-1/pud-reports");
        assert!(write(&d, "a", "asleep", "x", 1).unwrap_err().contains("working, done, blocked, needs-owner"));
        assert!(write(&d, "a", "done", " \n", 1).unwrap_err().contains("pud report done <text>"));
        assert!(write(&d, "../a", "done", "x", 1).unwrap_err().contains("CLAUDE_CODE_SESSION_ID"));
        write(&d, "a", "done", "tests\npass", 7).unwrap();
        write(&d, "a", "working", "next one", 8).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "working\t8\tnext one\n");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    }
}
