//! Live Claude sessions: the session file, what needs the owner, and what the owner has seen.
//!
//! Only the keys listed in [`Session`] are read; nothing from a transcript is ever touched here (chat.rs does that).

use crate::card::Card;
use crate::config::Machine;
use crate::report::Report;
use crate::wait;
use std::path::{Path, PathBuf};

/// The keys pud reads from `~/.claude/sessions/<pid>.json`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Session {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    pub name: String,
    /// Raw: `busy`, `idle`, `waiting`, `shell` (idle with a background shell, since about Claude Code 2.1.357), or whatever a newer Claude writes.
    pub status: String,
    /// Milliseconds since the epoch.
    pub status_updated_at: u64,
    /// `session:@window.%pane`, empty when not in tmux.
    pub tmux: String,
    /// Which harness runs it (`claude`, `claudejail`, `pi-run`, `opencode`…); empty reads as claude.
    pub harness: String,
    /// The agent it runs: `@pud_agent` from `pud start --agent`, or a pi-run run's agent.
    pub agent: String,
    /// The pid namespace inode from `pidDomain` (`…pid:[<inode>]`).
    pub pid_ns: Option<u64>,
    /// For a claudejail session, the file's own pid, inside its namespace; `pid` is then the host's.
    pub ns_pid: Option<u32>,
    /// The background shell under a session whose turn is done: "background shell: <command>".
    pub why: String,
    /// What it last said of itself with `pud report`.
    pub report: Option<Report>,
    /// What it last put up with `pud card`.
    pub card: Option<Card>,
}

/// What a session needs from the owner. Declaration order is the sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    Waiting,
    /// Went idle after the owner last looked.
    Done,
    /// Its turn is done while a background shell still runs: nobody works, and it may go on by itself when
    /// the shell ends.
    Shell,
    Busy,
    /// A harness with no status pud can read.
    Unknown,
    /// Idle and already seen.
    Idle,
}

impl Attention {
    pub fn word(self) -> &'static str {
        match self {
            Attention::Waiting => "waiting",
            Attention::Done => "done",
            Attention::Shell => "shell",
            Attention::Busy => "busy",
            Attention::Unknown => "unknown",
            Attention::Idle => "idle",
        }
    }
}

impl Session {
    /// `seen` is the `statusUpdatedAt` the owner last looked at, if ever.
    pub fn attention(&self, seen: Option<u64>) -> Attention {
        match self.word() {
            "waiting" => Attention::Waiting,
            "shell" => Attention::Shell,
            "idle" if seen.is_some_and(|s| s >= self.status_updated_at) => Attention::Idle,
            "idle" => Attention::Done,
            "unknown" => Attention::Unknown,
            _ => Attention::Busy,
        }
    }

    /// The status, with `shell` also where an older Claude Code writes idle while a background shell runs.
    pub fn word(&self) -> &str {
        if self.status == "idle" && !self.why.is_empty() { "shell" } else { &self.status }
    }

    pub fn harness_word(&self) -> &str {
        if self.harness.is_empty() { "claude" } else { &self.harness }
    }

    /// What to call it in a few words, as `find` takes it: its name, its tmux session, or the start
    /// of its id; else its harness and directory.
    pub fn short(&self) -> String {
        let tmux = self.tmux.split(':').next().unwrap_or("");
        if !self.name.is_empty() {
            self.name.clone()
        } else if !tmux.is_empty() {
            tmux.to_string()
        } else if !self.session_id.is_empty() {
            self.session_id.chars().take(8).collect()
        } else {
            format!("{} in {}", self.harness_word(), self.repo())
        }
    }

    /// The last path component of the directory.
    pub fn repo(&self) -> &str {
        self.cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("")
    }

    /// Reads one session file's text. Refuses a file without a pid.
    pub fn parse(text: &str) -> Result<Session, String> {
        let Json::Obj(fields) = Json::parse(text)? else { return Err("session file is not an object".into()) };
        Session::from_fields(fields)
    }

    /// The keys of one JSON object: a session file, or a row of `pud ls --json`.
    pub(crate) fn from_fields(fields: Vec<(String, Json)>) -> Result<Session, String> {
        let mut s = Session::default();
        let mut pid = false;
        for (k, v) in fields {
            match (k.as_str(), v) {
                ("pid", Json::Num(n)) => {
                    s.pid = n.parse().map_err(|_| "bad pid".to_string())?;
                    pid = true;
                }
                ("sessionId", Json::Str(v)) => s.session_id = v,
                ("cwd", Json::Str(v)) => s.cwd = v,
                ("name", Json::Str(v)) => s.name = v,
                ("status", Json::Str(v)) => s.status = v,
                ("statusUpdatedAt", Json::Num(n)) => s.status_updated_at = n.parse().unwrap_or(0),
                ("tmux", Json::Str(v)) => s.tmux = v,
                ("pidDomain", Json::Str(v)) => s.pid_ns = crate::harness::domain_inode(&v),
                _ => {}
            }
        }
        s.harness = "claude".into();
        if pid { Ok(s) } else { Err("session file has no pid".into()) }
    }
}

/// The sessions in `all` (machine name, session) that `query` names: the Claude session name,
/// the tmux session name, or a prefix of the session id, each also as `machine:name`.
pub fn find<'a>(all: &'a [(String, Session)], query: &str) -> Vec<&'a (String, Session)> {
    if query.is_empty() {
        return vec![];
    }
    // A whole id first, and one shaped like Claude's never as a name: a session can be named like another's id.
    let exact = on_machine(all, query, |s, q| s.session_id == q);
    if !exact.is_empty() || uuid(query) {
        return exact;
    }
    on_machine(all, query, |s, q| s.name == q || (!s.tmux.is_empty() && s.tmux.split(':').next() == Some(q)) || s.session_id.starts_with(q))
}

fn uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The sessions `named` accepts for `query`. Read as `machine:name` first, so that what a refusal lists always
/// leads to that session; else whole, as a Claude name may have a colon itself.
pub fn on_machine<'a>(all: &'a [(String, Session)], query: &str, named: impl Fn(&Session, &str) -> bool) -> Vec<&'a (String, Session)> {
    let rest = |m: &str| query.strip_prefix(m)?.strip_prefix(':').filter(|r| !r.is_empty());
    let hits: Vec<_> = all.iter().filter(|(m, s)| rest(m).is_some_and(|r| named(s, r))).collect();
    if hits.is_empty() { all.iter().filter(|(_, s)| named(s, query)).collect() } else { hits }
}

/// The one session in `hits`, or the refusal: never a guess among several. `machines` are the config's.
pub fn only<'a>(hits: &[&'a (String, Session)], query: &str, machines: &[Machine]) -> Result<&'a (String, Session), String> {
    match hits {
        [] => match query.split_once(':') {
            Some((name, _)) if !machines.iter().any(|m| m.name == name) => {
                Err(format!("no session matches {query}: no machine {name} in the config; names are in pud status"))
            }
            _ => Err(format!("no session matches {query}; names are in pud ls")),
        },
        [one] => Ok(one),
        many => {
            let names: Vec<String> = many.iter().map(|(m, s)| wait::label(m, s)).collect();
            let same = names.iter().enumerate().any(|(i, n)| names[..i].contains(n));
            let fix = if same { "the start of a sessionId from pud ls --json" } else { "one of these names" };
            Err(format!("{query} matches {}; use {fix}", names.join(", ")))
        }
    }
}

/// "2 waiting, 1 done" for the sessions that need the owner, `-` when none do.
pub fn rollup(attn: &[Attention]) -> String {
    let n = |a| attn.iter().filter(|&&x| x == a).count();
    let parts: Vec<String> = [Attention::Waiting, Attention::Done]
        .into_iter()
        .filter(|&a| n(a) > 0)
        .map(|a| format!("{} {}", n(a), a.word()))
        .collect();
    if parts.is_empty() { "-".into() } else { parts.join(", ") }
}

/// `5s`, `12m`, `3h`, `2d`.
pub fn age(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- seen marks, kept on the laptop only ----

/// `$XDG_STATE_HOME/pud/seen`, else `~/.local/state/pud/seen`.
pub fn seen_path() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => crate::config::home().join(".local/state"),
    }
    .join("pud/seen")
}

/// Session id to the `statusUpdatedAt` last seen. A missing file is an empty list.
pub fn load_seen(path: &Path) -> Vec<(String, u64)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (id, at) = l.split_once(' ')?;
            Some((id.to_string(), at.trim().parse().ok()?))
        })
        .collect()
}

pub fn seen_at(seen: &[(String, u64)], id: &str) -> Option<u64> {
    seen.iter().find(|(i, _)| i == id).map(|(_, at)| *at)
}

/// Records that the owner has looked at `s` in its current state.
pub fn mark_seen(path: &Path, s: &Session) -> Result<(), String> {
    if s.session_id.is_empty() || s.session_id.contains(char::is_whitespace) {
        return Err("session has no usable id".into());
    }
    let mut seen = load_seen(path);
    seen.retain(|(i, _)| i != &s.session_id);
    seen.push((s.session_id.clone(), s.status_updated_at));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    let text: String = seen.iter().map(|(i, at)| format!("{i} {at}\n")).collect();
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// `s` as a JSON string, quotes included.
pub fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out += "\\\"",
            '\\' => out += "\\\\",
            '\n' => out += "\\n",
            '\t' => out += "\\t",
            c if (c as u32) < 0x20 => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

// ---- a small JSON reader: enough for one session file ----

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// The number as written.
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl Json {
    pub(crate) fn parse(text: &str) -> Result<Json, String> {
        let mut r = Reader { b: text.as_bytes(), i: 0 };
        let v = r.value(0)?;
        r.ws();
        if r.i != r.b.len() {
            return Err("trailing text after JSON".into());
        }
        Ok(v)
    }
}

impl Reader<'_> {
    fn ws(&mut self) {
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        self.ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("bad JSON: expected '{}' at {}", c as char, self.i))
        }
    }

    fn lit(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(format!("bad JSON at {}", self.i))
        }
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > 32 {
            return Err("JSON nested too deep".into());
        }
        self.ws();
        match self.b.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut out = vec![];
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(out));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.eat(b':')?;
                    out.push((k, self.value(depth + 1)?));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(out));
                        }
                        _ => return Err(format!("bad JSON: expected ',' or '}}' at {}", self.i)),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut out = vec![];
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(out));
                }
                loop {
                    out.push(self.value(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(out));
                        }
                        _ => return Err(format!("bad JSON: expected ',' or ']' at {}", self.i)),
                    }
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'n') => self.lit("null", Json::Null),
            Some(c) if c.is_ascii_digit() || *c == b'-' => {
                let start = self.i;
                while self.b.get(self.i).is_some_and(|c| c.is_ascii_digit() || b"+-.eE".contains(c)) {
                    self.i += 1;
                }
                Ok(Json::Num(String::from_utf8_lossy(&self.b[start..self.i]).into_owned()))
            }
            _ => Err(format!("bad JSON at {}", self.i)),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let mut out: Vec<u8> = vec![];
        loop {
            let c = *self.b.get(self.i).ok_or("bad JSON: unterminated string")?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| "bad JSON: not UTF-8".into()),
                b'\\' => {
                    let e = *self.b.get(self.i).ok_or("bad JSON: unterminated string")?;
                    self.i += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) && self.b[self.i..].starts_with(b"\\u") {
                                let next = self.i;
                                self.i += 2;
                                match self.hex4()? {
                                    lo @ 0xDC00..0xE000 => cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00),
                                    // Not its other half: read again as a character of its own.
                                    _ => self.i = next,
                                }
                            }
                            char::from_u32(cp).unwrap_or('\u{fffd}')
                        }
                        other => other as char,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.b.get(self.i..self.i + 4).ok_or("bad JSON: short \\u escape")?;
        self.i += 4;
        u32::from_str_radix(&String::from_utf8_lossy(h), 16).map_err(|_| "bad JSON: bad \\u escape".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn sess(id: &str, name: &str, tmux: &str) -> (String, Session) {
        ("m".into(), Session { session_id: id.into(), name: name.into(), tmux: tmux.into(), ..Default::default() })
    }

    /// The shape Claude writes, with invented values.
    const FILE: &str = r#"{"pid":4242,"sessionId":"0b9f1c1e-aaaa-bbbb-cccc-1234567890ab","cwd":"/home/x/r/demo","startedAt":1780000000000,"procStart":"123","version":"2.1.0","peerProtocol":1,"peerFeatures":["a","b"],"kind":"interactive","entrypoint":"cli","asksForConvertedSkills":true,"tmux":"pud-demo-1:@3.%7","messagingSocketPath":"/tmp/x.sock","name":"fix \"the\" bug é","nameSource":"user","nameSince":1780000000001,"status":"waiting","updatedAt":1780000009999,"statusUpdatedAt":1780000005000}"#;

    #[test]
    fn half_a_surrogate_pair_is_no_character_and_spares_what_follows() {
        for (json, text) in [("\\ud83d\\ude00", "\u{1f600}"), ("\\ud83d\\u0041", "\u{fffd}A"), ("\\ud83d\\ud83d\\ude00", "\u{fffd}\u{1f600}"), ("\\ude00x", "\u{fffd}x"), ("\\ud83d", "\u{fffd}")] {
            assert_eq!(Json::parse(&format!("\"{json}\"")), Ok(Json::Str(text.into())), "{json}");
        }
        assert!(Json::parse("\"\\ud83d\\u00\"").is_err());
    }

    #[test]
    fn reads_the_keys_it_needs() {
        let s = Session::parse(FILE).unwrap();
        assert_eq!(s.pid, 4242);
        assert_eq!(s.session_id, "0b9f1c1e-aaaa-bbbb-cccc-1234567890ab");
        assert_eq!(s.cwd, "/home/x/r/demo");
        assert_eq!(s.name, "fix \"the\" bug \u{e9}");
        assert_eq!(s.status, "waiting");
        assert_eq!(s.status_updated_at, 1780000005000);
        assert_eq!(s.tmux, "pud-demo-1:@3.%7");
        assert_eq!(s.repo(), "demo");
    }

    #[test]
    fn missing_keys_are_empty_and_no_pid_is_refused() {
        let s = Session::parse(r#"{"pid":1,"cwd":"/","extra":{"a":[1,2,{"b":null}]}}"#).unwrap();
        assert_eq!((s.name.as_str(), s.tmux.as_str(), s.status_updated_at), ("", "", 0));
        assert!(Session::parse(r#"{"cwd":"/"}"#).is_err());
        assert!(Session::parse("{\"pid\":1").is_err());
        assert!(Session::parse("[1]").is_err());
        assert!(Session::parse(r#"{"pid":1} x"#).is_err());
    }

    #[test]
    fn surrogate_pairs_decode() {
        let s = Session::parse(r#"{"pid":1,"name":"😀"}"#).unwrap();
        assert_eq!(s.name, "\u{1F600}");
    }

    fn with(status: &str, at: u64) -> Session {
        Session { status: status.into(), status_updated_at: at, ..Session::default() }
    }

    #[test]
    fn idle_is_done_until_seen() {
        assert_eq!(with("idle", 10).attention(None), Attention::Done);
        assert_eq!(with("idle", 10).attention(Some(9)), Attention::Done);
        assert_eq!(with("idle", 10).attention(Some(10)), Attention::Idle);
        assert_eq!(with("waiting", 10).attention(Some(99)), Attention::Waiting);
        assert_eq!(with("busy", 10).attention(Some(99)), Attention::Busy);
        let shell = Session { why: "background shell: sleep 9".into(), ..with("idle", 10) };
        assert_eq!((shell.attention(None), shell.attention(Some(10))), (Attention::Shell, Attention::Shell));
        assert_eq!(with("shell", 10).attention(None), Attention::Shell);
    }

    #[test]
    fn sorts_waiting_done_busy_idle() {
        let mut v = vec![Attention::Idle, Attention::Unknown, Attention::Busy, Attention::Shell, Attention::Done, Attention::Waiting];
        v.sort();
        assert_eq!(v, [Attention::Waiting, Attention::Done, Attention::Shell, Attention::Busy, Attention::Unknown, Attention::Idle]);
    }

    #[test]
    fn rolls_up_what_needs_the_owner() {
        use Attention::*;
        assert_eq!(rollup(&[Waiting, Busy, Waiting, Done, Idle]), "2 waiting, 1 done");
        assert_eq!(rollup(&[Busy, Idle]), "-");
        assert_eq!(rollup(&[]), "-");
    }

    #[test]
    fn ages_read_short() {
        assert_eq!([age(5_000), age(120_000), age(7_200_000), age(172_800_000)], ["5s", "2m", "2h", "2d"]);
    }

    #[test]
    fn marking_seen_turns_done_into_idle() {
        let dir = Scratch::new("seen");
        let path = dir.join("state/pud/seen");
        assert!(load_seen(&path).is_empty());
        let mut s = Session { session_id: "abc".into(), ..with("idle", 100) };
        let a = |s: &Session| s.attention(seen_at(&load_seen(&path), &s.session_id));
        assert_eq!(a(&s), Attention::Done);
        mark_seen(&path, &s).unwrap();
        assert_eq!(a(&s), Attention::Idle);
        s.status_updated_at = 200;
        assert_eq!(a(&s), Attention::Done);
        mark_seen(&path, &s).unwrap();
        assert_eq!(load_seen(&path), [("abc".to_string(), 200)]);
    }

    #[test]
    fn finds_by_name_tmux_session_or_id_prefix() {
        let all = vec![sess("abc123", "fix-ls", "pud-fix:@1.%2"), sess("abd999", "other", "main:@1.%5"), sess("zzz", "", "")];
        assert_eq!(find(&all, "fix-ls").len(), 1);
        assert_eq!(find(&all, "main").len(), 1);
        assert_eq!(find(&all, "abc").len(), 1);
        assert_eq!(find(&all, "ab").len(), 2);
        assert!(find(&all, "nope").is_empty());
        assert!(find(&all, "").is_empty());
        // One named like another's id: never it for that id, also when the other has ended.
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let all = vec![sess("abc123", "fix", ""), sess("def", "abc123", ""), sess(id, "", ""), sess("ghi", id, "")];
        let ids = |all: &[(String, Session)], q: &str| find(all, q).iter().map(|(_, s)| s.session_id.clone()).collect::<Vec<_>>();
        assert_eq!((ids(&all, "abc123"), ids(&all, id)), (vec!["abc123".to_string()], vec![id.to_string()]));
        assert!(ids(&all[3..], id).is_empty());
    }

    #[test]
    fn a_name_on_two_machines_needs_the_machine() {
        let on = |m: &str, id: &str, name: &str, tmux: &str| (m.to_string(), sess(id, name, tmux).1);
        let all = [
            on("laptop", "aaa", "", "pud-app-1:@1.%2"),
            on("mini", "bbb", "app", "pud-app-1:@1.%2"),
            on("mini", "ccc", "fix: colon", ""),
            on("mini", "ddd", "laptop:aaa", ""),
        ];
        let machines = crate::config::parse("[[machine]]\nname = \"laptop\"\n[[machine]]\nname = \"mini\"\nssh = \"s\"\n[[machine]]\nname = \"desk\"\nssh = \"d\"\n").unwrap().machines;
        let id = |q: &str| only(&find(&all, q), q, &machines).map(|(_, s)| s.session_id.as_str());
        assert_eq!(id("pud-app-1").unwrap_err(), "pud-app-1 matches laptop:aaa, mini:app; use one of these names");
        // The machine first, also where another session is called just that.
        assert_eq!([id("laptop:pud-app-1"), id("laptop:aaa"), id("mini:laptop:aaa")], [Ok("aaa"), Ok("aaa"), Ok("ddd")]);
        assert_eq!([id("mini:pud-app-1"), id("mini:app"), id("mini:bb")], [Ok("bbb"), Ok("bbb"), Ok("bbb")]);
        assert_eq!([id("app"), id("fix: colon")], [Ok("bbb"), Ok("ccc")]);
        assert_eq!(id("nope:app").unwrap_err(), "no session matches nope:app: no machine nope in the config; names are in pud status");
        for q in ["desk:app", "mini:", "laptop:app"] {
            assert_eq!(id(q).unwrap_err(), format!("no session matches {q}; names are in pud ls"));
        }
    }
}
