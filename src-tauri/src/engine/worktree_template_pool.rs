//! Pre-warmed Copy-on-Write (CoW) worktree template pool with incremental deltas.
//!
//! Worktree provisioning (`add_worktree` and sparse worktree creation) used to
//! clone directly from the user's primary working tree on macOS only, while
//! holding `repo_mutation_lock` across the entire checkout, hashing every cloned
//! file with `git hash-object`, and falling back to full physical copies above
//! 512 diverged files or for existing branches, `.gitmodules` repositories, and
//! sparse cones.
//!
//! This module maintains a small, bounded pool of clean, immutable,
//! Git-materialized template trees per repository inside
//! `$GIT_COMMON_DIR/waylode-templates/`:
//! - Strictly local-first on the same volume as the repository and excluded from
//!   `git worktree list` and `git status`.
//! - Keyed by `(base_commit_oid, config_fingerprint)` where `config_fingerprint`
//!   hashes `.gitattributes` overrides (`info/attributes`, `core.attributesfile`),
//!   line-ending settings (`core.autocrlf`, `core.eol`, `core.safecrlf`),
//!   `core.symlinks`, `core.filemode`, and `filter.*.(smudge|process)`.
//! - Populated once per key via `git read-tree` + `git checkout-index -a -f -q`
//!   against a private `GIT_INDEX_FILE`, so Git itself handles all attribute
//!   filters, encodings, line endings, symlinks, and executable modes without
//!   touching the user's working tree or requiring per-worktree `git hash-object`.
//! - Cloned outside `repo_mutation_lock` using entry/directory-level `clonefile`
//!   on macOS or a parallel Rayon walk over `cow_clone::clone_primitive` on Linux
//!   (Btrfs/XFS/bcachefs `FICLONE`) and Windows (ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE`).
//! - Brought to exact target `HEAD` using `git diff-tree -r -z --no-renames` +
//!   deleted-path removal + chunked `git checkout-index -f -q --stdin -z` with
//!   no 512-file cliff, skipping `160000` gitlinks and respecting `--cone` sparse
//!   boundaries.
//! - Enforces configurable per-repo count caps, byte budgets, LRU eviction,
//!   base-ref advancement pruning, and repository-close pruning.

use crate::engine::cow_clone;
use crate::engine::git_cli::{git_captured, git_text, git_with_index, git_with_stdin};
use crate::ipc_error::CommandError;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Directory inside `$GIT_COMMON_DIR` that holds local template trees.
pub(crate) const TEMPLATE_POOL_DIR: &str = "waylode-templates";
const POOL_MANIFEST_FILE: &str = "pool.json";
const DEFAULT_MAX_TEMPLATES_PER_REPO: usize = 3;
const DEFAULT_MAX_POOL_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
const CHECKOUT_INDEX_CHUNK_SIZE: usize = 256;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Per-repository mutex guarding `pool.json` reads/writes and eviction.
/// Never held during `git checkout-index` template builds or CoW cloning.
static POOL_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

type TemplateKeyMap<V> = Mutex<HashMap<(PathBuf, String), Arc<V>>>;

/// Per-(repository, template_key) single-flight build mutex so concurrent cold
/// requests for the same `(oid, fingerprint)` materialize the template once.
static BUILD_LOCKS: LazyLock<TemplateKeyMap<Mutex<()>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Active reader counts per `(common_dir, template_key)` so eviction never
/// deletes a template while a concurrent worktree creation is cloning from it.
static ACTIVE_READERS: LazyLock<TemplateKeyMap<AtomicUsize>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Bounds governing a repository's local CoW template pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplatePoolConfig {
    /// Maximum number of cached template trees retained per repository.
    pub max_templates_per_repo: usize,
    /// Maximum aggregate logical bytes across cached template trees per repo.
    pub max_pool_bytes: u64,
    /// Minimum free bytes required on the volume before building a new template.
    pub min_free_disk_bytes: u64,
}

impl Default for TemplatePoolConfig {
    fn default() -> Self {
        Self {
            max_templates_per_repo: DEFAULT_MAX_TEMPLATES_PER_REPO,
            max_pool_bytes: DEFAULT_MAX_POOL_BYTES,
            min_free_disk_bytes: crate::sysload::LOW_DISK_FLOOR,
        }
    }
}

/// Persisted metadata for one immutable template tree in `pool.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TemplateEntry {
    pub key: String,
    pub commit_oid: String,
    pub config_fingerprint: String,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
    pub size_bytes: u64,
    pub file_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PoolManifest {
    version: u32,
    entries: Vec<TemplateEntry>,
}

/// A pinned handle to a materialized template tree.
///
/// While this lease is alive, eviction skips the leased template so parallel
/// worktree clones can read from `tree_path` without holding any lock.
#[derive(Debug)]
pub struct TemplateLease {
    pub key: String,
    pub commit_oid: String,
    pub config_fingerprint: String,
    pub tree_path: PathBuf,
    active_readers: Arc<AtomicUsize>,
}

impl Drop for TemplateLease {
    fn drop(&mut self) {
        self.active_readers.fetch_sub(1, Ordering::Release);
    }
}

/// Summary of cloning a template tree (or sparse cone) into a worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloneTreeStats {
    pub cloned_entries: usize,
    pub fallback_paths: Vec<String>,
}

/// One path change parsed from `git diff-tree -r -z --no-renames`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaChange {
    pub old_mode: String,
    pub new_mode: String,
    pub status: char,
    pub path: String,
}

/// Summary of applying incremental commit deltas to a cloned worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeltaStats {
    pub deleted_paths: usize,
    pub materialized_paths: usize,
    pub skipped_gitlinks: usize,
    pub healed_paths: usize,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn pool_lock_for(common_dir: &Path) -> Arc<Mutex<()>> {
    let mut map = POOL_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        map.entry(common_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

fn build_lock_for(common_dir: &Path, key: &str) -> Arc<Mutex<()>> {
    let mut map = BUILD_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        map.entry((common_dir.to_path_buf(), key.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

fn reader_counter_for(common_dir: &Path, key: &str) -> Arc<AtomicUsize> {
    let mut map = ACTIVE_READERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        map.entry((common_dir.to_path_buf(), key.to_string()))
            .or_insert_with(|| Arc::new(AtomicUsize::new(0))),
    )
}

fn pool_root(common_dir: &Path) -> PathBuf {
    common_dir.join(TEMPLATE_POOL_DIR)
}

fn template_container_dir(common_dir: &Path, key: &str) -> PathBuf {
    pool_root(common_dir).join(key)
}

fn template_tree_dir(common_dir: &Path, key: &str) -> PathBuf {
    template_container_dir(common_dir, key).join("tree")
}

fn template_key(commit_oid: &str, fingerprint: &str) -> String {
    format!("{commit_oid}-{fingerprint}")
}

fn read_manifest(common_dir: &Path) -> PoolManifest {
    let path = pool_root(common_dir).join(POOL_MANIFEST_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return PoolManifest {
            version: 1,
            entries: Vec::new(),
        };
    };
    serde_json::from_slice(&bytes).unwrap_or(PoolManifest {
        version: 1,
        entries: Vec::new(),
    })
}

fn write_manifest(common_dir: &Path, manifest: &PoolManifest) -> Result<(), CommandError> {
    let root = pool_root(common_dir);
    fs::create_dir_all(&root).map_err(|e| {
        CommandError::from(format!(
            "Cannot create template pool '{}': {e}",
            root.display()
        ))
    })?;
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = root.join(format!(".pool-{}-{seq}.json.tmp", std::process::id()));
    let dst = root.join(POOL_MANIFEST_FILE);
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| CommandError::from(format!("Cannot serialize template pool manifest: {e}")))?;
    fs::write(&tmp, bytes).map_err(|e| {
        CommandError::from(format!(
            "Cannot write template manifest '{}': {e}",
            tmp.display()
        ))
    })?;
    if let Err(e) = fs::rename(&tmp, &dst) {
        // On Windows, rename over an existing file can fail; replace cleanly.
        let _ = fs::remove_file(&dst);
        if let Err(e2) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return Err(CommandError::from(format!(
                "Cannot commit template manifest '{}': {e} / {e2}",
                dst.display()
            )));
        }
    }
    Ok(())
}

/// Computes a deterministic 16-hex-char fingerprint covering repository checkout
/// settings that alter materialized working-tree bytes independently of commit
/// tree OIDs (`.git/info/attributes`, `core.attributesfile`, line-ending config,
/// symlinks/filemode config, and `filter.*.(smudge|process)`).
pub fn compute_config_fingerprint(repo: &Path, common_dir: &Path) -> Result<String, CommandError> {
    let mut hasher = Sha256::new();

    for key in [
        "core.autocrlf",
        "core.eol",
        "core.safecrlf",
        "core.symlinks",
        "core.filemode",
        "core.attributesfile",
    ] {
        hasher.update(key.as_bytes());
        hasher.update(b"=");
        let out = git_captured(repo, &["config", "--get", key])?;
        if out.status_code == 0 {
            let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
            hasher.update(val.as_bytes());
            if key == "core.attributesfile" && !val.is_empty() {
                let attr_path = Path::new(&val);
                if let Ok(contents) = fs::read(attr_path) {
                    hasher.update(b"|attrfile:");
                    hasher.update(&contents);
                }
            }
        }
        hasher.update(b"\0");
    }

    // `$GIT_COMMON_DIR/info/attributes` applies across all linked worktrees.
    let info_attrs = common_dir.join("info").join("attributes");
    hasher.update(b"info/attributes=");
    if let Ok(contents) = fs::read(&info_attrs) {
        hasher.update(&contents);
    }
    hasher.update(b"\0");

    // Smudge/process filters alter checked-out bytes.
    let filters = git_captured(
        repo,
        &["config", "--get-regexp", r"^filter\..*\.(smudge|process)$"],
    )?;
    if filters.status_code == 0 {
        let mut lines: Vec<&str> = std::str::from_utf8(&filters.stdout)
            .unwrap_or("")
            .lines()
            .collect();
        lines.sort_unstable();
        for line in lines {
            hasher.update(line.as_bytes());
            hasher.update(b"\n");
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Returns whether two paths reside on the same filesystem/volume.
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    let existing = |p: &Path| -> Option<PathBuf> {
        let mut cur = Some(p);
        while let Some(c) = cur {
            if c.exists() {
                return Some(c.to_path_buf());
            }
            cur = c.parent();
        }
        None
    };
    let (Some(a_ex), Some(b_ex)) = (existing(a), existing(b)) else {
        return false;
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(&a_ex), fs::metadata(&b_ex)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        let prefix = |p: &Path| -> Option<String> {
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            match canon.components().next() {
                Some(Component::Prefix(pre)) => {
                    Some(pre.as_os_str().to_string_lossy().to_ascii_lowercase())
                }
                _ => None,
            }
        };
        match (prefix(&a_ex), prefix(&b_ex)) {
            (Some(pa), Some(pb)) => pa == pb,
            _ => false,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a_ex, b_ex);
        false
    }
}

/// Checks whether the template pool CoW path can be used for a target worktree
/// on the same volume as `common_dir`.
pub(crate) fn can_use_template_pool_for_target(common_dir: &Path, target: &Path) -> bool {
    #[cfg(test)]
    if cow_clone::is_byte_copy_forced() {
        return false;
    }

    if !same_volume(common_dir, target) {
        return false;
    }

    #[cfg(test)]
    if cow_clone::is_emulated_clone() {
        return true;
    }

    let cap = cow_clone::probe_cow_capability(target);
    cap.supported
}

/// Returns true when `ref_name` is a primary base branch whose advancement
/// should refresh the cached template and retire its stale predecessor.
fn is_primary_base_ref(ref_name: Option<&str>) -> bool {
    matches!(
        ref_name,
        Some(
            "refs/heads/main"
                | "refs/heads/master"
                | "refs/heads/develop"
                | "refs/remotes/origin/main"
                | "refs/remotes/origin/master"
                | "refs/remotes/origin/develop"
        )
    )
}

fn set_container_read_only(dir: &Path, read_only: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if read_only { 0o555 } else { 0o755 };
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, read_only);
    }
}

fn remove_template_container(dir: &Path) {
    set_container_read_only(dir, false);
    let _ = fs::remove_dir_all(dir);
}

fn measure_tree(root: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_dir() {
                stack.push(entry.path());
            } else {
                files += 1;
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (bytes, files)
}

/// Materializes `commit_oid` once into `$GIT_COMMON_DIR/waylode-templates/<key>/tree`
/// using a private `GIT_INDEX_FILE`, then publishes atomically and enforces pool limits.
fn build_template(
    repo: &Path,
    common_dir: &Path,
    commit_oid: &str,
    fingerprint: &str,
    base_ref: Option<&str>,
    config: &TemplatePoolConfig,
) -> Result<TemplateLease, CommandError> {
    let key = template_key(commit_oid, fingerprint);
    let b_lock = build_lock_for(common_dir, &key);
    let _build_guard = b_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Double-check under pool lock in case another thread built it while we waited.
    {
        let p_lock = pool_lock_for(common_dir);
        let _pool_guard = p_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut manifest = read_manifest(common_dir);
        let tree_path = template_tree_dir(common_dir, &key);
        if tree_path.is_dir() {
            if let Some(entry) = manifest.entries.iter_mut().find(|e| e.key == key) {
                entry.last_used_at_ms = now_ms();
                if entry.base_ref.is_none() && base_ref.is_some() {
                    entry.base_ref = base_ref.map(str::to_string);
                }
                let _ = write_manifest(common_dir, &manifest);
                let readers = reader_counter_for(common_dir, &key);
                readers.fetch_add(1, Ordering::AcqRel);
                return Ok(TemplateLease {
                    key,
                    commit_oid: commit_oid.to_string(),
                    config_fingerprint: fingerprint.to_string(),
                    tree_path,
                    active_readers: readers,
                });
            }
        }
    }

    // Check free disk space before materializing a new template tree.
    if config.min_free_disk_bytes > 0 {
        if let crate::sysload::Reading::Value(free) = crate::sysload::free_bytes(common_dir) {
            if free < config.min_free_disk_bytes {
                return Err(CommandError::from(format!(
                    "Insufficient free disk space ({free} bytes < {} floor) to build CoW template",
                    config.min_free_disk_bytes
                )));
            }
        }
    }

    let root = pool_root(common_dir);
    fs::create_dir_all(&root).map_err(|e| {
        CommandError::from(format!(
            "Cannot create template pool root '{}': {e}",
            root.display()
        ))
    })?;

    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_dir = root.join(format!(".staging-{}-{seq}", std::process::id()));
    let staging_tree = staging_dir.join("tree");
    let staging_index = staging_dir.join("index");

    fs::create_dir_all(&staging_tree).map_err(|e| {
        CommandError::from(format!(
            "Cannot create template staging dir '{}': {e}",
            staging_tree.display()
        ))
    })?;

    let build_res = (|| -> Result<(u64, usize), CommandError> {
        let common_plain = plain_path_string(common_dir);
        let tree_plain = plain_path_string(&staging_tree);

        git_with_index(
            repo,
            &staging_index,
            &["--git-dir", &common_plain, "read-tree", commit_oid],
            &[],
        )?;
        git_with_index(
            repo,
            &staging_index,
            &[
                "--git-dir",
                &common_plain,
                "--work-tree",
                &tree_plain,
                "checkout-index",
                "-a",
                "-f",
                "-q",
            ],
            &[],
        )?;
        // Remove the temporary staging index file so the template container only holds `tree/`.
        let _ = fs::remove_file(&staging_index);
        Ok(measure_tree(&staging_tree))
    })();

    let (size_bytes, file_count) = match build_res {
        Ok(stats) => stats,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }
    };

    let final_container = template_container_dir(common_dir, &key);
    let final_tree = final_container.join("tree");

    let p_lock = pool_lock_for(common_dir);
    let _pool_guard = p_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    if final_container.exists() {
        remove_template_container(&final_container);
    }
    if let Err(e) = fs::rename(&staging_dir, &final_container) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(CommandError::from(format!(
            "Cannot publish template '{}': {e}",
            final_container.display()
        )));
    }
    set_container_read_only(&final_container, true);

    let now = now_ms();
    let mut manifest = read_manifest(common_dir);
    manifest.version = 1;
    manifest.entries.retain(|e| e.key != key);
    manifest.entries.push(TemplateEntry {
        key: key.clone(),
        commit_oid: commit_oid.to_string(),
        config_fingerprint: fingerprint.to_string(),
        created_at_ms: now,
        last_used_at_ms: now,
        size_bytes,
        file_count,
        base_ref: base_ref.map(str::to_string),
    });

    // Pin the newly built template BEFORE running eviction so it can never be evicted underneath us.
    let readers = reader_counter_for(common_dir, &key);
    readers.fetch_add(1, Ordering::AcqRel);

    // If a primary base ref advanced, retire older templates previously pinned to that base ref.
    if let Some(bref) = base_ref.filter(|r| is_primary_base_ref(Some(r))) {
        let stale_keys: Vec<String> = manifest
            .entries
            .iter()
            .filter(|e| e.key != key && e.base_ref.as_deref() == Some(bref))
            .map(|e| e.key.clone())
            .collect();
        for stale_key in stale_keys {
            evict_key_if_idle(common_dir, &mut manifest, &stale_key);
        }
    }

    enforce_limits_locked(common_dir, &mut manifest, config);
    let _ = write_manifest(common_dir, &manifest);

    Ok(TemplateLease {
        key,
        commit_oid: commit_oid.to_string(),
        config_fingerprint: fingerprint.to_string(),
        tree_path: final_tree,
        active_readers: readers,
    })
}

fn evict_key_if_idle(common_dir: &Path, manifest: &mut PoolManifest, key: &str) -> bool {
    let readers = reader_counter_for(common_dir, key);
    if readers.load(Ordering::Acquire) > 0 {
        return false;
    }
    remove_template_container(&template_container_dir(common_dir, key));
    manifest.entries.retain(|e| e.key != key);
    true
}

fn enforce_limits_locked(
    common_dir: &Path,
    manifest: &mut PoolManifest,
    config: &TemplatePoolConfig,
) -> usize {
    let mut evicted = 0usize;

    // First drop manifest entries whose on-disk tree disappeared.
    manifest
        .entries
        .retain(|e| template_tree_dir(common_dir, &e.key).is_dir());

    // Sort indices by LRU (`last_used_at_ms` ascending, then `created_at_ms` ascending).
    loop {
        let total_bytes: u64 = manifest
            .entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes));
        let over_count = manifest.entries.len() > config.max_templates_per_repo.max(1);
        let over_bytes = config.max_pool_bytes > 0 && total_bytes > config.max_pool_bytes;
        if !over_count && !over_bytes {
            break;
        }
        // Pick the least-recently-used idle entry.
        let victim = manifest
            .entries
            .iter()
            .filter(|e| reader_counter_for(common_dir, &e.key).load(Ordering::Acquire) == 0)
            .min_by_key(|e| (e.last_used_at_ms, e.created_at_ms))
            .map(|e| e.key.clone());
        let Some(victim_key) = victim else {
            break;
        };
        if evict_key_if_idle(common_dir, manifest, &victim_key) {
            evicted += 1;
        } else {
            break;
        }
    }

    // Sweep orphaned unlisted directories in `waylode-templates/` (except active `.staging-*`).
    let known: HashSet<&str> = manifest.entries.iter().map(|e| e.key.as_str()).collect();
    if let Ok(rd) = fs::read_dir(pool_root(common_dir)) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str == POOL_MANIFEST_FILE || name_str.starts_with(".staging-") {
                continue;
            }
            if !known.contains(name_str) && entry.path().is_dir() {
                let readers = reader_counter_for(common_dir, name_str);
                if readers.load(Ordering::Acquire) == 0 {
                    remove_template_container(&entry.path());
                }
            }
        }
    }

    evicted
}

/// Acquires the closest matching clean template tree for `target_oid` from the
/// repository's local template pool, warming a new template when needed.
pub fn acquire_template(
    repo: &Path,
    common_dir: &Path,
    target_oid: &str,
    base_ref: Option<&str>,
    is_existing_branch: bool,
    config: &TemplatePoolConfig,
) -> Result<TemplateLease, CommandError> {
    let fingerprint = compute_config_fingerprint(repo, common_dir)?;
    let exact_key = template_key(target_oid, &fingerprint);

    let should_rebuild_for_base_ref = is_primary_base_ref(base_ref) && !is_existing_branch;

    // Fast path: look up exact or closest matching-fingerprint entry under pool lock.
    {
        let p_lock = pool_lock_for(common_dir);
        let _pool_guard = p_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut manifest = read_manifest(common_dir);

        // 1. Exact `(target_oid, fingerprint)` match.
        if let Some(pos) = manifest
            .entries
            .iter()
            .position(|e| e.key == exact_key && template_tree_dir(common_dir, &e.key).is_dir())
        {
            manifest.entries[pos].last_used_at_ms = now_ms();
            if manifest.entries[pos].base_ref.is_none() && base_ref.is_some() {
                manifest.entries[pos].base_ref = base_ref.map(str::to_string);
            }
            let entry = manifest.entries[pos].clone();
            let _ = write_manifest(common_dir, &manifest);
            let readers = reader_counter_for(common_dir, &entry.key);
            readers.fetch_add(1, Ordering::AcqRel);
            return Ok(TemplateLease {
                tree_path: template_tree_dir(common_dir, &entry.key),
                key: entry.key,
                commit_oid: entry.commit_oid,
                config_fingerprint: entry.config_fingerprint,
                active_readers: readers,
            });
        }

        // 2. If this is NOT a primary base-ref advancement, reuse the closest
        //    existing template with matching config fingerprint so diverged
        //    branches / existing PR checkouts clone immediately and apply a
        //    `git diff-tree` incremental delta.
        if !should_rebuild_for_base_ref {
            let best_idx = manifest
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.config_fingerprint == fingerprint
                        && template_tree_dir(common_dir, &e.key).is_dir()
                })
                .max_by_key(|(_, e)| {
                    (
                        is_primary_base_ref(e.base_ref.as_deref()),
                        e.last_used_at_ms,
                    )
                })
                .map(|(i, _)| i);

            if let Some(idx) = best_idx {
                manifest.entries[idx].last_used_at_ms = now_ms();
                let entry = manifest.entries[idx].clone();
                let _ = write_manifest(common_dir, &manifest);
                let readers = reader_counter_for(common_dir, &entry.key);
                readers.fetch_add(1, Ordering::AcqRel);
                return Ok(TemplateLease {
                    tree_path: template_tree_dir(common_dir, &entry.key),
                    key: entry.key,
                    commit_oid: entry.commit_oid,
                    config_fingerprint: entry.config_fingerprint,
                    active_readers: readers,
                });
            }
        }
    }

    // Cold path or base-ref advancement: build a fresh clean template for `target_oid`.
    build_template(repo, common_dir, target_oid, &fingerprint, base_ref, config)
}

/// Explicitly pre-warms a template for `commit_oid` in `repo`.
pub fn prewarm_template(
    repo: &Path,
    commit_oid: &str,
    base_ref: Option<&str>,
    config: &TemplatePoolConfig,
) -> Result<TemplateLease, CommandError> {
    let common_dir = crate::engine::git_cli::resolve_git_common_dir(repo)?;
    let fingerprint = compute_config_fingerprint(repo, &common_dir)?;
    build_template(
        repo,
        &common_dir,
        commit_oid,
        &fingerprint,
        base_ref,
        config,
    )
}

/// Lists currently cached template entries for `repo`.
pub fn list_templates_for_repo(repo: &Path) -> Result<Vec<TemplateEntry>, CommandError> {
    let common_dir = crate::engine::git_cli::resolve_git_common_dir(repo)?;
    let p_lock = pool_lock_for(&common_dir);
    let _pool_guard = p_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(read_manifest(&common_dir).entries)
}

/// Prunes stale templates for `repo`: removes entries whose config fingerprint
/// no longer matches current repo settings or whose `base_ref` has moved to a
/// different commit OID, and enforces pool caps.
pub fn prune_stale_templates_for_repo(
    repo: &Path,
    config: &TemplatePoolConfig,
) -> Result<usize, CommandError> {
    let common_dir = crate::engine::git_cli::resolve_git_common_dir(repo)?;
    let current_fp = compute_config_fingerprint(repo, &common_dir).ok();

    let p_lock = pool_lock_for(&common_dir);
    let _pool_guard = p_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut manifest = read_manifest(&common_dir);
    let mut removed = 0usize;

    let stale_keys: Vec<String> = manifest
        .entries
        .iter()
        .filter(|e| {
            if let Some(ref fp) = current_fp {
                if &e.config_fingerprint != fp {
                    return true;
                }
            }
            if let Some(ref bref) = e.base_ref {
                if let Ok(out) = git_captured(repo, &["rev-parse", "--verify", bref]) {
                    if out.status_code == 0 {
                        let current_oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        if !current_oid.is_empty() && current_oid != e.commit_oid {
                            return true;
                        }
                    }
                }
            }
            false
        })
        .map(|e| e.key.clone())
        .collect();

    for key in stale_keys {
        if evict_key_if_idle(&common_dir, &mut manifest, &key) {
            removed += 1;
        }
    }

    removed += enforce_limits_locked(&common_dir, &mut manifest, config);
    let _ = write_manifest(&common_dir, &manifest);
    Ok(removed)
}

/// Best-effort stale template pruning triggered on repository close.
pub fn prune_stale_templates_best_effort(repo_path: &str) {
    let Ok(repo) = crate::engine::git_cli::validate_repo(repo_path) else {
        return;
    };
    let _ = prune_stale_templates_for_repo(&repo, &TemplatePoolConfig::default());
}

/// Evicts all idle templates for `repo`.
pub fn evict_all_templates_for_repo(repo: &Path) -> Result<usize, CommandError> {
    let common_dir = crate::engine::git_cli::resolve_git_common_dir(repo)?;
    let p_lock = pool_lock_for(&common_dir);
    let _pool_guard = p_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut manifest = read_manifest(&common_dir);
    let keys: Vec<String> = manifest.entries.iter().map(|e| e.key.clone()).collect();
    let mut removed = 0usize;
    for key in keys {
        if evict_key_if_idle(&common_dir, &mut manifest, &key) {
            removed += 1;
        }
    }
    let _ = write_manifest(&common_dir, &manifest);
    Ok(removed)
}

/// Returns true if a repository-relative path `rel` belongs to a Git `--cone`
/// sparse checkout with `cone_dirs`:
/// - Any root-level file (no `/`) is included.
/// - Any immediate file inside an ancestor directory of a cone dir is included.
/// - Any file recursively inside any `cone_dir` is included.
pub fn path_in_sparse_cone(rel: &str, cone_dirs: &[String]) -> bool {
    let rel = rel.trim_start_matches('/');
    let Some((dir, _)) = rel.rsplit_once('/') else {
        return true;
    };
    for cone in cone_dirs {
        let cone = cone.trim_matches('/');
        if cone.is_empty() {
            return true;
        }
        if dir == cone
            || dir.starts_with(&format!("{cone}/"))
            || cone.starts_with(&format!("{dir}/"))
        {
            return true;
        }
    }
    false
}

/// Returns true if directory `dir_rel` is an ancestor of (or inside) any cone dir.
fn dir_should_descend_for_cone(dir_rel: &str, cone_dirs: &[String]) -> bool {
    let dir_rel = dir_rel.trim_matches('/');
    if dir_rel.is_empty() {
        return true;
    }
    for cone in cone_dirs {
        let cone = cone.trim_matches('/');
        if cone.is_empty()
            || dir_rel == cone
            || dir_rel.starts_with(&format!("{cone}/"))
            || cone.starts_with(&format!("{dir_rel}/"))
        {
            return true;
        }
    }
    false
}

/// Returns true if directory `dir_rel` is completely inside one of `cone_dirs`
/// (so on macOS it can be cloned in one directory-level `clonefile` call).
#[cfg(target_os = "macos")]
fn dir_is_full_cone_subtree(dir_rel: &str, cone_dirs: &[String]) -> bool {
    let dir_rel = dir_rel.trim_matches('/');
    cone_dirs.iter().any(|cone| {
        let cone = cone.trim_matches('/');
        !cone.is_empty() && (dir_rel == cone || dir_rel.starts_with(&format!("{cone}/")))
    })
}

/// Clones a full template tree into an empty worktree directory `target`
/// (preserving `target/.git`).
///
/// - macOS: clones each top-level entry (including whole subdirectories) via
///   directory-level `clonefile(2)`.
/// - Linux & Windows: walks the template directory structure and clones regular
///   files in parallel via Rayon + `cow_clone::clone_primitive`.
pub fn clone_template_tree_into_worktree(
    template_tree: &Path,
    target: &Path,
) -> Result<CloneTreeStats, CommandError> {
    #[cfg(target_os = "macos")]
    {
        if !cow_clone::is_byte_copy_forced() {
            let mut stats = CloneTreeStats::default();
            let rd = fs::read_dir(template_tree).map_err(|e| {
                CommandError::from(format!(
                    "Cannot read template tree '{}': {e}",
                    template_tree.display()
                ))
            })?;
            for entry in rd {
                let entry = entry.map_err(|e| {
                    CommandError::from(format!(
                        "Cannot list template tree '{}': {e}",
                        template_tree.display()
                    ))
                })?;
                let name = entry.file_name();
                if name == ".git" {
                    continue;
                }
                let src = entry.path();
                let dst = target.join(&name);
                if cow_clone::clone_entry_macos(&src, &dst) {
                    stats.cloned_entries += 1;
                } else {
                    return Err(CommandError::from(format!(
                        "macOS clonefile failed for '{}'",
                        src.display()
                    )));
                }
            }
            return Ok(stats);
        }
    }

    clone_template_walk_parallel(template_tree, target, None)
}

/// Clones only the `--cone` sparse subset (root files, ancestor immediate files,
/// and `cone_dirs` subtrees) from `template_tree` into `target`.
pub fn clone_template_sparse_cone(
    template_tree: &Path,
    target: &Path,
    cone_dirs: &[String],
) -> Result<CloneTreeStats, CommandError> {
    #[cfg(target_os = "macos")]
    {
        if !cow_clone::is_byte_copy_forced() {
            return clone_sparse_macos(template_tree, target, cone_dirs);
        }
    }

    clone_template_walk_parallel(template_tree, target, Some(cone_dirs))
}

#[cfg(target_os = "macos")]
fn clone_sparse_macos(
    template_tree: &Path,
    target: &Path,
    cone_dirs: &[String],
) -> Result<CloneTreeStats, CommandError> {
    let mut stats = CloneTreeStats::default();
    let mut stack: Vec<(PathBuf, PathBuf, String)> = vec![(
        template_tree.to_path_buf(),
        target.to_path_buf(),
        String::new(),
    )];

    while let Some((src_dir, dst_dir, rel_dir)) = stack.pop() {
        let rd = fs::read_dir(&src_dir)
            .map_err(|e| CommandError::from(format!("Cannot read '{}': {e}", src_dir.display())))?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                CommandError::from(format!("Cannot list '{}': {e}", src_dir.display()))
            })?;
            let name = entry.file_name();
            if rel_dir.is_empty() && name == ".git" {
                continue;
            }
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let rel_path = if rel_dir.is_empty() {
                name_str.to_string()
            } else {
                format!("{rel_dir}/{name_str}")
            };
            let src = entry.path();
            let dst = dst_dir.join(&name);
            let meta = fs::symlink_metadata(&src)
                .map_err(|e| CommandError::from(format!("Cannot stat '{}': {e}", src.display())))?;
            if meta.file_type().is_dir() {
                if dir_is_full_cone_subtree(&rel_path, cone_dirs) {
                    if cow_clone::clone_entry_macos(&src, &dst) {
                        stats.cloned_entries += 1;
                    } else {
                        return Err(CommandError::from(format!(
                            "macOS clonefile failed for sparse cone '{}'",
                            src.display()
                        )));
                    }
                } else if dir_should_descend_for_cone(&rel_path, cone_dirs) {
                    fs::create_dir_all(&dst).map_err(|e| {
                        CommandError::from(format!("Cannot create '{}': {e}", dst.display()))
                    })?;
                    stack.push((src, dst, rel_path));
                }
            } else if path_in_sparse_cone(&rel_path, cone_dirs) {
                if cow_clone::clone_entry_macos(&src, &dst) {
                    stats.cloned_entries += 1;
                } else {
                    stats.fallback_paths.push(rel_path);
                }
            }
        }
    }
    Ok(stats)
}

#[derive(Debug)]
enum WalkEntry {
    File {
        src: PathBuf,
        dst: PathBuf,
        rel: String,
    },
    Symlink {
        src: PathBuf,
        dst: PathBuf,
        rel: String,
    },
}

fn clone_template_walk_parallel(
    template_tree: &Path,
    target: &Path,
    cone_dirs: Option<&[String]>,
) -> Result<CloneTreeStats, CommandError> {
    let mut dirs_to_create: Vec<PathBuf> = Vec::new();
    let mut items: Vec<WalkEntry> = Vec::new();
    let mut stack: Vec<(PathBuf, PathBuf, String)> = vec![(
        template_tree.to_path_buf(),
        target.to_path_buf(),
        String::new(),
    )];

    while let Some((src_dir, dst_dir, rel_dir)) = stack.pop() {
        let rd = fs::read_dir(&src_dir)
            .map_err(|e| CommandError::from(format!("Cannot read '{}': {e}", src_dir.display())))?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                CommandError::from(format!("Cannot list '{}': {e}", src_dir.display()))
            })?;
            let name = entry.file_name();
            if rel_dir.is_empty() && name == ".git" {
                continue;
            }
            let rel_path = match name.to_str() {
                Some(s) if rel_dir.is_empty() => s.to_string(),
                Some(s) => format!("{rel_dir}/{s}"),
                None => continue,
            };
            let src = entry.path();
            let dst = dst_dir.join(&name);
            let meta = fs::symlink_metadata(&src)
                .map_err(|e| CommandError::from(format!("Cannot stat '{}': {e}", src.display())))?;
            let ft = meta.file_type();
            if ft.is_dir() {
                if cone_dirs.is_none_or(|cones| dir_should_descend_for_cone(&rel_path, cones)) {
                    dirs_to_create.push(dst.clone());
                    stack.push((src, dst, rel_path));
                }
            } else if cone_dirs.is_none_or(|cones| path_in_sparse_cone(&rel_path, cones)) {
                if ft.is_symlink() {
                    items.push(WalkEntry::Symlink {
                        src,
                        dst,
                        rel: rel_path,
                    });
                } else if ft.is_file() {
                    items.push(WalkEntry::File {
                        src,
                        dst,
                        rel: rel_path,
                    });
                }
            }
        }
    }

    for dir in &dirs_to_create {
        fs::create_dir_all(dir)
            .map_err(|e| CommandError::from(format!("Cannot create '{}': {e}", dir.display())))?;
    }

    // Capture thread-local test flags on the caller thread before dispatching to Rayon.
    #[cfg(test)]
    let emulate = cow_clone::is_emulated_clone();
    #[cfg(not(test))]
    let emulate = false;

    let results: Vec<Result<bool, String>> = items
        .par_iter()
        .map(|item| match item {
            WalkEntry::File { src, dst, rel } => {
                if clone_one_file(src, dst, emulate) {
                    Ok(true)
                } else {
                    Err(rel.clone())
                }
            }
            WalkEntry::Symlink { src, dst, rel } => {
                if clone_one_symlink(src, dst) {
                    Ok(true)
                } else {
                    Err(rel.clone())
                }
            }
        })
        .collect();

    let mut stats = CloneTreeStats::default();
    for res in results {
        match res {
            Ok(_) => stats.cloned_entries += 1,
            Err(rel) => stats.fallback_paths.push(rel),
        }
    }
    Ok(stats)
}

fn clone_one_file(src: &Path, dst: &Path, emulate: bool) -> bool {
    if cow_clone::clone_primitive(src, dst) {
        return true;
    }
    if emulate && fs::copy(src, dst).is_ok() {
        if let Ok(meta) = fs::metadata(src) {
            let _ = fs::set_permissions(dst, meta.permissions());
            if let Ok(mtime) = meta.modified() {
                if let Ok(file) = fs::File::options().write(true).open(dst) {
                    let _ = file.set_modified(mtime);
                }
            }
        }
        return true;
    }
    false
}

#[cfg(unix)]
fn clone_one_symlink(src: &Path, dst: &Path) -> bool {
    match fs::read_link(src) {
        Ok(target) => std::os::unix::fs::symlink(target, dst).is_ok(),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn clone_one_symlink(_src: &Path, _dst: &Path) -> bool {
    // Let `git checkout-index` materialize symlinks on non-Unix platforms.
    false
}

/// Parses `git diff-tree -r -z --no-renames <from> <to>` output.
///
/// Format: `:<old_mode> <new_mode> <old_oid> <new_oid> <status>\0<path>\0`
pub fn parse_diff_tree_z(raw: &[u8]) -> Vec<DeltaChange> {
    let mut changes = Vec::new();
    let fields: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut i = 0usize;
    while i + 1 < fields.len() {
        let header = fields[i];
        let path_bytes = fields[i + 1];
        i += 2;
        if header.is_empty() || path_bytes.is_empty() {
            continue;
        }
        let Ok(header_str) = std::str::from_utf8(header) else {
            continue;
        };
        let Ok(path_str) = std::str::from_utf8(path_bytes) else {
            continue;
        };
        let trimmed = header_str.strip_prefix(':').unwrap_or(header_str);
        let mut parts = trimmed.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(_old_oid), Some(_new_oid), Some(status_str)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let Some(status) = status_str.chars().next() else {
            continue;
        };
        changes.push(DeltaChange {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            status,
            path: path_str.to_string(),
        });
    }
    changes
}

fn remove_path_and_empty_parents(worktree_root: &Path, rel: &str) {
    let full = worktree_root.join(rel);
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if meta.file_type().is_dir() {
            let _ = fs::remove_dir_all(&full);
        } else {
            let _ = fs::remove_file(&full);
        }
    }
    let mut cur = full.parent();
    while let Some(parent) = cur {
        if parent == worktree_root || !parent.starts_with(worktree_root) {
            break;
        }
        if fs::remove_dir(parent).is_err() {
            break;
        }
        cur = parent.parent();
    }
}

fn checkout_index_chunked_z(target: &Path, paths: &[String]) -> Result<(), CommandError> {
    if paths.is_empty() {
        return Ok(());
    }
    for chunk in paths.chunks(CHECKOUT_INDEX_CHUNK_SIZE) {
        let mut stdin = Vec::with_capacity(chunk.iter().map(|p| p.len() + 1).sum());
        for rel in chunk {
            stdin.extend_from_slice(rel.as_bytes());
            stdin.push(0);
        }
        git_with_stdin(
            target,
            &["checkout-index", "-f", "-q", "--stdin", "-z"],
            &stdin,
        )?;
    }
    Ok(())
}

/// Applies the exact commit delta between `template_oid` and `head_oid` to a
/// worktree cloned from a template, without a 512-file full-checkout cliff.
///
/// - Populates the worktree index with `git read-tree HEAD` (and reapplies
///   sparse-checkout `SKIP_WORKTREE` bits when `sparse_cone.is_some()`).
/// - Computes exact changed paths via `git diff-tree -r -z --no-renames`.
/// - Skips `160000` gitlinks so `.gitmodules` repositories work cleanly.
/// - Deletes removed paths first, then materializes added/modified paths via
///   chunked `git checkout-index -f -q --stdin -z`.
/// - Refreshes the index stat cache and heals any drifted paths reported by
///   `git diff-files --name-only -z`.
pub fn apply_incremental_delta(
    target: &Path,
    template_oid: &str,
    head_oid: &str,
    sparse_cone: Option<&[String]>,
    fallback_paths: &[String],
) -> Result<DeltaStats, CommandError> {
    let mut stats = DeltaStats::default();

    git_text(target, &["read-tree", "HEAD"])?;
    if sparse_cone.is_some() {
        git_text(target, &["sparse-checkout", "reapply"])?;
    }

    let mut materialize: Vec<String> = Vec::new();
    let mut materialize_seen: HashSet<String> = HashSet::new();

    for rel in fallback_paths {
        if sparse_cone.is_none_or(|cones| path_in_sparse_cone(rel, cones))
            && materialize_seen.insert(rel.clone())
        {
            materialize.push(rel.clone());
        }
    }

    if template_oid != head_oid {
        let diff_out = git_captured(
            target,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                template_oid,
                head_oid,
            ],
        )?;
        if diff_out.status_code != 0 {
            return Err(CommandError::from(format!(
                "git diff-tree failed (exit {})",
                diff_out.status_code
            )));
        }

        let changes = parse_diff_tree_z(&diff_out.stdout);

        // Pass 1: process deletions and type-change removals before creating new paths.
        for change in &changes {
            if let Some(cones) = sparse_cone {
                if !path_in_sparse_cone(&change.path, cones) {
                    continue;
                }
            }
            if change.old_mode == "160000" && change.new_mode == "160000" {
                stats.skipped_gitlinks += 1;
                continue;
            }
            match change.status {
                'D' => {
                    remove_path_and_empty_parents(target, &change.path);
                    stats.deleted_paths += 1;
                }
                'T' => {
                    remove_path_and_empty_parents(target, &change.path);
                }
                _ => {}
            }
        }

        // Pass 2: collect added/modified/type-changed paths to materialize via `checkout-index`.
        for change in changes {
            if let Some(cones) = sparse_cone {
                if !path_in_sparse_cone(&change.path, cones) {
                    continue;
                }
            }
            if change.old_mode == "160000" && change.new_mode == "160000" {
                continue;
            }
            if change.status == 'D' {
                continue;
            }
            if change.new_mode == "160000" {
                // Submodule gitlink: ensure empty mount directory exists, skip checkout-index.
                let _ = fs::create_dir_all(target.join(&change.path));
                stats.skipped_gitlinks += 1;
                continue;
            }
            if materialize_seen.insert(change.path.clone()) {
                materialize.push(change.path);
            }
        }
    }

    stats.materialized_paths = materialize.len();
    checkout_index_chunked_z(target, &materialize)?;

    let _ = git_captured(target, &["update-index", "-q", "--refresh"]);
    let drifted = git_captured(target, &["diff-files", "--name-only", "-z"])?;
    if drifted.status_code == 0 && !drifted.stdout.is_empty() {
        let mut heal_paths = Vec::new();
        for raw in drifted.stdout.split(|&b| b == 0) {
            if !raw.is_empty() {
                if let Ok(rel) = std::str::from_utf8(raw) {
                    if sparse_cone.is_none_or(|cones| path_in_sparse_cone(rel, cones)) {
                        heal_paths.push(rel.to_string());
                    }
                }
            }
        }
        if !heal_paths.is_empty() {
            stats.healed_paths = heal_paths.len();
            checkout_index_chunked_z(target, &heal_paths)?;
            let _ = git_captured(target, &["update-index", "-q", "--refresh"]);
        }
    }

    Ok(stats)
}

fn plain_path_string(p: &Path) -> String {
    let raw = p.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{stripped}");
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    raw.into_owned()
}
