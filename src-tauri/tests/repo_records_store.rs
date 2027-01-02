// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for the unified portable campaign & restack SQLite store
//! (`<state_dir>/repo-records.v1.sqlite`), covering:
//! - Moving a repository on disk while preserving lookup via `portable_repo_id`
//! - One-time idempotent import of legacy `<state_dir>/campaigns/<repo-key>` and
//!   `<state_dir>/restacks/<repo-key>` JSON files without deleting originals
//! - `workspace_pack::pack_workspace` / `unpack_workspace` round-trip with
//!   `VACUUM INTO`, `PRAGMA quick_check(1)`, `!force` protection, and campaign
//!   `repo_path` / `worktree_path` rebinding
//! - Schema version & corruption validation
//! - Agent containment policy protection for `repo-records.v1.sqlite` and WAL/SHM sidecars

mod common;

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use waylode_lib::campaigns::dag::{
    load_supervisor, save_supervisor, CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole,
};
use waylode_lib::isolation::policy::IsolationPolicy;
use waylode_lib::isolation::provider_sandbox::build_claude_sandbox_settings;
use waylode_lib::repo_records_store::{
    db_path, db_path_in, delete_restack, get_campaign, has_restack, import_legacy_campaigns,
    import_legacy_restacks, list_campaigns, list_restacks, open_db, put_campaign, put_restack,
    rebind_campaigns_prefixes, resolve_repo_id_for_read, resolve_repo_id_for_write,
    validate_sqlite_store, ReadRepoIdentity, REPO_RECORDS_DB_FILE, REPO_RECORDS_DB_SHM_FILE,
    REPO_RECORDS_DB_WAL_FILE, REPO_RECORDS_SCHEMA_VERSION,
};
use waylode_lib::workspace_pack::{pack_workspace, unpack_workspace, PackOptions, UnpackOptions};

fn init_git_repo(root: &Path) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    let git_dir = root.join(".git");
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    git_dir
}

fn legacy_repo_key(common_git_dir: &Path) -> String {
    let canon = common_git_dir.canonicalize().unwrap();
    let mut hasher = Sha256::new();
    hasher.update(canon.as_os_str().as_encoded_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sample_supervisor(repo: &Path, id: &str) -> CampaignDagSupervisor {
    let mut node = CampaignNode::new("node-1", "task-1", Vec::new(), "claude", NodeRole::Author);
    node.worktree_path = Some(
        repo.join(".worktrees/node-1")
            .to_string_lossy()
            .into_owned(),
    );
    CampaignDagSupervisor::new(CampaignDag {
        id: id.to_string(),
        title: "Portable Campaign".to_string(),
        repo_path: repo.to_string_lossy().into_owned(),
        base_oid: "a".repeat(40),
        max_concurrency: 2,
        nodes: vec![node],
        created_at_ms: 100,
        updated_at_ms: 200,
    })
    .expect("valid sample supervisor")
}

#[test]
fn moving_repo_on_disk_preserves_campaigns_and_restacks_via_portable_repo_id() {
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let _env = common::env::bind_env(&serial)
        .remove(waylode_lib::path_layout::WAYLODE_HOME_ENV)
        .set(waylode_lib::path_layout::WAYLODE_STATE_DIR_ENV, &state);

    let old_repo = tmp.path().join("old-repo");
    let old_git = init_git_repo(&old_repo);
    let old_repo_canon = old_repo.canonicalize().unwrap();
    common::trust_repo(&old_repo_canon);

    // Save a real CampaignDagSupervisor via campaigns::dag::save_supervisor.
    let sup = sample_supervisor(&old_repo_canon, "camp-move-1");
    let saved_path = save_supervisor(&sup).expect("save_supervisor");
    assert_eq!(saved_path, db_path().unwrap());

    // Also store a restack record under the same portable_repo_id.
    let repo_id = resolve_repo_id_for_write(&old_git).unwrap();
    let conn = open_db(&saved_path).unwrap();
    put_restack(
        &conn,
        &repo_id,
        "1700000000000-1",
        r#"{"record":{"id":"1700000000000-1","created_at_ms":1700000000000}}"#,
        1700000000000,
    )
    .unwrap();
    drop(conn);

    // Move the repository on disk without touching <state_dir>.
    let new_repo = tmp.path().join("nested").join("moved-repo");
    fs::create_dir_all(new_repo.parent().unwrap()).unwrap();
    fs::rename(&old_repo, &new_repo).unwrap();
    let new_repo_canon = new_repo.canonicalize().unwrap();
    let new_git = new_repo_canon.join(".git");
    common::trust_repo(&new_repo_canon);

    // Lookup immediately finds both campaign and restack rows under the same portable_repo_id.
    let ReadRepoIdentity::Portable(found_id) = resolve_repo_id_for_read(&new_git) else {
        panic!("expected portable repo ID after move");
    };
    assert_eq!(found_id, repo_id);

    let loaded = load_supervisor(new_repo_canon.to_str().unwrap(), "camp-move-1")
        .expect("load_supervisor after move")
        .expect("campaign must be found after move");
    assert_eq!(loaded.dag.id, "camp-move-1");

    let conn = open_db(&saved_path).unwrap();
    assert_eq!(list_campaigns(&conn, &found_id).unwrap().len(), 1);
    assert_eq!(list_restacks(&conn, &found_id).unwrap().len(), 1);
    drop(conn);

    // Transactional rebind updates repo_path and in-repo worktree_path.
    let updated = rebind_campaigns_prefixes(&saved_path, &old_repo_canon, &new_repo_canon).unwrap();
    assert_eq!(updated, 1);

    let reloaded = load_supervisor(new_repo_canon.to_str().unwrap(), "camp-move-1")
        .expect("load_supervisor after rebind")
        .expect("campaign must be found after rebind");
    assert_eq!(reloaded.dag.repo_path, new_repo_canon.to_string_lossy());
    assert_eq!(
        reloaded.dag.nodes[0].worktree_path.as_deref(),
        Some(new_repo_canon.join(".worktrees/node-1").to_str().unwrap())
    );
}

#[test]
fn legacy_json_dirs_import_idempotently_without_deleting_originals() {
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let _env = common::env::bind_env(&serial)
        .remove(waylode_lib::path_layout::WAYLODE_HOME_ENV)
        .set(waylode_lib::path_layout::WAYLODE_STATE_DIR_ENV, &state);

    let repo = tmp.path().join("legacy-repo");
    let common_git = init_git_repo(&repo);
    let key = legacy_repo_key(&common_git);

    let legacy_camp_dir = state.join("campaigns").join(&key);
    let legacy_restack_dir = state.join("restacks").join(&key);
    fs::create_dir_all(&legacy_camp_dir).unwrap();
    fs::create_dir_all(&legacy_restack_dir).unwrap();

    let camp_file = legacy_camp_dir.join("camp-legacy.json");
    let restack_file = legacy_restack_dir.join("1000-1.json");
    fs::write(
        &camp_file,
        serde_json::to_string_pretty(&sample_supervisor(&repo, "camp-legacy")).unwrap(),
    )
    .unwrap();
    fs::write(
        &restack_file,
        r#"{"record":{"id":"1000-1","created_at_ms":1000}}"#,
    )
    .unwrap();

    let repo_id = resolve_repo_id_for_write(&common_git).unwrap();
    let db = db_path().unwrap();
    let mut conn = open_db(&db).unwrap();

    let camp_out = import_legacy_campaigns(&mut conn, &repo_id, &common_git).unwrap();
    assert_eq!(camp_out.imported, 1);
    assert!(camp_out.errors.is_empty());
    assert!(
        camp_file.is_file(),
        "original legacy campaign file must remain"
    );

    let restack_out = import_legacy_restacks(&mut conn, &repo_id, &common_git).unwrap();
    assert_eq!(restack_out.imported, 1);
    assert!(restack_out.errors.is_empty());
    assert!(
        restack_file.is_file(),
        "original legacy restack file must remain"
    );

    // Second import is idempotent and does not re-insert deleted rows.
    delete_restack(&conn, &repo_id, "1000-1").unwrap();
    let second = import_legacy_restacks(&mut conn, &repo_id, &common_git).unwrap();
    assert_eq!(second.imported, 0);
    assert!(!has_restack(&conn, &repo_id, "1000-1").unwrap());
}

#[test]
fn pack_and_unpack_roundtrip_with_repo_records_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let profile_a = tmp.path().join("profile-a");
    let profile_b = tmp.path().join("profile-b");
    fs::create_dir_all(&profile_a).unwrap();
    fs::create_dir_all(&profile_b).unwrap();
    let git_a = init_git_repo(&repo_a);
    let _git_b = init_git_repo(&repo_b);
    let repo_a_canon = repo_a.canonicalize().unwrap();
    let repo_b_canon = repo_b.canonicalize().unwrap();

    let repo_id = resolve_repo_id_for_write(&git_a).unwrap();
    let db_a = db_path_in(&profile_a);
    let conn_a = open_db(&db_a).unwrap();
    let camp_payload = serde_json::json!({
        "dag": {
            "id": "camp-pack",
            "repo_path": repo_a_canon.to_string_lossy(),
            "nodes": [
                {
                    "id": "n1",
                    "worktree_path": repo_a_canon.join("lanes/n1").to_string_lossy()
                }
            ]
        }
    })
    .to_string();
    put_campaign(&conn_a, &repo_id, "camp-pack", &camp_payload, 5).unwrap();
    put_restack(
        &conn_a,
        &repo_id,
        "2000-1",
        r#"{"record":{"id":"2000-1","created_at_ms":2000}}"#,
        2000,
    )
    .unwrap();
    drop(conn_a);

    let archive_path = tmp.path().join("records.waylode-pack");
    let pack_report = pack_workspace(&PackOptions {
        repo_path: repo_a_canon,
        profile_dir: profile_a,
        out_path: archive_path.clone(),
        include_refs: false,
    })
    .unwrap();
    assert!(
        pack_report
            .entries
            .iter()
            .any(|e| e == REPO_RECORDS_DB_FILE),
        "expected {REPO_RECORDS_DB_FILE} in pack entries: {:?}",
        pack_report.entries
    );

    // Refuse to overwrite an existing repo-records.v1.sqlite without `--force`.
    let existing_profile = tmp.path().join("existing-profile");
    fs::create_dir_all(&existing_profile).unwrap();
    let _ = open_db(&db_path_in(&existing_profile)).unwrap();
    let err = unpack_workspace(&UnpackOptions {
        archive_path: archive_path.clone(),
        dest_repo_path: repo_b_canon.clone(),
        profile_dir: existing_profile,
        force: false,
    })
    .unwrap_err();
    assert!(err.contains(REPO_RECORDS_DB_FILE), "{err}");

    let unpack_report = unpack_workspace(&UnpackOptions {
        archive_path,
        dest_repo_path: repo_b_canon.clone(),
        profile_dir: profile_b.clone(),
        force: false,
    })
    .unwrap();
    assert_eq!(unpack_report.rebound_campaign_rows, 1);

    let db_b = db_path_in(&profile_b);
    let conn_b = open_db(&db_b).unwrap();
    let raw = get_campaign(&conn_b, &repo_id, "camp-pack")
        .unwrap()
        .expect("rebound campaign must be present");
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed["dag"]["repo_path"].as_str().unwrap(),
        repo_b_canon.to_string_lossy()
    );
    assert_eq!(
        parsed["dag"]["nodes"][0]["worktree_path"].as_str().unwrap(),
        repo_b_canon.join("lanes/n1").to_string_lossy()
    );
    assert!(has_restack(&conn_b, &repo_id, "2000-1").unwrap());
}

#[test]
fn validate_sqlite_store_rejects_unsupported_schema_version() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join(REPO_RECORDS_DB_FILE);
    let conn = open_db(&db).unwrap();
    conn.pragma_update(None, "user_version", REPO_RECORDS_SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);

    let err = validate_sqlite_store(&db).unwrap_err();
    assert!(
        err.contains("unsupported repo-records.v1.sqlite schema version"),
        "{err}"
    );
}

#[test]
fn contained_agent_sandbox_denies_write_to_repo_records_sqlite_and_sidecars() {
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let _env = common::env::bind_env(&serial)
        .remove(waylode_lib::path_layout::WAYLODE_HOME_ENV)
        .set(waylode_lib::path_layout::WAYLODE_STATE_DIR_ENV, &state);

    let repo = tmp.path().join("repo");
    let git_dir = init_git_repo(&repo);
    let policy = IsolationPolicy::default();
    let settings =
        build_claude_sandbox_settings(&repo, Some(&git_dir), &policy, Some(tmp.path())).unwrap();
    let deny_write = settings["sandbox"]["filesystem"]["denyWrite"]
        .as_array()
        .expect("sandbox.filesystem.denyWrite must be an array");
    let entries: Vec<&str> = deny_write.iter().filter_map(|v| v.as_str()).collect();

    for file in [
        REPO_RECORDS_DB_FILE,
        REPO_RECORDS_DB_WAL_FILE,
        REPO_RECORDS_DB_SHM_FILE,
    ] {
        let expected = state.join(file).to_string_lossy().into_owned();
        assert!(
            entries.iter().any(|p| *p == expected),
            "expected {expected} in denyWrite: {entries:?}"
        );
    }
}
