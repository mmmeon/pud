//! `pud as <name>`: the forced command of a key that may ask this machine for a few things only.
//!
//! sshd puts what the caller asked for in `SSH_ORIGINAL_COMMAND`. It is split here, never by a shell, and must be one
//! of the exact forms in `argv`; `allow` in machines.toml says which of those this caller has.

/// What `allow` can list.
pub const RIGHTS: [&str; 6] = ["ls", "read", "chat", "send", "interrupt", "answer"];

const FORMS: &str = "ls --json [--tree [--all]], read <session> [--lines N], chat <session> --json [--sub <id>] [--after <id>] [--limit N], send <session> -- <text>, interrupt <session> or answer <session> <card> <answer>";

/// Splits `line` as a POSIX shell would if it knew only plain words, '...' and \\'. All else that means something to a
/// shell, or could, is refused and not guessed at.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut out = vec![];
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' => out.extend(word.take()),
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => w.push(c),
                        None => return Err("a ' is not closed".into()),
                    }
                }
            }
            '\\' if chars.next() == Some('\'') => word.get_or_insert_default().push('\''),
            c if c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c) => word.get_or_insert_default().push(c),
            c => return Err(format!("{c:?} must be in single quotes")),
        }
    }
    out.extend(word);
    Ok(out)
}

/// Refuses text that the prompt would not take as words for the agent: Claude Code runs a first `!` as a shell command
/// and a first `/` as one of its own (/exit, /permissions), past what the agent may do and past `stop`.
fn plain(text: &str) -> Result<(), String> {
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err("control characters, but for newlines and tabs".into());
    }
    // What is not seen may be dropped before the prompt looks at the first character.
    let unseen = |c: char| c.is_whitespace() || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    match text.trim_start_matches(unseen).chars().next() {
        Some(c @ ('/' | '!')) => Err(format!("text that starts with {c}, which is a command and not a message; put a word before it")),
        _ => Ok(()),
    }
}

/// The arguments for pud that `asked` stands for, when it is a form that exists and `allow` has it.
pub fn argv(name: &str, allow: &[String], asked: &str) -> Result<Vec<String>, String> {
    let words = words(asked)?;
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    // A session that starts with - would be read as a flag, and a refusal prints the name.
    let session = |s: &str| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_control);
    let args = match words.as_slice() {
        ["pud", rest @ ..] => rest,
        _ => return Err(format!("{name} may only run pud {FORMS}")),
    };
    let known = match args {
        ["ls", "--json"] | ["ls", "--json", "--tree"] | ["ls", "--json", "--tree", "--all"] => true,
        ["read", s] | ["read", s, "--lines", _] | ["send", s, "--", _] | ["interrupt", s] => session(s),
        ["answer", s, card, n] => session(s) && [card, n].iter().all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric())),
        ["chat", s, "--json", rest @ ..] => {
            // An id that is no subagent's is refused by `chat::read` too, which makes a path of it.
            let (sub, rest) = match rest {
                ["--sub", id, rest @ ..] => (id.strip_prefix("agent-").is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')), rest),
                _ => (true, rest),
            };
            session(s) && sub && matches!(rest, [] | ["--after" | "--limit", _] | ["--after", _, "--limit", _])
        }
        _ => false,
    };
    if !known {
        return Err(format!("{name} may only run pud {FORMS}"));
    }
    if !allow.iter().any(|a| a == args[0]) {
        return Err(format!("{name} may not use {}; allow in machines.toml on this machine has what it may", args[0]));
    }
    if let ["send", _, _, text] = args {
        plain(text).map_err(|e| format!("{name} may not send {e}"))?;
    }
    Ok(args.iter().map(|s| s.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(asked: &str) -> Result<Vec<String>, String> {
        argv("phone", &RIGHTS.map(String::from), asked)
    }

    #[test]
    fn the_forms_pass_with_their_words_as_quoted() {
        assert_eq!(ask("pud ls --json").unwrap(), ["ls", "--json"]);
        assert_eq!(ask("'pud' 'read' 'my tidy' '--lines' '80'").unwrap(), ["read", "my tidy", "--lines", "80"]);
        assert_eq!(ask("pud read abc").unwrap(), ["read", "abc"]);
        assert_eq!(ask("pud chat a --json --after b.1 --limit 9").unwrap(), ["chat", "a", "--json", "--after", "b.1", "--limit", "9"]);
        assert!(ask("pud chat a --json").is_ok() && ask("pud chat a --json --limit 9").is_ok());
        for tree in ["pud ls --json --tree", "pud ls --json --tree --all", "pud chat a --json --sub agent-1f", "pud chat a --json --sub agent-1f --limit 9"] {
            assert_eq!(ask(tree).unwrap(), tree.split(' ').skip(1).collect::<Vec<_>>());
        }
        assert_eq!(ask("pud chat a --json --sub agent-1f --after b.1 --limit 9").unwrap().len(), 9);
        assert_eq!(ask("pud answer a 1f 2").unwrap(), ["answer", "a", "1f", "2"]);
        assert_eq!(ask("pud interrupt pud-x-1").unwrap(), ["interrupt", "pud-x-1"]);
        let text = "it's $(id) `id` \"x\"; rm\n--force \\ é";
        assert_eq!(ask(&format!("pud send abc -- {}", crate::read::quote(text))).unwrap(), ["send", "abc", "--", text]);
    }

    #[test]
    fn anything_else_is_refused() {
        for asked in [
            "", " ", "pud", "sh", "/usr/bin/pud ls --json", "pud ls", "pud ls --json --machine desktop", "pud ls --tree", "pud ls --json --all", "pud ls --json --tree --machine desktop", "pud --config x ls --json",
            "pud send a -- x --force", "pud send --force a -- x", "pud send --all -- x", "pud send a b -- x", "pud send a x", "pud send --preamble f a -- x",
            "pud answer a", "pud answer a 1f", "pud answer a 1f 2 3", "pud answer a 1f --force", "pud answer a 'x y' 1", "pud answer a '' 1", "pud card x", "pud chat a", "pud chat a --json --machine b", "pud chat a --sub agent-1f", "pud chat a --json --sub", "pud chat a --json --sub ../b", "pud chat a --json --sub agent-../b", "pud chat a --json --sub agent-", "pud chat a --json --sub --after", "pud chat a --json --limit 1 --sub agent-1f", "pud chat --config --json", "pud chat a --json --limit 1 --after b", "pud send '' -- x", "pud read 'a\nb'", "pud read", "pud read --machine", "pud read a --machine b", "pud read --config -- x", "pud interrupt a --force", "pud interrupt --all", "pud interrupt a b",
            "pud stop a", "pud start a", "pud run id", "pud attach a", "pud as phone", "pud status",
        ] {
            assert!(ask(asked).unwrap_err().starts_with("phone may only run pud ls --json [--tree [--all]], "), "{asked}");
        }
        for asked in ["pud ls --json; id", "pud ls --json\nid", "pud read $HOME", "pud read \"a\"", "pud read `id`", "pud read a\\ b", "pud ls --json | sh", "pud read ~", "pud read a*", "pud read a\\"] {
            assert!(ask(asked).unwrap_err().ends_with("must be in single quotes"), "{asked}");
        }
        assert_eq!(ask("pud read 'a").unwrap_err(), "a ' is not closed");
    }

    #[test]
    fn only_words_for_the_agent_are_sent() {
        let send = |text: &str| ask(&format!("pud send a -- {}", crate::read::quote(text)));
        for text in ["!id", " \n!id", "\u{feff}!id", "\u{200b}/exit", "/exit", "/compact now"] {
            assert!(send(text).unwrap_err().contains("which is a command and not a message"), "{text:?}");
        }
        for text in ["\x1b[201~!id", "\x03", "a\rb", "\x7f!id"] {
            assert!(send(text).unwrap_err().contains("control characters"), "{text:?}");
        }
        for text in ["see /etc/hosts", "no! wait", "one\n/two\n\t!three", "1"] {
            assert!(send(text).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn allow_decides() {
        let may = |allow: &[&str], asked| argv("phone", &allow.iter().map(|s| s.to_string()).collect::<Vec<_>>(), asked);
        assert!(may(&["ls", "read"], "pud read a").is_ok());
        assert!(may(&["ls", "read"], "pud send a -- x").unwrap_err().starts_with("phone may not use send; "));
        assert!(may(&["chat"], "pud ls --json --tree").is_err() && may(&["ls"], "pud chat a --json --sub agent-1f").is_err());
        assert!(may(&[], "pud ls --json").is_err());
    }
}
