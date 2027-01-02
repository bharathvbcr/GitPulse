// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless end-to-end integration tests for parallel Campaign DAG waves,
//! ObjectQuarantine + git merge-tree fan-in merges, checkpoint resume,
//! Study 010 task routing, daemon RPC, CLI consent flags, and MCP tools/refusals.

mod common;

use std::ffi::OsString;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use waylode_lib::campaigns::{
    load_supervisor, save_supervisor, to_dag_view, AgreedCampaign, CampaignAgentRun, CampaignDag,
    CampaignDagSupervisor, CampaignDagView, CampaignNode, CampaignNodeLaunchRequest,
    CampaignNodeLauncher, CampaignRunner, NodeRole, NodeStatus,
};
use waylode_lib::cli::campaign::{parse as parse_campaign_cli, CampaignCommand};
use waylode_lib::daemon::{serve_streams, DaemonConfig, RpcResponse};
use waylode_lib::mcp::{person_only_refusal, process_request, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::repository_trust::{grant, inspect};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.dev")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.dev")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf, String, String) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).expect("mkdir repo");
    git(&root, &["init", "-b", "main"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join(".waylode")).expect("mkdir .waylode");
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .expect("write ci.toml");
    std::fs::write(root.join("base.txt"), "base\n").expect("write base.txt");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "initial commit"]);
    let base_oid = git(&root, &["rev-parse", "HEAD"]);
    let canon = root.canonicalize().expect("canonicalize repo");
    let raw = canon.to_string_lossy().into_owned();
    let preview = inspect(&raw).expect("inspect repo");
    grant(&raw, &preview.identity, false).expect("grant trust");
    (dir, canon, raw, base_oid)
}

fn run_rpc(cfg: &DaemonConfig, requests: &[Value]) -> Vec<RpcResponse> {
    let payload = requests
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut output = Vec::new();
    serve_streams(
        BufReader::new(Cursor::new(payload.into_bytes())),
        &mut output,
        cfg,
    )
    .expect("serve_streams");
    String::from_utf8(output)
        .expect("utf8")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse rpc response"))
        .collect()
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct FnLauncher {
    f: Box<dyn Fn(&CampaignNodeLaunchRequest, &AtomicBool) -> CampaignAgentRun + Send + Sync>,
    launched: Mutex<Vec<String>>,
}

impl FnLauncher {
    fn new(
        f: impl Fn(&CampaignNodeLaunchRequest, &AtomicBool) -> CampaignAgentRun + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            f: Box::new(f),
            launched: Mutex::new(Vec::new()),
        })
    }

    fn launched_ids(&self) -> Vec<String> {
        self.launched.lock().unwrap().clone()
    }
}

impl CampaignNodeLauncher for FnLauncher {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        _limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        self.launched.lock().unwrap().push(req.node_id.clone());
        (self.f)(&req, cancel)
    }
}

fn pass_run(req: &CampaignNodeLaunchRequest) -> CampaignAgentRun {
    let head = git(Path::new(&req.worktree_path), &["rev-parse", "HEAD"]);
    CampaignAgentRun {
        reply: Ok(format!("Verified.\nVERDICT: PASS {head}")),
        still_running: None,
    }
}

#[test]
fn ac1_check_runnable_accepts_diamond_and_rejects_invalid_dags() {
    let (_dir, _root, repo, base_oid) = init_trusted_repo();
    let make_dag = |nodes: Vec<CampaignNode>| CampaignDag {
        id: "dag-shape".to_string(),
        title: "Shape".to_string(),
        repo_path: repo.clone(),
        base_oid: base_oid.clone(),
        max_concurrency: 2,
        nodes,
        created_at_ms: 1,
        updated_at_ms: 1,
    };

    let diamond = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new("a2", "Beta", vec![], "claude", NodeRole::Author),
        CampaignNode::new(
            "verify",
            "Verify both",
            vec!["a1".into(), "a2".into()],
            "codex",
            NodeRole::Verifier,
        ),
    ]);
    assert!(diamond.check_runnable().is_ok());
    assert_eq!(
        diamond.terminal_node().map(|n| n.id.as_str()),
        Some("verify")
    );

    let ungated = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new(
            "verify",
            "Verify",
            vec!["a1".into()],
            "codex",
            NodeRole::Verifier,
        ),
        CampaignNode::new(
            "a2",
            "Ungated",
            vec!["verify".into()],
            "claude",
            NodeRole::Author,
        ),
    ]);
    assert!(ungated.check_runnable().is_err());

    let multi_term = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new("v1", "V1", vec!["a1".into()], "codex", NodeRole::Verifier),
        CampaignNode::new("v2", "V2", vec!["a1".into()], "codex", NodeRole::Verifier),
    ]);
    assert!(multi_term.check_runnable().is_err());
}

#[test]
fn ac2_diamond_dag_runs_parallel_authors_concurrently_merges_and_lands() {
    let (_dir, root, repo, _base_oid) = init_trusted_repo();
    let runner = Arc::new(CampaignRunner::new());
    let barrier = Arc::new(Barrier::new(2));
    let b = Arc::clone(&barrier);
    let launcher = FnLauncher::new(move |req, _| match req.node_id.as_str() {
        "a1" => {
            b.wait();
            std::fs::write(Path::new(&req.worktree_path).join("alpha.txt"), "alpha\n").unwrap();
            CampaignAgentRun {
                reply: Ok("Alpha done.".into()),
                still_running: None,
            }
        }
        "a2" => {
            b.wait();
            std::fs::write(Path::new(&req.worktree_path).join("beta.txt"), "beta\n").unwrap();
            CampaignAgentRun {
                reply: Ok("Beta done.".into()),
                still_running: None,
            }
        }
        "verify" => {
            let wt = Path::new(&req.worktree_path);
            assert!(
                wt.join("alpha.txt").exists(),
                "alpha.txt missing in merged verifier"
            );
            assert!(
                wt.join("beta.txt").exists(),
                "beta.txt missing in merged verifier"
            );
            pass_run(req)
        }
        other => panic!("unexpected node {other}"),
    });

    let cfg = DaemonConfig {
        default_repo: Some(root.clone()),
        campaign_runner: Some(Arc::clone(&runner)),
        campaign_launcher: Some(launcher),
        ..DaemonConfig::default()
    };

    let resps = run_rpc(
        &cfg,
        &[json!({
            "id": 1,
            "method": "campaign.create",
            "params": {
                "repo_path": repo,
                "title": "Diamond E2E",
                "max_parallel": 2,
                "nodes": [
                    { "id": "a1", "title": "Alpha", "depends_on": [], "launcher": "claude", "role": "author" },
                    { "id": "a2", "title": "Beta", "depends_on": [], "launcher": "claude", "role": "author" },
                    { "id": "verify", "title": "Verify", "depends_on": ["a1", "a2"], "launcher": "codex", "role": "verifier" }
                ]
            }
        })],
    );
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);
    let created: CampaignDagView =
        serde_json::from_value(resps[0].result.clone().unwrap()).unwrap();
    let agreed = AgreedCampaign::of(&created);

    let resps = run_rpc(
        &cfg,
        &[json!({
            "id": 2,
            "method": "campaign.start",
            "params": {
                "repo_path": repo,
                "campaign_id": created.id,
                "agreed": agreed,
                "acknowledged": true
            }
        })],
    );
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);

    wait_until(Duration::from_secs(30), || {
        !runner.is_live(&repo, &created.id)
    });

    let sup = load_supervisor(&repo, &created.id).unwrap().unwrap();
    assert_eq!(to_dag_view(&sup, false).status, "verified");
    assert!(sup.run.merged_inputs.contains_key("verify"));

    let land_resps = run_rpc(
        &cfg,
        &[json!({
            "id": 3,
            "method": "campaign.land",
            "params": { "repo_path": repo, "campaign_id": created.id, "acknowledged": true }
        })],
    );
    assert!(land_resps[0].error.is_none(), "{:?}", land_resps[0].error);
    assert_eq!(land_resps[0].result.as_ref().unwrap()["status"], "landed");
    assert_eq!(
        std::fs::read_to_string(root.join("alpha.txt")).unwrap(),
        "alpha\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("beta.txt")).unwrap(),
        "beta\n"
    );
}

#[test]
fn ac2_diamond_fan_in_conflict_fails_closed() {
    let (_dir, root, repo, base_oid) = init_trusted_repo();
    let runner = Arc::new(CampaignRunner::new());
    let launcher = FnLauncher::new(|req, _| match req.node_id.as_str() {
        "a1" => {
            std::fs::write(
                Path::new(&req.worktree_path).join("shared.txt"),
                "from a1\n",
            )
            .unwrap();
            CampaignAgentRun {
                reply: Ok("a1".into()),
                still_running: None,
            }
        }
        "a2" => {
            std::fs::write(
                Path::new(&req.worktree_path).join("shared.txt"),
                "from a2\n",
            )
            .unwrap();
            CampaignAgentRun {
                reply: Ok("a2".into()),
                still_running: None,
            }
        }
        "verify" => panic!("verifier must not run on conflicted fan-in"),
        other => panic!("unexpected {other}"),
    });
    let cfg = DaemonConfig {
        default_repo: Some(root.clone()),
        campaign_runner: Some(Arc::clone(&runner)),
        campaign_launcher: Some(launcher),
        ..DaemonConfig::default()
    };

    let created: CampaignDagView = serde_json::from_value(
        run_rpc(
            &cfg,
            &[json!({
                "id": 1,
                "method": "campaign.create",
                "params": {
                    "repo_path": repo,
                    "title": "Conflict E2E",
                    "max_parallel": 2,
                    "nodes": [
                        { "id": "a1", "title": "A1", "depends_on": [], "launcher": "claude", "role": "author" },
                        { "id": "a2", "title": "A2", "depends_on": [], "launcher": "claude", "role": "author" },
                        { "id": "verify", "title": "Verify", "depends_on": ["a1", "a2"], "launcher": "codex", "role": "verifier" }
                    ]
                }
            })],
        )[0]
            .result
            .clone()
            .unwrap(),
    )
    .unwrap();

    run_rpc(
        &cfg,
        &[json!({
            "id": 2,
            "method": "campaign.start",
            "params": {
                "repo_path": repo,
                "campaign_id": created.id,
                "agreed": AgreedCampaign::of(&created),
                "acknowledged": true
            }
        })],
    );
    wait_until(Duration::from_secs(30), || {
        !runner.is_live(&repo, &created.id)
    });

    let sup = load_supervisor(&repo, &created.id).unwrap().unwrap();
    let view = to_dag_view(&sup, false);
    assert_eq!(view.status, "failed");
    let v = view.nodes.iter().find(|n| n.id == "verify").unwrap();
    assert_eq!(v.status, "failed");
    assert!(
        v.error.as_deref().unwrap_or("").contains("conflict"),
        "{:?}",
        v.error
    );
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), base_oid);
}

#[test]
fn ac4_checkpoint_resume_skips_passed_nodes_and_completes_landing() {
    let (_dir, root, repo, base_oid) = init_trusted_repo();
    let camp_id = "resume-e2e";
    let dag = CampaignDag {
        id: camp_id.to_string(),
        title: "Resume E2E".to_string(),
        repo_path: repo.clone(),
        base_oid,
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Beta", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "verify",
                "Verify",
                vec!["a1".into(), "a2".into()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let mut sup = CampaignDagSupervisor::new(dag).unwrap();
    sup.run.target_branch = Some("main".into());

    let a1_branch = format!("campaign/{camp_id}/a1");
    let a1_wt = root.parent().unwrap().join("a1-wt");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            &a1_branch,
            a1_wt.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(a1_wt.join("alpha.txt"), "checkpointed\n").unwrap();
    git(&a1_wt, &["add", "alpha.txt"]);
    git(&a1_wt, &["commit", "-q", "-m", "a1 checkpoint"]);
    let a1_oid = git(&a1_wt, &["rev-parse", "HEAD"]);

    sup.run.started_at_ms = Some(100);
    sup.run.commits.insert("a1".into(), a1_oid);
    sup.dag.nodes[0].status = NodeStatus::Passed;
    sup.dag.nodes[0].branch = Some(a1_branch);
    sup.dag.nodes[0].worktree_path = Some(a1_wt.to_string_lossy().into_owned());
    sup.dag.nodes[0].started_at_ms = Some(100);
    sup.dag.nodes[0].finished_at_ms = Some(150);
    sup.dag.nodes[1].status = NodeStatus::Running;
    sup.dag.nodes[1].started_at_ms = Some(100);
    save_supervisor(&sup).unwrap();

    let view_before = to_dag_view(&sup, false);
    assert_eq!(view_before.status, "interrupted");

    let runner = Arc::new(CampaignRunner::new());
    let launcher = FnLauncher::new(|req, _| match req.node_id.as_str() {
        "a1" => panic!("passed node a1 must not re-run on resume"),
        "a2" => {
            std::fs::write(Path::new(&req.worktree_path).join("beta.txt"), "resumed\n").unwrap();
            CampaignAgentRun {
                reply: Ok("a2 resumed".into()),
                still_running: None,
            }
        }
        "verify" => pass_run(req),
        other => panic!("unexpected {other}"),
    });
    let launcher_ref = Arc::clone(&launcher);
    let cfg = DaemonConfig {
        default_repo: Some(root.clone()),
        campaign_runner: Some(Arc::clone(&runner)),
        campaign_launcher: Some(launcher),
        ..DaemonConfig::default()
    };

    // Fresh campaign.start still refuses interrupted campaigns.
    let start_err = run_rpc(
        &cfg,
        &[json!({
            "id": 1,
            "method": "campaign.start",
            "params": {
                "repo_path": repo,
                "campaign_id": camp_id,
                "agreed": AgreedCampaign::of(&view_before),
                "acknowledged": true
            }
        })],
    );
    assert!(start_err[0].error.is_some());

    // campaign.resume skips a1 and completes a2 -> verify.
    let resume_ok = run_rpc(
        &cfg,
        &[json!({
            "id": 2,
            "method": "campaign.resume",
            "params": {
                "repo_path": repo,
                "campaign_id": camp_id,
                "agreed": AgreedCampaign::of(&view_before),
                "acknowledged": true
            }
        })],
    );
    assert!(resume_ok[0].error.is_none(), "{:?}", resume_ok[0].error);
    wait_until(Duration::from_secs(30), || !runner.is_live(&repo, camp_id));

    let launched = launcher_ref.launched_ids();
    assert!(
        !launched.contains(&"a1".to_string()),
        "launched={launched:?}"
    );
    assert!(
        launched.contains(&"a2".to_string()),
        "launched={launched:?}"
    );
    assert!(
        launched.contains(&"verify".to_string()),
        "launched={launched:?}"
    );

    let land_ok = run_rpc(
        &cfg,
        &[json!({
            "id": 3,
            "method": "campaign.land",
            "params": { "repo_path": repo, "campaign_id": camp_id, "acknowledged": true }
        })],
    );
    assert!(land_ok[0].error.is_none(), "{:?}", land_ok[0].error);
    assert_eq!(
        std::fs::read_to_string(root.join("alpha.txt")).unwrap(),
        "checkpointed\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("beta.txt")).unwrap(),
        "resumed\n"
    );
}

#[test]
fn ac5_daemon_cli_and_mcp_consent_and_refusal_gates() {
    let (_dir, root, repo, _base_oid) = init_trusted_repo();

    // 1. CLI requires --consent-unattended for start, resume, land.
    let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(parse_campaign_cli(&os(&["start", "--campaign-id", "camp-1"])).is_err());
    assert!(parse_campaign_cli(&os(&["resume", "--campaign-id", "camp-1"])).is_err());
    assert!(parse_campaign_cli(&os(&["land", "--campaign-id", "camp-1"])).is_err());
    assert!(matches!(
        parse_campaign_cli(&os(&[
            "start",
            "--campaign-id",
            "camp-1",
            "--consent-unattended"
        ])),
        Ok(CampaignCommand::Start {
            consent_unattended: true,
            ..
        })
    ));

    // 2. MCP refuses agent-initiated start/resume/land fail-closed and supports list/status/create/cancel.
    let mut era = Era::Legacy;
    let call_mcp = |era: &mut Era, name: &str, args: Value| {
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": name, "arguments": args }),
        };
        process_request(req, era).expect("mcp response")
    };

    for refused in [
        "waylode_campaign_start",
        "waylode_campaign_resume",
        "waylode_campaign_land",
    ] {
        assert!(person_only_refusal(refused).is_some(), "{refused}");
        let resp = call_mcp(
            &mut era,
            refused,
            json!({ "repo_path": repo, "campaign_id": "x" }),
        );
        assert!(
            resp.error.is_some()
                || resp.result.as_ref().and_then(|r| r.get("isError")) == Some(&json!(true)),
            "{resp:?}"
        );
    }

    let created = call_mcp(
        &mut era,
        "waylode_campaign_create",
        json!({
            "repo_path": repo,
            "title": "MCP E2E",
            "max_parallel": 2,
            "nodes": [
                { "id": "a1", "title": "A1", "depends_on": [], "launcher": "claude", "role": "author" },
                { "id": "a2", "title": "A2", "depends_on": [], "launcher": "claude", "role": "author" },
                { "id": "v1", "title": "V1", "depends_on": ["a1", "a2"], "launcher": "codex", "role": "verifier" }
            ]
        }),
    );
    assert!(created.error.is_none(), "{created:?}");
    let parse_body = |resp: &waylode_lib::mcp::JsonRpcResponse| -> Value {
        let res = resp.result.as_ref().expect("result");
        assert_ne!(res.get("isError"), Some(&json!(true)), "{resp:?}");
        if let Some(sc) = res.get("structuredContent") {
            sc.clone()
        } else {
            let txt = res["content"][0]["text"].as_str().expect("text content");
            serde_json::from_str(txt).expect("json body")
        }
    };
    let sc = parse_body(&created);
    let camp_id = sc["campaign"]["id"]
        .as_str()
        .expect("campaign id")
        .to_string();

    let listed = call_mcp(
        &mut era,
        "waylode_campaign_list",
        json!({ "repo_path": repo }),
    );
    assert_eq!(
        parse_body(&listed)["campaigns"].as_array().unwrap().len(),
        1
    );

    let status = call_mcp(
        &mut era,
        "waylode_campaign_status",
        json!({ "repo_path": repo, "campaign_id": camp_id }),
    );
    assert_eq!(parse_body(&status)["campaign"]["id"], camp_id);

    let cancelled = call_mcp(
        &mut era,
        "waylode_campaign_cancel",
        json!({ "repo_path": repo, "campaign_id": camp_id }),
    );
    assert_eq!(parse_body(&cancelled)["campaign"]["status"], "cancelled");

    // 3. Daemon refuses unconsented start/land.
    let cfg = DaemonConfig {
        default_repo: Some(root),
        ..DaemonConfig::default()
    };
    let unconsented = run_rpc(
        &cfg,
        &[json!({
            "id": 9,
            "method": "campaign.land",
            "params": { "repo_path": repo, "campaign_id": camp_id, "acknowledged": false }
        })],
    );
    assert!(unconsented[0].error.is_some());
}

#[cfg(feature = "research-task-routing")]
#[test]
fn ac3_study_010_routes_parallel_authors_when_double_gated() {
    use waylode_lib::engine::research_runtime::{read_soak_records, TASK_ROUTING_ENV_FLAG};
    std::env::set_var(TASK_ROUTING_ENV_FLAG, "1");
    let (_dir, root, repo, _base_oid) = init_trusted_repo();
    let runner = Arc::new(CampaignRunner::new());
    let launcher = FnLauncher::new(|req, _| match req.role {
        NodeRole::Author => {
            std::fs::write(
                Path::new(&req.worktree_path).join(format!("{}.txt", req.node_id)),
                "ok\n",
            )
            .unwrap();
            CampaignAgentRun {
                reply: Ok("done".into()),
                still_running: None,
            }
        }
        NodeRole::Verifier => pass_run(req),
    });
    let cfg = DaemonConfig {
        default_repo: Some(root.clone()),
        campaign_runner: Some(Arc::clone(&runner)),
        campaign_launcher: Some(launcher),
        ..DaemonConfig::default()
    };
    let created: CampaignDagView = serde_json::from_value(
        run_rpc(
            &cfg,
            &[json!({
                "id": 1,
                "method": "campaign.create",
                "params": {
                    "repo_path": repo,
                    "title": "Study 010 Diamond",
                    "max_parallel": 2,
                    "nodes": [
                        { "id": "a1", "title": "A1", "depends_on": [], "launcher": "claude", "role": "author" },
                        { "id": "a2", "title": "A2", "depends_on": [], "launcher": "claude", "role": "author" },
                        { "id": "verify", "title": "Verify", "depends_on": ["a1", "a2"], "launcher": "codex", "role": "verifier" }
                    ]
                }
            })],
        )[0]
            .result
            .clone()
            .unwrap(),
    )
    .unwrap();
    run_rpc(
        &cfg,
        &[json!({
            "id": 2,
            "method": "campaign.start",
            "params": {
                "repo_path": repo,
                "campaign_id": created.id,
                "agreed": AgreedCampaign::of(&created),
                "acknowledged": true
            }
        })],
    );
    wait_until(Duration::from_secs(30), || {
        !runner.is_live(&repo, &created.id)
    });

    let records = read_soak_records(&root);
    assert!(
        records.iter().any(|r| r.hook == "campaign.ready_nodes"),
        "expected Study 010 campaign.ready_nodes soak record, got: {records:?}"
    );
}
