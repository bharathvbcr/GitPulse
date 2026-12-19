// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic stall, retry-loop, edit-oscillation, and scope-drift watchdog.
//!
//! Pure, zero-LLM, bit-for-bit deterministic evaluation backed by `BTreeMap` and
//! `BTreeSet` so findings are independent of hash-map iteration order.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Default stale-heartbeat threshold: 2 × `PEER_HEARTBEAT_WRITE_MIN_MS` (60s),
/// replacing the 4-hour `LANE_CLAIM_TTL_MS` wait for stall visibility.
pub const DEFAULT_STALE_HEARTBEAT_MS: u64 = 60_000;
/// Default consecutive failing edit/retry threshold before flagging a retry loop.
pub const DEFAULT_RETRY_LOOP_THRESHOLD: u32 = 3;
/// Default rolling file-hash window kept per file to detect `A -> B -> A` ping-pong.
pub const DEFAULT_OSCILLATION_WINDOW: usize = 6;
/// Hard cap on tracked files per lane/node to bound persisted state size.
pub const MAX_TRACKED_FILES_PER_SUBJECT: usize = 256;

/// Configuration thresholds for the deterministic watchdog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogConfig {
    /// Maximum allowed age (ms) since the last heartbeat before flagging `StaleHeartbeat`.
    pub stale_heartbeat_ms: u64,
    /// Consecutive failing attempts/retries before flagging `RetryLoop`.
    pub max_consecutive_retries: u32,
    /// Rolling per-file hash window length (minimum 3 to detect `A -> B -> A`).
    pub oscillation_window: usize,
    /// Whether tripping a watchdog threshold should also request a node-pause transition
    /// (in `CampaignDagSupervisor`) without mutating working trees or Git refs.
    pub pause_on_trip: bool,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stale_heartbeat_ms: DEFAULT_STALE_HEARTBEAT_MS,
            max_consecutive_retries: DEFAULT_RETRY_LOOP_THRESHOLD,
            oscillation_window: DEFAULT_OSCILLATION_WINDOW,
            pause_on_trip: false,
        }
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
    /// File content hash oscillated (`A -> B -> A`, `A != B`) within rolling window.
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

/// Structured watchdog finding emitted for a stalled, looping, oscillating, or drifting subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogFinding {
    pub subject_id: String,
    pub kind: WatchdogFindingKind,
    pub severity: WatchdogSeverity,
    pub detail: String,
    pub evidence: Vec<String>,
    pub detected_at_ms: u64,
    /// Deterministic SHA-256 hex prefix for deduplicating advisories.
    pub fingerprint: String,
}

/// Rolling per-lane or per-node telemetry observed by the deterministic watchdog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWatchdogTelemetry {
    pub last_heartbeat_ms: u64,
    pub consecutive_retries: u32,
    /// Rolling recent content hashes per relative file path.
    pub file_hash_history: BTreeMap<String, VecDeque<String>>,
    /// Distinct relative file paths touched by this lane/node.
    pub touched_files: BTreeSet<String>,
}

impl LaneWatchdogTelemetry {
    pub fn new(now_ms: u64) -> Self {
        Self {
            last_heartbeat_ms: now_ms,
            consecutive_retries: 0,
            file_hash_history: BTreeMap::new(),
            touched_files: BTreeSet::new(),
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
        let norm = normalize_rel_path(file_path);
        if norm.is_empty() {
            return;
        }
        if self.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
            || self.touched_files.contains(&norm)
        {
            self.touched_files.insert(norm.clone());
        }
        let max_len = window.max(3);
        if self.file_hash_history.len() < MAX_TRACKED_FILES_PER_SUBJECT
            || self.file_hash_history.contains_key(&norm)
        {
            let hist = self.file_hash_history.entry(norm).or_default();
            // Coalesce identical back-to-back hashes (no-op saves are not oscillation).
            if hist.back().map(String::as_str) != Some(content_hash) {
                if hist.len() >= max_len {
                    hist.pop_front();
                }
                hist.push_back(content_hash.to_string());
            }
        }
    }
}

/// Normalizes a relative path (`./`, leading `/`, backslashes) for deterministic matching.
pub fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = replaced
        .trim_start_matches("./")
        .trim_start_matches('/');
    stripped.to_string()
}

/// Returns `true` when `file_path` falls inside at least one scope entry in `allowed_scopes`.
///
/// Scope entries ending with `/` match any file under that directory prefix; other entries
/// match either the exact file path or a directory prefix (`scope + "/"`).
pub fn file_within_scopes(file_path: &str, allowed_scopes: &[String]) -> bool {
    if allowed_scopes.is_empty() {
        return true;
    }
    let norm_file = normalize_rel_path(file_path);
    if norm_file.is_empty() {
        return true;
    }
    for raw_scope in allowed_scopes {
        let norm_scope = normalize_rel_path(raw_scope);
        if norm_scope.is_empty() || norm_scope == "." || norm_scope == "*" {
            return true;
        }
        if let Some(dir_prefix) = norm_scope.strip_suffix('/') {
            if norm_file == dir_prefix || norm_file.starts_with(&format!("{dir_prefix}/")) {
                return true;
            }
        } else if norm_file == norm_scope || norm_file.starts_with(&format!("{norm_scope}/")) {
            return true;
        }
    }
    false
}

fn has_oscillation(history: &VecDeque<String>) -> bool {
    if history.len() < 3 {
        return false;
    }
    // Check for any A -> B -> A ping-pong triple (A != B) in the rolling window.
    for i in 2..history.len() {
        if history[i] == history[i - 2] && history[i] != history[i - 1] {
            return true;
        }
    }
    false
}

fn compute_fingerprint(subject_id: &str, kind: WatchdogFindingKind, evidence: &[String]) -> String {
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

/// Deterministically evaluates a single lane/node's telemetry against `allowed_scopes`
/// and `config`, returning zero or more structured [`WatchdogFinding`]s.
pub fn evaluate_telemetry(
    subject_id: &str,
    telemetry: &LaneWatchdogTelemetry,
    allowed_scopes: &[String],
    now_ms: u64,
    config: &WatchdogConfig,
) -> Vec<WatchdogFinding> {
    let mut findings = Vec::new();

    // 1. Stale heartbeat / idle stall check (2 heartbeat windows = 60s default vs 4h TTL).
    let heartbeat_age_ms = now_ms.saturating_sub(telemetry.last_heartbeat_ms);
    if telemetry.last_heartbeat_ms > 0 && heartbeat_age_ms > config.stale_heartbeat_ms {
        let evidence = vec![
            format!("last_heartbeat_ms={}", telemetry.last_heartbeat_ms),
            format!("age_ms={heartbeat_age_ms}"),
            format!("threshold_ms={}", config.stale_heartbeat_ms),
        ];
        // Quantize stale bucket by threshold window so fingerprint stays stable within a window
        // and only re-fires if the stall crosses another window boundary.
        let window_bucket = heartbeat_age_ms / config.stale_heartbeat_ms.max(1);
        let fp_evidence = vec![
            format!("last_heartbeat_ms={}", telemetry.last_heartbeat_ms),
            format!("window_bucket={window_bucket}"),
        ];
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            kind: WatchdogFindingKind::StaleHeartbeat,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "Subject '{subject_id}' heartbeat stale for {heartbeat_age_ms}ms (threshold {}ms)",
                config.stale_heartbeat_ms
            ),
            evidence,
            detected_at_ms: now_ms,
            fingerprint: compute_fingerprint(
                subject_id,
                WatchdogFindingKind::StaleHeartbeat,
                &fp_evidence,
            ),
        });
    }

    // 2. Consecutive retry loop check.
    if config.max_consecutive_retries > 0
        && telemetry.consecutive_retries >= config.max_consecutive_retries
    {
        let evidence = vec![
            format!("consecutive_retries={}", telemetry.consecutive_retries),
            format!("threshold={}", config.max_consecutive_retries),
        ];
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            kind: WatchdogFindingKind::RetryLoop,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "Subject '{subject_id}' hit {} consecutive retries (threshold {})",
                telemetry.consecutive_retries, config.max_consecutive_retries
            ),
            fingerprint: compute_fingerprint(
                subject_id,
                WatchdogFindingKind::RetryLoop,
                &evidence,
            ),
            evidence,
            detected_at_ms: now_ms,
        });
    }

    // 3. Rolling file-hash edit oscillation check (A -> B -> A ping-pong).
    let mut oscillating_files = Vec::new();
    for (file, hist) in &telemetry.file_hash_history {
        if has_oscillation(hist) {
            let chain: Vec<&str> = hist.iter().map(String::as_str).collect();
            oscillating_files.push(format!("{file}:{}", chain.join("->")));
        }
    }
    if !oscillating_files.is_empty() {
        findings.push(WatchdogFinding {
            subject_id: subject_id.to_string(),
            kind: WatchdogFindingKind::EditOscillation,
            severity: WatchdogSeverity::Warning,
            detail: format!(
                "Subject '{subject_id}' oscillating edits on {} file(s)",
                oscillating_files.len()
            ),
            fingerprint: compute_fingerprint(
                subject_id,
                WatchdogFindingKind::EditOscillation,
                &oscillating_files,
            ),
            evidence: oscillating_files,
            detected_at_ms: now_ms,
        });
    }

    // 4. Out-of-cone / out-of-lease scope drift check.
    if !allowed_scopes.is_empty() {
        let drifted: Vec<String> = telemetry
            .touched_files
            .iter()
            .filter(|f| !file_within_scopes(f, allowed_scopes))
            .cloned()
            .collect();
        if !drifted.is_empty() {
            findings.push(WatchdogFinding {
                subject_id: subject_id.to_string(),
                kind: WatchdogFindingKind::ScopeDrift,
                severity: WatchdogSeverity::Critical,
                detail: format!(
                    "Subject '{subject_id}' edited {} file(s) outside declared scope",
                    drifted.len()
                ),
                fingerprint: compute_fingerprint(
                    subject_id,
                    WatchdogFindingKind::ScopeDrift,
                    &drifted,
                ),
                evidence: drifted,
                detected_at_ms: now_ms,
            });
        }
    }

    findings
}
