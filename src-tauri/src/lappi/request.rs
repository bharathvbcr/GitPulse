// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical Lappi request builders for GitPulse, delegated to the vendored
//! [`dc_lappi`] crate (`DevCouncil/rust/dc-lappi`).
//!
//! Both `gitpulse.commit_type` and `pr.triage.v1` are registered in
//! `DevCouncil/protocols/lappi/tasks.schema.json` and encoded identically by
//! `dc_lappi`.

use super::client::NotAskedReason;

pub use dc_lappi::request::{
    commit_type_slots, pr_triage_slots, COMMIT_TYPE_OPTIONS, COMMIT_TYPE_QUESTION,
    COMMIT_TYPE_SLOT, COMMIT_TYPE_TASK, PR_TRIAGE_DECISION_ESCALATE, PR_TRIAGE_DECISION_OPTIONS,
    PR_TRIAGE_DECISION_PASS, PR_TRIAGE_DECISION_SLOT, PR_TRIAGE_QUESTION, PR_TRIAGE_SCHEMA_VERSION,
    PR_TRIAGE_TASK,
};

pub const APP: &str = "gitpulse";

/// Builds the canonical `gitpulse.commit_type` NDJSON request line (without
/// trailing newline) via [`dc_lappi::commit_type_request`].
pub fn commit_type_request(diff: &[u8], record_id: &str) -> Result<Vec<u8>, NotAskedReason> {
    dc_lappi::commit_type_request(APP, diff, record_id)
}

/// Builds the canonical `pr.triage.v1` NDJSON request line (without trailing
/// newline) via [`dc_lappi::pr_triage_request`].
pub fn pr_triage_request(context: &[u8], record_id: &str) -> Result<Vec<u8>, NotAskedReason> {
    dc_lappi::pr_triage_request(APP, context, record_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::commit_brief::KNOWN_TYPES;
    use crate::lappi::client::MAX_PAYLOAD_BYTES;
    use base64::Engine as _;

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
    fn pr_triage_request_matches_canonical_pr_triage_v1_contract() {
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
        assert_eq!(value["slots"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["slots"][0]["name"], PR_TRIAGE_DECISION_SLOT);
        assert_eq!(value["slots"][0]["type"], "choice");
        assert_eq!(
            value["slots"][0]["options"],
            serde_json::json!(["pass", "escalate"])
        );
        assert_eq!(value["route"], "generic");
        assert_eq!(
            value["example_id"],
            "gitpulse:pr.triage.v1:fedcba9876543210fedcba9876543210"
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
        let diff = vec![b'+'; MAX_PAYLOAD_BYTES / 4 * 3 + 1];
        assert_eq!(
            commit_type_request(&diff, "00000000000000000000000000000000"),
            Err(NotAskedReason::OverPayloadCap)
        );
    }

    #[test]
    fn the_option_list_matches_canonical_commit_type_options() {
        assert_eq!(
            KNOWN_TYPES, COMMIT_TYPE_OPTIONS,
            "caller-contract §4 pins this order; changing it changes the served prompt"
        );
    }
}
