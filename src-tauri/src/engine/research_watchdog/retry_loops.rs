// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Retry loops, read from the command rows that transcript ingest writes to the ledger.
//!
//! A loop is one command of one session that failed [`WatchdogConfig::max_consecutive_retries`]
//! times or more and is still failing. Anything else the session did in between ends it: a command
//! that did not fail, an edit, a new prompt. A command whose result was not read ends it too, since
//! it may have passed. Other commands that fail in between do not. So a loop can be missed, and an
//! agent that changes something between its tries is not called stuck.
//!
//! A loop whose agent has stopped is left out. Where no peer record says whether it has, only a
//! loop that failed a moment ago is reported: an agent that gave up may have deregistered.
//!
//! The ledger only says what was ingested: a person's edit in an editor is not in it.

use super::detectors::{clip, is_at_rest, DetectorReport, PEER_STALE_MS, RECENT_MS, SOURCE_LEDGER};
use super::watchdog::{
    compute_fingerprint, WatchdogConfig, WatchdogFinding, WatchdogFindingKind, WatchdogSeverity,
};
use crate::engine::agent_bus::ReconciledPeer;
use crate::ledger::{self, EventPage, EventQuery, LedgerError, LedgerEvent};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Rows read to find the sessions that ran commands.
const COMMAND_ROWS: u32 = 1000;
/// Newest rows read of each session.
const SESSION_ROWS: u32 = 500;
/// Most sessions read, newest first.
const MAX_SESSIONS: usize = 32;
/// Most failed rows a finding names.
const MAX_NAMED_ROWS: usize = 5;

const COMMAND: &str = "session.command";
const EDIT: &str = "session.edit";
const CONTEXT: &str = "session.context";
const TOOL_ERROR: &str = "session.tool_error";

/// What the ledger says of retry loops.
pub(crate) struct RetryScan {
    pub findings: Vec<WatchdogFinding>,
    pub detector: DetectorReport,
    /// Sessions or rows of the last day were left unread.
    pub cut: bool,
    /// The ledger could not be read, in part or at all.
    pub error: Option<String>,
}

/// What makes two command rows the same command.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Command {
    object: String,
    argv: String,
    /// The hash of an object that was cut: two long commands may differ only past the cut.
    cut_hash: String,
    worktree: String,
    cwd: String,
}

/// One command that has failed every time since it last could have passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Failing {
    count: u32,
    first_ms: u64,
    last_ms: u64,
    first_row: String,
    /// The newest failed rows, by ulid.
    rows: Vec<String>,
}

enum Step {
    Failed(Box<Command>),
    /// A command that did not fail, as far as is known, or a new prompt.
    MovedOn,
    Edited,
}

/// The commands that are still failing at the end of a session's rows.
#[derive(Debug, Default)]
struct Tail {
    /// By subagent (empty for the session itself) and command.
    failing: BTreeMap<(String, Command), Failing>,
    /// Commands whose result was read.
    results: usize,
}

fn text<'a>(detail: &'a Value, key: &str) -> &'a str {
    detail.get(key).and_then(Value::as_str).unwrap_or("")
}

fn detail_of(row: &LedgerEvent) -> Value {
    row.detail_json
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null)
}

/// When the event happened, and whether that is known. A row whose source had no time of its own
/// is placed where it was written, which is later.
fn happened_at(row: &LedgerEvent, detail: &Value) -> (u64, bool) {
    let written = || ledger::ids::parse_event_time(&row.ts_utc);
    match ledger::ids::parse_event_time(text(detail, "occurred_at")) {
        Some(at) if text(detail, "occurred_at_basis") != "ingest" => (at, true),
        // A row that says nothing of event time was written when it happened.
        None if detail.get("occurred_at_basis").is_none() => (written().unwrap_or(0), true),
        _ => (written().unwrap_or(0), false),
    }
}

fn command_of(row: &LedgerEvent, detail: &Value) -> Option<Command> {
    let object = row.object.clone().unwrap_or_default();
    let argv = row.argv_json.clone().unwrap_or_default();
    if object.trim().is_empty() && argv.is_empty() {
        return None;
    }
    Some(Command {
        object,
        argv,
        cut_hash: detail
            .pointer("/object_truncated/hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        worktree: row
            .worktree_path
            .clone()
            .unwrap_or_else(|| row.repo_path.clone()),
        cwd: text(detail, "cwd").to_string(),
    })
}

/// Reads one session's rows, in any order, down to the commands still failing at their end.
fn tail_of(rows: &[LedgerEvent], now_ms: u64) -> Tail {
    let parsed: Vec<(&LedgerEvent, Value)> = rows.iter().map(|row| (row, detail_of(row))).collect();
    // A failed call has a row of its own, which names the call.
    let failed_calls: BTreeSet<&str> = rows
        .iter()
        .filter(|row| row.action == TOOL_ERROR)
        .filter_map(|row| row.object.as_deref())
        .collect();
    let mut tail = Tail::default();
    let mut seen_calls: BTreeSet<&str> = BTreeSet::new();
    let mut steps: Vec<((u64, i64), &LedgerEvent, &str, Step)> = Vec::new();
    for (row, detail) in &parsed {
        let (at_ms, timed) = happened_at(row, detail);
        if now_ms.saturating_sub(at_ms) > RECENT_MS {
            continue;
        }
        let call = text(detail, "tool_use_id");
        let failed = text(detail, "result") == "error" || failed_calls.contains(call);
        let step = match row.action.as_str() {
            EDIT if !failed => Step::Edited,
            CONTEXT if detail.pointer("/inputs/seen/prompt").is_some() => Step::MovedOn,
            COMMAND => {
                if !call.is_empty() && !seen_calls.insert(call) {
                    continue;
                }
                tail.results += usize::from(failed || !text(detail, "result").is_empty());
                match command_of(row, detail).filter(|_| failed) {
                    Some(command) if timed => Step::Failed(Box::new(command)),
                    // It failed, but when is not known, so nor is what came after it.
                    Some(_) => continue,
                    None => Step::MovedOn,
                }
            }
            _ => continue,
        };
        steps.push(((at_ms, row.id), row, text(detail, "subagent_id"), step));
    }
    steps.sort_by_key(|(order, ..)| *order);
    for ((at_ms, _), row, subagent, step) in steps {
        match step {
            // An edit by any agent of the session may be the fix the others try next.
            Step::Edited => tail.failing.clear(),
            Step::MovedOn => tail.failing.retain(|(agent, _), _| agent != subagent),
            Step::Failed(command) => {
                let failing = tail
                    .failing
                    .entry((subagent.to_string(), *command))
                    .or_insert_with(|| Failing {
                        first_ms: at_ms,
                        first_row: row.ulid.clone(),
                        ..Failing::default()
                    });
                failing.count = failing.count.saturating_add(1);
                failing.last_ms = at_ms;
                if failing.rows.len() == MAX_NAMED_ROWS {
                    failing.rows.remove(0);
                }
                failing.rows.push(row.ulid.clone());
            }
        }
    }
    tail
}

fn finding(
    session: &str,
    peer: Option<&ReconciledPeer>,
    (subagent, command): &(String, Command),
    failing: &Failing,
    now_ms: u64,
    threshold: u32,
) -> WatchdogFinding {
    let subject_id = peer.map_or_else(
        || format!("session:{session}"),
        |peer| peer.record.peer_id.clone(),
    );
    let mut shown = if command.object.is_empty() {
        command.argv.clone()
    } else {
        command.object.clone()
    };
    clip(&mut shown);
    let mut evidence = vec![
        format!("command={shown}"),
        format!("worktree={}", command.worktree),
        format!("first_failed_at_ms={}", failing.first_ms),
        format!("last_failed_at_ms={}", failing.last_ms),
    ];
    if !subagent.is_empty() {
        evidence.push(format!("subagent={subagent}"));
    }
    evidence.extend(failing.rows.iter().map(|ulid| format!("event={ulid}")));
    WatchdogFinding {
        subject_id,
        branch: peer.and_then(|peer| peer.record.branch.clone()),
        kind: WatchdogFindingKind::RetryLoop,
        severity: if failing.count >= threshold.saturating_mul(2) {
            WatchdogSeverity::Critical
        } else {
            WatchdogSeverity::Warning
        },
        detail: format!(
            "the same command failed {} times with no success, edit or new prompt in between, last {} min ago (threshold {threshold}); an event= in evidence is the event_ulid that waylode_failure_analysis takes",
            failing.count,
            now_ms.saturating_sub(failing.last_ms) / 60_000
        ),
        evidence,
        detected_at_ms: now_ms,
        // The first failure, so that one loop keeps one fingerprint while it grows.
        fingerprint: compute_fingerprint(
            session,
            WatchdogFindingKind::RetryLoop,
            &[
                subagent.clone(),
                command.object.clone(),
                failing.first_row.clone(),
            ],
        ),
        stale_for_ms: None,
        retry_count: Some(failing.count),
        oscillating_paths: Vec::new(),
        out_of_scope_paths: Vec::new(),
        source: Some(SOURCE_LEDGER.to_string()),
        session_id: Some(session.to_string()),
        left_out: 0,
    }
}

/// The time of the newest row of `session`, when the ledger has one and it says when.
pub(crate) fn last_row_ms(repo_path: &str, session: &str) -> Option<u64> {
    let page = ledger::query_readonly_page(
        repo_path,
        &EventQuery {
            limit: 1,
            descending: true,
            session_id: Some(session.to_string()),
            ..EventQuery::default()
        },
        ledger::PAGE_MAX_BYTES,
    );
    let row = page.ok()??.events.into_iter().next()?;
    let (at_ms, timed) = happened_at(&row, &detail_of(&row));
    timed.then_some(at_ms)
}

/// Reads the retry loops of the last day out of the ledger of `repo_path`. Writes nothing.
pub(crate) fn scan(
    repo_path: &str,
    now_ms: u64,
    config: &WatchdogConfig,
    peers: &[ReconciledPeer],
) -> RetryScan {
    let mut scan = scan_with(now_ms, config, peers, &|query| {
        ledger::query_readonly_page(repo_path, query, ledger::PAGE_MAX_BYTES)
    });
    let fresh = ledger::freshness_readonly(repo_path);
    if scan.error.is_none() && fresh.freshness_ok && fresh.stale {
        let note =
            "; the ledger has not been written for a while, so newer commands may be missing";
        scan.detector.reason.push_str(note);
    }
    scan
}

fn scan_with(
    now_ms: u64,
    config: &WatchdogConfig,
    peers: &[ReconciledPeer],
    read: &dyn Fn(&EventQuery) -> Result<Option<EventPage>, LedgerError>,
) -> RetryScan {
    let nothing = |reason: String, error: Option<String>| RetryScan {
        findings: Vec::new(),
        detector: DetectorReport::new(WatchdogFindingKind::RetryLoop, 0, false, reason),
        cut: false,
        error,
    };
    let commands = match read(&EventQuery {
        limit: COMMAND_ROWS,
        descending: true,
        action: Some(COMMAND.to_string()),
        ..EventQuery::default()
    }) {
        Ok(Some(page)) => page,
        Ok(None) => return nothing("this repository has no ledger".to_string(), None),
        Err(error) => {
            let why = format!("the ledger could not be read: {}", error.message);
            return nothing(why.clone(), Some(why));
        }
    };
    let is_recent = |ms: u64| now_ms.saturating_sub(ms) <= RECENT_MS;
    // Rows are written after what they record, so what follows a row written a day ago is older.
    let mut cut = (commands.more || commands.byte_capped)
        && commands
            .events
            .last()
            .is_some_and(|row| ledger::ids::parse_event_time(&row.ts_utc).is_none_or(is_recent));
    let mut sessions: Vec<&str> = Vec::new();
    for row in &commands.events {
        if let Some(session) = row.session_id.as_deref() {
            if !sessions.contains(&session) && is_recent(happened_at(row, &detail_of(row)).0) {
                sessions.push(session);
            }
        }
    }
    let left_out = sessions.len().saturating_sub(MAX_SESSIONS);
    sessions.truncate(MAX_SESSIONS);
    cut |= left_out > 0;

    let mut findings = Vec::new();
    let (mut results, mut stopped, mut unknown, mut unread) = (0usize, 0usize, 0usize, 0usize);
    let mut error = None;
    for session in &sessions {
        let rows = match read(&EventQuery {
            limit: SESSION_ROWS,
            descending: true,
            session_id: Some((*session).to_string()),
            ..EventQuery::default()
        }) {
            Ok(page) => page.map(|page| page.events).unwrap_or_default(),
            Err(failed) => {
                unread += 1;
                error = Some(format!("the ledger could not be read: {}", failed.message));
                continue;
            }
        };
        let tail = tail_of(&rows, now_ms);
        results += tail.results;
        let peer = peers
            .iter()
            .filter(|peer| {
                peer.record
                    .provider_session_id
                    .as_deref()
                    .is_some_and(|held| held.eq_ignore_ascii_case(session))
            })
            .min_by_key(|peer| is_at_rest(peer));
        for (command, failing) in &tail.failing {
            if failing.count < config.max_consecutive_retries {
                continue;
            }
            // It gave up, or waits for a person: failed, but not in a loop.
            if peer.is_some_and(is_at_rest) {
                stopped += 1;
                continue;
            }
            if peer.is_none() && now_ms.saturating_sub(failing.last_ms) > PEER_STALE_MS {
                unknown += 1;
                continue;
            }
            findings.push(finding(
                session,
                peer,
                command,
                failing,
                now_ms,
                config.max_consecutive_retries,
            ));
        }
    }

    let mut reason = if sessions.is_empty() {
        "the ledger has no agent command of the last day".to_string()
    } else if results == 0 {
        format!(
            "no result of a command was recorded in the last day, in {} sessions",
            sessions.len() - unread
        )
    } else {
        format!(
            "{results} command results of the last day read from the ledger, in {} sessions",
            sessions.len() - unread
        )
    };
    for (count, what) in [
        (stopped, "loops left out: their agent has stopped"),
        (
            unknown,
            "loops left out: no running agent is known for their session",
        ),
        (left_out, "older sessions not read"),
        (unread, "sessions could not be read"),
    ] {
        if count > 0 {
            reason.push_str(&format!("; {count} {what}"));
        }
    }
    if cut && left_out == 0 {
        reason.push_str("; older commands of the last day were not read");
    }
    RetryScan {
        detector: DetectorReport::new(
            WatchdogFindingKind::RetryLoop,
            findings.len(),
            results > 0,
            reason,
        ),
        findings,
        cut,
        error,
    }
}

#[cfg(test)]
#[path = "retry_loops_tests.rs"]
mod tests;
