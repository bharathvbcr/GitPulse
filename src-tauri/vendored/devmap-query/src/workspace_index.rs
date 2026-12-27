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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, ensure, Context, Result};
use devmap_extract::model::{
    is_receiver_slot, ExtractedCall, ExtractedImport, ExtractedReference, ReferenceKind, Span,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::federate::{
    importable, FederatedDefinition, FederatedDegradedRepo, Freshness, OpenedWorkspace,
    RootConfinement,
};

/// File name of the materialized workspace index cache, stored beside `workspace.json`.
pub const WORKSPACE_INDEX_FILENAME: &str = "workspace_index.sqlite";

/// Current SQLite `PRAGMA user_version` for `workspace_index.sqlite`.
pub const WORKSPACE_INDEX_SCHEMA_VERSION: i32 = 4;

/// Hard per-repository cap on materialized `intra_repo_call_edges` rows to prevent
/// unbounded cache growth on large monorepos.
pub const MAX_INTRA_REPO_CALL_EDGES_PER_REPO: usize = 50_000;

/// Key in `workspace_meta` storing the SHA-256 digest of all synced repository stamps.
const META_WORKSPACE_DIGEST_KEY: &str = "workspace_digest";

/// Key in `workspace_meta` storing the SHA-256 digest of the workspace-wide candidate
/// bare-name set used to filter `symbol_refs`.
const META_SYMBOL_REF_CANDIDATES_DIGEST_KEY: &str = "symbol_ref_candidates_digest";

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
/// Takes the rightmost non-empty segment after `::`, `.`, `/`, or `\`.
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
    if let Some(pos) = trimmed.rfind('\\') {
        let candidate = pos + 1;
        if candidate < trimmed.len() && candidate > best_start {
            best_start = candidate;
        }
    }
    &trimmed[best_start..]
}

/// Deterministic SHA-256 digest over a sorted set of `(repo_name, root_path, db_path, generation_id, pending_count)`
/// tuples so readers can verify that precomputed cross-repo tables match the exact live snapshot set.
pub(crate) fn compute_workspace_digest(stamps: &[(&str, &str, &str, u32, usize)]) -> String {
    let mut sorted: Vec<(&str, &str, &str, u32, usize)> = stamps.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));

    let mut hasher = Sha256::new();
    hasher.update((sorted.len() as u64).to_le_bytes());
    for (repo, root, db, gen_id, pending) in sorted {
        hasher.update((repo.len() as u64).to_le_bytes());
        hasher.update(repo.as_bytes());
        hasher.update((root.len() as u64).to_le_bytes());
        hasher.update(root.as_bytes());
        hasher.update((db.len() as u64).to_le_bytes());
        hasher.update(db.as_bytes());
        hasher.update(gen_id.to_le_bytes());
        hasher.update((pending as u64).to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn ref_kind_to_i64(kind: ReferenceKind) -> i64 {
    match kind {
        ReferenceKind::Call => 0,
        ReferenceKind::Constructor => 1,
        ReferenceKind::Type => 2,
        ReferenceKind::TypeQualifier => 3,
        ReferenceKind::Heritage => 4,
        ReferenceKind::HeritageInterface => 5,
        ReferenceKind::Decorator => 6,
        ReferenceKind::JsxTag => 7,
        ReferenceKind::Name => 8,
        ReferenceKind::Selector => 9,
        ReferenceKind::EntryName => 10,
    }
}

fn ref_kind_from_i64(code: i64) -> Option<ReferenceKind> {
    match code {
        0 => Some(ReferenceKind::Call),
        1 => Some(ReferenceKind::Constructor),
        2 => Some(ReferenceKind::Type),
        3 => Some(ReferenceKind::TypeQualifier),
        4 => Some(ReferenceKind::Heritage),
        5 => Some(ReferenceKind::HeritageInterface),
        6 => Some(ReferenceKind::Decorator),
        7 => Some(ReferenceKind::JsxTag),
        8 => Some(ReferenceKind::Name),
        9 => Some(ReferenceKind::Selector),
        10 => Some(ReferenceKind::EntryName),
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
    id INTEGER PRIMARY KEY,
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    exported_name TEXT NOT NULL,
    local_name TEXT,
    module_specifier TEXT NOT NULL,
    bare_name TEXT NOT NULL,
    local_bare_name TEXT
);
CREATE INDEX IF NOT EXISTS idx_reexports_repo_bare
    ON reexports(repo_name, bare_name);
CREATE INDEX IF NOT EXISTS idx_reexports_repo_lbare
    ON reexports(repo_name, local_bare_name);

CREATE TABLE IF NOT EXISTS repo_files (
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    PRIMARY KEY (repo_name, file_path)
);

CREATE TABLE IF NOT EXISTS resolved_provider_links (
    from_repo TEXT NOT NULL,
    from_file TEXT NOT NULL,
    module_specifier TEXT NOT NULL,
    to_repo TEXT NOT NULL,
    evidence TEXT NOT NULL,
    reach_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_resolved_provider_links_from_spec
    ON resolved_provider_links(from_repo, from_file, module_specifier);
CREATE INDEX IF NOT EXISTS idx_resolved_provider_links_to_repo
    ON resolved_provider_links(to_repo);

CREATE TABLE IF NOT EXISTS resolved_reexport_edges (
    reexport_id INTEGER NOT NULL,
    source_repo TEXT NOT NULL,
    source_file TEXT NOT NULL,
    barrel_repo TEXT NOT NULL,
    barrel_file TEXT NOT NULL,
    exported_name TEXT NOT NULL,
    local_name TEXT,
    module_specifier TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_resolved_reexport_edges_source
    ON resolved_reexport_edges(source_repo, source_file);

CREATE TABLE IF NOT EXISTS intra_repo_call_edges (
    repo_name TEXT NOT NULL,
    caller_symbol TEXT NOT NULL,
    callee_bare_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_intra_repo_call_edges_repo_callee
    ON intra_repo_call_edges(repo_name, callee_bare_name);

CREATE TABLE IF NOT EXISTS workspace_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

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

CREATE TABLE IF NOT EXISTS symbol_ref_repos (
    id INTEGER PRIMARY KEY,
    repo_name TEXT NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS symbol_ref_names (
    id INTEGER PRIMARY KEY,
    bare_name TEXT NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS symbol_ref_files (
    id INTEGER PRIMARY KEY,
    repo_id INTEGER NOT NULL,
    file_path TEXT NOT NULL,
    language TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_symbol_ref_files_repo
    ON symbol_ref_files(repo_id);

CREATE TABLE IF NOT EXISTS symbol_ref_enclosing (
    id INTEGER PRIMARY KEY,
    repo_id INTEGER NOT NULL,
    symbol TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_symbol_ref_enclosing_repo
    ON symbol_ref_enclosing(repo_id);

CREATE TABLE IF NOT EXISTS symbol_refs (
    repo_id INTEGER NOT NULL,
    bare_id INTEGER NOT NULL,
    file_id INTEGER NOT NULL,
    is_call INTEGER NOT NULL,
    raw_name TEXT,
    ref_kind INTEGER,
    enclosing_id INTEGER,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_symbol_refs_repo_bare
    ON symbol_refs(repo_id, bare_id);

CREATE TABLE IF NOT EXISTS repo_providers (
    repo_name TEXT PRIMARY KEY,
    provided_json TEXT NOT NULL
);
"#;

const DROP_ALL_SQL: &str = r#"
DROP TABLE IF EXISTS workspace_meta;
DROP TABLE IF EXISTS intra_repo_call_edges;
DROP TABLE IF EXISTS resolved_reexport_edges;
DROP TABLE IF EXISTS resolved_provider_links;
DROP TABLE IF EXISTS repo_files;
DROP TABLE IF EXISTS repo_providers;
DROP TABLE IF EXISTS symbol_refs;
DROP TABLE IF EXISTS symbol_ref_enclosing;
DROP TABLE IF EXISTS symbol_ref_files;
DROP TABLE IF EXISTS symbol_ref_names;
DROP TABLE IF EXISTS symbol_ref_repos;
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
        conn.execute_batch("VACUUM;")?;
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
    workspace_digest: Option<String>,
}

/// One precomputed re-export edge from `(source_repo, source_file)` to `(barrel_repo, barrel_file)`.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedReexportEdge {
    pub(crate) reexport_id: i64,
    pub(crate) barrel_repo: String,
    pub(crate) barrel_file: String,
    pub(crate) exported_name: String,
    pub(crate) local_name: Option<String>,
}

/// One precomputed cross-repo import -> provider binding.
#[derive(Debug, Clone)]
pub(crate) struct CachedProvision {
    pub(crate) repo: String,
    pub(crate) evidence: String,
    pub(crate) reach: crate::engine::workspace::Reach,
}

/// One materialized intra-repo caller -> callee edge.
#[derive(Debug, Clone)]
pub(crate) struct IntraRepoCallEdge {
    pub(crate) caller_symbol: String,
    pub(crate) callee_bare_name: String,
    pub(crate) file_path: String,
    pub(crate) start_byte: usize,
    pub(crate) end_byte: usize,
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

        let workspace_digest: Option<String> = conn
            .query_row(
                "SELECT value FROM workspace_meta WHERE key = ?1",
                params![META_WORKSPACE_DIGEST_KEY],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();

        Some(Self {
            conn,
            stamps,
            workspace_digest,
        })
    }

    /// Returns `true` when the stored workspace-level generation digest matches
    /// the exact set of admitted live repositories.
    pub(crate) fn workspace_digest_matches(
        &self,
        live_stamps: &[(&str, &str, &str, u32, usize)],
    ) -> bool {
        let Some(stored) = self.workspace_digest.as_deref() else {
            return false;
        };
        if live_stamps.len() != self.stamps.len() {
            return false;
        }
        compute_workspace_digest(live_stamps) == stored
    }

    /// Precomputed re-export edges whose target resolves to `(source_repo, source_file)`.
    pub(crate) fn resolved_reexport_edges_from(
        &self,
        source_repo: &str,
        source_file: &str,
    ) -> Result<Vec<ResolvedReexportEdge>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT reexport_id, barrel_repo, barrel_file, exported_name, local_name
             FROM resolved_reexport_edges
             WHERE source_repo = ?1 AND source_file = ?2",
        )?;
        let rows = stmt.query_map(params![source_repo, source_file], |row| {
            Ok(ResolvedReexportEdge {
                reexport_id: row.get(0)?,
                barrel_repo: row.get(1)?,
                barrel_file: row.get(2)?,
                exported_name: row.get(3)?,
                local_name: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Re-export declarations in `repo_name` relevant to `bare` (matching `bare_name`,
    /// `local_bare_name`, or wildcard `*`): returns `(reexport_id, exported_name, local_name)`.
    pub(crate) fn relevant_reexports(
        &self,
        repo_name: &str,
        bare: &str,
    ) -> Result<Vec<(i64, String, Option<String>)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, exported_name, local_name
             FROM reexports
             WHERE repo_name = ?1
               AND (bare_name = ?2 OR local_bare_name = ?2 OR exported_name = '*')",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// All re-export declarations cached for `repo_name` (used during query-time fallback closure).
    pub(crate) fn all_reexports_for_repo(
        &self,
        repo_name: &str,
    ) -> Result<Vec<crate::federate::ReexportDecl>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, exported_name, local_name, module_specifier
             FROM reexports
             WHERE repo_name = ?1",
        )?;
        let rows = stmt.query_map(params![repo_name], |row| {
            Ok(crate::federate::ReexportDecl {
                repo: repo_name.to_string(),
                file_path: row.get(0)?,
                exported_name: row.get(1)?,
                local_name: row.get(2)?,
                module_specifier: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// All indexed file paths cached for `repo_name`.
    pub(crate) fn repo_files_for_repo(&self, repo_name: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT file_path FROM repo_files WHERE repo_name = ?1")?;
        let rows = stmt.query_map(params![repo_name], |row| row.get(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Precomputed cross-repo provider bindings for `(from_repo, from_file, specifier)`.
    pub(crate) fn resolved_providers_of(
        &self,
        from_repo: &str,
        from_file: &str,
        specifier: &str,
    ) -> Result<Vec<CachedProvision>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT to_repo, evidence, reach_json
             FROM resolved_provider_links
             WHERE from_repo = ?1 AND from_file = ?2 AND module_specifier = ?3",
        )?;
        let rows = stmt.query_map(params![from_repo, from_file, specifier], |row| {
            let repo: String = row.get(0)?;
            let evidence: String = row.get(1)?;
            let reach_json: String = row.get(2)?;
            Ok((repo, evidence, reach_json))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (repo, evidence, reach_json) = row?;
            if let Ok(reach) = serde_json::from_str(&reach_json) {
                out.push(CachedProvision {
                    repo,
                    evidence,
                    reach,
                });
            }
        }
        Ok(out)
    }

    /// Materialized intra-repo callers of `callee_bare_name` within `repo_name`.
    pub(crate) fn intra_repo_callers(
        &self,
        repo_name: &str,
        callee_bare_name: &str,
    ) -> Result<Vec<IntraRepoCallEdge>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT caller_symbol, callee_bare_name, file_path, start_byte, end_byte
             FROM intra_repo_call_edges
             WHERE repo_name = ?1 AND callee_bare_name = ?2",
        )?;
        let rows = stmt.query_map(params![repo_name, callee_bare_name], |row| {
            let start_byte: i64 = row.get(3)?;
            let end_byte: i64 = row.get(4)?;
            Ok(IntraRepoCallEdge {
                caller_symbol: row.get(0)?,
                callee_bare_name: row.get(1)?,
                file_path: row.get(2)?,
                start_byte: usize::try_from(start_byte).unwrap_or(0),
                end_byte: usize::try_from(end_byte).unwrap_or(0),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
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
               AND (specifier_trimmed = ?2
                    OR (specifier_trimmed >= ?3 AND specifier_trimmed < ?4)
                    OR (specifier_trimmed >= ?5 AND specifier_trimmed < ?6))",
        )?;

        for prefix in &filter.module_prefixes {
            if prefix.is_empty() {
                continue;
            }
            // ASCII '.' is 0x2E, '/' is 0x2F, '0' is 0x30.
            // `[prefix + ".", prefix + "0")` covers both `prefix.*` and `prefix/*`.
            // ASCII '\' is 0x5C, ']' is 0x5D, covering PHP `prefix\*`.
            let lo = format!("{prefix}.");
            let hi = format!("{prefix}0");
            let lo_bs = format!("{prefix}\\");
            let hi_bs = format!("{prefix}]");
            let rows = mod_stmt.query_map(
                params![repo_name, prefix, lo, hi, lo_bs, hi_bs],
                decode_import_row,
            )?;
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
            "SELECT f.file_path, f.language, s.is_call, COALESCE(s.raw_name, n.bare_name),
                    s.ref_kind, e.symbol, s.start_byte, s.end_byte
             FROM symbol_ref_repos r
             JOIN symbol_ref_names n ON n.bare_name = ?2
             JOIN symbol_refs s ON s.repo_id = r.id AND s.bare_id = n.id
             JOIN symbol_ref_files f ON f.id = s.file_id
             LEFT JOIN symbol_ref_enclosing e ON e.id = s.enclosing_id
             WHERE r.repo_name = ?1",
        )?;
        let rows = stmt.query_map(params![repo_name, bare], |row| {
            let file_path: String = row.get(0)?;
            let language: String = row.get(1)?;
            let is_call: i64 = row.get(2)?;
            let name: String = row.get(3)?;
            let ref_kind: Option<i64> = row.get(4)?;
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
                        receiver_kind: None,
                        receiver_dom_type: None,
                        span,
                    },
                });
            } else if let Some(kind) = ref_kind.and_then(ref_kind_from_i64) {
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

fn delete_repo_symbol_refs(tx: &rusqlite::Transaction<'_>, repo_name: &str) -> Result<()> {
    let repo_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM symbol_ref_repos WHERE repo_name = ?1",
            params![repo_name],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = repo_id {
        tx.execute("DELETE FROM symbol_refs WHERE repo_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM symbol_ref_files WHERE repo_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM symbol_ref_enclosing WHERE repo_id = ?1",
            params![id],
        )?;
    }
    Ok(())
}

fn delete_repo_rows(tx: &rusqlite::Transaction<'_>, repo_name: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM intra_repo_call_edges WHERE repo_name = ?1",
        params![repo_name],
    )?;
    tx.execute(
        "DELETE FROM repo_files WHERE repo_name = ?1",
        params![repo_name],
    )?;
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
    delete_repo_symbol_refs(tx, repo_name)?;
    tx.execute(
        "DELETE FROM repo_stamps WHERE repo_name = ?1",
        params![repo_name],
    )?;
    Ok(())
}

fn unread_to_degraded(
    opened: &crate::federate::OpenedRepo,
    unread: crate::federate::ExtractionsUnread,
) -> FederatedDegradedRepo {
    let reason = match unread {
        crate::federate::ExtractionsUnread::Failed(err) => {
            format!("stored extractions could not be decoded: {err}")
        }
        crate::federate::ExtractionsUnread::Stopped(why) => {
            format!("not examined: {why} while its extractions were being read")
        }
    };
    FederatedDegradedRepo {
        repo: opened.spec.name.clone(),
        root: opened.resolved_root.display().to_string(),
        db_path: opened.db_path.display().to_string(),
        degraded_reason: reason,
    }
}

/// Stage 1 of streaming workspace sync for a single repository: streams extractions
/// one file at a time via `visit_extractions` and writes definitions, re-exports,
/// imports, files, metal entry points, entry-name refs, bounded intra-repo call
/// edges, and provider metadata directly into SQLite in one atomic transaction.
///
/// Leaves `symbol_refs` and `repo_stamps` for Stage 2 so an interrupted sync never
/// marks a repository as fully synced before its filtered `symbol_refs` are written.
fn sync_repo_stage1(
    conn: &mut Connection,
    workspace: &OpenedWorkspace,
    entry: &crate::federate::WorkspaceEntry,
) -> Result<std::result::Result<(String, RepoStamp), FederatedDegradedRepo>> {
    let opened = match workspace.open_entry_with(entry, Freshness::GenerationOnly) {
        Ok(opened) => opened,
        Err(refused) => return Ok(Err(refused)),
    };
    let repo_name = opened.spec.name.clone();
    let root_path = opened.resolved_root.display().to_string();
    let db_path = opened.db_path.display().to_string();
    let provided = crate::engine::workspace::provided_modules(&opened.resolved_root);
    let provided_json =
        serde_json::to_string(&provided).context("failed to serialize cached repo providers")?;

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    delete_repo_rows(&tx, &repo_name)?;

    let mut seen_call_edges: HashSet<(String, String, String)> = HashSet::new();
    let mut intra_repo_call_edges_count = 0usize;
    let mut dynamic_import_count = 0usize;
    let mut write_err: Option<anyhow::Error> = None;

    let visited = {
        let mut def_stmt = tx.prepare_cached(
            "INSERT INTO exported_definitions
             (repo_name, file_path, symbol_name, bare_name, qualified_name, qualified_bare_name, kind, is_exported)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        let mut imp_stmt = tx.prepare_cached(
            "INSERT INTO repo_imports
             (repo_name, file_path, language, module_specifier, specifier_trimmed,
              imported_names_json, local_names_json, alias, start_byte, end_byte)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        let mut imp_name_stmt = tx.prepare_cached(
            "INSERT INTO repo_import_names (repo_name, bare_name, import_id)
             VALUES (?1, ?2, ?3)",
        )?;
        let mut file_stmt = tx.prepare_cached(
            "INSERT OR IGNORE INTO repo_files (repo_name, file_path)
             VALUES (?1, ?2)",
        )?;
        let mut reexp_stmt = tx.prepare_cached(
            "INSERT INTO reexports
             (repo_name, file_path, exported_name, local_name, module_specifier, bare_name, local_bare_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut edge_stmt = tx.prepare_cached(
            "INSERT INTO intra_repo_call_edges
             (repo_name, caller_symbol, callee_bare_name, file_path, start_byte, end_byte)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut metal_stmt = tx.prepare_cached(
            "INSERT INTO metal_entry_points (repo_name, file_path, name, qualified_name)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut entry_ref_stmt = tx.prepare_cached(
            "INSERT INTO entry_name_refs (repo_name, file_path, name, from_symbol)
             VALUES (?1, ?2, ?3, ?4)",
        )?;

        std::thread::scope(|scope| {
            let (tx_chan, rx_chan) = std::sync::mpsc::sync_channel::<
                devmap_extract::model::Extraction,
            >(STREAM_CHANNEL_CAPACITY);
            let opened_ref = &opened;
            let producer = scope.spawn(move || {
                let res = workspace.visit_extractions(opened_ref, |ext| {
                    let _ = tx_chan.send(ext);
                });
                drop(tx_chan);
                res
            });

            for ext in rx_chan {
                if write_err.is_some() {
                    continue;
                }
                let step = (|| -> Result<()> {
                    file_stmt.execute(params![&repo_name, &ext.file_path])?;

                    // 1. Exported / importable definitions and re-exports.
                    let mut seen_def_names: BTreeSet<&str> = BTreeSet::new();
                    for sym in &ext.symbols {
                        if importable(&ext, sym) {
                            seen_def_names.insert(sym.name.as_str());
                            let bare = index_bare_key(&sym.name);
                            let qbare = index_bare_key(&sym.qualified_name);
                            def_stmt.execute(params![
                                &repo_name,
                                &ext.file_path,
                                &sym.name,
                                bare,
                                &sym.qualified_name,
                                qbare,
                                sym.kind.as_str(),
                                i64::from(sym.is_exported),
                            ])?;
                        }
                    }
                    for exp in &ext.exports {
                        if !seen_def_names.contains(exp.exported_name.as_str()) {
                            seen_def_names.insert(exp.exported_name.as_str());
                            let qualified = format!("{}::{}", ext.file_path, exp.exported_name);
                            let bare = index_bare_key(&exp.exported_name);
                            def_stmt.execute(params![
                                &repo_name,
                                &ext.file_path,
                                &exp.exported_name,
                                bare,
                                &qualified,
                                bare,
                                "Export",
                                1i64,
                            ])?;
                        }
                        if let Some(specifier) = &exp.module_specifier {
                            let local_bare_name = exp
                                .local_name
                                .as_deref()
                                .map(index_bare_key)
                                .filter(|s| !s.is_empty());
                            let bare = index_bare_key(&exp.exported_name);
                            reexp_stmt.execute(params![
                                &repo_name,
                                &ext.file_path,
                                &exp.exported_name,
                                exp.local_name.as_deref(),
                                specifier,
                                bare,
                                local_bare_name,
                            ])?;
                        }
                    }

                    // 2. Metal entry points.
                    for sym in ext.metal_entry_points() {
                        metal_stmt.execute(params![
                            &repo_name,
                            &ext.file_path,
                            &sym.name,
                            &sym.qualified_name,
                        ])?;
                    }

                    // 3. Imports.
                    for imp in &ext.imports {
                        if imp.path_load.is_some() {
                            dynamic_import_count += 1;
                            continue;
                        }
                        let spec_trimmed = imp.module_specifier.trim();
                        let imported_names_json = serde_json::to_string(&imp.imported_names)
                            .unwrap_or_else(|_| "[]".to_string());
                        let local_names_json = serde_json::to_string(&imp.local_names)
                            .unwrap_or_else(|_| "[]".to_string());
                        imp_stmt.execute(params![
                            &repo_name,
                            &ext.file_path,
                            &ext.language,
                            &imp.module_specifier,
                            spec_trimmed,
                            &imported_names_json,
                            &local_names_json,
                            imp.alias.as_deref(),
                            imp.span.start_byte as i64,
                            imp.span.end_byte as i64,
                        ])?;
                        let import_id = tx.last_insert_rowid();
                        let mut bare_set: BTreeSet<&str> = BTreeSet::new();
                        for n in &imp.imported_names {
                            let k = index_bare_key(n);
                            if !k.is_empty() {
                                bare_set.insert(k);
                            }
                        }
                        let spec_bare = index_bare_key(spec_trimmed);
                        if !spec_bare.is_empty() {
                            bare_set.insert(spec_bare);
                        }
                        for bare in bare_set {
                            imp_name_stmt.execute(params![&repo_name, bare, import_id])?;
                        }
                    }

                    // 4. Bounded intra-repo caller -> callee adjacency.
                    if intra_repo_call_edges_count < MAX_INTRA_REPO_CALL_EDGES_PER_REPO {
                        for call in &ext.calls {
                            if intra_repo_call_edges_count >= MAX_INTRA_REPO_CALL_EDGES_PER_REPO {
                                break;
                            }
                            let bare = index_bare_key(&call.callee_name);
                            if bare.is_empty() {
                                continue;
                            }
                            if let Some(caller) = call
                                .caller_symbol
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                if seen_call_edges.insert((
                                    caller.to_string(),
                                    bare.to_string(),
                                    ext.file_path.clone(),
                                )) {
                                    intra_repo_call_edges_count += 1;
                                    edge_stmt.execute(params![
                                        &repo_name,
                                        caller,
                                        bare,
                                        &ext.file_path,
                                        call.span.start_byte as i64,
                                        call.span.end_byte as i64,
                                    ])?;
                                }
                            }
                        }
                    }

                    // 5. EntryName references (for Metal entry points).
                    for reference in &ext.references {
                        if reference.kind == ReferenceKind::EntryName {
                            let from_symbol = reference.enclosing_symbol.clone().or_else(|| {
                                reference
                                    .assigned_to
                                    .as_ref()
                                    .map(|binding| format!("{}::{binding}", ext.file_path))
                            });
                            entry_ref_stmt.execute(params![
                                &repo_name,
                                &ext.file_path,
                                &reference.name,
                                from_symbol.as_deref(),
                            ])?;
                        }
                    }

                    Ok(())
                })();
                if let Err(err) = step {
                    write_err = Some(err);
                }
            }

            producer.join().expect("stage1 producer thread panicked")
        })
    };

    if let Some(err) = write_err {
        return Err(err);
    }
    if let Err(unread) = visited {
        return Ok(Err(unread_to_degraded(&opened, unread)));
    }

    tx.execute(
        "INSERT OR REPLACE INTO repo_providers (repo_name, provided_json)
         VALUES (?1, ?2)",
        params![&repo_name, &provided_json],
    )?;

    tx.commit()?;
    Ok(Ok((
        repo_name,
        RepoStamp {
            root_path,
            db_path,
            generation_id: opened.latest_generation,
            pending_count: opened.pending_count,
            dynamic_import_count,
        },
    )))
}

/// Workspace-wide candidate bare-name index used to filter `symbol_refs` per repository.
///
/// For a repository `R`, a workspace-wide exported bare name is needed in `R`'s
/// `symbol_refs` only if at least one *other* repository `R' != R` exports it (or it
/// appears in any workspace re-export). When `R` is the sole defining repository of a
/// symbol, `federate_impact_in` either skips `R` in Step 2 (`source_repo` is `None` or
/// `Some(R)`) or finds zero `defining_repos` (`source_repo` is `Some(R')`) and falls
/// back to a live scan.
struct WorkspaceCandidates {
    /// Bare names that appear in `reexports` anywhere in the workspace, or in
    /// `exported_definitions` of 2+ repositories (needed in every repository).
    multi_repo_or_reexport: HashSet<String>,
    /// Bare names exported by exactly one repository: maps `bare_name -> sole_definer_repo`.
    /// Needed in every repository `R != sole_definer_repo`.
    sole_definer: HashMap<String, String>,
}

impl WorkspaceCandidates {
    fn contains_for_repo(&self, repo_name: &str, bare: &str) -> bool {
        if self.multi_repo_or_reexport.contains(bare) {
            return true;
        }
        self.sole_definer
            .get(bare)
            .is_some_and(|only_repo| only_repo != repo_name)
    }
}

/// Collect the workspace-wide candidate bare-name set from `exported_definitions`
/// and `reexports`, along with a deterministic SHA-256 digest of the sorted set.
fn load_workspace_symbol_ref_candidates(
    conn: &Connection,
) -> Result<(WorkspaceCandidates, String)> {
    let mut multi_repo_or_reexport: HashSet<String> = HashSet::new();
    let mut sole_definer: HashMap<String, String> = HashMap::new();
    let mut digest_entries: Vec<(String, String)> = Vec::new();

    // 1. All re-export bare / local_bare names across the workspace.
    {
        let mut stmt = conn.prepare(
            "SELECT bare_name FROM reexports WHERE bare_name != '' AND bare_name != '*'
             UNION
             SELECT local_bare_name FROM reexports
              WHERE local_bare_name IS NOT NULL AND local_bare_name != '' AND local_bare_name != '*'",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            let name = row?;
            digest_entries.push((name.clone(), "*".to_string()));
            multi_repo_or_reexport.insert(name);
        }
    }

    // 2. All exported_definitions bare / qualified_bare names grouped by defining repo count.
    {
        let mut stmt = conn.prepare(
            "SELECT bare_name, COUNT(DISTINCT repo_name) AS repo_cnt, MIN(repo_name) AS only_repo
             FROM (
                 SELECT bare_name, repo_name FROM exported_definitions WHERE bare_name != ''
                 UNION
                 SELECT qualified_bare_name AS bare_name, repo_name FROM exported_definitions
                  WHERE qualified_bare_name != ''
             )
             GROUP BY bare_name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (name, repo_cnt, only_repo) = row?;
            if multi_repo_or_reexport.contains(&name) {
                continue;
            }
            if repo_cnt >= 2 {
                digest_entries.push((name.clone(), "*".to_string()));
                multi_repo_or_reexport.insert(name);
            } else {
                digest_entries.push((name.clone(), only_repo.clone()));
                sole_definer.insert(name, only_repo);
            }
        }
    }

    digest_entries.sort();
    let mut hasher = Sha256::new();
    hasher.update((digest_entries.len() as u64).to_le_bytes());
    for (name, scope) in &digest_entries {
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((scope.len() as u64).to_le_bytes());
        hasher.update(scope.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }

    Ok((
        WorkspaceCandidates {
            multi_repo_or_reexport,
            sole_definer,
        },
        hex,
    ))
}

/// Bounded streaming channel capacity for overlapping extraction decoding with SQLite writes.
const STREAM_CHANNEL_CAPACITY: usize = 64;

/// Stage 2 of streaming workspace sync for a single repository: streams extractions
/// one file at a time via `visit_extractions` (pipelined through a bounded channel)
/// and inserts only `symbol_refs` whose bare name belongs to either the workspace-wide
/// cross-repo candidate set or the same file's non-dynamic imported names / local aliases.
///
/// Uses interned integer IDs for `(repo_id, bare_id, file_id, enclosing_id)` and omits
/// redundant `raw_name` when `name == bare_name` to keep `workspace_index.sqlite` compact.
///
/// When `stamp_to_commit` is `Some`, also writes `repo_stamps` in the same atomic
/// SQLite transaction.
fn sync_repo_stage2_symbol_refs(
    conn: &mut Connection,
    workspace: &OpenedWorkspace,
    entry: &crate::federate::WorkspaceEntry,
    workspace_candidates: &WorkspaceCandidates,
    bare_id_cache: &mut HashMap<String, i64>,
    stamp_to_commit: Option<&RepoStamp>,
) -> Result<std::result::Result<(), FederatedDegradedRepo>> {
    let opened = match workspace.open_entry_with(entry, Freshness::GenerationOnly) {
        Ok(opened) => opened,
        Err(refused) => return Ok(Err(refused)),
    };
    let repo_name = opened.spec.name.clone();

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    delete_repo_symbol_refs(&tx, &repo_name)?;

    tx.execute(
        "INSERT OR IGNORE INTO symbol_ref_repos (repo_name) VALUES (?1)",
        params![&repo_name],
    )?;
    let repo_id: i64 = tx.query_row(
        "SELECT id FROM symbol_ref_repos WHERE repo_name = ?1",
        params![&repo_name],
        |row| row.get(0),
    )?;

    let mut enclosing_id_cache: HashMap<String, i64> = HashMap::new();
    let mut write_err: Option<anyhow::Error> = None;

    let visited = {
        let mut bare_ins_stmt =
            tx.prepare_cached("INSERT OR IGNORE INTO symbol_ref_names (bare_name) VALUES (?1)")?;
        let mut bare_sel_stmt =
            tx.prepare_cached("SELECT id FROM symbol_ref_names WHERE bare_name = ?1")?;
        let mut file_ins_stmt = tx.prepare_cached(
            "INSERT INTO symbol_ref_files (repo_id, file_path, language) VALUES (?1, ?2, ?3)",
        )?;
        let mut enc_ins_stmt = tx
            .prepare_cached("INSERT INTO symbol_ref_enclosing (repo_id, symbol) VALUES (?1, ?2)")?;
        let mut ref_stmt = tx.prepare_cached(
            "INSERT INTO symbol_refs
             (repo_id, bare_id, file_id, is_call, raw_name, ref_kind, enclosing_id, start_byte, end_byte)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;

        std::thread::scope(|scope| {
            let (tx_chan, rx_chan) = std::sync::mpsc::sync_channel::<
                devmap_extract::model::Extraction,
            >(STREAM_CHANNEL_CAPACITY);
            let opened_ref = &opened;
            let producer = scope.spawn(move || {
                let res = workspace.visit_extractions(opened_ref, |ext| {
                    let _ = tx_chan.send(ext);
                });
                drop(tx_chan);
                res
            });

            for ext in rx_chan {
                if write_err.is_some() {
                    continue;
                }
                let step = (|| -> Result<()> {
                    // Collect same-file non-dynamic imported names and local aliases.
                    let mut file_local_candidates: HashSet<&str> = HashSet::new();
                    for imp in &ext.imports {
                        if imp.path_load.is_some() {
                            continue;
                        }
                        for name in imp
                            .imported_names
                            .iter()
                            .chain(imp.local_names.iter())
                            .map(String::as_str)
                            .chain(imp.alias.as_deref())
                        {
                            let k = index_bare_key(name);
                            if !k.is_empty() && k != "*" {
                                file_local_candidates.insert(k);
                            }
                        }
                    }

                    let mut file_id_opt: Option<i64> = None;

                    for call in &ext.calls {
                        let bare = index_bare_key(&call.callee_name);
                        if bare.is_empty()
                            || (!workspace_candidates.contains_for_repo(&repo_name, bare)
                                && !file_local_candidates.contains(bare))
                        {
                            continue;
                        }
                        let file_id = match file_id_opt {
                            Some(id) => id,
                            None => {
                                file_ins_stmt.execute(params![
                                    repo_id,
                                    &ext.file_path,
                                    &ext.language
                                ])?;
                                let id = tx.last_insert_rowid();
                                file_id_opt = Some(id);
                                id
                            }
                        };
                        let bare_id = if let Some(&id) = bare_id_cache.get(bare) {
                            id
                        } else {
                            bare_ins_stmt.execute(params![bare])?;
                            let id: i64 = bare_sel_stmt.query_row(params![bare], |r| r.get(0))?;
                            bare_id_cache.insert(bare.to_string(), id);
                            id
                        };
                        let enclosing_id = match call.caller_symbol.as_deref() {
                            Some(sym) => {
                                if let Some(&id) = enclosing_id_cache.get(sym) {
                                    Some(id)
                                } else {
                                    enc_ins_stmt.execute(params![repo_id, sym])?;
                                    let id = tx.last_insert_rowid();
                                    enclosing_id_cache.insert(sym.to_string(), id);
                                    Some(id)
                                }
                            }
                            None => None,
                        };
                        let raw_name = (call.callee_name.as_str() != bare)
                            .then_some(call.callee_name.as_str());
                        ref_stmt.execute(params![
                            repo_id,
                            bare_id,
                            file_id,
                            1i64,
                            raw_name,
                            Option::<i64>::None,
                            enclosing_id,
                            call.span.start_byte as i64,
                            call.span.end_byte as i64,
                        ])?;
                    }

                    for reference in &ext.references {
                        if is_receiver_slot(reference) {
                            continue;
                        }
                        let bare = index_bare_key(&reference.name);
                        if bare.is_empty()
                            || (!workspace_candidates.contains_for_repo(&repo_name, bare)
                                && !file_local_candidates.contains(bare))
                        {
                            continue;
                        }
                        let file_id = match file_id_opt {
                            Some(id) => id,
                            None => {
                                file_ins_stmt.execute(params![
                                    repo_id,
                                    &ext.file_path,
                                    &ext.language
                                ])?;
                                let id = tx.last_insert_rowid();
                                file_id_opt = Some(id);
                                id
                            }
                        };
                        let bare_id = if let Some(&id) = bare_id_cache.get(bare) {
                            id
                        } else {
                            bare_ins_stmt.execute(params![bare])?;
                            let id: i64 = bare_sel_stmt.query_row(params![bare], |r| r.get(0))?;
                            bare_id_cache.insert(bare.to_string(), id);
                            id
                        };
                        let enclosing_id = match reference.enclosing_symbol.as_deref() {
                            Some(sym) => {
                                if let Some(&id) = enclosing_id_cache.get(sym) {
                                    Some(id)
                                } else {
                                    enc_ins_stmt.execute(params![repo_id, sym])?;
                                    let id = tx.last_insert_rowid();
                                    enclosing_id_cache.insert(sym.to_string(), id);
                                    Some(id)
                                }
                            }
                            None => None,
                        };
                        let raw_name =
                            (reference.name.as_str() != bare).then_some(reference.name.as_str());
                        ref_stmt.execute(params![
                            repo_id,
                            bare_id,
                            file_id,
                            0i64,
                            raw_name,
                            Some(ref_kind_to_i64(reference.kind)),
                            enclosing_id,
                            reference.span.start_byte as i64,
                            reference.span.end_byte as i64,
                        ])?;
                    }

                    Ok(())
                })();
                if let Err(err) = step {
                    write_err = Some(err);
                }
            }

            producer.join().expect("stage2 producer thread panicked")
        })
    };

    if let Some(err) = write_err {
        return Err(err);
    }
    if let Err(unread) = visited {
        return Ok(Err(unread_to_degraded(&opened, unread)));
    }

    if let Some(stamp) = stamp_to_commit {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        tx.execute(
            "INSERT OR REPLACE INTO repo_stamps
             (repo_name, root_path, db_path, generation_id, pending_count, dynamic_import_count, synced_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &repo_name,
                &stamp.root_path,
                &stamp.db_path,
                i64::from(stamp.generation_id),
                stamp.pending_count as i64,
                stamp.dynamic_import_count as i64,
                now_ms,
            ],
        )?;
    }

    tx.commit()?;
    Ok(Ok(()))
}

/// Build or incrementally refresh `.devmap/workspace_index.sqlite` beside `workspace.manifest_path()`.
///
/// Runs a two-stage streaming pass:
/// 1. Stage 1 streams each changed repository one extraction at a time via
///    `visit_extractions` into SQLite (`exported_definitions`, `reexports`,
///    `repo_imports`, `repo_import_names`, `repo_files`, `metal_entry_points`,
///    `entry_name_refs`, `intra_repo_call_edges`, and `repo_providers`), releasing
///    each repository's memory immediately.
/// 2. Stage 2 collects the workspace-wide candidate bare-name set from
///    `exported_definitions` and `reexports`, then streams `symbol_refs` filtered
///    to workspace candidates plus same-file non-dynamic imported names/aliases,
///    committing `symbol_refs` and `repo_stamps` atomically per repository.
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
    let mut unchanged_indices: Vec<usize> = Vec::new();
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
            unchanged_indices.push(idx);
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

    // Stage 1: Stream changed repositories one by one into SQLite without
    // materializing full `Vec<Extraction>` or buffering `RepoSnapshot` structs.
    let mut stage1_pending: Vec<(usize, String, RepoStamp)> = Vec::new();
    for entry_idx in to_refresh_indices {
        let entry = &workspace.entries[entry_idx];
        match sync_repo_stage1(&mut conn, workspace, entry)? {
            Ok((repo_name, stamp)) => {
                stage1_pending.push((entry_idx, repo_name, stamp));
            }
            Err(degraded) => {
                repos_degraded.push(degraded);
            }
        }
    }

    // Stage 2: Load workspace-wide candidate bare names and populate filtered `symbol_refs`.
    let previous_candidates_digest: Option<String> = conn
        .query_row(
            "SELECT value FROM workspace_meta WHERE key = ?1",
            params![META_SYMBOL_REF_CANDIDATES_DIGEST_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let (workspace_candidates, candidates_digest) = load_workspace_symbol_ref_candidates(&conn)?;
    let candidates_changed =
        previous_candidates_digest.as_deref() != Some(candidates_digest.as_str());

    let mut synced_repos = Vec::new();
    let mut all_stage2_ok = true;
    let mut bare_id_cache: HashMap<String, i64> = HashMap::new();
    if !stage1_pending.is_empty() || candidates_changed {
        let mut stmt = conn.prepare("SELECT id, bare_name FROM symbol_ref_names")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, name) = row?;
            bare_id_cache.insert(name, id);
        }
    }

    for (entry_idx, repo_name, stamp) in stage1_pending {
        let entry = &workspace.entries[entry_idx];
        match sync_repo_stage2_symbol_refs(
            &mut conn,
            workspace,
            entry,
            &workspace_candidates,
            &mut bare_id_cache,
            Some(&stamp),
        )? {
            Ok(()) => {
                synced_repos.push(repo_name);
            }
            Err(degraded) => {
                all_stage2_ok = false;
                repos_degraded.push(degraded);
            }
        }
    }

    // If the workspace-wide candidate set changed (e.g. a refreshed repo added or
    // removed an export), also refresh filtered `symbol_refs` for unchanged repos
    // so pre-existing namesake calls/refs stay in exact parity with live scans.
    if candidates_changed {
        for entry_idx in unchanged_indices {
            let entry = &workspace.entries[entry_idx];
            match sync_repo_stage2_symbol_refs(
                &mut conn,
                workspace,
                entry,
                &workspace_candidates,
                &mut bare_id_cache,
                None,
            )? {
                Ok(()) => {}
                Err(degraded) => {
                    all_stage2_ok = false;
                    repos_degraded.push(degraded);
                }
            }
        }
    }
    drop(bare_id_cache);
    drop(workspace_candidates);

    // Ensure deterministic output order regardless of completion order.
    synced_repos.sort();
    unchanged_repos.sort();
    repos_degraded.sort_by(|a, b| a.repo.cmp(&b.repo));

    // Workspace-level post-pass: compute normalized cross-repo provider bindings,
    // resolved re-export edges, and workspace generation digest in one atomic
    // SQLite WAL transaction whenever any repository changed or the digest is stale.
    rebuild_workspace_cross_repo_tables(
        &mut conn,
        !synced_repos.is_empty() || !stale_cached.is_empty() || candidates_changed,
        all_stage2_ok.then_some(candidates_digest.as_str()),
    )?;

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

/// Workspace-level post-pass that precomputes `resolved_provider_links`,
/// `resolved_reexport_edges`, and `workspace_meta('workspace_digest')` across all
/// synced repositories and commits them in one atomic SQLite WAL transaction.
fn rebuild_workspace_cross_repo_tables(
    conn: &mut Connection,
    force: bool,
    candidates_digest: Option<&str>,
) -> Result<()> {
    // 1. Load all current stamps from `repo_stamps`.
    let mut stamps: Vec<(String, RepoStamp)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT repo_name, root_path, db_path, generation_id, pending_count, dynamic_import_count
             FROM repo_stamps
             ORDER BY repo_name",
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
            stamps.push(row?);
        }
    }

    let digest_inputs: Vec<(&str, &str, &str, u32, usize)> = stamps
        .iter()
        .map(|(name, s)| {
            (
                name.as_str(),
                s.root_path.as_str(),
                s.db_path.as_str(),
                s.generation_id,
                s.pending_count,
            )
        })
        .collect();
    let expected_digest = compute_workspace_digest(&digest_inputs);

    if !force {
        let current_digest: Option<String> = conn
            .query_row(
                "SELECT value FROM workspace_meta WHERE key = ?1",
                params![META_WORKSPACE_DIGEST_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if current_digest.as_deref() == Some(expected_digest.as_str()) {
            return Ok(());
        }
    }

    // 2. Load cached `Provided` declarations for all synced repos and build `ImportProviders`.
    let mut provided_map: BTreeMap<String, crate::engine::workspace::Provided> = BTreeMap::new();
    {
        let mut stmt = conn.prepare("SELECT repo_name, provided_json FROM repo_providers")?;
        let rows = stmt.query_map([], |row| {
            let repo: String = row.get(0)?;
            let json: String = row.get(1)?;
            Ok((repo, json))
        })?;
        for row in rows {
            let (repo, json) = row?;
            if let Ok(provided) = serde_json::from_str(&json) {
                provided_map.insert(repo, provided);
            }
        }
    }
    let cached_provided_refs: BTreeMap<&str, crate::engine::workspace::Provided> = provided_map
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let repo_roots: Vec<(&str, PathBuf)> = stamps
        .iter()
        .map(|(name, s)| (name.as_str(), PathBuf::from(&s.root_path)))
        .collect();
    let providers = crate::engine::ImportProviders::collect_with_cache(
        repo_roots.iter().map(|(n, r)| (*n, r.as_path())),
        &cached_provided_refs,
    );

    // 3. Load all indexed file paths (`repo_files`).
    let mut repo_files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare("SELECT repo_name, file_path FROM repo_files")?;
        let rows = stmt.query_map([], |row| {
            let repo: String = row.get(0)?;
            let path: String = row.get(1)?;
            Ok((repo, path))
        })?;
        for row in rows {
            let (repo, path) = row?;
            repo_files.entry(repo).or_default().insert(path);
        }
    }

    // 4. Precompute cross-repo provider bindings for distinct `(repo_name, file_path, specifier_trimmed)`.
    let mut provider_link_rows: Vec<(String, String, String, String, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT repo_name, file_path, specifier_trimmed
             FROM repo_imports
             WHERE specifier_trimmed != ''",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (from_repo, from_file, spec) = row?;
            if spec.starts_with('.') {
                continue;
            }
            for prov in providers.providers_of(&from_repo, &from_file, &spec) {
                if let Ok(reach_json) = serde_json::to_string(&prov.reach) {
                    provider_link_rows.push((
                        from_repo.clone(),
                        from_file.clone(),
                        spec.clone(),
                        prov.repo.to_string(),
                        prov.evidence.to_string(),
                        reach_json,
                    ));
                }
            }
        }
    }

    // 5. Precompute resolved re-export edges across all synced repos.
    struct ReexportEdgeRow {
        reexport_id: i64,
        source_repo: String,
        source_file: String,
        barrel_repo: String,
        barrel_file: String,
        exported_name: String,
        local_name: Option<String>,
        module_specifier: String,
    }
    let mut reexport_edge_rows: Vec<ReexportEdgeRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, repo_name, file_path, exported_name, local_name, module_specifier
             FROM reexports",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (id, barrel_repo, barrel_file, exported_name, local_name, module_specifier) = row?;
            let decl = crate::federate::ReexportDecl {
                repo: barrel_repo.clone(),
                file_path: barrel_file.clone(),
                exported_name: exported_name.clone(),
                local_name: local_name.clone(),
                module_specifier: module_specifier.clone(),
            };
            let targets = crate::federate::resolve_reexport_targets(&decl, &providers, &repo_files);
            for (source_repo, source_file) in targets {
                reexport_edge_rows.push(ReexportEdgeRow {
                    reexport_id: id,
                    source_repo,
                    source_file,
                    barrel_repo: barrel_repo.clone(),
                    barrel_file: barrel_file.clone(),
                    exported_name: exported_name.clone(),
                    local_name: local_name.clone(),
                    module_specifier: module_specifier.clone(),
                });
            }
        }
    }

    // 6. Commit all precomputed cross-repo tables and the workspace generation digest atomically.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM resolved_provider_links", [])?;
    tx.execute("DELETE FROM resolved_reexport_edges", [])?;

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO resolved_provider_links
             (from_repo, from_file, module_specifier, to_repo, evidence, reach_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (from_repo, from_file, spec, to_repo, evidence, reach_json) in &provider_link_rows {
            stmt.execute(params![
                from_repo, from_file, spec, to_repo, evidence, reach_json
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO resolved_reexport_edges
             (reexport_id, source_repo, source_file, barrel_repo, barrel_file,
              exported_name, local_name, module_specifier)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for edge in &reexport_edge_rows {
            stmt.execute(params![
                edge.reexport_id,
                edge.source_repo,
                edge.source_file,
                edge.barrel_repo,
                edge.barrel_file,
                edge.exported_name,
                edge.local_name.as_deref(),
                edge.module_specifier,
            ])?;
        }
    }

    tx.execute(
        "INSERT OR REPLACE INTO workspace_meta (key, value) VALUES (?1, ?2)",
        params![META_WORKSPACE_DIGEST_KEY, &expected_digest],
    )?;
    if let Some(digest) = candidates_digest {
        tx.execute(
            "INSERT OR REPLACE INTO workspace_meta (key, value) VALUES (?1, ?2)",
            params![META_SYMBOL_REF_CANDIDATES_DIGEST_KEY, digest],
        )?;
    }

    tx.commit()?;
    Ok(())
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

        // Verify schema version is 4 and `repo_providers` + `repo_files` are populated.
        let cache_path = workspace_index_path(&manifest);
        {
            let conn = Connection::open(&cache_path).unwrap();
            let user_ver: i32 = conn
                .query_row("PRAGMA user_version;", [], |row| row.get(0))
                .unwrap();
            assert_eq!(user_ver, WORKSPACE_INDEX_SCHEMA_VERSION);
            assert_eq!(user_ver, 4);
        }
        let reader = WorkspaceIndexReader::open_read_only(&manifest).expect("open cache");
        let cached_files = reader
            .repo_files_for_repo("provider")
            .expect("provider repo_files");
        assert!(cached_files.iter().any(|f| f == "api.go"));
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

        // Downgrading `PRAGMA user_version` to 3 (schema v3 mismatch) must
        // transparently fall back to live `provided_modules` without failing.
        {
            let conn = Connection::open(&cache_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 3;").unwrap();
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

        // Re-syncing cleanly rebuilds the v3 cache to v4.
        let rebuilt = sync_workspace_index(&ws).unwrap();
        assert_eq!(rebuilt.repos_synced, 2);
        assert!(WorkspaceIndexReader::open_read_only(&manifest).is_some());
        {
            let conn = Connection::open(&cache_path).unwrap();
            let user_ver: i32 = conn
                .query_row("PRAGMA user_version;", [], |row| row.get(0))
                .unwrap();
            assert_eq!(user_ver, 4);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn synced_workspace_precomputes_reexport_closure_and_multihop_callers_with_complete_true() {
        let base = scratch_dir("v3-reexport-multihop");
        let core = base.join("core");
        let barrel = base.join("barrel");
        let app = base.join("app");

        build_indexed_repo(
            &core,
            &[
                ("package.json", r#"{"name": "@acme/core"}"#),
                (
                    "index.ts",
                    "export function calculateTax(v: number): number { return v * 2; }\n\
                     export function computeDiscount(v: number): number { return v - 1; }\n",
                ),
            ],
        );
        build_indexed_repo(
            &barrel,
            &[
                ("package.json", r#"{"name": "@acme/barrel"}"#),
                (
                    "index.ts",
                    "export { calculateTax } from '@acme/core';\n\
                     export * from '@acme/core';\n",
                ),
            ],
        );
        build_indexed_repo(
            &app,
            &[
                ("package.json", r#"{"name": "@acme/app"}"#),
                (
                    "billing.ts",
                    "import { calculateTax, computeDiscount } from '@acme/barrel';\n\
                     export function calcInvoice(x: number): number { return calculateTax(x) + computeDiscount(x); }\n",
                ),
                (
                    "checkout.ts",
                    "import { calcInvoice } from './billing';\n\
                     export function processOrder(x: number): number { return calcInvoice(x); }\n",
                ),
                (
                    "api.ts",
                    "import { processOrder } from './checkout';\n\
                     export function handleRequest(x: number): number { return processOrder(x); }\n",
                ),
            ],
        );

        let manifest = base.join("workspace.json");
        let registry = serde_json::json!({
            "version": 1,
            "repos": [
                { "name": "core", "root": core.display().to_string() },
                { "name": "barrel", "root": barrel.display().to_string() },
                { "name": "app", "root": app.display().to_string() },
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
        let sync = sync_workspace_index(&ws).unwrap();
        assert_eq!(sync.repos_synced, 3);

        // Verify schema v3 tables and workspace digest are populated.
        let cache_path = workspace_index_path(&manifest);
        {
            let conn = Connection::open(&cache_path).unwrap();
            let version: i32 = conn
                .query_row("PRAGMA user_version;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, WORKSPACE_INDEX_SCHEMA_VERSION);
            let digest: String = conn
                .query_row(
                    "SELECT value FROM workspace_meta WHERE key = 'workspace_digest'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(digest.len(), 64, "expected sha256 hex digest");
            let reexport_edge_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM resolved_reexport_edges", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!(
                reexport_edge_count > 0,
                "expected precomputed resolved_reexport_edges"
            );
            let provider_link_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM resolved_provider_links", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!(
                provider_link_count > 0,
                "expected precomputed resolved_provider_links"
            );
            let call_edge_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM intra_repo_call_edges", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!(
                call_edge_count > 0,
                "expected materialized intra_repo_call_edges"
            );
        }

        // Cached federate_impact_in must resolve transitive barrel re-exports AND
        // multi-hop intra-repo callers with complete == true.
        let report = federate_impact_in(&ws, "calculateTax", Some("core"), 200).unwrap();
        assert!(
            report.complete,
            "synced cached impact with resolved re-exports should be complete=true, caveats: {:?}",
            report.walk_incomplete_reasons
        );
        assert!(
            report.hits.iter().any(|h| h.repo == "app"
                && h.kind == crate::federate::FederatedHitKind::ImportAndCall
                && h.evidence.contains("transitively re-exports")),
            "expected direct ImportAndCall via transitive re-export: {:?}",
            report.hits
        );
        assert!(
            report.hits.iter().any(|h| h.repo == "app"
                && h.kind == crate::federate::FederatedHitKind::TransitiveCaller
                && h.enclosing_symbol
                    .as_deref()
                    .is_some_and(|s| s.ends_with("processOrder"))),
            "expected hop-1 intra-repo TransitiveCaller processOrder: {:?}",
            report.hits
        );
        assert!(
            report.hits.iter().any(|h| h.repo == "app"
                && h.kind == crate::federate::FederatedHitKind::TransitiveCaller
                && h.enclosing_symbol
                    .as_deref()
                    .is_some_and(|s| s.ends_with("handleRequest"))),
            "expected hop-2 intra-repo TransitiveCaller handleRequest: {:?}",
            report.hits
        );

        // Wildcard re-export also resolves with complete == true.
        let wildcard_report =
            federate_impact_in(&ws, "computeDiscount", Some("core"), 200).unwrap();
        assert!(
            wildcard_report.complete,
            "wildcard cached re-export should be complete=true: {:?}",
            wildcard_report.walk_incomplete_reasons
        );
        assert!(
            wildcard_report
                .hits
                .iter()
                .any(|h| h.repo == "app"
                    && h.kind == crate::federate::FederatedHitKind::ImportAndCall),
            "expected wildcard ImportAndCall: {:?}",
            wildcard_report.hits
        );

        // Modifying a single repository's generation invalidates the workspace digest
        // and falls back safely to live resolution without serving stale edges.
        build_indexed_repo(
            &barrel,
            &[
                ("package.json", r#"{"name": "@acme/barrel"}"#),
                (
                    "index.ts",
                    "// Removed re-export of calculateTax in new generation\nexport const version = 2;\n",
                ),
            ],
        );
        let ws_after = OpenedWorkspace::from_manifest(
            &manifest,
            &FederateOptions {
                allow_external_roots: true,
                registry_owner: None,
            },
            Freshness::GenerationOnly,
        )
        .unwrap();
        let after_report =
            federate_impact_in(&ws_after, "calculateTax", Some("core"), 200).unwrap();
        assert!(
            !after_report.hits.iter().any(|h| h.repo == "app"
                && h.kind == crate::federate::FederatedHitKind::ImportAndCall),
            "stale precomputed re-export edge must NOT be served after barrel generation changed: {:?}",
            after_report.hits
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn synced_cyclic_reexports_emit_cross_repo_skipped_honesty_caveat() {
        let base = scratch_dir("v3-cyclic-reexport");
        let core = base.join("core");
        let barrel_a = base.join("barrel-a");
        let barrel_b = base.join("barrel-b");

        build_indexed_repo(
            &core,
            &[
                ("package.json", r#"{"name": "@cyc/core"}"#),
                (
                    "index.ts",
                    "export function cycleFn(): number { return 1; }\n",
                ),
            ],
        );
        build_indexed_repo(
            &barrel_a,
            &[
                ("package.json", r#"{"name": "@cyc/a"}"#),
                (
                    "index.ts",
                    "export * from '@cyc/core';\nexport * from '@cyc/b';\n",
                ),
            ],
        );
        build_indexed_repo(
            &barrel_b,
            &[
                ("package.json", r#"{"name": "@cyc/b"}"#),
                ("index.ts", "export * from '@cyc/a';\n"),
            ],
        );

        let manifest = base.join("workspace.json");
        let registry = serde_json::json!({
            "version": 1,
            "repos": [
                { "name": "core", "root": core.display().to_string() },
                { "name": "barrel-a", "root": barrel_a.display().to_string() },
                { "name": "barrel-b", "root": barrel_b.display().to_string() },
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
        let sync = sync_workspace_index(&ws).unwrap();
        assert_eq!(sync.repos_synced, 3);

        let report = federate_impact_in(&ws, "cycleFn", Some("core"), 200).unwrap();
        assert!(!report.complete);
        assert!(
            report.honesty.caveats.iter().any(|c| {
                c.category() == crate::honesty::HonestyCategory::CrossRepoSkipped
                    && c.message().contains("cyclic transitive re-export")
            }),
            "expected cyclic re-export CrossRepoSkipped caveat: {:?}",
            report.honesty.caveats
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
