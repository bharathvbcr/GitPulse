//! Materialized workspace-level SQLite index cache (`.devmap/workspace_index.sqlite`).
//!
//! Stored beside `workspace.json`, keyed by `(repo_name, root_path, db_path, generation_id, pending_count)`.
//! Enables sub-100 ms, low-RSS `workspace links` and `federate impact` queries across
//! large multi-repo workspaces without decompressing `file_payloads` in sibling stores.
//!
//! Security and consistency invariants:
//! - Enforces symlink refusal and post-open `(dev, ino)` TOCTOU verification on the cache
//!   file and its WAL/SHM sidecars.
//! - Queries open the cache strictly read-only and verify every admitted repository's live
//!   `(generation_id, pending_count, resolved_root, db_path)` via `OpenedWorkspace::open_entry`,
//!   so confined/refused repositories are never served from cache and stale generations
//!   transparently fall back to live extraction reads.
//! - `sync_workspace_index` opens admitted repositories under `Freshness::GenerationOnly`,
//!   skips unchanged repositories, extracts changed repositories in parallel, and writes each
//!   repository in an atomic SQLite WAL transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, ensure, Context, Result};
use devmap_extract::model::{
    is_receiver_slot, ExtractedCall, ExtractedImport, ExtractedReference, Extraction,
    ReferenceKind, Span,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::federate::{
    importable, FederatedDefinition, FederatedDegradedRepo, Freshness, OpenedWorkspace,
    RootConfinement,
};

/// File name of the materialized workspace index cache, stored beside `workspace.json`.
pub const WORKSPACE_INDEX_FILENAME: &str = "workspace_index.sqlite";

/// Current SQLite `PRAGMA user_version` for `workspace_index.sqlite`.
pub const WORKSPACE_INDEX_SCHEMA_VERSION: i32 = 2;

/// Maximum parallel worker threads used when refreshing changed repositories.
const MAX_SYNC_WORKERS: usize = 8;

/// Path to `workspace_index.sqlite` stored beside `manifest_path` (`workspace.json`).
pub fn workspace_index_path(manifest_path: &Path) -> PathBuf {
    manifest_path.with_file_name(WORKSPACE_INDEX_FILENAME)
}

/// Summary returned by [`sync_workspace_index`] and `devmap workspace sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceSyncReport {
    pub workspace_path: String,
    pub cache_path: String,
    pub root_confinement: RootConfinement,
    pub repos_total: usize,
    pub repos_synced: usize,
    pub repos_unchanged: usize,
    pub repos_degraded: Vec<FederatedDegradedRepo>,
    pub synced_repos: Vec<String>,
    pub unchanged_repos: Vec<String>,
}

/// Cached per-repository stamp stored in `repo_stamps`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoStamp {
    root_path: String,
    db_path: String,
    generation_id: u32,
    pending_count: usize,
    dynamic_import_count: usize,
}

/// Normalized bare-name lookup key matching `federate::name_matches_target`.
///
/// Takes the rightmost non-empty segment after `::`, `.`, or `/`.
pub(crate) fn index_bare_key(name: &str) -> &str {
    let trimmed = name.trim();
    let mut best_start = 0usize;
    if let Some(pos) = trimmed.rfind("::") {
        let candidate = pos + 2;
        if candidate < trimmed.len() && candidate > best_start {
            best_start = candidate;
        }
    }
    if let Some(pos) = trimmed.rfind('.') {
        let candidate = pos + 1;
        if candidate < trimmed.len() && candidate > best_start {
            best_start = candidate;
        }
    }
    if let Some(pos) = trimmed.rfind('/') {
        let candidate = pos + 1;
        if candidate < trimmed.len() && candidate > best_start {
            best_start = candidate;
        }
    }
    &trimmed[best_start..]
}

fn ref_kind_to_str(kind: ReferenceKind) -> &'static str {
    match kind {
        ReferenceKind::Call => "Call",
        ReferenceKind::Constructor => "Constructor",
        ReferenceKind::Type => "Type",
        ReferenceKind::TypeQualifier => "TypeQualifier",
        ReferenceKind::Heritage => "Heritage",
        ReferenceKind::HeritageInterface => "HeritageInterface",
        ReferenceKind::Decorator => "Decorator",
        ReferenceKind::JsxTag => "JsxTag",
        ReferenceKind::Name => "Name",
        ReferenceKind::Selector => "Selector",
        ReferenceKind::EntryName => "EntryName",
    }
}

fn ref_kind_from_str(s: &str) -> Option<ReferenceKind> {
    match s {
        "Call" => Some(ReferenceKind::Call),
        "Constructor" => Some(ReferenceKind::Constructor),
        "Type" => Some(ReferenceKind::Type),
        "TypeQualifier" => Some(ReferenceKind::TypeQualifier),
        "Heritage" => Some(ReferenceKind::Heritage),
        "HeritageInterface" => Some(ReferenceKind::HeritageInterface),
        "Decorator" => Some(ReferenceKind::Decorator),
        "JsxTag" => Some(ReferenceKind::JsxTag),
        "Name" => Some(ReferenceKind::Name),
        "Selector" => Some(ReferenceKind::Selector),
        "EntryName" => Some(ReferenceKind::EntryName),
        _ => None,
    }
}

/// Refuse symlinks on the cache path, its parent directory, and `-wal`/`-shm` sidecars.
/// Returns `(dev, ino)` of `cache_path` when it already exists on Unix.
fn validate_cache_path(cache_path: &Path, must_exist: bool) -> Result<Option<(u64, u64)>> {
    if let Some(parent) = cache_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "refused: workspace cache directory {} is a symlink",
                    parent.display()
                );
                ensure!(
                    meta.is_dir(),
                    "refused: workspace cache directory {} is not a directory",
                    parent.display()
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !must_exist => {}
            Err(e) => {
                bail!(
                    "cannot inspect workspace cache directory {}: {e}",
                    parent.display()
                );
            }
        }
    }

    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", cache_path.display()));
        if let Ok(meta) = std::fs::symlink_metadata(&sidecar) {
            ensure!(
                !meta.file_type().is_symlink(),
                "refused: workspace cache sidecar {} is a symlink",
                sidecar.display()
            );
            ensure!(
                meta.is_file(),
                "refused: workspace cache sidecar {} is not a regular file",
                sidecar.display()
            );
        }
    }

    match std::fs::symlink_metadata(cache_path) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink(),
                "refused: workspace cache {} is a symlink",
                cache_path.display()
            );
            ensure!(
                meta.is_file(),
                "refused: workspace cache {} is not a regular file",
                cache_path.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Ok(Some((meta.dev(), meta.ino())))
            }
            #[cfg(not(unix))]
            {
                Ok(None)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !must_exist => Ok(None),
        Err(e) => Err(anyhow!(
            "cannot inspect workspace cache {}: {e}",
            cache_path.display()
        )),
    }
}

/// Post-open `(dev, ino)` TOCTOU verification on Unix.
fn verify_cache_inode(cache_path: &Path, expected_dev_ino: Option<(u64, u64)>) -> Result<()> {
    #[cfg(unix)]
    if let Some((exp_dev, exp_ino)) = expected_dev_ino {
        use std::os::unix::fs::MetadataExt;
        let after = std::fs::symlink_metadata(cache_path).with_context(|| {
            format!(
                "refused: workspace cache {} vanished during open",
                cache_path.display()
            )
        })?;
        ensure!(
            !after.file_type().is_symlink()
                && after.is_file()
                && after.dev() == exp_dev
                && after.ino() == exp_ino,
            "refused: workspace cache inode changed during open (TOCTOU)"
        );
    }
    #[cfg(not(unix))]
    let _ = (cache_path, expected_dev_ino);
    Ok(())
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS repo_stamps (
    repo_name TEXT PRIMARY KEY,
    root_path TEXT NOT NULL,
    db_path TEXT NOT NULL,
    generation_id INTEGER NOT NULL,
    pending_count INTEGER NOT NULL,
    dynamic_import_count INTEGER NOT NULL,
    synced_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS exported_definitions (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    symbol_name TEXT NOT NULL,
    bare_name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    qualified_bare_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    is_exported INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_exported_defs_repo_bare
    ON exported_definitions(repo_name, bare_name);
CREATE INDEX IF NOT EXISTS idx_exported_defs_repo_qbare
    ON exported_definitions(repo_name, qualified_bare_name);

CREATE TABLE IF NOT EXISTS repo_imports (
    id INTEGER PRIMARY KEY,
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    language TEXT NOT NULL,
    module_specifier TEXT NOT NULL,
    specifier_trimmed TEXT NOT NULL,
    imported_names_json TEXT NOT NULL,
    local_names_json TEXT NOT NULL,
    alias TEXT,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_repo_imports_repo_spec
    ON repo_imports(repo_name, specifier_trimmed);

CREATE TABLE IF NOT EXISTS repo_import_names (
    repo_name TEXT NOT NULL,
    bare_name TEXT NOT NULL,
    import_id INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_repo_import_names_repo_bare
    ON repo_import_names(repo_name, bare_name);

CREATE TABLE IF NOT EXISTS reexports (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    exported_name TEXT NOT NULL,
    bare_name TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_reexports_repo_bare
    ON reexports(repo_name, bare_name);

CREATE TABLE IF NOT EXISTS metal_entry_points (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_metal_entry_points_repo
    ON metal_entry_points(repo_name);

CREATE TABLE IF NOT EXISTS entry_name_refs (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    name TEXT NOT NULL,
    from_symbol TEXT
);
CREATE INDEX IF NOT EXISTS idx_entry_name_refs_repo_name
    ON entry_name_refs(repo_name, name);

CREATE TABLE IF NOT EXISTS symbol_refs (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    language TEXT NOT NULL,
    is_call INTEGER NOT NULL,
    name TEXT NOT NULL,
    bare_name TEXT NOT NULL,
    ref_kind TEXT,
    enclosing_symbol TEXT,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_symbol_refs_repo_bare
    ON symbol_refs(repo_name, bare_name);

CREATE TABLE IF NOT EXISTS repo_providers (
    repo_name TEXT PRIMARY KEY,
    provided_json TEXT NOT NULL
);
"#;

const DROP_ALL_SQL: &str = r#"
DROP TABLE IF EXISTS repo_providers;
DROP TABLE IF EXISTS symbol_refs;
DROP TABLE IF EXISTS entry_name_refs;
DROP TABLE IF EXISTS metal_entry_points;
DROP TABLE IF EXISTS reexports;
DROP TABLE IF EXISTS repo_import_names;
DROP TABLE IF EXISTS repo_imports;
DROP TABLE IF EXISTS exported_definitions;
DROP TABLE IF EXISTS repo_stamps;
"#;

fn open_read_write_cache(cache_path: &Path) -> Result<Connection> {
    if let Some(parent) = cache_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "cannot create workspace cache directory {}",
                parent.display()
            )
        })?;
    }
    let expected_dev_ino = validate_cache_path(cache_path, false)?;
    let conn = Connection::open_with_flags(
        cache_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("cannot open workspace cache {}", cache_path.display()))?;
    verify_cache_inode(cache_path, expected_dev_ino)?;

    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;",
    )
    .with_context(|| {
        format!(
            "cannot configure WAL mode on workspace cache {}",
            cache_path.display()
        )
    })?;

    let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version > WORKSPACE_INDEX_SCHEMA_VERSION {
        bail!(
            "workspace cache {} has schema version {version}, newer than supported version {WORKSPACE_INDEX_SCHEMA_VERSION}",
            cache_path.display()
        );
    }
    if version != WORKSPACE_INDEX_SCHEMA_VERSION {
        conn.execute_batch(DROP_ALL_SQL)?;
        conn.execute_batch(SCHEMA_SQL)?;
        conn.execute_batch(&format!(
            "PRAGMA user_version = {WORKSPACE_INDEX_SCHEMA_VERSION};"
        ))?;
    } else {
        conn.execute_batch(SCHEMA_SQL)?;
    }

    Ok(conn)
}

/// Strictly read-only handle to `.devmap/workspace_index.sqlite`.
pub(crate) struct WorkspaceIndexReader {
    conn: Connection,
    stamps: BTreeMap<String, RepoStamp>,
}

/// Prefix range patterns derived from `ImportProviders` for indexed SQL queries.
#[derive(Debug, Default)]
pub(crate) struct ImportPrefixFilter {
    /// Module prefixes (Go, Python, npm): match `spec == p` or `spec` starting with `p/` or `p.`.
    pub(crate) module_prefixes: Vec<String>,
    /// Rust crate spellings: match `spec == s`, `spec == "::s"`, or starting with `s::` / `::s::`.
    pub(crate) rust_spellings: Vec<String>,
}

/// Cached import row with its file path and language.
pub(crate) struct CachedFileImport {
    pub(crate) id: i64,
    pub(crate) file_path: String,
    pub(crate) language: String,
    pub(crate) import: ExtractedImport,
}

/// Cached call or non-call reference row.
pub(crate) enum CachedSymbolRef {
    Call {
        file_path: String,
        language: String,
        call: ExtractedCall,
    },
    Reference {
        file_path: String,
        language: String,
        reference: ExtractedReference,
    },
}

impl WorkspaceIndexReader {
    /// Open `.devmap/workspace_index.sqlite` beside `manifest_path` strictly read-only.
    ///
    /// Returns `None` if `manifest_path` is empty, the cache file does not exist, any
    /// symlink/TOCTOU guard fails, the schema version differs, or the file cannot be read.
    /// Never creates or mutates any file in `.devmap/`.
    pub(crate) fn open_read_only(manifest_path: &Path) -> Option<Self> {
        if manifest_path.as_os_str().is_empty() {
            return None;
        }
        let cache_path = workspace_index_path(manifest_path);
        let expected_dev_ino = validate_cache_path(&cache_path, true).ok()?;

        let conn = match Connection::open_with_flags(
            &cache_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(conn) => conn,
            Err(_) => {
                // On a strictly read-only filesystem where SQLite cannot create `-shm`,
                // fall back to `immutable=1` ONLY when no `-wal` sidecar exists.
                let wal_path = PathBuf::from(format!("{}-wal", cache_path.display()));
                if wal_path.exists() {
                    return None;
                }
                let uri = format!(
                    "file:{}?immutable=1",
                    cache_path
                        .to_string_lossy()
                        .replace('?', "%3F")
                        .replace('#', "%23")
                );
                Connection::open_with_flags(
                    uri,
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                        | OpenFlags::SQLITE_OPEN_URI
                        | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .ok()?
            }
        };

        verify_cache_inode(&cache_path, expected_dev_ino).ok()?;
        let _ = conn.execute_batch("PRAGMA busy_timeout = 2000; PRAGMA query_only = ON;");

        let version: i32 = conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .ok()?;
        if version != WORKSPACE_INDEX_SCHEMA_VERSION {
            return None;
        }

        let mut stmt = conn
            .prepare(
                "SELECT repo_name, root_path, db_path, generation_id, pending_count, dynamic_import_count
                 FROM repo_stamps",
            )
            .ok()?;
        let rows = stmt
            .query_map([], |row| {
                let repo_name: String = row.get(0)?;
                let root_path: String = row.get(1)?;
                let db_path: String = row.get(2)?;
                let generation_id: i64 = row.get(3)?;
                let pending_count: i64 = row.get(4)?;
                let dynamic_import_count: i64 = row.get(5)?;
                Ok((
                    repo_name,
                    RepoStamp {
                        root_path,
                        db_path,
                        generation_id: u32::try_from(generation_id).unwrap_or(0),
                        pending_count: usize::try_from(pending_count).unwrap_or(0),
                        dynamic_import_count: usize::try_from(dynamic_import_count).unwrap_or(0),
                    },
                ))
            })
            .ok()?;

        let mut stamps = BTreeMap::new();
        for row in rows {
            let (name, stamp) = row.ok()?;
            stamps.insert(name, stamp);
        }
        drop(stmt);

        Some(Self { conn, stamps })
    }

    /// Returns `Some(dynamic_import_count)` when `repo_name` is cached at the exact live
    /// `(resolved_root, db_path, generation_id, pending_count)`.
    pub(crate) fn repo_stamp_matches(
        &self,
        repo_name: &str,
        resolved_root: &Path,
        db_path: &Path,
        generation_id: u32,
        pending_count: usize,
    ) -> Option<usize> {
        let stamp = self.stamps.get(repo_name)?;
        if stamp.generation_id == generation_id
            && stamp.pending_count == pending_count
            && stamp.root_path == resolved_root.display().to_string()
            && stamp.db_path == db_path.display().to_string()
        {
            Some(stamp.dynamic_import_count)
        } else {
            None
        }
    }

    /// Cached provider declarations (Go modules, Rust crates, Python packages,
    /// root `package.json`, and manifest refusals) for `repo_name`.
    pub(crate) fn repo_provided(
        &self,
        repo_name: &str,
    ) -> Option<crate::engine::workspace::Provided> {
        let json: String = self
            .conn
            .prepare_cached("SELECT provided_json FROM repo_providers WHERE repo_name = ?1")
            .ok()?
            .query_row(params![repo_name], |row| row.get(0))
            .optional()
            .ok()??;
        serde_json::from_str(&json).ok()
    }

    /// Metal entry points cached for `repo_name`: `(file_path, name, qualified_name)`.
    pub(crate) fn metal_entry_points(
        &self,
        repo_name: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, name, qualified_name
             FROM metal_entry_points
             WHERE repo_name = ?1",
        )?;
        let rows = stmt.query_map(params![repo_name], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Entry-name references in `repo_name` matching a specific Metal entry point `name`.
    /// Returns `(file_path, from_symbol)`.
    pub(crate) fn entry_name_refs_for(
        &self,
        repo_name: &str,
        name: &str,
    ) -> Result<Vec<(String, Option<String>)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, from_symbol
             FROM entry_name_refs
             WHERE repo_name = ?1 AND name = ?2",
        )?;
        let rows = stmt.query_map(params![repo_name, name], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Exported / importable definitions in `repo_name` whose bare name or qualified bare name
    /// matches `bare`.
    pub(crate) fn exported_definitions(
        &self,
        repo_name: &str,
        bare: &str,
    ) -> Result<Vec<FederatedDefinition>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, symbol_name, qualified_name, kind, is_exported
             FROM exported_definitions
             WHERE repo_name = ?1 AND (bare_name = ?2 OR qualified_bare_name = ?2)",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], |row| {
            let is_exported: i64 = row.get(4)?;
            Ok(FederatedDefinition {
                repo: repo_name.to_string(),
                file_path: row.get(0)?,
                symbol_name: row.get(1)?,
                qualified_name: row.get(2)?,
                kind: row.get(3)?,
                is_exported: is_exported != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Count of re-export entries in `repo_name` matching `bare` (or `*`).
    pub(crate) fn reexport_names(&self, repo_name: &str, bare: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT exported_name
             FROM reexports
             WHERE repo_name = ?1 AND (bare_name = ?2 OR exported_name = '*')",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], |row| row.get(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Imports in `repo_name` whose `imported_names` or `module_specifier` mention `bare`.
    pub(crate) fn imports_naming_bare(
        &self,
        repo_name: &str,
        bare: &str,
    ) -> Result<Vec<CachedFileImport>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT i.id, i.file_path, i.language, i.module_specifier,
                    i.imported_names_json, i.local_names_json, i.alias, i.start_byte, i.end_byte
             FROM repo_import_names n
             JOIN repo_imports i ON i.id = n.import_id
             WHERE n.repo_name = ?1 AND n.bare_name = ?2",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], decode_import_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Imports in `repo_name` matching any prefix or Rust crate spelling in `filter`.
    /// Uses B-tree range scans on `(repo_name, specifier_trimmed)`.
    pub(crate) fn imports_matching_prefixes(
        &self,
        repo_name: &str,
        filter: &ImportPrefixFilter,
    ) -> Result<Vec<CachedFileImport>> {
        let mut seen_ids = BTreeSet::new();
        let mut out = Vec::new();

        let mut mod_stmt = self.conn.prepare_cached(
            "SELECT id, file_path, language, module_specifier,
                    imported_names_json, local_names_json, alias, start_byte, end_byte
             FROM repo_imports
             WHERE repo_name = ?1
               AND (specifier_trimmed = ?2 OR (specifier_trimmed >= ?3 AND specifier_trimmed < ?4))",
        )?;

        for prefix in &filter.module_prefixes {
            if prefix.is_empty() {
                continue;
            }
            // ASCII '.' is 0x2E, '/' is 0x2F, '0' is 0x30.
            // `[prefix + ".", prefix + "0")` covers both `prefix.*` and `prefix/*`.
            let lo = format!("{prefix}.");
            let hi = format!("{prefix}0");
            let rows = mod_stmt.query_map(params![repo_name, prefix, lo, hi], decode_import_row)?;
            for row in rows {
                let item = row?;
                if seen_ids.insert(item.id) {
                    out.push(item);
                }
            }
        }

        let mut rust_stmt = self.conn.prepare_cached(
            "SELECT id, file_path, language, module_specifier,
                    imported_names_json, local_names_json, alias, start_byte, end_byte
             FROM repo_imports
             WHERE repo_name = ?1
               AND (specifier_trimmed = ?2
                    OR (specifier_trimmed >= ?3 AND specifier_trimmed < ?4)
                    OR specifier_trimmed = ?5
                    OR (specifier_trimmed >= ?6 AND specifier_trimmed < ?7))",
        )?;

        for spelling in &filter.rust_spellings {
            if spelling.is_empty() {
                continue;
            }
            // ASCII ':' is 0x3A, ';' is 0x3B.
            let lo1 = format!("{spelling}::");
            let hi1 = format!("{spelling}:;");
            let exact2 = format!("::{spelling}");
            let lo2 = format!("::{spelling}::");
            let hi2 = format!("::{spelling}:;");
            let rows = rust_stmt.query_map(
                params![repo_name, spelling, lo1, hi1, exact2, lo2, hi2],
                decode_import_row,
            )?;
            for row in rows {
                let item = row?;
                if seen_ids.insert(item.id) {
                    out.push(item);
                }
            }
        }

        Ok(out)
    }

    /// Calls and non-call references in `repo_name` whose bare name matches `bare`.
    pub(crate) fn symbol_refs_by_bare(
        &self,
        repo_name: &str,
        bare: &str,
    ) -> Result<Vec<CachedSymbolRef>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, language, is_call, name, ref_kind, enclosing_symbol, start_byte, end_byte
             FROM symbol_refs
             WHERE repo_name = ?1 AND bare_name = ?2",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], |row| {
            let file_path: String = row.get(0)?;
            let language: String = row.get(1)?;
            let is_call: i64 = row.get(2)?;
            let name: String = row.get(3)?;
            let ref_kind: Option<String> = row.get(4)?;
            let enclosing_symbol: Option<String> = row.get(5)?;
            let start_byte: i64 = row.get(6)?;
            let end_byte: i64 = row.get(7)?;
            let span = Span {
                start_byte: usize::try_from(start_byte).unwrap_or(0),
                end_byte: usize::try_from(end_byte).unwrap_or(0),
            };
            Ok((
                file_path,
                language,
                is_call != 0,
                name,
                ref_kind,
                enclosing_symbol,
                span,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (file_path, language, is_call, name, ref_kind, enclosing_symbol, span) = row?;
            if is_call {
                out.push(CachedSymbolRef::Call {
                    file_path,
                    language,
                    call: ExtractedCall {
                        caller_symbol: enclosing_symbol,
                        callee_name: name,
                        receiver_expr: None,
                        receiver_chain: None,
                        span,
                    },
                });
            } else if let Some(kind) = ref_kind.as_deref().and_then(ref_kind_from_str) {
                out.push(CachedSymbolRef::Reference {
                    file_path,
                    language,
                    reference: ExtractedReference {
                        name,
                        kind,
                        span,
                        enclosing_symbol,
                        assigned_to: None,
                        receiver_expr: None,
                        access_mode: None,
                    },
                });
            }
        }
        Ok(out)
    }
}

fn decode_import_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedFileImport> {
    let id: i64 = row.get(0)?;
    let file_path: String = row.get(1)?;
    let language: String = row.get(2)?;
    let module_specifier: String = row.get(3)?;
    let imported_names_json: String = row.get(4)?;
    let local_names_json: String = row.get(5)?;
    let alias: Option<String> = row.get(6)?;
    let start_byte: i64 = row.get(7)?;
    let end_byte: i64 = row.get(8)?;

    let imported_names: Vec<String> =
        serde_json::from_str(&imported_names_json).unwrap_or_default();
    let local_names: Vec<String> = serde_json::from_str(&local_names_json).unwrap_or_default();

    Ok(CachedFileImport {
        id,
        file_path,
        language,
        import: ExtractedImport {
            raw_import: String::new(),
            module_specifier,
            imported_names,
            local_names,
            alias,
            span: Span {
                start_byte: usize::try_from(start_byte).unwrap_or(0),
                end_byte: usize::try_from(end_byte).unwrap_or(0),
            },
            path_load: None,
        },
    })
}

/// Extracted rows for one repository, built in parallel and committed in one atomic transaction.
struct RepoSnapshot {
    repo_name: String,
    stamp: RepoStamp,
    provided: crate::engine::workspace::Provided,
    definitions: Vec<DefRow>,
    imports: Vec<ImportRow>,
    reexports: Vec<ReexportRow>,
    metal_entry_points: Vec<MetalEntryRow>,
    entry_name_refs: Vec<EntryNameRefRow>,
    symbol_refs: Vec<SymbolRefRow>,
}

struct DefRow {
    file_path: String,
    symbol_name: String,
    bare_name: String,
    qualified_name: String,
    qualified_bare_name: String,
    kind: String,
    is_exported: bool,
}

struct ImportRow {
    file_path: String,
    language: String,
    module_specifier: String,
    specifier_trimmed: String,
    imported_names_json: String,
    local_names_json: String,
    alias: Option<String>,
    start_byte: usize,
    end_byte: usize,
    bare_names: Vec<String>,
}

struct ReexportRow {
    file_path: String,
    exported_name: String,
    bare_name: String,
}

struct MetalEntryRow {
    file_path: String,
    name: String,
    qualified_name: String,
}

struct EntryNameRefRow {
    file_path: String,
    name: String,
    from_symbol: Option<String>,
}

struct SymbolRefRow {
    file_path: String,
    language: String,
    is_call: bool,
    name: String,
    bare_name: String,
    ref_kind: Option<&'static str>,
    enclosing_symbol: Option<String>,
    start_byte: usize,
    end_byte: usize,
}

fn build_repo_snapshot(
    repo_name: String,
    root_path: String,
    db_path: String,
    generation_id: u32,
    pending_count: usize,
    provided: crate::engine::workspace::Provided,
    extractions: Vec<Extraction>,
) -> RepoSnapshot {
    let mut definitions = Vec::new();
    let mut imports = Vec::new();
    let mut reexports = Vec::new();
    let mut metal_entry_points = Vec::new();
    let mut entry_name_refs = Vec::new();
    let mut symbol_refs = Vec::new();
    let mut dynamic_import_count = 0usize;

    for ext in &extractions {
        // 1. Exported / importable definitions (mirrors federate_impact_in Step 1)
        let mut seen_def_names: BTreeSet<&str> = BTreeSet::new();
        for sym in &ext.symbols {
            if importable(ext, sym) {
                seen_def_names.insert(sym.name.as_str());
                definitions.push(DefRow {
                    file_path: ext.file_path.clone(),
                    symbol_name: sym.name.clone(),
                    bare_name: index_bare_key(&sym.name).to_string(),
                    qualified_name: sym.qualified_name.clone(),
                    qualified_bare_name: index_bare_key(&sym.qualified_name).to_string(),
                    kind: sym.kind.as_str().to_string(),
                    is_exported: sym.is_exported,
                });
            }
        }
        for exp in &ext.exports {
            if !seen_def_names.contains(exp.exported_name.as_str()) {
                seen_def_names.insert(exp.exported_name.as_str());
                let qualified = format!("{}::{}", ext.file_path, exp.exported_name);
                let bare = index_bare_key(&exp.exported_name).to_string();
                definitions.push(DefRow {
                    file_path: ext.file_path.clone(),
                    symbol_name: exp.exported_name.clone(),
                    bare_name: bare.clone(),
                    qualified_name: qualified,
                    qualified_bare_name: bare,
                    kind: "Export".to_string(),
                    is_exported: true,
                });
            }
            if exp.module_specifier.is_some() {
                reexports.push(ReexportRow {
                    file_path: ext.file_path.clone(),
                    exported_name: exp.exported_name.clone(),
                    bare_name: index_bare_key(&exp.exported_name).to_string(),
                });
            }
        }

        // 2. Metal entry points
        for sym in ext.metal_entry_points() {
            metal_entry_points.push(MetalEntryRow {
                file_path: ext.file_path.clone(),
                name: sym.name.clone(),
                qualified_name: sym.qualified_name.clone(),
            });
        }

        // 3. Imports
        for imp in &ext.imports {
            if imp.path_load.is_some() {
                dynamic_import_count += 1;
                continue;
            }
            let spec_trimmed = imp.module_specifier.trim().to_string();
            let mut bare_set: BTreeSet<String> = BTreeSet::new();
            for n in &imp.imported_names {
                let k = index_bare_key(n);
                if !k.is_empty() {
                    bare_set.insert(k.to_string());
                }
            }
            let spec_bare = index_bare_key(&spec_trimmed);
            if !spec_bare.is_empty() {
                bare_set.insert(spec_bare.to_string());
            }
            imports.push(ImportRow {
                file_path: ext.file_path.clone(),
                language: ext.language.clone(),
                module_specifier: imp.module_specifier.clone(),
                specifier_trimmed: spec_trimmed,
                imported_names_json: serde_json::to_string(&imp.imported_names)
                    .unwrap_or_else(|_| "[]".to_string()),
                local_names_json: serde_json::to_string(&imp.local_names)
                    .unwrap_or_else(|_| "[]".to_string()),
                alias: imp.alias.clone(),
                start_byte: imp.span.start_byte,
                end_byte: imp.span.end_byte,
                bare_names: bare_set.into_iter().collect(),
            });
        }

        // 4. Calls
        for call in &ext.calls {
            let bare = index_bare_key(&call.callee_name);
            if bare.is_empty() {
                continue;
            }
            symbol_refs.push(SymbolRefRow {
                file_path: ext.file_path.clone(),
                language: ext.language.clone(),
                is_call: true,
                name: call.callee_name.clone(),
                bare_name: bare.to_string(),
                ref_kind: None,
                enclosing_symbol: call.caller_symbol.clone(),
                start_byte: call.span.start_byte,
                end_byte: call.span.end_byte,
            });
        }

        // 5. References (excluding receiver-typing slots; also capturing EntryName refs)
        for reference in &ext.references {
            if reference.kind == ReferenceKind::EntryName {
                let from_symbol = reference.enclosing_symbol.clone().or_else(|| {
                    reference
                        .assigned_to
                        .as_ref()
                        .map(|binding| format!("{}::{binding}", ext.file_path))
                });
                entry_name_refs.push(EntryNameRefRow {
                    file_path: ext.file_path.clone(),
                    name: reference.name.clone(),
                    from_symbol,
                });
            }
            if is_receiver_slot(reference) {
                continue;
            }
            let bare = index_bare_key(&reference.name);
            if bare.is_empty() {
                continue;
            }
            symbol_refs.push(SymbolRefRow {
                file_path: ext.file_path.clone(),
                language: ext.language.clone(),
                is_call: false,
                name: reference.name.clone(),
                bare_name: bare.to_string(),
                ref_kind: Some(ref_kind_to_str(reference.kind)),
                enclosing_symbol: reference.enclosing_symbol.clone(),
                start_byte: reference.span.start_byte,
                end_byte: reference.span.end_byte,
            });
        }
    }

    RepoSnapshot {
        repo_name,
        stamp: RepoStamp {
            root_path,
            db_path,
            generation_id,
            pending_count,
            dynamic_import_count,
        },
        provided,
        definitions,
        imports,
        reexports,
        metal_entry_points,
        entry_name_refs,
        symbol_refs,
    }
}

fn delete_repo_rows(tx: &rusqlite::Transaction<'_>, repo_name: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM repo_providers WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM repo_import_names WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM repo_imports WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM exported_definitions WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM reexports WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM metal_entry_points WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM entry_name_refs WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM symbol_refs WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM repo_stamps WHERE repo_name = ?1",
        params![repo_name],
    )?;
    Ok(())
}

fn write_repo_snapshot(conn: &mut Connection, snapshot: &RepoSnapshot) -> Result<()> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    delete_repo_rows(&tx, &snapshot.repo_name)?;

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO exported_definitions
             (repo_name, file_path, symbol_name, bare_name, qualified_name, qualified_bare_name, kind, is_exported)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for d in &snapshot.definitions {
            stmt.execute(params![
                &snapshot.repo_name,
                &d.file_path,
                &d.symbol_name,
                &d.bare_name,
                &d.qualified_name,
                &d.qualified_bare_name,
                &d.kind,
                i64::from(d.is_exported),
            ])?;
        }
    }

    {
        let mut imp_stmt = tx.prepare_cached(
            "INSERT INTO repo_imports
             (repo_name, file_path, language, module_specifier, specifier_trimmed,
              imported_names_json, local_names_json, alias, start_byte, end_byte)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        let mut name_stmt = tx.prepare_cached(
            "INSERT INTO repo_import_names (repo_name, bare_name, import_id)
             VALUES (?1, ?2, ?3)",
        )?;
        for imp in &snapshot.imports {
            imp_stmt.execute(params![
                &snapshot.repo_name,
                &imp.file_path,
                &imp.language,
                &imp.module_specifier,
                &imp.specifier_trimmed,
                &imp.imported_names_json,
                &imp.local_names_json,
                imp.alias.as_deref(),
                imp.start_byte as i64,
                imp.end_byte as i64,
            ])?;
            let import_id = tx.last_insert_rowid();
            for bare in &imp.bare_names {
                name_stmt.execute(params![&snapshot.repo_name, bare, import_id])?;
            }
        }
    }

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO reexports (repo_name, file_path, exported_name, bare_name)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for r in &snapshot.reexports {
            stmt.execute(params![
                &snapshot.repo_name,
                &r.file_path,
                &r.exported_name,
                &r.bare_name,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO metal_entry_points (repo_name, file_path, name, qualified_name)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for m in &snapshot.metal_entry_points {
            stmt.execute(params![
                &snapshot.repo_name,
                &m.file_path,
                &m.name,
                &m.qualified_name,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO entry_name_refs (repo_name, file_path, name, from_symbol)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for e in &snapshot.entry_name_refs {
            stmt.execute(params![
                &snapshot.repo_name,
                &e.file_path,
                &e.name,
                e.from_symbol.as_deref(),
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO symbol_refs
             (repo_name, file_path, language, is_call, name, bare_name, ref_kind, enclosing_symbol, start_byte, end_byte)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for s in &snapshot.symbol_refs {
            stmt.execute(params![
                &snapshot.repo_name,
                &s.file_path,
                &s.language,
                i64::from(s.is_call),
                &s.name,
                &s.bare_name,
                s.ref_kind,
                s.enclosing_symbol.as_deref(),
                s.start_byte as i64,
                s.end_byte as i64,
            ])?;
        }
    }

    let provided_json = serde_json::to_string(&snapshot.provided)
        .context("failed to serialize cached repo providers")?;
    tx.execute(
        "INSERT OR REPLACE INTO repo_providers (repo_name, provided_json)
         VALUES (?1, ?2)",
        params![&snapshot.repo_name, &provided_json],
    )?;

    tx.execute(
        "INSERT OR REPLACE INTO repo_stamps
         (repo_name, root_path, db_path, generation_id, pending_count, dynamic_import_count, synced_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            &snapshot.repo_name,
            &snapshot.stamp.root_path,
            &snapshot.stamp.db_path,
            i64::from(snapshot.stamp.generation_id),
            snapshot.stamp.pending_count as i64,
            snapshot.stamp.dynamic_import_count as i64,
            now_ms,
        ],
    )?;

    tx.commit()?;
    Ok(())
}

/// Build or incrementally refresh `.devmap/workspace_index.sqlite` beside `workspace.manifest_path()`.
///
/// Opens every admitted repository under [`Freshness::GenerationOnly`], compares each
/// repository's `(root_path, db_path, generation_id, pending_count)` against the cached stamp,
/// extracts only changed repositories in parallel, and commits each updated repository in an
/// atomic WAL transaction.
pub fn sync_workspace_index(workspace: &OpenedWorkspace) -> Result<WorkspaceSyncReport> {
    let manifest_path = workspace.manifest_path();
    ensure!(
        !manifest_path.as_os_str().is_empty(),
        "cannot sync workspace index for an in-memory registry with no manifest path"
    );
    let cache_path = workspace_index_path(manifest_path);
    let mut conn = open_read_write_cache(&cache_path)?;

    // Read existing stamps from the cache.
    let mut existing_stamps: BTreeMap<String, RepoStamp> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT repo_name, root_path, db_path, generation_id, pending_count, dynamic_import_count
             FROM repo_stamps",
        )?;
        let rows = stmt.query_map([], |row| {
            let repo_name: String = row.get(0)?;
            let root_path: String = row.get(1)?;
            let db_path: String = row.get(2)?;
            let generation_id: i64 = row.get(3)?;
            let pending_count: i64 = row.get(4)?;
            let dynamic_import_count: i64 = row.get(5)?;
            Ok((
                repo_name,
                RepoStamp {
                    root_path,
                    db_path,
                    generation_id: u32::try_from(generation_id).unwrap_or(0),
                    pending_count: usize::try_from(pending_count).unwrap_or(0),
                    dynamic_import_count: usize::try_from(dynamic_import_count).unwrap_or(0),
                },
            ))
        })?;
        for row in rows {
            let (name, stamp) = row?;
            existing_stamps.insert(name, stamp);
        }
    }

    let mut repos_degraded = Vec::new();
    let mut unchanged_repos = Vec::new();
    let mut to_refresh_indices: Vec<usize> = Vec::new();
    let mut active_names: BTreeSet<String> = BTreeSet::new();

    for (idx, entry) in workspace.entries.iter().enumerate() {
        let opened = match workspace.open_entry_with(entry, Freshness::GenerationOnly) {
            Ok(opened) => opened,
            Err(refused) => {
                repos_degraded.push(refused);
                continue;
            }
        };
        active_names.insert(opened.spec.name.clone());
        let root_str = opened.resolved_root.display().to_string();
        let db_str = opened.db_path.display().to_string();
        let is_unchanged = existing_stamps.get(&opened.spec.name).is_some_and(|stamp| {
            stamp.generation_id == opened.latest_generation
                && stamp.pending_count == opened.pending_count
                && stamp.root_path == root_str
                && stamp.db_path == db_str
        });
        if is_unchanged {
            unchanged_repos.push(opened.spec.name.clone());
        } else {
            to_refresh_indices.push(idx);
        }
    }

    // Remove cached rows for repositories no longer admitted or removed from the manifest.
    let stale_cached: Vec<String> = existing_stamps
        .keys()
        .filter(|name| !active_names.contains(*name))
        .cloned()
        .collect();
    if !stale_cached.is_empty() {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for name in &stale_cached {
            delete_repo_rows(&tx, name)?;
        }
        tx.commit()?;
    }

    // Extract changed repositories in parallel with bounded worker threads.
    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(MAX_SYNC_WORKERS)
        .min(to_refresh_indices.len().max(1));

    let next_job = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<std::result::Result<RepoSnapshot, FederatedDegradedRepo>>> =
        std::sync::Mutex::new(Vec::with_capacity(to_refresh_indices.len()));

    if !to_refresh_indices.is_empty() {
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let pos = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&entry_idx) = to_refresh_indices.get(pos) else {
                        break;
                    };
                    let entry = &workspace.entries[entry_idx];
                    let outcome = match workspace.open_entry_with(entry, Freshness::GenerationOnly)
                    {
                        Ok(opened) => match workspace.read_extractions(&opened) {
                            Ok(extractions) => {
                                let provided = crate::engine::workspace::provided_modules(
                                    &opened.resolved_root,
                                );
                                Ok(build_repo_snapshot(
                                    opened.spec.name.clone(),
                                    opened.resolved_root.display().to_string(),
                                    opened.db_path.display().to_string(),
                                    opened.latest_generation,
                                    opened.pending_count,
                                    provided,
                                    extractions,
                                ))
                            }
                            Err(unread) => {
                                let reason = match unread {
                                    crate::federate::ExtractionsUnread::Failed(err) => {
                                        format!("stored extractions could not be decoded: {err}")
                                    }
                                    crate::federate::ExtractionsUnread::Stopped(why) => {
                                        format!(
                                            "not examined: {why} while its extractions were being read"
                                        )
                                    }
                                };
                                Err(FederatedDegradedRepo {
                                    repo: opened.spec.name.clone(),
                                    root: opened.resolved_root.display().to_string(),
                                    db_path: opened.db_path.display().to_string(),
                                    degraded_reason: reason,
                                })
                            }
                        },
                        Err(refused) => Err(refused),
                    };
                    results
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(outcome);
                });
            }
        });
    }

    let mut synced_repos = Vec::new();
    let collected = results.into_inner().unwrap_or_else(|p| p.into_inner());
    for outcome in collected {
        match outcome {
            Ok(snapshot) => {
                write_repo_snapshot(&mut conn, &snapshot)?;
                synced_repos.push(snapshot.repo_name);
            }
            Err(degraded) => {
                repos_degraded.push(degraded);
            }
        }
    }

    // Ensure deterministic output order regardless of parallel completion order.
    synced_repos.sort();
    unchanged_repos.sort();
    repos_degraded.sort_by(|a, b| a.repo.cmp(&b.repo));

    // Confirm a clean read of the cache after writes.
    let _stamp_count: Option<i64> = conn
        .query_row("SELECT COUNT(*) FROM repo_stamps", [], |row| row.get(0))
        .optional()?;

    Ok(WorkspaceSyncReport {
        workspace_path: manifest_path.display().to_string(),
        cache_path: cache_path.display().to_string(),
        root_confinement: workspace.root_confinement.clone(),
        repos_total: workspace.repos_total(),
        repos_synced: synced_repos.len(),
        repos_unchanged: unchanged_repos.len(),
        repos_degraded,
        synced_repos,
        unchanged_repos,
    })
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::engine::link_candidates;
    use crate::engine::workspace::LIVE_PROVIDED_MODULES_CALLS;
    use crate::federate::{federate_impact_in, FederateOptions};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "devmap-ws-providers-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap_or(dir)
    }

    fn build_indexed_repo(root: &Path, files: &[(&str, &str)]) {
        std::fs::create_dir_all(root).unwrap();
        for (rel, body) in files {
            let full = root.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, body).unwrap();
        }
        let db_path = devmap_extract::paths::store_path(root);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db_path).unwrap();
        let extractions = devmap_extract::extract_tree(root).unwrap();
        let resolution = devmap_resolve::Resolver::new()
            .resolve_all(&extractions)
            .unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        store
            .save_generation_with_opts(
                &extractions,
                &resolution,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(root.display().to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    #[test]
    fn synced_workspace_uses_cached_providers_and_falls_back_on_schema_mismatch() {
        let base = scratch_dir("cached-providers");
        let provider = base.join("provider");
        let consumer = base.join("consumer");

        build_indexed_repo(
            &provider,
            &[
                ("go.mod", "module example.dev/provider\n\ngo 1.22\n"),
                (
                    "api.go",
                    "package provider\n\nfunc SharedFn() int { return 7 }\n",
                ),
                ("package.json", r#"{"name": "provider-pkg"}"#),
            ],
        );
        build_indexed_repo(
            &consumer,
            &[
                ("go.mod", "module example.dev/consumer\n\ngo 1.22\n"),
                (
                    "main.go",
                    "package main\n\nimport \"example.dev/provider\"\n\nfunc Run() int { return provider.SharedFn() }\n",
                ),
            ],
        );

        let manifest = base.join("workspace.json");
        let registry = serde_json::json!({
            "version": 1,
            "repos": [
                { "name": "provider", "root": provider.display().to_string() },
                { "name": "consumer", "root": consumer.display().to_string() },
            ]
        });
        std::fs::write(&manifest, serde_json::to_string_pretty(&registry).unwrap()).unwrap();

        let ws = OpenedWorkspace::from_manifest(
            &manifest,
            &FederateOptions {
                allow_external_roots: true,
                registry_owner: None,
            },
            Freshness::GenerationOnly,
        )
        .unwrap();
        let report = sync_workspace_index(&ws).unwrap();
        assert_eq!(report.repos_synced, 2);

        // Verify schema version is 2 and `repo_providers` is populated.
        let reader = WorkspaceIndexReader::open_read_only(&manifest).expect("open cache");
        let cached_provider = reader
            .repo_provided("provider")
            .expect("provider cached in repo_providers");
        assert!(cached_provider
            .declared
            .iter()
            .any(|d| d.prefix == "example.dev/provider"));
        assert!(cached_provider
            .declared
            .iter()
            .any(|d| d.prefix == "provider-pkg"));
        drop(reader);

        // Synced `workspace links` and `federate impact` must execute zero live
        // `provided_modules` calls for repositories with matching stamps.
        let before_links = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        let links = link_candidates(&ws).unwrap();
        let after_links = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        assert_eq!(
            after_links, before_links,
            "synced link_candidates must not run live provided_modules"
        );
        assert!(
            links
                .links
                .iter()
                .any(|l| l.from_repo == "consumer" && l.to_repo == "provider"),
            "expected consumer -> provider link: {:?}",
            links.links
        );

        let before_impact = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        let impact = federate_impact_in(&ws, "SharedFn", None, 100).unwrap();
        let after_impact = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        assert_eq!(
            after_impact, before_impact,
            "synced federate_impact_in must not run live provided_modules"
        );
        assert!(
            impact.hits.iter().any(|h| h.repo == "consumer"),
            "expected consumer impact hit: {:?}",
            impact.hits
        );

        // Downgrading `PRAGMA user_version` to 1 (schema mismatch) must
        // transparently fall back to live `provided_modules` without failing.
        let cache_path = workspace_index_path(&manifest);
        {
            let conn = Connection::open(&cache_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
        }
        assert!(WorkspaceIndexReader::open_read_only(&manifest).is_none());

        let before_fallback = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        let fallback_links = link_candidates(&ws).unwrap();
        let after_fallback = LIVE_PROVIDED_MODULES_CALLS.with(|c| c.get());
        assert!(
            after_fallback > before_fallback,
            "schema-mismatched cache must fall back to live provided_modules"
        );
        assert_eq!(fallback_links.links.len(), links.links.len());

        // Re-syncing cleanly rebuilds the v1 cache to v2.
        let rebuilt = sync_workspace_index(&ws).unwrap();
        assert_eq!(rebuilt.repos_synced, 2);
        assert!(WorkspaceIndexReader::open_read_only(&manifest).is_some());

        let _ = std::fs::remove_dir_all(&base);
    }
}
