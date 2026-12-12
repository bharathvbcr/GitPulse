//! Cross-repo pricing catalog parity and unpriced tracking integration tests (100% local/offline).
//!
//! Runs cleanly under `cargo test --no-default-features --test pricing_catalog_parity`.

mod common;

use serde::Deserialize;
use waylode_lib::insights::spend::{
    baseline_pricing_catalog, baseline_pricing_catalog_version, compute_cost_nano_usd,
    load_pricing_catalog_with_version, resolve_model_pricing, spend_summary_in_dir, TokenUsage,
    MODELS_PRICING_CACHE_FILE,
};
use waylode_lib::ledger::{append, ActorKind, Draft, Outcome};

#[derive(Debug, Deserialize)]
struct GoldenVectorUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
    #[serde(default)]
    reasoning_tokens: u64,
    #[serde(default)]
    web_search_requests: u64,
    #[serde(default)]
    input_includes_cached: bool,
}

#[derive(Debug, Deserialize)]
struct GoldenVector {
    name: String,
    model_id: String,
    usage: GoldenVectorUsage,
    expected_cost_nano_usd: Option<u64>,
    #[serde(default)]
    expect_error: bool,
}

#[derive(Debug, Deserialize)]
struct GoldenVectorSuite {
    schema_version: u32,
    catalog_version: String,
    vectors: Vec<GoldenVector>,
}

#[test]
fn embedded_catalog_matches_all_manvi_golden_vectors() {
    let raw = include_str!("../src/insights/pricing-golden-vectors.v1.json");
    let suite: GoldenVectorSuite =
        serde_json::from_str(raw).expect("parse embedded pricing-golden-vectors.v1.json");
    assert_eq!(suite.schema_version, 1);
    assert_eq!(suite.catalog_version, baseline_pricing_catalog_version());
    assert!(!suite.vectors.is_empty());

    let catalog = baseline_pricing_catalog();
    for v in &suite.vectors {
        let pricing = resolve_model_pricing(&catalog, Some(&v.model_id), "manvi")
            .unwrap_or_else(|| panic!("vector {}: model {} must resolve", v.name, v.model_id));
        let usage = TokenUsage {
            input: v.usage.input,
            output: v.usage.output,
            cache_read: v.usage.cache_read,
            cache_creation: v.usage.cache_creation,
            reasoning_tokens: v.usage.reasoning_tokens,
            web_search_requests: v.usage.web_search_requests,
            input_includes_cached: Some(v.usage.input_includes_cached),
        };
        let res = compute_cost_nano_usd(usage, pricing);
        if v.expect_error {
            assert!(
                res.is_err(),
                "vector {}: expected error for negative uncached remainder, got {:?}",
                v.name,
                res
            );
        } else {
            let got = res.unwrap_or_else(|e| panic!("vector {}: unexpected error: {}", v.name, e));
            let expected = v
                .expected_cost_nano_usd
                .unwrap_or_else(|| panic!("vector {}: missing expected_cost_nano_usd", v.name));
            assert_eq!(
                got, expected,
                "vector {}: nano-USD mismatch (got {}, expected {})",
                v.name, got, expected
            );
        }
    }
}

#[test]
fn unknown_models_are_explicitly_unpriced_and_cache_schema_is_strict() {
    let catalog = baseline_pricing_catalog();

    assert!(resolve_model_pricing(&catalog, None, "manvi").is_none());
    assert!(resolve_model_pricing(&catalog, None, "claude").is_none());
    assert!(resolve_model_pricing(&catalog, Some("claude-opus-9-9"), "manvi").is_none());
    assert!(resolve_model_pricing(&catalog, Some("unknown-future-model"), "codex").is_none());

    assert_eq!(
        resolve_model_pricing(&catalog, Some("claude-fable-5-1"), "manvi")
            .unwrap()
            .model_id,
        "claude-fable-5-1"
    );
    assert_eq!(
        resolve_model_pricing(&catalog, Some("gpt-4o-mini-2024-07-18"), "codex")
            .unwrap()
            .model_id,
        "gpt-4o-mini"
    );

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(MODELS_PRICING_CACHE_FILE),
        serde_json::json!({
            "schema_version": 99,
            "catalog_version": "bad-override",
            "models": [{
                "model_id": "claude-sonnet-4-6",
                "provider": "anthropic",
                "input": 2_000,
                "output": 10_000,
                "cache_write": 2_500,
                "cache_read": 200
            }]
        })
        .to_string(),
    )
    .unwrap();
    let (_, source, version) = load_pricing_catalog_with_version(Some(dir.path()));
    assert_eq!(source, "models.dev_baseline");
    assert_eq!(version, baseline_pricing_catalog_version());
}

#[test]
fn local_spend_summary_tracks_priced_and_unpriced_events_offline() {
    let dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap();
    assert!(status.success());
    common::trust_repo(repo.path());
    let repo_str = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();

    append(Draft {
        repo_path: repo_str.clone(),
        action: "session.usage".into(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("manvi".into()),
        session_id: Some("sess-local-1".into()),
        outcome: Some(Outcome::Ok),
        detail_json: Some(
            serde_json::json!({
                "model": "claude-haiku-5-5",
                "usage": {
                    "input": 10_000,
                    "output": 2_000,
                    "cache_read": 4_000,
                    "cache_creation": 1_000,
                    "web_search_requests": 1,
                    "input_includes_cached": true
                }
            })
            .to_string(),
        ),
        ..Default::default()
    })
    .unwrap();

    append(Draft {
        repo_path: repo_str.clone(),
        action: "session.usage".into(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("manvi".into()),
        session_id: Some("sess-local-1".into()),
        outcome: Some(Outcome::Ok),
        detail_json: Some(
            serde_json::json!({
                "model": "unreleased-model-x",
                "usage": {
                    "input": 1_000,
                    "output": 500
                }
            })
            .to_string(),
        ),
        ..Default::default()
    })
    .unwrap();

    let summary = spend_summary_in_dir(&repo_str, Some(&cfg_dir), None, None).unwrap();
    assert_eq!(
        summary.pricing_catalog_version,
        baseline_pricing_catalog_version()
    );
    assert_eq!(summary.unpriced_events, 1);
    assert_eq!(summary.sessions.len(), 1);
    assert_eq!(summary.sessions[0].cost_nano_usd, 11_665_000);
    assert_eq!(summary.sessions[0].unpriced_events, 1);
}
