//! Repositories that are legal but unusual: a tag named like the branch, a
//! remote whose name contains a slash, a branch called `release/HEAD`, a
//! shallow clone. Each case runs the real engine over a real repository and
//! checks what the parsers concluded.

mod common;
use common::{run_git, trust_repo};
use std::collections::HashSet;
use std::path::Path;
use waylode_lib::engine::{remotes, GitReader};
use waylode_lib::graph::{
    collapse_linear_runs, list_ref_decorations, simplify_history_reporting, LaneSolver, RefKind,
    RefScope, UNKNOWN_PARENT,
};
use waylode_lib::storage::commit_graph::{inspect, CommitGraphState};

fn repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    trust_repo(dir.path());
    dir
}

fn path(dir: &Path) -> &str {
    dir.to_str().expect("utf8 path")
}

/// With branch `main` and tag `main`, `symbolic-ref --short HEAD` prints
/// `heads/main`, which matched no branch: the graph lost its HEAD chip.
#[test]
fn a_tag_named_like_the_branch_keeps_the_head_chip() {
    let dir = repo();
    run_git(dir.path(), &["tag", "main"]);

    let listing = list_ref_decorations(path(dir.path()), RefScope::Named).expect("decorations");
    let head: Vec<_> = listing
        .decorations
        .iter()
        .filter(|d| d.kind == RefKind::Local && d.is_head)
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(head, ["main"], "{:?}", listing.decorations);
    assert_eq!(
        GitReader::current_branch(path(dir.path())).expect("current branch"),
        Some("main".to_string())
    );
}

/// A remote named `team/fork` owns `refs/remotes/team/fork/main`; reading the
/// first path segment attributed it to a remote called `team`, which does not
/// exist.
#[test]
fn a_remote_with_a_slash_in_its_name_owns_its_branches() {
    let dir = repo();
    run_git(
        dir.path(),
        &["remote", "add", "team/fork", "/nonexistent/fork.git"],
    );
    run_git(
        dir.path(),
        &["update-ref", "refs/remotes/team/fork/main", "HEAD"],
    );

    let branches = GitReader::list_branches(path(dir.path())).expect("branches");
    let fork = branches
        .iter()
        .find(|b| b.is_remote && b.name == "team/fork/main")
        .unwrap_or_else(|| panic!("remote branch missing: {branches:?}"));
    assert_eq!(fork.remote_name.as_deref(), Some("team/fork"));

    let listing = list_ref_decorations(path(dir.path()), RefScope::Named).expect("decorations");
    let decoration = listing
        .decorations
        .iter()
        .find(|d| d.kind == RefKind::Remote && d.name == "team/fork/main")
        .expect("remote decoration");
    assert_eq!(decoration.remote.as_deref(), Some("team/fork"));

    let listed = remotes::list(path(dir.path())).expect("remotes");
    let count = |name: &str| {
        listed
            .remotes
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.tracking_branches)
    };
    assert_eq!(count("team/fork"), Some(1));
    assert_eq!(count("team"), None, "a remote called `team` was invented");
}

/// Only a remote's own `HEAD` pointer is hidden. A branch called
/// `release/HEAD` ended in "/HEAD" and disappeared, locally and on a remote.
#[test]
fn a_branch_named_release_head_is_listed_and_the_remote_pointer_is_not() {
    let dir = repo();
    run_git(
        dir.path(),
        &["remote", "add", "origin", "/nonexistent/origin.git"],
    );
    run_git(
        dir.path(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    run_git(
        dir.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    run_git(
        dir.path(),
        &["update-ref", "refs/remotes/origin/release/HEAD", "HEAD"],
    );
    run_git(dir.path(), &["branch", "release/HEAD"]);

    let branches = GitReader::list_branches(path(dir.path())).expect("branches");
    let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
    assert!(
        names.contains(&"release/HEAD"),
        "local branch hidden: {names:?}"
    );
    assert!(
        names.contains(&"origin/release/HEAD"),
        "remote branch hidden: {names:?}"
    );
    assert!(
        !names.contains(&"origin/HEAD"),
        "the remote pointer is not a branch: {names:?}"
    );

    let listing = list_ref_decorations(path(dir.path()), RefScope::Named).expect("decorations");
    let decorated: Vec<&str> = listing
        .decorations
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    assert!(decorated.contains(&"release/HEAD"), "{decorated:?}");
    assert!(decorated.contains(&"origin/release/HEAD"), "{decorated:?}");
    assert!(!decorated.contains(&"origin/HEAD"), "{decorated:?}");
}

/// A branch the writers would refuse to name in a command is still the branch
/// HEAD is on: the graph shows it.
#[test]
fn a_branch_with_parentheses_still_carries_the_head_chip() {
    let dir = repo();
    run_git(dir.path(), &["checkout", "-q", "-b", "fix(ui)"]);

    let listing = list_ref_decorations(path(dir.path()), RefScope::Named).expect("decorations");
    assert!(
        listing
            .decorations
            .iter()
            .any(|d| d.is_head && d.name == "fix(ui)"),
        "{:?}",
        listing.decorations
    );
}

/// A `--depth 1` clone's only commit has no parents in `%P`, which the lane
/// solver read as the root of the history. It is the edge of what was cloned:
/// drawn as a stub, never as a root.
#[test]
fn a_shallow_boundary_is_dangling_not_root() {
    let source = repo();
    run_git(
        source.path(),
        &["commit", "-q", "--allow-empty", "-m", "two"],
    );
    run_git(
        source.path(),
        &["commit", "-q", "--allow-empty", "-m", "three"],
    );
    let clone = tempfile::tempdir().expect("tempdir");
    let url = format!("file://{}", source.path().display());
    run_git(
        clone.path(),
        &["clone", "-q", "--depth", "1", &url, "shallow"],
    );
    let shallow = clone.path().join("shallow");
    trust_repo(&shallow);

    let commits =
        GitReader::read_commit_history_paged(path(&shallow), 0, 50, None, None, RefScope::Named)
            .expect("history");
    assert_eq!(commits.len(), 1, "a depth-1 clone holds one commit");
    let rows = LaneSolver::new(12).solve(&commits);
    assert!(!rows[0].is_root, "the shallow boundary was drawn as a root");
    assert!(
        rows[0].connections.iter().any(|c| c.is_dangling),
        "the cut-off parent must be a stub: {:?}",
        rows[0].connections
    );

    // A complete repository's real root is still a root.
    let full = GitReader::read_commit_history_paged(
        path(source.path()),
        0,
        50,
        None,
        None,
        RefScope::Named,
    )
    .expect("full history");
    let rows = LaneSolver::new(12).solve(&full);
    assert!(rows.last().unwrap().is_root);
}

/// Filtering out the shallow boundary commit itself must propagate
/// `UNKNOWN_PARENT` so the surviving descendant remains a dangling stub rather
/// than turning into a fake root.
#[test]
fn filtered_shallow_clone_preserves_dangling_stub_when_boundary_is_dropped() {
    let source = repo();
    run_git(
        source.path(),
        &["commit", "-q", "--allow-empty", "-m", "boundary"],
    );
    run_git(
        source.path(),
        &["commit", "-q", "--allow-empty", "-m", "keep-me"],
    );
    let clone = tempfile::tempdir().expect("tempdir");
    let url = format!("file://{}", source.path().display());
    run_git(
        clone.path(),
        &["clone", "-q", "--depth", "2", &url, "shallow"],
    );
    let shallow = clone.path().join("shallow");
    trust_repo(&shallow);

    let commits =
        GitReader::read_commit_history_paged(path(&shallow), 0, 50, None, None, RefScope::Named)
            .expect("history");
    assert_eq!(commits.len(), 2);
    // Drop the shallow boundary commit (row 1), keep its child (row 0).
    let simplified = simplify_history_reporting(&commits, &[true, false]);
    assert_eq!(simplified.commits.len(), 1);
    assert_eq!(simplified.commits[0].parent_ids, [UNKNOWN_PARENT]);
    let rows = LaneSolver::new(12).solve(&simplified.commits);
    assert!(
        !rows[0].is_root,
        "filtered shallow descendant became a fake root"
    );
    assert!(rows[0].connections.iter().any(|c| c.is_dangling));
}

/// Real Git criss-cross merge: two branches each merge the other's earlier
/// commit, producing crossing parent edges that must keep distinct cells and
/// valid target lanes.
#[test]
fn criss_cross_merge_solves_without_cell_collisions() {
    let dir = repo();
    run_git(dir.path(), &["checkout", "-q", "-b", "a"]);
    std::fs::write(dir.path().join("a1.txt"), "a1\n").unwrap();
    run_git(dir.path(), &["add", "-A"]);
    run_git(dir.path(), &["commit", "-q", "-m", "a1"]);
    let a1 = GitReader::head_id(path(dir.path())).expect("a1 head");

    run_git(dir.path(), &["checkout", "-q", "-b", "b", "main"]);
    std::fs::write(dir.path().join("b1.txt"), "b1\n").unwrap();
    run_git(dir.path(), &["add", "-A"]);
    run_git(dir.path(), &["commit", "-q", "-m", "b1"]);
    let b1 = GitReader::head_id(path(dir.path())).expect("b1 head");

    // Branch a merges b1
    run_git(dir.path(), &["checkout", "-q", "a"]);
    run_git(
        dir.path(),
        &["merge", "-q", "--no-ff", "-m", "merge b1 into a", &b1],
    );
    // Branch b merges a1
    run_git(dir.path(), &["checkout", "-q", "b"]);
    run_git(
        dir.path(),
        &["merge", "-q", "--no-ff", "-m", "merge a1 into b", &a1],
    );

    let commits =
        GitReader::read_commit_history_paged(path(dir.path()), 0, 50, None, None, RefScope::Named)
            .expect("history");
    let rows = LaneSolver::new(12).solve(&commits);
    let mut cells = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        assert!(cells.insert((i, row.lane)));
        assert_eq!(row.connections.len(), row.parent_ids.len());
        for conn in &row.connections {
            if !conn.is_dangling {
                let target = i + conn.to_row_offset as usize;
                assert_eq!(conn.to_lane, rows[target].lane);
            }
        }
    }
}

/// `.git/info/grafts` rewrites commit parents under the commit-graph, so the
/// storage detector must report `Unknown` rather than offering a graph write.
#[test]
fn grafts_file_turns_commit_graph_detection_unknown() {
    let dir = repo();
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    let tip = GitReader::head_id(path(dir.path())).expect("tip head");
    let git_dir = dir.path().join(".git");
    std::fs::write(git_dir.join("info").join("grafts"), format!("{tip}\n")).unwrap();

    let report = inspect(dir.path(), &git_dir, &git_dir);
    assert_eq!(report.state, CommitGraphState::Unknown, "{report:?}");
    assert!(
        report.note.as_deref().unwrap_or("").contains("grafts"),
        "{report:?}"
    );
}

/// Both loose and packed `refs/replace/*` disable git's commit-graph, and an
/// unreadable `packed-refs` must fail closed to `Unknown`.
#[test]
fn loose_and_packed_replace_refs_turn_commit_graph_detection_unknown() {
    let dir = repo();
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    run_git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "three"],
    );
    run_git(dir.path(), &["replace", "HEAD", "HEAD~1"]);

    let git_dir = dir.path().join(".git");
    // Loose replace ref -> Unknown
    let loose_report = inspect(dir.path(), &git_dir, &git_dir);
    assert_eq!(
        loose_report.state,
        CommitGraphState::Unknown,
        "{loose_report:?}"
    );

    // Pack all refs (including refs/replace/*) and prune loose files -> still Unknown
    run_git(dir.path(), &["pack-refs", "--all", "--prune"]);
    let replace_dir = git_dir.join("refs").join("replace");
    let loose_remaining = std::fs::read_dir(&replace_dir)
        .map(|mut it| it.next().is_some())
        .unwrap_or(false);
    assert!(
        !loose_remaining,
        "pack-refs --all --prune should have packed refs/replace/*"
    );
    let packed_report = inspect(dir.path(), &git_dir, &git_dir);
    assert_eq!(
        packed_report.state,
        CommitGraphState::Unknown,
        "{packed_report:?}"
    );
    assert!(
        packed_report
            .note
            .as_deref()
            .unwrap_or("")
            .contains("replace"),
        "{packed_report:?}"
    );
}

/// `git checkout --orphan` on a repository that already has commits on `main`
/// must NOT be misclassified as `NoHistory` ("the repository has no commits
/// yet"), while a truly empty repository still returns `NoHistory`.
#[test]
fn unborn_orphan_branch_on_non_empty_repo_is_not_no_history() {
    // Truly empty repository -> NoHistory
    let empty = tempfile::tempdir().expect("tempdir");
    run_git(empty.path(), &["init", "-q", "-b", "main"]);
    trust_repo(empty.path());
    let empty_git = empty.path().join(".git");
    let empty_report = inspect(empty.path(), &empty_git, &empty_git);
    assert_eq!(
        empty_report.state,
        CommitGraphState::NoHistory,
        "{empty_report:?}"
    );

    // Non-empty repository checked out onto an unborn orphan branch -> Missing
    let dir = repo();
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    run_git(dir.path(), &["checkout", "-q", "--orphan", "fresh-orphan"]);
    let git_dir = dir.path().join(".git");
    let without_graph = inspect(dir.path(), &git_dir, &git_dir);
    assert_eq!(
        without_graph.state,
        CommitGraphState::Missing,
        "{without_graph:?}"
    );
    assert!(
        without_graph
            .note
            .as_deref()
            .unwrap_or("")
            .contains("unborn"),
        "{without_graph:?}"
    );

    // Once a commit-graph exists (e.g. written for `main`), an unborn orphan
    // branch still evaluates the graph instead of claiming NoHistory.
    run_git(
        dir.path(),
        &["commit-graph", "write", "--reachable", "--changed-paths"],
    );
    let with_graph = inspect(dir.path(), &git_dir, &git_dir);
    assert_eq!(
        with_graph.state,
        CommitGraphState::Present,
        "{with_graph:?}"
    );
    assert!(
        with_graph.note.as_deref().unwrap_or("").contains("unborn"),
        "{with_graph:?}"
    );
}

/// Detached `HEAD` emits a `RefKind::Head` decoration pointing at the checked-out
/// commit, and linear-run collapsing preserves connectivity when opted in.
#[test]
fn detached_head_decoration_and_opt_in_linear_collapse() {
    let dir = repo();
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    run_git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "three"],
    );
    run_git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "four"]);
    run_git(dir.path(), &["checkout", "-q", "--detach", "HEAD"]);
    let head_sha = GitReader::head_id(path(dir.path())).expect("detached head");

    let listing = list_ref_decorations(path(dir.path()), RefScope::Named).expect("decorations");
    assert!(
        listing
            .decorations
            .iter()
            .any(|d| d.kind == RefKind::Head && d.is_head && d.commit_id == head_sha),
        "{:?}",
        listing.decorations
    );

    let commits =
        GitReader::read_commit_history_paged(path(dir.path()), 0, 50, None, None, RefScope::Named)
            .expect("history");
    assert_eq!(commits.len(), 4);
    let mut labelled = HashSet::new();
    labelled.insert(head_sha.as_str());
    let collapsed = collapse_linear_runs(&commits, &labelled, 2);
    assert_eq!(collapsed.runs.len(), 1);
    assert_eq!(collapsed.runs[0].commit_ids.len(), 2);
    let rows = LaneSolver::new(12).solve(&collapsed.commits);
    assert_eq!(rows.len(), 3);
    assert!(rows.last().unwrap().is_root);
}
