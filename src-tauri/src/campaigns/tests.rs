use super::*;
use crate::engine::git_cli::git_text;

fn init_temp_git_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    let root_str = root.to_string_lossy().into_owned();
    crate::test_support::git_in(&root, &["init", "-b", "main"]);
    crate::test_support::git_in(&root, &["config", "user.name", "Test User"]);
    crate::test_support::git_in(&root, &["config", "user.email", "test@example.com"]);
    std::fs::write(root.join("README.md"), "hello\n").expect("write readme");
    crate::test_support::git_in(&root, &["add", "README.md"]);
    crate::test_support::git_in(&root, &["commit", "-m", "initial"]);
    let head = git_text(&root, &["rev-parse", "HEAD"])
        .expect("rev-parse")
        .trim()
        .to_string();
    (dir, format!("{root_str}::{head}"))
}

fn make_dag(nodes: Vec<CampaignNode>, max_concurrency: usize) -> CampaignDag {
    CampaignDag {
        id: "camp-1".to_string(),
        title: "Campaign 1".to_string(),
        repo_path: "/tmp/repo".to_string(),
        base_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
        max_concurrency,
        max_budget_usd: None,
        spent_usd: 0.0,
        node_timeout_ms: None,
        nodes,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn rejects_cycles_self_deps_and_dangling_deps() {
    // 2-node cycle
    let cyclic = make_dag(
        vec![
            CampaignNode::new("a", "t1", vec!["b".into()], "claude", NodeRole::Author),
            CampaignNode::new("b", "t2", vec!["a".into()], "codex", NodeRole::Verifier),
        ],
        2,
    );
    assert!(matches!(
        cyclic.validate(),
        Err(CampaignDagError::CycleDetected { .. })
    ));

    // Self-dependency
    let self_dep = make_dag(
        vec![CampaignNode::new(
            "a",
            "t1",
            vec!["a".into()],
            "claude",
            NodeRole::Author,
        )],
        1,
    );
    assert!(matches!(
        self_dep.validate(),
        Err(CampaignDagError::SelfDependency { .. })
    ));

    // Dangling dependency
    let dangling = make_dag(
        vec![CampaignNode::new(
            "a",
            "t1",
            vec!["ghost".into()],
            "claude",
            NodeRole::Author,
        )],
        1,
    );
    assert!(matches!(
        dangling.validate(),
        Err(CampaignDagError::MissingDependency { .. })
    ));

    // Zero concurrency
    let zero_conc = make_dag(
        vec![CampaignNode::new(
            "a",
            "t1",
            vec![],
            "claude",
            NodeRole::Author,
        )],
        0,
    );
    assert!(matches!(
        zero_conc.validate(),
        Err(CampaignDagError::InvalidConcurrency(0))
    ));
}

#[test]
fn enforces_max_concurrency_and_fail_closed_dependency_gating() {
    let dag = make_dag(
        vec![
            CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "t2", vec![], "codex", NodeRole::Author),
            CampaignNode::new("a3", "t3", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "v1",
                "t4",
                vec!["a1".into(), "a2".into()],
                "verifier",
                NodeRole::Verifier,
            ),
        ],
        2,
    );
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid supervisor");

    // Only 2 of 3 independent nodes are ready due to max_concurrency = 2.
    assert_eq!(sup.ready_nodes(), vec!["a1".to_string(), "a2".to_string()]);
    sup.start_node("a1", 10).expect("start a1");
    assert_eq!(sup.ready_nodes(), vec!["a2".to_string()]);
    sup.start_node("a2", 11).expect("start a2");

    // 2 running == max_concurrency -> ready_nodes must be empty and starting a3 fails.
    assert!(sup.ready_nodes().is_empty());
    assert!(matches!(
        sup.start_node("a3", 12),
        Err(CampaignDagError::ConcurrencyLimitReached { running: 2, max: 2 })
    ));

    // v1 cannot start while a1 is running.
    sup.complete_node("a1", false, None, Some("tests failed".into()), 20)
        .expect("complete a1 failed");

    // Failing a1 cascades Blocked to v1 (fail-closed).
    let v1 = sup.dag.nodes.iter().find(|n| n.id == "v1").unwrap();
    assert_eq!(v1.status, NodeStatus::Blocked);
    assert!(matches!(
        sup.start_node("v1", 21),
        Err(CampaignDagError::InvalidTransition {
            from: NodeStatus::Blocked,
            ..
        })
    ));
    // a3 can now run since a1 finished (running dropped to 1).
    assert_eq!(sup.ready_nodes(), vec!["a3".to_string()]);
}

#[test]
fn enforces_adversarial_verifier_gate_and_sole_committer_landing() {
    // 1) Author with no Verifier must fail landing gate.
    let mut no_verifier = CampaignDagSupervisor::new(make_dag(
        vec![CampaignNode::new(
            "a1",
            "t1",
            vec![],
            "claude",
            NodeRole::Author,
        )],
        2,
    ))
    .unwrap();
    no_verifier.start_node("a1", 1).unwrap();
    no_verifier
        .complete_node("a1", true, None, None, 2)
        .unwrap();
    assert!(matches!(
        no_verifier.land_campaign("fedcba9876543210fedcba9876543210fedcba98"),
        Err(CampaignDagError::VerifierGateNotSatisfied { .. })
    ));

    // 2) Author + independent Verifier (missing edge from author -> verifier) must fail.
    let mut unlinked = CampaignDagSupervisor::new(make_dag(
        vec![
            CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author),
            CampaignNode::new("v1", "t2", vec![], "verifier", NodeRole::Verifier),
        ],
        2,
    ))
    .unwrap();
    unlinked.start_node("a1", 1).unwrap();
    unlinked.start_node("v1", 2).unwrap();
    unlinked.complete_node("a1", true, None, None, 3).unwrap();
    unlinked.complete_node("v1", true, None, None, 4).unwrap();
    assert!(matches!(
        unlinked.land_campaign("fedcba9876543210fedcba9876543210fedcba98"),
        Err(CampaignDagError::VerifierGateNotSatisfied { .. })
    ));

    // 3) Author with lease scope -> Verifier depending on Author -> both pass -> lands!
    let mut a1 = CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author);
    a1.lease_scopes = vec!["src/auth.rs".to_string()];
    let mut a2 = CampaignNode::new("a2", "t2", vec![], "codex", NodeRole::Author);
    a2.lease_scopes = vec!["src/auth.rs".to_string()]; // overlaps with a1!
    let v1 = CampaignNode::new(
        "v1",
        "t3",
        vec!["a1".into()],
        "verifier",
        NodeRole::Verifier,
    );
    let mut sup = CampaignDagSupervisor::new(make_dag(vec![a1, v1], 2)).unwrap();
    sup.start_node("a1", 10).unwrap();
    sup.complete_node("a1", true, Some(&["src/auth.rs"]), None, 20)
        .unwrap();

    // Before verifier passes, landing is refused.
    assert!(matches!(
        sup.land_campaign("fedcba9876543210fedcba9876543210fedcba98"),
        Err(CampaignDagError::VerifierGateNotSatisfied { .. })
    ));

    sup.start_node("v1", 30).unwrap();
    sup.complete_node("v1", true, None, None, 40).unwrap();

    let records = sup
        .land_campaign("fedcba9876543210fedcba9876543210fedcba98")
        .expect("landing should succeed once verifier passed");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].committer_role,
        crate::engine::campaign_formal::LaneRole::Integrator
    );
    assert_eq!(
        sup.controller.target_oid(),
        "fedcba9876543210fedcba9876543210fedcba98"
    );
    assert!(sup.landed);
    sup.controller.bulletin().verify_integrity().unwrap();

    // Conflicting write leases between concurrent authors are rejected.
    let mut conflict_sup = CampaignDagSupervisor::new(make_dag(
        vec![
            {
                let mut n = CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author);
                n.lease_scopes = vec!["src/".to_string()];
                n
            },
            a2,
            CampaignNode::new(
                "v1",
                "t3",
                vec!["a1".into(), "a2".into()],
                "verifier",
                NodeRole::Verifier,
            ),
        ],
        2,
    ))
    .unwrap();
    conflict_sup.start_node("a1", 1).unwrap();
    assert!(matches!(
        conflict_sup.start_node("a2", 2),
        Err(CampaignDagError::FormalViolation(
            crate::engine::campaign_formal::CampaignViolation::LeaseConflict { .. }
        ))
    ));
}

#[test]
fn saves_and_loads_supervisor_in_git_common_dir() {
    let (dir, joined) = init_temp_git_repo();
    let (repo_path, head) = joined.split_once("::").unwrap();
    let dag = CampaignDag {
        id: "camp-persist".to_string(),
        title: "Persist test".to_string(),
        repo_path: repo_path.to_string(),
        base_oid: head.to_string(),
        max_concurrency: 2,
        max_budget_usd: Some(25.0),
        spent_usd: 0.0,
        node_timeout_ms: Some(60_000),
        nodes: vec![
            CampaignNode::new("a1", "task-1", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "v1",
                "task-2",
                vec!["a1".into()],
                "verifier",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 100,
        updated_at_ms: 100,
    };
    let sup = CampaignDagSupervisor::new(dag).unwrap();
    let saved_path = save_supervisor(&sup).expect("save supervisor");
    assert!(saved_path.exists());
    let loaded = load_supervisor(repo_path, "camp-persist")
        .expect("load")
        .expect("present");
    assert_eq!(loaded.summary(), sup.summary());
    let listed = list_supervisors(repo_path).expect("list");
    assert_eq!(listed.len(), 1);
    drop(dir);
}

#[test]
fn replay_bundle_is_deterministic_and_scrubs_secrets_with_dc_redact() {
    let ghp_secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
    let aws_secret = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
    let bearer_secret = "Bearer super_secret_oauth_token_99999";
    let url_secret = "https://alice:my_secret_pass_123@github.com/org/repo.git";

    let req1 = ReplayBundleRequest {
        campaign_id: "camp-42".into(),
        node_id: "author-1".into(),
        task_id: "task-99".into(),
        prompt_spec: format!("Fix auth using token {ghp_secret}"),
        base_commit_sha: "abc123def456".into(),
        diff_patch: format!("+const KEY = \"{aws_secret}\";\n+url = \"{url_secret}\""),
        verification_stdout: "running cargo test...".into(),
        verification_stderr: format!("Authorization: {bearer_secret}\nFAILED auth::test_login"),
        policy_verdicts: vec![
            PolicyVerdictEntry {
                gate: "secrets".into(),
                status: "blocked".into(),
                reason: format!("detected {ghp_secret}"),
            },
            PolicyVerdictEntry {
                gate: "compile".into(),
                status: "ok".into(),
                reason: "clean".into(),
            },
        ],
        tool_trace: vec![
            ToolTraceEntry {
                seq: 2,
                tool: "cargo_test".into(),
                args_summary: "test".into(),
                outcome: "failed".into(),
                latency_ms: 420,
            },
            ToolTraceEntry {
                seq: 1,
                tool: "read_file".into(),
                args_summary: "src/auth.rs".into(),
                outcome: "ok".into(),
                latency_ms: 5,
            },
        ],
        created_at_utc: "2026-11-28T01:00:00.000Z".into(),
    };

    // Reversed input order of verdicts & trace must produce identical bundle & digest.
    let mut req2 = req1.clone();
    req2.policy_verdicts.reverse();
    req2.tool_trace.reverse();

    let b1 = export_replay_bundle(req1);
    let b2 = export_replay_bundle(req2);

    assert_eq!(b1, b2);
    assert_eq!(b1.deterministic_digest, b2.deterministic_digest);
    assert_eq!(b1.tool_trace[0].seq, 1);
    assert_eq!(b1.policy_verdicts[0].gate, "compile");
    assert!(b1.redaction_hits >= 4);

    let serialized = serde_json::to_string(&b1).unwrap();
    assert!(!serialized.contains(&ghp_secret), "ghp token leaked!");
    assert!(!serialized.contains(&aws_secret), "AWS key leaked!");
    assert!(
        !serialized.contains("super_secret_oauth_token_99999"),
        "Bearer token leaked!"
    );
    assert!(
        !serialized.contains("my_secret_pass_123"),
        "URL password leaked!"
    );
    assert!(!dc_redact::contains_secret(&serialized));
}

#[test]
fn campaign_budget_cap_halts_new_launches_and_validates_bounds() {
    let mut bad_budget = make_dag(
        vec![CampaignNode::new(
            "a1",
            "t1",
            vec![],
            "claude",
            NodeRole::Author,
        )],
        1,
    );
    bad_budget.max_budget_usd = Some(0.0);
    assert!(matches!(
        bad_budget.validate(),
        Err(CampaignDagError::InvalidBudget(_))
    ));

    let mut bad_timeout = make_dag(
        vec![CampaignNode::new(
            "a1",
            "t1",
            vec![],
            "claude",
            NodeRole::Author,
        )],
        1,
    );
    bad_timeout.node_timeout_ms = Some(0);
    assert!(matches!(
        bad_timeout.validate(),
        Err(CampaignDagError::InvalidTimeout { node_id: None, .. })
    ));

    let mut dag = make_dag(
        vec![
            CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "t2", vec![], "claude", NodeRole::Author),
        ],
        2,
    );
    dag.max_budget_usd = Some(5.0);
    let mut sup = CampaignDagSupervisor::new(dag).unwrap();
    assert_eq!(sup.ready_nodes(), vec!["a1", "a2"]);

    sup.start_node("a1", 100).unwrap();
    assert!(!sup.record_node_cost("a1", 2.0, 200).unwrap());
    assert_eq!(sup.ready_nodes(), vec!["a2"]);

    // Tripping the budget ceiling halts ready_nodes and refuses start_node.
    assert!(sup.record_node_cost("a1", 3.5, 300).unwrap());
    assert!(sup.ready_nodes().is_empty());
    assert!(sup.summary().budget_halted);
    assert!(matches!(
        sup.start_node("a2", 400),
        Err(CampaignDagError::BudgetExceeded { .. })
    ));
}

#[test]
fn campaign_node_timeout_fails_runaway_node_and_blocks_dependents() {
    let mut a1 = CampaignNode::new("a1", "t1", vec![], "claude", NodeRole::Author);
    a1.lease_scopes = vec!["src/main.rs".into()];
    let v1 = CampaignNode::new("v1", "t2", vec!["a1".into()], "codex", NodeRole::Verifier);
    let mut dag = make_dag(vec![a1, v1], 2);
    dag.node_timeout_ms = Some(1_000);
    let mut sup = CampaignDagSupervisor::new(dag).unwrap();

    sup.start_node("a1", 10_000).unwrap();
    // Before timeout: nothing retired.
    assert!(sup.enforce_node_timeouts(10_500).unwrap().is_empty());
    assert_eq!(sup.dag.nodes[0].status, NodeStatus::Running);

    // At/after timeout: a1 fails, its lease is released, and v1 is blocked.
    let timed_out = sup.enforce_node_timeouts(11_000).unwrap();
    assert_eq!(timed_out, vec!["a1"]);
    assert_eq!(sup.dag.nodes[0].status, NodeStatus::Failed);
    assert!(sup.dag.nodes[0]
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("timed out"));
    assert_eq!(sup.dag.nodes[1].status, NodeStatus::Blocked);
}
