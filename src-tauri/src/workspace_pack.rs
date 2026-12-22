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
//! - `repository-trust-v1/` portable trust key + signed repository grant
//! - Optional local refs metadata when `--include-refs` is passed (never bundles
//!   raw Git object history)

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
    DevmapSqlite,
    StackLeaseJson,
    StackBaseSqlite,
    StackBaseCsr,
    StackDeltaSqlite,
    TrustPortableKey,
    TrustPortableGrant,
    LocalRefsJson,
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
    pub includes_refs: bool,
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

fn set_private_file_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn set_readonly_file_mode(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))
            .map_err(|e| format!("cannot seal {}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms).map_err(|e| format!("cannot seal {}: {e}", path.display()))
    }
}

fn set_writable_if_exists(path: &Path) {
    if !path.exists() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            // On non-Unix platforms (Windows) `set_readonly(false)` only clears
            // the read-only attribute; Unix permissions are handled above.
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn install_file_atomic(staged: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    set_writable_if_exists(dest);
    let tmp = dest.with_file_name(format!(
        ".{}.unpack-{}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    fs::copy(staged, &tmp).map_err(|e| format!("cannot stage {}: {e}", tmp.display()))?;
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot install {}: {e}", dest.display())
    })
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
        let workbench_src = opts.profile_dir.join("workbench.sqlite");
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

        // 6. Portable repository trust key + grant
        let trust_root = opts.profile_dir.join("repository-trust-v1");
        if trust_root.is_dir() {
            if let Ok(Some((key_path, grant_path))) =
                crate::repository_trust::ensure_portable_grant_in(&trust_root, &repo_canon)
            {
                if key_path.is_file() {
                    let dst_key = stage.join("portable-trust-key.v1");
                    fs::copy(&key_path, &dst_key)
                        .map_err(|e| format!("cannot copy trust key: {e}"))?;
                    add_staged(
                        PackEntryKind::TrustPortableKey,
                        "repository-trust-v1/portable-trust-key.v1",
                        dst_key,
                    )?;
                }
                if grant_path.is_file() {
                    let grant_name = grant_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("portable.portable-repo.json");
                    let dst_grant = stage.join(grant_name);
                    fs::copy(&grant_path, &dst_grant)
                        .map_err(|e| format!("cannot copy trust grant: {e}"))?;
                    add_staged(
                        PackEntryKind::TrustPortableGrant,
                        &format!("repository-trust-v1/{grant_name}"),
                        dst_grant,
                    )?;
                }
            }
        }

        // 7. Optional local refs metadata (no raw Git object packs)
        if opts.include_refs {
            let refs = collect_local_refs(&common_git_dir);
            let dst_refs = stage.join("refs.json");
            let json = serde_json::to_vec_pretty(&refs)
                .map_err(|e| format!("cannot serialize local refs: {e}"))?;
            fs::write(&dst_refs, json).map_err(|e| format!("cannot write local refs: {e}"))?;
            add_staged(PackEntryKind::LocalRefsJson, "refs.json", dst_refs)?;
        }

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
    let common_git_dir = crate::portable_repo_id::resolve_common_git_dir_fs(&dest_canon)
        .ok_or_else(|| format!("{} is not a Git repository checkout", dest_canon.display()))?;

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
            if entry.size > MAX_ENTRY_BYTES {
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

        // Phase 1: Validate all SQLite databases and StackLease base content
        // inside the staging directory BEFORE touching live workspace files.
        let mut staged_lease_path: Option<PathBuf> = None;
        let mut staged_base_path: Option<PathBuf> = None;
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

        // Phase 2: Anchor the portable repository ID in destination `<common_git_dir>/waylode-repo-id`.
        crate::portable_repo_id::write_for_common_dir(&common_git_dir, &manifest.repo_id)?;

        // Phase 3: Atomically install verified staged artifacts into destination.
        let mut restored_entries = Vec::new();
        let mut rebound_terminal_rows = 0usize;
        let trust_root = opts.profile_dir.join("repository-trust-v1");
        let devmap_dest = devmap_extract::paths::store_path(&dest_canon);
        let lease_dest = devmap_extract::paths::stack_lease_path(&dest_canon);
        let delta_dest = devmap_extract::paths::stack_delta_path(&dest_canon);
        let stack_dir_dest = lease_dest.parent().unwrap_or(&dest_canon).join("stack");

        for (entry, path) in &extracted {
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
                    let dest = opts.profile_dir.join("workbench.sqlite");
                    install_file_atomic(path, &dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::LedgerSqlite => {
                    let dest = dest_canon.join(".devcouncil").join("ledger.sqlite");
                    install_file_atomic(path, &dest)?;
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
                    let dest = opts
                        .profile_dir
                        .join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
                    install_file_atomic(path, &dest)?;
                    for suffix in ["-wal", "-shm"] {
                        let mut os = dest.as_os_str().to_os_string();
                        os.push(suffix);
                        let _ = fs::remove_file(PathBuf::from(os));
                    }
                    set_private_file_mode(&dest);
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
                    let dest = opts.profile_dir.join("terminal-sessions.v1.jsonl");
                    install_file_atomic(path, &dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::DevmapSqlite => {
                    install_file_atomic(path, &devmap_dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackBaseSqlite => {
                    let dest = stack_dir_dest.join("base.sqlite");
                    install_file_atomic(path, &dest)?;
                    set_readonly_file_mode(&dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackBaseCsr => {
                    let dest = stack_dir_dest.join("base.sqlite.csr");
                    install_file_atomic(path, &dest)?;
                    set_readonly_file_mode(&dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackDeltaSqlite => {
                    install_file_atomic(path, &delta_dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::StackLeaseJson => {
                    install_file_atomic(path, &lease_dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::TrustPortableKey => {
                    let dest = trust_root.join("portable-trust-key.v1");
                    install_file_atomic(path, &dest)?;
                    set_private_file_mode(&dest);
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::TrustPortableGrant => {
                    let dest = crate::repository_trust::portable_repository_record(
                        &trust_root,
                        &manifest.repo_id,
                    );
                    install_file_atomic(path, &dest)?;
                    set_private_file_mode(&dest);
                    restored_entries.push(entry.rel_path.clone());
                }
                PackEntryKind::LocalRefsJson => {
                    let dest = dest_canon.join(".devcouncil").join("unpacked-refs.json");
                    install_file_atomic(path, &dest)?;
                    restored_entries.push(entry.rel_path.clone());
                }
            }
        }

        Ok(UnpackReport {
            repo_id: manifest.repo_id,
            dest_repo_path: dest_canon.to_string_lossy().into_owned(),
            restored_entries,
            rebound_terminal_rows,
            includes_refs: manifest.includes_refs,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    result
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

        // 1. Trust repo A so a signed portable trust token & key are generated.
        let trust_a = profile_a.join("repository-trust-v1");
        fs::create_dir_all(&trust_a).unwrap();
        repository_trust::grant_in_store_for_test(&trust_a, &repo_a_canon).unwrap();
        let portable_id = crate::portable_repo_id::read_for_common_dir(&git_a).unwrap();

        // 2. Seed workbench.sqlite, ledger.sqlite, terminal-sessions.v1.jsonl, devmap.sqlite,
        //    and stacked base.sqlite + stack_lease.json.
        seed_valid_sqlite(
            &profile_a.join("workbench.sqlite"),
            "CREATE TABLE work_repositories (id TEXT PRIMARY KEY, identity_key TEXT);
             INSERT INTO work_repositories VALUES ('r1', 'placeholder');",
        );
        {
            let conn = Connection::open(profile_a.join("workbench.sqlite")).unwrap();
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

        // Verify portable trust admits Repo B without prompting.
        #[cfg(unix)]
        {
            let trust_b = profile_b.join("repository-trust-v1");
            assert!(
                repository_trust::trusted_by_store_at(&trust_b, repo_b_canon.to_str().unwrap())
                    .unwrap(),
                "unpacked portable trust token must admit Repo B without prompting"
            );
        }

        // Verify terminal session row was rebound to Repo B.
        let term_b = fs::read_to_string(profile_b.join("terminal-sessions.v1.jsonl")).unwrap();
        let parsed_row: serde_json::Value = serde_json::from_str(term_b.trim()).unwrap();
        assert_eq!(
            parsed_row["repo_path"].as_str().unwrap(),
            repo_b_canon.to_string_lossy()
        );
        assert!(parsed_row["start_dir"].is_null());
        assert_eq!(
            parsed_row["cwd"].as_str().unwrap(),
            repo_b_canon.join("crates/app").to_string_lossy()
        );

        // Verify unpacked devmap.sqlite was rebound to Repo B.
        let devmap_b = devmap_extract::paths::store_path(&repo_b_canon);
        let store_b = devmap_store::Store::open(&devmap_b).unwrap();
        assert_eq!(
            store_b.latest_repo_root().unwrap().as_deref(),
            Some(repo_b_canon.to_string_lossy().as_ref())
        );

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
        assert!(!profile_b.join("workbench.sqlite").exists());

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
}
