//! Content-addressed blob store and test-verdict index backed by WAL SQLite.
//!
//! Every write streams into a unique temporary file under `<root>/tmp/`, calls
//! `sync_all`, and atomically renames into `<root>/blobs/<prefix>/<sha256>`, so
//! concurrent worktree lanes can read and write simultaneously without ever
//! observing partial or corrupted artifacts.

use super::{CacheHealthTelemetry, CacheLayout};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS artifacts (
    digest TEXT PRIMARY KEY,
    namespace TEXT NOT NULL,
    logical_bytes INTEGER NOT NULL,
    physical_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_accessed_at INTEGER NOT NULL,
    hit_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_artifacts_lru
    ON artifacts (last_accessed_at ASC, digest ASC);

CREATE TABLE IF NOT EXISTS test_verdicts (
    input_digest TEXT PRIMARY KEY,
    repo_identity TEXT NOT NULL,
    target_id TEXT NOT NULL,
    toolchain_fp TEXT NOT NULL,
    command_args_hash TEXT NOT NULL,
    tree_oids_json TEXT NOT NULL,
    verdict_json TEXT NOT NULL,
    logical_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_accessed_at INTEGER NOT NULL,
    hit_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_verdicts_lru
    ON test_verdicts (last_accessed_at ASC, input_digest ASC);

CREATE TABLE IF NOT EXISTS stats (
    key TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
"#;

/// Metadata for an artifact stored in [`LocalCas`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredArtifact {
    pub digest: String,
    pub namespace: String,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub created_at: u64,
    pub last_accessed_at: u64,
    pub hit_count: u64,
}

/// A settled passing test verdict stored in [`LocalCas`] keyed by its canonical
/// input digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredVerdict {
    pub input_digest: String,
    pub repo_identity: String,
    pub target_id: String,
    pub toolchain_fp: String,
    pub command_args_hash: String,
    pub tree_oids_json: String,
    pub verdict_json: String,
    pub created_at: u64,
    pub last_accessed_at: u64,
    pub hit_count: u64,
}

/// Summary of an LRU eviction pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EvictionReport {
    pub evicted_artifacts: u64,
    pub evicted_verdicts: u64,
    pub freed_physical_bytes: u64,
    pub remaining_physical_bytes: u64,
}

/// Local content-addressed store with atomic writes and hard LRU byte-cap
/// eviction.
pub struct LocalCas {
    layout: CacheLayout,
    conn: Connection,
    max_bytes: u64,
}

impl LocalCas {
    /// Opens or initializes the local CAS at `root` with a hard LRU cap of
    /// `max_bytes`.
    pub fn open_with_cap(root: impl Into<PathBuf>, max_bytes: u64) -> Result<Self, String> {
        let layout = CacheLayout::under(root);
        layout.ensure_dirs()?;
        let conn = Connection::open(&layout.index_path).map_err(|e| {
            format!(
                "failed to open cache index {}: {e}",
                layout.index_path.display()
            )
        })?;
        conn.busy_timeout(Duration::from_millis(500))
            .map_err(|e| format!("failed to set cache busy timeout: {e}"))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|e| format!("failed to configure cache WAL mode: {e}"))?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("failed to initialize cache schema: {e}"))?;
        Ok(Self {
            layout,
            conn,
            max_bytes: max_bytes.max(1),
        })
    }

    /// Returns the filesystem layout owned by this store.
    #[must_use]
    pub fn layout(&self) -> &CacheLayout {
        &self.layout
    }

    /// Returns the currently configured hard LRU disk cap in bytes.
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Updates the configured hard LRU disk cap in bytes.
    pub fn set_max_bytes(&mut self, max_bytes: u64) {
        self.max_bytes = max_bytes.max(1);
    }

    /// Computes the canonical lowercase hex SHA-256 digest of `bytes`.
    #[must_use]
    pub fn hash_bytes(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hex_lower(&hasher.finalize())
    }

    /// Stores `payload` under its SHA-256 content digest using an atomic
    /// temp-file write + rename, records logical and physical byte sizes, and
    /// enforces the configured LRU byte cap.
    pub fn put_artifact(
        &mut self,
        namespace: &str,
        payload: &[u8],
    ) -> Result<StoredArtifact, String> {
        if namespace.trim().is_empty() {
            return Err("artifact namespace must not be empty".into());
        }
        let digest = Self::hash_bytes(payload);
        let blob_path = self.blob_path(&digest);
        let physical_bytes = write_atomic_blob(&self.layout.tmp_dir, &blob_path, payload)?;
        let logical_bytes = payload.len() as u64;
        let now = now_unix_nanos();

        self.conn
            .execute(
                r#"
                INSERT INTO artifacts (
                    digest, namespace, logical_bytes, physical_bytes,
                    created_at, last_accessed_at, hit_count
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 0)
                ON CONFLICT(digest) DO UPDATE SET
                    logical_bytes = excluded.logical_bytes,
                    physical_bytes = excluded.physical_bytes,
                    last_accessed_at = excluded.last_accessed_at
                "#,
                params![
                    digest,
                    namespace,
                    i64::try_from(logical_bytes).unwrap_or(i64::MAX),
                    i64::try_from(physical_bytes).unwrap_or(i64::MAX),
                    i64::try_from(now).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|e| format!("failed to index artifact {digest}: {e}"))?;

        let _ = self.evict_to_cap(self.max_bytes)?;

        Ok(StoredArtifact {
            digest,
            namespace: namespace.to_owned(),
            logical_bytes,
            physical_bytes,
            created_at: now,
            last_accessed_at: now,
            hit_count: 0,
        })
    }

    /// Fetches the raw payload for `digest` if present and verified against its
    /// SHA-256 hash. Updates LRU access timestamp and hit/miss telemetry.
    pub fn get_artifact(&mut self, digest: &str) -> Result<Option<Vec<u8>>, String> {
        if !is_sha256_hex(digest) {
            return Err(format!("invalid artifact digest: {digest:?}"));
        }
        let blob_path = self.blob_path(digest);
        let bytes = match fs::read(&blob_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = self
                    .conn
                    .execute("DELETE FROM artifacts WHERE digest = ?1", params![digest]);
                self.bump_stat("misses", 1);
                return Ok(None);
            }
            Err(e) => return Err(format!("failed to read blob {}: {e}", blob_path.display())),
        };
        // Fail closed on corruption: verify content digest before returning.
        if Self::hash_bytes(&bytes) != digest {
            let _ = fs::remove_file(&blob_path);
            let _ = self
                .conn
                .execute("DELETE FROM artifacts WHERE digest = ?1", params![digest]);
            self.bump_stat("misses", 1);
            return Ok(None);
        }
        let now = now_unix_nanos();
        let _ = self.conn.execute(
            "UPDATE artifacts SET last_accessed_at = ?2, hit_count = hit_count + 1 WHERE digest = ?1",
            params![digest, i64::try_from(now).unwrap_or(i64::MAX)],
        );
        self.bump_stat("hits", 1);
        Ok(Some(bytes))
    }

    /// Stores a settled passing test verdict keyed by its canonical
    /// `input_digest`, enforcing the configured LRU byte cap.
    pub fn put_verdict(&mut self, verdict: &StoredVerdict) -> Result<(), String> {
        if !is_sha256_hex(&verdict.input_digest) {
            return Err(format!(
                "invalid verdict input_digest: {:?}",
                verdict.input_digest
            ));
        }
        let now = now_unix_nanos();
        let logical_bytes = (verdict.verdict_json.len() + verdict.tree_oids_json.len()) as u64;
        self.conn
            .execute(
                r#"
                INSERT INTO test_verdicts (
                    input_digest, repo_identity, target_id, toolchain_fp,
                    command_args_hash, tree_oids_json, verdict_json,
                    logical_bytes, created_at, last_accessed_at, hit_count
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, 0)
                ON CONFLICT(input_digest) DO UPDATE SET
                    verdict_json = excluded.verdict_json,
                    logical_bytes = excluded.logical_bytes,
                    last_accessed_at = excluded.last_accessed_at
                "#,
                params![
                    verdict.input_digest,
                    verdict.repo_identity,
                    verdict.target_id,
                    verdict.toolchain_fp,
                    verdict.command_args_hash,
                    verdict.tree_oids_json,
                    verdict.verdict_json,
                    i64::try_from(logical_bytes).unwrap_or(i64::MAX),
                    i64::try_from(now).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|e| format!("failed to store test verdict: {e}"))?;
        let _ = self.evict_to_cap(self.max_bytes)?;
        Ok(())
    }

    /// Looks up a settled passing test verdict by its exact canonical
    /// `input_digest`. Updates LRU access timestamp and hit/miss telemetry.
    pub fn get_verdict(&mut self, input_digest: &str) -> Result<Option<StoredVerdict>, String> {
        if !is_sha256_hex(input_digest) {
            return Err(format!("invalid verdict input_digest: {input_digest:?}"));
        }
        let row = self
            .conn
            .query_row(
                r#"
                SELECT input_digest, repo_identity, target_id, toolchain_fp,
                       command_args_hash, tree_oids_json, verdict_json,
                       created_at, last_accessed_at, hit_count
                FROM test_verdicts
                WHERE input_digest = ?1
                "#,
                params![input_digest],
                |row| {
                    Ok(StoredVerdict {
                        input_digest: row.get(0)?,
                        repo_identity: row.get(1)?,
                        target_id: row.get(2)?,
                        toolchain_fp: row.get(3)?,
                        command_args_hash: row.get(4)?,
                        tree_oids_json: row.get(5)?,
                        verdict_json: row.get(6)?,
                        created_at: row.get::<_, i64>(7)?.max(0) as u64,
                        last_accessed_at: row.get::<_, i64>(8)?.max(0) as u64,
                        hit_count: row.get::<_, i64>(9)?.max(0) as u64,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("failed to query test verdict: {e}"))?;

        match row {
            Some(mut verdict) => {
                let now = now_unix_nanos();
                let _ = self.conn.execute(
                    "UPDATE test_verdicts SET last_accessed_at = ?2, hit_count = hit_count + 1 WHERE input_digest = ?1",
                    params![input_digest, i64::try_from(now).unwrap_or(i64::MAX)],
                );
                verdict.last_accessed_at = now;
                verdict.hit_count = verdict.hit_count.saturating_add(1);
                self.bump_stat("hits", 1);
                Ok(Some(verdict))
            }
            None => {
                self.bump_stat("misses", 1);
                Ok(None)
            }
        }
    }

    /// Enforces a hard LRU disk cap of `cap_bytes` across cached artifacts and
    /// test verdicts. Unlinking evicted blobs on Unix never breaks active
    /// readers that already hold an open file descriptor.
    pub fn evict_to_cap(&mut self, cap_bytes: u64) -> Result<EvictionReport, String> {
        let mut total_physical = self.total_physical_bytes()?;
        let mut report = EvictionReport {
            remaining_physical_bytes: total_physical,
            ..EvictionReport::default()
        };
        if total_physical <= cap_bytes {
            return Ok(report);
        }

        // First evict least-recently-used artifacts (oldest last_accessed_at).
        let candidates: Vec<(String, u64)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT digest, physical_bytes FROM artifacts ORDER BY last_accessed_at ASC, digest ASC")
                .map_err(|e| format!("failed to prepare LRU query: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?.max(0) as u64,
                    ))
                })
                .map_err(|e| format!("failed to query LRU candidates: {e}"))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| format!("failed to read LRU row: {e}"))?);
            }
            out
        };

        for (digest, phys) in candidates {
            if total_physical <= cap_bytes {
                break;
            }
            let blob_path = self.blob_path(&digest);
            if let Err(e) = fs::remove_file(&blob_path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    continue;
                }
            }
            let _ = self
                .conn
                .execute("DELETE FROM artifacts WHERE digest = ?1", params![digest]);
            total_physical = total_physical.saturating_sub(phys);
            report.evicted_artifacts += 1;
            report.freed_physical_bytes = report.freed_physical_bytes.saturating_add(phys);
        }

        // If still over cap, evict oldest test verdicts as well.
        if total_physical > cap_bytes {
            let verdicts: Vec<(String, u64)> = {
                let mut stmt = self
                    .conn
                    .prepare("SELECT input_digest, logical_bytes FROM test_verdicts ORDER BY last_accessed_at ASC, input_digest ASC")
                    .map_err(|e| format!("failed to prepare verdict LRU query: {e}"))?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?.max(0) as u64,
                        ))
                    })
                    .map_err(|e| format!("failed to query verdict LRU candidates: {e}"))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(|e| format!("failed to read verdict LRU row: {e}"))?);
                }
                out
            };

            for (digest, bytes) in verdicts {
                if total_physical <= cap_bytes {
                    break;
                }
                let _ = self.conn.execute(
                    "DELETE FROM test_verdicts WHERE input_digest = ?1",
                    params![digest],
                );
                total_physical = total_physical.saturating_sub(bytes);
                report.evicted_verdicts += 1;
                report.freed_physical_bytes = report.freed_physical_bytes.saturating_add(bytes);
            }
        }

        let evicted_total = report.evicted_artifacts + report.evicted_verdicts;
        if evicted_total > 0 {
            self.bump_stat("evictions", evicted_total);
            self.set_stat("last_eviction_at", now_unix_secs());
        }
        report.remaining_physical_bytes = total_physical;
        Ok(report)
    }

    /// Returns a snapshot of current cache size, counts, hits, misses, and
    /// evictions.
    #[must_use]
    pub fn health(
        &self,
        daemon_running: bool,
        degraded_reason: Option<String>,
    ) -> CacheHealthTelemetry {
        let (art_count, art_logical, art_physical): (u64, u64, u64) = self
            .conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(logical_bytes), 0), COALESCE(SUM(physical_bytes), 0) FROM artifacts",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?.max(0) as u64,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                },
            )
            .unwrap_or((0, 0, 0));
        let (verdict_count, verdict_logical): (u64, u64) = self
            .conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(logical_bytes), 0) FROM test_verdicts",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?.max(0) as u64,
                        r.get::<_, i64>(1)?.max(0) as u64,
                    ))
                },
            )
            .unwrap_or((0, 0));
        let last_eviction = self.get_stat("last_eviction_at");
        CacheHealthTelemetry {
            root: self.layout.root.display().to_string(),
            daemon_running,
            max_bytes: self.max_bytes,
            logical_bytes: art_logical.saturating_add(verdict_logical),
            physical_bytes: art_physical.saturating_add(verdict_logical),
            artifact_count: art_count,
            verdict_count,
            hits: self.get_stat("hits"),
            misses: self.get_stat("misses"),
            evictions: self.get_stat("evictions"),
            last_eviction_at: (last_eviction > 0).then_some(last_eviction),
            degraded_reason,
        }
    }

    fn total_physical_bytes(&self) -> Result<u64, String> {
        let art: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(physical_bytes), 0) FROM artifacts",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("failed to sum artifact physical bytes: {e}"))?;
        let verd: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(logical_bytes), 0) FROM test_verdicts",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("failed to sum verdict bytes: {e}"))?;
        Ok((art.max(0) as u64).saturating_add(verd.max(0) as u64))
    }

    fn blob_path(&self, digest: &str) -> PathBuf {
        let prefix = digest.get(..2).unwrap_or("00");
        self.layout.blobs_dir.join(prefix).join(digest)
    }

    fn bump_stat(&self, key: &str, delta: u64) {
        let _ = self.conn.execute(
            r#"
            INSERT INTO stats (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = value + excluded.value
            "#,
            params![key, i64::try_from(delta).unwrap_or(i64::MAX)],
        );
    }

    fn set_stat(&self, key: &str, value: u64) {
        let _ = self.conn.execute(
            r#"
            INSERT INTO stats (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
            params![key, i64::try_from(value).unwrap_or(i64::MAX)],
        );
    }

    fn get_stat(&self, key: &str) -> u64 {
        self.conn
            .query_row(
                "SELECT value FROM stats WHERE key = ?1",
                params![key],
                |r| r.get::<_, i64>(0),
            )
            .ok()
            .map_or(0, |v| v.max(0) as u64)
    }
}

/// Writes `payload` to a unique temporary file in `tmp_dir`, flushes to disk,
/// and atomically renames it into `dest`. Returns the physical bytes occupied
/// on disk.
fn write_atomic_blob(tmp_dir: &Path, dest: &Path, payload: &[u8]) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create blob dir {}: {e}", parent.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = tmp_dir.join(format!("blob-{}-{seq}.tmp", std::process::id()));
    let write_res = (|| -> Result<u64, String> {
        let mut file = File::create(&tmp_path)
            .map_err(|e| format!("failed to create temp blob {}: {e}", tmp_path.display()))?;
        file.write_all(payload)
            .map_err(|e| format!("failed to write temp blob {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync temp blob {}: {e}", tmp_path.display()))?;
        let phys = physical_bytes_of(&file.metadata().map_err(|e| e.to_string())?);
        drop(file);
        fs::rename(&tmp_path, dest)
            .map_err(|e| format!("failed to rename temp blob into {}: {e}", dest.display()))?;
        Ok(phys)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn physical_bytes_of(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let blocks = meta.blocks().saturating_mul(512);
        if blocks > 0 {
            return blocks;
        }
        meta.len()
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn temp_root(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "waylode-cas-test-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn atomic_put_and_get_roundtrip_and_corruption_fails_closed() {
        let root = temp_root("roundtrip");
        let mut cas = LocalCas::open_with_cap(&root, 1024 * 1024).expect("open cas");
        let payload = b"compiled rust object bytes";
        let stored = cas.put_artifact("rustc", payload).expect("put artifact");
        assert_eq!(stored.logical_bytes, payload.len() as u64);
        assert_eq!(
            cas.get_artifact(&stored.digest).expect("get"),
            Some(payload.to_vec())
        );

        // Corrupt the on-disk blob and confirm get_artifact fails closed.
        let blob_path = cas.blob_path(&stored.digest);
        fs::write(&blob_path, b"corrupted").expect("corrupt blob");
        assert_eq!(cas.get_artifact(&stored.digest).expect("corrupt get"), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_atomic_writes_never_corrupt_artifacts() {
        let root = Arc::new(temp_root("concurrent"));
        // Initialize schema once so SQLite WAL is ready before threads race.
        let _init = LocalCas::open_with_cap(root.as_ref(), 64 * 1024 * 1024).expect("init");
        let payload: Arc<Vec<u8>> = Arc::new((0..8192).map(|i| (i % 251) as u8).collect());
        let expected_digest = LocalCas::hash_bytes(&payload);

        let mut handles = Vec::new();
        for _ in 0..8 {
            let root = Arc::clone(&root);
            let payload = Arc::clone(&payload);
            handles.push(thread::spawn(move || {
                let mut cas =
                    LocalCas::open_with_cap(root.as_ref(), 64 * 1024 * 1024).expect("thread open");
                let stored = cas.put_artifact("rustc", &payload).expect("thread put");
                assert_eq!(stored.digest, LocalCas::hash_bytes(&payload));
                let read_back = cas
                    .get_artifact(&stored.digest)
                    .expect("thread get")
                    .expect("blob must exist");
                assert_eq!(read_back, *payload);
            }));
        }
        for h in handles {
            h.join().expect("thread join");
        }
        let mut cas = LocalCas::open_with_cap(root.as_ref(), 64 * 1024 * 1024).expect("verify");
        assert_eq!(
            cas.get_artifact(&expected_digest).expect("get"),
            Some((*payload).clone())
        );
        let _ = fs::remove_dir_all(root.as_ref());
    }

    #[test]
    fn lru_eviction_enforces_hard_byte_cap_and_keeps_recent_entries() {
        let root = temp_root("lru");
        // Write 3 blobs of ~16 KiB each with a cap of 36 KiB.
        let blob_a = vec![b'a'; 16 * 1024];
        let blob_b = vec![b'b'; 16 * 1024];
        let blob_c = vec![b'c'; 16 * 1024];

        let mut cas = LocalCas::open_with_cap(&root, 1024 * 1024).expect("open");
        let a = cas.put_artifact("rustc", &blob_a).expect("put a");
        let b = cas.put_artifact("rustc", &blob_b).expect("put b");
        // Touch `a` so `b` becomes the least recently used entry.
        assert_eq!(
            cas.get_artifact(&a.digest).expect("touch a"),
            Some(blob_a.clone())
        );
        let cap = a.physical_bytes.saturating_add(b.physical_bytes);
        cas.set_max_bytes(cap);
        let c = cas.put_artifact("rustc", &blob_c).expect("put c");

        let health = cas.health(false, None);
        assert!(
            health.physical_bytes <= cap,
            "physical bytes {} should stay <= cap {}",
            health.physical_bytes,
            cap
        );
        assert!(health.evictions >= 1, "expected at least one LRU eviction");
        // `b` was least-recently-used and should be evicted; `c` (and `a` if within cap) kept.
        assert_eq!(cas.get_artifact(&b.digest).expect("get b"), None);
        assert_eq!(cas.get_artifact(&c.digest).expect("get c"), Some(blob_c));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verdict_put_and_get_roundtrip() {
        let root = temp_root("verdict");
        let mut cas = LocalCas::open_with_cap(&root, 1024 * 1024).expect("open");
        let digest = LocalCas::hash_bytes(b"target-input-spec");
        let verdict = StoredVerdict {
            input_digest: digest.clone(),
            repo_identity: "local:/tmp/repo/.git".into(),
            target_id: "crate::foo".into(),
            toolchain_fp: "rustc 1.100.0".into(),
            command_args_hash: LocalCas::hash_bytes(b"cargo test"),
            tree_oids_json: r#"{"src":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#.into(),
            verdict_json: r#"{"state":"settled","outcome":"passed"}"#.into(),
            created_at: 0,
            last_accessed_at: 0,
            hit_count: 0,
        };
        cas.put_verdict(&verdict).expect("put verdict");
        let got = cas
            .get_verdict(&digest)
            .expect("get verdict")
            .expect("verdict present");
        assert_eq!(got.target_id, "crate::foo");
        assert_eq!(got.hit_count, 1);
        let _ = fs::remove_dir_all(&root);
    }
}
