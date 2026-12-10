//! Finding-bound override approvals, deterministic fingerprints, and
//! structured ledger audit recording for secret-scan overrides.
//!
//! Raw secret values and matched line text are never stored, hashed into
//! user-visible text, or written to the ledger.

use super::{Hit, Skip, Tally, ENGINE};
use crate::ledger::{self, ActorKind, Draft, Outcome};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

/// Which secret-scan gate an [`OverrideApproval`] authorizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideGate {
    Commit,
    Push,
    Release,
}

impl OverrideGate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::Release => "release",
        }
    }
}

/// Structured, finding-bound human approval for a specific secret-scan refusal.
///
/// Carried from the refusal `detail.override_approval` back through the UI
/// retry action; verified against a live re-scan under the repository lock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideApproval {
    pub gate: OverrideGate,
    /// Binding git object digest: staged tree OID (`git write-tree`) for
    /// commits, or deterministic digest of target ref + commit OIDs for
    /// pushes and releases.
    pub object_digest: String,
    /// Deterministic fingerprints for every reviewed finding.
    pub finding_fingerprints: Vec<String>,
    /// Deterministic fingerprints for every reviewed skip.
    pub skip_fingerprints: Vec<String>,
    /// Optional human-supplied reason for overriding the scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn sha256_hex(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Deterministic fingerprint for one finding (rule, path, line — never the secret).
pub fn fingerprint_hit(hit: &Hit) -> String {
    let line = hit.line.to_string();
    format!("hit:{}", sha256_hex(&["hit", hit.rule, &hit.path, &line]))
}

/// Deterministic fingerprint for one skipped input.
pub fn fingerprint_skip(skip: &Skip) -> String {
    let reason = serde_json::to_string(&skip.reason).unwrap_or_default();
    let bytes = skip.bytes.map_or_else(String::new, |b| b.to_string());
    format!(
        "skip:{}",
        sha256_hex(&["skip", &skip.path, &reason, &bytes])
    )
}

/// Collect sorted, deduplicated fingerprints for every hit and skip in `tally`.
///
/// Returns `None` when the tally was truncated past `MAX_REPORTED_HITS` or
/// `MAX_REPORTED_SKIPS`, so unshown findings cannot be blindly approved.
pub fn collect_fingerprints(tally: &Tally) -> Option<(Vec<String>, Vec<String>)> {
    if tally.hits_total != tally.hits.len() as u64
        || tally.skipped_total != tally.skipped.len() as u64
    {
        return None;
    }
    let hits: BTreeSet<String> = tally.hits.iter().map(fingerprint_hit).collect();
    let skips: BTreeSet<String> = tally.skipped.iter().map(fingerprint_skip).collect();
    Some((hits.into_iter().collect(), skips.into_iter().collect()))
}

/// Compute a deterministic binding digest for a push or release range.
pub fn push_object_digest(
    gate: OverrideGate,
    remote: &str,
    target_ref: &str,
    include: &[String],
    exclude: &[String],
    non_commits: &[String],
) -> String {
    let mut inc = include.to_vec();
    inc.sort();
    inc.dedup();
    let mut exc = exclude.to_vec();
    exc.sort();
    exc.dedup();
    let mut non = non_commits.to_vec();
    non.sort();
    non.dedup();

    let mut hasher = Sha256::new();
    for field in [gate.as_str(), remote, target_ref] {
        hasher.update(field.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(b"include\0");
    for oid in &inc {
        hasher.update(oid.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(b"exclude\0");
    for oid in &exc {
        hasher.update(oid.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(b"non_commits\0");
    for name in &non {
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Verify that `approval` covers every live finding and skip on `live_digest`
/// for `expected_gate`.
pub fn verify_override_approval(
    expected_gate: OverrideGate,
    live_digest: &str,
    tally: &Tally,
    approval: &OverrideApproval,
) -> Result<(), &'static str> {
    if approval.gate != expected_gate {
        return Err("gate_mismatch");
    }
    if approval.object_digest.is_empty() || approval.object_digest != live_digest {
        return Err("stale_object_digest");
    }
    let Some((live_hits, live_skips)) = collect_fingerprints(tally) else {
        return Err("truncated_findings_not_overridable");
    };
    let approved_hits: BTreeSet<&str> = approval
        .finding_fingerprints
        .iter()
        .map(String::as_str)
        .collect();
    if live_hits
        .iter()
        .any(|fp| !approved_hits.contains(fp.as_str()))
    {
        return Err("uncovered_findings");
    }
    let approved_skips: BTreeSet<&str> = approval
        .skip_fingerprints
        .iter()
        .map(String::as_str)
        .collect();
    if live_skips
        .iter()
        .any(|fp| !approved_skips.contains(fp.as_str()))
    {
        return Err("uncovered_skips");
    }
    Ok(())
}

/// Record one accepted or rejected human secret-scan override in
/// `.devcouncil/ledger.sqlite` via `crate::ledger::record`.
///
/// Every path and user-supplied reason is redacted through `dc_redact` before
/// serialization; raw secret values are never present.
#[allow(clippy::too_many_arguments)]
pub fn record_override_event(
    repo: &Path,
    gate: OverrideGate,
    accepted: bool,
    rejection_reason: Option<&str>,
    live_object_digest: Option<&str>,
    approval: &OverrideApproval,
    tally: Option<&Tally>,
) {
    let repo_text = repo.to_string_lossy().into_owned();
    let address = ledger::bindings::repository_address(&repo_text).ok();
    let anchor = address
        .as_ref()
        .map(|addr| addr.anchor.clone())
        .unwrap_or_else(|| repo_text.clone());
    let worktree = address.and_then(|addr| (addr.worktree != addr.anchor).then_some(addr.worktree));

    let empty = Tally::default();
    let tally = tally.unwrap_or(&empty);
    let hits: Vec<serde_json::Value> = tally
        .hits
        .iter()
        .map(|h| {
            serde_json::json!({
                "rule": h.rule,
                "path": dc_redact::redact_secrets(&h.path),
                "line": h.line,
            })
        })
        .collect();
    let skipped: Vec<serde_json::Value> = tally
        .skipped
        .iter()
        .map(|s| {
            serde_json::json!({
                "path": dc_redact::redact_secrets(&s.path),
                "reason": s.reason,
                "bytes": s.bytes,
            })
        })
        .collect();
    let redacted_reason = approval
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(dc_redact::redact_secrets);

    let object_id = live_object_digest
        .map(str::to_string)
        .or_else(|| (!approval.object_digest.is_empty()).then(|| approval.object_digest.clone()));

    let detail = serde_json::json!({
        "gate": gate.as_str(),
        "engine": ENGINE,
        "decision": if accepted { "accepted" } else { "rejected" },
        "rejection_reason": rejection_reason,
        "object_digest": live_object_digest,
        "provided_object_digest": approval.object_digest,
        "hits": hits,
        "hits_total": tally.hits_total,
        "skipped": skipped,
        "skipped_total": tally.skipped_total,
        "suppressed_total": tally.suppressed_total,
        "reason": redacted_reason,
    });

    let _ = ledger::record(Draft {
        repo_path: anchor,
        worktree_path: worktree,
        actor_kind: Some(ActorKind::Human),
        action: "secret_scan.override".to_string(),
        object: object_id,
        outcome: Some(if accepted {
            Outcome::Ok
        } else {
            Outcome::Blocked
        }),
        detail_json: serde_json::to_string(&detail).ok(),
        ..Default::default()
    });
}
