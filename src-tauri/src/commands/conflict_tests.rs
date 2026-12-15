use super::*;

#[test]
fn proposal_commands_load_and_build_resolved_tree() {
    use crate::engine::land_proposals::{create_proposal, CreateProposalRequest};

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "feat/proposal"]);
    std::fs::write(repo.join("shared.txt"), "line1\ntheirs\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "feat"]);
    let feat_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("shared.txt"), "line1\nours\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "main"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid,
            source_commit_oid: feat_oid,
            resolver: "test-model".to_string(),
            requested_by: "tester".to_string(),
            files: vec![crate::engine::land_proposals::ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"line1\nmerged-by-proposal\nline3\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    let repo_str = repo.to_str().unwrap().to_string();
    let snapshot = tauri::async_runtime::block_on(cmd_load_conflict_proposal(
        repo_str.clone(),
        summary.ref_name.clone(),
    ))
    .expect("cmd_load_conflict_proposal");
    assert_eq!(snapshot.proposal_ref, summary.ref_name);
    assert_eq!(snapshot.files.len(), 1);
    assert_eq!(snapshot.files[0].file_path, "shared.txt");
    assert!(snapshot.files[0].proposed_marker_free);

    let built = tauri::async_runtime::block_on(cmd_build_resolved_proposal_tree(
        repo_str,
        BuildProposalTreeInput {
            proposal_ref: summary.ref_name,
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
            target_tip_oid: None,
            resolutions: vec![ProposalFileResolutionInput {
                file_path: "shared.txt".to_string(),
                revision: Some(snapshot.files[0].snapshot.revision.clone()),
                choice: ProposalResolutionChoiceInput::AcceptProposal,
            }],
        },
    ))
    .expect("cmd_build_resolved_proposal_tree");
    assert_eq!(built.resolved_files, vec!["shared.txt".to_string()]);
    assert!(!built.tree_oid.is_empty());
}

#[test]
#[ignore]
fn bench_cmd_conflict_snapshot_50_chunks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Bench"]);
    crate::test_support::git_in(repo, &["config", "user.email", "bench@example.com"]);

    let mut base = String::new();
    let mut ours = String::new();
    let mut theirs = String::new();
    for i in 0..50 {
        for j in 0..6 {
            let ctx = format!("context_{i}_{j}\n");
            base.push_str(&ctx);
            ours.push_str(&ctx);
            theirs.push_str(&ctx);
        }
        base.push_str(&format!("base_line_{i}_a\nbase_line_{i}_b\n"));
        ours.push_str(&format!("ours_line_{i}_a\nours_line_{i}_b\n"));
        theirs.push_str(&format!("theirs_line_{i}_a\ntheirs_line_{i}_b\n"));
    }

    std::fs::write(repo.join("many.txt"), &base).unwrap();
    crate::test_support::git_in(repo, &["add", "many.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "incoming"]);
    std::fs::write(repo.join("many.txt"), &theirs).unwrap();
    crate::test_support::git_in(repo, &["add", "many.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "incoming"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("many.txt"), &ours).unwrap();
    crate::test_support::git_in(repo, &["add", "many.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "ours"]);

    // Start conflicting merge
    let status = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge", "incoming"])
        .status()
        .expect("git merge");
    assert!(!status.success(), "expected merge conflict");
    crate::test_support::trust_repo(repo);

    let canonical = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let repo_str = canonical.to_str().unwrap().to_string();

    // Warmup
    let warm = tauri::async_runtime::block_on(cmd_conflict_snapshot(
        repo_str.clone(),
        "many.txt".to_string(),
    ))
    .expect("warmup snapshot");
    assert_eq!(warm.document.as_ref().unwrap().total_conflicts, 50);

    let runs = 15usize;
    let mut latencies_ms = Vec::with_capacity(runs);
    let mut spawn_counts = Vec::with_capacity(runs);
    let mut merge_file_spawns = 0usize;

    for _ in 0..runs {
        let before = crate::engine::process::spawn_log::spawns_in(&canonical).len();
        let start = std::time::Instant::now();
        let snap = tauri::async_runtime::block_on(cmd_conflict_snapshot(
            repo_str.clone(),
            "many.txt".to_string(),
        ))
        .expect("snapshot");
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let spawns = crate::engine::process::spawn_log::spawns_in(&canonical);
        let delta = &spawns[before..];
        merge_file_spawns += delta
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "merge-file"))
            .count();
        spawn_counts.push(delta.len());
        latencies_ms.push(elapsed);
        assert_eq!(snap.document.as_ref().unwrap().total_conflicts, 50);
    }

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let median = latencies_ms[runs / 2];
    let q1 = latencies_ms[runs / 4];
    let q3 = latencies_ms[(runs * 3) / 4];
    let iqr = q3 - q1;
    let p95 = latencies_ms[((runs as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(runs - 1)];
    let spawns_min = *spawn_counts.iter().min().unwrap();
    let spawns_max = *spawn_counts.iter().max().unwrap();

    println!(
        "BENCH cmd_conflict_snapshot (50 chunks, {runs} runs): median={median:.2}ms p95={p95:.2}ms IQR={iqr:.2}ms (Q1={q1:.2}ms Q3={q3:.2}ms) spawns={spawns_min}..{spawns_max} merge_file_spawns={merge_file_spawns}"
    );
}

#[test]
fn rerere_lifecycle_and_save_with_gate_recording() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Rerere"]);
    crate::test_support::git_in(repo, &["config", "user.email", "rerere@example.com"]);

    std::fs::write(repo.join("conflict.txt"), "top\nbase_line\nbottom\n").unwrap();
    crate::test_support::git_in(repo, &["add", "conflict.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "branch-b"]);
    std::fs::write(repo.join("conflict.txt"), "top\ntheirs_line\nbottom\n").unwrap();
    crate::test_support::git_in(repo, &["add", "conflict.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "theirs"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("conflict.txt"), "top\nours_line\nbottom\n").unwrap();
    crate::test_support::git_in(repo, &["add", "conflict.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "ours"]);
    crate::test_support::trust_repo(repo);

    let repo_str = repo.to_str().unwrap().to_string();

    // 1. Enable rerere via cmd_rerere_set_enabled
    let enabled_res =
        tauri::async_runtime::block_on(cmd_rerere_set_enabled(repo_str.clone(), true))
            .expect("cmd_rerere_set_enabled(true)");
    assert!(enabled_res.output.ok);

    // 2. Trigger conflict
    let merge_status = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge", "branch-b"])
        .status()
        .expect("git merge");
    assert!(!merge_status.success());

    // 3. Snapshot must populate base_content and line origins in-process without git merge-file
    let canonical = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let before_spawns = crate::engine::process::spawn_log::spawns_in(&canonical).len();
    let snap = tauri::async_runtime::block_on(cmd_conflict_snapshot(
        repo_str.clone(),
        "conflict.txt".to_string(),
    ))
    .expect("snapshot");
    let spawns = crate::engine::process::spawn_log::spawns_in(&canonical);
    let merge_file_count = spawns[before_spawns..]
        .iter()
        .filter(|argv| argv.iter().any(|arg| arg == "merge-file"))
        .count();
    assert_eq!(merge_file_count, 0, "must not spawn git merge-file");
    let doc = snap.document.as_ref().expect("parsed document");
    let chunk = doc
        .segments
        .iter()
        .find_map(|s| match s {
            crate::diff::FileSegment::Conflict(c) => Some(c.as_ref()),
            _ => None,
        })
        .expect("conflict chunk");
    assert_eq!(chunk.base_content.as_deref(), Some("base_line"));
    assert!(!chunk.base_line_origins.is_empty());

    // 4. Save resolution via save_with_gate — must record postimage into .git/rr-cache
    let save_outcome = crate::diff::conflict_session::save(
        &repo_str,
        &crate::diff::conflict_session::ConflictSaveRequest {
            file_path: "conflict.txt".to_string(),
            revision: snap.revision.clone(),
            choice: crate::diff::conflict_session::ConflictFileChoice::Chunks(vec![
                crate::diff::ConflictResolutionChoice::Custom("merged_by_user".to_string()),
            ]),
        },
    )
    .expect("save resolution");
    assert!(save_outcome.staged);

    // 5. List .git/rr-cache entries and preview preimage/postimage
    let list =
        tauri::async_runtime::block_on(cmd_rerere_list(repo_str.clone())).expect("cmd_rerere_list");
    assert!(list.enabled);
    assert!(
        !list.entries.is_empty(),
        "save_with_gate should have recorded a rerere entry"
    );
    let entry_id = list.entries[0].id.clone();
    assert!(list.entries[0].has_preimage);
    assert!(list.entries[0].has_postimage);

    let preview =
        tauri::async_runtime::block_on(cmd_rerere_preview(repo_str.clone(), entry_id.clone()))
            .expect("cmd_rerere_preview");
    assert_eq!(preview.id, entry_id);
    assert!(preview.preimage.is_some());
    assert!(preview
        .postimage
        .as_deref()
        .is_some_and(|p| p.contains("merged_by_user")));

    // 6. Reset merge, re-trigger conflict, test cmd_rerere_apply
    crate::test_support::git_in(repo, &["reset", "--hard", "HEAD"]);
    let merge_status2 = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge", "branch-b"])
        .status()
        .expect("git merge 2");
    assert!(!merge_status2.success());

    let apply_res = tauri::async_runtime::block_on(cmd_rerere_apply(repo_str.clone()))
        .expect("cmd_rerere_apply");
    assert!(apply_res.output.ok);

    // 7. Test cmd_rerere_forget on conflict.txt
    let forget_res = tauri::async_runtime::block_on(cmd_rerere_forget(
        repo_str.clone(),
        "conflict.txt".to_string(),
    ))
    .expect("cmd_rerere_forget");
    assert!(forget_res.output.ok);

    // 8. Test cmd_rerere_gc
    let gc_res =
        tauri::async_runtime::block_on(cmd_rerere_gc(repo_str.clone())).expect("cmd_rerere_gc");
    assert!(gc_res.output.ok);

    // 9. Test ConflictFileChoice::Base whole-file resolution
    crate::test_support::git_in(repo, &["reset", "--hard", "HEAD"]);
    let _ = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge", "branch-b"])
        .status();
    let snap2 = tauri::async_runtime::block_on(cmd_conflict_snapshot(
        repo_str.clone(),
        "conflict.txt".to_string(),
    ))
    .expect("snapshot 2");
    let base_save = crate::diff::conflict_session::save(
        &repo_str,
        &crate::diff::conflict_session::ConflictSaveRequest {
            file_path: "conflict.txt".to_string(),
            revision: snap2.revision,
            choice: crate::diff::conflict_session::ConflictFileChoice::Base,
        },
    )
    .expect("save Base");
    assert!(base_save.staged);
    assert_eq!(
        std::fs::read_to_string(repo.join("conflict.txt")).unwrap(),
        "top\nbase_line\nbottom\n"
    );
}
