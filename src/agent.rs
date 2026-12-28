//! Which agent a process is, from its name and arguments: the rule for a tmux pane with no
//! session file (pi-run, opencode, anything else), read from the pane's foreground process.
//!
//! Ported to Rust from Heeler's `plugin/helper/core/agent-rule.js` at commit 1d3750a
//! (https://github.com/ZingerLittleBee/heeler), the part that names a program (`read`,
//! `programOf` and their helpers). Copyright the Heeler authors, licensed under the Apache
//! License, Version 2.0; the licence text is in `third_party/heeler/LICENSE`. You may not use this
//! file except in compliance with the License. Distributed on an "AS IS" BASIS, WITHOUT
//! WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//!
//! Changed from the original by pud: rewritten in Rust; Program Status reports, the launch
//! fallback, the PowerShell title check and generic kinds are left out (pud has no reports, so a
//! pane is an agent only when its foreground is a program this table knows); `goose`, `aider`
//! and `pi-run` were added to the kinds. Its test cases are a derived subset of Heeler's
//! `plugin/test-vectors/herdr-core-agent-rule-v1.json`, in `third_party/heeler/`.

/// What a process runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// A shell at its prompt, or nothing: no agent.
    Shell,
    /// An agent this table knows, by kind (`claude`, `pi`, `opencode`…).
    Known(String),
    /// Some other program, by name.
    Other(String),
}

/// Heeler's SupportedAgentKind, plus pud's own: goose, aider and pi-run.
const KINDS: &[&str] = &[
    "pi", "claude", "codex", "gemini", "cursor", "devin", "agy", "cline", "omp", "mastracode", "opencode", "copilot", "kimi",
    "kiro", "droid", "amp", "grok", "hermes", "kilo", "qodercli", "maki", "muse", "qwen", "goose", "aider", "pi-run",
];

const ALIASES: &[(&str, &str)] = &[
    ("claude-code", "claude"),
    ("claude code", "claude"),
    ("pi-cli", "pi"),
    ("cursor-agent", "cursor"),
    ("kiro-cli", "kiro"),
    ("antigravity", "agy"),
    ("github-copilot", "copilot"),
    ("grok-build", "grok"),
];

const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh", "nu", "elvish", "xonsh", "tcsh", "csh", "ion", "pwsh", "powershell", "cmd"];
const INTERPRETERS: &[&str] = &["node", "nodejs", "bun", "deno", "python", "python3", "ruby"];

/// Wrapper bodies whose arguments are the command to run.
const WRAPPER_BODIES: &[&str] = &[
    "\"$@\"; exec \"$0\" -i",
    "\"$@\"; exec \"${SHELL:-sh}\" -i",
    "command $argv[2..]; exec $argv[1] -i",
    "exec \"$@\"",
    "exec $argv[2..]",
];
/// Options of a shell that take the next argument, which is no script.
const SHELL_VALUE_OPTIONS: &[&str] = &["--rcfile", "--init-file", "--init-command", "-C", "-o", "+o", "-O", "+O"];
/// What leads a command and is not the program.
const COMMAND_PREFIXES: &[&str] = &["exec", "command", "builtin", "nohup", "noglob"];
/// Commands that set a line up for the one after them.
const SETUP_COMMANDS: &[&str] = &["cd", "pushd", "export", "unset", "set", "source", ".", ":", "true", "umask", "ulimit", "trap"];

/// Script entry points named for their package, not for the program.
const ENTRY_POINTS: &[(&[&str], &str)] = &[
    (&["@anthropic-ai", "claude-code", "cli.js"], "claude"),
    (&["@google", "gemini-cli", "dist", "index.js"], "gemini"),
    (&["@mariozechner", "pi-coding-agent", "dist", "cli.js"], "pi"),
    (&["@earendil-works", "pi-coding-agent", "dist", "cli.js"], "pi"),
    (&["@earendil-works", "pi-coding-agent", "dist", "bundle", "cli.js"], "pi"),
    (&["@openai", "codex", "bin", "codex.js"], "codex"),
];
/// `npm exec` and its alias `npm x`, which `npx` runs.
const PACKAGE_RUNNER_COMMANDS: &[&str] = &["exec", "x"];
/// Options of `npx` and `npm exec` that take no value.
const PACKAGE_RUNNER_FLAGS: &[&str] = &["-y", "--yes", "--no", "--prefer-offline", "--prefer-online", "--offline", "-q", "--quiet", "--silent"];
/// Options that name the package whose command runs.
const PACKAGE_OPTIONS: &[&str] = &["-p", "--package"];
/// npm packages whose name is not their program's.
const PACKAGES: &[(&str, &str)] = &[
    ("@anthropic-ai/claude-code", "claude"),
    ("@google/gemini-cli", "gemini"),
    ("@mariozechner/pi-coding-agent", "pi"),
    ("@earendil-works/pi-coding-agent", "pi"),
    ("@openai/codex", "codex"),
    ("opencode-ai", "opencode"),
    ("@opencode/cli", "opencode"),
];
const INTERPRETER_FLAGS: &[&str] = &["--no-warnings", "--enable-source-maps", "--experimental-strip-types", "-u", "-B"];
const INTERPRETER_VALUE_OPTIONS: &[&str] = &["-r", "--require", "--import", "--loader", "--experimental-loader"];
const POWERSHELL_QUOTES: &[char] = &['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];

const MAXIMUM_DEPTH: usize = 8;

fn has(list: &[&str], s: &str) -> bool {
    list.contains(&s)
}

fn known(kind: &str) -> Program {
    Program::Known(kind.to_string())
}

fn other(name: &str) -> Program {
    Program::Other(name.to_string())
}

fn path_components(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).collect()
}

/// The last path component, in lower case, with a login shell's `-` and a Windows executable's extension gone.
pub fn base_name(path: &str) -> String {
    let mut name = path_components(path).last().copied().unwrap_or("").trim_start_matches('-').to_lowercase();
    for suffix in [".exe", ".cmd"] {
        if let Some(s) = name.strip_suffix(suffix) {
            name = s.to_string();
        }
    }
    name
}

pub fn known_kind(name: &str) -> Option<&'static str> {
    if let Some((_, k)) = ALIASES.iter().find(|(a, _)| *a == name) {
        return Some(k);
    }
    KINDS.iter().find(|k| **k == name).copied()
}

fn script_program(path: &str) -> Program {
    let components: Vec<String> = path_components(path).iter().map(|p| p.to_lowercase()).collect();
    let Some(last) = components.last() else { return other(path) };
    for (suffix, kind) in ENTRY_POINTS {
        if suffix.len() <= components.len() && components[components.len() - suffix.len()..].iter().zip(suffix.iter()).all(|(a, b)| a == b) {
            return known(kind);
        }
    }
    let stem = [".js", ".mjs", ".cjs", ".ts", ".py", ".rb", ".sh"]
        .iter()
        .find_map(|ext| last.strip_suffix(ext))
        .unwrap_or(last);
    match known_kind(stem) {
        Some(k) => known(k),
        None => other(stem),
    }
}

/// Only the script position counts: `node server.js claude` is `server`. An option this does not
/// know may take a value, so it leaves the interpreter as the program.
fn read_interpreter(args: &[String], name: &str) -> Program {
    let mut index = 1;
    if (name == "bun" || name == "deno") && args.get(1).is_some_and(|a| a == "run") {
        index = 2;
    }
    while index < args.len() {
        let a = args[index].as_str();
        if a == "--" {
            index += 1;
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        if has(INTERPRETER_FLAGS, a) {
            index += 1;
        } else if has(INTERPRETER_VALUE_OPTIONS, a) {
            index += 2;
        } else {
            return other(name);
        }
    }
    if index < args.len() { script_program(&args[index]) } else { other(name) }
}

/// `-c`, or several short options ending in it, as `-ic` and `-lc`.
fn is_command_option(a: &str) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a.contains('c') && a[1..].chars().all(char::is_alphabetic)
}

fn is_assignment(word: &str) -> bool {
    match word.find('=') {
        Some(eq) if eq > 0 => word[..eq].chars().all(|c| c.is_alphanumeric() || c == '_'),
        _ => false,
    }
}

/// One command's words without assignments, prefixes and `env`'s own.
fn command_words(words: &[String]) -> &[String] {
    let mut rest = words;
    while let Some(word) = rest.first() {
        if is_assignment(word) || has(COMMAND_PREFIXES, word) {
            rest = &rest[1..];
        } else if word == "env" {
            rest = &rest[1..];
            while rest.first().is_some_and(|w| w.starts_with('-')) {
                rest = &rest[1..];
            }
        } else {
            break;
        }
    }
    rest
}

/// A shell line's commands as words, quotes resolved and cut at each operator.
fn shell_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = vec![];
    let mut words: Vec<String> = vec![];
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    fn end_word(words: &mut Vec<String>, word: &mut String, in_word: &mut bool) {
        if *in_word {
            words.push(std::mem::take(word));
        }
        word.clear();
        *in_word = false;
    }
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                escaped = true;
            } else {
                word.push(c);
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            in_word = true;
        } else if c == '\\' {
            escaped = true;
            in_word = true;
        } else if c == ' ' || c == '\t' {
            end_word(&mut words, &mut word, &mut in_word);
        } else if "\n;&|()".contains(c) {
            end_word(&mut words, &mut word, &mut in_word);
            if !words.is_empty() {
                commands.push(std::mem::take(&mut words));
            }
        } else {
            word.push(c);
            in_word = true;
        }
    }
    end_word(&mut words, &mut word, &mut in_word);
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}

/// The program of a `sh -c` line: its first command past any setup. `echo claude` is `echo`.
fn read_line(line: &str, depth: usize) -> Program {
    let all = shell_commands(line);
    let commands: Vec<&[String]> = all.iter().map(|w| command_words(w)).filter(|w| !w.is_empty()).collect();
    for (position, words) in commands.iter().enumerate() {
        if has(SETUP_COMMANDS, &words[0]) && position < commands.len() - 1 {
            continue;
        }
        return read_at(words, depth);
    }
    Program::Shell
}

/// `& 'prog' 'arg'` read back: each word quoted, a quote inside one doubled.
fn power_shell_words(line: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = line.strip_prefix("& ")?.chars().collect();
    let mut words = vec![];
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' ' {
            i += 1;
            continue;
        }
        if !POWERSHELL_QUOTES.contains(&chars[i]) {
            return None;
        }
        i += 1;
        let mut word = String::new();
        while i < chars.len() {
            if POWERSHELL_QUOTES.contains(&chars[i]) {
                if !chars.get(i + 1).is_some_and(|c| POWERSHELL_QUOTES.contains(c)) {
                    break;
                }
                i += 1;
            }
            word.push(chars[i]);
            i += 1;
        }
        i += 1;
        words.push(word);
    }
    Some(words)
}

/// `-NoExit` as PowerShell takes it: any case, `-`, `--` or `/`, and cut short as far as `-NoE`.
fn is_no_exit_option(a: &str) -> bool {
    let option = a.to_lowercase();
    let Some(prefix) = ["--", "-", "/"].into_iter().find(|p| option.starts_with(p)) else { return false };
    let name = &option[prefix.len()..];
    name.chars().count() >= 3 && "noexit".starts_with(name)
}

fn read_power_shell(args: &[String], name: &str, depth: usize) -> Program {
    let option = args.iter().position(|a| ["-command", "-c"].contains(&a.to_lowercase().as_str()));
    let options = &args[1.min(args.len())..option.unwrap_or(args.len()).max(1)];
    let Some(option) = option else {
        if options.iter().any(|a| !a.starts_with('-') && !is_no_exit_option(a)) {
            return other(name);
        }
        return if options.iter().any(|a| is_no_exit_option(a)) { other(name) } else { Program::Shell };
    };
    let Some(body) = args.get(option + 1) else { return Program::Shell };
    let line = body.strip_suffix("; exit $LASTEXITCODE").unwrap_or(body);
    match power_shell_words(line) {
        Some(words) => read_at(&words, depth + 1),
        None => other(name),
    }
}

/// A wrapper, a line or a script is what the shell runs. A shell with options alone is the prompt.
fn read_shell(args: &[String], name: &str, depth: usize) -> Program {
    if name == "pwsh" || name == "powershell" {
        return read_power_shell(args, name, depth);
    }
    let mut index = 1;
    while index < args.len() {
        let a = args[index].as_str();
        if name == "cmd" && ["/c", "/k"].contains(&a.to_lowercase().as_str()) {
            return read_at(&args[index + 1..], depth + 1);
        }
        if is_command_option(a) {
            let Some(body) = args.get(index + 1) else { return Program::Shell };
            // After the body comes `$0`, then the command.
            if has(WRAPPER_BODIES, body) {
                return read_at(args.get(index + 3..).unwrap_or(&[]), depth + 1);
            }
            return read_line(body, depth + 1);
        }
        if has(SHELL_VALUE_OPTIONS, a) {
            index += 2;
        } else if a.starts_with('-') || a.starts_with('+') {
            index += 1;
        } else {
            return script_program(a);
        }
    }
    Program::Shell
}

/// npm retitles itself `npm exec claude`, one word holding the rest: its words, when it is one.
fn package_runner_title(word: &str) -> Option<Vec<String>> {
    let words: Vec<String> = word.split(' ').filter(|p| !p.is_empty()).map(String::from).collect();
    if words.len() < 2 {
        return None;
    }
    let runner = words[0] == "npx" || (words[0] == "npm" && has(PACKAGE_RUNNER_COMMANDS, &words[1]));
    runner.then_some(words)
}

/// A package spec's name, without its version: `@scope/name@1.2.3` is `@scope/name`.
fn package_name(spec: &str) -> String {
    let lowered = spec.to_lowercase();
    let from = if lowered.starts_with('@') { 1 } else { 0 };
    match lowered[from..].find('@') {
        Some(at) => lowered[..from + at].to_string(),
        None => lowered,
    }
}

/// `npx [options] <package or command> [arguments]`: the agent the package or command names.
fn read_package_runner(args: &[String], name: &str, depth: usize) -> Program {
    let mut index = 0;
    let mut names_a_command = false;
    while index < args.len() {
        let a = args[index].as_str();
        if a == "--" {
            index += 1;
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        if has(PACKAGE_RUNNER_FLAGS, a) {
            index += 1;
        } else if has(PACKAGE_OPTIONS, a) {
            names_a_command = true;
            index += 2;
        } else if a.starts_with("--package=") {
            names_a_command = true;
            index += 1;
        } else {
            return other(name);
        }
    }
    let Some(word) = args.get(index) else { return other(name) };
    if names_a_command || (word.contains('/') && !word.starts_with('@')) || word.contains('\\') {
        return read_at(std::slice::from_ref(word), depth + 1);
    }
    let pkg = package_name(word);
    let command = pkg.rsplit('/').next().unwrap_or("").to_string();
    let kind = PACKAGES.iter().find(|(p, _)| *p == pkg).map(|(_, k)| *k).or_else(|| known_kind(&command));
    match kind {
        Some(k) => known(k),
        None => other(if command.is_empty() { name } else { &command }),
    }
}

/// What a process with these arguments runs.
pub fn read(args: &[String]) -> Program {
    read_at(args, 0)
}

fn read_at(args: &[String], depth: usize) -> Program {
    if depth >= MAXIMUM_DEPTH || args.is_empty() {
        return Program::Shell;
    }
    if args[1..].iter().all(String::is_empty)
        && let Some(title) = package_runner_title(&args[0])
    {
        return read_at(&title, depth + 1);
    }
    let name = base_name(&args[0]);
    if has(SHELLS, &name) {
        return read_shell(args, &name, depth);
    }
    if has(INTERPRETERS, &name) {
        return read_interpreter(args, &name);
    }
    if name == "npx" {
        return read_package_runner(&args[1..], &name, depth);
    }
    if name == "npm" && args.len() > 1 && has(PACKAGE_RUNNER_COMMANDS, &args[1]) {
        return read_package_runner(&args[2..], &name, depth);
    }
    match known_kind(&name) {
        Some(k) => known(k),
        None => other(&name),
    }
}

/// A foreground process by its name (`/proc/<pid>/comm`) and arguments (`cmdline`). A process
/// whose arguments say nothing known can still be known by its name, as a native install running
/// from a versioned path is.
pub fn program_of(name: &str, argv: &[String]) -> Program {
    if argv.is_empty() {
        return if name.is_empty() { Program::Shell } else { read(&[name.to_string()]) };
    }
    match read(argv) {
        Program::Other(o) => match known_kind(&base_name(name)) {
            Some(k) => known(k),
            None => Program::Other(o),
        },
        p => p,
    }
}

/// The agent kind a process is, if this table knows it.
pub fn kind_of(name: &str, argv: &[String]) -> Option<String> {
    match program_of(name, argv) {
        Program::Known(k) => Some(k),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Json;

    fn v(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// Heeler's own cases, cut to what a foreground alone decides (`third_party/heeler/README.md`).
    #[test]
    fn heeler_vectors() {
        let text = include_str!("../third_party/heeler/agent-rule-vectors.json");
        let Json::Obj(top) = Json::parse(text).unwrap() else { panic!("not an object") };
        let Some((_, Json::Arr(cases))) = top.into_iter().find(|(k, _)| k == "cases") else { panic!("no cases") };
        assert!(cases.len() > 100);
        let mut failed = vec![];
        for case in cases {
            let Json::Obj(fields) = case else { panic!("case is not an object") };
            let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            let Some(Json::Str(name)) = get("name") else { panic!("case without a name") };
            let fg = match get("fg") {
                Some(Json::Str(s)) => s.clone(),
                _ => String::new(),
            };
            let argv: Vec<String> = match get("argv") {
                Some(Json::Arr(a)) => a.iter().filter_map(|w| if let Json::Str(s) = w { Some(s.clone()) } else { None }).collect(),
                _ => vec![],
            };
            let want = match get("kind") {
                Some(Json::Str(k)) => Some(k.clone()),
                _ => None,
            };
            let got = kind_of(&fg, &argv);
            if got != want {
                failed.push(format!("{name}: {fg} {argv:?}: want {want:?}, got {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn pud_additions() {
        assert_eq!(kind_of("python3", &v(&["/usr/bin/python3", "/home/u/.local/bin/pi-run", "-C", "/r/x", "general-free", "task"])), Some("pi-run".into()));
        assert_eq!(kind_of("goose", &v(&["goose", "session"])), Some("goose".into()));
        assert_eq!(kind_of("aider", &v(&["python3", "/usr/bin/aider"])), Some("aider".into()));
        // pud start's pane: sh -c that reads the brief, then execs claude.
        assert_eq!(kind_of("claude", &v(&["claude", "--agent", "reviewer", "the brief"])), Some("claude".into()));
        assert_eq!(kind_of("bwrap", &v(&["bwrap", "--unshare-all", "claude"])), None);
        assert_eq!(read(&v(&["zsh"])), Program::Shell);
        assert_eq!(read(&v(&["htop"])), Program::Other("htop".into()));
    }
}
