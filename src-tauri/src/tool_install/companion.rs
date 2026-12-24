// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared, read-only companion binary resolver for Waylode suite binaries.
//!
//! Enforces a single deterministic precedence order across all runtime locators
//! (`devmap`, `manvi`, `dcgrep`, `dcstore`, `dcverify`, `devcouncil`, and
//! `wl doctor`) without mutating the filesystem:
//!
//! 1. Explicit per-tool environment override (fails closed if missing or not executable).
//! 2. Saved tool configuration for managed tools (honoring disabled flags).
//! 3. `WAYLODE_BIN_DIR` when set to a non-empty **absolute** directory path.
//! 4. Current executable parent directory (`std::env::current_exe().parent()`).
//! 5. Passive app-owned bin directory (`tool_install::release::app_bin_dir_path()`).
//! 6. `PATH` and GUI fallback directories (`engine::process::find_external_tool`).

use crate::engine::process;
use crate::tool_config;
use crate::tool_install::release::app_bin_dir_path;
use crate::tool_install::ExternalTool;
use std::path::{Path, PathBuf};

/// Environment variable pointing to a relocated Waylode suite bin directory.
/// Relative paths are ignored so an untrusted working directory cannot hijack
/// sibling binary resolution.
pub const WAYLODE_BIN_DIR_ENV: &str = "WAYLODE_BIN_DIR";

/// Canonical environment variable pointing to the static Linux `manvi-proxy-bridge` binary.
pub const MANVI_PROXY_BRIDGE_BINARY_ENV: &str = "MANVI_PROXY_BRIDGE_BINARY";

/// Legacy/compatibility alias for [`MANVI_PROXY_BRIDGE_BINARY_ENV`].
pub const MANVI_PROXY_BRIDGE_BIN_ENV: &str = "MANVI_PROXY_BRIDGE_BIN";

/// Explicit override environment variables for `manvi-proxy-bridge` in canonical precedence order.
pub const MANVI_PROXY_BRIDGE_ENVS: &[&str] =
    &[MANVI_PROXY_BRIDGE_BINARY_ENV, MANVI_PROXY_BRIDGE_BIN_ENV];

/// How the Linux `manvi-proxy-bridge` helper binary was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyBridgeSource {
    ExplicitEnv,
    ManviSibling,
    WaylodeBinDir,
}

/// A resolved `manvi-proxy-bridge` binary and which precedence rung satisfied it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProxyBridge {
    pub path: String,
    pub source: ProxyBridgeSource,
}

/// Failure modes for resolving the Linux `manvi-proxy-bridge` helper binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyBridgeResolveError {
    /// An explicit override env var was set, but its target is relative,
    /// missing, or not executable. Callers must fail closed.
    InvalidExplicitEnv(CompanionResolveError),
    /// A candidate file was found on disk but is not executable.
    NotExecutable { path: String },
    /// No bridge binary was found beside `manvi` or in `WAYLODE_BIN_DIR`.
    NotFound { searched_dir: Option<String> },
}

/// How a companion binary was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionSource {
    ExplicitEnv,
    SavedConfig,
    WaylodeBinDir,
    CurrentExeDir,
    AppBinDir,
    PathSearch,
}

/// A resolved companion binary and which precedence rung satisfied it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCompanion {
    pub path: String,
    pub source: CompanionSource,
}

/// Failure modes for companion binary resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompanionResolveError {
    /// An explicit per-tool environment variable was set, but its target does
    /// not exist or is not an executable file. Callers must fail closed.
    InvalidExplicitEnv {
        var: String,
        value: String,
        message: String,
    },
    /// A managed tool is explicitly disabled in Waylode settings.
    Disabled(ExternalTool),
    /// The companion binary was not found in any search rung.
    NotFound { bin_name: String },
}

impl CompanionResolveError {
    pub fn into_message(self) -> String {
        match self {
            Self::InvalidExplicitEnv { message, .. } => message,
            Self::Disabled(tool) => format!("{} is disabled in Waylode settings", tool.as_str()),
            Self::NotFound { bin_name } => format!("{bin_name} is not installed"),
        }
    }
}

/// Query describing how to locate a Waylode suite companion binary.
#[derive(Debug, Clone, Copy)]
pub struct CompanionQuery<'a> {
    /// Bare binary name (without `.exe`), e.g. `"devmap"`, `"manvi"`, `"dcstore"`.
    pub bin_name: &'a str,
    /// Explicit per-tool environment variable names in precedence order.
    /// First non-empty value wins and fails closed if missing or not executable.
    pub explicit_envs: &'a [&'a str],
    /// Managed tool identity, when saved config and disabled flags apply.
    pub managed: Option<ExternalTool>,
}

/// Returns the first non-empty environment variable value from `vars`.
pub fn first_nonempty_env(vars: &[&str]) -> Option<(&'static str, String)> {
    // Callers pass static slices; return the matched name via lookup.
    for &key in vars {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                // Leak-free: we only need the key string in error formatting.
                return Some((intern_env_name(key), val));
            }
        }
    }
    None
}

fn intern_env_name(key: &str) -> &'static str {
    match key {
        "WAYLODE_DEVMAP_BIN" => "WAYLODE_DEVMAP_BIN",
        "GITPULSE_DEVMAP_BIN" => "GITPULSE_DEVMAP_BIN",
        "WAYLODE_MANVI_BIN" => "WAYLODE_MANVI_BIN",
        "GITPULSE_MANVI_BIN" => "GITPULSE_MANVI_BIN",
        "WAYLODE_DCGREP_BIN" => "WAYLODE_DCGREP_BIN",
        "GITPULSE_DCGREP_BIN" => "GITPULSE_DCGREP_BIN",
        "WAYLODE_WORKTREE_BIN" => "WAYLODE_WORKTREE_BIN",
        "MANVI_PROXY_BRIDGE_BIN" => "MANVI_PROXY_BRIDGE_BIN",
        "MANVI_PROXY_BRIDGE_BINARY" => "MANVI_PROXY_BRIDGE_BINARY",
        _ => "WAYLODE_BIN",
    }
}

/// Validates an explicit per-tool binary override path, failing closed if the
/// target does not exist or is not an executable file.
pub fn validate_explicit_binary(
    var: &str,
    explicit: &str,
) -> Result<String, CompanionResolveError> {
    let path = PathBuf::from(explicit);
    if !path.is_file() {
        return Err(CompanionResolveError::InvalidExplicitEnv {
            var: var.to_string(),
            value: explicit.to_string(),
            message: format!("{var} is set to {explicit}, but that path is not a file"),
        });
    }
    if !process::is_executable_file(&path) {
        return Err(CompanionResolveError::InvalidExplicitEnv {
            var: var.to_string(),
            value: explicit.to_string(),
            message: format!("{var} is set to {explicit}, but that file is not executable"),
        });
    }
    Ok(explicit.to_string())
}

/// Checks `explicit_envs` in precedence order. Returns:
/// - `Ok(Some(resolved))` if an explicit override is set and valid/executable,
/// - `Err(InvalidExplicitEnv)` if an explicit override is set but missing or not executable,
/// - `Ok(None)` if no explicit override is set.
pub fn check_explicit_env(
    explicit_envs: &[&str],
) -> Result<Option<ResolvedCompanion>, CompanionResolveError> {
    for &key in explicit_envs {
        if let Ok(explicit) = std::env::var(key) {
            if !explicit.is_empty() {
                let path = validate_explicit_binary(key, &explicit)?;
                return Ok(Some(ResolvedCompanion {
                    path,
                    source: CompanionSource::ExplicitEnv,
                }));
            }
        }
    }
    Ok(None)
}

/// Reads `WAYLODE_BIN_DIR` if set to a non-empty **absolute** directory path.
/// Relative paths (such as `.` or `./bin`) are rejected and return `None` so an
/// untrusted working directory can never hijack sibling resolution.
pub fn waylode_bin_dir() -> Option<PathBuf> {
    let raw = std::env::var_os(WAYLODE_BIN_DIR_ENV)?;
    if raw.is_empty() {
        return None;
    }
    let dir = PathBuf::from(raw);
    dir.is_absolute().then_some(dir)
}

/// Passive search of the three suite-owned directories in precedence order:
/// 1. `WAYLODE_BIN_DIR` (absolute only)
/// 2. `current_exe_dir` (absolute only)
/// 3. `app_bin_dir_path()` (read-only; never creates directories on disk)
pub fn find_in_passive_suite_dirs(
    bin_name: &str,
    current_exe_dir: Option<&Path>,
) -> Option<ResolvedCompanion> {
    if let Some(dir) = waylode_bin_dir() {
        if let Some(found) = process::find_in_dirs(bin_name, &[dir]) {
            return Some(ResolvedCompanion {
                path: found.to_string_lossy().into_owned(),
                source: CompanionSource::WaylodeBinDir,
            });
        }
    }
    if let Some(exe_dir) = current_exe_dir.filter(|d| d.is_absolute()) {
        if let Some(found) = process::find_in_dirs(bin_name, &[exe_dir.to_path_buf()]) {
            return Some(ResolvedCompanion {
                path: found.to_string_lossy().into_owned(),
                source: CompanionSource::CurrentExeDir,
            });
        }
    }
    if let Ok(app_bin) = app_bin_dir_path() {
        if app_bin.is_absolute() {
            if let Some(found) = process::find_in_dirs(bin_name, &[app_bin]) {
                return Some(ResolvedCompanion {
                    path: found.to_string_lossy().into_owned(),
                    source: CompanionSource::AppBinDir,
                });
            }
        }
    }
    None
}

/// Searches passive suite directories (`WAYLODE_BIN_DIR`, `current_exe().parent()`,
/// `app_bin_dir_path()`) and then `PATH` + GUI fallback directories.
pub fn resolve_passive_or_path(bin_name: &str) -> Option<ResolvedCompanion> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    resolve_passive_or_path_with(bin_name, exe_dir.as_deref())
}

pub(crate) fn resolve_passive_or_path_with(
    bin_name: &str,
    current_exe_dir: Option<&Path>,
) -> Option<ResolvedCompanion> {
    if let Some(found) = find_in_passive_suite_dirs(bin_name, current_exe_dir) {
        return Some(found);
    }
    process::find_external_tool(bin_name).map(|path| ResolvedCompanion {
        path,
        source: CompanionSource::PathSearch,
    })
}

/// Resolves a Waylode suite companion binary using the canonical 6-step
/// read-only precedence order.
pub fn resolve_companion(
    query: CompanionQuery<'_>,
) -> Result<ResolvedCompanion, CompanionResolveError> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    resolve_companion_with(query, exe_dir.as_deref())
}

pub(crate) fn resolve_companion_with(
    query: CompanionQuery<'_>,
    current_exe_dir: Option<&Path>,
) -> Result<ResolvedCompanion, CompanionResolveError> {
    // 1. Explicit per-tool env override (fail closed if missing or not executable).
    if let Some(resolved) = check_explicit_env(query.explicit_envs)? {
        return Ok(resolved);
    }

    // 2. Saved tool configuration for managed tools (honoring disabled flag).
    if let Some(tool) = query.managed {
        if tool_config::is_disabled(tool) {
            return Err(CompanionResolveError::Disabled(tool));
        }
        if let Some(saved) = tool_config::saved_binary(tool) {
            return Ok(ResolvedCompanion {
                path: saved,
                source: CompanionSource::SavedConfig,
            });
        }
    }

    // 3-6. WAYLODE_BIN_DIR -> current_exe().parent() -> app_bin_dir_path() -> PATH + GUI fallbacks.
    resolve_passive_or_path_with(query.bin_name, current_exe_dir).ok_or_else(|| {
        CompanionResolveError::NotFound {
            bin_name: query.bin_name.to_string(),
        }
    })
}

/// Resolves the static Linux `manvi-proxy-bridge` helper binary using the
/// canonical precedence order shared by `wl doctor` and the `manvi serve`
/// sidecar handoff:
///
/// 1. `MANVI_PROXY_BRIDGE_BINARY` (canonical), then `MANVI_PROXY_BRIDGE_BIN`
///    (compatibility alias) — fails closed if the first non-empty variable is
///    relative, missing, or not executable, without falling through.
/// 2. Sibling next to `manvi_path` (and its canonicalized target), when
///    `manvi_path` has an absolute parent directory.
/// 3. Validated absolute `WAYLODE_BIN_DIR` (relative values are ignored).
pub fn resolve_manvi_proxy_bridge(
    manvi_path: Option<&str>,
) -> Result<ResolvedProxyBridge, ProxyBridgeResolveError> {
    for &key in MANVI_PROXY_BRIDGE_ENVS {
        if let Ok(explicit) = std::env::var(key) {
            if !explicit.is_empty() {
                if !Path::new(&explicit).is_absolute() {
                    return Err(ProxyBridgeResolveError::InvalidExplicitEnv(
                        CompanionResolveError::InvalidExplicitEnv {
                            var: key.to_string(),
                            value: explicit.clone(),
                            message: format!(
                                "{key} is set to {explicit}, but that path must be absolute"
                            ),
                        },
                    ));
                }
                let path = validate_explicit_binary(key, &explicit)
                    .map_err(ProxyBridgeResolveError::InvalidExplicitEnv)?;
                return Ok(ResolvedProxyBridge {
                    path,
                    source: ProxyBridgeSource::ExplicitEnv,
                });
            }
        }
    }

    let mut candidate_dirs: Vec<(PathBuf, ProxyBridgeSource)> = Vec::new();
    if let Some(manvi) = manvi_path {
        let manvi_pb = PathBuf::from(manvi);
        if let Some(parent) = manvi_pb.parent().filter(|p| p.is_absolute()) {
            candidate_dirs.push((parent.to_path_buf(), ProxyBridgeSource::ManviSibling));
        }
        if let Ok(real_manvi) = std::fs::canonicalize(&manvi_pb) {
            if let Some(parent) = real_manvi.parent().filter(|p| p.is_absolute()) {
                if !candidate_dirs.iter().any(|(d, _)| d == parent) {
                    candidate_dirs.push((parent.to_path_buf(), ProxyBridgeSource::ManviSibling));
                }
            }
        }
    }
    if let Some(bin_dir) = waylode_bin_dir() {
        if !candidate_dirs.iter().any(|(d, _)| d == &bin_dir) {
            candidate_dirs.push((bin_dir, ProxyBridgeSource::WaylodeBinDir));
        }
    }

    let mut candidate_names: Vec<&str> = Vec::with_capacity(2);
    if cfg!(target_arch = "x86_64") {
        candidate_names.push("manvi-proxy-bridge-linux-amd64");
    } else if cfg!(target_arch = "aarch64") {
        candidate_names.push("manvi-proxy-bridge-linux-arm64");
    }
    candidate_names.push("manvi-proxy-bridge");

    let mut non_exec_found: Option<PathBuf> = None;
    for (dir, source) in &candidate_dirs {
        for name in &candidate_names {
            let cand = dir.join(name);
            if process::is_executable_file(&cand) {
                return Ok(ResolvedProxyBridge {
                    path: cand.to_string_lossy().into_owned(),
                    source: *source,
                });
            }
            if non_exec_found.is_none() && cand.is_file() {
                non_exec_found = Some(cand);
            }
        }
    }

    if let Some(non_exec) = non_exec_found {
        return Err(ProxyBridgeResolveError::NotExecutable {
            path: non_exec.to_string_lossy().into_owned(),
        });
    }

    Err(ProxyBridgeResolveError::NotFound {
        searched_dir: candidate_dirs.first().map(|(d, _)| d.display().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_exec(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).expect("create dir");
        let file = dir.join(name);
        fs::write(&file, "#!/bin/sh\nexit 0\n").expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&file).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&file, perms).expect("chmod");
        }
        file
    }

    #[test]
    fn enforces_six_step_precedence_order() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");

        let explicit_dir = tmp.path().join("1-explicit");
        let saved_dir = tmp.path().join("2-saved");
        let waylode_bin = tmp.path().join("3-waylode-bin");
        let exe_dir = tmp.path().join("4-exe-dir");
        let cfg_root = tmp.path().join("5-cfg");
        let app_bin = cfg_root.join("bin");
        let path_dir = tmp.path().join("6-path");

        let bin_name = "devmap";
        let explicit_bin = write_exec(&explicit_dir, bin_name);
        let saved_bin = write_exec(&saved_dir, bin_name);
        let waylode_bin_file = write_exec(&waylode_bin, bin_name);
        let exe_bin_file = write_exec(&exe_dir, bin_name);
        let app_bin_file = write_exec(&app_bin, bin_name);
        let path_bin_file = write_exec(&path_dir, bin_name);

        let cfg_file = cfg_root.join("tools.json");
        fs::write(
            &cfg_file,
            serde_json::json!({
                "version": crate::tool_config::CONFIG_VERSION,
                "devmap": { "binary": saved_bin.to_string_lossy() },
            })
            .to_string(),
        )
        .expect("write tools.json");

        let query = CompanionQuery {
            bin_name,
            explicit_envs: &["WAYLODE_DEVMAP_BIN", "GITPULSE_DEVMAP_BIN"],
            managed: Some(ExternalTool::Devmap),
        };

        // Step 1: Explicit env beats everything.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("WAYLODE_DEVMAP_BIN", &explicit_bin)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_bin)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, Some(&exe_dir)).expect("explicit");
            assert_eq!(res.source, CompanionSource::ExplicitEnv);
            assert_eq!(res.path, explicit_bin.to_string_lossy());
        }

        // Step 2: Saved config beats WAYLODE_BIN_DIR, current_exe, app_bin, PATH.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_bin)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, Some(&exe_dir)).expect("saved");
            assert_eq!(res.source, CompanionSource::SavedConfig);
            assert_eq!(res.path, saved_bin.to_string_lossy());
        }

        // Remove saved config so steps 3..6 are exercised.
        fs::write(&cfg_file, "{}").expect("clear tools.json");

        // Step 3: WAYLODE_BIN_DIR beats current_exe, app_bin, PATH.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_bin)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, Some(&exe_dir)).expect("waylode_bin");
            assert_eq!(res.source, CompanionSource::WaylodeBinDir);
            assert_eq!(res.path, waylode_bin_file.to_string_lossy());
        }

        // Step 4: current_exe().parent() beats app_bin and PATH.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .remove(WAYLODE_BIN_DIR_ENV)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, Some(&exe_dir)).expect("exe_dir");
            assert_eq!(res.source, CompanionSource::CurrentExeDir);
            assert_eq!(res.path, exe_bin_file.to_string_lossy());
        }

        // Step 5: app_bin_dir_path() beats PATH.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .remove(WAYLODE_BIN_DIR_ENV)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, None).expect("app_bin");
            assert_eq!(res.source, CompanionSource::AppBinDir);
            assert_eq!(res.path, app_bin_file.to_string_lossy());
        }

        // Step 6: PATH fallback when passive dirs do not contain the binary.
        fs::remove_file(&app_bin_file).expect("remove app_bin_file");
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .remove(WAYLODE_BIN_DIR_ENV)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
                .set("PATH", &path_dir)
                .invalidating(crate::tool_config::invalidate_cache);
            let res = resolve_companion_with(query, None).expect("path");
            assert_eq!(res.source, CompanionSource::PathSearch);
            assert_eq!(res.path, path_bin_file.to_string_lossy());
        }
    }

    #[test]
    fn rejects_relative_waylode_bin_dir_and_never_executes_from_cwd() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let rel_dir = tmp.path().join("rel-bin");
        let _stub = write_exec(&rel_dir, "waylode-nonexistent-companion-xyz");

        let _env = crate::test_support::env::bind_env(&serial)
            .set(WAYLODE_BIN_DIR_ENV, "./rel-bin")
            .set("PATH", "");
        assert_eq!(waylode_bin_dir(), None);
        let res = find_in_passive_suite_dirs("waylode-nonexistent-companion-xyz", None);
        assert_eq!(res, None);
    }

    #[test]
    fn explicit_override_fails_closed_when_missing_or_non_executable() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let fallback_dir = tmp.path().join("fallback");
        let _valid_fallback = write_exec(&fallback_dir, "devmap");

        let query = CompanionQuery {
            bin_name: "devmap",
            explicit_envs: &["WAYLODE_DEVMAP_BIN"],
            managed: None,
        };

        // Missing file must fail closed even when WAYLODE_BIN_DIR has a valid binary.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("WAYLODE_DEVMAP_BIN", "/no/such/explicit-devmap")
                .set(WAYLODE_BIN_DIR_ENV, &fallback_dir);
            let err = resolve_companion_with(query, Some(&fallback_dir))
                .expect_err("missing explicit env must fail closed");
            let msg = err.into_message();
            assert!(msg.contains("WAYLODE_DEVMAP_BIN"), "{msg}");
            assert!(msg.contains("not a file"), "{msg}");
        }

        // Non-executable file on Unix must fail closed even when WAYLODE_BIN_DIR has a valid binary.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let non_exec = tmp.path().join("devmap-noexec");
            fs::write(&non_exec, "#!/bin/sh\nexit 0\n").expect("write");
            let mut perms = fs::metadata(&non_exec).expect("meta").permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&non_exec, perms).expect("chmod 0644");

            let _env = crate::test_support::env::bind_env(&serial)
                .set("WAYLODE_DEVMAP_BIN", &non_exec)
                .set(WAYLODE_BIN_DIR_ENV, &fallback_dir);
            let err = resolve_companion_with(query, Some(&fallback_dir))
                .expect_err("non-executable explicit env must fail closed");
            let msg = err.into_message();
            assert!(msg.contains("WAYLODE_DEVMAP_BIN"), "{msg}");
            assert!(msg.contains("not executable"), "{msg}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_only_tool_config_dir_creates_zero_directories_during_lookup() {
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let ro_dir = tmp.path().join("readonly-cfg");
        fs::create_dir_all(&ro_dir).expect("create ro_dir");
        let cfg_file = ro_dir.join("tools.json");
        fs::write(&cfg_file, "{}").expect("write tools.json");

        // Make config directory read-only so any fs::create_dir_all(ro_dir/bin) would fail
        // and also verify ro_dir/bin is never created.
        let mut perms = fs::metadata(&ro_dir).expect("meta").permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&ro_dir, perms).expect("chmod 0555");

        let relocated = tmp.path().join("relocated-bin");
        let relocated_devmap = write_exec(&relocated, "devmap");

        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_DEVMAP_BIN")
            .remove("GITPULSE_DEVMAP_BIN")
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_file)
            .set(WAYLODE_BIN_DIR_ENV, &relocated)
            .set("PATH", "")
            .invalidating(crate::tool_config::invalidate_cache);

        let res = resolve_companion_with(
            CompanionQuery {
                bin_name: "devmap",
                explicit_envs: &["WAYLODE_DEVMAP_BIN", "GITPULSE_DEVMAP_BIN"],
                managed: Some(ExternalTool::Devmap),
            },
            None,
        )
        .expect("lookup should succeed on read-only config mount");
        assert_eq!(res.path, relocated_devmap.to_string_lossy());
        assert!(
            !ro_dir.join("bin").exists(),
            "read-only lookup must never create app_bin_dir on disk"
        );

        // Restore write permission so tempdir cleanup succeeds.
        let mut restore = fs::metadata(&ro_dir).expect("meta").permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&ro_dir, restore).expect("restore 0755");
    }

    #[test]
    fn resolve_manvi_proxy_bridge_enforces_precedence_and_fail_closed_rules() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let manvi_dir = tmp.path().join("manvi-dir");
        let waylode_dir = tmp.path().join("waylode-dir");
        let override_dir = tmp.path().join("override-dir");

        let manvi_bin = write_exec(&manvi_dir, "manvi");
        let manvi_str = manvi_bin.to_string_lossy().into_owned();
        let waylode_bridge = write_exec(&waylode_dir, "manvi-proxy-bridge");
        let canonical_bridge = write_exec(&override_dir, "canonical-bridge");
        let alias_bridge = write_exec(&override_dir, "alias-bridge");

        // Absolute WAYLODE_BIN_DIR resolves when no env override or sibling exists.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(MANVI_PROXY_BRIDGE_BINARY_ENV)
                .remove(MANVI_PROXY_BRIDGE_BIN_ENV)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_dir);
            let res = resolve_manvi_proxy_bridge(Some(&manvi_str)).expect("waylode dir");
            assert_eq!(res.source, ProxyBridgeSource::WaylodeBinDir);
            assert_eq!(res.path, waylode_bridge.to_string_lossy());
        }

        // Relative WAYLODE_BIN_DIR is ignored.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(MANVI_PROXY_BRIDGE_BINARY_ENV)
                .remove(MANVI_PROXY_BRIDGE_BIN_ENV)
                .set(WAYLODE_BIN_DIR_ENV, "./waylode-dir");
            assert!(matches!(
                resolve_manvi_proxy_bridge(Some(&manvi_str)),
                Err(ProxyBridgeResolveError::NotFound { .. })
            ));
        }

        // Sibling next to manvi beats WAYLODE_BIN_DIR.
        let sibling_bridge = write_exec(&manvi_dir, "manvi-proxy-bridge");
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(MANVI_PROXY_BRIDGE_BINARY_ENV)
                .remove(MANVI_PROXY_BRIDGE_BIN_ENV)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_dir);
            let res = resolve_manvi_proxy_bridge(Some(&manvi_str)).expect("sibling");
            assert_eq!(res.source, ProxyBridgeSource::ManviSibling);
            assert_eq!(res.path, sibling_bridge.to_string_lossy());
        }

        // Valid MANVI_PROXY_BRIDGE_BIN works when canonical is unset.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove(MANVI_PROXY_BRIDGE_BINARY_ENV)
                .set(MANVI_PROXY_BRIDGE_BIN_ENV, &alias_bridge)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_dir);
            let res = resolve_manvi_proxy_bridge(Some(&manvi_str)).expect("alias");
            assert_eq!(res.source, ProxyBridgeSource::ExplicitEnv);
            assert_eq!(res.path, alias_bridge.to_string_lossy());
        }

        // Canonical MANVI_PROXY_BRIDGE_BINARY beats MANVI_PROXY_BRIDGE_BIN.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set(MANVI_PROXY_BRIDGE_BINARY_ENV, &canonical_bridge)
                .set(MANVI_PROXY_BRIDGE_BIN_ENV, &alias_bridge)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_dir);
            let res = resolve_manvi_proxy_bridge(Some(&manvi_str)).expect("canonical");
            assert_eq!(res.source, ProxyBridgeSource::ExplicitEnv);
            assert_eq!(res.path, canonical_bridge.to_string_lossy());
        }

        // Invalid MANVI_PROXY_BRIDGE_BINARY fails closed even when alias and sibling are valid.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set(MANVI_PROXY_BRIDGE_BINARY_ENV, "/no/such/canonical-bridge")
                .set(MANVI_PROXY_BRIDGE_BIN_ENV, &alias_bridge)
                .set(WAYLODE_BIN_DIR_ENV, &waylode_dir);
            let err = resolve_manvi_proxy_bridge(Some(&manvi_str))
                .expect_err("invalid canonical must fail closed");
            assert!(matches!(
                err,
                ProxyBridgeResolveError::InvalidExplicitEnv(
                    CompanionResolveError::InvalidExplicitEnv { ref var, .. }
                ) if var == MANVI_PROXY_BRIDGE_BINARY_ENV
            ));
        }
    }
}
