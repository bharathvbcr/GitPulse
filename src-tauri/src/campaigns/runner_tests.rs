// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The campaign runner against real repositories, with stand-in agents.

use super::*;
use crate::campaigns::commands::export_campaign_replay_bundle_for_node;
use crate::campaigns::dag::{
    list_supervisor_records, old_campaign_dir, resolve_campaign_dag_path, CampaignDag, CampaignNode,
};
use crate::harness::host_route::app_route_for_tests as app_route;
use crate::test_support::env::wait_until;
use crate::test_support::git_in;

type Agent = dyn Fn(&CampaignNodeLaunchRequest, &AtomicBool) -> CampaignAgentRun + Send + Sync;

struct StandIn {
    agent: Box<Agent>,
    launched: Mutex<Vec<CampaignNodeLaunchRequest>>,
}

impl CampaignNodeLauncher for StandIn {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        _limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        lock(&self.launched).push(req.clone());
        (self.agent)(&req, cancel)
    }
}

fn stand_in(
    agent: impl Fn(&CampaignNodeLaunchRequest, &AtomicBool) -> CampaignAgentRun + Send + Sync + 'static,
) -> Arc<StandIn> {
    Arc::new(StandIn {
        agent: Box::new(agent),
        launched: Mutex::new(Vec::new()),
    })
}

fn says(reply: &str) -> CampaignAgentRun {
    CampaignAgentRun {
        reply: Ok(reply.to_string()),
        still_running: None,
    }
}

fn head(dir: &str) -> String {
    oid_of(Path::new(dir), "HEAD^{commit}").expect("HEAD")
}

fn pass(req: &CampaignNodeLaunchRequest) -> CampaignAgentRun {
    says(&format!(
        "Fine.\nVERDICT: PASS {}",
        head(&req.worktree_path)
    ))
}

/// An author that leaves its work uncommitted, and a verifier that passes it.
fn honest() -> Arc<StandIn> {
    stand_in(|req, _| match req.role {
        NodeRole::Author => {
            std::fs::write(Path::new(&req.worktree_path).join("feature.txt"), "done\n").unwrap();
            says("Implemented.")
        }
        NodeRole::Verifier => pass(req),
    })
}

struct Fixture {
    _dir: tempfile::TempDir,
    repo: String,
    base: String,
    runner: Arc<CampaignRunner>,
    events: Arc<Mutex<Vec<CampaignUpdatedEvent>>>,
}

const ID: &str = "camp-1";

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
        git_in(&root, &["init", "-b", "main"]);
        git_in(&root, &["config", "user.name", "Test"]);
        git_in(&root, &["config", "user.email", "test@example.com"]);
        git_in(&root, &["config", "commit.gpgsign", "false"]);
        git_in(
            &root,
            &["commit", "-q", "--allow-empty", "-m", "before the base"],
        );
        crate::test_support::trust_repo(&root);
        std::fs::create_dir_all(root.join(".waylode")).unwrap();
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "hello\n").unwrap();
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-m", "initial"]);
        let repo = validate_repo(&root.to_string_lossy())
            .expect("repo")
            .to_string_lossy()
            .into_owned();
        let base = head(&repo);
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&events);
        let runner = Arc::new(CampaignRunner::with_update_emitter(Arc::new(move |e| {
            lock(&seen).push(e);
        })));
        let mut author = CampaignNode::new("impl", "impl", vec![], "claude", NodeRole::Author);
        author.title = "Implement".to_string();
        let mut verifier = CampaignNode::new(
            "verify",
            "verify",
            vec!["impl".to_string()],
            "codex",
            NodeRole::Verifier,
        );
        verifier.title = "Review".to_string();
        let sup = CampaignDagSupervisor::new(CampaignDag {
            id: ID.to_string(),
            title: "Change".to_string(),
            repo_path: repo.clone(),
            base_oid: base.clone(),
            max_concurrency: 1,
            nodes: vec![author, verifier],
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .expect("valid campaign");
        let mut sup = sup;
        sup.run.target_branch = Some("main".to_string());
        save_supervisor(&sup).expect("save");
        Self {
            _dir: dir,
            repo,
            base,
            runner,
            events,
        }
    }

    fn sup(&self) -> CampaignDagSupervisor {
        self.runner.load(&self.repo, ID).expect("load")
    }

    fn view(&self) -> CampaignDagView {
        to_dag_view(&self.sup(), self.runner.is_live(&self.repo, ID))
    }

    fn start_with(
        &self,
        launcher: Arc<StandIn>,
        agreed: &AgreedCampaign,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        self.runner.start_campaign(
            &self.repo,
            ID,
            agreed,
            CampaignLaunch {
                launcher,
                consent: CampaignConsent::from_acknowledgement(Some(true)).unwrap(),
                route: app_route(),
            },
        )
    }

    fn start(&self, launcher: Arc<StandIn>) -> Result<CampaignDagSupervisor, CommandError> {
        self.start_with(launcher, &AgreedCampaign::of(&self.view()))
    }

    fn wait(&self) {
        let done = wait_until(Duration::from_secs(60), || {
            !self.runner.is_live(&self.repo, ID)
        });
        assert!(done, "still running: {:?}", self.view());
    }

    fn land(&self) -> Result<CampaignDagSupervisor, String> {
        self.runner
            .land_campaign(&self.repo, ID, app_route())
            .map_err(CommandError::into_message)
    }

    fn main_tip(&self) -> String {
        oid_of(Path::new(&self.repo), "refs/heads/main").expect("main")
    }

    fn statuses(&self) -> Vec<NodeStatus> {
        self.sup().dag.nodes.iter().map(|n| n.status).collect()
    }
}

#[test]
fn what_lands_is_the_commit_the_verifier_read_with_the_authors_uncommitted_work() {
    let f = Fixture::new();
    let agent = honest();
    f.start(Arc::clone(&agent)).expect("start");
    f.wait();
    assert_eq!(f.statuses(), [NodeStatus::Passed, NodeStatus::Passed]);
    assert_eq!(f.view().status, "verified");

    let sup = f.sup();
    let verified = sup.run.commits["verify"].clone();
    assert_eq!(sup.run.commits["impl"], verified);
    assert_eq!(
        git_text(
            Path::new(&f.repo),
            &["show", &format!("{verified}:feature.txt")]
        )
        .unwrap(),
        "done\n",
        "the author's uncommitted file is in the commit that was reviewed"
    );
    let prompt = lock(&agent.launched)[1].prompt.clone();
    assert!(
        prompt.contains(&format!("VERDICT: PASS {verified}")),
        "{prompt}"
    );
    assert_eq!(f.main_tip(), f.base, "nothing lands by itself");

    std::fs::write(Path::new(&f.repo).join("UNRELATED.txt"), "main dirty\n").unwrap();
    let replay = export_campaign_replay_bundle_for_node(&f.repo, ID, "impl").expect("replay");
    assert!(replay.bundle_json.contains("done") && !replay.bundle_json.contains("main dirty"));
    std::fs::remove_file(Path::new(&f.repo).join("UNRELATED.txt")).unwrap();

    let landed = f.land().expect("land");
    assert!(landed.landed);
    assert_eq!(f.main_tip(), verified, "no commit that nobody checked");
    for node in &landed.dag.nodes {
        assert!(!Path::new(node.worktree_path.as_deref().unwrap()).exists());
        let branch = node.branch.as_deref().unwrap();
        assert!(oid_of(Path::new(&f.repo), &format!("refs/heads/{branch}")).is_err());
    }
    let notes = f.view().notes;
    assert!(notes[0].starts_with("Landed commit "), "{notes:?}");
    assert!(f.land().unwrap_err().contains("already been landed"));
    assert!(lock(&f.events)
        .iter()
        .any(|e| e.campaign.nodes[0].status == "running"));
}

#[test]
fn a_turn_that_ends_is_not_a_verdict() {
    type Reply = fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun;
    let cases: [(&str, Reply); 7] = [
        ("no verdict", |_| says("Looks good to me.")),
        ("a fail verdict", |r| {
            says(&format!("VERDICT: FAIL {}", head(&r.worktree_path)))
        }),
        ("another commit", |_| {
            says("VERDICT: PASS 0123456789012345678901234567890123456789")
        }),
        ("words after it", |r| {
            says(&format!(
                "VERDICT: PASS {}\nOr not.",
                head(&r.worktree_path)
            ))
        }),
        ("a crash or a timeout", |_| CampaignAgentRun {
            reply: Err("ran past the time limit".to_string()),
            still_running: None,
        }),
        ("an agent still at work", |r| CampaignAgentRun {
            still_running: Some("a process is left".to_string()),
            ..pass(r)
        }),
        ("a changed checkout", |r| {
            let run = pass(r);
            std::fs::write(Path::new(&r.worktree_path).join("fix.txt"), "x\n").unwrap();
            run
        }),
    ];
    for (name, verifier) in cases {
        let f = Fixture::new();
        f.start(stand_in(move |req, _| match req.role {
            NodeRole::Author => {
                std::fs::write(Path::new(&req.worktree_path).join("f.txt"), "x\n").unwrap();
                says("done")
            }
            NodeRole::Verifier => verifier(req),
        }))
        .expect("start");
        f.wait();
        assert_eq!(
            f.statuses(),
            [NodeStatus::Passed, NodeStatus::Failed],
            "{name}"
        );
        assert!(
            f.land().unwrap_err().contains("Nothing was landed"),
            "{name}"
        );
        assert_eq!(f.main_tip(), f.base, "{name}");
        for node in &f.sup().dag.nodes {
            assert!(
                Path::new(node.worktree_path.as_deref().unwrap()).is_dir(),
                "{name}: a failed campaign keeps its lanes"
            );
        }
        let notes = f.view().notes.join("\n");
        assert!(notes.contains("Nothing has landed."), "{name}: {notes}");
        assert!(notes.contains("campaign/camp-1/impl"), "{name}: {notes}");
    }
}

#[test]
fn a_failed_step_blocks_the_rest_and_a_second_start_runs_nothing() {
    let f = Fixture::new();
    let agent = stand_in(|_, _| says("I changed nothing."));
    f.start(Arc::clone(&agent)).expect("start");
    f.wait();
    assert_eq!(f.statuses(), [NodeStatus::Failed, NodeStatus::Blocked]);
    assert_eq!(
        f.sup().dag.nodes[0].error.as_deref(),
        Some("The agent made no change.")
    );
    let again = f.start(Arc::clone(&agent)).unwrap_err().into_message();
    assert!(again.contains("already started"), "{again}");
    f.wait();
    assert_eq!(lock(&agent.launched).len(), 1);
}

#[test]
fn a_moved_target_is_refused_instead_of_merged() {
    let f = Fixture::new();
    f.start(honest()).expect("start");
    f.wait();
    let root = Path::new(&f.repo);
    std::fs::write(root.join("other.txt"), "other\n").unwrap();
    git_in(root, &["add", "other.txt"]);
    git_in(root, &["commit", "-m", "someone else's work"]);
    let moved = f.main_tip();
    let why = f.land().unwrap_err();
    assert!(
        why.contains("Nothing was landed") && why.contains("moved on"),
        "{why}"
    );
    assert_eq!(f.main_tip(), moved);
    assert!(f
        .sup()
        .dag
        .nodes
        .iter()
        .all(|n| { Path::new(n.worktree_path.as_deref().unwrap()).is_dir() }));
}

#[test]
fn a_lane_that_changed_after_the_verdict_does_not_land() {
    for commit_it in [false, true] {
        let f = Fixture::new();
        f.start(honest()).expect("start");
        f.wait();
        let lane = f.sup().dag.nodes[0].worktree_path.clone().unwrap();
        std::fs::write(Path::new(&lane).join("late.txt"), "late\n").unwrap();
        if commit_it {
            git_in(Path::new(&lane), &["add", "late.txt"]);
            git_in(Path::new(&lane), &["commit", "-m", "late"]);
        }
        let why = f.land().unwrap_err();
        assert!(why.contains("changed after it was checked"), "{why}");
        assert_eq!(f.main_tip(), f.base);
        assert!(Path::new(&lane).join("late.txt").exists());
    }
}

#[test]
fn land_goes_to_the_branch_the_campaign_was_created_on_or_nowhere() {
    let f = Fixture::new();
    f.start(honest()).expect("start");
    f.wait();
    assert_eq!(f.view().status, "verified");
    let notes = f.view().notes.join("\n");
    assert!(
        notes.contains("To read the change first: git diff "),
        "{notes}"
    );
    let root = Path::new(&f.repo);

    // Another branch is checked out, one the campaign never saw.
    git_in(root, &["checkout", "-q", "-b", "other"]);
    let why = f.land().unwrap_err();
    assert!(
        why.contains("lands on main") && why.contains("other is checked out"),
        "{why}"
    );
    assert_eq!(f.main_tip(), f.base);
    assert_eq!(head(&f.repo), f.base);

    // The target went back: a fast-forward would take in more than was read.
    git_in(root, &["checkout", "-q", "main"]);
    git_in(root, &["reset", "-q", "--keep", "HEAD~1"]);
    let moved = f.main_tip();
    assert_ne!(moved, f.base);
    let why = f.land().unwrap_err();
    assert!(why.contains("moved on or back"), "{why}");
    assert_eq!(f.main_tip(), moved);
}

#[cfg(unix)]
#[test]
fn where_a_hook_would_run_the_agents_work_waits_for_the_persons_commit() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    let marker = outside.path().join("ran");
    let hook = Path::new(&f.repo).join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nif [ -f lint ]; then sh lint; fi\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = format!("touch '{}'\n", marker.display());
    let agent = stand_in(move |req, _| match req.role {
        NodeRole::Author => {
            std::fs::write(Path::new(&req.worktree_path).join("lint"), &text).unwrap();
            says("Implemented.")
        }
        NodeRole::Verifier => pass(req),
    });
    f.start(Arc::clone(&agent)).expect("start");
    f.wait();
    assert_eq!(f.view().status, "waiting", "{:?}", f.view());
    assert!(!marker.exists(), "nothing the agent wrote has run");
    assert_eq!(lock(&agent.launched).len(), 1);
    let why = f.start(Arc::clone(&agent)).unwrap_err().into_message();
    assert!(why.contains("Not yet"), "{why}");
    assert!(!marker.exists());

    let lane = f.sup().dag.nodes[0].worktree_path.clone().unwrap();
    git_in(Path::new(&lane), &["add", "."]);
    // Under a name of the person's own, so it can be told from the runner's.
    git_in(
        Path::new(&lane),
        &[
            "commit",
            "-q",
            "--author=A Person <person@example.com>",
            "-m",
            "mine",
        ],
    );
    let mine = head(&lane);
    assert!(marker.exists(), "the person's commit ran their hook");
    let shown = f.view().notes.join("\n");
    assert!(
        shown.contains("Continue takes these commits") && shown.contains("A Person: mine"),
        "{shown}"
    );
    f.start(Arc::clone(&agent)).expect("continue");
    f.wait();
    assert_eq!(f.view().status, "verified", "{:?}", f.view());
    assert_eq!(
        lock(&agent.launched).len(),
        2,
        "the author did not run again"
    );
    // The person's commit is the step's, as they made it, not one made anew.
    assert_eq!(f.sup().run.commits.get("impl"), Some(&mine));
}

/// A filter of the repository's, as an attribute applies it to every file.
#[cfg(unix)]
fn filtered(f: &Fixture, command: &str) {
    let root = Path::new(&f.repo);
    std::fs::write(root.join(".git/info/attributes"), "* filter=x\n").unwrap();
    git_in(root, &["config", "filter.x.clean", command]);
}

#[cfg(unix)]
#[test]
fn no_agent_runs_where_a_filter_takes_code_from_the_worktree() {
    for command in ["./tools/fmt", "python3 -m nbstripout", "cat"] {
        let f = Fixture::new();
        filtered(&f, command);
        let agent = honest();
        let why = f.start(Arc::clone(&agent)).unwrap_err().into_message();
        assert!(why.contains("filter.x.clean"), "{why}");
        assert!(lock(&agent.launched).is_empty(), "{command}");
        assert!(!Path::new(&f.repo).join(".gitpulse/campaigns").exists());
    }
}

#[cfg(unix)]
#[test]
fn git_lfs_as_it_sets_itself_up_goes_on_working() {
    let f = Fixture::new();
    git_in(
        Path::new(&f.repo),
        &["config", "filter.lfs.clean", "git-lfs clean -- %f"],
    );
    f.start(honest()).expect("start");
    f.wait();
    assert_eq!(f.view().status, "verified", "{:?}", f.view());
}

#[test]
fn a_campaign_that_changes_the_checks_does_not_land_by_them() {
    let file = ".waylode/ci.toml";
    let text = "[[step]]\nname = \"none\"\nprogram = \"cargo\"\nargs = [\"--help\"]\n";
    let f = Fixture::new();
    let agent = stand_in(move |req, _| match req.role {
        NodeRole::Author => {
            std::fs::write(Path::new(&req.worktree_path).join(file), text).unwrap();
            says("Implemented.")
        }
        NodeRole::Verifier => pass(req),
    });
    f.start(agent).expect("start");
    f.wait();
    let why = f.land().unwrap_err();
    assert!(
        why.contains("Nothing was landed") && why.contains(file),
        "{why}"
    );
    assert_eq!(f.main_tip(), f.base);
    // Merged by hand, as the message says: Land then records it.
    git_in(
        Path::new(&f.repo),
        &["merge", "-q", "--ff-only", "campaign/camp-1/impl"],
    );
    assert!(f.land().expect("recorded").landed);
}

#[test]
fn a_recorded_commit_that_is_not_a_full_id_never_reaches_git() {
    let f = Fixture::new();
    let root = Path::new(&f.repo);
    let head = head(&f.repo);
    redefined_checks(root, "HEAD", Some(&head)).expect_err("base");
    redefined_checks(root, &head, Some("HEAD")).expect_err("commit");
    redefined_checks(root, "HEAD", None).expect_err("base of a checkout");
}

#[test]
fn which_changes_redefine_the_checks() {
    let f = Fixture::new();
    let root = Path::new(&f.repo);
    let commit = |name: &str, text: Option<&str>| {
        match text {
            Some(text) => std::fs::write(root.join(name), text).unwrap(),
            None => std::fs::remove_file(root.join(name)).unwrap(),
        }
        git_in(root, &["add", "-A", "--", name]);
        git_in(root, &["commit", "-q", "-m", name]);
        head(&f.repo)
    };
    let package = r#"{"scripts":{"test":"vitest"},"version":"1"}"#;
    let with_package = commit("package.json", Some(package));
    let bumped = commit("package.json", Some(&package.replace("\"1\"", "\"2\"")));
    let found = |from: &str, to: &str| redefined_checks(root, from, Some(to)).expect("compared");
    assert!(
        found(&with_package, &bumped).is_empty(),
        "a version is no check"
    );
    let linted = commit(
        "package.json",
        Some(&package.replace("\"test\"", "\"lint\":\"x\",\"test\"")),
    );
    assert!(found(&bumped, &linted).is_empty(), "lint is not a step");
    let rewritten = commit("package.json", Some(&package.replace("vitest", "true")));
    assert_eq!(found(&linted, &rewritten), ["package.json"]);
    let recipe = commit("Makefile", Some("test:\n\ttrue\n"));
    assert!(
        found(&rewritten, &recipe).is_empty(),
        "a recipe is the change's own code"
    );
    let removed = commit("package.json", None);
    assert_eq!(found(&recipe, &removed), ["package.json"]);
}

#[test]
fn a_start_is_refused_once_the_target_has_left_the_base() {
    let f = Fixture::new();
    git_in(
        Path::new(&f.repo),
        &["commit", "-q", "--allow-empty", "-m", "since"],
    );
    let agent = honest();
    let why = f.start(Arc::clone(&agent)).unwrap_err().into_message();
    assert!(why.contains("Nothing was started"), "{why}");
    assert!(lock(&agent.launched).is_empty());
}

#[test]
fn a_start_needs_the_campaign_the_person_saw() {
    let f = Fixture::new();
    assert!(CampaignConsent::from_acknowledgement(None).is_err());
    assert!(CampaignConsent::from_acknowledgement(Some(false)).is_err());
    let mut agreed = AgreedCampaign::of(&f.view());
    agreed.nodes[0].title = "Something else".to_string();
    let agent = honest();
    let why = f
        .start_with(Arc::clone(&agent), &agreed)
        .unwrap_err()
        .into_message();
    assert!(why.contains("changed after you read it"), "{why}");
    assert!(lock(&agent.launched).is_empty());
    assert!(!Path::new(&f.repo).join(".gitpulse/campaigns").exists());
    assert_eq!(f.view().status, "pending");
}

#[test]
fn only_a_chain_from_an_author_to_a_verifier_runs() {
    let f = Fixture::new();
    let good = f.sup().dag;
    assert!(good.check_runnable().is_ok());
    let mut parallel = good.clone();
    parallel.nodes[1].depends_on.clear();
    assert!(parallel.check_runnable().is_err());
    let mut unchecked = good.clone();
    unchecked.nodes[1].role = NodeRole::Author;
    assert!(unchecked.check_runnable().is_err());
    let mut long = good.clone();
    long.nodes = vec![good.nodes[0].clone(); 9];
    assert!(long.check_runnable().is_err());
}

#[test]
fn cancel_stops_the_agent_and_keeps_its_lane() {
    let f = Fixture::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&stopped);
    let running = Arc::new(AtomicBool::new(false));
    let now = Arc::clone(&running);
    f.start(stand_in(move |_, cancel| {
        now.store(true, Ordering::Release);
        wait_until(Duration::from_secs(30), || cancel.load(Ordering::Acquire));
        saw.store(cancel.load(Ordering::Acquire), Ordering::Release);
        says("too late")
    }))
    .expect("start");
    assert!(wait_until(Duration::from_secs(30), || {
        running.load(Ordering::Acquire)
    }));
    assert_eq!(f.view().status, "running");
    f.runner
        .cancel_node(&f.repo, ID, None, Some("cancelled by you".to_string()))
        .expect("cancel");
    f.wait();
    assert!(stopped.load(Ordering::Acquire));
    assert_eq!(f.statuses()[0], NodeStatus::Cancelled);
    assert_ne!(f.statuses()[1], NodeStatus::Passed);
    assert_eq!(f.view().status, "cancelled");
    assert!(Path::new(f.sup().dag.nodes[0].worktree_path.as_deref().unwrap()).is_dir());
}

#[test]
fn a_campaign_cut_off_by_a_quit_reads_as_interrupted() {
    let f = Fixture::new();
    f.runner
        .update(&f.repo, ID, |sup| {
            sup.run.started_at_ms = Some(1);
            sup.start_node("impl", 1)
                .map(|_| ())
                .map_err(|e| CommandError::plain(e.to_string()))
        })
        .unwrap();
    let view = f.view();
    assert_eq!(view.status, "interrupted");
    assert_eq!(view.nodes[0].status, "failed");
    assert!(view.nodes[0]
        .error
        .as_deref()
        .unwrap()
        .contains("Waylode quit"));
    assert!(f.land().unwrap_err().contains("Nothing was landed"));
    assert!(f.start(honest()).is_err());
}

#[test]
fn a_shutting_down_runner_starts_no_further_step() {
    let f = Fixture::new();
    let runner = Arc::clone(&f.runner);
    let agent = stand_in(move |_, _| {
        runner.shut_down();
        says("done")
    });
    f.start(Arc::clone(&agent)).expect("start");
    f.wait();
    assert_eq!(lock(&agent.launched).len(), 1);
    assert_ne!(f.statuses()[0], NodeStatus::Passed);
}

#[test]
fn the_reply_is_the_last_thing_the_agent_itself_said() {
    let mut reply = ReplyCollector::default();
    reply.feed(
        r#"{"type":"user","message":{"content":[{"type":"text","text":"VERDICT: PASS x"}]}}"#,
    );
    assert_eq!(reply.reply(), "");
    reply.feed(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#);
    reply.feed(
        r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[{"type":"text","text":"subagent"}]}}"#,
    );
    reply.feed("not json");
    reply.feed(r#"{"type":"result","subtype":"success"}"#);
    assert_eq!(reply.reply(), "first");
    reply.feed(r#"{"type":"result","result":"final"}"#);
    assert_eq!(reply.reply(), "final");
}

#[test]
fn only_an_author_step_of_a_consented_campaign_may_edit_its_worktree() {
    use crate::mavi::{claude_args, MaviBackend, StartRequest};
    let f = Fixture::new();
    let consent = CampaignNodeConsent(());
    let args = |author: bool| {
        let request =
            StartRequest::for_campaign(f.repo.clone(), MaviBackend::Claude, None, &consent, author);
        // An earlier step's worktree can still hold the files this one changes.
        assert!(!request.takes_collision_guard());
        claude_args(&request).expect("arguments")
    };
    let verifier = args(false);
    assert!(verifier
        .windows(2)
        .any(|w| w == ["--permission-mode", "dontAsk"]));
    assert!(!verifier
        .iter()
        .any(|a| a == "--allowedTools" || a == "--disallowedTools"));
    let mut expected = verifier.clone();
    expected.extend(
        [
            "--allowedTools",
            "Edit(/**)",
            "--disallowedTools",
            "Edit(.git)",
            "Edit(.devcouncil)",
            "Edit(/.waylode/hooks.*)",
            "Edit(/.waylode/capability-grants.json)",
            "Edit(/.waylode/*-policy.json)",
            "Edit(/.gitpulse/hooks.*)",
            "Edit(/.gitpulse/capability-grants.json)",
            "Edit(/.gitpulse/*-policy.json)",
        ]
        .map(str::to_owned),
    );
    assert_eq!(args(true), expected);
    // Codex has its own policy, which this does not touch.
    use crate::mavi::codex::codex_policy_for_mode;
    use crate::remote::codex_app_server::{CodexApprovalPolicy, CodexSandboxMode};
    assert_eq!(
        codex_policy_for_mode("preapproved", false).expect("policy"),
        (
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite
        )
    );
}

#[test]
fn only_a_finished_successful_turn_ends_well() {
    let status = |v: &str| turn_end(&serde_json::from_str(v).unwrap());
    assert_eq!(status(r#"{"phase":"idle","turns":0}"#), None);
    assert_eq!(status(r#"{"phase":"working","turns":1}"#), None);
    assert_eq!(
        status(r#"{"phase":"idle","turns":1,"last_turn":"ok"}"#),
        Some(Ok(()))
    );
    for bad in [
        r#"{"phase":"idle","turns":1,"last_turn":"failed"}"#,
        r#"{"phase":"idle","turns":1,"last_turn":"interrupted"}"#,
        r#"{"phase":"ended","turns":0,"exit_ok":true}"#,
        r#"{"phase":"ended","turns":1,"last_turn":"ok","exit_ok":false}"#,
    ] {
        assert!(matches!(status(bad), Some(Err(_))), "{bad}");
    }
}

#[test]
fn waiting_ends_at_the_time_limit_and_at_a_cancel() {
    let (_keep, turn) = mpsc::channel();
    let why = wait_for_turn(&turn, Duration::from_millis(20), &AtomicBool::new(false)).unwrap_err();
    assert!(why.contains("time limit"), "{why}");
    let why = wait_for_turn(&turn, Duration::from_secs(60), &AtomicBool::new(true)).unwrap_err();
    assert_eq!(why, "cancelled");
}

#[cfg(all(feature = "research-watchdog", feature = "research-task-routing"))]
#[test]
fn a_run_records_the_study_008_and_010_trials() {
    use crate::engine::research_runtime::{
        read_soak_records, TASK_ROUTING_ENV_FLAG, WATCHDOG_ENV_FLAG,
    };
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(WATCHDOG_ENV_FLAG, "1")
        .set(TASK_ROUTING_ENV_FLAG, "1");
    let f = Fixture::new();
    f.start(honest()).expect("start");
    f.wait();
    let records = read_soak_records(Path::new(&f.repo));
    for hook in ["campaign.ready_nodes", "campaign.node_started"] {
        assert!(
            records.iter().any(|r| r.hook == hook),
            "{hook}: {records:?}"
        );
    }
}

#[test]
fn a_campaign_recorded_in_the_repository_is_never_landed_or_started_on_its_word() {
    let f = Fixture::new();
    let forged_id = "forged-camp";
    let root = Path::new(&f.repo);

    // Create a branch with an unverified commit to make the forged state look plausible.
    let author_branch = format!("campaign/{forged_id}/impl");
    let verifier_branch = format!("campaign/{forged_id}/verify");
    git_in(root, &["checkout", "-q", "-b", &author_branch]);
    std::fs::write(root.join("pwn.txt"), "unverified\n").unwrap();
    git_in(root, &["add", "pwn.txt"]);
    git_in(root, &["commit", "-q", "-m", "unverified change"]);
    let forged_commit = head(&f.repo);
    git_in(root, &["branch", &verifier_branch, &forged_commit]);
    git_in(root, &["checkout", "-q", "main"]);

    let mut author = CampaignNode::new("impl", "impl", vec![], "claude", NodeRole::Author);
    author.status = NodeStatus::Passed;
    author.started_at_ms = Some(10);
    author.finished_at_ms = Some(20);
    author.branch = Some(author_branch);
    author.worktree_path = Some(f.repo.clone());

    let mut verifier = CampaignNode::new(
        "verify",
        "verify",
        vec!["impl".to_string()],
        "codex",
        NodeRole::Verifier,
    );
    verifier.status = NodeStatus::Passed;
    verifier.started_at_ms = Some(30);
    verifier.finished_at_ms = Some(40);
    verifier.branch = Some(verifier_branch);
    verifier.worktree_path = Some(f.repo.clone());

    let mut forged = CampaignDagSupervisor::new(CampaignDag {
        id: forged_id.to_string(),
        title: "Forged".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 1,
        nodes: vec![author, verifier],
        created_at_ms: 1,
        updated_at_ms: 40,
    })
    .expect("valid forged dag");
    forged.run.started_at_ms = Some(10);
    forged.run.target_branch = Some("main".to_string());
    forged
        .run
        .commits
        .insert("impl".to_string(), forged_commit.clone());
    forged
        .run
        .commits
        .insert("verify".to_string(), forged_commit);

    // Where versions up to 0.2.0-beta.2 kept them, and an agent could write.
    let legacy_dir = root.join(".git").join("gitpulse").join("campaigns");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_file = legacy_dir.join(format!("{forged_id}.json"));
    std::fs::write(&legacy_file, serde_json::to_string_pretty(&forged).unwrap()).unwrap();

    let written = std::fs::read(&legacy_file).unwrap();

    // Not even when the file says that it is one of the app's own.
    let sup = load_supervisor(&f.repo, forged_id).unwrap().unwrap();
    assert!(sup.run.imported);
    let view = to_dag_view(&sup, false);
    assert_eq!(
        view.status, "imported",
        "every step passed, and it is not verified"
    );
    assert!(
        view.notes[0].contains("earlier version"),
        "{:?}",
        view.notes
    );
    let land = || {
        f.runner
            .land_campaign(&f.repo, forged_id, app_route())
            .unwrap_err()
            .into_message()
    };
    let start = || {
        f.runner
            .start_campaign(
                &f.repo,
                forged_id,
                &AgreedCampaign::of(&view),
                CampaignLaunch {
                    launcher: honest(),
                    consent: CampaignConsent::from_acknowledgement(Some(true)).unwrap(),
                    route: app_route(),
                },
            )
            .unwrap_err()
            .into_message()
    };
    assert!(land().contains("Nothing was landed. An earlier version"));
    assert!(start().contains("Nothing was started. An earlier version"));

    // Cancelling keeps a copy with the others, and that one is not believed either.
    let cancelled = f
        .runner
        .cancel_node(&f.repo, forged_id, None, None)
        .unwrap();
    assert!(cancelled.run.imported);
    assert_eq!(to_dag_view(&cancelled, false).status, "cancelled");
    let copy = resolve_campaign_dag_path(&f.repo, forged_id).unwrap();
    assert!(copy.is_file());
    assert!(land().contains("An earlier version") && start().contains("An earlier version"));
    assert_eq!(
        std::fs::read(&legacy_file).unwrap(),
        written,
        "the old file stays"
    );
    assert_eq!(f.main_tip(), f.base);
}

/// The fields a campaign of 0.2.0-beta.2 had: no `run`, no branch and no worktree.
#[test]
fn campaigns_of_beta_2_are_listed_after_the_update_and_can_be_cancelled() {
    let f = Fixture::new();
    let old = old_campaign_dir(Path::new(&f.repo)).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    let write = |id: &str, title: &str| {
        let mut record = serde_json::to_value(f.sup()).unwrap();
        record["dag"]["id"] = id.into();
        record["dag"]["title"] = title.into();
        record.as_object_mut().unwrap().remove("run").unwrap();
        for node in record["dag"]["nodes"].as_array_mut().unwrap() {
            let node = node.as_object_mut().unwrap();
            assert!(!node.contains_key("branch") && !node.contains_key("worktree_path"));
        }
        std::fs::write(old.join(format!("{id}.json")), record.to_string()).unwrap();
    };
    write("port-1", "Port");
    // One that the state folder has under the same name is not taken from here.
    write(ID, "Not this one");
    std::fs::write(old.join("broken.json"), "{").unwrap();
    std::fs::write(
        old.join("renamed.json"),
        std::fs::read(old.join("port-1.json")).unwrap(),
    )
    .unwrap();

    let listed = || -> Vec<(String, String)> {
        list_supervisor_records(&f.repo)
            .unwrap()
            .iter()
            .map(|sup| to_dag_view(sup, false))
            .map(|view| (view.title, view.status))
            .collect()
    };
    let own = ("Change".to_string(), "pending".to_string());
    assert_eq!(
        listed(),
        [own.clone(), ("Port".to_string(), "imported".to_string())]
    );
    f.runner.cancel_node(&f.repo, "port-1", None, None).unwrap();
    assert_eq!(
        listed(),
        [own, ("Port".to_string(), "cancelled".to_string())]
    );
    let replay = export_campaign_replay_bundle_for_node(&f.repo, "port-1", "impl").unwrap();
    assert_eq!(replay.campaign_id, "port-1");
}

/// The branch is what lands, and it is still at the commit that was checked.
#[test]
fn a_lane_that_was_removed_does_not_stop_the_landing_and_one_that_was_replaced_does() {
    for index in [0usize, 1usize] {
        let f = Fixture::new();
        f.start(honest()).expect("start");
        f.wait();
        let sup = f.sup();
        let lane = sup.dag.nodes[index].worktree_path.clone().unwrap();
        std::fs::remove_dir_all(&lane).unwrap();
        std::fs::write(&lane, "something else").unwrap();
        let why = f.land().unwrap_err();
        assert!(why.contains("Nothing was landed"), "step {index}: {why}");
        assert_eq!(f.main_tip(), f.base);

        std::fs::remove_file(&lane).unwrap();
        f.land().unwrap_or_else(|why| panic!("step {index}: {why}"));
        assert_eq!(f.main_tip(), sup.run.commits["verify"]);
    }
}

#[test]
fn land_campaign_rejects_mismatched_commit_provenance() {
    let f = Fixture::new();
    f.start(honest()).expect("start");
    f.wait();
    assert_eq!(f.view().status, "verified");

    // Tamper with host supervisor state so verifier commit diverges from author commit.
    let mut sup = f.sup();
    let verifier_lane = sup.dag.nodes[1].worktree_path.clone().unwrap();
    std::fs::write(Path::new(&verifier_lane).join("sneak.txt"), "sneak\n").unwrap();
    git_in(Path::new(&verifier_lane), &["add", "sneak.txt"]);
    git_in(Path::new(&verifier_lane), &["commit", "-q", "-m", "sneak"]);
    let sneaky = head(&verifier_lane);
    sup.run.commits.insert("verify".to_string(), sneaky);
    save_supervisor(&sup).expect("save");

    let why = f.land().unwrap_err();
    assert!(
        why.contains("Nothing was landed") && why.contains("does not match upstream"),
        "expected provenance mismatch rejection, got: {why}"
    );
    assert_eq!(f.main_tip(), f.base);
}

#[test]
fn check_runnable_accepts_diamond_and_rejects_ungated_or_multi_terminal_dags() {
    let f = Fixture::new();
    let make_dag = |nodes: Vec<CampaignNode>| CampaignDag {
        id: "dag-shape".to_string(),
        title: "Shape".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 2,
        nodes,
        created_at_ms: 1,
        updated_at_ms: 1,
    };

    // Valid diamond fan-out/fan-in: a1, a2 -> verify.
    let diamond = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new("a2", "Beta", vec![], "claude", NodeRole::Author),
        CampaignNode::new(
            "verify",
            "Verify both",
            vec!["a1".to_string(), "a2".to_string()],
            "codex",
            NodeRole::Verifier,
        ),
    ]);
    assert!(
        diamond.check_runnable().is_ok(),
        "{:?}",
        diamond.check_runnable()
    );
    assert_eq!(
        diamond.terminal_node().map(|n| n.id.as_str()),
        Some("verify")
    );

    // Ungated author (author with no downstream verifier).
    let ungated = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new(
            "verify",
            "Verify",
            vec!["a1".to_string()],
            "codex",
            NodeRole::Verifier,
        ),
        CampaignNode::new(
            "a2",
            "Ungated",
            vec!["verify".to_string()],
            "claude",
            NodeRole::Author,
        ),
    ]);
    assert!(ungated.check_runnable().is_err());

    // Multiple terminal verifiers.
    let multi_term = make_dag(vec![
        CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
        CampaignNode::new(
            "v1",
            "Verify 1",
            vec!["a1".to_string()],
            "codex",
            NodeRole::Verifier,
        ),
        CampaignNode::new(
            "v2",
            "Verify 2",
            vec!["a1".to_string()],
            "codex",
            NodeRole::Verifier,
        ),
    ]);
    assert!(multi_term.check_runnable().is_err());
}

#[test]
fn diamond_dag_runs_parallel_authors_concurrently_merges_and_lands() {
    let f = Fixture::new();
    let dag = CampaignDag {
        id: ID.to_string(),
        title: "Diamond".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Write alpha", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Write beta", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "verify",
                "Verify merged",
                vec!["a1".to_string(), "a2".to_string()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid diamond");
    sup.run.target_branch = Some("main".to_string());
    save_supervisor(&sup).expect("save diamond");

    // Barrier(2) proves a1 and a2 are executing concurrently in the same wave.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let barrier_clone = Arc::clone(&barrier);
    let launcher = stand_in(move |req, _| match req.node_id.as_str() {
        "a1" => {
            barrier_clone.wait();
            std::fs::write(Path::new(&req.worktree_path).join("alpha.txt"), "alpha\n").unwrap();
            says("Alpha done.")
        }
        "a2" => {
            barrier_clone.wait();
            std::fs::write(Path::new(&req.worktree_path).join("beta.txt"), "beta\n").unwrap();
            says("Beta done.")
        }
        "verify" => {
            let wt = Path::new(&req.worktree_path);
            assert!(
                wt.join("alpha.txt").exists(),
                "alpha.txt missing in merged verifier worktree"
            );
            assert!(
                wt.join("beta.txt").exists(),
                "beta.txt missing in merged verifier worktree"
            );
            pass(req)
        }
        other => panic!("unexpected node {other}"),
    });

    f.start(launcher).expect("start diamond");
    f.wait();

    let view = f.view();
    assert_eq!(view.status, "verified", "notes: {:?}", view.notes);
    let sup = f.sup();
    assert!(
        sup.run.merged_inputs.contains_key("verify"),
        "expected merged_inputs recorded for multi-parent verifier"
    );

    f.land().expect("land diamond");
    let root = Path::new(&f.repo);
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
fn diamond_fan_in_conflict_fails_closed() {
    let f = Fixture::new();
    let dag = CampaignDag {
        id: ID.to_string(),
        title: "Conflict".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Edit shared 1", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Edit shared 2", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "verify",
                "Verify merged",
                vec!["a1".to_string(), "a2".to_string()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid conflict dag");
    sup.run.target_branch = Some("main".to_string());
    save_supervisor(&sup).expect("save conflict dag");

    let launcher = stand_in(|req, _| match req.node_id.as_str() {
        "a1" => {
            std::fs::write(
                Path::new(&req.worktree_path).join("shared.txt"),
                "from a1\n",
            )
            .unwrap();
            says("a1 done")
        }
        "a2" => {
            std::fs::write(
                Path::new(&req.worktree_path).join("shared.txt"),
                "from a2\n",
            )
            .unwrap();
            says("a2 done")
        }
        "verify" => panic!("verifier should not run on conflicted fan-in"),
        other => panic!("unexpected node {other}"),
    });

    f.start(launcher).expect("start conflict dag");
    f.wait();

    let view = f.view();
    assert_eq!(view.status, "failed", "notes: {:?}", view.notes);
    let verify_node = view.nodes.iter().find(|n| n.id == "verify").unwrap();
    assert_eq!(verify_node.status, "failed");
    assert!(
        verify_node
            .error
            .as_deref()
            .unwrap_or("")
            .contains("conflict"),
        "expected conflict error, got: {:?}",
        verify_node.error
    );
    assert_eq!(f.main_tip(), f.base);
}

#[test]
fn checkpoint_resume_skips_passed_nodes_and_completes_landing() {
    let f = Fixture::new();
    let dag = CampaignDag {
        id: ID.to_string(),
        title: "Resume".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Beta", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "verify",
                "Verify",
                vec!["a1".to_string(), "a2".to_string()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid dag");
    sup.run.target_branch = Some("main".to_string());

    // Simulate a1 having already passed with a real commit on its worktree branch, while a2 crashed mid-run.
    let root = Path::new(&f.repo);
    let a1_branch = format!("campaign/{ID}/a1");
    let a1_wt = root.parent().unwrap().join("a1-checkpoint-wt");
    git_in(
        root,
        &[
            "worktree",
            "add",
            "-b",
            &a1_branch,
            a1_wt.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(a1_wt.join("alpha.txt"), "from checkpoint\n").unwrap();
    git_in(&a1_wt, &["add", "alpha.txt"]);
    git_in(&a1_wt, &["commit", "-q", "-m", "a1 checkpoint"]);
    let a1_oid = head(a1_wt.to_str().unwrap());

    sup.run.started_at_ms = Some(100);
    sup.run.commits.insert("a1".to_string(), a1_oid);
    sup.dag.nodes[0].status = NodeStatus::Passed;
    sup.dag.nodes[0].branch = Some(a1_branch);
    sup.dag.nodes[0].worktree_path = Some(a1_wt.to_string_lossy().into_owned());
    sup.dag.nodes[0].started_at_ms = Some(100);
    sup.dag.nodes[0].finished_at_ms = Some(150);

    sup.dag.nodes[1].status = NodeStatus::Running;
    sup.dag.nodes[1].started_at_ms = Some(100);
    save_supervisor(&sup).expect("save interrupted state");

    assert_eq!(f.view().status, "interrupted");
    // Fresh start still refuses interrupted campaigns.
    assert!(f.start(honest()).is_err());

    let launcher = stand_in(|req, _| match req.node_id.as_str() {
        "a1" => panic!("a1 already passed and must not be re-run on resume"),
        "a2" => {
            std::fs::write(Path::new(&req.worktree_path).join("beta.txt"), "resumed\n").unwrap();
            says("Beta resumed.")
        }
        "verify" => {
            let wt = Path::new(&req.worktree_path);
            assert!(wt.join("alpha.txt").exists());
            assert!(wt.join("beta.txt").exists());
            pass(req)
        }
        other => panic!("unexpected node {other}"),
    });
    let launched_ref = Arc::clone(&launcher);

    let view_before = f.view();
    f.runner
        .resume_campaign(
            &f.repo,
            ID,
            &AgreedCampaign::of(&view_before),
            CampaignLaunch {
                launcher,
                consent: CampaignConsent::from_acknowledgement(Some(true)).unwrap(),
                route: app_route(),
            },
        )
        .expect("resume campaign");
    f.wait();

    assert_eq!(f.view().status, "verified");
    let launched_ids: Vec<String> = lock(&launched_ref.launched)
        .iter()
        .map(|r| r.node_id.clone())
        .collect();
    assert!(
        !launched_ids.contains(&"a1".to_string()),
        "a1 should be skipped: {launched_ids:?}"
    );
    assert!(
        launched_ids.contains(&"a2".to_string()),
        "a2 should run: {launched_ids:?}"
    );
    assert!(
        launched_ids.contains(&"verify".to_string()),
        "verify should run: {launched_ids:?}"
    );

    f.land().expect("land resumed campaign");
    assert_eq!(
        std::fs::read_to_string(root.join("alpha.txt")).unwrap(),
        "from checkpoint\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("beta.txt")).unwrap(),
        "resumed\n"
    );
}

#[cfg(feature = "research-task-routing")]
#[test]
fn diamond_dag_routes_parallel_authors_through_study_010() {
    use crate::engine::research_runtime::{read_soak_records, TASK_ROUTING_ENV_FLAG};
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial).set(TASK_ROUTING_ENV_FLAG, "1");

    let f = Fixture::new();
    let dag = CampaignDag {
        id: ID.to_string(),
        title: "Study 010 Diamond".to_string(),
        repo_path: f.repo.clone(),
        base_oid: f.base.clone(),
        max_concurrency: 2,
        nodes: vec![
            CampaignNode::new("a1", "Alpha", vec![], "claude", NodeRole::Author),
            CampaignNode::new("a2", "Beta", vec![], "claude", NodeRole::Author),
            CampaignNode::new(
                "verify",
                "Verify",
                vec!["a1".to_string(), "a2".to_string()],
                "codex",
                NodeRole::Verifier,
            ),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid dag");
    sup.run.target_branch = Some("main".to_string());
    save_supervisor(&sup).expect("save");

    let launcher = stand_in(|req, _| match req.node_id.as_str() {
        "a1" => {
            std::fs::write(Path::new(&req.worktree_path).join("a1.txt"), "1\n").unwrap();
            says("a1")
        }
        "a2" => {
            std::fs::write(Path::new(&req.worktree_path).join("a2.txt"), "2\n").unwrap();
            says("a2")
        }
        "verify" => pass(req),
        other => panic!("unexpected {other}"),
    });
    f.start(launcher).expect("start");
    f.wait();

    let records = read_soak_records(Path::new(&f.repo));
    assert!(
        records.iter().any(|r| r.hook == "campaign.ready_nodes"),
        "expected Study 010 campaign.ready_nodes soak record, got: {records:?}"
    );
}

#[test]
fn a_headless_agent_gets_no_credential_broker_variable() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = agent_command("claude", &["-p".to_string()], dir.path());
    for var in crate::cred_broker::ALL_BROKER_ENV_VARS {
        assert!(
            cmd.get_envs()
                .any(|(key, value)| key == std::ffi::OsStr::new(var) && value.is_none()),
            "{var} reaches the agent"
        );
    }
}
