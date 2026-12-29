// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an organization's managed files decide on this machine, in one report
//! for Settings, `wl policy status` and an administrator checking a rollout.
//!
//! Read-only and local: nothing here is sent anywhere.

use crate::enterprise_policy::{
    load_enterprise_policy, locks::ActiveLocks, locks::LockedSetting, policy_problems,
    PolicyLoadOutcome, ENTERPRISE_POLICY_FILE,
};
use crate::isolation::effective::{
    effective_isolation_policy_in_dirs, enforced, ignored_managed_files,
    load_active_verified_floor_in_dirs, managed_dirs_for, managed_enterprise_dirs,
    EnforcedIsolationPolicy, FloorTrustLevel, ENTERPRISE_FLOOR_FILE,
};
use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EnterprisePolicyState {
    /// No policy file: the person's own settings decide.
    Unmanaged,
    Managed,
    /// There is a policy file, and it could not be verified. Updates are blocked,
    /// safe defaults apply, and lockable settings cannot be changed until it is
    /// fixed.
    Rejected,
    /// This platform has no managed directory, so a policy cannot be installed.
    Unsupported,
}

/// The managed isolation floor, a separate signed file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnterpriseFloorStatus {
    pub trust_level: FloorTrustLevel,
    pub org_id: Option<String>,
    pub min_posture: Option<String>,
    /// How the saved isolation settings were tightened to meet the floor.
    pub violations: Vec<String>,
    /// Set when the isolation policy could not be read or verified. New
    /// sessions are refused then.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnterprisePolicyStatus {
    pub state: EnterprisePolicyState,
    pub path: Option<String>,
    /// Where a policy file is looked for on this platform.
    pub searched_paths: Vec<String>,
    pub reason: Option<String>,
    pub updates_disabled: bool,
    pub pinned_channel: Option<String>,
    pub custom_update_base_url: Option<String>,
    pub locked_settings: Vec<LockedSetting>,
    /// Entries of the policy that are not in force, each with the reason.
    pub problems: Vec<String>,
    pub floor: EnterpriseFloorStatus,
}

impl EnterprisePolicyStatus {
    /// Whether everything an administrator installed is in force.
    pub fn is_healthy(&self) -> bool {
        self.state != EnterprisePolicyState::Rejected
            && self.problems.is_empty()
            && self.floor.error.is_none()
    }
}

/// The report for this machine, read afresh.
pub fn current() -> EnterprisePolicyStatus {
    let dirs = managed_enterprise_dirs();
    let config_dir = crate::path_layout::config_dir();
    let mut status = report(
        &dirs,
        &load_enterprise_policy(),
        floor_in(
            &managed_dirs_for(ENTERPRISE_FLOOR_FILE),
            config_dir.as_deref(),
        ),
    );
    for file in [ENTERPRISE_POLICY_FILE, ENTERPRISE_FLOOR_FILE] {
        add_ignored(&mut status, &ignored_managed_files(file));
    }
    status
}

/// An administrator who copied a file without the right owner would otherwise
/// read "none installed" and find nothing to correct.
fn add_ignored(status: &mut EnterprisePolicyStatus, files: &[PathBuf]) {
    status.problems.extend(files.iter().map(|path| {
        format!(
            "\"{}\" is ignored: it does not belong to an administrator",
            path.display()
        )
    }));
}

/// The isolation policy with its floor. When only the person's own isolation
/// settings cannot be read, the organization's floor is still reported as what
/// it is: Settings → Agents shows the error in their file.
fn floor_in(
    dirs: &[PathBuf],
    config_dir: Option<&Path>,
) -> Result<EnforcedIsolationPolicy, String> {
    effective_isolation_policy_in_dirs(dirs, config_dir).or_else(|error| {
        let verified = load_active_verified_floor_in_dirs(dirs, config_dir).map_err(|_| error)?;
        let mut floor = enforced(IsolationPolicy::default(), verified);
        floor.violations.clear();
        Ok(floor)
    })
}

/// A floor that asks for limits its own minimum level does not apply.
fn floor_problem(floor: &EnforcedIsolationPolicy) -> Option<String> {
    let rules = floor.floor.as_ref()?;
    let limits = !rules.mandatory_deny_read.is_empty() || !rules.allowed_domains_cap.is_empty();
    (limits && rules.min_posture == IsolationPosture::Native).then(|| {
        "isolation floor: mandatory_deny_read and allowed_domains_cap do not apply to native \
         sessions; set min_posture to \"contained\" or \"container\""
            .to_owned()
    })
}

fn report(
    dirs: &[PathBuf],
    outcome: &PolicyLoadOutcome,
    floor: Result<EnforcedIsolationPolicy, String>,
) -> EnterprisePolicyStatus {
    let (state, path, reason) = match outcome {
        PolicyLoadOutcome::Absent if dirs.is_empty() => {
            (EnterprisePolicyState::Unsupported, None, None)
        }
        PolicyLoadOutcome::Absent => (EnterprisePolicyState::Unmanaged, None, None),
        PolicyLoadOutcome::Loaded { path, .. } => {
            (EnterprisePolicyState::Managed, Some(path), None)
        }
        PolicyLoadOutcome::Rejected { path, reason } => (
            EnterprisePolicyState::Rejected,
            Some(path),
            Some(reason.clone()),
        ),
    };
    let policy = outcome.loaded();
    EnterprisePolicyStatus {
        state,
        path: path.map(|p| p.display().to_string()),
        searched_paths: dirs
            .iter()
            .map(|dir| dir.join(ENTERPRISE_POLICY_FILE).display().to_string())
            .collect(),
        reason,
        updates_disabled: policy.is_some_and(|p| p.updates_disabled == Some(true)),
        pinned_channel: policy.and_then(|p| p.pinned_channel.clone()),
        custom_update_base_url: policy.and_then(|p| p.custom_update_base_url.clone()),
        locked_settings: ActiveLocks::from_outcome(outcome).settings(),
        problems: policy
            .map(policy_problems)
            .unwrap_or_default()
            .into_iter()
            .chain(floor.as_ref().ok().and_then(floor_problem))
            .collect(),
        floor: floor_status(floor),
    }
}

fn floor_status(floor: Result<EnforcedIsolationPolicy, String>) -> EnterpriseFloorStatus {
    match floor {
        Ok(enforced) => EnterpriseFloorStatus {
            trust_level: enforced.trust_level,
            org_id: enforced.org_id,
            min_posture: enforced
                .floor
                .map(|floor| floor.min_posture.as_str().to_owned()),
            violations: enforced.violations.into_iter().map(|v| v.message).collect(),
            error: None,
        },
        Err(error) => EnterpriseFloorStatus {
            trust_level: FloorTrustLevel::None,
            org_id: None,
            min_posture: None,
            violations: Vec::new(),
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enterprise_policy::parse_policy;

    fn dirs() -> Vec<PathBuf> {
        vec![PathBuf::from("/etc/waylode")]
    }

    fn no_floor() -> Result<EnforcedIsolationPolicy, String> {
        crate::isolation::effective::effective_isolation_policy_in_dirs(&[], None)
    }

    #[test]
    fn a_platform_without_a_managed_directory_is_not_called_unmanaged() {
        let absent = PolicyLoadOutcome::Absent;
        assert_eq!(
            report(&[], &absent, no_floor()).state,
            EnterprisePolicyState::Unsupported
        );
        let unmanaged = report(&dirs(), &absent, no_floor());
        assert_eq!(unmanaged.state, EnterprisePolicyState::Unmanaged);
        // Joined as the platform joins it: Windows has a different separator.
        let expected = dirs()[0].join(ENTERPRISE_POLICY_FILE);
        assert_eq!(unmanaged.searched_paths, [expected.display().to_string()]);
        assert!(unmanaged.is_healthy());
    }

    #[test]
    fn a_broken_personal_file_is_not_blamed_on_the_organization() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("isolation-policy.json"), "{").unwrap();
        assert!(effective_isolation_policy_in_dirs(&[], Some(dir.path())).is_err());
        assert!(floor_in(&[], Some(dir.path())).is_ok());
        // A floor beside the broken file is still in force, and still shown.
        crate::isolation::effective::tests::write_signed_floor(
            dir.path(),
            crate::isolation::policy::EnterprisePostureFloor {
                min_posture: IsolationPosture::Contained,
                ..Default::default()
            },
        );
        let floor = floor_in(&[], Some(dir.path())).unwrap();
        assert_eq!(floor.org_id.as_deref(), Some("acme"));
        assert_eq!(
            floor.floor.unwrap().min_posture,
            IsolationPosture::Contained
        );
        assert!(floor.violations.is_empty());
        // A floor that cannot be verified still is an error.
        std::fs::write(dir.path().join("enterprise-isolation-floor.json"), "{").unwrap();
        assert!(floor_in(&[], Some(dir.path())).is_err());
    }

    #[test]
    fn a_floor_whose_limits_do_not_apply_is_reported() {
        let status = |min_posture| {
            let mut floor = no_floor().unwrap();
            floor.floor = Some(crate::isolation::policy::EnterprisePostureFloor {
                min_posture,
                mandatory_deny_read: vec!["~/.ssh".into()],
                ..Default::default()
            });
            report(&dirs(), &PolicyLoadOutcome::Absent, Ok(floor))
        };
        assert!(!status(IsolationPosture::Native).is_healthy());
        assert!(status(IsolationPosture::Contained).is_healthy());
    }

    #[test]
    fn a_policy_entry_that_is_not_in_force_is_reported_and_unhealthy() {
        let policy = parse_policy(
            r#"{"schema_version":1,"updates_disabeld":true,
                "locked_tool_config":{"mcp":{"terminal":false,"browser":"no"},"devmap":{"disabled":true}}}"#,
        )
        .unwrap();
        let status = report(
            &dirs(),
            &PolicyLoadOutcome::Loaded {
                policy,
                path: "/etc/waylode/policy.json".into(),
            },
            no_floor(),
        );
        assert_eq!(status.state, EnterprisePolicyState::Managed);
        let locked: Vec<_> = status
            .locked_settings
            .iter()
            .map(|l| l.path.as_str())
            .collect();
        assert_eq!(locked, ["mcp.terminal"]);
        assert_eq!(status.problems.len(), 3, "{:?}", status.problems);
        for named in ["updates_disabeld", "mcp.browser", "devmap"] {
            assert!(status.problems.iter().any(|p| p.contains(named)), "{named}");
        }
        assert!(!status.is_healthy());
    }

    #[test]
    fn a_rejected_policy_and_an_unverifiable_floor_say_why() {
        let status = report(
            &dirs(),
            &PolicyLoadOutcome::Rejected {
                path: "/etc/waylode/policy.json".into(),
                reason: "is a symlink".into(),
            },
            Err("bad signature".into()),
        );
        assert_eq!(status.state, EnterprisePolicyState::Rejected);
        assert_eq!(status.reason.as_deref(), Some("is a symlink"));
        assert_eq!(status.floor.error.as_deref(), Some("bad signature"));
        assert!(!status.is_healthy());
    }

    #[test]
    fn an_ignored_file_is_named_and_is_not_healthy() {
        let mut status = report(&dirs(), &PolicyLoadOutcome::Absent, no_floor());
        add_ignored(&mut status, &[]);
        assert!(status.is_healthy());
        add_ignored(&mut status, &[dirs()[0].join(ENTERPRISE_POLICY_FILE)]);
        let [problem] = &status.problems[..] else {
            panic!("{:?}", status.problems);
        };
        assert!(problem.contains(ENTERPRISE_POLICY_FILE), "{problem}");
        assert!(problem.contains("is ignored"), "{problem}");
        assert!(!status.is_healthy());
    }
}
