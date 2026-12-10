//! Shared inspection, full byte accounting, and lock-safe LRU pruning for the
//! `<git-common-dir>/gitpulse/build-cache/` compiler cache.
//!
//! Both `waylode-worktree` (`cache-stats --prune` and `waylode-rustc`) and
//! Waylode's global storage hygiene / MCP control plane share this module so
//! cache accounting, advisory locking, and eviction policy stay identical across
//! every caller.
//!
//! Concurrency contract:
//! - `waylode-rustc` acquires a shared advisory lock (`LOCK_SH`) on
//!   `<cache_dir>/.cache.lock` via [`acquire_shared_lock`] around cache
//!   restores and stores.
//! - Pruners acquire a non-blocking exclusive advisory lock (`LOCK_EX | LOCK_NB`)
//!   on `<cache_dir>/.cache.lock` via [`try_acquire_exclusive_lock`]. If any
//!   `waylode-rustc` process holds `LOCK_SH`, pruning skips cleanly with
//!   `BuildCacheReport::locked == true` rather than blocking or racing an
//!   active build.
//! - Automated hygiene runs additionally enforce a modification-time grace
//!   window ([`DEFAULT_MODIFICATION_GRACE`]) so recently touched entries are
//!   never evicted.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Subdirectory inside `<git-common-dir>` where the shared compiler cache lives.
pub const BUILD_CACHE_SUBDIR: &str = "gitpulse/build-cache";

/// Default maximum cache size (4 GiB) when no explicit cap is provided.
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Maximum size of a single JSON manifest or state file read from the cache (4 MiB).
pub const MAX_JSON_STATE_BYTES: u64 = 4 * 1024 * 1024;

/// Default modification-time grace window for automated hygiene pruning so
/// entries written moments ago are never evicted.
pub const DEFAULT_MODIFICATION_GRACE: Duration = Duration::from_secs(60);

/// Advisory reader-writer lock file inside `<cache_dir>`.
pub const CACHE_LOCK_FILE: &str = ".cache.lock";

/// Persistent hit/miss counter file inside `<cache_dir>`.
pub const STATS_FILE: &str = "stats.json";

/// Lock file serializing updates to `stats.json`.
pub const STATS_LOCK_FILE: &str = ".stats.lock";

/// Eviction target numerator/denominator (80% of the configured byte cap).
const PRUNE_TARGET_NUM: u64 = 4;
const PRUNE_TARGET_DEN: u64 = 5;

/// Persistent hit/miss/reflink counters stored in `<cache_dir>/stats.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildCacheCounters {
    pub hits: u64,
    pub zero_copy_hits: u64,
    pub misses: u64,
    pub passthroughs: u64,
    pub probes: u64,
    pub stage2_invalidations: u64,
    pub bytes_saved: u64,
    pub bytes_stored: u64,
    /// Successful compiles whose outputs were NOT cached (a dependency changed while
    /// rustc ran, a file could not be hashed, the manifest would exceed the read cap,
    /// ...). Counted so a refused store never reads like a normal miss.
    #[serde(default)]
    pub store_failures: u64,
    /// Cache entries that were found but could not be used: unreadable or corrupt
    /// manifest, a name or digest that is not a plain value, a missing blob, a blob
    /// whose content does not match its digest.
    #[serde(default)]
    pub restore_failures: u64,
    /// Times an unreadable `stats.json` was moved aside and the counters restarted.
    #[serde(default)]
    pub stats_resets: u64,
}

/// Full build-cache inspection and optional pruning report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildCacheReport {
    pub cache_dir: String,
    pub counters: BuildCacheCounters,
    pub blob_count: usize,
    pub manifest_count: usize,
    pub total_blob_bytes: u64,
    #[serde(default)]
    pub total_manifest_bytes: u64,
    #[serde(default)]
    pub stale_tmp_count: usize,
    #[serde(default)]
    pub stale_tmp_bytes: u64,
    /// Total accounted bytes across `blobs/`, `direct/` manifests, and stale
    /// `.gp-tmp-*` staging files.
    #[serde(default)]
    pub total_bytes: u64,
    /// Bytes above the 80% target when `total_bytes` exceeds the configured cap,
    /// or `0` when within cap (or after pruning).
    #[serde(default)]
    pub reclaimable_bytes: u64,
    pub pruned_blobs: usize,
    pub pruned_manifests: usize,
    #[serde(default)]
    pub pruned_tmp_files: usize,
    pub pruned_bytes: u64,
    /// True when pruning was skipped because an active `waylode-rustc` process
    /// held a shared lock on `.cache.lock`.
    #[serde(default)]
    pub locked: bool,
}

/// Options governing cache inspection and pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneOptions {
    /// Maximum allowed total bytes before pruning triggers. When exceeded, LRU
    /// entries are evicted down to 80% of this cap.
    pub max_bytes: u64,
    /// Entries modified within this duration of `now` (or with a future mtime)
    /// are protected from eviction.
    pub grace_window: Duration,
}

impl PruneOptions {
    /// Options for automated background / scheduled hygiene runs (enforces the
    /// default modification-time grace window).
    pub fn for_hygiene(max_bytes: u64) -> Self {
        Self {
            max_bytes,
            grace_window: DEFAULT_MODIFICATION_GRACE,
        }
    }

    /// Options for explicit manual / CLI / MCP prune invocations (relying on
    /// the non-blocking exclusive advisory lock against active `waylode-rustc`
    /// builds, without delaying eviction of freshly written idle entries).
    pub fn manual(max_bytes: u64) -> Self {
        Self {
            max_bytes,
            grace_window: Duration::ZERO,
        }
    }
}

/// Held advisory lock on `<cache_dir>/.cache.lock`.
///
/// Explicitly unlocks on drop so a duplicated descriptor after fork cannot keep
/// the kernel lock alive past the guard's lifetime.
pub struct BuildCacheLockGuard(File);

impl Drop for BuildCacheLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn open_cache_lock_file(cache_dir: &Path, create_dir: bool) -> Result<File, String> {
    if create_dir {
        fs::create_dir_all(cache_dir)
            .map_err(|e| format!("cannot create build-cache dir {}: {e}", cache_dir.display()))?;
    }
    super::hygiene::tree::no_symlinks(cache_dir)?;
    let lock_path = cache_dir.join(CACHE_LOCK_FILE);
    if lock_path.try_exists().map_err(|e| e.to_string())? {
        super::hygiene::tree::no_symlinks(&lock_path)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| format!("cannot open cache lock {}: {e}", lock_path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!(
            "build-cache lock {} is not a regular file",
            lock_path.display()
        ));
    }
    Ok(file)
}

/// Acquires a shared advisory lock (`LOCK_SH`) on `<cache_dir>/.cache.lock`.
///
/// Multiple `waylode-rustc` processes may hold this lock concurrently while
/// restoring or storing cache entries, preventing a concurrent pruner from
/// evicting files underneath an active build.
pub fn acquire_shared_lock(cache_dir: &Path) -> Result<BuildCacheLockGuard, String> {
    let file = open_cache_lock_file(cache_dir, true)?;
    file.lock_shared()
        .map_err(|e| format!("cannot acquire shared build-cache lock: {e}"))?;
    Ok(BuildCacheLockGuard(file))
}

/// Attempts to acquire a non-blocking exclusive advisory lock (`LOCK_EX | LOCK_NB`)
/// on `<cache_dir>/.cache.lock`.
///
/// Returns `Ok(None)` when another process currently holds a shared or exclusive
/// lock (e.g., an active `waylode-rustc` build), allowing the pruner to skip
/// this cache cleanly without blocking or failing.
pub fn try_acquire_exclusive_lock(cache_dir: &Path) -> Result<Option<BuildCacheLockGuard>, String> {
    let file = open_cache_lock_file(cache_dir, false)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(BuildCacheLockGuard(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(format!(
            "cannot acquire exclusive build-cache lock {}: {e}",
            cache_dir.display()
        )),
    }
}

/// Resolves `<git-common-dir>/gitpulse/build-cache` directly from Git metadata
/// (in-process, without spawning `git` or consulting process environment
/// overrides).
pub fn resolve_repo_build_cache_dir(repo_or_worktree: &Path) -> Result<PathBuf, String> {
    let common = crate::engine::git_cli::resolve_git_common_dir(repo_or_worktree)
        .map_err(|e| e.into_message())?;
    let canonical_common = crate::engine::process::canonicalize_plain(&common).unwrap_or(common);
    Ok(BUILD_CACHE_SUBDIR
        .split('/')
        .fold(canonical_common, |acc, part| acc.join(part)))
}

struct StatsLockGuard {
    lock_path: PathBuf,
}

impl Drop for StatsLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn acquire_stats_lock(cache_dir: &Path) -> Option<StatsLockGuard> {
    if !cache_dir.is_dir() {
        return None;
    }
    let lock_path = cache_dir.join(STATS_LOCK_FILE);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut sleep_ms = 1u64;
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let _ = write!(f, "{}", std::process::id());
                return Some(StatsLockGuard { lock_path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::symlink_metadata(&lock_path) {
                    if let Ok(modified) = meta.modified() {
                        if modified.elapsed().unwrap_or_default() > Duration::from_secs(10) {
                            let _ = fs::remove_file(&lock_path);
                            continue;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(sleep_ms));
                sleep_ms = (sleep_ms * 2).min(20);
            }
            Err(_) => return None,
        }
    }
}

fn read_json_bounded<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T, String> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("cannot open {}: {e}", path.display())),
    };
    let mut buf = Vec::new();
    file.take(MAX_JSON_STATE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if buf.len() as u64 > MAX_JSON_STATE_BYTES {
        return Err(format!(
            "{} exceeds {} byte safety cap",
            path.display(),
            MAX_JSON_STATE_BYTES
        ));
    }
    if buf.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&buf).map_err(|e| format!("corrupt JSON in {}: {e}", path.display()))
}

/// Minimal subset of `DirectManifest` needed for cascade manifest pruning.
#[derive(Debug, Deserialize)]
struct ManifestArtifactsOnly {
    #[serde(default)]
    artifacts: Vec<ManifestArtifactRef>,
}

#[derive(Debug, Deserialize)]
struct ManifestArtifactRef {
    blob_blake3: String,
}

fn read_manifest_blob_hashes(path: &Path) -> Result<Option<Vec<String>>, String> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut buf = Vec::new();
    file.take(MAX_JSON_STATE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX_JSON_STATE_BYTES || buf.is_empty() {
        return Err("invalid manifest size".to_string());
    }
    let parsed: ManifestArtifactsOnly =
        serde_json::from_slice(&buf).map_err(|e| format!("corrupt manifest JSON: {e}"))?;
    Ok(Some(
        parsed
            .artifacts
            .into_iter()
            .map(|a| a.blob_blake3)
            .collect(),
    ))
}

fn is_staging_tmp_name(name: &str) -> bool {
    name.contains(".gp-tmp-")
}

fn within_grace_window(mtime: SystemTime, now: SystemTime, grace: Duration) -> bool {
    if grace.is_zero() {
        return false;
    }
    match now.duration_since(mtime) {
        Ok(age) => age < grace,
        // Future mtime (clock skew or concurrent write): stay conservative and protect it.
        Err(_) => true,
    }
}

fn prune_target_bytes(limit: u64) -> u64 {
    limit.saturating_mul(PRUNE_TARGET_NUM) / PRUNE_TARGET_DEN
}

/// Reads current build-cache statistics (and optionally prunes entries exceeding
/// `max_bytes` down to an 80% target).
///
/// Uses [`PruneOptions::manual`] (`grace_window = 0`) and acquires a non-blocking
/// exclusive advisory lock when `prune` is true.
pub fn inspect_or_prune_cache(
    cache_dir: &Path,
    prune: bool,
    max_bytes: Option<u64>,
) -> Result<BuildCacheReport, String> {
    let limit = max_bytes.unwrap_or(DEFAULT_MAX_CACHE_BYTES);
    let cancel = AtomicBool::new(false);
    inspect_or_prune_cache_with_options(cache_dir, prune, PruneOptions::manual(limit), &cancel)
}

/// Reads current build-cache statistics and optionally prunes oversized caches
/// under non-blocking `LOCK_EX | LOCK_NB` with configurable grace window and
/// cooperative cancellation.
pub fn inspect_or_prune_cache_with_options(
    cache_dir: &Path,
    prune: bool,
    options: PruneOptions,
    cancel: &AtomicBool,
) -> Result<BuildCacheReport, String> {
    if !cache_dir.exists() {
        return Ok(BuildCacheReport {
            cache_dir: cache_dir.to_string_lossy().into_owned(),
            counters: BuildCacheCounters::default(),
            blob_count: 0,
            manifest_count: 0,
            total_blob_bytes: 0,
            total_manifest_bytes: 0,
            stale_tmp_count: 0,
            stale_tmp_bytes: 0,
            total_bytes: 0,
            reclaimable_bytes: 0,
            pruned_blobs: 0,
            pruned_manifests: 0,
            pruned_tmp_files: 0,
            pruned_bytes: 0,
            locked: false,
        });
    }
    super::hygiene::tree::no_symlinks(cache_dir)?;
    let meta = fs::symlink_metadata(cache_dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!(
            "build-cache path {} is not a directory",
            cache_dir.display()
        ));
    }

    // When pruning, take the non-blocking exclusive advisory lock FIRST so we
    // never race with `waylode-rustc` restores or stores. If an active build
    // holds LOCK_SH, still return an accurate read-only report with `locked: true`.
    let exclusive_lock = if prune {
        try_acquire_exclusive_lock(cache_dir)?
    } else {
        None
    };
    let locked = prune && exclusive_lock.is_none();

    let _stats_guard = acquire_stats_lock(cache_dir);
    let counters: BuildCacheCounters = read_json_bounded(&cache_dir.join(STATS_FILE))?;

    let mut blobs: Vec<(PathBuf, String, u64, SystemTime)> = Vec::new();
    let mut manifests: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut staging_tmps: Vec<(PathBuf, u64, SystemTime)> = Vec::new();

    // Scan top-level `<cache_dir>` for orphaned `.gp-tmp-*` files.
    if let Ok(entries) = fs::read_dir(cache_dir) {
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return Err("Build-cache scan cancelled".into());
            }
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !is_staging_tmp_name(name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            staging_tmps.push((path, meta.len(), mtime));
        }
    }

    // Scan `blobs/<shard>/` for blobs and `.gp-tmp-*` staging files.
    let blobs_root = cache_dir.join("blobs");
    if let Ok(meta) = fs::symlink_metadata(&blobs_root) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            for shard in fs::read_dir(&blobs_root).map_err(|e| e.to_string())? {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Build-cache scan cancelled".into());
                }
                let shard = shard.map_err(|e| e.to_string())?;
                let shard_path = shard.path();
                let Ok(shard_meta) = fs::symlink_metadata(&shard_path) else {
                    continue;
                };
                if shard_meta.file_type().is_symlink() || !shard_meta.is_dir() {
                    continue;
                }
                for entry in fs::read_dir(&shard_path).map_err(|e| e.to_string())? {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Build-cache scan cancelled".into());
                    }
                    let entry = entry.map_err(|e| e.to_string())?;
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|s| s.to_str()).map(str::to_owned)
                    else {
                        continue;
                    };
                    let Ok(emeta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if emeta.file_type().is_symlink() || !emeta.is_file() {
                        continue;
                    }
                    let mtime = emeta.modified().unwrap_or(UNIX_EPOCH);
                    if is_staging_tmp_name(&name) {
                        staging_tmps.push((path, emeta.len(), mtime));
                    } else if !name.starts_with('.') {
                        blobs.push((path, name, emeta.len(), mtime));
                    }
                }
            }
        }
    }

    // Scan `direct/<shard>/` for manifests and `.gp-tmp-*` staging files.
    let direct_root = cache_dir.join("direct");
    if let Ok(meta) = fs::symlink_metadata(&direct_root) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            for shard in fs::read_dir(&direct_root).map_err(|e| e.to_string())? {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Build-cache scan cancelled".into());
                }
                let shard = shard.map_err(|e| e.to_string())?;
                let shard_path = shard.path();
                let Ok(shard_meta) = fs::symlink_metadata(&shard_path) else {
                    continue;
                };
                if shard_meta.file_type().is_symlink() || !shard_meta.is_dir() {
                    continue;
                }
                for entry in fs::read_dir(&shard_path).map_err(|e| e.to_string())? {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Build-cache scan cancelled".into());
                    }
                    let entry = entry.map_err(|e| e.to_string())?;
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Ok(emeta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if emeta.file_type().is_symlink() || !emeta.is_file() {
                        continue;
                    }
                    let mtime = emeta.modified().unwrap_or(UNIX_EPOCH);
                    if is_staging_tmp_name(name) {
                        staging_tmps.push((path, emeta.len(), mtime));
                    } else if path.extension().and_then(|s| s.to_str()) == Some("json")
                        && !name.starts_with('.')
                    {
                        manifests.push((path, emeta.len(), mtime));
                    }
                }
            }
        }
    }

    let now = SystemTime::now();
    // Stale `.gp-tmp-*` files are those outside the grace window.
    let mut stale_tmps: Vec<(PathBuf, u64, SystemTime)> = staging_tmps
        .into_iter()
        .filter(|(_, _, mtime)| !within_grace_window(*mtime, now, options.grace_window))
        .collect();

    let mut total_blob_bytes: u64 = blobs.iter().map(|(_, _, sz, _)| *sz).sum();
    let mut total_manifest_bytes: u64 = manifests.iter().map(|(_, sz, _)| *sz).sum();
    let mut stale_tmp_bytes: u64 = stale_tmps.iter().map(|(_, sz, _)| *sz).sum();
    let mut total_bytes = total_blob_bytes
        .saturating_add(total_manifest_bytes)
        .saturating_add(stale_tmp_bytes);

    let mut pruned_blobs = 0usize;
    let mut pruned_manifests = 0usize;
    let mut pruned_tmp_files = 0usize;
    let mut pruned_bytes = 0u64;

    let limit = options.max_bytes;
    let target = prune_target_bytes(limit);

    if prune && !locked && total_bytes > limit {
        // 1. Remove stale `.gp-tmp-*` staging files first.
        stale_tmps.sort_by_key(|(_, _, mtime)| *mtime);
        let mut kept_tmps = Vec::with_capacity(stale_tmps.len());
        for (path, sz, mtime) in stale_tmps {
            if cancel.load(Ordering::Relaxed) {
                kept_tmps.push((path, sz, mtime));
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                stale_tmp_bytes = stale_tmp_bytes.saturating_sub(sz);
                total_bytes = total_bytes.saturating_sub(sz);
                pruned_tmp_files += 1;
                pruned_bytes = pruned_bytes.saturating_add(sz);
            } else {
                kept_tmps.push((path, sz, mtime));
            }
        }
        stale_tmps = kept_tmps;

        // 2. Evict least-recently-used blobs down to the 80% target.
        let mut evicted_hashes = BTreeSet::new();
        if total_bytes > target && !cancel.load(Ordering::Relaxed) {
            blobs.sort_by_key(|(_, _, _, mtime)| *mtime);
            let mut kept_blobs = Vec::with_capacity(blobs.len());
            for (path, digest, sz, mtime) in blobs {
                if total_bytes > target
                    && !cancel.load(Ordering::Relaxed)
                    && !within_grace_window(mtime, now, options.grace_window)
                {
                    if fs::remove_file(&path).is_ok() {
                        total_blob_bytes = total_blob_bytes.saturating_sub(sz);
                        total_bytes = total_bytes.saturating_sub(sz);
                        pruned_blobs += 1;
                        pruned_bytes = pruned_bytes.saturating_add(sz);
                        evicted_hashes.insert(digest);
                    } else {
                        kept_blobs.push((path, digest, sz, mtime));
                    }
                } else {
                    kept_blobs.push((path, digest, sz, mtime));
                }
            }
            blobs = kept_blobs;
        }

        // 3. Remove manifests referencing evicted blobs (or corrupt manifests).
        if !evicted_hashes.is_empty() && !cancel.load(Ordering::Relaxed) {
            let mut kept_manifests = Vec::with_capacity(manifests.len());
            for (mpath, sz, mtime) in manifests {
                if cancel.load(Ordering::Relaxed)
                    || within_grace_window(mtime, now, options.grace_window)
                {
                    kept_manifests.push((mpath, sz, mtime));
                    continue;
                }
                let remove_manifest = match read_manifest_blob_hashes(&mpath) {
                    Ok(Some(hashes)) => hashes.iter().any(|h| evicted_hashes.contains(h)),
                    Ok(None) => false,
                    Err(_) => true,
                };
                if remove_manifest && fs::remove_file(&mpath).is_ok() {
                    total_manifest_bytes = total_manifest_bytes.saturating_sub(sz);
                    total_bytes = total_bytes.saturating_sub(sz);
                    pruned_manifests += 1;
                    pruned_bytes = pruned_bytes.saturating_add(sz);
                } else {
                    kept_manifests.push((mpath, sz, mtime));
                }
            }
            manifests = kept_manifests;
        }

        // 4. If manifests alone still push total bytes above the 80% target,
        //    evict oldest remaining manifests outside the grace window.
        if total_bytes > target && !cancel.load(Ordering::Relaxed) {
            manifests.sort_by_key(|(_, _, mtime)| *mtime);
            let mut kept_manifests = Vec::with_capacity(manifests.len());
            for (mpath, sz, mtime) in manifests {
                if total_bytes > target
                    && !cancel.load(Ordering::Relaxed)
                    && !within_grace_window(mtime, now, options.grace_window)
                {
                    if fs::remove_file(&mpath).is_ok() {
                        total_manifest_bytes = total_manifest_bytes.saturating_sub(sz);
                        total_bytes = total_bytes.saturating_sub(sz);
                        pruned_manifests += 1;
                        pruned_bytes = pruned_bytes.saturating_add(sz);
                    } else {
                        kept_manifests.push((mpath, sz, mtime));
                    }
                } else {
                    kept_manifests.push((mpath, sz, mtime));
                }
            }
            manifests = kept_manifests;
        }
    }

    drop(exclusive_lock);

    let reclaimable_bytes = if total_bytes > limit {
        total_bytes.saturating_sub(target)
    } else {
        0
    };

    Ok(BuildCacheReport {
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        counters,
        blob_count: blobs.len(),
        manifest_count: manifests.len(),
        total_blob_bytes,
        total_manifest_bytes,
        stale_tmp_count: stale_tmps.len(),
        stale_tmp_bytes,
        total_bytes,
        reclaimable_bytes,
        pruned_blobs,
        pruned_manifests,
        pruned_tmp_files,
        pruned_bytes,
        locked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;

    fn write_with_age(path: &Path, data: &[u8], age: Duration) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, data).unwrap();
        let target_time = SystemTime::now() - age;
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(target_time))
            .unwrap();
    }

    fn write_manifest(cache: &Path, name: &str, blob_hash: &str, padding: usize, age: Duration) {
        let mpath = cache.join("direct").join("aa").join(format!("{name}.json"));
        let pad = "x".repeat(padding);
        let body = format!(r#"{{"artifacts":[{{"blob_blake3":"{blob_hash}"}}],"pad":"{pad}"}}"#);
        write_with_age(&mpath, body.as_bytes(), age);
    }

    #[test]
    fn accounts_for_blobs_manifests_and_stale_tmp_files_and_evicts_to_80_percent() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("build-cache");

        // 3 blobs of 1000 bytes each with distinct ages (oldest first)
        write_with_age(
            &cache.join("blobs/aa/hash1"),
            &vec![b'1'; 1000],
            Duration::from_secs(600),
        );
        write_with_age(
            &cache.join("blobs/bb/hash2"),
            &vec![b'2'; 1000],
            Duration::from_secs(400),
        );
        write_with_age(
            &cache.join("blobs/cc/hash3"),
            &vec![b'3'; 1000],
            Duration::from_secs(200),
        );

        // 2 manifests referencing hash1 and hash3 (~500 bytes each)
        write_manifest(&cache, "m1", "hash1", 450, Duration::from_secs(600));
        write_manifest(&cache, "m3", "hash3", 450, Duration::from_secs(200));

        // 1 stale .gp-tmp-* file (400 bytes)
        write_with_age(
            &cache.join("blobs/aa/.hash1.gp-tmp-123-456-0"),
            &vec![b't'; 400],
            Duration::from_secs(300),
        );

        // Inspect only: cap = 3000 -> target = 2400 (80%)
        let cancel = AtomicBool::new(false);
        let before = inspect_or_prune_cache_with_options(
            &cache,
            false,
            PruneOptions::for_hygiene(3000),
            &cancel,
        )
        .unwrap();
        assert_eq!(before.blob_count, 3);
        assert_eq!(before.manifest_count, 2);
        assert_eq!(before.stale_tmp_count, 1);
        assert_eq!(before.total_blob_bytes, 3000);
        assert_eq!(before.stale_tmp_bytes, 400);
        assert!(before.total_manifest_bytes > 900);
        assert_eq!(
            before.total_bytes,
            before.total_blob_bytes + before.total_manifest_bytes + before.stale_tmp_bytes
        );
        assert_eq!(before.reclaimable_bytes, before.total_bytes - 2400);
        assert!(!before.locked);

        // Prune with cap = 3000 -> evicts down to <= 2400 (80% target)
        let after = inspect_or_prune_cache_with_options(
            &cache,
            true,
            PruneOptions::for_hygiene(3000),
            &cancel,
        )
        .unwrap();
        assert!(!after.locked);
        assert_eq!(after.pruned_tmp_files, 1);
        assert!(
            after.pruned_blobs >= 2,
            "expected oldest blobs evicted: {after:?}"
        );
        assert!(
            after.pruned_manifests >= 1,
            "expected manifest m1 cascaded: {after:?}"
        );
        assert!(
            after.total_bytes <= 2400,
            "expected total_bytes <= 80% target (2400), got {}",
            after.total_bytes
        );
        // Newest blob (hash3) and its manifest (m3) must survive
        assert!(cache.join("blobs/cc/hash3").is_file());
        assert!(cache.join("direct/aa/m3.json").is_file());
        assert!(!cache.join("blobs/aa/hash1").exists());
        assert!(!cache.join("direct/aa/m1.json").exists());
    }

    #[test]
    fn shared_lock_causes_non_blocking_pruner_to_skip_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("build-cache");
        write_with_age(
            &cache.join("blobs/aa/hash1"),
            &vec![b'1'; 2000],
            Duration::from_secs(600),
        );

        let _reader = acquire_shared_lock(&cache).unwrap();
        let cancel = AtomicBool::new(false);
        let report = inspect_or_prune_cache_with_options(
            &cache,
            true,
            PruneOptions::for_hygiene(500),
            &cancel,
        )
        .unwrap();
        assert!(
            report.locked,
            "pruner must report locked when LOCK_SH is held"
        );
        assert_eq!(report.pruned_blobs, 0);
        assert_eq!(report.pruned_bytes, 0);
        assert!(cache.join("blobs/aa/hash1").is_file());
    }

    #[test]
    fn modification_time_grace_window_protects_recent_entries() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("build-cache");
        // Fresh blob (age 0s) and fresh tmp file (age 0s)
        write_with_age(
            &cache.join("blobs/aa/recent"),
            &vec![b'r'; 2000],
            Duration::ZERO,
        );
        write_with_age(
            &cache.join("blobs/aa/.recent.gp-tmp-1-2-3"),
            &vec![b't'; 500],
            Duration::ZERO,
        );

        let cancel = AtomicBool::new(false);
        let report = inspect_or_prune_cache_with_options(
            &cache,
            true,
            PruneOptions::for_hygiene(500),
            &cancel,
        )
        .unwrap();
        assert_eq!(report.pruned_blobs, 0);
        assert_eq!(report.pruned_tmp_files, 0);
        assert!(cache.join("blobs/aa/recent").is_file());
        assert!(cache.join("blobs/aa/.recent.gp-tmp-1-2-3").is_file());
    }

    #[test]
    fn manifest_only_overflow_is_evicted_lru_to_80_percent_target() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("build-cache");
        write_manifest(&cache, "old", "missing1", 1000, Duration::from_secs(600));
        write_manifest(&cache, "new", "missing2", 1000, Duration::from_secs(200));

        let cancel = AtomicBool::new(false);
        let report = inspect_or_prune_cache_with_options(
            &cache,
            true,
            PruneOptions::for_hygiene(1500),
            &cancel,
        )
        .unwrap();
        assert_eq!(report.pruned_manifests, 1);
        assert!(report.total_bytes <= 1200);
        assert!(!cache.join("direct/aa/old.json").exists());
        assert!(cache.join("direct/aa/new.json").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cache_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = inspect_or_prune_cache(&link, false, Some(100))
            .expect_err("symlinked cache dir must be refused");
        assert!(err.contains("Symlink"), "unexpected error: {err}");
    }
}
