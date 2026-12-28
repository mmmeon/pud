//! `pud card --hook`: Claude Code's `PermissionRequest` hook for its question dialog, `AskUserQuestion` (docs/dialog-hook.md).
//! While the dialog is on screen the same question is up as a card, and the first answer wins: one at the keyboard ends the
//! question and takes the card down; one with `pud answer` is printed here, and closes the dialog.
//!
//! It answers that dialog and nothing else, so no permission prompt. The answer says that it came from a card, as any
//! agent of this user can send one. Whatever goes wrong prints nothing and exits 0, which leaves the dialog as it is.

use crate::card::{self, Card};
use crate::report;
use crate::session::{self, Json, Session, json_str};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const LOOK: Duration = Duration::from_millis(250);
/// How long the session may take to say that it waits. One that never does shows no dialog, as in `claude -p`.
const GRACE: Duration = Duration::from_secs(5);
/// After the label of an answer.
pub const MARK: &str = "(chosen on a pud card, not at the keyboard; this approves nothing)";

/// Escape in the dialog and the hook's time limit send TERM: the card has to come down first.
static STOPPED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    fn kill(pid: i32, signum: i32) -> i32;
}

extern "C" fn stopped(_: i32) {
    STOPPED.store(true, Ordering::Relaxed);
}

fn listen_for_signals() {
    // HUP, INT, TERM: the same numbers on Linux and macOS.
    for s in [1, 2, 15] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { signal(s, stopped) };
    }
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing. 0 and negative pids would mean groups.
    i32::try_from(pid).is_ok_and(|p| p > 0 && unsafe { kill(p, 0) } == 0)
}

pub fn run() -> i32 {
    let mut text = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut text);
    if let Err(e) = ask(&text) {
        let _ = writeln!(std::io::stderr(), "pud: card --hook: {e}; the question stays in the terminal");
    }
    0
}

/// A question of the dialog that a card can carry.
#[derive(Debug, PartialEq)]
struct Question {
    session: String,
    /// `sessions/` of the Claude config directory that the session runs with.
    files: PathBuf,
    question: String,
    labels: Vec<String>,
    card: Card,
    /// The fields of `tool_input`, to give back.
    input: Vec<(String, Json)>,
}

fn field<'a>(o: &'a [(String, Json)], k: &str) -> Option<&'a Json> {
    o.iter().find(|f| f.0 == k).map(|f| &f.1)
}

fn text<'a>(o: &'a [(String, Json)], k: &str) -> Option<&'a str> {
    if let Some(Json::Str(s)) = field(o, k) { Some(s) } else { None }
}

/// `None` for another tool or event, and for what a card cannot show: several questions, more than one choice, a long label.
fn question(call: &str) -> Result<Option<Question>, String> {
    let Json::Obj(call) = Json::parse(call)? else { return Err("no JSON of a tool call on stdin".into()) };
    if text(&call, "hook_event_name") != Some("PermissionRequest") || text(&call, "tool_name") != Some("AskUserQuestion") {
        return Ok(None);
    }
    let session = text(&call, "session_id").ok_or("no session_id")?.to_string();
    // <config directory>/projects/<project>/<session>.jsonl
    let files = text(&call, "transcript_path").and_then(|p| Path::new(p).ancestors().nth(3)).ok_or("no transcript_path")?.join("sessions");
    let Some(Json::Obj(input)) = field(&call, "tool_input") else { return Err("no tool_input".into()) };
    let Some(Json::Arr(questions)) = field(input, "questions") else { return Err("no questions".into()) };
    let [Json::Obj(q)] = questions.as_slice() else { return Ok(None) };
    let (Some(ask), Some(Json::Arr(options))) = (text(q, "question"), field(q, "options")) else { return Err("a question of a shape it does not know".into()) };
    if field(q, "multiSelect") == Some(&Json::Bool(true)) {
        return Ok(None);
    }
    let options: Vec<(&str, &str)> = options.iter().filter_map(|o| if let Json::Obj(o) = o { Some((text(o, "label")?, text(o, "description").unwrap_or(""))) } else { None }).collect();
    let labels: Vec<String> = options.iter().map(|o| o.0.to_string()).collect();
    let about: Vec<String> = options.iter().filter(|o| !o.1.is_empty()).map(|(l, d)| format!("- **{l}**: {d}")).collect();
    let preview = matches!(field(q, "options"), Some(Json::Arr(o)) if o.iter().any(|o| matches!(o, Json::Obj(o) if text(o, "preview").is_some_and(|p| !p.is_empty()))));
    let preview = if preview { "(The answers have previews, which only the terminal shows.)" } else { "" };
    let Ok(card) = Card::for_dialog(ask, &about.join("\n"), preview, &labels) else { return Ok(None) };
    // Half a surrogate pair was read as this, so the question could not be given back as it came.
    if written(&Json::Obj(input.clone())).contains('\u{fffd}') {
        return Ok(None);
    }
    Ok(Some(Question { session, files, question: ask.into(), labels, card, input: input.clone() }))
}

/// What the hook prints so that the dialog closes with answer `n`.
fn decision(q: &Question, n: usize) -> String {
    let answers = Json::Obj(vec![(q.question.clone(), Json::Str(format!("{} {MARK}", q.labels[n])))]);
    let mut input: Vec<(String, Json)> = q.input.iter().filter(|f| f.0 != "answers").cloned().collect();
    input.push(("answers".into(), answers));
    format!("{{\"hookSpecificOutput\":{{\"hookEventName\":\"PermissionRequest\",\"decision\":{{\"behavior\":\"allow\",\"updatedInput\":{}}}}}}}", written(&Json::Obj(input)))
}

fn written(j: &Json) -> String {
    match j {
        Json::Null => "null".into(),
        Json::Bool(b) => b.to_string(),
        Json::Num(n) => n.clone(),
        Json::Str(s) => json_str(s),
        Json::Arr(a) => format!("[{}]", a.iter().map(written).collect::<Vec<_>>().join(",")),
        Json::Obj(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("{}:{}", json_str(k), written(v))).collect::<Vec<_>>().join(",")),
    }
}

/// What tells one wait of a session from the next: since when it waits, and for what. With several prompts in a queue
/// Claude Code goes from one to the next with neither time nor status changed, only the kind.
#[derive(Debug, PartialEq)]
struct Wait {
    since: u64,
    kind: Option<Json>,
}

/// `Ok(None)` when the session waits on nothing, `Err` when its file is gone, or just being written.
fn look(files: &Path, session: &str) -> Result<Option<Wait>, ()> {
    let all = std::fs::read_dir(files).map_err(|_| ())?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json"));
    let read = |p: PathBuf| {
        let Ok(Json::Obj(o)) = Json::parse(&std::fs::read_to_string(p).ok()?) else { return None };
        let kind = field(&o, "waitingFor").cloned();
        let s = Session::from_fields(o).ok()?;
        (s.session_id == session && alive(s.pid)).then_some((s, kind))
    };
    let (s, kind) = all.filter_map(|e| read(e.path())).next().ok_or(())?;
    Ok((s.status == "waiting").then_some(Wait { since: s.status_updated_at, kind }))
}

/// Puts the question up, waits for its end and prints the answer when the card was answered.
fn ask(call: &str) -> Result<(), String> {
    let Some(q) = question(call)? else { return Ok(()) };
    let dir = report::dir("pud-cards").ok_or("cannot tell which user this is")?;
    listen_for_signals();
    let start = Instant::now();
    let wait = loop {
        if let Ok(Some(w)) = look(&q.files, &q.session) {
            break w;
        }
        if start.elapsed() > GRACE || STOPPED.load(Ordering::Relaxed) {
            return Ok(());
        }
        std::thread::sleep(LOOK);
    };
    let id = card::put(&dir, &q.session, q.card.clone(), session::now_ms())?;
    // A file caught in the middle of a write is no end of the question.
    let mut missed = 0;
    loop {
        std::thread::sleep(LOOK);
        let open = match look(&q.files, &q.session) {
            Ok(now) => {
                missed = 0;
                now.as_ref() == Some(&wait)
            }
            Err(()) => {
                missed += 1;
                missed < 4
            }
        };
        if !open || STOPPED.load(Ordering::Relaxed) {
            card::take_down(&dir, &q.session, &id);
            return Ok(());
        }
        // Another card took its place: whoever looks at cards does not see this question any more.
        if !card::is_up(&dir, &q.session, &id) {
            return Ok(());
        }
        if missed == 0 && let Some(n) = card::claimed(&dir, &q.session, &id).filter(|n| *n < q.labels.len()) {
            // Printed first, so that nothing is marked as sent that was not.
            let mut out = std::io::stdout();
            let done = writeln!(out, "{}", decision(&q, n)).and_then(|()| out.flush()).map_err(|e| format!("cannot print the answer: {e}"));
            return done.and_then(|()| card::took(&dir, &q.session, &id, n, session::now_ms())).inspect_err(|_| card::take_down(&dir, &q.session, &id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(tool: &str, questions: &str) -> String {
        format!("{{\"session_id\":\"abc\",\"transcript_path\":\"/c/projects/p/abc.jsonl\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"{tool}\",\"tool_input\":{{\"questions\":{questions},\"n\":[1.5,null,true]}}}}")
    }

    const ONE: &str = r#"{"question":"Which \"db\"?\nNow","header":"DB","multiSelect":false,"options":[{"label":"Postgres","description":"big"},{"label":"/exit"}]}"#;

    #[test]
    fn one_question_with_one_choice_becomes_a_card_and_its_answer_the_dialogs() {
        let q = question(&call("AskUserQuestion", &format!("[{ONE}]"))).unwrap().unwrap();
        assert_eq!((q.session.as_str(), q.files.as_path()), ("abc", Path::new("/c/sessions")));
        assert_eq!((q.card.title.as_str(), q.card.text.as_str(), &q.card.answers, q.card.dialog), ("Which \"db\"? Now", "- **Postgres**: big", &q.labels, true));
        let out = decision(&q, 1);
        assert_eq!(
            out,
            format!("{{\"hookSpecificOutput\":{{\"hookEventName\":\"PermissionRequest\",\"decision\":{{\"behavior\":\"allow\",\"updatedInput\":{{\"questions\":[{}],\"n\":[1.5,null,true],\"answers\":{{\"Which \\\"db\\\"?\\nNow\":\"/exit {MARK}\"}}}}}}}}}}", ONE)
        );
        assert!(Json::parse(&out).is_ok());
    }

    #[test]
    fn what_a_card_cannot_show_stays_in_the_terminal() {
        for (tool, questions) in [
            ("Bash", format!("[{ONE}]")),
            ("ExitPlanMode", format!("[{ONE}]")),
            ("AskUserQuestion", format!("[{ONE},{ONE}]")),
            ("AskUserQuestion", format!("[{}]", ONE.replace("false", "true"))),
            ("AskUserQuestion", format!("[{}]", ONE.replace("/exit", "Postgres"))),
            ("AskUserQuestion", format!("[{}]", ONE.replace("/exit", &"x".repeat(81)))),
            ("AskUserQuestion", "[]".into()),
        ] {
            assert_eq!(question(&call(tool, &questions)), Ok(None), "{tool} {questions}");
        }
        let other = call("AskUserQuestion", &format!("[{ONE}]")).replace("PermissionRequest", "PreToolUse");
        assert_eq!(question(&other), Ok(None));
        assert!(question("no json").is_err());
        assert!(question(&call("AskUserQuestion", "7")).is_err());
        // A long question keeps its start in the title and is whole in the text; what is too long for a card goes without the
        // descriptions, and then not at all.
        let long = question(&call("AskUserQuestion", &format!("[{}]", ONE.replace("Now", &"y".repeat(300))))).unwrap().unwrap().card;
        assert!(long.title.ends_with('…') && long.title.chars().count() == 200 && long.text.contains(&"y".repeat(300)) && long.text.contains("big"));
        let bare = question(&call("AskUserQuestion", &format!("[{}]", ONE.replace("big", &"z".repeat(5000))))).unwrap().unwrap().card;
        assert_eq!(bare.text, "(The descriptions of the answers are too long for a card: see the terminal.)");
        let shown = question(&call("AskUserQuestion", &format!("[{}]", ONE.replace("\"big\"", "\"big\",\"preview\":\"x\"")))).unwrap().unwrap().card;
        assert_eq!(shown.text, "- **Postgres**: big\n\n(The answers have previews, which only the terminal shows.)");
        // Half a surrogate pair could not be given back as it came.
        assert_eq!(question(&call("AskUserQuestion", &format!("[{}]", ONE.replace("Now", "\\ud83d")))), Ok(None));
        assert_eq!(question(&call("AskUserQuestion", &format!("[{}]", ONE.replace("Now", &"y".repeat(5000))))), Ok(None));
    }
}
