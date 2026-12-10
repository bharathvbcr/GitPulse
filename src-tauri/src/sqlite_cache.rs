//! Bounded process-local SQLite handle cache.
//!
//! Long-lived control-plane processes (`waylode-mcp`, `wayloded`, and desktop
//! provenance search) reuse open SQLite handles keyed by canonical path and
//! open mode so warm requests avoid repeating WAL pragmas, schema DDL, and
//! migration checks.
//!
//! Safety and fd-hygiene model (mirroring `ledger::mod`):
//! - Every cached handle remembers the database file's [`FileId`] (device +
//!   inode on Unix, volume serial + 128-bit file ID on Windows). If a worktree
//!   or `.devcouncil/` directory is deleted or replaced underneath a running
//!   process, the next access or [`SqliteHandleCache::prune_departed`] drops
//!   the stale descriptor and reopens cleanly.
//! - Callers supply a `revalidate` hook that runs before every cached or fresh
//!   use (for example, `ledger`'s no-symlink, inside-repository checks).
//! - Entries are capped at `max_entries` (evicting the least-recently-used
//!   idle slot) and closed after [`DEFAULT_IDLE_CLOSE_AFTER`] of inactivity so
//!   long-lived sessions never leak file descriptors or hold Windows files open
//!   indefinitely.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default maximum number of cached SQLite handles per cache instance.
pub(crate) const DEFAULT_MAX_ENTRIES: usize = 32;

/// Default inactivity window before an idle cached handle is closed.
pub(crate) const DEFAULT_IDLE_CLOSE_AFTER: Duration = Duration::from_secs(60);

/// Whether a cached SQLite handle was opened read-only or read-write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum OpenMode {
    ReadOnly,
    ReadWrite,
}

/// Cache key combining a normalized database path and its open mode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub(crate) path: PathBuf,
    pub(crate) mode: OpenMode,
}

impl CacheKey {
    /// Builds a cache key by canonicalizing the parent directory (so symlinked
    /// workspace aliases collapse to one entry) while preserving the final
    /// filename untouched (so symlink checks on the database file itself are
    /// never bypassed).
    pub(crate) fn new(path: &Path, mode: OpenMode) -> Self {
        let normalized = normalize_db_path(path);
        Self {
            path: normalized,
            mode,
        }
    }
}

fn normalize_db_path(path: &Path) -> PathBuf {
    let Some(parent) = path.parent() else {
        return path.to_path_buf();
    };
    let Some(file_name) = path.file_name() else {
        return path.to_path_buf();
    };
    match std::fs::canonicalize(parent) {
        Ok(canon_parent) => canon_parent.join(file_name),
        Err(_) => path.to_path_buf(),
    }
}

/// Device and inode (Unix) or volume serial and 128-bit file ID (Windows) of a
/// database file. Used to detect deletion or replacement underneath a cached
/// handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId(u64, u128);

#[cfg(unix)]
pub(crate) fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| FileId(meta.dev(), u128::from(meta.ino())))
}

#[cfg(windows)]
pub(crate) fn file_id(path: &Path) -> Option<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .access_mode(0x80)
        .share_mode(1 | 2 | 4)
        .custom_flags(0x0020_0000 | 0x0200_0000)
        .open(path)
        .ok()?;
    let (volume, id) = crate::fs_entry::windows_file_identity(&file).ok()?;
    Some(FileId(volume, u128::from_le_bytes(id)))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_id(_path: &Path) -> Option<FileId> {
    None
}

/// Monotonic millisecond clock since first call in this process.
pub(crate) fn idle_clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

struct Live<T> {
    handle: T,
    file: Option<FileId>,
}

struct Slot<T> {
    inner: Mutex<Option<Live<T>>>,
    last_used_ms: AtomicU64,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(None),
            last_used_ms: AtomicU64::new(0),
        }
    }
}

/// Bounded process-local cache of SQLite handles (`Connection`, `Store`, etc.).
pub(crate) struct SqliteHandleCache<T: Send + 'static> {
    name: &'static str,
    max_entries: usize,
    idle_close_after: Duration,
    entries: Mutex<HashMap<CacheKey, Arc<Slot<T>>>>,
    idle_closer_armed: AtomicBool,
    open_count: AtomicU64,
}

impl<T: Send + 'static> SqliteHandleCache<T> {
    /// Creates a bounded cache with the given capacity and default idle window.
    pub(crate) fn new(name: &'static str, max_entries: usize) -> Self {
        Self {
            name,
            max_entries: max_entries.max(1),
            idle_close_after: DEFAULT_IDLE_CLOSE_AFTER,
            entries: Mutex::new(HashMap::new()),
            idle_closer_armed: AtomicBool::new(false),
            open_count: AtomicU64::new(0),
        }
    }

    /// Runs `f` against the cached handle for `key`, opening it on demand.
    ///
    /// `revalidate` runs before every cached reuse and before every fresh open;
    /// if it returns `Err`, any cached handle in the slot is dropped first.
    /// If the database file's [`FileId`] changed since the handle was opened,
    /// the stale handle is dropped and `open` is invoked to create a fresh one.
    pub(crate) fn with_handle<R, E>(
        &'static self,
        key: CacheKey,
        revalidate: impl Fn(&Path) -> Result<(), E>,
        open: impl FnOnce(&Path) -> Result<T, E>,
        f: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let slot = self.checkout_slot(&key);
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Err(err) = revalidate(&key.path) {
            *guard = None;
            return Err(err);
        }

        if guard
            .as_ref()
            .is_some_and(|live| live.file.is_some() && file_id(&key.path) != live.file)
        {
            *guard = None;
        }

        if guard.is_none() {
            let handle = open(&key.path)?;
            self.open_count.fetch_add(1, Ordering::Relaxed);
            *guard = Some(Live {
                handle,
                file: file_id(&key.path),
            });
        }

        let live = guard
            .as_mut()
            .expect("slot populated immediately before use");
        let result = f(&mut live.handle);
        slot.last_used_ms.store(idle_clock_ms(), Ordering::Release);
        drop(guard);
        self.arm_idle_close();
        result
    }

    /// Runs `f` on a non-static cache instance (primarily for unit tests).
    #[cfg(test)]
    pub(crate) fn with_handle_local<R, E>(
        &self,
        key: CacheKey,
        revalidate: impl Fn(&Path) -> Result<(), E>,
        open: impl FnOnce(&Path) -> Result<T, E>,
        f: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let slot = self.checkout_slot(&key);
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Err(err) = revalidate(&key.path) {
            *guard = None;
            return Err(err);
        }

        if guard
            .as_ref()
            .is_some_and(|live| live.file.is_some() && file_id(&key.path) != live.file)
        {
            *guard = None;
        }

        if guard.is_none() {
            let handle = open(&key.path)?;
            self.open_count.fetch_add(1, Ordering::Relaxed);
            *guard = Some(Live {
                handle,
                file: file_id(&key.path),
            });
        }

        let live = guard
            .as_mut()
            .expect("slot populated immediately before use");
        let result = f(&mut live.handle);
        slot.last_used_ms.store(idle_clock_ms(), Ordering::Release);
        result
    }

    fn checkout_slot(&self, key: &CacheKey) -> Arc<Slot<T>> {
        let mut reg = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !reg.contains_key(key) {
            prune_departed(&mut reg);
            if reg.len() >= self.max_entries {
                evict_lru_idle(&mut reg);
            }
        }
        Arc::clone(reg.entry(key.clone()).or_default())
    }

    /// Evicts a cached entry for `key` if present and not actively borrowed.
    pub(crate) fn evict(&self, key: &CacheKey) {
        let mut reg = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = reg.get(key) {
            if let Ok(mut guard) = slot.inner.try_lock() {
                *guard = None;
            }
            if Arc::strong_count(slot) == 1 {
                reg.remove(key);
            }
        }
    }

    /// Evicts both read-only and read-write entries for `path`.
    pub(crate) fn evict_path(&self, path: &Path) {
        self.evict(&CacheKey::new(path, OpenMode::ReadOnly));
        self.evict(&CacheKey::new(path, OpenMode::ReadWrite));
    }

    /// Closes every idle handle unused for at least `idle_for` as of `now_ms`,
    /// returning `(closed, still_open)`.
    pub(crate) fn close_idle(&self, idle_for: Duration, now_ms: u64) -> (usize, usize) {
        let idle_ms = u64::try_from(idle_for.as_millis()).unwrap_or(u64::MAX);
        let Ok(mut reg) = self.entries.lock() else {
            return (0, 0);
        };
        let (mut closed, mut still_open) = (0usize, 0usize);
        let mut removable = Vec::new();
        for (key, slot) in reg.iter() {
            let Ok(mut guard) = slot.inner.try_lock() else {
                still_open += 1;
                continue;
            };
            if guard.is_none() {
                if Arc::strong_count(slot) == 1 {
                    removable.push(key.clone());
                }
                continue;
            }
            let last = slot.last_used_ms.load(Ordering::Acquire);
            if Arc::strong_count(slot) == 1 && now_ms.saturating_sub(last) >= idle_ms {
                *guard = None;
                closed += 1;
                removable.push(key.clone());
            } else {
                still_open += 1;
            }
        }
        for key in removable {
            if reg.get(&key).is_some_and(|s| Arc::strong_count(s) == 1) {
                reg.remove(&key);
            }
        }
        (closed, still_open)
    }

    /// Runs a best-effort non-blocking trim callback on every currently open,
    /// uncontended handle, returning the count of handles where `trim_fn`
    /// returned `true`.
    pub(crate) fn trim_idle(&self, trim_fn: impl Fn(&mut T) -> bool) -> usize {
        let slots: Vec<Arc<Slot<T>>> = {
            let Ok(reg) = self.entries.try_lock() else {
                return 0;
            };
            reg.values().cloned().collect()
        };
        let mut trimmed = 0usize;
        for slot in slots {
            let Ok(mut guard) = slot.inner.try_lock() else {
                continue;
            };
            let Some(live) = guard.as_mut() else {
                continue;
            };
            if trim_fn(&mut live.handle) {
                trimmed += 1;
            }
        }
        trimmed
    }

    /// Number of cold opens performed by this cache instance (useful for tests
    /// and diagnostics).
    #[cfg(test)]
    pub(crate) fn open_count(&self) -> u64 {
        self.open_count.load(Ordering::Relaxed)
    }

    /// Number of slots currently tracked by this cache (useful for tests).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.lock().map(|reg| reg.len()).unwrap_or_default()
    }

    fn arm_idle_close(&'static self) {
        if cfg!(test) {
            return;
        }
        if self.idle_closer_armed.swap(true, Ordering::AcqRel) {
            return;
        }
        let thread_name = format!("sqlite-cache-idle-{}", self.name);
        let spawned = crate::supervisor::spawn_once(&thread_name, self.name, move || loop {
            std::thread::sleep(self.idle_close_after);
            let (_, still_open) = self.close_idle(self.idle_close_after, idle_clock_ms());
            if still_open > 0 {
                continue;
            }
            self.idle_closer_armed.store(false, Ordering::Release);
            let reopened = self.entries.lock().is_ok_and(|reg| {
                reg.values()
                    .any(|slot| slot.inner.try_lock().map_or(true, |g| g.is_some()))
            });
            if !reopened || self.idle_closer_armed.swap(true, Ordering::AcqRel) {
                return;
            }
        });
        if let Err(error) = spawned {
            self.idle_closer_armed.store(false, Ordering::Release);
            log::warn!(
                target: "sqlite_cache",
                "idle closer for {} did not start: {error}",
                self.name
            );
        }
    }
}

/// Drops entries whose database file was deleted or replaced, or whose slot is
/// empty, while leaving actively borrowed slots untouched.
fn prune_departed<T>(reg: &mut HashMap<CacheKey, Arc<Slot<T>>>) {
    reg.retain(|key, slot| {
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        let Ok(live) = slot.inner.try_lock() else {
            return true;
        };
        match live.as_ref() {
            Some(live) => live.file.is_none() || file_id(&key.path) == live.file,
            None => false,
        }
    });
}

/// Evicts the least-recently-used idle slot so the cache stays bounded.
fn evict_lru_idle<T>(reg: &mut HashMap<CacheKey, Arc<Slot<T>>>) {
    let victim = reg
        .iter()
        .filter(|(_, slot)| Arc::strong_count(slot) == 1 && slot.inner.try_lock().is_ok())
        .min_by_key(|(_, slot)| slot.last_used_ms.load(Ordering::Acquire))
        .map(|(key, _)| key.clone());
    if let Some(key) = victim {
        reg.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn create_sqlite(path: &Path, marker: &str) {
        let conn = Connection::open(path).expect("create sqlite");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (val TEXT NOT NULL);
             DELETE FROM meta;",
        )
        .expect("init meta");
        conn.execute("INSERT INTO meta (val) VALUES (?1)", [marker])
            .expect("insert marker");
    }

    fn read_marker(conn: &Connection) -> String {
        conn.query_row("SELECT val FROM meta LIMIT 1", [], |r| r.get(0))
            .expect("read marker")
    }

    #[test]
    fn reuses_handle_and_reopens_after_replacement_or_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.sqlite");
        create_sqlite(&db, "v1");

        let cache: SqliteHandleCache<Connection> = SqliteHandleCache::new("unit", 4);
        let key = CacheKey::new(&db, OpenMode::ReadOnly);

        let v1_first = cache
            .with_handle_local(
                key.clone(),
                |_| Ok::<(), String>(()),
                |p| Connection::open(p).map_err(|e| e.to_string()),
                |conn| Ok(read_marker(conn)),
            )
            .unwrap();
        let v1_second = cache
            .with_handle_local(
                key.clone(),
                |_| Ok::<(), String>(()),
                |p| Connection::open(p).map_err(|e| e.to_string()),
                |conn| Ok(read_marker(conn)),
            )
            .unwrap();
        assert_eq!(v1_first, "v1");
        assert_eq!(v1_second, "v1");
        assert_eq!(cache.open_count(), 1, "warm call must reuse cached handle");

        // Replace the file atomically with a new inode.
        let replacement = dir.path().join("replacement.sqlite");
        create_sqlite(&replacement, "v2");
        std::fs::rename(&replacement, &db).unwrap();

        let v2 = cache
            .with_handle_local(
                key.clone(),
                |_| Ok::<(), String>(()),
                |p| Connection::open(p).map_err(|e| e.to_string()),
                |conn| Ok(read_marker(conn)),
            )
            .unwrap();
        assert_eq!(v2, "v2");
        assert_eq!(
            cache.open_count(),
            2,
            "replaced file identity must trigger eviction and clean reopen"
        );

        // Deleting the file causes revalidation/open to drop the stale handle.
        std::fs::remove_file(&db).unwrap();
        let missing: Result<String, String> = cache.with_handle_local(
            key,
            |p| {
                if p.exists() {
                    Ok(())
                } else {
                    Err("missing".to_string())
                }
            },
            |p| Connection::open(p).map_err(|e| e.to_string()),
            |conn| Ok(read_marker(conn)),
        );
        assert_eq!(missing.unwrap_err(), "missing");
    }

    #[test]
    fn enforces_capacity_bound_and_idle_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let cache: SqliteHandleCache<Connection> = SqliteHandleCache::new("bounded", 2);

        for i in 0..3 {
            let db = dir.path().join(format!("db-{i}.sqlite"));
            create_sqlite(&db, &format!("m-{i}"));
            let key = CacheKey::new(&db, OpenMode::ReadOnly);
            cache
                .with_handle_local(
                    key,
                    |_| Ok::<(), String>(()),
                    |p| Connection::open(p).map_err(|e| e.to_string()),
                    |conn| Ok(read_marker(conn)),
                )
                .unwrap();
        }
        assert!(
            cache.len() <= 2,
            "cache must stay bounded at max_entries=2, got {}",
            cache.len()
        );

        let (closed, still_open) = cache.close_idle(Duration::ZERO, idle_clock_ms() + 1);
        assert_eq!(closed, cache.open_count().min(2) as usize);
        assert_eq!(still_open, 0);
        assert_eq!(cache.len(), 0);
    }
}
