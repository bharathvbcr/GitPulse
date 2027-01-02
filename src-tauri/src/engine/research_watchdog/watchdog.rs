// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic stall, retry-loop, revert-safe edit-oscillation, and scope-drift
//! watchdog evaluation.
//!
//! Pure, zero-LLM, bit-for-bit deterministic evaluation backed exclusively by
//! `BTreeMap` and `BTreeSet`.

use super::{detectors::DetectorReport, oscillation, scope, WatchdogError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

/// Default heartbeat staleness threshold (60 seconds vs 4-hour `LANE_CLAIM_TTL_MS`).
pub const DEFAULT_STALE_HEARTBEAT_MS: u64 = 60_000;
/// Default consecutive failing retry threshold before flagging a retry loop.
pub const DEFAULT_MAX_CONSECUTIVE_RETRIES: u32 = 3;
/// Default rolling file-hash window size per path.
pub const DEFAULT_HASH_WINDOW_SIZE: usize = 8;
/// Default non-adjacent hash revisits required to flag an edit oscillation
/// (`A -> B -> A -> B` = 2 revisits; 0 false positives on linear edits or a single undo).
pub const DEFAULT_MIN_OSCILLATION_REVISITS: usize = 2;
/// Hard cap on tracked files per lane/node to bound persisted state size.
pub const MAX_TRACKED_FILES_PER_SUBJECT: usize = 256;

/// Configurable thresholds for the deterministic watchdog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogConfig {
    /// Maximum allowed age (ms) since the last heartbeat before flagging `StaleHeartbeat`.
    pub stale_heartbeat_ms: u64,
    /// Consecutive failing attempts/retries before flagging `RetryLoop`.
    pub max_consecutive_retries: u32,
    /// Rolling per-file hash window length (minimum 3).
    pub hash_window_size: usize,
    /// Minimum non-adjacent hash revisits required to flag `EditOscillation` (default 2).
    pub min_oscillation_revisits: usize,
    /// Whether tripping a watchdog threshold should also pause the node in
    /// `CampaignDagSupervisor` (releasing write leases without mutating working trees/refs).
    #[serde(default)]
    pub pause_on_trip: bool,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stale_heartbeat_ms: DEFAULT_STALE_HEARTBEAT_MS,
            max_consecutive_retries: DEFAULT_MAX_CONSECUTIVE_RETRIES,
            hash_window_size: DEFAULT_HASH_WINDOW_SIZE,
            min_oscillation_revisits: DEFAULT_MIN_OSCILLATION_REVISITS,
            pause_on_trip: false,
        }
    }
}

impl WatchdogConfig {
    pub fn validate(&self) -> Result<(), WatchdogError> {
        if self.stale_heartbeat_ms == 0 {
            return Err(WatchdogError::InvalidConfig(
                "stale_heartbeat_ms must be > 0".into(),
            ));
        }
        if self.max_consecutive_retries == 0 {
            return Err(WatchdogError::InvalidConfig(
                "max_consecutive_retries must be > 0".into(),
            ));
        }
        if self.hash_window_size < 3 {
            return Err(WatchdogError::InvalidConfig(
                "hash_window_size must be >= 3".into(),
            ));
        }
        if self.min_oscillation_revisits == 0 {
            return Err(WatchdogError::InvalidConfig(
                "min_oscillation_revisits must be > 0".into(),
            ));
        }
        Ok(())
    }
}

/// Deterministic failure/drift category detected by the watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogFindingKind {
    /// No heartbeat observed within `stale_heartbeat_ms` (default 60s).
    StaleHeartbeat,
    /// Consecutive retries/failures reached `max_consecutive_retries`.
    RetryLoop,
    /// File content hash oscillated (`A -> B -> A -> B`) within rolling window.
    EditOscillation,
    /// File edited outside declared `claimed_files`, `sparse_cone`, or `lease_scopes`.
    ScopeDrift,
}

impl WatchdogFindingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaleHeartbeat => "stale_heartbeat",
            Self::RetryLoop => "retry_loop",
            Self::EditOscillation => "edit_oscillation",
            Self::ScopeDrift => "scope_drift",
        }
    }
}

/// Severity of a deterministic watchdog finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogSeverity {
    Warning,
    Critical,
}

/// One rolling file-content hash observation for a lane or campaign node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHashSample {
    pub path: String,
    pub sha256: String,
    pub observed_at_ms: u64,
}

/// Canonical per-lane or per-node telemetry persisted in `watchdog.json` (schema v2)
/// and tracked inside `CampaignDagSupervisor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWatchdogTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub last_heartbeat_ms: u64,
    #[serde(default)]
    pub consecutive_retries: u32,
    /// Bounded rolling content hashes keyed by normalized relative file path.
    #[serde(default)]
    pub file_hash_history: BTreeMap<String, VecDeque<FileHashSample>>,
    /// Distinct normalized relative file paths touched by this lane/node.
    #[serde(default)]
    pub touched_files: BTreeSet<String>,
    /// Optional explicit lease scopes associated with this lane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lease_scopes: Vec<String>,
}

impl LaneWatchdogTelemetry {
    pub fn new(now_ms: u64) -> Self {
        Self {
            branch: None,
            last_heartbeat_ms: now_ms,
            consecutive_retries: 0,
            file_hash_history: BTreeMap::new(),
            touched_files: BTreeSet::new(),
            lease_scopes: Vec::new(),
        }
    }

    pub fn record_heartbeat(&mut self, now_ms: u64) {
        self.last_heartbeat_ms = self.last_heartbeat_ms.max(now_ms);
    }

    pub fn record_retry(&mut self, failed: bool, now_ms: u64) {
        self.record_heartbeat(now_ms);
        if failed {
            self.consecutive_retries = self.consecutive_retries.saturating_add(1);
        } else {
            self.consecutive_retries = 0;
        }
    }

    pub fn record_file_edit(
        &mut self,
        file_path: &str,
        content_hash: &str,
        now_ms: u64,
        window: usize,
    ) {
        self.record_heartbeat(now_ms);
        let trimmed_path = file_path.trim();
        if trimmed_path.is_empty() {
            return;
        }
        // Preserve raw invalid/traversal paths in `touched_files` so scope drift
        // still catches them, while normalizing valid repo-relative paths.
        let key =
            scope::normalize_rel_path(trimmed_path).unwrap_or_else(|_| trimmed_path.to_string());
        if self.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
            || self.touched_files.contains(&key)
        {
            self.touched_files.insert(key.clone());
        }
        let trimmed_hash = content_hash.trim();
        if trimmed_hash.is_empty() {
            return;
        }
        if self.file_hash_history.len() < MAX_TRACKED_FILES_PER_SUBJECT
            || self.file_hash_history.contains_key(&key)
        {
            let hist = self.file_hash_history.entry(key.clone()).or_default();
            oscillation::append_bounded_sample(
                hist,
                FileHashSample {
                    path: key,
                    sha256: trimmed_hash.to_string(),
                    observed_at_ms: now_ms,
                },
                window,
            );
        }
    }
}

/// Pure input snapshot for evaluating one active lane or campaign node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWatchdogInput {
    pub subject_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub telemetry: LaneWatchdogTelemetry,
    #[serde(default)]
    pub sparse_cone: Vec<String>,
    #[serde(default)]
    pub lease_scopes: Vec<String>,
}

/// Structured finding emitted when a deterministic watchdog rule fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogFinding {
    pub subject_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub kind: WatchdogFindingKind,
    pub severity: WatchdogSeverity,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    pub detected_at_ms: u64,
    /// Deterministic SHA-256 hex prefix for deduplicating advisories.
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_for_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oscillating_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_scope_paths: Vec<String>,
    /// What the finding rests on, when that is not recorded telemetry: `peer_record` or `ledger`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The agent session it is about, when the source names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Entries cut from this finding's lists for an answer.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub left_out: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Read-only report produced by a deterministic watchdog sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogSweepReport {
    pub evaluated_at_ms: u64,
    pub lanes_checked: usize,
    pub flagged_lanes: usize,
    pub findings: Vec<WatchdogFinding>,
    pub counts_by_kind: BTreeMap<String, usize>,
    pub elapsed_us: u64,
    /// What each detector could say. Empty for a sweep over given inputs, which cannot know what
    /// was not handed to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detectors: Vec<DetectorReport>,
    /// Findings cut from [`Self::findings`] for an answer. The counts above include them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub findings_left_out: usize,
    /// Why the recorded telemetry (`watchdog.json`) could not be read, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_error: Option<String>,
}

impl WatchdogSweepReport {
    /// Adds findings of another source and counts them.
    pub(super) fn add(&mut self, findings: Vec<WatchdogFinding>) {
        for finding in &findings {
            *self
                .counts_by_kind
                .entry(finding.kind.as_str().to_string())
                .or_insert(0) += 1;
        }
        self.findings.extend(findings);
        self.findings
            .sort_by(|a, b| (&a.subject_id, a.kind).cmp(&(&b.subject_id, b.kind)));
        let flagged: BTreeSet<&str> = self
            .findings
            .iter()
            .map(|finding| finding.subject_id.as_str())
            .collect();
        self.flagged_lanes = flagged.len();
    }
}

pub(super) fn compute_fingerprint(
    subject_id: &str,
    kind: WatchdogFindingKind,
    evidence: &[String],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(subject_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_str().as_bytes());
    for item in evidence {
        hasher.update(b"\0");
        hasher.update(item.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// The finding for a subject last heard of at `last_ms`, when that is `threshold_ms` ago or more.
/// `0` is no heartbeat, and so no finding.
pub(super) fn stale_finding(
    subject_id: &str,
    branch: Option<String>,
    last_ms: u64,
    now_ms: u64,
    threshold_ms: u64,
) -> Option<WatchdogFinding> {
    let stale_for_ms = now_ms.saturating_sub(last_ms);
    if last_ms == 0 || stale_for_ms < threshold_ms {
        return None;
    }
    let severity = if stale_for_ms >= threshold_ms.saturating_mul(2) {
        WatchdogSeverity::Critical
    } else {
        WatchdogSeverity::Warning
    };
    let window_bucket = stale_for_ms / threshold_ms.max(1);
    Some(WatchdogFinding {
        subject_id: subject_id.to_string(),
        branch,
        kind: WatchdogFindingKind::StaleHeartbeat,
        severity,
        detail: format!("no heartbeat for {stale_for_ms} ms (threshold {threshold_ms} ms)"),
        evidence: vec![
            format!("last_heartbeat_ms={last_ms}"),
            format!("age_ms={stale_for_ms}"),
            format!("threshold_ms={threshold_ms}"),
        ],
        detected_at_ms: now_ms,
        fingerprint: compute_fingerprint(
            subject_id,
            WatchdogFindingKind::StaleHeartbeat,
            &[
                format!("last_heartbeat_ms={last_ms}"),
                format!("window_bucket={window_bucket}"),
            ],
        ),
        stale_for_ms: Some(stale_for_ms),
        retry_count: None,
        oscillating_paths: Vec::new(),
        out_of_scope_paths: Vec::new(),
        source: None,
        session_id: None,
        left_out: 0,
    })
}

/// Deterministically evaluates a single lane/node's telemetry against declared
/// `sparse_cone` and `lease_scopes`, returning zero or more [`WatchdogFinding`]s.
pub fn evaluate_telemetry(
    subject_id: &str,
    branch: Option<&str>,
    telemetry: &LaneWatchdogTelemetry,
    sparse_cone: &[String],
    lease_scopes: &[String],
    now_ms: u64,
    config: &WatchdogConfig,
) -> Vec<WatchdogFinding> {
    let mut findings = Vec::new();
    let branch_owned = branch
        .map(str::to_string)
        .or_else(|| telemetry.branch.clone());

    // 1. Stale heartbeat / idle stall check (<= 60s default vs 4-hour LANE_CLAIM_TTL_MS).
    findings.extend(stale_finding(
        subject_id,
        branch_owned.clone(),
        telemetry.last_heartbeat_ms,
        now_ms,
        config.stale_heartbeat_ms,
    ));

    // 2. Consecutive failing retry-loop check.
    if config.max_consecutive_retries > 0
        && telemetry.consecutive_retries >= config.max_consecutive_retries
    {
        let evidence = vec![
            format!("consecutive_retries={}", telemetry.consecutive_retries),
            format!("threshold={}", config.max_consecutive_retries),
        ];
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            branch: branch_owned.clone(),
            kind: WatchdogFindingKind::RetryLoop,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "{} consecutive failing retries (threshold {})",
                telemetry.consecutive_retries, config.max_consecutive_retries
            ),
            fingerprint: compute_fingerprint(subject_id, WatchdogFindingKind::RetryLoop, &evidence),
            evidence,
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: Some(telemetry.consecutive_retries),
            oscillating_paths: Vec::new(),
            out_of_scope_paths: Vec::new(),
            source: None,
            session_id: None,
            left_out: 0,
        });
    }

    // 3. Revert-safe rolling file-hash oscillation check (min_revisits = 2 -> A->B->A->B).
    let oscillating_paths = oscillation::detect_oscillating_paths(
        &telemetry.file_hash_history,
        config.hash_window_size,
        config.min_oscillation_revisits,
    );
    if !oscillating_paths.is_empty() {
        let mut evidence = Vec::with_capacity(oscillating_paths.len());
        for path in &oscillating_paths {
            if let Some(hist) = telemetry.file_hash_history.get(path) {
                let chain: Vec<&str> = hist.iter().map(|s| s.sha256.as_str()).collect();
                evidence.push(format!("{path}:{}", chain.join("->")));
            } else {
                evidence.push(path.clone());
            }
        }
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            branch: branch_owned.clone(),
            kind: WatchdogFindingKind::EditOscillation,
            severity: WatchdogSeverity::Warning,
            detail: format!(
                "oscillating file hashes detected on {} path(s): {}",
                oscillating_paths.len(),
                oscillating_paths.join(", ")
            ),
            fingerprint: compute_fingerprint(
                subject_id,
                WatchdogFindingKind::EditOscillation,
                &evidence,
            ),
            evidence,
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: None,
            oscillating_paths,
            out_of_scope_paths: Vec::new(),
            source: None,
            session_id: None,
            left_out: 0,
        });
    }

    // 4. Out-of-cone / out-of-lease scope drift check.
    let out_of_scope_paths = scope::find_out_of_scope_paths(
        telemetry.touched_files.iter().map(String::as_str),
        sparse_cone,
        lease_scopes,
    );
    if !out_of_scope_paths.is_empty() {
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            branch: branch_owned,
            kind: WatchdogFindingKind::ScopeDrift,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "edits outside declared sparse_cone/lease_scopes on {} path(s): {}",
                out_of_scope_paths.len(),
                out_of_scope_paths.join(", ")
            ),
            fingerprint: compute_fingerprint(
                subject_id,
                WatchdogFindingKind::ScopeDrift,
                &out_of_scope_paths,
            ),
            evidence: out_of_scope_paths.clone(),
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: None,
            oscillating_paths: Vec::new(),
            out_of_scope_paths,
            source: None,
            session_id: None,
            left_out: 0,
        });
    }

    findings
}

/// Evaluates a set of lanes/nodes deterministically. Pure: it reads and writes nothing, so it
/// needs no runtime switch; what acts on its findings does.
pub fn evaluate_lanes_sweep(
    inputs: &[LaneWatchdogInput],
    now_ms: u64,
    config: &WatchdogConfig,
) -> Result<WatchdogSweepReport, WatchdogError> {
    config.validate()?;
    let started = Instant::now();

    let mut sorted_indices: Vec<usize> = (0..inputs.len()).collect();
    sorted_indices.sort_by(|&a, &b| inputs[a].subject_id.cmp(&inputs[b].subject_id));

    let mut findings = Vec::new();
    let mut flagged = BTreeSet::new();
    let mut counts_by_kind: BTreeMap<String, usize> = BTreeMap::new();

    for idx in sorted_indices {
        let input = &inputs[idx];
        let lane_findings = evaluate_telemetry(
            &input.subject_id,
            input.branch.as_deref(),
            &input.telemetry,
            &input.sparse_cone,
            &input.lease_scopes,
            now_ms,
            config,
        );
        if !lane_findings.is_empty() {
            flagged.insert(input.subject_id.clone());
            for finding in lane_findings {
                *counts_by_kind
                    .entry(finding.kind.as_str().to_string())
                    .or_insert(0) += 1;
                findings.push(finding);
            }
        }
    }

    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    Ok(WatchdogSweepReport {
        evaluated_at_ms: now_ms,
        lanes_checked: inputs.len(),
        flagged_lanes: flagged.len(),
        findings,
        counts_by_kind,
        elapsed_us,
        detectors: Vec::new(),
        findings_left_out: 0,
        telemetry_error: None,
    })
}
