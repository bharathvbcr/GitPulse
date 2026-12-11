//! Dedicated PR ref mirror (`refs/waylode/pr/<remote>/<number>`) with a
//! persistent SQLite WAL `patch-id` index for 100% local-first offline PR
//! deduplication and triage.
//!
//! # Security & Privacy Invariants
//!
//! - All Git subprocesses flow through `engine::git_cli` and `engine::process`
//!   spawn gates with repository trust enforced by `validate_repo`.
//! - Batch PR ref fetches are explicit opt-in operations (never part of
//!   `AUTO_FETCH_ARGV`), serialized under `repo_mutation_lock`, and always pass
//!   `--no-tags` and `--no-write-fetch-head` so `FETCH_HEAD` and
//!   `refs/remotes/*` are never modified.
//! - SQLite (`pr_patch_index.v1.sqlite`) stores ONLY commit OIDs, 64-bit hashes,
//!   canonical/per-commit `patch-id` digests, counts, PR numbers, and timestamps:
//!   never source code diffs, file paths, or credentials.
//! - Any SQLite open/write failure falls back gracefully to an in-memory store
//!   so clustering never fails due to cache unavailability.
//! - Every deduplication plan is strictly dry-run (`dry_run: true`,
//!   `requires_human_approval: true`, `remote_writes_performed: false`).

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, git_text_with_timeout, validate_repo,
};
use crate::engine::{git_reader, git_writer, ref_cache, sqlite_wal};
use crate::github::forge::{discover_named_forge_remote, ForgeKind};
use crate::ipc_error::CommandError;
use crate::ledger::ids::fnv1a64;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Dedicated local namespace for mirrored pull request heads.
pub const PR_REF_NAMESPACE: &str = "refs/waylode/pr";
/// Prefix including trailing slash for mirrored pull request refs.
pub const PR_REF_PREFIX: &str = "refs/waylode/pr/";
/// Versioned SQLite WAL cache file name in the per-user cache directory.
pub const PR_PATCH_INDEX_FILE_NAME: &str = "pr_patch_index.v1.sqlite";
/// Bounded timeout for one batch PR ref mirror fetch.
pub const DEFAULT_PR_SYNC_TIMEOUT: Duration = Duration::from_secs(180);
/// Upper bound on per-commit patch-ids extracted per PR for near-duplicate clustering.
pub const DEFAULT_MAX_COMMITS_PER_PR: usize = 64;
/// Upper bound on mirrored PRs indexed in a single offline clustering pass.
pub const DEFAULT_MAX_PRS_INDEXED: usize = 500;
/// Minimum touched-path Jaccard similarity for near-duplicate grouping when no commit patch-id overlaps.
const NEAR_DUPLICATE_PATH_JACCARD_FLOOR: f64 = 0.5;

const SCHEMA_VERSION: i64 = 1;
const PERSISTED_ROWS: usize = 50_000;
const MEMORY_ROWS: usize = 8_192;
const BUSY_TIMEOUT: Duration = Duration::from_millis(100);
const WAL_PATIENCE: Duration = Duration::from_secs(2);
const MAX_INPUT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_REMOTE_LEN: usize = 128;

const DIFF_CONFIG_KEYS: [&str; 6] = [
    "core.attributesfile",
    "core.bigfilethreshold",
    "core.usereplacerefs",
    "merge.renamelimit",
    "attr.tree",
    "status.renamelimit",
];

static PERSIST: AtomicBool = AtomicBool::new(false);
static STORE: OnceLock<Mutex<PrPatchStore>> = OnceLock::new();

/// Opts this process into persisting `pr_patch_index.v1.sqlite` in the per-user
/// cache directory. Called once at startup by the desktop app and `waylode-mcp`;
/// unit tests remain in-memory unless they open an explicit test path.
pub fn persist_in_this_process() {
    PERSIST.store(true, Ordering::Relaxed);
}

/// Best-effort bounded idle trim on the open PR patch-ID SQLite store.
pub(crate) fn trim_idle() -> usize {
    let Some(mutex) = STORE.get() else {
        return 0;
    };
    let Ok(store) = mutex.try_lock() else {
        return 0;
    };
    usize::from(crate::idle_trim::trim_sqlite_connection(&store.conn))
}

/// Result of an explicit batch pull request ref mirror sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRefSyncReport {
    pub remote: String,
    pub forge_kind: ForgeKind,
    pub ref_prefix: String,
    pub refspec: String,
    pub mirrored_ref_count: usize,
    pub fetch_head_modified: bool,
    pub remote_tracking_modified: bool,
}

/// Storage backend backing the PR patch-ID cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrIndexStorageBackend {
    SqliteWal,
    Memory,
}

/// Kind of duplicate PR cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrClusterKind {
    Exact,
    Near,
}

/// One mirrored PR member inside a duplicate cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrClusterMember {
    pub pr_number: u64,
    pub head_oid: String,
    pub merge_base_oid: String,
    pub commit_count: usize,
    pub touched_file_count: usize,
}

/// Exact duplicate cluster sharing an identical canonical `git patch-id --stable`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrExactCluster {
    pub canonical_patch_id: String,
    pub canonical_pr_number: u64,
    pub members: Vec<PrClusterMember>,
}

/// Near-duplicate cluster sharing per-commit `patch-id` values or high touched-path hash overlap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrNearCluster {
    pub cluster_id: String,
    pub canonical_pr_number: u64,
    pub shared_commit_patch_id_count: usize,
    pub shared_touched_path_hash_count: usize,
    pub similarity_score: f64,
    pub members: Vec<PrClusterMember>,
}

/// One dry-run deduplication recommendation. Never executed automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDryRunAction {
    pub keep_pr_number: u64,
    pub candidate_close_pr_number: u64,
    pub cluster_kind: PrClusterKind,
    pub reason: String,
    pub approval_required: bool,
    pub executed: bool,
}

/// Freshness and cache-reuse telemetry for the PR patch-ID index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrIndexFreshness {
    pub storage_backend: PrIndexStorageBackend,
    pub cache_file_name: String,
    pub total_mirrored_prs: usize,
    pub indexed_prs: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub skipped_prs: usize,
    pub stale_prs: usize,
    pub newest_indexed_at: Option<i64>,
    pub oldest_indexed_at: Option<i64>,
}

/// Deterministic offline PR clustering and dry-run deduplication report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrClusterReport {
    pub remote: String,
    pub base_ref: String,
    pub base_oid: String,
    pub ref_prefix: String,
    pub dry_run: bool,
    pub requires_human_approval: bool,
    pub remote_writes_performed: bool,
    pub exact_clusters: Vec<PrExactCluster>,
    pub near_clusters: Vec<PrNearCluster>,
    pub planned_actions: Vec<PrDryRunAction>,
    pub freshness: PrIndexFreshness,
}

/// Validates a Git remote name before embedding it in a refspec or ref prefix.
pub fn validate_remote_name(remote: &str) -> Result<&str, CommandError> {
    let trimmed = remote.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_REMOTE_LEN {
        return Err(CommandError::plain("Invalid Git remote name"));
    }
    if trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed.ends_with('.')
        || trimmed.ends_with(".lock")
        || trimmed.bytes().any(|b| {
            b <= 0x20
                || b == 0x7f
                || matches!(b, b'/' | b'\\' | b':' | b'?' | b'*' | b'[' | b'~' | b'^')
        })
    {
        return Err(CommandError::plain(format!(
            "Unsafe Git remote name: {trimmed:?}"
        )));
    }
    Ok(trimmed)
}

/// Builds the exact `git fetch` argv (program name included) for mirroring pull
/// request heads from `remote` under `refs/waylode/pr/<remote>/*`.
///
/// Shared between the desktop command policy gate and [`sync_pr_refs`] so the
/// judged argv can never drift from the executed argv.
pub fn pr_ref_sync_argv(remote: &str, forge_kind: ForgeKind) -> Result<Vec<String>, CommandError> {
    let remote = validate_remote_name(remote)?;
    let source_glob = forge_kind.pr_ref_source_glob().ok_or_else(|| {
        CommandError::plain(format!(
            "{} does not expose a wildcard pull request ref namespace for batch mirroring",
            forge_kind.label()
        ))
    })?;
    let refspec = format!("+{source_glob}:{PR_REF_PREFIX}{remote}/*");
    Ok(vec![
        "git".to_string(),
        "fetch".to_string(),
        "--no-tags".to_string(),
        "--no-write-fetch-head".to_string(),
        "--".to_string(),
        remote.to_string(),
        refspec,
    ])
}

/// Resolves the remote name and [`ForgeKind`] to sync PR refs from.
pub fn resolve_sync_target(
    repo_path: &str,
    remote_override: Option<&str>,
    forge_override: Option<ForgeKind>,
) -> Result<(String, ForgeKind), CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(kind) = forge_override {
        let remote = remote_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("origin");
        let remote = validate_remote_name(remote)?;
        let configured = git_reader::configured_remote_names(&repo);
        if !configured.iter().any(|name| name == remote) {
            return Err(CommandError::plain(format!(
                "Remote '{remote}' is not configured in this repository"
            )));
        }
        return Ok((remote.to_string(), kind));
    }

    let discovered = discover_named_forge_remote(repo_path, remote_override)?.ok_or_else(|| {
        CommandError::plain(
            "No supported GitHub or GitLab remote found (pass an explicit remote and forge_kind to override)",
        )
    })?;
    validate_remote_name(&discovered.remote_name)?;
    Ok((discovered.remote_name, discovered.repo.kind))
}

/// Performs an explicit, bounded batch pull request ref mirror fetch into
/// `refs/waylode/pr/<remote>/*` without modifying `FETCH_HEAD` or `refs/remotes/*`.
pub fn sync_pr_refs(
    repo_path: &str,
    remote_override: Option<&str>,
    forge_override: Option<ForgeKind>,
) -> Result<PrRefSyncReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (remote, forge_kind) = resolve_sync_target(repo_path, remote_override, forge_override)?;
    let argv = pr_ref_sync_argv(&remote, forge_kind)?;
    let refspec = argv.last().cloned().unwrap_or_default();
    let git_args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();

    let lock = git_writer::repo_mutation_lock(&repo);
    let _guard = lock.lock_asked(None)?;
    git_text_with_timeout(&repo, &git_args, DEFAULT_PR_SYNC_TIMEOUT)?;
    drop(_guard);

    let ref_prefix = format!("{PR_REF_PREFIX}{remote}/");
    let mirrored = list_mirrored_pr_refs(&repo, &remote)?;
    Ok(PrRefSyncReport {
        remote,
        forge_kind,
        ref_prefix,
        refspec,
        mirrored_ref_count: mirrored.len(),
        fetch_head_modified: false,
        remote_tracking_modified: false,
    })
}

/// Clusters mirrored pull requests offline using the process-wide SQLite WAL
/// cache (or in-memory fallback) and returns a deterministic dry-run report.
pub fn cluster_mirrored_prs(
    repo_path: &str,
    remote_override: Option<&str>,
    base_ref_override: Option<&str>,
    refresh_index: bool,
) -> Result<PrClusterReport, CommandError> {
    cluster_mirrored_prs_with_store(
        repo_path,
        remote_override,
        base_ref_override,
        refresh_index,
        None,
    )
}

/// Like [`cluster_mirrored_prs`], but uses an explicit SQLite file path when
/// `store_path` is `Some(path)` (primarily for deterministic persistence and
/// fallback tests without touching the user's cache directory).
pub fn cluster_mirrored_prs_with_store_path(
    repo_path: &str,
    remote_override: Option<&str>,
    base_ref_override: Option<&str>,
    refresh_index: bool,
    store_path: &Path,
) -> Result<PrClusterReport, CommandError> {
    let mut explicit = match PrPatchStore::open(store_path, PERSISTED_ROWS) {
        Ok(store) => store,
        Err(_) => PrPatchStore::memory(MEMORY_ROWS),
    };
    cluster_mirrored_prs_with_store(
        repo_path,
        remote_override,
        base_ref_override,
        refresh_index,
        Some(&mut explicit),
    )
}

fn cluster_mirrored_prs_with_store(
    repo_path: &str,
    remote_override: Option<&str>,
    base_ref_override: Option<&str>,
    refresh_index: bool,
    mut explicit_store: Option<&mut PrPatchStore>,
) -> Result<PrClusterReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let remote = resolve_cluster_remote(&repo, remote_override)?;
    let ref_prefix = format!("{PR_REF_PREFIX}{remote}/");
    let mirrored = list_mirrored_pr_refs(&repo, &remote)?;
    let (base_ref, base_oid) = resolve_base_commit(&repo, &remote, base_ref_override)?;

    let (repo_hash, diff_input_hash) = compute_repo_and_diff_input_hash(&repo);
    let remote_hash = fnv1a64(remote.as_bytes());
    let total_mirrored_prs = mirrored.len();

    let mut fingerprints: Vec<IndexedPrFingerprint> = Vec::new();
    let mut cache_hits = 0usize;
    let mut cache_misses = 0usize;
    let mut skipped_prs = 0usize;
    let mut stale_prs = 0usize;
    let mut newest_indexed_at: Option<i64> = None;
    let mut oldest_indexed_at: Option<i64> = None;

    let mut storage_backend = PrIndexStorageBackend::Memory;

    for mirrored_pr in mirrored.into_iter().take(DEFAULT_MAX_PRS_INDEXED) {
        let Some(merge_base_oid) = resolve_merge_base(&repo, &base_oid, &mirrored_pr.head_oid)?
        else {
            skipped_prs += 1;
            continue;
        };

        let cached = if let Some(input_hash) = diff_input_hash {
            let key = CacheKey {
                repo_hash,
                remote_hash,
                pr_number: mirrored_pr.pr_number,
                head_oid: mirrored_pr.head_oid.clone(),
                merge_base_oid: merge_base_oid.clone(),
                diff_input_hash: input_hash,
            };
            lookup_store(explicit_store.as_deref_mut(), &key, &mut storage_backend)
        } else {
            None
        };

        if let Some(hit) = cached {
            cache_hits += 1;
            update_timestamp_bounds(
                &mut oldest_indexed_at,
                &mut newest_indexed_at,
                hit.indexed_at,
            );
            fingerprints.push(IndexedPrFingerprint {
                pr_number: mirrored_pr.pr_number,
                head_oid: mirrored_pr.head_oid,
                merge_base_oid,
                canonical_patch_id: hit.canonical_patch_id,
                commit_patch_ids: hit.commit_patch_ids,
                touched_path_hashes: hit.touched_path_hashes,
                commit_count: hit.commit_count,
                touched_file_count: hit.touched_file_count,
            });
            continue;
        }

        if !refresh_index {
            stale_prs += 1;
            continue;
        }

        cache_misses += 1;
        let computed = compute_pr_fingerprint(&repo, &merge_base_oid, &mirrored_pr.head_oid)?;
        let now_ts = unix_timestamp_secs();
        update_timestamp_bounds(&mut oldest_indexed_at, &mut newest_indexed_at, now_ts);

        if let Some(input_hash) = diff_input_hash {
            let key = CacheKey {
                repo_hash,
                remote_hash,
                pr_number: mirrored_pr.pr_number,
                head_oid: mirrored_pr.head_oid.clone(),
                merge_base_oid: merge_base_oid.clone(),
                diff_input_hash: input_hash,
            };
            let row = CachedFingerprint {
                canonical_patch_id: computed.canonical_patch_id.clone(),
                commit_patch_ids: computed.commit_patch_ids.clone(),
                touched_path_hashes: computed.touched_path_hashes.clone(),
                commit_count: computed.commit_count,
                touched_file_count: computed.touched_file_count,
                indexed_at: now_ts,
            };
            upsert_store(
                explicit_store.as_deref_mut(),
                &key,
                &row,
                &mut storage_backend,
            );
        }

        fingerprints.push(IndexedPrFingerprint {
            pr_number: mirrored_pr.pr_number,
            head_oid: mirrored_pr.head_oid,
            merge_base_oid,
            canonical_patch_id: computed.canonical_patch_id,
            commit_patch_ids: computed.commit_patch_ids,
            touched_path_hashes: computed.touched_path_hashes,
            commit_count: computed.commit_count,
            touched_file_count: computed.touched_file_count,
        });
    }

    if total_mirrored_prs > DEFAULT_MAX_PRS_INDEXED {
        skipped_prs += total_mirrored_prs - DEFAULT_MAX_PRS_INDEXED;
    }

    // Ensure we report the actual backend even when mirrored is empty.
    if total_mirrored_prs == 0 {
        storage_backend = current_storage_backend(explicit_store.as_deref());
    }

    let (exact_clusters, near_clusters, planned_actions) = build_clusters(&fingerprints);

    Ok(PrClusterReport {
        remote,
        base_ref,
        base_oid,
        ref_prefix,
        dry_run: true,
        requires_human_approval: true,
        remote_writes_performed: false,
        exact_clusters,
        near_clusters,
        planned_actions,
        freshness: PrIndexFreshness {
            storage_backend,
            cache_file_name: PR_PATCH_INDEX_FILE_NAME.to_string(),
            total_mirrored_prs,
            indexed_prs: fingerprints.len(),
            cache_hits,
            cache_misses,
            skipped_prs,
            stale_prs,
            newest_indexed_at,
            oldest_indexed_at,
        },
    })
}

#[derive(Debug, Clone)]
struct MirroredPrRef {
    pr_number: u64,
    head_oid: String,
}

#[derive(Debug, Clone)]
struct ComputedFingerprint {
    canonical_patch_id: String,
    commit_patch_ids: Vec<String>,
    touched_path_hashes: Vec<String>,
    commit_count: usize,
    touched_file_count: usize,
}

#[derive(Debug, Clone)]
struct IndexedPrFingerprint {
    pr_number: u64,
    head_oid: String,
    merge_base_oid: String,
    canonical_patch_id: String,
    commit_patch_ids: Vec<String>,
    touched_path_hashes: Vec<String>,
    commit_count: usize,
    touched_file_count: usize,
}

#[derive(Debug, Clone)]
struct CacheKey {
    repo_hash: u64,
    remote_hash: u64,
    pr_number: u64,
    head_oid: String,
    merge_base_oid: String,
    diff_input_hash: u64,
}

#[derive(Debug, Clone)]
struct CachedFingerprint {
    canonical_patch_id: String,
    commit_patch_ids: Vec<String>,
    touched_path_hashes: Vec<String>,
    commit_count: usize,
    touched_file_count: usize,
    indexed_at: i64,
}

fn resolve_cluster_remote(
    repo: &Path,
    remote_override: Option<&str>,
) -> Result<String, CommandError> {
    if let Some(wanted) = remote_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(validate_remote_name(wanted)?.to_string());
    }
    // Prefer a remote that already has mirrored refs under refs/waylode/pr/<remote>/.
    let raw = git_text(
        repo,
        &["for-each-ref", "--format=%(refname)", PR_REF_PREFIX],
    )?;
    let mut remotes: BTreeSet<String> = BTreeSet::new();
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix(PR_REF_PREFIX) {
            if let Some((remote_name, _)) = rest.split_once('/') {
                if validate_remote_name(remote_name).is_ok() {
                    remotes.insert(remote_name.to_string());
                }
            }
        }
    }
    if remotes.contains("origin") {
        return Ok("origin".to_string());
    }
    if let Some(first) = remotes.into_iter().next() {
        return Ok(first);
    }
    let configured = git_reader::configured_remote_names(repo);
    if configured.iter().any(|name| name == "origin") {
        return Ok("origin".to_string());
    }
    if let Some(first) = configured.into_iter().next() {
        return Ok(validate_remote_name(&first)?.to_string());
    }
    Ok("origin".to_string())
}

fn list_mirrored_pr_refs(repo: &Path, remote: &str) -> Result<Vec<MirroredPrRef>, CommandError> {
    let prefix = format!("{PR_REF_PREFIX}{remote}/");
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            &prefix,
        ],
    )?;
    let mut prs: Vec<MirroredPrRef> = Vec::new();
    for line in raw.lines() {
        let Some((refname, oid)) = line.split_once('\0') else {
            continue;
        };
        let Some(suffix) = refname.trim().strip_prefix(&prefix) else {
            continue;
        };
        let Ok(pr_number) = suffix.parse::<u64>() else {
            continue;
        };
        let head_oid = oid.trim().to_string();
        if head_oid.is_empty() {
            continue;
        }
        prs.push(MirroredPrRef {
            pr_number,
            head_oid,
        });
    }
    prs.sort_by_key(|pr| pr.pr_number);
    Ok(prs)
}

fn resolve_base_commit(
    repo: &Path,
    remote: &str,
    base_ref_override: Option<&str>,
) -> Result<(String, String), CommandError> {
    if let Some(explicit) = base_ref_override.map(str::trim).filter(|s| !s.is_empty()) {
        if explicit.starts_with('-') {
            return Err(CommandError::plain("Invalid base ref"));
        }
        let target = format!("{explicit}^{{commit}}");
        let oid = git_text(repo, &["rev-parse", "--verify", &target])?;
        let oid = oid.trim().to_string();
        if oid.is_empty() {
            return Err(CommandError::plain(format!(
                "Could not resolve base ref '{explicit}'"
            )));
        }
        return Ok((explicit.to_string(), oid));
    }

    let remote_head = format!("refs/remotes/{remote}/HEAD");
    let candidates = [
        remote_head.as_str(),
        "refs/heads/main",
        "refs/heads/master",
        "HEAD",
    ];
    for candidate in candidates {
        let target = format!("{candidate}^{{commit}}");
        if let Ok(run) = git_captured(repo, &["rev-parse", "--verify", "--quiet", &target]) {
            if run.success {
                let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
                if !oid.is_empty() {
                    return Ok((candidate.to_string(), oid));
                }
            }
        }
    }
    Err(CommandError::plain(
        "Could not resolve a base commit for PR clustering",
    ))
}

fn resolve_merge_base(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["merge-base", base_oid, head_oid])?
        .require_complete("git merge-base")?;
    if !run.success {
        return Ok(None);
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    Ok((!oid.is_empty()).then_some(oid))
}

fn run_patch_id_stable(
    repo: &Path,
    diff_bytes: &[u8],
) -> Result<Vec<(String, String)>, CommandError> {
    if diff_bytes.is_empty() {
        return Ok(Vec::new());
    }
    let run = git_captured_with_stdin(repo, &["patch-id", "--stable"], diff_bytes)?
        .require_complete("git patch-id")?;
    if !run.success {
        return Err(CommandError::plain(format!(
            "git patch-id failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.to_string(), fields.next()?.to_string()))
        })
        .collect())
}

fn compute_pr_fingerprint(
    repo: &Path,
    merge_base_oid: &str,
    head_oid: &str,
) -> Result<ComputedFingerprint, CommandError> {
    // 1. Canonical PR diff patch-id (matches engine::provenance::squash_commit).
    let diff = git_captured(
        repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            merge_base_oid,
            head_oid,
            "--",
        ],
    )?
    .require_complete("git diff")?;
    if !diff.success {
        return Err(CommandError::plain(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        )));
    }
    let canonical_patch_id = run_patch_id_stable(repo, &diff.stdout)?
        .into_iter()
        .next()
        .map(|(patch_id, _)| patch_id)
        .unwrap_or_default();

    // 2. Per-commit patch-id set for near-duplicate clustering.
    let range = format!("{merge_base_oid}..{head_oid}");
    let max_count = format!("--max-count={DEFAULT_MAX_COMMITS_PER_PR}");
    let log = git_captured(
        repo,
        &[
            "log",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-merges",
            &max_count,
            &range,
            "--",
        ],
    )?
    .require_complete("git log -p")?;
    let mut commit_patch_set: BTreeSet<String> = BTreeSet::new();
    let mut commit_count = 0usize;
    if log.success && !log.stdout.is_empty() {
        let pairs = run_patch_id_stable(repo, &log.stdout)?;
        commit_count = pairs.len();
        for (patch_id, _) in pairs {
            if !patch_id.is_empty() {
                commit_patch_set.insert(patch_id);
            }
        }
    }

    // 3. Touched-path hashes (never store raw paths in SQLite).
    let names = git_captured(
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            merge_base_oid,
            head_oid,
            "--",
        ],
    )?
    .require_complete("git diff --name-only")?;
    let mut path_hash_set: BTreeSet<String> = BTreeSet::new();
    if names.success && !names.stdout.is_empty() {
        for raw_path in names.stdout.split(|b| *b == 0) {
            if !raw_path.is_empty() {
                path_hash_set.insert(format!("{:016x}", fnv1a64(raw_path)));
            }
        }
    }

    let touched_file_count = path_hash_set.len();
    Ok(ComputedFingerprint {
        canonical_patch_id,
        commit_patch_ids: commit_patch_set.into_iter().collect(),
        touched_path_hashes: path_hash_set.into_iter().collect(),
        commit_count,
        touched_file_count,
    })
}

fn build_clusters(
    fingerprints: &[IndexedPrFingerprint],
) -> (Vec<PrExactCluster>, Vec<PrNearCluster>, Vec<PrDryRunAction>) {
    // 1. Exact duplicate clusters by non-empty canonical_patch_id.
    let mut by_patch_id: BTreeMap<&str, Vec<&IndexedPrFingerprint>> = BTreeMap::new();
    for fp in fingerprints {
        if !fp.canonical_patch_id.is_empty() {
            by_patch_id
                .entry(fp.canonical_patch_id.as_str())
                .or_default()
                .push(fp);
        }
    }

    let mut exact_clusters: Vec<PrExactCluster> = Vec::new();
    let mut exact_group_by_pr: HashMap<u64, String> = HashMap::new();
    for (patch_id, mut members) in by_patch_id {
        if members.len() < 2 {
            continue;
        }
        members.sort_by_key(|m| m.pr_number);
        let canonical_pr_number = members[0].pr_number;
        for m in &members {
            exact_group_by_pr.insert(m.pr_number, patch_id.to_string());
        }
        exact_clusters.push(PrExactCluster {
            canonical_patch_id: patch_id.to_string(),
            canonical_pr_number,
            members: members
                .into_iter()
                .map(|m| PrClusterMember {
                    pr_number: m.pr_number,
                    head_oid: m.head_oid.clone(),
                    merge_base_oid: m.merge_base_oid.clone(),
                    commit_count: m.commit_count,
                    touched_file_count: m.touched_file_count,
                })
                .collect(),
        });
    }
    exact_clusters.sort_by(|a, b| {
        a.canonical_pr_number
            .cmp(&b.canonical_pr_number)
            .then_with(|| a.canonical_patch_id.cmp(&b.canonical_patch_id))
    });

    // 2. Near-duplicate clusters: shared per-commit patch-ids OR high touched-path hash overlap.
    let n = fingerprints.len();
    let commit_sets: Vec<BTreeSet<&str>> = fingerprints
        .iter()
        .map(|fp| fp.commit_patch_ids.iter().map(String::as_str).collect())
        .collect();
    let path_sets: Vec<BTreeSet<&str>> = fingerprints
        .iter()
        .map(|fp| fp.touched_path_hashes.iter().map(String::as_str).collect())
        .collect();

    let mut adjacency: Vec<Vec<(usize, usize, usize, f64)>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in (i + 1)..n {
            let pr_i = fingerprints[i].pr_number;
            let pr_j = fingerprints[j].pr_number;
            // Skip pairs already grouped in the exact same exact-duplicate cluster.
            if let (Some(g_i), Some(g_j)) =
                (exact_group_by_pr.get(&pr_i), exact_group_by_pr.get(&pr_j))
            {
                if g_i == g_j {
                    continue;
                }
            }
            let shared_commits = commit_sets[i].intersection(&commit_sets[j]).count();
            let union_commits = commit_sets[i].union(&commit_sets[j]).count();
            let shared_paths = path_sets[i].intersection(&path_sets[j]).count();
            let union_paths = path_sets[i].union(&path_sets[j]).count();

            let commit_jaccard = if union_commits > 0 {
                shared_commits as f64 / union_commits as f64
            } else {
                0.0
            };
            let path_jaccard = if union_paths > 0 {
                shared_paths as f64 / union_paths as f64
            } else {
                0.0
            };

            let is_near = shared_commits > 0
                || (shared_paths > 0 && path_jaccard >= NEAR_DUPLICATE_PATH_JACCARD_FLOOR);
            if is_near {
                let score = commit_jaccard.max(path_jaccard);
                adjacency[i].push((j, shared_commits, shared_paths, score));
                adjacency[j].push((i, shared_commits, shared_paths, score));
            }
        }
    }

    let mut visited = vec![false; n];
    let mut near_clusters: Vec<PrNearCluster> = Vec::new();
    for start in 0..n {
        if visited[start] || adjacency[start].is_empty() {
            continue;
        }
        let mut stack = vec![start];
        visited[start] = true;
        let mut component: Vec<usize> = Vec::new();
        let mut max_shared_commits = 0usize;
        let mut max_shared_paths = 0usize;
        let mut max_score = 0.0f64;

        while let Some(u) = stack.pop() {
            component.push(u);
            for &(v, sc, sp, score) in &adjacency[u] {
                max_shared_commits = max_shared_commits.max(sc);
                max_shared_paths = max_shared_paths.max(sp);
                if score > max_score {
                    max_score = score;
                }
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        if component.len() < 2 {
            continue;
        }
        component.sort_by_key(|&idx| fingerprints[idx].pr_number);
        let canonical_pr_number = fingerprints[component[0]].pr_number;
        let id_input = component
            .iter()
            .map(|&idx| fingerprints[idx].pr_number.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let cluster_id = format!("near-{:016x}", fnv1a64(id_input.as_bytes()));
        let similarity_score = (max_score * 10_000.0).round() / 10_000.0;

        near_clusters.push(PrNearCluster {
            cluster_id,
            canonical_pr_number,
            shared_commit_patch_id_count: max_shared_commits,
            shared_touched_path_hash_count: max_shared_paths,
            similarity_score,
            members: component
                .into_iter()
                .map(|idx| {
                    let m = &fingerprints[idx];
                    PrClusterMember {
                        pr_number: m.pr_number,
                        head_oid: m.head_oid.clone(),
                        merge_base_oid: m.merge_base_oid.clone(),
                        commit_count: m.commit_count,
                        touched_file_count: m.touched_file_count,
                    }
                })
                .collect(),
        });
    }
    near_clusters.sort_by(|a, b| {
        a.canonical_pr_number
            .cmp(&b.canonical_pr_number)
            .then_with(|| a.cluster_id.cmp(&b.cluster_id))
    });

    // 3. Dry-run deduplication plan (always approval_required: true, executed: false).
    let mut planned_actions: Vec<PrDryRunAction> = Vec::new();
    for cluster in &exact_clusters {
        for member in cluster.members.iter().skip(1) {
            planned_actions.push(PrDryRunAction {
                keep_pr_number: cluster.canonical_pr_number,
                candidate_close_pr_number: member.pr_number,
                cluster_kind: PrClusterKind::Exact,
                reason: format!(
                    "Exact canonical patch-id match ({}) with PR #{}",
                    &cluster.canonical_patch_id[..cluster.canonical_patch_id.len().min(12)],
                    cluster.canonical_pr_number
                ),
                approval_required: true,
                executed: false,
            });
        }
    }
    for cluster in &near_clusters {
        for member in cluster.members.iter().skip(1) {
            planned_actions.push(PrDryRunAction {
                keep_pr_number: cluster.canonical_pr_number,
                candidate_close_pr_number: member.pr_number,
                cluster_kind: PrClusterKind::Near,
                reason: format!(
                    "Near-duplicate of PR #{} ({} shared commit patch-id(s), {} shared touched-path hash(es))",
                    cluster.canonical_pr_number,
                    cluster.shared_commit_patch_id_count,
                    cluster.shared_touched_path_hash_count
                ),
                approval_required: true,
                executed: false,
            });
        }
    }

    (exact_clusters, near_clusters, planned_actions)
}

fn update_timestamp_bounds(oldest: &mut Option<i64>, newest: &mut Option<i64>, ts: i64) {
    *oldest = Some(oldest.map_or(ts, |cur| cur.min(ts)));
    *newest = Some(newest.map_or(ts, |cur| cur.max(ts)));
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Computes the repository hash and diff-input invalidation hash following
/// `churn_store`'s invalidation pattern.
fn compute_repo_and_diff_input_hash(repo: &Path) -> (u64, Option<u64>) {
    let Ok((private, common)) = crate::repository_trust::git_directories(repo) else {
        return (0, None);
    };
    let repo_hash = fnv1a64(common.to_string_lossy().as_bytes());
    let diff_hash = compute_diff_input_hash(repo, &private, &common);
    (repo_hash, diff_hash)
}

fn compute_diff_input_hash(repo: &Path, private: &Path, common: &Path) -> Option<u64> {
    let mut canon = Vec::new();
    let mut field = |name: &str, bytes: &[u8]| {
        canon.extend_from_slice(name.as_bytes());
        canon.push(0);
        canon.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        canon.extend_from_slice(bytes);
    };

    let version = git_text(repo, &["--version"]).ok()?;
    field("git", version.trim().as_bytes());

    let config = git_reader::config_snapshot(repo).ok()?;
    let steering: BTreeMap<&String, &String> = config
        .iter()
        .filter(|(key, _)| key.starts_with("diff.") || DIFF_CONFIG_KEYS.contains(&key.as_str()))
        .collect();
    for (key, value) in &steering {
        field(key, value.as_bytes());
    }

    let replace = ref_cache::git_text(
        repo,
        &["refs/replace"],
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            "refs/replace/",
        ],
    )
    .ok()?;
    field("replace", replace.as_bytes());

    let mut files = vec![
        common.join("shallow"),
        common.join("info").join("grafts"),
        common.join("info").join("attributes"),
    ];
    if private != common {
        files.push(private.join("info").join("attributes"));
    }
    if let Some(global_attr) =
        global_attributes(config.get("core.attributesfile").map(String::as_str))
    {
        files.push(global_attr);
    }
    for path in files {
        field(&path.to_string_lossy(), &file_input(&path)?);
    }
    Some(fnv1a64(&canon))
}

fn global_attributes(configured: Option<&str>) -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    if let Some(value) = configured.map(str::trim).filter(|v| !v.is_empty()) {
        return Some(match value.strip_prefix("~/") {
            Some(rest) => crate::env_compat::absolute_base(home)?.join(rest),
            None => PathBuf::from(value),
        });
    }
    let xdg = crate::env_compat::xdg_base(std::env::var_os("XDG_CONFIG_HOME"), home, ".config")?;
    Some(xdg.join("git").join("attributes"))
}

fn file_input(path: &Path) -> Option<Vec<u8>> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_INPUT_FILE_BYTES => None,
        Ok(_) => std::fs::read(path).ok().map(|mut bytes| {
            bytes.insert(0, 1);
            bytes
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(vec![0]),
        Err(_) => None,
    }
}

// ============================================================================
// Persistent SQLite WAL Store (with graceful in-memory fallback)
// ============================================================================

struct PrPatchStore {
    conn: Connection,
    cap: usize,
    persistent: bool,
}

impl PrPatchStore {
    fn open(path: &Path, cap: usize) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            crate::fs_entry::ensure_private_dir(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        match Self::open_once(path, cap) {
            Ok(store) => Ok(store),
            Err((msg, false)) => Err(msg),
            Err((first, true)) => {
                for suffix in ["", "-wal", "-shm"] {
                    let mut doomed = path.as_os_str().to_owned();
                    doomed.push(suffix);
                    match std::fs::remove_file(&doomed) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(format!(
                                "{first}; could not remove {}: {e}",
                                PathBuf::from(&doomed).display()
                            ));
                        }
                    }
                }
                Self::open_once(path, cap)
                    .map_err(|(second, _)| format!("{first}; recreated and failed: {second}"))
            }
        }
    }

    fn open_once(path: &Path, cap: usize) -> Result<Self, (String, bool)> {
        let deadline = Instant::now() + WAL_PATIENCE;
        crate::fs_entry::precreate_private_file(path).map_err(|e| (e.to_string(), false))?;
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            (
                format!("cannot open {}: {e}", path.display()),
                is_unreadable(&e),
            )
        })?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(|e| {
            (
                format!("cannot configure {}: {e}", path.display()),
                is_unreadable(&e),
            )
        })?;
        sqlite_wal::enter_wal(&conn, WAL_PATIENCE).map_err(|e| {
            (
                format!("switching {} to WAL failed: {e}", path.display()),
                is_unreadable(&e),
            )
        })?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| {
                (
                    format!("setting synchronous on {} failed: {e}", path.display()),
                    is_unreadable(&e),
                )
            })?;

        let mut store = Self {
            conn,
            cap,
            persistent: true,
        };
        let patience = deadline
            .saturating_duration_since(Instant::now())
            .max(BUSY_TIMEOUT);
        let applied = store
            .conn
            .busy_timeout(patience)
            .and_then(|()| store.ensure_schema())
            .and_then(|()| store.conn.busy_timeout(BUSY_TIMEOUT));
        applied.map_err(|e| {
            (
                format!("applying schema on {} failed: {e}", path.display()),
                is_unreadable(&e),
            )
        })?;
        Ok(store)
    }

    fn memory(cap: usize) -> Self {
        let conn = Connection::open_in_memory().expect("in-memory SQLite opens");
        let mut store = Self {
            conn,
            cap,
            persistent: false,
        };
        store
            .ensure_schema()
            .expect("schema applies to empty in-memory SQLite");
        store
    }

    fn backend(&self) -> PrIndexStorageBackend {
        if self.persistent {
            PrIndexStorageBackend::SqliteWal
        } else {
            PrIndexStorageBackend::Memory
        }
    }

    fn ensure_schema(&mut self) -> Result<(), rusqlite::Error> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if version == SCHEMA_VERSION {
                return Ok(());
            }
            tx.execute_batch(
                "DROP TABLE IF EXISTS pr_patch_fingerprints;
                 CREATE TABLE pr_patch_fingerprints (
                     repo_hash INTEGER NOT NULL,
                     remote_hash INTEGER NOT NULL,
                     pr_number INTEGER NOT NULL,
                     head_oid TEXT NOT NULL,
                     merge_base_oid TEXT NOT NULL,
                     diff_input_hash INTEGER NOT NULL,
                     canonical_patch_id TEXT NOT NULL,
                     commit_patch_ids_json TEXT NOT NULL,
                     touched_path_hashes_json TEXT NOT NULL,
                     commit_count INTEGER NOT NULL,
                     touched_file_count INTEGER NOT NULL,
                     indexed_at INTEGER NOT NULL,
                     PRIMARY KEY (repo_hash, remote_hash, pr_number, head_oid, merge_base_oid, diff_input_hash)
                 ) WITHOUT ROWID;
                 CREATE INDEX pr_patch_fingerprints_indexed_at ON pr_patch_fingerprints (indexed_at);",
            )?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        Ok(())
    }

    fn lookup(&mut self, key: &CacheKey) -> Result<Option<CachedFingerprint>, rusqlite::Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT canonical_patch_id, commit_patch_ids_json, touched_path_hashes_json,
                    commit_count, touched_file_count, indexed_at
             FROM pr_patch_fingerprints
             WHERE repo_hash = ?1 AND remote_hash = ?2 AND pr_number = ?3
               AND head_oid = ?4 AND merge_base_oid = ?5 AND diff_input_hash = ?6",
        )?;
        let row = stmt.query_row(
            params![
                key.repo_hash as i64,
                key.remote_hash as i64,
                key.pr_number as i64,
                &key.head_oid,
                &key.merge_base_oid,
                key.diff_input_hash as i64,
            ],
            |row| {
                let canonical_patch_id: String = row.get(0)?;
                let commit_json: String = row.get(1)?;
                let path_json: String = row.get(2)?;
                let commit_count: i64 = row.get(3)?;
                let touched_file_count: i64 = row.get(4)?;
                let indexed_at: i64 = row.get(5)?;
                Ok((
                    canonical_patch_id,
                    commit_json,
                    path_json,
                    commit_count,
                    touched_file_count,
                    indexed_at,
                ))
            },
        );
        match row {
            Ok((
                canonical_patch_id,
                commit_json,
                path_json,
                commit_count,
                touched_file_count,
                indexed_at,
            )) => {
                let commit_patch_ids: Vec<String> =
                    serde_json::from_str(&commit_json).unwrap_or_default();
                let touched_path_hashes: Vec<String> =
                    serde_json::from_str(&path_json).unwrap_or_default();
                Ok(Some(CachedFingerprint {
                    canonical_patch_id,
                    commit_patch_ids,
                    touched_path_hashes,
                    commit_count: usize::try_from(commit_count).unwrap_or(0),
                    touched_file_count: usize::try_from(touched_file_count).unwrap_or(0),
                    indexed_at,
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn upsert(&mut self, key: &CacheKey, row: &CachedFingerprint) -> Result<(), rusqlite::Error> {
        let commit_json =
            serde_json::to_string(&row.commit_patch_ids).unwrap_or_else(|_| "[]".to_string());
        let path_json =
            serde_json::to_string(&row.touched_path_hashes).unwrap_or_else(|_| "[]".to_string());
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO pr_patch_fingerprints (
                repo_hash, remote_hash, pr_number, head_oid, merge_base_oid, diff_input_hash,
                canonical_patch_id, commit_patch_ids_json, touched_path_hashes_json,
                commit_count, touched_file_count, indexed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                key.repo_hash as i64,
                key.remote_hash as i64,
                key.pr_number as i64,
                &key.head_oid,
                &key.merge_base_oid,
                key.diff_input_hash as i64,
                &row.canonical_patch_id,
                &commit_json,
                &path_json,
                row.commit_count as i64,
                row.touched_file_count as i64,
                row.indexed_at,
            ],
        )?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM pr_patch_fingerprints", [], |r| {
            r.get(0)
        })?;
        let excess = (count as usize).saturating_sub(self.cap);
        if excess > 0 {
            tx.execute(
                "DELETE FROM pr_patch_fingerprints
                 WHERE (repo_hash, remote_hash, pr_number, head_oid, merge_base_oid, diff_input_hash) IN (
                     SELECT repo_hash, remote_hash, pr_number, head_oid, merge_base_oid, diff_input_hash
                     FROM pr_patch_fingerprints
                     ORDER BY indexed_at ASC
                     LIMIT ?1
                 )",
                params![excess as i64],
            )?;
        }
        tx.commit()
    }
}

fn is_unreadable(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
            )
    )
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn default_path() -> Result<PathBuf, CommandError> {
    crate::tool_config::default_cache_dir()
        .map(|dir| dir.join(PR_PATCH_INDEX_FILE_NAME))
        .ok_or_else(|| {
            CommandError::plain("no per-user cache directory (HOME / LOCALAPPDATA unset)")
        })
}

fn global_store() -> &'static Mutex<PrPatchStore> {
    STORE.get_or_init(|| {
        let store = if PERSIST.load(Ordering::Relaxed) {
            match default_path()
                .map_err(|e| e.into_message())
                .and_then(|path| PrPatchStore::open(&path, PERSISTED_ROWS))
            {
                Ok(store) => store,
                Err(reason) => {
                    log::warn!(
                        target: "pr_patch_index",
                        "PR patch-ID index kept in memory for this session: {reason}"
                    );
                    PrPatchStore::memory(MEMORY_ROWS)
                }
            }
        } else {
            PrPatchStore::memory(MEMORY_ROWS)
        };
        Mutex::new(store)
    })
}

fn current_storage_backend(explicit: Option<&PrPatchStore>) -> PrIndexStorageBackend {
    if let Some(store) = explicit {
        return store.backend();
    }
    let store = global_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    store.backend()
}

fn lookup_store(
    explicit: Option<&mut PrPatchStore>,
    key: &CacheKey,
    backend_out: &mut PrIndexStorageBackend,
) -> Option<CachedFingerprint> {
    if let Some(store) = explicit {
        *backend_out = store.backend();
        return store.lookup(key).ok().flatten();
    }
    let mut store = global_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *backend_out = store.backend();
    match store.lookup(key) {
        Ok(found) => found,
        Err(err) if is_busy(&err) => None,
        Err(err) => {
            if store.persistent {
                log::warn!(
                    target: "pr_patch_index",
                    "PR patch-ID SQLite lookup failed ({err}); falling back to memory"
                );
                *store = PrPatchStore::memory(MEMORY_ROWS);
                *backend_out = PrIndexStorageBackend::Memory;
            }
            None
        }
    }
}

fn upsert_store(
    explicit: Option<&mut PrPatchStore>,
    key: &CacheKey,
    row: &CachedFingerprint,
    backend_out: &mut PrIndexStorageBackend,
) {
    if let Some(store) = explicit {
        *backend_out = store.backend();
        let _ = store.upsert(key, row);
        return;
    }
    let mut store = global_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *backend_out = store.backend();
    match store.upsert(key, row) {
        Ok(()) => {}
        Err(err) if is_busy(&err) => {}
        Err(err) => {
            if store.persistent {
                log::warn!(
                    target: "pr_patch_index",
                    "PR patch-ID SQLite write failed ({err}); falling back to memory"
                );
                *store = PrPatchStore::memory(MEMORY_ROWS);
                *backend_out = PrIndexStorageBackend::Memory;
                let _ = store.upsert(key, row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr_ref_sync_argv_supports_github_and_gitlab_and_rejects_bitbucket() {
        let gh = pr_ref_sync_argv("origin", ForgeKind::GitHub).expect("github refspec");
        assert_eq!(
            gh,
            vec![
                "git",
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                "origin",
                "+refs/pull/*/head:refs/waylode/pr/origin/*"
            ]
        );

        let gl = pr_ref_sync_argv("upstream", ForgeKind::GitLab).expect("gitlab refspec");
        assert_eq!(
            gl,
            vec![
                "git",
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                "upstream",
                "+refs/merge-requests/*/head:refs/waylode/pr/upstream/*"
            ]
        );

        assert!(pr_ref_sync_argv("origin", ForgeKind::Bitbucket).is_err());
    }

    #[test]
    fn validate_remote_name_blocks_flag_and_traversal_injection() {
        assert!(validate_remote_name("origin").is_ok());
        assert!(validate_remote_name("team-mirror_1").is_ok());
        assert!(validate_remote_name("").is_err());
        assert!(validate_remote_name("--upload-pack=evil").is_err());
        assert!(validate_remote_name("origin/sub").is_err());
        assert!(validate_remote_name("a..b").is_err());
        assert!(validate_remote_name("a:b").is_err());
    }
}
