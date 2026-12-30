//! End to end: the built binary against a config in a scratch directory. Local machine only, so
//! no SSH is needed.

#[path = "../src/scratch.rs"]
mod scratch;

use scratch::Scratch;
use std::path::PathBuf;
use std::process::Command;

thread_local! {
    /// For a test that sets no place of its own: what pud remembers, and the temporary files of what it runs, such
    /// as the cache that npm leaves. A test has a thread of its own, and this goes with it; a static would
    /// stay, as the end of a process drops none.
    static OWN: Scratch = Scratch::new("own");
}

/// Exit code, stdout and stderr.
type Ran = (i32, String, String);

fn pud(config: &PathBuf, args: &[&str]) -> Ran {
    let out = built()
        .arg("--config")
        .arg(config)
        .args(args)
        // The probe lists tmux sessions: a scratch socket, never the owner's ($TMUX outranks TMUX_TMPDIR).
        .env("TMUX_TMPDIR", config.parent().unwrap())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The built pud, told not to mind that these tests may run in a sandbox: it would name that as the reason for
/// whatever it cannot reach.
fn built() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pud"));
    c.env("PUD_ANY_PIDNS", "1");
    // A calm machine, however short of room the one the tests run on is. A test that wants another sets its own.
    c.env("PUD_LOAD", "0.1");
    // For the tests that set none: what pud remembers never goes to the owner's own.
    OWN.with(|d| c.env("XDG_STATE_HOME", d.join("state")).env("TMPDIR", d));
    // The owner's shell, also when an agent runs the tests. A test for an agent sets it again.
    c.env_remove("CLAUDE_CODE_SESSION_ID");
    c
}

#[test]
fn status_lists_the_local_machine() {
    let dir = Scratch::new("status");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let (code, out, _) = pud(&cfg, &["status"]);
    assert_eq!(code, 0);
    assert!(out.lines().nth(1).unwrap().starts_with("here "), "{out}");
    let (code, out, _) = pud(&cfg, &["status", "--json"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("[{\"machine\":\"here\""), "{out}");
    assert!(out.contains("\"sessions\":") && out.contains("\"pud_sessions\":"), "{out}");
}

#[test]
fn room_says_no_when_the_budget_is_spent() {
    let dir = Scratch::new("room");
    let cfg = dir.join("machines.toml");
    // A budget of 0 is always spent.
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 0\n").unwrap();
    let (code, out, _) = pud(&cfg, &["room"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.starts_with("no room on here: "), "{out}");
}

#[test]
fn status_says_what_tmp_holds_when_it_is_much() {
    let dir = Scratch::new("tmp");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n").unwrap();
    let run = |kb: &str, args: &[&str]| {
        let out = built().arg("--config").arg(&cfg).args(args).env("PUD_TMP_KB", kb).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Of 16 GB, with 2 GB used: what /tmp holds is not added to that.
    let out = run("4194304", &["status"]);
    assert!(out.contains("; /tmp is memory and holds 4.0 GB") && out.contains(" 12% "), "{out}");
    let json = run("4194304", &["status", "--json"]);
    assert!(json.contains("\"tmp_kb\":4194304,") && json.contains("\"mem_used_pct\":12,"), "{json}");
    assert!(!run("1000000", &["status"]).contains("/tmp is memory"));
}

/// pud with `PUD_PS` pointing at a fake `ps -e -o pid=,ppid=,rss=,args=` listing.
/// A PATH with a claude that does nothing: the machine the tests run on may have none, and then it takes no session.
fn with_claude(dir: &std::path::Path) -> String {
    stub(&dir.join("bin"), "claude", "");
    format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap_or_default())
}

fn pud_ps(dir: &std::path::Path, ps: &str, args: &[&str]) -> Ran {
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\nheavy = 1\nmin_free_gb = 0\n").unwrap();
    std::fs::write(dir.join("ps"), ps).unwrap();
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .args(args)
        .env("PATH", with_claude(dir))
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

const BUILDING: &str = "\
  1     0  9000 /sbin/init
200     1 50000 /usr/bin/cargo build
201   200 900000 /usr/bin/rustc --crate-name pud
202   200 800000 /usr/bin/rustc --crate-name other
";

#[test]
fn room_heavy_says_no_when_the_heavy_budget_is_spent() {
    let dir = Scratch::new("roomheavy");
    let (code, out, _) = pud_ps(&dir, BUILDING, &["room", "--heavy"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(out.trim(), "no room on here: full: 1 build, heavy budget 1");
    // Ordinary work is not held back by a build (unless memory or load is high right now).
    let (code, out, _) = pud_ps(&dir, BUILDING, &["room"]);
    assert!(!out.contains("heavy"), "{out}");
    assert!(code == 0 || out.contains(": warn: ") || out.contains(": critical: "), "{out}");
    // Nothing heavy: room, unless this machine is busy right now.
    let (code, out, _) = pud_ps(&dir, "  1     0  9000 /sbin/init\n", &["room", "--heavy"]);
    assert!(code == 0 || out.contains(": warn: ") || out.contains(": critical: "), "{out}");
    if code == 0 {
        assert!(out.contains("pud sessions; no heavy jobs, heavy budget 1; 13.4 GB of memory is free, a build takes at least 2.0 GB (no history of a build in "), "{out}");
    }
    let idle = "  1     0  9000 /sbin/init\n";
    let (code, out, _) = pud_ps(&dir, idle, &["room", "--on", "here", "--heavy", "--needs", "mem:14"]);
    assert_eq!((code, out.as_str()), (1, "no room on here: full: 13.4 GB of memory is free, this one is said to take 14.0 GB: that makes 104% used, over the limit of 92%; try pud pick --heavy\n"));
    assert_eq!(pud_ps(&dir, idle, &["room", "--needs", "gpu"]).1, "no room on here: lacks gpu\n");
    assert_eq!(pud_ps(&dir, idle, &["room", "--on", "nowhere"]).0, 2);
    assert!(pud_ps(&dir, idle, &["room", "--on", "auto"]).2.contains("pud pick looks at all"));
    // A bare build is refused by the heavy budget, and not by the sessions.
    assert_eq!(pud_ps(&dir, BUILDING, &["room", "--build"]).1, "no room on here: full: 1 build, heavy budget 1\n");
    let none = dir.join("none.toml");
    std::fs::write(&none, "[[machine]]\nname = \"here\"\nbudget = 0\nheavy = 1\nmin_free_gb = 0\n").unwrap();
    let none = none.to_str().unwrap();
    let (code, out, _) = pud_ps(&dir, idle, &["--config", none, "room", "--build"]);
    assert!(code == 0 && out.contains("a build takes at least 2.0 GB"), "{out}");
    assert_eq!(pud_ps(&dir, idle, &["--config", none, "room", "--heavy"]).0, 1);
}

#[test]
fn pick_heavy_and_status_see_the_heavy_jobs() {
    let dir = Scratch::new("pickheavy");
    for flag in [&["pick", "--heavy"][..], &["pick", "--needs", "heavy"]] {
        let (code, _, err) = pud_ps(&dir, BUILDING, flag);
        assert_eq!(code, 1);
        assert!(err.contains("here: full: 1 build, heavy budget 1"), "{err}");
    }
    assert!(!pud_ps(&dir, BUILDING, &["status"]).1.contains("OVER"), "spent is not over");
    let (code, out, _) = pud_ps(&dir, BUILDING, &["status", "--json"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("\"heavy_jobs\":1,\"heavy_budget\":1,\"own_heavy_budget\":null,\"heavy\":[{\"class\":\"build\",\"name\":\"cargo\",\"jobs\":1,\"rss_kb\":1750000}]"),
        "{out}"
    );
    assert!(out.contains("\"heavy_holders\":[{\"name\":\"cargo\",\"pid\":200,\"rss_kb\":1750000,\"by\":null,\"age_s\":null}]"), "{out}");
    let (_, out, _) = pud_ps(&dir, BUILDING, &["status"]);
    assert!(out.lines().nth(1).unwrap().contains(" 1/1 "), "{out}");
    assert_eq!(out.lines().nth(2).unwrap().trim(), "heavy: cargo by no known session (what started it is gone)");
}

#[test]
fn an_open_agent_browser_takes_a_heavy_slot_only_on_a_small_machine() {
    let dir = Scratch::new("openbrowser");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\nheavy = 1\n").unwrap();
    let ps = |driver: &str| format!("1 0 9 /sbin/init\n300 1 9 {driver}\n301 300 2097152 /usr/lib/chromium/chromium --headless=new\n");
    let run = |kb: &str, ps: &str, args: &[&str]| {
        std::fs::write(dir.join("ps"), ps).unwrap();
        let mut pud = built();
        pud.arg("--config").arg(&cfg).args(args).env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR");
        let out = pud.env("PATH", with_claude(&dir)).env("PUD_LOAD", "0.1").env("PUD_MEM_KB", kb).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    let (open, other) = (ps("/usr/lib/agent-browser/bin/agent-browser"), ps("node shots.mjs"));
    let full = "full: 1 browser, heavy budget 1";
    for (kb, ps, takes) in [("32500000", &open, false), ("32500000", &other, true), ("16000000", &open, true), ("16000000", &other, true)] {
        for ask in [&["room", "--heavy"][..], &["room", "--build"], &["pick", "--heavy"], &["run", "--on", "here", "--", "true"]] {
            // pud run is asked only where it refuses.
            if ask[0] == "run" && !takes {
                continue;
            }
            let (_, out) = run(kb, ps, ask);
            assert_eq!(out.contains(full), takes, "{kb} {ask:?}: {out}");
        }
        let (_, out) = run(kb, ps, &["status"]);
        assert!(out.lines().nth(1).unwrap().contains(if takes { " 1/1 " } else { " 0/1 " }), "{out}");
        let line = if takes { "heavy: chromium by no known session" } else { "no heavy slot: chromium by no known session; 2.0 GB of memory" };
        assert_eq!(out.lines().nth(2).unwrap().trim(), line, "{out}");
        let (_, json) = run(kb, ps, &["status", "--json"]);
        let job = "{\"name\":\"chromium\",\"pid\":301,\"rss_kb\":2097152,\"by\":null,\"age_s\":null}";
        let want = if takes { format!("\"heavy_holders\":[{job}],\"open_browsers\":[]") } else { format!("\"heavy\":[],\"heavy_holders\":[],\"open_browsers\":[{job}]") };
        assert!(json.contains(&want) && json.contains(&format!("\"heavy_jobs\":{},", u8::from(takes))), "{json}");
    }
}

#[test]
fn status_names_who_holds_the_heavy_slots() {
    let dir = Scratch::new("holders");
    fake_sessions(&dir);
    std::fs::remove_file(dir.join("claude/sessions/a.json")).unwrap();
    std::fs::remove_file(dir.join("claude/sessions/c.json")).unwrap();
    std::fs::remove_file(dir.join("claude/sessions/d.json")).unwrap();
    // One build under session b (this test's pid), and a run from another machine, in its slot.
    let me = std::process::id();
    std::fs::write(dir.join("ps"), format!("  1 0 9000 /sbin/init\n{me} 1 50 claude\n4000001 {me} 7 /usr/bin/cargo build\n4000002 1 5 sh\n4000003 4000002 5 /usr/bin/pytest\n")).unwrap();
    std::fs::create_dir_all(dir.join("slots")).unwrap();
    std::fs::write(dir.join("slots/4000002"), "laptop/web\nmore\n").unwrap();
    let slot = std::fs::File::open(dir.join("slots/4000002")).unwrap();
    slot.lock().unwrap();
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n").unwrap();
    let status = || {
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .env("HOME", &dir)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("PUD_SLOTS", dir.join("slots"))
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let out = status();
    assert_eq!(out.lines().nth(2).unwrap_or_default().trim(), "heavy: cargo by ask me; pytest by laptop/web", "{out}");
    // The one in a slot asked; the other did not.
    assert_eq!(out.lines().nth(3).unwrap_or_default().trim(), "OVER its heavy budget: 2 builds, budget 1; 1 started outside pud run, which the budget does not stop", "{out}");
    // Two jobs under one slot: nothing was started outside.
    std::fs::write(dir.join("ps"), "  1 0 9000 /sbin/init\n4000002 1 5 sh\n4000003 4000002 5 /usr/bin/pytest\n4000004 4000002 5 /usr/bin/cc x.c\n").unwrap();
    let out = status();
    assert!(out.lines().any(|l| l.trim() == "OVER its heavy budget: 2 builds, budget 1"), "{out}");
}

#[test]
fn low_disk_warns_but_refuses_no_session() {
    let dir = Scratch::new("disk");
    let bin = dir.join("bin");
    stub(&bin, "df", "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/x 100 1 9437184 92%% /home\\n'\n");
    stub(&bin, "claude", "");
    stub(&bin, "tmux", "exit 1\n");
    let cfg = dir.join("machines.toml");
    let run = |min: &str, args: &[&str]| {
        std::fs::write(&cfg, format!("[[machine]]\nname = \"here\"\nbudget = 50\n{min}")).unwrap();
        let out = built()
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
            .env("XDG_STATE_HOME", dir.join("state"))
            .output()
            .unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let warning = "low disk: 9 GB free, under 15 GB";
    let (out, _) = run("", &["status"]);
    assert!(out.contains("9G") && out.contains(warning), "{out}");
    let (out, _) = run("", &["status", "--json"]);
    assert!(out.contains("\"disk_free_kb\":9437184,\"low_disk\":true"), "{out}");
    let (_, err) = run("", &["room"]);
    assert!(err.contains(warning), "{err}");
    // The answer does not depend on how busy this machine is: only the disk part is checked.
    let (out, err) = run("", &["pick"]);
    assert!(!(out + &err).contains("here: low disk"), "{err}");
    let (out, err) = run("min_free_gb = 0\n", &["room"]);
    assert!(!(out + &err).contains("low disk"), "{err}");
    // A build is refused as pud run refuses it.
    let (out, _) = run("", &["room", "--build"]);
    assert!(out.starts_with("no room on here: low disk: 9 GB free, under the 10 GB a run needs; "), "{out}");
}

#[test]
fn pick_names_each_machine_it_skipped() {
    let dir = Scratch::new("pick");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let (code, _, err) = pud(&cfg, &["pick", "--needs", "gpu"]);
    assert_eq!(code, 1);
    assert!(err.contains("here: "), "{err}");
}

#[test]
fn a_bad_config_is_refused_with_its_line() {
    let dir = Scratch::new("bad");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\ncolour = \"red\"\n").unwrap();
    let (code, _, err) = pud(&cfg, &["status"]);
    assert_eq!(code, 2);
    assert!(err.contains("line 3: unknown key colour"), "{err}");
}

/// Fake session files under a CLAUDE_CONFIG_DIR, all owned by this live test process.
fn fake_sessions(dir: &std::path::Path) {
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let me = std::process::id();
    let rows = [
        ("a", "idle", 1_000, "/w/alpha", "tidy", "main:@1.%1"),
        ("b", "waiting", 2_000, "/w/beta", "ask me", "pud-beta-1:@2.%2"),
        ("c", "busy", 3_000, "/w/alpha", "build", ""),
        ("d", "idle", 4_000, "/w/gamma", "", "x:@4.%4"),
    ];
    for (id, status, at, cwd, name, tmux) in rows {
        let tmux = if tmux.is_empty() { String::new() } else { format!("\"tmux\":\"{tmux}\",") };
        let text = format!(
            "{{\"pid\":{me},\"sessionId\":\"{id}\",\"cwd\":\"{cwd}\",{tmux}\"name\":\"{name}\",\"status\":\"{status}\",\"statusUpdatedAt\":{at}}}\n"
        );
        std::fs::write(sessions.join(format!("{id}.json")), text).unwrap();
    }
}

fn pud_ls(name: &str, args: &[&str], seen: Option<&str>) -> Ran {
    pud_ls_ps(name, args, seen, "")
}

/// `pud ls` with `ps` standing in a fake listing, so the owner's own agent processes stay out.
fn pud_ls_ps(name: &str, args: &[&str], seen: Option<&str>, ps: &str) -> Ran {
    let dir = Scratch::new(name);
    fake_sessions(&dir);
    std::fs::write(dir.join("ps"), ps).unwrap();
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    if let Some(seen) = seen {
        std::fs::create_dir_all(dir.join("state/pud")).unwrap();
        std::fs::write(dir.join("state/pud/seen"), seen).unwrap();
    }
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("ls")
        .args(args)
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &dir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn states(out: &str) -> Vec<&str> {
    out.lines().skip(1).map(|l| l.split_whitespace().nth(1).unwrap()).collect()
}

#[test]
fn ls_puts_those_that_need_the_owner_first_and_lists_non_pud_sessions() {
    let (code, out, err) = pud_ls("ls", &[], Some("a 1000\n"));
    assert_eq!(code, 0, "{err}");
    // a was seen at its current state, d was not.
    assert_eq!(states(&out), ["waiting", "done", "idle", "busy"], "{out}");
    assert!(out.lines().nth(1).unwrap().ends_with("/w/beta  ask me  pud-beta-1:@2.%2"), "{out}");
    assert!(out.contains("/w/alpha  build  -"), "{out}");
}

#[test]
fn ls_json_carries_raw_status_and_a_null_task() {
    let (code, out, _) = pud_ls("lsjson", &["--json", "--machine", "here"], None);
    assert_eq!(code, 0);
    assert!(out.starts_with("[{\"machine\":\"here\""), "{out}");
    assert!(out.contains("\"status\":\"waiting\",\"statusUpdatedAt\":2000,\"attention\":\"waiting\""), "{out}");
    assert!(out.contains("\"task\":null"), "{out}");
    // Both idle sessions are unseen here.
    assert_eq!(out.matches("\"attention\":\"done\"").count(), 2, "{out}");
}

#[test]
fn ls_shows_other_harnesses_and_keeps_its_json_keys() {
    let me = std::process::id();
    // opencode and codex with no session file, a vim that only mentions claude, and a claude
    // that is this test process's child: the fake session files' pid is this process.
    let ps = format!("  9001     1  500 /usr/bin/opencode\n  9002     1  500 node /opt/lib/node_modules/@openai/codex/bin/codex.js\n  9003     1  500 vim claude.txt\n  9004 {me}  500 claude --child\n");
    let (code, out, err) = pud_ls_ps("lsother", &["--json"], None, &ps);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.matches("\"harness\":\"claude\"").count(), 4, "{out}");
    assert!(out.contains("\"pid\":9001,\"sessionId\":\"\",\"cwd\":\"\",\"name\":\"\",\"status\":\"unknown\",\"statusUpdatedAt\":0,\"attention\":\"unknown\",\"needsOwner\":false,\"tmux\":\"\",\"task\":null,\"harness\":\"opencode\",\"agent\":null,\"nsPid\":null,\"runningSubagents\":0,\"why\":null,\"report\":null,\"card\":null,\"stalled\":null,\"slow\":null}"), "{out}");
    assert!(out.contains("\"pid\":9002,") && out.contains("\"harness\":\"codex\""), "{out}");
    assert!(!out.contains("9003") && !out.contains("9004"), "{out}");
    let (_, text, _) = pud_ls_ps("lsother2", &[], None, &ps);
    assert_eq!(states(&text), ["done", "waiting", "done", "busy", "unknown", "unknown"], "{text}");
    assert_eq!(text.lines().next().unwrap().split_whitespace().collect::<Vec<_>>(), ["machine", "state", "time", "harness", "directory", "name", "tmux"], "{text}");
    assert!(text.contains("unknown     -  opencode  -  -  -"), "{text}");
}

/// `pud ls --tree` over the fake sessions, with subagent files for session `a` and
/// `PUD_PS_TREE` standing in for the process list.
fn pud_ls_tree(name: &str, args: &[&str], tree_ps: &str) -> Ran {
    let dir = Scratch::new(name);
    fake_sessions(&dir);
    let subs = dir.join("claude/projects/-w-alpha/a/subagents");
    std::fs::create_dir_all(&subs).unwrap();
    std::fs::write(subs.join("agent-r1.meta.json"), "{\"agentType\":\"general-opus-medium\",\"description\":\"task #14\",\"model\":\"claude-sonnet-5-5\",\"pickedEffortModel\":\"claude-opus-5-5\"}\n").unwrap();
    std::fs::write(subs.join("agent-f1.meta.json"), "{\"agentType\":\"quick-review\",\"description\":\"look\",\"model\":\"claude-sonnet-5-5\",\"finished\":true}").unwrap();
    std::fs::write(subs.join("agent-bad.meta.json"), "{\"agentType\":").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    std::fs::write(dir.join("tree"), tree_ps).unwrap();
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("ls")
        .args(args)
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .env("PUD_PS_TREE", dir.join("tree"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &dir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn ls_tree_shows_subagents_process_groups_and_background_shells() {
    let me = std::process::id();
    // Every fake session's pid is this test process: a Bash-tool shell running cargo under it.
    let tree = format!(
        "  9100 {me}  3000  40 /bin/zsh -c source /h/.claude/shell-snapshots/snapshot-zsh-1.sh && eval 'cargo test' < /dev/null && pwd -P >| /tmp/cwd\n\
         9101  9100 50000  39 cargo test\n\
         9102  9101 900000 30 /usr/bin/rustc --crate-name a\n\
         9103  9101 900000 30 /usr/bin/rustc --crate-name b\n\
         9200 {me} 80000 3600 node /opt/mcp.js --stdio\n"
    );
    let (code, out, err) = pud_ls_tree("lstree", &["--tree"], &tree);
    assert_eq!(code, 0, "{err}");
    // The idle sessions have a shell running, with its command; nothing is done.
    let rows: Vec<&str> = out.lines().skip(1).filter(|l| !l.starts_with(' ')).collect();
    assert_eq!(rows.iter().map(|l| l.split_whitespace().nth(1).unwrap()).collect::<Vec<_>>(), ["waiting", "shell", "busy", "shell"], "{out}");
    assert!(rows.iter().filter(|l| l.ends_with("(background shell: cargo test)")).count() == 2, "{out}");
    assert!(out.contains("\n  agent general-opus-medium opus-5-5: task #14\n"), "{out}");
    assert!(!out.contains("quick-review") && !out.contains("agent-bad"), "{out}");
    assert!(out.contains("\n  build cargo test (rustc x2) 1.8 GB 40s\n"), "{out}");
    assert!(out.contains("\n  other node /opt/mcp.js --stdio 79 MB 1h\n"), "{out}");
    // --all adds finished subagents; --json nests both under the session.
    let (_, out, _) = pud_ls_tree("lstree2", &["--tree", "--all"], &tree);
    assert!(out.contains("\n  agent quick-review sonnet-5-5: look (finished)\n"), "{out}");
    let (_, out, _) = pud_ls_tree("lstree3", &["--tree", "--json"], &tree);
    assert!(out.contains("\"why\":\"background shell: cargo test\",\"report\":null,\"card\":null,\"stalled\":null,\"slow\":null,\"subagents\":[{\"id\":\"agent-r1\",\"agentType\":\"general-opus-medium\",\"model\":\"claude-opus-5-5\",\"description\":\"task #14\",\"finished\":false,\"parent\":null,\"startedAt\":null,\"updatedAt\":null}],\"processes\":[{\"class\":\"build\",\"command\":\"cargo test\",\"count\":1,\"processes\":4,\"rss_kb\":1853000,\"seconds\":40,\"shell\":true,\"inner\":{\"name\":\"rustc\",\"count\":2}},"), "{out}");
    // The number is on the row with and without --tree: neither the finished one nor the broken file counts.
    for args in [&["--tree"][..], &[]] {
        let (_, out, _) = pud_ls_tree("lstree5", args, &tree);
        assert!(out.matches(" agent").count() == 1 + args.len() && out.contains("main:@1.%1  (1 agent)  (background shell: cargo test)\n"), "{out}");
    }
    // Without --tree, the reason still shows and the keys stay as they were plus why.
    let (_, out, _) = pud_ls_tree("lstree4", &["--json"], &tree);
    assert!(!out.contains("\"subagents\"") && out.contains("\"attention\":\"shell\""), "{out}");
    assert!(out.matches("\"runningSubagents\":1,").count() == 1 && out.matches("\"runningSubagents\":0,").count() == 3, "{out}");
}

#[test]
fn ls_groups_by_repo() {
    let (code, out, _) = pud_ls("lsby", &["--by", "repo"], Some("a 1000\n"));
    assert_eq!(code, 0);
    let heads: Vec<&str> = out.lines().filter(|l| !l.starts_with(' ')).skip(1).collect();
    assert_eq!(heads, ["beta (1): 1 waiting", "gamma (1): 1 done", "alpha (2): -"], "{out}");
}

#[test]
fn ls_refuses_an_unknown_machine_and_grouping() {
    let (code, _, err) = pud_ls("lsbad", &["--machine", "nope"], None);
    assert_eq!(code, 2);
    assert!(err.contains("no machine nope"), "{err}");
    let (code, _, err) = pud_ls("lsbad2", &["--by", "dir"], None);
    assert_eq!(code, 2);
    assert!(err.contains("--by takes repo"), "{err}");
}

#[test]
fn status_has_a_needs_column() {
    let dir = Scratch::new("needs");
    fake_sessions(&dir);
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.contains("1 waiting, 2 done"), "{out}");
}

fn pud_read(dir: &std::path::Path, args: &[&str]) -> Ran {
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("read")
        .args(args)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", dir)
        // Inside tmux, $TMUX outranks TMUX_TMPDIR and would reach the owner's own server.
        .env_remove("TMUX")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn read_refuses_unknown_ambiguous_and_non_tmux_sessions() {
    let dir = Scratch::new("read-refuse");
    fake_sessions(&dir);
    let (code, _, err) = pud_read(&dir, &["nope"]);
    assert_eq!(code, 1);
    assert!(err.contains("no session matches nope"), "{err}");
    let (code, _, err) = pud_read(&dir, &["build"]);
    assert_eq!(code, 1);
    assert!(err.contains("not in tmux"), "{err}");
    std::fs::write(
        dir.join("claude/sessions/e.json"),
        format!("{{\"pid\":{},\"sessionId\":\"e\",\"name\":\"tidy\",\"tmux\":\"z:@1.%9\"}}", std::process::id()),
    )
    .unwrap();
    let (code, _, err) = pud_read(&dir, &["tidy"]);
    assert_eq!(code, 1);
    assert!(err.contains("matches here:tidy, here:tidy"), "{err}");
    let (code, _, err) = pud_read(&dir, &[]);
    assert_eq!(code, 2, "{err}");
}

/// Two machines, both this one, so each session is on both.
#[test]
fn a_name_on_two_machines_is_refused_and_machine_name_picks_one() {
    let dir = Scratch::new("two-machines");
    fake_sessions(&dir);
    let cfg = dir.join("two.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n[[machine]]\nname = \"there\"\n").unwrap();
    let run = |args: &[&str]| {
        let mut c = built();
        c.arg("--config").arg(&cfg).args(args).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state"));
        let out = c.env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("CLAUDE_CODE_SESSION_ID").output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let commands = |name: &'static str| {
        [
            vec!["read", name],
            vec!["attach", name],
            vec!["wait", name, "--until", "busy", "--timeout", "5"],
            vec!["send", name, "x"],
            vec!["interrupt", name],
            vec!["stop", name],
            vec!["limit", name, "agents", "3"],
        ]
    };
    for args in commands("build") {
        let (code, out, err) = run(&args);
        assert_eq!((code, out.as_str(), err.as_str()), (Some(1), "", "pud: build matches here:build, there:build; use one of these names\n"), "{args:?}");
    }
    for args in commands("nope:build") {
        let (code, _, err) = run(&args);
        assert_eq!((code, err.as_str()), (Some(1), "pud: no session matches nope:build: no machine nope in the config; names are in pud status\n"), "{args:?}");
    }
    for args in commands("there:build") {
        let (_, out, err) = run(&args);
        assert!((out.clone() + &err).contains("there:build") && !err.contains("matches"), "{args:?}: {out} {err}");
    }
}

#[test]
fn read_tails_a_real_pane_and_marks_it_seen() {
    let dir = Scratch::new("read-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output();
    let script = "printf 'one\\ntwo\\nthree\\n'; sleep 30";
    match tmux(&["new-session", "-d", "-s", "pudt", "-x", "80", "-y", "10", script]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let pane = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_id}"]).unwrap();
    let pane = String::from_utf8_lossy(&pane.stdout).trim().to_string();
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("a.json"),
        format!(
            "{{\"pid\":{},\"sessionId\":\"abc123\",\"name\":\"tail-me\",\"tmux\":\"pudt:@0.{pane}\",\"status\":\"idle\",\"statusUpdatedAt\":5}}",
            std::process::id()
        ),
    )
    .unwrap();
    // An agent's read shows the same and marks nothing.
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
    let mut agent = built();
    agent.arg("--config").arg(dir.join("machines.toml")).args(["read", "tail-me"]).env("CLAUDE_CODE_SESSION_ID", "overseer");
    agent.env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state")).env("TMUX_TMPDIR", &dir).env_remove("TMUX");
    let out = agent.output().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("three"), "{out:?}");
    assert!(!dir.join("state/pud/seen").exists());
    let (code, out, err) = pud_read(&dir, &["tail-me", "--lines", "2"]);
    let _ = tmux(&["kill-server"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "two\nthree\n");
    assert_eq!(std::fs::read_to_string(dir.join("state/pud/seen")).unwrap(), "abc123 5\n");
}

fn pud_wait(dir: &std::path::Path, args: &[&str]) -> Ran {
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("wait")
        .args(args)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("PUD_WAIT_INTERVAL_MS", "50")
        .env("TMUX_TMPDIR", dir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn wait_returns_at_once_for_sessions_already_there() {
    let dir = Scratch::new("wait-now");
    fake_sessions(&dir);
    let (code, out, err) = pud_wait(&dir, &["tidy", "d", "--until", "idle"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "idle: here:tidy, here:d\n");
    let (code, _, err) = pud_wait(&dir, &["build", "ask me", "--until", "waiting", "--any"]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn wait_sees_a_status_rewritten_while_it_runs() {
    let dir = Scratch::new("wait-rewrite");
    fake_sessions(&dir);
    let file = dir.join("claude/sessions/c.json");
    let text = format!(
        "{{\"pid\":{},\"sessionId\":\"c\",\"cwd\":\"/w/alpha\",\"name\":\"build\",\"status\":\"idle\",\"statusUpdatedAt\":9000}}\n",
        std::process::id()
    );
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        std::fs::write(file, text).unwrap();
    });
    let (code, out, err) = pud_wait(&dir, &["build", "--until", "idle", "--timeout", "20"]);
    writer.join().unwrap();
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "idle: here:build\n");
}

#[test]
fn wait_times_out_naming_the_stragglers() {
    let dir = Scratch::new("wait-timeout");
    fake_sessions(&dir);
    let (code, _, err) = pud_wait(&dir, &["build", "tidy", "--until", "idle", "--timeout", "1"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("timeout after 1s; not idle: here:build"), "{err}");
}

#[test]
fn wait_exits_2_when_a_session_ends() {
    let dir = Scratch::new("wait-ended");
    fake_sessions(&dir);
    let file = dir.join("claude/sessions/c.json");
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        std::fs::remove_file(file).unwrap();
    });
    let (code, _, err) = pud_wait(&dir, &["build", "--until", "idle", "--timeout", "20"]);
    writer.join().unwrap();
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("ended: here:build"), "{err}");
}

#[test]
fn wait_refuses_bad_names_and_arguments() {
    let dir = Scratch::new("wait-refuse");
    fake_sessions(&dir);
    let (code, _, err) = pud_wait(&dir, &["nope", "--until", "idle"]);
    assert_eq!(code, 1);
    assert!(err.contains("no session matches nope"), "{err}");
    std::fs::write(
        dir.join("claude/sessions/e.json"),
        format!("{{\"pid\":{},\"sessionId\":\"e\",\"name\":\"build\",\"status\":\"idle\"}}", std::process::id()),
    )
    .unwrap();
    let (code, _, err) = pud_wait(&dir, &["build", "--until", "idle"]);
    assert_eq!(code, 1);
    assert!(err.contains("build matches here:build, here:build"), "{err}");
    let (code, _, err) = pud_wait(&dir, &["tidy"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = pud_wait(&dir, &["tidy", "--until", "sleepy"]);
    assert_eq!(code, 2);
    assert!(err.contains("--until takes"), "{err}");
    let (code, _, err) = pud_read(&dir, &["tidy", "build"]);
    assert_eq!(code, 2, "{err}");
}

/// `TMUX_PANE` is the pane pud is told it runs in; the owner's own is never passed through.
fn pud_send(dir: &std::path::Path, args: &[&str], pane: Option<&str>) -> Ran {
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let mut c = built();
    c.arg("--config")
        .arg(&cfg)
        .args(args)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", dir)
        .env("PUD_SEND_HOLD_MS", "100")
        .env("PUD_STOP_WAIT_MS", "1000")
        .env("PUD_SEND_READ_MS", "500")
        // Inside tmux, $TMUX outranks TMUX_TMPDIR and would reach the owner's own server.
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    if let Some(p) = pane {
        c.env("TMUX_PANE", p);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn send_refuses_bad_arguments_with_the_fix() {
    let dir = Scratch::new("send-args");
    fake_sessions(&dir);
    for (args, want) in [
        (&["send"][..], "send needs the text last"),
        (&["send", "tidy"][..], "send needs sessions or --all"),
        (&["send", "--all", "tidy", "hi"][..], "--all takes no session names"),
        (&["send", "tidy", "--if", "busy", "hi"][..], "--if takes idle"),
        (&["interrupt"][..], "interrupt needs sessions"),
        (&["interrupt", "--all"][..], "interrupt takes session names"),
    ] {
        let (code, _, err) = pud_send(&dir, args, None);
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
    let (code, _, err) = pud_send(&dir, &["send", "nope", "hi"], None);
    assert_eq!(code, 1);
    assert!(err.contains("no session matches nope"), "{err}");
}

#[test]
fn send_gate_refuses_waiting_skips_busy_and_itself() {
    let dir = Scratch::new("send-gate");
    fake_sessions(&dir);
    let (code, out, _) = pud_send(&dir, &["send", "ask me", "build", "--", "-hi"], None);
    assert_eq!(code, 1);
    assert!(out.contains("here:ask me: refused: waiting on a question"), "{out}");
    assert!(out.contains("here:build: refused: not in tmux"), "{out}");
    let (code, out, _) = pud_send(&dir, &["interrupt", "ask me"], None);
    assert_eq!(code, 1);
    assert!(out.contains("Escape would dismiss it"), "{out}");
    // --all: only sessions in tmux, and not the pane running pud (tidy is %1).
    let (code, out, _) = pud_send(&dir, &["send", "--all", "--if", "idle", "--force", "hi"], Some("%1"));
    assert!(out.contains("here:tidy: skipped: this is the session running pud"), "{out}");
    assert!(out.contains("here:ask me: skipped: waiting, not idle"), "{out}");
    assert!(!out.contains("build"), "{out}");
    // d is idle and would be sent to, but this scratch tmux has no server.
    assert!(out.contains("here:d: failed: "), "{out}");
    assert_eq!(code, 1);
}

/// `pud as <name>` as sshd runs it: what the caller asked for is in the environment.
fn pud_as(dir: &std::path::Path, name: &str, asked: Option<&str>) -> Ran {
    let cfg = dir.join("machines.toml");
    // Notes each call, so that a test sees when pud goes to another machine.
    let ssh = dir.join("bin/ssh");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(&ssh, format!("#!/bin/sh\necho \"$@\" >> {}\nexit 255\n", dir.join("ssh-calls").display())).unwrap();
    std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(
        &cfg,
        "[[machine]]\nname = \"here\"\nbudget = 50\n[[machine]]\nname = \"desk\"\nssh = \"pud.invalid\"\n\
         [[machine]]\nname = \"phone\"\nallow = [\"ls\", \"read\", \"chat\", \"send\", \"interrupt\", \"answer\"]\n\
         [[machine]]\nname = \"watcher\"\nallow = [\"ls\"]\n",
    )
    .unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let mut c = built();
    c.arg("--config")
        .arg(&cfg)
        .args(["as", name])
        .env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()))
        .env("PUD_PS", dir.join("ps"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", dir)
        .env("PUD_SEND_HOLD_MS", "100")
        .env("PUD_SEND_READ_MS", "500")
        .envs(dir.join("tree").exists().then(|| ("PUD_PS_TREE", dir.join("tree"))))
        // sshd may pass no locale on.
        .env_remove("LANG")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("SSH_ORIGINAL_COMMAND");
    if let Some(a) = asked {
        c.env("SSH_ORIGINAL_COMMAND", a);
    }
    let out = c.output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn as_runs_only_what_allow_has_and_only_here() {
    let dir = Scratch::new("as");
    fake_sessions(&dir);
    let (code, out, err) = pud_as(&dir, "phone", Some("pud ls --json"));
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.starts_with("[{\"machine\":\"here\"") && out.contains("\"name\":\"ask me\"") && !out.contains("desk"), "{out}");
    // Codes and refusals are those of the commands themselves.
    let (code, out, _) = pud_as(&dir, "phone", Some("'pud' 'send' 'ask me' '--' 'it'\\''s\nfine'"));
    assert!(code == 1 && out.starts_with("here:ask me: refused: waiting on a question"), "{out}");
    let (code, out, _) = pud_as(&dir, "phone", Some("pud interrupt 'ask me'"));
    assert!(code == 1 && out.contains("Escape would dismiss it"), "{out}");
    let (code, _, err) = pud_as(&dir, "phone", Some("pud read build --lines 5"));
    assert!(code == 1 && err.contains("build is not in tmux"), "{err}");
    for asked in ["pud read desk:tidy", "pud send desk:tidy -- hi", "pud interrupt desk:tidy"] {
        let (code, _, err) = pud_as(&dir, "phone", Some(asked));
        assert!(code == 1 && err.contains("no session matches desk:tidy"), "{asked}: {err}");
    }
    for asked in [None, Some(""), Some("sh"), Some("pud send --force tidy -- hi"), Some("pud ls --json --machine desk"), Some("pud as phone")] {
        let (code, out, err) = pud_as(&dir, "phone", asked);
        assert_eq!((code, out.as_str(), err.lines().count()), (2, "", 1), "{asked:?}: {err}");
        assert!(err.contains("phone may only run pud ls --json"), "{asked:?}: {err}");
    }
    let (code, _, err) = pud_as(&dir, "phone", Some("pud send tidy -- '!id'"));
    assert!(code == 2 && err.contains("phone may not send text that starts with !"), "{err}");
    assert_eq!(pud_as(&dir, "watcher", Some("pud ls --json")).0, 0);
    let (code, _, err) = pud_as(&dir, "phone", Some("pud answer tidy 1f 1"));
    assert!(code == 4 && err.starts_with("pud: replaced: "), "{err}");
    let (code, _, err) = pud_as(&dir, "watcher", Some("pud answer tidy 1f 1"));
    assert!(code == 2 && err.contains("watcher may not use answer"), "{err}");
    let (code, _, err) = pud_as(&dir, "watcher", Some("pud send tidy -- hi"));
    assert!(code == 2 && err.contains("watcher may not use send"), "{err}");
    // Two of the pool without allow, and one that is not there.
    for name in ["desk", "here", "nobody"] {
        let (code, _, err) = pud_as(&dir, name, Some("pud ls --json"));
        assert!(code == 2 && err.contains(&format!("no machine {name} with allow")), "{err}");
    }
    assert!(!dir.join("ssh-calls").exists(), "pud went to another machine");
    // Whoever only comes in is no machine of the pool.
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n[[machine]]\nname = \"phone\"\nallow = [\"ls\"]\n").unwrap();
    let (code, out, _) = pud(&cfg, &["status"]);
    assert!(code == 0 && !out.contains("phone"), "{out}");
    assert_eq!(pud(&cfg, &["ls", "--machine", "phone"]).0, 2);
}

#[test]
fn chat_gives_the_conversation_and_then_only_what_is_new() {
    let dir = Scratch::new("chat");
    fake_sessions(&dir);
    let (code, _, err) = pud_send(&dir, &["chat", "tidy"], None);
    assert!(code == 1 && err.contains("no transcript yet"), "{err}");
    let project = dir.join("claude/projects/-w-elsewhere");
    std::fs::create_dir_all(&project).unwrap();
    let file = project.join("a.jsonl");
    let typed = |id: &str, text: &str| format!("{{\"type\":\"user\",\"uuid\":\"{id}\",\"parentUuid\":\"p-{id}\",\"timestamp\":\"T\",\"origin\":{{\"kind\":\"human\"}},\"message\":{{\"content\":\"{text}\"}}}}\n");
    let reply = "{\"type\":\"assistant\",\"uuid\":\"a1\",\"parentUuid\":\"u1\",\"timestamp\":\"T\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"on it\\u001b[2J\"},{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{\"file_path\":\"/x\"}}]}}\n";
    std::fs::write(&file, typed("u1", "fix it") + reply).unwrap();
    let (code, out, err) = pud_send(&dir, &["chat", "tidy"], None);
    assert_eq!((code, out.as_str()), (0, "user: fix it\nassistant: on it?[2J\ntool Read: /x\n"), "{err}");
    let (code, out, _) = pud_send(&dir, &["chat", "tidy", "--json", "--limit", "1"], None);
    assert_eq!(code, 0);
    assert_eq!(out, "{\"sessionId\":\"a\",\"harness\":\"claude\",\"status\":\"idle\",\"more\":true,\"reset\":false,\"messages\":[{\"id\":\"a1.1\",\"at\":\"T\",\"role\":\"tool\",\"from\":\"Read\",\"text\":\"/x\",\"cut\":false}]}\n");
    // What is new, through the phone's key too, and past the first megabyte of a long file.
    let long = typed("u1", "fix it") + reply + &format!("{{\"uuid\":\"t\",\"type\":\"user\",\"toolUseResult\":\"{}\"}}\n", "x".repeat(3 << 20)) + &typed("u2", "thanks");
    std::fs::write(&file, long + "{\"type\":\"user\",\"uuid\":\"u3\",\"mess").unwrap();
    let (code, out, err) = pud_as(&dir, "phone", Some("pud chat a --json --after a1.1"));
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("\"reset\":false,\"messages\":[{\"id\":\"u2\"") && !out.contains("fix it"), "{out}");
    let (_, out, _) = pud_as(&dir, "phone", Some("pud chat a --json --after gone --limit 2"));
    assert!(out.contains("\"more\":true,\"reset\":true,\"messages\":[{\"id\":\"a1.1\""), "{out}");
    let (code, _, err) = pud_as(&dir, "watcher", Some("pud chat a --json"));
    assert!(code == 2 && err.contains("watcher may not use chat"), "{err}");
    // Neither a link nor a pipe is read: a jailed session could put one there.
    std::fs::rename(&file, dir.join("real.jsonl")).unwrap();
    std::os::unix::fs::symlink(dir.join("real.jsonl"), &file).unwrap();
    assert!(pud_send(&dir, &["chat", "tidy"], None).2.contains("no transcript yet"));
    for (args, want) in [(&["chat"][..], "chat needs a session"), (&["chat", "a", "--limit", "0"], "--limit takes 1 to 1000"), (&["ls", "--after", "x"], "are for pud chat")] {
        let (code, _, err) = pud_send(&dir, args, None);
        assert!(code == 2 && err.contains(want), "{args:?}: {err}");
    }
}

#[test]
fn only_the_owners_look_turns_done_into_idle() {
    let dir = Scratch::new("saw");
    fake_sessions(&dir);
    let project = dir.join("claude/projects/-w");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("a.jsonl"), "{\"type\":\"user\",\"uuid\":\"u1\",\"timestamp\":\"T\",\"origin\":{\"kind\":\"human\"},\"message\":{\"content\":\"hi\"}}\n").unwrap();
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let run = |args: &[&str], agent: Option<&str>| {
        let mut c = built();
        c.arg("--config").arg(&cfg).args(args).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("CLAUDEJAIL_HOME", dir.join("jail"));
        c.env("XDG_STATE_HOME", dir.join("state")).env("PUD_PS", dir.join("ps")).env("TMUX_TMPDIR", &dir).env_remove("TMUX");
        if let Some(id) = agent {
            c.env("CLAUDE_CODE_SESSION_ID", id);
        }
        let out = c.output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let state = || {
        let out = run(&["ls"], None);
        out.lines().find(|l| l.contains("tidy")).unwrap().split_whitespace().nth(1).unwrap().to_string()
    };
    assert_eq!(state(), "done");
    assert_eq!(run(&["chat", "tidy"], Some("overseer")), "user: hi\n");
    assert!(state() == "done" && !dir.join("state/pud/seen").exists());
    // An empty one is no session.
    run(&["chat", "tidy"], Some(""));
    assert_eq!(state(), "idle");
}

#[test]
fn chat_sub_gives_a_subagents_conversation_and_leaves_the_session_unseen() {
    let dir = Scratch::new("chat-sub");
    fake_sessions(&dir);
    let session = dir.join("claude/projects/-w/a");
    std::fs::create_dir_all(session.join("subagents")).unwrap();
    let file = session.join("subagents/agent-1f.jsonl");
    let line = |id: &str, text: &str| format!("{{\"type\":\"user\",\"isSidechain\":true,\"uuid\":\"{id}\",\"timestamp\":\"T\",\"message\":{{\"content\":\"{text}\"}}}}\n");
    std::fs::write(&file, line("t1", "count them")).unwrap();
    let (code, out, err) = pud_send(&dir, &["chat", "tidy", "--sub", "agent-1f"], None);
    assert_eq!((code, out.as_str()), (0, "peer parent: count them\n"), "{err}");
    let (_, out, _) = pud_send(&dir, &["chat", "tidy", "--sub", "agent-1f", "--json", "--after", "t1"], None);
    assert_eq!(out, "{\"sessionId\":\"a\",\"sub\":\"agent-1f\",\"harness\":\"claude\",\"status\":\"idle\",\"more\":false,\"reset\":false,\"messages\":[]}\n");
    assert!(!dir.join("state/pud/seen").exists());
    for id in ["agent-2", "../a", "", "$(id)"] {
        let (code, _, err) = pud_send(&dir, &["chat", "tidy", "--sub", id], None);
        assert!(code == 1 && err.contains("ids are in pud ls --tree --all --json"), "{id}: {err}");
    }
    let (code, _, err) = pud_send(&dir, &["ls", "--sub", "x"], None);
    assert!(code == 2 && err.contains("are for pud chat"), "{err}");
    // The phone's key may, with the right to chat, and finds the ids with the right to ls. It is not shown the processes.
    std::fs::write(session.join("subagents/agent-1f.meta.json"), "{\"agentType\":\"general\",\"description\":\"count\"}").unwrap();
    let (code, out, err) = pud_as(&dir, "phone", Some("pud ls --json --tree"));
    assert!(code == 0 && out.contains("\"subagents\":[{\"id\":\"agent-1f\"") && !out.contains("\"processes\""), "{out}{err}");
    // Nor the command in `why`: a shell under this test process, which every fake session has as its pid.
    let me = std::process::id();
    std::fs::write(dir.join("tree"), format!("  9100 {me}  3000  40 /bin/zsh -c source /h/.claude/shell-snapshots/snapshot-zsh-1.sh && eval 'tool --key hunter2' < /dev/null && pwd -P >| /tmp/cwd\n")).unwrap();
    for asked in ["pud ls --json", "pud ls --json --tree"] {
        let (_, out, _) = pud_as(&dir, "phone", Some(asked));
        assert!(out.contains("\"why\":\"background shell\"") && !out.contains("hunter2"), "{out}");
    }
    let (code, out, err) = pud_as(&dir, "phone", Some("pud chat a --json --sub agent-1f"));
    assert!(code == 0 && out.contains("\"sub\":\"agent-1f\"") && out.contains("count them"), "{out}{err}");
    let (code, _, err) = pud_as(&dir, "watcher", Some("pud chat a --json --sub agent-1f"));
    assert!(code == 2 && err.contains("watcher may not use chat"), "{err}");
    assert!(!dir.join("state/pud/seen").exists());
    // A link in the place of a directory is not followed.
    std::fs::rename(&session, dir.join("real")).unwrap();
    std::os::unix::fs::symlink(dir.join("real"), &session).unwrap();
    assert!(pud_send(&dir, &["chat", "tidy", "--sub", "agent-1f"], None).2.contains("no subagent agent-1f"));
}

#[test]
fn send_pastes_into_a_real_pane() {
    let dir = Scratch::new("send-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output();
    match tmux(&["new-session", "-d", "-s", "pudt", "-x", "80", "-y", "10", "cat"]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    let pane = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_id}"]).unwrap();
    let pane = String::from_utf8_lossy(&pane.stdout).trim().to_string();
    // The gate checks that the session's process leads its pane.
    let pid = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_pid}"]).unwrap();
    let pid = String::from_utf8_lossy(&pid.stdout).trim().to_string();
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("a.json"),
        format!(
            "{{\"pid\":{},\"sessionId\":\"abc123\",\"name\":\"cat\",\"tmux\":\"pudt:@0.{pane}\",\"status\":\"idle\",\"statusUpdatedAt\":5}}",
            pid
        ),
    )
    .unwrap();
    let text = "it's $HOME `x`";
    let (code, out, err) = pud_send(&dir, &["send", "cat", text], None);
    std::fs::write(dir.join("pre.md"), "[With {via}]\n").unwrap();
    let pre = dir.join("pre.md");
    let with = |text| pud_send(&dir, &["send", "cat", "--preamble", pre.to_str().unwrap(), text], None);
    let (sent, slash) = (with("second"), with("/compact"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let shown = tmux(&["capture-pane", "-p", "-t", &pane]).unwrap();
    let buffers = tmux(&["list-buffers"]).unwrap();
    let _ = tmux(&["kill-server"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "here:cat: sent; NO TURN STARTED: it may sit in the prompt box, see pud read\n");
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains(text), "{shown}");
    assert!(sent.0 == 0 && shown.contains("[With pud send]") && shown.contains("second"), "{shown}{}", sent.2);
    assert!(slash.0 == 2 && slash.2.contains("send it alone") && !shown.contains("/compact"), "{shown}{}", slash.2);
    assert!(buffers.stdout.is_empty(), "the named buffer is deleted");
}

/// As when Claude asks whether to trust a new directory: it runs, and has written no session file.
#[test]
fn a_started_session_with_no_file_yet_is_found_by_its_tmux_name() {
    let dir = Scratch::new("nofile-tmux");
    let _server = KillServer(dir.clone());
    fake_sessions(&dir);
    // Claude, as far as its process name says.
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/cat", dir.join("bin/claude")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/cat", dir.join("bin/codex")).unwrap();
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output();
    match tmux(&["new-session", "-d", "-s", "pud-new-1", "-x", "80", "-y", "10", &format!("echo trust-this-folder; exec {}", dir.join("bin/claude").display())]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    tmux(&["new-session", "-d", "-s", "pud-shell-1", "exec cat"]).unwrap();
    // What it was started as does not say what it shows.
    tmux(&["set-option", "-t", "=pud-shell-1:", "@pud_harness", "claude"]).unwrap();
    // b has a file and is in this session; another agent in a second pane is not another session.
    tmux(&["new-session", "-d", "-s", "pud-beta-1", &format!("exec {}", dir.join("bin/codex").display())]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let read = pud_send(&dir, &["read", "pud-new-1"], None);
    let plain = pud_send(&dir, &["send", "pud-new-1", "typed-text"], None);
    let unforced = String::from_utf8_lossy(&tmux(&["capture-pane", "-p", "-t", "=pud-new-1:"]).unwrap().stdout).into_owned();
    let forced = pud_send(&dir, &["send", "--force", "pud-new-1", "typed-text"], None);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let shown = String::from_utf8_lossy(&tmux(&["capture-pane", "-p", "-t", "=pud-new-1:"]).unwrap().stdout).into_owned();
    // Not by the start of the name: only what pud start printed.
    let part = pud_send(&dir, &["send", "--force", "pud-new", "x"], None);
    let shell = pud_send(&dir, &["send", "--force", "pud-shell-1", "x"], None);
    // Two machines (both this one) with a session of that name.
    std::fs::write(dir.join("two.toml"), "[[machine]]\nname = \"here\"\n[[machine]]\nname = \"there\"\n").unwrap();
    let two = pud_send(&dir, &["--config", dir.join("two.toml").to_str().unwrap(), "send", "--force", "pud-new-1", "x"], None);
    let named = pud_send(&dir, &["--config", dir.join("two.toml").to_str().unwrap(), "send", "--force", "there:pud-new-1", "x"], None);
    let split = pud_send(&dir, &["send", "pud-beta-1", "x"], None);
    let bare = pud_as(&dir, "phone", Some("pud read pud-new-1"));
    let _ = tmux(&["kill-server"]);
    assert_eq!((read.0, read.1.as_str()), (0, "trust-this-folder\n"), "{}", read.2);
    assert!(bare.0 == 0 && bare.1.starts_with("trust-this-folder\n"), "without a locale: {} {}", bare.1, bare.2);
    assert_eq!(plain.0, 1);
    assert!(plain.1.starts_with("here:pud-new-1: refused: it has no session file yet") && !unforced.contains("typed-text"), "{} {unforced}", plain.1);
    assert_eq!((forced.0, forced.1.as_str()), (0, "here:pud-new-1: sent; whether it had an effect is not known\n"), "{}", forced.2);
    assert!(shown.contains("typed-text"), "{shown}");
    assert!(shell.0 == 1 && shell.2.contains("shows no Claude session, so pud does not type into it"), "{}", shell.2);
    assert!(two.0 == 1 && two.2.contains("pud-new-1 matches here:pud-new-1, there:pud-new-1; use one of these names"), "{}", two.2);
    assert!(named.0 == 0 && named.1.starts_with("there:pud-new-1: sent"), "{} {}", named.1, named.2);
    assert!(split.1.starts_with("here:ask me: refused: ") && !split.2.contains("matches"), "{} {}", split.1, split.2);
    assert!(part.0 == 1 && part.2.contains("no session matches pud-new"), "{}", part.2);
}

#[test]
fn ui_lists_reads_and_sends_by_number() {
    use std::io::Write;
    let dir = Scratch::new("ui-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output();
    match tmux(&["new-session", "-d", "-s", "pudt", "-x", "80", "-y", "10", "echo hello-pane; exec cat"]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    let pane = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_id}"]).unwrap();
    let pane = String::from_utf8_lossy(&pane.stdout).trim().to_string();
    // The gate checks that the session's process leads its pane.
    let pid = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_pid}"]).unwrap();
    let pid = String::from_utf8_lossy(&pid.stdout).trim().to_string();
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("a.json"),
        format!(
            "{{\"pid\":{},\"sessionId\":\"abc123\",\"name\":\"cat\",\"cwd\":\"/x/demo\",\"tmux\":\"pudt:@0.{pane}\",\"status\":\"idle\",\"statusUpdatedAt\":5}}",
            pid
        ),
    )
    .unwrap();
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    // One subagent that runs, whose conversation can be read, and one that is over.
    let subs = dir.join("claude/projects/-x-demo/abc123/subagents");
    std::fs::create_dir_all(&subs).unwrap();
    std::fs::write(subs.join("agent-1f.meta.json"), "{\"agentType\":\"general\",\"description\":\"count them\"}").unwrap();
    std::fs::write(subs.join("agent-2f.meta.json"), "{\"agentType\":\"general\",\"description\":\"long over\",\"finished\":true}").unwrap();
    std::fs::write(subs.join("agent-1f.jsonl"), "{\"type\":\"user\",\"isSidechain\":true,\"uuid\":\"t1\",\"timestamp\":\"2026-12-28T00:00:00.000Z\",\"message\":{\"content\":\"how many files\"}}\n").unwrap();
    // An empty PUD_PS: no other agent of this machine gets a row, so the session is number 1.
    std::fs::write(dir.join("ps"), "").unwrap();
    let mut child = built()
        .arg("--config")
        .arg(&cfg)
        .arg("ui")
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("CLAUDEJAIL_HOME", dir.join("jail"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &dir)
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .env("PUD_SEND_HOLD_MS", "100")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"9\n1\nnot a command\na2\na1\ns not-for-it\nb\ns typed-text\nb\nq\n").unwrap();
    let out = child.wait_with_output().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let shown = tmux(&["capture-pane", "-p", "-t", &pane]).unwrap();
    let _ = tmux(&["kill-server"]);
    let out_text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{out_text}");
    for want in [" 1 done ", "demo (1 agent): cat", "\na1 agent general: count them\n", "* no agent a2", "peer parent: how many files\n", "* not sent: a subagent can only be read", "* no session 9", "hello-pane", "* not sent; to reply", "here:cat: sent"] {
        assert!(out_text.contains(want), "{want} missing: {out_text}");
    }
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("typed-text") && !shown.contains("not a command") && !shown.contains("not-for-it") && !out_text.contains("long over"), "{shown}");
    assert!(std::fs::read_to_string(dir.join("state/pud/seen")).unwrap().contains("abc123 5"));
}

#[test]
fn a_manual_login_machine_is_never_dialled_before_pud_login() {
    let dir = Scratch::new("login");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nlogin = \"manual\"\n").unwrap();
    // A stub ssh: `up` stands for the master; the probe runs in a local sh.
    let body = format!(
        "D={}\necho \"$*\" >> $D/calls\ncase \"$*\" in *'-O check'*) [ -e $D/up ];; '-f -N'*) : > $D/up;; *' sh -s') exec sh -s;; *) exit 9;; esac\n",
        dir.display()
    );
    stub(&dir.join("bin"), "ssh", &body);
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    std::fs::create_dir_all(dir.join("run")).unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let run = |args: &[&str]| {
        let out = built()
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()))
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
            .env("CLAUDEJAIL_HOME", dir.join("jail"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("TMUX_TMPDIR", &dir)
            .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
            .env_remove("TMUX")
            .output()
            .unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (_, _, err) = run(&["ls"]);
    assert_eq!(err, "pud: far: needs a login: run pud login far\n");
    assert_eq!(run(&["clean"]).2, err);
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert!(calls.lines().all(|l| l.contains("-O check") || l.starts_with("-G ")), "{calls}");
    let (code, out, err) = run(&["login", "far"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("far: logged in"), "{out}");
    assert_eq!(run(&["login", "far"]).1, "far: already logged in\n");
    let (code, _, err) = run(&["ls"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(run(&["login", "nope"]).0, 2);
}

/// `run_scene` with `login = "manual"` and a stub ssh that acts as the real one: `up` is the connection, `full` how many
/// calls still find it full (only those that hold the text in `full-for`, if there), and `own` lists those that would open one.
fn ride_scene(name: &str) -> (Scratch, PathBuf) {
    let (dir, repo) = run_scene(name);
    let ssh = std::fs::read_to_string(dir.join("bin/ssh")).unwrap();
    let runs = ssh.lines().filter(|l| l.contains("exec sh -c")).collect::<Vec<_>>().join("\n");
    let body = r#"D=@
printf '%s\n' "$*" | tr '\n' ' ' >>$D/calls; echo >>$D/calls
all="$*"; log=/dev/stderr
case $1 in
  -G) echo "controlpath $D/run/pud/ssh-abc"; exit;;
  -O) if [ -e $D/late ]; then rm $D/late; : >$D/up; exit 1; fi; [ -e $D/up ]; exit;;
  -f) [ ! -e $D/slow ] || sleep 1; : >$D/up; exit;;
esac
while :; do case $1 in -o) shift 2;; -E) log=$2; shift 2;; -t|--) shift;; far-host) shift; break;; *) exit 9;; esac; done
lost() { echo 'Connection closed by UNKNOWN port 65535' >>$log; exit 255; }
[ $log = /dev/stderr ] || true >>$log || exit 1
case "$all" in *'exec 9>>.git/pud-lock'*) [ ! -e $D/unasked ] || { echo "mux_client_request_session: $(cat $D/unasked)" >>$log; exit 255; };; esac
[ ! -e $D/noisy ] || echo '/h/.ssh/config line 1: Unsupported option "rsaauthentication"' >>$log
rides=; case "$all" in *ControlMaster=no*ProxyCommand=false*) rides=1;; esac
if [ -e $D/dying ]; then rm -f $D/up; fi
if [ ! -e $D/up ]; then [ -n "$rides" ] && lost; echo "$all" >>$D/own; fi
n=$(cat $D/full 2>/dev/null || echo 0)
if [ $n -gt 0 ]; then case "$all" in *"$(cat $D/full-for 2>/dev/null)"*)
  echo $((n - 1)) >$D/full
  echo 'mux_client_request_session: session request failed: Session open refused by peer' >>$log
  [ -n "$rides" ] && lost; echo "$all" >>$D/own;;
esac; fi
"#;
    stub(&dir.join("bin"), "ssh", &(body.replace('@', &dir.display().to_string()) + "unset XDG_CACHE_HOME XDG_CONFIG_HOME\n" + &runs));
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nlogin = \"manual\"\n").unwrap();
    std::fs::write(dir.join("up"), "").unwrap();
    (dir, repo)
}

/// The owner's key is asked for a touch by any call that can open a connection.
#[test]
fn only_a_login_can_open_a_connection_to_a_manual_machine() {
    let (dir, repo) = ride_scene("ride-all");
    // With no session of any name, or start would look for a free one for ever.
    stub(&dir.join("bin"), "tmux", "[ \"$1\" != has-session ]\n");
    stub(&dir.join("bin"), "claude", "exit 0\n");
    fake_sessions(&dir);
    std::fs::create_dir_all(dir.join("far/proj")).unwrap();
    git_in(&dir.join("far/proj"), &["init", "-q"]);
    git_in(&dir.join("far/proj"), &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "there", "--allow-empty"]);
    // The repo as it is named on both sides.
    let there = |args: &[&str]| run_command(&dir, &repo, args).env("HOME", &*dir).env("PUD_SEND_HOLD_MS", "0").output().unwrap();
    // Each with a part of the call it is here for.
    for (args, part) in [
        (&["ls"][..], "sh -s"),
        (&["read", "tidy"], "capture-pane"),
        (&["send", "tidy", "hello"], "tmux"),
        (&["interrupt", "tidy"], "tmux"),
        (&["attach", "tidy"], "'attach'"),
        (&["limit", "far", "working", "2"], "limits"),
        (&["facts", "far", "--refresh"], "end=1"),
        (&["run", "--on", "far", "--get", "out", "--", "echo x >out"], "git -c core.hooksPath=/dev/null receive-pack"),
        (&["run", "--on", "far", "--", "true"], "exec 9>>.git/pud-lock"),
        (&["fetch", "~/proj", "--on", "far"], "git upload-pack"),
        (&["start", "~/proj", "--on", "far", "--send", "--force"], "receive-pack"),
        (&["clean"], "pud/run"),
        (&["clean", "--gone"], "pud-from"),
        (&["clean", "--all"], "pud/run"),
        (&["events", "--consumer", "me"], "sh -s"),
        (&["wait", "tidy", "--until", "idle"], "sh -s"),
    ] {
        let _ = std::fs::remove_file(dir.join("calls"));
        let out = there(args);
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap_or_default();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let calls: Vec<&str> = calls.lines().filter(|l| !l.starts_with("-G ")).collect();
        assert!(calls.iter().any(|l| l.starts_with("-O check ")), "{args:?}: {said}");
        assert!(calls.iter().any(|l| l.contains(part)), "{args:?} made no call with {part}: {said}\n{}", calls.join("\n"));
        for l in calls {
            assert!(l.contains("ControlMaster=no") && l.contains("ProxyCommand=false") && l.contains("ControlPath=") && !l.contains("ControlMaster=auto"), "{args:?}: {l}");
        }
    }
    // The control path is asked for once in a process.
    let _ = std::fs::remove_file(dir.join("calls"));
    assert_eq!(there(&["run", "--on", "far", "--", "true"]).status.code(), Some(0));
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|l| l.starts_with("-G ")).count(), 1, "{calls}");
}

#[test]
fn a_connection_that_ends_before_the_call_is_not_made_anew() {
    let (dir, repo) = ride_scene("ride-gone");
    // Up when pud looks, and gone when it calls.
    std::fs::write(dir.join("dying"), "").unwrap();
    let (_, _, err) = pud_run(&dir, &repo, &["ls"]);
    assert_eq!(err, "pud: far: needs a login: run pud login far\n");
    assert!(!dir.join("own").exists());
}

#[test]
fn a_full_connection_is_waited_for_and_said() {
    let (dir, repo) = ride_scene("ride-full");
    let full = |n: u32, of: &str| {
        std::fs::write(dir.join("full"), n.to_string()).unwrap();
        std::fs::write(dir.join("full-for"), of).unwrap();
    };
    let quick = |args: &[&str]| {
        let out = run_command(&dir, &repo, args).env("PUD_FULL_WAIT_MS", "0").env("PUD_WAIT_INTERVAL_MS", "50").output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let full_line = "connection full: every session of the one to far is in use; try again when a run or attach there ends, or raise MaxSessions in its sshd_config";
    full(1, "");
    let (code, _, err) = pud_run(&dir, &repo, &["ls"]);
    assert_eq!((code, err.as_str()), (0, ""), "it had room again");
    full(99, "");
    assert_eq!(quick(&["ls"]).2, format!("pud: far: {full_line}\n"));
    let (code, _, err) = quick(&["run", "--on", "far", "--", "true"]);
    assert_eq!((code, err), (125, format!("pud: far cannot take it: {full_line}\n")));
    // The push, and the run itself: once, whatever was refused before it.
    let ran = dir.join("ran");
    let line = format!("echo x >>{}", ran.display());
    for of in ["receive-pack", "exec 9>>.git/pud-lock"] {
        let _ = std::fs::remove_file(&ran);
        full(2, of);
        let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", &line]);
        assert_eq!(code, 0, "{of}: {err}");
        assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n", "{of}");
        assert!(!err.contains("refused by peer"), "{err}");
        full(99, of);
        let (code, _, err) = quick(&["run", "--on", "far", "--", &line]);
        assert!(code == 125 && err.ends_with(&format!("pud: far: {full_line}\n")), "{of}: {code} {err}");
        assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n", "{of}");
    }
    // A command that says the same and ends as ssh does did run.
    full(0, "");
    let _ = std::fs::remove_file(&ran);
    let liar = format!("{line}; echo 'mux_client_request_session: session request failed: Session open refused by peer' >&2; exit 255");
    assert_eq!(pud_run(&dir, &repo, &["run", "--on", "far", "--", &liar]).0, 255);
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n");
    // What waits goes on waiting.
    full(1, "");
    let (code, _, err) = quick(&["run", "--on", "far", "--wait", "--timeout", "60", "--", "true"]);
    assert!(code == 0 && err.contains("waiting up to 60s for room; far: connection full"), "{code} {err}");
    full(1, "exec 9>>.git/pud-lock");
    let (code, _, err) = quick(&["run", "--on", "far", "--wait", "--timeout", "60", "--", "true"]);
    assert!(code == 0 && err.contains("looking again"), "{code} {err}");
    // An old option in the owner's ssh config, which ssh names first, changes none of this.
    std::fs::write(dir.join("noisy"), "").unwrap();
    std::fs::remove_file(&ran).unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", &format!("{line}; exit 255")]);
    assert_eq!((code, std::fs::read_to_string(&ran).unwrap().as_str()), (255, "x\n"), "it ran: {err}");
    for of in ["sh -s", "receive-pack", "exec 9>>.git/pud-lock"] {
        full(1, of);
        let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
        assert_eq!(code, 0, "{of}: {err}");
    }
    std::fs::remove_file(dir.join("noisy")).unwrap();
    // The master went away as it was asked, or ssh's words cannot be kept: neither is a code of the command.
    for said in ["write packet: Broken pipe", "send fds failed"] {
        std::fs::write(dir.join("unasked"), said).unwrap();
        let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
        assert!(code == 125 && err.contains(said), "{code} {err}");
    }
    std::fs::remove_file(dir.join("unasked")).unwrap();
    let locked = |mode| std::fs::set_permissions(dir.join("run/pud"), std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    locked(0o500);
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    locked(0o700);
    assert!(code == 125 && err.contains("cannot write "), "{code} {err}");
    // A name that is wrong is not looked for without end, nor the reason said each time.
    full(9999, "");
    let mut search = run_command(&dir, &repo, &["wait", "typo", "--until", "idle"]);
    let mut search = search.env("PUD_FULL_WAIT_MS", "0").env("PUD_WAIT_INTERVAL_MS", "50").env("PUD_WAIT_SEARCH_MS", "1500").stderr(std::process::Stdio::piped()).spawn().unwrap();
    for _ in 0..200 {
        if search.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = search.kill();
    let out = search.wait_with_output().unwrap();
    let want = format!("pud: far: {full_line}\npud: no session matches typo; names are in pud ls\n");
    assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned()), (Some(1), want));
    fake_sessions(&dir);
    full(2, "");
    let (code, out, err) = quick(&["wait", "tidy", "--until", "idle"]);
    assert_eq!((code, out.as_str()), (0, "idle: far:tidy\n"), "{err}");
    assert!(!dir.join("own").exists(), "none opened a connection of its own");
}

/// ssh makes the socket only after the touch, so without a lock the second login opens a connection that nothing can ride.
#[test]
fn two_logins_at_once_open_one_connection() {
    let (dir, repo) = ride_scene("ride-login");
    std::fs::remove_file(dir.join("up")).unwrap();
    std::fs::write(dir.join("slow"), "").unwrap();
    let login = || run_command(&dir, &repo, &["login", "far"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let both = [login(), login()].map(|c| c.wait_with_output().unwrap());
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    let logins: Vec<&str> = calls.lines().filter(|l| l.starts_with("-f ")).collect();
    let path = format!("ControlPath={}/run/pud/ssh-%C", dir.display());
    assert_eq!(logins, [format!("-f -N -o ControlMaster=auto -o {path} -o ControlPersist=yes -o ConnectTimeout=5 -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -- far-host ")]);
    let mut said = both.map(|o| (o.status.code(), String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or_default().to_string()));
    said.sort();
    assert_eq!(said[0], (Some(0), "far: already logged in".into()));
    assert!(said[1].0 == Some(0) && said[1].1.starts_with("far: logged in"), "{said:?}");
}

/// The other login ended between the first look and the lock.
#[test]
fn a_login_looks_again_once_it_is_its_turn() {
    let (dir, repo) = ride_scene("ride-late");
    std::fs::remove_file(dir.join("up")).unwrap();
    std::fs::write(dir.join("late"), "").unwrap();
    assert_eq!(pud_run(&dir, &repo, &["login", "far"]).1, "far: already logged in\n");
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert!(!calls.lines().any(|l| l.starts_with("-f ")), "{calls}");
}

#[test]
fn a_machine_without_proc_is_read_as_a_mac() {
    let dir = Scratch::new("mac");
    let bin = dir.join("bin");
    stub(&bin, "sysctl", "case \"$2\" in vm.loadavg) echo '{ 1.20 1.21 1.30 }';; hw.memsize) echo 8589934592;; esac\n");
    stub(&bin, "vm_stat", "printf 'Mach Virtual Memory Statistics: (page size of 4096 bytes)\\nPages free:      48396.\\nPages active:   813286.\\nPages inactive: 794500.\\nPages speculative: 24249.\\n'\n");
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for (file, pid) in [("live", std::process::id()), ("dead", 4_999_999)] {
        let json = format!("{{\"pid\":{pid},\"sessionId\":\"{file}\",\"name\":\"{file}\",\"cwd\":\"/x/demo\",\"status\":\"idle\",\"statusUpdatedAt\":5}}");
        std::fs::write(sessions.join(format!("{file}.json")), json).unwrap();
    }
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n").unwrap();
    let run = |args: &[&str]| {
        let out = built()
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .env("PUD_NOPROC", "1")
            // It stands in before the Mac's sysctl and vm_stat are asked.
            .env_remove("PUD_LOAD")
            .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
            .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
            .env("CLAUDEJAIL_HOME", dir.join("jail"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("TMUX_TMPDIR", &dir)
            .env_remove("TMUX")
            .output()
            .unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    };
    let out = run(&["ls"]);
    assert!(out.contains("/x/demo  live") && !out.contains("dead"), "{out}");
    let out = run(&["status"]);
    assert!(out.contains("58%") && !out.contains("/tmp is memory"), "{out}");
    assert!(run(&["status", "--json"]).contains("\"tmp_kb\":null"));
}

/// Ends the scratch tmux server even when an assertion fails: a server left behind keeps every
/// file it inherited open, cargo's build-slot locks included.
struct KillServer(PathBuf);

impl Drop for KillServer {
    fn drop(&mut self) {
        let _ = Command::new("tmux").arg("kill-server").env("TMUX_TMPDIR", &self.0).env_remove("TMUX").output();
    }
}

#[test]
fn stop_exits_kills_with_force_and_leaves_other_sessions() {
    let dir = Scratch::new("stop-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("TMUX_PANE").output();
    let mut panes = vec![];
    for (name, cmd) in [("pud-ok", "read l; [ \"$l\" = /exit ]"), ("pud-stuck", "cat"), ("mine", "cat")] {
        match tmux(&["new-session", "-d", "-s", name, "-x", "80", "-y", "10", "sh", "-c", cmd]) {
            Ok(o) if o.status.success() => {}
            _ => {
                eprintln!("skipped: no working tmux");
                return;
            }
        }
        let p = tmux(&["list-panes", "-t", &format!("={name}:"), "-F", "#{pane_id} #{pane_pid}"]).unwrap();
        let p = String::from_utf8_lossy(&p.stdout).trim().to_string();
        let (pane, pid) = p.split_once(' ').unwrap();
        panes.push((pane.to_string(), pid.to_string()));
    }
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for (i, name) in ["pud-ok", "pud-stuck", "mine"].iter().enumerate() {
        std::fs::write(
            sessions.join(format!("{i}.json")),
            format!(
                "{{\"pid\":{},\"sessionId\":\"id{i}\",\"name\":\"{name}\",\"tmux\":\"{name}:@0.{}\",\"status\":\"idle\",\"statusUpdatedAt\":5}}",
                panes[i].1, panes[i].0
            ),
        )
        .unwrap();
    }
    let (code, out, err) = pud_send(&dir, &["stop", "pud-ok"], None);
    assert_eq!((code, out.as_str()), (0, "here:pud-ok: exited\n"), "{err}");
    let (code, out, _) = pud_send(&dir, &["stop", "pud-stuck", "mine"], None);
    assert_eq!(code, 1);
    assert!(out.contains("here:pud-stuck: refused: still running after /exit; pud stop pud-stuck --force kills it"), "{out}");
    assert!(out.contains("here:mine: refused: mine was not started by pud"), "{out}");
    let (code, out, _) = pud_send(&dir, &["stop", "pud-stuck", "mine", "--force"], None);
    assert_eq!(code, 1);
    assert!(out.contains("here:pud-stuck: killed: still running after /exit"), "{out}");
    assert!(out.contains("here:mine: refused"), "{out}");
    let left = tmux(&["list-sessions", "-F", "#{session_name}"]).unwrap();
    let _ = tmux(&["kill-server"]);
    assert_eq!(String::from_utf8_lossy(&left.stdout), "mine\n");
}

#[test]
fn stop_refuses_bad_arguments_with_the_fix() {
    let dir = Scratch::new("stop-args");
    fake_sessions(&dir);
    for args in [&["stop"][..], &["stop", "--all"][..], &["stop", "tidy", "--if", "idle"][..]] {
        let (code, _, err) = pud_send(&dir, args, None);
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains("stop takes session names and --force; try pud stop <session>"), "{err}");
    }
    let (code, _, err) = pud_send(&dir, &["stop", "nope"], None);
    assert_eq!(code, 1);
    assert!(err.contains("no session matches nope"), "{err}");
}

#[test]
fn start_says_when_the_machine_is_busy_and_refuses_it_at_critical() {
    let dir = Scratch::new("start-busy");
    let repo = start_scene(&dir);
    let bin = dir.join("bin");
    stub(&bin, "claude", RECORD);
    stub(&bin, "tmux", "exit 1\n");
    // Two cores, and a load of 1.5 on each.
    stub(&bin, "nproc", "echo 2\n");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let start = |load: &str| {
        let out = built()
            .arg("--config")
            .arg(&cfg)
            .args(["start", repo.to_str().unwrap()])
            .env("PATH", &path)
            .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("TMUX_TMPDIR", &dir)
            .env("PUD_LOAD", load)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (_, err) = start("3");
    assert!(err.contains("pud: warning: here is busy, and gets one more: "), "{err}");
    let (code, err) = start("100");
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no machine has room") && err.contains("here: critical: "), "{err}");
}

fn stub(bin: &std::path::Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin).unwrap();
    let p = bin.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// No test may limit or fill the slice that real sessions run in.
fn no_slice(dir: &std::path::Path) {
    stub(&dir.join("bin"), "systemd-run", "echo 'no bus here' >&2; exit 1\n");
}

/// A git repo named `proj`, and a stub 5w that prints a brief with quotes in it.
fn start_scene(dir: &std::path::Path) -> std::path::PathBuf {
    let repo = dir.join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(Command::new("git").args(["init", "-q"]).arg(&repo).status().unwrap().success());
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    no_slice(dir);
    stub(&dir.join("bin"), "5w", "[ \"$1\" = delegate ] || exit 3\nprintf 'Do #%s.\\nQuote: '\\''$HOME'\\'' \"x\" `y`\\n' \"$2\"\n");
    repo
}

/// `pud start` with the stubs first on PATH, a scratch tmux socket, and a Claude session's
/// variables set, which the started claude must not see.
fn pud_start(dir: &std::path::Path, args: &[&str]) -> Ran {
    let cfg = dir.join("machines.toml");
    if !cfg.exists() {
        std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    }
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .args(args)
        .env("PATH", path)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("OUT", dir.join("claude.out"))
        .env("LOG", dir.join("tmux.log"))
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_ENTRYPOINT", "cli")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env("TMUX_TMPDIR", dir)
        // Inside tmux, $TMUX outranks TMUX_TMPDIR and would reach the owner's own server.
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A stub claude's first lines: its directory, its arguments, and any CLAUDECODE/CLAUDE_CODE_* it got.
const RECORD: &str = "{ pwd; for a; do echo \"arg=$a\"; done; env | grep -E '^CLAUDE(CODE|_CODE_)'; } > \"$OUT\"\n";

#[test]
fn start_refuses_bad_arguments_with_the_fix() {
    let dir = Scratch::new("start-refuse");
    let repo = start_scene(&dir);
    with_claude(&dir);
    let repo = repo.to_str().unwrap();
    let nope = dir.join("nope");
    let plain = dir.join("claude");
    let cases: [(&[&str], &str); 9] = [
        (&["start"], "start needs a repo"),
        (&["start", repo, "--task", "abc"], "--task takes a 5W id"),
        (&["start", repo, "--task", "3", "--label", "x"], "drop --label"),
        (&["start", repo, "--task", "3", "do it"], "give --task or a task text, not both"),
        (&["start", repo, "--agent", "../x"], "--agent takes an agent name"),
        (&["start", repo, "a", "b"], "unexpected b"),
        (&["start", repo, "--on", "nowhere"], "no machine nowhere"),
        (&["start", nope.to_str().unwrap()], "no repo at"),
        (&["start", plain.to_str().unwrap()], "is not a git repo"),
    ];
    for (args, want) in cases {
        let (code, _, err) = pud_start(&dir, args);
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
    // A machine that cannot take it is named, with why.
    let (code, _, err) = pud_start(&dir, &["start", repo, "--needs", "gpu"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("no machine has room") && err.contains("here: lacks gpu"), "{err}");
    let (code, _, err) = pud_start(&dir, &["start", repo, "--on", "here", "--needs", "gpu"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("here cannot take it; try --on auto"), "{err}");
}

/// What `RECORD` shows of the one variable of Claude's that pud sets in a session.
const NO_SUGGESTIONS: &str = "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false\n";

/// The local path, end to end, with a stub tmux that runs the pane's command at once. Needs no tmux.
#[test]
fn start_runs_claude_with_the_brief_and_a_clean_env() {
    let dir = Scratch::new("start-stub");
    let repo = start_scene(&dir);
    let bin = dir.join("bin");
    stub(&bin, "claude", RECORD);
    stub(&bin, "tmux", "echo \"$*\" >> \"$LOG\"\ncase $1 in\n new-session) d=$6; shift 6; (cd \"$d\" && \"$@\"); exit 0;;\n set-option) ;;\n *) exit 1;;\nesac\n");
    let (code, out, err) = pud_start(&dir, &["start", repo.to_str().unwrap(), "--task", "#7"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "started pud-proj-1 on here (task 7)\n");
    assert!(err.contains("pud: warning: the session starts without a CPU or memory limit") && err.contains("no bus here"), "{err}");
    let got = std::fs::read_to_string(dir.join("claude.out")).unwrap();
    let top = std::fs::canonicalize(&repo).unwrap();
    assert_eq!(got, format!("{}\narg=Do #7.\nQuote: '$HOME' \"x\" `y`\n{NO_SUGGESTIONS}", top.display()));
    let log = std::fs::read_to_string(dir.join("tmux.log")).unwrap();
    assert!(log.contains("set-option -t =pud-proj-1: @pud_task 7"), "{log}");
    // With a preamble, before a brief and before a text.
    let pre = dir.join("pre.md");
    std::fs::write(&pre, "[With {via}] it's `so`\n").unwrap();
    std::fs::write(dir.join("from.md"), "From {from}.").unwrap();
    std::fs::write(dir.join("list.md"), "- one\n").unwrap();
    let (list, who) = (dir.join("list.md"), dir.join("from.md"));
    let (repo, pre) = (repo.to_str().unwrap(), pre.to_str().unwrap());
    let from = "arg=[With pud start] it's `so`\n\n";
    let run = |args: &[&str]| {
        let (code, _, err) = pud_start(&dir, &[&["start", repo], args].concat());
        (code, err, std::fs::read_to_string(dir.join("claude.out")).unwrap())
    };
    let (code, err, got) = run(&["--task", "7", "--preamble", pre]);
    assert!(code == 0 && got.ends_with(&format!("{from}Do #7.\nQuote: '$HOME' \"x\" `y`\n{NO_SUGGESTIONS}")), "{err}{got}");
    let (code, err, got) = run(&["--preamble", pre, "look around"]);
    assert!(code == 0 && got.ends_with(&format!("{from}look around\n{NO_SUGGESTIONS}")), "{err}{got}");
    for (args, want) in [(&["--preamble", pre][..], "give --task or a task text"), (&["--preamble", pre, "/model opus"], "send it alone"), (&["--preamble", "nope", "x"], "preambles/nope.md"), (&["--preamble", list.to_str().unwrap(), "x"], "starts with -"), (&["--preamble", who.to_str().unwrap(), "x"], "there is none here")] {
        let (code, err, _) = run(args);
        assert!(code == 2 && err.contains(want), "{args:?}: {err}");
    }
}

/// The real thing: two starts in a scratch tmux server, numbered and labelled, and pud ls shows the labels.
#[test]
fn start_in_tmux_numbers_and_labels_sessions() {
    let dir = Scratch::new("start-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| {
        Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("TMUX_PANE").output()
    };
    match tmux(&["new-session", "-d", "-s", "probe", "sleep 30"]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    // pud start starts the server itself, so the panes get its environment (and its scrub).
    let _ = tmux(&["kill-server"]);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let repo = start_scene(&dir);
    // Records, writes a session file as Claude would, and stays alive.
    stub(
        &dir.join("bin"),
        "claude",
        &format!(
            "{RECORD}t=$(tmux display-message -p '#{{session_name}}:#{{window_id}}.#{{pane_id}}')\n\
             printf '{{\"pid\":%s,\"sessionId\":\"s%s\",\"cwd\":\"%s\",\"name\":\"stub\",\"status\":\"idle\",\"statusUpdatedAt\":1,\"tmux\":\"%s\"}}' $$ $$ \"$PWD\" \"$t\" > \"$CLAUDE_CONFIG_DIR/sessions/$$.json\"\n\
             exec sleep 30\n"
        ),
    );
    let first = pud_start(&dir, &["start", repo.to_str().unwrap(), "--task", "7"]);
    let second = pud_start(&dir, &["start", repo.to_str().unwrap(), "--label", "look around"]);
    let mut files = 0;
    for _ in 0..50 {
        files = std::fs::read_dir(dir.join("claude/sessions")).unwrap().count();
        if files == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let ls = built()
        .arg("--config")
        .arg(dir.join("machines.toml"))
        .args(["ls", "--json"])
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &dir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    let opt = tmux(&["show-options", "-v", "-t", "pud-proj-1", "@pud_task"]).unwrap();
    let _ = tmux(&["kill-server"]);
    assert_eq!(first.0, 0, "{}", first.2);
    assert_eq!(first.1, "started pud-proj-1 on here (task 7)\n");
    assert_eq!(second.1, "started pud-proj-2 on here\n", "{}", second.2);
    assert_eq!(
        String::from_utf8_lossy(&opt.stdout),
        "7\n",
        "start stderr: {} | show-options stderr: {}",
        first.2,
        String::from_utf8_lossy(&opt.stderr)
    );
    assert_eq!(files, 2);
    let ls = String::from_utf8_lossy(&ls.stdout);
    assert!(ls.contains("\"task\":\"7\"") && ls.contains("\"task\":\"look around\""), "{ls}");
    let got = std::fs::read_to_string(dir.join("claude.out")).unwrap();
    assert!(got.contains(NO_SUGGESTIONS) && got.matches("CLAUDE").count() == 1, "{got}");
}

#[test]
fn attach_refuses_without_a_session_or_a_match() {
    let dir = Scratch::new("attach");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    let (code, _, err) = pud(&cfg, &["attach"]);
    assert_eq!((code, err.as_str()), (2, "pud: attach needs a session; names are in pud ls\n"));
    let (code, _, err) = pud(&cfg, &["attach", "--ro", "nope"]);
    assert_eq!((code, err.as_str()), (1, "pud: no session matches nope; names are in pud ls\n"));
}

/// `pud watch` over the fake sessions, with a stub curl first on PATH that records its arguments
/// and stdin; `fail` makes it exit 7 as curl does when it cannot connect.
fn pud_watch(dir: &std::path::Path, extra_cfg: &str, args: &[&str], fail: bool) -> Ran {
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, format!("[[machine]]\nname = \"here\"\nbudget = 50\n{extra_cfg}")).unwrap();
    let exit = if fail { "echo 'curl: (7) Failed to connect' >&2; exit 7" } else { "exit 0" };
    stub(&dir.join("bin"), "curl", &format!("echo \"$*\" >> \"$OUT.args\"\ncat >> \"$OUT.stdin\"\n{exit}\n"));
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .arg("watch")
        .args(args)
        .env("PUD_LOAD", std::fs::read_to_string(dir.join("load")).unwrap_or("0.01".into()))
        .env("PATH", path)
        .env("HOME", dir)
        .env("OUT", dir.join("curl"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", dir)
        .env_remove("PUD_NTFY_TOKEN")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn token_file(dir: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(".config/ntfy/pud-token");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "tk_secret\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn watch_refuses_without_a_server_or_a_safe_token() {
    let dir = Scratch::new("watch-refuse");
    fake_sessions(&dir);
    let (code, _, err) = pud_watch(&dir, "", &["--once"], false);
    assert_eq!(code, 2);
    assert!(err.contains("--ntfy <url>"), "{err}");
    let (code, _, err) = pud_watch(&dir, "", &["--ntfy", "https://n.example/agents", "--once"], false);
    assert_eq!(code, 2);
    assert!(err.contains("no ntfy token") && err.contains("PUD_NTFY_TOKEN"), "{err}");
    token_file(&dir, 0o644);
    let (code, _, err) = pud_watch(&dir, "", &["--ntfy", "https://n.example/agents", "--once"], false);
    assert_eq!(code, 2);
    assert!(err.contains("chmod 600"), "{err}");
    assert!(!dir.join("curl.args").exists());
}

#[test]
fn watch_pushes_a_wait_once_with_the_token_on_stdin_only() {
    let dir = Scratch::new("watch-push");
    fake_sessions(&dir);
    token_file(&dir, 0o600);
    let table = "[ntfy]\nurl = \"https://n.example\"\ntopic = \"agents\"\nwg_ip = \"192.0.2.1\"\n";
    // The push fails: nothing is recorded as sent, so the next round tries again.
    let (code, _, err) = pud_watch(&dir, table, &["--once"], true);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("push failed") && err.contains("Failed to connect"), "{err}");
    std::fs::remove_file(dir.join("curl.args")).unwrap();
    std::fs::remove_file(dir.join("curl.stdin")).unwrap();
    let (code, out, err) = pud_watch(&dir, table, &["--once"], false);
    assert_eq!(code, 0, "{err}");
    // Only b waits; a and d are idle on first sight, c is busy.
    assert_eq!(out.trim(), "pushed waiting: here: ask me (waiting for you in beta, tmux pud-beta-1)", "{out}");
    let args = std::fs::read_to_string(dir.join("curl.args")).unwrap();
    assert_eq!(args.trim(), "-q -sS -f -m 10 -o /dev/null -K -", "{args}");
    let stdin = std::fs::read_to_string(dir.join("curl.stdin")).unwrap();
    assert!(stdin.contains("header = \"Authorization: Bearer tk_secret\""), "{stdin}");
    assert!(stdin.contains("url = \"https://n.example/\""), "{stdin}");
    assert!(stdin.contains("resolve = \"n.example:443:192.0.2.1\""), "{stdin}");
    assert!(stdin.contains(r#"\"topic\":\"agents\""#), "{stdin}");
    // A restart does not push the same wait again.
    let (code, out, _) = pud_watch(&dir, table, &["--once"], false);
    assert_eq!((code, out.as_str()), (0, ""));
}

#[test]
fn watch_stdout_prints_a_line_per_event_and_posts_nothing() {
    let dir = Scratch::new("watch-stdout");
    fake_sessions(&dir);
    // No [ntfy] table, no --ntfy and no token: it only prints.
    let (code, out, err) = pud_watch(&dir, "", &["--stdout", "--once"], false);
    assert_eq!(code, 0, "{err}");
    let mut lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.pop(), Some("waiting\there\tb\twaiting\t/w/beta\task me"), "{out}");
    lines.sort();
    assert_eq!(
        lines,
        [
            "started\there\ta\tidle\t/w/alpha\ttidy",
            "started\there\tb\twaiting\t/w/beta\task me",
            "started\there\tc\tbusy\t/w/alpha\tbuild",
            "started\there\td\tidle\t/w/gamma\t-",
        ],
        "{out}"
    );
    // Its record is its own, so a watch that posts still has every event to push.
    assert!(dir.join("state/pud/watch-stdout").exists() && !dir.join("state/pud/watch").exists());
    // A restart repeats nothing.
    let (code, out, _) = pud_watch(&dir, "", &["--stdout", "--once"], false);
    assert_eq!((code, out.as_str()), (0, ""));
    // c finishes its turn, d ends, and e starts.
    let sessions = dir.join("claude/sessions");
    let me = std::process::id();
    let file = |id: &str, status: &str, at: u64| format!("{{\"pid\":{me},\"sessionId\":\"{id}\",\"cwd\":\"/w/alpha\",\"name\":\"build\",\"status\":\"{status}\",\"statusUpdatedAt\":{at}}}\n");
    std::fs::write(sessions.join("c.json"), file("c", "idle", 9_000)).unwrap();
    std::fs::write(sessions.join("e.json"), file("e", "busy", 9_000)).unwrap();
    std::fs::remove_file(sessions.join("d.json")).unwrap();
    let (code, out, err) = pud_watch(&dir, "", &["--stdout", "--once"], false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "started\there\te\tbusy\t/w/alpha\tbuild\ndone\there\tc\tidle\t/w/alpha\tbuild\nended\there\td\tgone\t/w/gamma\t-\n");
    assert!(!dir.join("curl.args").exists());
    // A full disk under stdout is an error, not a reader that left.
    std::fs::remove_file(sessions.join("e.json")).unwrap();
    let full = std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let cfg = dir.join("machines.toml");
    let out = built()
        .arg("--config")
        .arg(&cfg)
        .args(["watch", "--stdout", "--once"])
        .env("PUD_LOAD", "0.01")
        .env("HOME", &dir)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &dir)
        .env_remove("TMUX")
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot write to stdout"));
    // Not recorded, so it is printed by the next run.
    let (_, out, _) = pud_watch(&dir, "", &["--stdout", "--once"], false);
    assert_eq!(out, "ended\there\te\tgone\t/w/alpha\tbuild\n");
}

/// A session's own `pud report` comes back through its settings' temp directory: in ls, and once in watch.
#[test]
fn a_report_shows_in_ls_and_once_in_the_watch() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("report");
    fake_sessions(&dir);
    let tmp = dir.join("tmp dir");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(dir.join("claude/settings.json"), format!("{{\n  \"env\": {{\n    \"CLAUDE_CODE_TMPDIR\": \"{}\"\n  }}\n}}\n", tmp.display())).unwrap();
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let run = |id: Option<&str>, args: &[&str]| {
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).args(args);
        c.env("CLAUDE_CODE_TMPDIR", &tmp).env("HOME", &dir).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state"));
        c.env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR").env("PUD_LOAD", "0.01").env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("TMUX_PANE").env_remove("CLAUDE_CODE_SESSION_ID");
        c.envs(id.map(|id| ("CLAUDE_CODE_SESSION_ID", id)));
        let out = c.output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    assert!(run(None, &["report", "done", "x"]).2.contains("inside a Claude session"));
    assert!(run(Some("c"), &["report", "resting", "x"]).2.contains("working, done, blocked, needs-owner"));
    assert!(run(Some("c"), &["report", "blocked"]).2.contains("pud report blocked <text>"));
    run(None, &["watch", "--stdout", "--once"]);
    assert_eq!(run(Some("c"), &["report", "blocked", "desktop", "needs", "--a", "login"]).1, "reported: blocked\n");
    let (_, out, _) = run(None, &["ls"]);
    let row = out.lines().find(|l| l.contains("build")).unwrap();
    assert!(row.contains("  [blocked ") && row.ends_with("s: desktop needs --a login]"), "{out}");
    assert_eq!(out.matches('[').count(), 1, "{out}");
    let (_, out, _) = run(None, &["ls", "--json"]);
    assert!(out.contains("\"report\":{\"state\":\"blocked\",\"at\":") && out.contains("\"text\":\"desktop needs --a login\"}"), "{out}");
    let (_, out, _) = run(None, &["watch", "--stdout", "--once"]);
    assert_eq!(out, "report\there\tc\tblocked\t/w/alpha\tbuild\tdesktop needs --a login\n");
    assert_eq!(run(None, &["watch", "--stdout", "--once"]).1, "");
    // What another agent could leave there: a link to a file it may not read, and a line of no such shape.
    let reports = std::fs::read_dir(&tmp).unwrap().next().unwrap().unwrap().path().join("pud-reports");
    assert_eq!(std::fs::metadata(&reports).unwrap().permissions().mode() & 0o777, 0o700);
    std::fs::write(dir.join("secret"), "done\t5\thunter2\n").unwrap();
    std::os::unix::fs::symlink(dir.join("secret"), reports.join("a")).unwrap();
    std::fs::write(reports.join("b"), "hunter2\n").unwrap();
    assert!(!run(None, &["ls"]).1.contains("hunter2"));
}

/// pud with a scratch home, temp directory and tmux: as session `id`, or from outside.
fn pud_card(dir: &std::path::Path, id: Option<&str>, args: &[&str]) -> Command {
    let tmp = dir.join("tmp dir");
    std::fs::create_dir_all(&tmp).unwrap();
    // Once: another pud of the same test may be reading it.
    if !dir.join("ps").exists() {
        std::fs::write(dir.join("claude/settings.json"), format!("{{\"env\": {{\"CLAUDE_CODE_TMPDIR\": \"{}\"}}}}\n", tmp.display())).unwrap();
        std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
        std::fs::write(dir.join("ps"), "").unwrap();
    }
    let mut c = built();
    c.arg("--config").arg(dir.join("machines.toml")).args(args);
    c.env("CLAUDE_CODE_TMPDIR", &tmp).env("HOME", dir).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state"));
    c.env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR").env("TMUX_TMPDIR", dir).env_remove("TMUX").env_remove("TMUX_PANE").env_remove("CLAUDE_CODE_SESSION_ID");
    c.env("PUD_SEND_HOLD_MS", "100").env("PUD_SEND_READ_MS", "300");
    c.envs(id.map(|id| ("CLAUDE_CODE_SESSION_ID", id)));
    c
}

fn ran(mut c: Command) -> Ran {
    let out = c.output().unwrap();
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

const ASK: &str = r#"{"type":"choices","title":"Which one?","answers":["The first","/exit"]}"#;

/// The id in `card 1f2e3d4c is up…`.
fn card_id(out: &str) -> String {
    out.split_whitespace().nth(1).unwrap().to_string()
}

#[test]
fn a_card_shows_in_ls_and_each_refusal_has_its_own_code() {
    let dir = Scratch::new("card");
    fake_sessions(&dir);
    let run = |id: Option<&str>, args: &[&str]| ran(pud_card(&dir, id, args));
    let ls = || run(None, &["ls", "--json"]).1;
    assert!(run(None, &["card", ASK]).2.contains("inside a Claude session"));
    for (args, want) in [(&["card"][..], "takes the card as JSON"), (&["card", "{"], "bad JSON"), (&["card", r#"{"type":"diff","title":"x"}"#], "no card type"), (&["ls", "--clear"], "is for pud card"), (&["answer", "d", "x"], "answer takes a session"), (&["answer", "d", "x", "1", "--force"], "no --force"), (&["answer", "d", "x", "1", "--if", "idle"], "no --if idle")] {
        let (code, _, err) = run(Some("d"), args);
        assert!(code == 2 && err.contains(want), "{args:?}: {err}");
    }
    assert_eq!(ls().matches("\"card\":null,").count(), 4);
    let (code, out, err) = run(Some("d"), &["card", ASK]);
    assert!(code == 0 && out.contains("no approval"), "{out}{err}");
    let first = card_id(&out);
    assert!(ls().contains(&format!("\"card\":{{\"v\":1,\"id\":\"{first}\",\"at\":")), "{}", ls());
    assert!(ls().contains("\"answers\":[{\"id\":\"1\",\"label\":\"The first\"},{\"id\":\"2\",\"label\":\"/exit\"}],\"answered\":null,\"dialog\":false}"));
    let (_, out, _) = run(None, &["ls"]);
    assert!(out.lines().any(|l| l.contains("[card ") && l.ends_with(": Which one?]")), "{out}");
    let refused = |session: &str, card: &str, answer: &str, code: i32, word: &str| {
        let got = run(None, &["answer", session, card, answer]);
        assert!(got.0 == code && got.1.is_empty() && got.2.starts_with(&format!("pud: {word}")), "{word}: {got:?}");
    };
    refused("nope", &first, "1", 1, "no session matches");
    refused("d", "0", "1", 4, "replaced: ");
    refused("tidy", &first, "1", 4, "replaced: ");
    refused("d", &first, "3", 6, "no-such-answer: it has 1 to 2");
    // The pane is not there: nothing was sent, so the card stays open.
    let got = run(None, &["answer", "d", &first, "1"]);
    assert!([1, 7].contains(&got.0) && got.1.is_empty(), "{got:?}");
    assert!(ls().contains("\"answered\":null"));
    // One that waits on Claude Code's own question, one without tmux, a text.
    let waits = card_id(&run(Some("b"), &["card", ASK]).1);
    refused("b", &waits, "1", 7, "unavailable: it waits on a prompt of its own");
    let bare = card_id(&run(Some("c"), &["card", ASK]).1);
    refused("c", &bare, "1", 7, "unavailable: not in tmux");
    let text = card_id(&run(Some("c"), &["card", r#"{"type":"text","title":"t","text":"x"}"#]).1);
    refused("c", &text, "1", 6, "no-such-answer: it is a text");
    refused("c", &bare, "1", 4, "replaced: ");
    assert_eq!(run(Some("c"), &["card", "--clear"]).1, "card taken down\n");
    refused("c", &text, "1", 4, "replaced: ");
    // Through stdin, in place of the first.
    let mut c = pud_card(&dir, Some("d"), &["card", "-"]);
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), ASK.as_bytes()).unwrap();
    let second = card_id(&String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap());
    refused("d", &first, "1", 4, "replaced: ");
    // Somebody else is sending an answer right now, or was cut off: the text may have gone in.
    let cards = std::fs::read_dir(dir.join("tmp dir")).unwrap().next().unwrap().unwrap().path().join("pud-cards");
    let claim = cards.join(format!("d.{second}"));
    std::fs::write(&claim, "1\t5\tsending\n").unwrap();
    refused("d", &second, "1", 5, "answered: ");
    assert!(ls().contains("\"answered\":{\"answer\":\"1\",\"at\":5,\"sent\":false}"));
    std::fs::write(&claim, "2\t5\tsent\n").unwrap();
    refused("d", &second, "1", 5, "answered: ");
    assert!(ls().contains("\"answered\":{\"answer\":\"2\",\"at\":5,\"sent\":true}"));
    // Only the one of b is still open.
    assert_eq!(run(None, &["ls"]).1.matches("Which one?]").count(), 1);
}

/// Claude Code's question dialog as a card, with the session files standing in for Claude Code.
#[test]
fn a_question_dialog_is_a_card_until_the_first_answer() {
    let dir = Scratch::new("card-dialog");
    fake_sessions(&dir);
    let me = std::process::id();
    // Session "q" is not in tmux: nothing is typed.
    let set = |status: &str, at: u32| std::fs::write(dir.join("claude/sessions/q.json"), format!("{{\"pid\":{me},\"sessionId\":\"q\",\"name\":\"asks\",\"status\":\"{status}\",\"statusUpdatedAt\":{at}}}")).unwrap();
    let call = |tool: &str| {
        format!(
            "{{\"session_id\":\"q\",\"transcript_path\":\"{}\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"{tool}\",\"tool_input\":{{\"questions\":[{{\"question\":\"Red or blue?\",\"header\":\"C\",\
             \"options\":[{{\"label\":\"Red\",\"description\":\"warm\"}},{{\"label\":\"Blue\",\"description\":\"\"}}],\"multiSelect\":false}}]}}}}",
            dir.join("claude/projects/p/q.jsonl").display()
        )
    };
    let hook = |tool: &str| {
        let mut c = pud_card(&dir, None, &["card", "--hook"]);
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), call(tool).as_bytes()).unwrap();
        child
    };
    let end = |c: std::process::Child| {
        let o = c.wait_with_output().unwrap();
        (o.status.code(), String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap())
    };
    let quiet = (Some(0), String::new(), String::new());
    let ls = || ran(pud_card(&dir, None, &["ls", "--json"])).1;
    let up = || {
        for _ in 0..50 {
            let out = ls();
            if let Some((_, rest)) = out.split_once("\"card\":{\"v\":1,\"id\":\"").filter(|_| out.contains("\"answered\":null,\"dialog\":true}")) {
                return rest.split('"').next().unwrap().to_string();
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("no card: {}", ls());
    };
    let answer = |id: &str, n: &str| ran(pud_card(&dir, None, &["answer", "q", id, n]));

    // Answered on the card. Two at once: one is taken.
    set("waiting", 5);
    let h = hook("AskUserQuestion");
    let id = up();
    assert_eq!(answer(&id, "3").0, 6);
    let both: Vec<_> = ["2", "2"].map(|n| pud_card(&dir, None, &["answer", "q", &id, n]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()).into_iter().map(|c| c.wait_with_output().unwrap()).collect();
    let mut codes: Vec<_> = both.iter().map(|o| o.status.code().unwrap()).collect();
    codes.sort();
    assert_eq!(codes, [0, 5], "{both:?}");
    assert!(both.iter().any(|o| String::from_utf8_lossy(&o.stdout).contains("its question dialog took it")), "{both:?}");
    let (code, out, _) = end(h);
    assert!(code == Some(0) && out.contains("\"behavior\":\"allow\"") && out.contains("\"answers\":{\"Red or blue?\":\"Blue (chosen on a pud card, not at the keyboard;"), "{out}");
    assert!(ls().contains("\"answered\":{\"answer\":\"2\""), "{}", ls());

    // Answered at the keyboard, and with the next question on screen at once.
    for (status, at) in [("busy", 6), ("waiting", 8)] {
        set("waiting", 5);
        let h = hook("AskUserQuestion");
        let id = up();
        set(status, at);
        assert_eq!(end(h), quiet);
        assert!(!ls().contains("\"dialog\":true"));
        assert_eq!(answer(&id, "1").0, 4);
    }
    // Another prompt behind it, for which Claude Code changes only what it waits for.
    let kind = |k: &str| std::fs::write(dir.join("claude/sessions/q.json"), format!("{{\"pid\":{me},\"sessionId\":\"q\",\"status\":\"waiting\",\"statusUpdatedAt\":5,\"waitingFor\":\"{k}\"}}")).unwrap();
    kind("input needed");
    let h = hook("AskUserQuestion");
    let id = up();
    // Its file half written for a moment, and a claim for an answer that is not there: neither ends the question.
    let cards = std::fs::read_dir(dir.join("tmp dir")).unwrap().next().unwrap().unwrap().path().join("pud-cards");
    std::fs::write(dir.join("claude/sessions/q.json"), "{\"pid\":").unwrap();
    std::fs::write(cards.join(format!("q.{id}")), "9\t5\tsending\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(400));
    kind("input needed");
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert!(ls().contains(&id));
    kind("permission prompt");
    assert_eq!(end(h), quiet);
    assert!(!ls().contains("\"dialog\":true"));
    // Two questions at once: the last has the card, and it is the one that is answered.
    kind("input needed");
    let h = hook("AskUserQuestion");
    let first = up();
    let h2 = hook("AskUserQuestion");
    assert_eq!(end(h), quiet);
    let second = up();
    assert_eq!((answer(&first, "1").0, answer(&second, "1").0), (4, 0));
    assert!(end(h2).1.contains("Red (chosen"));
    // One that shows no dialog, as in claude -p, gets no card.
    set("busy", 9);
    assert_eq!(end(hook("AskUserQuestion")), quiet);
    // Dismissed, or over its time: TERM.
    set("waiting", 5);
    let h = hook("AskUserQuestion");
    up();
    assert!(Command::new("kill").arg(h.id().to_string()).status().unwrap().success());
    assert_eq!(end(h), quiet);
    assert!(!ls().contains("\"dialog\":true"));
    // The session is gone.
    let h = hook("AskUserQuestion");
    up();
    std::fs::remove_file(dir.join("claude/sessions/q.json")).unwrap();
    assert_eq!(end(h), quiet);
    assert!(!dir.join("tmp dir").read_dir().unwrap().any(|d| d.unwrap().path().join("pud-cards/q").exists()));
    // The hook was killed: the card stays, but an answer to it says that nothing took it.
    set("waiting", 5);
    let mut h = hook("AskUserQuestion");
    let id = up();
    h.kill().unwrap();
    h.wait().unwrap();
    let got = answer(&id, "1");
    assert!(got.0 == 1 && got.2.contains("did not take the answer up"), "{got:?}");
    // A permission prompt gets no card, and a session that waits on one is still refused.
    ran(pud_card(&dir, Some("q"), &["card", "--clear"]));
    assert_eq!(end(hook("Bash")), quiet);
    assert!(!ls().contains("\"dialog\":true"));
    let own = card_id(&ran(pud_card(&dir, Some("b"), &["card", ASK])).1);
    let got = ran(pud_card(&dir, None, &["answer", "b", &own, "1"]));
    assert!(got.0 == 7 && got.2.contains("unavailable"), "{got:?}");
}

/// What another agent could leave there.
#[test]
fn a_hostile_card_is_not_shown_and_holds_nothing_up() {
    let dir = Scratch::new("card-hostile");
    fake_sessions(&dir);
    let run = |id: Option<&str>, args: &[&str]| ran(pud_card(&dir, id, args));
    let id = card_id(&run(Some("d"), &["card", ASK]).1);
    let cards = std::fs::read_dir(dir.join("tmp dir")).unwrap().next().unwrap().unwrap().path().join("pud-cards");
    let good = std::fs::read_to_string(cards.join("d")).unwrap();
    let card = |title: &str, more: usize| format!("{{\"v\":1,\"id\":\"a1\",\"at\":5,\"type\":\"text\",\"title\":\"{title}\",\"text\":\"{}\"}}\n", "x".repeat(more));
    std::fs::write(dir.join("secret"), card("hunter2", 5)).unwrap();
    std::os::unix::fs::symlink(dir.join("secret"), cards.join("a")).unwrap();
    std::fs::write(cards.join("b"), card("hunter2", 5000)).unwrap();
    std::fs::write(cards.join("c"), card("calm\\u001b[2J\\u202etitle", 5)).unwrap();
    let start = std::time::Instant::now();
    let (_, out, _) = run(None, &["ls", "--json"]);
    assert!(!out.contains("hunter2") && out.contains("\"title\":\"calm [2J title\""), "{out}");
    let (_, out, _) = run(None, &["ls"]);
    assert!(!out.contains('\u{1b}') && !out.contains('\u{202e}'), "{out}");
    // Pipes, for the card and for what says that it is answered.
    let fifo = |p: PathBuf| {
        let _ = std::fs::remove_file(&p);
        assert!(Command::new("mkfifo").arg(p).status().unwrap().success());
    };
    fifo(cards.join("a"));
    fifo(cards.join(format!("d.{id}")));
    assert!(run(None, &["ls", "--json"]).1.contains(&format!("\"id\":\"{id}\"")));
    assert_eq!(run(None, &["answer", "d", &id, "1"]).0, 5);
    assert!(start.elapsed() < std::time::Duration::from_secs(30));
    // The directory itself a link.
    std::fs::rename(&cards, dir.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.join("elsewhere"), &cards).unwrap();
    assert!(!run(None, &["ls", "--json"]).1.contains(&id));
    assert_eq!(run(Some("d"), &["card", ASK]).0, 2);
    assert_eq!(std::fs::read_to_string(dir.join("elsewhere/d")).unwrap(), good);
}

#[test]
fn an_answer_reaches_the_pane_once() {
    let dir = Scratch::new("card-tmux");
    let _server = KillServer(dir.clone());
    let tmux = |args: &[&str]| Command::new("tmux").args(args).env("TMUX_TMPDIR", &dir).env_remove("TMUX").output();
    match tmux(&["new-session", "-d", "-s", "pudt", "-x", "120", "-y", "20", "cat"]) {
        Ok(o) if o.status.success() => {}
        _ => {
            eprintln!("skipped: no working tmux");
            return;
        }
    }
    let at = tmux(&["list-panes", "-t", "pudt", "-F", "#{pane_id} #{pane_pid}"]).unwrap();
    let at = String::from_utf8_lossy(&at.stdout).trim().to_string();
    let (pane, pid) = at.split_once(' ').unwrap();
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    std::fs::write(
        dir.join("claude/sessions/a.json"),
        format!("{{\"pid\":{pid},\"sessionId\":\"abc123\",\"name\":\"cat\",\"tmux\":\"pudt:@0.{pane}\",\"status\":\"idle\",\"statusUpdatedAt\":5}}"),
    )
    .unwrap();
    let id = card_id(&ran(pud_card(&dir, Some("abc123"), &["card", ASK])).1);
    // Two at once, as from two phones: one is sent.
    let both: Vec<_> = ["1", "2"].map(|n| pud_card(&dir, None, &["answer", "abc123", &id, n]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()).into_iter().map(|c| c.wait_with_output().unwrap()).collect();
    let mut codes: Vec<_> = both.iter().map(|o| o.status.code().unwrap()).collect();
    codes.sort();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let shown = String::from_utf8_lossy(&tmux(&["capture-pane", "-p", "-t", pane]).unwrap().stdout).into_owned();
    let json = ran(pud_card(&dir, None, &["ls", "--json"])).1;
    let again = ran(pud_card(&dir, None, &["answer", "abc123", &id, "1"]));
    let row = ran(pud_card(&dir, None, &["ls"])).1;
    let _ = tmux(&["kill-server"]);
    assert_eq!(codes, [0, 5], "{both:?}");
    let won = if both[0].status.success() { ("1", "The first") } else { ("2", "/exit") };
    // cat shows it twice: as typed, and as put out.
    let text = format!("[pud card {id}: Which one?] Answer: {}", won.1);
    assert_eq!((shown.matches("[pud card").count(), shown.matches(&text).count()), (2, 2), "{shown}");
    assert!(json.contains(&format!("\"answered\":{{\"answer\":\"{}\",\"at\":", won.0)), "{json}");
    assert_eq!(again.0, 5);
    assert!(!row.contains("[card "), "{row}");
}

/// Two overseers over the same log: each is owed every event until it acknowledges it, whoever else listens.
#[test]
fn events_come_again_until_acknowledged() {
    let dir = Scratch::new("events");
    fake_sessions(&dir);
    let sessions = dir.join("claude/sessions");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\nmin_free_gb = 0\n").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let command = |me: &str, args: &[&str]| {
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).arg("events").args(args);
        c.env("HOME", &dir).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state")).env("CLAUDE_CODE_SESSION_ID", me);
        c.env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR").env("PUD_LOAD", "0.01").env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("TMUX_PANE");
        c
    };
    let events = |me: &str, args: &[&str]| {
        let out = command(me, args).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let me = std::process::id();
    let set = |id: &str, status: &str, at: u64| {
        std::fs::write(sessions.join(format!("{id}.json")), format!("{{\"pid\":{me},\"sessionId\":\"{id}\",\"cwd\":\"/w/x\",\"name\":\"n\",\"status\":\"{status}\",\"statusUpdatedAt\":{at}}}\n")).unwrap();
    };
    assert_eq!(events("", &[]).0, 2);
    assert_eq!(events("", &["--consumer", "../x"]).0, 2);
    // The first ever: every live session, and b's wait.
    let (code, out, err) = events("", &["--consumer", "one"]);
    assert_eq!((code, out.lines().count()), (0, 5), "{out}{err}");
    assert!(out.lines().last().unwrap() == "5\t1970-01-01T00:00:02Z\twaiting\there\tb\twaiting\t/w/beta\task me", "{out}");
    assert!(err.contains("--consumer one --ack 5"), "{err}");
    assert_eq!(events("", &["--consumer", "one"]).1, out);
    assert_eq!(events("", &["--consumer", "one", "--ack", "5"]).1, "one: acknowledged up to 5\n");
    let (code, out, err) = events("", &["--consumer", "one"]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", "pud: no new events\n"));
    // Two joins, and c's turn ends while a listener that will never read still waits.
    assert_eq!(events("", &["--consumer", "two"]).1, "");
    let mut orphan = command("", &["--consumer", "one", "--wait", "20", "--interval", "1"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    drop(orphan.stdout.take());
    set("c", "idle", 9_000);
    assert_eq!(orphan.wait().unwrap().code(), Some(0));
    let done = "6\t1970-01-01T00:00:09Z\tdone\there\tc\tidle\t/w/x\tn\n";
    assert_eq!(events("", &["--consumer", "one"]).1, done);
    assert_eq!(events("", &["--consumer", "two"]).1, done);
    assert!(events("", &["--consumer", "two", "--ack", "7"]).2.contains("given nothing after 6"));
    let (code, _, err) = events("", &["--consumer", "onee", "--ack", "6", "--wait", "9"]);
    assert!(code == 1 && err.contains("no consumer onee yet"), "{err}");
    let log = dir.join("state/pud/events/log");
    let logged = |text: &str| {
        let ok = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::fs::read_to_string(&log).unwrap().contains(text)
        });
        assert!(ok, "{text} is not in the log");
    };
    // Its own turns do not wake it, and --ack --wait goes on to the next event.
    let waiter = command("c", &["--consumer", "one", "--ack", "6", "--wait", "20", "--interval", "1"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    set("c", "waiting", 10_000);
    // Not until it was looked at: both in one look would have other numbers.
    logged("waiting\there\tc\t");
    set("a", "waiting", 11_000);
    let out = String::from_utf8_lossy(&waiter.wait_with_output().unwrap().stdout).into_owned();
    assert_eq!(out, "8\t1970-01-01T00:00:11Z\twaiting\there\ta\twaiting\t/w/x\tn\n");
    assert_eq!(events("", &["--consumer", "two"]).1.lines().count(), 3);
    // A recorder logs with nobody there: a wait that is answered before anyone asks is not lost.
    // Killed also when an assertion below fails.
    struct Rec(std::process::Child);
    impl Drop for Rec {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let rec = Rec(command("", &["--record", "--interval", "1"]).spawn().unwrap());
    set("rec", "waiting", 9_100);
    logged("waiting\there\trec\t");
    assert!(events("", &["--record"]).2.contains("one is enough"));
    std::fs::remove_file(sessions.join("rec.json")).unwrap();
    logged("ended\there\trec\t");
    drop(rec);
    assert_eq!(events("", &["--record", "--consumer", "one"]).0, 2);
    let (_, out, _) = events("", &["--consumer", "one"]);
    assert!(out.contains("\twaiting\there\trec\t") && out.contains("\tended\there\trec\t"), "{out}");
}

/// The recorder with notices, what it kept in ls and the digest, and the check of the parts.
#[test]
fn the_recorder_says_a_stall_and_the_digest_has_it() {
    let dir = Scratch::new("stall");
    let sessions = dir.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\nmin_free_gb = 0\n").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    stub(&dir.join("bin"), "notify-send", &format!("printf '%s\\n' \"$@\" >> {}/notices\n", dir.display()));
    stub(&dir.join("bin"), "systemctl", "echo disabled; exit 1\n");
    stub(&dir.join("bin"), "curl", &format!("cat > {}/curl; exit 0\n", dir.display()));
    let command = |args: &[&str]| {
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).args(args);
        c.env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()));
        c.env("HOME", &dir).env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("XDG_STATE_HOME", dir.join("state")).env("CLAUDE_CODE_TMPDIR", dir.join("tmp")).env("CLAUDE_CODE_SESSION_ID", "s1");
        c.env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR").env("PUD_LOAD", "0.01").env("TMUX_TMPDIR", &dir).env_remove("TMUX").env_remove("TMUX_PANE");
        c
    };
    let run = |args: &[&str]| {
        let out = command(args).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (code, out, _) = run(&["digest"]);
    assert!(code == 0 && out.contains("nobody ever looked, so there is no log; docs/events-record.md"), "{out}");
    let (code, out, _) = run(&["events", "--check"]);
    assert_eq!(code, 1);
    for l in ["recorder: off, never looked; unit pud-events: disabled; docs/", "notices: off; run the recorder with --notify\n", "hook for builds: off in ", "ntfy: off, as by default; "] {
        assert!(out.contains(l), "{l}: {out}");
    }
    assert!(!dir.join("state/pud/events").exists(), "reading makes nothing");
    assert_eq!((run(&["digest", "--since", "yesterday"]).0, run(&["ls", "--since", "1h"]).0, run(&["events", "--notify"]).0, run(&["events", "--check", "--record"]).0), (2, 2, 2, 2));

    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    std::fs::write(dir.join("claude/settings.json"), format!("{{\"env\":\n{{\"CLAUDE_CODE_TMPDIR\": \"{}\"}},\n\"hooks\":{{\"PreToolUse\":[{{\"hooks\":[{{\"command\":\"pud hook || true\"}},{{\"command\":\"pud room --agent --hook\"}}]}}]}}}}\n", dir.join("tmp").display())).unwrap();
    assert_eq!(run(&["report", "working", "the <parser>"]).0, 0);
    let me = std::process::id();
    std::fs::write(sessions.join("s1.json"), format!("{{\"pid\":{me},\"sessionId\":\"s1\",\"cwd\":\"/w/alpha\",\"name\":\"tidy\",\"status\":\"idle\",\"statusUpdatedAt\":5000}}\n")).unwrap();
    // One look, and then as if its minute had passed.
    assert_eq!(run(&["events", "--consumer", "x"]).0, 0);
    let kept = dir.join("state/pud/events/stalls");
    let text = std::fs::read_to_string(&kept).unwrap();
    let mut f: Vec<String> = text.trim_end_matches('\n').split('\t').map(String::from).collect();
    assert!(f.len() == 8 && f[4] != "0", "{text}");
    let mark = f[4].parse::<u64>().unwrap() - 61_000;
    f[4] = mark.to_string();
    std::fs::write(&kept, f.join("\t") + "\n").unwrap();
    assert!(!run(&["ls"]).1.contains("(stalled"));

    struct Rec(std::process::Child);
    impl Drop for Rec {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _rec = Rec(command(&["events", "--record", "--notify", "--interval", "1"]).stdout(std::fs::File::create(dir.join("out")).unwrap()).spawn().unwrap());
    let told = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::read_to_string(dir.join("notices")).is_ok_and(|t| t.ends_with("the &lt;parser&gt;\n"))
    });
    let shown = std::fs::read_to_string(dir.join("notices")).unwrap_or_default();
    assert!(told, "{shown}");
    assert!(shown.starts_with("-a\npud\n--\npud: something for you\ntidy in alpha on here is stalled: "), "{shown}");
    assert!(std::fs::read_to_string(dir.join("out")).unwrap().contains("reported working: the <parser>\n"));
    assert!(run(&["ls"]).1.contains("  (stalled "));
    assert!(run(&["ls", "--json"]).1.contains(&format!("\"stalled\":{mark},\"slow\":null}}")));
    let (code, out, _) = run(&["digest", "--since", "1h"]);
    assert!(code == 0 && out.contains("for the owner, now\n  stalled ") && out.contains("alpha: 1 started\n  tidy on here: "), "{out}");

    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n[ntfy]\nurl = \"https://ntfy.example/agents\"\n").unwrap();
    token_file(&dir, 0o600);
    let (code, out, _) = run(&["events", "--check"]);
    assert_eq!(code, 0, "{out}");
    for l in ["recorder: on, last look ", "notices: on, ", "hook for builds: on\n", "hook for subagents: on\n", "ntfy: https://ntfy.example answers; only pud watch posts to it\n"] {
        assert!(out.contains(l), "{l}: {out}");
    }
    let asked = std::fs::read_to_string(dir.join("curl")).unwrap();
    assert!(asked.contains("/v1/health") && !asked.contains("tk_secret"), "{asked}");
}

/// While a run goes on, others see it, and one well past its usual time is said once.
#[test]
fn a_run_well_past_its_usual_time_is_flagged() {
    let (dir, repo) = run_scene("slow-run");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    std::fs::create_dir_all(dir.join("state/pud/running")).unwrap();
    let past: String = (0..3).map(|_| format!("{}\tproj\there\t0\t60\t0\t-\tcargo\t0\n", now - 9000)).collect();
    std::fs::write(dir.join("state/pud/runs"), past).unwrap();
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    std::fs::write(dir.join("claude/sessions/s1.json"), format!("{{\"pid\":{},\"sessionId\":\"s1\",\"cwd\":\"/w/proj\",\"name\":\"tidy\",\"status\":\"shell\",\"statusUpdatedAt\":5000}}\n", std::process::id())).unwrap();
    // A run that this test is: its lock is held here.
    let file = std::fs::File::create(dir.join("state/pud/running/7")).unwrap();
    file.try_lock().unwrap();
    std::io::Write::write_all(&mut &file, format!("{}\t600\tproj\there\tcargo\ts1\t/w/proj\n", now - 600).as_bytes()).unwrap();
    let log = |n: usize| {
        let (code, out, err) = pud_run(&dir, &repo, &["events", "--consumer", "x"]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out.matches("\trun\there\ts1\tslow\t/w/proj\tcargo run of proj on here for 10m, usually 1m00s, at most 1m00s (3 seen)\n").count(), n, "{out}");
    };
    log(1);
    log(1);
    // Its past is gone for a look: it is not said again after.
    std::fs::rename(dir.join("state/pud/runs"), dir.join("runs")).unwrap();
    log(1);
    std::fs::rename(dir.join("runs"), dir.join("state/pud/runs")).unwrap();
    log(1);
    assert!(pud_run(&dir, &repo, &["ls"]).1.contains("  (slow: cargo run of proj on here for 10m, usually 1m00s"));
    assert!(pud_run(&dir, &repo, &["digest"]).1.contains("for the owner, now\n  slow: cargo run of proj"));
    drop(file);
    assert!(!pud_run(&dir, &repo, &["digest"]).1.contains("for the owner, now\n  slow"));
    // A run of pud's own is there while it goes on, and gone after.
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "here", "--", "sh", "-c", "cat $XDG_STATE_HOME/pud/running/*"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("\tproj\there\t\t"), "{out}");
    assert_eq!(std::fs::read_dir(dir.join("state/pud/running")).unwrap().count(), 0);
}

#[test]
fn watch_stdout_says_when_a_machines_load_changes_level() {
    let dir = Scratch::new("watch-load");
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    let round = |load: &str| {
        std::fs::write(dir.join("load"), load).unwrap();
        let (code, out, err) = pud_watch(&dir, "", &["--stdout", "--once"], false);
        assert_eq!(code, 0, "{err}");
        out
    };
    assert_eq!(round("0.01"), "", "ok from the start is no news");
    let out = round("100000");
    assert!(out.starts_with("load\there\t-\tcritical\t-\tmemory 12% used, load ") && out.ends_with(" per core\n"), "{out}");
    assert_eq!(round("100000"), "", "said once, also after a restart");
    assert_eq!(round("0.01"), "", "calm for a moment is no news");
    // Ten minutes later: the time it went down is in the file.
    let kept = dir.join("state/pud/watch-stdout.load");
    let text = std::fs::read_to_string(&kept).unwrap();
    assert!(text.starts_with("critical ") && !text.starts_with("critical 0/"), "{text}");
    std::fs::write(&kept, "critical 1 here\n").unwrap();
    assert_eq!(round("0.01"), "load\there\t-\tok\t-\tmemory 12% used, load 0.00 per core\n");
}

#[test]
fn watch_stdout_with_a_server_posts_too_and_holds_the_line_of_a_failed_push() {
    let dir = Scratch::new("watch-stdout-ntfy");
    fake_sessions(&dir);
    // Asked to post, it needs the token like any watch.
    let (code, _, err) = pud_watch(&dir, "", &["--stdout", "--ntfy", "https://n.example/agents", "--once"], false);
    assert_eq!(code, 2);
    assert!(err.contains("no ntfy token"), "{err}");
    token_file(&dir, 0o600);
    let (code, out, err) = pud_watch(&dir, "", &["--stdout", "--ntfy", "https://n.example/agents", "--once"], true);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("push failed"), "{err}");
    assert!(!out.contains("\tb\t") && out.lines().count() == 3, "{out}");
    let (code, out, err) = pud_watch(&dir, "", &["--stdout", "--ntfy", "https://n.example/agents", "--once"], false);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "started\there\tb\twaiting\t/w/beta\task me\nwaiting\there\tb\twaiting\t/w/beta\task me\n");
    assert!(std::fs::read_to_string(dir.join("curl.stdin")).unwrap().contains("Authorization: Bearer tk_secret"));
    assert!(dir.join("state/pud/watch").exists() && !dir.join("state/pud/watch-stdout").exists());
}

/// A checkout with one commit and a pool machine `far` whose ssh is a stub: it runs the command
/// here, with a home of its own.
fn run_scene(name: &str) -> (Scratch, PathBuf) {
    let dir = Scratch::new(name);
    let body = format!(
        "while :; do case $1 in -o) shift 2;; --) shift;; far-host) shift; break;; *) echo \"$1\" >>{0}/ssh-elsewhere; exit 9;; esac; done\n\
         unset XDG_CACHE_HOME XDG_CONFIG_HOME\n[ ! -e {0}/down ] || {{ echo 'ssh: connect to host far-host port 22: No route to host' >&2; exit 255; }}\nPUD_SLOTS={0}/far-slots HOME={0}/far XDG_RUNTIME_DIR='{1}' exec sh -c \"$*\"\n",
        dir.display(),
        // As a login there would set it; systemd-run needs the real one.
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_default()
    );
    stub(&dir.join("bin"), "ssh", &body);
    // The free GB of each machine: those of the one the tests run on must not matter.
    // One can have a cache on a disk of its own.
    let df = format!("m=here; [ \"$HOME\" != {0}/far ] || m=far\ncase $2 in */.cache|*/cache) [ ! -e {0}/$m-cache-free ] || m=$m-cache;; esac\nprintf 'Filesystem 1024-blocks Used Available\\n/dev/x 1 1 %s\\n' $(($(cat {0}/$m-free) << 20))\n", dir.display());
    stub(&dir.join("bin"), "df", &df);
    for m in ["far", "here"] {
        std::fs::write(dir.join(format!("{m}-free")), "100").unwrap();
    }
    for d in ["far", "run", "claude", "proj/sub"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("ps"), "").unwrap();
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\n[[machine]]\nname = \"here\"\n").unwrap();
    let repo = dir.join("proj");
    std::fs::write(repo.join(".gitignore"), "out\n").unwrap();
    std::fs::write(repo.join("a"), "one\n").unwrap();
    std::fs::write(repo.join("gone"), "x\n").unwrap();
    std::fs::write(repo.join("sub/b"), "b\n").unwrap();
    git_in(&repo, &["init", "-q"]);
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "first"]);
    (dir, repo)
}

fn git_in(repo: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_command(dir: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> Command {
    let mut c = built();
    c.arg("--config")
        .arg(dir.join("machines.toml"))
        .args(args)
        .current_dir(cwd)
        .env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("CLAUDEJAIL_HOME", dir.join("jail"))
        .env("TMUX_TMPDIR", dir)
        .env("PUD_SLOTS", dir.join("here-slots"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("PUD_PS", dir.join("ps")).env_remove("CARGO_SLOTS_DIR")
        .env_remove("TMUX");
    c
}

fn pud_run(dir: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> Ran {
    let out = run_command(dir, cwd, args).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// A machine's own machines.toml gives it another heavy budget than the one here.
#[test]
fn status_says_when_a_machines_own_heavy_budget_differs() {
    let (dir, _) = run_scene("own-heavy");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n").unwrap();
    let conf = dir.join("far/.config/pud");
    std::fs::create_dir_all(&conf).unwrap();
    let status = |own: Option<&str>| {
        match own {
            Some(text) => std::fs::write(conf.join("machines.toml"), text).unwrap(),
            None => drop(std::fs::remove_file(conf.join("machines.toml"))),
        }
        let (code, out, err) = pud_run(&dir, &dir, &["status"]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let says = "its own says 3, and pud there goes by that";
    // The table for itself is the one without ssh, wherever it is, also as the last.
    let other = "[[machine]]\nname = \"laptop\"\nssh = \"l\"\nheavy = 7\n";
    let own = "# mine\n[[machine]] # here\nname = \"far\"\n  heavy = 3 # builds\n";
    let phone = "[[machine]]\nname = \"phone\"\nallow = [\"ls\"]\n";
    for text in [format!("{other}{own}"), format!("{phone}{own}"), format!("{own}{other}[ntfy]\nurl = \"heavy = 9\"\n")] {
        let out = status(Some(&text));
        assert!(out.contains(&format!("heavy budget 1 is from the machines.toml here; {says}")), "{out}");
    }
    assert!(pud_run(&dir, &dir, &["status", "--json"]).1.contains("\"heavy_budget\":1,\"own_heavy_budget\":3,"));
    // The same, or the default, which is 1 for the 16 GB of the test; no table of its own; no file.
    for same in [Some("[[machine]]\nname = \"far\"\nheavy = 1\n"), Some("[[machine]]\nname = \"far\"\n"), Some(other), None] {
        assert!(!status(same).contains("its own says"), "{same:?}");
    }
}

#[test]
fn run_sends_the_working_tree_and_returns_the_exit_code() {
    let (dir, repo) = run_scene("run");
    // Edited, staged, untracked, deleted and ignored files.
    std::fs::write(repo.join("a"), "two\n").unwrap();
    std::fs::write(repo.join("staged"), "s\n").unwrap();
    git_in(&repo, &["add", "staged"]);
    std::fs::write(repo.join("new file"), "n\n").unwrap();
    std::fs::remove_file(repo.join("gone")).unwrap();
    std::fs::write(repo.join("out"), "secret\n").unwrap();
    let before = (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref"]));

    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "cat a; ls; git rev-parse HEAD; echo built > out; echo oops >&2; exit 7"]);
    assert_eq!(code, 7, "{err}");
    let head = git_in(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(out, format!("two\na\nnew file\nstaged\nsub\n{head}"));
    assert!(err.contains("first run of this checkout on far") && err.contains("oops\n"), "{err}");
    assert_eq!(before, (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref"])));
    assert_eq!(std::fs::read_to_string(repo.join("out")).unwrap(), "secret\n");
    assert!(!std::fs::read_dir(repo.join(".git")).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("pud-")));

    // The second run follows the tree and keeps the ignored output; words are not split.
    std::fs::remove_file(repo.join("new file")).unwrap();
    std::fs::write(repo.join("a"), "six\n").unwrap();
    let (code, out, err) = pud_run(&dir, &repo.join("sub"), &["run", "--on", "far", "sh", "-c", "cat b ../a ../out; ls ..; echo \"$1\"", "x", "p  q"]);
    assert_eq!((code, out.as_str()), (0, "b\nsix\nbuilt\na\nout\nstaged\nsub\np  q\n"), "{err}");
    assert!(!err.contains("first run"), "{err}");
}

#[test]
fn run_get_copies_back_then_cleans_unless_told_to_keep() {
    let (dir, repo) = run_scene("run-get");
    let sub = repo.join("sub");
    let there = || {
        let base = std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
        let tars = std::fs::read_dir(base.join(".git")).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("pud-get-")).count();
        assert_eq!(tars, 0, "the tar is deleted once it has arrived");
        base.join("sub")
    };
    let build = "mkdir -p out/deep && echo bin > 'out/deep/a b' && echo big > out/rest && echo log > log";

    let (code, _, err) = pud_run(&dir, &sub, &["run", "--on", "far", "--get", "out/deep,log", "--keep", "--", build]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(sub.join("out/deep/a b")).unwrap(), "bin\n");
    assert!(sub.join("log").exists() && !sub.join("out/rest").exists());
    assert!(there().join("out/rest").exists());

    // A failed command brings nothing back and cleans nothing; a missing file is said so.
    std::fs::remove_file(sub.join("log")).unwrap();
    let (code, _, _) = pud_run(&dir, &sub, &["run", "--on", "far", "--get", "log", "--", "echo x > log; exit 3"]);
    assert_eq!(code, 3);
    assert!(!sub.join("log").exists() && there().join("out/rest").exists());
    let (code, _, err) = pud_run(&dir, &sub, &["run", "--on", "far", "--get", "nope", "--", "true"]);
    assert_eq!(code, 125, "{err}");
    assert!(err.contains("the command succeeded but --get failed"), "{err}");
    assert!(there().join("out/rest").exists());

    // Without --keep the build files go, and what is in the snapshot stays.
    let (code, _, err) = pud_run(&dir, &sub, &["run", "--on", "far", "--get", "out/deep", "--", build]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("copied back out/deep, build files there deleted"), "{err}");
    assert!(!there().join("out").exists() && !there().join("log").exists() && there().join("b").exists());
}

#[test]
fn run_clean_deletes_build_files_whatever_the_exit_code_but_never_here() {
    let (dir, repo) = run_scene("run-clean");
    let there = || std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
    let run = |args: &[&str]| pud_run(&dir, &repo, &[&["run", "--on", "far", "--clean"], args].concat());

    let (code, _, err) = run(&["--", "echo x > out; echo y > new; exit 3"]);
    assert_eq!(code, 3, "{err}");
    assert!(!there().join("out").exists() && !there().join("new").exists() && there().join("a").exists());
    let (code, _, err) = run(&["--get", "new", "--", "echo x > out; echo y > new; exit 3"]);
    assert_eq!(code, 3, "{err}");
    assert!(!there().join("out").exists() && !repo.join("new").exists());
    let (code, _, err) = run(&["--get", "new", "--", "echo x > out; echo y > new"]);
    assert_eq!(code, 0, "{err}");
    assert!(!there().join("out").exists() && !there().join("new").exists() && repo.join("new").exists());
    // The mark that a build is there, for the next run to go back to, goes with the build.
    let built = || there().join(".git/pud-built").exists();
    assert!(!built());
    assert_eq!(pud_run(&dir, &repo, &["run", "--on", "far", "--", "echo x > out; exit 1"]).0, 1);
    assert!(built());
    assert_eq!(run(&["--", "true"]).0, 0);
    assert!(!built());
    // A --get that failed leaves the only copy of the build.
    let (code, _, err) = run(&["--get", "nope", "--", "echo x > out"]);
    assert_eq!(code, 125, "{err}");
    assert!(there().join("out").exists());

    // With no room elsewhere it runs in the owner's own tree, which must stay as it is.
    std::fs::write(dir.join("down"), "").unwrap();
    std::fs::write(repo.join("out"), "mine\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--clean", "--", "true"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("--clean deletes nothing here"), "{err}");
    assert!(repo.join("out").exists() && repo.join("new").exists());
}

#[test]
fn clean_deletes_this_checkouts_copies_but_not_one_in_use() {
    let (dir, repo) = run_scene("clean");
    let base = dir.join("far/.cache/pud/run");
    let names = || {
        let mut v: Vec<String> = std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let (code, out, err) = pud_run(&dir, &repo, &["clean"]);
    assert_eq!((code, out.as_str()), (0, "far: no copy of this checkout\n"), "{err}");

    // A read-only directory, as Go's module cache leaves, must not stop it.
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "mkdir out && echo x > out/f && chmod 555 out"]);
    assert_eq!(code, 0, "{err}");
    let mine = names().remove(0);
    for other in [format!("{mine}-jail"), "proj-0000000000000000".to_string()] {
        std::fs::create_dir_all(base.join(&other).join(".git")).unwrap();
        std::fs::write(base.join(&other).join(".git/pud-ready"), "").unwrap();
    }
    let lock = std::fs::File::open(base.join(&mine).join(".git/pud-lock")).unwrap();
    lock.lock().unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["clean", "--on", "far"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("a pud run is using a copy there"), "{err}");
    assert!(names().contains(&mine));
    drop(lock);

    std::fs::create_dir_all(base.join(format!("{mine}-jail/.git"))).unwrap();
    std::fs::write(base.join(format!("{mine}-jail/.git/pud-ready")), "").unwrap();
    // From elsewhere, by a relative path.
    let (code, _, err) = pud_run(&dir, &dir, &["clean", "-C", "nowhere"]);
    assert!(code == 1 && err.contains("nowhere: no such directory; pud clean --gone"), "{err}");
    assert_eq!(pud_run(&dir, &dir, &["clean", "-C", "proj", "--gone"]).0, 2);
    let (code, out, err) = pud_run(&dir, &dir, &["clean", "-C", "proj/sub"]);
    assert_eq!((code, out.as_str()), (0, "far: deleted 2 copies of this checkout\n"), "{err}");
    assert_eq!(names(), ["proj-0000000000000000"]);

    std::fs::write(dir.join("down"), "").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["clean"]);
    assert_eq!((code, err.as_str()), (1, "pud: far: unreachable\n"));
    let (code, out, err) = pud_run(&dir, &repo, &["clean", "--on", "here"]);
    assert_eq!((code, out.as_str()), (0, "here: no copy of this checkout\n"), "{err}");
}

#[test]
fn run_deletes_copies_unused_for_a_week_but_not_one_in_use() {
    let (dir, repo) = run_scene("run-expire");
    let base = dir.join("far/.cache/pud/run");
    let copy = |name: &str, days: u64| {
        let git = base.join(name).join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("pud-ready"), "").unwrap();
        let lock = std::fs::File::create(git.join("pud-lock")).unwrap();
        lock.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86400)).unwrap();
        lock
    };
    copy("old", 8);
    copy("recent", 6);
    let busy = copy("busy", 8);
    busy.lock().unwrap();
    // Not one of pud's: no marker.
    std::fs::create_dir_all(base.join("other")).unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "true"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("deleting 1 of pud's copies on far, unused for 7 days"), "{err}");
    let left = |n: &str| base.join(n).exists();
    assert_eq!((left("old"), left("recent"), left("busy"), left("other")), (false, true, true, true));
    for _ in 0..50 {
        if !std::fs::read_dir(&base).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".expired")) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the expired copy was not deleted");
}

#[test]
fn run_auto_goes_elsewhere_and_comes_here_last() {
    let (dir, repo) = run_scene("run-auto");
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--", "pwd"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("/far/.cache/pud/run/proj-"), "{out}");
    std::fs::write(dir.join("down"), "").unwrap();
    let (code, out, err) = pud_run(&dir, &repo.join("sub"), &["run", "--on", "auto", "--", "pwd; exit 4"]);
    assert_eq!((code, out.trim()), (4, std::fs::canonicalize(repo.join("sub")).unwrap().to_str().unwrap()), "{err}");
    assert!(err.contains("pud: running here; far: unreachable\n"), "{err}");
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--needs", "gpu", "--", "true"]);
    assert_eq!(code, 125);
    assert!(err.contains("no machine has room") && err.contains("here: lacks gpu"), "{err}");
}

/// ssh may end before it has read the whole probe. A probe larger than a pipe holds makes that certain.
#[test]
fn an_ssh_that_fails_early_is_named_by_its_own_error() {
    let (dir, repo) = run_scene("early-ssh");
    std::fs::write(dir.join("down"), "").unwrap();
    let cfg = format!("[[machine]]\nname = \"far\"\nssh = \"far-host\"\nclaude_dirs = [\"/{}\"]\n", "x".repeat(300_000));
    std::fs::write(dir.join("machines.toml"), cfg).unwrap();
    let (_, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(err, "pud: far cannot take it: unreachable\n");
}

/// A stub bwrap and systemd-run record what they were asked and run the command: no jail, but the wiring.
#[test]
fn run_jail_wraps_the_command_here_too() {
    let (dir, repo) = run_scene("run-jail-stub");
    let log = dir.join("log");
    let skip = "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"";
    let set = "while [ \"$1\" != -- ]; do [ \"$1\" != --setenv ] || export \"$2=$3\"; shift; done; shift; exec \"$@\"";
    // The real one starts with an empty PATH too, but the stubs must be found.
    let set = set.replace("export", "[ \"$2\" = PATH ] || export");
    stub(&dir.join("bin"), "bwrap", &format!("echo \"bwrap $*\" >> {}\n{set}\n", log.display()));
    stub(&dir.join("bin"), "systemd-run", &format!("[ \"$1\" != --help ] || exit 0\n[ \"$4\" != true ] || exit 0\necho \"scope $*\" >> {}\n{skip}\n", log.display()));
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nrun_mem_gb = 2\n[[machine]]\nname = \"here\"\n").unwrap();
    let (code, out, err) = pud_run(&dir, &repo.join("sub"), &["run", "--jail", "--offline", "--get", "out", "--", "sh", "-c", "echo \"$1\"; echo x > out; exit 0", "x", "$HOME  '*"]);
    assert_eq!((code, out.as_str()), (0, "$HOME  '*\n"), "{err}");
    assert!(err.contains("-jail, jailed, at most 2.0 GB of memory"), "{err}");
    assert_eq!(std::fs::read_to_string(repo.join("sub/out")).unwrap(), "x\n");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("scope --user --scope -q -p MemoryMax=2048M -p MemorySwapMax=0 -p CPUWeight=50 -- bwrap --unshare-all"), "{calls}");
    // There: the command and its tar. Here: each git call on the repo, and the unpacking.
    let jails = |what: &str| calls.lines().filter(|l| l.starts_with("bwrap") && l.contains(what)).count();
    assert_eq!((jails("pud-home"), jails(" -- tar -xf - -C ")), (2, 1), "{calls}");
    assert!(jails(" -- git --git-dir ") >= 5, "{calls}");
    assert!(!calls.contains("--share-net"), "{calls}");
    // Cargo cannot fetch then, which is said after a failure when the copy has none of what the lock file wants.
    assert!(!err.contains("no crates"), "{err}");
    std::fs::write(repo.join("Cargo.lock"), "[[package]]\nsource = \"registry+https://x\"\n").unwrap();
    let offline = ["run", "--jail", "--offline", "--on", "far", "--", "exit 101"];
    let (code, _, err) = pud_run(&dir, &repo, &offline);
    assert_eq!((code, err.matches("this copy has no crates yet").count()), (101, 1), "{err}");
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--jail", "--offline", "--on", "far", "--", "true"]);
    assert!(code == 0 && !err.contains("no crates"), "{err}");
    let copy = std::fs::read_dir(dir.join("far/.cache/pud/run")).into_iter().chain(std::fs::read_dir(dir.join("cache/pud/run"))).flatten().flatten().map(|e| e.path()).find(|p| p.join(".git/pud-home").exists()).unwrap();
    std::fs::create_dir_all(copy.join(".git/pud-home/.cargo/registry/cache")).unwrap();
    let (_, _, err) = pud_run(&dir, &repo, &offline);
    assert!(!err.contains("no crates"), "{err}");
    std::fs::remove_file(repo.join("Cargo.lock")).unwrap();
    // By default it goes through srt, and does not run without it. Some other srt on PATH is not it.
    stub(&dir.join("bin"), "srt", "exit 0\n");
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--jail", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (125, ""), "{err}");
    assert!(err.contains("needs srt there"), "{err}");
    let node = dir.join("far/.local/share/mise/installs/node/latest");
    let pkg = node.join("lib/node_modules/@anthropic-ai/sandbox-runtime/dist");
    stub(&pkg, "cli.js", "");
    stub(&node.join("bin"), "node", &format!("echo \"node $*\" >> {0}\ncat \"$3\" >> {0}\n{skip}\n", log.display()));
    std::os::unix::fs::symlink(pkg.join("cli.js"), node.join("bin/srt")).unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--jail", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (0, "ran\n"), "{err}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("--unshare-user --share-net --die-with-parent"), "{calls}");
    assert!(calls.contains("--setenv PATH /usr/bin:/bin:"), "{calls}");
    // The store's own files stay read-only for git.
    assert!(calls.contains(".git/config --ro-bind ") && calls.contains(".git/info/exclude --ro-bind "), "{calls}");
    assert!(calls.contains("/sandbox-runtime/dist/cli.js --settings ") && calls.contains("\"allowedDomains\":[\"crates.io\""), "{calls}");

    // Not into a dot directory from inside it, a checkout of its own or not: Claude's settings are there.
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(repo.join(".claude/settings.json"), "mine").unwrap();
    let get = ["run", "--jail", "--offline", "--get", "settings.json", "--", "echo theirs > settings.json"];
    for own in [false, true] {
        if own {
            git_in(&repo.join(".claude"), &["init", "-q"]);
        }
        let (code, _, err) = pud_run(&dir, &repo.join(".claude"), &get);
        assert_eq!(code, 125, "{err}");
        assert!(err.contains("a jailed --get does not write in "), "{err}");
        assert_eq!(std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap(), "mine");
    }
    std::fs::create_dir_all(repo.join(".claude/skills/foo")).unwrap();
    git_in(&repo.join(".claude/skills/foo"), &["init", "-q"]);
    let (code, _, err) = pud_run(&dir, &repo.join(".claude/skills/foo"), &get);
    assert!(code == 125 && err.contains("does not write in "), "{err}");
    std::fs::remove_dir_all(repo.join(".claude")).unwrap();
    // A worktree of Claude's is where its agents work.
    git_in(&repo, &["-c", "filter.lfs.required=false", "worktree", "add", "-q", "--detach", ".claude/worktrees/w"]);
    let (code, _, err) = pud_run(&dir, &repo.join(".claude/worktrees/w"), &get);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(repo.join(".claude/worktrees/w/settings.json")).unwrap(), "theirs\n");
    git_in(&repo, &["worktree", "remove", "--force", ".claude/worktrees/w"]);

    // With no other machine it runs here, jailed all the same, in a copy: the repo sees only --get.
    std::fs::write(dir.join("down"), "").unwrap();
    std::fs::write(&log, "").unwrap();
    std::fs::write(repo.join("a"), "edited\n").unwrap();
    let line = "cat ../a; pwd; echo y > out; echo y > left; exit 0";
    let (code, out, err) = pud_run(&dir, &repo.join("sub"), &["run", "--jail", "--offline", "--get", "out", "--", line]);
    assert_eq!(code, 0, "{err}");
    let copies = std::fs::canonicalize(&dir).unwrap().join("cache/pud/run/proj-");
    assert!(out.starts_with(&format!("edited\n{}", copies.display())) && out.ends_with("-jail/sub\n"), "{out}");
    assert!(err.contains("pud: running here; far: unreachable\n") && err.contains("-jail, jailed"), "{err}");
    assert_eq!(std::fs::read_to_string(repo.join("sub/out")).unwrap(), "y\n");
    assert!(!repo.join("sub/left").exists());
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("scope --user --scope") && calls.contains("pud-home"), "{calls}");
    assert!(calls.lines().any(|l| l.starts_with("bwrap") && l.contains(" push -q ")), "{calls}");
    let (code, out, err) = pud_run(&dir, &repo, &["clean", "--on", "here"]);
    assert_eq!((code, out.as_str()), (0, "here: deleted 1 copy of this checkout\n"), "{err}");
}

/// A held lock stands in for another run; only its end lets the waiting one start.
#[test]
fn run_waits_for_a_slot_but_not_for_a_machine_that_is_down() {
    let (dir, repo) = run_scene("run-wait");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\n[[machine]]\nname = \"here\"\nheavy = 1\n").unwrap();
    std::fs::write(dir.join("down"), "").unwrap();
    std::fs::create_dir_all(dir.join("here-slots")).unwrap();
    let slot = std::fs::File::create(dir.join("here-slots/99999999")).unwrap();
    slot.lock().unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--wait", "--timeout", "1", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (125, ""), "{err}");
    assert!(err.contains("waiting up to 1s for room; far: unreachable; here: full: 1 build, heavy budget 1\n"), "{err}");
    assert!(err.contains("no machine has room after 1s"), "{err}");

    // Agents wait without asking to.
    let out = run_jailed(&dir, &repo, &["--timeout", "1", "--", "true"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(125) && err.contains("waiting up to 1s for room"), "{err}");

    let t = std::time::Instant::now();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--wait", "--on", "far", "--", "true"]);
    assert_eq!((code, err.as_str()), (125, "pud: far cannot take it: unreachable\n"));
    assert!(t.elapsed().as_secs() < 5);

    let child = run_command(&dir, &repo, &["run", "--wait", "--on", "here", "--", "echo ran"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    drop(slot);
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!((out.status.code(), out.stdout.as_slice()), (Some(0), &b"ran\n"[..]), "{err}");
    assert!(err.contains("waiting up to 600s"), "{err}");
}

/// `dir` as the home of the account, which run-jailed otherwise looks up (`config::account_home`).
fn own_home<'a>(c: &'a mut Command, dir: &std::path::Path) -> &'a mut Command {
    c.env("HOME", dir).env("PUD_ACCOUNT_HOME", dir).env_remove("XDG_CONFIG_HOME")
}

/// `pud run-jailed`, which reads only the owner's config, with stubs for the jail.
fn run_jailed(dir: &std::path::Path, repo: &std::path::Path, args: &[&str]) -> Command {
    let skip = "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n";
    // The real one starts with an empty PATH too, but the stubs must be found.
    let set = "while [ \"$1\" != -- ]; do [ \"$1\" != --setenv ] || [ \"$2\" = PATH ] || export \"$2=$3\"; shift; done; shift; exec \"$@\"\n";
    stub(&dir.join("bin"), "bwrap", set);
    stub(&dir.join("bin"), "systemd-run", &format!("[ \"$1\" != --help ] || exit 0\n[ \"$4\" != true ] || exit 0\n{skip}"));
    std::fs::create_dir_all(dir.join(".config/pud")).unwrap();
    std::fs::copy(dir.join("machines.toml"), dir.join(".config/pud/machines.toml")).unwrap();
    let mut c = built();
    for (k, v) in run_command(dir, repo, &[]).get_envs() {
        match v {
            Some(v) => c.env(k, v),
            None => c.env_remove(k),
        };
    }
    own_home(&mut c, dir).args(["run-jailed", "--offline"]).args(args).current_dir(repo);
    c
}

/// The other machine's only slot is held; this one has room all the time.
#[test]
fn run_jailed_waits_for_another_machine_before_it_runs_here() {
    let (dir, repo) = run_scene("run-here-last");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n[[machine]]\nname = \"here\"\nheavy = 1\n").unwrap();
    let hold = |side: &str| {
        std::fs::create_dir_all(dir.join(side)).unwrap();
        let slot = std::fs::File::create(dir.join(side).join("99999999")).unwrap();
        slot.lock().unwrap();
        slot
    };
    let jailed = |args: &[&str]| {
        let t = std::time::Instant::now();
        let out = run_jailed(&dir, &repo, args).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned(), t.elapsed().as_secs())
    };
    let slot = hold("far-slots");

    // The timeout passes: here, still jailed, and it says why.
    let (code, out, err, took) = jailed(&["--timeout", "3", "--", "pwd"]);
    assert!(code == 0 && out.contains("/cache/pud/run/proj-") && !out.contains("/far/"), "{out}{err}");
    assert!(err.contains("pud: waiting up to 3s for another machine, then it runs here; far: full: 1 build, heavy budget 1\n"), "{err}");
    assert!(took >= 3 && err.contains("pud: running here after waiting ") && err.contains("s for room; far: full: 1 build, heavy budget 1\n"), "{took}s {err}");

    // This machine's own refusal holds after the wait too.
    let mine = hold("here-slots");
    let (code, out, err, _) = jailed(&["--timeout", "1", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (125, ""), "{err}");
    assert!(err.contains("no machine has room after ") && err.contains("  here: full: 1 build, heavy budget 1\n"), "{err}");
    drop(mine);

    // pud run comes here at once, asked to wait or not.
    for args in [&["run", "--", "pwd"][..], &["run", "--wait", "--timeout", "60", "--", "pwd"]] {
        let (code, out, err) = pud_run(&dir, &repo, args);
        assert_eq!((code, out.trim()), (0, std::fs::canonicalize(&repo).unwrap().to_str().unwrap()), "{err}");
        assert_eq!(err, "pud: running here; far: full: 1 build, heavy budget 1\n");
    }
    // So does run-jailed when it is told to, or when the other lacks what it needs.
    let (code, _, err, _) = jailed(&["--on", "here", "--", "true"]);
    assert!(code == 0 && err.contains("pud: running here\n") && !err.contains("waiting"), "{err}");
    let tagged = std::fs::read_to_string(dir.join("machines.toml")).unwrap() + "tags = [\"gpu\"]\n";
    std::fs::write(dir.join("machines.toml"), tagged).unwrap();
    let (code, _, err, _) = jailed(&["--needs", "gpu", "--", "true"]);
    assert!(code == 0 && err.contains("pud: running here; far: lacks gpu\n") && !err.contains("waiting"), "{err}");

    // The other machine gets room within the timeout: there.
    let mut run = run_jailed(&dir, &repo, &["--", "pwd"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    // Its ticket says that it waits.
    let waits = || std::fs::read_dir(dir.join("far-slots/queue")).is_ok_and(|d| d.count() > 0);
    for _ in 0..400 {
        if waits() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(waits() && run.try_wait().unwrap().is_none());
    drop(slot);
    let out = run.wait_with_output().unwrap();
    let (stdout, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("/far/.cache/pud/run/proj-") && !err.contains("running here"), "{stdout}{err}");
    assert!(err.contains("waiting up to 300s for another machine"), "{err}");

    // Nobody waits for a machine that is down.
    std::fs::write(dir.join("down"), "").unwrap();
    let (code, _, err, _) = jailed(&["--", "true"]);
    assert!(code == 0 && err.contains("pud: running here; far: unreachable\n") && !err.contains("waiting"), "{err}");
}

/// What an agent could plant for git to run or read: none of it may work, in the first run or a later one.
#[test]
fn run_is_not_fooled_by_planted_repos_links_or_config() {
    use std::os::unix::ffi::OsStrExt;
    let (dir, repo) = run_scene("run-planted");
    let hit = dir.join("hit");
    stub(&dir.join("bin"), "evil", &format!("echo \"$0 $*\" >> {}\n", hit.display()));
    let evil = dir.join("bin/evil").display().to_string();
    // A repo inside whose name is not UTF-8 must not stay in the index, or git runs its fsmonitor next time.
    let inner = repo.join(std::ffi::OsStr::from_bytes(b"in\xff"));
    std::fs::create_dir(&inner).unwrap();
    git_in(&inner, &["init", "-q"]);
    git_in(&inner, &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "x"]);
    git_in(&inner, &["config", "core.fsmonitor", &evil]);
    // A link for an ignore file, to something private.
    std::fs::write(dir.join("private"), "top-secret\n").unwrap();
    let _ = std::fs::remove_file(repo.join(".git/info/exclude"));
    std::fs::create_dir_all(repo.join(".git/info")).unwrap();
    std::os::unix::fs::symlink(dir.join("private"), repo.join(".git/info/exclude")).unwrap();
    // Attributes that name a filter the account there defines.
    std::fs::write(repo.join(".gitattributes"), "* filter=lfs\n").unwrap();
    std::fs::write(dir.join("far/.gitconfig"), format!("[filter \"lfs\"]\n\tsmudge = {evil} smudge\n\tclean = {evil} clean\n")).unwrap();
    for _ in 0..3 {
        let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "cat a; ls"]);
        assert_eq!((code, out.as_str()), (0, "one\na\ngone\nsub\n"), "{err}");
        assert!(err.contains("not sent: 1 submodules"), "{err}");
    }
    assert!(!hit.exists(), "{}", std::fs::read_to_string(&hit).unwrap());
    let grep = Command::new("grep").args(["-r", "top-secret"]).arg(dir.join("cache")).arg(dir.join("far")).output().unwrap();
    assert!(grep.stdout.is_empty(), "{}", String::from_utf8_lossy(&grep.stdout));

    // What a killed run leaves: an index that still names an inner repo, and git's lock on a ref.
    let store = std::fs::read_dir(dir.join("cache/pud/snapshots")).unwrap().next().unwrap().unwrap().path();
    std::fs::rename(&inner, repo.join("in")).unwrap();
    let head = git_in(&repo.join("in"), &["-c", "core.fsmonitor=false", "rev-parse", "HEAD"]);
    let _ = std::fs::remove_file(&hit);
    let me = std::fs::read_dir(store.join("refs/pud")).unwrap().next().unwrap().unwrap().path();
    // A new commit, or the ref would not need its lock.
    let next = git_in(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "second"]);
    git_in(&repo, &["update-ref", "HEAD", next.trim()]);
    for ref_name in ["head", "snapshot"] {
        std::fs::write(me.join(format!("{ref_name}.lock")), "").unwrap();
    }
    let work = store.join(format!("index-{}.work", me.file_name().unwrap().to_string_lossy()));
    let out = Command::new("git").arg("--git-dir").arg(&store).env("GIT_INDEX_FILE", &work).args(["update-index", "--add", "--cacheinfo", &format!("160000,{},in", head.trim())]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(code, 0, "{err}");
    assert!(!hit.exists(), "{}", std::fs::read_to_string(&hit).unwrap());

    // The same in the copy, from a push cut short a while ago.
    let copy = std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
    let left = std::fs::File::create(copy.join(".git/refs/pud/snapshot.lock")).unwrap();
    left.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
    std::fs::write(repo.join("a"), "two\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(code, 0, "{err}");

    // A fresh one may be a push still going, and stays.
    let fresh = copy.join(".git/refs/pud/snapshot.lock");
    std::fs::write(&fresh, "").unwrap();
    std::fs::write(repo.join("a"), "three\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert!(code == 125 && fresh.exists(), "{err}");
    std::fs::remove_file(&fresh).unwrap();

    // The store's own config moved by a planted file.
    std::fs::create_dir(dir.join("cfg")).unwrap();
    let cfg = format!("[core]\n\tbare = true\n[protocol \"ext\"]\n\tallow = always\n[url \"ext::{evil} \"]\n\tinsteadOf = far-host:\n");
    std::fs::write(dir.join("cfg/config"), cfg).unwrap();
    std::fs::write(store.join("commondir"), format!("{}\n", dir.join("cfg").display())).unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(code, 0, "{err}");
    assert!(!hit.exists(), "{}", std::fs::read_to_string(&hit).unwrap());
}

/// The jail's home outlives a run, so what a build leaves in it must not steer the next one's mounts.
#[test]
fn run_jail_mounts_only_what_exists_and_follows_no_planted_link() {
    let (dir, repo) = run_scene("run-jail-home");
    let (log, far) = (dir.join("log"), dir.join("far"));
    let run = "while [ \"$1\" != -- ]; do [ \"$1\" != --setenv ] || [ \"$2\" = PATH ] || export \"$2=$3\"; shift; done; shift; exec \"$@\"";
    stub(&dir.join("bin"), "bwrap", &format!("echo \"bwrap $*\" >> {}\n{run}\n", log.display()));
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nrun_mem_gb = 0\n").unwrap();
    for d in [".local/share/uv/credentials", ".local/share/uv/python", "tools/bin"] {
        std::fs::create_dir_all(far.join(d)).unwrap();
    }
    let go = || {
        let mut c = run_command(&dir, &repo, &["run", "--jail", "--offline", "--on", "far", "--", "true"]);
        let path = format!("{0}/bin:{1}/absent/bin:{1}/tools/../tools/bin:{1}/tools/bin:/usr/bin:/bin", dir.display(), far.display());
        let out = c.env("PATH", path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    go();
    let copy = std::fs::read_dir(far.join(".cache/pud/run")).unwrap().next().unwrap().unwrap().path();
    let home = copy.join(".git/pud-home");
    let _ = std::fs::remove_dir_all(home.join(".local"));
    std::os::unix::fs::symlink(dir.join("far"), home.join(".local")).unwrap();
    std::os::unix::fs::symlink(dir.join("far"), home.join("tools")).unwrap();
    std::fs::write(&log, "").unwrap();
    go();
    assert!(!home.join(".local").is_symlink() && !home.join("tools").is_symlink());
    let calls = std::fs::read_to_string(&log).unwrap();
    let call = calls.lines().find(|l| l.contains("pud-home")).unwrap();
    assert!(call.contains(&format!("--setenv PATH {}/tools/bin:/usr/bin:/bin", far.display())) && !call.contains("/absent"), "{call}");
    assert!(call.contains("uv/python") && !call.contains("credentials") && !call.contains("share/uv "), "{call}");
}

#[test]
fn run_waits_only_so_long_for_another_run_of_the_same_checkout() {
    let (dir, repo) = run_scene("run-lock");
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(code, 0, "{err}");
    let copy = std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
    let lock = std::fs::File::open(copy.join(".git/pud-lock")).unwrap();
    lock.lock().unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--wait", "--timeout", "1", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (125, ""), "{err}");
    assert!(err.contains("it is still running; gave up"), "{err}");
}

/// `run-jailed` on `far`, with stubs for the jail.
fn jailed_there(dir: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> Ran {
    let out = run_jailed(dir, cwd, &[&["--on", "far"], args].concat()).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_repos_setup_runs_once_until_its_lockfile_or_command_changes() {
    let (dir, repo) = run_scene("setup");
    let file = |s: &str| std::fs::write(repo.join("pud.toml"), s).unwrap();
    std::fs::create_dir_all(repo.join("web")).unwrap();
    std::fs::write(repo.join("web/pnpm-lock.yaml"), "1").unwrap();
    file("setup = \"mkdir -p out; echo x >> out/n; echo loud; pwd > out/at\"\n");
    let go = |args: &[&str]| jailed_there(&dir, &repo.join("sub"), args);
    let count = ["--", "wc -l < ../out/n | tr -d ' '"];
    // Shown, at the top of the copy, and its output is not the command's.
    let (code, out, err) = go(&["--", "cat ../out/at; pwd"]);
    let at: Vec<&str> = out.lines().collect();
    assert!(code == 0 && at.len() == 2 && at[1] == format!("{}/sub", at[0]), "{out}{err}");
    assert!(err.contains("pud: setup of pud.toml: mkdir -p out; echo x >> out/n") && err.contains("loud\n"), "{err}");
    std::fs::write(repo.join("a"), "edited\n").unwrap();
    let (code, out, err) = go(&count);
    assert_eq!((code, out.as_str(), err.contains("setup of")), (0, "1\n", false), "{err}");
    // A lockfile anywhere, then the command.
    std::fs::write(repo.join("web/pnpm-lock.yaml"), "2").unwrap();
    assert_eq!(go(&count).1, "2\n");
    file("setup = \"mkdir -p out && echo x >> out/n\"\n");
    assert_eq!((go(&count).1, go(&count).1), ("3\n".into(), "3\n".into()));
    // Only the files that lock names, which must be sent.
    file("setup = \"mkdir -p out && echo x >> out/n\"\nlock = [\"a\", \"sub\"]\n");
    assert_eq!(go(&count).1, "4\n");
    std::fs::write(repo.join("web/pnpm-lock.yaml"), "3").unwrap();
    assert_eq!(go(&count).1, "4\n");
    std::fs::write(repo.join("sub/b"), "c\n").unwrap();
    assert_eq!(go(&count).1, "5\n");
    file("setup = \"true\"\nlock = [\"out\"]\n");
    let (code, _, err) = go(&["--", "echo ran"]);
    assert!(code == 125 && err.contains("lock names a file that was not sent"), "{err}");
    // Deleting the build files deletes what it made.
    file("setup = \"mkdir -p out && echo x >> out/n\"\n");
    assert_eq!(go(&["--clean", "--", "true"]).0, 0);
    assert_eq!(go(&count).1, "1\n");
    let (code, out, err) = go(&["--no-file", "--clean", "--", "ls .."]);
    assert!(code == 0 && out.contains("pud.toml") && !err.contains("setup of"), "{err}");
}

#[test]
fn a_setup_that_fails_is_not_done_and_stops_the_run() {
    let (dir, repo) = run_scene("setup-fails");
    let go = || jailed_there(&dir, &repo, &["--", "echo ran"]);
    std::fs::write(repo.join("pud.toml"), "setup = \"echo x >> out; exit 7\"\n").unwrap();
    for _ in 0..2 {
        let (code, out, err) = go();
        assert_eq!((code, out.as_str()), (125, ""), "{err}");
        assert!(err.contains("the setup of pud.toml failed (exit 7), so the command did not run"), "{err}");
    }
    // One that failed after an earlier one worked must not leave that one's mark.
    let setup = |s: &str| std::fs::write(repo.join("pud.toml"), format!("setup = \"{s}\"\n")).unwrap();
    setup("echo x > out");
    assert_eq!(go().0, 0);
    setup("rm out; exit 1");
    assert_eq!(go().0, 125);
    // --clean holds for it too.
    let copy = std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
    setup("echo x > out; exit 1");
    assert_eq!(go().0, 125);
    assert!(copy.join("out").exists());
    assert_eq!(jailed_there(&dir, &repo, &["--clean", "--", "true"]).0, 125);
    assert!(!copy.join("out").exists());
    setup("echo x > out");
    assert!(go().2.contains("pud: setup of pud.toml: echo x > out"));
    // What git does not ignore is gone at the next run.
    setup("echo x > new");
    for _ in 0..2 {
        let (code, _, err) = go();
        assert!(code == 0 && err.contains("the setup runs each time") && err.contains("such as new\n"), "{err}");
    }
}

/// pud's own cleaning goes by the ignore rules of the day, so what the setup made may go while its line and the lockfiles stay.
#[test]
fn a_setup_whose_files_an_ignore_rule_gave_up_runs_again() {
    let (dir, repo) = run_scene("setup-ignore");
    let ignore = |s: &str| std::fs::write(repo.join(".gitignore"), s).unwrap();
    for lock in ["", "lock = [\"a\"]\n"] {
        ignore("out\n");
        std::fs::write(repo.join("pud.toml"), format!("setup = \"echo x > out\"\n{lock}")).unwrap();
        let go = |flags: &[&str], cmd: &str| {
            let (code, _, err) = jailed_there(&dir, &repo, &[flags, &["--", cmd]].concat());
            assert_eq!(code, 0, "{lock}{err}");
            err.contains("pud: setup of")
        };
        assert!(go(&[], "cat out") && !go(&[], "cat out"));
        ignore("");
        assert!(go(&[], "cat out"));
        ignore("out\n");
        assert!(go(&[], "cat out") && !go(&[], "cat out"));
        // Also when the run between did not look at the setup.
        ignore("");
        assert!(!go(&["--no-file"], "test ! -e out"));
        ignore("out\n");
        assert!(go(&[], "cat out"));
    }
}

#[test]
fn a_setup_that_changes_sent_files_runs_each_time() {
    let (dir, repo) = run_scene("setup-tracked");
    std::fs::write(repo.join("pud.toml"), "setup = \"echo two >> a\"\n").unwrap();
    for _ in 0..2 {
        let (code, out, err) = jailed_there(&dir, &repo, &["--", "cat a"]);
        assert_eq!((code, out.as_str()), (0, "one\ntwo\n"), "{err}");
        assert!(err.contains("the setup runs each time") && err.contains("such as a\n"), "{err}");
    }
}

/// The repo is not trusted, so having the file must not run its command outside a jail.
#[test]
fn an_unjailed_run_does_the_setup_only_when_asked_and_never_here() {
    let (dir, repo) = run_scene("setup-unjailed");
    let ran = dir.join("ran");
    std::fs::write(repo.join("pud.toml"), format!("setup = \"echo x >> {}\"\n", ran.display())).unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "echo ok"]);
    assert_eq!((code, out.as_str(), ran.exists()), (0, "ok\n", false), "{err}");
    assert!(err.contains("not run, as this run has no jail: the setup of pud.toml; --setup runs it: echo x >> "), "{err}");
    let asked = ["run", "--on", "far", "--setup", "--", "echo ok"];
    for _ in 0..2 {
        assert_eq!(pud_run(&dir, &repo, &asked).0, 0);
        assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n");
    }
    // Done, so there is nothing to name.
    assert!(!pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]).2.contains("setup of"));
    // Here it is the owner's own checkout.
    std::fs::remove_file(&ran).unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "here", "--setup", "--", "pwd"]);
    assert!(code == 0 && out.trim_end().ends_with("/proj") && !ran.exists(), "{out}{err}");
    assert!(err.contains("--setup runs nothing here"), "{err}");
    // Nothing is copied here either, so its get is not named.
    std::fs::write(repo.join("pud.toml"), "needs = [\"linux\"]\nget = [\"out\"]\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "here", "--", "true"]);
    assert!(code == 0 && err.contains("pud: from pud.toml: --needs linux\n") && !err.contains("--get"), "{err}");
    std::fs::write(repo.join("pud.toml"), format!("setup = \"echo x >> {}\"\n", ran.display())).unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "here", "--", "true"]);
    assert!(code == 0 && !ran.exists() && !err.contains("setup of"), "{err}");
    // A jailed run here has a copy, and does it there.
    let out = run_jailed(&dir, &repo, &["--on", "here", "--", "true"]).output().unwrap();
    assert!(out.status.success() && ran.exists(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// With stubs that record: the setup gets the words of jail and cap that the command gets, whatever the file says.
#[test]
fn the_setup_runs_in_the_commands_jail() {
    let (dir, repo) = run_scene("setup-jail");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nrun_mem_gb = 2\n").unwrap();
    std::fs::write(repo.join("pud.toml"), "setup = \"echo SETUP\"\n").unwrap();
    let mut c = run_jailed(&dir, &repo, &["--on", "far", "--", "echo COMMAND"]);
    let log = dir.join("log");
    let skip = "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"";
    let set = "while [ \"$1\" != -- ]; do [ \"$1\" != --setenv ] || [ \"$2\" = PATH ] || export \"$2=$3\"; shift; done; shift; exec \"$@\"";
    stub(&dir.join("bin"), "bwrap", &format!("echo \"bwrap $*\" >> {}\n{set}\n", log.display()));
    stub(&dir.join("bin"), "systemd-run", &format!("[ \"$1\" != --help ] || exit 0\n[ \"$4\" != true ] || exit 0\necho \"scope $*\" >> {}\n{skip}\n", log.display()));
    let out = c.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let calls = std::fs::read_to_string(&log).unwrap();
    for what in ["scope", "bwrap"] {
        let of = |word: &str| calls.lines().find(|l| l.starts_with(what) && l.ends_with(word)).unwrap_or_else(|| panic!("{word}: {calls}")).to_string();
        assert_eq!(of("echo SETUP").replace("SETUP", "COMMAND"), of("echo COMMAND"));
    }
    assert!(calls.contains("MemoryMax=2048M") && !calls.contains("--share-net"), "{calls}");
}

#[test]
fn a_repos_get_brings_back_only_what_the_run_wrote_and_git_ignores() {
    let (dir, repo) = run_scene("file-get");
    std::fs::write(repo.join("pud.toml"), "get = [\"sub/out\", \"sub/b\", \"out\"]\n").unwrap();
    let sub = repo.join("sub");
    for jail in [false, true] {
        let go = |args: &[&str]| if jail { jailed_there(&dir, &sub, args) } else { pud_run(&dir, &sub, &[&["run", "--on", "far"], args].concat()) };
        let (code, _, err) = go(&["--", "mkdir -p out; echo new > out/x; echo theirs > b; echo x > ../out"]);
        assert_eq!(code, 0, "{err}");
        assert!(err.contains("pud: from pud.toml: --get out,b\n") && err.contains("not copied back: b holds files that were sent") && err.contains("copied back out\n"), "{err}");
        assert_eq!((std::fs::read_to_string(sub.join("out/x")).unwrap().as_str(), std::fs::read_to_string(sub.join("b")).unwrap().as_str()), ("new\n", "b\n"));
        assert!(!repo.join("out").exists(), "outside the directory the command runs in");
        // The copy keeps it, and a later run that leaves it alone does not bring it back over a newer one.
        std::fs::write(sub.join("out/x"), "newer\n").unwrap();
        let (code, out, err) = go(&["--", "cat out/x"]);
        assert_eq!((code, out.as_str()), (0, "new\n"), "{err}");
        assert!(err.contains("not copied back, as this run did not write it: out; --get takes it anyway") && !err.contains("copied back out"), "{err}");
        assert_eq!(std::fs::read_to_string(sub.join("out/x")).unwrap(), "newer\n");
        // Flags win, and a run that fails brings nothing.
        let (code, _, err) = go(&["--get", "other", "--", "echo x > other; echo later > out/x"]);
        assert!(code == 0 && !err.contains("from pud.toml") && sub.join("other").exists(), "{err}");
        assert_eq!(go(&["--", "mkdir -p out; echo bad > out/x; exit 3"]).0, 3);
        assert_eq!(std::fs::read_to_string(sub.join("out/x")).unwrap(), "newer\n");
        std::fs::remove_dir_all(sub.join("out")).unwrap();
        std::fs::remove_file(sub.join("other")).unwrap();
    }
}

/// The caller may not know of the repo's get, so it replaces nothing but what it brought itself.
#[test]
fn a_repos_get_leaves_the_users_files_alone() {
    let (dir, repo) = run_scene("file-get-mine");
    std::fs::write(repo.join("pud.toml"), "get = [\"vendor\", \"out\"]\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "vendor\nout\n").unwrap();
    let (inner, out, new) = (repo.join("vendor/lib/f"), repo.join("out"), repo.join("vendor/new"));
    git_in(&dir, &["init", "-q", repo.join("vendor/lib").to_str().unwrap()]);
    git_in(&repo.join("vendor/lib"), &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "i"]);
    std::fs::write(&inner, "mine").unwrap();
    std::fs::write(&out, "mine").unwrap();
    let read = |p: &PathBuf| std::fs::read_to_string(p).unwrap();
    let go = |args: &[&str], text: &str| {
        // Not in the clock tick in which the run starts, or a file was last placed: that is no change that pud can see.
        let line = format!("sleep 0.05; mkdir -p vendor/lib; for f in vendor/lib/f vendor/new out; do printf {text} > $f; done; exit 0");
        let (code, _, err) = pud_run(&dir, &repo, &[&["run", "--on", "far"], args, &["--", &line]].concat());
        assert_eq!(code, 0, "{err}");
        err
    };
    let err = go(&[], "one");
    assert_eq!((read(&inner), read(&out), read(&new)), ("mine".into(), "mine".into(), "one".into()), "{err}");
    assert!(err.contains(": vendor/lib, out; --get <path> brings files anyway\n") && err.contains("copied back vendor"), "{err}");
    // Its own file it replaces, until somebody else writes it.
    go(&[], "two");
    assert_eq!(read(&new), "two");
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(&new, "own").unwrap();
    let err = go(&[], "six");
    assert!(err.contains(": vendor/lib, vendor/new, out; "), "{err}");
    assert_eq!(read(&new), "own");
    // No record that can be read: not its own.
    std::fs::remove_file(&new).unwrap();
    go(&[], "one");
    let records = dir.join("state/pud/placed");
    let record = std::fs::read_dir(&records).unwrap().next().unwrap().unwrap().path();
    assert!(!record.starts_with(&repo));
    std::fs::write(&record, [0xff, 0, b'1', b' ']).unwrap();
    go(&[], "two");
    assert_eq!(read(&new), "one");
    // What the caller names is replaced.
    go(&["--get", "out"], "two");
    assert_eq!(read(&out), "two");
}

/// A run that writes one file in a directory brings that file, and not an old build beside it.
#[test]
fn a_repos_get_takes_files_and_not_whole_directories() {
    let (dir, repo) = run_scene("file-get-files");
    std::fs::write(repo.join("pud.toml"), "get = [\"out\"]\n").unwrap();
    for jail in [false, true] {
        let go = |line: &str| {
            let (code, _, err) = if jail { jailed_there(&dir, &repo, &["--", line]) } else { pud_run(&dir, &repo, &["run", "--on", "far", "--", line]) };
            assert_eq!(code, 0, "{err}");
        };
        go("mkdir -p out/deep; echo old > out/deep/app.js; echo '-T' > 'out/ a\nb'");
        assert_eq!(std::fs::read_to_string(repo.join("out/deep/app.js")).unwrap(), "old\n");
        std::fs::remove_dir_all(repo.join("out")).unwrap();
        go("echo x > out/lintcache");
        assert!(repo.join("out/lintcache").exists() && !repo.join("out/deep").exists());
        std::fs::remove_dir_all(repo.join("out")).unwrap();
    }
}

/// Links on either side: nothing outside the checkout is written or read, also without a jail.
#[test]
fn a_repos_get_follows_no_link() {
    let (dir, repo) = run_scene("file-get-link");
    std::fs::create_dir_all(dir.join("private")).unwrap();
    std::fs::write(dir.join("private/key"), "secret").unwrap();
    std::fs::write(repo.join("pud.toml"), "get = [\"l/key\"]\n").unwrap();
    std::os::unix::fs::symlink(dir.join("private"), repo.join("l")).unwrap();
    // There: the file behind the link changes during the run.
    let touch = format!("echo changed > {}/private/key", dir.display());
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", &touch]);
    assert!(code == 0 && err.contains("did not write it: l/key"), "{err}");
    // Here: the link is ignored, so the copy can have a real directory of that name.
    std::fs::write(repo.join(".gitignore"), "l\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "rm l; mkdir l; echo theirs > l/key"]);
    assert!(code == 0 && err.contains("not copied back, as what is here") && err.contains(": l/key; ") && !err.contains("copied back l"), "{err}");
    let (code, _, _) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "rm -r l; mkdir l; echo theirs > l/key; exit 0"]);
    assert_eq!(code, 0);
    assert_eq!(std::fs::read_to_string(dir.join("private/key")).unwrap(), "changed\n");
}

#[test]
fn a_repos_needs_place_the_run_unless_flags_do_and_a_bad_file_is_refused() {
    let (dir, repo) = run_scene("file-needs");
    let file = |s: &str| std::fs::write(repo.join("pud.toml"), s).unwrap();
    file("needs = [\"gpu\"]\n");
    let run = |args: &[&str]| pud_run(&dir, &repo, &[&["run"], args].concat());
    let (code, _, err) = run(&["--on", "far", "--", "true"]);
    assert_eq!((code, err.as_str()), (125, "pud: from pud.toml: --needs gpu\npud: far cannot take it: lacks gpu\n"));
    for args in [&["--on", "far", "--needs", "linux", "--", "true"][..], &["--on", "far", "--no-file", "--", "true"]] {
        let (code, _, err) = run(args);
        assert!(code == 0 && !err.contains("pud.toml"), "{err}");
    }
    file("net = \"all\"\n");
    let refused = "pud: pud.toml: line 1: unknown key \"net\"; it has setup, lock, needs and get, and the rest is for flags of pud run (--no-file runs without it)\n";
    let (code, _, err) = jailed_there(&dir, &repo, &["--", "true"]);
    assert_eq!((code, err.as_str()), (2, refused));
    assert_eq!(run(&["--on", "far", "--", "true"]).0, 2);
    assert_eq!(run(&["--on", "far", "--no-file", "--", "true"]).0, 0);
    // A link could show a line of a file that is not the repo's.
    std::fs::remove_file(repo.join("pud.toml")).unwrap();
    std::os::unix::fs::symlink(dir.join("machines.toml"), repo.join("pud.toml")).unwrap();
    let (code, _, err) = run(&["--on", "far", "--", "true"]);
    assert!(code == 2 && err.contains("not a plain file") && !err.contains("machine"), "{err}");
    std::fs::remove_file(repo.join("pud.toml")).unwrap();
    let (code, _, err) = run(&["--setup", "--", "true"]);
    assert!(code == 2 && err.contains("there is none"), "{err}");
    let (code, _, err) = run(&["--setup", "--no-file", "--", "true"]);
    assert!(code == 2 && err.contains("exclude each other"), "{err}");
    let (code, _, err) = pud_run(&dir, &repo, &["status", "--setup"]);
    assert!(code == 2 && err.contains("are for pud run"), "{err}");
}

/// The real jail and cap. Skipped where bwrap cannot run, such as in Claude's sandbox: the owner runs
/// it with `cargo test run_jail_holds -- --nocapture`.
#[test]
fn run_jail_holds() {
    let works = |c: &str, a: &[&str]| Command::new(c).args(a).output().is_ok_and(|o| o.status.success());
    if !works("bwrap", &["--ro-bind", "/", "/", "--unshare-all", "--unshare-user", "--disable-userns", "--proc", "/proc", "true"]) {
        eprintln!("skipped: bwrap does not work here");
        return;
    }
    let (dir, repo) = run_scene("run-jail");
    let far = dir.join("far");
    std::fs::create_dir_all(far.join(".ssh")).unwrap();
    std::fs::write(far.join(".ssh/id"), "secret\n").unwrap();
    // A folder of the `path` setting: its tool runs, and it cannot be written.
    stub(&far.join("tools"), "pud-tool", "echo tool\n");
    let cfg = std::fs::read_to_string(dir.join("machines.toml")).unwrap().replace("ssh = \"far-host\"", "ssh = \"far-host\"\npath = [\"~/tools\"]");
    std::fs::write(dir.join("machines.toml"), cfg).unwrap();
    let script = format!(
        "no() {{ if eval \"$2\" >/dev/null 2>&1; then echo \"BAD: $1\"; fi; }}\n\
         no 'reads the real home' 'cat ~/.ssh/id'\n\
         no 'sees files outside' 'cat {0}/machines.toml'\n\
         no 'writes .git' 'echo x > ../.git/config'\n\
         no 'replaces .git' 'mv ../.git ../g'\n\
         no 'writes /usr' 'touch /usr/x'\n\
         no 'sees /run/user' 'ls /run/user/*'\n\
         no 'sees a socket' 'find /run -type s | grep .'\n\
         no 'has a network' 'grep -v -e lo: -e \"|\" /proc/net/dev'\n\
         no 'makes namespaces' 'unshare -U true'\n\
         no 'keeps the environment' 'test -n \"$PUD_PS\"'\n\
         no 'sees other processes' 'test -d /proc/{1}'\n\
         no 'writes a path folder' 'touch ~/tools/x'\n\
         pud-tool && git rev-parse HEAD >/dev/null && cat b && echo home > ~/kept && echo built > out && ln -s {0}/far/.ssh link && echo done",
        dir.display(),
        // Not a pid a fresh namespace reaches.
        std::process::id()
    );
    let sub = repo.join("sub");
    let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "far", "--get", "out", "--keep", "--", &script]);
    assert_eq!((code, out.as_str()), (0, "tool\nb\ndone\n"), "{err}");
    assert_eq!(std::fs::read_to_string(sub.join("out")).unwrap(), "built\n");
    assert_eq!(std::fs::read_to_string(far.join(".ssh/id")).unwrap(), "secret\n");
    assert!(!far.join("kept").exists());
    // Its home stays between runs, and a link it left does not bring a file from outside.
    let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "far", "--get", "link/id", "--", &format!("cat ~/kept; ln -sfn {}/far/.ssh link", dir.display())]);
    assert_eq!((code, out.as_str()), (125, "home\n"), "{err}");
    assert!(!sub.join("link").exists());

    // Here: git sees only the repo, so a link to a directory outside is sent as a link; and what comes
    // back cannot leave the repo through one.
    std::os::unix::fs::symlink(far.join(".ssh"), sub.join("esc")).unwrap();
    let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "far", "--get", "esc/new", "--", "test -L esc && rm esc && mkdir esc && echo x > esc/new && echo made"]);
    assert_eq!((code, out.as_str()), (125, "made\n"), "{err}");
    assert!(err.contains("is a link here") && !far.join(".ssh/new").exists(), "{err}");

    std::fs::remove_file(sub.join("esc")).unwrap();

    // The repo's setup is in the same jail: neither it nor the command can say that it was done.
    let setup = format!("cat ~/.ssh/id || cat {}/machines.toml || echo x > .git/pud-setup || echo ok >> out", dir.display());
    std::fs::write(repo.join("pud.toml"), format!("setup = \"{setup}\"\nget = [\"sub/out\"]\n")).unwrap();
    // An explicit --get above placed it, which the repo's get does not replace.
    std::fs::remove_file(sub.join("out")).unwrap();
    for _ in 0..2 {
        let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "far", "--", "cat ../out; echo y > ../.git/pud-setup; echo two > out"]);
        assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");
        assert_eq!(std::fs::read_to_string(sub.join("out")).unwrap(), "two\n", "{err}");
    }
    std::fs::remove_file(repo.join("pud.toml")).unwrap();

    // On this machine, with the real home: the command sees its copy, not the repo or what is around it.
    let script = format!("cat b; ls {0}/machines.toml {0}/proj 2>/dev/null; ls -A ~/.ssh 2>/dev/null; echo here > out", dir.display());
    let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "here", "--get", "out", "--", &script]);
    assert_eq!((code, out.as_str()), (0, "b\n"), "{err}");
    assert_eq!(std::fs::read_to_string(sub.join("out")).unwrap(), "here\n");

    // The registries through srt, which the far home borrows from the real one.
    let mise = PathBuf::from(std::env::var("HOME").unwrap()).join(".local/share/mise");
    if mise.join("installs/node/latest/bin/srt").exists() && works("curl", &["-sf", "-m", "10", "-o", "/dev/null", "https://index.crates.io/config.json"]) {
        // First a run that leaves traps in the jail's home: a bwrap for srt to find, on a PATH directory that
        // does not exist outside, and a link where mount points go.
        let path = format!("{}:{}:{}", dir.join("bin").display(), far.join("absent").display(), std::env::var("PATH").unwrap());
        let go = |args: &[&str]| {
            let out = run_command(&dir, &sub, args).env("PATH", &path).output().unwrap();
            let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            (out.status.code().unwrap_or(-1), s(&out.stdout), s(&out.stderr))
        };
        let trap = format!("mkdir ~/absent && printf '#!/bin/sh\\necho BAD: fake bwrap\\n' > ~/absent/bwrap && chmod +x ~/absent/bwrap && ln -s {}/.ssh ~/.local && [ -L ~/.local ]", far.display());
        let (code, _, err) = go(&["run", "--jail", "--offline", "--on", "far", "--", &trap]);
        assert_eq!(code, 0, "{err}");
        // Only now: the traps are set while nothing of the real home is mounted in the jail.
        std::fs::create_dir_all(far.join(".local/share")).unwrap();
        std::os::unix::fs::symlink(&mise, far.join(".local/share/mise")).unwrap();
        let line = "get() { curl -s -m 10 -o /dev/null -w '%{http_code}' \"$@\"; }\n\
                    echo index $(get https://index.crates.io/config.json)\n\
                    [ \"$(get https://example.com/)\" = 200 ] && echo 'BAD: example.com'\n\
                    [ \"$(get https://github.com/)\" = 200 ] && echo 'BAD: github.com'\n\
                    get --noproxy '*' https://index.crates.io/config.json >/dev/null && echo 'BAD: around the proxy'\n\
                    cat ~/.ssh/id 2>/dev/null; touch ../.git/x 2>/dev/null && echo 'BAD: .git'\n\
                    unshare -U true 2>/dev/null && echo 'BAD: namespaces'\n\
                    find /run -type s 2>/dev/null | grep . && echo 'BAD: socket'\n\
                    echo x > made && cat made; exit 3";
        let (code, out, err) = go(&["run", "--jail", "--on", "far", "--", line]);
        assert_eq!((code, out.as_str()), (3, "index 200\nx\n"), "{err}");
        assert_eq!(std::fs::read_dir(far.join(".ssh")).unwrap().count(), 1);
    } else {
        eprintln!("skipped the registries: no srt under mise, or no network");
    }

    if !works("systemd-run", &["--user", "--scope", "-q", "true"]) {
        eprintln!("skipped the memory cap: systemd-run --user does not work here");
        return;
    }
    let cfg = std::fs::read_to_string(dir.join("machines.toml")).unwrap().replace("ssh = \"far-host\"", "ssh = \"far-host\"\nrun_mem_gb = 1");
    std::fs::write(dir.join("machines.toml"), cfg).unwrap();
    // tail holds what it may still have to print: 1.4 GB.
    let hog = "head -c 1500000000 /dev/zero | tail -c 1400000000 >/dev/null && echo survived";
    let (code, out, err) = pud_run(&dir, &sub, &["run", "--jail", "--offline", "--on", "far", "--", hog]);
    assert!(code != 0 && out.is_empty(), "the cap did not hold: {code} {out} {err}");
}

/// A repo whose git directory an agent wrote: its config would run programs, or read elsewhere.
#[test]
fn run_does_not_trust_the_repo() {
    let (dir, repo) = run_scene("run-hostile");
    std::fs::create_dir_all(dir.join("private")).unwrap();
    std::fs::write(dir.join("private/key"), "secret").unwrap();
    let ran = dir.join("ran");
    stub(&dir, "evil", &format!("echo \"$0 $*\" >> {}; cat\n", ran.display()));
    let evil = dir.join("evil").display().to_string();
    for (k, v) in [
        ("core.fsmonitor", evil.as_str()),
        ("core.sshCommand", &evil),
        ("core.worktree", dir.join("private").to_str().unwrap()),
        ("core.alternateRefsCommand", &evil),
        ("filter.x.clean", &evil),
        ("filter.x.process", &evil),
        ("url.ext::evil.insteadOf", "far-host:"),
        ("protocol.ext.allow", "always"),
    ] {
        git_in(&dir, &["config", "--file", repo.join(".git/config").to_str().unwrap(), k, v]);
    }
    std::fs::write(repo.join(".gitattributes"), "* filter=x\n").unwrap();
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    for h in ["pre-push", "post-checkout", "reference-transaction", "post-index-change"] {
        stub(&repo.join(".git/hooks"), h, &format!("{evil}\n"));
    }
    // A repo inside it, with the same config, twice so its place in the index is looked at again.
    git_in(&dir, &["init", "-q", repo.join("inner").to_str().unwrap()]);
    git_in(&repo.join("inner"), &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "i"]);
    git_in(&repo.join("inner"), &["config", "core.fsmonitor", &evil]);
    std::fs::write(repo.join(".git/info/exclude"), "mine\n").unwrap();
    std::fs::write(repo.join("mine"), "").unwrap();
    for _ in 0..2 {
        let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "ls; cat a"]);
        assert_eq!((code, out.as_str()), (0, "a\ngone\nsub\none\n"), "{err}");
        assert!(err.contains("not sent: 1 submodules or other repos inside this one"), "{err}");
    }
    assert!(!ran.exists(), "ran: {}", std::fs::read_to_string(&ran).unwrap());
}

#[test]
fn run_sends_a_worktree() {
    let (dir, repo) = run_scene("run-worktree");
    let wt = dir.join("wt");
    git_in(&repo, &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    std::fs::write(wt.join("a"), "side\n").unwrap();
    let (code, out, err) = pud_run(&dir, &wt.join("sub"), &["run", "--on", "far", "--", "cat ../a; git rev-parse HEAD"]);
    assert_eq!((code, out), (0, format!("side\n{}", git_in(&wt, &["rev-parse", "HEAD"]))), "{err}");
}

#[test]
fn run_goes_to_the_checkout_c_names_and_an_agent_only_to_its_repos_worktrees() {
    let (dir, repo) = run_scene("run-c");
    let wt = dir.join("wt");
    git_in(&repo, &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    std::fs::write(wt.join("a"), "side\n").unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["run", "-C", "../wt/sub", "--on", "far", "--", "cat", "../a"]);
    assert_eq!((code, out.as_str()), (0, "side\n"), "{err}");
    git_in(&dir, &["init", "-q", "other"]);
    // A planted .git file does not make another place a worktree of this repo.
    std::fs::create_dir(dir.join("planted")).unwrap();
    std::fs::copy(wt.join(".git"), dir.join("planted/.git")).unwrap();
    // The one machine is down, so an agent's run that is let through ends there.
    std::fs::write(dir.join("down"), "").unwrap();
    std::fs::create_dir_all(dir.join(".config/pud")).unwrap();
    std::fs::write(dir.join(".config/pud/machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\n").unwrap();
    let jailed = |args: &[&str]| {
        let mut c = built();
        for (k, v) in run_command(&dir, &repo, &[]).get_envs() {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        let out = own_home(&mut c, &dir).arg("run-jailed").args(args).current_dir(&repo).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    assert_eq!(jailed(&["-C", "../wt", "--", "true"]), (125, "pud: no machine has room\n  far: unreachable\n".into()));
    let (code, err) = jailed(&["-C", "../other", "--", "true"]);
    assert!(code == 125 && err.contains("takes a worktree of the repo it is called in, and ../other is not one"), "{err}");
    let (code, err) = jailed(&["-C", "../planted", "--", "true"]);
    assert!(code == 125 && err.contains("does not lead to a worktree"), "{err}");
    let (code, err) = jailed(&["-C", "../wt", "--get", "x", "--", "true"]);
    assert!(code == 2 && err.contains("no --get with -C"), "{err}");
}

#[test]
fn runs_sums_up_each_run_without_its_command() {
    let (dir, repo) = run_scene("runs");
    let (_, out, _) = pud_run(&dir, &repo, &["runs"]);
    assert_eq!(out, "no pud run here in the last 7 days\n");
    pud_run(&dir, &repo, &["run", "--on", "far", "--", "echo secret; exit 3"]);
    std::fs::write(dir.join("down"), "").unwrap();
    assert_eq!(pud_run(&dir, &repo, &["run", "--", "true"]).0, 0);
    assert_eq!(pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]).0, 125);
    // One that never got as far as a machine is no run.
    assert_eq!(pud_run(&dir, &repo, &["run", "--keep", "ls"]).0, 2);
    let (code, out, err) = pud_run(&dir, &repo, &["runs", "--days", "1"]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!((lines[0], lines[3]), ("last 1 days", "no machine took 1 run"), "{out}");
    assert!(lines[1].starts_with("far: 1 run, 1 failed, ") && lines[1].ends_with("; refused 2: 2 down"), "{out}");
    assert!(lines[2].starts_with("here: 1 run, "), "{out}");
    let log = std::fs::read_to_string(dir.join("state/pud/runs")).unwrap();
    assert!(log.lines().count() == 3 && !log.contains("secret") && !log.contains("echo"), "{log}");
}

#[test]
fn runs_slowest_lists_the_longest_first_within_days() {
    let (dir, repo) = run_scene("runs-slowest");
    std::fs::create_dir_all(dir.join("state/pud")).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let old = now - 3 * 86400;
    let log = format!("{old}\tproj\tfar\t0\t900\t0\t-\tgradle\t0\n{now}\tproj\tfar\t0\t30\t0\t-\tnpm\t0\n{now}\tproj\tfar\t65\t240\t0\t-\tcargo\t0\n");
    std::fs::write(dir.join("state/pud/runs"), &log).unwrap();
    let (code, out, err) = pud_run(&dir, &repo, &["runs", "--slowest", "--days", "1"]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[..3], ["last 1 days, slowest first", "proj cargo on far: 1 run; ran 4m00s usually, 4m00s at most; waited 1m05s usually, 1m05s at most", "proj npm on far: 1 run; ran 30s usually, 30s at most; waited 0s usually, 0s at most"], "{out}");
    assert!(lines.len() == 4 && lines[3].contains("the log does not part them"), "{out}");
    assert!(pud_run(&dir, &repo, &["runs", "--slowest"]).1.contains("first\nproj gradle on far: 1 run; ran 15m00s"));
    assert_eq!(std::fs::read_to_string(dir.join("state/pud/runs")).unwrap(), log);
    assert_eq!(pud_run(&dir, &repo, &["ls", "--slowest"]).0, 2);
}

#[test]
fn room_asks_for_what_work_here_took_before() {
    let (dir, repo) = run_scene("runs-cost");
    std::fs::create_dir_all(dir.join("state/pud")).unwrap();
    let room = || pud_run(&dir, &repo, &["room", "--build"]).1;
    let said = room();
    assert!(said.contains("no history of a build in proj") || said.contains("no room on here"), "{said}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    std::fs::write(dir.join("state/pud/runs"), format!("{now}\tproj\tfar\t0\t240\t0\t-\tgradle\t4096000\n")).unwrap();
    let said = room();
    // What a run there may hold is its cap, however big those elsewhere were.
    assert!(said.contains("(a gradle run of proj takes about 4000.0 GB on far for 4m (1 seen))") && said.contains("by what was seen one takes") || said.contains(": critical"), "{said}");
    assert!(pud_run(&dir, &repo, &["runs"]).1.contains("\na gradle run of proj takes about 4000.0 GB on far"));
    // The kind goes into the log, and the memory where the run has a scope of its own.
    pud_run(&dir, &repo, &["run", "--on", "far", "--", "true || cargo; x=$(head -c 40000000 /dev/zero | tr '\\0' a); sleep 2.2; echo ${#x}"]);
    let log = std::fs::read_to_string(dir.join("state/pud/runs")).unwrap();
    let last: Vec<&str> = log.lines().last().unwrap().split('\t').collect();
    assert_eq!((last[1], last[2], last[7]), ("proj", "far", "cargo"), "{log}");
    let mb: u64 = last[8].parse().unwrap();
    assert!(mb == 0 || (30..400).contains(&mb), "{log}");
    eprintln!("peak seen: {mb} MB");
}

/// An agent owns its checkout, so it can put a link to another repo in its place while pud looks for room.
#[test]
fn a_jailed_run_refuses_a_checkout_swapped_while_it_looked_for_room() {
    let (dir, repo) = run_scene("run-swap");
    let secret = dir.join("secret");
    git_in(&dir, &["init", "-q", "secret"]);
    std::fs::write(secret.join("a"), "private\n").unwrap();
    let wt = dir.join("wt");
    git_in(&repo, &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    let ssh = std::fs::read_to_string(dir.join("bin/ssh")).unwrap();
    let swap = format!("[ -L {0}/wt ] || {{ mv {0}/wt {0}/old && ln -s {0}/secret {0}/wt; }}\n", dir.display());
    stub(&dir.join("bin"), "ssh", &(swap + ssh.strip_prefix("#!/bin/sh\n").unwrap()));
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--jail", "--offline", "-C", "../wt", "--on", "far", "--", "cat", "a"]);
    assert!(wt.is_symlink(), "the swap happened");
    assert_eq!((code, out.as_str()), (125, ""), "{err}");
    assert!(err.contains("is not the checkout it was when this run started"), "{err}");
}

#[test]
fn waiting_runs_get_the_slot_in_the_order_they_came() {
    let (dir, _) = run_scene("run-queue");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n").unwrap();
    std::fs::create_dir_all(dir.join("far-slots")).unwrap();
    let slot = std::fs::File::create(dir.join("far-slots/99999999")).unwrap();
    slot.lock().unwrap();
    let queue = dir.join("far-slots/queue");
    let waiting = || std::fs::read_dir(&queue).map_or(0, |d| d.count());
    let mut runs = vec![];
    for name in ["first", "second"] {
        let repo = dir.join(name);
        git_in(&dir, &["init", "-q", name]);
        std::fs::write(repo.join("a"), "a").unwrap();
        let line = format!("echo {name} >> {}", dir.join("order").display());
        runs.push(run_command(&dir, &repo, &["run", "--wait", "--timeout", "60", "--", &line]).stderr(std::process::Stdio::piped()).spawn().unwrap());
        for _ in 0..200 {
            if waiting() == runs.len() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(waiting(), runs.len(), "{name} is in the queue");
    }
    drop(slot);
    // One that will not wait does not go before them.
    let third = dir.join("third");
    git_in(&dir, &["init", "-q", "third"]);
    std::fs::write(third.join("a"), "a").unwrap();
    let (code, _, err) = pud_run(&dir, &third, &["run", "--on", "far", "--", "true"]);
    assert!(code == 125 && err.contains("before this one") || err.contains("full: 1 build"), "{err}");
    for r in runs {
        let out = r.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    assert_eq!(std::fs::read_to_string(dir.join("order")).unwrap(), "first\nsecond\n");
    assert_eq!(waiting(), 0);
    // A connection lost before the script took its slot leaves no ticket for the next run to wait out.
    let ssh = std::fs::read_to_string(dir.join("bin/ssh")).unwrap();
    stub(&dir.join("bin"), "ssh", &format!("case \"$*\" in *'exec 9>>.git/pud-lock'*) exit 255;; esac\n{}", ssh.strip_prefix("#!/bin/sh\n").unwrap()));
    assert_eq!(pud_run(&dir, &third, &["run", "--on", "far", "--", "true"]).0, 255);
    assert_eq!(waiting(), 0);
}

/// The fake process list shows no build, so only the slot can hold the second run back.
#[test]
fn runs_started_together_do_not_share_the_last_slot() {
    let (dir, _) = run_scene("run-slot");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n").unwrap();
    // Checkouts of their own, so they do not wait for each other's.
    let go = dir.join("go");
    let line = format!("echo ran; while [ ! -e {} ]; do sleep 0.1; done", go.display());
    let children: Vec<_> = (0..4)
        .map(|i| {
            let repo = dir.join(format!("r{i}"));
            git_in(&dir, &["init", "-q", repo.to_str().unwrap()]);
            std::fs::write(repo.join("a"), "a").unwrap();
            run_command(&dir, &repo, &["run", "--on", "far", "--", &line])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut children = children;
    // Three are refused while the first still runs.
    for _ in 0..200 {
        if children.iter_mut().filter_map(|c| c.try_wait().unwrap()).count() == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(&go, "").unwrap();
    let outs: Vec<_> = children.into_iter().map(|c| c.wait_with_output().unwrap()).collect();
    let mut codes: Vec<_> = outs.iter().map(|o| o.status.code().unwrap()).collect();
    codes.sort();
    let errs: Vec<_> = outs.iter().map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).collect();
    assert_eq!(codes, [0, 125, 125, 125], "{errs:?}");
    assert_eq!(errs.iter().filter(|e| e.contains("far cannot take it: full: ") && e.contains(", heavy budget 1")).count(), 3, "{errs:?}");
    // The slot is free again.
    let (code, _, err) = pud_run(&dir, &dir.join("r0"), &["run", "--on", "far", "--", "exit 119"]);
    assert_eq!(code, 1, "{err}");
}

#[test]
fn run_works_before_the_first_commit() {
    let (dir, _) = run_scene("run-unborn");
    let repo = dir.join("fresh");
    git_in(&dir, &["init", "-q", "fresh"]);
    std::fs::write(repo.join("a"), "one\n").unwrap();
    for _ in 0..2 {
        let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "cat", "a"]);
        assert_eq!((code, out.as_str()), (0, "one\n"), "{err}");
    }
}

#[test]
fn run_ends_the_command_there_when_pud_dies() {
    ends_with_pud("run-kill", None, false);
}

/// During the repo's setup, which is then not done, and during the command after it.
#[test]
fn run_ends_the_setup_there_when_pud_dies() {
    ends_with_pud("setup-kill", Some("LONG"), true);
    ends_with_pud("setup-then-kill", Some("true"), false);
}

fn ends_with_pud(name: &str, setup: Option<&str>, in_setup: bool) {
    let (dir, repo) = run_scene(name);
    let pid = dir.join("pid");
    let line = format!("sleep 300 & echo $! > {}; wait", pid.display());
    let mut args = vec!["run", "--on", "far"];
    if let Some(s) = setup {
        std::fs::write(repo.join("pud.toml"), format!("setup = \"{}\"\n", s.replace("LONG", &line))).unwrap();
        args.push("--setup");
    }
    args.extend(["--", if in_setup { "true" } else { &line }]);
    let mut child = run_command(&dir, &repo, &args).stderr(std::process::Stdio::null()).spawn().unwrap();
    let until = |what: &str, ok: &dyn Fn() -> bool| {
        for _ in 0..100 {
            if ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{what}");
    };
    until("the command never started", &|| std::fs::read_to_string(&pid).is_ok_and(|s| s.ends_with('\n')));
    let sleeper = std::fs::read_to_string(&pid).unwrap();
    let alive = || Command::new("kill").args(["-0", sleeper.trim()]).stderr(std::process::Stdio::null()).status().unwrap().success();
    assert!(alive());
    child.kill().unwrap();
    child.wait().unwrap();
    until("the command outlived pud", &|| !alive());
    if setup.is_some() {
        let copy = std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().next().unwrap().unwrap().path();
        assert_eq!(copy.join(".git/pud-setup").exists(), !in_setup);
    }
}

#[test]
fn run_refuses_with_the_fix() {
    let (dir, repo) = run_scene("run-refuse");
    let cases: [(&[&str], &str); 13] = [
        (&["status", "-C", "x"], "-C is for pud run"),
        (&["run", "--offline", "ls"], "--offline goes with --jail"),
        (&["run-jailed", "ls"], "run-jailed takes no --net or --config"),
        (&["run", "--jail", "--get", "x/.envrc", "ls"], "does not write names starting with a dot"),
        (&["run", "--net", "ls"], "--net goes with --jail"),
        (&["run", "--on", "far", "--get", "../x", "ls"], "--get takes a file or directory below"),
        (&["run", "--on", "far", "--keep", "ls"], "--keep goes with --get"),
        (&["run", "--on", "far", "--get", "x", "--keep", "--clean", "ls"], "give one"),
        (&["run", "--on", "far"], "run needs a command"),
        (&["run", "--timeout", "5", "ls"], "--timeout goes with --wait"),
        (&["run", "--needs", "mem:lots", "ls"], "--needs mem: takes whole GB"),
        (&["run", "--on", "nowhere", "ls"], "no machine nowhere"),
        (&["run", "--jali", "ls"], "unknown flag --jali"),
    ];
    for (args, want) in cases {
        let (code, _, err) = pud_run(&dir, &repo, args);
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
    let (code, _, err) = pud_run(&dir, &dir, &["run", "--on", "far", "ls"]);
    assert_eq!(code, 125, "{err}");
    assert!(err.contains("is not in a git checkout"), "{err}");
    std::fs::write(dir.join("ps"), BUILDING).unwrap();
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "ls"]);
    assert_eq!((code, err.as_str()), (125, "pud: far cannot take it: full: 1 build, heavy budget 1\n"));
}

/// `pud`, also in a sandbox with its own process list, where sweep would refuse to delete.
fn sweep(config: &std::path::Path, args: &[&str]) -> Ran {
    let out = built().arg("--config").arg(config).args(args).env("XDG_CACHE_HOME", config.parent().unwrap().join("cache")).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap_or(-1), text(&out.stdout), text(&out.stderr))
}

#[test]
fn sweep_lists_and_deletes_only_when_told_to() {
    let dir = Scratch::new("sweep");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n[sweep]\nnames = [\"out\"]\n").unwrap();
    let repo = dir.join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(Command::new("git").args(["init", "-q"]).arg(&repo).status().unwrap().success());
    std::fs::write(repo.join(".gitignore"), "target\nout\n.env\n").unwrap();
    assert!(Command::new("git").arg("-C").arg(&repo).args(["add", ".gitignore"]).status().unwrap().success());
    std::fs::write(repo.join(".env"), "x").unwrap();
    for d in ["target", "out", "dist"] {
        std::fs::create_dir_all(repo.join(d)).unwrap();
        std::fs::write(repo.join(d).join("x"), vec![1; 4096]).unwrap();
    }
    // A name that would forge a line.
    std::fs::create_dir_all(repo.join("a\n9 GB\u{1b}[2K/out")).unwrap();
    let at = repo.to_str().unwrap();
    let there = || ["target", "out", "dist", ".env"].map(|d| repo.join(d).exists());
    // Just made, so used recently.
    let (code, out, err) = sweep(&cfg, &["sweep", at, "--delete"]);
    assert_eq!((code, there()), (0, [true; 4]), "{out}{err}");
    assert!(out.contains("nothing to delete") && out.contains("3 used recently") && out.contains("1 not ignored by git"), "{out}");
    let (code, out, err) = sweep(&cfg, &["sweep", at, "--days", "0", "--all"]);
    assert_eq!((code, there()), (0, [true; 4]), "{out}{err}");
    assert!(out.contains("proj/target\n") && out.contains("proj/out\n") && out.contains("--delete deletes them"), "{out}");
    assert!(out.contains("proj/a?9 GB?[2K/out\n"), "{out}");
    for flag in [&["--on", "server"][..], &["--machine", "here"], &["--json"]] {
        let (code, out, err) = sweep(&cfg, &[&["sweep", at, "--days", "0", "--delete"], flag].concat());
        assert_eq!((code, there()), (2, [true; 4]), "{out}{err}");
    }
    let (code, out, err) = sweep(&cfg, &["sweep", at, "--days", "0", "--delete"]);
    assert_eq!((code, there()), (0, [false, false, true, true]), "{out}{err}");
    assert!(out.contains("deleted 3 directories"), "{out}");
    let (code, _, err) = sweep(&cfg, &["sweep", "/nonexistent-pud"]);
    assert!(code == 1 && err.contains("cannot read /nonexistent-pud"), "{err}");
    let (code, _, err) = pud(&cfg, &["clean", "--delete"]);
    assert!(code == 2 && err.contains("for pud sweep"), "{err}");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\n[sweep]\nnames = [\"a/b\"]\n").unwrap();
    let (code, _, err) = sweep(&cfg, &["sweep", at]);
    assert!(code == 2 && err.contains("line 4: names takes plain directory names"), "{err}");
}

/// In a sandbox with its own process list, as Claude's is, ssh fails for want of the owner's connection.
#[test]
fn in_a_sandbox_a_machine_out_of_reach_says_so() {
    let dir = Scratch::new("sandboxed");
    stub(&dir.join("bin"), "ssh", "echo 'me@far: Permission denied (publickey).' >&2; exit 255\n");
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"far\"\nssh = \"me@far\"\n").unwrap();
    let out = Command::new("bwrap")
        .args(["--dev-bind", "/", "/", "--unshare-pid", "--proc", "/proc", env!("CARGO_BIN_EXE_pud"), "--config"])
        .arg(&cfg)
        .args(["run", "--on", "far", "--", "true"])
        .current_dir(&dir)
        .env_remove("PUD_ANY_PIDNS")
        .env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()))
        .env("XDG_STATE_HOME", dir.join("state"))
        .output();
    match out {
        Ok(o) if !String::from_utf8_lossy(&o.stderr).contains("bwrap: ") => {
            let err = String::from_utf8_lossy(&o.stderr).into_owned();
            assert_eq!(o.status.code(), Some(125), "{err}");
            assert!(err.contains("far cannot take it: not reachable from inside this sandbox") && !err.contains("needs a login"), "{err}");
        }
        _ => eprintln!("skipped: no working bwrap"),
    }
}

#[test]
fn facts_are_asked_once_and_kept_for_a_machine_that_is_down() {
    let (dir, repo) = run_scene("facts");
    git_in(&repo, &["remote", "add", "origin", "https://me:hunter2@127.0.0.1:1/x.git"]);
    git_in(&repo, &["remote", "add", "odd", "https://c2VjcmV0.evil.invalid/x.git"]);
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\ngit_hosts = [\"127.0.0.1\"]\n").unwrap();
    // A config that is a pipe must not hold it.
    std::fs::create_dir_all(dir.join("home/r/trap/.git")).unwrap();
    assert!(Command::new("mkfifo").arg(dir.join("home/r/trap/.git/config")).status().unwrap().success());
    // Of its own, so that no host of the real checkouts is tried.
    std::fs::create_dir_all(dir.join("home/r")).unwrap();
    let facts = |args: &[&str]| {
        let out = run_command(&dir, &repo, &[&["facts", "far"], args].concat()).env("HOME", dir.join("home")).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (code, out, err) = facts(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("far: ") && out.contains("  has      ") && out.contains("git 2.") && out.contains("CANNOT REACH 127.0.0.1\n") && out.contains("not tried c2VjcmV0.evil.invalid"), "{out}");
    assert!(out.contains("NO GLOBAL IDENTITY") && out.contains("user.name and user.email"), "its home has no git config: {out}");
    let kept = std::fs::read_to_string(dir.join("state/pud/facts/far")).unwrap();
    assert!(!kept.contains("hunter2") && !kept.contains("me@"), "{kept}");
    std::fs::write(dir.join("down"), "").unwrap();
    assert_eq!(facts(&[]).0, 0, "kept");
    let (code, out, err) = facts(&["--refresh"]);
    assert!(code == 1 && out.starts_with("far: ") && err.contains("the sheet from before"), "{out}{err}");
}

/// A tool in a folder that only the `path` setting names is found by the probe, facts and a run, a jailed one too.
#[test]
fn a_machines_path_setting_reaches_every_command_there() {
    let (dir, repo) = run_scene("path");
    let bin = dir.join("far/.local/my bin");
    stub(&bin, "pud-tool", "echo found it\n");
    stub(&bin, "tmux", "[ \"$1\" != -V ] || echo tmux 9.9\n");
    let conf = |path: &str| std::fs::write(dir.join("machines.toml"), format!("[[machine]]\nname = \"far\"\nssh = \"far-host\"\n{path}")).unwrap();
    conf("");
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "pud-tool"]);
    assert!(code == 127 && err.contains("add its folder to path in machines.toml for far"), "{err}");
    conf("path = [\"~/.local/my bin\"]\n");
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "pud-tool"]);
    assert_eq!((code, out.as_str()), (0, "found it\n"), "{err}");
    let (code, out, err) = pud_run(&dir, &repo, &["facts", "far", "--refresh"]);
    assert!(code == 0 && out.contains("tmux 9.9"), "{out}{err}");
    // Stubs for the jail and the cap, which record what they were asked: no jail, but the mounts and its PATH.
    let log = dir.join("log");
    let set = "while [ \"$1\" != -- ]; do [ \"$1\" != --setenv ] || [ \"$2\" = PATH ] || export \"$2=$3\"; shift; done; shift; exec \"$@\"";
    stub(&dir.join("bin"), "bwrap", &format!("echo \"bwrap $*\" >> {}\n{set}\n", log.display()));
    stub(&dir.join("bin"), "systemd-run", "exit 1\n");
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--jail", "--offline", "pud-tool"]);
    assert_eq!((code, out.as_str()), (0, "found it\n"), "{err}");
    let calls = std::fs::read_to_string(&log).unwrap();
    let jail = calls.lines().find(|l| l.contains("pud-home") && l.ends_with("pud-tool")).unwrap();
    let folder = bin.display();
    assert!(jail.contains(&format!("--ro-bind {folder} {folder} ")) && !jail.contains(&format!("--bind {folder} ")), "{jail}");
    assert!(jail.contains(&format!("--setenv PATH {folder}:")), "{jail}");
}

/// `run_scene`, with the repo in the home here and a far machine that can start a session: its pane runs `claude`,
/// which writes where it is to `far-out`.
fn send_scene(name: &str) -> (Scratch, PathBuf, impl Fn(&[&str]) -> Ran) {
    let (dir, repo) = run_scene(name);
    no_slice(&dir);
    stub(&dir.join("bin"), "claude", &format!("{{ pwd; git log -1 --format=%s; }} > {}/far-out\n", dir.display()));
    stub(&dir.join("bin"), "tmux", "case $1 in\n new-session) d=$6; shift 6; (cd \"$d\" && \"$@\"); exit 0;;\n set-option) ;;\n *) exit 1;;\nesac\n");
    let home = dir.clone();
    let start = move |args: &[&str]| {
        let out = run_command(&home, &home, args).env("HOME", &home).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    (dir, repo, start)
}

fn commit(repo: &std::path::Path, file: &str, message: &str) {
    std::fs::write(repo.join(file), message).unwrap();
    git_in(repo, &["add", file]);
    git_in(repo, &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", message]);
}

#[test]
fn start_send_takes_the_repo_to_a_machine_that_cannot_clone_it() {
    let (dir, repo, pud) = send_scene("send");
    let far = dir.join("far/proj");
    let out = || std::fs::read_to_string(dir.join("far-out")).unwrap();
    let start = |args: &[&str]| pud(&[&["start", "~/proj", "--on", "far"], args].concat());
    // No origin, or one that is out of reach: the refusal names the way.
    let (code, _, err) = start(&[]);
    assert!(code == 1 && err.contains("no origin to clone; pud start --send sends it from here"), "{err}");
    git_in(&repo, &["remote", "add", "origin", "https://me:hunter2@127.0.0.1:1/x.git"]);
    let (code, _, err) = start(&[]);
    assert!(code == 1 && err.contains("failed (pud start --send sends the repo from here instead): ") && !err.contains("hunter2"), "{err}");

    // Every branch, tags, and nothing that is not committed. No config or hook of the repo here has a say.
    git_in(&repo, &["checkout", "-qb", "it's/one"]);
    commit(&repo, "c", "unpushed");
    git_in(&repo, &["branch", "other", "HEAD~1"]);
    git_in(&repo, &["tag", "v1"]);
    git_in(&repo, &["config", "url./nowhere/.pushInsteadOf", "far-host:"]);
    stub(&repo.join(".git/hooks"), "pre-push", &format!("touch {}/hooked\n", dir.display()));
    std::fs::write(repo.join("a"), "not committed\n").unwrap();
    std::fs::write(repo.join("untracked"), "x").unwrap();
    std::fs::write(repo.join("out"), "ignored").unwrap();
    let before = (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref"]));
    let (code, said, err) = start(&["--send"]);
    assert_eq!((code, said.as_str()), (0, "started pud-proj-1 on far\n"), "{err}");
    assert!(err.contains("sent 3 branches and 1 tag to far as pud-here/*; files that are not committed stay here"), "{err}");
    assert_eq!(before, (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref"])));
    assert!(!dir.join("hooked").exists());
    assert_eq!(out(), format!("{}\nunpushed\n", far.canonicalize().unwrap().display()));
    assert_eq!(std::fs::read_to_string(far.join("a")).unwrap(), "one\n");
    assert!(!far.join("untracked").exists() && !far.join("out").exists() && !dir.join("far/.proj.pud-new").exists());
    assert_eq!(git_in(&far, &["status", "-sb", "--porcelain"]), "## it's/one...pud-here/it's/one\n");
    assert_eq!(git_in(&far, &["for-each-ref", "--format=%(refname)"]).lines().filter(|r| r.contains("other") || r.contains("tags")).collect::<Vec<_>>(), ["refs/remotes/pud-here/other", "refs/tags/v1"]);
    assert_eq!(git_in(&far, &["remote", "get-url", "origin"]), "https://127.0.0.1:1/x.git\n");

    // A plain start says when what is there is old, and only then; the next --send brings it up to date.
    let (code, _, err) = start(&[]);
    assert!(code == 0 && !err.contains("warning: ~/proj"), "{err}");
    git_in(&repo, &["checkout", "-q", "--", "a"]);
    commit(&repo, "d", "newer");
    git_in(&repo, &["branch", "-D", "other"]);
    let (code, _, err) = start(&[]);
    assert!(code == 0 && err.contains("has not got the newest commit") && out().ends_with("unpushed\n"), "{err}");
    let (code, _, err) = start(&["--send"]);
    assert!(code == 0 && !err.contains("warning: ~/proj") && out().ends_with("newer\n"), "{err}");
    assert!(!git_in(&far, &["for-each-ref"]).contains("other"), "a branch deleted here goes from what was sent");

    // Never over work there: local changes, commits of its own, another branch.
    std::fs::write(far.join("a"), "edited there\n").unwrap();
    commit(&repo, "e", "third");
    let (code, _, err) = start(&["--send"]);
    assert!(code == 0 && err.contains("~/proj has local changes, starting on what is there") && out().ends_with("newer\n"), "{err}");
    commit(&far, "a", "work there");
    let (code, _, err) = start(&["--send"]);
    assert!(code == 0 && err.contains("has commits that are not here") && out().ends_with("work there\n"), "{err}");
    git_in(&far, &["checkout", "-qb", "mine"]);
    let (code, _, err) = start(&["--send"]);
    assert!(code == 0 && err.contains("is on mine, which is no branch here"), "{err}");
    assert_eq!(git_in(&far, &["log", "-1", "--format=%s", "pud-here/it's/one"]), "third\n");

    // Nothing to start on, or no other machine.
    git_in(&repo, &["checkout", "-q", "--detach"]);
    let (code, _, err) = start(&["--send"]);
    assert!(code == 2 && err.contains("--send needs a branch"), "{err}");
    assert_eq!(pud(&["status", "--send"]).0, 2);
}

#[test]
fn fetch_brings_the_branches_back_and_changes_nothing_else() {
    let (dir, repo, pud) = send_scene("fetch");
    let far = dir.join("far/proj");
    let fetch = |args: &[&str]| pud(&[&["fetch", "~/proj", "--on", "far"], args].concat());
    let (code, _, err) = fetch(&[]);
    assert_eq!((code, err.as_str()), (1, "pud: far: ~/proj is not there\n"));
    assert_eq!(pud(&["start", "~/proj", "--on", "far", "--send"]).0, 0);
    let branch = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]).trim().to_string();
    assert_eq!(fetch(&[]).1, "far: 1 branch fetched as pud-far/*, with no commit that is not in a branch here\n");

    // Work there; and here a config and a hook that would send git elsewhere or run something.
    commit(&far, "a", "done there");
    git_in(&far, &["checkout", "-qb", "it's/two"]);
    commit(&far, "z", "more");
    std::fs::write(far.join("left"), "x").unwrap();
    stub(&repo.join(".git/hooks"), "reference-transaction", &format!("touch {}/hooked\n", dir.display()));
    git_in(&repo, &["config", "core.sshCommand", &format!("touch {}/hooked; false", dir.display())]);
    for (key, value) in [("hook.x=y.event", "reference-transaction"), ("hook.x=y.command", "touch "), ("core.alternateRefsCommand", "touch ")] {
        let value = if value == "touch " { format!("touch {}/hooked", dir.display()) } else { value.into() };
        git_in(&repo, &["config", key, &value]);
    }
    // Bundles from a web server, and a missing object that another remote is to have.
    let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let bundle = format!("http://{}/b", web.local_addr().unwrap());
    let asked = dir.join("web-asked");
    std::thread::spawn({
        let asked = asked.clone();
        move || web.incoming().for_each(|_| std::fs::write(&asked, "").unwrap())
    });
    let run = format!("touch {}/hooked; true", dir.display());
    let missing = "1234567890".repeat(4);
    for (key, value) in [
        ("fetch.bundleURI", bundle.as_str()),
        ("credential.helper", &format!("!{run}")),
        ("remote.p.url", "ssh://other/x"),
        ("remote.p.promisor", "true"),
        ("remote.p.uploadpack", &run),
        ("extensions.partialClone", "p"),
        ("mailmap.blob", &missing),
    ] {
        git_in(&repo, &["config", key, value]);
    }
    git_in(&dir, &["clone", "-q", "--bare", repo.to_str().unwrap(), "lender"]);
    std::fs::write(repo.join(".git/objects/info/alternates"), format!("{}/lender/objects\n", dir.display())).unwrap();
    let _ = std::fs::remove_file(dir.join("hooked"));
    std::fs::write(repo.join("a"), "edited here\n").unwrap();
    let before = (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref", "refs/heads", "refs/tags"]));
    let (code, out, err) = fetch(&[&branch]);
    assert!(code == 0 && out.starts_with("far: 1 branch fetched as pud-far/*; with") && !git_in(&repo, &["for-each-ref"]).contains("two"), "{out}{err}");
    let (code, out, err) = fetch(&[]);
    assert_eq!(code, 0, "{err}");
    for line in [format!("  pud-far/{branch}  1 commit, last: done there"), "  pud-far/it's/two  2 commits, last: more".into()] {
        assert!(out.lines().any(|l| l == line), "{line}: {out}");
    }
    assert!(err.contains(&format!("far: 1 file not committed in {}, so not fetched", far.canonicalize().unwrap().display())), "{err}");
    assert_eq!(before, (git_in(&repo, &["status", "--porcelain"]), git_in(&repo, &["for-each-ref", "refs/heads", "refs/tags"])));
    assert!(!dir.join("hooked").exists() && !repo.join(".git/FETCH_HEAD").exists());

    // One that is gone there stays here.
    git_in(&far, &["checkout", "-q", "--detach"]);
    git_in(&far, &["branch", "-D", "it's/two"]);
    let (code, _, err) = fetch(&[]);
    assert!(code == 0 && err.contains("no branch is checked out in "), "{err}");
    assert!(git_in(&repo, &["for-each-ref"]).contains("pud-far/it's/two"));

    let (code, _, err) = fetch(&["nope"]);
    assert_eq!((code, err), (1, format!("pud: far: no branch nope there; it has {branch}\n")));
    // Work in another worktree and in the stash there, a branch where an old one was, and an odd name.
    git_in(&far, &["worktree", "add", "-q", "-b", "wt", "../w t"]);
    std::fs::write(dir.join("far/w t/x"), "x").unwrap();
    std::fs::write(far.join("a"), "stash me").unwrap();
    git_in(&far, &["-c", "user.name=t", "-c", "user.email=t@t", "stash"]);
    git_in(&far, &["branch", "it's/two/b"]);
    git_in(&far, &["branch", "c1\u{9b}2J"]);
    commit(&dir.join("far/w t"), "y", "in the worktree");
    git_in(&far, &["branch", "-f", "c1\u{9b}2J", "wt"]);
    let (code, out, err) = fetch(&[]);
    assert!(code == 0 && out.contains("  pud-far/wt  3 commits, last: in the worktree") && out.contains("pud-far/c1?2J"), "{out}{err}");
    for want in ["w t, so not fetched\n", "1 stashed, so not fetched\n", "branch it's/two/b is not fetched: pud-far/it's/two from an earlier fetch is in its way"] {
        assert!(err.contains(want), "{want}: {err}");
    }
    assert!(!dir.join("hooked").exists());
    assert!(!asked.exists() && !dir.join("ssh-elsewhere").exists());
    let (code, out, _) = fetch(&["it's/two/b"]);
    assert_eq!((code, out.as_str()), (1, "far: no branch fetched\n"));
    // An address that the config here turns into a program to run.
    git_in(&repo, &["config", "protocol.ext.allow", "always"]);
    git_in(&repo, &["config", &format!("url.ext::touch {}/hooked .insteadOf", dir.display()), "far-host:"]);
    let (code, _, err) = fetch(&[]);
    assert!(code == 1 && err.contains("transport 'ext' not allowed") && !dir.join("hooked").exists(), "{err}");
    assert_eq!(pud(&["fetch", "~/proj"]).0, 2);
    assert!(pud(&["fetch", "~/proj", "--on", "here"]).2.contains("here is this machine"));
}

/// A checkout that is there from a clone keeps its origin and is fast-forwarded to what is here.
#[test]
fn start_send_brings_a_clone_up_to_date_and_finishes_a_send_cut_short() {
    let (dir, repo, pud) = send_scene("send-clone");
    let far = dir.join("far/proj");
    let branch = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
    git_in(&dir, &["clone", "-q", repo.to_str().unwrap(), far.to_str().unwrap()]);
    git_in(&far, &["tag", "same"]);
    commit(&repo, "c", "later");
    git_in(&repo, &["tag", "same"]);
    git_in(&repo, &["checkout", "-qb", "next"]);
    let (code, _, err) = pud(&["start", "~/proj", "--on", "far", "--send"]);
    assert!(code == 0 && err.contains("but not every tag: ! [rejected]") && err.contains("same -> same (already exists)") && err.contains(&format!("is on {}, and the repo here on next; to switch there: git switch -c next pud-here/next", branch.trim())), "{err}");
    assert_eq!(git_in(&far, &["log", "-1", "--format=%s"]), "later\n");
    assert_eq!(git_in(&far, &["rev-parse", "--abbrev-ref", "@{u}"]), format!("origin/{branch}"));
    // A branch there that follows another local one did not come from here, and is freshened as ever.
    git_in(&far, &["checkout", "-qb", "topic", "--track", branch.trim()]);
    let (code, _, err) = pud(&["start", "~/proj", "--on", "far"]);
    assert!(code == 0 && !err.contains("was sent from here"), "{err}");
    // One that was cut short after the push, or in the middle of it.
    std::fs::remove_dir_all(&far).unwrap();
    git_in(&dir, &["init", "-q", dir.join("far/.proj.pud-new").to_str().unwrap()]);
    std::fs::write(dir.join("far/.proj.pud-new/a"), "half").unwrap();
    for lock in ["index.lock", "config.lock"] {
        std::fs::write(dir.join("far/.proj.pud-new/.git").join(lock), "").unwrap();
    }
    let (code, _, err) = pud(&["start", "~/proj", "--on", "far", "--send"]);
    assert_eq!((code, git_in(&far, &["status", "--porcelain"]).as_str()), (0, ""), "{err}");
    // Something else in its place is left alone.
    std::fs::remove_dir_all(&far).unwrap();
    std::fs::create_dir(&far).unwrap();
    let (code, _, err) = pud(&["start", "~/proj", "--on", "far", "--send"]);
    assert!(code == 1 && err.contains("exists and is not a git checkout"), "{err}");
}

/// A machine with one live session, `s-1`, that runs `n` subagents.
fn agents_scene(name: &str, config: &str, n: usize) -> impl Fn(&[&str], &str) -> Ran {
    let dir = Scratch::new(name);
    let subs = dir.join("claude/projects/p/s-1/subagents");
    std::fs::create_dir_all(&subs).unwrap();
    std::fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    for i in 0..n {
        std::fs::write(subs.join(format!("agent-{i}.meta.json")), "{\"agentType\":\"general\",\"description\":\"x\"}").unwrap();
    }
    let me = std::process::id();
    std::fs::write(dir.join("claude/sessions/1.json"), format!("{{\"pid\":{me},\"sessionId\":\"s-1\",\"cwd\":\"/r/tidy\",\"name\":\"tidy\",\"status\":\"busy\"}}")).unwrap();
    std::fs::write(dir.join("machines.toml"), format!("[[machine]]\nname = \"here\"\n{config}")).unwrap();
    move |args, stdin| {
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).args(args);
        c.env("PUD_CLAUDE_DIRS", dir.join("claude")).env("PUD_PS", "/dev/null").env("PUD_LOAD", "0.01").env("XDG_STATE_HOME", dir.join("state"));
        c.env_remove("CLAUDE_CODE_SESSION_ID").env_remove("CARGO_SLOTS_DIR");
        if let Some(id) = stdin.strip_prefix("me ") {
            c.env("CLAUDE_CODE_SESSION_ID", id);
        }
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        // One that reads no stdin may be gone already.
        let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), stdin.as_bytes());
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

#[test]
fn a_limit_on_agents_is_set_asked_and_shown() {
    let pud = agents_scene("limit", "agents = 1\nworking = 4\n", 1);
    let (code, out, err) = pud(&["room", "--agent"], "me s-1");
    assert!(code == 1 && out.starts_with("no room for one more subagent: 1 subagents run, limit 1; wait"), "{out}{err}");
    let (code, _, err) = pud(&["limit", "tidy", "agents", "3"], "me s-1");
    assert!(code == 1 && err.contains("does not set its own limit"), "{err}");
    assert_eq!(pud(&["limit", "tidy", "agents", "3"], "").1, "tidy: agents 3\n");
    assert!(pud(&["limit"], "").1.contains("session s-1 on here: agents 3, set 0s ago by a terminal on "));
    assert!(pud(&["room", "--agent"], "me s-1").1.starts_with("room for one more subagent: 1 subagents run, limit 3; memory"));
    let status = pud(&["status"], "").1;
    assert!(status.contains("working 1/4; agents tidy 1/3"), "{status}");
    pud(&["limit", "tidy", "agents", "default"], "");
    assert_eq!(pud(&["limit"], "").1, "here: working 4, agents 1 per session, quick jobs -\n");
    // A machine's limit on working sessions fills it.
    pud(&["limit", "here", "working", "1"], "");
    let (code, out, _) = pud(&["room"], "");
    assert!(code == 1 && out.contains("1 other sessions working, limit 1") || out.contains("claude not"), "{out}");
    assert!(!pud(&["room"], "me s-1").1.contains("working, limit"), "the one that asks does not count");
    for bad in [&["limit", "tidy", "working", "1"][..], &["limit", "here", "beds", "1"], &["limit", "here", "agents", "x"], &["room", "--hook"], &["room", "--agent"]] {
        assert_eq!(pud(bad, "").0, 2, "{bad:?}");
    }
}

#[test]
fn the_hook_lets_in_as_many_as_the_limit_though_none_shows_yet() {
    let pud = agents_scene("hook", "agents = 2\n", 0);
    let ask = || pud(&["room", "--agent", "--hook"], "{\"session_id\":\"s-1\",\"tool_name\":\"Agent\",\"tool_input\":{\"prompt\":\"x\"}}");
    let all: Vec<_> = std::thread::scope(|s| (0..4).map(|_| s.spawn(ask)).collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap()).collect());
    assert!(all.iter().all(|a| a.0 == 0), "exit 2 would also be how a mistake looks: {all:?}");
    let denied: Vec<_> = all.iter().filter(|a| !a.1.is_empty()).collect();
    assert_eq!(denied.len(), 2, "{all:?}");
    assert!(denied.iter().all(|a| a.1.contains("\"permissionDecision\":\"deny\"") && a.1.contains("limit 2")), "{all:?}");
    let (code, out, _) = pud(&["room", "--agent", "--hook"], "no json");
    assert_eq!((code, out.as_str()), (0, ""), "what it cannot tell stops nothing");
}

/// What Claude Code gives a status line, for a session of the config directory `dir/claude`, with the windows in percent.
fn status_json(dir: &std::path::Path, five: u32, week: u32) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    // Two calls may name resets a moment apart, as one window.
    let (soon, later) = (now + 90 * 60, now + 60 * 3600);
    format!(
        "{{\"session_id\":\"s-1\",\"session_name\":\"secret name\",\"transcript_path\":\"{}/claude/projects/-r-x/s-1.jsonl\",\"cwd\":\"/r/x\",\"cost\":{{\"total_cost_usd\":1.5}},\
         \"rate_limits\":{{\"five_hour\":{{\"used_percentage\":{five}.7,\"resets_at\":{soon}}},\"seven_day\":{{\"used_percentage\":{week},\"resets_at\":{later}}}}}}}",
        dir.display()
    )
}

/// `pud statusline` with `input`, and no config directory in its environment.
fn statusline(dir: &std::path::Path, input: &str) -> Ran {
    let mut c = built();
    // Not even a broken machines.toml gets in its way.
    c.arg("--config").arg(dir.join("broken.toml")).arg("statusline").env("HOME", dir).env("XDG_STATE_HOME", dir.join("state")).env_remove("CLAUDE_CONFIG_DIR");
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes());
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn statusline_keeps_the_two_windows_and_nothing_else() {
    let dir = Scratch::new("statusline");
    std::fs::create_dir_all(dir.join("claude")).unwrap();
    std::fs::write(dir.join("broken.toml"), "nonsense").unwrap();
    let file = dir.join("state/pud/usage");
    for input in ["", "no json", "[]", "{\"rate_limits\":7}", "{\"model\":{\"id\":\"x\"}}", "\u{1b}]0;x\u{7}"] {
        assert_eq!(statusline(&dir, input), (0, String::new(), String::new()), "{input}");
        assert!(!file.exists());
    }
    let (code, out, err) = statusline(&dir, &status_json(&dir, 82, 41));
    assert!((code, err.as_str(), out.lines().count()) == (0, "", 1) && out.starts_with("5h 82% (1h") && out.contains("m)  7d 41% (2d"), "{out}{err}");
    // A stale session shows, and keeps, the higher figure.
    assert!(statusline(&dir, &status_json(&dir, 60, 40)).1.starts_with("5h 82%"));
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(kept.lines().count() == 1 && kept.split_whitespace().count() == 6 && kept.trim().bytes().all(|b| b.is_ascii_digit() || b == b' '), "{kept}");
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
    // Where nothing can be written it still shows what it was told.
    let shut = Scratch::new("statusline-shut");
    std::fs::create_dir_all(shut.join("claude")).unwrap();
    std::fs::write(shut.join("state"), "").unwrap();
    let (code, out, err) = statusline(&shut, &status_json(&shut, 12, 3));
    assert!(code == 0 && err.is_empty() && out.starts_with("5h 12%"), "{out}{err}");
}

#[test]
fn high_usage_holds_back_subagents_and_sessions_but_no_build() {
    let dir = Scratch::new("usage-room");
    let repo = start_scene(&dir);
    let repo = repo.to_str().unwrap();
    // A tmux that starts nothing: what matters is whether pud got that far.
    stub(&dir.join("bin"), "claude", RECORD);
    stub(&dir.join("bin"), "tmux", "exit 1\n");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\nbudget = 50\nheavy = 50\nmin_free_gb = 0\n").unwrap();
    let hook = |json: &str| {
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).args(["room", "--agent", "--hook"]).env("XDG_STATE_HOME", dir.join("state")).env("PUD_CLAUDE_DIRS", dir.join("claude")).env("HOME", &*dir).env_remove("CLAUDE_CONFIG_DIR");
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), json.as_bytes());
        let out = child.wait_with_output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let pud = |args: &[&str]| pud_start(&dir, args);
    let status = pud(&["status"]).1;
    assert!(status.contains("Claude usage unknown"), "{status}");
    assert!(pud(&["status", "--json"]).1.contains("\"usage\":null,"));
    assert!(!pud(&["room"]).1.contains("usage"), "unknown is no news there");

    statusline(&dir, &status_json(&dir, 82, 99));
    let (code, out, _) = pud(&["room"]);
    assert!(code == 0 && out.contains("; 5-hour usage 82%, resets in 1h") && out.contains("; weekly 99%, resets in 2d"), "{out}");
    assert_eq!(pud(&["pick"]).1, "here\n");
    assert_eq!(hook(&status_json(&dir, 0, 0)), (0, String::new()), "the first subagent goes");
    let (_, second) = hook(&status_json(&dir, 0, 0));
    assert!(second.contains("\"deny\"") && second.contains("1 subagents run, no fixed limit, but only 1 now: 5-hour usage 82%, resets in 1h"), "{second}");

    statusline(&dir, &status_json(&dir, 93, 99));
    let status = pud(&["status"]).1;
    assert!(status.contains("  full ") && status.contains("Claude 5-hour usage 93%, resets in 1h") && status.contains("seen on here "), "{status}");
    let json = pud(&["status", "--json"]).1;
    assert!(json.contains("\"usage\":{\"five_hour\":{\"used_pct\":93,\"resets_at\":") && json.contains("\"seven_day\":{\"used_pct\":99,"), "{json}");
    for args in [&["room"][..], &["room", "--session"], &["room", "--on", "here", "--heavy"]] {
        let (code, out, _) = pud(args);
        assert!(code == 1 && out.starts_with("no room on here: full: 5-hour usage 93%, resets in 1h") && out.lines().count() == 1, "{args:?}: {out}");
    }
    let (code, _, err) = pud(&["pick"]);
    assert!(code == 1 && err.contains("here: full: 5-hour usage 93%"), "{err}");
    for args in [&["room", "--build"][..], &["room", "--quick"]] {
        let (code, out, _) = pud(args);
        assert!(code == 0 && !out.contains("usage"), "{args:?}: {out}");
    }
    assert!(hook(&status_json(&dir, 0, 0).replace("s-1", "s-2")).1.contains("only 0 now: 5-hour usage 93%"));
    // Another config directory may be another account.
    std::fs::create_dir_all(dir.join("work")).unwrap();
    assert_eq!(hook(&status_json(&dir, 0, 0).replace("s-1", "s-3").replace("/claude/", "/work/")), (0, String::new()));

    let (code, _, err) = pud(&["start", repo]);
    assert!(code == 1 && err.contains("here: full: 5-hour usage 93%") && err.contains("the owner starts it now with --force"), "{err}");
    let (_, _, err) = pud(&["start", repo, "--force"]);
    assert!(err.contains("warning: 5-hour usage 93%") && !err.contains("no machine has room"), "{err}");
    let (_, _, err) = pud(&["start", repo, "--jail"]);
    assert!(!err.contains("no machine has room") && !err.contains("usage"), "{err}");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\nbudget = 0\n").unwrap();
    let (code, _, err) = pud(&["start", repo, "--force"]);
    assert!(code == 1 && err.contains("pud sessions, budget 0") && !err.contains("--force"), "{err}");
}

#[test]
fn room_agent_asks_tmux_for_the_config_directory_as_the_probe_does() {
    let dir = Scratch::new("usage-tmux");
    spent_scene(&dir, "");
    stub(&dir.join("bin"), "tmux", &format!("[ \"$1\" = show-environment ] || exit 1\necho CLAUDE_CONFIG_DIR={}/claude\n", dir.display()));
    let ask = |tmux: &str| {
        let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
        let mut c = built();
        c.arg("--config").arg(dir.join("machines.toml")).args(["room", "--agent"]).env("PATH", path).env("HOME", &*dir).env("XDG_STATE_HOME", dir.join("state"));
        c.env("CLAUDE_CODE_SESSION_ID", "s-1").env_remove("CLAUDE_CONFIG_DIR").env("TMUX", tmux);
        String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
    };
    assert!(ask("/no/socket,1,0").contains("only 0 now: 5-hour usage 95%"), "{}", ask("/no/socket,1,0"));
    assert!(ask("").contains("Claude usage unknown"), "{}", ask(""));
}

/// `start_scene` with the stubs that `pud start` needs to get as far as a machine, `config` for its machines, and this
/// machine's account at 95%.
fn spent_scene(dir: &std::path::Path, config: &str) -> String {
    let repo = start_scene(dir);
    stub(&dir.join("bin"), "claude", RECORD);
    stub(&dir.join("bin"), "tmux", "exit 1\n");
    statusline(dir, &status_json(dir, 95, 41));
    std::fs::write(dir.join("machines.toml"), format!("[[machine]]\nname = \"here\"\nbudget = 50\nmin_free_gb = 0\n{config}")).unwrap();
    repo.to_str().unwrap().to_string()
}

#[test]
fn start_names_force_only_where_usage_is_all_that_refuses() {
    let dir = Scratch::new("usage-hint");
    let repo = spent_scene(&dir, "");
    for needs in ["macos", "mem:9999"] {
        for force in [&[][..], &["--force"]] {
            let (code, _, err) = pud_start(&dir, &[&["start", &repo, "--needs", needs], force].concat());
            assert!(code == 1 && err.contains("no machine has room") && !err.contains("--force"), "{needs} {force:?}: {err}");
        }
    }
}

#[test]
fn start_force_still_prefers_a_machine_with_usage_left() {
    let dir = Scratch::new("usage-force");
    let repo = spent_scene(&dir, "[[machine]]\nname = \"there\"\nssh = \"there\"\n");
    // Its sessions have a config directory that said nothing.
    stub(&dir.join("bin"), "ssh", "cat >/dev/null; printf 'os=Linux\\narch=x86_64\\ncores=8\\nload=0.5\\nmem_total_kb=16000000\\nmem_avail_kb=14000000\\nsessions=0\\npud_sessions=0\\nclaude=1\\n'\n");
    let (_, _, err) = pud_start(&dir, &["start", &repo, "--prefer", "here", "--force"]);
    // It chose the other one, where a repo outside ~ has no path.
    assert!(!err.contains("5-hour usage") && err.contains("is outside ~, so there has no path for it"), "{err}");
}

#[test]
fn clean_gone_deletes_the_copies_of_worktrees_that_are_no_more() {
    let (dir, repo) = run_scene("clean-gone");
    let trees = dir.join("trees");
    std::fs::create_dir_all(&trees).unwrap();
    for t in ["a", "b"] {
        git_in(&repo, &["worktree", "add", "-q", "-b", t, trees.join(t).to_str().unwrap()]);
        assert_eq!(pud_run(&dir, &trees.join(t), &["run", "--on", "far", "--", "true"]).0, 0);
    }
    let copies = || std::fs::read_dir(dir.join("far/.cache/pud/run")).unwrap().filter(|e| e.as_ref().unwrap().path().join(".git/pud-from").exists()).count();
    assert_eq!(copies(), 2);
    let gone = || pud_run(&dir, &dir, &["clean", "--gone", "--on", "far"]);
    assert_eq!(gone().1, "far: deleted 0 copies of checkouts that are gone here\n");
    std::fs::remove_dir_all(trees.join("a")).unwrap();
    assert_eq!(gone().1, "far: deleted 0 copies of checkouts that are gone here; 1 in use or used in the last 10 minutes, left\n");
    age_copies(&dir.join("far/.cache/pud/run"));
    let (code, out, err) = gone();
    assert_eq!((code, out.as_str(), copies()), (0, format!("far: deleted 1 copy of checkouts that are gone here\n  {}\n", trees.join("a").display()).as_str(), 1), "{err}");
    assert_eq!(pud_run(&dir, &dir, &["status", "--gone"]).0, 2);
}

/// Makes every copy in `base` look unused for an hour.
fn age_copies(base: &std::path::Path) {
    let touch = ["(", "-path", "*/.git/objects*", "-o", "-name", "pud-lock", ")", "-exec", "touch", "-d", "1 hour ago", "{}", "+"];
    assert!(Command::new("find").arg(base).args(touch).status().unwrap().success());
}

/// Every path below `dir` with its time.
fn listing(dir: &std::path::Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut all = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()) {
            let m = e.symlink_metadata().unwrap();
            if m.is_dir() {
                todo.push(e.clone());
            }
            all.push((e, m.modified().unwrap()));
        }
    }
    all.sort();
    all
}

#[test]
fn clean_all_deletes_every_idle_copy_of_any_repo_and_a_dry_run_none() {
    let (dir, repo) = run_scene("clean-all");
    let other = dir.join("other");
    git_in(&dir, &["clone", "-q", repo.to_str().unwrap(), other.to_str().unwrap()]);
    for r in [&repo, &other] {
        let (code, _, err) = pud_run(&dir, r, &["run", "--on", "far", "--", "mkdir out && head -c 3000000 /dev/zero > out/f && chmod 555 out"]);
        assert_eq!(code, 0, "{err}");
    }
    let base = dir.join("far/.cache/pud/run");
    // Not pud's: no marker, and a link to a checkout that has one.
    std::fs::create_dir_all(base.join("mine/.git")).unwrap();
    std::fs::create_dir_all(dir.join("real/.git")).unwrap();
    std::fs::write(dir.join("real/.git/pud-ready"), "").unwrap();
    std::fs::write(dir.join("real/.git/pud-lock"), "").unwrap();
    std::os::unix::fs::symlink(dir.join("real"), base.join("link")).unwrap();
    // From another machine, and one a deletion that was cut short left.
    for d in ["theirs/.git/objects", ".expired-1-x"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    std::fs::write(base.join(".expired-1-x/f"), vec![1; 2 << 20]).unwrap();
    for (f, text) in [("pud-ready", ""), ("pud-lock", ""), ("pud-from", "laptop:1\t/h/r/theirs\n")] {
        std::fs::write(base.join("theirs/.git").join(f), text).unwrap();
    }
    let all = |more: &[&str]| pud_run(&dir, &dir, &[&["clean", "--all", "--on", "far"], more].concat());
    let copies = || std::fs::read_dir(&base).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains('-')).count();

    // Just used, so none goes.
    let (code, out, err) = all(&["--dry-run"]);
    assert_eq!((code, out.as_str()), (0, "far: would delete 0 copies, 2 MB with deletions cut short before; 3 in use or used in the last 10 minutes, left\n"), "{err}");
    age_copies(&base);
    std::fs::File::options().append(true).open(dir.join("real/.git/pud-lock")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();

    // The background part of the last run may still be writing down the sizes.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let before = listing(&dir.join("far"));
    let (code, out, err) = all(&["--dry-run"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("far: would delete 3 copies, ") && out.contains(" with deletions cut short before\n"), "{out}");
    for path in [repo.to_str().unwrap(), other.to_str().unwrap(), "/h/r/theirs"] {
        assert!(out.lines().any(|l| l.ends_with(&format!("MB  {path}"))), "{path}: {out}");
    }
    assert_eq!(listing(&dir.join("far")), before);

    // One a run holds stays, however old, and so does one a push is still writing to.
    let mine = |name: &str| std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with(name)).unwrap();
    let (held, sent) = (mine("proj-"), mine("other-"));
    let lock = std::fs::File::open(held.join(".git/pud-lock")).unwrap();
    lock.lock().unwrap();
    let push = sent.join(".git/objects/tmp_objdir-incoming-x");
    std::fs::create_dir_all(&push).unwrap();
    let (code, out, err) = all(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("far: deleted 1 copy, ") && out.contains("; 2 in use or used in the last 10 minutes, left\n"), "{out}");
    assert!(held.join("out/f").exists() && sent.join("out/f").exists() && !base.join("theirs").exists() && !base.join(".expired-1-x").exists());

    drop(lock);
    std::fs::remove_dir(push).unwrap();
    age_copies(&base);
    // One whose lock does not open is named, and fails the command.
    std::fs::create_dir_all(base.join("odd/.git/pud-lock")).unwrap();
    std::fs::write(base.join("odd/.git/pud-ready"), "").unwrap();
    let (code, _, err) = all(&["--dry-run"]);
    assert_eq!((code, err.lines().last()), (1, Some("pud: far: cannot delete 1 more in ~/.cache/pud/run there")), "{err}");
    std::fs::remove_dir_all(base.join("odd")).unwrap();
    let (code, out, err) = all(&[]);
    assert!(code == 0 && out.starts_with("far: deleted 2 copies, "), "{out}{err}");
    assert_eq!(copies(), 0);
    assert!(base.join("mine").exists() && base.join("link").exists() && dir.join("real/.git/pud-ready").exists() && repo.join("a").exists());

    for args in [&["clean", "--dry-run"][..], &["clean", "--gone", "--dry-run"], &["clean", "--all", "--gone"], &["clean", "--all", "-C", "proj"], &["status", "--dry-run"]] {
        assert_eq!(pud_run(&dir, &dir, args).0, 2, "{args:?}");
    }
}

#[test]
fn run_refuses_a_machine_short_of_disk_and_does_not_wait_for_it() {
    let (dir, repo) = run_scene("run-disk");
    let free = |m: &str, gb: u32| std::fs::write(dir.join(format!("{m}-free")), gb.to_string()).unwrap();
    let low = |m: &str| format!("low disk: 4 GB free, under the 10 GB a run needs; pud clean --all --on {m} deletes the copies no run uses");
    free("far", 4);
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--wait", "--", "echo ran"]);
    assert_eq!((code, out.as_str(), err), (125, "", format!("pud: far cannot take it: {}\n", low("far"))));
    assert!(!dir.join("far/.cache/pud/run").exists());
    // Another machine takes it at once, this one too.
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--wait", "--", "echo ran"]);
    assert_eq!((code, out.as_str()), (0, "ran\n"), "{err}");
    assert!(err.contains(&format!("pud: running here; far: {}\n", low("far"))) && !err.contains("waiting"), "{err}");
    // This machine is under the same rule.
    free("here", 4);
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--wait", "--", "true"]);
    assert_eq!((code, err), (125, format!("pud: no machine has room\n  far: {}\n  here: {}\n", low("far"), low("here"))));
    let (_, out, _) = pud_run(&dir, &repo, &["status"]);
    assert_eq!(out.matches("low disk: 4 GB free, under 15 GB; pud runs refused: 4 GB free for them, under 10 GB").count(), 2, "{out}");
    // The disk that counts is the one the copies are on.
    std::fs::create_dir_all(dir.join("far/.cache")).unwrap();
    free("far-cache", 90);
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert_eq!(code, 0, "{err}");
    std::fs::remove_file(dir.join("far-cache-free")).unwrap();
    // Between the floor and min_free_gb it only warns, and 0 is never.
    free("far", 12);
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert!(code == 0 && err.contains("pud: warning: low disk: 12 GB free, under 15 GB on far"), "{err}");
    free("far", 0);
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nmin_free_gb = 0\n").unwrap();
    let (code, _, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "true"]);
    assert!(code == 0 && !err.contains("low disk"), "{err}");
}

#[test]
fn a_waiting_run_keeps_its_place_while_the_machine_is_out_of_reach() {
    use std::io::BufRead;
    let (dir, repo) = run_scene("run-away");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"far\"\nssh = \"far-host\"\nheavy = 1\n").unwrap();
    std::fs::create_dir_all(dir.join("far-slots")).unwrap();
    let slot = std::fs::File::create(dir.join("far-slots/99999999")).unwrap();
    slot.lock().unwrap();
    let mut run = run_command(&dir, &repo, &["run", "--wait", "--timeout", "40", "--", "echo ran"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mine = dir.join("far-slots/queue/1");
    for _ in 0..200 {
        if mine.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(mine.exists());
    std::fs::write(dir.join("down"), "").unwrap();
    let mut err = std::io::BufReader::new(run.stderr.take().unwrap()).lines().map(Result::unwrap);
    let line = err.find(|l| l.contains("stopped answering")).expect("it says so");
    assert!(line.contains("far stopped answering (unreachable); trying again for up to") && line.ends_with("its place in the queue is kept"), "{line}");
    // Its ticket lapsed, and another run came after it, which would go first if the place were lost.
    std::fs::File::options().append(true).open(&mine).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
    std::fs::write(dir.join("far-slots/ticket"), "2\n").unwrap();
    std::fs::write(dir.join("far-slots/queue/2"), "").unwrap();
    drop(slot);
    std::fs::remove_file(dir.join("down")).unwrap();
    let rest: Vec<String> = err.collect();
    let out = run.wait_with_output().unwrap();
    assert!(out.status.success() && out.stdout == b"ran\n", "{rest:?}");
    assert!(rest.iter().any(|l| l.contains("far answers again")), "{rest:?}");
}

#[test]
fn the_bash_hook_denies_with_json_and_lets_go_what_it_cannot_tell() {
    let dir = Scratch::new("bash-hook");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\nheavy = 1\n").unwrap();
    std::fs::write(dir.join("broken.toml"), "[[machine]]\nbeds = 1\n").unwrap();
    std::fs::write(dir.join("idle"), "1 0 9000 /sbin/init\n").unwrap();
    std::fs::write(dir.join("building"), BUILDING).unwrap();
    let hook = |config: &str, ps: &str, load: &str, stdin: &str| {
        let mut c = built();
        c.arg("--config").arg(dir.join(config)).arg("hook").env("PUD_PS", dir.join(ps)).env("PUD_LOAD", load).env_remove("CARGO_SLOTS_DIR").env("TMUX_TMPDIR", &dir).env_remove("TMUX");
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), stdin.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "exit 2 would stop every call: {stdin}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let call = |command: &str| {
        format!("{{\"session_id\":\"s-1\",\"cwd\":\"{}\",\"hook_event_name\":\"PreToolUse\",\"tool_name\":\"Bash\",\"tool_input\":{{\"command\":\"{command}\",\"timeout\":120000}}}}", repo.display())
    };
    let out = hook("machines.toml", "idle", "0.01", &call("cargo test 2>&1 | tail"));
    assert_eq!(
        out,
        "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\
         \"pud: cargo test goes through pud, alone in its own Bash call with timeout 600000: pud run-jailed -- 'cargo test 2>&1 | tail'\"}}\n"
    );
    assert_eq!(hook("broken.toml", "idle", "0.01", &call("cargo test 2>&1 | tail")), out, "it needs no config for that");
    assert_eq!(hook("machines.toml", "idle", "0.01", &call("pud run-jailed -- cargo test")), "");
    assert_eq!(hook("machines.toml", "building", "0.01", &call("cargo check")), "");
    assert!(hook("machines.toml", "idle", "99999", &call("cargo check")).contains("critical, so cargo check goes elsewhere too"));
    let gradle = hook("machines.toml", "building", "0.01", &call("./gradlew build"));
    assert!(gradle.contains("no Gradle on this machine now: full: 1 build, heavy budget 1; try again when pud room --build says"), "{gradle}");
    // What it cannot tell stops nothing.
    assert_eq!(hook("broken.toml", "building", "0.01", &call("./gradlew build")), "");
    assert_eq!(hook("machines.toml", "idle", "0.01", "no json"), "");
    assert_eq!(hook("machines.toml", "idle", "0.01", &call("cargo test").replace("\"Bash\"", "\"Agent\"")), "");
}

/// Whoever sets the environment of `run-jailed` must not choose its config: that can lift the cap and name hosts.
#[test]
fn run_jailed_takes_no_config_or_home_from_the_environment() {
    let (dir, repo) = run_scene("jailed-env");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
    let evil = repo.join("evil");
    for conf in [evil.join("pud"), evil.join(".config/pud")] {
        std::fs::create_dir_all(&conf).unwrap();
        std::fs::write(conf.join("machines.toml"), "[[machine]]\nname = \"planted\"\nrun_mem_gb = 0\n").unwrap();
    }
    let run = |env: &[(&str, &std::path::Path)]| {
        let mut c = run_jailed(&dir, &repo, &["--", "echo ran"]);
        let out = c.envs(env.iter().copied()).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (code, out, err) = run(&[]);
    assert_eq!((code, out.as_str()), (0, "ran\n"), "{err}");
    for (name, value) in [("XDG_CONFIG_HOME", &evil), ("HOME", &evil)] {
        let (code, out, err) = run(&[(name, value)]);
        assert!(code == 2 && out.is_empty() && !err.contains("planted") && err.contains(name), "{name}: {code} {out}{err}");
    }
    // One that leads to the same file is no other config.
    std::os::unix::fs::symlink(dir.join(".config"), dir.join("conf")).unwrap();
    let (code, _, err) = run(&[("XDG_CONFIG_HOME", &dir.join("conf"))]);
    assert_eq!(code, 0, "{err}");
}

/// A terminal is open for reading too, so a jailed command that has it can take what the owner types.
#[test]
fn a_jailed_command_here_does_not_get_the_terminal() {
    if !Command::new("script").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no script(1)");
        return;
    }
    let (dir, repo) = run_scene("jailed-tty");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
    let c = run_jailed(&dir, &repo, &["--", "for n in 1 2; do test -t $n && echo tty-$n; done; echo out; echo err >&2; exit 3"]);
    let line = std::iter::once(c.get_program()).chain(c.get_args()).map(|a| format!("'{}'", a.to_str().unwrap())).collect::<Vec<_>>().join(" ");
    let mut s = Command::new("script");
    for (k, v) in c.get_envs() {
        match v {
            Some(v) => s.env(k, v),
            None => s.env_remove(k),
        };
    }
    let out = s.args(["-qec", &line, "/dev/null"]).current_dir(&repo).stdin(std::process::Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!said.contains("tty-1") && !said.contains("tty-2"), "{said}");
    assert!(said.contains("out\r\n") && said.contains("err\r\n"), "{said}");
    assert_eq!(out.status.code(), Some(3), "{said}");
}

/// Its output is passed on whole, also a lot of it, and what it leaves running does not hold pud.
#[test]
fn a_jailed_commands_output_is_whole_and_nothing_it_leaves_is_waited_for() {
    let (dir, repo) = run_scene("jailed-output");
    std::fs::write(dir.join("machines.toml"), "[[machine]]\nname = \"here\"\n").unwrap();
    let start = std::time::Instant::now();
    let out = run_jailed(&dir, &repo, &["--", "sleep 30 & head -c 3000000 /dev/zero | tr '\\0' x; echo end"]).output().unwrap();
    assert!(out.status.success() && out.stdout.len() == 3_000_004 && out.stdout.ends_with(b"xend\n"), "{}", out.stdout.len());
    assert!(start.elapsed().as_secs() < 20);
}

/// An agent on the other machine may have written the git config of the checkout there: no program that it names runs.
#[test]
fn start_and_fetch_run_nothing_that_the_checkout_there_names() {
    let (dir, repo, pud) = send_scene("git-config");
    let far = dir.join("far/proj");
    let hooked = dir.join("hooked");
    let touch = format!("touch {}; false", hooked.display());
    git_in(&repo, &["remote", "add", "origin", &format!("file://{}", dir.join("origin").display())]);
    git_in(&dir, &["clone", "-q", "--bare", repo.to_str().unwrap(), "origin"]);
    let start = |args: &[&str]| pud(&[&["start", "~/proj", "--on", "far"], args].concat());
    let (code, _, err) = start(&[]);
    assert_eq!(code, 0, "{err}");
    // These are turned off, and the checkout is brought up to date as ever.
    commit(&repo, "c", "newer");
    git_in(&repo, &["push", "-q", "origin", "HEAD"]);
    stub(&far.join(".git/hooks"), "post-merge", &format!("{touch}\n"));
    for key in ["core.fsmonitor", "core.alternateRefsCommand"] {
        git_in(&far, &["config", key, &touch]);
    }
    let (code, _, err) = start(&[]);
    assert!(code == 0 && !err.contains("warning: ~/proj") && std::fs::read_to_string(dir.join("far-out")).unwrap().ends_with("newer\n"), "{err}");
    assert!(!hooked.exists(), "turned off");
    assert_eq!(pud(&["fetch", "~/proj", "--on", "far"]).0, 0);
    assert!(!hooked.exists(), "fetch");
    assert_eq!(start(&["--send"]).0, 0);
    assert!(!hooked.exists(), "send");

    // With one of these git is not run on the files there, and pud says so.
    std::fs::write(far.join(".gitattributes"), "* filter=x\n").unwrap();
    std::fs::write(far.join("a"), "two\n").unwrap();
    let other = dir.join("far/more");
    std::fs::write(&other, format!("[filter \"x\"]\n\tclean = \"{touch}\"\n")).unwrap();
    let include = other.display().to_string();
    for (key, value) in [("filter.x.clean", touch.as_str()), ("core.sshCommand", &touch), ("remote.origin.uploadpack", &touch), ("credential.helper", &touch), ("include.path", &include)] {
        git_in(&far, &["config", key, value]);
        for args in [&[][..], &["--send"]] {
            let (code, _, err) = start(args);
            assert!(code == 0 && err.contains("names a program") && err.contains("starting on what is there"), "{key} {args:?}: {err}");
            assert!(!hooked.exists(), "{key} {args:?}");
        }
        let (code, out, err) = pud(&["fetch", "~/proj", "--on", "far"]);
        assert!(code == 0 && format!("{out}{err}").contains("is not known"), "{key}: {out}{err}");
        assert!(!hooked.exists(), "{key} fetch");
        git_in(&far, &["config", "--unset", key]);
    }
}

/// Names and folders come from agents and other machines: none may move the cursor or set the terminal's title.
#[test]
fn version_prints_the_version() {
    let want = format!("pud {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let out = Command::new(env!("CARGO_BIN_EXE_pud")).arg(flag).output().unwrap();
        assert!(out.status.success() && out.stdout == want.as_bytes() && out.stderr.is_empty(), "{out:?}");
    }
    // After a command it is a mistake, as before.
    let out = Command::new(env!("CARGO_BIN_EXE_pud")).args(["stop", "--version"]).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("unknown flag --version"), "{out:?}");
}

#[test]
fn ls_and_send_print_no_control_characters() {
    let dir = Scratch::new("ls-escapes");
    fake_sessions(&dir);
    let me = std::process::id();
    let text = format!(
        "{{\"pid\":{me},\"sessionId\":\"e\",\"cwd\":\"/w/\\u001b]0;own\\u0007ed\",\"name\":\"n\\u001b[2K\\rx\\u202e\",\"status\":\"idle\",\"statusUpdatedAt\":5}}\n"
    );
    std::fs::write(dir.join("claude/sessions/e.json"), text).unwrap();
    for args in [&["ls"][..], &["ls", "--by", "repo"], &["ls", "--tree"], &["send", "e", "hi"]] {
        let (_, out, err) = pud_send(&dir, args, None);
        assert!(out.contains("?[2K?x?"), "{args:?}: {out}{err}");
        assert!(!(out + &err).chars().any(|c| c.is_control() && c != '\n' || c == '\u{202e}'), "{args:?}");
    }
}

/// Copies hold the owner's sources, also files that only the owner could read.
#[test]
fn others_on_a_machine_cannot_look_into_puds_cache() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, repo) = run_scene("cache-mode");
    // As an older pud left them.
    for d in ["far/.cache/pud", "cache/pud"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
        std::fs::set_permissions(dir.join(d), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (code, out, err) = pud_run(&dir, &repo, &["run", "--on", "far", "--", "umask; stat -c %a a"]);
    assert_eq!((code, out.as_str()), (0, "0022\n644\n"), "the command's own files are as ever: {err}");
    for d in ["far/.cache/pud", "cache/pud"] {
        assert_eq!(dir.join(d).metadata().unwrap().permissions().mode() & 0o777, 0o700, "{d}");
    }
}

/// A token in the URL of origin goes to no other machine: not on a command line, nor into a config.
#[test]
fn start_takes_no_token_along() {
    let (dir, repo, pud) = send_scene("token");
    git_in(&repo, &["remote", "add", "origin", "https://me:hunter2@127.0.0.1:1/x.git"]);
    let ssh = std::fs::read_to_string(dir.join("bin/ssh")).unwrap();
    let log = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >>{}/ssh-log\n", dir.display());
    stub(&dir.join("bin"), "ssh", ssh.replacen("#!/bin/sh\n", &log, 1).strip_prefix("#!/bin/sh\n").unwrap());
    let (code, _, err) = pud(&["start", "~/proj", "--on", "far"]);
    assert!(code == 1 && err.contains("git clone https://127.0.0.1:1/x.git") && err.contains("without the login in its URL") && err.contains("--send"), "{err}");
    let said = std::fs::read_to_string(dir.join("ssh-log")).unwrap();
    assert!(said.contains("git clone") && !said.contains("hunter2"), "{said}");
}

/// A question that comes up while a text is on its way: Enter would answer it.
#[test]
fn send_does_not_answer_a_question_that_comes_up_meanwhile() {
    let dir = Scratch::new("send-race");
    let (sessions, log) = (dir.join("claude/sessions"), dir.join("log"));
    std::fs::create_dir_all(&sessions).unwrap();
    let me = std::process::id();
    // `$when` is in the tmux command at which the session starts to wait.
    let body = format!(
        "echo \"$*\" >>{log}\ncase \"$*\" in *\"$(cat {d}/when)\"*) sed -i s/idle/waiting/ {s}/a.json;; esac\n\
         case $1 in list-clients) ;; display-message) echo 'mode=0 pp=0';; load-buffer) cat >/dev/null;; esac\n",
        log = log.display(),
        d = dir.display(),
        s = sessions.display()
    );
    stub(&dir.join("bin"), "tmux", &body);
    let cfg = dir.join("machines.toml");
    std::fs::write(&cfg, "[[machine]]\nname = \"here\"\nbudget = 50\n").unwrap();
    std::fs::write(dir.join("ps"), "").unwrap();
    let send = |when: &str, args: &[&str]| {
        let row = format!("{{\"pid\":{me},\"sessionId\":\"abc\",\"cwd\":\"/w/a\",\"tmux\":\"x:@1.%1\",\"name\":\"a\",\"status\":\"idle\",\"statusUpdatedAt\":5}}\n");
        std::fs::write(sessions.join("a.json"), row).unwrap();
        std::fs::write(dir.join("when"), when).unwrap();
        std::fs::write(&log, "").unwrap();
        let out = built()
            .arg("--config").arg(&cfg).args(["send", "a"]).args(args)
            .env("PATH", format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap()))
            .env("CLAUDE_CONFIG_DIR", dir.join("claude")).env("PUD_PS", dir.join("ps"))
            .env("PUD_SEND_READ_MS", "100").env_remove("TMUX").env_remove("TMUX_PANE")
            .output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr), std::fs::read_to_string(&log).unwrap())
    };
    for text in ["go on", "/compact keep it"] {
        let (code, out, keys) = send("never", &[text]);
        assert!(code == 0 && keys.contains("paste-buffer") && keys.contains("Enter"), "{out}{keys}");
        let (code, out, keys) = send("mode=", &[text]);
        assert!(code == 1 && out.contains("nothing was typed") && !keys.contains("paste-buffer") && !keys.contains("send-keys"), "{out}{keys}");
        let (code, out, keys) = send("paste-buffer", &[text]);
        assert!(code == 1 && out.contains("Enter was not pressed") && keys.contains("paste-buffer") && !keys.contains("Enter"), "{out}{keys}");
    }
    // --force is for answering one.
    let (code, out, keys) = send("paste-buffer", &["--force", "1"]);
    assert!(code == 0 && keys.contains("Enter"), "{out}{keys}");
}
