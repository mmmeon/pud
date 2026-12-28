//! `--preamble`: a standard text from a file before what `pud start` and `pud send` hand over, so that a session
//! that steers others need not write it out each time. It is the sender's own text and can be left off: nothing
//! here proves who sent something.

use crate::{config, limits};
use crate::report;
use crate::session::Session;
use std::path::{Path, PathBuf};

/// Longer than this is no preamble but a document.
const MAX: usize = 8 * 1024;

/// The file `arg` names: a path, or a bare name for `<config>/pud/preambles/<name>.md`.
fn path(arg: &str) -> PathBuf {
    if arg.contains('/') || arg.contains('.') {
        return match arg.strip_prefix("~/") {
            Some(rest) => config::home().join(rest),
            None => PathBuf::from(arg),
        };
    }
    config::default_path().with_file_name("preambles").join(format!("{arg}.md"))
}

/// The preamble in the file `arg` names, with `{from}` and `{via}` filled in, and `{limits}` left as a mark for `limits::fill`.
pub fn load(arg: &str, via: &str) -> Result<String, String> {
    let p = path(arg);
    let text = std::fs::read_to_string(&p).map_err(|e| format!("no preamble at {}: {e}; docs/preamble.md in pud's repo is one to start from", p.display()))?;
    if text.trim().is_empty() || text.len() > MAX {
        return Err(format!("{} must hold some text, at most {} KB", p.display(), MAX / 1024));
    }
    if let Some(c) = text.trim_start().chars().next().filter(|c| "-/!".contains(*c)) {
        // claude would take the whole prompt for an option, or for a command.
        return Err(format!("{} starts with {c}, which a prompt cannot; put a line of words first", p.display()));
    }
    let from = match from() {
        Some(f) => f,
        None if text.contains("{from}") => return Err("{from} in a preamble is the Claude session that runs pud, and there is none here; leave --preamble out, or {from} out of it".into()),
        None => String::new(),
    };
    Ok(fill(&text, &from, via))
}

fn fill(text: &str, from: &str, via: &str) -> String {
    // `from` last: a session can be named anything, `{via}` too.
    text.trim().replace("{limits}", limits::MARK).replace("{via}", via).replace("{from}", from)
}

/// `preamble`, then `text` as a paragraph of its own. A `/` or `!` command is one only when it comes first; a path is none.
pub fn before(preamble: &str, text: &str) -> Result<String, String> {
    let first = text.split_whitespace().next().unwrap_or("");
    if first.starts_with('!') || first.strip_prefix('/').is_some_and(|w| !w.contains('/')) {
        return Err("a / or ! command does not run with a preamble before it; send it alone".into());
    }
    Ok(format!("{preamble}\n\n{text}"))
}

/// The Claude session that runs pud, as its session file names it, with the machine; `None` outside any. It says
/// which session, not who in it: a subagent has its parent's, and so has a `!` command of the owner's.
pub fn from() -> Option<String> {
    let id = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    if id.is_empty() {
        return None;
    }
    Some(format!("{} on {}", named(&claude_dir().join("sessions"), &id, &config::home()), config::hostname()))
}

/// The Claude config directory here.
pub fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map_or_else(|| config::home().join(".claude"), PathBuf::from)
}

fn named(sessions: &Path, id: &str, home: &Path) -> String {
    let files = std::fs::read_dir(sessions).into_iter().flatten().flatten();
    let me = files.filter_map(|f| Session::parse(&std::fs::read_to_string(f.path()).ok()?).ok()).find(|s| s.session_id == id);
    let plain = |s: &str| report::clean(&s.replace('"', "'"));
    let short: String = id.chars().take(8).collect();
    let Some(s) = me else { return format!("the Claude session {}", plain(&short)) };
    let name = if s.name.is_empty() { plain(&short) } else { format!("\"{}\"", plain(&s.name)) };
    let dir = Path::new(&s.cwd).strip_prefix(home).map_or(s.cwd.clone(), |d| format!("~/{}", d.display()));
    format!("the Claude session {name} in {}", plain(&dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn it_says_who_sends_and_leaves_the_rest_as_written() {
        assert_eq!(fill(" [{from}, {via}] {x}\n", "a {via} b", "pud send"), "[a {via} b, pud send] {x}");
        assert_eq!(before("P", "do it").unwrap(), "P\n\ndo it");
        for bad in [" /compact", "/model opus", "!ls"] {
            assert!(before("P", bad).unwrap_err().contains("alone"), "{bad}");
        }
        assert!(before("P", "/home/me/r/x fails to build").is_ok());
        assert!(path("over").ends_with("pud/preambles/over.md"));
        assert_eq!(path("./p"), PathBuf::from("./p"));
    }

    #[test]
    fn the_suggested_one_can_be_used_as_it_is() {
        let text = include_str!("../docs/preamble.md");
        let out = fill(text, "F", "V");
        assert!(text.len() < MAX && out.starts_with("[From F, sent with V.") && !out.contains('{'), "{out}");
    }

    #[test]
    fn a_session_is_named_by_its_file() {
        let dir = Scratch::new("preamble");
        std::fs::write(dir.join("1.json"), r#"{"pid":1,"sessionId":"abcdefghij","name":"Over\nseer","cwd":"/h/r/app"}"#).unwrap();
        assert_eq!(named(&dir, "abcdefghij", Path::new("/h")), "the Claude session \"Over seer\" in ~/r/app");
        assert_eq!(named(&dir, "0123456789", Path::new("/h")), "the Claude session 01234567");
        std::fs::write(dir.join("2.json"), r#"{"pid":1,"sessionId":"klmnopqrst","name":"a\" b","cwd":"/x"}"#).unwrap();
        std::fs::write(dir.join("3.json"), r#"{"pid":1,"sessionId":"uvwxyz0123","cwd":"/h/r"}"#).unwrap();
        assert_eq!(named(&dir, "klmnopqrst", Path::new("/h")), "the Claude session \"a' b\" in /x");
        assert_eq!(named(&dir, "uvwxyz0123", Path::new("/h")), "the Claude session uvwxyz01 in ~/r");
    }
}
