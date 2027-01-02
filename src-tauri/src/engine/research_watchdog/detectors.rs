// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What each detector could say, and the sweep over what the agent bus knows.
//!
//! A stall is only reported for an agent something was heard from: recorded telemetry, or a
//! peer record that Waylode's hooks keep. The time of a file claim is not a sign of life, and an
//! agent between turns or waiting for a person is not stuck. What could not be judged is counted in
//! the detector's reason, never passed off as fine.

use super::watchdog::{
    evaluate_lanes_sweep, stale_finding, LaneWatchdogInput, LaneWatchdogTelemetry, WatchdogConfig,
    WatchdogFinding, WatchdogFindingKind, WatchdogSeverity, WatchdogSweepReport,
};
use super::WatchdogError;
use crate::engine::agent_bus::watchdog::peer_called;
use crate::engine::agent_bus::{AgentLaneClaim, ReconciledPeer};
use crate::insights::live_sessions::normalize_registry_status;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// How long a working agent may be silent when all there is to go by is its peer record. The
/// record moves when a tool call ends, and one foreground command may run for ten minutes.
pub const PEER_STALE_MS: u64 = 15 * 60_000;
/// Telemetry older than this is of an agent that is gone, not of one that is stuck.
pub const RECENT_MS: u64 = 24 * 60 * 60_000;

/// [`WatchdogFinding::source`] of a finding that rests on a peer record.
pub const SOURCE_PEER: &str = "peer_record";
/// [`WatchdogFinding::source`] of a finding that rests on ledger rows.
pub const SOURCE_LEDGER: &str = "ledger";

/// Most findings in an answer.
pub const MAX_ANSWER_FINDINGS: usize = 64;
/// Most entries of each list of a finding in an answer.
const MAX_ANSWER_ENTRIES: usize = 16;
/// Most characters of a finding's text, and of one entry of its lists, in an answer.
const MAX_ANSWER_CHARS: usize = 400;

/// What a detector could say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectorStatus {
    /// It had data and found nothing.
    Ok,
    Findings,
    /// It had nothing to judge. This is not `ok`.
    NoData,
}

/// One detector's part of the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectorReport {
    /// A [`WatchdogFindingKind`], in its own word.
    pub detector: String,
    pub status: DetectorStatus,
    /// What it read, and what it could not judge.
    pub reason: String,
}

impl DetectorReport {
    #[must_use]
    pub fn new(
        kind: WatchdogFindingKind,
        findings: usize,
        had_data: bool,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            detector: kind.as_str().to_string(),
            status: match (findings, had_data) {
                (1.., _) => DetectorStatus::Findings,
                (0, true) => DetectorStatus::Ok,
                (0, false) => DetectorStatus::NoData,
            },
            reason: reason.into(),
        }
    }

    /// Joins what two sources say for the same detector.
    fn join(&mut self, other: Self) {
        let rank = |status| match status {
            DetectorStatus::NoData => 0,
            DetectorStatus::Ok => 1,
            DetectorStatus::Findings => 2,
        };
        match rank(other.status).cmp(&rank(self.status)) {
            // What one source lacks is not worth a word beside what the other has.
            Ordering::Greater if self.status == DetectorStatus::NoData => *self = other,
            Ordering::Less if other.status == DetectorStatus::NoData => {}
            order => {
                if order == Ordering::Greater {
                    self.status = other.status;
                }
                self.reason = format!("{}; {}", self.reason, other.reason);
            }
        }
    }
}

/// Whether the agent is known not to be in a turn of its own: between turns, waiting for a person,
/// or over.
#[must_use]
pub(crate) fn is_at_rest(peer: &ReconciledPeer) -> bool {
    let state = peer.turn_state();
    state == "exited"
        || matches!(
            normalize_registry_status(state),
            "idle" | "done" | "blocked"
        )
        || matches!(peer.liveness.as_str(), "exited" | "resumable" | "dormant")
}

/// "`count` `what`", for a count that is not zero.
fn counted(parts: &[(usize, &str)]) -> String {
    let parts: Vec<String> = parts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    parts.join(", ")
}

/// The sweep over claims, recorded telemetry and peers. Pure, but for `last_row`, which is asked
/// for the time of the newest ledger row of a session that is about to be called stuck.
pub(crate) fn bus_sweep(
    claims: &[AgentLaneClaim],
    mut telemetry: BTreeMap<String, LaneWatchdogTelemetry>,
    peers: &[ReconciledPeer],
    now_ms: u64,
    config: &WatchdogConfig,
    last_row: &dyn Fn(&str) -> Option<u64>,
) -> Result<WatchdogSweepReport, WatchdogError> {
    let mut inputs = Vec::with_capacity(claims.len() + telemetry.len());
    let mut heard_of: BTreeSet<&str> = BTreeSet::new();
    let (mut recorded, mut resting, mut old, mut claims_only) = (0usize, 0usize, 0usize, 0usize);
    let (mut retries, mut hashes, mut scoped) = (0usize, 0usize, 0usize);

    // The telemetry of an agent, as far as it may be judged.
    let mut judged = |id: &str, mut known: LaneWatchdogTelemetry, scoped_by_claim: bool| {
        let peer = peer_called(peers, id);
        let at_rest = peer.is_some_and(is_at_rest);
        let working = peer.is_some_and(|peer| peer.liveness == "live") && !at_rest;
        if !working && now_ms.saturating_sub(known.last_heartbeat_ms) > RECENT_MS {
            old += 1;
            return None;
        }
        if let Some(peer) = peer {
            heard_of.insert(peer.record.peer_id.as_str());
        }
        if at_rest {
            resting += 1;
            known.last_heartbeat_ms = 0;
        } else {
            recorded += 1;
        }
        retries += usize::from(known.consecutive_retries > 0);
        hashes += usize::from(!known.file_hash_history.is_empty());
        scoped += usize::from(
            !known.touched_files.is_empty() && (scoped_by_claim || !known.lease_scopes.is_empty()),
        );
        Some(known)
    };

    for lane in claims {
        let sparse_cone = if lane.sparse_cone.is_empty() {
            lane.claimed_files.clone()
        } else {
            lane.sparse_cone.clone()
        };
        let known = telemetry.remove(&lane.agent_id);
        claims_only += usize::from(known.is_none());
        let known = known.and_then(|known| judged(&lane.agent_id, known, !sparse_cone.is_empty()));
        // No heartbeat, so nothing that could be stale: a claim says when it was written.
        let known = known.unwrap_or_default();
        inputs.push(LaneWatchdogInput {
            subject_id: lane.agent_id.clone(),
            branch: Some(lane.branch.clone()),
            lease_scopes: known.lease_scopes.clone(),
            telemetry: known,
            sparse_cone,
        });
    }
    for (agent_id, known) in telemetry {
        let Some(known) = judged(&agent_id, known, false) else {
            continue;
        };
        inputs.push(LaneWatchdogInput {
            subject_id: agent_id,
            branch: known.branch.clone(),
            lease_scopes: known.lease_scopes.clone(),
            telemetry: known,
            sparse_cone: Vec::new(),
        });
    }

    let mut report = evaluate_lanes_sweep(&inputs, now_ms, config)?;

    let threshold_ms = config.stale_heartbeat_ms.max(PEER_STALE_MS);
    let (mut working, mut unconfirmed) = (0usize, 0usize);
    let mut stalled: Vec<WatchdogFinding> = Vec::new();
    for peer in peers {
        // `working` in the record is written by the hooks that run at each tool call, so the
        // record's time is that of the last one. Any other word is what a registration left.
        if heard_of.contains(peer.record.peer_id.as_str())
            || peer.liveness != "live"
            || peer.record.turn_state != "working"
            || peer.is_leftover()
        {
            continue;
        }
        match peer.seen.as_ref().and_then(|seen| seen.turn_state) {
            Some("working") => {}
            Some(_) => {
                resting += 1;
                continue;
            }
            // No hook runs when a host starts to wait for a permission, so without the host's own
            // word a wait for a person looks the same as a stall.
            None => {
                unconfirmed += 1;
                continue;
            }
        }
        working += 1;
        if !claims
            .iter()
            .any(|lane| lane.agent_id == peer.record.peer_id)
        {
            report.lanes_checked += 1;
        }
        let stale_since = |last_ms| {
            stale_finding(
                &peer.record.peer_id,
                peer.record.branch.clone(),
                last_ms,
                now_ms,
                threshold_ms,
            )
        };
        let heard_ms = peer.record.updated_at_ms;
        if stale_since(heard_ms).is_none() {
            continue;
        }
        let session = peer.record.provider_session_id.as_deref();
        let row_ms = session.and_then(last_row).unwrap_or(0);
        if let Some(finding) = stale_since(heard_ms.max(row_ms)) {
            let silent_min = finding.stale_for_ms.unwrap_or(0) / 60_000;
            stalled.push(WatchdogFinding {
                severity: WatchdogSeverity::Warning,
                detail: format!(
                    "working, but no tool call ended for {silent_min} min (threshold {} min, from the peer record); one long command looks the same",
                    threshold_ms / 60_000
                ),
                source: Some(SOURCE_PEER.to_string()),
                session_id: session.map(str::to_string),
                ..finding
            });
        }
    }
    report.add(stalled);

    let count = |kind: WatchdogFindingKind| {
        report
            .counts_by_kind
            .get(kind.as_str())
            .copied()
            .unwrap_or(0)
    };
    let stale = counted(&[
        (recorded, "with a recorded heartbeat"),
        (working, "working by their peer record"),
    ]);
    let not_judged = counted(&[
        (claims_only, "claims without a heartbeat"),
        (resting, "between turns or waiting for a person"),
        (
            unconfirmed,
            "working, whose host does not say whether they wait for a person",
        ),
        (old, "not heard of for a day"),
    ]);
    let reason = match (stale.is_empty(), not_judged.is_empty()) {
        (true, true) => "no agent has a recorded heartbeat".to_string(),
        (true, false) => format!("no agent could be judged: {not_judged}"),
        (false, true) => format!("agents judged: {stale}"),
        (false, false) => format!("agents judged: {stale}; not judged: {not_judged}"),
    };
    let telemetry_reason = |agents: usize, what: &str| {
        if agents == 0 {
            format!("no {what} recorded; only a research build records them")
        } else {
            format!("{what} recorded for {agents} agents")
        }
    };
    report.detectors = vec![
        DetectorReport::new(
            WatchdogFindingKind::StaleHeartbeat,
            count(WatchdogFindingKind::StaleHeartbeat),
            recorded + working > 0,
            reason,
        ),
        DetectorReport::new(
            WatchdogFindingKind::RetryLoop,
            count(WatchdogFindingKind::RetryLoop),
            retries > 0,
            telemetry_reason(retries, "retries"),
        ),
        DetectorReport::new(
            WatchdogFindingKind::EditOscillation,
            count(WatchdogFindingKind::EditOscillation),
            hashes > 0,
            telemetry_reason(hashes, "file hashes"),
        ),
        DetectorReport::new(
            WatchdogFindingKind::ScopeDrift,
            count(WatchdogFindingKind::ScopeDrift),
            scoped > 0,
            telemetry_reason(scoped, "edits under a declared scope"),
        ),
    ];
    Ok(report)
}

impl WatchdogSweepReport {
    /// A report of detectors that could not read what they judge.
    #[must_use]
    pub(crate) fn unread(now_ms: u64, why: &str) -> Self {
        let kinds = [
            WatchdogFindingKind::StaleHeartbeat,
            WatchdogFindingKind::RetryLoop,
            WatchdogFindingKind::EditOscillation,
            WatchdogFindingKind::ScopeDrift,
        ];
        Self {
            evaluated_at_ms: now_ms,
            lanes_checked: 0,
            flagged_lanes: 0,
            findings: Vec::new(),
            counts_by_kind: BTreeMap::new(),
            elapsed_us: 0,
            detectors: kinds
                .into_iter()
                .map(|kind| DetectorReport::new(kind, 0, false, format!("not read: {why}")))
                .collect(),
            findings_left_out: 0,
            telemetry_error: None,
        }
    }

    /// Says that the recorded telemetry could not be read, where the detectors that need it would
    /// say that there is none.
    pub(crate) fn telemetry_unread(&mut self, why: String) {
        for detector in &mut self.detectors {
            if detector.detector == WatchdogFindingKind::StaleHeartbeat.as_str() {
                detector
                    .reason
                    .push_str("; recorded heartbeats could not be read");
            } else {
                detector.reason = format!("recorded telemetry could not be read: {why}");
            }
        }
        self.telemetry_error = Some(why);
    }

    /// Adds what another source found, and what it says for its detector.
    pub(crate) fn join(&mut self, findings: Vec<WatchdogFinding>, said: DetectorReport) {
        self.add(findings);
        match self
            .detectors
            .iter_mut()
            .find(|own| own.detector == said.detector)
        {
            Some(own) => own.join(said),
            None => self.detectors.push(said),
        }
    }

    /// Cuts the report to a size that fits an answer, the most severe findings first, and counts
    /// what it cut.
    pub(crate) fn bound_for_answer(&mut self) {
        self.findings
            .sort_by_key(|finding| std::cmp::Reverse(finding.severity));
        self.findings_left_out = self.findings.len().saturating_sub(MAX_ANSWER_FINDINGS);
        self.findings.truncate(MAX_ANSWER_FINDINGS);
        for finding in &mut self.findings {
            clip(&mut finding.detail);
            for list in [
                &mut finding.evidence,
                &mut finding.oscillating_paths,
                &mut finding.out_of_scope_paths,
            ] {
                finding.left_out += list.len().saturating_sub(MAX_ANSWER_ENTRIES);
                list.truncate(MAX_ANSWER_ENTRIES);
                list.iter_mut().for_each(clip);
            }
        }
        for detector in &mut self.detectors {
            clip(&mut detector.reason);
        }
    }
}

/// Cuts `text` to [`MAX_ANSWER_CHARS`], with an ellipsis where it was cut.
pub(super) fn clip(text: &mut String) {
    if let Some((at, _)) = text.char_indices().nth(MAX_ANSWER_CHARS) {
        text.truncate(at);
        text.push('…');
    }
}

#[cfg(test)]
#[path = "detectors_tests.rs"]
mod tests;
