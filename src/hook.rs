//! `pud hook`: Claude Code's `PreToolUse` hook for Bash (docs/build-hook.md). It refuses a heavy build or test that does
//! not go through `pud run-jailed` and says the command that does. It reads the command as a shell would, as far as that
//! takes to see which programs it starts. A guard against accidents, not a security boundary: a script, a Makefile or a
//! variable hides a build from it, and what it does not know it lets go.

use crate::config::{self, Machine};
use crate::heavy::{self, Class, When};
use crate::place::{self, State};
use crate::probe;
use crate::read::quote;
use crate::repofile;
use crate::session::{Json, json_str};
use crate::snap;
use std::path::{Path, PathBuf};

/// The commands of the `PreToolUse` hooks in a Claude settings file, for `pud events --check`; none when it is empty.
pub fn commands(settings: &str) -> Result<Vec<String>, String> {
    fn field(v: Json, k: &str) -> Option<Json> {
        let Json::Obj(o) = v else { return None };
        o.into_iter().find(|f| f.0 == k).map(|f| f.1)
    }
    fn list(v: Option<Json>) -> Vec<Json> {
        if let Some(Json::Arr(a)) = v { a } else { vec![] }
    }
    if settings.trim().is_empty() {
        return Ok(vec![]);
    }
    if field(Json::parse(settings)?, "disableAllHooks") == Some(Json::Bool(true)) {
        return Err("disableAllHooks is set".into());
    }
    let sets = list(field(Json::parse(settings)?, "hooks").and_then(|h| field(h, "PreToolUse")));
    let hooks = sets.into_iter().flat_map(|s| list(field(s, "hooks")));
    Ok(hooks.filter_map(|h| if let Some(Json::Str(c)) = field(h, "command") { Some(c) } else { None }).collect())
}

/// Deeper nesting than this is not looked into.
const DEPTH: u32 = 16;

// The shell, as far as needed.

#[derive(Debug, Default, Clone, PartialEq)]
struct Word {
    text: String,
    /// It holds a variable or a substitution, so `text` is not what the command gets.
    vars: bool,
}

/// One command, with the scripts it holds: `$(…)`, backticks, `<(…)`, or the group it is.
#[derive(Debug, Default)]
struct Cmd {
    words: Vec<Word>,
    inner: Vec<String>,
}

/// Commands joined with `|`, and where they stand in the text.
#[derive(Debug, Default)]
struct Pipe {
    start: usize,
    end: usize,
    cmds: Vec<Cmd>,
    /// It reads or writes a file by `<` or `>`, other than /dev/null.
    file: bool,
}

#[derive(Debug, Default)]
struct Script {
    pipes: Vec<Pipe>,
    /// It is more than commands one after the other: an `if`, a loop, a function, `||`, `&` or `|&`.
    odd: bool,
}

struct Scan<'a> {
    s: &'a str,
    i: usize,
    depth: u32,
    /// The ends of here-documents whose text starts on the next line, and whether tabs before them go.
    docs: Vec<(String, bool)>,
}

impl Scan<'_> {
    fn at(&self, ahead: usize) -> u8 {
        self.s.as_bytes().get(self.i + ahead).copied().unwrap_or(0)
    }

    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    /// Reads up to the end, or the `)` that closes a group.
    fn script(&mut self, group: bool) -> Script {
        let (mut out, mut pipe, mut cmd) = (Script::default(), Pipe::default(), Cmd::default());
        self.depth += 1;
        if self.depth > DEPTH {
            self.i = self.s.len();
        }
        while !self.done() {
            let from = self.i;
            match (self.at(0), self.at(1)) {
                (b' ' | b'\t' | b'\r', _) => self.i += 1,
                (b'\\', b'\n') => self.i += 2,
                (b'#', _) => self.i = self.s[self.i..].find('\n').map_or(self.s.len(), |n| self.i + n),
                (b'\n' | b';', _) | (b'&', 0..=b'=' | b'?'..) | (b'|', b'|') => {
                    let line = self.at(0) == b'\n';
                    out.odd |= self.at(0) == b'|' || self.at(0) == b'&' && self.at(1) != b'&';
                    self.i += if self.at(0) == self.at(1) && !line { 2 } else { 1 };
                    end(&mut out, &mut pipe, &mut cmd);
                    if line {
                        self.skip_docs();
                    }
                }
                (b'|', next) => {
                    out.odd |= next == b'&';
                    self.i += if next == b'&' { 2 } else { 1 };
                    pipe.cmds.push(std::mem::take(&mut cmd));
                }
                (b')', _) => {
                    self.i += 1;
                    if group {
                        break;
                    }
                    // The end of a pattern in a case.
                    (pipe, cmd) = Default::default();
                }
                (b'(', b'(') if cmd.words.is_empty() => self.arithmetic(),
                (b'(', _) => {
                    self.i += 1;
                    let start = self.i;
                    self.script(true);
                    if cmd.words.iter().all(|w| KEYWORDS.contains(&w.text.as_str())) {
                        cmd.inner.push(self.inside(start));
                    } else {
                        // A function, whose body comes next.
                        out.odd = true;
                        cmd = Cmd::default();
                    }
                }
                (b'<' | b'>', b'(') => {
                    self.word(&mut cmd);
                }
                (b'<' | b'>' | b'&', _) => self.redirect(&mut pipe, &mut cmd),
                _ => {
                    let w = self.word(&mut cmd);
                    let number = !w.text.is_empty() && w.text.bytes().all(|c| c.is_ascii_digit());
                    if number && matches!(self.at(0), b'<' | b'>') {
                        continue;
                    }
                    out.odd |= cmd.words.is_empty() && ["if", "for", "while", "until", "case", "select", "function", "{"].contains(&w.text.as_str());
                    cmd.words.push(w);
                }
            }
            if self.i == from {
                self.i += 1; // never here, but a hook must not hang
            }
            let blank = self.s.as_bytes()[from].is_ascii_whitespace() || self.s.as_bytes()[from] == b'#' || self.s[from..].starts_with("\\\n");
            if !blank && !(cmd.words.is_empty() && cmd.inner.is_empty() && pipe.cmds.is_empty() && !pipe.file) {
                if pipe.end == 0 {
                    pipe.start = from;
                }
                pipe.end = self.i;
            }
        }
        end(&mut out, &mut pipe, &mut cmd);
        self.depth -= 1;
        return out;

        fn end(out: &mut Script, pipe: &mut Pipe, cmd: &mut Cmd) {
            pipe.cmds.push(std::mem::take(cmd));
            let mut p = std::mem::take(pipe);
            p.cmds.retain(|c| !c.words.is_empty() || !c.inner.is_empty());
            if !p.cmds.is_empty() {
                out.pipes.push(p);
            }
        }
    }

    /// The text from `start` to the `)` just read.
    fn inside(&self, start: usize) -> String {
        let text = &self.s[start..self.i];
        text.strip_suffix(')').unwrap_or(text).to_string()
    }

    /// `((…))` and `$((…))`, from the first parenthesis.
    fn arithmetic(&mut self) {
        let mut open = 0;
        while !self.done() {
            match self.at(0) {
                b'(' => open += 1,
                b')' => open -= 1,
                _ => {}
            }
            self.i += 1;
            if open == 0 {
                return;
            }
        }
    }

    fn redirect(&mut self, pipe: &mut Pipe, cmd: &mut Cmd) {
        let start = self.i;
        while matches!(self.at(0), b'<' | b'>' | b'&' | b'|') && self.i - start < 3 && !(self.i > start && self.at(1) == b'(') {
            self.i += 1;
        }
        let op = self.s[start..self.i].to_string();
        let tabs = op == "<<" && self.at(0) == b'-';
        if tabs {
            self.i += 1;
        }
        while matches!(self.at(0), b' ' | b'\t') {
            self.i += 1;
        }
        if self.done() || self.at(0) == b'\n' {
            return;
        }
        let to = self.word(cmd).text;
        // `&>` is not the same in every sh.
        let nowhere = to == "/dev/null" && !op.starts_with('&') || op.ends_with('&') && to.bytes().all(|c| c.is_ascii_digit() || c == b'-');
        pipe.file |= !nowhere;
        if op == "<<" {
            self.docs.push((to, tabs));
        }
    }

    /// The text of here-documents: input for a program, not commands.
    fn skip_docs(&mut self) {
        for (end, tabs) in std::mem::take(&mut self.docs) {
            while !self.done() {
                let line = self.s[self.i..].split('\n').next().unwrap_or_default();
                self.i = (self.i + line.len() + 1).min(self.s.len());
                if (if tabs { line.trim_start_matches('\t') } else { line }) == end {
                    break;
                }
            }
        }
    }

    /// One word, unquoted. What it substitutes goes into `cmd.inner`.
    fn word(&mut self, cmd: &mut Cmd) -> Word {
        let (mut w, mut text, mut double) = (Word::default(), Vec::new(), false);
        while !self.done() {
            let c = self.at(0);
            match c {
                b'"' => {
                    double = !double;
                    self.i += 1;
                }
                b'$' if self.at(1) == b'\'' && !double => {
                    self.i += 2;
                    while !self.done() && self.at(0) != b'\'' {
                        self.i += usize::from(self.at(0) == b'\\');
                        text.extend(self.s.as_bytes().get(self.i));
                        self.i += 1;
                    }
                    self.i = (self.i + 1).min(self.s.len());
                    w.vars = true;
                }
                b'\'' if !double => {
                    let end = self.s[self.i + 1..].find('\'').map_or(self.s.len(), |n| self.i + 1 + n);
                    text.extend(&self.s.as_bytes()[self.i + 1..end]);
                    self.i = (end + 1).min(self.s.len());
                }
                b'\\' => {
                    if self.at(1) != b'\n' {
                        if double && !matches!(self.at(1), b'"' | b'\\' | b'$' | b'`') {
                            text.push(b'\\');
                        }
                        text.extend(self.s.as_bytes().get(self.i + 1));
                    }
                    self.i = (self.i + 2).min(self.s.len());
                }
                b'`' => {
                    let (start, mut i) = (self.i + 1, self.i + 1);
                    let b = self.s.as_bytes();
                    while i < b.len() && b[i] != b'`' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    let end = i.min(b.len());
                    cmd.inner.push(self.s.get(start..end).unwrap_or_default().replace("\\`", "`"));
                    w.vars = true;
                    self.i = (end + 1).min(b.len());
                }
                b'$' if self.at(1) == b'(' && self.at(2) == b'(' => {
                    self.i += 1;
                    self.arithmetic();
                    w.vars = true;
                }
                b'$' | b'<' | b'>' if self.at(1) == b'(' && (c == b'$' || !double) => {
                    self.i += 2;
                    let start = self.i;
                    self.script(true);
                    cmd.inner.push(self.inside(start));
                    w.vars = true;
                }
                b'$' if self.at(1) == b'{' => {
                    let end = self.s[self.i..].find('}').map_or(self.s.len(), |n| self.i + n + 1);
                    text.extend(&self.s.as_bytes()[self.i..end]);
                    w.vars = true;
                    self.i = end;
                }
                // An array: its words are no command.
                b'(' if !double && text.ends_with(b"=") => {
                    self.i += 1;
                    self.script(true);
                }
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' if !double => break,
                _ => {
                    w.vars |= c == b'$';
                    text.push(c);
                    self.i += 1;
                }
            }
        }
        w.text = String::from_utf8_lossy(&text).into_owned();
        w
    }
}

fn scan(s: &str) -> Script {
    Scan { s, i: 0, depth: 0, docs: vec![] }.script(false)
}

// What a command is.

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// A build or test that goes through `pud run-jailed`.
    Build,
    /// `cargo check`, or one named test: fine here, unless the machine is critical.
    Quick,
    /// A test or lint that edits the checkout, such as its snapshots: as `Quick`, but it cannot run elsewhere.
    Edit,
    /// No way through pud yet.
    Gradle,
    /// No way through pud yet.
    Browser,
}

/// Programs that start the one after them: the options that take a value, and how many words come before it.
const WRAPPERS: &[(&str, &[&str], usize)] = &[
    ("env", &["-u", "--unset", "-C", "--chdir"], 0),
    ("timeout", &["-s", "--signal", "-k", "--kill-after"], 1),
    ("nice", &["-n", "--adjustment"], 0),
    ("ionice", &["-c", "--class", "-n", "--classdata"], 0),
    ("nohup", &[], 0),
    ("setsid", &[], 0),
    ("exec", &["-a"], 0),
    ("command", &[], 0),
    ("time", &["-o", "--output", "-f", "--format"], 0),
    ("stdbuf", &["-i", "-o", "-e"], 0),
    ("sudo", &["-u", "--user", "-g", "--group", "-D", "--chdir"], 0),
    ("chrt", &[], 1),
    ("taskset", &[], 1),
    ("flock", &["-w", "--timeout", "-E"], 1),
    ("systemd-run", &["-p", "--property", "-u", "--unit", "--slice", "--description"], 0),
    ("xvfb-run", &["-n", "-s", "-e", "-f"], 0),
    ("xargs", &["-n", "-P", "-I", "-L", "-d", "-a", "-s"], 0),
    ("npx", &["-p", "--package"], 0),
    ("bunx", &[], 0),
    ("uvx", &["--from", "--with", "-p", "--python"], 0),
];

/// The words that may come before a command, besides `NAME=value`.
const KEYWORDS: &[&str] = &["if", "then", "elif", "else", "do", "while", "until", "!", "{", "coproc"];

fn assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && !n.starts_with(|c: char| c.is_ascii_digit()) && n.trim_end_matches('+').bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
}

/// Skips options, and the values of those in `valued`.
fn options(words: &[&str], valued: &[&str]) -> usize {
    let mut i = 0;
    while let Some(w) = words.get(i).filter(|w| w.starts_with('-') && w.len() > 1) {
        i += if valued.contains(w) { 2 } else { 1 };
        if *w == "--" {
            break;
        }
    }
    i.min(words.len())
}

/// The words that are neither options nor their values. Those after `--` count too: it leads to more arguments of the tests.
fn plain<'a>(words: &[&'a str], valued: &[&str]) -> Vec<&'a str> {
    let (mut out, mut i) = (vec![], 0);
    while i < words.len() {
        if !words[i].starts_with('-') {
            out.push(words[i]);
        }
        i += if valued.contains(&words[i]) { 2 } else { 1 };
    }
    out
}

/// What the program after wrappers, keywords and variables is, with the name to say; or the script it runs (`sh -c`).
fn classify(words: &[&str]) -> (Option<(Kind, String)>, Option<String>) {
    let mut w = words;
    while let Some(first) = w.first() {
        if KEYWORDS.contains(first) || assignment(first) {
            w = &w[1..];
            continue;
        }
        let name = base(first);
        let Some((_, valued, before)) = WRAPPERS.iter().find(|x| x.0 == name) else { break };
        // `command -v cargo` only looks for it.
        if name == "command" && w.get(1).is_some_and(|a| a.starts_with("-v") || a.starts_with("-V")) {
            return (None, None);
        }
        w = &w[1..];
        w = &w[(options(w, valued) + before).min(w.len())..];
    }
    let Some(first) = w.first() else { return (None, None) };
    let (name, args) = (base(first), &w[1..]);
    if ["sh", "bash", "zsh", "dash", "ksh"].contains(&name) {
        // Its options come before a script's name, and what is after that is the script's.
        let at = options(args, &["-o", "-O", "--rcfile", "--init-file"]);
        let c = args[..at].iter().any(|a| !a.starts_with("--") && a.contains('c'));
        return (None, args.get(at).filter(|_| c).map(|s| s.to_string()));
    }
    if name == "eval" {
        return (None, Some(args.join(" ")));
    }
    let edits = args.iter().any(|a| ["--fix", "-u", "-update", "--snapshot-update"].contains(a) || a.starts_with("--update"));
    let is = program(name, args).map(|(k, what)| (if edits && matches!(k, Kind::Build | Kind::Quick) { Kind::Edit } else { k }, what));
    (is, None)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn program(name: &str, args: &[&str]) -> Option<(Kind, String)> {
    if args.iter().any(|a| ["--help", "-h", "--version", "-V"].contains(a)) {
        return None;
    }
    let quick = |yes: bool| if yes { Kind::Quick } else { Kind::Build };
    let first = |valued: &[&str]| args.get(options(args, valued)).copied().unwrap_or_default();
    let after = |word: &str| args.iter().position(|a| *a == word).map_or(args, |i| &args[i + 1..]);
    match name {
        "cargo" => {
            let args = &args[usize::from(args.first().is_some_and(|a| a.starts_with('+')))..];
            let at = options(args, &["--config", "--color", "-C", "-Z", "--manifest-path"]);
            let (sub, mut rest) = args[at..].split_first()?;
            if *sub == "nextest" {
                let i = rest.iter().position(|a| *a == "run")?;
                rest = &rest[i + 1..];
            }
            let kind = match *sub {
                "build" | "b" | "clippy" => Kind::Build,
                "check" | "c" => Kind::Quick,
                "test" | "t" | "nextest" => {
                    // nextest's `-E 'test(name)'`.
                    let filter = rest.iter().any(|a| a.starts_with("test(") && a.ends_with(')') && a.matches('(').count() == 1);
                    quick(filter || rest.contains(&"--list") || plain(rest, CARGO_VALUES).len() == 1)
                }
                _ => return None,
            };
            Some((kind, format!("cargo {sub}")))
        }
        "go" => {
            let at = options(args, &["-C"]);
            let rest = args[at..].strip_prefix(&["test"])?;
            let run = rest.iter().enumerate().find_map(|(i, a)| match a.trim_start_matches('-').split_once('=') {
                Some(("run" | "test.run", v)) if a.starts_with('-') => Some(v),
                _ if ["-run", "--run", "-test.run"].contains(a) => rest.get(i + 1).copied(),
                _ => None,
            });
            Some((quick(run.is_some_and(|r| !["", ".", ".*"].contains(&r))), "go test".into()))
        }
        "vitest" => {
            let sub = first(&[]);
            if ["watch", "dev", "list", "init"].contains(&sub) || idle(args) {
                return None;
            }
            Some((quick(one_test(if ["run", "related", "bench"].contains(&sub) { after(sub) } else { args })), "vitest".into()))
        }
        "pytest" | "py.test" if args.iter().any(|a| ["--collect-only", "--co"].contains(a)) => None,
        "pytest" | "py.test" => {
            let files = plain(args, PYTEST_VALUES);
            let named = args.iter().any(|a| a.starts_with("-k")) || matches!(files[..], [f] if f.contains("::") || f.ends_with(".py"));
            Some((quick(named), "pytest".into()))
        }
        n if n.starts_with("python") => {
            let at = options(args, &["-X", "-W", "-m"]);
            let m = args[..at].iter().position(|a| *a == "-m")?;
            program(args.get(m + 1).filter(|m| **m == "pytest")?, &args[m + 2..])
        }
        "uv" | "poetry" | "pipenv" | "pdm" => {
            let rest = args[options(args, &["--directory", "--project"])..].strip_prefix(&["run"])?;
            let rest = &rest[options(rest, &["--with", "--extra", "--group", "-p", "--python", "--package", "--env-file"])..];
            program(base(rest.first()?), &rest[1..])
        }
        "npm" | "pnpm" | "yarn" | "bun" => package_script(name, args),
        "gradle" | "gradlew" => {
            let light = ["--stop", "--status", "-v"].iter().any(|a| args.contains(a)) || ["help", "tasks", "projects", "properties"].contains(&first(&["-p", "--project-dir"]));
            (!light).then(|| (Kind::Gradle, "Gradle".into()))
        }
        "agentjail" => (args.first() == Some(&"browser")).then(|| (Kind::Browser, "agentjail browser".into())),
        "agent-browser" => args.iter().any(|a| ["open", "goto", "navigate"].contains(a)).then(|| (Kind::Browser, name.into())),
        "playwright" => ["test", "open", "codegen", "screenshot", "pdf"].contains(&first(&[])).then(|| (Kind::Browser, name.into())),
        "google-chrome" | "google-chrome-stable" => Some((Kind::Browser, name.into())),
        n => heavy::PROGRAMS.iter().any(|p| p.0 == n && p.1 == Class::Browser && p.2 != When::Launcher).then(|| (Kind::Browser, n.into())),
    }
}

/// Options of `cargo test` and of the tests that take a value, so that it is not read as a test's name.
const CARGO_VALUES: &[&str] = &[
    "-p", "--package", "--exclude", "--test", "--bin", "--example", "--bench", "-F", "--features", "--target", "--target-dir", "--manifest-path", "--profile", "-j", "--jobs", "--color",
    "--config", "-Z", "-C", "--message-format", "-E", "--filterset", "--skip", "--format", "--logfile", "--test-threads", "--retries", "-P",
];
const PYTEST_VALUES: &[&str] = &["-k", "-m", "-n", "-p", "-c", "-o", "-r", "-W", "--maxfail", "--tb", "--durations", "--rootdir", "--timeout", "--ignore", "--deselect"];
const JS_VALUES: &[&str] = &["-t", "--testNamePattern", "--test-name-pattern", "-c", "--config", "--project", "--reporter", "-r", "--root", "--dir", "--environment", "--pool", "--timeout", "--preload"];

/// A watcher or dev server: it stays up, which a pud run is not for.
fn idle(args: &[&str]) -> bool {
    args.iter().any(|a| heavy::IDLE_FLAGS.iter().any(|f| a.starts_with(f)) && !a.ends_with("=false"))
}

/// Whether the arguments of a JavaScript test runner name one test, or one file.
fn one_test(args: &[&str]) -> bool {
    let named = args.iter().any(|a| JS_VALUES[..3].iter().any(|n| a.strip_prefix(n).is_some_and(|v| v.is_empty() || v.starts_with('='))));
    // A folder, or a word that many files match, is not one.
    named || matches!(plain(args, JS_VALUES)[..], [f] if !f.contains('*') && base(f).trim_start_matches('.').contains('.'))
}

/// `npm test`, `pnpm run build:web`, `bun test`, or a program run by the manager.
fn package_script(manager: &str, args: &[&str]) -> Option<(Kind, String)> {
    let valued: &[&str] = if manager == "npm" { &["--prefix", "-w", "--workspace"] } else { &["--filter", "-F", "-C", "--dir", "--cwd"] };
    let at = options(args, valued);
    let (mut sub, mut rest) = args[at..].split_first()?;
    if manager == "npm" && ["t", "tst"].contains(sub) {
        sub = &"test";
    } else if ["run", "run-script", "exec", "x", "dlx"].contains(sub) {
        (sub, rest) = rest[options(rest, valued)..].split_first()?;
    }
    if idle(rest) || sub.split(':').any(|p| heavy::IDLE_SUBCOMMANDS.contains(&p)) {
        return None;
    }
    let kind = match sub.split(':').next()? {
        "test" if one_test(rest) => Kind::Quick,
        "test" | "build" => Kind::Build,
        _ => return program(base(sub), rest).filter(|_| ["vitest", "playwright"].contains(&base(sub))),
    };
    let run = if args[at..].first() == Some(sub) { "" } else { "run " };
    Some((kind, format!("{manager} {run}{sub}")))
}

// What to say.

/// Whatever of interest `text` starts, scripts in it included.
fn find(text: &str, depth: u32) -> Vec<(Kind, String)> {
    if depth > DEPTH {
        return vec![];
    }
    scan(text).pipes.iter().flat_map(|p| in_pipe(p, depth)).collect()
}

fn in_pipe(p: &Pipe, depth: u32) -> Vec<(Kind, String)> {
    let mut out = vec![];
    for c in &p.cmds {
        let words: Vec<&str> = c.words.iter().map(|w| w.text.as_str()).collect();
        let (kind, script) = classify(&words);
        out.extend(kind);
        for s in script.iter().chain(&c.inner) {
            out.extend(find(s, depth + 1));
        }
    }
    out
}

/// Shell words that change where the rest runs.
const MOVES: &[&str] = &["cd", "pushd", "popd"];
/// Programs that only read what a build prints.
const FILTERS: &[&str] = &["tail", "head", "grep", "sort", "uniq", "wc", "cut", "tr"];
/// Of `WRAPPERS`, those that do the same in pud's jail.
const SURE_WRAPPERS: &[&str] = &["env", "timeout", "nice", "ionice", "time", "npx", "bunx", "uvx"];

/// How many `cd`s and the like are in `text`, scripts in it included.
fn moves(text: &str, depth: u32) -> usize {
    if depth > DEPTH {
        return 0;
    }
    let of = |c: &Cmd| {
        let words: Vec<&str> = c.words.iter().map(|w| w.text.as_str()).collect();
        let own = words.iter().find(|w| !KEYWORDS.contains(w) && !assignment(w)).is_some_and(|w| MOVES.contains(w));
        usize::from(own) + classify(&words).1.iter().chain(&c.inner).map(|s| moves(s, depth + 1)).sum::<usize>()
    };
    scan(text).pipes.iter().flat_map(|p| &p.cmds).map(of).sum()
}

/// The directory of a pipeline that is `cd` to a plain name.
fn cd(p: &Pipe) -> Option<PathBuf> {
    let [Cmd { words, .. }] = &p.cmds[..] else { return None };
    let [cd, to] = &words[..] else { return None };
    let t = to.text.as_str();
    if cd.text != "cd" || to.vars || p.file || t.is_empty() || t.starts_with('-') || t.contains(['*', '?', '[', '{', '\n']) {
        return None;
    }
    match t.strip_prefix('~') {
        None => Some(t.into()),
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Some(config::home().join(rest.trim_start_matches('/'))),
        _ => None,
    }
}

/// Whether the words mean the same in pud's copy: no variable, script, path outside the checkout or program in a
/// directory that git ignores.
fn same_there(c: &Cmd) -> bool {
    c.inner.is_empty()
        && c.words.iter().all(|w| {
            let t = w.text.as_str();
            let elsewhere = t.split('=').any(|p| p.starts_with(['/', '~'])) || t.split(['/', '=']).any(|p| p == "..") || t.contains("bin/");
            let wrapper = WRAPPERS.iter().any(|x| x.0 == t) && !SURE_WRAPPERS.contains(&t);
            !(w.vars || elsewhere || wrapper || t.contains('{') || KEYWORDS.contains(&t))
        })
}

/// The pipelines after the first `lead` as one word or more for `pud run-jailed`, only when they are builds and nothing else and would do
/// the same in pud's copy.
fn whole(text: &str, script: &Script, lead: usize, dir: &Path) -> Option<String> {
    let rest = &script.pipes[lead..];
    let (mut js, mut python) = (false, false);
    for p in rest {
        let mut builds = 0;
        for c in &p.cmds {
            let words: Vec<&str> = c.words.iter().map(|w| w.text.as_str()).collect();
            match classify(&words).0 {
                Some((Kind::Build | Kind::Quick, what)) => {
                    builds += 1;
                    let by = what.split(' ').next().unwrap_or_default();
                    js |= ["npm", "pnpm", "yarn", "bun", "vitest"].contains(&by);
                    python |= by == "pytest";
                    // The packages of another directory.
                    if js && words.iter().any(|w| ["--prefix", "-C", "--dir", "--cwd"].contains(&w.split('=').next().unwrap_or_default())) {
                        return None;
                    }
                }
                None if FILTERS.contains(words.first()?) => {}
                _ => return None,
            }
            if !same_there(c) {
                return None;
            }
        }
        if script.odd || p.file || builds != 1 {
            return None;
        }
    }
    let text = &text[rest.first()?.start..rest.last()?.end];
    if text.contains('\n') || python && [".venv", "venv"].iter().any(|v| dir.join(v).exists()) {
        return None;
    }
    // A setup of the repo's own runs before the command as it is, but may install something else.
    let packages = |s: &str| s.split(|c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c))).any(|w| ["npm", "pnpm", "yarn", "bun"].contains(&w));
    let own = || snap::find(dir).ok().and_then(|c| repofile::load(&c).ok()?).is_some_and(|f| f.setup.is_some_and(|s| packages(&s.command)));
    if js && !own() && let Some(install) = install(dir)? {
        return Some(quote(&format!("{install} && {text}")));
    }
    let first = text.split(' ').next().unwrap_or_default();
    let plain = text.chars().all(|c| c == ' ' || PLAIN(c)) && !assignment(first) && first != "time";
    Some(if plain { text.to_string() } else { quote(text) })
}

const PLAIN: fn(char) -> bool = |c| c.is_ascii_alphanumeric() || "_-./:,@%+=".contains(c);

/// How the packages of `dir` are installed, since git ignores `node_modules` and pud does not send it. `Some(None)`: there seem
/// to be none; `None`: not sure.
fn install(dir: &Path) -> Option<Option<&'static str>> {
    const LOCKS: [(&str, &str); 6] = [
        ("pnpm-lock.yaml", "pnpm install --frozen-lockfile"),
        ("bun.lock", "bun install --frozen-lockfile"),
        ("bun.lockb", "bun install --frozen-lockfile"),
        ("yarn.lock", "yarn install --frozen-lockfile"),
        ("package-lock.json", "npm ci"),
        ("npm-shrinkwrap.json", "npm ci"),
    ];
    if let Some((_, i)) = LOCKS.iter().find(|(f, _)| dir.join(f).is_file()) {
        return Some(Some(i));
    }
    let above = dir.ancestors().any(|d| d.join("node_modules").exists() || LOCKS.iter().any(|(f, _)| d.join(f).is_file()));
    (!above).then_some(None)
}

/// How to run through pud what of `text` is a build, or `None` when pud cannot: it sends a git checkout. A command to paste only when it
/// surely does what was asked; else what to do, since a wrong one loses work.
fn way(text: &str, cwd: &Path) -> Option<String> {
    let script = scan(text);
    let lead = script.pipes.iter().map_while(cd).count();
    let to = script.pipes.iter().map_while(cd).reduce(|a, b| a.join(b));
    let known = moves(text, 0) == lead && !(script.odd && lead > 0);
    let to = to.filter(|_| known);
    let dir = to.as_ref().map_or(cwd.to_path_buf(), |d| cwd.join(d));
    let there = snap::find(&dir).ok()?;
    if snap::find(cwd).ok().is_none_or(|here| here.common != there.common) {
        return Some(format!("run it with pud run-jailed from a session in {}, since pud takes only the repo that the session is in", there.top.display()));
    }
    let to = to.filter(|_| dir != cwd).map(|d| d.to_string_lossy().into_owned());
    let c = match &to {
        _ if !known => " -C <dir>".to_string(),
        None => String::new(),
        Some(d) if d.chars().all(PLAIN) => format!(" -C {d}"),
        Some(d) => format!(" -C {}", quote(d)),
    };
    let alone = "alone in its own Bash call with timeout 600000";
    if let Some(cmd) = whole(text, &script, lead, &dir).filter(|_| known) {
        let builds = find(text, 0).iter().any(|f| f.1.contains(" build") || f.1 == "cargo b");
        let stays = if builds { " (what it builds stays in pud's copy unless --get <path>)" } else { "" };
        return Some(format!("{alone}{stays}: pud run-jailed{c} -- {cmd}"));
    }
    Some(format!("{alone}, as pud run-jailed{c} -- <the build>, and the rest separately; what it builds stays in pud's copy unless --get <path>, and ignored files such as node_modules are not sent"))
}

/// The answer to a Bash call of `text` in `cwd`: why it is refused, or `None`. `machine` looks at this one, only when
/// the answer hangs on it: whether it is critical, and why it takes no heavy work now; `None` when that is not known.
fn refusal(text: &str, cwd: &Path, machine: impl FnOnce() -> Option<(bool, Option<String>)>) -> Option<String> {
    // A session in pud's own copy: its builds run where pud put them.
    if cwd.starts_with(snap::cache().join("run")) {
        return None;
    }
    let found = find(text, 0);
    let of = |k: Kind| found.iter().find(|f| f.0 == k).map(|f| f.1.as_str());
    let build = of(Kind::Build);
    if let Some(what) = build
        && let Some(way) = way(text, cwd)
    {
        return Some(format!("pud: {what} goes through pud, {way}"));
    }
    let (gradle, browser, quick, edit) = (of(Kind::Gradle), of(Kind::Browser), of(Kind::Quick), of(Kind::Edit));
    build.or(gradle).or(browser).or(quick).or(edit)?;
    let (critical, full) = machine()?;
    // What edits this checkout has to run in it.
    let edit = edit.filter(|_| critical);
    if let Some((what, room)) = build.or(gradle).or(edit).map(|w| (w, "--build")).or(browser.map(|w| (w, "--heavy")))
        && let Some(why) = full
    {
        return Some(format!("pud: no {what} on this machine now: {why}; try again when pud room {room} says there is room"));
    }
    let what = quick.filter(|_| critical)?;
    Some(format!("pud: this machine is critical, so {what} goes elsewhere too, {}", way(text, cwd)?))
}

/// The JSON with which a `PreToolUse` hook denies a call; the session reads `why`.
pub fn deny(why: &str) -> String {
    format!("{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":{}}}}}", json_str(why))
}

/// `pud hook`, with the call as JSON on stdin. Always exit 0: whatever goes wrong lets the call go and is said on stderr,
/// since a hook that fails the other way would stop every Bash call of every session, also those that repair it.
pub fn run(config: &Path) -> i32 {
    let mut text = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut text);
    let Some((command, cwd)) = bash_call(&text) else { return 0 };
    let machine = || {
        look(config).inspect_err(|e| eprintln!("pud: hook: {e}; the call may go")).ok()
    };
    if let Some(why) = refusal(&command, &cwd, machine) {
        println!("{}", deny(&why));
    }
    0
}

/// The command and directory of a Bash call, or `None` for another tool or what is no hook's input.
fn bash_call(text: &str) -> Option<(String, PathBuf)> {
    let Ok(Json::Obj(call)) = Json::parse(text) else {
        eprintln!("pud: hook: no JSON of a tool call on stdin; the call may go");
        return None;
    };
    let get = |o: &[(String, Json)], k: &str| o.iter().find(|f| f.0 == k).and_then(|f| if let Json::Str(s) = &f.1 { Some(s.clone()) } else { None });
    if get(&call, "tool_name")? != "Bash" {
        return None;
    }
    let command = call.iter().find_map(|(k, v)| match v {
        Json::Obj(input) if k == "tool_input" => get(input, "command"),
        _ => None,
    })?;
    Some((command, get(&call, "cwd").map(PathBuf::from).or_else(|| std::env::current_dir().ok())?))
}

fn look(config: &Path) -> Result<(bool, Option<String>), String> {
    let cfg = config::load(config)?;
    let m: &Machine = cfg.machines.iter().find(|m| m.is_local()).ok_or("this machine is not in the config")?;
    let p = probe::run(m);
    if let Err(e) = &p {
        return Err(e.clone());
    }
    let critical = p.as_ref().is_ok_and(|p| place::strain(p) == State::Critical);
    let full = place::run_refusal(m, &p, &[]).filter(|r| ["load", "budget", "sessions-only"].contains(&r.kind));
    Ok((critical, full.map(|r| r.why)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn kinds(s: &str) -> Vec<Kind> {
        find(s, 0).into_iter().map(|f| f.0).collect()
    }

    #[test]
    fn heavy_builds_and_tests_are_seen() {
        for s in [
            "cargo build", "cargo b --release", "cargo test", "cargo clippy --all-targets", "cargo +nightly --locked test --workspace", "/usr/bin/cargo test", "cargo test -p pud --lib",
            "cargo test --test cli -- --nocapture", "cargo test one two", "cargo nextest run", "cargo test -- --test-threads 1", "cargo test --no-fail-fast -j 2",
            "npm test", "npm t", "npm run build", "npm --prefix web run test:unit", "pnpm build", "pnpm --filter web test", "pnpm -r run build", "bun test", "bun run build", "yarn build:prod", "npm test -- --coverage",
            "vitest", "vitest run", "npx vitest run src", "npx -y vitest", "pnpm exec vitest run", "pnpm vitest --run", "bunx vitest", "node_modules/.bin/vitest run",
            "pytest", "pytest -x tests", "python3 -m pytest -q", ".venv/bin/python -X dev -m pytest", "uv run pytest", "uv run --with x python -m pytest", "pytest -m slow",
            "go test ./...", "go test -run . ./...", "go -C svc test ./...",
            // Around it.
            "cd x && cargo test", "cd x; cargo build", "git pull && cargo test && git push", "FOO=1 BAR='a b' cargo test", "env -u X FOO=1 cargo test", "timeout 600 cargo test", "timeout -k 5 --signal=KILL 10m nice -n 19 cargo test",
            "nice -19 ionice -c 3 cargo build", "time cargo build", "cargo test 2>&1 | tail -20", "yes | cargo test", "cargo test &", "cargo test > /dev/null 2>&1", "2>/dev/null cargo test", "echo a\ncargo test", "cargo \\\n  test",
            "(cd x && cargo test)", "{ cargo test; }", "if cargo test; then echo ok; fi", "for i in 1 2; do cargo test; done", "! cargo test", "if (cargo test); then :; fi", "t() { cargo test; }; t",
            "echo $(cargo test)", "echo \"$(cargo test 2>&1)\"", "x=`cargo test`", "diff <(cargo test) y", "bash -c 'cargo test'", "bash -lc \"cd x && cargo test\"", "sh -ec 'npm test'", "eval 'cargo test'", "ls | xargs -n 1 cargo test", "sudo -u me cargo build",
            "cat <<'EOF' > f\ntext\nEOF\ncargo test", "echo $((1 << 2)); cargo test", "case $x in a) cargo test;; esac", "echo it\\'s; cargo test", "\"cargo\" 'test'",
            "pud run-jailed -- cargo fetch && cargo test", "bash -o pipefail -c 'cargo test | tail'", "git commit -m $'don\\'t'; cargo test",
        ] {
            assert!(kinds(s).contains(&Kind::Build), "{s}: {:?}", scan(s));
        }
    }

    #[test]
    fn quoted_text_wrapped_commands_and_light_ones_are_left_alone() {
        for s in [
            "", "ls", "cargo", "cargo fmt", "cargo metadata", "cargo test --help", "cargo --version", "cargo run", "npm install", "npm run lint", "pnpm dev", "npm run test:watch", "vitest watch", "npm run build -- --watch", "go vet ./...", "go mod tidy",
            "echo cargo test", "echo 'x && cargo test'", "echo \"x; cargo test\"", "echo x \\; cargo test", "grep -rn 'cargo build' .", "rg \"npm test\" docs | head", "git commit -m 'fix: cargo test; cargo build'",
            "git commit -m \"$(cat <<'EOF'\nfix: x\n\ncargo test\nEOF\n)\"", "cat > run.sh <<EOF\ncargo test\nEOF", "cat <<-EOF\n\tcargo test\n\tEOF\nls", "cat <<A <<B\ncargo test\nA\ncargo test\nB",
            "ls # cargo test", "# cargo test\nls", "ls #'\n", "a=(cargo test)", "echo ${x:-cargo test}", "command -v cargo test", "which cargo", "ssh host cargo test", "pkill -f 'cargo test'", "bash script.sh", "bash -x cargo",
            "pud run-jailed -- cargo test", "pud run-jailed -- 'cd x && cargo test 2>&1 | tail'", "cd x && pud run --on desktop -- cargo test", "pud run-jailed --on desktop --offline --clean -- \"cargo test 2>&1 | grep -E '^test result'\"",
            "agentjail --browser web", "agent-browser close", "playwright install", "./gradlew --stop", "gradle --version",
            "git commit -m $'fix: don\\'t; cargo test'", "bash x.sh -c 'cargo test'", "pytest --collect-only", "pytest --co -q", "cargo test -- --help",
        ] {
            assert_eq!(kinds(s), [], "{s}: {:?}", scan(s));
        }
    }

    #[test]
    fn a_check_or_one_named_test_is_quick() {
        for s in [
            "cargo check", "cargo check --tests -j2", "cargo c", "cargo test hook::tests::one", "cargo test -j 2 --test cli one_name", "cargo test --lib one -- --exact --nocapture", "cargo test -- one", "cargo nextest run one", "cargo nextest run -E 'test(foo)'", "cargo test -- --list",
            "bun test src/a.test.ts", "bun test -t 'adds two'", "npm test -- src/a.test.ts", "npx vitest run src/a.test.ts", "vitest run -t=adds", "pytest tests/test_a.py", "pytest -x tests/test_a.py::test_b", "pytest -k one", "go test -run TestOne ./pkg", "go test -run=TestOne",
        ] {
            assert_eq!(kinds(s), [Kind::Quick], "{s}");
        }
    }

    #[test]
    fn gradle_and_browsers_are_known() {
        for s in ["./gradlew assembleDebug", "cd app && gradle test", "bash -c './gradlew lint'"] {
            assert_eq!(kinds(s), [Kind::Gradle], "{s}");
        }
        for s in ["agentjail browser web --web", "agent-browser --session x open https://example.com", "npx playwright test", "pnpm playwright test", "chromium --headless x", "/usr/bin/firefox", "google-chrome-stable x"] {
            assert_eq!(kinds(s), [Kind::Browser], "{s}");
        }
    }

    /// A repo with `sub`, `a b` and `web`, and another repo beside it.
    fn repos(name: &str) -> Scratch {
        let dir = Scratch::new(name);
        for d in ["repo/.git", "repo/sub", "repo/a b/c", "repo/web", "other/.git", "none"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        dir
    }

    #[test]
    fn a_command_to_paste_is_given_only_when_it_is_the_same() {
        let dir = repos("paste");
        let repo = dir.join("repo");
        let told = |s: &str| refusal(s, &repo, || None).unwrap_or_else(|| panic!("{s} goes"));
        let at = repo.display();
        for (s, want) in [
            ("cargo test", "-- cargo test"),
            ("cargo  test --test cli=x -j2 # all", "-- cargo  test --test cli=x -j2"),
            ("timeout 600 cargo test", "-- timeout 600 cargo test"),
            ("time cargo build", "-- 'time cargo build'"),
            ("cargo test 2>&1 | tail -20", "-- 'cargo test 2>&1 | tail -20'"),
            ("cargo test > /dev/null 2>&1", "-- 'cargo test > /dev/null 2>&1'"),
            ("FOO=1 cargo test", "-- 'FOO=1 cargo test'"),
            ("cargo test 'a b' c", r"-- 'cargo test '\''a b'\'' c'"),
            ("cargo build && cargo test | tail", "-- 'cargo build && cargo test | tail'"),
            ("cargo check; cargo test", "-- 'cargo check; cargo test'"),
            ("cd sub && cargo test", "-C sub -- cargo test"),
            ("cd 'a b'; cd c && cargo test", "-C 'a b/c' -- cargo test"),
            (&format!("cd {at} && cargo test"), "-- cargo test"),
            ("npm test", "-- npm test"),
            ("uv run pytest", "-- uv run pytest"),
        ] {
            let why = told(s);
            let stays = if s.contains("build") { " (what it builds stays in pud's copy unless --get <path>)" } else { "" };
            assert!(why.ends_with(&format!("alone in its own Bash call with timeout 600000{stays}: pud run-jailed {want}")), "{s}: {why}");
            assert_eq!(find(why.split_once(": pud run-jailed").unwrap().1, 0), [], "what it says is let through");
        }
        for (s, c) in [
            // Not sure where.
            ("cd \"$D/x\" && cargo test", " -C <dir>"), ("cd $(git rev-parse --show-toplevel)/sub && cargo test", " -C <dir>"), ("pushd sub && cargo test", " -C <dir>"), ("cd -- sub && cargo test", " -C <dir>"),
            ("cd - && cargo test", " -C <dir>"), ("cd s* && cargo test", " -C <dir>"), ("(cd sub && cargo test)", " -C <dir>"), ("bash -c 'cd sub && cargo test'", " -C <dir>"), ("ls; cd sub; cargo test", " -C <dir>"),
            ("cd sub || cd web; cargo test", " -C <dir>"), ("cd sub && cargo build; cd ../web; cargo test", " -C <dir>"), ("if cd sub; then cargo test; fi", " -C <dir>"), ("X=1 cd sub; cargo test", " -C <dir>"),
            // More than a build.
            ("cargo build --release && cp target/release/pud ~/.local/bin/", ""), ("cd sub && cargo build && ls target", " -C sub"), ("export X=1; cargo test", ""), ("set -o pipefail; cargo test | tail", ""), ("git stash; cargo test; git stash pop", ""),
            ("source .venv/bin/activate && pytest", ""), ("P=pud; cargo build -p \"$P\"", ""), ("if cargo test; then git commit -am x; fi", ""), ("cargo test > out.txt; git add -A; git commit", ""), ("cargo test > out.txt", ""), ("cargo test | tee out", ""),
            ("cargo test && git push", ""), ("echo $(cargo test)", ""), ("for i in 1 2; do cargo test; done", ""), ("cargo test < in", ""), ("cargo test &", ""), ("cargo test || true", ""), ("cargo test |& tail", ""), ("cargo test &>/dev/null", ""),
            // Not the same there.
            ("cargo test -p $P", ""), ("cargo test -p pud --target-dir /tmp/x", ""), ("cargo test --manifest-path=../x/Cargo.toml", ""), ("sudo cargo build", ""), ("! cargo test", ""), (".venv/bin/pytest", ""), ("npm --prefix web test", ""), ("cargo \\\n test", ""),
        ] {
            let why = told(s);
            assert!(why.contains(&format!("as pud run-jailed{c} -- <the build>, and the rest separately; what it builds stays in pud's copy unless --get <path>")) && !why.contains('\n'), "{s}: {why}");
        }
        for s in [format!("cd {} && cargo test", dir.join("other").display()), "cd ../other; cargo test".into()] {
            assert!(told(&s).ends_with(&format!("from a session in {}, since pud takes only the repo that the session is in", dir.join("other").canonicalize().unwrap().display())), "{}", told(&s));
        }
        // node_modules is not sent; where the lockfile is above or missing, what to install is not sure.
        std::fs::write(repo.join("web/pnpm-lock.yaml"), "").unwrap();
        std::fs::create_dir_all(repo.join("web/src")).unwrap();
        assert!(told("cd web && CI=1 pnpm test").ends_with("-C web -- 'pnpm install --frozen-lockfile && CI=1 pnpm test'"));
        assert!(told("cd web/src && pnpm test").contains("-C web/src -- <the build>"));
        // The repo's own setup runs by itself, wherever the lockfile is.
        std::fs::write(repo.join("pud.toml"), "setup = \"cd web && pnpm install\"\n").unwrap();
        assert!(told("cd web && CI=1 pnpm test").ends_with("-C web -- 'CI=1 pnpm test'"));
        assert!(told("cd web/src && pnpm test").ends_with("-C web/src -- pnpm test"));
        // One that installs something else leaves the packages to the command.
        std::fs::write(repo.join("pud.toml"), "setup = \"uv sync\"\n").unwrap();
        assert!(told("cd web && CI=1 pnpm test").ends_with("-C web -- 'pnpm install --frozen-lockfile && CI=1 pnpm test'"));
        std::fs::remove_file(repo.join("pud.toml")).unwrap();
        std::fs::create_dir(repo.join(".venv")).unwrap();
        assert!(told("pytest").contains("-- <the build>"));
    }

    #[test]
    fn nothing_makes_it_panic() {
        for s in ["'", "\"", "\\", "$(", "`", "((", "$((", "${", "<<", "<<<", ">", "<<E", "<<E\n", ")", "|", "é\\é`é\\", "&>", "x=(", "2>", "a\\\n", "f(", "$'", "$'\\", "$'é\\é"] {
            for t in [s.to_string(), format!("cargo test {s}"), format!("{s} cargo test"), s.repeat(100)] {
                let _ = refusal(&t, Path::new("."), || None);
            }
        }
    }

    #[test]
    fn only_a_short_machine_refuses_what_has_no_way_through_pud() {
        let dir = repos("short");
        let repo = dir.join("repo");
        let ask = |s: &str, critical, full: Option<&str>| refusal(s, &repo, || Some((critical, full.map(String::from))));
        let calm = |s: &str| ask(s, false, None);
        assert!(ask("cargo test", true, Some("critical: x")).unwrap().ends_with("pud run-jailed -- cargo test"));
        // Quick ones only when it is critical, not for a spent budget.
        assert_eq!((calm("cargo check"), ask("cargo check", false, Some("full: 1 build"))), (None, None));
        assert!(ask("cargo check -j2 | tail", true, Some("critical: x")).unwrap().ends_with("pud run-jailed -- 'cargo check -j2 | tail'"));
        // What edits the checkout is not sent away.
        for s in ["cargo clippy --fix", "npm test -- -u", "vitest run --update", "pytest --snapshot-update", "go test ./... -update"] {
            assert_eq!((calm(s), ask(s, false, Some("full: 1 build"))), (None, None), "{s}");
            let why = ask(s, true, Some("critical: x")).unwrap();
            assert!(why.contains("pud room --build") && !why.contains("run-jailed"), "{why}");
        }
        for (s, room) in [("./gradlew build", "--build"), ("agentjail browser web", "--heavy")] {
            assert_eq!(calm(s), None);
            assert_eq!(refusal(s, &repo, || None), None, "a look that failed lets it go");
            let why = ask(s, false, Some("full: 1 build, heavy budget 1")).unwrap();
            assert!(why.contains("now: full: 1 build, heavy budget 1; ") && why.contains(&format!("pud room {room} ")) && !why.contains("run-jailed"), "{why}");
        }
        // Outside a checkout pud has nothing to send, so a build is as Gradle is.
        assert_eq!(refusal("cargo test", &dir.join("none"), || Some((false, None))), None);
        assert!(refusal("cargo test", &dir.join("none"), || Some((false, Some("full: x".into())))).unwrap().contains("pud room --build"));
        // In a copy of pud's own a session builds as it likes.
        assert_eq!(refusal("cargo test", &snap::cache().join("run/x-1/sub"), || Some((true, Some("critical".into())))), None);
    }
}
