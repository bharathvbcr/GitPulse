// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::ipc_error::CommandError;
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::backend::{probe_all_backends, BackendProbe, ContainerBackend};
use crate::isolation::devcontainer::{audit_devcontainer_in_repo, DevcontainerAudit};
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::egress_proxy::EgressAuditEntry;
use crate::isolation::git_signing_broker::SigningAuditEntry;
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, save_policy, ContainerRuntimeKind, EgressMode,
    EgressPolicy, IsolationPolicy, ResourceLimits,
};
use crate::isolation::reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
use crate::isolation::signing_profile;
use crate::terminal::{control_async, TerminalSessions};
use std::collections::HashSet;
use std::path::Path;
use tauri::State;

use crate::isolation::effective::load_active_verified_floor;
pub use crate::isolation::effective::{
    effective_isolation_policy, effective_isolation_policy_from_dir,
    effective_isolation_policy_with_floor, global_egress_audit_log, global_signing_audit_log,
    EnforcedIsolationPolicy, FloorTrustLevel, IsolationAudit,
};

#[tauri::command(async)]
pub async fn cmd_isolation_probe_backends() -> Result<Vec<BackendProbe>, IpcError> {
    off_thread(|| Ok(probe_all_backends())).await
}

fn audit_devcontainer_for_repo(
    repo_path: &str,
    strict: Option<bool>,
    policy: &IsolationPolicy,
) -> Result<DevcontainerAudit, CommandError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("repo_path must not be empty"));
    }
    let repo = validate_repo(trimmed)?;
    // The caller may ask for more than the policy does, never for less.
    let strict_mode = strict.unwrap_or(false) || !policy.break_glass_devcontainer;
    audit_devcontainer_in_repo(&repo, strict_mode).map_err(CommandError::plain)
}

#[tauri::command(async)]
pub async fn cmd_isolation_audit_devcontainer(
    repo_path: String,
    strict: Option<bool>,
) -> Result<DevcontainerAudit, IpcError> {
    off_thread(move || {
        let policy = effective_isolation_policy().map_err(CommandError::plain)?;
        audit_devcontainer_for_repo(&repo_path, strict, &policy)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_get_policy() -> Result<IsolationPolicy, IpcError> {
    // As written, not as expanded for a spawn: the web view may save what it is shown.
    off_thread(|| {
        effective_isolation_policy_with_floor()
            .map(|enforced| enforced.policy)
            .map_err(CommandError::plain)
    })
    .await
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

/// Entries named per weakening before the rest are counted, and the characters
/// kept of each. Policy entries come from the web view, so the confirmation
/// text built from them is bounded: a flood of long entries must not push the
/// change that matters out of the dialog.
const MAX_ENTRIES_NAMED: usize = 5;
const MAX_ENTRY_CHARS: usize = 80;
/// Weakenings listed in the confirmation before the rest are counted.
const MAX_WEAKENINGS_LISTED: usize = 12;

const SIGNING_ENABLED: &str = "enabled scoped_git_signing";
const SIGNING_PROFILE_CHANGED: &str = "changed host_signing_profile";

/// One policy entry as the confirmation shows it: control characters dropped
/// (they could reshape the dialog text) and the length capped.
fn printable_entry(entry: &str) -> String {
    let clean: String = entry.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= MAX_ENTRY_CHARS {
        return clean;
    }
    let mut cut: String = clean.chars().take(MAX_ENTRY_CHARS).collect();
    cut.push('…');
    cut
}

/// Up to [`MAX_ENTRIES_NAMED`] entries, then how many more there are.
fn named_entries<'a>(entries: impl ExactSizeIterator<Item = &'a str>) -> String {
    let total = entries.len();
    let mut named: Vec<String> = entries
        .take(MAX_ENTRIES_NAMED)
        .map(printable_entry)
        .collect();
    if total > MAX_ENTRIES_NAMED {
        named.push(format!("and {} more", total - MAX_ENTRIES_NAMED));
    }
    named.join(", ")
}

/// The entries of `next` that `current` does not have.
fn added_entries<'a>(current: &[String], next: &'a [String]) -> Vec<&'a str> {
    let had: HashSet<&str> = current.iter().map(String::as_str).collect();
    next.iter()
        .map(String::as_str)
        .filter(|entry| !had.contains(entry))
        .collect()
}

/// Every change from `current` to `next` that widens what a session may reach,
/// write or consume, as text for the confirmation.
///
/// `next` is destructured field by field, so a field added to the policy does
/// not compile here until it is classified as a weakening or not.
pub(crate) fn describe_policy_weakenings(
    current: &IsolationPolicy,
    next: &IsolationPolicy,
) -> Vec<String> {
    let IsolationPolicy {
        posture,
        // The engine is not ordered by strength (an OCI bridge, a microVM and a
        // remote host each limit different things), so changing it is not
        // classified here. What it changes about egress is reported per session
        // by `IsolationSpawnSpec::effective`.
        runtime: _,
        egress,
        limits,
        deny_read,
        deny_write,
        writable_roots,
        allow_devcontainer,
        break_glass_devcontainer,
        scoped_git_signing,
        host_signing_profile,
        protect_repo_env,
        repo_env_readable,
        scrub_agent_credentials,
    } = next;
    let EgressPolicy {
        mode,
        allowed_domains,
        deny_raw_ips,
        inject_credential_origins,
        credential_bindings,
    } = egress;
    let ResourceLimits {
        memory_mib,
        cpus,
        pids_limit,
    } = limits;

    let mut reasons = Vec::new();
    if posture.rank() < current.posture.rank() {
        reasons.push(format!(
            "posture {} -> {}",
            current.posture.as_str(),
            posture.as_str()
        ));
    }
    if egress_mode_rank(*mode) < egress_mode_rank(current.egress.mode) {
        reasons.push(format!(
            "egress.mode {} -> {}",
            egress_mode_str(current.egress.mode),
            egress_mode_str(*mode)
        ));
    }
    let added_domains = added_entries(&current.egress.allowed_domains, allowed_domains);
    if !added_domains.is_empty() {
        reasons.push(format!(
            "allow egress to {}",
            named_entries(added_domains.into_iter())
        ));
    }
    if current.egress.deny_raw_ips && !deny_raw_ips {
        reasons.push("allow egress to raw IP addresses".to_owned());
    }
    let added_origins = added_entries(
        &current.egress.inject_credential_origins,
        inject_credential_origins,
    );
    if !added_origins.is_empty() {
        reasons.push(format!(
            "inject credentials into requests to {}",
            named_entries(added_origins.into_iter())
        ));
    }
    let changed_bindings: Vec<&str> = credential_bindings
        .iter()
        .filter(|binding| !current.egress.credential_bindings.contains(binding))
        .map(|binding| binding.env_var.as_str())
        .collect();
    if !changed_bindings.is_empty() {
        reasons.push(format!(
            "add or change where {} is injected",
            named_entries(changed_bindings.into_iter())
        ));
    }
    let removed_read = added_entries(deny_read, &current.deny_read);
    if !removed_read.is_empty() {
        reasons.push(format!(
            "removed deny_read ({})",
            named_entries(removed_read.into_iter())
        ));
    }
    let removed_write = added_entries(deny_write, &current.deny_write);
    if !removed_write.is_empty() {
        reasons.push(format!(
            "removed deny_write ({})",
            named_entries(removed_write.into_iter())
        ));
    }
    let added_roots = added_entries(&current.writable_roots, writable_roots);
    if !added_roots.is_empty() {
        reasons.push(format!(
            "allow writes under {}",
            named_entries(added_roots.into_iter())
        ));
    }
    if !current.allow_devcontainer && *allow_devcontainer {
        reasons.push("allow repository devcontainer configurations".to_owned());
    }
    if !current.break_glass_devcontainer && *break_glass_devcontainer {
        reasons.push("enabled break_glass_devcontainer".to_owned());
    }
    if !current.scoped_git_signing && *scoped_git_signing {
        reasons.push(SIGNING_ENABLED.to_owned());
    }
    if host_signing_profile.is_some() && current.host_signing_profile != *host_signing_profile {
        reasons.push(SIGNING_PROFILE_CHANGED.to_owned());
    }
    if current.protect_repo_env && !*protect_repo_env {
        reasons.push("let Contained sessions read .env files".to_owned());
    }
    let added_readable = added_entries(&current.repo_env_readable, repo_env_readable);
    if !added_readable.is_empty() {
        reasons.push(format!(
            "let Contained sessions read .env files in {}",
            named_entries(added_readable.into_iter())
        ));
    }
    if current.scrub_agent_credentials && !*scrub_agent_credentials {
        reasons.push("pass your tokens to Claude, Codex and Antigravity".to_owned());
    }
    for (name, was, now) in [
        ("memory_mib", current.limits.memory_mib, *memory_mib),
        ("cpus", u64::from(current.limits.cpus), u64::from(*cpus)),
        (
            "pids_limit",
            u64::from(current.limits.pids_limit),
            u64::from(*pids_limit),
        ),
    ] {
        if now > was {
            reasons.push(format!("raise limits.{name} {was} -> {now}"));
        }
    }
    reasons
}

/// Saves `policy`, asking `confirm` first when it weakens the saved one.
///
/// `confirm` is [`crate::desktop::confirm::native`] in production: a dialog the
/// OS draws, which page script cannot answer. The in-app settings are DOM, so
/// any script that reaches the IPC bridge could call this command with a
/// weaker policy; the decision is the dialog's, never a value the caller sends.
fn set_isolation_policy_in_dir(
    config_dir: &Path,
    policy: IsolationPolicy,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<EnforcedIsolationPolicy, String> {
    let current = load_policy(config_dir)?;
    let mut policy = policy;
    let turned_on = !current.scoped_git_signing && policy.scoped_git_signing;
    // An untouched profile is kept as it was confirmed: pinning it again on an
    // unrelated save would adopt a program that was swapped in the meantime.
    if turned_on || policy.host_signing_profile != current.host_signing_profile {
        if let Some(chosen) = &policy.host_signing_profile {
            policy.host_signing_profile = Some(signing_profile::pin_profile(chosen)?);
        }
    }
    // Signing is confirmed in its own dialog.
    let asked_about_signing = match &policy.host_signing_profile {
        Some(profile) if turned_on || current.host_signing_profile.as_ref() != Some(profile) => {
            let message = signing_profile::confirmation_message(profile);
            if !confirm("Sign with your key from the sandbox?", &message) {
                return Err(
                    "Isolation settings were not changed: signing with this program and key was not confirmed"
                        .to_owned(),
                );
            }
            true
        }
        _ => false,
    };
    let mut weakenings = describe_policy_weakenings(&current, &policy);
    if asked_about_signing {
        weakenings.retain(|reason| reason != SIGNING_ENABLED && reason != SIGNING_PROFILE_CHANGED);
    }
    if !weakenings.is_empty() {
        let mut listed: Vec<String> = weakenings
            .iter()
            .take(MAX_WEAKENINGS_LISTED)
            .map(|reason| format!("• {reason}"))
            .collect();
        if weakenings.len() > MAX_WEAKENINGS_LISTED {
            listed.push(format!(
                "• and {} more changes",
                weakenings.len() - MAX_WEAKENINGS_LISTED
            ));
        }
        let message = format!(
            "This lowers the isolation new agent and terminal sessions run under:\n\n{}\n\nOnly continue if you made this change.",
            listed.join("\n")
        );
        if !confirm("Weaken runtime isolation?", &message) {
            return Err(format!(
                "Isolation settings were not changed: weakening them was not confirmed ({})",
                weakenings.join("; ")
            ));
        }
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

fn audit_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(100).clamp(1, 1024)
}

/// The egress and signing logs of this process and of the terminal host, which
/// runs the brokers of every terminal session. A host that cannot answer is an
/// error: its sessions' entries would be missing without a word.
pub(super) fn isolation_audit(
    sessions: &TerminalSessions,
    limit: Option<usize>,
) -> Result<IsolationAudit, String> {
    let limit = audit_limit(limit);
    let own = IsolationAudit::of_this_process(limit);
    #[cfg(unix)]
    let own = own.merged(sessions.hosted_isolation_audit(limit)?, limit);
    #[cfg(not(unix))]
    let _ = sessions; // no terminal host: this process runs the brokers
    Ok(own)
}

#[tauri::command(async)]
pub async fn cmd_isolation_set_policy(
    policy: IsolationPolicy,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::path_layout::config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        if let Some(profile) = &policy.host_signing_profile {
            signing_profile::refuse_temporary(profile).map_err(CommandError::plain)?;
        }
        set_isolation_policy_in_dir(&config_dir, policy, &crate::desktop::confirm::native)
            .map_err(CommandError::plain)
    })
    .await
}

/// The person's own signing settings, to fill the form. Saving them goes
/// through [`cmd_isolation_set_policy`], which asks.
#[tauri::command(async)]
pub async fn cmd_isolation_signing_settings(
) -> Result<signing_profile::GitSigningSettings, IpcError> {
    off_thread(|| signing_profile::read_git_signing_settings().map_err(CommandError::plain)).await
}

#[tauri::command(async)]
pub async fn cmd_isolation_enforce_floor(
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::path_layout::config_dir();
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
    state: State<'_, TerminalSessions>,
    limit: Option<usize>,
) -> Result<Vec<EgressAuditEntry>, String> {
    control_async(&state, "isolation_egress_log", move |state| {
        isolation_audit(state, limit).map(|audit| audit.egress)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_signing_log(
    state: State<'_, TerminalSessions>,
    limit: Option<usize>,
) -> Result<Vec<SigningAuditEntry>, String> {
    control_async(&state, "isolation_signing_log", move |state| {
        isolation_audit(state, limit).map(|audit| audit.signing)
    })
    .await
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
