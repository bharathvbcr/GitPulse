// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic Failed-Run Replay Bundle exporter.
//!
//! Captures the prompt, base commit SHA, diff patch, reply, tool calls, inputs,
//! verdicts and the stage a campaign step failed at, and names what it does not
//! have. Scrubs every text field through `dc_redact` (and `ledger::redact`) so
//! zero credentials ever escape onto disk or IPC.

use crate::engine::campaign_formal::{hex_sha256, sha256_digest};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Schema version tag embedded in every exported replay bundle.
pub const REPLAY_BUNDLE_VERSION: &str = "waylode-replay-bundle/v2";

/// Maximum diff or log payload size retained per bundle field (512 KiB).
pub const MAX_BUNDLE_FIELD_BYTES: usize = 512 * 1024;

/// Most entries of each list, and most bytes of one short text in them.
const MAX_ENTRIES: usize = 512;
const MAX_ENTRY_BYTES: usize = 4 * 1024;

/// One tool call the step's agent made.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceEntry {
    pub seq: u64,
    pub tool: String,
    pub args_summary: String,
    /// `ok`, `failed`, `unfinished` or `unknown`.
    pub outcome: String,
    /// Measured by the host. None when no end was seen.
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Made by a subagent of the step's agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
}

/// One entry of the campaign's own log: what Waylode did, not a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignEventEntry {
    pub seq: u64,
    pub kind: String,
    pub body: String,
}

/// Why the step did not pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleFailure {
    /// [`super::evidence::FailureStage`] by its name; none when it was not recorded.
    pub stage: Option<String>,
    pub message: String,
}

/// One policy gate verdict evaluated during the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyVerdictEntry {
    pub gate: String,
    pub status: String,
    pub reason: String,
}

/// Input specification for exporting a deterministic failed-run replay bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBundleRequest {
    pub campaign_id: String,
    pub node_id: String,
    pub task_id: String,
    /// The prompt the agent was sent, not the step's title. Empty when it is
    /// not known, which `gaps` then says.
    pub prompt_spec: String,
    /// The prompt was built again from the campaign's record.
    #[serde(default)]
    pub prompt_reconstructed: bool,
    /// The commit the campaign started from, which `diff_patch` is against.
    pub base_commit_sha: String,
    /// The commit this step started from.
    #[serde(default)]
    pub input_commit_sha: Option<String>,
    pub diff_patch: String,
    pub verification_stdout: String,
    pub verification_stderr: String,
    #[serde(default)]
    pub policy_verdicts: Vec<PolicyVerdictEntry>,
    #[serde(default)]
    pub tool_trace: Vec<ToolTraceEntry>,
    /// Calls that were made and are not in `tool_trace`.
    #[serde(default)]
    pub tool_trace_dropped: u64,
    #[serde(default)]
    pub campaign_events: Vec<CampaignEventEntry>,
    /// What this step's agent said last.
    #[serde(default)]
    pub reply: Option<String>,
    /// What the verifier of the campaign said last.
    #[serde(default)]
    pub verifier_reply: Option<String>,
    /// [`crate::trace::inputs::InputSet::to_json`].
    #[serde(default)]
    pub inputs: serde_json::Value,
    #[serde(default)]
    pub failure: Option<BundleFailure>,
    /// What the bundle does not have, in words.
    #[serde(default)]
    pub gaps: Vec<String>,
    /// Replacements made before these texts were recorded.
    #[serde(default)]
    pub redacted_before: usize,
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
    #[serde(default)]
    pub input_commit_sha: Option<String>,
    pub prompt_spec: String,
    #[serde(default)]
    pub prompt_reconstructed: bool,
    pub diff_patch: String,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub verifier_reply: Option<String>,
    #[serde(default)]
    pub failure: Option<BundleFailure>,
    #[serde(default)]
    pub inputs: serde_json::Value,
    pub verification_stdout: String,
    pub verification_stderr: String,
    pub policy_verdicts: Vec<PolicyVerdictEntry>,
    pub tool_trace: Vec<ToolTraceEntry>,
    #[serde(default)]
    pub tool_trace_dropped: u64,
    #[serde(default)]
    pub campaign_events: Vec<CampaignEventEntry>,
    #[serde(default)]
    pub gaps: Vec<String>,
    pub redaction_hits: usize,
    pub truncated_fields: Vec<String>,
}

/// Scrubs a single text field through `ledger::redact::full_report` (vendor
/// tokens, then contextual credentials like `Authorization: Bearer ...`), bounds
/// it to `max_bytes`, and returns `(scrubbed, redaction_hits)`.
fn scrub_and_bound(
    raw: &str,
    field_name: &str,
    max_bytes: usize,
    truncated_fields: &mut Vec<String>,
) -> (String, usize) {
    let report = crate::ledger::redact::full_report(raw);
    let contextual = report.text;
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
    (final_text, report.spans)
}

fn scrub_short(raw: &str, hits: &mut usize) -> String {
    let report = crate::ledger::redact::full_report(raw);
    *hits += report.spans;
    crate::delegation::bounded(&report.text, MAX_ENTRY_BYTES).0
}

/// Keeps the last [`MAX_ENTRIES`] of a list in order, and how many that left out.
fn last_entries<T>(list: &mut Vec<T>, name: &str, truncated_fields: &mut Vec<String>) -> u64 {
    let over = list.len().saturating_sub(MAX_ENTRIES);
    if over > 0 {
        list.drain(..over);
        truncated_fields.push(name.to_string());
    }
    over as u64
}

/// Builds a deterministic, `dc_redact`-scrubbed [`ReplayBundle`] from `req`.
///
/// Identical inputs always yield bit-for-bit identical output and
/// `deterministic_digest`, sorting `tool_trace` and `campaign_events` by `seq`
/// and `policy_verdicts` by `(gate, status, reason)`.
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
    last_entries(
        &mut policy_verdicts,
        "policy_verdicts",
        &mut truncated_fields,
    );

    let mut calls = req.tool_trace;
    calls.sort_by_key(|t| t.seq);
    let over = last_entries(&mut calls, "tool_trace", &mut truncated_fields);
    let tool_trace: Vec<ToolTraceEntry> = calls
        .into_iter()
        .map(|t| ToolTraceEntry {
            seq: t.seq,
            tool: scrub_short(&t.tool, &mut hits),
            args_summary: scrub_short(&t.args_summary, &mut hits),
            outcome: scrub_short(&t.outcome, &mut hits),
            latency_ms: t.latency_ms,
            error: t.error.map(|error| scrub_short(&error, &mut hits)),
            subagent: t.subagent,
        })
        .collect();
    let mut events = req.campaign_events;
    events.sort_by_key(|e| e.seq);
    last_entries(&mut events, "campaign_events", &mut truncated_fields);
    let campaign_events: Vec<CampaignEventEntry> = events
        .into_iter()
        .map(|e| CampaignEventEntry {
            seq: e.seq,
            kind: scrub_short(&e.kind, &mut hits),
            body: scrub_short(&e.body, &mut hits),
        })
        .collect();

    let mut long = |raw: Option<String>, name: &str, hits: &mut usize| {
        raw.map(|raw| {
            let (text, h) =
                scrub_and_bound(&raw, name, MAX_BUNDLE_FIELD_BYTES, &mut truncated_fields);
            *hits += h;
            text
        })
    };
    let reply = long(req.reply, "reply", &mut hits);
    let verifier_reply = long(req.verifier_reply, "verifier_reply", &mut hits);
    let failure = req.failure.map(|failure| BundleFailure {
        stage: failure.stage.map(|stage| scrub_short(&stage, &mut hits)),
        message: long(Some(failure.message), "failure", &mut hits).unwrap_or_default(),
    });
    // Only what an input set may hold: digests, and three short plain values.
    let inputs = match &req.inputs {
        serde_json::Value::Null => serde_json::Value::Null,
        inputs => {
            let inputs = crate::trace::inputs::InputSet::from_json(inputs).to_json();
            serde_json::from_str(&scrub_short(&inputs.to_string(), &mut hits)).unwrap_or_default()
        }
    };
    let mut gaps: Vec<String> = req
        .gaps
        .iter()
        .map(|gap| scrub_short(gap, &mut hits))
        .collect();
    last_entries(&mut gaps, "gaps", &mut truncated_fields);

    let mut bundle = ReplayBundle {
        bundle_version: REPLAY_BUNDLE_VERSION.to_string(),
        deterministic_digest: String::new(),
        campaign_id,
        node_id,
        task_id,
        created_at_utc,
        base_commit_sha,
        input_commit_sha: req
            .input_commit_sha
            .map(|sha| scrub_short(sha.trim(), &mut hits)),
        prompt_spec,
        prompt_reconstructed: req.prompt_reconstructed,
        diff_patch,
        reply,
        verifier_reply,
        failure,
        inputs,
        verification_stdout,
        verification_stderr,
        policy_verdicts,
        tool_trace,
        tool_trace_dropped: req.tool_trace_dropped.saturating_add(over),
        campaign_events,
        gaps,
        redaction_hits: hits.saturating_add(req.redacted_before),
        truncated_fields,
    };

    bundle.deterministic_digest = compute_bundle_digest(&bundle);
    bundle
}

/// Covers every field but itself and `redaction_hits`, so that a field added
/// later is covered too.
fn compute_bundle_digest(bundle: &ReplayBundle) -> String {
    let mut canonical = serde_json::to_value(bundle).unwrap_or_default();
    if let Some(fields) = canonical.as_object_mut() {
        fields.remove("deterministic_digest");
        fields.remove("redaction_hits");
    }
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    hex_sha256(&sha256_digest(&[b"waylode-replay-bundle-v2\0", &bytes]))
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
