//! Integration tests for the quarantined three-way merge preview in
//! `collision-guard` against committed changes in diverged sibling worktrees.

mod common;

use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use waylode_lib::hooks::{
    collision_decision, run_collision_guard, CollisionFacts, HookInput, HookOutput,
    PermissionDecision,
};
use waylode_lib::insights::{
    preview_committed_merge, CommittedMergePreview, CommittedSiblingOutcome,
    CommittedSiblingPreview, EditReplacement, PendingFileEdit,
};

fn make_config_json(line_count: usize) -> String {
    let mut lines = Vec::with_capacity(line_count + 2);
    lines.push("{".to_string());
    for i in 1..=line_count {
        let comma = if i == line_count { "" } else { "," };
        lines.push(format!("  \"key_{i:03}\": \"value_{i:03}\"{comma}"));
    }
    lines.push("}".to_string());
    lines.join("\n") + "\n"
}

fn replace_lines(content: &str, range: std::ops::RangeInclusive<usize>, tag: &str) -> String {
    let mut out: Vec<String> = content.lines().map(ToString::to_string).collect();
    for line_no in range {
        let idx = line_no - 1;
        out[idx] = out[idx].replace("value_", &format!("{tag}_"));
    }
    out.join("\n") + "\n"
}

struct SiblingFixture {
    _root_dir: tempfile::TempDir,
    main_repo: PathBuf,
    wt_a: PathBuf,
    wt_b: PathBuf,
}

impl SiblingFixture {
    fn new_with_file(rel_path: &str, initial_content: &[u8]) -> Self {
        common::unmetered_spawns();
        let root_dir = tempfile::tempdir().expect("tempdir");
        let main_repo = root_dir.path().join("main");
        std::fs::create_dir_all(&main_repo).expect("create main");

        common::run_git(&main_repo, &["init", "-q", "-b", "main"]);
        common::run_git(
            &main_repo,
            &["config", "--local", "commit.gpgsign", "false"],
        );

        let file_path = main_repo.join(rel_path);
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&file_path, initial_content).expect("write initial");
        common::run_git(&main_repo, &["add", rel_path]);
        common::run_git(&main_repo, &["commit", "-q", "-m", "seed"]);

        let wt_a = root_dir.path().join("wt-a");
        let wt_b = root_dir.path().join("wt-b");
        common::run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "branch-a",
                wt_a.to_str().unwrap(),
            ],
        );
        common::run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "branch-b",
                wt_b.to_str().unwrap(),
            ],
        );
        common::trust_repo(&wt_a);
        common::trust_repo(&wt_b);

        Self {
            _root_dir: root_dir,
            main_repo,
            wt_a,
            wt_b,
        }
    }

    fn commit_in_a(&self, rel_path: &str, content: &[u8], msg: &str) {
        std::fs::write(self.wt_a.join(rel_path), content).expect("write wt_a");
        common::run_git(&self.wt_a, &["add", rel_path]);
        common::run_git(&self.wt_a, &["commit", "-q", "-m", msg]);
    }
}

fn edit_hook_input(cwd: &Path, file_path: &Path, old_string: &str, new_string: &str) -> HookInput {
    HookInput::from_value(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "test-session",
        "cwd": cwd.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": {
            "file_path": file_path.to_string_lossy(),
            "old_string": old_string,
            "new_string": new_string,
        }
    }))
}

fn write_hook_input(cwd: &Path, file_path: &Path, content: Option<&str>) -> HookInput {
    let mut tool_input = json!({
        "file_path": file_path.to_string_lossy(),
    });
    if let Some(text) = content {
        tool_input["content"] = json!(text);
    }
    HookInput::from_value(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "test-session",
        "cwd": cwd.to_string_lossy(),
        "tool_name": "Write",
        "tool_input": tool_input,
    }))
}

fn collect_relative_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.insert(rel.to_path_buf());
            }
        }
    }
    out
}

#[test]
fn overlapping_committed_edit_escalates_to_ask_naming_branch_and_worktree() {
    let base = make_config_json(100);
    let fx = SiblingFixture::new_with_file("config.json", base.as_bytes());

    let committed_a = replace_lines(&base, 10..=15, "branch_a");
    fx.commit_in_a("config.json", committed_a.as_bytes(), "update lines 10-15");

    // Worktree B edits overlapping lines 10-15.
    let old_chunk: String = base.lines().skip(9).take(6).collect::<Vec<_>>().join("\n");
    let new_chunk = old_chunk.replace("value_", "branch_b_");
    let input = edit_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        &old_chunk,
        &new_chunk,
    );

    let output = run_collision_guard(&input);
    let specific = output
        .hook_specific_output
        .as_ref()
        .expect("conflicting committed edit must render a hook decision");
    assert_eq!(specific.permission_decision, Some(PermissionDecision::Ask));
    let reason = specific
        .permission_decision_reason
        .as_deref()
        .unwrap_or_default();
    assert!(reason.contains("config.json"), "{reason}");
    assert!(reason.contains("branch-a"), "{reason}");
    assert!(
        reason.contains("wt-a"),
        "expected conflicting worktree path in reason: {reason}"
    );
    assert!(reason.contains("conflict"), "{reason}");
}

#[test]
fn non_overlapping_committed_edit_merges_cleanly_as_passive_notice() {
    let base = make_config_json(100);
    let fx = SiblingFixture::new_with_file("config.json", base.as_bytes());

    let committed_a = replace_lines(&base, 10..=15, "branch_a");
    fx.commit_in_a("config.json", committed_a.as_bytes(), "update lines 10-15");

    // Worktree B edits non-overlapping lines 80-85.
    let old_chunk: String = base.lines().skip(79).take(6).collect::<Vec<_>>().join("\n");
    let new_chunk = old_chunk.replace("value_", "branch_b_");
    let input = edit_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        &old_chunk,
        &new_chunk,
    );

    let output = run_collision_guard(&input);
    assert_ne!(output, HookOutput::silent());
    let specific = output
        .hook_specific_output
        .as_ref()
        .expect("clean merge preview must emit passive additional_context");
    assert_eq!(
        specific.permission_decision, None,
        "cleanly mergeable edit must not escalate to Ask"
    );
    let ctx = specific.additional_context.as_deref().unwrap_or_default();
    assert!(ctx.contains("config.json"), "{ctx}");
    assert!(ctx.contains("branch-a"), "{ctx}");
    assert!(ctx.contains("clean"), "{ctx}");
    assert!(
        ctx.contains("semantic conflicts"),
        "passive notice must still warn about semantic conflicts: {ctx}"
    );
}

#[test]
fn full_file_write_clean_conflict_and_unreconstructable_fallback() {
    let base = make_config_json(100);
    let fx = SiblingFixture::new_with_file("config.json", base.as_bytes());

    let committed_a = replace_lines(&base, 10..=15, "branch_a");
    fx.commit_in_a("config.json", committed_a.as_bytes(), "update lines 10-15");

    // Clean full-file Write touching only lines 80-85 -> passive notice.
    let clean_write = replace_lines(&base, 80..=85, "branch_b");
    let clean_out = run_collision_guard(&write_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        Some(&clean_write),
    ));
    let clean_specific = clean_out
        .hook_specific_output
        .as_ref()
        .expect("clean full-file write should emit passive notice");
    assert_eq!(clean_specific.permission_decision, None);
    assert!(clean_specific.additional_context.is_some());

    // Conflicting full-file Write touching lines 10-15 -> Ask.
    let conflict_write = replace_lines(&base, 10..=15, "branch_b");
    let conflict_out = run_collision_guard(&write_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        Some(&conflict_write),
    ));
    assert_eq!(
        conflict_out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Ask)
    );

    // Unreconstructable Write (missing content) -> fallback Ask.
    let missing_content_out = run_collision_guard(&write_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        None,
    ));
    assert_eq!(
        missing_content_out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Ask)
    );

    // Unreconstructable NotebookEdit -> fallback Ask.
    let nb_input = HookInput::from_value(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "test-session",
        "cwd": fx.wt_b.to_string_lossy(),
        "tool_name": "NotebookEdit",
        "tool_input": {
            "notebook_path": fx.wt_b.join("config.json").to_string_lossy(),
        }
    }));
    let nb_out = run_collision_guard(&nb_input);
    assert_eq!(
        nb_out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Ask)
    );
}

#[test]
fn binary_and_oversized_files_skip_simulation_and_fall_back_to_ask() {
    // 1. Binary file (contains NUL byte).
    let bin_base = b"header\0v1\nline2\n";
    let fx_bin = SiblingFixture::new_with_file("data.bin", bin_base);
    fx_bin.commit_in_a("data.bin", b"header\0v2\nline2\n", "update binary");

    let bin_out = run_collision_guard(&write_hook_input(
        &fx_bin.wt_b,
        &fx_bin.wt_b.join("data.bin"),
        Some("text replacement"),
    ));
    let bin_specific = bin_out
        .hook_specific_output
        .as_ref()
        .expect("binary file must escalate to Ask");
    assert_eq!(
        bin_specific.permission_decision,
        Some(PermissionDecision::Ask)
    );
    assert!(
        bin_specific
            .permission_decision_reason
            .as_deref()
            .unwrap_or_default()
            .contains("binary"),
        "{:?}",
        bin_specific.permission_decision_reason
    );

    // 2. Oversized file (> 4 MiB).
    let big_len = 4 * 1024 * 1024 + 1024;
    let mut big_base = vec![b'a'; big_len];
    big_base[big_len - 1] = b'\n';
    let fx_big = SiblingFixture::new_with_file("large.txt", &big_base);
    let mut big_a = big_base.clone();
    big_a[0] = b'b';
    fx_big.commit_in_a("large.txt", &big_a, "update large file");

    let big_out = run_collision_guard(&edit_hook_input(
        &fx_big.wt_b,
        &fx_big.wt_b.join("large.txt"),
        "aaaa",
        "cccc",
    ));
    let big_specific = big_out
        .hook_specific_output
        .as_ref()
        .expect("oversized file must escalate to Ask");
    assert_eq!(
        big_specific.permission_decision,
        Some(PermissionDecision::Ask)
    );
    assert!(
        big_specific
            .permission_decision_reason
            .as_deref()
            .unwrap_or_default()
            .contains("4 MiB"),
        "{:?}",
        big_specific.permission_decision_reason
    );
}

#[test]
fn partial_clone_and_timeout_report_gap_in_partial_and_never_return_silent() {
    let base = make_config_json(100);
    let fx = SiblingFixture::new_with_file("config.json", base.as_bytes());
    let committed_a = replace_lines(&base, 10..=15, "branch_a");
    fx.commit_in_a("config.json", committed_a.as_bytes(), "update lines 10-15");

    // 1. Timeout (zero budget) -> reports gap in partial and never returns silent.
    let edit = PendingFileEdit::Replacements(vec![EditReplacement {
        old_string: "value_080".into(),
        new_string: "branch_b_080".into(),
        replace_all: false,
    }]);
    let timed_out_preview =
        preview_committed_merge(&fx.wt_b, &fx.wt_b, "config.json", &edit, Duration::ZERO);
    assert!(
        !timed_out_preview.partial.is_empty(),
        "zero-budget timeout must populate partial"
    );
    let timeout_out = collision_decision(&CollisionFacts {
        ok: true,
        target: "config.json".into(),
        partial: timed_out_preview.partial.clone(),
        committed_preview: Some(timed_out_preview),
        ..Default::default()
    });
    assert_ne!(timeout_out, HookOutput::silent());

    // Sibling-level timeout escalates to Ask and keeps partial.
    let sibling_timeout_out = collision_decision(&CollisionFacts {
        ok: true,
        target: "config.json".into(),
        partial: "committed merge preview timed out on 1 diverged sibling(s)".into(),
        committed_preview: Some(CommittedMergePreview {
            siblings: vec![CommittedSiblingPreview {
                worktree: fx.wt_a.to_string_lossy().into_owned(),
                branch: "branch-a".into(),
                head: "0".repeat(40),
                outcome: CommittedSiblingOutcome::FallbackAsk {
                    reason: "committed merge preview timed out".into(),
                    timed_out: true,
                },
            }],
            partial: "committed merge preview timed out on 1 diverged sibling(s)".into(),
        }),
        ..Default::default()
    });
    assert_eq!(
        sibling_timeout_out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Ask)
    );

    // 2. Partial clone -> refuses preview, populates facts.partial, never silent.
    common::run_git(
        &fx.main_repo,
        &["config", "--local", "remote.origin.promisor", "true"],
    );
    let partial_preview = preview_committed_merge(
        &fx.wt_b,
        &fx.wt_b,
        "config.json",
        &edit,
        Duration::from_secs(5),
    );
    assert!(
        !partial_preview.partial.is_empty(),
        "partial clone must report gap in partial"
    );
    assert!(
        partial_preview.siblings.is_empty(),
        "partial clone must skip merge simulation"
    );

    let old_chunk: String = base.lines().skip(79).take(6).collect::<Vec<_>>().join("\n");
    let new_chunk = old_chunk.replace("value_", "branch_b_");
    let partial_hook_out = run_collision_guard(&edit_hook_input(
        &fx.wt_b,
        &fx.wt_b.join("config.json"),
        &old_chunk,
        &new_chunk,
    ));
    assert_ne!(
        partial_hook_out,
        HookOutput::silent(),
        "partial clone hook output must never be silent"
    );
    let rendered = partial_hook_out.render().expect("non-silent JSON");
    assert!(
        rendered.contains("INCOMPLETE") || rendered.contains("partial"),
        "expected partial-clone gap in hook output: {rendered}"
    );
}

#[test]
fn preview_writes_zero_git_objects_and_leaves_no_scratch_dirs() {
    let base = make_config_json(100);
    let fx = SiblingFixture::new_with_file("config.json", base.as_bytes());
    let committed_a = replace_lines(&base, 10..=15, "branch_a");
    fx.commit_in_a("config.json", committed_a.as_bytes(), "update lines 10-15");

    let objects_dir = fx.main_repo.join(".git").join("objects");
    let objects_before = collect_relative_files(&objects_dir);

    let temp_root = std::env::temp_dir();
    let quarantine_dirs = || -> BTreeSet<String> {
        std::fs::read_dir(&temp_root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("gitpulse-quarantine-").then_some(name)
            })
            .collect()
    };
    let scratch_before = quarantine_dirs();

    // Run both a clean preview and a conflicting preview.
    let clean_edit = PendingFileEdit::Replacements(vec![EditReplacement {
        old_string: "value_080".into(),
        new_string: "branch_b_080".into(),
        replace_all: false,
    }]);
    let clean = preview_committed_merge(
        &fx.wt_b,
        &fx.wt_b,
        "config.json",
        &clean_edit,
        Duration::from_secs(5),
    );
    assert!(clean.all_clean(), "expected clean preview: {clean:?}");

    let conflict_edit = PendingFileEdit::Replacements(vec![EditReplacement {
        old_string: "value_012".into(),
        new_string: "branch_b_012".into(),
        replace_all: false,
    }]);
    let conflict = preview_committed_merge(
        &fx.wt_b,
        &fx.wt_b,
        "config.json",
        &conflict_edit,
        Duration::from_secs(5),
    );
    assert!(
        conflict.requires_ask(),
        "expected conflict preview: {conflict:?}"
    );

    let objects_after = collect_relative_files(&objects_dir);
    assert_eq!(
        objects_before, objects_after,
        "merge preview must write zero objects to .git/objects"
    );

    let scratch_after = quarantine_dirs();
    let leaked: Vec<_> = scratch_after.difference(&scratch_before).collect();
    assert!(
        leaked.is_empty(),
        "merge preview leaked scratch directories: {leaked:?}"
    );
}
