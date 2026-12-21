// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for offline workspace archive export, import, and rebind.

mod common;

use devmap_extract::paths::stack_lease_path;
use devmap_query::stacked::{FileRecord, StackLease, StackedStore, STACK_FORMAT_VERSION};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use waylode_lib::repository_trust::TrustScope;
use waylode_lib::workspace::migrate::{
    export_workspace, import_workspace, rebind_workspace, verify_persisted_trust_at, ExportOptions,
    ImportOptions, RebindOptions,
};

fn create_minimal_git_repo(dir: &Path) {
    fs::create_dir_all(dir.join(".git/objects")).unwrap();
    fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(dir.join(".git"), fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let out = h.finalize();
    let mut hex = String::with_capacity(64);
    for b in out {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn fnv1a64_hex(path: &Path) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn dir_identity_json(path: &Path) -> serde_json::Value {
    let canon = path.canonicalize().unwrap();
    let meta = fs::metadata(&canon).unwrap();
    let created_ns = meta
        .created()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        serde_json::json!({
            "path": canon,
            "created_ns": created_ns,
            "device": meta.dev(),
            "inode": meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        serde_json::json!({
            "path": canon,
            "created_ns": created_ns,
            "file_identity": [0u64, [0u8; 16]],
        })
    }
}

fn seed_trust_records(config_dir: &Path, repo_root: &Path, trusted_folder: Option<&Path>) {
    let trust_root = config_dir.join("repository-trust-v1");
    fs::create_dir_all(&trust_root).unwrap();
    let canon_repo = repo_root.canonicalize().unwrap();
    let canon_git = canon_repo.join(".git").canonicalize().unwrap();

    let grant = serde_json::json!({
        "version": 2,
        "repository": dir_identity_json(&canon_git),
        "approved": dir_identity_json(&canon_repo),
        "granted_by": "desktop",
        "granted_at": 1700000000u64
    });
    let repo_file = trust_root.join(format!("{}.repository.json", fnv1a64_hex(&canon_git)));
    fs::write(&repo_file, serde_json::to_vec(&grant).unwrap()).unwrap();

    if let Some(folder) = trusted_folder {
        let canon_folder = folder.canonicalize().unwrap();
        let folder_rec = serde_json::json!({
            "kind": "trusted_folder",
            "schema": 1,
            "folder": dir_identity_json(&canon_folder),
            "granted_by": "desktop",
            "granted_at": 1700000000u64
        });
        let folder_file = trust_root.join(format!("{}.trusted-folder", fnv1a64_hex(&canon_folder)));
        fs::write(&folder_file, serde_json::to_vec(&folder_rec).unwrap()).unwrap();
    }
}

fn seed_workbench_db(config_dir: &Path, repo_root: &Path) {
    let db_path = config_dir.join("workbench.sqlite");
    let store = dc_store::Store::open(&db_path).unwrap();
    let canon_git = repo_root.canonicalize().unwrap().join(".git");
    let identity_key = format!("local:{}", canon_git.display());
    let put_repo = serde_json::json!({
        "id": "repo-1",
        "request_id": "req-repo-1",
        "expected_revision": 0,
        "name": "demo",
        "identity_key": identity_key,
    });
    store
        .workbench_request("repositories.put", &put_repo.to_string())
        .unwrap();
}

fn seed_ledger_db(repo_root: &Path) -> (String, String) {
    let canon_repo = repo_root.canonicalize().unwrap();
    let lane_path = canon_repo.join(".gitpulse/worktrees/lane-1");
    let db_path = canon_repo.join(".devcouncil/ledger.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        r#"
        PRAGMA user_version = 2;
        CREATE TABLE events (
            id INTEGER PRIMARY KEY,
            ulid TEXT NOT NULL UNIQUE,
            ts_utc TEXT NOT NULL,
            schema_version INTEGER NOT NULL DEFAULT 1,
            repo_path TEXT NOT NULL,
            worktree_path TEXT,
            actor_kind TEXT NOT NULL,
            actor_id TEXT,
            session_id TEXT,
            task_id TEXT,
            action TEXT NOT NULL,
            object TEXT,
            argv_json TEXT,
            outcome TEXT NOT NULL,
            verdict_json TEXT,
            before_ref TEXT,
            after_ref TEXT,
            duration_ms INTEGER,
            detail_json TEXT,
            occurred_at TEXT,
            reflog_ordinal INTEGER
        );
        CREATE TABLE pulse_snapshots (
            id INTEGER PRIMARY KEY,
            day TEXT NOT NULL,
            repo_path TEXT NOT NULL,
            total_commits INTEGER NOT NULL,
            total_loc INTEGER NOT NULL,
            bus_factor INTEGER NOT NULL,
            coverage_pct REAL,
            snapshot_json TEXT NOT NULL,
            UNIQUE(day, repo_path)
        );
        CREATE TABLE transcript_cursors (
            worktree_key TEXT NOT NULL,
            file_key TEXT NOT NULL,
            byte_offset INTEGER NOT NULL,
            fingerprint TEXT,
            PRIMARY KEY (worktree_key, file_key)
        );
        CREATE TABLE reflog_watermarks (
            worktree_key TEXT NOT NULL,
            ref_name TEXT NOT NULL,
            last_entry_unix INTEGER,
            last_entry_oid TEXT,
            last_entry_msg_hash TEXT,
            last_entry_ordinal INTEGER,
            updated_at TEXT,
            PRIMARY KEY (worktree_key, ref_name)
        );
        CREATE TABLE catch_up_state (
            worktree_key TEXT PRIMARY KEY,
            completed_at TEXT,
            truncated INTEGER
        );
        CREATE TABLE transcript_baselines (
            worktree_key TEXT PRIMARY KEY,
            since_utc TEXT NOT NULL
        );
        "#,
    )
    .unwrap();

    let repo_str = canon_repo.to_string_lossy().into_owned();
    let lane_str = lane_path.to_string_lossy().into_owned();
    let repo_key = fnv1a64_hex(&canon_repo);
    let lane_key = fnv1a64_hex(&lane_path);

    conn.execute(
        "INSERT INTO events (ulid, ts_utc, schema_version, repo_path, worktree_path, actor_kind, action, outcome)
         VALUES ('01TEST00000000000000000001', '2026-12-01T00:00:00Z', 1, ?1, ?2, 'agent', 'git.commit', 'ok')",
        rusqlite::params![repo_str, lane_str],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO pulse_snapshots (day, repo_path, total_commits, total_loc, bus_factor, coverage_pct, snapshot_json)
         VALUES ('2026-12-01', ?1, 10, 500, 2, 85.0, '{}')",
        rusqlite::params![repo_str],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transcript_cursors (worktree_key, file_key, byte_offset, fingerprint)
         VALUES (?1, 'file-a', 4096, 'fp1'), (?2, 'file-b', 8192, 'fp2')",
        rusqlite::params![repo_key, lane_key],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO reflog_watermarks (worktree_key, ref_name, last_entry_unix, last_entry_oid)
         VALUES (?1, 'HEAD', 1700000000, 'deadbeef')",
        rusqlite::params![repo_key],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO catch_up_state (worktree_key, completed_at, truncated)
         VALUES (?1, '2026-12-01T00:00:00Z', 0)",
        rusqlite::params![lane_key],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transcript_baselines (worktree_key, since_utc)
         VALUES (?1, '2026-12-01T00:00:00Z')",
        rusqlite::params![repo_key],
    )
    .unwrap();

    (repo_str, lane_str)
}

fn seed_terminal_sessions(config_dir: &Path, repo_root: &Path) {
    let canon = repo_root.canonicalize().unwrap();
    let subdir = canon.join("packages/app");
    let row = serde_json::json!({
        "v": 1,
        "row_id": "row-001",
        "terminal_id": "term-1",
        "launcher": "claude",
        "native_id": "sess-abc",
        "repo_path": canon.to_string_lossy(),
        "start_dir": subdir.to_string_lossy(),
        "cwd": subdir.to_string_lossy(),
        "mode": null,
        "started_at": 1700000000000u64,
        "ended_at": 1700000005000u64,
        "end_state": "lost",
        "signal": null,
        "exit_code": null,
        "last_error": null
    });
    let file = config_dir.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE);
    fs::write(file, format!("{row}\n")).unwrap();
}

fn seed_devmap_store(db_path: &Path, repo_root: &Path) {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let canon = repo_root.canonicalize().unwrap();
    let root_str = canon.to_string_lossy().into_owned();
    let head_sha = "1111111111111111111111111111111111111111";
    let store = devmap_store::Store::open(db_path).unwrap();
    drop(store);

    let conn = Connection::open(db_path).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 1700000000.0, ?2, '{}', ?1)",
        rusqlite::params![root_str, head_sha],
    )
    .unwrap();
    conn.execute(
        "UPDATE pending_state SET repo_root = ?1 WHERE singleton = 1",
        rusqlite::params![root_str],
    )
    .unwrap();
    let _: String = conn
        .query_row("PRAGMA journal_mode = DELETE;", [], |r| r.get(0))
        .unwrap();
    drop(conn);
}

fn seed_stack_lease(repo_root: &Path) {
    let canon = repo_root.canonicalize().unwrap();
    let lease_path = stack_lease_path(&canon);
    let stack_dir = lease_path.parent().unwrap().join("stack");
    fs::create_dir_all(&stack_dir).unwrap();
    let base_path = stack_dir.join("base.sqlite");
    seed_devmap_store(&base_path, &canon);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&base_path, fs::Permissions::from_mode(0o444)).unwrap();
    }

    let base_bytes = fs::read(&base_path).unwrap();
    let sha = sha256_hex(&base_bytes);
    let file = fs::File::open(&base_path).unwrap();
    let meta = file.metadata().unwrap();

    #[cfg(unix)]
    let base_rec = {
        use std::os::unix::fs::MetadataExt;
        let nanos = |secs: i64, nsec: i64| {
            u64::try_from(secs)
                .unwrap_or(0)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::try_from(nsec).unwrap_or(0))
        };
        FileRecord {
            sha256: sha,
            len: meta.len(),
            mtime_ns: nanos(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: nanos(meta.ctime(), meta.ctime_nsec()),
            ino: meta.ino(),
            dev: meta.dev(),
            ino_hi: 0,
        }
    };
    #[cfg(not(unix))]
    let base_rec = FileRecord {
        sha256: sha,
        len: meta.len(),
        mtime_ns: 0,
        ctime_ns: 0,
        ino: 0,
        dev: 0,
        ino_hi: 0,
    };

    let lease = StackLease {
        format_version: STACK_FORMAT_VERSION,
        generation_id: 1,
        head_sha: "1111111111111111111111111111111111111111".to_string(),
        source_repo_root: canon.to_string_lossy().into_owned(),
        source_repo_id: None,
        base_blob_sha256: None,
        common_git_dir: None,
        base: base_rec,
        csr: None,
        worktree_root: canon.to_string_lossy().into_owned(),
        worktree_rel_path: None,
        leased_at_unix_ms: 1700000000000,
        rebases_after_dirty_files: 250,
        rebases_after_delta_bytes: 16 * 1024 * 1024,
    };
    fs::write(&lease_path, serde_json::to_vec_pretty(&lease).unwrap()).unwrap();
}

#[test]
fn export_import_rebind_end_to_end_across_vm_roots() {
    let tmp = tempfile::tempdir().unwrap();

    // VM A setup
    let vm_a_root = tmp.path().join("vm-a/repo");
    let vm_a_cfg = tmp.path().join("vm-a/config");
    fs::create_dir_all(vm_a_root.join("packages/app")).unwrap();
    fs::create_dir_all(&vm_a_cfg).unwrap();
    create_minimal_git_repo(&vm_a_root);

    seed_workbench_db(&vm_a_cfg, &vm_a_root);
    seed_ledger_db(&vm_a_root);
    seed_terminal_sessions(&vm_a_cfg, &vm_a_root);
    seed_devmap_store(&vm_a_root.join(".devmap/devmap.sqlite"), &vm_a_root);
    seed_stack_lease(&vm_a_root);
    seed_trust_records(&vm_a_cfg, &vm_a_root, Some(&vm_a_root));

    let canon_a = vm_a_root.canonicalize().unwrap();
    assert_eq!(
        verify_persisted_trust_at(&vm_a_cfg.join("repository-trust-v1"), &canon_a).unwrap(),
        TrustScope::Repository
    );

    // Export offline archive on VM A
    let archive_path = tmp.path().join("transfer/workspace.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_a.clone(),
        config_dir: vm_a_cfg.clone(),
        output_archive: archive_path.clone(),
    })
    .expect("export should succeed offline");
    assert!(export_rep.ok);
    assert!(export_rep.entries_exported >= 6);

    // VM B setup (different root, brand-new directory inodes & birth times)
    let vm_b_root = tmp.path().join("vm-b/moved-repo");
    let vm_b_cfg = tmp.path().join("vm-b/config");
    fs::create_dir_all(vm_b_root.join("packages/app")).unwrap();
    fs::create_dir_all(&vm_b_cfg).unwrap();
    create_minimal_git_repo(&vm_b_root);
    let canon_b = vm_b_root.canonicalize().unwrap();

    // Import offline archive on VM B
    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive_path.clone(),
        repo_root: canon_b.clone(),
        config_dir: vm_b_cfg.clone(),
    })
    .expect("import should verify checksums and SQLite integrity");
    assert!(import_rep.ok);
    assert_eq!(import_rep.entries_imported, export_rep.entries_exported);

    // Before rebind, VM B's trust must NOT admit the moved repo
    assert_eq!(
        verify_persisted_trust_at(&vm_b_cfg.join("repository-trust-v1"), &canon_b).unwrap(),
        TrustScope::None
    );

    // Rebind VM B from VM A's root to VM B's root
    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_a.clone(),
        new_root: canon_b.clone(),
        config_dir: vm_b_cfg.clone(),
    })
    .expect("rebind should succeed");
    assert!(rebind_rep.ok);
    assert_eq!(rebind_rep.workbench_rows_updated, 1);
    assert_eq!(rebind_rep.ledger_event_rows_updated, 1);
    assert_eq!(rebind_rep.ledger_snapshot_rows_updated, 1);
    assert!(rebind_rep.ledger_worktree_keys_updated >= 5);
    assert_eq!(rebind_rep.terminal_rows_updated, 1);
    assert!(rebind_rep.stack_lease_rebound);
    assert_eq!(rebind_rep.devmap_stores_rebound, 1);
    assert_eq!(rebind_rep.trust_repo_grants_restamped, 1);
    assert_eq!(rebind_rep.trust_folder_grants_restamped, 1);

    // 1. Verify repository_trust admits both repository grant and folder grant
    let trust_b = vm_b_cfg.join("repository-trust-v1");
    assert_eq!(
        verify_persisted_trust_at(&trust_b, &canon_b).unwrap(),
        TrustScope::Repository
    );
    // Remove repo grant to verify folder grant independently admits the repo
    let repo_grant_file = trust_b.join(format!(
        "{}.repository.json",
        fnv1a64_hex(&canon_b.join(".git"))
    ));
    fs::remove_file(&repo_grant_file).unwrap();
    assert_eq!(
        verify_persisted_trust_at(&trust_b, &canon_b).unwrap(),
        TrustScope::Folder
    );

    // 2. Verify workbench.sqlite work_repositories.identity_key
    let wb_store = dc_store::Store::open(vm_b_cfg.join("workbench.sqlite")).unwrap();
    let expected_ident = format!("local:{}", canon_b.join(".git").display());
    let raw = wb_store
        .workbench_request(
            "repositories.get",
            &serde_json::json!({ "identity_key": expected_ident }).to_string(),
        )
        .expect("rebound workbench identity_key must resolve");
    let got: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(got["item"]["id"], "repo-1");

    // 3. Verify ledger.sqlite events, pulse_snapshots, and fnv1a64 worktree_keys
    let ledger_conn = Connection::open(canon_b.join(".devcouncil/ledger.sqlite")).unwrap();
    let (ev_repo, ev_wt): (String, Option<String>) = ledger_conn
        .query_row(
            "SELECT repo_path, worktree_path FROM events LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(ev_repo, canon_b.to_string_lossy());
    assert_eq!(
        ev_wt.as_deref(),
        Some(
            canon_b
                .join(".gitpulse/worktrees/lane-1")
                .to_string_lossy()
                .as_ref()
        )
    );
    let snap_repo: String = ledger_conn
        .query_row("SELECT repo_path FROM pulse_snapshots LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(snap_repo, canon_b.to_string_lossy());

    let new_repo_key = fnv1a64_hex(&canon_b);
    let new_lane_key = fnv1a64_hex(&canon_b.join(".gitpulse/worktrees/lane-1"));
    let offset_a: i64 = ledger_conn
        .query_row(
            "SELECT byte_offset FROM transcript_cursors WHERE worktree_key = ?1 AND file_key = 'file-a'",
            [&new_repo_key],
            |r| r.get(0),
        )
        .unwrap();
    let offset_b: i64 = ledger_conn
        .query_row(
            "SELECT byte_offset FROM transcript_cursors WHERE worktree_key = ?1 AND file_key = 'file-b'",
            [&new_lane_key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(offset_a, 4096);
    assert_eq!(offset_b, 8192);

    // 4. Verify terminal-sessions.v1.jsonl check_reopen finds migrated directory
    let term_ledger = waylode_lib::terminal::session_ledger::SessionLedger::open(
        vm_b_cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE),
    );
    let check = term_ledger
        .check_reopen("row-001")
        .expect("rebound terminal session row should exist");
    assert_eq!(check.offer.repo_path, canon_b.to_string_lossy());
    assert_eq!(
        check.offer.start_dir.as_deref(),
        Some(canon_b.join("packages/app").to_string_lossy().as_ref())
    );
    assert_eq!(
        check.offer.cwd,
        canon_b.join("packages/app").to_string_lossy()
    );
    // `cwd` exists on disk, so any non-resumable reason (if no mock Claude transcript
    // is present on disk) must NOT be a missing working directory.
    assert!(
        !check
            .offer
            .last_error
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains("directory"),
        "unexpected directory error after rebind: {:?}",
        check.offer.last_error
    );

    // 5. Verify devmap.sqlite was rebound via seed::rebind_staged
    let dm_conn = Connection::open(canon_b.join(".devmap/devmap.sqlite")).unwrap();
    let seeded_root: String = dm_conn
        .query_row(
            "SELECT seeded_repo_root FROM seed_rebind WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seeded_root, canon_b.to_string_lossy());

    // 6. Verify stack_lease.json opens via devmap_query::stacked::StackedStore::open without error
    let stacked = StackedStore::open(&canon_b)
        .expect("StackedStore::open must admit rebound stack_lease.json and base.sqlite");
    assert_eq!(stacked.lease().source_repo_root, canon_b.to_string_lossy());
    assert_eq!(stacked.lease().worktree_root, canon_b.to_string_lossy());
}

#[test]
fn same_path_vm_rebuild_refreshes_trust_and_stack_lease_stamps() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config");
    let repo = tmp.path().join("same-mount/repo");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(&repo).unwrap();
    create_minimal_git_repo(&repo);
    seed_trust_records(&cfg, &repo, Some(&repo));
    seed_stack_lease(&repo);

    let canon = repo.canonicalize().unwrap();
    let archive = tmp.path().join("backup.tar");
    export_workspace(&ExportOptions {
        repo_root: canon.clone(),
        config_dir: cfg.clone(),
        output_archive: archive.clone(),
    })
    .unwrap();

    // Simulate VM disk rebuild at the exact same mount path (new inode & birth time).
    fs::remove_dir_all(&repo).unwrap();
    fs::create_dir_all(&repo).unwrap();
    create_minimal_git_repo(&repo);
    import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon.clone(),
        config_dir: cfg.clone(),
    })
    .unwrap();

    // Trust must fail before rebind because inode/birth time changed.
    assert_eq!(
        verify_persisted_trust_at(&cfg.join("repository-trust-v1"), &canon).unwrap(),
        TrustScope::None
    );

    let rep = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon.clone(),
        config_dir: cfg.clone(),
    })
    .expect("same-path rebind must succeed");
    assert!(rep.ok);
    assert_eq!(rep.trust_repo_grants_restamped, 1);
    assert_eq!(rep.trust_folder_grants_restamped, 1);
    assert!(rep.stack_lease_rebound);

    assert_eq!(
        verify_persisted_trust_at(&cfg.join("repository-trust-v1"), &canon).unwrap(),
        TrustScope::Repository
    );
    let _ =
        StackedStore::open(&canon).expect("StackedStore::open must succeed after same-path rebind");
}

#[test]
fn truncated_or_corrupt_archive_aborts_without_modifying_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("a/repo");
    let cfg_a = tmp.path().join("a/cfg");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    create_minimal_git_repo(&repo_a);
    seed_workbench_db(&cfg_a, &repo_a);

    let archive = tmp.path().join("ws.tar");
    export_workspace(&ExportOptions {
        repo_root: repo_a.clone(),
        config_dir: cfg_a.clone(),
        output_archive: archive.clone(),
    })
    .unwrap();

    // Truncate archive mid-stream
    let raw = fs::read(&archive).unwrap();
    let truncated = tmp.path().join("ws-trunc.tar");
    fs::write(&truncated, &raw[..raw.len() / 2]).unwrap();

    let repo_b = tmp.path().join("b/repo");
    let cfg_b = tmp.path().join("b/cfg");
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let sentinel = cfg_b.join("workbench.sqlite");
    fs::write(&sentinel, b"original-sentinel-bytes").unwrap();

    let err = import_workspace(&ImportOptions {
        archive_path: truncated,
        repo_root: repo_b,
        config_dir: cfg_b,
    })
    .expect_err("truncated archive must be rejected");
    assert!(err.contains("truncated") || err.contains("EOF"), "{err}");
    assert_eq!(fs::read(&sentinel).unwrap(), b"original-sentinel-bytes");
}

#[test]
fn corrupt_sqlite_and_unknown_schema_leave_live_files_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);

    seed_workbench_db(&cfg, &repo);
    seed_terminal_sessions(&cfg, &repo);
    let wb_before = fs::read(cfg.join("workbench.sqlite")).unwrap();
    let term_before =
        fs::read(cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE)).unwrap();

    // Corrupt ledger.sqlite
    let ledger_path = repo.join(".devcouncil/ledger.sqlite");
    fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    fs::write(&ledger_path, b"not-a-valid-sqlite-file").unwrap();

    let err = rebind_workspace(&RebindOptions {
        old_root: PathBuf::from("/old/repo"),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
    })
    .expect_err("corrupt ledger.sqlite must abort rebind");
    assert!(
        err.contains("SQLite") || err.contains("not a database") || err.contains("integrity"),
        "{err}"
    );
    assert_eq!(fs::read(cfg.join("workbench.sqlite")).unwrap(), wb_before);
    assert_eq!(
        fs::read(cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE)).unwrap(),
        term_before
    );

    // Replace ledger with future writer version (99) -> must fail closed
    fs::remove_file(&ledger_path).unwrap();
    seed_ledger_db(&repo);
    {
        let conn = Connection::open(&ledger_path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let err = rebind_workspace(&RebindOptions {
        old_root: PathBuf::from("/old/repo"),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
    })
    .expect_err("future ledger writer version must fail closed");
    assert!(
        err.contains("unsupported ledger.sqlite writer version 99"),
        "{err}"
    );
    assert_eq!(fs::read(cfg.join("workbench.sqlite")).unwrap(), wb_before);

    // Replace ledger back to valid and bump workbench.sqlite work_meta.version to 99 -> must fail closed
    fs::remove_file(&ledger_path).unwrap();
    seed_ledger_db(&repo);
    {
        let conn = Connection::open(cfg.join("workbench.sqlite")).unwrap();
        conn.execute("UPDATE work_meta SET version = 99", [])
            .unwrap();
    }
    let wb_future = fs::read(cfg.join("workbench.sqlite")).unwrap();
    let err = rebind_workspace(&RebindOptions {
        old_root: PathBuf::from("/old/repo"),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
    })
    .expect_err("future workbench.sqlite schema version must fail closed");
    assert!(
        err.contains("unsupported workbench.sqlite schema version 99"),
        "{err}"
    );
    assert_eq!(fs::read(cfg.join("workbench.sqlite")).unwrap(), wb_future);
    assert_eq!(
        fs::read(cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE)).unwrap(),
        term_before
    );
}

#[cfg(unix)]
#[test]
fn refuses_trust_restamp_when_destination_directory_is_world_writable() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("a/repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo_a);
    seed_trust_records(&cfg, &repo_a, None);

    let repo_b = tmp.path().join("b/repo");
    fs::create_dir_all(&repo_b).unwrap();
    create_minimal_git_repo(&repo_b);
    // Make destination directory world-writable (shared with other local principals)
    fs::set_permissions(&repo_b, fs::Permissions::from_mode(0o777)).unwrap();

    let trust_dir = cfg.join("repository-trust-v1");
    let before_entries: Vec<_> = fs::read_dir(&trust_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    let err = rebind_workspace(&RebindOptions {
        old_root: repo_a.canonicalize().unwrap(),
        new_root: repo_b.canonicalize().unwrap(),
        config_dir: cfg.clone(),
    })
    .expect_err("world-writable destination must refuse trust re-stamping");
    assert!(err.contains("REPOSITORY_DIRECTORY_IS_SHARED"), "{err}");

    let after_entries: Vec<_> = fs::read_dir(&trust_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before_entries, after_entries);
}

#[test]
fn refuses_stack_lease_rebind_on_base_sha256_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);
    seed_stack_lease(&repo);

    // Tamper with base.sqlite after lease was recorded
    let canon = repo.canonicalize().unwrap();
    let base_path = stack_lease_path(&canon)
        .parent()
        .unwrap()
        .join("stack/base.sqlite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&base_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(&base_path, b"tampered-base-bytes").unwrap();

    let lease_before = fs::read(stack_lease_path(&canon)).unwrap();
    let err = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon.clone(),
        config_dir: cfg,
    })
    .expect_err("base.sqlite sha256 mismatch must abort rebind");
    assert!(err.contains("sha256 mismatch"), "{err}");
    assert_eq!(fs::read(stack_lease_path(&canon)).unwrap(), lease_before);
}
