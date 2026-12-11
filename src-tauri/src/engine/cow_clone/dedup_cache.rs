//! Local-first deduplicated build and dependency cache pool across concurrent agent worktrees.
//!
//! Stores lockfile-keyed snapshots under `<git-common-dir>/gitpulse/dep-cache/<kind>/<key>/`
//! so concurrent agent lanes can hydrate `node_modules`, `.turbo`, and Cargo `target/`
//! without contending on the anchor checkout's `.cargo-lock` or duplicating bytes on
//! Copy-on-Write filesystems (APFS `clonefile(2)`, Linux Btrfs/XFS `FICLONE`, Windows ReFS).
//!
//! When the underlying filesystem does not support reflinks/CoW:
//! - Dependency trees (`node_modules`, `.turbo`) safely fall back to bounded byte copies.
//! - Cargo `target/` snapshots strictly require real CoW clones and are never byte-copied.
//!
//! All storage is strictly local under `<git-common-dir>/gitpulse/dep-cache/` and 100%
//! invisible to `git status` and standard Git remotes.

use super::{
    copy_dir_rechecked, copy_dir_staged, hold_cargo_build_locks, mark_macos_backup_excluded,
    rewrite_build_outputs, utf8_path, CopyRules, CopyStop, CowCaps, Recheck, ReflinkResult,
    StagingGuard, CARGO_TARGET_DIR,
};
use crate::engine::git_cli::resolve_git_common_dir;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Relative location inside `<git-common-dir>` for the shared dependency/build cache pool.
const DEP_CACHE_SUBDIR: &str = "gitpulse/dep-cache";

/// Default maximum logical size retained by `prune_dep_cache` when no budget is specified (4 GiB).
pub const DEFAULT_MAX_DEP_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Maximum lockfile or manifest size hashed into a cache key (32 MiB).
const MAX_LOCKFILE_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum size of a `meta.json` file read from the pool (256 KiB).
const MAX_META_BYTES: u64 = 256 * 1024;

/// Maximum number of entries scanned per cache kind directory.
const MAX_POOL_ENTRIES_PER_KIND: usize = 4_096;

/// Metadata persisted alongside each deduplicated cache snapshot in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DepCacheEntryMeta {
    pub key: String,
    pub kind: String,
    pub rel_path: String,
    pub lockfile_hash: String,
    pub source_root: String,
    pub files: usize,
    pub bytes: u64,
    pub is_cow: bool,
    pub created_at_ms: u64,
    pub last_used_ms: u64,
}

/// Summary of a deduplicated cache pool inspection.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DepCacheReport {
    pub pool_dir: String,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub entries: Vec<DepCacheEntryMeta>,
}

/// Result of pruning the deduplicated cache pool.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DepCachePruneReport {
    pub pool_dir: String,
    pub removed_entries: usize,
    pub freed_bytes: u64,
    pub remaining_entries: usize,
    pub remaining_bytes: u64,
    pub cleaned_staging: usize,
}

/// Outcome of publishing a cache directory snapshot into the shared pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishOutcome {
    pub key: String,
    pub kind: String,
    pub already_existed: bool,
    pub is_cow: bool,
    pub files: usize,
    pub bytes: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn next_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn is_safe_segment(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_hex_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Resolves `<git-common-dir>/gitpulse/dep-cache` for any checkout or linked worktree
/// in the repository family.
pub fn resolve_dep_cache_dir(repo_or_worktree: &Path) -> Result<PathBuf, CommandError> {
    let common = resolve_git_common_dir(repo_or_worktree)?;
    Ok(DEP_CACHE_SUBDIR
        .split('/')
        .fold(common, |acc, part| acc.join(part)))
}

/// Maps a cache directory relative path (e.g. `node_modules`, `apps/web/node_modules`,
/// `target`, `src-tauri/target`, `.turbo`) to its pool kind directory name.
pub fn cache_kind_for_rel(rel_path: &str) -> Option<&'static str> {
    let normalized = rel_path.trim().replace('\\', "/");
    let leaf = normalized.rsplit('/').next().unwrap_or(&normalized);
    match leaf {
        "node_modules" => Some("node_modules"),
        CARGO_TARGET_DIR => Some("cargo_target"),
        ".turbo" => Some("turbo"),
        _ => None,
    }
}

/// Lockfile candidates inspected (in priority order) adjacent to a cache directory.
fn lockfile_candidates_for_kind(kind: &str) -> &'static [&'static str] {
    match kind {
        "node_modules" => &[
            "bun.lock",
            "bun.lockb",
            "pnpm-lock.yaml",
            "package-lock.json",
            "yarn.lock",
            "package.json",
        ],
        "cargo_target" => &["Cargo.lock", "Cargo.toml"],
        "turbo" => &[
            "turbo.json",
            "bun.lock",
            "pnpm-lock.yaml",
            "package-lock.json",
            "yarn.lock",
        ],
        _ => &[],
    }
}

fn read_bounded_file(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(buf)
}

/// Computes a deterministic 32-hex-char cache key from the lockfile(s)/manifest(s)
/// governing `rel_path` inside `checkout_root`.
///
/// Returns `None` when no governing lockfile/manifest exists (so unkeyed directories
/// are never mixed across unrelated dependency graphs).
pub fn compute_cache_key(checkout_root: &Path, rel_path: &str) -> Option<(String, String)> {
    let normalized_rel = rel_path.trim().replace('\\', "/");
    let kind = cache_kind_for_rel(&normalized_rel)?;
    let parent_rel = Path::new(&normalized_rel)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    let manifest_dir = match parent_rel {
        Some(p) => checkout_root.join(p),
        None => checkout_root.to_path_buf(),
    };

    let candidates = lockfile_candidates_for_kind(kind);
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-dep-cache-v1\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(normalized_rel.as_bytes());
    hasher.update(b"\0");

    let mut matched_any = false;
    for candidate in candidates {
        // Check local manifest dir first; for nested Cargo crates or workspace packages,
        // also fall back to the checkout root lockfile when no local lockfile exists.
        let local = manifest_dir.join(candidate);
        let bytes = read_bounded_file(&local, MAX_LOCKFILE_BYTES).or_else(|| {
            if parent_rel.is_some() {
                read_bounded_file(&checkout_root.join(candidate), MAX_LOCKFILE_BYTES)
            } else {
                None
            }
        });
        if let Some(data) = bytes {
            hasher.update(candidate.as_bytes());
            hasher.update(b"\0");
            hasher.update((data.len() as u64).to_le_bytes());
            hasher.update(&data);
            matched_any = true;
            // For node_modules / cargo_target, the highest-priority lockfile uniquely
            // pins the dependency tree; for turbo, include both turbo.json and lockfile.
            if kind != "turbo" {
                break;
            }
        }
    }

    if !matched_any {
        return None;
    }

    let digest = hasher.finalize();
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Some((kind.to_string(), hex))
}

fn entry_dir(pool_dir: &Path, kind: &str, key: &str) -> Result<PathBuf, CommandError> {
    if !is_safe_segment(kind) || !is_hex_key(key) {
        return Err(format!("Invalid dep-cache coordinates ({kind:?}, {key:?})").into());
    }
    Ok(pool_dir.join(kind).join(key))
}

fn read_meta(path: &Path) -> Option<DepCacheEntryMeta> {
    let bytes = read_bounded_file(path, MAX_META_BYTES)?;
    serde_json::from_slice(&bytes).ok()
}

fn write_meta_atomic(meta_path: &Path, meta: &DepCacheEntryMeta) -> Result<(), CommandError> {
    let bytes = serde_json::to_vec_pretty(meta)
        .map_err(|e| CommandError::plain(format!("Cannot serialize dep-cache metadata: {e}")))?;
    let tmp = meta_path.with_file_name(format!(
        ".meta.json.gp-tmp-{}-{}",
        std::process::id(),
        next_seq()
    ));
    fs::write(&tmp, &bytes).map_err(|e| {
        CommandError::plain(format!(
            "Cannot write dep-cache metadata '{}': {e}",
            tmp.display()
        ))
    })?;
    if let Err(e) = fs::rename(&tmp, meta_path) {
        let _ = fs::remove_file(&tmp);
        return Err(CommandError::plain(format!(
            "Cannot commit dep-cache metadata '{}': {e}",
            meta_path.display()
        )));
    }
    Ok(())
}

/// Checks whether the pool already holds a valid snapshot for `(checkout_root, rel_path)`.
pub fn has_cached_snapshot(pool_dir: &Path, checkout_root: &Path, rel_path: &str) -> bool {
    let Some((kind, key)) = compute_cache_key(checkout_root, rel_path) else {
        return false;
    };
    let Ok(dir) = entry_dir(pool_dir, &kind, &key) else {
        return false;
    };
    dir.join("tree").is_dir() && dir.join("meta.json").is_file()
}

/// Publishes a cache directory from `source_root/<rel_path>` into the shared deduplicated pool
/// under `pool_dir`.
///
/// - For Cargo `target/` directories, acquires non-blocking build locks first and requires
///   a true Copy-on-Write clone (`require_clone = true`) so a pool snapshot never byte-copies
///   multi-gigabyte build trees.
/// - For `node_modules` / `.turbo`, uses CoW when available and optionally falls back to
///   bounded byte copy when `allow_byte_copy` is true.
/// - Concurrent publishers for the same key race safely via atomic rename: the loser discards
///   its staging tree and returns `already_existed: true`.
pub fn publish_cache_snapshot(
    pool_dir: &Path,
    source_root: &Path,
    rel_path: &str,
    caps: CowCaps,
    allow_byte_copy: bool,
) -> Result<Option<PublishOutcome>, CommandError> {
    let Some((kind, key)) = compute_cache_key(source_root, rel_path) else {
        return Ok(None);
    };
    let normalized_rel = rel_path.trim().replace('\\', "/");
    let src_dir = source_root.join(&normalized_rel);
    let src_meta = match src_dir.symlink_metadata() {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    if src_meta.file_type().is_symlink() || !src_meta.is_dir() {
        return Ok(None);
    }

    let final_dir = entry_dir(pool_dir, &kind, &key)?;
    if final_dir.join("tree").is_dir() && final_dir.join("meta.json").is_file() {
        let existing_meta = read_meta(&final_dir.join("meta.json"));
        return Ok(Some(PublishOutcome {
            key,
            kind,
            already_existed: true,
            is_cow: existing_meta.as_ref().is_some_and(|m| m.is_cow),
            files: existing_meta.as_ref().map_or(0, |m| m.files),
            bytes: existing_meta.as_ref().map_or(0, |m| m.bytes),
        }));
    }

    let is_cargo_target = kind == "cargo_target";
    let _held_locks = if is_cargo_target {
        Some(hold_cargo_build_locks(&src_dir)?)
    } else {
        None
    };

    let kind_dir = pool_dir.join(&kind);
    fs::create_dir_all(&kind_dir).map_err(|e| {
        CommandError::plain(format!(
            "Cannot create dep-cache dir '{}': {e}",
            kind_dir.display()
        ))
    })?;

    let staging_dir = kind_dir.join(format!(".staging-{}-{}", std::process::id(), next_seq()));
    fs::create_dir(&staging_dir).map_err(|e| {
        CommandError::plain(format!(
            "Cannot create dep-cache staging dir '{}': {e}",
            staging_dir.display()
        ))
    })?;
    let mut guard = StagingGuard {
        path: &staging_dir,
        armed: true,
    };

    let staging_tree = staging_dir.join("tree");
    let require_clone = is_cargo_target || !allow_byte_copy;
    let copied = copy_dir_staged(
        &src_dir,
        &staging_tree,
        caps,
        CopyRules {
            require_clone,
            finish: None,
        },
    )
    .map_err(CopyStop::into_error)?;

    let now = now_ms();
    let source_root_text = utf8_path(source_root, "Source")?
        .trim_end_matches(['/', '\\'])
        .to_string();
    let meta = DepCacheEntryMeta {
        key: key.clone(),
        kind: kind.clone(),
        rel_path: normalized_rel,
        lockfile_hash: key.clone(),
        source_root: source_root_text,
        files: copied.files_cloned,
        bytes: copied.bytes_cloned,
        is_cow: copied.is_cow,
        created_at_ms: now,
        last_used_ms: now,
    };
    write_meta_atomic(&staging_dir.join("meta.json"), &meta)?;

    match fs::rename(&staging_dir, &final_dir) {
        Ok(()) => {
            guard.armed = false;
            mark_macos_backup_excluded(&final_dir);
            Ok(Some(PublishOutcome {
                key,
                kind,
                already_existed: false,
                is_cow: copied.is_cow,
                files: copied.files_cloned,
                bytes: copied.bytes_cloned,
            }))
        }
        Err(_) if final_dir.join("tree").is_dir() && final_dir.join("meta.json").is_file() => {
            // Another concurrent agent won the race for the exact same content key;
            // `guard` removes our redundant staging tree on drop.
            Ok(Some(PublishOutcome {
                key,
                kind,
                already_existed: true,
                is_cow: copied.is_cow,
                files: copied.files_cloned,
                bytes: copied.bytes_cloned,
            }))
        }
        Err(e) => Err(CommandError::plain(format!(
            "Cannot commit dep-cache snapshot '{}': {e}",
            final_dir.display()
        ))),
    }
}

/// Hydrates `worktree_root/<rel_path>` from a matching deduplicated snapshot in `pool_dir`.
///
/// Returns `Ok(None)` on a cache miss (no snapshot for the worktree's lockfile key).
/// On a hit:
/// - For Cargo `target/`, clones via CoW (`require_clone = true`) and rewrites build-script
///   outputs from `meta.source_root` to `worktree_root`.
/// - For `node_modules` / `.turbo`, clones via CoW with safe bounded byte-copy fallback.
pub(super) fn hydrate_cache_from_pool(
    pool_dir: &Path,
    worktree_root: &Path,
    rel_path: &str,
    caps: CowCaps,
    recheck: Option<Recheck<'_>>,
) -> Result<Option<ReflinkResult>, CopyStop> {
    let Some((kind, key)) = compute_cache_key(worktree_root, rel_path) else {
        return Ok(None);
    };
    let normalized_rel = rel_path.trim().replace('\\', "/");
    let final_dir = entry_dir(pool_dir, &kind, &key)?;
    let tree_dir = final_dir.join("tree");
    let meta_path = final_dir.join("meta.json");
    if !tree_dir.is_dir() {
        return Ok(None);
    }
    let Some(mut meta) = read_meta(&meta_path) else {
        return Ok(None);
    };

    let dst_dir = worktree_root.join(&normalized_rel);
    if dst_dir.symlink_metadata().is_ok() {
        return Ok(None);
    }

    let is_cargo_target = kind == "cargo_target";
    let res = if is_cargo_target {
        let from_root = meta.source_root.trim_end_matches(['/', '\\']).to_string();
        let from_target = Path::new(&from_root)
            .join(&meta.rel_path)
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .to_string();
        let to_root = utf8_path(worktree_root, "Destination")?
            .trim_end_matches(['/', '\\'])
            .to_string();
        let to_target = utf8_path(&dst_dir, "Destination")?
            .trim_end_matches(['/', '\\'])
            .to_string();
        let mut pairs = vec![
            (from_target.as_str(), to_target.as_str()),
            (from_root.as_str(), to_root.as_str()),
        ];
        pairs.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        let rewrite = |staging: &Path| rewrite_build_outputs(staging, &pairs);
        copy_dir_staged(
            &tree_dir,
            &dst_dir,
            caps,
            CopyRules {
                require_clone: true,
                finish: Some(&rewrite),
            },
        )?
    } else {
        copy_dir_rechecked(&tree_dir, &dst_dir, caps, CopyRules::default(), recheck)?
    };

    // Best-effort LRU touch so recently hydrated snapshots stay warm.
    meta.last_used_ms = now_ms();
    let _ = write_meta_atomic(&meta_path, &meta);
    mark_macos_backup_excluded(&dst_dir);
    Ok(Some(res))
}

/// Public entry point to hydrate a single cache directory from `pool_dir` into `worktree_root`.
pub fn hydrate_from_pool(
    pool_dir: &Path,
    worktree_root: &Path,
    rel_path: &str,
    caps: CowCaps,
) -> Result<Option<ReflinkResult>, CommandError> {
    hydrate_cache_from_pool(pool_dir, worktree_root, rel_path, caps, None)
        .map_err(CopyStop::into_error)
}

/// Removes orphaned `.staging-*` and `.removing-*` directories left by crashed processes.
pub fn cleanup_stale_staging(pool_dir: &Path) -> usize {
    if !pool_dir.is_dir() {
        return 0;
    }
    let mut cleaned = 0usize;
    let Ok(kinds) = fs::read_dir(pool_dir) else {
        return 0;
    };
    for kind_entry in kinds.flatten() {
        let kind_path = kind_entry.path();
        if !kind_path.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&kind_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if (name_str.starts_with(".staging-") || name_str.starts_with(".removing-"))
                && fs::remove_dir_all(entry.path()).is_ok()
            {
                cleaned += 1;
            }
        }
    }
    cleaned
}

/// Inspects all valid snapshots currently stored in `pool_dir`.
pub fn inspect_dep_cache(pool_dir: &Path) -> Result<DepCacheReport, CommandError> {
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;

    if pool_dir.is_dir() {
        let kinds = fs::read_dir(pool_dir).map_err(|e| {
            CommandError::plain(format!(
                "Cannot read dep-cache dir '{}': {e}",
                pool_dir.display()
            ))
        })?;
        for kind_entry in kinds.flatten() {
            let kind_path = kind_entry.path();
            if !kind_path.is_dir() {
                continue;
            }
            let Ok(items) = fs::read_dir(&kind_path) else {
                continue;
            };
            for (idx, item) in items.flatten().enumerate() {
                if idx >= MAX_POOL_ENTRIES_PER_KIND {
                    break;
                }
                let path = item.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') || !path.is_dir() {
                    continue;
                }
                if let Some(meta) = read_meta(&path.join("meta.json")) {
                    total_bytes = total_bytes.saturating_add(meta.bytes);
                    entries.push(meta);
                }
            }
        }
    }

    entries.sort_by(|a, b| a.last_used_ms.cmp(&b.last_used_ms).then(a.key.cmp(&b.key)));

    Ok(DepCacheReport {
        pool_dir: pool_dir.to_string_lossy().into_owned(),
        entry_count: entries.len(),
        total_bytes,
        entries,
    })
}

/// Cleans orphaned staging directories and evicts least-recently-used snapshots until
/// total retained bytes are at or below `max_bytes`.
///
/// Evictions atomically rename the snapshot directory to `.removing-<pid>-<seq>` before
/// deleting so concurrent readers never observe a half-deleted snapshot.
pub fn prune_dep_cache(
    pool_dir: &Path,
    max_bytes: u64,
) -> Result<DepCachePruneReport, CommandError> {
    let cleaned_staging = cleanup_stale_staging(pool_dir);
    let report = inspect_dep_cache(pool_dir)?;
    let mut remaining_bytes = report.total_bytes;
    let mut remaining_entries = report.entry_count;
    let mut removed_entries = 0usize;
    let mut freed_bytes = 0u64;

    if remaining_bytes > max_bytes {
        for entry in &report.entries {
            if remaining_bytes <= max_bytes {
                break;
            }
            let Ok(dir) = entry_dir(pool_dir, &entry.kind, &entry.key) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            let removing =
                dir.with_file_name(format!(".removing-{}-{}", std::process::id(), next_seq()));
            if fs::rename(&dir, &removing).is_ok() {
                let _ = fs::remove_dir_all(&removing);
                remaining_bytes = remaining_bytes.saturating_sub(entry.bytes);
                remaining_entries = remaining_entries.saturating_sub(1);
                removed_entries += 1;
                freed_bytes = freed_bytes.saturating_add(entry.bytes);
            }
        }
    }

    Ok(DepCachePruneReport {
        pool_dir: pool_dir.to_string_lossy().into_owned(),
        removed_entries,
        freed_bytes,
        remaining_entries,
        remaining_bytes,
        cleaned_staging,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::cow_clone::{
        clone_ignored_caches, with_emulated_clone, with_forced_byte_copy, CacheSelection,
    };
    use crate::test_support::{git_in, trust_repo};
    use tempfile::tempdir;

    fn init_repo_with_lockfiles(dir: &Path) -> PathBuf {
        let root = dir.join("main");
        fs::create_dir_all(&root).unwrap();
        git_in(&root, &["init", "-b", "main"]);
        trust_repo(&root);
        fs::write(root.join(".gitignore"), "node_modules/\ntarget/\n.turbo/\n").unwrap();
        fs::write(root.join("bun.lock"), "lockfile-v1-alpha\n").unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"demo\"\n",
        )
        .unwrap();
        fs::write(root.join("README.md"), "hello\n").unwrap();
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-m", "initial"]);
        root
    }

    #[test]
    fn compute_cache_key_tracks_lockfile_content_and_invalidates_on_change() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert_eq!(compute_cache_key(root, "node_modules"), None);

        fs::write(root.join("bun.lock"), "deps-a").unwrap();
        let (kind_a, key_a) = compute_cache_key(root, "node_modules").unwrap();
        assert_eq!(kind_a, "node_modules");
        assert_eq!(key_a.len(), 32);

        // Deterministic on repeat.
        let (_, key_a2) = compute_cache_key(root, "node_modules").unwrap();
        assert_eq!(key_a, key_a2);

        // Changes when lockfile changes.
        fs::write(root.join("bun.lock"), "deps-b").unwrap();
        let (_, key_b) = compute_cache_key(root, "node_modules").unwrap();
        assert_ne!(key_a, key_b);
    }

    #[test]
    fn concurrent_publish_and_byte_copy_fallback_hydration_for_node_modules() {
        with_forced_byte_copy(|| {
            let dir = tempdir().unwrap();
            let pool = dir.path().join("pool");
            let anchor = init_repo_with_lockfiles(dir.path());
            fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
            fs::write(
                anchor.join("node_modules/pkg/index.js"),
                "export const v = 42;\n",
            )
            .unwrap();

            // Simulate two concurrent agents publishing the exact same lockfile key.
            let (r1, r2) = std::thread::scope(|s| {
                let t1 = s.spawn(|| {
                    publish_cache_snapshot(&pool, &anchor, "node_modules", CowCaps::DEFAULT, true)
                });
                let t2 = s.spawn(|| {
                    publish_cache_snapshot(&pool, &anchor, "node_modules", CowCaps::DEFAULT, true)
                });
                (t1.join().unwrap().unwrap(), t2.join().unwrap().unwrap())
            });
            let o1 = r1.expect("first publish");
            let o2 = r2.expect("second publish");
            assert_eq!(o1.key, o2.key);
            assert!(
                o1.already_existed ^ o2.already_existed,
                "exactly one concurrent publisher should win the atomic rename"
            );

            // Hydrate into a fresh worktree without touching anchor.
            let wt = dir.path().join("wt-fallback");
            git_in(
                &anchor,
                &["worktree", "add", "-b", "wt-fb", wt.to_str().unwrap()],
            );
            let hydrated = hydrate_from_pool(&pool, &wt, "node_modules", CowCaps::DEFAULT)
                .unwrap()
                .expect("should hit deduplicated pool");
            assert!(
                !hydrated.is_cow,
                "forced byte-copy fallback must report is_cow=false"
            );
            assert_eq!(
                fs::read_to_string(wt.join("node_modules/pkg/index.js")).unwrap(),
                "export const v = 42;\n"
            );
        });
    }

    #[test]
    fn target_pool_hydrates_when_anchor_cargo_lock_is_held_and_rewrites_paths() {
        with_emulated_clone(|| {
            let dir = tempdir().unwrap();
            let anchor = init_repo_with_lockfiles(dir.path());
            let anchor_canon = anchor.canonicalize().unwrap();

            // Populate an anchor Cargo target/ with a build script output referencing anchor.
            let build_dir = anchor_canon.join("target/debug/build/demo-1234");
            fs::create_dir_all(build_dir.join("out")).unwrap();
            fs::write(
                build_dir.join("output"),
                format!("cargo:rustc-env=ROOT={}\n", anchor_canon.display()),
            )
            .unwrap();
            fs::write(
                build_dir.join("out/paths.txt"),
                format!("target={}/target\n", anchor_canon.display()),
            )
            .unwrap();
            let lock_path = anchor_canon.join("target/debug/.cargo-lock");
            fs::write(&lock_path, "").unwrap();

            // Lane 1 clones while anchor is idle -> seeds the shared deduplicated pool.
            let wt1 = dir.path().join("wt-1");
            git_in(
                &anchor_canon,
                &["worktree", "add", "-b", "lane-1", wt1.to_str().unwrap()],
            );
            let wt1_canon = wt1.canonicalize().unwrap();
            let report1 =
                clone_ignored_caches(&anchor_canon, &wt1_canon, &CacheSelection::default())
                    .expect("lane 1 clone");
            assert!(report1.failures.is_empty(), "{:?}", report1.failures);
            assert!(wt1_canon
                .join("target/debug/build/demo-1234/output")
                .is_file());

            // Now hold `.cargo-lock` on the anchor to simulate an active anchor build.
            let lock_file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .unwrap();
            lock_file.try_lock().expect("lock anchor cargo-lock");

            // Lane 2 is created while anchor is building -> hydrates `target/` from the
            // deduplicated shared pool instead of failing or starting cold!
            let wt2 = dir.path().join("wt-2");
            git_in(
                &anchor_canon,
                &["worktree", "add", "-b", "lane-2", wt2.to_str().unwrap()],
            );
            let wt2_canon = wt2.canonicalize().unwrap();
            let report2 =
                clone_ignored_caches(&anchor_canon, &wt2_canon, &CacheSelection::default())
                    .expect("lane 2 hydrate");
            assert!(
                report2.failures.is_empty(),
                "expected pool hydration to eliminate .cargo-lock contention, got: {:?}",
                report2.failures
            );
            assert!(
                report2.hydrated_from_pool.iter().any(|p| p == "target"),
                "expected target in hydrated_from_pool: {:?}",
                report2.hydrated_from_pool
            );

            // Verify build-script output paths were rewritten to wt2, not left pointing at anchor.
            let rewritten_output =
                fs::read_to_string(wt2_canon.join("target/debug/build/demo-1234/output")).unwrap();
            assert!(
                rewritten_output.contains(&wt2_canon.to_string_lossy().to_string()),
                "expected rewritten root path in {rewritten_output:?}"
            );
            assert!(
                !rewritten_output.contains(&anchor_canon.to_string_lossy().to_string()),
                "anchor path leaked into hydrated target: {rewritten_output:?}"
            );
            drop(lock_file);
        });
    }

    #[test]
    fn target_snapshot_refuses_byte_copy_fallback_when_cow_unsupported() {
        with_forced_byte_copy(|| {
            let dir = tempdir().unwrap();
            let pool = dir.path().join("pool");
            let anchor = init_repo_with_lockfiles(dir.path());
            fs::create_dir_all(anchor.join("target/debug")).unwrap();
            fs::write(anchor.join("target/debug/libdemo.rlib"), "binary").unwrap();

            let err = publish_cache_snapshot(&pool, &anchor, "target", CowCaps::DEFAULT, true)
                .expect_err("target must never be byte-copied into the pool");
            assert!(
                err.message().contains("could not clone"),
                "unexpected error: {}",
                err.message()
            );
        });
    }

    #[test]
    fn prune_dep_cache_evicts_lru_and_sweeps_stale_staging() {
        with_forced_byte_copy(|| {
            let dir = tempdir().unwrap();
            let pool = dir.path().join("pool");

            // Create two repos with different lockfiles -> two distinct snapshots.
            let r1 = dir.path().join("r1");
            fs::create_dir_all(r1.join("node_modules/a")).unwrap();
            fs::write(r1.join("bun.lock"), "lock-1").unwrap();
            fs::write(r1.join("node_modules/a/data.bin"), vec![b'x'; 2048]).unwrap();

            let r2 = dir.path().join("r2");
            fs::create_dir_all(r2.join("node_modules/b")).unwrap();
            fs::write(r2.join("bun.lock"), "lock-2").unwrap();
            fs::write(r2.join("node_modules/b/data.bin"), vec![b'y'; 2048]).unwrap();

            let o1 = publish_cache_snapshot(&pool, &r1, "node_modules", CowCaps::DEFAULT, true)
                .unwrap()
                .unwrap();
            let o2 = publish_cache_snapshot(&pool, &r2, "node_modules", CowCaps::DEFAULT, true)
                .unwrap()
                .unwrap();

            // Make o1 older than o2 deterministically.
            let m1_path = pool.join("node_modules").join(&o1.key).join("meta.json");
            let mut m1 = read_meta(&m1_path).unwrap();
            m1.last_used_ms = 1_000;
            write_meta_atomic(&m1_path, &m1).unwrap();

            let m2_path = pool.join("node_modules").join(&o2.key).join("meta.json");
            let mut m2 = read_meta(&m2_path).unwrap();
            m2.last_used_ms = 2_000;
            write_meta_atomic(&m2_path, &m2).unwrap();

            // Plant an orphaned staging directory to verify cleanup.
            let stale_stage = pool.join("node_modules/.staging-99999-0");
            fs::create_dir_all(&stale_stage).unwrap();
            fs::write(stale_stage.join("leftover"), "junk").unwrap();

            let before = inspect_dep_cache(&pool).unwrap();
            assert_eq!(before.entry_count, 2);
            assert_eq!(before.total_bytes, 4096);

            // Prune down to 2500 bytes -> must evict o1 (oldest) and keep o2.
            let pruned = prune_dep_cache(&pool, 2500).unwrap();
            assert_eq!(pruned.cleaned_staging, 1);
            assert_eq!(pruned.removed_entries, 1);
            assert_eq!(pruned.remaining_entries, 1);
            assert!(!stale_stage.exists());
            assert!(!pool.join("node_modules").join(&o1.key).exists());
            assert!(pool.join("node_modules").join(&o2.key).is_dir());
        });
    }
}
