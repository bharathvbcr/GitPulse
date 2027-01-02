// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Offline workspace archive export, import, and host-path rebinding.
//!
//! Enables migrating Waylode VM state (`workbench.sqlite`, `ledger.sqlite`,
//! `terminal-sessions.v1.sqlite` / legacy `terminal-sessions.v1.jsonl`,
//! `repo-records.v1.sqlite` and the campaign and restack files it has not imported yet,
//! `stack_lease.json` + its base snapshot,
//! and `devmap.sqlite`) across VM rebuilds or
//! root-path moves completely offline with zero network calls and zero Labs
//! entitlement checks.
//!
//! A stack lease's base is wherever devmap-query's lease format puts it: a
//! Format-3 lease names a shared, sealed, content-addressed blob under
//! `<common_git_dir>/devmap/bases/blobs/<sha256>/` (with `manifest.json`, and a
//! `bases/leases/` registry record that keeps garbage collection off it); a
//! legacy Format-2 lease keeps a private copy in `<state>/codeintel/stack/`.
//! Both are carried, verified against the lease, and rebound.
//!
//! All rewrites are staged in a private temporary directory, validated for
//! schema compatibility, checksums, SQLite integrity, and private directory
//! ownership, and swapped into place atomically only after every check passes.

use devmap_extract::paths::{registered_common_git_dir, stack_lease_path};
use devmap_query::stacked::{
    base_blob_dir, bases_blobs_dir, bases_root_dir, lease_registry_path, BaseLeaseRecord,
    BaseManifest, FileRecord, StackLease, BASES_LOCK_WAIT, STACK_FORMAT_VERSION,
    STACK_FORMAT_VERSION_V2,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current portable archive manifest format version.
pub const ARCHIVE_FORMAT_VERSION: u32 = 1;
const MANIFEST_ENTRY_NAME: &str = "manifest.json";
const MAX_ARCHIVE_ENTRIES: usize = 4096;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// The newest `workbench.sqlite` schema this rebind knows how to carry. Only
/// `work_repositories` holds paths, and it fails closed on any column it does not
/// recognise. Moving this is a review of what the new schema stores, not a stamp
/// bump: `a_vendored_workbench_schema_is_one_this_rebind_has_reviewed` fails when
/// the vendored `WORKBENCH_SCHEMA` moves past it. 20 added no workbench table.
const MAX_SUPPORTED_WORKBENCH_VERSION: i64 = 20;
const EXPECTED_TERMINAL_LEDGER_VERSION: u64 = 1;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Public options and reports
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub repo_root: PathBuf,
    pub config_dir: PathBuf,
    pub output_archive: PathBuf,
    /// Whether to carry the code index (the DevMap store, and a stacked worktree's base
    /// and delta). It can be rebuilt from the repository, and a large repository's is
    /// over the archive's limit for one file.
    pub include_index: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportReport {
    pub ok: bool,
    pub archive_path: String,
    pub source_repo_root: String,
    pub entries_exported: usize,
    pub total_bytes: u64,
    pub included_stores: Vec<String>,
    /// Campaign files carried because the records store had not imported them yet. Those
    /// it has travel in `repo-records.v1.sqlite`, and are not counted here.
    #[serde(default)]
    pub campaigns_exported: usize,
    #[serde(default)]
    pub restacks_exported: usize,
}

#[derive(Clone, Debug)]
pub struct ImportOptions {
    pub archive_path: PathBuf,
    pub repo_root: PathBuf,
    pub config_dir: PathBuf,
    /// Refuse the whole import when a store it would write is already there, or when
    /// the profile has a task board or terminal history, carried or not. Those two hold
    /// every repository's rows: replacing them drops the others', and the rebind that
    /// follows an import would move the rows of this host's repository at the old path.
    /// A failed import then takes back what it wrote, so it can be run again.
    pub no_replace: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportReport {
    pub ok: bool,
    pub archive_path: String,
    pub repo_root: String,
    pub source_repo_root: String,
    pub entries_imported: usize,
    pub restored_stores: Vec<String>,
    /// Approvals the archive held, none of which was read or stored.
    pub trust_entries_ignored: usize,
    /// Campaign files the archive carried beside `repo-records.v1.sqlite`.
    #[serde(default)]
    pub campaigns_imported: usize,
    #[serde(default)]
    pub restacks_imported: usize,
}

#[derive(Clone, Debug)]
pub struct RebindOptions {
    pub old_root: PathBuf,
    pub new_root: PathBuf,
    pub config_dir: PathBuf,
    /// Common Git directory of the checkout on the source host. Needed when that
    /// checkout was a linked worktree: `workbench.sqlite` names the family by
    /// `local:<common_git_dir>`, and family `ledger.sqlite` rows may name the
    /// primary checkout instead of `old_root`.
    pub old_common_git_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RebindReport {
    pub ok: bool,
    pub old_root: String,
    pub new_root: String,
    pub workbench_rows_updated: usize,
    pub ledger_event_rows_updated: usize,
    pub ledger_snapshot_rows_updated: usize,
    pub ledger_worktree_keys_updated: usize,
    pub terminal_rows_updated: usize,
    /// Campaigns in `repo-records.v1.sqlite` whose paths were rewritten.
    #[serde(default)]
    pub campaign_rows_updated: usize,
    pub stack_lease_rebound: bool,
    pub devmap_stores_rebound: usize,
    /// Campaign files, not yet in `repo-records.v1.sqlite`, moved or rewritten.
    #[serde(default)]
    pub campaigns_rebound: usize,
    /// Campaign and restack files found by the old path and left there, because that path
    /// still has a repository of its own.
    #[serde(default)]
    pub records_left_at_old_root: usize,
    #[serde(default)]
    pub restacks_rebound: usize,
}

// ---------------------------------------------------------------------------
// Archive manifest types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    WorkbenchSqlite,
    LedgerSqlite,
    TerminalSessionsSqlite,
    TerminalSessionsJsonl,
    RepoRecordsSqlite,
    StackLeaseJson,
    StackBaseSqlite,
    StackBaseCsr,
    /// A Format-3 base blob's `manifest.json` (devmap-query's `BaseManifest`).
    StackBaseManifest,
    StackDeltaSqlite,
    DevmapSqlite,
    /// An approval, in archives written before 2026-12-22. Never installed.
    TrustRecord,
    /// A Campaign DAG supervisor file (`<state_dir>/campaigns/<repo-key>/<id>.json`) that
    /// `repo-records.v1.sqlite` had not imported yet.
    CampaignRecordJson,
    /// A post-land restack record (`<state_dir>/restacks/<repo-key>/<id>.json`), likewise.
    RestackRecordJson,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestEntry {
    pub archive_path: String,
    pub kind: StoreKind,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaVersions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_writer: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devmap: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_format: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_sessions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_records: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveManifest {
    pub format_version: u32,
    pub exported_at_unix: u64,
    pub source_repo_root: String,
    /// Canonical common Git directory of the exported checkout, so a linked
    /// worktree keeps its family identity across hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_common_git_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devmap_rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_lease_rel_path: Option<String>,
    #[serde(default)]
    pub schema_versions: SchemaVersions,
    pub entries: Vec<ManifestEntry>,
}

// ---------------------------------------------------------------------------
// RAII private staging directory
// ---------------------------------------------------------------------------

struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    fn create(parent: &Path, label: &str) -> Result<Self, String> {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create staging parent {}: {e}", parent.display()))?;
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!(".waylode-{label}-{pid}-{seq}"));
        fs::create_dir(&dir)
            .map_err(|e| format!("cannot create staging directory {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("cannot restrict staging directory {}: {e}", dir.display()))?;
        }
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/// Exports all present Waylode workspace stores for `opts.repo_root` and
/// `opts.config_dir` into a portable, checksum-verified offline archive.
pub fn export_workspace(opts: &ExportOptions) -> Result<ExportReport, String> {
    let repo_root = canonicalize_git_repo(&opts.repo_root)?;
    let repo_root_str = path_to_utf8(&repo_root, "repository root")?;
    let common_git_dir = resolve_common_git_dir_offline(&repo_root)?;
    let common_git_dir_str = path_to_utf8(&common_git_dir, "common git dir")?;

    let archive_parent = opts
        .output_archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = StagingDir::create(archive_parent, "export-stage")?;

    let mut manifest = ArchiveManifest {
        format_version: ARCHIVE_FORMAT_VERSION,
        exported_at_unix: now_unix_secs(),
        source_repo_root: repo_root_str.clone(),
        source_common_git_dir: Some(common_git_dir_str),
        source_repo_id: crate::portable_repo_id::read_for_common_dir(&common_git_dir),
        devmap_rel_path: None,
        stack_lease_rel_path: None,
        schema_versions: SchemaVersions::default(),
        entries: Vec::new(),
    };

    // Map archive_path -> staged local file path to bundle.
    let mut staged_files: Vec<(String, PathBuf)> = Vec::new();
    let mut included_stores: Vec<String> = Vec::new();

    // 1. workbench.sqlite
    let workbench_src = crate::workbench::board_adoption::settled_board_in(&opts.config_dir)?;
    if workbench_src.is_file() {
        let staged = staging.path().join("workbench.sqlite");
        snapshot_sqlite(&workbench_src, &staged)?;
        verify_sqlite_integrity(&staged)?;
        let ver = read_workbench_version(&staged)?;
        manifest.schema_versions.workbench = Some(ver);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "profile/workbench.sqlite".to_string(),
            kind: StoreKind::WorkbenchSqlite,
            size_bytes,
            sha256,
        });
        staged_files.push(("profile/workbench.sqlite".to_string(), staged));
        included_stores.push("workbench.sqlite".to_string());
    }

    // 2. ledger.sqlite
    // The family ledger is anchored at the primary checkout; fall back to
    // `repo_root` when exporting a bare-repo worktree or a worktree with its
    // own local ledger.
    let ledger_src = primary_root_from_common_git_dir(&common_git_dir)
        .map(|primary_root| primary_root.join(".devcouncil").join("ledger.sqlite"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| repo_root.join(".devcouncil").join("ledger.sqlite"));
    if ledger_src.is_file() {
        let staged = staging.path().join("ledger.sqlite");
        snapshot_sqlite(&ledger_src, &staged)?;
        verify_sqlite_integrity(&staged)?;
        let ver = read_sqlite_user_version(&staged)?;
        manifest.schema_versions.ledger_writer = Some(ver);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "repo/ledger.sqlite".to_string(),
            kind: StoreKind::LedgerSqlite,
            size_bytes,
            sha256,
        });
        staged_files.push(("repo/ledger.sqlite".to_string(), staged));
        included_stores.push("ledger.sqlite".to_string());
    }

    // 3. terminal-sessions.v1.sqlite (or legacy terminal-sessions.v1.jsonl)
    let term_db_src = opts
        .config_dir
        .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
    let term_jsonl_src = opts
        .config_dir
        .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
    if term_db_src.is_file() {
        let staged = staging
            .path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        snapshot_sqlite(&term_db_src, &staged)?;
        verify_sqlite_integrity(&staged)?;
        crate::terminal::session_ledger::validate_sqlite_session_ledger(&staged)?;
        manifest.schema_versions.terminal_sessions = Some(EXPECTED_TERMINAL_LEDGER_VERSION);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "profile/terminal-sessions.v1.sqlite".to_string(),
            kind: StoreKind::TerminalSessionsSqlite,
            size_bytes,
            sha256,
        });
        staged_files.push(("profile/terminal-sessions.v1.sqlite".to_string(), staged));
        included_stores.push(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE.to_string());
    } else if term_jsonl_src.is_file() {
        let staged = staging
            .path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
        fs::copy(&term_jsonl_src, &staged)
            .map_err(|e| format!("cannot copy {}: {e}", term_jsonl_src.display()))?;
        validate_terminal_sessions_jsonl(&staged)?;
        manifest.schema_versions.terminal_sessions = Some(EXPECTED_TERMINAL_LEDGER_VERSION);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "profile/terminal-sessions.v1.jsonl".to_string(),
            kind: StoreKind::TerminalSessionsJsonl,
            size_bytes,
            sha256,
        });
        staged_files.push(("profile/terminal-sessions.v1.jsonl".to_string(), staged));
        included_stores.push(crate::terminal::session_ledger::SESSION_LEDGER_FILE.to_string());
    }

    // 3b. repo-records.v1.sqlite (unified campaign DAGs and restack rollback records)
    let mut staged_store: Option<PathBuf> = None;
    if let Some(repo_records_src) = crate::repo_records_store::store_in(&opts.config_dir) {
        let staged = staging
            .path()
            .join(crate::repo_records_store::REPO_RECORDS_DB_FILE);
        snapshot_sqlite(&repo_records_src, &staged)?;
        verify_sqlite_integrity(&staged)?;
        let ver = crate::repo_records_store::validate_sqlite_store(&staged)?;
        manifest.schema_versions.repo_records = Some(ver);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "profile/repo-records.v1.sqlite".to_string(),
            kind: StoreKind::RepoRecordsSqlite,
            size_bytes,
            sha256,
        });
        staged_store = Some(staged.clone());
        staged_files.push(("profile/repo-records.v1.sqlite".to_string(), staged));
        included_stores.push(crate::repo_records_store::REPO_RECORDS_DB_FILE.to_string());
    }

    // 4. stack_lease.json + its base (base.sqlite, the CSR sidecar when the lease
    //    declares one, and for Format 3 the blob's manifest.json), optional delta.sqlite
    let lease_src = stack_lease_path(&repo_root);
    if opts.include_index && lease_src.is_file() {
        let lease = read_stack_lease(&lease_src)?;
        let base = locate_stack_base(&lease, &lease_src, &repo_root)?;
        let live = LiveStackBase::find(&lease, &base)?;
        manifest.schema_versions.stack_format = Some(lease.format_version);
        let rel = lease_src
            .strip_prefix(&repo_root)
            .map_err(|e| format!("stack lease is not inside repo root: {e}"))?;
        manifest.stack_lease_rel_path = Some(rel_path_to_posix(rel)?);

        let staged_lease = staging.path().join("stack_lease.json");
        fs::copy(&lease_src, &staged_lease)
            .map_err(|e| format!("cannot copy {}: {e}", lease_src.display()))?;
        let (size_bytes, sha256) = hash_file(&staged_lease)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "repo/stack/stack_lease.json".to_string(),
            kind: StoreKind::StackLeaseJson,
            size_bytes,
            sha256,
        });
        staged_files.push(("repo/stack/stack_lease.json".to_string(), staged_lease));

        // Stage copies, then verify the copies: what ships is what was checked.
        let staged_base = staging.path().join("base.sqlite");
        fs::copy(&live.base, &staged_base)
            .map_err(|e| format!("cannot copy {}: {e}", live.base.display()))?;
        let staged_csr = match &live.csr {
            Some(src) => {
                let dst = staging.path().join("base.sqlite.csr");
                fs::copy(src, &dst).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
                Some(dst)
            }
            None => None,
        };
        let staged_blob_manifest = match &live.manifest {
            Some(src) => {
                let dst = staging.path().join("base-manifest.json");
                fs::copy(src, &dst).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
                Some(dst)
            }
            None => None,
        };
        verify_stack_base(
            &lease,
            &StackBaseFiles {
                base: &staged_base,
                csr: staged_csr.as_deref(),
                manifest: staged_blob_manifest.as_deref(),
            },
        )
        .map_err(|e| {
            format!(
                "refusing to export stack lease {}: {e}",
                lease_src.display()
            )
        })?;
        for (archive_path, kind, staged) in [
            (
                STACK_BASE_ARCHIVE_PATH,
                StoreKind::StackBaseSqlite,
                Some(staged_base),
            ),
            (STACK_CSR_ARCHIVE_PATH, StoreKind::StackBaseCsr, staged_csr),
            (
                STACK_MANIFEST_ARCHIVE_PATH,
                StoreKind::StackBaseManifest,
                staged_blob_manifest,
            ),
        ] {
            let Some(staged) = staged else { continue };
            let (size_bytes, sha256) = hash_file(&staged)?;
            manifest.entries.push(ManifestEntry {
                archive_path: archive_path.to_string(),
                kind,
                size_bytes,
                sha256,
            });
            staged_files.push((archive_path.to_string(), staged));
        }

        let lease_parent = lease_src
            .parent()
            .ok_or_else(|| "stack lease has no parent directory".to_string())?;

        let delta_src = lease_parent.join("delta.sqlite");
        if delta_src.is_file() {
            let staged_delta = staging.path().join("delta.sqlite");
            snapshot_sqlite(&delta_src, &staged_delta)?;
            verify_sqlite_integrity(&staged_delta)?;
            let (size_bytes, sha256) = hash_file(&staged_delta)?;
            manifest.entries.push(ManifestEntry {
                archive_path: "repo/stack/delta.sqlite".to_string(),
                kind: StoreKind::StackDeltaSqlite,
                size_bytes,
                sha256,
            });
            staged_files.push(("repo/stack/delta.sqlite".to_string(), staged_delta));
        }
        included_stores.push("stack_lease.json".to_string());
    }

    // 5. devmap.sqlite
    let index = opts
        .include_index
        .then(|| find_devmap_sqlite(&repo_root))
        .flatten();
    if let Some((devmap_src, rel_posix)) = index {
        let staged = staging.path().join("devmap.sqlite");
        snapshot_sqlite(&devmap_src, &staged)?;
        devmap_store::seed::verify_staged_integrity(&staged)
            .map_err(|e| format!("devmap.sqlite failed integrity check: {e}"))?;
        let ver = read_devmap_schema_version(&staged)?;
        manifest.schema_versions.devmap = Some(ver);
        manifest.devmap_rel_path = Some(rel_posix);
        let (size_bytes, sha256) = hash_file(&staged)?;
        manifest.entries.push(ManifestEntry {
            archive_path: "repo/devmap.sqlite".to_string(),
            kind: StoreKind::DevmapSqlite,
            size_bytes,
            sha256,
        });
        staged_files.push(("repo/devmap.sqlite".to_string(), staged));
        included_stores.push("devmap.sqlite".to_string());
    }

    // 6. Campaign and restack files that the store above has not imported yet
    let mut loose_exported = [0usize; 2];
    {
        let store = match (&staged_store, &manifest.source_repo_id) {
            (Some(staged), Some(id)) => Some((
                crate::repo_records_store::open_read_only(staged)?,
                id.clone(),
            )),
            _ => None,
        };
        let store = store.as_ref().map(|(conn, id)| (conn, id.as_str()));
        for (kind, exported) in LooseKind::ALL.into_iter().zip(&mut loose_exported) {
            let dir = crate::path_layout::repo_records_dir_in(
                &opts.config_dir,
                kind.folder(),
                &common_git_dir,
            )?;
            let records = unimported_records(kind, &dir, store, true)?;
            for record in &records {
                let staged = stage_record(staging.path(), kind, "", record)?;
                let (size_bytes, sha256) = hash_file(&staged)?;
                let archive_path = format!("profile/{}/{}", kind.folder(), record.filename);
                manifest.entries.push(ManifestEntry {
                    archive_path: archive_path.clone(),
                    kind: match kind {
                        LooseKind::Campaign => StoreKind::CampaignRecordJson,
                        LooseKind::Restack => StoreKind::RestackRecordJson,
                    },
                    size_bytes,
                    sha256,
                });
                staged_files.push((archive_path, staged));
            }
            if !records.is_empty() {
                included_stores.push(kind.folder().to_string());
            }
            *exported = records.len();
        }
    }
    let [campaigns_exported, restacks_exported] = loose_exported;

    // Write manifest.json into staging, then pack into a temporary tar archive
    // beside opts.output_archive and atomically rename into place.
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("failed to serialize archive manifest: {e}"))?;
    let manifest_path = staging.path().join(MANIFEST_ENTRY_NAME);
    fs::write(&manifest_path, &manifest_bytes)
        .map_err(|e| format!("failed to write staged manifest: {e}"))?;

    let tmp_archive = staging.path().join("archive.tar");
    {
        let mut out = File::create(&tmp_archive)
            .map_err(|e| format!("cannot create temporary archive: {e}"))?;
        write_tar_entry(&mut out, MANIFEST_ENTRY_NAME, &manifest_path)?;
        for (archive_path, local_path) in &staged_files {
            write_tar_entry(&mut out, archive_path, local_path)?;
        }
        finish_tar(&mut out)?;
        out.sync_all()
            .map_err(|e| format!("cannot sync temporary archive: {e}"))?;
    }

    let total_bytes = fs::metadata(&tmp_archive)
        .map_err(|e| format!("cannot stat temporary archive: {e}"))?
        .len();
    let mut packed =
        File::open(&tmp_archive).map_err(|e| format!("cannot open the new archive: {e}"))?;
    crate::fs_entry::install_inside(
        archive_parent,
        &archive_parent.join(
            opts.output_archive
                .file_name()
                .ok_or("the output archive needs a file name")?,
        ),
        &mut packed,
        Some(0o600),
    )?;

    Ok(ExportReport {
        ok: true,
        archive_path: opts.output_archive.to_string_lossy().into_owned(),
        source_repo_root: repo_root_str,
        entries_exported: manifest.entries.len(),
        total_bytes,
        included_stores,
        campaigns_exported,
        restacks_exported,
    })
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

/// Verifies archive checksums and SQLite integrity in a private staging
/// directory, then atomically installs the restored workspace stores onto the
/// destination VM. Leaves live state untouched if any check fails.
pub fn import_workspace(opts: &ImportOptions) -> Result<ImportReport, String> {
    let repo_root = canonicalize_git_repo(&opts.repo_root)?;
    let repo_root_str = path_to_utf8(&repo_root, "repository root")?;

    let stage_parent = opts
        .config_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = StagingDir::create(stage_parent, "import-stage")?;

    // 1. Read & unpack tar archive into staging with strict validation.
    let extracted = extract_tar_archive(&opts.archive_path, staging.path())?;

    // 2. Parse manifest.json and verify format_version.
    let manifest_file = extracted
        .get(MANIFEST_ENTRY_NAME)
        .ok_or_else(|| "archive is missing manifest.json".to_string())?;
    let manifest_meta =
        fs::metadata(manifest_file).map_err(|e| format!("cannot stat extracted manifest: {e}"))?;
    if manifest_meta.len() > MAX_MANIFEST_BYTES {
        return Err("archive manifest.json exceeds maximum allowed size".to_string());
    }
    let manifest_bytes =
        fs::read(manifest_file).map_err(|e| format!("cannot read extracted manifest: {e}"))?;
    let manifest: ArchiveManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("corrupt archive manifest.json: {e}"))?;
    if manifest.format_version != ARCHIVE_FORMAT_VERSION {
        return Err(format!(
            "unsupported archive format_version {} (expected {ARCHIVE_FORMAT_VERSION})",
            manifest.format_version
        ));
    }
    if let Some(ref repo_id) = manifest.source_repo_id {
        if !crate::portable_repo_id::is_valid(repo_id) {
            return Err(format!(
                "archive contains invalid source_repo_id {repo_id:?}"
            ));
        }
    }

    // 3. Verify every manifest entry exists, matches size + sha256, and there
    //    are no unmanifested extra files in the archive.
    let mut expected_paths: HashSet<&str> = HashSet::with_capacity(manifest.entries.len() + 1);
    expected_paths.insert(MANIFEST_ENTRY_NAME);
    for entry in &manifest.entries {
        if !expected_paths.insert(entry.archive_path.as_str()) {
            return Err(format!(
                "duplicate manifest entry for {}",
                entry.archive_path
            ));
        }
        let local = extracted
            .get(&entry.archive_path)
            .ok_or_else(|| format!("archive is missing manifested file {}", entry.archive_path))?;
        let (actual_size, actual_sha) = hash_file(local)?;
        if actual_size != entry.size_bytes {
            return Err(format!(
                "size mismatch for {} (manifest {} bytes, actual {} bytes)",
                entry.archive_path, entry.size_bytes, actual_size
            ));
        }
        if actual_sha != entry.sha256 {
            return Err(format!(
                "checksum mismatch for {} (expected {}, got {actual_sha})",
                entry.archive_path, entry.sha256
            ));
        }
    }
    for archive_path in extracted.keys() {
        if !expected_paths.contains(archive_path.as_str()) {
            return Err(format!("archive contains unmanifested file {archive_path}"));
        }
    }

    // 4. Validate integrity and format of every staged store BEFORE touching
    //    any live destination file.
    let common_git_dir = resolve_common_git_dir_offline(&repo_root)?;
    let record_dst_dir = |kind: LooseKind| {
        crate::path_layout::repo_records_dir_in(&opts.config_dir, kind.folder(), &common_git_dir)
    };
    let mut staged_store: Option<PathBuf> = None;
    let mut loose: Vec<(LooseKind, LooseRecord, PathBuf)> = Vec::new();

    let mut install_plan: Vec<(PathBuf, PathBuf, Option<u32>, bool)> = Vec::new();
    let mut restored_stores: Vec<String> = Vec::new();
    let mut trust_entries_ignored = 0usize;
    let mut staged_stack = StagedStackImport::default();

    for entry in &manifest.entries {
        let staged_path = &extracted[&entry.archive_path];
        match entry.kind {
            StoreKind::WorkbenchSqlite => {
                verify_sqlite_integrity(staged_path)?;
                let ver = read_workbench_version(staged_path)?;
                if !(1..=MAX_SUPPORTED_WORKBENCH_VERSION).contains(&ver) {
                    return Err(format!(
                        "unsupported workbench.sqlite schema version {ver} (supported 1..={MAX_SUPPORTED_WORKBENCH_VERSION})"
                    ));
                }
                let dst = crate::workbench::board_adoption::board_in(&opts.config_dir);
                install_plan.push((staged_path.clone(), dst, Some(0o600), true));
                restored_stores.push("workbench.sqlite".to_string());
            }
            StoreKind::LedgerSqlite => {
                verify_sqlite_integrity(staged_path)?;
                let ver = read_sqlite_user_version(staged_path)?;
                if !(1..=crate::ledger::WRITER_VERSION).contains(&ver) {
                    return Err(format!(
                        "unsupported ledger.sqlite writer version {ver} (supported 1..={})",
                        crate::ledger::WRITER_VERSION
                    ));
                }
                let dst = repo_root.join(".devcouncil").join("ledger.sqlite");
                install_plan.push((staged_path.clone(), dst, None, true));
                restored_stores.push("ledger.sqlite".to_string());
            }
            StoreKind::TerminalSessionsSqlite => {
                verify_sqlite_integrity(staged_path)?;
                crate::terminal::session_ledger::validate_sqlite_session_ledger(staged_path)?;
                let dst = opts
                    .config_dir
                    .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
                install_plan.push((staged_path.clone(), dst, Some(0o600), true));
                restored_stores
                    .push(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE.to_string());
            }
            StoreKind::TerminalSessionsJsonl => {
                validate_terminal_sessions_jsonl(staged_path)?;
                let dst = opts
                    .config_dir
                    .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
                if install_plan
                    .iter()
                    .any(|(_, planned, _, _)| *planned == dst)
                {
                    return Err("archive holds two terminal session stores".to_string());
                }
                let converted = staged_path.with_extension("converted.sqlite");
                crate::terminal::session_ledger::convert_jsonl_to_sqlite(staged_path, &converted)?;
                verify_sqlite_integrity(&converted)?;
                install_plan.push((converted, dst, Some(0o600), true));
                restored_stores.push("terminal-sessions.v1.jsonl".to_string());
            }
            StoreKind::RepoRecordsSqlite => {
                verify_sqlite_integrity(staged_path)?;
                crate::repo_records_store::validate_sqlite_store(staged_path)?;
                if staged_store.replace(staged_path.clone()).is_some() {
                    return Err("archive holds two campaign and restack stores".to_string());
                }
                let dst = crate::repo_records_store::db_path_in(&opts.config_dir);
                install_plan.push((staged_path.clone(), dst, Some(0o600), true));
                restored_stores.push(crate::repo_records_store::REPO_RECORDS_DB_FILE.to_string());
            }
            StoreKind::StackLeaseJson
            | StoreKind::StackBaseSqlite
            | StoreKind::StackBaseCsr
            | StoreKind::StackBaseManifest
            | StoreKind::StackDeltaSqlite => staged_stack.put(&entry.kind, staged_path)?,
            StoreKind::DevmapSqlite => {
                devmap_store::seed::verify_staged_integrity(staged_path)
                    .map_err(|e| format!("corrupt devmap.sqlite in archive: {e}"))?;
                let ver = read_devmap_schema_version(staged_path)?;
                if ver > devmap_store::CURRENT_SCHEMA_VERSION {
                    return Err(format!(
                        "unsupported devmap.sqlite schema version {ver} (max supported {})",
                        devmap_store::CURRENT_SCHEMA_VERSION
                    ));
                }
                let dst = resolve_devmap_dest(&repo_root, manifest.devmap_rel_path.as_deref())?;
                install_plan.push((staged_path.clone(), dst, None, true));
                restored_stores.push("devmap.sqlite".to_string());
            }
            StoreKind::TrustRecord => trust_entries_ignored += 1,
            StoreKind::CampaignRecordJson | StoreKind::RestackRecordJson => {
                let kind = match entry.kind {
                    StoreKind::CampaignRecordJson => LooseKind::Campaign,
                    _ => LooseKind::Restack,
                };
                let prefix = format!("profile/{}/", kind.folder());
                let record = read_archived_record(kind, &entry.archive_path, &prefix, staged_path)?;
                loose.push((kind, record, staged_path.clone()));
            }
        }
    }
    let count_of = |kind: LooseKind| loose.iter().filter(|(k, _, _)| *k == kind).count();
    let campaigns_imported = count_of(LooseKind::Campaign);
    let restacks_imported = count_of(LooseKind::Restack);
    for kind in LooseKind::ALL {
        if count_of(kind) > 0 {
            restored_stores.push(kind.folder().to_string());
        }
    }

    // The ID that the repository's records are found by here. The archive's comes along to a
    // repository without one, and with a store that replaces this profile's. Otherwise the
    // repository keeps its own, which its records here are stored under.
    let source_repo_id = manifest.source_repo_id.as_deref();
    let dest_repo_id = crate::portable_repo_id::read_for_common_dir(&common_git_dir);
    let takes_source_id = source_repo_id.is_some()
        && (dest_repo_id.is_none() || (staged_store.is_some() && !opts.no_replace));
    let repo_id = if takes_source_id {
        source_repo_id
    } else {
        dest_repo_id.as_deref()
    };
    let mut fold_live: Option<(PathBuf, &str)> = None;
    match (
        &staged_store,
        crate::repo_records_store::store_in(&opts.config_dir),
        repo_id,
    ) {
        (Some(staged), _, Some(repo_id)) => {
            let mut conn = crate::repo_records_store::open_staged_rw(staged)?;
            if let Some(source) = source_repo_id {
                crate::repo_records_store::rekey_repo(&mut conn, source, repo_id)?;
            }
            fold_loose(
                &mut conn,
                repo_id,
                loose.iter().map(|(kind, record, _)| (*kind, record)),
                crate::repo_records_store::OnStored::Refuse,
            )?;
            drop(conn);
            verify_sqlite_integrity(staged)?;
        }
        (None, Some(live), Some(repo_id)) if !loose.is_empty() => {
            fold_live = Some((live, repo_id));
        }
        // With no store or no ID yet, the files go where the first open imports them from.
        _ => {
            for (kind, record, staged) in &loose {
                let dst = record_dst_dir(*kind)?.join(&record.filename);
                install_plan.push((staged.clone(), dst, Some(0o600), false));
            }
        }
    }

    // Every stack file is checked against the lease, and a Format-3 base is
    // resolved to its destination blob (reused only when an identical one is
    // already published there), before anything live is touched.
    let (shared_base, stack_lease_install) = match staged_stack.plan(&repo_root, &manifest)? {
        Some(plan) => {
            install_plan.extend(plan.installs);
            restored_stores.push("stack_lease.json".to_string());
            (plan.shared, Some(plan.lease))
        }
        None => (None, None),
    };
    // Looked at together, so a file that may not be written stops the import before the
    // first one that may.
    for (_, dst, _, _) in &install_plan {
        check_store_file(&repo_root, &opts.config_dir, dst)?;
    }
    if let Some((_, dst)) = &stack_lease_install {
        check_store_file(&repo_root, &opts.config_dir, dst)?;
    }
    if let Some(shared) = &shared_base {
        shared.check()?;
    }
    if opts.no_replace {
        // The last two are where earlier builds kept them; this one still reads both.
        let profile = [
            crate::workbench::board_adoption::board_in(&opts.config_dir),
            opts.config_dir
                .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE),
            crate::repo_records_store::db_path_in(&opts.config_dir),
            opts.config_dir.join("workbench.sqlite"),
            opts.config_dir
                .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE),
        ];
        let destinations = install_plan
            .iter()
            .map(|(_, dst, _, _)| dst)
            .chain(stack_lease_install.iter().map(|(_, dst)| dst))
            .chain(&profile);
        for dst in destinations {
            // Not `exists()`: a place that cannot be looked at is not an empty one.
            match fs::symlink_metadata(dst) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot look at {}: {e}", dst.display())),
                Ok(_) => {
                    return Err(format!(
                        "{} already exists; nothing was imported (--no-replace)",
                        dst.display()
                    ))
                }
            }
        }
        for kind in LooseKind::ALL {
            if staged_store.is_some() || count_of(kind) > 0 {
                refuse_existing_json_records(
                    &record_dst_dir(kind)?,
                    "nothing was imported (--no-replace)",
                )?;
            }
        }
    }

    // 5. Commit phase, under the shared bases lock for a Format-3 base: the
    //    blob goes first, then the other stores, then, in devmap's provision
    //    order, the registry record that keeps GC off the blob and the lease.
    let _bases_lock = match &shared_base {
        Some(shared) => Some(shared.lock_and_recheck()?),
        None => None,
    };
    if let Some(shared) = &shared_base {
        shared.publish()?;
    }
    if let Some((live, repo_id)) = &fold_live {
        fold_loose(
            &mut crate::repo_records_store::open_db(live)?,
            repo_id,
            loose.iter().map(|(kind, record, _)| (*kind, record)),
            crate::repo_records_store::OnStored::Replace,
        )?;
    }
    let finish = || {
        // Before the import can succeed: without it the records just installed are not found.
        if let (true, Some(repo_id)) = (takes_source_id, source_repo_id) {
            crate::portable_repo_id::write_for_common_dir(&common_git_dir, repo_id)?;
        }
        if let Some(shared) = &shared_base {
            shared.register()?;
        }
        match &stack_lease_install {
            Some((staged, dst)) => {
                install_store_file(&repo_root, &opts.config_dir, staged, dst, None)
            }
            None => Ok(()),
        }
    };
    install_stores(
        &repo_root,
        &opts.config_dir,
        &install_plan,
        opts.no_replace,
        finish,
    )?;

    Ok(ImportReport {
        ok: true,
        archive_path: opts.archive_path.to_string_lossy().into_owned(),
        repo_root: repo_root_str,
        source_repo_root: manifest.source_repo_root,
        entries_imported: manifest.entries.len(),
        restored_stores,
        trust_entries_ignored,
        campaigns_imported,
        restacks_imported,
    })
}

// ---------------------------------------------------------------------------
// Rebind
// ---------------------------------------------------------------------------

/// Rebinds all Waylode workspace stores from `opts.old_root` to `opts.new_root`
/// (including same-path VM rebuilds where `old_root == new_root`).
///
/// Every store rewrite is staged in a private temporary directory, schema-checked,
/// integrity-checked, and (for trust grants) ownership/permission-checked BEFORE
/// any live destination file is modified.
///
/// Approvals are not moved: each covers the directory a person approved, so the repository
/// asks again at its new place, and an "always ask" stays as it is.
pub fn rebind_workspace(opts: &RebindOptions) -> Result<RebindReport, String> {
    rebind(opts, false)
}

/// [`rebind_workspace`] for the DevMap index of a worktree that has just moved
/// to `opts.new_root`, and nothing else. The caller holds its writer lock.
pub(crate) fn rebind_moved_index(opts: &RebindOptions) -> Result<(), String> {
    if find_all_devmap_sqlites(&opts.new_root).is_empty()
        && !stack_lease_path(&opts.new_root).exists()
    {
        return Ok(());
    }
    rebind(opts, true).map(|_| ())
}

fn rebind(opts: &RebindOptions, index_only: bool) -> Result<RebindReport, String> {
    if opts.old_root.as_os_str().is_empty() || !opts.old_root.is_absolute() {
        return Err(format!(
            "`--old-root` must be an absolute path, got {}",
            opts.old_root.display()
        ));
    }
    if opts.new_root.as_os_str().is_empty() || !opts.new_root.is_absolute() {
        return Err(format!(
            "`--new-root` must be an absolute path, got {}",
            opts.new_root.display()
        ));
    }

    let new_root = canonicalize_git_repo(&opts.new_root)?;
    let old_root = normalize_lexical_path(&opts.old_root);
    let old_root_str = path_to_utf8(&old_root, "old root")?;
    let old_common_git_dir = match &opts.old_common_git_dir {
        Some(path) => {
            if path.as_os_str().is_empty() || !path.is_absolute() {
                return Err(format!(
                    "`--old-common-git-dir` must be an absolute path, got {}",
                    path.display()
                ));
            }
            let normalized = normalize_lexical_path(path);
            let common_str = path_to_utf8(&normalized, "old common git dir")?;
            if common_str.contains('\n') || common_str.contains('\r') {
                return Err(format!(
                    "`--old-common-git-dir` must not contain line breaks, got {}",
                    path.display()
                ));
            }
            Some(normalized)
        }
        None => None,
    };
    let old_primary_root = old_common_git_dir
        .as_deref()
        .and_then(primary_root_from_common_git_dir)
        .filter(|primary| primary != &old_root);
    let new_root_str = path_to_utf8(&new_root, "new root")?;
    let new_common_git_dir = resolve_common_git_dir_offline(&new_root)?;

    let stage_parent = opts
        .config_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = StagingDir::create(stage_parent, "rebind-stage")?;

    let mut report = RebindReport {
        ok: false,
        old_root: old_root_str.clone(),
        new_root: new_root_str.clone(),
        workbench_rows_updated: 0,
        ledger_event_rows_updated: 0,
        ledger_snapshot_rows_updated: 0,
        ledger_worktree_keys_updated: 0,
        terminal_rows_updated: 0,
        campaign_rows_updated: 0,
        stack_lease_rebound: false,
        devmap_stores_rebound: 0,
        campaigns_rebound: 0,
        records_left_at_old_root: 0,
        restacks_rebound: 0,
    };

    // Pending atomic swaps: (staged_file, live_dst, optional_mode, is_sqlite)
    let mut staged_swaps: Vec<(PathBuf, PathBuf, Option<u32>, bool)> = Vec::new();
    // Old re-keyed record files to remove, with their directories, AFTER all swaps commit.
    let mut post_commit_removals: Vec<PathBuf> = Vec::new();

    // 1. workbench.sqlite
    let workbench_live = if index_only {
        None
    } else {
        Some(crate::workbench::board_adoption::settled_board_in(
            &opts.config_dir,
        )?)
    };
    if let Some(workbench_live) = workbench_live.filter(|board| board.exists()) {
        let staged = staging.path().join("workbench.sqlite");
        snapshot_sqlite(&workbench_live, &staged)?;
        verify_sqlite_integrity(&staged)?;
        let updated = rebind_workbench_staged(
            &staged,
            &old_root,
            old_common_git_dir.as_deref(),
            &new_root,
            &new_common_git_dir,
        )?;
        verify_sqlite_integrity(&staged)?;
        report.workbench_rows_updated = updated;
        staged_swaps.push((staged, workbench_live, Some(0o600), true));
    }

    // 2. ledger.sqlite
    let ledger_live = new_root.join(".devcouncil").join("ledger.sqlite");
    if !index_only && ledger_live.exists() {
        let staged = staging.path().join("ledger.sqlite");
        snapshot_sqlite(&ledger_live, &staged)?;
        verify_sqlite_integrity(&staged)?;
        let counts =
            rebind_ledger_staged(&staged, &old_root, old_primary_root.as_deref(), &new_root)?;
        verify_sqlite_integrity(&staged)?;
        report.ledger_event_rows_updated = counts.events_updated;
        report.ledger_snapshot_rows_updated = counts.snapshots_updated;
        report.ledger_worktree_keys_updated = counts.worktree_keys_updated;
        staged_swaps.push((staged, ledger_live, None, true));
    }

    // 3. terminal-sessions.v1.sqlite (and legacy terminal-sessions.v1.jsonl if present)
    let term_db_live = opts
        .config_dir
        .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
    let has_term_db = !index_only && term_db_live.exists();
    if has_term_db {
        let staged = staging
            .path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        snapshot_sqlite(&term_db_live, &staged)?;
        verify_sqlite_integrity(&staged)?;
        crate::terminal::session_ledger::validate_sqlite_session_ledger(&staged)?;
        let updated =
            crate::terminal::session_ledger::rebind_sqlite_prefixes(&staged, &old_root, &new_root)?;
        verify_sqlite_integrity(&staged)?;
        report.terminal_rows_updated += updated;
        staged_swaps.push((staged, term_db_live, Some(0o600), true));
    }
    let term_live = opts
        .config_dir
        .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
    if !index_only && term_live.exists() {
        let staged = staging.path().join("terminal-sessions.v1.jsonl");
        let updated = rebind_terminal_sessions_staged(&term_live, &staged, &old_root, &new_root)?;
        // Beside a database this file holds older copies of the same rows.
        if !has_term_db {
            report.terminal_rows_updated += updated;
        }
        staged_swaps.push((staged, term_live, Some(0o600), false));
    }

    // 3b. repo-records.v1.sqlite, and the campaign and restack files it has not imported yet
    if !index_only {
        rebind_repo_records(
            opts,
            staging.path(),
            &old_root,
            old_common_git_dir.as_deref(),
            old_primary_root.as_deref(),
            &new_root,
            &new_common_git_dir,
            &mut report,
            &mut staged_swaps,
            &mut post_commit_removals,
        )?;
    }

    // 4. stack_lease.json (+ verification of its base against the lease, and a
    //    rebind of that base when the source root moved)
    let lease_live = stack_lease_path(&new_root);
    let staged_stack = if lease_live.exists() {
        Some(prepare_rebind_stack_lease(
            &lease_live,
            staging.path(),
            &old_root,
            &new_root,
        )?)
    } else {
        None
    };

    // 5. devmap.sqlite (check both canonical .devcouncil/codeintel/ and .devmap/)
    for (idx, devmap_live) in find_all_devmap_sqlites(&new_root).into_iter().enumerate() {
        let staged = staging.path().join(format!("devmap-{idx}.sqlite"));
        snapshot_sqlite(&devmap_live, &staged)?;
        devmap_store::seed::verify_staged_integrity(&staged)
            .map_err(|e| format!("devmap.sqlite integrity check failed: {e}"))?;
        let ver = read_devmap_schema_version(&staged)?;
        if ver > devmap_store::CURRENT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported devmap.sqlite schema version {ver} (max supported {})",
                devmap_store::CURRENT_SCHEMA_VERSION
            ));
        }
        devmap_store::seed::rebind_staged(&staged, &new_root)
            .map_err(|e| format!("devmap.sqlite rebind_staged failed: {e}"))?;
        devmap_store::seed::verify_staged_integrity(&staged)
            .map_err(|e| format!("rebound devmap.sqlite failed integrity check: {e}"))?;
        report.devmap_stores_rebound += 1;
        staged_swaps.push((staged, devmap_live, None, true));
    }

    for (_, live_dst, _, _) in &staged_swaps {
        check_store_file(&new_root, &opts.config_dir, live_dst)?;
    }
    if let Some(plan) = &staged_stack {
        check_store_file(&new_root, &opts.config_dir, &plan.lease_live)?;
        if plan.private_rebound_base.is_some() {
            let base = plan.base_dir.join(BASE_SQLITE_NAME);
            check_store_file(&new_root, &opts.config_dir, &base)?;
        }
        if let Some(shared) = &plan.shared {
            shared.check()?;
        }
    }

    // -----------------------------------------------------------------------
    // Atomic commit phase: every validation check above has passed.
    // -----------------------------------------------------------------------
    // For a Format-3 base, everything below runs under the shared bases lock.
    // A rebound base is published first as a new blob, which replaces no file
    // another reader holds; the registry record that pins it and the lease
    // that names it are written last, by `commit_rebind_stack_lease`.
    let shared_base = staged_stack.as_ref().and_then(|plan| plan.shared.as_ref());
    let _bases_lock = match shared_base {
        Some(shared) => Some(shared.lock_and_recheck()?),
        None => None,
    };
    if let Some(shared) = shared_base {
        shared.publish()?;
    }
    for (staged, live_dst, mode, is_sqlite) in &staged_swaps {
        install_store_file(&new_root, &opts.config_dir, staged, live_dst, *mode)?;
        if *is_sqlite {
            remove_sqlite_sidecars(live_dst);
        }
    }

    if let Some(stack_plan) = staged_stack {
        commit_rebind_stack_lease(stack_plan, &new_root, &opts.config_dir)?;
        report.stack_lease_rebound = true;
    }

    for old_file in &post_commit_removals {
        if let Err(e) = fs::remove_file(old_file) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!(
                    "rebound records installed, but failed to remove old record {}: {e}",
                    old_file.display()
                ));
            }
        }
    }
    for old_dir in post_commit_removals.iter().filter_map(|file| file.parent()) {
        // Goes with its last record; a folder that still holds something stays.
        let _ = fs::remove_dir(old_dir);
    }

    report.ok = true;
    Ok(report)
}

// ---------------------------------------------------------------------------
// Store-specific rebind helpers
// ---------------------------------------------------------------------------

fn rebind_workbench_staged(
    staged_db: &Path,
    old_root: &Path,
    old_common_git_dir: Option<&Path>,
    new_root: &Path,
    new_common_git_dir: &Path,
) -> Result<usize, String> {
    let ver = read_workbench_version(staged_db)?;
    if !(1..=MAX_SUPPORTED_WORKBENCH_VERSION).contains(&ver) {
        return Err(format!(
            "unsupported workbench.sqlite schema version {ver} (supported 1..={MAX_SUPPORTED_WORKBENCH_VERSION}); refusing to rebind"
        ));
    }

    let mut conn = Connection::open(staged_db)
        .map_err(|e| format!("cannot open staged workbench.sqlite: {e}"))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA foreign_keys = ON;")
        .map_err(|e| format!("cannot configure staged workbench.sqlite: {e}"))?;

    // Fail closed if a future schema added unrecognized columns to work_repositories.
    let cols = read_table_columns(&conn, "work_repositories")?;
    for col in &cols {
        if !matches!(col.as_str(), "id" | "revision" | "body" | "identity_key") {
            return Err(format!(
                "unrecognized column {col:?} in workbench.sqlite work_repositories; refusing to rebind"
            ));
        }
    }

    let old_git_default = old_root.join(".git");
    let new_common_str = path_to_utf8(new_common_git_dir, "common git dir")?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin workbench transaction: {e}"))?;

    let rows: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, body FROM work_repositories")
            .map_err(|e| format!("cannot query work_repositories: {e}"))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("cannot read work_repositories: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect work_repositories: {e}"))?
    };

    let mut updated = 0usize;
    let mut seen_identities: HashSet<String> = HashSet::new();
    let mut rewrites: Vec<(String, String)> = Vec::new();

    for (id, body_str) in rows {
        let mut body: serde_json::Value = serde_json::from_str(&body_str)
            .map_err(|e| format!("corrupt JSON in work_repositories row {id}: {e}"))?;
        let current_identity = body
            .get("identity_key")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        let next_identity = if let Some(ref ident) = current_identity {
            if let Some(raw_path) = ident.strip_prefix("local:") {
                let p = Path::new(raw_path);
                let p_norm = normalize_lexical_path(p);
                if p == old_git_default
                    || p_norm == old_git_default
                    || old_common_git_dir.is_some_and(|common| p == common || p_norm == common)
                {
                    Some(format!("local:{new_common_str}"))
                } else if let Some(rewritten) = rewrite_path_prefix(p, old_root, new_root) {
                    let s = path_to_utf8(&rewritten, "rewritten identity_key path")?;
                    Some(format!("local:{s}"))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let effective = next_identity
            .as_deref()
            .or(current_identity.as_deref())
            .unwrap_or_default()
            .to_string();
        if !effective.is_empty() && !seen_identities.insert(effective.clone()) {
            return Err(format!(
                "rebind would create duplicate work_repositories.identity_key {effective:?}"
            ));
        }

        if let Some(new_ident) = next_identity {
            if current_identity.as_deref() != Some(new_ident.as_str()) {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert(
                        "identity_key".to_string(),
                        serde_json::Value::String(new_ident),
                    );
                }
                let encoded = serde_json::to_string(&body)
                    .map_err(|e| format!("failed to serialize workbench row {id}: {e}"))?;
                rewrites.push((id, encoded));
            }
        }
    }

    for (id, new_body) in rewrites {
        tx.execute(
            "UPDATE work_repositories SET body = ?1 WHERE id = ?2",
            rusqlite::params![new_body, id],
        )
        .map_err(|e| format!("failed to update work_repositories row {id}: {e}"))?;
        updated += 1;
    }

    tx.commit()
        .map_err(|e| format!("failed to commit workbench rebind: {e}"))?;
    conn.close()
        .map_err(|(_, e)| format!("failed to close staged workbench.sqlite: {e}"))?;
    Ok(updated)
}

struct LedgerRebindCounts {
    events_updated: usize,
    snapshots_updated: usize,
    worktree_keys_updated: usize,
}

fn rebind_ledger_staged(
    staged_db: &Path,
    old_root: &Path,
    old_primary_root: Option<&Path>,
    new_root: &Path,
) -> Result<LedgerRebindCounts, String> {
    let writer_ver = read_sqlite_user_version(staged_db)?;
    if !(1..=crate::ledger::WRITER_VERSION).contains(&writer_ver) {
        return Err(format!(
            "unsupported ledger.sqlite writer version {writer_ver} (supported 1..={}); refusing to rebind",
            crate::ledger::WRITER_VERSION
        ));
    }

    let mut conn = Connection::open(staged_db)
        .map_err(|e| format!("cannot open staged ledger.sqlite: {e}"))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF;")
        .map_err(|e| format!("cannot configure staged ledger.sqlite: {e}"))?;

    // Check events schema_version values and fail closed if any unknown version exists.
    {
        let mut stmt = conn
            .prepare("SELECT DISTINCT schema_version FROM events")
            .map_err(|e| format!("cannot inspect events.schema_version: {e}"))?;
        let versions: Vec<i64> = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| format!("cannot read events.schema_version: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect events.schema_version: {e}"))?;
        for v in versions {
            if v != crate::ledger::SCHEMA_VERSION {
                return Err(format!(
                    "unsupported ledger event schema_version {v} (expected {}); refusing to rebind",
                    crate::ledger::SCHEMA_VERSION
                ));
            }
        }
    }

    // Fail closed if events added unrecognized *_path columns.
    for col in read_table_columns(&conn, "events")? {
        if col.ends_with("_path") && !matches!(col.as_str(), "repo_path" | "worktree_path") {
            return Err(format!(
                "unrecognized path column {col:?} in ledger.sqlite events; refusing to rebind"
            ));
        }
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin ledger transaction: {e}"))?;

    // Collect every distinct old -> new path pair to recompute fnv1a64 worktree_keys.
    // Pairs under `old_root` and pairs only under the primary checkout are kept
    // apart: both can map to one new path, and the packed worktree's own rows win.
    let mut keys = LedgerKeyMaps::default();
    record_key_mapping(&mut keys.from_old_root, old_root, new_root);
    if let Some(primary) = old_primary_root {
        record_key_mapping(&mut keys.from_old_primary, primary, new_root);
    }

    let mut counts = LedgerRebindCounts {
        events_updated: 0,
        snapshots_updated: 0,
        worktree_keys_updated: 0,
    };

    // Rewrite events.repo_path and events.worktree_path
    let event_rows: Vec<(i64, String, Option<String>)> = {
        let mut stmt = tx
            .prepare("SELECT id, repo_path, worktree_path FROM events")
            .map_err(|e| format!("cannot query ledger events: {e}"))?;
        let mapped = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| format!("cannot read ledger events: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect ledger events: {e}"))?
    };

    for (id, repo_path, worktree_path) in event_rows {
        let mut new_repo = repo_path.clone();
        let mut changed = false;
        if let Some(rewritten) =
            rewrite_path_prefix_any(Path::new(&repo_path), old_root, old_primary_root, new_root)
        {
            let s = path_to_utf8(&rewritten, "rewritten event repo_path")?;
            if s != repo_path {
                keys.record(Path::new(&repo_path), old_root, &rewritten);
                new_repo = s;
                changed = true;
            }
        }
        let mut new_wt = worktree_path.clone();
        if let Some(ref wt) = worktree_path {
            if let Some(rewritten) =
                rewrite_path_prefix_any(Path::new(wt), old_root, old_primary_root, new_root)
            {
                let s = path_to_utf8(&rewritten, "rewritten event worktree_path")?;
                if s != *wt {
                    keys.record(Path::new(wt), old_root, &rewritten);
                    new_wt = Some(s);
                    changed = true;
                }
            }
        }
        if changed {
            tx.execute(
                "UPDATE events SET repo_path = ?1, worktree_path = ?2 WHERE id = ?3",
                rusqlite::params![new_repo, new_wt, id],
            )
            .map_err(|e| format!("failed to update ledger event {id}: {e}"))?;
            counts.events_updated += 1;
        }
    }

    // Rewrite pulse_snapshots.repo_path (and fleet / land_identities tables if present)
    counts.snapshots_updated += rewrite_repo_path_column(
        &tx,
        "pulse_snapshots",
        old_root,
        old_primary_root,
        new_root,
        &mut keys,
    )?;
    for table in [
        "fleet_metrics",
        "fleet_history",
        "fleet_languages",
        "land_identities",
    ] {
        if table_exists(&tx, table)? {
            let _ = rewrite_repo_path_column(
                &tx,
                table,
                old_root,
                old_primary_root,
                new_root,
                &mut keys,
            )?;
        }
    }

    // Recompute fnv1a64 worktree_key values across all four cursor/watermark tables.
    // `old_root` keys go first and, as ever, stop the rebind if the destination
    // already holds the same row. A primary-checkout row that collides with one the
    // packed worktree (or the destination) already has is superseded and dropped.
    for table in [
        "transcript_cursors",
        "reflog_watermarks",
        "catch_up_state",
        "transcript_baselines",
    ] {
        if table_exists(&tx, table)? {
            for (old_key, new_key) in &keys.from_old_root {
                let sql = format!("UPDATE {table} SET worktree_key = ?1 WHERE worktree_key = ?2");
                counts.worktree_keys_updated += tx
                    .execute(&sql, rusqlite::params![new_key, old_key])
                    .map_err(|e| format!("failed to update {table}.worktree_key: {e}"))?;
            }
            for (old_key, new_key) in &keys.from_old_primary {
                if keys.from_old_root.contains_key(old_key) {
                    continue;
                }
                let sql = format!(
                    "UPDATE OR IGNORE {table} SET worktree_key = ?1 WHERE worktree_key = ?2"
                );
                counts.worktree_keys_updated += tx
                    .execute(&sql, rusqlite::params![new_key, old_key])
                    .map_err(|e| format!("failed to update {table}.worktree_key: {e}"))?;
                let del = format!("DELETE FROM {table} WHERE worktree_key = ?1");
                tx.execute(&del, rusqlite::params![old_key])
                    .map_err(|e| format!("failed to clean up {table}.worktree_key: {e}"))?;
            }
        }
    }

    tx.commit()
        .map_err(|e| format!("failed to commit ledger rebind: {e}"))?;
    conn.close()
        .map_err(|(_, e)| format!("failed to close staged ledger.sqlite: {e}"))?;
    Ok(counts)
}

/// Old -> new `worktree_key` pairs, by which source root the path was under.
#[derive(Default)]
struct LedgerKeyMaps {
    from_old_root: BTreeMap<String, String>,
    from_old_primary: BTreeMap<String, String>,
}

impl LedgerKeyMaps {
    fn record(&mut self, old_path: &Path, old_root: &Path, new_path: &Path) {
        let map = if old_path.starts_with(old_root) {
            &mut self.from_old_root
        } else {
            &mut self.from_old_primary
        };
        record_key_mapping(map, old_path, new_path);
    }
}

fn record_key_mapping(key_map: &mut BTreeMap<String, String>, old_path: &Path, new_path: &Path) {
    let old_k = crate::ledger::transcript_key(old_path);
    let new_k = crate::ledger::transcript_key(new_path);
    if old_k != new_k {
        key_map.insert(old_k, new_k);
    }
}

fn rewrite_repo_path_column(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    old_root: &Path,
    old_primary_root: Option<&Path>,
    new_root: &Path,
    keys: &mut LedgerKeyMaps,
) -> Result<usize, String> {
    if !table_exists(tx, table)? {
        return Ok(0);
    }
    let distinct: Vec<String> = {
        let sql = format!("SELECT DISTINCT repo_path FROM {table}");
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|e| format!("cannot query {table}.repo_path: {e}"))?;
        let mapped = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| format!("cannot read {table}.repo_path: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect {table}.repo_path: {e}"))?
    };
    let mut from_old_root: Vec<(String, String)> = Vec::new();
    let mut from_old_primary: Vec<(String, String)> = Vec::new();
    for old_val in distinct {
        let old_path = Path::new(&old_val);
        if let Some(rewritten) = rewrite_path_prefix(old_path, old_root, new_root) {
            let new_val = path_to_utf8(&rewritten, "rewritten repo_path")?;
            if new_val != old_val {
                keys.record(old_path, old_root, &rewritten);
                from_old_root.push((old_val, new_val));
            }
        } else if let Some(rewritten) =
            old_primary_root.and_then(|primary| rewrite_path_prefix(old_path, primary, new_root))
        {
            let new_val = path_to_utf8(&rewritten, "rewritten repo_path")?;
            if new_val != old_val {
                keys.record(old_path, old_root, &rewritten);
                from_old_primary.push((old_val, new_val));
            }
        }
    }
    let mut total = 0usize;
    for (old_val, new_val) in from_old_root {
        let sql = format!("UPDATE {table} SET repo_path = ?1 WHERE repo_path = ?2");
        total += tx
            .execute(&sql, rusqlite::params![new_val, old_val])
            .map_err(|e| format!("failed to update {table}.repo_path: {e}"))?;
    }
    for (old_val, new_val) in from_old_primary {
        let sql = format!("UPDATE OR IGNORE {table} SET repo_path = ?1 WHERE repo_path = ?2");
        total += tx
            .execute(&sql, rusqlite::params![new_val, old_val])
            .map_err(|e| format!("failed to update {table}.repo_path: {e}"))?;
        let del = format!("DELETE FROM {table} WHERE repo_path = ?1");
        tx.execute(&del, rusqlite::params![old_val])
            .map_err(|e| format!("failed to clean up {table}.repo_path: {e}"))?;
    }
    Ok(total)
}

fn validate_terminal_sessions_jsonl(path: &Path) -> Result<(), String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("corrupt JSONL in {} line {}: {e}", path.display(), idx + 1))?;
        let ver = val.get("v").and_then(serde_json::Value::as_u64);
        if ver != Some(EXPECTED_TERMINAL_LEDGER_VERSION) {
            return Err(format!(
                "unsupported terminal-sessions.v1.jsonl schema version {ver:?} at line {} (expected {EXPECTED_TERMINAL_LEDGER_VERSION})",
                idx + 1
            ));
        }
    }
    Ok(())
}

fn rebind_terminal_sessions_staged(
    live_path: &Path,
    staged_path: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<usize, String> {
    let content = fs::read_to_string(live_path)
        .map_err(|e| format!("cannot read {}: {e}", live_path.display()))?;
    let mut out_lines: Vec<String> = Vec::new();
    let mut updated_rows = 0usize;

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
            format!(
                "corrupt JSONL in {} line {}: {e}",
                live_path.display(),
                idx + 1
            )
        })?;
        let ver = val.get("v").and_then(serde_json::Value::as_u64);
        if ver != Some(EXPECTED_TERMINAL_LEDGER_VERSION) {
            return Err(format!(
                "unsupported terminal-sessions.v1.jsonl schema version {ver:?} at line {} (expected {EXPECTED_TERMINAL_LEDGER_VERSION}); refusing to rebind",
                idx + 1
            ));
        }

        let Some(obj) = val.as_object_mut() else {
            return Err(format!(
                "expected JSON object at {} line {}",
                live_path.display(),
                idx + 1
            ));
        };

        let mut row_changed = false;
        for field in ["repo_path", "start_dir", "cwd"] {
            if let Some(current) = obj.get(field).and_then(serde_json::Value::as_str) {
                if let Some(rewritten) = rewrite_path_prefix(Path::new(current), old_root, new_root)
                {
                    let new_str = path_to_utf8(&rewritten, field)?;
                    if new_str != current {
                        obj.insert(field.to_string(), serde_json::Value::String(new_str));
                        row_changed = true;
                    }
                }
            }
        }
        if row_changed {
            updated_rows += 1;
        }
        let encoded = serde_json::to_string(&val)
            .map_err(|e| format!("failed to serialize terminal session row {}: {e}", idx + 1))?;
        out_lines.push(encoded);
    }

    let mut rendered = out_lines.join("\n");
    if !rendered.is_empty() {
        rendered.push('\n');
    }
    fs::write(staged_path, rendered.as_bytes())
        .map_err(|e| format!("cannot write staged terminal sessions: {e}"))?;
    Ok(updated_rows)
}

// ---------------------------------------------------------------------------
// Stack lease bases
// ---------------------------------------------------------------------------

const STACK_BASE_ARCHIVE_PATH: &str = "repo/stack/base.sqlite";
const STACK_CSR_ARCHIVE_PATH: &str = "repo/stack/base.sqlite.csr";
const STACK_MANIFEST_ARCHIVE_PATH: &str = "repo/stack/base-manifest.json";
/// File names inside a base directory, as devmap-query lays them out.
const BASE_SQLITE_NAME: &str = "base.sqlite";
const BASE_CSR_NAME: &str = "base.sqlite.csr";
const BLOB_MANIFEST_NAME: &str = "manifest.json";
/// The shared bases directory's lock, `<common_git_dir>/devmap/bases/.lock`:
/// devmap's provision and garbage collection hold it while they publish,
/// register or evict a blob (`devmap_store::Store::lock_file_at`).
const BASES_LOCK_NAME: &str = ".lock";
/// A real blob manifest is under a kilobyte; refuse to slurp a hostile one
/// (devmap-query bounds its own read the same way).
const MAX_BLOB_MANIFEST_BYTES: u64 = 1 << 20;

fn read_stack_lease(path: &Path) -> Result<StackLease, String> {
    StackLease::read_from(path)
        .map_err(|e| format!("cannot read stack lease {}: {e:#}", path.display()))
}

/// Where a lane's base snapshot lives, by lease format.
#[derive(Clone, Debug)]
enum StackBase {
    /// Format 2: the lane's private `<state>/codeintel/stack/` copy.
    Private { dir: PathBuf },
    /// Format 3: the shared, sealed, content-addressed blob
    /// `<common_git_dir>/devmap/bases/blobs/<sha256>/`.
    Shared {
        common_git_dir: PathBuf,
        blob_sha256: String,
    },
}

impl StackBase {
    fn dir(&self) -> PathBuf {
        match self {
            Self::Private { dir } => dir.clone(),
            Self::Shared {
                common_git_dir,
                blob_sha256,
            } => base_blob_dir(common_git_dir, blob_sha256),
        }
    }
}

/// Resolves the base of `lease` for the worktree at `worktree_root` the way
/// devmap-query's `open_lane_base` does: a Format-3 blob is found under the
/// worktree's *registered* common git dir, never under the `common_git_dir` the
/// lease recorded (a lease is a plain file anyone who can write the worktree can
/// rewrite). Any other format is refused by name.
fn locate_stack_base(
    lease: &StackLease,
    lease_path: &Path,
    worktree_root: &Path,
) -> Result<StackBase, String> {
    match lease.format_version {
        STACK_FORMAT_VERSION_V2 => {
            let parent = lease_path
                .parent()
                .ok_or_else(|| "stack lease has no parent directory".to_string())?;
            Ok(StackBase::Private {
                dir: parent.join("stack"),
            })
        }
        STACK_FORMAT_VERSION => {
            let blob_sha256 = lease.base_blob_sha256.clone().ok_or_else(|| {
                format!(
                    "stack lease {} is format {STACK_FORMAT_VERSION} but names no base_blob_sha256",
                    lease_path.display()
                )
            })?;
            if lease.base.sha256 != blob_sha256 {
                return Err(format!(
                    "stack lease {} names base blob {blob_sha256} but records base.sqlite sha256 {}; \
                     a blob is addressed by its base.sqlite content",
                    lease_path.display(),
                    lease.base.sha256
                ));
            }
            let common_git_dir = registered_common_git_dir(worktree_root).ok_or_else(|| {
                format!(
                    "{} is not a registered git checkout; cannot locate the shared base blob of its stack lease",
                    worktree_root.display()
                )
            })?;
            Ok(StackBase::Shared {
                common_git_dir,
                blob_sha256,
            })
        }
        other => Err(format!(
            "unsupported stack_lease.json format_version {other} (this build migrates format \
             {STACK_FORMAT_VERSION} and legacy format {STACK_FORMAT_VERSION_V2})"
        )),
    }
}

/// The files of one stack base, wherever they sit: live, staged or extracted.
struct StackBaseFiles<'a> {
    base: &'a Path,
    csr: Option<&'a Path>,
    manifest: Option<&'a Path>,
}

/// A base found on disk for a lease, before it is verified.
struct LiveStackBase {
    base: PathBuf,
    csr: Option<PathBuf>,
    manifest: Option<PathBuf>,
}

impl LiveStackBase {
    /// Finds the files `lease` names at `base`. A missing `base.sqlite`, or a
    /// Format-3 blob directory that is missing or a symlink (devmap opens it
    /// `O_NOFOLLOW`), is an error: an archive or rebind without its base could
    /// never be opened again.
    fn find(lease: &StackLease, base: &StackBase) -> Result<Self, String> {
        let dir = base.dir();
        if let StackBase::Shared { .. } = base {
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(format!(
                        "shared base blob {} is not a directory",
                        dir.display()
                    ))
                }
                Err(e) => {
                    return Err(format!(
                        "stack lease names shared base blob {} but it is missing: {e}",
                        dir.display()
                    ))
                }
            }
        }
        let base_path = dir.join(BASE_SQLITE_NAME);
        if !base_path.is_file() {
            return Err(format!(
                "stack lease references missing base.sqlite at {}",
                base_path.display()
            ));
        }
        let present = |name: &str| Some(dir.join(name)).filter(|p| p.is_file());
        Ok(Self {
            base: base_path,
            csr: present(BASE_CSR_NAME),
            manifest: if lease.format_version == STACK_FORMAT_VERSION {
                present(BLOB_MANIFEST_NAME)
            } else {
                None
            },
        })
    }

    fn files(&self) -> StackBaseFiles<'_> {
        StackBaseFiles {
            base: &self.base,
            csr: self.csr.as_deref(),
            manifest: self.manifest.as_deref(),
        }
    }
}

/// Verifies a base against the lease that admitted it: `base.sqlite` content
/// and SQLite integrity; the CSR sidecar exactly when the lease declares one
/// (devmap refuses a lane whose base holds an undeclared one); and for Format 3
/// the blob's `manifest.json`, which must name the same content address, CSR,
/// generation and `HEAD`. Returns that manifest for Format 3.
fn verify_stack_base(
    lease: &StackLease,
    files: &StackBaseFiles<'_>,
) -> Result<Option<BaseManifest>, String> {
    let (_, base_sha) = hash_file(files.base)?;
    if base_sha != lease.base.sha256 {
        return Err(format!(
            "base.sqlite sha256 mismatch (lease expects {}, found {base_sha})",
            lease.base.sha256
        ));
    }
    devmap_store::seed::verify_staged_integrity(files.base)
        .map_err(|e| format!("base.sqlite failed SQLite integrity check: {e:#}"))?;
    match (&lease.csr, files.csr) {
        (Some(record), Some(csr)) => {
            let (_, csr_sha) = hash_file(csr)?;
            if csr_sha != record.sha256 {
                return Err(format!(
                    "base.sqlite.csr sha256 mismatch (lease expects {}, found {csr_sha})",
                    record.sha256
                ));
            }
        }
        (Some(_), None) => {
            return Err(
                "stack lease declares a base.sqlite.csr sidecar the base does not hold".into(),
            )
        }
        (None, Some(_)) => {
            return Err(
                "the base holds a base.sqlite.csr sidecar its stack lease does not declare".into(),
            )
        }
        (None, None) => {}
    }
    if lease.format_version != STACK_FORMAT_VERSION {
        if files.manifest.is_some() {
            return Err(format!(
                "a format-{} stack base carries a blob manifest.json",
                lease.format_version
            ));
        }
        return Ok(None);
    }
    let manifest_path = files
        .manifest
        .ok_or_else(|| "the shared base blob has no manifest.json".to_string())?;
    let manifest = read_blob_manifest(manifest_path)?;
    let blob = lease.base_blob_sha256.as_deref().unwrap_or_default();
    let lease_csr = lease.csr.as_ref().map(|c| c.sha256.as_str());
    if manifest.format_version != STACK_FORMAT_VERSION
        || manifest.base_sqlite_sha256 != blob
        || manifest.csr_sha256.as_deref() != lease_csr
        || manifest.generation_id != lease.generation_id
        || manifest.head_sha != lease.head_sha
    {
        return Err(format!(
            "the shared base blob's manifest.json disagrees with the stack lease (manifest: format {}, \
             base sha256 {}, csr {:?}, generation {}, head {}; lease: blob {blob}, csr {lease_csr:?}, \
             generation {}, head {})",
            manifest.format_version,
            manifest.base_sqlite_sha256,
            manifest.csr_sha256,
            manifest.generation_id,
            manifest.head_sha,
            lease.generation_id,
            lease.head_sha
        ));
    }
    Ok(Some(manifest))
}

fn read_blob_manifest(path: &Path) -> Result<BaseManifest, String> {
    let file = File::open(path)
        .map_err(|e| format!("cannot open blob manifest {}: {e}", path.display()))?;
    let mut raw = Vec::new();
    file.take(MAX_BLOB_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("cannot read blob manifest {}: {e}", path.display()))?;
    if raw.len() as u64 > MAX_BLOB_MANIFEST_BYTES {
        return Err(format!(
            "blob manifest {} is larger than {MAX_BLOB_MANIFEST_BYTES} bytes",
            path.display()
        ));
    }
    serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid blob manifest {}: {e}", path.display()))
}

/// A Format-3 blob to publish under `<common_git_dir>/devmap/bases/blobs/`.
struct BlobToPlace {
    blob_sha256: String,
    base: PathBuf,
    csr: Option<PathBuf>,
    manifest: BaseManifest,
}

/// A Format-3 base to make live in a repository's shared bases directory: the
/// blob (absent when an identical one is already published there) and the
/// `bases/leases/` registry record that keeps garbage collection from evicting
/// it, written in devmap's provision order, blob and record before the lease.
struct SharedBasePlan {
    common_git_dir: PathBuf,
    blob: Option<BlobToPlace>,
    blob_sha256: String,
    /// The lease as it will be written, to verify the placed blob against.
    lease: StackLease,
    registry_path: PathBuf,
    registry: BaseLeaseRecord,
}

impl SharedBasePlan {
    fn new(
        common_git_dir: PathBuf,
        blob: Option<BlobToPlace>,
        lease: &StackLease,
        worktree_root: &Path,
    ) -> Result<Self, String> {
        let blob_sha256 = lease
            .base_blob_sha256
            .clone()
            .ok_or_else(|| "a format-3 stack lease must name its base blob".to_string())?;
        let registry = BaseLeaseRecord {
            format_version: STACK_FORMAT_VERSION,
            worktree_root: path_to_utf8(worktree_root, "worktree root")?,
            blob_sha256: blob_sha256.clone(),
            generation_id: lease.generation_id,
            head_sha: lease.head_sha.clone(),
            source_repo_root: lease.source_repo_root.clone(),
            leased_at_unix_ms: lease.leased_at_unix_ms,
        };
        Ok(Self {
            registry_path: lease_registry_path(&common_git_dir, worktree_root),
            common_git_dir,
            blob,
            blob_sha256,
            lease: lease.clone(),
            registry,
        })
    }

    fn blob_dir(&self) -> PathBuf {
        base_blob_dir(&self.common_git_dir, &self.blob_sha256)
    }

    /// Whether every folder this plan writes to is a real one inside the Git directory.
    fn check(&self) -> Result<(), String> {
        let blobs = bases_blobs_dir(&self.common_git_dir).join("entry");
        crate::fs_entry::check_inside(&self.common_git_dir, &blobs)?;
        crate::fs_entry::check_inside(&self.common_git_dir, &self.registry_path)?;
        Ok(())
    }

    /// Takes the shared bases lock, then checks that a blob this plan reuses is
    /// still published: GC may have evicted it since it was verified. Both run
    /// before any live file is swapped.
    fn lock_and_recheck(&self) -> Result<devmap_store::WriterLock, String> {
        let bases = bases_root_dir(&self.common_git_dir);
        crate::fs_entry::make_dir_inside(&self.common_git_dir, &bases)?;
        let lock_path = bases.join(BASES_LOCK_NAME);
        let lock = devmap_store::Store::lock_file_at(&lock_path, BASES_LOCK_WAIT).map_err(|e| {
            format!(
                "cannot take the shared bases lock {}: {e:#}",
                lock_path.display()
            )
        })?;
        if self.blob.is_none() && !self.blob_dir().join(BASE_SQLITE_NAME).is_file() {
            return Err(format!(
                "shared base blob {} disappeared before it could be leased",
                self.blob_dir().display()
            ));
        }
        Ok(lock)
    }

    /// Publishes the blob, if this plan carries one. The caller holds the bases
    /// lock. A published blob no lease names yet is what devmap's GC reclaims,
    /// so a later failure leaves nothing that outlives it.
    fn publish(&self) -> Result<(), String> {
        match &self.blob {
            Some(blob) => place_blob(&self.common_git_dir, blob, &self.lease),
            None => Ok(()),
        }
    }

    /// Writes this worktree's registry record, which pins the blob against GC.
    /// The caller holds the bases lock and writes the lease right after, as
    /// devmap's provision does, so the record and the lease name the same blob
    /// unless that one write fails.
    fn register(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.registry)
            .map_err(|e| format!("cannot serialize base lease registry record: {e}"))?;
        crate::fs_entry::install_inside(
            &self.common_git_dir,
            &self.registry_path,
            &mut bytes.as_slice(),
            None,
        )
    }
}

/// Publishes `blob` at `<common_git_dir>/devmap/bases/blobs/<sha256>/` sealed
/// as devmap publishes one (files `0444`, directory `0555`). It is staged in the
/// blobs directory under devmap's `.stage-blob-<pid>-<ms>` name, which GC
/// reclaims once this process is gone, verified there, and renamed into place.
/// A blob already published at that address is the same content: it is
/// verified and kept, never replaced, because other lanes may lease it.
fn place_blob(common_git_dir: &Path, blob: &BlobToPlace, lease: &StackLease) -> Result<(), String> {
    let final_dir = base_blob_dir(common_git_dir, &blob.blob_sha256);
    if fs::symlink_metadata(&final_dir).is_ok() {
        let live = LiveStackBase::find(
            lease,
            &StackBase::Shared {
                common_git_dir: common_git_dir.to_path_buf(),
                blob_sha256: blob.blob_sha256.clone(),
            },
        )?;
        verify_stack_base(lease, &live.files()).map_err(|e| {
            format!(
                "{} already holds a shared base blob that does not match ({e}); refusing to replace a blob other lanes may lease",
                final_dir.display()
            )
        })?;
        return Ok(());
    }
    let blobs = bases_blobs_dir(common_git_dir);
    crate::fs_entry::make_dir_inside(common_git_dir, &blobs)?;
    let stage = blobs.join(format!(
        ".stage-blob-{}-{}",
        std::process::id(),
        now_unix_millis()
    ));
    fs::create_dir(&stage).map_err(|e| format!("cannot create {}: {e}", stage.display()))?;
    let placed = (|| -> Result<(), String> {
        let staged_base = stage.join(BASE_SQLITE_NAME);
        copy_sealed(&blob.base, &staged_base)?;
        let staged_csr = match &blob.csr {
            Some(csr) => {
                let dst = stage.join(BASE_CSR_NAME);
                copy_sealed(csr, &dst)?;
                Some(dst)
            }
            None => None,
        };
        let staged_manifest = stage.join(BLOB_MANIFEST_NAME);
        let bytes = serde_json::to_vec_pretty(&blob.manifest)
            .map_err(|e| format!("cannot serialize blob manifest: {e}"))?;
        fs::write(&staged_manifest, bytes)
            .map_err(|e| format!("cannot write {}: {e}", staged_manifest.display()))?;
        set_readonly(&staged_manifest)?;
        verify_stack_base(
            lease,
            &StackBaseFiles {
                base: &staged_base,
                csr: staged_csr.as_deref(),
                manifest: Some(&staged_manifest),
            },
        )?;
        set_dir_mode(&stage, 0o555)?;
        fs::rename(&stage, &final_dir).map_err(|e| {
            format!(
                "cannot publish shared base blob {}: {e}",
                final_dir.display()
            )
        })
    })();
    if placed.is_err() {
        let _ = set_dir_mode(&stage, 0o700);
        let _ = fs::remove_dir_all(&stage);
    }
    placed
}

/// Copies `src` to the new file `dst`, syncs it, and seals it read-only.
fn copy_sealed(src: &Path, dst: &Path) -> Result<(), String> {
    let mut input = File::open(src).map_err(|e| format!("cannot open {}: {e}", src.display()))?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut out = opts
        .open(dst)
        .map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
    std::io::copy(&mut input, &mut out)
        .and_then(|_| out.sync_all())
        .map_err(|e| format!("cannot copy {} to {}: {e}", src.display(), dst.display()))?;
    drop(out);
    set_readonly(dst)
}

fn set_readonly(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    let perms = {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(0o444)
    };
    #[cfg(not(unix))]
    let perms = {
        let mut perms = fs::metadata(path)
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
            .permissions();
        perms.set_readonly(true);
        perms
    };
    fs::set_permissions(path, perms)
        .map_err(|e| format!("cannot seal {} read-only: {e}", path.display()))
}

#[cfg(unix)]
fn set_dir_mode(dir: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot set mode {mode:04o} on {}: {e}", dir.display()))
}

#[cfg(not(unix))]
fn set_dir_mode(_dir: &Path, _mode: u32) -> Result<(), String> {
    Ok(())
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

// ---------------------------------------------------------------------------
// Stack lease import
// ---------------------------------------------------------------------------

/// The stack entries of an archive, gathered so they are checked together.
#[derive(Default)]
struct StagedStackImport {
    lease: Option<PathBuf>,
    base: Option<PathBuf>,
    csr: Option<PathBuf>,
    manifest: Option<PathBuf>,
    delta: Option<PathBuf>,
}

/// What importing a stack lease installs: plain file swaps (the delta, and a
/// Format-2 lane's private base), for Format 3 the shared base, and the lease
/// (staged, destination), which goes last.
struct StackImportPlan {
    installs: Vec<(PathBuf, PathBuf, Option<u32>, bool)>,
    shared: Option<SharedBasePlan>,
    lease: (PathBuf, PathBuf),
}

impl StagedStackImport {
    fn put(&mut self, kind: &StoreKind, staged: &Path) -> Result<(), String> {
        let slot = match kind {
            StoreKind::StackLeaseJson => &mut self.lease,
            StoreKind::StackBaseSqlite => &mut self.base,
            StoreKind::StackBaseCsr => &mut self.csr,
            StoreKind::StackBaseManifest => &mut self.manifest,
            StoreKind::StackDeltaSqlite => &mut self.delta,
            other => return Err(format!("{other:?} is not a stack archive entry")),
        };
        if slot.replace(staged.to_path_buf()).is_some() {
            return Err(format!("archive carries more than one {kind:?} entry"));
        }
        Ok(())
    }

    /// Checks every stack entry against the archived lease and resolves where
    /// each goes. Touches nothing live: a Format-3 blob already published at
    /// the destination is only read.
    fn plan(
        &self,
        repo_root: &Path,
        manifest: &ArchiveManifest,
    ) -> Result<Option<StackImportPlan>, String> {
        let Some(lease_staged) = &self.lease else {
            if self.base.is_some()
                || self.csr.is_some()
                || self.manifest.is_some()
                || self.delta.is_some()
            {
                return Err("archive carries stack files without a stack_lease.json".into());
            }
            return Ok(None);
        };
        let lease = read_stack_lease(lease_staged)
            .map_err(|e| format!("invalid stack_lease.json in archive: {e}"))?;
        if let Some(declared) = manifest.schema_versions.stack_format {
            if declared != lease.format_version {
                return Err(format!(
                    "archive manifest declares stack format {declared} but its stack_lease.json is format {}",
                    lease.format_version
                ));
            }
        }
        let lease_dst =
            resolve_stack_lease_dest(repo_root, manifest.stack_lease_rel_path.as_deref())?;
        let base = locate_stack_base(&lease, &lease_dst, repo_root)?;
        let staged_base = self.base.as_deref().ok_or_else(|| {
            format!(
                "archive carries a format-{} stack lease without its base.sqlite",
                lease.format_version
            )
        })?;
        let blob_manifest = verify_stack_base(
            &lease,
            &StackBaseFiles {
                base: staged_base,
                csr: self.csr.as_deref(),
                manifest: self.manifest.as_deref(),
            },
        )
        .map_err(|e| format!("archived stack base: {e}"))?;
        let lease_parent = lease_dst
            .parent()
            .ok_or_else(|| "invalid stack lease destination".to_string())?;

        let mut installs = Vec::new();
        let shared = match base {
            StackBase::Private { dir } => {
                installs.push((
                    staged_base.to_path_buf(),
                    dir.join(BASE_SQLITE_NAME),
                    Some(0o444),
                    true,
                ));
                if let Some(csr) = &self.csr {
                    installs.push((csr.clone(), dir.join(BASE_CSR_NAME), Some(0o444), false));
                }
                None
            }
            StackBase::Shared {
                common_git_dir,
                blob_sha256,
            } => {
                let blob_manifest = blob_manifest.ok_or_else(|| {
                    "a format-3 stack base must carry its manifest.json".to_string()
                })?;
                let target = StackBase::Shared {
                    common_git_dir: common_git_dir.clone(),
                    blob_sha256: blob_sha256.clone(),
                };
                let blob = if fs::symlink_metadata(target.dir()).is_ok() {
                    let live = LiveStackBase::find(&lease, &target)?;
                    verify_stack_base(&lease, &live.files()).map_err(|e| {
                        format!(
                            "{} already holds a shared base blob that does not match the archive ({e}); \
                             refusing to replace a blob other lanes may lease",
                            target.dir().display()
                        )
                    })?;
                    None
                } else {
                    Some(BlobToPlace {
                        blob_sha256,
                        base: staged_base.to_path_buf(),
                        csr: self.csr.clone(),
                        manifest: blob_manifest,
                    })
                };
                Some(SharedBasePlan::new(
                    common_git_dir,
                    blob,
                    &lease,
                    repo_root,
                )?)
            }
        };
        if let Some(delta) = &self.delta {
            installs.push((delta.clone(), lease_parent.join("delta.sqlite"), None, true));
        }
        Ok(Some(StackImportPlan {
            installs,
            shared,
            lease: (lease_staged.clone(), lease_dst),
        }))
    }
}

// ---------------------------------------------------------------------------
// Stack lease rebinding
// ---------------------------------------------------------------------------

struct StagedStackRebind {
    lease_live: PathBuf,
    /// The directory holding the lane's base once committed.
    base_dir: PathBuf,
    /// Format 2: the rebound `base.sqlite` that replaces the lane's private copy.
    private_rebound_base: Option<PathBuf>,
    /// Format 3: the shared base (a new blob when the base was rebound) and its
    /// registry record.
    shared: Option<SharedBasePlan>,
    updated_lease: StackLease,
}

fn prepare_rebind_stack_lease(
    lease_live: &Path,
    staging_dir: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<StagedStackRebind, String> {
    let mut lease = read_stack_lease(lease_live)?;
    let base = locate_stack_base(&lease, lease_live, new_root)?;
    let live = LiveStackBase::find(&lease, &base)?;
    // Verify the base against the lease BEFORE any rebind.
    let blob_manifest = verify_stack_base(&lease, &live.files())
        .map_err(|e| format!("{e}; refusing to rebind stack_lease.json"))?;

    // Rewrite source_repo_root and worktree_root.
    let old_source_root = lease.source_repo_root.clone();
    if let Some(rewritten) =
        rewrite_path_prefix(Path::new(&lease.source_repo_root), old_root, new_root)
    {
        lease.source_repo_root = path_to_utf8(&rewritten, "rewritten source_repo_root")?;
    }
    if let Some(rewritten) =
        rewrite_path_prefix(Path::new(&lease.worktree_root), old_root, new_root)
    {
        lease.worktree_root = path_to_utf8(&rewritten, "rewritten worktree_root")?;
    } else if old_root == new_root {
        lease.worktree_root = path_to_utf8(new_root, "worktree_root")?;
    }

    // devmap-query's `check_lease_matches_base` compares `lease.source_repo_root`
    // with the root `base.sqlite` records. When the root moved, rebind a staged
    // copy of the base to it. That is new content: a Format-2 lane swaps it into
    // its private copy; a Format-3 lane publishes it as a new content-addressed
    // blob and leaves the old one, which other lanes may lease, to devmap's GC.
    let rebound_base = if lease.source_repo_root == old_source_root {
        None
    } else {
        let staged_base = staging_dir.join("stack-base.sqlite");
        fs::copy(&live.base, &staged_base)
            .map_err(|e| format!("cannot stage base.sqlite for rebind: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged_base, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("cannot make staged base.sqlite writable: {e}"))?;
        }
        // Windows copies the read-only attribute along with the bytes, and the copy of a
        // sealed base is only ever a sealed copy until it is cleared.
        #[cfg(not(unix))]
        devmap_store::seed::set_file_writable(&staged_base)
            .map_err(|e| format!("cannot make staged base.sqlite writable: {e:#}"))?;
        let target_source = PathBuf::from(&lease.source_repo_root);
        let rebind_root = if target_source.exists() {
            target_source
        } else {
            new_root.to_path_buf()
        };
        devmap_store::seed::rebind_staged(&staged_base, &rebind_root)
            .map_err(|e| format!("failed to rebind staged base.sqlite: {e}"))?;
        devmap_store::seed::verify_staged_integrity(&staged_base)
            .map_err(|e| format!("rebound base.sqlite failed integrity check: {e}"))?;
        let (_, new_sha) = hash_file(&staged_base)?;
        lease.base.sha256 = new_sha;
        Some((
            staged_base,
            path_to_utf8(&rebind_root, "rebound base root")?,
        ))
    };

    let (base_dir, private_rebound_base, shared) = match base {
        StackBase::Private { dir } => (dir, rebound_base.map(|(staged, _)| staged), None),
        StackBase::Shared {
            common_git_dir,
            blob_sha256,
        } => {
            let blob = match rebound_base {
                Some((staged_base, rebound_root)) => {
                    // The manifest describes the blob's SQLite contents, which
                    // now record `rebound_root`; generation, head and epoch are
                    // what `rebind_staged` left alone.
                    let mut manifest = blob_manifest.ok_or_else(|| {
                        "a format-3 stack base must carry its manifest.json".to_string()
                    })?;
                    manifest.source_repo_root = rebound_root;
                    manifest.base_sqlite_sha256 = lease.base.sha256.clone();
                    lease.base_blob_sha256 = Some(lease.base.sha256.clone());
                    Some(BlobToPlace {
                        blob_sha256: lease.base.sha256.clone(),
                        base: staged_base,
                        csr: live.csr.clone(),
                        manifest,
                    })
                }
                None => {
                    debug_assert_eq!(
                        lease.base_blob_sha256.as_deref(),
                        Some(blob_sha256.as_str())
                    );
                    None
                }
            };
            lease.common_git_dir = Some(path_to_utf8(&common_git_dir, "common git dir")?);
            let target = StackBase::Shared {
                common_git_dir: common_git_dir.clone(),
                blob_sha256: lease.base.sha256.clone(),
            };
            // A rebound blob already published at its new address (another lane
            // rebound first) is reused only when it is the same content.
            let blob = match blob {
                Some(blob) if fs::symlink_metadata(target.dir()).is_ok() => {
                    let existing = LiveStackBase::find(&lease, &target)?;
                    verify_stack_base(&lease, &existing.files()).map_err(|e| {
                        format!(
                            "{} already holds a shared base blob that does not match ({e}); \
                             refusing to replace a blob other lanes may lease",
                            target.dir().display()
                        )
                    })?;
                    drop(blob);
                    None
                }
                other => other,
            };
            let plan = SharedBasePlan::new(common_git_dir, blob, &lease, new_root)?;
            (target.dir(), None, Some(plan))
        }
    };

    Ok(StagedStackRebind {
        lease_live: lease_live.to_path_buf(),
        base_dir,
        private_rebound_base,
        shared,
        updated_lease: lease,
    })
}

/// Commits a prepared stack rebind: a Format-2 lane's rebound private base, or
/// a Format-3 lane's registry record (its blob was published by the caller,
/// which holds the shared bases lock), then the lease, restamped from the base
/// it now points at.
fn commit_rebind_stack_lease(
    mut plan: StagedStackRebind,
    repo_root: &Path,
    config_dir: &Path,
) -> Result<(), String> {
    let base_live = plan.base_dir.join(BASE_SQLITE_NAME);
    if let Some(ref staged_base) = plan.private_rebound_base {
        install_store_file(repo_root, config_dir, staged_base, &base_live, Some(0o444))?;
        remove_sqlite_sidecars(&base_live);
    }
    if let Some(shared) = &plan.shared {
        shared.register()?;
    }

    // Stat the placed base.sqlite (and optional CSR) AFTER any rename so
    // ctime_ns, mtime_ns, ino, dev, and len match the live file exactly.
    let base_file = File::open(&base_live).map_err(|e| {
        format!(
            "cannot open placed base.sqlite {}: {e}",
            base_live.display()
        )
    })?;
    plan.updated_lease.base =
        compute_file_record(&base_file, plan.updated_lease.base.sha256.clone())?;

    if let Some(ref mut csr_rec) = plan.updated_lease.csr {
        let csr_live = plan.base_dir.join(BASE_CSR_NAME);
        let csr_file = File::open(&csr_live)
            .map_err(|e| format!("cannot open base.sqlite.csr {}: {e}", csr_live.display()))?;
        *csr_rec = compute_file_record(&csr_file, csr_rec.sha256.clone())?;
    }

    let bytes = serde_json::to_vec_pretty(&plan.updated_lease)
        .map_err(|e| format!("failed to serialize stack_lease.json: {e}"))?;
    let folder = store_folder(repo_root, config_dir, &plan.lease_live);
    crate::fs_entry::install_inside(&folder, &plan.lease_live, &mut bytes.as_slice(), None)?;
    Ok(())
}

/// Computes `FileRecord` metadata using the exact same platform stat fields as
/// `devmap_query::stacked::file_record`.
fn compute_file_record(file: &File, sha256: String) -> Result<FileRecord, String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat file for FileRecord: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let nanos = |secs: i64, nsec: i64| {
            u64::try_from(secs)
                .unwrap_or(0)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::try_from(nsec).unwrap_or(0))
        };
        Ok(FileRecord {
            sha256,
            len: meta.len(),
            mtime_ns: nanos(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: nanos(meta.ctime(), meta.ctime_nsec()),
            ino: meta.ino(),
            dev: meta.dev(),
            ino_hi: 0,
        })
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let (dev, ino, ino_hi) = devmap_extract::safe_fs::FileIdentity::of_file(file)
            .map_err(|e| format!("cannot read file identity: {e}"))?
            .parts();
        Ok(FileRecord {
            sha256,
            len: meta.len(),
            mtime_ns,
            ctime_ns: mtime_ns,
            ino,
            dev,
            ino_hi,
        })
    }
}

// ---------------------------------------------------------------------------
// SQLite & path helpers
// ---------------------------------------------------------------------------

/// A consistent single-file copy of a live database (`VACUUM INTO`), what its
/// write-ahead log holds included. `src` is opened read-only.
pub(crate) fn snapshot_sqlite(src: &Path, dst: &Path) -> Result<(), String> {
    let src_conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open SQLite store {}: {e}", src.display()))?;
    src_conn
        .set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(|e| format!("cannot enable defensive mode on {}: {e}", src.display()))?;
    src_conn
        .execute_batch("PRAGMA trusted_schema = OFF;")
        .map_err(|e| format!("cannot disable trusted_schema on {}: {e}", src.display()))?;

    let dst_str = path_to_utf8(dst, "staged SQLite snapshot path")?;
    let _ = fs::remove_file(dst);
    src_conn
        .execute("VACUUM INTO ?1", [dst_str.as_str()])
        .map_err(|e| format!("SQLite snapshot failed for {}: {e}", src.display()))?;
    src_conn
        .close()
        .map_err(|(_, e)| format!("cannot close source SQLite {}: {e}", src.display()))?;
    Ok(())
}

pub(crate) fn verify_sqlite_integrity(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| {
        format!(
            "cannot open SQLite {} for integrity check: {e}",
            path.display()
        )
    })?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(|e| format!("cannot enable defensive mode on {}: {e}", path.display()))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cell_size_check = ON;")
        .map_err(|e| {
            format!(
                "cannot configure integrity pragmas on {}: {e}",
                path.display()
            )
        })?;
    let outcome: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|e| format!("SQLite quick_check failed on {}: {e}", path.display()))?;
    if !outcome.eq_ignore_ascii_case("ok") {
        return Err(format!(
            "SQLite integrity check failed on {}: {outcome}",
            path.display()
        ));
    }
    Ok(())
}

fn read_workbench_version(path: &Path) -> Result<i64, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open workbench.sqlite {}: {e}", path.display()))?;
    conn.query_row("SELECT version FROM work_meta WHERE id = 1", [], |row| {
        row.get(0)
    })
    .map_err(|e| format!("cannot read work_meta.version in {}: {e}", path.display()))
}

fn read_sqlite_user_version(path: &Path) -> Result<i64, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open SQLite {}: {e}", path.display()))?;
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read PRAGMA user_version in {}: {e}", path.display()))
}

fn read_devmap_schema_version(path: &Path) -> Result<i32, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open devmap.sqlite {}: {e}", path.display()))?;
    let from_meta: rusqlite::Result<i32> = conn.query_row(
        "SELECT CAST(value AS INTEGER) FROM store_meta WHERE key = 'schema_version'",
        [],
        |row| row.get(0),
    );
    if let Ok(v) = from_meta {
        return Ok(v);
    }
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| {
            format!(
                "cannot read devmap schema version in {}: {e}",
                path.display()
            )
        })
}

fn read_table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("cannot inspect table {table}: {e}"))?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("cannot read columns for {table}: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot collect columns for {table}: {e}"))?;
    Ok(cols)
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, String> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .map_err(|e| format!("cannot check table {table}: {e}"))?;
    Ok(count > 0)
}

fn remove_sqlite_sidecars(db_path: &Path) {
    let base = db_path.as_os_str().to_os_string();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = base.clone();
        sidecar.push(suffix);
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
}

fn canonicalize_git_repo(path: &Path) -> Result<PathBuf, String> {
    let canon = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve repository path {}: {e}", path.display()))?;
    if !canon.is_dir() {
        return Err(format!(
            "repository path {} is not a directory",
            canon.display()
        ));
    }
    let _ = resolve_common_git_dir_offline(&canon)?;
    Ok(canon)
}

/// Resolves a repository's canonical common Git directory purely from `.git`
/// metadata on disk without spawning `git` or executing any repository hooks.
fn resolve_common_git_dir_offline(repo_root: &Path) -> Result<PathBuf, String> {
    let dot_git = repo_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).map_err(|_| {
        format!(
            "{} is not a valid Git repository (missing .git)",
            repo_root.display()
        )
    })?;
    let git_dir = if meta.is_dir() {
        dot_git
            .canonicalize()
            .map_err(|e| format!("cannot canonicalize {}: {e}", dot_git.display()))?
    } else if meta.is_file() {
        let text = fs::read_to_string(&dot_git)
            .map_err(|e| format!("cannot read gitfile {}: {e}", dot_git.display()))?;
        let raw = text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("malformed gitfile {}", dot_git.display()))?;
        let p = Path::new(raw);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        };
        joined
            .canonicalize()
            .map_err(|e| format!("cannot resolve gitdir {}: {e}", joined.display()))?
    } else {
        return Err(format!(
            "{} has an unsupported .git entry",
            repo_root.display()
        ));
    };

    if !git_dir.join("HEAD").is_file() {
        return Err(format!(
            "{} is not a valid Git directory (missing HEAD)",
            git_dir.display()
        ));
    }

    let commondir_file = git_dir.join("commondir");
    if commondir_file.is_file() {
        let rel = fs::read_to_string(&commondir_file)
            .map_err(|e| format!("cannot read {}: {e}", commondir_file.display()))?;
        let trimmed = rel.trim();
        let common = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            git_dir.join(trimmed)
        };
        common
            .canonicalize()
            .map_err(|e| format!("cannot resolve commondir {}: {e}", common.display()))
    } else {
        Ok(git_dir)
    }
}

fn find_devmap_sqlite(repo_root: &Path) -> Option<(PathBuf, String)> {
    let candidates = [
        (
            ".devcouncil/codeintel/devmap.sqlite",
            repo_root.join(".devcouncil/codeintel/devmap.sqlite"),
        ),
        (
            ".devmap/devmap.sqlite",
            repo_root.join(".devmap/devmap.sqlite"),
        ),
    ];
    for (rel, path) in candidates {
        if path.is_file() {
            return Some((path, rel.to_string()));
        }
    }
    None
}

fn find_all_devmap_sqlites(repo_root: &Path) -> Vec<PathBuf> {
    [
        repo_root.join(".devcouncil/codeintel/devmap.sqlite"),
        repo_root.join(".devmap/devmap.sqlite"),
    ]
    .into_iter()
    .filter(|p| p.is_file())
    .collect()
}

/// The destination of a store whose place the archive names: `current`, or that store's
/// place under either state directory. Anything else would let an archive's author pick a
/// file of the repository to overwrite.
fn known_place(
    repo_root: &Path,
    named: Option<&str>,
    current: PathBuf,
    places: &[&str],
) -> Result<PathBuf, String> {
    let Some(named) = named else {
        return Ok(current);
    };
    let dst = repo_root.join(named);
    if places.contains(&named) || dst == current {
        validate_safe_rel_path(named)?;
        return Ok(dst);
    }
    Err(format!(
        "the archive names {named:?}, which is not a place Waylode keeps this store"
    ))
}

fn resolve_devmap_dest(repo_root: &Path, named: Option<&str>) -> Result<PathBuf, String> {
    let current = repo_root.join(".devcouncil/codeintel/devmap.sqlite");
    let places = [
        ".devcouncil/codeintel/devmap.sqlite",
        ".devmap/codeintel/devmap.sqlite",
        ".devmap/devmap.sqlite",
    ];
    known_place(repo_root, named, current, &places)
}

fn resolve_stack_lease_dest(repo_root: &Path, named: Option<&str>) -> Result<PathBuf, String> {
    let places = [
        ".devcouncil/codeintel/stack_lease.json",
        ".devmap/codeintel/stack_lease.json",
    ];
    known_place(repo_root, named, stack_lease_path(repo_root), &places)
}

pub(crate) fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The primary checkout root behind a common Git directory named `.git`. A bare
/// repository has no primary checkout, so it yields `None`.
pub(crate) fn primary_root_from_common_git_dir(common_git_dir: &Path) -> Option<PathBuf> {
    if common_git_dir.file_name() == Some(std::ffi::OsStr::new(".git")) {
        common_git_dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
    } else {
        None
    }
}

fn rewrite_path_prefix_any(
    path: &Path,
    old_root: &Path,
    old_primary_root: Option<&Path>,
    new_root: &Path,
) -> Option<PathBuf> {
    rewrite_path_prefix(path, old_root, new_root).or_else(|| {
        old_primary_root.and_then(|primary| rewrite_path_prefix(path, primary, new_root))
    })
}

/// Enumerates and reads `.json` record files in `dir`, rejecting symlinks,
/// non-regular files, path-traversal or invalid record IDs, and oversized files.
/// Returns sorted `(filename, id_stem, bytes)` triples.
fn collect_record_files_in_dir(
    dir: &Path,
    kind_label: &str,
    max_bytes: usize,
    validate_id: impl Fn(&str) -> bool,
) -> Result<Vec<(String, String, Vec<u8>)>, String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "cannot inspect {kind_label} records directory {}: {e}",
                dir.display()
            ))
        }
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "{kind_label} records directory {} is a symbolic link; refusing to read",
                dir.display()
            ))
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "{kind_label} records path {} is not a directory",
                dir.display()
            ))
        }
        Ok(_) => {}
    }

    let entries = fs::read_dir(dir).map_err(|e| {
        format!(
            "cannot read {kind_label} records directory {}: {e}",
            dir.display()
        )
    })?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            format!(
                "cannot read entry in {kind_label} records directory {}: {e}",
                dir.display()
            )
        })?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            return Err(format!(
                "non-UTF-8 filename in {kind_label} records directory {}",
                dir.display()
            ));
        };
        if !name_str.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot inspect {kind_label} record {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{kind_label} record {} is a symbolic link; refusing to read",
                path.display()
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "{kind_label} record {} is not a regular file",
                path.display()
            ));
        }
        names.push(name_str.to_owned());
    }
    names.sort_unstable();

    let mut out = Vec::with_capacity(names.len());
    for filename in names {
        let stem = filename
            .strip_suffix(".json")
            .ok_or_else(|| format!("invalid {kind_label} record filename {filename:?}"))?;
        if filename.contains('/')
            || filename.contains('\\')
            || filename.contains('\0')
            || filename == ".."
            || !validate_id(stem)
        {
            return Err(format!(
                "unsafe or invalid {kind_label} record filename {filename:?}"
            ));
        }
        let id = stem.to_owned();
        let path = dir.join(&filename);
        let bytes = crate::fs_entry::read_bounded_nofollow(&path, max_bytes)
            .map_err(|e| format!("cannot read {kind_label} record {}: {e}", path.display()))?;
        out.push((filename, id, bytes));
    }
    Ok(out)
}

/// Validates an archive entry path for a campaign or restack record, returning
/// `(filename, id_stem)` when it sits directly under `expected_prefix` with a valid ID.
pub(crate) fn parse_record_archive_filename<'a>(
    archive_path: &'a str,
    expected_prefix: &str,
    validate_id: impl Fn(&str) -> bool,
) -> Result<(&'a str, &'a str), String> {
    let filename = archive_path.strip_prefix(expected_prefix).ok_or_else(|| {
        format!("unexpected archive path {archive_path:?} (expected prefix {expected_prefix:?})")
    })?;
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
        || filename == "."
        || filename == ".."
    {
        return Err(format!(
            "unsafe archive record filename in {archive_path:?}"
        ));
    }
    let id = filename
        .strip_suffix(".json")
        .ok_or_else(|| format!("archive record {archive_path:?} must end with .json"))?;
    if !validate_id(id) {
        return Err(format!("invalid record id {id:?} in {archive_path:?}"));
    }
    Ok((filename, id))
}

/// Fails if `dir` already contains any `.json` record file (or is unreadable/symlinked).
pub(crate) fn refuse_existing_json_records(dir: &Path, reason: &str) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot look at {}: {e}", dir.display())),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{} is a symbolic link; {reason}", dir.display()))
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(format!("{} already exists; {reason}", dir.display()))
        }
        Ok(_) => {}
    }
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read entry in {}: {e}", dir.display()))?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".json"))
        {
            return Err(format!(
                "{} already exists; {reason}",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

/// A kind of record that earlier versions kept as `<state_dir>/<folder>/<repo-key>/<id>.json`
/// and `repo-records.v1.sqlite` imports the first time it is opened for the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LooseKind {
    Campaign,
    Restack,
}

/// One such file, read and checked.
#[derive(Clone, Debug)]
pub(crate) struct LooseRecord {
    pub(crate) filename: String,
    pub(crate) id: String,
    pub(crate) text: String,
}

impl LooseKind {
    pub(crate) const ALL: [Self; 2] = [Self::Campaign, Self::Restack];

    /// Its folder, which is also its kind in the store.
    pub(crate) fn folder(self) -> &'static str {
        match self {
            Self::Campaign => crate::path_layout::CAMPAIGN_RECORDS,
            Self::Restack => crate::path_layout::RESTACK_RECORDS,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Campaign => "campaign",
            Self::Restack => "restack",
        }
    }

    pub(crate) fn max_bytes(self) -> usize {
        match self {
            Self::Campaign => crate::campaigns::dag::MAX_RECORD_BYTES,
            Self::Restack => crate::engine::post_land_restack::RECORD_CAP_BYTES,
        }
    }

    pub(crate) fn valid_id(self, id: &str) -> bool {
        match self {
            Self::Campaign => crate::campaigns::dag::validate_identifier(id),
            Self::Restack => crate::engine::post_land_restack::validate_record_id(id).is_ok(),
        }
    }

    /// Checks a file's content against its name, size and the rules of its kind.
    fn check(self, filename: String, id: String, bytes: Vec<u8>) -> Result<LooseRecord, String> {
        match self {
            Self::Campaign => {
                crate::campaigns::dag::validate_campaign_record_bytes(&bytes, &id)?;
            }
            Self::Restack => {
                crate::engine::post_land_restack::validate_restack_record_bytes(&bytes, &id)?;
            }
        }
        let text = String::from_utf8(bytes)
            .map_err(|e| format!("{} record {filename} is not UTF-8: {e}", self.label()))?;
        Ok(LooseRecord { filename, id, text })
    }

    /// Rewrites the host paths in a record from the first of `old_roots` that holds each,
    /// returning whether anything changed. Restack records have none.
    pub(crate) fn rebind(
        self,
        record: &mut LooseRecord,
        old_roots: &[&Path],
        new_root: &Path,
        force_repo_root: bool,
    ) -> Result<bool, String> {
        if self == Self::Restack {
            return Ok(false);
        }
        let Some(text) = crate::repo_records_store::rewrite_campaign_payload_prefixes(
            &record.text,
            old_roots,
            new_root,
            force_repo_root,
        )?
        else {
            return Ok(false);
        };
        if text.len() > self.max_bytes() {
            return Err(format!(
                "rebound campaign record {:?} exceeds maximum size ({} bytes)",
                record.id,
                self.max_bytes()
            ));
        }
        record.text = text;
        Ok(true)
    }
}

/// The records in `dir` that `store`, the records store and the repository's ID in it, has
/// not imported. A file it did import is an old copy that only stays as a backup, so
/// carrying it on would bring back what has been changed or removed since.
///
/// With `skip_stored`, for a repository whose own folder this is, a file whose ID the store
/// has is such a copy as well.
pub(crate) fn unimported_records(
    kind: LooseKind,
    dir: &Path,
    store: Option<(&Connection, &str)>,
    skip_stored: bool,
) -> Result<Vec<LooseRecord>, String> {
    if let (Some((conn, repo_id)), Some(key)) = (store, dir.file_name().and_then(|n| n.to_str())) {
        if crate::repo_records_store::is_legacy_imported(conn, repo_id, kind.folder(), key)? {
            return Ok(Vec::new());
        }
    }
    let files =
        collect_record_files_in_dir(dir, kind.label(), kind.max_bytes(), |id| kind.valid_id(id))?;
    let mut records = Vec::with_capacity(files.len());
    for (filename, id, bytes) in files {
        if let (true, Some((conn, repo_id))) = (skip_stored, store) {
            if crate::repo_records_store::has_record(conn, repo_id, kind.folder(), &id)? {
                continue;
            }
        }
        records.push(kind.check(filename, id, bytes)?);
    }
    Ok(records)
}

/// Reads and checks a staged record that an archive names `archive_path`.
pub(crate) fn read_archived_record(
    kind: LooseKind,
    archive_path: &str,
    prefix: &str,
    staged: &Path,
) -> Result<LooseRecord, String> {
    let (filename, id) =
        parse_record_archive_filename(archive_path, prefix, |id| kind.valid_id(id))?;
    let bytes = crate::fs_entry::read_bounded_nofollow(staged, kind.max_bytes())
        .map_err(|e| format!("cannot read staged {} record {filename}: {e}", kind.label()))?;
    kind.check(filename.to_owned(), id.to_owned(), bytes)
}

/// Puts records from files into a store, each kind in one transaction.
pub(crate) fn fold_loose<'a>(
    conn: &mut Connection,
    repo_id: &str,
    records: impl Iterator<Item = (LooseKind, &'a LooseRecord)>,
    on_stored: crate::repo_records_store::OnStored,
) -> Result<(), String> {
    let records: Vec<_> = records.collect();
    for kind in LooseKind::ALL {
        let rows: Vec<(String, String)> = records
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, record)| (record.id.clone(), record.text.clone()))
            .collect();
        crate::repo_records_store::fold_records(
            conn,
            repo_id,
            kind.folder(),
            None,
            &rows,
            on_stored,
        )?;
    }
    Ok(())
}

/// Writes `record` to the staging directory. `tag` keeps two sets of one kind apart.
fn stage_record(
    staging: &Path,
    kind: LooseKind,
    tag: &str,
    record: &LooseRecord,
) -> Result<PathBuf, String> {
    let dir = staging.join(format!("{}{tag}", kind.folder()));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create staged directory {}: {e}", dir.display()))?;
    let staged = dir.join(&record.filename);
    fs::write(&staged, &record.text).map_err(|e| {
        format!(
            "cannot stage {} record {}: {e}",
            kind.label(),
            record.filename
        )
    })?;
    Ok(staged)
}

/// Stages the campaign and restack records of a repository that moved.
///
/// Rows of `repo-records.v1.sqlite` are found by the portable ID, which moves with the
/// repository, so only the paths in them change. A file that no import has taken in yet is
/// found by where the repository was. It goes into the store, with its original kept as an
/// import keeps it; where there is no store or no ID, it moves to the folder for the new
/// place instead. A different record of the same ID already there stops the rebind.
#[allow(clippy::too_many_arguments)]
fn rebind_repo_records(
    opts: &RebindOptions,
    staging: &Path,
    old_root: &Path,
    old_common_git_dir: Option<&Path>,
    old_primary_root: Option<&Path>,
    new_root: &Path,
    new_common_git_dir: &Path,
    report: &mut RebindReport,
    staged_swaps: &mut Vec<(PathBuf, PathBuf, Option<u32>, bool)>,
    post_commit_removals: &mut Vec<PathBuf>,
) -> Result<(), String> {
    // A linked worktree may be inside the primary checkout, so it is matched first.
    let old_roots: Vec<&Path> = std::iter::once(old_root).chain(old_primary_root).collect();

    let live_store = crate::repo_records_store::store_in(&opts.config_dir);
    let staged_store = staging.join(crate::repo_records_store::REPO_RECORDS_DB_FILE);
    if let Some(live) = &live_store {
        snapshot_sqlite(live, &staged_store)?;
        verify_sqlite_integrity(&staged_store)?;
        report.campaign_rows_updated = crate::repo_records_store::rebind_campaigns_from_roots(
            &staged_store,
            &old_roots,
            new_root,
        )?;
    }
    let repo_id = crate::portable_repo_id::read_for_common_dir(new_common_git_dir);
    let mut store = match (&live_store, &repo_id) {
        (Some(_), Some(id)) => Some((
            crate::repo_records_store::open_staged_rw(&staged_store)?,
            id.as_str(),
        )),
        _ => None,
    };

    // A linked worktree's records are kept under its family's common Git directory.
    let old_common = old_common_git_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| old_root.join(".git"));
    // A repository that is still at the old path (this host's own, when the new one came from
    // another host) still finds its files there, and they are not this one's to take.
    let old_repo_remains = old_common.is_dir()
        && crate::engine::process::canonicalize_plain(&old_common).ok()
            != crate::engine::process::canonicalize_plain(new_common_git_dir).ok();

    for kind in LooseKind::ALL {
        let old_dir = crate::path_layout::repo_records_dir_lexical_in(
            &opts.config_dir,
            kind.folder(),
            &old_common,
        );
        let new_dir = crate::path_layout::repo_records_dir_in(
            &opts.config_dir,
            kind.folder(),
            new_common_git_dir,
        )?;
        let mut rebound = 0usize;

        // Files already at the destination key: just imported from an archive by
        // `portable.sh up`, or there all along in a same-path rebuild.
        let reader = store.as_ref().map(|(conn, id)| (conn, *id));
        let mut here = unimported_records(kind, &new_dir, reader, true)?;
        for record in &mut here {
            if kind.rebind(record, &old_roots, new_root, false)? {
                let staged = stage_record(staging, kind, "-in-place", record)?;
                let dst = new_dir.join(&record.filename);
                staged_swaps.push((staged, dst, Some(0o600), false));
                rebound += 1;
            }
        }

        if old_dir != new_dir && old_repo_remains {
            // Theirs may be broken without stopping this rebind.
            report.records_left_at_old_root += unimported_records(kind, &old_dir, reader, false)
                .map_or_else(
                    |error| {
                        log::warn!(target: "workspace", "records left in place: {error}");
                        1
                    },
                    |records| records.len(),
                );
        } else if old_dir != new_dir {
            let mut records = unimported_records(kind, &old_dir, reader, false)?;
            for record in &mut records {
                kind.rebind(record, &old_roots, new_root, false)?;
                // The same one, left by a rebind that stopped halfway, is no conflict.
                let conflict =
                    |there: &LooseRecord| there.id == record.id && there.text != record.text;
                if here.iter().any(conflict) {
                    return Err(format!(
                        "{} record {} already exists at {}; refusing to overwrite during rebind",
                        kind.label(),
                        record.filename,
                        new_dir.display()
                    ));
                }
            }
            rebound += records.len();
            if let Some((conn, repo_id)) = &mut store {
                let rows: Vec<(String, String)> = records
                    .into_iter()
                    .map(|record| (record.id, record.text))
                    .collect();
                if !rows.is_empty() {
                    crate::repo_records_store::fold_records(
                        conn,
                        repo_id,
                        kind.folder(),
                        old_dir.file_name().and_then(|name| name.to_str()),
                        &rows,
                        crate::repo_records_store::OnStored::Refuse,
                    )?;
                }
            } else {
                for record in &records {
                    let dst = new_dir.join(&record.filename);
                    let staged = stage_record(staging, kind, "-moved", record)?;
                    staged_swaps.push((staged, dst, Some(0o600), false));
                    post_commit_removals.push(old_dir.join(&record.filename));
                }
            }
        }
        match kind {
            LooseKind::Campaign => report.campaigns_rebound = rebound,
            LooseKind::Restack => report.restacks_rebound = rebound,
        }
    }

    drop(store);
    if let Some(live) = live_store {
        verify_sqlite_integrity(&staged_store)?;
        staged_swaps.push((staged_store, live, Some(0o600), true));
    }
    Ok(())
}

fn rewrite_path_prefix(path: &Path, old_root: &Path, new_root: &Path) -> Option<PathBuf> {
    let tail = path.strip_prefix(old_root).ok()?;
    if tail.as_os_str().is_empty() {
        Some(new_root.to_path_buf())
    } else {
        Some(new_root.join(tail))
    }
}

fn path_to_utf8(path: &Path, label: &str) -> Result<String, String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("{label} is not valid UTF-8: {}", path.display()))
}

fn rel_path_to_posix(rel: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => {
                let s = s
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 relative path component".to_string())?;
                parts.push(s);
            }
            _ => return Err(format!("unsafe relative path {}", rel.display())),
        }
    }
    Ok(parts.join("/"))
}

fn validate_safe_rel_path(rel: &str) -> Result<(), String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(format!("unsafe relative archive path {rel:?}"));
    }
    for comp in Path::new(rel).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!("unsafe path component in {rel:?}"));
        }
    }
    Ok(())
}

fn hash_file(path: &Path) -> Result<(u64, String), String> {
    let mut file =
        File::open(path).map_err(|e| format!("cannot open {} for hashing: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("cannot read {} for hashing: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((total, hex))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The folder a store file must stay in: the profile, the repository, or the state
/// directory when `DEVMAP_HOME` keeps that outside both.
fn store_folder(repo_root: &Path, config_dir: &Path, dst: &Path) -> PathBuf {
    let folder = if dst.starts_with(config_dir) {
        config_dir
    } else {
        repo_root
    };
    crate::workspace_pack::store_folder(repo_root, folder, dst)
}

fn check_store_file(repo_root: &Path, config_dir: &Path, dst: &Path) -> Result<(), String> {
    crate::fs_entry::check_inside(&store_folder(repo_root, config_dir, dst), dst).map(drop)
}

/// Installs every store in `plan`, then runs `finish`. With `take_back`, set when none of
/// the destinations existed, a failure removes the ones already installed; without it they
/// may have replaced a file, and what that held is gone.
fn install_stores(
    repo_root: &Path,
    config_dir: &Path,
    plan: &[(PathBuf, PathBuf, Option<u32>, bool)],
    take_back: bool,
    finish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut installed: Vec<&Path> = Vec::new();
    let install = || {
        for (staged_path, dst_path, mode, is_sqlite) in plan {
            install_store_file(repo_root, config_dir, staged_path, dst_path, *mode)?;
            installed.push(dst_path);
            if *is_sqlite {
                remove_sqlite_sidecars(dst_path);
            }
        }
        finish()
    };
    let result = install();
    if let (Err(error), true) = (&result, take_back) {
        for path in installed {
            fs::remove_file(path)
                .map_err(|e| format!("{error}; and cannot take back {}: {e}", path.display()))?;
        }
    }
    result
}

/// Installs one staged file, through the write `workspace unpack` shares.
fn install_store_file(
    repo_root: &Path,
    config_dir: &Path,
    staged: &Path,
    dst: &Path,
    mode: Option<u32>,
) -> Result<(), String> {
    let mut source =
        File::open(staged).map_err(|e| format!("cannot open {}: {e}", staged.display()))?;
    crate::fs_entry::install_inside(
        &store_folder(repo_root, config_dir, dst),
        dst,
        &mut source,
        mode,
    )
}

// ---------------------------------------------------------------------------
// Pure-Rust POSIX ustar tar writer & strict reader (zero extra dependencies)
// ---------------------------------------------------------------------------

fn write_tar_entry(out: &mut File, archive_path: &str, local_path: &Path) -> Result<(), String> {
    validate_safe_rel_path(archive_path)?;
    let meta = fs::metadata(local_path)
        .map_err(|e| format!("cannot stat {} for archive: {e}", local_path.display()))?;
    let size = meta.len();
    if size > MAX_ENTRY_BYTES {
        return Err(format!(
            "entry {archive_path} ({size} bytes) exceeds archive cap"
        ));
    }

    let mut header = [0u8; 512];
    let path_bytes = archive_path.as_bytes();
    if path_bytes.len() <= 100 {
        header[..path_bytes.len()].copy_from_slice(path_bytes);
    } else {
        // Split into ustar prefix (<=155) and name (<=100) at a '/'.
        let split_idx = archive_path
            .rfind('/')
            .ok_or_else(|| format!("archive path too long for tar header: {archive_path}"))?;
        let prefix = &archive_path.as_bytes()[..split_idx];
        let name = &archive_path.as_bytes()[split_idx + 1..];
        if prefix.len() > 155 || name.len() > 100 {
            return Err(format!(
                "archive path too long for tar header: {archive_path}"
            ));
        }
        header[..name.len()].copy_from_slice(name);
        header[345..345 + prefix.len()].copy_from_slice(prefix);
    }

    write_octal_field(&mut header[100..108], 0o600);
    write_octal_field(&mut header[108..116], 0);
    write_octal_field(&mut header[116..124], 0);
    write_octal_field(&mut header[124..136], size);
    write_octal_field(&mut header[136..148], 0);
    header[148..156].fill(b' ');
    header[156] = b'0'; // regular file
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let chksum_str = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(chksum_str.as_bytes());

    out.write_all(&header)
        .map_err(|e| format!("failed to write tar header for {archive_path}: {e}"))?;

    let mut src = File::open(local_path)
        .map_err(|e| format!("failed to open {} for archiving: {e}", local_path.display()))?;
    let copied = std::io::copy(&mut src, out)
        .map_err(|e| format!("failed to write tar payload for {archive_path}: {e}"))?;
    if copied != size {
        return Err(format!("size changed while archiving {archive_path}"));
    }

    let rem = (size % 512) as usize;
    if rem != 0 {
        let pad = [0u8; 512];
        out.write_all(&pad[..512 - rem])
            .map_err(|e| format!("failed to write tar padding for {archive_path}: {e}"))?;
    }
    Ok(())
}

fn finish_tar(out: &mut File) -> Result<(), String> {
    let eof = [0u8; 1024];
    out.write_all(&eof)
        .map_err(|e| format!("failed to write tar EOF blocks: {e}"))
}

fn write_octal_field(slot: &mut [u8], value: u64) {
    let width = slot.len() - 1;
    let formatted = format!("{value:0width$o}");
    let bytes = formatted.as_bytes();
    let start = bytes.len().saturating_sub(width);
    slot[..width].copy_from_slice(&bytes[start..]);
    slot[width] = 0;
}

fn extract_tar_archive(
    archive_path: &Path,
    staging_dir: &Path,
) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut file = File::open(archive_path)
        .map_err(|e| format!("cannot open archive {}: {e}", archive_path.display()))?;
    let mut extracted = BTreeMap::new();
    let mut header = [0u8; 512];
    let mut entry_count = 0usize;

    loop {
        if !read_exact_or_eof(&mut file, &mut header)? {
            return Err(format!(
                "truncated archive {}: unexpected EOF before tar trailer",
                archive_path.display()
            ));
        }

        if header.iter().all(|&b| b == 0) {
            break;
        }

        entry_count += 1;
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(format!(
                "archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
            ));
        }

        // Verify header checksum.
        let expected_sum = parse_octal_field(&header[148..156])?;
        let mut check_buf = header;
        check_buf[148..156].fill(b' ');
        let actual_sum: u64 = check_buf.iter().map(|&b| u64::from(b)).sum();
        if actual_sum != expected_sum {
            return Err(format!(
                "corrupt tar header checksum in archive {}",
                archive_path.display()
            ));
        }

        // Only regular files are permitted.
        let typeflag = header[156];
        if typeflag != b'0' && typeflag != 0 {
            return Err(format!(
                "refusing unsupported tar entry type {typeflag:#x} in archive"
            ));
        }

        let name = read_c_string(&header[0..100])?;
        let prefix = read_c_string(&header[345..500])?;
        let archive_rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        validate_safe_rel_path(&archive_rel)?;

        if extracted.contains_key(&archive_rel) {
            return Err(format!("duplicate archive entry {archive_rel:?}"));
        }

        let size = parse_octal_field(&header[124..136])?;
        if size > MAX_ENTRY_BYTES {
            return Err(format!(
                "archive entry {archive_rel:?} exceeds maximum size ({MAX_ENTRY_BYTES} bytes)"
            ));
        }

        let dst = staging_dir.join("extracted").join(&archive_rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create extraction dir {}: {e}", parent.display()))?;
        }

        {
            let mut out = File::create(&dst)
                .map_err(|e| format!("cannot create extracted file {}: {e}", dst.display()))?;
            let mut limited = (&mut file).take(size);
            let copied = std::io::copy(&mut limited, &mut out)
                .map_err(|e| format!("cannot extract {archive_rel:?}: {e}"))?;
            if copied != size {
                return Err(format!(
                    "truncated archive {}: entry {archive_rel:?} ended early ({copied} of {size} bytes)",
                    archive_path.display()
                ));
            }
        }

        let rem = (size % 512) as usize;
        if rem != 0 {
            let mut pad = [0u8; 512];
            if !read_exact_or_eof(&mut file, &mut pad[..512 - rem])? {
                return Err(format!(
                    "truncated archive {}: missing padding after {archive_rel:?}",
                    archive_path.display()
                ));
            }
        }

        extracted.insert(archive_rel, dst);
    }

    Ok(extracted)
}

fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> Result<bool, String> {
    let mut read_total = 0usize;
    while read_total < buf.len() {
        let n = reader
            .read(&mut buf[read_total..])
            .map_err(|e| format!("failed reading archive: {e}"))?;
        if n == 0 {
            return Ok(false);
        }
        read_total += n;
    }
    Ok(true)
}

fn read_c_string(bytes: &[u8]) -> Result<String, String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end])
        .map(ToOwned::to_owned)
        .map_err(|_| "non-UTF-8 tar header field".to_string())
}

fn parse_octal_field(bytes: &[u8]) -> Result<u64, String> {
    let s = read_c_string(bytes)?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|e| format!("invalid octal value {trimmed:?} in tar header: {e}"))
}

/// Checks whether `trust_root` admits `repo_path` via a repository grant or
/// trusted folder without consulting process-global session state.
pub fn verify_persisted_trust_at(
    trust_root: &Path,
    repo_path: &Path,
) -> Result<crate::repository_trust::TrustScope, String> {
    crate::repository_trust::check_persisted_trust_at(trust_root, repo_path)
}

#[cfg(test)]
mod tests {
    use super::{install_stores, MAX_SUPPORTED_WORKBENCH_VERSION};

    /// Or the next run of the same import would meet its own files and refuse.
    #[test]
    fn an_import_that_replaces_nothing_takes_back_what_it_wrote_when_a_later_step_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let staged = root.join("staged");
        std::fs::write(&staged, "rows").unwrap();
        let first = root.join("first.sqlite");
        let run = |second: &str, take_back, finish: Result<(), String>| {
            let plan = [
                (staged.clone(), first.clone(), None, true),
                (root.join(second), root.join("second.sqlite"), None, true),
            ];
            install_stores(&root, &root, &plan, take_back, || finish)
        };
        run("missing", true, Ok(())).unwrap_err();
        assert!(!first.exists());
        run("staged", true, Err("lease".into())).unwrap_err();
        assert!(!first.exists() && !root.join("second.sqlite").exists());
        run("missing", false, Ok(())).unwrap_err();
        assert!(first.exists(), "it may have replaced one");
    }

    #[test]
    fn a_vendored_workbench_schema_is_one_this_rebind_has_reviewed() {
        assert_eq!(
            MAX_SUPPORTED_WORKBENCH_VERSION,
            crate::workbench::WORKBENCH_SCHEMA,
            "the vendored WORKBENCH_SCHEMA moved: review what the new schema stores before rebinding it"
        );
    }
}
