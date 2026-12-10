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

    /// Evaluates whether a degraded container launch must be rejected under the
    /// active enterprise posture floor.
    ///
    /// When [`crate::isolation::effective::EnforcedIsolationPolicy::requires_non_degraded_launch`]
    /// is true (`FloorTrustLevel::EnterpriseEnforced` with non-empty `allowed_domains_cap` or
    /// `mandatory_deny_read`) and `egress_degraded_reason(cfg)` reports a degradation, this
    /// returns `Err(...)` before the container is started.
    pub fn check_egress_degraded_for_floor(
        cfg: &ContainerLaunchConfig,
        enforced: &crate::isolation::effective::EnforcedIsolationPolicy,
    ) -> Result<Option<String>, String> {
        if enforced.is_enterprise_enforced()
            && enforced
                .floor
                .as_ref()
                .is_some_and(|floor| !floor.allowed_domains_cap.is_empty())
            && cfg.egress.mode == EgressMode::Open
        {
            return Err(
                "Refusing Open-egress container launch under EnterpriseEnforced posture floor with allowed_domains_cap"
                    .to_owned(),
            );
        }
        let Some(note) = Self::egress_degraded_reason(cfg) else {
            return Ok(None);
        };
        if enforced.requires_non_degraded_launch() {
            return Err(format!(
                "Refusing degraded container launch under EnterpriseEnforced posture floor: {note}"
            ));
        }
        Ok(Some(note))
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
        let enforced = crate::isolation::effective::effective_isolation_policy_with_floor()?;
        if let Some(note) = Self::check_egress_degraded_for_floor(cfg, &enforced)? {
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
    fn rejects_degraded_allowlist_container_launch_under_enterprise_enforced_floor() {
        use crate::isolation::effective::{EnforcedIsolationPolicy, FloorTrustLevel};
        use crate::isolation::policy::{EnterprisePostureFloor, IsolationPolicy, IsolationPosture};

        let cfg = ContainerLaunchConfig {
            lane_id: "ent-lane".into(),
            boot_id: "boot-1".into(),
            repo_hash: "abcdef".into(),
            image: "ubuntu:24.04".into(),
            workspace_host_path: PathBuf::from("/tmp/isolated-lane"),
            git_common_dir: None,
            limits: ResourceLimits::default(),
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.anthropic.com".into()],
                credential_bindings: Vec::new(),
                ..Default::default()
            },
            egress_proxy_addr: Some("127.0.0.1:4555".into()),
            env: HashMap::new(),
            command: vec![],
            extra_ro_mounts: vec![],
            use_linux_named_caches: false,
        };

        let local = EnforcedIsolationPolicy {
            saved_policy: IsolationPolicy::default(),
            policy: IsolationPolicy::default(),
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        };
        assert!(OciCliBackend::check_egress_degraded_for_floor(&cfg, &local)
            .unwrap()
            .is_some());

        let advisory = EnforcedIsolationPolicy {
            floor: Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Container,
                mandatory_deny_read: vec!["~/.ssh".into()],
                allowed_domains_cap: vec!["api.anthropic.com".into()],
                allow_break_glass_devcontainer: false,
            }),
            trust_level: FloorTrustLevel::LocalAdvisory,
            org_id: Some("acme".into()),
            ..local.clone()
        };
        assert!(
            OciCliBackend::check_egress_degraded_for_floor(&cfg, &advisory)
                .unwrap()
                .is_some()
        );

        let enterprise_domains = EnforcedIsolationPolicy {
            floor: Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Container,
                mandatory_deny_read: Vec::new(),
                allowed_domains_cap: vec!["api.anthropic.com".into()],
                allow_break_glass_devcontainer: false,
            }),
            trust_level: FloorTrustLevel::EnterpriseEnforced,
            org_id: Some("acme".into()),
            ..local.clone()
        };
        let err =
            OciCliBackend::check_egress_degraded_for_floor(&cfg, &enterprise_domains).unwrap_err();
        assert!(err.contains("EnterpriseEnforced"), "{err}");

        let enterprise_deny_read = EnforcedIsolationPolicy {
            floor: Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Container,
                mandatory_deny_read: vec!["~/.ssh".into()],
                allowed_domains_cap: Vec::new(),
                allow_break_glass_devcontainer: false,
            }),
            trust_level: FloorTrustLevel::EnterpriseEnforced,
            org_id: Some("acme".into()),
            ..local.clone()
        };
        assert!(
            OciCliBackend::check_egress_degraded_for_floor(&cfg, &enterprise_deny_read).is_err()
        );

        // Non-degraded egress (DenyAll) is allowed even under EnterpriseEnforced.
        let mut deny_all_cfg = cfg;
        deny_all_cfg.egress.mode = EgressMode::DenyAll;
        assert_eq!(
            OciCliBackend::check_egress_degraded_for_floor(&deny_all_cfg, &enterprise_domains)
                .unwrap(),
            None
        );
    }
}
