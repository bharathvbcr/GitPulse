// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP side of causal tracing: why a step failed, and how a replay of it went. What a suspect
//! is, and when replays settle one, is in [`crate::trace`].

use super::handoff_tools::gate;
use super::{a2a, repo_spec, tool_args, Spec};
use crate::trace::links::MAX_ID_BYTES;
use crate::trace::report::{self, NewTrial, Selectors};
use serde_json::{json, Value};

/// A link is its kind, a colon and an id.
const MAX_LINK_BYTES: usize = MAX_ID_BYTES + 16;

/// What a suspect can be, as `crate::trace::analyze::Category` names it.
pub(super) const CATEGORIES: &[&str] = &[
    "prompt",
    "tool_schema",
    "tool_call",
    "memory",
    "model",
    "permission",
    "handoff",
    "statement",
    "code",
    "environment",
];

tool_args! {
    pub(crate) struct FailureAnalysisArgs {
        repo_path: String = repo_spec(),
        event_ulid: Option<String> = Spec::bytes(
            "Examine this ledger event (the ulid of a waylode_ledger_events row, or a step as this tool names it: event:<ulid>). Give at most one of event_ulid, session_id, handoff_id and campaign_id; none means the newest recorded failure",
            1,
            MAX_ID_BYTES,
        ),
        session_id: Option<String> = Spec::bytes(
            "Examine the newest failed step of this agent session: its id, or a registered peer's peer_id, callsign or role",
            1,
            MAX_ID_BYTES,
        ),
        subagent_id: Option<String> = Spec::bytes(
            "Examine only this subagent of the session; needs session_id. The subagents of a Claude Code session share its session id",
            1,
            MAX_ID_BYTES,
        ),
        handoff_id: Option<String> = Spec::bytes(
            "Examine the work of this handoff or kickoff: what its receiver failed at, or else the handoff. The step handoff:<id>, as this tool names it, is the handoff itself",
            1,
            MAX_ID_BYTES,
        ),
        campaign_id: Option<String> = Spec::bytes(
            "Examine this campaign: its first failed step, or the one that node_id or campaign:<campaign>/<step>, as this tool names it, means",
            1,
            MAX_ID_BYTES,
        ),
        node_id: Option<String> = Spec::bytes(
            "The campaign step to examine; needs campaign_id",
            1,
            MAX_ID_BYTES,
        ),
    }
}

tool_args! {
    pub(crate) struct ReplayOutcomeArgs {
        repo_path: String = repo_spec(),
        recorded_by: String = Spec::bytes(
            "Who reports the replay: the caller's own peer_id, callsign or role",
            1,
            128,
        ),
        failure: String = Spec::bytes(
            "The failure that was replayed: failure.step of waylode_failure_analysis, or the ulid of the failed ledger event",
            1,
            MAX_LINK_BYTES,
        ),
        changed: String = Spec::one_of(
            "The category of the suspect whose input was changed. For a baseline, the suspect it was run for; it counts as a control for every suspect of the failure",
            CATEGORIES,
        ),
        step: Option<String> = Spec::bytes(
            "The suspect's step, as waylode_failure_analysis gives it. Needed when its category has more than one suspect",
            1,
            MAX_LINK_BYTES,
        ),
        baseline: Option<bool> = Spec::flag(
            "True for a replay with nothing changed, which shows how often the step fails anyway (default false)",
        ),
        passed: bool = Spec::flag("Whether the step passed this time"),
        run: String = Spec::bytes(
            "A name of your own for this run, such as its session id, in one line. Each run is recorded once",
            1,
            MAX_ID_BYTES,
        ),
    }
}

/// `waylode_failure_analysis`: what may have made a step fail.
pub(super) fn handle_failure_analysis(a: FailureAnalysisArgs) -> Result<Value, String> {
    report::failure_analysis(
        &a.repo_path,
        Selectors {
            event_ulid: a.event_ulid,
            session_id: a.session_id,
            subagent_id: a.subagent_id,
            handoff_id: a.handoff_id,
            campaign_id: a.campaign_id,
            node_id: a.node_id,
        },
    )
}

/// `waylode_replay_outcome`: one replay, as its caller reports it. A caller that can be seen to be
/// somebody else is refused; one that cannot be seen is taken at its word, and the answer says so.
pub(super) fn handle_replay_outcome(a: ReplayOutcomeArgs) -> Result<Value, String> {
    gate(&a.repo_path, &a.recorded_by)?;
    let caller = a2a::require_actor(&a.repo_path, &a.recorded_by)?;
    let mut answer = report::record_replay(
        &a.repo_path,
        NewTrial {
            failure: a.failure,
            changed: a.changed,
            step: a.step,
            baseline: a.baseline.unwrap_or(false),
            passed: a.passed,
            run: a.run,
            recorded_by: caller.peer_id,
        },
    )?;
    answer["recorded_by_identity"] = json!(if caller.proven {
        "proven"
    } else {
        "self-asserted"
    });
    Ok(answer)
}

#[cfg(test)]
#[path = "trace_tools_tests.rs"]
mod tests;
