//! Heavy work: automated browsers, builds and test runs, the measured cause of the laptop's crashes.
//!
//! The probe lists every process as `proc=<pid> <ppid> <rss_kb>[ <args>]` (see `script`); args
//! come only on lines that may name a program in `PROGRAMS`, so the output stays small. `count`
//! turns those lines into jobs.
//!
//! How jobs are counted. A job is a *root*: a process that `PROGRAMS` names and counts, with no
//! counted ancestor of the same class. So `cargo` and its many `rustc`, `cc` and `ld` children are
//! one build, `npm run build` running `vite` (and vite's `esbuild`) is one build, `npm run test` with
//! the runner and workers under it is one build (test runners are class `Build`), and one Chromium
//! with its zygote, GPU and renderer processes is one browser. A job's memory is the RSS of the
//! root and every process under it (shared pages are counted in each process, so this
//! over-states). Not counted: a browser without an automation flag or an `agent-browser` ancestor
//! (the owner's own Chrome or Firefox); Chromium helpers (`--type=`); a build tool running as a
//! watcher or dev server (`IDLE_SUBCOMMANDS`, `IDLE_FLAGS`; `vite` counts only with `build`);
//! the Gradle daemon, which idles for hours (its client, alive while a build runs, counts).
//!
//! On a big machine (`Probe::big`) a browser under agent-browser takes no heavy slot (`Job::open`): it is idle
//! most of the time. It does take one there when a build, a test run or a `pud run` started that agent-browser.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Browser,
    Build,
}

impl Class {
    pub fn word(self) -> &'static str {
        match self {
            Class::Browser => "browser",
            Class::Build => "build",
        }
    }
}

/// When a program in `PROGRAMS` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    /// A browser: only with an automation flag (`AUTOMATION`) or under a `Launcher`.
    Automated,
    /// Only with this word among its arguments.
    With(&'static str),
    /// Never a job itself; the browsers it starts count as automated.
    Launcher,
}

/// Every heavy program, the one place to extend. A name is matched against, in order: the
/// program's file name (`/usr/bin/cargo` is `cargo`); for a script run by `HOSTS` (`node`, `bun`,
/// `deno`), the script's file name without `.js`, `.mjs` or `.cjs` (`node_modules/.bin/vite` is
/// `vite`); for `java`, the last dot-part of any argument (the main class, `GradleMain`). To add a
/// program, add a line here; the probe's filter is built from this list. Python and the package
/// managers have rules of their own (`python_target`, `test_run`), and so have the hosts' own test
/// runners (`host_test`).
pub const PROGRAMS: &[(&str, Class, When)] = &[
    ("chrome", Class::Browser, When::Automated),
    ("chromium", Class::Browser, When::Automated),
    ("chromium-browser", Class::Browser, When::Automated),
    ("headless_shell", Class::Browser, When::Always),
    ("chrome-headless-shell", Class::Browser, When::Always),
    ("firefox", Class::Browser, When::Automated),
    ("firefox-bin", Class::Browser, When::Automated),
    ("MiniBrowser", Class::Browser, When::Automated), // playwright's WebKit
    ("agent-browser", Class::Browser, When::Launcher),
    ("cargo", Class::Build, When::Always),
    ("rustc", Class::Build, When::Always),
    ("cc", Class::Build, When::Always),
    ("c++", Class::Build, When::Always),
    ("gcc", Class::Build, When::Always),
    ("g++", Class::Build, When::Always),
    ("cc1", Class::Build, When::Always),
    ("cc1plus", Class::Build, When::Always),
    ("clang", Class::Build, When::Always),
    ("clang++", Class::Build, When::Always),
    ("collect2", Class::Build, When::Always),
    ("ld", Class::Build, When::Always),
    ("ld.bfd", Class::Build, When::Always),
    ("ld.gold", Class::Build, When::Always),
    ("ld.lld", Class::Build, When::Always),
    ("lld", Class::Build, When::Always),
    ("mold", Class::Build, When::Always),
    ("ld.mold", Class::Build, When::Always),
    ("go", Class::Build, When::Always),
    ("tsc", Class::Build, When::Always),
    ("esbuild", Class::Build, When::Always),
    ("webpack", Class::Build, When::Always),
    ("vite", Class::Build, When::With("build")),
    ("javac", Class::Build, When::Always),
    ("GradleMain", Class::Build, When::Always),
    ("GradleWrapperMain", Class::Build, When::Always),
    ("vitest", Class::Build, When::Always),
    ("jest", Class::Build, When::Always),
    ("mocha", Class::Build, When::Always),
    ("ava", Class::Build, When::Always),
    ("ctest", Class::Build, When::Always),
    ("pytest", Class::Build, When::Always),
    ("playwright", Class::Build, When::With("test")),
];

/// `run test`, `run test:*` or `run check:*` with one of these is a job, named after it.
pub const PACKAGE_MANAGERS: &[&str] = &["npm", "bun", "pnpm", "yarn"];
/// Script paths whose file name does not name the program, as pnpm's shims run them.
const ENTRY_POINTS: &[(&str, &str)] =
    &[("/@playwright/test/cli.js", "playwright"), ("/ava/entrypoints/cli.mjs", "ava")];

/// Interpreters whose first non-flag argument is the tool.
pub const HOSTS: &[&str] = &["node", "bun", "deno"];
/// A browser argument (or prefix) that means something automates it.
pub const AUTOMATION: &[&str] = &[
    "--headless",
    "-headless",
    "--remote-debugging-pipe",
    "--remote-debugging-port",
    "--enable-automation",
    "--marionette",
    "-marionette",
    "-juggler",
    "--inspector-pipe",
];
/// A build tool's subcommand that makes it a watcher or dev server, not a build.
pub const IDLE_SUBCOMMANDS: &[&str] = &["watch", "serve", "dev", "preview"];
/// A build tool's argument (or prefix) with the same meaning, unless it ends in `=false`;
/// esbuild's `--service` serves its parent.
pub const IDLE_FLAGS: &[&str] = &["--watch", "--serve", "--service"];

/// One heavy job: a root process, or a `pud run` slot with nothing heavy under it yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub class: Class,
    pub name: &'static str,
    /// Of the root and every process under it that belongs to no other root.
    pub rss_kb: u64,
    /// The root's pid, then its ancestors', nearest first.
    pub pids: Vec<u32>,
    /// Who holds it, for the owner: a session, or the checkout a `pud run` came from. Empty when
    /// unknown; the probe fills it in.
    pub by: String,
    /// Seconds since it started, or its slot was taken; `None` when the probe did not say.
    pub age_s: Option<u64>,
    /// A browser that agent-browser drives, under no build, test run or slot: it takes no heavy slot on a big machine.
    pub open: bool,
}

impl Job {
    /// Nothing that started it runs any more: its parent is init.
    fn orphan(&self) -> bool {
        self.pids.get(1) == Some(&1)
    }
}

/// A job or slot held longer than this is probably not at work any more.
const OLD_S: u64 = 3600;

/// "12m", or "3h (long)" when it is over `OLD_S`.
pub fn age(s: u64) -> String {
    format!("{}{}", crate::session::age(s * 1000), if s > OLD_S { " (long)" } else { "" })
}

/// Heavy jobs of one program on a machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Count {
    pub class: Class,
    pub name: &'static str,
    pub jobs: u32,
    pub rss_kb: u64,
}

/// The probe's process listing, and `age=<pid> <seconds>` for those that may be heavy (not in tests): `PUD_PS`, if set, is a file standing in for the `ps` output
/// (tests only), so tests count fake processes, never real ones.
pub fn script() -> String {
    let names: Vec<String> = PROGRAMS
        .iter()
        .map(|(n, _, _)| *n)
        .chain(PACKAGE_MANAGERS.iter().copied())
        .map(|n| n.replace('.', "\\\\.").replace('+', "\\\\+"))
        .collect();
    let paths: Vec<String> = ENTRY_POINTS.iter().map(|(p, _)| p.replace('/', "\\/").replace('.', "\\\\.")).collect();
    format!(
        r#"if [ -n "$PUD_PS" ]; then cat "$PUD_PS"; else ps -e -o "pid=,ppid=,rss=,$et=,args=" 2>/dev/null; fi | awk -v fake="$PUD_PS" '
function secs(t,  d, q, n, i, s) {{ if (split(t, q, "-") == 2) {{ d = q[1]; t = q[2] }} n = split(t, q, ":"); for (i = 1; i <= n; i++) s = s * 60 + q[i]; return d * 86400 + s }}
!fake {{ t = $4; p = $1 " " $2 " " $3; sub(/^ *[0-9]+ +[0-9]+ +[0-9]+ +[0-9:-]+ */, ""); $0 = p " " $0 }}
$0 ~ " --type=" {{ print "proc=" $1 " " $2 " " $3 " --type="; next }}
$0 ~ "(^|[ /.])({})([ .]|$)|{}|(^|[ /])(node|deno) (.* )?(--)?test( |$)" {{ print "proc=" $0; if (!fake) print "age=" $1 " " secs(t); next }}
{{ print "proc=" $1 " " $2 " " $3 }}'
"#,
        names.join("|"),
        paths.join("|")
    )
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn lookup(name: &str) -> Option<&'static (&'static str, Class, When)> {
    PROGRAMS.iter().find(|(n, _, _)| *n == name)
}

/// A script's name: its file name without `.js`, `.mjs` or `.cjs`, or what `ENTRY_POINTS` says.
fn stem(path: &str) -> &str {
    if let Some((_, name)) = ENTRY_POINTS.iter().find(|(end, _)| path.ends_with(end)) {
        return name;
    }
    let script = file_name(path);
    [".js", ".mjs", ".cjs"].iter().find_map(|x| script.strip_suffix(x)).unwrap_or(script)
}

/// Where a host's script is among `args`: the first argument that is not a flag.
fn host_script(args: &[&str]) -> Option<usize> {
    Some(args.iter().skip(1).position(|w| !w.starts_with('-'))? + 1)
}

fn is_python(name: &str) -> bool {
    name.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Where Python's module (after `-m`) or script is among `args`; none with `-c`.
fn python_target(args: &[&str]) -> Option<usize> {
    let mut i = 1;
    while let Some(&arg) = args.get(i) {
        match arg {
            "-m" => return (i + 1 < args.len()).then_some(i + 1),
            "-c" => return None,
            "-W" | "-X" => i += 2,
            _ if arg.starts_with('-') => i += 1,
            _ => return Some(i),
        }
    }
    None
}

/// node's flags whose value is the next argument.
const NODE_VALUES: &[&str] = &["--import", "--require", "-r", "--loader", "--experimental-loader", "-C", "--conditions", "--env-file",
    "--test-reporter",
    "--test-reporter-destination", "--test-concurrency", "--test-name-pattern", "--test-skip-pattern", "--test-timeout"];

/// A host's own test runner, which has no program of its own: `bun test`, `deno test`, `node --test`.
fn host_test(args: &[&str]) -> Option<(&'static str, Class, When, bool)> {
    let host = HOSTS.iter().copied().find(|h| *h == file_name(args[0]))?;
    let tests = if host == "node" {
        // Before the script: after it, --test is the script's own.
        let mut i = 1;
        while args.get(i).is_some_and(|a| a.starts_with('-') && *a != "--test") {
            i += if NODE_VALUES.contains(&args[i]) { 2 } else { 1 };
        }
        args.get(i) == Some(&"--test")
    } else {
        host_script(args).is_some_and(|i| args[i] == "test")
    };
    tests.then(|| (host, Class::Build, When::Always, !has_idle_flag(&args[1..])))
}

/// Whether an argument makes a build or test tool a watcher or dev server.
fn has_idle_flag(rest: &[&str]) -> bool {
    rest.iter().any(|w| !w.ends_with("=false") && IDLE_FLAGS.iter().any(|f| w.starts_with(f)))
}

/// A package manager running a `test`, `test:*` or `check:*` script, itself or as a host's script.
/// A script with an idle word in its name (`test:watch`) does not count.
fn test_run(args: &[&str]) -> Option<(&'static str, Class, When, bool)> {
    let manager = |name: &str| PACKAGE_MANAGERS.iter().copied().find(|m| *m == name);
    let first = file_name(args.first()?);
    let (name, rest) = match manager(first) {
        Some(name) => (name, &args[1..]),
        None if HOSTS.contains(&first) => {
            let i = host_script(args)?;
            (manager(stem(args[i]))?, &args[i + 1..])
        }
        None => return None,
    };
    let run = rest.iter().position(|w| *w == "run")?;
    let script = rest[run + 1..].iter().find(|w| !w.starts_with('-'))?;
    if *script != "test" && !script.starts_with("test:") && !script.starts_with("check:") {
        return None;
    }
    let idle = script.split(':').any(|part| IDLE_SUBCOMMANDS.contains(&part)) || has_idle_flag(rest);
    Some((name, Class::Build, When::Always, !idle))
}

/// What `args` runs, if `PROGRAMS` or `test_run` names it: the entry, and whether it counts as a job.
pub fn classify(args: &[&str]) -> Option<(&'static str, Class, When, bool)> {
    let first = file_name(args.first()?);
    if let Some(run) = test_run(args).or_else(|| host_test(args)) {
        return Some(run);
    }
    let (entry, rest) = if HOSTS.contains(&first) {
        let i = host_script(args)?;
        (lookup(stem(args[i]))?, &args[i + 1..])
    } else if is_python(first) {
        let i = python_target(args)?;
        // Only pytest: Python runs no other program in the list.
        let pytest = lookup(file_name(args[i])).filter(|p| p.0 == "pytest")?;
        (pytest, &args[i + 1..])
    } else if first == "java" {
        let main = args.iter().find_map(|w| lookup(w.rsplit('.').next().unwrap_or(w)))?;
        (main, &args[1..])
    } else {
        (lookup(first)?, &args[1..])
    };
    let &(name, class, when) = entry;
    let counts = match when {
        When::Launcher => false,
        When::Automated => rest.iter().any(|w| AUTOMATION.iter().any(|f| w.starts_with(f))),
        When::With(word) => rest.contains(&word),
        When::Always => true,
    } && !(class == Class::Build
        && (rest.first().is_some_and(|w| IDLE_SUBCOMMANDS.contains(w)) || has_idle_flag(rest)));
    Some((name, class, when, counts))
}

struct Proc<'a> {
    pid: u32,
    ppid: u32,
    rss_kb: u64,
    args: Vec<&'a str>,
}

fn procs<'a>(lines: &[&'a str]) -> Vec<Proc<'a>> {
    let proc = |l: &&'a str| {
        let mut w = l.split_whitespace();
        Some(Proc { pid: w.next()?.parse().ok()?, ppid: w.next()?.parse().ok()?, rss_kb: w.next()?.parse().ok()?, args: w.collect() })
    };
    lines.iter().filter_map(proc).collect()
}

/// The RSS of each of the processes `of` with what is under it, without `jobs` and what is under another of them.
pub fn beside(lines: &[&str], jobs: &[Job], of: &[u32]) -> Vec<(u32, u64)> {
    let procs = procs(lines);
    let up: std::collections::HashMap<u32, u32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut out: Vec<(u32, u64)> = of.iter().filter(|p| up.contains_key(p)).map(|p| (*p, 0)).collect();
    for p in &procs {
        let mut line = std::iter::successors(Some(p.pid), |pid| up.get(pid).copied()).take(64);
        // A session that a build started is a session all the same.
        let stop = line.find(|pid| of.contains(pid) || jobs.iter().any(|j| j.pids.first() == Some(pid)));
        if let Some(o) = out.iter_mut().find(|o| Some(o.0) == stop) {
            o.1 += p.rss_kb;
        }
    }
    out
}

/// The name in `PROGRAMS` (or package manager, or host) that a command first names, or "": for the log of runs, which
/// must not hold the command itself. It may be one line of shell.
pub fn kind(command: &[String]) -> &'static str {
    let words = command.iter().flat_map(|w| w.split(|c: char| c.is_whitespace() || ";&|()'\"".contains(c)));
    let known = |w: &str| match file_name(w) {
        "gradle" | "gradlew" => Some("gradle"),
        n => lookup(n).filter(|p| p.1 == Class::Build).map(|p| p.0).or_else(|| PACKAGE_MANAGERS.iter().chain(HOSTS).copied().find(|m| *m == n)),
    };
    words.filter(|w| !w.is_empty()).find_map(known).unwrap_or("")
}

/// The heavy jobs in the probe's `proc=` lines (their values), sorted by class and program.
/// `slots` are the pids of `pud run`s holding a slot (`slot`): one with no heavy job under it yet, or
/// none this module knows, counts as a build named `pud run`.
pub fn list(lines: &[&str], slots: &[u32]) -> Vec<Job> {
    let procs = procs(lines);
    let index: std::collections::HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
    // Ancestors of process `i`, nearest first, as indices (bounded, in case of a pid loop).
    let ancestors = |i: usize| {
        let mut out = vec![];
        let mut at = procs[i].ppid;
        while let Some(&j) = index.get(&at) {
            if out.len() > 64 || j == i {
                break;
            }
            out.push(j);
            at = procs[j].ppid;
        }
        out
    };
    let kinds: Vec<_> = procs.iter().map(|p| classify(&p.args)).collect();
    let launched = |i: usize| ancestors(i).iter().any(|&j| matches!(kinds[j], Some((_, _, When::Launcher, _))));
    // Counted before the ancestor check: a browser counts under a launcher.
    let counted: Vec<Option<(&'static str, Class)>> = kinds
        .iter()
        .enumerate()
        .map(|(i, k)| match *k {
            Some((name, class, _, true)) => Some((name, class)),
            Some((name, class, When::Automated, false)) if launched(i) => Some((name, class)),
            _ => None,
        })
        .collect();
    let is_root = |i: usize| {
        counted[i].is_some_and(|(_, c)| !ancestors(i).iter().any(|&j| counted[j].is_some_and(|(_, d)| d == c)))
    };
    let roots: Vec<bool> = (0..procs.len()).map(is_root).collect();
    let mut rss: std::collections::HashMap<usize, u64> = Default::default();
    for (i, p) in procs.iter().enumerate() {
        // Each process's memory goes to its nearest root, itself included.
        if let Some(r) = std::iter::once(i).chain(ancestors(i)).find(|&j| roots[j]) {
            *rss.entry(r).or_default() += p.rss_kb;
        }
    }
    // A slot is held whatever runs in it, so a browser in one is that slot's job.
    let working = |i: usize| ancestors(i).iter().any(|&j| slots.contains(&procs[j].pid) || counted[j].is_some_and(|(_, c)| c == Class::Build));
    let pids = |i: usize| std::iter::once(i).chain(ancestors(i)).map(|j| procs[j].pid).collect::<Vec<u32>>();
    let mut out: Vec<Job> = (0..procs.len())
        .filter(|&i| roots[i])
        .map(|i| {
            let (name, class) = counted[i].expect("a root is counted");
            let open = class == Class::Browser && launched(i) && !working(i);
            Job { class, name, rss_kb: rss[&i], pids: pids(i), by: String::new(), age_s: None, open }
        })
        .collect();
    let waiting: Vec<u32> = slots.iter().copied().filter(|s| !out.iter().any(|j| j.pids[1..].contains(s))).collect();
    out.extend(waiting.into_iter().map(|s| {
        let pids = index.get(&s).map_or(vec![s], |&i| pids(i));
        Job { class: Class::Build, name: "pud run", rss_kb: 0, pids, by: String::new(), age_s: None, open: false }
    }));
    out.sort_by_key(|j| (j.class, j.name));
    out
}

/// One `Count` per program, in the order of `list`.
pub fn count(jobs: &[Job]) -> Vec<Count> {
    let mut out: Vec<Count> = vec![];
    for j in jobs {
        match out.iter_mut().find(|c| c.name == j.name) {
            Some(c) => {
                c.jobs += 1;
                c.rss_kb += j.rss_kb;
            }
            None => out.push(Count { class: j.class, name: j.name, jobs: 1, rss_kb: j.rss_kb }),
        }
    }
    out
}

/// "cargo by tidy, 12m; 2 pud run by laptop/pud, oldest 3m": who holds the jobs and for how long, in the order of `list`.
pub fn holders(jobs: &[Job]) -> String {
    let mut out: Vec<(&str, &str, bool, u32, Option<u64>)> = vec![];
    for j in jobs {
        let orphan = j.by.is_empty() && j.orphan();
        match out.iter_mut().find(|(n, b, o, ..)| *n == j.name && *b == j.by && *o == orphan) {
            Some(o) => (o.3, o.4) = (o.3 + 1, o.4.max(j.age_s)),
            None => out.push((j.name, &j.by, orphan, 1, j.age_s)),
        }
    }
    let line = |(name, by, orphan, n, old): &(&str, &str, bool, u32, Option<u64>)| {
        let (n, oldest) = if *n == 1 { (String::new(), "") } else { (format!("{n} "), "oldest ") };
        let by = match (by.is_empty(), orphan) {
            (false, _) => by,
            (true, true) => "no known session (what started it is gone)",
            (true, false) => "no known session",
        };
        format!("{n}{name} by {by}{}", old.map_or(String::new(), |s| format!(", {oldest}{}", age(s))))
    };
    out.iter().map(line).collect::<Vec<_>>().join("; ")
}

/// Jobs of `class`, or of both classes with `None`.
pub fn jobs(counts: &[Count], class: Option<Class>) -> u32 {
    counts.iter().filter(|c| class.is_none_or(|k| k == c.class)).map(|c| c.jobs).sum()
}

/// "1 browser, 2 builds", or "no heavy jobs".
pub fn summary(counts: &[Count]) -> String {
    let parts: Vec<String> = [Class::Browser, Class::Build]
        .into_iter()
        .map(|k| (k, jobs(counts, Some(k))))
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("{n} {}{}", k.word(), if n == 1 { "" } else { "s" }))
        .collect();
    if parts.is_empty() { "no heavy jobs".to_string() } else { parts.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<&str> {
        s.split_whitespace().collect()
    }

    #[test]
    fn holders_group_by_program_and_holder() {
        let job = |name, by: &str| Job { class: Class::Build, name, rss_kb: 1, pids: vec![9], by: by.into(), age_s: None, open: false };
        assert_eq!(holders(&[job("cargo", "tidy"), job("cargo", "tidy"), job("cargo", ""), job("pud run", "laptop/pud")]), "2 cargo by tidy; cargo by no known session; pud run by laptop/pud");
        let aged = |pids: &[u32], s| Job { pids: pids.to_vec(), age_s: Some(s), ..job("cargo", "") };
        assert_eq!(holders(&[aged(&[9, 1], 7300), aged(&[8, 5, 1], 60), aged(&[7, 5, 1], 130)]), "cargo by no known session (what started it is gone), 2h (long); 2 cargo by no known session, oldest 2m");
        let l = list(&["1 0 10 init", "50 1 10", "51 50 10 cargo test", "52 51 10 rustc x"], &[50, 99]);
        assert_eq!(l.iter().map(|j| (j.name, j.rss_kb, j.pids.clone())).collect::<Vec<_>>(), [("cargo", 20, vec![51, 50, 1]), ("pud run", 0, vec![99])]);
    }

    #[test]
    fn what_a_session_takes_leaves_out_its_build() {
        let lines = ["1 0 10 init", "50 1 300", "51 50 20", "52 51 4000 cargo test", "53 52 900 rustc x", "60 50 250", "61 60 5"];
        assert_eq!(beside(&lines, &list(&lines, &[]), &[50, 60, 99]), [(50, 320), (60, 255)]);
    }

    #[test]
    fn a_commands_kind_is_a_known_name_or_nothing() {
        let kind = |s: &str| super::kind(&[s.to_string()]);
        assert_eq!([kind("cd x && (cargo test --lib) & wait"), kind("./gradlew build"), kind("pnpm install && vitest"), kind("SECRET=1 ./deploy")], ["cargo", "gradle", "pnpm", ""]);
    }

    #[test]
    fn a_held_slot_is_one_job_whether_or_not_its_build_shows() {
        let lines = ["1 0 10 init", "50 1 10", "51 50 10 cargo test", "52 51 10 rustc x", "60 1 10", "61 60 10"];
        let total = |slots: &[u32]| jobs(&count(&list(&lines, slots)), None);
        assert_eq!(total(&[]), 1);
        assert_eq!(total(&[50]), 1, "its cargo is the job");
        assert_eq!(total(&[50, 60]), 2, "60 has nothing heavy yet");
        assert_eq!(total(&[99]), 2, "a pid ps does not show still holds its slot");
    }

    #[test]
    fn names_programs_by_file_script_or_main_class() {
        assert_eq!(classify(&w("/usr/bin/cargo build")).map(|k| (k.0, k.3)), Some(("cargo", true)));
        assert_eq!(classify(&w("node --max-old-space-size=4096 /r/x/node_modules/.bin/tsc -p .")).map(|k| k.0), Some("tsc"));
        assert_eq!(classify(&w("node /r/x/node_modules/vite/bin/vite.js build")).map(|k| (k.0, k.3)), Some(("vite", true)));
        assert_eq!(classify(&w("java -Xmx64m -cp /g/gradle-wrapper.jar org.gradle.wrapper.GradleWrapperMain test")).map(|k| k.0), Some("GradleWrapperMain"));
        assert_eq!(classify(&w("/usr/bin/zsh -c cargo test")), None);
        assert_eq!(classify(&w("node /usr/lib/claude/cli.js")), None);
        assert_eq!(classify(&w("/usr/lib/chromium/chrome_crashpad_handler --monitor-self")), None);
    }

    #[test]
    fn test_runners_are_build_jobs() {
        let job = |s: &str| classify(&w(s)).filter(|k| k.3).map(|k| (k.0, k.1));
        let named = |name| Some((name, Class::Build));
        for name in ["vitest", "jest", "mocha", "ava", "ctest", "pytest"] {
            assert_eq!(job(&format!("/usr/bin/{name}")), named(name), "{name}");
        }
        for host in HOSTS {
            assert_eq!(job(&format!("{host} /r/x/node_modules/.bin/jest")), named("jest"), "{host}");
        }
        assert_eq!(job("node /r/x/node_modules/vitest/vitest.mjs run"), named("vitest"));
        assert_eq!(job("node /r/x/node_modules/.bin/vitest"), named("vitest"));
        assert_eq!(job("node /r/x/node_modules/mocha/bin/mocha.js"), named("mocha"));
        assert_eq!(job("node /r/x/node_modules/ava/entrypoints/cli.mjs"), named("ava"));
        assert_eq!(job("playwright test"), named("playwright"));
        assert_eq!(job("node /r/x/node_modules/.bin/playwright test e2e"), named("playwright"));
        assert_eq!(job("node /r/x/node_modules/@playwright/test/cli.js test"), named("playwright"));
        assert_eq!(job("playwright install chromium"), None);
        assert_eq!(job("python -m pytest -x"), named("pytest"));
        assert_eq!(job("/r/x/.venv/bin/python3.13 -X dev -m pytest"), named("pytest"));
        assert_eq!(job("/usr/bin/python /usr/bin/pytest tests"), named("pytest"));
        assert_eq!(job("python -m http.server"), None);
        assert_eq!(job("python -c import pytest"), None);
        assert_eq!(job("python build.py -m pytest"), None);
        assert_eq!(job("jest --watchAll=false --watchman=false"), named("jest"));
        assert_eq!(job("jest --watchAll"), None);
        assert_eq!(job("vitest watch"), None);
    }

    #[test]
    fn test_and_check_scripts_are_jobs_of_their_package_manager() {
        let job = |s: &str| classify(&w(s)).filter(|k| k.3).map(|k| k.0);
        for m in PACKAGE_MANAGERS {
            for script in ["test", "test:unit", "check:types"] {
                assert_eq!(job(&format!("{m} run {script}")), Some(*m), "{m} {script}");
            }
            for script in ["build", "dev", "watch", "serve", "testing", "check", "test:watch", "check:types:watch"] {
                assert_eq!(job(&format!("{m} run {script}")), None, "{m} {script}");
            }
        }
        assert_eq!(job("node /usr/bin/pnpm -r run --if-present test"), Some("pnpm"));
        assert_eq!(job("node /usr/lib/node_modules/yarn/bin/yarn.js run test:e2e"), Some("yarn"));
        assert_eq!(job("bun --silent run test"), Some("bun"));
        assert_eq!(job("npm run test -- --watch"), None);
        assert_eq!(job("npm install"), None);
    }

    #[test]
    fn a_hosts_own_test_runner_is_a_job() {
        let job = |s: &str| classify(&w(s)).filter(|k| k.3).map(|k| k.0);
        assert_eq!(job("bun test src"), Some("bun"));
        assert_eq!(job("/home/me/.deno/bin/deno test -A"), Some("deno"));
        assert_eq!(job("node --test"), Some("node"));
        assert_eq!(job("node --import tsx --no-warnings --test test/a.ts"), Some("node"));
        assert_eq!(job("node --test-reporter spec --test-concurrency 1 --test a.js"), Some("node"));
        for no in ["node server.js --test", "node test", "bun test --watch", "node --watch --test", "bun run dev", "deno run test.ts", "node --import", "bun"] {
            assert_eq!(job(no), None, "{no}");
        }
    }

    #[test]
    fn a_test_runs_tree_is_one_job() {
        let lines = [
            "10 1 100 npm run test",
            "11 10 10",
            "12 11 200 node /r/x/node_modules/.bin/vitest run",
            "13 12 300 /r/x/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21.5 --ping",
            "14 12 400 node /r/x/node_modules/.bin/tsc -p .",
            "20 1 500 /usr/bin/python /usr/bin/pytest -n 4",
            "21 20 600 /usr/bin/python -c from execnet import x",
        ];
        let c = count(&list(&lines, &[]));
        let got: Vec<_> = c.iter().map(|c| (c.name, c.jobs, c.rss_kb)).collect();
        assert_eq!(got, [("npm", 1, 1010), ("pytest", 1, 1100)]);
        assert_eq!(summary(&c), "2 builds");
    }

    #[test]
    fn watchers_dev_servers_and_the_owners_browser_do_not_count() {
        let counts = |s: &str| classify(&w(s)).map(|k| k.3);
        assert_eq!(counts("node /r/x/node_modules/.bin/vite"), Some(false));
        assert_eq!(counts("node /r/x/node_modules/.bin/vite dev --port 5173"), Some(false));
        assert_eq!(counts("node /r/x/node_modules/.bin/tsc --watch"), Some(false));
        assert_eq!(counts("/r/x/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21.5 --ping"), Some(false));
        assert_eq!(counts("cargo watch -x test"), Some(false));
        assert_eq!(counts("cargo build --profile dev"), Some(true));
        assert_eq!(counts("/usr/lib/firefox/firefox"), Some(false));
        assert_eq!(counts("/opt/google/chrome/chrome --headless=new --remote-debugging-port=9222"), Some(true));
        assert_eq!(counts("/home/u/.cache/ms-playwright/firefox-1466/firefox/firefox -no-remote -juggler-pipe"), Some(true));
    }

    /// `ps -e -o pid=,ppid=,rss=,args=` as the probe's awk passes it on.
    const PS: &str = "\
1 0 9000
500 1 20000 /usr/bin/zsh
600 500 50000 cargo test
601 600 900000 rustc --crate-name pud src/lib.rs
602 600 700000 rustc --crate-name tests tests/cli.rs
603 602 30000 cc -m64 x.o
604 603 200000 ld -o out
700 500 60000 cargo build
701 700 800000 rustc --crate-name other
800 1 40000 agent-browser
801 800 300000 /usr/lib/chromium/chromium --user-data-dir=/tmp/ab
802 801 100000 --type=
803 802 400000 --type=
804 801 400000 --type=
900 1 30000 node /r/app/node_modules/.bin/vite
901 900 20000 /r/app/node_modules/@esbuild/linux-x64/bin/esbuild --service=0.21.5 --ping
950 1 500000 /usr/lib/firefox/firefox
951 950 300000 --type=
990 500 100000 node /r/web/node_modules/.bin/tsc -b
991 500 20000 /usr/lib/chromium/chromium --headless=new --remote-debugging-pipe
";

    #[test]
    fn counts_jobs_not_processes() {
        let lines: Vec<&str> = PS.lines().collect();
        let c = count(&list(&lines, &[]));
        let get = |n: &str| c.iter().find(|c| c.name == n).map(|c| (c.jobs, c.rss_kb));
        // Two cargo runs, their rustc, cc and ld children inside them.
        assert_eq!(get("cargo"), Some((2, 50000 + 900000 + 700000 + 30000 + 200000 + 60000 + 800000)));
        assert_eq!(get("rustc"), None);
        // One chromium under agent-browser (with its helpers), one headless on its own.
        assert_eq!(get("chromium"), Some((2, 300000 + 100000 + 400000 + 400000 + 20000)));
        assert_eq!(get("tsc"), Some((1, 100000)));
        // Not jobs: vite's dev server, its esbuild service, the owner's firefox.
        assert_eq!(get("vite").or(get("esbuild")).or(get("firefox")), None);
        assert_eq!((jobs(&c, Some(Class::Build)), jobs(&c, Some(Class::Browser)), jobs(&c, None)), (3, 2, 5));
        assert_eq!(summary(&c), "2 browsers, 3 builds");
        assert_eq!(summary(&[]), "no heavy jobs");
    }

    #[test]
    fn only_a_browser_that_agent_browser_drives_for_no_run_is_open() {
        let open = |lines: &[&str], slots: &[u32]| list(lines, slots).iter().map(|j| (j.name, j.open)).collect::<Vec<_>>();
        let chrome = "9 8 5 /usr/lib/chromium/chromium --headless=new --remote-debugging-port=0";
        // The jailed one (ajb): agent-browser runs under bwrap, which names nothing.
        assert_eq!(open(&["5 1 5", "8 5 5 /usr/lib/agent-browser/bin/agent-browser", chrome], &[]), [("chromium", true)]);
        assert_eq!(open(&["8 1 5 node /r/x/node_modules/.bin/agent-browser", "9 8 5 /usr/lib/chromium/chromium"], &[]), [("chromium", true)]);
        // Playwright's, and any other headless one.
        assert_eq!(open(&["8 1 5 node shots.mjs", chrome], &[]), [("chromium", false)]);
        assert_eq!(open(&["8 1 5 playwright test", chrome], &[]), [("chromium", false), ("playwright", false)]);
        // agent-browser started by a test run, or in a slot of pud run, which stays one job.
        assert_eq!(open(&["7 1 5 npm run test", "8 7 5 agent-browser", chrome], &[]), [("chromium", false), ("npm", false)]);
        assert_eq!(open(&["7 1 5", "8 7 5 agent-browser", chrome], &[7]), [("chromium", false)]);
    }

    #[test]
    fn the_script_filters_ps_output() {
        let dir = crate::scratch::Scratch::new("heavy");
        let file = dir.join("ps");
        std::fs::write(&file, "  12     1  5000 /usr/bin/cargo build --release\n  13    12 90000 /usr/lib/chromium/chromium --type=renderer --lang=en\n  14     1   300 /usr/bin/sleep 9\n  15     1   300 /usr/bin/ld.lld -o x\n16 1 7 npm run test\n17 1 8 node /n/.pnpm/a/node_modules/@playwright/test/cli.js test\n18 1 9 node /n/ava/entrypoints/cli.mjs\n19 1 9 /usr/bin/node --import tsx --test a.ts\n20 1 9 node --test-only x.js\n").unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(script()).env("PUD_PS", &file).output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            [
                "proc=  12     1  5000 /usr/bin/cargo build --release",
                "proc=13 12 90000 --type=",
                "proc=14 1 300",
                "proc=  15     1   300 /usr/bin/ld.lld -o x",
                "proc=16 1 7 npm run test",
                "proc=17 1 8 node /n/.pnpm/a/node_modules/@playwright/test/cli.js test",
                "proc=18 1 9 node /n/ava/entrypoints/cli.mjs",
                "proc=19 1 9 /usr/bin/node --import tsx --test a.ts",
                "proc=20 1 9",
            ]
        );
    }
}
