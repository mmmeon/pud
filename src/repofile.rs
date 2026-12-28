//! `pud.toml` at the top of a checkout: what the repo needs from `pud run`, so nobody has to type it.
//!
//! The repo is not trusted, and this file is read outside the jail. So it can only say what to install (`setup`, which
//! runs like the command itself, jailed when that is, and unjailed only when asked for), and give what the caller could
//! leave out (`needs`, `get`). There is no key for the jail, its network, limits or folders, nor for the config, and one
//! that pud does not know is refused. A default `get` is narrower than `--get`: `offload::get_script`.

use crate::config::{self, Value};
use crate::offload;
use crate::place;
use crate::place_files;
use crate::snap::{self, Checkout};
use std::io::Read;
use std::path::Path;

pub const NAME: &str = "pud.toml";
const KEYS: &str = "it has setup, lock, needs and get";
/// The most of it that is read.
const MAX: u64 = 64 << 10;

/// The files whose change runs the setup again, wherever they are in the checkout, when `lock` names none.
pub const LOCKS: [&str; 16] = [
    "pnpm-lock.yaml", "package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "bun.lock", "bun.lockb", "deno.lock", "uv.lock",
    "poetry.lock", "Pipfile.lock", "pdm.lock", "requirements.txt", "Cargo.lock", "go.sum", "Gemfile.lock", "composer.lock",
];

/// What is run in pud's copy before the command, once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Setup {
    /// A line for `sh`, run at the top of the checkout.
    pub command: String,
    /// Files or directories, from the top, whose change runs it again; empty is `LOCKS`.
    pub lock: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RepoFile {
    pub setup: Option<Setup>,
    pub needs: Vec<String>,
    /// From the top of the checkout.
    pub get: Vec<String>,
}

/// The file of the checkout `at`, if it has one. Never through a link, or an error could show a line of a file that the
/// one who made the link may not read.
pub fn load(at: &Checkout) -> Result<Option<RepoFile>, String> {
    let top = snap::open(at)?;
    let Some(file) = place_files::open_plain(&top, &at.top, Path::new(NAME)).map_err(|e| format!("{NAME}: {e}"))? else { return Ok(None) };
    let mut bytes = vec![];
    file.take(MAX + 1).read_to_end(&mut bytes).map_err(|e| format!("{NAME}: {e}"))?;
    if bytes.len() as u64 > MAX {
        return Err(format!("{NAME}: larger than {} KiB; {KEYS}, a line each", MAX >> 10));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{NAME}: not UTF-8; save it as that"))?;
    parse(&text).map(Some).map_err(|e| format!("{NAME}: {e}"))
}

/// Whether a terminal would show `s` as what it is: it is printed, and a repo could hide words in it.
fn shown(s: &str) -> bool {
    s.chars().all(|c| matches!(c, '"' | '\'' | '\\') || c.escape_debug().count() == 1)
}

fn path(key: &str, s: &str) -> Result<String, String> {
    offload::get_path(s).map_err(|_| format!("{key} takes files or directories below the top of the checkout, not {s:?}"))
}

pub fn parse(text: &str) -> Result<RepoFile, String> {
    let mut f = RepoFile::default();
    let mut lock = None;
    let mut seen: Vec<&str> = vec![];
    for (i, line) in text.lines().enumerate().map(|(i, l)| (i, l.trim())).filter(|(_, l)| !l.is_empty() && !l.starts_with('#')) {
        let on = |e: String| format!("line {}: {e}", i + 1);
        if line.starts_with('[') {
            return Err(on(format!("no tables; {KEYS}, a line each")));
        }
        let (key, rest) = line.split_once('=').ok_or_else(|| on("expected key = value on one line".into()))?;
        let key = key.trim();
        if !["setup", "lock", "needs", "get"].contains(&key) {
            return Err(on(format!("unknown key {key:?}; {KEYS}, and the rest is for flags of pud run")));
        }
        if seen.contains(&key) {
            return Err(on(format!("{key} is there twice; keep one")));
        }
        seen.push(key);
        let takes = if key == "setup" { "one command such as \"pnpm install --frozen-lockfile\"" } else { "a list on one line such as [\"a\", \"b\"]" };
        let value = config::parse_value(rest.trim()).map_err(|_| on(format!("cannot read {key}; it takes {takes}")))?;
        match value {
            Value::Str(s) if key == "setup" => {
                if s.trim().is_empty() || !shown(&s) {
                    return Err(on(format!("setup takes {takes}, with nothing that does not show")));
                }
                f.setup = Some(Setup { command: s, lock: vec![] });
            }
            Value::List(l) if key != "setup" => {
                if let Some(bad) = l.iter().find(|s| !shown(s)) {
                    return Err(on(format!("{key} has characters that do not show: {bad:?}")));
                }
                let paths = || l.iter().map(|p| path(key, p)).collect::<Result<Vec<_>, _>>();
                match key {
                    "needs" => {
                        for n in &l {
                            if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c)) {
                                return Err(on(format!("needs takes names such as \"mem:8\", \"cores:4\" or a tag, not {n:?}")));
                            }
                            place::check_need(n).map_err(on)?;
                        }
                        f.needs = l;
                    }
                    "lock" => lock = Some((i, paths().map_err(on)?)),
                    _ => {
                        f.get = paths().map_err(on)?;
                        if let Some(bad) = f.get.iter().find(|p| place_files::hidden(Path::new(p))) {
                            return Err(on(format!("get takes no name starting with a dot, such as {bad:?}; a pud run without --jail can --get it")));
                        }
                    }
                }
            }
            _ => return Err(on(format!("{key} takes {takes}"))),
        }
    }
    match (&mut f.setup, lock) {
        (Some(s), Some((_, l))) if !l.is_empty() => s.lock = l,
        (_, Some((i, l))) => {
            let why = if l.is_empty() { "names nothing; leave it out for the usual lockfiles" } else { "goes with setup: the files whose change runs that again" };
            return Err(format!("line {}: lock {why}", i + 1));
        }
        _ => {}
    }
    Ok(f)
}

/// `get` as seen from `prefix`, the directory the command runs in: those below it.
pub fn below(get: &[String], prefix: &str) -> Vec<String> {
    let inside = |p: &String| if prefix.is_empty() { Some(p.clone()) } else { p.strip_prefix(prefix)?.strip_prefix('/').map(String::from) };
    get.iter().filter_map(inside).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn reads_the_four_keys() {
        let f = parse("# what it needs\nsetup = \"pnpm install --frozen-lockfile\" # packages\nlock = [\"web/pnpm-lock.yaml\", \"./patches/\"]\nneeds = [\"mem:8\", \"gpu\"]\nget = [\"web/dist\"]\n").unwrap();
        assert_eq!(f.setup, Some(Setup { command: "pnpm install --frozen-lockfile".into(), lock: vec!["web/pnpm-lock.yaml".into(), "patches".into()] }));
        assert_eq!((f.needs, f.get), (vec!["mem:8".to_string(), "gpu".into()], vec!["web/dist".to_string()]));
        assert_eq!(parse("\n# nothing\n").unwrap(), RepoFile::default());
    }

    #[test]
    fn refuses_what_it_does_not_know_in_one_line_with_the_fix() {
        for (text, want) in [
            // Nothing that would loosen the jail or its limits has a key.
            ("net = \"all\"", "line 1: unknown key \"net\"; it has setup, lock, needs and get"),
            ("run_mem_gb = 0", "unknown key"),
            ("path = [\"/\"]", "unknown key"),
            ("\u{1b}[2K = 1", "unknown key \"\\u{1b}[2K\""),
            ("\n[setup]", "line 2: no tables"),
            ("setup", "expected key = value"),
            ("setup = pnpm install", "cannot read setup; it takes one command such as \"pnpm"),
            ("setup = [\"a\"]", "setup takes one command"),
            ("setup = \" \"", "setup takes one command"),
            ("setup = \"true\u{1b}[2K\"", "nothing that does not show"),
            ("setup = \"a \u{202e}b\"", "nothing that does not show"),
            ("setup = \"a\"\nsetup = \"b\"", "line 2: setup is there twice"),
            ("needs = \"mem:8\"", "needs takes a list"),
            ("needs = [\"mem:8\"", "cannot read needs; it takes a list on one line"),
            ("needs = [\"mem:lots\"]", "mem: takes whole GB"),
            ("needs = [\"\"]", "needs takes names"),
            ("needs = [\"a b\"]", "needs takes names"),
            ("get = [\"../x\"]", "get takes files or directories below the top of the checkout, not \"../x\""),
            ("get = [\"/etc/x\"]", "below the top"),
            ("get = [\"a/../../x\"]", "below the top"),
            ("get = [\".\"]", "below the top"),
            ("get = [\".git/hooks\"]", "below the top"),
            ("get = [\"a/.envrc\"]", "no name starting with a dot"),
            ("get = [\"\u{200b}.envrc\"]", "do not show"),
            ("lock = [\"x\"]", "lock goes with setup"),
            ("setup = \"a\"\nlock = []", "line 2: lock names nothing"),
            ("setup = \"a\"\nlock = [\"../x\"]", "lock takes files"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(want) && !e.contains(['\n', '\u{1b}']), "{text:?}: {e}");
        }
    }

    #[test]
    fn get_is_seen_from_where_the_command_runs() {
        let get = ["web/dist".to_string(), "webs/x".into(), "web".into()];
        assert_eq!(below(&get, "web"), ["dist"]);
        assert_eq!(below(&get, ""), get);
    }

    #[test]
    fn a_link_or_a_huge_file_is_not_read() {
        let d = Scratch::new("repofile");
        std::fs::create_dir_all(d.join("r/.git")).unwrap();
        std::fs::write(d.join("key"), "secret").unwrap();
        let at = snap::find(&d.join("r")).unwrap();
        let file = d.join("r").join(NAME);
        assert_eq!(load(&at), Ok(None));
        std::os::unix::fs::symlink(d.join("key"), &file).unwrap();
        let e = load(&at).unwrap_err();
        assert!(e.starts_with("pud.toml: ") && e.contains("not a plain file") && !e.contains("secret"), "{e}");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(load(&at).unwrap_err().contains("not a plain file"));
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, "#".repeat(70_000)).unwrap();
        assert!(load(&at).unwrap_err().contains("larger than 64 KiB"));
        std::fs::write(&file, "setup = \"true\"\n").unwrap();
        assert_eq!(load(&at).unwrap().unwrap().setup.unwrap().command, "true");
    }
}
