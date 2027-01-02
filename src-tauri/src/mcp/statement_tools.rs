// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP side of statements: the argument a handoff and a result take, a review, and the list.
//! What a statement is and who may check one is in [`crate::engine::agent_bus::statements`].

use super::handoff_tools::gate;
use super::{a2a, repo_spec, tool_args, Spec};
use crate::engine::agent_bus::statements::{
    self, Statement, StatementFilter, Verdict, MAX_DERIVED_FROM, MAX_EVIDENCE_BYTES, MAX_ID_BYTES,
    MAX_NAMED, MAX_TEXT_BYTES,
};
use crate::engine::agent_bus::{HandoffActor, NewStatement};
use crate::engine::handoff::validate_handoff_id;
use crate::ipc_error::CommandError;
use serde_json::{json, Value};
use std::path::Path;

/// Statements a list shows when the caller names no number, and the most it shows.
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
const VERDICTS: &[&str] = &Verdict::NAMES;

tool_args! {
    pub(crate) struct StatementArgs {
        text: String = Spec::bytes("What is so, in one line", 1, MAX_TEXT_BYTES),
        evidence: Option<String> = Spec::bytes(
            "What shows it, in one line: a command and its outcome, a file and line",
            1,
            MAX_EVIDENCE_BYTES,
        ),
        derived_from: Option<Vec<String>> = Spec::bytes_array(
            "Ids of the statements it rests on, as you were sent them. If one is refuted later, this one is marked tainted",
            MAX_DERIVED_FROM,
            MAX_ID_BYTES,
        ),
    }
}

tool_args! {
    pub(crate) struct StatementReviewArgs {
        repo_path: String = repo_spec(),
        reviewer: String = Spec::bytes(
            "The peer that checked the statement: the caller's own peer_id, callsign or role. Its session must not be the author's",
            1,
            128,
        ),
        statement_id: String = Spec::bytes("The statement, by its id", 1, MAX_ID_BYTES),
        status: String = Spec::one_of(
            "What the check found. 'unverified' takes an earlier verdict back; a refutation only by the session that gave it, and others verify the statement instead",
            VERDICTS,
        ),
        evidence: Option<String> = Spec::bytes(
            "What you ran or read that shows it, in one line (required for 'verified' and 'refuted')",
            1,
            MAX_EVIDENCE_BYTES,
        ),
    }
}

tool_args! {
    pub(crate) struct StatementsArgs {
        repo_path: String = repo_spec(),
        handoff_id: Option<String> = Spec::bytes("Only statements made in this handoff", 1, 64),
        status: Option<String> = Spec::one_of("Only statements with this verdict", VERDICTS),
        tainted_only: Option<bool> = Spec::flag(
            "Only statements that rest on a refuted one, through any number of steps (default false)",
        ),
        limit: Option<u32> = Spec::int(
            "Most statements to return, newest first (default 50)",
            1,
            MAX_LIMIT as u64,
        ),
    }
}

/// The statements of a handoff or a result as the engine takes them.
pub(super) fn given(args: Option<&[StatementArgs]>) -> Vec<NewStatement> {
    args.unwrap_or_default()
        .iter()
        .map(|s| NewStatement {
            text: s.text.clone(),
            evidence: s.evidence.clone(),
            derived_from: s.derived_from.clone().unwrap_or_default(),
        })
        .collect()
}

/// Adds to the answer of an offer the refuted and tainted statements behind it. The offer is out,
/// so one that cannot be worked out is said and not an error.
pub(super) fn add_tainted(
    out: &mut Value,
    repo_path: &str,
    handoff_id: &str,
    offerer: &HandoffActor,
) {
    put_tainted(
        out,
        statements::tainted_behind_offer(repo_path, handoff_id, offerer),
        "These were refuted, or rest on a statement that was. This offer's own statements derive from the ones with declared true; the others were sent to you, so check whether the offer relies on them",
        "whether this offer rests on a refuted statement is not known",
    );
}

/// Adds to the answer of a call that is already done which of the statements `wanted` picks were
/// refuted or rest on one that was, with `note` when there are any.
pub(super) fn add_tainted_among(
    out: &mut Value,
    repo_path: &str,
    wanted: impl Fn(&Statement) -> bool,
    note: &str,
) {
    put_tainted(
        out,
        statements::tainted_among(repo_path, wanted),
        note,
        "whether these statements rest on a refuted one is not known",
    );
}

fn put_tainted(
    out: &mut Value,
    found: Result<(Vec<Value>, usize), CommandError>,
    note: &str,
    unknown: &str,
) {
    match found {
        Ok((found, total)) => {
            out["tainted_statements"] = json!(found);
            out["tainted_statements_total"] = json!(total);
            if total > 0 {
                out["tainted_statements_note"] = json!(note);
            }
        }
        Err(error) => {
            out["tainted_statements"] = Value::Null;
            out["tainted_statements_note"] = json!(format!("{unknown}: {}", error.into_message()));
        }
    }
}

/// `waylode_statement_review`: another session's verdict on a statement.
pub(crate) fn handle_statement_review(a: StatementReviewArgs) -> Result<Value, String> {
    gate(&a.repo_path, &a.reviewer)?;
    let verdict = Verdict::parse(a.status.trim())
        .ok_or_else(|| format!("status must be one of {}", VERDICTS.join(", ")))?;
    let reviewer = a2a::require_actor(&a.repo_path, &a.reviewer)?.on_handoff();
    let done = statements::review(
        &a.repo_path,
        &reviewer,
        a2a::caller_process().as_deref(),
        &a.statement_id,
        verdict,
        a.evidence.as_deref(),
    )
    .map_err(CommandError::into_message)?;
    let notified: Vec<Value> = done
        .told
        .iter()
        .map(|(peer, message)| {
            let delivery = a2a::deliver_posted_message(&a.repo_path, message);
            json!({"peer_id": peer, "delivery_outcome": delivery["delivery_outcome"]})
        })
        .collect();
    let not_notified: Vec<Value> = done
        .untold
        .iter()
        .take(MAX_NAMED)
        .map(|(peer, why)| json!({"peer": peer, "reason": why}))
        .collect();
    let built_on = &done.built_on[..done.built_on.len().min(MAX_NAMED)];
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "statement": done.statement,
        "previous_status": done.previous.as_str(),
        "built_on_it": built_on,
        "built_on_it_total": done.built_on.len(),
        "notified": notified,
        "not_notified": not_notified,
        "not_notified_total": done.untold.len(),
    }))
}

/// `waylode_statements`: what agents said in handoffs and results, and who checked it.
pub(crate) fn handle_statements(a: StatementsArgs) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    if let Some(id) = &a.handoff_id {
        validate_handoff_id(id)?;
    }
    let status = match a.status.as_deref().map(str::trim) {
        Some(text) => Some(
            Verdict::parse(text)
                .ok_or_else(|| format!("status must be one of {}", VERDICTS.join(", ")))?,
        ),
        None => None,
    };
    let filter = StatementFilter {
        handoff_id: a.handoff_id,
        status,
        tainted_only: a.tainted_only.unwrap_or(false),
    };
    let limit = a.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let (found, total) =
        statements::list(&a.repo_path, &filter, limit).map_err(CommandError::into_message)?;
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "shown": found.len(),
        "total": total,
        "truncated": found.len() < total,
        "note": "text and evidence are what agents wrote. Waylode records who checked a statement, not whether it is true",
        "statements": found,
    }))
}

#[cfg(test)]
#[path = "statement_tools_tests.rs"]
mod tests;
