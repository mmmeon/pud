//! `pud chat`: a session's conversation as messages, from the transcript its harness keeps. The one place in pud that
//! reads what was said.
//!
//! Claude Code: `<config dir>/projects/<some directory>/<session id>.jsonl`, a record a line, in a format of its own that
//! an update can change. So a record this does not know is left out, never an error, and nothing is taken for the
//! owner's words unless the record says so. Left out on purpose: thinking, tool output, hidden prompts, and subagents
//! unless one is asked for: each has a file of its own, `<session id>/subagents/<id>.jsonl`, with the same records.
//! agentsview (MIT, github.com/kenn-io/agentsview, internal/parser/claude*.go, read at 6ae4fb9) showed which cases there are:
//! rewinds, replies written twice, prompts behind a reminder.

use crate::config::Machine;
use crate::read::quote;
use crate::send;
use crate::session::{Json, json_str};
use crate::ssh;
use std::collections::{HashMap, HashSet};

pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 1000;
/// Most characters of one message, and of the line for a tool call.
const TEXT_MAX: usize = 32_000;
const LINE_MAX: usize = 200;
/// Bytes read from the end of the transcript at first, and at most.
const FIRST: u64 = 1 << 20;
const MOST: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Role {
    /// What was typed at the session's prompt, or sent there with `pud send`, which looks the same.
    User,
    Assistant,
    /// Another session or agent: `from` names it.
    Peer,
    /// A tool call in one line: `from` is the tool.
    Tool,
    /// Something that happened, such as an interrupt.
    Note,
}

impl Role {
    pub fn word(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Peer => "peer",
            Role::Tool => "tool",
            Role::Note => "note",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The same on every read: what `--after` takes.
    pub id: String,
    /// When, as the record has it (ISO 8601, UTC).
    pub at: String,
    pub role: Role,
    pub from: String,
    pub text: String,
    /// Whether the text was longer.
    pub cut: bool,
}

impl Message {
    /// For a terminal: who, and the text, whose further lines are indented.
    pub fn plain(&self) -> String {
        // What agents wrote never steers the terminal, nor starts a line, where it could pass for another message.
        let clean = crate::cli::plain;
        let who = if self.from.is_empty() { self.role.word().to_string() } else { format!("{} {}", self.role.word(), clean(&self.from)) };
        let text: Vec<String> = self.text.lines().map(clean).collect();
        format!("{who}: {}{}", text.join("\n  "), if self.cut { " …" } else { "" })
    }

    pub fn json(&self) -> String {
        let from = if self.from.is_empty() { "null".into() } else { json_str(&self.from) };
        format!(
            "{{\"id\":{},\"at\":{},\"role\":\"{}\",\"from\":{from},\"text\":{},\"cut\":{}}}",
            json_str(&self.id),
            json_str(&self.at),
            self.role.word(),
            json_str(&self.text),
            self.cut
        )
    }
}

/// What a read gives: the newest messages, oldest first.
#[derive(Debug, PartialEq)]
pub struct Chat {
    pub messages: Vec<Message>,
    /// There are older ones than the first here. Only without `after`.
    pub more: bool,
    /// `after` is not in the conversation any more, or too far back: these replace what the caller has.
    pub reset: bool,
}

/// Reads until there are `limit` messages, or `after` is found, or the transcript has no more. With `sub`, the
/// conversation of that subagent of the session.
pub fn read(m: &Machine, session_id: &str, sub: Option<&str>, after: Option<&str>, limit: usize) -> Result<Chat, String> {
    let id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !id(session_id) {
        return Err(format!("{session_id:?} is no session id"));
    }
    if let Some(s) = sub.filter(|s| !id(s)) {
        return Err(format!("{s:?} is no subagent's id; ids are in pud ls --tree --all --json"));
    }
    let mut bytes = FIRST;
    loop {
        let script = script(m, session_id, sub, bytes);
        let out = ssh::output(m, None, || send::command(m, &script)).map_err(|e| format!("cannot read the transcript: {e}"))?;
        if let (Some(NONE), Some(sub)) = (out.status.code(), sub) {
            return Err(format!("no subagent {sub} of that session has a transcript; ids are in pud ls --tree --all --json"));
        }
        if out.status.code() == Some(NONE) {
            return Err("no transcript yet: it starts with the first message; pud read shows the pane".into());
        }
        if !out.status.success() {
            return Err(ssh::failure(m, &out, "cannot read the transcript"));
        }
        let cut = out.stdout.iter().position(|b| *b == b'\n').ok_or("cannot read the transcript")?;
        let size: u64 = String::from_utf8_lossy(&out.stdout[..cut]).trim().parse().map_err(|_| "cannot read the transcript")?;
        let body = &out.stdout[cut + 1..];
        // It may have grown past `bytes` since its size was taken.
        let torn = size > bytes || size < bytes && body.len() as u64 == bytes;
        if let Some(mut chat) = pick(messages(body, torn, sub.is_some()), after, limit, !torn || bytes >= MOST) {
            // Past the most that is read, what is older cannot be had; it is still there.
            chat.more |= torn && (after.is_none() || chat.reset);
            return Ok(chat);
        }
        bytes *= 4;
    }
}

/// The exit code of `script` when there is no transcript.
const NONE: i32 = 3;

/// Prints the transcript's size, then its last `bytes`. Looked for by the session's id, as the directory's name comes from
/// where the session was started and it can move. The newest, when two config dirs have one. Neither a link nor a pipe.
fn script(m: &Machine, session_id: &str, sub: Option<&str>, bytes: u64) -> String {
    // For a subagent the directories up to the session's own are no links either.
    let (file, dirs) = match sub {
        None => (format!("{session_id}.jsonl"), ""),
        Some(sub) => (format!("{session_id}/subagents/{sub}.jsonl"), " && [ ! -L \"${f%/*/*}\" ] && [ ! -L \"${f%/*/*/*}\" ]"),
    };
    format!(
        "{}printf '%s\\n' \"$PUD_CLAUDE_DIRS\" | {{ b=; while IFS= read -r d; do [ -n \"$d\" ] || continue; \
         for f in \"$d\"/projects/*/{}; do [ -f \"$f\" ] && [ ! -L \"$f\" ] && [ ! -L \"${{f%/*}}\" ]{dirs} || continue; \
         if [ -z \"$b\" ] || [ \"$f\" -nt \"$b\" ]; then b=$f; fi; done; done; \
         [ -n \"$b\" ] || exit {NONE}; wc -c < \"$b\" && tail -c {bytes} \"$b\"; }}",
        m.dirs_sh(),
        quote(&file)
    )
}

/// The part of `all` that was asked for, or `None` when it takes a longer read. `whole`: there is no more to read.
fn pick(mut all: Vec<Message>, after: Option<&str>, limit: usize, whole: bool) -> Option<Chat> {
    if let Some(i) = after.and_then(|id| all.iter().rposition(|m| m.id == id)) {
        let new = all.split_off(i + 1);
        if new.len() <= limit {
            return Some(Chat { messages: new, more: false, reset: false });
        }
        all = new;
    } else if !whole && (after.is_some() || all.len() <= limit) {
        return None;
    }
    let extra = all.len().saturating_sub(limit);
    Some(Chat { messages: all.split_off(extra), more: extra > 0 || !whole || after.is_some(), reset: after.is_some() })
}

/// The messages in the lines of a transcript. `torn`: the first line is only the end of one. A last line that is still
/// being written does not parse, and comes with the next read. `sub`: it is a subagent's.
fn messages(bytes: &[u8], torn: bool, sub: bool) -> Vec<Message> {
    let mut out: Vec<Message> = vec![];
    // Where each prompt of the owner's started, with the record it follows.
    let mut prompts: Vec<(String, usize)> = vec![];
    // Records that say nothing, and the one before: they can come between a rewind and the new prompt.
    let mut silent: HashMap<String, String> = HashMap::new();
    // A rewind was written, so a prompt that follows nothing replaces the first one.
    let mut rewound = false;
    // The first prompt of a subagent is its task. Not known where only the end was read.
    let mut opened = !sub || torn;
    // Every record so far, and where in `out` each reply is.
    let mut seen: HashSet<String> = HashSet::new();
    let mut said: HashMap<(String, String), usize> = HashMap::new();
    for line in bytes.split(|b| *b == b'\n').skip(torn as usize) {
        // Most lines are records of the harness's own, with no uuid.
        let has = |key: &[u8]| line.windows(key.len()).any(|w| w == key);
        if !has(b"\"uuid\":") && !has(b"\"explicit\":true") {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else { continue };
        let Ok(mut record) = Json::parse(text) else { continue };
        if !opened && str_of(&record, "type") == "user" {
            opened = true;
            // For a skill that runs in a subagent the task is marked as hidden, like a reminder.
            if get(&record, "origin").is_none() && let Json::Obj(fields) = &mut record {
                fields.retain(|(k, _)| k != "isMeta");
            }
        }
        if str_of(&record, "type") == "last-prompt" {
            rewound |= is(&record, "explicit") && str_of(&record, "leafUuid") == "00000000-0000-0000-0000-000000000000";
            continue;
        }
        let mut new = record_messages(&record, sub);
        let mut parent = str_of(&record, "parentUuid");
        if parent.is_empty() {
            parent = str_of(&record, "logicalParentUuid");
        }
        let (kind, uuid) = (str_of(&record, "type"), str_of(&record, "uuid"));
        // A command can follow a hidden note about it, or be a system record itself.
        let quiet = ["system", "attachment"].contains(&kind) || kind == "user" && is(&record, "isMeta");
        if quiet && new.is_empty() || str_of(&record, "subtype") == "local_command" {
            silent.insert(uuid.to_string(), parent.to_string());
        }
        if new.first().is_some_and(|m| m.role == Role::User) && kind != "system" {
            // A second prompt after the same record: the owner went back and said something else, so what
            // followed the first is no part of the conversation now.
            let mut parent = parent.to_string();
            // Each is taken out, so records that name each other cannot hold this up.
            let mut left = silent.clone();
            while let Some(p) = left.remove(&parent) {
                parent = p;
            }
            if kind == "attachment" {
                // Typed while the session was in a turn: it goes on from there, and can itself be gone back to.
            } else if torn && !parent.is_empty() && !seen.contains(&parent) {
                // It follows something before what was read, so all since then was taken back.
                out.clear();
                prompts.clear();
            } else if (!parent.is_empty() || rewound) && let Some(i) = prompts.iter().position(|(p, _)| *p == parent) {
                out.truncate(prompts[i].1);
                prompts.truncate(i);
            }
            rewound &= kind == "attachment";
            said.retain(|_, at| *at < out.len());
            prompts.push((parent, out.len()));
        }
        seen.insert(uuid.to_string());
        // A reply can be in the file twice, as around a compaction.
        if let Some(id) = get(&record, "message").map(|m| str_of(m, "id")).filter(|id| !id.is_empty()) {
            new.retain(|m| m.role != Role::Assistant || said.insert((id.to_string(), m.text.clone()), out.len()).is_none());
        }
        out.extend(new);
    }
    out
}

fn get<'a>(j: &'a Json, key: &str) -> Option<&'a Json> {
    match j {
        Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn str_of<'a>(j: &'a Json, key: &str) -> &'a str {
    match get(j, key) {
        Some(Json::Str(s)) => s,
        _ => "",
    }
}

fn is(j: &Json, key: &str) -> bool {
    get(j, key) == Some(&Json::Bool(true))
}

fn record_messages(r: &Json, sub: bool) -> Vec<Message> {
    if is(r, "isSidechain") != sub || is(r, "isCompactSummary") {
        return vec![];
    }
    let said: Vec<Said> = match str_of(r, "type") {
        "user" if sub => get(r, "message").and_then(|m| get(m, "content")).map_or(vec![], |c| task(r, c)),
        "attachment" if sub => match get(r, "attachment") {
            Some(a) if str_of(a, "type") == "queued_command" => get(a, "prompt").map_or(vec![], |c| if ["coordinator", "human", "peer"].contains(&kind(a)) { task(a, c) } else { vec![] }),
            _ => vec![],
        },
        "user" => get(r, "message").and_then(|m| get(m, "content")).map_or(vec![], |c| prompt(r, c)),
        // Not from the model, and no error: such as "No response requested."
        "assistant" if !is(r, "isApiErrorMessage") && get(r, "message").is_some_and(|m| str_of(m, "model") == "<synthetic>") => vec![],
        "assistant" => get(r, "message").and_then(|m| get(m, "content")).map_or(vec![], |c| reply(c, is(r, "isApiErrorMessage"))),
        // What came while the session was in a turn.
        "attachment" => match get(r, "attachment") {
            Some(a) if str_of(a, "type") == "queued_command" && str_of(a, "commandMode") == "prompt" => get(a, "prompt").map_or(vec![], |c| prompt(a, c)),
            _ => vec![],
        },
        "system" if str_of(r, "subtype") == "compact_boundary" => vec![(Role::Note, String::new(), "conversation compacted".into())],
        // A command that Claude Code runs itself; its output is in records of the same kind.
        "system" if str_of(r, "subtype") == "local_command" && str_of(r, "content").starts_with("<command-name>") => command(str_of(r, "content")).into_iter().collect(),
        _ => vec![],
    };
    let (uuid, at) = (str_of(r, "uuid"), str_of(r, "timestamp"));
    if uuid.is_empty() {
        return vec![];
    }
    said.into_iter()
        .enumerate()
        .map(|(i, (role, from, text))| {
            let (text, cut) = clip(&text, TEXT_MAX);
            Message { id: if i == 0 { uuid.to_string() } else { format!("{uuid}.{i}") }, at: at.to_string(), role, from, text, cut }
        })
        .collect()
}

/// Tags that Claude Code puts around what is not a message, where the record does not say it otherwise.
const WRAPPED: [&str; 9] = [
    "<local-command-", "<command-message>", "<bash-stdout>", "<bash-stderr>", "<task-notification>", "<system-reminder>", "<user-prompt-submit-hook>", "Caveat: ", "Stop hook feedback:",
];

type Said = (Role, String, String);

/// A `/` or `!` command of the owner's, out of the tags it is kept in.
fn command(text: &str) -> Option<Said> {
    let said = if text.starts_with("<bash-input>") {
        format!("! {}", between(text, "<bash-input>", "</bash-input>")?.trim())
    } else if text.starts_with("<command-") {
        format!("{} {}", between(text, "<command-name>", "</command-name>")?, between(text, "<command-args>", "</command-args>").unwrap_or(""))
    } else {
        return None;
    };
    Some((Role::User, String::new(), said.trim().to_string()))
}

/// What sent it, where Claude Code knows.
fn kind(r: &Json) -> &str {
    get(r, "origin").map_or("", |o| str_of(o, "kind"))
}

/// The text of a prompt, with a word for what is not text; `None` for a shape not known.
fn plain(content: &Json) -> Option<String> {
    match content {
        Json::Str(s) => Some(s.clone()),
        Json::Arr(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| match str_of(b, "type") {
                    "text" => Some(str_of(b, "text")),
                    "image" => Some("[image]"),
                    "document" => Some("[document]"),
                    _ => None,
                })
                .collect();
            Some(parts.join("\n"))
        }
        _ => None,
    }
}

/// What a subagent was told: its task, and what came after, from the session or subagent that started it (`parent`).
/// Nobody typed it, though the record of the task looks like that.
fn task(r: &Json, content: &Json) -> Vec<Said> {
    // These two are marked as hidden, and can have what Claude Code says to the subagent about them around them.
    let (role, from, before, after) = match kind(r) {
        "coordinator" => (Role::Peer, "parent", "The coordinator sent a message while you were working:", "Address this before completing your current task."),
        "human" => (Role::User, "", "The user sent a new message while you were working:", "This is how Claude Code surfaces messages the user sends mid-turn"),
        _ => {
            let said = prompt(r, content).into_iter();
            return said.map(|(role, from, text)| if role == Role::User { (Role::Peer, "parent".into(), text) } else { (role, from, text) }).collect();
        }
    };
    let text = plain(content).unwrap_or_default();
    let text = match text.trim().strip_prefix(before) {
        Some(t) => t.rfind(after).map_or(t, |i| &t[..i]),
        None => &text,
    };
    let text = unwrapped(text).trim().to_string();
    if text.is_empty() { vec![] } else { vec![(role, from.into(), text)] }
}

/// What came in at the prompt. `r` says who sent it, where Claude Code knows (`origin`).
fn prompt(r: &Json, content: &Json) -> Vec<Said> {
    let one = |role, from: &str, text: &str| vec![(role, from.to_string(), text.trim().to_string())];
    let origin = get(r, "origin");
    let kind = kind(r);
    let Some(text) = plain(content) else { return vec![] };
    if let (Some(o), "peer") = (origin, kind) {
        // `body` is the message without what is told to the agent about it.
        let (name, body) = (str_of(o, "name"), str_of(o, "body"));
        return one(Role::Peer, if name.is_empty() { str_of(o, "from") } else { name }, if body.is_empty() { &text } else { body });
    }
    let mut text = text.trim();
    // Reminders for the agent can stand before what was typed.
    while let Some(rest) = text.strip_prefix("<system-reminder>").and_then(|t| t.split_once("</system-reminder>")) {
        text = rest.1.trim_start();
    }
    if is(r, "isMeta") || text.is_empty() || ["task-notification", "auto-continuation"].contains(&kind) {
        return vec![];
    }
    if ["human", ""].contains(&kind) && let Some(said) = command(text) {
        return vec![said];
    }
    match kind {
        "human" => return one(Role::User, "", &unwrapped(text)),
        "" => {}
        // Not known, so at least not as the owner's.
        other => return one(Role::Peer, other, text),
    }
    if text.starts_with("[Request interrupted") {
        return one(Role::Note, "", "interrupted");
    }
    if text.starts_with("<cross-session-message") || text.starts_with("Another Claude session sent a message:") {
        let body = between(text, "<cross-session-message", "</cross-session-message>").and_then(|t| t.split_once('>')).map_or(text, |t| t.1);
        return one(Role::Peer, between(text, "from-name=\"", "\"").unwrap_or("another session"), body);
    }
    if WRAPPED.iter().any(|w| text.starts_with(w)) {
        return vec![];
    }
    one(Role::User, "", text)
}

/// `text` without the tags that Claude Code puts around what was pasted.
fn unwrapped(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = [rest.find("<pasted_content "), rest.find("</pasted_content ")].into_iter().flatten().min() {
        let Some(end) = rest[i..].find('>') else { break };
        out += &rest[..i];
        rest = &rest[i + end + 1..];
    }
    out + rest
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let rest = &s[s.find(open)? + open.len()..];
    Some(&rest[..rest.find(close)?])
}

fn reply(content: &Json, error: bool) -> Vec<Said> {
    let role = if error { Role::Note } else { Role::Assistant };
    let text = |s: &str| (!s.trim().is_empty()).then(|| (role, String::new(), s.trim().to_string()));
    match content {
        Json::Str(s) => text(s).into_iter().collect(),
        Json::Arr(blocks) => blocks
            .iter()
            .filter_map(|b| match str_of(b, "type") {
                "text" => text(str_of(b, "text")),
                "tool_use" | "server_tool_use" => Some((Role::Tool, str_of(b, "name").to_string(), get(b, "input").map_or(String::new(), tool_line))),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// What a tool call is about, in one line: the first of these that its input has.
fn tool_line(input: &Json) -> String {
    const KEYS: [&str; 13] = ["description", "summary", "file_path", "notebook_path", "path", "command", "pattern", "query", "url", "skill", "name", "message", "prompt"];
    // AskUserQuestion: what is asked.
    let asked = match get(input, "questions") {
        Some(Json::Arr(q)) => q.first().map_or("", |q| str_of(q, "question")),
        _ => "",
    };
    let said = if asked.is_empty() { KEYS.iter().map(|k| str_of(input, k)).find(|s| !s.trim().is_empty()).unwrap_or("") } else { asked };
    let line = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let (mut line, cut) = clip(&line, LINE_MAX);
    if cut {
        line.push('…');
    }
    line
}

fn clip(s: &str, max: usize) -> (String, bool) {
    match s.char_indices().nth(max) {
        Some((i, _)) => (s[..i].to_string(), true),
        None => (s.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: &str, id: &str, parent: &str, rest: &str) -> String {
        format!("{{\"type\":\"{kind}\",\"uuid\":\"{id}\",\"parentUuid\":\"{parent}\",\"timestamp\":\"2026-12-27T10:00:00.000Z\",{rest}}}\n")
    }

    fn typed(id: &str, parent: &str, text: &str) -> String {
        rec("user", id, parent, &format!("\"origin\":{{\"kind\":\"human\"}},\"message\":{{\"role\":\"user\",\"content\":{}}}", json_str(text)))
    }

    fn says(id: &str, parent: &str, blocks: &str) -> String {
        rec("assistant", id, parent, &format!("\"message\":{{\"content\":[{blocks}]}}"))
    }

    /// `role from: text` of each.
    fn lines(s: &str) -> Vec<String> {
        messages(s.as_bytes(), false, false).iter().map(|m| format!("{} {}: {}", m.role.word(), m.from, m.text)).collect()
    }

    #[test]
    fn a_turn_becomes_messages_without_thinking_or_tool_output() {
        let s = [
            "{\"type\":\"mode\",\"mode\":\"x\"}\n".to_string(),
            typed("u1", "", "fix it\nplease"),
            says("a1", "u1", "{\"type\":\"thinking\",\"thinking\":\"secret\"}"),
            says("a2", "a1", "{\"type\":\"text\",\"text\":\"Looking.\"},{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\",\"description\":\"List\\nfiles\"}}"),
            rec("user", "r1", "a2", "\"toolUseResult\":{},\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"output\"}]}"),
            says("a3", "r1", "{\"type\":\"tool_use\",\"name\":\"AskUserQuestion\",\"input\":{\"questions\":[{\"question\":\"Which one?\"}]}}"),
            says("a4", "a3", "{\"type\":\"tool_use\",\"name\":\"ListAgents\",\"input\":{}},{\"type\":\"new_kind\",\"text\":\"?\"}"),
        ]
        .concat();
        assert_eq!(lines(&s), ["user : fix it\nplease", "assistant : Looking.", "tool Bash: List files", "tool AskUserQuestion: Which one?", "tool ListAgents: "]);
        let m = messages(s.as_bytes(), false, false);
        assert_eq!([&m[1].id, &m[2].id], ["a2", "a2.1"]);
        assert_eq!(m[0].json(), "{\"id\":\"u1\",\"at\":\"2026-12-27T10:00:00.000Z\",\"role\":\"user\",\"from\":null,\"text\":\"fix it\\nplease\",\"cut\":false}");
    }

    #[test]
    fn only_the_owners_words_are_the_users() {
        let user = |rest: &str, text: &str| rec("user", "x", "p", &format!("{rest}\"message\":{{\"content\":{}}}", json_str(text)));
        for (s, want) in [
            (user("\"isMeta\":true,\"origin\":{\"kind\":\"peer\",\"name\":\"other\",\"from\":\"uds:x\",\"body\":\"hi\"},", "Another Claude session sent a message: hi"), "peer other: hi"),
            (user("\"origin\":{\"kind\":\"channel\"},", "hi"), "peer channel: hi"),
            (user("", "hi"), "user : hi"),
            (user("", "<system-reminder>r</system-reminder>\n<system-reminder>s</system-reminder>\nhi"), "user : hi"),
            (user("", "Another Claude session sent a message:\n<cross-session-message from=\"uds:x\" from-name=\"o\">\nhi\n</cross-session-message>\nmore"), "peer o: hi"),
            (user("\"origin\":{\"kind\":\"human\"},", "see <pasted_content id=\"1\">\na < b\n</pasted_content id=\"1\">\nok <pasted_content"), "user : see \na < b\n\nok <pasted_content"),
            (user("", "<bash-input> ls</bash-input>"), "user : ! ls"),
            (user("", "<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args>now</command-args>"), "user : /compact now"),
            (rec("user", "x", "p", "\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}"), "note : interrupted"),
            (rec("user", "x", "p", "\"origin\":{\"kind\":\"human\"},\"message\":{\"content\":[{\"type\":\"image\"},{\"type\":\"text\",\"text\":\"this\"}]}"), "user : [image]\nthis"),
            (user("\"origin\":{\"kind\":\"human\"},", "<command-message>goal</command-message>\n<command-name>/goal</command-name>\n<command-args>x</command-args>"), "user : /goal x"),
            (rec("system", "x", "p", "\"subtype\":\"local_command\",\"content\":\"<command-name>/rename</command-name>\\n<command-args>abc</command-args>\""), "user : /rename abc"),
            (rec("system", "x", "p", "\"subtype\":\"compact_boundary\",\"content\":\"c\""), "note : conversation compacted"),
            (rec("assistant", "x", "p", "\"isApiErrorMessage\":true,\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"API Error\"}]}"), "note : API Error"),
            // Typed while the session was busy.
            (rec("attachment", "x", "p", "\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"origin\":{\"kind\":\"human\"},\"prompt\":\"also\"}"), "user : also"),
            (rec("attachment", "x", "p", "\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"isMeta\":true,\"origin\":{\"kind\":\"peer\",\"name\":\"o\",\"body\":\"b\"},\"prompt\":\"long b\"}"), "peer o: b"),
        ] {
            assert_eq!(lines(&s), [want], "{s}");
        }
        for s in [
            user("\"isMeta\":true,", "Base directory for this skill"),
            user("\"origin\":{\"kind\":\"task-notification\"},", "<task-notification>x"),
            user("", "<local-command-stdout>x</local-command-stdout>"),
            user("", "<bash-stdout>x</bash-stdout>"),
            user("", "<system-reminder>only this</system-reminder>"),
            user("\"isCompactSummary\":true,", "This session is being continued"),
            user("\"isSidechain\":true,", "for a subagent"),
            rec("attachment", "x", "p", "\"attachment\":{\"type\":\"skill_listing\",\"content\":\"c\"}"),
            rec("attachment", "x", "p", "\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"task-notification\",\"prompt\":\"x\"}"),
            rec("attachment", "x", "p", "\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"origin\":{\"kind\":\"auto-continuation\"},\"prompt\":\"x\"}"),
            rec("system", "x", "p", "\"subtype\":\"local_command\",\"content\":\"<local-command-stdout>x</local-command-stdout>\""),
            rec("assistant", "x", "p", "\"message\":{\"model\":\"<synthetic>\",\"content\":[{\"type\":\"text\",\"text\":\"No response requested.\"}]}"),
            rec("later-kind", "x", "p", "\"message\":{\"content\":\"x\"}"),
            rec("user", "x", "p", "\"message\":7"),
            "\"uuid\": not json\n".into(),
        ] {
            assert!(lines(&s).is_empty(), "{s}");
        }
    }

    #[test]
    fn a_subagents_conversation_has_the_task_from_its_parent() {
        let side = |kind: &str, id: &str, rest: &str| rec(kind, id, "p", &format!("\"isSidechain\":true,\"agentId\":\"a1\",{rest}"));
        let queued = |origin: &str, text: &str| side("attachment", "q", &format!("\"attachment\":{{\"type\":\"queued_command\",\"isMeta\":true,\"origin\":{{\"kind\":\"{origin}\"}},\"prompt\":\"{text}\"}}"));
        let s = [
            // Copied in from the session, as background.
            queued("unclassified", "what the owner said"),
            side("user", "u1", "\"message\":{\"content\":\"count the files\"}"),
            side("assistant", "a1", "\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":\"x\"},{\"type\":\"text\",\"text\":\"Counting.\"},{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]}"),
            side("user", "r1", "\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"output\"}]}"),
            side("user", "c1", "\"isMeta\":true,\"origin\":{\"kind\":\"coordinator\"},\"message\":{\"content\":\"The coordinator sent a message while you were working:\\nalso the hidden ones\\n\\nAddress this before completing your current task.\"}"),
            queued("coordinator", "and the links"),
            side("user", "m1", "\"isMeta\":true,\"message\":{\"content\":\"a reminder\"}"),
            side("user", "h1", "\"isMeta\":true,\"origin\":{\"kind\":\"human\"},\"message\":{\"content\":\"The user sent a new message while you were working:\\nstop there\\n\\nThis is how Claude Code surfaces messages the user sends mid-turn, and so on.\"}"),
            queued("human", "how is it going"),
            side("attachment", "p1", "\"attachment\":{\"type\":\"queued_command\",\"isMeta\":true,\"origin\":{\"kind\":\"peer\",\"name\":\"helper\",\"body\":\"found two\"},\"prompt\":\"<agent-message>found two\"}"),
            // Not of a subagent.
            typed("u9", "p", "to the session"),
        ]
        .concat();
        let said: Vec<String> = messages(s.as_bytes(), false, true).iter().map(|m| format!("{} {}: {}", m.role.word(), m.from, m.text)).collect();
        assert_eq!(said, ["peer parent: count the files", "assistant : Counting.", "tool Bash: ls", "peer parent: also the hidden ones", "peer parent: and the links", "user : stop there", "user : how is it going", "peer helper: found two"]);
        // The session's own reading has none of it.
        assert_eq!(lines(&s), ["user : to the session"]);
    }

    #[test]
    fn a_skills_task_is_shown_though_it_is_marked_as_hidden() {
        let meta = |id: &str, text: &str| rec("user", id, "p", &format!("\"isSidechain\":true,\"isMeta\":true,\"message\":{{\"content\":\"{text}\"}}"));
        let s = [meta("u1", "review the page"), meta("m1", "a reminder")].concat();
        let said = |torn| messages(s.as_bytes(), torn, true).iter().map(|m| format!("{} {}: {}", m.role.word(), m.from, m.text)).collect::<Vec<_>>();
        assert_eq!(said(false), ["peer parent: review the page"]);
        // Where the start was not read, the first one there is only a reminder.
        assert!(said(true).is_empty());
        assert!(lines(&s.replace("\"isSidechain\":true,", "")).is_empty(), "a session's own");
    }

    #[test]
    fn going_back_drops_what_was_said_after() {
        let one = "{\"type\":\"text\",\"text\":\"one\"}";
        let s = [typed("u1", "", "first"), says("a1", "u1", one), typed("u2", "a1", "second"), says("a2", "u2", one), typed("u3", "a2", "third"), typed("u4", "a1", "instead")].concat();
        assert_eq!(lines(&s), ["user : first", "assistant : one", "user : instead"]);
        // With a record in between that says nothing.
        let between = [typed("u1", "", "first"), says("a1", "u1", one), typed("u2", "a1", "second"), rec("attachment", "x", "a1", "\"attachment\":{\"type\":\"date\"}"), typed("u3", "x", "instead")].concat();
        assert_eq!(lines(&between), ["user : first", "assistant : one", "user : instead"]);
        // With a command, which follows a hidden note.
        let caveat = rec("user", "x", "a1", "\"isMeta\":true,\"message\":{\"content\":\"<local-command-caveat>c</local-command-caveat>\"}");
        let slash = [typed("u1", "", "first"), says("a1", "u1", one), typed("u2", "a1", "second"), says("a2", "u2", one), caveat, typed("u3", "x", "<command-name>/model</command-name>")].concat();
        assert_eq!(lines(&slash), ["user : first", "assistant : one", "user : /model"]);
        // To one that was typed during a turn, which itself takes nothing back.
        let queued = |id: &str, p: &str| rec("attachment", id, p, "\"attachment\":{\"type\":\"queued_command\",\"commandMode\":\"prompt\",\"origin\":{\"kind\":\"human\"},\"prompt\":\"also\"}");
        let s = [typed("u1", "", "first"), says("a1", "u1", one), queued("q1", "a1"), queued("q2", "a1")].concat();
        assert_eq!(lines(&s).len(), 4);
        assert_eq!(lines(&(s + &typed("u2", "a1", "instead"))), ["user : first", "assistant : one", "user : instead"]);
        // To a point before what was read: nothing read before it still holds. Not when the file is whole.
        let far = ["torn\n".to_string(), says("a5", "a4", one), typed("u6", "a5", "old"), typed("u7", "a0", "instead"), says("a7", "u7", one)].concat();
        let ids = |torn| messages(far.as_bytes(), torn, false).into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!((ids(true), ids(false).len()), (vec!["u7".to_string(), "a7".to_string()], 4));
        // To the start: only when the file says that it was a rewind.
        let mark = "{\"type\":\"last-prompt\",\"explicit\":true,\"leafUuid\":\"00000000-0000-0000-0000-000000000000\"}\n";
        let start = |mark: &str| [typed("u1", "", "first").as_str(), &says("a1", "u1", one), mark, &typed("u2", "", "instead")].concat();
        assert_eq!(lines(&start(mark)), ["user : instead"]);
        assert_eq!(lines(&start("")).len(), 3);
        // Records that name each other.
        let circle = [rec("system", "x", "y", "\"subtype\":\"s\""), rec("system", "y", "x", "\"subtype\":\"s\""), typed("u1", "x", "hi")].concat();
        assert_eq!(lines(&circle), ["user : hi"]);
    }

    #[test]
    fn a_reply_that_is_written_twice_is_said_once() {
        let reply = |id: &str| rec("assistant", id, "p", "\"message\":{\"id\":\"msg_1\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}");
        assert_eq!(messages([reply("a"), reply("b")].concat().as_bytes(), false, false).iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a"]);
        // Taken back and then said again.
        let s = [typed("u1", "r", "x"), reply("a"), typed("u2", "r", "y"), reply("b")].concat();
        assert_eq!(lines(&s), ["user : y", "assistant : done"]);
    }

    #[test]
    fn a_torn_line_at_either_end_is_left_out() {
        let s = [typed("u1", "", "one"), typed("u2", "u1", "two")].concat();
        let m = |s: &[u8], torn| messages(s, torn, false).into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(m(&s.as_bytes()[5..], true), ["u2"]);
        assert_eq!(m(&s.as_bytes()[..s.len() - 9], false), ["u1"]);
    }

    #[test]
    fn picks_the_newest_or_what_is_new() {
        let all = |n: usize| (0..n).map(|i| Message { id: i.to_string(), at: String::new(), role: Role::User, from: String::new(), text: String::new(), cut: false }).collect::<Vec<_>>();
        let got = |n, after, limit, whole| pick(all(n), after, limit, whole).map(|c| (c.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>().join(","), c.more, c.reset));
        let is = |ids: &str, more, reset| Some((ids.to_string(), more, reset));
        assert_eq!(got(5, None, 2, true), is("3,4", true, false));
        assert_eq!(got(2, None, 2, true), is("0,1", false, false));
        assert_eq!(got(2, None, 2, false), None, "may be more");
        assert_eq!(got(5, Some("2"), 9, false), is("3,4", false, false));
        assert_eq!(got(5, Some("4"), 9, true), is("", false, false));
        // Too much is new, or the message is gone.
        assert_eq!(got(5, Some("0"), 2, true), is("3,4", true, true));
        assert_eq!(got(5, Some("x"), 9, false), None);
        assert_eq!(got(5, Some("x"), 9, true), is("0,1,2,3,4", true, true));
    }

    #[test]
    fn long_text_is_cut_and_says_so() {
        let m = messages(typed("u1", "", &"é".repeat(TEXT_MAX + 1)).as_bytes(), false, false);
        assert!(m[0].cut && m[0].text.chars().count() == TEXT_MAX);
    }
}
