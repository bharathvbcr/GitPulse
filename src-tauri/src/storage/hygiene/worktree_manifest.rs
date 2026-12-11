//! Local manifest for linked-worktree build caches, LRU eviction ordering,
//! and on-demand CoW re-hydration when resuming an evicted worktree.
//!
//! All state stays strictly local under `<app_config_dir>/hygiene/` and is
//! written atomically under a dedicated file lock so crashes never corrupt
//! the manifest or lose eviction markers.

use super::tree;
use crate::engine::cow_clone::{clone_ignored_caches, CacheSelection};
use crate::ipc_error::CommandError;
use crate::sysload::{Reading, LOW_DISK_FLOOR};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MANIFEST_VERSION: u32 = 1;
const MANIFEST_FILE: &str = "worktree_cache_manifest.json";
const MANIFEST_LOCK: &str = "worktree_cache_manifest.lock";
const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;

/// Hysteresis numerator (80%): when private bytes exceed `max_private_bytes`,
/// the LRU governor evicts idle caches until usage falls at or below 80% of
/// the configured ceiling.
pub const HYSTERESIS_PERCENT: u64 = 80;

/// Computes the 80% hysteresis low-water target for a private-byte ceiling.
/// Uses `u128` intermediate arithmetic to avoid overflow on large ceilings.
pub fn low_water_target(max_private_bytes: u64) -> u64 {
    ((u128::from(max_private_bytes) * u128::from(HYSTERESIS_PERCENT)) / 100) as u64
}

/// One `local_provider`-verified cache directory tracked for a linked worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorktreeCacheRecord {
    /// Path relative to the linked worktree root (e.g. `target`, `apps/web/.next`).
    pub relative_path: String,
    /// Producer label returned by `local_provider` (e.g. `"Rust / Cargo"`).
    pub provider: String,
    /// Logical byte size last observed on disk (`0` while evicted).
    pub logical_bytes: u64,
    /// Clone-private byte size last observed on disk (`0` while evicted).
    pub private_bytes: u64,
    /// Unix timestamp (seconds) of the last observed modification or activity.
    pub last_activity_at: u64,
    /// Unix timestamp (seconds) when the LRU governor evicted this cache, or
    /// `None` while present on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evicted_at: Option<u64>,
}

/// One linked worktree's cache inventory and activity state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorktreeCacheEntry {
    pub worktree_path: String,
    pub anchor_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub last_activity_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub caches: Vec<WorktreeCacheRecord>,
}

impl WorktreeCacheEntry {
    /// Whether this worktree has at least one cache marked as evicted.
    pub fn has_evicted_caches(&self) -> bool {
        self.caches.iter().any(|c| c.evicted_at.is_some())
    }
}

/// Observed cache metadata fed into [`WorktreeCacheManifest::record_scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedCache {
    pub relative_path: String,
    pub provider: String,
    pub logical_bytes: u64,
    pub private_bytes: u64,
    pub last_activity_at: u64,
}

/// A single non-evicted cache ordered for LRU eviction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionCandidate {
    pub worktree_path: String,
    pub anchor_path: String,
    pub branch: Option<String>,
    pub relative_path: String,
    pub provider: String,
    pub logical_bytes: u64,
    pub private_bytes: u64,
    pub last_activity_at: u64,
}

/// On-disk manifest of linked-worktree build caches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorktreeCacheManifest {
    pub version: u32,
    #[serde(default)]
    pub entries: BTreeMap<String, WorktreeCacheEntry>,
}

impl Default for WorktreeCacheManifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

impl WorktreeCacheManifest {
    /// Upserts the observed `local_provider`-verified caches for one linked
    /// worktree. Preserves `evicted_at` markers for previously evicted caches
    /// that are still absent from disk, and clears `evicted_at` if a cache has
    /// reappeared.
    pub fn record_scan(
        &mut self,
        worktree_path: &str,
        anchor_path: &str,
        branch: Option<String>,
        observed: Vec<ObservedCache>,
        now: u64,
    ) {
        let existing = self.entries.get(worktree_path);
        let prior_activity = existing.map_or(0, |e| e.last_activity_at);

        let mut by_rel: BTreeMap<String, WorktreeCacheRecord> = BTreeMap::new();
        if let Some(entry) = existing {
            for rec in &entry.caches {
                if rec.evicted_at.is_some() {
                    by_rel.insert(rec.relative_path.clone(), rec.clone());
                }
            }
        }

        let mut max_activity = prior_activity;
        for obs in observed {
            let rec_activity = obs.last_activity_at.max(prior_activity);
            max_activity = max_activity.max(rec_activity);
            by_rel.insert(
                obs.relative_path.clone(),
                WorktreeCacheRecord {
                    relative_path: obs.relative_path,
                    provider: obs.provider,
                    logical_bytes: obs.logical_bytes,
                    private_bytes: obs.private_bytes,
                    last_activity_at: obs.last_activity_at,
                    evicted_at: None,
                },
            );
        }

        if by_rel.is_empty() {
            self.entries.remove(worktree_path);
            return;
        }

        if max_activity == 0 {
            max_activity = now;
        }

        self.entries.insert(
            worktree_path.to_string(),
            WorktreeCacheEntry {
                worktree_path: worktree_path.to_string(),
                anchor_path: anchor_path.to_string(),
                branch,
                last_activity_at: max_activity,
                updated_at: now,
                caches: by_rel.into_values().collect(),
            },
        );
    }

    /// Marks one cache directory as evicted by the LRU governor.
    pub fn record_eviction(&mut self, worktree_path: &str, relative_path: &str, evicted_at: u64) {
        if let Some(entry) = self.entries.get_mut(worktree_path) {
            if let Some(cache) = entry
                .caches
                .iter_mut()
                .find(|c| c.relative_path == relative_path)
            {
                cache.logical_bytes = 0;
                cache.private_bytes = 0;
                cache.evicted_at = Some(evicted_at);
            }
            entry.updated_at = evicted_at;
        }
    }

    /// Clears eviction markers for caches that were re-cloned via CoW and bumps
    /// the worktree's activity timestamp so it becomes most-recently-used.
    pub fn record_rehydration(&mut self, worktree_path: &str, cloned_paths: &[String], now: u64) {
        if let Some(entry) = self.entries.get_mut(worktree_path) {
            let cloned_set: BTreeSet<&str> = cloned_paths.iter().map(String::as_str).collect();
            for cache in &mut entry.caches {
                if cloned_set.contains(cache.relative_path.as_str()) {
                    cache.evicted_at = None;
                    cache.last_activity_at = now;
                }
            }
            entry.last_activity_at = entry.last_activity_at.max(now);
            entry.updated_at = now;
        }
    }

    /// Records user or agent activity on a tracked worktree (e.g. tab open).
    /// Returns `true` if the worktree existed in the manifest.
    pub fn touch_activity(&mut self, worktree_path: &str, now: u64) -> bool {
        let Some(entry) = self.entries.get_mut(worktree_path) else {
            return false;
        };
        entry.last_activity_at = entry.last_activity_at.max(now);
        entry.updated_at = now;
        true
    }

    /// Removes entries whose worktree directories no longer exist on disk.
    pub fn prune_missing_worktrees(&mut self) {
        self.entries.retain(|path, _| Path::new(path).is_dir());
    }

    /// Total clone-private bytes across all non-evicted linked-worktree caches.
    pub fn total_private_bytes(&self) -> u64 {
        self.entries
            .values()
            .flat_map(|e| e.caches.iter())
            .filter(|c| c.evicted_at.is_none())
            .fold(0u64, |acc, c| acc.saturating_add(c.private_bytes))
    }

    /// Returns all non-evicted caches ordered least-recently-used first.
    ///
    /// Ordering key: effective last-activity timestamp ascending (oldest
    /// first), then `private_bytes` descending (reclaim largest stale cache
    /// first on equal timestamps), then deterministic path tie-breakers.
    pub fn lru_eviction_order(&self) -> Vec<EvictionCandidate> {
        let mut out: Vec<EvictionCandidate> = Vec::new();
        for entry in self.entries.values() {
            for cache in &entry.caches {
                if cache.evicted_at.is_some() {
                    continue;
                }
                let effective_activity = entry.last_activity_at.max(cache.last_activity_at);
                out.push(EvictionCandidate {
                    worktree_path: entry.worktree_path.clone(),
                    anchor_path: entry.anchor_path.clone(),
                    branch: entry.branch.clone(),
                    relative_path: cache.relative_path.clone(),
                    provider: cache.provider.clone(),
                    logical_bytes: cache.logical_bytes,
                    private_bytes: cache.private_bytes,
                    last_activity_at: effective_activity,
                });
            }
        }
        out.sort_by(|a, b| {
            a.last_activity_at
                .cmp(&b.last_activity_at)
                .then_with(|| b.private_bytes.cmp(&a.private_bytes))
                .then_with(|| a.worktree_path.cmp(&b.worktree_path))
                .then_with(|| a.relative_path.cmp(&b.relative_path))
        });
        out
    }

    /// Looks up a worktree entry if it has at least one evicted cache.
    pub fn evicted_entry(&self, worktree_path: &str) -> Option<&WorktreeCacheEntry> {
        self.entries
            .get(worktree_path)
            .filter(|e| e.has_evicted_caches())
    }
}

/// Crash-safe persistent store for [`WorktreeCacheManifest`] under a hygiene
/// config directory (normally `<app_config_dir>/hygiene`).
pub struct ManifestStore {
    dir: PathBuf,
}

impl ManifestStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Resolves the default hygiene config directory for the current profile.
    pub fn default_store() -> Result<Self, CommandError> {
        let dir = crate::tool_config::default_config_dir()
            .ok_or("Application config directory unavailable")?
            .join("hygiene");
        if !dir.is_absolute() {
            return Err("Application config path is not absolute".into());
        }
        Ok(Self::new(dir))
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join(MANIFEST_FILE)
    }

    fn ensure_dir(&self) -> Result<(), CommandError> {
        for ancestor in self.dir.ancestors() {
            if ancestor.try_exists().map_err(|e| e.to_string())? {
                tree::no_symlinks(ancestor)?;
                break;
            }
        }
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        tree::no_symlinks(&self.dir).map_err(CommandError::from)
    }

    fn lock(&self) -> Result<File, CommandError> {
        self.ensure_dir()?;
        let path = self.dir.join(MANIFEST_LOCK);
        if path.try_exists().map_err(|e| e.to_string())? {
            tree::no_symlinks(&path)?;
        }
        let mut options = File::options();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        let file = options.open(path).map_err(|e| e.to_string())?;
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("Worktree cache manifest lock is not a regular file".into());
        }
        file.lock()
            .map_err(|e| format!("Worktree cache manifest lock unavailable: {e}"))?;
        Ok(file)
    }

    /// Reads the manifest without taking a write lock. Missing file yields an
    /// empty default manifest.
    pub fn read(&self) -> Result<WorktreeCacheManifest, CommandError> {
        let path = self.manifest_path();
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WorktreeCacheManifest::default());
            }
            Err(e) => return Err(e.to_string().into()),
            Ok(m) if !m.is_file() || m.len() > MAX_MANIFEST_BYTES => {
                return Err("Worktree cache manifest is not a bounded regular file".into());
            }
            Ok(_) => {}
        }
        tree::no_symlinks(&path)?;
        let mut bytes = Vec::new();
        File::open(&path)
            .map_err(|e| e.to_string())?
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("Worktree cache manifest exceeded its size budget".into());
        }
        let manifest: WorktreeCacheManifest = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Worktree cache manifest is invalid: {e}"))?;
        if manifest.version != MANIFEST_VERSION {
            return Err(format!(
                "Unsupported worktree cache manifest version {} (expected {MANIFEST_VERSION})",
                manifest.version
            )
            .into());
        }
        Ok(manifest)
    }

    /// Atomically updates the manifest under `manifest.lock` using
    /// `devmap_query::write_atomic` (temp file + fsync + rename).
    pub fn update<T>(
        &self,
        edit: impl FnOnce(&mut WorktreeCacheManifest) -> Result<T, CommandError>,
    ) -> Result<T, CommandError> {
        let lock = self.lock()?;
        let mut manifest = self.read()?;
        let result = edit(&mut manifest)?;
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            let _ = lock.unlock();
            return Err("Worktree cache manifest exceeded its size budget".into());
        }
        let write_res =
            devmap_query::write_atomic(&self.manifest_path(), &bytes).map_err(|e| e.to_string());
        let _ = lock.unlock();
        write_res?;
        Ok(result)
    }
}

/// Estimates the last modification timestamp (unix seconds) of a cache
/// directory by inspecting the directory itself and its immediate children.
/// Fast O(top-level entries) heuristic used to rank LRU candidates without
/// walking hundreds of thousands of build files.
pub fn dir_activity_timestamp(path: &Path, fallback_now: u64) -> u64 {
    let to_secs =
        |t: SystemTime| -> Option<u64> { t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()) };
    let mut newest = fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(to_secs)
        .unwrap_or(0);
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.take(256).flatten() {
            if let Ok(meta) = entry.metadata() {
                if let Some(secs) = meta.modified().ok().and_then(to_secs) {
                    newest = newest.max(secs);
                }
            }
        }
    }
    if newest == 0 {
        fallback_now
    } else {
        newest
    }
}

/// Result of attempting to re-hydrate an evicted worktree's caches from its
/// anchor checkout via copy-on-write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RehydrationOutcome {
    /// Worktree has no recorded cache evictions; nothing to do.
    NotEvicted,
    /// One or more caches were re-cloned via CoW from the anchor checkout.
    Rehydrated {
        cloned: Vec<String>,
        skipped: Vec<String>,
    },
    /// Re-hydration was cleanly skipped (e.g. anchor checkout is busy or free
    /// disk space is below `LOW_DISK_FLOOR`).
    Skipped { reason: String },
}

/// Fast check whether a worktree path has any recorded evicted caches in the
/// default manifest, without running Git.
pub fn has_evicted_caches_default(worktree_path: &Path) -> bool {
    let Ok(store) = ManifestStore::default_store() else {
        return false;
    };
    let canon = crate::engine::process::canonicalize_plain(worktree_path)
        .unwrap_or_else(|_| worktree_path.to_path_buf());
    let key = canon.to_string_lossy();
    store
        .read()
        .ok()
        .is_some_and(|m| m.evicted_entry(&key).is_some())
}

/// Re-hydrates evicted build caches for a resumed or opened kept worktree using
/// the default manifest store, live process table, and system disk space check.
pub fn rehydrate_evicted_worktree_caches(
    worktree_path: &Path,
) -> Result<RehydrationOutcome, CommandError> {
    let store = ManifestStore::default_store()?;
    let selection = CacheSelection::for_new_worktree();
    rehydrate_evicted_worktree_caches_with(
        &store,
        worktree_path,
        &crate::sysload::procscan::processes_using,
        &selection,
        super::now(),
    )
}

/// Extracts a worktree-relative cache path from a `ReflinkResult::destination`.
pub fn relative_cloned_path(worktree: &Path, destination: &str) -> String {
    let dest = Path::new(destination);
    if let Ok(rel) = dest.strip_prefix(worktree) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(canon_wt), Ok(canon_dest)) = (
        crate::engine::process::canonicalize_plain(worktree),
        crate::engine::process::canonicalize_plain(dest),
    ) {
        if let Ok(rel) = canon_dest.strip_prefix(&canon_wt) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    dest.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(destination)
        .to_string()
}

/// Testable core of [`rehydrate_evicted_worktree_caches`]: checks the manifest
/// for recorded cache evictions, verifies the anchor checkout is idle and free
/// disk space is above [`LOW_DISK_FLOOR`], and re-clones eligible caches via
/// [`clone_ignored_caches`].
pub fn rehydrate_evicted_worktree_caches_with(
    store: &ManifestStore,
    worktree_path: &Path,
    processes_in: &dyn Fn(&Path) -> Result<Vec<i32>, String>,
    selection: &CacheSelection,
    now: u64,
) -> Result<RehydrationOutcome, CommandError> {
    let canon_wt = crate::engine::process::canonicalize_plain(worktree_path)
        .unwrap_or_else(|_| worktree_path.to_path_buf());
    let wt_key = canon_wt.to_string_lossy().into_owned();

    // Touch activity if tracked, and read eviction state.
    let maybe_entry = store.update(|manifest| {
        manifest.touch_activity(&wt_key, now);
        Ok(manifest.evicted_entry(&wt_key).cloned())
    })?;

    let Some(entry) = maybe_entry else {
        return Ok(RehydrationOutcome::NotEvicted);
    };

    if !canon_wt.is_dir() {
        return Ok(RehydrationOutcome::Skipped {
            reason: "Worktree directory no longer exists".into(),
        });
    }

    // Resolve the anchor checkout: prefer the live main worktree from Git,
    // falling back to the manifest's recorded anchor path if it still exists.
    let anchor = super::global::listed_worktrees(&wt_key)
        .ok()
        .and_then(|infos| infos.into_iter().find(|i| i.is_main))
        .map(|i| PathBuf::from(i.path))
        .and_then(|p| crate::engine::process::canonicalize_plain(&p).ok())
        .unwrap_or_else(|| PathBuf::from(&entry.anchor_path));

    if !anchor.is_dir() {
        return Ok(RehydrationOutcome::Skipped {
            reason: format!(
                "Anchor checkout '{}' is unavailable for CoW re-hydration",
                anchor.display()
            ),
        });
    }

    // Never clone from an anchor checkout that has active processes running.
    match processes_in(&anchor) {
        Ok(pids) if pids.is_empty() => {}
        Ok(pids) => {
            return Ok(RehydrationOutcome::Skipped {
                reason: format!(
                    "Anchor checkout is busy ({} active process(es)); skipped CoW re-hydration",
                    pids.len()
                ),
            });
        }
        Err(err) => {
            return Ok(RehydrationOutcome::Skipped {
                reason: format!(
                    "Could not verify whether anchor checkout is idle ({err}); skipped CoW re-hydration"
                ),
            });
        }
    }

    // Respect LOW_DISK_FLOOR before invoking clone_ignored_caches.
    if let Reading::Value(free) = (selection.free_space)(&canon_wt) {
        if free < LOW_DISK_FLOOR {
            return Ok(RehydrationOutcome::Skipped {
                reason: format!(
                    "Free disk space ({free} bytes) is below the safety floor ({LOW_DISK_FLOOR} bytes); skipped CoW re-hydration"
                ),
            });
        }
    }

    let report = clone_ignored_caches(&anchor, &canon_wt, selection)?;
    let cloned: Vec<String> = report
        .copied
        .iter()
        .map(|r| relative_cloned_path(&canon_wt, &r.destination))
        .collect();
    let mut skipped: Vec<String> = Vec::new();
    if let Some(low) = &report.low_disk {
        skipped.push(low.message());
    }
    if let Some(budget) = &report.clone_budget {
        skipped.push(budget.clone());
    }
    for failure in &report.failures {
        skipped.push(failure.clone());
    }

    if cloned.is_empty() {
        let reason = if !skipped.is_empty() {
            skipped.join("; ")
        } else {
            "No eligible anchor caches were available to re-hydrate".into()
        };
        return Ok(RehydrationOutcome::Skipped { reason });
    }

    store.update(|manifest| {
        manifest.record_rehydration(&wt_key, &cloned, now);
        Ok(())
    })?;

    Ok(RehydrationOutcome::Rehydrated { cloned, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysload::{Reading, LOW_DISK_FLOOR};

    fn roomy(_path: &Path) -> Reading<u64> {
        Reading::Value(LOW_DISK_FLOOR + 20 * 1024 * 1024 * 1024)
    }

    fn low_disk(_path: &Path) -> Reading<u64> {
        Reading::Value(LOW_DISK_FLOOR.saturating_sub(1024))
    }

    fn init_git_repo_with_worktree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let anchor = root.join("anchor");
        fs::create_dir_all(&anchor).unwrap();
        crate::engine::git_cli::git_global(&["init", "-q", anchor.to_str().unwrap()]).unwrap();
        crate::engine::git_cli::git_global(&[
            "-C",
            anchor.to_str().unwrap(),
            "config",
            "user.email",
            "test@example.com",
        ])
        .unwrap();
        crate::engine::git_cli::git_global(&[
            "-C",
            anchor.to_str().unwrap(),
            "config",
            "user.name",
            "Test User",
        ])
        .unwrap();
        fs::write(anchor.join(".gitignore"), ".next/\n.pytest_cache/\n").unwrap();
        fs::write(anchor.join("package.json"), r#"{"name":"demo"}"#).unwrap();
        crate::engine::git_cli::git_global(&["-C", anchor.to_str().unwrap(), "add", "."]).unwrap();
        crate::engine::git_cli::git_global(&[
            "-C",
            anchor.to_str().unwrap(),
            "commit",
            "-q",
            "-m",
            "init",
        ])
        .unwrap();
        let wt = root.join("wt-lane-1");
        crate::engine::git_cli::git_global(&[
            "-C",
            anchor.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            "-b",
            "lane-1",
            wt.to_str().unwrap(),
        ])
        .unwrap();
        crate::test_support::trust_repo(&anchor);
        crate::test_support::trust_repo(&wt);
        (temp, anchor, wt)
    }

    #[test]
    fn manifest_tracks_lru_ordering_hysteresis_and_atomic_persistence() {
        let temp = tempfile::tempdir().unwrap();
        let store = ManifestStore::new(temp.path().join("hygiene"));

        assert_eq!(low_water_target(100), 80);
        assert_eq!(
            low_water_target(50 * 1024 * 1024 * 1024),
            40 * 1024 * 1024 * 1024
        );

        store
            .update(|m| {
                m.record_scan(
                    "/lanes/recent",
                    "/repo",
                    Some("feat/recent".into()),
                    vec![ObservedCache {
                        relative_path: ".next".into(),
                        provider: "JavaScript / TypeScript".into(),
                        logical_bytes: 400,
                        private_bytes: 300,
                        last_activity_at: 2_000,
                    }],
                    2_000,
                );
                m.record_scan(
                    "/lanes/oldest",
                    "/repo",
                    Some("feat/oldest".into()),
                    vec![ObservedCache {
                        relative_path: "target".into(),
                        provider: "Rust / Cargo".into(),
                        logical_bytes: 900,
                        private_bytes: 500,
                        last_activity_at: 1_000,
                    }],
                    2_000,
                );
                m.record_scan(
                    "/lanes/middle",
                    "/repo",
                    Some("feat/middle".into()),
                    vec![ObservedCache {
                        relative_path: ".pytest_cache".into(),
                        provider: "Python tooling".into(),
                        logical_bytes: 250,
                        private_bytes: 200,
                        last_activity_at: 1_500,
                    }],
                    2_000,
                );
                Ok(())
            })
            .unwrap();

        let loaded = store.read().unwrap();
        assert_eq!(loaded.total_private_bytes(), 1_000);
        let order: Vec<String> = loaded
            .lru_eviction_order()
            .into_iter()
            .map(|c| c.worktree_path)
            .collect();
        assert_eq!(
            order,
            vec!["/lanes/oldest", "/lanes/middle", "/lanes/recent"]
        );

        // Evicting oldest preserves eviction marker across subsequent scans
        // where the cache is absent, and reduces total_private_bytes.
        store
            .update(|m| {
                m.record_eviction("/lanes/oldest", "target", 2_500);
                m.record_scan(
                    "/lanes/oldest",
                    "/repo",
                    Some("feat/oldest".into()),
                    vec![],
                    2_600,
                );
                Ok(())
            })
            .unwrap();

        let after_evict = store.read().unwrap();
        assert_eq!(after_evict.total_private_bytes(), 500);
        assert!(after_evict.evicted_entry("/lanes/oldest").is_some());
        assert_eq!(after_evict.lru_eviction_order().len(), 2);

        // Touching activity promotes middle ahead of recent.
        store
            .update(|m| {
                assert!(m.touch_activity("/lanes/middle", 3_000));
                Ok(())
            })
            .unwrap();
        let reordered: Vec<String> = store
            .read()
            .unwrap()
            .lru_eviction_order()
            .into_iter()
            .map(|c| c.worktree_path)
            .collect();
        assert_eq!(reordered, vec!["/lanes/recent", "/lanes/middle"]);
    }

    #[cfg(unix)]
    #[test]
    fn manifest_rejects_symlinked_state_file() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("hygiene");
        fs::create_dir_all(&dir).unwrap();
        let outside = temp.path().join("outside.json");
        fs::write(&outside, r#"{"version":1,"entries":{}}"#).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join(MANIFEST_FILE)).unwrap();

        let store = ManifestStore::new(dir);
        assert!(store.read().is_err());
    }

    #[test]
    fn rehydration_clones_from_idle_anchor_and_skips_when_busy_or_low_disk() {
        let (_temp, anchor, wt) = init_git_repo_with_worktree();
        let store = ManifestStore::new(anchor.parent().unwrap().join("hygiene"));

        // Seed ignored cache in anchor checkout.
        fs::create_dir_all(anchor.join(".next/cache")).unwrap();
        fs::write(anchor.join(".next/cache/build.json"), b"{\"ok\":true}").unwrap();

        let wt_key = wt.to_string_lossy().into_owned();
        let anchor_key = anchor.to_string_lossy().into_owned();

        // Not evicted -> fast path NotEvicted.
        let sel_roomy = CacheSelection {
            free_space: roomy,
            ..CacheSelection::default()
        };
        let idle = |_: &Path| Ok(vec![]);
        assert_eq!(
            rehydrate_evicted_worktree_caches_with(&store, &wt, &idle, &sel_roomy, 1_000).unwrap(),
            RehydrationOutcome::NotEvicted
        );

        // Record eviction in manifest.
        store
            .update(|m| {
                m.record_scan(
                    &wt_key,
                    &anchor_key,
                    Some("lane-1".into()),
                    vec![ObservedCache {
                        relative_path: ".next".into(),
                        provider: "JavaScript / TypeScript".into(),
                        logical_bytes: 1024,
                        private_bytes: 1024,
                        last_activity_at: 900,
                    }],
                    1_000,
                );
                m.record_eviction(&wt_key, ".next", 1_100);
                Ok(())
            })
            .unwrap();

        // Busy anchor -> cleanly skipped without touching worktree.
        let busy = |_: &Path| Ok(vec![4242]);
        let skipped_busy =
            rehydrate_evicted_worktree_caches_with(&store, &wt, &busy, &sel_roomy, 1_200).unwrap();
        match skipped_busy {
            RehydrationOutcome::Skipped { reason } => {
                assert!(reason.contains("busy"), "{reason}");
            }
            other => panic!("expected Skipped on busy anchor, got {other:?}"),
        }
        assert!(!wt.join(".next").exists());

        // Low disk -> cleanly skipped without touching worktree.
        let sel_low = CacheSelection {
            free_space: low_disk,
            ..CacheSelection::default()
        };
        let skipped_disk =
            rehydrate_evicted_worktree_caches_with(&store, &wt, &idle, &sel_low, 1_300).unwrap();
        match skipped_disk {
            RehydrationOutcome::Skipped { reason } => {
                assert!(reason.contains("safety floor"), "{reason}");
            }
            other => panic!("expected Skipped on low disk, got {other:?}"),
        }
        assert!(!wt.join(".next").exists());

        // Idle anchor + roomy disk -> re-hydrates `.next` and clears eviction marker.
        let rehydrated =
            rehydrate_evicted_worktree_caches_with(&store, &wt, &idle, &sel_roomy, 1_400).unwrap();
        match rehydrated {
            RehydrationOutcome::Rehydrated { cloned, .. } => {
                assert!(cloned.iter().any(|d| d == ".next"), "{cloned:?}");
            }
            other => panic!("expected Rehydrated, got {other:?}"),
        }
        assert!(wt.join(".next/cache/build.json").is_file());
        assert!(
            store.read().unwrap().evicted_entry(&wt_key).is_none(),
            "eviction marker should be cleared after re-hydration"
        );
    }
}
