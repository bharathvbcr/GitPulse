//! Step 3: Container backend abstraction, runtime probing, bounded CLI runner, and safety invariants.
//!
//! All container backends MUST enforce:
//! - `waylode.managed=true`, `waylode.boot_id`, `waylode.lane_id`, `waylode.repo_hash` labels
//! - Cgroup v2 / microVM resource limits (`--memory`, `--memory-swap`, `--cpus`, `--pids-limit`)
//! - Zero `--privileged`, zero `--net=host`/`--network=host`, zero `--pid=host`
//! - Zero RW bind mounts of `<git-common-dir>` (enforced via `git_boundary::validate_container_mounts`)
//! - Bounded subprocess timeouts through the process seam (`run_command_with_timeout`)

use crate::engine::process::{capture_command, CapturedOutput};
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::policy::{ContainerRuntimeKind, EgressPolicy, ResourceLimits};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static ENV_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Sanitizes a lane ID into the safe filename segment used in `waylode-env-*.env`.
pub(crate) fn sanitize_env_lane_id(lane_id: &str) -> String {
    let clean: String = lane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if clean.is_empty() {
        "lane".to_owned()
    } else {
        clean
    }
}

/// Returns the per-user private subdirectory under `std::env::temp_dir()` used
/// to store ephemeral container `--env-file` payloads.
pub(crate) fn ephemeral_env_dir() -> PathBuf {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("waylode-env-{uid}"))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("waylode-env")
    }
}

/// Creates `dir` if needed and verifies it is a real directory private to the
/// current user (mode `0o700` on Unix; owner + protected DACL via `win_private`
/// on Windows). Symlinks and directories owned by other users are refused.
pub(crate) fn ensure_private_env_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        if let Some(parent) = dir.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create parent env directory: {e}"))?;
            }
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("failed to create private env directory: {e}")),
        }
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("failed to inspect private env directory: {e}"))?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o077 != 0 {
            return Err(format!(
                "{} is not a private directory of this user",
                dir.display()
            ));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use crate::win_private::sys;
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create private env directory: {e}"))?;
        let insecure = || format!("{} is not a private directory of this user", dir.display());
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("failed to inspect private env directory: {e}"))?;
        if !meta.is_dir() {
            return Err(insecure());
        }
        let security = sys::of_path(dir).ok_or_else(insecure)?;
        if !security.owned_by_me() {
            return Err(insecure());
        }
        if !security.private_to_me() {
            sys::make_private(dir)
                .map_err(|e| format!("{} could not be made private: {e}", dir.display()))?;
            match sys::of_path(dir) {
                Some(security) if security.private_to_me() => {}
                _ => return Err(insecure()),
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create private env directory: {e}"))
    }
}

/// Lane-scoped private temporary `--env-file` deleted automatically on [`Drop`].
///
/// Prevents authenticated proxy URLs (`proxy_auth_token`) and child secrets from
/// ever appearing on `docker run` / `container run` CLI argv (`ps`).
#[derive(Debug)]
pub struct EphemeralEnvFile {
    pub path: PathBuf,
}

impl EphemeralEnvFile {
    pub fn create(lane_id: &str, entries: &[(String, String)]) -> Result<Self, String> {
        let dir = ephemeral_env_dir();
        Self::create_in_dir(&dir, lane_id, entries)
    }

    pub(crate) fn create_in_dir(
        dir: &Path,
        lane_id: &str,
        entries: &[(String, String)],
    ) -> Result<Self, String> {
        ensure_private_env_dir(dir)?;

        let clean_lane = sanitize_env_lane_id(lane_id);
        let seq = ENV_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "waylode-env-{}-{}-{seq}.env",
            clean_lane,
            std::process::id()
        ));

        let mut body = String::new();
        for (k, v) in entries {
            if k.is_empty()
                || k.contains('=')
                || k.contains('\n')
                || k.contains('\r')
                || k.contains('\0')
                || v.contains('\n')
                || v.contains('\r')
                || v.contains('\0')
            {
                return Err(format!("invalid container environment entry for key '{k}'"));
            }
            body.push_str(k);
            body.push('=');
            body.push_str(v);
            body.push('\n');
        }

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| format!("failed to create ephemeral env file: {e}"))?;

        #[cfg(windows)]
        {
            use crate::win_private::sys;
            let enforce_file_dacl = || -> Result<(), String> {
                let security = sys::of_path(&path)
                    .ok_or_else(|| format!("failed to inspect DACL of {}", path.display()))?;
                if !security.owned_by_me() {
                    return Err(format!("{} is not owned by this user", path.display()));
                }
                if !security.private_to_me() {
                    sys::make_private(&path).map_err(|e| {
                        format!("failed to enforce DACL on {}: {e}", path.display())
                    })?;
                    match sys::of_path(&path) {
                        Some(sec) if sec.private_to_me() => {}
                        _ => {
                            return Err(format!(
                                "{} DACL verification failed after hardening",
                                path.display()
                            ));
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = enforce_file_dacl() {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        }

        if let Err(e) = file.write_all(body.as_bytes()).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(format!("failed to write ephemeral env file: {e}"));
        }

        Ok(Self { path })
    }
}

impl Drop for EphemeralEnvFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Builds deduplicated container environment entries, ensuring fallback unauthenticated
/// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` are NEVER emitted when `cfg.env` already
/// provides them (case-insensitive check).
pub(crate) fn collect_container_env(
    cfg: &ContainerLaunchConfig,
    include_default_home: bool,
) -> Vec<(String, String)> {
    let mut ordered: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &cfg.env {
        ordered.insert(k.clone(), v.clone());
    }

    let has_ci = |target: &str, map: &BTreeMap<String, String>| {
        map.keys().any(|k| k.eq_ignore_ascii_case(target))
    };

    if include_default_home && !has_ci("HOME", &ordered) {
        ordered.insert("HOME".to_owned(), "/home/waylode".to_owned());
    }

    if let Some(proxy_addr) = &cfg.egress_proxy_addr {
        let gateway_addr = proxy_addr.replace("127.0.0.1", "host.docker.internal");
        let proxy_url = format!("http://{gateway_addr}");
        for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            if !has_ci(var, &ordered) {
                ordered.insert(var.to_owned(), proxy_url.clone());
            }
        }
    }

    ordered.into_iter().collect()
}

pub const PROBE_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONTAINER_OP_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs a container CLI through the process seam (`engine::process::capture_command`):
/// the spawn gate, the inheritance lock, a hard wall-clock timeout and bounded
/// stdout/stderr, so a wedged container daemon can never hang Waylode
/// indefinitely. A non-zero exit is returned, not raised; a spawn failure, a
/// timeout or output past the cap is an error.
pub(crate) fn run_command_with_timeout(
    binary: &str,
    args: &[String],
    timeout: Duration,
) -> Result<CapturedOutput, String> {
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    capture_command(binary, &argv, None, timeout, &[]).map_err(|e| {
        format!(
            "'{binary} {}' failed to run: {}",
            argv.first().copied().unwrap_or(""),
            e.message()
        )
    })
}

/// Runtime availability probe returned to Settings / IPC (`cmd_isolation_probe_backends`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendProbe {
    pub kind: ContainerRuntimeKind,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub detail: String,
}

/// Metadata for a running or exited `waylode.managed=true` container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedContainerInfo {
    pub id: String,
    pub name: String,
    pub runtime: ContainerRuntimeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    pub status: String,
}

/// Resource utilization snapshot for a single container lane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerLaneStats {
    pub lane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids_current: Option<u64>,
}

/// Fully validated configuration for launching a container lane.
#[derive(Debug, Clone)]
pub struct ContainerLaunchConfig {
    pub lane_id: String,
    pub boot_id: String,
    pub repo_hash: String,
    pub image: String,
    /// Host path to the Option A isolated shallow clone directory (mounted at `/workspace`).
    pub workspace_host_path: PathBuf,
    /// Host `<git-common-dir>` used solely to verify zero RW bind mounts overlap it.
    pub git_common_dir: Option<PathBuf>,
    pub limits: ResourceLimits,
    pub egress: EgressPolicy,
    pub egress_proxy_addr: Option<String>,
    pub env: HashMap<String, String>,
    pub command: Vec<String>,
    pub extra_ro_mounts: Vec<String>,
    pub use_linux_named_caches: bool,
    /// When true (from an enterprise posture floor), refuse starting the
    /// container if egress enforcement is degraded.
    pub reject_degraded_isolation: bool,
}

/// Deterministic container name for a lane (`waylode-lane-<sanitized_id>`).
pub fn container_name_for_lane(lane_id: &str) -> String {
    let clean: String = lane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    if clean.is_empty() {
        "waylode-lane-default".to_owned()
    } else {
        format!("waylode-lane-{clean}")
    }
}

/// Computes short SHA-256 hash prefix of a repository path.
pub fn short_repo_hash(repo_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(repo_id.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for byte in &digest[..6] {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Per-lane ephemeral named Docker/Podman cache volumes (isolated per `lane_id` so
/// concurrent lanes never share or poison a writable package cache, and avoiding VirtioFS).
pub fn named_cache_volumes_for_lane(lane_id: &str) -> Vec<(String, &'static str)> {
    let clean: String = lane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(36)
        .collect();
    let suffix = if clean.is_empty() {
        "default"
    } else {
        clean.as_str()
    };
    vec![
        (format!("waylode-cargo-{suffix}"), "/home/waylode/.cargo"),
        (
            format!("waylode-gomod-{suffix}"),
            "/home/waylode/go/pkg/mod",
        ),
        (format!("waylode-npm-{suffix}"), "/home/waylode/.npm"),
    ]
}

/// Validates a container image string against CLI option-injection (`-flag`), NUL, and whitespace.
pub fn validate_container_image(image: &str) -> Result<(), String> {
    let trimmed = image.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "Invalid container image '{image}': must be non-empty and must not start with '-'"
        ));
    }
    Ok(())
}

/// Defense-in-depth validator ensuring no backend ever emits forbidden escape flags.
pub fn validate_container_args(args: &[String]) -> Result<(), String> {
    for (idx, arg) in args.iter().enumerate() {
        let low = arg.trim().to_ascii_lowercase();
        if low == "--privileged" || low.starts_with("--privileged=") {
            return Err("Security violation: --privileged is forbidden".into());
        }
        if low == "--net=host"
            || low == "--network=host"
            || ((low == "--net" || low == "--network")
                && args
                    .get(idx + 1)
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("host")))
        {
            return Err("Security violation: host networking is forbidden".into());
        }
        if low == "--pid=host"
            || (low == "--pid"
                && args
                    .get(idx + 1)
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("host")))
        {
            return Err("Security violation: --pid=host is forbidden".into());
        }
    }
    Ok(())
}

/// Synchronous container engine backend (safe for both Tauri `off_thread` and `waylode-ptyd`).
pub trait ContainerBackend: Send + Sync {
    fn kind(&self) -> ContainerRuntimeKind;
    /// Canonical daemon/CLI key used to deduplicate runtime aliases (e.g. `docker`,
    /// `orbstack`, `colima`, and `rancher` share one `oci:docker` CLI/daemon).
    fn daemon_dedup_key(&self) -> String {
        match self.kind() {
            ContainerRuntimeKind::Docker
            | ContainerRuntimeKind::Orbstack
            | ContainerRuntimeKind::Colima
            | ContainerRuntimeKind::Rancher => "oci:docker".to_owned(),
            other => other.as_str().to_owned(),
        }
    }
    fn probe(&self) -> BackendProbe;
    fn build_run_args(&self, cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String>;
    fn start_lane(&self, cfg: &ContainerLaunchConfig) -> Result<String, String>;
    fn stop_lane(&self, lane_id: &str) -> Result<(), String>;
    fn pause_lane(&self, lane_id: &str) -> Result<(), String>;
    fn unpause_lane(&self, lane_id: &str) -> Result<(), String>;
    fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String>;
    fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String>;
    fn remove_container(&self, id_or_name: &str) -> Result<(), String>;
}

/// Probes all local container runtimes supported on this host.
pub fn probe_all_backends() -> Vec<BackendProbe> {
    let backends: Vec<Box<dyn ContainerBackend>> = vec![
        Box::new(AppleContainerBackend::new()),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Orbstack)),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Docker)),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Podman)),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Colima)),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Rancher)),
        Box::new(OciCliBackend::new(ContainerRuntimeKind::Kiri)),
    ];
    backends.into_iter().map(|b| b.probe()).collect()
}

/// Selects an explicit backend or auto-detects the strongest available local backend.
pub fn select_backend(kind: ContainerRuntimeKind) -> Result<Box<dyn ContainerBackend>, String> {
    match kind {
        ContainerRuntimeKind::Auto => {
            let candidates: Vec<Box<dyn ContainerBackend>> = vec![
                Box::new(AppleContainerBackend::new()),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Orbstack)),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Docker)),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Podman)),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Colima)),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Rancher)),
                Box::new(OciCliBackend::new(ContainerRuntimeKind::Kiri)),
            ];
            for backend in candidates {
                if backend.probe().available {
                    return Ok(backend);
                }
            }
            Err("No local container runtime is available (install Apple Container, Docker, OrbStack, Podman, Colima, Rancher Desktop, or Kiri).".into())
        }
        ContainerRuntimeKind::AppleContainer => Ok(Box::new(AppleContainerBackend::new())),
        ContainerRuntimeKind::RemoteSsh => {
            Err("RemoteSsh transport is owned by the remote runner (runner::ssh).".into())
        }
        other => Ok(Box::new(OciCliBackend::new(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_container_args_and_image_reject_escape_flags() {
        assert!(validate_container_args(&["run".into(), "--rm".into()]).is_ok());
        assert!(validate_container_args(&["run".into(), "--privileged".into()]).is_err());
        assert!(validate_container_args(&["run".into(), "--net=host".into()]).is_err());
        assert!(validate_container_args(&["run".into(), "--net".into(), "host".into()]).is_err());
        assert!(validate_container_args(&["run".into(), "--pid=host".into()]).is_err());
        assert!(validate_container_image("--privileged").is_err());
        assert!(validate_container_image("ubuntu:24.04").is_ok());
    }

    #[test]
    fn ephemeral_env_file_uses_private_subdir_and_cleans_up_on_drop() {
        let base =
            std::env::temp_dir().join(format!("waylode-backend-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let private_dir = base.join("private-env");

        let env_path = {
            let env_file = EphemeralEnvFile::create_in_dir(
                &private_dir,
                "lane/alpha:1",
                &[("PROXY_TOKEN".into(), "secret-123".into())],
            )
            .expect("create ephemeral env file");
            assert_eq!(env_file.path.parent(), Some(private_dir.as_path()));
            let name = env_file.path.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with("waylode-env-lane-alpha-1-"));
            assert!(name.ends_with(".env"));
            let content = std::fs::read_to_string(&env_file.path).unwrap();
            assert_eq!(content, "PROXY_TOKEN=secret-123\n");

            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                let dir_mode = std::fs::symlink_metadata(&private_dir).unwrap().mode() & 0o777;
                assert_eq!(dir_mode, 0o700, "private env dir must be 0o700");
                let file_mode = std::fs::symlink_metadata(&env_file.path).unwrap().mode() & 0o777;
                assert_eq!(file_mode, 0o600, "env file must be 0o600");
            }

            env_file.path.clone()
        };

        assert!(!env_path.exists(), "env file must be deleted on Drop");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_env_dir_rejects_symlink_and_open_permissions() {
        use std::os::unix::fs::PermissionsExt as _;

        let base =
            std::env::temp_dir().join(format!("waylode-backend-perm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let open_dir = base.join("open");
        std::fs::create_dir(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            ensure_private_env_dir(&open_dir).is_err(),
            "0o755 directory must be rejected"
        );

        let target_dir = base.join("target");
        std::fs::create_dir(&target_dir).unwrap();
        std::fs::set_permissions(&target_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link_dir = base.join("link");
        std::os::unix::fs::symlink(&target_dir, &link_dir).unwrap();
        assert!(
            ensure_private_env_dir(&link_dir).is_err(),
            "symlinked env dir must be rejected"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
