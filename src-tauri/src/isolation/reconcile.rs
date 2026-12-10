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

use crate::isolation::backend::{ephemeral_env_dir, sanitize_env_lane_id, ContainerBackend};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static BOOT_ID: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReconcileReport {
    pub boot_id: String,
    pub removed: Vec<String>,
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
    }

    let env_sweep = sweep_orphaned_env_files(active_lane_ids);
    report.errors.extend(env_sweep.errors);

    Ok(report)
}

#[derive(Debug, Default)]
pub(crate) struct EnvSweepReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub errors: Vec<String>,
}

/// Parses `waylode-env-<lane>-<pid>-<seq>.env` from the right so hyphenated
/// lane identifiers are preserved intact.
pub(crate) fn parse_env_file_name(file_name: &str) -> Option<(&str, u32)> {
    let stem = file_name
        .strip_prefix("waylode-env-")?
        .strip_suffix(".env")?;
    let (rest, seq_str) = stem.rsplit_once('-')?;
    if seq_str.is_empty() || seq_str.parse::<u64>().is_err() {
        return None;
    }
    let (lane_part, pid_str) = rest.rsplit_once('-')?;
    if lane_part.is_empty() || pid_str.is_empty() {
        return None;
    }
    let pid = pid_str.parse::<u32>().ok()?;
    Some((lane_part, pid))
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: signal 0 only checks whether the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    pid != 0 && crate::sysload::winproc::sys::process_exists(pid)
}

#[cfg(not(any(unix, windows)))]
fn process_exists(_pid: u32) -> bool {
    true
}

/// Scans both the private ephemeral env subdirectory and legacy `std::env::temp_dir()`
/// for orphaned `waylode-env-*.env` files belonging to inactive lanes or dead processes.
pub(crate) fn sweep_orphaned_env_files(active_lane_ids: &HashSet<String>) -> EnvSweepReport {
    let private_dir = ephemeral_env_dir();
    let legacy_dir = std::env::temp_dir();
    sweep_orphaned_env_files_in_dirs(
        &[private_dir.as_path(), legacy_dir.as_path()],
        active_lane_ids,
        process_exists,
    )
}

/// Sweeps `waylode-env-*.env` regular files across `dirs` without following symlinks.
///
/// Any matching regular file whose lane is not in `active_lane_ids` OR whose
/// owning PID is no longer alive is deleted. `NotFound` errors are ignored to
/// remain safe under concurrent sweeps or container teardown.
pub(crate) fn sweep_orphaned_env_files_in_dirs(
    dirs: &[&Path],
    active_lane_ids: &HashSet<String>,
    is_pid_alive: impl Fn(u32) -> bool,
) -> EnvSweepReport {
    let mut report = EnvSweepReport::default();
    let sanitized_active: HashSet<String> = active_lane_ids
        .iter()
        .map(|id| sanitize_env_lane_id(id))
        .collect();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for dir in dirs {
        if !seen_dirs.insert((*dir).to_path_buf()) {
            continue;
        }
        // Refuse to traverse a symlinked private subdirectory; `std::env::temp_dir()`
        // itself may be a platform symlink (e.g. `/tmp` -> `/private/tmp` on macOS),
        // so only skip if the leaf entry is a symlink and not `temp_dir()`.
        let is_legacy_temp = *dir == std::env::temp_dir().as_path();
        if !is_legacy_temp {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => continue,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report
                        .errors
                        .push(format!("failed to inspect env dir {}: {e}", dir.display()));
                    continue;
                }
            }
        }

        let entries = match std::fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                report
                    .errors
                    .push(format!("failed to read env dir {}: {e}", dir.display()));
                continue;
            }
        };

        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report
                        .errors
                        .push(format!("failed to read env dir entry: {e}"));
                    continue;
                }
            };
            let file_name_os = entry.file_name();
            let Some(file_name) = file_name_os.to_str() else {
                continue;
            };
            let Some((lane_part, pid)) = parse_env_file_name(file_name) else {
                continue;
            };

            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report
                        .errors
                        .push(format!("failed to stat {}: {e}", path.display()));
                    continue;
                }
            };
            // Never follow or remove symlinks or non-regular files.
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }

            let lane_active =
                active_lane_ids.contains(lane_part) || sanitized_active.contains(lane_part);
            if lane_active && is_pid_alive(pid) {
                report.kept.push(path);
            } else {
                match std::fs::remove_file(&path) {
                    Ok(()) => report.removed.push(path),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => report.errors.push(format!(
                        "failed to remove orphan env file {}: {e}",
                        path.display()
                    )),
                }
            }
        }
    }

    report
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

    #[test]
    fn parse_env_file_name_handles_hyphenated_lanes_and_rejects_non_matching() {
        assert_eq!(
            parse_env_file_name("waylode-env-lane-alpha-1-4242-7.env"),
            Some(("lane-alpha-1", 4242))
        );
        assert_eq!(
            parse_env_file_name("waylode-env-simple-100-1.env"),
            Some(("simple", 100))
        );
        assert_eq!(parse_env_file_name("waylode-env-no-pid.env"), None);
        assert_eq!(parse_env_file_name("other-env-lane-100-1.env"), None);
        assert_eq!(parse_env_file_name("waylode-env-lane-abc-1.env"), None);
    }

    #[test]
    fn sweeps_orphaned_env_files_across_private_and_legacy_dirs_without_following_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "waylode-reconcile-sweep-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let private_dir = base.join("private");
        let legacy_dir = base.join("legacy");
        std::fs::create_dir_all(&private_dir).unwrap();
        std::fs::create_dir_all(&legacy_dir).unwrap();

        let live_pid = 1001u32;
        let dead_pid = 9999u32;

        let keep_private = private_dir.join(format!("waylode-env-lane-live-{live_pid}-1.env"));
        let drop_inactive_private =
            private_dir.join(format!("waylode-env-lane-dead-{live_pid}-2.env"));
        let drop_dead_pid_private =
            private_dir.join(format!("waylode-env-lane-live-{dead_pid}-3.env"));
        let keep_legacy = legacy_dir.join(format!("waylode-env-lane-live-{live_pid}-4.env"));
        let drop_legacy = legacy_dir.join(format!("waylode-env-lane-old-{dead_pid}-5.env"));
        let unrelated = legacy_dir.join("unrelated.env");

        for p in [
            &keep_private,
            &drop_inactive_private,
            &drop_dead_pid_private,
            &keep_legacy,
            &drop_legacy,
            &unrelated,
        ] {
            std::fs::write(p, "SECRET=1\n").unwrap();
        }

        #[cfg(unix)]
        let (sentinel, symlink_entry) = {
            let sentinel = base.join("sentinel-do-not-delete.txt");
            std::fs::write(&sentinel, "keep").unwrap();
            let symlink_entry =
                private_dir.join(format!("waylode-env-lane-dead-{dead_pid}-99.env"));
            std::os::unix::fs::symlink(&sentinel, &symlink_entry).unwrap();
            (sentinel, symlink_entry)
        };

        let active = HashSet::from(["lane-live".to_owned()]);
        let sweep = sweep_orphaned_env_files_in_dirs(
            &[private_dir.as_path(), legacy_dir.as_path()],
            &active,
            |pid| pid == live_pid,
        );

        assert!(sweep.errors.is_empty(), "errors={:?}", sweep.errors);
        assert!(keep_private.exists(), "active live private env file kept");
        assert!(keep_legacy.exists(), "active live legacy env file kept");
        assert!(unrelated.exists(), "unrelated file untouched");
        assert!(
            !drop_inactive_private.exists(),
            "inactive lane env file removed"
        );
        assert!(!drop_dead_pid_private.exists(), "dead pid env file removed");
        assert!(!drop_legacy.exists(), "legacy orphan env file removed");
        assert_eq!(sweep.kept.len(), 2);
        assert_eq!(sweep.removed.len(), 3);

        #[cfg(unix)]
        {
            assert!(
                sentinel.exists(),
                "symlink target must never be followed or deleted"
            );
            assert!(
                std::fs::symlink_metadata(&symlink_entry).is_ok(),
                "symlink entry itself must not be removed"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
