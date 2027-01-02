// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The judged line is the run line, for every writer behind a `cmd_*` that
//! builds its own argv: create/delete/rename branch, create/delete tag,
//! publish release (tag, then push) and the two selective patch commands.
//!
//! Each command is driven for real. A fake sidecar stands in for the harness,
//! so the gate answers and its ledger row records the exact argv it was asked
//! to judge (`argv_json`). The spawn log records what git was then started
//! with. The test asserts the two agree. It needs no knowledge of the
//! builders: a writer that stops running what its command judged (a `--force`
//! added, a `--` inserted, a different subcommand) fails here.
//!
//! Commands hop to a pool thread, so the thread-local `spawn_labels_during`
//! cannot see their children; the per-directory spawn log can, and is keyed by
//! the checkout.

use super::*;
use crate::diff::{DiffLineType, FilePatch, UnifiedDiffHunk, UnifiedDiffLine};
use crate::harness::sidecar;
use crate::procguard::LockedSpawn;
use std::path::Path;

/// Replies to every policy request with `@REPLY@` after the hello handshake.
#[cfg(unix)]
const FAKE_GATE: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  reply "$line" '@REPLY@'
done
"#;

#[cfg(unix)]
const ALLOW: &str = r#"{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"","demoted":"","degraded":[]}"#;
#[cfg(unix)]
const DENY: &str = r#"{"action":"deny","rule":"parity.denied","severity":"hard","reason":"refused by the parity fixture","target":"","task_id":"","demoted":"","degraded":[]}"#;

fn git(dir: &Path, args: &[&str]) {
    let mut command = std::process::Command::new("git");
    crate::test_support::pin_git(&mut command);
    let output = command
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    crate::engine::git_cli::git_text(dir, args).expect("git read")
}

/// A checkout with one commit and a local bare `origin` it tracks, answered by
/// a fake gate. Field order is drop order: the binding goes before the lock.
#[cfg(unix)]
struct Fixture {
    _binding: sidecar::TestBinaryBinding,
    _serial: sidecar::SidecarTestGuard,
    _gate: tempfile::TempDir,
    _remote: tempfile::TempDir,
    dir: tempfile::TempDir,
    repo: String,
}

#[cfg(unix)]
impl Fixture {
    fn new(reply: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let serial = sidecar::test_serial();
        let gate = tempfile::tempdir().expect("gate dir");
        let script = gate.path().join("fake-gate");
        std::fs::write(&script, FAKE_GATE.replace("@REPLY@", reply)).expect("write gate");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let binding = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let remote = tempfile::tempdir().expect("remote dir");
        git(remote.path(), &["init", "--bare", "--initial-branch=main"]);
        let dir = tempfile::tempdir().expect("repo dir");
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test User"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(dir.path());
        // The gate's ledger lives in the checkout; it is not the user's work.
        std::fs::write(dir.path().join(".git/info/exclude"), ".devcouncil/\n").unwrap();
        std::fs::write(dir.path().join("app.txt"), "one\n").unwrap();
        git(dir.path(), &["add", "app.txt"]);
        git(dir.path(), &["commit", "-m", "feat: seed"]);
        git(
            dir.path(),
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        git(dir.path(), &["push", "-u", "origin", "main"]);

        let repo = crate::engine::process::canonicalize_plain(dir.path())
            .expect("canonical checkout")
            .to_string_lossy()
            .into_owned();
        Self {
            _binding: binding,
            _serial: serial,
            _gate: gate,
            _remote: remote,
            dir,
            repo,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Runs `command` to completion and reports what the gate was asked to
    /// judge and what git was started with while it ran.
    fn observe<T>(
        &self,
        command: impl std::future::Future<Output = Result<T, IpcError>>,
    ) -> (Result<T, IpcError>, Observed) {
        let cursor = crate::ledger::latest_cursor(&self.repo).expect("ledger cursor");
        let spawned_before =
            crate::engine::process::spawn_log::spawns_in(Path::new(&self.repo)).len();
        let result = tauri::async_runtime::block_on(command);
        let judged = crate::ledger::tail(&self.repo, cursor, 1_000)
            .expect("ledger tail")
            .into_iter()
            // The gate's rows. The branch-delete journal also writes the line it
            // ran, with the tip it removed as `before_ref`.
            .filter(|row| row.before_ref.is_none())
            .filter_map(|row| row.argv_json)
            .map(|json| serde_json::from_str::<Vec<String>>(&json).expect("argv_json is an argv"))
            .collect();
        let spawned = crate::engine::process::spawn_log::spawns_in(Path::new(&self.repo))
            [spawned_before..]
            .iter()
            .map(|argv| without_pins(argv))
            .collect();
        (result, Observed { judged, spawned })
    }
}

/// What one command asked the gate and what it then ran.
struct Observed {
    judged: Vec<Vec<String>>,
    spawned: Vec<Vec<String>>,
}

/// The pinned `-c key=value` pairs git is started with ahead of the argv.
fn without_pins(argv: &[String]) -> Vec<String> {
    let mut rest = argv;
    while let [flag, _, tail @ ..] = rest {
        if flag != "-c" {
            break;
        }
        rest = tail;
    }
    rest.to_vec()
}

impl Observed {
    /// Every judged line ran exactly as judged: of the children started with
    /// that line's subcommand, there is exactly one and it is that line.
    fn assert_run_as_judged(&self, label: &str, judged_lines: usize) {
        assert_eq!(
            self.judged.len(),
            judged_lines,
            "{label}: the gate judged {:#?}",
            self.judged
        );
        for judged in &self.judged {
            assert_eq!(judged.first().map(String::as_str), Some("git"), "{label}");
            let run_line = &judged[1..];
            let same_verb: Vec<&Vec<String>> = self
                .spawned
                .iter()
                .filter(|argv| argv.first() == run_line.first())
                .collect();
            assert_eq!(
                same_verb,
                vec![&run_line.to_vec()],
                "{label}: judged `{}` but git ran {same_verb:#?}\nall spawns: {:#?}",
                judged.join(" "),
                self.spawned
            );
        }
    }

    /// Nothing that changes the repository was started.
    fn assert_nothing_mutated(&self, label: &str) {
        let mutating = ["branch", "switch", "tag", "push", "apply", "restore"];
        let started: Vec<&Vec<String>> = self
            .spawned
            .iter()
            .filter(|argv| {
                argv.first()
                    .is_some_and(|verb| mutating.contains(&verb.as_str()))
            })
            .collect();
        assert!(
            started.is_empty(),
            "{label}: a refused command still ran {started:#?}"
        );
    }
}

/// The command was refused by the gate, not by anything else.
fn assert_blocked<T: std::fmt::Debug>(result: Result<T, IpcError>) {
    let error = result.expect_err("the gate said Blocked, so the command must fail");
    assert!(
        error.message.starts_with("Blocked by"),
        "refused for another reason: {error}"
    );
}

/// The ids of "one\n" and "one\ntwo\n", app.txt's index entry before and after `one_line_patch`.
const ONE_LINE: &str = "5626abf";
const TWO_LINES: &str = "814f4a4";

fn one_line_patch() -> FilePatch {
    FilePatch {
        old_path: "app.txt".into(),
        new_path: "app.txt".into(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 2,
            header: String::new(),
            lines: vec![
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(1),
                    new_line_no: Some(1),
                    content: "one".into(),
                    is_selected: false,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Addition,
                    old_line_no: None,
                    new_line_no: Some(2),
                    content: "two".into(),
                    is_selected: true,
                    no_newline: false,
                },
            ],
        }],
    }
}

/// One test for every writer: the line each command judged is the line its
/// writer ran. Mutating any writer to run something else makes it fail.
#[cfg(unix)]
#[test]
fn every_judged_writer_runs_the_line_its_command_judged() {
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let head = git_out(fx.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let (result, seen) = fx.observe(cmd_create_branch(repo.clone(), "feat/a".into(), None));
    result.expect("create branch");
    seen.assert_run_as_judged("create branch", 1);

    let (result, seen) = fx.observe(cmd_create_branch(
        repo.clone(),
        "feat/b".into(),
        Some("HEAD".into()),
    ));
    result.expect("create branch at a start point");
    seen.assert_run_as_judged("create branch at a start point", 1);

    let (result, seen) = fx.observe(cmd_rename_branch(
        repo.clone(),
        "feat/a".into(),
        "feat/c".into(),
    ));
    result.expect("rename branch");
    seen.assert_run_as_judged("rename branch", 1);

    for upstream in [Some("refs/remotes/origin/main".to_string()), None] {
        let (result, seen) = fx.observe(cmd_set_upstream(repo.clone(), "feat/c".into(), upstream));
        result.expect("set upstream");
        seen.assert_run_as_judged("set upstream", 1);
    }

    let (result, seen) = fx.observe(cmd_force_move_branch(
        repo.clone(),
        "feat/b".into(),
        head.clone(),
    ));
    let prev_tip = result.expect("force move branch").output;
    assert_eq!(prev_tip, head);
    seen.assert_run_as_judged("force move branch", 1);

    let (result, seen) = fx.observe(cmd_delete_branch(repo.clone(), "feat/c".into(), false));
    result.expect("delete branch");
    seen.assert_run_as_judged("delete branch -d", 1);

    let (result, seen) = fx.observe(cmd_delete_branch(repo.clone(), "feat/b".into(), true));
    result.expect("force delete branch");
    seen.assert_run_as_judged("delete branch -D", 1);

    let (result, seen) = fx.observe(cmd_create_tag(
        repo.clone(),
        "light".into(),
        Some(head.clone()),
        None,
        None,
        None,
    ));
    result.expect("lightweight tag");
    seen.assert_run_as_judged("create lightweight tag", 1);

    let (result, seen) = fx.observe(cmd_create_tag(
        repo.clone(),
        "noted".into(),
        None,
        Some("a message".into()),
        None,
        None,
    ));
    result.expect("annotated tag");
    seen.assert_run_as_judged("create annotated tag", 1);

    let (result, seen) = fx.observe(cmd_delete_tag(repo.clone(), "light".into()));
    result.expect("delete tag");
    seen.assert_run_as_judged("delete tag", 1);

    for (label, note) in [("write note", "first\nsecond"), ("blank note", " \n")] {
        let (result, seen) =
            fx.observe(cmd_set_commit_note(repo.clone(), head.clone(), note.into()));
        result.expect(label);
        seen.assert_run_as_judged(label, 1);
    }
    let (result, seen) = fx.observe(cmd_remove_commit_note(repo.clone(), head.clone()));
    result.expect("remove note");
    seen.assert_run_as_judged("remove note", 1);

    let (result, seen) = fx.observe(cmd_push_tag(
        repo.clone(),
        "origin".into(),
        "noted".into(),
        None,
    ));
    result.expect("push tag");
    seen.assert_run_as_judged("push tag", 1);

    let (result, seen) = fx.observe(cmd_delete_remote_tag(
        repo.clone(),
        "origin".into(),
        "noted".into(),
    ));
    result.expect("delete remote tag");
    seen.assert_run_as_judged("delete remote tag", 1);

    let (result, seen) = fx.observe(cmd_publish_release(
        repo.clone(),
        "v1.0.0".into(),
        "Release v1.0.0".into(),
        None,
        None,
        None,
    ));
    result.expect("publish release");
    // The tag, then the push: both are judged before either runs.
    seen.assert_run_as_judged("publish release", 2);

    std::fs::write(fx.path().join("app.txt"), "one\ntwo\n").unwrap();
    let (result, seen) = fx.observe(cmd_stage_selective_patch(
        repo.clone(),
        one_line_patch(),
        ONE_LINE.into(),
    ));
    result.expect("stage a selected line");
    seen.assert_run_as_judged("stage selective patch", 1);

    let (result, seen) = fx.observe(cmd_unstage_selective_patch(
        repo.clone(),
        one_line_patch(),
        TWO_LINES.into(),
    ));
    result.expect("unstage a selected line");
    seen.assert_run_as_judged("unstage selective patch", 1);

    let (result, seen) = fx.observe(cmd_discard_selective_patch(
        repo.clone(),
        one_line_patch(),
        TWO_LINES.into(),
    ));
    let token = result.expect("discard a selected line").output;
    seen.assert_run_as_judged("discard selective patch", 1);
    let (result, seen) = fx.observe(cmd_undo_selective_discard(repo.clone(), token));
    result.expect("undo the discard");
    seen.assert_run_as_judged("undo selective discard", 1);

    // Run orphan creation on a clean fixture so switching to an unborn HEAD
    // does not disturb earlier steps.
    let orphan_fx = Fixture::new(ALLOW);
    let (result, seen) = orphan_fx.observe(cmd_create_orphan_branch(
        orphan_fx.repo.clone(),
        "gh-pages".into(),
    ));
    let outcome = result.expect("create orphan branch").output;
    assert!(!outcome.detached);
    seen.assert_run_as_judged("create orphan branch", 1);
}

/// `cmd_merge_branch` hands its writer the gate itself, so what it judged and
/// what git ran are compared here, for every way it merges.
#[cfg(unix)]
#[test]
fn cmd_merge_branch_runs_exactly_the_lines_it_judged() {
    for (mode, judged) in [
        (None, 1),
        (Some(MergeMode::FfOnly), 1),
        (Some(MergeMode::NoFf), 1),
        // The merge, then the commit that records it.
        (Some(MergeMode::Squash), 2),
    ] {
        let label = format!("merge {mode:?}");
        let fixture = Fixture::new(ALLOW);
        git(fixture.path(), &["switch", "-c", "feat/side"]);
        std::fs::write(fixture.path().join("side.txt"), "side\n").unwrap();
        git(fixture.path(), &["add", "side.txt"]);
        git(fixture.path(), &["commit", "-m", "feat: side"]);
        git(fixture.path(), &["switch", "main"]);
        let (result, seen) = fixture.observe(cmd_merge_branch(
            fixture.repo.clone(),
            "feat/side".into(),
            mode,
        ));
        result.expect("merge");
        seen.assert_run_as_judged(&label, judged);
        assert!(fixture.path().join("side.txt").is_file(), "{label}");

        let refused = Fixture::new(DENY);
        git(refused.path(), &["branch", "feat/side"]);
        let (result, seen) = refused.observe(cmd_merge_branch(
            refused.repo.clone(),
            "feat/side".into(),
            mode,
        ));
        assert_blocked(result);
        assert_eq!(seen.judged.len(), 1, "{label}: {:#?}", seen.judged);
        assert!(
            seen.spawned
                .iter()
                .all(|argv| !matches!(argv.first().map(String::as_str), Some("merge" | "commit"))),
            "{label}: a refused merge still ran {:#?}",
            seen.spawned
        );
    }
}

/// A gate that says Blocked stops each command family before anything runs.
#[cfg(unix)]
#[test]
fn a_blocked_ref_command_starts_no_mutating_child() {
    let fx = Fixture::new(DENY);
    let repo = fx.repo.clone();
    git(fx.path(), &["branch", "keep"]);
    git(fx.path(), &["tag", "keep-tag"]);
    let head = git_out(fx.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let (result, seen) = fx.observe(cmd_create_branch(repo.clone(), "feat/x".into(), None));
    assert_blocked(result);
    seen.assert_nothing_mutated("create branch");

    let (result, seen) = fx.observe(cmd_delete_branch(repo.clone(), "keep".into(), true));
    assert_blocked(result);
    seen.assert_nothing_mutated("delete branch");

    let (result, seen) = fx.observe(cmd_rename_branch(
        repo.clone(),
        "keep".into(),
        "moved".into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("rename branch");

    let (result, seen) = fx.observe(cmd_set_upstream(
        repo.clone(),
        "keep".into(),
        Some("refs/remotes/origin/main".into()),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("set upstream");

    let (result, seen) = fx.observe(cmd_force_move_branch(
        repo.clone(),
        "keep".into(),
        head.clone(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("force move branch");

    let (result, seen) = fx.observe(cmd_create_orphan_branch(
        repo.clone(),
        "orphan/blocked".into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("create orphan branch");

    let (result, seen) = fx.observe(cmd_create_tag(
        repo.clone(),
        "t".into(),
        Some(head),
        None,
        None,
        None,
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("create tag");

    let (result, seen) = fx.observe(cmd_delete_tag(repo.clone(), "keep-tag".into()));
    assert_blocked(result);
    seen.assert_nothing_mutated("delete tag");

    let (result, seen) = fx.observe(cmd_push_tag(
        repo.clone(),
        "origin".into(),
        "keep-tag".into(),
        None,
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("push tag");

    let (result, seen) = fx.observe(cmd_delete_remote_tag(
        repo.clone(),
        "origin".into(),
        "keep-tag".into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("delete remote tag");

    let (result, seen) = fx.observe(cmd_publish_release(
        repo.clone(),
        "v2.0.0".into(),
        "Release v2.0.0".into(),
        None,
        None,
        None,
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("publish release");

    assert_eq!(
        git_out(fx.path(), &["branch", "--format=%(refname:short)"])
            .lines()
            .collect::<Vec<_>>(),
        vec!["keep", "main"]
    );
    assert_eq!(
        git_out(fx.path(), &["tag", "--list"])
            .lines()
            .collect::<Vec<_>>(),
        vec!["keep-tag"]
    );
}

#[cfg(unix)]
#[test]
fn a_blocked_selective_patch_starts_no_mutating_child() {
    let fx = Fixture::new(DENY);
    std::fs::write(fx.path().join("app.txt"), "one\ntwo\n").unwrap();

    let (result, seen) = fx.observe(cmd_stage_selective_patch(
        fx.repo.clone(),
        one_line_patch(),
        ONE_LINE.into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("stage selective patch");

    let (result, seen) = fx.observe(cmd_unstage_selective_patch(
        fx.repo.clone(),
        one_line_patch(),
        TWO_LINES.into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("unstage selective patch");

    let (result, seen) = fx.observe(cmd_discard_selective_patch(
        fx.repo.clone(),
        one_line_patch(),
        TWO_LINES.into(),
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("discard selective patch");

    assert!(
        git_out(fx.path(), &["diff", "--cached", "--name-only"])
            .trim()
            .is_empty(),
        "nothing reached the index"
    );
}

// ---- adversarial review additions (b17/adc5dca5-adv) ----

/// Edge inputs through every builder-backed command: whatever the gate judged
/// and the command then did must agree. An accepted input is run exactly as
/// judged; a refused one starts no mutating child.
#[cfg(unix)]
#[test]
fn adv_edge_inputs_keep_judged_equal_to_run() {
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let mut accepted = 0usize;
    let mut refused = 0usize;
    let mut tally = |label: &str, result: Result<(), IpcError>, seen: &Observed| match result {
        Ok(()) => {
            accepted += 1;
            // A mutating spawn must exist; judged == run is asserted per line.
            seen.assert_run_as_judged(label, 1);
            assert!(
                !seen.spawned.is_empty(),
                "{label}: accepted but spawned nothing"
            );
        }
        Err(_) => {
            refused += 1;
            seen.assert_nothing_mutated(label);
        }
    };

    // `refs/heads/pfx` used to be accepted; the ref hardening on main
    // (559eaf930) refuses it as a DWIM decoy, so a plain name keeps six
    // accepted inputs behind the vacuity guard below.
    for name in [
        "-x",
        "--force",
        "refs/heads/pfx",
        "plain-edge",
        "ünï/çode",
        "a..b",
        "a~1",
        "-D",
    ] {
        let (r, s) = fx.observe(cmd_create_branch(repo.clone(), name.into(), None));
        tally(&format!("create branch {name:?}"), r.map(|_| ()), &s);
    }
    for start in ["", "-x", "--orphan", "HEAD~0", "main"] {
        let (r, s) = fx.observe(cmd_create_branch(
            repo.clone(),
            "sp".into(),
            Some(start.into()),
        ));
        tally(&format!("create branch start {start:?}"), r.map(|_| ()), &s);
        // best effort cleanup so the next start point can create it again
        let _ = tauri::async_runtime::block_on(cmd_delete_branch(repo.clone(), "sp".into(), true));
    }
    for name in [
        "-x",
        "--force",
        "v-é",
        "a..b",
        "a~1",
        "x:y",
        "tag with space",
    ] {
        let (r, s) = fx.observe(cmd_create_tag(
            repo.clone(),
            name.into(),
            None,
            None,
            None,
            None,
        ));
        tally(&format!("create tag {name:?}"), r.map(|_| ()), &s);
        let (r, s) = fx.observe(cmd_delete_tag(repo.clone(), name.into()));
        tally(&format!("delete tag {name:?}"), r.map(|_| ()), &s);
    }
    for name in ["-f", "*", "a..b", "-d"] {
        let (r, s) = fx.observe(cmd_delete_tag(repo.clone(), name.into()));
        tally(&format!("delete tag {name:?}"), r.map(|_| ()), &s);
    }
    for name in ["-x", "--force", "nope"] {
        let (r, s) = fx.observe(cmd_delete_branch(repo.clone(), name.into(), true));
        tally(&format!("delete branch {name:?}"), r.map(|_| ()), &s);
    }
    let (r, s) = fx.observe(cmd_rename_branch(repo.clone(), "-x".into(), "y".into()));
    tally("rename from flag", r.map(|_| ()), &s);
    let (r, s) = fx.observe(cmd_rename_branch(
        repo.clone(),
        "main".into(),
        "--force".into(),
    ));
    tally("rename to flag", r.map(|_| ()), &s);

    // Vacuity guard: both outcomes must have been exercised.
    assert!(accepted >= 6, "only {accepted} edge inputs were accepted");
    assert!(refused >= 15, "only {refused} edge inputs were refused");
}

/// The expectation the review brief states: a ref name the writer refuses is
/// never put in front of the gate. Today every cmd_* builds and judges the
/// line BEFORE the writer validates, so the gate sees (and its ledger records
/// an `allow` for) `git tag -d -f`, `git branch --force` and the like.
#[cfg(unix)]
#[test]
fn adv_a_name_the_writer_refuses_is_never_judged() {
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let (r, s) = fx.observe(cmd_delete_tag(repo.clone(), "-f".into()));
    assert!(r.is_err());
    assert!(
        s.judged.is_empty(),
        "the gate was asked to judge {:?}",
        s.judged
    );
    let (r, s) = fx.observe(cmd_create_branch(repo, "--force".into(), None));
    assert!(r.is_err());
    assert!(
        s.judged.is_empty(),
        "the gate was asked to judge {:?}",
        s.judged
    );
}

/// The commit-graph write (Owner Decision 3): the line the Storage panel previewed
/// is the line the gate judged and the line git was started with, a gate refusal
/// runs nothing, and a second click on the now-fresh graph is refused.
#[cfg(unix)]
#[test]
fn the_commit_graph_write_runs_the_previewed_and_judged_line() {
    let fx = Fixture::new(DENY);
    let repo = fx.repo.clone();
    let preview = GitWriter::commit_graph_write_plan(&repo).expect("a write is offered");
    let (result, seen) = fx.observe(cmd_commit_graph_write(repo.clone(), preview.argv.clone()));
    assert_blocked(result);
    seen.assert_nothing_mutated("denied commit-graph write");
    assert!(
        !seen
            .spawned
            .iter()
            .any(|argv| argv.first().map(String::as_str) == Some("commit-graph")),
        "a denied write still spawned {:#?}",
        seen.spawned
    );
    assert!(!fx.path().join(".git/objects/info/commit-graph").exists());

    drop(fx);
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let preview = GitWriter::commit_graph_write_plan(&repo).expect("a write is offered");
    let (result, seen) = fx.observe(cmd_commit_graph_write(repo.clone(), preview.argv.clone()));
    let written = result.expect("the write runs").output;
    assert!(!written.cancelled);
    // The gate row and the writer's own journal row carry the same line.
    seen.assert_run_as_judged("commit-graph write", 2);
    assert!(seen.judged.iter().all(|judged| *judged == preview.argv));
    assert!(fx.path().join(".git/objects/info/commit-graph").exists());

    let again = tauri::async_runtime::block_on(cmd_commit_graph_write(repo, preview.argv));
    assert!(again.is_err(), "a fresh graph offers no second write");
}

#[cfg(unix)]
#[test]
fn a_bisect_starts_with_the_judged_line_and_not_at_all_when_denied() {
    let start = |fx: &Fixture| {
        fx.observe(cmd_bisect_start(
            fx.repo.clone(),
            "HEAD".into(),
            "HEAD~2".into(),
        ))
    };
    let two_more = |fx: &Fixture| {
        for line in ["two\n", "three\n"] {
            std::fs::write(fx.path().join("app.txt"), line).unwrap();
            git(fx.path(), &["commit", "-qam", "feat: more"]);
        }
    };

    let fx = Fixture::new(ALLOW);
    two_more(&fx);
    let (result, seen) = start(&fx);
    result.expect("bisect starts");
    seen.assert_run_as_judged("bisect start", 1);
    drop(fx);

    let fx = Fixture::new(DENY);
    two_more(&fx);
    let (result, seen) = start(&fx);
    assert_blocked(result);
    assert!(
        !seen
            .spawned
            .iter()
            .any(|argv| argv.first().is_some_and(|verb| verb == "bisect")),
        "a refused bisect still ran: {:#?}",
        seen.spawned
    );
}

#[cfg(unix)]
#[test]
fn restore_file_from_commit_runs_the_judged_line_and_refuses_when_denied() {
    // 1. Denied by the gate: nothing is restored and no `git restore` spawns.
    let fx = Fixture::new(DENY);
    let repo = fx.repo.clone();
    let c1 = git_out(fx.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    std::fs::write(fx.path().join("app.txt"), "two\n").unwrap();
    git(fx.path(), &["add", "app.txt"]);
    git(fx.path(), &["commit", "-m", "feat: second"]);

    let (result, seen) = fx.observe(cmd_restore_file_from_commit(
        repo.clone(),
        c1.clone(),
        "app.txt".to_string(),
        Some(false),
        None,
    ));
    assert_blocked(result);
    seen.assert_nothing_mutated("denied restore_file_from_commit");
    assert_eq!(
        std::fs::read_to_string(fx.path().join("app.txt")).unwrap(),
        "two\n"
    );

    // 2. Allowed by the gate: exact judged `git restore --source <oid> -- :(literal)app.txt` runs.
    drop(fx);
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let c1 = git_out(fx.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    std::fs::write(fx.path().join("app.txt"), "two\n").unwrap();
    git(fx.path(), &["add", "app.txt"]);
    git(fx.path(), &["commit", "-m", "feat: second"]);
    let c2 = git_out(fx.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let (result, seen) = fx.observe(cmd_restore_file_from_commit(
        repo.clone(),
        c1.clone(),
        "app.txt".to_string(),
        Some(false),
        None,
    ));
    result.expect("allowed restore from commit runs");
    seen.assert_run_as_judged("restore_file_from_commit", 1);
    assert_eq!(
        std::fs::read_to_string(fx.path().join("app.txt")).unwrap(),
        "one\n"
    );

    // 3. Allowed with parent=true: exact judged `git restore --source <c2>^ -- :(literal)app.txt` runs.
    std::fs::write(fx.path().join("app.txt"), "dirty\n").unwrap();
    let (asked, seen) = fx.observe(cmd_restore_file_from_commit(
        repo.clone(),
        c2.clone(),
        "app.txt".to_string(),
        Some(true),
        None,
    ));
    seen.assert_nothing_mutated("unconfirmed restore_file_from_commit");
    let loss = asked.expect("judged").output.expect("the edit is named");
    let (result, seen) = fx.observe(cmd_restore_file_from_commit(
        repo,
        c2,
        "app.txt".to_string(),
        Some(true),
        Some(loss.token),
    ));
    result.expect("allowed parent restore runs");
    seen.assert_run_as_judged("restore_file_from_commit parent", 1);
    assert_eq!(
        std::fs::read_to_string(fx.path().join("app.txt")).unwrap(),
        "one\n"
    );
}

#[cfg(unix)]
#[test]
fn signed_tag_and_release_commands_run_exact_judged_argv() {
    let fx = Fixture::new(ALLOW);
    let repo = fx.repo.clone();
    let key_dir = tempfile::tempdir().unwrap();
    let key_path = key_dir.path().join("id_ed25519");
    use crate::procguard::LockedSpawn;
    let status = std::process::Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            key_path.to_str().unwrap(),
        ])
        .status_locked()
        .expect("ssh-keygen");
    assert!(status.success());
    let pub_key = key_dir
        .path()
        .join("id_ed25519.pub")
        .to_str()
        .unwrap()
        .to_string();

    git(fx.path(), &["config", "gpg.format", "ssh"]);
    git(fx.path(), &["config", "user.signingkey", &pub_key]);

    let (result, seen) = fx.observe(cmd_create_tag(
        repo.clone(),
        "v1.0.0-s".into(),
        None,
        Some("Signed tag".into()),
        Some(true),
        None,
    ));
    result.expect("signed tag -s");
    seen.assert_run_as_judged("create signed tag -s", 1);

    let (result, seen) = fx.observe(cmd_create_tag(
        repo.clone(),
        "v1.0.0-u".into(),
        None,
        Some("Signed tag with key".into()),
        Some(true),
        Some(pub_key.clone()),
    ));
    result.expect("signed tag -u");
    seen.assert_run_as_judged("create signed tag -u", 1);

    let (result, seen) = fx.observe(cmd_publish_release(
        repo,
        "v1.1.0".into(),
        "Signed Release v1.1.0".into(),
        None,
        Some(true),
        Some(pub_key),
    ));
    result.expect("signed publish release");
    seen.assert_run_as_judged("signed publish release", 2);
}

/// A pull request action goes to the repository the page was showing, or
/// nowhere: a fork checkout whose `gh` default moves to the upstream while the
/// page is open must not act on the same number there.
#[cfg(unix)]
#[test]
fn a_pull_request_action_goes_only_to_the_repository_shown() {
    let serial = sidecar::test_serial();
    let fixture = tempfile::TempDir::new().unwrap();
    let log = fixture.path().join("gh.log");
    let bin = fixture.path().join("bin");
    let gate = crate::test_support::write_path_stub(
        &bin,
        "fake-gate",
        &FAKE_GATE.replace("@REPLY@", ALLOW),
        "",
    );
    crate::test_support::write_path_stub(
        &bin,
        "gh",
        &format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac\n\
             echo \"$*\" >> {}\n\
             case \"$2\" in view) echo '{{\"number\":7,\"title\":\"t\",\"state\":\"OPEN\",\"url\":\"u\"}}';; esac\n",
            crate::test_support::sh_quote(&log)
        ),
        "",
    );
    let _gate = sidecar::bind_test_binary(&serial, gate.to_string_lossy());
    let _env = crate::test_support::env::bind_env(&serial)
        .set("PATH", crate::test_support::prepend_path_dir(&bin));
    let repo = crate::test_support::git_repo();
    for (name, url) in [
        ("origin", "https://github.com/me/app.git"),
        ("upstream", "https://github.com/acme/app.git"),
    ] {
        crate::test_support::git_in(repo.path(), &["remote", "add", name, url]);
    }
    let root = repo.path().to_string_lossy().to_string();

    let shown = crate::github::view_pull_request(&root, 7)
        .expect("view")
        .repository;
    assert_eq!(shown, "me/app");
    crate::test_support::git_in(
        repo.path(),
        &["config", "remote.upstream.gh-resolved", "base"],
    );
    std::fs::remove_file(&log).unwrap();

    let close = |repository: &str| {
        tauri::async_runtime::block_on(cmd_github_pr_action(
            root.clone(),
            crate::github::PrAction::Close { number: 7 },
            repository.to_string(),
        ))
        .map(|_| ())
        .map_err(|e| e.message)
    };
    assert_eq!(
        close(&shown).unwrap_err(),
        "This page shows me/app, but this checkout's GitHub repository is now acme/app, so nothing was sent. Refresh to see acme/app, or choose me/app as the GitHub repository again."
    );
    assert_eq!(
        close("").unwrap_err(),
        "Waylode doesn't know which repository this page was showing, so nothing was sent to GitHub. Refresh and try again."
    );
    assert!(!log.exists(), "gh ran for a refused action");

    close("ACME/app").expect("the repository on screen, in any case of letters");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("pr close 7 --repo acme/app"),
        "the action was not sent: {calls}"
    );
}

/// A pull request opens from the branch it names, not the one checked out, and
/// it can be refused before that branch is pushed.
#[cfg(unix)]
#[test]
fn a_new_pull_request_is_judged_by_its_own_branch_before_any_push() {
    for reply in [ALLOW, DENY] {
        let fx = Fixture::new(reply);
        let bin = tempfile::TempDir::new().unwrap();
        let log = bin.path().join("gh.log");
        crate::test_support::write_path_stub(
            bin.path(),
            "gh",
            &format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac\n\
                 echo \"$*\" >> {}\n",
                crate::test_support::sh_quote(&log)
            ),
            "",
        );
        let _env = crate::test_support::env::bind_env(&fx._serial)
            .set("PATH", crate::test_support::prepend_path_dir(bin.path()));
        let github = "https://github.com/acme/app.git";
        git(fx.path(), &["remote", "set-url", "origin", github]);
        for (branch, name) in [("feat/clean", "new.txt"), ("feat/conflict", "app.txt")] {
            git(fx.path(), &["checkout", "-b", branch, "main"]);
            std::fs::write(fx.path().join(name), branch).unwrap();
            git(fx.path(), &["add", name]);
            git(fx.path(), &["commit", "-m", branch]);
        }
        git(fx.path(), &["checkout", "main"]);
        std::fs::write(fx.path().join("app.txt"), "two\n").unwrap();
        git(fx.path(), &["commit", "-am", "main moves"]);
        git(
            fx.path(),
            &["update-ref", "refs/remotes/origin/main", "main"],
        );

        let create = |head: &str| crate::github::PrAction::Create {
            title: "t".into(),
            body: String::new(),
            base: "main".into(),
            draft: false,
            override_preflight: false,
            override_reason: None,
            head: Some(head.into()),
            head_remote: None,
            reviewers: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
        };
        let check_with = |action, base_remote: Option<&str>| {
            fx.observe(cmd_github_pr_create_check(
                fx.repo.clone(),
                action,
                "acme/app".into(),
                base_remote.map(Into::into),
                None,
            ))
        };
        let check = |head: &str| check_with(create(head), None);

        // `main` is checked out, which is the base of all of them.
        let (refused, seen) = check("feat/conflict");
        let refused = refused.unwrap_err().message;
        assert!(refused.contains("app.txt"), "{refused}");
        assert!(seen.judged.is_empty(), "{:?}", seen.judged);
        seen.assert_nothing_mutated("a conflicting head");

        let (checked, seen) = check("feat/clean");
        assert_eq!(checked.is_ok(), reply == ALLOW);
        assert_eq!(seen.judged.len(), 1, "{:?}", seen.judged);
        let at = seen.judged[0].iter().position(|w| w == "--head").unwrap();
        assert_eq!(seen.judged[0][at + 1], "feat/clean");
        seen.assert_nothing_mutated("a check");
        assert!(!log.exists(), "gh ran for a check");

        // A base that is pushed to another repository, of a new pull request and
        // of one that is moved onto it.
        let fork = "https://github.com/me/app.git";
        git(fx.path(), &["remote", "add", "fork", fork]);
        let retarget = || crate::github::PrAction::Edit {
            number: 7,
            title: None,
            body: None,
            expected_body: None,
            base: Some("main".into()),
        };
        for action in [create("feat/clean"), retarget()] {
            let (refused, seen) = check_with(action, Some("fork"));
            let refused = refused.unwrap_err().message;
            assert!(refused.contains("pushes to me/app"), "{refused}");
            assert!(seen.judged.is_empty(), "{:?}", seen.judged);
        }
        let (checked, _) = check_with(retarget(), Some("origin"));
        assert!(checked.is_ok(), "{checked:?}");

        let (sent, seen) = fx.observe(cmd_github_pr_action(
            fx.repo.clone(),
            create("feat/clean"),
            "acme/app".into(),
        ));
        assert_eq!(sent.is_ok(), reply == ALLOW);
        seen.assert_nothing_mutated("a create");
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            calls.contains("--head feat/clean"),
            reply == ALLOW,
            "{calls}"
        );
    }
}

/// A GitLab merge request names its source branch only, so one that is pushed to
/// a fork is refused by the check before that push and by the action itself.
#[cfg(unix)]
#[test]
fn a_gitlab_merge_request_from_a_fork_is_refused_before_any_push() {
    let fx = Fixture::new(ALLOW);
    let project = "https://gitlab.com/acme/app.git";
    git(fx.path(), &["remote", "set-url", "origin", project]);
    let fork = "https://gitlab.com/me/app.git";
    git(fx.path(), &["remote", "add", "fork", fork]);
    git(fx.path(), &["checkout", "-b", "feat", "main"]);
    std::fs::write(fx.path().join("new.txt"), "new").unwrap();
    git(fx.path(), &["add", "new.txt"]);
    git(fx.path(), &["commit", "-m", "feat"]);

    let create = |head_remote: &str| crate::github::PrAction::Create {
        title: "t".into(),
        body: String::new(),
        base: "main".into(),
        draft: false,
        override_preflight: false,
        override_reason: None,
        head: Some("feat".into()),
        head_remote: Some(head_remote.into()),
        reviewers: Vec::new(),
        labels: Vec::new(),
        assignees: Vec::new(),
    };
    let shown = "gitlab.com/acme/app";
    let check = |head_remote: &str| {
        fx.observe(cmd_github_pr_create_check(
            fx.repo.clone(),
            create(head_remote),
            shown.into(),
            None,
            None,
        ))
    };

    let (refused, seen) = check("fork");
    let refused = refused.unwrap_err().message;
    assert!(refused.contains("on the remote `fork`"), "{refused}");
    assert!(seen.judged.is_empty(), "{:?}", seen.judged);

    let (sent, seen) = fx.observe(cmd_github_pr_action(
        fx.repo.clone(),
        create("fork"),
        shown.into(),
    ));
    let refused = sent.map(|_| ()).unwrap_err().message;
    assert!(refused.contains("on the remote `fork`"), "{refused}");
    assert!(seen.judged.is_empty(), "{:?}", seen.judged);

    let (checked, seen) = check("origin");
    assert!(checked.is_ok(), "{checked:?}");
    assert_eq!(seen.judged.len(), 1, "{:?}", seen.judged);
}

/// Runs `body` with a checkout of `me/app`, a gate that allows everything and
/// a `gh` that logs its arguments and then runs `script` with them.
#[cfg(unix)]
fn with_stub_gh(script: &str, body: impl FnOnce(&Path, &Path)) {
    let serial = sidecar::test_serial();
    let fixture = tempfile::TempDir::new().unwrap();
    let log = fixture.path().join("gh.log");
    let bin = fixture.path().join("bin");
    let gate = crate::test_support::write_path_stub(
        &bin,
        "fake-gate",
        &FAKE_GATE.replace("@REPLY@", ALLOW),
        "",
    );
    crate::test_support::write_path_stub(
        &bin,
        "gh",
        &format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo 'gh version 2.108.0'; exit 0;; esac\n\
             echo \"$*\" >> {}\n{script}\n",
            crate::test_support::sh_quote(&log)
        ),
        "",
    );
    let _gate = sidecar::bind_test_binary(&serial, gate.to_string_lossy());
    let _env = crate::test_support::env::bind_env(&serial)
        .set("PATH", crate::test_support::prepend_path_dir(&bin));
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["remote", "add", "origin", "https://github.com/me/app.git"],
    );
    std::fs::write(&log, "").unwrap();
    body(repo.path(), &log);
}

/// Turning auto-merge on can merge at once, so it is off until the repository
/// allows it, and then asks the same gate a merge does. Turning it off is free.
#[cfg(unix)]
#[test]
fn auto_merge_is_off_by_default_and_passes_the_merge_gate() {
    let head = "a".repeat(40);
    // A draft: something the merge gate refuses whatever else it finds.
    let view = format!(
        r#"case "$2" in view) echo '{{"number":7,"title":"t","state":"OPEN","url":"u","isDraft":true,"headRefName":"fix","baseRefName":"main","headRefOid":"{head}"}}';; esac"#
    );
    with_stub_gh(&view, |repo, log| {
        let send = |action: crate::github::PrAction| {
            tauri::async_runtime::block_on(cmd_github_pr_action(
                repo.to_string_lossy().into_owned(),
                action,
                "me/app".to_string(),
            ))
            .map(|_| ())
            .map_err(|e| e.message)
        };
        let enable = |override_preflight: bool| crate::github::PrAction::EnableAutoMerge {
            number: 7,
            method: crate::github::PrMergeMethod::Squash,
            head_oid: head.clone(),
            override_preflight,
            override_reason: None,
        };
        let merges = || {
            let calls = std::fs::read_to_string(log).unwrap();
            calls
                .lines()
                .filter(|l| l.starts_with("pr merge"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        };

        for override_preflight in [false, true] {
            let off = send(enable(override_preflight)).unwrap_err();
            assert!(off.contains("Auto-merge is off"), "{off}");
        }
        std::fs::create_dir_all(repo.join(".gitpulse")).unwrap();
        std::fs::write(
            repo.join(".gitpulse/pr-gate-policy.json"),
            r#"{"allow_auto_merge":true}"#,
        )
        .unwrap();
        let refused = send(enable(false)).unwrap_err();
        assert!(refused.contains("draft"), "{refused}");
        assert_eq!(merges(), Vec::<String>::new());

        send(enable(true)).expect("an override admits it, as it does a merge");
        send(crate::github::PrAction::DisableAutoMerge { number: 7 }).expect("off again");
        assert_eq!(
            merges(),
            vec![
                format!("pr merge 7 --auto --squash --match-head-commit {head} --repo me/app"),
                "pr merge 7 --disable-auto --repo me/app".to_string(),
            ]
        );
    });
}

/// The preflight says what the merge gate would answer under the repository's
/// policy, so the app does not hold back a merge the host treats as allowed.
#[cfg(unix)]
#[test]
fn the_preflight_says_whether_the_merge_gate_lets_it_through() {
    let answers = tempfile::TempDir::new().unwrap();
    let view = answers.path().join("view.json");
    let script = format!(
        r#"case "$2" in view) cat {};; esac"#,
        crate::test_support::sh_quote(&view)
    );
    with_stub_gh(&script, |repo, _log| {
        crate::test_support::git_in(repo, &["commit", "--allow-empty", "-m", "base"]);
        crate::test_support::git_in(repo, &["branch", "-M", "main"]);
        let head = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"]).unwrap();
        let answer = |draft: bool| {
            std::fs::write(
                &view,
                format!(
                    r#"{{"number":7,"title":"t","state":"OPEN","url":"u","isDraft":{draft},"headRefName":"fix","baseRefName":"main","headRefOid":"{}","mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED"}}"#,
                    head.trim()
                ),
            )
            .unwrap();
        };
        let preflight = || {
            crate::github::pr_preflight::preflight_pull_request(
                &repo.to_string_lossy(),
                Some(7),
                None,
            )
            .unwrap()
        };

        answer(false);
        let strict = preflight();
        assert_eq!(strict.verdict, "blocked");
        assert!(!strict.merge_gate_passes);

        std::fs::create_dir_all(repo.join(".gitpulse")).unwrap();
        std::fs::write(
            repo.join(".gitpulse/pr-gate-policy.json"),
            r#"{"block_on_branch_protection":false}"#,
        )
        .unwrap();
        let advisory = preflight();
        assert_eq!(advisory.verdict, "blocked");
        assert!(advisory.merge_gate_passes, "{:?}", advisory.blockers);

        // The policy relaxes branch protection only.
        answer(true);
        assert!(!preflight().merge_gate_passes);
    });
}

/// Auto-merge allows open PRs waiting on branch protection or required reviews
/// without an override when `allow_auto_merge` is enabled, while still refusing
/// draft PRs, CHANGES_REQUESTED, and stale heads.
#[cfg(unix)]
#[test]
fn auto_merge_allows_waiting_states_without_override_and_exposes_auto_merge_gate_passes() {
    let answers = tempfile::TempDir::new().unwrap();
    let view = answers.path().join("view.json");
    let script = format!(
        r#"case "$2" in view) cat {};; esac"#,
        crate::test_support::sh_quote(&view)
    );
    with_stub_gh(&script, |repo, log| {
        crate::test_support::git_in(repo, &["commit", "--allow-empty", "-m", "base"]);
        crate::test_support::git_in(repo, &["branch", "-M", "main"]);
        let head = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let write_pr = |draft: bool, merge_state: &str, review_decision: &str| {
            std::fs::write(
                &view,
                format!(
                    r#"{{"number":7,"title":"t","state":"OPEN","url":"u","isDraft":{draft},"headRefName":"fix","baseRefName":"main","headRefOid":"{head}","mergeable":"MERGEABLE","mergeStateStatus":"{merge_state}","reviewDecision":"{review_decision}"}}"#
                ),
            )
            .unwrap();
        };
        let preflight = || {
            crate::github::pr_preflight::preflight_pull_request(
                &repo.to_string_lossy(),
                Some(7),
                None,
            )
            .unwrap()
        };
        let send = |action: crate::github::PrAction| {
            tauri::async_runtime::block_on(cmd_github_pr_action(
                repo.to_string_lossy().into_owned(),
                action,
                "me/app".to_string(),
            ))
            .map(|_| ())
            .map_err(|e| e.message)
        };
        let enable =
            |head_oid: &str, override_preflight: bool| crate::github::PrAction::EnableAutoMerge {
                number: 7,
                method: crate::github::PrMergeMethod::Squash,
                head_oid: head_oid.to_string(),
                override_preflight,
                override_reason: None,
            };

        // Waiting on branch protection + required review, with allow_auto_merge off by default.
        write_pr(false, "BLOCKED", "REVIEW_REQUIRED");
        let off_report = preflight();
        assert!(!off_report.auto_merge_allowed);
        assert!(!off_report.merge_gate_passes);
        assert!(!off_report.auto_merge_gate_passes);

        // Turn allow_auto_merge on: immediate merge stays blocked, auto-merge passes without override.
        std::fs::create_dir_all(repo.join(".gitpulse")).unwrap();
        std::fs::write(
            repo.join(".gitpulse/pr-gate-policy.json"),
            r#"{"allow_auto_merge":true}"#,
        )
        .unwrap();
        let waiting_report = preflight();
        assert!(waiting_report.auto_merge_allowed);
        assert!(!waiting_report.merge_gate_passes);
        assert!(
            waiting_report.auto_merge_gate_passes,
            "{:?}",
            waiting_report.blockers
        );
        send(enable(&head, false))
            .expect("auto-merge should succeed on waiting PR without override");
        let calls = std::fs::read_to_string(log).unwrap();
        assert!(
            calls.contains(&format!(
                "pr merge 7 --auto --squash --match-head-commit {head} --repo me/app"
            )),
            "{calls}"
        );

        // CHANGES_REQUESTED still blocks auto-merge.
        write_pr(false, "BLOCKED", "CHANGES_REQUESTED");
        let changes_report = preflight();
        assert!(!changes_report.auto_merge_gate_passes);
        let err = send(enable(&head, false)).unwrap_err();
        assert!(err.contains("CHANGES_REQUESTED"), "{err}");

        // Stale head still blocks auto-merge.
        write_pr(false, "BLOCKED", "REVIEW_REQUIRED");
        let stale = "b".repeat(40);
        let err = send(enable(&stale, false)).unwrap_err();
        assert!(err.contains("stale"), "{err}");

        // Draft PR still blocks auto-merge, and overriding records action="auto_merge".
        write_pr(true, "BLOCKED", "REVIEW_REQUIRED");
        assert!(!preflight().auto_merge_gate_passes);
        let err = send(enable(&head, false)).unwrap_err();
        assert!(err.contains("draft"), "{err}");
        send(enable(&head, true)).expect("override admits draft auto-merge");
        let coord = crate::github::pr_coordinator::PrCoordinator::for_repo(&repo.to_string_lossy());
        let audits = coord.override_audit_records();
        assert!(
            audits
                .iter()
                .any(|r| r.action == "auto_merge" && r.target == "#7"),
            "{audits:?}"
        );
    });
}

/// gh 2.108 refuses to print a job log with colors in it unless told to, and
/// older ones do not know the flag, so it is passed only after such a refusal.
#[cfg(unix)]
#[test]
fn a_job_log_with_colors_is_read_from_a_gh_that_refuses_them() {
    let script = r#"case "$*" in
  *--allow-escape-sequences*) printf '##[group]Run make\n##[endgroup]\n\033[31merror: no\033[0m\n';;
  *logs*) echo 'the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway' >&2; exit 1;;
esac"#;
    with_stub_gh(script, |repo, log| {
        let report = tauri::async_runtime::block_on(cmd_github_pr_check_logs(
            repo.to_string_lossy().into_owned(),
            9,
            "a".repeat(40),
            Some(true),
        ));
        assert!(report.available, "{:?}", report.error);
        assert_eq!(report.steps[0].lines, vec!["error: no"]);
        assert!(report.steps[0].has_error);
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(
            !calls.lines().next().unwrap().contains("--allow-escape"),
            "{calls}"
        );
    });
}

/// A rule about approving reads an approval, although it is sent through the
/// API with its verdict on stdin.
#[cfg(unix)]
#[test]
fn an_approval_is_judged_as_an_approval() {
    let fx = Fixture::new(ALLOW);
    let bin = tempfile::TempDir::new().unwrap();
    crate::test_support::write_path_stub(
        bin.path(),
        "gh",
        &format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
             --version*) echo 'gh version 2.102.0';;\n\
             'pr view'*) echo '{{\"headRefOid\":\"{}\"}}';;\n\
             *pulls/8/*) cat >/dev/null; echo '[]';;\n\
             *) cat >/dev/null; echo '{{\"state\":\"APPROVED\",\"commit_id\":\"{}\"}}';;\n\
             esac\n",
            "c".repeat(40),
            "c".repeat(40)
        ),
        "",
    );
    let _env = crate::test_support::env::bind_env(&fx._serial)
        .set("PATH", crate::test_support::prepend_path_dir(bin.path()));
    git(
        fx.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acme/app.git",
        ],
    );
    let approve = |number, commit: &str| {
        fx.observe(cmd_github_pr_action(
            fx.repo.clone(),
            crate::github::PrAction::Review {
                number,
                verdict: crate::github::PrReviewVerdict::Approve,
                body: String::new(),
                commit_id: Some(commit.repeat(40)),
                comments: Vec::new(),
            },
            "acme/app".to_string(),
        ))
    };

    let (result, seen) = approve(7, "c");
    result.expect("approve");
    assert_eq!(seen.judged.len(), 2, "{:?}", seen.judged);
    assert_eq!(
        seen.judged[0],
        ["gh", "pr", "review", "7", "--approve", "--repo", "acme/app"]
    );
    assert_eq!(seen.judged[1][..4], ["gh", "api", "--method", "POST"]);
    assert!(seen.judged[1].contains(&"repos/acme/app/pulls/7/reviews".to_string()));

    let (moved, seen) = approve(7, "d");
    assert!(moved.map(|_| ()).is_err());
    assert!(seen.judged.is_empty(), "{:?}", seen.judged);

    // `gh` succeeds and the answer holds no review.
    let (unconfirmed, _) = approve(8, "c");
    let refused = unconfirmed.map(|_| ()).map_err(|e| e.message).unwrap_err();
    assert!(
        refused.contains("can't confirm it was recorded"),
        "{refused}"
    );
}

/// Checking a pull request out by number compares the repository on screen too.
#[cfg(unix)]
#[test]
fn a_checkout_by_number_goes_only_to_the_repository_shown() {
    let fx = Fixture::new(ALLOW);
    git(
        fx.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/me/app.git",
        ],
    );
    git(
        fx.path(),
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ],
    );
    git(
        fx.path(),
        &["config", "remote.upstream.gh-resolved", "base"],
    );
    let refused = "This page shows me/app, but this checkout's GitHub repository is now acme/app, so nothing was sent. Refresh to see acme/app, or choose me/app as the GitHub repository again.";

    let (checkout, seen) = fx.observe(cmd_github_checkout_pr(
        fx.repo.clone(),
        7,
        "me/app".to_string(),
    ));
    assert_eq!(
        checkout.map(|_| ()).map_err(|e| e.message).unwrap_err(),
        refused
    );
    assert!(seen.judged.is_empty(), "{:?}", seen.judged);

    let refusals = [
        fx.observe(cmd_github_create_issue(
            fx.repo.clone(),
            "title".to_string(),
            String::new(),
            Vec::new(),
            "me/app".to_string(),
        )),
        fx.observe(cmd_github_trigger_workflow(
            fx.repo.clone(),
            ".github/workflows/ci.yml".to_string(),
            "main".to_string(),
            "me/app".to_string(),
        )),
        fx.observe(cmd_github_rerun_run(
            fx.repo.clone(),
            7,
            "me/app".to_string(),
            None,
            None,
        )),
        fx.observe(cmd_github_cancel_run(
            fx.repo.clone(),
            7,
            "me/app".to_string(),
        )),
    ];
    let profile = tempfile::TempDir::new().unwrap();
    let workbench =
        crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
    let posted = super::app::post_verify_status_as_shown(
        &workbench, &fx.repo, "task", false, false, "me/app",
    );
    assert_eq!(
        posted
            .map(|_| ())
            .map_err(CommandError::into_message)
            .unwrap_err(),
        refused
    );
    for (sent, seen) in refusals {
        assert_eq!(
            sent.map(|_| ()).map_err(|e| e.message).unwrap_err(),
            refused
        );
        assert!(seen.judged.is_empty(), "{:?}", seen.judged);
    }

    let (worktree, seen) = fx.observe(cmd_github_open_pr_worktree(
        fx.repo.clone(),
        7,
        false,
        false,
        "me/app".to_string(),
    ));
    assert_eq!(
        worktree.map(|_| ()).map_err(|e| e.message).unwrap_err(),
        refused
    );
    assert!(seen.judged.is_empty(), "{:?}", seen.judged);
}
