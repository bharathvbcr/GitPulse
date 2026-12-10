//! Step 3: OCI CLI engine adapter for Docker, Podman, Kiri, OrbStack, Colima, and Rancher Desktop.
//!
//! Enforces:
//! - Hard refusal of `--privileged`, `--net=host`, `--pid=host`, and leading-`-` image flags
//! - Non-root execution (`--user 1000:1000`)
//! - Cgroup v2 resource flags (`--memory`, `--memory-swap`, `--cpus`, `--pids-limit`)
//! - `--cap-drop=ALL` and `--security-opt=no-new-privileges:true`
//! - `waylode.managed=true`, `waylode.boot_id`, `waylode.lane_id`, `waylode.repo_hash` labels
//! - Option A mount boundary validation (refuses any RW bind mount touching `<git-common-dir>`)
//! - Per-lane ephemeral named cache volumes (`waylode-cargo-<lane>`, etc.)
//! - `0600` RAII `--env-file` so authenticated proxy tokens never appear on `docker run` argv
//! - Bounded subprocess timeouts (`run_command_with_timeout`)

use crate::isolation::backend::{
    collect_container_env, container_name_for_lane, named_cache_volumes_for_lane,
    run_command_with_timeout, validate_container_args, validate_container_image, BackendProbe,
    ContainerBackend, ContainerLaneStats, ContainerLaunchConfig, EphemeralEnvFile,
    ManagedContainerInfo, CONTAINER_OP_TIMEOUT, PROBE_COMMAND_TIMEOUT,
};
use crate::isolation::git_boundary::validate_container_mounts;
use crate::isolation::policy::{ContainerRuntimeKind, EgressMode, ResourceLimits};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct OciCliBackend {
    pub kind: ContainerRuntimeKind,
    pub binary: String,
}

impl OciCliBackend {
    pub fn new(kind: ContainerRuntimeKind) -> Self {
        let binary = kind.cli_binary().unwrap_or("docker").to_owned();
        Self { kind, binary }
    }

    pub fn with_binary(kind: ContainerRuntimeKind, binary: impl Into<String>) -> Self {
        Self {
            kind,
            binary: binary.into(),
        }
    }

    /// Returns a truthful degradation notice when `Allowlist` is requested on a default
    /// bridge network (since `HTTP_PROXY` env vars alone do not block `curl --noproxy '*'`).
    pub fn egress_degraded_reason(cfg: &ContainerLaunchConfig) -> Option<String> {
        if cfg.egress.mode == EgressMode::Allowlist {
            Some(
                "oci_bridge_proxy_advisory: default OCI bridge relies on HTTP_PROXY and does not block direct IP egress if a child ignores proxy env"
                    .to_owned(),
            )
        } else {
            None
        }
    }

    /// Builds `docker run` / `podman run` / `kiri run` args, passing `--env-file <path>`
    /// when `env_file` is supplied so secrets never appear on CLI argv.
    pub fn build_run_args_with_env_file(
        &self,
        cfg: &ContainerLaunchConfig,
        env_file: Option<&Path>,
    ) -> Result<Vec<String>, String> {
        // Validate image before emitting CLI args (`docker run` rejects `--` before IMAGE,
        // so rejecting leading `-` prevents flag injection cleanly).
        validate_container_image(&cfg.image)?;

        let workspace_mount = format!("{}:/workspace:rw", cfg.workspace_host_path.display());
        let mut all_mounts = vec![workspace_mount.clone()];
        all_mounts.extend(cfg.extra_ro_mounts.iter().cloned());
        validate_container_mounts(&all_mounts, cfg.git_common_dir.as_deref())?;

        let limits = cfg.limits.sanitized();
        let name = container_name_for_lane(&cfg.lane_id);
        let mem_flag = format!("{}m", limits.memory_mib);

        let mut args = vec![
            "run".to_owned(),
            "--detach".to_owned(),
            "--name".to_owned(),
            name,
            "--user".to_owned(),
            "1000:1000".to_owned(),
            "--workdir".to_owned(),
            "/workspace".to_owned(),
            "--label".to_owned(),
            "waylode.managed=true".to_owned(),
            "--label".to_owned(),
            format!("waylode.boot_id={}", cfg.boot_id),
            "--label".to_owned(),
            format!("waylode.lane_id={}", cfg.lane_id),
            "--label".to_owned(),
            format!("waylode.repo_hash={}", cfg.repo_hash),
            "--memory".to_owned(),
            mem_flag.clone(),
            "--memory-swap".to_owned(),
            mem_flag,
            "--cpus".to_owned(),
            limits.cpus.to_string(),
            "--pids-limit".to_owned(),
            limits.pids_limit.to_string(),
            "--cap-drop=ALL".to_owned(),
            "--security-opt=no-new-privileges:true".to_owned(),
        ];

        if cfg.egress.mode == EgressMode::DenyAll {
            args.push("--network=none".to_owned());
        } else if cfg.egress_proxy_addr.is_some()
            && cfg!(target_os = "linux")
            && matches!(
                self.kind,
                ContainerRuntimeKind::Docker
                    | ContainerRuntimeKind::Podman
                    | ContainerRuntimeKind::Orbstack
                    | ContainerRuntimeKind::Colima
                    | ContainerRuntimeKind::Rancher
            )
        {
            args.push("--add-host=host.docker.internal:host-gateway".to_owned());
        }

        args.push("--volume".to_owned());
        args.push(workspace_mount);

        for ro in &cfg.extra_ro_mounts {
            args.push("--volume".to_owned());
            args.push(ro.clone());
        }

        if cfg.use_linux_named_caches {
            for (vol_name, target) in named_cache_volumes_for_lane(&cfg.lane_id) {
                args.push("--volume".to_owned());
                args.push(format!("{vol_name}:{target}"));
            }
        }

        if let Some(env_path) = env_file {
            args.push("--env-file".to_owned());
            args.push(env_path.to_string_lossy().into_owned());
        } else {
            for (k, v) in collect_container_env(cfg, true) {
                args.push("--env".to_owned());
                args.push(format!("{k}={v}"));
            }
        }

        args.push(cfg.image.clone());
        if cfg.command.is_empty() {
            args.extend(["sleep".to_owned(), "infinity".to_owned()]);
        } else {
            args.extend(cfg.command.iter().cloned());
        }

        validate_container_args(&args)?;
        Ok(args)
    }

    /// Creates the `0600` RAII env file and builds the final `run` argv referencing `--env-file`.
    pub fn prepare_run_invocation(
        &self,
        cfg: &ContainerLaunchConfig,
    ) -> Result<(Vec<String>, EphemeralEnvFile), String> {
        let env_entries = collect_container_env(cfg, true);
        let env_file = EphemeralEnvFile::create(&cfg.lane_id, &env_entries)?;
        let args = self.build_run_args_with_env_file(cfg, Some(&env_file.path))?;
        Ok((args, env_file))
    }

    /// Builds `docker update` / `podman update` args for live cgroup memory and CPU rebalancing.
    pub fn build_update_args(
        &self,
        lane_id: &str,
        limits: &ResourceLimits,
    ) -> Result<Vec<String>, String> {
        let limits = limits.sanitized();
        let name = container_name_for_lane(lane_id);
        let mem_flag = format!("{}m", limits.memory_mib);
        let args = vec![
            "update".to_owned(),
            "--memory".to_owned(),
            mem_flag.clone(),
            "--memory-swap".to_owned(),
            mem_flag,
            "--cpus".to_owned(),
            limits.cpus.to_string(),
            name,
        ];
        validate_container_args(&args)?;
        Ok(args)
    }

    fn run_cli(&self, args: &[String], timeout: Duration) -> Result<String, String> {
        let out = run_command_with_timeout(&self.binary, args, timeout)?;
        if !out.success {
            return Err(format!(
                "'{} {}' failed: {}",
                self.binary,
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

impl ContainerBackend for OciCliBackend {
    fn kind(&self) -> ContainerRuntimeKind {
        self.kind
    }

    fn probe(&self) -> BackendProbe {
        if self.kind == ContainerRuntimeKind::RemoteSsh
            || self.kind == ContainerRuntimeKind::AppleContainer
        {
            return BackendProbe {
                kind: self.kind,
                available: false,
                version: None,
                detail: "not an OCI CLI runtime".into(),
            };
        }

        let version_out = run_command_with_timeout(
            &self.binary,
            &["--version".to_owned()],
            PROBE_COMMAND_TIMEOUT,
        );
        let Ok(out) = version_out else {
            return BackendProbe {
                kind: self.kind,
                available: false,
                version: None,
                detail: format!("'{}' unavailable or timed out", self.binary),
            };
        };
        if !out.success {
            return BackendProbe {
                kind: self.kind,
                available: false,
                version: None,
                detail: format!("'{} --version' failed", self.binary),
            };
        }
        let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();

        if matches!(
            self.kind,
            ContainerRuntimeKind::Orbstack
                | ContainerRuntimeKind::Colima
                | ContainerRuntimeKind::Rancher
        ) {
            let ctx = run_command_with_timeout(
                &self.binary,
                &["context".to_owned(), "show".to_owned()],
                PROBE_COMMAND_TIMEOUT,
            );
            let active_ctx = ctx
                .ok()
                .filter(|o| o.success)
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .to_ascii_lowercase()
                })
                .unwrap_or_default();
            let expected = self.kind.as_str();
            if !active_ctx.contains(expected) {
                return BackendProbe {
                    kind: self.kind,
                    available: false,
                    version: Some(version),
                    detail: format!("active docker context is '{active_ctx}', not '{expected}'"),
                };
            }
        }

        if self.kind != ContainerRuntimeKind::Kiri {
            let info = run_command_with_timeout(
                &self.binary,
                &[
                    "info".to_owned(),
                    "--format".to_owned(),
                    "{{.ServerVersion}}".to_owned(),
                ],
                PROBE_COMMAND_TIMEOUT,
            );
            match info {
                Ok(o) if o.success => {}
                Ok(o) => {
                    return BackendProbe {
                        kind: self.kind,
                        available: false,
                        version: Some(version),
                        detail: format!(
                            "daemon unreachable: {}",
                            String::from_utf8_lossy(&o.stderr).trim()
                        ),
                    };
                }
                Err(e) => {
                    return BackendProbe {
                        kind: self.kind,
                        available: false,
                        version: Some(version),
                        detail: format!("daemon probe failed: {e}"),
                    };
                }
            }
        }

        BackendProbe {
            kind: self.kind,
            available: true,
            version: Some(version),
            detail: "ready".into(),
        }
    }

    fn build_run_args(&self, cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
        self.build_run_args_with_env_file(cfg, None)
    }

    fn start_lane(&self, cfg: &ContainerLaunchConfig) -> Result<String, String> {
        if let Some(note) = Self::egress_degraded_reason(cfg) {
            log::warn!(target: "isolation", "{note}");
        }
        let (args, _env_file) = self.prepare_run_invocation(cfg)?;
        self.run_cli(&args, CONTAINER_OP_TIMEOUT)
    }

    fn stop_lane(&self, lane_id: &str) -> Result<(), String> {
        let name = container_name_for_lane(lane_id);
        let _ = self.run_cli(&["rm".into(), "-f".into(), name], CONTAINER_OP_TIMEOUT)?;
        Ok(())
    }

    fn pause_lane(&self, lane_id: &str) -> Result<(), String> {
        let name = container_name_for_lane(lane_id);
        let _ = self.run_cli(&["pause".into(), name], CONTAINER_OP_TIMEOUT)?;
        Ok(())
    }

    fn unpause_lane(&self, lane_id: &str) -> Result<(), String> {
        let name = container_name_for_lane(lane_id);
        let _ = self.run_cli(&["unpause".into(), name], CONTAINER_OP_TIMEOUT)?;
        Ok(())
    }

    fn supports_live_limit_updates(&self) -> bool {
        !matches!(
            self.kind,
            ContainerRuntimeKind::AppleContainer | ContainerRuntimeKind::RemoteSsh
        )
    }

    fn update_lane_limits(&self, lane_id: &str, limits: &ResourceLimits) -> Result<(), String> {
        if !self.supports_live_limit_updates() {
            return Err(format!(
                "runtime '{}' does not support live resource limit updates",
                self.kind.as_str()
            ));
        }
        let args = self.build_update_args(lane_id, limits)?;
        let _ = self.run_cli(&args, CONTAINER_OP_TIMEOUT)?;
        Ok(())
    }

    fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
        let name = container_name_for_lane(lane_id);
        let out = self.run_cli(
            &[
                "stats".into(),
                "--no-stream".into(),
                "--format".into(),
                "{{.MemUsage}}|{{.CPUPerc}}|{{.PIDs}}".into(),
                name,
            ],
            PROBE_COMMAND_TIMEOUT,
        )?;
        Ok(parse_lane_stats_output(lane_id, &out))
    }

    fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
        let out = self.run_cli(
            &[
                "ps".into(),
                "-a".into(),
                "--filter".into(),
                "label=waylode.managed=true".into(),
                "--format".into(),
                "{{.ID}}|{{.Names}}|{{.Label \"waylode.lane_id\"}}|{{.Label \"waylode.boot_id\"}}|{{.Status}}".into(),
            ],
            PROBE_COMMAND_TIMEOUT,
        )?;
        let mut items = Vec::new();
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let cols: Vec<&str> = line.split('|').collect();
            items.push(ManagedContainerInfo {
                id: cols.first().copied().unwrap_or_default().to_owned(),
                name: cols.get(1).copied().unwrap_or_default().to_owned(),
                runtime: self.kind,
                lane_id: cols
                    .get(2)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                boot_id: cols
                    .get(3)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                status: cols.get(4).copied().unwrap_or_default().to_owned(),
            });
        }
        Ok(items)
    }

    fn remove_container(&self, id_or_name: &str) -> Result<(), String> {
        let _ = self.run_cli(
            &["rm".into(), "-f".into(), id_or_name.to_owned()],
            CONTAINER_OP_TIMEOUT,
        )?;
        Ok(())
    }
}

/// Parses a single human-readable byte quantity emitted by `docker stats` / `podman stats`
/// (e.g. `512KiB`, `128.5MiB`, `4GiB`, `1.25TiB`, `256MB`, `0B`) into bytes.
pub fn parse_byte_size(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    let num_str = trimmed[..split_idx].trim();
    let unit_str = trimmed[split_idx..].trim();
    if num_str.is_empty() {
        return None;
    }
    let value: f64 = num_str.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let multiplier: f64 = match unit_str {
        "" | "B" | "b" => 1.0,
        "KiB" | "kib" => 1024.0,
        "MiB" | "mib" => 1024.0 * 1024.0,
        "GiB" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" | "kb" => 1_000.0,
        "MB" | "mb" => 1_000_000.0,
        "GB" | "gb" => 1_000_000_000.0,
        "TB" | "tb" => 1_000_000_000_000.0,
        _ => return None,
    };
    let bytes = (value * multiplier).round();
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

/// Parses a `docker stats` `MemUsage` field (e.g. `"128.5MiB / 4GiB"`) into
/// `(memory_used_bytes, memory_limit_bytes)`.
pub fn parse_mem_usage(raw: &str) -> (Option<u64>, Option<u64>) {
    let Some((used_raw, limit_raw)) = raw.split_once('/') else {
        return (None, None);
    };
    (parse_byte_size(used_raw), parse_byte_size(limit_raw))
}

/// Parses the formatted `{{.MemUsage}}|{{.CPUPerc}}|{{.PIDs}}` line from `docker stats`.
pub fn parse_lane_stats_output(lane_id: &str, out: &str) -> ContainerLaneStats {
    let line = out.lines().next().unwrap_or("").trim();
    let parts: Vec<&str> = line.split('|').collect();
    let (memory_used_bytes, memory_limit_bytes) = parts
        .first()
        .map(|raw| parse_mem_usage(raw))
        .unwrap_or((None, None));
    let cpu_percent = parts
        .get(1)
        .and_then(|s| s.trim().trim_end_matches('%').parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let pids_current = parts.get(2).and_then(|s| s.trim().parse::<u64>().ok());
    ContainerLaneStats {
        lane_id: lane_id.to_owned(),
        memory_used_bytes,
        memory_limit_bytes,
        cpu_percent,
        pids_current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::egress_proxy::sanitized_child_env;
    use crate::isolation::policy::{EgressPolicy, ResourceLimits};
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[test]
    fn oci_and_kiri_backends_enforce_non_root_cgroup_v2_labels_and_per_lane_caches() {
        for kind in [
            ContainerRuntimeKind::Docker,
            ContainerRuntimeKind::Podman,
            ContainerRuntimeKind::Kiri,
        ] {
            let backend = OciCliBackend::new(kind);
            let cfg = ContainerLaunchConfig {
                lane_id: "lane-42".into(),
                boot_id: "boot-abc".into(),
                repo_hash: "112233445566".into(),
                image: "ubuntu:24.04".into(),
                workspace_host_path: PathBuf::from("/tmp/isolated-clones/lane-42"),
                git_common_dir: Some(PathBuf::from("/tmp/host-repo/.git")),
                limits: ResourceLimits {
                    memory_mib: 2048,
                    cpus: 2,
                    pids_limit: 256,
                },
                egress: EgressPolicy::default(),
                egress_proxy_addr: Some("127.0.0.1:49999".into()),
                env: HashMap::new(),
                command: vec!["/bin/bash".into()],
                extra_ro_mounts: Vec::new(),
                use_linux_named_caches: true,
            };

            let args = backend.build_run_args(&cfg).unwrap();
            assert!(validate_container_args(&args).is_ok());
            assert_eq!(args[0], "run");
            assert!(!args.iter().any(|a| a == "share"));
            assert!(!args.iter().any(|a| a == "--privileged"));
            assert!(!args.iter().any(|a| a == "--net=host"));
            assert!(args.windows(2).any(|w| w == ["--user", "1000:1000"]));
            assert!(args.contains(&"waylode.managed=true".to_owned()));
            assert!(args.contains(&"waylode.boot_id=boot-abc".to_owned()));
            assert!(args.contains(&"--memory".to_owned()));
            assert!(args.contains(&"2048m".to_owned()));
            assert!(args.contains(&"--memory-swap".to_owned()));
            assert!(args.contains(&"--pids-limit".to_owned()));
            assert!(args.contains(&"256".to_owned()));
            assert!(args.contains(&"waylode-cargo-lane-42:/home/waylode/.cargo".to_owned()));
        }
    }

    #[test]
    fn env_file_keeps_proxy_auth_token_out_of_argv_and_avoids_unauthenticated_all_proxy() {
        let backend = OciCliBackend::new(ContainerRuntimeKind::Docker);
        let egress = EgressPolicy::default_agent_allowlist();
        let auth_url = "http://waylode:gpst_secret_tok@host.docker.internal:49999";
        let env = sanitized_child_env(&[], &egress, auth_url);

        let cfg = ContainerLaunchConfig {
            lane_id: "lane-env-test".into(),
            boot_id: "boot-1".into(),
            repo_hash: "112233".into(),
            image: "ubuntu:24.04".into(),
            workspace_host_path: PathBuf::from("/tmp/isolated-clones/lane-env-test"),
            git_common_dir: None,
            limits: ResourceLimits::default(),
            egress,
            egress_proxy_addr: Some("127.0.0.1:49999".into()),
            env,
            command: vec![],
            extra_ro_mounts: vec![],
            use_linux_named_caches: false,
        };

        // 1. Dry-run build_run_args never emits unauthenticated HTTP_PROXY/HTTPS_PROXY/ALL_PROXY.
        let dry_args = backend.build_run_args(&cfg).unwrap();
        assert!(!dry_args
            .iter()
            .any(|a| a == "ALL_PROXY=http://host.docker.internal:49999"));
        assert!(dry_args
            .iter()
            .any(|a| a == &format!("ALL_PROXY={auth_url}")));

        // 2. Real invocation uses `--env-file` (`0600`) and keeps `gpst_secret_tok` off argv completely.
        let env_file_path = {
            let (args, env_file) = backend.prepare_run_invocation(&cfg).unwrap();
            assert!(!args.iter().any(|a| a.contains("gpst_secret_tok")));
            assert!(args
                .windows(2)
                .any(|w| w[0] == "--env-file" && w[1] == env_file.path.to_string_lossy()));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&env_file.path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600);
            }
            let content = std::fs::read_to_string(&env_file.path).unwrap();
            assert!(content.contains(&format!("ALL_PROXY={auth_url}")));
            assert!(content.contains(&format!("all_proxy={auth_url}")));
            env_file.path.clone()
        };
        // 3. Env file is cleaned up automatically on drop.
        assert!(!env_file_path.exists());
    }

    #[test]
    fn rejects_leading_dash_image_injection_and_rw_git_common_dir_mount() {
        let backend = OciCliBackend::new(ContainerRuntimeKind::Docker);
        let mut cfg = ContainerLaunchConfig {
            lane_id: "bad-lane".into(),
            boot_id: "boot-1".into(),
            repo_hash: "abcdef".into(),
            image: "--privileged".into(),
            workspace_host_path: PathBuf::from("/tmp/isolated-lane"),
            git_common_dir: Some(PathBuf::from("/tmp/host-repo/.git")),
            limits: ResourceLimits::default(),
            egress: EgressPolicy::default(),
            egress_proxy_addr: None,
            env: HashMap::new(),
            command: vec![],
            extra_ro_mounts: vec![],
            use_linux_named_caches: false,
        };
        assert!(backend.build_run_args(&cfg).is_err());

        cfg.image = "ubuntu:24.04".into();
        cfg.workspace_host_path = PathBuf::from("/tmp/host-repo/.git");
        let err = backend.build_run_args(&cfg).unwrap_err();
        assert!(err.contains("git-common-dir") || err.contains("git admin"));
    }

    #[test]
    fn parses_mem_usage_across_kib_mib_gib_and_si_units() {
        let stats_kib = parse_lane_stats_output("lane-kib", "512KiB / 2048MiB|1.25%|12");
        assert_eq!(stats_kib.memory_used_bytes, Some(512 * 1024));
        assert_eq!(stats_kib.memory_limit_bytes, Some(2048 * 1024 * 1024));
        assert_eq!(stats_kib.cpu_percent, Some(1.25));
        assert_eq!(stats_kib.pids_current, Some(12));

        let stats_mib_gib = parse_lane_stats_output("lane-mib", "128.5MiB / 4GiB|45.5%|64");
        assert_eq!(
            stats_mib_gib.memory_used_bytes,
            Some((128.5 * 1024.0 * 1024.0) as u64)
        );
        assert_eq!(
            stats_mib_gib.memory_limit_bytes,
            Some(4 * 1024 * 1024 * 1024)
        );

        let stats_gib_gib = parse_lane_stats_output("lane-gib", "1.5GiB / 8GiB|100.0%|99");
        assert_eq!(
            stats_gib_gib.memory_used_bytes,
            Some((1.5 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
        assert_eq!(
            stats_gib_gib.memory_limit_bytes,
            Some(8 * 1024 * 1024 * 1024)
        );

        let stats_si = parse_lane_stats_output("lane-si", "256MB / 4GB|0.0%|1");
        assert_eq!(stats_si.memory_used_bytes, Some(256_000_000));
        assert_eq!(stats_si.memory_limit_bytes, Some(4_000_000_000));

        let stats_zero = parse_lane_stats_output("lane-zero", "0B / 0B|0%|0");
        assert_eq!(stats_zero.memory_used_bytes, Some(0));
        assert_eq!(stats_zero.memory_limit_bytes, Some(0));

        let stats_bad = parse_lane_stats_output("lane-bad", "-- / --|N/A|N/A");
        assert_eq!(stats_bad.memory_used_bytes, None);
        assert_eq!(stats_bad.memory_limit_bytes, None);
    }

    #[test]
    fn oci_backend_supports_live_updates_and_builds_safe_update_args() {
        for kind in [ContainerRuntimeKind::Docker, ContainerRuntimeKind::Podman] {
            let backend = OciCliBackend::new(kind);
            assert!(backend.supports_live_limit_updates());
            let args = backend
                .build_update_args(
                    "lane-7",
                    &ResourceLimits {
                        memory_mib: 3072,
                        cpus: 2,
                        pids_limit: 512,
                    },
                )
                .unwrap();
            assert_eq!(
                args,
                vec![
                    "update",
                    "--memory",
                    "3072m",
                    "--memory-swap",
                    "3072m",
                    "--cpus",
                    "2",
                    "waylode-lane-lane-7",
                ]
            );
        }
    }
}
