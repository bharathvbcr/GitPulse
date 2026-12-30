// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded, debounced proactive collision push coordinator.
//!
//! Invokes [`crate::engine::agent_bus::scan_parallel_agent_radar`] on claim
//! mutations, dirty-worktree heartbeats, or configurable ticks, deduplicates
//! conflicts by `(lane_pair, conflict_key, revision_fingerprint)`, and pushes
//! concise advisories via `agent_bus` + `agent_mailbox` + `Request::AgentDeliver`.
//!
//! Enforces `WAYLODE_RESEARCH_WATCHDOG=1` (and respects
//! `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`), `0700`/`0600` permissions,
//! repository trust verification, and `DEFAULT_MAX_HOPS = 6`.

use crate::agent_mailbox::EnvelopeProvenance;
use crate::engine::agent_bus::{
    self, list_live_lanes, list_stored_peers, post_peer_message, scan_parallel_agent_radar,
    AgentLaneClaim, MessageOrigin, ParallelAgentRadarReport, PeerRecord, DEFAULT_MAX_HOPS,
};
use crate::engine::git_cli::{resolve_git_common_dir, validate_repo_git_safe};
use crate::engine::research_watchdog::{require_collision_push_enabled, WatchdogError};
use crate::mcp::a2a::deliver_agent_or_mailbox_fallback;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PUSH_STATE_FILE: &str = "push_watchdog_state.json";
const MAX_DEDUP_ENTRIES: usize = 512;
const ADVISORY_SENDER: &str = "waylode:radar-push";
const ADVISORY_KIND: &str = "collision_advisory";
const ADVISORY_THREAD_PREFIX: &str = "radar-collision";

/// Trigger that initiated a collision push scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushTrigger {
    ClaimMutation,
    DirtyHeartbeat,
    Tick,
}

/// Configuration for [`CollisionPushCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushCoordinatorConfig {
    /// Minimum milliseconds between consecutive radar scans (debounce).
    pub debounce_ms: u64,
    /// Interval between ticks when running a background loop.
    pub tick_interval_ms: u64,
    /// Hard cap on advisories emitted in a single push cycle.
    pub max_advisories_per_tick: usize,
    /// Hop ceiling enforced on all pushed advisories (clamped to `DEFAULT_MAX_HOPS`).
    pub max_hops: u32,
    /// Optional mailbox root override (used by tests/benchmarks; `None` uses default mailbox).
    pub mailbox_root: Option<PathBuf>,
}

impl Default for PushCoordinatorConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 500,
            tick_interval_ms: 2_000,
            max_advisories_per_tick: 16,
            max_hops: DEFAULT_MAX_HOPS,
            mailbox_root: None,
        }
    }
}

/// Canonical deduplication key for a detected collision advisory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ConflictDedupKey {
    pub lane_pair: (String, String),
    pub conflict_key: String,
    pub revision_fingerprint: String,
}

impl ConflictDedupKey {
    pub fn canonical_pair(a: &str, b: &str) -> (String, String) {
        if a <= b {
            (a.to_string(), b.to_string())
        } else {
            (b.to_string(), a.to_string())
        }
    }

    pub fn as_storage_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.lane_pair.0, self.lane_pair.1, self.conflict_key, self.revision_fingerprint
        )
    }
}

/// Record of one pushed collision advisory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushedAdvisory {
    pub dedup_key: ConflictDedupKey,
    pub to_peer: String,
    pub msg_id: String,
    pub channel: String,
    pub delivery_outcome: String,
    pub body_bytes: usize,
    pub mailbox_deposited: bool,
}

/// Summary of one [`CollisionPushCoordinator::poll_once`] execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushCycleOutcome {
    pub trigger: PushTrigger,
    pub debounced: bool,
    pub conflicts_detected: usize,
    pub advisories_pushed: Vec<PushedAdvisory>,
    pub duplicates_suppressed: usize,
    pub rate_limited: usize,
    pub scan_duration_us: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedPushState {
    last_scan_ms: u64,
    /// Map of `ConflictDedupKey::as_storage_key()` -> last emitted timestamp (ms).
    seen: BTreeMap<String, u64>,
}

/// Bounded, debounced collision push coordinator operating on a local Git repository.
#[derive(Debug, Clone)]
pub struct CollisionPushCoordinator {
    repo_path: String,
    config: PushCoordinatorConfig,
}

impl CollisionPushCoordinator {
    pub fn new(repo_path: impl Into<String>, config: PushCoordinatorConfig) -> Self {
        Self {
            repo_path: repo_path.into(),
            config,
        }
    }

    /// Executes one debounced radar scan and pushes deduplicated collision advisories.
    pub fn poll_once(
        &self,
        trigger: PushTrigger,
        now_ms: u64,
    ) -> Result<PushCycleOutcome, WatchdogError> {
        require_collision_push_enabled()?;
        let started = std::time::Instant::now();

        let repo = validate_repo_git_safe(&self.repo_path)
            .map_err(|e| WatchdogError::OperationFailed(e.message().to_string()))?;
        crate::repository_trust::require(&repo)
            .map_err(|e| WatchdogError::OperationFailed(e.message().to_string()))?;
        let state_path = push_state_path(&repo)?;
        let mut state = load_push_state(&state_path);

        if self.config.debounce_ms > 0
            && state.last_scan_ms > 0
            && now_ms.saturating_sub(state.last_scan_ms) < self.config.debounce_ms
        {
            return Ok(PushCycleOutcome {
                trigger,
                debounced: true,
                conflicts_detected: 0,
                advisories_pushed: Vec::new(),
                duplicates_suppressed: 0,
                rate_limited: 0,
                scan_duration_us: started.elapsed().as_micros() as u64,
            });
        }

        let report = scan_parallel_agent_radar(&self.repo_path)
            .map_err(|e| WatchdogError::OperationFailed(e.message().to_string()))?;
        let lanes = list_live_lanes(&self.repo_path).unwrap_or_default();
        let peers = list_stored_peers(&self.repo_path).unwrap_or_default();

        let candidates = extract_conflict_candidates(&report, &lanes);
        let conflicts_detected = candidates.len();

        let effective_max_hops = self.config.max_hops.clamp(1, DEFAULT_MAX_HOPS);
        let mut advisories_pushed = Vec::new();
        let mut duplicates_suppressed = 0usize;
        let mut rate_limited = 0usize;

        for candidate in candidates {
            let storage_key = candidate.dedup_key.as_storage_key();
            if state.seen.contains_key(&storage_key) {
                duplicates_suppressed += 1;
                continue;
            }
            if advisories_pushed.len() >= self.config.max_advisories_per_tick {
                rate_limited += 1;
                continue;
            }

            let mut delivered_any = false;
            for target_lane in &candidate.recipients {
                if advisories_pushed.len() >= self.config.max_advisories_per_tick {
                    rate_limited += 1;
                    break;
                }
                let msg_id = build_advisory_msg_id(&candidate.dedup_key, target_lane);
                let thread_key = format!(
                    "{ADVISORY_THREAD_PREFIX}:{}:{}",
                    candidate.dedup_key.lane_pair.0, candidate.dedup_key.lane_pair.1
                );
                let bus_msg = post_peer_message(
                    &self.repo_path,
                    MessageOrigin::Agent,
                    ADVISORY_SENDER,
                    Some(target_lane),
                    Some(&thread_key),
                    ADVISORY_KIND,
                    &candidate.body,
                    candidate.branch_hint.as_deref(),
                    Some(&msg_id),
                    1,
                    effective_max_hops,
                )
                .map_err(|e| WatchdogError::OperationFailed(e.message().to_string()))?;

                let session_id = resolve_session_id_for_lane(target_lane, &lanes, &peers);
                let provenance = EnvelopeProvenance::PeerAgent {
                    msg_id: bus_msg.msg_id.clone().unwrap_or_else(|| msg_id.clone()),
                    from_peer: ADVISORY_SENDER.to_string(),
                    provider: "waylode".to_string(),
                    branch: candidate.branch_hint.clone().unwrap_or_default(),
                    thread_key: thread_key.clone(),
                    hop: bus_msg.hop.unwrap_or(1),
                    max_hops: bus_msg.max_hops.unwrap_or(effective_max_hops),
                    truncated_in_bus: false,
                    withdrawal: false,
                    labels: Default::default(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    to_provider: crate::engine::agent_bus::mailbox_addressee(
                        &repo.to_string_lossy(),
                        target_lane,
                        session_id.as_deref(),
                    ),
                };

                let delivery = deliver_agent_or_mailbox_fallback(
                    &repo.to_string_lossy(),
                    target_lane,
                    &msg_id,
                    session_id.as_deref(),
                    &candidate.body,
                    provenance,
                    self.config.mailbox_root.as_deref(),
                );

                advisories_pushed.push(PushedAdvisory {
                    dedup_key: candidate.dedup_key.clone(),
                    to_peer: target_lane.clone(),
                    msg_id,
                    channel: delivery.channel.to_string(),
                    delivery_outcome: delivery.delivery_outcome,
                    body_bytes: candidate.body.len(),
                    mailbox_deposited: delivery.mailbox_deposited,
                });
                delivered_any = true;
            }

            if delivered_any {
                state.seen.insert(storage_key, now_ms);
            }
        }

        // Bound persisted dedup table deterministically.
        while state.seen.len() > MAX_DEDUP_ENTRIES {
            if let Some(oldest_key) = state
                .seen
                .iter()
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k.clone())
            {
                state.seen.remove(&oldest_key);
            } else {
                break;
            }
        }
        state.last_scan_ms = now_ms;
        save_push_state(&state_path, &state)?;

        Ok(PushCycleOutcome {
            trigger,
            debounced: false,
            conflicts_detected,
            advisories_pushed,
            duplicates_suppressed,
            rate_limited,
            scan_duration_us: started.elapsed().as_micros() as u64,
        })
    }

    /// Runs a bounded background tick loop until `stop` is set or `max_ticks` completes.
    pub fn run_bounded_push_loop(
        &self,
        stop: Arc<AtomicBool>,
        max_ticks: usize,
    ) -> Result<Vec<PushCycleOutcome>, WatchdogError> {
        require_collision_push_enabled()?;
        let mut outcomes = Vec::new();
        for tick in 0..max_ticks {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let now_ms = current_epoch_ms();
            outcomes.push(self.poll_once(PushTrigger::Tick, now_ms)?);
            if tick + 1 < max_ticks && !stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(self.config.tick_interval_ms));
            }
        }
        Ok(outcomes)
    }
}

struct ConflictCandidate {
    dedup_key: ConflictDedupKey,
    recipients: Vec<String>,
    branch_hint: Option<String>,
    body: String,
}

fn extract_conflict_candidates(
    report: &ParallelAgentRadarReport,
    lanes: &[AgentLaneClaim],
) -> Vec<ConflictCandidate> {
    let mut out = Vec::new();

    // Layer 1: Claim overlaps (files and symbols).
    for c in &report.claim_conflicts {
        let pair = ConflictDedupKey::canonical_pair(&c.agent_a, &c.agent_b);
        let mut files = c.overlapping_files.clone();
        files.sort();
        files.dedup();
        let mut symbols = c.overlapping_symbols.clone();
        symbols.sort();
        symbols.dedup();
        let conflict_key = format!(
            "claim:files={}|symbols={}",
            files.join(","),
            symbols.join(",")
        );
        let fp = sha256_short(&[&pair.0, &pair.1, &c.branch_a, &c.branch_b, &conflict_key]);
        let dedup_key = ConflictDedupKey {
            lane_pair: pair.clone(),
            conflict_key,
            revision_fingerprint: fp,
        };
        let body = format!(
            "[waylode-radar] Claim overlap between {} ({}) and {} ({}): files=[{}] symbols=[{}]. Coordinate before editing to avoid merge conflicts.",
            c.agent_a,
            c.branch_a,
            c.agent_b,
            c.branch_b,
            files.join(", "),
            symbols.join(", ")
        );
        out.push(ConflictCandidate {
            dedup_key,
            recipients: vec![pair.0, pair.1],
            branch_hint: Some(c.branch_a.clone()),
            body,
        });
    }

    // Layer 2: 1-hop CSR semantic overlaps across sibling worktrees.
    for s in &report.semantic_conflicts {
        let lane_a = lane_id_for_worktree(&s.worktree_a, s.branch_a.as_deref(), lanes);
        let lane_b = lane_id_for_worktree(&s.worktree_b, s.branch_b.as_deref(), lanes);
        let pair = ConflictDedupKey::canonical_pair(&lane_a, &lane_b);
        let conflict_key = format!("semantic:{}", s.relation);
        let fp = sha256_short(&[
            &pair.0,
            &pair.1,
            &s.relation,
            &s.direct_dirty_node_overlap.to_string(),
            &s.caller_callee_linked_nodes.to_string(),
        ]);
        let dedup_key = ConflictDedupKey {
            lane_pair: pair.clone(),
            conflict_key,
            revision_fingerprint: fp,
        };
        let body = format!(
            "[waylode-radar] Semantic 1-hop CSR conflict ({}) between {} and {}: direct_overlap={}, linked_1hop={}. Check sibling edits before landing.",
            s.relation,
            lane_a,
            lane_b,
            s.direct_dirty_node_overlap,
            s.caller_callee_linked_nodes
        );
        out.push(ConflictCandidate {
            dedup_key,
            recipients: vec![pair.0, pair.1],
            branch_hint: s.branch_a.clone(),
            body,
        });
    }

    // Layer 3: Quarantined ODB 3-way merge conflicts.
    for o in &report.odb_merge_conflicts {
        if o.state != "conflict" {
            continue;
        }
        let lane_a = lane_id_for_worktree(&o.worktree_a, o.branch_a.as_deref(), lanes);
        let lane_b = lane_id_for_worktree(&o.worktree_b, o.branch_b.as_deref(), lanes);
        let pair = ConflictDedupKey::canonical_pair(&lane_a, &lane_b);
        let mut paths = o.paths.clone();
        paths.sort();
        paths.dedup();
        let conflict_key = format!("odb:paths={}", paths.join(","));
        let fp = sha256_short(&[&pair.0, &pair.1, &conflict_key, &o.paths_total.to_string()]);
        let dedup_key = ConflictDedupKey {
            lane_pair: pair.clone(),
            conflict_key,
            revision_fingerprint: fp,
        };
        let body = format!(
            "[waylode-radar] Quarantined merge-tree conflict between {} and {} on {} path(s): [{}]. Rebase or coordinate before landing.",
            lane_a,
            lane_b,
            o.paths_total,
            paths.join(", ")
        );
        out.push(ConflictCandidate {
            dedup_key,
            recipients: vec![pair.0, pair.1],
            branch_hint: o.branch_a.clone(),
            body,
        });
    }

    // Deterministic ordering by dedup_key.
    out.sort_by(|a, b| a.dedup_key.cmp(&b.dedup_key));
    out
}

fn lane_id_for_worktree(worktree: &str, branch: Option<&str>, lanes: &[AgentLaneClaim]) -> String {
    let wt_canon = fs::canonicalize(worktree).ok();
    for lane in lanes {
        if let Some(ref lwt) = lane.worktree_path {
            if lwt == worktree {
                return lane.agent_id.clone();
            }
            if let (Some(ref a), Ok(b)) = (&wt_canon, fs::canonicalize(lwt)) {
                if a == &b {
                    return lane.agent_id.clone();
                }
            }
        }
    }
    if let Some(br) = branch {
        for lane in lanes {
            if lane.branch == br {
                return lane.agent_id.clone();
            }
        }
        return format!("branch:{br}");
    }
    format!(
        "wt:{}",
        Path::new(worktree)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
    )
}

fn resolve_session_id_for_lane(
    lane_id: &str,
    lanes: &[AgentLaneClaim],
    peers: &[PeerRecord],
) -> Option<String> {
    if let Some(lane) = lanes.iter().find(|l| l.agent_id == lane_id) {
        if let Some(ref sid) = lane.session_id {
            if !sid.trim().is_empty() {
                return Some(sid.clone());
            }
        }
    }
    peers
        .iter()
        .find(|p| p.peer_id == lane_id)
        .and_then(|p| p.provider_session_id.clone())
        .filter(|s| !s.trim().is_empty())
}

fn build_advisory_msg_id(key: &ConflictDedupKey, target_lane: &str) -> String {
    let hash = sha256_short(&[&key.as_storage_key(), target_lane]);
    format!("radv-{hash}")
}

fn sha256_short(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher.update(p.as_bytes());
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn push_state_path(repo: &Path) -> Result<PathBuf, WatchdogError> {
    let common = resolve_git_common_dir(repo)
        .map_err(|e| WatchdogError::OperationFailed(e.message().to_string()))?;
    let dir = common.join("gitpulse").join("lanes");
    fs::create_dir_all(&dir)
        .map_err(|e| WatchdogError::OperationFailed(format!("create lanes dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(dir.join(PUSH_STATE_FILE))
}

fn load_push_state(path: &Path) -> PersistedPushState {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_push_state(path: &Path, state: &PersistedPushState) -> Result<(), WatchdogError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| WatchdogError::OperationFailed(format!("serialize push state: {e}")))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, &bytes)
        .map_err(|e| WatchdogError::OperationFailed(format!("write push state tmp: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)
        .map_err(|e| WatchdogError::OperationFailed(format!("rename push state: {e}")))?;
    Ok(())
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// Helper to build a deduplicated set of advisory recipients from a set of lane ids.
pub fn unique_recipients(lanes: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = lanes.iter().cloned().collect();
    set.into_iter().collect()
}

/// Validates that an advisory hop does not exceed `DEFAULT_MAX_HOPS`.
pub fn check_advisory_hop_limit(hop: u32, max_hops: u32) -> Result<(), WatchdogError> {
    let ceiling = max_hops.min(DEFAULT_MAX_HOPS);
    if hop >= ceiling {
        return Err(WatchdogError::HopLimitExceeded {
            hop,
            max_hops: ceiling,
        });
    }
    Ok(())
}

/// Re-exports the `agent_bus::DEFAULT_MAX_HOPS` constant for callers.
pub const MAX_ADVISORY_HOPS: u32 = agent_bus::DEFAULT_MAX_HOPS;
