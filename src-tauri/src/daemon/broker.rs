//! Single-owner SQLite storage broker hosted inside `wayloded` (and the stdio
//! daemon).
//!
//! Centralizes warm SQLite handles across concurrent `waylode-mcp` sessions for:
//! 1. `workbench.sqlite` (`dc_store::Store`, always enforcing `refuse_workbench_upgrades`)
//! 2. `ledger.sqlite` (read-only `rusqlite::Connection` with symlink & repo-boundary checks)
//! 3. `devmap.sqlite` (`codeintel::DevmapPool` holding `Arc<devmap_store::Store>`)
//! 4. `transcript_fts.sqlite` (`TranscriptFtsStore` with external-content FTS5)
//!
//! Every cached handle records its on-disk [`crate::ledger::FileId`] so file
//! deletion or atomic replacement transparently invalidates and reopens it, and
//! periodic [`StorageBroker::trim_idle`] runs [`crate::idle_trim::trim_sqlite_connection`]
//! on idle handles.

use crate::codeintel::DevmapPool;
use crate::idle_trim::trim_sqlite_connection;
use crate::ledger::transcript_fts::{fts_db_path, TranscriptFtsHit, TranscriptFtsStore};
use crate::ledger::{self, file_id, EventPage, EventQuery, FileId, LedgerError, LedgerStatus};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Snapshot of broker SQLite handle opens and currently pooled handles.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrokerStats {
    pub workbench_opens: u64,
    pub ledger_opens: u64,
    pub devmap_opens: u64,
    pub fts_opens: u64,
    pub workbench_cached: usize,
    pub ledger_cached: usize,
    pub devmap_cached: usize,
    pub fts_cached: usize,
}

/// Summary returned by [`StorageBroker::trim_idle`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrokerTrimReport {
    pub sqlite_trimmed: usize,
    pub devmap_evicted: usize,
    pub departed_pruned: usize,
}

struct PooledWorkbench {
    store: dc_store::Store,
    writable: bool,
    file_id: Option<FileId>,
    last_used: Instant,
}

struct PooledLedger {
    conn: Connection,
    file_id: Option<FileId>,
    last_used: Instant,
}

struct PooledFts {
    store: TranscriptFtsStore,
    file_id: Option<FileId>,
    last_used: Instant,
}

/// Single-owner SQLite handle pool shared across all connections to `wayloded`.
pub struct StorageBroker {
    workbench: Mutex<HashMap<PathBuf, Arc<Mutex<Option<PooledWorkbench>>>>>,
    ledger: Mutex<HashMap<PathBuf, Arc<Mutex<Option<PooledLedger>>>>>,
    devmap: Arc<DevmapPool>,
    fts: Mutex<HashMap<PathBuf, Arc<Mutex<Option<PooledFts>>>>>,
    workbench_opens: AtomicU64,
    ledger_opens: AtomicU64,
    fts_opens: AtomicU64,
}

impl Default for StorageBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl StorageBroker {
    pub fn new() -> Self {
        Self {
            workbench: Mutex::new(HashMap::new()),
            ledger: Mutex::new(HashMap::new()),
            devmap: Arc::new(DevmapPool::new()),
            fts: Mutex::new(HashMap::new()),
            workbench_opens: AtomicU64::new(0),
            ledger_opens: AtomicU64::new(0),
            fts_opens: AtomicU64::new(0),
        }
    }

    /// Returns diagnostic counters for SQLite opens and currently cached handles.
    pub fn stats(&self) -> BrokerStats {
        let workbench_cached = self
            .workbench
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|slot| slot.try_lock().map_or(true, |g| g.is_some()))
            .count();
        let ledger_cached = self
            .ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|slot| slot.try_lock().map_or(true, |g| g.is_some()))
            .count();
        let fts_cached = self
            .fts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|slot| slot.try_lock().map_or(true, |g| g.is_some()))
            .count();
        BrokerStats {
            workbench_opens: self.workbench_opens.load(Ordering::Relaxed),
            ledger_opens: self.ledger_opens.load(Ordering::Relaxed),
            devmap_opens: self.devmap.open_count(),
            fts_opens: self.fts_opens.load(Ordering::Relaxed),
            workbench_cached,
            ledger_cached,
            devmap_cached: self.devmap.cached_count(),
            fts_cached,
        }
    }

    fn workbench_slot(&self, path: &Path) -> Arc<Mutex<Option<PooledWorkbench>>> {
        let mut map = self.workbench.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(None))),
        )
    }

    fn ledger_slot(&self, path: &Path) -> Arc<Mutex<Option<PooledLedger>>> {
        let mut map = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(None))),
        )
    }

    fn fts_slot(&self, path: &Path) -> Arc<Mutex<Option<PooledFts>>> {
        let mut map = self.fts.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(None))),
        )
    }

    /// Executes a read-only operation against the pooled `workbench.sqlite`
    /// handle. Returns `Ok(None)` without creating a database if `profile_path`
    /// does not exist yet.
    pub fn with_workbench_read<T>(
        &self,
        profile_path: &Path,
        f: impl FnOnce(&dc_store::Store) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        check_path_no_symlinks(profile_path)?;
        let slot = self.workbench_slot(profile_path);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

        if !profile_path.exists() {
            *guard = None;
            return Ok(None);
        }

        let current_id = file_id(profile_path);
        let reusable = guard
            .as_ref()
            .is_some_and(|entry| current_id.is_some() && entry.file_id == current_id);
        if !reusable {
            let mut store =
                dc_store::Store::open_readonly(profile_path).map_err(|e| e.to_string())?;
            store.refuse_workbench_upgrades();
            self.workbench_opens.fetch_add(1, Ordering::Relaxed);
            *guard = Some(PooledWorkbench {
                store,
                writable: false,
                file_id: file_id(profile_path).or(current_id),
                last_used: Instant::now(),
            });
        }
        let entry = guard.as_mut().expect("workbench handle populated");
        entry.last_used = Instant::now();
        f(&entry.store).map(Some)
    }

    /// Executes a write operation against the pooled `workbench.sqlite` handle,
    /// serializing concurrent callers on the per-database mutex so concurrent
    /// `waylode-mcp` processes never hit cross-process `SQLITE_BUSY` retries.
    pub fn with_workbench_write<T>(
        &self,
        profile_path: &Path,
        create: bool,
        f: impl FnOnce(&dc_store::Store) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        check_path_no_symlinks(profile_path)?;
        let slot = self.workbench_slot(profile_path);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

        if !create && !profile_path.exists() {
            *guard = None;
            return Ok(None);
        }

        let current_id = file_id(profile_path);
        let reusable = guard.as_ref().is_some_and(|entry| {
            entry.writable && current_id.is_some() && entry.file_id == current_id
        });
        if !reusable {
            if create {
                if let Some(parent) = profile_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                    crate::storage::hygiene::tree::no_symlinks(parent)?;
                }
            }
            let opened = if create {
                dc_store::Store::open(profile_path)
            } else {
                dc_store::Store::open_existing(profile_path)
            };
            let mut store = opened.map_err(|e| e.to_string())?;
            store.refuse_workbench_upgrades();
            self.workbench_opens.fetch_add(1, Ordering::Relaxed);
            *guard = Some(PooledWorkbench {
                store,
                writable: true,
                file_id: file_id(profile_path).or(current_id),
                last_used: Instant::now(),
            });
        }
        let entry = guard.as_mut().expect("writable workbench handle populated");
        entry.last_used = Instant::now();
        f(&entry.store).map(Some)
    }

    /// Executes a paged ledger query + freshness read on a single pooled
    /// read-only `ledger.sqlite` connection validated via `FileId` and
    /// `ledger::open_readonly_checked` (symlink + repo-boundary checks).
    pub fn query_ledger_page_with_status(
        &self,
        repo_path: &str,
        query: &EventQuery,
        max_bytes: usize,
    ) -> Result<(Option<EventPage>, LedgerStatus), LedgerError> {
        let db_path = ledger::ledger_path(repo_path);
        let slot = self.ledger_slot(&db_path);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

        if !ledger::is_initialised(repo_path) {
            *guard = None;
            return Ok((None, ledger::status_readonly(repo_path)));
        }

        let current_id = file_id(&db_path);
        let reusable = guard
            .as_ref()
            .is_some_and(|entry| current_id.is_some() && entry.file_id == current_id);
        if !reusable {
            match ledger::open_readonly_checked(&db_path)? {
                Some(conn) => {
                    self.ledger_opens.fetch_add(1, Ordering::Relaxed);
                    *guard = Some(PooledLedger {
                        conn,
                        file_id: file_id(&db_path).or(current_id),
                        last_used: Instant::now(),
                    });
                }
                None => {
                    *guard = None;
                    return Ok((None, ledger::status_readonly(repo_path)));
                }
            }
        }
        let entry = guard.as_mut().expect("ledger handle populated");
        entry.last_used = Instant::now();
        ledger::query_page_and_status_on_conn(&entry.conn, repo_path, query, max_bytes)
    }

    /// Runs a `codeintel::*` query closure with the broker's warm `DevmapPool`
    /// installed on the current thread.
    pub fn with_devmap<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::codeintel::with_devmap_pool(&self.devmap, f)
    }

    /// Syncs and searches `transcript_fts.sqlite` using the broker's pooled
    /// `TranscriptFtsStore` handle (validated with symlink checks and `FileId`).
    pub fn search_provenance(
        &self,
        repo_path: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<TranscriptFtsHit>, String> {
        let db_path = fts_db_path(repo_path);
        check_path_no_symlinks(&db_path)?;
        let slot = self.fts_slot(&db_path);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

        let current_id = file_id(&db_path);
        let reusable = guard
            .as_ref()
            .is_some_and(|entry| current_id.is_some() && entry.file_id == current_id);
        if !reusable {
            let store = TranscriptFtsStore::open(&db_path)?;
            self.fts_opens.fetch_add(1, Ordering::Relaxed);
            *guard = Some(PooledFts {
                store,
                file_id: file_id(&db_path).or(current_id),
                last_used: Instant::now(),
            });
        }
        let entry = guard.as_mut().expect("fts handle populated");
        entry.last_used = Instant::now();
        let _ = entry.store.sync_repo_sources(repo_path);
        entry.store.search(query, limit)
    }

    /// Runs periodic idle maintenance: prunes handles whose backing file was
    /// removed/replaced (`FileId` mismatch) and runs `idle_trim::trim_sqlite_connection`
    /// on handles idle for at least `idle_threshold`.
    pub fn trim_idle(&self, idle_threshold: Duration) -> BrokerTrimReport {
        let now = Instant::now();
        let mut report = BrokerTrimReport::default();

        // 1) Workbench handles
        {
            let mut map = self.workbench.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|path, slot| {
                let Ok(mut guard) = slot.try_lock() else {
                    return true;
                };
                match guard.as_ref() {
                    Some(entry) => {
                        if entry.file_id.is_some() && file_id(path) != entry.file_id {
                            *guard = None;
                            report.departed_pruned += 1;
                            return false;
                        }
                        if now.saturating_duration_since(entry.last_used) >= idle_threshold
                            && trim_sqlite_connection(entry.store.connection())
                        {
                            report.sqlite_trimmed += 1;
                        }
                        true
                    }
                    None => false,
                }
            });
        }

        // 2) Ledger handles
        {
            let mut map = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|path, slot| {
                let Ok(mut guard) = slot.try_lock() else {
                    return true;
                };
                match guard.as_ref() {
                    Some(entry) => {
                        if entry.file_id.is_some() && file_id(path) != entry.file_id {
                            *guard = None;
                            report.departed_pruned += 1;
                            return false;
                        }
                        if now.saturating_duration_since(entry.last_used) >= idle_threshold
                            && trim_sqlite_connection(&entry.conn)
                        {
                            report.sqlite_trimmed += 1;
                        }
                        true
                    }
                    None => false,
                }
            });
        }

        // 3) Transcript FTS5 handles
        {
            let mut map = self.fts.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|path, slot| {
                let Ok(mut guard) = slot.try_lock() else {
                    return true;
                };
                match guard.as_ref() {
                    Some(entry) => {
                        if entry.file_id.is_some() && file_id(path) != entry.file_id {
                            *guard = None;
                            report.departed_pruned += 1;
                            return false;
                        }
                        if now.saturating_duration_since(entry.last_used) >= idle_threshold
                            && trim_sqlite_connection(entry.store.connection())
                        {
                            report.sqlite_trimmed += 1;
                        }
                        true
                    }
                    None => false,
                }
            });
        }

        // 4) DevMap handles
        report.devmap_evicted = self.devmap.trim_idle(idle_threshold);
        report
    }
}

/// Refuses symlinks on `db_path` (if it exists) and on its existing parent
/// directory chain, fail-closed before any SQLite open.
fn check_path_no_symlinks(db_path: &Path) -> Result<(), String> {
    if db_path.symlink_metadata().is_ok() {
        crate::storage::hygiene::tree::no_symlinks(db_path)?;
        return Ok(());
    }
    for ancestor in db_path.ancestors().skip(1) {
        if ancestor.symlink_metadata().is_ok() {
            crate::storage::hygiene::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    Ok(())
}
