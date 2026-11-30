use super::*;
use crate::ipc_error::CommandError;
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::backend::{probe_all_backends, BackendProbe, ContainerBackend};
use crate::isolation::devcontainer::{audit_devcontainer_in_repo, DevcontainerAudit};
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::egress_proxy::{EgressAuditEntry, EgressAuditLog};
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, save_policy, ContainerRuntimeKind, EgressMode,
    IsolationPolicy,
};
use crate::isolation::reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
use std::collections::HashSet;
use std::path::Path;

use crate::isolation::effective::load_active_verified_floor;
pub use crate::isolation::effective::{
    effective_isolation_policy, effective_isolation_policy_from_dir,
    effective_isolation_policy_with_floor, global_egress_audit_log, EnforcedIsolationPolicy,
    FloorTrustLevel,
};

#[tauri::command(async)]
pub async fn cmd_isolation_probe_backends() -> Result<Vec<BackendProbe>, IpcError> {
    off_thread(|| Ok(probe_all_backends())).await
}

#[tauri::command(async)]
pub async fn cmd_isolation_audit_devcontainer(
    repo_path: String,
    strict: Option<bool>,
) -> Result<DevcontainerAudit, IpcError> {
    off_thread(move || {
        let trimmed = repo_path.trim();
        if trimmed.is_empty() {
            return Err(CommandError::plain("repo_path must not be empty"));
        }
        let policy = effective_isolation_policy().map_err(CommandError::plain)?;
        let strict_mode = strict.unwrap_or(!policy.break_glass_devcontainer);
        audit_devcontainer_in_repo(Path::new(trimmed), strict_mode).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_get_policy() -> Result<IsolationPolicy, IpcError> {
    off_thread(|| effective_isolation_policy().map_err(CommandError::plain)).await
}

const fn egress_mode_rank(mode: EgressMode) -> u8 {
    match mode {
        EgressMode::Open => 0,
        EgressMode::Allowlist => 1,
        EgressMode::DenyAll => 2,
    }
}

const fn egress_mode_str(mode: EgressMode) -> &'static str {
    match mode {
        EgressMode::Open => "open",
        EgressMode::Allowlist => "allowlist",
        EgressMode::DenyAll => "deny_all",
    }
}

/// Returns human-readable descriptions of every weakening change between `current` and `next`.
pub(crate) fn describe_policy_weakenings(
    current: &IsolationPolicy,
    next: &IsolationPolicy,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if next.posture.rank() < current.posture.rank() {
        reasons.push(format!(
            "posture {} -> {}",
            current.posture.as_str(),
            next.posture.as_str()
        ));
    }
    if egress_mode_rank(next.egress.mode) < egress_mode_rank(current.egress.mode) {
        reasons.push(format!(
            "egress.mode {} -> {}",
            egress_mode_str(current.egress.mode),
            egress_mode_str(next.egress.mode)
        ));
    }
    let next_deny_read: HashSet<&str> = next.deny_read.iter().map(String::as_str).collect();
    let removed_read: Vec<&str> = current
        .deny_read
        .iter()
        .map(String::as_str)
        .filter(|entry| !next_deny_read.contains(entry))
        .collect();
    if !removed_read.is_empty() {
        reasons.push(format!("removed deny_read ({})", removed_read.join(", ")));
    }
    let next_deny_write: HashSet<&str> = next.deny_write.iter().map(String::as_str).collect();
    let removed_write: Vec<&str> = current
        .deny_write
        .iter()
        .map(String::as_str)
        .filter(|entry| !next_deny_write.contains(entry))
        .collect();
    if !removed_write.is_empty() {
        reasons.push(format!("removed deny_write ({})", removed_write.join(", ")));
    }
    if !current.break_glass_devcontainer && next.break_glass_devcontainer {
        reasons.push("enabled break_glass_devcontainer".to_owned());
    }
    reasons
}

#[allow(dead_code)]
pub(crate) fn is_weakening_change(current: &IsolationPolicy, next: &IsolationPolicy) -> bool {
    !describe_policy_weakenings(current, next).is_empty()
}

fn set_isolation_policy_in_dir(
    config_dir: &Path,
    policy: IsolationPolicy,
    confirm_downgrade: Option<bool>,
) -> Result<EnforcedIsolationPolicy, String> {
    let current = load_policy(config_dir)?;
    let weakenings = describe_policy_weakenings(&current, &policy);
    if !weakenings.is_empty() && !confirm_downgrade.unwrap_or(false) {
        return Err(format!(
            "downgrade confirmation required to weaken runtime isolation policy ({})",
            weakenings.join("; ")
        ));
    }

    // Persist the user's saved preference without overwriting it with clamped floor overrides.
    save_policy(config_dir, &policy)?;
    effective_isolation_policy_from_dir(Some(config_dir))
}

fn enforce_floor_with_config_dir(
    config_dir: Option<&Path>,
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, String> {
    let base_policy = match requested {
        Some(p) => p,
        None => match config_dir {
            Some(dir) => load_policy(dir)?,
            None => IsolationPolicy::default(),
        },
    };
    let verified_floor = load_active_verified_floor(config_dir)?;
    match verified_floor {
        Some(vf) => {
            let (effective, violations) = enforce_posture_floor(&base_policy, &vf.floor);
            Ok(EnforcedIsolationPolicy {
                saved_policy: base_policy,
                policy: effective,
                violations,
                floor: Some(vf.floor),
                trust_level: vf.trust_level,
                org_id: Some(vf.org_id),
            })
        }
        None => Ok(EnforcedIsolationPolicy {
            saved_policy: base_policy.clone(),
            policy: base_policy,
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        }),
    }
}

fn reconcile_lanes_with_backends(
    backends: &[&dyn ContainerBackend],
    active_ids: Vec<String>,
    confirm_empty: Option<bool>,
) -> Result<ReconcileReport, String> {
    let active: HashSet<String> = active_ids.into_iter().collect();
    let allow_empty_active = active.is_empty() && confirm_empty.unwrap_or(false);
    reconcile_managed_lanes(backends, &active, current_boot_id(), allow_empty_active)
}

fn egress_audit_snapshot(log: &EgressAuditLog, limit: Option<usize>) -> Vec<EgressAuditEntry> {
    let bounded = limit.unwrap_or(100).clamp(1, 1024);
    log.snapshot(bounded)
}

#[tauri::command(async)]
pub async fn cmd_isolation_set_policy(
    policy: IsolationPolicy,
    confirm_downgrade: Option<bool>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        set_isolation_policy_in_dir(&config_dir, policy, confirm_downgrade)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_enforce_floor(
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir();
        enforce_floor_with_config_dir(config_dir.as_deref(), requested).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_reconcile_lanes(
    state: State<'_, crate::terminal::TerminalSessions>,
    confirm_empty: Option<bool>,
) -> Result<ReconcileReport, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let active_ids =
            crate::terminal::active_container_lane_ids(&state).map_err(CommandError::plain)?;

        let apple = AppleContainerBackend::new();
        let orbstack = OciCliBackend::new(ContainerRuntimeKind::Orbstack);
        let docker = OciCliBackend::new(ContainerRuntimeKind::Docker);
        let podman = OciCliBackend::new(ContainerRuntimeKind::Podman);
        let colima = OciCliBackend::new(ContainerRuntimeKind::Colima);
        let rancher = OciCliBackend::new(ContainerRuntimeKind::Rancher);
        let kiri = OciCliBackend::new(ContainerRuntimeKind::Kiri);
        let backends: [&dyn ContainerBackend; 7] = [
            &apple, &orbstack, &docker, &podman, &colima, &rancher, &kiri,
        ];
        reconcile_lanes_with_backends(&backends, active_ids, confirm_empty)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_egress_log(
    limit: Option<usize>,
) -> Result<Vec<EgressAuditEntry>, IpcError> {
    off_thread(move || Ok(egress_audit_snapshot(global_egress_audit_log(), limit))).await
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
