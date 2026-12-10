//! Zero-copy content-addressed compiler cache for parallel agent worktrees.
//!
//! When an anchor build holds `<target>/<profile>/.cargo-lock`, Copy-on-Write
//! `target/` cloning must skip the build directory (`"anchor build in progress"`),
//! which otherwise forces parallel coding agents into cold rebuilds or `.cargo-lock`
//! contention. `build_cache` implements a two-stage Blake3 content-addressed
//! `RUSTC_WRAPPER` cache stored under `<git-common-dir>/gitpulse/build-cache/`:
//!
//! 1. **Stage 1 (Direct Key)**: Hashes the compiler toolchain identity (`rustc -vV`),
//!    normalized `rustc` flags (stripping worktree-local `--out-dir`, `-L`, and
//!    input prefixes while preserving `-C metadata` / `-C extra-filename` for
//!    `StableCrateId` soundness), sorted `CARGO_PKG_*` / `CARGO_CFG_*` /
//!    `CARGO_FEATURE_*` environment variables, the entry `.rs` file's Blake3
//!    digest, and the Blake3 digests of every `--extern` crate artifact.
//! 2. **Stage 2 (`.d` Dep-Info & `# env-dep` Verification)**: On a Stage 1 hit,
//!    verifies every file dependency recorded in `rustc`'s emitted `.d` dep-info
//!    (catching submodules, `include_str!`, `include_bytes!`, and `$OUT_DIR`
//!    build-script outputs) plus every `# env-dep:KEY=VAL` read via `env!` /
//!    `option_env!`. Any mismatch increments `stage2_invalidations` and falls
//!    through to a real `rustc` compile.
//! 3. **Zero-Copy Materialization**: Verified hits materialize `.rlib`, `.rmeta`,
//!    and dynamic library artifacts into Cargo's `--out-dir` via Copy-on-Write
//!    (`clonefile(2)` on macOS, `FICLONE` on Linux, atomic staged fallback),
//!    rewrite `.d` paths for the current worktree, and rewrite JSON `"artifact"`
//!    notifications on stderr so Cargo's pipelined compilation stays coherent.

use devmap_query::{blake3_hash, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use waylode_lib::engine::cow_clone::reflink_copy_file;
use waylode_lib::engine::process::capture_command;

/// Environment variable overriding `<git-common-dir>/gitpulse/build-cache`.
pub const ENV_BUILD_CACHE_DIR: &str = "WAYLODE_BUILD_CACHE_DIR";
/// Legacy environment variable for [`ENV_BUILD_CACHE_DIR`].
pub const LEGACY_ENV_BUILD_CACHE_DIR: &str = "GITPULSE_BUILD_CACHE_DIR";

/// Environment variable naming the active worktree root for path normalization.
pub const ENV_WORKTREE_ROOT: &str = "WAYLODE_WORKTREE_ROOT";
/// Legacy environment variable for [`ENV_WORKTREE_ROOT`].
pub const LEGACY_ENV_WORKTREE_ROOT: &str = "GITPULSE_WORKTREE_ROOT";

/// Default maximum cache size used by `cache-stats --prune` when `--max-bytes` is omitted (4 GiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Environment variable overriding the maximum build-cache size in bytes.
pub const ENV_BUILD_CACHE_MAX_BYTES: &str = "WAYLODE_BUILD_CACHE_MAX_BYTES";
/// Legacy environment variable for [`ENV_BUILD_CACHE_MAX_BYTES`].
pub const LEGACY_ENV_BUILD_CACHE_MAX_BYTES: &str = "GITPULSE_BUILD_CACHE_MAX_BYTES";

/// Target low-watermark percentage of the byte cap after eviction (80%).
const LOW_WATERMARK_PERCENT: u64 = 80;

/// Safety grace window for cache entries (blobs and manifests) during pruning (60 seconds).
const ENTRY_SAFETY_GRACE_AGE: Duration = Duration::from_secs(60);

/// Minimum age before an orphaned `.gp-tmp-*` staging file may be swept (10 minutes).
const TEMP_FILE_STALE_AGE: Duration = Duration::from_secs(10 * 60);

/// Minimum age before a cache hit refreshes a blob or manifest modification time (1 hour).
const HIT_MTIME_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Maximum stored-byte interval between background prune checks triggered by `waylode-rustc` (64 MiB).
const DEFAULT_PRUNE_CHECK_INTERVAL_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum size of a single JSON manifest or state file read from the cache (4 MiB).
const MAX_JSON_STATE_BYTES: u64 = 4 * 1024 * 1024;

/// Largest stderr kept in a manifest. Stderr is stored as a JSON integer array (up to
/// four bytes per byte), so this keeps a manifest comfortably under the read cap.
const MAX_STORED_STDERR_BYTES: usize = 512 * 1024;

/// Maximum size of a single `.rlib` / `.rmeta` / `.so` artifact cached (512 MiB).
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum nesting depth when expanding `@<rspfile>` response files.
const MAX_RSP_DEPTH: usize = 8;

/// Maximum size of a single `@<rspfile>` response file (4 MiB).
const MAX_RSP_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum total expanded `rustc` arguments accepted after `@<rspfile>` expansion.
const MAX_EXPANDED_ARGS: usize = 65_536;

/// Sentinel recorded in `DirectManifest::env_deps["OUT_DIR"]` when every use of
/// `OUT_DIR` in the crate is proven to be a compile-time `include*!(concat!(env!("OUT_DIR"), ...))`
/// whose target file is already Blake3-verified in `DirectManifest::deps`.
const COMPILE_ONLY_OUT_DIR_SENTINEL: &str = "$GITPULSE_COMPILE_ONLY_OUT_DIR";

/// Sentinel recorded in `DirectManifest::env_deps["CARGO_MANIFEST_DIR"]` ONLY when
/// every proc-macro extern is on [`PURE_AST_PROC_MACRO_ALLOWLIST`] and a lexical token
/// scan proves the crate's `.rs` files contain zero `CARGO_MANIFEST_DIR` literals and
/// zero non-`OUT_DIR` `include*!` macros (`F14` / `OQ4`).
const COMPILE_ONLY_MANIFEST_DIR_SENTINEL: &str = "$GITPULSE_COMPILE_ONLY_MANIFEST_DIR";

/// Strict allowlist of pure-AST proc-macro crates proven not to read files relative to
/// `std::env::var("CARGO_MANIFEST_DIR")` behind `rustc`'s `.d` dep-info tracker.
const PURE_AST_PROC_MACRO_ALLOWLIST: &[&str] = &[
    "serde_derive",
    "thiserror_impl",
    "tokio_macros",
    "async_trait",
    "clap_derive",
    "tracing_attributes",
    "strum_macros",
    "paste",
    "bytemuck_derive",
    "zerocopy_derive",
    "derive_more",
    "derive_more_impl",
    "num_derive",
    "pin_project_internal",
    "futures_macro",
];

/// Facade crates whose re-exported proc-macros read filesystem state relative to
/// `CARGO_MANIFEST_DIR` (e.g., `.sqlx/`, `tauri.conf.json`, embedded asset trees)
/// without always emitting `# env-dep:CARGO_MANIFEST_DIR` in `.d` dep-info.
const IMPURE_MACRO_FACADE_DENYLIST: &[&str] = &[
    "sqlx",
    "sqlx_core",
    "sqlx_macros",
    "tauri",
    "tauri_macros",
    "tauri_codegen",
    "include_dir",
    "include_dir_macros",
    "rust_embed",
    "rust_embed_impl",
    "pest_derive",
    "pest_generator",
    "dotenvy_macro",
];

const BUILD_CACHE_SUBDIR: &str = "gitpulse/build-cache";
const STATS_FILE: &str = "stats.json";
const STATS_LOCK_FILE: &str = ".stats.lock";
const CACHE_LOCK_FILE: &str = ".cache.lock";
const COMPILERS_FILE: &str = "compilers.json";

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
    /// Bytes stored since the last background prune check was triggered by `waylode-rustc`.
    #[serde(default)]
    pub bytes_stored_since_prune_check: u64,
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
    pub temp_file_count: usize,
    #[serde(default)]
    pub total_temp_bytes: u64,
    #[serde(default)]
    pub total_cache_bytes: u64,
    pub pruned_blobs: usize,
    pub pruned_manifests: usize,
    #[serde(default)]
    pub pruned_temp_files: usize,
    pub pruned_bytes: u64,
    #[serde(default)]
    pub prune_skipped_locked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CompilerIdCache {
    entries: BTreeMap<String, CompilerIdRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CompilerIdRecord {
    size: u64,
    mtime_ns: u128,
    vv_blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
enum DepPathScope {
    CargoBuildOutRel(String),
    WorktreeRel(String),
    ExternalAbs(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecordedDepFile {
    scope: DepPathScope,
    blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecordedArtifact {
    file_name: String,
    blob_blake3: String,
    size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DirectManifest {
    schema_version: u32,
    crate_name: String,
    recorded_out_dir: String,
    #[serde(default)]
    recorded_out_dir_canon: Option<String>,
    recorded_worktree_root: Option<String>,
    #[serde(default)]
    recorded_worktree_root_raw: Option<String>,
    recorded_cargo_out_dir: Option<String>,
    #[serde(default)]
    recorded_cargo_out_dir_canon: Option<String>,
    dep_file_name: String,
    dep_info_text: String,
    deps: Vec<RecordedDepFile>,
    env_deps: BTreeMap<String, Option<String>>,
    artifacts: Vec<RecordedArtifact>,
    stderr_bytes: Vec<u8>,
}

/// Parsed `.d` dep-info dependencies and `# env-dep:` pairs emitted by `rustc`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDepInfo {
    pub files: Vec<String>,
    pub env_deps: BTreeMap<String, Option<String>>,
}

fn next_temp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn unique_temp_path(target: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = next_temp_seq();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("artifact");
    target.with_file_name(format!(".{file_name}.gp-tmp-{pid}-{nanos}-{seq}"))
}

/// Resolves `<git-common-dir>/gitpulse/build-cache` for a repository or worktree.
pub fn resolve_build_cache_dir(repo_or_worktree: &Path) -> Result<PathBuf, String> {
    if let Some(explicit) =
        waylode_lib::env_compat::var_compat(ENV_BUILD_CACHE_DIR, LEGACY_ENV_BUILD_CACHE_DIR)
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    resolve_repo_build_cache_dir(repo_or_worktree)
}

/// Resolves `<git-common-dir>/gitpulse/build-cache` directly from Git metadata,
/// ignoring process environment overrides.
pub fn resolve_repo_build_cache_dir(repo_or_worktree: &Path) -> Result<PathBuf, String> {
    let out = capture_command(
        "git",
        &["rev-parse", "--git-common-dir"],
        Some(repo_or_worktree),
        Duration::from_secs(5),
        &[],
    )
    .map_err(|e| e.into_message())?;
    if !out.success {
        return Err(format!(
            "cannot resolve git-common-dir for {}: {}",
            repo_or_worktree.display(),
            out.stderr_text().trim()
        ));
    }
    let raw = out.stdout_text();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git rev-parse --git-common-dir returned empty path".to_string());
    }
    let common_raw = PathBuf::from(trimmed);
    let common_abs = if common_raw.is_absolute() {
        common_raw
    } else {
        repo_or_worktree.join(common_raw)
    };
    let common = fs::canonicalize(&common_abs).unwrap_or(common_abs);
    Ok(BUILD_CACHE_SUBDIR
        .split('/')
        .fold(common, |acc, part| acc.join(part)))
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

struct StatsLockGuard {
    lock_path: PathBuf,
}

impl Drop for StatsLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn acquire_stats_lock(cache_dir: &Path) -> Option<StatsLockGuard> {
    if fs::create_dir_all(cache_dir).is_err() {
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
                // Evict stale lockfiles left by killed processes (>10s old).
                if let Ok(meta) = fs::metadata(&lock_path) {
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

fn update_counters(cache_dir: &Path, f: impl FnOnce(&mut BuildCacheCounters)) {
    let Some(_guard) = acquire_stats_lock(cache_dir) else {
        return;
    };
    let stats_path = cache_dir.join(STATS_FILE);
    let mut counters: BuildCacheCounters = match read_json_bounded(&stats_path) {
        Ok(c) => c,
        Err(_) => {
            // Keep the unreadable file for inspection instead of silently restarting
            // from zero, and say so in the new counters.
            let _ = fs::rename(&stats_path, cache_dir.join(format!("{STATS_FILE}.corrupt")));
            BuildCacheCounters {
                stats_resets: 1,
                ..BuildCacheCounters::default()
            }
        }
    };
    f(&mut counters);
    if let Ok(bytes) = serde_json::to_vec_pretty(&counters) {
        let _ = write_atomic(&stats_path, &bytes);
    }
}

/// Resolves the maximum build-cache byte cap from an explicit override,
/// `WAYLODE_BUILD_CACHE_MAX_BYTES` / `GITPULSE_BUILD_CACHE_MAX_BYTES`, or
/// [`DEFAULT_MAX_CACHE_BYTES`] (4 GiB).
pub fn resolve_max_cache_bytes(explicit: Option<u64>) -> u64 {
    if let Some(limit) = explicit {
        return limit;
    }
    if let Some(raw) = waylode_lib::env_compat::var_compat(
        ENV_BUILD_CACHE_MAX_BYTES,
        LEGACY_ENV_BUILD_CACHE_MAX_BYTES,
    ) {
        if let Ok(parsed) = raw.trim().parse::<u64>() {
            return parsed;
        }
    }
    DEFAULT_MAX_CACHE_BYTES
}

/// Computes the 80% low watermark target for eviction given a byte cap.
fn low_watermark_bytes(limit: u64) -> u64 {
    ((u128::from(limit) * u128::from(LOW_WATERMARK_PERCENT)) / 100) as u64
}

/// Computes the stored-byte threshold between background prune checks triggered by
/// `waylode-rustc`, scaling down with small `WAYLODE_BUILD_CACHE_MAX_BYTES` overrides.
fn prune_check_interval_bytes(limit: u64) -> u64 {
    (limit / 10).clamp(1, DEFAULT_PRUNE_CHECK_INTERVAL_BYTES)
}

/// Returns true if `name` is an orphaned `.gp-tmp-*` staging file created by [`unique_temp_path`].
fn is_temp_staging_file(name: &str) -> bool {
    name.starts_with('.') && name.contains(".gp-tmp-")
}

/// Guard holding a shared (`LOCK_SH`) or exclusive (`LOCK_EX`) advisory file lock on
/// `<cache_dir>/.cache.lock`. The lock is released automatically when the file closes.
struct CacheLockGuard {
    _file: fs::File,
}

enum ExclusiveLockAttempt {
    Acquired(Option<CacheLockGuard>),
    Contended,
}

fn open_cache_lock_file(cache_dir: &Path) -> std::io::Result<fs::File> {
    let lock_path = cache_dir.join(CACHE_LOCK_FILE);
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(lock_path)
}

/// Acquires a cross-process shared lock (`LOCK_SH`) on `<cache_dir>/.cache.lock` for
/// concurrent cache restores and stores. Falls back gracefully if locking is unsupported.
fn acquire_cache_shared_lock(cache_dir: &Path) -> Option<CacheLockGuard> {
    if fs::create_dir_all(cache_dir).is_err() {
        return None;
    }
    let file = open_cache_lock_file(cache_dir).ok()?;
    match file.lock_shared() {
        Ok(()) => Some(CacheLockGuard { _file: file }),
        Err(_) => None,
    }
}

/// Attempts a non-blocking cross-process exclusive lock (`LOCK_EX | LOCK_NB`) on
/// `<cache_dir>/.cache.lock` for pruning. Returns [`ExclusiveLockAttempt::Contended`]
/// immediately when any `waylode-rustc` restore or store holds `LOCK_SH`.
fn try_acquire_cache_exclusive_lock(cache_dir: &Path) -> Result<ExclusiveLockAttempt, String> {
    if !cache_dir.is_dir() {
        return Ok(ExclusiveLockAttempt::Acquired(None));
    }
    let file = match open_cache_lock_file(cache_dir) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ExclusiveLockAttempt::Acquired(None));
        }
        Err(e) => {
            return Err(format!(
                "cannot open cache lock in {}: {e}",
                cache_dir.display()
            ));
        }
    };
    match file.try_lock() {
        Ok(()) => Ok(ExclusiveLockAttempt::Acquired(Some(CacheLockGuard {
            _file: file,
        }))),
        Err(fs::TryLockError::WouldBlock) => Ok(ExclusiveLockAttempt::Contended),
        // Platforms or filesystems without advisory locking fall back to grace-window protection.
        Err(fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
            Ok(ExclusiveLockAttempt::Acquired(None))
        }
        Err(fs::TryLockError::Error(e)) => Err(format!(
            "cannot lock build cache {}: {e}",
            cache_dir.display()
        )),
    }
}

/// Refreshes a file's modification time to `now` when its current mtime is at least
/// `min_age` old, so hot cache entries survive LRU eviction ahead of cold entries.
fn refresh_mtime_if_stale(path: &Path, now: SystemTime, min_age: Duration) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    let Ok(mtime) = meta.modified() else {
        return;
    };
    if now.duration_since(mtime).unwrap_or_default() >= min_age {
        if let Ok(file) = OpenOptions::new().write(true).open(path) {
            let _ = file.set_modified(now);
        }
    }
}

fn is_older_than(mtime: SystemTime, now: SystemTime, threshold: Duration) -> bool {
    now.duration_since(mtime).unwrap_or_default() >= threshold
}

/// Reads current build-cache statistics (and optionally prunes entries exceeding the byte cap).
pub fn inspect_or_prune_cache(
    cache_dir: &Path,
    prune: bool,
    max_bytes: Option<u64>,
) -> Result<BuildCacheReport, String> {
    let (prune_active, prune_skipped_locked, _cache_lock) = if prune {
        match try_acquire_cache_exclusive_lock(cache_dir)? {
            ExclusiveLockAttempt::Acquired(guard) => (true, false, guard),
            ExclusiveLockAttempt::Contended => (false, true, None),
        }
    } else {
        (false, false, None)
    };

    let counters: BuildCacheCounters = {
        let _guard = acquire_stats_lock(cache_dir);
        // A corrupt or oversize stats file is an error, never an all-zero report: zero
        // counters would read as "an empty cache that never hit".
        read_json_bounded(&cache_dir.join(STATS_FILE))?
    };

    let mut blobs: Vec<(PathBuf, String, u64, SystemTime)> = Vec::new();
    let mut manifests: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut temp_files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();

    let blobs_root = cache_dir.join("blobs");
    if blobs_root.is_dir() {
        for shard in fs::read_dir(&blobs_root).map_err(|e| e.to_string())? {
            let shard = shard.map_err(|e| e.to_string())?;
            let shard_path = shard.path();
            let Ok(shard_ft) = shard.file_type() else {
                continue;
            };
            if shard_ft.is_symlink() {
                continue;
            }
            if shard_ft.is_file() {
                if let Some(name) = shard_path.file_name().and_then(|s| s.to_str()) {
                    if is_temp_staging_file(name) {
                        if let Ok(meta) = fs::symlink_metadata(&shard_path) {
                            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                            temp_files.push((shard_path, meta.len(), mtime));
                        }
                    }
                }
                continue;
            }
            if !shard_ft.is_dir() {
                continue;
            }
            let Ok(shard_entries) = fs::read_dir(&shard_path) else {
                continue;
            };
            for entry in shard_entries {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let meta = match fs::symlink_metadata(&path) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(format!("cannot stat blob {}: {e}", path.display())),
                };
                if meta.file_type().is_symlink() || !meta.is_file() {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                if is_temp_staging_file(name) {
                    temp_files.push((path, meta.len(), mtime));
                } else if !name.starts_with('.') {
                    let name_owned = name.to_string();
                    blobs.push((path, name_owned, meta.len(), mtime));
                }
            }
        }
    }

    let direct_root = cache_dir.join("direct");
    if direct_root.is_dir() {
        for shard in fs::read_dir(&direct_root).map_err(|e| e.to_string())? {
            let shard = shard.map_err(|e| e.to_string())?;
            let shard_path = shard.path();
            let Ok(shard_ft) = shard.file_type() else {
                continue;
            };
            if shard_ft.is_symlink() {
                continue;
            }
            if shard_ft.is_file() {
                if let Some(name) = shard_path.file_name().and_then(|s| s.to_str()) {
                    if is_temp_staging_file(name) {
                        if let Ok(meta) = fs::symlink_metadata(&shard_path) {
                            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                            temp_files.push((shard_path, meta.len(), mtime));
                        }
                    }
                }
                continue;
            }
            if !shard_ft.is_dir() {
                continue;
            }
            let Ok(shard_entries) = fs::read_dir(&shard_path) else {
                continue;
            };
            for entry in shard_entries {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let meta = match fs::symlink_metadata(&path) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(format!("cannot stat manifest {}: {e}", path.display())),
                };
                if meta.file_type().is_symlink() || !meta.is_file() {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                if is_temp_staging_file(name) {
                    temp_files.push((path, meta.len(), mtime));
                } else if !name.starts_with('.')
                    && path.extension().and_then(|s| s.to_str()) == Some("json")
                {
                    manifests.push((path, meta.len(), mtime));
                }
            }
        }
    }

    let mut total_blob_bytes: u64 = blobs.iter().map(|(_, _, sz, _)| *sz).sum();
    let mut total_manifest_bytes: u64 = manifests.iter().map(|(_, sz, _)| *sz).sum();
    let mut total_temp_bytes: u64 = temp_files.iter().map(|(_, sz, _)| *sz).sum();
    let mut pruned_blobs = 0usize;
    let mut pruned_manifests = 0usize;
    let mut pruned_temp_files = 0usize;
    let mut pruned_bytes = 0u64;

    if prune_active {
        let now = SystemTime::now();

        // Phase 1: Sweep orphaned `.gp-tmp-*` staging files past the 10-minute grace age.
        let mut kept_temps = Vec::with_capacity(temp_files.len());
        for (path, sz, mtime) in temp_files {
            if is_older_than(mtime, now, TEMP_FILE_STALE_AGE) && fs::remove_file(&path).is_ok() {
                total_temp_bytes = total_temp_bytes.saturating_sub(sz);
                pruned_temp_files += 1;
                pruned_bytes += sz;
            } else {
                kept_temps.push((path, sz, mtime));
            }
        }
        temp_files = kept_temps;

        let limit = resolve_max_cache_bytes(max_bytes);
        let low_watermark = low_watermark_bytes(limit);
        let mut total_cache_bytes = total_blob_bytes
            .saturating_add(total_manifest_bytes)
            .saturating_add(total_temp_bytes);

        // Phase 2: High-watermark trigger (100% of cap), pruning down to 80% low watermark.
        if total_cache_bytes > limit {
            let mut live_blob_digests: BTreeSet<String> = blobs
                .iter()
                .map(|(_, digest, _, _)| digest.clone())
                .collect();

            // 2a. Remove corrupt or orphaned manifests (older than the 60s safety grace window)
            //     and retain each surviving manifest's referenced blob digests so Step 2b can
            //     reclaim invalidated manifests in lockstep without double-reading JSON files.
            let mut tracked_manifests: Vec<(PathBuf, u64, SystemTime, Vec<String>)> =
                Vec::with_capacity(manifests.len());
            for (mpath, msz, mtime) in manifests {
                let eligible = is_older_than(mtime, now, ENTRY_SAFETY_GRACE_AGE);
                match read_direct_manifest(&mpath) {
                    Ok(Some(m)) => {
                        let refs: Vec<String> =
                            m.artifacts.into_iter().map(|a| a.blob_blake3).collect();
                        let orphaned = refs.iter().any(|d| !live_blob_digests.contains(d));
                        if eligible && orphaned && fs::remove_file(&mpath).is_ok() {
                            total_manifest_bytes = total_manifest_bytes.saturating_sub(msz);
                            total_cache_bytes = total_cache_bytes.saturating_sub(msz);
                            pruned_manifests += 1;
                            pruned_bytes += msz;
                        } else {
                            tracked_manifests.push((mpath, msz, mtime, refs));
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        if eligible && fs::remove_file(&mpath).is_ok() {
                            total_manifest_bytes = total_manifest_bytes.saturating_sub(msz);
                            total_cache_bytes = total_cache_bytes.saturating_sub(msz);
                            pruned_manifests += 1;
                            pruned_bytes += msz;
                        } else {
                            tracked_manifests.push((mpath, msz, mtime, Vec::new()));
                        }
                    }
                }
            }

            // 2b. Evict oldest eligible blobs until total cache size <= 80% low watermark,
            //     immediately removing eligible manifests referencing each evicted blob so
            //     their reclaimed bytes count toward the low watermark before the next blob.
            if total_cache_bytes > low_watermark {
                blobs.sort_by_key(|(_, _, _, mtime)| *mtime);
                let mut kept_blobs = Vec::with_capacity(blobs.len());
                for (path, digest, sz, mtime) in blobs {
                    if total_cache_bytes > low_watermark
                        && is_older_than(mtime, now, ENTRY_SAFETY_GRACE_AGE)
                    {
                        if fs::remove_file(&path).is_ok() {
                            total_blob_bytes = total_blob_bytes.saturating_sub(sz);
                            total_cache_bytes = total_cache_bytes.saturating_sub(sz);
                            pruned_blobs += 1;
                            pruned_bytes += sz;
                            live_blob_digests.remove(&digest);

                            let mut remaining_manifests =
                                Vec::with_capacity(tracked_manifests.len());
                            for (mpath, msz, mtime, refs) in tracked_manifests {
                                let references_evicted = refs.iter().any(|d| d == &digest);
                                if references_evicted
                                    && is_older_than(mtime, now, ENTRY_SAFETY_GRACE_AGE)
                                    && fs::remove_file(&mpath).is_ok()
                                {
                                    total_manifest_bytes = total_manifest_bytes.saturating_sub(msz);
                                    total_cache_bytes = total_cache_bytes.saturating_sub(msz);
                                    pruned_manifests += 1;
                                    pruned_bytes += msz;
                                } else {
                                    remaining_manifests.push((mpath, msz, mtime, refs));
                                }
                            }
                            tracked_manifests = remaining_manifests;
                        } else {
                            kept_blobs.push((path, digest, sz, mtime));
                        }
                    } else {
                        kept_blobs.push((path, digest, sz, mtime));
                    }
                }
                blobs = kept_blobs;
            }

            manifests = tracked_manifests
                .into_iter()
                .map(|(mpath, msz, mtime, _)| (mpath, msz, mtime))
                .collect();

            // 2c. If manifests alone still exceed the low watermark, evict oldest eligible manifests.
            if total_cache_bytes > low_watermark {
                manifests.sort_by_key(|(_, _, mtime)| *mtime);
                let mut kept_manifests = Vec::with_capacity(manifests.len());
                for (mpath, msz, mtime) in manifests {
                    if total_cache_bytes > low_watermark
                        && is_older_than(mtime, now, ENTRY_SAFETY_GRACE_AGE)
                    {
                        if fs::remove_file(&mpath).is_ok() {
                            total_manifest_bytes = total_manifest_bytes.saturating_sub(msz);
                            total_cache_bytes = total_cache_bytes.saturating_sub(msz);
                            pruned_manifests += 1;
                            pruned_bytes += msz;
                        } else {
                            kept_manifests.push((mpath, msz, mtime));
                        }
                    } else {
                        kept_manifests.push((mpath, msz, mtime));
                    }
                }
                manifests = kept_manifests;
            }
        }
    }

    let total_cache_bytes = total_blob_bytes
        .saturating_add(total_manifest_bytes)
        .saturating_add(total_temp_bytes);

    Ok(BuildCacheReport {
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        counters,
        blob_count: blobs.len(),
        manifest_count: manifests.len(),
        total_blob_bytes,
        total_manifest_bytes,
        temp_file_count: temp_files.len(),
        total_temp_bytes,
        total_cache_bytes,
        pruned_blobs,
        pruned_manifests,
        pruned_temp_files,
        pruned_bytes,
        prune_skipped_locked,
    })
}

fn read_direct_manifest(path: &Path) -> Result<Option<DirectManifest>, String> {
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
    serde_json::from_slice(&buf)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Prefix `blake3_hash` puts on every digest.
const DIGEST_PREFIX: &str = "b3_";
/// Hex digits in a 256-bit digest.
const DIGEST_HEX_LEN: usize = 64;

/// True for exactly what `blake3_hash` produces: `b3_` plus 64 lowercase hex digits.
fn is_valid_digest(digest: &str) -> bool {
    digest.strip_prefix(DIGEST_PREFIX).is_some_and(|hex| {
        hex.len() == DIGEST_HEX_LEN && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// True when `name` is one plain file name: no separators (either flavour), no `.`/`..`,
/// not absolute, not empty. Anything read from a manifest is joined onto a directory
/// only after this holds, because the cache is shared by every sibling worktree and a
/// manifest is untrusted input.
fn is_single_path_component(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn blob_path_for(cache_dir: &Path, digest: &str) -> Result<PathBuf, String> {
    if !is_valid_digest(digest) {
        return Err(format!("invalid blob digest {digest:?}"));
    }
    Ok(cache_dir.join("blobs").join(&digest[0..2]).join(digest))
}

/// Rejects a manifest whose names or digests are not plain values, before any path is
/// built from them.
fn validate_manifest_names(manifest: &DirectManifest) -> Result<(), String> {
    if !is_single_path_component(&manifest.dep_file_name) {
        return Err(format!(
            "manifest dep_file_name {:?} is not a plain file name",
            manifest.dep_file_name
        ));
    }
    for art in &manifest.artifacts {
        if !is_single_path_component(&art.file_name) {
            return Err(format!(
                "manifest artifact name {:?} is not a plain file name",
                art.file_name
            ));
        }
        if !is_valid_digest(&art.blob_blake3) {
            return Err(format!(
                "manifest blob digest {:?} is not `b3_` plus 64 lowercase hex digits",
                art.blob_blake3
            ));
        }
        if art.size_bytes > MAX_ARTIFACT_BYTES {
            return Err(format!(
                "manifest artifact {:?} claims {} bytes (limit {MAX_ARTIFACT_BYTES})",
                art.file_name, art.size_bytes
            ));
        }
    }
    Ok(())
}

fn manifest_path_for(cache_dir: &Path, direct_key: &str) -> PathBuf {
    let shard = direct_key.get(0..2).unwrap_or("00");
    cache_dir
        .join("direct")
        .join(shard)
        .join(format!("{direct_key}.json"))
}

fn hash_file_blake3(path: &Path) -> Result<(String, u64), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let len = meta.len();
    if len > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "{} ({} B) exceeds {} B cache limit",
            path.display(),
            len,
            MAX_ARTIFACT_BYTES
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok((blake3_hash(&bytes), len))
}

fn resolve_executable_path(program: &Path) -> PathBuf {
    if program.is_absolute() || program.components().count() > 1 {
        return program.to_path_buf();
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
            #[cfg(windows)]
            if program.extension().is_none() {
                let exe = dir.join(format!("{}.exe", program.to_string_lossy()));
                if exe.is_file() {
                    return exe;
                }
            }
        }
    }
    program.to_path_buf()
}

fn compiler_identity_digest(cache_dir: &Path, rustc: &Path) -> Result<String, String> {
    let resolved = resolve_executable_path(rustc);
    let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
    let toolchain_env = std::env::var("RUSTUP_TOOLCHAIN").unwrap_or_default();
    let key = if toolchain_env.is_empty() {
        canon.to_string_lossy().into_owned()
    } else {
        format!("{}#toolchain={toolchain_env}", canon.to_string_lossy())
    };
    let meta =
        fs::metadata(&canon).map_err(|e| format!("cannot stat rustc {}: {e}", canon.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let compilers_path = cache_dir.join(COMPILERS_FILE);
    if let Ok(cache) = read_json_bounded::<CompilerIdCache>(&compilers_path) {
        if let Some(hit) = cache.entries.get(&key) {
            if hit.size == size && hit.mtime_ns == mtime_ns {
                return Ok(hit.vv_blake3.clone());
            }
        }
    }

    let out = Command::new(&canon)
        .arg("-vV")
        .output()
        .map_err(|e| format!("failed to run rustc -vV: {e}"))?;
    if !out.status.success() {
        return Err("rustc -vV exited non-zero".to_string());
    }
    let vv_blake3 = blake3_hash(&out.stdout);

    if let Some(_guard) = acquire_stats_lock(cache_dir) {
        let mut cache: CompilerIdCache = read_json_bounded(&compilers_path).unwrap_or_default();
        if cache.entries.len() < 64 {
            cache.entries.insert(
                key,
                CompilerIdRecord {
                    size,
                    mtime_ns,
                    vv_blake3: vv_blake3.clone(),
                },
            );
            if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
                let _ = write_atomic(&compilers_path, &bytes);
            }
        }
    }

    Ok(vv_blake3)
}

/// Parses a `rustc`-generated Makefile `.d` dep-info file, including `\ `-escaped
/// spaces in paths, line continuations, and `# env-dep:KEY=VAL` annotations.
pub fn parse_dep_info(text: &str) -> ParsedDepInfo {
    let mut env_deps = BTreeMap::new();
    let mut logical_lines = Vec::new();
    let mut current = String::new();

    for raw_line in text.lines() {
        if let Some(rest) = raw_line.strip_prefix("# env-dep:") {
            if let Some((k, v)) = rest.split_once('=') {
                env_deps.insert(k.to_string(), Some(unescape_env_dep(v)));
            } else if !rest.trim().is_empty() {
                env_deps.insert(rest.trim().to_string(), None);
            }
            continue;
        }
        if raw_line.trim_start().starts_with('#') {
            continue;
        }
        let trimmed_end = raw_line.trim_end_matches('\r');
        // Count trailing backslashes: odd count means line continuation.
        let trailing_bs = trimmed_end.chars().rev().take_while(|&c| c == '\\').count();
        if trailing_bs % 2 == 1 {
            current.push_str(&trimmed_end[..trimmed_end.len() - 1]);
            current.push(' ');
        } else {
            current.push_str(trimmed_end);
            if !current.trim().is_empty() {
                logical_lines.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if !current.trim().is_empty() {
        logical_lines.push(current);
    }

    let mut seen = BTreeSet::new();
    let mut files = Vec::new();

    for line in logical_lines {
        let Some(rhs) = split_makefile_rule_rhs(&line) else {
            continue;
        };
        for dep in split_makefile_escaped_words(rhs) {
            if !dep.is_empty() && seen.insert(dep.clone()) {
                files.push(dep);
            }
        }
    }

    ParsedDepInfo { files, env_deps }
}

fn unescape_env_dep(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn split_makefile_rule_rhs(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b':' {
            // Skip Windows drive letter prefix like `C:\...`
            if i == 1 && bytes[0].is_ascii_alphabetic() && bytes.get(2) == Some(&b'\\') {
                i += 1;
                continue;
            }
            let after = &line[i + 1..];
            if after.is_empty() {
                return Some("");
            }
            if after.starts_with(char::is_whitespace) {
                return Some(after.trim_start());
            }
        }
        i += 1;
    }
    None
}

fn split_makefile_escaped_words(rhs: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars().peekable();

    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c == '\\' {
            match chars.peek().copied() {
                Some(' ') | Some('#') | Some(':') | Some('\\') => {
                    cur.push(chars.next().unwrap());
                }
                _ => cur.push('\\'),
            }
        } else if c == '$' && chars.peek() == Some(&'$') {
            chars.next();
            cur.push('$');
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

#[derive(Debug)]
enum Classification {
    Probe,
    Passthrough,
    Cacheable(Box<CacheableInvocation>),
}

#[derive(Debug)]
struct CacheableInvocation {
    crate_name: String,
    extra_filename: String,
    out_dir: PathBuf,
    input_rs: PathBuf,
    normalized_flags: Vec<String>,
    extern_files: Vec<(String, PathBuf)>,
    bare_externs: Vec<String>,
    /// `-L dependency=` / `-L all=` / bare `-L` directories searched for bare `--extern` crates.
    dep_search_dirs: Vec<PathBuf>,
    /// `-l [KIND[:MODIFIERS]=]NAME[:RENAME]` libraries, in command-line order.
    native_libs: Vec<NativeLib>,
    /// Absolute `-L native=` / `-L all=` / bare `-L` directories searched for them.
    native_search_dirs: Vec<PathBuf>,
}

/// One `-l` native library request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeLib {
    kind: String,
    name: String,
    verbatim: bool,
}

/// Parses `[KIND[:MODIFIERS]=]NAME[:RENAME]`. `link-arg` is a linker argument, not a
/// library, and yields `None`.
fn parse_native_lib_spec(spec: &str) -> Option<NativeLib> {
    let (kind_part, rest) = match spec.split_once('=') {
        Some((k, r)) => (k, r),
        None => ("dylib", spec),
    };
    let (kind, modifiers) = kind_part.split_once(':').unwrap_or((kind_part, ""));
    if kind == "link-arg" {
        return None;
    }
    let name = rest.split(':').next().unwrap_or(rest);
    Some(NativeLib {
        kind: kind.to_string(),
        name: name.to_string(),
        verbatim: modifiers.split(',').any(|m| m == "+verbatim"),
    })
}

/// A `-L [KIND=]PATH` directory that rustc searches for native libraries.
fn parse_native_search_dir(val: &str, cwd: &Path) -> Option<PathBuf> {
    let (kind, path) = match val.split_once('=') {
        Some((k, p)) if matches!(k, "dependency" | "crate" | "native" | "framework" | "all") => {
            (k, p)
        }
        _ => ("all", val),
    };
    if !matches!(kind, "native" | "all") || path.is_empty() {
        return None;
    }
    let p = PathBuf::from(path);
    Some(if p.is_absolute() { p } else { cwd.join(p) })
}

/// A `-L [KIND=]PATH` directory that rustc searches for Rust crates and proc-macros.
fn parse_dep_search_dir(val: &str, cwd: &Path) -> Option<PathBuf> {
    let (kind, path) = match val.split_once('=') {
        Some((k, p)) if matches!(k, "dependency" | "crate" | "native" | "framework" | "all") => {
            (k, p)
        }
        _ => ("all", val),
    };
    if !matches!(kind, "dependency" | "crate" | "all") || path.is_empty() {
        return None;
    }
    let p = PathBuf::from(path);
    Some(if p.is_absolute() { p } else { cwd.join(p) })
}

fn normalize_extern_crate_name(raw_name: &str) -> &str {
    raw_name.rsplit_once(':').map_or(raw_name, |(_, n)| n)
}

fn is_proc_macro_dylib_ext(ext: &str) -> bool {
    matches!(ext, "dylib" | "so" | "dll")
}

fn extract_crate_stem_from_artifact(path: &Path) -> Option<String> {
    let file_stem = path.file_stem()?.to_str()?;
    let without_lib = file_stem.trim_prefix("lib");
    let crate_part = match without_lib.rsplit_once('-') {
        Some((stem, suffix))
            if !stem.is_empty()
                && !suffix.is_empty()
                && suffix.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            stem
        }
        _ => without_lib,
    };
    Some(crate_part.replace('-', "_"))
}

fn resolve_bare_extern_candidates(crate_name: &str, dep_search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    let lib_exact = format!("lib{crate_name}.");
    let lib_hashed = format!("lib{crate_name}-");
    let dll_exact = format!("{crate_name}.dll");
    let dll_hashed = format!("{crate_name}-");
    for dir in dep_search_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "rlib" | "rmeta" | "dylib" | "so" | "dll") {
                continue;
            }
            let hit = fname.starts_with(&lib_exact)
                || fname.starts_with(&lib_hashed)
                || fname == dll_exact
                || (ext == "dll" && fname.starts_with(&dll_hashed));
            if hit && p.is_file() {
                matches.push(p);
            }
        }
    }
    matches.sort();
    matches.dedup();
    matches
}

fn is_allowed_pure_proc_macro(crate_name: &str, path: &Path) -> bool {
    let norm = crate_name.replace('-', "_");
    if IMPURE_MACRO_FACADE_DENYLIST.contains(&norm.as_str()) {
        return false;
    }
    if !PURE_AST_PROC_MACRO_ALLOWLIST.contains(&norm.as_str()) {
        return false;
    }
    if let Some(stem) = extract_crate_stem_from_artifact(path) {
        if IMPURE_MACRO_FACADE_DENYLIST.contains(&stem.as_str())
            || !PURE_AST_PROC_MACRO_ALLOWLIST.contains(&stem.as_str())
        {
            return false;
        }
    }
    true
}

/// True ONLY when every proc-macro dynamic library (`--extern` or bare `--extern`) is on
/// [`PURE_AST_PROC_MACRO_ALLOWLIST`] and no known impure macro facade (`sqlx`, `tauri`,
/// `include_dir`, `rust_embed`, ...) is linked.
fn has_only_pure_ast_proc_macros(inv: &CacheableInvocation) -> bool {
    for (raw_name, path) in &inv.extern_files {
        let crate_name = normalize_extern_crate_name(raw_name).replace('-', "_");
        if IMPURE_MACRO_FACADE_DENYLIST.contains(&crate_name.as_str()) {
            return false;
        }
        if let Some(stem) = extract_crate_stem_from_artifact(path) {
            if IMPURE_MACRO_FACADE_DENYLIST.contains(&stem.as_str()) {
                return false;
            }
        }
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if is_proc_macro_dylib_ext(ext) && !is_allowed_pure_proc_macro(&crate_name, path) {
            return false;
        }
    }
    for raw_name in &inv.bare_externs {
        let crate_name = normalize_extern_crate_name(raw_name).replace('-', "_");
        if matches!(
            crate_name.as_str(),
            "proc_macro" | "std" | "core" | "alloc" | "test"
        ) {
            continue;
        }
        if IMPURE_MACRO_FACADE_DENYLIST.contains(&crate_name.as_str()) {
            return false;
        }
        let candidates = resolve_bare_extern_candidates(&crate_name, &inv.dep_search_dirs);
        if candidates.is_empty() {
            return false;
        }
        for cand in &candidates {
            let ext = cand.extension().and_then(|s| s.to_str()).unwrap_or("");
            if is_proc_macro_dylib_ext(ext) && !is_allowed_pure_proc_macro(&crate_name, cand) {
                return false;
            }
        }
    }
    true
}

/// File names rustc may pick for `lib` in a search directory.
fn native_lib_candidates(lib: &NativeLib) -> Vec<String> {
    if lib.verbatim {
        return vec![lib.name.clone()];
    }
    let n = &lib.name;
    match lib.kind.as_str() {
        "static" => vec![format!("lib{n}.a"), format!("{n}.lib")],
        "framework" => Vec::new(),
        _ => vec![
            format!("lib{n}.dylib"),
            format!("lib{n}.so"),
            format!("{n}.dll"),
            format!("{n}.dll.lib"),
            format!("{n}.lib"),
            format!("lib{n}.a"),
        ],
    }
}

/// Content digests of every native library file the invocation can link, as sorted
/// key-material lines. rustc's dep-info does not list native libraries and an rlib
/// bundles `static` ones, so a changed library under an unchanged name must change the
/// key. The search directory itself is not part of the line, so identical bytes at a
/// different path still share an entry.
///
/// A `static` library that cannot be found is an error (uncacheable): keying it by
/// name alone would restore an rlib that embeds a stale copy. `dylib` and `framework`
/// libraries that are not under any `-L` directory are system libraries; they are
/// keyed by name (already in the flags) and by the compiler identity.
fn native_lib_key_lines(inv: &CacheableInvocation) -> Result<Vec<String>, String> {
    let mut lines = BTreeSet::new();
    for lib in &inv.native_libs {
        if !is_single_path_component(&lib.name) {
            return Err(format!(
                "native library name {:?} is not a plain name",
                lib.name
            ));
        }
        let mut found = false;
        for dir in &inv.native_search_dirs {
            for cand in native_lib_candidates(lib) {
                let path = dir.join(&cand);
                if path.is_file() {
                    let (digest, _) = hash_file_blake3(&path)?;
                    lines.insert(format!(
                        "native {}:{}:{cand}={digest}\n",
                        lib.kind, lib.name
                    ));
                    found = true;
                }
            }
        }
        if !found && lib.kind == "static" {
            return Err(format!(
                "static native library {:?} not found in any -L native search directory",
                lib.name
            ));
        }
    }
    Ok(lines.into_iter().collect())
}

fn expand_rustc_response_files(args: &[String], cwd: &Path) -> Result<Vec<String>, ()> {
    let mut out = Vec::with_capacity(args.len());
    expand_rustc_response_files_iter(args.iter().map(String::as_str), cwd, 0, &mut out)?;
    Ok(out)
}

fn expand_rustc_response_files_iter<'a>(
    args: impl Iterator<Item = &'a str>,
    cwd: &Path,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), ()> {
    if depth > MAX_RSP_DEPTH {
        return Err(());
    }
    for arg in args {
        if let Some(rsp_rel) = arg.strip_prefix('@') {
            if rsp_rel.is_empty() || depth == MAX_RSP_DEPTH {
                return Err(());
            }
            let rsp_path = {
                let p = Path::new(rsp_rel);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cwd.join(p)
                }
            };
            let file = fs::File::open(&rsp_path).map_err(|_| ())?;
            let mut raw = Vec::new();
            file.take(MAX_RSP_FILE_BYTES + 1)
                .read_to_end(&mut raw)
                .map_err(|_| ())?;
            if raw.len() as u64 > MAX_RSP_FILE_BYTES {
                return Err(());
            }
            let text = std::str::from_utf8(&raw).map_err(|_| ())?;
            let text = text.trim_prefix('\u{feff}');
            expand_rustc_response_files_iter(text.lines(), cwd, depth + 1, out)?;
        } else {
            if out.len() >= MAX_EXPANDED_ARGS {
                return Err(());
            }
            out.push(arg.to_owned());
        }
    }
    Ok(())
}

fn classify_rustc_args(raw_args: &[String], cwd: &Path) -> Classification {
    if raw_args.is_empty() {
        return Classification::Probe;
    }
    let Ok(expanded) = expand_rustc_response_files(raw_args, cwd) else {
        return Classification::Passthrough;
    };
    let args = &expanded;
    if args.is_empty() {
        return Classification::Probe;
    }
    for arg in args {
        if arg == "-vV"
            || arg == "-V"
            || arg == "--version"
            || arg == "--print"
            || arg.starts_with("--print=")
        {
            return Classification::Probe;
        }
        if arg == "--test" || arg == "-" {
            return Classification::Passthrough;
        }
    }

    let mut crate_name: Option<String> = None;
    let mut crate_types: Vec<String> = Vec::new();
    let mut extra_filename = String::new();
    let mut out_dir: Option<PathBuf> = None;
    let mut input_rs: Option<PathBuf> = None;
    let mut emits: Vec<String> = Vec::new();
    let mut extern_files: Vec<(String, PathBuf)> = Vec::new();
    let mut bare_externs: Vec<String> = Vec::new();
    let mut dep_search_dirs: Vec<PathBuf> = Vec::new();
    let mut normalized_flags: Vec<String> = Vec::new();
    let mut native_libs: Vec<NativeLib> = Vec::new();
    let mut native_search_dirs: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--crate-name" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            crate_name = Some(val.clone());
            normalized_flags.push("--crate-name".to_string());
            normalized_flags.push(val.clone());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--crate-name=") {
            crate_name = Some(val.to_string());
            normalized_flags.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--crate-type" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            for part in val.split(',') {
                crate_types.push(part.to_string());
            }
            normalized_flags.push("--crate-type".to_string());
            normalized_flags.push(val.clone());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--crate-type=") {
            for part in val.split(',') {
                crate_types.push(part.to_string());
            }
            normalized_flags.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--out-dir" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            let p = PathBuf::from(val);
            out_dir = Some(if p.is_absolute() { p } else { cwd.join(p) });
            // Omit raw `--out-dir` path from normalized flags so sibling worktrees share keys.
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--out-dir=") {
            let p = PathBuf::from(val);
            out_dir = Some(if p.is_absolute() { p } else { cwd.join(p) });
            i += 1;
            continue;
        }
        if arg == "-o" || arg.starts_with("-o/") {
            return Classification::Passthrough;
        }
        if arg == "--emit" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            for item in val.split(',') {
                emits.push(item.split('=').next().unwrap_or(item).to_string());
                if item.contains('=') {
                    return Classification::Passthrough;
                }
            }
            normalized_flags.push("--emit".to_string());
            normalized_flags.push(val.clone());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--emit=") {
            for item in val.split(',') {
                emits.push(item.split('=').next().unwrap_or(item).to_string());
                if item.contains('=') {
                    return Classification::Passthrough;
                }
            }
            normalized_flags.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "-L" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            dep_search_dirs.extend(parse_dep_search_dir(val, cwd));
            native_search_dirs.extend(parse_native_search_dir(val, cwd));
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("-L") {
            dep_search_dirs.extend(parse_dep_search_dir(val, cwd));
            native_search_dirs.extend(parse_native_search_dir(val, cwd));
            i += 1;
            continue;
        }
        if arg == "-l" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            native_libs.extend(parse_native_lib_spec(val));
            normalized_flags.push("-l".to_string());
            normalized_flags.push(val.clone());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("-l") {
            if !val.is_empty() {
                native_libs.extend(parse_native_lib_spec(val));
                normalized_flags.push(arg.clone());
                i += 1;
                continue;
            }
        }
        if arg == "--extern" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            if let Some((name, raw_path)) = val.split_once('=') {
                // Handle `--extern priv:name=path` or `noprelude:name=path`
                let p = PathBuf::from(raw_path);
                let resolved = if p.is_absolute() { p } else { cwd.join(p) };
                extern_files.push((name.to_string(), resolved));
            } else {
                bare_externs.push(val.clone());
                normalized_flags.push("--extern".to_string());
                normalized_flags.push(val.clone());
            }
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--extern=") {
            if let Some((name, raw_path)) = val.split_once('=') {
                let p = PathBuf::from(raw_path);
                let resolved = if p.is_absolute() { p } else { cwd.join(p) };
                extern_files.push((name.to_string(), resolved));
            } else {
                bare_externs.push(val.to_string());
                normalized_flags.push(arg.clone());
            }
            i += 1;
            continue;
        }
        if arg == "-C" {
            let Some(val) = args.get(i + 1) else {
                return Classification::Passthrough;
            };
            if is_uncacheable_codegen_flag(val) {
                return Classification::Passthrough;
            }
            if let Some(ef) = val.strip_prefix("extra-filename=") {
                extra_filename = ef.to_string();
            }
            normalized_flags.push("-C".to_string());
            normalized_flags.push(val.clone());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("-C") {
            if !val.is_empty() {
                if is_uncacheable_codegen_flag(val) {
                    return Classification::Passthrough;
                }
                if let Some(ef) = val.strip_prefix("extra-filename=") {
                    extra_filename = ef.to_string();
                }
                normalized_flags.push(arg.clone());
                i += 1;
                continue;
            }
        }
        // Check positional `.rs` input file.
        if !arg.starts_with('-')
            && Path::new(arg).extension().and_then(|s| s.to_str()) == Some("rs")
        {
            if input_rs.is_some() {
                return Classification::Passthrough;
            }
            let p = PathBuf::from(arg);
            input_rs = Some(if p.is_absolute() { p } else { cwd.join(p) });
            i += 1;
            continue;
        }
        // Flags taking a separate value argument that must stay intact in normalized_flags:
        if matches!(
            arg.as_str(),
            "--edition"
                | "--target"
                | "--cap-lints"
                | "--cfg"
                | "--check-cfg"
                | "--error-format"
                | "--json"
                | "--color"
                | "--remap-path-prefix"
                | "-A"
                | "-W"
                | "-D"
                | "-F"
        ) {
            if let Some(val) = args.get(i + 1) {
                normalized_flags.push(arg.clone());
                normalized_flags.push(val.clone());
                i += 2;
                continue;
            }
        }
        normalized_flags.push(arg.clone());
        i += 1;
    }

    let Some(crate_name) = crate_name else {
        return Classification::Passthrough;
    };
    if crate_name == "build_script_build" {
        return Classification::Passthrough;
    }
    let Some(out_dir) = out_dir else {
        return Classification::Passthrough;
    };
    let Some(input_rs) = input_rs else {
        return Classification::Passthrough;
    };

    if crate_types.is_empty() {
        return Classification::Passthrough;
    }
    for ct in &crate_types {
        if !matches!(
            ct.as_str(),
            "lib" | "rlib" | "proc-macro" | "dylib" | "cdylib" | "staticlib"
        ) {
            return Classification::Passthrough;
        }
    }

    if !emits.is_empty() {
        if !emits.iter().any(|e| e == "dep-info") {
            return Classification::Passthrough;
        }
        for e in &emits {
            if !matches!(e.as_str(), "dep-info" | "metadata" | "link") {
                return Classification::Passthrough;
            }
        }
    }

    Classification::Cacheable(Box::new(CacheableInvocation {
        crate_name,
        extra_filename,
        out_dir,
        input_rs,
        normalized_flags,
        extern_files,
        bare_externs,
        dep_search_dirs,
        native_libs,
        native_search_dirs,
    }))
}

fn is_uncacheable_codegen_flag(val: &str) -> bool {
    val.starts_with("incremental=")
        || val.starts_with("profile-generate")
        || val.starts_with("profile-use")
        || val.starts_with("instrument-coverage")
}

fn normalize_manifest_dir_for_stage1(
    manifest_dir: &str,
    worktree_root_canon: Option<&Path>,
    worktree_root_raw: Option<&Path>,
) -> String {
    let mpath = Path::new(manifest_dir);
    let mcanon = fs::canonicalize(mpath).unwrap_or_else(|_| mpath.to_path_buf());
    for root in [worktree_root_canon, worktree_root_raw]
        .into_iter()
        .flatten()
    {
        for cand in [&mcanon, mpath] {
            if cand == root {
                return COMPILE_ONLY_MANIFEST_DIR_SENTINEL.to_string();
            }
            if let Ok(rel) = cand.strip_prefix(root) {
                return format!(
                    "{COMPILE_ONLY_MANIFEST_DIR_SENTINEL}/{}",
                    rel.to_string_lossy()
                );
            }
        }
    }
    manifest_dir.to_string()
}

fn compute_stage1_direct_key(
    compiler_vv_blake3: &str,
    inv: &CacheableInvocation,
    worktree_root_canon: Option<&Path>,
    worktree_root_raw: Option<&Path>,
    cargo_manifest_dir: Option<&str>,
) -> Result<String, String> {
    let mut material = Vec::with_capacity(4096);
    material.extend_from_slice(b"gitpulse-rustc-v1\n");
    material.extend_from_slice(compiler_vv_blake3.as_bytes());
    material.push(b'\n');

    let mut wt_prefixes: Vec<&str> = Vec::with_capacity(2);
    if let Some(wt_c) = worktree_root_canon.and_then(|p| p.to_str()) {
        if !wt_c.is_empty() {
            wt_prefixes.push(wt_c);
        }
    }
    if let Some(wt_r) = worktree_root_raw.and_then(|p| p.to_str()) {
        if !wt_r.is_empty() && !wt_prefixes.contains(&wt_r) {
            wt_prefixes.push(wt_r);
        }
    }
    wt_prefixes.sort_by_key(|b| std::cmp::Reverse(b.len()));

    for flag in &inv.normalized_flags {
        let mut normalized = flag.clone();
        for wt_str in &wt_prefixes {
            if normalized.contains(wt_str) {
                normalized = normalized.replace(wt_str, "$WT_ROOT");
            }
        }
        material.extend_from_slice(normalized.as_bytes());
        material.push(0);
    }

    let canon_input = fs::canonicalize(&inv.input_rs).unwrap_or_else(|_| inv.input_rs.clone());
    let rel_input = worktree_root_canon
        .and_then(|wt| canon_input.strip_prefix(wt).ok())
        .or_else(|| worktree_root_raw.and_then(|wt| inv.input_rs.strip_prefix(wt).ok()))
        .map(|p| format!("$WT/{}", p.to_string_lossy()))
        .unwrap_or_else(|| canon_input.to_string_lossy().into_owned());
    let (input_hash, _) = hash_file_blake3(&canon_input)?;
    material.extend_from_slice(rel_input.as_bytes());
    material.push(b'=');
    material.extend_from_slice(input_hash.as_bytes());
    material.push(b'\n');

    let mut extern_hashes: Vec<(String, String, String)> =
        Vec::with_capacity(inv.extern_files.len() + inv.bare_externs.len());
    for (name, path) in &inv.extern_files {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let (digest, _) = hash_file_blake3(path)?;
        let kind_tag = if is_proc_macro_dylib_ext(&ext) {
            format!("proc-macro:{name}")
        } else {
            name.clone()
        };
        extern_hashes.push((kind_tag, ext, digest));
    }
    for raw_name in &inv.bare_externs {
        let crate_name = normalize_extern_crate_name(raw_name).replace('-', "_");
        for cand in resolve_bare_extern_candidates(&crate_name, &inv.dep_search_dirs) {
            let ext = cand
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let (digest, _) = hash_file_blake3(&cand)?;
            let kind_tag = if is_proc_macro_dylib_ext(&ext) {
                format!("proc-macro-bare:{raw_name}")
            } else {
                format!("bare:{raw_name}")
            };
            extern_hashes.push((kind_tag, ext, digest));
        }
    }
    extern_hashes.sort();
    extern_hashes.dedup();
    for (name, ext, digest) in extern_hashes {
        material.extend_from_slice(name.as_bytes());
        material.push(b'.');
        material.extend_from_slice(ext.as_bytes());
        material.push(b'=');
        material.extend_from_slice(digest.as_bytes());
        material.push(b'\n');
    }

    for line in native_lib_key_lines(inv)? {
        material.extend_from_slice(line.as_bytes());
    }

    let pure_proc_macros = has_only_pure_ast_proc_macros(inv)
        && is_stage1_manifest_dir_safe(&inv.input_rs, cargo_manifest_dir);

    // Hash Cargo package/cfg/feature/rustflags environment variables deterministically.
    let mut env_pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            k.starts_with("CARGO_PKG_")
                || k.starts_with("CARGO_CFG_")
                || k.starts_with("CARGO_FEATURE_")
                || matches!(
                    k.as_str(),
                    "RUSTFLAGS"
                        | "CARGO_ENCODED_RUSTFLAGS"
                        | "PROFILE"
                        | "OPT_LEVEL"
                        | "DEBUG"
                        | "TARGET"
                        | "HOST"
                )
        })
        .collect();
    if let Some(mdir) = cargo_manifest_dir {
        let keyed_mdir = if pure_proc_macros {
            normalize_manifest_dir_for_stage1(mdir, worktree_root_canon, worktree_root_raw)
        } else {
            mdir.to_string()
        };
        env_pairs.push(("CARGO_MANIFEST_DIR".to_string(), keyed_mdir));
    }
    env_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    for (k, v) in env_pairs {
        material.extend_from_slice(k.as_bytes());
        material.push(b'=');
        material.extend_from_slice(v.as_bytes());
        material.push(0);
    }

    Ok(blake3_hash(&material))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RustLexToken {
    Ident(String),
    Punct(char),
    StrLit {
        value: String,
        has_escape: bool,
        is_raw: bool,
    },
}

fn try_lex_raw_string(s: &str) -> Option<Result<(String, usize), ()>> {
    let prefix_len = if s.starts_with("br") || s.starts_with("cr") {
        2
    } else if s.starts_with('r') {
        1
    } else {
        return None;
    };
    let hashes = s[prefix_len..].bytes().take_while(|&b| b == b'#').count();
    if s.as_bytes().get(prefix_len + hashes) != Some(&b'"') {
        return None;
    }
    let body_start = prefix_len + hashes + 1;
    let rest = &s[body_start..];
    let mut search_offset = 0usize;
    while let Some(rel_quote) = rest[search_offset..].find('"') {
        let quote_idx = search_offset + rel_quote;
        let after_quote = &rest[quote_idx + 1..];
        if after_quote.bytes().take(hashes).all(|b| b == b'#') && after_quote.len() >= hashes {
            let value = rest[..quote_idx].to_string();
            let consumed = body_start + quote_idx + 1 + hashes;
            return Some(Ok((value, consumed)));
        }
        search_offset = quote_idx + 1;
    }
    Some(Err(()))
}

fn lex_rust_simple_tokens(src: &str) -> Result<Vec<RustLexToken>, ()> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < src.len() {
        let s = &src[i..];
        let ch = s.chars().next().ok_or(())?;
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if s.starts_with("//") {
            if let Some(nl) = s.find('\n') {
                i += nl + 1;
            } else {
                break;
            }
            continue;
        }
        if s.starts_with("/*") {
            let mut depth = 1usize;
            i += 2;
            while depth > 0 {
                if i >= src.len() {
                    return Err(());
                }
                let rem = &src[i..];
                if rem.starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if rem.starts_with("*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    let c = rem.chars().next().ok_or(())?;
                    i += c.len_utf8();
                }
            }
            continue;
        }
        if let Some(raw_res) = try_lex_raw_string(s) {
            let (value, consumed) = raw_res?;
            tokens.push(RustLexToken::StrLit {
                value,
                has_escape: false,
                is_raw: true,
            });
            i += consumed;
            continue;
        }
        if s.starts_with('"') || s.starts_with("b\"") || s.starts_with("c\"") {
            let quote_offset = if s.starts_with('"') { 1 } else { 2 };
            let mut cursor = i + quote_offset;
            let mut value = String::new();
            let mut has_escape = false;
            let mut closed = false;
            while cursor < src.len() {
                let c = src[cursor..].chars().next().ok_or(())?;
                cursor += c.len_utf8();
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    has_escape = true;
                    let esc = src.get(cursor..).and_then(|r| r.chars().next()).ok_or(())?;
                    cursor += esc.len_utf8();
                    value.push(esc);
                } else {
                    value.push(c);
                }
            }
            if !closed {
                return Err(());
            }
            tokens.push(RustLexToken::StrLit {
                value,
                has_escape,
                is_raw: false,
            });
            i = cursor;
            continue;
        }
        if s.starts_with("b'") {
            let mut cursor = i + 2;
            let mut closed = false;
            while cursor < src.len() {
                let c = src[cursor..].chars().next().ok_or(())?;
                cursor += c.len_utf8();
                if c == '\'' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    let esc = src.get(cursor..).and_then(|r| r.chars().next()).ok_or(())?;
                    cursor += esc.len_utf8();
                }
            }
            if !closed {
                return Err(());
            }
            tokens.push(RustLexToken::Ident("<char>".to_string()));
            i = cursor;
            continue;
        }
        if ch == '\'' {
            let after = &s[1..];
            if after.starts_with('\\') {
                let mut cursor = i + 1;
                let mut closed = false;
                while cursor < src.len() {
                    let c = src[cursor..].chars().next().ok_or(())?;
                    cursor += c.len_utf8();
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    if c == '\\' {
                        let esc = src.get(cursor..).and_then(|r| r.chars().next()).ok_or(())?;
                        cursor += esc.len_utf8();
                    }
                }
                if !closed {
                    return Err(());
                }
                tokens.push(RustLexToken::Ident("<char>".to_string()));
                i = cursor;
                continue;
            }
            if let Some(first) = after.chars().next() {
                if first != '\''
                    && first != '\n'
                    && first != '\r'
                    && after[first.len_utf8()..].starts_with('\'')
                {
                    i += 1 + first.len_utf8() + 1;
                    tokens.push(RustLexToken::Ident("<char>".to_string()));
                    continue;
                }
                if first == '_' || first.is_alphabetic() {
                    let mut len = 1 + first.len_utf8();
                    for lc in after[first.len_utf8()..].chars() {
                        if lc == '_' || lc.is_alphanumeric() {
                            len += lc.len_utf8();
                        } else {
                            break;
                        }
                    }
                    tokens.push(RustLexToken::Ident("<lifetime>".to_string()));
                    i += len;
                    continue;
                }
            }
            tokens.push(RustLexToken::Punct('\''));
            i += 1;
            continue;
        }
        if let Some(after_raw_ident) = s.strip_prefix("r#") {
            if let Some(first) = after_raw_ident.chars().next() {
                if first == '_' || first.is_alphabetic() {
                    let mut ident_len = first.len_utf8();
                    for ic in after_raw_ident[first.len_utf8()..].chars() {
                        if ic == '_' || ic.is_alphanumeric() {
                            ident_len += ic.len_utf8();
                        } else {
                            break;
                        }
                    }
                    tokens.push(RustLexToken::Ident(s[..2 + ident_len].to_string()));
                    i += 2 + ident_len;
                    continue;
                }
            }
        }
        if ch == '_' || ch.is_alphabetic() {
            let mut ident_len = ch.len_utf8();
            for ic in s[ch.len_utf8()..].chars() {
                if ic == '_' || ic.is_alphanumeric() {
                    ident_len += ic.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(RustLexToken::Ident(s[..ident_len].to_string()));
            i += ident_len;
            continue;
        }
        if ch.is_ascii_digit() {
            let mut num_len = ch.len_utf8();
            for nc in s[ch.len_utf8()..].chars() {
                if nc.is_ascii_alphanumeric() || nc == '_' || nc == '.' {
                    num_len += nc.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(RustLexToken::Ident("<num>".to_string()));
            i += num_len;
            continue;
        }
        tokens.push(RustLexToken::Punct(ch));
        i += ch.len_utf8();
    }
    Ok(tokens)
}

fn matching_close_delim(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

fn strip_std_core_macro_prefix(tokens: &[RustLexToken], ident_idx: usize) -> usize {
    if ident_idx >= 3
        && tokens[ident_idx - 1] == RustLexToken::Punct(':')
        && tokens[ident_idx - 2] == RustLexToken::Punct(':')
        && matches!(
            &tokens[ident_idx - 3],
            RustLexToken::Ident(ns) if ns == "std" || ns == "core"
        )
    {
        let ns_idx = ident_idx - 3;
        if ns_idx >= 2
            && tokens[ns_idx - 1] == RustLexToken::Punct(':')
            && tokens[ns_idx - 2] == RustLexToken::Punct(':')
        {
            ns_idx - 2
        } else {
            ns_idx
        }
    } else {
        ident_idx
    }
}

fn check_tokens_out_dir_compile_only(tokens: &[RustLexToken]) -> (usize, bool) {
    let mut out_dir_count = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        // Reject raw strings mentioning OUT_DIR.
        if let RustLexToken::StrLit {
            value,
            is_raw: true,
            ..
        } = tok
        {
            if value.contains("OUT_DIR") {
                return (out_dir_count, false);
            }
        }
        // Reject any `env!` / `option_env!` whose first argument is not a plain unescaped string literal
        // (prevents `env!("OUT\x5fDIR")` or `env!(concat!("OUT", "_DIR"))` from hiding `OUT_DIR`).
        if let RustLexToken::Ident(name) = tok {
            if (name == "env" || name == "option_env")
                && tokens.get(idx + 1) == Some(&RustLexToken::Punct('!'))
            {
                let Some(RustLexToken::Punct(open)) = tokens.get(idx + 2) else {
                    return (out_dir_count, false);
                };
                if matching_close_delim(*open).is_none() {
                    return (out_dir_count, false);
                }
                match tokens.get(idx + 3) {
                    Some(RustLexToken::StrLit {
                        has_escape: false,
                        is_raw: false,
                        ..
                    }) => {}
                    _ => return (out_dir_count, false),
                }
            }
        }
        let RustLexToken::StrLit {
            value,
            has_escape,
            is_raw,
        } = tok
        else {
            continue;
        };
        if value != "OUT_DIR" {
            continue;
        }
        out_dir_count += 1;
        if *has_escape || *is_raw || idx < 3 {
            return (out_dir_count, false);
        }

        // Must be preceded by `<env> ! <open3>`
        let RustLexToken::Punct(open3) = tokens[idx - 1] else {
            return (out_dir_count, false);
        };
        let Some(close3) = matching_close_delim(open3) else {
            return (out_dir_count, false);
        };
        if tokens[idx - 2] != RustLexToken::Punct('!')
            || tokens[idx - 3] != RustLexToken::Ident("env".to_string())
        {
            return (out_dir_count, false);
        }
        let env_start = strip_std_core_macro_prefix(tokens, idx - 3);
        if env_start < 3 {
            return (out_dir_count, false);
        }

        // Must be preceded by `<concat> ! <open2>`
        let RustLexToken::Punct(open2) = tokens[env_start - 1] else {
            return (out_dir_count, false);
        };
        let Some(close2) = matching_close_delim(open2) else {
            return (out_dir_count, false);
        };
        if tokens[env_start - 2] != RustLexToken::Punct('!')
            || tokens[env_start - 3] != RustLexToken::Ident("concat".to_string())
        {
            return (out_dir_count, false);
        }
        let concat_start = strip_std_core_macro_prefix(tokens, env_start - 3);
        if concat_start < 3 {
            return (out_dir_count, false);
        }

        // Must be preceded by `<include | include_str | include_bytes> ! <open1>`
        let RustLexToken::Punct(open1) = tokens[concat_start - 1] else {
            return (out_dir_count, false);
        };
        let Some(close1) = matching_close_delim(open1) else {
            return (out_dir_count, false);
        };
        if tokens[concat_start - 2] != RustLexToken::Punct('!') {
            return (out_dir_count, false);
        }
        let RustLexToken::Ident(ref inc_name) = tokens[concat_start - 3] else {
            return (out_dir_count, false);
        };
        if !matches!(
            inc_name.as_str(),
            "include" | "include_str" | "include_bytes"
        ) {
            return (out_dir_count, false);
        }

        // Walk forward past optional custom error message inside `env!("OUT_DIR", "msg")` to `close3`.
        let mut cur = idx + 1;
        if tokens.get(cur) == Some(&RustLexToken::Punct(',')) {
            cur += 1;
            if let Some(RustLexToken::StrLit { value: msg, .. }) = tokens.get(cur) {
                if msg == "OUT_DIR" {
                    return (out_dir_count, false);
                }
                cur += 1;
            }
            if tokens.get(cur) == Some(&RustLexToken::Punct(',')) {
                cur += 1;
            }
        }
        if tokens.get(cur) != Some(&RustLexToken::Punct(close3)) {
            return (out_dir_count, false);
        }
        cur += 1;

        // Walk remaining arguments of `concat!(env!("OUT_DIR"), "/...")` up to `close2`.
        let mut saw_suffix_str = false;
        while cur < tokens.len() && tokens[cur] != RustLexToken::Punct(close2) {
            if tokens[cur] != RustLexToken::Punct(',') {
                return (out_dir_count, false);
            }
            cur += 1;
            if tokens.get(cur) == Some(&RustLexToken::Punct(close2)) {
                break;
            }
            match tokens.get(cur) {
                Some(RustLexToken::StrLit { value: suffix, .. }) if suffix != "OUT_DIR" => {
                    saw_suffix_str = true;
                    cur += 1;
                }
                _ => return (out_dir_count, false),
            }
        }
        if !saw_suffix_str || tokens.get(cur) != Some(&RustLexToken::Punct(close2)) {
            return (out_dir_count, false);
        }
        cur += 1;

        // Optional trailing comma inside `include*!(concat!(...),)` before `close1`.
        if tokens.get(cur) == Some(&RustLexToken::Punct(',')) {
            cur += 1;
        }
        if tokens.get(cur) != Some(&RustLexToken::Punct(close1)) {
            return (out_dir_count, false);
        }
    }
    (out_dir_count, true)
}

fn is_out_dir_compile_time_include_only(
    input_rs: &Path,
    dep_files: &[String],
    cwd: &Path,
    deps: &[RecordedDepFile],
) -> bool {
    if !deps
        .iter()
        .any(|d| matches!(d.scope, DepPathScope::CargoBuildOutRel(_)))
    {
        return false;
    }

    let mut rs_paths: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let push_rs = |p: PathBuf, seen: &mut BTreeSet<PathBuf>, rs_paths: &mut Vec<PathBuf>| {
        if p.extension().and_then(|s| s.to_str()) != Some("rs") {
            return;
        }
        let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(canon.clone()) {
            rs_paths.push(canon);
        }
    };

    push_rs(input_rs.to_path_buf(), &mut seen, &mut rs_paths);
    for raw in dep_files {
        let p = PathBuf::from(raw);
        let abs = if p.is_absolute() { p } else { cwd.join(p) };
        push_rs(abs, &mut seen, &mut rs_paths);
    }

    let mut total_out_dir_literals = 0usize;
    for rs_path in rs_paths {
        let Ok(src) = fs::read_to_string(&rs_path) else {
            return false;
        };
        let Ok(tokens) = lex_rust_simple_tokens(&src) else {
            return false;
        };
        let (count, ok) = check_tokens_out_dir_compile_only(&tokens);
        if !ok {
            return false;
        }
        total_out_dir_literals += count;
    }

    total_out_dir_literals >= 1
}

fn skip_std_core_macro_prefix_forward(tokens: &[RustLexToken], start: usize) -> usize {
    let mut cur = start;
    if tokens.get(cur) == Some(&RustLexToken::Punct(':'))
        && tokens.get(cur + 1) == Some(&RustLexToken::Punct(':'))
    {
        cur += 2;
    }
    if matches!(
        tokens.get(cur),
        Some(RustLexToken::Ident(ns)) if ns == "std" || ns == "core"
    ) && tokens.get(cur + 1) == Some(&RustLexToken::Punct(':'))
        && tokens.get(cur + 2) == Some(&RustLexToken::Punct(':'))
    {
        cur += 3;
    } else {
        return start;
    }
    cur
}

fn check_tokens_manifest_dir_safe(tokens: &[RustLexToken]) -> bool {
    let mut saw_out_dir_include = false;
    for (idx, tok) in tokens.iter().enumerate() {
        if let RustLexToken::StrLit { value, .. } = tok {
            if value.contains("CARGO_MANIFEST_DIR") {
                return false;
            }
        }
        if let RustLexToken::Ident(name) = tok {
            if (name == "env" || name == "option_env")
                && tokens.get(idx + 1) == Some(&RustLexToken::Punct('!'))
            {
                let Some(RustLexToken::Punct(open)) = tokens.get(idx + 2) else {
                    return false;
                };
                if matching_close_delim(*open).is_none() {
                    return false;
                }
                match tokens.get(idx + 3) {
                    Some(RustLexToken::StrLit {
                        value,
                        has_escape: false,
                        is_raw: false,
                    }) if !value.contains("CARGO_MANIFEST_DIR") => {}
                    _ => return false,
                }
            }
            if matches!(name.as_str(), "include" | "include_str" | "include_bytes")
                && tokens.get(idx + 1) == Some(&RustLexToken::Punct('!'))
            {
                // Only `include*!(concat!(env!("OUT_DIR"), "/..."))` is permitted when
                // normalizing `# env-dep:CARGO_MANIFEST_DIR` to the cross-worktree sentinel.
                let Some(RustLexToken::Punct(open1)) = tokens.get(idx + 2) else {
                    return false;
                };
                if matching_close_delim(*open1).is_none() {
                    return false;
                }
                let concat_idx = skip_std_core_macro_prefix_forward(tokens, idx + 3);
                if tokens.get(concat_idx) != Some(&RustLexToken::Ident("concat".to_string()))
                    || tokens.get(concat_idx + 1) != Some(&RustLexToken::Punct('!'))
                {
                    return false;
                }
                let Some(RustLexToken::Punct(open2)) = tokens.get(concat_idx + 2) else {
                    return false;
                };
                if matching_close_delim(*open2).is_none() {
                    return false;
                }
                let env_idx = skip_std_core_macro_prefix_forward(tokens, concat_idx + 3);
                if tokens.get(env_idx) != Some(&RustLexToken::Ident("env".to_string()))
                    || tokens.get(env_idx + 1) != Some(&RustLexToken::Punct('!'))
                {
                    return false;
                }
                let Some(RustLexToken::Punct(open3)) = tokens.get(env_idx + 2) else {
                    return false;
                };
                if matching_close_delim(*open3).is_none() {
                    return false;
                }
                match tokens.get(env_idx + 3) {
                    Some(RustLexToken::StrLit {
                        value,
                        has_escape: false,
                        is_raw: false,
                    }) if value == "OUT_DIR" => {
                        saw_out_dir_include = true;
                    }
                    _ => return false,
                }
            }
        }
    }
    if saw_out_dir_include {
        let (cnt, ok) = check_tokens_out_dir_compile_only(tokens);
        if !ok || cnt == 0 {
            return false;
        }
    }
    true
}

fn is_crate_manifest_dir_safe(input_rs: &Path, dep_files: &[String], cwd: &Path) -> bool {
    let mut rs_paths: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let push_rs = |p: PathBuf, seen: &mut BTreeSet<PathBuf>, rs_paths: &mut Vec<PathBuf>| {
        if p.extension().and_then(|s| s.to_str()) != Some("rs") {
            return;
        }
        let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(canon.clone()) {
            rs_paths.push(canon);
        }
    };

    push_rs(input_rs.to_path_buf(), &mut seen, &mut rs_paths);
    for raw in dep_files {
        let p = PathBuf::from(raw);
        let abs = if p.is_absolute() { p } else { cwd.join(p) };
        push_rs(abs, &mut seen, &mut rs_paths);
    }
    if rs_paths.is_empty() {
        return false;
    }
    for rs_path in rs_paths {
        let Ok(src) = fs::read_to_string(&rs_path) else {
            return false;
        };
        let Ok(tokens) = lex_rust_simple_tokens(&src) else {
            return false;
        };
        if !check_tokens_manifest_dir_safe(&tokens) {
            return false;
        }
    }
    true
}

const MAX_STAGE1_SOURCE_SCAN_FILES: usize = 512;
const MAX_STAGE1_SOURCE_SCAN_BYTES: u64 = 16 * 1024 * 1024;

/// Bounded pre-compile lexical check for Stage 1 before `.d` dep-info exists.
/// Scans `input_rs` plus `.rs` files in its module tree (`input_rs.parent()` when
/// inside `cargo_manifest_dir`) so crates whose `lib.rs` or submodule `src/sub.rs`
/// references `CARGO_MANIFEST_DIR` or non-`OUT_DIR` `include*!` keep a per-worktree
/// Stage-1 key instead of colliding and causing cross-worktree Stage-2 thrash.
fn is_stage1_manifest_dir_safe(input_rs: &Path, cargo_manifest_dir: Option<&str>) -> bool {
    let mut rs_paths: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut total_bytes = 0u64;

    let input_canon = fs::canonicalize(input_rs).unwrap_or_else(|_| input_rs.to_path_buf());
    if input_canon.extension().and_then(|s| s.to_str()) != Some("rs") {
        return false;
    }
    seen.insert(input_canon.clone());
    rs_paths.push(input_canon.clone());

    if let (Some(mdir_raw), Some(parent_dir)) = (cargo_manifest_dir, input_canon.parent()) {
        let mdir_canon = fs::canonicalize(mdir_raw).unwrap_or_else(|_| PathBuf::from(mdir_raw));
        if parent_dir.starts_with(&mdir_canon) {
            let mut stack = vec![parent_dir.to_path_buf()];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = fs::read_dir(&dir) else {
                    return false;
                };
                for entry in entries {
                    let Ok(entry) = entry else {
                        return false;
                    };
                    let Ok(ft) = entry.file_type() else {
                        return false;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    let p = entry.path();
                    if ft.is_dir() {
                        let name = entry.file_name();
                        if matches!(
                            name.to_str(),
                            Some("target" | ".git" | "node_modules" | ".devcouncil" | ".devmap")
                        ) {
                            continue;
                        }
                        stack.push(p);
                    } else if ft.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rs") {
                        let canon = fs::canonicalize(&p).unwrap_or(p);
                        if seen.insert(canon.clone()) {
                            if rs_paths.len() >= MAX_STAGE1_SOURCE_SCAN_FILES {
                                return false;
                            }
                            rs_paths.push(canon);
                        }
                    }
                }
            }
        }
    }

    for rs_path in rs_paths {
        let Ok(meta) = fs::metadata(&rs_path) else {
            return false;
        };
        total_bytes = total_bytes.saturating_add(meta.len());
        if total_bytes > MAX_STAGE1_SOURCE_SCAN_BYTES {
            return false;
        }
        let Ok(src) = fs::read_to_string(&rs_path) else {
            return false;
        };
        let Ok(tokens) = lex_rust_simple_tokens(&src) else {
            return false;
        };
        if !check_tokens_manifest_dir_safe(&tokens) {
            return false;
        }
    }
    true
}

fn dep_info_proc_macros_all_pure(dep_files: &[String]) -> bool {
    for raw in dep_files {
        let p = Path::new(raw);
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !is_proc_macro_dylib_ext(ext) {
            continue;
        }
        let Some(stem) = extract_crate_stem_from_artifact(p) else {
            return false;
        };
        if !is_allowed_pure_proc_macro(&stem, p) {
            return false;
        }
    }
    true
}

fn classify_dep_scope(
    raw_dep: &str,
    cwd: &Path,
    out_dir: &Path,
    cargo_out_dir: Option<&Path>,
    worktree_root: Option<&Path>,
) -> Option<(PathBuf, DepPathScope)> {
    let dep_path = {
        let p = PathBuf::from(raw_dep);
        if p.is_absolute() {
            p
        } else {
            cwd.join(p)
        }
    };
    let canon = fs::canonicalize(&dep_path).unwrap_or(dep_path);
    let canon_out = fs::canonicalize(out_dir).unwrap_or_else(|_| out_dir.to_path_buf());
    if canon.starts_with(&canon_out) {
        return None;
    }
    if let Some(build_out) = cargo_out_dir {
        let canon_build_out =
            fs::canonicalize(build_out).unwrap_or_else(|_| build_out.to_path_buf());
        if let Ok(rel) = canon.strip_prefix(&canon_build_out) {
            return Some((
                canon.clone(),
                DepPathScope::CargoBuildOutRel(rel.to_string_lossy().into_owned()),
            ));
        }
    }
    if let Some(wt) = worktree_root {
        if let Ok(rel) = canon.strip_prefix(wt) {
            return Some((
                canon.clone(),
                DepPathScope::WorktreeRel(rel.to_string_lossy().into_owned()),
            ));
        }
    }
    Some((
        canon.clone(),
        DepPathScope::ExternalAbs(canon.to_string_lossy().into_owned()),
    ))
}

fn resolve_dep_scope(
    scope: &DepPathScope,
    cargo_out_dir: Option<&Path>,
    worktree_root: Option<&Path>,
) -> Option<PathBuf> {
    match scope {
        DepPathScope::CargoBuildOutRel(rel) => Some(cargo_out_dir?.join(rel)),
        DepPathScope::WorktreeRel(rel) => Some(worktree_root?.join(rel)),
        DepPathScope::ExternalAbs(abs) => Some(PathBuf::from(abs)),
    }
}

fn verify_stage2_manifest(
    manifest: &DirectManifest,
    cargo_out_dir: Option<&Path>,
    worktree_root_canon: Option<&Path>,
    worktree_root_raw: Option<&Path>,
    cargo_manifest_dir: Option<&str>,
) -> bool {
    let sentinel_prefix = format!("{COMPILE_ONLY_MANIFEST_DIR_SENTINEL}/");
    for (k, expected) in &manifest.env_deps {
        if k == "OUT_DIR" && expected.as_deref() == Some(COMPILE_ONLY_OUT_DIR_SENTINEL) {
            if cargo_out_dir.is_none() {
                return false;
            }
            continue;
        }
        if k == "CARGO_MANIFEST_DIR" {
            if let Some(exp) = expected.as_deref() {
                if exp == COMPILE_ONLY_MANIFEST_DIR_SENTINEL || exp.starts_with(&sentinel_prefix) {
                    let Some(actual_mdir) = cargo_manifest_dir else {
                        return false;
                    };
                    let norm_actual = normalize_manifest_dir_for_stage1(
                        actual_mdir,
                        worktree_root_canon,
                        worktree_root_raw,
                    );
                    if norm_actual != exp {
                        return false;
                    }
                    continue;
                }
            }
            if cargo_manifest_dir != expected.as_deref() {
                return false;
            }
            continue;
        }
        let actual = std::env::var(k).ok();
        if &actual != expected {
            return false;
        }
    }
    for dep in &manifest.deps {
        let Some(path) = resolve_dep_scope(&dep.scope, cargo_out_dir, worktree_root_canon) else {
            return false;
        };
        let Ok((actual_hash, _)) = hash_file_blake3(&path) else {
            return false;
        };
        if actual_hash != dep.blake3 {
            return false;
        }
    }
    true
}

/// True when `c` could continue a path component, so a match followed by it is a
/// longer name (`lane-10`), not the prefix `lane-1`.
fn continues_path_component(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Replaces `from` with `to` where `from` ends at a path boundary: end of text or a
/// character that cannot continue a component.
fn replace_path_prefix(input: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(from) {
        let after = &rest[at + from.len()..];
        out.push_str(&rest[..at]);
        if after.chars().next().is_some_and(continues_path_component) {
            out.push_str(from);
        } else {
            out.push_str(to);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn rewrite_path_prefixes_in_str(input: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = input.to_string();
    for (from, to) in replacements {
        if !from.is_empty() && from != to && out.contains(from) {
            out = replace_path_prefix(&out, from, to);
        }
    }
    out
}

fn rewrite_json_strings(value: &mut Value, replacements: &[(&str, &str)]) {
    match value {
        Value::String(s) => {
            *s = rewrite_path_prefixes_in_str(s, replacements);
        }
        Value::Array(arr) => {
            for item in arr {
                rewrite_json_strings(item, replacements);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                rewrite_json_strings(val, replacements);
            }
        }
        _ => {}
    }
}

fn rewrite_stderr_for_worktree(raw_stderr: &[u8], replacements: &[(&str, &str)]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(raw_stderr) else {
        return raw_stderr.to_vec();
    };
    let mut out = Vec::with_capacity(raw_stderr.len() + 64);
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            if let Ok(mut json_val) = serde_json::from_str::<Value>(trimmed) {
                rewrite_json_strings(&mut json_val, replacements);
                if let Ok(serialized) = serde_json::to_string(&json_val) {
                    out.extend_from_slice(serialized.as_bytes());
                    if line.ends_with("\r\n") {
                        out.extend_from_slice(b"\r\n");
                    } else if line.ends_with('\n') {
                        out.push(b'\n');
                    }
                    continue;
                }
            }
        }
        let rewritten = rewrite_path_prefixes_in_str(line, replacements);
        out.extend_from_slice(rewritten.as_bytes());
    }
    out
}

/// A verified copy of a blob, staged next to its destination and not yet renamed in.
struct StagedBlob {
    tmp: PathBuf,
    dst: PathBuf,
    is_cow: bool,
}

/// Clones `blob_path` to a temp file beside `dst` and checks the CLONE (not the blob
/// in place, which another process could swap between a check and the copy) against
/// the digest and size the manifest claims. A mismatch removes the temp file and is an
/// error: a corrupt or planted blob is a miss, never an artifact.
fn stage_verified_blob(
    blob_path: &Path,
    dst_path: &Path,
    expected_digest: &str,
    expected_size: u64,
) -> Result<StagedBlob, String> {
    let tmp = unique_temp_path(dst_path);
    let res = reflink_copy_file(blob_path, &tmp).map_err(|e| e.into_message())?;
    let verdict = hash_file_blake3(&tmp).and_then(|(digest, len)| {
        if digest == expected_digest && len == expected_size {
            Ok(())
        } else {
            Err(format!(
                "blob {expected_digest} failed verification (content hashes to {digest}, {len} bytes; manifest says {expected_size})"
            ))
        }
    });
    if let Err(e) = verdict {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(StagedBlob {
        tmp,
        dst: dst_path.to_path_buf(),
        is_cow: res.is_cow,
    })
}

fn store_blob_from(src_path: &Path, cache_dir: &Path) -> Result<(String, u64, bool), String> {
    let (digest, size) = hash_file_blake3(src_path)?;
    let blob_path = blob_path_for(cache_dir, &digest)?;
    if blob_path.is_file() {
        // Keep deduplicated blobs fresh past the safety grace window when a new manifest references them.
        refresh_mtime_if_stale(&blob_path, SystemTime::now(), ENTRY_SAFETY_GRACE_AGE);
        return Ok((digest, size, false));
    }
    if let Some(parent) = blob_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = unique_temp_path(&blob_path);
    reflink_copy_file(src_path, &tmp).map_err(|e| e.into_message())?;
    match fs::rename(&tmp, &blob_path) {
        Ok(()) => Ok((digest, size, true)),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            if blob_path.is_file() {
                Ok((digest, size, false))
            } else {
                Err(format!("cannot store blob {}: {e}", blob_path.display()))
            }
        }
    }
}

type NamedOutputFile = (String, PathBuf);
type CollectedOutputs = (Option<NamedOutputFile>, Vec<NamedOutputFile>);

fn collect_emitted_artifacts(
    out_dir: &Path,
    crate_name: &str,
    extra_filename: &str,
    stderr_bytes: &[u8],
) -> Result<CollectedOutputs, String> {
    let expected_dep = format!("{crate_name}{extra_filename}.d");
    let prefix_plain = format!("{crate_name}{extra_filename}.");
    let prefix_lib = format!("lib{crate_name}{extra_filename}.");
    let canon_out_dir = fs::canonicalize(out_dir).ok();

    let mut dep_file: Option<NamedOutputFile> = None;
    let mut by_name: BTreeMap<String, PathBuf> = BTreeMap::new();

    // First inspect JSON `$message_type == "artifact"` notifications emitted by rustc on stderr.
    if let Ok(stderr_text) = std::str::from_utf8(stderr_bytes) {
        for line in stderr_text.lines() {
            if !line.starts_with('{') {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(line) {
                if val.get("$message_type").and_then(Value::as_str) == Some("artifact") {
                    if let Some(art_str) = val.get("artifact").and_then(Value::as_str) {
                        let p = PathBuf::from(art_str);
                        let parent_matches = p.parent() == Some(out_dir)
                            || canon_out_dir.as_deref().is_some_and(|co| {
                                p.parent() == Some(co)
                                    || p.parent()
                                        .and_then(|pp| fs::canonicalize(pp).ok())
                                        .as_deref()
                                        == Some(co)
                            });
                        if parent_matches && p.is_file() {
                            if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                                if fname == expected_dep {
                                    dep_file = Some((fname.to_string(), p));
                                } else {
                                    by_name.insert(fname.to_string(), p);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Also scan `out_dir` for `<crate><extra>.*` / `lib<crate><extra>.*` in case `--json=artifacts` wasn't requested.
    for entry in fs::read_dir(out_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        if fname == expected_dep && path.is_file() {
            dep_file = Some((fname.to_string(), path));
            continue;
        }
        if (fname.starts_with(&prefix_plain) || fname.starts_with(&prefix_lib))
            && !fname.ends_with(".d")
        {
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            if meta.is_dir() {
                // e.g. macOS `.dSYM` bundle directory — skip caching this invocation cleanly.
                return Err("directory artifact bundle present".to_string());
            }
            if meta.is_file() {
                by_name.entry(fname.to_string()).or_insert(path);
            }
        }
    }

    Ok((dep_file, by_name.into_iter().collect()))
}

/// Returns `(raw_worktree_root, canonical_worktree_root)` so symlinked worktrees
/// (and macOS `/var/folders` vs `/private/var/folders` aliases) match cleanly in both
/// Stage 1 normalization and `.d` / stderr path rewriting.
fn detect_worktree_roots(cwd: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    if let Some(raw) =
        waylode_lib::env_compat::var_compat(ENV_WORKTREE_ROOT, LEGACY_ENV_WORKTREE_ROOT)
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            let abs = if p.is_absolute() { p } else { cwd.join(p) };
            let canon = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
            return (Some(abs), Some(canon));
        }
    }
    let Some(out) = capture_command(
        "git",
        &["rev-parse", "--show-toplevel"],
        Some(cwd),
        Duration::from_secs(3),
        &[],
    )
    .ok() else {
        return (None, None);
    };
    if !out.success {
        return (None, None);
    }
    let top = out.stdout_text();
    let trimmed = top.trim();
    if trimmed.is_empty() {
        (None, None)
    } else {
        let p = PathBuf::from(trimmed);
        let abs = if p.is_absolute() { p } else { cwd.join(p) };
        let canon = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
        (Some(abs), Some(canon))
    }
}

fn passthrough_rustc(rustc: &Path, args: &[String]) -> i32 {
    match Command::new(rustc).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            let _ = writeln!(
                std::io::stderr(),
                "waylode-rustc: failed to execute {}: {e}",
                rustc.display()
            );
            1
        }
    }
}

/// Entrypoint logic for `waylode-rustc <rustc> [args...]`.
pub fn run_rustc_wrapper(wrapper_args: &[String]) -> i32 {
    let Some((rustc_str, rustc_args)) = wrapper_args.split_first() else {
        let _ = writeln!(
            std::io::stderr(),
            "usage: waylode-rustc <path-to-rustc> [rustc-args...]"
        );
        return 2;
    };
    let rustc = Path::new(rustc_str);
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(_) => return passthrough_rustc(rustc, rustc_args),
    };
    let Ok(cache_dir) = resolve_build_cache_dir(&cwd) else {
        return passthrough_rustc(rustc, rustc_args);
    };

    let inv = match classify_rustc_args(rustc_args, &cwd) {
        Classification::Probe => {
            update_counters(&cache_dir, |c| c.probes += 1);
            return passthrough_rustc(rustc, rustc_args);
        }
        Classification::Passthrough => {
            update_counters(&cache_dir, |c| c.passthroughs += 1);
            return passthrough_rustc(rustc, rustc_args);
        }
        Classification::Cacheable(c) => *c,
    };

    let (worktree_root_raw, worktree_root_canon) = detect_worktree_roots(&cwd);
    let cargo_out_dir = std::env::var("OUT_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let cargo_manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let compiler_vv = match compiler_identity_digest(&cache_dir, rustc) {
        Ok(v) => v,
        Err(_) => {
            update_counters(&cache_dir, |c| c.passthroughs += 1);
            return passthrough_rustc(rustc, rustc_args);
        }
    };

    let direct_key = match compute_stage1_direct_key(
        &compiler_vv,
        &inv,
        worktree_root_canon.as_deref(),
        worktree_root_raw.as_deref(),
        cargo_manifest_dir.as_deref(),
    ) {
        Ok(k) => k,
        Err(_) => {
            update_counters(&cache_dir, |c| c.passthroughs += 1);
            return passthrough_rustc(rustc, rustc_args);
        }
    };

    let manifest_path = manifest_path_for(&cache_dir, &direct_key);
    let mut stage2_invalidated = false;
    // An entry that exists but cannot be used is a counted failure, not a plain miss.
    let mut restore_failure: Option<String> = None;

    {
        // Hold a shared cache lock across manifest lookup, verification, and blob restore
        // so a concurrent pruner cannot evict referenced blobs mid-restore.
        let _cache_lock = acquire_cache_shared_lock(&cache_dir);
        match read_direct_manifest(&manifest_path) {
            Ok(Some(manifest)) => {
                if verify_stage2_manifest(
                    &manifest,
                    cargo_out_dir.as_deref(),
                    worktree_root_canon.as_deref(),
                    worktree_root_raw.as_deref(),
                    cargo_manifest_dir.as_deref(),
                ) {
                    match try_restore_cached_outputs(
                        &cache_dir,
                        &manifest_path,
                        &manifest,
                        &inv.out_dir,
                        cargo_out_dir.as_deref(),
                        worktree_root_canon.as_deref(),
                        worktree_root_raw.as_deref(),
                    ) {
                        Ok(()) => return 0,
                        Err(e) => restore_failure = Some(e),
                    }
                } else {
                    stage2_invalidated = true;
                }
            }
            Ok(None) => {}
            Err(e) => {
                restore_failure = Some(format!(
                    "unreadable manifest {}: {e}",
                    manifest_path.display()
                ));
            }
        }
    }
    if let Some(e) = &restore_failure {
        note(&format!("cache entry unusable, rebuilding: {e}"));
    }

    // Cache miss: execute real `rustc` while capturing stdout/stderr so we can both
    // replay output verbatim and persist stderr diagnostics/artifact lines on success.
    let compile_started = SystemTime::now();
    let output = match Command::new(rustc).args(rustc_args).output() {
        Ok(o) => o,
        Err(e) => {
            let _ = writeln!(
                std::io::stderr(),
                "waylode-rustc: failed to execute {}: {e}",
                rustc.display()
            );
            return 1;
        }
    };

    let _ = std::io::stdout().write_all(&output.stdout);
    let _ = std::io::stderr().write_all(&output.stderr);

    let code = output.status.code().unwrap_or(1);
    if code != 0 {
        update_counters(&cache_dir, |c| {
            c.misses += 1;
            if stage2_invalidated {
                c.stage2_invalidations += 1;
            }
            if restore_failure.is_some() {
                c.restore_failures += 1;
            }
        });
        return code;
    }

    // A compile that succeeded is never failed because the cache could not keep it;
    // the failure is counted and named instead.
    let stored = match recheck_key_unchanged(
        &compiler_vv,
        &inv,
        worktree_root_canon.as_deref(),
        worktree_root_raw.as_deref(),
        cargo_manifest_dir.as_deref(),
        &direct_key,
    ) {
        Ok(()) => store_successful_compile(
            &cache_dir,
            &manifest_path,
            &inv,
            &cwd,
            cargo_out_dir.as_deref(),
            worktree_root_canon.as_deref(),
            worktree_root_raw.as_deref(),
            cargo_manifest_dir.as_deref(),
            &output.stderr,
            compile_started,
        ),
        Err(e) => Err(e),
    };
    let store_failed = stored.is_err();
    let new_blob_bytes = match stored {
        Ok(bytes) => bytes,
        Err(e) => {
            note(&format!("outputs not cached: {e}"));
            0
        }
    };

    let max_cache_bytes = resolve_max_cache_bytes(None);
    let prune_interval = prune_check_interval_bytes(max_cache_bytes);
    let mut should_spawn_prune = false;

    update_counters(&cache_dir, |c| {
        c.misses += 1;
        c.bytes_stored += new_blob_bytes;
        if new_blob_bytes > 0 {
            c.bytes_stored_since_prune_check = c
                .bytes_stored_since_prune_check
                .saturating_add(new_blob_bytes);
            if c.bytes_stored_since_prune_check >= prune_interval {
                c.bytes_stored_since_prune_check = 0;
                should_spawn_prune = true;
            }
        }
        if stage2_invalidated {
            c.stage2_invalidations += 1;
        }
        if store_failed {
            c.store_failures += 1;
        }
        if restore_failure.is_some() {
            c.restore_failures += 1;
        }
    });

    if should_spawn_prune {
        spawn_background_prune(&cache_dir, None);
    }

    0
}

/// One diagnostic line from the wrapper. Printed only for a cache problem, so a
/// healthy build stays silent.
fn note(msg: &str) {
    let _ = writeln!(std::io::stderr(), "waylode-rustc: {msg}");
}

/// The stage-1 key covers the entry file, every `--extern` artifact, native libraries
/// and the environment. If any of them changed while rustc ran, the outputs belong to
/// neither the old key nor the new one and must not be stored under the old one.
fn recheck_key_unchanged(
    compiler_vv: &str,
    inv: &CacheableInvocation,
    worktree_root_canon: Option<&Path>,
    worktree_root_raw: Option<&Path>,
    cargo_manifest_dir: Option<&str>,
    key_before: &str,
) -> Result<(), String> {
    let after = compute_stage1_direct_key(
        compiler_vv,
        inv,
        worktree_root_canon,
        worktree_root_raw,
        cargo_manifest_dir,
    )
    .map_err(|e| format!("cannot re-hash inputs after the compile: {e}"))?;
    if after == key_before {
        Ok(())
    } else {
        Err("an input changed while rustc was running".to_string())
    }
}

fn try_restore_cached_outputs(
    cache_dir: &Path,
    manifest_path: &Path,
    manifest: &DirectManifest,
    current_out_dir: &Path,
    current_cargo_out_dir: Option<&Path>,
    current_worktree_root_canon: Option<&Path>,
    current_worktree_root_raw: Option<&Path>,
) -> Result<(), String> {
    let _cache_lock = acquire_cache_shared_lock(cache_dir);
    validate_manifest_names(manifest)?;
    if manifest.artifacts.is_empty() {
        return Err("empty artifact list".to_string());
    }
    fs::create_dir_all(current_out_dir).map_err(|e| e.to_string())?;

    // Stage and verify every blob before any output file is replaced, so a bad blob
    // never leaves a half-restored output directory.
    let mut staged: Vec<StagedBlob> = Vec::with_capacity(manifest.artifacts.len());
    let mut bytes_restored = 0u64;
    let discard = |staged: &[StagedBlob]| {
        for st in staged {
            let _ = fs::remove_file(&st.tmp);
        }
    };
    for art in &manifest.artifacts {
        let bp = blob_path_for(cache_dir, &art.blob_blake3)?;
        if !bp.is_file() {
            discard(&staged);
            return Err(format!("missing blob {}", art.blob_blake3));
        }
        let dst = current_out_dir.join(&art.file_name);
        match stage_verified_blob(&bp, &dst, &art.blob_blake3, art.size_bytes) {
            Ok(st) => staged.push(st),
            Err(e) => {
                discard(&staged);
                return Err(e);
            }
        }
        bytes_restored += art.size_bytes;
    }

    let mut all_cow = true;
    for (idx, st) in staged.iter().enumerate() {
        if let Err(e) = fs::rename(&st.tmp, &st.dst) {
            discard(&staged[idx..]);
            return Err(format!(
                "cannot rename staged artifact into {}: {e}",
                st.dst.display()
            ));
        }
        all_cow &= st.is_cow;
    }

    let cur_out_str = current_out_dir.to_string_lossy().into_owned();
    let cur_cargo_out_str = current_cargo_out_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cur_wt_preferred = current_worktree_root_raw
        .or(current_worktree_root_canon)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut raw_pairs: Vec<(&str, &str)> = Vec::with_capacity(6);
    raw_pairs.push((manifest.recorded_out_dir.as_str(), cur_out_str.as_str()));
    if let Some(ref rec_out_canon) = manifest.recorded_out_dir_canon {
        raw_pairs.push((rec_out_canon.as_str(), cur_out_str.as_str()));
    }
    if !cur_cargo_out_str.is_empty() {
        if let Some(ref rec_cargo_out) = manifest.recorded_cargo_out_dir {
            raw_pairs.push((rec_cargo_out.as_str(), cur_cargo_out_str.as_str()));
        }
        if let Some(ref rec_cargo_out_canon) = manifest.recorded_cargo_out_dir_canon {
            raw_pairs.push((rec_cargo_out_canon.as_str(), cur_cargo_out_str.as_str()));
        }
    }
    if !cur_wt_preferred.is_empty() {
        if let Some(ref rec_wt) = manifest.recorded_worktree_root {
            raw_pairs.push((rec_wt.as_str(), cur_wt_preferred.as_str()));
        }
        if let Some(ref rec_wt_raw) = manifest.recorded_worktree_root_raw {
            raw_pairs.push((rec_wt_raw.as_str(), cur_wt_preferred.as_str()));
        }
    }
    // Sort longest `from` prefix first so child `out_dir` / `OUT_DIR` paths are always
    // rewritten before parent `worktree_root` prefixes regardless of symlink length.
    raw_pairs.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    let mut replacements: Vec<(&str, &str)> = Vec::with_capacity(raw_pairs.len());
    for (from, to) in raw_pairs {
        if !from.is_empty() && !replacements.iter().any(|(seen, _)| *seen == from) {
            replacements.push((from, to));
        }
    }

    let rewritten_dep = rewrite_path_prefixes_in_str(&manifest.dep_info_text, &replacements);
    let dep_dst = current_out_dir.join(&manifest.dep_file_name);
    write_atomic(&dep_dst, rewritten_dep.as_bytes()).map_err(|e| e.to_string())?;

    let rewritten_stderr = rewrite_stderr_for_worktree(&manifest.stderr_bytes, &replacements);
    let _ = std::io::stderr().write_all(&rewritten_stderr);

    let now = SystemTime::now();
    refresh_mtime_if_stale(manifest_path, now, HIT_MTIME_REFRESH_INTERVAL);
    for art in &manifest.artifacts {
        if let Ok(bp) = blob_path_for(cache_dir, &art.blob_blake3) {
            refresh_mtime_if_stale(&bp, now, HIT_MTIME_REFRESH_INTERVAL);
        }
    }

    update_counters(cache_dir, |c| {
        c.hits += 1;
        if all_cow {
            c.zero_copy_hits += 1;
        }
        c.bytes_saved += bytes_restored;
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn store_successful_compile(
    cache_dir: &Path,
    manifest_path: &Path,
    inv: &CacheableInvocation,
    cwd: &Path,
    cargo_out_dir: Option<&Path>,
    worktree_root_canon: Option<&Path>,
    worktree_root_raw: Option<&Path>,
    cargo_manifest_dir: Option<&str>,
    stderr_bytes: &[u8],
    compile_started: SystemTime,
) -> Result<u64, String> {
    if stderr_bytes.len() > MAX_STORED_STDERR_BYTES {
        return Err(format!(
            "stderr is {} bytes (cap {MAX_STORED_STDERR_BYTES}); the manifest would exceed the {MAX_JSON_STATE_BYTES} byte read cap",
            stderr_bytes.len()
        ));
    }
    let (Some((dep_file_name, dep_path)), emitted) = collect_emitted_artifacts(
        &inv.out_dir,
        &inv.crate_name,
        &inv.extra_filename,
        stderr_bytes,
    )?
    else {
        return Err("missing .d dep-info output".to_string());
    };
    if emitted.is_empty() {
        return Err("no cacheable artifacts emitted".to_string());
    }

    let dep_info_text = fs::read_to_string(&dep_path).map_err(|e| e.to_string())?;
    let mut parsed = parse_dep_info(&dep_info_text);

    // The dependency list only exists once rustc has written it, so it cannot be
    // hashed beforehand. A dependency modified at or after the compile started may
    // have been read by rustc before the edit, so its post-compile hash would be
    // recorded against outputs built from different content: refuse. The set is then
    // hashed a second time after the blobs are stored, to catch an edit in between.
    let mut deps = Vec::with_capacity(parsed.files.len());
    let mut dep_paths = Vec::with_capacity(parsed.files.len());
    for raw_dep in &parsed.files {
        if let Some((resolved_path, scope)) = classify_dep_scope(
            raw_dep,
            cwd,
            &inv.out_dir,
            cargo_out_dir,
            worktree_root_canon,
        ) {
            let mtime = fs::metadata(&resolved_path)
                .and_then(|m| m.modified())
                .map_err(|e| format!("cannot stat dependency {}: {e}", resolved_path.display()))?;
            if mtime >= compile_started {
                return Err(format!(
                    "dependency {} was modified while rustc was running",
                    resolved_path.display()
                ));
            }
            let (digest, _) = hash_file_blake3(&resolved_path)?;
            deps.push(RecordedDepFile {
                scope,
                blake3: digest,
            });
            dep_paths.push(resolved_path);
        }
    }

    if cargo_out_dir.is_some()
        && matches!(parsed.env_deps.get("OUT_DIR"), Some(Some(_)))
        && is_out_dir_compile_time_include_only(&inv.input_rs, &parsed.files, cwd, &deps)
    {
        parsed.env_deps.insert(
            "OUT_DIR".to_string(),
            Some(COMPILE_ONLY_OUT_DIR_SENTINEL.to_string()),
        );
    }

    let pure_proc_macros =
        has_only_pure_ast_proc_macros(inv) && dep_info_proc_macros_all_pure(&parsed.files);
    if let Some(mdir) = cargo_manifest_dir {
        if !pure_proc_macros {
            // Impure or unknown proc-macros may read `CARGO_MANIFEST_DIR` without emitting
            // `# env-dep:CARGO_MANIFEST_DIR` in `.d`; pin the raw directory in Stage 2 too.
            parsed
                .env_deps
                .insert("CARGO_MANIFEST_DIR".to_string(), Some(mdir.to_string()));
        } else if matches!(parsed.env_deps.get("CARGO_MANIFEST_DIR"), Some(Some(_)))
            && is_crate_manifest_dir_safe(&inv.input_rs, &parsed.files, cwd)
        {
            let norm_mdir =
                normalize_manifest_dir_for_stage1(mdir, worktree_root_canon, worktree_root_raw);
            parsed
                .env_deps
                .insert("CARGO_MANIFEST_DIR".to_string(), Some(norm_mdir));
        }
    }

    let _cache_lock = acquire_cache_shared_lock(cache_dir);

    let mut recorded_artifacts = Vec::with_capacity(emitted.len());
    let mut new_blob_bytes = 0u64;
    for (file_name, path) in emitted {
        let (blob_blake3, size_bytes, newly_stored) = store_blob_from(&path, cache_dir)?;
        if newly_stored {
            new_blob_bytes += size_bytes;
        }
        recorded_artifacts.push(RecordedArtifact {
            file_name,
            blob_blake3,
            size_bytes,
        });
    }

    for (dep, path) in deps.iter().zip(&dep_paths) {
        let (again, _) = hash_file_blake3(path)?;
        if again != dep.blake3 {
            return Err(format!(
                "dependency {} changed while its outputs were being stored",
                path.display()
            ));
        }
    }

    let recorded_out_dir_canon = fs::canonicalize(&inv.out_dir)
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let recorded_cargo_out_dir_canon = cargo_out_dir
        .and_then(|p| fs::canonicalize(p).ok())
        .map(|p| p.to_string_lossy().into_owned());

    let manifest = DirectManifest {
        schema_version: 1,
        crate_name: inv.crate_name.clone(),
        recorded_out_dir: inv.out_dir.to_string_lossy().into_owned(),
        recorded_out_dir_canon,
        recorded_worktree_root: worktree_root_canon.map(|p| p.to_string_lossy().into_owned()),
        recorded_worktree_root_raw: worktree_root_raw.map(|p| p.to_string_lossy().into_owned()),
        recorded_cargo_out_dir: cargo_out_dir.map(|p| p.to_string_lossy().into_owned()),
        recorded_cargo_out_dir_canon,
        dep_file_name,
        dep_info_text,
        deps,
        env_deps: parsed.env_deps,
        artifacts: recorded_artifacts,
        stderr_bytes: stderr_bytes.to_vec(),
    };

    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let encoded = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    if encoded.len() as u64 > MAX_JSON_STATE_BYTES {
        return Err(format!(
            "manifest is {} bytes, over the {MAX_JSON_STATE_BYTES} byte read cap",
            encoded.len()
        ));
    }
    write_atomic(manifest_path, &encoded).map_err(|e| e.to_string())?;

    Ok(new_blob_bytes)
}

/// Resolves the path to the sibling `waylode-worktree` binary next to `waylode-rustc`
/// (or via `WAYLODE_WORKTREE_BIN` / `GITPULSE_WORKTREE_BIN` / sibling fallback).
pub fn resolve_waylode_worktree_bin() -> Result<PathBuf, String> {
    if let Some(explicit) =
        waylode_lib::env_compat::var_compat("WAYLODE_WORKTREE_BIN", "GITPULSE_WORKTREE_BIN")
    {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Ok(p);
        }
    }
    let exe_names: &[&str] = if cfg!(windows) {
        &["waylode-worktree.exe", "gitpulse-worktree.exe"]
    } else {
        &["waylode-worktree", "gitpulse-worktree"]
    };
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(dir) = cur_exe.parent() {
            for exe_name in exe_names {
                if let Some(found) = find_uplifted_bin(dir, exe_name) {
                    return Ok(found);
                }
            }
        }
    }
    Err(format!(
        "cannot locate `{}` binary beside current executable (build `{}` or set WAYLODE_WORKTREE_BIN)",
        exe_names[0], exe_names[0]
    ))
}

/// Spawns a detached background `waylode-worktree cache-stats --prune` process so cache
/// eviction never blocks builds or compiler wrapper execution. Logs a diagnostic note on
/// failure and returns `true` when the background process was spawned.
pub fn spawn_background_prune(cache_dir: &Path, repo: Option<&Path>) -> bool {
    let bin = match resolve_waylode_worktree_bin() {
        Ok(b) => b,
        Err(e) => {
            note(&format!("background cache prune skipped: {e}"));
            return false;
        }
    };
    let mut cmd = Command::new(&bin);
    cmd.arg("cache-stats");
    if let Some(repo_path) = repo {
        cmd.arg("--repo").arg(repo_path);
    } else {
        cmd.arg("--cache-dir").arg(cache_dir);
    }
    cmd.arg("--prune")
        .arg("--json")
        .env(ENV_BUILD_CACHE_DIR, cache_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(_child) => true,
        Err(e) => {
            note(&format!(
                "failed to spawn background cache prune ({}): {e}",
                bin.display()
            ));
            false
        }
    }
}

/// Resolves the path to the sibling `waylode-rustc` binary next to `waylode-worktree`
/// (or via `WAYLODE_RUSTC_BIN` / `GITPULSE_RUSTC_BIN` / sibling fallback).
pub fn resolve_waylode_rustc_bin() -> Result<PathBuf, String> {
    if let Some(explicit) =
        waylode_lib::env_compat::var_compat("WAYLODE_RUSTC_BIN", "GITPULSE_RUSTC_BIN")
    {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Ok(p);
        }
    }
    let exe_names: &[&str] = if cfg!(windows) {
        &["waylode-rustc.exe", "gitpulse-rustc.exe"]
    } else {
        &["waylode-rustc", "gitpulse-rustc"]
    };
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(dir) = cur_exe.parent() {
            for exe_name in exe_names {
                if let Some(found) = find_uplifted_bin(dir, exe_name) {
                    return Ok(found);
                }
            }
        }
    }
    Err(format!(
        "cannot locate `{}` binary beside current executable (build `{}` or set WAYLODE_RUSTC_BIN)",
        exe_names[0], exe_names[0]
    ))
}

#[doc(hidden)]
pub use resolve_waylode_rustc_bin as resolve_gitpulse_rustc_bin;

/// Finds `exe_name` beside the executable's directory `start`, or in the profile
/// directory a cargo test or bench binary lives under. Cargo uplifts final binaries to
/// `target/<profile>/`, while a test binary sits either in `target/<profile>/deps/`
/// (cargo <= 1.99) or in `target/<profile>/build/<pkg>/<hash>/out/` (cargo >= 1.100).
///
/// The search climbs only along those two shapes (plus the one parent the function has
/// always checked). An installed binary such as `~/.cargo/bin/gitpulse-worktree` must
/// not wander up through `~` and `/` looking for something named `gitpulse-rustc`, because
/// whatever it finds is run as the compiler wrapper.
fn find_uplifted_bin(start: &Path, exe_name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<&Path> = vec![start];
    dirs.extend(start.parent());
    if start.file_name().is_some_and(|name| name == "out") {
        // `build/<pkg>/<hash>/out`: three directories up is `build`, four is the profile.
        let build = start
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|dir| dir.file_name().is_some_and(|name| name == "build"));
        dirs.extend(build.and_then(Path::parent));
    }
    dirs.into_iter()
        .map(|dir| dir.join(exe_name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dep_info_handles_spaces_continuations_phony_rules_and_env_deps() {
        let sample = "\
/tmp/wt/target/debug/deps/libdemo-abc.rmeta: /tmp/wt/src/lib.rs \\
  /tmp/wt/src/my\\ module.rs /tmp/wt/data/hello\\ world.txt

/tmp/wt/src/lib.rs:
/tmp/wt/src/my\\ module.rs:
# env-dep:DEMO_TOKEN=alpha\\nbeta
# comment ignored
";
        let parsed = parse_dep_info(sample);
        assert_eq!(
            parsed.files,
            vec![
                "/tmp/wt/src/lib.rs".to_string(),
                "/tmp/wt/src/my module.rs".to_string(),
                "/tmp/wt/data/hello world.txt".to_string(),
            ]
        );
        assert_eq!(
            parsed.env_deps.get("DEMO_TOKEN"),
            Some(&Some("alpha\nbeta".to_string()))
        );
    }

    #[test]
    fn classify_rustc_args_filters_probes_build_scripts_and_incremental() {
        let cwd = Path::new("/tmp/ws");
        assert!(matches!(
            classify_rustc_args(&["-vV".to_string()], cwd),
            Classification::Probe
        ));
        assert!(matches!(
            classify_rustc_args(
                &[
                    "--crate-name".to_string(),
                    "build_script_build".to_string(),
                    "--crate-type".to_string(),
                    "bin".to_string(),
                    "--out-dir".to_string(),
                    "/tmp/out".to_string(),
                    "build.rs".to_string(),
                ],
                cwd
            ),
            Classification::Passthrough
        ));
        assert!(matches!(
            classify_rustc_args(
                &[
                    "--crate-name".to_string(),
                    "mylib".to_string(),
                    "--crate-type".to_string(),
                    "lib".to_string(),
                    "-C".to_string(),
                    "incremental=/tmp/inc".to_string(),
                    "--out-dir".to_string(),
                    "/tmp/out".to_string(),
                    "src/lib.rs".to_string(),
                ],
                cwd
            ),
            Classification::Passthrough
        ));
        match classify_rustc_args(
            &[
                "--crate-name".to_string(),
                "mylib".to_string(),
                "--crate-type".to_string(),
                "lib".to_string(),
                "--emit=dep-info,metadata,link".to_string(),
                "-C".to_string(),
                "extra-filename=-1234".to_string(),
                "--out-dir".to_string(),
                "/tmp/out".to_string(),
                "src/lib.rs".to_string(),
            ],
            cwd,
        ) {
            Classification::Cacheable(c) => {
                assert_eq!(c.crate_name, "mylib");
                assert_eq!(c.extra_filename, "-1234");
                assert_eq!(c.out_dir, PathBuf::from("/tmp/out"));
                assert_eq!(c.input_rs, PathBuf::from("/tmp/ws/src/lib.rs"));
            }
            other => panic!("expected Cacheable, got {other:?}"),
        }
    }

    #[test]
    fn rewrite_stderr_for_worktree_updates_json_artifact_paths() {
        let stderr = br#"{"$message_type":"artifact","artifact":"/tmp/wt-a/target/debug/deps/libfoo-1.rmeta","emit":"metadata"}
"#;
        let out = rewrite_stderr_for_worktree(
            stderr,
            &[
                ("/tmp/wt-a/target/debug/deps", "/tmp/wt-b/target/debug/deps"),
                ("/tmp/wt-a", "/tmp/wt-b"),
            ],
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("/tmp/wt-b/target/debug/deps/libfoo-1.rmeta"),
            "{text}"
        );
        assert!(!text.contains("/tmp/wt-a"), "{text}");
    }

    #[test]
    fn out_dir_lexical_whitelist_accepts_compile_time_includes_and_rejects_runtime_embedding() {
        let ok_src = r#"
            // env!("OUT_DIR") in comment is ignored
            /* nested /* env!("OUT_DIR") */ comment */
            const QUOTE: char = '"';
            include!(concat!(env!("OUT_DIR"), "/gen.rs"));
            pub const DATA: &str = include_str!(concat!(std::env!("OUT_DIR"), "/table.txt"));
            pub const BYTES: &[u8] = include_bytes!(concat!(::core::env!("OUT_DIR", "missing"), "/blob.bin",));
            pub const PKG: &str = env!("CARGO_PKG_NAME");
        "#;
        let tokens = lex_rust_simple_tokens(ok_src).expect("lex ok_src");
        assert_eq!(check_tokens_out_dir_compile_only(&tokens), (3, true));

        for bad_src in [
            r#"pub fn baked() -> &'static str { env!("OUT_DIR") }"#,
            r#"pub const PATH: &str = concat!(env!("OUT_DIR"), "/gen.rs");"#,
            r#"pub const ESC: &str = env!("OUT\x5fDIR");"#,
            r#"pub const DYN: &str = env!(concat!("OUT", "_DIR"));"#,
            r##"pub const RAW: &str = r#"OUT_DIR"#;"##,
            r#"include!(concat!(env!("OUT_DIR")));"#,
        ] {
            let toks = lex_rust_simple_tokens(bad_src).expect("lex bad_src");
            let (_, allowed) = check_tokens_out_dir_compile_only(&toks);
            assert!(!allowed, "expected fail-closed rejection for: {bad_src}");
        }
    }

    #[test]
    fn path_prefix_rewrite_respects_component_boundaries() {
        let r = [("/wt/lane-1", "/new/lane-1")];
        assert_eq!(
            rewrite_path_prefixes_in_str("/wt/lane-1/src/a.rs /wt/lane-10/src/b.rs /wt/lane-1", &r),
            "/new/lane-1/src/a.rs /wt/lane-10/src/b.rs /new/lane-1"
        );
    }

    #[test]
    fn manifest_names_must_be_single_plain_components() {
        for ok in ["libdemo-abc.rlib", "demo-abc.d", ".hidden-but-plain"] {
            assert!(is_single_path_component(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", "../x", "a/b", "/abs", "a\\b", "C:\\x", "x/", "./x", "a\0b",
        ] {
            assert!(!is_single_path_component(bad), "{bad:?}");
        }
    }

    #[test]
    fn digests_must_be_prefixed_lowercase_hex_of_the_exact_length() {
        let good = blake3_hash(b"x");
        assert!(is_valid_digest(&good), "{good}");
        assert!(blob_path_for(Path::new("/c"), &good).is_ok());
        let hex = good.trim_start_matches(DIGEST_PREFIX).to_string();
        for bad in [
            String::new(),
            hex.clone(),
            format!("{DIGEST_PREFIX}{}", &hex[1..]),
            format!("{DIGEST_PREFIX}{hex}0"),
            format!("{DIGEST_PREFIX}{}", hex.to_uppercase().replace('B', "G")),
            format!("{DIGEST_PREFIX}{}", hex.to_uppercase()),
            "../../etc/passwd".to_string(),
            format!("{DIGEST_PREFIX}../{}", &hex[3..]),
        ] {
            assert!(!is_valid_digest(&bad), "{bad:?}");
            assert!(blob_path_for(Path::new("/c"), &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn native_lib_specs_and_search_dirs_parse() {
        let cwd = Path::new("/w");
        assert_eq!(
            parse_native_lib_spec("static:+whole-archive,+verbatim=libfoo.a:renamed"),
            Some(NativeLib {
                kind: "static".into(),
                name: "libfoo.a".into(),
                verbatim: true
            })
        );
        assert_eq!(parse_native_lib_spec("z").unwrap().kind, "dylib");
        assert_eq!(parse_native_lib_spec("link-arg=-fuse-ld=lld"), None);
        assert_eq!(
            parse_native_search_dir("native=rel", cwd),
            Some(PathBuf::from("/w/rel"))
        );
        assert_eq!(
            parse_native_search_dir("/abs", cwd),
            Some(PathBuf::from("/abs"))
        );
        assert_eq!(parse_native_search_dir("dependency=/deps", cwd), None);
        assert_eq!(parse_native_search_dir("framework=/f", cwd), None);
    }

    #[test]
    fn pure_ast_proc_macros_share_stage1_and_stage2_across_worktrees_and_invalidate_on_dylib_change(
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wt_a = root.join("wt-a");
        let wt_b = root.join("wt-b");
        let host_deps = root.join("host-deps");
        fs::create_dir_all(wt_a.join("crates/demo/src")).unwrap();
        fs::create_dir_all(wt_b.join("crates/demo/src")).unwrap();
        fs::create_dir_all(&host_deps).unwrap();

        let src = "pub struct Item { pub id: u64 }\n";
        fs::write(wt_a.join("crates/demo/src/lib.rs"), src).unwrap();
        fs::write(wt_b.join("crates/demo/src/lib.rs"), src).unwrap();

        let serde_dylib = host_deps.join("libserde_derive-0123abcd.dylib");
        let clap_dylib = host_deps.join("libclap_derive-89ef0123.dylib");
        fs::write(&serde_dylib, b"serde-derive-v1-bytes").unwrap();
        fs::write(&clap_dylib, b"clap-derive-v1-bytes").unwrap();

        let mk_inv = |wt: &Path| {
            let args = vec![
                "--crate-name".to_string(),
                "demo".to_string(),
                "--crate-type".to_string(),
                "rlib".to_string(),
                "--emit=dep-info,metadata,link".to_string(),
                "--out-dir".to_string(),
                wt.join("target/debug/deps").to_string_lossy().into_owned(),
                "-L".to_string(),
                format!("dependency={}", host_deps.display()),
                "--extern".to_string(),
                format!("serde_derive={}", serde_dylib.display()),
                "--extern".to_string(),
                "clap_derive".to_string(),
                "crates/demo/src/lib.rs".to_string(),
            ];
            match classify_rustc_args(&args, wt) {
                Classification::Cacheable(c) => *c,
                other => panic!("expected Cacheable, got {other:?}"),
            }
        };

        let inv_a = mk_inv(&wt_a);
        let inv_b = mk_inv(&wt_b);
        assert!(has_only_pure_ast_proc_macros(&inv_a));
        assert!(has_only_pure_ast_proc_macros(&inv_b));

        let mdir_a = wt_a.join("crates/demo").to_string_lossy().into_owned();
        let mdir_b = wt_b.join("crates/demo").to_string_lossy().into_owned();

        let key_a = compute_stage1_direct_key(
            "rustc-test-vv",
            &inv_a,
            Some(&wt_a),
            Some(&wt_a),
            Some(&mdir_a),
        )
        .unwrap();
        let key_b = compute_stage1_direct_key(
            "rustc-test-vv",
            &inv_b,
            Some(&wt_b),
            Some(&wt_b),
            Some(&mdir_b),
        )
        .unwrap();
        assert_eq!(
            key_a, key_b,
            "pure-AST proc-macro crates must share Stage 1 key across worktrees"
        );

        // Mutating `libserde_derive` bytes MUST change Stage 1 key immediately.
        fs::write(&serde_dylib, b"serde-derive-v2-mutated-bytes").unwrap();
        let key_a_mut = compute_stage1_direct_key(
            "rustc-test-vv",
            &inv_a,
            Some(&wt_a),
            Some(&wt_a),
            Some(&mdir_a),
        )
        .unwrap();
        assert_ne!(
            key_a, key_a_mut,
            "mutated proc-macro dylib bytes must invalidate Stage 1 key"
        );

        // Stage 2 sentinel verification succeeds across sibling worktrees for the same crate path
        // and rejects mismatched crate subdirectories.
        let norm_sentinel = normalize_manifest_dir_for_stage1(&mdir_a, Some(&wt_a), Some(&wt_a));
        assert_eq!(
            norm_sentinel,
            format!("{COMPILE_ONLY_MANIFEST_DIR_SENTINEL}/crates/demo")
        );
        let mut env_deps = BTreeMap::new();
        env_deps.insert("CARGO_MANIFEST_DIR".to_string(), Some(norm_sentinel));
        let manifest = DirectManifest {
            schema_version: 1,
            crate_name: "demo".to_string(),
            recorded_out_dir: wt_a
                .join("target/debug/deps")
                .to_string_lossy()
                .into_owned(),
            recorded_out_dir_canon: None,
            recorded_worktree_root: Some(wt_a.to_string_lossy().into_owned()),
            recorded_worktree_root_raw: Some(wt_a.to_string_lossy().into_owned()),
            recorded_cargo_out_dir: None,
            recorded_cargo_out_dir_canon: None,
            dep_file_name: "demo.d".to_string(),
            dep_info_text: String::new(),
            deps: Vec::new(),
            env_deps,
            artifacts: Vec::new(),
            stderr_bytes: Vec::new(),
        };
        assert!(verify_stage2_manifest(
            &manifest,
            None,
            Some(&wt_b),
            Some(&wt_b),
            Some(&mdir_b)
        ));
        let wrong_mdir = wt_b.join("crates/other").to_string_lossy().into_owned();
        assert!(!verify_stage2_manifest(
            &manifest,
            None,
            Some(&wt_b),
            Some(&wt_b),
            Some(&wrong_mdir)
        ));
    }

    #[test]
    fn impure_or_unknown_proc_macros_isolate_stage1_and_stage2_across_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wt_a = root.join("wt-a");
        let wt_b = root.join("wt-b");
        let deps = root.join("deps");
        fs::create_dir_all(wt_a.join("src")).unwrap();
        fs::create_dir_all(wt_b.join("src")).unwrap();
        fs::create_dir_all(&deps).unwrap();
        fs::write(wt_a.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        fs::write(wt_b.join("src/lib.rs"), "pub fn f() {}\n").unwrap();

        let sqlx_dylib = deps.join("libsqlx_macros-deadbeef.dylib");
        let tauri_rlib = deps.join("libtauri-cafebabe.rlib");
        let custom_dylib = deps.join("libcustom_embed-11223344.dylib");
        fs::write(&sqlx_dylib, b"sqlx-macro").unwrap();
        fs::write(&tauri_rlib, b"tauri-facade").unwrap();
        fs::write(&custom_dylib, b"custom-macro").unwrap();

        for (label, extern_spec) in [
            (
                "sqlx_macros",
                format!("sqlx_macros={}", sqlx_dylib.display()),
            ),
            ("tauri_facade", format!("tauri={}", tauri_rlib.display())),
            (
                "unknown_dylib",
                format!("custom_embed={}", custom_dylib.display()),
            ),
        ] {
            let mk_inv = |wt: &Path| {
                let args = vec![
                    "--crate-name".to_string(),
                    "app_lib".to_string(),
                    "--crate-type".to_string(),
                    "rlib".to_string(),
                    "--emit=dep-info,link".to_string(),
                    "--out-dir".to_string(),
                    wt.join("target/debug/deps").to_string_lossy().into_owned(),
                    "--extern".to_string(),
                    extern_spec.clone(),
                    "src/lib.rs".to_string(),
                ];
                match classify_rustc_args(&args, wt) {
                    Classification::Cacheable(c) => *c,
                    other => panic!("{label}: expected Cacheable, got {other:?}"),
                }
            };
            let inv_a = mk_inv(&wt_a);
            let inv_b = mk_inv(&wt_b);
            assert!(
                !has_only_pure_ast_proc_macros(&inv_a),
                "{label}: must NOT be classified as pure-AST proc-macro"
            );

            let key_a = compute_stage1_direct_key(
                "rustc-vv",
                &inv_a,
                Some(&wt_a),
                Some(&wt_a),
                Some(wt_a.to_str().unwrap()),
            )
            .unwrap();
            let key_b = compute_stage1_direct_key(
                "rustc-vv",
                &inv_b,
                Some(&wt_b),
                Some(&wt_b),
                Some(wt_b.to_str().unwrap()),
            )
            .unwrap();
            assert_ne!(
                key_a, key_b,
                "{label}: impure/unknown proc-macro must pin raw CARGO_MANIFEST_DIR in Stage 1"
            );
        }

        assert!(!dep_info_proc_macros_all_pure(&[custom_dylib
            .to_string_lossy()
            .into_owned()]));
    }

    #[test]
    fn manifest_dir_lexical_scanner_rejects_direct_escaped_and_local_include_uses() {
        let safe_src = r#"
            // env!("CARGO_MANIFEST_DIR") inside comment is harmless
            include!(concat!(env!("OUT_DIR"), "/generated.rs"));
            pub const PKG_VER: &str = env!("CARGO_PKG_VERSION");
            pub const OPT_TAG: Option<&str> = option_env!("GIT_SHA");
        "#;
        let safe_toks = lex_rust_simple_tokens(safe_src).expect("lex safe_src");
        assert!(check_tokens_manifest_dir_safe(&safe_toks));

        for bad_src in [
            r#"pub const DIR: &str = env!("CARGO_MANIFEST_DIR");"#,
            r#"pub const DIR: Option<&str> = option_env!("CARGO_MANIFEST_DIR");"#,
            r#"pub const ESC: &str = env!("CARGO\x5fMANIFEST_DIR");"#,
            r##"pub const RAW: &str = r#"CARGO_MANIFEST_DIR"#;"##,
            r#"pub const TXT: &str = include_str!("local.txt");"#,
            r#"pub const BIN: &[u8] = std::include_bytes!("fixture.bin");"#,
        ] {
            let toks = lex_rust_simple_tokens(bad_src).expect("lex bad_src");
            assert!(
                !check_tokens_manifest_dir_safe(&toks),
                "expected lexical CARGO_MANIFEST_DIR safety rejection for: {bad_src}"
            );
        }
    }

    #[test]
    fn stage1_direct_key_isolates_crates_referencing_cargo_manifest_dir_or_local_include() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wt_a = root.join("wt-a");
        let wt_b = root.join("wt-b");
        fs::create_dir_all(wt_a.join("src")).unwrap();
        fs::create_dir_all(wt_b.join("src")).unwrap();

        for (label, src) in [
            (
                "env_manifest_dir",
                "pub const DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\n",
            ),
            (
                "local_include_str",
                "pub const FIXTURE: &str = include_str!(\"fixture.txt\");\n",
            ),
        ] {
            fs::write(wt_a.join("src/lib.rs"), src).unwrap();
            fs::write(wt_b.join("src/lib.rs"), src).unwrap();

            let mk_inv = |wt: &Path| {
                let args = vec![
                    "--crate-name".to_string(),
                    "app_lib".to_string(),
                    "--crate-type".to_string(),
                    "rlib".to_string(),
                    "--emit=dep-info,link".to_string(),
                    "--out-dir".to_string(),
                    wt.join("target/debug/deps").to_string_lossy().into_owned(),
                    "src/lib.rs".to_string(),
                ];
                match classify_rustc_args(&args, wt) {
                    Classification::Cacheable(c) => *c,
                    other => panic!("{label}: expected Cacheable, got {other:?}"),
                }
            };
            let inv_a = mk_inv(&wt_a);
            let inv_b = mk_inv(&wt_b);
            assert!(
                has_only_pure_ast_proc_macros(&inv_a),
                "{label}: crate has zero proc-macros"
            );

            let key_a = compute_stage1_direct_key(
                "rustc-vv",
                &inv_a,
                Some(&wt_a),
                Some(&wt_a),
                Some(wt_a.to_str().unwrap()),
            )
            .unwrap();
            let key_b = compute_stage1_direct_key(
                "rustc-vv",
                &inv_b,
                Some(&wt_b),
                Some(&wt_b),
                Some(wt_b.to_str().unwrap()),
            )
            .unwrap();
            assert_ne!(
                key_a, key_b,
                "{label}: crate using CARGO_MANIFEST_DIR or local include_str! must isolate Stage-1 key per worktree to prevent cross-worktree Stage-2 thrash and path leakage"
            );
        }

        // Submodule `src/sub.rs` referencing CARGO_MANIFEST_DIR while `src/lib.rs` is clean
        // must ALSO isolate Stage-1 keys per worktree!
        fs::write(wt_a.join("src/lib.rs"), "pub mod sub;\n").unwrap();
        fs::write(wt_b.join("src/lib.rs"), "pub mod sub;\n").unwrap();
        fs::write(
            wt_a.join("src/sub.rs"),
            "pub const SUB_DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\n",
        )
        .unwrap();
        fs::write(
            wt_b.join("src/sub.rs"),
            "pub const SUB_DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\n",
        )
        .unwrap();
        let mk_sub_inv = |wt: &Path| {
            let args = vec![
                "--crate-name".to_string(),
                "app_lib".to_string(),
                "--crate-type".to_string(),
                "rlib".to_string(),
                "--emit=dep-info,link".to_string(),
                "--out-dir".to_string(),
                wt.join("target/debug/deps").to_string_lossy().into_owned(),
                "src/lib.rs".to_string(),
            ];
            match classify_rustc_args(&args, wt) {
                Classification::Cacheable(c) => *c,
                other => panic!("submodule: expected Cacheable, got {other:?}"),
            }
        };
        let sub_a = mk_sub_inv(&wt_a);
        let sub_b = mk_sub_inv(&wt_b);
        let sub_key_a = compute_stage1_direct_key(
            "rustc-vv",
            &sub_a,
            Some(&wt_a),
            Some(&wt_a),
            Some(wt_a.to_str().unwrap()),
        )
        .unwrap();
        let sub_key_b = compute_stage1_direct_key(
            "rustc-vv",
            &sub_b,
            Some(&wt_b),
            Some(&wt_b),
            Some(wt_b.to_str().unwrap()),
        )
        .unwrap();
        assert_ne!(
            sub_key_a, sub_key_b,
            "submodule referencing CARGO_MANIFEST_DIR must isolate Stage-1 key per worktree"
        );
    }

    // ---- Cargo build-dir layouts -------------------------------------------------------
    //
    // `gitpulse-rustc` wraps the builds of *other* repositories, which may be built by
    // cargo <= 1.99 (`target/<p>/deps/<name>-<hash>`) or by cargo >= 1.100
    // (`target/<p>/build/<pkg>/<hash>/out/<name>-<hash>`; build-script OUT_DIR is
    // `build/<pkg>/<hash>/out` too, with its own hash). Everything below is driven by
    // rustc's arguments, never by a hard-coded directory name, and these fixtures hold
    // both shapes to the same behaviour. The real-build evidence is in
    // `tests/build_cache_integration.rs`.

    /// The two layouts for one worktree's `target/debug`, as the paths cargo hands rustc.
    struct LayoutPaths {
        /// `--out-dir` of the crate under compilation (`demo`).
        demo_out: PathBuf,
        /// `-L dependency=` directories, one per layout rule.
        dep_dirs: Vec<PathBuf>,
        /// The rlib of the `dep` crate, as `--extern dep=` names it.
        dep_rmeta: PathBuf,
        /// A build script's OUT_DIR for a package.
        script_out: PathBuf,
    }

    fn legacy_layout(wt: &Path) -> LayoutPaths {
        let deps = wt.join("target/debug/deps");
        LayoutPaths {
            demo_out: deps.clone(),
            dep_dirs: vec![deps.clone()],
            dep_rmeta: deps.join("libdep-0a1b2c3d.rmeta"),
            script_out: wt.join("target/debug/build/demo-5e6f7a8b/out"),
        }
    }

    fn cargo_1_100_layout(wt: &Path) -> LayoutPaths {
        let build = wt.join("target/debug/build");
        let dep_out = build.join("dep/0a1b2c3d/out");
        LayoutPaths {
            demo_out: build.join("demo/9c8d7e6f/out"),
            dep_dirs: vec![dep_out.clone(), build.join("other/11223344/out")],
            dep_rmeta: dep_out.join("libdep-0a1b2c3d.rmeta"),
            // The build script's run unit has its own hash, distinct from the library's.
            script_out: build.join("demo/5e6f7a8b/out"),
        }
    }

    fn materialize(layout: &LayoutPaths) {
        for dir in layout
            .dep_dirs
            .iter()
            .chain([&layout.demo_out, &layout.script_out])
        {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(&layout.dep_rmeta, b"dep-rmeta-bytes").unwrap();
    }

    #[test]
    fn rustc_args_are_cacheable_and_key_equal_across_worktrees_in_both_build_dir_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        for (label, layout_of) in [
            ("cargo<=1.99", legacy_layout as fn(&Path) -> LayoutPaths),
            ("cargo>=1.100", cargo_1_100_layout),
        ] {
            let mut keys = Vec::new();
            let mut out_dirs = Vec::new();
            for side in ["a", "b"] {
                let wt = root.join(format!("{label}-{side}"));
                fs::create_dir_all(wt.join("crates/demo/src")).unwrap();
                fs::write(wt.join("crates/demo/src/lib.rs"), "pub fn f() {}\n").unwrap();
                let layout = layout_of(&wt);
                materialize(&layout);
                let mut args = vec![
                    "--crate-name".to_string(),
                    "demo".to_string(),
                    "--crate-type".to_string(),
                    "rlib".to_string(),
                    "--emit=dep-info,metadata,link".to_string(),
                    "--out-dir".to_string(),
                    layout.demo_out.to_string_lossy().into_owned(),
                ];
                for dir in &layout.dep_dirs {
                    args.push("-L".to_string());
                    args.push(format!("dependency={}", dir.display()));
                }
                args.push("--extern".to_string());
                args.push(format!("dep={}", layout.dep_rmeta.display()));
                args.push("crates/demo/src/lib.rs".to_string());
                let inv = match classify_rustc_args(&args, &wt) {
                    Classification::Cacheable(c) => *c,
                    other => panic!("{label}: expected Cacheable, got {other:?}"),
                };
                assert_eq!(inv.out_dir, layout.demo_out, "{label}");
                assert_eq!(inv.dep_search_dirs, layout.dep_dirs, "{label}");
                assert_eq!(
                    inv.extern_files,
                    vec![("dep".to_string(), layout.dep_rmeta.clone())],
                    "{label}"
                );
                let mdir = wt.join("crates/demo").to_string_lossy().into_owned();
                keys.push(
                    compute_stage1_direct_key("rustc-vv", &inv, Some(&wt), Some(&wt), Some(&mdir))
                        .unwrap(),
                );
                out_dirs.push(inv.out_dir);
            }
            assert_eq!(
                keys[0], keys[1],
                "{label}: sibling worktrees must share a Stage 1 key whatever the layout"
            );
            assert_ne!(
                out_dirs[0], out_dirs[1],
                "{label}: out dirs are per worktree"
            );
        }
    }

    #[test]
    fn bare_externs_resolve_through_every_dependency_dir_in_both_build_dir_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();

        // cargo <= 1.99: one flat `deps/` holds every crate.
        let deps = root.join("legacy/target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        fs::write(deps.join("libserde-aa11.rlib"), b"r").unwrap();
        fs::write(deps.join("libserde_derive-bb22.dylib"), b"d").unwrap();
        let legacy = resolve_bare_extern_candidates("serde", std::slice::from_ref(&deps));
        assert_eq!(legacy, vec![deps.join("libserde-aa11.rlib")]);

        // cargo >= 1.100: one `-L dependency=` directory per unit, none of them `deps/`.
        let build = root.join("new/target/debug/build");
        let serde_out = build.join("serde/aa11/out");
        let derive_out = build.join("serde_derive/bb22/out");
        fs::create_dir_all(&serde_out).unwrap();
        fs::create_dir_all(&derive_out).unwrap();
        fs::write(serde_out.join("libserde-aa11.rlib"), b"r").unwrap();
        fs::write(serde_out.join("libserde-aa11.rmeta"), b"m").unwrap();
        fs::write(derive_out.join("libserde_derive-bb22.dylib"), b"d").unwrap();
        let dirs = vec![serde_out.clone(), derive_out.clone()];
        assert_eq!(
            resolve_bare_extern_candidates("serde", &dirs),
            vec![
                serde_out.join("libserde-aa11.rlib"),
                serde_out.join("libserde-aa11.rmeta")
            ]
        );
        assert_eq!(
            resolve_bare_extern_candidates("serde_derive", &dirs),
            vec![derive_out.join("libserde_derive-bb22.dylib")]
        );
    }

    #[test]
    fn dep_scope_separates_build_script_out_dir_from_own_out_dir_in_both_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        for (label, layout_of) in [
            ("cargo<=1.99", legacy_layout as fn(&Path) -> LayoutPaths),
            ("cargo>=1.100", cargo_1_100_layout),
        ] {
            let wt = root.join(label);
            fs::create_dir_all(wt.join("src")).unwrap();
            let layout = layout_of(&wt);
            materialize(&layout);
            fs::write(layout.script_out.join("gen.rs"), "pub const X: u32 = 1;").unwrap();
            fs::write(layout.demo_out.join("demo-9c8d7e6f.d"), "x").unwrap();
            fs::write(wt.join("src/lib.rs"), "").unwrap();

            let classify = |dep: &Path| {
                classify_dep_scope(
                    dep.to_str().unwrap(),
                    &wt,
                    &layout.demo_out,
                    Some(&layout.script_out),
                    Some(&wt),
                )
                .map(|(_, scope)| scope)
            };
            // The build script's generated file is OUT_DIR-relative, not worktree-relative,
            // even though both live under `target/`.
            assert_eq!(
                classify(&layout.script_out.join("gen.rs")),
                Some(DepPathScope::CargoBuildOutRel("gen.rs".to_string())),
                "{label}"
            );
            // Files in the unit's own `--out-dir` are outputs, never dependencies.
            assert_eq!(
                classify(&layout.demo_out.join("demo-9c8d7e6f.d")),
                None,
                "{label}"
            );
            assert_eq!(
                classify(&wt.join("src/lib.rs")),
                Some(DepPathScope::WorktreeRel("src/lib.rs".to_string())),
                "{label}"
            );
        }
    }

    #[test]
    fn dep_info_and_artifact_stderr_rewrite_for_both_layouts() {
        // cargo >= 1.100: the unit hash in the directory can differ between worktrees, and
        // every path under it (dep-info targets, JSON artifact notices) must follow.
        let sample = "\
/tmp/wt-a/target/debug/build/demo/9c8d7e6f/out/libdemo-1.rmeta: /tmp/wt-a/src/lib.rs
/tmp/wt-a/src/lib.rs:
";
        let parsed = parse_dep_info(sample);
        assert_eq!(parsed.files, vec!["/tmp/wt-a/src/lib.rs".to_string()]);

        let pairs = [
            (
                "/tmp/wt-a/target/debug/build/demo/9c8d7e6f/out",
                "/tmp/wt-b/target/debug/build/demo/0f1e2d3c/out",
            ),
            ("/tmp/wt-a", "/tmp/wt-b"),
        ];
        let rewritten = rewrite_path_prefixes_in_str(sample, &pairs);
        assert!(
            rewritten.contains("/tmp/wt-b/target/debug/build/demo/0f1e2d3c/out/libdemo-1.rmeta:"),
            "{rewritten}"
        );
        assert!(!rewritten.contains("wt-a"), "{rewritten}");

        let stderr = br#"{"$message_type":"artifact","artifact":"/tmp/wt-a/target/debug/build/demo/9c8d7e6f/out/libdemo-1.rmeta","emit":"metadata"}
"#;
        let text = String::from_utf8(rewrite_stderr_for_worktree(stderr, &pairs)).unwrap();
        assert!(
            text.contains("/tmp/wt-b/target/debug/build/demo/0f1e2d3c/out/libdemo-1.rmeta"),
            "{text}"
        );
        assert!(!text.contains("wt-a"), "{text}");
    }

    #[test]
    fn collect_emitted_artifacts_reads_a_cargo_1_100_unit_out_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let out = fs::canonicalize(tmp.path())
            .unwrap()
            .join("target/debug/build/demo/9c8d7e6f/out");
        fs::create_dir_all(&out).unwrap();
        for name in [
            "demo-9c8d7e6f.d",
            "libdemo-9c8d7e6f.rlib",
            "libdemo-9c8d7e6f.rmeta",
        ] {
            fs::write(out.join(name), b"x").unwrap();
        }
        let (dep, artifacts) = collect_emitted_artifacts(&out, "demo", "-9c8d7e6f", b"").unwrap();
        assert_eq!(
            dep.map(|(name, _)| name),
            Some("demo-9c8d7e6f.d".to_string())
        );
        let names: Vec<_> = artifacts.into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["libdemo-9c8d7e6f.rlib", "libdemo-9c8d7e6f.rmeta"]);
    }

    #[test]
    fn the_rustc_wrapper_is_found_from_test_binaries_in_both_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let debug = fs::canonicalize(tmp.path()).unwrap().join("target/debug");
        let legacy_dir = debug.join("deps");
        let new_dir = debug.join("build/demo/9c8d7e6f/out");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();

        assert_eq!(find_uplifted_bin(&new_dir, "waylode-rustc"), None);
        let bin = debug.join("waylode-rustc");
        fs::write(&bin, b"bin").unwrap();
        // `deps/<test-bin>` (<= 1.99), `build/<pkg>/<hash>/out/<test-bin>` (>= 1.100), and
        // the uplifted directory itself all resolve to the same binary.
        assert_eq!(
            find_uplifted_bin(&legacy_dir, "waylode-rustc"),
            Some(bin.clone())
        );
        assert_eq!(
            find_uplifted_bin(&new_dir, "waylode-rustc"),
            Some(bin.clone())
        );
        assert_eq!(
            find_uplifted_bin(&debug, "waylode-rustc"),
            Some(bin.clone())
        );
        // The climb follows only those two shapes: a directory deeper than the 1.100
        // layout does not wander up to an unrelated `target/`...
        let too_deep = new_dir.join("nested");
        fs::create_dir_all(&too_deep).unwrap();
        assert_eq!(find_uplifted_bin(&too_deep, "waylode-rustc"), None);
        // ...and an installed binary (`<home>/.cargo/bin`) never finds a
        // `waylode-rustc` sitting further up, in `<home>`.
        let home = fs::canonicalize(tmp.path()).unwrap().join("home");
        let installed = home.join(".cargo/bin");
        fs::create_dir_all(&installed).unwrap();
        fs::write(home.join("waylode-rustc"), b"stray").unwrap();
        assert_eq!(find_uplifted_bin(&installed, "waylode-rustc"), None);
        // A directory merely named `out`, not under `build/<pkg>/<hash>/`, is no layout.
        let stray_out = home.join("a/b/out");
        fs::create_dir_all(&stray_out).unwrap();
        fs::write(home.join("waylode-rustc"), b"stray").unwrap();
        assert_eq!(find_uplifted_bin(&stray_out, "waylode-rustc"), None);
    }

    fn set_file_age(path: &Path, age: Duration) {
        let target_time = SystemTime::now().checked_sub(age).unwrap_or(UNIX_EPOCH);
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(target_time).unwrap();
    }

    fn write_test_blob_and_manifest(
        cache_dir: &Path,
        key_seed: &str,
        blob_bytes: &[u8],
        age: Duration,
    ) -> (PathBuf, PathBuf, String, DirectManifest) {
        let digest = blake3_hash(blob_bytes);
        let blob_path = blob_path_for(cache_dir, &digest).unwrap();
        fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
        fs::write(&blob_path, blob_bytes).unwrap();
        set_file_age(&blob_path, age);

        let key = blake3_hash(key_seed.as_bytes());
        let manifest_path = manifest_path_for(cache_dir, &key);
        fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        let manifest = DirectManifest {
            schema_version: 1,
            crate_name: format!("crate_{key_seed}"),
            recorded_out_dir: "/tmp/out".to_string(),
            recorded_out_dir_canon: None,
            recorded_worktree_root: None,
            recorded_worktree_root_raw: None,
            recorded_cargo_out_dir: None,
            recorded_cargo_out_dir_canon: None,
            dep_file_name: format!("crate_{key_seed}.d"),
            dep_info_text: format!("/tmp/out/libcrate_{key_seed}.rlib: /tmp/src/lib.rs\n"),
            deps: Vec::new(),
            env_deps: BTreeMap::new(),
            artifacts: vec![RecordedArtifact {
                file_name: format!("libcrate_{key_seed}.rlib"),
                blob_blake3: digest.clone(),
                size_bytes: blob_bytes.len() as u64,
            }],
            stderr_bytes: Vec::new(),
        };
        let encoded = serde_json::to_vec(&manifest).unwrap();
        fs::write(&manifest_path, &encoded).unwrap();
        set_file_age(&manifest_path, age);
        (blob_path, manifest_path, digest, manifest)
    }

    #[test]
    fn prune_enforces_high_and_low_watermarks_across_blobs_manifests_and_temps() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path();
        let old = Duration::from_secs(3600);

        // Create 4 blobs of 1000 bytes each with staggered ages (oldest first: e1 < e2 < e3 < e4).
        let (b1, m1, _, _) = write_test_blob_and_manifest(
            cache_dir,
            "e1",
            &vec![b'1'; 1000],
            old + Duration::from_secs(300),
        );
        let (b2, m2, _, _) = write_test_blob_and_manifest(
            cache_dir,
            "e2",
            &vec![b'2'; 1000],
            old + Duration::from_secs(200),
        );
        let (b3, m3, _, _) = write_test_blob_and_manifest(
            cache_dir,
            "e3",
            &vec![b'3'; 1000],
            old + Duration::from_secs(100),
        );
        let (b4, m4, _, _) = write_test_blob_and_manifest(cache_dir, "e4", &vec![b'4'; 1000], old);

        let before = inspect_or_prune_cache(cache_dir, false, None).unwrap();
        assert_eq!(before.blob_count, 4);
        assert_eq!(before.manifest_count, 4);
        assert_eq!(before.total_blob_bytes, 4000);
        assert!(before.total_manifest_bytes > 0);
        assert_eq!(
            before.total_cache_bytes,
            before.total_blob_bytes + before.total_manifest_bytes + before.total_temp_bytes
        );

        // At or below 100% high watermark: no eviction happens.
        let at_cap =
            inspect_or_prune_cache(cache_dir, true, Some(before.total_cache_bytes)).unwrap();
        assert_eq!(at_cap.pruned_blobs, 0);
        assert_eq!(at_cap.pruned_manifests, 0);
        assert!(b1.is_file() && m1.is_file());

        // Above 100% high watermark: evict down to <= 80% low watermark, oldest entries first.
        let cap = before.total_cache_bytes - 1;
        let low = low_watermark_bytes(cap);
        let pruned = inspect_or_prune_cache(cache_dir, true, Some(cap)).unwrap();
        assert!(!pruned.prune_skipped_locked);
        assert!(
            pruned.total_cache_bytes <= low,
            "expected total_cache_bytes ({}) <= 80% low watermark ({low})",
            pruned.total_cache_bytes
        );
        assert!(pruned.pruned_blobs >= 1);
        assert!(pruned.pruned_manifests >= 1);
        // Oldest entry (e1) must be evicted while newest (e4) survives.
        assert!(!b1.exists() && !m1.exists());
        assert!(b4.is_file() && m4.is_file());
        // Silence unused warnings if e2/e3 were kept or evicted depending on manifest size.
        let _ = (b2, m2, b3, m3);
    }

    #[test]
    fn prune_sweeps_stale_temp_files_and_preserves_fresh_staging_and_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path();

        // Fresh blob/manifest within 60s grace window must NOT be evicted even under 1-byte cap.
        let (fresh_blob, fresh_manifest, _, _) =
            write_test_blob_and_manifest(cache_dir, "fresh", b"fresh-data", Duration::from_secs(5));

        // Stale and fresh `.gp-tmp-*` files in both `blobs/` and `direct/`.
        let stale_blob_tmp = unique_temp_path(&fresh_blob);
        fs::write(&stale_blob_tmp, b"stale-blob-tmp").unwrap();
        set_file_age(&stale_blob_tmp, Duration::from_secs(15 * 60));

        let fresh_blob_tmp = unique_temp_path(&fresh_blob);
        fs::write(&fresh_blob_tmp, b"fresh-blob-tmp").unwrap();

        let stale_manifest_tmp = unique_temp_path(&fresh_manifest);
        fs::write(&stale_manifest_tmp, b"stale-manifest-tmp").unwrap();
        set_file_age(&stale_manifest_tmp, Duration::from_secs(15 * 60));

        let fresh_manifest_tmp = unique_temp_path(&fresh_manifest);
        fs::write(&fresh_manifest_tmp, b"fresh-manifest-tmp").unwrap();

        let before = inspect_or_prune_cache(cache_dir, false, None).unwrap();
        assert_eq!(before.temp_file_count, 4);
        assert!(before.total_temp_bytes > 0);

        let after = inspect_or_prune_cache(cache_dir, true, Some(1)).unwrap();
        assert_eq!(after.pruned_temp_files, 2);
        assert_eq!(after.temp_file_count, 2);
        assert!(!stale_blob_tmp.exists());
        assert!(!stale_manifest_tmp.exists());
        assert!(fresh_blob_tmp.is_file());
        assert!(fresh_manifest_tmp.is_file());
        // Fresh blob and manifest (< 60s) must survive the 1-byte cap.
        assert_eq!(after.pruned_blobs, 0);
        assert_eq!(after.pruned_manifests, 0);
        assert!(fresh_blob.is_file());
        assert!(fresh_manifest.is_file());
    }

    #[test]
    fn prune_removes_corrupt_orphaned_and_excess_manifests() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path();
        let old = Duration::from_secs(3600);

        // Corrupt manifest (>60s old).
        let corrupt_path = manifest_path_for(cache_dir, &blake3_hash(b"corrupt"));
        fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
        fs::write(&corrupt_path, b"{ not valid json").unwrap();
        set_file_age(&corrupt_path, old);

        // Orphaned manifest referencing a missing blob (>60s old).
        let (orphan_blob, orphan_manifest, _, _) =
            write_test_blob_and_manifest(cache_dir, "orphan", b"gone", old);
        fs::remove_file(&orphan_blob).unwrap();

        // Two valid manifests with tiny blobs so manifests alone exceed a small cap.
        let (_b_old, m_old, _, _) =
            write_test_blob_and_manifest(cache_dir, "m_old", b"a", old + Duration::from_secs(120));
        let (_b_new, m_new, _, _) = write_test_blob_and_manifest(cache_dir, "m_new", b"b", old);

        // Cap of 100 bytes is smaller than a single manifest (~350 bytes).
        let report = inspect_or_prune_cache(cache_dir, true, Some(100)).unwrap();
        assert!(!corrupt_path.exists());
        assert!(!orphan_manifest.exists());
        assert!(!m_old.exists());
        assert!(!m_new.exists());
        assert_eq!(report.manifest_count, 0);
        assert!(report.total_cache_bytes <= 80);
    }

    #[test]
    fn hit_refreshes_stale_blob_and_manifest_mtimes_so_hot_entries_survive_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let out_dir = tmp.path().join("out");

        // Entry A is older (3 hours) than Entry B (2 hours).
        let (blob_a, manifest_a_path, _, manifest_a) = write_test_blob_and_manifest(
            &cache_dir,
            "hot_a",
            &vec![b'a'; 2000],
            Duration::from_secs(3 * 3600),
        );
        let (blob_b, manifest_b_path, _, _) = write_test_blob_and_manifest(
            &cache_dir,
            "cold_b",
            &vec![b'b'; 2000],
            Duration::from_secs(2 * 3600),
        );

        let mtime_before = fs::metadata(&blob_a).unwrap().modified().unwrap();

        // Restore Entry A (cache hit): because it is > 1 hour old, its blob and manifest mtimes refresh.
        try_restore_cached_outputs(
            &cache_dir,
            &manifest_a_path,
            &manifest_a,
            &out_dir,
            None,
            None,
            None,
        )
        .unwrap();

        let blob_a_mtime_after = fs::metadata(&blob_a).unwrap().modified().unwrap();
        let manifest_a_mtime_after = fs::metadata(&manifest_a_path).unwrap().modified().unwrap();
        assert!(
            blob_a_mtime_after > mtime_before + Duration::from_secs(3600),
            "expected hit to refresh stale blob mtime"
        );
        assert!(
            manifest_a_mtime_after > mtime_before + Duration::from_secs(3600),
            "expected hit to refresh stale manifest mtime"
        );

        // Backdate A slightly past the 60s grace window (2 minutes) while B stays 2 hours old,
        // and prune to a cap that fits only one entry: cold B must be evicted and hot A must survive.
        set_file_age(&blob_a, Duration::from_secs(120));
        set_file_age(&manifest_a_path, Duration::from_secs(120));
        let cap = 3500; // Fits A (~2350 bytes) under 80% low watermark (2800 bytes), not A+B (~4700 bytes).
        let report = inspect_or_prune_cache(&cache_dir, true, Some(cap)).unwrap();
        assert!(report.total_cache_bytes <= low_watermark_bytes(cap));
        assert!(
            blob_a.is_file() && manifest_a_path.is_file(),
            "hot entry A must survive"
        );
        assert!(
            !blob_b.exists() && !manifest_b_path.exists(),
            "cold entry B must be evicted"
        );
    }

    #[test]
    fn prune_skips_immediately_when_shared_lock_is_held() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path();
        let (blob, manifest, _, _) = write_test_blob_and_manifest(
            cache_dir,
            "locked",
            &vec![b'x'; 2000],
            Duration::from_secs(3600),
        );

        let _shared = acquire_cache_shared_lock(cache_dir).expect("shared lock");
        let report = inspect_or_prune_cache(cache_dir, true, Some(1)).unwrap();
        assert!(report.prune_skipped_locked);
        assert_eq!(report.pruned_blobs, 0);
        assert_eq!(report.pruned_manifests, 0);
        assert!(blob.is_file());
        assert!(manifest.is_file());
    }

    #[test]
    fn prune_never_touches_sibling_git_common_dir_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let git_common = tmp.path();
        let objects_file = git_common.join("objects/ab/cdef");
        let refs_file = git_common.join("refs/heads/main");
        let worktrees_file = git_common.join("worktrees/lane1/HEAD");
        let lanes_file = git_common.join("gitpulse/lanes/lane1.json");
        for f in [&objects_file, &refs_file, &worktrees_file, &lanes_file] {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, b"precious-git-state").unwrap();
            set_file_age(f, Duration::from_secs(7200));
        }

        let cache_dir = git_common.join("gitpulse/build-cache");
        let (blob, manifest, _, _) = write_test_blob_and_manifest(
            &cache_dir,
            "evictme",
            &vec![b'z'; 1000],
            Duration::from_secs(7200),
        );

        let report = inspect_or_prune_cache(&cache_dir, true, Some(1)).unwrap();
        assert_eq!(report.pruned_blobs, 1);
        assert_eq!(report.pruned_manifests, 1);
        assert!(!blob.exists() && !manifest.exists());

        for f in [&objects_file, &refs_file, &worktrees_file, &lanes_file] {
            assert_eq!(
                fs::read(f).unwrap(),
                b"precious-git-state",
                "sibling file {} must never be modified or deleted by pruning",
                f.display()
            );
        }
    }

    #[test]
    fn concurrent_restores_stores_and_prunes_have_zero_failures() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = Arc::new(tmp.path().join("cache"));
        let work_root = Arc::new(tmp.path().join("work"));
        fs::create_dir_all(&*work_root).unwrap();

        // Seed a valid entry that restore workers will repeatedly restore.
        let (seed_blob, seed_manifest_path, _, seed_manifest) = write_test_blob_and_manifest(
            &cache_dir,
            "concurrent_seed",
            &vec![b's'; 4096],
            Duration::from_secs(5),
        );
        assert!(seed_blob.is_file());

        // Also seed some old entries (>60s) so the pruner has real eviction work to perform.
        for i in 0..8 {
            write_test_blob_and_manifest(
                &cache_dir,
                &format!("old_evict_{i}"),
                &vec![i as u8; 2048],
                Duration::from_secs(3600 + i * 10),
            );
        }

        let stop = Arc::new(AtomicBool::new(false));
        let restore_errors = Arc::new(AtomicUsize::new(0));
        let store_errors = Arc::new(AtomicUsize::new(0));

        // Spawn 2 parallel restore workers.
        let mut handles = Vec::new();
        for worker_id in 0..2 {
            let cache_dir = Arc::clone(&cache_dir);
            let work_root = Arc::clone(&work_root);
            let manifest_path = seed_manifest_path.clone();
            let manifest = seed_manifest.clone();
            let stop = Arc::clone(&stop);
            let restore_errors = Arc::clone(&restore_errors);
            handles.push(std::thread::spawn(move || {
                let mut iter = 0usize;
                while !stop.load(Ordering::Relaxed) && iter < 40 {
                    let out_dir = work_root.join(format!("restore_{worker_id}_{iter}"));
                    if try_restore_cached_outputs(
                        &cache_dir,
                        &manifest_path,
                        &manifest,
                        &out_dir,
                        None,
                        None,
                        None,
                    )
                    .is_err()
                    {
                        restore_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    iter += 1;
                }
            }));
        }

        // Spawn 2 parallel store workers calling `store_successful_compile`.
        for worker_id in 0..2 {
            let cache_dir = Arc::clone(&cache_dir);
            let work_root = Arc::clone(&work_root);
            let stop = Arc::clone(&stop);
            let store_errors = Arc::clone(&store_errors);
            handles.push(std::thread::spawn(move || {
                let mut iter = 0usize;
                while !stop.load(Ordering::Relaxed) && iter < 25 {
                    let crate_dir = work_root.join(format!("store_{worker_id}_{iter}"));
                    let out_dir = crate_dir.join("out");
                    fs::create_dir_all(&out_dir).unwrap();
                    let src_rs = crate_dir.join("lib.rs");
                    fs::write(&src_rs, format!("pub fn v() -> usize {{ {iter} }}\n")).unwrap();
                    set_file_age(&src_rs, Duration::from_secs(10));
                    let cname = format!("w{worker_id}_i{iter}");
                    let rlib = out_dir.join(format!("lib{cname}.rlib"));
                    fs::write(&rlib, vec![(iter & 0xff) as u8; 1024]).unwrap();
                    let dep_path = out_dir.join(format!("{cname}.d"));
                    fs::write(
                        &dep_path,
                        format!("{}: {}\n", rlib.display(), src_rs.display()),
                    )
                    .unwrap();

                    let inv = CacheableInvocation {
                        crate_name: cname.clone(),
                        extra_filename: String::new(),
                        out_dir: out_dir.clone(),
                        input_rs: src_rs,
                        normalized_flags: Vec::new(),
                        extern_files: Vec::new(),
                        bare_externs: Vec::new(),
                        native_libs: Vec::new(),
                        native_search_dirs: Vec::new(),
                        dep_search_dirs: Vec::new(),
                    };
                    let key = blake3_hash(cname.as_bytes());
                    let mpath = manifest_path_for(&cache_dir, &key);
                    let compile_started = SystemTime::now();
                    if store_successful_compile(
                        &cache_dir,
                        &mpath,
                        &inv,
                        &crate_dir,
                        None,
                        None,
                        None,
                        None,
                        &[],
                        compile_started,
                    )
                    .is_err()
                    {
                        store_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    iter += 1;
                }
            }));
        }

        // Spawn a pruner thread running repeated non-blocking prunes.
        let pruner_cache = Arc::clone(&cache_dir);
        let pruner_stop = Arc::clone(&stop);
        let pruner = std::thread::spawn(move || {
            for _ in 0..40 {
                let res = inspect_or_prune_cache(&pruner_cache, true, Some(4096));
                assert!(
                    res.is_ok(),
                    "prune must never error under concurrency: {res:?}"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            pruner_stop.store(true, Ordering::Relaxed);
        });

        pruner.join().unwrap();
        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(
            restore_errors.load(Ordering::Relaxed),
            0,
            "expected zero restore failures under concurrent pruning"
        );
        assert_eq!(
            store_errors.load(Ordering::Relaxed),
            0,
            "expected zero store failures under concurrent pruning"
        );
        let final_report = inspect_or_prune_cache(&cache_dir, false, None).unwrap();
        assert_eq!(final_report.counters.restore_failures, 0);
        assert_eq!(final_report.counters.store_failures, 0);
    }
}
