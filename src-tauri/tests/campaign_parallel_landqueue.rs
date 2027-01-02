// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless end-to-end tests of campaigns whose branches stay independent:
//! they run side by side and land as one commit or not at all. Also crash
//! recovery from a commit made before the cut, the lock between processes, and
//! `waylode campaign --direct`, which needs no daemon.

mod common;

use serde_json::json;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::campaigns::lock::CampaignFileLock;
use waylode_lib::campaigns::{
    create_campaign, load_supervisor, save_supervisor, CampaignAgentRun, CampaignDagSupervisor,
    CampaignNodeLaunchRequest, CampaignNodeLauncher, CampaignNodeSpec, CampaignRunner, NodeStatus,
};
use waylode_lib::cli::campaign as cli_campaign;
use waylode_lib::daemon::DaemonConfig;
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

struct Repo {
    dir: tempfile::TempDir,
    root: PathBuf,
    path: String,
    base: String,
}

fn repo() -> Repo {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    fs::create_dir_all(root.join(".waylode")).expect("mkdir");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Waylode Test"]);
    git(&root, &["config", "user.email", "test@waylode.dev"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(
        root.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .expect("ci.toml");
    fs::write(root.join("README.md"), "# test\n").expect("README");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "initial"]);
    let root = root.canonicalize().expect("canonicalize");
    common::trust_repo(&root);
    Repo {
        base: git(&root, &["rev-parse", "HEAD"]),
        path: root.to_string_lossy().into_owned(),
        root,
        dir,
    }
}

type Agent = dyn Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync;

struct StandIn {
    agent: Box<Agent>,
    launched: Mutex<Vec<String>>,
}

impl StandIn {
    fn new(
        agent: impl Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            agent: Box::new(agent),
            launched: Mutex::new(Vec::new()),
        })
    }

    fn launched(&self) -> Vec<String> {
        self.launched.lock().unwrap().clone()
    }
}

impl CampaignNodeLauncher for StandIn {
    fn run(
        &self,
        request: CampaignNodeLaunchRequest,
        _limit: Duration,
        _cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        self.launched.lock().unwrap().push(request.node_id.clone());
        (self.agent)(&request)
    }
}

fn says(reply: impl Into<String>) -> CampaignAgentRun {
    CampaignAgentRun {
        reply: Ok(reply.into()),
        still_running: None,
    }
}

/// An author commits `<id>.txt` itself; a verifier passes what it was given.
fn honest(req: &CampaignNodeLaunchRequest) -> CampaignAgentRun {
    let lane = Path::new(&req.worktree_path);
    if req.node_id.starts_with('v') {
        let head = git(lane, &["rev-parse", "HEAD"]);
        return says(format!("VERDICT: PASS {head}"));
    }
    let file = format!("{}.txt", req.node_id);
    fs::write(lane.join(&file), "done\n").unwrap();
    git(lane, &["add", &file]);
    git(lane, &["commit", "-q", "-m", &format!("add {file}")]);
    says("Committed.")
}

fn spec(id: &str, launcher: &str, after: &[&str]) -> CampaignNodeSpec {
    CampaignNodeSpec {
        id: id.to_string(),
        title: format!("Step {id}"),
        task_id: None,
        depends_on: after.iter().map(ToString::to_string).collect(),
        launcher: launcher.to_string(),
        role: if id.starts_with('v') {
            "verifier"
        } else {
            "author"
        }
        .to_string(),
    }
}

/// Two branches that share nothing: `a1 -> v1` and `a2 -> v2`.
fn two_branches() -> Vec<CampaignNodeSpec> {
    vec![
        spec("a1", "claude", &[]),
        spec("v1", "codex", &["a1"]),
        spec("a2", "codex", &[]),
        spec("v2", "claude", &["a2"]),
    ]
}

fn draft(repo: &Repo, nodes: Vec<CampaignNodeSpec>) -> CampaignDagSupervisor {
    create_campaign(&repo.path, "Parallel branches".to_string(), 2, nodes).expect("create")
}

fn stored(repo: &Repo, id: &str) -> CampaignDagSupervisor {
    load_supervisor(&repo.path, id)
        .expect("load")
        .expect("exists")
}

fn direct(launcher: Arc<StandIn>) -> DaemonConfig {
    DaemonConfig {
        campaign_runner: Some(Arc::new(CampaignRunner::new())),
        campaign_launcher: Some(launcher),
        ..DaemonConfig::new(None)
    }
}

/// One `waylode campaign <args> --direct` run, as `bin/wl.rs` makes it.
fn cli(repo: &Repo, launcher: &Arc<StandIn>, args: &[&str]) -> Result<serde_json::Value, String> {
    let mut all: Vec<OsString> = args.iter().map(OsString::from).collect();
    all.extend(["--repo", repo.path.as_str(), "--direct"].map(OsString::from));
    cli_campaign::execute(cli_campaign::parse(&all)?, direct(Arc::clone(launcher)))
}

/// `args` are start, resume or land.
fn consented(
    repo: &Repo,
    launcher: &Arc<StandIn>,
    verb: &str,
    id: &str,
) -> Result<serde_json::Value, String> {
    cli(
        repo,
        launcher,
        &[verb, "--campaign-id", id, "--consent-unattended"],
    )
}

#[test]
fn a_campaign_may_end_in_one_verifier_per_branch_and_no_author_goes_unread() {
    let repo = repo();
    let sup = draft(&repo, two_branches());
    let ends: Vec<&str> = sup
        .dag
        .terminal_verifiers()
        .iter()
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(ends, ["v1", "v2"]);
    assert!(sup.dag.terminal_node().is_none());

    let refused = |nodes: Vec<CampaignNodeSpec>| {
        create_campaign(&repo.path, "Refused".to_string(), 2, nodes)
            .expect_err("must be refused")
            .into_message()
    };
    // a2 has no verifier after it.
    let why = refused(vec![
        spec("a1", "claude", &[]),
        spec("v1", "claude", &["a1"]),
        spec("a2", "codex", &[]),
    ]);
    assert!(why.contains("verifier"), "{why}");
    // a1 would be passed by v1 and by v2, which may disagree.
    let why = refused(vec![
        spec("a1", "claude", &[]),
        spec("v1", "claude", &["a1"]),
        spec("v2", "claude", &["a1"]),
    ]);
    assert!(why.contains("exactly one terminal verifier"), "{why}");
    // v2 would pass the base, which nobody changed.
    let why = refused(vec![
        spec("a1", "claude", &[]),
        spec("v1", "claude", &["a1"]),
        spec("v2", "claude", &[]),
    ]);
    assert!(why.contains("nothing to check"), "{why}");
}

#[test]
fn independent_branches_run_side_by_side_and_land_as_one_commit() {
    let repo = repo();
    let id = draft(&repo, two_branches()).dag.id;

    // Each author waits, up to a limit, for the other one to be there.
    let meeting = Arc::new((Mutex::new(0usize), Condvar::new()));
    let met = Arc::clone(&meeting);
    let launcher = StandIn::new(move |req| {
        if req.node_id.starts_with('a') {
            let (count, arrived) = &*met;
            let mut count = count.lock().unwrap();
            *count += 1;
            arrived.notify_all();
            let (count, waited) = arrived
                .wait_timeout_while(count, Duration::from_secs(30), |n| *n < 2)
                .unwrap();
            drop(count);
            assert!(!waited.timed_out(), "the authors did not run side by side");
        }
        honest(req)
    });

    let run = consented(&repo, &launcher, "start", &id).expect("start");
    assert_eq!(run["status"], "verified", "{run}");
    let sup = stored(&repo, &id);
    let passed = [&sup.run.commits["v1"], &sup.run.commits["v2"]];
    assert_eq!(git(&repo.root, &["rev-parse", "main"]), repo.base);

    let landed = consented(&repo, &launcher, "land", &id).expect("land");
    assert_eq!(landed["status"], "landed", "{landed}");
    assert!(repo.root.join("a1.txt").exists());
    assert!(repo.root.join("a2.txt").exists());
    // One commit, whose parents are what the two verifiers passed.
    let parents = git(&repo.root, &["rev-parse", "main^1", "main^2"]);
    assert_eq!(parents.lines().collect::<Vec<_>>(), passed);
    let landed_commit = stored(&repo, &id).run.landed_commit;
    assert_eq!(
        landed_commit.as_deref(),
        Some(git(&repo.root, &["rev-parse", "main"]).as_str())
    );
}

#[test]
fn branches_that_conflict_land_nothing() {
    let repo = repo();
    let id = draft(&repo, two_branches()).dag.id;
    let launcher = StandIn::new(|req| {
        if req.node_id.starts_with('v') {
            return honest(req);
        }
        let lane = Path::new(&req.worktree_path);
        fs::write(lane.join("shared.txt"), format!("{}\n", req.node_id)).unwrap();
        says("Written.")
    });
    let run = consented(&repo, &launcher, "start", &id).expect("start");
    assert_eq!(run["status"], "verified", "{run}");
    assert!(
        run["notes"].to_string().contains("Land will refuse"),
        "{run}"
    );

    let why = consented(&repo, &launcher, "land", &id).unwrap_err();
    assert!(why.contains("Nothing was landed"), "{why}");
    assert!(why.contains("conflict"), "{why}");
    assert_eq!(git(&repo.root, &["rev-parse", "main"]), repo.base);
    assert!(!stored(&repo, &id).landed);
}

/// A campaign whose process died while `a1` ran in a worktree of its own.
fn cut_off_in_a1(repo: &Repo) -> (String, PathBuf) {
    let mut sup = draft(
        repo,
        vec![spec("a1", "claude", &[]), spec("v1", "claude", &["a1"])],
    );
    let id = sup.dag.id.clone();
    let branch = format!("campaign/{id}/a1");
    let lane = repo.dir.path().join("lane-a1");
    let at = lane.to_string_lossy().into_owned();
    git(
        &repo.root,
        &["worktree", "add", "-q", "-b", &branch, &at, &repo.base],
    );
    let lane = lane.canonicalize().expect("lane");
    sup.run.started_at_ms = Some(1_000);
    let node = &mut sup.dag.nodes[0];
    node.status = NodeStatus::Running;
    node.started_at_ms = Some(1_000);
    node.branch = Some(branch);
    node.worktree_path = Some(lane.to_string_lossy().into_owned());
    save_supervisor(&sup).expect("save");
    (id, lane)
}

#[test]
fn resume_takes_the_commit_an_author_had_made_before_the_cut() {
    let repo = repo();
    let (id, lane) = cut_off_in_a1(&repo);
    fs::write(lane.join("adopted.txt"), "settled before the crash\n").unwrap();
    git(&lane, &["add", "adopted.txt"]);
    git(&lane, &["commit", "-q", "-m", "before the crash"]);
    let made = git(&lane, &["rev-parse", "HEAD"]);

    let launcher = StandIn::new(honest);
    // A plain start never picks up a campaign that was cut off.
    assert!(consented(&repo, &launcher, "start", &id).is_err());
    let run = consented(&repo, &launcher, "resume", &id).expect("resume");
    assert_eq!(run["status"], "verified", "{run}");
    assert_eq!(launcher.launched(), ["v1"], "a1 did not run again");
    assert_eq!(stored(&repo, &id).run.commits["a1"], made);

    let landed = consented(&repo, &launcher, "land", &id).expect("land");
    assert_eq!(landed["status"], "landed", "{landed}");
    assert!(repo.root.join("adopted.txt").exists());
}

#[test]
fn resume_runs_an_author_again_in_a_clean_worktree_and_keeps_what_it_left() {
    let repo = repo();
    let (id, lane) = cut_off_in_a1(&repo);
    fs::write(lane.join("half.tmp"), "half-written\n").unwrap();
    fs::write(lane.join("README.md"), "half-changed\n").unwrap();

    let launcher = StandIn::new(|req| {
        let lane = Path::new(&req.worktree_path);
        if req.node_id == "a1" {
            assert!(!lane.join("half.tmp").exists());
            let readme = fs::read_to_string(lane.join("README.md")).unwrap();
            assert_eq!(readme, "# test\n");
        }
        honest(req)
    });
    let run = consented(&repo, &launcher, "resume", &id).expect("resume");
    assert_eq!(run["status"], "verified", "{run}");
    assert_eq!(launcher.launched(), ["a1", "v1"]);
    // Nothing a person might still want was thrown away.
    let refs = git(&repo.root, &["for-each-ref", "--format=%(refname)"]);
    let kept = refs
        .lines()
        .any(|r| git(&repo.root, &["ls-tree", "-r", "--name-only", r]).contains("half.tmp"));
    assert!(kept || lane.join("half.tmp").exists(), "{refs}");

    consented(&repo, &launcher, "land", &id).expect("land");
    assert!(repo.root.join("a1.txt").exists());
    assert!(!repo.root.join("half.tmp").exists());
}

#[test]
fn a_campaign_another_process_holds_is_not_started_landed_or_cancelled() {
    let repo = repo();
    let id = draft(&repo, two_branches()).dag.id;
    let launcher = StandIn::new(honest);

    let held = CampaignFileLock::run(&repo.root, &id).expect("lock");
    for why in [
        consented(&repo, &launcher, "start", &id).unwrap_err(),
        consented(&repo, &launcher, "land", &id).unwrap_err(),
        cli(&repo, &launcher, &["cancel", "--campaign-id", &id]).unwrap_err(),
    ] {
        assert!(why.contains("in another process"), "{why}");
        assert!(
            why.contains(&format!("PID {}", std::process::id())),
            "{why}"
        );
    }
    assert!(launcher.launched().is_empty());

    drop(held);
    let cancelled = cli(&repo, &launcher, &["cancel", "--campaign-id", &id]).expect("cancel");
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
}

#[test]
fn the_cli_creates_lists_runs_and_lands_without_a_daemon() {
    let repo = repo();
    let launcher = StandIn::new(honest);
    let nodes = serde_json::to_string(&two_branches()).unwrap();
    let created = cli(
        &repo,
        &launcher,
        &["create", "--title", "From the CLI", "--nodes", &nodes],
    )
    .expect("create");
    assert_eq!(created["status"], "pending", "{created}");
    let id = created["id"].as_str().expect("id").to_string();

    let listed = cli(&repo, &launcher, &["list"]).expect("list");
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");

    for verb in ["start", "resume", "land"] {
        let why = cli(&repo, &launcher, &[verb, "--campaign-id", &id]).unwrap_err();
        assert!(why.contains("--consent-unattended"), "{verb}: {why}");
    }
    assert!(launcher.launched().is_empty());

    let run = consented(&repo, &launcher, "start", &id).expect("start");
    assert_eq!(run["status"], "verified", "{run}");
    let landed = consented(&repo, &launcher, "land", &id).expect("land");
    assert_eq!(landed["status"], "landed", "{landed}");
    let shown = cli(&repo, &launcher, &["status", "--campaign-id", &id]).expect("status");
    assert_eq!(shown["status"], json!("landed"));
}
