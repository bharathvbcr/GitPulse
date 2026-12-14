//! The turn-checkpoint hook calls, through the real hook entry points.
//!
//! Cross-platform tests run on Linux, macOS, and Windows; macOS desktop
//! mailbox tests remain gated behind `#[cfg(target_os = "macos")]`.

use super::*;
use crate::procguard::LockedSpawn;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Arc;

fn input(root: &Path) -> HookInput {
    HookInput {
        cwd: root.to_string_lossy().into_owned(),
        session_id: "sess-1".into(),
        last_assistant_message: "done\nsecond line".into(),
        ..HookInput::default()
    }
}

fn profile(enabled: Option<bool>) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    if let Some(enabled) = enabled {
        std::fs::write(
            dir.path().join("tools.json"),
            format!(r#"{{"version":1,"turn_checkpoints":{{"enabled":{enabled}}}}}"#),
        )
        .unwrap();
    }
    dir
}

/// Not `test_support::git_in`: it trusts a repository the moment it is
/// initialised, and one case here needs a repository nobody approved.
fn git(dir: &Path, args: &[&str]) {
    let mut command = std::process::Command::new("git");
    crate::test_support::pin_git(&mut command);
    let out = command
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_git_repo(trusted: bool) -> (tempfile::TempDir, PathBuf) {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    if trusted {
        crate::test_support::trust_repo(&repo);
    }
    (repo_dir, repo)
}

#[test]
fn an_explicitly_disabled_or_unreadable_setting_attempts_nothing() {
    let (_repo_dir, repo) = init_git_repo(true);
    let disabled_dir = profile(Some(false));
    let outcome = at_boundary_in(
        Some(disabled_dir.path().to_path_buf()),
        &repo.to_string_lossy(),
        &input(&repo),
        TurnEvent::TurnStart,
        Duration::from_millis(500),
        |_, _, _| panic!("disabled setting must not reach transport"),
    );
    assert_eq!(outcome, Outcome::Disabled);

    let broken_dir = tempfile::TempDir::new().unwrap();
    std::fs::write(broken_dir.path().join("tools.json"), "{ not json").unwrap();
    let outcome = at_boundary_in(
        Some(broken_dir.path().to_path_buf()),
        &repo.to_string_lossy(),
        &input(&repo),
        TurnEvent::TurnEnd,
        Duration::from_millis(500),
        |_, _, _| panic!("unreadable setting must not reach transport"),
    );
    assert_eq!(outcome, Outcome::Disabled);
}

#[test]
fn the_label_is_one_redacted_bounded_line() {
    let long = format!("{}\nsecond", "é".repeat(2000));
    let label = label_of(&long);
    assert!(label.len() <= MAX_LABEL_BYTES);
    assert!(!label.contains('\n'));
    assert_eq!(label_of("\n\n  \n"), "");
}

// ── Cross-platform tests (Linux, macOS, Windows) ─────────────────────────────

#[test]
fn cross_platform_at_turn_start_and_turn_end_capture_instead_of_not_captured() {
    let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial());
    let home = tempfile::tempdir().unwrap();
    let config_dir = home.path().join(".config").join("waylode");
    std::fs::create_dir_all(&config_dir).unwrap();
    // Enable full checkpoints via tools.json so refs/gitpulse/turns/* are also written.
    let tools_json = config_dir.join("tools.json");
    std::fs::write(
        &tools_json,
        r#"{"version":1,"turn_checkpoints":{"enabled":true}}"#,
    )
    .unwrap();
    let _env = env
        .set("HOME", home.path())
        .set("XDG_CONFIG_HOME", home.path().join(".config"))
        .set("GITPULSE_TOOL_CONFIG", &tools_json)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(super::super::AGENT_KIND_ENV);

    let (_repo_dir, repo) = init_git_repo(true);
    std::fs::write(repo.join("start.rs"), "pub fn start() {}\n").unwrap();

    let start_outcome = at_turn_start(&input(&repo));
    assert!(
        matches!(start_outcome, Outcome::Answered { ref outcome, .. } if outcome == "captured"),
        "expected captured at turn_start, got {start_outcome:?}"
    );

    std::fs::write(repo.join("end.rs"), "pub fn end() {}\n").unwrap();
    let end_outcome = at_turn_end(&input(&repo));
    assert!(
        matches!(end_outcome, Outcome::Answered { ref outcome, .. } if outcome == "captured"),
        "expected captured at turn_end, got {end_outcome:?}"
    );

    let listed =
        crate::engine::turn_checkpoint::list_turn_checkpoints(repo.to_str().unwrap(), 10).unwrap();
    assert_eq!(listed.entries.len(), 2, "{listed:?}");
    assert_eq!(listed.entries[0].event.as_deref(), Some("turn_end"));
    assert_eq!(listed.entries[1].event.as_deref(), Some("turn_start"));

    // Verify turn path ledger recorded the touched files.
    let ledger = crate::insights::turn_ledger::read_for_worktree(
        &repo,
        crate::insights::turn_ledger::now_ms(),
    )
    .unwrap();
    assert!(
        ledger.entries.len() >= 2,
        "expected ledger entries, got {:?}",
        ledger.entries
    );
    assert!(ledger
        .entries
        .iter()
        .any(|e| e.paths.iter().any(|p| p == "end.rs")));
}

#[test]
fn cross_platform_default_metadata_mode_records_paths_without_writing_turn_refs() {
    let (_repo_dir, repo) = init_git_repo(true);
    let empty_profile = profile(None);
    std::fs::write(repo.join("meta.rs"), "pub fn meta() {}\n").unwrap();

    let outcome = at_boundary_in(
        Some(empty_profile.path().to_path_buf()),
        &repo.to_string_lossy(),
        &input(&repo),
        TurnEvent::TurnEnd,
        Duration::from_secs(5),
        |_, _, _| panic!("metadata mode should not use desktop mailbox"),
    );
    assert_eq!(
        outcome,
        Outcome::Answered {
            outcome: "captured".into(),
            reason: Some("metadata_only".into()),
        }
    );

    // No refs/gitpulse/turns/* written in metadata-only mode.
    let refs = std::process::Command::new("git")
        .args(["for-each-ref", "refs/gitpulse/turns"])
        .current_dir(&repo)
        .output_locked()
        .unwrap();
    assert!(
        refs.stdout.is_empty(),
        "metadata mode must not write turn refs: {}",
        String::from_utf8_lossy(&refs.stdout)
    );

    // Turn path ledger contains meta.rs.
    let ledger = crate::insights::turn_ledger::read_for_worktree(
        &repo,
        crate::insights::turn_ledger::now_ms(),
    )
    .unwrap();
    assert!(ledger
        .entries
        .iter()
        .any(|e| e.paths.iter().any(|p| p == "meta.rs")));
}

#[test]
fn cross_platform_security_invariants_exclude_env_oversized_and_secret_untracked_files() {
    let (_repo_dir, repo) = init_git_repo(true);
    std::fs::write(repo.join(".env"), "API_KEY=secret\n").unwrap();
    std::fs::write(repo.join(".env.local"), "LOCAL=secret\n").unwrap();
    let secret_token = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    std::fs::write(repo.join("leaked.txt"), format!("token={secret_token}\n")).unwrap();
    std::fs::write(repo.join("safe.rs"), "pub fn ok() {}\n").unwrap();
    // Create an oversized file (> MAX_SCAN_FILE_BYTES = 8 MiB) sparsely.
    let big = std::fs::File::create(repo.join("oversized.bin")).unwrap();
    big.set_len(crate::engine::turn_checkpoint::MAX_SCAN_FILE_BYTES + 1024)
        .unwrap();

    let result = crate::engine::turn_checkpoint::record_local_turn_checkpoint(
        repo.to_str().unwrap(),
        crate::tool_config::TurnCheckpointMode::Full,
        TurnEvent::TurnEnd,
        Some("sess-sec"),
        Some("security check"),
    );
    assert_eq!(
        result.outcome,
        crate::engine::turn_checkpoint::CaptureOutcome::Captured
    );
    assert_eq!(result.omissions.env_files, 2, "{:?}", result.omissions);
    assert_eq!(result.omissions.secret_flagged, 1, "{:?}", result.omissions);
    assert_eq!(result.omissions.too_large, 1, "{:?}", result.omissions);
    assert_eq!(
        result.omissions.untracked_admitted, 1,
        "{:?}",
        result.omissions
    );
    assert!(result.omissions.is_partial());

    let commit = result.commit.expect("checkpoint commit");
    let tree_out = std::process::Command::new("git")
        .args(["ls-tree", "-r", "--name-only", &commit])
        .current_dir(&repo)
        .output_locked()
        .unwrap();
    let files: Vec<&str> = std::str::from_utf8(&tree_out.stdout)
        .unwrap()
        .lines()
        .collect();
    assert!(files.contains(&"safe.rs"), "{files:?}");
    assert!(!files.contains(&".env"), "{files:?}");
    assert!(!files.contains(&".env.local"), "{files:?}");
    assert!(!files.contains(&"leaked.txt"), "{files:?}");
    assert!(!files.contains(&"oversized.bin"), "{files:?}");
}

#[test]
fn cross_platform_concurrent_turn_boundaries_across_worktrees_do_not_corrupt_refs_or_ledger() {
    let (_repo_dir, repo) = init_git_repo(true);
    let wt_parent = tempfile::tempdir().unwrap();
    let mut worktrees = vec![repo.clone()];
    for i in 0..4 {
        let wt = wt_parent.path().join(format!("wt-{i}"));
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("lane/{i}"),
                wt.to_str().unwrap(),
                "main",
            ],
        );
        let wt_canon = std::fs::canonicalize(&wt).unwrap();
        crate::test_support::trust_repo(&wt_canon);
        std::fs::write(wt_canon.join(format!("lane_{i}.rs")), format!("// {i}\n")).unwrap();
        worktrees.push(wt_canon);
    }

    let handles: Vec<_> = worktrees
        .iter()
        .enumerate()
        .map(|(idx, wt)| {
            let wt = wt.clone();
            std::thread::spawn(move || {
                let res = crate::engine::turn_checkpoint::record_local_turn_checkpoint(
                    wt.to_str().unwrap(),
                    crate::tool_config::TurnCheckpointMode::Full,
                    TurnEvent::TurnEnd,
                    Some(&format!("sess-{idx}")),
                    Some(&format!("turn {idx}")),
                );
                assert!(
                    matches!(
                        res.outcome,
                        crate::engine::turn_checkpoint::CaptureOutcome::Captured
                            | crate::engine::turn_checkpoint::CaptureOutcome::Unchanged
                            | crate::engine::turn_checkpoint::CaptureOutcome::Coalesced
                    ),
                    "unexpected outcome for wt {idx}: {res:?}"
                );
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    // Verify all worktrees have intact checkpoint lists and the ledger has zero corrupt lines.
    for wt in &worktrees {
        let listed =
            crate::engine::turn_checkpoint::list_turn_checkpoints(wt.to_str().unwrap(), 10)
                .expect("list_turn_checkpoints must succeed");
        assert!(!listed.entries.is_empty(), "missing checkpoint for {wt:?}");
    }
    let ledger = crate::insights::turn_ledger::read_for_worktree(
        &repo,
        crate::insights::turn_ledger::now_ms(),
    )
    .unwrap();
    assert_eq!(ledger.skipped, 0, "no corrupt ledger lines");
    assert!(ledger.entries.len() >= worktrees.len());
}

#[test]
fn committed_sibling_edit_at_turn_end_is_visible_to_collision_guard_until_landed_on_base() {
    let (_repo_dir, main_repo) = init_git_repo(true);
    std::fs::write(
        main_repo.join("auth.rs"),
        "pub fn auth() -> bool { true }\n",
    )
    .unwrap();
    git(&main_repo, &["add", "auth.rs"]);
    git(&main_repo, &["commit", "-q", "-m", "add auth"]);

    let wt_parent = tempfile::tempdir().unwrap();
    let sibling = wt_parent.path().join("agent-a");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/auth",
            sibling.to_str().unwrap(),
            "main",
        ],
    );
    let sibling = std::fs::canonicalize(&sibling).unwrap();
    crate::test_support::trust_repo(&sibling);

    // Agent A edits AND commits auth.rs, then triggers a turn-end checkpoint.
    std::fs::write(sibling.join("auth.rs"), "pub fn auth() -> bool { false }\n").unwrap();
    git(&sibling, &["add", "auth.rs"]);
    git(&sibling, &["commit", "-q", "-m", "update auth"]);
    let cap = crate::engine::turn_checkpoint::record_local_turn_checkpoint(
        sibling.to_str().unwrap(),
        crate::tool_config::TurnCheckpointMode::Metadata,
        TurnEvent::TurnEnd,
        Some("sess-a"),
        Some("committed auth"),
    );
    assert_eq!(
        cap.outcome,
        crate::engine::turn_checkpoint::CaptureOutcome::Captured
    );

    // Agent B on main attempts to edit auth.rs: collision_guard_evaluated must warn (ask).
    let edit_input = HookInput {
        hook_event_name: "PreToolUse".into(),
        session_id: "sess-b".into(),
        cwd: main_repo.to_string_lossy().into_owned(),
        tool_name: "Edit".into(),
        file_path: main_repo.join("auth.rs").to_string_lossy().into_owned(),
        ..HookInput::default()
    };
    let (waivable, _, _) = super::super::collision_guard_evaluated(
        &edit_input,
        Duration::from_secs(5),
        crate::tool_config::SharedCheckoutGuardMode::Ask,
        |_| Some(crate::harness::FileScopeCheck::Unbound { unscoped: None }),
    );
    let decision = waivable
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision);
    assert_eq!(
        decision,
        Some(super::super::PermissionDecision::Ask),
        "expected collision_guard_evaluated to ask on committed sibling edit, got {:?}",
        waivable.render()
    );

    // Now land feat/auth onto main (default_base): collision must clear automatically.
    git(&main_repo, &["merge", "--no-edit", "feat/auth"]);
    let (after_land, _, _) = super::super::collision_guard_evaluated(
        &edit_input,
        Duration::from_secs(5),
        crate::tool_config::SharedCheckoutGuardMode::Ask,
        |_| Some(crate::harness::FileScopeCheck::Unbound { unscoped: None }),
    );
    assert!(
        after_land.is_silent(),
        "expected landed branch to clear collision automatically, got {:?}",
        after_land.render()
    );
}

#[test]
fn plain_git_commit_outside_any_hook_still_triggers_committed_collision_fallback() {
    let (_repo_dir, main_repo) = init_git_repo(true);
    std::fs::write(main_repo.join("billing.rs"), "pub fn bill() {}\n").unwrap();
    git(&main_repo, &["add", "billing.rs"]);
    git(&main_repo, &["commit", "-q", "-m", "add billing"]);

    let wt_parent = tempfile::tempdir().unwrap();
    let sibling = wt_parent.path().join("plain-git-wt");
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/billing",
            sibling.to_str().unwrap(),
            "main",
        ],
    );
    let sibling = std::fs::canonicalize(&sibling).unwrap();
    crate::test_support::trust_repo(&sibling);

    // Commit directly with plain git — NO Claude hook, NO turn checkpoint, NO turn-paths.jsonl.
    std::fs::write(sibling.join("billing.rs"), "pub fn bill() { /* v2 */ }\n").unwrap();
    git(&sibling, &["add", "billing.rs"]);
    git(&sibling, &["commit", "-q", "-m", "plain git commit"]);

    let edit_input = HookInput {
        hook_event_name: "PreToolUse".into(),
        session_id: "sess-b".into(),
        cwd: main_repo.to_string_lossy().into_owned(),
        tool_name: "Edit".into(),
        file_path: main_repo.join("billing.rs").to_string_lossy().into_owned(),
        ..HookInput::default()
    };
    let (waivable, _, _) = super::super::collision_guard_evaluated(
        &edit_input,
        Duration::from_secs(5),
        crate::tool_config::SharedCheckoutGuardMode::Ask,
        |_| Some(crate::harness::FileScopeCheck::Unbound { unscoped: None }),
    );
    let decision = waivable
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision);
    assert_eq!(
        decision,
        Some(super::super::PermissionDecision::Ask),
        "expected plain-Git HEAD-diff fallback to flag committed sibling edit, got {:?}",
        waivable.render()
    );
}

#[test]
fn non_claude_turn_checkpoint_subcommand_captures_turn_boundaries() {
    let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial());
    let home = tempfile::tempdir().unwrap();
    let config_dir = home.path().join(".config").join("waylode");
    std::fs::create_dir_all(&config_dir).unwrap();
    let tools_json = config_dir.join("tools.json");
    std::fs::write(
        &tools_json,
        r#"{"version":1,"turn_checkpoints":{"mode":"metadata"}}"#,
    )
    .unwrap();
    let _env = env
        .set("HOME", home.path())
        .set("XDG_CONFIG_HOME", home.path().join(".config"))
        .set("GITPULSE_TOOL_CONFIG", &tools_json)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(super::super::AGENT_KIND_ENV);

    let (_repo_dir, repo) = init_git_repo(true);
    std::fs::write(repo.join("codex.rs"), "pub fn codex() {}\n").unwrap();

    let hook_input = HookInput {
        hook_event_name: "turn_end".into(),
        session_id: "codex-session-1".into(),
        cwd: repo.to_string_lossy().into_owned(),
        ..HookInput::default()
    };
    let out = super::super::dispatch("turn-checkpoint", Some("turn_end"), &hook_input).unwrap();
    assert!(out.is_silent());

    let ledger = crate::insights::turn_ledger::read_for_worktree(
        &repo,
        crate::insights::turn_ledger::now_ms(),
    )
    .unwrap();
    assert!(
        ledger
            .entries
            .iter()
            .any(|e| e.event == "turn_end" && e.paths.iter().any(|p| p == "codex.rs")),
        "expected turn-checkpoint subcommand to record codex.rs, got {:?}",
        ledger.entries
    );
}

// ── macOS desktop mailbox tests ──────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn probe() -> (
    Arc<AtomicBool>,
    impl FnOnce(
            PathBuf,
            crate::desktop::instance::Request,
            Duration,
        ) -> Result<serde_json::Value, String>
        + Send
        + 'static,
) {
    let reached = Arc::new(AtomicBool::new(false));
    let flag = reached.clone();
    (reached, move |_dir, request, _deadline| {
        flag.store(true, Ordering::SeqCst);
        assert!(matches!(
            request,
            crate::desktop::instance::Request::RecordTurnCheckpoint { .. }
        ));
        Ok(serde_json::json!({"outcome": "captured"}))
    })
}

#[cfg(target_os = "macos")]
#[test]
fn an_enabled_setting_sends_one_request_and_reports_the_answer() {
    let root = tempfile::TempDir::new().unwrap();
    let dir = profile(Some(true));
    let (reached, reach) = probe();
    let outcome = at_boundary_in(
        Some(dir.path().to_path_buf()),
        &root.path().to_string_lossy(),
        &input(root.path()),
        TurnEvent::TurnEnd,
        Duration::from_millis(500),
        reach,
    );
    assert!(reached.load(Ordering::SeqCst));
    assert_eq!(
        outcome,
        Outcome::Answered {
            outcome: "captured".into(),
            reason: None
        }
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_owner_that_does_not_know_the_request_reads_as_not_captured() {
    let root = tempfile::TempDir::new().unwrap();
    let dir = profile(Some(true));
    let outcome = at_boundary_in(
        Some(dir.path().to_path_buf()),
        &root.path().to_string_lossy(),
        &input(root.path()),
        TurnEvent::TurnStart,
        Duration::from_millis(500),
        |_, _, _| Err("malformed request: unknown variant `record_turn_checkpoint`".into()),
    );
    assert_eq!(
        outcome,
        Outcome::NotCaptured("not captured: app does not support checkpoints".into())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_slow_app_is_abandoned_at_the_deadline_without_failing_the_hook() {
    let root = tempfile::TempDir::new().unwrap();
    let dir = profile(Some(true));
    let started = std::time::Instant::now();
    let outcome = at_boundary_in(
        Some(dir.path().to_path_buf()),
        &root.path().to_string_lossy(),
        &input(root.path()),
        TurnEvent::TurnStart,
        Duration::from_millis(100),
        |_, _, _| {
            std::thread::sleep(Duration::from_secs(3));
            Ok(serde_json::json!({"outcome": "captured"}))
        },
    );
    assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)));
    assert!(matches!(outcome, Outcome::NotCaptured(_)), "{outcome:?}");
}

#[cfg(target_os = "macos")]
const SESSION: &str = "8a2f4b10-3c9e-4d12-8b77-112233445566";

#[cfg(target_os = "macos")]
struct Wired {
    _env: crate::test_support::env::EnvBinding<'static>,
    _home: tempfile::TempDir,
    _profile: tempfile::TempDir,
    _owner: crate::desktop::instance::Primary,
    _registered: Box<dyn std::any::Any>,
    _repo_dir: tempfile::TempDir,
    repo: PathBuf,
}

#[cfg(target_os = "macos")]
fn wired(enabled: bool, trusted: bool) -> Wired {
    let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial());
    let home = tempfile::tempdir().unwrap();
    let env = env
        .set("HOME", home.path())
        .set("XDG_CONFIG_HOME", home.path().join(".config"))
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(super::super::AGENT_KIND_ENV);
    let (repo_dir, repo) = init_git_repo(trusted);
    let profile = tempfile::tempdir().unwrap();
    std::fs::write(
        profile.path().join("tools.json"),
        format!(r#"{{"version":1,"turn_checkpoints":{{"enabled":{enabled}}}}}"#),
    )
    .unwrap();
    let crate::desktop::instance::Claim::Primary(owner) =
        crate::desktop::instance::claim(profile.path(), Duration::from_secs(2))
    else {
        panic!("expected to own the mailbox");
    };
    owner.attach_turn_checkpointer(std::sync::Arc::new(|request| {
        crate::engine::turn_checkpoint::serve_turn_checkpoint_with(request, &|| true)
    }));
    let registered: Box<dyn std::any::Any> =
        Box::new(super::super::test_apps::register(&repo, profile.path()));
    Wired {
        _env: env,
        _home: home,
        _profile: profile,
        _owner: owner,
        _registered: registered,
        _repo_dir: repo_dir,
        repo,
    }
}

#[cfg(target_os = "macos")]
impl Wired {
    fn input(&self, event: &str) -> HookInput {
        HookInput {
            hook_event_name: event.into(),
            session_id: SESSION.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            last_assistant_message: "finished the thing".into(),
            ..HookInput::default()
        }
    }

    fn checkpoints(&self) -> Vec<crate::engine::turn_checkpoint::TurnCheckpointSummary> {
        crate::engine::turn_checkpoint::list_turn_checkpoints(self.repo.to_str().unwrap(), 10)
            .map(|list| list.entries)
            .unwrap_or_default()
    }

    fn ledger_rows(&self) -> usize {
        crate::ledger::tail(self.repo.to_str().unwrap(), 0, 100)
            .map(|rows| {
                rows.iter()
                    .filter(|r| r.action == crate::ledger::TURN_CHECKPOINT_ACTION)
                    .count()
            })
            .unwrap_or(0)
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_prompt_submit_through_the_real_hook_takes_a_turn_start_checkpoint() {
    let w = wired(true, true);
    std::fs::write(w.repo.join("new.txt"), "n\n").unwrap();
    let _ = super::super::run_peer_inbox(&w.input("UserPromptSubmit"));
    let taken = w.checkpoints();
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].event.as_deref(), Some("turn_start"));
    assert_eq!(taken[0].session_id.as_deref(), Some(SESSION));
    assert_eq!(w.ledger_rows(), 1);
    let _ = super::super::run_peer_inbox(&w.input("PostToolUse"));
    assert_eq!(w.checkpoints().len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn a_stop_that_ends_the_turn_takes_a_turn_end_checkpoint_and_one_that_continues_does_not() {
    use crate::agent_mailbox::{EnvelopeProvenance, Mailbox};
    let w = wired(true, true);
    std::fs::write(w.repo.join("edited.txt"), "e\n").unwrap();
    let mailbox = Mailbox::at_default().unwrap();
    let stop = HookInput {
        host: super::super::HostKind::Antigravity,
        termination_reason: "NO_TOOL_CALL".into(),
        ..w.input("Stop")
    };

    mailbox
        .deposit_with_provenance(
            SESSION,
            "msg-1",
            "peer says hi",
            EnvelopeProvenance::PeerAgent {
                msg_id: "msg-1".into(),
                from_peer: "claude:peer-1".into(),
                provider: "claude".into(),
                branch: "main".into(),
                thread_key: "t".into(),
                hop: 1,
                max_hops: 6,
                truncated_in_bus: false,
                repo_root: w.repo.to_string_lossy().into_owned(),
            },
            std::time::SystemTime::now(),
        )
        .unwrap();
    assert!(super::super::stop_continue_in(&mailbox, &stop).is_some());
    assert!(
        w.checkpoints().is_empty(),
        "a continuing stop is not a turn end"
    );
    assert_eq!(w.ledger_rows(), 0);

    assert!(super::super::stop_continue_in(&mailbox, &stop).is_none());
    let taken = w.checkpoints();
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].event.as_deref(), Some("turn_end"));
    assert_eq!(taken[0].label, "finished the thing");
    assert_eq!(w.ledger_rows(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn a_claude_stop_through_deliver_takes_a_turn_end_checkpoint_without_peer_opt_in() {
    let w = wired(true, true);
    std::fs::write(w.repo.join("edited.txt"), "e\n").unwrap();
    let out = super::super::deliver::run(&HookInput {
        host: super::super::HostKind::Claude,
        ..w.input("Stop")
    })
    .unwrap();
    assert!(out.is_silent());
    let taken = w.checkpoints();
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].event.as_deref(), Some("turn_end"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_disabled_setting_or_an_untrusted_repository_leaves_no_ref_and_no_ledger_row() {
    for (enabled, trusted) in [(false, true), (true, false)] {
        let w = wired(enabled, trusted);
        let _ = super::super::run_peer_inbox(&w.input("UserPromptSubmit"));
        assert_eq!(
            at_turn_end(&w.input("Stop")),
            Outcome::Disabled,
            "enabled={enabled} trusted={trusted}"
        );
        let refs = std::process::Command::new("git")
            .args(["for-each-ref", "refs/gitpulse"])
            .current_dir(&w.repo)
            .output_locked()
            .unwrap();
        assert!(
            refs.stdout.is_empty(),
            "enabled={enabled} trusted={trusted}"
        );
        assert_eq!(w.ledger_rows(), 0);
    }
}
