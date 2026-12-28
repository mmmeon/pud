//! `pud card` and `pud answer`: a session puts up a question with a few answers, or a text, and whoever steers it picks
//! an answer from outside.
//!
//! Kept as reports are (`report.rs`), beside them in `pud-cards/<session id>`: one line of JSON, the session's last card.
//! `<session id>.<card id>` next to it says that the card is answered. Any agent of this user can write both, so a card
//! is a claim to show, and is checked again when it is read: no link followed, a size and time limit, only this shape.

use crate::config::Machine;
use crate::read::quote;
use crate::report;
use crate::send;
use crate::session::{Json, json_str};
use crate::ssh;
use std::path::Path;

/// The most a card may take as it is kept, in bytes: every `pud ls --json` carries it.
pub const MAX: usize = 4096;
const TITLE_MAX: usize = 200;
const LABEL_MAX: usize = 80;
/// What a card can have besides, one day: named, so that whoever tries it now is told.
const LATER: [&str; 2] = ["link", "file"];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Card {
    pub id: String,
    /// Milliseconds since the epoch, by the clock of the session's machine.
    pub at: u64,
    /// One line: the question, or what the text is about.
    pub title: String,
    /// Markdown; may be empty when there are answers.
    pub text: String,
    /// None: a text card. The answers' ids are "1", "2", and so on.
    pub answers: Vec<String>,
    pub answered: Option<Answered>,
    /// The question is on screen in Claude Code too, whose hook waits for the answer (`dialog.rs`).
    pub dialog: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Answered {
    /// Index in [`Card::answers`].
    pub answer: usize,
    pub at: u64,
    /// False while it is being sent, and for good when that was cut off: the text may have gone in or not.
    pub sent: bool,
}

impl Card {
    /// A card as an agent writes it: `{"type":"choices","title":…,"text":…,"answers":[…]}` or `{"type":"text","title":…,"text":…}`.
    pub fn parse(json: &str) -> Result<Card, String> {
        let Json::Obj(fields) = Json::parse(json.trim())? else { return Err("a card is one JSON object".into()) };
        Card::from_fields(fields, false)
    }

    /// `kept`: from the file, which also has the id and the time.
    fn from_fields(fields: Vec<(String, Json)>, kept: bool) -> Result<Card, String> {
        let (mut card, mut kind, mut answers) = (Card::default(), String::new(), None);
        for (k, v) in fields {
            match (k.as_str(), v) {
                ("v", Json::Num(n)) if n == "1" => {}
                ("v", _) => return Err("this pud knows cards with \"v\":1 only".into()),
                ("type", Json::Str(s)) => kind = s,
                ("title", Json::Str(s)) => card.title = line(&s, "title", TITLE_MAX)?,
                ("text", Json::Str(s)) => card.text = block(&s),
                ("answers", Json::Arr(a)) => {
                    let labels = a.iter().map(|j| if let Json::Str(s) = j { line(s, "answer", LABEL_MAX) } else { Err("answers takes strings".into()) });
                    answers = Some(labels.collect::<Result<Vec<_>, _>>()?);
                }
                ("dialog", Json::Bool(b)) if kept => card.dialog = b,
                ("id", Json::Str(s)) if kept && is_id(&s) => card.id = s,
                ("at", Json::Num(n)) if kept => card.at = n.parse().map_err(|_| "bad at")?,
                (k, _) if LATER.contains(&k) => return Err(format!("a card cannot have a {k} yet; put it in the text")),
                (k @ ("type" | "title" | "text" | "answers"), _) => return Err(format!("{k} has the wrong type")),
                (k, _) => return Err(format!("a card has no {k:?}; it takes type, title, text and answers")),
            }
        }
        if card.title.is_empty() {
            return Err("a card needs a title: the question, or what the text is about".into());
        }
        match (kind.as_str(), answers) {
            ("text", None) if card.text.is_empty() => return Err("a text card needs a text".into()),
            ("text", None) => {}
            ("text", Some(_)) => return Err("a text card takes no answers; use \"type\":\"choices\"".into()),
            ("choices", Some(a)) if (2..=4).contains(&a.len()) => {
                if (1..a.len()).any(|i| a[..i].contains(&a[i])) {
                    return Err("two answers are the same".into());
                }
                card.answers = a;
            }
            ("choices", _) => return Err("choices needs two to four answers".into()),
            (other, _) => return Err(format!("no card type {other:?}; it takes choices or text")),
        }
        if kept && card.id.is_empty() {
            return Err("no id".into());
        }
        Ok(card)
    }

    /// The card for a question of Claude Code's own dialog. When `about`, the descriptions of the
    /// answers, does not fit, the card says so. `note` is a line for the end.
    pub fn for_dialog(question: &str, about: &str, note: &str, labels: &[String]) -> Result<Card, String> {
        let title = report::clean(question);
        let long = title.chars().count() > TITLE_MAX || title.ends_with('…');
        let title = if long { title.chars().take(TITLE_MAX - 1).collect::<String>() + "…" } else { title };
        let whole = if long { question } else { "" };
        let labels: Vec<Json> = labels.iter().map(|l| Json::Str(l.clone())).collect();
        let make = |text: String| {
            let fields = [("type", Json::Str("choices".into())), ("title", Json::Str(title.clone())), ("text", Json::Str(text)), ("answers", Json::Arr(labels.clone()))];
            let card = Card { dialog: true, ..Card::from_fields(fields.map(|(k, v)| (k.to_string(), v)).into(), false)? };
            // Room for the id and the time, which it gets later.
            if card.line().len() + 32 > MAX { Err("too long for a card".to_string()) } else { Ok(card) }
        };
        let text = |about: &str| [whole, about, note].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
        make(text(about)).or_else(|_| make(text("(The descriptions of the answers are too long for a card: see the terminal.)")))
    }

    fn kind(&self) -> &'static str {
        if self.answers.is_empty() { "text" } else { "choices" }
    }

    /// As it is kept, one line. `v` and `id` come first: `SCRIPT` and `guard` look for them there.
    fn line(&self) -> String {
        let labels: Vec<String> = self.answers.iter().map(|a| json_str(a)).collect();
        let answers = if labels.is_empty() { String::new() } else { format!(",\"answers\":[{}]", labels.join(",")) };
        let dialog = if self.dialog { ",\"dialog\":true" } else { "" };
        format!(
            "{{\"v\":1,\"id\":{},\"at\":{},\"type\":\"{}\",\"title\":{},\"text\":{}{answers}{dialog}}}",
            json_str(&self.id),
            self.at,
            self.kind(),
            json_str(&self.title),
            json_str(&self.text)
        )
    }

    /// As `pud ls --json` has it.
    pub fn json(&self) -> String {
        let answers: Vec<String> = self.answers.iter().enumerate().map(|(i, a)| format!("{{\"id\":\"{}\",\"label\":{}}}", i + 1, json_str(a))).collect();
        format!(
            "{{\"v\":1,\"id\":{},\"at\":{},\"type\":\"{}\",\"title\":{},\"text\":{},\"answers\":[{}],\"answered\":{},\"dialog\":{}}}",
            json_str(&self.id),
            self.at,
            self.kind(),
            json_str(&self.title),
            json_str(&self.text),
            answers.join(","),
            self.answered.map_or("null".into(), |a| format!("{{\"answer\":\"{}\",\"at\":{},\"sent\":{}}}", a.answer + 1, a.at, a.sent)),
            self.dialog
        )
    }

    /// What the session gets. Never the label alone, which could be a / or ! command.
    pub fn message(&self, answer: usize) -> String {
        format!("[pud card {}: {}] Answer: {}", self.id, self.title, self.answers[answer])
    }

    /// Which answer `id` is.
    pub fn answer(&self, id: &str) -> Option<usize> {
        (0..self.answers.len()).find(|i| (i + 1).to_string() == id)
    }
}

fn is_id(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn line(s: &str, what: &str, max: usize) -> Result<String, String> {
    let n = s.trim().chars().count();
    if n > max {
        return Err(format!("the {what} is {n} characters, over {max}; a card's text can take more"));
    }
    let s = report::clean(s);
    if s.is_empty() { Err(format!("a card has an empty {what}")) } else { Ok(s) }
}

/// Text of several lines, without what moves a cursor or turns the text around.
fn block(s: &str) -> String {
    s.replace("\r\n", "\n").chars().filter(|&c| c == '\n' || c == '\t' || !report::unsafe_char(c)).collect::<String>().trim_end().trim_start_matches('\n').to_string()
}

/// A new id: only as good as telling a card from the ones before it takes.
fn new_id(now: u64) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now);
    format!("{:08x}", h.finish() as u32)
}

/// Puts `card` up for session `id`, in place of its last one. Returns the card's id.
pub fn put(dir: &Path, id: &str, mut card: Card, now: u64) -> Result<String, String> {
    (card.id, card.at) = (new_id(now), now);
    let line = card.line();
    if line.len() > MAX {
        return Err(format!("the card takes {} bytes, over {MAX}: shorten its text", line.len()));
    }
    report::put(dir, id, "card", &format!("{line}\n"))?;
    forget(dir, id, &card.id);
    Ok(card.id)
}

/// Takes the card of session `id` down.
pub fn clear(dir: &Path, id: &str) -> Result<(), String> {
    report::session_id(id, "card")?;
    if !dir.exists() {
        return Ok(());
    }
    if !ssh::private_dir(dir) {
        return Err(format!("{} cannot be used: it must be a directory only you can enter", dir.display()));
    }
    match std::fs::remove_file(dir.join(id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot take the card down: {e}")),
        _ => {
            forget(dir, id, "");
            Ok(())
        }
    }
}

/// Whether card `card` is the one that session `id` has up.
pub(crate) fn is_up(dir: &Path, id: &str, card: &str) -> bool {
    first(&dir.join(id), MAX).is_some_and(|l| l.starts_with(&format!("{{\"v\":1,\"id\":\"{card}\",")))
}

/// Takes card `card` down, unless the session has another one by now. One put up between the look and the deletion would go too: its
/// question is then in the terminal only.
pub(crate) fn take_down(dir: &Path, id: &str, card: &str) {
    if is_up(dir, id, card) {
        let _ = clear(dir, id);
    }
}

/// Which answer `pud answer` claimed the card for.
pub(crate) fn claimed(dir: &Path, id: &str, card: &str) -> Option<usize> {
    let line = first(&dir.join(format!("{id}.{card}")), 64)?;
    line.strip_suffix("\tsending")?.split_once('\t')?.0.parse::<usize>().ok()?.checked_sub(1)
}

/// Says that the answer went in, for `pud answer`, which waits for it.
pub(crate) fn took(dir: &Path, id: &str, card: &str, answer: usize, now: u64) -> Result<(), String> {
    let (path, new) = (dir.join(format!("{id}.{card}")), dir.join(format!(".{id}.{}", std::process::id())));
    let _ = std::fs::remove_file(&new);
    let mut f = std::fs::File::create_new(&new).map_err(|e| format!("cannot mark the card as answered: {e}"))?;
    std::io::Write::write_all(&mut f, format!("{}\t{now}\tsent\n", answer + 1).as_bytes())
        .and_then(|()| std::fs::rename(&new, &path))
        .map_err(|e| format!("cannot mark the card as answered: {e}"))
}

/// The first line of a plain file, of at most `max` bytes.
fn first(path: &Path, max: usize) -> Option<String> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(std::fs::File::open(path).ok()?, max as u64 + 1), &mut out).ok()?;
    out.lines().next().map(str::to_string)
}

/// Deletes what says that cards of session `id` other than `but` were answered.
fn forget(dir: &Path, id: &str, but: &str) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().strip_prefix(id).and_then(|rest| rest.strip_prefix('.')).is_some_and(|card| but.is_empty() || card != but) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Shell for the probe, called by `report::SCRIPT`'s `report_of`: `card_of <dir> <session id>` prints
/// `card=<session id>\t<the card's line>` and, for one that is answered, `answered=<session id>\t<card id>\t<answer>\t<ms>\t<state>`.
pub const SCRIPT: &str = r##"
card_of() {
  [ -d "$1" ] && [ -O "$1" ] && [ ! -L "$1" ] && [ -f "$1/$2" ] && [ ! -L "$1/$2" ] || return 0
  cl=$(head_of 4097 "$1/$2")
  case "$cl" in '{"v":1,"id":"'*) ;; *) return 0;; esac
  printf 'card=%s\t%s\n' "$2" "$cl"
  ci=$(printf '%s\n' "$cl" | sed -n 's/^{"v":1,"id":"\([a-z0-9]*\)".*/\1/p')
  [ -n "$ci" ] && [ -f "$1/$2.$ci" ] && [ ! -L "$1/$2.$ci" ] || return 0
  printf 'answered=%s\t%s\t%s\n' "$2" "$ci" "$(head_of 64 "$1/$2.$ci")"
}
"##;

/// The session id and card in a `card=` line's value.
pub fn parse_line(v: &str) -> Option<(String, Card)> {
    let (id, json) = v.split_once('\t')?;
    let Json::Obj(fields) = Json::parse(json).ok()? else { return None };
    Some((id.to_string(), Card::from_fields(fields, true).ok()?))
}

/// Marks the card that an `answered=` line is about.
pub fn mark(cards: &mut [(String, Card)], v: &str) {
    let f: Vec<&str> = v.split('\t').collect();
    let [session, card, answer, at, state @ ("sending" | "sent")] = f[..] else { return };
    if let Some((_, c)) = cards.iter_mut().find(|(s, c)| s == session && c.id == card) {
        c.answered = c.answer(answer).zip(at.parse().ok()).map(|(answer, at)| Answered { answer, at, sent: state == "sent" });
    }
}

/// Why a card was not answered, each with an exit code and a first word of its own.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// The session has another card now, or none.
    Replaced,
    Answered,
    NoSuchAnswer(String),
    /// The session cannot take text now: the gate's words.
    Unavailable(String),
    Failed(String),
}

impl Refusal {
    pub fn code(&self) -> i32 {
        match self {
            Refusal::Failed(_) => 1,
            Refusal::Replaced => 4,
            Refusal::Answered => 5,
            Refusal::NoSuchAnswer(_) => 6,
            Refusal::Unavailable(_) => 7,
        }
    }

    pub fn line(&self) -> String {
        match self {
            Refusal::Replaced => "replaced: the session has another card now, or none; see pud ls --json".into(),
            Refusal::Answered => "answered: this card has its answer, or one is being sent; if pud ls --json keeps it at sent false, that was cut off: see pud read".into(),
            Refusal::NoSuchAnswer(has) => format!("no-such-answer: {has}"),
            Refusal::Unavailable(why) => format!("unavailable: {why}"),
            Refusal::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// Shell around the paste of an answer, on the session's machine: checks that the card is still up and claims it, right before the
/// text goes in. A claim is a file that can be made only once (`ln`, which also waits on no pipe), and is never timed
/// out. The card is looked at again after the claim, as a new card deletes the claims on the old one. Both marks are written
/// before the paste, with a time limit, so that a pipe put in their place cannot hold up what comes after it. One left at `sending` means that the text may have gone in. It is taken back only when the paste itself failed.
fn guard(m: &Machine, session: &str, card: &str, answer: usize) -> send::Guard {
    let before = format!(
        "{}{}s={}
held() {{ cat >/dev/null; echo \"{}$1\"; exit 0; }}
failed() {{ cat >/dev/null; echo 'cannot mark the card as answered, so nothing was sent' >&2; exit 1; }}
rd=$(printf '%s\\n' \"$PUD_CLAUDE_DIRS\" | while IFS= read -r d; do
  [ -n \"$d\" ] && grep -q -F {} \"$d\"/sessions/*.json 2>/dev/null || continue
  r=$(tmp_of \"$d\")/pud-cards
  [ -d \"$r\" ] && [ -O \"$r\" ] && [ ! -L \"$r\" ] && [ -f \"$r/$s\" ] && [ ! -L \"$r/$s\" ] || continue
  printf '%s\\n' \"$r\"; break
done)
[ -n \"$rd\" ] || held replaced
n=\"$rd/.$s.$$\"; c=\"$rd/$s.{card}\"
trap 'rm -f \"$n\" \"$n.sent\"' EXIT
up() {{ case \"$(head_of 4097 \"$rd/$s\")\" in '{{\"v\":1,\"id\":\"{card}\",'*) ;; *) return 1;; esac; }}
write='set -C; printf \"%s\\t%s000\\t%s\\n\" \"$1\" \"$2\" \"$3\" > \"$4\"'
mark() {{ rm -f \"$2\"; if command -v timeout >/dev/null 2>&1; then timeout 2 sh -c \"$write\" sh {} \"$at\" \"$1\" \"$2\"; else sh -c \"$write\" sh {} \"$at\" \"$1\" \"$2\"; fi 2>/dev/null; }}
up || held replaced
taken() {{ [ -e \"$c\" ] || [ -L \"$c\" ]; }}
if taken; then held answered; fi
at=$(date +%s)
mark sending \"$n\" && mark sent \"$n.sent\" || failed
ln \"$n\" \"$c\" 2>/dev/null || {{ if taken; then held answered; else failed; fi; }}
[ -f \"$c\" ] && [ ! -L \"$c\" ] || failed
up || {{ rm -f \"$c\"; held replaced; }}",
        report::TMP_SH,
        m.dirs_sh(),
        quote(session),
        send::HELD_BACK,
        quote(&format!("\"sessionId\":\"{session}\"")),
        answer + 1,
        answer + 1,
    );
    send::Guard { before, undo: "rm -f \"$c\"".into(), after: "mv -f \"$n.sent\" \"$c\" 2>/dev/null".into() }
}

/// Gives an answer to the hook that has the question's dialog on screen: the claim says which, and the hook marks it as sent.
/// Nothing is typed, so it needs no tmux, and no gate: the hook goes when the dialog does, and takes the card along.
fn to_dialog(m: &Machine, session: &str, card: &str, answer: usize) -> send::Outcome {
    let script = format!(
        "{}\nT=$(printf '\\t'); i=0\nwhile [ $i -lt 25 ]; do case \"$(head_of 64 \"$c\")\" in *\"$T\"sent) exit 0;; esac\n\
         up || held replaced\nsleep 0.2; i=$((i+1)); done\necho 'its question dialog did not take the answer up' >&2; exit 1",
        guard(m, session, card, answer).before
    );
    match send::run(m, &script, Some("")) {
        Ok(out) => match out.lines().find_map(|l| l.strip_prefix(send::HELD_BACK)) {
            Some(why) => send::Outcome::HeldBack(why.trim().into()),
            None => send::Outcome::Sent(std::time::Duration::ZERO, send::Effect::Dialog),
        },
        Err(e) => send::Outcome::Failed(e),
    }
}

/// Sends an answer: `deliver` gets the text and the guard to send it with. `card` is what the probe saw; the guard looks again.
pub fn answer(m: &Machine, session: &str, card: Option<&Card>, card_id: &str, answer_id: &str, deliver: impl FnOnce(&str, &send::Guard) -> send::Outcome) -> Result<send::Outcome, Refusal> {
    let card = card.filter(|c| c.id == card_id).ok_or(Refusal::Replaced)?;
    report::session_id(session, "card").map_err(Refusal::Failed)?;
    if card.answered.is_some() {
        return Err(Refusal::Answered);
    }
    let Some(n) = card.answer(answer_id) else {
        return Err(Refusal::NoSuchAnswer(if card.answers.is_empty() { "it is a text, which takes none".into() } else { format!("it has 1 to {}", card.answers.len()) }));
    };
    let sent = if card.dialog { to_dialog(m, session, card_id, n) } else { deliver(&card.message(n), &guard(m, session, card_id, n)) };
    Err(match sent {
        sent @ send::Outcome::Sent(..) => return Ok(sent),
        send::Outcome::HeldBack(why) if why == "replaced" => Refusal::Replaced,
        send::Outcome::HeldBack(_) => Refusal::Answered,
        send::Outcome::Failed(why) if card.dialog => Refusal::Failed(format!("{why}; answer it in the terminal")),
        send::Outcome::Failed(why) => Refusal::Failed(format!("{why}; if pud ls --json now has the card as answered, the text may be in its pane: see pud read")),
        send::Outcome::Refused(why) if why.starts_with("waiting") => Refusal::Unavailable("it waits on a prompt of its own, which has to be answered in its pane".into()),
        send::Outcome::Refused(why) | send::Outcome::Skipped(why) => Refusal::Unavailable(why),
        send::Outcome::GaveUp(_) => Refusal::Unavailable("someone is typing in it; try again later".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const ASK: &str = r#"{"type":"choices","title":"Which one?","text":"**a** or\nb","answers":["A","/exit"]}"#;

    #[test]
    fn a_card_reads_back_as_it_was_put_up() {
        let dir = Scratch::new("card");
        let d = dir.join("claude-1/pud-cards");
        let card = Card::parse(ASK).unwrap();
        let id = put(&d, "abc", card.clone(), 7).unwrap();
        let line = std::fs::read_to_string(d.join("abc")).unwrap();
        let (session, back) = parse_line(&format!("abc\t{}", line.trim_end())).unwrap();
        assert_eq!((session.as_str(), &back), ("abc", &Card { id: id.clone(), at: 7, ..card }));
        assert_eq!(
            back.json(),
            format!("{{\"v\":1,\"id\":\"{id}\",\"at\":7,\"type\":\"choices\",\"title\":\"Which one?\",\"text\":\"**a** or\\nb\",\"answers\":[{{\"id\":\"1\",\"label\":\"A\"}},{{\"id\":\"2\",\"label\":\"/exit\"}}],\"answered\":null,\"dialog\":false}}")
        );
        assert_eq!(back.message(1), format!("[pud card {id}: Which one?] Answer: /exit"));
        assert_eq!([back.answer("1"), back.answer("2"), back.answer("3"), back.answer("0"), back.answer("01")], [Some(0), Some(1), None, None, None]);
        // The next card forgets that this one was answered, and nothing of another session.
        std::fs::write(d.join(format!("abc.{id}")), "x").unwrap();
        std::fs::write(d.join("abcd.1"), "x").unwrap();
        let next = put(&d, "abc", Card::parse(r#"{"v":1,"type":"text","title":"t","text":"x"}"#).unwrap(), 8).unwrap();
        assert_ne!(next, id);
        let names = || {
            let mut n: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            n
        };
        assert_eq!(names(), ["abc", "abcd.1"]);
        clear(&d, "abc").unwrap();
        clear(&d, "abc").unwrap();
        assert_eq!(names(), ["abcd.1"]);
    }

    #[test]
    fn each_mistake_is_named() {
        let long = |n: usize| "é".repeat(n);
        for (json, want) in [
            ("{".to_string(), "bad JSON"),
            ("[]".into(), "one JSON object"),
            (r#"{"type":"diff","title":"t"}"#.into(), "no card type \"diff\"; it takes choices or text"),
            (r#"{"title":"t"}"#.into(), "no card type"),
            (r#"{"type":"text","text":"x"}"#.into(), "needs a title"),
            (r#"{"type":"text","title":" \u001b ","text":"x"}"#.into(), "empty title"),
            (r#"{"type":"text","title":"t"}"#.into(), "needs a text"),
            (r#"{"type":"text","title":"t","text":"x","answers":["a","b"]}"#.into(), "takes no answers"),
            (r#"{"type":"choices","title":"t"}"#.into(), "two to four answers"),
            (r#"{"type":"choices","title":"t","answers":["a"]}"#.into(), "two to four answers"),
            (r#"{"type":"choices","title":"t","answers":["1","2","3","4","5"]}"#.into(), "two to four answers"),
            (r#"{"type":"choices","title":"t","answers":["a","a "]}"#.into(), "the same"),
            (r#"{"type":"choices","title":"t","answers":["a",7]}"#.into(), "answers takes strings"),
            (r#"{"type":"choices","title":7}"#.into(), "title has the wrong type"),
            (r#"{"type":"text","title":"t","text":"x","link":"https://x"}"#.into(), "cannot have a link yet"),
            (r#"{"type":"text","title":"t","text":"x","id":"a"}"#.into(), "a card has no \"id\""),
            (r#"{"type":"text","title":"t","text":"x","dialog":true}"#.into(), "a card has no \"dialog\""),
            (r#"{"v":2,"type":"text","title":"t","text":"x"}"#.into(), "\"v\":1 only"),
            (format!(r#"{{"type":"text","title":"{}","text":"x"}}"#, long(201)), "the title is 201 characters, over 200"),
            (format!(r#"{{"type":"choices","title":"t","answers":["a","{}"]}}"#, long(81)), "the answer is 81 characters, over 80"),
        ] {
            let err = Card::parse(&json).unwrap_err();
            assert!(err.contains(want), "{json}: {err}");
        }
        let dir = Scratch::new("card-long");
        let big = Card::parse(&format!(r#"{{"type":"text","title":"t","text":"{}"}}"#, long(2100))).unwrap();
        assert!(put(&dir.join("c"), "abc", big, 1).unwrap_err().contains("over 4096: shorten its text"));
        assert!(put(&dir.join("c"), "../a", Card::parse(ASK).unwrap(), 1).unwrap_err().contains("pud card runs inside a Claude session"));
    }

    /// The script around the paste, with a tmux that logs what it is asked and fails at the step `TMUX_FAILS`.
    #[test]
    fn a_card_is_claimed_right_before_the_paste_and_once() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("card-guard");
        let base = dir.join(format!("claude-{}", ssh::my_uid().unwrap()));
        let d = base.join("pud-cards");
        for p in ["bin", "claude/sessions"] {
            std::fs::create_dir_all(dir.join(p)).unwrap();
        }
        std::fs::write(dir.join("claude/sessions/1.json"), "{\"sessionId\":\"abc\"}").unwrap();
        std::fs::write(dir.join("claude/settings.json"), format!("{{\"env\":{{\"CLAUDE_CODE_TMPDIR\":\"{}\"}}}}", dir.display())).unwrap();
        let tmux = dir.join("bin/tmux");
        std::fs::write(&tmux, "#!/bin/sh\n[ \"$1\" = load-buffer ] && cat >/dev/null\n[ \"$1\" != \"$TMUX_FAILS\" ] || exit 1\n[ \"$1\" != send-keys ] || eval \"$TMUX_HOOK\"\necho \"$1\" >> \"$TMUX_LOG\"\n").unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        let m = Machine { name: "here".into(), ssh: None, budget: None, heavy: None, tags: vec![], claude_dirs: Some(vec![dir.join("claude").display().to_string()]), manual_login: false, min_free_gb: None, run_mem_gb: None, run_disk_gb: None, run_hosts: vec![], git_hosts: vec![], path: vec![], working: None, agents: None, quick: None, sessions_mem_gb: None, sessions_cores: None };
        let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
        let hook = std::cell::RefCell::new(String::new());
        let start = |card: &str, fails: &str| {
            let mut c = send::command(&m, &send::guarded_script("%1", "b", false, &guard(&m, "abc", card, 1), None));
            c.env("PATH", &path).env("TMUX_FAILS", fails).env("TMUX_HOOK", &*hook.borrow()).env("TMUX_LOG", dir.join("log"));
            c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
        };
        let done = |c: std::process::Child| {
            let o = c.wait_with_output().unwrap();
            (o.status.code().unwrap(), String::from_utf8(o.stdout).unwrap().trim().to_string())
        };
        let run = |card: &str, fails: &str| done(start(card, fails));
        let pastes = || std::fs::read_to_string(dir.join("log")).unwrap_or_default().matches("paste-buffer").count();
        let held = |why: &str| (0, format!("{}{why}", send::HELD_BACK));
        let sent = (0, String::new());

        let id = put(&d, "abc", Card::parse(ASK).unwrap(), 7).unwrap();
        let claim = d.join(format!("abc.{id}"));
        // Replaced since it was looked at, also while the send held.
        assert_eq!((run("0ld", ""), pastes()), (held("replaced"), 0));
        // Not pasted: it is free again. Pasted without Enter: it is not.
        assert_eq!(run(&id, "paste-buffer").0, 1);
        assert!(!claim.exists());
        assert_eq!((run(&id, "send-keys").0, pastes()), (1, 1));
        assert!(std::fs::read_to_string(&claim).unwrap().ends_with("\tsending\n"));
        assert_eq!((run(&id, ""), pastes()), (held("answered"), 1));
        // However old the claim is, and with nothing in it.
        std::fs::write(&claim, "").unwrap();
        std::fs::File::options().write(true).open(&claim).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(6000)).unwrap();
        let many: Vec<_> = (0..6).map(|_| start(&id, "")).collect();
        assert!(many.into_iter().map(done).all(|r| r == held("answered")));
        assert_eq!(pastes(), 1);
        std::fs::remove_file(&claim).unwrap();
        // Six at once: one goes in.
        let many: Vec<_> = (0..6).map(|_| start(&id, "")).collect();
        let many: Vec<_> = many.into_iter().map(done).collect();
        assert_eq!((many.iter().filter(|r| **r == sent).count(), many.iter().filter(|r| **r == held("answered")).count(), pastes()), (1, 5, 2), "{many:?}");
        let marked = std::fs::read_to_string(&claim).unwrap();
        assert!(marked.starts_with("2\t") && marked.ends_with("000\tsent\n"), "{marked}");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "nothing else is left");
        // Pipes in place of the marks while the text goes in: nothing waits on them.
        std::fs::remove_file(&claim).unwrap();
        *hook.borrow_mut() = format!("for f in '{}'/.abc.*; do rm -f \"$f\"; mkfifo \"$f\"; done; mkfifo '{0}'/.abc.$PPID", d.display());
        let begun = std::time::Instant::now();
        assert_eq!((run(&id, ""), pastes()), (sent.clone(), 3));
        assert!(begun.elapsed() < std::time::Duration::from_secs(10));
        hook.borrow_mut().clear();
        // Another card comes between the look and the claim.
        let ln = dir.join("bin/ln");
        let kept = std::fs::read_to_string(d.join("abc")).unwrap();
        std::fs::remove_file(&claim).unwrap();
        std::fs::write(&ln, format!("#!/bin/sh\nsed -i 's/{id}/0ther/' '{}'\nPATH=/usr/bin:/bin exec ln \"$@\"\n", d.join("abc").display())).unwrap();
        std::fs::set_permissions(&ln, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!((run(&id, ""), pastes()), (held("replaced"), 3));
        assert!(!claim.exists());
        std::fs::remove_file(&ln).unwrap();
        std::fs::write(d.join("abc"), kept).unwrap();
        // A claim that cannot be written is a failure, not an answer. (Root writes anywhere.)
        if ssh::my_uid().unwrap() != 0 {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o500)).unwrap();
            let got = run(&id, "");
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!((got.0, pastes()), (1, 3));
        }
    }

    #[test]
    fn what_was_written_past_pud_is_checked_again() {
        let kept = |rest: &str| parse_line(&format!("abc\t{{\"v\":1,\"id\":\"a1\",\"at\":5,{rest}}}"));
        let (_, c) = kept("\"type\":\"text\",\"title\":\"a\\u001b[2Jb\\nc\",\"text\":\"x\\u202ey\\u001b[2J\\n\\tz\"").unwrap();
        assert_eq!((c.title.as_str(), c.text.as_str()), ("a [2Jb c", "xy[2J\n\tz"));
        assert!(kept("\"type\":\"later\",\"title\":\"a\"").is_none());
        assert!(parse_line("abc\t{\"v\":1,\"id\":\"../x\",\"at\":5,\"type\":\"text\",\"title\":\"a\",\"text\":\"b\"}").is_none());
        assert!(parse_line("abc\t{\"v\":1,\"type\":\"text\",\"title\":\"a\",\"text\":\"b\"}").is_none());
        assert!(parse_line("abc\thunter2").is_none());
        let mut cards = vec![kept("\"type\":\"choices\",\"title\":\"a\",\"text\":\"\",\"answers\":[\"x\",\"y\"]").unwrap()];
        for (v, want) in [("abc\ta1\t2\t9\tgone", None), ("abc\ta2\t2\t9\tsent", None), ("abd\ta1\t2\t9\tsent", None), ("abc\ta1\t3\t9\tsent", None), ("abc\ta1\t2\tsoon\tsent", None), ("abc\ta1\t2\t9\tsending", Some(Answered { answer: 1, at: 9, sent: false })), ("abc\ta1\t2\t9\tsent", Some(Answered { answer: 1, at: 9, sent: true }))] {
            mark(&mut cards, v);
            assert_eq!(cards[0].1.answered, want, "{v}");
        }
    }
}
