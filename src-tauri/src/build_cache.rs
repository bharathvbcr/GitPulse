// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Zero-copy content-addressed compiler cache for parallel agent worktrees.
//!
//! When an anchor build holds `<target>/<profile>/.cargo-lock`, Copy-on-Write
//! `target/` cloning must skip the build directory (`"anchor build in progress"`),
//! which otherwise forces parallel coding agents into cold rebuilds or `.cargo-lock`
//! contention. `build_cache` implements a two-stage Blake3 content-addressed
//! `RUSTC_WRAPPER` cache stored in a per-user folder ([`default_build_cache_dir`]):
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
//!
//! Never cached, and handed to rustc untouched: probes, build scripts, `--test`,
//! stdin input, `-o`, `-C incremental`, profile-guided and coverage builds, `dylib`,
//! `cdylib` and `staticlib` crates, `--sysroot`, `-Z` flags, a custom target file,
//! a nested compiler wrapper, a short option not known completely, a proc-macro
//! with its own linker or linker arguments, arguments that are not UTF-8, any proc-macro not on
//! [`rules::PURE_PROC_MACROS`] as read from the registry, and everything when the cache folder is not
//! private to this user.

use crate::engine::cow_clone::reflink_copy_file;
use crate::engine::process::capture_command;
use crate::procguard::LockedSpawn;
use devmap_query::{blake3_hash, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Environment variable overriding [`default_build_cache_dir`].
pub const ENV_BUILD_CACHE_DIR: &str = "WAYLODE_BUILD_CACHE_DIR";
/// Legacy environment variable for [`ENV_BUILD_CACHE_DIR`].
pub const LEGACY_ENV_BUILD_CACHE_DIR: &str = "GITPULSE_BUILD_CACHE_DIR";

/// Environment variable naming the active worktree root for path normalization.
pub const ENV_WORKTREE_ROOT: &str = "WAYLODE_WORKTREE_ROOT";
/// Legacy environment variable for [`ENV_WORKTREE_ROOT`].
pub const LEGACY_ENV_WORKTREE_ROOT: &str = "GITPULSE_WORKTREE_ROOT";

/// Set for agent terminals: the wrapper passes through while the switch in
/// Settings is off, including in terminals opened before it was turned off.
pub const ENV_HONOR_SWITCH: &str = "WAYLODE_BUILD_CACHE_SWITCH";

/// Default maximum cache size used by `cache-stats --prune` when `--max-bytes` is omitted (4 GiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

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

/// Stands for the worktree in the stage-1 key's `CARGO_MANIFEST_DIR`, ONLY when
/// every proc-macro extern is on [`rules::PURE_PROC_MACROS`] and a lexical token
/// scan proves the crate's `.rs` files contain zero `CARGO_MANIFEST_DIR` literals and
/// zero non-`OUT_DIR` `include*!` macros (`F14` / `OQ4`).
const COMPILE_ONLY_MANIFEST_DIR_SENTINEL: &str = "$GITPULSE_COMPILE_ONLY_MANIFEST_DIR";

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

mod rules;
#[cfg(all(test, unix))]
mod rules_run_tests;

/// Set when the wrapper has handed over to the person's own, so that one which
/// comes back here is not handed over again.
const ENV_HANDED_OVER: &str = "WAYLODE_BUILD_CACHE_HANDED_OVER";

const BUILD_CACHE_SUBDIR: &str = "gitpulse/build-cache";
const STATS_FILE: &str = "stats.json";
const STATS_LOCK_FILE: &str = ".stats.lock";
/// Counter updates whose writer could not get the stats lock, one file each. They
/// count from the moment they are written; the next holder of the lock adds them to
/// `stats.json`.
const STATS_PENDING_DIR: &str = "stats.pending";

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
    /// Times an unreadable `stats.json` was moved aside and the counters restarted, or
    /// an unreadable waiting update was discarded.
    #[serde(default)]
    pub stats_resets: u64,
}

impl BuildCacheCounters {
    /// Every field is named, so a new counter cannot be left out of the sum.
    fn add(&mut self, other: &Self) {
        let Self {
            hits,
            zero_copy_hits,
            misses,
            passthroughs,
            probes,
            stage2_invalidations,
            bytes_saved,
            bytes_stored,
            store_failures,
            restore_failures,
            stats_resets,
        } = other;
        self.hits += hits;
        self.zero_copy_hits += zero_copy_hits;
        self.misses += misses;
        self.passthroughs += passthroughs;
        self.probes += probes;
        self.stage2_invalidations += stage2_invalidations;
        self.bytes_saved += bytes_saved;
        self.bytes_stored += bytes_stored;
        self.store_failures += store_failures;
        self.restore_failures += restore_failures;
        self.stats_resets += stats_resets;
    }
}

/// Full build-cache inspection and optional pruning report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildCacheReport {
    pub cache_dir: String,
    pub counters: BuildCacheCounters,
    pub blob_count: usize,
    pub manifest_count: usize,
    pub total_blob_bytes: u64,
    pub pruned_blobs: usize,
    pub pruned_manifests: usize,
    pub pruned_bytes: u64,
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

/// The cache folder: `WAYLODE_BUILD_CACHE_DIR`, or `build-cache` in Waylode's
/// state folder. It is per user and outside every repository.
pub fn resolve_build_cache_dir(_repo_or_worktree: &Path) -> Result<PathBuf, String> {
    if let Some(explicit) =
        crate::env_compat::var_compat(ENV_BUILD_CACHE_DIR, LEGACY_ENV_BUILD_CACHE_DIR)
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return rules::absolute_cache_dir(trimmed);
        }
    }
    default_build_cache_dir()
}

/// The folder Settings shows and clears: the default, whatever the environment
/// of this process names.
pub fn default_build_cache_dir() -> Result<PathBuf, String> {
    crate::path_layout::state_dir()
        .map(|state| state.join("build-cache"))
        .ok_or_else(|| "no state folder for the compiler cache".to_string())
}

/// What the app shows about the compiler cache.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CompilerCacheStatus {
    pub enabled: bool,
    pub path: String,
    pub bytes: u64,
    pub cap_bytes: u64,
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
    /// At its cap: nothing more is stored until a person clears it.
    pub full: bool,
}

/// Size and counters of the cache at `dir`. A folder that does not exist yet is
/// empty; one that cannot be read is an error, never an empty cache.
pub fn status_of(dir: &Path, enabled: bool) -> Result<CompilerCacheStatus, String> {
    let mut status = CompilerCacheStatus {
        enabled,
        path: dir.to_string_lossy().into_owned(),
        bytes: 0,
        cap_bytes: DEFAULT_MAX_CACHE_BYTES,
        entries: 0,
        hits: 0,
        misses: 0,
        full: false,
    };
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(status);
    }
    let report = inspect_or_prune_cache(dir, false, None)?;
    status.bytes = report.total_blob_bytes;
    status.entries = report.manifest_count;
    status.hits = report.counters.hits;
    status.misses = report.counters.misses;
    status.full = report.counters.bytes_stored >= DEFAULT_MAX_CACHE_BYTES;
    Ok(status)
}

/// Deletes what the cache put in `dir`, and nothing else that may be there.
/// Only for a person who asked: no schedule and no build calls this.
pub fn clear(dir: &Path) -> Result<(), String> {
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let _guard = acquire_stats_lock(dir).ok_or("the compiler cache is busy; try again")?;
    let gone = |result: std::io::Result<()>| match result {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    };
    for folder in ["direct", "blobs"] {
        gone(fs::remove_dir_all(dir.join(folder)))?;
    }
    for file in [STATS_FILE, "stats.json.corrupt"] {
        gone(fs::remove_file(dir.join(file)))?;
    }
    // One by one, and the folder only if that empties it: a build that is running
    // leaves updates there because this holds the lock, and must not stop the clear.
    for path in pending_updates(dir)? {
        gone(fs::remove_file(path))?;
    }
    let _ = fs::remove_dir(dir.join(STATS_PENDING_DIR));
    Ok(())
}

/// Takes away a compiler cache an earlier version kept inside a repository's Git
/// folder, and the folder with it. Nothing writes there any more. Like [`clear`],
/// only for a person who asked, and only what the cache put there.
pub fn remove_old_repo_cache(dir: &Path) -> Result<(), String> {
    clear(dir)?;
    // Written by the versions that kept the cache there, never by this one.
    match fs::remove_file(dir.join("compilers.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    match fs::remove_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
            Err("the cache was removed; its folder holds something else, which was left".into())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

/// Where earlier versions kept the compiler cache of the repository whose common
/// Git folder is `common`.
pub fn repo_build_cache_dir_in(common: &Path) -> PathBuf {
    BUILD_CACHE_SUBDIR
        .split('/')
        .fold(common.to_path_buf(), |acc, part| acc.join(part))
}

/// `<git-common-dir>/gitpulse/build-cache`. The campaign state file lives beside
/// it.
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
    Ok(repo_build_cache_dir_in(&common))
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
    let deadline = Instant::now() + Duration::from_millis(200);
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

/// Adds to the counters. `f` must only add: when the lock is not free in time (many
/// compilers ending at once on a busy machine), what it adds to zero is left for the
/// next holder. The build does not wait longer, and the update is not lost.
fn update_counters(cache_dir: &Path, f: impl FnOnce(&mut BuildCacheCounters)) {
    if let Some(_guard) = acquire_stats_lock(cache_dir) {
        update_counters_locked(cache_dir, f);
        return;
    }
    let mut added = BuildCacheCounters::default();
    f(&mut added);
    if let Err(error) = leave_pending(cache_dir, &added) {
        log::warn!("a build cache statistics update was lost: {error}");
    }
}

fn leave_pending(cache_dir: &Path, added: &BuildCacheCounters) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = cache_dir.join(STATS_PENDING_DIR);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(added).map_err(|e| e.to_string())?;
    // The time tells apart two processes that were given the same id.
    let name = format!(
        "{}-{}-{}.json",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    write_atomic(&dir.join(name), &bytes).map_err(|e| e.to_string())?;
    Ok(())
}

/// The updates waiting to be added. A file still being written has another extension.
fn pending_updates(cache_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = cache_dir.join(STATS_PENDING_DIR);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .path();
        if path.extension().is_some_and(|ext| ext == "json") {
            files.push(path);
        }
    }
    Ok(files)
}

/// `stats.json` plus the updates still waiting. Exact under the stats lock; without
/// it, an update being added at this moment can be missed.
fn read_counters(cache_dir: &Path) -> Result<BuildCacheCounters, String> {
    let mut counters: BuildCacheCounters = read_json_bounded(&cache_dir.join(STATS_FILE))?;
    for path in pending_updates(cache_dir)? {
        counters.add(&read_json_bounded(&path)?);
    }
    Ok(counters)
}

/// The caller holds the stats lock.
fn update_counters_locked(cache_dir: &Path, f: impl FnOnce(&mut BuildCacheCounters)) {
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
    // Before the waiting updates, so that a caller that sets a counter does not
    // overwrite what came after it looked.
    f(&mut counters);
    let mut pending = pending_updates(cache_dir).unwrap_or_default();
    pending.retain(|path| match read_json_bounded(path) {
        Ok(added) => {
            counters.add(&added);
            true
        }
        // Readable but damaged: discarded and counted. One that cannot be read now
        // stays for the next holder.
        Err(_) => {
            let damaged = fs::read(path).is_ok();
            counters.stats_resets += u64::from(damaged);
            damaged
        }
    });
    if let Ok(bytes) = serde_json::to_vec_pretty(&counters) {
        // Removed only once they are counted: a process killed in between counts some
        // twice, which a clear or a prune puts right, rather than losing them all.
        if write_atomic(&stats_path, &bytes).is_ok() {
            for path in &pending {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Reads current build-cache statistics (and optionally prunes blobs exceeding `max_bytes`).
pub fn inspect_or_prune_cache(
    cache_dir: &Path,
    prune: bool,
    max_bytes: Option<u64>,
) -> Result<BuildCacheReport, String> {
    let _guard = acquire_stats_lock(cache_dir);
    if prune && _guard.is_none() {
        return Err("build cache stats lock is busy; skipping prune".to_string());
    }
    // A corrupt or oversize stats file is an error, never an all-zero report: zero
    // counters would read as "an empty cache that never hit".
    let counters = read_counters(cache_dir)?;
    if prune && !pending_updates(cache_dir)?.is_empty() {
        // The blobs of the updates waiting now are in the sizes added up below; those
        // of later ones may not be, and are added to the total when it is set.
        update_counters_locked(cache_dir, |_| {});
    }

    let mut blobs: Vec<(PathBuf, String, u64, SystemTime)> = Vec::new();
    let blobs_root = cache_dir.join("blobs");
    if blobs_root.is_dir() {
        for shard in fs::read_dir(&blobs_root).map_err(|e| e.to_string())? {
            let shard = shard.map_err(|e| e.to_string())?;
            if !shard.path().is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path()).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let meta = entry
                    .metadata()
                    .map_err(|e| format!("cannot stat blob {}: {e}", path.display()))?;
                if meta.is_file() {
                    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                    let name_owned = name.to_string();
                    blobs.push((path, name_owned, meta.len(), mtime));
                }
            }
        }
    }

    let mut manifests: Vec<PathBuf> = Vec::new();
    let direct_root = cache_dir.join("direct");
    if direct_root.is_dir() {
        for shard in fs::read_dir(&direct_root).map_err(|e| e.to_string())? {
            let shard = shard.map_err(|e| e.to_string())?;
            if !shard.path().is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path()).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("json") {
                    manifests.push(path);
                }
            }
        }
    }

    let mut total_blob_bytes: u64 = blobs.iter().map(|(_, _, sz, _)| *sz).sum();
    let mut pruned_blobs = 0usize;
    let mut pruned_manifests = 0usize;
    let mut pruned_bytes = 0u64;

    if prune {
        let limit = max_bytes.unwrap_or(DEFAULT_MAX_CACHE_BYTES);
        if total_blob_bytes > limit {
            blobs.sort_by_key(|(_, _, _, mtime)| *mtime);
            let mut evicted_hashes = BTreeSet::new();
            let mut kept = Vec::with_capacity(blobs.len());
            for (path, digest, sz, mtime) in blobs {
                if total_blob_bytes > limit {
                    if fs::remove_file(&path).is_ok() {
                        total_blob_bytes = total_blob_bytes.saturating_sub(sz);
                        pruned_blobs += 1;
                        pruned_bytes += sz;
                        evicted_hashes.insert(digest);
                    } else {
                        kept.push((path, digest, sz, mtime));
                    }
                } else {
                    kept.push((path, digest, sz, mtime));
                }
            }
            blobs = kept;

            if !evicted_hashes.is_empty() {
                let mut kept_manifests = Vec::with_capacity(manifests.len());
                for mpath in manifests {
                    let remove_manifest = match read_direct_manifest(&mpath) {
                        Ok(Some(m)) => m
                            .artifacts
                            .iter()
                            .any(|a| evicted_hashes.contains(&a.blob_blake3)),
                        Ok(None) => false,
                        Err(_) => true,
                    };
                    if remove_manifest && fs::remove_file(&mpath).is_ok() {
                        pruned_manifests += 1;
                    } else {
                        kept_manifests.push(mpath);
                    }
                }
                manifests = kept_manifests;
            }
        }
    }

    // The size the wrapper measures its cap by is what is left after a prune.
    if pruned_bytes > 0 {
        update_counters_locked(cache_dir, |c| c.bytes_stored = total_blob_bytes);
    }

    Ok(BuildCacheReport {
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        counters,
        blob_count: blobs.len(),
        manifest_count: manifests.len(),
        total_blob_bytes,
        pruned_blobs,
        pruned_manifests,
        pruned_bytes,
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

/// Digest of what the compiler says it is, asked of it on every invocation.
///
/// It is run exactly as cargo named it, so that rustup's choice of toolchain
/// applies.
fn compiler_identity_digest(rustc: &Path) -> Result<String, String> {
    let out = Command::new(rustc)
        .arg("-vV")
        .output_locked()
        .map_err(|e| format!("failed to run rustc -vV: {e}"))?;
    if !out.status.success() || !out.stdout.starts_with(b"rustc ") {
        return Err(format!("{} -vV did not answer as rustc", rustc.display()));
    }
    Ok(blake3_hash(&out.stdout))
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
        let continued = trimmed_end
            .strip_suffix('\\')
            .filter(|_| trailing_bs % 2 == 1);
        if let Some(head) = continued {
            current.push_str(head);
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
        for dep in rules::dep_rule_words(&line) {
            if seen.insert(dep.clone()) {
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
    /// Cargo's registry sources, where a proc-macro must come from to be trusted.
    registry_src: Option<PathBuf>,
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

fn is_allowed_pure_proc_macro(crate_name: &str, path: &Path, registry_src: Option<&Path>) -> bool {
    let norm = crate_name.replace('-', "_");
    if IMPURE_MACRO_FACADE_DENYLIST.contains(&norm.as_str()) {
        return false;
    }
    if !rules::is_listed(&norm) {
        return false;
    }
    if let Some(stem) = extract_crate_stem_from_artifact(path) {
        if IMPURE_MACRO_FACADE_DENYLIST.contains(&stem.as_str()) || stem != norm {
            return false;
        }
    }
    // The dep-info cargo left beside the macro says which sources it was built
    // from.
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let dep_info = path.with_file_name(format!("{}.d", stem.trim_start_matches("lib")));
    let (Some(registry_src), Ok(text)) = (registry_src, fs::read_to_string(dep_info)) else {
        return false;
    };
    rules::from_inspected_package(&norm, &parse_dep_info(&text).files, registry_src)
}

/// True ONLY when every proc-macro dynamic library (`--extern` or bare `--extern`) is on
/// [`rules::PURE_PROC_MACROS`] and no known impure macro facade (`sqlx`, `tauri`,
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
        if is_proc_macro_dylib_ext(ext)
            && !is_allowed_pure_proc_macro(&crate_name, path, inv.registry_src.as_deref())
        {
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
            if is_proc_macro_dylib_ext(ext)
                && !is_allowed_pure_proc_macro(&crate_name, cand, inv.registry_src.as_deref())
            {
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
    let Some(split) = rules::split_options(&expanded) else {
        return Classification::Passthrough;
    };
    let args = &split;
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
            if rules::is_uncacheable_codegen_flag(val) {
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
        registry_src: cargo_home().map(|home| home.join("registry").join("src")),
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
    material.extend_from_slice(b"gitpulse-rustc-v2\n");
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
                        | "RUSTC_BOOTSTRAP"
                        | "MACOSX_DEPLOYMENT_TARGET"
                        | "IPHONEOS_DEPLOYMENT_TARGET"
                        | "SDKROOT"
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

fn dep_info_proc_macros_all_pure(dep_files: &[String], registry_src: Option<&Path>) -> bool {
    for raw in dep_files {
        let p = Path::new(raw);
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !is_proc_macro_dylib_ext(ext) {
            continue;
        }
        let Some(stem) = extract_crate_stem_from_artifact(p) else {
            return false;
        };
        if !is_allowed_pure_proc_macro(&stem, p, registry_src) {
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
    let canon = fs::canonicalize(&dep_path).unwrap_or_else(|_| dep_path.clone());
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
    // Outside is decided on the resolved path and recorded as written, so that
    // a later check follows any link again instead of its old target.
    Some((
        canon,
        DepPathScope::ExternalAbs(dep_path.to_string_lossy().into_owned()),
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
    cargo_manifest_dir: Option<&str>,
) -> bool {
    for (k, expected) in &manifest.env_deps {
        if k == "OUT_DIR" && expected.as_deref() == Some(COMPILE_ONLY_OUT_DIR_SENTINEL) {
            if cargo_out_dir.is_none() {
                return false;
            }
            continue;
        }
        // The value `env!` read is compared as it is.
        if k == "CARGO_MANIFEST_DIR" {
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

fn rewrite_path_prefixes_in_str(input: &str, replacements: &[(&str, &str)]) -> String {
    rules::replace_prefixes(input, replacements, rules::Text::Value)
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
    // An output restored now is dated now, as after a real compile.
    let touched = fs::File::options()
        .write(true)
        .open(&tmp)
        .and_then(|f| f.set_modified(SystemTime::now()));
    if let Err(e) = touched {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot stamp restored {}: {e}", dst_path.display()));
    }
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
    // An entry that no longer holds its own bytes is written again.
    if matches!(hash_file_blake3(&blob_path), Ok((have, _)) if have == digest) {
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
    if let Some(raw) = crate::env_compat::var_compat(ENV_WORKTREE_ROOT, LEGACY_ENV_WORKTREE_ROOT) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            let abs = if p.is_absolute() { p } else { cwd.join(p) };
            let canon = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
            return (Some(abs), Some(canon));
        }
    }
    let Some(top) = rules::worktree_root(cwd) else {
        return (None, None);
    };
    let canon = fs::canonicalize(&top).unwrap_or_else(|_| top.clone());
    (Some(top), Some(canon))
}

/// Becomes rustc. On Unix this is `exec`: the same process id, so signals, the
/// exit status, stdio and cargo's jobserver descriptors need no forwarding.
fn passthrough_rustc(rustc: &OsStr, args: &[OsString], env: Option<(&str, &str)>) -> i32 {
    let mut cmd = Command::new(rustc);
    cmd.args(args);
    cmd.envs(env);
    #[cfg(unix)]
    let failed = {
        use std::os::unix::process::CommandExt;
        cmd.exec()
    };
    #[cfg(not(unix))]
    let failed = match cmd.status_locked() {
        Ok(status) => return status.code().unwrap_or(1),
        Err(e) => e,
    };
    let _ = writeln!(
        std::io::stderr(),
        "waylode-rustc: failed to execute {}: {failed}",
        Path::new(rustc).display()
    );
    1
}

/// Why this invocation must go to rustc untouched, or `None` when the cache may
/// answer it. Everything here is something neither key stage covers.
fn cache_refusal(rustc_args: &[String], inv: &CacheableInvocation) -> Option<&'static str> {
    // `RUSTC_WORKSPACE_WRAPPER` (clippy): the first argument is the real rustc.
    if rustc_args.first().is_some_and(|first| {
        !first.starts_with('-') && Path::new(first).file_stem() == Some(OsStr::new("rustc"))
    }) {
        return Some("another compiler wrapper is nested inside this one");
    }
    let mut previous = "";
    for arg in &inv.normalized_flags {
        let value_of = |flag: &str| {
            if previous == flag {
                Some(arg.as_str())
            } else {
                arg.strip_prefix(flag)
                    .and_then(|rest| rest.strip_prefix('='))
            }
        };
        // Linked products are rustc's. A proc-macro is still cached.
        if value_of("--crate-type").is_some_and(|v| {
            v.split(',')
                .any(|t| matches!(t, "dylib" | "cdylib" | "staticlib"))
        }) {
            return Some("linked crate type");
        }
        if value_of("--target").is_some_and(|v| v.ends_with(".json")) {
            return Some("custom target specification file");
        }
        if arg.starts_with("--sysroot") || arg.starts_with("-Z") {
            return Some("unstable flag or explicit sysroot");
        }
        previous = arg;
    }
    if rules::links_a_proc_macro_its_own_way(&inv.normalized_flags) {
        return Some("a proc-macro linked with the build's own linker or arguments");
    }
    // Only the proc-macros on the list.
    if !has_only_pure_ast_proc_macros(inv) {
        return Some("a proc-macro that is not known to read only its input");
    }
    None
}

/// Runs rustc for a miss. stderr is forwarded as it arrives, because cargo starts
/// dependents on the `rmeta` notice rustc writes there, and is kept (up to one
/// byte past the manifest's cap) for the entry.
fn compile_and_capture(
    rustc: &Path,
    args: &[String],
) -> std::io::Result<(std::process::ExitStatus, Vec<u8>)> {
    let mut child = Command::new(rustc)
        .args(args)
        .stderr(std::process::Stdio::piped())
        .spawn_locked()?;
    let mut kept = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        let mut out = std::io::stderr();
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = out.write_all(&buf[..n]);
                    let _ = out.flush();
                    let room = (MAX_STORED_STDERR_BYTES + 1).saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    Ok((child.wait()?, kept))
}

/// The exit status to report for `status`. A compiler killed by a signal takes
/// this process down with the same one, so cargo reports what happened.
fn exit_as(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            // SAFETY: resetting a disposition and raising on this process take
            // no pointers.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

/// The cache folder, created for this user alone. A folder other accounts may
/// write is refused.
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(dir).map_err(|e| e.to_string())?;
        // SAFETY: `geteuid` takes nothing and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me || meta.mode() & 0o022 != 0 {
            return Err(format!("{} is not private to this user", dir.display()));
        }
    }
    Ok(())
}

/// Entrypoint of `waylode-rustc <rustc> [args...]`. Arguments that are not UTF-8
/// cannot be keyed, so they go to rustc as they came.
pub fn run_rustc_wrapper(wrapper_args: &[OsString]) -> i32 {
    let Some((rustc_os, rustc_os_args)) = wrapper_args.split_first() else {
        let _ = writeln!(
            std::io::stderr(),
            "usage: waylode-rustc <path-to-rustc> [rustc-args...]"
        );
        return 2;
    };
    let through = || passthrough_rustc(rustc_os, rustc_os_args, None);
    or_through(|| cached_rustc(rustc_os, rustc_os_args), through)
}

fn cargo_home() -> Option<PathBuf> {
    let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    set("CARGO_HOME").map(PathBuf::from).or_else(|| {
        let home = set("HOME").or_else(|| set("USERPROFILE"))?;
        Some(PathBuf::from(home).join(".cargo"))
    })
}

fn read_cargo_config(file: &Path) -> Option<rules::CargoConfig> {
    let text = fs::read_to_string(file).ok()?;
    let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    let mut config = rules::CargoConfig {
        rustc_wrapper: doc
            .get("build")
            .and_then(|build| build.as_table_like())
            .and_then(|build| build.get("rustc-wrapper"))
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        include: Vec::new(),
    };
    if let Some(include) = doc.get("include") {
        if let Some(one) = include.as_str() {
            config.include.push(one.to_owned());
        } else if let Some(many) = include.as_array() {
            for entry in many {
                let path = entry.as_str().or_else(|| {
                    entry
                        .as_inline_table()
                        .and_then(|table| table.get("path"))
                        .and_then(|path| path.as_str())
                });
                config.include.extend(path.map(str::to_owned));
            }
        }
    }
    Some(config)
}

/// The person's own wrapper for the build this compile belongs to; see
/// [`rules::persons_wrapper`]. `PWD` is what the shell that started cargo set.
fn persons_configured_wrapper() -> Option<PathBuf> {
    let pwd = std::env::var_os("PWD").map(PathBuf::from);
    let wrapper = rules::persons_wrapper(
        std::env::var_os("CARGO_BUILD_RUSTC_WRAPPER"),
        pwd.as_deref(),
        cargo_home().as_deref(),
        std::env::var_os("PATH").as_deref(),
        &read_cargo_config,
    )?;
    let me = std::env::current_exe().and_then(fs::canonicalize).ok();
    (fs::canonicalize(&wrapper)
        .ok()
        .is_none_or(|theirs| Some(theirs) != me))
    .then_some(wrapper)
}

/// Runs `cached`; if the cache logic panics, the build is rustc's to decide.
/// A compile that had already started is run again, which rewrites its outputs.
fn or_through(cached: impl FnOnce() -> i32, through: impl FnOnce() -> i32) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(cached)).unwrap_or_else(|_| through())
}

/// [`run_rustc_wrapper`] with the cache.
fn cached_rustc(rustc_os: &OsString, rustc_os_args: &[OsString]) -> i32 {
    let through = || passthrough_rustc(rustc_os, rustc_os_args, None);
    // Set by an agent terminal: we are here because Waylode set RUSTC_WRAPPER,
    // which outranks what the person configured, so theirs is run from here.
    if let Some(settings) = std::env::var_os(ENV_HONOR_SWITCH) {
        if std::env::var_os(ENV_HANDED_OVER).is_none() {
            if let Some(theirs) = persons_configured_wrapper() {
                let mut args = vec![rustc_os.clone()];
                args.extend_from_slice(rustc_os_args);
                let handed = Some((ENV_HANDED_OVER, "1"));
                return passthrough_rustc(theirs.as_os_str(), &args, handed);
            }
        }
        if !crate::tool_config::compiler_cache_enabled_at(Path::new(&settings)) {
            return through();
        }
    }
    let text: Option<Vec<String>> = rustc_os_args
        .iter()
        .map(|a| a.to_str().map(str::to_owned))
        .collect();
    let Some(rustc_args) = text else {
        return through();
    };
    let rustc_args = rustc_args.as_slice();
    let rustc = Path::new(rustc_os);
    let Ok(cwd) = std::env::current_dir() else {
        return through();
    };
    let Ok(cache_dir) = resolve_build_cache_dir(&cwd) else {
        return through();
    };
    if ensure_private_dir(&cache_dir).is_err() {
        return through();
    }

    let inv = match classify_rustc_args(rustc_args, &cwd) {
        Classification::Probe => {
            update_counters(&cache_dir, |c| c.probes += 1);
            return through();
        }
        Classification::Passthrough => {
            update_counters(&cache_dir, |c| c.passthroughs += 1);
            return through();
        }
        Classification::Cacheable(c) => *c,
    };
    if cache_refusal(rustc_args, &inv).is_some() {
        update_counters(&cache_dir, |c| c.passthroughs += 1);
        return through();
    }

    let (worktree_root_raw, worktree_root_canon) = detect_worktree_roots(&cwd);
    let cargo_out_dir = std::env::var("OUT_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let cargo_manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let compiler_vv = match compiler_identity_digest(rustc) {
        Ok(v) => v,
        Err(_) => {
            update_counters(&cache_dir, |c| c.passthroughs += 1);
            return through();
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
            return through();
        }
    };

    let manifest_path = manifest_path_for(&cache_dir, &direct_key);
    let mut stage2_invalidated = false;
    // An entry that exists but cannot be used is a counted failure, not a plain miss.
    let mut restore_failure: Option<String> = None;

    match read_direct_manifest(&manifest_path) {
        Ok(Some(manifest)) => {
            if verify_stage2_manifest(
                &manifest,
                cargo_out_dir.as_deref(),
                worktree_root_canon.as_deref(),
                cargo_manifest_dir.as_deref(),
            ) {
                match try_restore_cached_outputs(
                    &cache_dir,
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
    // Miss: the real compile. A compiler that cannot be started this way is
    // started the plain way, which reports why.
    let compile_started = SystemTime::now();
    let Ok((status, stderr_bytes)) = compile_and_capture(rustc, rustc_args) else {
        return through();
    };

    if !status.success() {
        update_counters(&cache_dir, |c| {
            c.misses += 1;
            if stage2_invalidated {
                c.stage2_invalidations += 1;
            }
            if restore_failure.is_some() {
                c.restore_failures += 1;
            }
        });
        return exit_as(status);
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
            &stderr_bytes,
            compile_started,
        ),
        Err(e) => Err(e),
    };
    let store_failed = stored.is_err();
    // Nothing is printed for a refused store: the compile's own stderr is all
    // cargo sees. The counters carry it.
    let new_blob_bytes = stored.unwrap_or(0);

    update_counters(&cache_dir, |c| {
        c.misses += 1;
        c.bytes_stored += new_blob_bytes;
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

    0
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
    manifest: &DirectManifest,
    current_out_dir: &Path,
    current_cargo_out_dir: Option<&Path>,
    current_worktree_root_canon: Option<&Path>,
    current_worktree_root_raw: Option<&Path>,
) -> Result<(), String> {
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

    // Another unit's output lies under the profile folder, not under this one's.
    let profile =
        |dir: &str| rules::profile_dir(Path::new(dir)).map(|p| p.to_string_lossy().into_owned());
    let cur_profile = profile(&cur_out_str);
    let recorded_profiles = [
        profile(&manifest.recorded_out_dir),
        manifest.recorded_out_dir_canon.as_deref().and_then(profile),
    ];
    let mut raw_pairs: Vec<(&str, &str)> = Vec::with_capacity(8);
    raw_pairs.push((manifest.recorded_out_dir.as_str(), cur_out_str.as_str()));
    if let Some(ref rec_out_canon) = manifest.recorded_out_dir_canon {
        raw_pairs.push((rec_out_canon.as_str(), cur_out_str.as_str()));
    }
    if let Some(ref cur_profile) = cur_profile {
        for rec in recorded_profiles.iter().flatten() {
            raw_pairs.push((rec.as_str(), cur_profile.as_str()));
        }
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
    // The first pair for a folder stands: an output folder over the checkout.
    let mut replacements: Vec<(&str, &str)> = Vec::with_capacity(raw_pairs.len());
    for (from, to) in raw_pairs {
        if !from.is_empty() && !replacements.iter().any(|(seen, _)| *seen == from) {
            replacements.push((from, to));
        }
    }

    // A hit requires every env value but `OUT_DIR` to be what it is here.
    let rewritten_dep =
        rules::rewrite_dep_info(&manifest.dep_info_text, &replacements, &["OUT_DIR"]);
    let dep_dst = current_out_dir.join(&manifest.dep_file_name);
    write_atomic(&dep_dst, rewritten_dep.as_bytes()).map_err(|e| e.to_string())?;

    let rewritten_stderr = rewrite_stderr_for_worktree(&manifest.stderr_bytes, &replacements);
    let _ = std::io::stderr().write_all(&rewritten_stderr);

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
    stderr_bytes: &[u8],
    compile_started: SystemTime,
) -> Result<u64, String> {
    if stderr_bytes.len() > MAX_STORED_STDERR_BYTES {
        return Err(format!(
            "stderr is {} bytes (cap {MAX_STORED_STDERR_BYTES}); the manifest would exceed the {MAX_JSON_STATE_BYTES} byte read cap",
            stderr_bytes.len()
        ));
    }
    // A full cache takes nothing more. Nothing is deleted to make room: that
    // is a person's choice.
    let kept = read_counters(cache_dir)?;
    if kept.bytes_stored >= DEFAULT_MAX_CACHE_BYTES {
        return Err("the cache is full".to_string());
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
            let build_out = cargo_out_dir.and_then(|dir| fs::canonicalize(dir).ok());
            match (&scope, worktree_root_canon) {
                // Without a root the key holds this checkout's own absolute paths.
                (DepPathScope::ExternalAbs(_), Some(root)) => {
                    let folders: Vec<&Path> = [Some(root), build_out.as_deref()]
                        .into_iter()
                        .flatten()
                        .collect();
                    if rules::reached_from(Path::new(raw_dep), &folders) {
                        return Err(format!(
                            "dependency {raw_dep} is outside the checkout but reached from it"
                        ));
                    }
                }
                (DepPathScope::ExternalAbs(_), None) => {}
                // Recorded by where it lands under the folder, which a link on
                // the way could later change.
                (inside, root) => {
                    let (folder, spellings) = match inside {
                        DepPathScope::CargoBuildOutRel(_) => {
                            (build_out.as_deref(), [cargo_out_dir, build_out.as_deref()])
                        }
                        _ => (root, [worktree_root_raw, root]),
                    };
                    // A restore rewrites these spellings and no others.
                    let spellings: Vec<&str> = spellings
                        .into_iter()
                        .flatten()
                        .filter_map(Path::to_str)
                        .collect();
                    if Path::new(raw_dep).is_absolute()
                        && !rules::spelled_under(raw_dep, &spellings)
                    {
                        return Err(format!(
                            "dependency {raw_dep} is spelled in a way a restore would not rewrite"
                        ));
                    }
                    let written = cwd.join(raw_dep);
                    if folder.is_none_or(|folder| rules::passes_a_link(&written, folder)) {
                        return Err(format!("dependency {raw_dep} is read through a link"));
                    }
                }
            }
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

    // Dep-info can name a proc-macro the command line did not.
    if !dep_info_proc_macros_all_pure(&parsed.files, inv.registry_src.as_deref()) {
        return Err("a proc-macro that is not known to read only its input".to_string());
    }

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

/// Resolves the path to the sibling `waylode-rustc` binary next to `waylode-worktree`
/// (or via `WAYLODE_RUSTC_BIN` / `GITPULSE_RUSTC_BIN` / sibling fallback).
pub fn resolve_waylode_rustc_bin() -> Result<PathBuf, String> {
    if let Some(explicit) = crate::env_compat::var_compat("WAYLODE_RUSTC_BIN", "GITPULSE_RUSTC_BIN")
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
    fn a_panic_in_the_cache_hands_the_build_to_rustc() {
        assert_eq!(or_through(|| panic!("cache bug"), || 7), 7);
        assert_eq!(or_through(|| 3, || 7), 3);
    }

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

    /// Leaves beside `dylib` the dep-info of a build from `registry`'s `package`.
    fn inspected(dylib: &Path, registry: &Path, package: &str) {
        let source = registry.join("index").join(package).join("src/lib.rs");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "// macro").unwrap();
        let stem = dylib.file_stem().unwrap().to_str().unwrap();
        fs::write(
            dylib.with_file_name(format!("{}.d", stem.trim_start_matches("lib"))),
            format!("{}: {}\n", dylib.display(), source.display()),
        )
        .unwrap();
    }

    #[test]
    fn a_listed_name_counts_only_for_the_inspected_registry_build() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let registry = root.join("registry/src");
        let dylib = root.join("libserde_derive-0123abcd.dylib");
        fs::write(&dylib, b"macro").unwrap();
        let pure = || is_allowed_pure_proc_macro("serde_derive", &dylib, Some(&registry));
        assert!(!pure(), "no dep-info beside it");
        inspected(&dylib, &registry, "serde_derive-1.0.229");
        assert!(pure());
        inspected(&dylib, &root.join("work"), "serde_derive-1.0.229");
        assert!(!pure(), "built from somewhere else");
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
        let registry = root.join("registry/src");
        inspected(&serde_dylib, &registry, "serde_derive-1.0.229");
        inspected(&clap_dylib, &registry, "clap_derive-4.6.7");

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
                Classification::Cacheable(mut c) => {
                    c.registry_src = Some(registry.clone());
                    *c
                }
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

        // Stage 2 compares the value `env!` read as it is.
        let mut env_deps = BTreeMap::new();
        env_deps.insert("CARGO_MANIFEST_DIR".to_string(), Some(mdir_a.clone()));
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
            Some(&wt_a),
            Some(&mdir_a)
        ));
        assert!(!verify_stage2_manifest(
            &manifest,
            None,
            Some(&wt_b),
            Some(&mdir_b)
        ));
    }

    /// Many compilers ending together on a slow machine: the update of whoever could not
    /// get the lock in time was dropped, so the statistics did not add up to the builds
    /// and the size the cap is measured by fell short.
    #[test]
    fn updates_made_while_the_stats_lock_is_held_are_all_counted() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        let held = acquire_stats_lock(&dir).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    update_counters(&dir, |c| {
                        c.misses += 1;
                        c.bytes_stored += 10;
                    })
                });
            }
        });
        let counted = |dir: &Path| {
            let c = inspect_or_prune_cache(dir, false, None).unwrap().counters;
            (c.misses, c.bytes_stored, c.stats_resets)
        };
        // Counted at once, by a reader that cannot get the lock either.
        assert_eq!(counted(&dir), (4, 40, 0));
        drop(held);
        assert_eq!(counted(&dir), (4, 40, 0));

        // The next writer adds them to `stats.json`, once.
        update_counters(&dir, |c| c.misses += 1);
        assert_eq!(pending_updates(&dir).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(counted(&dir), (5, 40, 0));
        let stored: BuildCacheCounters = read_json_bounded(&dir.join(STATS_FILE)).unwrap();
        assert_eq!((stored.misses, stored.bytes_stored), (5, 40));
    }

    #[test]
    fn a_waiting_update_goes_with_a_cleared_cache_and_a_damaged_one_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        let one_miss = BuildCacheCounters {
            misses: 1,
            ..BuildCacheCounters::default()
        };
        leave_pending(&dir, &one_miss).unwrap();
        // Half written by a build that is still running.
        let unfinished = dir.join(STATS_PENDING_DIR).join("x.json.1.0.tmp");
        fs::write(&unfinished, b"").unwrap();
        clear(&dir).unwrap();
        assert_eq!(status_of(&dir, true).unwrap().misses, 0);
        fs::remove_file(&unfinished).unwrap();

        leave_pending(&dir, &one_miss).unwrap();
        fs::write(dir.join(STATS_PENDING_DIR).join("bad.json"), b"{").unwrap();
        assert!(status_of(&dir, true).is_err());
        update_counters(&dir, |c| c.misses += 1);
        let counters = read_counters(&dir).unwrap();
        assert_eq!((counters.misses, counters.stats_resets), (2, 1));
    }

    /// A prune sets the stored size from the blobs it saw; an update that came after
    /// that is added to it, not overwritten.
    #[test]
    fn setting_a_counter_keeps_the_updates_that_are_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        update_counters(&dir, |c| c.bytes_stored += 500);
        let later = BuildCacheCounters {
            bytes_stored: 30,
            ..BuildCacheCounters::default()
        };
        leave_pending(&dir, &later).unwrap();
        update_counters_locked(&dir, |c| c.bytes_stored = 100);
        assert_eq!(read_counters(&dir).unwrap().bytes_stored, 130);
    }

    #[test]
    fn clearing_removes_the_cache_and_leaves_other_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        assert_eq!(status_of(&dir, true).unwrap().bytes, 0);
        clear(&dir).unwrap();
        fs::create_dir_all(dir.join("blobs/ab")).unwrap();
        fs::write(dir.join("blobs/ab/entry"), b"12345").unwrap();
        fs::write(dir.join("notes.txt"), b"mine").unwrap();
        update_counters(&dir, |c| c.bytes_stored = DEFAULT_MAX_CACHE_BYTES);
        let before = status_of(&dir, true).unwrap();
        assert_eq!(before.bytes, 5);
        assert!(before.full);
        clear(&dir).unwrap();
        let after = status_of(&dir, true).unwrap();
        assert_eq!((after.bytes, after.full), (0, false));
        assert_eq!(fs::read(dir.join("notes.txt")).unwrap(), b"mine");
    }

    #[test]
    fn what_the_key_does_not_cover_is_never_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out").to_string_lossy().into_owned();
        let refusal = |first: &[&str], extra: &[&str]| {
            let mut args: Vec<String> = first.iter().map(|a| a.to_string()).collect();
            args.extend(
                [
                    "--crate-name",
                    "demo",
                    "--emit=dep-info,link",
                    "--out-dir",
                    &out,
                ]
                .map(str::to_string),
            );
            args.extend(extra.iter().map(|a| a.to_string()));
            args.push("src/lib.rs".to_string());
            match classify_rustc_args(&args, tmp.path()) {
                Classification::Cacheable(inv) => cache_refusal(&args, &inv),
                other => panic!("expected Cacheable, got {other:?}"),
            }
        };
        assert_eq!(refusal(&[], &["--crate-type", "lib"]), None);
        assert_eq!(refusal(&[], &["--crate-type=proc-macro"]), None);
        for linked in ["dylib", "cdylib", "staticlib", "lib,cdylib"] {
            assert!(
                refusal(&[], &["--crate-type", linked]).is_some(),
                "{linked}"
            );
        }
        let lib = ["--crate-type", "lib"];
        for extra in [
            &["--target", "specs/board.json"][..],
            &["--sysroot=/opt/custom"][..],
            &["-Zshare-generics=y"][..],
            &["--extern", "askama_derive=/deps/libaskama_derive-1a.so"][..],
        ] {
            assert!(
                refusal(&[], &[&lib[..], extra].concat()).is_some(),
                "{extra:?}"
            );
        }
        assert_eq!(
            refusal(
                &[],
                &[&lib[..], &["--target", "aarch64-apple-darwin"]].concat()
            ),
            None
        );
        assert!(
            refusal(&["/toolchain/bin/rustc"], &lib).is_some(),
            "a nested workspace wrapper"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_folder_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state/build-cache");
        ensure_private_dir(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "created for this user alone: {mode:o}");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ensure_private_dir(&dir).is_err());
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

        assert!(!dep_info_proc_macros_all_pure(
            &[custom_dylib.to_string_lossy().into_owned()],
            None
        ));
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
            (
                "cargo-up-to-1.99",
                legacy_layout as fn(&Path) -> LayoutPaths,
            ),
            ("cargo-from-1.100", cargo_1_100_layout),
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
            (
                "cargo-up-to-1.99",
                legacy_layout as fn(&Path) -> LayoutPaths,
            ),
            ("cargo-from-1.100", cargo_1_100_layout),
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
                Some(DepPathScope::WorktreeRel(
                    Path::new("src").join("lib.rs").display().to_string()
                )),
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
}
