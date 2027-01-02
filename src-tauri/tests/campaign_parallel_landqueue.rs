// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless end-to-end integration tests for parallel multi-branch Campaign DAG
//! execution, worktree-preserving crash recovery, batched LandQueue landing,
//! cross-process locking, direct CLI execution, and MCP read/draft tools.
//!
//! Run with:
//! `cargo test --manifest-path src-tauri/Cargo.toml --locked --no-default-features --test campaign_parallel_landqueue`

mod common;

use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::campaigns::commands::{create_campaign_draft, to_dag_view, CampaignNodeSpec};
use waylode_lib::campaigns::dag::{
    load_supervisor, save_supervisor, CampaignDag, CampaignNode, NodeRole, NodeStatus,
};
use waylode_lib::campaigns::lock::CampaignProcessLock;
use waylode_lib::campaigns::runner::{
    AgreedCampaign, CampaignAgentRun, CampaignConsent, CampaignNodeLaunchRequest,
    CampaignNodeLauncher, CampaignRunner, CampaignUpdate,
};
use waylode_lib::cli::campaign as cli_campaign;
use waylode_lib::mcp::{self, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;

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
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Waylode Test"]);
    git(root, &["config", "user.email", "test@waylode.dev"]);
    git(root, &["config", "core.hooksPath", ".git/hooks"]);
    fs::write(root.join("README.md"), "# test\n").unwrap();
    fs::write(
        root.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "waylode-campaign-test",
            "version": "0.1.0",
            "scripts": {
                "check": "exit 0",
                "test": "node -e \"console.log('Tests  1 passed (1)')\"",
                "build": "exit 0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    common::trust_repo(root);
    let repo_str = root.to_string_lossy().into_owned();
    (dir, repo_str, head)
}

fn wait_until_idle(runner: &CampaignRunner, repo_path: &str, campaign_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while runner.is_live(repo_path, campaign_id) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for campaign {campaign_id} to finish"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Functional mock launcher for deterministic headless campaign tests.
struct FnLauncher<F>
where
    F: Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync,
{
    f: F,
}

impl<F> FnLauncher<F>
where
    F: Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync,
{
    fn new(f: F) -> Arc<Self> {
        Arc::new(Self { f })
    }
}

impl<F> CampaignNodeLauncher for FnLauncher<F>
where
    F: Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync,
{
    fn run(
        &self,
        request: CampaignNodeLaunchRequest,
        _limit: Duration,
        _cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        (self.f)(&request)
    }
}

fn parallel_two_branch_specs() -> Vec<CampaignNodeSpec> {
    vec![
        CampaignNodeSpec {
            id: "a1".to_string(),
            title: "Author branch A".to_string(),
            task_id: None,
            depends_on: vec![],
            launcher: "claude".to_string(),
            role: "author".to_string(),
        },
        CampaignNodeSpec {
            id: "v1".to_string(),
            title: "Verify branch A".to_string(),
            task_id: None,
            depends_on: vec!["a1".to_string()],
            launcher: "claude".to_string(),
            role: "verifier".to_string(),
        },
        CampaignNodeSpec {
            id: "a2".to_string(),
            title: "Author branch B".to_string(),
            task_id: None,
            depends_on: vec![],
            launcher: "codex".to_string(),
            role: "author".to_string(),
        },
        CampaignNodeSpec {
            id: "v2".to_string(),
            title: "Verify branch B".to_string(),
            task_id: None,
            depends_on: vec!["a2".to_string()],
            launcher: "codex".to_string(),
            role: "verifier".to_string(),
        },
    ]
}

#[test]
fn parallel_dag_validation_accepts_multi_branch_and_rejects_ungated_or_diamond() {
    let (_dir, repo_path, base_oid) = init_temp_repo();

    // Valid: 2 independent Author -> Verifier branches.
    let valid_dag = CampaignDag {
        id: "camp-valid".to_string(),
        title: "Two Parallel Branches".to_string(),
        repo_path: repo_path.clone(),
        base_oid: base_oid.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Author A", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "v1",
                "Verify A",
                vec!["a1".to_string()],
                "claude",
                NodeRole::Verifier,
            ),
            CampaignNode::new("a2", "Author B", vec![], "codex", NodeRole::Author),
            CampaignNode::new(
                "v2",
                "Verify B",
                vec!["a2".to_string()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    valid_dag
        .check_runnable()
        .expect("two parallel author->verifier branches should be runnable");
    assert_eq!(valid_dag.terminal_verifiers().len(), 2);

    // Invalid: ungated author (a2 has no downstream verifier).
    let ungated = CampaignDag {
        id: "camp-ungated".to_string(),
        title: "Ungated Author".to_string(),
        repo_path: repo_path.clone(),
        base_oid: base_oid.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Author A", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "v1",
                "Verify A",
                vec!["a1".to_string()],
                "claude",
                NodeRole::Verifier,
            ),
            CampaignNode::new("a2", "Ungated B", vec![], "codex", NodeRole::Author),
        ],
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    let err = ungated.check_runnable().unwrap_err();
    assert!(
        err.to_lowercase().contains("verifier"),
        "expected ungated-author rejection, got: {err}"
    );

    // Invalid: diamond fan-in (depends_on.len() > 1).
    let diamond = CampaignDag {
        id: "camp-diamond".to_string(),
        title: "Diamond Fan-In".to_string(),
        repo_path,
        base_oid,
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Author A", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Author B", vec![], "codex", NodeRole::Author),
            CampaignNode::new(
                "v_join",
                "Diamond Verifier",
                vec!["a1".to_string(), "a2".to_string()],
                "claude",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    let err = diamond.check_runnable().unwrap_err();
    assert!(
        err.to_lowercase().contains("diamond") || err.to_lowercase().contains("one"),
        "expected diamond fan-in rejection, got: {err}"
    );
}

#[test]
fn parallel_campaign_runs_concurrently_and_lands_via_land_queue_batch() {
    let (dir, repo_path, _base_oid) = init_temp_repo();

    let sup = create_campaign_draft(
        &repo_path,
        "Parallel Feature Campaign".to_string(),
        2,
        parallel_two_branch_specs(),
    )
    .expect("create draft");
    let campaign_id = sup.dag.id.clone();
    let agreed = AgreedCampaign::of(&to_dag_view(&sup, false));
    let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("consent");

    // Timed rendezvous barrier proving a1 and a2 truly overlap in execution.
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let both_overlapped = Arc::new(Mutex::new(false));

    let gate_clone = Arc::clone(&gate);
    let overlap_clone = Arc::clone(&both_overlapped);

    let launcher = FnLauncher::new(move |req| {
        let wt = Path::new(&req.worktree_path);
        match req.node_id.as_str() {
            "a1" | "a2" => {
                // Wait up to 5s for the sibling author to enter concurrently.
                let (lock, cvar) = &*gate_clone;
                let mut arrived = lock.lock().unwrap();
                *arrived += 1;
                if *arrived >= 2 {
                    *overlap_clone.lock().unwrap() = true;
                    cvar.notify_all();
                } else {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while *arrived < 2 {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(arrived, rem).unwrap();
                        arrived = g;
                    }
                    if *arrived >= 2 {
                        *overlap_clone.lock().unwrap() = true;
                    }
                }
                drop(arrived);

                let filename = if req.node_id == "a1" {
                    "branch_a.txt"
                } else {
                    "branch_b.txt"
                };
                fs::write(wt.join(filename), format!("authored by {}\n", req.node_id)).unwrap();
                git(wt, &["add", filename]);
                git(wt, &["commit", "-q", "-m", &format!("add {filename}")]);
                CampaignAgentRun {
                    reply: Ok(format!("Committed {filename}")),
                    still_running: None,
                }
            }
            "v1" | "v2" => {
                let sha = git(wt, &["rev-parse", "HEAD"]);
                CampaignAgentRun {
                    reply: Ok(format!("VERDICT: PASS {sha}")),
                    still_running: None,
                }
            }
            other => panic!("unexpected node {other}"),
        }
    });

    let updates: Arc<Mutex<Vec<CampaignUpdate>>> = Arc::new(Mutex::new(Vec::new()));
    let updates_sink = Arc::clone(&updates);
    let runner = Arc::new(CampaignRunner::with_update_emitter(Arc::new(move |u| {
        updates_sink.lock().unwrap().push(u);
    })));

    runner
        .start_campaign_direct(&repo_path, &campaign_id, &agreed, launcher, consent)
        .expect("start parallel campaign");
    wait_until_idle(&runner, &repo_path, &campaign_id);

    assert!(
        *both_overlapped.lock().unwrap(),
        "a1 and a2 must execute concurrently under max_concurrency = 2"
    );

    let after_run = load_supervisor(&repo_path, &campaign_id)
        .expect("load")
        .expect("exists");
    assert!(
        after_run
            .dag
            .nodes
            .iter()
            .all(|n| n.status == NodeStatus::Passed),
        "all 4 nodes should pass"
    );

    let landed_sup = runner
        .land_campaign_direct(&repo_path, &campaign_id)
        .expect("land parallel campaign via LandQueue batch");
    assert_eq!(to_dag_view(&landed_sup, false).status, "landed");

    // Both branches' files must now be present on main.
    assert!(
        dir.path().join("branch_a.txt").exists(),
        "branch_a.txt should be landed on main"
    );
    assert!(
        dir.path().join("branch_b.txt").exists(),
        "branch_b.txt should be landed on main"
    );

    // Formal campaign controller must have recorded both landed commits via land_campaign_step.
    let final_sup = load_supervisor(&repo_path, &campaign_id)
        .expect("load final")
        .expect("exists");
    assert!(final_sup.landed);
    assert_eq!(
        final_sup.controller.target_history().len(),
        2,
        "both terminal branches must be recorded in CampaignController::target_history"
    );
}

#[test]
fn crash_recovery_adopts_clean_commit_and_resets_dirty_worktree() {
    // Subcase A: Interrupted Author already made a clean commit before crash -> adopt it without re-running Author.
    {
        let (dir, repo_path, base_oid) = init_temp_repo();
        let mut sup = create_campaign_draft(
            &repo_path,
            "Crash Recovery Adopt".to_string(),
            1,
            vec![
                CampaignNodeSpec {
                    id: "a1".to_string(),
                    title: "Author A".to_string(),
                    task_id: None,
                    depends_on: vec![],
                    launcher: "claude".to_string(),
                    role: "author".to_string(),
                },
                CampaignNodeSpec {
                    id: "v1".to_string(),
                    title: "Verify A".to_string(),
                    task_id: None,
                    depends_on: vec!["a1".to_string()],
                    launcher: "claude".to_string(),
                    role: "verifier".to_string(),
                },
            ],
        )
        .expect("create draft");
        let campaign_id = sup.dag.id.clone();

        // Simulate crash mid-flight: create a1's worktree, commit adopted.txt, mark a1 Running.
        let wt_dir = dir.path().join(".git/wt-adopt-a1");
        let branch = format!("campaign/{campaign_id}/a1");
        git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                wt_dir.to_str().unwrap(),
                &base_oid,
            ],
        );
        fs::write(wt_dir.join("adopted.txt"), "settled before crash\n").unwrap();
        git(&wt_dir, &["add", "adopted.txt"]);
        git(&wt_dir, &["commit", "-q", "-m", "pre-crash commit"]);

        sup.run.started_at_ms = Some(1_000);
        sup.dag.nodes[0].status = NodeStatus::Running;
        sup.dag.nodes[0].branch = Some(branch);
        sup.dag.nodes[0].worktree_path = Some(wt_dir.to_string_lossy().into_owned());
        save_supervisor(&sup).expect("save interrupted");

        let agreed = AgreedCampaign::of(&to_dag_view(&sup, false));
        let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("consent");

        let launched_nodes = Arc::new(Mutex::new(Vec::<String>::new()));
        let launched_clone = Arc::clone(&launched_nodes);
        let launcher = FnLauncher::new(move |req| {
            launched_clone.lock().unwrap().push(req.node_id.clone());
            let sha = git(Path::new(&req.worktree_path), &["rev-parse", "HEAD"]);
            CampaignAgentRun {
                reply: Ok(format!("VERDICT: PASS {sha}")),
                still_running: None,
            }
        });

        let runner = Arc::new(CampaignRunner::new());
        runner
            .start_campaign_direct(&repo_path, &campaign_id, &agreed, launcher, consent)
            .expect("resume and adopt");
        wait_until_idle(&runner, &repo_path, &campaign_id);

        // Author a1 must NOT have been re-launched; only verifier v1 ran!
        assert_eq!(
            *launched_nodes.lock().unwrap(),
            vec!["v1".to_string()],
            "clean pre-crash author commit should be adopted without re-running a1"
        );

        let landed = runner
            .land_campaign_direct(&repo_path, &campaign_id)
            .expect("land adopted");
        assert_eq!(to_dag_view(&landed, false).status, "landed");
        assert!(dir.path().join("adopted.txt").exists());
    }

    // Subcase B: Interrupted Author left dirty uncommitted files -> reset worktree to input OID and retry.
    {
        let (dir, repo_path, base_oid) = init_temp_repo();
        let mut sup = create_campaign_draft(
            &repo_path,
            "Crash Recovery Dirty Reset".to_string(),
            1,
            vec![
                CampaignNodeSpec {
                    id: "a1".to_string(),
                    title: "Author A".to_string(),
                    task_id: None,
                    depends_on: vec![],
                    launcher: "claude".to_string(),
                    role: "author".to_string(),
                },
                CampaignNodeSpec {
                    id: "v1".to_string(),
                    title: "Verify A".to_string(),
                    task_id: None,
                    depends_on: vec!["a1".to_string()],
                    launcher: "claude".to_string(),
                    role: "verifier".to_string(),
                },
            ],
        )
        .expect("create draft");
        let campaign_id = sup.dag.id.clone();

        let wt_dir = dir.path().join(".git/wt-dirty-a1");
        let branch = format!("campaign/{campaign_id}/a1");
        git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                wt_dir.to_str().unwrap(),
                &base_oid,
            ],
        );
        // Leave dirty uncommitted file + modified tracked file.
        fs::write(wt_dir.join("dirty.tmp"), "half-written garbage\n").unwrap();
        fs::write(wt_dir.join("README.md"), "corrupted\n").unwrap();

        sup.run.started_at_ms = Some(1_000);
        sup.dag.nodes[0].status = NodeStatus::Running;
        sup.dag.nodes[0].branch = Some(branch);
        sup.dag.nodes[0].worktree_path = Some(wt_dir.to_string_lossy().into_owned());
        save_supervisor(&sup).expect("save interrupted dirty");

        let agreed = AgreedCampaign::of(&to_dag_view(&sup, false));
        let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("consent");

        let launcher = FnLauncher::new(move |req| {
            let wt = Path::new(&req.worktree_path);
            if req.node_id == "a1" {
                assert!(
                    !wt.join("dirty.tmp").exists(),
                    "dirty untracked file must be cleaned before retry"
                );
                assert_eq!(
                    fs::read_to_string(wt.join("README.md")).unwrap(),
                    "# test\n",
                    "tracked file must be reset to input OID before retry"
                );
                fs::write(wt.join("clean_retry.txt"), "retried cleanly\n").unwrap();
                git(wt, &["add", "clean_retry.txt"]);
                git(wt, &["commit", "-q", "-m", "clean retry"]);
                CampaignAgentRun {
                    reply: Ok("retried cleanly".to_string()),
                    still_running: None,
                }
            } else {
                let sha = git(wt, &["rev-parse", "HEAD"]);
                CampaignAgentRun {
                    reply: Ok(format!("VERDICT: PASS {sha}")),
                    still_running: None,
                }
            }
        });

        let runner = Arc::new(CampaignRunner::new());
        runner
            .start_campaign_direct(&repo_path, &campaign_id, &agreed, launcher, consent)
            .expect("resume and reset dirty worktree");
        wait_until_idle(&runner, &repo_path, &campaign_id);

        let landed = runner
            .land_campaign_direct(&repo_path, &campaign_id)
            .expect("land retried");
        assert_eq!(to_dag_view(&landed, false).status, "landed");
        assert!(dir.path().join("clean_retry.txt").exists());
        assert!(!dir.path().join("dirty.tmp").exists());
    }
}

#[test]
fn cross_process_lock_blocks_concurrent_mutations_and_recovers_on_release() {
    let (_dir, repo_path, _base_oid) = init_temp_repo();
    let sup = create_campaign_draft(
        &repo_path,
        "Lock Contention Test".to_string(),
        2,
        parallel_two_branch_specs(),
    )
    .expect("create draft");
    let campaign_id = sup.dag.id.clone();
    let agreed = AgreedCampaign::of(&to_dag_view(&sup, false));
    let consent = CampaignConsent::from_acknowledgement(Some(true)).expect("consent");

    // Hold the cross-process flock externally (simulating another CLI or desktop process).
    let lock = CampaignProcessLock::try_acquire(&repo_path, &campaign_id)
        .expect("acquire cross-process lock");
    assert!(
        lock.path().to_string_lossy().contains("gitpulse/campaigns"),
        "lock file must live under <git-common-dir>/gitpulse/campaigns/"
    );

    let runner = Arc::new(CampaignRunner::new());
    let noop_launcher = FnLauncher::new(|_| CampaignAgentRun {
        reply: Ok("ok".to_string()),
        still_running: None,
    });

    let start_err = runner
        .start_campaign_direct(
            &repo_path,
            &campaign_id,
            &agreed,
            Arc::clone(&noop_launcher),
            consent,
        )
        .unwrap_err()
        .into_message();
    assert!(
        start_err.to_lowercase().contains("locked"),
        "start_campaign must fail closed while lock is held, got: {start_err}"
    );

    let land_err = runner
        .land_campaign_direct(&repo_path, &campaign_id)
        .unwrap_err()
        .into_message();
    assert!(
        land_err.to_lowercase().contains("locked"),
        "land_campaign must fail closed while lock is held, got: {land_err}"
    );

    let cancel_err = runner
        .cancel_node(&repo_path, &campaign_id, Some("a1"), None)
        .unwrap_err()
        .into_message();
    assert!(
        cancel_err.to_lowercase().contains("locked"),
        "cancel_node must fail closed while lock is held, got: {cancel_err}"
    );

    // Release the lock and verify acquisition succeeds again.
    drop(lock);
    let _reacquired = CampaignProcessLock::try_acquire(&repo_path, &campaign_id)
        .expect("lock must be acquirable after release");
}

#[test]
fn direct_cli_campaign_subcommands_work_without_daemon() {
    let (dir, repo_path, _base_oid) = init_temp_repo();

    let spec_path = dir.path().join("campaign-spec.json");
    fs::write(
        &spec_path,
        serde_json::to_string_pretty(&parallel_two_branch_specs()).unwrap(),
    )
    .unwrap();

    let os = |slice: &[&str]| -> Vec<OsString> { slice.iter().map(OsString::from).collect() };

    // 1. `wl campaign create`
    let create_cmd = cli_campaign::parse(&os(&[
        "create",
        "--repo",
        &repo_path,
        "--title",
        "CLI Parallel Test",
        "--max-parallel",
        "2",
        "--spec",
        spec_path.to_str().unwrap(),
    ]))
    .expect("parse create");

    let launcher = FnLauncher::new(|req| {
        let wt = Path::new(&req.worktree_path);
        match req.node_id.as_str() {
            "a1" | "a2" => {
                let file = format!("{}.txt", req.node_id);
                fs::write(wt.join(&file), "from cli\n").unwrap();
                git(wt, &["add", &file]);
                git(wt, &["commit", "-q", "-m", &format!("cli {file}")]);
                CampaignAgentRun {
                    reply: Ok(format!("committed {file}")),
                    still_running: None,
                }
            }
            _ => {
                let sha = git(wt, &["rev-parse", "HEAD"]);
                CampaignAgentRun {
                    reply: Ok(format!("VERDICT: PASS {sha}")),
                    still_running: None,
                }
            }
        }
    });

    let (created, _, _) =
        cli_campaign::execute_inner(create_cmd, Arc::clone(&launcher)).expect("execute create");
    let campaign_id = created["campaign"]["id"]
        .as_str()
        .expect("campaign id")
        .to_string();
    assert_eq!(created["campaign"]["status"], "pending");

    // 2. `wl campaign list`
    let list_cmd = cli_campaign::parse(&os(&["list", "--repo", &repo_path])).expect("parse list");
    let (listed, _, _) =
        cli_campaign::execute_inner(list_cmd, Arc::clone(&launcher)).expect("execute list");
    assert_eq!(listed["campaigns"].as_array().unwrap().len(), 1);

    // 3. `wl campaign start` WITHOUT --consent-unattended must fail closed!
    let start_no_consent = cli_campaign::parse(&os(&[
        "start",
        "--repo",
        &repo_path,
        "--campaign-id",
        &campaign_id,
    ]))
    .expect("parse start");
    let err = cli_campaign::execute_inner(start_no_consent, Arc::clone(&launcher)).unwrap_err();
    assert!(
        err.contains("--consent-unattended"),
        "expected unattended consent refusal, got: {err}"
    );

    // 4. `wl campaign start --consent-unattended` runs directly and completes.
    let start_cmd = cli_campaign::parse(&os(&[
        "start",
        "--repo",
        &repo_path,
        "--consent-unattended",
        "--campaign-id",
        &campaign_id,
    ]))
    .expect("parse start with consent");
    let (started, _, _) =
        cli_campaign::execute_inner(start_cmd, Arc::clone(&launcher)).expect("execute start");
    assert_eq!(started["campaign"]["status"], "verified");

    // 5. `wl campaign land` lands both verified branches via LandQueue.
    let land_cmd = cli_campaign::parse(&os(&[
        "land",
        "--repo",
        &repo_path,
        "--campaign-id",
        &campaign_id,
    ]))
    .expect("parse land");
    let (landed, _, _) =
        cli_campaign::execute_inner(land_cmd, Arc::clone(&launcher)).expect("execute land");
    assert_eq!(landed["campaign"]["status"], "landed");
    assert!(dir.path().join("a1.txt").exists());
    assert!(dir.path().join("a2.txt").exists());
}

#[test]
fn mcp_campaign_tools_expose_read_and_draft_while_refusing_execution() {
    let (_dir, repo_path, _base_oid) = init_temp_repo();

    // Verify catalog lists the 3 new tools and does NOT list start/resume/land.
    let tool_names: Vec<String> = mcp::tools()
        .into_iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    assert!(tool_names.contains(&"waylode_campaign_list".to_string()));
    assert!(tool_names.contains(&"waylode_campaign_status".to_string()));
    assert!(tool_names.contains(&"waylode_campaign_create".to_string()));
    assert!(!tool_names.contains(&"waylode_campaign_start".to_string()));
    assert!(!tool_names.contains(&"waylode_campaign_resume".to_string()));
    assert!(!tool_names.contains(&"waylode_campaign_land".to_string()));

    // Verify person_only_refusal rejects execution/landing tool names.
    for forbidden in [
        "waylode_campaign_start",
        "waylode_campaign_resume",
        "waylode_campaign_land",
        "waylode_campaign_run",
    ] {
        let refusal = mcp::person_only_refusal(forbidden)
            .unwrap_or_else(|| panic!("{forbidden} must be refused as person-only"));
        assert!(refusal.contains("person-only"));
    }

    let mut era = Era::Modern;
    let call_tool = |era: &mut Era, id: i64, name: &str, args: Value| -> Value {
        let req: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args
            }
        }))
        .expect("build jsonrpc request");
        let resp = mcp::process_request(req, era).expect("response");
        serde_json::to_value(resp).expect("serialize response")
    };

    let parse_payload = |resp: &Value| -> Value {
        assert_ne!(
            resp["result"]["isError"], true,
            "MCP error response: {resp}"
        );
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("missing content[0].text in response: {resp}"));
        serde_json::from_str(text).expect("parse MCP tool JSON payload")
    };

    // 1. Create a draft campaign via MCP.
    let create_resp = call_tool(
        &mut era,
        1,
        "waylode_campaign_create",
        json!({
            "repo_path": repo_path,
            "title": "MCP Draft Campaign",
            "max_parallel": 2,
            "nodes": [
                { "id": "a1", "title": "Author A", "role": "author", "launcher": "claude" },
                { "id": "v1", "title": "Verify A", "role": "verifier", "launcher": "claude", "depends_on": ["a1"] },
                { "id": "a2", "title": "Author B", "role": "author", "launcher": "codex" },
                { "id": "v2", "title": "Verify B", "role": "verifier", "launcher": "codex", "depends_on": ["a2"] }
            ]
        }),
    );
    let create_sc = parse_payload(&create_resp);
    assert_eq!(create_sc["ok"], true, "create response: {create_resp}");
    assert_eq!(create_sc["campaign"]["status"], "pending");
    let campaign_id = create_sc["campaign"]["id"]
        .as_str()
        .expect("campaign id")
        .to_string();

    // 2. List campaigns via MCP.
    let list_resp = call_tool(
        &mut era,
        2,
        "waylode_campaign_list",
        json!({ "repo_path": repo_path }),
    );
    let list_sc = parse_payload(&list_resp);
    assert_eq!(list_sc["ok"], true, "list response: {list_resp}");
    assert_eq!(list_sc["total"], 1);

    // 3. Status of the campaign via MCP.
    let status_resp = call_tool(
        &mut era,
        3,
        "waylode_campaign_status",
        json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
    );
    let status_sc = parse_payload(&status_resp);
    assert_eq!(status_sc["ok"], true, "status response: {status_resp}");
    assert_eq!(status_sc["campaign"]["id"], campaign_id);

    // 4. Attempting to call waylode_campaign_start over MCP is refused.
    let start_resp = call_tool(
        &mut era,
        4,
        "waylode_campaign_start",
        json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
    );
    assert!(
        start_resp["result"]["isError"] == true || start_resp.get("error").is_some(),
        "waylode_campaign_start must be refused over MCP, got: {start_resp}"
    );
}
