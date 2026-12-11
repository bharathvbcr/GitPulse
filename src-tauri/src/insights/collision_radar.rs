//! Background Collision Radar coordinator.
//!
//! Enriches overlapping worktree files with in-process AST structural verdicts
//! and 1-hop local blast-radius dependents off the main IPC thread, caching
//! per-file verdicts by `(worktree_path, file_path, content_hash)` and
//! cancelling in-flight scans cleanly whenever the active repository changes.

use crate::insights::ast_fingerprint::{blake3_hex, MAX_AST_FILE_BYTES};
use crate::insights::{
    collision_risk, compute_local_blast, empty_collisions, entity_collision, CollisionItem,
    CollisionRisk, EntityCollisionVerdict,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Event name emitted to the frontend whenever a background radar scan completes.
pub const COLLISION_RADAR_UPDATED_EVENT: &str = "collision-radar-updated";

/// Maximum number of overlapping items enriched with AST verdicts per scan.
const MAX_RADAR_ENRICHED_ITEMS: usize = 32;

/// Maximum number of cached per-file verdicts retained in memory.
const MAX_CACHED_VERDICTS: usize = 256;

/// Snapshot returned by `cmd_collision_radar_state` and emitted over
/// `collision-radar-updated`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionRadarSnapshot {
    pub repo_path: String,
    pub generation: u64,
    pub scanning: bool,
    pub risk: CollisionRisk,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FingerprintKey {
    file_path: String,
    /// Sorted `(worktree_path, content_hash)` tuples for every party touching `file_path`.
    parties: Vec<(String, String)>,
}

struct CoordinatorInner {
    active_repo: Option<String>,
    generation: u64,
    active_cancel: Option<Arc<AtomicBool>>,
    latest: Option<CollisionRadarSnapshot>,
    verdict_cache: HashMap<FingerprintKey, (u64, EntityCollisionVerdict)>,
    cache_tick: u64,
}

impl Default for CoordinatorInner {
    fn default() -> Self {
        Self {
            active_repo: None,
            generation: 0,
            active_cancel: None,
            latest: None,
            verdict_cache: HashMap::new(),
            cache_tick: 0,
        }
    }
}

/// Thread-safe Collision Radar coordinator managed by Tauri (or used directly in tests).
#[derive(Clone, Default)]
pub struct CollisionRadarState {
    inner: Arc<Mutex<CoordinatorInner>>,
}

impl CollisionRadarState {
    /// Cancels any in-flight scan for a previous repository, clears stale state
    /// when switching repositories, and starts a new scan slot if needed.
    ///
    /// Returns `(current_snapshot, Option<(generation, cancel_token)>)`. When
    /// the second tuple element is `Some`, the caller should execute
    /// [`Self::run_scan`] on a background worker thread.
    pub fn prepare_scan(
        &self,
        repo_path: &str,
        force_refresh: bool,
    ) -> (CollisionRadarSnapshot, Option<(u64, Arc<AtomicBool>)>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let switching = inner.active_repo.as_deref() != Some(repo_path);

        if switching {
            if let Some(cancel) = inner.active_cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            inner.active_repo = Some(repo_path.to_string());
            inner.latest = None;
        }

        let need_scan = switching || force_refresh || inner.latest.is_none();
        if !need_scan {
            if let Some(snapshot) = inner.latest.clone() {
                return (snapshot, None);
            }
        }

        if let Some(cancel) = inner.active_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        inner.generation = inner.generation.saturating_add(1);
        let generation = inner.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        inner.active_cancel = Some(Arc::clone(&cancel));

        let snapshot = inner
            .latest
            .clone()
            .map(|mut existing| {
                existing.generation = generation;
                existing.scanning = true;
                existing
            })
            .unwrap_or_else(|| CollisionRadarSnapshot {
                repo_path: repo_path.to_string(),
                generation,
                scanning: true,
                risk: empty_collisions(""),
                updated_at_ms: now_ms(),
            });
        inner.latest = Some(snapshot.clone());

        (snapshot, Some((generation, cancel)))
    }

    /// Cancels any active scan and clears cached snapshot state (e.g. when no
    /// repository is open).
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancel) = inner.active_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        inner.generation = inner.generation.saturating_add(1);
        inner.active_repo = None;
        inner.latest = None;
    }

    /// Returns the currently stored snapshot, if any.
    pub fn current_snapshot(&self) -> Option<CollisionRadarSnapshot> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .latest
            .clone()
    }

    /// Executes a background Collision Radar scan for `repo_path`.
    ///
    /// Returns `Some(snapshot)` if the scan completed without being superseded
    /// or cancelled by a repository switch; returns `None` if cancelled.
    pub fn run_scan(
        &self,
        repo_path: &str,
        generation: u64,
        cancel: &AtomicBool,
    ) -> Option<CollisionRadarSnapshot> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }

        let mut risk = collision_risk(repo_path);
        if cancel.load(Ordering::Acquire) {
            return None;
        }

        for item in risk.items.iter_mut().take(MAX_RADAR_ENRICHED_ITEMS) {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if item.worktrees.len() < 2 {
                continue;
            }
            let key = fingerprint_key(item);
            if let Some(key_ref) = key.as_ref() {
                if let Some(cached) = self.cached_verdict(key_ref) {
                    item.entity = Some(cached);
                    continue;
                }
            }
            let verdict = entity_collision::classify_overlapping_path(item);
            if let Some(key_owned) = key {
                self.store_verdict(key_owned, verdict.clone());
            }
            item.entity = Some(verdict);
        }

        if cancel.load(Ordering::Acquire) {
            return None;
        }

        risk.local_blast = compute_local_blast(repo_path, &risk.items);

        if cancel.load(Ordering::Acquire) {
            return None;
        }

        let snapshot = CollisionRadarSnapshot {
            repo_path: repo_path.to_string(),
            generation,
            scanning: false,
            risk,
            updated_at_ms: now_ms(),
        };

        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.generation != generation || inner.active_repo.as_deref() != Some(repo_path) {
            return None;
        }
        inner.latest = Some(snapshot.clone());
        Some(snapshot)
    }

    fn cached_verdict(&self, key: &FingerprintKey) -> Option<EntityCollisionVerdict> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.cache_tick = inner.cache_tick.wrapping_add(1);
        let tick = inner.cache_tick;
        if let Some((last_used, verdict)) = inner.verdict_cache.get_mut(key) {
            *last_used = tick;
            return Some(verdict.clone());
        }
        None
    }

    fn store_verdict(&self, key: FingerprintKey, verdict: EntityCollisionVerdict) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.cache_tick = inner.cache_tick.wrapping_add(1);
        let tick = inner.cache_tick;
        if inner.verdict_cache.len() >= MAX_CACHED_VERDICTS
            && !inner.verdict_cache.contains_key(&key)
        {
            if let Some(evict) = inner
                .verdict_cache
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(k, _)| k.clone())
            {
                inner.verdict_cache.remove(&evict);
            }
        }
        inner.verdict_cache.insert(key, (tick, verdict));
    }
}

fn fingerprint_key(item: &CollisionItem) -> Option<FingerprintKey> {
    let mut parties = Vec::with_capacity(item.worktrees.len());
    for party in &item.worktrees {
        let path = Path::new(&party.path).join(&item.path);
        let bytes = crate::fs_entry::read_bounded_nofollow(&path, MAX_AST_FILE_BYTES).ok()?;
        let hash = blake3_hex(&bytes);
        parties.push((party.path.clone(), hash));
    }
    parties.sort();
    Some(FingerprintKey {
        file_path: item.path.clone(),
        parties,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_repositories_cancels_inflight_scan_and_clears_stale_state() {
        let state = CollisionRadarState::default();
        let (snap_a, job_a) = state.prepare_scan("/tmp/repo-a", true);
        assert_eq!(snap_a.repo_path, "/tmp/repo-a");
        assert!(snap_a.scanning);
        let (gen_a, cancel_a) = job_a.expect("should schedule scan for repo-a");
        assert!(!cancel_a.load(Ordering::Acquire));

        let (snap_b, job_b) = state.prepare_scan("/tmp/repo-b", false);
        assert_eq!(snap_b.repo_path, "/tmp/repo-b");
        assert!(snap_b.scanning);
        assert!(
            cancel_a.load(Ordering::Acquire),
            "switching repo must cancel previous in-flight scan"
        );
        let (_gen_b, cancel_b) = job_b.expect("should schedule scan for repo-b");
        assert!(!cancel_b.load(Ordering::Acquire));

        // Completing the cancelled job for repo-a must not overwrite repo-b's state.
        assert!(state.run_scan("/tmp/repo-a", gen_a, &cancel_a).is_none());
        let current = state.current_snapshot().expect("repo-b snapshot present");
        assert_eq!(current.repo_path, "/tmp/repo-b");
    }
}
