//! Step 3: macOS `apple/container` microVM backend adapter (`container` CLI).
//!
//! Runs each container lane inside its own lightweight Linux microVM on Apple Silicon:
//! - Enforces memory/CPU caps and `waylode.managed=true` labels
//! - Rejects leading-`-` image flag injection
//! - Passes `--network none` for `DenyAll` and fails closed on `Allowlist` (since
//!   `apple/container` does not yet enforce domain-allowlist egress natively)
//! - Uses `0600` RAII `--env-file` so env values/tokens never appear on CLI argv
//! - Honestly returns `Err` for `pause_lane`/`unpause_lane` (unsupported by `apple/container`)

use crate::isolation::backend::{
    collect_container_env, container_name_for_lane, run_command_with_timeout,
    validate_container_args, validate_container_image, BackendProbe, ContainerBackend,
    ContainerLaneStats, ContainerLaunchConfig, EphemeralEnvFile, ManagedContainerInfo,
    CONTAINER_OP_TIMEOUT, PROBE_COMMAND_TIMEOUT,
};
use crate::isolation::git_boundary::validate_container_mounts;
use crate::isolation::policy::{ContainerRuntimeKind, EgressMode};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct AppleContainerBackend {
    pub binary: String,
}

impl Default for AppleContainerBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AppleContainerBackend {
    pub fn new() -> Self {
        Self {
            binary: "container".to_owned(),
        }
    }

    pub fn build_run_args_with_env_file(
        &self,
        cfg: &ContainerLaunchConfig,
        env_file: Option<&Path>,
    ) -> Result<Vec<String>, String> {
        validate_container_image(&cfg.image)?;

        let workspace_mount = format!("{}:/workspace", cfg.workspace_host_path.display());
        let mut all_mounts = vec![format!(
            "{}:/workspace:rw",
            cfg.workspace_host_path.display()
        )];
        all_mounts.extend(cfg.extra_ro_mounts.iter().cloned());
        validate_container_mounts(&all_mounts, cfg.git_common_dir.as_deref())?;

        let limits = cfg.limits.sanitized();
        let name = container_name_for_lane(&cfg.lane_id);

        let mut args = vec![
            "run".to_owned(),
            "--detach".to_owned(),
            "--name".to_owned(),
            name,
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
            format!("{}M", limits.memory_mib),
            "--cpus".to_owned(),
            limits.cpus.to_string(),
            "--volume".to_owned(),
            workspace_mount,
        ];

        match cfg.egress.mode {
            EgressMode::DenyAll => {
                args.extend(["--network".to_owned(), "none".to_owned()]);
            }
            EgressMode::Allowlist => {
                return Err(
                    "apple/container does not enforce domain-allowlist egress; choose DenyAll or an OCI runtime with egress proxy."
                        .into(),
                );
            }
            EgressMode::Open => {}
        }

        for ro in &cfg.extra_ro_mounts {
            args.push("--volume".to_owned());
            args.push(ro.clone());
        }

        if let Some(env_path) = env_file {
            args.push("--env-file".to_owned());
            args.push(env_path.to_string_lossy().into_owned());
        } else {
            for (k, v) in collect_container_env(cfg, false) {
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

    pub fn prepare_run_invocation(
        &self,
        cfg: &ContainerLaunchConfig,
    ) -> Result<(Vec<String>, EphemeralEnvFile), String> {
        let env_entries = collect_container_env(cfg, false);
        let env_file = EphemeralEnvFile::create(&cfg.lane_id, &env_entries)?;
        let args = self.build_run_args_with_env_file(cfg, Some(&env_file.path))?;
        Ok((args, env_file))
    }

    fn run_cli(&self, args: &[String], timeout: Duration) -> Result<String, String> {
        let out = run_command_with_timeout(&self.binary, args, timeout)?;
        if !out.success {
            return Err(format!(
                "'{}' failed: {}",
                self.binary,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

impl ContainerBackend for AppleContainerBackend {
    fn kind(&self) -> ContainerRuntimeKind {
        ContainerRuntimeKind::AppleContainer
    }

    fn probe(&self) -> BackendProbe {
        if !cfg!(target_os = "macos") {
            return BackendProbe {
                kind: ContainerRuntimeKind::AppleContainer,
                available: false,
                version: None,
                detail: "apple/container is macOS-only".into(),
            };
        }
        let Ok(out) = run_command_with_timeout(
            &self.binary,
            &["--version".to_owned()],
            PROBE_COMMAND_TIMEOUT,
        ) else {
            return BackendProbe {
                kind: ContainerRuntimeKind::AppleContainer,
                available: false,
                version: None,
                detail: "'container' CLI not installed or timed out".into(),
            };
        };
        if !out.success {
            return BackendProbe {
                kind: ContainerRuntimeKind::AppleContainer,
                available: false,
                version: None,
                detail: "'container --version' failed".into(),
            };
        }
        let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        BackendProbe {
            kind: ContainerRuntimeKind::AppleContainer,
            available: true,
            version: Some(version),
            detail: "ready (microVM)".into(),
        }
    }

    fn build_run_args(&self, cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
        self.build_run_args_with_env_file(cfg, None)
    }

    fn start_lane(&self, cfg: &ContainerLaunchConfig) -> Result<String, String> {
        let enforced = crate::isolation::effective::effective_isolation_policy_with_floor()?;
        if enforced.is_enterprise_enforced()
            && enforced
                .floor
                .as_ref()
                .is_some_and(|floor| !floor.allowed_domains_cap.is_empty())
            && cfg.egress.mode == EgressMode::Open
        {
            return Err(
                "Refusing Open-egress apple/container launch under EnterpriseEnforced posture floor with allowed_domains_cap"
                    .to_owned(),
            );
        }
        let (args, _env_file) = self.prepare_run_invocation(cfg)?;
        self.run_cli(&args, CONTAINER_OP_TIMEOUT)
    }

    fn stop_lane(&self, lane_id: &str) -> Result<(), String> {
        let name = container_name_for_lane(lane_id);
        let _ = self.run_cli(&["rm".into(), "--force".into(), name], CONTAINER_OP_TIMEOUT)?;
        Ok(())
    }

    fn pause_lane(&self, _lane_id: &str) -> Result<(), String> {
        Err("apple/container does not support pause/unpause".into())
    }

    fn unpause_lane(&self, _lane_id: &str) -> Result<(), String> {
        Err("apple/container does not support pause/unpause".into())
    }

    fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
        Ok(ContainerLaneStats {
            lane_id: lane_id.to_owned(),
            memory_used_bytes: None,
            memory_limit_bytes: None,
            cpu_percent: None,
            pids_current: None,
        })
    }

    fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
        let out = self.run_cli(
            &[
                "list".into(),
                "--all".into(),
                "--format".into(),
                "json".into(),
            ],
            PROBE_COMMAND_TIMEOUT,
        )?;
        let parsed: serde_json::Value =
            serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
        let mut items = Vec::new();
        if let Some(arr) = parsed.as_array() {
            for entry in arr {
                let labels = entry.get("labels");
                let managed = labels
                    .and_then(|l| l.get("waylode.managed"))
                    .and_then(|v| v.as_str())
                    == Some("true");
                if !managed {
                    continue;
                }
                items.push(ManagedContainerInfo {
                    id: entry
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    name: entry
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    runtime: ContainerRuntimeKind::AppleContainer,
                    lane_id: labels
                        .and_then(|l| l.get("waylode.lane_id"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    boot_id: labels
                        .and_then(|l| l.get("waylode.boot_id"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    status: entry
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_owned(),
                });
            }
        }
        Ok(items)
    }

    fn remove_container(&self, id_or_name: &str) -> Result<(), String> {
        let _ = self.run_cli(
            &["rm".into(), "--force".into(), id_or_name.to_owned()],
            CONTAINER_OP_TIMEOUT,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{EgressPolicy, ResourceLimits};
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[test]
    fn apple_container_enforces_network_none_env_file_fails_closed_on_allowlist_and_pause() {
        let backend = AppleContainerBackend::new();
        let mut env = HashMap::new();
        env.insert("API_TOKEN".to_owned(), "secret_xyz".to_owned());
        let mut cfg = ContainerLaunchConfig {
            lane_id: "apple-1".into(),
            boot_id: "boot-1".into(),
            repo_hash: "abc".into(),
            image: "ubuntu:24.04".into(),
            workspace_host_path: PathBuf::from("/tmp/isolated-lane"),
            git_common_dir: None,
            limits: ResourceLimits::default(),
            egress: EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            egress_proxy_addr: None,
            env,
            command: vec![],
            extra_ro_mounts: vec![],
            use_linux_named_caches: false,
        };

        let env_path = {
            let (args, env_file) = backend.prepare_run_invocation(&cfg).unwrap();
            assert!(args.windows(2).any(|w| w == ["--network", "none"]));
            assert!(!args.iter().any(|a| a.contains("secret_xyz")));
            assert!(args.windows(2).any(|w| w[0] == "--env-file"));
            env_file.path.clone()
        };
        assert!(!env_path.exists());

        cfg.egress.mode = EgressMode::Allowlist;
        assert!(backend.build_run_args(&cfg).is_err());

        assert!(backend
            .pause_lane("apple-1")
            .unwrap_err()
            .contains("does not support pause/unpause"));
    }
}
