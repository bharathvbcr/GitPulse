//! Repo-scoped review session persistence and temporary Markdown bundle handoff.
//!
//! Review sessions are stored as atomic JSON files under the per-user app config
//! directory (`<config_dir>/review-sessions/<sha256(repo_path)>.json`) so queued
//! comments survive restarts and WebView cache resets without touching the git
//! worktree.
//!
//! Oversized agent handoff bundles (exceeding `AGENT_MESSAGE_MAX_BYTES`) are
//! written to an app-managed cache directory (`<cache_dir>/review-bundles/`) and
//! pruned on startup so they never pollute `git status`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SESSION_SCHEMA_VERSION: u32 = 1;
const MAX_SESSION_BYTES: usize = 4 * 1024 * 1024;
const MAX_BUNDLE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_BUNDLE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_BUNDLE_MAX_FILES: usize = 50;
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

/// A single anchored review comment serialized across the Tauri IPC boundary.
///
/// Field names match `ReviewComment` in `src/lib/diff/reviewComments.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedReviewComment {
    pub id: String,
    pub scope_key: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub side: String,
    pub snippet: String,
    pub note: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ReviewSessionFile {
    version: u32,
    repo_path: String,
    scopes: BTreeMap<String, Vec<PersistedReviewComment>>,
}

/// Directory for durable repo-scoped review session JSON files.
pub fn default_sessions_dir() -> Result<PathBuf, String> {
    crate::tool_config::default_config_dir()
        .map(|dir| dir.join("review-sessions"))
        .ok_or_else(|| "Could not resolve application config directory for review sessions.".into())
}

/// Directory for temporary Markdown review handoff bundles (outside any git worktree).
pub fn default_bundles_dir() -> PathBuf {
    if let Some(cache) = crate::tool_config::default_cache_dir() {
        return cache.join("review-bundles");
    }
    if let Some(config) = crate::tool_config::default_config_dir() {
        return config.join("review-bundles");
    }
    std::env::temp_dir().join("waylode-review-bundles")
}

fn repo_hash(repo_path: &str) -> String {
    let trimmed = repo_path.trim();
    let canonical = fs::canonicalize(trimmed)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| trimmed.to_owned());
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn session_file_path(base_dir: &Path, repo_path: &str) -> PathBuf {
    base_dir.join(format!("{}.json", repo_hash(repo_path)))
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dest.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!(
        ".{}.{}.{}.tmp",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("review"),
        pid,
        seq
    );
    let tmp_path = parent.join(tmp_name);
    let mut file = File::create(&tmp_path)
        .map_err(|e| format!("Failed to create temp file {}: {e}", tmp_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to write temp file {}: {e}",
            tmp_path.display()
        ));
    }
    drop(file);
    fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to replace {}: {e}", dest.display())
    })
}

/// Loads all persisted review comment scopes for `repo_path` from the default state directory.
pub fn load_review_session(
    repo_path: &str,
) -> Result<BTreeMap<String, Vec<PersistedReviewComment>>, String> {
    let dir = default_sessions_dir()?;
    load_review_session_in(&dir, repo_path)
}

/// Loads all persisted review comment scopes for `repo_path` from `base_dir`.
pub fn load_review_session_in(
    base_dir: &Path,
    repo_path: &str,
) -> Result<BTreeMap<String, Vec<PersistedReviewComment>>, String> {
    if repo_path.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let path = session_file_path(base_dir, repo_path);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => {
            return Err(format!(
                "Failed to read review session {}: {e}",
                path.display()
            ))
        }
    };
    if bytes.len() > MAX_SESSION_BYTES {
        return Err(format!(
            "Review session file {} exceeds maximum size ({} bytes).",
            path.display(),
            MAX_SESSION_BYTES
        ));
    }
    let parsed: ReviewSessionFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed to parse review session {}: {e}", path.display()))?;
    Ok(parsed.scopes)
}

/// Persists `comments` for `scope_key` under `repo_path` in the default state directory.
pub fn save_review_session(
    repo_path: &str,
    scope_key: &str,
    comments: Vec<PersistedReviewComment>,
) -> Result<(), String> {
    let dir = default_sessions_dir()?;
    save_review_session_in(&dir, repo_path, scope_key, comments)
}

/// Persists `comments` for `scope_key` under `repo_path` in `base_dir`.
pub fn save_review_session_in(
    base_dir: &Path,
    repo_path: &str,
    scope_key: &str,
    comments: Vec<PersistedReviewComment>,
) -> Result<(), String> {
    if repo_path.trim().is_empty() || scope_key.trim().is_empty() {
        return Err("Repository path and scope key are required to save a review session.".into());
    }
    let mut scopes = load_review_session_in(base_dir, repo_path).unwrap_or_default();
    if comments.is_empty() {
        scopes.remove(scope_key);
    } else {
        scopes.insert(scope_key.to_owned(), comments);
    }

    let path = session_file_path(base_dir, repo_path);
    if scopes.is_empty() {
        if let Err(e) = fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!(
                    "Failed to remove empty review session {}: {e}",
                    path.display()
                ));
            }
        }
        return Ok(());
    }

    let payload = ReviewSessionFile {
        version: SESSION_SCHEMA_VERSION,
        repo_path: repo_path.to_owned(),
        scopes,
    };
    let encoded = serde_json::to_vec_pretty(&payload)
        .map_err(|e| format!("Failed to serialize review session: {e}"))?;
    if encoded.len() > MAX_SESSION_BYTES {
        return Err(format!(
            "Review session exceeds maximum persisted size ({} bytes).",
            MAX_SESSION_BYTES
        ));
    }
    write_atomic(&path, &encoded)
}

/// Clears one `scope_key` or the entire repo session file from the default state directory.
pub fn clear_review_session(repo_path: &str, scope_key: Option<&str>) -> Result<(), String> {
    let dir = default_sessions_dir()?;
    clear_review_session_in(&dir, repo_path, scope_key)
}

/// Clears one `scope_key` or the entire repo session file from `base_dir`.
pub fn clear_review_session_in(
    base_dir: &Path,
    repo_path: &str,
    scope_key: Option<&str>,
) -> Result<(), String> {
    if repo_path.trim().is_empty() {
        return Ok(());
    }
    if let Some(scope) = scope_key {
        if !scope.trim().is_empty() {
            return save_review_session_in(base_dir, repo_path, scope, Vec::new());
        }
    }
    let path = session_file_path(base_dir, repo_path);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "Failed to clear review session {}: {e}",
            path.display()
        )),
    }
}

fn sanitize_slug(label: Option<&str>) -> String {
    let Some(raw) = label else {
        return String::new();
    };
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = cleaned
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        String::new()
    } else {
        let truncated: String = collapsed.chars().take(24).collect();
        format!("-{truncated}")
    }
}

/// Writes an oversized Markdown review bundle into the app-managed bundles directory
/// and returns its absolute file path.
pub fn write_review_bundle(
    repo_path: &str,
    content: &str,
    label: Option<&str>,
) -> Result<String, String> {
    let dir = default_bundles_dir();
    write_review_bundle_in(&dir, repo_path, content, label)
}

/// Writes an oversized Markdown review bundle into `bundle_dir` and returns its file path.
pub fn write_review_bundle_in(
    bundle_dir: &Path,
    repo_path: &str,
    content: &str,
    label: Option<&str>,
) -> Result<String, String> {
    if content.trim().is_empty() {
        return Err("Cannot write an empty review bundle.".into());
    }
    if content.len() > MAX_BUNDLE_BYTES {
        return Err(format!(
            "Review bundle exceeds maximum size ({} bytes).",
            MAX_BUNDLE_BYTES
        ));
    }
    let hash = repo_hash(if repo_path.trim().is_empty() {
        "global"
    } else {
        repo_path
    });
    let short_hash = &hash[..12];
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let slug = sanitize_slug(label);
    let file_name = format!("review-bundle-{short_hash}{slug}-{now_ms}-{seq}.md");
    let dest = bundle_dir.join(file_name);
    write_atomic(&dest, content.as_bytes())?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Prunes expired or excess Markdown review bundles in the default app-managed directory.
pub fn prune_review_bundles() -> usize {
    let dir = default_bundles_dir();
    prune_review_bundles_in(&dir, DEFAULT_BUNDLE_MAX_AGE, DEFAULT_BUNDLE_MAX_FILES)
}

/// Prunes review bundle `.md` files older than `max_age` or exceeding `max_files` newest entries.
pub fn prune_review_bundles_in(bundle_dir: &Path, max_age: Duration, max_files: usize) -> usize {
    let entries = match fs::read_dir(bundle_dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let now = SystemTime::now();
    let mut kept: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut removed = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("review-bundle-") || !name.ends_with(".md") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let age = now.duration_since(modified).unwrap_or_default();
        if age > max_age {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept.push((modified, path));
        }
    }

    if kept.len() > max_files {
        // Sort newest first, delete oldest tail beyond max_files.
        kept.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in kept.into_iter().skip(max_files) {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }

    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn sample_comment(id: &str, scope: &str, file: &str, note: &str) -> PersistedReviewComment {
        PersistedReviewComment {
            id: id.into(),
            scope_key: scope.into(),
            file_path: file.into(),
            start_line: 10,
            end_line: 14,
            side: "new".into(),
            snippet: "+ let x = 1;".into(),
            note: note.into(),
            created_at: 1_700_000_000_000,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "waylode-review-session-test-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn session_save_load_and_clear_round_trip() {
        let dir = temp_dir("roundtrip");
        let repo = "/tmp/example-repo";
        let scope_a = "diff:/tmp/example-repo\0\0";
        let scope_b = "pr:/tmp/example-repo:42:abc123";

        let loaded_empty = load_review_session_in(&dir, repo).expect("load missing");
        assert!(loaded_empty.is_empty());

        let c1 = sample_comment("c1", scope_a, "src/a.ts", "Check null guard");
        let c2 = sample_comment("c2", scope_b, "src/b.ts", "Add unit test");

        save_review_session_in(&dir, repo, scope_a, vec![c1.clone()]).expect("save scope a");
        save_review_session_in(&dir, repo, scope_b, vec![c2.clone()]).expect("save scope b");

        let loaded = load_review_session_in(&dir, repo).expect("load both scopes");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get(scope_a), Some(&vec![c1]));
        assert_eq!(loaded.get(scope_b), Some(&vec![c2.clone()]));

        // Clear only scope_a; scope_b should remain intact.
        clear_review_session_in(&dir, repo, Some(scope_a)).expect("clear scope a");
        let after_partial = load_review_session_in(&dir, repo).expect("load after partial clear");
        assert_eq!(after_partial.len(), 1);
        assert_eq!(after_partial.get(scope_b), Some(&vec![c2]));

        // Clearing the final scope removes the backing JSON file.
        clear_review_session_in(&dir, repo, Some(scope_b)).expect("clear scope b");
        let after_all = load_review_session_in(&dir, repo).expect("load after all clear");
        assert!(after_all.is_empty());
        assert!(!session_file_path(&dir, repo).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bundle_creates_markdown_and_prunes_excess_and_stale() {
        let dir = temp_dir("bundles");
        let repo = "/tmp/example-repo";

        let p1 = write_review_bundle_in(&dir, repo, "# Bundle 1\nContent", Some("PR #12"))
            .expect("write bundle 1");
        thread::sleep(Duration::from_millis(15));
        let p2 = write_review_bundle_in(&dir, repo, "# Bundle 2\nContent", Some("worktree diff"))
            .expect("write bundle 2");
        thread::sleep(Duration::from_millis(15));
        let p3 = write_review_bundle_in(&dir, repo, "# Bundle 3\nContent", None)
            .expect("write bundle 3");

        assert!(Path::new(&p1).exists());
        assert!(Path::new(&p2).exists());
        assert!(Path::new(&p3).exists());
        assert_eq!(
            fs::read_to_string(&p2).expect("read p2"),
            "# Bundle 2\nContent"
        );

        // Keep at most 2 newest bundles.
        let removed_by_count = prune_review_bundles_in(&dir, Duration::from_secs(3600), 2);
        assert_eq!(removed_by_count, 1);
        assert!(!Path::new(&p1).exists());
        assert!(Path::new(&p2).exists());
        assert!(Path::new(&p3).exists());

        // Age-based prune removes remaining files when max_age is 0.
        thread::sleep(Duration::from_millis(15));
        let removed_by_age = prune_review_bundles_in(&dir, Duration::from_millis(1), 10);
        assert_eq!(removed_by_age, 2);
        assert!(!Path::new(&p2).exists());
        assert!(!Path::new(&p3).exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
