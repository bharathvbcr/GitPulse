// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for offline workspace archive export, import, and rebind.

mod common;

use devmap_extract::paths::{registered_common_git_dir, stack_lease_path};
use devmap_query::stacked::{
    base_blob_dir, gc_unused_bases, lease_registry_path, open_lane_base_store, BaseLeaseRecord,
    BaseManifest, FileRecord, StackLease, StackedStore, STACK_FORMAT_VERSION,
    STACK_FORMAT_VERSION_V2,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use waylode_lib::repository_trust::TrustScope;
use waylode_lib::workspace::migrate::{
    export_workspace, import_workspace, rebind_workspace, verify_persisted_trust_at,
    ArchiveManifest, ExportOptions, ImportOptions, ManifestEntry, RebindOptions, StoreKind,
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

/// The key the ledger keeps a worktree's rows under: the digest of its plain spelling,
/// where `canonicalize` puts `\\?\` in front of it on Windows.
fn worktree_key_hex(path: &Path) -> String {
    let text = path.to_str().unwrap();
    fnv1a64_hex(Path::new(text.strip_prefix(r"\\?\").unwrap_or(text)))
}

/// The approval of `repo_root`, and of the folder it is, in `config_dir`'s trust store.
/// The directories are named as the product itself identifies them, which on Windows
/// takes the volume serial and file id.
fn seed_trust_records(config_dir: &Path, repo_root: &Path) {
    let trust_root = config_dir.join("repository-trust-v1");
    fs::create_dir_all(&trust_root).unwrap();
    let canon_repo = repo_root.canonicalize().unwrap();
    let canon_git = canon_repo.join(".git").canonicalize().unwrap();
    let preview = waylode_lib::repository_trust::inspect(repo_root.to_str().unwrap()).unwrap();
    let identity: serde_json::Value = serde_json::from_str(&preview.identity).unwrap();

    let grant = serde_json::json!({
        "version": 2,
        "repository": identity["common_dir"],
        "approved": identity["checkout"],
        "granted_by": "desktop",
        "granted_at": 1700000000u64
    });
    let repo_file = trust_root.join(format!("{}.repository.json", fnv1a64_hex(&canon_git)));
    fs::write(&repo_file, serde_json::to_vec(&grant).unwrap()).unwrap();

    let folder_rec = serde_json::json!({
        "kind": "trusted_folder",
        "schema": 1,
        "folder": identity["checkout"],
        "granted_by": "desktop",
        "granted_at": 1700000000u64
    });
    let folder_file = trust_root.join(format!("{}.trusted-folder", fnv1a64_hex(&canon_repo)));
    fs::write(&folder_file, serde_json::to_vec(&folder_rec).unwrap()).unwrap();
}

/// Where this build keeps the board of a profile folder.
fn board_in(config_dir: &Path) -> PathBuf {
    let channel = config_dir.join(waylode_lib::path_layout::ACTIVE_CHANNEL);
    fs::create_dir_all(&channel).unwrap();
    channel.join("workbench.sqlite")
}

fn seed_workbench_db(config_dir: &Path, repo_root: &Path) {
    let db_path = board_in(config_dir);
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
    let repo_key = worktree_key_hex(&canon_repo);
    let lane_key = worktree_key_hex(&lane_path);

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

/// A base lease and the files that back it, as a seeded lane holds them.
struct SeededLane {
    /// The directory holding `base.sqlite`: the shared blob for Format 3, the
    /// lane's private `stack/` for Format 2.
    base_dir: PathBuf,
}

fn file_record_of(path: &Path, sha256: String) -> FileRecord {
    let meta = fs::metadata(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let nanos = |secs: i64, nsec: i64| {
            u64::try_from(secs)
                .unwrap_or(0)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::try_from(nsec).unwrap_or(0))
        };
        FileRecord {
            sha256,
            len: meta.len(),
            mtime_ns: nanos(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: nanos(meta.ctime(), meta.ctime_nsec()),
            ino: meta.ino(),
            dev: meta.dev(),
            ino_hi: 0,
        }
    }
    #[cfg(not(unix))]
    FileRecord {
        sha256,
        len: meta.len(),
        mtime_ns: 0,
        ctime_ns: 0,
        ino: 0,
        dev: 0,
        ino_hi: 0,
    }
}

/// `chmod`, or on Windows the one bit of it a file has there: the read-only attribute,
/// which is what seals a base. A directory's says nothing about writing into it.
fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    {
        let meta = fs::metadata(path).unwrap();
        if meta.is_file() {
            let mut permissions = meta.permissions();
            permissions.set_readonly(mode & 0o200 == 0);
            fs::set_permissions(path, permissions).unwrap();
        }
    }
}

/// Makes everything that keeps `root` from being deleted writable again, so a test can
/// delete a tree that holds a sealed base blob: the `0555` directory on Unix, the
/// read-only files on Windows.
fn make_tree_writable(root: &Path) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return;
    };
    if !meta.is_dir() {
        #[cfg(not(unix))]
        if meta.is_file() {
            set_mode(root, 0o600);
        }
        return;
    }
    set_mode(root, 0o700);
    for entry in fs::read_dir(root).unwrap() {
        make_tree_writable(&entry.unwrap().path());
    }
}

/// A temp dir whose drop first unseals any base blob inside it, so the
/// cleanup `TempDir` attempts can succeed.
struct TestDir(tempfile::TempDir);

impl TestDir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        make_tree_writable(self.0.path());
    }
}

fn base_lease(canon: &Path, format_version: u32, base: FileRecord) -> StackLease {
    StackLease {
        format_version,
        generation_id: 1,
        head_sha: "1111111111111111111111111111111111111111".to_string(),
        source_repo_root: canon.to_string_lossy().into_owned(),
        source_repo_id: None,
        base_blob_sha256: None,
        common_git_dir: None,
        base,
        csr: None,
        worktree_root: canon.to_string_lossy().into_owned(),
        worktree_rel_path: None,
        leased_at_unix_ms: 1700000000000,
        rebases_after_dirty_files: 250,
        rebases_after_delta_bytes: 16 * 1024 * 1024,
    }
}

/// Seeds a Format-3 stacked lane the way devmap provisions one: the base is a
/// sealed content-addressed blob under
/// `<common_git_dir>/devmap/bases/blobs/<sha256>/` (`base.sqlite` and
/// `manifest.json` at `0444`, the directory `0555`), registered for this
/// worktree under `bases/leases/`, and named by a lease that holds only its
/// address. Asserts devmap itself opens the result.
fn seed_stack_lease(repo_root: &Path) -> SeededLane {
    let canon = repo_root.canonicalize().unwrap();
    let common = registered_common_git_dir(&canon).expect("seeded repo must be a git checkout");

    // Build the base outside the blob, read its identity, then publish it.
    let scratch = common.join("seed-scratch");
    fs::create_dir_all(&scratch).unwrap();
    let built = scratch.join("base.sqlite");
    seed_devmap_store(&built, &canon);
    let epoch = devmap_store::Store::open_read_only(&built)
        .unwrap()
        .pending_watermark()
        .unwrap()
        .epoch()
        .to_string();
    let sha = sha256_hex(&fs::read(&built).unwrap());

    let blob = base_blob_dir(&common, &sha);
    fs::create_dir_all(&blob).unwrap();
    let base_path = blob.join("base.sqlite");
    fs::copy(&built, &base_path).unwrap();
    fs::remove_dir_all(&scratch).unwrap();
    set_mode(&base_path, 0o444);
    let manifest = BaseManifest {
        format_version: STACK_FORMAT_VERSION,
        generation_id: 1,
        schema_version: devmap_store::CURRENT_SCHEMA_VERSION,
        source_repo_root: canon.to_string_lossy().into_owned(),
        head_sha: "1111111111111111111111111111111111111111".to_string(),
        epoch,
        created_at_unix_ms: 1700000000000,
        base_sqlite_sha256: sha.clone(),
        csr_sha256: None,
    };
    let manifest_path = blob.join("manifest.json");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    set_mode(&manifest_path, 0o444);
    set_mode(&blob, 0o555);

    let mut lease = base_lease(
        &canon,
        STACK_FORMAT_VERSION,
        file_record_of(&base_path, sha.clone()),
    );
    lease.base_blob_sha256 = Some(sha.clone());
    lease.common_git_dir = Some(common.to_string_lossy().into_owned());

    let record = BaseLeaseRecord {
        format_version: STACK_FORMAT_VERSION,
        worktree_root: canon.to_string_lossy().into_owned(),
        blob_sha256: sha,
        generation_id: lease.generation_id,
        head_sha: lease.head_sha.clone(),
        source_repo_root: lease.source_repo_root.clone(),
        leased_at_unix_ms: lease.leased_at_unix_ms,
    };
    let registry = lease_registry_path(&common, &canon);
    fs::create_dir_all(registry.parent().unwrap()).unwrap();
    fs::write(&registry, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

    let lease_path = stack_lease_path(&canon);
    fs::create_dir_all(lease_path.parent().unwrap()).unwrap();
    fs::write(&lease_path, serde_json::to_vec_pretty(&lease).unwrap()).unwrap();

    StackedStore::open(&canon).expect("the seeded Format-3 lane must open in devmap");
    SeededLane { base_dir: blob }
}

/// Seeds a legacy Format-2 lane: a private sealed base in
/// `<state>/codeintel/stack/`, which devmap still reads.
fn seed_stack_lease_v2(repo_root: &Path) -> SeededLane {
    let canon = repo_root.canonicalize().unwrap();
    let lease_path = stack_lease_path(&canon);
    let stack_dir = lease_path.parent().unwrap().join("stack");
    fs::create_dir_all(&stack_dir).unwrap();
    let base_path = stack_dir.join("base.sqlite");
    seed_devmap_store(&base_path, &canon);
    set_mode(&base_path, 0o444);
    let sha = sha256_hex(&fs::read(&base_path).unwrap());
    let lease = base_lease(
        &canon,
        STACK_FORMAT_VERSION_V2,
        file_record_of(&base_path, sha),
    );
    fs::write(&lease_path, serde_json::to_vec_pretty(&lease).unwrap()).unwrap();
    StackedStore::open(&canon).expect("the seeded Format-2 lane must open in devmap");
    SeededLane {
        base_dir: stack_dir,
    }
}

/// Every file and directory under `roots`, by path: type, mode, length and
/// content hash. Two equal snapshots mean nothing under `roots` was created,
/// removed, rewritten or re-permissioned.
fn snapshot_tree(roots: &[&Path]) -> BTreeMap<PathBuf, String> {
    fn walk(path: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let meta = fs::symlink_metadata(path).unwrap();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o7777
        };
        #[cfg(not(unix))]
        let mode = u32::from(meta.permissions().readonly());
        if meta.is_dir() {
            out.insert(path.to_path_buf(), format!("dir {mode:o}"));
            for entry in fs::read_dir(path).unwrap() {
                walk(&entry.unwrap().path(), out);
            }
        } else if meta.is_file() {
            let bytes = fs::read(path).unwrap();
            out.insert(
                path.to_path_buf(),
                format!("file {mode:o} {} {}", bytes.len(), sha256_hex(&bytes)),
            );
        } else {
            out.insert(path.to_path_buf(), format!("other {mode:o}"));
        }
    }
    let mut out = BTreeMap::new();
    for root in roots {
        walk(root, &mut out);
    }
    out
}

#[test]
fn export_import_rebind_end_to_end_across_vm_roots() {
    common::unmetered_spawns();
    let tmp = TestDir::new();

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
    let lane_a = seed_stack_lease(&vm_a_root);
    seed_trust_records(&vm_a_cfg, &vm_a_root);

    let canon_a = vm_a_root.canonicalize().unwrap();
    let blob_a = lane_a.base_dir.file_name().unwrap().to_owned();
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
        include_index: true,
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
        no_replace: false,
    })
    .expect("import should verify checksums and SQLite integrity");
    assert!(import_rep.ok);
    assert_eq!(import_rep.entries_imported, export_rep.entries_exported);

    // The imported blob is registered to VM B's worktree, so devmap's GC keeps
    // it even though its donor (VM A's checkout) is no checkout of VM B's repo.
    let common_b = canon_b.join(".git");
    gc_unused_bases(&common_b).expect("devmap GC runs over the imported bases");
    assert!(
        base_blob_dir(&common_b, &blob_a.to_string_lossy())
            .join("base.sqlite")
            .is_file(),
        "devmap GC must not evict the blob the imported lease names"
    );

    // The archive brought no approval, and neither does the rebind below.
    assert_eq!(
        verify_persisted_trust_at(&vm_b_cfg.join("repository-trust-v1"), &canon_b).unwrap(),
        TrustScope::None
    );

    // Rebind VM B from VM A's root to VM B's root
    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_a.clone(),
        new_root: canon_b.clone(),
        config_dir: vm_b_cfg.clone(),
        old_common_git_dir: None,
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

    // 1. A person approves the moved repository again.
    assert_eq!(
        verify_persisted_trust_at(&vm_b_cfg.join("repository-trust-v1"), &canon_b).unwrap(),
        TrustScope::None
    );

    // 2. Verify workbench.sqlite work_repositories.identity_key
    let wb_store = dc_store::Store::open(board_in(&vm_b_cfg)).unwrap();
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

    let new_repo_key = worktree_key_hex(&canon_b);
    let new_lane_key = worktree_key_hex(&canon_b.join(".gitpulse/worktrees/lane-1"));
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

    // 7. The rebound base is a new Format-3 blob in VM B's repository; the
    //    imported blob it was rebound from is left as it was (other lanes may
    //    lease it; devmap's GC owns its eviction). The lease names VM B's common
    //    git dir, and VM B's lease registry pins the new blob for this worktree.
    let lease = stacked.lease();
    assert_eq!(lease.format_version, STACK_FORMAT_VERSION);
    let new_blob = lease
        .base_blob_sha256
        .clone()
        .expect("format-3 lease names its blob");
    assert_ne!(std::ffi::OsStr::new(&new_blob), blob_a.as_os_str());
    assert_eq!(lease.base.sha256, new_blob);
    assert_eq!(
        lease.common_git_dir.as_deref(),
        Some(common_b.to_string_lossy().as_ref())
    );
    assert!(base_blob_dir(&common_b, &new_blob)
        .join("base.sqlite")
        .is_file());
    assert!(base_blob_dir(&common_b, &blob_a.to_string_lossy())
        .join("base.sqlite")
        .is_file());
    let record: BaseLeaseRecord = serde_json::from_slice(
        &fs::read(lease_registry_path(&common_b, &canon_b)).expect("registry record for VM B"),
    )
    .unwrap();
    assert_eq!(record.blob_sha256, new_blob);
    assert_eq!(record.worktree_root, canon_b.to_string_lossy());
    let manifest: BaseManifest = serde_json::from_slice(
        &fs::read(base_blob_dir(&common_b, &new_blob).join("manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest.base_sqlite_sha256, new_blob);
    assert_eq!(manifest.source_repo_root, canon_b.to_string_lossy());
    drop(stacked);

    // 8. devmap's blob reader checks each manifest against its SQLite contents
    //    (format, schema, address, generation, HEAD, epoch, recorded root). The
    //    imported blob, which no registry record names any more, is read that
    //    way directly.
    open_lane_base_store(&base_blob_dir(&common_b, &blob_a.to_string_lossy()).join("base.sqlite"))
        .expect("the imported blob's manifest agrees with its contents");

    // 9. devmap's GC keeps the rebound blob (registered and leased) and the
    //    lane still opens; the imported blob, now leased by no one and donated
    //    by a checkout that is not one of this repository's, is reclaimed.
    gc_unused_bases(&common_b).expect("devmap GC runs over the rebound bases");
    assert!(base_blob_dir(&common_b, &new_blob)
        .join("base.sqlite")
        .is_file());
    assert!(!base_blob_dir(&common_b, &blob_a.to_string_lossy()).exists());
    StackedStore::open(&canon_b).expect("the lane opens after devmap's GC");

    // 10. Without a registry record naming it, devmap reads the rebound blob
    //     through its manifest check too: the manifest rebind rewrote agrees
    //     with the rebound contents.
    fs::remove_file(lease_registry_path(&common_b, &canon_b)).unwrap();
    open_lane_base_store(&base_blob_dir(&common_b, &new_blob).join("base.sqlite"))
        .expect("the rebound blob's manifest agrees with its contents");
}

#[test]
fn same_path_vm_rebuild_refreshes_stack_lease_stamps_and_asks_again() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let cfg = tmp.path().join("config");
    let repo = tmp.path().join("same-mount/repo");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(&repo).unwrap();
    create_minimal_git_repo(&repo);
    seed_trust_records(&cfg, &repo);
    seed_stack_lease(&repo);

    let canon = repo.canonicalize().unwrap();
    let archive = tmp.path().join("backup.tar");
    export_workspace(&ExportOptions {
        repo_root: canon.clone(),
        config_dir: cfg.clone(),
        output_archive: archive.clone(),
        include_index: true,
    })
    .unwrap();

    // Simulate VM disk rebuild at the exact same mount path (new inode & birth time).
    // The repository holds a sealed base blob, which must be unsealed to delete.
    make_tree_writable(&repo);
    fs::remove_dir_all(&repo).unwrap();
    fs::create_dir_all(&repo).unwrap();
    create_minimal_git_repo(&repo);
    import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon.clone(),
        config_dir: cfg.clone(),
        no_replace: false,
    })
    .unwrap();

    // Another directory at the approved path: it asks, before a rebind and after.
    assert_eq!(
        verify_persisted_trust_at(&cfg.join("repository-trust-v1"), &canon).unwrap(),
        TrustScope::None
    );

    let rep = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon.clone(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    })
    .expect("same-path rebind must succeed");
    assert!(rep.ok);
    assert!(rep.stack_lease_rebound);

    assert_eq!(
        verify_persisted_trust_at(&cfg.join("repository-trust-v1"), &canon).unwrap(),
        TrustScope::None
    );
    let _ =
        StackedStore::open(&canon).expect("StackedStore::open must succeed after same-path rebind");
}

#[test]
fn truncated_or_corrupt_archive_aborts_without_modifying_destination() {
    common::unmetered_spawns();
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
        include_index: true,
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
    let sentinel = board_in(&cfg_b);
    fs::write(&sentinel, b"original-sentinel-bytes").unwrap();

    let err = import_workspace(&ImportOptions {
        archive_path: truncated,
        repo_root: repo_b,
        config_dir: cfg_b,
        no_replace: false,
    })
    .expect_err("truncated archive must be rejected");
    assert!(err.contains("truncated") || err.contains("EOF"), "{err}");
    assert_eq!(fs::read(&sentinel).unwrap(), b"original-sentinel-bytes");
}

#[test]
fn corrupt_sqlite_and_unknown_schema_leave_live_files_untouched() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    // Absolute on every platform, which `/old/repo` is not on Windows.
    let old_root = tmp.path().join("old/repo");
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);

    seed_workbench_db(&cfg, &repo);
    seed_terminal_sessions(&cfg, &repo);
    let wb_before = fs::read(board_in(&cfg)).unwrap();
    let term_before =
        fs::read(cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE)).unwrap();

    // Corrupt ledger.sqlite
    let ledger_path = repo.join(".devcouncil/ledger.sqlite");
    fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    fs::write(&ledger_path, b"not-a-valid-sqlite-file").unwrap();

    let err = rebind_workspace(&RebindOptions {
        old_root: old_root.clone(),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    })
    .expect_err("corrupt ledger.sqlite must abort rebind");
    assert!(
        err.contains("SQLite") || err.contains("not a database") || err.contains("integrity"),
        "{err}"
    );
    assert_eq!(fs::read(board_in(&cfg)).unwrap(), wb_before);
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
        old_root: old_root.clone(),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    })
    .expect_err("future ledger writer version must fail closed");
    assert!(
        err.contains("unsupported ledger.sqlite writer version 99"),
        "{err}"
    );
    assert_eq!(fs::read(board_in(&cfg)).unwrap(), wb_before);

    // Replace ledger back to valid and bump workbench.sqlite work_meta.version to 99 -> must fail closed
    fs::remove_file(&ledger_path).unwrap();
    seed_ledger_db(&repo);
    {
        let conn = Connection::open(board_in(&cfg)).unwrap();
        conn.execute("UPDATE work_meta SET version = 99", [])
            .unwrap();
    }
    let wb_future = fs::read(board_in(&cfg)).unwrap();
    let err = rebind_workspace(&RebindOptions {
        old_root: old_root.clone(),
        new_root: repo.canonicalize().unwrap(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    })
    .expect_err("future workbench.sqlite schema version must fail closed");
    assert!(
        err.contains("unsupported workbench.sqlite schema version 99"),
        "{err}"
    );
    assert_eq!(fs::read(board_in(&cfg)).unwrap(), wb_future);
    assert_eq!(
        fs::read(cfg.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_FILE)).unwrap(),
        term_before
    );
}

/// Everything in a profile's trust store, or nothing when it has none.
fn trust_store(config_dir: &Path) -> BTreeMap<PathBuf, String> {
    let root = config_dir.join("repository-trust-v1");
    if root.exists() {
        snapshot_tree(&[&root])
    } else {
        BTreeMap::new()
    }
}

/// Adds every record in `config_dir`'s trust store to `archive`, as older builds did.
fn add_trust_records(archive: &Path, config_dir: &Path) {
    let mut entries = read_archive(archive);
    let mut listed = Vec::new();
    for entry in fs::read_dir(config_dir.join("repository-trust-v1")).unwrap() {
        let entry = entry.unwrap();
        let path = format!(
            "profile/repository-trust-v1/{}",
            entry.file_name().to_string_lossy()
        );
        listed.push(ManifestEntry {
            archive_path: path.clone(),
            kind: StoreKind::TrustRecord,
            size_bytes: 0,
            sha256: String::new(),
        });
        entries.push((path, fs::read(entry.path()).unwrap()));
    }
    rewrite_entry(&mut entries, "manifest.json", |bytes| {
        let mut manifest: ArchiveManifest = serde_json::from_slice(bytes).unwrap();
        manifest.entries.extend(listed);
        *bytes = serde_json::to_vec(&manifest).unwrap();
    });
    write_archive(archive, &entries);
}

/// An archive is whatever its author made it, and a record in one can name a directory
/// that is already here by path, inode and birth time, or a repository whose approval was
/// taken back. So nothing it holds reaches the store, and nothing in the store is lost.
#[test]
fn import_and_rebind_leave_every_approval_exactly_as_it_was() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    let fresh = tmp.path().join("fresh");
    for dir in [&repo, &cfg, &fresh] {
        fs::create_dir_all(dir).unwrap();
    }
    create_minimal_git_repo(&repo);
    seed_ledger_db(&repo);
    seed_trust_records(&cfg, &repo);
    let canon = repo.canonicalize().unwrap();
    let archive = tmp.path().join("ws.tar");
    export_workspace(&ExportOptions {
        repo_root: canon.clone(),
        config_dir: cfg.clone(),
        output_archive: archive.clone(),
        include_index: true,
    })
    .unwrap();
    // This build exports no approval, so the ones an older build did are put back.
    assert!(read_archive(&archive)
        .iter()
        .all(|(path, _)| !path.contains("repository-trust-v1")));
    add_trust_records(&archive, &cfg);
    let import = |config_dir: &Path| {
        import_workspace(&ImportOptions {
            archive_path: archive.clone(),
            repo_root: canon.clone(),
            config_dir: config_dir.to_path_buf(),
            no_replace: false,
        })
        .unwrap()
    };

    assert_eq!(import(&fresh).trust_entries_ignored, 2);
    assert_eq!(
        trust_store(&fresh),
        BTreeMap::new(),
        "no store before, none after"
    );
    let trust = fresh.join("repository-trust-v1");
    assert_eq!(
        verify_persisted_trust_at(&trust, &canon).unwrap(),
        TrustScope::None,
        "the very directory the archive names"
    );

    // Revoked: the approval is gone and an "always ask" took its place.
    let trust = cfg.join("repository-trust-v1");
    let key = fnv1a64_hex(&canon.join(".git"));
    fs::remove_file(trust.join(format!("{key}.repository.json"))).unwrap();
    fs::write(trust.join(format!("{key}.always-ask")), "{}").unwrap();
    let revoked = trust_store(&cfg);
    import(&cfg);
    assert_eq!(trust_store(&cfg), revoked, "an import after a revoke");

    // Rebinding to the same directory, and to one this repository moved to.
    let moved = tmp.path().join("moved");
    fs::rename(&repo, &moved).unwrap();
    let moved = moved.canonicalize().unwrap();
    for (old_root, new_root) in [(&moved, &moved), (&canon, &moved)] {
        let report = rebind_workspace(&RebindOptions {
            old_root: old_root.clone(),
            new_root: new_root.clone(),
            config_dir: cfg.clone(),
            old_common_git_dir: None,
        })
        .unwrap();
        assert!(report.ok);
        assert_eq!(trust_store(&cfg), revoked, "{old_root:?} to {new_root:?}");
    }
    assert_eq!(
        verify_persisted_trust_at(&trust, &moved).unwrap(),
        TrustScope::None,
        "a moved repository is approved again by a person"
    );
}

/// An archive says where its stores go; only the places Waylode keeps them are accepted.
#[test]
fn an_archive_cannot_choose_which_file_an_import_overwrites() {
    common::unmetered_spawns();
    let exported = exported_format3_workspace();
    let entries = read_archive(&exported.archive);
    for (index, (field, target)) in [
        ("devmap_rel_path", "README.md"),
        ("devmap_rel_path", ".git/hooks/pre-commit"),
        (
            "devmap_rel_path",
            "repository-trust-v1/0000000000000000.json",
        ),
        ("stack_lease_rel_path", "package.json"),
        ("stack_lease_rel_path", ".git/config"),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = exported.tmp.path().join(format!("field-{index}"));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("workspace.tar");
        let mut crafted = entries.clone();
        rewrite_entry(&mut crafted, "manifest.json", |bytes| {
            let mut manifest: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            manifest[field] = target.into();
            *bytes = serde_json::to_vec(&manifest).unwrap();
        });
        write_archive(&archive, &crafted);
        assert_import_refused_untouched(&archive, &dir, "not a place Waylode keeps");
    }
}

/// A link on the way would take a write outside the repository, so an import or a rebind
/// that meets one stops, before it changes anything.
#[cfg(unix)]
#[test]
fn an_import_does_not_write_through_a_link() {
    common::unmetered_spawns();
    let exported = exported_format3_workspace();
    for (index, link) in [".devcouncil", ".devmap", ".git/devmap"]
        .into_iter()
        .enumerate()
    {
        let dir = exported.tmp.path().join(format!("link-{index}"));
        let repo = dir.join("repo");
        let cfg = dir.join("config");
        let outside = dir.join("outside");
        for made in [&repo, &cfg, &outside] {
            fs::create_dir_all(made).unwrap();
        }
        create_minimal_git_repo(&repo);
        std::os::unix::fs::symlink(&outside, repo.join(link)).unwrap();
        let before = snapshot_tree(&[&dir]);
        let err = import_workspace(&ImportOptions {
            archive_path: exported.archive.clone(),
            repo_root: repo.canonicalize().unwrap(),
            config_dir: cfg,
            no_replace: false,
        })
        .expect_err(link);
        assert!(err.contains("symbolic link"), "{link}: {err}");
        assert_eq!(snapshot_tree(&[&dir]), before, "{link}: {err}");
    }
}

#[test]
fn refuses_stack_lease_rebind_on_base_sha256_mismatch() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);
    let lane = seed_stack_lease(&repo);

    // Tamper with base.sqlite after lease was recorded. A Format-3 lane's base
    // lives in its shared blob, not in a private `stack/` directory.
    let canon = repo.canonicalize().unwrap();
    let base_path = lane.base_dir.join("base.sqlite");
    set_mode(&lane.base_dir, 0o755);
    set_mode(&base_path, 0o600);
    fs::write(&base_path, b"tampered-base-bytes").unwrap();

    let lease_before = fs::read(stack_lease_path(&canon)).unwrap();
    let err = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon.clone(),
        config_dir: cfg,
        old_common_git_dir: None,
    })
    .expect_err("base.sqlite sha256 mismatch must abort rebind");
    assert!(err.contains("sha256 mismatch"), "{err}");
    assert_eq!(fs::read(stack_lease_path(&canon)).unwrap(), lease_before);
}

#[test]
fn legacy_format2_lane_still_exports_imports_and_rebinds() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let repo_a = tmp.path().join("a/repo");
    let cfg_a = tmp.path().join("a/cfg");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    create_minimal_git_repo(&repo_a);
    seed_stack_lease_v2(&repo_a);
    let canon_a = repo_a.canonicalize().unwrap();

    let archive = tmp.path().join("ws.tar");
    export_workspace(&ExportOptions {
        repo_root: canon_a.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: true,
    })
    .expect("a format-2 lane must still export");

    let repo_b = tmp.path().join("b/repo");
    let cfg_b = tmp.path().join("b/cfg");
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .expect("a format-2 archive must still import");
    rebind_workspace(&RebindOptions {
        old_root: canon_a,
        new_root: canon_b.clone(),
        config_dir: cfg_b,
        old_common_git_dir: None,
    })
    .expect("a format-2 lane must still rebind");

    let stacked = StackedStore::open(&canon_b).expect("the rebound format-2 lane must open");
    assert_eq!(stacked.lease().format_version, STACK_FORMAT_VERSION_V2);
    assert_eq!(stacked.lease().worktree_root, canon_b.to_string_lossy());
    assert!(stacked.lease().base_blob_sha256.is_none());
    // A format-2 lane keeps its base private: nothing is published to the
    // repository's shared bases.
    assert!(!canon_b.join(".git/devmap").exists());
}

/// The private base of a format-2 lane is written last, so a link there has to be found
/// before the stores in front of it are rebound.
#[cfg(unix)]
#[test]
fn a_linked_format2_base_stops_a_rebind_before_it_starts() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let repo = tmp.path().join("a/repo");
    let cfg = tmp.path().join("a/cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);
    seed_workbench_db(&cfg, &repo);
    seed_ledger_db(&repo);
    seed_terminal_sessions(&cfg, &repo);
    seed_stack_lease_v2(&repo);
    let old_root = repo.canonicalize().unwrap();
    let moved = tmp.path().join("a/moved");
    fs::rename(&repo, &moved).unwrap();
    let moved = moved.canonicalize().unwrap();
    let stack = stack_lease_path(&moved).parent().unwrap().join("stack");
    let outside = tmp.path().join("a/outside");
    fs::rename(&stack, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &stack).unwrap();
    let root = tmp.path().join("a");
    // Reading a database may leave its empty `-wal` and `-shm` beside it.
    let stored = || {
        let mut tree = snapshot_tree(&[&root]);
        tree.retain(|path, _| {
            let name = path.to_string_lossy();
            !name.ends_with("-wal") && !name.ends_with("-shm")
        });
        tree
    };
    let before = stored();
    let err = rebind_workspace(&RebindOptions {
        old_root,
        new_root: moved,
        config_dir: cfg,
        old_common_git_dir: None,
    })
    .expect_err("a link in the way");
    assert!(err.contains("symbolic link"), "{err}");
    assert_eq!(stored(), before, "{err}");
}

#[test]
fn export_refuses_a_format3_lane_whose_blob_is_missing() {
    common::unmetered_spawns();
    let tmp = TestDir::new();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&cfg).unwrap();
    create_minimal_git_repo(&repo);
    let lane = seed_stack_lease(&repo);
    make_tree_writable(&lane.base_dir);
    fs::remove_dir_all(&lane.base_dir).unwrap();

    let archive = tmp.path().join("ws.tar");
    let err = export_workspace(&ExportOptions {
        repo_root: repo.canonicalize().unwrap(),
        config_dir: cfg,
        output_archive: archive.clone(),
        include_index: true,
    })
    .expect_err("an archive without the lane's base could never be opened again");
    assert!(
        err.contains("shared base blob") && err.contains("missing"),
        "{err}"
    );
    assert!(!archive.exists());
}

// ---------------------------------------------------------------------------
// Format-3 lease errors fire before any live file is touched
// ---------------------------------------------------------------------------

/// Reads a ustar archive written by `export_workspace` (regular files only).
fn read_archive(path: &Path) -> Vec<(String, Vec<u8>)> {
    let raw = fs::read(path).unwrap();
    let mut entries = Vec::new();
    let mut at = 0;
    let field = |h: &[u8]| {
        let end = h.iter().position(|&b| b == 0).unwrap_or(h.len());
        String::from_utf8(h[..end].to_vec()).unwrap()
    };
    while at + 512 <= raw.len() && raw[at..at + 512].iter().any(|&b| b != 0) {
        let header = &raw[at..at + 512];
        let name = field(&header[0..100]);
        let prefix = field(&header[345..500]);
        let size = usize::from_str_radix(field(&header[124..136]).trim(), 8).unwrap();
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        at += 512;
        entries.push((path, raw[at..at + size].to_vec()));
        at += size.div_ceil(512) * 512;
    }
    entries
}

/// Writes `entries` as a ustar archive, rewriting the archive's own
/// `manifest.json` so every listed size and checksum matches again: the
/// importer's archive-level checks pass and only the stack checks can refuse.
fn write_archive(path: &Path, entries: &[(String, Vec<u8>)]) {
    let mut manifest: ArchiveManifest = serde_json::from_slice(
        &entries
            .iter()
            .find(|(p, _)| p == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    manifest.entries = entries
        .iter()
        .filter(|(p, _)| p != "manifest.json")
        .map(|(p, bytes)| {
            let kind = manifest
                .entries
                .iter()
                .find(|e| &e.archive_path == p)
                .map(|e| e.kind.clone())
                .expect("rewritten archives keep their entry kinds");
            ManifestEntry {
                archive_path: p.clone(),
                kind,
                size_bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            }
        })
        .collect();
    let mut out = Vec::new();
    let mut put = |name: &str, bytes: &[u8]| {
        let mut header = [0u8; 512];
        assert!(name.len() <= 100, "test archive paths stay short");
        header[..name.len()].copy_from_slice(name.as_bytes());
        let octal = |slot: &mut [u8], value: u64| {
            let width = slot.len() - 1;
            slot[..width].copy_from_slice(format!("{value:0width$o}").as_bytes());
        };
        octal(&mut header[100..108], 0o600);
        octal(&mut header[108..116], 0);
        octal(&mut header[116..124], 0);
        octal(&mut header[124..136], bytes.len() as u64);
        octal(&mut header[136..148], 0);
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(bytes);
        out.resize(out.len().div_ceil(512) * 512, 0);
    };
    put(
        "manifest.json",
        &serde_json::to_vec_pretty(&manifest).unwrap(),
    );
    for (p, bytes) in entries.iter().filter(|(p, _)| p != "manifest.json") {
        put(p, bytes);
    }
    out.extend_from_slice(&[0u8; 1024]);
    fs::write(path, out).unwrap();
}

/// A source VM with a Format-3 lane and the rest of the workspace, exported.
struct ExportedWorkspace {
    tmp: TestDir,
    canon_a: PathBuf,
    archive: PathBuf,
}

fn exported_format3_workspace() -> ExportedWorkspace {
    let tmp = TestDir::new();
    let repo_a = tmp.path().join("vm-a/repo");
    let cfg_a = tmp.path().join("vm-a/config");
    fs::create_dir_all(repo_a.join("packages/app")).unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    create_minimal_git_repo(&repo_a);
    seed_workbench_db(&cfg_a, &repo_a);
    seed_ledger_db(&repo_a);
    seed_terminal_sessions(&cfg_a, &repo_a);
    seed_devmap_store(&repo_a.join(".devmap/devmap.sqlite"), &repo_a);
    seed_stack_lease(&repo_a);
    seed_trust_records(&cfg_a, &repo_a);
    let canon_a = repo_a.canonicalize().unwrap();
    let archive = tmp.path().join("transfer/workspace.tar");
    export_workspace(&ExportOptions {
        repo_root: canon_a.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: true,
    })
    .unwrap();
    ExportedWorkspace {
        tmp,
        canon_a,
        archive,
    }
}

/// A destination VM that already holds live state of its own: workbench,
/// terminal sessions, ledger and devmap stores, and trust records.
fn destination_with_live_state(tmp: &Path) -> (PathBuf, PathBuf) {
    let repo_b = tmp.join("vm-b/moved-repo");
    let cfg_b = tmp.join("vm-b/config");
    fs::create_dir_all(repo_b.join("packages/app")).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    seed_workbench_db(&cfg_b, &repo_b);
    seed_ledger_db(&repo_b);
    seed_terminal_sessions(&cfg_b, &repo_b);
    seed_devmap_store(&repo_b.join(".devmap/devmap.sqlite"), &repo_b);
    seed_trust_records(&cfg_b, &repo_b);
    (repo_b.canonicalize().unwrap(), cfg_b)
}

/// Imports `archive` into a destination with live state and asserts the
/// import is refused with `expect` in its error and that nothing under the
/// destination repository (its `.git` and shared bases included) or its
/// config directory was created, removed, rewritten or re-permissioned.
fn assert_import_refused_untouched(archive: &Path, tmp: &Path, expect: &str) {
    let (canon_b, cfg_b) = destination_with_live_state(tmp);
    // The destination VM's directory holds the repository, the config
    // directory, and the importer's staging directory, which must be gone too.
    let vm_b = cfg_b.parent().unwrap().to_path_buf();
    let before = snapshot_tree(&[&vm_b]);
    let err = import_workspace(&ImportOptions {
        archive_path: archive.to_path_buf(),
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .expect_err("a bad format-3 stack lease must refuse the import");
    assert!(err.contains(expect), "expected {expect:?} in: {err}");
    assert_eq!(snapshot_tree(&[&vm_b]), before, "{err}");
}

fn rewrite_entry(
    entries: &mut [(String, Vec<u8>)],
    archive_path: &str,
    edit: impl FnOnce(&mut Vec<u8>),
) {
    let entry = entries
        .iter_mut()
        .find(|(p, _)| p == archive_path)
        .unwrap_or_else(|| panic!("archive has no {archive_path}"));
    edit(&mut entry.1);
}

#[test]
fn format3_import_errors_fire_before_any_live_file_is_touched() {
    common::unmetered_spawns();
    let exported = exported_format3_workspace();
    let entries = read_archive(&exported.archive);
    let case = |name: &str, entries: &[(String, Vec<u8>)], expect: &str| {
        let dir = exported.tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("workspace.tar");
        write_archive(&archive, entries);
        assert_import_refused_untouched(&archive, &dir, expect);
    };

    // The archive as exported imports cleanly into the same kind of
    // destination, so each refusal below is the one edit it makes.
    {
        let dir = exported.tmp.path().join("control");
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("workspace.tar");
        write_archive(&archive, &entries);
        let (canon_b, cfg_b) = destination_with_live_state(&dir);
        import_workspace(&ImportOptions {
            archive_path: archive,
            repo_root: canon_b.clone(),
            config_dir: cfg_b,
            no_replace: false,
        })
        .expect("the unedited archive imports");
        let lease = StackLease::read_from(&stack_lease_path(&canon_b)).unwrap();
        let blob = base_blob_dir(
            &canon_b.join(".git"),
            lease.base_blob_sha256.as_deref().unwrap(),
        );
        assert!(blob.join("base.sqlite").is_file() && blob.join("manifest.json").is_file());
        assert!(lease_registry_path(&canon_b.join(".git"), &canon_b).is_file());
    }

    // Mismatch: the archived base is not the content the lease addresses.
    let mut tampered = entries.clone();
    rewrite_entry(&mut tampered, "repo/stack/base.sqlite", |b| {
        let last = b.len() - 1;
        b[last] ^= 0xff;
    });
    case("mismatch", &tampered, "sha256 mismatch");

    // Missing blob: the lease names a base the archive does not carry.
    let mut no_base = entries.clone();
    no_base.retain(|(p, _)| p != "repo/stack/base.sqlite");
    case("missing-base", &no_base, "without its base.sqlite");

    let mut no_manifest = entries.clone();
    no_manifest.retain(|(p, _)| p != "repo/stack/base-manifest.json");
    case("missing-manifest", &no_manifest, "has no manifest.json");

    // The blob's manifest disagrees with the lease that addresses it.
    let mut wrong_manifest = entries.clone();
    rewrite_entry(&mut wrong_manifest, "repo/stack/base-manifest.json", |b| {
        let mut m: BaseManifest = serde_json::from_slice(b).unwrap();
        m.generation_id += 1;
        *b = serde_json::to_vec_pretty(&m).unwrap();
    });
    case(
        "manifest-mismatch",
        &wrong_manifest,
        "manifest.json disagrees",
    );

    // Unknown format: devmap's own lease parser refuses it.
    let mut unknown = entries.clone();
    rewrite_entry(&mut unknown, "repo/stack/stack_lease.json", |b| {
        let mut v: serde_json::Value = serde_json::from_slice(b).unwrap();
        v["format_version"] = serde_json::json!(STACK_FORMAT_VERSION + 1);
        *b = serde_json::to_vec_pretty(&v).unwrap();
    });
    case(
        "unknown-format",
        &unknown,
        "invalid stack_lease.json in archive",
    );

    // A different blob is already published at the destination under the
    // address the lease names: it may be leased by other lanes, so it is
    // never replaced.
    {
        let dir = exported.tmp.path().join("conflicting-blob");
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("workspace.tar");
        write_archive(&archive, &entries);
        let (canon_b, cfg_b) = destination_with_live_state(&dir);
        let lease: StackLease = serde_json::from_slice(
            &entries
                .iter()
                .find(|(p, _)| p == "repo/stack/stack_lease.json")
                .unwrap()
                .1,
        )
        .unwrap();
        let blob = base_blob_dir(
            &canon_b.join(".git"),
            lease.base_blob_sha256.as_deref().unwrap(),
        );
        fs::create_dir_all(&blob).unwrap();
        fs::write(blob.join("base.sqlite"), b"someone else's base").unwrap();
        let vm_b = cfg_b.parent().unwrap().to_path_buf();
        let before = snapshot_tree(&[&vm_b]);
        let err = import_workspace(&ImportOptions {
            archive_path: archive,
            repo_root: canon_b.clone(),
            config_dir: cfg_b.clone(),
            no_replace: false,
        })
        .expect_err("a conflicting published blob must refuse the import");
        assert!(err.contains("refusing to replace a blob"), "{err}");
        assert_eq!(snapshot_tree(&[&vm_b]), before, "{err}");
    }
}

/// A destination after a clean import of a Format-3 workspace, ready to be
/// rebound from the source root: every store rebind touches is live.
fn imported_format3_destination(exported: &ExportedWorkspace, name: &str) -> (PathBuf, PathBuf) {
    let dir = exported.tmp.path().join(name);
    let repo_b = dir.join("moved-repo");
    let cfg_b = dir.join("config");
    fs::create_dir_all(repo_b.join("packages/app")).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    import_workspace(&ImportOptions {
        archive_path: exported.archive.clone(),
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .unwrap();
    (canon_b, cfg_b)
}

#[test]
fn format3_rebind_errors_fire_before_any_live_file_is_touched() {
    common::unmetered_spawns();
    let exported = exported_format3_workspace();
    let blob_of = |canon_b: &Path| {
        let lease = StackLease::read_from(&stack_lease_path(canon_b)).unwrap();
        base_blob_dir(
            &canon_b.join(".git"),
            lease.base_blob_sha256.as_deref().unwrap(),
        )
    };
    let case = |name: &str, break_it: &dyn Fn(&Path), expect: &str| {
        let (canon_b, cfg_b) = imported_format3_destination(&exported, name);
        break_it(&canon_b);
        // `<name>/` holds the repository, the config directory, and the
        // rebinder's staging directory, which must be gone too.
        let vm_b = cfg_b.parent().unwrap().to_path_buf();
        let before = snapshot_tree(&[&vm_b]);
        let err = rebind_workspace(&RebindOptions {
            old_root: exported.canon_a.clone(),
            new_root: canon_b.clone(),
            config_dir: cfg_b.clone(),
            old_common_git_dir: None,
        })
        .expect_err("a bad format-3 stack lease must refuse the rebind");
        assert!(
            err.contains(expect),
            "{name}: expected {expect:?} in: {err}"
        );
        assert_eq!(snapshot_tree(&[&vm_b]), before, "{name}: {err}");
    };

    // The unbroken destination rebinds every store, so each refusal below is
    // the one thing it breaks.
    {
        let (canon_b, cfg_b) = imported_format3_destination(&exported, "control");
        let rep = rebind_workspace(&RebindOptions {
            old_root: exported.canon_a.clone(),
            new_root: canon_b.clone(),
            config_dir: cfg_b,
            old_common_git_dir: None,
        })
        .expect("the unbroken destination rebinds");
        assert!(rep.stack_lease_rebound);
        assert_eq!(rep.workbench_rows_updated, 1);
        assert_eq!(rep.terminal_rows_updated, 1);
        assert_eq!(rep.devmap_stores_rebound, 1);
    }

    case(
        "mismatch",
        &|canon_b| {
            let blob = blob_of(canon_b);
            set_mode(&blob, 0o755);
            let base = blob.join("base.sqlite");
            set_mode(&base, 0o600);
            let mut bytes = fs::read(&base).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 0xff;
            fs::write(&base, bytes).unwrap();
        },
        "sha256 mismatch",
    );
    case(
        "missing-blob",
        &|canon_b| {
            let blob = blob_of(canon_b);
            make_tree_writable(&blob);
            fs::remove_dir_all(&blob).unwrap();
        },
        "but it is missing",
    );
    case(
        "manifest-mismatch",
        &|canon_b| {
            let blob = blob_of(canon_b);
            set_mode(&blob, 0o755);
            let path = blob.join("manifest.json");
            set_mode(&path, 0o600);
            let mut m: BaseManifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            m.head_sha = "2".repeat(40);
            fs::write(&path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
        },
        "manifest.json disagrees",
    );
    case(
        "undeclared-csr",
        &|canon_b| {
            let blob = blob_of(canon_b);
            set_mode(&blob, 0o755);
            fs::write(blob.join("base.sqlite.csr"), b"csr").unwrap();
        },
        "does not declare",
    );
    case(
        "unknown-format",
        &|canon_b| {
            let path = stack_lease_path(canon_b);
            let mut v: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            v["format_version"] = serde_json::json!(STACK_FORMAT_VERSION + 1);
            fs::write(&path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        },
        "cannot read stack lease",
    );
}

#[test]
fn sqlite_session_ledger_export_import_and_rebind_round_trip() {
    let tmp = TestDir::new();
    let repo_a = tmp.path().join("vm-a/repo");
    let cfg_a = tmp.path().join("vm-a/config");
    fs::create_dir_all(repo_a.join("packages/app")).unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    create_minimal_git_repo(&repo_a);
    let canon_a = repo_a.canonicalize().unwrap();

    let db_a = cfg_a.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
    let ledger_a = waylode_lib::terminal::session_ledger::SessionLedger::open(&db_a);
    let row_id = ledger_a.record_spawn(waylode_lib::terminal::session_ledger::NewSessionRow {
        terminal_id: "term-mig-1".into(),
        launcher: "claude".into(),
        native_id: Some("6f0a6d1e-1111-4222-8333-444455557777".into()),
        repo_path: canon_a.to_string_lossy().into_owned(),
        start_dir: Some(canon_a.join("packages/app").to_string_lossy().into_owned()),
        cwd: canon_a.join("packages/app").to_string_lossy().into_owned(),
        mode: None,
        reopen_row_id: None,
        parent_row_id: None,
    });
    assert_eq!(ledger_a.mark_app_quit(), 1);
    drop(ledger_a);

    let archive = tmp.path().join("sqlite-ledger.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_a.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: true,
    })
    .unwrap();
    assert!(export_rep
        .included_stores
        .iter()
        .any(|s| s == waylode_lib::terminal::session_ledger::SESSION_LEDGER_DB_FILE));

    let repo_b = tmp.path().join("vm-b/moved-repo");
    let cfg_b = tmp.path().join("vm-b/config");
    fs::create_dir_all(repo_b.join("packages/app")).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();

    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .unwrap();
    assert!(import_rep
        .restored_stores
        .iter()
        .any(|s| s == waylode_lib::terminal::session_ledger::SESSION_LEDGER_DB_FILE));

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_a,
        new_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: None,
    })
    .unwrap();
    assert_eq!(rebind_rep.terminal_rows_updated, 1);

    let db_b = cfg_b.join(waylode_lib::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
    let ledger_b = waylode_lib::terminal::session_ledger::SessionLedger::open(&db_b);
    let view = ledger_b.view();
    let offer = view
        .offers
        .iter()
        .find(|o| o.row_id == row_id)
        .expect("rebound sqlite row must exist after import + rebind");
    assert_eq!(offer.repo_path, canon_b.to_string_lossy());
    assert_eq!(
        offer.start_dir.as_deref(),
        Some(canon_b.join("packages/app").to_string_lossy().as_ref())
    );
    assert_eq!(offer.cwd, canon_b.join("packages/app").to_string_lossy());
}

/// A profile's task board and terminal history hold every repository's rows, so a
/// setup script must be able to ask that an import never replaces them.
#[test]
fn no_replace_refuses_a_profile_in_use_and_accepts_an_empty_one() {
    common::unmetered_spawns();
    let exported = exported_format3_workspace();
    let tmp = tempfile::tempdir().unwrap();
    let import = |repo_root: &Path, config_dir: &Path| {
        import_workspace(&ImportOptions {
            archive_path: exported.archive.clone(),
            repo_root: repo_root.to_path_buf(),
            config_dir: config_dir.to_path_buf(),
            no_replace: true,
        })
    };

    let (repo, cfg) = destination_with_live_state(tmp.path());
    let before = snapshot_tree(&[&repo, &cfg]);
    let err = import(&repo, &cfg).expect_err("a store that exists must stop the import");
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(snapshot_tree(&[&repo, &cfg]), before);

    let fresh = tmp.path().join("fresh");
    create_minimal_git_repo(&fresh);
    let fresh = fresh.canonicalize().unwrap();

    // Where an earlier build kept them: this one still reads both, so neither profile
    // is empty.
    for name in ["terminal-sessions.v1.jsonl", "workbench.sqlite"] {
        let old = tmp.path().join(format!("old-{name}"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(name), "").unwrap();
        let err = import(&fresh, &old).expect_err(name);
        assert!(err.contains(name), "{err}");
    }

    let report = import(&fresh, &tmp.path().join("fresh-cfg")).unwrap();
    assert!(report.ok);
}

/// A large repository's index is over the archive's limit for one file, and can be
/// built again; the tasks beside it cannot.
#[test]
fn an_export_can_leave_out_the_index() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let (repo, cfg) = destination_with_live_state(tmp.path());
    let export = |include_index| {
        export_workspace(&ExportOptions {
            repo_root: repo.clone(),
            config_dir: cfg.clone(),
            output_archive: tmp.path().join(format!("{include_index}.tar")),
            include_index,
        })
        .unwrap()
        .included_stores
    };
    let mut with_index = export(true);
    assert!(with_index.contains(&"devmap.sqlite".to_string()));
    with_index.retain(|store| store != "devmap.sqlite");
    assert_eq!(export(false), with_index);
    assert!(with_index.contains(&"workbench.sqlite".to_string()));
}

fn create_linked_worktree(common_git_dir: &Path, worktree_dir: &Path, name: &str) {
    let admin_dir = common_git_dir.join("worktrees").join(name);
    fs::create_dir_all(&admin_dir).unwrap();
    fs::write(admin_dir.join("HEAD"), "ref: refs/heads/lane\n").unwrap();
    fs::write(admin_dir.join("commondir"), "../..\n").unwrap();
    fs::create_dir_all(worktree_dir).unwrap();
    let canon_admin = admin_dir.canonicalize().unwrap();
    fs::write(
        worktree_dir.join(".git"),
        format!("gitdir: {}\n", canon_admin.display()),
    )
    .unwrap();
}

#[test]
fn linked_worktree_export_includes_primary_ledger_and_rebinds_workbench_and_ledger() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let primary_a = tmp.path().join("vm-a/primary");
    let cfg_a = tmp.path().join("vm-a/config");
    fs::create_dir_all(&primary_a).unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    create_minimal_git_repo(&primary_a);
    let canon_primary_a = primary_a.canonicalize().unwrap();
    let canon_common_a = canon_primary_a.join(".git").canonicalize().unwrap();

    // Linked worktree nested inside the primary checkout (Waylode's default layout).
    let lane_a = canon_primary_a.join(".gitpulse/worktrees/lane-1");
    create_linked_worktree(&canon_common_a, &lane_a, "lane-1");
    let canon_lane_a = lane_a.canonicalize().unwrap();

    // Workbench registers repositories under `local:<common_git_dir>`.
    seed_workbench_db(&cfg_a, &canon_primary_a);
    // Family ledger lives only in the primary checkout, with rows for both primary and lane-1.
    let (_primary_str, _lane_str) = seed_ledger_db(&canon_primary_a);
    assert!(!canon_lane_a.join(".devcouncil/ledger.sqlite").exists());

    // Export from the linked worktree.
    let archive = tmp.path().join("linked-worktree.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_lane_a.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: false,
    })
    .expect("export from linked worktree should succeed");
    assert!(
        export_rep
            .included_stores
            .contains(&"ledger.sqlite".to_string()),
        "linked worktree export must include primary checkout's family ledger: {:?}",
        export_rep.included_stores
    );

    // Verify ArchiveManifest records source_common_git_dir.
    let entries = read_archive(&archive);
    let (_, manifest_bytes) = entries
        .iter()
        .find(|(name, _)| name == "manifest.json")
        .expect("manifest.json must exist in archive");
    let manifest: ArchiveManifest = serde_json::from_slice(manifest_bytes).unwrap();
    assert_eq!(
        manifest.source_common_git_dir.as_deref(),
        Some(canon_common_a.to_str().unwrap())
    );

    // Import into a standalone checkout on VM B and rebind with --old-common-git-dir.
    let repo_b = tmp.path().join("vm-b/restored");
    let cfg_b = tmp.path().join("vm-b/config");
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    let canon_b_git = canon_b.join(".git").canonicalize().unwrap();

    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .expect("import should succeed");
    assert!(import_rep
        .restored_stores
        .contains(&"ledger.sqlite".to_string()));

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_lane_a.clone(),
        new_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: Some(canon_common_a.clone()),
    })
    .expect("rebind with old_common_git_dir should succeed");
    assert_eq!(rebind_rep.workbench_rows_updated, 1);
    assert!(rebind_rep.ledger_event_rows_updated >= 1);
    assert!(rebind_rep.ledger_snapshot_rows_updated >= 1);
    assert!(rebind_rep.ledger_worktree_keys_updated >= 1);

    // Workbench identity_key must point to VM B's common .git dir.
    let wb_conn = Connection::open(board_in(&cfg_b)).unwrap();
    let identity_key: String = wb_conn
        .query_row(
            "SELECT json_extract(body, '$.identity_key') FROM work_repositories WHERE id = 'repo-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(identity_key, format!("local:{}", canon_b_git.display()));

    // Ledger events, snapshots, and cursor/watermark keys must all be rebound to VM B.
    let ledger_conn = Connection::open(canon_b.join(".devcouncil/ledger.sqlite")).unwrap();
    let canon_b_str = canon_b.to_string_lossy().into_owned();
    let mut stmt = ledger_conn
        .prepare("SELECT repo_path, worktree_path FROM events ORDER BY id")
        .unwrap();
    let events: Vec<(String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(!events.is_empty());
    for (repo_p, wt_p) in &events {
        assert_eq!(repo_p, &canon_b_str);
        if let Some(wt) = wt_p {
            assert_eq!(wt, &canon_b_str);
        }
    }

    let snap_repo: String = ledger_conn
        .query_row("SELECT repo_path FROM pulse_snapshots LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(snap_repo, canon_b_str);

    let expected_key = worktree_key_hex(&canon_b);
    for table in [
        "transcript_cursors",
        "reflog_watermarks",
        "catch_up_state",
        "transcript_baselines",
    ] {
        let keys: Vec<String> = ledger_conn
            .prepare(&format!("SELECT DISTINCT worktree_key FROM {table}"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(keys, vec![expected_key.clone()], "table {table}");
    }
}

#[test]
fn bare_repo_linked_worktree_rebinds_workbench_without_primary_root() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let bare_a = tmp.path().join("vm-a/bare-repo.git");
    let wt_a = tmp.path().join("vm-a/wt-1");
    let cfg_a = tmp.path().join("vm-a/config");
    fs::create_dir_all(bare_a.join("objects")).unwrap();
    fs::create_dir_all(bare_a.join("refs/heads")).unwrap();
    fs::write(bare_a.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(&cfg_a).unwrap();
    let canon_bare_a = bare_a.canonicalize().unwrap();
    create_linked_worktree(&canon_bare_a, &wt_a, "wt-1");
    let canon_wt_a = wt_a.canonicalize().unwrap();

    // Seed workbench with `local:<bare-repo.git>` (does not end in `.git`).
    let db_path = board_in(&cfg_a);
    let store = dc_store::Store::open(&db_path).unwrap();
    let put_repo = serde_json::json!({
        "id": "repo-bare",
        "request_id": "req-repo-bare",
        "expected_revision": 0,
        "name": "bare-demo",
        "identity_key": format!("local:{}", canon_bare_a.display()),
    });
    store
        .workbench_request("repositories.put", &put_repo.to_string())
        .unwrap();
    drop(store);

    // Seed a local ledger in the linked worktree itself (fallback path).
    let _ = seed_ledger_db(&canon_wt_a);

    let archive = tmp.path().join("bare-wt.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_wt_a.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: false,
    })
    .expect("export from bare-repo worktree should succeed");
    assert!(export_rep
        .included_stores
        .contains(&"ledger.sqlite".to_string()));

    let repo_b = tmp.path().join("vm-b/restored");
    let cfg_b = tmp.path().join("vm-b/config");
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    let canon_b_git = canon_b.join(".git").canonicalize().unwrap();

    import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .expect("import should succeed");

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_wt_a,
        new_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: Some(canon_bare_a),
    })
    .expect("rebind from bare-repo worktree should succeed");
    assert_eq!(rebind_rep.workbench_rows_updated, 1);

    let wb_conn = Connection::open(board_in(&cfg_b)).unwrap();
    let identity_key: String = wb_conn
        .query_row(
            "SELECT json_extract(body, '$.identity_key') FROM work_repositories WHERE id = 'repo-bare'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(identity_key, format!("local:{}", canon_b_git.display()));
}

#[test]
fn rebind_rejects_invalid_old_common_git_dir() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_b = tmp.path().join("vm-b/repo");
    let cfg_b = tmp.path().join("vm-b/config");
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();

    let rel_err = rebind_workspace(&RebindOptions {
        old_root: PathBuf::from("/vm-a/wt"),
        new_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: Some(PathBuf::from("relative/.git")),
    })
    .expect_err("relative --old-common-git-dir must be rejected");
    assert!(rel_err.contains("--old-common-git-dir"), "{rel_err}");

    let nl_err = rebind_workspace(&RebindOptions {
        old_root: PathBuf::from("/vm-a/wt"),
        new_root: canon_b,
        config_dir: cfg_b,
        old_common_git_dir: Some(PathBuf::from("/vm-a/repo\n/.git")),
    })
    .expect_err("--old-common-git-dir with line break must be rejected");
    assert!(nl_err.contains("line breaks"), "{nl_err}");
}

#[test]
fn linked_worktree_export_includes_family_ledger_and_rebinds_workbench_and_ledger() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();

    let primary = tmp.path().join("host-a/primary");
    create_minimal_git_repo(&primary);
    let canon_primary = primary.canonicalize().unwrap();
    let canon_common_git = canon_primary.join(".git").canonicalize().unwrap();

    let worktree = tmp.path().join("host-a/linked-wt");
    create_linked_worktree(&canon_common_git, &worktree, "linked-wt");
    let canon_worktree = worktree.canonicalize().unwrap();

    let cfg_a = tmp.path().join("host-a/profile");
    fs::create_dir_all(&cfg_a).unwrap();
    seed_workbench_db(&cfg_a, &canon_primary);
    let (primary_str, _) = seed_ledger_db(&canon_primary);

    // Also record an event anchored to the linked worktree itself and a colliding
    // watermark for both primary and linked worktree to verify deduplication.
    {
        let ledger_path = canon_primary.join(".devcouncil/ledger.sqlite");
        let conn = Connection::open(&ledger_path).unwrap();
        let wt_str = canon_worktree.to_string_lossy().into_owned();
        let wt_key = worktree_key_hex(&canon_worktree);
        conn.execute(
            "INSERT INTO events (ulid, ts_utc, schema_version, repo_path, worktree_path, actor_kind, action, outcome)
             VALUES ('01TEST00000000000000000002', '2026-12-02T00:00:00Z', 1, ?1, ?2, 'agent', 'git.commit', 'ok')",
            rusqlite::params![primary_str, wt_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO reflog_watermarks (worktree_key, ref_name, last_entry_unix, last_entry_oid)
             VALUES (?1, 'HEAD', 1700000999, 'cafebabe')",
            rusqlite::params![wt_key],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO transcript_cursors (worktree_key, file_key, byte_offset, fingerprint)
             VALUES (?1, 'file-wt', 1024, 'fp-wt')",
            rusqlite::params![wt_key],
        )
        .unwrap();
    }

    let archive = tmp.path().join("linked.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_worktree.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: false,
    })
    .expect("export from linked worktree should succeed");
    assert!(
        export_rep
            .included_stores
            .contains(&"ledger.sqlite".to_string()),
        "export from linked worktree must include primary checkout's family ledger: {:?}",
        export_rep.included_stores
    );

    // Verify manifest carries source_common_git_dir pointing to the primary .git dir.
    let entries = read_archive(&archive);
    let (_, manifest_bytes) = entries
        .iter()
        .find(|(name, _)| name == "manifest.json")
        .expect("archive must contain manifest.json");
    let manifest: ArchiveManifest = serde_json::from_slice(manifest_bytes).unwrap();
    assert_eq!(
        manifest.source_common_git_dir.as_deref(),
        Some(canon_common_git.to_string_lossy().as_ref())
    );

    // Import and rebind on destination host.
    let repo_b = tmp.path().join("host-b/dest");
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    let cfg_b = tmp.path().join("host-b/profile");
    fs::create_dir_all(&cfg_b).unwrap();

    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .expect("import should succeed");
    assert!(import_rep
        .restored_stores
        .contains(&"ledger.sqlite".to_string()));

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_worktree.clone(),
        new_root: canon_b.clone(),
        old_common_git_dir: Some(canon_common_git.clone()),
        config_dir: cfg_b.clone(),
    })
    .expect("rebind with old_common_git_dir should succeed");
    assert_eq!(rebind_rep.workbench_rows_updated, 1);
    assert_eq!(rebind_rep.ledger_event_rows_updated, 2);
    assert_eq!(rebind_rep.ledger_snapshot_rows_updated, 1);
    assert!(rebind_rep.ledger_worktree_keys_updated >= 4);

    // Verify workbench.sqlite identity_key rebound from local:<primary>/.git -> local:<dest>/.git.
    let expected_ident = format!(
        "local:{}",
        canon_b.join(".git").canonicalize().unwrap().display()
    );
    let wb_conn = Connection::open(board_in(&cfg_b)).unwrap();
    let body: String = wb_conn
        .query_row(
            "SELECT body FROM work_repositories WHERE id = 'repo-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let body_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body_json["identity_key"].as_str(),
        Some(expected_ident.as_str())
    );

    // Verify ledger.sqlite events, pulse_snapshots, and worktree_keys rebound cleanly.
    let ledger_b = Connection::open(canon_b.join(".devcouncil/ledger.sqlite")).unwrap();
    let canon_b_str = canon_b.to_string_lossy().into_owned();
    let events: Vec<(String, Option<String>)> = {
        let mut stmt = ledger_b
            .prepare("SELECT repo_path, worktree_path FROM events ORDER BY ulid")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].0, canon_b_str);
    assert_eq!(events[1].0, canon_b_str);
    assert_eq!(events[1].1.as_deref(), Some(canon_b_str.as_str()));

    let snap_repo: String = ledger_b
        .query_row("SELECT repo_path FROM pulse_snapshots LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(snap_repo, canon_b_str);

    let new_key = worktree_key_hex(&canon_b);
    // Linked worktree's own HEAD watermark ('cafebabe') must win over primary's ('deadbeef').
    let wm_oid: String = ledger_b
        .query_row(
            "SELECT last_entry_oid FROM reflog_watermarks WHERE worktree_key = ?1 AND ref_name = 'HEAD'",
            rusqlite::params![new_key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wm_oid, "cafebabe");

    let wt_cursor: i64 = ledger_b
        .query_row(
            "SELECT byte_offset FROM transcript_cursors WHERE worktree_key = ?1 AND file_key = 'file-wt'",
            rusqlite::params![new_key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wt_cursor, 1024);

    let primary_cursor: i64 = ledger_b
        .query_row(
            "SELECT byte_offset FROM transcript_cursors WHERE worktree_key = ?1 AND file_key = 'file-a'",
            rusqlite::params![new_key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(primary_cursor, 4096);
}

#[test]
fn bare_repo_linked_worktree_rebinds_workbench_without_deriving_primary_root() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();

    let bare = tmp.path().join("host-a/project.git");
    fs::create_dir_all(bare.join("objects")).unwrap();
    fs::create_dir_all(bare.join("refs/heads")).unwrap();
    fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let canon_bare = bare.canonicalize().unwrap();

    let worktree = tmp.path().join("host-a/bare-wt");
    create_linked_worktree(&canon_bare, &worktree, "bare-wt");
    let canon_worktree = worktree.canonicalize().unwrap();

    let cfg_a = tmp.path().join("host-a/profile");
    fs::create_dir_all(&cfg_a).unwrap();
    // Register workbench repo under local:<bare.git>
    {
        let db_path = board_in(&cfg_a);
        let store = dc_store::Store::open(&db_path).unwrap();
        let put_repo = serde_json::json!({
            "id": "repo-bare",
            "request_id": "req-bare-1",
            "expected_revision": 0,
            "name": "bare-demo",
            "identity_key": format!("local:{}", canon_bare.display()),
        });
        store
            .workbench_request("repositories.put", &put_repo.to_string())
            .unwrap();
    }
    // Ledger lives in the linked worktree itself (bare repo has no primary checkout)
    seed_ledger_db(&canon_worktree);

    let archive = tmp.path().join("bare-wt.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: canon_worktree.clone(),
        config_dir: cfg_a,
        output_archive: archive.clone(),
        include_index: false,
    })
    .expect("export from bare repo worktree should succeed");
    assert!(export_rep
        .included_stores
        .contains(&"ledger.sqlite".to_string()));

    let repo_b = tmp.path().join("host-b/dest");
    create_minimal_git_repo(&repo_b);
    let canon_b = repo_b.canonicalize().unwrap();
    let cfg_b = tmp.path().join("host-b/profile");
    fs::create_dir_all(&cfg_b).unwrap();

    import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: canon_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: false,
    })
    .unwrap();

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: canon_worktree,
        new_root: canon_b.clone(),
        old_common_git_dir: Some(canon_bare),
        config_dir: cfg_b.clone(),
    })
    .expect("rebind from bare repo worktree should succeed");
    assert_eq!(rebind_rep.workbench_rows_updated, 1);
    assert_eq!(rebind_rep.ledger_event_rows_updated, 1);

    let expected_ident = format!(
        "local:{}",
        canon_b.join(".git").canonicalize().unwrap().display()
    );
    let wb_conn = Connection::open(board_in(&cfg_b)).unwrap();
    let body: String = wb_conn
        .query_row(
            "SELECT body FROM work_repositories WHERE id = 'repo-bare'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let body_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body_json["identity_key"].as_str(),
        Some(expected_ident.as_str())
    );
}

#[test]
fn rebind_rejects_relative_and_multiline_old_common_git_dir() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    create_minimal_git_repo(&repo);
    let canon = repo.canonicalize().unwrap();
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&cfg).unwrap();

    let rel_err = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon.clone(),
        old_common_git_dir: Some(PathBuf::from("relative/.git")),
        config_dir: cfg.clone(),
    })
    .expect_err("relative --old-common-git-dir must be rejected");
    assert!(rel_err.contains("--old-common-git-dir"), "{rel_err}");

    let nl_err = rebind_workspace(&RebindOptions {
        old_root: canon.clone(),
        new_root: canon,
        old_common_git_dir: Some(PathBuf::from("/tmp/bad\n/.git")),
        config_dir: cfg,
    })
    .expect_err("multiline --old-common-git-dir must be rejected");
    assert!(nl_err.contains("line break"), "{nl_err}");
}

fn seed_campaign_supervisor(
    state_dir: &Path,
    repo_root: &Path,
    dag_id: &str,
    in_repo_wt: &Path,
    external_wt: &Path,
) -> PathBuf {
    use waylode_lib::campaigns::{CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole};
    let mut node_in_repo =
        CampaignNode::new("node-1", "task-1", vec![], "claude", NodeRole::Author);
    node_in_repo.worktree_path = Some(in_repo_wt.to_string_lossy().into_owned());
    let mut node_external = CampaignNode::new(
        "node-2",
        "task-2",
        vec!["node-1".into()],
        "codex",
        NodeRole::Verifier,
    );
    node_external.worktree_path = Some(external_wt.to_string_lossy().into_owned());
    let dag = CampaignDag {
        id: dag_id.to_string(),
        title: "Portable Campaign".to_string(),
        repo_path: repo_root.to_string_lossy().into_owned(),
        base_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
        max_concurrency: 2,
        nodes: vec![node_in_repo, node_external],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_001_000,
    };
    let supervisor = CampaignDagSupervisor::new(dag).unwrap();
    let common_git = repo_root.join(".git").canonicalize().unwrap();
    let dir = waylode_lib::path_layout::repo_records_dir_in(
        state_dir,
        waylode_lib::path_layout::CAMPAIGN_RECORDS,
        &common_git,
    )
    .unwrap();
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{dag_id}.json"));
    fs::write(&file, serde_json::to_vec_pretty(&supervisor).unwrap()).unwrap();
    file
}

fn seed_restack_record(state_dir: &Path, repo_root: &Path, record_id: &str) -> PathBuf {
    let common_git = repo_root.join(".git").canonicalize().unwrap();
    let dir = waylode_lib::path_layout::repo_records_dir_in(
        state_dir,
        waylode_lib::path_layout::RESTACK_RECORDS,
        &common_git,
    )
    .unwrap();
    fs::create_dir_all(&dir).unwrap();
    let payload = serde_json::json!({
        "record": {
            "id": record_id,
            "created_at_ms": 1_700_000_000_000u64,
            "target_branch": "main",
            "snapshot_ref": "refs/gitpulse/ops/1",
            "finished": true,
            "undone": false,
            "by_hand": false,
            "undo_held": false,
            "undo_left": [],
            "interrupted": false,
            "steps": [
                {
                    "branch": "feat-a",
                    "onto": "main",
                    "fork_point": "1111111111111111111111111111111111111111",
                    "old_tip": "2222222222222222222222222222222222222222",
                    "new_tip": "3333333333333333333333333333333333333333",
                    "status": "restacked",
                    "note": null,
                    "settled": []
                }
            ]
        },
        "stack_before": [],
        "pid": 12345u32,
        "pid_start_ns": null,
        "pid_identity": null
    });
    let file = dir.join(format!("{record_id}.json"));
    fs::write(&file, serde_json::to_vec_pretty(&payload).unwrap()).unwrap();
    file
}

#[test]
fn export_import_rebind_round_trips_campaign_and_restack_records() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("host-a/project");
    let cfg_a = tmp.path().join("state-a");
    create_minimal_git_repo(&repo_a);
    fs::create_dir_all(&cfg_a).unwrap();
    let repo_a = repo_a.canonicalize().unwrap();

    let in_repo_wt_a = repo_a.join(".worktrees/wt-1");
    let external_wt = tmp.path().join("external-worktrees/keep-me");
    seed_campaign_supervisor(&cfg_a, &repo_a, "camp-alpha", &in_repo_wt_a, &external_wt);
    seed_restack_record(&cfg_a, &repo_a, "1700000000-1");

    let archive = tmp.path().join("state.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: repo_a.clone(),
        config_dir: cfg_a.clone(),
        output_archive: archive.clone(),
        include_index: false,
    })
    .unwrap();
    assert!(export_rep.ok);
    assert_eq!(export_rep.campaigns_exported, 1);
    assert_eq!(export_rep.restacks_exported, 1);
    assert!(export_rep
        .included_stores
        .contains(&"campaigns".to_string()));
    assert!(export_rep.included_stores.contains(&"restacks".to_string()));

    let repo_b = tmp.path().join("host-b/rebuilt/project");
    let cfg_b = tmp.path().join("state-b");
    create_minimal_git_repo(&repo_b);
    fs::create_dir_all(&cfg_b).unwrap();
    let repo_b = repo_b.canonicalize().unwrap();

    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive.clone(),
        repo_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .unwrap();
    assert!(import_rep.ok);
    assert_eq!(import_rep.campaigns_imported, 1);
    assert_eq!(import_rep.restacks_imported, 1);
    assert!(import_rep
        .restored_stores
        .contains(&"campaigns".to_string()));
    assert!(import_rep.restored_stores.contains(&"restacks".to_string()));

    // Running import again with no_replace: true must refuse to overwrite existing
    // campaign or restack records at the destination key.
    let err = import_workspace(&ImportOptions {
        archive_path: archive.clone(),
        repo_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .unwrap_err();
    assert!(
        err.contains("--no-replace"),
        "expected --no-replace refusal, got: {err}"
    );

    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: repo_a.clone(),
        new_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: None,
    })
    .unwrap();
    assert!(rebind_rep.ok);
    assert_eq!(rebind_rep.campaigns_rebound, 1);
    assert_eq!(rebind_rep.restacks_rebound, 0);

    let git_b = repo_b.join(".git").canonicalize().unwrap();
    let camp_file = waylode_lib::path_layout::repo_records_dir_in(
        &cfg_b,
        waylode_lib::path_layout::CAMPAIGN_RECORDS,
        &git_b,
    )
    .unwrap()
    .join("camp-alpha.json");
    let restack_file = waylode_lib::path_layout::repo_records_dir_in(
        &cfg_b,
        waylode_lib::path_layout::RESTACK_RECORDS,
        &git_b,
    )
    .unwrap()
    .join("1700000000-1.json");
    assert!(camp_file.is_file());
    assert!(restack_file.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&camp_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&restack_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let sup: waylode_lib::campaigns::CampaignDagSupervisor =
        serde_json::from_slice(&fs::read(&camp_file).unwrap()).unwrap();
    assert_eq!(sup.dag.repo_path, repo_b.to_string_lossy());
    assert_eq!(
        sup.dag.nodes[0].worktree_path.as_deref(),
        Some(repo_b.join(".worktrees/wt-1").to_string_lossy().as_ref())
    );
    assert_eq!(
        sup.dag.nodes[1].worktree_path.as_deref(),
        Some(external_wt.to_string_lossy().as_ref()),
        "external worktree_path outside old_root must remain unchanged"
    );
}

#[test]
fn rebind_workspace_moves_campaign_and_restack_records_when_old_root_is_gone() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_old = tmp.path().join("old-location/repo");
    let repo_new = tmp.path().join("new-location/repo");
    let cfg = tmp.path().join("state");
    create_minimal_git_repo(&repo_old);
    fs::create_dir_all(&cfg).unwrap();
    let repo_old_canon = repo_old.canonicalize().unwrap();
    let old_git = repo_old_canon.join(".git").canonicalize().unwrap();

    let in_repo_wt = repo_old_canon.join(".worktrees/lane-1");
    let external_wt = tmp.path().join("outside/lane-ext");
    let old_camp_file = seed_campaign_supervisor(
        &cfg,
        &repo_old_canon,
        "camp-move",
        &in_repo_wt,
        &external_wt,
    );
    let old_restack_file = seed_restack_record(&cfg, &repo_old_canon, "1700000001-2");
    let old_camp_dir = old_camp_file.parent().unwrap().to_path_buf();
    let old_restack_dir = old_restack_file.parent().unwrap().to_path_buf();

    // Move the repository on disk so old_root no longer exists.
    fs::create_dir_all(repo_new.parent().unwrap()).unwrap();
    fs::rename(&repo_old_canon, &repo_new).unwrap();
    assert!(!repo_old_canon.exists());
    let repo_new_canon = repo_new.canonicalize().unwrap();
    let new_git = repo_new_canon.join(".git").canonicalize().unwrap();
    assert_ne!(old_git, new_git);

    let rep = rebind_workspace(&RebindOptions {
        old_root: repo_old_canon.clone(),
        new_root: repo_new_canon.clone(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    })
    .unwrap();
    assert!(rep.ok);
    assert_eq!(rep.campaigns_rebound, 1);
    assert_eq!(rep.restacks_rebound, 1);

    // Old files and empty old hash directories must be gone (zero orphaned records).
    assert!(
        !old_camp_file.exists(),
        "old campaign record must be removed"
    );
    assert!(
        !old_restack_file.exists(),
        "old restack record must be removed"
    );
    assert!(
        !old_camp_dir.exists(),
        "empty old campaign hash dir must be removed"
    );
    assert!(
        !old_restack_dir.exists(),
        "empty old restack hash dir must be removed"
    );

    // New files must exist under the new hash key with rewritten paths.
    let new_camp_file = waylode_lib::path_layout::repo_records_dir_in(
        &cfg,
        waylode_lib::path_layout::CAMPAIGN_RECORDS,
        &new_git,
    )
    .unwrap()
    .join("camp-move.json");
    let new_restack_file = waylode_lib::path_layout::repo_records_dir_in(
        &cfg,
        waylode_lib::path_layout::RESTACK_RECORDS,
        &new_git,
    )
    .unwrap()
    .join("1700000001-2.json");
    assert!(new_camp_file.is_file());
    assert!(new_restack_file.is_file());

    let sup: waylode_lib::campaigns::CampaignDagSupervisor =
        serde_json::from_slice(&fs::read(&new_camp_file).unwrap()).unwrap();
    assert_eq!(sup.dag.repo_path, repo_new_canon.to_string_lossy());
    assert_eq!(
        sup.dag.nodes[0].worktree_path.as_deref(),
        Some(
            repo_new_canon
                .join(".worktrees/lane-1")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(
        sup.dag.nodes[1].worktree_path.as_deref(),
        Some(external_wt.to_string_lossy().as_ref())
    );
}

#[cfg(unix)]
#[test]
fn export_rejects_symlinked_campaign_record() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let cfg = tmp.path().join("state");
    create_minimal_git_repo(&repo);
    fs::create_dir_all(&cfg).unwrap();
    let repo = repo.canonicalize().unwrap();
    let git_dir = repo.join(".git").canonicalize().unwrap();

    let camp_dir = waylode_lib::path_layout::repo_records_dir_in(
        &cfg,
        waylode_lib::path_layout::CAMPAIGN_RECORDS,
        &git_dir,
    )
    .unwrap();
    fs::create_dir_all(&camp_dir).unwrap();
    let outside = tmp.path().join("secret.json");
    fs::write(&outside, "{}").unwrap();
    std::os::unix::fs::symlink(&outside, camp_dir.join("evil.json")).unwrap();

    let err = export_workspace(&ExportOptions {
        repo_root: repo,
        config_dir: cfg,
        output_archive: tmp.path().join("out.tar"),
        include_index: false,
    })
    .unwrap_err();
    assert!(
        err.contains("symbolic link"),
        "expected symlink refusal, got: {err}"
    );
}

#[test]
fn pack_and_unpack_round_trip_campaign_and_restack_records() {
    use waylode_lib::workspace_pack::{
        pack_workspace, unpack_workspace, PackOptions, UnpackOptions,
    };

    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("pack-a/repo");
    let profile_a = tmp.path().join("profile-a");
    create_minimal_git_repo(&repo_a);
    fs::create_dir_all(&profile_a).unwrap();
    let repo_a = repo_a.canonicalize().unwrap();

    let in_repo_wt_a = repo_a.join(".worktrees/wt-pack");
    let external_wt = tmp.path().join("external-wt/untouched");
    seed_campaign_supervisor(
        &profile_a,
        &repo_a,
        "camp-pack",
        &in_repo_wt_a,
        &external_wt,
    );
    seed_restack_record(&profile_a, &repo_a, "1700000002-9");

    let archive = tmp.path().join("workspace.wpack");
    let pack_rep = pack_workspace(&PackOptions {
        repo_path: repo_a.clone(),
        out_path: archive.clone(),
        profile_dir: profile_a.clone(),
        include_refs: false,
    })
    .unwrap();
    assert_eq!(pack_rep.campaigns_packed, 1);
    assert_eq!(pack_rep.restacks_packed, 1);
    assert!(pack_rep
        .entries
        .contains(&"campaigns/camp-pack.json".to_string()));
    assert!(pack_rep
        .entries
        .contains(&"restacks/1700000002-9.json".to_string()));

    let repo_b = tmp.path().join("pack-b/moved/repo");
    let profile_b = tmp.path().join("profile-b");
    create_minimal_git_repo(&repo_b);
    fs::create_dir_all(&profile_b).unwrap();
    let repo_b = repo_b.canonicalize().unwrap();

    let unpack_rep = unpack_workspace(&UnpackOptions {
        archive_path: archive.clone(),
        dest_repo_path: repo_b.clone(),
        profile_dir: profile_b.clone(),
        force: false,
    })
    .unwrap();
    assert_eq!(unpack_rep.campaigns_unpacked, 1);
    assert_eq!(unpack_rep.restacks_unpacked, 1);
    assert_eq!(unpack_rep.campaigns_rebound, 1);

    let git_b = repo_b.join(".git").canonicalize().unwrap();
    let camp_b = waylode_lib::path_layout::repo_records_dir_in(
        &profile_b,
        waylode_lib::path_layout::CAMPAIGN_RECORDS,
        &git_b,
    )
    .unwrap()
    .join("camp-pack.json");
    let restack_b = waylode_lib::path_layout::repo_records_dir_in(
        &profile_b,
        waylode_lib::path_layout::RESTACK_RECORDS,
        &git_b,
    )
    .unwrap()
    .join("1700000002-9.json");
    assert!(camp_b.is_file());
    assert!(restack_b.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&camp_b).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&restack_b).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let sup: waylode_lib::campaigns::CampaignDagSupervisor =
        serde_json::from_slice(&fs::read(&camp_b).unwrap()).unwrap();
    assert_eq!(sup.dag.repo_path, repo_b.to_string_lossy());
    assert_eq!(
        sup.dag.nodes[0].worktree_path.as_deref(),
        Some(repo_b.join(".worktrees/wt-pack").to_string_lossy().as_ref())
    );
    assert_eq!(
        sup.dag.nodes[1].worktree_path.as_deref(),
        Some(external_wt.to_string_lossy().as_ref())
    );

    // Unpacking again with force: false must refuse to overwrite existing campaign/restack records.
    let err = unpack_workspace(&UnpackOptions {
        archive_path: archive.clone(),
        dest_repo_path: repo_b.clone(),
        profile_dir: profile_b.clone(),
        force: false,
    })
    .unwrap_err();
    assert!(
        err.contains("--force"),
        "expected --force refusal, got: {err}"
    );

    // Unpacking again with force: true must succeed.
    let force_rep = unpack_workspace(&UnpackOptions {
        archive_path: archive,
        dest_repo_path: repo_b,
        profile_dir: profile_b,
        force: true,
    })
    .unwrap();
    assert_eq!(force_rep.campaigns_unpacked, 1);
    assert_eq!(force_rep.restacks_unpacked, 1);
}

#[test]
fn unpack_rejects_corrupt_json_and_path_traversal_for_campaign_and_restack_records() {
    use std::io::Write as _;
    use waylode_lib::workspace_pack::{
        unpack_workspace, PackEntry, PackEntryKind, UnpackOptions, WorkspacePackManifest,
    };

    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_b = tmp.path().join("dest-repo");
    let profile_b = tmp.path().join("dest-profile");
    create_minimal_git_repo(&repo_b);
    fs::create_dir_all(&profile_b).unwrap();
    let repo_b = repo_b.canonicalize().unwrap();

    let write_pack = |archive: &Path, kind: PackEntryKind, rel_path: &str, payload: &[u8]| {
        let manifest = WorkspacePackManifest {
            format_version: 1,
            repo_id: "repo:11111111-2222-4333-8444-555555555558".to_owned(),
            repo_name: "dest-repo".to_owned(),
            source_repo_root: "/old/repo".to_owned(),
            source_common_git_dir: Some("/old/repo/.git".to_owned()),
            created_at_unix_secs: 1,
            includes_refs: false,
            entries: vec![PackEntry {
                kind,
                rel_path: rel_path.to_owned(),
                size: payload.len() as u64,
                sha256: sha256_hex(payload),
            }],
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let mut f = fs::File::create(archive).unwrap();
        f.write_all(b"WAYLODE_WORKSPACE_PACK_V1\n").unwrap();
        f.write_all(&(manifest_bytes.len() as u64).to_le_bytes())
            .unwrap();
        f.write_all(&manifest_bytes).unwrap();
        f.write_all(payload).unwrap();
    };

    // 1. Corrupt campaign JSON
    let corrupt_camp = tmp.path().join("corrupt-camp.wpack");
    write_pack(
        &corrupt_camp,
        PackEntryKind::CampaignRecordJson,
        "campaigns/camp-bad.json",
        b"{not valid json",
    );
    let err = unpack_workspace(&UnpackOptions {
        archive_path: corrupt_camp,
        dest_repo_path: repo_b.clone(),
        profile_dir: profile_b.clone(),
        force: false,
    })
    .unwrap_err();
    assert!(err.contains("campaign record"), "got: {err}");

    // 2. Path traversal in restack record rel_path
    let traversal_restack = tmp.path().join("traversal-restack.wpack");
    write_pack(
        &traversal_restack,
        PackEntryKind::RestackRecordJson,
        "restacks/../escape.json",
        b"{}",
    );
    let err = unpack_workspace(&UnpackOptions {
        archive_path: traversal_restack,
        dest_repo_path: repo_b.clone(),
        profile_dir: profile_b.clone(),
        force: false,
    })
    .unwrap_err();
    assert!(err.contains("unsafe"), "got: {err}");

    // Nothing should have been written to destination profile or git dir.
    assert!(!repo_b.join(".git/waylode-repo-id").exists());
    assert!(!profile_b.join("campaigns").exists());
    assert!(!profile_b.join("restacks").exists());
}

#[test]
fn export_import_rebind_roundtrips_campaign_and_restack_sqlite_store() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("host-a").join("repo");
    let repo_b = tmp.path().join("host-b").join("moved-repo");
    let cfg_a = tmp.path().join("cfg-a");
    let cfg_b = tmp.path().join("cfg-b");
    fs::create_dir_all(&cfg_a).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    create_minimal_git_repo(&repo_a);
    create_minimal_git_repo(&repo_b);
    let repo_a = repo_a.canonicalize().unwrap();
    let repo_b = repo_b.canonicalize().unwrap();

    let repo_id =
        waylode_lib::portable_repo_id::ensure_for_checkout(&repo_a).expect("portable_repo_id");
    let db_a = waylode_lib::repo_records_store::db_path_in(&cfg_a);
    let conn = waylode_lib::repo_records_store::open_db(&db_a).unwrap();
    let camp_payload = serde_json::json!({
        "dag": {
            "id": "camp-migrate",
            "title": "Migrate",
            "repo_path": repo_a.to_string_lossy(),
            "base_oid": "a".repeat(40),
            "max_concurrency": 2,
            "nodes": [
                {
                    "id": "n1",
                    "worktree_path": repo_a.join(".worktrees/n1").to_string_lossy()
                }
            ],
            "created_at_ms": 1,
            "updated_at_ms": 2
        }
    })
    .to_string();
    waylode_lib::repo_records_store::put_campaign(
        &conn,
        &repo_id,
        "camp-migrate",
        &camp_payload,
        2,
    )
    .unwrap();
    waylode_lib::repo_records_store::put_restack(
        &conn,
        &repo_id,
        "1000-1",
        r#"{"record":{"id":"1000-1","created_at_ms":1000}}"#,
        1000,
    )
    .unwrap();
    drop(conn);

    let archive = tmp.path().join("records-roundtrip.tar");
    let export_rep = export_workspace(&ExportOptions {
        repo_root: repo_a.clone(),
        config_dir: cfg_a.clone(),
        output_archive: archive.clone(),
        include_index: false,
    })
    .unwrap();
    assert!(
        export_rep
            .included_stores
            .iter()
            .any(|s| s == waylode_lib::repo_records_store::REPO_RECORDS_DB_FILE),
        "expected repo-records.v1.sqlite in {:?}",
        export_rep.included_stores
    );

    // `no_replace: true` must refuse to overwrite an existing profile's repo-records DB.
    let existing_cfg = tmp.path().join("existing-cfg");
    fs::create_dir_all(&existing_cfg).unwrap();
    let existing_db = waylode_lib::repo_records_store::db_path_in(&existing_cfg);
    let _ = waylode_lib::repo_records_store::open_db(&existing_db).unwrap();
    let err = import_workspace(&ImportOptions {
        archive_path: archive.clone(),
        repo_root: repo_b.clone(),
        config_dir: existing_cfg,
        no_replace: true,
    })
    .unwrap_err();
    assert!(
        err.contains(waylode_lib::repo_records_store::REPO_RECORDS_DB_FILE),
        "{err}"
    );

    // Clean import into cfg_b restores both DB and portable_repo_id.
    let import_rep = import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .unwrap();
    assert!(import_rep
        .restored_stores
        .iter()
        .any(|s| s == waylode_lib::repo_records_store::REPO_RECORDS_DB_FILE));
    assert_eq!(
        waylode_lib::portable_repo_id::read_for_checkout(&repo_b).as_deref(),
        Some(repo_id.as_str())
    );

    // Rebind updates repo_path and in-repo worktree_path atomically.
    let rebind_rep = rebind_workspace(&RebindOptions {
        old_root: repo_a,
        new_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: None,
    })
    .unwrap();
    assert!(rebind_rep.ok);
    assert_eq!(rebind_rep.campaign_rows_updated, 1);

    let db_b = waylode_lib::repo_records_store::db_path_in(&cfg_b);
    let conn_b = waylode_lib::repo_records_store::open_db(&db_b).unwrap();
    let raw = waylode_lib::repo_records_store::get_campaign(&conn_b, &repo_id, "camp-migrate")
        .unwrap()
        .expect("campaign must survive roundtrip");
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed["dag"]["repo_path"].as_str().unwrap(),
        repo_b.to_string_lossy()
    );
    assert_eq!(
        parsed["dag"]["nodes"][0]["worktree_path"].as_str().unwrap(),
        repo_b.join(".worktrees/n1").to_string_lossy()
    );
    assert!(
        waylode_lib::repo_records_store::has_restack(&conn_b, &repo_id, "1000-1").unwrap(),
        "restack record must survive roundtrip"
    );
}

/// The records store of `config_dir`, opened as Waylode opens it.
fn records_store(config_dir: &Path) -> rusqlite::Connection {
    use waylode_lib::repo_records_store::{db_path_in, open_db};
    open_db(&db_path_in(config_dir)).unwrap()
}

/// `dag.repo_path` of a stored campaign.
fn stored_campaign_root(conn: &rusqlite::Connection, repo_id: &str, id: &str) -> Option<String> {
    let raw = waylode_lib::repo_records_store::get_campaign(conn, repo_id, id).unwrap()?;
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    Some(value["dag"]["repo_path"].as_str().unwrap().to_owned())
}

/// A store takes in the files found by the old path, which no later open would look for,
/// and a campaign of its own with the same ID stops the rebind with nothing changed.
#[test]
fn rebind_takes_unimported_records_into_the_store_and_refuses_a_collision() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let (repo_old, repo_new) = (tmp.path().join("old/repo"), tmp.path().join("new/repo"));
    let cfg = tmp.path().join("state");
    create_minimal_git_repo(&repo_old);
    fs::create_dir_all(&cfg).unwrap();
    let repo_old = repo_old.canonicalize().unwrap();
    let outside = tmp.path().join("outside");
    let campaign =
        seed_campaign_supervisor(&cfg, &repo_old, "camp-1", &repo_old.join("wt"), &outside);
    let restack = seed_restack_record(&cfg, &repo_old, "1700000001-2");
    let repo_id = waylode_lib::portable_repo_id::ensure_for_checkout(&repo_old).unwrap();
    let conn = records_store(&cfg);
    let other = r#"{"dag":{"repo_path":"/elsewhere"}}"#;
    waylode_lib::repo_records_store::put_campaign(&conn, &repo_id, "camp-1", other, 1).unwrap();

    fs::create_dir_all(repo_new.parent().unwrap()).unwrap();
    fs::rename(&repo_old, &repo_new).unwrap();
    let repo_new = repo_new.canonicalize().unwrap();
    let options = RebindOptions {
        old_root: repo_old,
        new_root: repo_new.clone(),
        config_dir: cfg.clone(),
        old_common_git_dir: None,
    };
    let error = rebind_workspace(&options).unwrap_err();
    assert!(error.contains("camp-1"), "{error}");
    assert_eq!(
        stored_campaign_root(&conn, &repo_id, "camp-1").as_deref(),
        Some("/elsewhere")
    );
    assert!(campaign.is_file() && restack.is_file());

    conn.execute("DELETE FROM campaigns", []).unwrap();
    drop(conn);
    let report = rebind_workspace(&options).unwrap();
    assert_eq!((report.campaigns_rebound, report.restacks_rebound), (1, 1));
    let conn = records_store(&cfg);
    assert_eq!(
        stored_campaign_root(&conn, &repo_id, "camp-1").as_deref(),
        repo_new.to_str()
    );
    let has_restack = waylode_lib::repo_records_store::has_restack;
    assert!(has_restack(&conn, &repo_id, "1700000001-2").unwrap());
    assert!(
        campaign.is_file() && restack.is_file(),
        "originals are kept"
    );

    // Taken in once: a record removed since does not come back.
    conn.execute("DELETE FROM restacks", []).unwrap();
    drop(conn);
    let report = rebind_workspace(&options).unwrap();
    assert_eq!((report.campaigns_rebound, report.restacks_rebound), (0, 0));
    assert!(!has_restack(&records_store(&cfg), &repo_id, "1700000001-2").unwrap());
}

/// Records at the old path belong to the repository that is still there.
#[test]
fn rebind_leaves_the_records_of_a_repository_still_at_the_old_root() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let (repo_old, repo_new) = (tmp.path().join("old/repo"), tmp.path().join("new/repo"));
    let cfg = tmp.path().join("state");
    create_minimal_git_repo(&repo_old);
    create_minimal_git_repo(&repo_new);
    fs::create_dir_all(&cfg).unwrap();
    let repo_old = repo_old.canonicalize().unwrap();
    let restack = seed_restack_record(&cfg, &repo_old, "1700000001-2");
    let report = rebind_workspace(&RebindOptions {
        old_root: repo_old,
        new_root: repo_new,
        config_dir: cfg,
        old_common_git_dir: None,
    })
    .unwrap();
    assert_eq!(report.restacks_rebound, 0);
    assert_eq!(report.records_left_at_old_root, 1);
    assert!(restack.is_file());
}

/// An archive carries the files that the store has not imported, and only those: the
/// originals of imported ones would bring back what was removed since.
#[test]
fn export_carries_unimported_records_and_import_puts_them_in_the_store() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let (repo_a, repo_b) = (tmp.path().join("a/repo"), tmp.path().join("b/repo"));
    let (cfg_a, cfg_b) = (tmp.path().join("cfg-a"), tmp.path().join("cfg-b"));
    for dir in [&repo_a, &repo_b] {
        create_minimal_git_repo(dir);
    }
    for dir in [&cfg_a, &cfg_b] {
        fs::create_dir_all(dir).unwrap();
    }
    let repo_a = repo_a.canonicalize().unwrap();
    let repo_b = repo_b.canonicalize().unwrap();
    let id_a = waylode_lib::portable_repo_id::ensure_for_checkout(&repo_a).unwrap();
    let id_b = waylode_lib::portable_repo_id::ensure_for_checkout(&repo_b).unwrap();
    assert_ne!(id_a, id_b);

    let imported = seed_restack_record(&cfg_a, &repo_a, "1700000001-1");
    let key = imported.parent().unwrap().file_name().unwrap();
    records_store(&cfg_a)
        .execute(
            "INSERT INTO legacy_imports (repo_id, kind, legacy_key, imported_at_ms)
             VALUES (?1, 'restacks', ?2, 1)",
            [id_a.as_str(), key.to_str().unwrap()],
        )
        .unwrap();
    seed_campaign_supervisor(
        &cfg_a,
        &repo_a,
        "camp-1",
        &repo_a.join("wt"),
        &tmp.path().join("outside"),
    );

    let archive = tmp.path().join("records.tar");
    let export = export_workspace(&ExportOptions {
        repo_root: repo_a.clone(),
        config_dir: cfg_a.clone(),
        output_archive: archive.clone(),
        include_index: false,
    })
    .unwrap();
    assert_eq!(
        (export.campaigns_exported, export.restacks_exported),
        (1, 0)
    );

    // The destination keeps the ID it has, and the records are stored under it.
    let import = import_workspace(&ImportOptions {
        archive_path: archive,
        repo_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        no_replace: true,
    })
    .unwrap();
    assert_eq!(import.campaigns_imported, 1);
    assert_eq!(
        waylode_lib::portable_repo_id::read_for_checkout(&repo_b),
        Some(id_b.clone())
    );
    let conn = records_store(&cfg_b);
    assert!(stored_campaign_root(&conn, &id_b, "camp-1").is_some());
    assert!(stored_campaign_root(&conn, &id_a, "camp-1").is_none());
    drop(conn);

    let report = rebind_workspace(&RebindOptions {
        old_root: repo_a,
        new_root: repo_b.clone(),
        config_dir: cfg_b.clone(),
        old_common_git_dir: None,
    })
    .unwrap();
    assert_eq!(report.campaign_rows_updated, 1);
    assert_eq!(
        stored_campaign_root(&records_store(&cfg_b), &id_b, "camp-1").as_deref(),
        repo_b.to_str()
    );
}

/// A pack of files only, unpacked where a store already is, goes into that store, and the
/// records the repository had there follow it to the archive's ID.
#[test]
fn unpack_adds_records_to_the_store_that_is_there() {
    use waylode_lib::repo_records_store::{has_restack, put_restack};
    use waylode_lib::workspace_pack::{
        pack_workspace, unpack_workspace, PackOptions, UnpackOptions,
    };
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let (repo_a, repo_b) = (tmp.path().join("a/repo"), tmp.path().join("b/repo"));
    let (cfg_a, cfg_b) = (tmp.path().join("cfg-a"), tmp.path().join("cfg-b"));
    for dir in [&repo_a, &repo_b] {
        create_minimal_git_repo(dir);
    }
    for dir in [&cfg_a, &cfg_b] {
        fs::create_dir_all(dir).unwrap();
    }
    let repo_a = repo_a.canonicalize().unwrap();
    let repo_b = repo_b.canonicalize().unwrap();
    let outside = tmp.path().join("outside");
    seed_campaign_supervisor(&cfg_a, &repo_a, "camp-1", &repo_a.join("wt"), &outside);
    let id_a = waylode_lib::portable_repo_id::ensure_for_checkout(&repo_a).unwrap();
    let id_b = waylode_lib::portable_repo_id::ensure_for_checkout(&repo_b).unwrap();
    let conn = records_store(&cfg_b);
    put_restack(&conn, &id_b, "1000-1", "{}", 1000).unwrap();
    drop(conn);

    let archive = tmp.path().join("records.wpack");
    let pack = pack_workspace(&PackOptions {
        repo_path: repo_a,
        out_path: archive.clone(),
        profile_dir: cfg_a,
        include_refs: false,
    })
    .unwrap();
    assert_eq!(pack.campaigns_packed, 1);
    let unpack = unpack_workspace(&UnpackOptions {
        archive_path: archive,
        dest_repo_path: repo_b.clone(),
        profile_dir: cfg_b.clone(),
        force: false,
    })
    .unwrap();
    assert_eq!(unpack.campaigns_unpacked, 1);
    let conn = records_store(&cfg_b);
    assert_eq!(
        stored_campaign_root(&conn, &id_a, "camp-1").as_deref(),
        repo_b.to_str()
    );
    assert!(has_restack(&conn, &id_a, "1000-1").unwrap());
}
