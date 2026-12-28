//! `pud wait`: block until named sessions reach a status, judged from each round's session files.

use crate::session::Session;
use std::time::Duration;

/// Milliseconds between rounds, unless `PUD_WAIT_INTERVAL_MS` says otherwise (tests lower it).
pub const POLL_MS: u64 = 3000;

pub fn interval() -> Duration {
    let ms = std::env::var("PUD_WAIT_INTERVAL_MS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0);
    Duration::from_millis(ms.unwrap_or(POLL_MS))
}

/// How long the sessions are looked for while a machine's connection is full, without a `--timeout`: a name may be
/// wrong. `PUD_WAIT_SEARCH_MS` is for the tests.
pub fn search() -> Duration {
    Duration::from_millis(std::env::var("PUD_WAIT_SEARCH_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(60_000))
}

/// A session being waited for, tracked by machine and session id.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub machine: String,
    pub session_id: String,
    pub label: String,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Pending,
    /// The labels that reached the state.
    Reached(Vec<String>),
    /// The labels whose session is gone.
    Ended(Vec<String>),
    /// The labels that had not reached the state.
    Timeout(Vec<String>),
}

/// `machine:name`, or `machine:id` for an unnamed session, or its tmux session when it has no id. For the terminal: whoever named it may not steer that.
pub fn label(machine: &str, s: &Session) -> String {
    let tmux = s.tmux.split(':').next().unwrap_or("");
    crate::cli::plain(&format!("{machine}:{}", [s.name.as_str(), &s.session_id, tmux].into_iter().find(|n| !n.is_empty()).unwrap_or("")))
}

enum Seen {
    Reached,
    Not,
    Ended,
    /// The machine did not answer this round.
    Unknown,
}

/// One round's verdict. `round` holds the live sessions of each machine that answered, compared
/// by raw status, but that `shell` is idle too. A session missing from an answering machine has ended; a silent machine is no
/// news. All mode: an ended session wins, then all reached. `any`: one reached wins, else all ended.
pub fn decide(targets: &[Target], round: &[(String, Vec<Session>)], until: &str, any: bool, expired: bool) -> Verdict {
    let seen: Vec<(&Target, Seen)> = targets
        .iter()
        .map(|t| {
            let st = match round.iter().find(|(m, _)| m == &t.machine) {
                None => Seen::Unknown,
                Some((_, list)) => match list.iter().find(|s| s.session_id == t.session_id) {
                    None => Seen::Ended,
                    // `shell` is idle too: the turn is done, only a background shell still runs.
                    Some(s) if s.status == until || until == "idle" && s.status == "shell" => Seen::Reached,
                    Some(_) => Seen::Not,
                },
            };
            (t, st)
        })
        .collect();
    let names = |f: fn(&Seen) -> bool| -> Vec<String> { seen.iter().filter(|(_, s)| f(s)).map(|(t, _)| t.label.clone()).collect() };
    let reached = names(|s| matches!(s, Seen::Reached));
    let ended = names(|s| matches!(s, Seen::Ended));
    let verdict = if any {
        if !reached.is_empty() {
            Verdict::Reached(reached)
        } else if ended.len() == targets.len() {
            Verdict::Ended(ended)
        } else {
            Verdict::Pending
        }
    } else if !ended.is_empty() {
        Verdict::Ended(ended)
    } else if reached.len() == targets.len() {
        Verdict::Reached(reached)
    } else {
        Verdict::Pending
    };
    if verdict == Verdict::Pending && expired {
        return Verdict::Timeout(names(|s| !matches!(s, Seen::Reached)));
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str) -> Target {
        Target { machine: "m".into(), session_id: id.into(), label: format!("m:{id}") }
    }

    fn live(id: &str, status: &str) -> Session {
        Session { session_id: id.into(), status: status.into(), ..Default::default() }
    }

    fn round(list: Vec<Session>) -> Vec<(String, Vec<Session>)> {
        vec![("m".into(), list)]
    }

    #[test]
    fn all_waits_for_every_session() {
        let ts = [t("a"), t("b")];
        let r = round(vec![live("a", "idle"), live("b", "busy")]);
        assert_eq!(decide(&ts, &r, "idle", false, false), Verdict::Pending);
        let r = round(vec![live("a", "idle"), live("b", "idle")]);
        assert_eq!(decide(&ts, &r, "idle", false, false), Verdict::Reached(vec!["m:a".into(), "m:b".into()]));
    }

    #[test]
    fn any_takes_the_first_to_arrive() {
        let ts = [t("a"), t("b")];
        let r = round(vec![live("a", "busy"), live("b", "waiting")]);
        assert_eq!(decide(&ts, &r, "waiting", true, false), Verdict::Reached(vec!["m:b".into()]));
    }

    #[test]
    fn the_match_is_the_raw_status() {
        let ts = [t("a")];
        assert_eq!(decide(&ts, &round(vec![live("a", "weird")]), "idle", false, false), Verdict::Pending);
        // But a turn that ended with a background shell running has ended.
        assert!(matches!(decide(&ts, &round(vec![live("a", "shell")]), "idle", false, false), Verdict::Reached(_)));
        assert_eq!(decide(&ts, &round(vec![live("a", "shell")]), "busy", false, false), Verdict::Pending);
    }

    #[test]
    fn a_missing_session_has_ended() {
        let ts = [t("a"), t("b")];
        let r = round(vec![live("b", "idle")]);
        assert_eq!(decide(&ts, &r, "idle", false, false), Verdict::Ended(vec!["m:a".into()]));
        // With --any another session may still arrive, until none are left.
        assert_eq!(decide(&ts, &r, "idle", true, false), Verdict::Reached(vec!["m:b".into()]));
        let r = round(vec![live("b", "busy")]);
        assert_eq!(decide(&ts, &r, "idle", true, false), Verdict::Pending);
        assert_eq!(decide(&ts, &round(vec![]), "idle", true, false), Verdict::Ended(vec!["m:a".into(), "m:b".into()]));
    }

    #[test]
    fn a_silent_machine_is_not_an_ended_session() {
        let ts = [t("a")];
        assert_eq!(decide(&ts, &[], "idle", false, false), Verdict::Pending);
        assert_eq!(decide(&ts, &[], "idle", false, true), Verdict::Timeout(vec!["m:a".into()]));
    }

    #[test]
    fn timeout_names_those_not_there_yet() {
        let ts = [t("a"), t("b")];
        let r = round(vec![live("a", "idle"), live("b", "busy")]);
        assert_eq!(decide(&ts, &r, "idle", false, true), Verdict::Timeout(vec!["m:b".into()]));
        // Reaching the state on the last round beats the timeout.
        let r = round(vec![live("a", "idle"), live("b", "idle")]);
        assert!(matches!(decide(&ts, &r, "idle", false, true), Verdict::Reached(_)));
    }
}
