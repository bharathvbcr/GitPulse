// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Offline, local-first workspace pack and unpack (`waylode workspace pack` /
//! `waylode workspace unpack`).
//!
//! Archives and rebinds Waylode, DevMap, and Manvi workspace state in one
//! atomic, SHA-256-verified bundle with zero network calls and zero Labs
//! entitlement checks:
//! - `workbench.sqlite` (Manvi/Waylode workbench database, checkpointed via SQLite backup)
//! - `ledger.sqlite` (Action Ledger, checkpointed via SQLite backup)
//! - `terminal-sessions.v1.sqlite` (or legacy `terminal-sessions.v1.jsonl`)
//!   (Terminal session ledger, checkpointed via SQLite backup and rebound to destination root)
//! - `devmap.sqlite` (DevMap store, verified via `devmap_store::seed::verify_staged_integrity`
//!   and rebound via `devmap_store::seed::rebind_staged`)
//! - `stack_lease.json` + `stack/base.sqlite` (+ optional `base.sqlite.csr`, `delta.sqlite`),
//!   verified by content `sha256` and byte length on unpack
//! - Optional local refs metadata when `--include-refs` is passed (never bundles
//!   raw Git object history)
//!
//! Trust does not travel. An approval covers the directory a person approved, and an
//! archive is whatever its author made it, so a pack holds no approval and no key, and
//! unpacking one leaves the repository to be approved where it landed.

use crate::repo_records_store::OnStored;
use crate::workspace::migrate::{
    fold_loose, read_archived_record, unimported_records, LooseKind, LooseRecord,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const ARCHIVE_MAGIC: &[u8] = b"WAYLODE_WORKSPACE_PACK_V1\n";
const ARCHIVE_FORMAT_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackEntryKind {
    WorkbenchSqlite,
    LedgerSqlite,
    TerminalSessionsSqlite,
    TerminalSessionsJsonl,
    RepoRecordsSqlite,
    DevmapSqlite,
    StackLeaseJson,
    StackBaseSqlite,
    StackBaseCsr,
    StackDeltaSqlite,
    /// The writer's trust-signing key. Packs made between 2026-12-19 and 2026-12-21 hold
    /// one; it is never installed.
    TrustPortableKey,
    /// An approval from those packs, never installed either.
    TrustPortableGrant,
    LocalRefsJson,
    /// A persisted Campaign DAG supervisor JSON record (`<state_dir>/campaigns/<repo-key>/<id>.json`).
    CampaignRecordJson,
    /// A persisted post-land restack rollback JSON record (`<state_dir>/restacks/<repo-key>/<id>.json`).
    RestackRecordJson,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackEntry {
    pub kind: PackEntryKind,
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePackManifest {
    pub format_version: u32,
    pub repo_id: String,
    pub repo_name: String,
    pub source_repo_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_common_git_dir: Option<String>,
    pub created_at_unix_secs: u64,
    pub includes_refs: bool,
    pub entries: Vec<PackEntry>,
}

#[derive(Debug, Clone)]
pub struct PackOptions {
    pub repo_path: PathBuf,
    pub out_path: PathBuf,
    pub profile_dir: PathBuf,
    pub include_refs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackReport {
    pub archive_path: String,
    pub repo_id: String,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub includes_refs: bool,
    pub entries: Vec<String>,
    #[serde(default)]
    pub campaigns_packed: usize,
    #[serde(default)]
    pub restacks_packed: usize,
}

#[derive(Debug, Clone)]
pub struct UnpackOptions {
    pub archive_path: PathBuf,
    pub dest_repo_path: PathBuf,
    pub profile_dir: PathBuf,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnpackReport {
    pub repo_id: String,
    pub dest_repo_path: String,
    pub restored_entries: Vec<String>,
    pub rebound_terminal_rows: usize,
    #[serde(default)]
    pub rebound_campaign_rows: usize,
    pub includes_refs: bool,
    /// Trust entries the archive held, none of which was installed.
    pub trust_entries_ignored: usize,
    #[serde(default)]
    pub campaigns_unpacked: usize,
    #[serde(default)]
    pub restacks_unpacked: usize,
    #[serde(default)]
    pub campaigns_rebound: usize,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((total, hex))
}

/// Snapshot a live SQLite database into a clean single-file copy using
/// `VACUUM INTO` so WAL frames are checkpointed without mutating the source.
fn snapshot_sqlite(src: &Path, dst: &Path) -> Result<(), String> {
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    let conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open SQLite database {}: {e}", src.display()))?;
    let escaped = dst
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 snapshot path: {}", dst.display()))?
        .replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{escaped}';"))
        .map_err(|e| format!("cannot snapshot SQLite database {}: {e}", src.display()))?;
    Ok(())
}

/// Verify a staged SQLite database using defensive mode, `trusted_schema = OFF`,
/// `cell_size_check = ON`, and `PRAGMA quick_check(1)`. Fails closed on any
/// integrity error.
pub fn verify_sqlite_quick_check(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open staged SQLite {}: {e}", path.display()))?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(|e| format!("failed to enable SQLITE_DBCONFIG_DEFENSIVE: {e}"))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cell_size_check = ON;")
        .map_err(|e| format!("failed to configure defensive SQLite pragmas: {e}"))?;
    let outcome: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|e| format!("PRAGMA quick_check(1) failed on {}: {e}", path.display()))?;
    if !outcome.eq_ignore_ascii_case("ok") {
        return Err(format!(
            "staged SQLite {} failed PRAGMA quick_check(1): {outcome}",
            path.display()
        ));
    }
    Ok(())
}

/// Collect local refs (names -> OIDs) from `<common_git_dir>/packed-refs` and
/// `<common_git_dir>/refs/heads/` without bundling raw Git objects.
fn collect_local_refs(common_git_dir: &Path) -> BTreeMap<String, String> {
    let mut refs = BTreeMap::new();
    let packed = common_git_dir.join("packed-refs");
    if let Ok(content) = fs::read_to_string(&packed) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            if let (Some(oid), Some(name)) = (parts.next(), parts.next()) {
                refs.insert(name.to_owned(), oid.to_owned());
            }
        }
    }
    let heads_dir = common_git_dir.join("refs").join("heads");
    collect_loose_refs(&heads_dir, "refs/heads", &mut refs);
    refs
}

fn collect_loose_refs(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let full = format!("{prefix}/{name}");
        if path.is_dir() {
            collect_loose_refs(&path, &full, out);
        } else if path.is_file() {
            if let Ok(oid) = fs::read_to_string(&path) {
                let trimmed = oid.trim();
                if !trimmed.is_empty() {
                    out.insert(full, trimmed.to_owned());
                }
            }
        }
    }
}

fn make_staging_dir(prefix: &str, parent: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create parent directory {}: {e}", parent.display()))?;
    let dir = parent.join(format!(
        ".{prefix}-{}-{}",
        std::process::id(),
        now_unix_secs()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create staging directory {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The folder a store file must stay in: `folder`, or the state directory when
/// `DEVMAP_HOME` keeps that outside the repository.
pub(crate) fn store_folder(repo_root: &Path, folder: &Path, dest: &Path) -> PathBuf {
    if dest.starts_with(folder) {
        folder.to_path_buf()
    } else {
        devmap_extract::paths::state_dir(repo_root)
    }
}

/// Installs one staged file, through the write every import shares.
fn install(folder: &Path, staged: &Path, dest: &Path, mode: Option<u32>) -> Result<(), String> {
    let mut source =
        File::open(staged).map_err(|e| format!("cannot open {}: {e}", staged.display()))?;
    crate::fs_entry::install_inside(folder, dest, &mut source, mode)
}

/// Pack all Waylode, DevMap, and Manvi workspace state for a repository into
/// one offline, SHA-256-verified archive.
pub fn pack_workspace(opts: &PackOptions) -> Result<PackReport, String> {
    let repo_canon = fs::canonicalize(&opts.repo_path).map_err(|e| {
        format!(
            "cannot resolve repository path {}: {e}",
            opts.repo_path.display()
        )
    })?;
    let common_git_dir = crate::portable_repo_id::resolve_common_git_dir_fs(&repo_canon)
        .ok_or_else(|| format!("{} is not a Git repository checkout", repo_canon.display()))?;
    let repo_id = crate::portable_repo_id::ensure_for_common_dir(&common_git_dir)?;
    let repo_name = repo_canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repository")
        .to_owned();

    let out_parent = opts
        .out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = make_staging_dir("waylode-pack-stage", out_parent)?;

    let result = (|| -> Result<PackReport, String> {
        let mut staged_entries: Vec<(PackEntry, PathBuf)> = Vec::new();
        let mut add_staged =
            |kind: PackEntryKind, rel_path: &str, file_path: PathBuf| -> Result<(), String> {
                let (size, sha256) = sha256_file(&file_path)?;
                staged_entries.push((
                    PackEntry {
                        kind,
                        rel_path: rel_path.to_owned(),
                        size,
                        sha256,
                    },
                    file_path,
                ));
                Ok(())
            };

        // 1. Workbench database (Manvi/Waylode profile store)
        let workbench_src = crate::workbench::board_adoption::settled_board_in(&opts.profile_dir)?;
        if workbench_src.is_file() {
            let dst = stage.join("workbench.sqlite");
            snapshot_sqlite(&workbench_src, &dst)?;
            verify_sqlite_quick_check(&dst)?;
            add_staged(PackEntryKind::WorkbenchSqlite, "workbench.sqlite", dst)?;
        }

        // 2. Action Ledger (`.devcouncil/ledger.sqlite`)
        let ledger_src = repo_canon.join(".devcouncil").join("ledger.sqlite");
        if ledger_src.is_file() {
            let dst = stage.join("ledger.sqlite");
            snapshot_sqlite(&ledger_src, &dst)?;
            verify_sqlite_quick_check(&dst)?;
            add_staged(PackEntryKind::LedgerSqlite, "ledger.sqlite", dst)?;
        }

        // 3. Terminal session ledger (`terminal-sessions.v1.sqlite`, falling back to legacy JSONL)
        let sessions_db_src = opts
            .profile_dir
            .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        let sessions_jsonl_src = opts
            .profile_dir
            .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
        if sessions_db_src.is_file() {
            let dst = stage.join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
            snapshot_sqlite(&sessions_db_src, &dst)?;
            verify_sqlite_quick_check(&dst)?;
            crate::terminal::session_ledger::validate_sqlite_session_ledger(&dst)?;
            add_staged(
                PackEntryKind::TerminalSessionsSqlite,
                crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE,
                dst,
            )?;
        } else if sessions_jsonl_src.is_file() {
            let dst = stage.join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
            fs::copy(&sessions_jsonl_src, &dst)
                .map_err(|e| format!("cannot copy {}: {e}", sessions_jsonl_src.display()))?;
            add_staged(
                PackEntryKind::TerminalSessionsJsonl,
                crate::terminal::session_ledger::SESSION_LEDGER_FILE,
                dst,
            )?;
        }

        // 3b. Unified campaign & restack records (`repo-records.v1.sqlite`)
        let mut staged_store: Option<Connection> = None;
        if let Some(repo_records_src) = crate::repo_records_store::store_in(&opts.profile_dir) {
            let dst = stage.join(crate::repo_records_store::REPO_RECORDS_DB_FILE);
            snapshot_sqlite(&repo_records_src, &dst)?;
            verify_sqlite_quick_check(&dst)?;
            crate::repo_records_store::validate_sqlite_store(&dst)?;
            staged_store = Some(crate::repo_records_store::open_read_only(&dst)?);
            add_staged(
                PackEntryKind::RepoRecordsSqlite,
                crate::repo_records_store::REPO_RECORDS_DB_FILE,
                dst,
            )?;
        }

        // 4. DevMap store (`devmap.sqlite`)
        let devmap_src = devmap_extract::paths::store_path(&repo_canon);
        if devmap_src.is_file() {
            let dst = stage.join("devmap.sqlite");
            snapshot_sqlite(&devmap_src, &dst)?;
            devmap_store::seed::verify_staged_integrity(&dst)
                .map_err(|e| format!("devmap.sqlite failed integrity check: {e}"))?;
            add_staged(PackEntryKind::DevmapSqlite, "devmap.sqlite", dst)?;
        }

        // 5. Stacked DevMap lease & base snapshot
        let lease_src = devmap_extract::paths::stack_lease_path(&repo_canon);
        if lease_src.is_file() {
            let dst_lease = stage.join("stack_lease.json");
            fs::copy(&lease_src, &dst_lease)
                .map_err(|e| format!("cannot copy {}: {e}", lease_src.display()))?;
            add_staged(PackEntryKind::StackLeaseJson, "stack_lease.json", dst_lease)?;

            let stack_dir = lease_src.parent().unwrap_or(&repo_canon).join("stack");
            let base_src = stack_dir.join("base.sqlite");
            if base_src.is_file() {
                let dst_base = stage.join("stack_base.sqlite");
                fs::copy(&base_src, &dst_base)
                    .map_err(|e| format!("cannot copy {}: {e}", base_src.display()))?;
                devmap_store::seed::verify_staged_integrity(&dst_base)
                    .map_err(|e| format!("stack base.sqlite failed integrity check: {e}"))?;
                add_staged(
                    PackEntryKind::StackBaseSqlite,
                    "stack/base.sqlite",
                    dst_base,
                )?;
            }
            let csr_src = stack_dir.join("base.sqlite.csr");
            if csr_src.is_file() {
                let dst_csr = stage.join("stack_base.sqlite.csr");
                fs::copy(&csr_src, &dst_csr)
                    .map_err(|e| format!("cannot copy {}: {e}", csr_src.display()))?;
                add_staged(
                    PackEntryKind::StackBaseCsr,
                    "stack/base.sqlite.csr",
                    dst_csr,
                )?;
            }
            let delta_src = devmap_extract::paths::stack_delta_path(&repo_canon);
            if delta_src.is_file() {
                let dst_delta = stage.join("delta.sqlite");
                snapshot_sqlite(&delta_src, &dst_delta)?;
                verify_sqlite_quick_check(&dst_delta)?;
                add_staged(PackEntryKind::StackDeltaSqlite, "delta.sqlite", dst_delta)?;
            }
        }

        // 6. Optional local refs metadata (no raw Git object packs)
        if opts.include_refs {
            let refs = collect_local_refs(&common_git_dir);
            let dst_refs = stage.join("refs.json");
            let json = serde_json::to_vec_pretty(&refs)
                .map_err(|e| format!("cannot serialize local refs: {e}"))?;
            fs::write(&dst_refs, json).map_err(|e| format!("cannot write local refs: {e}"))?;
            add_staged(PackEntryKind::LocalRefsJson, "refs.json", dst_refs)?;
        }

        // 7. Campaign and restack files that the store above has not imported yet
        let store = staged_store.as_ref().map(|conn| (conn, repo_id.as_str()));
        let mut loose_packed = [0usize; 2];
        for (kind, packed) in LooseKind::ALL.into_iter().zip(&mut loose_packed) {
            let dir = crate::path_layout::repo_records_dir_in(
                &opts.profile_dir,
                kind.folder(),
                &common_git_dir,
            )?;
            let staged_dir = stage.join(kind.folder());
            for record in unimported_records(kind, &dir, store, true)? {
                fs::create_dir_all(&staged_dir).map_err(|e| {
                    format!(
                        "cannot create staged directory {}: {e}",
                        staged_dir.display()
                    )
                })?;
                let dst = staged_dir.join(&record.filename);
                fs::write(&dst, &record.text)
                    .map_err(|e| format!("cannot stage {}: {e}", dst.display()))?;
                let rel_path = format!("{}/{}", kind.folder(), record.filename);
                let entry_kind = match kind {
                    LooseKind::Campaign => PackEntryKind::CampaignRecordJson,
                    LooseKind::Restack => PackEntryKind::RestackRecordJson,
                };
                add_staged(entry_kind, &rel_path, dst)?;
                *packed += 1;
            }
        }
        let [campaigns_packed, restacks_packed] = loose_packed;
        drop(staged_store);

        let manifest = WorkspacePackManifest {
            format_version: ARCHIVE_FORMAT_VERSION,
            repo_id: repo_id.clone(),
            repo_name,
            source_repo_root: repo_canon.to_string_lossy().into_owned(),
            source_common_git_dir: Some(common_git_dir.to_string_lossy().into_owned()),
            created_at_unix_secs: now_unix_secs(),
            includes_refs: opts.include_refs,
            entries: staged_entries.iter().map(|(e, _)| e.clone()).collect(),
        };
        let manifest_bytes = serde_json::to_vec(&manifest)
            .map_err(|e| format!("cannot serialize workspace pack manifest: {e}"))?;

        let tmp_archive = opts.out_path.with_file_name(format!(
            ".{}.tmp-{}",
            opts.out_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("workspace.wpack"),
            std::process::id()
        ));
        let mut out_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_archive)
            .map_err(|e| format!("cannot create archive {}: {e}", tmp_archive.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_archive, fs::Permissions::from_mode(0o600));
        }

        out_file
            .write_all(ARCHIVE_MAGIC)
            .and_then(|()| out_file.write_all(&(manifest_bytes.len() as u64).to_le_bytes()))
            .and_then(|()| out_file.write_all(&manifest_bytes))
            .map_err(|e| format!("cannot write archive header: {e}"))?;

        let mut total_bytes = (ARCHIVE_MAGIC.len() + 8 + manifest_bytes.len()) as u64;
        for (entry, path) in &staged_entries {
            let mut src = File::open(path)
                .map_err(|e| format!("cannot read staged {}: {e}", path.display()))?;
            let copied = std::io::copy(&mut src, &mut out_file)
                .map_err(|e| format!("cannot write entry {}: {e}", entry.rel_path))?;
            if copied != entry.size {
                return Err(format!(
                    "entry {} changed size during pack (expected {}, wrote {copied})",
                    entry.rel_path, entry.size
                ));
            }
            total_bytes += copied;
        }
        out_file
            .sync_all()
            .map_err(|e| format!("cannot flush archive {}: {e}", tmp_archive.display()))?;
        drop(out_file);

        fs::rename(&tmp_archive, &opts.out_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_archive);
            format!("cannot install archive {}: {e}", opts.out_path.display())
        })?;

        Ok(PackReport {
            archive_path: opts.out_path.to_string_lossy().into_owned(),
            repo_id,
            entry_count: manifest.entries.len(),
            total_bytes,
            includes_refs: opts.include_refs,
            entries: manifest.entries.into_iter().map(|e| e.rel_path).collect(),
            campaigns_packed,
            restacks_packed,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    result
}

/// Unpack a workspace archive onto a destination checkout, verifying every
/// entry's SHA-256, SQLite integrity (`PRAGMA quick_check(1)`), and `StackLease`
/// base content hash in a temporary staging directory before installing.
pub fn unpack_workspace(opts: &UnpackOptions) -> Result<UnpackReport, String> {
    let dest_canon = fs::canonicalize(&opts.dest_repo_path).map_err(|e| {
        format!(
            "cannot resolve destination repository {}: {e}",
            opts.dest_repo_path.display()
        )
    })?;
    // Both sides have to agree: a `.git` file can name any repository, and what this writes
    // there, its ID first, would replace that repository's own.
    let common_git_dir = devmap_extract::paths::registered_common_git_dir(&dest_canon)
        .ok_or_else(|| {
            format!(
                "{} is not a checkout that its Git directory knows; unpack into a repository or one of its worktrees",
                dest_canon.display()
            )
        })?;

    // Guardrail: never silently overwrite an existing live workspace without
    // explicit `--force` confirmation.
    if !opts.force {
        let live_markers = [
            dest_canon.join(".devcouncil").join("ledger.sqlite"),
            devmap_extract::paths::store_path(&dest_canon),
            devmap_extract::paths::stack_lease_path(&dest_canon),
        ];
        if let Some(existing) = live_markers.into_iter().find(|p| p.exists()) {
            return Err(format!(
                "destination workspace already contains live state ({}); refusing to overwrite \
                 without `--force`",
                existing.display()
            ));
        }
    }

    let mut archive = File::open(&opts.archive_path)
        .map_err(|e| format!("cannot open archive {}: {e}", opts.archive_path.display()))?;
    let mut magic = vec![0u8; ARCHIVE_MAGIC.len()];
    archive
        .read_exact(&mut magic)
        .map_err(|e| format!("cannot read archive header: {e}"))?;
    if magic != ARCHIVE_MAGIC {
        return Err("invalid workspace pack archive header".to_owned());
    }
    let mut len_buf = [0u8; 8];
    archive
        .read_exact(&mut len_buf)
        .map_err(|e| format!("cannot read manifest length: {e}"))?;
    let manifest_len = u64::from_le_bytes(len_buf);
    if manifest_len == 0 || manifest_len > MAX_MANIFEST_BYTES {
        return Err(format!(
            "invalid workspace pack manifest size: {manifest_len}"
        ));
    }
    let mut manifest_bytes = vec![0u8; manifest_len as usize];
    archive
        .read_exact(&mut manifest_bytes)
        .map_err(|e| format!("cannot read manifest payload: {e}"))?;
    let manifest: WorkspacePackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("corrupt workspace pack manifest: {e}"))?;
    if manifest.format_version != ARCHIVE_FORMAT_VERSION {
        return Err(format!(
            "unsupported workspace pack format version {}",
            manifest.format_version
        ));
    }
    if !crate::portable_repo_id::is_valid(&manifest.repo_id) {
        return Err(format!(
            "archive contains invalid portable repo_id {:?}",
            manifest.repo_id
        ));
    }

    let stage = make_staging_dir("waylode-unpack-stage", &opts.profile_dir)?;
    let result = (|| -> Result<UnpackReport, String> {
        let mut extracted: Vec<(PackEntry, PathBuf)> = Vec::new();
        for (idx, entry) in manifest.entries.iter().enumerate() {
            let size_cap = match entry.kind {
                PackEntryKind::CampaignRecordJson => crate::campaigns::dag::MAX_RECORD_BYTES as u64,
                PackEntryKind::RestackRecordJson => {
                    crate::engine::post_land_restack::RECORD_CAP_BYTES as u64
                }
                _ => MAX_ENTRY_BYTES,
            };
            if entry.size > size_cap {
                return Err(format!(
                    "entry {} exceeds size limit ({})",
                    entry.rel_path, entry.size
                ));
            }
            let staged_path = stage.join(format!("entry-{idx}"));
            let mut out = File::create(&staged_path)
                .map_err(|e| format!("cannot create staged entry: {e}"))?;
            let mut hasher = Sha256::new();
            let mut remaining = entry.size;
            let mut buf = [0u8; 64 * 1024];
            while remaining > 0 {
                let to_read = (remaining as usize).min(buf.len());
                archive
                    .read_exact(&mut buf[..to_read])
                    .map_err(|e| format!("truncated entry {}: {e}", entry.rel_path))?;
                hasher.update(&buf[..to_read]);
                out.write_all(&buf[..to_read])
                    .map_err(|e| format!("cannot write staged {}: {e}", entry.rel_path))?;
                remaining -= to_read as u64;
            }
            out.sync_all()
                .map_err(|e| format!("cannot sync staged {}: {e}", entry.rel_path))?;
            let digest = hasher.finalize();
            let mut actual_sha = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut actual_sha, "{b:02x}");
            }
            if actual_sha != entry.sha256 {
                return Err(format!(
                    "checksum mismatch for {}: expected {}, got {actual_sha}",
                    entry.rel_path, entry.sha256
                ));
            }
            extracted.push((entry.clone(), staged_path));
        }

        // Phase 1: Validate all SQLite databases, JSON records, and StackLease base content
        // inside the staging directory BEFORE touching live workspace files.
        let old_root = crate::workspace::migrate::normalize_lexical_path(Path::new(
            &manifest.source_repo_root,
        ));
        let old_primary = manifest.source_common_git_dir.as_deref().and_then(|dir| {
            crate::workspace::migrate::primary_root_from_common_git_dir(Path::new(dir))
        });
        // A linked worktree may be inside the primary checkout, so it is matched first.
        let old_roots: Vec<&Path> = std::iter::once(old_root.as_path())
            .chain(old_primary.as_deref())
            .collect();
        let mut staged_lease_path: Option<PathBuf> = None;
        let mut staged_base_path: Option<PathBuf> = None;
        let mut campaigns_rebound = 0usize;
        let mut loose: Vec<(LooseKind, LooseRecord)> = Vec::new();
        let mut carried_store: Option<PathBuf> = None;
        for (entry, path) in &extracted {
            match entry.kind {
                PackEntryKind::WorkbenchSqlite
                | PackEntryKind::LedgerSqlite
                | PackEntryKind::StackDeltaSqlite => {
                    verify_sqlite_quick_check(path)?;
                }
                PackEntryKind::TerminalSessionsSqlite => {
                    verify_sqlite_quick_check(path)?;
                    crate::terminal::session_ledger::validate_sqlite_session_ledger(path)?;
                }
                PackEntryKind::RepoRecordsSqlite => {
                    verify_sqlite_quick_check(path)?;
                    crate::repo_records_store::validate_sqlite_store(path)?;
                    if carried_store.replace(path.clone()).is_some() {
                        return Err("archive holds two campaign and restack stores".to_owned());
                    }
                    if !opts.force {
                        let existing = crate::repo_records_store::db_path_in(&opts.profile_dir);
                        if existing.exists() {
                            return Err(format!(
                                "destination profile already contains live state ({}); refusing to overwrite without `--force`",
                                existing.display()
                            ));
                        }
                    }
                }
                PackEntryKind::DevmapSqlite => {
                    devmap_store::seed::verify_staged_integrity(path).map_err(|e| {
                        format!("unpacked devmap.sqlite failed integrity check: {e}")
                    })?;
                    devmap_store::seed::rebind_staged(path, &dest_canon)
                        .map_err(|e| format!("cannot rebind unpacked devmap.sqlite: {e}"))?;
                    devmap_store::seed::settle_staged(path)
                        .map_err(|e| format!("cannot settle unpacked devmap.sqlite: {e}"))?;
                }
                PackEntryKind::StackLeaseJson => {
                    staged_lease_path = Some(path.clone());
                }
                PackEntryKind::StackBaseSqlite => {
                    devmap_store::seed::verify_staged_integrity(path).map_err(|e| {
                        format!("unpacked stack/base.sqlite failed integrity check: {e}")
                    })?;
                    staged_base_path = Some(path.clone());
                }
                PackEntryKind::CampaignRecordJson | PackEntryKind::RestackRecordJson => {
                    let kind = match entry.kind {
                        PackEntryKind::CampaignRecordJson => LooseKind::Campaign,
                        _ => LooseKind::Restack,
                    };
                    let prefix = format!("{}/", kind.folder());
                    let mut record = read_archived_record(kind, &entry.rel_path, &prefix, path)?;
                    if kind.rebind(&mut record, &old_roots, &dest_canon, true)? {
                        fs::write(path, &record.text).map_err(|e| {
                            format!("cannot write rebound campaign record {}: {e}", record.id)
                        })?;
                        campaigns_rebound += 1;
                    }
                    loose.push((kind, record));
                }
                _ => {}
            }
        }

        // Verify StackLease base.sqlite content sha256 + byte length before installing.
        if let (Some(lease_p), Some(base_p)) = (&staged_lease_path, &staged_base_path) {
            let mut lease_val: serde_json::Value = serde_json::from_slice(
                &fs::read(lease_p)
                    .map_err(|e| format!("cannot read staged stack_lease.json: {e}"))?,
            )
            .map_err(|e| format!("corrupt stack_lease.json in archive: {e}"))?;
            let expected_sha = lease_val
                .pointer("/base/sha256")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "stack_lease.json missing base.sha256".to_owned())?;
            let expected_len = lease_val
                .pointer("/base/len")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| "stack_lease.json missing base.len".to_owned())?;
            let (actual_len, actual_sha) = sha256_file(base_p)?;
            if actual_len != expected_len || actual_sha != expected_sha {
                return Err(format!(
                    "StackLease base.sqlite failed sha256 content verification: expected ({expected_len}, {expected_sha}), got ({actual_len}, {actual_sha})"
                ));
            }
            // Rebind worktree_root to destination checkout root and attach portable repo ID.
            if let Some(obj) = lease_val.as_object_mut() {
                obj.insert(
                    "worktree_root".to_owned(),
                    serde_json::Value::String(dest_canon.to_string_lossy().into_owned()),
                );
                if !obj.contains_key("source_repo_id") {
                    obj.insert(
                        "source_repo_id".to_owned(),
                        serde_json::Value::String(manifest.repo_id.clone()),
                    );
                }
            }
            let updated = serde_json::to_vec_pretty(&lease_val)
                .map_err(|e| format!("cannot encode rebound stack_lease.json: {e}"))?;
            fs::write(lease_p, updated)
                .map_err(|e| format!("cannot write rebound stack_lease.json: {e}"))?;
        }

        let devmap_dest = devmap_extract::paths::store_path(&dest_canon);
        let lease_dest = devmap_extract::paths::stack_lease_path(&dest_canon);
        let delta_dest = devmap_extract::paths::stack_delta_path(&dest_canon);
        let stack_dir_dest = lease_dest.parent().unwrap_or(&dest_canon).join("stack");
        let campaigns_dst_dir = crate::path_layout::repo_records_dir_in(
            &opts.profile_dir,
            crate::path_layout::CAMPAIGN_RECORDS,
            &common_git_dir,
        )?;
        let restacks_dst_dir = crate::path_layout::repo_records_dir_in(
            &opts.profile_dir,
            crate::path_layout::RESTACK_RECORDS,
            &common_git_dir,
        )?;
        // Each kind of entry has one place, whatever name the archive gives it, and all of
        // them are looked at before the first is written.
        let mut places = Vec::with_capacity(extracted.len());
        let mut seen_record_dests = std::collections::HashSet::new();
        for (entry, _) in &extracted {
            let (folder, dest) = match entry.kind {
                PackEntryKind::WorkbenchSqlite => (
                    &opts.profile_dir,
                    crate::workbench::board_adoption::board_in(&opts.profile_dir),
                ),
                PackEntryKind::TerminalSessionsSqlite => (
                    &opts.profile_dir,
                    opts.profile_dir
                        .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE),
                ),
                PackEntryKind::TerminalSessionsJsonl => (
                    &opts.profile_dir,
                    // Installed as the database it is converted to: a profile
                    // that has one never reads the older file again.
                    opts.profile_dir
                        .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE),
                ),
                PackEntryKind::RepoRecordsSqlite => (
                    &opts.profile_dir,
                    crate::repo_records_store::db_path_in(&opts.profile_dir),
                ),
                PackEntryKind::LedgerSqlite => {
                    (&dest_canon, dest_canon.join(".devcouncil/ledger.sqlite"))
                }
                PackEntryKind::LocalRefsJson => (
                    &dest_canon,
                    dest_canon.join(".devcouncil/unpacked-refs.json"),
                ),
                PackEntryKind::DevmapSqlite => (&dest_canon, devmap_dest.clone()),
                PackEntryKind::StackBaseSqlite => (&dest_canon, stack_dir_dest.join("base.sqlite")),
                PackEntryKind::StackBaseCsr => {
                    (&dest_canon, stack_dir_dest.join("base.sqlite.csr"))
                }
                PackEntryKind::StackDeltaSqlite => (&dest_canon, delta_dest.clone()),
                PackEntryKind::StackLeaseJson => (&dest_canon, lease_dest.clone()),
                PackEntryKind::CampaignRecordJson => {
                    let (filename, _) = crate::workspace::migrate::parse_record_archive_filename(
                        &entry.rel_path,
                        "campaigns/",
                        crate::campaigns::dag::validate_identifier,
                    )?;
                    let dst = campaigns_dst_dir.join(filename);
                    if !seen_record_dests.insert(dst.clone()) {
                        return Err(format!(
                            "archive contains duplicate campaign record {}",
                            entry.rel_path
                        ));
                    }
                    (&opts.profile_dir, dst)
                }
                PackEntryKind::RestackRecordJson => {
                    let (filename, _) = crate::workspace::migrate::parse_record_archive_filename(
                        &entry.rel_path,
                        "restacks/",
                        |s| crate::engine::post_land_restack::validate_record_id(s).is_ok(),
                    )?;
                    let dst = restacks_dst_dir.join(filename);
                    if !seen_record_dests.insert(dst.clone()) {
                        return Err(format!(
                            "archive contains duplicate restack record {}",
                            entry.rel_path
                        ));
                    }
                    (&opts.profile_dir, dst)
                }
                PackEntryKind::TrustPortableKey | PackEntryKind::TrustPortableGrant => {
                    places.push(None);
                    continue;
                }
            };
            let folder = store_folder(&dest_canon, folder, &dest);
            crate::fs_entry::check_inside(&folder, &dest)?;
            places.push(Some((folder, dest)));
        }

        // What the archive's records become part of: the store it carries, else the one this
        // profile has. With neither, they stay files where the first open imports them.
        let live_store = match &carried_store {
            Some(_) => None,
            None => crate::repo_records_store::store_in(&opts.profile_dir)
                .map(|path| crate::repo_records_store::open_db(&path))
                .transpose()?,
        };
        let dest_repo_id = crate::portable_repo_id::read_for_common_dir(&common_git_dir);
        if !opts.force {
            let store = live_store.as_ref().zip(dest_repo_id.as_deref());
            for (kind, dir) in [
                (LooseKind::Campaign, &campaigns_dst_dir),
                (LooseKind::Restack, &restacks_dst_dir),
            ] {
                let incoming = carried_store.is_some() || loose.iter().any(|(k, _)| *k == kind);
                // Files that the store here has imported are only copies of what it holds.
                if incoming
                    && (store.is_none() || !unimported_records(kind, dir, store, true)?.is_empty())
                {
                    crate::workspace::migrate::refuse_existing_json_records(
                        dir,
                        "refusing to overwrite without `--force`",
                    )?;
                }
            }
        }
        let mut rebound_campaign_rows = 0usize;
        let folded = carried_store.is_some() || live_store.is_some();
        let records = || loose.iter().map(|(kind, record)| (*kind, record));
        if let Some(staged) = &carried_store {
            rebound_campaign_rows = crate::repo_records_store::rebind_campaigns_for_repo(
                staged,
                &manifest.repo_id,
                &old_roots,
                &dest_canon,
            )?;
            fold_loose(
                &mut crate::repo_records_store::open_staged_rw(staged)?,
                &manifest.repo_id,
                records(),
                OnStored::Refuse,
            )?;
            verify_sqlite_quick_check(staged)?;
        } else if let Some(mut live) = live_store {
            // Phase 2 gives this repository the archive's ID, and its own records follow.
            if let Some(own) = &dest_repo_id {
                crate::repo_records_store::rekey_repo(&mut live, own, &manifest.repo_id)?;
            }
            let on_stored = if opts.force {
                OnStored::Replace
            } else {
                OnStored::Refuse
            };
            fold_loose(&mut live, &manifest.repo_id, records(), on_stored)?;
        }

        // Phase 2: Anchor the portable repository ID in destination `<common_git_dir>/waylode-repo-id`.
        crate::portable_repo_id::write_for_common_dir(&common_git_dir, &manifest.repo_id)?;

        // Phase 3: Atomically install verified staged artifacts into destination.
        let mut restored_entries = Vec::new();
        let mut rebound_terminal_rows = 0usize;
        let mut trust_entries_ignored = 0usize;
        let mut campaigns_unpacked = 0usize;
        let mut restacks_unpacked = 0usize;
        for ((entry, path), place) in extracted.iter().zip(&places) {
            let Some((folder, dest)) = place else {
                trust_entries_ignored += 1;
                continue;
            };
            match entry.kind {
                PackEntryKind::WorkbenchSqlite => {
                    // Rebind work_repositories.identity_key from the source host or
                    // portable ID to the destination checkout's common git dir so
                    // vendored dc-store accepts runs immediately on the new host.
                    if let Ok(conn) = Connection::open(path) {
                        let new_key = format!("local:{}", common_git_dir.to_string_lossy());
                        let _ = conn.execute(
                            "UPDATE work_repositories SET identity_key = ?1 WHERE identity_key = ?2",
                            rusqlite::params![&new_key, &manifest.repo_id],
                        );
                        if let Some(ref old_common) = manifest.source_common_git_dir {
                            let old_key = format!("local:{old_common}");
                            let _ = conn.execute(
                                "UPDATE work_repositories SET identity_key = ?1 WHERE identity_key = ?2",
                                rusqlite::params![&new_key, &old_key],
                            );
                        }
                        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                    }
                    install(folder, path, dest, None)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::LedgerSqlite => {
                    install(folder, path, dest, None)?;
                    let _ = crate::ledger::migrate_ledger_to_portable(
                        &dest_canon.to_string_lossy(),
                        &[dest_canon.as_path()],
                    );
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::TerminalSessionsSqlite => {
                    rebound_terminal_rows =
                        crate::terminal::session_ledger::rebind_sqlite_file_for_repo(
                            path,
                            &manifest.repo_id,
                            Some(&manifest.source_repo_root),
                            &dest_canon,
                        )?;
                    install(folder, path, dest, Some(0o600))?;
                    remove_sqlite_logs(dest);
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::TerminalSessionsJsonl => {
                    rebound_terminal_rows =
                        crate::terminal::session_ledger::rebind_jsonl_file_for_repo(
                            path,
                            &manifest.repo_id,
                            Some(&manifest.source_repo_root),
                            &dest_canon,
                        )?;
                    let converted = path.with_extension("converted.sqlite");
                    crate::terminal::session_ledger::convert_jsonl_to_sqlite(path, &converted)?;
                    verify_sqlite_quick_check(&converted)?;
                    install(folder, &converted, dest, Some(0o600))?;
                    remove_sqlite_logs(dest);
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::RepoRecordsSqlite => {
                    install(folder, path, dest, Some(0o600))?;
                    remove_sqlite_logs(dest);
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::DevmapSqlite => {
                    install(folder, path, dest, None)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackBaseSqlite => {
                    install(folder, path, dest, Some(0o444))?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackBaseCsr => {
                    install(folder, path, dest, Some(0o444))?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackDeltaSqlite => {
                    install(folder, path, dest, None)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackLeaseJson => {
                    install(folder, path, dest, None)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::TrustPortableKey | PackEntryKind::TrustPortableGrant => {}
                PackEntryKind::LocalRefsJson => {
                    install(folder, path, dest, None)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::CampaignRecordJson => {
                    if !folded {
                        install(folder, path, dest, Some(0o600))?;
                    }
                    restored_entries.push(entry.rel_path.clone());
                    campaigns_unpacked += 1;
                }
                PackEntryKind::RestackRecordJson => {
                    if !folded {
                        install(folder, path, dest, Some(0o600))?;
                    }
                    restored_entries.push(entry.rel_path.clone());
                    restacks_unpacked += 1;
                }
            }
        }

        Ok(UnpackReport {
            repo_id: manifest.repo_id,
            dest_repo_path: dest_canon.to_string_lossy().into_owned(),
            restored_entries,
            rebound_terminal_rows,
            rebound_campaign_rows,
            includes_refs: manifest.includes_refs,
            trust_entries_ignored,
            campaigns_unpacked,
            restacks_unpacked,
            campaigns_rebound,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    result
}

/// Removes the logs a replaced database left beside it, which must not be
/// replayed over the one just installed.
fn remove_sqlite_logs(db_path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let _ = fs::remove_file(PathBuf::from(os));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository_trust;
    use rusqlite::Connection;
    use std::path::Path;

    fn make_git_dir(repo_root: &Path) -> PathBuf {
        let git_dir = repo_root.join(".git");
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::create_dir_all(git_dir.join("objects/pack")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("refs/heads/main"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        // Dummy git object that must NEVER be bundled into the archive.
        fs::write(
            git_dir.join("objects/pack/dummy.pack"),
            b"RAW-GIT-OBJECT-BYTES",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(repo_root, fs::Permissions::from_mode(0o700));
        }
        git_dir
    }

    fn seed_valid_devmap_sqlite(path: &Path, repo_root: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        {
            let store = devmap_store::Store::open(path).unwrap();
            store.bind_repo_root(repo_root).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute(
            "INSERT INTO generations (created_at, head_sha, analysis_json, repo_root)
             VALUES (1, '0123456789abcdef0123456789abcdef01234567', '{}', ?1)",
            [repo_root.to_string_lossy().as_ref()],
        )
        .unwrap();
        drop(conn);
        devmap_store::seed::settle_staged(path).unwrap();
    }

    fn seed_valid_sqlite(path: &Path, table_sql: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(table_sql).unwrap();
    }

    #[test]
    fn offline_pack_and_unpack_round_trip_preserves_state_across_mount_path_and_inode_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("host-a/work/project");
        let profile_a = tmp.path().join("profile-a");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&profile_a).unwrap();
        let git_a = make_git_dir(&repo_a);
        let repo_a_canon = repo_a.canonicalize().unwrap();

        // 1. Trust repo A, which must not make anything the archive holds trusted.
        let trust_a = profile_a.join("repository-trust-v1");
        fs::create_dir_all(&trust_a).unwrap();
        repository_trust::grant_in_store_for_test(&trust_a, &repo_a_canon).unwrap();
        let portable_id = crate::portable_repo_id::ensure_for_common_dir(&git_a).unwrap();

        // 2. Seed workbench.sqlite, ledger.sqlite, terminal-sessions.v1.jsonl, devmap.sqlite,
        //    and stacked base.sqlite + stack_lease.json.
        seed_valid_sqlite(
            &crate::workbench::board_adoption::board_in(&profile_a),
            "CREATE TABLE work_repositories (id TEXT PRIMARY KEY, identity_key TEXT);
             INSERT INTO work_repositories VALUES ('r1', 'placeholder');",
        );
        {
            let conn =
                Connection::open(crate::workbench::board_adoption::board_in(&profile_a)).unwrap();
            conn.execute(
                "UPDATE work_repositories SET identity_key = ?1 WHERE id = 'r1'",
                [&portable_id],
            )
            .unwrap();
        }

        // Action ledger SQLite
        seed_valid_sqlite(
            &repo_a_canon.join(".devcouncil/ledger.sqlite"),
            "CREATE TABLE events (id INTEGER PRIMARY KEY, worktree TEXT, kind TEXT);
             INSERT INTO events VALUES (1, 'placeholder', 'catch_up');",
        );

        // Terminal session JSONL row anchored to repo A
        let sub_a = repo_a_canon.join("crates/app");
        fs::create_dir_all(&sub_a).unwrap();
        let term_row = serde_json::json!({
            "v": 1,
            "row_id": "sess-1",
            "terminal_id": null,
            "launcher": "shell",
            "native_id": null,
            "repo_path": repo_a_canon.to_string_lossy(),
            "repo_id": portable_id,
            "start_dir": repo_a_canon.to_string_lossy(),
            "start_dir_rel": ".",
            "cwd": sub_a.to_string_lossy(),
            "cwd_rel": "crates/app",
            "mode": null,
            "started_at": 1000,
            "ended_at": 2000,
            "end_state": "lost",
            "signal": null,
            "exit_code": null,
            "last_error": null
        });
        fs::write(
            profile_a.join("terminal-sessions.v1.jsonl"),
            format!("{}\n", serde_json::to_string(&term_row).unwrap()),
        )
        .unwrap();

        // DevMap sqlite
        let devmap_a = devmap_extract::paths::store_path(&repo_a_canon);
        seed_valid_devmap_sqlite(&devmap_a, &repo_a_canon);

        // Stacked DevMap base.sqlite + stack_lease.json
        let lease_a = devmap_extract::paths::stack_lease_path(&repo_a_canon);
        let stack_base_a = lease_a.parent().unwrap().join("stack").join("base.sqlite");
        seed_valid_devmap_sqlite(&stack_base_a, &repo_a_canon);
        let (base_len, base_sha) = sha256_file(&stack_base_a).unwrap();
        let lease_json = serde_json::json!({
            "schema_version": 1,
            "generation_id": 1,
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "source_repo_root": repo_a_canon.to_string_lossy(),
            "source_repo_id": portable_id,
            "base": {
                "sha256": base_sha,
                "len": base_len,
                "mtime_ns": 1,
                "ctime_ns": 1,
                "ino": 1,
                "dev": 1
            },
            "worktree_root": repo_a_canon.to_string_lossy(),
            "worktree_rel_path": ".",
            "leased_at_unix_ms": 1000,
            "rebases_after_dirty_files": 50,
            "rebases_after_delta_bytes": 1024
        });
        fs::write(&lease_a, serde_json::to_vec_pretty(&lease_json).unwrap()).unwrap();

        // Pack workspace A with --include-refs
        let archive_path = tmp.path().join("workspace.waylode-pack");
        let pack_report = pack_workspace(&PackOptions {
            repo_path: repo_a_canon.clone(),
            profile_dir: profile_a.clone(),
            out_path: archive_path.clone(),
            include_refs: true,
        })
        .unwrap();
        assert_eq!(pack_report.repo_id, portable_id);
        assert!(pack_report.includes_refs);
        // Ensure raw git object bytes are NOT in the archive.
        let archive_bytes = fs::read(&archive_path).unwrap();
        assert!(
            !archive_bytes
                .windows(b"RAW-GIT-OBJECT-BYTES".len())
                .any(|w| w == b"RAW-GIT-OBJECT-BYTES"),
            "workspace pack must never bundle raw Git object files"
        );

        // Unpack onto fresh Repo B at a different mount path & fresh profile B.
        let repo_b = tmp.path().join("host-b/rebuilt/project");
        let profile_b = tmp.path().join("profile-b");
        fs::create_dir_all(&repo_b).unwrap();
        fs::create_dir_all(&profile_b).unwrap();
        let git_b = make_git_dir(&repo_b);
        let repo_b_canon = repo_b.canonicalize().unwrap();

        let unpack_report = unpack_workspace(&UnpackOptions {
            archive_path: archive_path.clone(),
            dest_repo_path: repo_b_canon.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap();
        assert_eq!(unpack_report.repo_id, portable_id);
        assert_eq!(unpack_report.rebound_terminal_rows, 1);
        assert!(unpack_report.includes_refs);

        // Verify portable repo ID anchored in Repo B.
        assert_eq!(
            crate::portable_repo_id::read_for_common_dir(&git_b).as_deref(),
            Some(portable_id.as_str())
        );

        // Trust does not travel: Repo B is a directory nobody approved, and the archive
        // holds neither the grant nor any key.
        let trust_b = profile_b.join("repository-trust-v1");
        assert!(
            !repository_trust::trusted_by_store_at(&trust_b, repo_b_canon.to_str().unwrap())
                .unwrap(),
            "an unpacked repository asks"
        );
        assert!(
            !trust_b.exists(),
            "unpack writes nothing to the trust store"
        );
        assert!(
            !pack_report.entries.iter().any(|e| e.contains("trust")),
            "{:?}",
            pack_report.entries
        );

        // Verify terminal session row was rebound to Repo B.
        let sessions_b = profile_b.join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        let (repo_path, start_dir, cwd): (String, Option<String>, String) =
            Connection::open(&sessions_b)
                .unwrap()
                .query_row(
                    "SELECT repo_path, start_dir, cwd FROM session_ledger_rows",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        assert_eq!(repo_path, repo_b_canon.to_string_lossy());
        assert_eq!(start_dir, None);
        assert_eq!(cwd, repo_b_canon.join("crates/app").to_string_lossy());

        // Verify unpacked devmap.sqlite was rebound to Repo B.
        let devmap_b = devmap_extract::paths::store_path(&repo_b_canon);
        let store_b = devmap_store::Store::open(&devmap_b).unwrap();
        assert_eq!(
            store_b.latest_repo_root().unwrap().as_deref(),
            Some(repo_b_canon.to_string_lossy().as_ref())
        );
        // Windows lets nobody replace a database that is still open.
        drop(store_b);

        // Verify unpacked refs JSON exists.
        assert!(repo_b_canon
            .join(".devcouncil/unpacked-refs.json")
            .is_file());

        // Verify unpack refuses to overwrite live workspace without --force.
        let err = unpack_workspace(&UnpackOptions {
            archive_path: archive_path.clone(),
            dest_repo_path: repo_b_canon.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap_err();
        assert!(
            err.contains("--force"),
            "expected --force refusal, got: {err}"
        );

        // Verify --force succeeds.
        unpack_workspace(&UnpackOptions {
            archive_path,
            dest_repo_path: repo_b_canon,
            profile_dir: profile_b,
            force: true,
        })
        .unwrap();
    }

    #[test]
    fn unpack_fails_closed_on_corrupt_sqlite_and_tampered_stack_lease_base() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo-a");
        let profile_a = tmp.path().join("profile-a");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&profile_a).unwrap();
        make_git_dir(&repo_a);
        let repo_a_canon = repo_a.canonicalize().unwrap();

        // Build a well-formed archive whose workbench.sqlite payload is corrupt bytes
        // (with a matching archive sha256) so unpack's staged PRAGMA quick_check(1)
        // must fail closed without touching the live destination.
        let corrupt_payload = b"NOT A VALID SQLITE FILE";
        let mut hasher = Sha256::new();
        hasher.update(corrupt_payload);
        let digest = hasher.finalize();
        let mut corrupt_sha = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut corrupt_sha, "{b:02x}");
        }
        let corrupt_manifest = WorkspacePackManifest {
            format_version: ARCHIVE_FORMAT_VERSION,
            repo_id: "repo:11111111-2222-4333-8444-555555555555".to_owned(),
            repo_name: "repo-a".to_owned(),
            source_repo_root: repo_a_canon.to_string_lossy().into_owned(),
            source_common_git_dir: Some(repo_a_canon.join(".git").to_string_lossy().into_owned()),
            created_at_unix_secs: 1,
            includes_refs: false,
            entries: vec![PackEntry {
                kind: PackEntryKind::WorkbenchSqlite,
                rel_path: "profile/workbench.sqlite".to_owned(),
                size: corrupt_payload.len() as u64,
                sha256: corrupt_sha,
            }],
        };
        let manifest_bytes = serde_json::to_vec(&corrupt_manifest).unwrap();
        let bad_sqlite_archive = tmp.path().join("bad-sqlite.waylode-pack");
        {
            let mut f = File::create(&bad_sqlite_archive).unwrap();
            f.write_all(ARCHIVE_MAGIC).unwrap();
            f.write_all(&(manifest_bytes.len() as u64).to_le_bytes())
                .unwrap();
            f.write_all(&manifest_bytes).unwrap();
            f.write_all(corrupt_payload).unwrap();
        }

        let repo_b = tmp.path().join("repo-b");
        let profile_b = tmp.path().join("profile-b");
        fs::create_dir_all(&repo_b).unwrap();
        fs::create_dir_all(&profile_b).unwrap();
        make_git_dir(&repo_b);

        let err = unpack_workspace(&UnpackOptions {
            archive_path: bad_sqlite_archive,
            dest_repo_path: repo_b.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap_err();
        assert!(
            err.contains("quick_check") || err.contains("SQLite") || err.contains("open"),
            "expected SQLite integrity refusal, got: {err}"
        );
        // Live destination must remain untouched.
        assert!(!crate::workbench::board_adoption::board_in(&profile_b).exists());

        // Now test tampered StackLease base.sqlite sha256 mismatch.
        let lease_a = devmap_extract::paths::stack_lease_path(&repo_a_canon);
        let stack_base_a = lease_a.parent().unwrap().join("stack").join("base.sqlite");
        seed_valid_devmap_sqlite(&stack_base_a, &repo_a_canon);
        let (base_len, _) = sha256_file(&stack_base_a).unwrap();
        let bad_lease = serde_json::json!({
            "schema_version": 1,
            "generation_id": 1,
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "source_repo_root": repo_a_canon.to_string_lossy(),
            "base": {
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "len": base_len,
                "mtime_ns": 1,
                "ctime_ns": 1,
                "ino": 1,
                "dev": 1
            },
            "worktree_root": repo_a_canon.to_string_lossy(),
            "leased_at_unix_ms": 1000,
            "rebases_after_dirty_files": 50,
            "rebases_after_delta_bytes": 1024
        });
        fs::write(&lease_a, serde_json::to_vec_pretty(&bad_lease).unwrap()).unwrap();

        let bad_lease_archive = tmp.path().join("bad-lease.waylode-pack");
        pack_workspace(&PackOptions {
            repo_path: repo_a_canon,
            profile_dir: profile_a,
            out_path: bad_lease_archive.clone(),
            include_refs: false,
        })
        .unwrap();

        let err = unpack_workspace(&UnpackOptions {
            archive_path: bad_lease_archive,
            dest_repo_path: repo_b.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap_err();
        assert!(
            err.contains("sha256"),
            "expected StackLease sha256 refusal, got: {err}"
        );
        assert!(!devmap_extract::paths::stack_lease_path(&repo_b).exists());
    }

    /// An archive that says its destination is trusted, signed by a key it brings along:
    /// what a stranger could send, and what `workspace pack` itself wrote until 2026-12-21.
    #[cfg(unix)]
    #[test]
    fn an_archive_cannot_trust_its_destination_or_replace_the_key() {
        use ed25519_dalek::Signer;
        use std::os::unix::fs::PermissionsExt;
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        make_git_dir(&repo);
        fs::write(
            repo.join(".git/config"),
            "[core]\n\thooksPath = hooks-elsewhere\n",
        )
        .unwrap();
        let repo = repo.canonicalize().unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        make_git_dir(&elsewhere);
        let identity: serde_json::Value = serde_json::from_str(
            &repository_trust::inspect(elsewhere.to_str().unwrap())
                .unwrap()
                .identity,
        )
        .unwrap();

        let repo_id = "repo:11111111-2222-4333-8444-555555555556";
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let signature = key.sign(format!("waylode-portable-trust-v1\n{repo_id}\n1").as_bytes());
        let grant = serde_json::json!({
            "version": 2,
            "repository": identity["common_dir"],
            "approved": identity["checkout"],
            "portable": {
                "version": 1,
                "repo_id": repo_id,
                "issuer_pubkey_hex": hex(key.verifying_key().as_bytes()),
                "signature_hex": hex(&signature.to_bytes()),
                "issued_at": 1,
            },
        })
        .to_string();
        let payloads = [
            (
                PackEntryKind::TrustPortableKey,
                "repository-trust-v1/portable-trust-key.v1",
                hex(&[9; 32]),
            ),
            (
                PackEntryKind::TrustPortableGrant,
                "repository-trust-v1/x.portable-repo.json",
                grant,
            ),
        ];
        let manifest = WorkspacePackManifest {
            format_version: ARCHIVE_FORMAT_VERSION,
            repo_id: repo_id.to_owned(),
            repo_name: "repo".to_owned(),
            source_repo_root: "/elsewhere".to_owned(),
            source_common_git_dir: None,
            created_at_unix_secs: 1,
            includes_refs: false,
            entries: payloads
                .iter()
                .map(|(kind, path, body)| PackEntry {
                    kind: kind.clone(),
                    rel_path: (*path).to_owned(),
                    size: body.len() as u64,
                    sha256: hex(&Sha256::digest(body.as_bytes())),
                })
                .collect(),
        };
        let archive = tmp.path().join("hostile.waylode-pack");
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let mut file = File::create(&archive).unwrap();
        file.write_all(ARCHIVE_MAGIC).unwrap();
        file.write_all(&(manifest.len() as u64).to_le_bytes())
            .unwrap();
        file.write_all(&manifest).unwrap();
        for (_, _, body) in &payloads {
            file.write_all(body.as_bytes()).unwrap();
        }
        drop(file);

        let profile = tmp.path().join("profile");
        let trust = profile.join("repository-trust-v1");
        fs::create_dir_all(&trust).unwrap();
        let own_key = trust.join("portable-trust-key.v1");
        fs::write(&own_key, "the owner's").unwrap();
        fs::set_permissions(&own_key, fs::Permissions::from_mode(0o600)).unwrap();
        let report = unpack_workspace(&UnpackOptions {
            archive_path: archive,
            dest_repo_path: repo.clone(),
            profile_dir: profile,
            force: false,
        })
        .unwrap();
        assert!(
            !repository_trust::trusted_by_store_at(&trust, repo.to_str().unwrap()).unwrap(),
            "an archive must not trust its destination"
        );
        assert_eq!(fs::read_to_string(&own_key).unwrap(), "the owner's");
        assert_eq!(
            fs::read_dir(&trust).unwrap().count(),
            1,
            "no record was added"
        );
        let report = serde_json::to_value(report).unwrap();
        assert_eq!(report["trust_entries_ignored"], 2, "{report}");

        // What a build since 2026-12-19 would already have installed is not honoured either.
        fs::write(&own_key, hex(&[9; 32])).unwrap();
        fs::write(
            repository_trust_record_by_id(&trust, repo_id),
            &payloads[1].2,
        )
        .unwrap();
        assert!(!repository_trust::trusted_by_store_at(&trust, repo.to_str().unwrap()).unwrap());
    }

    /// Where those builds filed a grant under a repository's ID.
    #[cfg(unix)]
    fn repository_trust_record_by_id(trust: &Path, repo_id: &str) -> PathBuf {
        trust.join(format!(
            "{:016x}.portable-repo.json",
            crate::ledger::ids::fnv1a64(repo_id.as_bytes())
        ))
    }

    /// A link in the destination would take a write outside it, to a name the archive's
    /// author can guess and with bytes they chose.
    #[cfg(unix)]
    #[test]
    fn unpack_does_not_write_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let profile = tmp.path().join("source-profile");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&profile).unwrap();
        make_git_dir(&source);
        let archive = tmp.path().join("ws.waylode-pack");
        pack_workspace(&PackOptions {
            repo_path: source.clone(),
            profile_dir: profile,
            out_path: archive.clone(),
            include_refs: true,
        })
        .unwrap();
        let victim = tmp.path().join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("unpacked-refs.json"), "theirs").unwrap();
        let names = |dir: &Path| fs::read_dir(dir).unwrap().count();
        for (index, linked_folder) in [true, false].into_iter().enumerate() {
            let dest = tmp.path().join(format!("dest-{index}"));
            fs::create_dir_all(&dest).unwrap();
            let git = make_git_dir(&dest);
            if linked_folder {
                std::os::unix::fs::symlink(&victim, dest.join(".devcouncil")).unwrap();
            } else {
                fs::create_dir(dest.join(".devcouncil")).unwrap();
                std::os::unix::fs::symlink(
                    victim.join("unpacked-refs.json"),
                    dest.join(".devcouncil/unpacked-refs.json"),
                )
                .unwrap();
            }
            let err = unpack_workspace(&UnpackOptions {
                archive_path: archive.clone(),
                dest_repo_path: dest.clone(),
                profile_dir: tmp.path().join(format!("profile-{index}")),
                force: true,
            })
            .expect_err("a link in the way must stop the unpack");
            assert!(err.contains("symbolic link"), "{err}");
            assert_eq!(names(&victim), 1, "{err}");
            assert_eq!(
                fs::read_to_string(victim.join("unpacked-refs.json")).unwrap(),
                "theirs"
            );
            assert!(
                !git.join("waylode-repo-id").exists(),
                "refused before any write"
            );
        }
    }

    /// A `.git` file is part of a checkout someone may have been sent, and can name any
    /// repository on this computer.
    #[test]
    fn unpack_does_not_write_into_a_repository_a_git_file_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, victim, dest) = (
            tmp.path().join("source"),
            tmp.path().join("victim"),
            tmp.path().join("dest"),
        );
        for dir in [&source, &victim, &dest] {
            fs::create_dir_all(dir).unwrap();
        }
        make_git_dir(&source);
        let victim_git = make_git_dir(&victim).canonicalize().unwrap();
        let own = "repo:11111111-2222-4333-8444-555555555557\n";
        fs::write(victim_git.join("waylode-repo-id"), own).unwrap();
        let archive = tmp.path().join("ws.waylode-pack");
        pack_workspace(&PackOptions {
            repo_path: source,
            profile_dir: tmp.path().join("p"),
            out_path: archive.clone(),
            include_refs: false,
        })
        .unwrap();
        // Named directly, and through a worktree entry that names nobody back.
        let planted = dest.join("admin");
        fs::create_dir_all(&planted).unwrap();
        fs::write(planted.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(planted.join("commondir"), victim_git.to_str().unwrap()).unwrap();
        for target in [&victim_git, &planted.canonicalize().unwrap()] {
            fs::write(dest.join(".git"), format!("gitdir: {}\n", target.display())).unwrap();
            let result = unpack_workspace(&UnpackOptions {
                archive_path: archive.clone(),
                dest_repo_path: dest.clone(),
                profile_dir: tmp.path().join("p2"),
                force: true,
            });
            assert_eq!(
                fs::read_to_string(victim_git.join("waylode-repo-id")).unwrap(),
                own,
                "{target:?}: {result:?}"
            );
            assert!(result.is_err(), "{target:?}");
        }
    }

    #[test]
    fn pack_and_unpack_roundtrip_with_sqlite_session_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        let profile_a = tmp.path().join("profile-a");
        let profile_b = tmp.path().join("profile-b");
        fs::create_dir_all(repo_a.join("crates/app")).unwrap();
        fs::create_dir_all(repo_b.join("crates/app")).unwrap();
        fs::create_dir_all(&profile_a).unwrap();
        fs::create_dir_all(&profile_b).unwrap();
        let git_a = make_git_dir(&repo_a);
        let _git_b = make_git_dir(&repo_b);
        let repo_a_canon = repo_a.canonicalize().unwrap();
        let repo_b_canon = repo_b.canonicalize().unwrap();

        let portable_id = crate::portable_repo_id::ensure_for_common_dir(&git_a).unwrap();

        // Seed a SQLite WAL session ledger in profile A.
        let db_a = profile_a.join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        let ledger_a = crate::terminal::session_ledger::SessionLedger::open(&db_a);
        let row_id = ledger_a.record_spawn(crate::terminal::session_ledger::NewSessionRow {
            terminal_id: "term-sql-1".into(),
            launcher: "claude".into(),
            native_id: Some("6f0a6d1e-1111-4222-8333-444455556666".into()),
            repo_path: repo_a_canon.to_string_lossy().into_owned(),
            start_dir: None,
            cwd: repo_a_canon
                .join("crates/app")
                .to_string_lossy()
                .into_owned(),
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        let _ = portable_id;
        assert_eq!(ledger_a.mark_app_quit(), 1);
        drop(ledger_a);

        let archive_path = tmp.path().join("sqlite-sessions.waylode-pack");
        let pack_report = pack_workspace(&PackOptions {
            repo_path: repo_a_canon.clone(),
            profile_dir: profile_a,
            out_path: archive_path.clone(),
            include_refs: false,
        })
        .unwrap();
        assert!(
            pack_report
                .entries
                .iter()
                .any(|e| e == crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE),
            "expected sqlite ledger in pack entries: {:?}",
            pack_report.entries
        );

        let unpack_report = unpack_workspace(&UnpackOptions {
            archive_path,
            dest_repo_path: repo_b_canon.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap();
        assert_eq!(unpack_report.rebound_terminal_rows, 1);

        let db_b = profile_b.join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
        assert!(db_b.is_file());
        let ledger_b = crate::terminal::session_ledger::SessionLedger::open(&db_b);
        let view = ledger_b.view();
        let offer = view
            .offers
            .iter()
            .find(|o| o.row_id == row_id)
            .expect("rebound sqlite session row must be visible");
        assert_eq!(offer.repo_path, repo_b_canon.to_string_lossy());
        assert_eq!(offer.cwd, repo_b_canon.join("crates/app").to_string_lossy());
    }

    #[test]
    fn pack_and_unpack_roundtrip_with_repo_records_sqlite() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        let profile_a = tmp.path().join("profile-a");
        let profile_b = tmp.path().join("profile-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        fs::create_dir_all(&profile_a).unwrap();
        fs::create_dir_all(&profile_b).unwrap();
        let git_a = make_git_dir(&repo_a);
        let _git_b = make_git_dir(&repo_b);
        let repo_a_canon = repo_a.canonicalize().unwrap();
        let repo_b_canon = repo_b.canonicalize().unwrap();

        let repo_id = crate::portable_repo_id::ensure_for_common_dir(&git_a).unwrap();
        let db_a = crate::repo_records_store::db_path_in(&profile_a);
        let conn_a = crate::repo_records_store::open_db(&db_a).unwrap();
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
        crate::repo_records_store::put_campaign(&conn_a, &repo_id, "camp-pack", &camp_payload, 5)
            .unwrap();
        crate::repo_records_store::put_restack(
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
                .any(|e| e == crate::repo_records_store::REPO_RECORDS_DB_FILE),
            "expected repo-records.v1.sqlite in pack entries: {:?}",
            pack_report.entries
        );

        // Refuse to overwrite an existing repo-records.v1.sqlite without `--force`.
        let existing_profile = tmp.path().join("existing-profile");
        fs::create_dir_all(&existing_profile).unwrap();
        let _ = crate::repo_records_store::open_db(&crate::repo_records_store::db_path_in(
            &existing_profile,
        ))
        .unwrap();
        let err = unpack_workspace(&UnpackOptions {
            archive_path: archive_path.clone(),
            dest_repo_path: repo_b_canon.clone(),
            profile_dir: existing_profile,
            force: false,
        })
        .unwrap_err();
        assert!(
            err.contains(crate::repo_records_store::REPO_RECORDS_DB_FILE),
            "{err}"
        );

        let unpack_report = unpack_workspace(&UnpackOptions {
            archive_path,
            dest_repo_path: repo_b_canon.clone(),
            profile_dir: profile_b.clone(),
            force: false,
        })
        .unwrap();
        assert_eq!(unpack_report.rebound_campaign_rows, 1);

        let db_b = crate::repo_records_store::db_path_in(&profile_b);
        let conn_b = crate::repo_records_store::open_db(&db_b).unwrap();
        let raw = crate::repo_records_store::get_campaign(&conn_b, &repo_id, "camp-pack")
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
        assert!(crate::repo_records_store::has_restack(&conn_b, &repo_id, "2000-1").unwrap());
    }
}
