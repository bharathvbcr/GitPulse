//! Linux per-terminal delegated sub-cgroup supervisor & container detection.
//!
//! Guards against two Linux PTY host failure modes:
//! - **`systemd-oomd` mass-kill:** when all PTYs share the host's cgroup with
//!   `memory.oom.group=1`, a single runaway build or test process inside one
//!   terminal causes `systemd-oomd` to kill *every* terminal held by
//!   `waylode-ptyd`. Placing each terminal child into its own delegated
//!   sub-cgroup (`waylode-term-*` with `memory.oom.group=0` where writable)
//!   isolates OOM kills to that terminal alone.
//! - **Container / Distrobox escape:** inside Docker, Podman, Distrobox,
//!   Toolbox, LXC, or Kubernetes containers, attempting to manipulate host
//!   systemd slices or cgroup trees fails or escapes the container boundary.
//!   Container runtimes are detected before any cgroup mutation and skipped
//!   cleanly.
//!
//! On macOS, `waylode-ptyd` stays in the user's Aqua session via `setsid`
//! (never launchd), and this supervisor reports [`CgroupPlan::SkipUnavailable`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Prefix for per-terminal delegated sub-cgroup directories.
pub const TERMINAL_CGROUP_PREFIX: &str = "waylode-term-";

const DEFAULT_CGROUP_MOUNT: &str = "/sys/fs/cgroup";

/// Container runtime detected for the current process, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerRuntime {
    None,
    Docker,
    Podman,
    Distrobox,
    Toolbox,
    Kubernetes,
    Lxc,
    UnknownContainer,
}

impl ContainerRuntime {
    pub fn is_container(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Distrobox => "distrobox",
            Self::Toolbox => "toolbox",
            Self::Kubernetes => "kubernetes",
            Self::Lxc => "lxc",
            Self::UnknownContainer => "container",
        }
    }
}

/// Decision produced by [`plan_terminal_cgroup`] / [`CgroupSupervisor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CgroupPlan {
    /// Placed (or planned to be placed) in a dedicated per-terminal cgroup v2
    /// directory under the host's delegated cgroup.
    DelegatedSubCgroup {
        path: PathBuf,
        oom_group_isolated: bool,
    },
    /// Running inside a container runtime; cgroup manipulation is skipped so we
    /// never attempt to escape into host systemd.
    SkipContainer {
        runtime: ContainerRuntime,
        reason: &'static str,
    },
    /// Platform is not Linux or no writable delegated cgroup v2 hierarchy was
    /// available; terminal runs normally without sub-cgroup isolation.
    SkipUnavailable { reason: String },
}

impl CgroupPlan {
    /// Human-readable diagnostic summary suitable for daemon startup logs and
    /// host status diagnostics.
    pub fn summary(&self) -> String {
        match self {
            Self::DelegatedSubCgroup {
                path,
                oom_group_isolated,
            } => format!(
                "delegated cgroup v2 ({}, memory.oom.group={})",
                path.display(),
                if *oom_group_isolated {
                    "0"
                } else {
                    "unwritable"
                }
            ),
            Self::SkipContainer { runtime, .. } => {
                format!("skipped (container: {})", runtime.label())
            }
            Self::SkipUnavailable { reason } => format!("skipped ({reason})"),
        }
    }
}

/// Pure container detection from filesystem/cgroup markers, testable on every OS.
pub fn detect_container_from_inputs(
    has_dockerenv: bool,
    containerenv_content: Option<&str>,
    proc_cgroup: &str,
) -> ContainerRuntime {
    if let Some(content) = containerenv_content {
        let lower = content.to_ascii_lowercase();
        if lower.contains("distrobox") {
            return ContainerRuntime::Distrobox;
        }
        if lower.contains("toolbox") {
            return ContainerRuntime::Toolbox;
        }
        if lower.contains("podman") || lower.contains("engine=") {
            return ContainerRuntime::Podman;
        }
        return ContainerRuntime::UnknownContainer;
    }

    let cgroup_lower = proc_cgroup.to_ascii_lowercase();
    if cgroup_lower.contains("distrobox") {
        return ContainerRuntime::Distrobox;
    }
    if cgroup_lower.contains("toolbox") {
        return ContainerRuntime::Toolbox;
    }
    if cgroup_lower.contains("kubepods") {
        return ContainerRuntime::Kubernetes;
    }
    if cgroup_lower.contains("docker") || has_dockerenv {
        return ContainerRuntime::Docker;
    }
    if cgroup_lower.contains("libpod") || cgroup_lower.contains("podman") {
        return ContainerRuntime::Podman;
    }
    if cgroup_lower.contains("/lxc/") || cgroup_lower.contains("lxc.payload") {
        return ContainerRuntime::Lxc;
    }
    if cgroup_lower.contains("containerd") {
        return ContainerRuntime::UnknownContainer;
    }

    ContainerRuntime::None
}

/// Detects whether the current process runs inside a Linux container.
///
/// Inspects only kernel/container marker files (`/.dockerenv`,
/// `/run/.containerenv`, `/proc/1/cgroup`) and never reads ambient user
/// environment variables.
pub fn detect_container() -> ContainerRuntime {
    #[cfg(target_os = "linux")]
    {
        let has_dockerenv = Path::new("/.dockerenv").exists();
        let containerenv = std::fs::read_to_string("/run/.containerenv").ok();
        let proc_cgroup = std::fs::read_to_string("/proc/1/cgroup").unwrap_or_default();
        detect_container_from_inputs(has_dockerenv, containerenv.as_deref(), &proc_cgroup)
    }
    #[cfg(not(target_os = "linux"))]
    {
        ContainerRuntime::None
    }
}

/// Extracts the unified cgroup v2 relative path (`0::<path>`) from
/// `/proc/self/cgroup` content.
pub fn parse_cgroup_v2_path(proc_self_cgroup: &str) -> Option<String> {
    for line in proc_self_cgroup.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("0::") {
            let clean = rest.trim();
            if !clean.is_empty() && clean.starts_with('/') {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

/// Sanitizes a terminal `session_id` into a safe single path component for a
/// sub-cgroup directory (`waylode-term-<safe>`), preventing traversal.
pub fn sanitize_session_unit_name(session_id: &str) -> String {
    let safe: String = session_id
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim_matches('_');
    if trimmed.is_empty() {
        format!("{TERMINAL_CGROUP_PREFIX}unknown")
    } else {
        format!("{TERMINAL_CGROUP_PREFIX}{trimmed}")
    }
}

/// Pure planner computing where a terminal's delegated sub-cgroup should live.
pub fn plan_terminal_cgroup(
    session_id: &str,
    cgroup_mount: &Path,
    self_cgroup_rel: Option<&str>,
    container: ContainerRuntime,
) -> CgroupPlan {
    if container.is_container() {
        return CgroupPlan::SkipContainer {
            runtime: container,
            reason: "container runtime detected; skipping host cgroup delegation",
        };
    }

    let Some(rel) = self_cgroup_rel else {
        return CgroupPlan::SkipUnavailable {
            reason: "cgroup v2 unified hierarchy not present".into(),
        };
    };

    let rel_trimmed = rel.trim_start_matches('/');
    if rel_trimmed.is_empty() {
        return CgroupPlan::SkipUnavailable {
            reason: "host runs in root cgroup without delegated user slice".into(),
        };
    }

    let parent_dir = cgroup_mount.join(rel_trimmed);
    let unit = sanitize_session_unit_name(session_id);
    let sub_path = parent_dir.join(unit);

    CgroupPlan::DelegatedSubCgroup {
        path: sub_path,
        oom_group_isolated: true,
    }
}

/// Supervises per-terminal delegated cgroups for `waylode-ptyd`: attaches new
/// Linux PTY PIDs into `waylode-term-*` sub-cgroups with `memory.oom.group=0`,
/// removes them on session exit, and sweeps empty leftover `waylode-term-*`
/// directories during daemon startup.
pub struct CgroupSupervisor {
    cgroup_mount: PathBuf,
    container: ContainerRuntime,
    parent_dir: Option<PathBuf>,
    startup_plan: CgroupPlan,
    active: Mutex<HashMap<String, CgroupPlan>>,
}

impl CgroupSupervisor {
    /// Detects container runtime and delegated cgroup v2 availability for the
    /// current host process.
    pub fn detect() -> Self {
        let container = detect_container();
        if container.is_container() {
            return Self::with_root(PathBuf::from(DEFAULT_CGROUP_MOUNT), None, container);
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {
                cgroup_mount: PathBuf::from(DEFAULT_CGROUP_MOUNT),
                container,
                parent_dir: None,
                startup_plan: CgroupPlan::SkipUnavailable {
                    reason: "non-Linux platform uses session isolation without systemd cgroups"
                        .into(),
                },
                active: Mutex::default(),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let proc_cgroup = match std::fs::read_to_string("/proc/self/cgroup") {
                Ok(text) => text,
                Err(err) => {
                    return Self {
                        cgroup_mount: PathBuf::from(DEFAULT_CGROUP_MOUNT),
                        container,
                        parent_dir: None,
                        startup_plan: CgroupPlan::SkipUnavailable {
                            reason: format!("cannot read /proc/self/cgroup: {err}"),
                        },
                        active: Mutex::default(),
                    };
                }
            };
            let rel = parse_cgroup_v2_path(&proc_cgroup);
            Self::with_root(
                PathBuf::from(DEFAULT_CGROUP_MOUNT),
                rel.as_deref(),
                container,
            )
        }
    }

    /// Constructs a supervisor rooted at `cgroup_mount` with an explicit
    /// relative cgroup path and container runtime (used by [`Self::detect`] and
    /// deterministic unit tests).
    pub fn with_root(
        cgroup_mount: PathBuf,
        self_cgroup_rel: Option<&str>,
        container: ContainerRuntime,
    ) -> Self {
        if container.is_container() {
            return Self {
                cgroup_mount,
                container,
                parent_dir: None,
                startup_plan: CgroupPlan::SkipContainer {
                    runtime: container,
                    reason: "container runtime detected; skipping host cgroup delegation",
                },
                active: Mutex::default(),
            };
        }
        let Some(rel) = self_cgroup_rel else {
            return Self {
                cgroup_mount,
                container,
                parent_dir: None,
                startup_plan: CgroupPlan::SkipUnavailable {
                    reason: "cgroup v2 unified hierarchy not present".into(),
                },
                active: Mutex::default(),
            };
        };
        let rel_trimmed = rel.trim_start_matches('/');
        if rel_trimmed.is_empty() {
            return Self {
                cgroup_mount,
                container,
                parent_dir: None,
                startup_plan: CgroupPlan::SkipUnavailable {
                    reason: "host runs in root cgroup without delegated user slice".into(),
                },
                active: Mutex::default(),
            };
        }
        let parent_dir = cgroup_mount.join(rel_trimmed);
        if !parent_dir.is_dir() {
            return Self {
                cgroup_mount,
                container,
                parent_dir: None,
                startup_plan: CgroupPlan::SkipUnavailable {
                    reason: format!("delegated cgroup {} is unavailable", parent_dir.display()),
                },
                active: Mutex::default(),
            };
        }
        Self {
            cgroup_mount,
            container,
            startup_plan: CgroupPlan::DelegatedSubCgroup {
                path: parent_dir.clone(),
                oom_group_isolated: true,
            },
            parent_dir: Some(parent_dir),
            active: Mutex::default(),
        }
    }

    /// Active host-level cgroup isolation plan detected at startup.
    pub fn startup_plan(&self) -> &CgroupPlan {
        &self.startup_plan
    }

    /// Human-readable summary of the active cgroup isolation posture for
    /// startup logs and host status diagnostics.
    pub fn summary(&self) -> String {
        self.startup_plan.summary()
    }

    /// Sweeps empty leftover `waylode-term-*` directories under the host's
    /// delegated cgroup during daemon startup.
    ///
    /// Never removes a directory whose `cgroup.procs` is non-empty or that
    /// still contains live processes or child entries.
    pub fn sweep_orphans(&self) -> usize {
        if self.container.is_container() {
            return 0;
        }
        let Some(parent) = &self.parent_dir else {
            return 0;
        };
        let Ok(entries) = std::fs::read_dir(parent) else {
            return 0;
        };
        let mut swept = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(TERMINAL_CGROUP_PREFIX) || !path.is_dir() {
                continue;
            }
            // Explicit guard: never touch a cgroup with live PIDs.
            if cgroup_has_live_procs(&path) {
                continue;
            }
            if std::fs::remove_dir(&path).is_ok() {
                swept += 1;
            }
        }
        swept
    }

    /// Best-effort attaches `pid` to a per-terminal delegated sub-cgroup.
    ///
    /// Never fails terminal spawn: if running inside a container or on a
    /// non-delegated cgroup tree, returns a descriptive `Skip*` plan honestly.
    pub fn attach_pid(&self, session_id: &str, pid: u32) -> CgroupPlan {
        if self.container.is_container() {
            return self.startup_plan.clone();
        }
        let Some(parent) = &self.parent_dir else {
            return self.startup_plan.clone();
        };
        let path = parent.join(sanitize_session_unit_name(session_id));
        if let Err(err) = std::fs::create_dir_all(&path) {
            return CgroupPlan::SkipUnavailable {
                reason: format!(
                    "delegated sub-cgroup {} not writable: {err}",
                    path.display()
                ),
            };
        }
        // Explicitly isolate OOM killing to this single terminal sub-cgroup
        // (`memory.oom.group = 0`) so systemd-oomd never mass-kills sibling
        // terminals.
        let oom_group_isolated = std::fs::write(path.join("memory.oom.group"), b"0\n").is_ok();
        if let Err(err) = std::fs::write(path.join("cgroup.procs"), format!("{pid}\n")) {
            self.remove_sub_cgroup(&path);
            return CgroupPlan::SkipUnavailable {
                reason: format!(
                    "failed to move pid {pid} into sub-cgroup {}: {err}",
                    path.display()
                ),
            };
        }
        let plan = CgroupPlan::DelegatedSubCgroup {
            path,
            oom_group_isolated,
        };
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session_id.to_owned(), plan.clone());
        plan
    }

    /// Removes the delegated sub-cgroup created for `session_id` once its
    /// process tree has exited.
    pub fn cleanup_session(&self, session_id: &str) {
        let plan = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
        if let Some(CgroupPlan::DelegatedSubCgroup { path, .. }) = plan {
            self.remove_sub_cgroup(&path);
        }
    }

    fn remove_sub_cgroup(&self, path: &Path) {
        // On real Linux cgroupfs, `rmdir` removes an empty cgroup directly
        // even though kernel virtual files exist inside it, and refuses with
        // EBUSY if any process remains.
        if std::fs::remove_dir(path).is_ok() {
            return;
        }
        // In non-cgroupfs test roots (e.g. a TempDir), remove only the two
        // synthetic control files we created so `remove_dir` can succeed when
        // no other entries remain.
        if self.cgroup_mount != Path::new(DEFAULT_CGROUP_MOUNT) {
            let _ = std::fs::remove_file(path.join("memory.oom.group"));
            let _ = std::fs::remove_file(path.join("cgroup.procs"));
            let _ = std::fs::remove_dir(path);
        }
    }
}

/// Returns `true` when `dir/cgroup.procs` exists and lists at least one PID.
fn cgroup_has_live_procs(dir: &Path) -> bool {
    match std::fs::read_to_string(dir.join("cgroup.procs")) {
        Ok(content) => !content.trim().is_empty(),
        Err(_) => false,
    }
}

/// Best-effort attaches `pid` to a per-terminal delegated sub-cgroup on Linux.
pub fn attach_pid_to_terminal_cgroup(session_id: &str, pid: u32) -> CgroupPlan {
    CgroupSupervisor::detect().attach_pid(session_id, pid)
}

/// Removes an empty delegated sub-cgroup created for a terminal once its
/// process tree has exited.
pub fn cleanup_terminal_cgroup(plan: &CgroupPlan) {
    if let CgroupPlan::DelegatedSubCgroup { path, .. } = plan {
        let _ = std::fs::remove_dir(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_detection_identifies_all_runtimes_and_bare_metal() {
        assert_eq!(
            detect_container_from_inputs(
                false,
                None,
                "0::/user.slice/user-1000.slice/session-1.scope\n"
            ),
            ContainerRuntime::None
        );
        assert_eq!(
            detect_container_from_inputs(
                false,
                Some("engine=\"podman\"\nname=\"distrobox-dev\"\n"),
                "0::/\n"
            ),
            ContainerRuntime::Distrobox
        );
        assert_eq!(
            detect_container_from_inputs(
                false,
                Some("engine=\"podman\"\nname=\"fedora-toolbox-41\"\n"),
                ""
            ),
            ContainerRuntime::Toolbox
        );
        assert_eq!(
            detect_container_from_inputs(true, None, "0::/\n"),
            ContainerRuntime::Docker
        );
        assert_eq!(
            detect_container_from_inputs(
                false,
                None,
                "0::/kubepods.slice/kubepods-burstable.slice\n"
            ),
            ContainerRuntime::Kubernetes
        );
        assert_eq!(
            detect_container_from_inputs(false, None, "0::/machine.slice/libpod-abc.scope\n"),
            ContainerRuntime::Podman
        );
        assert_eq!(
            detect_container_from_inputs(false, None, "0::/lxc.payload.test\n"),
            ContainerRuntime::Lxc
        );
    }

    #[test]
    fn cgroup_v2_path_parsing_and_unit_sanitization() {
        assert_eq!(
            parse_cgroup_v2_path("0::/user.slice/user-1000.slice/user@1000.service/app.slice\n"),
            Some("/user.slice/user-1000.slice/user@1000.service/app.slice".into())
        );
        assert_eq!(parse_cgroup_v2_path("1:name=systemd:/user.slice\n"), None);
        assert_eq!(
            sanitize_session_unit_name("term-1-a"),
            "waylode-term-term-1-a"
        );
        assert_eq!(
            sanitize_session_unit_name("../../etc/passwd"),
            "waylode-term-etc_passwd"
        );
        assert_eq!(sanitize_session_unit_name("..."), "waylode-term-unknown");
    }

    #[test]
    fn planner_skips_containers_and_builds_delegated_sub_cgroup_on_host() {
        let mount = Path::new("/sys/fs/cgroup");
        assert_eq!(
            plan_terminal_cgroup(
                "term-1-a",
                mount,
                Some("/user.slice/user-1000.slice/app.slice"),
                ContainerRuntime::Distrobox
            ),
            CgroupPlan::SkipContainer {
                runtime: ContainerRuntime::Distrobox,
                reason: "container runtime detected; skipping host cgroup delegation",
            }
        );

        assert_eq!(
            plan_terminal_cgroup(
                "term-1-a",
                mount,
                Some("/user.slice/user-1000.slice/app.slice"),
                ContainerRuntime::None
            ),
            CgroupPlan::DelegatedSubCgroup {
                path: PathBuf::from(
                    "/sys/fs/cgroup/user.slice/user-1000.slice/app.slice/waylode-term-term-1-a"
                ),
                oom_group_isolated: true,
            }
        );

        assert!(matches!(
            plan_terminal_cgroup("term-1-a", mount, Some("/"), ContainerRuntime::None),
            CgroupPlan::SkipUnavailable { .. }
        ));
    }

    #[test]
    fn supervisor_attaches_pid_sets_oom_group_zero_and_cleans_up_on_exit() {
        let root = tempfile::tempdir().unwrap();
        let rel = "/user.slice/user-1000.slice/app.slice";
        let parent = root.path().join(rel.trim_start_matches('/'));
        std::fs::create_dir_all(&parent).unwrap();

        let sup = CgroupSupervisor::with_root(
            root.path().to_path_buf(),
            Some(rel),
            ContainerRuntime::None,
        );
        assert!(sup.summary().contains("delegated cgroup v2"));
        assert!(sup.summary().contains("memory.oom.group=0"));

        let plan = sup.attach_pid("term-42", 98765);
        let sub_path = match &plan {
            CgroupPlan::DelegatedSubCgroup {
                path,
                oom_group_isolated,
            } => {
                assert!(*oom_group_isolated);
                path.clone()
            }
            other => panic!("expected DelegatedSubCgroup, got {other:?}"),
        };
        assert_eq!(
            sub_path.file_name().and_then(|n| n.to_str()),
            Some("waylode-term-term-42")
        );
        assert_eq!(
            std::fs::read_to_string(sub_path.join("memory.oom.group")).unwrap(),
            "0\n"
        );
        assert_eq!(
            std::fs::read_to_string(sub_path.join("cgroup.procs")).unwrap(),
            "98765\n"
        );

        sup.cleanup_session("term-42");
        assert!(
            !sub_path.exists(),
            "sub-cgroup directory must be removed on session exit"
        );
    }

    #[test]
    fn supervisor_sweeps_empty_orphans_and_preserves_live_or_unrelated_dirs() {
        let root = tempfile::tempdir().unwrap();
        let rel = "/user.slice/user-1000.slice/app.slice";
        let parent = root.path().join(rel.trim_start_matches('/'));
        std::fs::create_dir_all(&parent).unwrap();

        // Empty orphan directories left behind after a crash or OOM kill.
        let orphan_a = parent.join("waylode-term-old-1");
        let orphan_b = parent.join("waylode-term-old-2");
        std::fs::create_dir(&orphan_a).unwrap();
        std::fs::create_dir(&orphan_b).unwrap();

        // Non-empty directory representing a live session from another process.
        let live = parent.join("waylode-term-live-3");
        std::fs::create_dir(&live).unwrap();
        std::fs::write(live.join("cgroup.procs"), "54321\n").unwrap();

        // Unrelated empty directory must never be touched.
        let unrelated = parent.join("other-service.scope");
        std::fs::create_dir(&unrelated).unwrap();

        let sup = CgroupSupervisor::with_root(
            root.path().to_path_buf(),
            Some(rel),
            ContainerRuntime::None,
        );
        let swept = sup.sweep_orphans();
        assert_eq!(swept, 2);
        assert!(!orphan_a.exists());
        assert!(!orphan_b.exists());
        assert!(live.exists(), "live non-empty cgroup must be preserved");
        assert!(unrelated.exists(), "unrelated directory must be preserved");
    }

    #[test]
    fn supervisor_skips_containers_for_attach_and_sweep() {
        let root = tempfile::tempdir().unwrap();
        let rel = "/user.slice/user-1000.slice/app.slice";
        let parent = root.path().join(rel.trim_start_matches('/'));
        std::fs::create_dir_all(&parent).unwrap();
        let orphan = parent.join("waylode-term-orphan");
        std::fs::create_dir(&orphan).unwrap();

        for runtime in [
            ContainerRuntime::Docker,
            ContainerRuntime::Podman,
            ContainerRuntime::Distrobox,
            ContainerRuntime::Toolbox,
            ContainerRuntime::Kubernetes,
            ContainerRuntime::Lxc,
        ] {
            let sup = CgroupSupervisor::with_root(root.path().to_path_buf(), Some(rel), runtime);
            assert!(matches!(
                sup.startup_plan(),
                CgroupPlan::SkipContainer { runtime: r, .. } if *r == runtime
            ));
            assert!(sup.summary().contains(runtime.label()));
            assert_eq!(sup.sweep_orphans(), 0);
            assert!(matches!(
                sup.attach_pid("term-1", 1234),
                CgroupPlan::SkipContainer { runtime: r, .. } if r == runtime
            ));
        }
        assert!(orphan.exists(), "container mode must not mutate cgroupfs");
    }

    #[test]
    fn attach_pid_is_safe_and_non_fatal_on_current_platform() {
        let plan = attach_pid_to_terminal_cgroup("term-unit-1", std::process::id());
        #[cfg(not(target_os = "linux"))]
        assert!(matches!(plan, CgroupPlan::SkipUnavailable { .. }));
        cleanup_terminal_cgroup(&plan);
    }
}
