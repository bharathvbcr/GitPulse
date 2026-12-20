// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic Failed-Run Replay Bundle exporter.
//!
//! Captures the prompt/task specification, base commit SHA, diff patch,
//! verification stdout/stderr, policy verdicts, and tool trace for any failed
//! campaign node or attempt, scrubbing every text field through `dc_redact`
//! (and `ledger::redact`) so zero credentials ever escape onto disk or IPC.

use crate::engine::campaign_formal::{hex_sha256, sha256_digest};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Schema version tag embedded in every exported replay bundle.
pub const REPLAY_BUNDLE_VERSION: &str = "waylode-replay-bundle/v1";

/// Maximum diff or log payload size retained per bundle field (512 KiB).
pub const MAX_BUNDLE_FIELD_BYTES: usize = 512 * 1024;

/// One tool invocation captured in a failed run's trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceEntry {
    pub seq: u64,
    pub tool: String,
    pub args_summary: String,
    pub outcome: String,
    pub latency_ms: u64,
}

/// One policy gate verdict evaluated during the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyVerdictEntry {
    pub gate: String,
    pub status: String,
    pub reason: String,
}

/// Input specification for exporting a deterministic failed-run replay bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBundleRequest {
    pub campaign_id: String,
    pub node_id: String,
    pub task_id: String,
    pub prompt_spec: String,
    pub base_commit_sha: String,
    pub diff_patch: String,
    pub verification_stdout: String,
    pub verification_stderr: String,
    #[serde(default)]
    pub policy_verdicts: Vec<PolicyVerdictEntry>,
    #[serde(default)]
    pub tool_trace: Vec<ToolTraceEntry>,
    #[serde(default)]
    pub created_at_utc: String,
}

/// Self-contained, secret-scrubbed, content-addressed failed-run replay bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBundle {
    pub bundle_version: String,
    pub deterministic_digest: String,
    pub campaign_id: String,
    pub node_id: String,
    pub task_id: String,
    pub created_at_utc: String,
    pub base_commit_sha: String,
    pub prompt_spec: String,
    pub diff_patch: String,
    pub verification_stdout: String,
    pub verification_stderr: String,
    pub policy_verdicts: Vec<PolicyVerdictEntry>,
    pub tool_trace: Vec<ToolTraceEntry>,
    pub redaction_hits: usize,
    pub truncated_fields: Vec<String>,
}

/// Scrubs a single text field through `dc_redact` first, then `ledger::redact::text`
/// (contextual credentials like `Authorization: Bearer ...`, URL passwords, PEM
/// blocks), returning `(scrubbed, dc_redact_hits)` and whether it was bounded.
fn scrub_and_bound(
    raw: &str,
    field_name: &str,
    max_bytes: usize,
    truncated_fields: &mut Vec<String>,
) -> (String, usize) {
    let report = dc_redact::redact_secrets_report(raw);
    let hits = report.spans;
    let contextual = crate::ledger::redact::text(&report.text);
    let extra_hit = usize::from(contextual != report.text);
    let final_text = if contextual.len() > max_bytes {
        truncated_fields.push(field_name.to_string());
        let mut end = max_bytes;
        while end > 0 && !contextual.is_char_boundary(end) {
            end -= 1;
        }
        format!(
            "{}\n... [truncated at {} bytes]",
            &contextual[..end],
            max_bytes
        )
    } else {
        contextual
    };
    (final_text, hits + extra_hit)
}

fn scrub_short(raw: &str, hits: &mut usize) -> String {
    let report = dc_redact::redact_secrets_report(raw);
    *hits += report.spans;
    let contextual = crate::ledger::redact::text(&report.text);
    if contextual != report.text {
        *hits += 1;
    }
    contextual
}

/// Builds a deterministic, `dc_redact`-scrubbed [`ReplayBundle`] from `req`.
///
/// Identical inputs always yield bit-for-bit identical output and
/// `deterministic_digest`, sorting `tool_trace` by `seq` and `policy_verdicts`
/// by `(gate, status, reason)`.
pub fn export_replay_bundle(req: ReplayBundleRequest) -> ReplayBundle {
    let mut hits = 0usize;
    let mut truncated_fields = Vec::new();

    let created_at_utc = if req.created_at_utc.trim().is_empty() {
        "1970-01-01T00:00:00.000Z".to_string()
    } else {
        scrub_short(req.created_at_utc.trim(), &mut hits)
    };
    let campaign_id = scrub_short(&req.campaign_id, &mut hits);
    let node_id = scrub_short(&req.node_id, &mut hits);
    let task_id = scrub_short(&req.task_id, &mut hits);
    let base_commit_sha = scrub_short(req.base_commit_sha.trim(), &mut hits);

    let (prompt_spec, h) = scrub_and_bound(
        &req.prompt_spec,
        "prompt_spec",
        MAX_BUNDLE_FIELD_BYTES,
        &mut truncated_fields,
    );
    hits += h;
    let (diff_patch, h) = scrub_and_bound(
        &req.diff_patch,
        "diff_patch",
        MAX_BUNDLE_FIELD_BYTES,
        &mut truncated_fields,
    );
    hits += h;
    let (verification_stdout, h) = scrub_and_bound(
        &req.verification_stdout,
        "verification_stdout",
        MAX_BUNDLE_FIELD_BYTES,
        &mut truncated_fields,
    );
    hits += h;
    let (verification_stderr, h) = scrub_and_bound(
        &req.verification_stderr,
        "verification_stderr",
        MAX_BUNDLE_FIELD_BYTES,
        &mut truncated_fields,
    );
    hits += h;

    let mut policy_verdicts: Vec<PolicyVerdictEntry> = req
        .policy_verdicts
        .into_iter()
        .map(|v| PolicyVerdictEntry {
            gate: scrub_short(&v.gate, &mut hits),
            status: scrub_short(&v.status, &mut hits),
            reason: scrub_short(&v.reason, &mut hits),
        })
        .collect();
    policy_verdicts.sort_by(|a, b| {
        a.gate
            .cmp(&b.gate)
            .then_with(|| a.status.cmp(&b.status))
            .then_with(|| a.reason.cmp(&b.reason))
    });

    let mut tool_trace: Vec<ToolTraceEntry> = req
        .tool_trace
        .into_iter()
        .map(|t| ToolTraceEntry {
            seq: t.seq,
            tool: scrub_short(&t.tool, &mut hits),
            args_summary: scrub_short(&t.args_summary, &mut hits),
            outcome: scrub_short(&t.outcome, &mut hits),
            latency_ms: t.latency_ms,
        })
        .collect();
    tool_trace.sort_by_key(|t| t.seq);

    let mut bundle = ReplayBundle {
        bundle_version: REPLAY_BUNDLE_VERSION.to_string(),
        deterministic_digest: String::new(),
        campaign_id,
        node_id,
        task_id,
        created_at_utc,
        base_commit_sha,
        prompt_spec,
        diff_patch,
        verification_stdout,
        verification_stderr,
        policy_verdicts,
        tool_trace,
        redaction_hits: hits,
        truncated_fields,
    };

    bundle.deterministic_digest = compute_bundle_digest(&bundle);
    bundle
}

fn compute_bundle_digest(bundle: &ReplayBundle) -> String {
    let canonical = serde_json::json!({
        "bundle_version": &bundle.bundle_version,
        "campaign_id": &bundle.campaign_id,
        "node_id": &bundle.node_id,
        "task_id": &bundle.task_id,
        "created_at_utc": &bundle.created_at_utc,
        "base_commit_sha": &bundle.base_commit_sha,
        "prompt_spec": &bundle.prompt_spec,
        "diff_patch": &bundle.diff_patch,
        "verification_stdout": &bundle.verification_stdout,
        "verification_stderr": &bundle.verification_stderr,
        "policy_verdicts": &bundle.policy_verdicts,
        "tool_trace": &bundle.tool_trace,
        "truncated_fields": &bundle.truncated_fields,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    hex_sha256(&sha256_digest(&[b"waylode-replay-bundle-v1\0", &bytes]))
}

/// Serializes `bundle` deterministically as pretty JSON.
pub fn export_replay_bundle_json(req: ReplayBundleRequest) -> Result<String, String> {
    let bundle = export_replay_bundle(req);
    serde_json::to_string_pretty(&bundle)
        .map_err(|e| format!("failed to serialize replay bundle: {e}"))
}

/// Writes `bundle` atomically to `<out_dir>/replay-<campaign_id>-<node_id>.json`.
pub fn write_replay_bundle(bundle: &ReplayBundle, out_dir: &Path) -> Result<PathBuf, String> {
    let safe_campaign: String = bundle
        .campaign_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_node: String = bundle
        .node_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create {}: {e}", out_dir.display()))?;
    let target = out_dir.join(format!("replay-{safe_campaign}-{safe_node}.json"));
    let tmp = target.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(bundle)
        .map_err(|e| format!("serialize replay bundle: {e}"))?;
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &target).map_err(|e| format!("rename {}: {e}", target.display()))?;
    Ok(target)
}
