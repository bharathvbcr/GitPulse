// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one request GitPulse sends: `gitpulse.commit_type`.
//!
//! The shape is pinned by `docs/caller-contract.md` §4 in Lappi-decision. Task,
//! question and slot name are rendered into the model's prompt, so a renamed
//! one would serve a prompt the model never saw; the option list is
//! [`crate::ai::commit_brief::KNOWN_TYPES`], in its order, and nowhere else.
//! No release trains this family yet, so today every request is refused
//! `task_not_trained`; that refusal is what the wiring shows until one does.

use base64::Engine as _;
use serde::Serialize;

use super::client::{NotAskedReason, MAX_PAYLOAD_BYTES, SCHEMA_VERSION};
use crate::ai::commit_brief::KNOWN_TYPES;

pub const APP: &str = "gitpulse";
pub const COMMIT_TYPE_TASK: &str = "gitpulse.commit_type";
pub const COMMIT_TYPE_QUESTION: &str =
    "Which conventional commit type describes this staged change?";
pub const COMMIT_TYPE_SLOT: &str = "commit_type";

pub const PR_TRIAGE_TASK: &str = "gitpulse.pr_triage";
pub const PR_TRIAGE_SCHEMA_VERSION: u64 = 2;
pub const PR_TRIAGE_QUESTION: &str = "Which review priority fits this pull request triage summary?";
pub const PR_TRIAGE_SLOT: &str = "triage_priority";
pub const PR_TRIAGE_PRIORITIES: &[&str] = &["low", "medium", "high", "critical"];
pub const PR_TRIAGE_STACK_CONFLICT_SLOT: &str = "stack_conflict";
pub const PR_TRIAGE_STACK_CONFLICTS: &[&str] = &["none", "minor", "blocking"];
pub const PR_TRIAGE_REVIEWER_ROUTE_SLOT: &str = "reviewer_route";
pub const PR_TRIAGE_REVIEWER_ROUTES: &[&str] = &["self", "peer", "owner", "security"];

/// Field order is the order `docs/schema-api.md` shows a request in. A derived
/// struct keeps it whatever features `serde_json` was built with.
#[derive(Serialize)]
struct Request<'a> {
    schema_version: u64,
    task: &'static str,
    context_b64: String,
    context_len: usize,
    question: &'static str,
    slots: &'a [ChoiceSlot<'a>],
    route: &'static str,
    example_id: String,
    metadata: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
struct ChoiceSlot<'a> {
    name: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    options: &'a [&'a str],
}

fn build_multi_choice_request(
    task: &'static str,
    question: &'static str,
    slots: &[ChoiceSlot<'_>],
    context: &[u8],
    record_id: &str,
    metadata: serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<u8>, NotAskedReason> {
    let request = Request {
        schema_version: SCHEMA_VERSION,
        task,
        context_b64: base64::engine::general_purpose::STANDARD.encode(context),
        context_len: context.len(),
        question,
        slots,
        route: "generic",
        example_id: format!("{APP}:{task}:{record_id}"),
        metadata,
    };
    // Serialising a struct of strings, integers and an empty/small map does not fail;
    // were it ever to, the request is not sent rather than sent malformed.
    let line = serde_json::to_vec(&request).map_err(|_| NotAskedReason::RequestNotBuilt)?;
    if line.len() > MAX_PAYLOAD_BYTES {
        return Err(NotAskedReason::OverPayloadCap);
    }
    Ok(line)
}

fn build_choice_request(
    task: &'static str,
    question: &'static str,
    slot_name: &'static str,
    options: &[&str],
    context: &[u8],
    record_id: &str,
) -> Result<Vec<u8>, NotAskedReason> {
    let slots = [ChoiceSlot {
        name: slot_name,
        kind: "choice",
        options,
    }];
    build_multi_choice_request(
        task,
        question,
        &slots,
        context,
        record_id,
        serde_json::Map::new(),
    )
}

/// The request line for `diff` (the staged unified diff, as bytes), or why it
/// is not sent.
///
/// `context_b64` is standard, padded base64 of exactly these bytes and
/// `context_len` is their count, so a payload truncated in transit that still
/// decodes is refused by the agent rather than answered. A line over the
/// agent's cap is not built for sending at all.
pub fn commit_type_request(diff: &[u8], record_id: &str) -> Result<Vec<u8>, NotAskedReason> {
    build_choice_request(
        COMMIT_TYPE_TASK,
        COMMIT_TYPE_QUESTION,
        COMMIT_TYPE_SLOT,
        KNOWN_TYPES,
        diff,
        record_id,
    )
}

/// Legacy single-slot request line for `gitpulse.pr_triage` (`triage_priority`
/// only), tagged `metadata.triage_schema_version = 1`.
pub fn pr_triage_v1_request(context: &[u8], record_id: &str) -> Result<Vec<u8>, NotAskedReason> {
    let slots = [ChoiceSlot {
        name: PR_TRIAGE_SLOT,
        kind: "choice",
        options: PR_TRIAGE_PRIORITIES,
    }];
    let mut metadata = serde_json::Map::new();
    metadata.insert(
        "triage_schema_version".to_string(),
        serde_json::Value::from(1_u64),
    );
    build_multi_choice_request(
        PR_TRIAGE_TASK,
        PR_TRIAGE_QUESTION,
        &slots,
        context,
        record_id,
        metadata,
    )
}

/// The versioned multi-slot request line for `gitpulse.pr_triage` over bounded,
/// redacted local triage context bytes, or why it is not sent.
///
/// Includes `triage_priority` plus optional `stack_conflict` and `reviewer_route`
/// choice slots, tagged with `metadata.triage_schema_version = 2`. Wire
/// `schema_version` stays pinned to [`SCHEMA_VERSION`] (1).
pub fn pr_triage_request(context: &[u8], record_id: &str) -> Result<Vec<u8>, NotAskedReason> {
    let slots = [
        ChoiceSlot {
            name: PR_TRIAGE_SLOT,
            kind: "choice",
            options: PR_TRIAGE_PRIORITIES,
        },
        ChoiceSlot {
            name: PR_TRIAGE_STACK_CONFLICT_SLOT,
            kind: "choice",
            options: PR_TRIAGE_STACK_CONFLICTS,
        },
        ChoiceSlot {
            name: PR_TRIAGE_REVIEWER_ROUTE_SLOT,
            kind: "choice",
            options: PR_TRIAGE_REVIEWER_ROUTES,
        },
    ];
    let mut metadata = serde_json::Map::new();
    metadata.insert(
        "triage_schema_version".to_string(),
        serde_json::Value::from(PR_TRIAGE_SCHEMA_VERSION),
    );
    build_multi_choice_request(
        PR_TRIAGE_TASK,
        PR_TRIAGE_QUESTION,
        &slots,
        context,
        record_id,
        metadata,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_is_exactly_the_pinned_shape() {
        let line = commit_type_request(b"diff --git a/x b/x\n", "0123456789abcdef0123456789abcdef")
            .expect("a small diff is sent");
        let text = String::from_utf8(line).expect("a JSON line is UTF-8");
        assert_eq!(
            text,
            concat!(
                r#"{"schema_version":1,"task":"gitpulse.commit_type","#,
                r#""context_b64":"ZGlmZiAtLWdpdCBhL3ggYi94Cg==","context_len":19,"#,
                r#""question":"Which conventional commit type describes this staged change?","#,
                r#""slots":[{"name":"commit_type","type":"choice","options":["feat","fix","refactor","docs","test","chore","perf","build","ci","style","revert"]}],"#,
                r#""route":"generic","example_id":"gitpulse:gitpulse.commit_type:0123456789abcdef0123456789abcdef","metadata":{}}"#
            )
        );
        assert!(!text.contains('\n'), "a request is one line");
    }

    #[test]
    fn pr_triage_request_matches_schema_version_one_contract() {
        let context = br#"{"risk":"high","files":3}"#;
        let line = pr_triage_request(context, "fedcba9876543210fedcba9876543210")
            .expect("small triage context is sent");
        let text = String::from_utf8(line).expect("a JSON line is UTF-8");
        assert!(!text.contains('\n'), "a request is one line");
        let value: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["task"], PR_TRIAGE_TASK);
        assert_eq!(value["context_len"], context.len());
        assert_eq!(value["question"], PR_TRIAGE_QUESTION);
        assert_eq!(value["slots"][0]["name"], PR_TRIAGE_SLOT);
        assert_eq!(value["slots"][0]["type"], "choice");
        assert_eq!(
            value["slots"][0]["options"],
            serde_json::json!(["low", "medium", "high", "critical"])
        );
        assert_eq!(value["route"], "generic");
        assert_eq!(
            value["example_id"],
            "gitpulse:gitpulse.pr_triage:fedcba9876543210fedcba9876543210"
        );
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(value["context_b64"].as_str().expect("base64 string"))
            .expect("canonical base64");
        assert_eq!(decoded, context);
    }

    #[test]
    fn pr_triage_request_over_payload_cap_is_refused() {
        let context = vec![b'a'; MAX_PAYLOAD_BYTES / 4 * 3 + 1];
        assert_eq!(
            pr_triage_request(&context, "00000000000000000000000000000000"),
            Err(NotAskedReason::OverPayloadCap)
        );
    }

    #[test]
    fn context_is_the_bytes_not_a_reencoded_string() {
        // Invalid UTF-8 and a NUL survive byte-exact, and the length counts bytes.
        let bytes = [0xff_u8, 0x00, b'a', 0xc3];
        let line = commit_type_request(&bytes, "00000000000000000000000000000000")
            .expect("small context is sent");
        let value: serde_json::Value = serde_json::from_slice(&line).expect("valid JSON");
        let encoded = value["context_b64"].as_str().expect("a string");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("canonical base64");
        assert_eq!(decoded, bytes);
        assert_eq!(value["context_len"], 4);
        assert_eq!(encoded.len() % 4, 0, "padded");
    }

    #[test]
    fn a_line_over_the_cap_is_not_asked() {
        // Base64 inflates by 4/3: this many bytes cannot fit under the cap.
        let diff = vec![b'+'; MAX_PAYLOAD_BYTES / 4 * 3 + 1];
        assert_eq!(
            commit_type_request(&diff, "00000000000000000000000000000000"),
            Err(NotAskedReason::OverPayloadCap)
        );
    }

    #[test]
    fn the_option_list_is_the_classifiers_own() {
        assert_eq!(
            KNOWN_TYPES,
            &[
                "feat", "fix", "refactor", "docs", "test", "chore", "perf", "build", "ci", "style",
                "revert"
            ],
            "caller-contract §4 pins this order; changing it changes the served prompt"
        );
    }

    #[test]
    fn pr_triage_request_encodes_v2_stack_aware_multi_slot_schema() {
        let raw = pr_triage_request(b"{\"file_count\":2}", "abcdef0123456789abcdef0123456789")
            .expect("small request");
        assert!(!raw.contains(&b'\n'), "a request is one line");
        let value: serde_json::Value = serde_json::from_slice(&raw).expect("valid JSON");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["task"], PR_TRIAGE_TASK);
        assert_eq!(
            value["metadata"]["triage_schema_version"],
            PR_TRIAGE_SCHEMA_VERSION
        );
        let slots = value["slots"].as_array().expect("slots array");
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0]["name"], PR_TRIAGE_SLOT);
        assert_eq!(slots[0]["options"], serde_json::json!(PR_TRIAGE_PRIORITIES));
        assert_eq!(slots[1]["name"], PR_TRIAGE_STACK_CONFLICT_SLOT);
        assert_eq!(
            slots[1]["options"],
            serde_json::json!(PR_TRIAGE_STACK_CONFLICTS)
        );
        assert_eq!(slots[2]["name"], PR_TRIAGE_REVIEWER_ROUTE_SLOT);
        assert_eq!(
            slots[2]["options"],
            serde_json::json!(PR_TRIAGE_REVIEWER_ROUTES)
        );
    }

    #[test]
    fn pr_triage_v1_request_keeps_single_slot_wire_shape() {
        let raw = pr_triage_v1_request(b"{\"file_count\":1}", "abcdef0123456789abcdef0123456789")
            .expect("small request");
        assert!(!raw.contains(&b'\n'), "a request is one line");
        let value: serde_json::Value = serde_json::from_slice(&raw).expect("valid JSON");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["task"], PR_TRIAGE_TASK);
        assert_eq!(value["metadata"]["triage_schema_version"], 1);
        let slots = value["slots"].as_array().expect("slots array");
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0]["name"], PR_TRIAGE_SLOT);
    }
}
