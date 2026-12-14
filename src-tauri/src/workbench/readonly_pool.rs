//! Shared bounded pool of read-only WAL SQLite connections for background
//! readers (`workbench-verification`, `workbench-ci-watch`, and
//! `sysload::sampler`).
//!
//! Holding private `Store` instances per background thread kept untrimmed
//! SQLite page caches alive across hibernation and duplicated connections to
//! the same profile. Pooling read-only connections here keeps board reads
//! isolated from background writer locks, automatically evicts connections
//! whose underlying file inode changed on disk, and lets
//! [`crate::idle_trim::run_idle_trim`] shrink every idle connection in one
//! pass.

use super::store_probe::FileId;
use dc_store::Store;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Maximum idle read-only connections retained per database path.
const DEFAULT_MAX_PER_PATH: usize = 4;

/// Bounded busy timeout for raw read-only probe connections.
const PROBE_BUSY_TIMEOUT: Duration = Duration::from_millis(50);

struct PooledStore {
    store: Store,
    file_id: FileId,
}

struct PooledRaw {
    conn: Connection,
    file_id: FileId,
}

#[derive(Default)]
struct PoolInner {
    stores: HashMap<PathBuf, Vec<PooledStore>>,
    raw: HashMap<PathBuf, Vec<PooledRaw>>,
}

/// Bounded read-only SQLite connection pool with inode validation and idle
/// memory trimming.
pub struct ReadOnlyPool {
    max_per_path: usize,
    inner: Mutex<PoolInner>,
}

impl ReadOnlyPool {
    /// Creates a new pool retaining at most `max_per_path` idle connections
    /// per database path.
    pub fn new(max_per_path: usize) -> Self {
        Self {
            max_per_path: max_per_path.max(1),
            inner: Mutex::new(PoolInner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Borrows a read-only [`dc_store::Store`] for `path`, runs `f`, and
    /// returns the connection to the pool if the file on disk still matches
    /// the opened inode.
    pub fn with_store<T, E>(
        &self,
        path: &Path,
        f: impl FnOnce(&Store) -> Result<T, E>,
    ) -> Result<T, ReadOnlyPoolError<E>> {
        let current_id = FileId::at(path).ok_or(ReadOnlyPoolError::Missing)?;
        let key = canonical_key(path);

        let pooled = {
            let mut inner = self.lock();
            pop_matching_store(&mut inner.stores, &key, current_id)
        };

        let entry = match pooled {
            Some(entry) => entry,
            None => {
                let store = Store::open_readonly(path)
                    .map_err(|e| ReadOnlyPoolError::Open(e.to_string()))?;
                PooledStore {
                    store,
                    file_id: current_id,
                }
            }
        };

        let result = f(&entry.store).map_err(ReadOnlyPoolError::Inner);

        // Only return the connection if the file on disk has not been replaced
        // while we held it.
        let still_same = FileId::at(path).is_some_and(|now| !entry.file_id.replaced_by(&now));
        if still_same {
            let mut inner = self.lock();
            let bucket = inner.stores.entry(key).or_default();
            if bucket.len() < self.max_per_path {
                bucket.push(entry);
            }
        }

        result
    }

    /// Borrows a read-only [`rusqlite::Connection`] for `path`.
    ///
    /// Reuses an idle pooled [`Store`] connection if one is already open for
    /// `path`; otherwise opens a lightweight `SQLITE_OPEN_READ_ONLY`
    /// connection pooled alongside it so `trim_idle` covers every reader.
    pub fn with_connection<T>(&self, path: &Path, f: impl FnOnce(&Connection) -> T) -> Option<T> {
        let current_id = FileId::at(path)?;
        let key = canonical_key(path);

        // Prefer reusing an already-open Store connection for the same DB so
        // `active_workbench_runs_present` shares connections with the drivers.
        let pooled_store = {
            let mut inner = self.lock();
            pop_matching_store(&mut inner.stores, &key, current_id)
        };
        if let Some(entry) = pooled_store {
            let out = f(entry.store.connection());
            let still_same = FileId::at(path).is_some_and(|now| !entry.file_id.replaced_by(&now));
            if still_same {
                let mut inner = self.lock();
                let bucket = inner.stores.entry(key).or_default();
                if bucket.len() < self.max_per_path {
                    bucket.push(entry);
                }
            }
            return Some(out);
        }

        let pooled_raw = {
            let mut inner = self.lock();
            pop_matching_raw(&mut inner.raw, &key, current_id)
        };
        let entry = match pooled_raw {
            Some(entry) => entry,
            None => {
                let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let conn = Connection::open_with_flags(path, flags).ok()?;
                let _ = conn.busy_timeout(PROBE_BUSY_TIMEOUT);
                PooledRaw {
                    conn,
                    file_id: current_id,
                }
            }
        };

        let out = f(&entry.conn);
        let still_same = FileId::at(path).is_some_and(|now| !entry.file_id.replaced_by(&now));
        if still_same {
            let mut inner = self.lock();
            let bucket = inner.raw.entry(key).or_default();
            if bucket.len() < self.max_per_path {
                bucket.push(entry);
            }
        }
        Some(out)
    }

    /// Runs `PRAGMA shrink_memory;` on every idle pooled connection, evicts
    /// connections whose underlying file was deleted or replaced, and returns
    /// the number of connections trimmed.
    pub fn trim_idle(&self) -> usize {
        let mut inner = self.lock();
        let mut trimmed = 0usize;

        inner.stores.retain(|path, bucket| {
            let current = FileId::at(path);
            bucket.retain(|entry| {
                let valid = current
                    .as_ref()
                    .is_some_and(|now| !entry.file_id.replaced_by(now));
                if valid
                    && entry
                        .store
                        .connection()
                        .execute_batch("PRAGMA shrink_memory;")
                        .is_ok()
                {
                    trimmed += 1;
                }
                valid
            });
            !bucket.is_empty()
        });

        inner.raw.retain(|path, bucket| {
            let current = FileId::at(path);
            bucket.retain(|entry| {
                let valid = current
                    .as_ref()
                    .is_some_and(|now| !entry.file_id.replaced_by(now));
                if valid && entry.conn.execute_batch("PRAGMA shrink_memory;").is_ok() {
                    trimmed += 1;
                }
                valid
            });
            !bucket.is_empty()
        });

        trimmed
    }

    /// Number of idle connections currently held across all paths.
    pub fn idle_connection_count(&self) -> usize {
        let inner = self.lock();
        let stores: usize = inner.stores.values().map(Vec::len).sum();
        let raw: usize = inner.raw.values().map(Vec::len).sum();
        stores + raw
    }

    /// Drops all idle connections held for `path` (e.g. during teardown or tests).
    #[cfg(test)]
    pub fn clear_path(&self, path: &Path) {
        let key = canonical_key(path);
        let mut inner = self.lock();
        inner.stores.remove(&key);
        inner.raw.remove(&key);
    }
}

/// Error returned by [`ReadOnlyPool::with_store`].
#[derive(Debug)]
pub enum ReadOnlyPoolError<E> {
    /// The database file does not exist on disk.
    Missing,
    /// Opening the read-only store failed.
    Open(String),
    /// The caller's closure returned an error.
    Inner(E),
}

fn canonical_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn pop_matching_store(
    map: &mut HashMap<PathBuf, Vec<PooledStore>>,
    key: &Path,
    current_id: FileId,
) -> Option<PooledStore> {
    let bucket = map.get_mut(key)?;
    while let Some(entry) = bucket.pop() {
        if !entry.file_id.replaced_by(&current_id) {
            return Some(entry);
        }
    }
    None
}

fn pop_matching_raw(
    map: &mut HashMap<PathBuf, Vec<PooledRaw>>,
    key: &Path,
    current_id: FileId,
) -> Option<PooledRaw> {
    let bucket = map.get_mut(key)?;
    while let Some(entry) = bucket.pop() {
        if !entry.file_id.replaced_by(&current_id) {
            return Some(entry);
        }
    }
    None
}

/// Process-wide shared read-only SQLite connection pool.
pub fn shared_readonly_pool() -> &'static ReadOnlyPool {
    static POOL: OnceLock<ReadOnlyPool> = OnceLock::new();
    POOL.get_or_init(|| ReadOnlyPool::new(DEFAULT_MAX_PER_PATH))
}

/// Trims every idle connection in [`shared_readonly_pool`]. Called by
/// [`crate::idle_trim::run_idle_trim`] when the app hibernates.
pub fn trim_idle() -> usize {
    shared_readonly_pool().trim_idle()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::WorkbenchState;

    #[test]
    fn pool_reuses_and_trims_readonly_connections_and_detects_inode_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = WorkbenchState::for_profile(&path);
        host.board_request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();

        let pool = ReadOnlyPool::new(2);
        let first_ptr: usize = pool
            .with_store(&path, |store| {
                let count: i64 = store
                    .connection()
                    .query_row("SELECT COUNT(*) FROM work_items", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, 0);
                Ok::<_, ()>(store.connection() as *const Connection as usize)
            })
            .unwrap();
        assert_eq!(pool.idle_connection_count(), 1);

        // Second checkout reuses the pooled connection rather than opening a new one.
        let second_ptr: usize = pool
            .with_store(&path, |store| {
                Ok::<_, ()>(store.connection() as *const Connection as usize)
            })
            .unwrap();
        assert_eq!(first_ptr, second_ptr);
        assert_eq!(pool.idle_connection_count(), 1);

        // with_connection also reuses the pooled Store connection.
        let reused_via_conn = pool
            .with_connection(&path, |conn| {
                conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                    .unwrap()
            })
            .unwrap();
        assert_eq!(reused_via_conn, 1);
        assert_eq!(pool.idle_connection_count(), 1);

        // trim_idle trims every pooled connection.
        assert_eq!(pool.trim_idle(), 1);

        #[cfg(unix)]
        {
            // Replacing the database file on disk evicts the stale inode on next access.
            let replacement = dir.path().join("replacement.sqlite");
            let replacement_host = WorkbenchState::for_profile(&replacement);
            replacement_host
                .board_request("items.list", r#"{"limit":1,"query":""}"#)
                .unwrap();
            drop(replacement_host);
            for suffix in ["-wal", "-shm"] {
                let mut companion = path.clone().into_os_string();
                companion.push(suffix);
                let _ = std::fs::remove_file(companion);
            }
            std::fs::rename(&replacement, &path).unwrap();

            let count = pool
                .with_store(&path, |store| {
                    Ok::<_, ()>(
                        store
                            .connection()
                            .query_row("SELECT COUNT(*) FROM work_items", [], |r| {
                                r.get::<_, i64>(0)
                            })
                            .unwrap(),
                    )
                })
                .unwrap();
            assert_eq!(count, 0);
            assert_eq!(pool.idle_connection_count(), 1);
        }
    }
}
