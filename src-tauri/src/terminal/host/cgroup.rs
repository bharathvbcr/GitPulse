//! Linux per-terminal delegated sub-cgroup & container detection helper.
//!
//! Guards against two Linux PTY host failure modes:
//! - **`systemd-oomd` mass-kill (`herdr-core#189`):** when all PTYs share the
//!   host's cgroup with `memory.oom.group=1`, a single runaway build or test
//!   process inside one terminal causes `systemd-oomd` to kill *every* terminal
//!   held by `waylode-ptyd`. Placing each terminal child into its own delegated
//!   sub-cgroup (with `memory.oom.group=0` where writable) isolates OOM kills
//!   to that terminal alone.
//! - **Container / Distrobox escape (`herdr-core#407`):** inside Docker,
//!   Podman, Distrobox, Toolbox, LXC, or Kubernetes containers, attempting to
//!   manipulate host systemd slices or cgroup trees fails or escapes the
//!   container boundary. Container runtimes are detected before any cgroup
//!   mutation and skipped cleanly.
//!
//! On macOS, `waylode-ptyd` stays in the user's Aqua session via `setsid`
//! (never launchd / `macos_launchd.rs`, avoiding TCC/Keychain/Clipboard
//! breakage in `herdr-core#83`/`#104`), and this helper reports
//! [`CgroupPlan::SkipUnavailable`].

use std::path::{Path, PathBuf};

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

/// Decision produced by [`plan_terminal_cgroup`] / [`attach_pid_to_terminal_cgroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CgroupPlan {
    /// Placed (or planned to be placed) in a dedicated per-terminal cgroup v2
    /// directory under the host's delegated cgroup.
    DelegatedSubCgroup {
        path: PathBuf,
        oom_group_isolated: bool,
    },
    /// Running inside a container runtime; cgroup manipulation is skipped so we
    /// never attempt to escape into host systemd (`herdr-core#407`).
    SkipContainer {
        runtime: ContainerRuntime,
        reason: &'static str,
    },
    /// Platform is not Linux or no writable delegated cgroup v2 hierarchy was
    /// available; terminal runs normally without sub-cgroup isolation.
    SkipUnavailable { reason: String },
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
        "waylode-term-unknown".to_owned()
    } else {
        format!("waylode-term-{trimmed}")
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
            reason: "container runtime detected; skipping host cgroup delegation (herdr-core#407)",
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

/// Best-effort attaches `pid` to a per-terminal delegated sub-cgroup on Linux.
///
/// Never fails terminal spawn: if the OS is not Linux, if running inside a
/// container, or if the user's cgroup is not delegated/writable, returns a
/// descriptive `Skip*` plan honestly.
pub fn attach_pid_to_terminal_cgroup(session_id: &str, pid: u32) -> CgroupPlan {
    let container = detect_container();
    if container.is_container() {
        return CgroupPlan::SkipContainer {
            runtime: container,
            reason: "container runtime detected; skipping host cgroup delegation (herdr-core#407)",
        };
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (session_id, pid);
        CgroupPlan::SkipUnavailable {
            reason: "non-Linux platform uses session isolation without systemd cgroups".into(),
        }
    }

    #[cfg(target_os = "linux")]
    {
        let proc_cgroup = match std::fs::read_to_string("/proc/self/cgroup") {
            Ok(text) => text,
            Err(err) => {
                return CgroupPlan::SkipUnavailable {
                    reason: format!("cannot read /proc/self/cgroup: {err}"),
                };
            }
        };
        let rel = parse_cgroup_v2_path(&proc_cgroup);
        let plan = plan_terminal_cgroup(
            session_id,
            Path::new("/sys/fs/cgroup"),
            rel.as_deref(),
            container,
        );
        let CgroupPlan::DelegatedSubCgroup { path, .. } = plan else {
            return plan;
        };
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
        // terminals (`herdr-core#189`).
        let oom_group_isolated = std::fs::write(path.join("memory.oom.group"), b"0\n").is_ok();
        if let Err(err) = std::fs::write(path.join("cgroup.procs"), format!("{pid}\n")) {
            let _ = std::fs::remove_dir(&path);
            return CgroupPlan::SkipUnavailable {
                reason: format!(
                    "failed to move pid {pid} into sub-cgroup {}: {err}",
                    path.display()
                ),
            };
        }
        CgroupPlan::DelegatedSubCgroup {
            path,
            oom_group_isolated,
        }
    }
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
    fn container_detection_identifies_distrobox_docker_podman_and_bare_metal() {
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
                reason:
                    "container runtime detected; skipping host cgroup delegation (herdr-core#407)",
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
    fn attach_pid_is_safe_and_non_fatal_on_current_platform() {
        let plan = attach_pid_to_terminal_cgroup("term-unit-1", std::process::id());
        #[cfg(not(target_os = "linux"))]
        assert!(matches!(plan, CgroupPlan::SkipUnavailable { .. }));
        cleanup_terminal_cgroup(&plan);
    }
}
