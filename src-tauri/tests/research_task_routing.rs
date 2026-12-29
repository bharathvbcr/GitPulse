// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration tests for Study 010 (`research-task-routing`).
//!
//! Runs with:
//! `cargo test --no-default-features --features research-task-routing --test research_task_routing`

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use waylode_lib::campaigns::dag::{CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole};
use waylode_lib::engine::agent_bus::{resolve_provider_class_adaptive, PeerRecord, ReconciledPeer};
use waylode_lib::engine::research_task_routing::{
    recommend_agent_bus_fanout, recommend_best_of_n_fanout, require_runtime_flag_value,
    BlastRadiusRoutingConfig, ComplexityTier, RepoComplexityMetrics, TaskRoutingError, ENV_FLAG,
};
use waylode_lib::procguard::LockedSpawn;

fn with_env_enabled<F: FnOnce()>(f: F) {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _flag = common::env::bind_env(&serial).set(ENV_FLAG, "1");
    f();
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_temp_repo() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Waylode Test"]);
    git(root, &["config", "user.email", "test@waylode.dev"]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/auth.rs"), "pub fn auth() {}\n").unwrap();
    fs::write(root.join("src/ui.rs"), "pub fn ui() {}\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    common::trust_repo(root);
    let repo_str = root.to_string_lossy().into_owned();
    (dir, repo_str, head)
}

#[test]
fn runtime_env_guard_fails_closed_when_unset() {
    assert_eq!(
        require_runtime_flag_value(None),
        Err(TaskRoutingError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(
        require_runtime_flag_value(Some("0")),
        Err(TaskRoutingError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(require_runtime_flag_value(Some("1")), Ok(()));

    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _unset = common::env::bind_env(&serial).remove(ENV_FLAG);
    let res = recommend_best_of_n_fanout(
        &RepoComplexityMetrics::default(),
        &["a".to_string(), "b".to_string()],
    );
    assert!(matches!(
        res,
        Err(TaskRoutingError::RuntimeFlagDisabled { .. })
    ));
}

#[test]
fn blast_radius_partitioning_launches_disjoint_cohort_and_serializes_conflicting_authors() {
    with_env_enabled(|| {
        let (_dir, repo_path, base_oid) = init_temp_repo();

        // Static FIFO order: n1 (src/auth.rs), n2 (src/auth.rs - conflicts with n1!), n3 (src/ui.rs - disjoint!).
        let mut n1 = CampaignNode::new("n1", "auth-refactor-a", vec![], "claude", NodeRole::Author);
        n1.lease_scopes = vec!["src/auth.rs".to_string()];

        let mut n2 = CampaignNode::new("n2", "auth-refactor-b", vec![], "codex", NodeRole::Author);
        n2.lease_scopes = vec!["src/auth.rs".to_string()];

        let mut n3 = CampaignNode::new("n3", "ui-polish", vec![], "claude", NodeRole::Author);
        n3.lease_scopes = vec!["src/ui.rs".to_string()];

        let dag = CampaignDag {
            id: "camp-study-010".to_string(),
            title: "Study 010 Blast-Radius Partitioning".to_string(),
            repo_path: repo_path.clone(),
            base_oid,
            max_concurrency: 2,
            nodes: vec![n1, n2, n3],
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };

        let sup = CampaignDagSupervisor::new(dag).expect("supervisor");

        // Static FIFO picks ["n1", "n2"] — launching two conflicting authors together!
        let fifo = sup.ready_nodes();
        assert_eq!(fifo, vec!["n1".to_string(), "n2".to_string()]);

        // Blast-radius-aware routing picks ["n1", "n3"] (disjoint cohort) and defers "n2"!
        let plan = sup
            .ready_nodes_blast_radius_aware(None, None, &BlastRadiusRoutingConfig::default())
            .expect("blast-radius schedule");
        assert_eq!(
            plan.selected_cohort,
            vec!["n1".to_string(), "n3".to_string()]
        );
        assert_eq!(plan.deferred_conflicts.len(), 1);
        assert_eq!(plan.deferred_conflicts[0].node_id, "n2");
        assert_eq!(plan.deferred_conflicts[0].conflicts_with, vec!["n1"]);
        assert_eq!(plan.serialized_cohorts.len(), 2);
        assert_eq!(plan.serialized_cohorts[0], vec!["n1", "n3"]);
        assert_eq!(plan.serialized_cohorts[1], vec!["n2"]);
    });
}

#[test]
fn adaptive_fanout_recommendations_are_deterministic_and_bounded() {
    with_env_enabled(|| {
        let labels: Vec<String> = (1..=8).map(|i| format!("cand-{i}")).collect();

        let low = RepoComplexityMetrics {
            touched_files_count: 1,
            predicted_blast_nodes: 2,
            cross_module_count: 1,
            recent_churn_commits: 1,
            prompt_chars: 120,
        };
        let high = RepoComplexityMetrics {
            touched_files_count: 10,
            predicted_blast_nodes: 25,
            cross_module_count: 5,
            recent_churn_commits: 8,
            prompt_chars: 2500,
        };

        let r_low = recommend_best_of_n_fanout(&low, &labels).expect("low race");
        let r_high = recommend_best_of_n_fanout(&high, &labels).expect("high race");
        assert_eq!(r_low.tier, ComplexityTier::Low);
        assert_eq!(r_low.recommended_n, 2);
        assert_eq!(r_high.tier, ComplexityTier::Critical);
        assert_eq!(r_high.recommended_n, 8);
        // Repeatability check.
        assert_eq!(
            r_low,
            recommend_best_of_n_fanout(&low, &labels).expect("deterministic repeat")
        );

        let b_low = recommend_agent_bus_fanout(&low, 12).expect("low bus");
        let b_high = recommend_agent_bus_fanout(&high, 12).expect("high bus");
        assert_eq!(b_low.max_targets, 1);
        assert_eq!(b_low.routing_strategy, "single_specialist");
        assert_eq!(b_high.max_targets, 8);
        assert_eq!(b_high.routing_strategy, "cohort_broadcast");

        // Verify resolve_provider_class_adaptive caps live peers deterministically.
        let peers: Vec<ReconciledPeer> = (0..6)
            .map(|i| {
                let record: PeerRecord = serde_json::from_value(serde_json::json!({
                    "peer_id": format!("peer-{i:02}"),
                    "provider": "claude",
                    "surface": "cli",
                    "worktree_path": "/tmp/wt",
                    "branch": format!("agent/b-{i}"),
                    "turn_state": "idle",
                    "pid": 1000 + i as u32,
                    "updated_at_ms": 1000
                }))
                .expect("peer record");
                ReconciledPeer {
                    record,
                    liveness: "live".to_string(),
                    liveness_reason: None,
                    session_process: None,
                }
            })
            .collect();
        let (routed, rec) =
            resolve_provider_class_adaptive(&peers, "provider:claude", "sender", &low)
                .expect("adaptive resolve");
        assert_eq!(rec.max_targets, 1);
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].record.peer_id, "peer-00");
    });
}
