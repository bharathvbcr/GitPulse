//! Which agent sessions are idle, and whether one may be parked.
//!
//! # Why not SIGSTOP
//!
//! Stopping an idle agent's process frees no memory and saves no CPU it was
//! not already saving, breaks the model API stream and the MCP servers'
//! stdio it holds open, and can freeze it while it holds a build slot or a
//! git `index.lock`. So an idle session is **parked**: its terminal is closed
//! and its conversation stays resumable (`claude --resume <id>`), which does
//! give its memory back.
//!
//! # What idle means
//!
//! Every signal below must be read and must agree. A session is [`SessionActivity::Idle`]
//! only when
//!
//! * the agent has been waiting on the person (its hook reported it needs
//!   them, or finished) for at least `idle_after`,
//! * its tree is using under [`CPU_IDLE_MAX`] of one core, and that was read,
//! * where GitPulse holds its terminal, the terminal has been quiet for at
//!   least `idle_after`, and
//! * it neither holds nor waits for a build slot.
//!
//! A required signal that could not be read makes it [`SessionActivity::Unknown`],
//! never idle and never busy: a terminal that has been quiet proves nothing
//! on its own (an agent thinks silently), and an agent that reports no state
//! (Codex, a session without GitPulse's hooks) cannot be called idle.
//!
//! # Parking is a click, never a rule
//!
//! Only a session GitPulse launched, whose conversation id is known and
//! resumable, can be parked; an observed session never can. [`park`] asks a
//! native dialog the page cannot click, checks again after the answer, and is
//! not reachable from the agent server.

use serde::Serialize;

use super::{AgentKind, Reading, Why};
use crate::alerts::bridge::{self, Need};

/// A full core is 1,000,000,000 CPU nanoseconds per second; a tree under 5 % of
/// one is not working.
pub const CPU_IDLE_MAX: u64 = 50_000_000;

/// Whether the agent says it is waiting on the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waiting {
    /// For this many milliseconds.
    Since(u64),
    /// It reports no state, and why that is not a state.
    Unknown(String),
}

/// What one session's classification reads.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub waiting: Waiting,
    pub cpu_rate: Reading<u64>,
    /// How long GitPulse's terminal for this session has been quiet. `None`
    /// is a session GitPulse holds no terminal for.
    pub pty_quiet_ms: Option<Reading<u64>>,
    /// The session holds, or waits for, a build slot.
    pub holds_lease: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionActivity {
    Busy { why: String },
    Idle { since_ms: u64, why: String },
    Unknown { why: String },
}

fn why_unreadable(why: Why) -> String {
    match why {
        Why::NotYet => "it has not been measured twice yet".into(),
        Why::Unreadable => "the operating system would not say".into(),
        Why::Unsupported => "this platform cannot say".into(),
        Why::Failed => "reading it failed".into(),
        Why::Disabled => "host-load measurement is switched off".into(),
        Why::Older => "it came from an older Waylode that did not measure it".into(),
    }
}

/// The one decision. Order matters only for which reason is named first.
pub fn classify(inputs: &Inputs, idle_after_ms: u64) -> SessionActivity {
    if inputs.holds_lease {
        return SessionActivity::Busy {
            why: "it holds or waits for a build slot".into(),
        };
    }
    let waiting_ms = match &inputs.waiting {
        Waiting::Unknown(why) => return SessionActivity::Unknown { why: why.clone() },
        Waiting::Since(ms) => *ms,
    };
    if waiting_ms < idle_after_ms {
        return SessionActivity::Busy {
            why: format!("it has waited only {} s", waiting_ms / 1000),
        };
    }
    match inputs.cpu_rate {
        Reading::Unavailable(why) => {
            return SessionActivity::Unknown {
                why: format!("its CPU use is unknown: {}", why_unreadable(why)),
            }
        }
        Reading::Value(rate) if rate >= CPU_IDLE_MAX => {
            return SessionActivity::Busy {
                why: format!("its processes use {}% of a core", rate / 10_000_000),
            }
        }
        Reading::Value(_) => {}
    }
    let mut since = waiting_ms;
    match inputs.pty_quiet_ms {
        None => {}
        Some(Reading::Unavailable(why)) => {
            return SessionActivity::Unknown {
                why: format!(
                    "its terminal's quiet time is unknown: {}",
                    why_unreadable(why)
                ),
            }
        }
        Some(Reading::Value(quiet)) if quiet < idle_after_ms => {
            return SessionActivity::Busy {
                why: format!("its terminal printed {} s ago", quiet / 1000),
            }
        }
        Some(Reading::Value(quiet)) => since = since.min(quiet),
    }
    SessionActivity::Idle {
        since_ms: since,
        why: "the agent is waiting on you, its processes are quiet and so is its terminal".into(),
    }
}

/// What the agent's last report says about whether it waits: from the hook
/// event GitPulse's notifier holds standing for its terminal session.
pub fn waiting_from_standing(
    kind: AgentKind,
    standing_event: Option<&str>,
    standing_age_ms: u64,
) -> Waiting {
    if !matches!(kind, AgentKind::Claude | AgentKind::Antigravity) {
        return Waiting::Unknown(format!(
            "{} reports no waiting state to Waylode",
            kind.name()
        ));
    }
    match standing_event.and_then(bridge::event).map(|e| e.need) {
        Some(Need::Ask | Need::Finished) => Waiting::Since(standing_age_ms),
        Some(Need::Error | Need::Clear) | None => Waiting::Unknown(
            "it has made no waiting report: it is working, or its hooks report nothing".into(),
        ),
    }
}

/// Whether a session may be parked, and the reason it may not. Never
/// "parkable" for an observed session or one with no resumable conversation.
pub fn park_blocker(
    kind: AgentKind,
    terminal_session: Option<&str>,
    conversation: Option<(&str, &str)>,
    cwd: Option<&str>,
) -> Option<String> {
    if terminal_session.is_none() {
        return Some("Waylode did not launch it, so it will not close it".into());
    }
    let provider = match kind {
        AgentKind::Claude => "claude",
        AgentKind::Antigravity => "agy",
        _ => {
            return Some(format!(
                "{} sessions cannot be resumed from Waylode",
                kind.name()
            ))
        }
    };
    let Some((agent, conversation_id)) = conversation else {
        return Some(
            "its conversation id has not been reported, so it could not be resumed".into(),
        );
    };
    if agent != provider {
        return Some("the conversation reported for it belongs to another agent".into());
    }
    crate::workbench::terminal_command::resume(
        provider,
        conversation_id,
        std::path::Path::new(cwd.unwrap_or("")),
    )
    .err()
    .map(|why| format!("it could not be resumed: {why}"))
}

/// Why closing this session's terminal is not parking an agent: the terminal
/// was not launched as that agent (a shell tab with `claude` typed into it
/// carries a GitPulse session id too, and closing it would close the shell and
/// everything else in it), or more than one agent runs in it.
pub fn tab_blocker(
    kind: AgentKind,
    launcher: Option<&str>,
    agents_in_terminal: usize,
) -> Option<String> {
    let expected = match kind {
        AgentKind::Claude => "claude",
        AgentKind::Antigravity => "agy",
        // Refused for its own reason by `park_blocker`.
        _ => return None,
    };
    if agents_in_terminal > 1 {
        return Some(format!(
            "{agents_in_terminal} agents run in that terminal, and closing it would close all of them"
        ));
    }
    match launcher {
        Some(launched) if launched == expected => None,
        Some(launched) => Some(format!(
            "that terminal was launched as {launched}, not as {expected}, so closing it would close more than the agent"
        )),
        None => Some(
            "that terminal was not launched as this agent (it is a shell tab, or Waylode could not read how it was launched), so closing it would close more than the agent".into(),
        ),
    }
}

/// One agent session in the report.
#[derive(Debug, Clone, Serialize)]
pub struct IdleSession {
    pub terminal_session: Option<String>,
    pub kind: AgentKind,
    pub pid: i32,
    pub start_us: u64,
    pub cwd: Option<String>,
    pub footprint: Reading<u64>,
    pub activity: SessionActivity,
    /// Why this session cannot be parked, or `None` when it can be (it is
    /// also idle: parking an unknown or busy session is refused again at the
    /// click).
    pub park_blocked: Option<String>,
}

/// What Health shows about idle sessions.
#[derive(Debug, Clone, Serialize)]
pub struct IdleReport {
    /// Largest footprint first; idle sessions before the rest.
    pub sessions: Vec<IdleSession>,
    pub idle: u32,
    pub unknown: u32,
    pub idle_after_s: u64,
    pub park_after_s: u64,
    /// Why the process scan could not be read, when it could not.
    pub error: Option<String>,
}

/// Everything about one candidate session the report reads outside the scan.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub standing_event: Option<String>,
    pub standing_age_ms: u64,
    /// The terminal's quiet time, when GitPulse holds the terminal.
    pub pty_quiet_ms: Option<Option<u64>>,
    pub conversation: Option<(String, String)>,
    pub holds_lease: bool,
    /// What the terminal was launched as (`claude`, `agy`, ...), from its
    /// listing; `None` for a plain shell tab or a listing that could not be
    /// read.
    pub launcher: Option<String>,
    /// The build-slot state could not be read, so "holds no slot" is unknown.
    pub lease_unreadable: bool,
}

/// The report over a scan, with `facts_of` supplying the rest per session.
pub fn build(
    sessions: &[super::AgentSession],
    mut facts_of: impl FnMut(&super::AgentSession) -> Facts,
    idle_after_s: u64,
    park_after_s: u64,
) -> IdleReport {
    let mut rows: Vec<IdleSession> = sessions
        .iter()
        .map(|s| {
            let facts = facts_of(s);
            let terminal = s.terminal_session_id.clone();
            let waiting = if terminal.is_some() {
                waiting_from_standing(
                    s.kind,
                    facts.standing_event.as_deref(),
                    facts.standing_age_ms,
                )
            } else {
                Waiting::Unknown(
                    "Waylode does not hold its terminal, so it cannot tell how long it has waited"
                        .into(),
                )
            };
            let activity = classify(
                &Inputs {
                    waiting,
                    cpu_rate: s.cpu_rate,
                    pty_quiet_ms: match facts.pty_quiet_ms {
                        None => None,
                        Some(Some(ms)) => Some(Reading::Value(ms)),
                        Some(None) => Some(Reading::Unavailable(Why::Unreadable)),
                    },
                    holds_lease: facts.holds_lease,
                },
                idle_after_s.saturating_mul(1000),
            );
            // A session that may be building cannot be called idle when the
            // slot state is unreadable.
            let activity = match activity {
                SessionActivity::Idle { .. } if facts.lease_unreadable => {
                    SessionActivity::Unknown {
                        why: "whether it holds a build slot could not be read".into(),
                    }
                }
                other => other,
            };
            let in_terminal = terminal.as_deref().map_or(0, |id| {
                sessions
                    .iter()
                    .filter(|o| o.terminal_session_id.as_deref() == Some(id))
                    .count()
            });
            let park_blocked = park_blocker(
                s.kind,
                terminal.as_deref(),
                facts
                    .conversation
                    .as_ref()
                    .map(|(a, c)| (a.as_str(), c.as_str())),
                s.cwd.as_deref(),
            )
            .or_else(|| {
                terminal
                    .as_ref()
                    .and_then(|_| tab_blocker(s.kind, facts.launcher.as_deref(), in_terminal))
            });
            IdleSession {
                terminal_session: terminal,
                kind: s.kind,
                pid: s.pid,
                start_us: s.start_us,
                cwd: s.cwd.clone(),
                footprint: s.footprint,
                activity,
                park_blocked,
            }
        })
        .collect();
    let rank = |r: &IdleSession| matches!(r.activity, SessionActivity::Idle { .. });
    rows.sort_by_key(|r| {
        (
            std::cmp::Reverse(rank(r)),
            std::cmp::Reverse(match r.footprint {
                Reading::Value(bytes) => bytes,
                Reading::Unavailable(_) => 0,
            }),
        )
    });
    IdleReport {
        idle: u32::try_from(rows.iter().filter(|r| rank(r)).count()).unwrap_or(u32::MAX),
        unknown: u32::try_from(
            rows.iter()
                .filter(|r| matches!(r.activity, SessionActivity::Unknown { .. }))
                .count(),
        )
        .unwrap_or(u32::MAX),
        sessions: rows,
        idle_after_s,
        park_after_s,
        error: None,
    }
}

/// The decision behind a park, separated from the OS so it is tested with
/// closures: check, ask, check again, then act — and on any refusal or
/// decline, do nothing. `check` re-reads the live session and says what it is
/// now; only a session that is idle and parkable passes.
pub fn park(
    check: impl Fn() -> Result<IdleSession, String>,
    confirm: &dyn Fn(&str, &str) -> bool,
    act: impl FnOnce(&IdleSession) -> Result<String, String>,
) -> Result<String, String> {
    park_when_idle_for(check, confirm, act, 0)
}

/// [`park`] for a session that has been idle at least `min_idle_ms`: the
/// setting `host_load_idle.park_after_s` is enforced here, not only by what
/// Health offers.
pub fn park_when_idle_for(
    check: impl Fn() -> Result<IdleSession, String>,
    confirm: &dyn Fn(&str, &str) -> bool,
    act: impl FnOnce(&IdleSession) -> Result<String, String>,
    min_idle_ms: u64,
) -> Result<String, String> {
    let ready = |seen: &IdleSession| -> Result<(), String> {
        if let Some(why) = &seen.park_blocked {
            return Err(format!("this session cannot be parked: {why}"));
        }
        match &seen.activity {
            SessionActivity::Idle { since_ms, .. } if *since_ms < min_idle_ms => Err(format!(
                "this session has been idle for {} s, under the {} s set for parking",
                since_ms / 1000,
                min_idle_ms / 1000
            )),
            SessionActivity::Idle { .. } => Ok(()),
            SessionActivity::Busy { why } => Err(format!("this session is not idle: {why}")),
            SessionActivity::Unknown { why } => Err(format!("it is not known to be idle: {why}")),
        }
    };
    let seen = check()?;
    ready(&seen)?;
    let where_ = seen.cwd.as_deref().unwrap_or("an unknown folder");
    let body = format!(
        "Park this {} session in {where_}?\n\nIts terminal closes and its memory is freed. Its conversation is kept, and Waylode offers to reopen it with its conversation resumed.",
        seen.kind.name()
    );
    if !confirm("Park idle agent session", &body) {
        return Err("parking was not confirmed; nothing was closed".into());
    }
    let now = check()?;
    ready(&now)?;
    act(&now)
}

/// The report for this app's terminals: the sampler's last scan, the
/// notifier's standing reports, each terminal's quiet time, the conversation
/// ids the agents' hooks reported, and the build slots.
pub fn report(state: &crate::terminal::TerminalSessions) -> IdleReport {
    let settings = crate::tool_config::host_load_idle();
    let procs = super::status().procs;
    let (sessions, error) = match procs {
        Some(view) if view.ok => (view.sessions, None),
        Some(view) => (
            Vec::new(),
            Some(
                view.error
                    .unwrap_or_else(|| "the process scan failed".into()),
            ),
        ),
        None => (
            Vec::new(),
            Some("this process does not run the sampler, so there is no session scan".into()),
        ),
    };
    let listing = crate::terminal::list_sessions(state);
    let standing = crate::alerts::standing();
    let (held, lease_unreadable) = lease_sessions();
    let mut report = build(
        &sessions,
        |s| {
            let Some(id) = s.terminal_session_id.as_deref() else {
                return Facts::default();
            };
            let stand = standing.iter().find(|a| a.session == id);
            Facts {
                standing_event: stand.and_then(|a| a.event.clone()),
                standing_age_ms: stand.map_or(0, |a| a.age_ms),
                pty_quiet_ms: Some(match &listing {
                    Ok(listed) => listed.iter().find(|l| l.id == id).and_then(|l| l.quiet_ms),
                    Err(_) => None,
                }),
                conversation: state
                    .agent_meta_for(id)
                    .map(|m| (m.agent, m.conversation_id)),
                holds_lease: held.iter().any(|h| h == id),
                launcher: listing
                    .as_ref()
                    .ok()
                    .and_then(|listed| listed.iter().find(|l| l.id == id))
                    .and_then(|l| l.launcher.clone()),
                lease_unreadable,
            }
        },
        settings.idle_after_s,
        settings.park_after_s,
    );
    report.error = error;
    report
}

/// The terminal sessions holding or waiting for a build slot, and whether the
/// slot state could not be read.
#[cfg(unix)]
fn lease_sessions() -> (Vec<String>, bool) {
    let Some(config) = crate::tool_config::default_config_dir() else {
        return (Vec::new(), true);
    };
    let dir = match super::lease::Dir::open(&super::lease::lease_dir(&config)) {
        Ok(dir) => dir,
        // No lease directory yet: nobody has ever taken a slot.
        Err(_) if !super::lease::lease_dir(&config).exists() => return (Vec::new(), false),
        Err(_) => return (Vec::new(), true),
    };
    let board = dir.board(&super::lease::Own::default());
    let sessions = board
        .holders
        .iter()
        .filter_map(|h| h.record.as_ref())
        .chain(board.waiters.iter().map(|w| &w.record))
        .filter_map(|r| r.terminal_session.clone())
        .collect();
    // A holder with no record cannot be attributed to a session.
    let unnamed = board.holders.iter().any(|h| h.record.is_none());
    (sessions, !board.unreadable.is_empty() || unnamed)
}

#[cfg(not(unix))]
fn lease_sessions() -> (Vec<String>, bool) {
    (Vec::new(), false)
}

/// Closes a parked session's terminal and marks its row to be offered for
/// reopening: whether a row was marked, and what the close reported if it
/// failed.
///
/// The row is marked first, and the mark is kept whatever the close reports.
/// A close can outlast its own deadline while the terminal is already on its
/// way out ("has not finished cleanup", the agent still inside its hangup
/// grace), and a mark made only after a close that succeeded was lost with
/// that error, taking the reopen offer, the point of parking, with it. Neither
/// the terminal's listing nor the agent's process can tell that case from a
/// signal that never landed, so the failure is said, not guessed at.
fn close_parked(
    kill: impl FnOnce() -> Result<(), String>,
    mark: impl FnOnce() -> bool,
) -> (bool, Option<String>) {
    let marked = mark();
    (marked, kill().err())
}

/// Parks one session: the check, the native dialog, the check again, then the
/// terminal is closed, its row is marked for reopening, and the ledger says so.
/// Only ever called from a click (`cmd_host_load_park`).
pub fn park_session(
    state: &crate::terminal::TerminalSessions,
    session_id: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<String, String> {
    if state.session_ledger().is_protected(session_id) {
        // Refused before the dialog, and before the row is marked parked: a
        // parked mark on a session that keeps running would offer a reopen of
        // a conversation that is still open.
        let origin = crate::terminal::KillOrigin::LoadGovernor;
        state.session_ledger().record_lifecycle(
            "kill_skipped_protected",
            serde_json::json!({ "session_id": session_id, "origin": origin }),
        );
        return Err(crate::terminal::lifecycle::skipped_protected_message(
            session_id, origin,
        ));
    }
    let min_idle_ms = crate::tool_config::host_load_idle()
        .park_after_s
        .saturating_mul(1000);
    park_when_idle_for(
        || {
            report(state)
                .sessions
                .into_iter()
                .find(|s| s.terminal_session.as_deref() == Some(session_id))
                .ok_or_else(|| "that session is not running any more".to_string())
        },
        confirm,
        |seen| {
            let repo = crate::terminal::list_sessions(state)
                .ok()
                .and_then(|l| l.into_iter().find(|s| s.id == session_id))
                .map(|s| s.repo);
            let ledger = state.session_ledger();
            // `park_session` refused a protected session before the dialog; this
            // covers a flag set while the dialog was open.
            let (marked, close_error) = close_parked(
                || match crate::terminal::kill_session(
                    state,
                    session_id,
                    crate::terminal::KillOrigin::LoadGovernor,
                )? {
                    crate::terminal::KillOutcome::Killed => Ok(()),
                    crate::terminal::KillOutcome::SkippedProtected => {
                        Err(crate::terminal::lifecycle::skipped_protected_message(
                            session_id,
                            crate::terminal::KillOrigin::LoadGovernor,
                        ))
                    }
                },
                || ledger.mark_parked(session_id),
            );
            let recorded = repo.is_some_and(|repo| {
                crate::ledger::record(crate::ledger::Draft {
                    repo_path: repo,
                    worktree_path: seen.cwd.clone(),
                    actor_kind: Some(crate::ledger::ActorKind::Human),
                    session_id: Some(session_id.to_string()),
                    action: "host_load.park".to_string(),
                    object: Some(session_id.to_string()),
                    outcome: Some(crate::ledger::Outcome::Ok),
                    ..Default::default()
                })
                .is_some()
            });
            Ok(format!(
                "Parked {} in {}. {}{}{}",
                seen.kind.name(),
                seen.cwd.as_deref().unwrap_or("an unknown folder"),
                if marked {
                    "It is offered for reopening with its conversation resumed."
                } else {
                    "It was closed, but Waylode has no record of the tab to offer it back from: resume it by hand."
                },
                match &close_error {
                    Some(why) => format!(
                        " Closing its terminal reported: {why}. If the terminal is still open, close it before reopening the session."
                    ),
                    None => String::new(),
                },
                if recorded {
                    ""
                } else {
                    " The park was not written to the ledger."
                }
            ))
        },
        min_idle_ms,
    )
}

/// Live snapshot of every precondition required to auto-park one detached
/// agent session.
#[derive(Debug, Clone)]
pub struct AutoParkCandidate {
    pub session: IdleSession,
    pub detached: bool,
    pub ending: bool,
    pub protected: bool,
    pub holds_lease: bool,
    pub lease_unreadable: bool,
    pub repo: String,
}

/// Checks whether `candidate` satisfies every safety precondition for automated
/// parking at `min_idle_ms`. Any missing or failed check refuses (fail closed).
pub fn auto_park_ready(candidate: &AutoParkCandidate, min_idle_ms: u64) -> Result<(), String> {
    if candidate.session.terminal_session.is_none() {
        return Err("observed session is not owned by Waylode".into());
    }
    if candidate.ending {
        return Err("session is already ending".into());
    }
    if !candidate.detached {
        return Err("session is attached to a tab".into());
    }
    if candidate.protected {
        return Err("session is protected".into());
    }
    if candidate.lease_unreadable {
        return Err("build-lease state is unreadable".into());
    }
    if candidate.holds_lease {
        return Err("session holds or waits for a build slot".into());
    }
    if let Some(why) = &candidate.session.park_blocked {
        return Err(format!("session cannot be parked: {why}"));
    }
    match &candidate.session.activity {
        SessionActivity::Idle { since_ms, .. } if *since_ms >= min_idle_ms => Ok(()),
        SessionActivity::Idle { since_ms, .. } => Err(format!(
            "session has been idle for {} s, under the {} s set for parking",
            since_ms / 1000,
            min_idle_ms / 1000
        )),
        SessionActivity::Busy { why } => Err(format!("session is busy: {why}")),
        SessionActivity::Unknown { why } => Err(format!("session activity is unknown: {why}")),
    }
}

/// Evaluates and auto-parks one candidate session with double-checked
/// preconditions: checks initial state, immediately re-verifies every
/// precondition before acting, and aborts without calling `act` if any
/// precondition changed (such as re-attaching, toggling protection, or
/// disabling `auto_park_detached`).
pub fn auto_park_one(
    enabled: impl Fn() -> bool,
    check: impl Fn() -> Result<AutoParkCandidate, String>,
    act: impl FnOnce(&AutoParkCandidate) -> Result<(), String>,
    min_idle_ms: u64,
) -> Result<bool, String> {
    if !enabled() {
        return Ok(false);
    }
    let first = check()?;
    if auto_park_ready(&first, min_idle_ms).is_err() {
        return Ok(false);
    }
    // Immediate TOCTOU re-verification before marking parked or closing.
    if !enabled() {
        return Ok(false);
    }
    let now = check()?;
    if auto_park_ready(&now, min_idle_ms).is_err() {
        return Ok(false);
    }
    act(&now)?;
    Ok(true)
}

fn candidate_for_session(
    state: &crate::terminal::TerminalSessions,
    session_id: &str,
) -> Result<AutoParkCandidate, String> {
    let rep = report(state);
    if let Some(err) = rep.error {
        return Err(err);
    }
    let session = rep
        .sessions
        .into_iter()
        .find(|s| s.terminal_session.as_deref() == Some(session_id))
        .ok_or_else(|| "that session is not running any more".to_string())?;
    let listed = crate::terminal::list_sessions(state)?;
    let listing = listed
        .into_iter()
        .find(|l| l.id == session_id)
        .ok_or_else(|| "that terminal is no longer listed".to_string())?;
    let (held_leases, lease_unreadable) = lease_sessions();
    let protected = listing.protected || state.session_ledger().is_protected(session_id);
    Ok(AutoParkCandidate {
        session,
        detached: listing.detached,
        ending: listing.ending,
        protected,
        holds_lease: held_leases.iter().any(|h| h == session_id),
        lease_unreadable,
        repo: listing.repo,
    })
}

/// Evaluates all detached idle agent sessions and automatically parks those
/// that satisfy every safety precondition when `host_load_idle.auto_park_detached`
/// is enabled. Returns the number of sessions parked.
pub fn auto_park_detached_sessions(state: &crate::terminal::TerminalSessions) -> usize {
    let settings = crate::tool_config::host_load_idle();
    if !settings.auto_park_detached {
        return 0;
    }
    let min_idle_ms = settings.park_after_s.saturating_mul(1000);
    let initial = report(state);
    if initial.error.is_some() {
        return 0;
    }
    let Ok(listed) = crate::terminal::list_sessions(state) else {
        return 0;
    };
    let (held_leases, lease_unreadable) = lease_sessions();
    if lease_unreadable {
        return 0;
    }

    let mut candidate_ids = Vec::new();
    for session in initial.sessions {
        let Some(session_id) = session.terminal_session.clone() else {
            continue;
        };
        let Some(listing) = listed.iter().find(|l| l.id == session_id) else {
            continue;
        };
        let protected = listing.protected || state.session_ledger().is_protected(&session_id);
        let candidate = AutoParkCandidate {
            session,
            detached: listing.detached,
            ending: listing.ending,
            protected,
            holds_lease: held_leases.iter().any(|h| h == &session_id),
            lease_unreadable,
            repo: listing.repo.clone(),
        };
        if auto_park_ready(&candidate, min_idle_ms).is_ok() {
            candidate_ids.push(session_id);
        }
    }

    let mut parked_count = 0usize;
    for session_id in candidate_ids {
        let current_settings = crate::tool_config::host_load_idle();
        if !current_settings.auto_park_detached {
            break;
        }
        let current_min_idle_ms = current_settings.park_after_s.saturating_mul(1000);
        let result = auto_park_one(
            || crate::tool_config::host_load_idle().auto_park_detached,
            || candidate_for_session(state, &session_id),
            |seen| {
                let ledger = state.session_ledger();
                let (marked, close_error) = close_parked(
                    || match crate::terminal::kill_session(
                        state,
                        &session_id,
                        crate::terminal::KillOrigin::LoadGovernor,
                    )? {
                        crate::terminal::KillOutcome::Killed => Ok(()),
                        crate::terminal::KillOutcome::SkippedProtected => {
                            Err(crate::terminal::lifecycle::skipped_protected_message(
                                &session_id,
                                crate::terminal::KillOrigin::LoadGovernor,
                            ))
                        }
                    },
                    || ledger.mark_parked(&session_id),
                );
                ledger.record_lifecycle(
                    "auto_park",
                    serde_json::json!({
                        "session_id": session_id,
                        "origin": crate::terminal::KillOrigin::LoadGovernor,
                        "marked": marked,
                        "error": close_error,
                    }),
                );
                let _ = crate::ledger::record(crate::ledger::Draft {
                    repo_path: seen.repo.clone(),
                    worktree_path: seen.session.cwd.clone(),
                    actor_kind: Some(crate::ledger::ActorKind::System),
                    session_id: Some(session_id.clone()),
                    action: "host_load.auto_park".to_string(),
                    object: Some(session_id.clone()),
                    outcome: Some(if close_error.is_none() {
                        crate::ledger::Outcome::Ok
                    } else {
                        crate::ledger::Outcome::Failed
                    }),
                    ..Default::default()
                });
                log::info!(
                    target: "host_load",
                    "auto-parked detached idle {} session '{session_id}' (marked={marked}, error={close_error:?})",
                    seen.session.kind.name()
                );
                Ok(())
            },
            current_min_idle_ms,
        );
        if matches!(result, Ok(true)) {
            parked_count += 1;
        }
    }
    parked_count
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;
