//! Bounded, credential-redacted disk replay cache for Mavi threads.
//!
//! Each thread's latest finished `MaviEntry` items (including Mavi-only lines
//! such as `mavi_turn_files` and host notices) are persisted under
//! `<config dir>/mavi-cache/<thread_key>.jsonl` with `0600` permissions on
//! Unix. Every line is passed through [`super::wire::prepare`] before hitting
//! disk so streaming deltas are excluded and credential shapes are redacted.
//!
//! Symlinked cache directories and symlinked cache files are rejected to
//! prevent symlink redirection attacks. Per-thread snapshots are capped at
//! [`MAX_THREAD_CACHE_BYTES`] (4 MiB, keeping the newest entries), and LRU
//! eviction bounds total thread count ([`MAX_CACHED_THREADS`]) and total disk
//! usage ([`MAX_TOTAL_CACHE_BYTES`]).

use super::history::History;
use super::session::MaviEntry;
use super::wire;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Subdirectory under Waylode's config directory.
const CACHE_SUBDIR: &str = "mavi-cache";
/// Maximum serialized byte size of a single thread's replay cache file (4 MiB).
pub(crate) const MAX_THREAD_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of cached thread files retained before LRU eviction.
pub(crate) const MAX_CACHED_THREADS: usize = 48;
/// Maximum aggregate byte size across all cached thread files (64 MiB).
pub(crate) const MAX_TOTAL_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Cache file format version.
const CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    mavi_cache_meta: bool,
    version: u32,
    thread_key: String,
    conversation_id: Option<String>,
    turns: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredEntry {
    seq: u64,
    line: String,
    at_ms: u64,
}

/// Validates a thread key for safe use as a flat filename component.
pub(crate) fn valid_thread_key(key: &str) -> bool {
    let len = key.len();
    len > 0
        && len <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Default cache directory (`<config dir>/mavi-cache`).
pub(crate) fn default_cache_dir() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| dir.join(CACHE_SUBDIR))
}

/// Rejects symlinked cache directory and ensures it exists with mode `0700` on Unix.
fn ensure_safe_dir(dir: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err("Refusing to use symlinked Mavi cache directory.".into());
        }
        if !meta.is_dir() {
            return Err("Mavi cache path is not a directory.".into());
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("Could not create Mavi cache directory: {e}"))?;
        // Verify again in case of race with a symlink created before create().
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("Could not inspect Mavi cache directory: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Refusing to use symlinked Mavi cache directory.".into());
        }
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Could not create Mavi cache directory: {e}"))?;
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("Could not inspect Mavi cache directory: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Refusing to use symlinked Mavi cache directory.".into());
        }
    }
    Ok(())
}

/// Checks that `dir` is an existing, non-symlinked directory before reading.
fn check_readable_dir(dir: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("Refusing to read from symlinked Mavi cache directory.".into());
            }
            if !meta.is_dir() {
                return Err("Mavi cache path is not a directory.".into());
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Could not inspect Mavi cache directory: {e}")),
    }
}

fn cache_file_path(dir: &Path, thread_key: &str) -> Result<PathBuf, String> {
    if !valid_thread_key(thread_key) {
        return Err("Invalid Mavi thread key for cache.".into());
    }
    Ok(dir.join(format!("{thread_key}.jsonl")))
}

fn reject_symlink_file(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("Refusing to access symlinked Mavi cache file.".into())
        }
        Ok(meta) if !meta.is_file() => Err("Mavi cache path is not a regular file.".into()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not inspect Mavi cache file: {e}")),
    }
}

/// Persists a thread's replay snapshot into the default cache directory.
pub(crate) fn save_snapshot(
    thread_key: &str,
    conversation_id: Option<&str>,
    turns: u32,
    entries: &[MaviEntry],
) -> Result<(), String> {
    let Some(dir) = default_cache_dir() else {
        return Ok(());
    };
    save_snapshot_in(
        &dir,
        thread_key,
        conversation_id,
        turns,
        entries,
        MAX_THREAD_CACHE_BYTES,
        MAX_CACHED_THREADS,
        MAX_TOTAL_CACHE_BYTES,
    )
}

/// Persists a bounded, redacted snapshot in `dir` and enforces LRU eviction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_snapshot_in(
    dir: &Path,
    thread_key: &str,
    conversation_id: Option<&str>,
    turns: u32,
    entries: &[MaviEntry],
    max_thread_bytes: usize,
    max_threads: usize,
    max_total_bytes: usize,
) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    ensure_safe_dir(dir)?;
    let target = cache_file_path(dir, thread_key)?;
    reject_symlink_file(&target)?;

    let meta = CacheMeta {
        mavi_cache_meta: true,
        version: CACHE_VERSION,
        thread_key: thread_key.to_owned(),
        conversation_id: conversation_id.map(str::to_owned),
        turns,
    };
    let meta_line = serde_json::to_string(&meta)
        .map_err(|e| format!("Could not encode cache metadata: {e}"))?;

    // Slim and redact every line via wire::prepare, skipping live-only deltas.
    let mut prepared_lines: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        let prepared = wire::prepare(entry.line.clone());
        if !prepared.keep {
            continue;
        }
        let stored = StoredEntry {
            seq: entry.seq,
            line: prepared.text,
            at_ms: entry.at_ms,
        };
        if let Ok(encoded) = serde_json::to_string(&stored) {
            prepared_lines.push(encoded);
        }
    }
    if prepared_lines.is_empty() {
        return Ok(());
    }

    // Keep the newest entries that fit within `max_thread_bytes` (including header).
    let header_bytes = meta_line.len() + 1;
    let budget = max_thread_bytes.saturating_sub(header_bytes);
    let mut kept_rev: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for line in prepared_lines.iter().rev() {
        let needed = line.len() + 1;
        if used + needed > budget {
            break;
        }
        used += needed;
        kept_rev.push(line.as_str());
    }
    kept_rev.reverse();

    // Atomic write via temp file in the same directory with 0600 permissions.
    let tmp_name = format!(
        ".{thread_key}.{}.{}.tmp",
        std::process::id(),
        super::session::now_ms()
    );
    let tmp_path = dir.join(tmp_name);
    let write_res = (|| -> Result<(), String> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("Could not create Mavi cache temp file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        writeln!(file, "{meta_line}")
            .map_err(|e| format!("Could not write Mavi cache header: {e}"))?;
        for line in &kept_rev {
            writeln!(file, "{line}")
                .map_err(|e| format!("Could not write Mavi cache entry: {e}"))?;
        }
        file.flush()
            .map_err(|e| format!("Could not flush Mavi cache file: {e}"))?;
        drop(file);
        reject_symlink_file(&target)?;
        fs::rename(&tmp_path, &target)
            .map_err(|e| format!("Could not commit Mavi cache file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return write_res;
    }

    evict_lru_in(dir, max_threads, max_total_bytes, Some(&target));
    Ok(())
}

/// Evicts oldest cache files (by mtime) when count or total bytes exceed bounds.
fn evict_lru_in(dir: &Path, max_threads: usize, max_total_bytes: usize, keep: Option<&Path>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, SystemTime, usize)> = Vec::new();
    let mut total_bytes = 0usize;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let size = meta.len() as usize;
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        files.push((path, mtime, size));
    }
    if files.len() <= max_threads && total_bytes <= max_total_bytes {
        return;
    }
    // Oldest mtime first.
    files.sort_by_key(|(_, mtime, _)| *mtime);
    let mut count = files.len();
    for (path, _, size) in files {
        if count <= max_threads && total_bytes <= max_total_bytes {
            break;
        }
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(size);
        }
    }
}

struct LoadedSnapshot {
    meta: Option<CacheMeta>,
    entries: Vec<MaviEntry>,
}

fn read_snapshot_in(dir: &Path, thread_key: &str) -> Result<Option<LoadedSnapshot>, String> {
    if !check_readable_dir(dir)? {
        return Ok(None);
    }
    let path = cache_file_path(dir, thread_key)?;
    reject_symlink_file(&path)?;
    let file = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not open Mavi cache file: {e}")),
    };
    let reader = BufReader::new(file);
    let mut meta: Option<CacheMeta> = None;
    let mut entries: Vec<MaviEntry> = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 {
            if let Ok(parsed_meta) = serde_json::from_str::<CacheMeta>(trimmed) {
                if parsed_meta.mavi_cache_meta && parsed_meta.version == CACHE_VERSION {
                    meta = Some(parsed_meta);
                    continue;
                }
            }
        }
        if let Ok(stored) = serde_json::from_str::<StoredEntry>(trimmed) {
            entries.push(MaviEntry {
                seq: stored.seq,
                line: stored.line,
                at_ms: stored.at_ms,
            });
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    Ok(Some(LoadedSnapshot { meta, entries }))
}

/// Loads cached `MaviEntry` items for immediate UI rendering on relaunch.
pub(crate) fn load_entries(thread_key: &str) -> Result<Vec<MaviEntry>, String> {
    let Some(dir) = default_cache_dir() else {
        return Ok(Vec::new());
    };
    load_entries_in(&dir, thread_key)
}

pub(crate) fn load_entries_in(dir: &Path, thread_key: &str) -> Result<Vec<MaviEntry>, String> {
    Ok(read_snapshot_in(dir, thread_key)?
        .map(|s| s.entries)
        .unwrap_or_default())
}

/// Loads cached replay lines as a [`History`] for seeding a resumed live
/// session. Strips `mavi_exit` so the resumed session does not appear ended,
/// and validates `expected_conversation_id` when both are known.
pub(crate) fn load_history(
    thread_key: &str,
    expected_conversation_id: Option<&str>,
) -> Option<History> {
    let dir = default_cache_dir()?;
    load_history_in(&dir, thread_key, expected_conversation_id)
}

pub(crate) fn load_history_in(
    dir: &Path,
    thread_key: &str,
    expected_conversation_id: Option<&str>,
) -> Option<History> {
    let snapshot = read_snapshot_in(dir, thread_key).ok()??;
    if let (Some(expected), Some(recorded)) = (
        expected_conversation_id,
        snapshot
            .meta
            .as_ref()
            .and_then(|m| m.conversation_id.as_deref()),
    ) {
        if !expected.eq_ignore_ascii_case(recorded) {
            return None;
        }
    }

    let mut lines: Vec<String> = Vec::with_capacity(snapshot.entries.len() + 1);
    let mut max_turn: u32 = snapshot.meta.as_ref().map_or(0, |m| m.turns);
    for entry in snapshot.entries {
        if let Ok(val) = serde_json::from_str::<Value>(&entry.line) {
            match val.get("type").and_then(Value::as_str) {
                Some("mavi_exit") => continue,
                Some("mavi_user") => {
                    if let Some(t) = val.get("turn").and_then(Value::as_u64) {
                        max_turn = max_turn.max(t as u32);
                    }
                }
                _ => {}
            }
        }
        lines.push(entry.line);
    }
    if lines.is_empty() {
        return None;
    }
    if max_turn > 0 {
        lines.push(wire::synthetic(
            "mavi_history_end",
            json!({"turns": max_turn}),
        ));
    }
    Some(History {
        lines,
        turns: max_turn,
        // Cached `result` lines are replayed as-is, so their spend is
        // recounted from them rather than seeded here.
        cost_usd: 0.0,
        truncated: false,
        resumed: expected_conversation_id.map(str::to_owned),
    })
}

/// Deletes a thread's replay cache file (called when a user forgets a thread).
pub(crate) fn delete(thread_key: &str) -> Result<(), String> {
    let Some(dir) = default_cache_dir() else {
        return Ok(());
    };
    delete_in(&dir, thread_key)
}

pub(crate) fn delete_in(dir: &Path, thread_key: &str) -> Result<(), String> {
    if !check_readable_dir(dir)? {
        return Ok(());
    }
    let path = cache_file_path(dir, thread_key)?;
    reject_symlink_file(&path)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove Mavi cache file: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, value: Value) -> MaviEntry {
        MaviEntry {
            seq,
            line: value.to_string(),
            at_ms: 1_700_000_000_000 + seq,
        }
    }

    #[test]
    fn saves_redacted_entries_with_0600_and_preserves_turn_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("mavi-cache");
        let token = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let key = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let conv = "11111111-2222-3333-4444-555555555555";
        let entries = vec![
            entry(
                1,
                json!({"type": "mavi_user", "turn": 1, "text": "Fix auth", "at": 100}),
            ),
            // Streaming deltas must be dropped before hitting disk.
            entry(
                2,
                json!({"type": "stream_event", "event": {"type": "content_block_delta"}}),
            ),
            entry(
                3,
                json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": format!("SECRET={token}")}]}}),
            ),
            entry(
                4,
                json!({"type": "mavi_turn_files", "turn": 1, "available": true, "partial": false, "moved": [{"path": "src/auth.rs", "code": " M"}]}),
            ),
            entry(
                5,
                json!({"type": "mavi_exit", "exit": "exited with code 0", "ok": true, "stderr": []}),
            ),
        ];

        save_snapshot_in(
            &cache_dir,
            key,
            Some(conv),
            1,
            &entries,
            MAX_THREAD_CACHE_BYTES,
            MAX_CACHED_THREADS,
            MAX_TOTAL_CACHE_BYTES,
        )
        .unwrap();

        let file_path = cache_dir.join(format!("{key}.jsonl"));
        let raw = fs::read_to_string(&file_path).unwrap();
        assert!(!raw.contains(&token), "credential must be redacted on disk");
        assert!(
            !raw.contains("stream_event"),
            "deltas must not be written to disk"
        );
        assert!(
            raw.contains("mavi_turn_files"),
            "mavi_turn_files must survive persistence"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cache file must have 0600 permissions");
        }

        // Loading entries for immediate relaunch preserves everything including mavi_turn_files.
        let loaded = load_entries_in(&cache_dir, key).unwrap();
        assert_eq!(loaded.len(), 4);
        assert!(loaded
            .iter()
            .any(|e| e.line.contains("mavi_turn_files") && e.line.contains("src/auth.rs")));

        // Loading history for resume strips mavi_exit and validates conversation_id.
        let history = load_history_in(&cache_dir, key, Some(conv)).expect("cache hit");
        assert_eq!(history.turns, 1);
        assert!(history.lines.iter().all(|l| !l.contains("\"mavi_exit\"")));
        assert!(history.lines.iter().any(|l| l.contains("mavi_turn_files")));
        assert!(
            load_history_in(
                &cache_dir,
                key,
                Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
            )
            .is_none(),
            "mismatched conversation id must miss cache"
        );

        // Deleting cache file removes it cleanly.
        delete_in(&cache_dir, key).unwrap();
        assert!(!file_path.exists());
        assert!(load_entries_in(&cache_dir, key).unwrap().is_empty());
    }

    #[test]
    fn enforces_per_thread_size_cap_and_lru_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("mavi-cache");

        // Per-thread size cap keeps newest entries.
        let big_entries: Vec<MaviEntry> = (1..=20)
            .map(|i| {
                entry(
                    i,
                    json!({"type": "mavi_user", "turn": i, "text": format!("turn-{i}-{}", "x".repeat(200))}),
                )
            })
            .collect();
        save_snapshot_in(
            &cache_dir,
            "thread-cap",
            None,
            20,
            &big_entries,
            1024, // 1 KiB cap
            MAX_CACHED_THREADS,
            MAX_TOTAL_CACHE_BYTES,
        )
        .unwrap();
        let file_len = fs::metadata(cache_dir.join("thread-cap.jsonl"))
            .unwrap()
            .len() as usize;
        assert!(file_len <= 1024, "file size {file_len} exceeded 1 KiB cap");
        let loaded = load_entries_in(&cache_dir, "thread-cap").unwrap();
        assert!(!loaded.is_empty());
        assert!(loaded.last().unwrap().line.contains("turn-20-"));

        // LRU eviction keeps at most max_threads=2.
        for name in ["t1", "t2", "t3"] {
            std::thread::sleep(std::time::Duration::from_millis(15));
            save_snapshot_in(
                &cache_dir,
                name,
                None,
                1,
                &[entry(
                    1,
                    json!({"type": "mavi_user", "turn": 1, "text": name}),
                )],
                MAX_THREAD_CACHE_BYTES,
                2,
                MAX_TOTAL_CACHE_BYTES,
            )
            .unwrap();
        }
        let remaining: Vec<String> = fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".jsonl"))
            .collect();
        assert_eq!(
            remaining.len(),
            2,
            "expected 2 files after LRU eviction: {remaining:?}"
        );
        assert!(remaining.contains(&"t3.jsonl".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_cache_dir_and_file() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let real_dir = tmp.path().join("real");
        fs::create_dir(&real_dir).unwrap();
        let link_dir = tmp.path().join("mavi-cache");
        symlink(&real_dir, &link_dir).unwrap();

        let err = save_snapshot_in(
            &link_dir,
            "t1",
            None,
            1,
            &[entry(
                1,
                json!({"type": "mavi_user", "turn": 1, "text": "hi"}),
            )],
            MAX_THREAD_CACHE_BYTES,
            MAX_CACHED_THREADS,
            MAX_TOTAL_CACHE_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("symlink"), "unexpected error: {err}");
        assert!(load_entries_in(&link_dir, "t1").is_err());

        // Symlinked file inside a normal directory is also rejected.
        let normal_dir = tmp.path().join("normal-cache");
        fs::create_dir(&normal_dir).unwrap();
        let target_file = tmp.path().join("outside.txt");
        fs::write(&target_file, "secret").unwrap();
        symlink(&target_file, normal_dir.join("t2.jsonl")).unwrap();
        assert!(save_snapshot_in(
            &normal_dir,
            "t2",
            None,
            1,
            &[entry(
                1,
                json!({"type": "mavi_user", "turn": 1, "text": "hi"})
            )],
            MAX_THREAD_CACHE_BYTES,
            MAX_CACHED_THREADS,
            MAX_TOTAL_CACHE_BYTES,
        )
        .is_err());
        assert!(load_entries_in(&normal_dir, "t2").is_err());
        assert!(delete_in(&normal_dir, "t2").is_err());
    }

    #[test]
    fn rejects_path_traversal_thread_keys() {
        assert!(!valid_thread_key(""));
        assert!(!valid_thread_key("../escape"));
        assert!(!valid_thread_key("a/b"));
        assert!(!valid_thread_key("a\\b"));
        assert!(valid_thread_key("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b"));
    }
}
