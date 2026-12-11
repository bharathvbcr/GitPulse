//! Step 3: Orphan container reaper using `waylode.managed=true` + `boot_id` labels.
//!
//! Runs on Waylode / `waylode-ptyd` startup and teardown so containers left behind
//! by a SIGKILL, crash, or previous OS boot are cleaned up without touching
//! user-managed containers.
//!
//! Safety guards (B2):
//! - Deduplicates Docker-CLI runtime aliases (`docker`, `orbstack`, `colima`, `rancher`)
//!   and container IDs so a container is never listed or reaped multiple times.
//! - Refuses an empty `active_lane_ids` sweep unless `allow_empty_active == true` so
//!   an unpopulated caller (such as a UI button) cannot accidentally kill live lanes.

use crate::isolation::backend::ContainerBackend;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

static BOOT_ID: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReconcileReport {
    pub boot_id: String,
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_networks: Vec<String>,
    pub kept: Vec<String>,
    pub errors: Vec<String>,
}

/// Returns a stable identifier for the current OS boot session.
pub fn current_boot_id() -> &'static str {
    BOOT_ID.get_or_init(compute_boot_id).as_str()
}

fn compute_boot_id() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    // Read in-process: a subprocess that failed transiently would cache the
    // `pid-` fallback below for this process's life, and reconcile reaps every
    // managed container whose boot label differs from it.
    #[cfg(target_os = "macos")]
    {
        if let Some(id) = crate::sysload::boot_session_uuid() {
            return id;
        }
    }
    format!("pid-{}", std::process::id())
}

/// Reconciles all `waylode.managed=true` containers across `backends`.
///
/// Any managed container whose `waylode.boot_id` differs from `boot_id` OR whose
/// `waylode.lane_id` is absent from `active_lane_ids` is removed.
///
/// Refuses to sweep when `active_lane_ids` is empty unless `allow_empty_active` is `true`.
pub fn reconcile_managed_lanes(
    backends: &[&dyn ContainerBackend],
    active_lane_ids: &HashSet<String>,
    boot_id: &str,
    allow_empty_active: bool,
) -> Result<ReconcileReport, String> {
    if active_lane_ids.is_empty() && !allow_empty_active {
        return Err(
            "Refusing orphan container reconciliation with empty active_lane_ids (pass allow_empty_active=true only when host state confirms zero live lanes)."
                .into(),
        );
    }

    let mut report = ReconcileReport {
        boot_id: boot_id.to_owned(),
        ..Default::default()
    };
    let mut seen_daemons = HashSet::new();
    let mut seen_containers = HashSet::new();
    let mut seen_networks = HashSet::new();

    for backend in backends {
        let daemon_key = backend.daemon_dedup_key();
        if !seen_daemons.insert(daemon_key) {
            continue;
        }
        if !backend.probe().available {
            continue;
        }
        let containers = match backend.list_managed() {
            Ok(c) => c,
            Err(e) => {
                report
                    .errors
                    .push(format!("{}: {e}", backend.kind().as_str()));
                continue;
            }
        };

        for container in containers {
            let dedup_id = if container.id.is_empty() {
                container.name.clone()
            } else {
                container.id.clone()
            };
            if !seen_containers.insert(dedup_id.clone()) {
                continue;
            }

            let same_boot = container.boot_id.as_deref() == Some(boot_id);
            let lane_active = container
                .lane_id
                .as_deref()
                .is_some_and(|id| active_lane_ids.contains(id));

            if same_boot && lane_active {
                report.kept.push(container.name);
            } else {
                match backend.remove_container(&dedup_id) {
                    Ok(()) => report.removed.push(container.name),
                    Err(e) => report
                        .errors
                        .push(format!("failed to remove {}: {e}", container.name)),
                }
            }
        }

        // Clean up orphaned per-lane `--internal` OCI networks after container reaping.
        match backend.list_managed_networks() {
            Ok(networks) => {
                for network in networks {
                    let dedup_id = if network.id.is_empty() {
                        network.name.clone()
                    } else {
                        network.id.clone()
                    };
                    if !seen_networks.insert(dedup_id.clone()) {
                        continue;
                    }
                    let same_boot = network.boot_id.as_deref() == Some(boot_id);
                    let lane_active = network
                        .lane_id
                        .as_deref()
                        .is_some_and(|id| active_lane_ids.contains(id));
                    if !(same_boot && lane_active) {
                        match backend.remove_network(&dedup_id) {
                            Ok(()) => report.removed_networks.push(network.name),
                            Err(e) => report
                                .errors
                                .push(format!("failed to remove network {}: {e}", network.name)),
                        }
                    }
                }
            }
            Err(e) => report
                .errors
                .push(format!("{} networks: {e}", backend.kind().as_str())),
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::backend::{
        BackendProbe, ContainerLaneStats, ContainerLaunchConfig, ManagedContainerInfo,
    };
    use crate::isolation::policy::ContainerRuntimeKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct FakeBackend {
        kind: ContainerRuntimeKind,
        containers: Vec<ManagedContainerInfo>,
        removed: Mutex<Vec<String>>,
        list_calls: AtomicUsize,
    }

    impl FakeBackend {
        fn new(kind: ContainerRuntimeKind, containers: Vec<ManagedContainerInfo>) -> Self {
            Self {
                kind,
                containers,
                removed: Mutex::new(Vec::new()),
                list_calls: AtomicUsize::new(0),
            }
        }
    }

    impl ContainerBackend for FakeBackend {
        fn kind(&self) -> ContainerRuntimeKind {
            self.kind
        }
        fn probe(&self) -> BackendProbe {
            BackendProbe {
                kind: self.kind,
                available: true,
                version: Some("fake".into()),
                detail: "ok".into(),
            }
        }
        fn build_run_args(&self, _cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
        fn start_lane(&self, _cfg: &ContainerLaunchConfig) -> Result<String, String> {
            Ok("id".into())
        }
        fn stop_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn pause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn unpause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
            Ok(ContainerLaneStats {
                lane_id: lane_id.into(),
                memory_used_bytes: None,
                memory_limit_bytes: None,
                cpu_percent: None,
                pids_current: None,
            })
        }
        fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
            self.list_calls.fetch_add(1, Ordering::Relaxed);
            Ok(self.containers.clone())
        }
        fn remove_container(&self, id_or_name: &str) -> Result<(), String> {
            self.removed.lock().unwrap().push(id_or_name.to_owned());
            Ok(())
        }
    }

    #[test]
    fn reaps_containers_from_previous_boot_or_inactive_lanes_only() {
        let fake = FakeBackend::new(
            ContainerRuntimeKind::Docker,
            vec![
                ManagedContainerInfo {
                    id: "c1".into(),
                    name: "waylode-lane-live".into(),
                    runtime: ContainerRuntimeKind::Docker,
                    lane_id: Some("live".into()),
                    boot_id: Some("boot-now".into()),
                    status: "Up".into(),
                },
                ManagedContainerInfo {
                    id: "c2".into(),
                    name: "waylode-lane-stale-boot".into(),
                    runtime: ContainerRuntimeKind::Docker,
                    lane_id: Some("live".into()),
                    boot_id: Some("boot-old".into()),
                    status: "Exited".into(),
                },
                ManagedContainerInfo {
                    id: "c3".into(),
                    name: "waylode-lane-dead-lane".into(),
                    runtime: ContainerRuntimeKind::Docker,
                    lane_id: Some("dead".into()),
                    boot_id: Some("boot-now".into()),
                    status: "Up".into(),
                },
            ],
        );

        let mut active = HashSet::new();
        active.insert("live".into());
        let report = reconcile_managed_lanes(&[&fake], &active, "boot-now", false).unwrap();
        assert_eq!(report.kept, vec!["waylode-lane-live"]);
        assert_eq!(
            report.removed,
            vec!["waylode-lane-stale-boot", "waylode-lane-dead-lane"]
        );
        assert_eq!(fake.removed.lock().unwrap().as_slice(), &["c2", "c3"]);
    }

    #[test]
    fn refuses_empty_active_sweep_unless_explicitly_allowed() {
        let fake = FakeBackend::new(ContainerRuntimeKind::Docker, vec![]);
        let empty = HashSet::new();
        assert!(reconcile_managed_lanes(&[&fake], &empty, "boot-now", false).is_err());
        assert!(reconcile_managed_lanes(&[&fake], &empty, "boot-now", true).is_ok());
    }

    #[test]
    fn deduplicates_docker_cli_runtime_aliases() {
        let stale = ManagedContainerInfo {
            id: "c-dup".into(),
            name: "waylode-lane-dup".into(),
            runtime: ContainerRuntimeKind::Docker,
            lane_id: Some("dead".into()),
            boot_id: Some("boot-now".into()),
            status: "Exited".into(),
        };
        let docker = FakeBackend::new(ContainerRuntimeKind::Docker, vec![stale.clone()]);
        let orbstack = FakeBackend::new(ContainerRuntimeKind::Orbstack, vec![stale.clone()]);
        let colima = FakeBackend::new(ContainerRuntimeKind::Colima, vec![stale.clone()]);
        let rancher = FakeBackend::new(ContainerRuntimeKind::Rancher, vec![stale]);

        let active = HashSet::from(["other".to_owned()]);
        let report = reconcile_managed_lanes(
            &[&docker, &orbstack, &colima, &rancher],
            &active,
            "boot-now",
            false,
        )
        .unwrap();

        assert_eq!(report.removed, vec!["waylode-lane-dup"]);
        assert_eq!(docker.list_calls.load(Ordering::Relaxed), 1);
        assert_eq!(orbstack.list_calls.load(Ordering::Relaxed), 0);
        assert_eq!(colima.list_calls.load(Ordering::Relaxed), 0);
        assert_eq!(rancher.list_calls.load(Ordering::Relaxed), 0);
    }
}
