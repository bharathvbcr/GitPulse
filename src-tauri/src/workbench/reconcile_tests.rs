// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{judge, manvi_owner, native_owner, sweep, sweep_pages, Verdict};
use crate::engine::git_cli::{git_global, git_text};
#[cfg(unix)]
use crate::harness::host_route::app_route_for_tests;
use crate::harness::GateArgv;
#[cfg(unix)]
use crate::procguard::LockedSpawn;
#[cfg(unix)]
use crate::workbench::process_birth;
use crate::workbench::process_birth::Liveness;
use crate::workbench::{query, Inner, WorkbenchState};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn run(state: &str, owner: &str, process: Option<(u32, &str)>) -> Value {
    let mut run = json!({"id":"run","state":state,"owner_id":owner});
    if let Some((pid, birth)) = process {
        run["process_id"] = json!(pid);
        run["process_start"] = json!(birth);
    }
    run
}

/// Panic if consulted: the branch under test must not need this answer.
fn no_child(_: u32, _: &str) -> Liveness {
    panic!("the agent process must not be consulted here")
}
fn no_owner(_: u32, _: u128) -> Liveness {
    panic!("the launching host must not be consulted here")
}

#[test]
fn owner_ids_parse_only_in_the_exact_native_shape() {
    assert_eq!(native_owner("native-42-1700-3"), Some((42, 1700)));
    for bad in [
        "native-0-1-1",
        "native-42-1700",
        "native-42-1700-3-4",
        "native--1700-3",
        "native-x-1700-3",
        "manvi-42-1700-3",
        "",
    ] {
        assert_eq!(native_owner(bad), None, "{bad}");
    }
}

#[test]
fn a_recorded_process_decides_alone_and_only_gone_releases() {
    let other = format!("native-{}-1-1", std::process::id().wrapping_add(1));
    let held = run("running", &other, Some((77, "birth")));
    let verdict = |child: Liveness| judge(&held, Some(false), move |_, _| child.clone(), no_owner);
    assert!(matches!(verdict(Liveness::Gone), Verdict::Release(r) if r.contains("77")));
    assert!(
        matches!(verdict(Liveness::Alive), Verdict::Keep(r) if r.contains("still running as pid 77"))
    );
    assert!(
        matches!(verdict(Liveness::Unknown("EPERM".into())), Verdict::Keep(r) if r.contains("Could not check") && r.contains("EPERM"))
    );
    // The same rule for a managed attempt, whose owner nothing here can parse.
    let managed = run("unresolved", "manvi-session", Some((78, "birth")));
    assert!(matches!(
        judge(&managed, Some(false), |_, _| Liveness::Gone, no_owner),
        Verdict::Release(_)
    ));
}

#[test]
fn without_a_process_only_a_provably_gone_owner_releases() {
    let pid = std::process::id().wrapping_add(1);
    let owner = format!("native-{pid}-5-1");
    let held = run("starting", &owner, None);
    let decide = |owner: Liveness| judge(&held, Some(false), no_child, move |_, _| owner.clone());
    assert!(matches!(decide(Liveness::Gone), Verdict::Release(_)));
    assert!(
        matches!(decide(Liveness::Alive), Verdict::Keep(r) if r.contains("Another running Waylode"))
    );
    assert!(matches!(
        decide(Liveness::Unknown("denied".into())),
        Verdict::Keep(_)
    ));
    // Nothing to judge for a host this code cannot read.
    assert!(matches!(
        judge(
            &run("starting", "manvi-session", None),
            Some(false),
            no_child,
            no_owner
        ),
        Verdict::Keep(_)
    ));
}

#[test]
fn this_process_releases_its_own_final_unresolved_but_never_a_launch_in_flight() {
    let owner = format!("native-{}-5-1", std::process::id());
    let alive = |_, _| Liveness::Alive;
    assert!(matches!(
        judge(
            &run("unresolved", &owner, None),
            Some(false),
            no_child,
            alive
        ),
        Verdict::Release(_)
    ));
    assert!(matches!(
        judge(&run("starting", &owner, None), Some(false), no_child, alive),
        Verdict::Keep(r) if r.contains("still starting")
    ));
}

#[test]
fn a_terminal_this_process_still_holds_is_never_reconciled() {
    for state in ["starting", "running", "unresolved"] {
        assert!(matches!(
            judge(&run(state, "native-1-1-1", Some((1, "b"))), Some(true), no_child, no_owner),
            Verdict::Keep(r) if r.contains("still holds")
        ));
    }
    // Without the registry, this process's own runs are left alone too.
    let own = format!("native-{}-5-1", std::process::id());
    assert!(matches!(
        judge(
            &run("running", &own, Some((1, "b"))),
            None,
            no_child,
            no_owner
        ),
        Verdict::Keep(_)
    ));
}

#[test]
fn states_that_do_not_hold_a_checkout_are_left_as_they_are() {
    for state in ["prepared", "exited", "failed", "cancelled", ""] {
        assert!(matches!(
            judge(
                &run(state, "native-1-1-1", Some((1, "b"))),
                Some(false),
                no_child,
                no_owner
            ),
            Verdict::Keep(_)
        ));
    }
}

/// Spec 004 T-30. A run a remote runner owns (`runner-{runner_id}-{session}`)
/// records no local process, and nothing in this host can see its tmux. Today
/// the owner parses as neither a native nor a Manvi owner, so it must be kept
/// at any age; an older build that released it would free a live remote task.
/// The control proves the harness can see a release: the same run with a
/// recorded process that is gone does release.
#[test]
fn reconcile_keeps_a_runner_owned_run_without_evidence() {
    use super::judge_at;
    let claimed: u64 = 1_800_000_000;
    let owner = "runner-r-1234567890ab-0123456789abcdef";
    let far_past_any_grace = claimed + 30 * 24 * 3600;
    let held = |state: &str| {
        json!({"id":"run","kind":"external_terminal","state":state,
               "owner_id":owner,"claimed_at":claimed})
    };
    for state in ["starting", "running"] {
        for tracked in [Some(false), None] {
            // `no_child` and `no_owner` panic if consulted: there is no
            // process to ask about and no local owner to probe.
            let verdict = judge_at(
                &held(state),
                tracked,
                no_child,
                no_owner,
                far_past_any_grace,
            );
            assert!(
                matches!(verdict, Verdict::Keep(_)),
                "{state} {tracked:?}: {verdict:?}"
            );
        }
    }

    // Negative control: the same run with a recorded process that is gone is
    // released, so the Keep above is a decision and not a harness blind spot.
    for tracked in [Some(false), None] {
        let mut recorded = held("running");
        recorded["process_id"] = json!(4242);
        recorded["process_start"] = json!("birth");
        let verdict = judge_at(
            &recorded,
            tracked,
            |_, _| Liveness::Gone,
            no_owner,
            far_past_any_grace,
        );
        assert!(
            matches!(&verdict, Verdict::Release(r) if r.contains("4242")),
            "{tracked:?}: {verdict:?}"
        );
    }
}

// --- Against the real store and real processes -------------------------------

fn host(path: &Path) -> WorkbenchState {
    WorkbenchState(Arc::new(Inner {
        path: Some(path.into()),
        ..Inner::default()
    }))
}

fn repo(root: &Path) {
    git_global(&["init", root.to_str().unwrap()]).unwrap();
    crate::test_support::trust_repo(root);
    git_text(
        root,
        &[
            "-c",
            "user.name=Workbench Test",
            "-c",
            "user.email=workbench@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
}

fn seed(state: &WorkbenchState, root: &Path) {
    state
        .register(root.to_str().unwrap(), "repo", "register")
        .unwrap();
    state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Ship it","description":"Exact saved instructions","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
}

fn prepare(
    state: &WorkbenchState,
    root: &Path,
    id: &str,
) -> Result<Value, crate::workbench::WorkbenchError> {
    state.request(
        "runs.prepare_terminal",
        &json!({"id":id,"request_id":format!("prepare-{id}"),"task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string(),
    )
}

/// What a crashed host leaves: claimed and started under an owner whose
/// process is `owner`, recording `child` as the agent.
#[cfg(unix)]
fn strand(state: &WorkbenchState, id: &str, owner: &str, child: Option<(u32, String)>) {
    let store = |method: &str, input: Value| {
        state
            .with_store(|store| query(store, method, &input.to_string()))
            .unwrap()
    };
    store(
        "runs.claim",
        json!({"id":id,"request_id":format!("claim-{id}"),"expected_revision":1,"owner_id":owner,"session_id":format!("session-{id}")}),
    );
    if let Some((pid, birth)) = child {
        store(
            "runs.started",
            json!({"id":id,"request_id":format!("started-{id}"),"expected_revision":2,"owner_id":owner,"session_id":format!("session-{id}"),"process_id":pid,"process_start":birth}),
        );
    }
}

/// A process that has started and been reaped: its PID names nothing now
/// (or something born after it), which is exactly a crashed agent.
///
/// The `cfg(test)` here and on the test below repeats the gated declaration
/// of this whole file in `reconcile.rs`, and is kept because
/// `tests/spawn_seam.rs` classifies source by the attributes it can see in
/// the file: without it, these fixture processes read as production code
/// spawning outside the gated seam.
#[cfg(test)]
#[cfg(unix)]
fn reaped() -> (u32, String) {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    let pid = child.id();
    let birth = process_birth::read(pid).unwrap();
    drop(child.stdin.take());
    child.wait().unwrap();
    (pid, birth)
}

#[cfg(unix)]
#[test]
fn a_crashed_session_no_longer_blocks_its_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    prepare(&state, &root, "crashed").unwrap();
    let (dead, birth) = reaped();
    // Owner and agent both gone, as after a force-quit.
    strand(
        &state,
        "crashed",
        &format!("native-{dead}-1-1"),
        Some((dead, birth)),
    );
    // Before this change the next launch failed forever. Now the preparation
    // itself finds the stranded attempt, releases it and goes ahead.
    let next = prepare(&state, &root, "next").unwrap();
    assert_eq!(next["item"]["state"], "prepared");
    let old = state.request("runs.get", r#"{"id":"crashed"}"#).unwrap();
    assert_eq!(old["item"]["state"], "exited");
    assert_eq!(old["item"]["outcome_uncertain"], true);
    assert!(old["item"]["exit_code"].is_null());
    assert!(old["item"]["reason"]
        .as_str()
        .unwrap()
        .starts_with("Reconciled: agent process"));
    // And the person is told: the release raises the inbox notice.
    let inbox = state
        .request("attention.list", r#"{"filter":"all"}"#)
        .unwrap();
    assert!(inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["target_id"] == "crashed" && a["kind"] == "run_unresolved"));
}

#[cfg(test)]
#[cfg(unix)]
#[test]
fn a_live_agent_keeps_its_checkout_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    prepare(&state, &root, "live").unwrap();
    let mut agent = std::process::Command::new("sh")
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    let pid = agent.id();
    let birth = process_birth::read(pid).unwrap();
    let (gone_owner, _) = reaped();
    strand(
        &state,
        "live",
        &format!("native-{gone_owner}-1-1"),
        Some((pid, birth)),
    );
    let refused = prepare(&state, &root, "second").unwrap_err();
    assert_eq!(refused.code, "checkout_busy");
    let answer = state.request("runs.release", r#"{"id":"live"}"#).unwrap();
    assert_eq!(answer["released"], false);
    assert!(answer["reason"]
        .as_str()
        .unwrap()
        .contains(&format!("pid {pid}")));
    assert_eq!(
        state.request("runs.get", r#"{"id":"live"}"#).unwrap()["item"]["state"],
        "running"
    );
    drop(agent.stdin.take());
    agent.wait().unwrap();
    // The moment it is gone, the explicit action releases it.
    let answer = state.request("runs.release", r#"{"id":"live"}"#).unwrap();
    assert_eq!(answer["released"], true);
    assert_eq!(answer["item"]["state"], "exited");
    prepare(&state, &root, "second").unwrap();
}

/// A worktree a task run is still working in is neither merged away nor
/// removed under it; both used to go ahead without looking. Once the agent
/// is provably gone, removal is allowed again.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn a_worktree_with_a_live_run_in_it_is_not_torn_down() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let lane = dir.path().join("lane");
    git_text(
        &root,
        &["worktree", "add", "-b", "feature", lane.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&lane);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    prepare(&state, &lane, "busy").unwrap();
    let mut agent = std::process::Command::new("sh")
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    let pid = agent.id();
    let birth = process_birth::read(pid).unwrap();
    let (gone_owner, _) = reaped();
    strand(
        &state,
        "busy",
        &format!("native-{gone_owner}-1-1"),
        Some((pid, birth)),
    );
    let (repo_path, lane_path) = (root.to_str().unwrap(), lane.to_str().unwrap());
    let gate = |repo: &str, argv: &GateArgv<'_>| app_route_for_tests().guard(repo, argv);
    let removal =
        crate::commands::remove_worktree_guarded(&state, repo_path, lane_path, true, &gate)
            .expect_err("a worktree was removed under a running agent")
            .into_message();
    let merge = crate::commands::merge_teardown_guarded(
        &state, repo_path, lane_path, None, false, None, false, None, &gate,
    )
    .expect_err("a worktree was merged away under a running agent")
    .to_string();
    for refusal in [&removal, &merge] {
        assert!(
            refusal.contains("still working in this worktree")
                && refusal.contains("busy")
                && refusal.contains("Ship it")
                && refusal.contains(&format!("pid {pid}")),
            "{refusal}"
        );
    }
    assert!(lane.is_dir());
    assert!(git_text(&root, &["rev-parse", "--verify", "refs/heads/feature"]).is_ok());
    drop(agent.stdin.take());
    agent.wait().unwrap();
    crate::commands::remove_worktree_guarded(&state, repo_path, lane_path, true, &gate).unwrap();
    assert!(!lane.exists());
}

/// The worktree made for an attempt is found by its card in one place only, so
/// it is not moved. Any other goes with a note, unless an attempt is about to
/// start in it.
#[cfg(all(unix, feature = "gui"))]
#[test]
fn a_worktree_made_for_an_attempt_is_not_moved() {
    use crate::workbench::AttemptsIn;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    let repo_path = root.to_str().unwrap();
    let made = crate::workbench::agent_worktree::provision(
        repo_path,
        "feedbead1",
        "Ship it",
        false,
        app_route_for_tests(),
    )
    .unwrap();
    crate::test_support::trust_repo(Path::new(&made.path));
    prepare(&state, Path::new(&made.path), "feedbead1").unwrap();
    let plain = dir.path().join("plain");
    git_text(
        &root,
        &["worktree", "add", "-b", "feature", plain.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&plain);
    let plain_path = plain.to_str().unwrap();
    assert_eq!(state.attempts_in(plain_path), Ok(AttemptsIn::None));
    prepare(&state, &plain, "guest").unwrap();
    assert_eq!(
        state.attempts_in(&made.path),
        Ok(AttemptsIn::MadeFor("Ship it".to_owned()))
    );
    assert_eq!(state.attempts_in(plain_path), Ok(AttemptsIn::Ran(1)));

    let tabs = crate::terminal::session_ledger::SessionLedger::in_memory();
    let to = dir.path().join("elsewhere");
    let gate = |_: &str, _: &GateArgv<'_>| -> Result<crate::harness::PolicyVerdict, String> {
        panic!("asked the gate")
    };
    for (from, why) in [
        (
            made.path.as_str(),
            "made for an attempt at the task \"Ship it\"",
        ),
        (plain_path, "is prepared to start"),
    ] {
        let refused = crate::commands::move_worktree_guarded(
            &state,
            &tabs,
            repo_path,
            from,
            to.to_str().unwrap(),
            &gate,
        )
        .expect_err(why)
        .into_message();
        assert!(refused.contains(why), "{refused}");
        assert!(Path::new(from).is_dir() && !to.exists());
    }
}

/// Worktree teardown asks the same question the cleaner does: a process that
/// names the worktree in its arguments (a build run from elsewhere with
/// `--target-dir` inside it) has nothing "working in" it by cwd, and still
/// keeps it from being removed. Before, only the working directory was read.
#[cfg(unix)]
#[test]
fn a_process_naming_the_worktree_in_an_argument_refuses_teardown() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let lane = dir.path().join("lane");
    git_text(
        &root,
        &["worktree", "add", "-b", "feature", lane.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&lane);
    let state = host(&dir.path().join("profile.sqlite"));
    let lane_path = crate::engine::process::canonicalize_plain(&lane).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("read line")
        .arg("builder")
        .arg(format!("--target-dir={}/target", lane_path.display()))
        .current_dir(elsewhere.path())
        .stdin(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    let pid = child.id();
    let seen = crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
        crate::sysload::procscan::processes_using(&lane_path)
            .is_ok_and(|pids| pids.contains(&i32::try_from(pid).unwrap()))
    });
    let refused = state.refuse_if_in_use(lane_path.to_str().unwrap());
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
    assert!(seen, "the child never showed in the process table");
    let message = refused.expect_err("a process names the worktree");
    assert!(
        message.contains("still using this worktree") && message.contains(&format!("pid {pid}")),
        "{message}"
    );
}

fn allow_merge(_repo: &str, _argv: &GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, String> {
    use crate::harness::{PolicyStatus, PolicyVerdict};
    Ok(PolicyVerdict {
        status: PolicyStatus::Allowed,
        checked: true,
        target: String::new(),
        rule: String::new(),
        severity: String::new(),
        reason: String::new(),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: String::new(),
        detail_code: String::new(),
        ticket_id: String::new(),
        key_id: String::new(),
    })
}

/// A repository, a `feature-x` lane with `feature.txt`, and that lane's tip.
/// The profile database sits beside the repository so the checkout stays clean.
fn lane_fixture(
    diverge: bool,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    String,
) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_global(&["init", "-b", "main", repo.to_str().unwrap()]).unwrap();
    crate::test_support::trust_repo(&repo);
    git_text(&repo, &["config", "user.email", "test@gitpulse.local"]).unwrap();
    git_text(&repo, &["config", "user.name", "GitPulse Tester"]).unwrap();
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git_text(&repo, &["add", "README.md"]).unwrap();
    git_text(&repo, &["commit", "-m", "initial"]).unwrap();
    let lane = dir.path().join("lane");
    crate::engine::worktree::add_worktree_extended(
        repo.to_str().unwrap(),
        lane.to_str().unwrap(),
        Some("feature-x"),
        None,
        false,
        false,
        false,
    )
    .unwrap();
    crate::test_support::trust_repo(&lane);
    std::fs::write(lane.join("feature.txt"), "lane\n").unwrap();
    git_text(&lane, &["add", "feature.txt"]).unwrap();
    git_text(&lane, &["commit", "-m", "feature"]).unwrap();
    if diverge {
        std::fs::write(repo.join("main-only.txt"), "main\n").unwrap();
        git_text(&repo, &["add", "main-only.txt"]).unwrap();
        git_text(&repo, &["commit", "-m", "main moves"]).unwrap();
    }
    let tip = git_text(&lane, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    (dir, repo, lane, tip)
}

/// Where no process table can be read (`procscan::SCAN_SUPPORTED` false), a teardown is refused before
/// it merges or removes anything: a worktree whose use cannot be checked is
/// left alone, by design.
fn assert_refused_unchecked(err: crate::engine::worktree::MergeTeardownError) {
    let crate::engine::worktree::MergeTeardownError::Refused { message } = err else {
        panic!("{err:?}");
    };
    assert!(
        message.starts_with(
            "Could not check whether a process is still working in this worktree, so it was left alone:"
        ) && message.contains("listing processes is not supported on this platform"),
        "{message}"
    );
}

/// A combined tree with no task to verify is not merged. The checkout, the
/// lane, and the scratch list stay as they were.
#[test]
fn a_wave_merge_of_an_unverified_candidate_is_refused() {
    let (dir, repo, lane, tip) = lane_fixture(true);
    let profile = dir.path().join("profile.sqlite");
    let _store = dc_store::Store::open(&profile).unwrap();
    let state = host(&profile);
    let before = git_text(&repo, &["rev-parse", "HEAD"]).unwrap();
    let porcelain = git_text(&repo, &["status", "--porcelain"]).unwrap();
    let err = crate::commands::merge_teardown_guarded(
        &state,
        repo.to_str().unwrap(),
        lane.to_str().unwrap(),
        Some("main"),
        false,
        Some(&tip),
        true,
        Some("ft-missing"),
        &allow_merge,
    )
    .unwrap_err();
    if !crate::sysload::procscan::SCAN_SUPPORTED {
        assert_refused_unchecked(err);
    } else {
        let crate::engine::worktree::MergeTeardownError::CandidateFailed { message, .. } = err
        else {
            panic!("{err:?}");
        };
        assert!(message.contains("does not exist"), "{message}");
    }
    assert_eq!(git_text(&repo, &["rev-parse", "HEAD"]).unwrap(), before);
    assert_eq!(
        git_text(&repo, &["status", "--porcelain"]).unwrap(),
        porcelain
    );
    assert!(!repo.join("feature.txt").exists());
    assert!(lane.is_dir());
    let listed = git_text(&repo, &["worktree", "list", "--porcelain"]).unwrap();
    assert!(!listed.contains("gitpulse-candidate"), "{listed}");
    assert!(!repo.join(".git").join("MERGE_HEAD").exists());
}

/// A fast-forward of the already-verified tip does not wait on Manvi, so a
/// missing task still lands.
#[test]
fn a_fast_forward_of_the_verified_tip_lands_without_a_task_record() {
    let (dir, repo, lane, tip) = lane_fixture(false);
    let profile = dir.path().join("profile.sqlite");
    let _store = dc_store::Store::open(&profile).unwrap();
    let state = host(&profile);
    let outcome = crate::commands::merge_teardown_guarded(
        &state,
        repo.to_str().unwrap(),
        lane.to_str().unwrap(),
        Some("main"),
        false,
        Some(&tip),
        true,
        Some("ft-missing"),
        &allow_merge,
    );
    if !crate::sysload::procscan::SCAN_SUPPORTED {
        assert_refused_unchecked(outcome.unwrap_err());
        // Refused before the merge: main did not move, the lane is whole.
        assert_ne!(
            git_text(&repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            tip
        );
        assert!(!repo.join("feature.txt").exists());
        assert!(lane.is_dir());
        return;
    }
    let merged = outcome.unwrap();
    assert_eq!(
        git_text(&repo, &["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim(),
        tip
    );
    assert!(repo.join("feature.txt").exists());
    assert!(!lane.exists());
    assert!(merged.output.worktree_removed);
}

/// The defect: removal asked only the run rows, so an agent typed into a plain
/// dock tab (no row, and with no workbench profile no rows to read at all) had
/// its worktree deleted out from under it.
#[cfg(test)]
#[cfg(unix)]
#[test]
fn a_worktree_with_any_process_in_it_is_not_removed_even_without_a_profile() {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let lane = dir.path().join("lane");
    git_text(
        &root,
        &["worktree", "add", "-b", "dock", lane.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&lane);
    // A profile file that was never created: there are no run rows to read.
    let state = host(&dir.path().join("never-created.sqlite"));
    let mut tab = std::process::Command::new("sh")
        .args(["-c", "read line"])
        .current_dir(&lane)
        .stdin(std::process::Stdio::piped())
        .process_group(0)
        .spawn_locked()
        .unwrap();
    let pid = tab.id();
    let (repo_path, lane_path) = (root.to_str().unwrap(), lane.to_str().unwrap());
    let gate = |repo: &str, argv: &GateArgv<'_>| app_route_for_tests().guard(repo, argv);
    let wait_seen = |expect: bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let refused =
                crate::commands::remove_worktree_guarded(&state, repo_path, lane_path, true, &gate);
            if refused.is_err() == expect || std::time::Instant::now() > deadline {
                return refused;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let refusal = match wait_seen(true) {
        Err(error) => error,
        Ok(_) => panic!("a worktree was removed under a live process"),
    };
    assert!(
        refusal.contains(&format!("pid {pid}")),
        "{refusal}",
        refusal = refusal.message()
    );
    assert!(lane.is_dir());
    drop(tab.stdin.take());
    tab.wait().unwrap();
    crate::commands::remove_worktree_guarded(&state, repo_path, lane_path, true, &gate).unwrap();
    assert!(!lane.exists());
}

#[cfg(unix)]
#[test]
fn a_sweep_releases_only_the_attempts_with_proof_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    // Three worktrees so three attempts can be held at once.
    let mut checkouts = vec![root.clone()];
    for name in ["a", "b"] {
        let path = dir.path().join(name);
        git_text(
            &root,
            &["worktree", "add", "--detach", path.to_str().unwrap()],
        )
        .unwrap();
        crate::test_support::trust_repo(&path);
        checkouts.push(path);
    }
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    for (i, path) in checkouts.iter().enumerate() {
        prepare(&state, path, &format!("r{i}")).unwrap();
    }
    let (dead, birth) = reaped();
    let me = std::process::id();
    // r0: everything gone. r1: this process launched it and it is still
    // starting. r2: launched by a dead owner, no process recorded.
    strand(
        &state,
        "r0",
        &format!("native-{dead}-1-1"),
        Some((dead, birth)),
    );
    strand(&state, "r1", &format!("native-{me}-{}-1", now()), None);
    strand(&state, "r2", &format!("native-{dead}-1-2"), None);
    assert_eq!(state.reconcile_stale_runs().unwrap(), 2);
    let states: Vec<Value> = ["r0", "r1", "r2"]
        .iter()
        .map(|id| {
            state
                .request("runs.get", &json!({"id":id}).to_string())
                .unwrap()["item"]["state"]
                .clone()
        })
        .collect();
    assert_eq!(states, ["exited", "starting", "exited"]);
    assert_eq!(state.reconcile_stale_runs().unwrap(), 0);
}

#[test]
fn the_renderer_cannot_reconcile_directly_or_release_without_a_valid_id() {
    let dir = tempfile::tempdir().unwrap();
    let state = host(&dir.path().join("profile.sqlite"));
    let direct = state
        .request(
            "runs.reconcile",
            r#"{"id":"run","request_id":"r","expected_revision":2,"owner_id":"a","prior_owner_id":"b","reason":"trust me"}"#,
        )
        .unwrap_err();
    assert_eq!(direct.code, "host_only");
    for input in [
        r#"{"id":""}"#,
        r#"{"id":"../x"}"#,
        r#"{"id":"x","extra":1}"#,
        "[]",
    ] {
        assert_eq!(
            state.request("runs.release", input).unwrap_err().code,
            "invalid_input",
            "{input}"
        );
    }
    assert!(!dir.path().join("profile.sqlite").exists() || state.reconcile_stale_runs().is_ok());
}

#[test]
fn a_profile_that_does_not_exist_is_not_created_by_a_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.sqlite");
    assert_eq!(host(&path).reconcile_stale_runs().unwrap(), 0);
    assert!(!path.exists());
}

#[test]
fn manvi_owner_ids_parse_only_in_their_exact_shape() {
    assert_eq!(manvi_owner("manvi-42-1700-ab12cd"), Some((42, 1700)));
    for bad in [
        "manvi-0-1700-ab",
        "manvi-42-1700",
        "manvi-42-1700-",
        "manvi-42-1700-zz",
        "manvi-42-1700-ab-cd",
        "manvi--1700-ab",
        &format!("manvi-42-1700-{}", "a".repeat(65)),
        "native-42-1700-3",
        // What Manvi recorded before 18fc2c6: nothing in it can be checked.
        "0123456789abcdef0123456789abcdef",
        "",
    ] {
        assert_eq!(manvi_owner(bad), None, "{bad}");
    }
}

/// A managed attempt claimed by a Manvi that died before activation has no
/// provider pid. Its owner names that Manvi, so the Manvi is the evidence:
/// only a provably gone one releases the checkout.
#[test]
fn an_unactivated_managed_attempt_is_released_only_when_its_manvi_is_gone() {
    let held = run("starting", "manvi-4242-1700-ab12cd", None);
    let decide = |manvi: Liveness| {
        judge(&held, Some(false), no_child, move |pid, stamp| {
            assert_eq!((pid, stamp), (4242, 1700), "asked about the wrong process");
            manvi.clone()
        })
    };
    assert!(
        matches!(decide(Liveness::Gone), Verdict::Release(r) if r.contains("Manvi process 4242"))
    );
    assert!(
        matches!(decide(Liveness::Alive), Verdict::Keep(r) if r.contains("Manvi (pid 4242) is still running"))
    );
    assert!(matches!(
        decide(Liveness::Unknown("denied".into())),
        Verdict::Keep(r) if r.contains("Could not check") && r.contains("denied")
    ));
    // A recorded provider process still decides alone.
    let activated = run("running", "manvi-4242-1700-ab12cd", Some((79, "birth")));
    assert!(matches!(
        judge(&activated, Some(false), |_, _| Liveness::Alive, no_owner),
        Verdict::Keep(r) if r.contains("pid 79")
    ));
    // An owner from before Manvi named itself stays unprovable.
    assert!(matches!(
        judge(
            &run("starting", "0123456789abcdef0123456789abcdef", None),
            Some(false),
            no_child,
            no_owner
        ),
        Verdict::Keep(_)
    ));
}

/// Against the real store and a real reaped pid: the sweep releases the
/// attempt whose Manvi is gone and keeps the one whose Manvi is this live
/// process, started before its stamp.
#[cfg(unix)]
#[test]
fn a_sweep_releases_an_attempt_whose_manvi_died_before_activation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let other = dir.path().join("other");
    git_text(
        &root,
        &["worktree", "add", "--detach", other.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&other);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    prepare(&state, &root, "dead-manvi").unwrap();
    prepare(&state, &other, "live-manvi").unwrap();
    let (dead, _) = reaped();
    strand(&state, "dead-manvi", &format!("manvi-{dead}-1-ab12"), None);
    strand(
        &state,
        "live-manvi",
        &format!("manvi-{}-{}-cd34", std::process::id(), now()),
        None,
    );
    assert_eq!(state.reconcile_stale_runs().unwrap(), 1);
    let item = |id: &str| {
        state
            .request("runs.get", &json!({"id":id}).to_string())
            .unwrap()["item"]
            .clone()
    };
    assert_eq!(item("dead-manvi")["state"], "exited");
    assert!(item("dead-manvi")["reason"]
        .as_str()
        .unwrap()
        .contains("Manvi process"));
    assert_eq!(item("live-manvi")["state"], "starting");
    // The released checkout takes a new attempt; nothing else moved.
    prepare(&state, &root, "after").unwrap();
    assert_eq!(state.reconcile_stale_runs().unwrap(), 0);
}

/// What a managed attempt looks like in the store before activation: kind
/// `managed`, claimed at `claimed` (the store's seconds), no process.
fn managed(state: &str, owner: &str, claimed: u64) -> Value {
    json!({"id":"run","kind":"managed","state":state,"owner_id":owner,"claimed_at":claimed})
}

const LEGACY: &str = "0123456789abcdef0123456789abcdef";

/// The defect: an attempt claimed by a Manvi from before 18fc2c6 records an
/// owner naming no process, so when that Manvi died before activation the
/// attempt held its checkout until someone pressed Release. What Manvi does
/// with an unactivated attempt — any build of it — is the proof instead.
#[test]
fn an_unactivated_managed_attempt_is_released_by_what_manvi_guarantees() {
    use super::{judge_at, MANAGED_ACTIVATION_GRACE_SECS as GRACE};
    let claimed = 1_800_000_000;
    let at = |run: &Value, now: u64| judge_at(run, Some(false), no_child, no_owner, now);

    // An opaque owner: kept, with the time it will be released, until the
    // grace has passed; then released. Its Manvi is never asked about.
    let legacy = managed("starting", LEGACY, claimed);
    for waited in [0, 60, GRACE - 1] {
        assert!(
            matches!(at(&legacy, claimed + waited), Verdict::Keep(r) if r.contains("older Manvi") && r.contains("10 minutes")),
            "{waited}"
        );
    }
    for waited in [GRACE, GRACE + 1, 30 * 24 * 3600] {
        assert!(
            matches!(at(&legacy, claimed + waited), Verdict::Release(r) if r.contains("never activated")),
            "{waited}"
        );
    }
    // A clock that reads earlier than the claim never releases.
    assert!(matches!(at(&legacy, claimed - 3600), Verdict::Keep(_)));
    assert!(matches!(at(&legacy, 0), Verdict::Keep(_)));

    // Manvi stops the provider before recording an unactivated attempt
    // unresolved, so that releases at once, whatever claimed it and however
    // alive that Manvi still is.
    for owner in [LEGACY, "manvi-4242-1700-ab12cd"] {
        assert!(
            matches!(at(&managed("unresolved", owner, claimed), claimed), Verdict::Release(r) if r.contains("unresolved")),
            "{owner}"
        );
    }

    // A Manvi that names itself and is alive past the grace: its own final
    // write failed after it had stopped the provider. Released.
    let named = managed("starting", "manvi-4242-1700-ab12cd", claimed);
    assert!(matches!(
        judge_at(
            &named,
            Some(false),
            no_child,
            |_, _| Liveness::Alive,
            claimed + GRACE
        ),
        Verdict::Release(_)
    ));
    // Within the grace it is still its Manvi's to decide.
    assert!(matches!(
        judge_at(&named, Some(false), no_child, |_, _| Liveness::Alive, claimed + 60),
        Verdict::Keep(r) if r.contains("still running")
    ));
    assert!(matches!(
        judge_at(&named, Some(false), no_child, |_, _| Liveness::Gone, claimed + 60),
        Verdict::Release(r) if r.contains("Manvi process 4242")
    ));

    // Activated: the recorded provider decides alone, past any grace.
    let mut activated = managed("running", LEGACY, claimed);
    activated["process_id"] = json!(79);
    activated["process_start"] = json!("birth");
    assert!(matches!(
        judge_at(&activated, Some(false), |_, _| Liveness::Alive, no_owner, claimed + GRACE * 10),
        Verdict::Keep(r) if r.contains("pid 79")
    ));

    // The rule is the managed lane's. A terminal attempt with the same owner
    // shape and age is not released by it.
    let mut terminal = managed("starting", LEGACY, claimed);
    terminal["kind"] = json!("external_terminal");
    assert!(matches!(
        at(&terminal, claimed + GRACE * 10),
        Verdict::Keep(_)
    ));
    // Nor is one whose claim time is missing or not a number — and its
    // reason does not promise a release the rule cannot deliver.
    for bad in [json!(null), json!("1800000000"), json!(-1)] {
        let mut run = managed("starting", LEGACY, claimed);
        run["claimed_at"] = bad.clone();
        assert!(
            matches!(at(&run, claimed + GRACE * 10), Verdict::Keep(r) if r.contains("no claim time") && !r.contains("minutes")),
            "{bad}"
        );
        let mut named = managed("starting", "manvi-4242-1700-ab12cd", claimed);
        named["claimed_at"] = bad.clone();
        assert!(
            matches!(judge_at(&named, Some(false), no_child, |_, _| Liveness::Alive, claimed), Verdict::Keep(r) if r.contains("no claim time")),
            "{bad}"
        );
    }
}

/// Against the real store: a managed claim records `claimed_at` in the
/// seconds the grace is measured in, and an unactivated attempt its Manvi
/// recorded unresolved is released by a sweep while its Manvi — this live
/// process — still runs.
#[test]
fn a_sweep_releases_managed_attempts_by_their_recorded_claim_and_outcome() {
    use super::{judge_at, MANAGED_ACTIVATION_GRACE_SECS as GRACE};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    let store = |method: &str, input: Value| {
        state
            .with_store(|store| query(store, method, &input.to_string()))
            .unwrap()
    };
    state
        .request(
            "runs.prepare_managed",
            &json!({"id":"managed","request_id":"prepare-managed","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string(),
        )
        .unwrap();
    let owner = format!("manvi-{}-{}-ab12", std::process::id(), now());
    store(
        "runs.claim",
        json!({"id":"managed","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":owner,"session_id":"session"}),
    );
    let claimed = state.request("runs.get", r#"{"id":"managed"}"#).unwrap()["item"].clone();
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let at = claimed["claimed_at"].as_u64().expect("no claim time");
    assert!(
        at.abs_diff(secs) < 120,
        "claimed_at {at} is not in seconds (now {secs})"
    );
    assert!(matches!(
        judge_at(
            &claimed,
            Some(false),
            no_child,
            |_, _| Liveness::Alive,
            at + GRACE
        ),
        Verdict::Release(_)
    ));
    // Within the grace, with its Manvi alive, a sweep keeps it.
    assert_eq!(state.reconcile_stale_runs().unwrap(), 0);

    store(
        "runs.finish",
        json!({"id":"managed","request_id":"finish","expected_revision":2,"owner_id":owner,"session_id":"session","outcome":"unresolved","reason":"managed preparation ended before activation","provider_state":"interrupted"}),
    );
    assert_eq!(state.reconcile_stale_runs().unwrap(), 1);
    let item = state.request("runs.get", r#"{"id":"managed"}"#).unwrap()["item"].clone();
    assert_eq!(item["state"], "exited", "{item}");
    // The checkout takes a new attempt.
    prepare(&state, &root, "after").unwrap();
    assert_eq!(state.reconcile_stale_runs().unwrap(), 0);
}

/// The escaped descendant, and the uncertain start: the recorded process (or
/// the host that launched it) is gone, so `judge` releases — but something is
/// still working in the attempt's worktree, and the next attempt must not be
/// admitted on top of it. Before `confirm_vacated` this released.
#[test]
fn a_release_waits_for_the_attempt_worktree_to_be_vacated() {
    use super::confirm_vacated;
    let lane = json!({"id":"run","cwd":"/repo/.gitpulse/worktrees/fix-1234abcd"});
    let released = || Verdict::Release("agent process 77 is no longer running".into());

    let kept = confirm_vacated(released(), &lane, |_| Ok(vec![4242]));
    assert!(
        matches!(&kept, Verdict::Keep(r) if r.contains("4242") && r.contains("still working")),
        "{kept:?}"
    );
    let unknown = confirm_vacated(released(), &lane, |_| Err("no process table".into()));
    assert!(
        matches!(&unknown, Verdict::Keep(r) if r.contains("could not be checked") && r.contains("no process table")),
        "a scan that could not run is not an empty worktree: {unknown:?}"
    );
    assert_eq!(
        confirm_vacated(released(), &lane, |_| Ok(vec![])),
        released()
    );

    // A person's own checkout is not scanned: their shells live there.
    let own = json!({"id":"run","cwd":"/repo"});
    assert_eq!(
        confirm_vacated(released(), &own, |_| panic!("own checkout scanned")),
        released()
    );
    // A keep is never turned into a release, and is not scanned.
    let keep = Verdict::Keep("still running".into());
    assert_eq!(
        confirm_vacated(keep.clone(), &lane, |_| panic!("keep scanned")),
        keep
    );
}

/// End to end against the real process table: an agent's descendant that left
/// its process group and is still in the attempt worktree holds the checkout.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn an_escaped_descendant_in_the_worktree_holds_the_checkout() {
    use super::confirm_vacated;
    use std::os::unix::process::CommandExt;
    let root = tempfile::tempdir().expect("root");
    let lane = root
        .path()
        .canonicalize()
        .expect("canonical")
        .join(".gitpulse/worktrees/fix-1234abcd");
    std::fs::create_dir_all(&lane).expect("lane");
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 30"])
        .current_dir(&lane)
        .stdin(std::process::Stdio::null())
        .process_group(0)
        .spawn_locked()
        .expect("spawn");
    let run = json!({"id":"run","cwd":lane.to_str().expect("utf8")});
    let mut verdict = Verdict::Release(String::new());
    for _ in 0..50 {
        verdict = confirm_vacated(
            Verdict::Release("the GitPulse process that launched it has exited".into()),
            &run,
            crate::terminal::foreground::working_in,
        );
        if matches!(verdict, Verdict::Keep(_)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        matches!(&verdict, Verdict::Keep(r) if r.contains(&child.id().to_string())),
        "{verdict:?}"
    );
}

#[test]
fn a_sweep_that_stopped_at_its_page_cap_says_it_is_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.sqlite");
    let state = host(&path);
    state.with_store(|_| Ok(())).expect("create the profile");
    let full = sweep(&state).expect("sweep");
    assert!(full.complete, "an empty profile is fully examined");
    let capped = sweep_pages(&state, 0).expect("capped sweep");
    assert!(
        !capped.complete,
        "no page was read, so nothing was examined"
    );
}

// ----- runs held by a Manvi that survives the app --------------------------------

/// Runs of an app before an update, whose terminal host may still be there.
#[cfg(test)]
#[cfg(unix)]
mod earlier_hosts {
    use super::{host, prepare, process_birth, reaped, repo, seed, strand};
    use crate::terminal::host::client::earlier_tests::{EarlierHost, Manner, Updated, RUN};
    use crate::workbench::WorkbenchState;
    use serde_json::{json, Value};
    use std::path::PathBuf;

    struct Board {
        state: WorkbenchState,
        root: PathBuf,
        dir: tempfile::TempDir,
    }

    impl Board {
        fn new(app: &Updated) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("repo");
            repo(&root);
            let state = host(&dir.path().join("profile.sqlite"));
            state.attach_terminals(app.sessions.clone());
            seed(&state, &root);
            Self { state, root, dir }
        }

        /// A run in `root` that an app which is gone launched.
        fn left(&self, id: &str, child: Option<(u32, String)>) {
            self.left_by(reaped().0, id, child);
        }

        fn left_by(&self, app: u32, id: &str, child: Option<(u32, String)>) {
            prepare(&self.state, &self.root, id).unwrap();
            strand(&self.state, id, &format!("native-{app}-1-1"), child);
        }

        fn release(&self, id: &str, acknowledged: bool) -> Value {
            let mut input = json!({ "id": id });
            if acknowledged {
                input["acknowledge_uncertain"] = json!(true);
            }
            self.state
                .request("runs.release", &input.to_string())
                .unwrap()
        }
    }

    /// The process a run recorded decides, whatever a host that cannot be asked
    /// might say, and the next run gets the checkout.
    #[test]
    fn a_run_whose_process_is_gone_is_over_while_an_earlier_host_is_silent() {
        let app = Updated::new();
        let _host = EarlierHost::start(app.dir(), Manner::SaysNothing);
        app.sessions.connect_host().unwrap();
        let board = Board::new(&app);
        board.left(RUN, Some(reaped()));
        assert_eq!(board.state.reconcile_stale_runs().unwrap(), 1);

        board.left("again", Some(reaped()));
        let answer = board.release("again", false);
        assert_eq!(answer["released"], true, "{answer}");
        prepare(&board.state, &board.root, "next").unwrap();
    }

    /// Without a recorded process, the host that lists the run decides, and not
    /// even a person overrules it. It is asked again, so a run that ends by
    /// itself does not stay.
    #[test]
    fn a_run_an_earlier_host_lists_is_kept_until_it_ends_by_itself() {
        let app = Updated::new();
        let earlier = EarlierHost::start(app.dir(), Manner::Answers);
        app.sessions.connect_host().unwrap();
        let board = Board::new(&app);
        board.left(RUN, None);
        assert_eq!(board.state.reconcile_stale_runs().unwrap(), 0);
        for acknowledged in [false, true] {
            let answer = board.release(RUN, acknowledged);
            assert_eq!(answer["released"], false, "{answer}");
            assert_eq!(answer["uncertain"], Value::Null, "{answer}");
            let reason = answer["reason"].as_str().unwrap();
            assert!(reason.contains("Stop it in Sessions"), "{reason}");
        }

        earlier.now(Manner::AnswersEnded);
        assert_eq!(board.state.reconcile_stale_runs().unwrap(), 1);
        prepare(&board.state, &board.root, "next").unwrap();
    }

    /// A folder that cannot be looked in never answers. The run is kept, the
    /// answer says what is not known, and a person who was told so can release it.
    /// That does not reach an agent that is known to be running.
    #[test]
    fn an_unusable_folder_leaves_the_release_to_the_person() {
        let app = Updated::new();
        let board = Board::new(&app);
        let unusable = board.dir.path().join("not-a-folder");
        std::fs::write(&unusable, "").unwrap();
        app.look_also_in(unusable);
        app.sessions.connect_host().unwrap();
        board.left("lost", None);
        assert_eq!(board.state.reconcile_stale_runs().unwrap(), 0);
        let answer = board.release("lost", false);
        assert_eq!(answer["released"], false, "{answer}");
        assert_eq!(answer["uncertain"], true, "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("not known"), "{reason}");
        assert!(!reason.contains("still holds"), "{reason}");

        let answer = board.release("lost", true);
        assert_eq!(answer["released"], true, "{answer}");
        assert_eq!(answer["item"]["outcome_uncertain"], true);

        // The app that left it had the process id that this one has now.
        let me = std::process::id();
        board.left_by(me, "same-pid", None);
        assert_eq!(board.release("same-pid", false)["uncertain"], true);
        assert_eq!(board.release("same-pid", true)["released"], true);

        let birth = process_birth::read(me).unwrap();
        board.left("alive", Some((me, birth)));
        let answer = board.release("alive", true);
        assert_eq!(answer["released"], false, "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains(&format!("pid {me}")), "{reason}");
    }
}

mod hosted {
    use super::{judge, managed, no_child, Verdict};
    use crate::harness::hosted::View;
    use crate::workbench::process_birth::Liveness;
    use serde_json::{json, Value};

    const SERVER: u32 = 31_337;

    /// A claim made just now, so the activation grace has not passed.
    fn claimed_now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn owned_by_server() -> String {
        format!("manvi-{SERVER}-1700-ab12")
    }

    fn live(jobs: &[(&str, &str)], complete: bool) -> View {
        View::Live {
            pid: SERVER,
            jobs: jobs
                .iter()
                .map(|(id, phase)| (id.to_string(), phase.to_string()))
                .collect(),
            complete,
        }
    }

    /// What plain liveness concludes about a run no process was recorded for
    /// while its Manvi is alive: it is "still running this attempt".
    fn by_liveness(run: &Value) -> Verdict {
        judge(run, Some(false), no_child, |pid, _| {
            assert_eq!(pid, SERVER);
            Liveness::Alive
        })
    }

    /// The defect: a Manvi that outlives the app is alive whether or not it
    /// still holds a run, so "the Manvi is alive" kept a run it had dropped
    /// for ever, with the checkout.
    #[test]
    fn a_run_a_live_manvi_no_longer_holds_is_released_not_kept_for_ever() {
        let run = managed("starting", &owned_by_server(), claimed_now());
        let before = by_liveness(&run);
        assert!(matches!(&before, Verdict::Keep(r) if r.contains("still running this attempt")));
        let after = super::super::apply_hosted(before, &run, &live(&[("other", "running")], true));
        assert!(
            matches!(&after, Verdict::Release(r) if r.contains("no longer holds this run")),
            "{after:?}"
        );
    }

    #[test]
    fn a_run_the_server_holds_is_adopted_whatever_else_looked_gone() {
        let run = managed("running", &owned_by_server(), 0);
        let gone = Verdict::Release("its owner looked gone".into());
        let adopted = super::super::apply_hosted(gone, &run, &live(&[("run", "running")], true));
        assert!(
            matches!(&adopted, Verdict::Keep(r) if r.contains("Adopted") && r.contains("running")),
            "{adopted:?}"
        );
    }

    #[test]
    fn nothing_is_released_on_a_view_that_cannot_prove_it() {
        let run = managed("starting", &owned_by_server(), claimed_now());
        let kept = || Verdict::Keep("kept".into());
        let same = |view: View, run: &Value| {
            assert_eq!(
                super::super::apply_hosted(kept(), run, &view),
                kept(),
                "{view:?}"
            );
        };
        // No server, no answer, not hosted: today's verdict stands.
        same(View::Gone, &run);
        same(View::NotHosting, &run);
        same(View::Unknown("another client controls it".into()), &run);
        // A job list at Manvi's cap may have been cut: absence proves nothing.
        same(live(&[("other", "running")], false), &run);
        // A different Manvi's run is not this server's to speak for.
        same(
            live(&[], true),
            &managed("starting", "manvi-4-1700-ab12", 0),
        );
        // A recorded agent process is judged by that process, not by the list.
        let mut with_process = run.clone();
        with_process["process_id"] = json!(55);
        same(live(&[], true), &with_process);
    }

    #[test]
    fn the_hosted_server_is_asked_once_per_pass_however_many_runs_are_judged() {
        let asked = std::cell::Cell::new(0);
        let views = super::super::HostedViews::default();
        for _ in 0..5 {
            let view = views.get(|| {
                asked.set(asked.get() + 1);
                View::Unknown("another client controls the hosted Manvi".into())
            });
            assert!(matches!(view, View::Unknown(_)));
        }
        assert_eq!(asked.get(), 1, "each held run redialled the server");
    }
}

/// A fake `manvi serve` for the worker tests below: every request is answered
/// in the background, and a `prepare` of the run named `wedge` takes thirty
/// seconds, so a call on it outlasts any test budget.
#[cfg(unix)]
const FAKE_WORKER_SH: &str = r#"#!/bin/sh
reply() { printf '{"id":"%s","ok":true,"result":%s}\n' "$1" "$2"; }
handle() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$1" in
    *'"op":"hello"'*) reply "$id" '{"protocol":1,"ops":["hello","work.runs.managed.prepare","work.runs.managed.stop"],"posture":"host"}' ;;
    *'"id":"wedge"'*) sleep 30; reply "$id" '{}' ;;
    *) reply "$id" '{}' ;;
  esac
}
while IFS= read -r line; do handle "$line" & done
"#;

#[cfg(unix)]
fn fake_worker(
    serial: &crate::harness::sidecar::SidecarTestGuard,
    dir: &Path,
) -> (
    crate::harness::sidecar::TestBinaryBinding,
    Arc<crate::harness::sidecar::ProfileConnection>,
) {
    use std::os::unix::fs::PermissionsExt;
    let binary = dir.join("fake-worker");
    std::fs::write(&binary, FAKE_WORKER_SH).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let bound = crate::harness::sidecar::bind_test_binary(serial, binary.to_str().unwrap());
    let worker =
        crate::harness::sidecar::ProfileConnection::new(dir.join("profile.sqlite"), None).unwrap();
    (bound, Arc::new(worker))
}

/// The defect: a run that ends by itself never gets a `managed.stop`, so the
/// worker's Manvi counted it as hosted for the sidecar's life. A sweep now
/// tells the worker which runs the store has over: one it releases, and one
/// the store does not hold at all; a run the store still holds stays.
#[cfg(unix)]
#[test]
fn a_sweep_stops_counting_runs_the_store_has_over_as_hosted() {
    let serial = crate::harness::sidecar::test_serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    let other = dir.path().join("other");
    git_text(
        &root,
        &["worktree", "add", "--detach", other.to_str().unwrap()],
    )
    .unwrap();
    crate::test_support::trust_repo(&other);
    let (_bound, worker) = fake_worker(&serial, dir.path());
    *state.0.worker.lock().unwrap() = Some((None, worker.clone()));
    let store = |method: &str, input: Value| {
        state
            .with_store(|store| query(store, method, &input.to_string()))
            .unwrap()
    };
    for (id, request, checkout) in [
        ("over", "prepare-over", &root),
        ("held", "prepare-held", &other),
    ] {
        state
            .request(
                "runs.prepare_managed",
                &json!({"id":id,"request_id":request,"task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":checkout}).to_string(),
            )
            .unwrap();
    }
    // "over" was claimed by a Manvi that is gone: the sweep releases it.
    let (dead, _) = reaped();
    store(
        "runs.claim",
        json!({"id":"over","request_id":"claim-over","expected_revision":1,"kind":"managed","owner_id":format!("manvi-{dead}-1-ab12"),"session_id":"s-over"}),
    );
    // "held" was claimed by this live process: the sweep keeps it.
    store(
        "runs.claim",
        json!({"id":"held","request_id":"claim-held","expected_revision":1,"kind":"managed","owner_id":format!("manvi-{}-{}-cd34", std::process::id(), now()),"session_id":"s-held"}),
    );
    for id in ["over", "held", "ghost"] {
        worker
            .call("work.runs.managed.prepare", json!({"id": id}))
            .unwrap();
    }
    assert_eq!(
        worker.hosted_runs(),
        Some(vec!["ghost".into(), "held".into(), "over".into()])
    );

    assert_eq!(state.reconcile_stale_runs().unwrap(), 1);

    assert_eq!(
        worker.hosted_runs(),
        Some(vec!["held".into()]),
        "only the run the store still holds is hosted"
    );
    worker.shutdown();
}

/// A child that stops answering while it hosts a run is replaced after a
/// bounded number of timeouts, and the run it hosted is then recorded as
/// released by the existing reconcile path: its Manvi is gone.
#[cfg(unix)]
#[test]
fn a_run_hosted_by_a_child_that_went_silent_is_recorded_released_once_it_is_replaced() {
    let serial = crate::harness::sidecar::test_serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    let (_bound, worker) = fake_worker(&serial, dir.path());
    *state.0.worker.lock().unwrap() = Some((None, worker.clone()));
    super::watch_lost_runs(&state, &worker);
    state
        .request(
            "runs.prepare_managed",
            &json!({"id":"managed","request_id":"prepare-managed","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string(),
        )
        .unwrap();
    worker
        .call("work.runs.managed.prepare", json!({"id":"managed"}))
        .unwrap();
    let child = worker.child_pid().expect("the worker's Manvi is running");
    let owner = format!("manvi-{child}-{}-ab12", now());
    state
        .with_store(|store| {
            query(
                store,
                "runs.claim",
                &json!({"id":"managed","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":owner,"session_id":"session"}).to_string(),
            )
        })
        .unwrap();
    // Its Manvi is alive and answering: the run is kept.
    assert_eq!(state.reconcile_stale_runs().unwrap(), 0);
    assert_eq!(worker.hosted_runs(), Some(vec!["managed".into()]));

    // The Manvi stops answering. The run it hosts keeps it for a while, then
    // no longer.
    let mut replaced_after = 0;
    for attempt in 1..=10 {
        let _ = worker.call_fixed(
            "work.runs.managed.prepare",
            json!({"id":"wedge"}),
            std::time::Duration::from_millis(300),
        );
        if worker.child_pid() != Some(child) {
            replaced_after = attempt;
            break;
        }
    }
    assert_ne!(
        replaced_after, 0,
        "a silent child hosting a run was never replaced"
    );
    assert!(replaced_after > 1, "the keep was not applied at all");

    // Nothing here runs a sweep: the replacement itself does, promptly.
    let released = crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
        state.request("runs.get", r#"{"id":"managed"}"#).unwrap()["item"]["state"] == "exited"
    });
    let item = state.request("runs.get", r#"{"id":"managed"}"#).unwrap()["item"].clone();
    assert!(released, "the lost run was not recorded: {item}");
    assert!(item["reason"].as_str().unwrap().contains("Manvi process"));
    worker.shutdown();
}

/// Guards the per-run decision: a run that moves from prepared to starting
/// after the hosted runs were read and before they are judged is judged on its
/// state now, live, and stays hosted. The seam sits before the decision, so
/// this does not reproduce the old walk-based race (a run missed between two
/// walks); it pins that nothing decides from the earlier read.
#[cfg(unix)]
#[test]
fn a_run_that_starts_while_the_sweep_decides_stays_hosted() {
    let serial = crate::harness::sidecar::test_serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root);
    let state = host(&dir.path().join("profile.sqlite"));
    seed(&state, &root);
    let (_bound, worker) = fake_worker(&serial, dir.path());
    *state.0.worker.lock().unwrap() = Some((None, worker.clone()));
    state
        .request(
            "runs.prepare_managed",
            &json!({"id":"x","request_id":"prepare-x","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string(),
        )
        .unwrap();
    worker
        .call("work.runs.managed.prepare", json!({"id":"x"}))
        .unwrap();
    assert_eq!(worker.hosted_runs(), Some(vec!["x".into()]));

    super::sweep_pages_with(&state, 8, || {
        state
            .with_store(|store| {
                query(
                    store,
                    "runs.claim",
                    &json!({"id":"x","request_id":"claim-x","expected_revision":1,"kind":"managed","owner_id":format!("manvi-{}-{}-ab12", std::process::id(), now()),"session_id":"s"}).to_string(),
                )
            })
            .unwrap();
    })
    .unwrap();

    let item = state.request("runs.get", r#"{"id":"x"}"#).unwrap()["item"].clone();
    assert_eq!(item["state"], "starting", "{item}");
    assert_eq!(
        worker.hosted_runs(),
        Some(vec!["x".into()]),
        "a run that was starting was forgotten"
    );
    worker.shutdown();
}

/// A read that fails, or a run whose state cannot be read, is never taken for
/// "over": the run stays hosted.
#[cfg(unix)]
#[test]
fn a_hosted_run_that_cannot_be_read_stays_hosted() {
    let serial = crate::harness::sidecar::test_serial();
    let dir = tempfile::tempdir().unwrap();
    let (_bound, worker) = fake_worker(&serial, dir.path());
    for id in ["busy", "blank", "gone", "done", "odd"] {
        worker
            .call("work.runs.managed.prepare", json!({"id": id}))
            .unwrap();
    }
    super::forget_ended_hosted(
        &worker,
        vec![
            "busy".into(),
            "blank".into(),
            "gone".into(),
            "done".into(),
            "odd".into(),
        ],
        |id| match id {
            "odd" => Ok(json!({"item": {"state": "mystery"}})),
            "busy" => Err(crate::workbench::WorkbenchError::new(
                "store_busy",
                "locked",
            )),
            "blank" => Ok(json!({"item": {}})),
            "gone" => Err(crate::workbench::WorkbenchError::new("not_found", "none")),
            _ => Ok(json!({"item": {"state": "exited"}})),
        },
    );
    assert_eq!(
        worker.hosted_runs(),
        Some(vec!["blank".into(), "busy".into(), "odd".into()])
    );
    worker.shutdown();
}

/// A pass that panics must not stop later losses from being reconciled.
#[cfg(unix)]
#[test]
fn a_panicking_lost_runs_pass_does_not_stop_the_next_one() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let serial = crate::harness::sidecar::test_serial();
    let dir = tempfile::tempdir().unwrap();
    let state = host(&dir.path().join("profile.sqlite"));
    let (_bound, worker) = fake_worker(&serial, dir.path());
    let passes = Arc::new(AtomicUsize::new(0));
    let counted = passes.clone();
    super::watch_lost_runs_with(
        &state,
        &worker,
        Arc::new(move |_| {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("the first pass fails");
            }
            Ok(())
        }),
    );
    let limit = std::time::Duration::from_secs(20);
    for (run, wanted) in [("x", 1), ("y", 2)] {
        worker
            .call("work.runs.managed.prepare", json!({"id": run}))
            .unwrap();
        assert!(worker.retire());
        assert!(
            crate::test_support::env::wait_until(limit, || passes.load(Ordering::SeqCst) >= wanted),
            "loss {run}: no pass ran after the one that panicked"
        );
    }
    worker.shutdown();
}
