// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::procguard::LockedSpawn;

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
fn cmd_land_resolved_proposal_verifies_and_lands_end_to_end() {
    use crate::engine::land_proposals::{create_proposal, CreateProposalRequest};

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"check\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", ".waylode/ci.toml", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "feat/proposal-land"]);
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
            tip_oid: main_oid.clone(),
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
    assert_eq!(snapshot.target_branch.as_deref(), Some("main"));

    let outcome = tauri::async_runtime::block_on(cmd_land_resolved_proposal(
        repo_str,
        LandResolvedProposalInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: "main".to_string(),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
            expected_target_tip_oid: Some(main_oid),
            tree_oid: None,
            resolutions: vec![ProposalFileResolutionInput {
                file_path: "shared.txt".to_string(),
                revision: Some(snapshot.files[0].snapshot.revision.clone()),
                choice: ProposalResolutionChoiceInput::AcceptProposal,
            }],
            resolver: None,
            requested_by: None,
            commit_message: None,
            session: None,
            resolver_session: None,
        },
    ))
    .expect("cmd_land_resolved_proposal");

    assert_eq!(outcome.target_branch, "main");
    assert!(outcome.green_ref_advanced);
    assert!(outcome.proposal_dropped);
    assert_eq!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim(),
        outcome.landed_oid
    );
    assert_eq!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/gitpulse/green/main"])
            .unwrap()
            .trim(),
        outcome.landed_oid
    );
    assert!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "--verify", &summary.ref_name])
            .is_err(),
        "proposal ref must be dropped after landing"
    );
}

/// `main` and `feat` conflict in `shared.txt`, with a parked proposal and a CI
/// step that passes. Returns the proposal and `main`'s tip.
fn parked_proposal(
    repo: &std::path::Path,
    ci_step: &str,
) -> (crate::engine::land_proposals::ProposalSummary, String) {
    use crate::engine::land_proposals::{
        create_proposal, CreateProposalRequest, ProposedFileInput,
    };
    let git = |args: &[&str]| crate::test_support::git_in(repo, args);
    let head = || {
        crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    };
    git(&["init", "-b", "main", "."]);
    git(&["config", "user.name", "Tester"]);
    git(&["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(repo.join(".waylode/ci.toml"), ci_step).unwrap();
    std::fs::write(
        repo.join("Makefile"),
        "check:\n\tgit status --porcelain\n\tgit log -1 --oneline\n\tgit rev-parse 'HEAD^{tree}'\n\tgit describe --always\n",
    )
    .unwrap();
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "base"]);
    git(&["checkout", "-b", "feat"]);
    std::fs::write(repo.join("shared.txt"), "theirs\n").unwrap();
    git(&["commit", "-am", "feat"]);
    let feat = head();
    git(&["checkout", "main"]);
    std::fs::write(repo.join("shared.txt"), "ours\n").unwrap();
    git(&["commit", "-am", "main"]);
    let tip = head();
    crate::test_support::trust_repo(repo);
    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: tip.clone(),
            source_commit_oid: feat,
            resolver: "test-model".to_string(),
            requested_by: "tester".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"merged-by-proposal\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");
    (summary, tip)
}

const PASSING_CI_STEP: &str =
    "[[step]]\nname = \"check\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n";

fn land_shared_txt(
    repo: &std::path::Path,
    summary: &crate::engine::land_proposals::ProposalSummary,
    tree_oid: Option<String>,
    choice: Option<ProposalResolutionChoiceInput>,
) -> Result<crate::engine::land_queue::ResolvedProposalLandOutcome, IpcError> {
    tauri::async_runtime::block_on(cmd_land_resolved_proposal(
        repo.to_str().unwrap().to_string(),
        LandResolvedProposalInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: "main".to_string(),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
            expected_target_tip_oid: None,
            tree_oid,
            resolutions: choice
                .into_iter()
                .map(|choice| ProposalFileResolutionInput {
                    file_path: "shared.txt".to_string(),
                    revision: None,
                    choice,
                })
                .collect(),
            resolver: None,
            requested_by: None,
            commit_message: None,
            session: None,
            resolver_session: None,
        },
    ))
}

#[test]
fn a_landing_refuses_a_tree_its_resolutions_do_not_build() {
    use crate::engine::git_cli::git_text;

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    let (summary, tip) = parked_proposal(repo, PASSING_CI_STEP);
    let main = || {
        git_text(repo, &["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim()
            .to_string()
    };
    let tree_for = |choice| {
        tauri::async_runtime::block_on(cmd_build_resolved_proposal_tree(
            repo.to_str().unwrap().to_string(),
            BuildProposalTreeInput {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: None,
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolutionInput {
                    file_path: "shared.txt".to_string(),
                    revision: None,
                    choice,
                }],
            },
        ))
        .expect("build tree")
        .tree_oid
    };
    let ours = || {
        ProposalResolutionChoiceInput::SessionChoice(
            crate::diff::conflict_session::ConflictFileChoice::Ours,
        )
    };
    let stale = tree_for(ProposalResolutionChoiceInput::AcceptProposal);

    // Built from an earlier choice, from no choice at all, and never built.
    for (tree, choice) in [
        (stale.clone(), Some(ours())),
        (stale.clone(), None),
        ("0".repeat(40), Some(ours())),
    ] {
        let landed = land_shared_txt(repo, &summary, Some(tree), choice);
        assert!(landed.is_err(), "landed {:?}", landed.unwrap().tree_oid);
        assert_eq!(main(), tip, "a refused landing must not move main");
    }
    assert!(git_text(repo, &["rev-parse", "--verify", &summary.ref_name]).is_ok());

    let current = tree_for(ours());
    let landed = land_shared_txt(repo, &summary, Some(current.clone()), Some(ours()))
        .expect("the tree the resolutions build still lands");
    assert_eq!(landed.tree_oid, current);
}

/// Steps run by a landing get no object-directory override, so the commit they
/// test has to be in the repository. The run's own verification note is read
/// back the same way. Unix only, for the quoting in its Makefile; the note
/// itself is checked on every platform by the next test.
#[cfg(unix)]
#[test]
fn a_ci_step_that_runs_git_passes_and_the_landed_commit_keeps_its_verification_note() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    let (summary, _tip) = parked_proposal(
        repo,
        "[[step]]\nname = \"git in scratch\"\nprogram = \"make\"\nargs = [\"check\"]\n",
    );
    let landed = land_shared_txt(
        repo,
        &summary,
        None,
        Some(ProposalResolutionChoiceInput::AcceptProposal),
    )
    .expect("a step that runs git in the scratch checkout must pass");
    let note = crate::engine::git_cli::git_text(
        repo,
        &[
            "notes",
            "--ref=refs/notes/gitpulse/verification",
            "show",
            &landed.landed_oid,
        ],
    )
    .expect("the landed commit must keep its verification note");
    assert!(note.contains("git in scratch=passed"), "{note}");
}

#[test]
fn a_landing_records_its_verification_note_even_when_no_step_runs_git() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    let (summary, _tip) = parked_proposal(repo, PASSING_CI_STEP);
    let landed = land_shared_txt(
        repo,
        &summary,
        None,
        Some(ProposalResolutionChoiceInput::AcceptProposal),
    )
    .expect("land");
    let noted = crate::engine::git_cli::git_text(
        repo,
        &[
            "notes",
            "--ref=refs/notes/gitpulse/verification",
            "show",
            &landed.landed_oid,
        ],
    );
    assert!(noted.is_ok(), "no verification note on the landed commit");
}

fn seed_conflict_test_devmap(
    repo: &std::path::Path,
    head_sha: &str,
    rel_path: &str,
    source: &str,
    symbols: &[(&str, usize, usize)],
) {
    let canon = repo.canonicalize().unwrap();
    let db_path = devmap_extract::paths::store_path(&canon);
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let store = devmap_store::Store::open(&db_path).unwrap();
    store.bind_repo_root(&canon).unwrap();
    drop(store);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute("INSERT INTO paths (id, path) VALUES (1, ?1)", [rel_path])
        .unwrap();
    let analysis = format!(
        r#"{{"total_files":1,"total_symbols":{},"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#,
        symbols.len()
    );
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (head_sha, &analysis, canon.to_string_lossy().as_ref()),
    )
    .unwrap();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    crate::test_support::stamp_current_resolver_epoch(&conn);
    let content_hash = devmap_extract::source_identity(source) as i64;
    let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
        grammar: "rust".to_string(),
        grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
    })
    .unwrap();
    let sym_json: Vec<serde_json::Value> = symbols
        .iter()
        .map(|(name, start, end)| {
            serde_json::json!({
                "name": name,
                "qualified_name": format!("{rel_path}::{name}"),
                "kind": "Function",
                "span": { "start_byte": start, "end_byte": end },
                "is_exported": true
            })
        })
        .collect();
    let extraction_json = serde_json::json!({
        "file_path": rel_path,
        "language": "rust",
        "content_hash": content_hash as u64,
        "parse_outcome": "Clean",
        "symbols": sym_json,
        "imports": [],
        "calls": []
    })
    .to_string();
    conn.execute(
        "INSERT INTO file_payloads
           (payload_id, file_id, content_hash, language,
            parse_outcome_json, engine_json, extraction_json,
            entry_wiring_json, grammar_version, analyzer_version)
         VALUES (1, 1, ?1, 'rust', '\"Clean\"', ?2, ?3, '[]', ?4, ?5)",
        (
            content_hash,
            &engine_json,
            &extraction_json,
            &grammar_ver,
            &analyzer_ver,
        ),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
         VALUES (1, 1, 1, NULL)",
        [],
    )
    .unwrap();
    for (ord, (name, start, end)) in symbols.iter().enumerate() {
        let qname = format!("{rel_path}::{name}");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (1, ?1, ?2, ?3, 'Function', ?4, ?5, 1)",
            (ord as i64, *name, &qname, *start as i64, *end as i64),
        )
        .unwrap();
    }
}

#[test]
fn cmd_auto_resolve_all_conflicts_resolves_tier1_and_tier2_leaves_ambiguous_untouched() {
    use crate::engine::conflict_resolver::ResolutionTier;

    let _serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);

    let base_imports = "use std::collections::HashMap;\n\nfn main() {}\n";
    let base_symbols = "fn alpha() -> i32 { 1 }\nfn beta() -> i32 { 2 }\n";
    let base_ambiguous = "line1\nshared\nline3\n";

    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/imports.rs"), base_imports).unwrap();
    std::fs::write(repo.join("src/symbols.rs"), base_symbols).unwrap();
    std::fs::write(repo.join("src/ambiguous.txt"), base_ambiguous).unwrap();
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);
    let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    let a_s = base_symbols.find("fn alpha").unwrap();
    let a_e = base_symbols[a_s..].find('}').unwrap() + a_s + 1;
    let b_s = base_symbols.find("fn beta").unwrap();
    let b_e = base_symbols[b_s..].find('}').unwrap() + b_s + 1;
    seed_conflict_test_devmap(
        repo,
        &base_oid,
        "src/symbols.rs",
        base_symbols,
        &[("alpha", a_s, a_e), ("beta", b_s, b_e)],
    );

    crate::test_support::git_in(repo, &["checkout", "-b", "feat/batch"]);
    std::fs::write(
        repo.join("src/imports.rs"),
        "use std::collections::HashMap;\nuse std::io;\n\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/symbols.rs"),
        "fn alpha() -> i32 { 1 }\nfn beta() -> i32 { 20 }\n",
    )
    .unwrap();
    std::fs::write(repo.join("src/ambiguous.txt"), "line1\ntheirs\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "feat"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(
        repo.join("src/imports.rs"),
        "use std::collections::HashMap;\nuse std::fs;\n\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/symbols.rs"),
        "fn alpha() -> i32 { 10 }\nfn beta() -> i32 { 2 }\n",
    )
    .unwrap();
    std::fs::write(repo.join("src/ambiguous.txt"), "line1\nours\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "main"]);

    // Trigger a merge conflict across all three files.
    let merge_out = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge", "feat/batch"])
        .output_locked()
        .expect("git merge");
    assert!(!merge_out.status.success(), "merge must conflict");

    crate::test_support::trust_repo(repo);
    let repo_str = repo.to_str().unwrap().to_string();

    // Single-file preview check.
    let single = tauri::async_runtime::block_on(cmd_auto_resolve_conflict(
        repo_str.clone(),
        "src/imports.rs".to_string(),
    ))
    .expect("cmd_auto_resolve_conflict");
    assert!(single.resolved);
    assert_eq!(single.tier, Some(ResolutionTier::Tier1Imports));
    assert!(single
        .resolved_text
        .as_deref()
        .unwrap()
        .contains("use std::io;"));

    // Batch preview check (no writes or staging).
    let preview = tauri::async_runtime::block_on(cmd_auto_resolve_all_conflicts(
        repo_str.clone(),
        AutoResolveAllRequest {
            apply: false,
            expected_revisions: Vec::new(),
        },
    ))
    .expect("batch preview");
    assert!(!preview.apply);
    assert_eq!(preview.total_conflicted, 3);
    assert_eq!(preview.resolved_count, 2);
    assert_eq!(preview.applied_count, 0);
    assert_eq!(preview.unresolved_count, 1);
    assert!(preview.stopped_on_error.is_none());

    let imp = preview
        .files
        .iter()
        .find(|f| f.file_path == "src/imports.rs")
        .unwrap();
    assert!(imp.resolved);
    assert_eq!(imp.tier, Some(ResolutionTier::Tier1Imports));

    let sym = preview
        .files
        .iter()
        .find(|f| f.file_path == "src/symbols.rs")
        .unwrap();
    assert!(sym.resolved);
    assert_eq!(sym.tier, Some(ResolutionTier::Tier2DevMapSymbolDisjoint));

    let amb = preview
        .files
        .iter()
        .find(|f| f.file_path == "src/ambiguous.txt")
        .unwrap();
    assert!(!amb.resolved);
    assert!(amb.reason.is_some());

    let allow_verdict = |target: &str| crate::harness::PolicyVerdict {
        status: crate::harness::PolicyStatus::Allowed,
        checked: true,
        target: target.to_string(),
        rule: String::new(),
        severity: String::new(),
        reason: String::new(),
        demoted: String::new(),
        task_id: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        detail: String::new(),
        detail_code: String::new(),
        ticket_id: String::new(),
        key_id: String::new(),
    };

    // Batch apply with stale revision must fail closed without writing any file.
    let stale_apply = auto_resolve_all_conflicts_with_gate(
        &repo_str,
        &AutoResolveAllRequest {
            apply: true,
            expected_revisions: vec![AutoResolveBatchFileInput {
                file_path: "src/imports.rs".to_string(),
                revision: "stale-revision".to_string(),
            }],
        },
        |_, _| Ok(allow_verdict("file")),
        |_| Ok(allow_verdict("cmd")),
    )
    .expect("stale apply returns status report");
    assert_eq!(stale_apply.applied_count, 0);
    assert!(stale_apply.stopped_on_error.is_some());

    // Batch apply with matching revisions stages Tier 1 + Tier 2 and leaves ambiguous untouched.
    let expected_revisions: Vec<AutoResolveBatchFileInput> = preview
        .files
        .iter()
        .filter(|f| f.resolved)
        .map(|f| AutoResolveBatchFileInput {
            file_path: f.file_path.clone(),
            revision: f.revision.clone(),
        })
        .collect();
    let applied = auto_resolve_all_conflicts_with_gate(
        &repo_str,
        &AutoResolveAllRequest {
            apply: true,
            expected_revisions,
        },
        |_, _| Ok(allow_verdict("file")),
        |_| Ok(allow_verdict("cmd")),
    )
    .expect("batch apply");
    assert!(applied.apply);
    assert_eq!(applied.applied_count, 2);
    assert_eq!(applied.unresolved_count, 1);
    assert!(applied.stopped_on_error.is_none());
    assert!(applied.policy.is_some());

    let remaining = conflict_session::list_conflicted_paths(&repo_str).unwrap();
    assert_eq!(remaining, vec!["src/ambiguous.txt".to_string()]);
    let merged_symbols = std::fs::read_to_string(repo.join("src/symbols.rs")).unwrap();
    assert!(merged_symbols.contains("10"));
    assert!(merged_symbols.contains("20"));
    assert!(!merged_symbols.contains("<<<<<<<"));
}

fn init_conflicted_repo(file_count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("base {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "incoming"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("theirs {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "incoming"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("ours {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "ours"]);

    // Merge produces conflicts; non-zero exit is expected.
    let _ = crate::engine::git_cli::git_captured(repo, &["merge", "incoming"]);
    crate::test_support::trust_repo(repo);
    dir
}

#[test]
fn cmd_get_mergetool_config_and_unconfigured_launch_error() {
    let dir = init_conflicted_repo(1);
    let repo_str = dir.path().to_str().unwrap().to_string();

    // Ensure merge.tool is unset locally
    let _ = crate::engine::git_cli::git_captured(dir.path(), &["config", "--unset", "merge.tool"]);
    let cfg = tauri::async_runtime::block_on(cmd_get_mergetool_config(repo_str.clone()))
        .expect("cmd_get_mergetool_config");
    assert!(!cfg.configured);
    assert!(cfg.tool.is_none());

    let err = GitWriter::launch_mergetool(&repo_str, "file_0.txt")
        .expect_err("launch without merge.tool must fail");
    assert!(
        err.contains("git config merge.tool"),
        "expected setup hint, got: {}",
        err.message()
    );
}

#[test]
fn launch_mergetool_rejects_path_traversal_and_spawns_non_blocking() {
    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap().to_string();

    // Configure a no-op mergetool so launch returns immediately without GUI.
    crate::test_support::git_in(repo, &["config", "merge.tool", "noop"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.cmd", "true"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.trustExitCode", "true"]);

    let cfg = tauri::async_runtime::block_on(cmd_get_mergetool_config(repo_str.clone()))
        .expect("cmd_get_mergetool_config");
    assert!(cfg.configured);
    assert_eq!(cfg.tool.as_deref(), Some("noop"));

    let traversal_err = GitWriter::launch_mergetool(&repo_str, "../outside.txt")
        .expect_err("path traversal must be rejected");
    assert!(!traversal_err.message().is_empty());

    let started = std::time::Instant::now();
    let tool = GitWriter::launch_mergetool(&repo_str, "file_0.txt")
        .expect("configured mergetool launch should succeed");
    assert_eq!(tool, "noop");
    assert!(
        started.elapsed()
            < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5)),
        "launch should return non-blocking"
    );
}

/// An ended merge tool must not stay behind as a zombie for as long as the app runs.
#[cfg(unix)]
#[test]
fn an_ended_merge_tool_is_reaped() {
    let dir = init_conflicted_repo(1);
    let pid = crate::engine::git_cli::git_spawn_detached(dir.path(), &["--version"])
        .expect("start git")
        .to_string();
    let listed = || {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid])
            .output_locked()
            .expect("run ps");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert!(
        crate::test_support::wait_until(std::time::Duration::from_secs(60), || listed().is_empty()),
        "the ended git is still listed: {}",
        listed()
    );
}

/// The button's own route, gate included: Manvi has to accept the marked
/// `git mergetool` line the app runs, or the external tool cannot be opened.
#[test]
fn cmd_launch_mergetool_opens_the_configured_tool_through_the_gate() {
    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    crate::test_support::trust_repo(repo);
    crate::test_support::git_in(repo, &["config", "merge.tool", "noop"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.cmd", "true"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.trustExitCode", "true"]);
    let launched = tauri::async_runtime::block_on(cmd_launch_mergetool(
        repo.to_str().unwrap().to_string(),
        "file_0.txt".to_string(),
    ))
    .expect("the app may open the configured merge tool");
    assert_eq!(launched.output, "noop");
}

#[test]
fn cmd_bulk_resolve_conflicts_handles_multi_file_ours_theirs_and_partial_failure() {
    let dir = init_conflicted_repo(3);
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap().to_string();

    // Resolve file_0 and file_1 as Ours, plus one non-conflicted path that should fail per-file.
    let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str.clone(),
        vec![
            "file_0.txt".to_string(),
            "file_1.txt".to_string(),
            "not_conflicted.txt".to_string(),
        ],
        crate::engine::git_writer::BulkResolveSide::Ours,
    ))
    .expect("bulk resolve ours");

    assert!(
        res.output.op_snapshot_ref.starts_with("refs/gitpulse/ops/"),
        "expected op snapshot ref, got {}",
        res.output.op_snapshot_ref
    );
    assert_eq!(
        res.output.resolved,
        vec!["file_0.txt".to_string(), "file_1.txt".to_string()]
    );
    assert_eq!(res.output.failed.len(), 1);
    assert_eq!(res.output.failed[0].path, "not_conflicted.txt");
    assert_eq!(
        std::fs::read_to_string(repo.join("file_0.txt")).unwrap(),
        "ours 0\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("file_1.txt")).unwrap(),
        "ours 1\n"
    );

    // Resolve remaining file_2 as Theirs.
    let res2 = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str,
        vec!["file_2.txt".to_string()],
        crate::engine::git_writer::BulkResolveSide::Theirs,
    ))
    .expect("bulk resolve theirs");
    assert_eq!(res2.output.resolved, vec!["file_2.txt".to_string()]);
    assert!(res2.output.failed.is_empty());
    assert_eq!(
        std::fs::read_to_string(repo.join("file_2.txt")).unwrap(),
        "theirs 2\n"
    );

    // No unmerged files remain.
    let unmerged = crate::engine::git_cli::git_text(repo, &["ls-files", "-u"]).unwrap();
    assert!(
        unmerged.trim().is_empty(),
        "expected no unmerged files, got: {unmerged}"
    );
}

#[test]
fn cmd_bulk_resolve_conflicts_handles_delete_modify_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("gone.txt"), "base\n").unwrap();
    crate::test_support::git_in(repo, &["add", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "deleter"]);
    crate::test_support::git_in(repo, &["rm", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "delete gone.txt"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("gone.txt"), "modified on main\n").unwrap();
    crate::test_support::git_in(repo, &["add", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "modify gone.txt"]);

    let _ = crate::engine::git_cli::git_captured(repo, &["merge", "deleter"]);
    crate::test_support::trust_repo(repo);

    let repo_str = repo.to_str().unwrap().to_string();
    let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str,
        vec!["gone.txt".to_string()],
        crate::engine::git_writer::BulkResolveSide::Theirs,
    ))
    .expect("bulk resolve delete/modify as theirs");

    assert_eq!(res.output.resolved, vec!["gone.txt".to_string()]);
    assert!(res.output.failed.is_empty());
    assert!(
        !repo.join("gone.txt").exists(),
        "deleted side must remove file"
    );
    let unmerged = crate::engine::git_cli::git_text(repo, &["ls-files", "-u"]).unwrap();
    assert!(unmerged.trim().is_empty());
}

/// The side that deleted a path resolves it with `git rm -f`. That line used to
/// run behind a verdict given for `git checkout`; it is judged as itself, and a
/// refusal of it leaves every file, the index and the op log untouched.
#[test]
fn bulk_resolve_judges_the_removal_it_runs_and_a_refusal_writes_nothing() {
    use crate::engine::git_writer::{BulkResolveSide, OP_REF_PREFIX};
    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    // Give a second path a delete/modify conflict: stages 1 and 2, no stage 3.
    let blob = crate::engine::git_cli::git_text(repo, &["rev-parse", ":2:file_0.txt"]).unwrap();
    let blob = blob.trim();
    crate::engine::git_cli::git_with_stdin(
        repo,
        &["update-index", "--index-info"],
        format!("100644 {blob} 1\tgone.txt\n100644 {blob} 2\tgone.txt\n").as_bytes(),
    )
    .unwrap();
    std::fs::write(repo.join("gone.txt"), "still here\n").unwrap();

    let repo_str = repo.to_str().unwrap();
    let paths = ["file_0.txt".to_string(), "gone.txt".to_string()];
    let state = || {
        (
            crate::engine::git_cli::git_text(repo, &["ls-files", "-s"]).unwrap(),
            std::fs::read_to_string(repo.join("file_0.txt")).unwrap(),
            std::fs::read_to_string(repo.join("gone.txt")).ok(),
            crate::engine::git_cli::git_text(repo, &["for-each-ref", OP_REF_PREFIX]).unwrap(),
        )
    };
    let before = state();
    let mut judged: Vec<String> = Vec::new();
    let refused = GitWriter::bulk_resolve_conflicts_with_gate(
        repo_str,
        &paths,
        BulkResolveSide::Theirs,
        &mut |argv| {
            judged.push(argv.join(" "));
            if argv[1] == "rm" {
                return Err("refused by the fixture".into());
            }
            Ok(())
        },
    )
    .expect_err("a refused removal refuses the batch");
    assert_eq!(refused.message(), "refused by the fixture");
    assert_eq!(
        judged,
        [
            "git add -- :(literal)file_0.txt",
            "git rm -f -- :(literal)gone.txt",
        ]
    );
    assert_eq!(state(), before, "a refusal must write nothing");

    let outcome = GitWriter::bulk_resolve_conflicts_with_gate(
        repo_str,
        &paths,
        BulkResolveSide::Theirs,
        &mut |_| Ok(()),
    )
    .expect("allowed");
    assert_eq!(outcome.resolved, paths);
    assert!(!repo.join("gone.txt").exists());
}

/// Manvi refuses a `git checkout` or `git rm` line of more than 64 paths whole,
/// so a bigger selection has to reach it in several lines. With Manvi installed
/// the first half goes through the real gate.
#[test]
fn bulk_resolve_takes_more_paths_than_one_judged_line_holds() {
    use crate::engine::git_writer::{BulkResolveSide, MAX_GATED_DISCARD_PATHS};
    let count = MAX_GATED_DISCARD_PATHS + 1;
    let names: Vec<String> = (0..count).map(|i| format!("file_{i}.txt")).collect();

    let dir = init_conflicted_repo(count);
    crate::test_support::trust_repo(dir.path());
    let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        dir.path().to_str().unwrap().to_string(),
        names.clone(),
        BulkResolveSide::Ours,
    ))
    .expect("keep one side of 65 files");
    assert_eq!(res.output.resolved, names);

    // Every path deleted on their side: stages 1 and 2, no stage 3.
    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    let blob = crate::engine::git_cli::git_text(repo, &["rev-parse", ":2:file_0.txt"]).unwrap();
    let blob = blob.trim();
    let gone: Vec<String> = (0..count).map(|i| format!("gone_{i}.txt")).collect();
    let mut index = String::new();
    for name in &gone {
        index.push_str(&format!(
            "100644 {blob} 1\t{name}\n100644 {blob} 2\t{name}\n"
        ));
        std::fs::write(repo.join(name), "still here\n").unwrap();
    }
    crate::engine::git_cli::git_with_stdin(
        repo,
        &["update-index", "--index-info"],
        index.as_bytes(),
    )
    .unwrap();
    let mut judged: Vec<Vec<String>> = Vec::new();
    let outcome = GitWriter::bulk_resolve_conflicts_with_gate(
        repo.to_str().unwrap(),
        &gone,
        BulkResolveSide::Theirs,
        &mut |argv| {
            judged.push(argv.iter().map(|arg| arg.to_string()).collect());
            Ok(())
        },
    )
    .expect("remove 65 files");
    assert_eq!(outcome.resolved, gone);
    let operands: Vec<usize> = judged.iter().map(|line| line.len() - 4).collect();
    assert_eq!(operands, [MAX_GATED_DISCARD_PATHS, 1]);
    let judged_paths: Vec<String> = judged.into_iter().flat_map(|l| l[4..].to_vec()).collect();
    let literal: Vec<String> = gone.iter().map(|p| format!(":(literal){p}")).collect();
    assert_eq!(judged_paths, literal, "every removed path is judged, once");
}

/// A file may be called `.e*`. Read as a pattern that name covers `.env`, so
/// what is judged and what git gets is the name itself, and `.env` is not touched.
#[cfg(unix)]
#[test]
fn bulk_resolve_takes_a_file_named_like_a_pattern_as_that_file() {
    use crate::engine::git_writer::BulkResolveSide;
    use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
    use crate::harness::sidecar::{bind_test_binary, test_serial};
    const NAME: &str = ".e*";
    const LITERAL: &str = ":(literal).e*";
    for (side, conflict_stages, expected) in [
        (
            BulkResolveSide::Ours,
            [1, 2, 3].as_slice(),
            [
                vec!["git", "checkout", "--ours", "--", LITERAL],
                vec!["git", "add", "--", LITERAL],
            ],
        ),
        (
            BulkResolveSide::Theirs,
            [1, 2].as_slice(),
            [
                vec!["git", "checkout", "--theirs", "--", LITERAL],
                vec!["git", "rm", "-f", "--", LITERAL],
            ],
        ),
    ] {
        let serial = test_serial();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        let dir = init_conflicted_repo(1);
        let repo = dir.path();
        crate::test_support::trust_repo(repo);
        let blob = crate::engine::git_cli::git_text(repo, &["rev-parse", ":2:file_0.txt"]).unwrap();
        let index: String = conflict_stages
            .iter()
            .map(|stage| format!("100644 {} {stage}\t{NAME}\n", blob.trim()))
            .collect();
        crate::engine::git_cli::git_with_stdin(
            repo,
            &["update-index", "--index-info"],
            index.as_bytes(),
        )
        .unwrap();
        std::fs::write(repo.join(NAME), "still here\n").unwrap();
        std::fs::write(repo.join(".env"), "KEEP=1\n").unwrap();
        crate::test_support::git_in(repo, &["add", "-f", ".env"]);
        let env_entry =
            || crate::engine::git_cli::git_text(repo, &["ls-files", "-s", "--", ".env"]).unwrap();
        let staged = env_entry();

        let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
            repo.to_str().unwrap().to_string(),
            vec![NAME.to_string()],
            side,
        ))
        .expect("resolve the file named .e*");

        assert_eq!(res.output.resolved, [NAME]);
        assert_eq!(
            std::fs::read_to_string(repo.join(".env")).unwrap(),
            "KEEP=1\n"
        );
        assert_eq!(env_entry(), staged, "the entry of .env is not touched");
        assert_eq!(repo.join(NAME).exists(), conflict_stages.contains(&3));
        let marked: Vec<serde_json::Value> = requests(harness.path())
            .into_iter()
            .map(|request| request["host_argv"].clone())
            .collect();
        assert_eq!(marked, expected.map(|line| serde_json::json!(line)));
    }
}

#[test]
fn benchmark_bulk_resolve_20_files_and_mergetool_launch_5x() {
    let mut bulk_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let dir = init_conflicted_repo(20);
        let repo_str = dir.path().to_str().unwrap().to_string();
        let paths: Vec<String> = (0..20).map(|i| format!("file_{i}.txt")).collect();
        let t0 = std::time::Instant::now();
        let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
            repo_str,
            paths,
            crate::engine::git_writer::BulkResolveSide::Ours,
        ))
        .expect("bulk resolve 20 files");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res.output.resolved.len(), 20);
        assert!(res.output.failed.is_empty());
        bulk_ms.push(elapsed_ms);
    }
    bulk_ms.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "BENCH bulk_resolve_20_files (5 runs): min={:.1}ms median={:.1}ms max={:.1}ms",
        bulk_ms[0], bulk_ms[2], bulk_ms[4]
    );

    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    crate::test_support::git_in(repo, &["config", "merge.tool", "noop"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.cmd", "true"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.trustExitCode", "true"]);
    let repo_str = repo.to_str().unwrap().to_string();

    let mut launch_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let tool =
            GitWriter::launch_mergetool(&repo_str, "file_0.txt").expect("launch noop mergetool");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(tool, "noop");
        launch_ms.push(elapsed_ms);
    }
    launch_ms.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "BENCH launch_mergetool_noop (5 runs): min={:.1}ms median={:.1}ms max={:.1}ms",
        launch_ms[0], launch_ms[2], launch_ms[4]
    );
}

#[test]
fn cmd_list_conflict_proposals_lists_all_proposals_beyond_10_ref_inventory_cap() {
    use crate::engine::land_proposals::{
        create_proposal, CreateProposalRequest, ProposedFileInput,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);
    let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    // Create two conflicting branches to park two proposals.
    crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/one", &base_oid]);
    std::fs::write(repo.join("shared.txt"), "one\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "one"]);
    let one_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/two", &base_oid]);
    std::fs::write(repo.join("shared.txt"), "two\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "two"]);
    let two_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("shared.txt"), "main\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "main"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    let p1 = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid.clone(),
            source_commit_oid: one_oid,
            resolver: "land-queue".to_string(),
            requested_by: "feat/one".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"resolved-one\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("proposal 1");

    let p2 = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "release".to_string(),
            tip_oid: main_oid.clone(),
            source_commit_oid: two_oid,
            resolver: "mechanical".to_string(),
            requested_by: "feat/two".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"resolved-two\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("proposal 2");

    // Create 15 refs/gitpulse/turns/* refs so total refs/gitpulse/* exceeds the 10-ref inventory cap.
    for i in 0..15 {
        let ref_name = format!("refs/gitpulse/turns/turn-{i:02}");
        crate::test_support::git_in(repo, &["update-ref", &ref_name, &main_oid]);
    }

    let repo_str = repo.to_str().unwrap().to_string();
    let all = tauri::async_runtime::block_on(cmd_list_conflict_proposals(repo_str.clone(), None))
        .expect("cmd_list_conflict_proposals all");
    assert_eq!(all.skipped, 0);
    let listed_refs: Vec<&str> = all.proposals.iter().map(|p| p.ref_name.as_str()).collect();
    assert_eq!(listed_refs.len(), 2);
    assert!(listed_refs.contains(&p1.ref_name.as_str()));
    assert!(listed_refs.contains(&p2.ref_name.as_str()));

    let main_only = tauri::async_runtime::block_on(cmd_list_conflict_proposals(
        repo_str,
        Some("main".to_string()),
    ))
    .expect("cmd_list_conflict_proposals filtered");
    assert_eq!(main_only.proposals.len(), 1);
    assert_eq!(main_only.proposals[0].ref_name, p1.ref_name);
}
