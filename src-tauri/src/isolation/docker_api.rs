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
    network_name_for_lane, run_command_with_timeout, validate_container_args,
    validate_container_image, BackendProbe, ContainerBackend, ContainerLaneStats,
    ContainerLaunchConfig, EphemeralEnvFile, ManagedContainerInfo, ManagedNetworkInfo,
    CONTAINER_OP_TIMEOUT, PROBE_COMMAND_TIMEOUT,
};
use crate::isolation::git_boundary::validate_container_mounts;
use crate::isolation::policy::{ContainerRuntimeKind, EgressMode};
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

    /// Returns a truthful degradation notice when `Allowlist` is requested without
    /// an egress proxy endpoint. When `egress_proxy_addr` is present, `OciCliBackend`
    /// attaches the container to a per-lane `--internal` network with no default
    /// gateway, so direct IP egress is blocked at the kernel network layer.
    pub fn egress_degraded_reason(cfg: &ContainerLaunchConfig) -> Option<String> {
        if cfg.egress.mode == EgressMode::Allowlist && cfg.egress_proxy_addr.is_none() {
            Some(
                "oci_allowlist_missing_proxy: Allowlist mode requires an egress proxy endpoint on an internal OCI network"
                    .to_owned(),
            )
        } else {
            None
        }
    }

    /// Builds `docker network create --internal` args for a per-lane allowlist network.
    pub fn build_internal_network_create_args(
        lane_id: &str,
        boot_id: &str,
        repo_hash: &str,
    ) -> Vec<String> {
        vec![
            "network".to_owned(),
            "create".to_owned(),
            "--internal".to_owned(),
            "--label".to_owned(),
            "waylode.managed=true".to_owned(),
            "--label".to_owned(),
            format!("waylode.boot_id={boot_id}"),
            "--label".to_owned(),
            format!("waylode.lane_id={lane_id}"),
            "--label".to_owned(),
            format!("waylode.repo_hash={repo_hash}"),
            network_name_for_lane(lane_id),
        ]
    }

    fn inspect_network_gateway(&self, network_name: &str) -> Option<String> {
        let out = self
            .run_cli(
                &[
                    "network".to_owned(),
                    "inspect".to_owned(),
                    "--format".to_owned(),
                    "{{range .IPAM.Config}}{{.Gateway}}{{end}}".to_owned(),
                    network_name.to_owned(),
                ],
                PROBE_COMMAND_TIMEOUT,
            )
            .ok()?;
        let gw = out.trim();
        if !gw.is_empty() && gw.parse::<std::net::IpAddr>().is_ok() {
            Some(gw.to_owned())
        } else {
            None
        }
    }

    fn proxy_host_from_addr(proxy_addr: &str) -> Option<&str> {
        let stripped = proxy_addr
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/');
        let host_port = stripped
            .rsplit_once('@')
            .map(|(_, hp)| hp)
            .unwrap_or(stripped);
        let (host, _port) = host_port.rsplit_once(':')?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        (!host.is_empty()).then_some(host)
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
        } else if cfg.egress.mode == EgressMode::Allowlist {
            let proxy_addr = cfg.egress_proxy_addr.as_deref().ok_or_else(|| {
                "Fail-closed: OCI Allowlist container requires an egress proxy address".to_owned()
            })?;
            let net_name = network_name_for_lane(&cfg.lane_id);
            args.push(format!("--network={net_name}"));
            if matches!(
                self.kind,
                ContainerRuntimeKind::Docker
                    | ContainerRuntimeKind::Podman
                    | ContainerRuntimeKind::Orbstack
                    | ContainerRuntimeKind::Colima
                    | ContainerRuntimeKind::Rancher
            ) {
                let gateway_target = Self::proxy_host_from_addr(proxy_addr)
                    .filter(|host| {
                        host.parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| !ip.is_loopback() && !ip.is_unspecified())
                    })
                    .unwrap_or("host-gateway");
                if gateway_target != "host-gateway" || cfg!(target_os = "linux") {
                    args.push(format!("--add-host=host.docker.internal:{gateway_target}"));
                }
            }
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
        let created_internal_net = if cfg.egress.mode == EgressMode::Allowlist {
            let net_name = network_name_for_lane(&cfg.lane_id);
            let exists = self
                .run_cli(
                    &["network".to_owned(), "inspect".to_owned(), net_name],
                    PROBE_COMMAND_TIMEOUT,
                )
                .is_ok();
            if !exists {
                let _ =
                    self.prepare_allowlist_network(&cfg.lane_id, &cfg.boot_id, &cfg.repo_hash)?;
                true
            } else {
                false
            }
        } else {
            false
        };
        let (args, _env_file) = match self.prepare_run_invocation(cfg) {
            Ok(v) => v,
            Err(err) => {
                if created_internal_net {
                    let _ = self.remove_lane_network(&cfg.lane_id);
                }
                return Err(err);
            }
        };
        match self.run_cli(&args, CONTAINER_OP_TIMEOUT) {
            Ok(id) => Ok(id),
            Err(err) => {
                if created_internal_net {
                    let _ = self.remove_lane_network(&cfg.lane_id);
                }
                Err(err)
            }
        }
    }

    fn stop_lane(&self, lane_id: &str) -> Result<(), String> {
        let name = container_name_for_lane(lane_id);
        let _ = self.run_cli(&["rm".into(), "-f".into(), name], CONTAINER_OP_TIMEOUT)?;
        let _ = self.remove_lane_network(lane_id);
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
        let parts: Vec<&str> = out.split('|').collect();
        let pids_current = parts.get(2).and_then(|s| s.trim().parse::<u64>().ok());
        let cpu_percent = parts
            .get(1)
            .and_then(|s| s.trim().trim_end_matches('%').parse::<f64>().ok());
        Ok(ContainerLaneStats {
            lane_id: lane_id.to_owned(),
            memory_used_bytes: None,
            memory_limit_bytes: None,
            cpu_percent,
            pids_current,
        })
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

    fn prepare_allowlist_network(
        &self,
        lane_id: &str,
        boot_id: &str,
        repo_hash: &str,
    ) -> Result<Option<String>, String> {
        let net_name = network_name_for_lane(lane_id);
        let create_args = Self::build_internal_network_create_args(lane_id, boot_id, repo_hash);
        if let Err(err) = self.run_cli(&create_args, CONTAINER_OP_TIMEOUT) {
            // If a previous run left a network with the same name, inspect it before failing.
            if self
                .run_cli(
                    &["network".to_owned(), "inspect".to_owned(), net_name.clone()],
                    PROBE_COMMAND_TIMEOUT,
                )
                .is_err()
            {
                return Err(err);
            }
        }
        Ok(self.inspect_network_gateway(&net_name))
    }

    fn remove_lane_network(&self, lane_id: &str) -> Result<(), String> {
        let net_name = network_name_for_lane(lane_id);
        let out = run_command_with_timeout(
            &self.binary,
            &["network".to_owned(), "rm".to_owned(), net_name],
            CONTAINER_OP_TIMEOUT,
        )?;
        if out.success {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.to_ascii_lowercase().contains("not found")
            || stderr.to_ascii_lowercase().contains("no such network")
        {
            return Ok(());
        }
        Err(format!(
            "'{} network rm' failed: {}",
            self.binary,
            stderr.trim()
        ))
    }

    fn list_managed_networks(&self) -> Result<Vec<ManagedNetworkInfo>, String> {
        let out = self.run_cli(
            &[
                "network".into(),
                "ls".into(),
                "--filter".into(),
                "label=waylode.managed=true".into(),
                "--format".into(),
                "{{.ID}}|{{.Name}}|{{.Labels}}".into(),
            ],
            PROBE_COMMAND_TIMEOUT,
        )?;
        let mut items = Vec::new();
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let cols: Vec<&str> = line.split('|').collect();
            let labels_raw = cols.get(2).copied().unwrap_or_default();
            let mut lane_id = None;
            let mut boot_id = None;
            for pair in labels_raw.split(',') {
                if let Some((k, v)) = pair.split_once('=') {
                    let key = k.trim();
                    let val = v.trim();
                    if !val.is_empty() {
                        if key == "waylode.lane_id" {
                            lane_id = Some(val.to_owned());
                        } else if key == "waylode.boot_id" {
                            boot_id = Some(val.to_owned());
                        }
                    }
                }
            }
            items.push(ManagedNetworkInfo {
                id: cols.first().copied().unwrap_or_default().to_owned(),
                name: cols.get(1).copied().unwrap_or_default().to_owned(),
                runtime: self.kind,
                lane_id,
                boot_id,
            });
        }
        Ok(items)
    }

    fn remove_network(&self, id_or_name: &str) -> Result<(), String> {
        let _ = self.run_cli(
            &["network".into(), "rm".into(), id_or_name.to_owned()],
            CONTAINER_OP_TIMEOUT,
        )?;
        Ok(())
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
}
