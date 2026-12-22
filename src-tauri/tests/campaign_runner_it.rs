// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for the in-process [`CampaignRunner`].
//!
//! Verifies:
//! 1. Per-campaign consent enforcement (`CampaignConsent`).
//! 2. Two-node author + verifier execution in isolated worktrees transitioning
//!    `pending -> running -> passed`.
//! 3. Verified campaign landing through `global_land_queue()`, recording real
//!    commit OIDs in `CampaignController` and removing temporary node worktrees
//!    and branches.
//! 4. Canceling a running node terminates its agent handle, releases write
//!    leases, marks downstream dependents `blocked`, and emits `campaign-updated`.
//! 5. Exporting a replay bundle diffs the selected node worktree/branch against
//!    `base_oid` and excludes unrelated edits in the main checkout.
//! 6. When compiled with `research-watchdog` and `research-task-routing`,
//!    running a campaign appends deterministic `campaign.ready_nodes` and
//!    `campaign.node_started` entries to `trials.jsonl`.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use waylode_lib::campaigns::{
    export_campaign_replay_bundle_for_node, load_supervisor, save_supervisor,
    ActiveCampaignNodeHandle, CampaignConsent, CampaignDag, CampaignDagSupervisor, CampaignLaunch,
    CampaignNode, CampaignNodeLaunchRequest, CampaignNodeLauncher, CampaignNodeRunOutcome,
    CampaignRunner, CampaignUpdatedEvent, NodeRole, NodeStatus, OnCampaignNodeComplete,
};
use waylode_lib::engine::git_cli::git_text;

fn init_trusted_repo() -> (TempDir, String, String) {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    common::run_git(&root, &["init", "-b", "main"]);
    std::fs::create_dir_all(root.join(".waylode")).expect("create .waylode");
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .expect("write ci.toml");
    std::fs::write(root.join("README.md"), "# campaign runner test\n").expect("write README");
    common::run_git(&root, &["add", "."]);
    common::run_git(&root, &["commit", "-m", "initial"]);
    let head = git_text(&root, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string();
    (dir, root.to_string_lossy().into_owned(), head)
}

fn build_two_node_campaign(
    id: &str,
    repo_path: &str,
    base_oid: &str,
    author_leases: Vec<String>,
) -> CampaignDagSupervisor {
    let mut author = CampaignNode::new(
        "author-1",
        "task-author",
        vec![],
        "claude",
        NodeRole::Author,
    );
    author.title = "Implement feature".to_string();
    author.lease_scopes = author_leases;

    let mut verifier = CampaignNode::new(
        "verify-1",
        "task-verify",
        vec!["author-1".to_string()],
        "codex",
        NodeRole::Verifier,
    );
    verifier.title = "Adversarial verify".to_string();

    let dag = CampaignDag {
        id: id.to_string(),
        title: "Author + Verifier Campaign".to_string(),
        repo_path: repo_path.to_string(),
        base_oid: base_oid.to_string(),
        max_concurrency: 2,
        nodes: vec![author, verifier],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    let sup = CampaignDagSupervisor::new(dag).expect("valid supervisor");
    save_supervisor(&sup).expect("save supervisor");
    sup
}

struct CommitStubLauncher {
    launched: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl CampaignNodeLauncher for CommitStubLauncher {
    fn launch(
        &self,
        req: CampaignNodeLaunchRequest,
        on_complete: OnCampaignNodeComplete,
    ) -> Result<ActiveCampaignNodeHandle, waylode_lib::ipc_error::CommandError> {
        self.launched.lock().unwrap().push((
            req.node_id.clone(),
            req.worktree_path.clone(),
            req.branch.clone(),
        ));
        let wt = Path::new(&req.worktree_path).to_path_buf();
        let role = req.role;
        let node_id = req.node_id.clone();

        std::thread::spawn(move || {
            if role == NodeRole::Author {
                let target = wt.join("feature.txt");
                std::fs::write(&target, "implemented by author-1\n").expect("write feature.txt");
                common::run_git(&wt, &["add", "feature.txt"]);
                common::run_git(&wt, &["commit", "-m", "author-1 feature"]);
            } else {
                // Verifier checks that the author's file is visible in its worktree.
                assert!(
                    wt.join("feature.txt").exists(),
                    "verifier {node_id} should inspect author changes in its worktree"
                );
            }
            on_complete(CampaignNodeRunOutcome {
                passed: true,
                error: None,
            });
        });

        Ok(ActiveCampaignNodeHandle::new(
            Some(format!("stub-{}", req.node_id)),
            || {},
        ))
    }
}

struct BlockingStubLauncher {
    terminated: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
}

impl CampaignNodeLauncher for BlockingStubLauncher {
    fn launch(
        &self,
        req: CampaignNodeLaunchRequest,
        _on_complete: OnCampaignNodeComplete,
    ) -> Result<ActiveCampaignNodeHandle, waylode_lib::ipc_error::CommandError> {
        self.started.store(true, Ordering::Release);
        let term = Arc::clone(&self.terminated);
        Ok(ActiveCampaignNodeHandle::new(
            Some(format!("blocking-{}", req.node_id)),
            move || {
                term.store(true, Ordering::Release);
            },
        ))
    }
}

#[test]
fn campaign_runner_executes_two_node_dag_and_lands_via_land_queue() {
    let (_dir, repo_path, base_oid) = init_trusted_repo();
    let campaign_id = "camp-exec-land";
    build_two_node_campaign(
        campaign_id,
        &repo_path,
        &base_oid,
        vec!["feature.txt".to_string()],
    );

    // Explicit per-campaign consent is required.
    assert!(CampaignConsent::from_acknowledgement(None).is_err());
    assert!(CampaignConsent::from_acknowledgement(Some(false)).is_err());

    let events: Arc<Mutex<Vec<CampaignUpdatedEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let runner = Arc::new(CampaignRunner::with_update_emitter(Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev);
    })));

    let launched = Arc::new(Mutex::new(Vec::new()));
    let launcher = Arc::new(CommitStubLauncher {
        launched: Arc::clone(&launched),
    });

    let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("explicit consent");
    runner
        .start_campaign(
            &repo_path,
            campaign_id,
            None,
            CampaignLaunch { launcher, consent },
        )
        .expect("start campaign");

    // Wait for both nodes to reach Passed.
    assert!(
        common::env::wait_until(Duration::from_secs(15), || {
            load_supervisor(&repo_path, campaign_id)
                .ok()
                .flatten()
                .map(|sup| sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed))
                .unwrap_or(false)
        }),
        "both campaign nodes should transition to passed"
    );
    let loaded = load_supervisor(&repo_path, campaign_id)
        .expect("load supervisor")
        .expect("supervisor present");

    // Verify separate isolated worktrees and branches were provisioned.
    let author = loaded
        .dag
        .nodes
        .iter()
        .find(|n| n.id == "author-1")
        .unwrap();
    let verifier = loaded
        .dag
        .nodes
        .iter()
        .find(|n| n.id == "verify-1")
        .unwrap();
    let author_wt = author.worktree_path.as_deref().expect("author worktree");
    let verifier_wt = verifier
        .worktree_path
        .as_deref()
        .expect("verifier worktree");
    assert_ne!(author_wt, verifier_wt);
    assert!(Path::new(author_wt).is_dir());
    assert!(Path::new(verifier_wt).is_dir());
    assert_eq!(
        author.branch.as_deref(),
        Some("campaign/camp-exec-land/author-1")
    );
    assert_eq!(
        verifier.branch.as_deref(),
        Some("campaign/camp-exec-land/verify-1")
    );

    // Verify transitions included running -> passed via emitted events.
    {
        let evs = events.lock().unwrap();
        assert!(evs.iter().any(|e| {
            e.campaign
                .nodes
                .iter()
                .any(|n| n.id == "author-1" && n.status == "running")
        }));
        assert!(evs.iter().any(|e| {
            e.campaign
                .nodes
                .iter()
                .any(|n| n.id == "verify-1" && n.status == "passed")
        }));
    }

    // Export replay bundle for author-1 while main checkout has an unrelated dirty edit.
    std::fs::write(Path::new(&repo_path).join("UNRELATED.txt"), "main dirty\n")
        .expect("write unrelated");
    let replay = export_campaign_replay_bundle_for_node(&repo_path, campaign_id, "author-1")
        .expect("export replay");
    assert!(
        replay.bundle_json.contains("implemented by author-1"),
        "replay diff must contain node worktree changes"
    );
    assert!(
        !replay.bundle_json.contains("main dirty"),
        "replay diff must exclude unrelated edits in main checkout"
    );
    std::fs::remove_file(Path::new(&repo_path).join("UNRELATED.txt")).expect("clean unrelated");

    // Land verified campaign through global_land_queue().
    let landed = runner
        .land_campaign(&repo_path, campaign_id, Some("main"))
        .expect("land verified campaign");
    assert!(landed.landed);

    let main_oid = git_text(Path::new(&repo_path), &["rev-parse", "refs/heads/main"])
        .expect("rev-parse main")
        .trim()
        .to_string();
    assert_ne!(main_oid, base_oid, "target branch main must advance");
    assert_eq!(
        landed.controller.target_oid(),
        main_oid,
        "CampaignController must record the real landed commit OID"
    );
    assert!(
        !landed.controller.target_oid().contains("-step-"),
        "target_oid must never be synthetic"
    );

    // Temporary node worktrees and branches must be removed.
    assert!(
        !Path::new(author_wt).exists(),
        "author worktree should be removed after landing"
    );
    assert!(
        !Path::new(verifier_wt).exists(),
        "verifier worktree should be removed after landing"
    );
    assert!(
        git_text(
            Path::new(&repo_path),
            &[
                "rev-parse",
                "--verify",
                "refs/heads/campaign/camp-exec-land/author-1"
            ]
        )
        .is_err(),
        "author branch should be deleted after landing"
    );
    assert!(
        git_text(
            Path::new(&repo_path),
            &[
                "rev-parse",
                "--verify",
                "refs/heads/campaign/camp-exec-land/verify-1"
            ]
        )
        .is_err(),
        "verifier branch should be deleted after landing"
    );
}

#[test]
fn campaign_runner_cancel_terminates_handle_releases_leases_blocks_dependents_and_emits() {
    let (_dir, repo_path, base_oid) = init_trusted_repo();
    let campaign_id = "camp-cancel-test";
    build_two_node_campaign(
        campaign_id,
        &repo_path,
        &base_oid,
        vec!["src/auth.rs".to_string()],
    );

    let events: Arc<Mutex<Vec<CampaignUpdatedEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let runner = Arc::new(CampaignRunner::with_update_emitter(Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev);
    })));

    let terminated = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let launcher = Arc::new(BlockingStubLauncher {
        terminated: Arc::clone(&terminated),
        started: Arc::clone(&started),
    });

    let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("explicit consent");
    runner
        .start_campaign(
            &repo_path,
            campaign_id,
            None,
            CampaignLaunch { launcher, consent },
        )
        .expect("start campaign");

    assert!(started.load(Ordering::Acquire));

    let mut cancelled = runner
        .cancel_node(
            &repo_path,
            campaign_id,
            Some("author-1"),
            Some("user cancelled".to_string()),
        )
        .expect("cancel running node");

    assert!(
        terminated.load(Ordering::Acquire),
        "canceling a running node must terminate its active agent handle"
    );
    assert!(
        cancelled
            .controller
            .acquire_leases(
                "verify-1",
                waylode_lib::engine::campaign_formal::LeaseMode::Write,
                vec![
                    waylode_lib::engine::campaign_formal::LeaseScope::file("src/auth.rs").unwrap()
                ],
            )
            .is_ok(),
        "canceling a running node must release its write leases"
    );
    let author = cancelled
        .dag
        .nodes
        .iter()
        .find(|n| n.id == "author-1")
        .unwrap();
    let verifier = cancelled
        .dag
        .nodes
        .iter()
        .find(|n| n.id == "verify-1")
        .unwrap();
    assert_eq!(author.status, NodeStatus::Cancelled);
    assert_eq!(verifier.status, NodeStatus::Blocked);

    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| {
        e.campaign
            .nodes
            .iter()
            .any(|n| n.id == "author-1" && n.status == "cancelled")
            && e.campaign
                .nodes
                .iter()
                .any(|n| n.id == "verify-1" && n.status == "blocked")
    }));
}

#[cfg(all(feature = "research-watchdog", feature = "research-task-routing"))]
#[test]
fn campaign_runner_records_study_008_and_010_soak_trials() {
    use waylode_lib::engine::research_runtime::{
        read_soak_records, TASK_ROUTING_ENV_FLAG, WATCHDOG_ENV_FLAG,
    };

    let _serial = common::env::env_serial();
    let _env = common::env::bind_env(&_serial)
        .set(WATCHDOG_ENV_FLAG, "1")
        .set(TASK_ROUTING_ENV_FLAG, "1");

    let (_dir, repo_path, base_oid) = init_trusted_repo();
    let campaign_id = "camp-research-hooks";
    build_two_node_campaign(
        campaign_id,
        &repo_path,
        &base_oid,
        vec!["feature.txt".to_string()],
    );

    let runner = Arc::new(CampaignRunner::new());
    let launched = Arc::new(Mutex::new(Vec::new()));
    let launcher = Arc::new(CommitStubLauncher { launched });
    let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("explicit consent");

    runner
        .start_campaign(
            &repo_path,
            campaign_id,
            None,
            CampaignLaunch { launcher, consent },
        )
        .expect("start campaign with research flags");

    assert!(
        common::env::wait_until(Duration::from_secs(15), || {
            load_supervisor(&repo_path, campaign_id)
                .ok()
                .flatten()
                .map(|sup| sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed))
                .unwrap_or(false)
        }),
        "campaign nodes should complete under research flags"
    );

    let records = read_soak_records(Path::new(&repo_path));
    assert!(
        records.iter().any(|r| r.hook == "campaign.ready_nodes"),
        "expected campaign.ready_nodes soak trial in trials.jsonl, got: {records:?}"
    );
    assert!(
        records.iter().any(|r| r.hook == "campaign.node_started"),
        "expected campaign.node_started soak trial in trials.jsonl, got: {records:?}"
    );
}
