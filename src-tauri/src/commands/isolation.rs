use super::*;
use crate::ipc_error::CommandError;
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::backend::{probe_all_backends, BackendProbe, ContainerBackend};
use crate::isolation::devcontainer::{audit_devcontainer_in_repo, DevcontainerAudit};
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::egress_proxy::{EgressAuditEntry, EgressAuditLog};
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, save_policy, ContainerRuntimeKind, EnterprisePostureFloor,
    FloorViolation, IsolationPolicy, SignedEnterpriseFloorBundle,
};
use crate::isolation::reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const ENTERPRISE_FLOOR_FILE: &str = "enterprise-isolation-floor.json";
const ENTERPRISE_PUBKEY_FILE: &str = "enterprise-isolation-pubkey.b64";
const ENTERPRISE_KEY_ID_FILE: &str = "enterprise-isolation-pubkey.key_id";

static GLOBAL_EGRESS_AUDIT_LOG: OnceLock<EgressAuditLog> = OnceLock::new();

/// Shared in-process egress proxy audit log inspected by Settings and container lanes.
pub fn global_egress_audit_log() -> &'static EgressAuditLog {
    GLOBAL_EGRESS_AUDIT_LOG.get_or_init(EgressAuditLog::default)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FloorTrustLevel {
    #[default]
    None,
    LocalAdvisory,
    EnterpriseEnforced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcedIsolationPolicy {
    pub saved_policy: IsolationPolicy,
    pub policy: IsolationPolicy,
    pub violations: Vec<FloorViolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<EnterprisePostureFloor>,
    pub trust_level: FloorTrustLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn managed_enterprise_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/Library/Application Support/Waylode/managed")]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/waylode")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(meta.uid() == 0 && (meta.mode() & 0o022) == 0)
}

#[cfg(not(unix))]
fn is_admin_owned_non_writable(_path: &Path) -> Result<bool, String> {
    Ok(false)
}

struct VerifiedFloor {
    floor: EnterprisePostureFloor,
    org_id: String,
    trust_level: FloorTrustLevel,
}

fn read_and_verify_floor_in_dir(
    dir: &Path,
    require_admin_ownership: bool,
) -> Result<Option<VerifiedFloor>, String> {
    let bundle_path = dir.join(ENTERPRISE_FLOOR_FILE);
    if !bundle_path.exists() {
        return Ok(None);
    }
    if require_admin_ownership {
        if !is_admin_owned_non_writable(dir)? || !is_admin_owned_non_writable(&bundle_path)? {
            return Err(format!(
                "managed enterprise isolation bundle '{}' is not root-owned/non-writable",
                bundle_path.display()
            ));
        }
    }

    let raw_bundle = std::fs::read_to_string(&bundle_path)
        .map_err(|e| format!("failed to read enterprise isolation bundle: {e}"))?;
    let bundle: SignedEnterpriseFloorBundle = serde_json::from_str(&raw_bundle)
        .map_err(|e| format!("failed to parse enterprise isolation bundle: {e}"))?;

    let pubkey_path = dir.join(ENTERPRISE_PUBKEY_FILE);
    if !pubkey_path.exists() {
        return Err("enterprise isolation bundle present without pinned verifying key".to_owned());
    }
    if require_admin_ownership && !is_admin_owned_non_writable(&pubkey_path)? {
        return Err(format!(
            "managed enterprise isolation pubkey '{}' is not root-owned/non-writable",
            pubkey_path.display()
        ));
    }
    let pubkey_raw = std::fs::read_to_string(&pubkey_path)
        .map_err(|e| format!("failed to read enterprise isolation pubkey: {e}"))?;

    let key_id_path = dir.join(ENTERPRISE_KEY_ID_FILE);
    let (pinned_key_id, pubkey_b64) = if key_id_path.exists() {
        if require_admin_ownership && !is_admin_owned_non_writable(&key_id_path)? {
            return Err(format!(
                "managed enterprise key_id '{}' is not root-owned/non-writable",
                key_id_path.display()
            ));
        }
        let id = std::fs::read_to_string(&key_id_path)
            .map_err(|e| format!("failed to read enterprise key_id: {e}"))?;
        (Some(id.trim().to_owned()), pubkey_raw.trim().to_owned())
    } else if let Some((id, b64)) = pubkey_raw.trim().split_once(':') {
        (Some(id.trim().to_owned()), b64.trim().to_owned())
    } else {
        (None, pubkey_raw.trim().to_owned())
    };

    if let Some(expected_id) = pinned_key_id {
        if bundle.key_id.trim() != expected_id {
            return Err(format!(
                "enterprise isolation bundle key_id '{}' does not match pinned key_id '{}'",
                bundle.key_id, expected_id
            ));
        }
    }

    let key_bytes = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64)
        .map_err(|e| format!("invalid enterprise isolation pubkey base64: {e}"))?;
    let key_arr: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| "enterprise isolation pubkey must be 32 bytes".to_owned())?;
    let vk = VerifyingKey::from_bytes(&key_arr)
        .map_err(|e| format!("invalid Ed25519 enterprise isolation key: {e}"))?;

    bundle.verify(&vk, unix_secs_now())?;
    let trust_level = if require_admin_ownership {
        FloorTrustLevel::EnterpriseEnforced
    } else {
        FloorTrustLevel::LocalAdvisory
    };
    Ok(Some(VerifiedFloor {
        floor: bundle.floor,
        org_id: bundle.org_id,
        trust_level,
    }))
}

fn load_active_verified_floor(user_config_dir: Option<&Path>) -> Result<Option<VerifiedFloor>, String> {
    for dir in managed_enterprise_dirs() {
        if let Some(verified) = read_and_verify_floor_in_dir(&dir, true)? {
            return Ok(Some(verified));
        }
    }
    if let Some(dir) = user_config_dir {
        return read_and_verify_floor_in_dir(dir, false);
    }
    Ok(None)
}

/// Evaluates effective isolation policy from an explicit config directory (fail-closed on corrupt
/// policy JSON or invalid/expired floor bundles).
pub fn effective_isolation_policy_from_dir(
    config_dir: Option<&Path>,
) -> Result<EnforcedIsolationPolicy, String> {
    let saved_policy = match config_dir {
        Some(dir) => load_policy(dir)?,
        None => IsolationPolicy::default(),
    };
    let verified_floor = load_active_verified_floor(config_dir)?;
    match verified_floor {
        Some(vf) => {
            let (effective, violations) = enforce_posture_floor(&saved_policy, &vf.floor);
            Ok(EnforcedIsolationPolicy {
                saved_policy,
                policy: effective,
                violations,
                floor: Some(vf.floor),
                trust_level: vf.trust_level,
                org_id: Some(vf.org_id),
            })
        }
        None => Ok(EnforcedIsolationPolicy {
            saved_policy: saved_policy.clone(),
            policy: saved_policy,
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        }),
    }
}

/// Resolves the active isolation policy along with any verified posture floor.
pub fn effective_isolation_policy_with_floor() -> Result<EnforcedIsolationPolicy, String> {
    let config_dir = crate::tool_config::default_config_dir();
    effective_isolation_policy_from_dir(config_dir.as_deref())
}

/// Resolves the effective isolation policy for spawning new terminals and agent runs.
pub fn effective_isolation_policy() -> Result<IsolationPolicy, String> {
    Ok(effective_isolation_policy_with_floor()?.policy)
}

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

#[tauri::command(async)]
pub async fn cmd_isolation_set_policy(
    policy: IsolationPolicy,
    confirm_downgrade: Option<bool>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        let current = load_policy(&config_dir).map_err(CommandError::plain)?;
        if policy.posture.rank() < current.posture.rank() && !confirm_downgrade.unwrap_or(false) {
            return Err(CommandError::plain(format!(
                "downgrade confirmation required to weaken runtime isolation posture from '{}' to '{}'",
                current.posture.as_str(),
                policy.posture.as_str()
            )));
        }

        // Persist the user's saved preference without overwriting it with clamped floor overrides.
        save_policy(&config_dir, &policy).map_err(CommandError::plain)?;
        effective_isolation_policy_from_dir(Some(&config_dir)).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_enforce_floor(
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir();
        let base_policy = match requested {
            Some(p) => p,
            None => match config_dir.as_deref() {
                Some(dir) => load_policy(dir).map_err(CommandError::plain)?,
                None => IsolationPolicy::default(),
            },
        };
        let verified_floor =
            load_active_verified_floor(config_dir.as_deref()).map_err(CommandError::plain)?;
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
        let active_ids = crate::terminal::active_container_lane_ids(&state)
            .map_err(CommandError::plain)?;
        let active: HashSet<String> = active_ids.into_iter().collect();
        let allow_empty_active = active.is_empty() && confirm_empty.unwrap_or(false);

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
        reconcile_managed_lanes(&backends, &active, current_boot_id(), allow_empty_active)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_egress_log(
    limit: Option<usize>,
) -> Result<Vec<EgressAuditEntry>, IpcError> {
    off_thread(move || {
        let bounded = limit.unwrap_or(100).clamp(1, 1024);
        Ok(global_egress_audit_log().snapshot(bounded))
    })
    .await
}
