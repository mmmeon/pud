//! `pud ui`: the inbox as a numbered list for a phone-sized terminal. Pick a session by number,
//! then read it, reply, or open its own pane; detaching comes back to the list. Inside tmux,
//! opening one switches the client and ends the ui, so it works as a `display-popup`; one on
//! another machine takes over the terminal until detached (`attach::hop`), so tmux never nests.
//!
//! Line input, not raw keys, so a phone keyboard's dictation and correction work. It types into a
//! session only on an explicit `s <text>` or `i`, through the same gate as `pud send`, and never
//! forces: a waiting session is answered in its pane. A session's screen lists its running subagents, and `a1` reads the
//! first one's conversation; nothing can be sent to one.

use crate::attach;
use crate::chat;
use crate::config::Machine;
use crate::limits;
use crate::probe;
use crate::read;
use crate::send;
use crate::session::{self, Attention, Session};
use crate::tree::{self, Subagent};
use crate::wait;
use std::io::{BufRead, IsTerminal, Write};
use std::ops::ControlFlow;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub machine: String,
    pub s: Session,
    pub attn: Attention,
    /// How many subagents it runs, and on its own screen which, oldest first.
    pub agents: u32,
    pub subs: Vec<Subagent>,
}

/// One line typed at the list.
#[derive(Debug, PartialEq)]
pub enum Pick {
    Refresh,
    Quit,
    /// Index into the rows on screen.
    Read(usize),
    Open(usize),
    Bad(String),
}

pub fn pick(line: &str, rows: usize) -> Pick {
    let line = line.trim();
    let (digits, open) = match line.strip_suffix(['o', 'O']) {
        Some(d) => (d.trim(), true),
        None => (line, false),
    };
    match line {
        "" => Pick::Refresh,
        "q" | "Q" => Pick::Quit,
        _ => match digits.parse::<usize>() {
            Ok(n) if (1..=rows).contains(&n) => {
                if open { Pick::Open(n - 1) } else { Pick::Read(n - 1) }
            }
            _ => Pick::Bad(format!("no session {line}")),
        },
    }
}

/// One line typed at a session.
#[derive(Debug, PartialEq)]
pub enum Act {
    Refresh,
    Back,
    Quit,
    Open,
    Interrupt,
    Send(String),
    /// Index into the subagents on screen, if there are that many.
    Agent(usize),
    Bad(String),
}

/// Phone keyboards capitalise the first letter, so either case does.
pub fn act(line: &str) -> Act {
    let line = line.trim();
    if let Some((head, text)) = line.split_once(char::is_whitespace)
        && head.eq_ignore_ascii_case("s")
    {
        return Act::Send(text.trim().to_string());
    }
    match line.to_ascii_lowercase().as_str() {
        "" => Act::Refresh,
        "b" => Act::Back,
        "q" => Act::Quit,
        "o" => Act::Open,
        "i" => Act::Interrupt,
        a if a.strip_prefix('a').and_then(|n| n.trim().parse::<usize>().ok()).is_some_and(|n| n > 0) => Act::Agent(a[1..].trim().parse::<usize>().unwrap_or(1) - 1),
        "s" => Act::Bad("nothing to send; type s and then the text".into()),
        _ => Act::Bad("not sent; to reply, start with s and a space".into()),
    }
}

/// `s` in at most `width` characters, control characters dropped, `…` where it was cut.
pub fn fit(s: &str, width: usize) -> String {
    let clean: Vec<char> = s.chars().filter(|&c| !crate::report::unsafe_char(c)).collect();
    if clean.len() <= width {
        return clean.into_iter().collect();
    }
    let mut out: String = clean[..width.saturating_sub(1)].iter().collect();
    if width > 0 {
        out.push('…');
    }
    out
}

/// One session on one line; the machine only when it is not this one.
pub fn row_line(i: usize, r: &Row, remote: bool, now: u64, width: usize) -> String {
    let place = if remote { format!("{}/{}", r.machine, r.s.repo()) } else { r.s.repo().to_string() };
    let age = match r.s.status_updated_at {
        0 => "-".to_string(),
        at => session::age(now.saturating_sub(at)),
    };
    let name = if r.s.name.is_empty() { r.s.harness_word() } else { &r.s.name };
    // Before the name, which may be cut.
    let agents = if r.agents == 0 { String::new() } else { format!(" ({})", tree::agents(r.agents)) };
    // Why it stands at the top, before the name, which may be cut.
    let asks = match r.s.asks(r.attn) {
        "" => String::new(),
        why => format!(" [{why}]"),
    };
    fit(&format!("{:>2} {:7} {:>3} {place}{asks}{agents}: {name}", i + 1, r.attn.word(), age), width)
}

/// The last `lines` of a captured pane, without blank padding; ruled lines are cut to the screen
/// so they do not wrap.
pub fn tail(text: &str, lines: usize, width: usize) -> Vec<String> {
    let rows: Vec<&str> = text.trim_end().lines().collect();
    rows[rows.len().saturating_sub(lines)..]
        .iter()
        .map(|l| {
            let l = l.trim_end();
            let ruled = !l.is_empty() && l.chars().all(|c| matches!(c, '─' | '━' | '═' | '▔' | '▁' | '-' | ' '));
            if ruled { l.chars().take(width).collect() } else { l.to_string() }
        })
        .collect()
}

/// Columns and rows of the terminal, asked again at every draw (a phone turns).
fn size() -> (usize, usize) {
    let out = Command::new("stty").arg("size").stdin(Stdio::inherit()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut n = text.split_whitespace().filter_map(|v| v.parse::<usize>().ok()).filter(|v| *v > 0);
    let (rows, cols) = (n.next().unwrap_or(24), n.next().unwrap_or(80));
    (cols, rows)
}

fn clear() {
    if std::io::stdout().is_terminal() {
        print!("\x1b[H\x1b[2J");
    }
}

/// The next line typed, `None` at end of input.
fn prompt(hint: &str) -> Option<String> {
    println!("{hint}");
    print!("> ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(n) if n > 0 => Some(line),
        _ => None,
    }
}

/// Every session on `machines`, in `pud ls` order, and a line per machine that failed. `tree`: with their subagents.
fn load(machines: &[Machine], tree: bool) -> (Vec<Row>, Vec<String>) {
    let seen = session::load_seen(&session::seen_path());
    let (mut rows, mut errors) = (vec![], vec![]);
    for (m, p) in machines.iter().zip(probe::run_all_with(machines, tree)) {
        match p {
            Ok(p) => rows.extend(p.list.iter().chain(&p.others).cloned().map(|s| Row {
                machine: m.name.clone(),
                agents: limits::running(&p, &s.session_id),
                subs: p.subs.iter().filter(|(id, a)| *id == s.session_id && !a.finished).map(|(_, a)| a.clone()).collect(),
                attn: s.attention(session::seen_at(&seen, &s.session_id)),
                s,
            })),
            Err(e) => errors.push(format!("{}: {e}", m.name)),
        }
    }
    session::sort(&mut rows, machines, |r| (&r.machine, &r.s, r.attn));
    (rows, errors)
}

fn mark_seen(s: &Session) -> Option<String> {
    if s.session_id.is_empty() {
        return None;
    }
    session::mark_seen(&session::seen_path(), s).err()
}

/// The same session in a fresh list. One without an id is known by its machine and pid.
fn again<'a>(rows: &'a [Row], r: &Row) -> Option<&'a Row> {
    rows.iter().find(|x| {
        x.machine == r.machine && if r.s.session_id.is_empty() { x.s.pid == r.s.pid } else { x.s.session_id == r.s.session_id }
    })
}

/// Puts the terminal on the session's pane: until the owner detaches, or for good when this tmux
/// client was switched there. `Break` means switched: the ui ends, so a popup closes over the
/// pane. `Continue` carries what to say on the next screen.
fn open(m: &Machine, s: &Session) -> ControlFlow<(), String> {
    ControlFlow::Continue(if s.tmux.is_empty() {
        "not in tmux, so it cannot be opened".into()
    } else {
        let tmux = std::env::var("TMUX").unwrap_or_default();
        let inside = !tmux.is_empty();
        if inside && !m.is_local() {
            return match attach::hop(m, &s.tmux, false, &tmux) {
                Ok(()) => {
                    mark_seen(s);
                    ControlFlow::Break(())
                }
                Err(e) => ControlFlow::Continue(format!("could not open it: {e}")),
            };
        }
        match attach::run(m, &s.tmux, false, inside) {
            Ok(0) if inside && m.is_local() => {
                mark_seen(s);
                return ControlFlow::Break(());
            }
            Ok(0) => String::new(),
            Ok(_) => "could not open it; it may have ended".into(),
            Err(e) => format!("could not open it: {e}"),
        }
    })
}

fn type_into(m: &Machine, s: &Session, text: Option<&str>) -> String {
    if s.session_id.is_empty() || s.tmux.is_empty() {
        return "pud cannot type into this one; o opens it".into();
    }
    let pane = read::pane(&s.tmux);
    if m.is_local() && std::env::var("TMUX_PANE").is_ok_and(|p| p == pane) {
        return "this is the session running pud".into();
    }
    let out = match text {
        None => send::interrupt(m, pane, &s.session_id, s.pid, false),
        Some(t) => {
            let buffer = format!("pud-send-{}-ui", std::process::id());
            send::deliver(m, pane, &s.session_id, s.pid, t, &buffer, send::Opts::default(), send::hold_cap())
        }
    };
    match (&out, text) {
        // The command line's advice (--force) has no meaning here.
        (send::Outcome::Refused(why), _) if why.starts_with("waiting") => "not sent: it is waiting on a question; o opens it".into(),
        (send::Outcome::Sent(..), None) => "interrupted".into(),
        _ => out.line(&wait::label(&m.name, s)),
    }
}

/// The most subagents a session's screen has a line for; it is a phone's.
const SUBS: usize = 6;

/// One subagent's conversation, to read only; it does not count as looking at the session. False quits the whole ui.
fn show_agent(m: &Machine, s: &Session, a: &Subagent) -> bool {
    let mut note = "";
    loop {
        let (cols, lines) = size();
        clear();
        println!("{}", fit(&tree::sub_line(a), cols));
        match chat::read(m, &s.session_id, Some(&a.id), None, chat::DEFAULT_LIMIT as usize) {
            Ok(c) => {
                let text: Vec<String> = c.messages.iter().map(chat::Message::plain).collect();
                // By the lines that the screen makes of them, so that the newest are on it.
                let wrapped: Vec<String> = text.join("\n").lines().flat_map(|l| wrap(l, cols)).collect();
                wrapped[wrapped.len().saturating_sub(lines.saturating_sub(4).max(5))..].iter().for_each(|l| println!("{l}"));
            }
            Err(e) => println!("{e}"),
        }
        if !note.is_empty() {
            println!("* {note}");
        }
        let Some(line) = prompt("Enter refresh, b back") else { return false };
        note = match act(&line) {
            Act::Back => return true,
            Act::Quit => return false,
            Act::Refresh => "",
            _ => "not sent: a subagent can only be read; b goes back to its session",
        };
    }
}

/// `line` in pieces of at most `width` characters.
fn wrap(line: &str, width: usize) -> Vec<String> {
    let all: Vec<char> = line.chars().collect();
    if all.is_empty() { vec![String::new()] } else { all.chunks(width.max(1)).map(|c| c.iter().collect()).collect() }
}

/// One session's screen. False quits the whole ui.
fn show(machines: &[Machine], mut r: Row) -> bool {
    let Some(m) = machines.iter().find(|m| m.name == r.machine) else { return true };
    let mut note = String::new();
    // The list has only their number.
    if r.agents > 0
        && let Some(new) = again(&load(std::slice::from_ref(m), true).0, &r)
    {
        r = new.clone();
    }
    loop {
        let (cols, lines) = size();
        clear();
        println!("{}", fit(&format!("{} {}: {}", r.attn.word(), r.s.repo(), r.s.name), cols));
        if let Some(p) = &r.s.report {
            println!("{}", fit(&p.short(session::now_ms()), cols));
        }
        if r.s.tmux.is_empty() {
            println!("not in tmux, so it cannot be read or opened");
        } else {
            match read::capture(m, read::pane(&r.s.tmux), read::DEFAULT_LINES) {
                Ok(t) => {
                    tail(&t, lines.saturating_sub(5 + r.subs.len().min(SUBS + 1)).max(5), cols).iter().for_each(|l| println!("{l}"));
                    if let Some(e) = mark_seen(&r.s) {
                        note = e;
                    }
                }
                Err(e) => println!("{e}"),
            }
        }
        for (i, a) in r.subs.iter().take(SUBS).enumerate() {
            println!("{}", fit(&format!("a{} {}", i + 1, tree::sub_line(a)), cols));
        }
        if r.subs.len() > SUBS {
            println!("and {} more agents, up to a{}", r.subs.len() - SUBS, r.subs.len());
        }
        if !note.is_empty() {
            println!("* {note}");
        }
        note.clear();
        let hint = if r.subs.is_empty() { "o open, s <text> send, i stop, b back" } else { "o open, s <text> send, i stop, a1 agent, b back" };
        let Some(line) = prompt(hint) else { return false };
        match act(&line) {
            Act::Back => return true,
            Act::Quit => return false,
            Act::Bad(why) => {
                note = why;
                continue;
            }
            Act::Refresh => {}
            Act::Open => match open(m, &r.s) {
                ControlFlow::Break(()) => return false,
                ControlFlow::Continue(said) => note = said,
            },
            Act::Agent(i) => match r.subs.get(i) {
                Some(a) => {
                    if !show_agent(m, &r.s, a) {
                        return false;
                    }
                }
                None => note = format!("no agent a{}", i + 1),
            },
            Act::Interrupt => note = type_into(m, &r.s, None),
            Act::Send(t) => {
                println!("sending…");
                note = type_into(m, &r.s, Some(&t));
            }
        }
        let (rows, errors) = load(std::slice::from_ref(m), true);
        match again(&rows, &r) {
            Some(new) => r = new.clone(),
            None if errors.is_empty() => note = "this session has ended".into(),
            None => note = errors.join("; "),
        }
    }
}

pub fn run(machines: &[Machine]) -> i32 {
    let mut note = String::new();
    loop {
        let (rows, errors) = load(machines, false);
        let (cols, _) = size();
        clear();
        println!("{}", fit(&format!("pud: {} sessions, {}", rows.len(), session::rollup_rows(rows.iter().map(|r| (&r.s, r.attn)))), cols));
        let now = session::now_ms();
        for (i, r) in rows.iter().enumerate() {
            println!("{}", row_line(i, r, machines.iter().any(|m| m.name == r.machine && !m.is_local()), now, cols));
        }
        errors.iter().for_each(|e| println!("! {e}"));
        if !note.is_empty() {
            println!("* {note}");
        }
        note.clear();
        let Some(line) = prompt("3 read, 3o open, Enter refresh, q quit") else { return 0 };
        match pick(&line, rows.len()) {
            Pick::Refresh => {}
            Pick::Quit => return 0,
            Pick::Bad(why) => note = why,
            Pick::Read(i) => {
                if !show(machines, rows[i].clone()) {
                    return 0;
                }
            }
            Pick::Open(i) => {
                let r = &rows[i];
                let Some(m) = machines.iter().find(|m| m.name == r.machine) else { continue };
                match open(m, &r.s) {
                    ControlFlow::Break(()) => return 0,
                    ControlFlow::Continue(said) => note = said,
                }
                // The owner saw it up to the moment of detaching.
                if note.is_empty()
                    && let Some(new) = again(&load(std::slice::from_ref(m), false).0, r)
                    && let Some(e) = mark_seen(&new.s)
                {
                    note = e;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str) -> Row {
        let s = Session { name: name.into(), cwd: "/home/x/r/website".into(), status_updated_at: 1_000, ..Default::default() };
        Row { machine: "laptop".into(), s, attn: Attention::Waiting, agents: 0, subs: vec![] }
    }

    #[test]
    fn picks_by_number() {
        assert_eq!(pick("3\n", 4), Pick::Read(2));
        assert_eq!(pick("3o\n", 4), Pick::Open(2));
        assert_eq!(pick("3 O", 4), Pick::Open(2));
        assert_eq!(pick("\n", 4), Pick::Refresh);
        assert_eq!(pick("Q", 4), Pick::Quit);
        for bad in ["0", "5", "o", "x", "-1"] {
            assert!(matches!(pick(bad, 4), Pick::Bad(_)), "{bad}");
        }
    }

    #[test]
    fn sends_only_when_told_to() {
        assert_eq!(act("s run the tests\n"), Act::Send("run the tests".into()));
        assert_eq!(act("S Yes"), Act::Send("Yes".into()));
        assert_eq!(act("O"), Act::Open);
        assert_eq!(act(""), Act::Refresh);
        assert_eq!((act("a1"), act("A 12\n")), (Act::Agent(0), Act::Agent(11)));
        for bad in ["s", "s ", "run the tests", "stop", "ok", "a", "a0", "a1x", "all"] {
            assert!(matches!(act(bad), Act::Bad(_)), "{bad}");
        }
    }

    #[test]
    fn a_row_fits_a_phone() {
        let r = row("Signup flow fix for site B and more words");
        let line = row_line(0, &r, false, 61_000, 40);
        assert_eq!(line, " 1 waiting  1m website: Signup flow fix…");
        assert_eq!(line.chars().count(), 40);
        assert!(row_line(0, &r, true, 61_000, 80).contains("laptop/website: "));
        assert!(row_line(0, &Row { agents: 2, ..r.clone() }, false, 61_000, 40).contains(" website (2 agents): Sign"));
        assert_eq!(wrap("abcde", 2), ["ab", "cd", "e"]);
        let mut r = Row { attn: Attention::Busy, ..r };
        r.s.report = Some(crate::report::Report { state: "blocked".into(), ..Default::default() });
        assert_eq!(row_line(0, &r, false, 61_000, 40), " 1 busy     1m website [blocked]: Signu…");
        assert_eq!(fit("a\x1b[2Jb", 10), "a[2Jb");
    }

    #[test]
    fn tail_drops_padding_and_cuts_rules() {
        let text = format!("one\ntwo\n{}\nthree\n\n\n", "─".repeat(200));
        assert_eq!(tail(&text, 3, 10), ["two".to_string(), "─".repeat(10), "three".into()]);
    }
}
