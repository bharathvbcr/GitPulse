// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The isolation policy a spawn is held to: the saved policy, tightened by a
//! verified enterprise posture floor.
//!
//! This lives beside the isolation engine, not under `commands/`, because the
//! terminal, the orchestrator and the managed-run launcher all read it, and
//! those run in the headless binaries where the desktop's command layer does not
//! exist. `commands::isolation` re-exports it so the IPC surface is unchanged.

use crate::isolation::egress_proxy::EgressAuditLog;
use crate::isolation::git_signing_broker::SigningAuditLog;
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, EnterprisePostureFloor, FloorViolation, IsolationPolicy,
    SignedEnterpriseFloorBundle,
};
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const ENTERPRISE_FLOOR_FILE: &str = "enterprise-isolation-floor.json";
pub(crate) const ENTERPRISE_PUBKEY_FILE: &str = "enterprise-isolation-pubkey.b64";
pub(crate) const ENTERPRISE_KEY_ID_FILE: &str = "enterprise-isolation-pubkey.key_id";

static GLOBAL_EGRESS_AUDIT_LOG: OnceLock<EgressAuditLog> = OnceLock::new();
static GLOBAL_SIGNING_AUDIT_LOG: OnceLock<SigningAuditLog> = OnceLock::new();

/// Shared in-process egress proxy audit log inspected by Settings and container lanes.
pub fn global_egress_audit_log() -> &'static EgressAuditLog {
    GLOBAL_EGRESS_AUDIT_LOG.get_or_init(EgressAuditLog::default)
}

/// Shared in-process host Git signing broker audit log.
pub fn global_signing_audit_log() -> &'static SigningAuditLog {
    GLOBAL_SIGNING_AUDIT_LOG.get_or_init(SigningAuditLog::default)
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

pub(crate) fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn managed_enterprise_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Library/Application Support/Waylode/managed",
        )]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/waylode")]
    }
    #[cfg(windows)]
    {
        crate::win_private::sys::program_data_dirs()
            .into_iter()
            .map(|dir| dir.join("Waylode").join("managed"))
            .collect()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Vec::new()
    }
}

/// The [`managed_enterprise_dirs`] to read `file` from. Windows lets every user
/// create folders in `ProgramData`, so a `file` there that is not an
/// administrator's says nothing about the machine: it is passed over, or any
/// user could refuse the policy for everyone. Only the file's own owner counts.
/// An administrator's file in a folder others can write to is still refused,
/// so a folder made ready beforehand does not hide a policy.
pub(crate) fn managed_dirs_for(file: &str) -> Vec<PathBuf> {
    let mut dirs = managed_enterprise_dirs();
    dirs.retain(|dir| {
        let path = dir.join(file);
        let passed_over = is_a_users_file(&path);
        if passed_over && first_mention(&path) {
            log::warn!(
                target: "enterprise_policy",
                "ignoring '{}': it does not belong to an administrator",
                path.display()
            );
        }
        !passed_over
    });
    dirs
}

/// Whether `path` is named here for the first time. The managed files are asked
/// about on every settings read, so each ignored one is logged once.
fn first_mention(path: &Path) -> bool {
    static MENTIONED: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    MENTIONED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(path.to_path_buf())
}

#[cfg(windows)]
fn is_a_users_file(path: &Path) -> bool {
    crate::win_private::sys::is_a_users_file(path)
}

/// The managed directories elsewhere are root's: a user's file in one means
/// that something is wrong, and it is refused.
#[cfg(not(windows))]
fn is_a_users_file(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(meta.uid() == 0 && (meta.mode() & 0o022) == 0)
}

#[cfg(windows)]
pub(crate) fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    crate::win_private::sys::is_admin_owned_non_writable(path)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn is_admin_owned_non_writable(_path: &Path) -> Result<bool, String> {
    Ok(false)
}

pub(crate) fn verify_managed_paths_ownership<F>(
    dir: &Path,
    files: &[&Path],
    check: F,
) -> Result<(), String>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    let Some(parent) = dir.parent() else {
        return Err(format!(
            "managed enterprise isolation dir '{}' has no parent directory",
            dir.display()
        ));
    };
    if !check(parent)? {
        return Err(format!(
            "managed enterprise isolation parent '{}' is not root-owned/non-writable",
            parent.display()
        ));
    }
    if !check(dir)? {
        return Err(format!(
            "managed enterprise isolation dir '{}' is not root-owned/non-writable",
            dir.display()
        ));
    }
    for file in files {
        if !check(file)? {
            return Err(format!(
                "managed enterprise isolation file '{}' is not root-owned/non-writable",
                file.display()
            ));
        }
    }
    Ok(())
}

pub(crate) struct VerifiedFloor {
    pub(crate) floor: EnterprisePostureFloor,
    pub(crate) org_id: String,
    pub(crate) trust_level: FloorTrustLevel,
}

pub(crate) fn read_and_verify_floor_in_dir(
    dir: &Path,
    require_admin_ownership: bool,
) -> Result<Option<VerifiedFloor>, String> {
    let bundle_path = dir.join(ENTERPRISE_FLOOR_FILE);
    if !bundle_path.exists() {
        return Ok(None);
    }
    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[&bundle_path], is_admin_owned_non_writable)?;
    }

    let raw_bundle = std::fs::read_to_string(&bundle_path)
        .map_err(|e| format!("failed to read enterprise isolation bundle: {e}"))?;
    let bundle: SignedEnterpriseFloorBundle = serde_json::from_str(&raw_bundle)
        .map_err(|e| format!("failed to parse enterprise isolation bundle: {e}"))?;

    let pubkey_path = dir.join(ENTERPRISE_PUBKEY_FILE);
    if !pubkey_path.exists() {
        return Err("enterprise isolation bundle present without pinned verifying key".to_owned());
    }
    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[&pubkey_path], is_admin_owned_non_writable)?;
    }
    let pubkey_raw = std::fs::read_to_string(&pubkey_path)
        .map_err(|e| format!("failed to read enterprise isolation pubkey: {e}"))?;

    let key_id_path = dir.join(ENTERPRISE_KEY_ID_FILE);
    let (pinned_key_id, pubkey_b64) = if key_id_path.exists() {
        if require_admin_ownership {
            verify_managed_paths_ownership(dir, &[&key_id_path], is_admin_owned_non_writable)?;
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

pub(crate) fn load_active_verified_floor(
    user_config_dir: Option<&Path>,
) -> Result<Option<VerifiedFloor>, String> {
    load_active_verified_floor_in_dirs(&managed_dirs_for(ENTERPRISE_FLOOR_FILE), user_config_dir)
}

/// Core of [`load_active_verified_floor`] with the managed directories given
/// explicitly, the same shape as `load_enterprise_policy_in_dirs`.
fn load_active_verified_floor_in_dirs(
    managed_dirs: &[PathBuf],
    user_config_dir: Option<&Path>,
) -> Result<Option<VerifiedFloor>, String> {
    for dir in managed_dirs {
        if let Some(verified) = read_and_verify_floor_in_dir(dir, true)? {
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
    effective_isolation_policy_in_dirs(&managed_dirs_for(ENTERPRISE_FLOOR_FILE), config_dir)
}

/// Core of [`effective_isolation_policy_from_dir`] with the managed enterprise
/// directories given explicitly. Outside tests the only caller passes
/// [`managed_enterprise_dirs`]; a test passes its own (or none) so its result
/// does not depend on a floor an administrator installed on the machine
/// running it.
pub(crate) fn effective_isolation_policy_in_dirs(
    managed_dirs: &[PathBuf],
    config_dir: Option<&Path>,
) -> Result<EnforcedIsolationPolicy, String> {
    let saved_policy = match config_dir {
        Some(dir) => load_policy(dir)?,
        None => IsolationPolicy::default(),
    };
    let verified_floor = load_active_verified_floor_in_dirs(managed_dirs, config_dir)?;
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
    let config_dir = crate::path_layout::config_dir();
    effective_isolation_policy_from_dir(config_dir.as_deref())
}

/// Resolves the effective isolation policy for spawning new terminals and agent runs.
pub fn effective_isolation_policy() -> Result<IsolationPolicy, String> {
    Ok(effective_isolation_policy_with_floor()?.policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One ignored managed file does not hide the warning about another.
    #[test]
    fn each_ignored_file_is_mentioned_once() {
        let dir = Path::new("each_ignored_file_is_mentioned_once");
        let floor = dir.join(ENTERPRISE_FLOOR_FILE);
        let policy = dir.join("policy.json");
        assert!(first_mention(&policy));
        assert!(!first_mention(&policy));
        assert!(first_mention(&floor));
        assert!(!first_mention(&floor));
    }

    /// The managed directories are an argument of the core: a floor bundle in
    /// one given is read (and fails closed when it does not verify), and the
    /// same bundle is not read when the directory is not given. That is what
    /// lets a test evaluate a policy without the machine's own managed floor.
    #[test]
    fn the_managed_floor_is_read_only_from_the_directories_given() {
        let parent = tempfile::tempdir().expect("managed parent");
        let managed = parent.path().join("managed");
        std::fs::create_dir(&managed).expect("managed dir");
        std::fs::write(managed.join(ENTERPRISE_FLOOR_FILE), "{not-a-bundle")
            .expect("write unverifiable floor");
        let cfg = tempfile::tempdir().expect("config dir");

        let with_managed =
            effective_isolation_policy_in_dirs(std::slice::from_ref(&managed), Some(cfg.path()));
        assert!(
            with_managed.is_err(),
            "an unverifiable managed floor must fail closed"
        );

        let without = effective_isolation_policy_in_dirs(&[], Some(cfg.path()))
            .expect("no managed directory, no floor");
        assert!(without.floor.is_none());
        assert_eq!(without.trust_level, FloorTrustLevel::None);
        assert_eq!(without.policy, IsolationPolicy::default());
    }
}
