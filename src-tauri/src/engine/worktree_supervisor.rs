//! Unified local worktree runtime supervisor: lease-backed port registry
//! (`<git-common-dir>/gitpulse/runtime/ports.json`) and shared
//! [`WorktreeLaunchProfile`] environment builder for both desktop agent PTYs
//! and `waylode-worktree` CLI runs.
//!
//! All supervisor state is stored as plain local files under
//! `<git-common-dir>/gitpulse/` with zero network services, zero custom Git
//! object formats, and zero edits to tracked files or `.gitignore`.

use crate::engine::git_cli::resolve_git_common_dir;
use crate::engine::portless::{
    allocate_worktree_port_with, compose_project_name, is_port_available, is_port_listening,
    sync_worktree_env_file, PortlessSnapshot, WorktreeEnvProvision, ENV_WORKTREE_FILE,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Current schema version of `<git-common-dir>/gitpulse/runtime/ports.json`.
pub const PORT_REGISTRY_SCHEMA_VERSION: u32 = 1;

/// Environment variable pointing `waylode-rustc` at the shared build cache.
pub const ENV_BUILD_CACHE_DIR: &str = "WAYLODE_BUILD_CACHE_DIR";
/// Legacy alias for [`ENV_BUILD_CACHE_DIR`].
pub const LEGACY_ENV_BUILD_CACHE_DIR: &str = "GITPULSE_BUILD_CACHE_DIR";
/// Environment variable identifying the active worktree root.
pub const ENV_WORKTREE_ROOT: &str = "WAYLODE_WORKTREE_ROOT";
/// Legacy alias for [`ENV_WORKTREE_ROOT`].
pub const LEGACY_ENV_WORKTREE_ROOT: &str = "GITPULSE_WORKTREE_ROOT";

const ENV_WORKTREE_EXCLUDE_MARKER: &str =
    "# Waylode: per-worktree isolation env (local per-checkout, never committed)";
const MAX_PORT_REGISTRY_BYTES: u64 = 2 * 1024 * 1024;
const PORT_REGISTRY_LOCK_TIMEOUT: Duration = Duration::from_secs(15);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_registry_version() -> u32 {
    PORT_REGISTRY_SCHEMA_VERSION
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn plain_path_text(raw: &str) -> String {
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{stripped}");
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    raw.to_string()
}

fn normalize_worktree_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    plain_path_text(&resolved.to_string_lossy())
}

/// On-disk JSON representation of `<git-common-dir>/gitpulse/runtime/ports.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortRegistryFile {
    #[serde(default = "default_registry_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<String, PortRegistryEntry>,
}

impl Default for PortRegistryFile {
    fn default() -> Self {
        Self {
            version: PORT_REGISTRY_SCHEMA_VERSION,
            entries: HashMap::new(),
        }
    }
}

/// One active port and Docker Compose project assignment for a linked worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortRegistryEntry {
    pub worktree_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub port: u16,
    pub compose_project_name: String,
    pub owner_pid: u32,
    pub allocated_at_epoch_ms: u64,
}

/// Result of reclaiming a worktree's runtime entry during teardown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeReclaimReport {
    pub released_port: Option<u16>,
    pub compose_project_name: Option<String>,
    pub lingering_warning: Option<String>,
}

/// Returns `<git-common-dir>/gitpulse/runtime`.
pub fn runtime_dir_for_common(common_git_dir: &Path) -> PathBuf {
    common_git_dir.join("gitpulse").join("runtime")
}

/// Returns `<git-common-dir>/gitpulse/runtime/ports.json`.
pub fn port_registry_path(common_git_dir: &Path) -> PathBuf {
    runtime_dir_for_common(common_git_dir).join("ports.json")
}

fn port_registry_lock_path(common_git_dir: &Path) -> PathBuf {
    runtime_dir_for_common(common_git_dir).join("ports.lock")
}

struct PortRegistryGuard<'a> {
    _file_lock: FileLock,
    _in_proc: std::sync::MutexGuard<'a, ()>,
}

struct FileLock {
    file: File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn in_proc_registry_mutex(common_git_dir: &Path) -> Arc<Mutex<()>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let key = fs::canonicalize(common_git_dir).unwrap_or_else(|_| common_git_dir.to_path_buf());
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 64 {
        map.retain(|_, arc| Arc::strong_count(arc) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn acquire_port_registry_lock<'a>(
    in_proc_mutex: &'a Mutex<()>,
    common_git_dir: &Path,
) -> Result<PortRegistryGuard<'a>, String> {
    let deadline = Instant::now() + PORT_REGISTRY_LOCK_TIMEOUT;
    let mut backoff_ms = 1u64;
    let in_proc = loop {
        match in_proc_mutex.try_lock() {
            Ok(g) => break g,
            Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for in-process port registry lock in {}",
                        common_git_dir.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(25);
            }
        }
    };

    let lock_path = port_registry_lock_path(common_git_dir);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&lock_path).map_err(|e| {
        format!(
            "cannot open port registry lock {}: {e}",
            lock_path.display()
        )
    })?;

    let mut file_backoff_ms = 1u64;
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(PortRegistryGuard {
                    _file_lock: FileLock { file },
                    _in_proc: in_proc,
                });
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(err))
                if err.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(format!(
                    "cannot lock port registry {}: {err}",
                    lock_path.display()
                ));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for port registry lock {}",
                lock_path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(file_backoff_ms));
        file_backoff_ms = (file_backoff_ms * 2).min(25);
    }
}

fn read_port_registry_unlocked(path: &Path) -> PortRegistryFile {
    let Ok(file) = File::open(path) else {
        return PortRegistryFile::default();
    };
    let mut raw = String::new();
    if file
        .take(MAX_PORT_REGISTRY_BYTES + 1)
        .read_to_string(&mut raw)
        .is_err()
        || raw.len() as u64 > MAX_PORT_REGISTRY_BYTES
    {
        return PortRegistryFile::default();
    }
    serde_json::from_str::<PortRegistryFile>(&raw).unwrap_or_default()
}

fn write_port_registry_unlocked(path: &Path, registry: &PortRegistryFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let encoded = serde_json::to_vec_pretty(registry)
        .map_err(|e| format!("cannot serialize port registry: {e}"))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".ports.json.tmp.{}.{}", std::process::id(), seq));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut tmp = opts
        .open(&tmp_path)
        .map_err(|e| format!("cannot create {}: {e}", tmp_path.display()))?;
    if let Err(e) = tmp
        .write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.sync_all())
    {
        drop(tmp);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("cannot write {}: {e}", tmp_path.display()));
    }
    drop(tmp);
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("cannot replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Removes entries whose `worktree_path` directory no longer exists on disk.
fn prune_stale_entries(registry: &mut PortRegistryFile) -> Vec<PortRegistryEntry> {
    let stale_keys: Vec<String> = registry
        .entries
        .iter()
        .filter(|(_, entry)| !Path::new(&entry.worktree_path).is_dir())
        .map(|(k, _)| k.clone())
        .collect();
    let mut removed = Vec::with_capacity(stale_keys.len());
    for key in stale_keys {
        if let Some(entry) = registry.entries.remove(&key) {
            removed.push(entry);
        }
    }
    removed
}

/// Reads the current snapshot of `<git-common-dir>/gitpulse/runtime/ports.json`.
pub fn read_port_registry(repo_or_worktree: &Path) -> Result<PortRegistryFile, String> {
    let common = resolve_git_common_dir(repo_or_worktree).map_err(|e| e.into_message())?;
    let mutex = in_proc_registry_mutex(&common);
    let _guard = acquire_port_registry_lock(&mutex, &common)?;
    Ok(read_port_registry_unlocked(&port_registry_path(&common)))
}

/// Atomically allocates (or reuses) a collision-free port and Docker Compose
/// project name for `worktree_path`, registers it in
/// `<git-common-dir>/gitpulse/runtime/ports.json` under an advisory file lock,
/// ensures `.env.worktree` is excluded via `$GIT_COMMON_DIR/info/exclude`, and
/// writes `<worktree_path>/.env.worktree`.
///
/// Stale entries for deleted worktree paths are automatically pruned during
/// allocation so crashed processes cannot exhaust the port span.
pub fn provision_worktree_runtime(
    worktree_path: &Path,
    branch: Option<&str>,
) -> Result<WorktreeEnvProvision, String> {
    provision_worktree_runtime_with(worktree_path, branch, is_port_available)
}

pub(crate) fn provision_worktree_runtime_with(
    worktree_path: &Path,
    branch: Option<&str>,
    is_free: impl Fn(u16) -> bool,
) -> Result<WorktreeEnvProvision, String> {
    if !worktree_path.is_dir() {
        return Err(format!(
            "worktree path does not exist or is not a directory: {}",
            worktree_path.display()
        ));
    }
    let common = resolve_git_common_dir(worktree_path).map_err(|e| e.into_message())?;
    let mutex = in_proc_registry_mutex(&common);
    let _guard = acquire_port_registry_lock(&mutex, &common)?;

    let reg_path = port_registry_path(&common);
    let mut registry = read_port_registry_unlocked(&reg_path);
    prune_stale_entries(&mut registry);

    let wt_key = normalize_worktree_key(worktree_path);
    let compose = compose_project_name(worktree_path, branch);
    let candidate_name = branch
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            worktree_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.trim().is_empty())
        })
        .unwrap_or_else(|| wt_key.clone());

    let other_registered_ports: HashSet<u16> = registry
        .entries
        .iter()
        .filter(|(k, _)| k.as_str() != wt_key.as_str())
        .map(|(_, entry)| entry.port)
        .collect();

    let (port, base_port, reassigned) = if let Some(existing) = registry.entries.get(&wt_key) {
        if !other_registered_ports.contains(&existing.port) {
            let base = crate::engine::portless::hash_port(&candidate_name);
            (existing.port, base, existing.port != base)
        } else {
            let mut occupied = other_registered_ports;
            occupied.extend(PortlessSnapshot::load().occupied_ports());
            allocate_worktree_port_with(&candidate_name, &occupied, is_free)?
        }
    } else {
        let mut occupied = other_registered_ports;
        occupied.extend(PortlessSnapshot::load().occupied_ports());
        allocate_worktree_port_with(&candidate_name, &occupied, is_free)?
    };

    // Hide `.env.worktree` in `$GIT_COMMON_DIR/info/exclude` before writing it
    // so `git status` stays clean and `.gitignore` is never touched.
    let exclude = crate::devmap::init::ensure_file_excluded(
        worktree_path,
        ENV_WORKTREE_FILE,
        ENV_WORKTREE_EXCLUDE_MARKER,
    );
    let preserved_user_keys = if exclude.is_clean() {
        sync_worktree_env_file(worktree_path, port, &compose)?
    } else {
        0
    };

    registry.entries.insert(
        wt_key.clone(),
        PortRegistryEntry {
            worktree_path: wt_key,
            branch: branch.map(ToOwned::to_owned),
            port,
            compose_project_name: compose.clone(),
            owner_pid: std::process::id(),
            allocated_at_epoch_ms: now_epoch_ms(),
        },
    );
    write_port_registry_unlocked(&reg_path, &registry)?;

    Ok(WorktreeEnvProvision {
        port,
        base_port,
        reassigned,
        compose_project_name: compose,
        env_file: worktree_path.join(ENV_WORKTREE_FILE),
        preserved_user_keys,
    })
}

/// Releases `worktree_path`'s port entry from `ports.json` during teardown,
/// prunes any stale entries for deleted directories, and flags if a listener
/// is still active on the reclaimed port.
pub fn release_worktree_runtime(repo: &Path, worktree_path: &Path) -> WorktreeReclaimReport {
    let Ok(common) = resolve_git_common_dir(repo) else {
        return WorktreeReclaimReport::default();
    };
    let mutex = in_proc_registry_mutex(&common);
    let Ok(_guard) = acquire_port_registry_lock(&mutex, &common) else {
        return WorktreeReclaimReport::default();
    };

    let reg_path = port_registry_path(&common);
    let mut registry = read_port_registry_unlocked(&reg_path);
    let raw_key = plain_path_text(&worktree_path.to_string_lossy());
    let norm_key = normalize_worktree_key(worktree_path);

    let mut removed_entry = registry
        .entries
        .remove(&norm_key)
        .or_else(|| registry.entries.remove(&raw_key));

    if removed_entry.is_none() {
        let matched_key = registry
            .entries
            .iter()
            .find(|(_, entry)| {
                entry.worktree_path == norm_key
                    || entry.worktree_path == raw_key
                    || Path::new(&entry.worktree_path) == worktree_path
            })
            .map(|(k, _)| k.clone());
        if let Some(k) = matched_key {
            removed_entry = registry.entries.remove(&k);
        }
    }

    let stale = prune_stale_entries(&mut registry);
    if removed_entry.is_some() || !stale.is_empty() {
        let _ = write_port_registry_unlocked(&reg_path, &registry);
    }

    let Some(entry) = removed_entry else {
        return WorktreeReclaimReport::default();
    };
    let lingering_warning = is_port_listening(entry.port).then(|| {
        format!(
            "Worktree port {} (Compose project '{}') is still listening after teardown; stop lingering dev server or Compose containers for this lane",
            entry.port, entry.compose_project_name
        )
    });
    WorktreeReclaimReport {
        released_port: Some(entry.port),
        compose_project_name: Some(entry.compose_project_name),
        lingering_warning,
    }
}

/// Prunes all stale entries in `<git-common-dir>/gitpulse/runtime/ports.json`
/// whose worktree directory no longer exists on disk.
pub fn prune_worktree_runtime(repo: &Path) -> Vec<PortRegistryEntry> {
    let Ok(common) = resolve_git_common_dir(repo) else {
        return Vec::new();
    };
    let mutex = in_proc_registry_mutex(&common);
    let Ok(_guard) = acquire_port_registry_lock(&mutex, &common) else {
        return Vec::new();
    };
    let reg_path = port_registry_path(&common);
    let mut registry = read_port_registry_unlocked(&reg_path);
    let pruned = prune_stale_entries(&mut registry);
    if !pruned.is_empty() {
        let _ = write_port_registry_unlocked(&reg_path, &registry);
    }
    pruned
}

/// Resolves `<git-common-dir>/gitpulse/build-cache` for a repository or worktree,
/// honoring `WAYLODE_BUILD_CACHE_DIR` / `GITPULSE_BUILD_CACHE_DIR` if set.
pub fn resolve_build_cache_dir(repo_or_worktree: &Path) -> Result<PathBuf, String> {
    if let Some(explicit) =
        crate::env_compat::var_compat(ENV_BUILD_CACHE_DIR, LEGACY_ENV_BUILD_CACHE_DIR)
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let common = resolve_git_common_dir(repo_or_worktree).map_err(|e| e.into_message())?;
    Ok(common.join("gitpulse").join("build-cache"))
}

/// Resolves the path to the sibling `waylode-rustc` binary beside the current
/// executable (or via `WAYLODE_RUSTC_BIN` / `GITPULSE_RUSTC_BIN`).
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

fn find_uplifted_bin(start: &Path, exe_name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<&Path> = vec![start];
    dirs.extend(start.parent());
    if start.file_name().is_some_and(|name| name == "out") {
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

/// Shared launch environment profile used by both desktop agent PTYs
/// (`src-tauri/src/terminal/mod.rs`) and `waylode-worktree build`
/// (`crates/waylode-worktree/src/main.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLaunchProfile {
    pub worktree_root: PathBuf,
    pub port: Option<u16>,
    pub compose_project_name: Option<String>,
    pub rustc_wrapper: Option<PathBuf>,
    pub build_cache_dir: Option<PathBuf>,
    pub cargo_incremental: bool,
}

impl WorktreeLaunchProfile {
    /// Builds a launch profile for `worktree_root`, automatically resolving or
    /// provisioning its `ports.json` entry, build cache directory, and
    /// `waylode-rustc` wrapper when available.
    pub fn for_worktree(worktree_root: &Path, branch: Option<&str>) -> Self {
        let canonical_root = PathBuf::from(normalize_worktree_key(worktree_root));
        let provision = if resolve_git_common_dir(&canonical_root).is_ok() {
            provision_worktree_runtime(&canonical_root, branch).ok()
        } else {
            None
        };
        let build_cache_dir = resolve_build_cache_dir(&canonical_root).ok();
        let rustc_wrapper = resolve_waylode_rustc_bin().ok();
        Self {
            worktree_root: canonical_root,
            port: provision.as_ref().map(|p| p.port),
            compose_project_name: provision.map(|p| p.compose_project_name),
            rustc_wrapper,
            build_cache_dir,
            cargo_incremental: false,
        }
    }

    /// Overrides the resolved `RUSTC_WRAPPER` binary path.
    pub fn with_rustc_wrapper(mut self, wrapper: Option<PathBuf>) -> Self {
        self.rustc_wrapper = wrapper;
        self
    }

    /// Overrides the resolved `WAYLODE_BUILD_CACHE_DIR` path.
    pub fn with_build_cache_dir(mut self, cache_dir: Option<PathBuf>) -> Self {
        self.build_cache_dir = cache_dir;
        self
    }

    /// Renders the deterministic environment variables for this worktree launch:
    /// `PORT`, `COMPOSE_PROJECT_NAME`, `RUSTC_WRAPPER`, `WAYLODE_BUILD_CACHE_DIR`
    /// (+ legacy alias), `WAYLODE_WORKTREE_ROOT` (+ legacy alias), and
    /// `CARGO_INCREMENTAL=0`.
    pub fn env_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::with_capacity(8);
        if let Some(port) = self.port {
            pairs.push(("PORT", port.to_string()));
        }
        if let Some(ref compose) = self.compose_project_name {
            pairs.push(("COMPOSE_PROJECT_NAME", compose.clone()));
        }
        if let Some(ref wrapper) = self.rustc_wrapper {
            if let Some(text) = wrapper.to_str() {
                pairs.push(("RUSTC_WRAPPER", text.to_string()));
            }
        }
        if let Some(ref cache_dir) = self.build_cache_dir {
            if let Some(text) = cache_dir.to_str() {
                pairs.push((ENV_BUILD_CACHE_DIR, text.to_string()));
                pairs.push((LEGACY_ENV_BUILD_CACHE_DIR, text.to_string()));
            }
        }
        if let Some(wt_text) = self.worktree_root.to_str() {
            pairs.push((ENV_WORKTREE_ROOT, wt_text.to_string()));
            pairs.push((LEGACY_ENV_WORKTREE_ROOT, wt_text.to_string()));
        }
        if !self.cargo_incremental {
            pairs.push(("CARGO_INCREMENTAL", "0".to_string()));
        }
        pairs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        git_in(dir.path(), &["config", "user.email", "test@waylode.local"]);
        git_in(dir.path(), &["config", "user.name", "Waylode Test"]);
        fs::write(dir.path().join("README.md"), "# test\n").unwrap();
        git_in(dir.path(), &["add", "README.md"]);
        git_in(dir.path(), &["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn provision_and_release_manage_ports_json_exclude_and_lingering_detection() {
        let repo = init_repo();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("lane-alpha");
        let repo_str = repo.path().to_str().unwrap();
        let wt_str = wt.to_str().unwrap();
        crate::engine::worktree::add_worktree(
            repo_str,
            wt_str,
            Some("feat/lane-alpha"),
            None,
            false,
        )
        .expect("add_worktree");

        // `.env.worktree` must exist and be excluded via `$GIT_COMMON_DIR/info/exclude`,
        // leaving `git status --porcelain` completely clean and `.gitignore` untouched.
        assert!(wt.join(ENV_WORKTREE_FILE).is_file());
        assert!(!repo.path().join(".gitignore").exists());
        assert!(!wt.join(".gitignore").exists());
        let status = crate::engine::git_cli::git_text(&wt, &["status", "--porcelain"]).unwrap();
        assert!(
            status.trim().is_empty(),
            "worktree status must stay clean: {status:?}"
        );

        let registry = read_port_registry(repo.path()).unwrap();
        assert_eq!(registry.entries.len(), 1);
        let entry = registry.entries.values().next().unwrap().clone();
        assert_eq!(entry.branch.as_deref(), Some("feat/lane-alpha"));

        // Bind a listener on the assigned port to verify lingering detection on teardown.
        let listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), entry.port))
                .expect("bind assigned port");
        let report = release_worktree_runtime(repo.path(), &wt);
        assert_eq!(report.released_port, Some(entry.port));
        assert!(
            report
                .lingering_warning
                .as_deref()
                .is_some_and(|w| w.contains(&entry.port.to_string())
                    && w.contains(&entry.compose_project_name)),
            "expected lingering warning, got {:?}",
            report.lingering_warning
        );
        drop(listener);

        let after = read_port_registry(repo.path()).unwrap();
        assert!(after.entries.is_empty(), "port entry must be reclaimed");
    }

    #[test]
    fn stale_entries_for_deleted_worktrees_are_pruned_automatically() {
        let repo = init_repo();
        let common = resolve_git_common_dir(repo.path()).unwrap();
        let reg_path = port_registry_path(&common);

        let mut seeded = PortRegistryFile::default();
        seeded.entries.insert(
            "/nonexistent/deleted-worktree".to_string(),
            PortRegistryEntry {
                worktree_path: "/nonexistent/deleted-worktree".to_string(),
                branch: Some("feat/crashed".to_string()),
                port: 3555,
                compose_project_name: "wl-crashed-123456".to_string(),
                owner_pid: 999999,
                allocated_at_epoch_ms: 1,
            },
        );
        write_port_registry_unlocked(&reg_path, &seeded).unwrap();

        let prov = provision_worktree_runtime(repo.path(), Some("main")).unwrap();
        assert!(prov.port >= 3100);
        let reg = read_port_registry(repo.path()).unwrap();
        assert!(
            !reg.entries.contains_key("/nonexistent/deleted-worktree"),
            "stale entry must be pruned during allocation"
        );
        assert_eq!(reg.entries.len(), 1);
    }

    #[test]
    fn concurrent_add_worktree_assigns_distinct_ports_and_compose_names() {
        let repo = init_repo();
        let wt_root = tempfile::tempdir().unwrap();
        let repo_str = repo.path().to_str().unwrap().to_string();

        let mut handles = Vec::new();
        for idx in 0..4 {
            let repo_str = repo_str.clone();
            let wt_path = wt_root.path().join(format!("lane-{idx}"));
            let branch = format!("feat/burst-{idx}");
            handles.push(std::thread::spawn(move || {
                crate::engine::worktree::add_worktree(
                    &repo_str,
                    wt_path.to_str().unwrap(),
                    Some(&branch),
                    None,
                    false,
                )
                .expect("concurrent add_worktree");
                wt_path
            }));
        }

        let created: Vec<PathBuf> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let reg = read_port_registry(repo.path()).unwrap();
        assert_eq!(reg.entries.len(), 4);

        let ports: HashSet<u16> = reg.entries.values().map(|e| e.port).collect();
        let compose_names: HashSet<&str> = reg
            .entries
            .values()
            .map(|e| e.compose_project_name.as_str())
            .collect();
        assert_eq!(ports.len(), 4, "all 4 worktrees must get distinct ports");
        assert_eq!(
            compose_names.len(),
            4,
            "all 4 worktrees must get distinct compose project names"
        );

        // Verify each `.env.worktree` matches its registry entry.
        for wt in &created {
            let key = normalize_worktree_key(wt);
            let entry = reg.entries.get(&key).expect("entry in ports.json");
            let env_text = fs::read_to_string(wt.join(ENV_WORKTREE_FILE)).unwrap();
            assert!(env_text.contains(&format!("PORT={}", entry.port)));
            assert!(env_text.contains(&format!(
                "COMPOSE_PROJECT_NAME={}",
                entry.compose_project_name
            )));
        }

        // Remove one worktree and verify reclamation.
        crate::engine::worktree::remove_worktree(&repo_str, created[0].to_str().unwrap(), true)
            .expect("remove_worktree");
        let after = read_port_registry(repo.path()).unwrap();
        assert_eq!(after.entries.len(), 3);
        assert!(!after
            .entries
            .contains_key(&normalize_worktree_key(&created[0])));
    }

    #[test]
    fn launch_profile_emits_unified_env_vars() {
        let repo = init_repo();
        let fake_wrapper = repo.path().join("fake-waylode-rustc");
        fs::write(&fake_wrapper, "#!/bin/sh\n").unwrap();
        let profile = WorktreeLaunchProfile::for_worktree(repo.path(), Some("main"))
            .with_rustc_wrapper(Some(fake_wrapper.clone()));
        let env_map: HashMap<&str, String> = profile.env_pairs().into_iter().collect();

        assert!(env_map.contains_key("PORT"));
        assert!(env_map.contains_key("COMPOSE_PROJECT_NAME"));
        assert_eq!(
            env_map.get("RUSTC_WRAPPER").map(String::as_str),
            fake_wrapper.to_str()
        );
        assert!(env_map.contains_key(ENV_BUILD_CACHE_DIR));
        assert!(env_map.contains_key(LEGACY_ENV_BUILD_CACHE_DIR));
        assert!(env_map.contains_key(ENV_WORKTREE_ROOT));
        assert!(env_map.contains_key(LEGACY_ENV_WORKTREE_ROOT));
        assert_eq!(
            env_map.get("CARGO_INCREMENTAL").map(String::as_str),
            Some("0")
        );
    }
}
