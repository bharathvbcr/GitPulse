// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Real repositories, races and worktrees: what a retired lane held can be read
//! back from its ref, and a lane that cannot be saved is still there.

use super::*;
use crate::engine::best_of_n::{
    BestOfNCandidateSpec, BestOfNCoordinator, BestOfNRace, CandidateLane, CandidateStatus,
    RaceStatus, RetiredCandidateOutcome,
};
use crate::engine::worktree::MAX_CHANGED_PATHS;
use crate::test_support::{git_in, git_stdout};
use std::path::PathBuf;

fn out(dir: &Path, args: &[&str]) -> String {
    git_stdout(dir, args).trim().to_string()
}

fn commit_all(dir: &Path, message: &str) {
    git_in(dir, &["add", "-A"]);
    git_in(dir, &["commit", "-qm", message]);
}

fn repository() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    git_in(&root, &["init", "-b", "main", "-q"]);
    std::fs::create_dir_all(root.join(".waylode")).unwrap();
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::write(root.join(".gitignore"), "*.ignored\n.gitpulse/\n").unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    std::fs::write(root.join("old.txt"), "to be deleted\n").unwrap();
    commit_all(&root, "initial");
    (dir, root)
}

fn race(coordinator: &BestOfNCoordinator, root: &Path) -> BestOfNRace {
    let lane = |label: &str| BestOfNCandidateSpec {
        label: label.into(),
        provider: "claude".into(),
        model: None,
    };
    coordinator
        .create_race(
            &root.to_string_lossy(),
            "Race",
            "Edit lib.rs",
            &[lane("Alpha"), lane("Beta")],
            Some(&root.join(".gitpulse").join("races")),
        )
        .expect("create race")
}

fn allow(_: &GateArgv<'_>) -> Result<(), CommandError> {
    Ok(())
}

fn cancel(
    coordinator: &BestOfNCoordinator,
    race: &BestOfNRace,
    lane: &CandidateLane,
) -> RetiredCandidateOutcome {
    coordinator
        .cancel_race(&race.id, &mut allow)
        .expect("cancel race")
        .into_iter()
        .find(|outcome| outcome.candidate_id == lane.id)
        .expect("an outcome for the lane")
}

fn refs_of(root: &Path) -> Vec<String> {
    out(
        root,
        &["for-each-ref", "--format=%(refname)", RETIRED_REF_PREFIX],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

fn has_branch(root: &Path, lane: &CandidateLane) -> bool {
    !out(root, &["branch", "--list", &lane.branch]).is_empty()
}

fn assert_gone(root: &Path, lane: &CandidateLane, outcome: &RetiredCandidateOutcome) {
    assert!(
        outcome.worktree_removed && outcome.branch_deleted && outcome.error.is_none(),
        "{outcome:?}"
    );
    assert!(!Path::new(&lane.worktree_path).exists());
    assert!(!has_branch(root, lane));
}

fn assert_kept(root: &Path, lane: &CandidateLane, outcome: &RetiredCandidateOutcome, why: &str) {
    assert!(
        !outcome.worktree_removed && !outcome.branch_deleted,
        "{outcome:?}"
    );
    let error = outcome.error.as_deref().expect("a reason");
    assert!(
        error.contains("This lane stays, because its work could not be saved"),
        "{error}"
    );
    assert!(error.contains(why), "{error}");
    assert!(Path::new(&lane.worktree_path).is_dir());
    assert!(has_branch(root, lane));
}

/// A lane with one commit and every kind of change on top of it.
fn fill(lane: &CandidateLane) {
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("committed.txt"), "committed\n").unwrap();
    commit_all(&at, "agent commit");
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    std::fs::remove_file(at.join("old.txt")).unwrap();
    std::fs::write(at.join("staged.txt"), "staged\n").unwrap();
    git_in(&at, &["add", "staged.txt"]);
    std::fs::create_dir_all(at.join("new dir")).unwrap();
    std::fs::write(at.join("new dir/un*tracked.txt"), "untracked\n").unwrap();
    std::fs::write(at.join("bytes.bin"), [0_u8, 159, 146, 150, 13, 10]).unwrap();
    std::fs::write(at.join("cache.ignored"), "ignored\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(at.join("run.sh"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(at.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("lib.rs", at.join("link")).unwrap();
    }
}

const FILLED_FILES: usize = if cfg!(unix) { 7 } else { 5 };

/// Checks the saved commit against what [`fill`] made, with the command the app
/// tells the person to run.
fn assert_filled_work_comes_back(root: &Path, reference: &str) {
    let branch = reference.replacen(RETIRED_REF_PREFIX, "restored/", 1);
    git_in(root, &["branch", &branch, reference]);
    let back = root.join(".gitpulse").join("back");
    git_in(
        root,
        &["worktree", "add", "-q", back.to_str().unwrap(), &branch],
    );
    let expected: [(&str, &[u8]); 5] = [
        ("committed.txt", b"committed\n"),
        ("lib.rs", b"pub fn v() -> i32 { 2 }\n"),
        ("staged.txt", b"staged\n"),
        ("new dir/un*tracked.txt", b"untracked\n"),
        ("bytes.bin", &[0, 159, 146, 150, 13, 10]),
    ];
    for (name, content) in expected {
        assert_eq!(std::fs::read(back.join(name)).unwrap(), content, "{name}");
    }
    assert!(!back.join("old.txt").exists(), "the deletion is kept too");
    assert!(!back.join("cache.ignored").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(back.join("run.sh"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o111, 0o111, "still executable");
        assert_eq!(
            std::fs::read_link(back.join("link")).unwrap(),
            Path::new("lib.rs")
        );
    }
    let commits = out(root, &["log", "--format=%s", reference]);
    assert!(commits.contains("agent commit"), "{commits}");
}

#[test]
fn a_cancelled_lane_comes_back_from_its_ref() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    assert_eq!(outcome.saved_files, FILLED_FILES);
    let [reference] = outcome.saved_refs.as_slice() else {
        panic!("one ref holds commit and files: {outcome:?}");
    };
    assert_eq!(
        *reference,
        format!("{RETIRED_REF_PREFIX}{}/{}/1", race.id, lane.id)
    );
    assert_filled_work_comes_back(&root, reference);

    let after = coordinator.get_race(&race.id).unwrap();
    assert_eq!(after.status, RaceStatus::Cancelled);
    assert_eq!(after.candidates[1].saved_refs, outcome.saved_refs);
    let view = after.to_view();
    assert_eq!(view.candidates[1].saved_refs, outcome.saved_refs);
    assert_eq!(view.candidates[1].saved_files, FILLED_FILES);
    // A restarted app still knows where the work is.
    let reloaded = BestOfNCoordinator::load_for_repo(&root.to_string_lossy()).unwrap();
    assert_eq!(
        reloaded.get_race(&race.id).unwrap().candidates[1].saved_refs,
        outcome.saved_refs
    );
}

#[test]
fn a_loser_of_a_promotion_comes_back_from_its_ref() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let (winner, loser) = (&race.candidates[0], &race.candidates[1]);
    let winner_at = PathBuf::from(&winner.worktree_path);
    std::fs::write(winner_at.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
    commit_all(&winner_at, "winner");
    fill(loser);

    let report = coordinator
        .promote_winner(&race.id, &winner.id, None, false, false, &mut allow)
        .expect("promote");

    assert!(report.merge.merged);
    let outcome = &report.retired[0];
    assert_gone(&root, loser, outcome);
    assert_eq!(outcome.saved_files, FILLED_FILES);
    assert_filled_work_comes_back(&root, &outcome.saved_refs[0]);
}

#[test]
fn saving_leaves_the_lane_as_it_was() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[0];
    fill(lane);
    let at = PathBuf::from(&lane.worktree_path);
    let state = || {
        (
            out(&at, &["status", "--porcelain=v1", "-u"]),
            out(&at, &["ls-files", "--stage"]),
            out(&at, &["rev-parse", "HEAD", &lane.branch]),
            out(&at, &["symbolic-ref", "HEAD"]),
        )
    };
    let before = state();

    let saved = save_lane(&root, &to_save(&race, lane), &mut allow).unwrap();

    assert_eq!(saved.files, FILLED_FILES);
    assert_eq!(state(), before);
}

fn to_save<'a>(race: &'a BestOfNRace, lane: &'a CandidateLane) -> LaneToSave<'a> {
    LaneToSave {
        race_id: &race.id,
        candidate_id: &lane.id,
        branch: &lane.branch,
        worktree_path: &lane.worktree_path,
        base_oid: &lane.base_oid,
    }
}

#[cfg(unix)]
fn put_hook(root: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let hooks = root.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join(name);
    std::fs::write(&hook, body).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    hook
}

#[cfg(unix)]
#[test]
fn saving_needs_no_identity_and_runs_no_commit_hook() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    git_in(&root, &["config", "user.useConfigOnly", "true"]);
    for key in ["user.name", "user.email"] {
        git_in(&root, &["config", "--unset-all", key]);
    }
    let ran = root.join(".git").join("pre-commit-ran");
    put_hook(
        &root,
        "pre-commit",
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
    );

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    assert_eq!(
        out(
            &root,
            &["log", "-1", "--format=%an <%ae>", &outcome.saved_refs[0]]
        ),
        "GitPulse <gitpulse@local>"
    );
    assert_filled_work_comes_back(&root, &outcome.saved_refs[0]);
    assert!(!ran.exists(), "the pre-commit hook must not run");
}

#[cfg(unix)]
#[test]
fn a_hook_that_refuses_the_ref_keeps_the_lane_until_it_allows_it() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    let hook = put_hook(
        &root,
        "reference-transaction",
        "#!/bin/sh\n[ \"$1\" = prepared ] || exit 0\nwhile read -r _old _new ref; do\n  case \"$ref\" in\n    refs/waylode/retired/*) echo 'no such refs here' >&2; exit 1 ;;\n  esac\ndone\n",
    );

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "no such refs here");
    assert!(refs_of(&root).is_empty());
    assert_ne!(
        coordinator.get_race(&race.id).unwrap().status,
        RaceStatus::Cancelled
    );

    std::fs::remove_file(hook).unwrap();
    let outcome = cancel(&coordinator, &race, lane);
    assert_gone(&root, lane, &outcome);
    assert_filled_work_comes_back(&root, &outcome.saved_refs[0]);
    assert_eq!(
        coordinator.get_race(&race.id).unwrap().status,
        RaceStatus::Cancelled
    );
}

#[test]
fn a_refusing_gate_keeps_the_lane_and_judges_what_runs() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    let mut asked: Vec<Vec<String>> = Vec::new();
    let mut gate = |argv: &GateArgv<'_>| {
        asked.push(argv.iter().map(|arg| (*arg).to_string()).collect());
        if argv[0] == "update-ref" {
            return Err(CommandError::plain("the policy says no"));
        }
        Ok(())
    };

    let outcomes = coordinator.cancel_race(&race.id, &mut gate).unwrap();

    let outcome = outcomes.iter().find(|o| o.candidate_id == lane.id).unwrap();
    assert_kept(&root, lane, outcome, "the policy says no");
    let update = asked.iter().find(|argv| argv[0] == "update-ref").unwrap();
    assert_eq!(update.len(), 4, "{update:?}");
    assert_eq!(
        update[1],
        format!("{RETIRED_REF_PREFIX}{}/{}/1", race.id, lane.id)
    );
    assert_eq!(update[3], "0".repeat(update[2].len()));
    assert!(
        !asked.iter().flatten().any(|arg| *arg == lane.worktree_path),
        "removal is not even asked for: {asked:?}"
    );
}

#[test]
fn a_file_that_looks_like_a_secret_keeps_the_lane_and_is_named() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let (other, lane) = (&race.candidates[0], &race.candidates[1]);
    fill(other);
    fill(lane);
    let secret = Path::new(&lane.worktree_path).join("deploy.pem");
    std::fs::write(&secret, "key\n").unwrap();

    let outcome = cancel(&coordinator, &race, lane);
    assert_kept(&root, lane, &outcome, "deploy.pem");
    let after = coordinator.get_race(&race.id).unwrap();
    assert_eq!(after.candidates[0].status, CandidateStatus::Retired);
    assert_eq!(
        after.candidates[0].saved_refs.len(),
        1,
        "the lane that went says where its work is, although the cancel is not done"
    );
    assert_eq!(refs_of(&root).len(), 1, "nothing of this lane was saved");

    std::fs::remove_file(secret).unwrap();
    let outcome = cancel(&coordinator, &race, lane);
    assert_gone(&root, lane, &outcome);
    assert_filled_work_comes_back(&root, &outcome.saved_refs[0]);
}

#[test]
fn a_repository_inside_the_lane_keeps_it() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let inner = Path::new(&lane.worktree_path).join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    git_in(&inner, &["init", "-b", "main", "-q"]);
    std::fs::write(inner.join("work.txt"), "only here\n").unwrap();
    commit_all(&inner, "inner work");

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "inner");
    assert!(inner.join("work.txt").exists());
}

#[test]
fn a_list_of_files_that_was_cut_short_keeps_the_lane() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let many = Path::new(&lane.worktree_path).join("many");
    std::fs::create_dir_all(&many).unwrap();
    for number in 0..=MAX_CHANGED_PATHS {
        std::fs::write(many.join(format!("{number}.txt")), "x").unwrap();
    }

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "cut short");
}

#[test]
fn a_retry_finds_its_state_and_adds_newer_work_beside_it() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    git_in(&root, &["worktree", "lock", &lane.worktree_path]);

    let first = cancel(&coordinator, &race, lane);
    assert!(!first.worktree_removed, "{first:?}");
    let saved = out(&root, &["rev-parse", &first.saved_refs[0]]);
    let second = cancel(&coordinator, &race, lane);
    assert_eq!(second.saved_refs, first.saved_refs, "nothing new to save");

    // A later attempt that sees fewer files does not take the place of the first.
    for name in ["staged.txt", "bytes.bin"] {
        std::fs::remove_file(Path::new(&lane.worktree_path).join(name)).unwrap();
    }
    git_in(
        Path::new(&lane.worktree_path),
        &["rm", "-qf", "--cached", "staged.txt"],
    );
    let third = cancel(&coordinator, &race, lane);
    assert_eq!(third.saved_refs.len(), 2, "{third:?}");
    assert_eq!(third.saved_refs[0], first.saved_refs[0]);
    assert_eq!(third.saved_files, FILLED_FILES);
    assert_eq!(out(&root, &["rev-parse", &first.saved_refs[0]]), saved);

    git_in(&root, &["worktree", "unlock", &lane.worktree_path]);
    let last = cancel(&coordinator, &race, lane);
    assert_gone(&root, lane, &last);
    assert_eq!(last.saved_refs, third.saved_refs);
    assert_filled_work_comes_back(&root, &last.saved_refs[0]);
}

#[test]
fn a_lane_without_a_worktree_keeps_its_branch_tip() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let (bare, lane) = (&race.candidates[0], &race.candidates[1]);
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 3 }\n").unwrap();
    commit_all(&at, "agent commit");
    let tip = out(&at, &["rev-parse", "HEAD"]);
    for path in [&bare.worktree_path, &lane.worktree_path] {
        git_in(&root, &["worktree", "remove", "--force", path]);
    }
    git_in(&root, &["branch", "-D", &bare.branch]);

    let outcomes = coordinator.cancel_race(&race.id, &mut allow).unwrap();

    assert_gone(&root, bare, &outcomes[0]);
    assert!(outcomes[0].saved_refs.is_empty(), "nothing was there");
    assert_gone(&root, lane, &outcomes[1]);
    assert_eq!(outcomes[1].saved_files, 0);
    assert_eq!(out(&root, &["rev-parse", &outcomes[1].saved_refs[0]]), tip);
}

#[test]
fn a_lane_that_left_its_branch_keeps_both_lines() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("on-branch.txt"), "branch\n").unwrap();
    commit_all(&at, "on the branch");
    let tip = out(&at, &["rev-parse", "HEAD"]);
    git_in(&at, &["switch", "-q", "--detach", &lane.base_oid]);
    std::fs::write(at.join("detached.txt"), "detached\n").unwrap();
    commit_all(&at, "beside the branch");
    let beside = out(&at, &["rev-parse", "HEAD"]);

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let mut args = vec!["rev-parse"];
    args.extend(outcome.saved_refs.iter().map(String::as_str));
    assert_eq!(out(&root, &args), format!("{beside}\n{tip}"));
}

#[test]
fn a_lane_that_did_nothing_makes_no_ref() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);

    let outcome = cancel(&coordinator, &race, &race.candidates[1]);

    assert_gone(&root, &race.candidates[1], &outcome);
    assert!(outcome.saved_refs.is_empty());
    assert!(refs_of(&root).is_empty());
}

#[test]
fn two_races_with_the_same_candidate_name_do_not_share_a_ref() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let races = [race(&coordinator, &root), race(&coordinator, &root)];
    let mut saved = Vec::new();
    for (number, race) in races.iter().enumerate() {
        let lane = &race.candidates[1];
        assert_eq!(lane.id, races[0].candidates[1].id);
        let text = format!("race {number}\n");
        std::fs::write(Path::new(&lane.worktree_path).join("note.txt"), &text).unwrap();
        let outcome = cancel(&coordinator, race, lane);
        assert_gone(&root, lane, &outcome);
        saved.push((outcome.saved_refs[0].clone(), text));
    }
    assert_ne!(saved[0].0, saved[1].0);
    for (reference, text) in saved {
        assert_eq!(
            git_stdout(&root, &["show", &format!("{reference}:note.txt")]),
            text
        );
    }
}

#[test]
fn a_number_taken_by_someone_else_at_the_same_time_is_not_replaced() {
    let (_dir, root) = repository();
    let base = out(&root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("lib.rs"), "pub fn v() -> i32 { 4 }\n").unwrap();
    commit_all(&root, "work");
    let work = Work {
        oid: out(&root, &["rev-parse", "HEAD"]),
        made_from: None,
    };
    // The other attempt creates its ref after this one chose the number and
    // before this one creates it.
    let keep_against = |prefix: &str, other: &str| {
        let mut asked = 0;
        keep(&root, prefix, &work, &mut |argv: &GateArgv<'_>| {
            asked += 1;
            if asked == 1 {
                git_in(&root, &["update-ref", argv[1], other]);
            }
            Ok(())
        })
        .unwrap();
        saved_refs(&root, prefix)
            .unwrap()
            .into_iter()
            .map(|saved| (saved.number, saved.oid))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        keep_against(&lane_prefix("race", "one"), &base),
        [(1, base.clone()), (2, work.oid.clone())],
        "another state keeps the number, and this one takes the next"
    );
    assert_eq!(
        keep_against(&lane_prefix("race", "two"), &work.oid),
        [(1, work.oid.clone())],
        "the same state is saved already"
    );
}

#[test]
fn every_name_gives_a_legal_ref_of_its_own() {
    let long = "a".repeat(5000);
    let names = [
        "cand-1",
        "",
        ".",
        "..",
        "a..b",
        ".hidden",
        "a.lock",
        "a.lock.lock",
        "A.LOCK",
        "Cand-1",
        "-d",
        "a/b",
        "../../heads/main",
        "a b",
        "a~1",
        "@{0}",
        "a\nb",
        "naïve",
        "日本",
        "x",
        long.as_str(),
        &long[1..],
    ];
    let mut seen = std::collections::HashSet::new();
    for name in names {
        let part = ref_part(name);
        assert!(
            !part.is_empty()
                && part.len() <= MAX_PLAIN_NAME_BYTES
                && !part.starts_with(['.', '-'])
                && !part.contains("..")
                && !part.contains('/')
                && !part.ends_with(".lock"),
            "{name:?} gave {part:?}"
        );
        let reference = format!("{}1", lane_prefix(name, name));
        validate_ref_name(&reference).unwrap_or_else(|e| panic!("{reference}: {}", e.message()));
        assert!(
            seen.insert(part.to_ascii_lowercase()),
            "{name:?} shares {part:?}"
        );
    }
    assert_eq!(ref_part("cand-1"), "cand-1");
    let (_dir, root) = repository();
    for name in names {
        git_in(
            &root,
            &["check-ref-format", &format!("{}1", lane_prefix(name, name))],
        );
    }
}

#[test]
fn cleanups_leave_saved_lanes_alone_and_no_branch_list_has_them() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    let outcome = cancel(&coordinator, &race, lane);
    let reference = &outcome.saved_refs[0];
    let oid = out(&root, &["rev-parse", reference]);

    let far_future = i64::MAX / 2;
    let dropped =
        handoff::sweep_stale_work_refs(&root, far_future, 0, &std::collections::BTreeSet::new())
            .unwrap();
    assert!(dropped.is_empty(), "{dropped:?}");
    git_in(&root, &["reflog", "expire", "--expire=now", "--all"]);
    git_in(&root, &["gc", "--prune=now", "--quiet"]);

    assert_eq!(out(&root, &["rev-parse", reference]), oid);
    assert_eq!(
        out(&root, &["branch", "--all", "--format=%(refname)"]),
        "refs/heads/main"
    );
    assert_filled_work_comes_back(&root, reference);
}

#[test]
fn the_matrix_counts_uncommitted_files_as_they_are_now() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    fill(&race.candidates[1]);

    let matrix = coordinator
        .comparison_matrix_in_repo(&root.to_string_lossy(), &race.id)
        .unwrap();

    let dirty = |id: &str| {
        let row = matrix.rows.iter().find(|r| r.candidate_id == id).unwrap();
        (row.dirty_files, row.dirty_unknown)
    };
    assert_eq!(dirty(&race.candidates[0].id), (0, false));
    assert_eq!(dirty(&race.candidates[1].id), (FILLED_FILES, false));
}
