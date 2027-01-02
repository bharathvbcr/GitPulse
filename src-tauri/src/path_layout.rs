// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Centralized Waylode directory layout (`PathLayout`) with Linux XDG separation.
//!
//! Five distinct roots separate user configuration, durable mutable state,
//! ephemeral runtime locks/sockets, rebuildable caches, and durable logs:
//!
//! - [`PathLayout::config_dir`]: `tools.json`, Tier-A user config, `spend-breakers.json`,
//!   `labs-entitlement.token`.
//! - [`PathLayout::state_dir`]: `workbench.sqlite`, `repository-trust-v1/`,
//!   `terminal-sessions.v1.jsonl`, `agy-workspaces/`, `spend-snapshot.json`,
//!   `spend-live.jsonl`, `container-lanes/`, and other durable per-user state.
//! - [`PathLayout::runtime_dir`]: `wayloded/`, `pty-host/`, `manvi-host/serve.sock`,
//!   `agent-notify.sock`, `approval-broker.sock`.
//! - [`PathLayout::cache_dir`]: rebuildable indexes and caches (turn checkpoints,
//!   churn stores).
//! - [`PathLayout::log_dir`]: durable rotating logs, crash markers, and awake
//!   handoff logs.
//! - [`lock_dir`]: the locks of the one app, daemon and terminal host of a
//!   profile, in one place whatever the environment of the process.
//!
//! Precedence (deterministic, rejecting relative paths):
//! 1. Explicit category override (`WAYLODE_CONFIG_DIR`, `WAYLODE_STATE_DIR`,
//!    `WAYLODE_RUNTIME_DIR`, `WAYLODE_CACHE_DIR`, `WAYLODE_LOG_DIR` / `GITPULSE_LOG_DIR`).
//!    For logs, `<WAYLODE_STATE_DIR>/logs` is checked after `WAYLODE_LOG_DIR` /
//!    `GITPULSE_LOG_DIR` and before `<WAYLODE_HOME>/logs`.
//! 2. `WAYLODE_HOME` (`<home>/config`, `<home>/state`, `<home>/runtime`,
//!    `<home>/cache`, `<home>/logs`).
//! 3. Platform defaults:
//!    - macOS: `~/Library/Application Support/Waylode` (config/state/runtime),
//!      `~/Library/Caches/Waylode` (cache), `~/Library/Logs/Waylode` (logs)
//!    - Windows: `%APPDATA%\Waylode` (config/state/runtime),
//!      `%LOCALAPPDATA%\Waylode\Cache` (cache), `%LOCALAPPDATA%\Waylode\logs` (logs)
//!    - Linux: `$XDG_CONFIG_HOME/waylode`, `$XDG_STATE_HOME/waylode`,
//!      `$XDG_RUNTIME_DIR/waylode` (falling back to `<state_dir>/run` when
//!      `XDG_RUNTIME_DIR` is unset/empty/relative), `$XDG_CACHE_HOME/waylode`,
//!      `$XDG_STATE_HOME/waylode` (logs).

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::env_compat::xdg_base;
use crate::env_compat::{absolute_base, var_os_compat};
use sha2::{Digest as _, Sha256};
use std::ffi::OsString;
#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
use std::fs;
use std::path::{Path, PathBuf};

pub const WAYLODE_HOME_ENV: &str = "WAYLODE_HOME";
pub const WAYLODE_CONFIG_DIR_ENV: &str = "WAYLODE_CONFIG_DIR";
pub const WAYLODE_STATE_DIR_ENV: &str = "WAYLODE_STATE_DIR";
pub const WAYLODE_RUNTIME_DIR_ENV: &str = "WAYLODE_RUNTIME_DIR";
pub const WAYLODE_CACHE_DIR_ENV: &str = "WAYLODE_CACHE_DIR";
pub const WAYLODE_LOG_DIR_ENV: &str = "WAYLODE_LOG_DIR";
pub const LEGACY_LOG_DIR_ENV: &str = "GITPULSE_LOG_DIR";

/// Channel subdirectory names separating OSS and Labs profile databases.
pub const CHANNEL_OSS: &str = "oss";
pub const CHANNEL_LABS: &str = "labs";
/// Active profile channel for this build (GitPulse OSS).
pub const ACTIVE_CHANNEL: &str = CHANNEL_OSS;

/// Maximum usable Unix domain socket path length excluding the trailing NUL
/// (`sizeof(sockaddr_un.sun_path) - 1`: 103 on macOS, 107 on Linux).
#[cfg(target_os = "macos")]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
#[cfg(not(target_os = "macos"))]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;

/// Resolved Waylode root directories for configuration, durable state, runtime
/// files, rebuildable caches, and durable logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLayout {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EnvOverride {
    Set(PathBuf),
    Unset,
    Invalid,
}

fn read_abs_override(val: Option<OsString>) -> EnvOverride {
    match val {
        None => EnvOverride::Unset,
        Some(raw) if raw.is_empty() => EnvOverride::Unset,
        Some(raw) => match absolute_base(Some(raw)) {
            Some(path) => EnvOverride::Set(path),
            None => EnvOverride::Invalid,
        },
    }
}

fn resolve_category_override(
    category_val: Option<OsString>,
    home_val: Option<OsString>,
    home_subdir: &str,
) -> EnvOverride {
    match read_abs_override(category_val) {
        EnvOverride::Set(path) => EnvOverride::Set(path),
        EnvOverride::Invalid => EnvOverride::Invalid,
        EnvOverride::Unset => match read_abs_override(home_val) {
            EnvOverride::Set(home) => EnvOverride::Set(home.join(home_subdir)),
            EnvOverride::Invalid => EnvOverride::Invalid,
            EnvOverride::Unset => EnvOverride::Unset,
        },
    }
}

/// Platform default configuration directory for `app_name` / `linux_name` (ignoring `WAYLODE_*` overrides).
pub(crate) fn platform_config_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("HOME")).map(|home| {
            home.join("Library")
                .join("Application Support")
                .join(app_name)
        })
    }
    #[cfg(target_os = "windows")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("APPDATA")).map(|base| base.join(app_name))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app_name;
        xdg_base(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
            ".config",
        )
        .map(|base| base.join(linux_name))
    }
}

/// Platform default durable state directory for `app_name` / `linux_name` (ignoring `WAYLODE_*` overrides).
pub(crate) fn platform_state_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        platform_config_dir(app_name, linux_name)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app_name;
        xdg_base(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            ".local/state",
        )
        .map(|base| base.join(linux_name))
    }
}

/// Platform default runtime directory for `app_name` / `linux_name` (ignoring `WAYLODE_*` overrides).
pub(crate) fn platform_runtime_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        platform_config_dir(app_name, linux_name)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(runtime) = absolute_base(std::env::var_os("XDG_RUNTIME_DIR")) {
            return Some(runtime.join(linux_name));
        }
        platform_state_dir(app_name, linux_name).map(|state| state.join("run"))
    }
}

/// Platform default cache directory for `app_name` / `linux_name` (ignoring `WAYLODE_*` overrides).
pub(crate) fn platform_cache_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("HOME"))
            .map(|home| home.join("Library").join("Caches").join(app_name))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("LOCALAPPDATA"))
            .map(|base| base.join(app_name).join("Cache"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app_name;
        xdg_base(
            std::env::var_os("XDG_CACHE_HOME"),
            std::env::var_os("HOME"),
            ".cache",
        )
        .map(|base| base.join(linux_name))
    }
}

/// Platform default log directory for `app_name` / `linux_name` (ignoring `WAYLODE_*` overrides).
pub(crate) fn platform_log_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("HOME"))
            .map(|home| home.join("Library").join("Logs").join(app_name))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = linux_name;
        absolute_base(std::env::var_os("LOCALAPPDATA")).map(|base| base.join(app_name).join("logs"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app_name;
        xdg_base(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            ".local/state",
        )
        .map(|base| base.join(linux_name))
    }
}

/// Returns `true` when any Waylode path/config override environment variable is
/// set and non-empty. Legacy `GitPulse` fallbacks and automatic Linux state
/// migrations are suppressed whenever this returns `true` so hermetic tests and
/// portable volumes never touch host OS profiles.
///
/// Caches and logs do not count: moving only those leaves the profile where it is, and it
/// must still be migrated and still be checked for a running legacy daemon.
pub fn any_override_active() -> bool {
    [
        WAYLODE_HOME_ENV,
        WAYLODE_CONFIG_DIR_ENV,
        WAYLODE_STATE_DIR_ENV,
        WAYLODE_RUNTIME_DIR_ENV,
    ]
    .into_iter()
    .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()))
        || var_os_compat(
            crate::tool_config::TOOL_CONFIG_ENV,
            crate::tool_config::LEGACY_TOOL_CONFIG_ENV,
        )
        .is_some()
}

/// Whether an environment variable names a folder of Waylode's: one of its own, or on
/// Linux an `XDG_*_HOME` that is not the usual one. `HOME` alone does not count. It
/// moves the settings and what goes with them, such as the approved repositories.
pub(crate) fn folders_moved_by_environment() -> bool {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let xdg = false;
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let xdg = [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
    ]
    .into_iter()
    .any(|(name, usual)| xdg_is_elsewhere(std::env::var_os(name), std::env::var_os("HOME"), usual));
    any_override_active() || xdg
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn xdg_is_elsewhere(named: Option<OsString>, home: Option<OsString>, usual: &str) -> bool {
    absolute_base(named)
        .is_some_and(|dir| absolute_base(home).is_none_or(|home| dir != home.join(usual)))
}

/// Resolves Waylode's configuration directory (`tools.json`, Tier-A user config,
/// `spend-breakers.json`).
pub fn config_dir() -> Option<PathBuf> {
    match resolve_category_override(
        std::env::var_os(WAYLODE_CONFIG_DIR_ENV),
        std::env::var_os(WAYLODE_HOME_ENV),
        "config",
    ) {
        EnvOverride::Set(dir) => Some(dir),
        EnvOverride::Invalid => None,
        EnvOverride::Unset => platform_config_dir("Waylode", "waylode"),
    }
}

/// Resolves Waylode's durable state directory (`workbench.sqlite`,
/// `repository-trust-v1/`, `terminal-sessions.v1.jsonl`, `agy-workspaces/`,
/// `spend-snapshot.json`, `spend-live.jsonl`).
pub fn state_dir() -> Option<PathBuf> {
    match resolve_category_override(
        std::env::var_os(WAYLODE_STATE_DIR_ENV),
        std::env::var_os(WAYLODE_HOME_ENV),
        "state",
    ) {
        EnvOverride::Set(dir) => Some(dir),
        EnvOverride::Invalid => None,
        EnvOverride::Unset => platform_state_dir("Waylode", "waylode"),
    }
}

/// Resolves Waylode's ephemeral runtime directory (`wayloded/`, `pty-host/`,
/// `manvi-host/serve.sock`, `agent-notify.sock`, `approval-broker.sock`).
pub fn runtime_dir() -> Option<PathBuf> {
    match resolve_category_override(
        std::env::var_os(WAYLODE_RUNTIME_DIR_ENV),
        std::env::var_os(WAYLODE_HOME_ENV),
        "runtime",
    ) {
        EnvOverride::Set(dir) => Some(dir),
        EnvOverride::Invalid => None,
        EnvOverride::Unset => platform_runtime_dir("Waylode", "waylode"),
    }
}

/// Resolves Waylode's rebuildable cache directory (turn checkpoint indexes,
/// churn stores).
///
/// Precedence (rejecting relative paths):
/// 1. `WAYLODE_CACHE_DIR`
/// 2. `<WAYLODE_HOME>/cache`
/// 3. Platform cache defaults (`~/Library/Caches/Waylode` on macOS,
///    `%LOCALAPPDATA%\Waylode\Cache` on Windows, `$XDG_CACHE_HOME/waylode` or
///    `~/.cache/waylode` on Linux).
pub fn cache_dir() -> Option<PathBuf> {
    match resolve_category_override(
        std::env::var_os(WAYLODE_CACHE_DIR_ENV),
        std::env::var_os(WAYLODE_HOME_ENV),
        "cache",
    ) {
        EnvOverride::Set(dir) => Some(dir),
        EnvOverride::Invalid => None,
        EnvOverride::Unset => platform_cache_dir("Waylode", "waylode"),
    }
}

/// Resolves Waylode's durable log directory (rotating process logs, crash
/// markers, awake handoff logs).
///
/// Precedence (rejecting relative paths):
/// 1. `WAYLODE_LOG_DIR` or legacy `GITPULSE_LOG_DIR`
/// 2. `<WAYLODE_STATE_DIR>/logs`
/// 3. `<WAYLODE_HOME>/logs`
/// 4. Platform log defaults (`~/Library/Logs/Waylode` on macOS,
///    `%LOCALAPPDATA%\Waylode\logs` on Windows, `$XDG_STATE_HOME/waylode` or
///    `~/.local/state/waylode` on Linux).
pub fn log_dir() -> Option<PathBuf> {
    match read_abs_override(var_os_compat(WAYLODE_LOG_DIR_ENV, LEGACY_LOG_DIR_ENV)) {
        EnvOverride::Set(dir) => return Some(dir),
        EnvOverride::Invalid => return None,
        EnvOverride::Unset => {}
    }
    match read_abs_override(std::env::var_os(WAYLODE_STATE_DIR_ENV)) {
        EnvOverride::Set(state) => return Some(state.join("logs")),
        EnvOverride::Invalid => return None,
        EnvOverride::Unset => {}
    }
    match read_abs_override(std::env::var_os(WAYLODE_HOME_ENV)) {
        EnvOverride::Set(home) => Some(home.join("logs")),
        EnvOverride::Invalid => None,
        EnvOverride::Unset => platform_log_dir("Waylode", "waylode"),
    }
}

/// The folders under [`state_dir`] that hold the records of each repository.
pub const CAMPAIGN_RECORDS: &str = "campaigns";
pub const RESTACK_RECORDS: &str = "restacks";

/// `<state_dir>/<kind>/<key of the repository>`: where the records of `kind` for the
/// repository with this shared Git directory are, out of reach of a contained agent.
///
/// The one owner of the key: SHA-256 of the canonical path. A folder that cannot be
/// resolved is an error, because a key made from another spelling of it would name an
/// empty folder, and records that are there would look as if they were gone. A repository
/// that is moved on disk gets a new key.
pub(crate) fn repo_records_dir(kind: &str, git_common_dir: &Path) -> Result<PathBuf, String> {
    let state = state_dir().ok_or(
        "Waylode has no state directory for its records; set HOME or WAYLODE_STATE_DIR to a full path",
    )?;
    repo_records_dir_in(&state, kind, git_common_dir)
}

/// `<state_dir>/<kind>/<key of the repository>` for an explicit `state_dir`, keyed by
/// the SHA-256 of `git_common_dir`'s canonical path. Used by workspace migration and
/// pack callers that target a specific profile directory.
pub fn repo_records_dir_in(
    state_dir: &Path,
    kind: &str,
    git_common_dir: &Path,
) -> Result<PathBuf, String> {
    let canonical = crate::engine::process::canonicalize_plain(git_common_dir)
        .map_err(|e| format!("cannot resolve {}: {e}", git_common_dir.display()))?;
    Ok(repo_records_dir_lexical_in(state_dir, kind, &canonical))
}

/// `<state_dir>/<kind>/<key of the repository>` for an explicit `state_dir`, keyed by
/// the SHA-256 of `git_common_dir` lexically without touching the filesystem.
///
/// Used by workspace rebinding so it can locate saved records under the old repository
/// key even after `old_root` has already been moved or removed from disk.
pub fn repo_records_dir_lexical_in(state_dir: &Path, kind: &str, git_common_dir: &Path) -> PathBuf {
    let plain = match git_common_dir.to_str() {
        Some(text) => PathBuf::from(crate::engine::process::plain_path_text(text)),
        None => git_common_dir.to_path_buf(),
    };
    let key = Sha256::digest(plain.as_os_str().as_encoded_bytes());
    state_dir
        .join(kind)
        .join(waylode_protocol::canonical::hex_encode(&key))
}

/// Where the locks live that let one process at a time own a profile: the
/// app's, the daemon's and the terminal host's.
///
/// On Linux `<state_dir>/run`, never [`runtime_dir`]: that follows
/// `XDG_RUNTIME_DIR`, which a desktop session sets and a cron job or `su` does
/// not, so one person's two starts would each lock a file of their own and both
/// own the profile. Elsewhere it is [`runtime_dir`], which is one folder there.
pub fn lock_dir() -> Option<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        runtime_dir()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        state_dir().map(|state| state.join(LOCKS))
    }
}

/// The folder under [`state_dir`] that [`lock_dir`] names on Linux.
pub(crate) const LOCKS: &str = "run";

/// The folders to look in for the lock of whoever owns `dir`: first the one the
/// lock is taken in, then where a build from before [`lock_dir`] may still hold
/// it, `dir` itself and the settings folder (0.2.0-beta.2). `own` is what `dir` is in the person's own profile and
/// `name` its folder there; any other `dir` (a test's, one named on a command
/// line) keeps its lock inside, and so does every `dir` on macOS and Windows.
pub(crate) fn owner_lock_dirs(dir: &Path, own: Option<PathBuf>, name: &str) -> Vec<PathBuf> {
    let one_folder = cfg!(any(target_os = "macos", target_os = "windows"));
    let locks = (!one_folder).then(lock_dir).flatten();
    owner_lock_dirs_in(dir, own, locks, config_dir(), name)
}

fn owner_lock_dirs_in(
    dir: &Path,
    own: Option<PathBuf>,
    locks: Option<PathBuf>,
    settings: Option<PathBuf>,
    name: &str,
) -> Vec<PathBuf> {
    let (Some(_), Some(locks)) = (own.filter(|own| same_folder(own, dir)), locks) else {
        return vec![dir.to_path_buf()];
    };
    let named = |folder: PathBuf| match name {
        "" => folder,
        name => folder.join(name),
    };
    let mut dirs = vec![named(locks)];
    for earlier in [Some(dir.to_path_buf()), settings.map(named)]
        .into_iter()
        .flatten()
    {
        push_folder(&mut dirs, earlier);
    }
    dirs
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// Adds `dir` unless it is one of `dirs` already, however it is spelled.
pub(crate) fn push_folder(dirs: &mut Vec<PathBuf>, dir: PathBuf) {
    if !dirs.iter().any(|known| same_folder(known, &dir)) {
        dirs.push(dir);
    }
}

impl PathLayout {
    /// Resolves all five roots from the current process environment.
    pub fn resolve() -> Option<Self> {
        Some(Self {
            config_dir: config_dir()?,
            state_dir: state_dir()?,
            runtime_dir: runtime_dir()?,
            cache_dir: cache_dir()?,
            log_dir: log_dir()?,
        })
    }

    /// Returns a validated Unix socket path under [`Self::runtime_dir`],
    /// shortening with a warning if the candidate exceeds the OS `sun_path` limit.
    pub fn socket_path(&self, rel: &str) -> PathBuf {
        validated_socket_path_in(&self.runtime_dir, rel)
    }
}

/// Validates that `path` fits inside the OS `sockaddr_un.sun_path` limit.
pub fn validate_socket_path(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let len = path.as_os_str().len();
        if len > MAX_UNIX_SOCKET_PATH_BYTES {
            return Err(format!(
                "Unix socket path {} is {len} bytes, exceeding the {MAX_UNIX_SOCKET_PATH_BYTES}-byte OS sun_path limit",
                path.display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Returns a validated Unix socket path for `rel` inside [`runtime_dir`],
/// warning and shortening deterministically when a deep custom
/// `WAYLODE_RUNTIME_DIR` would exceed the OS `sun_path` limit.
pub fn runtime_socket_path(rel: &str) -> Option<PathBuf> {
    let dir = runtime_dir()?;
    Some(validated_socket_path_in(&dir, rel))
}

/// Returns a validated subdirectory inside [`runtime_dir`] that leaves at least
/// `max_leaf_bytes` for socket filenames beneath it, warning and shortening
/// deterministically if needed.
pub fn runtime_subdir_validated(rel: &str, max_leaf_bytes: usize) -> Option<PathBuf> {
    let dir = runtime_dir()?;
    Some(validated_runtime_subdir_in(&dir, rel, max_leaf_bytes))
}

fn short_path_hash(input: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn validated_socket_path_in(runtime_root: &Path, rel: &str) -> PathBuf {
    let candidate = runtime_root.join(rel);
    if validate_socket_path(&candidate).is_ok() {
        return candidate;
    }
    let hash = short_path_hash(&candidate);
    let in_runtime = runtime_root.join(format!("s-{hash}.sock"));
    if validate_socket_path(&in_runtime).is_ok() {
        log::warn!(
            target: "path_layout",
            "socket path {} exceeds {MAX_UNIX_SOCKET_PATH_BYTES}-byte sun_path limit; shortening to {}",
            candidate.display(),
            in_runtime.display()
        );
        return in_runtime;
    }
    let fallback = std::env::temp_dir().join(format!("wl-{hash}.sock"));
    log::warn!(
        target: "path_layout",
        "socket path {} exceeds {MAX_UNIX_SOCKET_PATH_BYTES}-byte sun_path limit; using short fallback {}",
        candidate.display(),
        fallback.display()
    );
    fallback
}

pub(crate) fn validated_runtime_subdir_in(
    runtime_root: &Path,
    rel: &str,
    max_leaf_bytes: usize,
) -> PathBuf {
    let candidate = runtime_root.join(rel);
    #[cfg(unix)]
    {
        let total = candidate.as_os_str().len() + 1 + max_leaf_bytes;
        if total > MAX_UNIX_SOCKET_PATH_BYTES {
            let hash = short_path_hash(&candidate);
            let in_runtime = runtime_root.join(format!("r-{hash}"));
            if in_runtime.as_os_str().len() + 1 + max_leaf_bytes <= MAX_UNIX_SOCKET_PATH_BYTES {
                log::warn!(
                    target: "path_layout",
                    "runtime subdir {} leaves insufficient room for {max_leaf_bytes}-byte socket under {MAX_UNIX_SOCKET_PATH_BYTES}-byte limit; shortening to {}",
                    candidate.display(),
                    in_runtime.display()
                );
                return in_runtime;
            }
            let fallback = std::env::temp_dir().join(format!("wl-{hash}"));
            log::warn!(
                target: "path_layout",
                "runtime subdir {} leaves insufficient room for {max_leaf_bytes}-byte socket under {MAX_UNIX_SOCKET_PATH_BYTES}-byte limit; using short fallback {}",
                candidate.display(),
                fallback.display()
            );
            return fallback;
        }
    }
    #[cfg(not(unix))]
    let _ = max_leaf_bytes;
    candidate
}

/// Resolves a channel-scoped profile state directory (`<state_dir>/<channel>`).
pub fn channel_state_dir(channel: &str) -> Option<PathBuf> {
    Some(state_dir()?.join(channel))
}

/// Resolves a durable state file or directory `name` inside the given channel
/// subdirectory (`<state_dir>/<channel>/<name>`), isolating edition databases
/// (`oss/` vs `labs/`).
pub fn resolve_channel_state_entry(channel: &str, name: &str) -> Option<PathBuf> {
    Some(channel_state_dir(channel)?.join(name))
}

/// Resolves a durable state file or directory `name` inside [`state_dir`].
///
/// On Linux when no `WAYLODE_*` override is active and `state_dir != config_dir`,
/// if `state_dir/name` does not yet exist while legacy `config_dir/name` exists,
/// this migrates the entry cleanly into `state_dir` (including SQLite `-wal` and
/// `-shm` companion files when `name` ends with `.sqlite`) or falls back to
/// reading `config_dir/name` if migration cannot write.
pub fn resolve_state_entry(name: &str) -> Option<PathBuf> {
    let state = state_dir()?;
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if !any_override_active() {
            if let Some(config) = config_dir() {
                if config != state {
                    return Some(migrate_or_fallback_state_entry(&config, &state, name));
                }
            }
        }
    }
    Some(state.join(name))
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
pub(crate) fn migrate_or_fallback_state_entry(
    legacy_config_dir: &Path,
    state_dir: &Path,
    name: &str,
) -> PathBuf {
    let target = state_dir.join(name);
    if target.exists() {
        return target;
    }
    let legacy = legacy_config_dir.join(name);
    if !legacy.exists() {
        return target;
    }
    if let Err(err) = ensure_private_dir(state_dir) {
        log::warn!(
            target: "path_layout",
            "cannot create state dir {} for migrating {}: {err}; falling back to {}",
            state_dir.display(),
            name,
            legacy.display()
        );
        return legacy;
    }
    if let Err(err) = move_path_with_fallback(&legacy, &target) {
        log::warn!(
            target: "path_layout",
            "cannot migrate {} from {} to {}: {err}; falling back to legacy path",
            name,
            legacy.display(),
            target.display()
        );
        return legacy;
    }
    // Keep SQLite WAL/SHM companion files alongside the moved database.
    if name.ends_with(".sqlite") {
        for suffix in ["-wal", "-shm"] {
            let companion_name = format!("{name}{suffix}");
            let legacy_comp = legacy_config_dir.join(&companion_name);
            let target_comp = state_dir.join(&companion_name);
            if legacy_comp.exists() && !target_comp.exists() {
                if let Err(err) = move_path_with_fallback(&legacy_comp, &target_comp) {
                    log::warn!(
                        target: "path_layout",
                        "cannot migrate SQLite companion {}: {err}",
                        companion_name
                    );
                }
            }
        }
    }
    target
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn move_path_with_fallback(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            // Cross-device rename (EXDEV) fallback: copy then remove source.
            let meta = fs::symlink_metadata(src)?;
            if meta.file_type().is_symlink() {
                return Err(rename_err);
            }
            if meta.is_dir() {
                copy_dir_recursive(src, dst)?;
                fs::remove_dir_all(src)?;
            } else {
                fs::copy(src, dst)?;
                fs::remove_file(src)?;
            }
            Ok(())
        }
    }
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env::{bind_env, env_serial};

    #[test]
    fn an_xdg_folder_counts_as_moved_when_it_is_not_the_usual_one() {
        #[cfg(unix)]
        let (home, elsewhere) = ("/home/a", "/tmp/x");
        #[cfg(windows)]
        let (home, elsewhere) = (r"C:\Users\a", r"C:\x");
        let usual = Path::new(home).join(".config").into_os_string();
        let moved = |named: Option<OsString>| {
            xdg_is_elsewhere(named, Some(OsString::from(home)), ".config")
        };
        assert!(moved(Some(elsewhere.into())));
        for unmoved in [None, Some(usual), Some("".into()), Some("relative".into())] {
            assert!(!moved(unmoved.clone()), "{unmoved:?}");
        }
        assert!(xdg_is_elsewhere(Some(elsewhere.into()), None, ".config"));
    }

    #[test]
    fn precedence_category_overrides_win_over_waylode_home() {
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let wl_home = root.path().join("wl-home");
        let wl_cfg = root.path().join("custom-cfg");
        let wl_state = root.path().join("custom-state");
        let wl_run = root.path().join("custom-run");
        let wl_cache = root.path().join("custom-cache");
        let wl_logs = root.path().join("custom-logs");
        let gp_logs = root.path().join("legacy-logs");

        {
            let _env = bind_env(&serial)
                .set(WAYLODE_HOME_ENV, &wl_home)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .remove(WAYLODE_CACHE_DIR_ENV)
                .remove(WAYLODE_LOG_DIR_ENV)
                .remove(LEGACY_LOG_DIR_ENV);
            let layout = PathLayout::resolve().expect("layout from WAYLODE_HOME");
            assert_eq!(layout.config_dir, wl_home.join("config"));
            assert_eq!(layout.state_dir, wl_home.join("state"));
            assert_eq!(layout.runtime_dir, wl_home.join("runtime"));
            assert_eq!(layout.cache_dir, wl_home.join("cache"));
            assert_eq!(layout.log_dir, wl_home.join("logs"));
            assert!(any_override_active());
        }

        // WAYLODE_STATE_DIR wins over WAYLODE_HOME for log_dir (<state>/logs).
        {
            let _env = bind_env(&serial)
                .set(WAYLODE_HOME_ENV, &wl_home)
                .set(WAYLODE_STATE_DIR_ENV, &wl_state)
                .remove(WAYLODE_LOG_DIR_ENV)
                .remove(LEGACY_LOG_DIR_ENV);
            assert_eq!(log_dir(), Some(wl_state.join("logs")));
        }

        // GITPULSE_LOG_DIR wins over WAYLODE_STATE_DIR and WAYLODE_HOME.
        {
            let _env = bind_env(&serial)
                .set(WAYLODE_HOME_ENV, &wl_home)
                .set(WAYLODE_STATE_DIR_ENV, &wl_state)
                .remove(WAYLODE_LOG_DIR_ENV)
                .set(LEGACY_LOG_DIR_ENV, &gp_logs);
            assert_eq!(log_dir(), Some(gp_logs.clone()));
            assert!(any_override_active());
        }

        {
            let _env = bind_env(&serial)
                .set(WAYLODE_HOME_ENV, &wl_home)
                .set(WAYLODE_CONFIG_DIR_ENV, &wl_cfg)
                .set(WAYLODE_STATE_DIR_ENV, &wl_state)
                .set(WAYLODE_RUNTIME_DIR_ENV, &wl_run)
                .set(WAYLODE_CACHE_DIR_ENV, &wl_cache)
                .set(WAYLODE_LOG_DIR_ENV, &wl_logs)
                .set(LEGACY_LOG_DIR_ENV, &gp_logs);
            let layout = PathLayout::resolve().expect("layout from category overrides");
            assert_eq!(layout.config_dir, wl_cfg);
            assert_eq!(layout.state_dir, wl_state);
            assert_eq!(layout.runtime_dir, wl_run);
            assert_eq!(layout.cache_dir, wl_cache);
            assert_eq!(layout.log_dir, wl_logs);
            assert!(any_override_active());
        }
    }

    #[test]
    fn relative_waylode_overrides_are_rejected() {
        let serial = env_serial();
        for var in [
            WAYLODE_HOME_ENV,
            WAYLODE_CONFIG_DIR_ENV,
            WAYLODE_STATE_DIR_ENV,
            WAYLODE_RUNTIME_DIR_ENV,
            WAYLODE_CACHE_DIR_ENV,
            WAYLODE_LOG_DIR_ENV,
            LEGACY_LOG_DIR_ENV,
        ] {
            let _env = bind_env(&serial)
                .remove(WAYLODE_HOME_ENV)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .remove(WAYLODE_CACHE_DIR_ENV)
                .remove(WAYLODE_LOG_DIR_ENV)
                .remove(LEGACY_LOG_DIR_ENV)
                .set(var, "relative/waylode/dir");
            assert_eq!(
                PathLayout::resolve(),
                None,
                "relative {var} must be rejected"
            );
            let moves_the_profile = ![
                WAYLODE_CACHE_DIR_ENV,
                WAYLODE_LOG_DIR_ENV,
                LEGACY_LOG_DIR_ENV,
            ]
            .contains(&var);
            assert_eq!(
                any_override_active(),
                moves_the_profile,
                "only a variable that moves the profile suppresses the legacy fallback: {var}"
            );
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn linux_xdg_defaults_separate_config_state_and_runtime() {
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let xdg_cfg = root.path().join("xdg-cfg");
        let xdg_state = root.path().join("xdg-state");
        let xdg_run = root.path().join("xdg-run");
        let xdg_cache = root.path().join("xdg-cache");

        {
            let _env = bind_env(&serial)
                .remove(WAYLODE_HOME_ENV)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .remove(WAYLODE_CACHE_DIR_ENV)
                .remove(WAYLODE_LOG_DIR_ENV)
                .remove(LEGACY_LOG_DIR_ENV)
                .set("XDG_CONFIG_HOME", &xdg_cfg)
                .set("XDG_STATE_HOME", &xdg_state)
                .set("XDG_RUNTIME_DIR", &xdg_run)
                .set("XDG_CACHE_HOME", &xdg_cache);
            let layout = PathLayout::resolve().expect("linux xdg layout");
            assert_eq!(layout.config_dir, xdg_cfg.join("waylode"));
            assert_eq!(layout.state_dir, xdg_state.join("waylode"));
            assert_eq!(layout.runtime_dir, xdg_run.join("waylode"));
            assert_eq!(layout.cache_dir, xdg_cache.join("waylode"));
            assert_eq!(layout.log_dir, xdg_state.join("waylode"));
        }

        // Unset XDG_RUNTIME_DIR falls back to <state_dir>/run.
        {
            let _env = bind_env(&serial)
                .remove(WAYLODE_HOME_ENV)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .remove(WAYLODE_CACHE_DIR_ENV)
                .remove(WAYLODE_LOG_DIR_ENV)
                .remove(LEGACY_LOG_DIR_ENV)
                .set("XDG_CONFIG_HOME", &xdg_cfg)
                .set("XDG_STATE_HOME", &xdg_state)
                .set("XDG_CACHE_HOME", &xdg_cache)
                .remove("XDG_RUNTIME_DIR");
            let layout = PathLayout::resolve().expect("linux xdg fallback layout");
            assert_eq!(layout.runtime_dir, xdg_state.join("waylode").join("run"));
        }
    }

    /// The folders on macOS and Windows, spelled out: what an installed app
    /// finds there must not move.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn the_macos_and_windows_folders_are_the_ones_they_always_were() {
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let _env = bind_env(&serial)
            .remove(WAYLODE_HOME_ENV)
            .remove(WAYLODE_CONFIG_DIR_ENV)
            .remove(WAYLODE_STATE_DIR_ENV)
            .remove(WAYLODE_RUNTIME_DIR_ENV)
            .remove(WAYLODE_CACHE_DIR_ENV)
            .remove(WAYLODE_LOG_DIR_ENV)
            .remove(LEGACY_LOG_DIR_ENV)
            .set("HOME", root.path())
            .set("APPDATA", root.path())
            .set("LOCALAPPDATA", root.path())
            .set("XDG_CONFIG_HOME", root.path().join("ignored"))
            .set("XDG_STATE_HOME", root.path().join("ignored"))
            .set("XDG_CACHE_HOME", root.path().join("ignored"))
            .set("XDG_RUNTIME_DIR", root.path().join("ignored"));
        let base = if cfg!(target_os = "macos") {
            root.path().join("Library").join("Application Support")
        } else {
            root.path().to_path_buf()
        };
        let profile = base.join("Waylode");
        for dir in [config_dir(), state_dir(), runtime_dir(), lock_dir()] {
            assert_eq!(dir.as_deref(), Some(profile.as_path()));
        }
        let expected_cache = if cfg!(target_os = "macos") {
            root.path().join("Library").join("Caches").join("Waylode")
        } else {
            root.path().join("Waylode").join("Cache")
        };
        let expected_logs = if cfg!(target_os = "macos") {
            root.path().join("Library").join("Logs").join("Waylode")
        } else {
            root.path().join("Waylode").join("logs")
        };
        assert_eq!(cache_dir().as_deref(), Some(expected_cache.as_path()));
        assert_eq!(log_dir().as_deref(), Some(expected_logs.as_path()));
        assert_eq!(
            crate::tool_config::legacy_config_dir(),
            Some(base.join("GitPulse"))
        );
        assert_eq!(
            crate::daemon_lock::default_dirs(),
            [profile.join("wayloded")]
        );
        assert_eq!(owner_lock_dirs(&profile, runtime_dir(), ""), [profile]);
    }

    /// The lock of the person's own profile has one place, however `dir` is
    /// spelled and wherever the sockets go; a folder of someone's own keeps it.
    #[test]
    fn an_owner_lock_has_one_place_and_the_earlier_ones_are_still_looked_in() {
        let root = tempfile::tempdir().expect("tempdir");
        let (run, state) = (root.path().join("run"), root.path().join("state/run"));
        let settings = root.path().join("config");
        let dirs = |dir: &Path, own: &Path, name: &str| {
            owner_lock_dirs_in(
                dir,
                Some(own.to_path_buf()),
                Some(state.clone()),
                Some(settings.clone()),
                name,
            )
        };
        assert_eq!(
            dirs(&run, &run, ""),
            [state.clone(), run.clone(), settings.clone()]
        );
        let hosts = run.join("pty-host");
        assert_eq!(
            dirs(&hosts, &hosts, "pty-host"),
            [
                state.join("pty-host"),
                hosts.clone(),
                settings.join("pty-host")
            ]
        );
        // Sockets and locks in one folder, as without XDG_RUNTIME_DIR.
        assert_eq!(dirs(&state, &state, ""), [state.clone(), settings.clone()]);
        // Not the person's own profile.
        let other = root.path().join("other");
        assert_eq!(dirs(&other, &run, ""), std::slice::from_ref(&other));
        assert_eq!(
            owner_lock_dirs_in(
                &other,
                None,
                Some(state.clone()),
                Some(settings.clone()),
                ""
            ),
            [other]
        );
        #[cfg(unix)]
        {
            fs::create_dir_all(&run).unwrap();
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&run, &link).unwrap();
            assert_eq!(dirs(&link, &run, "")[0], state);
        }
    }

    /// Two starts of one person, from the desktop and from a cron job: the
    /// sockets are in different folders, the locks are not.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn a_second_start_without_the_runtime_variable_is_refused() {
        use crate::daemon_lock::{acquire_in, Acquire};
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let desktop_run = root.path().join("run-user");
        let bind = || {
            bind_env(&serial)
                .remove(WAYLODE_HOME_ENV)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .set("HOME", root.path())
                .set("XDG_CONFIG_HOME", root.path().join(".config"))
                .set("XDG_STATE_HOME", root.path().join(".local/state"))
        };
        let places = || {
            [
                (crate::daemon_lock::default_dirs(), "wayloded.lock"),
                (
                    owner_lock_dirs(&runtime_dir().unwrap(), runtime_dir(), ""),
                    "instance.lock",
                ),
                (
                    crate::terminal::host::lock_dirs(
                        &crate::terminal::host::default_dir().unwrap(),
                    ),
                    "ptyd.lock",
                ),
            ]
        };
        let (desktop, sockets) = {
            let _env = bind().set("XDG_RUNTIME_DIR", &desktop_run);
            (places(), runtime_dir())
        };
        let _env = bind().remove("XDG_RUNTIME_DIR");
        assert_ne!(sockets, runtime_dir(), "the sockets do move");
        for ((first, file), (second, _)) in desktop.into_iter().zip(places()) {
            let held = acquire_in(&first, file, "1");
            assert!(matches!(held, Acquire::Held(_)), "{file}: {held:?}");
            let refused = acquire_in(&second, file, "1");
            assert!(
                matches!(refused, Acquire::Occupied(_)),
                "{file}: {refused:?}"
            );
            drop(held);
            assert!(matches!(acquire_in(&second, file, "1"), Acquire::Held(_)));
        }
    }

    /// 0.2.0-beta.2 has its locks in the settings folder.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn an_owner_with_its_lock_in_the_settings_folder_is_not_started_beside() {
        use crate::daemon_lock::{acquire_in, acquire_named, Acquire};
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let _env = bind_env(&serial)
            .remove(WAYLODE_HOME_ENV)
            .remove(WAYLODE_CONFIG_DIR_ENV)
            .remove(WAYLODE_STATE_DIR_ENV)
            .remove(WAYLODE_RUNTIME_DIR_ENV)
            .set("HOME", root.path())
            .set("XDG_CONFIG_HOME", root.path().join(".config"))
            .set("XDG_STATE_HOME", root.path().join(".local/state"))
            .set("XDG_RUNTIME_DIR", root.path().join("run-user"));
        let settings = root.path().join(".config/waylode");
        for (dirs, folder, file) in [
            (
                owner_lock_dirs(&runtime_dir().unwrap(), runtime_dir(), ""),
                settings.clone(),
                "instance.lock",
            ),
            (
                crate::daemon_lock::default_dirs(),
                settings.join("wayloded"),
                "wayloded.lock",
            ),
        ] {
            let held = acquire_named(&folder, file, "0.2.0-beta.2");
            assert!(matches!(held, Acquire::Held(_)), "{file}: {held:?}");
            let refused = acquire_in(&dirs, file, "1");
            assert!(
                matches!(&refused, Acquire::Occupied(owner)
                    if owner.version.as_deref() == Some("0.2.0-beta.2")),
                "{file}: {refused:?}"
            );
            // The file stays behind when its owner goes, and refuses nobody.
            drop(held);
            assert!(folder.join(file).exists());
            assert!(matches!(acquire_in(&dirs, file, "1"), Acquire::Held(_)));
        }

        // A terminal host there shares nothing with this version's: both may run.
        let hosts = settings.join("pty-host");
        let _earlier = acquire_named(&hosts, "ptyd.lock", "0.2.0-beta.2");
        let own = crate::terminal::host::default_dir().unwrap();
        let ours = acquire_in(&crate::terminal::host::lock_dirs(&own), "ptyd.lock", "1");
        assert!(matches!(ours, Acquire::Held(_)), "{ours:?}");
        assert_eq!(crate::terminal::host::earlier_dirs().dirs[0], hosts);
    }

    #[test]
    fn migrate_or_fallback_moves_sqlite_with_wal_and_trust_dir() {
        let root = tempfile::tempdir().expect("tempdir");
        let legacy_cfg = root.path().join("cfg");
        let state = root.path().join("state");
        fs::create_dir_all(legacy_cfg.join("repository-trust-v1")).unwrap();
        fs::write(legacy_cfg.join("workbench.sqlite"), b"db").unwrap();
        fs::write(legacy_cfg.join("workbench.sqlite-wal"), b"wal").unwrap();
        fs::write(
            legacy_cfg.join("repository-trust-v1").join("repo.json"),
            b"{}",
        )
        .unwrap();

        let db = migrate_or_fallback_state_entry(&legacy_cfg, &state, "workbench.sqlite");
        assert_eq!(db, state.join("workbench.sqlite"));
        assert_eq!(fs::read(&db).unwrap(), b"db");
        assert_eq!(
            fs::read(state.join("workbench.sqlite-wal")).unwrap(),
            b"wal"
        );
        assert!(!legacy_cfg.join("workbench.sqlite").exists());

        let trust = migrate_or_fallback_state_entry(&legacy_cfg, &state, "repository-trust-v1");
        assert_eq!(trust, state.join("repository-trust-v1"));
        assert_eq!(fs::read(trust.join("repo.json")).unwrap(), b"{}");
        assert!(!legacy_cfg.join("repository-trust-v1").exists());
    }

    #[cfg(unix)]
    #[test]
    fn socket_path_shortens_when_exceeding_os_sun_path_limit() {
        let deep = PathBuf::from(format!("/tmp/{}", "a".repeat(120)));
        let sock = validated_socket_path_in(&deep, "agent-notify.sock");
        assert!(
            validate_socket_path(&sock).is_ok(),
            "shortened socket path {} must fit under sun_path limit",
            sock.display()
        );
        assert!(sock.to_string_lossy().ends_with(".sock"));

        let short = PathBuf::from("/tmp/wl-ok");
        let normal = validated_socket_path_in(&short, "agent-notify.sock");
        assert_eq!(normal, short.join("agent-notify.sock"));
    }

    #[test]
    fn a_repository_has_one_records_folder_and_an_unknown_one_has_none() {
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let state = root.path().join("state");
        let common = root.path().join("repo/.git");
        fs::create_dir_all(&common).unwrap();
        let env = bind_env(&serial)
            .remove(WAYLODE_HOME_ENV)
            .set(WAYLODE_STATE_DIR_ENV, &state);

        let campaigns = repo_records_dir(CAMPAIGN_RECORDS, &common).unwrap();
        assert_eq!(campaigns.parent(), Some(state.join("campaigns").as_path()));
        let spelled = root.path().join("repo/../repo/.git");
        assert_eq!(
            repo_records_dir(CAMPAIGN_RECORDS, &spelled).as_deref(),
            Ok(campaigns.as_path())
        );
        let restacks = repo_records_dir(RESTACK_RECORDS, &common).unwrap();
        assert_eq!(restacks.file_name(), campaigns.file_name());
        // Not a key made from the spelling, whose folder would be empty.
        let error = repo_records_dir(CAMPAIGN_RECORDS, &root.path().join("gone")).unwrap_err();
        assert!(error.contains("cannot resolve"), "{error}");

        let _env = env.set(WAYLODE_STATE_DIR_ENV, "relative/state");
        let error = repo_records_dir(CAMPAIGN_RECORDS, &common).unwrap_err();
        assert!(error.contains("state directory"), "{error}");
    }

    #[test]
    fn channel_state_entry_isolates_oss_profile_under_oss_subdir() {
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let wl_state = root.path().join("state");
        let _env = bind_env(&serial)
            .remove(WAYLODE_HOME_ENV)
            .set(WAYLODE_STATE_DIR_ENV, &wl_state);

        assert_eq!(ACTIVE_CHANNEL, CHANNEL_OSS);
        let db = resolve_channel_state_entry(ACTIVE_CHANNEL, "workbench.sqlite")
            .expect("channel db path");
        assert_eq!(db, wl_state.join("oss").join("workbench.sqlite"));
    }
}
