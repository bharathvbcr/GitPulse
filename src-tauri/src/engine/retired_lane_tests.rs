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

/// An untracked file whose name Git would read as a pattern. Windows allows no `*` in a
/// name; what this one says as a pattern does not even match itself.
const UNTRACKED: &str = if cfg!(windows) {
    "new dir/un[t]racked.txt"
} else {
    "new dir/un*tracked.txt"
};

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
    std::fs::write(at.join(UNTRACKED), "untracked\n").unwrap();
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
        (UNTRACKED, b"untracked\n"),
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
        format!("{RETIRED_REF_PREFIX}{}/{}/1-files", race.id, lane.id)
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
        .promote_winner_on(
            crate::harness::host_route::app_route_for_tests(),
            &race.id,
            &winner.id,
            None,
            false,
            false,
            &mut allow,
        )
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
        unsaved: &lane.unsaved_commits,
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
        format!("{RETIRED_REF_PREFIX}{}/{}/1-files", race.id, lane.id)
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
    let work = Work::committed(out(&root, &["rev-parse", "HEAD"]));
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

/// A lane whose status cannot be read is not a clean lane: not in the table, not
/// in the record of the race, not for a promotion and not for a removal.
#[test]
fn a_lane_with_a_broken_index_is_never_taken_for_a_clean_one() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let root_text = root.to_string_lossy().into_owned();
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("work.txt"), "work\n").unwrap();
    let index = at.join(out(&at, &["rev-parse", "--git-path", "index"]));
    let good = std::fs::read(&index).unwrap();
    std::fs::write(&index, "not an index").unwrap();
    let main = out(&root, &["rev-parse", "main"]);

    let recorded = coordinator
        .record_candidate_run(&race.id, &lane.id, 1, 0.0, None)
        .unwrap();
    assert!(recorded.candidates[1].metrics.dirty_unknown);
    assert!(!recorded.candidates[0].metrics.dirty_unknown);
    let view = recorded.to_view();
    assert!(view.candidates[1].dirty_unknown && !view.candidates[0].dirty_unknown);
    let reread = BestOfNCoordinator::load_for_repo(&root_text)
        .unwrap()
        .get_race(&race.id)
        .unwrap();
    assert!(
        reread.candidates[1].metrics.dirty_unknown,
        "after a restart"
    );
    for matrix in [
        coordinator.comparison_matrix(&race.id).unwrap(),
        coordinator
            .comparison_matrix_in_repo(&root_text, &race.id)
            .unwrap(),
    ] {
        let row = |id: &str| matrix.rows.iter().find(|r| r.candidate_id == id).unwrap();
        assert!(row(&lane.id).dirty_unknown);
        assert!(!row(&race.candidates[0].id).dirty_unknown);
    }

    let error = coordinator
        .promote_winner_on(
            crate::harness::host_route::app_route_for_tests(),
            &race.id,
            &lane.id,
            None,
            false,
            false,
            &mut allow,
        )
        .unwrap_err();
    assert!(
        error.message().contains("couldn't be checked"),
        "{why}",
        why = error.message()
    );
    assert_eq!(out(&root, &["rev-parse", "main"]), main);
    let outcome = cancel(&coordinator, &race, lane);
    assert!(!outcome.worktree_removed && !outcome.branch_deleted);
    assert!(at.join("work.txt").exists() && has_branch(&root, lane));

    std::fs::write(&index, good).unwrap();
    let outcome = cancel(&coordinator, &race, lane);
    assert_gone(&root, lane, &outcome);
    assert_eq!(show(&root, &outcome.saved_refs[0], "work.txt"), "work\n");
}

#[test]
fn a_winner_with_a_change_that_git_does_not_show_is_not_merged_without_it() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("work.txt"), "work\n").unwrap();
    commit_all(&at, "work");
    git_in(&at, &["update-index", "--assume-unchanged", "lib.rs"]);
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 9 }\n").unwrap();
    let main = out(&root, &["rev-parse", "main"]);

    let error = coordinator
        .promote_winner_on(
            crate::harness::host_route::app_route_for_tests(),
            &race.id,
            &lane.id,
            None,
            false,
            false,
            &mut allow,
        )
        .unwrap_err();

    assert!(error.message().contains("lib.rs"), "{error:?}");
    assert_eq!(out(&root, &["rev-parse", "main"]), main);
    assert!(at.is_dir() && has_branch(&root, lane));
}

/// Cancels the race and lets `at_removal` act on `lane` each time its removal is
/// asked for: after the save, before anything is removed.
fn cancel_while(
    coordinator: &BestOfNCoordinator,
    race: &BestOfNRace,
    lane: &CandidateLane,
    at_removal: &mut dyn FnMut(usize),
) -> (RetiredCandidateOutcome, usize) {
    let mut asked = 0;
    let mut gate = |argv: &GateArgv<'_>| {
        if argv[0] == "worktree" && argv.iter().any(|arg| *arg == lane.worktree_path) {
            asked += 1;
            at_removal(asked);
        }
        Ok(())
    };
    let outcome = coordinator
        .cancel_race(&race.id, &mut gate)
        .expect("cancel race")
        .into_iter()
        .find(|outcome| outcome.candidate_id == lane.id)
        .expect("an outcome for the lane");
    (outcome, asked)
}

fn show(root: &Path, reference: &str, path: &str) -> String {
    git_stdout(root, &["show", &format!("{reference}:{path}")])
}

fn files_at(root: &Path, reference: &str) -> Vec<String> {
    out(root, &["ls-tree", "-r", "--name-only", reference])
        .lines()
        .map(str::to_string)
        .collect()
}

/// What the hook changes in the lane is part of what the lane held, and the
/// hook runs once however many rounds that takes.
#[cfg(unix)]
#[test]
fn a_pre_remove_hook_runs_once_and_what_it_writes_is_saved() {
    let (_dir, root) = repository();
    crate::test_support::trust_repo(&root);
    let hooks = r#"{"worktree":{"pre_remove":["echo down >> teardown.txt"]}}"#;
    std::fs::create_dir_all(root.join(".gitpulse")).unwrap();
    std::fs::write(root.join(".gitpulse/hooks.json"), hooks).unwrap();
    crate::engine::approve_worktree_hooks(&root, hooks).unwrap();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];

    assert_gone(&root, lane, &cancel(&coordinator, &race, lane));

    let saved = saved_lane(&root, &to_save(&race, lane)).unwrap();
    let written: Vec<String> = saved
        .refs
        .iter()
        .filter(|name| files_at(&root, name).contains(&"teardown.txt".to_string()))
        .map(|name| show(&root, name, "teardown.txt"))
        .collect();
    assert_eq!(written, ["down\n"], "{saved:?}");
}

#[test]
fn a_file_written_between_the_save_and_the_removal_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    fill(lane);
    let at = PathBuf::from(&lane.worktree_path);

    let (outcome, asked) = cancel_while(&coordinator, &race, lane, &mut |time| {
        if time == 1 {
            // Another edit of a file that was changed already, of the same size.
            std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 7 }\n").unwrap();
            std::fs::write(at.join("late.txt"), "late\n").unwrap();
        }
    });

    assert_gone(&root, lane, &outcome);
    assert_eq!(asked, 2, "looked again, and asked again");
    let last = outcome.saved_refs.last().unwrap();
    assert_eq!(outcome.saved_refs.len(), 2, "{outcome:?}");
    assert_eq!(show(&root, last, "late.txt"), "late\n");
    assert_eq!(show(&root, last, "lib.rs"), "pub fn v() -> i32 { 7 }\n");
    assert_filled_work_comes_back(&root, &outcome.saved_refs[0]);
}

#[test]
fn a_commit_made_between_the_save_and_the_removal_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    let mut late = String::new();

    let (outcome, _) = cancel_while(&coordinator, &race, lane, &mut |time| {
        if time == 1 {
            // Changes no file and not the index.
            git_in(&at, &["commit", "-q", "--allow-empty", "-m", "late"]);
            late = out(&at, &["rev-parse", "HEAD"]);
        }
    });

    assert_gone(&root, lane, &outcome);
    assert_eq!(outcome.saved_refs.len(), 1, "{outcome:?}");
    assert_eq!(out(&root, &["rev-parse", &outcome.saved_refs[0]]), late);
}

#[test]
fn a_lane_that_keeps_changing_stays() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);

    let (outcome, asked) = cancel_while(&coordinator, &race, lane, &mut |time| {
        std::fs::write(at.join(format!("{time}.txt")), "more\n").unwrap();
    });

    assert_eq!(asked, MAX_ROUNDS);
    assert_kept(&root, lane, &outcome, "kept changing");
    // Put back as a working worktree, with nothing of ours in it.
    assert_eq!(
        out(&at, &["status", "--porcelain=v1", "-u"]),
        "?? 1.txt\n?? 2.txt\n?? 3.txt"
    );
    assert_eq!(
        outcome.saved_refs.len(),
        MAX_ROUNDS - 1,
        "what was saved is named although the lane stays: {outcome:?}"
    );
}

#[test]
fn only_a_change_that_would_be_saved_counts_as_one() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::create_dir(at.join("logs")).unwrap();
    std::fs::write(at.join("logs/a.ignored"), "1\n").unwrap();

    let (outcome, asked) = cancel_while(&coordinator, &race, lane, &mut |time| {
        std::fs::write(at.join("logs/a.ignored"), "longer\n").unwrap();
        if time == 1 {
            // Git lists this folder as ignored while all in it is.
            std::fs::write(at.join("logs/kept.txt"), "kept\n").unwrap();
        }
    });

    assert_gone(&root, lane, &outcome);
    assert_eq!(asked, 2);
    assert_eq!(
        files_at(&root, &outcome.saved_refs[0]).len(),
        5,
        "{outcome:?}"
    );
    assert_eq!(
        show(&root, &outcome.saved_refs[0], "logs/kept.txt"),
        "kept\n"
    );
}

#[test]
fn a_commit_that_goes_with_the_branch_is_saved_from_what_git_deleted() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("work.txt"), "work\n").unwrap();
    commit_all(&at, "work");
    let seen = out(&at, &["rev-parse", "HEAD"]);
    std::fs::write(at.join("later.txt"), "later\n").unwrap();
    commit_all(&at, "later");
    let later = out(&at, &["rev-parse", "HEAD"]);
    let path = lane.worktree_path.as_str();
    git_in(&root, &["worktree", "remove", "--force", path]);
    let branch = format!("refs/heads/{}", lane.branch);
    git_in(&root, &["update-ref", &branch, &seen]);
    let lane_to_save = to_save(&race, lane);

    let mut unsaved = None;
    delete_lane_branch(
        &root,
        &lane_to_save,
        &mut unsaved,
        &mut allow,
        &mut |argv| {
            // Made after the tip was saved, before Git deletes the branch.
            git_in(&root, &["update-ref", &branch, &later]);
            git_captured(&root, argv)
        },
    )
    .unwrap();
    assert_eq!(unsaved, None);

    assert!(!has_branch(&root, lane));
    let saved = saved_lane(&root, &lane_to_save).unwrap();
    let last = saved.refs.last().unwrap();
    assert_eq!(out(&root, &["rev-parse", last]), later);
}

#[test]
fn a_winners_commit_after_the_landing_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let winner = &race.candidates[0];
    let at = PathBuf::from(&winner.worktree_path);
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
    commit_all(&at, "winner");
    let mut late = String::new();
    let mut gate = |argv: &GateArgv<'_>| {
        if late.is_empty()
            && argv[0] == "worktree"
            && argv.iter().any(|arg| *arg == winner.worktree_path)
        {
            std::fs::write(at.join("late.txt"), "late\n").unwrap();
            commit_all(&at, "after the landing");
            late = out(&at, &["rev-parse", "HEAD"]);
        }
        Ok(())
    };

    let report = coordinator
        .promote_winner_on(
            crate::harness::host_route::app_route_for_tests(),
            &race.id,
            &winner.id,
            None,
            true,
            false,
            &mut gate,
        )
        .expect("promote");

    assert!(report.merge.worktree_removed && report.merge.branch_deleted);
    assert!(!root.join("late.txt").exists(), "it did not land");
    let after = coordinator.get_race(&race.id).unwrap();
    let [reference] = after.candidates[0].saved_refs.as_slice() else {
        panic!("the winner's lane says where it is: {after:?}");
    };
    assert_eq!(out(&root, &["rev-parse", reference]), late);
}

#[test]
fn a_winner_with_nothing_after_the_landing_makes_no_ref() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let winner = &race.candidates[0];
    let at = PathBuf::from(&winner.worktree_path);
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
    commit_all(&at, "winner");

    let report = coordinator
        .promote_winner_on(
            crate::harness::host_route::app_route_for_tests(),
            &race.id,
            &winner.id,
            None,
            true,
            false,
            &mut allow,
        )
        .expect("promote");

    assert!(report.merge.worktree_removed && report.merge.branch_deleted);
    assert!(refs_of(&root).is_empty());
}

#[test]
fn commits_inside_a_submodule_keep_the_lane() {
    let (_dir, root) = repository();
    let (_other_dir, other) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(
        &at,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            other.to_str().unwrap(),
            "sub",
        ],
    );
    commit_all(&at, "add a submodule");
    let sub = at.join("sub");
    std::fs::write(sub.join("only-here.txt"), "x\n").unwrap();
    git_in(&sub, &["add", "-A"]);
    git_in(
        &sub,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "only here",
        ],
    );

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "submodules");
    assert!(sub.join("only-here.txt").exists());
}

#[test]
fn a_submodule_that_status_is_told_to_ignore_keeps_the_lane() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    let inner = at.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    git_in(&inner, &["init", "-b", "main", "-q"]);
    std::fs::write(inner.join("work.txt"), "1\n").unwrap();
    commit_all(&inner, "inner work");
    std::fs::write(
        at.join(".gitmodules"),
        "[submodule \"inner\"]\n\tpath = inner\n\turl = ./inner\n\tignore = all\n",
    )
    .unwrap();
    commit_all(&at, "a repository as a submodule");
    std::fs::write(inner.join("work.txt"), "2\n").unwrap();
    assert_eq!(out(&at, &["status", "--porcelain=v1", "-u"]), "", "hidden");

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "inner");
}

#[test]
fn a_rebase_merge_or_bisect_under_way_keeps_the_lane_until_it_is_over() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(&at, &["branch", "side"]);
    std::fs::write(at.join("one.txt"), "1\n").unwrap();
    commit_all(&at, "one");
    git_in(&at, &["switch", "-q", "side"]);
    std::fs::write(at.join("two.txt"), "2\n").unwrap();
    commit_all(&at, "two");
    git_in(&at, &["switch", "-q", &lane.branch]);

    git_in(&at, &["merge", "-q", "--no-ff", "--no-commit", "side"]);
    assert_kept(
        &root,
        lane,
        &cancel(&coordinator, &race, lane),
        "a merge is",
    );
    git_in(&at, &["merge", "--abort"]);

    git_in(&at, &["bisect", "start"]);
    assert_kept(
        &root,
        lane,
        &cancel(&coordinator, &race, lane),
        "a bisect is",
    );
    git_in(&at, &["bisect", "reset"]);

    let record = PathBuf::from(out(&at, &["rev-parse", "--absolute-git-dir"]));
    std::fs::create_dir(record.join("rebase-merge")).unwrap();
    std::fs::write(record.join("rebase-merge/autostash"), "0\n").unwrap();
    assert_kept(
        &root,
        lane,
        &cancel(&coordinator, &race, lane),
        "a rebase is",
    );
    std::fs::remove_dir_all(record.join("rebase-merge")).unwrap();

    assert_gone(&root, lane, &cancel(&coordinator, &race, lane));
}

#[test]
fn edits_that_git_was_told_not_to_look_for_are_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(
        &at,
        &["update-index", "--assume-unchanged", "lib.rs", ".gitignore"],
    );
    git_in(&at, &["update-index", "--skip-worktree", "old.txt"]);
    std::fs::write(at.join("lib.rs"), "pub fn v() -> i32 { 5 }\n").unwrap();
    std::fs::write(at.join("old.txt"), "hidden edit\n").unwrap();
    assert_eq!(out(&at, &["status", "--porcelain=v1", "-u"]), "", "hidden");

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let reference = &outcome.saved_refs[0];
    assert_eq!(
        show(&root, reference, "lib.rs"),
        "pub fn v() -> i32 { 5 }\n"
    );
    assert_eq!(show(&root, reference, "old.txt"), "hidden edit\n");
    assert_eq!(outcome.saved_files, 2, "the unchanged one does not count");
}

/// Commits `in/` and `out/` and leaves only `in/` checked out.
fn make_sparse(at: &Path) {
    for folder in ["in", "out"] {
        std::fs::create_dir(at.join(folder)).unwrap();
        std::fs::write(at.join(folder).join("file.txt"), "x\n").unwrap();
    }
    commit_all(at, "two folders");
    git_in(at, &["sparse-checkout", "set", "--cone", "in"]);
    assert!(!at.join("out").exists());
}

#[test]
fn a_sparse_lane_goes_and_its_absent_files_are_no_deletions() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    make_sparse(&at);
    let head = out(&at, &["rev-parse", "HEAD"]);

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    assert_eq!(outcome.saved_files, 0);
    assert_eq!(out(&root, &["rev-parse", &outcome.saved_refs[0]]), head);
}

#[test]
fn a_new_file_outside_the_sparse_checkout_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    make_sparse(&at);
    std::fs::create_dir(at.join("out")).unwrap();
    std::fs::write(at.join("out/new.txt"), "new\n").unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let reference = &outcome.saved_refs[0];
    assert_eq!(show(&root, reference, "out/new.txt"), "new\n");
    assert_eq!(show(&root, reference, "out/file.txt"), "x\n");
    assert_eq!(outcome.saved_files, 1);
}

#[test]
fn a_staged_version_that_is_not_on_the_disk_gets_a_ref_of_its_own() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("lib.rs"), "staged\n").unwrap();
    git_in(&at, &["add", "lib.rs"]);
    std::fs::write(at.join("lib.rs"), "on the disk\n").unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let prefix = format!("{RETIRED_REF_PREFIX}{}/{}/", race.id, lane.id);
    assert_eq!(
        outcome.saved_refs,
        [format!("{prefix}1-files"), format!("{prefix}2-staged")]
    );
    assert_eq!(
        show(&root, &outcome.saved_refs[0], "lib.rs"),
        "on the disk\n"
    );
    assert_eq!(show(&root, &outcome.saved_refs[1], "lib.rs"), "staged\n");
    assert_eq!(outcome.saved_files, 1);
}

#[test]
fn staged_work_whose_file_is_as_committed_is_not_called_a_saved_file() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    let committed = std::fs::read(at.join("lib.rs")).unwrap();
    std::fs::write(at.join("lib.rs"), "staged\n").unwrap();
    git_in(&at, &["add", "lib.rs"]);
    std::fs::write(at.join("lib.rs"), committed).unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let [reference] = outcome.saved_refs.as_slice() else {
        panic!("{outcome:?}");
    };
    assert!(reference.ends_with("/1-staged"), "{reference}");
    assert_eq!(show(&root, reference, "lib.rs"), "staged\n");
    assert_eq!(outcome.saved_files, 0);
}

#[test]
fn a_secret_that_is_only_staged_keeps_the_lane() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("deploy.pem"), "key\n").unwrap();
    git_in(&at, &["add", "deploy.pem"]);
    std::fs::remove_file(at.join("deploy.pem")).unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert_kept(&root, lane, &outcome, "deploy.pem");
    assert!(refs_of(&root).is_empty());
}

#[test]
fn new_files_that_were_deleted_again_do_not_hold_the_lane() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("staged-new.txt"), "only staged\n").unwrap();
    git_in(&at, &["add", "staged-new.txt"]);
    std::fs::write(at.join("intended.txt"), "x\n").unwrap();
    git_in(&at, &["add", "--intent-to-add", "intended.txt"]);
    git_in(&at, &["mv", "lib.rs", "renamed.rs"]);
    for name in ["staged-new.txt", "intended.txt", "renamed.rs"] {
        std::fs::remove_file(at.join(name)).unwrap();
    }

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let [files, staged] = outcome.saved_refs.as_slice() else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        files_at(&root, files),
        [".gitignore", ".waylode/ci.toml", "old.txt"]
    );
    assert_eq!(show(&root, staged, "staged-new.txt"), "only staged\n");
    assert_eq!(
        show(&root, staged, "renamed.rs"),
        "pub fn v() -> i32 { 1 }\n"
    );
}

#[test]
fn a_lane_whose_folder_was_deleted_keeps_its_detached_commit_and_staged_work() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(&at, &["switch", "-q", "--detach"]);
    std::fs::write(at.join("detached.txt"), "detached\n").unwrap();
    commit_all(&at, "on no branch");
    let head = out(&at, &["rev-parse", "HEAD"]);
    std::fs::write(at.join("staged.txt"), "staged\n").unwrap();
    git_in(&at, &["add", "staged.txt"]);
    std::fs::remove_dir_all(&at).unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    let [reference] = outcome.saved_refs.as_slice() else {
        panic!("{outcome:?}");
    };
    assert_eq!(out(&root, &["rev-parse", &format!("{reference}^")]), head);
    assert_eq!(show(&root, reference, "staged.txt"), "staged\n");
}

#[test]
fn a_race_record_that_cannot_be_written_names_the_refs() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    fill(&race.candidates[1]);
    let mut record = PathBuf::new();
    for folder in ["waylode", "gitpulse"] {
        let file = root
            .join(".git")
            .join(folder)
            .join("races")
            .join(format!("{}.json", race.id));
        if file.exists() {
            record = file;
        }
    }
    std::fs::remove_file(&record).expect("the race has a record");
    std::fs::create_dir(&record).unwrap();
    std::fs::write(record.join("in-the-way"), "").unwrap();

    let error = coordinator
        .cancel_race(&race.id, &mut allow)
        .expect_err("the record cannot be written");

    let refs = refs_of(&root);
    assert_eq!(refs.len(), 1);
    assert!(error.message().contains(&refs[0]), "{}", error.message());
}

#[test]
fn the_number_of_files_comes_from_what_was_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let (claims, renames) = (&race.candidates[0], &race.candidates[1]);
    git_in(
        Path::new(&claims.worktree_path),
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "work\n\nWaylode-Files: 99",
        ],
    );
    git_in(
        Path::new(&renames.worktree_path),
        &["mv", "lib.rs", "renamed.rs"],
    );

    let outcomes = coordinator.cancel_race(&race.id, &mut allow).unwrap();

    assert_eq!(outcomes[0].saved_refs.len(), 1);
    assert_eq!(outcomes[0].saved_files, 0, "a commit message is no count");
    assert_eq!(outcomes[1].saved_files, 1, "a renamed file is one file");
}

/// A lane whose files cannot go back, since `late.txt` came while its old path
/// was taken again. Returns where they are and what was said.
fn stuck_lane(root: &Path, race: &BestOfNRace, lane: &CandidateLane) -> (PathBuf, String) {
    let place = PathBuf::from(&lane.worktree_path);
    let aside = std::cell::RefCell::new(PathBuf::new());
    let error = save_and_remove_worktree_with(
        &root.to_string_lossy(),
        root,
        &to_save(race, lane),
        true,
        &mut Duration::default(),
        &mut allow,
        &|at| {
            if !place.exists() {
                std::fs::write(at.join("late.txt"), "late\n").unwrap();
                std::fs::create_dir(&place).unwrap();
                std::fs::write(place.join("in-the-way"), "").unwrap();
                *aside.borrow_mut() = at.to_path_buf();
            }
            Ok(Vec::new())
        },
    )
    .expect_err("it cannot be put back");
    (aside.into_inner(), error)
}

#[test]
fn a_lane_that_cannot_be_put_back_says_where_it_is_and_is_never_retired() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let place = PathBuf::from(&lane.worktree_path);

    let (aside, error) = stuck_lane(&root, &race, lane);

    let name = aside.file_name().unwrap().to_str().unwrap();
    assert!(error.contains("could not be put back"), "{error}");
    assert!(error.contains(name), "names {name}: {error}");
    for _ in 0..2 {
        let outcome = cancel(&coordinator, &race, lane);
        assert!(
            !outcome.worktree_removed && !outcome.branch_deleted,
            "{outcome:?}"
        );
        let error = outcome.error.unwrap();
        assert!(error.contains(name), "{error}");
        assert!(aside.join("late.txt").exists() && has_branch(&root, lane));
    }

    // Not even when nothing is at its path and Git has forgotten it.
    let record = find_own_worktree_record(&root, &lane.worktree_path)
        .unwrap()
        .unwrap();
    let away = root.join(".git").join("record-kept-by-the-test");
    std::fs::rename(&record, &away).unwrap();
    std::fs::remove_dir_all(&place).unwrap();
    let outcome = cancel(&coordinator, &race, lane);
    assert!(!outcome.worktree_removed, "{outcome:?}");
    assert!(aside.join("late.txt").exists());
    std::fs::rename(&away, &record).unwrap();

    let outcome = cancel(&coordinator, &race, lane);
    assert_gone(&root, lane, &outcome);
    assert_eq!(
        show(&root, &outcome.saved_refs[0], "late.txt"),
        "late\n",
        "it went back, and what came late is saved"
    );
}

/// A program that works in `at` until [`end`].
fn program_in(at: &Path) -> std::process::Child {
    use crate::procguard::LockedSpawn;
    std::process::Command::new("git")
        .args(["hash-object", "--stdin"])
        .current_dir(at)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn_locked()
        .unwrap()
}

fn end(mut program: std::process::Child) {
    drop(program.stdin.take());
    program.wait().unwrap();
}

#[test]
fn a_program_that_stays_in_the_lane_keeps_it_and_is_named_once_the_time_is_up() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let program = program_in(Path::new(&lane.worktree_path));
    let mut wait = IN_USE_POLL * 2;

    let kept = retire_lane(
        &root.to_string_lossy(),
        &to_save(&race, lane),
        &mut wait,
        &mut |argv: &GateArgv<'_>| panic!("asked for {argv:?}"),
    );

    assert!(!kept.worktree_removed && !kept.branch_deleted, "{kept:?}");
    let error = kept.errors.join("; ");
    assert!(error.contains("a program is still running"), "{error}");
    assert!(error.contains(&format!("pid {}", program.id())), "{error}");
    assert!(wait.is_zero(), "the time was used, and is used up");
    assert!(Path::new(&lane.worktree_path).is_dir());
    end(program);
    assert_gone(&root, lane, &cancel(&coordinator, &race, lane));
}

/// As the app's own Git commands are, when an agent has just ended.
#[test]
fn a_program_that_ends_soon_is_waited_for() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let program = program_in(Path::new(&lane.worktree_path));
    let pid = i32::try_from(program.id()).unwrap();
    let program = std::cell::RefCell::new(Some(program));
    let seen = std::cell::Cell::new(0);

    let removed = save_and_remove_worktree_with(
        &root.to_string_lossy(),
        &root,
        &to_save(&race, lane),
        true,
        &mut Duration::from_secs(60),
        &mut allow,
        &|at| {
            let found = crate::sysload::procscan::working_in(at)?;
            if found.contains(&pid) {
                seen.set(seen.get() + 1);
                // It ends because it was seen, and leaves something behind.
                std::fs::write(at.join("last.txt"), "last\n").unwrap();
                if let Some(program) = program.borrow_mut().take() {
                    end(program);
                }
            }
            Ok(found)
        },
    );

    assert!(removed.is_ok(), "{removed:?}");
    assert_eq!(seen.get(), 1, "it was there, and then it was not");
    assert!(!Path::new(&lane.worktree_path).exists());
    let saved = saved_lane(&root, &to_save(&race, lane)).unwrap();
    assert_eq!(show(&root, &saved.refs[0], "last.txt"), "last\n");
}

/// It comes after the lane was found free, so the look under the lock sees it: on Unix
/// in the folder the lane was moved to, on Windows in its own place, since a folder that a
/// program works in cannot be moved there.
#[test]
fn a_program_that_comes_late_puts_the_lane_back_for_another_round() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let place = PathBuf::from(&lane.worktree_path);
    // The program, and whether the look under the lock saw it.
    let program = std::cell::RefCell::new(None::<(std::process::Child, bool)>);
    let late = std::cell::Cell::new(0);
    let look = |at: &Path, comes: usize| -> Result<Vec<i32>, String> {
        let running = program.borrow_mut().take();
        if let Some((started, false)) = running {
            assert_eq!(place.exists(), cfg!(windows), "where the lane is now");
            let found = crate::sysload::procscan::working_in(at)?;
            let pid = i32::try_from(started.id()).unwrap();
            assert!(found.contains(&pid), "{found:?}");
            *program.borrow_mut() = Some((started, true));
            return Ok(found);
        }
        if let Some((seen, _)) = running {
            end(seen);
        }
        let found = crate::sysload::procscan::working_in(at)?;
        if late.get() < comes {
            late.set(late.get() + 1);
            *program.borrow_mut() = Some((program_in(at), false));
        }
        Ok(found)
    };
    let remove = |comes: usize| {
        late.set(0);
        save_and_remove_worktree_with(
            &root.to_string_lossy(),
            &root,
            &to_save(&race, lane),
            true,
            &mut Duration::default(),
            &mut allow,
            &|at| look(at, comes),
        )
    };

    let error = remove(MAX_ROUNDS).expect_err("one came every time");
    assert!(error.contains("a program is still running"), "{error}");
    assert_eq!(late.get(), MAX_ROUNDS, "every round was used");
    assert!(place.is_dir(), "it is back");

    let removed = remove(1);
    assert!(removed.is_ok(), "{removed:?}");
    assert!(!place.exists());
}

/// Windows moves no folder that a program works in, so one that is in the lane's folder
/// while it is set aside holds it there. The files stay, and go back once it has ended.
#[cfg(windows)]
#[test]
fn a_program_that_holds_the_set_aside_lane_keeps_its_files_there_until_it_ends() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let place = PathBuf::from(&lane.worktree_path);
    let held = std::cell::RefCell::new(None::<(std::process::Child, PathBuf)>);
    let remove = |working_in: WorkingIn<'_>| {
        save_and_remove_worktree_with(
            &root.to_string_lossy(),
            &root,
            &to_save(&race, lane),
            true,
            &mut Duration::default(),
            &mut allow,
            working_in,
        )
    };

    let error = remove(&|at| {
        if !place.exists() && held.borrow().is_none() {
            std::fs::write(at.join("late.txt"), "late\n").unwrap();
            *held.borrow_mut() = Some((program_in(at), at.to_path_buf()));
        }
        crate::sysload::procscan::working_in(at)
    })
    .expect_err("it cannot be put back");

    let (program, aside) = held.into_inner().expect("it was set aside");
    let name = aside.file_name().unwrap().to_str().unwrap();
    assert!(error.contains("could not be put back"), "{error}");
    assert!(error.contains(name), "names {name}: {error}");
    assert!(!place.exists() && aside.join("late.txt").exists());
    assert!(has_branch(&root, lane));

    end(program);
    let removed = remove(&crate::sysload::procscan::working_in);
    assert!(removed.is_ok(), "{removed:?}");
    assert!(!place.exists() && !aside.exists());
    let saved = saved_lane(&root, &to_save(&race, lane)).unwrap();
    assert_eq!(show(&root, &saved.refs[0], "late.txt"), "late\n");
}

#[test]
fn a_process_table_that_cannot_be_read_keeps_the_lane() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];

    let error = save_and_remove_worktree_with(
        &root.to_string_lossy(),
        &root,
        &to_save(&race, lane),
        true,
        &mut Duration::default(),
        &mut |argv: &GateArgv<'_>| panic!("asked for {argv:?}"),
        &|_| Err("the table grew".into()),
    )
    .unwrap_err();

    assert!(error.contains("the table grew"), "{error}");
    assert!(Path::new(&lane.worktree_path).is_dir());
}

#[test]
fn a_commit_that_lost_its_branch_holds_the_lane_until_it_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    std::fs::write(at.join("later.txt"), "later\n").unwrap();
    commit_all(&at, "later");
    let later = out(&at, &["rev-parse", "HEAD"]);
    git_in(
        &root,
        &["worktree", "remove", "--force", &lane.worktree_path],
    );
    let branch = format!("refs/heads/{}", lane.branch);
    git_in(&root, &["update-ref", &branch, &lane.base_oid]);
    let mut refuse = |argv: &GateArgv<'_>| {
        if argv[0] == "update-ref" {
            return Err(CommandError::plain("the policy says no"));
        }
        Ok(())
    };
    let mut unsaved = None;
    let error = delete_lane_branch(
        &root,
        &to_save(&race, lane),
        &mut unsaved,
        &mut refuse,
        &mut |argv| {
            git_in(&root, &["update-ref", &branch, &later]);
            git_captured(&root, argv)
        },
    )
    .unwrap_err();
    assert!(error.contains(&later), "{error}");
    assert_eq!(unsaved.as_ref(), Some(&later));

    let mut next = lane.clone();
    next.unsaved_commits.extend(unsaved);
    let root_text = root.to_string_lossy();
    let refused = retire_lane(
        &root_text,
        &to_save(&race, &next),
        &mut Duration::default(),
        &mut refuse,
    );
    assert!(!refused.branch_deleted, "{refused:?}");
    let done = retire_lane(
        &root_text,
        &to_save(&race, &next),
        &mut Duration::default(),
        &mut allow,
    );
    assert!(done.worktree_removed && done.branch_deleted, "{done:?}");
    assert_eq!(out(&root, &["rev-parse", &done.saved.refs[0]]), later);
}

#[test]
fn a_deleted_commit_that_git_did_not_name_is_said_and_not_passed_over() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[0];
    let base = &lane.base_oid;
    let said = format!("Deleted branch x (was {}).\n", &base[..9]);
    assert_eq!(deleted_branch_tip(&root, &said).as_ref(), Some(base));
    for unclear in ["", "Deleted branch x.", "Deleted branch x (was 0000000)."] {
        assert_eq!(deleted_branch_tip(&root, unclear), None, "{unclear}");
    }

    let error = save_deleted_tip(
        &root,
        &to_save(&race, lane),
        base,
        None,
        &mut None,
        &mut allow,
    )
    .unwrap_err();

    assert!(error.contains("did not say"), "{error}");
}

#[test]
fn the_command_that_brings_a_branch_back_is_quoted_for_a_shell() {
    let (_dir, root) = repository();
    let base = out(&root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("later.txt"), "later\n").unwrap();
    commit_all(&root, "made just before");
    let later = out(&root, &["rev-parse", "HEAD"]);
    let lane = LaneToSave {
        race_id: "race",
        candidate_id: "lane",
        branch: "x;y",
        worktree_path: "",
        base_oid: &base,
        unsaved: &[],
    };
    let mut unsaved = None;
    let error = save_deleted_tip(
        &root,
        &lane,
        &base,
        Some(later.clone()),
        &mut unsaved,
        &mut |_| Err("refused".into()),
    )
    .unwrap_err();
    assert!(
        error.ends_with(&format!("run: git branch 'x;y' {later}")),
        "{error}"
    );
    assert_eq!(unsaved, Some(later));
}

#[test]
fn a_commit_that_only_a_ref_of_the_worktree_holds_is_saved() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(&at, &["switch", "-q", "--detach"]);
    std::fs::write(at.join("own.txt"), "own\n").unwrap();
    commit_all(&at, "held by a ref of the worktree");
    let own = out(&at, &["rev-parse", "HEAD"]);
    git_in(&at, &["update-ref", "refs/worktree/kept/one", &own]);
    git_in(&at, &["switch", "-q", &lane.branch]);
    git_in(&at, &["update-ref", "refs/worktree/known", "HEAD"]);

    let outcome = cancel(&coordinator, &race, lane);

    assert_gone(&root, lane, &outcome);
    assert_eq!(outcome.saved_refs.len(), 1, "{outcome:?}");
    assert_eq!(out(&root, &["rev-parse", &outcome.saved_refs[0]]), own);
}

#[test]
fn refs_of_a_worktree_whose_folder_is_gone_keep_its_record() {
    let (_dir, root) = repository();
    let coordinator = BestOfNCoordinator::new();
    let race = race(&coordinator, &root);
    let lane = &race.candidates[1];
    let at = PathBuf::from(&lane.worktree_path);
    git_in(&at, &["update-ref", "refs/worktree/kept", "HEAD"]);
    std::fs::remove_dir_all(&at).unwrap();

    let outcome = cancel(&coordinator, &race, lane);

    assert!(!outcome.worktree_removed, "{outcome:?}");
    assert!(outcome.error.unwrap().contains("refs of its own: kept"));
    assert!(still_listed(&root, &lane.worktree_path).unwrap());
}
