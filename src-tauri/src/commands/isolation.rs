use super::*;
use crate::ipc_error::CommandError;
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::backend::{probe_all_backends, BackendProbe, ContainerBackend};
use crate::isolation::devcontainer::{audit_devcontainer_in_repo, DevcontainerAudit};
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::egress_proxy::{EgressAuditEntry, EgressAuditLog};
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, save_policy, ContainerRuntimeKind, EgressMode,
    EgressPolicy, IsolationPolicy, ResourceLimits, SecurityPreset, SecurityPresetDescriptor,
    SignedEnterpriseFloorBundle,
};
use crate::isolation::reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
use std::collections::HashSet;
use std::path::Path;

pub use crate::isolation::effective::{
    effective_isolation_policy, effective_isolation_policy_from_dir,
    effective_isolation_policy_with_floor, global_egress_audit_log, EnforcedIsolationPolicy,
    FloorTrustLevel,
};
use crate::isolation::effective::{
    load_active_verified_floor, unix_secs_now, ENTERPRISE_FLOOR_FILE, ENTERPRISE_KEY_ID_FILE,
    ENTERPRISE_PUBKEY_FILE,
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

/// Entries named per weakening before the rest are counted, and the characters
/// kept of each. Policy entries come from the web view, so the confirmation
/// text built from them is bounded: a flood of long entries must not push the
/// change that matters out of the dialog.
const MAX_ENTRIES_NAMED: usize = 5;
const MAX_ENTRY_CHARS: usize = 80;
/// Weakenings listed in the confirmation before the rest are counted.
const MAX_WEAKENINGS_LISTED: usize = 12;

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
    let weakenings = describe_policy_weakenings(&current, &policy);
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

fn egress_audit_snapshot(log: &EgressAuditLog, limit: Option<usize>) -> Vec<EgressAuditEntry> {
    let bounded = limit.unwrap_or(100).clamp(1, 1024);
    log.snapshot(bounded)
}

#[tauri::command(async)]
pub async fn cmd_isolation_set_policy(
    policy: IsolationPolicy,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        set_isolation_policy_in_dir(&config_dir, policy, &crate::desktop::confirm::native)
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

#[tauri::command(async)]
pub async fn cmd_isolation_list_presets() -> Result<Vec<SecurityPresetDescriptor>, IpcError> {
    Ok(SecurityPreset::catalog())
}

#[tauri::command(async)]
pub async fn cmd_isolation_apply_preset(
    preset: SecurityPreset,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        // Applying a preset routes through the same Rust-owned OS confirmation dialog
        // whenever switching to `Legacy Native` or widening egress rules.
        set_isolation_policy_in_dir(
            &config_dir,
            preset.to_policy(),
            &crate::desktop::confirm::native,
        )
        .map_err(CommandError::plain)
    })
    .await
}

fn import_org_floor_in_dir(
    config_dir: &Path,
    bundle_path: &Path,
    pubkey_path: &Path,
    key_id: Option<&str>,
) -> Result<EnforcedIsolationPolicy, String> {
    use base64::Engine as _;
    use ed25519_dalek::VerifyingKey;

    let raw_bundle = std::fs::read_to_string(bundle_path).map_err(|e| {
        format!(
            "failed to read org floor bundle '{}': {e}",
            bundle_path.display()
        )
    })?;
    let bundle: SignedEnterpriseFloorBundle = serde_json::from_str(&raw_bundle)
        .map_err(|e| format!("failed to parse org floor bundle: {e}"))?;

    let raw_pubkey = std::fs::read_to_string(pubkey_path).map_err(|e| {
        format!(
            "failed to read org verifying key '{}': {e}",
            pubkey_path.display()
        )
    })?;
    let (pinned_id, pubkey_b64) =
        if let Some(explicit) = key_id.map(str::trim).filter(|s| !s.is_empty()) {
            (Some(explicit.to_owned()), raw_pubkey.trim().to_owned())
        } else if let Some((id, b64)) = raw_pubkey.trim().split_once(':') {
            (Some(id.trim().to_owned()), b64.trim().to_owned())
        } else {
            (None, raw_pubkey.trim().to_owned())
        };

    if let Some(expected_id) = &pinned_id {
        if bundle.key_id.trim() != expected_id {
            return Err(format!(
                "org floor bundle key_id '{}' does not match expected key_id '{expected_id}'",
                bundle.key_id
            ));
        }
    }

    let key_bytes = base64::engine::general_purpose::STANDARD
        .decode(&pubkey_b64)
        .map_err(|e| format!("invalid org verifying key base64: {e}"))?;
    let key_arr: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| "org verifying key must be 32 bytes".to_owned())?;
    let vk = VerifyingKey::from_bytes(&key_arr)
        .map_err(|e| format!("invalid Ed25519 org verifying key: {e}"))?;

    bundle.verify(&vk, unix_secs_now())?;

    std::fs::create_dir_all(config_dir).map_err(|e| format!("failed to create config dir: {e}"))?;
    std::fs::write(config_dir.join(ENTERPRISE_FLOOR_FILE), &raw_bundle)
        .map_err(|e| format!("failed to persist org floor bundle: {e}"))?;
    std::fs::write(config_dir.join(ENTERPRISE_PUBKEY_FILE), &pubkey_b64)
        .map_err(|e| format!("failed to persist org verifying key: {e}"))?;
    let key_id_file = config_dir.join(ENTERPRISE_KEY_ID_FILE);
    if let Some(expected_id) = pinned_id {
        std::fs::write(&key_id_file, expected_id)
            .map_err(|e| format!("failed to persist org key_id: {e}"))?;
    } else if key_id_file.exists() {
        let _ = std::fs::remove_file(&key_id_file);
    }

    effective_isolation_policy_from_dir(Some(config_dir))
}

#[tauri::command(async)]
pub async fn cmd_isolation_import_org_floor(
    bundle_path: String,
    pubkey_path: String,
    key_id: Option<String>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let b = bundle_path.trim();
        let p = pubkey_path.trim();
        if b.is_empty() || p.is_empty() {
            return Err(CommandError::plain(
                "Both org floor bundle path and verifying key path are required.",
            ));
        }
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        import_org_floor_in_dir(&config_dir, Path::new(b), Path::new(p), key_id.as_deref())
            .map_err(CommandError::plain)
    })
    .await
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
