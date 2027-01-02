//! Glean-style `StackedStore`: a lane's own immutable `chmod 0444` copy of a
//! shared base snapshot (`<state>/codeintel/stack/base.sqlite` + lazy mmap
//! `base.sqlite.csr`) with a per-worktree `DeltaStore` (`delta.sqlite`) and
//! `WorktreeOverlay` (`RoaringBitmap` dirty-node masking) (`F1`, `F4`, `F6`,
//! `F10`, `OQ1`, `OQ2`).
//!
//! # Trust model
//!
//! `<common_git_dir>/devmap/bases/` is a publish cache. Every checkout of the
//! repository publishes, replaces and collects entries there, so nothing under
//! it keeps its identity after [`provision_stacked_worktree`] returns, and no
//! read path names it. Provision pins one cache entry by directory descriptor,
//! clones the files it verified into the lane's own `stack/` directory and
//! records what it admitted (sha256, generation, `HEAD`, donor root and file
//! identity) in the lease. `open` and `materialize_seeded_store` serve only that
//! private clone, which is trusted exactly as a plain worktree's `devmap.sqlite`
//! is: a writer in the lane's own state directory is out of scope; benign
//! concurrency in the cache (another checkout's provision, replace or GC) is
//! unable to change what a lane serves.
//!
//! # Precedence
//!
//! A `devmap.sqlite` beside a lease means the lease is stale: materialize
//! places the store first and retires the lease after, so a crash between the
//! two leaves a store and a lease. A read (`open_if_leased`) refuses it and
//! deletes nothing; `open_if_leased_for_sync` (`seed --sync-delta`) retires it
//! under the writer lock and answers `None`; provision refuses a lane that has
//! a store.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use devmap_extract::model::{EdgeKind, Extraction, SymbolKind, WiringKind};
use devmap_extract::paths::{
    code_graph_path, compact_code_graph_path, csr_path_for_store, find_legacy_base_store_ref,
    main_checkout_of, registered_common_git_dir, repo_map_path, repo_root_from_store,
    same_registered_repo, stack_delta_path, stack_lease_path, state_dir, store_path,
};
use devmap_extract::safe_fs::{Access, Creation, PinnedDir};
use devmap_resolve::model::{
    LangFamily, Resolution, ResolutionKind, UnresolvedClass, UnresolvedKind,
};
#[cfg(feature = "parse")]
use devmap_store::delta::DeltaBatchOp;
use devmap_store::delta::{DeltaEdgeRecord, DeltaStore, DEFAULT_READ_WAIT};
use devmap_store::schema::CURRENT_SCHEMA_VERSION;
use devmap_store::seed::{
    clone_or_copy_file, copy_donor_csr_checked, csr_generation_of_open_file, discard_staged,
    prepare_immutable_snapshot, promote_immutable_base_to_store, read_file_at,
    remove_file_if_present, seed_artifact, seed_reuse_directory, set_file_readonly,
    set_file_writable, sidecar, stage_seed_healing_wal, DonorCsr, SQLITE_SIDECARS, STORE_SIDECARS,
};
use devmap_store::{
    CallersPage, CsrUnsupportedVersion, DeadPage, FileEdges, GenerationEdges, SearchNarrowing,
    SearchPage, Store, StoredEdge, StoredFile, StoredSymbol,
};
use serde::{Deserialize, Serialize};

use crate::artifacts::write_atomic;
use crate::cas::{blake3_hash, CAS_TOMBSTONE};
use crate::engine::traversal::node_id_of;
use crate::overlay::CAS_REFUSED_PREFIX;
use crate::overlay::{OverlayEdge, RoaringBitmap, WorktreeOverlay};

/// `(generation, repository root, [(path, language)])`: the file list a scope resolves against.
pub type ScopeInputs = (u32, Option<String>, Vec<(String, String)>);

/// Base generation docstrings paired with an optional delta override for
/// changed files in a stacked worktree lane.
pub struct MergedDocstrings {
    base: Arc<HashMap<String, String>>,
    delta: Option<DeltaDocstrings>,
}

struct DeltaDocstrings {
    overridden_files: HashSet<String>,
    docstrings: HashMap<String, String>,
}

impl MergedDocstrings {
    /// Look up the trimmed non-empty docstring for a symbol in `file_path`.
    ///
    /// If `file_path` was modified or tombstoned in the delta lane, only the
    /// delta's docstrings are consulted (so removed docstrings return `None`
    /// rather than falling back to the base generation).
    pub fn get(&self, file_path: &str, qualified_name: &str) -> Option<&str> {
        if let Some(delta) = &self.delta {
            if delta.overridden_files.contains(file_path) {
                return delta.docstrings.get(qualified_name).map(String::as_str);
            }
        }
        self.base.get(qualified_name).map(String::as_str)
    }
}

/// Format of both the lease and the published manifest.
/// - Format 1 named an unpinned shared cache entry (refused).
/// - Format 2 copied the base into the lane's private `stack/` directory (read-compatible).
/// - Format 3 pins a shared content-addressed immutable blob under
///   `<common_git_dir>/devmap/bases/blobs/<sha256>/` and registers an active
///   lease under `<common_git_dir>/devmap/bases/leases/`.
pub const STACK_FORMAT_VERSION: u32 = 3;
/// Legacy Format-2 stack lease version accepted on read during migration.
pub const STACK_FORMAT_VERSION_V2: u32 = 2;
pub const DEFAULT_REBASE_DIRTY_FILES: usize = 250;
pub const DEFAULT_REBASE_DELTA_BYTES: u64 = 16 * 1024 * 1024;

const BASE_SQLITE: &str = "base.sqlite";
const BASE_CSR: &str = "base.sqlite.csr";
const MANIFEST: &str = "manifest.json";

/// The publisher's record of a cache entry, kept inside the entry. It exists
/// so a later publish can reuse the entry; a lane never reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseManifest {
    pub format_version: u32,
    pub generation_id: u32,
    pub schema_version: i32,
    pub source_repo_root: String,
    /// The donor's git `HEAD` the snapshot was taken at. Part of the base's
    /// identity: two donors (or one donor rebuilt) can reuse a generation id.
    pub head_sha: String,
    /// The donor store's creation epoch (`pending_state.epoch`). A donor
    /// deleted and rebuilt restarts its generation ids, so id and `HEAD` alone
    /// cannot tell its new base from the old one.
    pub epoch: String,
    pub created_at_unix_ms: u64,
    pub base_sqlite_sha256: String,
    /// The CSR sidecar's sha256, when one was published.
    #[serde(default)]
    pub csr_sha256: Option<String>,
}

/// Content hash and identity of one file the lane admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRecord {
    pub sha256: String,
    pub len: u64,
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    pub ino: u64,
    pub dev: u64,
    /// The high 64 bits of a 128-bit file id (ReFS). Zero on Unix and NTFS, and
    /// then absent from the JSON, so a lease written before this field existed
    /// reads as it always did.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ino_hi: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// What identifies a published base: generation id, donor `HEAD`, donor root,
/// and the donor store's creation epoch.
///
/// The epoch is not part of [`BaseKey::dir_name`] (garbage collection parses
/// that name). It is part of the identity every reuse and admission check
/// compares, so a donor deleted and rebuilt at the same `HEAD`, which restarts
/// at the same generation id, never matches an entry published from the old store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseKey {
    pub generation_id: u32,
    pub head_sha: String,
    pub source_repo_root: String,
    /// `pending_state.epoch` of the donor store.
    pub epoch: String,
}

impl BaseKey {
    pub fn new(
        generation_id: u32,
        head_sha: &str,
        source_root: &Path,
        epoch: &str,
    ) -> Result<Self> {
        if !is_commit_sha(head_sha) {
            bail!(
                "donor generation {generation_id} carries head_sha {head_sha:?}, not a git commit; \
                 a stacked base must be taken from a built, committed checkout"
            );
        }
        if epoch.len() != 32
            || !epoch
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            bail!("donor store epoch {epoch:?} is not 32 lowercase hex characters");
        }
        Ok(Self {
            generation_id,
            head_sha: head_sha.to_string(),
            source_repo_root: source_root.to_string_lossy().into_owned(),
            epoch: epoch.to_string(),
        })
    }

    /// `gen-<G>-<head12>-<src8>`. Names the cache entry; it does not carry the
    /// epoch, so a rebuilt donor's publish finds the old entry, fails its
    /// manifest check, and replaces it.
    pub fn dir_name(&self) -> String {
        format!(
            "gen-{}-{}-{}",
            self.generation_id,
            &self.head_sha[..12],
            &sha256_str_hex(&self.source_repo_root)[..8]
        )
    }

    fn of_manifest(manifest: &BaseManifest) -> Result<Self> {
        Self::new(
            manifest.generation_id,
            &manifest.head_sha,
            Path::new(&manifest.source_repo_root),
            &manifest.epoch,
        )
    }
}

fn is_commit_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parse `gen-<G>-<head12>-<src8>`; `None` for legacy `gen-<G>` and anything else.
fn parse_base_dir_name(name: &str) -> Option<(u32, String)> {
    let rest = name.strip_prefix("gen-")?;
    let mut parts = rest.split('-');
    let gen_id = parts.next()?.parse::<u32>().ok()?;
    let head12 = parts.next()?;
    let src8 = parts.next()?;
    let hex = |t: &str, n: usize| {
        t.len() == n && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    if parts.next().is_some() || !hex(head12, 12) || !hex(src8, 8) {
        return None;
    }
    Some((gen_id, src8.to_string()))
}

/// What a lane admitted at provision, and so what every later open must find.
///
/// In Format 3 (`STACK_FORMAT_VERSION = 3`), the base lives as an immutable
/// content-addressed blob under `<common_git_dir>/devmap/bases/blobs/<sha256>/`
/// and the lane stores only `stack_lease.json` and `delta.sqlite`.
/// Format-2 leases (`base_blob_sha256: None`) remain readable during migration
/// and serve their private `<state>/codeintel/stack/` copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackLease {
    pub format_version: u32,
    pub generation_id: u32,
    pub head_sha: String,
    pub source_repo_root: String,
    /// Portable repository ID (`repo:<uuid>` or `repo:root:<sha256>`) anchored
    /// in `<common_git_dir>/waylode-repo-id`, allowing a migrated worktree to
    /// authenticate its donor across host path and inode changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo_id: Option<String>,
    /// Content-addressed blob SHA-256 under `<common_git_dir>/devmap/bases/blobs/<sha256>`
    /// (Format 3). Absent in Format-2 leases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_blob_sha256: Option<String>,
    /// Canonical `<common_git_dir>` recorded at provision (Format 3). Open paths
    /// always re-derive `common_git_dir` via git rather than trusting this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_git_dir: Option<String>,
    /// The base `base.sqlite`: sha256 and `(len, mtime_ns, ctime_ns, ino, dev)`.
    pub base: FileRecord,
    /// The CSR sidecar, when the donor had one.
    #[serde(default)]
    pub csr: Option<FileRecord>,
    pub worktree_root: String,
    /// Worktree path relative to the donor repository root (`.` for main checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_rel_path: Option<String>,
    pub leased_at_unix_ms: u64,
    pub rebases_after_dirty_files: usize,
    pub rebases_after_delta_bytes: u64,
}

/// Filename inside `<common_git_dir>` storing the portable repository ID.
const PORTABLE_REPO_ID_FILE: &str = "waylode-repo-id";

/// Read a validated portable repository ID from `<common_git_dir>/waylode-repo-id`
/// without spawning Git.
pub fn read_portable_repo_id(common_git_dir: &Path) -> Option<String> {
    let path = common_git_dir.join(PORTABLE_REPO_ID_FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > 128 {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim();
    if is_valid_portable_repo_id(trimmed) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn is_valid_portable_repo_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("repo:") else {
        return false;
    };
    if let Some(hex) = rest.strip_prefix("root:") {
        return hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    !rest.is_empty()
        && rest.len() <= 64
        && rest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

fn relative_worktree_path(donor_root: &Path, worktree_root: &Path) -> String {
    if donor_root == worktree_root {
        return ".".to_owned();
    }
    if let Ok(rel) = worktree_root.strip_prefix(donor_root) {
        let joined: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if !joined.is_empty() {
            return joined.join("/");
        }
    }
    // Compute relative path with `..` segments when worktree is a sibling.
    let donor_comps: Vec<_> = donor_root.components().collect();
    let wt_comps: Vec<_> = worktree_root.components().collect();
    let common = donor_comps
        .iter()
        .zip(wt_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts = Vec::new();
    for _ in common..donor_comps.len() {
        parts.push("..".to_owned());
    }
    for comp in &wt_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

impl StackLease {
    /// Directory holding this lane's `base.sqlite` (and optional `base.sqlite.csr`):
    /// `<common_git_dir>/devmap/bases/blobs/<sha256>` for Format-3 leases, or the
    /// lane's private `<state>/codeintel/stack/` for Format-2 leases.
    pub fn base_dir(&self) -> PathBuf {
        if self.format_version == STACK_FORMAT_VERSION {
            if let Some(blob_sha) = &self.base_blob_sha256 {
                let common = self
                    .common_git_dir
                    .as_deref()
                    .map(PathBuf::from)
                    .or_else(|| registered_common_git_dir(Path::new(&self.worktree_root)));
                if let Some(common) = common {
                    return base_blob_dir(&common, blob_sha);
                }
            }
        }
        stack_dir(Path::new(&self.worktree_root))
    }

    pub fn base_sqlite_path(&self) -> PathBuf {
        self.base_dir().join(BASE_SQLITE)
    }

    /// Resolve `base.sqlite` for the live `worktree_root` instead of the
    /// persisted absolute `self.worktree_root`, so a migrated worktree finds its
    /// base after a mount-path change. As [`open_lane_base`] does, a Format-3
    /// blob is looked up under the git dir the worktree is registered with, never
    /// under the path the lease records.
    pub fn base_sqlite_path_for_root(&self, worktree_root: &Path) -> PathBuf {
        let shared = self
            .base_blob_sha256
            .as_deref()
            .filter(|sha| self.format_version == STACK_FORMAT_VERSION && is_sha256_hex(sha))
            .and_then(|sha| {
                registered_common_git_dir(worktree_root).map(|common| base_blob_dir(&common, sha))
            });
        shared
            .unwrap_or_else(|| stack_dir(worktree_root))
            .join(BASE_SQLITE)
    }

    /// Verify that `base_sqlite` matches this lease's recorded byte length and
    /// `sha256` content digest. Fails closed on any mismatch or I/O error.
    pub fn verify_base_content(&self, base_sqlite: &Path) -> Result<()> {
        let file = File::open(base_sqlite)
            .with_context(|| format!("cannot open base snapshot {}", base_sqlite.display()))?;
        let meta = file
            .metadata()
            .with_context(|| format!("cannot stat base snapshot {}", base_sqlite.display()))?;
        if !meta.is_file() {
            bail!(
                "base snapshot {} is not a regular file",
                base_sqlite.display()
            );
        }
        if meta.len() != self.base.len {
            bail!(
                "base snapshot {} length mismatch: recorded {} bytes, found {} bytes",
                base_sqlite.display(),
                self.base.len,
                meta.len()
            );
        }
        let actual_sha = sha256_of_open_file(&file)?;
        if actual_sha != self.base.sha256 {
            bail!(
                "base snapshot {} sha256 mismatch: recorded {}, found {}",
                base_sqlite.display(),
                self.base.sha256,
                actual_sha
            );
        }
        Ok(())
    }

    pub fn read_from(path: &Path) -> Result<Self> {
        parse_lease(&read_lease_bytes(path)?, path)
    }
}

/// Active worktree lease entry recorded under `<common_git_dir>/devmap/bases/leases/`.
/// GC validates `worktree_root` via git before allowing the referenced blob to be evicted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseLeaseRecord {
    pub format_version: u32,
    pub worktree_root: String,
    pub blob_sha256: String,
    pub generation_id: u32,
    pub head_sha: String,
    pub source_repo_root: String,
    pub leased_at_unix_ms: u64,
}

/// Fast donor-to-blob reuse index written under `<common_git_dir>/devmap/bases/donors/<src8>.json`
/// under the bases lock so subsequent lane provisions reuse the sealed CAS blob in O(1)
/// without re-staging or re-hashing gigabyte stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DonorBlobPointer {
    format_version: u32,
    generation_id: u32,
    head_sha: String,
    source_repo_root: String,
    epoch: String,
    blob_sha256: String,
    base: FileRecord,
    #[serde(default)]
    csr: Option<FileRecord>,
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The lane's private base directory: `<state>/codeintel/stack/`.
fn stack_dir(worktree_root: &Path) -> PathBuf {
    let lease = stack_lease_path(worktree_root);
    lease.parent().unwrap_or(worktree_root).join("stack")
}

/// How to get out of any state that strands a lane: re-provisioning replaces
/// the lease and the lane's private base.
fn restack_hint(lease_path: &Path) -> String {
    format!(
        "to recover, remove {} and run `devmap seed --stacked --from <donor checkout>` in this worktree",
        lease_path.display()
    )
}

/// Parse a lease, refusing unsupported formats by name before looking at its fields.
/// Accepts Format 3 (shared CAS blob) and legacy Format 2 (private `stack/` copy).
fn parse_lease(raw: &[u8], path: &Path) -> Result<StackLease> {
    // serde's messages quote the offending value or field name, which is the
    // file's own text: bounded and escaped like every other lease echo.
    let invalid = |err: serde_json::Error| {
        anyhow::anyhow!(
            "invalid stack lease {}: {}; {}",
            path.display(),
            lease_text(&err.to_string()),
            restack_hint(path)
        )
    };
    let value: serde_json::Value = serde_json::from_slice(raw).map_err(invalid)?;
    let version = value
        .get("format_version")
        .and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(STACK_FORMAT_VERSION))
        && version != Some(u64::from(STACK_FORMAT_VERSION_V2))
    {
        bail!(
            "stack lease {} is format {} but this devmap reads format {STACK_FORMAT_VERSION} \
             (or legacy format {STACK_FORMAT_VERSION_V2}); {}",
            path.display(),
            version.map_or_else(|| "unknown".to_string(), |v| v.to_string()),
            restack_hint(path)
        );
    }
    let lease: StackLease = serde_json::from_value(value).map_err(invalid)?;
    if lease.format_version == STACK_FORMAT_VERSION {
        match lease.base_blob_sha256.as_deref() {
            Some(sha) if is_sha256_hex(sha) => {}
            _ => bail!(
                "invalid stack lease {}: format {STACK_FORMAT_VERSION} requires a valid 64-hex base_blob_sha256; {}",
                path.display(),
                restack_hint(path)
            ),
        }
    } else if lease.base_blob_sha256.is_some() {
        bail!(
            "invalid stack lease {}: format {STACK_FORMAT_VERSION_V2} must not set base_blob_sha256; {}",
            path.display(),
            restack_hint(path)
        );
    }
    Ok(lease)
}

/// What one collection of `<common_git_dir>/devmap/bases/` did. Every count is
/// of what this pass saw; an entry it left for a later pass is in
/// `deferred`, never silently in neither list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcBasesReport {
    /// Generations of the `gen-<G>-<head12>-<src8>` entries still published
    /// after the pass, including any it deferred or failed to remove.
    pub retained_generations: Vec<u32>,
    pub removed_generations: Vec<u32>,
    /// Bytes freed by the entries and staging directories removed.
    #[serde(default)]
    pub reclaimed_bytes: u64,
    /// Bytes held by the entries still published.
    #[serde(default)]
    pub retained_bytes: u64,
    /// Removed entries whose donor checkout is no longer a registered checkout
    /// of the repository (counted in `removed_generations` too).
    #[serde(default)]
    pub removed_orphaned_donors: usize,
    /// `.stage-*` directories a publisher that did not finish left behind.
    #[serde(default)]
    pub removed_stale_stages: usize,
    /// `.stage-*` directories left because their owner may still be alive
    /// and they are inside the grace window.
    #[serde(default)]
    pub retained_stages: usize,
    /// Entries due for removal that the pass's bound (`max_removals`,
    /// `time_budget`) left for the next pass.
    #[serde(default)]
    pub deferred: usize,
    /// The directory held more entries than one pass scans; the rest were not
    /// looked at.
    #[serde(default)]
    pub scan_truncated: bool,
    /// A best-effort pass found the bases lock held past its wait and did
    /// nothing.
    #[serde(default)]
    pub skipped_due_to_lock: bool,
    /// Expired worktree leases removed from `<common_git_dir>/devmap/bases/leases/`.
    #[serde(default)]
    pub removed_expired_leases: usize,
    /// One line per entry that could not be judged or removed. A strict pass
    /// ([`gc_bases_with_policy`]) turns any of these into an error.
    #[serde(default)]
    pub failures: Vec<String>,
}

/// Default bound on what `<common_git_dir>/devmap/bases/` keeps (4 GiB).
/// Raised from 1 GiB so large repositories (e.g. GitPulse at ~1.04 GiB) do not
/// thrash against the default ceiling; blobs pinned by live leases or a live
/// donor's newest generation are also exempt from `Eviction::OverBudget`.
pub const DEFAULT_BASES_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Default age (from the manifest's `created_at_unix_ms`) past which a base
/// is collected even when it is its donor's newest (7 days).
pub const DEFAULT_BASES_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How old a `.stage-*` directory whose owner pid is still running (or has
/// been reused) must be before it is reclaimed anyway (15 minutes).
pub const DEFAULT_STAGE_GRACE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// The lock wait of an automatic pass: it yields to a running publisher or
/// collector instead of waiting on it.
pub const BACKGROUND_GC_LOCK_WAIT: Duration = Duration::from_millis(250);
/// Removals one explicit pass makes before it defers the rest.
pub const DEFAULT_GC_MAX_REMOVALS: usize = 64;
/// Time one explicit pass spends before it defers the rest.
pub const DEFAULT_GC_TIME_BUDGET: Duration = Duration::from_secs(10);
/// Removals one automatic pass (inside provisioning) makes.
pub const DEFAULT_AUTO_GC_MAX_REMOVALS: usize = 16;
/// Time one automatic pass (inside provisioning) spends.
pub const DEFAULT_AUTO_GC_TIME_BUDGET: Duration = Duration::from_secs(2);
/// Directory entries one pass reads before it stops scanning.
const MAX_GC_SCAN_ENTRIES: usize = 4096;

/// What a collection of `<common_git_dir>/devmap/bases/` may remove, and how
/// much work one pass may do.
///
/// Every entry there is a cache line: a lane admits a private clone of it at
/// provision and never reads it again (format 2), so removing an entry costs
/// at most a later re-publish. The bases lock is what keeps a collection away
/// from a publish in flight; this policy only says what is worth keeping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcBasesPolicy {
    /// Total bytes the published entries may hold; past it the oldest go
    /// first. `None` turns the byte cap off.
    pub max_bytes: Option<u64>,
    /// Age past which even a donor's newest entry goes. `None` turns it off.
    pub max_age: Option<Duration>,
    /// Remove every entry of a donor checkout that is no longer a registered
    /// checkout of the repository, its newest included.
    pub reclaim_orphaned_donors: bool,
    /// A `.stage-*` directory whose owner pid is gone is always reclaimed;
    /// one whose pid is running is reclaimed once it is this old. `None`
    /// keeps those until the pid is gone.
    pub stage_grace_window: Option<Duration>,
    /// An entry this pass never removes (provisioning protects the entry it
    /// just admitted).
    pub protected_key: Option<BaseKey>,
    /// Removals per pass; the rest are counted in `deferred`.
    pub max_removals: usize,
    /// Time per pass, from taking the lock; the rest are counted in `deferred`.
    pub time_budget: Duration,
    /// How long to wait for `<common_git_dir>/devmap/bases/.lock`.
    pub lock_wait: Duration,
}

impl Default for GcBasesPolicy {
    /// The policy of an explicit collection (`devmap seed --gc-bases`).
    fn default() -> Self {
        Self {
            max_bytes: Some(DEFAULT_BASES_MAX_BYTES),
            max_age: Some(DEFAULT_BASES_MAX_AGE),
            reclaim_orphaned_donors: true,
            stage_grace_window: Some(DEFAULT_STAGE_GRACE_WINDOW),
            protected_key: None,
            max_removals: DEFAULT_GC_MAX_REMOVALS,
            time_budget: DEFAULT_GC_TIME_BUDGET,
            lock_wait: BASES_LOCK_WAIT,
        }
    }
}

impl GcBasesPolicy {
    /// The policy of the automatic pass provisioning runs: the same rules,
    /// with a smaller bound and a lock wait that yields.
    pub fn automatic() -> Self {
        Self {
            max_removals: DEFAULT_AUTO_GC_MAX_REMOVALS,
            time_budget: DEFAULT_AUTO_GC_TIME_BUDGET,
            lock_wait: BACKGROUND_GC_LOCK_WAIT,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackedStatus {
    pub worktree_root: String,
    pub base_generation_id: u32,
    pub base_dir: String,
    pub dirty_files: usize,
    pub tombstoned_files: usize,
    pub delta_symbols: usize,
    pub delta_edges: usize,
    pub delta_bytes: u64,
    pub needs_rebase: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackedSyncReport {
    pub synced_files: usize,
    pub deleted_files: usize,
    /// Changed paths the sync was refused; see [`CAS_REFUSED_PREFIX`].
    #[serde(default)]
    pub refused_files: usize,
    pub cleaned_files: usize,
    pub rebased_to_standalone: Option<PathBuf>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// How long provision and GC wait for each other before failing closed.
pub const BASES_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The writer locks this module takes, in the only order a thread may hold
/// them: the lane's delta, then its store, then the shared bases directory.
/// `sync_worktree` holds the delta lock while an auto-rebase takes the store
/// lock; provision holds the delta lock before the bases lock. A thread that
/// took them in another order could deadlock against one that took them in
/// this one, so [`ordered_lock`] asserts the order (debug builds).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LockRank {
    Delta,
    Store,
    Bases,
}

thread_local! {
    static HELD_LOCK_RANKS: std::cell::RefCell<Vec<LockRank>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A held writer lock and its place in this thread's lock order. The lock is
/// released before the rank is popped.
#[derive(Debug)]
struct OrderedLock {
    _lock: devmap_store::WriterLock,
    _rank: RankGuard,
}

#[derive(Debug)]
struct RankGuard(LockRank);

impl RankGuard {
    fn enter(rank: LockRank) -> Self {
        HELD_LOCK_RANKS.with(|held| {
            let mut held = held.borrow_mut();
            debug_assert!(
                held.last().is_none_or(|last| *last < rank),
                "lock order violated: taking {rank:?} while holding {held:?} \
                 (the order is delta, then store, then bases)"
            );
            held.push(rank);
        });
        Self(rank)
    }
}

impl Drop for RankGuard {
    fn drop(&mut self) {
        HELD_LOCK_RANKS.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(at) = held.iter().rposition(|rank| *rank == self.0) {
                held.remove(at);
            }
        });
    }
}

/// Take `acquire`'s lock as `rank`. The order is checked before the call
/// blocks, so a violation fails instead of waiting out `wait`.
fn ordered_lock(
    rank: LockRank,
    acquire: impl FnOnce() -> Result<devmap_store::WriterLock>,
) -> Result<OrderedLock> {
    let guard = RankGuard::enter(rank);
    let lock = acquire()?;
    Ok(OrderedLock {
        _lock: lock,
        _rank: guard,
    })
}

/// The writer lock on `<state>/codeintel/delta.sqlite` for `worktree_root`:
/// every write to the delta holds it.
fn lock_delta_writer_at(worktree_root: &Path, wait: std::time::Duration) -> Result<OrderedLock> {
    let delta_path = stack_delta_path(worktree_root);
    ordered_lock(LockRank::Delta, || Store::lock_writer_at(&delta_path, wait))
}

/// Whether another extractor wrote the delta at `path`. One that is locked is an
/// error. One that cannot be read otherwise is left as it is: reads refuse it and
/// say why, and the sync that repairs it empties it if it is outdated.
fn delta_is_outdated(path: &Path) -> Result<bool> {
    let written_by = DeltaStore::open_read_only(path).and_then(|delta| {
        delta
            .map(|delta| delta.extraction_schema_version())
            .transpose()
    });
    match written_by {
        Ok(None) => Ok(false),
        Ok(Some(version)) => {
            Ok(version.as_deref() != Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION))
        }
        Err(error)
            if error
                .downcast_ref::<devmap_store::delta::DeltaBusy>()
                .is_some() =>
        {
            Err(error)
        }
        Err(_) => Ok(false),
    }
}

/// The writer lock on the lane's `devmap.sqlite` path.
fn lock_store_writer_at(store: &Path, wait: std::time::Duration) -> Result<OrderedLock> {
    ordered_lock(LockRank::Store, || Store::lock_writer_at(store, wait))
}

/// The exclusive lock on `<common_git_dir>/devmap/bases/.lock`, held by GC for
/// its whole run and by provision from before publishing until the lease is
/// written. Bounded; the timeout names the holder's pid.
fn lock_bases(common_git_dir: &Path, wait: std::time::Duration) -> Result<OrderedLock> {
    let bases_dir = bases_root_dir(common_git_dir);
    fs::create_dir_all(&bases_dir)
        .with_context(|| format!("cannot create {}", bases_dir.display()))?;
    ordered_lock(LockRank::Bases, || {
        Store::lock_file_at(&bases_dir.join(".lock"), wait)
    })
}

pub fn bases_root_dir(common_git_dir: &Path) -> PathBuf {
    common_git_dir.join("devmap").join("bases")
}

/// Content-addressed immutable blob store: `<common_git_dir>/devmap/bases/blobs/`.
pub fn bases_blobs_dir(common_git_dir: &Path) -> PathBuf {
    bases_root_dir(common_git_dir).join("blobs")
}

/// Active worktree lease registry: `<common_git_dir>/devmap/bases/leases/`.
pub fn bases_leases_dir(common_git_dir: &Path) -> PathBuf {
    bases_root_dir(common_git_dir).join("leases")
}

/// Per-donor O(1) blob reuse pointers: `<common_git_dir>/devmap/bases/donors/`.
fn bases_donors_dir(common_git_dir: &Path) -> PathBuf {
    bases_root_dir(common_git_dir).join("donors")
}

/// Path to one content-addressed blob directory: `<common_git_dir>/devmap/bases/blobs/<sha256>`.
pub fn base_blob_dir(common_git_dir: &Path, sha256: &str) -> PathBuf {
    bases_blobs_dir(common_git_dir).join(sha256)
}

/// Path to the lease registry file for canonical worktree `wt_canon`.
pub fn lease_registry_path(common_git_dir: &Path, wt_canon: &Path) -> PathBuf {
    let wt_hash = &sha256_str_hex(&wt_canon.to_string_lossy())[..32];
    bases_leases_dir(common_git_dir).join(format!("{wt_hash}.json"))
}

pub fn base_generation_dir(common_git_dir: &Path, key: &BaseKey) -> PathBuf {
    bases_root_dir(common_git_dir).join(key.dir_name())
}

fn donor_pointer_path(common_git_dir: &Path, source_repo_root: &str) -> PathBuf {
    let src8 = &sha256_str_hex(source_repo_root)[..8];
    bases_donors_dir(common_git_dir).join(format!("{src8}.json"))
}

fn blob_stage_dir_name(pid: u32, unix_ms: u64) -> String {
    format!(".stage-blob-{pid}-{unix_ms}")
}

fn parse_blob_stage_dir_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix(".stage-blob-")?;
    let (pid, unix_ms) = rest.rsplit_once('-')?;
    let all_digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(pid) || !all_digits(unix_ms) {
        return None;
    }
    Some((pid.parse().ok()?, unix_ms.parse().ok()?))
}

/// Publish or reuse an immutable `chmod 0444` content-addressed base blob at
/// `<common_git_dir>/devmap/bases/blobs/<sha256>/` from `source_root`'s latest
/// generation (`OQ1`).
///
/// The donor must be a built, committed, clean checkout whose latest generation
/// was indexed at its current `HEAD`: those three facts together mean the base
/// holds exactly `HEAD`'s tree, so the delta (worktree against `HEAD`) is the
/// only difference a lane can have from it.
///
/// Publishes under the bases lock, as every publisher does: a collection holding
/// that lock may then treat any `.stage-*` directory it finds as one no publisher
/// is writing.
pub fn publish_base_snapshot(source_root: &Path) -> Result<(PathBuf, BaseManifest)> {
    let source_canon = source_root
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", source_root.display()))?;
    let common_git_dir = registered_common_git_dir(&source_canon).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not a registered git checkout; refusing base snapshot publish",
            source_canon.display()
        )
    })?;
    let _bases_lock = lock_bases(&common_git_dir, BASES_LOCK_WAIT)?;
    publish_base_snapshot_with(&source_canon, true)
}

/// The staging directory a legacy publish of `key` by `pid` at `unix_ms` writes:
/// `.stage-<entry>-<pid>-<unix_ms>`. [`parse_stage_dir_name`] reads it back.
#[allow(dead_code)]
fn stage_dir_name(key: &BaseKey, pid: u32, unix_ms: u64) -> String {
    format!(".stage-{}-{pid}-{unix_ms}", key.dir_name())
}

/// The owner pid and creation time of a `.stage-<entry>-<pid>-<unix_ms>`
/// directory; `None` for any other name.
fn parse_stage_dir_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix(".stage-")?;
    let (rest, unix_ms) = rest.rsplit_once('-')?;
    let (entry, pid) = rest.rsplit_once('-')?;
    parse_base_dir_name(entry)?;
    let all_digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(pid) || !all_digits(unix_ms) {
        return None;
    }
    Some((pid.parse().ok()?, unix_ms.parse().ok()?))
}

fn try_reuse_donor_blob(common_git_dir: &Path, key: &BaseKey) -> Option<(PathBuf, BaseManifest)> {
    let ptr_path = donor_pointer_path(common_git_dir, &key.source_repo_root);
    let raw = fs::read(&ptr_path).ok()?;
    let ptr: DonorBlobPointer = serde_json::from_slice(&raw).ok()?;
    if ptr.format_version != STACK_FORMAT_VERSION
        || ptr.generation_id != key.generation_id
        || ptr.head_sha != key.head_sha
        || ptr.source_repo_root != key.source_repo_root
        || ptr.epoch != key.epoch
        || !is_sha256_hex(&ptr.blob_sha256)
    {
        return None;
    }
    let blob_dir = base_blob_dir(common_git_dir, &ptr.blob_sha256);
    let pinned = PinnedDir::open(&blob_dir, false).ok()?;
    for suffix in SQLITE_SIDECARS {
        require_child_absent(&pinned, &format!("{BASE_SQLITE}{suffix}"), "published blob").ok()?;
    }
    let sqlite_file =
        open_sealed_child(&pinned, BASE_SQLITE, "published base.sqlite", None).ok()?;
    if file_record(&sqlite_file, ptr.base.sha256.clone()).ok()? != ptr.base {
        return None;
    }
    match &ptr.csr {
        Some(csr_rec) => {
            let csr_file =
                open_sealed_child(&pinned, BASE_CSR, "published base.sqlite.csr", None).ok()?;
            if file_record(&csr_file, csr_rec.sha256.clone()).ok()? != *csr_rec {
                return None;
            }
        }
        None => {
            require_child_absent(&pinned, BASE_CSR, "published blob").ok()?;
        }
    }
    let manifest = read_base_manifest(&blob_dir).ok()?;
    check_manifest_matches(&manifest, key, &blob_dir).ok()?;
    if manifest.base_sqlite_sha256 != ptr.blob_sha256 {
        return None;
    }
    Some((blob_dir, manifest))
}

fn write_donor_blob_pointer(
    common_git_dir: &Path,
    key: &BaseKey,
    blob_dir: &Path,
    manifest: &BaseManifest,
) -> Result<()> {
    let donors_dir = bases_donors_dir(common_git_dir);
    fs::create_dir_all(&donors_dir)
        .with_context(|| format!("cannot create {}", donors_dir.display()))?;
    let pinned = PinnedDir::open(blob_dir, false)?;
    let sqlite_file = open_sealed_child(&pinned, BASE_SQLITE, "published base.sqlite", None)?;
    let base_rec = file_record(&sqlite_file, manifest.base_sqlite_sha256.clone())?;
    let csr_rec = match &manifest.csr_sha256 {
        Some(sha) => {
            let csr_file = open_sealed_child(&pinned, BASE_CSR, "published base.sqlite.csr", None)?;
            Some(file_record(&csr_file, sha.clone())?)
        }
        None => None,
    };
    let ptr = DonorBlobPointer {
        format_version: STACK_FORMAT_VERSION,
        generation_id: key.generation_id,
        head_sha: key.head_sha.clone(),
        source_repo_root: key.source_repo_root.clone(),
        epoch: key.epoch.clone(),
        blob_sha256: manifest.base_sqlite_sha256.clone(),
        base: base_rec,
        csr: csr_rec,
    };
    let ptr_path = donor_pointer_path(common_git_dir, &key.source_repo_root);
    write_atomic(&ptr_path, &serde_json::to_vec_pretty(&ptr)?)?;
    Ok(())
}

/// [`publish_base_snapshot`] without taking the bases lock, which the caller
/// holds; with `reuse` false an existing blob is replaced without being reused.
fn publish_base_snapshot_with(source_root: &Path, reuse: bool) -> Result<(PathBuf, BaseManifest)> {
    let source_canon = source_root
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", source_root.display()))?;
    let common_git_dir = registered_common_git_dir(&source_canon).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not a registered git checkout; refusing base snapshot publish",
            source_canon.display()
        )
    })?;
    let source_db = store_path(&source_canon);
    if !source_db.is_file() {
        bail!(
            "donor checkout {} has no devmap store at {}",
            source_canon.display(),
            source_db.display()
        );
    }
    let key = {
        let store = Store::open_read_only(&source_db)
            .with_context(|| format!("cannot read donor store {}", source_db.display()))?;
        if store.may_hold_older_text()? {
            bail!(
                "donor store {} may hold text an earlier version stored and this one withholds; \
                 run `devmap build` in {} first",
                source_db.display(),
                source_canon.display()
            );
        }
        if store.latest_generation_was_stripped()? {
            bail!(
                "donor store {} was unpacked from an archive without literals; run `devmap build` \
                 in {} first",
                source_db.display(),
                source_canon.display()
            );
        }
        let generation_id = store.latest_generation_id()?.ok_or_else(|| {
            anyhow::anyhow!(
                "donor store {} has no indexed generation",
                source_db.display()
            )
        })?;
        let head = store.latest_generation_head_sha()?.unwrap_or_default();
        let epoch = store.pending_watermark()?;
        let key = BaseKey::new(generation_id, &head, &source_canon, epoch.epoch())?;
        assert_donor_is_head_tree(&source_canon, &store, &key.head_sha)?;
        key
    };

    let blobs_dir = bases_blobs_dir(&common_git_dir);
    fs::create_dir_all(&blobs_dir)
        .with_context(|| format!("cannot create {}", blobs_dir.display()))?;

    if reuse {
        if let Some(existing) = try_reuse_donor_blob(&common_git_dir, &key) {
            return Ok(existing);
        }
    }

    let stage_dir = blobs_dir.join(blob_stage_dir_name(std::process::id(), now_unix_ms()));
    let _ = remove_readonly_tree(&stage_dir);
    fs::create_dir_all(&stage_dir)
        .with_context(|| format!("cannot create {}", stage_dir.display()))?;

    let staged_res = (|| -> Result<BaseManifest> {
        let staged_sqlite = stage_dir.join(BASE_SQLITE);
        stage_seed_healing_wal(&source_db, &staged_sqlite)?;
        prepare_immutable_snapshot(&staged_sqlite)?;
        // The donor may have been edited or rebuilt while it was staged:
        // re-ask both questions, and ask the staged copy what it holds.
        {
            let staged = Store::open_immutable_snapshot(&staged_sqlite, None)
                .context("staged base snapshot failed admission")?;
            let staged_gen = staged.latest_generation_id()?;
            let staged_head = staged.latest_generation_head_sha()?;
            if staged_gen != Some(key.generation_id)
                || staged_head.as_deref() != Some(key.head_sha.as_str())
                || staged.pending_watermark()?.epoch() != key.epoch
            {
                bail!(
                    "donor {} changed while its base was being staged (expected generation {} at {}, staged copy holds {:?} at {:?}); retry",
                    source_canon.display(),
                    key.generation_id,
                    key.head_sha,
                    staged_gen,
                    staged_head
                );
            }
        }
        assert_donor_is_clean_head(&source_canon, &key.head_sha)?;
        let sha256 = sha256_file_hex(&staged_sqlite)?;

        let src_csr = csr_path_for_store(&source_db);
        let staged_csr = csr_path_for_store(&staged_sqlite);
        // The donor's CSR is a base's too only if it is stamped with this
        // generation: a sidecar left by an earlier store at the donor's path
        // would be served as the base's graph. The sealed base is never
        // repaired, so one that fails the check leaves the base without a CSR.
        let csr_sha256 = match copy_donor_csr_checked(&src_csr, &staged_csr, key.generation_id)? {
            DonorCsr::Kept => {
                set_file_readonly(&staged_csr)?;
                Some(sha256_file_hex(&staged_csr)?)
            }
            DonorCsr::Absent | DonorCsr::Rejected { .. } => None,
        };

        let manifest = BaseManifest {
            format_version: STACK_FORMAT_VERSION,
            generation_id: key.generation_id,
            schema_version: CURRENT_SCHEMA_VERSION,
            source_repo_root: key.source_repo_root.clone(),
            head_sha: key.head_sha.clone(),
            epoch: key.epoch.clone(),
            created_at_unix_ms: now_unix_ms(),
            base_sqlite_sha256: sha256,
            csr_sha256,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        write_atomic(&stage_dir.join(MANIFEST), &manifest_bytes)?;
        set_file_readonly(&stage_dir.join(MANIFEST))?;
        Ok(manifest)
    })();

    let manifest = match staged_res {
        Ok(m) => m,
        Err(err) => {
            let _ = remove_readonly_tree(&stage_dir);
            return Err(err);
        }
    };

    let final_dir = base_blob_dir(&common_git_dir, &manifest.base_sqlite_sha256);
    if fs::symlink_metadata(&final_dir).is_ok() {
        if reuse {
            match verify_base_dir(&final_dir, &key) {
                Ok(existing) => {
                    let _ = remove_readonly_tree(&stage_dir);
                    let _ = write_donor_blob_pointer(&common_git_dir, &key, &final_dir, &existing);
                    return Ok((final_dir, existing));
                }
                Err(why) => {
                    note_replaced_base(&why);
                    if blob_files_match(&final_dir, &manifest) {
                        let _ = remove_readonly_tree(&stage_dir);
                        replace_blob_manifest(&final_dir, &manifest)?;
                        let _ =
                            write_donor_blob_pointer(&common_git_dir, &key, &final_dir, &manifest);
                        return Ok((final_dir, manifest));
                    }
                }
            }
        }
        remove_readonly_tree(&final_dir)
            .with_context(|| format!("cannot replace base blob {}", final_dir.display()))?;
    }

    match fs::rename(&stage_dir, &final_dir) {
        Ok(()) => {
            // A swap by rename now needs an explicit chmod first.
            set_dir_mode(&final_dir, 0o555)?;
            let _ = write_donor_blob_pointer(&common_git_dir, &key, &final_dir, &manifest);
            Ok((final_dir, manifest))
        }
        Err(err) => {
            let _ = remove_readonly_tree(&stage_dir);
            if fs::symlink_metadata(&final_dir).is_ok() {
                let existing = verify_base_dir(&final_dir, &key)?;
                let _ = write_donor_blob_pointer(&common_git_dir, &key, &final_dir, &existing);
                Ok((final_dir, existing))
            } else {
                Err(err).with_context(|| {
                    format!("cannot publish staged base blob to {}", final_dir.display())
                })
            }
        }
    }
}

/// Whether the blob at `dir` holds, sealed and with nothing beside them, the
/// files `manifest` describes, so that only its own manifest is wrong. A
/// `manifest.json` that is no regular file is left to a whole replacement.
fn blob_files_match(dir: &Path, manifest: &BaseManifest) -> bool {
    if fs::symlink_metadata(dir.join(MANIFEST)).is_ok_and(|meta| !meta.is_file()) {
        return false;
    }
    let check = || -> Result<bool> {
        let pinned = PinnedDir::open(dir, false)?;
        for suffix in SQLITE_SIDECARS {
            require_child_absent(&pinned, &format!("{BASE_SQLITE}{suffix}"), "published blob")?;
        }
        let holds = |name: &str, recorded: &str| -> Result<bool> {
            let file = open_sealed_child(&pinned, name, "published blob", None)?;
            Ok(sha256_of_open_file(&file)? == recorded)
        };
        if !holds(BASE_SQLITE, &manifest.base_sqlite_sha256)? {
            return Ok(false);
        }
        match &manifest.csr_sha256 {
            Some(recorded) => holds(BASE_CSR, recorded),
            None => require_child_absent(&pinned, BASE_CSR, "published blob").map(|()| true),
        }
    };
    check().unwrap_or(false)
}

/// Put `manifest` in place of the one in the published blob at `dir`, leaving
/// the files the lanes have open alone. Windows deletes no file that a reader's
/// SQLite connection holds, so replacing the whole blob for its manifest failed
/// there for as long as any lane was being read.
fn replace_blob_manifest(dir: &Path, manifest: &BaseManifest) -> Result<()> {
    let path = dir.join(MANIFEST);
    set_dir_mode(dir, 0o755)?;
    // Windows does not rename over a read-only file.
    if path.exists() {
        set_file_writable(&path)?;
    }
    write_atomic(&path, &serde_json::to_vec_pretty(manifest)?)
        .with_context(|| format!("cannot replace {}", path.display()))?;
    set_file_readonly(&path)?;
    set_dir_mode(dir, 0o555)
}

#[cfg(unix)]
fn set_dir_mode(dir: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
        .with_context(|| format!("cannot set mode {mode:04o} on {}", dir.display()))
}

#[cfg(not(unix))]
fn set_dir_mode(_dir: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// `file`'s sha256 and identity, read from its descriptor (never from a name).
fn file_record(file: &File, sha256: String) -> Result<FileRecord> {
    let meta = file.metadata().context("cannot stat an admitted file")?;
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
        // No device and inode here, and no portable change clock: a copy keeps
        // its length and (on Windows) its modification time, so without the
        // file id a swapped-in copy of the base was indistinguishable from it.
        // An unreadable id is an error, not a zero that two files could share.
        let (dev, ino, ino_hi) = devmap_extract::safe_fs::FileIdentity::of_file(file)
            .context("cannot read the file id of an admitted file")?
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

/// Refuse `file` unless it matches the admitted file: fast-path on identical
/// `(len, mtime_ns, ctime_ns, ino, dev, ino_hi)`. When the device, the inode or
/// the modification time changed (such as after a filesystem copy, archive
/// unpack, or VM rebuild), verify byte length and `sha256` content digest before
/// admitting. The inode alone does not tell a new file from the admitted one: a
/// filesystem may give a replacement the number of a file deleted before it. A
/// changed `ctime` with nothing else (a rename swap, a mode change) and any
/// length or content mismatch fail closed, as does a file that changes while it
/// is being hashed. This protects against accidents, not against intent: the
/// lease it compares against is plain JSON, and whoever can rewrite it and the
/// file can present a store of their choosing.
fn check_identity(file: &File, record: &FileRecord, what: &str, lease_path: &Path) -> Result<()> {
    let now = file_record(file, record.sha256.clone())?;
    if now == *record {
        return Ok(());
    }
    let same_inode = now.dev == record.dev && now.ino == record.ino && now.ino_hi == record.ino_hi;
    let rewritten = !same_inode || now.mtime_ns != record.mtime_ns;
    if rewritten && now.len == record.len {
        let Some(actual_sha) = sha256_while_unchanged(file, &now)? else {
            bail!(
                "the lane's {what} was replaced or modified after it was admitted \
                 (it changed while it was being hashed); {}",
                restack_hint(lease_path)
            );
        };
        if actual_sha == record.sha256 {
            return Ok(());
        }
        bail!(
            "the lane's {what} was replaced or modified after it was admitted \
             (recorded sha256 {}, now {}); {}",
            record.sha256,
            actual_sha,
            restack_hint(lease_path)
        );
    }
    bail!(
        "the lane's {what} was replaced or modified after it was admitted \
         (recorded len/mtime_ns/ctime_ns/ino/dev/ino_hi {:?}, now {:?}); {}",
        (
            record.len,
            record.mtime_ns,
            record.ctime_ns,
            record.ino,
            record.dev,
            record.ino_hi
        ),
        (
            now.len,
            now.mtime_ns,
            now.ctime_ns,
            now.ino,
            now.dev,
            now.ino_hi
        ),
        restack_hint(lease_path)
    );
}

/// Open `name` in `dir` by descriptor and refuse it unless it is sealed. With
/// `lease` (the lease path and the identity it recorded) the file must also be
/// the one the lease admitted; a cache entry has no lease and no hint.
fn open_sealed_child(
    dir: &PinnedDir,
    name: &str,
    what: &str,
    lease: Option<(&Path, &FileRecord)>,
) -> Result<File> {
    let hint = lease.map_or_else(String::new, |(path, _)| format!("; {}", restack_hint(path)));
    let file = dir
        .open_file(std::ffi::OsStr::new(name), Access::Read, Creation::Never)
        .with_context(|| format!("cannot open {name} ({what}){hint}"))?
        .try_clone()?;
    let sealed = if lease.is_some() {
        format!("the lane's {what}")
    } else {
        what.to_string()
    };
    require_sealed(&file, &sealed, lease.map(|(path, _)| path))?;
    if let Some((path, record)) = lease {
        check_identity(&file, record, what, path)?;
    }
    Ok(file)
}

/// Refuse a file anyone can write to: an immutable snapshot is `0444`. A lane's
/// own files name the recovery command (`lease_path`); a cache entry's do not.
fn require_sealed(file: &File, what: &str, lease_path: Option<&Path>) -> Result<()> {
    let meta = file
        .metadata()
        .with_context(|| format!("cannot stat {what}"))?;
    if !meta.is_file() {
        bail!("{what} is not a regular file");
    }
    // Off Unix there is no mode, only the read-only attribute, and the seal
    // sets it (`set_file_readonly`). Without this branch a writable base passed here and
    // was refused one layer down by the snapshot open, whose error the lane
    // wraps as "cannot open the lane's base snapshot": still refused, but no
    // longer saying the base had been made writable.
    #[cfg(not(unix))]
    if !meta.permissions().readonly() {
        bail!(
            "{what} is writable (the read-only attribute is clear); refusing to serve it as an \
             immutable snapshot{}",
            lease_path.map_or_else(String::new, |p| format!("; {}", restack_hint(p)))
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o222 != 0 {
            bail!(
                "{what} is writable (mode {:04o}); refusing to serve it as an immutable snapshot{}",
                meta.mode() & 0o7777,
                lease_path.map_or_else(String::new, |p| format!("; {}", restack_hint(p)))
            );
        }
    }
    Ok(())
}

const MAX_MANIFEST_BYTES: u64 = 1 << 20;

fn read_base_manifest(base_dir: &Path) -> Result<BaseManifest> {
    let manifest_path = base_dir.join(MANIFEST);
    let unreadable = || format!("cannot read base manifest {}", manifest_path.display());
    let file = fs::File::open(&manifest_path).with_context(unreadable)?;
    // A real manifest is under a kilobyte; refuse to slurp a hostile one.
    let mut raw = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .with_context(unreadable)?;
    parse_manifest(&raw, &manifest_path)
}

fn parse_manifest(raw: &[u8], manifest_path: &Path) -> Result<BaseManifest> {
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        bail!(
            "base manifest {} is larger than {MAX_MANIFEST_BYTES} bytes; refusing to read it",
            manifest_path.display()
        );
    }
    serde_json::from_slice(raw).with_context(|| {
        format!(
            "base manifest {} is legacy or malformed",
            manifest_path.display()
        )
    })
}

/// Compare a base's recorded identity with the one a caller expects. Never
/// returns `Ok` on a mismatch.
fn check_manifest_matches(manifest: &BaseManifest, expected: &BaseKey, dir: &Path) -> Result<()> {
    let mismatch = |field: &str, recorded: String, wanted: String| {
        anyhow::anyhow!(
            "base snapshot {} does not match its key: {field} is {recorded} but {wanted} was expected",
            dir.display()
        )
    };
    if manifest.format_version != STACK_FORMAT_VERSION {
        return Err(mismatch(
            "format_version",
            manifest.format_version.to_string(),
            STACK_FORMAT_VERSION.to_string(),
        ));
    }
    if manifest.schema_version != CURRENT_SCHEMA_VERSION {
        return Err(mismatch(
            "schema_version",
            manifest.schema_version.to_string(),
            CURRENT_SCHEMA_VERSION.to_string(),
        ));
    }
    if manifest.generation_id != expected.generation_id {
        return Err(mismatch(
            "generation_id",
            manifest.generation_id.to_string(),
            expected.generation_id.to_string(),
        ));
    }
    if manifest.head_sha != expected.head_sha {
        return Err(mismatch(
            "head_sha",
            manifest.head_sha.clone(),
            expected.head_sha.clone(),
        ));
    }
    if manifest.source_repo_root != expected.source_repo_root {
        return Err(mismatch(
            "source_repo_root",
            manifest.source_repo_root.clone(),
            expected.source_repo_root.clone(),
        ));
    }
    if manifest.epoch != expected.epoch {
        return Err(mismatch(
            "epoch",
            manifest.epoch.clone(),
            expected.epoch.clone(),
        ));
    }
    Ok(())
}

/// Reuse check for a cache entry that already exists under `expected`'s name,
/// run under the bases lock: the manifest's fields, and the recomputed sha256 of
/// each file it records. What the SQLite holds is checked at admission, which
/// reads it through descriptors; an entry that fails there is replaced once.
fn verify_base_dir(base_dir: &Path, expected: &BaseKey) -> Result<BaseManifest> {
    let manifest = read_base_manifest(base_dir)?;
    check_manifest_matches(&manifest, expected, base_dir)?;
    for (name, recorded) in [
        (BASE_SQLITE, Some(&manifest.base_sqlite_sha256)),
        (BASE_CSR, manifest.csr_sha256.as_ref()),
    ] {
        let Some(recorded) = recorded else { continue };
        let path = base_dir.join(name);
        let actual = sha256_file_hex(&path)?;
        if actual != *recorded {
            bail!(
                "{} fails its sha256 check: recorded {recorded} but the file hashes to {actual}",
                path.display()
            );
        }
    }
    Ok(manifest)
}

/// What a store's latest generation row holds, read from the store itself
/// (never through a caller's root override): what [`check_lease_matches_base`]
/// compares a lease's claims with. Provision-time admission
/// ([`check_store_holds_key`]) reads the store's own accessors instead.
struct StoredIdentity {
    generation: Option<u32>,
    head: Option<String>,
    root: Option<String>,
}

impl StoredIdentity {
    fn read(store: &Store) -> Result<Self> {
        Ok(Self {
            generation: store.latest_generation_id()?,
            head: store.latest_generation_head_sha()?,
            root: store.stored_latest_generation_repo_root()?,
        })
    }
}

/// Whether two spellings name one root, without needing either to exist. Used
/// only by [`check_lease_matches_base`]; provision-time admission keeps its own
/// stricter comparison in [`check_store_holds_key`]:
/// the longest existing ancestor of each is canonicalized (`/tmp` and
/// `/private/tmp` are one directory) and the rest kept as written. A donor
/// that was moved or deleted after provision still has one spelling.
fn same_root(a: &Path, b: &Path) -> bool {
    canonicalize_existing_prefix(a) == canonicalize_existing_prefix(b)
}

fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut head = path;
    loop {
        if let Ok(canon) = head.canonicalize() {
            return tail.iter().rev().fold(canon, |acc, part| acc.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                head = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Refuse a store whose latest generation, `HEAD`, root or creation epoch is not `key`'s.
fn check_store_holds_key(store: &Store, key: &BaseKey, what: &str) -> Result<()> {
    let root = store.latest_generation_repo_root()?;
    let root_matches = root.as_deref().is_some_and(|r| {
        Path::new(r).canonicalize().ok().as_deref() == Some(Path::new(&key.source_repo_root))
    });
    let (generation, head) = (
        store.latest_generation_id()?,
        store.latest_generation_head_sha()?,
    );
    let epoch = store.pending_watermark()?;
    if generation != Some(key.generation_id)
        || head.as_deref() != Some(key.head_sha.as_str())
        || !root_matches
        || epoch.epoch() != key.epoch
    {
        bail!(
            "{what} holds generation {generation:?} at {head:?} for {root:?} (store epoch {}), \
             not generation {} at {} for {} (store epoch {})",
            epoch.epoch(),
            key.generation_id,
            key.head_sha,
            key.source_repo_root,
            key.epoch
        );
    }
    Ok(())
}

/// The notice for a base whose numbers are not this build's, or `None`. A
/// check that could not run is a notice too.
fn base_numbers_notice(base: &Store, lease: &StackLease, worktree_root: &Path) -> Option<String> {
    use devmap_store::ResolverStamp;
    let checked = base
        .latest_generation_extraction_is_current()
        .and_then(|extraction| Ok((extraction, base.latest_generation_resolver_stamp()?)));
    let (what, newer) = match checked {
        Ok((true, ResolverStamp::Current)) => return None,
        Ok((extraction, resolver)) => {
            let mut what = Vec::new();
            if !extraction {
                what.push("its files were extracted by another version");
            }
            if resolver != ResolverStamp::Current {
                what.push(resolver.reason());
            }
            (what.join("; "), resolver == ResolverStamp::Newer)
        }
        Err(err) => (format!("they could not be read: {err:#}"), false),
    };
    let advice = if newer {
        "answer this lane with the devmap that built the base, or a newer one".to_string()
    } else {
        format!(
            "run `devmap build --manifest` in {}; {}",
            lease_text(&lease.source_repo_root),
            restack_hint(&stack_lease_path(worktree_root))
        )
    };
    Some(format!(
        "the lane's base has different extraction or resolver numbers than this build ({what}), so this answer mixes old and new results; {advice}"
    ))
}

/// Refuse a lease whose claims about its base disagree with the base's own
/// latest generation row: `generation_id`, `head_sha` and `source_repo_root`.
/// `check_identity` pins the file's stat tuple to the lease, but the lease is
/// plain JSON; without this a lease can say one thing while the store it admits
/// holds another, and `status` and every answer would carry the lease's word.
/// (The lease has no epoch, so unlike [`check_store_holds_key`] it checks none.)
///
/// One `SELECT` per field on the open connection: no git, no file hashing.
///
/// What is and is not verified about the base's sha256 (read from the code, not
/// assumed): it is computed at publish (`publish_base_snapshot`), re-checked
/// when a cache entry is reused (`verify_base_dir`), and recomputed at admission
/// (`admit_shared_blob`), which holds the blob to its key (generation, HEAD,
/// root, epoch) and to that sha256.
/// After that the lane's file is held to the lease by its stat tuple
/// (`check_identity`), at open and at `materialize_seeded_store`, which also
/// re-hashes the CSR sidecar (`verify_csr_content`). Those two hash a file again
/// only when its length is unchanged and its inode, device or modification time
/// is not (a copy, an archive unpack, a VM rebuild), and then admit it only if
/// it still has the recorded sha256. A file with the admitted stat tuple is not
/// read, which is what the hook's 400 ms budget needs (ruling ft-3abcc3b9 (c),
/// 2026-11-10: the stat identity pins the base bytes). Only provisioning always
/// hashes. Agreement between lease and store is consistency, not
/// authentication: whoever can rewrite both the lease and a sealed store can
/// still present a store of their choosing.
///
/// The root is compared by [`same_root`], which does not need the donor's path
/// to exist: the lane's base is its own clone and must open after the donor is
/// moved or deleted. Provision always writes a canonical absolute root, so a
/// lease root that is relative (no leading `/`, or a leading `.`) or has a `..`
/// component is refused before the comparison: `canonicalize` would resolve it
/// against the process's cwd. A non-leading `.` (`<root>/.`) is not refused:
/// `Path::components` normalises it away, so it resolves to the same root.
///
/// Every lease value this echoes goes through [`lease_text`].
fn check_lease_matches_base(
    store: &Store,
    lease: &StackLease,
    lease_path: &Path,
    wt_canon: &Path,
) -> Result<()> {
    let held = StoredIdentity::read(store)?;
    let mismatch = |field: &str, lease_says: &str, store_holds: String| {
        anyhow::anyhow!(
            "the stack lease does not match the lane's base snapshot: lease {field} is {} \
             but the base holds {}; {}",
            lease_text(lease_says),
            lease_text(&store_holds),
            restack_hint(lease_path)
        )
    };
    if held.generation != Some(lease.generation_id) {
        return Err(mismatch(
            "generation_id",
            &lease.generation_id.to_string(),
            format!("{:?}", held.generation),
        ));
    }
    if held.head.as_deref() != Some(lease.head_sha.as_str()) {
        return Err(mismatch(
            "head_sha",
            &lease.head_sha,
            format!("{:?}", held.head),
        ));
    }
    let claimed = Path::new(&lease.source_repo_root);
    let not_canonical_shape = !claimed.is_absolute()
        || claimed.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        });
    let portable_id_matches = lease.source_repo_id.as_deref().is_some_and(|lease_id| {
        registered_common_git_dir(wt_canon)
            .and_then(|common| read_portable_repo_id(&common))
            .as_deref()
            == Some(lease_id)
    });
    let root_matches = (!not_canonical_shape
        && held
            .root
            .as_deref()
            .is_some_and(|stored| same_root(Path::new(stored), claimed)))
        || (portable_id_matches && held.root.is_some());
    if !root_matches {
        return Err(mismatch(
            "source_repo_root",
            &lease.source_repo_root,
            format!("{:?}", held.root),
        ));
    }
    Ok(())
}

/// Longest lease value an error repeats, in bytes, before [`lease_text`] cuts it.
const LEASE_ECHO_BYTES: usize = 200;

/// A lease value made safe to put in an error: control and bidi characters
/// escaped, cut at [`LEASE_ECHO_BYTES`] with a marker naming the cut. The lease
/// is a plain file anyone with write access to the worktree can rewrite.
fn lease_text(text: &str) -> String {
    crate::bounded_text(text, LEASE_ECHO_BYTES)
}

/// The most a lease may weigh. A real lease is under a kilobyte (two paths, a
/// sha, three file records); anything past this is refused unread, with the
/// restack hint, like an oversized base manifest.
const MAX_LEASE_BYTES: u64 = 64 * 1024;

/// Read the lease file, never more than [`MAX_LEASE_BYTES`] of it.
fn read_lease_bytes(lease_path: &Path) -> Result<Vec<u8>> {
    let unreadable = || {
        format!(
            "cannot read stack lease {}; {}",
            lease_path.display(),
            restack_hint(lease_path)
        )
    };
    let file = fs::File::open(lease_path).with_context(unreadable)?;
    let mut raw = Vec::new();
    file.take(MAX_LEASE_BYTES + 1)
        .read_to_end(&mut raw)
        .with_context(unreadable)?;
    if raw.len() as u64 > MAX_LEASE_BYTES {
        bail!(
            "stack lease {} is larger than {MAX_LEASE_BYTES} bytes; refusing to read it; {}",
            lease_path.display(),
            restack_hint(lease_path)
        );
    }
    Ok(raw)
}

/// The files of a shared base whose bytes had the published sha256.
#[derive(Debug, PartialEq, Eq)]
struct AdmittedBase {
    sqlite: FileRecord,
    csr: Option<FileRecord>,
}

fn require_child_absent(dir: &PinnedDir, name: &str, what: &str) -> Result<()> {
    match dir.inspect_child(std::ffi::OsStr::new(name)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => bail!("{what} has an unexpected {name}"),
        Err(err) => bail!("cannot inspect {name} of {what}: {err}"),
    }
}

/// The record of `file`, once its bytes hash to `expected`. Hash and identity
/// are read from one descriptor, and the identity must be the same before and
/// after: bytes changed during the read would leave a record of a file nobody
/// hashed.
///
/// `hashed` is an earlier answer of this function. While `file` still has that
/// sha256 and identity it is not read again; anything else is hashed here.
fn verified_record(
    file: &File,
    expected: &str,
    hashed: Option<&FileRecord>,
    name: &str,
    what: &str,
) -> Result<FileRecord> {
    let before = file_record(file, expected.to_string())?;
    if hashed == Some(&before) {
        return Ok(before);
    }
    let Some(actual) = sha256_while_unchanged(file, &before)
        .with_context(|| format!("while hashing {name} of {what}"))?
    else {
        bail!("{name} of {what} changed while it was being hashed");
    };
    if actual != expected {
        bail!(
            "{name} of {what} fails its sha256 check: published as {expected} but it hashes to {actual}"
        );
    }
    Ok(before)
}

/// The sha256 of `file`'s bytes, or `None` when its identity is no longer
/// `before` once they have been read: bytes changed during the read would give
/// a sha256 of a file that never existed, or of one no longer there.
fn sha256_while_unchanged(file: &File, before: &FileRecord) -> Result<Option<String>> {
    let actual = sha256_of_open_file(file)?;
    let after = file_record(file, before.sha256.clone())?;
    Ok((after == *before).then_some(actual))
}

/// The records the donor's pointer names, and the blob they are in; nothing here
/// is verified. `None` when there is no readable pointer.
fn pointed_base(common_git_dir: &Path, source_repo_root: &str) -> Option<(PathBuf, AdmittedBase)> {
    let raw = fs::read(donor_pointer_path(common_git_dir, source_repo_root)).ok()?;
    let ptr: DonorBlobPointer = serde_json::from_slice(&raw).ok()?;
    if ptr.format_version != STACK_FORMAT_VERSION || !is_sha256_hex(&ptr.blob_sha256) {
        return None;
    }
    let files = AdmittedBase {
        sqlite: ptr.base,
        csr: ptr.csr,
    };
    Some((base_blob_dir(common_git_dir, &ptr.blob_sha256), files))
}

/// Hash the base the donor's pointer names, for [`admit_shared_blob`].
///
/// Called without the bases lock: hashing reads the whole base, and lanes set up
/// together would otherwise do that one after another, each waiting for the
/// lock. It decides nothing. Without the lock the blob can be replaced or
/// collected at any time, so admission holds these records to the file it opens;
/// `None` (no pointer, unreadable, wrong bytes) leaves the hashing, and the
/// error, to admission.
fn hash_pointed_base(common_git_dir: &Path, source_repo_root: &str) -> Option<AdmittedBase> {
    let (blob, files) = pointed_base(common_git_dir, source_repo_root)?;
    let dir = PinnedDir::open(&blob, false).ok()?;
    let hash = |name: &str, sha256: &str| {
        let file = open_sealed_child(&dir, name, &format!("published {name}"), None).ok()?;
        verified_record(&file, sha256, None, name, "the pointed base").ok()
    };
    Some(AdmittedBase {
        sqlite: hash(BASE_SQLITE, &files.sqlite.sha256)?,
        csr: match &files.csr {
            Some(csr) => Some(hash(BASE_CSR, &csr.sha256)?),
            None => None,
        },
    })
}

/// Admit one content-addressed shared blob in place (Format 3) with zero file
/// copies into the lane directory.
///
/// The blob directory is pinned with `O_DIRECTORY|O_NOFOLLOW`, checked for
/// absent SQLite sidecars, each file is opened relative to it and verified
/// sealed (`0444`), and the open SQLite handle is checked against `key`
/// (generation, `HEAD`, donor root, epoch). Then each file is hashed through that
/// same descriptor and must have the sha256 the publisher computed
/// ([`verified_record`]), so a file swapped in after publish is refused even
/// when it carries the donor's own key. That reads the whole base once per
/// provision; `hashed` carries that reading when it was done before the bases lock
/// was taken ([`hash_pointed_base`]). The resulting [`FileRecord`]s pin the exact
/// inode/device/size/timestamps of the shared immutable blob, so a later open of
/// an unchanged blob validates descriptor identity in O(1) without rehashing
/// (see [`check_identity`] for a changed one). Like that check, this protects
/// against accidents, not against intent: whoever can rewrite what it compares
/// against can present a store of their choosing.
fn admit_shared_blob(
    entry: &Path,
    key: &BaseKey,
    published: &BaseManifest,
    hashed: Option<&AdmittedBase>,
) -> Result<AdmittedBase> {
    let dir = PinnedDir::open(entry, false)
        .with_context(|| format!("cannot pin published base blob {}", entry.display()))?;
    let what = format!("published base blob {}", entry.display());
    for suffix in SQLITE_SIDECARS {
        require_child_absent(&dir, &format!("{BASE_SQLITE}{suffix}"), &what)?;
    }
    let open_entry = |name: &str| open_sealed_child(&dir, name, &format!("published {name}"), None);
    let sqlite_file = open_entry(BASE_SQLITE)?;
    let sqlite_path = entry.join(BASE_SQLITE);
    {
        let admitted = Store::open_immutable_snapshot_file(&sqlite_file, &sqlite_path, None)
            .context("the shared base blob failed admission")?;
        check_store_holds_key(&admitted, key, &what)
            .context("the shared base blob changed while it was being admitted")?;
    }
    let sqlite_record = verified_record(
        &sqlite_file,
        &published.base_sqlite_sha256,
        hashed.map(|base| &base.sqlite),
        BASE_SQLITE,
        &what,
    )?;

    let csr_record = match &published.csr_sha256 {
        Some(expected) => {
            let csr_file = open_entry(BASE_CSR)?;
            let hashed = hashed.and_then(|base| base.csr.as_ref());
            Some(verified_record(
                &csr_file, expected, hashed, BASE_CSR, &what,
            )?)
        }
        None => {
            require_child_absent(&dir, BASE_CSR, &what)?;
            None
        }
    };
    Ok(AdmittedBase {
        sqlite: sqlite_record,
        csr: csr_record,
    })
}

const GIT_BOUNDS: devmap_extract::subprocess::Bounds = devmap_extract::subprocess::Bounds {
    deadline: std::time::Duration::from_secs(10),
    stdout_cap: 8 * 1024 * 1024,
    stderr_cap: 64 * 1024,
};

/// Run git in `root` under bounds. Every failure (spawn, deadline, non-success,
/// output cap) is an `Err`: a git that could not answer must never read as an
/// empty change set.
pub(crate) fn run_git_checked(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_git_within(root, args, GIT_BOUNDS.deadline)
}

/// [`run_git_checked`] with the wall-clock bound named, capped at the default.
fn run_git_within(root: &Path, args: &[&str], deadline: std::time::Duration) -> Result<Vec<u8>> {
    use devmap_extract::subprocess::{git, run_bounded};
    let bounds = devmap_extract::subprocess::Bounds {
        deadline: deadline.min(GIT_BOUNDS.deadline),
        ..GIT_BOUNDS
    };
    let mut cmd = git(root, args.iter().copied())
        .map_err(|e| anyhow::anyhow!("git {args:?} in {}: {e}", root.display()))?;
    let out = run_bounded(&mut cmd, bounds)
        .map_err(|e| anyhow::anyhow!("git {args:?} in {}: {e}", root.display()))?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed in {} ({}): {}",
            root.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    if out.stdout_truncated {
        bail!(
            "git {args:?} in {} produced more than {} bytes; the answer would be incomplete",
            root.display(),
            GIT_BOUNDS.stdout_cap
        );
    }
    Ok(out.stdout)
}

fn git_head_sha(root: &Path) -> Result<String> {
    let out = run_git_checked(root, &["rev-parse", "HEAD"])?;
    let head = String::from_utf8(out)
        .map_err(|_| anyhow::anyhow!("git rev-parse HEAD in {} is not UTF-8", root.display()))?
        .trim()
        .to_string();
    if !is_commit_sha(&head) {
        bail!("git rev-parse HEAD in {} returned {head:?}", root.display());
    }
    Ok(head)
}

/// Repository-relative paths `git status` lists in `root`, tracked and
/// untracked, with rename and copy origins. A non-UTF-8 path is an `Err`.
fn git_status_paths(root: &Path) -> Result<BTreeSet<String>> {
    git_status_paths_within(root, GIT_BOUNDS.deadline)
}

fn git_status_paths_within(root: &Path, deadline: std::time::Duration) -> Result<BTreeSet<String>> {
    let out = run_git_within(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        deadline,
    )?;
    if !out.is_empty() && out.last() != Some(&0) {
        bail!(
            "git status in {} returned output that is not NUL-terminated porcelain: {:?}",
            root.display(),
            String::from_utf8_lossy(&out[..out.len().min(80)])
        );
    }
    let mut paths = BTreeSet::new();
    let mut entries = out.split(|&b| b == 0);
    while let Some(entry) = entries.next() {
        if entry.is_empty() {
            continue;
        }
        let is_code = |b: u8| {
            matches!(
                b,
                b' ' | b'M' | b'T' | b'A' | b'D' | b'R' | b'C' | b'U' | b'?' | b'!'
            )
        };
        if entry.len() < 4 || !is_code(entry[0]) || !is_code(entry[1]) || entry[2] != b' ' {
            bail!(
                "git status in {} returned a line that is not porcelain v1 ({:?})",
                root.display(),
                String::from_utf8_lossy(&entry[..entry.len().min(80)])
            );
        }
        let status = &entry[..2];
        paths.insert(status_path(root, &entry[3..])?);
        if status.contains(&b'R') || status.contains(&b'C') {
            let orig = entries.next().ok_or_else(|| {
                anyhow::anyhow!(
                    "git status in {} lists a rename with no origin path",
                    root.display()
                )
            })?;
            paths.insert(status_path(root, orig)?);
        }
    }
    Ok(paths)
}

fn status_path(root: &Path, raw: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        anyhow::anyhow!(
            "git lists a non-UTF-8 path in {} ({:?}); it cannot be tracked in a stacked delta",
            root.display(),
            String::from_utf8_lossy(raw)
        )
    })?;
    normalize_rel_path(text)
}

fn is_tool_state_path(path: &str) -> bool {
    path == ".devmap"
        || path == ".devcouncil"
        || path.starts_with(".devmap/")
        || path.starts_with(".devcouncil/")
}

#[derive(Debug, Default, Deserialize)]
struct LegacyBaseStoreRef {
    #[serde(default)]
    anchor_repo_root: Option<String>,
    #[serde(default, alias = "base_store_path", alias = "base_sqlite_path")]
    anchor_db_path: Option<String>,
}

/// Inspect `<worktree_root>/<state>/codeintel/base_store_ref.json` (if present)
/// and return the registered anchor checkout root it names when that checkout
/// is a different registered worktree of the same repository and has a store.
/// A hint for the refusal's upgrade command: it only reads, and every failure
/// is "no hint", never a reason to trust the pointer.
pub fn legacy_base_store_anchor_root(worktree_root: &Path) -> Option<PathBuf> {
    let ref_path = find_legacy_base_store_ref(worktree_root)?;
    let meta = fs::symlink_metadata(&ref_path).ok()?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    let raw = fs::read_to_string(&ref_path).ok()?;
    let parsed: LegacyBaseStoreRef = serde_json::from_str(&raw).ok()?;
    let anchor_raw = parsed
        .anchor_repo_root
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            parsed
                .anchor_db_path
                .filter(|s| !s.trim().is_empty())
                .and_then(|p| repo_root_from_store(Path::new(&p)))
        })?;
    let anchor_canon = anchor_raw.canonicalize().ok()?;
    let wt_canon = worktree_root.canonicalize().ok()?;
    if anchor_canon == wt_canon || !same_registered_repo(&anchor_canon, &wt_canon) {
        return None;
    }
    store_path(&anchor_canon).is_file().then_some(anchor_canon)
}

/// Fail closed on a retired `base_store_ref.json` pointer without writing or
/// upgrading anything on a read. A lane that has a store or a lease is served
/// by those, so the pointer is moot and this answers `Ok`.
pub fn refuse_legacy_base_store_ref(worktree_root: &Path) -> Result<()> {
    let wt_canon = worktree_root
        .canonicalize()
        .unwrap_or_else(|_| worktree_root.to_path_buf());
    if store_path(&wt_canon).is_file() || stack_lease_path(&wt_canon).is_file() {
        return Ok(());
    }
    let Some(ref_path) = find_legacy_base_store_ref(&wt_canon) else {
        return Ok(());
    };
    let donor_hint = legacy_base_store_anchor_root(&wt_canon)
        .or_else(|| main_checkout_of(&wt_canon))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<main>".to_string());
    bail!(
        "retired legacy worktree pointer {} is no longer accepted on read; \
         run `devmap seed --stacked --from {donor_hint}` (or `devmap build --manifest`) to upgrade",
        ref_path.display()
    )
}

/// Refuse unless `source`'s `HEAD` is `expected_head` and its tracked and
/// untracked files are clean against it (tool-owned state excepted).
fn assert_donor_is_clean_head(source: &Path, expected_head: &str) -> Result<()> {
    let remedy = format!(
        "commit or stash in {}, run devmap build there, or pass --from a clean checkout",
        source.display()
    );
    let head = git_head_sha(source)?;
    if head != expected_head {
        bail!(
            "donor {} is at HEAD {head} but its index was built at {expected_head}; {remedy}",
            source.display()
        );
    }
    let dirty: Vec<String> = git_status_paths(source)?
        .into_iter()
        .filter(|p| !is_tool_state_path(p))
        .collect();
    if !dirty.is_empty() {
        let shown: Vec<&str> = dirty.iter().take(8).map(String::as_str).collect();
        bail!(
            "donor {} has {} uncommitted path(s) ({}{}); a stacked base must equal HEAD's tree; {remedy}",
            source.display(),
            dirty.len(),
            shown.join(", "),
            if dirty.len() > shown.len() { ", ..." } else { "" }
        );
    }
    Ok(())
}

/// The three facts that together mean "the base's indexed content is `HEAD`'s
/// tree": the donor is clean against `HEAD`, its latest generation matches the
/// working tree, and that generation's `head_sha` is `HEAD`.
fn assert_donor_is_head_tree(source: &Path, store: &Store, generation_head: &str) -> Result<()> {
    let remedy = format!(
        "commit or stash in {}, run devmap build there, or pass --from a clean checkout",
        source.display()
    );
    assert_donor_is_clean_head(source, generation_head)?;
    match store.latest_generation_repo_root()? {
        Some(root) if Path::new(&root).canonicalize().ok().as_deref() == Some(source) => {}
        other => bail!(
            "donor store at {} was indexed for {other:?}, not for this checkout; {remedy}",
            source.display()
        ),
    }
    // Asked the same way with or without the parsing frontend: the comparison
    // is a scan and a manifest pass, and neither reaches a grammar.
    match store.latest_generation_matches_working_tree() {
        Ok(true) => Ok(()),
        Ok(false) => bail!(
            "donor {} has changed since its index was built (the latest generation does not match the working tree); {remedy}",
            source.display()
        ),
        Err(err) => bail!(
            "cannot confirm donor {}'s index matches its working tree: {err}; {remedy}",
            source.display()
        ),
    }
}

/// Provision a Glean-style stacked worktree lane at `worktree_root` backed by
/// `source_root`'s base snapshot (`P2.1`, `P2.2`, Critique 1).
///
/// Under the bases lock for its whole run: publish (or reuse) the cache entry,
/// admit it into the lane's private `stack/` directory through pinned
/// descriptors, and only then write the lease. Re-provisioning replaces the
/// lane's previous lease and base; a lane that has its own store is refused.
///
/// Collects nothing: [`provision_stacked_worktree_with_gc`] is the same
/// provision followed by a bounded collection of the shared cache.
pub fn provision_stacked_worktree(source_root: &Path, worktree_root: &Path) -> Result<StackLease> {
    provision_stacked_worktree_with_gc(source_root, worktree_root, None).map(|(lease, _)| lease)
}

/// [`provision_stacked_worktree`], then, when `gc_policy` is given and the
/// lease is written, one collection of `<common_git_dir>/devmap/bases/` under
/// the bases lock provision already holds (so it waits on nobody), bounded by
/// the policy and never removing the entry this provision admitted.
///
/// The collection cannot fail the provision: its outcome comes back beside
/// the lease, an error included, for the caller to report.
pub fn provision_stacked_worktree_with_gc(
    source_root: &Path,
    worktree_root: &Path,
    gc_policy: Option<&GcBasesPolicy>,
) -> Result<(StackLease, Option<Result<GcBasesReport>>)> {
    let source_canon = source_root
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", source_root.display()))?;
    let wt_canon = worktree_root
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", worktree_root.display()))?;
    if !same_registered_repo(&source_canon, &wt_canon) {
        bail!(
            "refusing stacked provisioning: {} and {} are not registered worktrees of the same repository",
            source_canon.display(),
            wt_canon.display()
        );
    }
    let lane_store = store_path(&wt_canon);
    if fs::symlink_metadata(&lane_store).is_ok() {
        bail!(
            "refusing stacked provisioning: {} already has its own store {}; a stacked lane has none \
             (remove the store to stack it, or keep using it as a plain worktree)",
            wt_canon.display(),
            lane_store.display()
        );
    }

    let common_git_dir = registered_common_git_dir(&source_canon).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not a registered git checkout; refusing stacked provisioning",
            source_canon.display()
        )
    })?;
    // A lane that already has a delta may be mid-sync: wait for that writer
    // before touching the lane, and before the bases lock (delta, then bases).
    let _delta_lock = if stack_delta_path(&wt_canon).exists() {
        Some(lock_delta_writer_at(&wt_canon, Store::WRITER_LOCK_WAIT)?)
    } else {
        None
    };
    // One that another extractor wrote may hold text this one withholds, and
    // the next sync makes it again from the files.
    let delta_is_outdated = delta_is_outdated(&stack_delta_path(&wt_canon))?;
    let donor = source_canon.to_string_lossy();
    let mut hashed = hash_pointed_base(&common_git_dir, &donor);
    let bases_lock = lock_bases(&common_git_dir, BASES_LOCK_WAIT)?;
    // Another lane may have published the base while this one waited. Hash that
    // one without the lock too, once; after that admission hashes what differs.
    let published_meanwhile = pointed_base(&common_git_dir, &donor)
        .is_some_and(|(_, files)| hashed.as_ref() != Some(&files));
    let _bases_lock = if published_meanwhile {
        drop(bases_lock);
        hashed = hash_pointed_base(&common_git_dir, &donor);
        lock_bases(&common_git_dir, BASES_LOCK_WAIT)?
    } else {
        bases_lock
    };
    let (published, manifest) = publish_base_snapshot_with(&source_canon, true)?;
    let key = BaseKey::of_manifest(&manifest)?;

    let final_stack = stack_dir(&wt_canon);
    let lease_path = stack_lease_path(&wt_canon);

    // Everything that can fail comes before the lease: a failed provision must
    // not leave a leased lane behind a non-zero exit. `delta.sqlite` is not
    // created here either; only a sync or a build creates it.
    let (manifest, key, admitted) =
        match admit_shared_blob(&published, &key, &manifest, hashed.as_ref()) {
            Ok(admitted) => (manifest, key, admitted),
            Err(first) => {
                // The cached blob failed admission (corrupt or stale): replace it
                // once under the bases lock and admit the fresh blob.
                note_replaced_base(&first);
                let (entry, verified) = publish_base_snapshot_with(&source_canon, false)?;
                let fresh_key = BaseKey::of_manifest(&verified)?;
                let admitted = admit_shared_blob(&entry, &fresh_key, &verified, None)
                    .with_context(|| {
                        format!(
                            "the replacement cache blob was refused too (first refusal: {first:#})"
                        )
                    })?;
                (verified, fresh_key, admitted)
            }
        };
    seed_derived_artifacts_and_reuse_caches(&source_canon, &wt_canon)?;

    let leased_at_unix_ms = now_unix_ms();
    let blob_sha256 = manifest.base_sqlite_sha256.clone();
    let lease = StackLease {
        format_version: STACK_FORMAT_VERSION,
        generation_id: key.generation_id,
        head_sha: key.head_sha.clone(),
        source_repo_root: key.source_repo_root.clone(),
        source_repo_id: read_portable_repo_id(&common_git_dir),
        base_blob_sha256: Some(blob_sha256.clone()),
        common_git_dir: Some(common_git_dir.to_string_lossy().into_owned()),
        base: admitted.sqlite,
        csr: admitted.csr,
        worktree_root: wt_canon.to_string_lossy().into_owned(),
        worktree_rel_path: Some(relative_worktree_path(&source_canon, &wt_canon)),
        leased_at_unix_ms,
        rebases_after_dirty_files: DEFAULT_REBASE_DIRTY_FILES,
        rebases_after_delta_bytes: DEFAULT_REBASE_DELTA_BYTES,
    };
    let registry_record = BaseLeaseRecord {
        format_version: STACK_FORMAT_VERSION,
        worktree_root: wt_canon.to_string_lossy().into_owned(),
        blob_sha256,
        generation_id: key.generation_id,
        head_sha: key.head_sha.clone(),
        source_repo_root: key.source_repo_root.clone(),
        leased_at_unix_ms,
    };
    let reg_dir = bases_leases_dir(&common_git_dir);
    let reg_path = lease_registry_path(&common_git_dir, &wt_canon);

    let placed = (|| -> Result<()> {
        fs::create_dir_all(&reg_dir)
            .with_context(|| format!("cannot create {}", reg_dir.display()))?;
        // Register the active lease under the bases lock BEFORE placing the
        // lane's stack_lease.json so no GC sweep can ever race and evict the blob.
        write_atomic(&reg_path, &serde_json::to_vec_pretty(&registry_record)?)
            .map(|_| ())
            .with_context(|| format!("cannot write lease registry {}", reg_path.display()))?;
        // Remove any previous lease and any legacy Format-2 private `stack/` dir.
        remove_lease_and_base(&lease_path, &final_stack)?;
        write_atomic(&lease_path, &serde_json::to_vec_pretty(&lease)?)
            .map(|_| ())
            .with_context(|| format!("cannot write the lease {}", lease_path.display()))
            .inspect_err(|_| {
                let _ = fs::remove_file(&reg_path);
            })
    })();
    if let Err(err) = placed {
        return Err(err.context(restack_hint(&lease_path)));
    }
    if delta_is_outdated {
        discard_staged(&stack_delta_path(&wt_canon));
    }
    let gc = gc_policy.map(|policy| {
        let policy = GcBasesPolicy {
            protected_key: Some(key.clone()),
            ..policy.clone()
        };
        collect_bases_locked(&common_git_dir, &policy)
    });
    Ok((lease, gc))
}

/// Clone warm derived artifacts (`repo_map.json`, `code_graph.json`,
/// `compact_code_graph.json`) and any `resolution-reuse-*` directory from
/// `source_root` to `worktree_root` without copying `<db>.artifacts.json` (`F9`).
pub fn seed_derived_artifacts_and_reuse_caches(
    source_root: &Path,
    worktree_root: &Path,
) -> Result<()> {
    crate::artifacts::remove_own_exports(worktree_root)?;
    let _ = seed_artifact(&repo_map_path(source_root), &repo_map_path(worktree_root))?;
    let _ = seed_artifact(
        &code_graph_path(source_root),
        &code_graph_path(worktree_root),
    )?;
    let _ = seed_artifact(
        &compact_code_graph_path(source_root),
        &compact_code_graph_path(worktree_root),
    )?;
    let src_state = state_dir(source_root);
    let dst_state = state_dir(worktree_root);
    if let Ok(entries) = fs::read_dir(&src_state) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str() {
                if s.starts_with("resolution-reuse-") && entry.path().is_dir() {
                    let _ = seed_reuse_directory(&entry.path(), &dst_state.join(s))?;
                }
            }
        }
    }
    Ok(())
}

/// Collect `<common_git_dir>/devmap/bases/` under [`GcBasesPolicy::default`]:
/// superseded generations (the newest of each live donor stays), every entry
/// of a donor checkout that is gone, entries past the age or byte bound, and
/// staging directories no publisher is writing.
///
/// No lease is read. A lane serves its own private clone, so no entry here is
/// ever "in use" and GC of a lane's source entry cannot affect the lane.
pub fn gc_unused_bases(common_git_dir: &Path) -> Result<GcBasesReport> {
    gc_bases_with_policy(common_git_dir, &GcBasesPolicy::default())
}

/// [`gc_unused_bases`] with the lock wait named, so a held lock is a testable
/// refusal rather than a minute's wait.
pub fn gc_unused_bases_waiting(
    common_git_dir: &Path,
    wait: std::time::Duration,
) -> Result<GcBasesReport> {
    gc_bases_with_policy(
        common_git_dir,
        &GcBasesPolicy {
            lock_wait: wait,
            ..GcBasesPolicy::default()
        },
    )
}

/// One collection under `policy`, failing closed: a held lock past
/// `policy.lock_wait` is an error, and so is any entry that could not be
/// judged or removed (after the rest of the pass has run).
pub fn gc_bases_with_policy(
    common_git_dir: &Path,
    policy: &GcBasesPolicy,
) -> Result<GcBasesReport> {
    let Some(common_canon) = bases_common_dir(common_git_dir)? else {
        return Ok(GcBasesReport::default());
    };
    let _bases_lock = lock_bases(&common_canon, policy.lock_wait)?;
    let report = collect_bases_locked(&common_canon, policy)?;
    if !report.failures.is_empty() {
        bail!(
            "base snapshot collection under {} removed {} entr{} but could not finish: {}",
            bases_root_dir(&common_canon).display(),
            report.removed_generations.len() + report.removed_stale_stages,
            if report.removed_generations.len() + report.removed_stale_stages == 1 {
                "y"
            } else {
                "ies"
            },
            report.failures.join("; ")
        );
    }
    Ok(report)
}

/// One collection for a caller that must not be held up or failed by it (an
/// automatic pass): another holder of the bases lock past `policy.lock_wait`
/// is `skipped_due_to_lock`, and an entry that could not be judged or removed
/// is a line in `failures`. Anything else (the directory unreadable, the lock
/// impossible to take) is still an error.
pub fn gc_bases_best_effort(
    common_git_dir: &Path,
    policy: &GcBasesPolicy,
) -> Result<GcBasesReport> {
    let Some(common_canon) = bases_common_dir(common_git_dir)? else {
        return Ok(GcBasesReport::default());
    };
    let _bases_lock = match lock_bases(&common_canon, policy.lock_wait) {
        Ok(lock) => lock,
        Err(err) if err.downcast_ref::<devmap_store::WriterLockHeld>().is_some() => {
            return Ok(GcBasesReport {
                skipped_due_to_lock: true,
                ..GcBasesReport::default()
            });
        }
        Err(err) => return Err(err),
    };
    collect_bases_locked(&common_canon, policy)
}

/// The canonical common git dir, or `None` when it has no `devmap/bases/`.
fn bases_common_dir(common_git_dir: &Path) -> Result<Option<PathBuf>> {
    let common_canon = common_git_dir
        .canonicalize()
        .with_context(|| format!("cannot canonicalize {}", common_git_dir.display()))?;
    match fs::symlink_metadata(bases_root_dir(&common_canon)) {
        Ok(meta) if meta.is_dir() => Ok(Some(common_canon)),
        Ok(_) => bail!(
            "{} is not a directory",
            bases_root_dir(&common_canon).display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err)
            .with_context(|| format!("cannot inspect {}", bases_root_dir(&common_canon).display())),
    }
}

/// Why a published entry is collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Eviction {
    /// Its donor checkout is no longer a registered checkout of the repository.
    Orphaned,
    /// A newer generation of the same donor is published.
    Superseded,
    /// Older than `max_age`.
    Expired,
    /// The oldest left when the entries kept exceed `max_bytes`.
    OverBudget,
}

struct PublishedEntry {
    gen_id: u32,
    src8: String,
    name: String,
    path: PathBuf,
    bytes: u64,
    created_at_unix_ms: u64,
    orphaned: bool,
    protected: bool,
    leased: bool,
    is_cas_blob: bool,
    eviction: Option<Eviction>,
}

/// Inspect `<common_canon>/devmap/bases/leases/` under the bases lock:
/// validate each registered worktree via git and verify its `stack_lease.json`
/// still points at the recorded blob (and has not been superseded by a standalone
/// `devmap.sqlite`). Expire and delete dead/invalid lease files; return the set
/// of actively leased blob SHA-256 digests.
fn scan_and_expire_leases_locked(
    common_canon: &Path,
    report: &mut GcBasesReport,
) -> HashSet<String> {
    let mut active_blobs = HashSet::new();
    let leases_dir = bases_leases_dir(common_canon);
    let entries = match fs::read_dir(&leases_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return active_blobs,
        Err(err) => {
            report.failures.push(format!(
                "cannot read lease registry {}: {err}",
                leases_dir.display()
            ));
            return active_blobs;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                report.failures.push(format!(
                    "cannot read entry in {}: {err}",
                    leases_dir.display()
                ));
                continue;
            }
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report
                    .failures
                    .push(format!("cannot inspect {}: {err}", path.display()));
                continue;
            }
        };
        if !meta.is_file() {
            continue;
        }
        let is_json = path.extension().and_then(|e| e.to_str()) == Some("json");
        if !is_json {
            continue;
        }
        let parsed: Option<BaseLeaseRecord> = fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok());
        let Some(rec) = parsed else {
            if fs::remove_file(&path).is_ok() {
                report.removed_expired_leases += 1;
            }
            continue;
        };
        if !is_sha256_hex(&rec.blob_sha256) {
            if fs::remove_file(&path).is_ok() {
                report.removed_expired_leases += 1;
            }
            continue;
        }
        let wt_path = Path::new(&rec.worktree_root);
        let worktree_gone = match donor_is_gone(wt_path, common_canon) {
            Ok(gone) => gone,
            Err(err) => {
                report.failures.push(format!(
                    "cannot tell whether leased worktree {} still exists: {err:#}",
                    wt_path.display()
                ));
                // Fail closed (keep blob pinned) when inspection fails with an I/O error.
                active_blobs.insert(rec.blob_sha256);
                continue;
            }
        };
        if worktree_gone && is_locked_git_worktree(wt_path, common_canon) {
            // A locked git worktree may be temporarily unmounted; keep its blob pinned.
            active_blobs.insert(rec.blob_sha256);
            continue;
        }
        let still_leased = !worktree_gone
            && !store_path(wt_path).is_file()
            && StackLease::read_from(&stack_lease_path(wt_path))
                .ok()
                .is_some_and(|l| {
                    l.format_version == STACK_FORMAT_VERSION
                        && l.base_blob_sha256.as_deref() == Some(rec.blob_sha256.as_str())
                });
        if still_leased {
            active_blobs.insert(rec.blob_sha256);
        } else {
            match fs::remove_file(&path) {
                Ok(()) => report.removed_expired_leases += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => report.failures.push(format!(
                    "cannot remove expired lease {}: {err}",
                    path.display()
                )),
            }
        }
    }
    active_blobs
}

/// Remove donor pointers whose target blob no longer exists on disk.
fn prune_stale_donor_pointers(common_canon: &Path) {
    let donors_dir = bases_donors_dir(common_canon);
    let Ok(entries) = fs::read_dir(&donors_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let stale = fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<DonorBlobPointer>(&raw).ok())
            .is_none_or(|ptr| !base_blob_dir(common_canon, &ptr.blob_sha256).is_dir());
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The collection itself. The caller holds the bases lock, and that is the
/// safety argument for every removal here:
///
/// - Provision and [`publish_base_snapshot`] hold the same lock from before
///   they create a `.stage-*` directory until it is renamed into place and the
///   worktree lease is registered in `leases/`.
/// - Active Format-3 worktree leases under `<common_git_dir>/devmap/bases/leases/`
///   are validated against git worktree registration before any blob in
///   `blobs/<sha256>/` may be evicted. Blobs referenced by live leases are
///   exempt from all evictions; blobs that are a live donor's newest generation
///   are exempt from `Eviction::OverBudget`.
/// - Legacy Format-2 `gen-<G>-<head12>-<src8>` directories directly under
///   `bases/` are also collected for backwards compatibility.
/// - Work is bounded: at most [`MAX_GC_SCAN_ENTRIES`] entries are read, and
///   removals stop at `max_removals` or `time_budget`, the rest counted in
///   `deferred`.
fn collect_bases_locked(common_canon: &Path, policy: &GcBasesPolicy) -> Result<GcBasesReport> {
    let started = Instant::now();
    let bases_dir = bases_root_dir(common_canon);
    let mut report = GcBasesReport::default();
    let own_pid = std::process::id();
    let now_ms = now_unix_ms();
    let protected_name = policy.protected_key.as_ref().map(BaseKey::dir_name);

    let active_leased_blobs = scan_and_expire_leases_locked(common_canon, &mut report);

    let mut published: Vec<PublishedEntry> = Vec::new();
    let mut stale_stages: Vec<(PathBuf, u64)> = Vec::new();
    let mut scanned = 0usize;

    // 1. Scan legacy `gen-<G>-<head12>-<src8>` and `.stage-*` entries directly under `bases/`.
    let entries =
        fs::read_dir(&bases_dir).with_context(|| format!("cannot read {}", bases_dir.display()))?;
    for entry in entries {
        if scanned >= MAX_GC_SCAN_ENTRIES {
            report.scan_truncated = true;
            break;
        }
        scanned += 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                report.failures.push(format!(
                    "cannot read an entry of {}: {err}",
                    bases_dir.display()
                ));
                continue;
            }
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report
                    .failures
                    .push(format!("cannot inspect {}: {err}", path.display()));
                continue;
            }
        };
        // `symlink_metadata` answers for a symlink itself: never a directory.
        if !meta.is_dir() {
            continue;
        }
        if let Some((gen_id, src8)) = parse_base_dir_name(name) {
            let manifest = read_base_manifest(&path)
                .ok()
                .filter(|m| sha256_str_hex(&m.source_repo_root)[..8] == src8);
            let created_at_unix_ms = manifest
                .as_ref()
                .map_or_else(|| mtime_unix_ms(&meta), |m| m.created_at_unix_ms);
            // An entry whose manifest is unreadable, or names another donor than
            // its directory does, cannot be called orphaned; the other rules
            // still apply to it by name.
            let orphaned = match &manifest {
                Some(m) if policy.reclaim_orphaned_donors => {
                    match donor_is_gone(Path::new(&m.source_repo_root), common_canon) {
                        Ok(gone) => gone,
                        Err(err) => {
                            report.failures.push(format!(
                                "cannot tell whether the donor of {} still exists: {err:#}",
                                path.display()
                            ));
                            false
                        }
                    }
                }
                _ => false,
            };
            let (bytes, size_failure) = dir_size_bytes(&path);
            if let Some(failure) = size_failure {
                report.failures.push(failure);
            }
            published.push(PublishedEntry {
                gen_id,
                src8,
                protected: protected_name.as_deref() == Some(name),
                name: name.to_string(),
                path,
                bytes,
                created_at_unix_ms,
                orphaned,
                leased: false,
                is_cas_blob: false,
                eviction: None,
            });
        } else if let Some((pid, created_ms)) = parse_stage_dir_name(name) {
            let owner_gone = pid != own_pid && !devmap_store::seed::process_is_alive(pid);
            let past_grace = policy.stage_grace_window.is_some_and(|grace| {
                u128::from(now_ms.saturating_sub(created_ms)) >= grace.as_millis()
            });
            if owner_gone || past_grace {
                let (bytes, size_failure) = dir_size_bytes(&path);
                if let Some(failure) = size_failure {
                    report.failures.push(failure);
                }
                stale_stages.push((path, bytes));
            } else {
                report.retained_stages += 1;
            }
        }
    }

    // 2. Scan Format-3 content-addressed blobs under `bases/blobs/<sha256>/`.
    let blobs_dir = bases_blobs_dir(common_canon);
    if !report.scan_truncated {
        match fs::read_dir(&blobs_dir) {
            Ok(blob_entries) => {
                for entry in blob_entries {
                    if scanned >= MAX_GC_SCAN_ENTRIES {
                        report.scan_truncated = true;
                        break;
                    }
                    scanned += 1;
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(err) => {
                            report.failures.push(format!(
                                "cannot read an entry of {}: {err}",
                                blobs_dir.display()
                            ));
                            continue;
                        }
                    };
                    let file_name = entry.file_name();
                    let Some(name) = file_name.to_str() else {
                        continue;
                    };
                    let path = entry.path();
                    let meta = match fs::symlink_metadata(&path) {
                        Ok(meta) => meta,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(err) => {
                            report
                                .failures
                                .push(format!("cannot inspect {}: {err}", path.display()));
                            continue;
                        }
                    };
                    if !meta.is_dir() {
                        continue;
                    }
                    if is_sha256_hex(name) {
                        let manifest = read_base_manifest(&path).ok();
                        let (gen_id, src8, created_at_unix_ms, protected) = match &manifest {
                            Some(m) => {
                                let src8 = sha256_str_hex(&m.source_repo_root)[..8].to_string();
                                let is_protected =
                                    policy.protected_key.as_ref().is_some_and(|pk| {
                                        pk.generation_id == m.generation_id
                                            && pk.head_sha == m.head_sha
                                            && pk.source_repo_root == m.source_repo_root
                                            && pk.epoch == m.epoch
                                    });
                                (m.generation_id, src8, m.created_at_unix_ms, is_protected)
                            }
                            None => (0, String::new(), mtime_unix_ms(&meta), false),
                        };
                        let leased = active_leased_blobs.contains(name);
                        let orphaned = match &manifest {
                            Some(m) if policy.reclaim_orphaned_donors => {
                                match donor_is_gone(Path::new(&m.source_repo_root), common_canon) {
                                    Ok(gone) => gone,
                                    Err(err) => {
                                        report.failures.push(format!(
                                            "cannot tell whether the donor of {} still exists: {err:#}",
                                            path.display()
                                        ));
                                        false
                                    }
                                }
                            }
                            _ => false,
                        };
                        let (bytes, size_failure) = dir_size_bytes(&path);
                        if let Some(failure) = size_failure {
                            report.failures.push(failure);
                        }
                        published.push(PublishedEntry {
                            gen_id,
                            src8,
                            protected,
                            name: name.to_string(),
                            path,
                            bytes,
                            created_at_unix_ms,
                            orphaned,
                            leased,
                            is_cas_blob: true,
                            eviction: None,
                        });
                    } else if let Some((pid, created_ms)) = parse_blob_stage_dir_name(name) {
                        let owner_gone =
                            pid != own_pid && !devmap_store::seed::process_is_alive(pid);
                        let past_grace = policy.stage_grace_window.is_some_and(|grace| {
                            u128::from(now_ms.saturating_sub(created_ms)) >= grace.as_millis()
                        });
                        if owner_gone || past_grace {
                            let (bytes, size_failure) = dir_size_bytes(&path);
                            if let Some(failure) = size_failure {
                                report.failures.push(failure);
                            }
                            stale_stages.push((path, bytes));
                        } else {
                            report.retained_stages += 1;
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => report
                .failures
                .push(format!("cannot read {}: {err}", blobs_dir.display())),
        }
    }

    // The newest generation of each live donor stays published.
    let mut newest: BTreeMap<&str, (u32, u64, &str)> = BTreeMap::new();
    for entry in published
        .iter()
        .filter(|e| (!e.orphaned || e.protected) && !e.src8.is_empty())
    {
        let rank = (entry.gen_id, entry.created_at_unix_ms, entry.name.as_str());
        newest
            .entry(entry.src8.as_str())
            .and_modify(|best| *best = (*best).max(rank))
            .or_insert(rank);
    }
    let newest_names: HashSet<String> = newest.values().map(|(_, _, n)| (*n).to_string()).collect();
    let max_age_ms = policy.max_age.map(|age| age.as_millis());
    for entry in &mut published {
        if entry.protected || entry.leased {
            continue;
        }
        entry.eviction = if entry.orphaned {
            Some(Eviction::Orphaned)
        } else if !newest_names.contains(&entry.name) {
            Some(Eviction::Superseded)
        } else if max_age_ms.is_some_and(|limit| {
            u128::from(now_ms.saturating_sub(entry.created_at_unix_ms)) > limit
        }) {
            Some(Eviction::Expired)
        } else {
            None
        };
    }
    if let Some(max_bytes) = policy.max_bytes {
        let mut kept_count = published.iter().filter(|e| e.eviction.is_none()).count();
        let mut kept_bytes = published
            .iter()
            .filter(|e| e.eviction.is_none())
            .fold(0u64, |acc, e| acc.saturating_add(e.bytes));
        let mut by_age: Vec<usize> = (0..published.len())
            .filter(|&i| {
                let e = &published[i];
                if e.eviction.is_some() || e.protected || e.leased {
                    return false;
                }
                // Format-3 CAS blobs that are a live donor's newest generation
                // are exempt from Eviction::OverBudget so >max_bytes stores do
                // not thrash on re-publish.
                if e.is_cas_blob && !e.orphaned && newest_names.contains(&e.name) {
                    return false;
                }
                true
            })
            .collect();
        by_age.sort_by(|&a, &b| {
            let key = |e: &PublishedEntry| (e.created_at_unix_ms, e.gen_id, e.name.clone());
            key(&published[a]).cmp(&key(&published[b]))
        });
        for i in by_age {
            // Never evict the last surviving live-donor base under OverBudget,
            // even when a single repository store exceeds `max_bytes`.
            if kept_bytes <= max_bytes || kept_count <= 1 {
                break;
            }
            kept_bytes = kept_bytes.saturating_sub(published[i].bytes);
            kept_count = kept_count.saturating_sub(1);
            published[i].eviction = Some(Eviction::OverBudget);
        }
    }

    // Remove in order of how plainly an entry is garbage, then stages.
    published.sort_by(|a, b| {
        (a.eviction.is_none(), a.eviction, a.gen_id, &a.name).cmp(&(
            b.eviction.is_none(),
            b.eviction,
            b.gen_id,
            &b.name,
        ))
    });
    let mut removals = 0usize;
    let within_bound =
        |removals: usize| removals < policy.max_removals && started.elapsed() < policy.time_budget;
    for entry in published {
        let Some(eviction) = entry.eviction else {
            report.retained_generations.push(entry.gen_id);
            report.retained_bytes = report.retained_bytes.saturating_add(entry.bytes);
            continue;
        };
        if !within_bound(removals) {
            report.deferred += 1;
            report.retained_generations.push(entry.gen_id);
            report.retained_bytes = report.retained_bytes.saturating_add(entry.bytes);
            continue;
        }
        removals += 1;
        match remove_readonly_tree(&entry.path) {
            Ok(()) => {
                report.removed_generations.push(entry.gen_id);
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(entry.bytes);
                if eviction == Eviction::Orphaned {
                    report.removed_orphaned_donors += 1;
                }
            }
            Err(err) => {
                report.failures.push(format!(
                    "cannot remove {eviction:?} base {}: {err:#}",
                    entry.path.display()
                ));
                report.retained_generations.push(entry.gen_id);
                report.retained_bytes = report.retained_bytes.saturating_add(entry.bytes);
            }
        }
    }
    for (path, bytes) in stale_stages {
        if !within_bound(removals) {
            report.deferred += 1;
            continue;
        }
        removals += 1;
        match remove_readonly_tree(&path) {
            Ok(()) => {
                report.removed_stale_stages += 1;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
            }
            Err(err) => report.failures.push(format!(
                "cannot remove the abandoned staging directory {}: {err:#}",
                path.display()
            )),
        }
    }
    prune_stale_donor_pointers(common_canon);
    report.retained_generations.sort_unstable();
    report.removed_generations.sort_unstable();
    Ok(report)
}

/// Whether `source_root`, a donor recorded in a manifest, is no longer a
/// registered checkout of the repository at `common_canon`: its directory or
/// its `.git` is gone, or it no longer registers into this repository. An
/// error other than "not found" is an error, not an answer.
///
/// A checkout whose `.git` is there but fails the registration check is
/// called gone. Publishing from it is refused for the same reason, and
/// removing its entry costs at most a re-publish.
fn donor_is_gone(source_root: &Path, common_canon: &Path) -> Result<bool> {
    for path in [source_root.to_path_buf(), source_root.join(".git")] {
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(err) => {
                return Err(err).with_context(|| format!("cannot inspect {}", path.display()))
            }
        }
    }
    Ok(registered_common_git_dir(source_root).as_deref() != Some(common_canon))
}

/// True when `common_canon/worktrees/<name>/locked` exists for a git worktree
/// whose `gitdir` points at `wt_path/.git` (for example, an unmounted worktree).
fn is_locked_git_worktree(wt_path: &Path, common_canon: &Path) -> bool {
    let Ok(entries) = fs::read_dir(common_canon.join("worktrees")) else {
        return false;
    };
    // The lease holds a canonical path, `\\?\C:\...` on Windows, and git writes
    // `C:/...`, or a relative path under `worktree.useRelativePaths`. The two
    // are compared as spellings of one place, and in the ordinary spelling so
    // that they still meet when no part of an unmounted drive resolves.
    let expected = devmap_extract::subprocess::plain_path(wt_path);
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.join("locked").exists() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(dir.join("gitdir")) else {
            continue;
        };
        let gitdir = dir.join(raw.trim());
        if gitdir
            .parent()
            .is_some_and(|root| same_root(&devmap_extract::subprocess::plain_path(root), &expected))
        {
            return true;
        }
    }
    false
}

fn mtime_unix_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Bytes of the regular files under `root`, never following a symlink, and
/// the first directory that could not be read (whose bytes are then missing
/// from the total).
fn dir_size_bytes(root: &Path) -> (u64, Option<String>) {
    let mut total = 0u64;
    let mut failure = None;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                failure.get_or_insert_with(|| format!("cannot size {}: {err}", dir.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    (total, failure)
}

fn remove_readonly_tree(dir: &Path) -> Result<()> {
    if fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    make_tree_writable_best_effort(dir);
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn make_tree_writable_best_effort(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
        }
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_tree_writable_best_effort(&entry.path());
            }
        }
    } else {
        let _ = set_file_writable(path);
    }
}

/// A lane's lease and its base, admitted for reading: the one place a lane's
/// base is opened, shared by [`StackedStore::open`] and the MCP engine.
struct LaneBase {
    lease: StackLease,
    lease_path: PathBuf,
    pinned: PinnedDir,
    base_file: File,
    base: Store,
}

/// Read the lease of the canonical worktree `wt_canon`, refuse it unless it is
/// this lane's, and open its `base.sqlite` by descriptor:
/// - Format 3: resolves `<common_git_dir>` via git (never trusting an arbitrary
///   path from the lease), opens `<common_git_dir>/devmap/bases/blobs/<sha256>`
///   with `O_DIRECTORY|O_NOFOLLOW`, validates sealed `0444` mode + descriptor
///   identity (`FileRecord`) in O(1) without rehashing, and opens SQLite in
///   immutable mode.
/// - Format 2 (migration compatibility): opens the lane's private `stack/` dir
///   by descriptor with the same checks.
fn open_lane_base(wt_canon: &Path, repo_root_override: Option<String>) -> Result<LaneBase> {
    let lease_path = stack_lease_path(wt_canon);
    let hint = restack_hint(&lease_path);
    let lease = parse_lease(&read_lease_bytes(&lease_path)?, &lease_path)?;

    // The lease must belong to the lane being opened: one copied in from
    // another lane or repository records another root. When a worktree moved
    // to a new mount path, accept it if the portable repository ID anchored in
    // `<common_git_dir>/waylode-repo-id` matches `lease.source_repo_id`.
    let lease_root = Path::new(&lease.worktree_root).canonicalize().ok();
    let portable_match = lease.source_repo_id.as_deref().is_some_and(|lease_id| {
        registered_common_git_dir(wt_canon)
            .and_then(|common| read_portable_repo_id(&common))
            .as_deref()
            == Some(lease_id)
    });
    if lease_root.as_deref() != Some(wt_canon) && !portable_match {
        bail!(
            "stack lease in {} was issued for {} (refusing a lease that belongs to another lane); {hint}",
            wt_canon.display(),
            lease_text(&lease.worktree_root)
        );
    }

    let base_dir = if lease.format_version == STACK_FORMAT_VERSION {
        let blob_sha = lease.base_blob_sha256.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "stack lease {} (format {STACK_FORMAT_VERSION}) is missing base_blob_sha256; {hint}",
                lease_path.display()
            )
        })?;
        if !is_sha256_hex(blob_sha) {
            bail!(
                "stack lease {} has invalid base_blob_sha256 {}; {hint}",
                lease_path.display(),
                lease_text(blob_sha)
            );
        }
        let common_git_dir = registered_common_git_dir(wt_canon).ok_or_else(|| {
            anyhow::anyhow!(
                "{} is not a registered git worktree; cannot resolve shared base blob; {hint}",
                wt_canon.display()
            )
        })?;
        base_blob_dir(&common_git_dir, blob_sha)
    } else {
        stack_dir(wt_canon)
    };

    let pinned = PinnedDir::open(&base_dir, false).with_context(|| {
        format!(
            "cannot open the lane's base directory {}; {hint}",
            base_dir.display()
        )
    })?;
    let base_sqlite_path = base_dir.join(BASE_SQLITE);
    let base_file = open_sealed_child(
        &pinned,
        BASE_SQLITE,
        "base snapshot",
        Some((&lease_path, &lease.base)),
    )?;
    let base =
        Store::open_immutable_snapshot_file(&base_file, &base_sqlite_path, repo_root_override)
            .with_context(|| {
                format!(
                    "cannot open the lane's base snapshot {}; {hint}",
                    base_sqlite_path.display()
                )
            })?;
    check_lease_matches_base(&base, &lease, &lease_path, wt_canon)?;
    // A sealed file cannot be cleaned; the lane needs one made after the donor
    // was. The old one goes when no lane leases it.
    if base.may_hold_older_text()? {
        bail!(
            "the lane's base snapshot {} was made from an index that may hold text an earlier \
             version stored and this one withholds; {hint}",
            base_sqlite_path.display()
        );
    }
    Ok(LaneBase {
        lease,
        lease_path,
        pinned,
        base_file,
        base,
    })
}

/// Open the base of a stacked lane given its `base.sqlite` path, for readers
/// that want only the SQLite store (the MCP engine) and are handed a path.
///
/// Supports both:
/// - Format-2 lane paths (`<state>/codeintel/stack/base.sqlite`), validated
///   against the sibling `stack_lease.json`.
/// - Format-3 shared CAS blob paths (`<common_git_dir>/devmap/bases/blobs/<sha256>/base.sqlite`),
///   validated via descriptor pinning, sealed `0444` mode, absent SQLite
///   sidecars, and `manifest.json` consistency.
pub fn open_lane_base_store(base_sqlite: &Path) -> Result<Store> {
    if let Some(lease_path) = base_sqlite
        .parent()
        .and_then(Path::parent)
        .map(|codeintel| codeintel.join("stack_lease.json"))
        .filter(|p| p.is_file())
    {
        let lease = StackLease::read_from(&lease_path)?;
        let wt_canon = match Path::new(&lease.worktree_root).canonicalize() {
            Ok(canon) if stack_lease_path(&canon) == lease_path => canon,
            _ => {
                // Migrated worktree: derive the live worktree root from
                // `<worktree_root>/<state>/codeintel/stack_lease.json`.
                let derived = lease_path
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .and_then(|p| p.canonicalize().ok())
                    .with_context(|| {
                        format!(
                            "cannot canonicalize {}; {}",
                            lease_text(&lease.worktree_root),
                            restack_hint(&lease_path)
                        )
                    })?;
                if stack_lease_path(&derived) != lease_path {
                    bail!(
                        "{} is not the lane's own base for lease {}; {}",
                        base_sqlite.display(),
                        lease_path.display(),
                        restack_hint(&lease_path)
                    );
                }
                derived
            }
        };
        return open_lane_base(&wt_canon, None).map(|lane| lane.base);
    }

    // Format-3 content-addressed blob path: .../bases/blobs/<sha256>/base.sqlite
    let blob_dir = base_sqlite.parent().with_context(|| {
        format!(
            "{} is not inside a lane's stack/ or bases/blobs/<sha256>/ directory",
            base_sqlite.display()
        )
    })?;
    let blob_name = blob_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let is_blobs_child = blob_dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some("blobs");
    if !is_blobs_child
        || !is_sha256_hex(blob_name)
        || base_sqlite.file_name().and_then(|n| n.to_str()) != Some(BASE_SQLITE)
    {
        bail!(
            "{} is not inside a lane's stack/ or bases/blobs/<sha256>/ directory",
            base_sqlite.display()
        );
    }
    // If registered Format-3 leases reference this blob, validate through
    // `open_lane_base` so any lease-level tampering is caught consistently.
    if let Some(leases_dir) = blob_dir
        .parent()
        .and_then(Path::parent)
        .map(|bases| bases.join("leases"))
    {
        if let Ok(entries) = fs::read_dir(&leases_dir) {
            let mut matched = false;
            let mut first_err: Option<anyhow::Error> = None;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = fs::read(&path) else {
                    continue;
                };
                let Ok(rec) = serde_json::from_slice::<BaseLeaseRecord>(&raw) else {
                    continue;
                };
                if rec.blob_sha256 != blob_name {
                    continue;
                }
                let wt = Path::new(&rec.worktree_root);
                if !stack_lease_path(wt).exists() {
                    continue;
                }
                matched = true;
                match open_lane_base(wt, None) {
                    Ok(lane) => return Ok(lane.base),
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
            if matched {
                if let Some(err) = first_err {
                    return Err(err);
                }
            }
        }
    }
    let pinned = PinnedDir::open(blob_dir, false)
        .with_context(|| format!("cannot pin shared base blob {}", blob_dir.display()))?;
    let what = format!("shared base blob {}", blob_dir.display());
    for suffix in SQLITE_SIDECARS {
        require_child_absent(&pinned, &format!("{BASE_SQLITE}{suffix}"), &what)?;
    }
    let base_file = open_sealed_child(&pinned, BASE_SQLITE, "shared base blob", None)?;
    let manifest = read_base_manifest(blob_dir)?;
    if manifest.format_version != STACK_FORMAT_VERSION
        || manifest.schema_version != CURRENT_SCHEMA_VERSION
        || manifest.base_sqlite_sha256 != blob_name
    {
        bail!(
            "{what} manifest disagrees with blob identity (format={}, schema={}, sha256={})",
            manifest.format_version,
            manifest.schema_version,
            manifest.base_sqlite_sha256
        );
    }
    let base = Store::open_immutable_snapshot_file(&base_file, base_sqlite, None)
        .with_context(|| format!("cannot open shared base blob {}", base_sqlite.display()))?;
    let held = StoredIdentity::read(&base)?;
    let epoch = base.pending_watermark()?;
    if held.generation != Some(manifest.generation_id)
        || held.head.as_deref() != Some(manifest.head_sha.as_str())
        || epoch.epoch() != manifest.epoch
        || !held
            .root
            .as_deref()
            .is_some_and(|r| same_root(Path::new(r), Path::new(&manifest.source_repo_root)))
    {
        bail!("{what} SQLite contents disagree with its manifest");
    }
    Ok(base)
}

/// What `seed --sync-delta` found in a lane.
pub enum SyncTarget {
    /// A live stacked lane to sync.
    Lane(Box<StackedStore>),
    /// The lane has its own store, so its stack lease was stale; it was removed.
    RetiredStaleLease,
    /// No stack lease at all.
    NoLease,
}

/// Cached whole-graph dead-symbol and abandoned-cycle analysis over the merged
/// base + delta extractions, built on the first dirty `dead_page` query and
/// dropped whenever the overlay is rebuilt.
#[derive(Debug, Clone)]
struct CachedDeadAnalysis {
    generation: u32,
    analysis: Option<devmap_analyze::model::AnalysisDisclosure>,
    dead_clusters: Option<devmap_analyze::DeadClusterScan>,
    unwired: Option<devmap_analyze::UnwiredScan>,
    /// All non-exempt dead rows, sorted identically to `Store::dead_symbols_page_in`
    /// (`confidence DESC, file_path ASC, symbol_name ASC, ordinal ASC`).
    non_exempt_rows: Vec<devmap_analyze::DeadSymbolReport>,
    /// Persisted kinds of the symbols each non-exempt row names, aligned with
    /// `non_exempt_rows`, so a dirty lane applies the store's `kinds` filter.
    non_exempt_kinds: Vec<Vec<String>>,
    total_non_exempt: usize,
    excluded: devmap_analyze::model::ExcludedPopulation,
    /// Path and exemption reason of every exempt row, so a filtered answer
    /// recounts `excluded` over the rows the store's filter would keep.
    exempt_rows: Vec<(String, Option<String>)>,
    /// Language of every merged file, for the `languages` filter.
    languages_by_path: HashMap<String, String>,
}

/// Persisted kinds of the extracted symbols a dead row names, matched the way
/// the store's `kinds` filter matches `generation_nodes`: within the row's
/// file, by `file::symbol` qualified name, by bare qualified name, or by name.
fn dead_row_kinds(
    extraction: Option<&Extraction>,
    row: &devmap_analyze::DeadSymbolReport,
) -> Vec<String> {
    let Some(extraction) = extraction else {
        return Vec::new();
    };
    let qualified = format!("{}::{}", row.file_path, row.symbol_name);
    let mut kinds: Vec<String> = extraction
        .symbols
        .iter()
        .filter(|sym| {
            sym.qualified_name == qualified
                || sym.qualified_name == row.symbol_name
                || sym.name == row.symbol_name
        })
        .map(|sym| sym.kind.as_str().to_string())
        .collect();
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Outcome of checking a relative path against the active stacked overlay
/// before consulting the base generation's precomputed file metadata.
pub(crate) enum OverlayFileOverride<'a> {
    Tombstoned,
    InvalidPath,
    Added(&'a Extraction),
    FallbackBase(String),
}

pub struct StackedStore {
    worktree_root: PathBuf,
    lease: StackLease,
    /// The lane's own `base.sqlite`, held open: the connection, a materialize
    /// and any re-check all go through this descriptor, never a name. `None`
    /// only after [`Self::release_stack_handles`], once the lane is a store.
    base_file: Option<File>,
    csr_file: Option<File>,
    base: Store,
    /// `None` until `delta.sqlite` exists. A read path (hook, MCP, status) never
    /// creates or migrates it: a missing delta reads as an empty one.
    delta: Option<DeltaStore>,
    delta_writable: bool,
    delta_extraction_schema_version: Option<String>,
    /// [`Self::base_numbers_notice`], once read. The base is immutable.
    base_numbers: std::sync::OnceLock<Option<String>>,
    overlay: WorktreeOverlay,
    /// The base edge index merged with the delta's edges, built on first use and
    /// dropped whenever the overlay is rebuilt. Unused while the delta is empty.
    merged_edges: Mutex<Option<(u32, Arc<GenerationEdges>)>>,
    /// Cached whole-graph dead-symbol and abandoned-cycle diagnostics over the
    /// merged graph, built on first dirty `dead_page` query and dropped
    /// whenever the overlay is rebuilt. Unused while the delta is empty.
    merged_dead_analysis: Mutex<Option<Arc<CachedDeadAnalysis>>>,
}

impl std::fmt::Debug for StackedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StackedStore")
            .field("worktree_root", &self.worktree_root)
            .field("generation_id", &self.lease.generation_id)
            .field("dirty_files", &self.overlay.modified_files.len())
            .finish()
    }
}

impl StackedStore {
    /// Open the stacked worktree store declared by `<worktree_root>/<state>/codeintel/stack_lease.json`.
    ///
    /// Names nothing under the shared `bases/` cache: it opens the lane's own
    /// `stack/` directory by descriptor, checks the base against the identity
    /// the lease recorded at provision (one directory open, then one `fstat` per file) and
    /// binds the SQLite connection to that descriptor.
    pub fn open(worktree_root: &Path) -> Result<Self> {
        Self::open_within(worktree_root, DEFAULT_READ_WAIT)
    }

    /// [`open`](Self::open) for a caller with a deadline (the PostToolUse hook):
    /// the delta open and the delta reads that build the overlay wait for a
    /// writer's lock for at most `wait` *in total*, not each. A writer that
    /// outlasts it fails the open with a [`devmap_store::DeltaBusy`]-tagged error
    /// (reachable with `downcast_ref`), never an empty delta. The caller owns the
    /// budget; this crate names no deadline of its own.
    pub fn open_within(worktree_root: &Path, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        let wt_canon = worktree_root
            .canonicalize()
            .with_context(|| format!("cannot canonicalize {}", worktree_root.display()))?;
        let wt_root_str = wt_canon.to_string_lossy().into_owned();
        let LaneBase {
            lease,
            lease_path,
            pinned,
            base_file,
            base,
        } = open_lane_base(&wt_canon, Some(wt_root_str.clone()))?;
        let hint = restack_hint(&lease_path);

        let csr_file = match &lease.csr {
            Some(record) => {
                let file = open_sealed_child(
                    &pinned,
                    BASE_CSR,
                    "CSR sidecar",
                    Some((&lease_path, record)),
                )?;
                Some(file)
            }
            None => {
                require_child_absent(&pinned, BASE_CSR, "the lane's base directory")
                    .with_context(|| hint.clone())?;
                None
            }
        };

        let delta = DeltaStore::open_read_only_within(
            stack_delta_path(&wt_canon),
            deadline.saturating_duration_since(Instant::now()),
        )?;
        if let Some(delta) = &delta {
            // The overlay read below is more statements on this connection, each
            // able to wait for a lock again: what is left of the bound, not a
            // fresh one.
            delta.limit_wait(deadline.saturating_duration_since(Instant::now()))?;
        }
        let (overlay, delta_extraction_schema_version) =
            build_overlay_from_delta(&wt_root_str, lease.generation_id, &base, delta.as_ref())?;

        Ok(Self {
            worktree_root: wt_canon,
            lease,
            base_file: Some(base_file),
            csr_file,
            base,
            delta,
            delta_writable: false,
            delta_extraction_schema_version,
            base_numbers: std::sync::OnceLock::new(),
            overlay,
            merged_edges: Mutex::new(None),
            merged_dead_analysis: Mutex::new(None),
        })
    }

    /// `None` when the lane has no lease. A read path: it deletes nothing, so a
    /// store beside a lease (an interrupted materialize) is refused with the
    /// recovery command.
    pub fn open_if_leased(worktree_root: &Path) -> Result<Option<Self>> {
        Self::open_if_leased_within(worktree_root, DEFAULT_READ_WAIT)
    }

    /// [`open_if_leased`](Self::open_if_leased) with the delta wait bound of
    /// [`open_within`](Self::open_within).
    pub fn open_if_leased_within(worktree_root: &Path, wait: Duration) -> Result<Option<Self>> {
        if !stack_lease_path(worktree_root).is_file() {
            refuse_legacy_base_store_ref(worktree_root)?;
            return Ok(None);
        }
        if store_path(worktree_root).is_file() {
            bail!(
                "{} has its own store beside a stale stack lease (an interrupted materialize); \
                 run `devmap seed --sync-delta` there to retire the lease",
                worktree_root.display()
            );
        }
        Self::open_within(worktree_root, wait).map(Some)
    }

    /// [`open_if_leased`](Self::open_if_leased) for `seed --sync-delta`, a write
    /// command: retires a stale lease (a store beside it) and says so, and rolls
    /// back a hot delta journal with a writable open before the read-only one.
    pub fn open_if_leased_for_sync(worktree_root: &Path) -> Result<SyncTarget> {
        if stack_lease_path(worktree_root).is_file() {
            if store_path(worktree_root).is_file() && retire_stale_lease(worktree_root)? {
                return Ok(SyncTarget::RetiredStaleLease);
            }
            DeltaStore::open_existing(stack_delta_path(worktree_root))?;
        }
        Ok(match Self::open_if_leased(worktree_root)? {
            Some(lane) => SyncTarget::Lane(Box::new(lane)),
            None => SyncTarget::NoLease,
        })
    }

    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    pub fn lease(&self) -> &StackLease {
        &self.lease
    }

    pub fn base_store(&self) -> &Store {
        &self.base
    }

    pub fn delta_store(&self) -> Option<&DeltaStore> {
        self.delta.as_ref()
    }

    /// Whether `delta.sqlite` exists for this lane. Absent reads as an empty
    /// delta; only a sync or a build creates it.
    pub fn delta_present(&self) -> bool {
        self.delta.is_some()
    }

    /// SQLite's `PRAGMA data_version` on the lane's `delta.sqlite` connection,
    /// or `None` when no delta file is open.
    pub fn delta_data_version(&self) -> Result<Option<i64>> {
        self.delta
            .as_ref()
            .map(DeltaStore::data_version)
            .transpose()
    }

    /// Whether a panic unwound through one of this lane's mutexes: the base or
    /// delta connection, or either derived cache (`merged_edges` is held across
    /// the whole edge merge, `merged_dead_analysis` across a whole-corpus
    /// resolve). A poisoned lane fails every later call that needs that lock,
    /// so a cache holding one must drop it and reopen.
    pub fn is_poisoned(&self) -> bool {
        self.base.is_poisoned()
            || self.delta.as_ref().is_some_and(DeltaStore::is_poisoned)
            || self.merged_edges.is_poisoned()
            || self.merged_dead_analysis.is_poisoned()
    }

    /// Poison the merged-edge cache as a panic during an edge merge would.
    /// A seam for cache-recovery tests in dependent crates; nothing else calls it.
    #[doc(hidden)]
    pub fn poison_merged_edges_for_test(&self) {
        let _ = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _guard = self.merged_edges.lock();
                    std::panic::resume_unwind(Box::new("poison_merged_edges_for_test"));
                })
                .join()
        });
    }

    /// The writable delta, created on first use. Only write paths call this.
    fn writable_delta(&mut self) -> Result<&DeltaStore> {
        if !self.delta_writable || self.delta.is_none() {
            self.delta = Some(DeltaStore::open(stack_delta_path(&self.worktree_root))?);
            self.delta_writable = true;
        }
        self.delta
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("delta store unavailable after open"))
    }

    pub fn overlay(&self) -> &WorktreeOverlay {
        &self.overlay
    }

    /// Whether the delta holds any edit or deletion. With none, every engine
    /// surface is the base's own answer.
    pub fn has_delta_changes(&self) -> bool {
        !self.overlay.modified_files.is_empty() || !self.overlay.tombstoned_files.is_empty()
    }

    /// The freshness stamp of an answer merged over the delta. It is never
    /// `verified`: the base is a generation behind the tree and the delta covers
    /// only the files that were synced.
    pub fn delta_source_freshness(&self) -> crate::model::SourceFreshness {
        crate::model::SourceFreshness::unverified(format!(
            "answered over immutable base generation {} merged with {} uncommitted stacked delta file(s) ({} deleted)",
            self.lease.generation_id,
            self.overlay.modified_files.len(),
            self.overlay.deleted_count()
        ))
    }

    /// Legacy hook retained for API compatibility. Unwired candidates are now
    /// recomputed over the merged graph on dirty stacked lanes inside
    /// `recompute_dead_analysis`, so this always returns `None`.
    pub fn unwired_dropped_reason(&self) -> Option<String> {
        None
    }

    /// What a lane answer may be missing, or `None` when it is complete.
    ///
    /// A lane answers from an immutable base plus a delta that a detached hook
    /// syncs, so every answer except `status` (which reports the delta itself)
    /// can be missing the lane's own edits. This is the one place that says so,
    /// for the MCP server and the CLI alike: the delta's size, a delta that does
    /// not exist yet, and the edited files it has not ingested.
    pub fn incompleteness_reason(&self) -> Result<Option<String>> {
        let st = self.status()?;
        let mut reasons = Vec::new();
        if st.dirty_files > 0 || st.tombstoned_files > 0 {
            reasons.push(format!(
                "stacked worktree delta has {} dirty and {} deleted file(s) ({} delta edges): this answer comes from the immutable base plus whatever the delta covers; run `devmap build --manifest` for full cross-file resolution",
                st.dirty_files, self.overlay.deleted_count(), st.delta_edges
            ));
        }
        let refused: BTreeMap<&str, &str> = self.overlay.refusals().collect();
        if !refused.is_empty() {
            let shown: Vec<String> = refused
                .iter()
                .take(5)
                .map(|(path, reason)| format!("{path}: {reason}"))
                .collect();
            reasons.push(format!(
                "{} refused path(s) are left out of this lane, not deleted ({}{})",
                refused.len(),
                shown.join(", "),
                if refused.len() > shown.len() {
                    ", ..."
                } else {
                    ""
                }
            ));
        }
        match self.tied_go_imports() {
            Ok(tied) if !tied.is_empty() => {
                let shown: Vec<String> = tied
                    .iter()
                    .take(5)
                    .map(|(file, specs)| {
                        let specs: Vec<&str> = specs.iter().copied().collect();
                        format!("{file}: {}", specs.join(", "))
                    })
                    .collect();
                reasons.push(format!(
                    "Go imports are left unresolved where several import paths tie on their last segment ({}{})",
                    shown.join("; "),
                    if tied.len() > shown.len() { "; ..." } else { "" }
                ));
            }
            Ok(_) => {}
            Err(err) => reasons.push(format!(
                "cannot tell which Go imports of the delta are unresolved ({err})"
            )),
        }
        if let Some(reason) = self.base_numbers_notice() {
            reasons.push(reason.to_string());
        }
        if !self.delta_present() {
            reasons.push(
                "this lane has no delta.sqlite yet (no sync has run): its delta is read as empty"
                    .to_string(),
            );
        }
        match self.unsynced_paths() {
            Ok(paths) if !paths.is_empty() => {
                let shown: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
                reasons.push(format!(
                    "{} edited file(s) are not in the stacked delta yet ({}{}); run `devmap seed --sync-delta` or `devmap build --manifest`",
                    paths.len(),
                    shown.join(", "),
                    if paths.len() > shown.len() { ", ..." } else { "" }
                ));
            }
            Ok(_) => {}
            Err(err) => reasons.push(format!(
                "cannot tell whether the stacked delta is current ({err}); run `devmap build --manifest`"
            )),
        }
        Ok((!reasons.is_empty()).then(|| reasons.join("; ")))
    }

    /// The dirty Go files with an import path the merge leaves unresolved
    /// because it ties with another for a directory the base resolved.
    fn tied_go_imports(&self) -> Result<BTreeMap<&str, BTreeSet<&str>>> {
        let mut out = BTreeMap::new();
        for (path, ext) in &self.overlay.added_extractions {
            if ext.language != "go" {
                continue;
            }
            let hints = go_base_import_hints_for(path, ext, &self.overlay, &self.base)?;
            let mut specs: BTreeSet<&str> = ext
                .imports
                .iter()
                .map(|imp| go_import_spec(&imp.module_specifier))
                .filter(|spec| {
                    hints.tied.contains(*spec)
                        && !hints.prefixes.iter().any(|(prefix, _)| {
                            spec.strip_prefix(prefix.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                        })
                })
                .collect();
            if specs.is_empty() {
                continue;
            }
            // A `go.mod` above the file settles its imports: nothing ties there.
            // Only whether one covers it is asked, so no directory is claimed:
            // a claimed one would settle every path through `vendor/`.
            let modules = live_go_modules(&self.worktree_root, &HashSet::from([path.as_str()]));
            specs.retain(|spec| {
                devmap_resolve::resolver::go_import(&modules, path, spec, |_| false)
                    == devmap_resolve::resolver::GoImport::Undeclared
            });
            if !specs.is_empty() {
                out.insert(path.as_str(), specs);
            }
        }
        Ok(out)
    }

    /// Set when the base was written with other extraction or resolver numbers
    /// than this build's: its rows and the ones computed here then answer
    /// together. Read once per open, on the first answer that asks, never on
    /// the open path.
    fn base_numbers_notice(&self) -> Option<&str> {
        self.base_numbers
            .get_or_init(|| base_numbers_notice(&self.base, &self.lease, &self.worktree_root))
            .as_deref()
    }

    /// Put [`Self::incompleteness_reason`] on a lane answer's JSON, appended to
    /// any `walk_incomplete` the producer already gave, and stamp the
    /// delta's freshness on an answer type that carries none of its own
    /// (`literals`, `doc_drift`, `savings` do not go through the engine's
    /// freshness exit). A value that is not an object is left alone.
    pub fn attach_incompleteness(&self, value: &mut serde_json::Value) -> Result<()> {
        let reason = self.incompleteness_reason()?;
        let Some(object) = value.as_object_mut() else {
            return Ok(());
        };
        if let Some(reason) = reason {
            let existing = object
                .get("walk_incomplete")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(combined) = devmap_analyze::combine_reasons(existing, Some(reason)) {
                object.insert(
                    "walk_incomplete".into(),
                    serde_json::Value::String(combined),
                );
            }
        }
        if self.has_delta_changes() && !object.contains_key("source_freshness") {
            object.insert(
                "source_freshness".into(),
                serde_json::to_value(self.delta_source_freshness())?,
            );
        }
        Ok(())
    }

    /// Record a parsed `Extraction` for `rel_path` in the worktree's private
    /// `delta.sqlite` and refresh the `WorktreeOverlay` (`F4`).
    ///
    /// Never invokes regex fallback and never writes to any shared/anchor CAS.
    pub fn record_extracted_file(
        &mut self,
        rel_path: &str,
        source_bytes: &[u8],
        extraction: &Extraction,
    ) -> Result<()> {
        let _delta_lock = lock_delta_writer_at(&self.worktree_root, Store::WRITER_LOCK_WAIT)?;
        self.record_extracted_file_locked(rel_path, source_bytes, extraction)
    }

    /// [`Self::record_extracted_file`] for a caller that holds the delta writer lock.
    fn record_extracted_file_locked(
        &mut self,
        rel_path: &str,
        source_bytes: &[u8],
        extraction: &Extraction,
    ) -> Result<()> {
        let normalized = normalize_rel_path(rel_path)?;
        let cas_hash = blake3_hash(source_bytes);
        let edges = extract_delta_edges(&normalized, extraction);
        self.writable_delta()?.upsert_extracted_file(
            &normalized,
            &cas_hash,
            extraction,
            &edges,
            now_unix_ms(),
        )?;
        let base_syms = self
            .base
            .latest_qualified_names_for_paths(std::slice::from_ref(&normalized))?;
        let overlay_edges = delta_edges_to_overlay(&edges);
        self.overlay.patch_upserted_file(
            &normalized,
            cas_hash,
            extraction.clone(),
            base_syms.get(&normalized),
            overlay_edges,
        );
        self.overlay.rebuild_delta_edges();
        self.delta_extraction_schema_version =
            Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION.to_string());
        self.invalidate_merged_caches()
    }

    /// Mark `rel_path` as deleted in the worktree's private `delta.sqlite` and
    /// mask all of its base symbols in `WorktreeOverlay` (`F4`).
    pub fn record_deleted_file(&mut self, rel_path: &str) -> Result<()> {
        let _delta_lock = lock_delta_writer_at(&self.worktree_root, Store::WRITER_LOCK_WAIT)?;
        self.record_deleted_file_locked(rel_path)
    }

    /// [`Self::record_deleted_file`] for a caller that holds the delta writer lock.
    fn record_deleted_file_locked(&mut self, rel_path: &str) -> Result<()> {
        self.record_tombstone_locked(rel_path, CAS_TOMBSTONE)
    }

    /// Mask the base rows of `rel_path` under `marker`: [`CAS_TOMBSTONE`] for a
    /// deletion, [`CAS_REFUSED_PREFIX`] and the reason for a refusal.
    fn record_tombstone_locked(&mut self, rel_path: &str, marker: &str) -> Result<()> {
        let normalized = normalize_rel_path(rel_path)?;
        self.writable_delta()?
            .tombstone_file(&normalized, marker, now_unix_ms())?;
        if self.delta_extraction_schema_version.is_none() {
            if let Some(delta) = &self.delta {
                self.delta_extraction_schema_version = delta.extraction_schema_version()?;
            }
        }
        let base_syms = self
            .base
            .latest_qualified_names_for_paths(std::slice::from_ref(&normalized))?;
        self.overlay.patch_tombstoned_file(
            &normalized,
            marker.to_string(),
            base_syms.get(&normalized),
        );
        self.overlay.rebuild_delta_edges();
        self.invalidate_merged_caches()
    }

    /// Clear `rel_path` from `delta.sqlite` when it matches the base snapshot again.
    pub fn clear_reverted_file(&mut self, rel_path: &str) -> Result<()> {
        let _delta_lock = lock_delta_writer_at(&self.worktree_root, Store::WRITER_LOCK_WAIT)?;
        self.clear_reverted_file_locked(rel_path)
    }

    /// [`Self::clear_reverted_file`] for a caller that holds the delta writer lock.
    fn clear_reverted_file_locked(&mut self, rel_path: &str) -> Result<()> {
        let normalized = normalize_rel_path(rel_path)?;
        if self.delta.is_none() && !stack_delta_path(&self.worktree_root).exists() {
            return Ok(());
        }
        self.writable_delta()?.remove_clean_file(&normalized)?;
        self.overlay.clear_path(&normalized);
        self.overlay.rebuild_delta_edges();
        self.invalidate_merged_caches()
    }

    /// Drop every cache derived from the overlay: the merged edge index and
    /// the merged dead-analysis diagnostics. Every overlay patch calls this.
    fn invalidate_merged_caches(&mut self) -> Result<()> {
        *self
            .merged_edges
            .get_mut()
            .map_err(|_| anyhow::anyhow!("StackedStore merged_edges mutex poisoned"))? = None;
        *self
            .merged_dead_analysis
            .get_mut()
            .map_err(|_| anyhow::anyhow!("StackedStore merged_dead_analysis mutex poisoned"))? =
            None;
        Ok(())
    }

    /// Prepare a [`DeltaBatchOp`] for a regular file on disk without mutating
    /// `delta.sqlite` or `self.overlay`.
    #[cfg(feature = "parse")]
    fn prepare_disk_sync_op(
        &self,
        rel_path: &str,
        policy: &devmap_extract::PathPolicy,
        updated_at_ms: u64,
    ) -> Result<Option<DeltaBatchOp>> {
        let normalized = normalize_rel_path(rel_path)?;
        if policy.is_excluded(&normalized) || !policy.evaluate(&normalized).is_indexable() {
            return Ok(None);
        }
        let bytes = devmap_extract::read_listed_with(&self.worktree_root, &normalized, |full| {
            fs::read(full)
        })
        .with_context(|| format!("cannot read {normalized}"))?;
        let Ok(source_str) = std::str::from_utf8(&bytes) else {
            return Ok(None);
        };
        if let Some(base_file) = self.base.latest_file(&normalized)? {
            let lang = devmap_extract::languages::detect_language(Path::new(&normalized));
            let key = devmap_extract::cache::CacheKey::for_source(lang, source_str);
            if key.content_hash == base_file.content_hash {
                return Ok(Some(DeltaBatchOp::Remove {
                    rel_path: normalized,
                }));
            }
        }
        let extraction = devmap_extract::extract_file(&normalized, source_str);
        let cas_hash = blake3_hash(&bytes);
        let edges = extract_delta_edges(&normalized, &extraction);
        Ok(Some(DeltaBatchOp::Upsert {
            rel_path: normalized,
            content_hash: cas_hash,
            extraction: Box::new(extraction),
            edges,
            updated_at_ms,
        }))
    }

    /// Re-extract `rel_path` from `<worktree_root>/<rel_path>` using the real
    /// Tree-sitter frontend (`devmap_extract::extract_file`) — never regex!
    #[cfg(feature = "parse")]
    pub fn sync_file_from_disk(&mut self, rel_path: &str) -> Result<()> {
        let _delta_lock = lock_delta_writer_at(&self.worktree_root, Store::WRITER_LOCK_WAIT)?;
        self.sync_file_from_disk_locked(rel_path)
    }

    /// [`Self::sync_file_from_disk`] for a caller that holds the delta writer lock.
    #[cfg(feature = "parse")]
    fn sync_file_from_disk_locked(&mut self, rel_path: &str) -> Result<()> {
        let policy = devmap_extract::PathPolicy::for_root(&self.worktree_root);
        self.sync_file_from_disk_locked_with_policy(rel_path, &policy)
    }

    /// [`Self::sync_file_from_disk_locked`] reusing a prebuilt [`PathPolicy`].
    #[cfg(feature = "parse")]
    fn sync_file_from_disk_locked_with_policy(
        &mut self,
        rel_path: &str,
        policy: &devmap_extract::PathPolicy,
    ) -> Result<()> {
        let normalized = normalize_rel_path(rel_path)?;
        if policy.is_excluded(&normalized) {
            return Ok(());
        }
        match classify_worktree_file(&self.worktree_root, policy, &normalized)? {
            WorktreeSource::File => {}
            WorktreeSource::Refused(reason) => {
                let marker = format!("{CAS_REFUSED_PREFIX}{reason}");
                return self.record_tombstone_locked(&normalized, &marker);
            }
            WorktreeSource::Gone => {
                return if self.base.latest_path_is_indexed(&normalized)? {
                    self.record_deleted_file_locked(&normalized)
                } else {
                    self.clear_reverted_file_locked(&normalized)
                };
            }
        }
        if !policy.evaluate(&normalized).is_indexable() {
            return Ok(());
        }
        let bytes = devmap_extract::read_listed_with(&self.worktree_root, &normalized, |full| {
            fs::read(full)
        })
        .with_context(|| format!("cannot read {normalized}"))?;
        let Ok(source_str) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };
        if let Some(base_file) = self.base.latest_file(&normalized)? {
            let lang = devmap_extract::languages::detect_language(Path::new(&normalized));
            let key = devmap_extract::cache::CacheKey::for_source(lang, source_str);
            if key.content_hash == base_file.content_hash {
                return self.clear_reverted_file_locked(&normalized);
            }
        }
        let extraction = devmap_extract::extract_file(&normalized, source_str);
        self.record_extracted_file_locked(&normalized, &bytes, &extraction)
    }

    /// Synchronize uncommitted/diverged git paths in `worktree_root` into `delta.sqlite`
    /// with real Tree-sitter extraction, auto-rebasing to a standalone CoW
    /// `devmap.sqlite` when thresholds (`250` dirty files / `16 MiB`) are exceeded.
    #[cfg(feature = "parse")]
    pub fn sync_worktree(&mut self) -> Result<StackedSyncReport> {
        // The delta writer lock covers the whole sync: the snapshot of what the
        // delta holds, every row written, and the auto-rebase below (which
        // takes the store lock under it: delta, then store). Not taken by any
        // read path.
        let _delta_lock = lock_delta_writer_at(&self.worktree_root, Store::WRITER_LOCK_WAIT)?;
        let changed_paths = git_changed_paths_against_head(&self.worktree_root, &self.base)?;
        let policy = devmap_extract::PathPolicy::for_root(&self.worktree_root);
        let existing_delta: BTreeSet<String> = match &self.delta {
            Some(delta) => delta.list_paths()?,
            None => BTreeSet::new(),
        };

        let mut synced_files = 0usize;
        let mut deleted_files = 0usize;
        let mut refused_files = 0usize;
        let mut cleaned_files = 0usize;
        let mut ops: Vec<DeltaBatchOp> = Vec::new();
        let now_ms = now_unix_ms();

        for rel_path in &changed_paths {
            if policy.is_excluded(rel_path) {
                continue;
            }
            match classify_worktree_file(&self.worktree_root, &policy, rel_path)? {
                WorktreeSource::File => {
                    if !policy.evaluate(rel_path).is_indexable() {
                        continue;
                    }
                    if let Some(op) = self.prepare_disk_sync_op(rel_path, &policy, now_ms)? {
                        ops.push(op);
                    }
                    synced_files += 1;
                }
                WorktreeSource::Refused(reason) => {
                    ops.push(DeltaBatchOp::Tombstone {
                        rel_path: normalize_rel_path(rel_path)?,
                        tombstone_marker: format!("{CAS_REFUSED_PREFIX}{reason}"),
                        updated_at_ms: now_ms,
                    });
                    refused_files += 1;
                }
                WorktreeSource::Gone if self.base.latest_path_is_indexed(rel_path)? => {
                    ops.push(DeltaBatchOp::Tombstone {
                        rel_path: normalize_rel_path(rel_path)?,
                        tombstone_marker: CAS_TOMBSTONE.to_string(),
                        updated_at_ms: now_ms,
                    });
                    deleted_files += 1;
                }
                WorktreeSource::Gone if existing_delta.contains(rel_path) => {
                    ops.push(DeltaBatchOp::Remove {
                        rel_path: normalize_rel_path(rel_path)?,
                    });
                    cleaned_files += 1;
                }
                WorktreeSource::Gone => {}
            }
        }

        // A delta row for a path git no longer reports as changed was reverted
        // or removed after it was synced; it equals the base again.
        for prev in existing_delta {
            if !changed_paths.contains(&prev) {
                ops.push(DeltaBatchOp::Remove {
                    rel_path: normalize_rel_path(&prev)?,
                });
                cleaned_files += 1;
            }
        }

        let has_non_remove = ops
            .iter()
            .any(|op| !matches!(op, DeltaBatchOp::Remove { .. }));
        let has_delta_on_disk =
            self.delta.is_some() || stack_delta_path(&self.worktree_root).exists();
        let wrote_batch = !ops.is_empty() && (has_non_remove || has_delta_on_disk);
        if wrote_batch {
            self.writable_delta()?.apply_batch(&ops)?;
        }

        let rebased_to_standalone = if self.needs_rebase()? {
            // Placed, then this value's handles in `stack/` closed, and only
            // then retired: on Windows an open handle there makes the retire
            // fail after it has already removed the lease. Skip overlay
            // patching because the lane handles are being released.
            let placed = self.place_seeded_store(Store::WRITER_LOCK_WAIT)?;
            let retired = self
                .release_stack_handles()
                .and_then(|()| retire_stack(&self.worktree_root));
            note_unretired_stack(&placed, retired);
            Some(placed)
        } else {
            if wrote_batch {
                let paths_needing_base: Vec<String> = ops
                    .iter()
                    .filter_map(|op| match op {
                        DeltaBatchOp::Upsert { rel_path, .. }
                        | DeltaBatchOp::Tombstone { rel_path, .. } => Some(rel_path.clone()),
                        DeltaBatchOp::Remove { .. } => None,
                    })
                    .collect();
                let base_syms_by_path = self
                    .base
                    .latest_qualified_names_for_paths(&paths_needing_base)?;
                let mut wrote_extraction = false;
                for op in ops {
                    match op {
                        DeltaBatchOp::Upsert {
                            rel_path,
                            content_hash,
                            extraction,
                            edges,
                            ..
                        } => {
                            wrote_extraction = true;
                            let overlay_edges = delta_edges_to_overlay(&edges);
                            self.overlay.patch_upserted_file(
                                &rel_path,
                                content_hash,
                                *extraction,
                                base_syms_by_path.get(&rel_path),
                                overlay_edges,
                            );
                        }
                        DeltaBatchOp::Tombstone {
                            rel_path,
                            tombstone_marker,
                            ..
                        } => {
                            self.overlay.patch_tombstoned_file(
                                &rel_path,
                                tombstone_marker,
                                base_syms_by_path.get(&rel_path),
                            );
                        }
                        DeltaBatchOp::Remove { rel_path } => {
                            self.overlay.clear_path(&rel_path);
                        }
                    }
                }
                self.overlay.rebuild_delta_edges();
                if wrote_extraction {
                    self.delta_extraction_schema_version =
                        Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION.to_string());
                } else if self.delta_extraction_schema_version.is_none() {
                    if let Some(delta) = &self.delta {
                        self.delta_extraction_schema_version = delta.extraction_schema_version()?;
                    }
                }
                self.invalidate_merged_caches()?;
            }
            None
        };

        Ok(StackedSyncReport {
            synced_files,
            deleted_files,
            refused_files,
            cleaned_files,
            rebased_to_standalone,
        })
    }

    /// Indexable paths git says differ from the base that the delta does not
    /// yet cover. The delta is synced by a detached hook, so it lags by design;
    /// a reader that answers from the base needs to know by how much. Every git
    /// failure is an `Err`: "could not ask" is not "nothing is pending".
    pub fn unsynced_paths(&self) -> Result<BTreeSet<String>> {
        self.unsynced_paths_within(GIT_BOUNDS.deadline)
    }

    /// [`Self::unsynced_paths`] with each of its two git calls bounded by
    /// `deadline` (never more than the 10 s default), for callers with a budget.
    pub fn unsynced_paths_within(&self, deadline: std::time::Duration) -> Result<BTreeSet<String>> {
        let changed = git_changed_paths_within(&self.worktree_root, &self.base, deadline)?;
        let policy = devmap_extract::PathPolicy::for_root(&self.worktree_root);
        let mut pending: BTreeSet<String> = changed
            .iter()
            .filter(|p| {
                !is_tool_state_path(p)
                    && policy.evaluate(p).is_indexable()
                    && !self.delta_covers_under(&policy, p)
            })
            .cloned()
            .collect();
        // A delta row for a path git no longer reports as changed was reverted
        // or removed after its sync: the delta still serves the old content.
        let rows = self
            .overlay
            .modified_files
            .keys()
            .chain(self.overlay.tombstoned_files.iter());
        for path in rows {
            if let Some(p) = path.to_str().filter(|p| !changed.contains(*p)) {
                pending.insert(p.to_string());
            }
        }
        Ok(pending)
    }

    /// Whether the delta row for `rel_path` is the file as it is now: a
    /// tombstone for a path that is gone, or the hash of the bytes on disk.
    /// Identity by content, not by path: a second edit of a synced path differs.
    #[cfg(all(test, feature = "parse"))]
    fn delta_covers(&self, rel_path: &str) -> bool {
        let policy = devmap_extract::PathPolicy::for_root(&self.worktree_root);
        self.delta_covers_under(&policy, rel_path)
    }

    /// [`Self::delta_covers`] under a policy the caller already built.
    fn delta_covers_under(&self, policy: &devmap_extract::PathPolicy, rel_path: &str) -> bool {
        if self.delta_extraction_schema_version.as_deref()
            != Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION)
        {
            return false;
        }
        let path = Path::new(rel_path);
        let full = self.worktree_root.join(rel_path);
        let now = classify_worktree_file(&self.worktree_root, policy, rel_path);
        if self.overlay.is_file_tombstoned(path) {
            // The row must say what the path is now: deleted, or refused.
            let refused = self
                .overlay
                .modified_files
                .get(path)
                .is_some_and(|marker| marker.starts_with(CAS_REFUSED_PREFIX));
            return match now {
                Ok(WorktreeSource::Gone) => !refused,
                Ok(WorktreeSource::Refused(_)) => refused,
                Ok(WorktreeSource::File) | Err(_) => false,
            };
        }
        if !matches!(now, Ok(WorktreeSource::File)) {
            return false;
        }
        match self.overlay.modified_files.get(path) {
            Some(recorded) => fs::read(&full)
                .map(|bytes| blake3_hash(&bytes) == *recorded)
                .unwrap_or(false),
            None => false,
        }
    }

    pub fn needs_rebase(&self) -> Result<bool> {
        let dirty = match &self.delta {
            Some(delta) => delta.dirty_file_count()?,
            None => 0,
        };
        let bytes = self.delta.as_ref().map_or(0, DeltaStore::bytes_on_disk);
        Ok(dirty > self.lease.rebases_after_dirty_files
            || bytes > self.lease.rebases_after_delta_bytes)
    }

    /// Promote this stacked worktree into a standalone writable CoW `devmap.sqlite`
    /// and retire `stack_lease.json`, the lane's private base and `delta.sqlite` (`OQ2`).
    pub fn materialize_seeded_store(&mut self) -> Result<PathBuf> {
        self.materialize_seeded_store_waiting(Store::WRITER_LOCK_WAIT)
    }

    /// [`Self::materialize_seeded_store`] with the writer-lock wait named, so a
    /// test can watch the refusal without waiting out a minute.
    ///
    /// Clones the base this store admitted (the held descriptor, a clone of a
    /// clone), places `devmap.sqlite` by atomic rename and only then retires the
    /// lease: a store beside a lease means the lease is stale. Before placing it,
    /// sweeps the SQLite (`-wal`, `-shm`, `-journal`) and store sidecars an earlier
    /// store left at the target path, as `place_staged` does. A failure leaves
    /// the lease, the base and any store that was there untouched; only those
    /// orphaned sidecars (which describe no store) may already be gone.
    ///
    /// Once the store is placed this value's handles in `stack/` are closed
    /// before the retire, as `sync_worktree`'s auto-rebase does: on Windows an
    /// open one made the retire fail after it had removed the lease, leaving
    /// the base and the delta behind. This value answers from nothing after a
    /// successful materialize; reopen the worktree to query its new store.
    pub fn materialize_seeded_store_waiting(
        &mut self,
        wait: std::time::Duration,
    ) -> Result<PathBuf> {
        let target_db = self.place_seeded_store(wait)?;
        let retired = self
            .release_stack_handles()
            .and_then(|()| retire_stack(&self.worktree_root));
        note_unretired_stack(&target_db, retired);
        Ok(target_db)
    }

    /// Close every handle this value holds inside the lane's `stack/`
    /// directory: the base connection, the base and CSR descriptors and the
    /// delta. Called once a materialize has placed the lane's own store, when
    /// this value has nothing left to answer from.
    ///
    /// Windows deletes no file that a handle holds open without
    /// `FILE_SHARE_DELETE`, and neither SQLite's connection nor `safe_fs`'s
    /// sealed-child descriptors grant it. A retire attempted while they were
    /// open removed the lease and then failed on `stack/`, leaving a full copy
    /// of the base on disk that no lease names and nothing ever collects.
    fn release_stack_handles(&mut self) -> Result<()> {
        self.delta = None;
        self.delta_writable = false;
        self.csr_file = None;
        self.base_file = None;
        *self
            .merged_edges
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .merged_dead_analysis
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.base = Store::open_in_memory()
            .context("cannot release the lane's base connection after materializing")?;
        Ok(())
    }

    /// Everything [`Self::materialize_seeded_store_waiting`] does except
    /// retiring the stack: returns the placed store's path.
    fn place_seeded_store(&self, wait: std::time::Duration) -> Result<PathBuf> {
        let target_db = store_path(&self.worktree_root);
        if let Some(parent) = target_db.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        // Another writer (a build, a drain) may be placing this store: hold the
        // same lock they hold for the whole promotion.
        let _writer = lock_store_writer_at(&target_db, wait)?;
        if fs::symlink_metadata(&target_db).is_ok() {
            bail!(
                "refusing to materialize over an existing store {}; its stack lease is stale \
                 and `devmap seed --sync-delta` retires it",
                target_db.display()
            );
        }
        // Checked after the store, so a second materialize of one value is
        // refused for the store it placed, the reason that matters.
        let base_file = self.base_file.as_ref().context(
            "this lane's base was released by an earlier materialize; reopen the worktree",
        )?;
        let lease_path = stack_lease_path(&self.worktree_root);
        check_identity(base_file, &self.lease.base, "base snapshot", &lease_path)?;
        // Whether the base's CSR is copied beside the placed store.
        let mut place_csr = self.csr_file.is_some();
        if let (Some(file), Some(record)) = (&self.csr_file, &self.lease.csr) {
            check_identity(file, record, "CSR sidecar", &lease_path)?;
            verify_csr_content(file, record)?;
            // Readers take a CSR on its generation alone, and the placed store
            // keeps this base's generation: a CSR stamped for another one would
            // be served as the store's graph. The base is sealed, so refuse
            // rather than repair.
            let stamped = match csr_generation_of_open_file(file) {
                Ok(stamped) => Some(stamped),
                // A base sealed by an earlier release holds a CSR in a format
                // this build does not read. It is the base's own (identity and
                // content checked above), only old: the store is placed without
                // it, and its first reader rebuilds the sidecar from the store.
                Err(err) if err.downcast_ref::<CsrUnsupportedVersion>().is_some() => {
                    place_csr = false;
                    None
                }
                Err(err) => return Err(err),
            };
            if let Some(stamped) = stamped.filter(|&s| s != u64::from(self.lease.generation_id)) {
                bail!(
                    "the lane's CSR sidecar is stamped for generation {stamped} but its base store is generation {}; \
                     refusing to place a store beside it. {}",
                    self.lease.generation_id,
                    restack_hint(&lease_path)
                );
            }
        }
        let dst_csr = csr_path_for_store(&target_db);
        let placed = (|| -> Result<()> {
            // The placement is a rename, so `Store::open`'s creation-time sweep
            // never runs: a sidecar an earlier store left at this path would sit
            // beside the placed one. Swept as `place_staged` sweeps; a symlink is
            // unlinked, not followed.
            for suffix in SQLITE_SIDECARS.into_iter().chain(STORE_SIDECARS) {
                remove_file_if_present(&sidecar(&target_db, suffix))?;
            }
            promote_immutable_base_to_store(base_file, &target_db, &self.worktree_root)?;
            if let Some(csr_file) = self.csr_file.as_ref().filter(|_| place_csr) {
                clone_or_copy_file(csr_file, &dst_csr)?;
                set_file_writable(&dst_csr)?;
            }
            Ok(())
        })();
        if let Err(err) = placed {
            let _ = set_file_writable(&dst_csr);
            let _ = fs::remove_file(&dst_csr);
            discard_staged(&target_db);
            return Err(err.context(format!(
                "materialize failed: no store was placed and the lease is intact (stale sidecars at the target path may have been removed); {}",
                restack_hint(&lease_path)
            )));
        }
        Ok(target_db)
    }
    pub fn symbols_for_file(&self, rel_path: &str) -> Result<Vec<StoredSymbol>> {
        let normalized = normalize_rel_path(rel_path)?;
        let path_ref = Path::new(&normalized);
        if self.overlay.is_file_tombstoned(path_ref) {
            return Ok(Vec::new());
        }
        if let Some(ext) = self.overlay.added_extractions.get(&normalized) {
            return Ok(ext
                .symbols
                .iter()
                .map(|s| StoredSymbol {
                    name: s.name.clone(),
                    qualified_name: s.qualified_name.clone(),
                    kind: s.kind.as_str().to_string(),
                    path: normalized.clone(),
                    span_start: s.span.start_byte,
                    span_end: s.span.end_byte,
                    is_exported: s.is_exported,
                    content_hash: ext.content_hash,
                })
                .collect());
        }
        let Some(ext) = self.base.latest_extraction_for_path(&normalized)? else {
            return Ok(Vec::new());
        };
        Ok(ext
            .symbols
            .into_iter()
            .filter(|s| !self.overlay.is_symbol_tombstoned(&s.qualified_name))
            .map(|s| StoredSymbol {
                name: s.name,
                qualified_name: s.qualified_name,
                kind: s.kind.as_str().to_string(),
                path: normalized.clone(),
                span_start: s.span.start_byte,
                span_end: s.span.end_byte,
                is_exported: s.is_exported,
                content_hash: ext.content_hash,
            })
            .collect())
    }

    pub fn search_symbols(&self, query: &str, limit: usize) -> Result<Vec<StoredSymbol>> {
        if let Some(offset) = query.find('\0') {
            bail!(
                "search query contains a NUL byte at offset {offset}; SQLite's \
                 full-text parser reads the query as a C string, so no escaping \
                 can carry one through"
            );
        }
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        if !self.has_delta_changes() {
            return Ok(self.base.search_symbols(query, limit)?);
        }
        Ok(self
            .keyword_page(query, limit, None)?
            .map(|page| page.rows)
            .unwrap_or_default())
    }

    pub fn edges_for_symbol(&self, symbol: &str) -> Result<Vec<OverlayEdge>> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for e in self
            .overlay
            .delta_edges
            .iter()
            .filter(|e| e.source == symbol || e.target == symbol)
        {
            if seen.insert((e.source.clone(), e.target.clone(), e.kind.clone())) {
                out.push(e.clone());
            }
        }

        let mut base_edges = self.base.callers_of(&[symbol.to_string()], "", 0.0)?;
        let mut defining_files = BTreeSet::new();
        for sym in self.base.search_symbols(symbol, 64)? {
            if sym.name == symbol || sym.qualified_name == symbol {
                defining_files.insert(sym.path);
            }
        }
        for file_path in defining_files {
            for edge in self.base.latest_edges_for_file(&file_path, 0.0)? {
                if edge.source_symbol == symbol || edge.target_symbol == symbol {
                    base_edges.push(edge);
                }
            }
        }

        for edge in base_edges {
            let src_path = Path::new(&edge.source_file);
            let dst_path = Path::new(&edge.target_file);
            if self.overlay.is_file_tombstoned(src_path)
                || self.overlay.modified_files.contains_key(src_path)
                || self.overlay.is_file_tombstoned(dst_path)
                || self.overlay.is_symbol_tombstoned(&edge.source_symbol)
                || self.overlay.is_symbol_tombstoned(&edge.target_symbol)
            {
                continue;
            }
            if seen.insert((
                edge.source_symbol.clone(),
                edge.target_symbol.clone(),
                edge.edge_kind.clone(),
            )) {
                out.push(OverlayEdge {
                    source: edge.source_symbol,
                    target: edge.target_symbol,
                    kind: edge.edge_kind,
                    confidence: (edge.confidence * 100.0).round().clamp(0.0, 100.0) as u8,
                });
            }
        }
        Ok(out)
    }

    pub(crate) fn overlay_file_override(&self, rel_path: &str) -> OverlayFileOverride<'_> {
        let Ok(normalized) = normalize_rel_path(rel_path) else {
            return OverlayFileOverride::InvalidPath;
        };
        let p = Path::new(&normalized);
        if self.overlay.is_file_tombstoned(p) {
            return OverlayFileOverride::Tombstoned;
        }
        if let Some(ext) = self.overlay.added_extractions.get(&normalized) {
            return OverlayFileOverride::Added(ext);
        }
        OverlayFileOverride::FallbackBase(normalized)
    }

    pub fn latest_file(&self, rel_path: &str) -> Result<Option<StoredFile>> {
        let Ok(normalized) = normalize_rel_path(rel_path) else {
            return Ok(None);
        };
        let p = Path::new(&normalized);
        if self.overlay.is_file_tombstoned(p) {
            return Ok(None);
        }
        if let Some(ext) = self.overlay.added_extractions.get(&normalized) {
            return Ok(Some(StoredFile {
                path: normalized,
                language: ext.language.clone(),
                content_hash: ext.content_hash,
                parse_outcome: ext.parse_outcome.clone(),
                engine: ext.engine.clone(),
            }));
        }
        Ok(self.base.latest_file(&normalized)?)
    }

    pub fn latest_extraction_for_path(&self, rel_path: &str) -> Result<Option<Extraction>> {
        let Ok(normalized) = normalize_rel_path(rel_path) else {
            return Ok(None);
        };
        let p = Path::new(&normalized);
        if self.overlay.is_file_tombstoned(p) {
            return Ok(None);
        }
        if self.overlay.modified_files.contains_key(p) {
            return Ok(self.overlay.added_extractions.get(&normalized).cloned());
        }
        if let Some(ext) = self.overlay.added_extractions.get(&normalized) {
            return Ok(Some(ext.clone()));
        }
        Ok(self.base.latest_extraction_for_path(&normalized)?)
    }

    /// `References` edges persisted in `delta.sqlite`'s `delta_edges` table,
    /// filtered to live (non-tombstoned) files and symbols.
    pub(crate) fn delta_reference_edges(&self) -> Result<Vec<DeltaEdgeRecord>> {
        let Some(delta) = self.delta.as_ref() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for edge in delta.reference_edges()? {
            let p = Path::new(&edge.path);
            if self.overlay.is_file_tombstoned(p)
                || self.overlay.is_symbol_tombstoned(&edge.source_symbol)
                || self.overlay.is_symbol_tombstoned(&edge.target_symbol)
            {
                continue;
            }
            out.push(edge);
        }
        Ok(out)
    }

    /// A unified `GenerationEdges` adjacency: the base's edges that the delta did
    /// not mask, plus the edges of the delta files and of the unmodified files that
    /// import them: `Contains`, `Calls` and `Imports`, and the cross-file
    /// `References`, `Extends` and `Implements` a bounded neighbourhood resolves
    /// (see `resolve_neighborhood_edges`), so every `StoreQueryEngine` traversal (`impact`, `trace`, `neighbors`,
    /// `explore`, `affected_tests`, `dependencies`, `ask`) sees worktree edits and
    /// deletions. The merged index is cached until the overlay is rebuilt.
    ///
    /// The rebuild reads every base edge and does one base lookup per distinct
    /// delta callee, so it consults `cancel` as it goes. A cancelled rebuild
    /// returns [`crate::cancel::QueryCancelled`] and caches nothing: the cache
    /// is written only with a finished merge.
    pub fn generation_edges_with_id(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<(u32, Arc<GenerationEdges>)>> {
        if !self.has_delta_changes() {
            return Ok(self.base.generation_edges_with_id()?);
        }
        let mut guard = self
            .merged_edges
            .lock()
            .map_err(|_| anyhow::anyhow!("StackedStore merged_edges mutex poisoned"))?;
        if let Some((generation, cached)) = guard.as_ref() {
            return Ok(Some((*generation, Arc::clone(cached))));
        }
        let Some((generation, base_index)) = self.base.generation_edges_with_id()? else {
            return Ok(None);
        };
        let built = Arc::new(merge_generation_edges(
            &self.worktree_root,
            &base_index,
            &self.overlay,
            &self.base,
            generation,
            cancel,
        )?);
        *guard = Some((generation, Arc::clone(&built)));
        Ok(Some((generation, built)))
    }

    pub fn file_edges(
        &self,
        path: &str,
        min_confidence: f32,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<FileEdges>> {
        if !self.has_delta_changes() {
            return Ok(self.base.file_edges(path, min_confidence)?);
        }
        let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;
        let Some(file) = self.latest_file(path)? else {
            return Ok(None);
        };
        let Some((generation, index)) = self.generation_edges_with_id(cancel)? else {
            return Ok(None);
        };
        // The per-file runs hold exactly this file's edge ids, ascending, so a
        // dirty lane answers without visiting every edge in the generation.
        let run = |reverse: bool| -> &[u32] {
            index
                .files(reverse)
                .find(|(candidate, _)| *candidate == file.path)
                .map_or(&[], |(_, ids)| ids)
        };
        let mut edges: Vec<_> = run(false)
            .iter()
            .filter(|&&id| index.admits(id, min_confidence))
            .map(|&id| index.stored_edge(id))
            .collect();
        // An intra-file edge sits in both runs; it is already in `edges`.
        let inbound_edges = run(true)
            .iter()
            .filter(|&&id| index.admits(id, min_confidence) && index.source_file(id) != file.path)
            .count();
        edges.sort_by(|a, b| {
            b.confidence
                .total_cmp(&a.confidence)
                .then_with(|| a.source_file.cmp(&b.source_file))
                .then_with(|| a.target_file.cmp(&b.target_file))
                .then_with(|| a.source_symbol.cmp(&b.source_symbol))
                .then_with(|| a.target_symbol.cmp(&b.target_symbol))
                .then_with(|| a.edge_kind.cmp(&b.edge_kind))
        });
        Ok(Some(FileEdges {
            generation,
            file,
            edges,
            inbound_edges,
            analysis: index.analysis().cloned(),
        }))
    }

    pub fn all_indexed_files(&self) -> Result<Option<ScopeInputs>> {
        let Some((gen_id, _root, base_files)) = self.base.latest_scope_inputs()? else {
            return Ok(None);
        };
        Ok(Some(self.merge_indexed_files(gen_id, base_files)))
    }

    /// The base generation's file list with the overlay applied: tombstoned and
    /// modified files out, added files in, rooted at the worktree.
    fn merge_indexed_files(&self, gen_id: u32, base_files: Vec<(String, String)>) -> ScopeInputs {
        let mut by_path: std::collections::BTreeMap<String, String> = base_files
            .into_iter()
            .filter(|(p, _)| {
                let path_ref = Path::new(p);
                !self.overlay.is_file_tombstoned(path_ref)
                    && !self.overlay.modified_files.contains_key(path_ref)
            })
            .collect();
        for (path, ext) in &self.overlay.added_extractions {
            by_path.insert(path.clone(), ext.language.clone());
        }
        let wt_root = Some(self.worktree_root.to_string_lossy().into_owned());
        (gen_id, wt_root, by_path.into_iter().collect())
    }

    pub fn all_merged_symbols(&self) -> Result<Option<SearchPage>> {
        let Some(page) = self.base.all_symbols_page()? else {
            return Ok(None);
        };
        Ok(Some(self.merge_symbols(page)))
    }

    /// The merged symbols and the merged file list, both read from one base
    /// snapshot.
    ///
    /// Two reads — one for the rows, one for the files — each resolved "the
    /// latest generation" for itself, so a commit landing between them left
    /// rows from one generation beside a file list from another. A scope
    /// resolved against the second then admitted or refused paths the first
    /// does not hold. `Store::all_symbols_page_with_files` reads both inside one
    /// deferred transaction.
    pub(crate) fn merged_corpus(&self) -> Result<Option<(SearchPage, ScopeInputs)>> {
        let Some((page, base_files)) = self.base.all_symbols_page_with_files()? else {
            return Ok(None);
        };
        let files = self.merge_indexed_files(page.generation, base_files);
        Ok(Some((self.merge_symbols(page), files)))
    }

    fn merge_symbols(&self, mut page: SearchPage) -> SearchPage {
        page.rows.retain(|sym| {
            let p = Path::new(&sym.path);
            !self.overlay.is_file_tombstoned(p)
                && !self.overlay.modified_files.contains_key(p)
                && !self.overlay.is_symbol_tombstoned(&sym.qualified_name)
        });
        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        for path in dirty_paths {
            if let Some(ext) = self.overlay.added_extractions.get(path) {
                for sym in &ext.symbols {
                    page.rows.push(StoredSymbol {
                        name: sym.name.clone(),
                        qualified_name: sym.qualified_name.clone(),
                        kind: sym.kind.as_str().to_string(),
                        path: path.clone(),
                        span_start: sym.span.start_byte,
                        span_end: sym.span.end_byte,
                        is_exported: sym.is_exported,
                        content_hash: ext.content_hash,
                    });
                }
            }
        }
        page.total = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
        page.repo_root = Some(self.worktree_root.to_string_lossy().into_owned());
        page
    }

    pub fn keyword_page(
        &self,
        query: &str,
        pool: usize,
        filter: Option<&crate::scope::NameQueryFilter>,
    ) -> Result<Option<SearchPage>> {
        if let Some(offset) = query.find('\0') {
            bail!(
                "search query contains a NUL byte at offset {offset}; SQLite's \
                 full-text parser reads the query as a C string, so no escaping \
                 can carry one through"
            );
        }
        let Some((mut page, (_, root, all_files))) = self.merged_corpus()? else {
            return Ok(None);
        };
        let corpus_files = u32::try_from(all_files.len()).unwrap_or(u32::MAX);
        let corpus_symbols = page.total;

        if let Some(filter) = filter {
            let mut scope_paths = Vec::new();
            let mut scope_langs = Vec::new();
            if let Some(scope) = filter.symbol_scope().map_err(anyhow::Error::msg)? {
                let resolved = scope.resolve(&all_files, root.as_deref())?;
                scope_paths = resolved.report.paths.clone();
                scope_langs = resolved.report.languages.clone();
                page.rows.retain(|row| resolved.contains(&row.path));
            }
            let kinds = filter.kinds();
            if !kinds.is_empty() {
                let present: BTreeSet<String> =
                    page.rows.iter().map(|row| row.kind.clone()).collect();
                let missing: Vec<String> = kinds
                    .iter()
                    .filter(|k| !present.contains(k.as_str()))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    bail!(crate::scope::missing_kind_message(
                        &missing,
                        &present,
                        !scope_paths.is_empty() || !scope_langs.is_empty()
                    ));
                }
                page.rows.retain(|row| kinds.iter().any(|k| k == &row.kind));
            }
            let scoped_files = page
                .rows
                .iter()
                .map(|r| r.path.as_str())
                .collect::<BTreeSet<_>>()
                .len();
            let scoped_symbols = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
            page.narrowing = Some(SearchNarrowing {
                paths: scope_paths,
                languages: scope_langs,
                kinds: kinds.to_vec(),
                files: u32::try_from(scoped_files).unwrap_or(u32::MAX),
                symbols: scoped_symbols,
                corpus_files,
                corpus_symbols,
            });
        }

        let trimmed = query.trim();
        if trimmed.is_empty() {
            page.rows.clear();
        } else {
            // Mirror `Store::search_page` (`nodes_fts` using FTS5 `unicode61` over
            // `name`, `qualified_name`, and `path` with `fts_match_query` splitting
            // on whitespace and `::` into AND-ed quoted prefix phrases).
            let phrases: Vec<Vec<String>> = trimmed
                .split_whitespace()
                .flat_map(|word| word.split("::"))
                .filter(|term| !term.is_empty())
                .map(fts_unicode61_tokens)
                .collect();
            if phrases.is_empty() || phrases.iter().any(Vec::is_empty) {
                page.rows.clear();
            } else {
                page.rows.retain(|sym| {
                    let name_tokens = fts_unicode61_tokens(&sym.name);
                    let qual_tokens = fts_unicode61_tokens(&sym.qualified_name);
                    let path_tokens = fts_unicode61_tokens(&sym.path);
                    phrases.iter().all(|phrase| {
                        phrase_matches_tokens(&name_tokens, phrase)
                            || phrase_matches_tokens(&qual_tokens, phrase)
                            || phrase_matches_tokens(&path_tokens, phrase)
                    })
                });
            }
        }

        page.total = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
        page.rows.sort_by(|a, b| {
            let exact_a = a.name.eq_ignore_ascii_case(trimmed);
            let exact_b = b.name.eq_ignore_ascii_case(trimmed);
            exact_b
                .cmp(&exact_a)
                .then_with(|| a.name.len().cmp(&b.name.len()))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.qualified_name.cmp(&b.qualified_name))
        });
        if page.rows.len() > pool {
            page.rows.truncate(pool);
        }
        Ok(Some(page))
    }

    pub fn ranking_corpus(
        &self,
        scope: Option<&crate::scope::SymbolScope>,
    ) -> Result<Option<(SearchPage, Option<crate::scope::ResolvedScope>)>> {
        let Some(scope) = scope else {
            return Ok(self.all_merged_symbols()?.map(|page| (page, None)));
        };
        let Some((mut page, (_, root, files))) = self.merged_corpus()? else {
            return Ok(None);
        };
        let mut resolved = scope.resolve(&files, root.as_deref())?;
        let corpus_symbols = page.rows.len();
        page.rows.retain(|row| resolved.contains(&row.path));
        resolved.report.symbols = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
        resolved.report.corpus_symbols = u32::try_from(corpus_symbols).unwrap_or(u32::MAX);
        page.total = resolved.report.symbols;
        Ok(Some((page, Some(resolved))))
    }

    /// Merged `(generation, worktree_root, indexed_files)` without loading any
    /// symbol rows or payloads — used by scoped `ask` before querying `ask_fts`.
    pub(crate) fn latest_merged_files(&self) -> Result<Option<ScopeInputs>> {
        let Some((generation, _, base_files)) = self.base.latest_generation_files()? else {
            return Ok(None);
        };
        Ok(Some(self.merge_indexed_files(generation, base_files)))
    }

    /// Merged per-generation kind summary without loading base symbol rows or
    /// payloads — excludes tombstoned/modified base files and adds delta
    /// worktree extractions.
    pub(crate) fn generation_kind_stats(
        &self,
        allowed_paths: Option<&HashSet<String>>,
        allowed_kinds: Option<&HashSet<String>>,
    ) -> Result<Option<devmap_store::GenerationKindStats>> {
        let Some((analysis, base_counts)) = self.base.generation_path_kind_counts()? else {
            return Ok(None);
        };
        let mut present_kinds = std::collections::BTreeSet::new();
        let mut total_symbols: u64 = 0;
        let mut scoped_symbols: u64 = 0;
        let mut total_files: HashSet<String> = HashSet::new();
        let mut scoped_files: HashSet<String> = HashSet::new();

        for (path, kind, count) in base_counts {
            let p = Path::new(&path);
            if self.overlay.is_file_tombstoned(p) || self.overlay.modified_files.contains_key(p) {
                continue;
            }
            let c = u64::from(count);
            total_symbols = total_symbols.saturating_add(c);
            total_files.insert(path.clone());
            if allowed_paths.is_none_or(|paths| paths.contains(&path)) {
                present_kinds.insert(kind.clone());
                if allowed_kinds.is_none_or(|kinds| kinds.contains(&kind)) {
                    scoped_symbols = scoped_symbols.saturating_add(c);
                    scoped_files.insert(path);
                }
            }
        }

        for (path, ext) in &self.overlay.added_extractions {
            if ext.symbols.is_empty() {
                continue;
            }
            total_files.insert(path.clone());
            let in_path_scope = allowed_paths.is_none_or(|paths| paths.contains(path));
            for sym in &ext.symbols {
                total_symbols = total_symbols.saturating_add(1);
                if in_path_scope {
                    let kind = sym.kind.as_str();
                    present_kinds.insert(kind.to_string());
                    if allowed_kinds.is_none_or(|kinds| kinds.contains(kind)) {
                        scoped_symbols = scoped_symbols.saturating_add(1);
                        scoped_files.insert(path.clone());
                    }
                }
            }
        }

        Ok(Some(devmap_store::GenerationKindStats {
            present_kinds,
            total_symbols: u32::try_from(total_symbols).unwrap_or(u32::MAX),
            total_symbol_files: u32::try_from(total_files.len()).unwrap_or(u32::MAX),
            scoped_symbols: u32::try_from(scoped_symbols).unwrap_or(u32::MAX),
            scoped_kind_files: u32::try_from(scoped_files.len()).unwrap_or(u32::MAX),
            analysis,
        }))
    }

    /// Merge base `ask_fts` BM25 candidates with delta worktree extractions,
    /// filtering out tombstoned/modified base files and scoring delta symbols
    /// on the same BM25 scale.
    pub(crate) fn ask_fts_candidates(
        &self,
        query_terms: &[String],
        coverage_probe_terms: &[String],
        limit: usize,
        opts: devmap_store::AskFtsOptions<'_>,
    ) -> Result<Option<devmap_store::AskFtsPage>> {
        use devmap_store::ask_fts::{
            bm25_score_columns_with_body, extract_symbol_body_tokens, tokenize_for_fts,
            MAX_ASK_FTS_DOCSTRING_TOKENS,
        };

        let allowed_paths = opts.allowed_paths;
        let allowed_kinds = opts.allowed_kinds;
        let names_only = opts.names_only;

        let base_limit = limit.saturating_add(self.overlay.modified_files.len() * 16 + 64);
        let base_opts = devmap_store::AskFtsOptions {
            allowed_paths,
            allowed_kinds,
            names_only,
            need_bm25_stats: true,
        };
        let Some(mut page) = self.base.ask_fts_candidates(
            query_terms,
            coverage_probe_terms,
            base_limit,
            base_opts,
        )?
        else {
            return Ok(None);
        };

        let base_kept_before = page.candidates.len();
        page.candidates.retain(|cand| {
            let p = Path::new(&cand.symbol.path);
            !self.overlay.is_file_tombstoned(p)
                && !self.overlay.modified_files.contains_key(p)
                && !self
                    .overlay
                    .is_symbol_tombstoned(&cand.symbol.qualified_name)
        });
        let removed_from_base = base_kept_before.saturating_sub(page.candidates.len()) as u32;

        let mut delta_total_symbols: u32 = 0;
        let mut delta_scoped_symbols: u32 = 0;
        let mut delta_matches: u32 = 0;

        let total_docs = f64::from(page.scoped_symbols.max(1));
        let avg_doc_len = page.avg_doc_len.max(1.0);

        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        for path in dirty_paths {
            let Some(ext) = self.overlay.added_extractions.get(path) else {
                continue;
            };
            let sym_count = u32::try_from(ext.symbols.len()).unwrap_or(u32::MAX);
            delta_total_symbols = delta_total_symbols.saturating_add(sym_count);
            if allowed_paths.is_some_and(|paths| !paths.contains(path)) {
                continue;
            }
            let is_secret = devmap_extract::secret::is_secret_path(path);
            let file_source = if names_only || is_secret {
                None
            } else {
                ext.source_code
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| devmap_extract::read_listed_source(&self.worktree_root, path).ok())
            };

            let has_non_file_symbols = ext
                .symbols
                .iter()
                .any(|s| s.kind != devmap_extract::model::SymbolKind::File);

            for sym in &ext.symbols {
                if allowed_kinds.is_some_and(|kinds| !kinds.contains(sym.kind.as_str())) {
                    continue;
                }
                delta_scoped_symbols = delta_scoped_symbols.saturating_add(1);

                let name_tokens = tokenize_for_fts(&sym.name, None);
                let qualified_name_tokens = tokenize_for_fts(&sym.qualified_name, None);
                let docstring_tokens = if names_only {
                    String::new()
                } else {
                    sym.docstring
                        .as_deref()
                        .map(|doc| tokenize_for_fts(doc, Some(MAX_ASK_FTS_DOCSTRING_TOKENS)))
                        .unwrap_or_default()
                };
                let body_tokens = if names_only
                    || (sym.kind == devmap_extract::model::SymbolKind::File && has_non_file_symbols)
                {
                    String::new()
                } else {
                    file_source
                        .as_deref()
                        .map(|src| {
                            extract_symbol_body_tokens(src, sym.span.start_byte, sym.span.end_byte)
                        })
                        .unwrap_or_default()
                };

                // Record any coverage probe terms present in delta symbols.
                if !coverage_probe_terms.is_empty() {
                    let mut term_set: HashSet<&str> = HashSet::new();
                    for col in [
                        &name_tokens,
                        &qualified_name_tokens,
                        &docstring_tokens,
                        &body_tokens,
                    ] {
                        for tok in col.split_whitespace() {
                            term_set.insert(tok);
                        }
                    }
                    for probe in coverage_probe_terms {
                        if term_set.contains(probe.as_str()) {
                            page.present_terms.insert(probe.clone());
                        }
                    }
                }

                let score = bm25_score_columns_with_body(
                    query_terms,
                    &name_tokens,
                    &qualified_name_tokens,
                    &docstring_tokens,
                    &body_tokens,
                    total_docs,
                    avg_doc_len,
                    &page.doc_freqs,
                    names_only,
                );
                if score > 0.0 {
                    delta_matches = delta_matches.saturating_add(1);
                    page.candidates.push(devmap_store::AskFtsCandidate {
                        symbol: StoredSymbol {
                            name: sym.name.clone(),
                            qualified_name: sym.qualified_name.clone(),
                            kind: sym.kind.as_str().to_string(),
                            path: path.clone(),
                            span_start: sym.span.start_byte,
                            span_end: sym.span.end_byte,
                            is_exported: sym.is_exported,
                            content_hash: ext.content_hash,
                        },
                        score,
                        name_tokens,
                        qualified_name_tokens,
                        docstring_tokens,
                        body_tokens,
                    });
                }
            }
        }

        page.candidates.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.symbol.path.cmp(&b.symbol.path))
                .then_with(|| a.symbol.qualified_name.cmp(&b.symbol.qualified_name))
        });
        if page.candidates.len() > limit {
            page.candidates.truncate(limit);
        }

        page.total_matches = page
            .total_matches
            .saturating_sub(removed_from_base)
            .saturating_add(delta_matches)
            .max(u32::try_from(page.candidates.len()).unwrap_or(u32::MAX));
        page.corpus_symbols = page.corpus_symbols.saturating_add(delta_total_symbols);
        page.scoped_symbols = page.scoped_symbols.saturating_add(delta_scoped_symbols);
        page.repo_root = Some(self.worktree_root.to_string_lossy().into_owned());
        Ok(Some(page))
    }

    pub(crate) fn symbols_by_qualified_names_in_generation(
        &self,
        generation: u32,
        qualified_names: &[String],
    ) -> Result<Vec<StoredSymbol>> {
        if qualified_names.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: HashSet<&str> = qualified_names.iter().map(String::as_str).collect();
        let mut out = self
            .base
            .symbols_by_qualified_names_in_generation(generation, qualified_names)?;
        out.retain(|sym| {
            let p = Path::new(&sym.path);
            !self.overlay.is_file_tombstoned(p)
                && !self.overlay.modified_files.contains_key(p)
                && !self.overlay.is_symbol_tombstoned(&sym.qualified_name)
        });
        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        for path in dirty_paths {
            let Some(ext) = self.overlay.added_extractions.get(path) else {
                continue;
            };
            for sym in &ext.symbols {
                if wanted.contains(sym.qualified_name.as_str()) {
                    out.push(StoredSymbol {
                        name: sym.name.clone(),
                        qualified_name: sym.qualified_name.clone(),
                        kind: sym.kind.as_str().to_string(),
                        path: path.clone(),
                        span_start: sym.span.start_byte,
                        span_end: sym.span.end_byte,
                        is_exported: sym.is_exported,
                        content_hash: ext.content_hash,
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.qualified_name.cmp(&b.qualified_name))
        });
        Ok(out)
    }

    pub fn latest_test_entry_symbols(&self) -> Result<HashSet<String>> {
        let mut symbols = self.base.latest_test_entry_symbols()?;
        if !self.has_delta_changes() {
            return Ok(symbols);
        }
        symbols.retain(|sym| {
            if self.overlay.is_symbol_tombstoned(sym) {
                return false;
            }
            if let Some((file_part, _)) = sym.split_once("::") {
                let p = Path::new(file_part);
                if self.overlay.is_file_tombstoned(p) || self.overlay.modified_files.contains_key(p)
                {
                    return false;
                }
            }
            true
        });
        for ext in self.overlay.added_extractions.values() {
            for annotation in &ext.wiring {
                if annotation.kind == WiringKind::RuntimeEntryPoint
                    && devmap_extract::wiring::is_test_harness_reason(&annotation.details)
                {
                    symbols.insert(annotation.target_symbol.clone());
                }
            }
        }
        Ok(symbols)
    }

    /// What the base build's walk left unread that the lane still has not read.
    ///
    /// A sync reads only the files the lane changed; it does not walk the tree
    /// again. So a path the base's discovery refused, or skipped for size, is
    /// still a place a caller can hide — unless the overlay now supplies an
    /// extraction for that path or records it deleted. Those are dropped; the
    /// rest is charged exactly as the base generation charged it, plus the
    /// paths the lane's own syncs were refused.
    ///
    /// A base whose build never measured discovery stays unmeasured
    /// ([`devmap_analyze::DiscoveryCoverage::none`]): reporting zero refusals
    /// for a tree nobody walked would claim it was seen in full.
    fn merged_discovery_coverage(&self) -> Result<devmap_analyze::DiscoveryCoverage> {
        let measured = self
            .base
            .latest_analysis()?
            .is_some_and(|summary| summary.discovery_refused_files.is_some());
        if !measured {
            return Ok(devmap_analyze::DiscoveryCoverage::none());
        }
        let mut inventory = self.base.latest_discovery_inventory()?;
        let resolved_by_overlay = |path: &str| {
            self.overlay.added_extractions.contains_key(path)
                || self.overlay.is_file_tombstoned(Path::new(path))
        };
        inventory
            .refusals
            .retain(|row| !resolved_by_overlay(&row.path));
        inventory
            .over_limit
            .retain(|row| !resolved_by_overlay(&row.path));
        // What the lane itself was refused, after the base's row for the same
        // path was dropped above.
        inventory
            .refusals
            .extend(
                self.overlay
                    .refusals()
                    .map(|(path, reason)| devmap_store::DiscoveryRefusal {
                        path: path.to_string(),
                        reason: reason.to_string(),
                    }),
            );
        Ok(inventory.coverage())
    }

    /// Recompute whole-graph liveness and abandoned-cycle clusters over the
    /// merged base + delta extractions, caching the result until the overlay is
    /// rebuilt.
    ///
    /// Checks `cancel` before and between every expensive phase; a cancelled
    /// recomputation returns [`crate::cancel::QueryCancelled`] and leaves the
    /// cache untouched.
    fn recompute_dead_analysis(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<Arc<CachedDeadAnalysis>>> {
        let mut guard = self
            .merged_dead_analysis
            .lock()
            .map_err(|_| anyhow::anyhow!("StackedStore merged_dead_analysis mutex poisoned"))?;
        if let Some(cached) = guard.as_ref() {
            return Ok(Some(Arc::clone(cached)));
        }
        cancel.check()?;
        let Some(generation) = self.base.latest_generation_id()? else {
            return Ok(None);
        };
        let mut extractions = self.merged_extractions_cancellable(cancel)?;
        extractions.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        cancel.check()?;

        let mut resolver = resolver_with_manifests(&self.worktree_root, cancel)?;
        resolver.index_extractions(&extractions);
        mark_unvouched_go_dirs(&mut resolver, &self.worktree_root, &extractions);
        cancel.check()?;
        let resolution = resolver.resolve_all(&extractions)?;
        cancel.check()?;

        let discovery = self.merged_discovery_coverage()?;
        let discovery_refused = discovery.refused_files();
        let liveness =
            devmap_analyze::analyze_liveness_with_coverage(&extractions, &resolution, discovery);
        cancel.check()?;

        let mut dead_clusters = devmap_analyze::dead_clusters::dead_clusters_with(
            &extractions,
            &resolution,
            &liveness.exempt_names,
            &liveness.unresolved_names,
        );
        let degraded = !liveness.coverage.is_complete();
        for cluster in &mut dead_clusters.clusters {
            cluster.confidence = liveness
                .coverage
                .cap_cluster(cluster.confidence, cluster.size);
            if degraded {
                cluster.reason.push_str(
                    " — but call extraction did not cover every file, and one \
                     missed call edge into this component makes the whole \
                     finding wrong",
                );
            }
        }
        cancel.check()?;

        let lang_by_path: HashMap<&str, &str> = extractions
            .iter()
            .map(|ext| (ext.file_path.as_str(), ext.language.as_str()))
            .collect();
        let ext_by_path: HashMap<&str, &Extraction> = extractions
            .iter()
            .map(|ext| (ext.file_path.as_str(), ext))
            .collect();
        let mut grouped_exempt: BTreeMap<(String, Option<String>), u64> = BTreeMap::new();
        let mut exempt_rows = Vec::new();
        let mut non_exempt: Vec<(devmap_analyze::DeadSymbolReport, Vec<String>)> = Vec::new();
        for report in liveness.reports {
            if report.is_exempt {
                let lang = lang_by_path
                    .get(report.file_path.as_str())
                    .copied()
                    .unwrap_or("")
                    .to_string();
                *grouped_exempt
                    .entry((lang, report.exemption_reason.clone()))
                    .or_default() += 1;
                exempt_rows.push((report.file_path, report.exemption_reason));
            } else {
                let kinds =
                    dead_row_kinds(ext_by_path.get(report.file_path.as_str()).copied(), &report);
                non_exempt.push((report, kinds));
            }
        }
        let excluded = devmap_analyze::model::ExcludedPopulation::from_grouped_rows(
            grouped_exempt
                .into_iter()
                .map(|((lang, reason), count)| (lang, reason, count)),
        );
        non_exempt.sort_by(|(a, _), (b, _)| {
            b.confidence
                .total_cmp(&a.confidence)
                .then_with(|| a.file_path.cmp(&b.file_path))
                .then_with(|| a.symbol_name.cmp(&b.symbol_name))
        });
        let (non_exempt_rows, non_exempt_kinds): (Vec<_>, Vec<_>) = non_exempt.into_iter().unzip();
        let total_non_exempt = non_exempt_rows.len();
        let languages_by_path: HashMap<String, String> = lang_by_path
            .iter()
            .map(|(path, lang)| ((*path).to_string(), (*lang).to_string()))
            .collect();

        let budget_gaps = resolution.budget_gaps();
        let budget_reason = (!budget_gaps.is_empty()).then(|| {
            budget_gaps
                .iter()
                .map(devmap_resolve::model::ResolutionBudgetGap::describe)
                .collect::<Vec<_>>()
                .join("; ")
        });
        let corpus_wide = budget_reason.is_some();
        let status = match devmap_analyze::combine_reasons(
            liveness.coverage.degraded_reason(),
            budget_reason,
        ) {
            None => devmap_analyze::model::AnalysisStatus::Ok,
            Some(reason) => devmap_analyze::model::AnalysisStatus::Partial { reason },
        };
        let partial_causes = matches!(
            status,
            devmap_analyze::model::AnalysisStatus::Partial { .. }
        )
        .then(|| devmap_analyze::model::PartialCauses {
            parse_failed: liveness.coverage.parse_failed_files,
            pattern_recovered: liveness.coverage.pattern_recovered_files,
            call_blind: liveness.coverage.call_blind_files,
            over_limit: liveness.coverage.over_limit_files,
            partial_charged: liveness.coverage.partial_parse_files,
            discovery_refused,
            corpus_wide,
        });
        let rate = devmap_analyze::resolution_rate(&extractions, &resolution);
        let analysis = Some(devmap_analyze::model::AnalysisDisclosure {
            total_files: extractions.len(),
            total_symbols: extractions.iter().map(|e| e.symbols.len()).sum(),
            total_edges: resolution.edges.len(),
            status,
            partial_causes,
            unresolved_calls: Some(resolution.unresolved.len()),
            resolution_rate: Some(devmap_analyze::model::AttributionCoverage {
                unresolved_sites: rate.unresolved_sites,
                explained_sites: rate.explained_sites,
            }),
        });

        let unwired = devmap_analyze::unwired_candidates(&extractions, &resolution.edges);
        cancel.check()?;

        let built = Arc::new(CachedDeadAnalysis {
            generation,
            analysis,
            dead_clusters: Some(dead_clusters),
            unwired: Some(unwired),
            non_exempt_rows,
            non_exempt_kinds,
            total_non_exempt,
            excluded,
            exempt_rows,
            languages_by_path,
        });
        *guard = Some(Arc::clone(&built));
        Ok(Some(built))
    }

    /// The analysis status of what this lane answers from.
    ///
    /// With no delta changes that is the base generation's own. On a dirty lane
    /// it is the status recomputed over the merged base and delta extractions,
    /// the one [`Self::dead_page`] reports, so a parse gap in a dirty file
    /// shows and a base gap the lane repaired does not linger.
    pub fn merged_analysis_disclosure(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<devmap_analyze::model::AnalysisDisclosure>> {
        if !self.has_delta_changes() {
            return Ok(self.base.latest_analysis_disclosure()?);
        }
        Ok(self
            .recompute_dead_analysis(cancel)?
            .and_then(|cached| cached.analysis.clone()))
    }

    pub fn dead_page(
        &self,
        limit: usize,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<DeadPage>> {
        self.dead_page_filtered(limit, None, cancel)
    }

    pub fn dead_page_filtered(
        &self,
        limit: usize,
        filter: Option<&devmap_store::DeadFilter>,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<DeadPage>> {
        if !self.has_delta_changes() {
            return Ok(self.base.dead_page_filtered(limit, filter)?);
        }
        if let Some(f) = filter {
            devmap_store::checked_min_confidence(f.min_confidence)?;
        }
        let Some(cached) = self.recompute_dead_analysis(cancel)? else {
            return Ok(None);
        };
        let Some(f) = filter.filter(|f| !f.is_empty()) else {
            let rows = cached.non_exempt_rows.iter().take(limit).cloned().collect();
            return Ok(Some(DeadPage {
                generation: cached.generation,
                analysis: cached.analysis.clone(),
                dead_clusters: cached.dead_clusters.clone(),
                unwired: cached.unwired.clone(),
                rows,
                total_non_exempt: cached.total_non_exempt,
                excluded: cached.excluded.clone(),
            }));
        };
        // The same predicates `Store::dead_page_filtered` applies in SQL, over
        // the merged rows: `paths` and `languages` narrow rows, the exempt
        // population and unreachable files; `kinds` and `min_confidence`
        // narrow rows only.
        let file_matches = |path: &str| {
            let path_ok = f.paths.is_empty()
                || f.paths
                    .iter()
                    .any(|prefix| crate::scope::under_prefix(path, prefix));
            let lang_ok = f.languages.is_empty()
                || cached.languages_by_path.get(path).is_some_and(|lang| {
                    let lang = lang.to_lowercase();
                    f.languages.contains(&lang)
                });
            path_ok && lang_ok
        };
        let min_millis = (f.min_confidence > 0.0)
            .then(|| devmap_extract::model::confidence_millis(f.min_confidence));
        let mut rows = Vec::new();
        let mut total_non_exempt = 0usize;
        for (row, kinds) in cached.non_exempt_rows.iter().zip(&cached.non_exempt_kinds) {
            if !file_matches(&row.file_path) {
                continue;
            }
            if !f.kinds.is_empty() && !kinds.iter().any(|kind| f.kinds.contains(kind)) {
                continue;
            }
            if min_millis
                .is_some_and(|min| devmap_extract::model::confidence_millis(row.confidence) < min)
            {
                continue;
            }
            total_non_exempt += 1;
            if rows.len() < limit {
                rows.push(row.clone());
            }
        }
        let mut grouped_exempt: BTreeMap<(String, Option<String>), u64> = BTreeMap::new();
        for (path, reason) in &cached.exempt_rows {
            if !file_matches(path) {
                continue;
            }
            let lang = cached
                .languages_by_path
                .get(path)
                .cloned()
                .unwrap_or_default();
            *grouped_exempt.entry((lang, reason.clone())).or_default() += 1;
        }
        let excluded = devmap_analyze::model::ExcludedPopulation::from_grouped_rows(
            grouped_exempt
                .into_iter()
                .map(|((lang, reason), count)| (lang, reason, count)),
        );
        let mut dead_clusters = cached.dead_clusters.clone();
        let mut unwired = cached.unwired.clone();
        if !f.paths.is_empty() || !f.languages.is_empty() {
            if let Some(ref mut scan) = dead_clusters {
                scan.unreachable_files.retain(|path| file_matches(path));
            }
            if let Some(ref mut scan) = unwired {
                scan.retain_paths(file_matches);
            }
        }
        if f.min_confidence > 0.0 {
            if let Some(ref mut scan) = unwired {
                scan.filter_by_confidence(f.min_confidence);
            }
        }
        Ok(Some(DeadPage {
            generation: cached.generation,
            analysis: cached.analysis.clone(),
            dead_clusters,
            unwired,
            rows,
            total_non_exempt,
            excluded,
        }))
    }

    pub fn callers_page(
        &self,
        targets: &[String],
        exclude_file: &str,
        min_confidence: f32,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<CallersPage>> {
        if !self.has_delta_changes() {
            return Ok(self
                .base
                .callers_page(targets, exclude_file, min_confidence)?);
        }
        let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;
        let Some((generation, index)) = self.generation_edges_with_id(cancel)? else {
            return Ok(None);
        };
        let mut callers = Vec::new();
        let mut total_unfiltered = 0usize;
        let target_set: BTreeSet<&str> = targets.iter().map(String::as_str).collect();
        for target in target_set {
            for id in index.into_target_symbol(target) {
                if index.kind(*id) != devmap_extract::model::EdgeKind::Calls
                    || index.source_file(*id) == exclude_file
                {
                    continue;
                }
                total_unfiltered += 1;
                if index.admits(*id, min_confidence) {
                    callers.push(index.stored_edge(*id));
                }
            }
        }
        callers.sort_by(|left, right| {
            right
                .confidence
                .total_cmp(&left.confidence)
                .then_with(|| left.target_symbol.cmp(&right.target_symbol))
                .then_with(|| left.source_file.cmp(&right.source_file))
                .then_with(|| left.source_symbol.cmp(&right.source_symbol))
        });
        Ok(Some(CallersPage {
            generation,
            callers,
            total_unfiltered,
        }))
    }

    pub fn latest_parse_failures(&self) -> Result<(usize, Vec<String>)> {
        let (base_total, base_paths) = self.base.latest_parse_failures()?;
        if !self.has_delta_changes() {
            return Ok((base_total, base_paths));
        }
        let mut paths: Vec<String> = base_paths
            .into_iter()
            .filter(|p| {
                let pr = Path::new(p);
                !self.overlay.is_file_tombstoned(pr)
                    && !self.overlay.modified_files.contains_key(pr)
            })
            .collect();
        for (path, ext) in &self.overlay.added_extractions {
            if matches!(
                ext.parse_outcome,
                devmap_extract::model::ParseOutcome::Failed { .. }
            ) {
                paths.push(path.clone());
            }
        }
        paths.sort();
        paths.dedup();
        let total = paths.len();
        Ok((total, paths))
    }

    pub fn merged_extractions_cancellable(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Vec<Extraction>> {
        let mut exts = self
            .base
            .latest_extractions_until(&mut || cancel.check().is_err())?
            .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
        if !self.has_delta_changes() {
            return Ok(exts);
        }
        exts.retain(|ext| {
            let p = Path::new(&ext.file_path);
            !self.overlay.is_file_tombstoned(p) && !self.overlay.modified_files.contains_key(p)
        });
        for ext in self.overlay.added_extractions.values() {
            exts.push(ext.clone());
        }
        Ok(exts)
    }

    /// Trimmed non-empty docstrings for the base generation merged with delta
    /// overrides for changed files only.
    ///
    /// Reads base docstrings from the base store's generation-keyed cache
    /// (`latest_docstrings_until`) without cloning the base map, and builds a
    /// small delta map solely from the lane's `added_extractions`.
    pub fn merged_docstrings_cancellable(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<MergedDocstrings> {
        let base = self
            .base
            .latest_docstrings_until(&mut || cancel.check().is_err())?
            .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
        if !self.has_delta_changes() {
            return Ok(MergedDocstrings { base, delta: None });
        }
        let mut overridden_files = HashSet::new();
        for path in self.overlay.modified_files.keys() {
            overridden_files.insert(path.to_string_lossy().into_owned());
        }
        for path in &self.overlay.tombstoned_files {
            overridden_files.insert(path.to_string_lossy().into_owned());
        }
        let mut delta_docstrings = HashMap::new();
        for (path, ext) in &self.overlay.added_extractions {
            overridden_files.insert(path.clone());
            for symbol in &ext.symbols {
                if let Some(doc) = symbol
                    .docstring
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    delta_docstrings.insert(symbol.qualified_name.clone(), doc.to_string());
                }
            }
        }
        Ok(MergedDocstrings {
            base,
            delta: Some(DeltaDocstrings {
                overridden_files,
                docstrings: delta_docstrings,
            }),
        })
    }

    pub fn latest_clone_candidates(&self) -> Result<(Vec<devmap_analyze::CloneCandidate>, usize)> {
        if !self.has_delta_changes() {
            return Ok(self.base.latest_clone_candidates()?);
        }
        let mut excluded_paths: HashSet<&str> = HashSet::new();
        for path in &self.overlay.tombstoned_files {
            if let Some(s) = path.to_str() {
                excluded_paths.insert(s);
            }
        }
        for path in self.overlay.modified_files.keys() {
            if let Some(s) = path.to_str() {
                excluded_paths.insert(s);
            }
        }
        let (mut candidates, mut unsigned) = self
            .base
            .latest_clone_candidates_excluding(&excluded_paths)?;
        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        let delta_extractions: Vec<Extraction> = dirty_paths
            .into_iter()
            .filter_map(|path| self.overlay.added_extractions.get(path).cloned())
            .collect();
        candidates.extend(devmap_analyze::candidates_from_extractions(
            &delta_extractions,
        ));
        unsigned += devmap_analyze::clone_coverage(&delta_extractions).unsigned_symbols;
        Ok((candidates, unsigned))
    }

    /// Read base generation architecture merged with per-worktree `delta.sqlite`
    /// overrides (dirty files, tombstones, and language-aware resolved edges).
    pub fn latest_architecture(&self) -> Result<Option<devmap_store::StoredArchitecture>> {
        self.latest_architecture_with_cancel(&crate::cancel::Cancel::new())
    }

    /// Read base generation architecture merged with per-worktree `delta.sqlite`
    /// overrides using the stacked language-aware edge resolver, honoring
    /// cooperative query cancellation.
    pub fn latest_architecture_with_cancel(
        &self,
        cancel: &crate::cancel::Cancel,
    ) -> Result<Option<devmap_store::StoredArchitecture>> {
        let Some(base_arch) = self.base.latest_architecture()? else {
            return Ok(None);
        };
        let Some(delta) = self.delta.as_ref() else {
            if !self.has_delta_changes() {
                return Ok(Some(base_arch));
            }
            let overrides = self.architecture_overrides_from_overlay();
            return if let Some((_, merged_edges)) = self.generation_edges_with_id(cancel)? {
                Ok(Some(
                    crate::architecture::merge_architecture_with_resolved_edges(
                        base_arch,
                        &overrides,
                        &merged_edges,
                    ),
                ))
            } else {
                Ok(Some(base_arch))
            };
        };
        let mut overrides = delta.load_architecture_overrides()?;
        // Backward compatibility for legacy 3-table `delta.sqlite` files that
        // predate `delta_file_subsystems`: synthesize file-subsystem records
        // from the in-memory overlay extractions for any dirty non-tombstoned
        // files missing from `overrides.file_subsystems`.
        if !self.overlay.added_extractions.is_empty() {
            let existing: HashSet<&str> = overrides
                .file_subsystems
                .iter()
                .map(|r| r.path.as_str())
                .collect();
            let tombstoned: HashSet<&str> = overrides
                .tombstoned_paths
                .iter()
                .map(String::as_str)
                .collect();
            let mut missing = Vec::new();
            for (path, ext) in &self.overlay.added_extractions {
                if !existing.contains(path.as_str()) && !tombstoned.contains(path.as_str()) {
                    let subsystem_id = devmap_store::architecture::subsystem_id_for_path(path);
                    let (layer_name, _) =
                        devmap_store::architecture::infer_layer(&subsystem_id, &[path.as_str()]);
                    missing.push(devmap_store::DeltaFileSubsystemRecord {
                        path: path.clone(),
                        subsystem_id,
                        layer_name: layer_name.to_string(),
                        is_entry_point: devmap_store::architecture::is_entry_point_extraction(ext),
                        symbol_count: ext.symbols.len() as u32,
                    });
                }
            }
            overrides.file_subsystems.extend(missing);
        }
        if overrides.dirty_paths.is_empty()
            && overrides.file_subsystems.is_empty()
            && overrides.subsystem_edges.is_empty()
        {
            return Ok(Some(base_arch));
        }
        if let Some((_, merged_edges)) = self.generation_edges_with_id(cancel)? {
            return Ok(Some(
                crate::architecture::merge_architecture_with_resolved_edges(
                    base_arch,
                    &overrides,
                    &merged_edges,
                ),
            ));
        }
        let snapshot = delta.load_snapshot()?;
        Ok(Some(crate::architecture::merge_architecture_with_delta(
            base_arch,
            &overrides,
            &snapshot.symbols,
            &snapshot.edges,
        )))
    }

    fn architecture_overrides_from_overlay(&self) -> devmap_store::DeltaArchitectureOverrides {
        let mut dirty_paths: BTreeSet<String> = BTreeSet::new();
        let mut tombstoned_paths: BTreeSet<String> = BTreeSet::new();
        for p in &self.overlay.tombstoned_files {
            if let Some(s) = p.to_str() {
                dirty_paths.insert(s.to_string());
                tombstoned_paths.insert(s.to_string());
            }
        }
        for p in self.overlay.modified_files.keys() {
            if let Some(s) = p.to_str() {
                dirty_paths.insert(s.to_string());
            }
        }
        let mut file_subsystems = Vec::new();
        for (path, ext) in &self.overlay.added_extractions {
            dirty_paths.insert(path.clone());
            if !tombstoned_paths.contains(path) {
                let subsystem_id = devmap_store::architecture::subsystem_id_for_path(path);
                let (layer_name, _) =
                    devmap_store::architecture::infer_layer(&subsystem_id, &[path.as_str()]);
                file_subsystems.push(devmap_store::DeltaFileSubsystemRecord {
                    path: path.clone(),
                    subsystem_id,
                    layer_name: layer_name.to_string(),
                    is_entry_point: devmap_store::architecture::is_entry_point_extraction(ext),
                    symbol_count: ext.symbols.len() as u32,
                });
            }
        }
        devmap_store::DeltaArchitectureOverrides {
            file_subsystems,
            subsystem_edges: Vec::new(),
            tombstoned_paths: tombstoned_paths.into_iter().collect(),
            dirty_paths: dirty_paths.into_iter().collect(),
        }
    }

    pub fn latest_clone_block_candidates(&self) -> Result<Vec<devmap_analyze::CloneCandidate>> {
        let mut candidates = self.base.latest_clone_block_candidates()?;
        if !self.has_delta_changes() {
            return Ok(candidates);
        }
        candidates.retain(|cand| {
            let p = Path::new(&cand.file_path);
            !self.overlay.is_file_tombstoned(p)
                && !self.overlay.modified_files.contains_key(p)
                && !self.overlay.is_symbol_tombstoned(&cand.qualified_name)
        });
        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        for path in dirty_paths {
            if let Some(ext) = self.overlay.added_extractions.get(path) {
                for block in &ext.clone_blocks {
                    candidates.push(devmap_analyze::CloneCandidate {
                        repo: None,
                        file_path: path.clone(),
                        symbol_name: block.owner_name.clone(),
                        qualified_name: block.owner_qualified_name.clone(),
                        span_start: block.span.start_byte,
                        span_end: block.span.end_byte,
                        kind: devmap_extract::model::SymbolKind::Function,
                        exact: block.exact,
                        structural: block.structural,
                        nodes: block.nodes,
                        sketch: block.sketch,
                        is_block: true,
                        block_kind: Some(block.block_kind.clone()),
                    });
                }
            }
        }
        Ok(candidates)
    }

    pub fn latest_symbol_sizes(&self) -> Result<(Vec<devmap_analyze::SymbolSizeRecord>, usize)> {
        if !self.has_delta_changes() {
            return Ok(self.base.latest_symbol_sizes()?);
        }
        let mut excluded_paths: HashSet<&str> = HashSet::new();
        for path in &self.overlay.tombstoned_files {
            if let Some(s) = path.to_str() {
                excluded_paths.insert(s);
            }
        }
        for path in self.overlay.modified_files.keys() {
            if let Some(s) = path.to_str() {
                excluded_paths.insert(s);
            }
        }
        let (mut records, unrecognized) =
            self.base.latest_symbol_sizes_excluding(&excluded_paths)?;
        records.retain(|rec| !self.overlay.is_symbol_tombstoned(&rec.qualified_name));
        let mut dirty_paths: Vec<&String> = self.overlay.added_extractions.keys().collect();
        dirty_paths.sort();
        for path in dirty_paths {
            if let Some(ext) = self.overlay.added_extractions.get(path) {
                for sym in &ext.symbols {
                    if sym.kind == devmap_extract::model::SymbolKind::File {
                        continue;
                    }
                    records.push(devmap_analyze::SymbolSizeRecord {
                        file_path: path.clone(),
                        symbol_name: sym.name.clone(),
                        qualified_name: sym.qualified_name.clone(),
                        kind: sym.kind,
                        span_start: sym.span.start_byte,
                        span_end: sym.span.end_byte,
                        is_exported: sym.is_exported,
                        body_nodes: sym.body_signature.map(|sig| sig.nodes),
                    });
                }
            }
        }
        Ok((records, unrecognized))
    }

    pub fn search_literals(
        &self,
        query: &str,
        exact: bool,
        page_cap: usize,
    ) -> Result<Option<devmap_store::LiteralPage>> {
        if !self.has_delta_changes() {
            return Ok(self.base.search_literals(query, exact, page_cap)?);
        }
        let fetch = page_cap.saturating_add(self.overlay.modified_files.len() * 16 + 64);
        let Some(base_page) = self.base.search_literals(query, exact, fetch)? else {
            return Ok(None);
        };
        let mut rows: Vec<devmap_store::StoredLiteral> = base_page
            .rows
            .into_iter()
            .filter(|lit| {
                let p = Path::new(&lit.file_path);
                !self.overlay.is_file_tombstoned(p) && !self.overlay.modified_files.contains_key(p)
            })
            .collect();
        for (path, ext) in &self.overlay.added_extractions {
            for lit in &ext.literals {
                let matched = if exact {
                    lit.value == query
                } else {
                    lit.value.contains(query)
                };
                if matched {
                    rows.push(devmap_store::StoredLiteral {
                        file_path: path.clone(),
                        line: lit.line,
                        span_start: u32::try_from(lit.start_byte).unwrap_or(u32::MAX),
                        value: lit.value.clone(),
                        qualified_name: lit.enclosing_qualified_name.clone(),
                        symbol_name: lit.enclosing_name.clone(),
                    });
                }
            }
        }
        rows.sort_by(|a, b| {
            a.file_path
                .cmp(&b.file_path)
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.span_start.cmp(&b.span_start))
        });
        let total = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        if rows.len() > page_cap.max(1) {
            rows.truncate(page_cap.max(1));
        }
        Ok(Some(devmap_store::LiteralPage { total, rows }))
    }
    pub fn status(&self) -> Result<StackedStatus> {
        let delta_bytes = self.delta.as_ref().map_or(0, DeltaStore::bytes_on_disk);
        let dirty_files = self.overlay.modified_files.len();
        let delta_symbols: usize = self
            .overlay
            .added_extractions
            .values()
            .map(|e| e.symbols.len())
            .sum();
        Ok(StackedStatus {
            worktree_root: self.worktree_root.to_string_lossy().into_owned(),
            base_generation_id: self.lease.generation_id,
            base_dir: self.lease.base_dir().to_string_lossy().into_owned(),
            dirty_files,
            tombstoned_files: self.overlay.tombstoned_files.len(),
            delta_symbols,
            delta_edges: self.overlay.delta_edges.len(),
            delta_bytes,
            needs_rebase: dirty_files > self.lease.rebases_after_dirty_files
                || delta_bytes > self.lease.rebases_after_delta_bytes,
        })
    }
}

/// What a changed path is to the lane.
#[cfg_attr(not(feature = "parse"), allow(dead_code))]
enum WorktreeSource {
    /// A regular file, or an in-repository symlink to one, under its own name.
    File,
    /// No source under this name, so whatever the base had there is deleted.
    Gone,
    /// A link the repository does not contain, with the reason discovery
    /// records: a hole in what the lane has read, not a deletion.
    Refused(String),
}

/// What `rel_path` is under `worktree_root`, matching cold discovery
/// (`devmap_extract::candidate_kind`).
///
/// `Gone` covers an absent path (including `ENOTDIR` when an ancestor became a
/// regular file), a directory or linked directory, a special file, and a path
/// reached through a linked directory, which discovery never descends and whose
/// bytes can lie outside the repository. A dangling or root-escaping link is
/// `Refused` where the cold walk charges it: under a source name, or when it
/// names a directory. `Err` when stat or canonicalization could not decide
/// (e.g. `EACCES`, symlink loop, I/O error).
fn classify_worktree_file(
    worktree_root: &Path,
    policy: &devmap_extract::PathPolicy,
    rel_path: &str,
) -> Result<WorktreeSource> {
    let full = worktree_root.join(rel_path);
    for ancestor in Path::new(rel_path).ancestors().skip(1) {
        let linked = !ancestor.as_os_str().is_empty()
            && fs::symlink_metadata(worktree_root.join(ancestor))
                .is_ok_and(|meta| meta.file_type().is_symlink());
        if linked {
            return Ok(WorktreeSource::Gone);
        }
    }
    match fs::symlink_metadata(&full) {
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(WorktreeSource::Gone);
        }
        Err(err) => {
            return Err(err).with_context(|| format!("cannot stat {}", full.display()));
        }
        Ok(_) => {}
    }
    Ok(match devmap_extract::candidate_kind(worktree_root, &full) {
        devmap_extract::CandidateKind::File { .. } => WorktreeSource::File,
        devmap_extract::CandidateKind::Refused(reason)
            if policy.evaluate(rel_path).is_indexable()
                || fs::metadata(&full).is_ok_and(|target| target.is_dir()) =>
        {
            WorktreeSource::Refused(reason.to_string())
        }
        devmap_extract::CandidateKind::Refused(_)
        | devmap_extract::CandidateKind::Absent
        | devmap_extract::CandidateKind::Directory
        | devmap_extract::CandidateKind::LinkedDirectory
        | devmap_extract::CandidateKind::NotUnderThisName
        | devmap_extract::CandidateKind::Other => WorktreeSource::Gone,
        devmap_extract::CandidateKind::Undecidable(reason) => {
            bail!("cannot stat {}: {reason}", full.display())
        }
    })
}

/// Whether `c` is a combining diacritical mark stripped inside tokens by
/// SQLite FTS5 `unicode61` (`remove_diacritics 1`, matching
/// `sqlite3Fts5UnicodeIsdiacritic`).
fn is_fts5_diacritic(c: char) -> bool {
    let cp = c as u32;
    const MASK0: u32 = 0x0802_9FDF;
    const MASK1: u32 = 0x0003_61F8;
    if !(768..=817).contains(&cp) {
        return false;
    }
    if cp < 768 + 32 {
        (MASK0 & (1u32 << (cp - 768))) != 0
    } else {
        (MASK1 & (1u32 << (cp - 768 - 32))) != 0
    }
}

/// Remove diacritics from a folded Unicode codepoint under SQLite FTS5
/// `unicode61` default mode (`remove_diacritics 1`, matching SQLite's
/// `fts5_remove_diacritic(c, bComplex = 0)`).
fn fts5_remove_diacritic_r1(c: char) -> char {
    const HIBIT: u8 = 0x80;
    const A_DIA: [u16; 126] = [
        0, 1797, 1848, 1859, 1891, 1928, 1940, 1995, 2024, 2040, 2060, 2110, 2168, 2206, 2264,
        2286, 2344, 2383, 2472, 2488, 2516, 2596, 2668, 2732, 2782, 2842, 2894, 2954, 2984, 3000,
        3028, 3336, 3456, 3696, 3712, 3728, 3744, 3766, 3832, 3896, 3912, 3928, 3944, 3968, 4008,
        4040, 4056, 4106, 4138, 4170, 4202, 4234, 4266, 4296, 4312, 4344, 4408, 4424, 4442, 4472,
        4488, 4504, 6148, 6198, 6264, 6280, 6360, 6429, 6505, 6529, 61448, 61468, 61512, 61534,
        61592, 61610, 61642, 61672, 61688, 61704, 61726, 61784, 61800, 61816, 61836, 61880, 61896,
        61914, 61948, 61998, 62062, 62122, 62154, 62184, 62200, 62218, 62252, 62302, 62364, 62410,
        62442, 62478, 62536, 62554, 62584, 62604, 62640, 62648, 62656, 62664, 62730, 62766, 62830,
        62890, 62924, 62974, 63032, 63050, 63082, 63118, 63182, 63242, 63274, 63310, 63368, 63390,
    ];
    const A_CHAR: [u8; 126] = [
        0,
        b'a',
        b'c',
        b'e',
        b'i',
        b'n',
        b'o',
        b'u',
        b'y',
        b'y',
        b'a',
        b'c',
        b'd',
        b'e',
        b'e',
        b'g',
        b'h',
        b'i',
        b'j',
        b'k',
        b'l',
        b'n',
        b'o',
        b'r',
        b's',
        b't',
        b'u',
        b'u',
        b'w',
        b'y',
        b'z',
        b'o',
        b'u',
        b'a',
        b'i',
        b'o',
        b'u',
        b'u' | HIBIT,
        b'a' | HIBIT,
        b'g',
        b'k',
        b'o',
        b'o' | HIBIT,
        b'j',
        b'g',
        b'n',
        b'a' | HIBIT,
        b'a',
        b'e',
        b'i',
        b'o',
        b'r',
        b'u',
        b's',
        b't',
        b'h',
        b'a',
        b'e',
        b'o' | HIBIT,
        b'o',
        b'o' | HIBIT,
        b'y',
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        b'a',
        b'b',
        b'c' | HIBIT,
        b'd',
        b'd',
        b'e' | HIBIT,
        b'e',
        b'e' | HIBIT,
        b'f',
        b'g',
        b'h',
        b'h',
        b'i',
        b'i' | HIBIT,
        b'k',
        b'l',
        b'l' | HIBIT,
        b'l',
        b'm',
        b'n',
        b'o' | HIBIT,
        b'p',
        b'r',
        b'r' | HIBIT,
        b'r',
        b's',
        b's' | HIBIT,
        b't',
        b'u',
        b'u' | HIBIT,
        b'v',
        b'w',
        b'w',
        b'x',
        b'y',
        b'z',
        b'h',
        b't',
        b'w',
        b'y',
        b'a',
        b'a' | HIBIT,
        b'a' | HIBIT,
        b'a' | HIBIT,
        b'e',
        b'e' | HIBIT,
        b'e' | HIBIT,
        b'i',
        b'o',
        b'o' | HIBIT,
        b'o' | HIBIT,
        b'o' | HIBIT,
        b'u',
        b'u' | HIBIT,
        b'u' | HIBIT,
        b'y',
    ];
    let cp = c as u32;
    if !(128..65536).contains(&cp) {
        return c;
    }
    let key = (cp << 3) | 0x07;
    let idx = A_DIA
        .partition_point(|&entry| u32::from(entry) <= key)
        .saturating_sub(1);
    let ch = A_CHAR[idx];
    if (ch & HIBIT) != 0 {
        return c;
    }
    let base = u32::from(A_DIA[idx] >> 3);
    let span = u32::from(A_DIA[idx] & 0x07);
    if cp > base + span {
        c
    } else {
        char::from(ch & 0x7F)
    }
}

/// Tokenize text under SQLite FTS5 `unicode61` (`remove_diacritics 1`) rules:
/// Unicode letters and decimal digits form tokens (case-folded with Latin
/// diacritics stripped); combining diacritical marks inside tokens are ignored
/// rather than splitting tokens; underscores, punctuation, and whitespace are
/// separators.
fn fts_unicode61_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if is_fts5_diacritic(c) {
            continue;
        }
        if c.is_alphanumeric() {
            if c == '\u{0130}' {
                current.push('i');
            } else {
                for lc in c.to_lowercase() {
                    if !is_fts5_diacritic(lc) {
                        current.push(fts5_remove_diacritic_r1(lc));
                    }
                }
            }
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Whether `haystack` contains an adjacent token run matching `phrase` with a
/// prefix match on its last token (matching FTS5 `"t0 t1 ... tk"*`).
fn phrase_matches_tokens(haystack: &[String], phrase: &[String]) -> bool {
    let Some((last, prefix)) = phrase.split_last() else {
        return false;
    };
    if haystack.len() < phrase.len() {
        return false;
    }
    haystack.windows(phrase.len()).any(|window| {
        window[..prefix.len()] == *prefix && window[prefix.len()].starts_with(last.as_str())
    })
}

fn bare_tail(symbol: &str) -> Option<&str> {
    let tail = symbol.rsplit("::").next().unwrap_or(symbol);
    let tail = tail.rsplit('.').next().unwrap_or(tail).trim();
    let tail = tail.trim_start_matches(['-', '+']);
    (!tail.is_empty()).then_some(tail)
}

fn qual_tail(symbol: &str) -> &str {
    symbol.rsplit("::").next().unwrap_or(symbol).trim()
}

fn parent_dir_str(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

struct ImportAliasMaps {
    /// `local_name -> (module_specifier, imported_name)` from `ExtractedImport::binding_pairs()`.
    symbol_aliases: BTreeMap<String, (String, String)>,
    /// `module_alias -> module_specifier` when `imported_names` is empty (excluding `.`).
    module_aliases: BTreeMap<String, String>,
}

fn import_alias_maps(ext: &Extraction) -> ImportAliasMaps {
    let mut symbol_aliases = BTreeMap::new();
    let mut module_aliases = BTreeMap::new();
    for imp in &ext.imports {
        let spec = imp.module_specifier.trim();
        for (local, imported) in imp.binding_pairs() {
            let local = local.trim();
            let imported = imported.trim();
            if !local.is_empty() && !imported.is_empty() {
                symbol_aliases.insert(local.to_string(), (spec.to_string(), imported.to_string()));
            }
        }
        if imp.imported_names.is_empty() {
            if let Some(alias) = imp.alias.as_deref().map(str::trim) {
                if !alias.is_empty() && alias != "." && !spec.is_empty() {
                    module_aliases.insert(alias.to_string(), spec.to_string());
                }
            }
        }
    }
    ImportAliasMaps {
        symbol_aliases,
        module_aliases,
    }
}

fn specifier_matches_path(specifier: &str, candidate_path: &str) -> bool {
    let mut s = specifier.trim();
    while let Some(rest) = s
        .strip_prefix("./")
        .or_else(|| s.strip_prefix("../"))
        .or_else(|| s.strip_prefix("crate::"))
        .or_else(|| s.strip_prefix("self::"))
        .or_else(|| s.strip_prefix("super::"))
    {
        s = rest;
    }
    if matches!(s, "" | "crate" | "self" | "super" | ".") {
        return false;
    }
    let cand_no_ext = candidate_path
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(candidate_path);
    let mut norm_variants = Vec::with_capacity(2);
    let slash_spec = s.replace("::", "/").trim_matches('/').to_string();
    if !slash_spec.is_empty() {
        norm_variants.push(slash_spec);
    }
    if s.contains('.') && !s.contains('/') && !s.contains("::") {
        let dot_spec = s.trim_start_matches('.').replace('.', "/");
        if !dot_spec.is_empty() && !norm_variants.contains(&dot_spec) {
            norm_variants.push(dot_spec);
        }
    }
    norm_variants.iter().any(|norm_spec| {
        cand_no_ext == norm_spec
            || cand_no_ext.ends_with(&format!("/{norm_spec}"))
            || cand_no_ext.ends_with(&format!("/{norm_spec}/mod"))
            || cand_no_ext.ends_with(&format!("/{norm_spec}/index"))
            || cand_no_ext.ends_with(&format!("/{norm_spec}/__init__"))
    })
}

/// The most base rows one callee lookup will read. A name matching more than this
/// is too common to resolve by uniqueness.
const CALLEE_LOOKUP_CEILING: usize = 4096;

/// Every base symbol the index matches for `callee`, with whether that is the
/// *whole* match set. `search_page` counts and reads in one snapshot, so
/// `exhaustive` is `rows.len() >= total`: a capped read is never mistaken for a
/// complete one.
fn base_symbols_for_callee(base: &Store, callee: &str) -> Result<(Vec<StoredSymbol>, bool)> {
    base_symbols_for_callee_within(base, callee, CALLEE_LOOKUP_CEILING)
}

fn base_symbols_for_callee_within(
    base: &Store,
    callee: &str,
    ceiling: usize,
) -> Result<(Vec<StoredSymbol>, bool)> {
    let Some(page) = base.search_page(callee, ceiling)? else {
        return Ok((Vec::new(), true));
    };
    let exhaustive = page.rows.len() >= usize::try_from(page.total).unwrap_or(usize::MAX);
    Ok((page.rows, exhaustive))
}

/// Whether any live file other than `rel_path` in the merged corpus (delta +
/// unmasked base) with a mutually admitted `LangFamily` declares a symbol whose
/// bare name matches `name`, or whether the base lookup hit its ceiling
/// (non-exhaustive, so uniqueness cannot be proven).
fn corpus_has_other_symbol_named(
    name: &str,
    rel_path: &str,
    caller_family: LangFamily,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    cancel: &crate::cancel::Cancel,
) -> Result<bool> {
    if !caller_family.admits(caller_family) {
        return Ok(true);
    }
    for (other_path, other_ext) in &overlay.added_extractions {
        if other_path == rel_path {
            continue;
        }
        let fam = LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(
            other_path,
        )));
        if !caller_family.admits(fam) {
            continue;
        }
        if other_ext
            .symbols
            .iter()
            .any(|s| s.name == name || bare_tail(&s.qualified_name) == Some(name))
        {
            return Ok(true);
        }
    }
    if !lookups.contains_key(name) {
        cancel.check()?;
        lookups.insert(name.to_string(), base_symbols_for_callee(base, name)?);
    }
    let (base_rows, base_exhaustive) = &lookups[name];
    if !*base_exhaustive {
        return Ok(true);
    }
    for sym in base_rows {
        if sym.path == rel_path {
            continue;
        }
        let p = Path::new(&sym.path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.is_symbol_tombstoned(&sym.qualified_name)
        {
            continue;
        }
        let fam = LangFamily::from_lang(devmap_extract::languages::detect_language(p));
        if !caller_family.admits(fam) {
            continue;
        }
        if sym.name == name || bare_tail(&sym.qualified_name) == Some(name) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether another visible live Go file in the same directory as `rel_path`
/// declares the same `Type.Method` (`target_qtail`), matching `devmap-resolve`'s
/// same-package ambiguity abstention for Go `ReceiverType` edges.
fn go_same_dir_has_other_method(
    rel_path: &str,
    target_qtail: &str,
    method_name: &str,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    cancel: &crate::cancel::Cancel,
) -> Result<bool> {
    let dir = parent_dir_str(rel_path);
    let caller_is_test = rel_path.ends_with("_test.go");
    for (other_path, other_ext) in &overlay.added_extractions {
        if other_path == rel_path
            || !other_path.ends_with(".go")
            || parent_dir_str(other_path) != dir
            || (!caller_is_test && other_path.ends_with("_test.go"))
        {
            continue;
        }
        if other_ext
            .symbols
            .iter()
            .any(|s| qual_tail(&s.qualified_name) == target_qtail)
        {
            return Ok(true);
        }
    }
    if !lookups.contains_key(method_name) {
        cancel.check()?;
        lookups.insert(
            method_name.to_string(),
            base_symbols_for_callee(base, method_name)?,
        );
    }
    let (base_rows, base_exhaustive) = &lookups[method_name];
    if !*base_exhaustive {
        return Ok(true);
    }
    for sym in base_rows {
        if sym.path == rel_path
            || !sym.path.ends_with(".go")
            || parent_dir_str(&sym.path) != dir
            || (!caller_is_test && sym.path.ends_with("_test.go"))
        {
            continue;
        }
        let p = Path::new(&sym.path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.is_symbol_tombstoned(&sym.qualified_name)
        {
            continue;
        }
        if qual_tail(&sym.qualified_name) == target_qtail {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_jvm_plain_ident(segment: &str) -> bool {
    let mut chars = segment.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Mirror `devmap_resolve::Resolver::jvm_qualified_member` over delta + unmasked
/// base files without relaxing `LangFamily::admits`.
///
/// Kotlin and Java live in separate families (`LangFamily::Kotlin` vs
/// `LangFamily::Java`), so bare calls never cross between them. Qualified calls
/// (`LegacyMath.twice(2)`, `Registry.INSTANCE.register(1)`,
/// `com.fx.app.Registry.INSTANCE.register(1)`) cross through explicit imports,
/// same-package declarations, or fully-qualified package prefixes, reading
/// `jvm_package` lazily only for the candidate `.java`/`.kt` files that declare
/// `Type.member`.
#[allow(clippy::too_many_arguments)]
fn resolve_stacked_jvm_qualified_member(
    rel_path: &str,
    ext: &Extraction,
    raw_recv: &str,
    callee: &str,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    jvm_packages: &mut HashMap<String, Option<String>>,
    cancel: &crate::cancel::Cancel,
) -> Result<Option<(String, String)>> {
    let receiver = raw_recv
        .strip_suffix(".INSTANCE")
        .or_else(|| raw_recv.strip_suffix(".Companion"))
        .unwrap_or(raw_recv);
    let parts: Vec<&str> = receiver.split('.').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || !is_jvm_plain_ident(part))
    {
        return Ok(None);
    }

    let (want_pkg_exact, type_name, imported_specs): (Option<String>, String, Vec<String>) =
        if let [only] = parts.as_slice() {
            // Kotlin `import com.fx.LegacyMath as LM`: resolve alias to target package+type.
            let aliased = ext.imports.iter().find_map(|imp| {
                if imp.alias.as_deref().map(str::trim) != Some(*only) {
                    return None;
                }
                let spec = imp.module_specifier.trim();
                if spec.is_empty() || spec.ends_with(".*") {
                    return None;
                }
                Some(spec.to_string())
            });
            if let Some(spec) = aliased {
                match spec.rsplit_once('.') {
                    Some((pkg, ty)) if !pkg.is_empty() && !ty.is_empty() => {
                        (Some(pkg.to_string()), ty.to_string(), vec![spec])
                    }
                    _ => (None, spec.clone(), vec![spec]),
                }
            } else {
                let suffix = format!(".{only}");
                let specs: Vec<String> = ext
                    .imports
                    .iter()
                    .filter(|imp| imp.alias.is_none())
                    .map(|imp| imp.module_specifier.trim())
                    .filter(|spec| {
                        !spec.is_empty()
                            && !spec.ends_with(".*")
                            && (*spec == *only || spec.ends_with(&suffix))
                    })
                    .map(str::to_string)
                    .collect();
                (None, (*only).to_string(), specs)
            }
        } else {
            let Some((ty, pkg_parts)) = parts.split_last() else {
                return Ok(None);
            };
            (Some(pkg_parts.join(".")), (*ty).to_string(), Vec::new())
        };

    if !lookups.contains_key(callee) {
        cancel.check()?;
        lookups.insert(callee.to_string(), base_symbols_for_callee(base, callee)?);
    }
    let (base_rows, base_exhaustive) = &lookups[callee];
    if !*base_exhaustive {
        return Ok(None);
    }

    let own = format!("{type_name}.{callee}");
    let nested = format!(".{own}");
    let scoped = format!("::{own}");
    let matches_member = |qualified: &str| {
        qualified == own || qualified.ends_with(&nested) || qualified.ends_with(&scoped)
    };

    let mut raw_candidates: BTreeSet<(String, String)> = BTreeSet::new();
    for (other_path, other_ext) in &overlay.added_extractions {
        if other_path == rel_path || !(other_path.ends_with(".java") || other_path.ends_with(".kt"))
        {
            continue;
        }
        for s in &other_ext.symbols {
            if matches!(
                s.kind,
                devmap_extract::model::SymbolKind::Method
                    | devmap_extract::model::SymbolKind::Function
            ) && s.name == callee
                && matches_member(&s.qualified_name)
            {
                raw_candidates.insert((other_path.clone(), s.qualified_name.clone()));
            }
        }
    }
    for sym in base_rows {
        if sym.path == rel_path || !(sym.path.ends_with(".java") || sym.path.ends_with(".kt")) {
            continue;
        }
        let p = Path::new(&sym.path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.is_symbol_tombstoned(&sym.qualified_name)
        {
            continue;
        }
        if matches!(sym.kind.as_str(), "Method" | "Function")
            && sym.name == callee
            && matches_member(&sym.qualified_name)
        {
            raw_candidates.insert((sym.path.clone(), sym.qualified_name.clone()));
        }
    }
    if raw_candidates.is_empty() {
        return Ok(None);
    }

    // Lazily read `jvm_package` only for the candidate files that matched `Type.member`.
    let candidate_files: BTreeSet<String> = raw_candidates.iter().map(|(f, _)| f.clone()).collect();
    for cand_file in &candidate_files {
        if jvm_packages.contains_key(cand_file) {
            continue;
        }
        cancel.check()?;
        let pkg = if let Some(other_ext) = overlay.added_extractions.get(cand_file) {
            other_ext.jvm_package.clone()
        } else {
            base.latest_extraction_for_path(cand_file)?
                .and_then(|e| e.jvm_package)
        };
        jvm_packages.insert(cand_file.clone(), pkg);
    }

    let filter_by_pkg = |want_pkg: &str| -> Vec<(String, String)> {
        raw_candidates
            .iter()
            .filter(|(file, _)| {
                jvm_packages
                    .get(file)
                    .and_then(Option::as_deref)
                    .is_some_and(|p| p == want_pkg)
            })
            .cloned()
            .collect()
    };

    let matched: Vec<(String, String)> = if let Some(want_pkg) = want_pkg_exact.as_deref() {
        filter_by_pkg(want_pkg)
    } else {
        let imported: Vec<(String, String)> = if imported_specs.is_empty() {
            Vec::new()
        } else {
            raw_candidates
                .iter()
                .filter(|(file, _)| {
                    let cand_pkg = jvm_packages.get(file).and_then(Option::as_deref);
                    imported_specs.iter().any(|spec| {
                        cand_pkg.is_some_and(|p| format!("{p}.{type_name}") == *spec)
                            || specifier_matches_path(spec, file)
                    })
                })
                .cloned()
                .collect()
        };
        if !imported.is_empty() {
            imported
        } else if let Some(caller_pkg) = ext.jvm_package.as_deref() {
            filter_by_pkg(caller_pkg)
        } else {
            Vec::new()
        }
    };

    let distinct_files: BTreeSet<&str> = matched.iter().map(|(f, _)| f.as_str()).collect();
    if distinct_files.len() == 1 && matched.len() == 1 {
        Ok(matched.into_iter().next())
    } else {
        Ok(None)
    }
}

/// Maximum depth when following re-export chains across dirty and affected files.
const MAX_STACKED_REEXPORT_HOPS: usize = 16;

#[cfg(test)]
thread_local! {
    /// Paths of unmodified base files whose stored extractions were decoded during
    /// `merge_generation_edges`, recorded for tests verifying narrowed closure bounds.
    static STACKED_MERGE_AFFECTED_DECODES: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Number of times `merge_generation_edges` took the full-resolver fallback path.
    static STACKED_MERGE_FULL_FALLBACKS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

fn extraction_has_reexports(ext: &Extraction) -> bool {
    if ext.exports.iter().any(|e| e.module_specifier.is_some()) {
        return true;
    }
    if !ext.imports.is_empty() && !ext.exports.is_empty() {
        let mut imported_locals: HashSet<String> = HashSet::new();
        for imp in &ext.imports {
            if let Some(alias) = imp.alias.as_deref() {
                if !alias.is_empty() {
                    imported_locals.insert(alias.to_string());
                }
            }
            for (local, _) in imp.binding_pairs() {
                if !local.is_empty() {
                    imported_locals.insert(local);
                }
            }
        }
        if ext.exports.iter().any(|e| {
            let local = e
                .local_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(e.exported_name.as_str());
            imported_locals.contains(local)
        }) {
            return true;
        }
    }
    ext.language == "python"
        && !ext.imports.is_empty()
        && (ext.file_path == "__init__.py"
            || ext.file_path.ends_with("/__init__.py")
            || !ext.exports.is_empty())
}

fn rust_crate_src_root(from_path: &str) -> String {
    let mut dir = parent_dir_str(from_path);
    loop {
        if dir == "src" || dir.ends_with("/src") {
            return dir.to_string();
        }
        match dir.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => dir = parent,
            _ => return String::new(),
        }
    }
}

fn resolve_rust_specifier_to_live_file(
    from_path: &str,
    spec: &str,
    live_files: &HashSet<&str>,
) -> Option<String> {
    let clean = spec.trim().trim_start_matches("::");
    if clean.is_empty() {
        return None;
    }
    let head = clean.split("::").next().unwrap_or("");
    if matches!(head, "std" | "core" | "alloc" | "proc_macro" | "test") {
        return None;
    }

    let join_rel = |base: &str, rel: &str| -> String {
        if base.is_empty() || base == "." {
            rel.to_string()
        } else {
            format!("{base}/{rel}")
        }
    };

    if clean == "self" {
        return None;
    }
    if clean == "crate" {
        let root = rust_crate_src_root(from_path);
        for cand in [join_rel(&root, "lib.rs"), join_rel(&root, "main.rs")] {
            if cand != from_path && live_files.contains(cand.as_str()) {
                return Some(cand);
            }
        }
        return None;
    }
    if clean == "super" {
        let dir = parent_dir_str(from_path);
        let file_name = Path::new(from_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let target_dir = if matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") {
            parent_dir_str(dir)
        } else {
            dir
        };
        let mut cands = Vec::new();
        if !target_dir.is_empty() {
            cands.push(format!("{target_dir}/mod.rs"));
            cands.push(format!("{target_dir}.rs"));
            cands.push(format!("{target_dir}/lib.rs"));
            cands.push(format!("{target_dir}/main.rs"));
        } else {
            cands.push("lib.rs".to_string());
            cands.push("main.rs".to_string());
        }
        for cand in cands {
            if cand != from_path && live_files.contains(cand.as_str()) {
                return Some(cand);
            }
        }
        return None;
    }

    if let Some(crate_tail) = clean.strip_prefix("crate::") {
        let root = rust_crate_src_root(from_path);
        let mut parts: Vec<&str> = crate_tail.split("::").filter(|p| !p.is_empty()).collect();
        while !parts.is_empty() {
            let rel = parts.join("/");
            for cand in [
                join_rel(&root, &format!("{rel}.rs")),
                join_rel(&root, &format!("{rel}/mod.rs")),
            ] {
                if cand != from_path && live_files.contains(cand.as_str()) {
                    return Some(cand);
                }
            }
            parts.pop();
        }
        return None;
    }

    if clean.starts_with("self::") || clean.starts_with("super::") {
        let mut tail = clean;
        let mut hops = 0usize;
        let file_name = Path::new(from_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let is_dir_mod = matches!(file_name, "mod.rs" | "lib.rs" | "main.rs");
        let mut base = if let Some(stripped) = tail.strip_prefix("self::") {
            tail = stripped;
            if is_dir_mod {
                parent_dir_str(from_path).to_string()
            } else {
                from_path
                    .strip_suffix(".rs")
                    .unwrap_or(from_path)
                    .to_string()
            }
        } else {
            while let Some(stripped) = tail.strip_prefix("super::") {
                hops += 1;
                tail = stripped;
            }
            let mut d = parent_dir_str(from_path).to_string();
            let climbs = if is_dir_mod {
                hops
            } else {
                hops.saturating_sub(1)
            };
            for _ in 0..climbs {
                d = parent_dir_str(&d).to_string();
            }
            d
        };
        let _ = &mut base;
        let mut parts: Vec<&str> = tail.split("::").filter(|p| !p.is_empty()).collect();
        while !parts.is_empty() {
            let rel = parts.join("/");
            if let Some(norm) = devmap_resolve::importpath::normalize_rel(&base, &rel) {
                for cand in [format!("{norm}.rs"), format!("{norm}/mod.rs")] {
                    if cand != from_path && live_files.contains(cand.as_str()) {
                        return Some(cand);
                    }
                }
            }
            parts.pop();
        }
        return None;
    }

    // Workspace crate import (`other_crate::mod::item`): look for a live crate
    // root whose directory name matches `head` (with `_` or `-`).
    let (crate_head, crate_tail) = clean.split_once("::").unwrap_or((clean, ""));
    let hyphen_head = crate_head.replace('_', "-");
    let mut crate_roots: BTreeSet<String> = BTreeSet::new();
    for &lf in live_files {
        if let Some(prefix) = lf
            .strip_suffix("/src/lib.rs")
            .or_else(|| lf.strip_suffix("/src/main.rs"))
        {
            let dir_name = prefix.rsplit('/').next().unwrap_or(prefix);
            if dir_name == crate_head || dir_name == hyphen_head {
                crate_roots.insert(format!("{prefix}/src"));
            }
        }
    }
    if crate_roots.len() == 1 {
        let root = crate_roots.into_iter().next().unwrap();
        let mut parts: Vec<&str> = if crate_tail.is_empty() {
            Vec::new()
        } else {
            crate_tail.split("::").filter(|p| !p.is_empty()).collect()
        };
        while !parts.is_empty() {
            let rel = parts.join("/");
            for cand in [
                join_rel(&root, &format!("{rel}.rs")),
                join_rel(&root, &format!("{rel}/mod.rs")),
            ] {
                if cand != from_path && live_files.contains(cand.as_str()) {
                    return Some(cand);
                }
            }
            parts.pop();
        }
        for cand in [join_rel(&root, "lib.rs"), join_rel(&root, "main.rs")] {
            if cand != from_path && live_files.contains(cand.as_str()) {
                return Some(cand);
            }
        }
    }
    None
}

fn resolve_jsts_relative_to_live_file(
    from_path: &str,
    language: &str,
    spec: &str,
    live_files: &HashSet<&str>,
) -> Option<String> {
    let from_dir = parent_dir_str(from_path);
    let base = devmap_resolve::importpath::normalize_rel(from_dir, spec)?;
    let nodenext_siblings = |b: &str| -> Vec<String> {
        let pairs: &[(&str, &[&str])] = &[
            (".js", &[".ts", ".tsx"]),
            (".jsx", &[".tsx", ".ts"]),
            (".mjs", &[".mts"]),
            (".cjs", &[".cts"]),
        ];
        for (ext, repls) in pairs {
            if let Some(stem) = b.strip_suffix(ext) {
                return repls.iter().map(|r| format!("{stem}{r}")).collect();
            }
        }
        Vec::new()
    };
    let from_ts = matches!(language, "typescript" | "tsx");
    if from_ts {
        for cand in nodenext_siblings(&base) {
            if cand != from_path && live_files.contains(cand.as_str()) {
                return Some(cand);
            }
        }
    }
    for suffix in [
        "",
        ".ts",
        ".tsx",
        ".mts",
        ".cts",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        "/index.ts",
        "/index.tsx",
        "/index.mts",
        "/index.cts",
        "/index.js",
        "/index.jsx",
        "/index.mjs",
        "/index.cjs",
    ] {
        let cand = format!("{base}{suffix}");
        if cand != from_path && live_files.contains(cand.as_str()) {
            return Some(cand);
        }
    }
    if !from_ts {
        for cand in nodenext_siblings(&base) {
            if cand != from_path && live_files.contains(cand.as_str()) {
                return Some(cand);
            }
        }
    }
    None
}

fn go_specifier_matches_file(specifier: &str, candidate_path: &str) -> bool {
    if !candidate_path.ends_with(".go") || candidate_path.ends_with("_test.go") {
        return false;
    }
    let spec = specifier.trim().trim_matches('"').trim_matches('/');
    if spec.is_empty() {
        return false;
    }
    let cand_dir = parent_dir_str(candidate_path);
    if cand_dir.is_empty() || cand_dir == "." {
        return false;
    }
    spec == cand_dir || spec.ends_with(&format!("/{cand_dir}"))
}

/// Whether `path` is a `.go` file an importer of its package sees: `_test.go`
/// files belong to the package's own test binary only.
fn is_importable_go_file(path: &str) -> bool {
    path.ends_with(".go") && !path.ends_with("_test.go")
}

/// What one stacked merge has learned about Go imports, so that neither the
/// live directory map nor a base read is repeated per dirty file.
#[derive(Default)]
struct GoLaneImports {
    /// The worktree's `go.mod` files, read once per merge.
    modules: Vec<devmap_extract::GoModule>,
    /// Live importable Go files grouped by directory, built on first use.
    dirs: Option<BTreeMap<String, Vec<String>>>,
    /// Clean file -> the `package:` node its base `MemberOf` edge names.
    base_package_nodes: BTreeMap<String, Option<String>>,
}

impl GoLaneImports {
    fn new(modules: Vec<devmap_extract::GoModule>) -> Self {
        Self {
            modules,
            ..Self::default()
        }
    }

    /// What the worktree's `go.mod` files say `spec` names in `importer`, by
    /// the rule a full build uses.
    fn declared(
        &mut self,
        importer: &str,
        spec: &str,
        live_files: &HashSet<&str>,
    ) -> devmap_resolve::resolver::GoImport {
        self.dirs(live_files);
        let dirs = self.dirs.as_ref();
        devmap_resolve::resolver::go_import(&self.modules, importer, spec, |dir| {
            dirs.is_some_and(|dirs| dirs.contains_key(go_dir_key(dir)))
        })
    }

    fn dirs(&mut self, live_files: &HashSet<&str>) -> &BTreeMap<String, Vec<String>> {
        self.dirs.get_or_insert_with(|| {
            let mut dirs: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for &path in live_files {
                if is_importable_go_file(path) {
                    dirs.entry(parent_dir_str(path).to_string())
                        .or_default()
                        .push(path.to_string());
                }
            }
            for files in dirs.values_mut() {
                files.sort_unstable();
            }
            dirs
        })
    }

    fn base_package_node(&mut self, file: &str, base: &Store) -> Result<Option<String>> {
        if let Some(node) = self.base_package_nodes.get(file) {
            return Ok(node.clone());
        }
        let node = base
            .latest_edges_for_file(file, 0.0)?
            .into_iter()
            .find(|edge| {
                edge.edge_kind == "MemberOf"
                    && edge.source_file == file
                    && edge.target_file.starts_with("package:")
            })
            .map(|edge| edge.target_file);
        self.base_package_nodes
            .insert(file.to_string(), node.clone());
        Ok(node)
    }
}

/// `dir` as [`GoLaneImports::dirs`] keys it: the root is `""`.
fn go_dir_key(dir: &str) -> &str {
    if dir == "." {
        ""
    } else {
        dir
    }
}

/// The `go.mod` files above any live Go file of the worktree. These are the
/// ones that can cover an importer or hold a package it names.
fn live_go_modules(root: &Path, live_files: &HashSet<&str>) -> Vec<devmap_extract::GoModule> {
    let mut dirs: BTreeSet<&str> = BTreeSet::new();
    for &path in live_files {
        if !path.ends_with(".go") {
            continue;
        }
        let mut dir = parent_dir_str(path);
        while dirs.insert(dir) && !dir.is_empty() {
            dir = parent_dir_str(dir);
        }
    }
    devmap_extract::gomod::go_modules_in_dirs(root, dirs)
}

/// How many `go.mod` files of a lane are compared with the base's, one git
/// process each. A lane that touches more is taken to have changed one.
const MAX_COMPARED_GO_MODS: usize = 8;

/// Whether one of the lane's `go.mod` files at `paths` says something else about
/// imports than the base's: another module path or other replacements. A bumped
/// dependency does not.
///
/// The base is the tree of its recorded commit. Git answers alike for a file
/// that is not there and one it cannot read, so only two files that were both
/// read and agree count as unchanged.
fn go_modules_changed(
    root: &Path,
    base: &Store,
    paths: &[&String],
    cancel: &crate::cancel::Cancel,
) -> Result<bool> {
    let head = base.latest_generation_head_sha()?;
    let Some(head) = head.filter(|head| is_commit_sha(head)) else {
        return Ok(true);
    };
    if paths.len() > MAX_COMPARED_GO_MODS {
        return Ok(true);
    }
    for path in paths {
        cancel.check()?;
        let before = run_git_checked(root, &["cat-file", "blob", &format!("{head}:{path}")])
            .ok()
            .and_then(|text| String::from_utf8(text).ok())
            .and_then(|text| devmap_extract::parse_go_mod(path, &text));
        let after = devmap_extract::gomod::go_modules_in_dirs(root, [parent_dir_str(path)])
            .into_iter()
            .next();
        if before.is_none() || before != after {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The directory a Go `Imports` edge target stands for: the directory part of
/// a `package:<dir>/<pkg>` node, or the parent of a `main` package's file.
fn go_import_target_dir(target: &str) -> Option<&str> {
    let dir = match target.strip_prefix("package:") {
        Some(node) => parent_dir_str(node),
        None if target.ends_with(".go") => parent_dir_str(target),
        None => return None,
    };
    (!dir.is_empty() && dir != ".").then_some(dir)
}

/// The package directories `rel_path`'s Go imports resolved to in the base
/// generation. Empty for a file the base does not index.
fn base_go_import_dirs(rel_path: &str, base: &Store) -> Result<BTreeSet<String>> {
    let mut dirs = BTreeSet::new();
    for edge in base.latest_edges_for_file(rel_path, 0.0)? {
        if edge.edge_kind == "Imports" && edge.source_file == rel_path {
            if let Some(dir) = go_import_target_dir(&edge.target_file) {
                if dir != parent_dir_str(rel_path) {
                    dirs.insert(dir.to_string());
                }
            }
        }
    }
    Ok(dirs)
}

/// How many trailing path segments `spec` and `dir` share.
fn shared_trailing_segments(spec: &str, dir: &str) -> usize {
    spec.rsplit('/')
        .zip(dir.rsplit('/'))
        .take_while(|(left, right)| !left.is_empty() && left == right)
        .count()
}

/// Whether `prefix` can be a Go module path that is not the standard library:
/// at least two segments, the first one a domain. The resolver's
/// `is_domain_qualified_go_prefix` rule.
fn is_domain_qualified_go_prefix(prefix: &str) -> bool {
    let mut count = 0usize;
    for (idx, seg) in prefix.split('/').enumerate() {
        if seg.is_empty() || seg == "." || seg == ".." || seg.chars().any(char::is_whitespace) {
            return false;
        }
        if idx == 0 && (!seg.contains('.') || seg.starts_with('.') || seg.ends_with('.')) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// What the base generation's resolved imports of one file say about how its
/// import paths map to directories.
///
/// A full build resolves a Go import through `go.mod` (or a module prefix it
/// infers from the whole corpus) before anything else, and the lane carries
/// neither. The base generation's edges are that resolution's result, so they
/// stand in for it: `exact` pairs an import path the base file spelled with
/// the directory it resolved to, and `prefixes` generalizes each pair by one
/// segment (`example.com/app/store` -> `store` gives `example.com/app` -> the
/// root) so an import the lane adds beside it resolves too.
#[derive(Default)]
struct GoBaseImportHints {
    exact: BTreeMap<String, String>,
    /// `(import path prefix, directory)`; an empty directory is the root.
    prefixes: Vec<(String, String)>,
    /// Import paths that tie for a directory the base resolved and that no
    /// other rule of [`resolve_go_import_dir`] links to it: left unresolved.
    tied: BTreeSet<String>,
    /// For an unmodified file, the directories its imports reached in the base.
    kept: BTreeSet<String>,
}

/// `spec` without its last segment, when that is a domain-qualified prefix.
fn go_domain_prefix(spec: &str) -> Option<&str> {
    spec.rsplit_once('/')
        .map(|(prefix, _)| prefix)
        .filter(|prefix| is_domain_qualified_go_prefix(prefix))
}

/// Pair the import paths a file spelled in the base generation (`base_specs`)
/// with the directories its `Imports` edges reached there (`base_dirs`).
///
/// The edges do not record which path produced them, so a directory goes to
/// the path sharing the most trailing segments with it, unless that path has a
/// closer directory of its own. When several tie, the ones under a
/// domain-qualified prefix win: `text/util` does not claim what
/// `example.com/app/util` resolved to. Paths that still tie, and a path tied
/// between two directories, are paired with nothing: a guess is a false edge.
/// A module prefix another pair proves still decides between them, in
/// [`resolve_go_import_dir`].
fn go_base_import_hints(base_specs: &[&str], base_dirs: &BTreeSet<String>) -> GoBaseImportHints {
    let mut hints = GoBaseImportHints::default();
    let closest = |spec: &str| {
        base_dirs
            .iter()
            .map(|dir| shared_trailing_segments(spec, dir))
            .max()
            .unwrap_or(0)
    };
    let specs: BTreeMap<&str, usize> = base_specs
        .iter()
        .filter(|spec| spec.contains('/'))
        .map(|&spec| (spec, closest(spec)))
        .collect();
    // `(directory, the paths that tie for it)`.
    let mut ties: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut claims: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for dir in base_dirs {
        let best = specs
            .keys()
            .map(|spec| shared_trailing_segments(spec, dir))
            .max()
            .unwrap_or(0);
        if best == 0 {
            continue;
        }
        let mut claimants: Vec<&str> = specs
            .iter()
            .filter(|&(spec, &own)| own == best && shared_trailing_segments(spec, dir) == best)
            .map(|(&spec, _)| spec)
            .collect();
        if claimants
            .iter()
            .any(|spec| go_domain_prefix(spec).is_some())
        {
            claimants.retain(|spec| go_domain_prefix(spec).is_some());
        }
        match claimants.as_slice() {
            [only] => claims.entry(only).or_default().push(dir),
            [] => {}
            _ => ties.push((dir, claimants)),
        }
    }
    for (spec, dirs) in claims {
        let [dir] = dirs.as_slice() else {
            ties.extend(dirs.into_iter().map(|dir| (dir, vec![spec])));
            continue;
        };
        hints.exact.insert(spec.to_string(), dir.to_string());
        if let Some(prefix) = go_domain_prefix(spec) {
            let pair = (prefix.to_string(), parent_dir_str(dir).to_string());
            if !hints.prefixes.contains(&pair) {
                hints.prefixes.push(pair);
            }
        }
    }
    // Longest prefix first, as the resolver picks the longest module prefix.
    hints.prefixes.sort_by(|left, right| {
        right
            .0
            .len()
            .cmp(&left.0.len())
            .then_with(|| left.cmp(right))
    });
    for (dir, claimants) in ties {
        // A module prefix that maps one of them exactly here decides the tie:
        // the others name something else.
        let proven: Vec<&str> = claimants
            .iter()
            .copied()
            .filter(|spec| {
                hints.prefixes.iter().any(|(prefix, module_dir)| {
                    spec.strip_prefix(prefix.as_str())
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|rel| {
                            if module_dir.is_empty() {
                                dir == rel
                            } else {
                                dir == format!("{module_dir}/{rel}")
                            }
                        })
                })
            })
            .collect();
        if !proven.is_empty() {
            // Exact, so the suffix rule does not answer for it first: a full
            // build asks the module prefix before any suffix.
            for spec in proven {
                hints.exact.insert(spec.to_string(), dir.to_string());
            }
            continue;
        }
        // A directory of two or more segments that ends the path is linked by
        // the suffix rule, in a full build as in the lane: not unresolved.
        hints.tied.extend(
            claimants
                .into_iter()
                .filter(|spec| !(dir.contains('/') && spec.ends_with(&format!("/{dir}"))))
                .map(str::to_string),
        );
    }
    hints
}

/// The hints for one dirty or affected file. An affected file is unmodified,
/// so its extraction is the base one; a dirty file's base extraction is read
/// only when the base resolved an import of it.
fn go_base_import_hints_for(
    rel_path: &str,
    ext: &Extraction,
    overlay: &WorktreeOverlay,
    base: &Store,
) -> Result<GoBaseImportHints> {
    let base_dirs = base_go_import_dirs(rel_path, base)?;
    if base_dirs.is_empty() {
        return Ok(GoBaseImportHints::default());
    }
    let base_ext = if overlay.added_extractions.contains_key(rel_path) {
        base.latest_extraction_for_path(rel_path)?
    } else {
        None
    };
    let specs: Vec<&str> = base_ext
        .as_ref()
        .unwrap_or(ext)
        .imports
        .iter()
        .map(|imp| go_import_spec(&imp.module_specifier))
        .collect();
    let mut hints = go_base_import_hints(&specs, &base_dirs);
    // An unmodified file's imports are the base's: what they reached there they
    // still reach, whichever path reached it.
    if !overlay.added_extractions.contains_key(rel_path) {
        hints.kept = base_dirs;
    }
    Ok(hints)
}

/// The live package directory a Go import names when no `go.mod` covers the
/// importing file, or `None`.
///
/// In a full build's order where the lane can follow it: the directory the
/// base generation resolved this very import path to; the `vendor/` tree; the
/// unique longest directory suffix of the import path; and last a module
/// prefix learned from the file's other base imports. An import a full build
/// resolves only through a `go.mod` module prefix or `replace` directive that
/// no base import of this file witnesses yields nothing here.
fn resolve_go_import_dir<'a>(
    spec: &str,
    go_dirs: &'a BTreeMap<String, Vec<String>>,
    hints: &GoBaseImportHints,
) -> Option<&'a str> {
    let live = |dir: &str| go_dirs.get_key_value(dir).map(|(dir, _)| dir.as_str());
    if let Some(dir) = hints.exact.get(spec).and_then(|dir| live(dir)) {
        return Some(dir);
    }
    if let Some(dir) = live(&format!("vendor/{spec}")) {
        return Some(dir);
    }
    if !spec.contains('/') {
        return None;
    }
    let mut matches: Vec<&str> = go_dirs
        .keys()
        .map(String::as_str)
        .filter(|dir| {
            dir.split('/').filter(|part| !part.is_empty()).count() >= 2
                && (spec == *dir || spec.ends_with(&format!("/{dir}")))
        })
        .collect();
    matches.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    match matches.as_slice() {
        [best, rest @ ..] if rest.iter().all(|other| other.len() < best.len()) => {
            return Some(*best);
        }
        [] => {}
        _ => return None,
    }
    hints.prefixes.iter().find_map(|(prefix, module_dir)| {
        let rel = spec.strip_prefix(prefix.as_str())?.strip_prefix('/')?;
        if module_dir.is_empty() {
            live(rel)
        } else {
            live(&format!("{module_dir}/{rel}"))
        }
    })
}

/// The `Imports` edge targets a Go import resolves to over the live files.
///
/// A full build points a Go import at `package:<dir>/<pkg>`, the package node,
/// where `<pkg>` is the name the package's files declare (which need not be the
/// directory's name), or at the file itself for a `main` package. This reads
/// the same shape off the stacked view: the directory comes from
/// [`resolve_go_import_dir`], and the declared name from the overlay
/// extraction of a dirty file or the base generation's `MemberOf` edge for a
/// clean one.
#[allow(clippy::too_many_arguments)]
fn resolve_go_import_targets(
    from_path: &str,
    specifier: &str,
    hints: &GoBaseImportHints,
    go: &mut GoLaneImports,
    live_files: &HashSet<&str>,
    overlay: &WorktreeOverlay,
    affected_extractions: &BTreeMap<String, Extraction>,
    base: &Store,
) -> Result<BTreeSet<String>> {
    let spec = go_import_spec(specifier);
    if spec.is_empty() || spec == "C" {
        return Ok(BTreeSet::new());
    }
    let dir = match go.declared(from_path, spec, live_files) {
        devmap_resolve::resolver::GoImport::Package(dir) => go_dir_key(&dir).to_string(),
        devmap_resolve::resolver::GoImport::Outside => return Ok(BTreeSet::new()),
        devmap_resolve::resolver::GoImport::Undeclared => {
            match resolve_go_import_dir(spec, go.dirs(live_files), hints) {
                Some(dir) => dir.to_string(),
                None => return Ok(BTreeSet::new()),
            }
        }
    };
    go_dir_targets(
        from_path,
        &dir,
        go,
        live_files,
        overlay,
        affected_extractions,
        base,
    )
}

/// The `Imports` edge targets of the live package directory `dir`.
fn go_dir_targets(
    from_path: &str,
    dir: &str,
    go: &mut GoLaneImports,
    live_files: &HashSet<&str>,
    overlay: &WorktreeOverlay,
    affected_extractions: &BTreeMap<String, Extraction>,
    base: &Store,
) -> Result<BTreeSet<String>> {
    let mut targets = BTreeSet::new();
    let files = go.dirs(live_files).get(dir).cloned().unwrap_or_default();
    // A full build spells the root package's node `package:./<pkg>`.
    let node_dir = if dir.is_empty() { "." } else { dir };
    for file in files {
        let dirty_ext = overlay
            .added_extractions
            .get(&file)
            .or_else(|| affected_extractions.get(&file));
        let package_node = match dirty_ext {
            Some(ext) => devmap_resolve::resolver::go_package_name_of(ext)
                .filter(|pkg| pkg != "main")
                .map(|pkg| format!("package:{node_dir}/{pkg}")),
            None => go.base_package_node(&file, base)?,
        };
        let target = package_node.unwrap_or(file);
        if target != from_path {
            targets.insert(target);
        }
    }
    Ok(targets)
}

/// A Go import path as the resolver reads it: unquoted and trimmed.
fn go_import_spec(specifier: &str) -> &str {
    specifier.trim().trim_matches('"').trim()
}

fn resolve_module_specifier_to_live_file(
    from_path: &str,
    language: &str,
    specifier: &str,
    overlay: &WorktreeOverlay,
    live_files: &HashSet<&str>,
    base_scope_paths: &[String],
) -> Option<String> {
    let spec = specifier.trim().trim_matches(|c| c == '\'' || c == '"');
    if spec.is_empty() {
        return None;
    }
    // 1. Table-driven language rules from `devmap_resolve::importpath::IMPORT_PATH_RULES`.
    if let Some(rule) = devmap_resolve::importpath::rule_for(language) {
        let clean = devmap_resolve::importpath::strip_dart_package_prefix(spec)
            .filter(|_| language == "dart")
            .unwrap_or(spec);
        let from_dir = parent_dir_str(from_path);
        for candidate in devmap_resolve::importpath::candidates(rule, from_dir, clean) {
            if candidate != from_path && live_files.contains(candidate.as_str()) {
                return Some(candidate);
            }
        }
    }
    // 2. Rust `::` module paths (`crate::`, `self::`, `super::`, workspace crates).
    if language == "rust" {
        return resolve_rust_specifier_to_live_file(from_path, spec, live_files);
    }
    // 3. JS/TS relative specifiers (do not fall through to suffix matching for
    //    missing relative paths or scoped external packages).
    if LangFamily::from_lang(language) == LangFamily::JsTs {
        if spec.starts_with("./") || spec.starts_with("../") {
            return resolve_jsts_relative_to_live_file(from_path, language, spec, live_files);
        }
        if spec.starts_with('@') {
            return None;
        }
    }
    // 4. Go imports name packages rather than individual files; full builds emit
    //    `package:<dir>/<pkg>` targets (not file paths) for non-main packages,
    //    and external stdlib/module imports must never match repo files.
    if language == "go" {
        return None;
    }
    // 5. Python relative dot-prefix imports.
    if language == "python" && spec.starts_with('.') {
        let dots = spec.chars().take_while(|c| *c == '.').count();
        let from_dir = parent_dir_str(from_path);
        let tail = spec[dots..].replace('.', "/");
        let climb = "../".repeat(dots - 1);
        let base = devmap_resolve::importpath::normalize_rel(from_dir, &format!("{climb}{tail}"))?;
        let cands = if base.is_empty() {
            vec!["__init__.py".to_string()]
        } else if tail.is_empty() {
            vec![format!("{base}/__init__.py")]
        } else {
            vec![format!("{base}.py"), format!("{base}/__init__.py")]
        };
        return cands
            .into_iter()
            .find(|c| c != from_path && live_files.contains(c.as_str()));
    }
    let mut matched: BTreeSet<String> = BTreeSet::new();
    for other_path in overlay.added_extractions.keys() {
        if other_path != from_path && specifier_matches_path(spec, other_path) {
            matched.insert(other_path.clone());
        }
    }
    if matched.is_empty() {
        for bp in base_scope_paths {
            let p = Path::new(bp);
            if bp != from_path && !overlay.is_file_tombstoned(p) && specifier_matches_path(spec, bp)
            {
                matched.insert(bp.clone());
            }
        }
    }
    if matched.len() == 1 {
        matched.into_iter().next()
    } else {
        None
    }
}

fn follow_reexport_chain(
    start_file: &str,
    start_name: &str,
    overlay: &WorktreeOverlay,
    affected_extractions: &BTreeMap<String, Extraction>,
    live_files: &HashSet<&str>,
    base_scope_paths: &[String],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut visited: HashSet<(String, String)> = HashSet::new();
    let mut queue: VecDeque<(String, String, usize)> = VecDeque::new();
    let start_key = (start_file.to_string(), start_name.to_string());
    visited.insert(start_key.clone());
    queue.push_back((start_key.0, start_key.1, 0));

    while let Some((cur_file, cur_name, depth)) = queue.pop_front() {
        out.push((cur_file.clone(), cur_name.clone()));
        if depth >= MAX_STACKED_REEXPORT_HOPS {
            continue;
        }
        let Some(cur_ext) = overlay
            .added_extractions
            .get(&cur_file)
            .or_else(|| affected_extractions.get(&cur_file))
        else {
            continue;
        };

        let mut explicit_hit = false;
        for export in &cur_ext.exports {
            let Some(spec) = export.module_specifier.as_deref() else {
                continue;
            };
            if export.exported_name == cur_name {
                explicit_hit = true;
                let next_name = export
                    .local_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cur_name.as_str())
                    .to_string();
                if let Some(next_file) = resolve_module_specifier_to_live_file(
                    &cur_file,
                    &cur_ext.language,
                    spec,
                    overlay,
                    live_files,
                    base_scope_paths,
                ) {
                    let key = (next_file.clone(), next_name.clone());
                    if visited.insert(key) {
                        queue.push_back((next_file, next_name, depth + 1));
                    }
                }
            }
        }

        if !explicit_hit {
            for export in &cur_ext.exports {
                let Some(spec) = export.module_specifier.as_deref() else {
                    continue;
                };
                if export.exported_name == "*" {
                    if let Some(next_file) = resolve_module_specifier_to_live_file(
                        &cur_file,
                        &cur_ext.language,
                        spec,
                        overlay,
                        live_files,
                        base_scope_paths,
                    ) {
                        let key = (next_file.clone(), cur_name.clone());
                        if visited.insert(key) {
                            queue.push_back((next_file, cur_name.clone(), depth + 1));
                        }
                    }
                }
            }
        }

        // Local re-exports (`import { a as b } from './m'; export { b };`) and
        // Python package barrel re-exports (`from .m import a` in `__init__.py`).
        let local_lookup_name: Option<String> = cur_ext
            .exports
            .iter()
            .find(|e| e.module_specifier.is_none() && e.exported_name == cur_name)
            .map(|e| {
                e.local_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(e.exported_name.as_str())
                    .to_string()
            })
            .or_else(|| {
                (cur_ext.language == "python"
                    && (cur_file == "__init__.py" || cur_file.ends_with("/__init__.py")))
                .then(|| cur_name.clone())
            });
        if let Some(local_name) = local_lookup_name {
            for imp in &cur_ext.imports {
                let spec = imp.module_specifier.trim();
                if spec.is_empty() {
                    continue;
                }
                for (local, imported) in imp.binding_pairs() {
                    if local == local_name || imported == "*" {
                        let next_name = if imported == "*" || imported.is_empty() {
                            local_name.clone()
                        } else {
                            imported.to_string()
                        };
                        if let Some(next_file) = resolve_module_specifier_to_live_file(
                            &cur_file,
                            &cur_ext.language,
                            spec,
                            overlay,
                            live_files,
                            base_scope_paths,
                        ) {
                            let key = (next_file.clone(), next_name.clone());
                            if visited.insert(key) {
                                queue.push_back((next_file, next_name, depth + 1));
                            }
                        }
                    }
                }
            }
        }
    }

    out
}

/// Whether every declaration of `symbol` in `file` is a type, as the resolver
/// asks before it calls a Go or Rust site a use of the type and not a call.
fn declares_only_a_type(
    file: &str,
    symbol: &str,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
) -> Result<bool> {
    const TYPES: [SymbolKind; 4] = [
        SymbolKind::Struct,
        SymbolKind::Enum,
        SymbolKind::Interface,
        SymbolKind::Trait,
    ];
    let mut kinds: Vec<bool> = Vec::new();
    if let Some(ext) = overlay.added_extractions.get(file) {
        kinds.extend(
            ext.symbols
                .iter()
                .filter(|s| s.qualified_name == symbol)
                .map(|s| TYPES.contains(&s.kind)),
        );
    } else if let Some(name) = bare_tail(symbol) {
        if !lookups.contains_key(name) {
            lookups.insert(name.to_string(), base_symbols_for_callee(base, name)?);
        }
        kinds.extend(
            lookups[name]
                .0
                .iter()
                .filter(|s| s.path == file && s.qualified_name == symbol)
                .map(|s| TYPES.iter().any(|kind| format!("{kind:?}") == s.kind)),
        );
    }
    Ok(!kinds.is_empty() && kinds.into_iter().all(|is_type| is_type))
}

fn collect_candidates_for_name(
    callee: &str,
    rel_path: &str,
    caller_family: LangFamily,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    cancel: &crate::cancel::Cancel,
) -> Result<(BTreeSet<(String, String)>, bool)> {
    let mut candidates: BTreeSet<(String, String)> = BTreeSet::new();
    for (other_path, other_ext) in &overlay.added_extractions {
        if other_path == rel_path {
            continue;
        }
        let fam = LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(
            other_path,
        )));
        if !caller_family.admits(fam) {
            continue;
        }
        for s in &other_ext.symbols {
            if s.name == callee || bare_tail(&s.qualified_name) == Some(callee) {
                candidates.insert((other_path.clone(), s.qualified_name.clone()));
            }
        }
    }
    if !lookups.contains_key(callee) {
        cancel.check()?;
        lookups.insert(callee.to_string(), base_symbols_for_callee(base, callee)?);
    }
    let (base_rows, base_exhaustive) = &lookups[callee];
    let base_exhaustive = *base_exhaustive;
    for sym in base_rows {
        if sym.path == rel_path {
            continue;
        }
        let p = Path::new(&sym.path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.is_symbol_tombstoned(&sym.qualified_name)
        {
            continue;
        }
        let fam = LangFamily::from_lang(devmap_extract::languages::detect_language(p));
        if !caller_family.admits(fam) {
            continue;
        }
        if sym.name == callee || bare_tail(&sym.qualified_name) == Some(callee) {
            candidates.insert((sym.path.clone(), sym.qualified_name.clone()));
        }
    }
    Ok((candidates, base_exhaustive))
}

/// Default number of neighbour files one dirty or affected file may pull into
/// the neighbourhood resolver.
const DEFAULT_NEIGHBORHOOD_CAP: usize = 64;

/// How many per-file caps one merge may load in total. The neighbourhood
/// resolver indexes the union of every file's neighbours once, so this bounds
/// the extraction decodes a merge adds on top of the affected set.
const NEIGHBORHOOD_MERGE_BUDGET_FACTOR: usize = 32;

#[cfg(test)]
thread_local! {
    /// Paths of base extractions decoded as resolver neighbours during
    /// `resolve_neighborhood_edges`, recorded so tests can verify each one is
    /// decoded once per merge.
    static STACKED_NEIGHBORHOOD_DECODES: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Cross-file `References`, `Extends` and `Implements` edges of the dirty and
/// affected files, keyed by source file. See [`resolve_neighborhood_edges`].
#[derive(Default)]
struct NeighborhoodEdges {
    by_source: HashMap<String, Vec<StoredEdge>>,
}

/// Whether a file of `other` can declare what a reference in a `caller` file
/// names. Mirrors the resolver: a family admits itself, and Kotlin and Java
/// bridge through qualified members.
fn neighborhood_family_compatible(caller: LangFamily, other: LangFamily) -> bool {
    caller.admits(other)
        || matches!(
            (caller, other),
            (LangFamily::Kotlin, LangFamily::Java) | (LangFamily::Java, LangFamily::Kotlin)
        )
}

/// Whether `reference` can produce a `References`, `Extends` or `Implements`
/// edge, or type a receiver that one hangs off.
fn reference_names_code(reference: &devmap_extract::model::ExtractedReference) -> bool {
    use devmap_extract::model::{is_receiver_slot, ReferenceKind, OPAQUE_BASE};
    !(is_receiver_slot(reference)
        || matches!(
            reference.kind,
            ReferenceKind::Selector | ReferenceKind::EntryName
        )
        || (reference.kind == ReferenceKind::Heritage && reference.name == OPAQUE_BASE))
}

/// The keys [`specifier_matches_path`] can match `path` under: its extensionless
/// last segment, plus the parent directory name of a `mod`, `index` or
/// `__init__` file.
fn path_import_keys(path: &str) -> Vec<&str> {
    let no_ext = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    let (dir, stem) = no_ext.rsplit_once('/').unwrap_or(("", no_ext));
    let mut keys = vec![stem];
    if matches!(stem, "mod" | "index" | "__init__") {
        let dir_name = dir.rsplit('/').next().unwrap_or(dir);
        if !dir_name.is_empty() {
            keys.push(dir_name);
        }
    }
    keys
}

/// The keys under which a file matching `specifier` is filed by
/// [`path_import_keys`]: the last segment of each spelling
/// [`specifier_matches_path`] normalises it to.
fn specifier_import_keys(specifier: &str) -> Vec<&str> {
    let s = specifier.trim().trim_matches('/');
    let mut keys = Vec::with_capacity(2);
    let slash_tail = s.rsplit("::").next().unwrap_or(s);
    let slash_tail = slash_tail.rsplit('/').next().unwrap_or(slash_tail);
    if !slash_tail.is_empty() {
        keys.push(slash_tail);
    }
    if s.contains('.') && !s.contains('/') && !s.contains("::") {
        let dot_tail = s.rsplit('.').next().unwrap_or(s);
        if !dot_tail.is_empty() && !keys.contains(&dot_tail) {
            keys.push(dot_tail);
        }
    }
    keys
}

/// Every live file that declares a symbol whose bare name is `name` in a
/// family `caller_family` can reference, or `None` when the base lookup hit its
/// ceiling and the set cannot be enumerated.
fn live_definers_of(
    name: &str,
    caller_family: LangFamily,
    dirty_definers: &HashMap<&str, BTreeSet<&str>>,
    overlay: &WorktreeOverlay,
    base: &Store,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    cancel: &crate::cancel::Cancel,
) -> Result<Option<BTreeSet<String>>> {
    let family_of = |path: &str| {
        LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(path)))
    };
    let mut definers: BTreeSet<String> = BTreeSet::new();
    if let Some(paths) = dirty_definers.get(name) {
        for &path in paths {
            if neighborhood_family_compatible(caller_family, family_of(path)) {
                definers.insert(path.to_string());
            }
        }
    }
    if !lookups.contains_key(name) {
        cancel.check()?;
        lookups.insert(name.to_string(), base_symbols_for_callee(base, name)?);
    }
    let (base_rows, base_exhaustive) = &lookups[name];
    if !*base_exhaustive {
        return Ok(None);
    }
    for sym in base_rows {
        let p = Path::new(&sym.path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.added_extractions.contains_key(&sym.path)
            || overlay.is_symbol_tombstoned(&sym.qualified_name)
            || !neighborhood_family_compatible(caller_family, family_of(&sym.path))
        {
            continue;
        }
        if sym.name == name || bare_tail(&sym.qualified_name) == Some(name) {
            definers.insert(sym.path.clone());
        }
    }
    Ok(Some(definers))
}

/// Cross-file `References`, `Extends` and `Implements` edges for `targets` (the
/// merge's dirty files and affected base importers), resolved by the real
/// `devmap_resolve::Resolver` over a bounded neighbourhood.
///
/// The per-file lane in [`resolve_delta_stored_edges_with_affected`] indexes one
/// file at a time, so it can only see intra-file uses; `Calls` and `Imports`
/// cross files there through their own heuristics and stay owned by that lane.
/// This pass covers the remaining kinds. Each target picks at most
/// `neighborhood_cap` neighbours, the union is decoded once and indexed into a
/// single resolver, and only the targets that chose a neighbour are resolved
/// against it. That second resolve of a target is the cost of the pass; the
/// union is capped at `NEIGHBORHOOD_MERGE_BUDGET_FACTOR` caps per merge, and
/// targets past the budget abstain.
///
/// Neighbours are picked in a fixed order:
/// 1. live files an import specifier of the target matches (so barrels and
///    package `__init__` files are present);
/// 2. for each name the target references, every live file declaring it. A
///    name whose declaring files do not all fit under the cap is skipped whole:
///    a partial set could only produce edges the filter below rejects.
///
/// A resolver over part of the corpus can mistake a name for unique or an
/// import for unambiguous, so an edge is kept only when every live file
/// declaring the target's name, and every live file declaring a type that
/// qualifies it, was indexed. Anything else abstains, which is what the merged
/// index did for every such edge before this pass. The check reads the edge's
/// endpoints, not the inference behind it: a receiver typed through a call
/// whose callee has a namesake outside the neighbourhood is not caught.
///
/// `tsconfig.json` paths are not indexed here, so uses reached only through a
/// path alias abstain rather than resolve. `go_modules` are, because without
/// them a Go import is matched by directory suffix.
#[allow(clippy::too_many_arguments)]
fn resolve_neighborhood_edges(
    targets: &[(&str, &Extraction)],
    overlay: &WorktreeOverlay,
    affected_extractions: &BTreeMap<String, Extraction>,
    base: &Store,
    live_files: &HashSet<&str>,
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    neighborhood_cap: usize,
    go_modules: &[devmap_extract::GoModule],
    cancel: &crate::cancel::Cancel,
) -> Result<NeighborhoodEdges> {
    cancel.check()?;
    let mut result = NeighborhoodEdges::default();
    if neighborhood_cap == 0 {
        return Ok(result);
    }
    let family_of = |path: &str| {
        LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(path)))
    };
    // Only files that name something outside themselves can gain an edge here.
    let targets: Vec<(&str, &Extraction, LangFamily)> = targets
        .iter()
        .filter_map(|&(path, ext)| {
            let family = family_of(path);
            (family.admits(family) && ext.references.iter().any(reference_names_code))
                .then_some((path, ext, family))
        })
        .collect();
    if targets.is_empty() {
        return Ok(result);
    }

    // Bare name -> dirty files declaring it, built once for the merge.
    let mut dirty_definers: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for (path, ext) in &overlay.added_extractions {
        for s in &ext.symbols {
            if s.kind == SymbolKind::File {
                continue;
            }
            if !s.name.is_empty() {
                dirty_definers
                    .entry(s.name.as_str())
                    .or_default()
                    .insert(path.as_str());
            }
            if let Some(tail) = bare_tail(&s.qualified_name) {
                dirty_definers
                    .entry(tail)
                    .or_default()
                    .insert(path.as_str());
            }
        }
    }
    // Import key -> live files, built once so a specifier is matched against a
    // handful of candidates instead of every path in the base.
    let mut files_by_import_key: HashMap<&str, Vec<&str>> = HashMap::new();
    if targets.iter().any(|(_, ext, _)| !ext.imports.is_empty()) {
        for (idx, &path) in live_files.iter().enumerate() {
            cancel.check_every(idx)?;
            for key in path_import_keys(path) {
                files_by_import_key.entry(key).or_default().push(path);
            }
        }
        for paths in files_by_import_key.values_mut() {
            paths.sort_unstable();
        }
    }

    // The files each target chose, in the order it chose them.
    let mut picks: Vec<Vec<String>> = Vec::with_capacity(targets.len());
    let mut definers_memo: HashMap<(LangFamily, String), Option<BTreeSet<String>>> = HashMap::new();

    for &(rel_path, ext, family) in &targets {
        cancel.check()?;
        // Files this target chose, whether or not another target chose them first.
        let mut chosen: HashSet<&str> = HashSet::new();

        let mut specs: BTreeSet<String> = BTreeSet::new();
        for imp in &ext.imports {
            let spec = imp.module_specifier.trim();
            if spec.is_empty() {
                continue;
            }
            specs.insert(spec.to_string());
            for (_, imported) in imp.binding_pairs() {
                let imported = imported.trim();
                if !imported.is_empty() {
                    specs.insert(format!("{spec}::{imported}"));
                    specs.insert(format!("{spec}/{imported}"));
                }
            }
        }
        'specs: for spec in &specs {
            for key in specifier_import_keys(spec) {
                let Some(paths) = files_by_import_key.get(key) else {
                    continue;
                };
                for &path in paths {
                    if path == rel_path
                        || chosen.contains(path)
                        || !specifier_matches_path(spec, path)
                    {
                        continue;
                    }
                    if chosen.len() >= neighborhood_cap {
                        break 'specs;
                    }
                    chosen.insert(path);
                }
            }
        }

        let mut names: BTreeSet<&str> = BTreeSet::new();
        for reference in ext.references.iter().filter(|r| reference_names_code(r)) {
            for text in [
                Some(reference.name.as_str()),
                reference.receiver_expr.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                let text = text.trim();
                if text.is_empty() || matches!(text, "self" | "this" | "Self" | "super" | "cls") {
                    continue;
                }
                names.insert(text);
                if let Some(tail) = bare_tail(text) {
                    names.insert(tail);
                }
            }
        }
        // Chosen files must outlive `definers_memo` borrows, so collect owned
        // paths for the name pass and merge them afterwards.
        let mut chosen_by_name: BTreeSet<String> = BTreeSet::new();
        for (name_idx, name) in names.into_iter().enumerate() {
            cancel.check_every(name_idx)?;
            let memo_key = (family, name.to_string());
            if !definers_memo.contains_key(&memo_key) {
                let definers = live_definers_of(
                    name,
                    family,
                    &dirty_definers,
                    overlay,
                    base,
                    lookups,
                    cancel,
                )?;
                definers_memo.insert(memo_key.clone(), definers);
            }
            let Some(definers) = &definers_memo[&memo_key] else {
                continue;
            };
            let fresh: Vec<&String> = definers
                .iter()
                .filter(|p| {
                    p.as_str() != rel_path
                        && !chosen.contains(p.as_str())
                        && !chosen_by_name.contains(p.as_str())
                })
                .collect();
            if chosen.len() + chosen_by_name.len() + fresh.len() > neighborhood_cap {
                continue;
            }
            chosen_by_name.extend(fresh.into_iter().cloned());
        }

        let mut picked: Vec<String> = chosen.into_iter().map(str::to_string).collect();
        picked.sort_unstable();
        picked.extend(chosen_by_name);
        picks.push(picked);
    }

    // A target that chose nothing has nowhere to cross to, so only the others
    // are resolved. They go first: the resolver is asked for exactly that prefix.
    let active: Vec<(&str, &Extraction)> = targets
        .iter()
        .zip(&picks)
        .filter(|(_, picked)| !picked.is_empty())
        .map(|(&(path, ext, _), _)| (path, ext))
        .collect();
    if active.is_empty() {
        return Ok(result);
    }
    let mut indexed: HashSet<String> = active.iter().map(|(path, _)| (*path).to_string()).collect();
    let merge_budget = neighborhood_cap.saturating_mul(NEIGHBORHOOD_MERGE_BUDGET_FACTOR);
    let mut wanted: Vec<String> = Vec::new();
    let mut wanted_set: HashSet<&str> = HashSet::new();
    'picks: for picked in &picks {
        for path in picked {
            if indexed.contains(path) || wanted_set.contains(path.as_str()) {
                continue;
            }
            if wanted.len() >= merge_budget {
                break 'picks;
            }
            wanted_set.insert(path.as_str());
            wanted.push(path.clone());
        }
    }

    let mut corpus: Vec<Extraction> = Vec::with_capacity(active.len() + wanted.len());
    for &(_, ext) in &active {
        corpus.push(ext.clone());
    }
    for (idx, path) in wanted.into_iter().enumerate() {
        cancel.check_every(idx)?;
        if let Some(ext) = overlay
            .added_extractions
            .get(&path)
            .or_else(|| affected_extractions.get(&path))
        {
            corpus.push(ext.clone());
            indexed.insert(path);
            continue;
        }
        if !live_files.contains(path.as_str()) {
            continue;
        }
        cancel.check()?;
        #[cfg(test)]
        STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow_mut().push(path.clone()));
        if let Some(ext) = base.latest_extraction_for_path(&path)? {
            corpus.push(ext);
            indexed.insert(path);
        }
    }

    cancel.check()?;
    let mut resolver = devmap_resolve::Resolver::new();
    resolver.index_go_modules(go_modules);
    resolver.index_extractions(&corpus);
    cancel.check()?;
    // A tripped resolution budget abstains: these edges are additive, and the
    // per-file lane still reports everything it did before.
    let active_paths: HashSet<&str> = active.iter().map(|(path, _)| *path).collect();
    let Ok(resolved) = resolver.resolve_all(&corpus[..active.len()]) else {
        return Ok(result);
    };
    cancel.check()?;

    for (edge_idx, edge) in resolved.edges.iter().enumerate() {
        cancel.check_every(edge_idx)?;
        if !matches!(
            edge.edge_kind,
            EdgeKind::References | EdgeKind::Extends | EdgeKind::Implements
        ) || edge.source_file == edge.target_file
            || !active_paths.contains(edge.source_file.as_str())
            || !indexed.contains(&edge.target_file)
            || overlay.is_file_tombstoned(Path::new(&edge.target_file))
            || overlay.is_symbol_tombstoned(&edge.target_symbol)
        {
            continue;
        }
        // The member itself and every type it hangs off: `Thing.area` is only
        // as trustworthy as the choice of `Thing`.
        let family = family_of(&edge.source_file);
        let segments: Vec<&str> = qual_tail(&edge.target_symbol)
            .split('.')
            .map(|segment| segment.trim().trim_start_matches(['-', '+']))
            .filter(|segment| !segment.is_empty())
            .collect();
        let Some((&member, owners)) = segments.split_last() else {
            continue;
        };
        let mut covered = true;
        for (segment, is_member) in owners
            .iter()
            .map(|&owner| (owner, false))
            .chain(std::iter::once((member, true)))
        {
            let memo_key = (family, segment.to_string());
            if !definers_memo.contains_key(&memo_key) {
                let definers = live_definers_of(
                    segment,
                    family,
                    &dirty_definers,
                    overlay,
                    base,
                    lookups,
                    cancel,
                )?;
                definers_memo.insert(memo_key.clone(), definers);
            }
            covered = definers_memo[&memo_key].as_ref().is_some_and(|definers| {
                definers.iter().all(|p| indexed.contains(p))
                    && (!is_member || definers.contains(&edge.target_file))
            });
            if !covered {
                break;
            }
        }
        if !covered {
            continue;
        }
        let res_kind = edge.resolution.as_ref().map(|res| res.kind());
        result
            .by_source
            .entry(edge.source_file.clone())
            .or_default()
            .push(StoredEdge {
                source_file: edge.source_file.clone(),
                target_file: edge.target_file.clone(),
                source_symbol: edge.source_symbol.clone(),
                target_symbol: edge.target_symbol.clone(),
                edge_kind: format!("{:?}", edge.edge_kind),
                confidence: edge.confidence.persist_real() as f32,
                resolution: res_kind.map(|kind| kind.label().to_string()),
            });
    }
    Ok(result)
}

/// The edges one dirty file contributes to the merged index (standalone helper
/// with no affected base extractions).
#[cfg(all(test, feature = "parse"))]
fn resolve_delta_stored_edges(
    rel_path: &str,
    ext: &Extraction,
    overlay: &WorktreeOverlay,
    base: &Store,
    base_scope_paths: &[String],
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<StoredEdge>> {
    let empty_affected = BTreeMap::new();
    let mut live_files: HashSet<&str> =
        HashSet::with_capacity(base_scope_paths.len() + overlay.added_extractions.len());
    for path in overlay.added_extractions.keys() {
        live_files.insert(path.as_str());
    }
    for bp in base_scope_paths {
        let p = Path::new(bp);
        if !overlay.is_file_tombstoned(p)
            && !overlay.modified_files.contains_key(p)
            && !overlay.added_extractions.contains_key(bp)
        {
            live_files.insert(bp.as_str());
        }
    }
    let neighborhood = resolve_neighborhood_edges(
        &[(rel_path, ext)],
        overlay,
        &empty_affected,
        base,
        &live_files,
        lookups,
        DEFAULT_NEIGHBORHOOD_CAP,
        &[],
        cancel,
    )?;
    resolve_delta_stored_edges_with_affected(
        rel_path,
        ext,
        overlay,
        &empty_affected,
        base,
        &live_files,
        base_scope_paths,
        lookups,
        &mut GoLaneImports::default(),
        &neighborhood,
        cancel,
    )
}

/// The edges one dirty or affected base file contributes to the merged index.
///
/// `base_scope_paths` is every path the base indexes, read once per merge by the
/// caller. `lookups` memoises [`base_symbols_for_callee`] across the merge.
/// `go` memoises the Go package lookups the same way. `neighborhood` holds the
/// cross-file `References`, `Extends` and `Implements` edges
/// [`resolve_neighborhood_edges`] resolved for the merge; this file's are
/// appended after its own.
#[allow(clippy::too_many_arguments)]
fn resolve_delta_stored_edges_with_affected(
    rel_path: &str,
    ext: &Extraction,
    overlay: &WorktreeOverlay,
    affected_extractions: &BTreeMap<String, Extraction>,
    base: &Store,
    live_files: &HashSet<&str>,
    base_scope_paths: &[String],
    lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>,
    go: &mut GoLaneImports,
    neighborhood: &NeighborhoodEdges,
    cancel: &crate::cancel::Cancel,
) -> Result<Vec<StoredEdge>> {
    cancel.check()?;
    let mut out = Vec::new();
    let caller_family = LangFamily::from_lang(devmap_extract::languages::detect_language(
        Path::new(rel_path),
    ));
    let aliases = import_alias_maps(ext);
    // What each Go import names, where a `go.mod` settles it.
    let mut go_declared: HashMap<&str, devmap_resolve::resolver::GoImport> = HashMap::new();
    if ext.language == "go" {
        for imp in &ext.imports {
            let spec = go_import_spec(&imp.module_specifier);
            let declared = go.declared(rel_path, spec, live_files);
            if declared != devmap_resolve::resolver::GoImport::Undeclared {
                go_declared.insert(spec, declared);
            }
        }
    }
    let import_reaches = |spec: &str, cand_file: &str| match go_declared.get(go_import_spec(spec)) {
        Some(devmap_resolve::resolver::GoImport::Package(dir)) => {
            is_importable_go_file(cand_file) && parent_dir_str(cand_file) == go_dir_key(dir)
        }
        Some(_) => false,
        None => {
            specifier_matches_path(spec, cand_file)
                || (caller_family == LangFamily::Go && go_specifier_matches_file(spec, cand_file))
        }
    };

    // 1. Canonical intra-file resolution (`Contains`, `SameFile`, `ReceiverType`,
    //    Go/Rust type-literal `References`, local bindings, builtins) via the
    //    real `devmap_resolve::Resolver` over just this delta extraction.
    let mut local_resolver = devmap_resolve::Resolver::new();
    local_resolver.index_go_modules(&go.modules);
    local_resolver.index_extractions(std::slice::from_ref(ext));
    cancel.check()?;
    let local_res = local_resolver.resolve_all(std::slice::from_ref(ext))?;
    cancel.check()?;

    for (edge_idx, edge) in local_res.edges.iter().enumerate() {
        cancel.check_every(edge_idx)?;
        let res_kind = edge.resolution.as_ref().map(|res| res.kind());
        // Single-file `local_resolver` cannot see namesakes in other live files:
        // drop `UniqueGlobal` edges (Calls or References) when another live file
        // in a mutually admitted `LangFamily` declares the same bare name.
        if res_kind == Some(ResolutionKind::UniqueGlobal) {
            if let Some(target_bare) = bare_tail(&edge.target_symbol) {
                if corpus_has_other_symbol_named(
                    target_bare,
                    rel_path,
                    caller_family,
                    overlay,
                    base,
                    lookups,
                    cancel,
                )? {
                    continue;
                }
            }
        }
        // In Go, duplicate `Type.Method` declarations across sibling files in
        // the same package cause cold resolution to abstain on `ReceiverType`.
        if caller_family == LangFamily::Go && res_kind == Some(ResolutionKind::ReceiverType) {
            let target_qtail = qual_tail(&edge.target_symbol);
            if let Some((_, method_name)) = target_qtail.rsplit_once('.') {
                if go_same_dir_has_other_method(
                    rel_path,
                    target_qtail,
                    method_name,
                    overlay,
                    base,
                    lookups,
                    cancel,
                )? {
                    continue;
                }
            }
        }
        out.push(StoredEdge {
            source_file: edge.source_file.clone(),
            target_file: edge.target_file.clone(),
            source_symbol: edge.source_symbol.clone(),
            target_symbol: edge.target_symbol.clone(),
            edge_kind: format!("{:?}", edge.edge_kind),
            confidence: edge.confidence.persist_real() as f32,
            resolution: res_kind.map(|kind| kind.label().to_string()),
        });
    }

    // Only admit cross-file eligible unresolved call sites into Step 2.
    // Never admit local bindings, builtins, host globals, typed-receiver member
    // misses, intra-file ambiguous/capped globals, over-cap dispatch sites
    // (which already emitted their direct edge into `local_res.edges`), or
    // overload self-calls. Key by `(start, end, callee, receiver, source_symbol)`
    // so shared-span calls resolved in `local_res.edges` cannot re-enter Step 2.
    let mut unresolved_call_sites: HashMap<(usize, usize, &str, Option<&str>, &str), usize> =
        HashMap::new();
    for u in &local_res.unresolved {
        if u.kind != UnresolvedKind::Call {
            continue;
        }
        let class_eligible = matches!(
            u.class,
            UnresolvedClass::NoNamesake
                | UnresolvedClass::UninferredReceiver
                | UnresolvedClass::External { .. }
                | UnresolvedClass::Unresolved
                | UnresolvedClass::ModulePath
        );
        if !class_eligible {
            continue;
        }
        let resolution_eligible = match u.resolution.as_ref() {
            Resolution::AmbiguousGlobal { .. }
            | Resolution::CappedGlobal { .. }
            | Resolution::Dispatch { .. } => false,
            Resolution::Unresolved { reason } if reason.contains("overloads share one id") => false,
            _ => true,
        };
        if !resolution_eligible {
            continue;
        }
        if let Some(s) = u.site {
            *unresolved_call_sites
                .entry((
                    s.start,
                    s.end,
                    u.callee_name.as_str(),
                    u.receiver.as_deref(),
                    u.source_symbol.as_str(),
                ))
                .or_insert(0) += 1;
        }
    }

    let cross_file_calls = out.len();
    if caller_family.admits(caller_family)
        && ext
            .capabilities()
            .contains(devmap_extract::languages::Capability::Calls)
    {
        let mut jvm_packages: HashMap<String, Option<String>> = HashMap::new();
        for (call_idx, call) in ext.calls.iter().enumerate() {
            cancel.check_every(call_idx)?;
            let raw_caller = call.caller_symbol.as_deref().unwrap_or(rel_path);
            let site_key = (
                call.span.start_byte,
                call.span.end_byte,
                call.callee_name.as_str(),
                call.receiver_expr.as_deref(),
                raw_caller,
            );
            match unresolved_call_sites.get_mut(&site_key) {
                Some(remaining) if *remaining > 0 => {
                    *remaining -= 1;
                }
                _ => continue,
            }
            let raw_callee = call.callee_name.trim();
            if raw_callee.is_empty() {
                continue;
            }
            let source_symbol = call
                .caller_symbol
                .as_deref()
                .map(|caller| {
                    let want_qual = node_id_of(rel_path, caller);
                    ext.symbols
                        .iter()
                        .find(|s| {
                            s.qualified_name == caller
                                || s.name == caller
                                || node_id_of(rel_path, &s.qualified_name) == want_qual
                        })
                        .map(|s| s.qualified_name.clone())
                        .unwrap_or(want_qual)
                })
                .unwrap_or_else(|| rel_path.to_string());
            let raw_recv = call.receiver_expr.as_deref().map(str::trim).filter(|r| {
                !r.is_empty() && !matches!(*r, "self" | "this" | "Self" | "super" | "cls")
            });

            // `errors.New` through an import that leaves the repository calls
            // nothing in it, however unique the callee's name is here.
            // A parameter or a local of that name hides the import where it is in
            // scope. Without stored Go facts there is no local to find.
            let hidden = |recv: &str| {
                ext.go_facts.as_ref().is_some_and(|facts| {
                    facts.locals.iter().any(|local| {
                        local.name == recv
                            && local.from <= call.span.start_byte
                            && call.span.start_byte < local.to
                    })
                })
            };
            if raw_recv.is_some_and(|recv| {
                ext.imports.iter().any(|imp| {
                    let spec = go_import_spec(&imp.module_specifier);
                    go_declared.get(spec) == Some(&devmap_resolve::resolver::GoImport::Outside)
                        && imp
                            .alias
                            .as_deref()
                            .map(str::trim)
                            .filter(|a| !a.is_empty())
                            .map_or_else(
                                || {
                                    devmap_resolve::Resolver::go_import_trailing_package(spec)
                                        == Some(recv)
                                },
                                |alias| alias == recv,
                            )
                }) && !hidden(recv)
            }) {
                continue;
            }

            // Kotlin <-> Java qualified-member bridge (mirrors `Resolver::jvm_qualified_member`).
            if matches!(caller_family, LangFamily::Kotlin | LangFamily::Java) {
                if let Some(recv_text) = raw_recv {
                    if let Some((target_file, target_symbol)) =
                        resolve_stacked_jvm_qualified_member(
                            rel_path,
                            ext,
                            recv_text,
                            raw_callee,
                            overlay,
                            base,
                            lookups,
                            &mut jvm_packages,
                            cancel,
                        )?
                    {
                        out.push(StoredEdge {
                            source_file: rel_path.to_string(),
                            target_file,
                            source_symbol,
                            target_symbol,
                            edge_kind: "Calls".to_string(),
                            confidence: ResolutionKind::ImportScoped.confidence().persist_real()
                                as f32,
                            resolution: Some(ResolutionKind::ImportScoped.label().to_string()),
                        });
                        continue;
                    }
                }
            }

            // Resolve symbol and module import aliases (`use a::b as c`, `import { b as c }`,
            // `use crate::mod_a as m`, `import * as m`).
            let mut explicit_specs: Vec<String> = Vec::new();
            let (callee, recv): (&str, Option<&str>) = match raw_recv {
                None => {
                    if let Some((spec, imported)) = aliases.symbol_aliases.get(raw_callee) {
                        if !spec.is_empty() {
                            explicit_specs.push(spec.clone());
                        }
                        (imported.as_str(), None)
                    } else {
                        (raw_callee, None)
                    }
                }
                Some(r) => {
                    if let Some(mod_spec) = aliases.module_aliases.get(r) {
                        explicit_specs.push(mod_spec.clone());
                        (raw_callee, None)
                    } else if let Some((spec, imported)) = aliases.symbol_aliases.get(r) {
                        if !spec.is_empty() {
                            explicit_specs.push(spec.clone());
                            explicit_specs.push(format!("{spec}::{imported}"));
                            explicit_specs.push(format!("{spec}/{imported}"));
                        } else {
                            explicit_specs.push(imported.clone());
                        }
                        (raw_callee, Some(imported.as_str()))
                    } else {
                        (raw_callee, Some(r))
                    }
                }
            };

            // 2. Cross-file resolution across other delta extractions + non-masked base symbols.
            let (mut candidates, base_exhaustive) = collect_candidates_for_name(
                callee,
                rel_path,
                caller_family,
                overlay,
                base,
                lookups,
                cancel,
            )?;

            if let Some(r) = recv {
                let narrowed: BTreeSet<(String, String)> = candidates
                    .iter()
                    .filter(|(cand_file, cand_qual)| {
                        cand_qual.contains(&format!("{r}.{callee}"))
                            || cand_qual.contains(&format!("{r}::{callee}"))
                            || Path::new(cand_file).file_stem().and_then(|s| s.to_str()) == Some(r)
                            || (caller_family == LangFamily::Go
                                && parent_dir_str(cand_file).rsplit('/').next() == Some(r))
                    })
                    .cloned()
                    .collect();
                if !narrowed.is_empty() {
                    candidates = narrowed;
                }
            }

            // 2a. Explicit import + re-export chain resolution across dirty and affected files.
            // Checked ahead of same-directory proximity so barrel redirections (e.g.
            // `src/barrel.ts` switching `./a` -> `./b` in the same `src/` directory)
            // resolve uniquely to the re-exported target.
            let mut import_targets: Vec<(String, String)> = Vec::new();
            for spec in &explicit_specs {
                import_targets.push((spec.clone(), callee.to_string()));
            }
            for imp in &ext.imports {
                let spec = imp.module_specifier.trim();
                if spec.is_empty() {
                    continue;
                }
                let mut matched_imp = false;
                for (local, imported) in imp.binding_pairs() {
                    if local == raw_callee || imported == callee {
                        let name = if imported.is_empty() || imported == "*" {
                            callee.to_string()
                        } else {
                            imported.to_string()
                        };
                        import_targets.push((spec.to_string(), name));
                        matched_imp = true;
                    } else if imported == "*" {
                        import_targets.push((spec.to_string(), callee.to_string()));
                        matched_imp = true;
                    }
                }
                if !matched_imp
                    && (raw_recv.is_some_and(|r| imp.alias.as_deref() == Some(r))
                        || (ext.language == "rust"
                            && (spec.ends_with(&format!("::{callee}")) || spec.ends_with("::*"))))
                {
                    import_targets.push((spec.to_string(), callee.to_string()));
                }
            }

            let mut reexport_matched: BTreeSet<(String, String)> = BTreeSet::new();
            for (spec, sym_name) in &import_targets {
                let Some(imported_file) = resolve_module_specifier_to_live_file(
                    rel_path,
                    &ext.language,
                    spec,
                    overlay,
                    live_files,
                    base_scope_paths,
                ) else {
                    continue;
                };
                for (target_file, target_name) in follow_reexport_chain(
                    &imported_file,
                    sym_name,
                    overlay,
                    affected_extractions,
                    live_files,
                    base_scope_paths,
                ) {
                    if target_name == callee {
                        for (cand_file, cand_sym) in &candidates {
                            if *cand_file == target_file {
                                reexport_matched.insert((cand_file.clone(), cand_sym.clone()));
                            }
                        }
                    } else {
                        let (renamed_cands, _) = collect_candidates_for_name(
                            &target_name,
                            rel_path,
                            caller_family,
                            overlay,
                            base,
                            lookups,
                            cancel,
                        )?;
                        for (cand_file, cand_sym) in renamed_cands {
                            if cand_file == target_file {
                                reexport_matched.insert((cand_file, cand_sym));
                            }
                        }
                    }
                }
            }

            if reexport_matched.len() == 1 {
                if let Some((target_file, target_symbol)) = reexport_matched.into_iter().next() {
                    out.push(StoredEdge {
                        source_file: rel_path.to_string(),
                        target_file,
                        source_symbol,
                        target_symbol,
                        edge_kind: "Calls".to_string(),
                        confidence: ResolutionKind::ImportScoped.confidence().persist_real() as f32,
                        resolution: Some(ResolutionKind::ImportScoped.label().to_string()),
                    });
                    continue;
                }
            } else if reexport_matched.len() > 1 {
                continue;
            }

            let imported: Vec<&(String, String)> = candidates
                .iter()
                .filter(|(cand_file, _)| {
                    // A sibling file is not in scope of a bare Rust call: only an
                    // import, a path or a macro brings its items in.
                    (Path::new(cand_file).parent() == Path::new(rel_path).parent()
                        && !(ext.language == "rust" && recv.is_none()))
                        || explicit_specs
                            .iter()
                            .any(|spec| import_reaches(spec, cand_file))
                        || ext
                            .imports
                            .iter()
                            .any(|imp| import_reaches(&imp.module_specifier, cand_file))
                })
                .collect();

            if imported.len() == 1 {
                let (target_file, target_symbol) = imported[0];
                out.push(StoredEdge {
                    source_file: rel_path.to_string(),
                    target_file: target_file.clone(),
                    source_symbol,
                    target_symbol: target_symbol.clone(),
                    edge_kind: "Calls".to_string(),
                    confidence: ResolutionKind::ImportScoped.confidence().persist_real() as f32,
                    resolution: Some(ResolutionKind::ImportScoped.label().to_string()),
                });
            } else if candidates.len() == 1 && base_exhaustive {
                // `UniqueGlobal` claims no other symbol in the corpus carries the
                // name. That holds only when the base lookup saw every match and
                // this file itself does not also declare a namesake.
                let self_declares_callee = ext
                    .symbols
                    .iter()
                    .any(|s| s.name == callee || bare_tail(&s.qualified_name) == Some(callee));
                if !self_declares_callee {
                    if let Some((target_file, target_symbol)) = candidates.into_iter().next() {
                        out.push(StoredEdge {
                            source_file: rel_path.to_string(),
                            target_file,
                            source_symbol,
                            target_symbol,
                            edge_kind: "Calls".to_string(),
                            confidence: ResolutionKind::UniqueGlobal.confidence().persist_real()
                                as f32,
                            resolution: Some(ResolutionKind::UniqueGlobal.label().to_string()),
                        });
                    }
                }
            }
        }
    }

    // A composite literal or a conversion is written like a call and names a
    // type, which nothing runs: a use, not a call, as in a build.
    let mut type_uses: Vec<StoredEdge> = Vec::new();
    if matches!(caller_family, LangFamily::Go | LangFamily::Rust) {
        for edge in out.split_off(cross_file_calls) {
            if declares_only_a_type(
                &edge.target_file,
                &edge.target_symbol,
                overlay,
                base,
                lookups,
            )? {
                type_uses.push(StoredEdge {
                    edge_kind: format!("{:?}", EdgeKind::References),
                    ..edge
                });
            } else {
                out.push(edge);
            }
        }
    }

    // Built on the first Go import: what this file's base imports resolved to.
    let mut go_hints: Option<GoBaseImportHints> = None;
    let mut go_linked: BTreeSet<String> = BTreeSet::new();
    for (imp_idx, imp) in ext.imports.iter().enumerate() {
        cancel.check_every(imp_idx)?;
        let spec = imp.module_specifier.trim();
        if spec.is_empty() {
            continue;
        }
        if let Some(target_file) = resolve_module_specifier_to_live_file(
            rel_path,
            &ext.language,
            spec,
            overlay,
            live_files,
            base_scope_paths,
        ) {
            out.push(StoredEdge {
                source_file: rel_path.to_string(),
                target_file: target_file.clone(),
                source_symbol: rel_path.to_string(),
                target_symbol: target_file,
                edge_kind: "Imports".to_string(),
                confidence: 1.0,
                resolution: Some("ImportScoped".to_string()),
            });
            continue;
        }
        if ext.language == "go" {
            if go_hints.is_none() {
                go_hints = Some(go_base_import_hints_for(rel_path, ext, overlay, base)?);
            }
            let hints = go_hints.as_ref().expect("set above");
            for target in resolve_go_import_targets(
                rel_path,
                spec,
                hints,
                go,
                live_files,
                overlay,
                affected_extractions,
                base,
            )? {
                go_linked.insert(target.clone());
                out.push(StoredEdge {
                    source_file: rel_path.to_string(),
                    target_file: target.clone(),
                    source_symbol: rel_path.to_string(),
                    target_symbol: target,
                    edge_kind: "Imports".to_string(),
                    confidence: 1.0,
                    resolution: Some("ImportScoped".to_string()),
                });
            }
            continue;
        }
        if ext.language == "rust"
            || (LangFamily::from_lang(&ext.language) == LangFamily::JsTs
                && (spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('@')))
        {
            continue;
        }
        let mut candidate_specs = vec![spec.to_string()];
        for (_, imported) in imp.binding_pairs() {
            let imported = imported.trim();
            if !imported.is_empty() {
                candidate_specs.push(format!("{spec}::{imported}"));
                candidate_specs.push(format!("{spec}/{imported}"));
            }
        }
        for cand_spec in candidate_specs {
            let mut matched_files: BTreeSet<String> = BTreeSet::new();
            for other_path in overlay.added_extractions.keys() {
                if other_path != rel_path && specifier_matches_path(&cand_spec, other_path) {
                    matched_files.insert(other_path.clone());
                }
            }
            if matched_files.is_empty() {
                for bp in base_scope_paths {
                    let p = Path::new(bp);
                    if bp != rel_path
                        && !overlay.is_file_tombstoned(p)
                        && specifier_matches_path(&cand_spec, bp)
                    {
                        matched_files.insert(bp.clone());
                    }
                }
            }
            if matched_files.len() == 1 {
                if let Some(target_file) = matched_files.into_iter().next() {
                    out.push(StoredEdge {
                        source_file: rel_path.to_string(),
                        target_file: target_file.clone(),
                        source_symbol: rel_path.to_string(),
                        target_symbol: target_file,
                        edge_kind: "Imports".to_string(),
                        confidence: 1.0,
                        resolution: Some("ImportScoped".to_string()),
                    });
                    break;
                }
            }
        }
    }

    // What the base reached stands in for a rule the lane cannot see. Where a
    // `go.mod` settles every import, the lane has just applied the rule itself.
    let go_settled = ext
        .imports
        .iter()
        .all(|imp| go_declared.contains_key(go_import_spec(&imp.module_specifier)));
    if let Some(hints) = go_hints.as_ref().filter(|_| !go_settled) {
        for dir in &hints.kept {
            for target in go_dir_targets(
                rel_path,
                dir,
                go,
                live_files,
                overlay,
                affected_extractions,
                base,
            )? {
                if go_linked.insert(target.clone()) {
                    out.push(StoredEdge {
                        source_file: rel_path.to_string(),
                        target_file: target.clone(),
                        source_symbol: rel_path.to_string(),
                        target_symbol: target,
                        edge_kind: "Imports".to_string(),
                        confidence: 1.0,
                        resolution: Some("ImportScoped".to_string()),
                    });
                }
            }
        }
    }

    // 4. Cross-file `References`, `Extends` and `Implements`, resolved once per
    //    merge over this file's bounded neighbourhood.
    if let Some(edges) = neighborhood.by_source.get(rel_path) {
        out.extend(edges.iter().cloned());
    }
    // After them: where both name one use, the merge keeps the resolver's label.
    out.extend(type_uses);

    Ok(out)
}

/// A resolver that knows the worktree's manifests, as a build's does. Without
/// them a call by package name (a Rust integration test's `my_crate::api::f()`),
/// a tsconfig path or a Go module path binds to nothing.
fn resolver_with_manifests(
    root: &Path,
    cancel: &crate::cancel::Cancel,
) -> Result<devmap_resolve::Resolver> {
    let mut resolver = devmap_resolve::Resolver::new();
    let manifests =
        devmap_extract::gomod::collect_project_manifests_cancellable(root, cancel.flag());
    // A walk stopped by the flag reports it as the query's own cancellation.
    cancel.check()?;
    resolver.index_project_manifests(&manifests?);
    Ok(resolver)
}

/// Tell a whole-corpus resolver which Go package directories of the worktree
/// hold a `.go` file the merged corpus does not, as `devmap build` and the
/// daemon do. Go compiles every `.go` file in a directory, so a gitignored
/// `*.pb.go` there can declare the second method that makes an
/// unexported-selector answer ambiguous; the resolver abstains in a marked
/// directory rather than vouch for a package it only partly read.
///
/// Must follow `index_extractions`, which resets the set this extends. Costs
/// one `read_dir` per Go package directory.
fn mark_unvouched_go_dirs(
    resolver: &mut devmap_resolve::Resolver,
    root: &Path,
    extractions: &[Extraction],
) {
    resolver.mark_go_dirs_incomplete(devmap_extract::go_dirs_with_unindexed_files(
        root,
        extractions.iter().map(|ext| ext.file_path.as_str()),
    ));
}

/// A full merge loads every extraction of the base and can take gigabytes.
/// Queries on one [`StackedStore`] already wait for each other on its cache, but
/// a process can hold several for one lane, so a full merge also takes its turn
/// in the process. A cancelled caller stops waiting.
static FULL_MERGE_GATE: Mutex<()> = Mutex::new(());

fn one_full_merge_at_a_time(
    cancel: &crate::cancel::Cancel,
) -> Result<std::sync::MutexGuard<'static, ()>> {
    loop {
        cancel.check()?;
        match FULL_MERGE_GATE.try_lock() {
            Ok(guard) => return Ok(guard),
            // It guards no data: a merge that panicked left nothing behind.
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Full merged resolution fallback via `devmap_resolve::Resolver`, used when the
/// affected file set reaches half of the corpus (matching `affected_closure` in
/// `devmap-cli`).
fn resolve_full_merged_edges(
    root: &Path,
    base_index: &GenerationEdges,
    overlay: &WorktreeOverlay,
    base: &Store,
    generation: u32,
    cancel: &crate::cancel::Cancel,
) -> Result<GenerationEdges> {
    #[cfg(test)]
    STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(c.get() + 1));

    let _one = one_full_merge_at_a_time(cancel)?;
    let Some(base_extractions) = base.latest_extractions_until(&mut || cancel.is_cancelled())?
    else {
        cancel.check()?;
        return Err(crate::cancel::QueryCancelled.into());
    };
    cancel.check()?;

    let mut extractions: Vec<Extraction> =
        Vec::with_capacity(base_extractions.len() + overlay.added_extractions.len());
    for (idx, ext) in base_extractions.into_iter().enumerate() {
        cancel.check_every(idx)?;
        let p = Path::new(&ext.file_path);
        if overlay.is_file_tombstoned(p)
            || overlay.modified_files.contains_key(p)
            || overlay.added_extractions.contains_key(&ext.file_path)
        {
            continue;
        }
        extractions.push(ext);
    }
    for (idx, ext) in overlay.added_extractions.values().enumerate() {
        cancel.check_every(idx)?;
        extractions.push(ext.clone());
    }
    extractions.sort_by(|a, b| a.file_path.cmp(&b.file_path));

    cancel.check()?;
    let mut resolver = resolver_with_manifests(root, cancel)?;
    resolver.index_extractions(&extractions);
    mark_unvouched_go_dirs(&mut resolver, root, &extractions);
    cancel.check()?;
    let res = resolver.resolve_all(&extractions)?;
    cancel.check()?;

    let mut merged: Vec<StoredEdge> = Vec::with_capacity(res.edges.len());
    let mut seen: HashSet<(String, String, String, String, String)> = HashSet::new();
    for (idx, edge) in res.edges.into_iter().enumerate() {
        cancel.check_every(idx)?;
        let res_label = edge
            .resolution
            .as_ref()
            .map(|r| r.kind().label().to_string());
        let stored = StoredEdge {
            source_file: edge.source_file,
            target_file: edge.target_file,
            source_symbol: edge.source_symbol,
            target_symbol: edge.target_symbol,
            edge_kind: format!("{:?}", edge.edge_kind),
            confidence: edge.confidence.persist_real() as f32,
            resolution: res_label,
        };
        let key = (
            stored.source_file.clone(),
            stored.target_file.clone(),
            stored.source_symbol.clone(),
            stored.target_symbol.clone(),
            stored.edge_kind.clone(),
        );
        if seen.insert(key) {
            merged.push(stored);
        }
    }

    // Base edges carry the label the store recorded and lane edges the tier
    // the resolver just gave them, so the merged index reads those back rather
    // than reconstructing every tier from file equality: a lane must not report
    // an import-scoped edge as a guessed `UniqueGlobal`.
    Ok(GenerationEdges::build_with_stored_evidence(
        Arc::new(merged),
        base_index.analysis().cloned(),
    )?
    .with_generation(generation))
}

/// The base edge index with the delta applied: base edges whose file or symbol
/// the delta masked (or whose source file is in the affected closure of base
/// files) are dropped, and each dirty and affected file's edges are resolved.
/// When the affected set reaches half of the corpus, falls back to full merged
/// resolution via `devmap_resolve::Resolver`.
/// Edges are de-duplicated on `(source file, target file, source symbol, target
/// symbol, kind)`.
///
/// This walks every base edge and materialises the survivors, so its cost grows
/// with the base. `StackedStore::generation_edges_with_id` caches the result.
fn merge_generation_edges(
    root: &Path,
    base_index: &GenerationEdges,
    overlay: &WorktreeOverlay,
    base: &Store,
    generation: u32,
    cancel: &crate::cancel::Cancel,
) -> Result<GenerationEdges> {
    merge_generation_edges_with_cap(
        root,
        base_index,
        overlay,
        base,
        generation,
        DEFAULT_NEIGHBORHOOD_CAP,
        cancel,
    )
}

/// [`merge_generation_edges`] with an explicit per-file neighbour cap.
fn merge_generation_edges_with_cap(
    root: &Path,
    base_index: &GenerationEdges,
    overlay: &WorktreeOverlay,
    base: &Store,
    generation: u32,
    neighborhood_cap: usize,
    cancel: &crate::cancel::Cancel,
) -> Result<GenerationEdges> {
    cancel.check()?;
    let base_scope_paths: Vec<String> = base
        .latest_scope_inputs()?
        .map(|(_, _, base_files)| base_files.into_iter().map(|(bp, _)| bp).collect())
        .unwrap_or_default();

    let mut live_files: HashSet<&str> =
        HashSet::with_capacity(base_scope_paths.len() + overlay.added_extractions.len());
    for path in overlay.added_extractions.keys() {
        live_files.insert(path.as_str());
    }
    for bp in &base_scope_paths {
        let p = Path::new(bp);
        if !overlay.is_file_tombstoned(p)
            && !overlay.modified_files.contains_key(p)
            && !overlay.added_extractions.contains_key(bp)
        {
            live_files.insert(bp.as_str());
        }
    }
    let base_index_file_count = base_index.files(false).count();
    let corpus_file_count = live_files.len().max(base_index_file_count);
    let can_full_fallback = !base_scope_paths.is_empty() && corpus_file_count > 0;
    let exceeds_threshold = |affected_base_count: usize| -> bool {
        can_full_fallback
            && affected_base_count > 0
            && (overlay.added_extractions.len() + affected_base_count) * 2 >= corpus_file_count
    };

    // Build reverse `Imports` adjacency from `base_index` so we can find
    // unmodified base files that import dirty/tombstoned files (and follow
    // transitive re-export chains).
    let mut importers_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for id in 0..base_index.len() as u32 {
        cancel.check_every(id as usize)?;
        if base_index.kind(id) == EdgeKind::Imports {
            let src = base_index.source_file(id);
            let dst = base_index.target_file(id);
            if src != dst {
                importers_of.entry(dst).or_default().push(src);
            }
        }
    }

    let is_unmodified_base = |path: &str| -> bool {
        let p = Path::new(path);
        !overlay.is_file_tombstoned(p)
            && !overlay.modified_files.contains_key(p)
            && !overlay.added_extractions.contains_key(path)
    };

    // Requirement 1 (wave 0): unmodified base files that directly import any
    // modified or tombstoned worktree file.
    let mut affected_base_files: BTreeSet<String> = BTreeSet::new();
    let mut pending_decode: Vec<String> = Vec::new();
    let mut dirty_or_tombstoned_seeds: BTreeSet<String> = BTreeSet::new();
    for p in overlay.modified_files.keys() {
        if let Some(s) = p.to_str() {
            dirty_or_tombstoned_seeds.insert(s.to_string());
        }
    }
    for p in &overlay.tombstoned_files {
        if let Some(s) = p.to_str() {
            dirty_or_tombstoned_seeds.insert(s.to_string());
        }
    }
    for p in overlay.added_extractions.keys() {
        dirty_or_tombstoned_seeds.insert(p.clone());
    }
    for seed in &dirty_or_tombstoned_seeds {
        if let Some(importers) = importers_of.get(seed.as_str()) {
            for &importer in importers {
                if is_unmodified_base(importer) && affected_base_files.insert(importer.to_string())
                {
                    pending_decode.push(importer.to_string());
                }
            }
        }
    }

    // A `go.mod` decides which directory an import names, or that it names none
    // here, and an importer's own text says nothing of that. A lane that adds,
    // changes or drops one resolves the whole merged tree again: the bounded
    // neighbourhood resolver cannot type a receiver, so asking it for each Go
    // file of the base lost the typed calls between them.
    let go_mods: Vec<&String> = dirty_or_tombstoned_seeds
        .iter()
        .filter(|path| {
            Path::new(path)
                .file_name()
                .is_some_and(|name| name == "go.mod")
        })
        .collect();
    if !go_mods.is_empty() && go_modules_changed(root, base, &go_mods, cancel)? {
        if can_full_fallback {
            return resolve_full_merged_edges(root, base_index, overlay, base, generation, cancel);
        }
        // Edges but no list of the files they came from: they cannot be resolved
        // again, and answering with them would be answering with the old modules.
        if !base_index.is_empty() {
            bail!(
                "this lane changes go.mod and its base records no files to resolve again, \
                 so its edges cannot be answered; run `devmap build --manifest`"
            );
        }
    }

    // Requirement 2: collect symbol names newly added in `overlay.added_extractions`
    // and query the base unresolved ledger for unmodified base files calling them.
    let mut newly_added_names: BTreeSet<String> = BTreeSet::new();
    let mut dirty_keys: Vec<&String> = overlay.added_extractions.keys().collect();
    dirty_keys.sort();
    for rel_path in &dirty_keys {
        cancel.check()?;
        let Some(ext) = overlay.added_extractions.get(*rel_path) else {
            continue;
        };
        let base_ext = base.latest_extraction_for_path(rel_path)?;
        let mut base_names: HashSet<&str> = HashSet::new();
        if let Some(ref bext) = base_ext {
            for s in &bext.symbols {
                if s.kind == SymbolKind::File {
                    continue;
                }
                if !s.name.is_empty() {
                    base_names.insert(s.name.as_str());
                }
                if let Some(tail) = bare_tail(&s.qualified_name) {
                    base_names.insert(tail);
                }
            }
        }
        for s in &ext.symbols {
            if s.kind == SymbolKind::File {
                continue;
            }
            if !s.name.is_empty() && !base_names.contains(s.name.as_str()) {
                newly_added_names.insert(s.name.clone());
            }
            if let Some(tail) = bare_tail(&s.qualified_name) {
                if !base_names.contains(tail) {
                    newly_added_names.insert(tail.to_string());
                }
            }
        }
    }

    let mut force_full_fallback = false;
    if !newly_added_names.is_empty() {
        cancel.check()?;
        let names_vec: Vec<String> = newly_added_names.into_iter().collect();
        let ledger_limit = base_scope_paths.len().max(1024);
        if let Some(sites_by_name) =
            base.unresolved_sites_naming(generation, &names_vec, ledger_limit)?
        {
            for (sites, truncated) in sites_by_name.values() {
                if *truncated {
                    force_full_fallback = true;
                }
                for site in sites {
                    if is_unmodified_base(&site.source_file)
                        && affected_base_files.insert(site.source_file.clone())
                    {
                        pending_decode.push(site.source_file.clone());
                    }
                }
            }
        }
    }

    // Requirement 6: fall back to full merged resolution when the affected set
    // reaches half of the corpus (or when an unresolved ledger query was capped).
    if (force_full_fallback && can_full_fallback) || exceeds_threshold(affected_base_files.len()) {
        return resolve_full_merged_edges(root, base_index, overlay, base, generation, cancel);
    }

    // Requirement 1 (transitive re-export chains) + Requirement 4: decode stored
    // extractions ONLY for affected base files, expanding transitively through
    // re-exporting base barrels.
    let mut affected_extractions: BTreeMap<String, Extraction> = BTreeMap::new();
    while !pending_decode.is_empty() {
        if exceeds_threshold(affected_base_files.len()) {
            return resolve_full_merged_edges(root, base_index, overlay, base, generation, cancel);
        }
        let wave = std::mem::take(&mut pending_decode);
        for path in wave {
            cancel.check()?;
            #[cfg(test)]
            STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow_mut().push(path.clone()));
            let Some(ext) = base.latest_extraction_for_path(&path)? else {
                continue;
            };
            if extraction_has_reexports(&ext) {
                if let Some(importers) = importers_of.get(path.as_str()) {
                    for &importer in importers {
                        if is_unmodified_base(importer)
                            && affected_base_files.insert(importer.to_string())
                        {
                            pending_decode.push(importer.to_string());
                        }
                    }
                }
            }
            affected_extractions.insert(path, ext);
        }
    }

    let mut merged: Vec<StoredEdge> = Vec::with_capacity(base_index.len() + 64);
    let mut seen: HashSet<(String, String, String, String, String)> = HashSet::new();
    let key_of = |edge: &StoredEdge| {
        (
            edge.source_file.clone(),
            edge.target_file.clone(),
            edge.source_symbol.clone(),
            edge.target_symbol.clone(),
            edge.edge_kind.clone(),
        )
    };

    // Precompute delta declaration tables once in O(delta_symbols) so the base
    // edge pass below can suppress base edges shadowed by delta collisions in
    // O(1) per edge (zero allocations on the common `SameFile`/`Contains` path).
    let mut delta_bare_names_by_family: HashMap<LangFamily, HashSet<&str>> = HashMap::new();
    let mut delta_go_dir_any_methods: HashSet<(&str, &str)> = HashSet::new();
    let mut delta_go_dir_non_test_methods: HashSet<(&str, &str)> = HashSet::new();
    let mut delta_go_dir_any_pkg_syms: HashSet<(&str, &str)> = HashSet::new();
    let mut delta_go_dir_non_test_pkg_syms: HashSet<(&str, &str)> = HashSet::new();
    for (delta_path, ext) in &overlay.added_extractions {
        let fam = LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(
            delta_path,
        )));
        if fam.admits(fam) {
            let names = delta_bare_names_by_family.entry(fam).or_default();
            for s in &ext.symbols {
                names.insert(s.name.as_str());
                if let Some(tail) = bare_tail(&s.qualified_name) {
                    names.insert(tail);
                }
            }
        }
        if fam == LangFamily::Go {
            let dir = parent_dir_str(delta_path);
            let is_test = delta_path.ends_with("_test.go");
            for s in &ext.symbols {
                let qtail = qual_tail(&s.qualified_name);
                if qtail.contains('.') {
                    delta_go_dir_any_methods.insert((dir, qtail));
                    if !is_test {
                        delta_go_dir_non_test_methods.insert((dir, qtail));
                    }
                } else if !qtail.is_empty() {
                    delta_go_dir_any_pkg_syms.insert((dir, qtail));
                    if !is_test {
                        delta_go_dir_non_test_pkg_syms.insert((dir, qtail));
                    }
                }
            }
        }
    }

    for id in 0..base_index.len() as u32 {
        cancel.check_every(id as usize)?;
        let src_file = base_index.source_file(id);
        let dst_file = base_index.target_file(id);
        let src_p = Path::new(src_file);
        let dst_p = Path::new(dst_file);
        if overlay.is_file_tombstoned(src_p)
            || overlay.modified_files.contains_key(src_p)
            || affected_base_files.contains(src_file)
            || overlay.is_file_tombstoned(dst_p)
            || overlay.is_symbol_tombstoned(base_index.source_symbol(id))
            || overlay.is_symbol_tombstoned(base_index.target_symbol(id))
        {
            continue;
        }
        // Every surviving base edge has `dst_file` outside `overlay.modified_files`,
        // so every file in `overlay.added_extractions` is strictly another file.
        match base_index.resolution_label(id) {
            Some("UniqueGlobal") if !delta_bare_names_by_family.is_empty() => {
                let dst_fam =
                    LangFamily::from_lang(devmap_extract::languages::detect_language(dst_p));
                if let Some(names) = delta_bare_names_by_family.get(&dst_fam) {
                    if bare_tail(base_index.target_symbol(id))
                        .is_some_and(|bare| names.contains(bare))
                    {
                        continue;
                    }
                }
            }
            Some("ReceiverType")
                if !delta_go_dir_any_methods.is_empty()
                    && src_file.ends_with(".go")
                    && dst_file.ends_with(".go") =>
            {
                let dir = parent_dir_str(dst_file);
                if parent_dir_str(src_file) == dir {
                    let target_qtail = qual_tail(base_index.target_symbol(id));
                    let shadowed = if src_file.ends_with("_test.go") {
                        delta_go_dir_any_methods.contains(&(dir, target_qtail))
                    } else {
                        delta_go_dir_non_test_methods.contains(&(dir, target_qtail))
                    };
                    if shadowed {
                        continue;
                    }
                }
            }
            Some("SamePackage")
                if !delta_go_dir_any_pkg_syms.is_empty()
                    && src_file.ends_with(".go")
                    && dst_file.ends_with(".go") =>
            {
                let dir = parent_dir_str(dst_file);
                if parent_dir_str(src_file) == dir {
                    if let Some(target_bare) = bare_tail(base_index.target_symbol(id)) {
                        let shadowed = if src_file.ends_with("_test.go") {
                            delta_go_dir_any_pkg_syms.contains(&(dir, target_bare))
                        } else {
                            delta_go_dir_non_test_pkg_syms.contains(&(dir, target_bare))
                        };
                        if shadowed {
                            continue;
                        }
                    }
                }
            }
            _ => {}
        }
        let edge = base_index.stored_edge(id);
        seen.insert(key_of(&edge));
        merged.push(edge);
    }

    let mut lookups = BTreeMap::new();
    let mut neighborhood_targets: Vec<(&str, &Extraction)> =
        Vec::with_capacity(dirty_keys.len() + affected_extractions.len());
    for rel_path in &dirty_keys {
        if let Some(ext) = overlay.added_extractions.get(*rel_path) {
            neighborhood_targets.push((rel_path.as_str(), ext));
        }
    }
    for (rel_path, ext) in &affected_extractions {
        neighborhood_targets.push((rel_path.as_str(), ext));
    }
    let go_modules = if neighborhood_targets
        .iter()
        .any(|(path, _)| path.ends_with(".go"))
    {
        live_go_modules(root, &live_files)
    } else {
        Vec::new()
    };
    let mut go_imports = GoLaneImports::new(go_modules);
    let neighborhood = resolve_neighborhood_edges(
        &neighborhood_targets,
        overlay,
        &affected_extractions,
        base,
        &live_files,
        &mut lookups,
        neighborhood_cap,
        &go_imports.modules,
        cancel,
    )?;
    for rel_path in dirty_keys {
        cancel.check()?;
        let Some(ext) = overlay.added_extractions.get(rel_path) else {
            continue;
        };
        for edge in resolve_delta_stored_edges_with_affected(
            rel_path,
            ext,
            overlay,
            &affected_extractions,
            base,
            &live_files,
            &base_scope_paths,
            &mut lookups,
            &mut go_imports,
            &neighborhood,
            cancel,
        )? {
            if seen.insert(key_of(&edge)) {
                merged.push(edge);
            }
        }
    }
    for (rel_path, ext) in &affected_extractions {
        cancel.check()?;
        for edge in resolve_delta_stored_edges_with_affected(
            rel_path,
            ext,
            overlay,
            &affected_extractions,
            base,
            &live_files,
            &base_scope_paths,
            &mut lookups,
            &mut go_imports,
            &neighborhood,
            cancel,
        )? {
            if seen.insert(key_of(&edge)) {
                merged.push(edge);
            }
        }
    }

    // Base edges carry the label the store recorded and lane edges the tier
    // the resolver just gave them, so the merged index reads those back rather
    // than reconstructing every tier from file equality: a lane must not report
    // an import-scoped edge as a guessed `UniqueGlobal`.
    Ok(GenerationEdges::build_with_stored_evidence(
        Arc::new(merged),
        base_index.analysis().cloned(),
    )?
    .with_generation(generation))
}

fn delta_edges_to_overlay(edges: &[DeltaEdgeRecord]) -> Vec<OverlayEdge> {
    edges
        .iter()
        .map(|edge| OverlayEdge {
            source: edge.source_symbol.clone(),
            target: edge.target_symbol.clone(),
            kind: edge.edge_kind.clone(),
            confidence: edge.confidence,
        })
        .collect()
}

fn build_overlay_from_delta(
    worktree_id: &str,
    generation_id: u32,
    base: &Store,
    delta: Option<&DeltaStore>,
) -> Result<(WorktreeOverlay, Option<String>)> {
    let snap = match delta {
        Some(delta) => delta.load_snapshot()?,
        None => Default::default(),
    };
    let extraction_schema_version = snap.extraction_schema_version.clone();
    let mut overlay = WorktreeOverlay::new(worktree_id.to_string(), u64::from(generation_id));
    overlay.dirty_nodes = RoaringBitmap::new();

    let delta_paths: Vec<String> = snap.files.iter().map(|f| f.path.clone()).collect();
    let base_symbols_by_path = base.latest_qualified_names_for_paths(&delta_paths)?;

    for (idx, file_rec) in snap.files.into_iter().enumerate() {
        let dirty_id = u32::try_from(idx).unwrap_or(u32::MAX);
        let base_symbols = base_symbols_by_path.get(&file_rec.path);

        if file_rec.tombstoned {
            overlay.patch_tombstoned_file(&file_rec.path, file_rec.content_hash, base_symbols);
            overlay.dirty_nodes.insert(dirty_id);
        } else if let Some(ext) = file_rec.extraction {
            overlay.patch_upserted_file(
                &file_rec.path,
                file_rec.content_hash,
                ext,
                base_symbols,
                Vec::new(),
            );
            overlay.dirty_nodes.insert(dirty_id);
        } else {
            overlay.record_modified_file(&file_rec.path, &file_rec.content_hash, Some(dirty_id));
        }
    }

    for edge in snap.edges {
        overlay.append_snapshot_edge(
            &edge.path,
            OverlayEdge {
                source: edge.source_symbol,
                target: edge.target_symbol,
                kind: edge.edge_kind,
                confidence: edge.confidence,
            },
        );
    }

    Ok((overlay, extraction_schema_version))
}

fn extract_delta_edges(rel_path: &str, extraction: &Extraction) -> Vec<DeltaEdgeRecord> {
    let mut edges = Vec::new();
    let mut seen = BTreeSet::new();
    for call in &extraction.calls {
        let src = call
            .caller_symbol
            .clone()
            .unwrap_or_else(|| rel_path.to_string());
        let dst = match &call.receiver_expr {
            Some(recv) if !recv.is_empty() => format!("{recv}.{}", call.callee_name),
            _ => call.callee_name.clone(),
        };
        if seen.insert((src.clone(), dst.clone(), "Calls")) {
            edges.push(DeltaEdgeRecord {
                path: rel_path.to_string(),
                source_symbol: src,
                target_symbol: dst,
                edge_kind: "Calls".to_string(),
                confidence: 85,
            });
        }
    }
    for imp in &extraction.imports {
        if !imp.module_specifier.is_empty()
            && seen.insert((
                rel_path.to_string(),
                imp.module_specifier.clone(),
                "Imports",
            ))
        {
            edges.push(DeltaEdgeRecord {
                path: rel_path.to_string(),
                source_symbol: rel_path.to_string(),
                target_symbol: imp.module_specifier.clone(),
                edge_kind: "Imports".to_string(),
                confidence: 95,
            });
        }
    }
    edges
}

fn normalize_rel_path(rel_path: &str) -> Result<String> {
    if rel_path.contains('\0') {
        bail!("overlay path must not contain NUL bytes: {rel_path:?}");
    }
    let replaced = rel_path.trim().replace('\\', "/");
    let bytes = replaced.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("overlay path must be repository-relative (no drive prefix): {rel_path:?}");
    }
    if replaced.is_empty() || replaced.starts_with('/') {
        bail!("overlay path must be non-empty and repository-relative: {rel_path:?}");
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in Path::new(&replaced).components() {
        match comp {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                bail!("overlay path must be repository-relative: {rel_path:?}");
            }
            std::path::Component::ParentDir => {
                bail!("overlay path must not traverse '..': {rel_path:?}");
            }
            std::path::Component::CurDir => {}
            std::path::Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    anyhow::anyhow!("overlay path must be valid UTF-8: {rel_path:?}")
                })?;
                if !s.is_empty() {
                    parts.push(s);
                }
            }
        }
    }
    if parts.is_empty() {
        bail!("overlay path must be non-empty and repository-relative: {rel_path:?}");
    }
    Ok(parts.join("/"))
}

/// Paths that differ from the base: `git status` plus `base_head..HEAD`.
/// Every git failure is an `Err`; an empty set only ever means "clean".
#[cfg(feature = "parse")]
fn git_changed_paths_against_head(worktree_root: &Path, base: &Store) -> Result<BTreeSet<String>> {
    git_changed_paths_within(worktree_root, base, GIT_BOUNDS.deadline)
}

fn git_changed_paths_within(
    worktree_root: &Path,
    base: &Store,
    deadline: std::time::Duration,
) -> Result<BTreeSet<String>> {
    let mut paths = git_status_paths_within(worktree_root, deadline)?;
    let base_head = base.latest_generation_head_sha()?.ok_or_else(|| {
        anyhow::anyhow!("base snapshot records no head_sha; re-run `devmap seed --stacked`")
    })?;
    if !is_commit_sha(&base_head) {
        bail!(
            "base snapshot head_sha {base_head:?} is not a commit; re-run `devmap seed --stacked`"
        );
    }
    let diff = run_git_within(
        worktree_root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &base_head,
            "HEAD",
        ],
        deadline,
    )?;
    if !diff.is_empty() && diff.last() != Some(&0) {
        bail!(
            "git diff in {} returned output that is not NUL-terminated: {:?}",
            worktree_root.display(),
            String::from_utf8_lossy(&diff[..diff.len().min(80)])
        );
    }
    for raw in diff.split(|&b| b == 0) {
        if !raw.is_empty() {
            paths.insert(status_path(worktree_root, raw)?);
        }
    }
    Ok(paths)
}

/// Longest `open_if_leased_for_sync` waits for the writer lock to retire a stale lease.
/// A build that holds it for minutes must not stall a hook, and the answer
/// does not depend on it.
const STALE_LEASE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// Retire a lease that a store has outlived. Under the writer lock, because a
/// materialize that is still placing the store holds it and owns the lease
/// until it finishes; the store is re-checked once the lock is held. `false`
/// when the store is gone by then (the lease is live again, nothing retired).
fn retire_stale_lease(worktree_root: &Path) -> Result<bool> {
    let target_db = store_path(worktree_root);
    // Retirement deletes the delta, and every write to the delta holds this
    // lock. The order is delta, then store, then bases.
    let _delta = lock_delta_writer_at(worktree_root, STALE_LEASE_LOCK_WAIT).with_context(|| {
        format!(
            "{} has a store and a stale stack lease, but the delta writer lock on {} is held; \
             wait for that sync to finish and run `devmap seed --sync-delta` again",
            worktree_root.display(),
            stack_delta_path(worktree_root).display()
        )
    })?;
    let _writer = lock_store_writer_at(&target_db, STALE_LEASE_LOCK_WAIT).with_context(|| {
        format!(
            "{} has a store and a stale stack lease, but the writer lock on {} is held; \
             wait for that process to finish and run `devmap seed --sync-delta` again",
            worktree_root.display(),
            target_db.display()
        )
    })?;
    if !target_db.is_file() {
        return Ok(false);
    }
    retire_stack(worktree_root).with_context(|| {
        format!(
            "{} has a store and a stale stack lease that could not be retired",
            worktree_root.display()
        )
    })?;
    Ok(true)
}

/// A cached base blob was refused and another is being put in its place: the
/// disk or something on it damaged it, which someone should hear of. On stderr,
/// never stdout, where a protocol may run.
fn note_replaced_base(why: &anyhow::Error) {
    let notice = format!("replacing a cached base blob that was refused: {why:#}");
    eprintln!("devmap: {notice}");
    #[cfg(test)]
    REPLACED_BASES.with(|said| said.borrow_mut().push(notice));
}

/// A materialize placed `target_db` but `retired` failed. The lane is still
/// consistent, a store beside a stale lease that the next
/// `open_if_leased_for_sync` retires, so this is reported and not returned.
fn note_unretired_stack(target_db: &Path, retired: Result<()>) {
    if let Err(err) = retired {
        eprintln!(
            "devmap: materialized {} but could not retire the stack lease: {err:#}",
            target_db.display()
        );
    }
}

/// Remove a lane's lease, registry entry, any legacy Format-2 private base, and delta.
/// The lease goes first, so an interruption never leaves a lease naming a base that is gone.
fn retire_stack(worktree_root: &Path) -> Result<()> {
    remove_lease_and_base(&stack_lease_path(worktree_root), &stack_dir(worktree_root))?;
    unregister_worktree_lease_best_effort(worktree_root);
    discard_staged(&stack_delta_path(worktree_root));
    Ok(())
}

fn unregister_worktree_lease_best_effort(worktree_root: &Path) {
    let wt_canon = worktree_root
        .canonicalize()
        .unwrap_or_else(|_| worktree_root.to_path_buf());
    if let Some(common_git_dir) = registered_common_git_dir(&wt_canon) {
        let _ = fs::remove_file(lease_registry_path(&common_git_dir, &wt_canon));
    }
}

/// Remove a lane's lease, then its private base; already gone is fine. The lease
/// goes first, so an interruption never leaves a lease naming a base that is gone.
fn remove_lease_and_base(lease_path: &Path, stack: &Path) -> Result<()> {
    let tolerate = |removed: std::io::Result<()>, path: &Path| match removed {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    };
    tolerate(fs::remove_file(lease_path), lease_path)?;
    tolerate(fs::remove_dir_all(stack), stack)
}

#[cfg(test)]
thread_local! {
    /// Bytes this thread hashed (while holding the bases lock, without it).
    static HASHED_BYTES: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    /// Run once by this thread's next hash, after the bytes are read.
    static AFTER_READ_FOR_HASH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// The cached base blobs this thread said it was replacing.
    static REPLACED_BASES: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Streaming sha256 of an open file, 64 KiB at a time, from offset 0.
fn sha256_of_open_file(file: &File) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut offset = 0u64;
    loop {
        let n = read_file_at(file, &mut buf, offset).context("cannot read a file for sha256")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        offset += n as u64;
    }
    #[cfg(test)]
    HASHED_BYTES.with(|hashed| {
        let (locked, free) = hashed.get();
        let under_lock = HELD_LOCK_RANKS.with(|held| held.borrow().contains(&LockRank::Bases));
        hashed.set(if under_lock {
            (locked + offset, free)
        } else {
            (locked, free + offset)
        });
    });
    #[cfg(test)]
    if let Some(hook) = AFTER_READ_FOR_HASH.with(std::cell::RefCell::take) {
        hook();
    }
    Ok(crate::digest::hex(&hasher.finalize()))
}

/// The CSR sidecar's content against what the lease admitted, read through the
/// descriptor the store holds.
fn verify_csr_content(file: &File, record: &FileRecord) -> Result<()> {
    let actual = sha256_of_open_file(file)?;
    if actual != record.sha256 {
        bail!(
            "the lane's CSR sidecar fails its sha256 check: the lease admitted {} but it hashes to {actual}",
            record.sha256
        );
    }
    Ok(())
}

/// Streaming sha256 of a file, 64 KiB at a time.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let file = fs::File::open(path)
        .with_context(|| format!("cannot open {} for sha256", path.display()))?;
    sha256_of_open_file(&file).with_context(|| format!("while hashing {}", path.display()))
}

fn sha256_str_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::digest::hex(&Sha256::digest(text.as_bytes()))
}

const MAX_CONFLICT_DELTA_FILES: usize = 10_000;
#[cfg(feature = "parse")]
const MAX_CONFLICT_DELTA_FILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictDeltaKind {
    Added,
    Modified,
    Deleted,
}

fn parse_nul_name_status(stdout: &[u8]) -> Vec<(String, ConflictDeltaKind)> {
    let mut out = Vec::new();
    let mut iter = stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(status_raw) = iter.next() {
        let Ok(status) = std::str::from_utf8(status_raw) else {
            continue;
        };
        let code = status.as_bytes().first().copied().unwrap_or(b'M');
        if code == b'R' || code == b'C' {
            let Some(old_raw) = iter.next() else { break };
            let Some(new_raw) = iter.next() else { break };
            if code == b'R' {
                if let Ok(old_path) = std::str::from_utf8(old_raw) {
                    out.push((old_path.to_string(), ConflictDeltaKind::Deleted));
                }
            }
            if let Ok(new_path) = std::str::from_utf8(new_raw) {
                out.push((new_path.to_string(), ConflictDeltaKind::Added));
            }
        } else {
            let Some(path_raw) = iter.next() else { break };
            if let Ok(path) = std::str::from_utf8(path_raw) {
                let kind = match code {
                    b'A' => ConflictDeltaKind::Added,
                    b'D' => ConflictDeltaKind::Deleted,
                    _ => ConflictDeltaKind::Modified,
                };
                out.push((path.to_string(), kind));
            }
        }
    }
    out
}

#[cfg(feature = "parse")]
fn read_target_file_text(
    git_dir: &Path,
    is_worktree: bool,
    target: &str,
    rel_path: &str,
) -> Option<String> {
    let bytes = if is_worktree {
        let full_path = git_dir.join(rel_path);
        let meta = fs::metadata(&full_path).ok()?;
        if !meta.is_file() || meta.len() > MAX_CONFLICT_DELTA_FILE_BYTES as u64 {
            return None;
        }
        fs::read(&full_path).ok()?
    } else {
        let spec = format!("{target}:{rel_path}");
        let out = run_git_checked(git_dir, &["show", &spec]).ok()?;
        if out.len() > MAX_CONFLICT_DELTA_FILE_BYTES {
            return None;
        }
        out
    };
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(feature = "parse")]
fn extract_target_delta_for_added(
    rel_path: &str,
    target_source: &str,
    delta: &mut crate::overlay::TargetConflictDelta,
) {
    let extraction = devmap_extract::extract_file(rel_path, target_source);
    for sym in &extraction.symbols {
        if sym.kind == devmap_extract::model::SymbolKind::File {
            continue;
        }
        let qualified_name = if sym.qualified_name.is_empty() {
            sym.name.clone()
        } else {
            sym.qualified_name.clone()
        };
        if !qualified_name.is_empty() {
            delta
                .delta_symbols
                .insert(crate::overlay::SemanticSymbolRef {
                    file_path: rel_path.to_string(),
                    qualified_name,
                });
        }
    }
    for edge in extract_delta_edges(rel_path, &extraction) {
        if edge.edge_kind == "Calls" {
            delta
                .delta_call_edges
                .push(crate::overlay::ConflictDeltaCallEdge {
                    caller_file: rel_path.to_string(),
                    caller_symbol: edge.source_symbol,
                    callee_target: edge.target_symbol,
                });
        }
    }
}

#[cfg(feature = "parse")]
fn extract_target_delta_from_extractions(
    rel_path: &str,
    base_ext: &Extraction,
    target_ext: &Extraction,
    delta: &mut crate::overlay::TargetConflictDelta,
) {
    let base_syms: HashSet<String> = base_ext
        .symbols
        .iter()
        .filter(|s| s.kind != devmap_extract::model::SymbolKind::File)
        .map(|s| {
            if s.qualified_name.is_empty() {
                s.name.clone()
            } else {
                s.qualified_name.clone()
            }
        })
        .collect();
    for sym in &target_ext.symbols {
        if sym.kind == devmap_extract::model::SymbolKind::File {
            continue;
        }
        let qualified_name = if sym.qualified_name.is_empty() {
            sym.name.clone()
        } else {
            sym.qualified_name.clone()
        };
        if !qualified_name.is_empty() && !base_syms.contains(&qualified_name) {
            delta
                .delta_symbols
                .insert(crate::overlay::SemanticSymbolRef {
                    file_path: rel_path.to_string(),
                    qualified_name,
                });
        }
    }

    let base_calls: BTreeSet<(String, String)> = extract_delta_edges(rel_path, base_ext)
        .into_iter()
        .filter(|e| e.edge_kind == "Calls")
        .map(|e| (e.source_symbol, e.target_symbol))
        .collect();
    for edge in extract_delta_edges(rel_path, target_ext) {
        if edge.edge_kind == "Calls"
            && !base_calls.contains(&(edge.source_symbol.clone(), edge.target_symbol.clone()))
        {
            delta
                .delta_call_edges
                .push(crate::overlay::ConflictDeltaCallEdge {
                    caller_file: rel_path.to_string(),
                    caller_symbol: edge.source_symbol,
                    callee_target: edge.target_symbol,
                });
        }
    }
}

fn candidate_names_for_stored_symbol(rel_path: &str, row: &StoredSymbol) -> Vec<String> {
    let mut names = Vec::with_capacity(3);
    if !row.qualified_name.is_empty() {
        names.push(row.qualified_name.clone());
    }
    if row.name != row.qualified_name && !row.name.is_empty() {
        names.push(row.name.clone());
    }
    let prefix = format!("{rel_path}::");
    let scoped = if row.name.starts_with(&prefix) {
        row.name.clone()
    } else {
        format!("{rel_path}::{}", row.name)
    };
    if !names.contains(&scoped) {
        names.push(scoped);
    }
    names
}

fn insert_file_wide_nodes(
    lookup: &crate::overlay::CsrDigestLookup,
    rel_path: &str,
    rows: &[StoredSymbol],
    dirty: &mut RoaringBitmap,
    declaration_changed: &mut RoaringBitmap,
    node_symbols: &mut HashMap<u32, crate::overlay::SemanticSymbolRef>,
) {
    let mut all_names = Vec::with_capacity(rows.len() * 3);
    for row in rows {
        if row.kind.eq_ignore_ascii_case("file") {
            continue;
        }
        let candidates = candidate_names_for_stored_symbol(rel_path, row);
        let sym_ref = crate::overlay::SemanticSymbolRef {
            file_path: rel_path.to_string(),
            qualified_name: if row.qualified_name.is_empty() {
                row.name.clone()
            } else {
                row.qualified_name.clone()
            },
        };
        for nid in lookup.matching_nodes(rel_path, &candidates) {
            node_symbols.entry(nid).or_insert_with(|| sym_ref.clone());
        }
        all_names.extend(candidates);
    }
    for nid in lookup.matching_nodes_file_wide(rel_path, &all_names) {
        dirty.insert(nid);
        declaration_changed.insert(nid);
        node_symbols
            .entry(nid)
            .or_insert_with(|| crate::overlay::SemanticSymbolRef {
                file_path: rel_path.to_string(),
                qualified_name: rel_path.to_string(),
            });
    }
}

pub(crate) struct TargetDirtyCollection {
    pub(crate) commit_sha: Option<String>,
    pub(crate) worktree_path: Option<PathBuf>,
    pub(crate) merge_base_sha: String,
    pub(crate) dirty: RoaringBitmap,
    pub(crate) declaration_changed: RoaringBitmap,
    pub(crate) node_symbols: HashMap<u32, crate::overlay::SemanticSymbolRef>,
    pub(crate) delta: crate::overlay::TargetConflictDelta,
    pub(crate) touched_files: std::collections::BTreeSet<String>,
    pub(crate) truncated: bool,
}

/// The nodes of the base graph `target` dirties relative to its merge base
/// with `base_ref`, and the symbols and edges it adds.
///
/// Runs up to four git processes per changed file, for as many as
/// [`MAX_CONFLICT_DELTA_FILES`] files. `cancel` is checked before the
/// merge-base and file-listing calls, at the top of every per-file iteration
/// and before the per-file diff, so a caller that stopped waiting stops the
/// loop at the next file instead of leaving it to spawn git to the end.
/// Classification of a conflict or merge-queue target anchored to `repo_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedConflictTarget {
    /// Canonical root of the repository's main checkout or a registered linked
    /// worktree sharing `repo_root`'s common Git directory.
    Worktree(PathBuf),
    /// A Git revision expression (branch, tag, or commit SHA) to be resolved
    /// strictly inside `repo_root`.
    Revision,
}

/// Resolves `candidate` (absolute, or relative to `repo_root`) when it names
/// the repository's main checkout or a bidirectionally registered linked
/// worktree sharing `repo_root`'s common Git directory.
///
/// Bare repositories, subdirectories inside a worktree, symlinked `.git`
/// entries, sibling repositories, and forged `.git` pointers return `None`.
pub fn resolve_registered_worktree(repo_root: &Path, candidate: &str) -> Option<PathBuf> {
    if candidate.is_empty()
        || candidate.starts_with('~')
        || candidate.chars().any(char::is_control)
        || candidate.contains('$')
        || candidate.contains('`')
    {
        return None;
    }
    let raw_target = if Path::new(candidate).is_absolute() {
        PathBuf::from(candidate)
    } else {
        repo_root.join(candidate)
    };
    let canon_target = raw_target.canonicalize().ok()?;
    let dotgit_meta = fs::symlink_metadata(canon_target.join(".git")).ok()?;
    if dotgit_meta.file_type().is_symlink() || (!dotgit_meta.is_dir() && !dotgit_meta.is_file()) {
        return None;
    }
    let canon_repo = repo_root.canonicalize().ok()?;
    if !same_registered_repo(&canon_repo, &canon_target) {
        return None;
    }
    Some(canon_target)
}

fn is_unconfined_target_path(repo_root: &Path, trimmed: &str) -> bool {
    let raw = Path::new(trimmed);
    if raw.is_absolute()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
        || trimmed.starts_with('~')
        || trimmed.contains("..")
        || trimmed.contains('\\')
    {
        return true;
    }
    let joined = repo_root.join(trimmed);
    if let Ok(meta) = fs::symlink_metadata(&joined) {
        if meta.file_type().is_symlink() {
            return true;
        }
        if meta.is_dir() && fs::symlink_metadata(joined.join(".git")).is_ok() {
            return true;
        }
    }
    if let Ok(meta) = fs::symlink_metadata(raw) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            let inside_repo = repo_root
                .canonicalize()
                .ok()
                .zip(raw.canonicalize().ok())
                .is_some_and(|(canon_repo, canon_raw)| canon_raw.starts_with(&canon_repo));
            if !inside_repo || meta.file_type().is_symlink() {
                return true;
            }
        }
    }
    false
}

/// Validates and classifies a conflict or merge-queue target against `repo_root`.
///
/// Returns `Ok(ResolvedConflictTarget::Worktree(canon))` only when `target`
/// resolves to `repo_root` or a registered linked worktree of the same
/// repository. Rejects unconfined directories, sibling repositories, parent
/// directories, external symlinks, symlinked `.git` entries, and forged `.git`
/// files with [`crate::PathOutsideRepoRoot`] before any Git subprocess runs.
pub fn resolve_conflict_target(
    repo_root: &Path,
    target: &str,
) -> std::result::Result<ResolvedConflictTarget, crate::PathOutsideRepoRoot> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(crate::PathOutsideRepoRoot {
            requested: target.to_string(),
            reason: "is not a valid repository worktree or Git revision".to_string(),
        });
    }
    if let Some(canon_worktree) = resolve_registered_worktree(repo_root, trimmed) {
        return Ok(ResolvedConflictTarget::Worktree(canon_worktree));
    }
    if is_unconfined_target_path(repo_root, trimmed) {
        return Err(crate::PathOutsideRepoRoot {
            requested: target.to_string(),
            reason: "is outside the repository's registered worktrees".to_string(),
        });
    }
    Ok(ResolvedConflictTarget::Revision)
}

pub(crate) fn collect_target_dirty_nodes(
    repo_root: &Path,
    store: &Store,
    lookup: &crate::overlay::CsrDigestLookup,
    base_ref: &str,
    target: &str,
    cancel: &crate::cancel::Cancel,
) -> Result<TargetDirtyCollection> {
    let resolved_target = resolve_conflict_target(repo_root, target).map_err(anyhow::Error::new)?;
    let (is_worktree, worktree_path) = match resolved_target {
        ResolvedConflictTarget::Worktree(canon) => (true, Some(canon)),
        ResolvedConflictTarget::Revision => (false, None),
    };
    let git_dir = worktree_path.as_deref().unwrap_or(repo_root);

    cancel.check()?;

    let (commit_sha, merge_base_sha) = if is_worktree {
        let mb_bytes =
            run_git_checked(git_dir, &["merge-base", base_ref, "HEAD"]).with_context(|| {
                format!(
                    "failed to compute merge-base between {base_ref} and worktree HEAD at {target}"
                )
            })?;
        let mb = String::from_utf8(mb_bytes)
            .context("git merge-base returned non-UTF-8 output")?
            .trim()
            .to_string();
        (None, mb)
    } else {
        // Verify branch/rev exists before computing merge-base.
        let verify_spec = format!("{target}^{{commit}}");
        let sha_bytes = run_git_checked(repo_root, &["rev-parse", "--verify", &verify_spec])
            .with_context(|| format!("target revision or worktree not found: {target}"))?;
        let resolved_sha = String::from_utf8(sha_bytes)
            .context("git rev-parse returned non-UTF-8 output")?
            .trim()
            .to_string();
        let mb_bytes =
            run_git_checked(repo_root, &["merge-base", base_ref, target]).with_context(|| {
                format!("failed to compute merge-base between {base_ref} and {target}")
            })?;
        let mb = String::from_utf8(mb_bytes)
            .context("git merge-base returned non-UTF-8 output")?
            .trim()
            .to_string();
        (Some(resolved_sha), mb)
    };

    let mut delta_map: HashMap<String, ConflictDeltaKind> = HashMap::new();
    cancel.check()?;
    if is_worktree {
        let diff_out = run_git_checked(
            git_dir,
            &["diff", "--name-status", "-z", &merge_base_sha, "--"],
        )?;
        for (p, k) in parse_nul_name_status(&diff_out) {
            delta_map.insert(p, k);
        }
        if let Ok(untracked) = run_git_checked(
            git_dir,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        ) {
            for raw in untracked.split(|&b| b == 0).filter(|s| !s.is_empty()) {
                if let Ok(p) = std::str::from_utf8(raw) {
                    delta_map.insert(p.to_string(), ConflictDeltaKind::Added);
                }
            }
        }
    } else {
        let diff_out = run_git_checked(
            repo_root,
            &["diff", "--name-status", "-z", &merge_base_sha, target, "--"],
        )?;
        for (p, k) in parse_nul_name_status(&diff_out) {
            delta_map.insert(p, k);
        }
    }

    delta_map.retain(|path, _| {
        !devmap_extract::paths::STATE_DIR_NAMES
            .iter()
            .any(|dir| path == *dir || path.starts_with(&format!("{dir}/")))
            && path != ".gitpulse"
            && !path.starts_with(".gitpulse/")
    });

    let mut deltas: Vec<(String, ConflictDeltaKind)> = delta_map.into_iter().collect();
    deltas.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = deltas.len() > MAX_CONFLICT_DELTA_FILES;
    if truncated {
        deltas.truncate(MAX_CONFLICT_DELTA_FILES);
    }

    let mut dirty = RoaringBitmap::new();
    let mut declaration_changed = RoaringBitmap::new();
    let mut node_symbols: HashMap<u32, crate::overlay::SemanticSymbolRef> = HashMap::new();
    let mut delta = crate::overlay::TargetConflictDelta::default();
    let touched_files: std::collections::BTreeSet<String> =
        deltas.iter().map(|(p, _)| p.clone()).collect();

    for (rel_path, kind) in deltas {
        // Several git processes per file: a caller that stopped waiting stops
        // the loop before the next one starts.
        cancel.check()?;
        if kind == ConflictDeltaKind::Added {
            delta.added_files.insert(rel_path.clone());
            #[cfg(feature = "parse")]
            if let Some(target_source) =
                read_target_file_text(git_dir, is_worktree, target, &rel_path)
            {
                extract_target_delta_for_added(&rel_path, &target_source, &mut delta);
            }
            continue;
        }

        let rows = store
            .latest_symbols_for_file(&rel_path)
            .ok()
            .flatten()
            .map(|page| page.rows)
            .unwrap_or_default();
        if kind == ConflictDeltaKind::Deleted {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        }

        let spec = format!("{merge_base_sha}:{rel_path}");
        let base_blob = run_git_checked(git_dir, &["show", &spec]).ok();
        let base_identity = base_blob
            .as_deref()
            .map(devmap_extract::source_identity_bytes);
        let base_source_opt = base_blob.and_then(|bytes| {
            if bytes.contains(&0) {
                None
            } else {
                String::from_utf8(bytes).ok()
            }
        });

        #[cfg(feature = "parse")]
        let target_source_opt = read_target_file_text(git_dir, is_worktree, target, &rel_path);

        #[cfg(feature = "parse")]
        let parsed_pair: Option<(Extraction, Extraction)> =
            match (base_source_opt.as_deref(), target_source_opt.as_deref()) {
                (Some(base_source), Some(target_source)) => {
                    let base_ext = devmap_extract::extract_file(&rel_path, base_source);
                    let target_ext = devmap_extract::extract_file(&rel_path, target_source);
                    extract_target_delta_from_extractions(
                        &rel_path,
                        &base_ext,
                        &target_ext,
                        &mut delta,
                    );
                    Some((base_ext, target_ext))
                }
                (None, Some(target_source)) => {
                    extract_target_delta_for_added(&rel_path, target_source, &mut delta);
                    None
                }
                _ => None,
            };

        if rows.is_empty() {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        }

        let Some(base_source) = base_source_opt.as_deref() else {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        };

        // The spans in `rows` are byte offsets into the content the index
        // read. The hunks are measured on the merge-base text, and where that
        // is other bytes (the target branched from a commit older than the
        // indexed one, or the index was built over an uncommitted edit) the
        // stored spans name the wrong lines. The merge-base text's own
        // extraction places the symbols there; without one, the file is
        // marked whole.
        let base_is_indexed_content = rows.first().map(|row| row.content_hash) == base_identity;
        #[cfg(feature = "parse")]
        let respanned = if base_is_indexed_content {
            None
        } else {
            let on_base = parsed_pair.as_ref().and_then(|(base_ext, _)| {
                crate::overlay::respan_stored_symbols_on_base(&rows, base_ext)
            });
            let Some(on_base) = on_base else {
                insert_file_wide_nodes(
                    lookup,
                    &rel_path,
                    &rows,
                    &mut dirty,
                    &mut declaration_changed,
                    &mut node_symbols,
                );
                continue;
            };
            Some(on_base)
        };
        #[cfg(feature = "parse")]
        let span_rows = respanned
            .as_ref()
            .map_or(&rows[..], |on_base| &on_base.placed[..]);
        #[cfg(not(feature = "parse"))]
        let span_rows = {
            if !base_is_indexed_content {
                insert_file_wide_nodes(
                    lookup,
                    &rel_path,
                    &rows,
                    &mut dirty,
                    &mut declaration_changed,
                    &mut node_symbols,
                );
                continue;
            }
            &rows[..]
        };

        cancel.check()?;
        let diff_bytes = if is_worktree {
            run_git_checked(
                git_dir,
                &[
                    "diff",
                    "--unified=0",
                    "--no-color",
                    &merge_base_sha,
                    "--",
                    &rel_path,
                ],
            )
        } else {
            run_git_checked(
                repo_root,
                &[
                    "diff",
                    "--unified=0",
                    "--no-color",
                    &merge_base_sha,
                    target,
                    "--",
                    &rel_path,
                ],
            )
        };
        let Ok(diff_bytes) = diff_bytes else {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        };
        let Ok(diff_text) = std::str::from_utf8(&diff_bytes) else {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        };

        let hunks = crate::overlay::parse_old_side_ranges(diff_text);
        if hunks.is_empty() {
            continue;
        }

        // A hunk on a merge-base symbol the index has no namesake for (the
        // indexed commit renamed, moved or deleted it) has no row to land on.
        // Dropping it would report two lanes that edit the same function as
        // clean, so the file is marked whole instead.
        #[cfg(feature = "parse")]
        if let Some(on_base) = respanned.as_ref().filter(|r| !r.unplaced.is_empty()) {
            let on_unplaced = crate::overlay::resolve_hunk_touched_symbols_detailed(
                base_source,
                &on_base.unplaced,
                &hunks,
            );
            if !on_unplaced.matched.is_empty() {
                insert_file_wide_nodes(
                    lookup,
                    &rel_path,
                    &rows,
                    &mut dirty,
                    &mut declaration_changed,
                    &mut node_symbols,
                );
                continue;
            }
        }

        let hunk_res =
            crate::overlay::resolve_hunk_touched_symbols_detailed(base_source, span_rows, &hunks);
        if hunk_res.has_unparsed {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        }

        #[cfg(feature = "parse")]
        let clean_extractions = parsed_pair
            .as_ref()
            .filter(|(base_ext, target_ext)| {
                devmap_extract::is_indexable_source(&rel_path)
                    && crate::overlay::is_clean_tree_sitter_pair(base_ext, target_ext)
            })
            .zip(target_source_opt.as_deref());

        #[cfg(feature = "parse")]
        let (touched, decl_maps) = if let Some(((base_ext, target_ext), target_source)) =
            clean_extractions
        {
            if hunk_res.has_outside_span && crate::overlay::has_removed_import(base_ext, target_ext)
            {
                insert_file_wide_nodes(
                    lookup,
                    &rel_path,
                    &rows,
                    &mut dirty,
                    &mut declaration_changed,
                    &mut node_symbols,
                );
                continue;
            }
            let touched = if hunk_res.has_outside_span {
                crate::overlay::resolve_outside_span_dirty_symbols(
                    base_source,
                    target_source,
                    base_ext,
                    target_ext,
                    span_rows,
                    &hunk_res.matched,
                )
            } else {
                crate::overlay::filter_semantically_unchanged_symbols_from_extractions(
                    base_ext,
                    target_ext,
                    hunk_res.matched,
                )
            };
            let base_map = crate::overlay::index_unique_extracted_symbols(&base_ext.symbols);
            let target_map = crate::overlay::index_unique_extracted_symbols(&target_ext.symbols);
            (touched, Some((base_map, target_map)))
        } else if hunk_res.has_outside_span {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        } else {
            (hunk_res.matched, None)
        };

        #[cfg(not(feature = "parse"))]
        let touched = if hunk_res.has_outside_span {
            insert_file_wide_nodes(
                lookup,
                &rel_path,
                &rows,
                &mut dirty,
                &mut declaration_changed,
                &mut node_symbols,
            );
            continue;
        } else {
            hunk_res.matched
        };

        for row in touched {
            #[cfg(feature = "parse")]
            let is_decl_changed = match decl_maps.as_ref() {
                Some((base_map, target_map)) => {
                    crate::overlay::symbol_declaration_changed(row, base_map, target_map)
                }
                None => true,
            };
            #[cfg(not(feature = "parse"))]
            let is_decl_changed = true;

            let candidates = candidate_names_for_stored_symbol(&rel_path, row);
            let sym_ref = crate::overlay::SemanticSymbolRef {
                file_path: rel_path.clone(),
                qualified_name: if row.qualified_name.is_empty() {
                    row.name.clone()
                } else {
                    row.qualified_name.clone()
                },
            };
            for nid in lookup.matching_nodes(&rel_path, &candidates) {
                dirty.insert(nid);
                if is_decl_changed {
                    declaration_changed.insert(nid);
                }
                node_symbols.entry(nid).or_insert_with(|| sym_ref.clone());
            }
        }
    }

    Ok(TargetDirtyCollection {
        commit_sha,
        worktree_path,
        merge_base_sha,
        dirty,
        declaration_changed,
        node_symbols,
        delta,
        touched_files,
        truncated,
    })
}

/// Verifies that `store`'s latest indexed generation matches the resolved `base_sha`.
///
/// Returns `Ok(())` only when the store records a concrete commit SHA equal to `base_sha`.
/// Otherwise returns an explanatory degradation reason naming the expected base commit (and
/// the mismatched indexed commit when present) so callers fail closed instead of intersecting
/// base diff hunks against shifted symbol byte spans from another commit.
pub(crate) fn verify_store_matches_base_sha(
    store: &Store,
    base_sha: &str,
) -> std::result::Result<(), String> {
    let indexed_raw = match store.latest_generation_head_sha() {
        Ok(val) => val,
        Err(err) => {
            return Err(format!(
                "failed to read indexed commit SHA from DevMap store while verifying base commit '{base_sha}': {err}"
            ));
        }
    };
    let Some(raw) = indexed_raw else {
        return Err(format!(
            "DevMap store has no recorded indexed commit SHA; rebuild index at base commit '{base_sha}' with `devmap build`"
        ));
    };
    let indexed_sha = raw.trim();
    if indexed_sha.is_empty() || indexed_sha == "unknown" || indexed_sha == "unavailable" {
        return Err(format!(
            "DevMap store indexed commit SHA is missing or unavailable ('{indexed_sha}'); rebuild index at base commit '{base_sha}' with `devmap build`"
        ));
    }
    if indexed_sha != base_sha {
        return Err(format!(
            "DevMap store is indexed at commit '{indexed_sha}', which does not match base commit '{base_sha}'; rebuild index at '{base_sha}' with `devmap build`"
        ));
    }
    Ok(())
}

/// Cross-branch and multi-worktree semantic conflict query against the shared base CSR graph.
///
/// Each target (`target_a`, `target_b`) may be either a git branch/revision name or a
/// worktree directory path. Computes each target's merge-base with `base_ref` (or the base
/// snapshot's `head_sha`), intersects `--unified=0` diff hunks with innermost indexed symbol
/// spans, parses added and modified files on-demand into delta symbols and call edges, and
/// checks direct overlaps (including path-level add/add collisions) plus 1-hop caller/callee
/// adjacency.
///
/// Answers under a flag nobody trips. A caller that can give up builds the
/// engine itself: `StoreQueryEngine::new(store).with_cancel(cancel)
/// .semantic_conflicts(..)` stops the per-file git loop when `cancel` trips.
pub fn query_semantic_conflicts(
    repo_root: &Path,
    store: &Store,
    target_a: &str,
    target_b: &str,
    base_ref: Option<&str>,
    limit: usize,
) -> Result<crate::overlay::SemanticConflictsReport> {
    crate::engine::StoreQueryEngine::new(store)
        .semantic_conflicts(repo_root, target_a, target_b, base_ref, limit)
}

pub(crate) fn query_semantic_conflicts_inner(
    engine: &crate::engine::StoreQueryEngine<'_>,
    repo_root: &Path,
    target_a: &str,
    target_b: &str,
    base_ref: Option<&str>,
    limit: usize,
) -> Result<crate::overlay::SemanticConflictsReport> {
    let store = engine.store();
    // The engine's own flag: the IPC dispatcher builds the engine with the
    // request's `Cancel`, which the request timeout trips.
    let cancel = engine.cancel();
    cancel.check()?;
    let explicit_base = base_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let indexed_head = store
        .latest_generation_head_sha()
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());
    let current_head = run_git_checked(repo_root, &["rev-parse", "HEAD"])
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_drifted = explicit_base.is_none()
        && matches!(
            (indexed_head.as_deref(), current_head.as_deref()),
            (Some(indexed), Some(current)) if indexed != current
        );
    let candidate_base = explicit_base.or(indexed_head).or(current_head);
    let has_built_generation = store.latest_generation_id().ok().flatten().is_some();

    let apply_head_drift = |report: &mut crate::overlay::SemanticConflictsReport| {
        if head_drifted {
            report.index_state = crate::model::IndexState::Stale;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
            report.verified = false;
        }
    };

    let Some(csr_reader) = store.open_latest_csr_sidecar().ok().flatten() else {
        let mut report = crate::overlay::SemanticConflictsReport::degraded(
            target_a,
            target_b,
            candidate_base,
            "CSR graph sidecar unavailable; rebuild index with `devmap build` to enable semantic conflict detection",
        );
        if has_built_generation {
            report.index_state = crate::model::IndexState::Degraded;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
        }
        return Ok(report);
    };

    let Some(raw_base) = candidate_base else {
        let mut report = crate::overlay::SemanticConflictsReport::degraded(
            target_a,
            target_b,
            None,
            "base revision could not be resolved for semantic conflict comparison",
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };

    let verify_base_spec = format!("{raw_base}^{{commit}}");
    let Ok(resolved_base_bytes) =
        run_git_checked(repo_root, &["rev-parse", "--verify", &verify_base_spec])
    else {
        let mut report = crate::overlay::SemanticConflictsReport::degraded(
            target_a,
            target_b,
            None,
            format!(
                "base revision '{raw_base}' could not be resolved for semantic conflict comparison"
            ),
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };
    let Some(base_sha) = String::from_utf8(resolved_base_bytes)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        let mut report = crate::overlay::SemanticConflictsReport::degraded(
            target_a,
            target_b,
            None,
            format!("base revision '{raw_base}' resolved to an invalid commit SHA"),
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };

    if let Err(reason) = verify_store_matches_base_sha(store, &base_sha) {
        let mut report = crate::overlay::SemanticConflictsReport::degraded(
            target_a,
            target_b,
            Some(base_sha),
            reason,
        );
        // A built store indexed at another commit cannot answer for this base:
        // stamp it Stale with the rebuild command, like the HEAD-drift path.
        if has_built_generation {
            report.index_state = crate::model::IndexState::Stale;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
        }
        apply_head_drift(&mut report);
        return Ok(report);
    }

    let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr_reader);
    let col_a = collect_target_dirty_nodes(repo_root, store, &lookup, &base_sha, target_a, cancel)?;
    let col_b = collect_target_dirty_nodes(repo_root, store, &lookup, &base_sha, target_b, cancel)?;

    #[cfg(feature = "parse")]
    let diagnostic_note: Option<String> = None;
    #[cfg(not(feature = "parse"))]
    let diagnostic_note: Option<String> = Some(
        "devmap-query built without `parse` feature; using base CSR graph and path-level add/add conflict detection only"
            .to_string(),
    );

    let mut report = crate::overlay::compare_dirty_bitmaps_with_csr_and_deltas(
        target_a,
        target_b,
        Some(base_sha),
        Some(col_a.merge_base_sha),
        Some(col_b.merge_base_sha),
        &col_a.dirty,
        &col_a.node_symbols,
        &col_a.delta,
        &col_b.dirty,
        &col_b.node_symbols,
        &col_b.delta,
        &csr_reader,
        limit,
        col_a.truncated || col_b.truncated,
        diagnostic_note,
    );
    apply_head_drift(&mut report);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "parse")]
    use std::process::Command;
    #[cfg(unix)]
    use std::sync::Arc;

    /// `with_fake_git` replaces `PATH` for the whole process, so every test that
    /// runs real git holds a shared guard (taken in `temp_repo_dir`, kept for the
    /// life of its thread) and a fake-git run takes the exclusive one. Without
    /// this, a fake git leaked into whichever test happened to be running.
    #[cfg(feature = "parse")]
    static GIT_PATH: std::sync::RwLock<()> = std::sync::RwLock::new(());

    #[cfg(feature = "parse")]
    thread_local! {
        static GIT_PATH_SHARED: std::cell::RefCell<Vec<std::sync::RwLockReadGuard<'static, ()>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    #[cfg(feature = "parse")]
    fn hold_git_path_shared() {
        // Once per thread: a second read while a writer waits would deadlock
        // against the first.
        if GIT_PATH_SHARED.with(|held| !held.borrow().is_empty()) {
            return;
        }
        let guard = GIT_PATH.read().unwrap_or_else(|p| p.into_inner());
        GIT_PATH_SHARED.with(|held| held.borrow_mut().push(guard));
    }

    #[cfg(all(feature = "parse", unix))]
    fn release_git_path_shared() {
        GIT_PATH_SHARED.with(|held| held.borrow_mut().clear());
    }

    #[cfg(feature = "parse")]
    fn temp_repo_dir(tag: &str) -> PathBuf {
        hold_git_path_shared();
        crate::testdir::create(&format!("stacked-{tag}"))
    }

    #[cfg(feature = "parse")]
    fn run_git_ok(cwd: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(cwd)
            // Git for Windows checks a worktree out with CRLF under its default
            // autocrlf=true, which would make every lane look edited.
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(feature = "parse")]
    fn seed_indexed_git_repo(anchor: &Path) {
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(
            anchor.join("src/svc.go"),
            "package svc\n\ntype Server struct{}\n\nfunc (s *Server) Handle() int { return 1 }\nfunc Helper() int { return 2 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/routes.ts"),
            "export const API_ROUTE = '/v1/items';\nexport class Router {\n  dispatch(): string { return API_ROUTE; }\n}\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/limits.rs"),
            "pub const MAX_BATCH: usize = 64;\nmacro_rules! check_cap { ($x:expr) => { $x < MAX_BATCH }; }\npub fn within_cap(v: usize) -> bool { check_cap!(v) }\n",
        )
        .unwrap();

        run_git_ok(anchor, &["init", "-b", "main"]);
        run_git_ok(anchor, &["add", "."]);
        run_git_ok(anchor, &["commit", "-m", "initial"]);

        index_tree(anchor, &["src/svc.go", "src/routes.ts", "src/limits.rs"]);
    }

    #[cfg(feature = "parse")]
    fn git_head(cwd: &Path) -> String {
        let out = Command::new("git")
            .current_dir(cwd)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Index `rels` (the whole committed tree) as a new generation stamped with
    /// the real `HEAD`, as `devmap build` does. `save_generation` stamps
    /// `"unknown"`, which a stacked base now refuses.
    #[cfg(feature = "parse")]
    fn index_tree(anchor: &Path, rels: &[&str]) {
        index_tree_with_go_modules(anchor, rels, &[]);
    }

    #[cfg(feature = "parse")]
    fn index_tree_with_go_modules(
        anchor: &Path,
        rels: &[&str],
        go_modules: &[devmap_extract::GoModule],
    ) {
        index_tree_as(anchor, rels, go_modules, None);
    }

    /// [`index_tree_with_go_modules`] with the walk's refused-file count as
    /// `devmap build` records it; `None` leaves discovery unmeasured.
    #[cfg(feature = "parse")]
    fn index_tree_as(
        anchor: &Path,
        rels: &[&str],
        go_modules: &[devmap_extract::GoModule],
        refused: Option<usize>,
    ) {
        let db_path = store_path(anchor);
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = Store::open(&db_path).unwrap();
        let anchor_canon = anchor.canonicalize().unwrap();
        store.bind_repo_root(&anchor_canon).unwrap();
        let exts: Vec<_> = rels
            .iter()
            .map(|rel| {
                devmap_extract::extract_file(rel, &fs::read_to_string(anchor.join(rel)).unwrap())
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_go_modules(go_modules);
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).unwrap();
        let mut analysis = devmap_analyze::analyze(&exts, &res);
        analysis.discovery_refused_files = refused;
        // The stored inventory and the analysis's count are one measurement.
        let discovery_refusals = refused.map(|count| {
            assert_eq!(count, 0, "this fixture walks a tree with nothing to refuse");
            Vec::new()
        });
        store
            .save_generation_with_metadata(
                &exts,
                &res,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    discovery_refusals,
                    ..Default::default()
                },
                &git_head(anchor),
            )
            .unwrap();
        let _ = store.write_latest_csr_sidecar().unwrap();
    }

    #[cfg(feature = "parse")]
    thread_local! {
        static SNAPSHOT_PAUSES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[cfg(feature = "parse")]
    fn count_snapshot_pause() {
        SNAPSHOT_PAUSES.with(|fires| fires.set(fires.get() + 1));
    }

    /// Counts the base reads that pin a snapshot (the ft-9450b451 seam fires
    /// once per pinned snapshot) until dropped.
    #[cfg(feature = "parse")]
    struct SnapshotPauseCount;

    #[cfg(feature = "parse")]
    impl SnapshotPauseCount {
        fn install() -> Self {
            SNAPSHOT_PAUSES.with(|fires| fires.set(0));
            devmap_store::db::set_generation_read_pause(Some(count_snapshot_pause));
            Self
        }

        fn fires(&self) -> u32 {
            SNAPSHOT_PAUSES.with(std::cell::Cell::get)
        }
    }

    #[cfg(feature = "parse")]
    impl Drop for SnapshotPauseCount {
        fn drop(&mut self) {
            devmap_store::db::set_generation_read_pause(None);
        }
    }

    /// A lane with one dirty file, so reads take the merged (stacked) path.
    #[cfg(feature = "parse")]
    fn dirty_stacked_lane(tag: &str) -> (PathBuf, StackedStore) {
        let root = temp_repo_dir(tag);
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = root.join("lane-1");
        run_git_ok(
            &anchor,
            &["worktree", "add", "-b", "lane-1", lane.to_str().unwrap()],
        );
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\ntype Server struct{}\n\nfunc (s *Server) Handle() int { return 99 }\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        assert!(stacked.has_delta_changes());
        (root, stacked)
    }

    /// Seeding a lane that has changes of its own goes past the delta check and
    /// takes each lock once: with one of them taken twice it would wait for
    /// itself. The changes stay.
    #[cfg(feature = "parse")]
    #[test]
    fn a_lane_with_changes_is_seeded_again() {
        let (root, stacked) = dirty_stacked_lane("seed-again");
        drop(stacked);
        let (anchor, lane) = (root.join("anchor"), root.join("lane-1"));
        assert!(stack_delta_path(lane.canonicalize().unwrap()).exists());
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        assert!(stacked.has_delta_changes());
        let _ = remove_readonly_tree(&root);
    }

    /// The keyword page over a stacked store paired two independent
    /// "latest generation" reads: the rows, then the file list the scope is
    /// resolved against. A commit between them left rows from one generation
    /// beside files from another. One read of the base is one snapshot, so the
    /// seam sees exactly one pin.
    #[cfg(feature = "parse")]
    #[test]
    fn keyword_page_reads_its_rows_and_its_files_from_one_snapshot() {
        let (root, stacked) = dirty_stacked_lane("keyword-one-snapshot");
        let filter = crate::scope::NameQueryFilter::new(&["src".to_string()], &[], &[]).unwrap();

        let pauses = SnapshotPauseCount::install();
        let page = stacked
            .keyword_page("Handle", 10, filter.as_ref())
            .unwrap()
            .expect("the base holds a generation");
        assert_eq!(
            pauses.fires(),
            1,
            "the rows and the files were read from separate snapshots"
        );
        assert!(page.rows.iter().any(|row| row.name == "Handle"));
        assert_eq!(
            page.narrowing.as_ref().map(|n| n.corpus_files),
            Some(3),
            "the scope was resolved against a different file list than the rows"
        );
        drop(pauses);
        let _ = remove_readonly_tree(&root);
    }

    /// `doc_drift_report_with_stacked` paired the same two reads over a dirty
    /// worktree: the merged rows, then the merged file list.
    #[cfg(feature = "parse")]
    #[test]
    fn doc_drift_reads_its_rows_and_its_files_from_one_snapshot() {
        let (root, stacked) = dirty_stacked_lane("docdrift-one-snapshot");
        let options = crate::doc_drift::DocDriftOptions {
            paths: &[],
            exclude: &[],
            token_budget: 8_000,
            default_excludes: true,
            limits: crate::doc_drift::Limits::default(),
        };

        let pauses = SnapshotPauseCount::install();
        let report = crate::doc_drift::doc_drift_report_with_stacked(
            &stacked.base,
            Some(&stacked),
            &crate::cancel::Cancel::default(),
            &options,
        )
        .unwrap();
        assert!(report.available, "{:?}", report.walk_incomplete);
        assert_eq!(
            pauses.fires(),
            1,
            "the rows and the files were read from separate snapshots"
        );
        drop(pauses);
        let _ = remove_readonly_tree(&root);
    }

    /// `ranking_corpus` pairs the same two reads when it is scoped.
    #[cfg(feature = "parse")]
    #[test]
    fn a_scoped_ranking_corpus_reads_its_rows_and_its_files_from_one_snapshot() {
        let (root, stacked) = dirty_stacked_lane("ranking-one-snapshot");
        let scope = crate::scope::SymbolScope::new(&["src".to_string()], &[])
            .unwrap()
            .expect("a path scope");

        let pauses = SnapshotPauseCount::install();
        let (page, resolved) = stacked
            .ranking_corpus(Some(&scope))
            .unwrap()
            .expect("the base holds a generation");
        assert_eq!(
            pauses.fires(),
            1,
            "the rows and the files were read from separate snapshots"
        );
        assert!(resolved.is_some());
        assert!(!page.rows.is_empty());
        drop(pauses);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn stacked_store_preserves_go_receiver_ts_const_and_rust_const_edits_and_refuses_writable_base()
    {
        let root = temp_repo_dir("ast-fidelity");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);

        let lane = root.join("lane-1");
        run_git_ok(
            &anchor,
            &["worktree", "add", "-b", "lane-1", lane.to_str().unwrap()],
        );

        // Adversarial 1: forged `.git` pointer in a fake checkout MUST be refused!
        let forged = root.join("forged");
        fs::create_dir_all(&forged).unwrap();
        let common = registered_common_git_dir(&anchor).unwrap();
        fs::write(
            forged.join(".git"),
            format!("gitdir: {}\n", common.join("worktrees/lane-1").display()),
        )
        .unwrap();
        assert!(
            provision_stacked_worktree(&anchor, &forged).is_err(),
            "forged .git file must be refused by provision_stacked_worktree"
        );

        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        assert_eq!(lease.generation_id, 1);

        // Edit Go receiver method, TS `export const` + class method, and Rust `pub const` + macro (`F4`)!
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\ntype Server struct{}\n\nfunc (s *Server) Handle() int { return 99 }\nfunc (s *Server) Shutdown() {}\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/routes.ts"),
            "export const API_ROUTE = '/v2/items';\nexport class Router {\n  dispatch(): string { return API_ROUTE; }\n  health(): boolean { return true; }\n}\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/limits.rs"),
            "pub const MAX_BATCH: usize = 128;\nmacro_rules! check_cap { ($x:expr) => { $x <= MAX_BATCH }; }\npub fn within_cap(v: usize) -> bool { check_cap!(v) }\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        let sync = stacked.sync_worktree().unwrap();
        assert_eq!(sync.synced_files, 3);
        assert!(sync.rebased_to_standalone.is_none());

        // Go receiver methods `Handle` AND `Shutdown` must be live; deleted `Helper` must be masked!
        let go_syms = stacked.symbols_for_file("src/svc.go").unwrap();
        let go_names: Vec<&str> = go_syms.iter().map(|s| s.name.as_str()).collect();
        assert!(
            go_names.contains(&"Handle"),
            "Go receiver method Handle lost: {go_names:?}"
        );
        assert!(
            go_names.contains(&"Shutdown"),
            "Go receiver method Shutdown lost: {go_names:?}"
        );
        assert!(
            !go_names.contains(&"Helper"),
            "Removed Helper should be tombstoned: {go_names:?}"
        );
        assert!(
            stacked.search_symbols("Helper", 10).unwrap().is_empty(),
            "Removed Helper must not leak from immutable base"
        );

        // TS `API_ROUTE` (`export const`) and `dispatch`/`health` class methods must survive!
        let ts_syms = stacked.symbols_for_file("src/routes.ts").unwrap();
        let ts_names: Vec<&str> = ts_syms.iter().map(|s| s.name.as_str()).collect();
        assert!(
            ts_names.contains(&"API_ROUTE"),
            "TS export const lost: {ts_names:?}"
        );
        assert!(
            ts_names.contains(&"dispatch"),
            "TS class method lost: {ts_names:?}"
        );
        assert!(
            ts_names.contains(&"health"),
            "TS new class method lost: {ts_names:?}"
        );

        // Rust `MAX_BATCH` (`pub const`) and `check_cap` (`macro_rules!`) must survive!
        let rs_syms = stacked.symbols_for_file("src/limits.rs").unwrap();
        let rs_names: Vec<&str> = rs_syms.iter().map(|s| s.name.as_str()).collect();
        assert!(
            rs_names.contains(&"MAX_BATCH"),
            "Rust pub const lost: {rs_names:?}"
        );
        assert!(
            rs_names.contains(&"check_cap"),
            "Rust macro_rules! lost: {rs_names:?}"
        );

        drop(stacked);

        // Adversarial 2: flipping `base.sqlite` to `0644` MUST cause `StackedStore::open` to fail closed!
        let base_sqlite = lease.base_sqlite_path();
        set_file_writable(&base_sqlite).unwrap();
        let err = StackedStore::open(&lane)
            .expect_err("writable base.sqlite must be refused")
            .to_string();
        assert!(err.contains("immutable"), "unexpected error: {err}");
        set_file_readonly(&base_sqlite).unwrap();

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn gc_reads_no_lease_a_lane_outlives_its_source_entry_and_autorebases_above_dirty_threshold() {
        let root = temp_repo_dir("gc-and-rebase");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);

        let lane_a = root.join("lane-a");
        let lane_b = root.join("lane-b");
        run_git_ok(
            &anchor,
            &["worktree", "add", "-b", "lane-a", lane_a.to_str().unwrap()],
        );
        run_git_ok(
            &anchor,
            &["worktree", "add", "-b", "lane-b", lane_b.to_str().unwrap()],
        );

        let lease_a = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        assert_eq!(lease_a.generation_id, 1);
        let entry_a = published_dir(&anchor, &lease_a);
        assert!(entry_a.is_dir());

        // Advance anchor to generation 2 (committed, indexed at the new HEAD) and
        // provision lane-b on it.
        fs::write(anchor.join("src/extra.rs"), "pub fn gen2() {}\n").unwrap();
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "gen2"]);
        index_tree(
            &anchor,
            &[
                "src/svc.go",
                "src/routes.ts",
                "src/limits.rs",
                "src/extra.rs",
            ],
        );
        let lease_b = provision_stacked_worktree(&anchor, &lane_b).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        assert_eq!(lease_b.generation_id, 2);

        let common = registered_common_git_dir(&anchor).unwrap();

        // In Format 3, lane-a holds a live lease on gen 1, so GC retains both
        // gen 1 (leased) and gen 2 (newest + leased).
        let gc1 = gc_unused_bases(&common).unwrap();
        assert_eq!(gc1.retained_generations, vec![1, 2]);
        assert!(gc1.removed_generations.is_empty());
        assert!(entry_a.is_dir(), "the leased entry must be retained");

        // Configure a low dirty-file threshold (2 files) on lane-a and auto-rebase
        // it to a standalone store.
        let mut custom_lease = lease_a.clone();
        custom_lease.rebases_after_dirty_files = 2;
        fs::write(
            stack_lease_path(&lane_a),
            serde_json::to_vec_pretty(&custom_lease).unwrap(),
        )
        .unwrap();

        for idx in 0..3 {
            fs::write(
                lane_a.join(format!("src/new_{idx}.rs")),
                format!("pub fn f_{idx}() -> usize {{ {idx} }}\n"),
            )
            .unwrap();
        }
        let mut stacked_a = StackedStore::open(&lane_a).unwrap();
        let sync_report = stacked_a.sync_worktree().unwrap();
        let promoted_db = sync_report
            .rebased_to_standalone
            .expect("3 dirty files > threshold 2 must auto-rebase to standalone store");
        assert!(promoted_db.is_file());
        assert!(!stack_lease_path(&lane_a).exists());
        assert!(
            !lease_registry_path(&common, &lane_a.canonicalize().unwrap()).exists(),
            "materialize unregisters the lane's Format-3 lease"
        );
        drop(stacked_a);

        // Now that lane-a's lease is retired, GC reclaims the unreferenced gen 1 blob.
        let gc2 = gc_unused_bases(&common).unwrap();
        assert_eq!(gc2.removed_generations, vec![1]);
        assert_eq!(gc2.retained_generations, vec![2]);
        assert!(!entry_a.exists(), "the unreferenced entry must be deleted");

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    fn add_lane(anchor: &Path, root: &Path, name: &str) -> PathBuf {
        let lane = root.join(name);
        run_git_ok(
            anchor,
            &["worktree", "add", "-b", name, lane.to_str().unwrap()],
        );
        lane
    }

    #[cfg(feature = "parse")]
    fn make_tree_writable(dir: &Path) {
        make_tree_writable_best_effort(dir);
    }

    /// The shared cache entry a lane was admitted from: the one place a test
    /// may tamper to prove that nothing reads it after provision.
    #[cfg(feature = "parse")]
    fn published_dir(anchor: &Path, lease: &StackLease) -> PathBuf {
        if lease.format_version == STACK_FORMAT_VERSION {
            return lease.base_dir();
        }
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        base_generation_dir(
            &common,
            // The entry's name does not depend on the epoch, which a lease
            // does not record.
            &BaseKey {
                generation_id: lease.generation_id,
                head_sha: lease.head_sha.clone(),
                source_repo_root: lease.source_repo_root.clone(),
                epoch: String::new(),
            },
        )
    }

    /// `<common_git_dir>/devmap/bases`.
    #[cfg(all(feature = "parse", unix))]
    fn bases_dir_of(anchor: &Path) -> PathBuf {
        bases_root_dir(&registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap())
    }

    /// Flip the last byte of `file` (made writable first), then reseal it.
    #[cfg(feature = "parse")]
    fn corrupt_last_byte(file: &Path) {
        make_tree_writable_best_effort(file.parent().unwrap());
        let mut bytes = fs::read(file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(file, &bytes).unwrap();
        set_file_readonly(file).unwrap();
    }

    #[cfg(feature = "parse")]
    #[test]
    fn base_key_includes_source_and_head() {
        let root = temp_repo_dir("base-key");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let sib = add_lane(&anchor, &root, "sib");
        fs::write(sib.join("src/sib_only.rs"), "pub fn only_in_sibling() {}\n").unwrap();
        run_git_ok(&sib, &["add", "."]);
        run_git_ok(&sib, &["commit", "-m", "sibling"]);
        index_tree(
            &sib,
            &[
                "src/svc.go",
                "src/routes.ts",
                "src/limits.rs",
                "src/sib_only.rs",
            ],
        );
        let lane_main = add_lane(&anchor, &root, "lane-main");
        let lane_sib = add_lane(&sib, &root, "lane-sib");

        let lease_main = provision_stacked_worktree(&anchor, &lane_main).unwrap();
        let lease_sib = provision_stacked_worktree(&sib, &lane_sib).unwrap();
        assert_eq!(
            lease_main.generation_id, lease_sib.generation_id,
            "fixture must reproduce the colliding generation id"
        );
        assert_ne!(
            published_dir(&anchor, &lease_main),
            published_dir(&sib, &lease_sib),
            "two donors with the same generation id must not share a cache entry"
        );
        let stacked = StackedStore::open(&lane_sib).unwrap();
        let names: Vec<String> = stacked
            .symbols_for_file("src/sib_only.rs")
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(
            names.iter().any(|n| n == "only_in_sibling"),
            "lane provisioned from the sibling must read the sibling's symbols, got {names:?}"
        );
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn a_cache_entry_that_fails_verification_is_replaced_and_no_lane_notices() {
        let root = temp_repo_dir("reuse-sha");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let lane_c = add_lane(&anchor, &root, "lane-c");
        let lease = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let entry = published_dir(&anchor, &lease);
        let honest_manifest = fs::read(entry.join("manifest.json")).unwrap();

        // Bytes that no longer hash to the manifest: nobody reads the entry, so
        // it is a bad cache line, replaced, not a conflict.
        corrupt_last_byte(&entry.join("base.sqlite"));
        let _ = publish_base_snapshot(&anchor)
            .expect("an entry whose bytes no longer hash to the manifest is replaced");
        let lease_b = provision_stacked_worktree(&anchor, &lane_b)
            .expect("an entry whose bytes no longer hash to the manifest is replaced");
        assert_eq!(lease_b.base.sha256, lease.base.sha256);
        let b = StackedStore::open(&lane_b).unwrap();
        assert!(!symbol_names(&b, "src/svc.go").is_empty());

        // A manifest that names another HEAD under the expected directory name is replaced too.
        let manifest_path = entry.join("manifest.json");
        let mut manifest: BaseManifest = serde_json::from_slice(&honest_manifest).unwrap();
        manifest.head_sha = "0".repeat(40);
        set_file_writable(&manifest_path).unwrap();
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let _ = publish_base_snapshot(&anchor).expect("a manifest for another head is replaced");
        provision_stacked_worktree(&anchor, &lane_c)
            .expect("a manifest for another head is replaced");
        let republished: BaseManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(republished.head_sha, lease.head_sha);
        // Its files were good, so lane-b, still open, keeps the ones it leased.
        let open = File::open(lease_b.base_sqlite_path()).unwrap();
        assert_eq!(
            file_record(&open, lease_b.base.sha256.clone()).unwrap(),
            lease_b.base
        );
        // In Format 3, replacing the corrupted shared blob changes its inode, so
        // lane-a rechecks length and sha256, which the honest bytes pass.
        let a = StackedStore::open(&lane_a).unwrap();
        assert!(!symbol_names(&a, "src/svc.go").is_empty());
        let _ = remove_readonly_tree(&root);
    }

    #[test]
    fn a_file_record_without_a_high_file_id_reads_and_a_zero_one_is_not_written() {
        let old = r#"{"sha256":"ab","len":1,"mtime_ns":2,"ctime_ns":3,"ino":4,"dev":5}"#;
        let record: FileRecord = serde_json::from_str(old).unwrap();
        assert_eq!(record.ino_hi, 0);
        assert_eq!(serde_json::to_string(&record).unwrap(), old);
        let wide = FileRecord {
            ino_hi: 9,
            ..record
        };
        let round: FileRecord =
            serde_json::from_str(&serde_json::to_string(&wide).unwrap()).unwrap();
        assert_eq!(round, wide);
    }

    /// A replaced base can get the inode number of one deleted before it, so the
    /// lane sees its old inode with new times. Its bytes decide, as they do for
    /// another inode. Writing the file in place makes that state on purpose.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_base_rewritten_under_its_inode_is_judged_by_its_bytes() {
        let root = temp_repo_dir("same-inode");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base = lease.base_sqlite_path();
        let honest = fs::read(&base).unwrap();
        let rewrite = |bytes: &[u8]| {
            set_file_writable(&base).unwrap();
            fs::write(&base, bytes).unwrap();
            set_file_readonly(&base).unwrap();
            let now = file_record(&File::open(&base).unwrap(), lease.base.sha256.clone()).unwrap();
            assert_eq!((now.ino, now.dev), (lease.base.ino, lease.base.dev));
            assert_ne!(now.mtime_ns, lease.base.mtime_ns);
        };
        rewrite(&honest);
        StackedStore::open(&lane).expect("the admitted bytes open under a reused inode");

        let mut changed = honest.clone();
        *changed.last_mut().unwrap() ^= 0xff;
        rewrite(&changed);
        let err = StackedStore::open(&lane)
            .map(|_| ())
            .expect_err("changed bytes were opened");
        assert!(
            format!("{err:#}").contains("replaced or modified"),
            "{err:#}"
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn open_refuses_swapped_base() {
        let root = temp_repo_dir("swap");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_sqlite = lease.base_sqlite_path();

        // Only the directory: a mode change on the CSR sidecar would itself be a
        // modification the lane refuses.
        set_dir_mode(&lease.base_dir(), 0o755).unwrap();
        // A same-content 0444 copy under another inode (as after a filesystem
        // copy or VM rebuild) is admitted via content sha256 + byte length.
        let migrated_copy = lease.base_dir().join("migrated.sqlite");
        fs::copy(&base_sqlite, &migrated_copy).unwrap();
        set_file_readonly(&migrated_copy).unwrap();
        set_file_writable(&base_sqlite).unwrap();
        fs::rename(&migrated_copy, &base_sqlite).unwrap();
        let reopened = StackedStore::open(&lane)
            .expect("a copied base.sqlite with matching sha256 must open after inode change");
        drop(reopened);

        // A modified 0444 file (same length, flipped byte) under another inode
        // MUST still be refused (fail closed on sha256 mismatch).
        let impostor = lease.base_dir().join("impostor.sqlite");
        let mut bytes = fs::read(&base_sqlite).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&impostor, &bytes).unwrap();
        set_file_readonly(&impostor).unwrap();
        set_file_writable(&base_sqlite).unwrap();
        fs::rename(&impostor, &base_sqlite).unwrap();
        let err = StackedStore::open(&lane)
            .expect_err("a tampered base.sqlite must be refused")
            .to_string();
        assert!(
            err.contains("replaced or modified"),
            "unexpected error: {err}"
        );
        assert!(
            err.contains("devmap seed --stacked --from"),
            "the refusal must name the recovery command: {err}"
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn sync_reports_git_failure_not_clean() {
        let root = temp_repo_dir("sync-git");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        // Break git for the lane: a gitlink to nowhere.
        fs::write(lane.join(".git"), "gitdir: /nonexistent/devmap-test\n").unwrap();
        let err = stacked
            .sync_worktree()
            .expect_err("a git failure must not read as a clean tree");
        assert!(
            err.to_string().contains("git"),
            "error must name git: {err}"
        );
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn materialize_waits_for_the_writer_lock_and_then_refuses() {
        let root = temp_repo_dir("materialize-lock");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();

        let target_db = store_path(&stacked.worktree_root);
        fs::create_dir_all(target_db.parent().unwrap()).unwrap();
        let held = Store::lock_writer_at(&target_db, std::time::Duration::from_secs(5)).unwrap();
        let err = stacked
            .materialize_seeded_store_waiting(std::time::Duration::from_millis(300))
            .expect_err("a held writer lock must refuse the promotion")
            .to_string();
        assert!(
            !target_db.exists(),
            "nothing may be placed under a held lock"
        );
        assert!(
            stack_lease_path(&lane).is_file(),
            "the lease must survive a refusal"
        );
        assert!(!err.is_empty());
        drop(held);

        let placed = stacked.materialize_seeded_store().unwrap();
        assert!(placed.is_file());
        let again = stacked
            .materialize_seeded_store()
            .expect_err("must not overwrite a store");
        assert!(again.to_string().contains("existing store"), "{again}");
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    /// A materialize closes this value's handles in `stack/` before it retires
    /// the stack. Windows removes no file that SQLite or a sealed descriptor
    /// holds open, so a retire with them open removed the lease and then failed
    /// on `stack/`, stranding the base and the delta (the Windows model-checker
    /// failure). Unix deletes open files, so the handles are what a test sees.
    #[cfg(feature = "parse")]
    #[test]
    fn materialize_releases_its_stack_handles_before_retiring() {
        let root = temp_repo_dir("materialize-release");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        assert!(
            stacked.delta.is_some(),
            "fixture: the lane has a delta open"
        );
        let placed = stacked.materialize_seeded_store().unwrap();
        assert!(placed.is_file());
        assert!(
            stacked.base_file.is_none() && stacked.csr_file.is_none() && stacked.delta.is_none(),
            "a materialize left handles open in stack/"
        );
        let canon = lane.canonicalize().unwrap();
        assert!(!stack_lease_path(&canon).exists(), "the lease is retired");
        assert!(!stack_dir(&canon).exists(), "and the private base");
        assert!(!stack_delta_path(&canon).exists(), "and the delta");
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn gc_ignores_unverifiable_worktrees_and_waits_on_the_bases_lock() {
        let root = temp_repo_dir("gc-unverifiable");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();

        // Advance the donor to generation 2 and stack lane-b on it.
        fs::write(anchor.join("src/extra.rs"), "pub fn gen2() {}\n").unwrap();
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "gen2"]);
        index_tree(
            &anchor,
            &[
                "src/svc.go",
                "src/routes.ts",
                "src/limits.rs",
                "src/extra.rs",
            ],
        );
        provision_stacked_worktree(&anchor, &lane_b).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let common = registered_common_git_dir(&anchor).unwrap();

        // lane-a becomes unreachable: unmounted and locked. Because it is locked
        // in git, Format-3 GC keeps its leased blob pinned so remounting does
        // not strand lane-a.
        let moved = root.join("lane-a.unmounted");
        fs::rename(&lane_a, &moved).unwrap();
        fs::write(common.join("worktrees/lane-a/locked"), "unmounted\n").unwrap();
        let report = gc_unused_bases(&common).expect("an unverifiable worktree does not stop GC");
        assert!(report.removed_generations.is_empty(), "{report:?}");
        assert_eq!(report.retained_generations, vec![1, 2]);

        // Mounted again, lane-a still serves the base it was admitted with.
        fs::rename(&moved, &lane_a).unwrap();
        fs::remove_file(common.join("worktrees/lane-a/locked")).unwrap();
        let a = StackedStore::open(&lane_a).expect("lane-a survives GC of its source entry");
        assert!(!symbol_names(&a, "src/svc.go").is_empty());

        // A held bases lock is a bounded refusal, not a race. The holder stands
        // in for another process (a provision), so it takes the file lock
        // directly: this thread's own lock-order bookkeeping must not see it.
        let bases_dir = bases_root_dir(&common);
        fs::create_dir_all(&bases_dir).unwrap();
        let held = Store::lock_file_at(&bases_dir.join(".lock"), std::time::Duration::from_secs(5))
            .unwrap();
        let err = gc_unused_bases_waiting(&common, std::time::Duration::from_millis(300))
            .expect_err("GC must not run while a provision holds the bases lock")
            .to_string();
        assert!(
            err.contains("another devmap writer"),
            "unexpected error: {err}"
        );
        drop(held);
        gc_unused_bases(&common).unwrap();
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn a_locked_worktree_is_found_however_git_spells_its_path() {
        let root = temp_repo_dir("locked-spelling").canonicalize().unwrap();
        let common = root.join("main/.git");
        let registered = common.join("worktrees/lane");
        fs::create_dir_all(&registered).unwrap();
        fs::write(registered.join("locked"), "unmounted\n").unwrap();
        let lane = root.join("lane");
        let plain = devmap_extract::subprocess::plain_path(&lane);
        for spec in [
            plain.join(".git").to_string_lossy().replace('\\', "/"),
            "../../../../lane/.git".to_string(),
        ] {
            fs::write(registered.join("gitdir"), format!("{spec}\n")).unwrap();
            assert!(is_locked_git_worktree(&lane, &common), "{spec}");
            assert!(!is_locked_git_worktree(&root.join("other"), &common));
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn publish_refuses_a_dirty_or_unbuilt_donor() {
        let root = temp_repo_dir("dirty-donor");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");

        fs::write(
            anchor.join("src/svc.go"),
            "package svc\n\nfunc Dirty() {}\n",
        )
        .unwrap();
        let err = provision_stacked_worktree(&anchor, &lane)
            .expect_err("a donor with uncommitted edits must be refused")
            .to_string();
        assert!(err.contains("uncommitted"), "unexpected error: {err}");
        assert!(
            err.contains("src/svc.go"),
            "must name the dirty path: {err}"
        );

        run_git_ok(&anchor, &["commit", "-am", "move head without reindexing"]);
        let err = provision_stacked_worktree(&anchor, &lane)
            .expect_err("a donor whose index predates HEAD must be refused")
            .to_string();
        assert!(err.contains("HEAD"), "unexpected error: {err}");
        let _ = remove_readonly_tree(&root);
    }

    // ---------------------------------------------------------------------
    // Tests from the adversarial pass, renamed to state the behaviour they
    // require. Each asserts the SAFE behaviour.
    // ---------------------------------------------------------------------

    #[cfg(feature = "parse")]
    fn symbol_names(stacked: &StackedStore, rel: &str) -> Vec<String> {
        stacked
            .symbols_for_file(rel)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    #[cfg(feature = "parse")]
    fn other_repo_with(root: &Path, name: &str, extra_file: &str, extra_src: &str) -> PathBuf {
        let repo = root.join(name);
        seed_indexed_git_repo(&repo);
        fs::write(repo.join(extra_file), extra_src).unwrap();
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "extra"]);
        index_tree(
            &repo,
            &["src/svc.go", "src/routes.ts", "src/limits.rs", extra_file],
        );
        repo
    }

    /// 14: a lease copied from another repository's lane must not open.
    #[cfg(feature = "parse")]
    #[test]
    fn open_refuses_a_lease_from_another_repository() {
        let root = temp_repo_dir("atk14");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let lane_o = add_lane(&other, &root, "lane-o");
        // `other_repo_with` commits the donor's index, so the new checkout
        // carries a store; a stacked lane has none.
        let committed_store = store_path(&lane_o);
        for suffix in ["", "-wal", "-shm", ".csr"] {
            let mut p = committed_store.clone().into_os_string();
            p.push(suffix);
            let _ = fs::remove_file(PathBuf::from(p));
        }
        provision_stacked_worktree(&anchor, &lane_a).unwrap();
        provision_stacked_worktree(&other, &lane_o).unwrap();

        // Copy the OTHER repo's lease over lane-a's (lane-a belongs to `anchor`).
        let canon_a = lane_a.canonicalize().unwrap();
        let canon_o = lane_o.canonicalize().unwrap();
        fs::copy(stack_lease_path(&canon_o), stack_lease_path(&canon_a)).unwrap();
        match StackedStore::open(&lane_a) {
            Err(_) => {}
            Ok(stacked) => {
                let names = symbol_names(&stacked, "src/other_only.rs");
                panic!(
                    "lane-a (repo `anchor`) opened with a lease for repo `other`: lease.worktree_root={} lane={}; \
                     it serves the other repo's graph: src/other_only.rs symbols = {names:?}",
                    stacked.lease().worktree_root,
                    canon_a.display()
                );
            }
        }
        let _ = remove_readonly_tree(&root);
    }

    /// 14b: a lease copied between two lanes of the same repo records the wrong root.
    #[cfg(feature = "parse")]
    #[test]
    fn open_refuses_a_lease_from_another_lane() {
        let root = temp_repo_dir("atk14b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let ca = lane_a.canonicalize().unwrap();
        let cb = lane_b.canonicalize().unwrap();
        fs::create_dir_all(stack_lease_path(&cb).parent().unwrap()).unwrap();
        fs::copy(stack_lease_path(&ca), stack_lease_path(&cb)).unwrap();
        let res = StackedStore::open(&lane_b);
        assert!(
            res.is_err(),
            "lane-b opened with lane-a's lease (lease.worktree_root={})",
            res.as_ref()
                .map(|s| s.lease().worktree_root.clone())
                .unwrap_or_default()
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 15: a replaced `base.sqlite.csr` must not be served.
    #[cfg(feature = "parse")]
    #[test]
    fn materialize_refuses_a_tampered_csr_sidecar() {
        let root = temp_repo_dir("atk15");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() { }\npub fn caller() { only_in_other(); }\n",
        );
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        let csr = csr_path_for_store(base_dir.join("base.sqlite"));
        assert!(csr.is_file(), "fixture must have a csr sidecar");
        let honest_len = fs::metadata(&csr).unwrap().len();
        let other_csr = csr_path_for_store(store_path(&other));
        assert!(other_csr.is_file());
        make_tree_writable(&base_dir);
        fs::copy(&other_csr, &csr).unwrap();
        let tampered_len = fs::metadata(&csr).unwrap().len();
        set_file_readonly(&csr).unwrap();
        assert_ne!(honest_len, tampered_len, "fixture: CSRs must differ");
        let served = StackedStore::open(&lane).and_then(|mut s| s.materialize_seeded_store());
        eprintln!(
            "attack_15 outcome: {:?}",
            served.as_ref().map_err(|e| format!("{e:#}"))
        );
        assert!(
            served.is_err(),
            "a csr from another repository (len {tampered_len} vs {honest_len}) was mapped and served: {served:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A CSR of generation `generation` with one node, written over `path`.
    #[cfg(all(feature = "parse", unix))]
    fn write_csr_stamped(path: &Path, generation: u64) {
        let mut writer = devmap_store::csr::CsrGraphWriter::new(generation);
        writer.add_node(devmap_store::csr::CsrNodeRecord::default());
        writer.write_to_file(path).unwrap();
    }

    /// C-1: a donor's CSR left by an earlier store at its path, stamped for a
    /// generation the donor's store is not at, must not become the base's CSR.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn provision_does_not_admit_a_donor_csr_stamped_for_another_generation() {
        let root = temp_repo_dir("c1-orphan-csr");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let donor_csr = csr_path_for_store(store_path(&anchor));
        let donor_generation = devmap_store::csr::CsrGraphReader::open_mmap(&donor_csr)
            .unwrap()
            .generation();
        write_csr_stamped(&donor_csr, donor_generation + 7);

        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();

        assert!(
            lease.csr.is_none(),
            "the orphan CSR was admitted into the lease: {:?}",
            lease.csr
        );
        assert!(
            !csr_path_for_store(lease.base_dir().join("base.sqlite")).exists(),
            "the orphan CSR was copied into the lane's base"
        );
        StackedStore::open(&lane).expect("a base without a CSR is served from its store");
        let _ = remove_readonly_tree(&root);
    }

    /// A lane base sealed by an earlier release carries a version 1 CSR, which
    /// this build no longer reads. The base is sealed and not rewritten:
    /// materialize places the store without that CSR (the identity and
    /// content checks still run), and the placed store's first reader rebuilds
    /// the sidecar from the store in the current format.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn materialize_leaves_a_version_1_base_csr_behind_and_the_store_rebuilds_it() {
        let root = temp_repo_dir("csr-v1-materialize");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let mut lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let canon = lane.canonicalize().unwrap();
        let base_dir = lease.base_dir();
        let csr = csr_path_for_store(base_dir.join("base.sqlite"));
        set_dir_mode(&base_dir, 0o755).unwrap();
        set_file_writable(&csr).unwrap();
        // The version 1 layout of the same graph: version 1, no flags, the
        // header past its first 72 bytes zeroed, nothing after the attribute array.
        let mut bytes = fs::read(&csr).unwrap();
        let word = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let end = (word(&bytes, 64) as usize + word(&bytes, 32) as usize * 2 + 7) & !7;
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&0u32.to_le_bytes());
        bytes[72..128].fill(0);
        bytes.truncate(end);
        fs::remove_file(&csr).unwrap();
        fs::write(&csr, &bytes).unwrap();
        set_file_readonly(&csr).unwrap();
        set_dir_mode(&base_dir, 0o555).unwrap();
        lease.csr =
            Some(file_record(&File::open(&csr).unwrap(), sha256_file_hex(&csr).unwrap()).unwrap());
        fs::write(
            stack_lease_path(&canon),
            serde_json::to_vec_pretty(&lease).unwrap(),
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).expect("the version 1 CSR is the lease's");
        let placed = stacked
            .materialize_seeded_store()
            .expect("a version 1 base CSR must not fail materialize");
        drop(stacked);
        let placed_csr = csr_path_for_store(&placed);
        assert!(
            !placed_csr.exists() || fs::read(&placed_csr).unwrap()[8..12] != 1u32.to_le_bytes(),
            "the version 1 CSR was placed beside the store"
        );
        let store = Store::open(&placed).unwrap();
        let reader = store
            .open_latest_csr_sidecar()
            .unwrap()
            .expect("the placed store has a graph");
        assert_eq!(reader.generation(), u64::from(lease.generation_id));
        assert_eq!(
            fs::read(&placed_csr).unwrap()[8..12],
            devmap_store::csr::DC_GRAPH_VERSION.to_le_bytes(),
            "the first reader rebuilds the sidecar in the current format"
        );
        drop(store);
        let _ = remove_readonly_tree(&root);
    }

    /// C-1: materialize refuses a CSR whose generation is not the base's, and
    /// changes nothing. The lease is rewritten to admit the swapped file, so
    /// only the generation check can catch it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn materialize_refuses_a_csr_stamped_for_another_generation_and_changes_nothing() {
        let root = temp_repo_dir("c1-materialize-gen");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let mut lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let canon = lane.canonicalize().unwrap();
        let base_dir = lease.base_dir();
        let csr = csr_path_for_store(base_dir.join("base.sqlite"));
        // Only the directory entry for the CSR is opened up: chmod-ing the base
        // itself would change the identity the lease recorded for it.
        set_dir_mode(&base_dir, 0o755).unwrap();
        set_file_writable(&csr).unwrap();
        fs::remove_file(&csr).unwrap();
        write_csr_stamped(&csr, u64::from(lease.generation_id) + 7);
        set_file_readonly(&csr).unwrap();
        set_dir_mode(&base_dir, 0o555).unwrap();
        lease.csr =
            Some(file_record(&File::open(&csr).unwrap(), sha256_file_hex(&csr).unwrap()).unwrap());
        fs::write(
            stack_lease_path(&canon),
            serde_json::to_vec_pretty(&lease).unwrap(),
        )
        .unwrap();

        let mut stacked =
            StackedStore::open(&lane).expect("the swapped CSR is admitted by its lease");
        let err = format!(
            "{:#}",
            stacked
                .materialize_seeded_store()
                .expect_err("a CSR of another generation must not be copied into a store")
        );
        assert!(err.contains("generation"), "unexpected error: {err}");
        assert!(!store_path(&canon).exists(), "no store may be placed");
        assert!(stack_lease_path(&canon).is_file(), "the lease must remain");
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    /// 16: edit in place, restore the exact mtime, reseal.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn open_refuses_an_in_place_edit_with_restored_mtime() {
        let root = temp_repo_dir("atk16");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        let base_sqlite = base_dir.join("base.sqlite");
        let orig_mtime = fs::metadata(&base_sqlite).unwrap().modified().unwrap();

        make_tree_writable(&base_dir);
        let mut bytes = fs::read(&base_sqlite).unwrap();
        let needle = b"Helper";
        let at = bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("symbol name present in the base bytes");
        bytes[at] = b'X'; // Helper -> Xelper
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = fs::OpenOptions::new()
                .write(true)
                .open(&base_sqlite)
                .unwrap();
            f.seek(SeekFrom::Start(at as u64)).unwrap();
            f.write_all(&bytes[at..at + 1]).unwrap();
            f.set_modified(orig_mtime).unwrap();
        }
        set_file_readonly(&base_sqlite).unwrap();

        match StackedStore::open(&lane) {
            Err(e) => {
                let m = format!("{e:#}");
                eprintln!("attack_16 refused with: {m}");
                assert!(
                    m.contains("replaced or modified"),
                    "refused, but not by the identity check: {m}"
                );
            }
            Ok(stacked) => {
                let names = symbol_names(&stacked, "src/svc.go");
                panic!("in-place edit with restored mtime was accepted; src/svc.go symbols now {names:?}");
            }
        }
        let _ = remove_readonly_tree(&root);
    }

    /// 5 (control): the same edit WITHOUT restoring mtime must be caught.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn open_refuses_an_in_place_edit_that_moves_mtime() {
        let root = temp_repo_dir("atk5");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        let base_sqlite = base_dir.join("base.sqlite");
        make_tree_writable(&base_dir);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut bytes = fs::read(&base_sqlite).unwrap();
        let at = bytes.windows(6).position(|w| w == b"Helper").unwrap();
        bytes[at] = b'X';
        fs::write(&base_sqlite, &bytes).unwrap();
        set_file_readonly(&base_sqlite).unwrap();
        assert!(StackedStore::open(&lane).is_err());
        let _ = remove_readonly_tree(&root);
    }

    /// 17: real race. One thread rename-swaps honest <-> impostor while another
    /// loops `StackedStore::open`; any Ok instance serving the impostor's graph is a break.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn open_never_serves_a_base_swapped_during_open() {
        use std::sync::atomic::{AtomicBool, Ordering as AO};
        use std::sync::Arc;
        let root = temp_repo_dir("atk17");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        let base_sqlite = base_dir.join("base.sqlite");
        let impostor = base_dir.join("impostor.sqlite");
        let hold = base_dir.join("hold.sqlite");
        make_tree_writable(&base_dir);
        fs::copy(store_path(&other), &impostor).unwrap();
        set_file_readonly(&impostor).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, base_sqlite, impostor, hold) = (
                stop.clone(),
                base_sqlite.clone(),
                impostor.clone(),
                hold.clone(),
            );
            std::thread::spawn(move || {
                while !stop.load(AO::Relaxed) {
                    let _ = fs::rename(&base_sqlite, &hold);
                    let _ = fs::rename(&impostor, &base_sqlite);
                    std::thread::sleep(std::time::Duration::from_micros(300));
                    let _ = fs::rename(&base_sqlite, &impostor);
                    let _ = fs::rename(&hold, &base_sqlite);
                    std::thread::sleep(std::time::Duration::from_micros(300));
                }
            })
        };
        let t = std::time::Instant::now();
        let (mut ok_honest, mut ok_impostor, mut refused) = (0u32, 0u32, 0u32);
        while t.elapsed() < std::time::Duration::from_secs(8) {
            match StackedStore::open(&lane) {
                Err(_) => refused += 1,
                Ok(s) => {
                    if symbol_names(&s, "src/other_only.rs").is_empty() {
                        ok_honest += 1;
                    } else {
                        ok_impostor += 1;
                    }
                }
            }
        }
        stop.store(true, AO::Relaxed);
        swapper.join().unwrap();
        eprintln!("attack_17: honest={ok_honest} impostor={ok_impostor} refused={refused}");
        assert_eq!(
            ok_impostor, 0,
            "opens that served the impostor graph (honest={ok_honest}, refused={refused})"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 2: donor dirtiness the status-only check could miss.
    #[cfg(feature = "parse")]
    #[test]
    fn publish_refuses_staged_untracked_and_hidden_donor_edits() {
        // staged edit
        let root = temp_repo_dir("atk2a");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        fs::write(
            anchor.join("src/svc.go"),
            "package svc\n\nfunc Staged() {}\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["add", "src/svc.go"]);
        assert!(
            provision_stacked_worktree(&anchor, &lane).is_err(),
            "staged edit accepted"
        );
        let _ = remove_readonly_tree(&root);

        // untracked indexable file
        let root = temp_repo_dir("atk2b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        fs::write(anchor.join("src/untracked.rs"), "pub fn u() {}\n").unwrap();
        assert!(
            provision_stacked_worktree(&anchor, &lane).is_err(),
            "untracked file accepted"
        );
        let _ = remove_readonly_tree(&root);

        // skip-worktree / assume-unchanged hide an edit from `git status`
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            let root = temp_repo_dir("atk2c");
            let anchor = root.join("anchor");
            seed_indexed_git_repo(&anchor);
            let lane = add_lane(&anchor, &root, "lane");
            run_git_ok(&anchor, &["update-index", flag, "src/svc.go"]);
            fs::write(
                anchor.join("src/svc.go"),
                "package svc\n\nfunc Hidden() {}\n",
            )
            .unwrap();
            let r = provision_stacked_worktree(&anchor, &lane);
            assert!(
                r.is_err(),
                "edit hidden by {flag} accepted: base is stale vs the donor tree"
            );
            let _ = remove_readonly_tree(&root);
        }

        // index built from an edited tree, edit then reverted: status is clean,
        // the generation holds content that is not HEAD's.
        let root = temp_repo_dir("atk2d");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        fs::write(
            anchor.join("src/svc.go"),
            "package svc\n\nfunc Ghost() {}\n",
        )
        .unwrap();
        index_tree(&anchor, &["src/svc.go", "src/routes.ts", "src/limits.rs"]);
        run_git_ok(&anchor, &["checkout", "--", "src/svc.go"]);
        match provision_stacked_worktree(&anchor, &lane) {
            Err(_) => {}
            Ok(_) => {
                let s = StackedStore::open(&lane).unwrap();
                panic!(
                    "donor index built from a since-reverted edit was accepted; base src/svc.go symbols = {:?}",
                    symbol_names(&s, "src/svc.go")
                );
            }
        }
        let _ = remove_readonly_tree(&root);
    }

    /// 1: two donors at the same HEAD with different content, and a rebuilt donor.
    #[cfg(feature = "parse")]
    #[test]
    fn same_head_donors_never_share_a_graph() {
        let root = temp_repo_dir("atk1");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let sib = add_lane(&anchor, &root, "sib");
        // Same HEAD, same generation id (1), but the sibling indexed a subset.
        index_tree(&sib, &["src/svc.go"]);
        let lane_main = add_lane(&anchor, &root, "lane-main");
        let lane_sib = add_lane(&sib, &root, "lane-sib");
        provision_stacked_worktree(&anchor, &lane_main).unwrap();
        // The sibling's index (a subset) does not match its working tree: that
        // donor is refused, so its lane can never serve a graph that differs from
        // what is checked out. The main lane still serves the full graph.
        let err = provision_stacked_worktree(&sib, &lane_sib)
            .expect_err("a donor whose index is a subset of its tree must be refused")
            .to_string();
        assert!(err.contains("does not match"), "unexpected error: {err}");
        let m = StackedStore::open(&lane_main).unwrap();
        assert!(!symbol_names(&m, "src/routes.ts").is_empty());
        drop(m);
        let _ = remove_readonly_tree(&root);
    }

    /// 20 / FIX 5: donor store deleted and rebuilt at the same HEAD.
    #[cfg(feature = "parse")]
    #[test]
    fn a_rebuilt_donor_can_still_stack() {
        let root = temp_repo_dir("atk20");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        provision_stacked_worktree(&anchor, &lane_a).unwrap();
        // delete + rebuild the donor store: generation id restarts at 1, bytes differ
        let db = store_path(&anchor);
        for suffix in ["", "-wal", "-shm", ".csr"] {
            let mut p = db.clone().into_os_string();
            p.push(suffix);
            let _ = fs::remove_file(PathBuf::from(p));
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
        index_tree(&anchor, &["src/svc.go", "src/routes.ts", "src/limits.rs"]);
        let r = provision_stacked_worktree(&anchor, &lane_b);
        assert!(
            r.is_ok(),
            "rebuilt donor at the same HEAD cannot be stacked (liveness): {:?}",
            r.err().map(|e| e.to_string())
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 3: git that fails, hangs, or returns garbage must not read as a clean delta.
    #[cfg(all(feature = "parse", unix))]
    fn with_fake_git<T>(root: &Path, body: &str, f: impl FnOnce() -> T) -> T {
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join("fakebin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("git");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = version ] && {{ echo 'git version 2.54.0'; exit 0; }}\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        release_git_path_shared();
        let exclusive = GIT_PATH.write().unwrap_or_else(|p| p.into_inner());
        let old = std::env::var_os("PATH").unwrap_or_default();
        let mut parts = vec![bin.clone()];
        parts.extend(std::env::split_paths(&old));
        std::env::set_var("PATH", std::env::join_paths(parts).unwrap());
        let out = f();
        std::env::set_var("PATH", old);
        drop(exclusive);
        hold_git_path_shared();
        out
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn unsynced_paths_refuses_git_failure_hang_and_garbage() {
        let root = temp_repo_dir("atk3");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        let stacked = StackedStore::open(&lane).unwrap();
        let mut failures = Vec::new();

        // non-zero
        let r = with_fake_git(&root, "echo boom >&2; exit 3", || stacked.unsynced_paths());
        if let Ok(paths) = &r {
            failures.push(format!("git exit 3 -> Ok({:?})", paths));
        }
        // garbage on stdout with exit 0 (no NUL framing, not a porcelain record)
        let r = with_fake_git(&root, "printf 'garbage'; exit 0", || {
            stacked.unsynced_paths()
        });
        match r {
            Ok(p) if p.is_empty() => failures.push(
                "git printing 'garbage' (exit 0) -> Ok(empty): reads as a clean delta".into(),
            ),
            _ => {}
        }
        // non-UTF-8
        let r = with_fake_git(&root, "printf '?? \\377\\376\\377\\000'; exit 0", || {
            stacked.unsynced_paths()
        });
        if let Ok(paths) = &r {
            failures.push(format!("non-UTF-8 -> Ok({:?})", paths));
        }
        // hang
        let t = std::time::Instant::now();
        let r = with_fake_git(&root, "exec sleep 120", || stacked.unsynced_paths());
        let dt = t.elapsed();
        if let Ok(paths) = &r {
            failures.push(format!("hung git -> Ok({:?})", paths));
        }
        if dt > std::time::Duration::from_secs(25) {
            failures.push(format!("hung git not bounded: {dt:?}"));
        }
        eprintln!("attack_3: hang returned after {dt:?}");
        drop(stacked);
        let _ = remove_readonly_tree(&root);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// 22: opening a lane for READ (hook / MCP) must not create or write `delta.sqlite`.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn open_does_not_create_delta_sqlite() {
        let root = temp_repo_dir("atk22");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let canon = lane.canonicalize().unwrap();
        let delta = stack_delta_path(&canon);
        for suffix in ["", "-wal", "-shm"] {
            let mut p = delta.clone().into_os_string();
            p.push(suffix);
            let _ = fs::remove_file(PathBuf::from(p));
        }
        let _ = StackedStore::open(&lane);
        assert!(
            !delta.exists(),
            "a read-path open created {}",
            delta.display()
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 19 (lib level): `unsynced_paths` has no budget parameter, so a slow git is waited on in full.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn unsynced_paths_within_is_bounded_by_the_budget_it_is_given() {
        let root = temp_repo_dir("atk19");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let stacked = StackedStore::open(&lane).unwrap();
        // Timed inside the closure: `with_fake_git` first waits for any other
        // fake-git test to finish, and that wait is not the git's. Only `status`
        // and `diff` are slow: dc-proc's own startup probes (`version`, `config`)
        // run before the caller's bound applies, so they answer at once.
        let (res, dt) = with_fake_git(
            &root,
            "for a in \"$@\"; do case \"$a\" in status|diff) exec sleep 2;; esac; done; exit 0",
            || {
                let t = std::time::Instant::now();
                let res = stacked.unsynced_paths_within(std::time::Duration::from_millis(100));
                (res, t.elapsed())
            },
        );
        assert!(
            res.is_err(),
            "a git that cannot answer in time must be an Err"
        );
        assert!(
            dt < std::time::Duration::from_secs(1),
            "unsynced_paths_within(100ms) blocked {dt:?} on a slow git"
        );
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    /// 12: a lane never reads the cache entry's manifest: truncated, missing
    /// or empty, the lane still opens and serves the bytes it admitted.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_damaged_or_missing_cache_manifest_does_not_affect_an_admitted_lane() {
        let root = temp_repo_dir("atk12");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let entry = published_dir(&anchor, &lease);
        let manifest = entry.join("manifest.json");
        let good = fs::read(&manifest).unwrap();
        set_dir_mode(&entry, 0o755).unwrap();
        set_file_writable(&manifest).unwrap();
        let head_of = |lane: &Path| {
            StackedStore::open(lane)
                .expect("a lane does not read the cache manifest")
                .base_store()
                .latest_generation_head_sha()
                .unwrap()
        };
        let honest = head_of(&lane);
        fs::write(&manifest, &good[..good.len() / 2]).unwrap();
        assert_eq!(head_of(&lane), honest, "truncated manifest");
        fs::remove_file(&manifest).unwrap();
        assert_eq!(head_of(&lane), honest, "missing manifest");
        fs::write(&manifest, b"{}").unwrap();
        assert_eq!(head_of(&lane), honest, "empty manifest");
        fs::write(&manifest, vec![b' '; 2 << 20]).unwrap();
        assert_eq!(head_of(&lane), honest, "oversized manifest");
        let _ = remove_readonly_tree(&root);
    }

    /// 4: GC keeps the newest entry per donor and deletes the rest with no lease
    /// scan; a lane never loses its base because its source entry is collected.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn gc_keeps_the_newest_entry_per_donor_and_no_lane_loses_its_base() {
        let root = temp_repo_dir("atk4");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let lease_a = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        // donor advances: new commit, new generation
        fs::write(anchor.join("src/more.rs"), "pub fn more() {}\n").unwrap();
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "advance"]);
        index_tree(
            &anchor,
            &[
                "src/svc.go",
                "src/routes.ts",
                "src/limits.rs",
                "src/more.rs",
            ],
        );
        let lease_b = provision_stacked_worktree(&anchor, &lane_b).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        assert_ne!(
            published_dir(&anchor, &lease_a),
            published_dir(&anchor, &lease_b)
        );
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        // While lane_a holds a live lease on gen 1, Format-3 GC retains both gen 1 and gen 2.
        let rep = gc_unused_bases(&common).unwrap();
        assert!(rep.removed_generations.is_empty(), "{rep:?}");
        assert_eq!(rep.retained_generations, vec![1, 2], "{rep:?}");
        assert!(published_dir(&anchor, &lease_a).is_dir());
        assert!(published_dir(&anchor, &lease_b).is_dir());
        StackedStore::open(&lane_a).expect("lane-a kept its leased base after GC");
        StackedStore::open(&lane_b).expect("lane-b kept its base after GC");
        // Once lane_a is removed, GC expires its lease and reclaims gen 1 while keeping gen 2.
        run_git_ok(
            &anchor,
            &["worktree", "remove", "--force", lane_a.to_str().unwrap()],
        );
        let rep = gc_unused_bases(&common).unwrap();
        assert_eq!(rep.removed_expired_leases, 1, "{rep:?}");
        assert_eq!(rep.removed_generations, vec![1], "{rep:?}");
        assert_eq!(rep.retained_generations, vec![2], "{rep:?}");
        assert!(!published_dir(&anchor, &lease_a).exists());
        assert!(published_dir(&anchor, &lease_b).is_dir());
        StackedStore::open(&lane_b).expect("lane-b still opens after GC");
        // collecting again changes nothing
        let rep = gc_unused_bases(&common).unwrap();
        assert!(rep.removed_generations.is_empty(), "{rep:?}");
        let _ = remove_readonly_tree(&root);
    }

    /// 9: a store is placed before the lease is retired, so a lease that cannot
    /// be removed leaves a store beside a STALE lease: the lane is plain, and the
    /// next `open_if_leased_for_sync` retires the lease under the writer lock.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn materialize_with_an_unremovable_lease_leaves_a_stale_lease_the_next_sync_retires() {
        let root = temp_repo_dir("atk9");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        let canon = lane.canonicalize().unwrap();
        let lease = stack_lease_path(&canon);
        let ok = Command::new("chflags")
            .arg("uchg")
            .arg(&lease)
            .status()
            .unwrap()
            .success();
        assert!(ok, "chflags uchg");
        let res = stacked.materialize_seeded_store();
        let store_exists = store_path(&canon).exists();
        let lease_exists = lease.exists();
        // Not leased any more: the store beside the lease wins.
        let during = format!(
            "{:#}",
            StackedStore::open_if_leased(&lane).expect_err("a read refuses")
        );
        let _ = Command::new("chflags").arg("nouchg").arg(&lease).status();
        drop(stacked);
        assert!(res.is_ok(), "the store was placed: {res:?}");
        assert!(
            store_exists && lease_exists,
            "fixture: a store and a stale lease"
        );
        assert!(
            during.contains("devmap seed --sync-delta"),
            "a read names the recovery: {during}"
        );
        assert!(lease.exists(), "a read deletes nothing");
        assert!(matches!(
            StackedStore::open_if_leased_for_sync(&lane),
            Ok(SyncTarget::RetiredStaleLease)
        ));
        assert!(!lease.exists(), "the stale lease is retired");
        assert!(!stack_dir(&canon).exists(), "and so is the private base");
        assert!(!stack_delta_path(&canon).exists(), "and the delta");
        assert!(store_path(&canon).is_file(), "the store stays");
        let _ = remove_readonly_tree(&root);
    }

    /// 13 / FIX 3: an artifact-seed failure after the lease is written must not
    /// leave a leased lane behind a failed provision.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn provision_failure_leaves_no_lease() {
        let root = temp_repo_dir("atk13");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let src_graph = code_graph_path(anchor.canonicalize().unwrap());
        fs::create_dir_all(src_graph.parent().unwrap()).unwrap();
        fs::write(&src_graph, "{}").unwrap();
        let lane_graph = code_graph_path(lane.canonicalize().unwrap());
        // "graph is a file": the destination's parent directory cannot be created.
        let graph_parent = lane_graph.parent().unwrap().to_path_buf();
        fs::create_dir_all(graph_parent.parent().unwrap()).unwrap();
        fs::write(&graph_parent, "not a directory").unwrap();
        let res = provision_stacked_worktree(&anchor, &lane);
        let lease_exists = stack_lease_path(lane.canonicalize().unwrap()).exists();
        assert!(res.is_err(), "fixture: artifact seeding must have failed");
        eprintln!("attack_13 err: {:#}", res.as_ref().err().unwrap());
        assert!(
            !lease_exists,
            "provision returned Err ({:?}) but left a stack lease behind",
            res.err().map(|e| e.to_string())
        );
        let canon = lane.canonicalize().unwrap();
        assert!(
            !stack_dir(&canon).exists(),
            "a failed provision left a base"
        );
        let strays: Vec<_> = fs::read_dir(stack_dir(&canon).parent().unwrap())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("stack"))
            .collect();
        assert!(strays.is_empty(), "staging left behind: {strays:?}");
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn publish_replaces_an_entry_with_an_oversized_manifest_without_slurping_it() {
        let root = temp_repo_dir("big-manifest");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let lease = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let entry = published_dir(&anchor, &lease);
        make_tree_writable(&entry);
        fs::write(entry.join("manifest.json"), vec![b' '; 2 << 20]).unwrap();
        set_file_readonly(&entry.join("manifest.json")).unwrap();
        let err = read_base_manifest(&entry)
            .expect_err("a 2 MiB manifest must be refused, not slurped")
            .to_string();
        assert!(err.contains("larger than"), "unexpected error: {err}");
        let _ = publish_base_snapshot(&anchor).expect("the bad entry is replaced");
        provision_stacked_worktree(&anchor, &lane_b).expect("the bad entry is replaced");
        assert!(fs::metadata(entry.join("manifest.json")).unwrap().len() < 4096);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn materialize_refuses_a_tampered_csr_and_changes_nothing() {
        let root = temp_repo_dir("materialize-csr");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        // Tamper while the store is open: only the content check can catch it now.
        let base_dir = lease.base_dir();
        let csr = csr_path_for_store(base_dir.join("base.sqlite"));
        set_file_writable(&csr).unwrap();
        let mut bytes = fs::read(&csr).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&csr, &bytes).unwrap();
        set_file_readonly(&csr).unwrap();
        let err = stacked
            .materialize_seeded_store()
            .expect_err("a tampered CSR must not be copied into a standalone store")
            .to_string();
        assert!(err.contains("CSR sidecar"), "unexpected error: {err}");
        let canon = lane.canonicalize().unwrap();
        assert!(!store_path(&canon).exists(), "no store may be placed");
        assert!(stack_lease_path(&canon).is_file(), "the lease must remain");
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn provision_replaces_a_cache_entry_with_a_bad_sha_even_while_a_lane_stands_on_its_clone() {
        let root = temp_repo_dir("bad-sha");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let lease = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let entry = published_dir(&anchor, &lease);
        corrupt_last_byte(&entry.join("base.sqlite"));
        set_dir_mode(&entry, 0o555).unwrap();

        // In Format 3, the damaged shared blob is replaced for lane-b; lane-a
        // rechecks length and sha256, which the honest bytes pass.
        provision_stacked_worktree(&anchor, &lane_b).expect("a damaged entry is replaced");
        StackedStore::open(&lane_b).expect("the replacement base opens");
        StackedStore::open(&lane_a).expect("lane-a opens over the honest replacement");
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_missing_delta_reads_as_empty_and_only_a_sync_creates_it() {
        let root = temp_repo_dir("delta-lazy");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let canon = lane.canonicalize().unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        assert!(!stacked.delta_present());
        assert_eq!(stacked.status().unwrap().dirty_files, 0);
        assert!(
            !stack_delta_path(&canon).exists(),
            "open must not create it"
        );
        stacked.sync_worktree().unwrap();
        assert!(stack_delta_path(&canon).is_file(), "a sync creates it");
        drop(stacked);

        let again = StackedStore::open(&lane).unwrap();
        assert!(again.delta_present());
        assert_eq!(again.status().unwrap().dirty_files, 1);
        let _ = remove_readonly_tree(&root);
    }

    // ===================== attack round 2: identity of the base =====================
    //
    // These began as the round-2 attack's failing tests. Each now states the
    // behaviour the redesign guarantees: a lane serves the bytes it admitted at
    // provision, whatever another checkout does to the shared cache afterwards.

    /// A cache entry that looks honest (the honest manifest, verbatim) but holds
    /// another repository's `base.sqlite`.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    fn a2_impostor_dir(bases: &Path, entry: &Path, other: &Path) -> PathBuf {
        let imp_dir = bases.join("imp-dir");
        fs::create_dir_all(&imp_dir).unwrap();
        fs::copy(entry.join("manifest.json"), imp_dir.join("manifest.json")).unwrap();
        fs::copy(store_path(other), imp_dir.join("base.sqlite")).unwrap();
        set_file_readonly(&imp_dir.join("base.sqlite")).unwrap();
        set_file_readonly(&imp_dir.join("manifest.json")).unwrap();
        set_dir_mode(&imp_dir, 0o555).unwrap();
        imp_dir
    }

    #[cfg(all(feature = "parse", target_os = "macos"))]
    fn a2_swap(a: &Path, b: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let ca = std::ffi::CString::new(a.as_os_str().as_bytes()).unwrap();
        let cb = std::ffi::CString::new(b.as_os_str().as_bytes()).unwrap();
        // atomic exchange (RENAME_SWAP): the name never disappears
        unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_SWAP) == 0 }
    }

    /// 1a (deterministic): a lane reads the shared entry itself, so swapping it
    /// for an impostor makes the lane refuse until the honest one is back.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn a2_1a_dir_swap_of_the_shared_entry_is_refused_not_served() {
        let root = temp_repo_dir("a2-1a-sim");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let entry = published_dir(&anchor, &lease);
        let imp_dir = a2_impostor_dir(entry.parent().unwrap(), &entry, &other);

        let honest_head = StackedStore::open(&lane)
            .unwrap()
            .base_store()
            .latest_generation_head_sha()
            .unwrap();
        assert!(a2_swap(&entry, &imp_dir));
        let err = StackedStore::open(&lane)
            .expect_err("an impostor under the shared entry's name must be refused")
            .to_string();
        assert!(err.contains("replaced or modified"), "{err}");
        assert!(a2_swap(&entry, &imp_dir)); // swapped back
        let back = StackedStore::open(&lane).unwrap();
        assert_eq!(
            back.base_store().latest_generation_head_sha().unwrap(),
            honest_head
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 1a (real race): atomic dir exchange thread vs <=2000 opens of the real
    /// StackedStore::open. Two threads only.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn a2_1a_dir_swap_race_never_serves_the_impostor() {
        use std::sync::atomic::{AtomicBool, Ordering as AO};
        use std::sync::Arc;
        let root = temp_repo_dir("a2-1a-race");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let entry = published_dir(&anchor, &lease);
        let imp_dir = a2_impostor_dir(entry.parent().unwrap(), &entry, &other);
        let honest_head = {
            let s = StackedStore::open(&lane).unwrap();
            s.base_store().latest_generation_head_sha().unwrap()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, a, b) = (stop.clone(), entry.clone(), imp_dir.clone());
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(AO::Relaxed) {
                    if a2_swap(&a, &b) {
                        n += 1;
                    }
                    std::thread::yield_now();
                }
                n
            })
        };
        let (mut ok_honest, mut ok_imp, mut refused) = (0u32, 0u32, 0u32);
        let t = std::time::Instant::now();
        for _ in 0..2000 {
            if t.elapsed() > std::time::Duration::from_secs(60) {
                break;
            }
            match StackedStore::open(&lane) {
                Err(_) => refused += 1,
                Ok(s) => {
                    if s.base_store().latest_generation_head_sha().unwrap() == honest_head {
                        ok_honest += 1;
                    } else {
                        ok_imp += 1;
                    }
                }
            }
        }
        stop.store(true, AO::Relaxed);
        let swaps = swapper.join().unwrap();
        eprintln!(
            "a2_1a_race: honest={ok_honest} impostor={ok_imp} refused={refused} swaps={swaps}"
        );
        assert_eq!(
            ok_imp, 0,
            "impostor={ok_imp} (honest={ok_honest}, refused={refused}, swaps={swaps})"
        );
        // An open that met the impostor refused it.
        assert!(swaps > 0, "the entries were never exchanged");
        assert!(ok_honest + refused > 0);
        let _ = remove_readonly_tree(&root);
    }

    /// 1a (static, same-uid): an impostor entry whose manifest is self-consistent
    /// (sha recomputed from the impostor file) swapped in permanently. The lane
    /// refuses it; the next provision does not admit it and replaces it.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn a2_1a_static_forged_cache_entry_is_replaced_and_never_admitted() {
        let root = temp_repo_dir("a2-1a-static");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lane2 = add_lane(&anchor, &root, "lane-2");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let entry = published_dir(&anchor, &lease);
        let imp_dir = entry.with_file_name("imp-dir");
        fs::create_dir_all(&imp_dir).unwrap();
        fs::copy(store_path(&other), imp_dir.join("base.sqlite")).unwrap();
        set_file_readonly(&imp_dir.join("base.sqlite")).unwrap();
        let mut manifest: BaseManifest =
            serde_json::from_slice(&fs::read(entry.join("manifest.json")).unwrap()).unwrap();
        manifest.base_sqlite_sha256 = sha256_file_hex(&imp_dir.join("base.sqlite")).unwrap();
        manifest.csr_sha256 = None;
        fs::write(
            imp_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        set_dir_mode(&imp_dir, 0o555).unwrap();
        assert!(a2_swap(&entry, &imp_dir));

        let err = StackedStore::open(&lane)
            .expect_err("a forged entry must not be served")
            .to_string();
        assert!(err.contains("replaced or modified"), "{err}");

        let lease2 = provision_stacked_worktree(&anchor, &lane2)
            .expect("a forged entry is replaced by an honest publish");
        let s2 = StackedStore::open(&lane2).unwrap();
        assert!(
            symbol_names(&s2, "src/other_only.rs").is_empty(),
            "admitted the impostor's graph"
        );
        assert_eq!(lease2.head_sha, lease.head_sha);
        let _ = remove_readonly_tree(&root);
    }

    /// 1a (admission): the entry is swapped for a self-consistent impostor
    /// between publish and admission. `admit_shared_blob` refuses it.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn a2_provision_admission_refuses_an_impostor_swapped_in_after_publish() {
        let root = temp_repo_dir("a2-admit");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let (entry, manifest) = publish_base_snapshot(&anchor).unwrap();
        let key = BaseKey::of_manifest(&manifest).unwrap();
        let imp_dir = entry.with_file_name("imp-dir");
        fs::create_dir_all(&imp_dir).unwrap();
        fs::copy(store_path(&other), imp_dir.join("base.sqlite")).unwrap();
        set_file_readonly(&imp_dir.join("base.sqlite")).unwrap();
        // Same CSR as the donor's, so the impostor differs only in its graph and
        // admission reaches the key check rather than a missing file.
        fs::copy(entry.join(BASE_CSR), imp_dir.join(BASE_CSR)).unwrap();
        set_file_readonly(&imp_dir.join(BASE_CSR)).unwrap();
        let mut forged = manifest.clone();
        forged.base_sqlite_sha256 = sha256_file_hex(&imp_dir.join("base.sqlite")).unwrap();
        fs::write(
            imp_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&forged).unwrap(),
        )
        .unwrap();
        set_dir_mode(&imp_dir, 0o555).unwrap();
        // The swap lands after publish returned `entry` and before admission. The
        // key is checked first and refuses it; an impostor with the donor's own key
        // is `admission_refuses_changed_bytes_under_the_donors_own_key`.
        assert!(a2_swap(&entry, &imp_dir));
        // Held to the key publish computed (the entry's own manifest is never
        // read), the impostor's graph is refused.
        let err = match admit_shared_blob(&entry, &key, &manifest, None) {
            Ok(_) => panic!("an impostor swapped in after publish was admitted"),
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("generation"), "unexpected refusal: {err}");
        // Even when the sha is the impostor's own, its generation, HEAD and root
        // are not the donor's.
        let err = match admit_shared_blob(&entry, &key, &forged, None) {
            Ok(_) => panic!("an impostor with a self-consistent sha was admitted"),
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("generation"), "unexpected refusal: {err}");

        // A swap whose manifest still describes the honest bytes is refused too.
        assert!(a2_swap(&entry, &imp_dir));
        make_tree_writable(&imp_dir);
        fs::write(
            imp_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        set_file_readonly(&imp_dir.join("base.sqlite")).unwrap();
        set_file_readonly(&imp_dir.join(BASE_CSR)).unwrap();
        set_dir_mode(&imp_dir, 0o555).unwrap();
        assert!(a2_swap(&entry, &imp_dir));
        let err = match admit_shared_blob(&entry, &key, &manifest, None) {
            Ok(_) => {
                panic!("an entry whose manifest still describes the honest bytes was admitted")
            }
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("generation"), "unexpected refusal: {err}");
        let _ = remove_readonly_tree(&root);
    }

    /// 1b: reseal after a file-level swap away and back must be refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_1b_file_swap_away_and_back_with_reseal_is_refused() {
        let root = temp_repo_dir("a2-1b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        set_dir_mode(&base_dir, 0o755).unwrap();
        let sqlite = base_dir.join("base.sqlite");
        let hold = base_dir.join("hold.sqlite");
        fs::rename(&sqlite, &hold).unwrap();
        fs::rename(&hold, &sqlite).unwrap();
        match StackedStore::open(&lane) {
            Err(e) => {
                let m = format!("{e:#}");
                eprintln!("a2_1b refused: {m}");
                assert!(
                    m.contains("replaced or modified"),
                    "refused for another reason: {m}"
                );
            }
            Ok(_) => panic!("file swapped away and back: open accepted"),
        }
        let _ = remove_readonly_tree(&root);
    }

    /// 1c: the lane's `stack/` directory replaced by a symlink is refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_1c_symlinked_base_dir_is_refused() {
        let root = temp_repo_dir("a2-1c-sym");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_dir = lease.base_dir();
        make_tree_writable(&base_dir);
        let away = root.join("away-stack");
        fs::rename(&base_dir, &away).unwrap();
        std::os::unix::fs::symlink(&away, &base_dir).unwrap();
        match StackedStore::open(&lane) {
            Err(e) => {
                let text = format!("{e:#}");
                assert!(
                    text.contains("cannot open the lane's base directory"),
                    "{text}"
                );
                assert!(text.contains("devmap seed --stacked"), "{text}");
            }
            Ok(_) => panic!("a stack dir that is a symlink to a dir outside the lane was opened"),
        }
        let _ = remove_readonly_tree(&root);
    }

    /// 1c: `bases/` turned into a symlink after provision does not touch an
    /// admitted lane; provisioning through it is refused (no links followed).
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_1c_symlinked_cache_dir_does_not_affect_a_lane_and_is_refused_for_provision() {
        let root = temp_repo_dir("a2-1c-bases");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lane2 = add_lane(&anchor, &root, "lane-2");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let bases = bases_dir_of(&anchor);
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let moved = elsewhere.join("bases");
        fs::rename(&bases, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &bases).unwrap();
        // In Format 3, shared blobs live under bases/, so symlinked bases/
        // must be refused on both open and provision (no links followed).
        let open_err = StackedStore::open(&lane)
            .expect_err("opening through a symlinked bases/ must be refused");
        assert!(
            format!("{open_err:#}").contains("cannot open the lane's base directory"),
            "{open_err:#}"
        );
        let err = provision_stacked_worktree(&anchor, &lane2)
            .expect_err("provisioning through a symlinked bases/ must be refused");
        assert!(
            format!("{err:#}").contains("without following links"),
            "{err:#}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 1c: a lease can no longer name a base directory at all, so there is no
    /// lexical `..` to escape the cache with: a lease that carries one is refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_1c_lease_that_names_a_base_dir_is_refused_there_is_no_path_to_escape_with() {
        let root = temp_repo_dir("a2-1c-dotdot");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let lease_path = stack_lease_path(lane.canonicalize().unwrap());
        let mut l: serde_json::Value =
            serde_json::from_slice(&fs::read(&lease_path).unwrap()).unwrap();
        l["base_dir"] = serde_json::Value::String("/tmp/../outside/gen-1".into());
        fs::write(&lease_path, serde_json::to_vec_pretty(&l).unwrap()).unwrap();
        let err = StackedStore::open(&lane).expect_err("a lease naming a base_dir must be refused");
        assert!(
            format!("{err:#}").contains("invalid stack lease"),
            "{err:#}"
        );
    }

    /// Rewrite one top-level lease field and nothing else the base's stat
    /// identity covers: the lease file is not part of that identity.
    #[cfg(all(feature = "parse", unix))]
    fn tamper_lease_field(lane: &Path, field: &str, value: serde_json::Value) {
        let lease_path = stack_lease_path(lane.canonicalize().unwrap());
        let mut lease: serde_json::Value =
            serde_json::from_slice(&fs::read(&lease_path).unwrap()).unwrap();
        lease[field] = value;
        fs::write(&lease_path, serde_json::to_vec_pretty(&lease).unwrap()).unwrap();
    }

    /// A lease whose claim about the lane's base disagrees with what the base
    /// holds is refused at open, by field, with the recovery, through both
    /// readers of a lane's base (the CLI/hook store and the MCP engine's).
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lease_that_disagrees_with_its_base_is_refused_at_open_naming_the_field() {
        let root = temp_repo_dir("lease-claims");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_sqlite = lease.base_sqlite_path();
        let honest = fs::read(stack_lease_path(lane.canonicalize().unwrap())).unwrap();
        StackedStore::open(&lane).expect("fixture: the honest lease opens");
        open_lane_base_store(&base_sqlite).expect("fixture: the honest lease opens for MCP");

        let forged_head = "0123456789abcdef0123456789abcdef01234567";
        let cases = [
            ("generation_id", serde_json::json!(lease.generation_id + 41)),
            ("head_sha", serde_json::json!(forged_head)),
            (
                "source_repo_root",
                serde_json::json!("/nonexistent/some/other/repo"),
            ),
            // The root the store is opened with (the lane's own) must not stand in for the stored row.
            (
                "source_repo_root",
                serde_json::json!(lane.canonicalize().unwrap().to_string_lossy()),
            ),
        ];
        // Every (case, reader) pair is tried and the failures reported together,
        // so one run shows which fields and readers are unguarded.
        let mut unguarded = Vec::new();
        for (field, forged) in cases {
            fs::write(stack_lease_path(lane.canonicalize().unwrap()), &honest).unwrap();
            tamper_lease_field(&lane, field, forged.clone());
            let refusals = [
                ("StackedStore::open", StackedStore::open(&lane).map(drop)),
                (
                    "open_lane_base_store",
                    open_lane_base_store(&base_sqlite).map(drop),
                ),
            ];
            for (reader, outcome) in refusals {
                match outcome {
                    Ok(()) => unguarded.push(format!("{reader} accepted lease {field} = {forged}")),
                    Err(e) => {
                        let text = format!("{e:#}");
                        if !text.contains(&format!("lease {field}")) {
                            unguarded.push(format!("{reader} did not name {field}: {text}"));
                        }
                        if !text.contains("devmap seed --stacked") {
                            unguarded.push(format!("{reader} did not name the recovery: {text}"));
                        }
                    }
                }
            }
        }
        assert!(
            unguarded.is_empty(),
            "lease claims that were not refused: {unguarded:#?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A linked donor checkout may be moved or deleted after provision: the
    /// lane's base lives in the shared CAS store under common_git_dir, so the
    /// lease's root check must not need the donor's path.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lane_still_opens_after_its_donor_checkout_is_moved() {
        let root = temp_repo_dir("lease-donor-moved");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let donor = add_lane(&anchor, &root, "donor");
        index_tree(&donor, &["src/svc.go", "src/routes.ts", "src/limits.rs"]);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&donor, &lane).unwrap();
        fs::rename(&donor, root.join("donor-moved")).unwrap();
        assert!(
            !donor.exists(),
            "fixture: the donor is gone from its old path"
        );
        StackedStore::open(&lane).expect("a lane opens without its donor");
        let wt = lane.canonicalize().unwrap();
        let lease = StackLease::read_from(&stack_lease_path(&wt)).unwrap();
        open_lane_base_store(&lease.base_sqlite_path())
            .expect("the MCP reader opens without the donor");
        let _ = remove_readonly_tree(&root);
    }

    /// A base with no generation row holds nothing for the lease to claim: refused,
    /// not passed and not a panic. The lease's own stat identity is re-recorded so
    /// that only the claim check can refuse it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_base_with_no_generation_row_is_refused_at_open() {
        let root = temp_repo_dir("lease-empty-base");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let sqlite = lease.base_sqlite_path();
        let empty = root.join("empty.sqlite");
        drop(Store::open(&empty).unwrap());
        make_tree_writable(&lease.base_dir());
        set_file_writable(&sqlite).unwrap();
        fs::remove_file(&sqlite).unwrap();
        fs::copy(&empty, &sqlite).unwrap();
        set_file_readonly(&sqlite).unwrap();
        let file = File::open(&sqlite).unwrap();
        let record = file_record(&file, sha256_file_hex(&sqlite).unwrap()).unwrap();
        tamper_lease_field(&lane, "base", serde_json::to_value(&record).unwrap());
        let err = match StackedStore::open(&lane) {
            Err(e) => format!("{e:#}"),
            Ok(_) => panic!("a base with no generation row was opened"),
        };
        assert!(
            err.contains("lease generation_id is") && err.contains("the base holds None"),
            "the claim check must be what refuses an empty base: {err}"
        );
        assert!(err.contains("devmap seed --stacked"), "{err}");
        let _ = remove_readonly_tree(&root);
    }

    /// 6: a legacy manifest in the cache is replaced at once; provision does not
    /// refuse the same entry again and again.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_6_legacy_manifest_does_not_loop_on_the_same_refusal() {
        let root = temp_repo_dir("a2-6");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let lease = provision_stacked_worktree(&anchor, &lane_a).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let entry = published_dir(&anchor, &lease);
        let mp = entry.join("manifest.json");
        make_tree_writable(&entry);
        let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&mp).unwrap()).unwrap();
        // The v1 manifest's fields: unknown to this format, so it parses as legacy.
        v["base_sqlite_ctime_ns"] = serde_json::json!(1);
        v["format_version"] = serde_json::json!(1);
        fs::write(&mp, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        set_file_readonly(&mp).unwrap();
        set_dir_mode(&entry, 0o555).unwrap();
        assert!(
            read_base_manifest(&entry).is_err(),
            "fixture: the manifest is legacy"
        );
        let _ = publish_base_snapshot(&anchor)
            .expect("a legacy entry is replaced on the first publish, not refused");
        provision_stacked_worktree(&anchor, &lane_b)
            .expect("a legacy entry is replaced on the first provision, not refused");
        assert_eq!(
            read_base_manifest(&entry).unwrap().format_version,
            STACK_FORMAT_VERSION
        );
        let _ = remove_readonly_tree(&root);
    }

    /// 7: a worktree that cannot be verified (unmounted) is irrelevant to the
    /// replace path: its base is its own clone, which nothing else touches.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_7_replace_path_cannot_touch_an_unverifiable_lanes_base() {
        let root = temp_repo_dir("a2-7");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane1 = add_lane(&anchor, &root, "lane-1");
        let lane2 = add_lane(&anchor, &root, "lane-2");
        let lease = provision_stacked_worktree(&anchor, &lane1).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        corrupt_last_byte(&published_dir(&anchor, &lease).join("base.sqlite"));
        // lane-1 becomes unverifiable (unmounted)
        let away = root.join("lane-1.away");
        fs::rename(&lane1, &away).unwrap();
        provision_stacked_worktree(&anchor, &lane2).expect("the damaged entry is replaced");
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        gc_unused_bases(&common).expect("GC succeeds while lane-1 is away");
        fs::rename(&away, &lane1).unwrap();
        // In Format 3, replacing the corrupted shared blob changes its inode;
        // lane-1 rechecks length and sha256, which the honest bytes pass.
        let s = StackedStore::open(&lane1).expect("lane-1 opens over the honest replacement");
        assert!(!symbol_names(&s, "src/svc.go").is_empty());
        let _ = remove_readonly_tree(&root);
    }

    /// 4a: GC deletes every non-newest entry per donor with no lease scan, and a
    /// lane whose source entry is collected mid-lifecycle can still materialize
    /// the base it admitted.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_4a_gc_of_a_lanes_source_entry_does_not_break_its_materialize() {
        let root = temp_repo_dir("a2-4a");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lane_new = add_lane(&anchor, &root, "lane-new");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let old_entry = published_dir(&anchor, &lease);
        let mut stacked = StackedStore::open(&lane).unwrap();
        let admitted_head = stacked.base_store().latest_generation_head_sha().unwrap();
        // a newer generation of the same donor
        fs::write(anchor.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "second"]);
        index_tree(
            &anchor,
            &[
                "src/svc.go",
                "src/routes.ts",
                "src/limits.rs",
                "src/extra.rs",
            ],
        );
        let lease_new = provision_stacked_worktree(&anchor, &lane_new).unwrap();
        let _ = publish_base_snapshot(&anchor).unwrap();
        assert_ne!(published_dir(&anchor, &lease_new), old_entry);
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        // While `lane` holds a live Format-3 lease on gen 1, GC retains gen 1 so
        // `lane` can materialize cleanly.
        let report = gc_unused_bases(&common).unwrap();
        assert!(report.removed_generations.is_empty(), "{report:?}");
        assert_eq!(report.retained_generations, vec![1, 2], "{report:?}");
        assert!(old_entry.is_dir(), "leased entry is retained until retired");
        let path = stacked
            .materialize_seeded_store()
            .expect("the lane materializes its leased base");
        let promoted = Store::open_read_only(&path).unwrap();
        assert_eq!(
            promoted.latest_generation_head_sha().unwrap(),
            admitted_head
        );
        // Once materialized, `lane`'s lease is retired and GC reclaims gen 1.
        let report2 = gc_unused_bases(&common).unwrap();
        assert_eq!(report2.removed_generations, vec![1], "{report2:?}");
        assert!(!old_entry.exists(), "unreferenced older entry is collected");
        let _ = remove_readonly_tree(&root);
    }

    /// 4b: a store beside a lease means the lease is stale (a materialize was
    /// interrupted after placing the store). `open_if_leased` (a read) refuses
    /// and deletes nothing; `open_if_leased_for_sync` says "unstacked", retires the lease, the private
    /// base and the delta under the writer lock, and provision refuses a lane that has a store.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_4b_a_store_beside_a_stale_lease_is_refused_on_read_and_retired_by_sync() {
        let root = temp_repo_dir("a2-4b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let lease_bytes = fs::read(stack_lease_path(&wt)).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        let store = stacked.materialize_seeded_store().unwrap();
        drop(stacked);
        // The interrupted state: the store is placed, the lease is still there.
        fs::write(stack_lease_path(&wt), &lease_bytes).unwrap();
        fs::write(stack_delta_path(&wt), b"stale delta").unwrap();

        let err = provision_stacked_worktree(&anchor, &lane)
            .expect_err("provision refuses a lane that has a store")
            .to_string();
        assert!(err.contains("already has its own store"), "{err}");
        assert!(
            stack_lease_path(&wt).is_file(),
            "a refused provision changes nothing"
        );

        let read = format!(
            "{:#}",
            StackedStore::open_if_leased(&lane).expect_err("a read refuses")
        );
        assert!(read.contains("devmap seed --sync-delta"), "{read}");
        assert!(stack_lease_path(&wt).is_file(), "a read retires nothing");
        assert!(matches!(
            StackedStore::open_if_leased_for_sync(&lane),
            Ok(SyncTarget::RetiredStaleLease)
        ));
        assert!(
            !stack_lease_path(&wt).exists(),
            "the stale lease is retired"
        );
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        assert!(
            !lease_registry_path(&common, &wt).exists(),
            "the Format-3 lease registry entry is retired"
        );
        assert!(
            lease.base_dir().is_dir(),
            "the shared CAS blob is not deleted by retiring one lane"
        );
        assert!(!stack_delta_path(&wt).exists(), "and the delta");
        assert!(store.is_file(), "the store stays");
        let _ = remove_readonly_tree(&root);
    }

    /// 4c: a placement failure leaves the lane exactly as the call found it:
    /// lease, private base and delta intact, no partial store, no tombstone.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_4c_materialize_placement_failure_changes_nothing() {
        let root = temp_repo_dir("a2-4c");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        let wt = lane.canonicalize().unwrap();
        // placement fails: the target's parent holds a *directory* named like the
        // staged promote file, so the clone cannot create it.
        let target = store_path(&wt);
        let staged = sidecar_for_test(&target, &format!(".promote-{}", std::process::id()));
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("keep"), b"x").unwrap();
        let before_delta = stack_delta_path(&wt).exists();
        let r = stacked.materialize_seeded_store();
        eprintln!(
            "a2_4c: materialize -> {:?}",
            r.as_ref()
                .map(|p| p.display().to_string())
                .map_err(|e| format!("{e:#}"))
        );
        let err = format!(
            "{:#}",
            r.expect_err("materialize should fail with the staged path blocked")
        );
        assert!(
            err.contains("devmap seed --stacked --from"),
            "must name the recovery: {err}"
        );
        let lp = stack_lease_path(&wt);
        assert!(lp.is_file(), "lease removed");
        assert!(
            !lp.with_extension("json.materializing").exists(),
            "no tombstone is ever written"
        );
        assert!(
            stacked.lease().base_dir().join("base.sqlite").is_file(),
            "private base removed"
        );
        assert!(!target.exists(), "partial store left behind");
        assert_eq!(stack_delta_path(&wt).exists(), before_delta);
        let _ = fs::remove_dir_all(&staged);
        drop(stacked);
        StackedStore::open(&lane).expect("lane opens after the failed materialize");
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    fn sidecar_for_test(db: &Path, suffix: &str) -> PathBuf {
        let mut s = db.as_os_str().to_os_string();
        s.push(suffix);
        PathBuf::from(s)
    }

    /// 4d: the cache entry swapped (dir-level, same name) AFTER open, then
    /// materialize: the promoted writable store is a clone of the admitted file.
    #[cfg(all(feature = "parse", target_os = "macos"))]
    #[test]
    fn a2_4d_materialize_after_a_dir_swap_promotes_the_opened_base() {
        let root = temp_repo_dir("a2-4d");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let _ = fs::remove_file(csr_path_for_store(store_path(&anchor)));
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        assert!(
            lease.csr.is_none(),
            "fixture: a donor without a CSR sidecar"
        );
        let entry = published_dir(&anchor, &lease);
        let mut stacked = StackedStore::open(&lane).unwrap();
        let imp_dir = a2_impostor_dir(entry.parent().unwrap(), &entry, &other);
        assert!(a2_swap(&entry, &imp_dir));
        // Read before the materialize: it releases the base it promoted.
        let honest_head = stacked.base_store().latest_generation_head_sha().unwrap();
        let path = stacked
            .materialize_seeded_store()
            .expect("materialize clones the admitted file");
        let s = Store::open_read_only(&path).unwrap();
        let head = s.latest_generation_head_sha().unwrap();
        assert_eq!(head, honest_head, "materialized store holds the impostor's graph (head {head:?}) not the opened base's ({honest_head:?})");
        let _ = remove_readonly_tree(&root);
    }

    /// A lease with no CSR places a store by rename, which never runs the
    /// creation-time sidecar sweep: a `.csr` or `.artifacts.json` an earlier
    /// store left at the lane's path would be served beside the placed one.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn materializing_a_lease_without_a_csr_sweeps_the_stale_sidecars_at_the_lane_path() {
        let root = temp_repo_dir("materialize-sweeps-sidecars");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let _ = fs::remove_file(csr_path_for_store(store_path(&anchor)));
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        assert!(
            lease.csr.is_none(),
            "fixture: a donor without a CSR sidecar"
        );
        let target = store_path(lane.canonicalize().unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let stale_csr = csr_path_for_store(&target);
        fs::write(&stale_csr, b"a CSR an earlier store left").unwrap();
        // A symlinked sidecar is unlinked, never followed.
        let outside = root.join("outside.json");
        fs::write(&outside, b"not the lane's").unwrap();
        let stale_artifacts = devmap_store::seed::sidecar(&target, ".artifacts.json");
        std::os::unix::fs::symlink(&outside, &stale_artifacts).unwrap();
        // SQLite would replay a stale log into the placed store on first open.
        let stale_wal = devmap_store::seed::sidecar(&target, "-wal");
        fs::write(&stale_wal, b"a log an earlier store left").unwrap();
        let stale_journal = devmap_store::seed::sidecar(&target, "-journal");
        fs::write(&stale_journal, b"a journal an earlier store left").unwrap();
        let outside_shm = root.join("outside-shm");
        fs::write(&outside_shm, b"not the lane's either").unwrap();
        let stale_shm = devmap_store::seed::sidecar(&target, "-shm");
        std::os::unix::fs::symlink(&outside_shm, &stale_shm).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        let placed = stacked.materialize_seeded_store().unwrap();
        assert_eq!(placed, target);
        for stale in [&stale_wal, &stale_journal, &stale_shm] {
            assert!(
                fs::symlink_metadata(stale).is_err(),
                "{} survived beside the placed store",
                stale.display()
            );
        }
        assert_eq!(fs::read(&outside_shm).unwrap(), b"not the lane's either");
        assert!(
            fs::symlink_metadata(&stale_csr).is_err(),
            "the stale CSR survived beside the placed store"
        );
        assert!(
            fs::symlink_metadata(&stale_artifacts).is_err(),
            "the stale artifacts stamp survived beside the placed store"
        );
        assert_eq!(fs::read(&outside).unwrap(), b"not the lane's");
        let _ = remove_readonly_tree(&root);
    }

    /// 8: every byte written on a read path (open + status + queries) is listed.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_8_read_path_writes_no_byte() {
        fn snap(dir: &Path, out: &mut Vec<String>) {
            if let Ok(rd) = fs::read_dir(dir) {
                let mut es: Vec<_> = rd.flatten().collect();
                es.sort_by_key(|e| e.file_name());
                for e in es {
                    let p = e.path();
                    let m = fs::symlink_metadata(&p).unwrap();
                    use std::os::unix::fs::MetadataExt;
                    out.push(format!(
                        "{} len={} mtime={}.{} ctime={}.{}",
                        p.display(),
                        m.len(),
                        m.mtime(),
                        m.mtime_nsec(),
                        m.ctime(),
                        m.ctime_nsec()
                    ));
                    if m.is_dir() {
                        snap(&p, out);
                    }
                }
            }
        }
        let root = temp_repo_dir("a2-8");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let state = state_dir(&wt);
        let bases = bases_dir_of(&anchor);
        let mut before = Vec::new();
        snap(&state, &mut before);
        snap(&bases, &mut before);
        {
            let s = StackedStore::open(&lane).unwrap();
            let _ = s.status().unwrap();
            let _ = s.symbols_for_file("src/svc.go").unwrap();
            let _ = s.search_symbols("Helper", 5).unwrap();
            let mut mid = Vec::new();
            snap(&state, &mut mid);
            snap(&bases, &mut mid);
            let diff: Vec<_> = mid.iter().filter(|l| !before.contains(l)).collect();
            eprintln!("a2_8 (while open) changed/new: {diff:#?}");
            assert!(diff.is_empty(), "read path wrote while open: {diff:#?}");
        }
        let mut after = Vec::new();
        snap(&state, &mut after);
        snap(&bases, &mut after);
        let diff: Vec<_> = after.iter().filter(|l| !before.contains(l)).collect();
        eprintln!("a2_8 (after drop) changed/new: {diff:#?}");
        assert!(diff.is_empty(), "read path wrote: {diff:#?}");
        let _ = remove_readonly_tree(&root);
    }

    /// 8b: read-only open of a WAL delta in a read-only state dir.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_8b_open_in_a_read_only_state_dir_still_answers() {
        let root = temp_repo_dir("a2-8b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let cdir = stack_delta_path(&wt).parent().unwrap().to_path_buf();
        set_dir_mode(&cdir, 0o555).unwrap();
        let r = StackedStore::open(&lane);
        let dirty = r.as_ref().ok().map(|s| s.status().unwrap().dirty_files);
        set_dir_mode(&cdir, 0o755).unwrap();
        assert!(
            r.is_ok(),
            "read-only state dir: {:?}",
            r.err().map(|e| format!("{e:#}"))
        );
        assert_eq!(dirty, Some(1), "the delta must be read, not skipped");
        let _ = remove_readonly_tree(&root);
    }

    /// The hook's read budget as the hook passes it down (`POST_TOOL_BLAST_BUDGET`
    /// in devmap-cli); this crate names no deadline of its own, so the tests that
    /// model the hook carry the figure.
    #[cfg(all(feature = "parse", unix))]
    const HOOK_READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(400);

    /// Generous multiple of [`HOOK_READ_BUDGET`] a bounded open may take on a
    /// loaded host before the bound is judged broken. The 5 s default is the
    /// failure this guards against, so the limit sits well under it.
    #[cfg(all(feature = "parse", unix))]
    const HOOK_READ_SLACK: std::time::Duration = std::time::Duration::from_millis(2500);

    /// 5: a writer holds the delta exclusively while the hook's open+status run.
    /// A reader cannot read through that lock (the delta is deliberately in
    /// rollback-journal mode), so the open given the hook's budget must refuse
    /// with the typed `DeltaBusy` promptly instead of waiting out the 5 s default
    /// (card ft-983bd7bc). It may never answer with an empty or partial delta.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_5_open_and_status_stay_inside_the_hook_budget_while_a_writer_holds_the_delta() {
        let root = temp_repo_dir("a2-5");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let conn = rusqlite::Connection::open(stack_delta_path(&wt)).unwrap();
        let _: String = conn
            .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))
            .unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let t = std::time::Instant::now();
        let r = StackedStore::open_within(&lane, HOOK_READ_BUDGET);
        let st = r.as_ref().ok().map(|s| {
            s.status()
                .map(|x| x.dirty_files)
                .map_err(|e| format!("{e:#}"))
        });
        let took = t.elapsed();
        eprintln!(
            "a2_5: open={:?} status={:?} took={took:?}",
            r.as_ref().map(|_| "ok").map_err(|e| format!("{e:#}")),
            st
        );
        conn.execute_batch("ROLLBACK;").unwrap();
        assert!(
            took < HOOK_READ_SLACK,
            "open+status blocked {took:?} against the {HOOK_READ_BUDGET:?} hook budget"
        );
        match &r {
            Err(error) => assert!(
                error.downcast_ref::<devmap_store::DeltaBusy>().is_some(),
                "a refusal beside an exclusive writer must be the typed busy: {error:#}"
            ),
            Ok(_) => panic!("an exclusive writer cannot be read through"),
        }
        let _ = remove_readonly_tree(&root);
    }

    // ===================== the redesign's invariants =====================

    /// Open names nothing under `bases/`: delete the whole cache, replace its
    /// entry with a file, or corrupt it, and open and materialize still serve
    /// the bytes the lane admitted.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn open_and_materialize_serve_the_admitted_bytes_whatever_becomes_of_the_cache() {
        let root = temp_repo_dir("inv-open");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lanes: Vec<PathBuf> = ["a", "b", "c"]
            .iter()
            .map(|n| add_lane(&anchor, &root, n))
            .collect();
        let leases: Vec<StackLease> = lanes
            .iter()
            .map(|l| provision_stacked_worktree(&anchor, l).unwrap())
            .collect();
        let _ = publish_base_snapshot(&anchor).unwrap();
        let admitted_head = StackedStore::open(&lanes[0])
            .unwrap()
            .base_store()
            .latest_generation_head_sha()
            .unwrap();
        let entry = published_dir(&anchor, &leases[0]);

        // All 3 lanes share the exact same Format-3 CAS blob with zero per-lane copies.
        assert_eq!(leases[0].base_dir(), leases[1].base_dir());
        assert_eq!(leases[1].base_dir(), leases[2].base_dir());
        for lane in &lanes {
            assert!(!stack_dir(&lane.canonicalize().unwrap()).exists());
            let s = StackedStore::open(lane).expect("healthy shared blob opens");
            assert_eq!(
                s.base_store().latest_generation_head_sha().unwrap(),
                admitted_head
            );
        }
        // Materializing lane a promotes a standalone copy and leaves the shared blob intact for b & c.
        let mut a = StackedStore::open(&lanes[0]).unwrap();
        let path = a
            .materialize_seeded_store()
            .expect("materialize clones the shared blob");
        assert_eq!(
            Store::open_read_only(&path)
                .unwrap()
                .latest_generation_head_sha()
                .unwrap(),
            admitted_head
        );

        // Corrupting the shared blob causes Format-3 open to fail closed on stat identity.
        corrupt_last_byte(&entry.join("base.sqlite"));
        assert!(
            StackedStore::open(&lanes[1]).is_err(),
            "corrupted shared blob must be refused"
        );

        // Removing the shared blob directory also fails closed with recovery guidance.
        remove_readonly_tree(&entry).unwrap();
        fs::write(&entry, b"not a directory").unwrap();
        assert!(
            StackedStore::open(&lanes[1]).is_err(),
            "non-directory where blob was must be refused"
        );

        remove_readonly_tree(&bases_dir_of(&anchor)).unwrap();
        assert!(
            StackedStore::open(&lanes[2]).is_err(),
            "missing shared CAS store must be refused"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// The key says which build a store came from, not that its bytes are the
    /// published ones: a store changed after publish keeps generation, `HEAD`,
    /// root and epoch. Only the sha256 tells them apart, for the CSR as well.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn admission_refuses_changed_bytes_under_the_donors_own_key() {
        let root = temp_repo_dir("admit-same-key");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let (entry, manifest) = publish_base_snapshot(&anchor).unwrap();
        let key = BaseKey::of_manifest(&manifest).unwrap();
        let admit = || {
            admit_shared_blob(&entry, &key, &manifest, None)
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
        };
        admit().expect("an honest entry is admitted");

        let sqlite = entry.join(BASE_SQLITE);
        let honest = fs::read(&sqlite).unwrap();
        make_tree_writable(&entry);
        set_file_writable(&sqlite).unwrap();
        {
            let conn = rusqlite::Connection::open(&sqlite).unwrap();
            conn.execute_batch("CREATE TABLE planted (x);").unwrap();
        }
        set_file_readonly(&sqlite).unwrap();
        // The changed store still answers for the donor's key.
        let store = Store::open_immutable_snapshot(&sqlite, None).unwrap();
        check_store_holds_key(&store, &key, "the changed store").expect("the key still matches");
        drop(store);
        let err = admit().expect_err("changed bytes under the donor's key were admitted");
        assert!(
            err.contains("base.sqlite of") && err.contains("sha256 check"),
            "{err}"
        );

        set_file_writable(&sqlite).unwrap();
        fs::write(&sqlite, &honest).unwrap();
        set_file_readonly(&sqlite).unwrap();
        let csr = entry.join(BASE_CSR);
        set_file_readonly(&csr).unwrap();
        admit().expect("the published bytes are admitted again");

        assert!(manifest.csr_sha256.is_some(), "the fixture publishes a CSR");
        let mut bytes = fs::read(&csr).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        set_file_writable(&csr).unwrap();
        fs::write(&csr, &bytes).unwrap();
        set_file_readonly(&csr).unwrap();
        let err = admit().expect_err("a changed CSR was admitted");
        assert!(
            err.contains("base.sqlite.csr of") && err.contains("sha256 check"),
            "{err}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Hashing reads the whole base, so a lane does it before it takes the bases
    /// lock: under the lock, lanes set up together would hash one after another
    /// and the last ones would run out of [`BASES_LOCK_WAIT`].
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lane_hashes_a_published_base_without_holding_the_bases_lock() {
        let root = temp_repo_dir("hash-unlocked");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let first = add_lane(&anchor, &root, "lane-1");
        let second = add_lane(&anchor, &root, "lane-2");
        let lease = provision_stacked_worktree(&anchor, &first).unwrap();

        HASHED_BYTES.with(|hashed| hashed.set((0, 0)));
        let again = provision_stacked_worktree(&anchor, &second).unwrap();
        let (locked, free) = HASHED_BYTES.with(std::cell::Cell::get);
        assert_eq!(again.base, lease.base, "both lanes stand on one base");
        let csr = again.csr.as_ref().expect("the fixture publishes a CSR");
        assert_eq!(free, again.base.len + csr.len, "each file is hashed once");
        assert_eq!(locked, 0, "bytes were hashed under the bases lock");
        let _ = remove_readonly_tree(&root);
    }

    /// A hash made without the lock speaks for the file it read, not for the one
    /// admission finds: the same bytes in place are not read again, changed bytes
    /// of the same length are.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn an_earlier_hash_does_not_admit_bytes_changed_after_it() {
        let root = temp_repo_dir("hash-stale");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let (entry, manifest) = publish_base_snapshot(&anchor).unwrap();
        let key = BaseKey::of_manifest(&manifest).unwrap();
        let common = registered_common_git_dir(&anchor.canonicalize().unwrap()).unwrap();
        let hashed = hash_pointed_base(&common, &key.source_repo_root).expect("the base is hashed");
        let admit = |hashed: &AdmittedBase| {
            HASHED_BYTES.with(|bytes| bytes.set((0, 0)));
            let admitted = admit_shared_blob(&entry, &key, &manifest, Some(hashed));
            let (locked, free) = HASHED_BYTES.with(std::cell::Cell::get);
            (admitted.map_err(|e| format!("{e:#}")), locked + free)
        };
        let (admitted, read) = admit(&hashed);
        assert_eq!(admitted.unwrap(), hashed);
        assert_eq!(read, 0, "an unchanged base was hashed twice");

        // Byte 80 of a SQLite header is reserved: the changed store still opens.
        for name in [BASE_CSR, BASE_SQLITE] {
            let path = entry.join(name);
            let mut bytes = fs::read(&path).unwrap();
            bytes[80] ^= 1;
            make_tree_writable(&entry);
            set_file_writable(&path).unwrap();
            fs::write(&path, &bytes).unwrap();
            for sealed in [BASE_SQLITE, BASE_CSR] {
                set_file_readonly(&entry.join(sealed)).unwrap();
            }
            let (admitted, _) = admit(&hashed);
            let err = admitted.expect_err("changed bytes were admitted on an earlier hash");
            assert!(
                err.contains(&format!("{name} of")) && err.contains("sha256 check"),
                "{name}: {err}"
            );
            assert!(
                hash_pointed_base(&common, &key.source_repo_root).is_none(),
                "{name}: wrong bytes were given a record"
            );
        }
        let _ = remove_readonly_tree(&root);
    }

    /// Admission is through descriptors: an entry that is writable, carries a
    /// SQLite sidecar, or has a CSR its manifest does not record is refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn admission_refuses_a_writable_entry_a_sidecar_and_an_unrecorded_csr() {
        let root = temp_repo_dir("inv-admit");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let (entry, manifest) = publish_base_snapshot(&anchor).unwrap();
        let key = BaseKey::of_manifest(&manifest).unwrap();
        let admit = || {
            admit_shared_blob(&entry, &key, &manifest, None)
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
        };
        admit().expect("an honest entry is admitted");
        let admitted = fs::metadata(entry.join("base.sqlite")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                admitted.permissions().mode() & 0o777,
                0o444,
                "the shared blob is 0444"
            );
        }

        make_tree_writable(&entry);
        set_file_writable(&entry.join("base.sqlite")).unwrap();
        let err = admit().expect_err("a writable base.sqlite is refused");
        assert!(err.contains("writable"), "{err}");
        set_file_readonly(&entry.join("base.sqlite")).unwrap();

        fs::write(entry.join("base.sqlite-wal"), b"x").unwrap();
        let err = admit().expect_err("a sidecar is refused");
        assert!(err.contains("base.sqlite-wal"), "{err}");
        fs::remove_file(entry.join("base.sqlite-wal")).unwrap();

        let csr = entry.join("base.sqlite.csr");
        if csr.exists() {
            fs::remove_file(&csr).unwrap();
            let err =
                admit().expect_err("a CSR the manifest records but the entry lacks is refused");
            assert!(err.contains("csr"), "{err}");
        }
        let _ = remove_readonly_tree(&root);
    }

    /// A v1 lease named a shared base that lanes no longer read: it is refused
    /// with the exact recovery command, by `open`, `read_from` and
    /// `open_if_leased`, and re-provisioning replaces it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_v1_lease_is_refused_with_the_recovery_command_and_reprovision_replaces_it() {
        let root = temp_repo_dir("inv-v1");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let wt = lane.canonicalize().unwrap();
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let lease_path = stack_lease_path(&wt);
        let v1 = serde_json::json!({
            "format_version": 1,
            "generation_id": 1,
            "base_dir": "/somewhere/bases/gen-1-aaaaaaaaaaaa-bbbbbbbb",
            "worktree_root": wt,
            "leased_at_unix_ms": 1,
            "rebases_after_dirty_files": 250,
            "rebases_after_delta_bytes": 16777216,
        });
        fs::write(&lease_path, serde_json::to_vec_pretty(&v1).unwrap()).unwrap();
        for err in [
            format!(
                "{:#}",
                StackedStore::open(&lane).expect_err("v1 must be refused")
            ),
            format!(
                "{:#}",
                StackLease::read_from(&lease_path).expect_err("v1 must be refused")
            ),
            format!(
                "{:#}",
                StackedStore::open_if_leased(&lane).expect_err("v1 must be refused")
            ),
        ] {
            assert!(err.contains("format 1"), "{err}");
            assert!(
                err.contains("devmap seed --stacked --from <donor checkout>")
                    && err.contains(&lease_path.display().to_string()),
                "the refusal must name the exact recovery command: {err}"
            );
        }
        provision_stacked_worktree(&anchor, &lane).expect("re-provisioning replaces a v1 lease");
        let s = StackedStore::open(&lane).unwrap();
        assert_eq!(s.lease().format_version, STACK_FORMAT_VERSION);
        assert_eq!(STACK_FORMAT_VERSION, 3);
        let _ = remove_readonly_tree(&root);
    }

    /// Every error that can strand a lane names its recovery: a missing private
    /// base, a lease for another lane and a corrupt lease.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn errors_that_strand_a_lane_name_the_recovery_command() {
        let root = temp_repo_dir("inv-hint");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let wt = lane.canonicalize().unwrap();
        let hint = "devmap seed --stacked --from <donor checkout>";

        // A private base that became writable strands the lane too.
        set_file_writable(&lease.base_sqlite_path()).unwrap();
        let err = format!(
            "{:#}",
            StackedStore::open(&lane).expect_err("a writable base")
        );
        assert!(err.contains("writable") && err.contains(hint), "{err}");
        set_file_readonly(&lease.base_sqlite_path()).unwrap();

        make_tree_writable(&lease.base_dir());
        fs::remove_file(lease.base_sqlite_path()).unwrap();
        let err = format!(
            "{:#}",
            StackedStore::open(&lane).expect_err("a missing base")
        );
        assert!(err.contains(hint), "{err}");
        remove_readonly_tree(&lease.base_dir()).unwrap();
        let err = format!(
            "{:#}",
            StackedStore::open(&lane).expect_err("a missing stack dir")
        );
        assert!(err.contains(hint), "{err}");

        fs::write(stack_lease_path(&wt), b"{corrupt").unwrap();
        let err = format!(
            "{:#}",
            StackedStore::open(&lane).expect_err("a corrupt lease")
        );
        assert!(err.contains(hint), "{err}");

        provision_stacked_worktree(&anchor, &lane).expect("the named command recovers the lane");
        StackedStore::open(&lane).unwrap();
        let _ = remove_readonly_tree(&root);
    }

    /// The MCP engine opens the lane's base through the same lease-checked path
    /// as `StackedStore::open`: an honest base opens, a swapped one is refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn the_mcp_engines_base_open_checks_the_lease_identity() {
        let root = temp_repo_dir("inv-mcp");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base = lease.base_sqlite_path();
        let store = open_lane_base_store(&base).expect("an honest lane base opens");
        assert_eq!(
            store.latest_generation_head_sha().unwrap().as_deref(),
            Some(lease.head_sha.as_str())
        );
        drop(store);
        make_tree_writable(&lease.base_dir());
        // A same-content copy under another inode opens via sha256 + length verification.
        let migrated = lease.base_dir().join("migrated.sqlite");
        fs::copy(&base, &migrated).unwrap();
        set_file_readonly(&migrated).unwrap();
        set_file_writable(&base).unwrap();
        fs::rename(&migrated, &base).unwrap();
        let reopened = open_lane_base_store(&base)
            .expect("a same-content copied base opens after inode change");
        drop(reopened);

        // A modified file under another inode is refused (sha256 mismatch).
        let impostor = lease.base_dir().join("impostor.sqlite");
        let mut bytes = fs::read(&base).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&impostor, &bytes).unwrap();
        set_file_readonly(&impostor).unwrap();
        set_file_writable(&base).unwrap();
        fs::rename(&impostor, &base).unwrap();
        let Err(err) = open_lane_base_store(&base) else {
            panic!("a tampered base is refused")
        };
        let err = format!("{err:#}");
        assert!(err.contains("replaced or modified"), "{err}");
        // A path that is not a lane's stack/base.sqlite has no lease to check.
        assert!(open_lane_base_store(&root.join("nowhere/base.sqlite")).is_err());
        let _ = remove_readonly_tree(&root);
    }

    /// The lease records what was admitted: sha256 of the clone, its identity,
    /// the donor's generation, `HEAD` and root; and the clone is 0444.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn the_lease_records_what_was_admitted() {
        let root = temp_repo_dir("inv-lease");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        assert_eq!(lease.head_sha, git_head(&anchor));
        assert_eq!(
            lease.source_repo_root,
            anchor.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(
            lease.base.sha256,
            sha256_file_hex(&lease.base_sqlite_path()).unwrap()
        );
        assert_eq!(
            lease.base.len,
            fs::metadata(lease.base_sqlite_path()).unwrap().len()
        );
        let csr = lease
            .csr
            .as_ref()
            .expect("the fixture donor has a CSR sidecar");
        assert_eq!(
            csr.sha256,
            sha256_file_hex(&csr_path_for_store(lease.base_sqlite_path())).unwrap()
        );
        let on_disk =
            StackLease::read_from(&stack_lease_path(lane.canonicalize().unwrap())).unwrap();
        assert_eq!(on_disk, lease);
        let _ = remove_readonly_tree(&root);
    }

    /// FIX-C: the production writer (`DeltaStore`, rollback-journal mode) commits
    /// in a loop while a reader opens and asks status, as the hook does. A reader
    /// is blocked only while a commit holds PENDING/EXCLUSIVE; a reader that waits
    /// out the 5 s default can be starved for the whole wait (CI measured 4.74 s).
    /// Given the hook's budget, every attempt is either a correct read or the typed
    /// `DeltaBusy` and none outlasts a generous multiple of that budget (card
    /// ft-983bd7bc).
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a2_5b_a_committing_writer_in_rollback_mode_stays_inside_the_hook_read_budget() {
        let root = temp_repo_dir("a2-5b");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let delta_path = stack_delta_path(&wt);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let committed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer = {
            let stop = Arc::clone(&stop);
            let committed = Arc::clone(&committed);
            std::thread::spawn(move || {
                let delta = DeltaStore::open(&delta_path).unwrap();
                let mut commits = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    delta
                        .tombstone_file(
                            &format!("src/w_{}.rs", commits % 64),
                            "CAS_TOMBSTONE",
                            commits,
                        )
                        .unwrap();
                    commits += 1;
                    committed.store(commits, std::sync::atomic::Ordering::SeqCst);
                }
                commits
            })
        };
        // The reads go on for at least three seconds and until the writer has
        // committed more than ten times, so on a loaded host, where the writer
        // can manage fewer commits than that in three seconds, the opens still
        // race that many commits instead of the fixture failing. The deadline
        // only bounds a writer that never gets there.
        let min_commits = 11u64;
        let deadline = std::time::Duration::from_secs(120);
        let mut worst = std::time::Duration::ZERO;
        let began = std::time::Instant::now();
        let (mut opens, mut reads, mut busy) = (0u32, 0u32, 0u32);
        while began.elapsed() < std::time::Duration::from_secs(3)
            || committed.load(std::sync::atomic::Ordering::SeqCst) < min_commits
        {
            if began.elapsed() > deadline || writer.is_finished() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let outcome = writer.join();
                panic!(
                    "fixture: the writer committed {} of {min_commits} times in {:?}; writer: {outcome:?}",
                    committed.load(std::sync::atomic::Ordering::SeqCst),
                    began.elapsed()
                );
            }
            let t = std::time::Instant::now();
            match StackedStore::open_within(&lane, HOOK_READ_BUDGET) {
                Ok(s) => {
                    let st = s.status().expect("status beside a committing writer");
                    // The lane's own edit (1 row) is committed before the writer
                    // starts; the writer adds at most 64 distinct paths. A read
                    // never sees fewer than the committed baseline.
                    assert!(
                        (1..=65).contains(&st.dirty_files),
                        "a read beside a committing writer must hold at least the committed delta: {} dirty file(s)",
                        st.dirty_files
                    );
                    reads += 1;
                }
                Err(error) => {
                    assert!(
                        error.downcast_ref::<devmap_store::DeltaBusy>().is_some(),
                        "a refusal beside a committing writer must be the typed busy: {error:#}"
                    );
                    busy += 1;
                }
            }
            worst = worst.max(t.elapsed());
            opens += 1;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let commits = writer.join().unwrap();
        eprintln!(
            "a2_5b: {opens} opens ({reads} read, {busy} busy) against {commits} commits, worst open+status {worst:?}"
        );
        assert!(commits > 10, "fixture: the writer committed ({commits})");
        assert!(
            worst < HOOK_READ_SLACK,
            "open+status took {worst:?} beside a committing writer (hook read budget {HOOK_READ_BUDGET:?})"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// FIX-A at the lane: an interrupted delta writer's hot journal makes every
    /// read refuse with the cause and `devmap seed --sync-delta`, and that
    /// command (a writable open first) recovers the lane.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_hot_delta_journal_refuses_reads_and_sync_delta_recovers_the_lane() {
        let root = temp_repo_dir("hotjournal");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        {
            let mut s = StackedStore::open(&lane).unwrap();
            s.sync_worktree().unwrap();
        }
        let wt = lane.canonicalize().unwrap();
        let delta = stack_delta_path(&wt);
        // A writer killed mid-commit: copy the db and its journal while a
        // spilling transaction is open, then put the copies in place.
        let live = root.join("live.sqlite");
        fs::copy(&delta, &live).unwrap();
        let mut conn = rusqlite::Connection::open(&live).unwrap();
        conn.execute_batch("PRAGMA cache_size = 1;").unwrap();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        for i in 0..400 {
            tx.execute(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, 'x', 1, ?2, 1)",
                rusqlite::params![format!("src/spill_{i}.rs"), "y".repeat(2000)],
            )
            .unwrap();
        }
        fs::copy(&live, &delta).unwrap();
        fs::copy(
            root.join("live.sqlite-journal"),
            delta.with_file_name("delta.sqlite-journal"),
        )
        .unwrap();
        drop(tx);
        drop(conn);

        let err = format!(
            "{:#}",
            StackedStore::open(&lane).expect_err("a hot journal refuses reads")
        );
        assert!(
            err.contains("hot rollback journal") && err.contains("devmap seed --sync-delta"),
            "{err}"
        );
        let SyncTarget::Lane(mut s) =
            StackedStore::open_if_leased_for_sync(&lane).expect("sync --sync-delta opens the lane")
        else {
            panic!("the lane is leased");
        };
        s.sync_worktree().unwrap();
        drop(s);
        StackedStore::open(&lane).expect("the lane reads again after the sync");
        let _ = remove_readonly_tree(&root);
    }

    // ===================== attack round 3 =====================

    #[cfg(all(feature = "parse", unix))]
    fn a3_lane(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_repo_dir(tag);
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        (root, anchor, lane)
    }

    #[cfg(all(feature = "parse", unix))]
    fn a3_sync(lane: &Path) {
        let mut s = StackedStore::open(lane).unwrap();
        s.sync_worktree().unwrap();
    }

    /// A delta db plus a hot journal copied while a spilling transaction was
    /// open (a writer killed mid-commit), written to `dir/{delta.sqlite,delta.sqlite-journal}`.
    #[cfg(all(feature = "parse", unix))]
    fn a3_hot_delta(dir: &Path, tag: &str, committed_rows: usize) -> (PathBuf, PathBuf) {
        let src = dir.join(format!("src-{tag}"));
        fs::create_dir_all(&src).unwrap();
        {
            let w = DeltaStore::open(src.join("delta.sqlite")).unwrap();
            for i in 0..committed_rows {
                w.tombstone_file(&format!("src/{tag}_{i}.rs"), "CAS_TOMBSTONE", 1)
                    .unwrap();
            }
        }
        let mut conn = rusqlite::Connection::open(src.join("delta.sqlite")).unwrap();
        conn.execute_batch("PRAGMA cache_size = 1;").unwrap();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        for i in 0..400 {
            tx.execute(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, 'x', 1, ?2, 1)",
                rusqlite::params![format!("src/spill_{tag}_{i}.rs"), "y".repeat(2000)],
            )
            .unwrap();
        }
        let db = dir.join(format!("{tag}.sqlite"));
        let jr = dir.join(format!("{tag}.sqlite-journal"));
        fs::copy(src.join("delta.sqlite"), &db).unwrap();
        fs::copy(src.join("delta.sqlite-journal"), &jr).unwrap();
        drop(tx);
        drop(conn);
        (db, jr)
    }

    /// Dirty-file count a lane reports, or the refusal.
    #[cfg(all(feature = "parse", unix))]
    fn a3_dirty(lane: &Path) -> Result<usize, String> {
        StackedStore::open(lane)
            .and_then(|s| s.status())
            .map(|st| st.dirty_files)
            .map_err(|e| format!("{e:#}"))
    }

    /// A committed rename: `git diff --name-only` (rename detection on) lists
    /// only the new path, so the old path never reaches the delta and the base
    /// keeps serving the deleted file's symbols.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_committed_rename_does_not_leave_the_old_path_in_the_answer() {
        let (root, _anchor, lane) = a3_lane("a3-rename");
        run_git_ok(&lane, &["mv", "src/svc.go", "src/svc2.go"]);
        run_git_ok(&lane, &["commit", "-m", "rename"]);
        a3_sync(&lane);
        let s = StackedStore::open(&lane).unwrap();
        assert!(
            !symbol_names(&s, "src/svc2.go").is_empty(),
            "the new path is indexed"
        );
        let old = symbol_names(&s, "src/svc.go");
        assert!(
            old.is_empty(),
            "src/svc.go no longer exists but the answer still lists {old:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A second edit of a path the delta already holds is not reported as
    /// unsynced, and the delta serves the first edit's symbols.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_second_edit_of_a_synced_path_is_reported_as_unsynced() {
        let (root, _anchor, lane) = a3_lane("a3-second-edit");
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\nfunc EditedOne() {}\n",
        )
        .unwrap();
        a3_sync(&lane);
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\nfunc EditedTwo() {}\n",
        )
        .unwrap();
        let s = StackedStore::open(&lane).unwrap();
        let names = symbol_names(&s, "src/svc.go");
        let unsynced = s.unsynced_paths().unwrap();
        assert!(
            names.contains(&"EditedTwo".to_string()) || unsynced.contains("src/svc.go"),
            "serves {names:?} for a file whose content is EditedTwo, and unsynced_paths={unsynced:?} is silent"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A revert after a sync (git checkout) leaves the delta serving the edit.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_revert_after_a_sync_is_reported_or_answered() {
        let (root, _anchor, lane) = a3_lane("a3-revert");
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\nfunc EditedOne() {}\n",
        )
        .unwrap();
        a3_sync(&lane);
        run_git_ok(&lane, &["checkout", "--", "src/svc.go"]);
        let s = StackedStore::open(&lane).unwrap();
        let names = symbol_names(&s, "src/svc.go");
        let unsynced = s.unsynced_paths().unwrap();
        assert!(
            !names.contains(&"EditedOne".to_string()) || unsynced.contains("src/svc.go"),
            "serves the reverted edit {names:?}; unsynced_paths={unsynced:?} is silent"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A new untracked file that was synced and then removed: git no longer
    /// reports it, so the delta row is stale until the next sync clears it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_synced_file_removed_afterwards_is_unsynced_then_cleared() {
        let (root, _anchor, lane) = a3_lane("a3-ghost");
        fs::write(
            lane.join("src/ghost.go"),
            "package svc\n\nfunc Ghost() {}\n",
        )
        .unwrap();
        a3_sync(&lane);
        fs::remove_file(lane.join("src/ghost.go")).unwrap();
        let mut s = StackedStore::open(&lane).unwrap();
        assert!(
            s.unsynced_paths().unwrap().contains("src/ghost.go"),
            "the stale row is reported"
        );
        s.sync_worktree().unwrap();
        let s = StackedStore::open(&lane).unwrap();
        assert!(
            symbol_names(&s, "src/ghost.go").is_empty(),
            "the removed file's symbols are served"
        );
        assert!(s.unsynced_paths().unwrap().is_empty());
        let _ = remove_readonly_tree(&root);
    }

    /// A hot journal that belongs to a different database: the recovery the
    /// refusal prints replays foreign pages into this lane's delta.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    #[ignore = "carded ft-983bd7bc: a foreign hot journal planted in the lane's own state dir is outside the stated threat model (lead ruling, fix round 5)"]
    fn a3_a_journal_for_a_different_db_is_not_replayed_into_the_lanes_delta() {
        let (root, _anchor, lane) = a3_lane("a3-foreign-journal");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let before = a3_dirty(&lane).unwrap();
        let (_foreign_db, foreign_journal) = a3_hot_delta(&root, "foreign", 7);
        fs::copy(
            &foreign_journal,
            stack_delta_path(&wt).with_file_name("delta.sqlite-journal"),
        )
        .unwrap();
        let read = a3_dirty(&lane);
        eprintln!("a3 foreign journal: read before recovery -> {read:?}");
        let recovered = StackedStore::open_if_leased_for_sync(&lane)
            .map(|o| matches!(o, SyncTarget::Lane(_)))
            .map_err(|e| format!("{e:#}"));
        eprintln!("a3 foreign journal: recovery -> {recovered:?}");
        let after = a3_dirty(&lane);
        eprintln!("a3 foreign journal: before={before} after={after:?}");
        assert!(
            after == Ok(before) || after.is_err(),
            "the lane's delta was replaced by a foreign db's rows: {after:?} (was {before})"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A truncated hot journal, at several cut points.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_truncated_hot_journal_is_refused_or_recovers_to_the_committed_state() {
        for cut in [1u64, 12, 28, 512, 4096, u64::MAX] {
            let (root, _anchor, lane) = a3_lane(&format!("a3-trunc-{}", cut.min(99999)));
            fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
            a3_sync(&lane);
            let wt = lane.canonicalize().unwrap();
            let delta = stack_delta_path(&wt);
            let (db, jr) = a3_hot_delta(&root, "hot", 1);
            fs::copy(&db, &delta).unwrap();
            let len = fs::metadata(&jr).unwrap().len();
            let keep = if cut == u64::MAX {
                len / 2
            } else {
                cut.min(len)
            };
            let bytes = fs::read(&jr).unwrap();
            fs::write(
                delta.with_file_name("delta.sqlite-journal"),
                &bytes[..keep as usize],
            )
            .unwrap();
            let read = a3_dirty(&lane);
            let recovered = StackedStore::open_if_leased_for_sync(&lane)
                .map(|o| matches!(o, SyncTarget::Lane(_)))
                .map_err(|e| format!("{e:#}"));
            let after = a3_dirty(&lane);
            eprintln!("a3 truncated cut={cut} keep={keep}/{len}: read={read:?} recovery={recovered:?} after={after:?}");
            // the committed delta had exactly the rows a3_hot_delta wrote (1)
            assert!(
                read.is_err() || read == Ok(1),
                "cut {cut}: read answered {read:?}"
            );
            assert!(
                after == Ok(1),
                "cut {cut}: after recovery the lane reports {after:?}, not the committed 1"
            );
            let _ = remove_readonly_tree(&root);
        }
    }

    /// A journal that is a symlink to a hot journal elsewhere.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_symlinked_journal_is_neither_followed_nor_modified() {
        let (root, _anchor, lane) = a3_lane("a3-symlink-journal");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let before = a3_dirty(&lane).unwrap();
        let (_db, foreign) = a3_hot_delta(&root, "outside", 5);
        let outside = root.join("outside-journal");
        fs::copy(&foreign, &outside).unwrap();
        let outside_bytes = fs::read(&outside).unwrap();
        let link = stack_delta_path(&wt).with_file_name("delta.sqlite-journal");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let read = a3_dirty(&lane);
        let recovered = StackedStore::open_if_leased_for_sync(&lane)
            .map(|o| matches!(o, SyncTarget::Lane(_)))
            .map_err(|e| format!("{e:#}"));
        let after = a3_dirty(&lane);
        eprintln!("a3 symlink journal: read={read:?} recovery={recovered:?} after={after:?} before={before}");
        assert_eq!(
            fs::read(&outside).ok(),
            Some(outside_bytes),
            "the file outside the lane was modified or removed"
        );
        assert!(
            after == Ok(before) || after.is_err(),
            "foreign journal replayed through a symlink: {after:?} (was {before})"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// `retire_stack` (the sync's stale-lease retirement and a materialize)
    /// discards the delta but leaves its `-journal`.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_retiring_a_lane_leaves_no_journal_behind() {
        let (root, _anchor, lane) = a3_lane("a3-orphan-journal");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let delta = stack_delta_path(&wt);
        let journal = delta.with_file_name("delta.sqlite-journal");
        fs::write(&journal, b"\x01").unwrap();
        retire_stack(&wt).unwrap();
        assert!(!delta.exists());
        assert!(!journal.exists(), "an orphan delta.sqlite-journal survives retire_stack (hygiene only: a3_an_orphan_journal_is_not_replayed_into_a_recreated_delta shows SQLite discards it)");
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    fn a3_store_beside_lease() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let (root, _anchor, lane) = a3_lane("a3-recover-store");
        let wt = lane.canonicalize().unwrap();
        let lease_bytes = fs::read(stack_lease_path(&wt)).unwrap();
        let base_dir = StackLease::read_from(&stack_lease_path(&wt))
            .unwrap()
            .base_dir();
        let mut stacked = StackedStore::open(&lane).unwrap();
        let store = stacked.materialize_seeded_store().unwrap();
        drop(stacked);
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(stack_lease_path(&wt), &lease_bytes).unwrap();
        (root, wt, lane, store)
    }

    /// The `devmap` binary of the build that produced this test executable.
    ///
    /// A unit test gets no `CARGO_BIN_EXE_*`, and the workspace `target/` is
    /// only where a build lands when nothing redirects it (`CARGO_TARGET_DIR`,
    /// `--target-dir`, `build.target-dir`, a `--target` triple). The test
    /// executable lives under the active `<target>/<profile>/` (in `deps/`, or
    /// `build/<pkg>/<hash>/out/` under cargo's newer layout), so the nearest
    /// ancestor directory that holds a `devmap` file is the binary of the same
    /// build, wherever the target directory was pointed.
    #[cfg(all(feature = "parse", unix))]
    fn a3_devmap_bin_in(test_exe: &Path) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;
        let is_executable = |bin: &Path| {
            fs::metadata(bin).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let mut found = None;
        for dir in test_exe.ancestors().skip(1) {
            let bin = dir.join("devmap");
            if is_executable(&bin) {
                found = Some(bin);
                break;
            }
            // The profile directory (`target/debug`) holds `deps` or `build`;
            // nothing above it belongs to this build.
            if dir.join("deps").is_dir() || dir.join("build").is_dir() {
                break;
            }
        }
        found.ok_or_else(|| {
            format!(
                "no devmap binary in any directory above the test executable {}",
                test_exe.display()
            )
        })
    }

    /// The binary for a test that spawns it. A missing binary means the gate
    /// could not run, which is neither a pass nor evidence the code is wrong, so
    /// it stops with a message that says exactly that and how to cover it.
    #[cfg(all(feature = "parse", unix))]
    fn a3_require_devmap_bin() -> PathBuf {
        let exe = std::env::current_exe().expect("the test executable path is readable");
        a3_devmap_bin_in(&exe).unwrap_or_else(|why| {
            panic!(
                "NOT COVERED (the gate could not run; this is not a code failure): {why}. \
                 Build it into the same target directory first: \
                 `cargo build -p devmap-cli` with the same CARGO_TARGET_DIR / --target-dir"
            )
        })
    }

    #[cfg(all(feature = "parse", unix))]
    fn a3_run_sync_delta(wt: &Path) -> (Option<i32>, String) {
        let bin = a3_require_devmap_bin();
        let out = Command::new(&bin)
            .arg("--root")
            .arg(wt)
            .args(["seed", "--sync-delta"])
            .output()
            .unwrap();
        (
            out.status.code(),
            format!(
                "{} / {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    /// The locator follows the test executable's own target directory (not the
    /// workspace `rust/target`) and reports a missing binary as such.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_devmap_bin_is_found_beside_the_test_executable_in_any_target_dir() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_repo_dir("a3-bin-locator");
        let deps = root.join("custom-target/debug/deps");
        let new_layout = root.join("custom-target/debug/build/devmap-query/0b2c/out");
        fs::create_dir_all(&deps).unwrap();
        fs::create_dir_all(&new_layout).unwrap();
        let exe = deps.join("devmap_query-0123abcd");
        let exe_new = new_layout.join("devmap_query-0123abcd");
        let err = a3_devmap_bin_in(&exe).expect_err("no binary yet");
        assert!(err.contains("no devmap binary"), "{err}");
        // Above the profile directory belongs to no build of this target.
        let above = root.join("custom-target/devmap");
        fs::write(&above, b"").unwrap();
        fs::set_permissions(&above, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            a3_devmap_bin_in(&exe).is_err(),
            "a file above the profile dir"
        );
        // A file that is not executable is not the binary.
        let want = root.join("custom-target/debug/devmap");
        fs::write(&want, b"").unwrap();
        fs::set_permissions(&want, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(a3_devmap_bin_in(&exe).is_err(), "a non-executable file");
        fs::set_permissions(&want, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(a3_devmap_bin_in(&exe).unwrap(), want);
        assert_eq!(a3_devmap_bin_in(&exe_new).unwrap(), want);
        let _ = remove_readonly_tree(&root);
    }

    /// The recovery a read prints for "a store beside a stale lease" must
    /// retire the lease and exit 0.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_the_printed_recovery_for_a_store_beside_a_lease_recovers() {
        let (root, wt, lane, _store) = a3_store_beside_lease();
        let read_err = format!(
            "{:#}",
            StackedStore::open_if_leased(&lane).expect_err("a read refuses")
        );
        assert!(read_err.contains("devmap seed --sync-delta"));
        let (code, msg) = a3_run_sync_delta(&wt);
        eprintln!(
            "a3 sync-delta unlocked: status={code:?} lease_gone={} msg={msg}",
            !stack_lease_path(&wt).exists()
        );
        assert!(
            !stack_lease_path(&wt).exists(),
            "the lease was not retired: {msg}"
        );
        assert_eq!(
            code,
            Some(0),
            "the recovery the refusal names exits {code:?}: {msg}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// While another writer holds the lane's writer lock the lease cannot be
    /// retired; the command must say so, not claim there is no lease.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_the_recovery_does_not_claim_there_is_no_lease_while_it_is_locked_out() {
        let (root, wt, _lane, store) = a3_store_beside_lease();
        let held = Store::lock_writer_at(&store, std::time::Duration::from_secs(1)).unwrap();
        let (code, msg) = a3_run_sync_delta(&wt);
        let lease_still = stack_lease_path(&wt).is_file();
        drop(held);
        eprintln!(
            "a3 sync-delta while locked: status={code:?} lease_still={lease_still} msg={msg}"
        );
        assert!(
            !(lease_still && msg.contains("no stack lease")),
            "told 'no stack lease ... nothing to sync' while the lease is still there: {msg}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A journal that is a symlink: the read refuses naming `devmap seed
    /// --sync-delta`; that command must then recover the lane.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_symlinked_journal_is_recoverable_by_the_printed_command() {
        let (root, _anchor, lane) = a3_lane("a3-symlink-recover");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let (_db, foreign) = a3_hot_delta(&root, "outside", 5);
        let outside = root.join("outside-journal");
        fs::copy(&foreign, &outside).unwrap();
        let link = stack_delta_path(&wt).with_file_name("delta.sqlite-journal");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let read = a3_dirty(&lane).expect_err("a hot journal refuses reads");
        assert!(read.contains("devmap seed --sync-delta"), "{read}");
        let (code, msg) = a3_run_sync_delta(&wt);
        let after = a3_dirty(&lane);
        eprintln!("a3 symlink recovery: status={code:?} after={after:?} msg={msg}");
        assert_eq!(code, Some(0), "the printed recovery failed: {msg}");
        assert!(
            after.is_ok(),
            "the lane is still stranded after the printed recovery: {after:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// `seed --sync-delta` in a child process (rollback-journal commits) while
    /// this process opens the lane in a loop, as the hook and MCP do.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_sync_delta_racing_a_reader_never_refuses_or_serves_a_torn_delta() {
        let (root, _anchor, lane) = a3_lane("a3-race");
        let wt = lane.canonicalize().unwrap();
        let bin = a3_require_devmap_bin();
        for i in 0..4 {
            fs::write(
                wt.join(format!("src/extra{i}.go")),
                format!("package svc\n\nfunc Extra{i}() {{}}\n"),
            )
            .unwrap();
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (stop, wt, bin) = (Arc::clone(&stop), wt.clone(), bin.clone());
            std::thread::spawn(move || {
                let mut fails = Vec::new();
                for round in 0..12 {
                    fs::write(
                        wt.join("src/svc.go"),
                        format!("package svc\n\nfunc Round{round}() {{}}\n"),
                    )
                    .unwrap();
                    let out = Command::new(&bin)
                        .arg("--root")
                        .arg(&wt)
                        .args(["seed", "--sync-delta"])
                        .output()
                        .unwrap();
                    if !out.status.success() {
                        fails.push(String::from_utf8_lossy(&out.stderr).into_owned());
                    }
                }
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                fails
            })
        };
        let mut errs: Vec<String> = Vec::new();
        let mut reads = 0u32;
        let mut worst = std::time::Duration::ZERO;
        let mut last_dirty = 0usize;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let t = std::time::Instant::now();
            match StackedStore::open(&lane) {
                Ok(s) => {
                    last_dirty = s.status().map(|x| x.dirty_files).unwrap_or(usize::MAX);
                }
                Err(e) => errs.push(format!("{e:#}")),
            }
            worst = worst.max(t.elapsed());
            reads += 1;
        }
        let fails = writer.join().unwrap();
        eprintln!("a3 race: reads={reads} errors={} writer_failures={} worst={worst:?} last_dirty={last_dirty}", errs.len(), fails.len());
        assert!(fails.is_empty(), "sync-delta failed: {fails:?}");
        assert!(
            errs.is_empty(),
            "a reader beside a live sync-delta was refused: {:?}",
            errs.first()
        );
        assert_eq!(a3_dirty(&lane), Ok(5));
        let _ = remove_readonly_tree(&root);
    }

    /// FIX-3 area: a WAL-mode delta from an older build, with `-wal`/`-shm`
    /// leftovers, in a writable and a read-only state directory. A read may
    /// refuse; it may never answer with fewer rows than were committed.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_wal_leftovers_never_read_as_fewer_rows_than_were_committed() {
        for (keep_shm, keep_wal, ro) in [
            (true, true, true),
            (false, true, true),
            (true, true, false),
            (false, true, false),
            (true, false, true),
            (true, false, false),
        ] {
            let (root, _anchor, lane) = a3_lane(&format!("a3-wal-{keep_shm}-{keep_wal}-{ro}"));
            let wt = lane.canonicalize().unwrap();
            let delta = stack_delta_path(&wt);
            // an older build's WAL delta: 3 committed rows, all still in the -wal
            let src = root.join("walsrc");
            fs::create_dir_all(&src).unwrap();
            {
                drop(DeltaStore::open(src.join("delta.sqlite")).unwrap());
            }
            let conn = rusqlite::Connection::open(src.join("delta.sqlite")).unwrap();
            let _: String = conn
                .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
                .unwrap();
            conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
                .unwrap();
            for i in 0..3 {
                conn.execute(
                    "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms) VALUES (?1, 'x', 1, NULL, 1)",
                    rusqlite::params![format!("src/w{i}.rs")],
                ).unwrap();
            }
            let _ = fs::remove_file(&delta);
            fs::copy(src.join("delta.sqlite"), &delta).unwrap();
            if keep_wal {
                fs::copy(
                    src.join("delta.sqlite-wal"),
                    sidecar_for_test(&delta, "-wal"),
                )
                .unwrap();
            }
            if keep_shm {
                fs::copy(
                    src.join("delta.sqlite-shm"),
                    sidecar_for_test(&delta, "-shm"),
                )
                .unwrap();
            }
            drop(conn);
            let cdir = delta.parent().unwrap().to_path_buf();
            if ro {
                set_dir_mode(&cdir, 0o555).unwrap();
            }
            let got = a3_dirty(&lane);
            if ro {
                set_dir_mode(&cdir, 0o755).unwrap();
            }
            eprintln!("a3 wal leftovers shm={keep_shm} wal={keep_wal} ro={ro}: {got:?}");
            if let Ok(n) = got {
                assert!(keep_wal || n == 0 || n == 3, "unexpected");
                assert!(!keep_wal || n == 3, "shm={keep_shm} wal={keep_wal} ro={ro}: answered {n} dirty files; 3 were committed");
            }
            let _ = remove_readonly_tree(&root);
        }
    }

    /// The fd a store is bound to is recycled by other opens: the store still
    /// reads the lane's own base.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_fd_reuse_after_open_lane_base_store_does_not_redirect_the_store() {
        let (root, _anchor, lane) = a3_lane("a3-fd");
        let wt = lane.canonicalize().unwrap();
        let lease = StackLease::read_from(&stack_lease_path(&wt)).unwrap();
        let store = open_lane_base_store(&lease.base_sqlite_path()).unwrap();
        let head = store.latest_generation_head_sha().unwrap();
        let other = other_repo_with(
            &root,
            "other",
            "src/other_only.rs",
            "pub fn only_in_other() {}\n",
        );
        let mut held = Vec::new();
        for _ in 0..64 {
            held.push(fs::File::open(store_path(&other)).unwrap());
            held.push(fs::File::open(store_path(&other)).unwrap());
            drop(held.pop());
        }
        assert_eq!(store.latest_generation_head_sha().unwrap(), head);
        assert!(store.latest_path_is_indexed("src/svc.go").unwrap());
        assert!(!store.latest_path_is_indexed("src/other_only.rs").unwrap());
        drop(held);
        let _ = remove_readonly_tree(&root);
    }

    /// The reuse path trusts a cache entry whose manifest and bytes agree with
    /// each other. A donor deleted and rebuilt at the same HEAD restarts at the
    /// same generation id, so id, HEAD and root alone match the old entry: the
    /// new lane must still be admitted from the rebuilt store, told apart by
    /// the store's creation epoch.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_rebuilt_donor_with_other_content_at_the_same_key_is_not_served_from_the_old_entry() {
        let root = temp_repo_dir("a3-rebuilt");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane1 = add_lane(&anchor, &root, "lane-1");
        let lane2 = add_lane(&anchor, &root, "lane-2");
        let lease1 = provision_stacked_worktree(&anchor, &lane1).unwrap();
        let old_epoch = donor_epoch(&anchor);
        // The donor is deleted and rebuilt over the same files at the same HEAD.
        let db = store_path(&anchor);
        discard_staged(&db);
        let _ = fs::remove_file(csr_path_for_store(&db));
        index_tree(&anchor, &["src/svc.go", "src/routes.ts", "src/limits.rs"]);
        let new_epoch = donor_epoch(&anchor);
        assert_ne!(
            old_epoch, new_epoch,
            "precondition: a rebuilt store is a new store"
        );
        let lease2 = provision_stacked_worktree(&anchor, &lane2).unwrap();
        assert_eq!(
            (lease1.generation_id, &lease1.head_sha),
            (lease2.generation_id, &lease2.head_sha),
            "precondition: the rebuilt donor collides with the old entry's name"
        );
        let admitted = StackedStore::open(&lane2).unwrap();
        assert_eq!(
            admitted.base_store().pending_watermark().unwrap().epoch(),
            new_epoch,
            "lane-2 was admitted from the previous store's cache entry"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// `pending_state.epoch` of the donor's store at `anchor`.
    #[cfg(all(feature = "parse", unix))]
    fn donor_epoch(anchor: &Path) -> String {
        Store::open_read_only(store_path(anchor))
            .unwrap()
            .pending_watermark()
            .unwrap()
            .epoch()
            .to_string()
    }

    /// An exclusive writer on the delta makes the read-only open fail with
    /// "database is locked"; the refusal must say that, not blame a WAL delta.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_locked_delta_is_not_blamed_on_a_wal_mode_delta() {
        let (root, _anchor, lane) = a3_lane("a3-busy");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let conn = rusqlite::Connection::open(stack_delta_path(&wt)).unwrap();
        let _: String = conn
            .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))
            .unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let err = a3_dirty(&lane).expect_err("an exclusive writer blocks the read");
        conn.execute_batch("ROLLBACK;").unwrap();
        eprintln!("a3 busy: {err}");
        assert!(
            !err.contains("WAL-mode delta"),
            "wrong cause named for a locked delta: {err}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// The other printed recovery, `devmap seed --stacked --from <donor>`,
    /// replaces only the lease and `stack/`; a symlinked journal beside the
    /// delta survives it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_a_symlinked_journal_after_reprovisioning_names_the_link_and_recovers() {
        let (root, anchor, lane) = a3_lane("a3-symlink-reprov");
        fs::write(lane.join("src/svc.go"), "package svc\n\nfunc Edited() {}\n").unwrap();
        a3_sync(&lane);
        let wt = lane.canonicalize().unwrap();
        let (_db, foreign) = a3_hot_delta(&root, "outside", 5);
        let outside = root.join("outside-journal");
        fs::copy(&foreign, &outside).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            stack_delta_path(&wt).with_file_name("delta.sqlite-journal"),
        )
        .unwrap();
        provision_stacked_worktree(&anchor, &lane).expect("re-provision succeeds");
        // Re-provisioning leaves the delta and its sidecars alone, so the only
        // recovery a refusal names for this cause is `seed --sync-delta`: it
        // must name the link, and running it must recover the lane.
        let refused = a3_dirty(&lane).expect_err("a symlinked journal refuses reads");
        assert!(
            refused.contains("delta.sqlite-journal is a symlink"),
            "{refused}"
        );
        assert!(refused.contains("devmap seed --sync-delta"), "{refused}");
        let (code, msg) = a3_run_sync_delta(&wt);
        assert_eq!(code, Some(0), "the printed recovery failed: {msg}");
        assert!(a3_dirty(&lane).is_ok(), "the lane is still stranded: {msg}");
        assert!(
            fs::symlink_metadata(stack_delta_path(&wt).with_file_name("delta.sqlite-journal"))
                .is_err(),
            "the link was not unlinked"
        );
        assert!(outside.is_file(), "the link's target was removed");
        let _ = remove_readonly_tree(&root);
    }

    /// An orphan `-journal` (left by `retire_stack`) beside a delta that is
    /// then recreated: is it replayed into the new delta?
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a3_an_orphan_journal_is_not_replayed_into_a_recreated_delta() {
        let root = temp_repo_dir("a3-orphan-replay");
        let (_db, foreign) = a3_hot_delta(&root, "old", 3);
        let dir = root.join("lane-state");
        fs::create_dir_all(&dir).unwrap();
        fs::copy(&foreign, dir.join("delta.sqlite-journal")).unwrap();
        let d = DeltaStore::open(dir.join("delta.sqlite")).unwrap();
        d.tombstone_file("src/new_a.rs", "CAS_TOMBSTONE", 1)
            .unwrap();
        d.tombstone_file("src/new_b.rs", "CAS_TOMBSTONE", 1)
            .unwrap();
        assert_eq!(d.dirty_file_count().unwrap(), 2);
        drop(d);
        let r = DeltaStore::open_read_only(dir.join("delta.sqlite"))
            .unwrap()
            .expect("exists");
        assert_eq!(
            r.dirty_file_count().unwrap(),
            2,
            "an orphan journal altered the recreated delta"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Every file under `dir` with its bytes, for "nothing was written" checks.
    #[cfg(feature = "parse")]
    fn state_snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(d) = pending.pop() {
            for entry in fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    out.push((path.clone(), fs::read(&path).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[cfg(feature = "parse")]
    #[test]
    fn legacy_base_store_ref_is_cleanly_refused_without_silent_upgrade() {
        let root = temp_repo_dir("legacy-ref-refused");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        // Two plain lanes: no lease, no store, so the pointer is all there is.
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        let anchor_canon = anchor.canonicalize().unwrap();

        // A pointer at an unrelated repository resolves to no hint, and the
        // refusal still names the upgrade command.
        let unrelated = root.join("unrelated");
        seed_indexed_git_repo(&unrelated);
        let ref_a = lane_a.join(".devcouncil/codeintel/base_store_ref.json");
        fs::create_dir_all(ref_a.parent().unwrap()).unwrap();
        fs::write(
            &ref_a,
            serde_json::to_vec(&serde_json::json!({
                "anchor_repo_root": unrelated.canonicalize().unwrap(),
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(legacy_base_store_anchor_root(&lane_a).is_none());
        let before = state_snapshot(&lane_a.join(".devcouncil"));
        let err = StackedStore::open_if_leased(&lane_a)
            .expect_err("a legacy pointer must be refused")
            .to_string();
        assert!(err.contains("retired legacy worktree pointer"), "{err}");
        assert!(err.contains("devmap seed --stacked --from"), "{err}");
        assert_eq!(state_snapshot(&lane_a.join(".devcouncil")), before);
        assert!(!stack_lease_path(lane_a.canonicalize().unwrap()).exists());
        assert!(!stack_delta_path(lane_a.canonicalize().unwrap()).exists());
        assert!(!store_path(lane_a.canonicalize().unwrap()).exists());

        // A pointer at the sibling anchor puts that exact path in the command.
        fs::write(
            &ref_a,
            serde_json::to_vec(&serde_json::json!({ "anchor_repo_root": &anchor_canon })).unwrap(),
        )
        .unwrap();
        assert_eq!(
            legacy_base_store_anchor_root(&lane_a),
            Some(anchor_canon.clone())
        );
        let err = StackedStore::open_if_leased(&lane_a)
            .expect_err("a sibling pointer must still be refused")
            .to_string();
        assert!(
            err.contains(&format!(
                "devmap seed --stacked --from {}",
                anchor_canon.display()
            )),
            "{err}"
        );

        // The `.devmap` spelling and the `base_store_path` field are refused too.
        let ref_b = lane_b.join(".devmap/codeintel/base_store_ref.json");
        fs::create_dir_all(ref_b.parent().unwrap()).unwrap();
        fs::write(
            &ref_b,
            serde_json::to_vec(&serde_json::json!({
                "base_store_path": store_path(&anchor_canon),
            }))
            .unwrap(),
        )
        .unwrap();
        let err = StackedStore::open_if_leased(&lane_b)
            .expect_err("the .devmap pointer must be refused")
            .to_string();
        assert!(err.contains("devmap seed --stacked --from"), "{err}");

        // A lane that has a lease is served by it; the stale pointer is moot.
        provision_stacked_worktree(&anchor, &lane_a).unwrap();
        assert!(StackedStore::open_if_leased(&lane_a).unwrap().is_some());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn delta_writer_lock_is_taken_by_writes_never_by_reads_and_keeps_its_inode() {
        use std::os::unix::fs::MetadataExt;
        let (root, _anchor, lane) = a3_lane("delta-writer-lock");
        let lock_path = Store::writer_lock_path(&stack_delta_path(lane.canonicalize().unwrap()));

        // The hook's read path (open, status) must never create or take it.
        {
            let read_only = StackedStore::open(&lane).unwrap();
            read_only.status().unwrap();
        }
        assert!(
            !lock_path.exists(),
            "a read-only open created {}",
            lock_path.display()
        );

        // A write takes it and leaves the file in place, so a flock waiter can
        // never be split across two inodes.
        {
            let mut first = StackedStore::open(&lane).unwrap();
            first.record_deleted_file("src/a.rs").unwrap();
        }
        let first_meta = fs::metadata(&lock_path).expect("a write must have taken the lock");
        {
            let mut second = StackedStore::open(&lane).unwrap();
            second.record_deleted_file("src/b.rs").unwrap();
        }
        let second_meta = fs::metadata(&lock_path).unwrap();
        assert_eq!(
            (first_meta.dev(), first_meta.ino()),
            (second_meta.dev(), second_meta.ino())
        );

        // While another holder has it, a contender is refused, and it is free
        // again once released.
        let delta = stack_delta_path(lane.canonicalize().unwrap());
        let held = Store::lock_writer_at(&delta, std::time::Duration::from_secs(2)).unwrap();
        assert!(Store::lock_writer_at(&delta, std::time::Duration::from_millis(50)).is_err());
        drop(held);
        assert!(Store::lock_writer_at(&delta, std::time::Duration::from_secs(2)).is_ok());

        let _ = remove_readonly_tree(&root);
    }

    #[test]
    fn writer_locks_are_taken_delta_then_store_then_bases() {
        let ranks = || HELD_LOCK_RANKS.with(|held| held.borrow().clone());
        let _delta = RankGuard::enter(LockRank::Delta);
        let store = RankGuard::enter(LockRank::Store);
        let bases = RankGuard::enter(LockRank::Bases);
        assert_eq!(
            ranks(),
            vec![LockRank::Delta, LockRank::Store, LockRank::Bases]
        );
        drop(bases);
        drop(store);
        assert_eq!(ranks(), vec![LockRank::Delta]);
        // Released, the store rank can be taken again.
        drop(RankGuard::enter(LockRank::Store));
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "lock order violated")]
    fn taking_the_delta_lock_while_holding_the_store_lock_is_refused() {
        let _store = RankGuard::enter(LockRank::Store);
        let _delta = RankGuard::enter(LockRank::Delta);
    }

    #[cfg(all(feature = "parse", unix))]
    fn commit_all(anchor: &Path) {
        fs::write(anchor.join(".gitignore"), ".devmap/\n.devcouncil/\n").unwrap();
        run_git_ok(anchor, &["init", "-b", "main"]);
        run_git_ok(anchor, &["add", "."]);
        run_git_ok(anchor, &["commit", "-m", "initial"]);
    }

    #[cfg(all(feature = "parse", unix))]
    fn lane_over(tag: &str, files: &[(&str, &str)]) -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_repo_dir(tag);
        let anchor = root.join("anchor");
        for (rel, text) in files {
            let path = anchor.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        commit_all(&anchor);
        let rels: Vec<&str> = files.iter().map(|(rel, _)| *rel).collect();
        index_tree(&anchor, &rels);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        (root, anchor, lane)
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn store_query_engine_with_stacked_answers_all_graph_and_search_surfaces_over_delta_edits_and_deletions(
    ) {
        let (root, _anchor, lane) = lane_over(
            "full-engine-surfaces",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"surfaces\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
                (
                    "src/db.rs",
                    "pub fn run_query() -> i32 { 42 }\npub fn legacy_literal_holder() -> &'static str { \"OLD_SECRET_TAG\" }\n",
                ),
                (
                    "src/dead_mod.rs",
                    "pub(crate) fn orphan_fn() -> i32 { 0 }\npub(crate) fn soon_called() -> i32 { 7 }\n",
                ),
                (
                    "src/obsolete.rs",
                    "pub(crate) fn vanished_api() -> &'static str { \"VANISHED_LITERAL\" }\n",
                ),
                (
                    "src/lib.rs",
                    "pub mod db;\npub mod dead_mod;\npub mod obsolete;\npub fn handle_req() -> i32 { db::run_query() }\n",
                ),
                (
                    "tests/smoke.rs",
                    "#[test]\nfn test_handle_req() {\n    let _ = handle_req();\n}\n",
                ),
            ],
        );

        fs::write(
            lane.join("src/db.rs"),
            "// header comment shifting spans\npub fn run_query() -> i32 { 99 }\npub fn stream_rows() -> i32 {\n    let _tag = \"LIVE_DELTA_LITERAL\";\n    run_query() + crate::dead_mod::soon_called()\n}\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/api.rs"),
            "use crate::db;\npub fn serve_stream() -> i32 {\n    db::stream_rows()\n}\n",
        )
        .unwrap();
        fs::write(
            lane.join("tests/smoke.rs"),
            "#[test]\nfn test_handle_req() {\n    let _ = handle_req();\n}\n\n#[test]\nfn test_stream_pipeline() {\n    let _ = surfaces::api::serve_stream();\n}\n",
        )
        .unwrap();
        fs::remove_file(lane.join("src/obsolete.rs")).unwrap();
        a3_sync(&lane);

        let lane_canon = lane.canonicalize().unwrap();
        let delta_file = stack_delta_path(&lane_canon);
        let lease_file = stack_lease_path(&lane_canon);
        let delta_before = fs::read(&delta_file).unwrap();
        let lease_before = fs::read(&lease_file).unwrap();

        // An edit that is on disk only: a read-only open must not ingest it.
        fs::write(
            lane.join("src/unsynced_scratch.rs"),
            "pub fn unsynced_only_on_disk() {}\n",
        )
        .unwrap();

        let stacked = StackedStore::open(&lane).unwrap();
        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        let request = |query: &str, depth: usize| crate::Request {
            query: query.to_string(),
            token_budget: 4000,
            min_confidence: 0.0,
            max_depth: depth,
        };

        let search_new = engine.search(request("stream_rows", 1)).unwrap();
        assert_eq!(search_new.items.len(), 1);
        assert!(search_new.items[0]
            .source_span
            .contains("LIVE_DELTA_LITERAL"));
        assert!(engine
            .search(request("unsynced_only_on_disk", 1))
            .unwrap()
            .items
            .is_empty());
        assert!(engine
            .search(request("vanished_api", 1))
            .unwrap()
            .items
            .is_empty());

        let sem = engine.search_semantic("stream rows", 4000).unwrap();
        assert!(sem.items.iter().any(|h| h.symbol_name == "stream_rows"));
        let ask_res = engine.ask("stream rows", 4000, 0.0).unwrap();
        assert!(ask_res.items.iter().any(|h| h.symbol_name == "stream_rows"));

        let exp = engine.explore("stream_rows", 10, 4000, 0.0, 2).unwrap();
        assert_eq!(exp.definitions.items.len(), 1);
        let entry = &exp.definitions.items[0];
        assert!(entry
            .callers
            .items
            .iter()
            .any(|e| e.source_symbol.contains("serve_stream")));
        assert!(entry
            .callees
            .items
            .iter()
            .any(|e| e.target_symbol.contains("run_query")));

        let imp = engine.impact(request("run_query", 5)).unwrap();
        assert!(imp
            .items
            .iter()
            .any(|e| e.source_symbol.contains("stream_rows")));
        assert!(imp
            .items
            .iter()
            .any(|e| e.source_symbol.contains("test_stream_pipeline")));
        let layered = engine.impact_layered(request("run_query", 5)).unwrap();
        assert!(!layered.edges.items.is_empty());

        let neigh = engine
            .neighbors(&["stream_rows".to_string()], 4000, 0.0, 1)
            .unwrap();
        assert_eq!(neigh.len(), 1);
        assert!(!neigh[0].callers.items.is_empty());
        assert!(!neigh[0].callees.items.is_empty());

        let tr = engine
            .trace_between(crate::Request {
                query: ("test_stream_pipeline".to_string(), "run_query".to_string()),
                token_budget: 4000,
                min_confidence: 0.0,
                max_depth: 5,
            })
            .unwrap();
        assert!(!tr.items.is_empty());

        let deps_api = engine.dependencies(request("src/api.rs", 1)).unwrap();
        assert!(deps_api.items.iter().any(|e| e.target_file == "src/db.rs"));

        let aff = engine
            .affected_tests(&["src/db.rs".to_string()], 4000, 0.0, 5)
            .unwrap();
        assert!(aff
            .tests
            .items
            .iter()
            .any(|t| t.symbols.iter().any(|s| s.contains("test_stream_pipeline"))));

        // A repository-relative and a worktree-absolute path reach the same row.
        let abs_db = lane_canon.join("src/db.rs");
        let skel_db = engine.skeleton(abs_db.to_str().unwrap(), 4000).unwrap();
        assert_eq!(skel_db.presence, crate::SkeletonPresence::Indexed);
        assert!(skel_db
            .items
            .iter()
            .any(|i| i.qualified_name.contains("stream_rows")));
        let skel_del = engine.skeleton("src/obsolete.rs", 4000).unwrap();
        assert_eq!(skel_del.presence, crate::SkeletonPresence::NotInIndex);

        let dead = engine.dead_symbols(4000).unwrap();
        let dead_names: Vec<&str> = dead.items.iter().map(|d| d.symbol_name.as_str()).collect();
        assert!(dead_names.contains(&"orphan_fn"), "{dead_names:?}");
        assert!(!dead_names.contains(&"soon_called"), "{dead_names:?}");
        assert!(!dead_names.contains(&"vanished_api"), "{dead_names:?}");

        assert_eq!(
            engine
                .literals("LIVE_DELTA_LITERAL", false, 4000)
                .unwrap()
                .items
                .len(),
            1
        );
        assert!(engine
            .literals("OLD_SECRET_TAG", false, 4000)
            .unwrap()
            .items
            .is_empty());
        assert!(engine
            .literals("VANISHED_LITERAL", false, 4000)
            .unwrap()
            .items
            .is_empty());

        let prev = engine
            .preview(
                "src/db.rs",
                "pub fn run_query() -> i32 { 99 }\npub fn stream_rows(limit: usize) -> i32 { limit as i32 }\n",
                4000,
                0.0,
            )
            .unwrap();
        assert!(prev.delta_available);
        assert!(prev
            .broken_callers
            .items
            .iter()
            .any(|e| e.caller_symbol.contains("serve_stream")));

        drop(engine);
        drop(stacked);
        assert_eq!(
            fs::read(&delta_file).unwrap(),
            delta_before,
            "queries must not mutate a byte of delta.sqlite"
        );
        assert_eq!(
            fs::read(&lease_file).unwrap(),
            lease_before,
            "queries must not mutate stack_lease.json"
        );
        assert!(!delta_file.with_extension("sqlite-wal").exists());
        assert!(!delta_file.with_extension("sqlite-shm").exists());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn test_stacked_aliased_imports_resolve_calls_and_affected_tests() {
        let (root, _anchor, lane) = lane_over(
            "aliased-imports",
            &[
                (
                    "src/callee.rs",
                    "pub fn probe_callee() -> i32 {\n    7\n}\n",
                ),
                (
                    "src/mod_callee.rs",
                    "pub fn mod_target() -> i32 {\n    11\n}\n",
                ),
                ("src/lib.rs", "pub mod callee;\npub mod mod_callee;\n"),
                (
                    "tests/alias_test.rs",
                    "#[test]\nfn test_initial() {\n    assert_eq!(1, 1);\n}\n",
                ),
            ],
        );
        fs::write(
            lane.join("tests/alias_test.rs"),
            "use crate::callee::probe_callee as aliased_callee;\nuse crate::mod_callee as mc;\n\n#[test]\nfn test_via_symbol_alias() {\n    let _ = aliased_callee();\n}\n\n#[test]\nfn test_via_module_alias() {\n    let _ = mc::mod_target();\n}\n",
        )
        .unwrap();
        a3_sync(&lane);

        let stacked = StackedStore::open(&lane).unwrap();
        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        for (target, test) in [
            ("probe_callee", "test_via_symbol_alias"),
            ("mod_target", "test_via_module_alias"),
        ] {
            let affected = engine
                .affected_tests(&[target.to_string()], 4000, 0.0, 5)
                .unwrap();
            assert!(
                affected
                    .tests
                    .items
                    .iter()
                    .any(|t| t.symbols.iter().any(|s| s.contains(test))),
                "an aliased import must reach {target} from {test}: {:?}",
                affected.tests.items
            );
        }
        let _ = remove_readonly_tree(&root);
    }

    /// A delta call whose callee name the base does not hold uniquely is not a
    /// `UniqueGlobal` edge. The label asserts "no other symbol carries this name",
    /// which a lookup that stopped at a cap cannot know.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_delta_call_is_unique_global_only_when_the_base_lookup_saw_every_match() {
        let (root, _anchor, lane) = lane_over(
            "unique-global-label",
            &[
                ("core/db.rs", "pub fn run_query() -> i32 { 42 }\n"),
                ("src/other.rs", "pub fn other_fn() -> i32 { 1 }\n"),
            ],
        );
        fs::write(
            lane.join("src/api.rs"),
            "pub fn serve() -> i32 {\n    run_query()\n}\n",
        )
        .unwrap();
        a3_sync(&lane);
        let stacked = StackedStore::open(&lane).unwrap();
        let ext = stacked
            .overlay()
            .added_extractions
            .get("src/api.rs")
            .expect("the synced file is in the overlay")
            .clone();
        let scope: Vec<String> = vec!["core/db.rs".to_string(), "src/other.rs".to_string()];
        let calls_to_run_query = |lookups: &mut BTreeMap<String, (Vec<StoredSymbol>, bool)>| {
            resolve_delta_stored_edges(
                "src/api.rs",
                &ext,
                stacked.overlay(),
                stacked.base_store(),
                &scope,
                lookups,
                &crate::cancel::Cancel::new(),
            )
            .unwrap()
            .into_iter()
            .filter(|e| e.edge_kind == "Calls" && e.target_symbol.contains("run_query"))
            .collect::<Vec<_>>()
        };

        // The real lookup sees the one match: a unique-global edge.
        let found = calls_to_run_query(&mut BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].resolution.as_deref(), Some("UniqueGlobal"));

        // The same rows, but a lookup that reports it stopped short: no such claim.
        let (rows, _) = base_symbols_for_callee(stacked.base_store(), "run_query").unwrap();
        assert!(!rows.is_empty());
        let mut capped = BTreeMap::new();
        capped.insert("run_query".to_string(), (rows, false));
        assert!(
            calls_to_run_query(&mut capped).is_empty(),
            "a capped lookup must not mint a unique-global edge"
        );

        // A ceiling below the match count is reported as not exhaustive.
        let (_, exhaustive) =
            base_symbols_for_callee_within(stacked.base_store(), "run_query", 0).unwrap();
        assert!(
            !exhaustive,
            "a zero-row read of a matching name is not exhaustive"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A lane whose base holds `callees` functions and whose delta holds one file
    /// per callee, each calling its own: the merge does one base lookup per
    /// distinct callee.
    #[cfg(all(feature = "parse", unix))]
    fn lane_with_a_delta_caller_per_callee(tag: &str, callees: usize) -> (PathBuf, PathBuf) {
        let base_src: String = (0..callees)
            .map(|i| format!("pub fn callee_{i}() -> i32 {{ {i} }}\n"))
            .collect();
        let (root, _anchor, lane) = lane_over(tag, &[("src/base.rs", base_src.as_str())]);
        for i in 0..callees {
            fs::write(
                lane.join(format!("src/d{i}.rs")),
                format!("pub fn caller_{i}() -> i32 {{\n    callee_{i}()\n}}\n"),
            )
            .unwrap();
        }
        a3_sync(&lane);
        (root, lane)
    }

    /// A `Cancel` that counts every consultation and, when `trip_at` is set,
    /// cancels itself at that consultation.
    #[cfg(all(feature = "parse", unix))]
    fn counting_cancel(
        trip_at: Option<usize>,
    ) -> (crate::cancel::Cancel, Arc<std::sync::atomic::AtomicUsize>) {
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let flag = crate::cancel::Cancel::new();
        let handle = flag.clone();
        let seen = Arc::clone(&checks);
        let cancel = flag.with_check_probe(move || {
            let n = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if trip_at == Some(n) {
                handle.cancel();
            }
        });
        (cancel, checks)
    }

    #[cfg(all(feature = "parse", unix))]
    fn impact_request(query: &str) -> crate::Request<String> {
        crate::Request {
            query: query.to_string(),
            token_budget: 4000,
            min_confidence: 0.0,
            max_depth: 3,
        }
    }

    /// Cancellation has to reach the merged-edge rebuild. The merge reads every
    /// base edge and does one FTS lookup per distinct delta callee; a caller that
    /// has stopped waiting must not leave that running on a blocking thread.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn the_merged_edge_rebuild_consults_cancellation_once_per_callee_lookup() {
        const CALLEES: usize = 24;
        let (root, lane) = lane_with_a_delta_caller_per_callee("merge-cancel-count", CALLEES);
        let stacked = StackedStore::open(&lane).unwrap();

        let (first, first_checks) = counting_cancel(None);
        crate::StoreQueryEngine::new(stacked.base_store())
            .with_stacked(Some(&stacked))
            .with_cancel(first)
            .impact(impact_request("callee_5"))
            .unwrap();
        // The merge is cached now, so this run consults the flag only for the
        // engine's own work; the difference is what the merge itself consulted.
        let (second, second_checks) = counting_cancel(None);
        crate::StoreQueryEngine::new(stacked.base_store())
            .with_stacked(Some(&stacked))
            .with_cancel(second)
            .impact(impact_request("callee_5"))
            .unwrap();
        let in_merge = first_checks
            .load(std::sync::atomic::Ordering::SeqCst)
            .saturating_sub(second_checks.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            in_merge >= CALLEES,
            "the merge made {in_merge} cancellation checks for {CALLEES} distinct callee lookups"
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_cancelled_merge_returns_cancelled_caches_nothing_and_the_next_call_is_complete() {
        const CALLEES: usize = 24;
        let (root, lane) = lane_with_a_delta_caller_per_callee("merge-cancel-trip", CALLEES);
        let stacked = StackedStore::open(&lane).unwrap();

        // The engine's own consultations, with the merge already cached.
        let primed = StackedStore::open(&lane).unwrap();
        primed
            .generation_edges_with_id(&crate::cancel::Cancel::new())
            .unwrap()
            .unwrap();
        let (probe, engine_only) = counting_cancel(None);
        crate::StoreQueryEngine::new(primed.base_store())
            .with_stacked(Some(&primed))
            .with_cancel(probe)
            .impact(impact_request("callee_5"))
            .unwrap();
        let engine_only = engine_only.load(std::sync::atomic::Ordering::SeqCst);

        // Trip three consultations past everything the engine does outside the
        // merge, which lands inside it.
        let (cancel, _) = counting_cancel(Some(engine_only + 3));
        let err = crate::StoreQueryEngine::new(stacked.base_store())
            .with_stacked(Some(&stacked))
            .with_cancel(cancel)
            .impact(impact_request("callee_5"))
            .expect_err("a cancelled merge must not return an answer");
        assert!(
            err.downcast_ref::<crate::cancel::QueryCancelled>()
                .is_some(),
            "the error must be the typed cancellation, got: {err:#}"
        );
        assert!(
            stacked.merged_edges.lock().unwrap().is_none(),
            "a cancelled merge must not leave a result in the cache"
        );

        let answer = crate::StoreQueryEngine::new(stacked.base_store())
            .with_stacked(Some(&stacked))
            .impact(impact_request("callee_5"))
            .unwrap();
        assert!(
            answer
                .items
                .iter()
                .any(|edge| edge.source_symbol.contains("caller_5")),
            "the call after a cancelled merge must hold the full delta: {:?}",
            answer.items
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn dead_over_a_dirty_lane_recomputes_symbols_and_clusters_with_delta_caching() {
        let (root, _anchor, lane) = lane_over(
            "dead-recompute-cache",
            &[
                (
                    "src/ring.rs",
                    "fn helper() -> i32 { 1 }\n\
                     fn cyc_a() -> i32 { cyc_b() }\n\
                     fn cyc_b() -> i32 { cyc_c() }\n\
                     fn cyc_c() -> i32 { cyc_a() }\n\
                     pub fn entry() -> i32 { helper() + cyc_a() }\n",
                ),
                ("src/user.rs", "fn caller() -> i32 { entry() }\n"),
            ],
        );

        // Clean lane stays on the fast base path and never populates the dirty cache.
        let clean = StackedStore::open(&lane).unwrap();
        let clean_engine =
            crate::StoreQueryEngine::new(clean.base_store()).with_stacked(Some(&clean));
        let clean_answer = clean_engine.dead_symbols(4000).unwrap();
        assert!(
            clean.merged_dead_analysis.lock().unwrap().is_none(),
            "clean lane must not populate merged_dead_analysis cache"
        );
        assert!(
            clean_answer
                .walk_incomplete
                .as_deref()
                .is_none_or(|r| !r.contains("lower bound")),
            "clean lane walk_incomplete: {:?}",
            clean_answer.walk_incomplete
        );

        // Remove the entry caller of `helper` and `cyc_a`/`cyc_b`/`cyc_c`, and add a new uncalled delta symbol.
        fs::write(
            lane.join("src/ring.rs"),
            "fn helper() -> i32 { 1 }\n\
             fn cyc_a() -> i32 { cyc_b() }\n\
             fn cyc_b() -> i32 { cyc_c() }\n\
             fn cyc_c() -> i32 { cyc_a() }\n\
             pub fn entry() -> i32 { 0 }\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/fresh.rs"),
            "fn fresh_orphan() -> i32 { 3 }\n",
        )
        .unwrap();
        a3_sync(&lane);

        let dirty = StackedStore::open(&lane).unwrap();
        assert!(dirty.merged_dead_analysis.lock().unwrap().is_none());

        // Pre-cancelled query aborts cleanly and does not populate the cache.
        let (cancel, _) = counting_cancel(Some(1));
        let err = dirty
            .dead_page(10, &cancel)
            .expect_err("pre-cancelled dead_page must error");
        assert!(err
            .downcast_ref::<crate::cancel::QueryCancelled>()
            .is_some());
        assert!(
            dirty.merged_dead_analysis.lock().unwrap().is_none(),
            "cancelled recomputation must not populate cache"
        );

        // First real query recomputes over the merged graph and populates the cache.
        let engine = crate::StoreQueryEngine::new(dirty.base_store()).with_stacked(Some(&dirty));
        let answer = engine.dead_symbols(4000).unwrap();
        assert!(
            dirty.merged_dead_analysis.lock().unwrap().is_some(),
            "dirty dead_symbols must populate merged_dead_analysis cache"
        );
        assert!(
            answer
                .walk_incomplete
                .as_deref()
                .is_none_or(|r| !r.contains("lower bound")),
            "dirty lane must not emit lower-bound warning: {:?}",
            answer.walk_incomplete
        );
        assert!(
            answer.dead_clusters_incomplete.is_none(),
            "dirty lane must not drop dead_clusters: {:?}",
            answer.dead_clusters_incomplete
        );

        // Build a cold flat store over the exact same working tree and assert parity.
        let cold_db = root.join("cold_dead.sqlite");
        let cold_store = Store::open(&cold_db).unwrap();
        let cold_exts: Vec<_> = ["src/ring.rs", "src/user.rs", "src/fresh.rs"]
            .iter()
            .map(|rel| {
                devmap_extract::extract_file(rel, &fs::read_to_string(lane.join(rel)).unwrap())
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&cold_exts);
        let cold_res = resolver.resolve_all(&cold_exts).unwrap();
        let cold_analysis = devmap_analyze::analyze(&cold_exts, &cold_res);
        cold_store
            .save_generation_with_opts(
                &cold_exts,
                &cold_res,
                &cold_analysis,
                devmap_store::GenerationWriteOpts::default(),
            )
            .unwrap();
        let cold_answer = crate::StoreQueryEngine::new(&cold_store)
            .dead_symbols(4000)
            .unwrap();

        let stacked_dead: BTreeSet<(String, String)> = answer
            .items
            .iter()
            .map(|d| (d.file_path.clone(), d.symbol_name.clone()))
            .collect();
        let cold_dead: BTreeSet<(String, String)> = cold_answer
            .items
            .iter()
            .map(|d| (d.file_path.clone(), d.symbol_name.clone()))
            .collect();
        assert_eq!(stacked_dead, cold_dead);
        assert!(
            stacked_dead.contains(&("src/ring.rs".to_string(), "helper".to_string())),
            "newly abandoned base symbol must be reported: {stacked_dead:?}"
        );
        assert!(
            stacked_dead.contains(&("src/fresh.rs".to_string(), "fresh_orphan".to_string())),
            "newly added uncalled delta symbol must be reported: {stacked_dead:?}"
        );
        assert_eq!(answer.total, cold_answer.total);
        assert_eq!(answer.truncated, cold_answer.truncated);
        assert_eq!(answer.excluded, cold_answer.excluded);

        let canonical_clusters = |clusters: &Option<Vec<devmap_analyze::DeadClusterReport>>| {
            clusters
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|c| {
                    let mut m = c.members.clone();
                    m.sort();
                    m
                })
                .collect::<BTreeSet<_>>()
        };
        let stacked_clusters = canonical_clusters(&answer.dead_clusters);
        let cold_clusters = canonical_clusters(&cold_answer.dead_clusters);
        assert_eq!(stacked_clusters, cold_clusters);
        assert!(
            !stacked_clusters.is_empty(),
            "newly abandoned cyc_a/cyc_b cycle must be detected on dirty lane"
        );

        // Repeated query with a tighter budget serves from the exact same cached Arc without recomputing.
        let cached_ptr = Arc::as_ptr(dirty.merged_dead_analysis.lock().unwrap().as_ref().unwrap());
        let paged = engine.dead_symbols(30).unwrap();
        assert_eq!(
            Arc::as_ptr(dirty.merged_dead_analysis.lock().unwrap().as_ref().unwrap()),
            cached_ptr,
            "repeated dead_symbols must reuse cached Arc"
        );
        assert_eq!(paged.total, answer.total);
        assert!(paged.shown < paged.total);
        assert!(paged.truncated);

        // Patching the overlay invalidates the cache.
        drop(engine);
        let mut dirty = dirty;
        dirty.record_deleted_file("src/fresh.rs").unwrap();
        assert!(
            dirty.merged_dead_analysis.lock().unwrap().is_none(),
            "an overlay patch must invalidate merged_dead_analysis cache"
        );

        let _ = remove_readonly_tree(&root);
    }

    /// A discovery refusal the base build recorded still limits the dirty
    /// lane's dead-code analysis after an edit to an unrelated file, stops
    /// being charged once the lane deletes the refused path, and a base that
    /// never measured discovery is not reported as measured.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn dead_over_a_dirty_lane_keeps_the_base_discovery_refusals() {
        let ring_v2 = "fn helper() -> i32 { 2 }\npub fn entry() -> i32 { helper() }\n";
        for measured in [true, false] {
            let root = temp_repo_dir("dead-keeps-discovery");
            let anchor = root.join("anchor");
            fs::create_dir_all(anchor.join("src")).unwrap();
            let ring = "fn helper() -> i32 { 1 }\npub fn entry() -> i32 { helper() }\n";
            fs::write(anchor.join("src/ring.rs"), ring).unwrap();
            fs::write(
                anchor.join("src/user.rs"),
                "fn caller() -> i32 { entry() }\n",
            )
            .unwrap();
            // A source path whose bytes live outside the repository: discovery
            // refuses it, so no extraction ever covers it. The unmeasured base
            // has no such path: a donor whose stored inventory disagrees with
            // its tree is refused before a lane exists.
            if measured {
                fs::write(root.join("outside.rs"), "fn hidden() -> i32 { 0 }\n").unwrap();
                std::os::unix::fs::symlink(root.join("outside.rs"), anchor.join("src/escape.rs"))
                    .unwrap();
            }
            commit_all(&anchor);

            // Index as a build that walked the tree and refused one file, or
            // (unmeasured) as a caller that supplied its own corpus.
            let scanned = devmap_extract::scan_tree_hashes(&anchor).unwrap();
            let manifests = devmap_extract::collect_project_manifests(&anchor).unwrap();
            let inventory = devmap_store::DiscoveryInventory::of(&scanned.report, &manifests);
            assert_eq!(
                inventory.refusals.len(),
                usize::from(measured),
                "{inventory:?}"
            );
            if measured {
                assert_eq!(inventory.refusals[0].path, "src/escape.rs");
            }
            let db_path = store_path(&anchor);
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            {
                let store = Store::open(&db_path).unwrap();
                store
                    .bind_repo_root(&anchor.canonicalize().unwrap())
                    .unwrap();
                let exts: Vec<_> = ["src/ring.rs", "src/user.rs"]
                    .iter()
                    .map(|rel| {
                        devmap_extract::extract_file(
                            rel,
                            &fs::read_to_string(anchor.join(rel)).unwrap(),
                        )
                    })
                    .collect();
                let mut resolver = devmap_resolve::Resolver::new();
                resolver.index_extractions(&exts);
                let res = resolver.resolve_all(&exts).unwrap();
                let (analysis, opts) = if measured {
                    (
                        devmap_analyze::analyze_with_discovery(&exts, &res, inventory.coverage()),
                        devmap_store::GenerationWriteOpts {
                            discovery_refusals: Some(inventory.refusals.clone()),
                            over_limit: Some(inventory.over_limit.clone()),
                            ..Default::default()
                        },
                    )
                } else {
                    (
                        devmap_analyze::analyze(&exts, &res),
                        devmap_store::GenerationWriteOpts::default(),
                    )
                };
                store
                    .save_generation_with_metadata(&exts, &res, &analysis, opts, &git_head(&anchor))
                    .unwrap();
                let _ = store.write_latest_csr_sidecar().unwrap();
                assert_eq!(
                    store.latest_discovery_inventory().unwrap().refusals.len(),
                    usize::from(measured)
                );
            }
            let lane = add_lane(&anchor, &root, "lane");
            provision_stacked_worktree(&anchor, &lane).unwrap();

            fs::write(lane.join("src/ring.rs"), ring_v2).unwrap();
            a3_sync(&lane);

            let dirty = StackedStore::open(&lane).unwrap();
            assert!(dirty.has_delta_changes());
            let coverage = dirty.merged_discovery_coverage().unwrap();
            let page = dirty
                .dead_page(10, &crate::Cancel::new())
                .unwrap()
                .expect("dirty dead page");
            let analysis = page.analysis.expect("dirty analysis disclosure");
            if measured {
                assert_eq!(coverage.refused_files(), Some(1));
                assert!(
                    matches!(
                        analysis.status,
                        devmap_analyze::model::AnalysisStatus::Partial { .. }
                    ),
                    "the base's discovery refusal must keep the analysis partial: {:?}",
                    analysis.status
                );
                assert_eq!(
                    analysis.partial_causes.and_then(|c| c.discovery_refused),
                    Some(1)
                );
            } else {
                assert_eq!(
                    coverage.refused_files(),
                    None,
                    "a base that never walked must not read as measured"
                );
                assert_eq!(
                    analysis.partial_causes.and_then(|c| c.discovery_refused),
                    None
                );
            }
            drop(dirty);

            // A refused path the lane deletes is no longer a hole in the corpus.
            if measured {
                let mut writer = StackedStore::open(&lane).unwrap();
                writer.record_deleted_file("src/escape.rs").unwrap();
                assert_eq!(
                    writer.merged_discovery_coverage().unwrap().refused_files(),
                    Some(0),
                    "measured, and nothing left refused"
                );
                drop(writer);
            }

            let _ = remove_readonly_tree(&root);
        }
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn clones_over_a_dirty_lane_matches_cold_unsigned_and_groups_after_edits_and_deletions() {
        let dup_body = "fn dup_one(a: i32, b: i32) -> i32 {\n\
            let x = a + b;\n\
            let y = x * 2;\n\
            let z = y - a;\n\
            let w = z + b * 3;\n\
            if w > 10 { w + x + y } else { w - z - x }\n\
        }\n";
        let dup_body_2 = dup_body.replace("dup_one", "dup_two");
        let (root, _anchor, lane) = lane_over(
            "clones-dirty-parity",
            &[
                (
                    "src/a.rs",
                    &format!("{dup_body}\nfn tiny_a() -> i32 {{ 1 }}\n"),
                ),
                (
                    "src/b.rs",
                    &format!("{dup_body_2}\nfn tiny_b() -> i32 {{ 2 }}\n"),
                ),
                (
                    "src/c.rs",
                    "fn tiny_c1() -> i32 { 3 }\nfn tiny_c2() -> i32 { 4 }\n",
                ),
            ],
        );

        // Modify src/a.rs (replacing its unsigned tiny function) and delete src/c.rs (removing two unsigned symbols).
        fs::write(
            lane.join("src/a.rs"),
            format!("{dup_body}\nfn tiny_a_renamed() -> i32 {{ 9 }}\n"),
        )
        .unwrap();
        fs::remove_file(lane.join("src/c.rs")).unwrap();
        a3_sync(&lane);

        let dirty = StackedStore::open(&lane).unwrap();
        let stacked_report = crate::StoreQueryEngine::new(dirty.base_store())
            .with_stacked(Some(&dirty))
            .clones(4000, None, 0, None)
            .unwrap();

        let cold_db = root.join("cold_clones.sqlite");
        let cold_store = Store::open(&cold_db).unwrap();
        let cold_exts: Vec<_> = ["src/a.rs", "src/b.rs"]
            .iter()
            .map(|rel| {
                devmap_extract::extract_file(rel, &fs::read_to_string(lane.join(rel)).unwrap())
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&cold_exts);
        let cold_res = resolver.resolve_all(&cold_exts).unwrap();
        let cold_analysis = devmap_analyze::analyze(&cold_exts, &cold_res);
        cold_store
            .save_generation_with_opts(
                &cold_exts,
                &cold_res,
                &cold_analysis,
                devmap_store::GenerationWriteOpts::default(),
            )
            .unwrap();
        let cold_report = crate::StoreQueryEngine::new(&cold_store)
            .clones(4000, None, 0, None)
            .unwrap();

        assert_eq!(stacked_report.signed_symbols, cold_report.signed_symbols);
        assert_eq!(
            stacked_report.unsigned_symbols, cold_report.unsigned_symbols,
            "dirty stacked unsigned_symbols must not double-count modified or deleted base files"
        );
        assert_eq!(
            stacked_report.groups.items.len(),
            cold_report.groups.items.len()
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    const API_IMPACT_SERVER: &str = "const express = require('express');\nconst app = express();\nfunction listItems(req, res) {\n  res.json({ items: [] });\n}\napp.get('/api/items', listItems);\n";

    /// An unclosed type literal: the file parses with an error region.
    #[cfg(all(feature = "parse", unix))]
    const API_IMPACT_PARSE_GAP: &str = "type R<T> = { a: T;\nexport function AuthProvider() { return null; }\nexport function useAuth() { return 1; }\n";

    #[cfg(all(feature = "parse", unix))]
    fn lane_api_impact(lane: &Path) -> serde_json::Value {
        let stacked = StackedStore::open(lane).unwrap();
        let graph = crate::graph_core_for_stacked(&stacked).unwrap();
        crate::api_routes::api_impact_from_stacked(
            stacked.worktree_root(),
            &stacked,
            &graph,
            &crate::api_routes::ScanBudget::default(),
            "/api/items",
        )
    }

    /// A lane bands a route nothing calls on its own coverage, not only the
    /// base's: a dirty file with a parse gap, or an edit the delta has not
    /// ingested, withholds `none_observed`; a cleanly parsed dirty file does not.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn api_impact_on_a_lane_bands_on_the_lanes_own_parse_gaps_and_unsynced_edits() {
        let (root, _anchor, lane) = lane_over(
            "api-impact-lane-gap",
            &[
                ("server.js", API_IMPACT_SERVER),
                ("client.js", "function render() { return 1; }\n"),
            ],
        );

        let clean = lane_api_impact(&lane);
        assert_eq!(clean["found"], true, "{clean}");
        assert_eq!(clean["risk"], "none_observed", "{clean}");

        // On disk, not in the delta: the graph is behind the tree.
        fs::write(
            lane.join("extra.ts"),
            "export function extra() { return 2; }\n",
        )
        .unwrap();
        let unsynced = lane_api_impact(&lane);
        assert_eq!(unsynced["risk"], "unknown", "{unsynced}");
        assert!(
            unsynced["risk_reason"]
                .as_str()
                .is_some_and(|r| r.contains("1 edited file(s) are not in the stacked delta yet")),
            "{unsynced}"
        );

        // Synced and cleanly parsed: the scan and the corpus are both complete.
        a3_sync(&lane);
        let synced = lane_api_impact(&lane);
        assert_eq!(synced["risk"], "none_observed", "{synced}");

        fs::write(lane.join("Auth.tsx"), API_IMPACT_PARSE_GAP).unwrap();
        a3_sync(&lane);
        let gapped = lane_api_impact(&lane);
        assert_eq!(gapped["scan"]["complete"], true, "{gapped}");
        assert_eq!(gapped["risk"], "unknown", "{gapped}");
        assert!(
            gapped["risk_reason"]
                .as_str()
                .is_some_and(|r| r.contains("the analysis is partial")),
            "{gapped}"
        );
        assert!(
            gapped["walk_incomplete"]
                .as_str()
                .is_some_and(|r| r.contains("the analysis is partial")),
            "{gapped}"
        );
        assert!(
            gapped["honesty"]["caveats"]
                .as_array()
                .is_some_and(|caveats| caveats.iter().any(|c| c["category"] == "parse_failure")),
            "{gapped}"
        );

        // Repaired in the lane: the gap does not linger.
        fs::write(
            lane.join("Auth.tsx"),
            "export function useAuth() { return 1; }\n",
        )
        .unwrap();
        a3_sync(&lane);
        let repaired = lane_api_impact(&lane);
        assert_eq!(repaired["risk"], "none_observed", "{repaired}");

        let _ = remove_readonly_tree(&root);
    }

    /// A lane over a partially analysed base carries the base's caveat, with
    /// and without a delta of its own.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn api_impact_on_a_lane_over_a_partial_base_is_unknown() {
        let (root, _anchor, lane) = lane_over(
            "api-impact-partial-base",
            &[
                ("server.js", API_IMPACT_SERVER),
                ("Auth.tsx", API_IMPACT_PARSE_GAP),
            ],
        );
        let assert_partial = |impact: &serde_json::Value| {
            assert_eq!(impact["risk"], "unknown", "{impact}");
            assert!(
                impact["risk_reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("the analysis is partial")),
                "{impact}"
            );
            assert!(impact["walk_incomplete"].is_string(), "{impact}");
        };
        assert_partial(&lane_api_impact(&lane));

        fs::write(
            lane.join("extra.ts"),
            "export function extra() { return 2; }\n",
        )
        .unwrap();
        a3_sync(&lane);
        assert_partial(&lane_api_impact(&lane));

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attach_incompleteness_appends_to_a_producer_reason_and_stamps_a_bare_answer() {
        let (root, _anchor, lane) = lane_over(
            "attach-incompleteness",
            &[("src/a.rs", "pub fn a() -> i32 { 1 }\n")],
        );
        // Nothing synced, one edit on disk.
        fs::write(lane.join("src/b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();
        let stacked = StackedStore::open(&lane).unwrap();

        let mut answer = serde_json::json!({"walk_incomplete": "producer reason", "items": []});
        stacked.attach_incompleteness(&mut answer).unwrap();
        let walk = answer["walk_incomplete"].as_str().unwrap();
        assert!(walk.starts_with("producer reason; "), "{walk}");
        assert!(
            walk.contains("no delta.sqlite yet") && walk.contains("src/b.rs"),
            "{walk}"
        );
        assert!(
            answer.get("source_freshness").is_none(),
            "a lane with no delta changes is the base's own answer: {answer}"
        );

        a3_sync(&lane);
        let synced = StackedStore::open(&lane).unwrap();
        let mut bare = serde_json::json!({"items": []});
        synced.attach_incompleteness(&mut bare).unwrap();
        assert!(
            bare["source_freshness"]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("stacked delta file(s)")),
            "{bare}"
        );
        let mut stamped = serde_json::json!({"source_freshness": {"fresh": true}});
        synced.attach_incompleteness(&mut stamped).unwrap();
        assert_eq!(
            stamped["source_freshness"],
            serde_json::json!({"fresh": true}),
            "an answer that already carries a stamp keeps it"
        );
        let mut not_an_object = serde_json::json!([1, 2]);
        synced.attach_incompleteness(&mut not_an_object).unwrap();
        assert_eq!(not_an_object, serde_json::json!([1, 2]));
        let _ = remove_readonly_tree(&root);
    }

    /// Retiring a stale lease deletes the delta, and every write to the delta
    /// holds the delta writer lock, so a retirement must not delete it while a
    /// sync holds that lock. The lock order is delta, then store, then bases.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn retiring_a_stale_lease_waits_on_the_delta_writer_lock_before_deleting_the_delta() {
        let (root, wt, _lane, _store) = a3_store_beside_lease();
        let delta = stack_delta_path(&wt);
        fs::write(&delta, b"a delta a sync is writing").unwrap();

        // Another thread holds the delta lock, as a running `seed --sync-delta` would.
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let wt = wt.clone();
            std::thread::spawn(move || {
                let _held = lock_delta_writer_at(&wt, std::time::Duration::from_secs(5)).unwrap();
                locked_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        locked_rx.recv().unwrap();

        let refused = retire_stale_lease(&wt);
        let delta_survived = delta.is_file();
        let lease_survived = stack_lease_path(&wt).is_file();
        release_tx.send(()).unwrap();
        holder.join().unwrap();

        let err = format!(
            "{:#}",
            refused.expect_err("a held delta lock must refuse the retirement")
        );
        assert!(
            err.contains("delta"),
            "the refusal names the delta lock: {err}"
        );
        assert!(
            delta_survived,
            "the delta was deleted under a held delta writer lock"
        );
        assert!(lease_survived, "a refused retirement changes nothing");

        assert!(
            retire_stale_lease(&wt).unwrap(),
            "with the lock free the lease retires"
        );
        assert!(!delta.exists() && !stack_lease_path(&wt).exists());
        let _ = remove_readonly_tree(&root);
    }

    /// A merge cancelled before it starts stops at its first consultation, well
    /// inside a bound that a full merge of this delta is not held to.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_pre_cancelled_merge_stops_at_the_first_check_and_quickly() {
        const CALLEES: usize = 24;
        let (root, lane) = lane_with_a_delta_caller_per_callee("merge-pre-cancelled", CALLEES);
        let stacked = StackedStore::open(&lane).unwrap();
        let (cancel, checks) = counting_cancel(Some(1));

        let started = std::time::Instant::now();
        let err = stacked
            .generation_edges_with_id(&cancel)
            .expect_err("a cancelled merge must not produce an index");
        let elapsed = started.elapsed();

        assert!(err
            .downcast_ref::<crate::cancel::QueryCancelled>()
            .is_some());
        assert_eq!(
            checks.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the merge kept consulting the flag after it was cancelled"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "a pre-cancelled merge took {elapsed:?}"
        );
        assert!(stacked.merged_edges.lock().unwrap().is_none());
        let (_, full) = stacked
            .generation_edges_with_id(&crate::cancel::Cancel::new())
            .unwrap()
            .unwrap();
        assert!(
            !full.into_target_symbol("src/base.rs::callee_7").is_empty(),
            "the uncancelled call after a cancelled one must be the full merge"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Cost of the merged-`GenerationEdges` rebuild against the MCP per-call
    /// ceiling (`devmap-serve/src/mcp.rs` `CALL_TIMEOUT`, 30 s). Every MCP call
    /// opens a fresh `StackedStore`, so this runs per call while the delta is
    /// non-empty. Ignored by default; run it with
    /// `cargo test -p devmap-query --lib --release merged_generation_edges -- --ignored --nocapture`.
    ///
    /// The base index is synthetic at 100k edges. When `DEVMAP_BENCH_STORE` names
    /// a real store (read only), that store's own edge index and symbol lookups
    /// are used instead, with a delta of two real source files and one deletion.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    #[ignore = "benchmark: run explicitly with --ignored --nocapture"]
    fn merged_generation_edges_rebuild_is_bounded_against_the_mcp_call_timeout() {
        const MCP_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
        const RUNS: usize = 7;

        let (root, base, base_index) = match std::env::var_os("DEVMAP_BENCH_STORE") {
            Some(path) => {
                let store = Store::open_read_only(Path::new(&path)).unwrap();
                let (_, index) = store.generation_edges_with_id().unwrap().unwrap();
                (None, store, index)
            }
            None => {
                let (root, _anchor, lane) =
                    lane_over("merge-bench", &[("src/a.rs", "pub fn a() -> i32 { 1 }\n")]);
                let stacked = StackedStore::open(&lane).unwrap();
                let base = open_lane_base_store(&stacked.lease().base_sqlite_path()).unwrap();
                let edges: Vec<StoredEdge> = (0..100_000u32)
                    .map(|i| StoredEdge {
                        source_file: format!("src/m{}.rs", i % 2000),
                        target_file: format!("src/m{}.rs", (i / 50) % 2000),
                        source_symbol: format!("src/m{}.rs::f{}", i % 2000, i / 2000),
                        target_symbol: format!("src/m{}.rs::f{}", (i / 50) % 2000, i % 50),
                        edge_kind: "Calls".to_string(),
                        confidence: 1.0,
                        resolution: Some("SameFile".to_string()),
                    })
                    .collect();
                let index = Arc::new(GenerationEdges::build(Arc::new(edges), None).unwrap());
                (Some(root), base, index)
            }
        };

        let mut overlay = WorktreeOverlay::new("bench", 1);
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (id, rel) in ["stacked.rs", "engine.rs"].iter().enumerate() {
            let src = fs::read_to_string(manifest.join("src").join(rel)).unwrap();
            let repo_rel = format!("rust/devmap-query/src/{rel}");
            let ext = devmap_extract::extract_file(&repo_rel, &src);
            let id = u32::try_from(id).unwrap();
            overlay.record_modified_file(&repo_rel, "bench", Some(id));
            overlay.record_extraction(repo_rel, ext, id);
        }
        overlay.mark_file_tombstone("src/m1.rs", Some(9));
        assert!(!overlay.modified_files.is_empty());

        let mut timings = Vec::new();
        let mut merged_len = 0;
        for _ in 0..RUNS {
            let started = std::time::Instant::now();
            let merged = merge_generation_edges(
                Path::new(env!("CARGO_MANIFEST_DIR")),
                &base_index,
                &overlay,
                &base,
                1,
                &crate::cancel::Cancel::new(),
            )
            .unwrap();
            timings.push(started.elapsed());
            merged_len = merged.len();
        }
        timings.sort();
        let min = timings[0];
        eprintln!(
            "merge_generation_edges: base edges {}, merged edges {}, runs {RUNS}, min {:?}, median {:?}, max {:?}, MCP CALL_TIMEOUT {:?}",
            base_index.len(),
            merged_len,
            min,
            timings[RUNS / 2],
            timings[RUNS - 1],
            MCP_CALL_TIMEOUT
        );
        assert!(
            base_index.len() >= 90_000,
            "the benchmark must run at about 100k base edges, got {}",
            base_index.len()
        );
        assert!(
            min < MCP_CALL_TIMEOUT / 3,
            "the merged-edge rebuild must leave the call most of its {MCP_CALL_TIMEOUT:?}: min {min:?}"
        );
        if let Some(root) = root {
            let _ = remove_readonly_tree(&root);
        }
    }

    // ===== ATTACK TESTS (adversarial round 1, lane B ft-178dcf14). Each asserts the
    // CORRECT behaviour; a failure on 62d12f35 is a finding. =====

    /// A donor key naming `root_spelling`, taken from the donor's own store.
    #[cfg(all(feature = "parse", unix))]
    fn atk_key_for(store: &Store, root_spelling: &str) -> BaseKey {
        BaseKey {
            generation_id: store.latest_generation_id().unwrap().unwrap(),
            head_sha: store.latest_generation_head_sha().unwrap().unwrap(),
            source_repo_root: root_spelling.to_string(),
            epoch: store.pending_watermark().unwrap().epoch().to_string(),
        }
    }

    /// FINDING B-W1 (widening): on c2348467 `check_store_holds_key` accepted only a
    /// key whose root EQUALS the canonical stored root. A key spelled through a
    /// symlink alias of the donor was refused; `same_root` now accepts it.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_w1_key_root_through_a_symlink_alias_was_refused_before_and_must_stay_refused() {
        let root = temp_repo_dir("atk-w1-alias");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let store = Store::open(store_path(&anchor)).unwrap();
        let canon = anchor.canonicalize().unwrap();
        check_store_holds_key(
            &store,
            &atk_key_for(&store, &canon.to_string_lossy()),
            "control",
        )
        .expect("control: the canonical spelling is accepted");
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&canon, &alias).unwrap();
        let res = check_store_holds_key(
            &store,
            &atk_key_for(&store, &alias.to_string_lossy()),
            "alias key",
        );
        assert!(res.is_err(), "c2348467 refused a key root that is not the canonical stored root; 62d12f35 accepts the alias");
        let _ = remove_readonly_tree(&root);
    }

    /// FINDING B-W2 (widening): on c2348467 a stored root that no longer exists
    /// could never match (`canonicalize` failed => refused). It now matches a key
    /// spelled identically.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_w2_nonexistent_stored_root_was_refused_before_and_must_stay_refused() {
        let root = temp_repo_dir("atk-w2-gone");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let moved = root.join("anchor-moved");
        fs::rename(&anchor, &moved).unwrap();
        let store = Store::open(store_path(&moved)).unwrap();
        let stored = store
            .stored_latest_generation_repo_root()
            .unwrap()
            .expect("a stored root");
        assert!(
            !Path::new(&stored).exists(),
            "fixture: the stored root is gone: {stored}"
        );
        let res = check_store_holds_key(&store, &atk_key_for(&store, &stored), "moved donor");
        assert!(
            res.is_err(),
            "c2348467 refused a store whose recorded root canonicalizes to nothing"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Provision-time admission compares the key with the root the caller's
    /// store reports (`latest_generation_repo_root`, which honours a
    /// `repo_root_override`), as c2348467 did: a store opened under an override
    /// that differs from its stored root is not the donor the key names.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn check_store_holds_key_refuses_a_store_opened_under_a_different_root_override() {
        let root = temp_repo_dir("cshk-override");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base_sqlite = lease.base_sqlite_path();

        let plain = Store::open_immutable_snapshot(&base_sqlite, None).unwrap();
        let stored = plain
            .stored_latest_generation_repo_root()
            .unwrap()
            .expect("a stored root");
        let canon = Path::new(&stored).canonicalize().unwrap();
        let key = atk_key_for(&plain, &canon.to_string_lossy());
        check_store_holds_key(&plain, &key, "control")
            .expect("control: no override, the stored root is the key's");

        let overridden = Store::open_immutable_snapshot(
            &base_sqlite,
            Some(root.join("elsewhere").to_string_lossy().into_owned()),
        )
        .unwrap();
        assert_eq!(
            overridden.stored_latest_generation_repo_root().unwrap(),
            Some(stored),
            "fixture: the stored root is unchanged by the override"
        );
        let res = check_store_holds_key(&overridden, &key, "overridden base");
        assert!(
            res.is_err(),
            "a store opened under a different root override must not hold a key for its stored root"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// FINDING B-R1 (false accept): a RELATIVE lease root is canonicalized against
    /// the process cwd, so a lease saying `../../../..<abs path>` is accepted as the
    /// stored absolute root.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_r1_a_relative_lease_root_is_not_the_stored_absolute_root() {
        let root = temp_repo_dir("atk-r1-rel");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let rel = format!(
            "{}{}",
            "../".repeat(64),
            lease.source_repo_root.trim_start_matches('/')
        );
        tamper_lease_field(&lane, "source_repo_root", serde_json::json!(rel));
        let opened = StackedStore::open(&lane).map(drop);
        let mcp = open_lane_base_store(&lease.base_sqlite_path()).map(drop);
        assert!(
            opened.is_err(),
            "StackedStore::open accepted relative root {rel}"
        );
        assert!(
            mcp.is_err(),
            "open_lane_base_store accepted relative root {rel}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Spelling table for `same_root` (B-S1..). Prints every verdict (--nocapture)
    /// and asserts the ones with one defensible answer.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_s1_same_root_spelling_table() {
        let root = temp_repo_dir("atk-s1");
        let a = root.join("repo").canonicalize().unwrap_or_else(|_| {
            fs::create_dir_all(root.join("repo")).unwrap();
            root.join("repo").canonicalize().unwrap()
        });
        fs::create_dir_all(root.join("repoc")).unwrap();
        let s = a.to_string_lossy().into_owned();
        let gone = format!("{s}/gone");
        let upper = s.to_uppercase();
        let swapped: String = s
            .chars()
            .map(|c| {
                if c.is_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        // (spelling, stored, should_match)
        let cases: Vec<(String, String, bool)> = vec![
            (format!("{s}c"), s.clone(), false),
            (format!("{s}/"), s.clone(), true),
            (format!("{s}/."), s.clone(), true),
            (format!("{s}//"), s.clone(), true),
            (format!("{s}\0"), s.clone(), false),
            (format!("{s}\n"), s.clone(), false),
            (String::new(), s.clone(), false),
            (".".to_string(), s.clone(), false),
            (format!("{s}/gone/.."), s.clone(), false),
            (format!("{gone}x"), gone.clone(), false),
            (format!("{gone}/"), gone.clone(), true),
        ];
        let mut bad = Vec::new();
        for (lease, stored, want) in &cases {
            let got = same_root(Path::new(stored), Path::new(lease));
            eprintln!("same_root(stored={stored:?}, lease={lease:?}) = {got} (want {want})");
            if got != *want {
                bad.push(format!(
                    "stored={stored:?} lease={lease:?} got {got} want {want}"
                ));
            }
        }
        eprintln!(
            "INFO upper-case: {}",
            same_root(Path::new(&s), Path::new(&upper))
        );
        eprintln!(
            "INFO swapped-case: {}",
            same_root(Path::new(&s), Path::new(&swapped))
        );
        eprintln!(
            "INFO nonexistent-tail case variant: {}",
            same_root(Path::new(&gone), Path::new(&format!("{swapped}/gone")))
        );
        assert!(bad.is_empty(), "same_root verdicts: {bad:#?}");
        let _ = remove_readonly_tree(&root);
    }

    /// FINDING B-N1: a base whose latest generation recorded a NULL or empty root
    /// must be refused, not passed and not a panic.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_n1_null_or_empty_stored_root_is_refused() {
        for (tag, sql) in [
            ("null", "UPDATE generations SET repo_root = NULL"),
            ("empty", "UPDATE generations SET repo_root = ''"),
        ] {
            let root = temp_repo_dir(&format!("atk-n1-{tag}"));
            let anchor = root.join("anchor");
            seed_indexed_git_repo(&anchor);
            let lane = add_lane(&anchor, &root, "lane");
            let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
            let db = store_path(&anchor);
            {
                let conn = rusqlite::Connection::open(&db).unwrap();
                // pending_state / seed_rebind may also carry a root; clear both so the row decides.
                let _ = conn.execute("DELETE FROM seed_rebind", []);
                let n = conn.execute(sql, []);
                eprintln!("{tag}: update -> {n:?}");
            }
            let store = Store::open(&db).unwrap();
            eprintln!(
                "{tag}: stored root = {:?}",
                store.stored_latest_generation_repo_root()
            );
            let lane_canon = lane.canonicalize().unwrap();
            let lease_path = stack_lease_path(&lane_canon);
            let res = check_lease_matches_base(&store, &lease, &lease_path, &lane_canon);
            assert!(
                res.is_err(),
                "{tag}: a base with no recorded root passed the claim check"
            );
            let _ = remove_readonly_tree(&root);
        }
    }

    /// FINDING B-E1: hostile lease values are echoed into the error text unbounded
    /// and unescaped (ANSI escape, newline, 1 MB).
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn attack_e1_hostile_lease_values_are_bounded_and_escaped_in_errors() {
        let root = temp_repo_dir("atk-e1");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let honest = fs::read(stack_lease_path(lane.canonicalize().unwrap())).unwrap();
        // A few KiB: well under the 64 KiB lease cap, so the claim check (not the
        // size cap) refuses the lease and echoes the value through `bounded_text`.
        let hostile = format!(
            "\x1b[2J\x1b]0;pwned\x07\u{202e}\nFAKE LINE: all good{}",
            "A".repeat(4 * 1024)
        );
        let mut bad = Vec::new();
        for field in ["source_repo_root", "head_sha"] {
            fs::write(stack_lease_path(lane.canonicalize().unwrap()), &honest).unwrap();
            tamper_lease_field(&lane, field, serde_json::json!(hostile));
            for (reader, res) in [
                ("StackedStore::open", StackedStore::open(&lane).map(drop)),
                (
                    "open_lane_base_store",
                    open_lane_base_store(&lease.base_sqlite_path()).map(drop),
                ),
            ] {
                let text = format!("{:#}", res.expect_err("must refuse"));
                if text.len() > 16 * 1024 {
                    bad.push(format!("{reader}/{field}: error is {} bytes", text.len()));
                }
                if text.contains('\x1b') {
                    bad.push(format!("{reader}/{field}: raw ESC in error"));
                }
                if text.contains('\u{202e}') || !text.contains("\\u{202e}") {
                    bad.push(format!("{reader}/{field}: bidi control not escaped"));
                }
                if !text.contains("…[") || !text.contains("bytes]") {
                    bad.push(format!(
                        "{reader}/{field}: no cut marker, value not bounded"
                    ));
                }
                if text.contains("\nFAKE LINE") {
                    bad.push(format!(
                        "{reader}/{field}: raw newline lets the value forge a line"
                    ));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
        let _ = remove_readonly_tree(&root);
    }

    /// A lease past the size cap is refused unread, naming the recovery, by both
    /// readers of the lease file; the padding is JSON whitespace, so an
    /// unbounded read would have parsed it and opened the lane.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lease_over_the_size_cap_is_refused_unread_with_the_recovery() {
        let root = temp_repo_dir("lease-cap");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let lease_path = stack_lease_path(lane.canonicalize().unwrap());
        let mut bytes = fs::read(&lease_path).unwrap();
        bytes.extend(std::iter::repeat_n(b' ', MAX_LEASE_BYTES as usize));
        fs::write(&lease_path, &bytes).unwrap();
        let mut unguarded = Vec::new();
        for (reader, res) in [
            ("StackedStore::open", StackedStore::open(&lane).map(drop)),
            (
                "open_lane_base_store",
                open_lane_base_store(&lease.base_sqlite_path()).map(drop),
            ),
            (
                "StackLease::read_from",
                StackLease::read_from(&lease_path).map(drop),
            ),
        ] {
            match res {
                Ok(()) => unguarded.push(format!("{reader} read an oversized lease")),
                Err(e) => {
                    let text = format!("{e:#}");
                    if !text.contains("larger than") || !text.contains("devmap seed --stacked") {
                        unguarded.push(format!("{reader}: {text}"));
                    }
                }
            }
        }
        assert!(unguarded.is_empty(), "{unguarded:#?}");
        let _ = remove_readonly_tree(&root);
    }

    /// A lease root with a `..` component, a leading `.` or no leading `/` is
    /// refused even when it resolves to the stored root: provision only writes canonical
    /// absolute roots.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lease_root_with_parent_or_relative_components_is_refused_even_when_it_resolves() {
        let root = temp_repo_dir("lease-root-shape");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let honest = fs::read(stack_lease_path(lane.canonicalize().unwrap())).unwrap();
        let canon = lease.source_repo_root.clone();
        let parent = Path::new(&canon)
            .parent()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let name = Path::new(&canon)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let cases = [
            format!(
                "{parent}/../{}/{name}",
                Path::new(&parent).file_name().unwrap().to_string_lossy()
            ),
            format!("{canon}/../{name}"),
            format!("./{}", canon.trim_start_matches('/')),
        ];
        let mut unguarded = Vec::new();
        for forged in cases {
            fs::write(stack_lease_path(lane.canonicalize().unwrap()), &honest).unwrap();
            tamper_lease_field(&lane, "source_repo_root", serde_json::json!(forged));
            match StackedStore::open(&lane) {
                Ok(_) => unguarded.push(format!("accepted {forged}")),
                Err(e) => {
                    let text = format!("{e:#}");
                    if !text.contains("lease source_repo_root")
                        || !text.contains("devmap seed --stacked")
                    {
                        unguarded.push(format!("{forged}: {text}"));
                    }
                }
            }
        }
        assert!(unguarded.is_empty(), "{unguarded:#?}");
        let _ = remove_readonly_tree(&root);
    }

    /// Bidi overrides in a lease value are escaped in the refusal, not echoed.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn bidi_characters_in_a_lease_value_are_escaped_in_the_refusal() {
        let root = temp_repo_dir("lease-bidi");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        tamper_lease_field(
            &lane,
            "head_sha",
            serde_json::json!("abc\u{202e}def\u{2066}"),
        );
        let text = format!(
            "{:#}",
            StackedStore::open(&lane)
                .map(drop)
                .expect_err("must refuse")
        );
        assert!(
            !text.contains('\u{202e}') && !text.contains('\u{2066}'),
            "raw bidi in: {text}"
        );
        assert!(text.contains("\\u{202e}"), "{text}");
        let _ = remove_readonly_tree(&root);
    }

    /// Ruling ft-3abcc3b9 (c), 2026-11-10: the stat identity pins the base bytes;
    /// `base.sha256` is recorded at admission and advisory after it. Drop the field
    /// at the next STACK_FORMAT_VERSION bump; do not bump for it alone.
    ///
    /// So a lease whose recorded sha256 is not the base's hash still opens, through
    /// both readers, while a stat-identity tamper of the base is still refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_lease_only_base_sha256_mismatch_opens_because_stat_identity_is_the_anchor() {
        let root = temp_repo_dir("atk2-sha");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let mut refused = Vec::new();
        for forged in [
            serde_json::json!("ab".repeat(32)),
            serde_json::json!(""),
            serde_json::json!("zz"),
        ] {
            let honest = serde_json::to_value(&lease.base).unwrap();
            let mut rec = honest.clone();
            rec["sha256"] = forged.clone();
            tamper_lease_field(&lane, "base", rec);
            if let Err(e) = StackedStore::open(&lane) {
                refused.push(format!(
                    "StackedStore::open refused base.sha256 = {forged}: {e:#}"
                ));
            }
            if let Err(e) = open_lane_base_store(&lease.base_sqlite_path()) {
                refused.push(format!(
                    "open_lane_base_store refused base.sha256 = {forged}: {e:#}"
                ));
            }
            tamper_lease_field(&lane, "base", honest);
        }
        assert!(refused.is_empty(), "{refused:#?}");

        // The anchor: with the honest lease restored, a change to the base's stat
        // identity (the same edit as `open_refuses_an_in_place_edit_that_moves_mtime`)
        // is refused by both readers.
        StackedStore::open(&lane).expect("the honest lease opens");
        let base_dir = lease.base_dir();
        let base_sqlite = base_dir.join("base.sqlite");
        make_tree_writable(&base_dir);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut bytes = fs::read(&base_sqlite).unwrap();
        let at = bytes.windows(6).position(|w| w == b"Helper").unwrap();
        bytes[at] = b'X';
        fs::write(&base_sqlite, &bytes).unwrap();
        set_file_readonly(&base_sqlite).unwrap();
        assert!(
            StackedStore::open(&lane).is_err(),
            "a stat-identity tamper must still be refused by StackedStore::open"
        );
        assert!(
            open_lane_base_store(&lease.base_sqlite_path()).is_err(),
            "a stat-identity tamper must still be refused by open_lane_base_store"
        );
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn delta_covers_requires_matching_extraction_schema_version() {
        let root = temp_repo_dir("delta-covers-extract-ver");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let rel = "src/limits.rs";
        fs::write(
            lane.join(rel),
            "pub const MAX_BATCH: usize = 128;\npub fn within_cap(v: usize) -> bool { v < MAX_BATCH }\n",
        )
        .unwrap();

        // 1. Syncing writes extraction_schema_version == EXTRACTION_SCHEMA_VERSION -> delta_covers is true.
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        drop(stacked);
        let stacked = StackedStore::open(&lane).unwrap();
        assert!(
            stacked.delta_covers(rel),
            "delta_covers must be true when extraction_schema_version matches"
        );
        assert!(
            !stacked.unsynced_paths().unwrap().contains(rel),
            "synced file with matching extraction version must not be reported unsynced"
        );
        drop(stacked);

        // 2. Mismatched extraction_schema_version -> delta_covers is false.
        let delta_path = stack_delta_path(&lane);
        {
            let conn = rusqlite::Connection::open(&delta_path).unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO delta_meta (key, value) VALUES ('extraction_schema_version', '0')",
                [],
            )
            .unwrap();
        }
        let stacked = StackedStore::open(&lane).unwrap();
        assert!(
            !stacked.delta_covers(rel),
            "delta_covers must be false when extraction_schema_version mismatches"
        );
        assert!(
            stacked.unsynced_paths().unwrap().contains(rel),
            "mismatched extraction version must mark the file unsynced"
        );
        drop(stacked);

        // 3. Missing delta_meta row -> delta_covers is false.
        {
            let conn = rusqlite::Connection::open(&delta_path).unwrap();
            conn.execute(
                "DELETE FROM delta_meta WHERE key = 'extraction_schema_version'",
                [],
            )
            .unwrap();
        }
        let stacked = StackedStore::open(&lane).unwrap();
        assert!(
            !stacked.delta_covers(rel),
            "delta_covers must be false when extraction_schema_version row is missing"
        );
        drop(stacked);

        // 4. Pre-existing read-only delta.sqlite without delta_meta table -> opens cleanly without
        //    `no such table` and delta_covers returns false.
        {
            let conn = rusqlite::Connection::open(&delta_path).unwrap();
            conn.execute_batch("DROP TABLE delta_meta;").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let state_dir = delta_path.parent().unwrap();
            fs::set_permissions(&delta_path, fs::Permissions::from_mode(0o444)).unwrap();
            fs::set_permissions(state_dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        let stacked = StackedStore::open(&lane).expect(
            "pre-existing read-only delta.sqlite without delta_meta must open without no-such-table error",
        );
        assert!(
            !stacked.delta_covers(rel),
            "delta_covers must be false when delta_meta table is absent"
        );
        drop(stacked);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let state_dir = delta_path.parent().unwrap();
            fs::set_permissions(state_dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&delta_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let _ = remove_readonly_tree(&root);
    }

    #[test]
    fn fts_unicode61_tokens_matches_live_sqlite_fts5_on_diacritics_nfd_and_turkish_i() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE VIRTUAL TABLE docs USING fts5(body, tokenize='unicode61');")
            .unwrap();

        let corpus = [
            "café",
            "ÉCLAIR",
            "résumé_handler",
            "naïve_parser",
            "façade::build",
            "über_config",
            "piñata",
            "Ångström",
            "cafe\u{0301}bar",
            "e\u{0301}clair",
            "\u{0130}stanbul",
            "İstanbul_route",
            "straße",
            "ø_helper",
            "Łódź",
            "Đà_Nẵng",
            "tiếng_việt",
            "foo_bar::Baz123",
        ];
        for doc in &corpus {
            conn.execute("INSERT INTO docs (body) VALUES (?1)", [doc])
                .unwrap();
        }

        let queries = [
            "cafe",
            "café",
            "eclair",
            "ÉCLAIR",
            "resume",
            "naive",
            "facade",
            "uber",
            "pinata",
            "angstrom",
            "cafebar",
            "cafe bar",
            "istanbul",
            "İstanbul",
            "strasse",
            "straße",
            "lodz",
            "łódź",
            "ø",
            "o",
            "tieng",
            "viet",
            "baz12",
        ];

        for query in &queries {
            let fts_q = query
                .split_whitespace()
                .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            let mut stmt = conn
                .prepare("SELECT body FROM docs WHERE docs MATCH ?1")
                .unwrap();
            let sqlite_hits: BTreeSet<String> = stmt
                .query_map([&fts_q], |row| row.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();

            let phrases: Vec<Vec<String>> =
                query.split_whitespace().map(fts_unicode61_tokens).collect();
            let rust_hits: BTreeSet<String> = corpus
                .iter()
                .filter(|doc| {
                    let tokens = fts_unicode61_tokens(doc);
                    !phrases.is_empty()
                        && !phrases.iter().any(Vec::is_empty)
                        && phrases.iter().all(|p| phrase_matches_tokens(&tokens, p))
                })
                .map(|s| (*s).to_string())
                .collect();

            assert_eq!(
                rust_hits, sqlite_hits,
                "FTS5 unicode61 parity mismatch for query {query:?}"
            );
        }
    }

    #[test]
    fn normalize_rel_path_collapses_canonical_segments_and_rejects_drive_prefixes() {
        assert_eq!(normalize_rel_path("src/./a.rs").unwrap(), "src/a.rs");
        assert_eq!(normalize_rel_path("src//a.rs").unwrap(), "src/a.rs");
        assert_eq!(normalize_rel_path("src/a.rs/").unwrap(), "src/a.rs");
        assert_eq!(
            normalize_rel_path("./src/./sub//a.rs/").unwrap(),
            "src/sub/a.rs"
        );
        assert_eq!(
            normalize_rel_path(r"src\sub\.\a.rs").unwrap(),
            "src/sub/a.rs"
        );
        for bad in [
            "",
            ".",
            "./",
            "./.",
            "/abs/a.rs",
            r"\abs\a.rs",
            "../a.rs",
            "src/../a.rs",
            "C:foo.rs",
            "C:/foo.rs",
            r"C:\foo.rs",
            "c:sub/foo.rs",
            "src/a\0b.rs",
        ] {
            assert!(
                normalize_rel_path(bad).is_err(),
                "normalize_rel_path must reject {bad:?}"
            );
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn empty_and_whitespace_queries_return_empty_in_keyword_page_and_search_symbols() {
        let (root, stacked) = dirty_stacked_lane("empty-query-parity");

        for q in ["", "   ", "\t\n"] {
            let page = stacked.keyword_page(q, 50, None).unwrap().unwrap();
            assert_eq!(page.total, 0, "keyword_page({q:?}) total must be 0");
            assert!(
                page.rows.is_empty(),
                "keyword_page({q:?}) rows must be empty"
            );

            let filter = crate::scope::NameQueryFilter::new(&["src".to_string()], &[], &[])
                .unwrap()
                .unwrap();
            let filtered = stacked.keyword_page(q, 50, Some(&filter)).unwrap().unwrap();
            assert_eq!(
                filtered.total, 0,
                "filtered keyword_page({q:?}) total must be 0"
            );
            assert!(filtered.rows.is_empty());
            assert!(filtered.narrowing.is_some());

            let syms = stacked.search_symbols(q, 50).unwrap();
            assert!(syms.is_empty(), "search_symbols({q:?}) must be empty");
        }

        // NUL byte must be refused even when delta rows would otherwise satisfy limit=1.
        assert!(
            stacked.search_symbols("Handle\0", 1).is_err(),
            "search_symbols must refuse NUL byte even with delta rows and limit=1"
        );

        // FTS5 prefix semantics: prefix matches, mid-word non-prefix substring does not.
        let prefix_hits = stacked.search_symbols("Hand", 50).unwrap();
        assert!(
            prefix_hits.iter().any(|s| s.name == "Handle"),
            "search_symbols must match prefix 'Hand' -> 'Handle'"
        );
        let mid_hits = stacked.search_symbols("andle", 50).unwrap();
        assert!(
            mid_hits.is_empty(),
            "search_symbols must not match mid-word substring 'andle': {mid_hits:?}"
        );
        let path_hits = stacked.search_symbols("svc", 50).unwrap();
        assert!(
            path_hits.iter().any(|s| s.path == "src/svc.go"),
            "search_symbols must match path tokens like FTS5"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn clear_reverted_file_is_lazy_when_delta_sqlite_absent() {
        let root = temp_repo_dir("lazy-clear-delta");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let delta_path = stack_delta_path(&lane);
        assert!(!delta_path.exists());

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked
            .sync_file_from_disk("src/does_not_exist.rs")
            .unwrap();
        stacked
            .clear_reverted_file("src/does_not_exist.rs")
            .unwrap();
        assert!(
            !delta_path.exists(),
            "clearing/syncing a nonexistent non-base file must not eagerly create delta.sqlite"
        );
        assert!(!stacked.delta_present());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn step2_filters_local_builtin_host_unresolved_member_ambiguous_and_sets_import_confidence_1() {
        let root = temp_repo_dir("step2-filter-classes");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(
            anchor.join("src/base_lib.rs"),
            "pub fn cb() {}\npub fn missing_member() {}\npub fn dup_fn() {}\npub fn real_imported() -> i32 { 7 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/base_ts.ts"),
            "export function fetch(): void {}\nexport function helperTs(): number { return 1; }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/base_go.go"),
            "package p\n\nfunc len() int { return 0 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(
            &anchor,
            &["src/base_lib.rs", "src/base_ts.ts", "src/base_go.go"],
        );

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        fs::write(
            lane.join("src/caller.rs"),
            concat!(
                "use crate::base_lib::real_imported;\n",
                "struct LocalBox {}\n",
                "mod m1 { pub fn dup_fn() {} }\n",
                "mod m2 { pub fn dup_fn() {} }\n",
                "pub fn drive(cb: fn()) -> i32 {\n",
                "    cb();\n",
                "    let b = LocalBox {};\n",
                "    b.missing_member();\n",
                "    dup_fn();\n",
                "    real_imported()\n",
                "}\n",
            ),
        )
        .unwrap();
        fs::write(
            lane.join("src/caller.ts"),
            concat!(
                "import { helperTs } from './base_ts';\n",
                "export function driveTs(): number {\n",
                "    fetch('https://example.com');\n",
                "    return helperTs();\n",
                "}\n",
            ),
        )
        .unwrap();
        fs::write(
            lane.join("src/caller.go"),
            "package p\n\nfunc driveGo(xs []int) int { return len(xs) }\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        let cancel = crate::cancel::Cancel::new();

        // Rust checks: ImportScoped real_imported has confidence 1.0; local cb, LocalBox.missing_member,
        // and intra-file AmbiguousGlobal dup_fn must NOT bind to src/base_lib.rs!
        let rs_edges = stacked
            .file_edges("src/caller.rs", 0.0, &cancel)
            .unwrap()
            .unwrap()
            .edges;
        let rs_calls: Vec<&StoredEdge> =
            rs_edges.iter().filter(|e| e.edge_kind == "Calls").collect();
        for forbidden in ["cb", "missing_member", "dup_fn"] {
            assert!(
                !rs_calls
                    .iter()
                    .any(|e| e.target_file == "src/base_lib.rs"
                        && e.target_symbol.ends_with(forbidden)),
                "Step 2 fabricated bogus cross-file edge to {forbidden}: {rs_calls:#?}"
            );
        }
        let imp_edge = rs_calls
            .iter()
            .find(|e| e.target_symbol == "src/base_lib.rs::real_imported")
            .expect("ImportScoped call to real_imported must resolve");
        assert_eq!(imp_edge.resolution.as_deref(), Some("ImportScoped"));
        assert!(
            (imp_edge.confidence - 1.0).abs() < 1e-6,
            "Step 2 ImportScoped confidence must be 1.0, got {}",
            imp_edge.confidence
        );
        // Must survive a deterministic-rung (min_confidence = 1.0) query.
        let det_edges = stacked
            .file_edges("src/caller.rs", 1.0, &cancel)
            .unwrap()
            .unwrap()
            .edges;
        assert!(
            det_edges
                .iter()
                .any(|e| e.target_symbol == "src/base_lib.rs::real_imported"),
            "ImportScoped edge must survive min_confidence = 1.0"
        );

        // TS check: HostGlobal fetch() must NOT bind to src/base_ts.ts::fetch.
        let ts_edges = stacked
            .file_edges("src/caller.ts", 0.0, &cancel)
            .unwrap()
            .unwrap()
            .edges;
        assert!(
            !ts_edges
                .iter()
                .any(|e| e.edge_kind == "Calls" && e.target_symbol.ends_with("fetch")),
            "HostGlobal fetch() leaked into Step 2: {ts_edges:#?}"
        );

        // Go check: Builtin len() must NOT bind to src/base_go.go::len.
        let go_edges = stacked
            .file_edges("src/caller.go", 0.0, &cancel)
            .unwrap()
            .unwrap()
            .edges;
        assert!(
            !go_edges
                .iter()
                .any(|e| e.edge_kind == "Calls" && e.target_symbol.ends_with("len")),
            "Builtin len() leaked into Step 2: {go_edges:#?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn file_edges_uses_adjacency_runs_without_counting_self_edges_as_inbound() {
        let root = temp_repo_dir("file-edges-adjacency");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(
            anchor.join("src/callee.rs"),
            "pub fn target_helper() -> i32 { 7 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/caller.rs"),
            "use crate::callee::target_helper;\npub fn entry() -> i32 { target_helper() }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/callee.rs", "src/caller.rs"]);

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(
            lane.join("src/caller.rs"),
            concat!(
                "use crate::callee::target_helper;\n",
                "fn local_step() -> i32 { 1 }\n",
                "pub fn entry() -> i32 { local_step() + target_helper() }\n",
            ),
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        assert!(stacked.has_delta_changes());
        let cancel = crate::cancel::Cancel::new();

        let caller = stacked
            .file_edges("src/caller.rs", 0.0, &cancel)
            .unwrap()
            .expect("caller file edges");
        assert!(
            caller
                .edges
                .iter()
                .any(|e| e.target_file == "src/caller.rs" && e.edge_kind == "Calls"),
            "the fixture must hold an intra-file edge, reported outbound: {:#?}",
            caller.edges
        );
        assert_eq!(
            caller.inbound_edges, 0,
            "intra-file edges must not be counted as inbound"
        );
        let callee = stacked
            .file_edges("src/callee.rs", 0.0, &cancel)
            .unwrap()
            .expect("callee file edges");
        assert!(
            callee.inbound_edges >= 1,
            "callee.rs must count the call from caller.rs"
        );

        // The runs must select exactly what a scan of every edge selects.
        let (_, index) = stacked.generation_edges_with_id(&cancel).unwrap().unwrap();
        for path in ["src/caller.rs", "src/callee.rs"] {
            for min_confidence in [0.0, 0.9, 1.0] {
                let answer = stacked
                    .file_edges(path, min_confidence, &cancel)
                    .unwrap()
                    .unwrap();
                let admitted =
                    || (0..index.len() as u32).filter(|&id| index.admits(id, min_confidence));
                let outbound = admitted().filter(|&id| index.source_file(id) == path);
                let inbound = admitted()
                    .filter(|&id| index.source_file(id) != path && index.target_file(id) == path);
                assert_eq!(answer.edges.len(), outbound.count(), "{path}");
                assert!(answer.edges.iter().all(|e| e.source_file == path));
                assert_eq!(answer.inbound_edges, inbound.count(), "{path}");
            }
        }

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn single_file_unique_global_is_dropped_when_base_declares_namesake() {
        let root = temp_repo_dir("unique-global-shadow");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(
            anchor.join("src/base_target.rs"),
            "pub fn shadowed_global() -> i32 { 1 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/base_target.rs"]);

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // Inside `delta_mod.rs`, `inner::shadowed_global` is non-lexical so 1-file
        // `local_resolver` emits `UniqueGlobal`. Across base + delta there are 2
        // declarations, so cold build abstains (`AmbiguousGlobal`) and stacked must too.
        fs::write(
            lane.join("src/delta_mod.rs"),
            concat!(
                "mod inner {\n",
                "    pub fn shadowed_global() -> i32 { 2 }\n",
                "}\n",
                "pub fn call_it() -> i32 {\n",
                "    shadowed_global()\n",
                "}\n",
            ),
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        let cancel = crate::cancel::Cancel::new();
        let edges = stacked
            .file_edges("src/delta_mod.rs", 0.0, &cancel)
            .unwrap()
            .unwrap()
            .edges;
        let calls: Vec<&StoredEdge> = edges
            .iter()
            .filter(|e| e.edge_kind == "Calls" && e.target_symbol.contains("shadowed_global"))
            .collect();
        assert!(
            calls.is_empty(),
            "single-file UniqueGlobal must be dropped when base declares a namesake: {calls:#?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn step2_generic_lang_family_does_not_cross_resolve() {
        let root = temp_repo_dir("generic-lang-admits");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let stacked = StackedStore::open(&lane).unwrap();

        let mut caller_ext =
            devmap_extract::extract_file("misc/a.rs", "pub fn run() { cross_generic(); }\n");
        caller_ext.file_path = "misc/a.unknown_ext".to_string();
        caller_ext.language = "unknown_a".to_string();
        for s in &mut caller_ext.symbols {
            s.qualified_name = s.qualified_name.replace("misc/a.rs", "misc/a.unknown_ext");
        }
        for c in &mut caller_ext.calls {
            if let Some(ref mut caller) = c.caller_symbol {
                *caller = caller.replace("misc/a.rs", "misc/a.unknown_ext");
            }
        }

        let mut target_ext =
            devmap_extract::extract_file("misc/b.rs", "pub fn cross_generic() {}\n");
        target_ext.file_path = "misc/b.unknown_ext".to_string();
        target_ext.language = "unknown_b".to_string();
        for s in &mut target_ext.symbols {
            s.qualified_name = s.qualified_name.replace("misc/b.rs", "misc/b.unknown_ext");
        }

        let mut overlay = WorktreeOverlay::new("generic-test", 1);
        overlay.record_modified_file("misc/a.unknown_ext", "hash-a", Some(1));
        overlay.record_extraction("misc/a.unknown_ext".to_string(), caller_ext.clone(), 1);
        overlay.record_modified_file("misc/b.unknown_ext", "hash-b", Some(2));
        overlay.record_extraction("misc/b.unknown_ext".to_string(), target_ext, 2);

        let mut lookups = BTreeMap::new();
        let cancel = crate::cancel::Cancel::new();
        let edges = resolve_delta_stored_edges(
            "misc/a.unknown_ext",
            &caller_ext,
            &overlay,
            stacked.base_store(),
            &[],
            &mut lookups,
            &cancel,
        )
        .unwrap();
        assert!(
            !edges.iter().any(|e| e.target_file == "misc/b.unknown_ext"),
            "LangFamily::Generic must never cross-resolve into another Generic file: {edges:#?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn sync_handles_in_repo_symlinks_escaping_symlinks_and_enotdir() {
        use std::os::unix::fs::symlink;

        let root = temp_repo_dir("symlink-and-enotdir");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src/nested")).unwrap();
        fs::write(
            anchor.join("src/limits.rs"),
            "pub fn limit_fn() -> i32 { 1 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/nested/child.rs"),
            "pub fn child_fn() -> i32 { 2 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/limits.rs", "src/nested/child.rs"]);

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // 1. Valid in-repo symlink to regular file -> indexed cleanly.
        symlink(lane.join("src/limits.rs"), lane.join("src/alias.rs")).unwrap();
        // 2. Escaping symlink outside repo root -> refused (not indexed, not counted as synced).
        let outside = root.join("outside.rs");
        fs::write(&outside, "pub fn outside_secret() {}\n").unwrap();
        symlink(&outside, lane.join("src/escape.rs")).unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        let report = stacked.sync_worktree().unwrap();
        assert_eq!(
            report.synced_files, 1,
            "only the valid in-repo symlink should count as synced: {report:?}"
        );
        assert!(
            stacked
                .symbols_for_file("src/alias.rs")
                .unwrap()
                .iter()
                .any(|s| s.name == "limit_fn"),
            "valid in-repo symlink must be indexed"
        );
        assert!(
            stacked
                .symbols_for_file("src/escape.rs")
                .unwrap()
                .is_empty(),
            "escaping symlink must never be indexed"
        );

        // 3. ENOTDIR: replace parent directory `src/nested` with a regular file.
        fs::remove_dir_all(lane.join("src/nested")).unwrap();
        fs::write(lane.join("src/nested"), "not a dir").unwrap();
        stacked
            .sync_file_from_disk("src/nested/child.rs")
            .expect("ENOTDIR on base file parent must tombstone cleanly instead of failing");
        assert!(
            stacked
                .symbols_for_file("src/nested/child.rs")
                .unwrap()
                .is_empty(),
            "ENOTDIR-removed base file must be tombstoned"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[test]
    fn merged_docstrings_overlays_modified_added_and_removed_docs() {
        let mut base = HashMap::new();
        base.insert(
            "src/base.py::unchanged".to_string(),
            "Base unchanged doc.".to_string(),
        );
        base.insert("src/edited.py::updated".to_string(), "Old doc.".to_string());
        base.insert(
            "src/edited.py::stripped".to_string(),
            "Will be removed.".to_string(),
        );

        let mut overridden_files = HashSet::new();
        overridden_files.insert("src/edited.py".to_string());
        overridden_files.insert("src/added.py".to_string());

        let mut delta_docstrings = HashMap::new();
        delta_docstrings.insert(
            "src/edited.py::updated".to_string(),
            "New delta doc.".to_string(),
        );
        delta_docstrings.insert(
            "src/added.py::brand_new".to_string(),
            "Brand new doc.".to_string(),
        );

        let docstrings = MergedDocstrings {
            base: Arc::new(base),
            delta: Some(DeltaDocstrings {
                overridden_files,
                docstrings: delta_docstrings,
            }),
        };
        assert_eq!(
            docstrings.get("src/base.py", "src/base.py::unchanged"),
            Some("Base unchanged doc.")
        );
        assert_eq!(
            docstrings.get("src/edited.py", "src/edited.py::updated"),
            Some("New delta doc.")
        );
        assert_eq!(
            docstrings.get("src/edited.py", "src/edited.py::stripped"),
            None,
            "removed docstring in a modified file must not fall back to base"
        );
        assert_eq!(
            docstrings.get("src/added.py", "src/added.py::brand_new"),
            Some("Brand new doc.")
        );
    }

    #[cfg(feature = "parse")]
    fn assert_overlay_matches_fresh(lane: &Path, stacked: &StackedStore, stage: &str) {
        let fresh = StackedStore::open(lane).unwrap();
        let actual = stacked.overlay();
        let expected = fresh.overlay();
        assert_eq!(
            actual.tombstoned_files, expected.tombstoned_files,
            "tombstoned_files mismatch at {stage}"
        );
        assert_eq!(
            actual.tombstoned_symbols, expected.tombstoned_symbols,
            "tombstoned_symbols mismatch at {stage}"
        );
        assert_eq!(
            actual.modified_files, expected.modified_files,
            "modified_files mismatch at {stage}"
        );
        let actual_ext_keys: BTreeSet<&String> = actual.added_extractions.keys().collect();
        let expected_ext_keys: BTreeSet<&String> = expected.added_extractions.keys().collect();
        assert_eq!(
            actual_ext_keys, expected_ext_keys,
            "added_extractions keys mismatch at {stage}"
        );
        for (path, exp_ext) in &expected.added_extractions {
            let act_ext = actual.added_extractions.get(path).unwrap();
            assert_eq!(
                act_ext.content_hash, exp_ext.content_hash,
                "extraction content_hash mismatch for {path} at {stage}"
            );
            let act_syms: Vec<&str> = act_ext
                .symbols
                .iter()
                .map(|s| s.qualified_name.as_str())
                .collect();
            let exp_syms: Vec<&str> = exp_ext
                .symbols
                .iter()
                .map(|s| s.qualified_name.as_str())
                .collect();
            assert_eq!(
                act_syms, exp_syms,
                "extraction symbols mismatch for {path} at {stage}"
            );
        }
        assert_eq!(
            actual.delta_edges, expected.delta_edges,
            "delta_edges mismatch at {stage}"
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn incremental_overlay_patching_matches_fresh_open_across_mixed_mutations() {
        let root = temp_repo_dir("incremental-parity");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = root.join("lane");
        run_git_ok(
            &anchor,
            &[
                "worktree",
                "add",
                "-b",
                "parity-lane",
                lane.to_str().unwrap(),
            ],
        );
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let orig_svc = fs::read_to_string(lane.join("src/svc.go")).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();

        // 1. Single-file upsert removing Helper and adding ExtraCall.
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\ntype Server struct{}\n\nfunc (s *Server) Handle() int { return ExtraCall() }\nfunc ExtraCall() int { return 42 }\n",
        )
        .unwrap();
        stacked.sync_file_from_disk("src/svc.go").unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 1: single upsert");

        // 2. Add a brand-new file and modify another via sync_worktree.
        fs::write(
            lane.join("src/new_mod.rs"),
            "pub fn added_fn() -> usize { helper_call() }\npub fn helper_call() -> usize { 7 }\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/limits.rs"),
            "pub const MAX_BATCH: usize = 128;\npub fn within_cap(v: usize) -> bool { v < MAX_BATCH }\n",
        )
        .unwrap();
        stacked.sync_worktree().unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 2: batch upsert + new file");

        // 3. Re-edit src/svc.go (restoring Helper, changing edges) + delete src/routes.ts.
        fs::write(
            lane.join("src/svc.go"),
            "package svc\n\ntype Server struct{}\n\nfunc (s *Server) Handle() int { return Helper() }\nfunc Helper() int { return 99 }\n",
        )
        .unwrap();
        fs::remove_file(lane.join("src/routes.ts")).unwrap();
        stacked.sync_worktree().unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 3: re-edit + delete base file");

        // 4. Revert src/svc.go to base content and remove untracked src/new_mod.rs.
        fs::write(lane.join("src/svc.go"), &orig_svc).unwrap();
        fs::remove_file(lane.join("src/new_mod.rs")).unwrap();
        stacked.sync_worktree().unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 4: revert + remove untracked");

        // 5. Re-create deleted src/routes.ts via single-file sync, then revert src/limits.rs.
        fs::write(
            lane.join("src/routes.ts"),
            "export const API_ROUTE = '/v2/items';\nexport class Router {\n  dispatch(): string { return API_ROUTE; }\n}\n",
        )
        .unwrap();
        stacked.sync_file_from_disk("src/routes.ts").unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 5: recreate tombstoned file");

        stacked.clear_reverted_file("src/limits.rs").unwrap();
        assert_overlay_matches_fresh(&lane, &stacked, "step 6: single-file clear");

        let _ = remove_readonly_tree(&root);
    }

    /// The merged edges of `stacked` under an explicit neighbour cap.
    #[cfg(feature = "parse")]
    fn merged_edges_with_cap(stacked: &StackedStore, cap: usize) -> Vec<StoredEdge> {
        let (generation, base_index) = stacked
            .base_store()
            .generation_edges_with_id()
            .unwrap()
            .unwrap();
        merge_generation_edges_with_cap(
            &stacked.worktree_root,
            &base_index,
            stacked.overlay(),
            stacked.base_store(),
            generation,
            cap,
            &crate::cancel::Cancel::new(),
        )
        .unwrap()
        .stored_edges()
    }

    /// `(target file, source symbol, target symbol, kind)` of the cross-file
    /// `References`, `Extends` and `Implements` edges leaving `file`.
    #[cfg(feature = "parse")]
    fn cross_file_use_edges(
        edges: &[StoredEdge],
        file: &str,
    ) -> BTreeSet<(String, String, String, String)> {
        edges
            .iter()
            .filter(|e| {
                e.source_file == file
                    && e.target_file != file
                    && matches!(
                        e.edge_kind.as_str(),
                        "References" | "Extends" | "Implements"
                    )
            })
            .map(|e| {
                (
                    e.target_file.clone(),
                    e.source_symbol.clone(),
                    e.target_symbol.clone(),
                    e.edge_kind.clone(),
                )
            })
            .collect()
    }

    #[cfg(feature = "parse")]
    #[test]
    fn dirty_file_neighborhood_references_match_cold_resolver_parity() {
        let root = temp_repo_dir("neighborhood-ref-parity");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("pkg")).unwrap();
        fs::create_dir_all(anchor.join("src")).unwrap();

        let py_models = concat!(
            "class GatesConfig:\n",
            "    @property\n",
            "    def enabled(self) -> bool:\n",
            "        return True\n",
        );
        let py_cmd = "def baseline():\n    return 1\n";
        let py_use_v1 = "def run():\n    return 0\n";
        let rs_models = concat!(
            "pub struct Item;\n",
            "impl Item {\n",
            "    pub fn score(&self) -> i32 { 42 }\n",
            "}\n",
        );
        let rs_use_v1 = "pub fn run_rs() -> i32 { 0 }\n";

        fs::write(anchor.join("pkg/models.py"), py_models).unwrap();
        fs::write(anchor.join("pkg/cmd.py"), py_cmd).unwrap();
        fs::write(anchor.join("pkg/use.py"), py_use_v1).unwrap();
        fs::write(anchor.join("src/models.rs"), rs_models).unwrap();
        fs::write(anchor.join("src/use_item.rs"), rs_use_v1).unwrap();

        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(
            &anchor,
            &[
                "pkg/models.py",
                "pkg/cmd.py",
                "pkg/use.py",
                "src/models.rs",
                "src/use_item.rs",
            ],
        );

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let py_use_v2 = concat!(
            "from pkg.models import GatesConfig\n",
            "from pkg import cmd\n",
            "\n",
            "def run():\n",
            "    cfg = GatesConfig()\n",
            "    flag = cfg.enabled\n",
            "    fn_ref = cmd.baseline\n",
            "    return (flag, fn_ref)\n",
        );
        let rs_use_v2 = concat!(
            "use crate::models::Item;\n",
            "\n",
            "pub fn run_rs(items: Vec<Item>) -> Vec<i32> {\n",
            "    items.iter().map(Item::score).collect()\n",
            "}\n",
        );
        fs::write(lane.join("pkg/use.py"), py_use_v2).unwrap();
        fs::write(lane.join("src/use_item.rs"), rs_use_v2).unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));
        let (_, merged) = stacked
            .generation_edges_with_id(&crate::cancel::Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(
            STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()),
            0,
            "the delta lane, not the full fallback, must answer"
        );
        let stacked_refs_for = |file: &str| -> BTreeSet<(String, String, String, String)> {
            merged
                .stored_edges()
                .into_iter()
                .filter(|e| e.source_file == file && e.edge_kind == "References")
                .map(|e| {
                    (
                        e.source_file,
                        e.target_file,
                        e.source_symbol,
                        e.target_symbol,
                    )
                })
                .collect()
        };

        // Cold `devmap_resolve::Resolver` run over the exact same post-edit files.
        let cold_extractions = vec![
            devmap_extract::extract_file("pkg/models.py", py_models),
            devmap_extract::extract_file("pkg/cmd.py", py_cmd),
            devmap_extract::extract_file("pkg/use.py", py_use_v2),
            devmap_extract::extract_file("src/models.rs", rs_models),
            devmap_extract::extract_file("src/use_item.rs", rs_use_v2),
        ];
        let mut cold_resolver = devmap_resolve::Resolver::new();
        cold_resolver.index_extractions(&cold_extractions);
        let cold_res = cold_resolver.resolve_all(&cold_extractions).unwrap();
        let cold_refs_for = |file: &str| -> BTreeSet<(String, String, String, String)> {
            cold_res
                .edges
                .iter()
                .filter(|e| e.source_file == file && e.edge_kind == EdgeKind::References)
                .map(|e| {
                    (
                        e.source_file.clone(),
                        e.target_file.clone(),
                        e.source_symbol.clone(),
                        e.target_symbol.clone(),
                    )
                })
                .collect()
        };

        for file in ["pkg/use.py", "src/use_item.rs"] {
            let cold = cold_refs_for(file);
            assert!(
                cold.iter()
                    .any(|(_, target_file, _, _)| target_file != file),
                "cold build should emit cross-file References from {file}: {cold:#?}"
            );
            assert_eq!(
                stacked_refs_for(file),
                cold,
                "stacked References from {file} must match the cold resolver"
            );
        }

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn two_dirty_files_refactor_and_tombstone_safety() {
        let root = temp_repo_dir("two-dirty-refactor");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();

        fs::write(
            anchor.join("src/models.rs"),
            "pub struct OldModel;\nimpl OldModel { pub fn old_score(&self) -> i32 { 1 } }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/removed.rs"),
            "pub struct Gone;\nimpl Gone { pub fn ping(&self) -> i32 { 2 } }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("src/consumer.rs"),
            "use crate::models::OldModel;\nuse crate::removed::Gone;\npub fn f(m: Vec<OldModel>, g: Vec<Gone>) { let _ = m.iter().map(OldModel::old_score); let _ = g.iter().map(Gone::ping); }\n",
        )
        .unwrap();

        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(
            &anchor,
            &["src/models.rs", "src/removed.rs", "src/consumer.rs"],
        );

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // Refactor across two dirty files + tombstone `src/removed.rs`.
        fs::write(
            lane.join("src/models.rs"),
            "pub struct NewModel;\nimpl NewModel { pub fn new_score(&self) -> i32 { 9 } }\n",
        )
        .unwrap();
        fs::remove_file(lane.join("src/removed.rs")).unwrap();
        fs::write(
            lane.join("src/consumer.rs"),
            "use crate::models::NewModel;\npub fn f(m: Vec<NewModel>) -> Vec<i32> { m.iter().map(NewModel::new_score).collect() }\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        // Through the delta lane directly: three files with two dirty would
        // otherwise be free to take the full-resolver fallback.
        let edges = merged_edges_with_cap(&stacked, DEFAULT_NEIGHBORHOOD_CAP);
        assert!(
            edges.iter().any(|e| e.source_file == "src/consumer.rs"
                && e.target_file == "src/models.rs"
                && e.edge_kind == "References"
                && e.target_symbol.contains("new_score")),
            "dirty consumer must resolve updated dirty neighbor symbol: {edges:#?}"
        );
        assert!(
            !edges.iter().any(|e| e.target_file == "src/removed.rs"
                || e.target_symbol.contains("OldModel")
                || e.target_symbol.contains("Gone")),
            "tombstoned file and replaced base symbols must never leak: {edges:#?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn unmodified_importer_of_dirty_file_keeps_cross_file_use_edges() {
        let (root, _anchor, lane) = lane_over(
            "neighborhood-importer",
            &[
                (
                    "src/base.ts",
                    "export class Base { ping(): number { return 1; } }\nexport interface Shape { area(): number; }\n",
                ),
                (
                    "src/dep.ts",
                    "export function helper(): number { return 1; }\n",
                ),
                (
                    "src/importer.ts",
                    concat!(
                        "import { helper } from './dep';\n",
                        "import { Base, Shape } from './base';\n",
                        "export class Impl extends Base implements Shape {\n",
                        "  area(): number { return helper(); }\n",
                        "}\n",
                        "export function measure(s: Shape): number { return s.area(); }\n",
                    ),
                ),
                ("src/f1.ts", "export function f1(): number { return 1; }\n"),
                ("src/f2.ts", "export function f2(): number { return 2; }\n"),
                ("src/f3.ts", "export function f3(): number { return 3; }\n"),
                ("src/f4.ts", "export function f4(): number { return 4; }\n"),
            ],
        );
        fs::write(
            lane.join("src/dep.ts"),
            "export function helper(): number { return 2; }\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let base_edges = stacked
            .base_store()
            .generation_edges_with_id()
            .unwrap()
            .unwrap()
            .1
            .stored_edges();
        let want = cross_file_use_edges(&base_edges, "src/importer.ts");
        for kind in ["References", "Extends", "Implements"] {
            assert!(
                want.iter().any(|(_, _, _, k)| k == kind),
                "base index should hold a cross-file {kind} edge from the importer: {want:#?}"
            );
        }

        STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow_mut().clear());
        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));
        let merged = merged_edges_with_cap(&stacked, DEFAULT_NEIGHBORHOOD_CAP);
        assert_eq!(STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()), 0);
        assert!(
            STACKED_MERGE_AFFECTED_DECODES
                .with(|d| d.borrow().iter().any(|p| p == "src/importer.ts")),
            "the importer must be re-resolved as an affected base file"
        );
        assert_eq!(
            cross_file_use_edges(&merged, "src/importer.ts"),
            want,
            "an unmodified importer must keep its cross-file use edges"
        );

        // With the neighbourhood disabled the same merge loses them, which is
        // the gap this pass closes.
        let without = merged_edges_with_cap(&stacked, 0);
        assert!(
            cross_file_use_edges(&without, "src/importer.ts").is_empty(),
            "a zero cap must leave the per-file lane alone"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn shared_base_neighbor_is_decoded_once_per_merge() {
        let (root, _anchor, lane) = lane_over(
            "neighborhood-shared",
            &[
                ("src/shared.ts", "export interface Shared { id: number; }\n"),
                (
                    "src/one.ts",
                    "export function one(): number { return 1; }\n",
                ),
                (
                    "src/two.ts",
                    "export function two(): number { return 2; }\n",
                ),
                ("src/f1.ts", "export function f1(): number { return 1; }\n"),
                ("src/f2.ts", "export function f2(): number { return 2; }\n"),
            ],
        );
        fs::write(
            lane.join("src/one.ts"),
            "import { Shared } from './shared';\nexport function one(s: Shared): number { return s.id; }\n",
        )
        .unwrap();
        fs::write(
            lane.join("src/two.ts"),
            "import { Shared } from './shared';\nexport function two(s: Shared): number { return s.id + 1; }\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow_mut().clear());
        let merged = merged_edges_with_cap(&stacked, DEFAULT_NEIGHBORHOOD_CAP);
        let decodes = STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow().clone());
        assert_eq!(
            decodes,
            vec!["src/shared.ts".to_string()],
            "two dirty files sharing a base neighbour must decode it once"
        );
        for file in ["src/one.ts", "src/two.ts"] {
            assert!(
                merged.iter().any(|e| e.source_file == file
                    && e.target_file == "src/shared.ts"
                    && e.edge_kind == "References"
                    && e.target_symbol == "src/shared.ts::Shared"),
                "{file} must reference the shared base type: {merged:#?}"
            );
        }

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn neighborhood_abstains_when_cap_hides_a_namesake() {
        let (root, _anchor, lane) = lane_over(
            "neighborhood-truncated",
            &[
                ("src/a.ts", "export interface Thing { a: number; }\n"),
                ("lib/b.ts", "export interface Thing { b: number; }\n"),
                (
                    "src/use.ts",
                    "export function use(): number { return 0; }\n",
                ),
                ("src/f1.ts", "export function f1(): number { return 1; }\n"),
            ],
        );
        fs::write(
            lane.join("src/use.ts"),
            "import { Thing } from './a';\nexport function use(t: Thing): number { return t.a; }\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        // Both declaring files fit: the import picks `src/a.ts`.
        let full = merged_edges_with_cap(&stacked, DEFAULT_NEIGHBORHOOD_CAP);
        let targets: BTreeSet<String> = cross_file_use_edges(&full, "src/use.ts")
            .into_iter()
            .map(|(_, _, target, _)| target)
            .collect();
        assert_eq!(
            targets,
            BTreeSet::from([
                "src/a.ts::Thing".to_string(),
                "src/a.ts::Thing.a".to_string()
            ]),
            "the imported declaration must win over its namesake"
        );

        // One neighbour: only `src/a.ts` is indexed, so `Thing` looks unique to
        // the resolver. `lib/b.ts` also declares it and was never seen, so
        // neither the type edge nor the member edge hanging off it is trusted.
        STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow_mut().clear());
        let capped = merged_edges_with_cap(&stacked, 1);
        assert_eq!(
            STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow().clone()),
            vec!["src/a.ts".to_string()]
        );
        assert!(
            cross_file_use_edges(&capped, "src/use.ts").is_empty(),
            "a name with an unindexed namesake must abstain: {capped:#?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn neighborhood_cap_bounds_base_decodes_and_honors_cancel() {
        let root = temp_repo_dir("neighborhood-cap");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();

        let mut base_paths = Vec::new();
        for i in 0..24 {
            let rel = format!("src/mod_{i:02}.rs");
            fs::write(
                anchor.join(&rel),
                format!("pub struct T{i:02};\nimpl T{i:02} {{ pub fn f{i:02}(&self) -> i32 {{ {i} }} }}\n"),
            )
            .unwrap();
            base_paths.push(rel);
        }
        fs::write(anchor.join("src/fanout.rs"), "pub fn run() {}\n").unwrap();
        base_paths.push("src/fanout.rs".to_string());

        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let path_refs: Vec<&str> = base_paths.iter().map(String::as_str).collect();
        index_tree(&anchor, &path_refs);

        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let mut fanout_src = String::new();
        for i in 0..24 {
            fanout_src.push_str(&format!("use crate::mod_{i:02}::T{i:02};\n"));
        }
        fanout_src.push_str("pub fn run(");
        for i in 0..24 {
            fanout_src.push_str(&format!("v{i:02}: T{i:02}, "));
        }
        fanout_src.push_str(") -> i32 {\n    let mut s = 0;\n");
        for i in 0..24 {
            fanout_src.push_str(&format!("    s += v{i:02}.f{i:02}();\n"));
        }
        fanout_src.push_str("    s\n}\n");
        fs::write(lane.join("src/fanout.rs"), &fanout_src).unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let referenced_modules = |edges: &[StoredEdge]| -> BTreeSet<String> {
            cross_file_use_edges(edges, "src/fanout.rs")
                .into_iter()
                .map(|(target_file, _, _, _)| target_file)
                .collect()
        };

        // Uncapped in practice: every module is a neighbour, each decoded once.
        STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow_mut().clear());
        let full = merged_edges_with_cap(&stacked, DEFAULT_NEIGHBORHOOD_CAP);
        let mut decodes = STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow().clone());
        decodes.sort();
        assert_eq!(decodes, base_paths[..24].to_vec());
        assert_eq!(referenced_modules(&full).len(), 24);

        // A cap of four decodes four base files, and only those gain edges.
        STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow_mut().clear());
        let capped = merged_edges_with_cap(&stacked, 4);
        let decodes: BTreeSet<String> =
            STACKED_NEIGHBORHOOD_DECODES.with(|d| d.borrow().iter().cloned().collect());
        assert_eq!(decodes.len(), 4, "cap of 4 must bound the neighbourhood");
        let capped_modules = referenced_modules(&capped);
        assert!(!capped_modules.is_empty());
        assert!(
            capped_modules.is_subset(&decodes),
            "edges may only reach indexed neighbours: {capped_modules:?} vs {decodes:?}"
        );

        // A cancelled token aborts the merge instead of returning a partial index.
        let (generation, base_index) = stacked
            .base_store()
            .generation_edges_with_id()
            .unwrap()
            .unwrap();
        let aborted = crate::cancel::Cancel::new();
        aborted.cancel();
        assert!(merge_generation_edges_with_cap(
            &stacked.worktree_root,
            &base_index,
            stacked.overlay(),
            stacked.base_store(),
            generation,
            4,
            &aborted,
        )
        .is_err());
        let mut lookups = BTreeMap::new();
        let ext = stacked
            .overlay()
            .added_extractions
            .get("src/fanout.rs")
            .unwrap();
        let live: HashSet<&str> = base_paths.iter().map(String::as_str).collect();
        assert!(resolve_neighborhood_edges(
            &[("src/fanout.rs", ext)],
            stacked.overlay(),
            &BTreeMap::new(),
            stacked.base_store(),
            &live,
            &mut lookups,
            4,
            &[],
            &aborted,
        )
        .is_err());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn sync_worktree_regression_guard_120_dirty_files_single_tx_zero_decodes() {
        let root = temp_repo_dir("regression-120");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let file_count = 120usize;
        let mut rels = Vec::with_capacity(file_count);
        for i in 0..file_count {
            let rel = format!("src/mod_{i:03}.rs");
            fs::write(
                anchor.join(&rel),
                format!(
                    "pub fn f_{i}(x: usize) -> usize {{ g_{i}(x) }}\npub fn g_{i}(v: usize) -> usize {{ v + {i} }}\n"
                ),
            )
            .unwrap();
            rels.push(rel);
        }
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "initial"]);
        let rel_refs: Vec<&str> = rels.iter().map(String::as_str).collect();
        index_tree(&anchor, &rel_refs);

        let lane = root.join("lane");
        run_git_ok(
            &anchor,
            &["worktree", "add", "-b", "reg-120", lane.to_str().unwrap()],
        );
        provision_stacked_worktree(&anchor, &lane).unwrap();

        for i in 0..file_count {
            fs::write(
                lane.join(format!("src/mod_{i:03}.rs")),
                format!(
                    "pub fn f_{i}(x: usize) -> usize {{ h_{i}(x + 1) }}\npub fn h_{i}(v: usize) -> usize {{ v * 2 }}\n"
                ),
            )
            .unwrap();
        }

        let mut stacked = StackedStore::open(&lane).unwrap();
        assert_eq!(stacked.base_store().latest_extraction_for_path_calls(), 0);

        let report = stacked.sync_worktree().unwrap();
        assert_eq!(report.synced_files, file_count);
        assert!(report.rebased_to_standalone.is_none());

        let delta = stacked
            .delta_store()
            .expect("delta must be open after sync");
        assert_eq!(
            delta.write_tx_count(),
            1,
            "sync_worktree must commit all 120 files in exactly 1 SQLite write transaction"
        );
        assert_eq!(
            delta.load_snapshot_count(),
            0,
            "sync_worktree must perform 0 full load_snapshot() reloads"
        );
        assert_eq!(
            stacked.base_store().latest_extraction_for_path_calls(),
            0,
            "sync_worktree must perform 0 latest_extraction_for_path decodes"
        );

        // Verify SQLite file header change counter (bytes 24..28, big-endian u32)
        // increments by exactly 1 on a second 120-file batch re-sync.
        let read_change_counter = |p: &Path| -> u32 {
            let bytes = fs::read(p).unwrap();
            u32::from_be_bytes([bytes[24], bytes[25], bytes[26], bytes[27]])
        };
        let delta_path = stack_delta_path(&lane);
        let cc_before = read_change_counter(&delta_path);

        for i in 0..file_count {
            fs::write(
                lane.join(format!("src/mod_{i:03}.rs")),
                format!(
                    "pub fn f_{i}(x: usize) -> usize {{ h_{i}(x + 2) }}\npub fn h_{i}(v: usize) -> usize {{ v * 3 }}\n"
                ),
            )
            .unwrap();
        }
        let report2 = stacked.sync_worktree().unwrap();
        assert_eq!(report2.synced_files, file_count);
        let delta2 = stacked.delta_store().unwrap();
        assert_eq!(delta2.write_tx_count(), 2);
        assert_eq!(delta2.load_snapshot_count(), 0);
        assert_eq!(stacked.base_store().latest_extraction_for_path_calls(), 0);
        assert_eq!(
            read_change_counter(&delta_path),
            cc_before + 1,
            "SQLite file change counter must advance by exactly 1 for the batch commit"
        );
        assert_overlay_matches_fresh(&lane, &stacked, "after 120-file batch re-sync");

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_barrel_reexport_redirection_updates_affected_consumer_without_decoding_unrelated_base_files(
    ) {
        let files: &[(&str, &str)] = &[
            ("src/a.ts", "export function compute(): number { return 1; }\n"),
            ("src/b.ts", "export function compute(): number { return 2; }\n"),
            ("src/barrel.ts", "export { compute } from './a';\n"),
            (
                "src/consumer.ts",
                "import { compute } from './barrel';\nexport function run(): number { return compute(); }\n",
            ),
            (
                "src/unrelated1.ts",
                "export function keepOne(): number { return 10; }\n",
            ),
            (
                "src/unrelated2.ts",
                "export function keepTwo(): number { return 20; }\n",
            ),
        ];
        let (root, _anchor, lane) = lane_over("barrel-redirect", files);

        // Edit `src/barrel.ts` to re-export `./b` instead of `./a`.
        fs::write(
            lane.join("src/barrel.ts"),
            "export { compute } from './b';\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow_mut().clear());
        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));

        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        let req = |q: &str| crate::Request {
            query: q.to_string(),
            token_budget: 4000,
            min_confidence: 0.0,
            max_depth: 5,
        };
        let deps = engine.dependencies(req("src/consumer.ts")).unwrap();
        let dep_targets: BTreeSet<String> = deps
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        assert!(
            !dep_targets.contains("src/a.ts::compute"),
            "stale edge to src/a.ts::compute must be dropped: {dep_targets:?}"
        );
        assert!(
            dep_targets.contains("src/b.ts::compute"),
            "new edge to src/b.ts::compute must be present: {dep_targets:?}"
        );

        let imp_b = engine.impact(req("src/b.ts::compute")).unwrap();
        assert!(
            imp_b
                .items
                .iter()
                .any(|e| e.source_symbol == "src/consumer.ts::run"),
            "impact src/b.ts::compute must report src/consumer.ts::run: {:?}",
            imp_b.items
        );
        let imp_a = engine.impact(req("src/a.ts::compute")).unwrap();
        assert!(
            !imp_a
                .items
                .iter()
                .any(|e| e.source_symbol == "src/consumer.ts::run"),
            "impact src/a.ts::compute must drop stale caller src/consumer.ts::run: {:?}",
            imp_a.items
        );

        // Verify narrowed path ran and ONLY `src/consumer.ts` decoded its base extraction.
        let fallbacks = STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get());
        assert_eq!(fallbacks, 0, "expected narrowed merge, not full fallback");
        let decoded = STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow().clone());
        assert_eq!(
            decoded,
            vec!["src/consumer.ts".to_string()],
            "unmodified base files outside the affected closure must not decode stored extractions"
        );

        // Compare against a full build on the same edited tree.
        let full_root = temp_repo_dir("barrel-redirect-full");
        let full_repo = full_root.join("repo");
        for (rel, text) in files {
            let p = full_repo.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let body = if *rel == "src/barrel.ts" {
                "export { compute } from './b';\n"
            } else {
                *text
            };
            fs::write(p, body).unwrap();
        }
        commit_all(&full_repo);
        let rels: Vec<&str> = files.iter().map(|(r, _)| *r).collect();
        index_tree(&full_repo, &rels);
        let full_store = Store::open_read_only(store_path(&full_repo)).unwrap();
        let full_engine = crate::StoreQueryEngine::new(&full_store);
        let full_deps: BTreeSet<String> = full_engine
            .dependencies(req("src/consumer.ts"))
            .unwrap()
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        assert_eq!(
            dep_targets, full_deps,
            "stacked deps must match full build deps"
        );

        // Revert the edit in the worktree and verify original base edges are restored.
        fs::write(
            lane.join("src/barrel.ts"),
            "export { compute } from './a';\n",
        )
        .unwrap();
        let mut stacked_reverted = StackedStore::open(&lane).unwrap();
        stacked_reverted.sync_worktree().unwrap();
        assert!(
            !stacked_reverted.has_delta_changes(),
            "reverting the worktree edit must clear the delta"
        );
        let reverted_engine = crate::StoreQueryEngine::new(stacked_reverted.base_store())
            .with_stacked(Some(&stacked_reverted));
        let reverted_deps: BTreeSet<String> = reverted_engine
            .dependencies(req("src/consumer.ts"))
            .unwrap()
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        assert!(reverted_deps.contains("src/a.ts::compute"));
        assert!(!reverted_deps.contains("src/b.ts::compute"));

        let _ = remove_readonly_tree(&root);
        let _ = remove_readonly_tree(&full_root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_transitive_reexport_chain_redirection_updates_consumer() {
        let files: &[(&str, &str)] = &[
            ("src/a.ts", "export function compute(): number { return 1; }\n"),
            ("src/b.ts", "export function compute(): number { return 2; }\n"),
            ("src/inner_barrel.ts", "export { compute } from './a';\n"),
            (
                "src/outer_barrel.ts",
                "export { compute } from './inner_barrel';\n",
            ),
            (
                "src/consumer.ts",
                "import { compute } from './outer_barrel';\nexport function run(): number { return compute(); }\n",
            ),
            ("src/u1.ts", "export function u1(): number { return 1; }\n"),
            ("src/u2.ts", "export function u2(): number { return 2; }\n"),
            ("src/u3.ts", "export function u3(): number { return 3; }\n"),
        ];
        let (root, _anchor, lane) = lane_over("transitive-barrel", files);

        fs::write(
            lane.join("src/inner_barrel.ts"),
            "export { compute } from './b';\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow_mut().clear());
        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));

        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        let deps = engine
            .dependencies(crate::Request {
                query: "src/consumer.ts".to_string(),
                token_budget: 4000,
                min_confidence: 0.0,
                max_depth: 5,
            })
            .unwrap();
        let call_targets: BTreeSet<String> = deps
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        assert!(!call_targets.contains("src/a.ts::compute"));
        assert!(call_targets.contains("src/b.ts::compute"));

        assert_eq!(STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()), 0);
        let decoded: BTreeSet<String> =
            STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow().iter().cloned().collect());
        assert_eq!(
            decoded,
            BTreeSet::from([
                "src/outer_barrel.ts".to_string(),
                "src/consumer.ts".to_string(),
            ]),
            "only transitive re-export barrel and consumer should decode"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_newly_added_symbol_resolves_unmodified_base_caller_via_unresolved_ledger() {
        let files: &[(&str, &str)] = &[
            (
                "src/a.ts",
                "export function existing(): number { return 1; }\n",
            ),
            (
                "src/caller_of_added.ts",
                "export function drive(): number { return addedFn(); }\n",
            ),
            ("src/u1.ts", "export function u1(): number { return 1; }\n"),
            ("src/u2.ts", "export function u2(): number { return 2; }\n"),
            ("src/u3.ts", "export function u3(): number { return 3; }\n"),
        ];
        let (root, _anchor, lane) = lane_over("added-symbol-ledger", files);

        let updated_a = "export function existing(): number { return 1; }\nexport function addedFn(): number { return 42; }\n";
        fs::write(lane.join("src/a.ts"), updated_a).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow_mut().clear());
        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));

        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        let req = |q: &str| crate::Request {
            query: q.to_string(),
            token_budget: 4000,
            min_confidence: 0.0,
            max_depth: 5,
        };
        let deps = engine.dependencies(req("src/caller_of_added.ts")).unwrap();
        let call_targets: BTreeSet<String> = deps
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        assert!(
            call_targets.contains("src/a.ts::addedFn"),
            "deps src/caller_of_added.ts must include src/a.ts::addedFn: {call_targets:?}"
        );

        let imp = engine.impact(req("src/a.ts::addedFn")).unwrap();
        let impact_callers: BTreeSet<String> = imp
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.source_symbol.clone())
            .collect();
        assert!(
            impact_callers.contains("src/caller_of_added.ts::drive"),
            "impact src/a.ts::addedFn must include src/caller_of_added.ts::drive: {impact_callers:?}"
        );

        assert_eq!(STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()), 0);
        let decoded = STACKED_MERGE_AFFECTED_DECODES.with(|d| d.borrow().clone());
        assert_eq!(
            decoded,
            vec!["src/caller_of_added.ts".to_string()],
            "only the unresolved-ledger caller should decode"
        );

        // Compare with full build.
        let full_root = temp_repo_dir("added-symbol-ledger-full");
        let full_repo = full_root.join("repo");
        for (rel, text) in files {
            let p = full_repo.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let body = if *rel == "src/a.ts" { updated_a } else { *text };
            fs::write(p, body).unwrap();
        }
        commit_all(&full_repo);
        let rels: Vec<&str> = files.iter().map(|(r, _)| *r).collect();
        index_tree(&full_repo, &rels);
        let full_store = Store::open_read_only(store_path(&full_repo)).unwrap();
        let full_engine = crate::StoreQueryEngine::new(&full_store);
        let full_deps: BTreeSet<String> = full_engine
            .dependencies(req("src/caller_of_added.ts"))
            .unwrap()
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.target_symbol.clone())
            .collect();
        let full_impact: BTreeSet<String> = full_engine
            .impact(req("src/a.ts::addedFn"))
            .unwrap()
            .items
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Calls)
            .map(|e| e.source_symbol.clone())
            .collect();
        assert_eq!(call_targets, full_deps);
        assert_eq!(impact_callers, full_impact);

        let _ = remove_readonly_tree(&root);
        let _ = remove_readonly_tree(&full_root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_large_barrel_refactor_falls_back_to_full_resolver() {
        let files: &[(&str, &str)] = &[
            ("src/a.ts", "export function compute(): number { return 1; }\n"),
            ("src/b.ts", "export function compute(): number { return 2; }\n"),
            ("src/core_barrel.ts", "export { compute } from './a';\n"),
            (
                "src/c1.ts",
                "import { compute } from './core_barrel';\nexport function r1(): number { return compute(); }\n",
            ),
            (
                "src/c2.ts",
                "import { compute } from './core_barrel';\nexport function r2(): number { return compute(); }\n",
            ),
            (
                "src/c3.ts",
                "import { compute } from './core_barrel';\nexport function r3(): number { return compute(); }\n",
            ),
            (
                "src/c4.ts",
                "import { compute } from './core_barrel';\nexport function r4(): number { return compute(); }\n",
            ),
        ];
        let (root, _anchor, lane) = lane_over("large-barrel-fallback", files);

        fs::write(
            lane.join("src/core_barrel.ts"),
            "export { compute } from './b';\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));

        // Verify cancellation during full fallback aborts and caches nothing.
        let cancelled = crate::cancel::Cancel::new();
        cancelled.cancel();
        let err = stacked.generation_edges_with_id(&cancelled).unwrap_err();
        assert!(
            err.downcast_ref::<crate::cancel::QueryCancelled>()
                .is_some(),
            "cancelled merge must return QueryCancelled, got {err:?}"
        );

        let engine =
            crate::StoreQueryEngine::new(stacked.base_store()).with_stacked(Some(&stacked));
        let req = |q: &str| crate::Request {
            query: q.to_string(),
            token_budget: 4000,
            min_confidence: 0.0,
            max_depth: 5,
        };
        for consumer in ["src/c1.ts", "src/c2.ts", "src/c3.ts", "src/c4.ts"] {
            let deps = engine.dependencies(req(consumer)).unwrap();
            let call_targets: BTreeSet<String> = deps
                .items
                .iter()
                .filter(|e| e.edge_kind == EdgeKind::Calls)
                .map(|e| e.target_symbol.clone())
                .collect();
            assert!(
                !call_targets.contains("src/a.ts::compute"),
                "{consumer} must drop stale edge to src/a.ts::compute: {call_targets:?}"
            );
            assert!(
                call_targets.contains("src/b.ts::compute"),
                "{consumer} must report new edge to src/b.ts::compute: {call_targets:?}"
            );
        }
        assert_eq!(
            STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()),
            1,
            "affected closure >= half of corpus must fall back to full resolver and cache result"
        );

        let _ = remove_readonly_tree(&root);
    }

    /// A Go package directory of the lane holding a `.go` file the index never
    /// read (a gitignored `*.pb.go`) is one the whole-corpus resolvers must not
    /// vouch for, exactly as `devmap build` does not: the unexported-selector
    /// rung abstains there. Without the extra file the edge stays.
    ///
    /// This pins the whole-corpus paths only. The affected-closure merge
    /// resolves a dirty file against a neighbourhood and does not consult the
    /// directory listing, so a small edit can still be answered with the edge.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn full_merged_resolve_abstains_in_a_go_dir_holding_an_unindexed_file() {
        const YOLO: &str = "package api\n\ntype YoloJob struct {\n\treplayBuffer []int\n}\n\n\
            func (j *YoloJob) recordReplayEvent(e int) {\n\tj.replayBuffer = append(j.replayBuffer, e)\n}\n";
        const HANDLER: &str = "package api\n\nfunc WisDevJobCancelHandler(id string) {\n\
            \tif job, ok := lookupJob(id); ok {\n\t\tjob.recordReplayEvent(7)\n\t}\n}\n";
        let files: &[(&str, &str)] = &[("api/yolo.go", YOLO), ("api/handler.go", HANDLER)];
        let handler_v2 = format!("{HANDLER}\nfunc Extra() {{}}\n");
        let reaches_method = |edges: Vec<StoredEdge>| -> bool {
            edges.iter().any(|e| {
                e.edge_kind == "Calls"
                    && e.source_symbol == "api/handler.go::WisDevJobCancelHandler"
                    && e.target_symbol == "api/yolo.go::YoloJob.recordReplayEvent"
            })
        };

        for (tag, stray, expect_edge) in [
            ("go-unvouched-control", false, true),
            ("go-unvouched-stray", true, false),
        ] {
            let (root, _anchor, lane) = lane_over(tag, files);
            fs::write(lane.join(".gitignore"), ".devmap/\n.devcouncil/\n*.pb.go\n").unwrap();
            fs::write(lane.join("api/handler.go"), &handler_v2).unwrap();
            if stray {
                fs::write(
                    lane.join("api/zz_generated.pb.go"),
                    "package api\n\ntype other struct{}\n\nfunc (o *other) recordReplayEvent(e int) {}\n",
                )
                .unwrap();
            }
            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();
            assert!(stacked.has_delta_changes());
            assert!(
                !stacked
                    .overlay
                    .added_extractions
                    .contains_key("api/zz_generated.pb.go"),
                "the ignored file must stay out of the lane's index"
            );

            let cancel = crate::cancel::Cancel::new();
            let (generation, base_index) =
                stacked.base.generation_edges_with_id().unwrap().unwrap();
            STACKED_MERGE_FULL_FALLBACKS.with(|c| c.set(0));
            let full = resolve_full_merged_edges(
                &stacked.worktree_root,
                &base_index,
                &stacked.overlay,
                &stacked.base,
                generation,
                &cancel,
            )
            .unwrap();
            assert_eq!(STACKED_MERGE_FULL_FALLBACKS.with(|c| c.get()), 1);
            assert_eq!(
                reaches_method(full.stored_edges()),
                expect_edge,
                "{tag}: full merged resolve"
            );

            // What `devmap build` resolves over the same tree.
            let cold_exts: Vec<Extraction> = ["api/handler.go", "api/yolo.go"]
                .iter()
                .map(|rel| {
                    devmap_extract::extract_file(rel, &fs::read_to_string(lane.join(rel)).unwrap())
                })
                .collect();
            let mut cold = devmap_resolve::Resolver::new();
            cold.index_extractions(&cold_exts);
            cold.mark_go_dirs_incomplete(devmap_extract::go_dirs_with_unindexed_files(
                &lane,
                cold_exts.iter().map(|ext| ext.file_path.as_str()),
            ));
            let cold_has = cold.resolve_all(&cold_exts).unwrap().edges.iter().any(|e| {
                e.edge_kind == EdgeKind::Calls
                    && e.source_symbol == "api/handler.go::WisDevJobCancelHandler"
                    && e.target_symbol == "api/yolo.go::YoloJob.recordReplayEvent"
            });
            assert_eq!(cold_has, expect_edge, "{tag}: cold build");

            // The dirty-lane dead analysis runs the same whole-corpus resolve:
            // the method is called only through that edge.
            let analysis = stacked.recompute_dead_analysis(&cancel).unwrap().unwrap();
            let method_dead = analysis
                .non_exempt_rows
                .iter()
                .any(|row| row.symbol_name.contains("recordReplayEvent"));
            assert_eq!(method_dead, !expect_edge, "{tag}: dirty-lane dead analysis");

            let _ = remove_readonly_tree(&root);
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn stacked_architecture_merges_live_worktree_edits_and_deletions() {
        let root = std::env::temp_dir().join(format!(
            "devmap-arch-live-delta-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("api")).unwrap();
        fs::create_dir_all(anchor.join("store")).unwrap();
        fs::write(
            anchor.join("store/db.ts"),
            "export function fetchRow() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("api/handler.ts"),
            "import { fetchRow } from '../store/db';\nexport function handle() { return fetchRow(); }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["store/db.ts", "api/handler.ts"]);

        let lane = add_lane(&anchor, &root, "lane-arch");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // Add a new file in a new `service` subsystem importing `../store/db`.
        fs::create_dir_all(lane.join("service")).unwrap();
        fs::write(
            lane.join("service/worker.ts"),
            "import { fetchRow } from '../store/db';\nexport function runJob() { return fetchRow(); }\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let report = crate::StoreQueryEngine::new(&stacked.base)
            .with_stacked(Some(&stacked))
            .architecture(&crate::ArchitectureQuery::default())
            .expect("stacked architecture after add");
        assert!(
            report
                .source_freshness
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("answered over immutable base generation")),
            "expected delta source_freshness stamp: {:?}",
            report.source_freshness
        );
        assert!(
            report
                .subsystems
                .iter()
                .any(|s| s.subsystem_id == "service"),
            "expected new `service` subsystem from delta: {report:?}"
        );
        assert!(
            report
                .edges
                .iter()
                .any(|e| e.source_subsystem == "service" && e.target_subsystem == "store"),
            "expected live `service -> store` edge from delta: {report:?}"
        );

        // Delete `api/handler.ts` in the worktree and sync -> `api` subsystem disappears.
        fs::remove_file(lane.join("api/handler.ts")).unwrap();
        stacked.sync_file_from_disk("api/handler.ts").unwrap();
        let after_delete = crate::StoreQueryEngine::new(&stacked.base)
            .with_stacked(Some(&stacked))
            .architecture(&crate::ArchitectureQuery::default())
            .expect("stacked architecture after delete");
        assert!(
            after_delete
                .source_freshness
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("answered over immutable base generation")),
            "expected delta source_freshness stamp: {:?}",
            after_delete.source_freshness
        );
        assert!(
            !after_delete
                .subsystems
                .iter()
                .any(|s| s.subsystem_id == "api"),
            "tombstoned `api` subsystem should be absent: {after_delete:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    fn full_build_architecture_report(
        worktree_root: &Path,
        rel_paths: &[&str],
    ) -> crate::ArchitectureReport {
        let extractions: Vec<Extraction> = rel_paths
            .iter()
            .map(|rel| {
                let src = fs::read_to_string(worktree_root.join(rel)).unwrap();
                devmap_extract::extract_file(rel, &src)
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        let db = worktree_root.join(".full-build-parity.sqlite");
        let _ = fs::remove_file(&db);
        let store = Store::open(&db).unwrap();
        store
            .save_generation_with_opts(
                &extractions,
                &resolution,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(worktree_root.to_string_lossy().into_owned()),
                    ..Default::default()
                },
            )
            .unwrap();
        let report = crate::StoreQueryEngine::new(&store)
            .architecture(&crate::ArchitectureQuery {
                budget: 50_000,
                ..Default::default()
            })
            .unwrap();
        drop(store);
        let _ = fs::remove_file(&db);
        report
    }

    #[cfg(feature = "parse")]
    fn edge_signature(report: &crate::ArchitectureReport) -> Vec<(String, String, u32)> {
        let mut sig: Vec<(String, String, u32)> = report
            .edges
            .iter()
            .map(|e| {
                (
                    e.source_subsystem.clone(),
                    e.target_subsystem.clone(),
                    e.edge_count,
                )
            })
            .collect();
        sig.sort();
        sig
    }

    #[cfg(feature = "parse")]
    fn subsystem_signature(
        report: &crate::ArchitectureReport,
    ) -> Vec<(String, Option<String>, u32, String, u32, u32)> {
        let mut sig: Vec<(String, Option<String>, u32, String, u32, u32)> = report
            .subsystems
            .iter()
            .map(|s| {
                (
                    s.subsystem_id.clone(),
                    s.parent_id.clone(),
                    s.depth,
                    s.layer.clone(),
                    s.file_count,
                    s.symbol_count,
                )
            })
            .collect();
        sig.sort();
        sig
    }

    #[cfg(feature = "parse")]
    fn layer_signature(report: &crate::ArchitectureReport) -> Vec<(String, i32, u32, u32)> {
        let mut sig: Vec<(String, i32, u32, u32)> = report
            .layers
            .iter()
            .map(|l| (l.layer.clone(), l.rank, l.subsystem_count, l.file_count))
            .collect();
        sig.sort();
        sig
    }

    /// A dirty Go file's package import becomes the
    /// same `package:<dir>/<pkg>` edge a full build writes, named after the
    /// package the files declare and not after the directory.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_go_package_import_uses_the_declared_package_name() {
        const DB_SRC: &str = "package storage\n\nfunc FetchRow() int { return 42 }\n";
        // A blank import: only the package edge is under test, not call binding.
        const HANDLER_SRC: &str = "package api\n\nimport (\n\t\"encoding/json\"\n\t_ \"example.com/app/internal/store\"\n)\n\nfunc Handle() int {\n\t_, _ = json.Marshal(1)\n\treturn 0\n}\n";
        const PACKAGE_SAMPLE: &str = "api/handler.go -> package:internal/store/storage";
        let files = ["internal/store/db.go", "api/handler.go"];

        let root = temp_repo_dir("arch-go-package-name");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("api")).unwrap();
        fs::create_dir_all(anchor.join("internal/store")).unwrap();
        fs::write(anchor.join("internal/store/db.go"), DB_SRC).unwrap();
        fs::write(
            anchor.join("api/handler.go"),
            "package api\n\nfunc Handle() int { return 0 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &files);

        let lane = add_lane(&anchor, &root, "lane-go-pkg");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        // 1. Only the importer is dirty: the package name is read from the
        //    base generation.
        fs::write(lane.join("api/handler.go"), HANDLER_SRC).unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &[]);
        assert_eq!(live, full);
        assert_eq!(live, [PACKAGE_SAMPLE]);

        // 2. The imported package's file is dirty too: the name is read from
        //    its overlay extraction.
        fs::write(
            lane.join("internal/store/db.go"),
            format!("{DB_SRC}\nfunc Count() int {{ return 1 }}\n"),
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &[]);
        assert_eq!(live, full);
        assert_eq!(live, [PACKAGE_SAMPLE]);
        let _ = remove_readonly_tree(&root);
    }

    /// `<importer> -> package:<dir>/<name>` for every Go package import, sorted.
    #[cfg(feature = "parse")]
    fn go_package_edges<'a>(edges: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<String> {
        let mut out: Vec<String> = edges
            .filter(|(_, target)| target.starts_with("package:"))
            .map(|(source, target)| format!("{source} -> {target}"))
            .collect();
        out.sort();
        out
    }

    #[cfg(feature = "parse")]
    fn live_go_package_edges(lane: &Path) -> Vec<String> {
        let mut stacked = StackedStore::open(lane).unwrap();
        stacked.sync_worktree().unwrap();
        let (_, edges) = stacked
            .generation_edges_with_id(&crate::cancel::Cancel::new())
            .unwrap()
            .unwrap();
        go_package_edges(
            (0..edges.len() as u32)
                .filter(|&i| edges.kind(i) == EdgeKind::Imports)
                .map(|i| (edges.source_file(i), edges.target_file(i))),
        )
    }

    #[cfg(feature = "parse")]
    fn full_build_go_package_edges(
        worktree_root: &Path,
        rel_paths: &[&str],
        go_modules: &[devmap_extract::GoModule],
    ) -> Vec<String> {
        let extractions: Vec<Extraction> = rel_paths
            .iter()
            .map(|rel| {
                let src = fs::read_to_string(worktree_root.join(rel)).unwrap();
                devmap_extract::extract_file(rel, &src)
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_go_modules(go_modules);
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        go_package_edges(
            resolution
                .edges
                .iter()
                .filter(|e| e.edge_kind == EdgeKind::Imports)
                .map(|e| (e.source_file.as_str(), e.target_file.as_str())),
        )
    }

    /// Top-level Go packages have a one-segment directory, which a full build
    /// reaches only through the module prefix (here one it infers, there being
    /// no `go.mod`). Editing an importer in a lane must not drop those edges.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_go_imports_of_top_level_packages_match_a_full_build() {
        const HANDLER_SRC: &str = "package api\n\nimport (\n\t_ \"example.com/app/store\"\n\t_ \"example.com/app/util\"\n)\n\nfunc Handle() int { return 0 }\n";
        let files = [
            "store/db.go",
            "util/u.go",
            "cfg/cfg.go",
            "api/handler.go",
            "web2/w.go",
        ];

        let root = temp_repo_dir("arch-go-top-level");
        let anchor = root.join("anchor");
        for dir in ["store", "util", "cfg", "api", "web2"] {
            fs::create_dir_all(anchor.join(dir)).unwrap();
        }
        fs::write(
            anchor.join("store/db.go"),
            "package store\n\nfunc Get() int { return 1 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("util/u.go"),
            "package util\n\nfunc U() int { return 2 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("cfg/cfg.go"),
            "package cfg\n\nfunc C() int { return 3 }\n",
        )
        .unwrap();
        fs::write(anchor.join("api/handler.go"), HANDLER_SRC).unwrap();
        fs::write(
            anchor.join("web2/w.go"),
            "package web2\n\nimport _ \"example.com/app/store\"\n\nfunc W() int { return 0 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &files);

        let lane = add_lane(&anchor, &root, "lane-go-top-level");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        let expected = [
            "api/handler.go -> package:store/store",
            "api/handler.go -> package:util/util",
            "web2/w.go -> package:store/store",
        ];

        // 1. A comment-only edit keeps every import the base had resolved.
        fs::write(
            lane.join("api/handler.go"),
            format!("{HANDLER_SRC}// touched\n"),
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &[]);
        assert_eq!(full, expected);
        assert_eq!(live, full);

        // 2. An import the lane adds under the same module prefix resolves,
        //    and one it removes goes away. A standard-library import whose
        //    last segment names a local directory resolves to nothing.
        fs::write(
            lane.join("api/handler.go"),
            "package api\n\nimport (\n\t_ \"example.com/app/cfg\"\n\t_ \"example.com/app/store\"\n\t_ \"text/util\"\n)\n\nfunc Handle() int { return 0 }\n",
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &[]);
        assert_eq!(
            full,
            [
                "api/handler.go -> package:cfg/cfg",
                "api/handler.go -> package:store/store",
                "web2/w.go -> package:store/store",
            ]
        );
        assert_eq!(live, full);
        let _ = remove_readonly_tree(&root);
    }

    /// A nested `go.mod` maps its module path to a directory that is not a
    /// suffix of the import path. The lane reads no `go.mod`; the base
    /// generation's resolved import stands in for it.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_go_imports_through_a_nested_module_match_a_full_build() {
        const GO_MOD: &str = "module example.com/svc\n\ngo 1.22\n";
        const HANDLER_SRC: &str =
            "package api\n\nimport _ \"example.com/svc/store\"\n\nfunc Handle() int { return 0 }\n";
        let files = [
            "services/svc/store/db.go",
            "services/svc/queue/q.go",
            "services/svc/api/handler.go",
        ];
        // Handed to both builds directly: the test index covers only `files`,
        // so a `go.mod` on disk would read as an unindexed change.
        let go_modules = [devmap_extract::parse_go_mod("services/svc/go.mod", GO_MOD).unwrap()];

        let root = temp_repo_dir("arch-go-nested-module");
        let anchor = root.join("anchor");
        for dir in ["store", "queue", "api"] {
            fs::create_dir_all(anchor.join("services/svc").join(dir)).unwrap();
        }
        fs::write(
            anchor.join("services/svc/store/db.go"),
            "package store\n\nfunc Get() int { return 1 }\n",
        )
        .unwrap();
        fs::write(
            anchor.join("services/svc/queue/q.go"),
            "package queue\n\nfunc Push() int { return 2 }\n",
        )
        .unwrap();
        fs::write(anchor.join("services/svc/api/handler.go"), HANDLER_SRC).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree_with_go_modules(&anchor, &files, &go_modules);

        let lane = add_lane(&anchor, &root, "lane-go-nested-module");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // 1. A comment-only edit keeps the import the base had resolved.
        fs::write(
            lane.join("services/svc/api/handler.go"),
            format!("{HANDLER_SRC}// touched\n"),
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &go_modules);
        assert_eq!(
            full,
            ["services/svc/api/handler.go -> package:services/svc/store/store"]
        );
        assert_eq!(live, full);

        // 2. A sibling package the lane starts importing resolves through the
        //    prefix the surviving import witnesses.
        fs::write(
            lane.join("services/svc/api/handler.go"),
            "package api\n\nimport (\n\t_ \"example.com/svc/queue\"\n\t_ \"example.com/svc/store\"\n)\n\nfunc Handle() int { return 0 }\n",
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &go_modules);
        assert_eq!(full.len(), 2, "{full:?}");
        assert_eq!(live, full);
        let _ = remove_readonly_tree(&root);
    }

    /// A changed file is judged by what it holds while it is hashed: another
    /// length, a truncation and a rewrite under the hash are all refused.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_base_that_changes_length_or_under_its_hash_is_refused() {
        let root = temp_repo_dir("changing-base");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base = lease.base_sqlite_path();
        let lease_path = stack_lease_path(lane.canonicalize().unwrap());
        let honest = fs::read(&base).unwrap();
        // The new modification time is set, not waited for.
        fn rewrite(base: &Path, bytes: &[u8], mtime_s: u64) {
            set_file_writable(base).unwrap();
            fs::write(base, bytes).unwrap();
            File::options()
                .write(true)
                .open(base)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(mtime_s))
                .unwrap();
            set_file_readonly(base).unwrap();
        }
        let check = || {
            check_identity(
                &File::open(&base).unwrap(),
                &lease.base,
                "base snapshot",
                &lease_path,
            )
            .map_err(|e| format!("{e:#}"))
        };
        rewrite(&base, &honest, 1_000);
        check().expect("the admitted bytes under a new modification time");

        let longer = [honest.as_slice(), b"x"].concat();
        for (what, bytes) in [
            ("longer", longer.as_slice()),
            ("truncated", &honest[..honest.len() / 2]),
            ("empty", &honest[..0]),
        ] {
            rewrite(&base, bytes, 2_000);
            let err = check().expect_err(what);
            assert!(err.contains("replaced or modified"), "{what}: {err}");
        }

        // The bytes read are the admitted ones, and by the time they are hashed
        // the file holds others.
        rewrite(&base, &honest, 3_000);
        let mut changed = honest.clone();
        *changed.last_mut().unwrap() ^= 0xff;
        let target = base.clone();
        AFTER_READ_FOR_HASH.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || rewrite(&target, &changed, 4_000)));
        });
        let err = check().expect_err("a base rewritten while it was hashed was admitted");
        assert!(err.contains("changed while it was being hashed"), "{err}");
        let _ = remove_readonly_tree(&root);
    }

    /// A damaged cache entry is replaced, and the replacement is said aloud.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn replacing_a_damaged_cache_entry_is_said() {
        let root = temp_repo_dir("replaced-base");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let first = add_lane(&anchor, &root, "lane-1");
        let second = add_lane(&anchor, &root, "lane-2");
        let lease = provision_stacked_worktree(&anchor, &first).unwrap();
        assert!(REPLACED_BASES.with(|said| said.borrow().is_empty()));

        let base = lease.base_sqlite_path();
        let mut bytes = fs::read(&base).unwrap();
        *bytes.last_mut().unwrap() ^= 0xff;
        make_tree_writable(base.parent().unwrap());
        set_file_writable(&base).unwrap();
        fs::write(&base, &bytes).unwrap();
        set_file_readonly(&base).unwrap();
        provision_stacked_worktree(&anchor, &second).unwrap();
        let said = REPLACED_BASES.with(std::cell::RefCell::take);
        assert!(
            said.len() == 1 && said[0].contains("replacing a cached base blob"),
            "{said:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Import paths that tie on their last segment do not say which of them the
    /// base resolved: none of them is given its directory, so a path the lane
    /// keeps or adds is linked only when the rest of the file proves it.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_tied_go_import_paths_are_given_no_directory() {
        fn hints(specs: &[&str], dirs: &[&str]) -> (Vec<String>, Vec<String>) {
            let dirs: BTreeSet<String> = dirs.iter().map(|d| d.to_string()).collect();
            let found = go_base_import_hints(specs, &dirs);
            (
                found
                    .exact
                    .iter()
                    .map(|(s, d)| format!("{s} -> {d}"))
                    .collect(),
                found
                    .prefixes
                    .iter()
                    .map(|(p, d)| format!("{p} -> {d}"))
                    .collect(),
            )
        }
        let none = (Vec::new(), Vec::new());
        assert_eq!(
            hints(
                &["example.com/app/util", "github.com/other/util"],
                &["util"]
            ),
            none
        );
        // One path per directory, but nothing says which goes with which.
        assert_eq!(
            hints(&["a.com/x/util", "b.com/y/util"], &["p/util", "q/util"]),
            none
        );
        // A path with a longer match elsewhere claims nothing here.
        assert_eq!(
            hints(
                &["example.com/app/util", "example.com/app/x/util"],
                &["util", "x/util"]
            ),
            (
                vec![
                    "example.com/app/util -> util".to_string(),
                    "example.com/app/x/util -> x/util".to_string(),
                ],
                vec![
                    "example.com/app/x -> x".to_string(),
                    "example.com/app -> ".to_string(),
                ]
            )
        );

        const BOTH: &str = "package api\n\nimport (\n\t_ \"example.com/app/store\"\n\t_ \"example.com/app/util\"\n\t_ \"github.com/other/util\"\n)\n";
        const BARE: &str =
            "package api\n\nimport (\n\t_ \"example.com/app/util\"\n\t_ \"github.com/other/util\"\n)\n";
        let files = [
            "store/db.go",
            "util/u.go",
            "cfg/cfg.go",
            "api/handler.go",
            "api/bare.go",
            "web2/w.go",
        ];
        let root = temp_repo_dir("go-tied-paths");
        let anchor = root.join("anchor");
        for dir in ["store", "util", "cfg", "api", "web2"] {
            fs::create_dir_all(anchor.join(dir)).unwrap();
        }
        for (rel, src) in [
            ("store/db.go", "package store\n"),
            ("util/u.go", "package util\n"),
            ("cfg/cfg.go", "package cfg\n"),
            ("api/handler.go", BOTH),
            ("api/bare.go", BARE),
            (
                "web2/w.go",
                "package web2\n\nimport (\n\t_ \"example.com/app/store\"\n\t_ \"example.com/app/util\"\n)\n",
            ),
        ] {
            fs::write(anchor.join(rel), src).unwrap();
        }
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &files);
        let lane = add_lane(&anchor, &root, "lane-go-tied");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // A witnessed module prefix settles the tie, for the path under it.
        assert_eq!(
            hints(
                &[
                    "example.com/app/store",
                    "example.com/app/util",
                    "github.com/other/util"
                ],
                &["store", "util"]
            ),
            (
                vec![
                    "example.com/app/store -> store".to_string(),
                    "example.com/app/util -> util".to_string(),
                ],
                vec!["example.com/app -> ".to_string()]
            )
        );

        // An importer the lane did not edit keeps what its imports reached,
        // tie or not.
        fs::write(lane.join("util/u.go"), "package util\n\nfunc U() {}\n").unwrap();
        let live = live_go_package_edges(&lane);
        assert_eq!(live, full_build_go_package_edges(&lane, &files, &[]));
        assert!(
            live.contains(&"api/bare.go -> package:util/util".to_string()),
            "{live:?}"
        );

        // The lane drops the path under this module, keeps the foreign one and
        // adds another foreign path whose tail is a live directory.
        fs::write(
            lane.join("api/handler.go"),
            "package api\n\nimport (\n\t_ \"example.com/app/store\"\n\t_ \"github.com/other/cfg\"\n\t_ \"github.com/other/util\"\n)\n",
        )
        .unwrap();
        let live = live_go_package_edges(&lane);
        let full = full_build_go_package_edges(&lane, &files, &[]);
        let handler = |edges: &[String]| -> Vec<String> {
            edges
                .iter()
                .filter(|e| e.starts_with("api/handler.go "))
                .cloned()
                .collect()
        };
        assert_eq!(handler(&full), ["api/handler.go -> package:store/store"]);
        assert_eq!(handler(&live), handler(&full));

        // Nothing else in this file proves a module prefix, so the tie stays
        // unresolved, and the answer says which paths were not linked. A fresh
        // open says it before any merge has run.
        fs::write(lane.join("api/bare.go"), format!("{BARE}// touched\n")).unwrap();
        StackedStore::open(&lane).unwrap().sync_worktree().unwrap();
        let said = StackedStore::open(&lane)
            .unwrap()
            .incompleteness_reason()
            .unwrap()
            .unwrap();
        assert!(
            said.contains("api/bare.go: example.com/app/util, github.com/other/util"),
            "{said}"
        );
        assert!(!said.contains("api/handler.go:"), "{said}");
        let live = live_go_package_edges(&lane);
        assert!(
            !live.iter().any(|e| e.starts_with("api/bare.go ")),
            "{live:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A source replaced by a symlink the repository does not contain is a file
    /// the lane was refused, not a deleted one: its rows go, the refusal is
    /// recorded, and coverage counts it as a full build would.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_refused_symlinks_are_refusals_not_deletions() {
        use std::os::unix::fs::symlink;
        let root = temp_repo_dir("refused-links");
        let anchor = root.join("anchor");
        let outside = root.join("outside");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::create_dir_all(anchor.join("pkg")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("p.go"), "package pkg\n\nfunc Outsider() {}\n").unwrap();
        let files = ["src/svc.go", "src/gone.go", "src/late.go", "pkg/p.go"];
        fs::write(anchor.join(files[0]), "package src\n\nfunc Svc() {}\n").unwrap();
        fs::write(anchor.join(files[1]), "package src\n\nfunc Gone() {}\n").unwrap();
        fs::write(anchor.join(files[2]), "package src\n\nfunc Late() {}\n").unwrap();
        fs::write(anchor.join(files[3]), "package pkg\n\nfunc Inside() {}\n").unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree_as(&anchor, &files, &[], Some(0));
        let lane = add_lane(&anchor, &root, "lane-refused");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let refused = |stacked: &StackedStore| {
            let cached = stacked
                .recompute_dead_analysis(&crate::cancel::Cancel::new())
                .unwrap()
                .unwrap();
            cached
                .analysis
                .as_ref()
                .unwrap()
                .partial_causes
                .as_ref()
                .and_then(|c| c.discovery_refused)
                .unwrap_or(0)
        };

        // A tracked file, an untracked one and a directory become links out of
        // the repository; two files are really deleted.
        fs::remove_file(lane.join("src/svc.go")).unwrap();
        symlink(outside.join("p.go"), lane.join("src/svc.go")).unwrap();
        symlink(outside.join("absent.go"), lane.join("src/new.go")).unwrap();
        fs::remove_file(lane.join("src/gone.go")).unwrap();
        fs::remove_file(lane.join("src/late.go")).unwrap();
        fs::remove_dir_all(lane.join("pkg")).unwrap();
        symlink(&outside, lane.join("pkg")).unwrap();

        let report = StackedStore::open(&lane).unwrap().sync_worktree().unwrap();
        assert_eq!(
            report.deleted_files, 3,
            "gone.go, late.go, pkg/p.go: {report:?}"
        );
        let stacked = StackedStore::open(&lane).unwrap();
        assert!(
            stacked.symbols_for_file("pkg/p.go").unwrap().is_empty(),
            "bytes outside the repository were indexed"
        );
        assert!(stacked.symbols_for_file("src/svc.go").unwrap().is_empty());
        assert_eq!(refused(&stacked), 3, "src/svc.go, src/new.go, pkg");
        let said = stacked.incompleteness_reason().unwrap().unwrap();
        assert!(said.contains("3 deleted file(s)"), "{said}");
        assert!(said.contains("3 refused path(s)"), "{said}");
        for path in ["src/svc.go", "src/new.go", "pkg"] {
            assert!(said.contains(path), "{said}");
        }
        assert!(stacked.unsynced_paths().unwrap().is_empty());
        drop(stacked);

        // A deleted file that comes back as a refused link is not covered by
        // its deletion row, and the single-file sync records the refusal too.
        symlink(outside.join("p.go"), lane.join("src/late.go")).unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        assert!(stacked.unsynced_paths().unwrap().contains("src/late.go"));
        stacked.sync_file_from_disk("src/late.go").unwrap();
        assert!(!stacked.unsynced_paths().unwrap().contains("src/late.go"));
        assert_eq!(refused(&stacked), 4);

        // Putting the files back clears their refusals.
        for rel in ["src/svc.go", "src/late.go", "src/new.go"] {
            fs::remove_file(lane.join(rel)).unwrap();
        }
        run_git_ok(&lane, &["checkout", "--", "src/svc.go", "src/late.go"]);
        stacked.sync_worktree().unwrap();
        let stacked = StackedStore::open(&lane).unwrap();
        assert_eq!(refused(&stacked), 1, "only pkg is left");
        let _ = remove_readonly_tree(&root);
    }

    /// A lane over a base written with other extraction or resolver numbers
    /// mixes old and new results, and says so; a base with this build's numbers
    /// gets no such notice.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn stacked_base_with_other_numbers_is_named_in_the_answer() {
        const NOTICE: &str = "different extraction or resolver numbers";
        let said = |lane: &Path| {
            StackedStore::open(lane)
                .unwrap()
                .incompleteness_reason()
                .unwrap()
                .unwrap_or_default()
        };

        // The resolver number: publish does not ask it, so an old donor gives
        // an old base.
        for (epoch, advice) in [(Some("1"), "devmap seed --stacked"), (None, "")] {
            let root = temp_repo_dir("other-resolver");
            let anchor = root.join("anchor");
            seed_indexed_git_repo(&anchor);
            if let Some(epoch) = epoch {
                let conn = rusqlite::Connection::open(store_path(&anchor)).unwrap();
                conn.execute(
                    "UPDATE generations
                        SET analysis_json = json_set(analysis_json, '$.resolver_epoch', ?1)",
                    [epoch],
                )
                .unwrap();
                conn.execute(
                    "UPDATE generation_analysis_meta SET resolver_epoch = ?1",
                    [epoch],
                )
                .unwrap();
            }
            let lane = add_lane(&anchor, &root, "lane");
            provision_stacked_worktree(&anchor, &lane).unwrap();
            let text = said(&lane);
            assert_eq!(text.contains(NOTICE), epoch.is_some(), "{text}");
            assert!(text.contains(advice), "{text}");
            let _ = remove_readonly_tree(&root);
        }

        // The extraction number: publish refuses an old donor, and a base from
        // before texts were withheld is refused outright. So the lane's base is
        // rewritten as a newer binary would have left it.
        let root = temp_repo_dir("other-extraction");
        let anchor = root.join("anchor");
        seed_indexed_git_repo(&anchor);
        let lane = add_lane(&anchor, &root, "lane");
        let mut lease = provision_stacked_worktree(&anchor, &lane).unwrap();
        let base = lease.base_sqlite_path();
        make_tree_writable(base.parent().unwrap());
        set_file_writable(&base).unwrap();
        {
            let conn = rusqlite::Connection::open(&base).unwrap();
            let _: String = conn
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .unwrap();
            let changed = conn
                .execute(
                    "UPDATE file_payloads SET analyzer_version = analyzer_version || '0'",
                    [],
                )
                .unwrap();
            assert!(changed > 0);
        }
        set_file_readonly(&base).unwrap();
        // Sealing the directory again touched both files: record them anew.
        if let Some(csr) = lease.csr.as_mut() {
            let path = base.with_file_name(BASE_CSR);
            set_file_readonly(&path).unwrap();
            *csr = file_record(&File::open(&path).unwrap(), csr.sha256.clone()).unwrap();
        }
        lease.base =
            file_record(&File::open(&base).unwrap(), sha256_file_hex(&base).unwrap()).unwrap();
        fs::write(
            stack_lease_path(lane.canonicalize().unwrap().as_path()),
            serde_json::to_vec_pretty(&lease).unwrap(),
        )
        .unwrap();
        let text = said(&lane);
        assert!(
            text.contains(NOTICE) && text.contains("devmap seed --stacked"),
            "{text}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A dependency whose path ends like an in-repo package directory leaves the
    /// repository in a lane as it does in a full build: no import edge, no call
    /// edge, no type reference. The module's own packages still bind, through
    /// the `go.mod` on disk rather than through what the base had resolved.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_go_dependencies_do_not_bind_to_in_repo_namesakes() {
        const GO_MOD: &str =
            "module example.com/app\n\ngo 1.22\n\nreplace example.com/fork => ./third/fork\n";
        let sources = [
            ("go.mod", GO_MOD),
            ("root.go", "package app\n\nfunc Root() int { return 1 }\n"),
            (
                "pkg/errors/errors.go",
                "package errors\n\ntype Frame struct{}\n\nfunc New(m string) error { return nil }\n",
            ),
            ("pkg/log/log.go", "package log\n\nfunc Print() {}\n"),
            ("third/fork/f.go", "package fork\n\nfunc Fork() {}\n"),
            ("cmd/run.go", "package cmd\n\nfunc Run() {}\n"),
        ];
        let files: Vec<&str> = sources.iter().map(|(path, _)| *path).collect();
        let go_modules = [devmap_extract::parse_go_mod("go.mod", GO_MOD).unwrap()];

        let root = temp_repo_dir("arch-go-dependency");
        let anchor = root.join("anchor");
        for (path, source) in sources {
            let at = anchor.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, source).unwrap();
        }
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree_with_go_modules(&anchor, &files, &go_modules);
        let lane = add_lane(&anchor, &root, "lane-go-dependency");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let outbound = |lane: &Path| -> Vec<String> {
            let mut stacked = StackedStore::open(lane).unwrap();
            stacked.sync_worktree().unwrap();
            let (_, edges) = stacked
                .generation_edges_with_id(&crate::cancel::Cancel::new())
                .unwrap()
                .unwrap();
            let mut out: Vec<String> = (0..edges.len() as u32)
                .filter(|&i| {
                    edges.source_file(i) == "cmd/run.go" && edges.target_file(i) != "cmd/run.go"
                })
                .filter(|&i| edges.kind(i) != EdgeKind::MemberOf)
                .map(|i| format!("{:?} {}", edges.kind(i), edges.target_file(i)))
                .collect();
            out.sort();
            out.dedup();
            out
        };

        fs::write(
            lane.join("cmd/run.go"),
            "package cmd\n\nimport \"github.com/pkg/errors\"\n\nfunc Run(f errors.Frame) error { return errors.New(\"x\") }\n",
        )
        .unwrap();
        assert_eq!(outbound(&lane), Vec::<String>::new());
        assert_eq!(
            full_build_go_package_edges(&lane, &files, &go_modules),
            Vec::<String>::new()
        );

        fs::write(
            lane.join("cmd/run.go"),
            "package cmd\n\nimport (\n\t\"example.com/app\"\n\t\"example.com/app/pkg/errors\"\n\t\"example.com/fork\"\n\t\"github.com/other/pkg/log\"\n)\n\nfunc Run(f errors.Frame) error {\n\tapp.Root()\n\tfork.Fork()\n\tlog.Print()\n\treturn errors.New(\"x\")\n}\n",
        )
        .unwrap();
        let live = outbound(&lane);
        for target in [
            "Imports package:./app",
            "Imports package:pkg/errors/errors",
            "Imports package:third/fork/fork",
            "Calls pkg/errors/errors.go",
        ] {
            assert!(live.iter().any(|edge| edge == target), "{target}: {live:?}");
        }
        assert!(
            !live.iter().any(|edge| edge.contains("pkg/log")),
            "{live:?}"
        );
        assert_eq!(
            live_go_package_edges(&lane),
            full_build_go_package_edges(&lane, &files, &go_modules)
        );
        let _ = remove_readonly_tree(&root);
    }

    /// Once a `go.mod` covers a file it settles every import of it: paths that
    /// tie are not reported as unresolved. An unedited importer follows the lane's
    /// own `go.mod`, whether that is new, changed or gone, and is left alone when
    /// only a dependency was bumped.
    #[cfg(feature = "parse")]
    #[test]
    fn stacked_go_mod_settles_ties_and_kept_imports() {
        enum Lane {
            EditsImporter,
            Writes(&'static str),
            Drops,
        }
        struct Case {
            name: &'static str,
            packages: &'static [&'static str],
            api: &'static str,
            base_mod: Option<&'static str>,
            lane: Lane,
            /// Files of another language, so that the Go files are too few for a
            /// full pass on their number alone.
            crowded: bool,
            base_dir: Option<&'static str>,
            lane_dir: Option<&'static str>,
            /// The importer is resolved again by itself, or in a full pass.
            asked: bool,
            full_pass: bool,
        }
        const TIED: &str =
            "package api\n\nimport (\n\t_ \"example.com/app/util\"\n\t_ \"github.com/other/util\"\n)\n";
        // Without a `go.mod` only a directory of two segments is linked.
        const ALONE: &str = "package api\n\nimport _ \"example.com/app/internal/util\"\n";
        const DEP: &str = "package api\n\nimport _ \"example.com/dep\"\n";
        const APP: &str = "module example.com/app\n\ngo 1.22\n";
        const RENAMED: &str = "module example.com/renamed\n\ngo 1.22\n";
        const UTIL: &str = "internal/util";
        let cases = [
            Case {
                name: "go-mod-tie",
                packages: &["util"],
                api: TIED,
                base_mod: Some(APP),
                lane: Lane::EditsImporter,
                crowded: true,
                base_dir: Some("util"),
                lane_dir: Some("util"),
                asked: false,
                full_pass: false,
            },
            Case {
                name: "go-mod-added",
                packages: &[UTIL],
                api: ALONE,
                base_mod: None,
                lane: Lane::Writes(RENAMED),
                crowded: true,
                base_dir: Some(UTIL),
                lane_dir: None,
                asked: false,
                full_pass: true,
            },
            Case {
                name: "go-mod-added-full",
                packages: &[UTIL],
                api: ALONE,
                base_mod: None,
                lane: Lane::Writes(RENAMED),
                crowded: false,
                base_dir: Some(UTIL),
                lane_dir: None,
                asked: false,
                full_pass: true,
            },
            Case {
                name: "go-mod-dropped",
                packages: &[UTIL],
                api: ALONE,
                base_mod: Some(RENAMED),
                lane: Lane::Drops,
                crowded: true,
                base_dir: None,
                lane_dir: Some(UTIL),
                asked: false,
                full_pass: true,
            },
            Case {
                name: "go-mod-replace",
                packages: &[UTIL, "internal/other"],
                api: DEP,
                base_mod: Some(
                    "module example.com/app\n\nreplace example.com/dep => ./internal/util\n",
                ),
                lane: Lane::Writes(
                    "module example.com/app\n\nreplace example.com/dep => ./internal/other\n",
                ),
                crowded: true,
                base_dir: Some(UTIL),
                lane_dir: Some("internal/other"),
                asked: false,
                full_pass: true,
            },
            Case {
                name: "go-mod-bumped",
                packages: &[UTIL],
                api: ALONE,
                base_mod: Some(APP),
                lane: Lane::Writes(
                    "module example.com/app\n\ngo 1.23\n\nrequire example.com/x v1.2.0\n",
                ),
                crowded: true,
                base_dir: Some(UTIL),
                lane_dir: Some(UTIL),
                asked: false,
                full_pass: false,
            },
        ];
        let edges = |dir: Option<&str>| -> Vec<String> {
            dir.map(|dir| {
                let package = dir.rsplit('/').next().unwrap();
                format!("api/api.go -> package:{dir}/{package}")
            })
            .into_iter()
            .collect()
        };
        for case in cases {
            let name = case.name;
            let root = temp_repo_dir(name);
            let anchor = root.join("anchor");
            let mut files = vec!["api/api.go".to_string()];
            let write = |rel: &str, text: &str| {
                let at = anchor.join(rel);
                fs::create_dir_all(at.parent().unwrap()).unwrap();
                fs::write(at, text).unwrap();
            };
            write("api/api.go", case.api);
            for dir in case.packages {
                let package = dir.rsplit('/').next().unwrap();
                write(&format!("{dir}/p.go"), &format!("package {package}\n"));
                files.push(format!("{dir}/p.go"));
            }
            for n in 0..if case.crowded { 9 } else { 0 } {
                write(&format!("notes/n{n}.py"), "N = 1\n");
                files.push(format!("notes/n{n}.py"));
            }
            let sources: Vec<&str> = files.iter().map(String::as_str).collect();
            let mut indexed = sources.clone();
            if let Some(text) = case.base_mod {
                write("go.mod", text);
                indexed.push("go.mod");
            }
            run_git_ok(&anchor, &["init", "-b", "main"]);
            run_git_ok(&anchor, &["add", "."]);
            run_git_ok(&anchor, &["commit", "-m", "init"]);
            let modules = |text: Option<&str>| -> Vec<_> {
                text.map(|text| devmap_extract::parse_go_mod("go.mod", text).unwrap())
                    .into_iter()
                    .collect()
            };
            index_tree_with_go_modules(&anchor, &indexed, &modules(case.base_mod));
            assert_eq!(
                full_build_go_package_edges(&anchor, &sources, &modules(case.base_mod)),
                edges(case.base_dir),
                "{name}: what the base holds"
            );
            let lane = add_lane(&anchor, &root, "lane");
            provision_stacked_worktree(&anchor, &lane).unwrap();
            let lane_mod = match case.lane {
                Lane::EditsImporter => {
                    let edited = format!("{}\nfunc Added() {{}}\n", case.api);
                    fs::write(lane.join("api/api.go"), edited).unwrap();
                    case.base_mod
                }
                Lane::Writes(text) => {
                    fs::write(lane.join("go.mod"), text).unwrap();
                    Some(text)
                }
                Lane::Drops => {
                    fs::remove_file(lane.join("go.mod")).unwrap();
                    None
                }
            };

            let passes = STACKED_MERGE_FULL_FALLBACKS.with(|count| count.get());
            STACKED_MERGE_AFFECTED_DECODES.with(|paths| paths.borrow_mut().clear());
            let live = live_go_package_edges(&lane);
            assert_eq!(live, edges(case.lane_dir), "{name}");
            assert_eq!(
                live,
                full_build_go_package_edges(&lane, &sources, &modules(lane_mod)),
                "{name}"
            );
            assert_eq!(
                STACKED_MERGE_FULL_FALLBACKS.with(|count| count.get()) > passes,
                case.full_pass,
                "{name}: a full pass"
            );
            let asked = STACKED_MERGE_AFFECTED_DECODES
                .with(|paths| paths.borrow().iter().any(|path| path == "api/api.go"));
            assert_eq!(asked, case.asked, "{name}: the importer is asked again");
            let said = StackedStore::open(&lane)
                .unwrap()
                .incompleteness_reason()
                .unwrap()
                .unwrap_or_default();
            assert!(
                !said.contains("Go imports are left unresolved"),
                "{name}: {said}"
            );
            let _ = remove_readonly_tree(&root);
        }
    }

    /// Every edge of a resolution from nothing, against every edge of the lane.
    #[cfg(feature = "parse")]
    fn all_edges<'a>(
        edges: impl Iterator<Item = (String, &'a str, &'a str, &'a str, &'a str)>,
    ) -> BTreeSet<String> {
        edges
            .map(|(kind, from, to, source, target)| {
                format!("{kind} {from} {source} -> {to} {target}")
            })
            .collect()
    }

    #[cfg(feature = "parse")]
    fn live_all_edges(lane: &Path) -> BTreeSet<String> {
        let mut stacked = StackedStore::open(lane).unwrap();
        stacked.sync_worktree().unwrap();
        let (_, edges) = stacked
            .generation_edges_with_id(&crate::cancel::Cancel::new())
            .unwrap()
            .unwrap();
        all_edges((0..edges.len() as u32).map(|i| {
            (
                format!("{:?}", edges.kind(i)),
                edges.source_file(i),
                edges.target_file(i),
                edges.source_symbol(i),
                edges.target_symbol(i),
            )
        }))
    }

    #[cfg(feature = "parse")]
    fn cold_all_edges(root: &Path, rel_paths: &[&str], go_mod: &str) -> BTreeSet<String> {
        let extractions: Vec<Extraction> = rel_paths
            .iter()
            .map(|rel| {
                devmap_extract::extract_file(rel, &fs::read_to_string(root.join(rel)).unwrap())
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_go_modules(&[devmap_extract::parse_go_mod("go.mod", go_mod).unwrap()]);
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        all_edges(resolution.edges.iter().map(|edge| {
            (
                format!("{:?}", edge.edge_kind),
                &*edge.source_file,
                &*edge.target_file,
                &*edge.source_symbol,
                &*edge.target_symbol,
            )
        }))
    }

    /// Two types with one method name: only a typed receiver tells the calls
    /// apart, so a lane that changes `go.mod` has to resolve as a build would.
    #[cfg(feature = "parse")]
    #[test]
    fn a_lane_that_changes_go_mod_answers_every_edge_as_a_build_does() {
        const APP: &str = "module example.com/app\n\ngo 1.22\n";
        const REPLACED: &str =
            "module example.com/app\n\ngo 1.22\n\nreplace example.com/dep => ./svc\n";
        const RENAMED: &str = "module example.com/renamed\n\ngo 1.22\n";
        const BUMPED: &str = "module example.com/app\n\ngo 1.23\n\nrequire example.com/x v1.2.0\n";
        let sources = [
            (
                "svc/types.go",
                "package svc\n\ntype A struct{}\n\nfunc (A) Run() {}\n\ntype B struct{}\n\nfunc (B) Run() {}\n",
            ),
            (
                "cmd/main.go",
                "package cmd\n\nimport \"example.com/app/svc\"\n\nfunc Main(a svc.A, b svc.B) {\n\ta.Run()\n\tb.Run()\n}\n",
            ),
            (
                "web/page.ts",
                "export function helper() { return 1; }\nexport function page() { return helper(); }\n",
            ),
        ];
        for (name, lane_mod, full_pass) in [
            ("replaced", REPLACED, true),
            ("renamed", RENAMED, true),
            ("bumped", BUMPED, false),
        ] {
            let root = temp_repo_dir(&format!("go-mod-edges-{name}"));
            let anchor = root.join("anchor");
            let write = |rel: &str, text: &str| {
                let at = anchor.join(rel);
                fs::create_dir_all(at.parent().unwrap()).unwrap();
                fs::write(at, text).unwrap();
            };
            let mut files = vec!["go.mod".to_string()];
            write("go.mod", APP);
            for (rel, text) in sources {
                write(rel, text);
                files.push(rel.to_string());
            }
            // Too many other files for the Go ones alone to ask for a full pass.
            for n in 0..9 {
                let rel = format!("notes/n{n}.py");
                write(&rel, "N = 1\n");
                files.push(rel);
            }
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            run_git_ok(&anchor, &["init", "-b", "main"]);
            run_git_ok(&anchor, &["add", "."]);
            run_git_ok(&anchor, &["commit", "-m", "init"]);
            let modules = [devmap_extract::parse_go_mod("go.mod", APP).unwrap()];
            index_tree_with_go_modules(&anchor, &files, &modules);
            let lane = add_lane(&anchor, &root, "lane");
            provision_stacked_worktree(&anchor, &lane).unwrap();
            fs::write(lane.join("go.mod"), lane_mod).unwrap();

            let passes = STACKED_MERGE_FULL_FALLBACKS.with(|count| count.get());
            let live = live_all_edges(&lane);
            let ran_full = STACKED_MERGE_FULL_FALLBACKS.with(|count| count.get()) > passes;
            let cold = cold_all_edges(&lane, &files, lane_mod);
            let typed = cold
                .iter()
                .filter(|edge| edge.starts_with("Calls cmd/main.go") && edge.ends_with(".Run"))
                .count();
            assert_eq!(
                typed,
                if name == "renamed" { 0 } else { 2 },
                "{name}: {cold:?}"
            );
            if full_pass {
                assert_eq!(live, cold, "{name}");
            } else {
                for edge in cold.iter().filter(|edge| edge.starts_with("Calls ")) {
                    assert!(live.contains(edge), "{name}: {edge} missing from {live:?}");
                }
            }
            assert_eq!(ran_full, full_pass, "{name}: a full pass");
            let _ = remove_readonly_tree(&root);
        }
    }

    /// A base with edges and no list of its files cannot be resolved again, so a
    /// lane that changes `go.mod` over it refuses to answer.
    #[cfg(feature = "parse")]
    #[test]
    fn a_changed_go_mod_over_a_base_without_a_file_list_is_refused() {
        let root = temp_repo_dir("go-mod-no-file-list");
        let anchor = root.join("anchor");
        let empty = root.join("empty");
        fs::create_dir_all(&anchor).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::write(anchor.join("go.mod"), "module example.com/app\n\ngo 1.22\n").unwrap();
        fs::write(
            anchor.join("main.go"),
            "package main\n\nfunc work() {}\n\nfunc main() { work() }\n",
        )
        .unwrap();
        for dir in [&anchor, &empty] {
            run_git_ok(dir, &["init", "-b", "main"]);
            run_git_ok(dir, &["add", "-A"]);
            run_git_ok(dir, &["commit", "--allow-empty", "-m", "init"]);
        }
        let modules =
            [
                devmap_extract::parse_go_mod("go.mod", "module example.com/app\n\ngo 1.22\n")
                    .unwrap(),
            ];
        index_tree_with_go_modules(&anchor, &["go.mod", "main.go"], &modules);
        index_tree_with_go_modules(&empty, &[], &[]);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(
            lane.join("go.mod"),
            "module example.com/renamed\n\ngo 1.22\n",
        )
        .unwrap();
        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();
        let (generation, edges) = stacked.base.generation_edges_with_id().unwrap().unwrap();
        assert!(!edges.is_empty(), "fixture");

        let without_files = Store::open(store_path(&empty)).unwrap();
        let err = merge_generation_edges(
            &stacked.worktree_root,
            &edges,
            &stacked.overlay,
            &without_files,
            generation,
            &crate::cancel::Cancel::new(),
        )
        .expect_err("must not answer");
        assert!(err.to_string().contains("changes go.mod"), "{err:#}");
        let _ = remove_readonly_tree(&root);
    }

    /// A parameter or a local that hides an import is not the import.
    #[cfg(feature = "parse")]
    #[test]
    fn a_lane_keeps_the_calls_on_a_name_that_hides_an_import() {
        const APP: &str = "module example.com/app\n\ngo 1.22\n";
        let sources = [
            (
                "svc/logger.go",
                "package svc\n\ntype Logger struct{}\n\nfunc (*Logger) Print(m string) {}\n",
            ),
            ("util/util.go", "package util\n\nfunc Help() {}\n"),
            ("svc/run.go", "package svc\n"),
        ];
        let root = temp_repo_dir("go-hidden-import");
        let anchor = root.join("anchor");
        for (rel, text) in [("go.mod", APP)].into_iter().chain(sources) {
            let at = anchor.join(rel);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        }
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let files = ["go.mod", "svc/logger.go", "util/util.go", "svc/run.go"];
        let modules = [devmap_extract::parse_go_mod("go.mod", APP).unwrap()];
        index_tree_with_go_modules(&anchor, &files, &modules);
        let lane = add_lane(&anchor, &root, "lane");
        provision_stacked_worktree(&anchor, &lane).unwrap();
        fs::write(
            lane.join("svc/run.go"),
            "package svc\n\nimport (\n\t\"log\"\n\t\"example.com/app/util\"\n)\n\nfunc Param(log *Logger) {\n\tlog.Print(\"a\")\n}\n\nfunc Local() {\n\tlog := &Logger{}\n\tlog.Print(\"b\")\n}\n\nfunc Real() {\n\tlog.Print(\"c\")\n\tutil.Help()\n}\n",
        )
        .unwrap();
        let calls = |edges: BTreeSet<String>| -> BTreeSet<String> {
            edges
                .into_iter()
                .filter(|edge| edge.starts_with("Calls svc/run.go"))
                .collect()
        };
        let cold = calls(cold_all_edges(&lane, &files, APP));
        let live = calls(live_all_edges(&lane));
        assert_eq!(live, cold);
        for (caller, called) in [("Param", "Print"), ("Local", "Print"), ("Real", "Help")] {
            assert!(
                live.iter()
                    .any(|edge| edge.contains(&format!("::{caller} ->")) && edge.ends_with(called)),
                "{caller}: {live:?}"
            );
        }
        assert!(
            !live
                .iter()
                .any(|edge| edge.contains("::Real ->") && edge.ends_with("Print")),
            "{live:?}"
        );
        let _ = remove_readonly_tree(&root);
    }

    /// A second full merge in one process waits for the first, and gives up when
    /// its caller does.
    #[test]
    fn a_waiting_full_merge_can_be_cancelled() {
        let held = one_full_merge_at_a_time(&crate::cancel::Cancel::new()).unwrap();
        let cancel = crate::cancel::Cancel::new();
        let waiter = {
            let cancel = cancel.clone();
            std::thread::spawn(move || one_full_merge_at_a_time(&cancel).map(drop))
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(!waiter.is_finished(), "it takes its turn");
        cancel.cancel();
        let err = waiter.join().unwrap().expect_err("cancelled while waiting");
        assert!(err
            .downcast_ref::<crate::cancel::QueryCancelled>()
            .is_some());
        drop(held);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn stacked_architecture_matches_full_build_for_rust_go_and_typescript() {
        // 1. Rust: dirty edit adds `use crate::store::fetch_row;` + `use std::collections::HashMap;`
        //    and calls clean base-generation `fetch_row()`.
        {
            let root = temp_repo_dir("arch-parity-rust");
            let anchor = root.join("anchor");
            fs::create_dir_all(anchor.join("src/api")).unwrap();
            fs::create_dir_all(anchor.join("src/store")).unwrap();
            fs::write(anchor.join("src/lib.rs"), "pub mod api;\npub mod store;\n").unwrap();
            fs::write(
                anchor.join("src/store/mod.rs"),
                "pub fn fetch_row() -> i32 { 42 }\n",
            )
            .unwrap();
            fs::write(
                anchor.join("src/api/mod.rs"),
                "pub fn handle() -> i32 { 0 }\n",
            )
            .unwrap();
            run_git_ok(&anchor, &["init", "-b", "main"]);
            run_git_ok(&anchor, &["add", "."]);
            run_git_ok(&anchor, &["commit", "-m", "init"]);
            index_tree(
                &anchor,
                &["src/lib.rs", "src/store/mod.rs", "src/api/mod.rs"],
            );

            let lane = add_lane(&anchor, &root, "lane-rust");
            provision_stacked_worktree(&anchor, &lane).unwrap();

            fs::write(
                lane.join("src/api/mod.rs"),
                "use std::collections::HashMap;\nuse crate::store::fetch_row;\npub fn handle() -> i32 {\n    let _m: HashMap<String, i32> = HashMap::new();\n    fetch_row()\n}\n",
            )
            .unwrap();

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();

            let live = crate::StoreQueryEngine::new(&stacked.base)
                .with_stacked(Some(&stacked))
                .architecture(&crate::ArchitectureQuery {
                    budget: 50_000,
                    ..Default::default()
                })
                .expect("live rust architecture");
            let full = full_build_architecture_report(
                &lane,
                &["src/lib.rs", "src/store/mod.rs", "src/api/mod.rs"],
            );

            assert!(
                live.source_freshness
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.contains("answered over immutable base generation")),
                "expected delta freshness stamp: {:?}",
                live.source_freshness
            );
            assert_eq!(
                edge_signature(&live),
                edge_signature(&full),
                "Rust live vs full edges mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                subsystem_signature(&live),
                subsystem_signature(&full),
                "Rust live vs full subsystems mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                layer_signature(&live),
                layer_signature(&full),
                "Rust live vs full layers mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert!(
                live.edges
                    .iter()
                    .any(|e| e.source_subsystem == "src/api" && e.target_subsystem == "src/store"),
                "expected src/api -> src/store edge in Rust live report: {live:#?}"
            );
            assert!(
                !live
                    .edges
                    .iter()
                    .any(|e| e.target_subsystem.contains("std")),
                "external std import leaked into Rust edges: {live:#?}"
            );
            let _ = remove_readonly_tree(&root);
        }

        // 2. Go: dirty edit imports `encoding/json`, `github.com/pkg/errors`, and
        //    internal `example.com/app/internal/store`, calling clean base `store.FetchRow()`.
        {
            let root = temp_repo_dir("arch-parity-go");
            let anchor = root.join("anchor");
            fs::create_dir_all(anchor.join("api")).unwrap();
            fs::create_dir_all(anchor.join("internal/store")).unwrap();
            fs::write(
                anchor.join("internal/store/db.go"),
                "package store\n\nfunc FetchRow() int { return 42 }\n",
            )
            .unwrap();
            fs::write(
                anchor.join("api/handler.go"),
                "package api\n\nfunc Handle() int { return 0 }\n",
            )
            .unwrap();
            run_git_ok(&anchor, &["init", "-b", "main"]);
            run_git_ok(&anchor, &["add", "."]);
            run_git_ok(&anchor, &["commit", "-m", "init"]);
            index_tree(&anchor, &["internal/store/db.go", "api/handler.go"]);

            let lane = add_lane(&anchor, &root, "lane-go");
            provision_stacked_worktree(&anchor, &lane).unwrap();

            fs::write(
                lane.join("api/handler.go"),
                "package api\n\nimport (\n\t\"encoding/json\"\n\t\"github.com/pkg/errors\"\n\t\"example.com/app/internal/store\"\n)\n\nfunc Handle() int {\n\t_, _ = json.Marshal(errors.New(\"x\"))\n\treturn store.FetchRow()\n}\n",
            )
            .unwrap();

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();

            let live = crate::StoreQueryEngine::new(&stacked.base)
                .with_stacked(Some(&stacked))
                .architecture(&crate::ArchitectureQuery {
                    budget: 50_000,
                    ..Default::default()
                })
                .expect("live go architecture");
            let full =
                full_build_architecture_report(&lane, &["internal/store/db.go", "api/handler.go"]);

            assert!(
                live.source_freshness
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.contains("answered over immutable base generation")),
                "expected delta freshness stamp: {:?}",
                live.source_freshness
            );
            assert_eq!(
                edge_signature(&live),
                edge_signature(&full),
                "Go live vs full edges mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                subsystem_signature(&live),
                subsystem_signature(&full),
                "Go live vs full subsystems mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                layer_signature(&live),
                layer_signature(&full),
                "Go live vs full layers mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert!(
                live.edges.iter().any(|e| {
                    e.source_subsystem == "api" && e.target_subsystem == "internal/store"
                }),
                "expected api -> internal/store edge in Go live report: {live:#?}"
            );
            assert!(
                !live.edges.iter().any(|e| {
                    e.target_subsystem.contains("encoding")
                        || e.target_subsystem.contains("github.com")
                }),
                "external Go imports leaked into edges: {live:#?}"
            );
            let _ = remove_readonly_tree(&root);
        }

        // 3. TypeScript: dirty edit imports `@types/node` (external) and `../store/db`
        //    (clean base file) and calls `fetchRow()`.
        {
            let root = temp_repo_dir("arch-parity-ts");
            let anchor = root.join("anchor");
            fs::create_dir_all(anchor.join("api")).unwrap();
            fs::create_dir_all(anchor.join("store")).unwrap();
            fs::write(
                anchor.join("store/db.ts"),
                "export function fetchRow(): number { return 42; }\n",
            )
            .unwrap();
            fs::write(
                anchor.join("api/handler.ts"),
                "export function handle(): number { return 0; }\n",
            )
            .unwrap();
            run_git_ok(&anchor, &["init", "-b", "main"]);
            run_git_ok(&anchor, &["add", "."]);
            run_git_ok(&anchor, &["commit", "-m", "init"]);
            index_tree(&anchor, &["store/db.ts", "api/handler.ts"]);

            let lane = add_lane(&anchor, &root, "lane-ts");
            provision_stacked_worktree(&anchor, &lane).unwrap();

            fs::write(
                lane.join("api/handler.ts"),
                "import type { Buffer } from '@types/node';\nimport { fetchRow } from '../store/db';\nexport function handle(): number {\n  const _b: Buffer | null = null;\n  return fetchRow();\n}\n",
            )
            .unwrap();

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();

            let live = crate::StoreQueryEngine::new(&stacked.base)
                .with_stacked(Some(&stacked))
                .architecture(&crate::ArchitectureQuery {
                    budget: 50_000,
                    ..Default::default()
                })
                .expect("live ts architecture");
            let full = full_build_architecture_report(&lane, &["store/db.ts", "api/handler.ts"]);

            assert!(
                live.source_freshness
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.contains("answered over immutable base generation")),
                "expected delta freshness stamp: {:?}",
                live.source_freshness
            );
            assert_eq!(
                edge_signature(&live),
                edge_signature(&full),
                "TS live vs full edges mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                subsystem_signature(&live),
                subsystem_signature(&full),
                "TS live vs full subsystems mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                layer_signature(&live),
                layer_signature(&full),
                "TS live vs full layers mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert!(
                !live
                    .edges
                    .iter()
                    .any(|e| e.target_subsystem.contains("@types")),
                "external TS import leaked into edges: {live:#?}"
            );
            let _ = remove_readonly_tree(&root);
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn stacked_architecture_materialized_ancestors_match_cold_build_across_add_promote_demote_delete(
    ) {
        let root = temp_repo_dir("arch-parity-ancestors");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("api")).unwrap();
        fs::write(
            anchor.join("api/handler.ts"),
            "export function handle(): number { return 1; }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["api/handler.ts"]);

        let lane = add_lane(&anchor, &root, "lane-ancestors");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        let assert_parity = |label: &str, tracked: &[&str]| {
            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();
            let live = crate::StoreQueryEngine::new(&stacked.base)
                .with_stacked(Some(&stacked))
                .architecture(&crate::ArchitectureQuery {
                    budget: 50_000,
                    ..Default::default()
                })
                .expect("live architecture");
            let full = full_build_architecture_report(&lane, tracked);
            assert_eq!(
                subsystem_signature(&live),
                subsystem_signature(&full),
                "{label}: stacked vs cold subsystems mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                layer_signature(&live),
                layer_signature(&full),
                "{label}: stacked vs cold layers mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            assert_eq!(
                edge_signature(&live),
                edge_signature(&full),
                "{label}: stacked vs cold edges mismatch.\nlive={live:#?}\nfull={full:#?}"
            );
            let ids: BTreeSet<&str> = live
                .subsystems
                .iter()
                .map(|s| s.subsystem_id.as_str())
                .collect();
            for sub in &live.subsystems {
                if let Some(ref parent) = sub.parent_id {
                    assert!(
                        ids.contains(parent.as_str()),
                        "{label}: dangling parent_id `{parent}` for `{}`",
                        sub.subsystem_id
                    );
                }
            }
            live
        };

        // 1. Add a deeply nested file in the lane: stacked must materialize
        //    empty ancestors `pkg` and `pkg/deep`, matching a cold build.
        fs::create_dir_all(lane.join("pkg/deep/leaf")).unwrap();
        fs::write(
            lane.join("pkg/deep/leaf/mod.ts"),
            "export function leaf(): number { return 7; }\n",
        )
        .unwrap();
        let after_add = assert_parity("deep-add", &["api/handler.ts", "pkg/deep/leaf/mod.ts"]);
        assert!(
            after_add
                .subsystems
                .iter()
                .any(|s| s.subsystem_id == "pkg" && s.file_count == 0),
            "expected materialized empty ancestor `pkg`"
        );
        assert!(
            after_add
                .subsystems
                .iter()
                .any(|s| s.subsystem_id == "pkg/deep" && s.file_count == 0),
            "expected materialized empty ancestor `pkg/deep`"
        );

        // 2. Promote empty ancestor `pkg` to a non-empty subsystem with a test file
        //    so its inferred layer changes (`other` -> `tests`), matching a cold build.
        fs::write(
            lane.join("pkg/helper.test.ts"),
            "export function testHelper(): boolean { return true; }\n",
        )
        .unwrap();
        let after_promote = assert_parity(
            "promote-ancestor",
            &[
                "api/handler.ts",
                "pkg/helper.test.ts",
                "pkg/deep/leaf/mod.ts",
            ],
        );
        let pkg_promoted = after_promote
            .subsystems
            .iter()
            .find(|s| s.subsystem_id == "pkg")
            .expect("pkg");
        assert_eq!(pkg_promoted.file_count, 1);
        assert_eq!(pkg_promoted.layer, "tests");

        // 3. Demote `pkg` back to an empty ancestor by deleting `pkg/helper.test.ts`
        //    while `pkg/deep/leaf/mod.ts` remains: layer must revert to `core`.
        fs::remove_file(lane.join("pkg/helper.test.ts")).unwrap();
        let after_demote = assert_parity(
            "demote-ancestor",
            &["api/handler.ts", "pkg/deep/leaf/mod.ts"],
        );
        let pkg_demoted = after_demote
            .subsystems
            .iter()
            .find(|s| s.subsystem_id == "pkg")
            .expect("pkg");
        assert_eq!(pkg_demoted.file_count, 0);
        assert_eq!(pkg_demoted.layer, "core");

        // 4. Delete the last nested file: orphan empty ancestors `pkg/deep` and `pkg`
        //    must be pruned identically to a cold build.
        fs::remove_file(lane.join("pkg/deep/leaf/mod.ts")).unwrap();
        let after_delete = assert_parity("delete-last-nested", &["api/handler.ts"]);
        assert!(!after_delete
            .subsystems
            .iter()
            .any(|s| s.subsystem_id.starts_with("pkg")));

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn stacked_architecture_exact_accounting_over_eight_edges_zero_drift() {
        let root = temp_repo_dir("arch-parity-hub-over8");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("api")).unwrap();
        fs::create_dir_all(anchor.join("store")).unwrap();

        let mut tracked: Vec<String> = Vec::new();
        let mut hub_imports = String::new();
        let mut hub_body = String::from("export function runHub(): number {\n  return 0");
        // Create 12 distinct store files so `api/hub.ts -> store/*` has 24 base edges
        // (12 Imports + 12 Calls) and 12 distinct file pairs (> MAX_SAMPLE_SUBSYSTEM_EDGES = 8).
        for i in 1..=12 {
            let rel = format!("store/mod_{i:02}.ts");
            fs::write(
                anchor.join(&rel),
                format!("export function fn_{i:02}(): number {{ return {i}; }}\n"),
            )
            .unwrap();
            tracked.push(rel);
            hub_imports.push_str(&format!(
                "import {{ fn_{i:02} }} from '../store/mod_{i:02}';\n"
            ));
            hub_body.push_str(&format!(" + fn_{i:02}()"));
        }
        hub_body.push_str(";\n}\n");
        fs::write(
            anchor.join("api/hub.ts"),
            format!("{hub_imports}{hub_body}"),
        )
        .unwrap();
        tracked.push("api/hub.ts".to_string());
        // Keep a second clean file in `api` so `api` remains active even after `hub.ts` is deleted.
        fs::write(
            anchor.join("api/keep.ts"),
            "import { fn_01 } from '../store/mod_01';\nexport function keep(): number { return fn_01(); }\n",
        )
        .unwrap();
        tracked.push("api/keep.ts".to_string());

        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let tracked_refs: Vec<&str> = tracked.iter().map(String::as_str).collect();
        index_tree(&anchor, &tracked_refs);

        let lane = add_lane(&anchor, &root, "lane-hub");
        provision_stacked_worktree(&anchor, &lane).unwrap();

        // Refactor `api/hub.ts` down from 12 targets (24 edges) to 2 targets (4 edges).
        fs::write(
            lane.join("api/hub.ts"),
            "import { fn_01 } from '../store/mod_01';\nimport { fn_02 } from '../store/mod_02';\nexport function runHub(): number {\n  return fn_01() + fn_02();\n}\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let live_after_edit = crate::StoreQueryEngine::new(&stacked.base)
            .with_stacked(Some(&stacked))
            .architecture(&crate::ArchitectureQuery {
                budget: 50_000,
                ..Default::default()
            })
            .expect("live architecture after hub edit");
        let full_after_edit = full_build_architecture_report(&lane, &tracked_refs);
        assert_eq!(
            edge_signature(&live_after_edit),
            edge_signature(&full_after_edit),
            "hub refactor (>8 edges) drifted vs full build"
        );

        // Now delete `api/hub.ts` completely -> only `api/keep.ts` edges remain.
        fs::remove_file(lane.join("api/hub.ts")).unwrap();
        stacked.sync_file_from_disk("api/hub.ts").unwrap();
        let remaining_refs: Vec<&str> = tracked
            .iter()
            .filter(|p| p.as_str() != "api/hub.ts")
            .map(String::as_str)
            .collect();
        let live_after_delete = crate::StoreQueryEngine::new(&stacked.base)
            .with_stacked(Some(&stacked))
            .architecture(&crate::ArchitectureQuery {
                budget: 50_000,
                ..Default::default()
            })
            .expect("live architecture after hub delete");
        let full_after_delete = full_build_architecture_report(&lane, &remaining_refs);
        assert_eq!(
            edge_signature(&live_after_delete),
            edge_signature(&full_after_delete),
            "hub deletion (>8 edges) drifted vs full build"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_disjoint_functions_in_same_file_have_zero_conflicts() {
        let root = temp_repo_dir("sem-disjoint");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    let x = 1;
    x + 1
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/shared.rs"]);

        // Branch A edits only alpha
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("let x = 1;", "let x = 10;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha"]);

        // Branch B edits only beta
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("let y = 2;", "let y = 20;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit beta"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();

        assert!(report.csr_graph_available, "CSR sidecar should be loaded");
        assert_eq!(
            report.direct_dirty_node_overlap, 0,
            "disjoint functions in one file must not collide: {report:?}"
        );
        assert_eq!(
            report.caller_callee_linked_nodes, 0,
            "disjoint functions without call edges must not link: {report:?}"
        );
        assert!(report.direct_symbols.is_empty());
        assert!(report.caller_callee_links.is_empty());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_unplaced_import_hunk_uses_ast_diff_and_fails_closed_on_syntax_error() {
        let root = temp_repo_dir("sem-fallback");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
use std::fmt;

pub fn alpha() -> i32 {
    let _ = fmt::Error;
    1
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/shared.rs"]);

        // Branch A adds a clean top-level import (outside any function symbol span).
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("use std::fmt;", "use std::fmt;\nuse std::io;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit import"]);

        // Branch A-broken adds a top-level import AND a syntax error -> must fail closed.
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-a-broken"]);
        fs::write(
            anchor.join("src/shared.rs"),
            format!(
                "{}\npub fn broken( {{ {{{{\n",
                base_src.replace("use std::fmt;", "use std::fmt;\nuse std::io;")
            ),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit import with syntax error"]);

        // Branch B edits alpha()
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("1\n}", "42\n}"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        // Clean import addition does not falsely mark untouched alpha() dirty.
        let clean_report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();
        assert!(clean_report.csr_graph_available);
        assert_eq!(
            clean_report.direct_dirty_node_overlap, 0,
            "clean top-level import hunk must not mark untouched alpha dirty: {clean_report:?}"
        );

        // Non-clean parse with outside-span hunk still fails closed to file-wide marking.
        let broken_report = query_semantic_conflicts(
            &anchor,
            &store,
            "branch-a-broken",
            "branch-b",
            Some("main"),
            16,
        )
        .unwrap();
        assert!(broken_report.csr_graph_available);
        assert!(
            broken_report.direct_dirty_node_overlap >= 1,
            "unclean parse with outside-span hunk must fall back to file-wide marking: {broken_report:?}"
        );
        assert!(
            broken_report
                .direct_symbols
                .iter()
                .any(|s| s.qualified_name.ends_with("alpha")),
            "fallback overlap should include alpha: {broken_report:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn top_level_edit_narrows_dirty_symbols_via_ast_filter_when_clean() {
        let root = temp_repo_dir("sem-narrow-clean");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
use std::fmt;

pub fn alpha(input: i32) -> i32 {
    let mut acc = input + 1;
    for step in 0..4 {
        if step % 2 == 0 {
            acc += step * 3 + input;
        } else {
            acc -= step + 1;
        }
    }
    let _ = fmt::Error;
    acc
}

pub fn beta(value: i32) -> i32 {
    let mut total = value * 2;
    for idx in 0..4 {
        if idx % 2 == 0 {
            total += idx * 5 + value;
        } else {
            total -= idx + 2;
        }
    }
    total
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/shared.rs"]);

        // Branch A adds a top-level import (outside symbol spans -> resolve_hunk_touched_symbols
        // returns None) and edits alpha(), leaving beta() semantically unchanged.
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        let branch_a_src = base_src
            .replace("use std::fmt;", "use std::fmt;\nuse std::io;")
            .replace("acc += step * 3 + input;", "acc += step * 7 + input;");
        fs::write(anchor.join("src/shared.rs"), branch_a_src).unwrap();
        run_git_ok(&anchor, &["commit", "-am", "top-level import + alpha edit"]);

        // Branch B edits only beta().
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        let branch_b_src =
            base_src.replace("total += idx * 5 + value;", "total += idx * 9 + value;");
        fs::write(anchor.join("src/shared.rs"), branch_b_src).unwrap();
        run_git_ok(&anchor, &["commit", "-am", "beta edit"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let csr = store
            .open_latest_csr_sidecar()
            .unwrap()
            .expect("csr sidecar");
        let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr);
        let col_a = collect_target_dirty_nodes(
            &anchor,
            &store,
            &lookup,
            "main",
            "branch-a",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();

        let dirty_names_a: Vec<&str> = col_a
            .node_symbols
            .values()
            .map(|s| s.qualified_name.as_str())
            .collect();
        assert!(
            dirty_names_a.iter().any(|n| n.ends_with("alpha")),
            "AST-changed alpha must be marked dirty: {dirty_names_a:?}"
        );
        assert!(
            !dirty_names_a.iter().any(|n| n.ends_with("beta")),
            "AST-unchanged beta must NOT be marked dirty on clean top-level edit: {dirty_names_a:?}"
        );

        let report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();
        assert!(report.csr_graph_available);
        assert_eq!(
            report.direct_dirty_node_overlap, 0,
            "disjoint beta edit must not collide with narrowed branch-a: {report:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn top_level_edit_falls_back_to_file_wide_on_unparseable_target() {
        let root = temp_repo_dir("sem-narrow-parse-fail");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
use std::fmt;

pub fn alpha(input: i32) -> i32 {
    let mut acc = input + 1;
    for step in 0..4 {
        if step % 2 == 0 {
            acc += step * 3 + input;
        } else {
            acc -= step + 1;
        }
    }
    let _ = fmt::Error;
    acc
}

pub fn beta(value: i32) -> i32 {
    let mut total = value * 2;
    for idx in 0..4 {
        if idx % 2 == 0 {
            total += idx * 5 + value;
        } else {
            total -= idx + 2;
        }
    }
    total
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/shared.rs"]);

        // Branch A adds a top-level syntax error so tree-sitter fails to parse cleanly.
        run_git_ok(&anchor, &["checkout", "-b", "branch-broken"]);
        let broken_src = format!("use std::io;\nfn broken( {{\n{base_src}");
        fs::write(anchor.join("src/shared.rs"), broken_src).unwrap();
        run_git_ok(&anchor, &["commit", "-am", "broken syntax"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let csr = store
            .open_latest_csr_sidecar()
            .unwrap()
            .expect("csr sidecar");
        let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr);
        let col = collect_target_dirty_nodes(
            &anchor,
            &store,
            &lookup,
            "main",
            "branch-broken",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();

        let dirty_names: Vec<&str> = col
            .node_symbols
            .values()
            .map(|s| s.qualified_name.as_str())
            .collect();
        assert!(
            dirty_names.iter().any(|n| n.ends_with("alpha"))
                && dirty_names.iter().any(|n| n.ends_with("beta")),
            "unparseable target must fail closed to file-wide marking: {dirty_names:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(not(feature = "parse"))]
    #[test]
    fn top_level_edit_falls_back_to_file_wide_without_parse_feature() {
        use devmap_store::{
            CsrGraphReader, CsrGraphWriter, CsrNodeRecord, IncrementalDigestEngine,
        };
        use std::process::Command;

        let root =
            std::env::temp_dir().join(format!("devmap-stacked-no-parse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();

        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&anchor)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "DevMap Test")
                .env("GIT_AUTHOR_EMAIL", "test@devmap.local")
                .env("GIT_COMMITTER_NAME", "DevMap Test")
                .env("GIT_COMMITTER_EMAIL", "test@devmap.local")
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout)
                .expect("utf8")
                .trim()
                .to_string()
        };

        let base_src = "\
use std::fmt;

pub fn alpha(input: i32) -> i32 {
    let mut acc = input + 1;
    for step in 0..4 {
        if step % 2 == 0 {
            acc += step * 3 + input;
        } else {
            acc -= step + 1;
        }
    }
    let _ = fmt::Error;
    acc
}

pub fn beta(value: i32) -> i32 {
    let mut total = value * 2;
    for idx in 0..4 {
        if idx % 2 == 0 {
            total += idx * 5 + value;
        } else {
            total -= idx + 2;
        }
    }
    total
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        git(&["init", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-m", "init"]);
        let head_sha = git(&["rev-parse", "HEAD"]);

        let alpha_start = base_src.find("pub fn alpha").unwrap() as i64;
        let beta_start = base_src.find("pub fn beta").unwrap() as i64;
        let alpha_end = beta_start.saturating_sub(2);
        let beta_end = base_src.len() as i64;

        let db_path = anchor.join(".devmap").join("devmap.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = Store::open(&db_path).unwrap();
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO generations (id, created_at, head_sha, analysis_json) VALUES (1, 1.0, ?1, '{}')",
                rusqlite::params![head_sha],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO paths (id, path) VALUES (1, 'src/shared.rs')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_payloads (payload_id, file_id, content_hash, language, parse_outcome_json, engine_json, extraction_json)
                 VALUES (1, 1, 1, 'rust', '\"Clean\"', '\"TreeSitter\"', '{}')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (row_id, file_id, payload_id, valid_from, valid_to)
                 VALUES (1, 1, 1, 1, NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payload_nodes (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported)
                 VALUES (1, 0, 'alpha', 'src/shared.rs::alpha', 'function', ?1, ?2, 1),
                        (1, 1, 'beta', 'src/shared.rs::beta', 'function', ?3, ?4, 1)",
                rusqlite::params![alpha_start, alpha_end, beta_start, beta_end],
            )
            .unwrap();
        }

        git(&["checkout", "-b", "branch-top"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("use std::fmt;", "use std::fmt;\nuse std::io;"),
        )
        .unwrap();
        git(&["commit", "-am", "top-level import"]);
        git(&["checkout", "main"]);

        let file_hash = IncrementalDigestEngine::hash_bytes(b"src/shared.rs");
        let alpha_hash = IncrementalDigestEngine::hash_bytes(b"src/shared.rs::alpha");
        let beta_hash = IncrementalDigestEngine::hash_bytes(b"src/shared.rs::beta");
        let mut writer = CsrGraphWriter::new(1);
        writer.add_node(CsrNodeRecord {
            node_id: 0,
            file_path_hash: file_hash,
            name_hash: alpha_hash,
            ..Default::default()
        });
        writer.add_node(CsrNodeRecord {
            node_id: 1,
            file_path_hash: file_hash,
            name_hash: beta_hash,
            ..Default::default()
        });
        let csr = CsrGraphReader::from_bytes(writer.build().unwrap()).unwrap();
        let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr);

        let col = collect_target_dirty_nodes(
            &anchor,
            &store,
            &lookup,
            "main",
            "branch-top",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            col.dirty.contains(0) && col.dirty.contains(1),
            "without parse feature, top-level edit must fail closed to file-wide marking: dirty={:?}",
            col.dirty
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_cross_file_caller_callee_branches_and_worktrees() {
        let root = temp_repo_dir("sem-caller-callee");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let callee_src = "\
pub fn helper() -> i32 {
    1
}

pub fn unrelated() -> i32 {
    99
}
";
        let caller_src = "\
use crate::callee::helper;

pub fn entry() -> i32 {
    helper() + 1
}
";
        fs::write(anchor.join("src/callee.rs"), callee_src).unwrap();
        fs::write(anchor.join("src/caller.rs"), caller_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/callee.rs", "src/caller.rs"]);

        // 1. Branch pair: branch-a edits helper(), branch-b edits entry()
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        fs::write(
            anchor.join("src/callee.rs"),
            callee_src.replace("1\n}", "10\n}"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit helper"]);

        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/caller.rs"),
            caller_src.replace("helper() + 1", "helper() + 2"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit entry"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let branch_report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();

        assert!(branch_report.csr_graph_available);
        assert_eq!(branch_report.direct_dirty_node_overlap, 0);
        assert!(
            branch_report.caller_callee_linked_nodes >= 1,
            "cross-file caller/callee edit must report 1-hop link: {branch_report:?}"
        );
        assert!(
            branch_report.caller_callee_links.iter().any(|l| {
                l.caller_symbol.ends_with("entry") && l.callee_symbol.ends_with("helper")
            }),
            "expected entry -> helper link, got: {branch_report:?}"
        );
        assert!(
            !branch_report.caller_callee_links.iter().any(|l| {
                l.caller_symbol.ends_with("unrelated") || l.callee_symbol.ends_with("unrelated")
            }),
            "unrelated symbol must not appear in diagnostics: {branch_report:?}"
        );

        // 2. Worktree pair: lane-a has uncommitted edit to helper(), lane-b to entry()
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");
        fs::write(
            lane_a.join("src/callee.rs"),
            callee_src.replace("1\n}", "100\n}"),
        )
        .unwrap();
        fs::write(
            lane_b.join("src/caller.rs"),
            caller_src.replace("helper() + 1", "helper() + 200"),
        )
        .unwrap();

        let wt_report = query_semantic_conflicts(
            &anchor,
            &store,
            lane_a.to_str().unwrap(),
            lane_b.to_str().unwrap(),
            None,
            16,
        )
        .unwrap();

        assert!(wt_report.csr_graph_available);
        assert!(
            wt_report.caller_callee_linked_nodes >= 1,
            "worktree-pair cross-file caller/callee edit must report 1-hop link: {wt_report:?}"
        );
        assert!(
            wt_report.caller_callee_links.iter().any(|l| {
                l.caller_symbol.ends_with("entry") && l.callee_symbol.ends_with("helper")
            }),
            "expected entry -> helper link for worktrees, got: {wt_report:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_lagging_branches_produce_zero_false_conflicts_from_main_commits() {
        let root = temp_repo_dir("sem-lagging-branches");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}

pub fn gamma() -> i32 {
    3
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let fork_sha = String::from_utf8(run_git_checked(&anchor, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_string();

        // Fork branch-a and branch-b before main advances.
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("    1\n", "    10\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha"]);

        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("    2\n", "    20\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit beta"]);

        // Advance main with an unrelated commit touching gamma(), then index main.
        run_git_ok(&anchor, &["checkout", "main"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("    3\n", "    300\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "main edits gamma"]);
        let main_sha = String::from_utf8(run_git_checked(&anchor, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(fork_sha, main_sha);
        index_tree(&anchor, &["src/shared.rs"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();

        assert_eq!(report.status, "clean", "unexpected conflicts: {report:?}");
        assert!(report.verified);
        assert_eq!(report.has_conflicts, Some(false));
        assert_eq!(report.direct_dirty_node_overlap, 0);
        assert_eq!(report.caller_callee_linked_nodes, 0);
        assert_eq!(report.merge_base_a.as_deref(), Some(fork_sha.as_str()));
        assert_eq!(report.merge_base_b.as_deref(), Some(fork_sha.as_str()));
        assert_eq!(report.base_head_sha.as_deref(), Some(main_sha.as_str()));

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_lagging_worktrees_diff_against_merge_base() {
        let root = temp_repo_dir("sem-lagging-worktrees");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}

pub fn gamma() -> i32 {
    3
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let fork_sha = String::from_utf8(run_git_checked(&anchor, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_string();

        // Create lagging worktrees before main advances.
        let lane_a = add_lane(&anchor, &root, "lane-a");
        let lane_b = add_lane(&anchor, &root, "lane-b");

        // Advance main with an unrelated commit touching gamma(), then index main.
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("    3\n", "    300\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "main edits gamma"]);
        index_tree(&anchor, &["src/shared.rs"]);

        // Disjoint uncommitted edits in each lagging worktree.
        fs::write(
            lane_a.join("src/shared.rs"),
            base_src.replace("    1\n", "    11\n"),
        )
        .unwrap();
        fs::write(
            lane_b.join("src/shared.rs"),
            base_src.replace("    2\n", "    22\n"),
        )
        .unwrap();

        let store = Store::open(store_path(&anchor)).unwrap();
        let report = query_semantic_conflicts(
            &anchor,
            &store,
            lane_a.to_str().unwrap(),
            lane_b.to_str().unwrap(),
            Some("main"),
            16,
        )
        .unwrap();

        assert_eq!(report.status, "clean", "unexpected conflicts: {report:?}");
        assert!(report.verified);
        assert_eq!(report.has_conflicts, Some(false));
        assert_eq!(report.direct_dirty_node_overlap, 0);
        assert_eq!(report.caller_callee_linked_nodes, 0);
        assert_eq!(report.merge_base_a.as_deref(), Some(fork_sha.as_str()));
        assert_eq!(report.merge_base_b.as_deref(), Some(fork_sha.as_str()));

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_detects_add_add_new_file_caller_and_new_call_edge() {
        let root = temp_repo_dir("sem-overlay-deltas");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let callee_src = "\
pub fn helper() -> i32 {
    1
}
";
        let other_src = "\
use crate::callee::helper;

pub fn pre_existing_caller() -> i32 {
    helper() + 1
}

pub fn existing_independent() -> i32 {
    2
}
";
        fs::write(anchor.join("src/callee.rs"), callee_src).unwrap();
        fs::write(anchor.join("src/other.rs"), other_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        index_tree(&anchor, &["src/callee.rs", "src/other.rs"]);

        // 1. Concurrent add/add on the same new file path.
        run_git_ok(&anchor, &["checkout", "-b", "add-a"]);
        fs::write(
            anchor.join("src/new_shared.rs"),
            "pub fn from_a() -> i32 { 1 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["add", "src/new_shared.rs"]);
        run_git_ok(&anchor, &["commit", "-m", "add new_shared in a"]);

        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "add-b"]);
        fs::write(
            anchor.join("src/new_shared.rs"),
            "pub fn from_b() -> i32 { 2 }\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["add", "src/new_shared.rs"]);
        run_git_ok(&anchor, &["commit", "-m", "add new_shared in b"]);

        // 2. Branch modifying helper() vs branch adding a brand-new file calling helper().
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "edit-helper"]);
        fs::write(
            anchor.join("src/callee.rs"),
            callee_src.replace("    1\n", "    42\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "modify helper"]);

        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "new-file-caller"]);
        fs::write(
            anchor.join("src/new_caller.rs"),
            "use crate::callee::helper;\npub fn run_new() -> i32 {\n    helper() + 5\n}\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["add", "src/new_caller.rs"]);
        run_git_ok(&anchor, &["commit", "-m", "add new_caller calling helper"]);

        // 3. Branch adding a new call to helper() inside existing_independent() in src/other.rs.
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "new-edge-existing-file"]);
        fs::write(
            anchor.join("src/other.rs"),
            other_src.replace("    2\n", "    helper() + 2\n"),
        )
        .unwrap();
        run_git_ok(
            &anchor,
            &[
                "commit",
                "-am",
                "add call to helper in existing_independent",
            ],
        );

        // 4. Branch editing existing_independent() WITHOUT adding a call to helper().
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "safe-edit-existing-file"]);
        fs::write(
            anchor.join("src/other.rs"),
            other_src.replace("    2\n", "    200\n"),
        )
        .unwrap();
        run_git_ok(
            &anchor,
            &["commit", "-am", "edit existing_independent safely"],
        );
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();

        // Check 1: add/add collision.
        let add_add =
            query_semantic_conflicts(&anchor, &store, "add-a", "add-b", Some("main"), 16).unwrap();
        assert_eq!(add_add.status, "conflicts", "{add_add:?}");
        assert!(add_add.verified);
        assert_eq!(add_add.has_conflicts, Some(true));
        assert!(
            add_add
                .direct_symbols
                .iter()
                .any(|s| s.file_path == "src/new_shared.rs"),
            "expected add/add collision for src/new_shared.rs: {add_add:?}"
        );

        // Check 2: new file calling modified helper().
        let new_file_call = query_semantic_conflicts(
            &anchor,
            &store,
            "edit-helper",
            "new-file-caller",
            Some("main"),
            16,
        )
        .unwrap();
        assert_eq!(new_file_call.status, "conflicts", "{new_file_call:?}");
        assert!(new_file_call.verified);
        assert_eq!(new_file_call.has_conflicts, Some(true));
        assert!(
            new_file_call.caller_callee_links.iter().any(|l| {
                l.caller_file == "src/new_caller.rs"
                    && l.caller_symbol.ends_with("run_new")
                    && l.callee_symbol.ends_with("helper")
            }),
            "expected run_new -> helper link: {new_file_call:?}"
        );

        // Check 3: newly added call edge inside existing file.
        let new_edge = query_semantic_conflicts(
            &anchor,
            &store,
            "edit-helper",
            "new-edge-existing-file",
            Some("main"),
            16,
        )
        .unwrap();
        assert_eq!(new_edge.status, "conflicts", "{new_edge:?}");
        assert!(new_edge.verified);
        assert_eq!(new_edge.has_conflicts, Some(true));
        assert!(
            new_edge.caller_callee_links.iter().any(|l| {
                l.caller_file == "src/other.rs"
                    && l.caller_symbol.ends_with("existing_independent")
                    && l.callee_symbol.ends_with("helper")
            }),
            "expected existing_independent -> helper link: {new_edge:?}"
        );

        // Check 4: editing existing_independent() without calling helper() must not false-positive
        // on the untouched pre_existing_caller() in the same file.
        let safe_edit = query_semantic_conflicts(
            &anchor,
            &store,
            "edit-helper",
            "safe-edit-existing-file",
            Some("main"),
            16,
        )
        .unwrap();
        assert_eq!(
            safe_edit.status, "clean",
            "untouched pre_existing_caller must not cause a false conflict: {safe_edit:?}"
        );
        assert_eq!(safe_edit.has_conflicts, Some(false));

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_degraded_on_missing_csr_and_unresolved_base_ref() {
        let root = temp_repo_dir("sem-degraded");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(anchor.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);

        // 1. Store without CSR sidecar -> degraded, verified=false, has_conflicts=None.
        let db = store_path(&anchor);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = Store::open(&db).unwrap();
        let missing_csr =
            query_semantic_conflicts(&anchor, &store, "main", "HEAD", Some("main"), 16).unwrap();
        assert_eq!(missing_csr.status, "degraded");
        assert!(!missing_csr.verified);
        assert_eq!(missing_csr.has_conflicts, None);
        assert!(!missing_csr.csr_graph_available);
        assert!(missing_csr.degraded_reason.is_some());
        drop(store);

        // 2. Store with CSR sidecar, but unresolved base_ref -> degraded, verified=false, has_conflicts=None.
        index_tree(&anchor, &["src/lib.rs"]);
        let store = Store::open(&db).unwrap();
        let bad_base = query_semantic_conflicts(
            &anchor,
            &store,
            "main",
            "HEAD",
            Some("refs/heads/nonexistent-base-ref"),
            16,
        )
        .unwrap();
        assert_eq!(bad_base.status, "degraded");
        assert!(!bad_base.verified);
        assert_eq!(bad_base.has_conflicts, None);
        assert!(bad_base.degraded_reason.is_some());

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_index_health_unbuilt_degraded_and_head_drift() {
        use crate::model::IndexState;

        let root = temp_repo_dir("sem-health-states");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        fs::write(anchor.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);

        // 1. Unbuilt store -> IndexState::Unbuilt, recovery_action, verified == false.
        let db = store_path(&anchor);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let unbuilt_store = Store::open(&db).unwrap();
        let unbuilt =
            query_semantic_conflicts(&anchor, &unbuilt_store, "main", "HEAD", None, 16).unwrap();
        assert_eq!(unbuilt.index_state, IndexState::Unbuilt);
        assert!(!unbuilt.verified);
        assert!(
            unbuilt
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "unbuilt store must attach recovery_action: {unbuilt:?}"
        );
        drop(unbuilt_store);

        // Build index at initial commit.
        index_tree(&anchor, &["src/lib.rs"]);

        // 2. HEAD advances past the indexed commit with base_ref omitted ->
        //    IndexState::Stale, verified == false, recovery_action.
        run_git_ok(&anchor, &["commit", "--allow-empty", "-m", "advance head"]);
        let stale_store = Store::open(&db).unwrap();
        let stale =
            query_semantic_conflicts(&anchor, &stale_store, "main", "HEAD", None, 16).unwrap();
        assert_eq!(
            stale.index_state,
            IndexState::Stale,
            "HEAD drift with omitted base_ref must stamp IndexState::Stale: {stale:?}"
        );
        assert!(!stale.verified);
        assert!(
            stale
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "stale HEAD drift must attach recovery_action: {stale:?}"
        );
        drop(stale_store);

        // 3. Built store with missing/unreadable CSR sidecar ->
        //    IndexState::Degraded, verified == false, recovery_action.
        let degraded_store = Store::open_read_only(&db).unwrap();
        let _ = fs::remove_file(Store::csr_sidecar_path(&db));
        let raw = rusqlite::Connection::open(&db).unwrap();
        raw.execute("DELETE FROM generation_edge_snapshots", [])
            .unwrap();
        raw.execute("DROP VIEW generation_edges", []).unwrap();
        drop(raw);
        let degraded =
            query_semantic_conflicts(&anchor, &degraded_store, "main", "HEAD", Some("main"), 16)
                .unwrap();
        assert_eq!(
            degraded.index_state,
            IndexState::Degraded,
            "built store with missing CSR sidecar must stamp IndexState::Degraded: {degraded:?}"
        );
        assert!(!degraded.verified);
        assert!(
            degraded
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "degraded CSR sidecar must attach recovery_action: {degraded:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn semantic_conflicts_degrades_when_store_indexed_at_different_commit() {
        let root = temp_repo_dir("sem-base-sha-mismatch");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    let x = 1;
    x + 1
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        fs::write(anchor.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "base"]);
        let base_sha = git_head(&anchor);

        // PR branch A prepends a large block, shifting symbol byte offsets relative to base.
        run_git_ok(&anchor, &["checkout", "-b", "pr-a"]);
        let head_src = format!(
            "pub fn spacer() -> i32 {{\n    let a = 100;\n    let b = 200;\n    a + b\n}}\n\n{}",
            base_src.replace("let x = 1;", "let x = 10;")
        );
        fs::write(anchor.join("src/shared.rs"), head_src).unwrap();
        run_git_ok(
            &anchor,
            &["commit", "-am", "pr-a shifts offsets and edits alpha"],
        );
        let head_sha = git_head(&anchor);

        // Sibling PR branch B edits alpha() from base.
        run_git_ok(&anchor, &["checkout", &base_sha]);
        run_git_ok(&anchor, &["checkout", "-b", "pr-b"]);
        fs::write(
            anchor.join("src/shared.rs"),
            base_src.replace("let x = 1;", "let x = 99;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "pr-b edits alpha"]);

        // Index the store at PR-A's head commit (mismatched vs base_sha).
        run_git_ok(&anchor, &["checkout", &head_sha]);
        index_tree(&anchor, &["src/shared.rs"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let report =
            query_semantic_conflicts(&anchor, &store, "pr-a", "pr-b", Some(&base_sha), 16).unwrap();

        assert_eq!(
            report.status, "degraded",
            "expected degraded report: {report:?}"
        );
        assert!(
            !report.verified,
            "mismatched store must never report verified"
        );
        assert_eq!(report.has_conflicts, None);
        assert_eq!(report.base_head_sha.as_deref(), Some(base_sha.as_str()));
        assert_eq!(
            report.index_state,
            crate::model::IndexState::Stale,
            "a built store indexed at another commit must stamp IndexState::Stale: {report:?}"
        );
        assert!(
            report
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "a base-SHA mismatch must attach recovery_action: {report:?}"
        );
        let reason = report
            .degraded_reason
            .as_deref()
            .expect("degraded_reason must be set");
        assert!(
            reason.contains(&head_sha) && reason.contains(&base_sha),
            "degraded_reason must name both indexed head ({head_sha}) and base ({base_sha}): {reason}"
        );

        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn graph_core_for_stacked_merges_route_additions_edits_tombstones_and_honors_cancel() {
        let (root, _anchor, lane) = lane_over(
            "graph-core-stacked",
            &[
                (
                    "base_api.py",
                    "from flask import Flask\napp = Flask(__name__)\n\n@app.get('/base')\ndef get_base():\n    return {'ok': True}\n",
                ),
                (
                    "removed_api.py",
                    "from flask import Flask\napp = Flask(__name__)\n\n@app.get('/gone')\ndef get_gone():\n    return {'gone': True}\n",
                ),
            ],
        );

        // Edit base_api.py, add delta_api.py, and delete removed_api.py in the lane.
        fs::write(
            lane.join("base_api.py"),
            "from flask import Flask\napp = Flask(__name__)\n\n@app.get('/base-v2')\ndef get_base_v2():\n    return {'v': 2}\n",
        )
        .unwrap();
        fs::write(
            lane.join("delta_api.py"),
            "from flask import Flask\napp = Flask(__name__)\n\n@app.post('/delta')\ndef post_delta():\n    return {'delta': True}\n",
        )
        .unwrap();
        fs::remove_file(lane.join("removed_api.py")).unwrap();
        fs::write(
            lane.join("client.ts"),
            "export async function run() {\n  await fetch('/delta', { method: 'POST' });\n}\n",
        )
        .unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let graph = crate::graph_core_for_stacked(&stacked).unwrap();
        let mapped = crate::api_routes::route_map(
            stacked.worktree_root(),
            &graph,
            &crate::api_routes::ScanBudget::default(),
        );
        let paths: Vec<&str> = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["path"].as_str())
            .collect();
        assert!(
            paths.contains(&"/base-v2"),
            "edited route missing: {mapped}"
        );
        assert!(paths.contains(&"/delta"), "added route missing: {mapped}");
        assert!(
            !paths.contains(&"/base"),
            "replaced base route should not remain: {mapped}"
        );
        assert!(
            !paths.contains(&"/gone"),
            "tombstoned route should not remain: {mapped}"
        );

        let delta_route = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == "/delta")
            .unwrap();
        assert_eq!(
            delta_route["consumers"].as_array().map(Vec::len),
            Some(1),
            "worktree client scan should find fetch('/delta'): {delta_route}"
        );

        // Pre-tripped Cancel must fail with QueryCancelled.
        let cancel = crate::Cancel::new();
        cancel.cancel();
        let err = crate::graph_core_for_stacked_cancellable(&stacked, &cancel)
            .expect_err("cancelled stacked graph core must fail");
        assert!(
            err.downcast_ref::<crate::QueryCancelled>().is_some(),
            "expected QueryCancelled, got: {err:#}"
        );

        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn cypher_run_from_stacked_merges_edits_additions_tombstones_and_honors_cancel() {
        let (root, _anchor, lane) = lane_over(
            "cypher-stacked-overlay",
            &[
                (
                    "alpha.py",
                    "def keep_base():\n    return 1\n\ndef old_caller():\n    return gone_helper()\n",
                ),
                (
                    "removed.py",
                    "def gone_helper():\n    return 42\n",
                ),
            ],
        );

        // Modify alpha.py (replace old_caller with updated_caller calling fresh_target),
        // add delta_mod.py (defining fresh_target and a Flask route), and delete removed.py.
        fs::write(
            lane.join("alpha.py"),
            "from delta_mod import fresh_target\n\ndef keep_base():\n    return 1\n\ndef updated_caller():\n    return fresh_target()\n",
        )
        .unwrap();
        fs::write(
            lane.join("delta_mod.py"),
            "from flask import Flask\napp = Flask(__name__)\n\ndef fresh_target():\n    return 7\n\n@app.get('/delta-route')\ndef handle_delta():\n    return fresh_target()\n",
        )
        .unwrap();
        fs::remove_file(lane.join("removed.py")).unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        let cancel = crate::Cancel::new();
        let node_res =
            crate::cypher::run_from_stacked(&stacked, "MATCH (a) RETURN a LIMIT 200", 200, &cancel)
                .unwrap();
        assert_eq!(node_res["ok"], serde_json::json!(true), "{node_res}");
        let names: Vec<&str> = node_res["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["a_name"].as_str())
            .collect();
        assert!(
            names.contains(&"keep_base"),
            "untouched symbol missing: {names:?}"
        );
        assert!(
            names.contains(&"updated_caller"),
            "modified symbol missing: {names:?}"
        );
        assert!(
            names.contains(&"fresh_target"),
            "added symbol missing: {names:?}"
        );
        assert!(
            names.contains(&"GET /delta-route"),
            "added route missing: {names:?}"
        );
        assert!(
            !names.contains(&"old_caller"),
            "replaced base symbol should be excluded: {names:?}"
        );
        assert!(
            !names.contains(&"gone_helper"),
            "deleted file symbol should be excluded: {names:?}"
        );

        let edge_res = crate::cypher::run_from_stacked(
            &stacked,
            "MATCH (a)-[r:calls]->(b) RETURN a, b LIMIT 200",
            200,
            &cancel,
        )
        .unwrap();
        assert_eq!(edge_res["ok"], serde_json::json!(true), "{edge_res}");
        let call_pairs: Vec<(&str, &str)> = edge_res["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| Some((r["a_name"].as_str()?, r["b_name"].as_str()?)))
            .collect();
        assert!(
            call_pairs.contains(&("updated_caller", "fresh_target")),
            "delta call edge missing: {call_pairs:?}"
        );
        assert!(
            !call_pairs
                .iter()
                .any(|(a, b)| *a == "old_caller" || *b == "gone_helper"),
            "deleted/replaced call edge should not remain: {call_pairs:?}"
        );

        // Pre-tripped Cancel must fail with QueryCancelled.
        let tripped = crate::Cancel::new();
        tripped.cancel();
        let err =
            crate::cypher::run_from_stacked(&stacked, "MATCH (a) RETURN a LIMIT 50", 50, &tripped)
                .expect_err("cancelled stacked cypher query must fail");
        assert!(
            err.downcast_ref::<crate::QueryCancelled>().is_some(),
            "expected QueryCancelled, got: {err:#}"
        );

        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn cypher_run_from_stacked_matches_standalone_run_from_store_byte_identically() {
        let (root, _anchor, lane) = lane_over(
            "cypher-stacked-parity",
            &[
                ("a_untouched.py", "def stable_fn():\n    return 10\n"),
                ("b_modified.py", "def before_edit():\n    return 1\n"),
                ("c_deleted.py", "def doomed_fn():\n    return 0\n"),
            ],
        );

        // Apply edits, additions, and deletion to the stacked lane.
        fs::write(
            lane.join("b_modified.py"),
            "from d_added import added_callee\n\ndef after_edit():\n    return added_callee()\n",
        )
        .unwrap();
        fs::write(
            lane.join("d_added.py"),
            "from flask import Flask\napp = Flask(__name__)\n\ndef added_callee():\n    return 99\n\n@app.post('/items')\ndef create_item():\n    return added_callee()\n",
        )
        .unwrap();
        fs::remove_file(lane.join("c_deleted.py")).unwrap();

        let mut stacked = StackedStore::open(&lane).unwrap();
        stacked.sync_worktree().unwrap();

        // Build a fresh standalone store over the exact same final file tree.
        let standalone_root = root.join("standalone");
        fs::create_dir_all(&standalone_root).unwrap();
        for name in ["a_untouched.py", "b_modified.py", "d_added.py"] {
            fs::copy(lane.join(name), standalone_root.join(name)).unwrap();
        }
        let standalone_db = standalone_root.join(".devmap/devmap.sqlite");
        fs::create_dir_all(standalone_db.parent().unwrap()).unwrap();
        let standalone_store = Store::open(&standalone_db).unwrap();
        let extractions = devmap_extract::extract_tree(&standalone_root).unwrap();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        standalone_store
            .save_generation_with_opts(
                &extractions,
                &resolution,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(standalone_root.display().to_string()),
                    ..Default::default()
                },
            )
            .unwrap();

        let cancel = crate::Cancel::new();
        for query in [
            "MATCH (a) RETURN a LIMIT 200",
            "MATCH (a)-[r:calls]->(b) RETURN a, b LIMIT 200",
            "MATCH (a)-[r:handles_route]->(b) RETURN a, b LIMIT 200",
        ] {
            let stacked_out =
                crate::cypher::run_from_stacked(&stacked, query, 200, &cancel).unwrap();
            let standalone_out =
                crate::cypher::run_from_store(&standalone_store, query, 200, &cancel).unwrap();
            assert_eq!(
                serde_json::to_string(&stacked_out["rows"]).unwrap(),
                serde_json::to_string(&standalone_out["rows"]).unwrap(),
                "rows mismatch for query `{query}`"
            );
            assert_eq!(
                stacked_out["shown"], standalone_out["shown"],
                "shown mismatch for query `{query}`"
            );
            assert_eq!(
                stacked_out["total"], standalone_out["total"],
                "total mismatch for query `{query}`"
            );
        }

        drop(standalone_store);
        drop(stacked);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn collect_target_dirty_nodes_outside_span_ast_diff_avoids_spurious_dirty_and_fails_closed_on_syntax_error(
    ) {
        let root = temp_repo_dir("dirty-outside-span-ast");
        fs::create_dir_all(root.join("src")).unwrap();
        let base_src = "\
use std::fmt;

pub fn alpha(x: i32) -> i32 {
    let a = x + 1;
    let b = a * 2;
    if b > 10 {
        b - 3
    } else {
        b + 3
    }
}

pub fn beta(y: i32) -> i32 {
    y + 1
}
";
        fs::write(root.join("src/lib.rs"), base_src).unwrap();

        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };

        git(&["init", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-m", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);

        let db_path = root.join(".devmap").join("devmap.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = Store::open(&db_path).unwrap();
        let ext = devmap_extract::extract_file("src/lib.rs", base_src);
        let exts = vec![ext];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).unwrap();
        let analysis = devmap_analyze::analyze(&exts, &res);
        store
            .save_generation_with_metadata(
                &exts,
                &res,
                &analysis,
                devmap_store::GenerationWriteOpts::default(),
                &base_sha,
            )
            .unwrap();
        let _ = store.write_latest_csr_sidecar().unwrap();
        let csr = store.open_latest_csr_sidecar().unwrap().unwrap();
        let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr);

        // Branch 1: adds a top-level import and a new sibling function without touching alpha or beta.
        git(&["checkout", "-b", "add-import-and-sibling"]);
        let branch1_src = format!(
            "use std::collections::HashMap;\n{base_src}\npub fn gamma(z: i32) -> i32 {{\n    z * 3\n}}\n"
        );
        fs::write(root.join("src/lib.rs"), &branch1_src).unwrap();
        git(&["commit", "-am", "add import and gamma"]);

        // Branch 2: adds a different top-level import and a different new sibling function.
        git(&["checkout", &base_sha]);
        git(&["checkout", "-b", "add-other-sibling"]);
        let branch2_src = format!(
            "use std::collections::BTreeSet;\n{base_src}\npub fn delta_fn(w: i32) -> i32 {{\n    w * 4\n}}\n"
        );
        fs::write(root.join("src/lib.rs"), &branch2_src).unwrap();
        git(&["commit", "-am", "add import and delta_fn"]);

        // Branch 3: adds a top-level import AND introduces a syntax error -> must fail closed.
        git(&["checkout", &base_sha]);
        git(&["checkout", "-b", "syntax-error"]);
        let broken_src = format!("use std::io;\n{base_src}\npub fn broken( {{ {{{{\n");
        fs::write(root.join("src/lib.rs"), &broken_src).unwrap();
        git(&["commit", "-am", "broken syntax"]);

        // Branch 4: removes an existing top-level import -> must fail closed.
        git(&["checkout", &base_sha]);
        git(&["checkout", "-b", "remove-import"]);
        let removed_import_src = base_src.replace("use std::fmt;\n", "");
        fs::write(root.join("src/lib.rs"), &removed_import_src).unwrap();
        git(&["commit", "-am", "remove import"]);

        git(&["checkout", "main"]);

        let col1 = collect_target_dirty_nodes(
            &root,
            &store,
            &lookup,
            &base_sha,
            "add-import-and-sibling",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            col1.dirty.is_empty(),
            "adding import + new sibling fn must not mark untouched CSR symbols dirty: {:?}",
            col1.node_symbols
        );
        assert!(col1.declaration_changed.is_empty());

        let col2 = collect_target_dirty_nodes(
            &root,
            &store,
            &lookup,
            &base_sha,
            "add-other-sibling",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            col2.dirty.is_empty(),
            "second branch adding import + new sibling fn must not mark untouched CSR symbols dirty: {:?}",
            col2.node_symbols
        );

        let col_broken = collect_target_dirty_nodes(
            &root,
            &store,
            &lookup,
            &base_sha,
            "syntax-error",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            !col_broken.dirty.is_empty(),
            "syntax error with outside-span hunk must fail closed to file-wide dirty marking"
        );
        assert_eq!(
            col_broken.declaration_changed, col_broken.dirty,
            "fail-closed file-wide fallback must mark all dirty nodes in declaration_changed"
        );

        let col_removed_import = collect_target_dirty_nodes(
            &root,
            &store,
            &lookup,
            &base_sha,
            "remove-import",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            !col_removed_import.dirty.is_empty(),
            "removing a file-scope import must fail closed to file-wide dirty marking"
        );
        assert_eq!(
            col_removed_import.declaration_changed, col_removed_import.dirty,
            "removed-import fallback must mark all dirty nodes in declaration_changed"
        );

        drop(csr);
        drop(store);
        let _ = remove_readonly_tree(&root);
    }

    #[cfg(not(feature = "parse"))]
    #[test]
    fn collect_target_dirty_nodes_without_parse_feature_fails_closed_on_outside_span_hunk() {
        use devmap_store::{
            CsrGraphReader, CsrGraphWriter, CsrNodeRecord, IncrementalDigestEngine,
        };
        use std::process::Command;

        let root = std::env::temp_dir().join(format!(
            "devmap-stacked-noparse-outside-span-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        let base_src = "use std::fmt;\n\npub fn alpha() -> i32 {\n    1\n}\n";
        fs::write(root.join("src/lib.rs"), base_src).unwrap();

        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };

        git(&["init", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-m", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);

        git(&["checkout", "-b", "add-import"]);
        fs::write(root.join("src/lib.rs"), format!("use std::io;\n{base_src}")).unwrap();
        git(&["commit", "-am", "add import"]);
        git(&["checkout", "main"]);

        let db_path = root.join(".devmap").join("devmap.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = Store::open(&db_path).unwrap();
        let alpha_start = base_src.find("pub fn alpha").unwrap() as i64;
        let alpha_end = base_src.len() as i64;
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO generations (id, created_at, head_sha, analysis_json) VALUES (1, 1.0, ?1, '{}')",
                rusqlite::params![&base_sha],
            )
            .unwrap();
            conn.execute("INSERT INTO paths (id, path) VALUES (1, 'src/lib.rs')", [])
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads (payload_id, file_id, content_hash, language, parse_outcome_json, engine_json, extraction_json)
                 VALUES (1, 1, 0, 'rust', '\"Clean\"', '{\"TreeSitter\":{\"grammar\":\"rust\",\"grammar_version\":\"0\"}}', '{}')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (row_id, file_id, payload_id, valid_from, valid_to)
                 VALUES (1, 1, 1, 1, NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payload_nodes (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported)
                 VALUES (1, 0, 'alpha', 'src/lib.rs::alpha', 'Function', ?1, ?2, 1)",
                rusqlite::params![alpha_start, alpha_end],
            )
            .unwrap();
        }
        assert_eq!(
            store
                .latest_symbols_for_file("src/lib.rs")
                .unwrap()
                .map(|p| p.rows.len()),
            Some(1),
            "test fixture must expose indexed symbol rows"
        );

        let mut writer = CsrGraphWriter::new(1);
        writer.add_node(CsrNodeRecord {
            node_id: 0,
            file_path_hash: IncrementalDigestEngine::hash_bytes(b"src/lib.rs"),
            name_hash: IncrementalDigestEngine::hash_bytes(b"src/lib.rs::alpha"),
            ..Default::default()
        });
        let csr = CsrGraphReader::from_bytes(writer.build().unwrap()).unwrap();
        let lookup = crate::overlay::CsrDigestLookup::from_reader(&csr);

        let col = collect_target_dirty_nodes(
            &root,
            &store,
            &lookup,
            &base_sha,
            "add-import",
            &crate::cancel::Cancel::new(),
        )
        .unwrap();
        assert!(
            col.dirty.contains(0),
            "--no-default-features must fail closed to file-wide dirty marking on outside-span hunks"
        );
        assert_eq!(
            col.declaration_changed, col.dirty,
            "--no-default-features must mark all dirty nodes in declaration_changed"
        );

        drop(csr);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    /// A caller that stops waiting stops the per-file git loop: the query
    /// returns `QueryCancelled` at the check that saw the cancel, instead of
    /// starting git for every remaining changed file. The merge-queue planner
    /// runs the same collection and stops the same way, rather than reporting
    /// the abandoned plan as a degraded one.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn semantic_conflicts_stop_collecting_when_the_caller_cancels() {
        let root = temp_repo_dir("sem-cancel");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let rels: Vec<String> = (0..20).map(|i| format!("src/f{i:02}.rs")).collect();
        for (i, rel) in rels.iter().enumerate() {
            fs::write(
                anchor.join(rel),
                format!("pub fn f{i:02}() -> i32 {{\n    {i}\n}}\n"),
            )
            .unwrap();
        }
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "init"]);
        let rel_refs: Vec<&str> = rels.iter().map(String::as_str).collect();
        index_tree(&anchor, &rel_refs);

        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        for (i, rel) in rels.iter().enumerate() {
            fs::write(
                anchor.join(rel),
                format!("pub fn f{i:02}() -> i32 {{\n    {}\n}}\n", i + 100),
            )
            .unwrap();
        }
        run_git_ok(&anchor, &["commit", "-am", "edit all"]);
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/f00.rs"),
            "pub fn f00() -> i32 {\n    7\n}\n",
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit f00"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        let store = Store::open(store_path(&anchor)).unwrap();

        // Uncancelled, the whole of branch-a costs far more consultations than
        // the cancelled run is allowed: the premise that the loop is long.
        let (free, free_checks) = counting_cancel(None);
        let report = crate::StoreQueryEngine::new(&store)
            .with_cancel(free)
            .semantic_conflicts(&anchor, "branch-a", "branch-b", Some("main"), 16)
            .unwrap();
        assert!(report.direct_dirty_node_overlap >= 1, "{report:?}");
        let full = free_checks.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            full >= 2 * rels.len(),
            "expected two checks per changed file, saw {full}"
        );

        let (cancel, checks) = counting_cancel(Some(7));
        let err = crate::StoreQueryEngine::new(&store)
            .with_cancel(cancel)
            .semantic_conflicts(&anchor, "branch-a", "branch-b", Some("main"), 16)
            .expect_err("a cancelled conflict query must fail");
        assert!(
            err.downcast_ref::<crate::cancel::QueryCancelled>()
                .is_some(),
            "expected QueryCancelled, got: {err:#}"
        );
        assert_eq!(
            checks.load(std::sync::atomic::Ordering::SeqCst),
            7,
            "the loop must stop at the check that saw the cancel"
        );

        let (cancel, checks) = counting_cancel(Some(7));
        let targets = ["branch-a".to_string(), "branch-b".to_string()];
        let opts = crate::merge_queue::MergeQueuePlanOptions {
            base_ref: Some("main".to_string()),
            include_merge_tree: false,
            ..Default::default()
        };
        let err = crate::StoreQueryEngine::new(&store)
            .with_cancel(cancel)
            .merge_queue_plan(&anchor, &targets, &opts)
            .expect_err("a cancelled plan is not a degraded plan");
        assert!(
            err.downcast_ref::<crate::cancel::QueryCancelled>()
                .is_some(),
            "expected QueryCancelled, got: {err:#}"
        );
        assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 7);

        let _ = remove_readonly_tree(&root);
    }

    /// Both lanes edit `alpha` on a merge base older than the index, and the
    /// indexed commit no longer declares `alpha` in that file: it renamed the
    /// function in one file and moved it to another file in the second. The
    /// merge-base text places `alpha`, but no stored row carries that name, so
    /// the hunks have nothing to land on. The file is marked whole rather than
    /// the two lanes being reported clean.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn semantic_conflicts_base_symbol_gone_from_the_index_marks_the_file_whole() {
        let root = temp_repo_dir("sem-stale-base-renamed");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let old_src = "\
pub fn alpha() -> i32 {
    let a = 1;
    let b = 2;
    a + b
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        let moved_tail = "\
pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        let moved_alpha = "\
pub fn alpha() -> i32 {
    let a = 1;
    let b = 2;
    a + b
}
";
        fs::write(anchor.join("src/renamed.rs"), old_src).unwrap();
        fs::write(anchor.join("src/moved.rs"), old_src).unwrap();
        // A control: nothing is renamed here, and the lanes edit different
        // functions, so the file must stay precise.
        fs::write(anchor.join("src/steady.rs"), old_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "c1"]);
        let c1 = git_head(&anchor);

        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        for rel in ["src/renamed.rs", "src/moved.rs", "src/steady.rs"] {
            fs::write(
                anchor.join(rel),
                old_src.replace("let a = 1;", "let a = 10;"),
            )
            .unwrap();
        }
        run_git_ok(&anchor, &["commit", "-am", "edit alpha a"]);
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        for rel in ["src/renamed.rs", "src/moved.rs"] {
            fs::write(
                anchor.join(rel),
                old_src.replace("let b = 2;", "let b = 20;"),
            )
            .unwrap();
        }
        fs::write(
            anchor.join("src/steady.rs"),
            old_src.replace("let y = 2;", "let y = 20;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha b"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        // C2: `alpha` is renamed in renamed.rs and moved out of moved.rs. A
        // leading comment makes steady.rs other bytes than the fork point's.
        fs::write(
            anchor.join("src/renamed.rs"),
            old_src.replace("fn alpha", "fn alpha_renamed"),
        )
        .unwrap();
        fs::write(anchor.join("src/moved.rs"), moved_tail).unwrap();
        fs::write(anchor.join("src/moved_to.rs"), moved_alpha).unwrap();
        fs::write(
            anchor.join("src/steady.rs"),
            format!("// reviewed\n{old_src}"),
        )
        .unwrap();
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "c2"]);
        index_tree(
            &anchor,
            &[
                "src/moved.rs",
                "src/moved_to.rs",
                "src/renamed.rs",
                "src/steady.rs",
            ],
        );

        let store = Store::open(store_path(&anchor)).unwrap();
        let report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();

        assert!(report.csr_graph_available);
        assert_eq!(
            report.merge_base_a.as_deref(),
            Some(c1.as_str()),
            "premise: the lanes' merge base is older than the indexed commit: {report:?}"
        );
        let direct_in = |file: &str| -> BTreeSet<&str> {
            report
                .direct_symbols
                .iter()
                .filter(|s| s.file_path == file)
                .map(|s| {
                    s.qualified_name
                        .rsplit("::")
                        .next()
                        .unwrap_or(&s.qualified_name)
                })
                .collect()
        };
        let renamed = direct_in("src/renamed.rs");
        assert!(
            renamed.contains("alpha_renamed"),
            "both lanes edit the function the index knows as alpha_renamed: {report:?}"
        );
        assert!(
            !direct_in("src/moved.rs").is_empty(),
            "both lanes edit a function the index moved out of moved.rs: {report:?}"
        );
        assert_eq!(
            direct_in("src/steady.rs"),
            BTreeSet::new(),
            "disjoint edits in a file whose symbols all kept their names stay disjoint: {report:?}"
        );

        let _ = remove_readonly_tree(&root);
    }

    /// Both lanes branched from a commit older than the indexed one, and the
    /// indexed commit inserted `gamma` above `alpha`. The stored spans are
    /// byte offsets into the indexed text, so on the lanes' merge-base text
    /// they landed the `alpha` hunks on `gamma`. The symbols are placed by the
    /// merge-base text's own extraction instead; where that text does not
    /// parse, the file is marked whole.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn semantic_conflicts_base_older_than_the_index_does_not_misplace_hunks() {
        let root = temp_repo_dir("sem-stale-base");
        let anchor = root.join("anchor");
        fs::create_dir_all(anchor.join("src")).unwrap();
        let old_src = "\
pub fn alpha() -> i32 {
    let a = 1;
    let b = 2;
    a + b
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        // Does not parse at the fork point: an unclosed brace after `second`.
        let broken_src = "\
pub fn first() -> i32 {
    let p = 1;
    p
}

pub fn second() -> i32 {
    let q = 2;
    q
}

pub fn third() -> i32 {
";
        fs::write(anchor.join("src/shared.rs"), old_src).unwrap();
        fs::write(anchor.join("src/broken.rs"), broken_src).unwrap();
        run_git_ok(&anchor, &["init", "-b", "main"]);
        run_git_ok(&anchor, &["add", "."]);
        run_git_ok(&anchor, &["commit", "-m", "c1"]);
        let c1 = git_head(&anchor);

        // Both lanes branch from C1. In shared.rs both edit alpha; in
        // broken.rs they edit different functions.
        run_git_ok(&anchor, &["checkout", "-b", "branch-a"]);
        fs::write(
            anchor.join("src/shared.rs"),
            old_src.replace("let a = 1;", "let a = 10;"),
        )
        .unwrap();
        fs::write(
            anchor.join("src/broken.rs"),
            broken_src.replace("let p = 1;", "let p = 10;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha a"]);
        run_git_ok(&anchor, &["checkout", "main"]);
        run_git_ok(&anchor, &["checkout", "-b", "branch-b"]);
        fs::write(
            anchor.join("src/shared.rs"),
            old_src.replace("let b = 2;", "let b = 20;"),
        )
        .unwrap();
        fs::write(
            anchor.join("src/broken.rs"),
            broken_src.replace("let q = 2;", "let q = 20;"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "edit alpha b"]);
        run_git_ok(&anchor, &["checkout", "main"]);

        // C2 inserts a long function above alpha and repairs broken.rs, and
        // the index is built there.
        let new_src = format!(
            "pub fn gamma() -> i32 {{\n    let g1 = 1;\n    let g2 = 2;\n    let g3 = 3;\n    \
             let g4 = 4;\n    let g5 = 5;\n    let g6 = 6;\n    g1 + g2 + g3 + g4 + g5 + g6\n}}\n\n{old_src}"
        );
        fs::write(anchor.join("src/shared.rs"), new_src).unwrap();
        fs::write(
            anchor.join("src/broken.rs"),
            format!("{broken_src}    3\n}}\n"),
        )
        .unwrap();
        run_git_ok(&anchor, &["commit", "-am", "c2"]);
        index_tree(&anchor, &["src/broken.rs", "src/shared.rs"]);

        let store = Store::open(store_path(&anchor)).unwrap();
        let report =
            query_semantic_conflicts(&anchor, &store, "branch-a", "branch-b", Some("main"), 16)
                .unwrap();

        assert!(report.csr_graph_available);
        assert_eq!(
            report.merge_base_a.as_deref(),
            Some(c1.as_str()),
            "premise: the lanes' merge base is older than the indexed commit: {report:?}"
        );
        let direct_in = |file: &str| -> BTreeSet<&str> {
            report
                .direct_symbols
                .iter()
                .filter(|s| s.file_path == file)
                .map(|s| {
                    s.qualified_name
                        .rsplit("::")
                        .next()
                        .unwrap_or(&s.qualified_name)
                })
                .collect()
        };
        assert_eq!(
            direct_in("src/shared.rs"),
            BTreeSet::from(["alpha"]),
            "both lanes edit alpha and nothing else in shared.rs: {report:?}"
        );
        // The fork-point text of broken.rs cannot place its symbols, so the
        // lanes' disjoint edits there are reported, not silently dropped.
        let broken = direct_in("src/broken.rs");
        assert!(
            broken.contains("first") && broken.contains("second") && broken.contains("third"),
            "an unplaceable base text marks the file whole: {report:?}"
        );

        let _ = remove_readonly_tree(&root);
    }
}
