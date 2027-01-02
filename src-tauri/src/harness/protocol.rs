// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Wire types for the MANVI host plane (`manvi serve`).
//!
//! The transport is NDJSON in both directions: one request object per line on
//! the child's stdin, exactly one response object per line on its stdout. The
//! harness ignores unknown request fields and we ignore unknown result fields,
//! so a newer sidecar can add result fields without breaking this build.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Protocol major version this client was written against.
pub const PROTOCOL_VERSION: i64 = 1;

/// Lowercase hex SHA-256 of `contracts/serve.ops.schema.json` compiled into
/// this binary by `build.rs`. Compared against `HelloResult.contract_digest`
/// on every `manvi serve` handshake so contract drift fails closed locally.
pub const COMPILED_CONTRACT_DIGEST: &str = env!("WAYLODE_SERVE_CONTRACT_DIGEST");

/// Whether that contract declares `approval_ticket` on a command check. Without
/// it no ticket is signed or sent, and a change to GitHub is judged as it always
/// was. It turns on when the pinned contract moves to a Manvi that has tickets.
pub const CONTRACT_TAKES_TICKETS: bool =
    matches!(env!("WAYLODE_SERVE_TAKES_TICKETS").as_bytes(), b"1");

pub const OP_HELLO: &str = "hello";
pub const OP_POLICY_CHECK_FILE: &str = "policy.check.file";
pub const OP_POLICY_CHECK_COMMAND: &str = "policy.check.command";
pub const OP_CAPABILITY_PROBE: &str = "capability.probe";
pub const OP_LOCAL_SCAN: &str = "local.scan";
pub const OP_CHAT_PREPARE: &str = "chat.prepare";
pub const OP_CHAT_SETTLE: &str = "chat.settle";
pub const OP_CHAT_FORGET: &str = "chat.forget";
/// The hosted server's own account of itself and its jobs. Answered to a
/// connection that does not control the server.
pub const OP_SERVE_STATUS: &str = "serve.status";
/// Ends every run a hosted server holds, waiting a bounded time (`wait_ms`).
pub const OP_SERVE_STOP_ALL: &str = "serve.stop_all";
/// Transfers controller ownership of a hosted server to the calling connection.
pub const OP_SERVE_TAKEOVER: &str = "serve.takeover";
/// Reads the profile worker's enhancement configuration.
pub const OP_WORK_ENHANCEMENTS_CONFIGURATION: &str = "work.enhancements.configuration";
/// A Mavi thread that Manvi runs. Off unless the person turned it on.
pub const OP_MAVI_START: &str = "work.mavi.start";
pub const OP_MAVI_SEND: &str = "work.mavi.send";
/// Its events since a sequence number, waiting a bounded time (`wait_ms`).
pub const OP_MAVI_POLL: &str = "work.mavi.poll";
pub const OP_MAVI_ANSWER: &str = "work.mavi.answer";
pub const OP_MAVI_INTERRUPT: &str = "work.mavi.interrupt";
pub const OP_MAVI_STOP: &str = "work.mavi.stop";

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub id: String,
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Response {
    pub id: String,
    pub ok: bool,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<WireError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HelloResult {
    #[serde(default)]
    pub protocol: i64,
    #[serde(default)]
    pub ops: Vec<String>,
    #[serde(default)]
    pub posture: String,
    /// Coding agents the running harness has a *managed* adapter for.
    ///
    /// `None` means this build did not say — every Manvi that predates the
    /// field omits it — and must never be read as "it has none". `ops` cannot
    /// stand in: `work.runs.managed.prepare` is registered whenever a managed
    /// runner exists, so a codex-only harness and a codex+claude harness
    /// advertise the identical operation.
    #[serde(default)]
    pub managed_providers: Option<Vec<String>>,
    /// Optional managed runner capabilities advertised by `manvi serve` `hello`
    /// (e.g. `"git_hooks_path"`, `"progress_supervisor"`). `None` means an older
    /// Manvi build that predates the field.
    #[serde(default)]
    pub managed_capabilities: Option<Vec<String>>,
    /// Each served op's lane and server-side deadline. `None` means this Manvi
    /// predates the field and did not say; it is never read as "no deadlines".
    #[serde(default)]
    pub op_limits: Option<std::collections::HashMap<String, OpLimit>>,
    /// Whether this process keeps provider credentials from every child it
    /// starts, and which variables that covers. `None` means a build that
    /// predates the fields, which does not withhold them.
    #[serde(default)]
    pub withholds_provider_credentials: Option<bool>,
    #[serde(default)]
    pub withheld_provider_env: Option<Vec<String>>,
    /// Pinned `@bharathvbcr/shared-contracts` version reported by `manvi serve` `hello`.
    /// `None` means a legacy Manvi build that predates contract bundle handshakes.
    #[serde(default)]
    pub contract_package_version: Option<String>,
    /// Canonical SHA-256 digest of the shared contracts manifest reported by `manvi serve` `hello`.
    /// `None` means a legacy Manvi build that predates contract bundle handshakes.
    #[serde(default)]
    pub contract_manifest_digest: Option<String>,
    /// Lowercase hex SHA-256 of `packages/shared-contracts/serve.ops.schema.json` embedded into
    /// the running `manvi` binary at build time. `None` means an older `manvi`
    /// that predates digest advertising; callers warn rather than hard-fail.
    #[serde(default)]
    pub contract_digest: Option<String>,
}

/// Verdict for comparing a sidecar's `HelloResult.contract_digest` against
/// [`COMPILED_CONTRACT_DIGEST`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractDigestStatus {
    /// Sidecar advertised the exact SHA-256 compiled into this build.
    Matched,
    /// Sidecar omitted `contract_digest` (or sent `null`), indicating an older
    /// `manvi` build; callers degrade gracefully with a warning.
    Missing,
    /// Sidecar advertised a different digest (or an empty string); callers
    /// must fail closed with an actionable upgrade diagnostic.
    Mismatch { expected: String, actual: String },
}

/// One op's lane and the deadline Manvi enforces on it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpLimit {
    #[serde(default)]
    pub lane: String,
    /// Zero for an op Manvi answers inline and never holds.
    #[serde(default)]
    pub deadline_ms: u64,
}

/// What the installed harness says about its adapter for one provider.
///
/// Three outcomes, never two. Collapsing `Unknown` into `Absent` would let a
/// harness that was never asked refuse a lane that works, and collapsing it
/// into `Present` would put the repository's single run slot behind a launch
/// that cannot start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedAdapter {
    /// The harness published its adapter set and this provider is in it.
    Present,
    /// The harness published its adapter set and this provider is not in it.
    /// `published` is what it did list, for an error that names the truth.
    Absent { published: Vec<String> },
    /// The harness published no adapter set, so nothing was verified.
    /// `reason` says why, in the harness's own terms where there is one.
    Unknown { reason: String },
}

impl HelloResult {
    /// Classifies one provider against this handshake. The only place that
    /// decision is made; callers branch on the verdict rather than re-reading
    /// `managed_providers` and inventing a fourth opinion about it.
    pub fn managed_adapter(&self, provider: &str) -> ManagedAdapter {
        match &self.managed_providers {
            Some(published) if published.iter().any(|p| p == provider) => ManagedAdapter::Present,
            Some(published) => ManagedAdapter::Absent {
                published: published.clone(),
            },
            None => ManagedAdapter::Unknown {
                reason: "this Manvi build does not report which managed adapters it has".into(),
            },
        }
    }

    /// Returns whether the sidecar explicitly advertised `capability` in
    /// `hello.managed_capabilities`. Returns `false` when the field is absent
    /// (older Manvi builds that ignore unknown JSON fields).
    pub fn supports_managed_capability(&self, capability: &str) -> bool {
        self.managed_capabilities
            .as_ref()
            .is_some_and(|caps| caps.iter().any(|c| c == capability))
    }

    /// Classifies `self.contract_digest` against `expected` (normally
    /// [`COMPILED_CONTRACT_DIGEST`]).
    pub fn contract_digest_status(&self, expected: &str) -> ContractDigestStatus {
        match &self.contract_digest {
            None => ContractDigestStatus::Missing,
            Some(actual) if actual == expected => ContractDigestStatus::Matched,
            Some(actual) => ContractDigestStatus::Mismatch {
                expected: expected.to_owned(),
                actual: actual.clone(),
            },
        }
    }
}

#[cfg(test)]
mod contract_digest_tests {
    use super::*;

    #[test]
    fn compiled_contract_digest_is_valid_sha256_hex() {
        assert_eq!(COMPILED_CONTRACT_DIGEST.len(), 64);
        assert!(
            COMPILED_CONTRACT_DIGEST
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "expected lowercase hex sha256, got {COMPILED_CONTRACT_DIGEST:?}"
        );
    }

    #[test]
    fn contract_digest_status_matches_warns_on_missing_and_fails_on_mismatch() {
        let matched: HelloResult = serde_json::from_str(&format!(
            r#"{{"protocol":1,"ops":[],"posture":"host","contract_digest":"{COMPILED_CONTRACT_DIGEST}"}}"#
        ))
        .unwrap();
        assert_eq!(
            matched.contract_digest_status(COMPILED_CONTRACT_DIGEST),
            ContractDigestStatus::Matched
        );

        let omitted: HelloResult =
            serde_json::from_str(r#"{"protocol":1,"ops":[],"posture":"host"}"#).unwrap();
        assert_eq!(
            omitted.contract_digest_status(COMPILED_CONTRACT_DIGEST),
            ContractDigestStatus::Missing
        );

        let explicit_null: HelloResult = serde_json::from_str(
            r#"{"protocol":1,"ops":[],"posture":"host","contract_digest":null}"#,
        )
        .unwrap();
        assert_eq!(
            explicit_null.contract_digest_status(COMPILED_CONTRACT_DIGEST),
            ContractDigestStatus::Missing
        );

        let mismatched: HelloResult = serde_json::from_str(
            r#"{"protocol":1,"ops":[],"posture":"host","contract_digest":"deadbeef"}"#,
        )
        .unwrap();
        assert_eq!(
            mismatched.contract_digest_status(COMPILED_CONTRACT_DIGEST),
            ContractDigestStatus::Mismatch {
                expected: COMPILED_CONTRACT_DIGEST.to_owned(),
                actual: "deadbeef".to_owned(),
            }
        );

        assert!(
            serde_json::from_str::<HelloResult>(
                r#"{"protocol":1,"ops":[],"posture":"host","contract_digest":123}"#
            )
            .is_err(),
            "non-string contract_digest must be rejected as a protocol error"
        );
    }

    #[test]
    fn contract_takes_tickets_and_digest_matches_synced_schema() {
        use sha2::{Digest as _, Sha256};

        const {
            assert!(
                CONTRACT_TAKES_TICKETS,
                "CONTRACT_TAKES_TICKETS must be true when synced with a ticket-capable Manvi serve.ops.schema.json"
            );
        }
        let schema_bytes =
            include_bytes!("../../../packages/shared-contracts/serve.ops.schema.json");
        let digest = Sha256::digest(schema_bytes);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            COMPILED_CONTRACT_DIGEST, hex,
            "COMPILED_CONTRACT_DIGEST must match packages/shared-contracts/serve.ops.schema.json"
        );
    }
}

#[cfg(test)]
mod managed_adapter_tests {
    use super::*;

    fn hello(managed: Option<&[&str]>) -> HelloResult {
        HelloResult {
            protocol: 1,
            ops: vec!["work.runs.managed.prepare".into()],
            posture: "host".into(),
            managed_providers: managed
                .map(|list| list.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>()),
            op_limits: None,
            ..Default::default()
        }
    }

    /// The three verdicts must stay three. A harness that was never asked and
    /// a harness that answered "none" look identical the moment they are
    /// merged, and merging them breaks in opposite directions: fold Unknown
    /// into Absent and every older build loses a managed lane that works; fold
    /// it into Present and the repository's one run slot goes to a launch that
    /// cannot start.
    #[test]
    fn an_unreported_adapter_set_is_neither_present_nor_absent() {
        assert_eq!(
            hello(Some(&["codex", "claude"])).managed_adapter("claude"),
            ManagedAdapter::Present
        );
        assert_eq!(
            hello(Some(&["codex"])).managed_adapter("claude"),
            ManagedAdapter::Absent {
                published: vec!["codex".into()]
            },
        );
        // The empty list is a real answer — "a managed lane with no adapters"
        // — and must not read as silence.
        assert_eq!(
            hello(Some(&[])).managed_adapter("claude"),
            ManagedAdapter::Absent { published: vec![] },
        );
        let silent = hello(None).managed_adapter("claude");
        assert!(
            matches!(&silent, ManagedAdapter::Unknown { reason } if reason.contains("does not report")),
            "a build that published nothing must say so, not answer for it: {silent:?}"
        );
    }

    /// The op list was the obvious place to look and cannot answer: a
    /// codex-only build and a codex+claude build register the identical
    /// operation. This is the whole reason the adapter set travels separately.
    #[test]
    fn serving_the_managed_op_says_nothing_about_which_providers_it_drives() {
        let codex_only = hello(Some(&["codex"]));
        let both = hello(Some(&["codex", "claude"]));
        assert_eq!(codex_only.ops, both.ops);
        assert_ne!(
            codex_only.managed_adapter("claude"),
            both.managed_adapter("claude")
        );
    }

    /// Hostile and malformed handshakes, because this field decides whether a
    /// launch is offered and the reply is one line of NDJSON from a child
    /// process that may be any version, corrupted, or half-written.
    #[test]
    fn a_malformed_adapter_set_never_silently_becomes_an_answer() {
        // `null` is silence, not "no adapters". A harness that sends it has
        // told us nothing, and Unknown is the only honest reading.
        let null: HelloResult = serde_json::from_str(
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":null}"#,
        )
        .unwrap();
        assert!(matches!(
            null.managed_adapter("codex"),
            ManagedAdapter::Unknown { .. }
        ));

        // Wrong types are refused outright rather than coerced. A hello this
        // build cannot read is a protocol fault, and guessing at it is how a
        // gate comes to pass on a payload nobody understood. Loud beats quiet:
        // the caller already treats a failed handshake as "not verified".
        for hostile in [
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":"codex"}"#,
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":[1,2]}"#,
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":{"codex":true}}"#,
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":[null]}"#,
        ] {
            assert!(
                serde_json::from_str::<HelloResult>(hostile).is_err(),
                "a hello this build cannot read was accepted: {hostile}"
            );
        }

        // A field this build has never heard of is ignored, so a newer harness
        // does not break an older host. Only a *type* change on a field we do
        // read is a break, which is the case above.
        let newer: HelloResult = serde_json::from_str(
            r#"{"protocol":1,"ops":[],"posture":"host","managed_providers":["codex"],"future":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!(newer.managed_adapter("codex"), ManagedAdapter::Present);

        // Adversarial-but-well-typed content stays data: no provider matches
        // by prefix, case, whitespace or substring, because a launch routed by
        // a near-miss would reach an adapter written for someone else.
        let tricky = hello(Some(&["CODEX", "codex ", " codex", "codexx", "cod"]));
        assert!(matches!(
            tricky.managed_adapter("codex"),
            ManagedAdapter::Absent { .. }
        ));
        assert_eq!(
            hello(Some(&["codex"])).managed_adapter("codex"),
            ManagedAdapter::Present
        );
        // Including the empty provider name, which is what an absent field in
        // a caller's own payload would degrade to.
        assert!(matches!(
            hello(Some(&["codex"])).managed_adapter(""),
            ManagedAdapter::Absent { .. }
        ));
    }

    /// A large or duplicated adapter set is carried, not truncated, at the
    /// decision boundary — the bound belongs where it is *rendered*, so a
    /// caller asking "is claude present?" still gets the true answer.
    #[test]
    fn a_large_adapter_set_still_answers_precisely() {
        let mut many: Vec<String> = (0..5_000).map(|i| format!("provider-{i}")).collect();
        many.push("claude".into());
        many.extend(std::iter::repeat_n("codex".to_string(), 100));
        let hello = HelloResult {
            protocol: 1,
            ops: vec![],
            posture: "host".into(),
            managed_providers: Some(many),
            op_limits: None,
            ..Default::default()
        };
        assert_eq!(hello.managed_adapter("claude"), ManagedAdapter::Present);
        assert_eq!(hello.managed_adapter("codex"), ManagedAdapter::Present);
        assert!(matches!(
            hello.managed_adapter("grok"),
            ManagedAdapter::Absent { .. }
        ));
    }

    /// A field absent from the wire decodes as Unknown rather than defaulting
    /// to an empty list — `#[serde(default)]` on a `Vec` would have produced
    /// exactly the collapse the type exists to prevent.
    #[test]
    fn an_older_harnesss_handshake_decodes_as_unknown() {
        let old: HelloResult =
            serde_json::from_str(r#"{"protocol":1,"ops":["hello"],"posture":"host"}"#).unwrap();
        assert!(matches!(
            old.managed_adapter("codex"),
            ManagedAdapter::Unknown { .. }
        ));
        let new: HelloResult = serde_json::from_str(
            r#"{"protocol":1,"ops":["hello"],"posture":"host","managed_providers":["codex"]}"#,
        )
        .unwrap();
        assert_eq!(new.managed_adapter("codex"), ManagedAdapter::Present);
    }
}

/// One policy decision, exactly as the gate rendered it.
///
/// The field names mirror the harness's own decision record rather than the
/// prose in its docs: `action`/`severity`/`demoted` is what the wire carries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawDecision {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub rule: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub task_id: String,
    /// Non-empty when a soft denial was demoted to an allow by the host
    /// posture. A demoted allow is not a clean pass and must not be shown as
    /// one.
    #[serde(default)]
    pub demoted: String,
    /// Non-empty when an override grant cleared a soft block. The harness
    /// reports `allow`, but a granted allow is not a clean pass either: the
    /// rule fired and a human waived it.
    #[serde(default)]
    pub grant_id: String,
    /// Who issued the grant named by `grant_id`.
    #[serde(default)]
    pub granted_by: String,
    /// Non-empty when the write was authorised by scope the *executor appended
    /// to its own task*, rather than by the plan the task was created with.
    ///
    /// Reported apart from `grant_id` because a grant expires and appended
    /// scope does not. Without this field every later write against that scope
    /// reports as an ordinary planned write, in this run and every run after
    /// it — which is exactly how a self-granted widening launders into a plan.
    #[serde(default)]
    pub widened: String,
    /// Names checks that could not run. A decision reached without the repo
    /// map is not the same decision as one reached with it.
    #[serde(default)]
    pub degraded: Vec<String>,
    /// Non-empty when a signed approval ticket cleared a remote PR mutation block.
    #[serde(default)]
    pub ticket_id: String,
    /// Key fingerprint of the Ed25519 key that signed `ticket_id`.
    #[serde(default)]
    pub key_id: String,
}

/// A model's discovered dimensions, and where each answer came from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProbeResult {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub context_window: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub discovered: bool,
    #[serde(default)]
    pub describe: String,
    #[serde(default)]
    pub max_output_tokens: i64,
    #[serde(default)]
    pub capabilities_known: bool,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default)]
    pub embedding: bool,
    #[serde(default)]
    pub served: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrepareResult {
    #[serde(default)]
    pub steps: Vec<PrepareStep>,
    #[serde(default)]
    pub before_tokens: i64,
    #[serde(default)]
    pub after_tokens: i64,
    #[serde(default)]
    pub threshold_tokens: i64,
    #[serde(default)]
    pub target_tokens: i64,
    /// True when compaction ran out of room: the request will overflow the
    /// server's window. Surfaced, never swallowed.
    #[serde(default)]
    pub insufficient: bool,
    #[serde(default)]
    pub calibration_ratio: f64,
    #[serde(default)]
    pub calibration_samples: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrepareStep {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub from_bytes: i64,
    #[serde(default)]
    pub to_bytes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SettleResult {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub prefill_disproved: bool,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub reclassified: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub truncated_mid_call: bool,
    #[serde(default)]
    pub retry_message: String,
}

/// One model a local server reports, from `local.scan`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ScanModel {
    #[serde(default)]
    pub id: String,
    /// Zero when the server reported no window. Zero is *unreported*, not
    /// "no context"; `context_window_source` says which.
    #[serde(default)]
    pub context_window: i64,
    #[serde(default)]
    pub context_window_source: String,
    /// A window the scanner read off the server and refused as implausible.
    /// Non-zero only when it was, so the refusal is visible rather than silent.
    #[serde(default)]
    pub implausible_window: i64,
    /// Whether the three capability flags below mean anything.
    ///
    /// Without this, "does not support tools" and "nobody asked" are the same
    /// `false`, and the UI renders a capable model as incapable — or offers a
    /// tool-calling feature on one that cannot, and the failure looks like the
    /// user's configuration.
    #[serde(default)]
    pub capabilities_known: bool,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default)]
    pub supports_vision: bool,
    /// Whether the model generates text at all. An embedding model answers the
    /// same listing as every chat model.
    #[serde(default)]
    pub supports_completion: bool,
}

/// One local model server that answered a scan.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ScanServer {
    #[serde(default)]
    pub base_url: String,
    /// How the server identified itself. `openai-compatible` means it answered
    /// `/v1/models` and nothing else the harness knows to ask — a working
    /// server, and more honest than naming a runtime from the port number.
    #[serde(default)]
    pub runtime: String,
    /// Only Ollama reports one. Never load-bearing.
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub models: Vec<ScanModel>,
}

/// What one discovery sweep found.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ScanResult {
    #[serde(default)]
    pub servers: Vec<ScanServer>,
    /// How many endpoints were probed. "Nothing is running" and "we only
    /// looked in one place" are different answers, and this is the difference.
    #[serde(default)]
    pub scanned: i64,
    /// Whether per-model capabilities were asked for at all.
    #[serde(default)]
    pub capabilities: bool,
}

/// Go sends an empty list as `null`.
fn null_is_empty<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaviStartParams {
    pub session_id: String,
    pub provider: String,
    pub cwd: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviStartResult {
    pub session_id: String,
    #[serde(default)]
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaviSendParams {
    pub session_id: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaviPollParams {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_events: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviTool {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub input: String,
    #[serde(default)]
    pub output: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviApprovalRequest {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub payload: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviEvent {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub resolved_id: String,
    #[serde(default)]
    pub cancelled_id: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub tools: Vec<MaviTool>,
    #[serde(default)]
    pub request: Option<MaviApprovalRequest>,
    #[serde(default)]
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviPollResult {
    #[serde(default, deserialize_with = "null_is_empty")]
    pub events: Vec<MaviEvent>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub pending: Vec<MaviApprovalRequest>,
    #[serde(default)]
    pub ended: bool,
    #[serde(default)]
    pub exit_error: String,
    #[serde(default)]
    pub next_seq: u64,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub dropped_events: i64,
    #[serde(default)]
    pub stalled: bool,
    #[serde(default)]
    pub repeated: bool,
    #[serde(default)]
    pub truncated_by_steps: bool,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub budget_exceeded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaviAnswerParams {
    pub session_id: String,
    pub request_id: String,
    pub decision: String,
}

/// What interrupts and what stops a session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaviControlParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MaviOkResult {
    #[serde(default)]
    pub ok: bool,
}
