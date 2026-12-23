// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical Lappi task request builders and fail-closed `pr.triage.v1`
//! interpreter (`DevCouncil/protocols/lappi/tasks.schema.json` and
//! `pr-triage.v1.schema.json`).

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::client::{ask_for_slots, NotAskedReason, Outcome, MAX_PAYLOAD_BYTES, SCHEMA_VERSION};

/// Canonical route for all registered v1 Lappi tasks.
pub const ROUTE_GENERIC: &str = "generic";

/// Canonical `code.defect_class` task constants.
pub const DEFECT_CLASS_TASK: &str = "code.defect_class";
pub const DEFECT_CLASS_QUESTION: &str =
    "What kind of change is this diff, and which lines does it touch?";
pub const DEFECT_CLASS_SLOT: &str = "defect_class";
pub const DEFECT_SPAN_SLOT: &str = "defect_span";
pub const DEFECT_CLASS_CLEAN: &str = "clean";
pub const DEFECT_CLASS_OPTIONS: &[&str] = &["stub", "logic", "cosmetic", "clean"];

/// Canonical `pr.triage.v1` task constants.
pub const PR_TRIAGE_SCHEMA_VERSION: u64 = 1;
pub const PR_TRIAGE_TASK: &str = "pr.triage.v1";
pub const PR_TRIAGE_QUESTION: &str =
    "Can this pull request diff fast-pass without full multi-persona review, or must it escalate?";
pub const PR_TRIAGE_DECISION_SLOT: &str = "triage_decision";
pub const PR_TRIAGE_DECISION_PASS: &str = "pass";
pub const PR_TRIAGE_DECISION_ESCALATE: &str = "escalate";
pub const PR_TRIAGE_DECISION_OPTIONS: &[&str] =
    &[PR_TRIAGE_DECISION_PASS, PR_TRIAGE_DECISION_ESCALATE];

/// Canonical `gitpulse.commit_type` task constants.
pub const COMMIT_TYPE_TASK: &str = "gitpulse.commit_type";
pub const COMMIT_TYPE_QUESTION: &str =
    "Which conventional commit type describes this staged change?";
pub const COMMIT_TYPE_SLOT: &str = "commit_type";
pub const COMMIT_TYPE_OPTIONS: &[&str] = &[
    "feat", "fix", "refactor", "docs", "test", "chore", "perf", "build", "ci", "style", "revert",
];

/// Slot type supported by the Lappi wire contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotType {
    Choice,
    Span,
}

impl SlotType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Choice => "choice",
            Self::Span => "span",
        }
    }
}

/// One slot specification in a Lappi request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotSpec {
    pub name: &'static str,
    pub slot_type: SlotType,
    pub options: &'static [&'static str],
}

#[derive(Serialize)]
struct WireSlot<'a> {
    name: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<&'a [&'a str]>,
}

#[derive(Serialize)]
struct WireRequest<'a> {
    schema_version: u64,
    task: &'a str,
    context_b64: String,
    context_len: usize,
    question: &'a str,
    slots: Vec<WireSlot<'a>>,
    route: &'a str,
    example_id: String,
    metadata: serde_json::Map<String, serde_json::Value>,
}

/// Canonical slots for `code.defect_class`.
pub fn defect_class_slots() -> [SlotSpec; 2] {
    [
        SlotSpec {
            name: DEFECT_CLASS_SLOT,
            slot_type: SlotType::Choice,
            options: DEFECT_CLASS_OPTIONS,
        },
        SlotSpec {
            name: DEFECT_SPAN_SLOT,
            slot_type: SlotType::Span,
            options: &[],
        },
    ]
}

/// Canonical slots for `pr.triage.v1`.
pub fn pr_triage_slots() -> [SlotSpec; 1] {
    [SlotSpec {
        name: PR_TRIAGE_DECISION_SLOT,
        slot_type: SlotType::Choice,
        options: PR_TRIAGE_DECISION_OPTIONS,
    }]
}

/// Canonical slots for `gitpulse.commit_type`.
pub fn commit_type_slots() -> [SlotSpec; 1] {
    [SlotSpec {
        name: COMMIT_TYPE_SLOT,
        slot_type: SlotType::Choice,
        options: COMMIT_TYPE_OPTIONS,
    }]
}

fn encode_request(
    app: &str,
    task: &'static str,
    question: &'static str,
    slots: &[SlotSpec],
    context: &[u8],
    record_id: &str,
) -> Result<Vec<u8>, NotAskedReason> {
    let wire_slots = slots
        .iter()
        .map(|spec| WireSlot {
            name: spec.name,
            kind: spec.slot_type.as_str(),
            options: match spec.slot_type {
                SlotType::Choice => Some(spec.options),
                SlotType::Span => None,
            },
        })
        .collect();
    let request = WireRequest {
        schema_version: SCHEMA_VERSION,
        task,
        context_b64: encode_base64_standard(context),
        context_len: context.len(),
        question,
        slots: wire_slots,
        route: ROUTE_GENERIC,
        example_id: format!("{app}:{task}:{record_id}"),
        metadata: serde_json::Map::new(),
    };
    let line = serde_json::to_vec(&request).map_err(|_| NotAskedReason::RequestNotBuilt)?;
    if line.len() > MAX_PAYLOAD_BYTES {
        return Err(NotAskedReason::OverPayloadCap);
    }
    Ok(line)
}

/// Builds a canonical `code.defect_class` NDJSON request line (without trailing
/// newline).
pub fn defect_class_request(
    app: &str,
    context: &[u8],
    record_id: &str,
) -> Result<Vec<u8>, NotAskedReason> {
    let slots = defect_class_slots();
    encode_request(
        app,
        DEFECT_CLASS_TASK,
        DEFECT_CLASS_QUESTION,
        &slots,
        context,
        record_id,
    )
}

/// Redacted pull request metadata and diff bytes for `pr.triage.v1`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrTriageInput<'a> {
    pub repository: &'a str,
    pub pull_number: u64,
    pub title: &'a str,
    pub description: &'a str,
    pub diff: &'a [u8],
}

/// Formats a redacted [`PrTriageInput`] into deterministic context bytes for
/// `pr.triage.v1`, matching Go's `BuildPRTriageContext` byte for byte.
pub fn build_pr_triage_context(input: &PrTriageInput<'_>) -> Vec<u8> {
    let mut buf = Vec::new();
    let repo = input.repository.trim();
    if !repo.is_empty() {
        buf.extend_from_slice(b"repository: ");
        buf.extend_from_slice(repo.as_bytes());
        buf.push(b'\n');
    }
    if input.pull_number > 0 {
        buf.extend_from_slice(b"pull_number: ");
        buf.extend_from_slice(input.pull_number.to_string().as_bytes());
        buf.push(b'\n');
    }
    let title = input.title.trim();
    if !title.is_empty() {
        buf.extend_from_slice(b"title: ");
        buf.extend_from_slice(title.as_bytes());
        buf.push(b'\n');
    }
    let desc = input.description.trim();
    if !desc.is_empty() {
        buf.extend_from_slice(b"description: ");
        buf.extend_from_slice(desc.as_bytes());
        buf.push(b'\n');
    }
    if !buf.is_empty() {
        buf.push(b'\n');
    }
    buf.extend_from_slice(input.diff);
    buf
}

/// Builds a canonical `pr.triage.v1` NDJSON request line (without trailing
/// newline).
pub fn pr_triage_request(
    app: &str,
    context: &[u8],
    record_id: &str,
) -> Result<Vec<u8>, NotAskedReason> {
    let slots = pr_triage_slots();
    encode_request(
        app,
        PR_TRIAGE_TASK,
        PR_TRIAGE_QUESTION,
        &slots,
        context,
        record_id,
    )
}

/// Builds a canonical `gitpulse.commit_type` NDJSON request line (without
/// trailing newline).
pub fn commit_type_request(
    app: &str,
    diff: &[u8],
    record_id: &str,
) -> Result<Vec<u8>, NotAskedReason> {
    let slots = commit_type_slots();
    encode_request(
        app,
        COMMIT_TYPE_TASK,
        COMMIT_TYPE_QUESTION,
        &slots,
        diff,
        record_id,
    )
}

/// Fail-closed interpretation of one `pr.triage.v1` exchange.
///
/// Only `Outcome::ModelAnswered` with a non-noul, non-degraded
/// `triage_decision == "pass"` yields `pass == true`; every other outcome or
/// value fails closed to `escalate`.
#[derive(Debug, Clone, PartialEq)]
pub struct PrTriageOutcome {
    pub reading: &'static str,
    pub decision: &'static str,
    pub pass: bool,
    pub escalate: bool,
    pub reason: String,
    pub backend: String,
    pub score: f64,
    pub conformal_set: Vec<String>,
    pub latency: Option<Duration>,
}

/// Interprets a raw [`Outcome`] for `pr.triage.v1` with fail-closed semantics,
/// matching Go's `ParsePRTriageResult`.
pub fn parse_pr_triage_result(outcome: &Outcome) -> PrTriageOutcome {
    let mut out = PrTriageOutcome {
        reading: outcome.reading(),
        decision: PR_TRIAGE_DECISION_ESCALATE,
        pass: false,
        escalate: true,
        reason: String::new(),
        backend: outcome
            .answer()
            .map(|(backend, _)| backend.to_string())
            .unwrap_or_default(),
        score: 0.0,
        conformal_set: Vec::new(),
        latency: None,
    };

    match outcome {
        Outcome::ModelAnswered { slots, .. } => {
            let Some(slot) = slots
                .get(PR_TRIAGE_DECISION_SLOT)
                .and_then(|v| v.as_object())
            else {
                out.reason = "slot_missing".to_string();
                return out;
            };
            if slot.get("degraded").and_then(|v| v.as_bool()) != Some(false) {
                out.reason = "slot_degraded".to_string();
                return out;
            }
            if slot.get("noul").and_then(|v| v.as_bool()) != Some(false) {
                out.reason = "slot_abstained".to_string();
                return out;
            }
            if let Some(score) = slot.get("score").and_then(|v| v.as_f64()) {
                out.score = score;
            }
            if let Some(items) = slot.get("conformal_set").and_then(|v| v.as_array()) {
                out.conformal_set = items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
            let Some(val) = slot.get("value").and_then(|v| v.as_str()) else {
                out.reason = "invalid_slot_value".to_string();
                return out;
            };
            match val {
                PR_TRIAGE_DECISION_PASS => {
                    out.decision = PR_TRIAGE_DECISION_PASS;
                    out.pass = true;
                    out.escalate = false;
                }
                PR_TRIAGE_DECISION_ESCALATE => {
                    out.reason = "model_escalated".to_string();
                }
                _ => {
                    out.reason = "unknown_decision".to_string();
                }
            }
            out
        }
        Outcome::ModelAbstained { .. } => {
            out.reason = "model_abstained".to_string();
            out
        }
        Outcome::RequestRefused { kind } => {
            out.reason = if kind.is_empty() {
                "request_refused".to_string()
            } else {
                format!("request_refused:{kind}")
            };
            out
        }
        Outcome::BackendFailed { kind } => {
            out.reason = if kind.is_empty() {
                "backend_failed".to_string()
            } else {
                format!("backend_failed:{kind}")
            };
            out
        }
        Outcome::Unavailable { reason } => {
            out.reason = format!("unavailable:{}", reason.as_str());
            out
        }
        Outcome::NotAsked { reason } => {
            out.reason = format!("not_asked:{}", reason.as_str());
            out
        }
    }
}

/// Sends a `pr.triage.v1` request line over `socket` with single-deadline
/// framing and returns its fail-closed [`PrTriageOutcome`].
pub fn ask_pr_triage(socket: &Path, line: &[u8], timeout: Duration) -> PrTriageOutcome {
    let slots = pr_triage_slots();
    let started = Instant::now();
    let outcome = ask_for_slots(socket, line, &slots, timeout);
    let latency = outcome.asked().then(|| started.elapsed());
    let mut parsed = parse_pr_triage_result(&outcome);
    parsed.latency = latency;
    parsed
}

/// Standard padded RFC 4648 base64 encoder with zero external dependencies.
fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}
