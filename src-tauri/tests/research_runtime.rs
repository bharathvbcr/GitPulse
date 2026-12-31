// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified integration test suite for `engine::research_runtime` and the
//! `research-speculative-train` Cargo feature gate.
//!
//! Runs in both default builds (`--no-default-features` / `gui`, verifying
//! zero-cost no-op stubs and fail-closed `tools.json` + `.waylode/ci.toml`
//! compatibility) and `--features research-all` builds (verifying all five
//! studies 007, 008, 009a, 009b, and 010 execute through production callers
//! and emit valid JSONL soak records).
//!
//! Those are its only two configurations. A partial set (one study's feature
//! alone, such as `--features research-speculative-train`) has no case here,
//! so the target compiles empty instead of carrying unused helpers.
#![cfg(any(
    not(any(
        feature = "research-patch-fusion",
        feature = "research-watchdog",
        feature = "research-semantic-collision",
        feature = "research-speculative-train",
        feature = "research-task-routing"
    )),
    all(
        feature = "research-patch-fusion",
        feature = "research-watchdog",
        feature = "research-semantic-collision",
        feature = "research-speculative-train",
        feature = "research-task-routing"
    )
))]

mod common;

use std::path::Path;
use tempfile::TempDir;
use waylode_lib::campaigns::dag::{
    CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
};
use waylode_lib::engine::agent_bus::{self, PeerRecord, ReconciledPeer};
#[cfg(all(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
))]
use waylode_lib::engine::best_of_n::{BestOfNCandidateSpec, BestOfNCoordinator};
use waylode_lib::engine::land_queue::{LandQueueConfig, LandQueueRegistry};
use waylode_lib::engine::research_runtime::{
    self, read_soak_records, runtime_status, soak_ledger_path, PATCH_FUSION_ENV_FLAG,
    SEMANTIC_COLLISION_ENV_FLAG, SPECULATIVE_TRAIN_ENV_FLAG, TASK_ROUTING_ENV_FLAG,
    WATCHDOG_ENV_FLAG,
};
#[cfg(all(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
))]
use waylode_lib::harness::GateArgv;
use waylode_lib::procguard::LockedSpawn;

fn init_trusted_repo() -> TempDir {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("create tempdir");
    let repo = dir.path();
    common::run_git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# test\n").expect("write README");
    common::run_git(repo, &["add", "README.md"]);
    common::run_git(repo, &["commit", "-m", "initial"]);
    dir
}

fn git_head_oid(repo: &Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output_locked()
        .expect("git rev-parse HEAD");
    assert!(out.status.success(), "git rev-parse HEAD failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn sample_campaign(repo: &Path) -> CampaignDag {
    let base_oid = git_head_oid(repo);
    CampaignDag {
        id: "camp-research-runtime".to_string(),
        title: "Research Runtime Soak".to_string(),
        repo_path: repo.to_string_lossy().into_owned(),
        base_oid,
        max_concurrency: 2,
        nodes: vec![
            CampaignNode {
                id: "node-a".to_string(),
                title: "Implement A".to_string(),
                task_id: "task-a".to_string(),
                depends_on: Vec::new(),
                launcher: "claude".to_string(),
                role: NodeRole::Author,
                status: NodeStatus::Pending,
                proposal_id: None,
                lease_scopes: vec!["src/a.rs".to_string()],
                error: None,
                started_at_ms: None,
                finished_at_ms: None,
                branch: None,
                worktree_path: None,
            },
            CampaignNode {
                id: "node-b".to_string(),
                title: "Implement B".to_string(),
                task_id: "task-b".to_string(),
                depends_on: Vec::new(),
                launcher: "codex".to_string(),
                role: NodeRole::Author,
                status: NodeStatus::Pending,
                proposal_id: None,
                lease_scopes: vec!["src/b.rs".to_string()],
                error: None,
                started_at_ms: None,
                finished_at_ms: None,
                branch: None,
                worktree_path: None,
            },
        ],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn sample_peers() -> Vec<ReconciledPeer> {
    ["claude-1", "claude-2", "claude-3"]
        .into_iter()
        .map(|id| ReconciledPeer {
            record: PeerRecord {
                peer_id: id.to_string(),
                provider: "claude".to_string(),
                surface: "mcp".to_string(),
                provider_session_id: None,
                terminal_session_id: None,
                run_id: None,
                worktree_path: String::new(),
                branch: Some(format!("feat/{id}")),
                role: Some("worker".to_string()),
                turn_state: "idle".to_string(),
                end_reason: None,
                auto_wake: false,
                pid: None,
                proc_start_ns: None,
                proc_identity: None,
                transcript_path: None,
                skills: Vec::new(),
                status_note: None,
                updated_at_ms: 1_700_000_000_000,
                capabilities: None,
                model: None,
                availability: None,
                current_task_id: None,
                current_task_summary: None,
                workspace_paths: Vec::new(),
                artifact_dir: None,
                callsign: None,
                job_id: None,
                former_ids: Vec::new(),
            },
            liveness: "live".to_string(),
            liveness_reason: None,
            seen: None,
        })
        .collect()
}

#[cfg(not(any(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
)))]
#[test]
fn default_build_compiles_research_hooks_to_noops_and_fails_closed_speculative_config() {
    let serial = common::env::env_serial();
    let cfg_dir = TempDir::new().expect("cfg tempdir");
    let cfg_path = cfg_dir.path().join("tools.json");
    let _env = common::env::bind_env(&serial)
        .set(waylode_lib::tool_config::TOOL_CONFIG_ENV, &cfg_path)
        .set(PATCH_FUSION_ENV_FLAG, "1")
        .set(WATCHDOG_ENV_FLAG, "1")
        .set(SEMANTIC_COLLISION_ENV_FLAG, "1")
        .set(SPECULATIVE_TRAIN_ENV_FLAG, "1")
        .set(TASK_ROUTING_ENV_FLAG, "1")
        .invalidating(waylode_lib::tool_config::invalidate_cache);

    let dir = init_trusted_repo();
    let repo = dir.path();

    // Even when every WAYLODE_RESEARCH_*=1 env var is set, default builds report
    // compiled=false and active=false for all 5 studies.
    let status = runtime_status(Some(repo));
    assert_eq!(status.studies.len(), 5);
    for study in &status.studies {
        assert!(
            !study.compiled,
            "study {} must not be compiled in default build",
            study.study_id
        );
        assert!(
            !study.active,
            "study {} must not be active in default build",
            study.study_id
        );
        assert_eq!(study.soak_records, 0);
    }

    // Speculative settings in tools.json and .waylode/ci.toml parse cleanly yet fail closed.
    std::fs::write(
        &cfg_path,
        r#"{
            "version": 1,
            "devmap": { "binary": "/usr/local/bin/devmap" },
            "land_queue": {
                "speculative_train_enabled": true,
                "speculative_train_depth": 4,
                "speculative_lookahead": true,
                "future_extra_key": "preserved"
            }
        }"#,
    )
    .expect("write tools.json");
    let parsed_cfg = waylode_lib::tool_config::load_or_default();
    assert_eq!(
        parsed_cfg.devmap.binary.as_deref(),
        Some("/usr/local/bin/devmap")
    );
    assert_eq!(
        parsed_cfg.land_queue.extra.get("future_extra_key"),
        Some(&serde_json::json!("preserved"))
    );

    std::fs::create_dir_all(repo.join(".waylode")).expect("create .waylode");
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 4\nspeculative_lookahead = true\n",
    )
    .expect("write ci.toml");

    let lq_default = LandQueueConfig::default();
    assert!(!lq_default.speculative_train_enabled);
    assert!(!lq_default.speculative_lookahead);

    let reg = LandQueueRegistry::new(LandQueueConfig {
        speculative_train_enabled: true,
        speculative_train_depth: 4,
        speculative_lookahead: true,
        ..LandQueueConfig::default()
    });
    let resolved = reg.resolve_speculative_settings(repo, "main");
    assert!(!resolved.speculative_train_enabled);
    assert_eq!(resolved.speculative_train_depth, 1);
    assert!(!resolved.speculative_lookahead);
    assert_eq!(reg.effective_speculative_depth(repo, "main"), 1);

    // Exercising production callers in default build writes zero soak records.
    let mut sup = CampaignDagSupervisor::new(sample_campaign(repo)).expect("create supervisor");
    let ready = sup.ready_nodes();
    assert_eq!(ready.len(), 2);
    sup.start_node("node-a", 1_700_000_001_000)
        .expect("start_node");

    let _ = agent_bus::scan_parallel_agent_radar(repo.to_str().unwrap())
        .expect("scan_parallel_agent_radar");

    let peers = sample_peers();
    let chosen = research_runtime::resolve_a2a_provider_class(
        repo.to_str().unwrap(),
        &peers,
        "provider:claude",
        "coordinator",
        "simple fix",
    )
    .expect("resolve_a2a_provider_class");
    assert_eq!(chosen.len(), 3);

    let ledger_path = soak_ledger_path(repo).expect("soak_ledger_path");
    assert!(
        !ledger_path.exists(),
        "default build must never create soak ledger {}",
        ledger_path.display()
    );
    assert!(read_soak_records(repo).is_empty());
}

#[cfg(all(
    feature = "research-patch-fusion",
    feature = "research-watchdog",
    feature = "research-semantic-collision",
    feature = "research-speculative-train",
    feature = "research-task-routing"
))]
#[test]
fn research_all_executes_all_five_studies_through_production_callers_and_writes_jsonl_soak() {
    let serial = common::env::env_serial();
    let dir = init_trusted_repo();
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap();

    // 1. With all WAYLODE_RESEARCH_* env vars unset: compiled=true, active=false, zero soak records.
    {
        let _off = common::env::bind_env(&serial)
            .remove(PATCH_FUSION_ENV_FLAG)
            .remove(WATCHDOG_ENV_FLAG)
            .remove(SEMANTIC_COLLISION_ENV_FLAG)
            .remove(SPECULATIVE_TRAIN_ENV_FLAG)
            .remove(TASK_ROUTING_ENV_FLAG);

        let st = runtime_status(Some(repo));
        assert_eq!(st.studies.len(), 5);
        for s in &st.studies {
            assert!(
                s.compiled,
                "study {} must be compiled under research-all",
                s.study_id
            );
            assert!(
                !s.active,
                "study {} must be inactive without env flag",
                s.study_id
            );
        }

        let reg = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            speculative_lookahead: true,
            ..LandQueueConfig::default()
        });
        assert_eq!(reg.effective_speculative_depth(repo, "main"), 1);
        assert!(read_soak_records(repo).is_empty());
    }

    // 2. With all five WAYLODE_RESEARCH_*=1 env vars set: every production hook fires and logs JSONL.
    {
        let _on = common::env::bind_env(&serial)
            .set(PATCH_FUSION_ENV_FLAG, "1")
            .set(WATCHDOG_ENV_FLAG, "1")
            .set(SEMANTIC_COLLISION_ENV_FLAG, "1")
            .set(SPECULATIVE_TRAIN_ENV_FLAG, "1")
            .set(TASK_ROUTING_ENV_FLAG, "1");

        let st_on = runtime_status(Some(repo));
        for s in &st_on.studies {
            assert!(s.active, "study {} must be active when env=1", s.study_id);
        }

        // Hook 1: Best-of-N create_race (Study 010) + comparison_matrix (Study 007)
        let wt_parent = TempDir::new().expect("wt parent");
        let coord = BestOfNCoordinator::new();
        let specs = vec![
            BestOfNCandidateSpec {
                label: "alpha".to_string(),
                provider: "claude".to_string(),
                model: None,
            },
            BestOfNCandidateSpec {
                label: "beta".to_string(),
                provider: "codex".to_string(),
                model: None,
            },
            BestOfNCandidateSpec {
                label: "gamma".to_string(),
                provider: "gemini".to_string(),
                model: None,
            },
        ];
        let race = coord
            .create_race(
                repo_str,
                "Soak Race",
                "Fix deterministic parser edge case",
                &specs,
                Some(wt_parent.path()),
            )
            .expect("create_race");
        let _matrix = coord
            .comparison_matrix(&race.id)
            .expect("comparison_matrix");

        // Hook 2: CampaignDagSupervisor ready_nodes (Study 010) + start_node (Study 008)
        let mut sup = CampaignDagSupervisor::new(sample_campaign(repo)).expect("create supervisor");
        let ready = sup.ready_nodes();
        assert!(!ready.is_empty());
        sup.start_node(&ready[0], 1_700_000_002_000)
            .expect("start_node");

        // Hook 3: Worktree radar (Study 009a)
        let _radar = agent_bus::scan_parallel_agent_radar(repo_str).expect("radar scan");

        // Hook 4: A2A provider-class resolution (Study 010)
        let peers = sample_peers();
        let chosen = research_runtime::resolve_a2a_provider_class(
            repo_str,
            &peers,
            "provider:claude",
            "coordinator",
            "small typo fix",
        )
        .expect("resolve_a2a_provider_class");
        assert!(!chosen.is_empty());

        // Hook 5: LandQueue speculative train resolution & soak telemetry (Study 009b)
        let reg = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            speculative_lookahead: true,
            ..LandQueueConfig::default()
        });
        let resolved = reg.resolve_speculative_settings(repo, "main");
        assert!(resolved.speculative_train_enabled);
        assert_eq!(resolved.speculative_train_depth, 3);
        assert!(resolved.speculative_lookahead);
        research_runtime::on_land_queue_speculative_event(
            repo,
            "land_queue.speculative_train",
            "applied",
            1,
            0,
            std::collections::BTreeMap::new(),
        );

        // Verify JSONL soak ledger under <git-common-dir>/gitpulse/research-soak/trials.jsonl
        let ledger_path = soak_ledger_path(repo).expect("soak_ledger_path");
        assert!(
            ledger_path.exists(),
            "soak ledger must exist at {}",
            ledger_path.display()
        );
        let raw = std::fs::read_to_string(&ledger_path).expect("read trials.jsonl");
        let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            lines.len() >= 6,
            "expected at least 6 JSONL records, got {}",
            lines.len()
        );

        let records = read_soak_records(repo);
        assert_eq!(
            records.len(),
            lines.len(),
            "every JSONL line must parse cleanly"
        );

        let seen_studies: std::collections::BTreeSet<&str> =
            records.iter().map(|r| r.study_id.as_str()).collect();
        for expected in ["007", "008", "009a", "009b", "010"] {
            assert!(
                seen_studies.contains(expected),
                "missing soak record for study {expected}; seen={seen_studies:?}"
            );
        }

        let final_status = runtime_status(Some(repo));
        assert_eq!(final_status.total_soak_records, records.len() as u64);
        for study in &final_status.studies {
            assert!(
                study.soak_records >= 1,
                "status snapshot must count soak records for study {}",
                study.study_id
            );
        }

        // Clean up race worktrees
        let _ = coord.cancel_race(&race.id, &mut |_: &GateArgv<'_>| Ok(()));
    }
}
