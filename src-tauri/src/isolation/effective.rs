//! The isolation policy a spawn is held to: the saved policy, tightened by a
//! verified enterprise posture floor.
//!
//! This lives beside the isolation engine, not under `commands/`, because the
//! terminal, the orchestrator and the managed-run launcher all read it, and
//! those run in the headless binaries where the desktop's command layer does not
//! exist. `commands::isolation` re-exports it so the IPC surface is unchanged.

use crate::isolation::egress_proxy::EgressAuditLog;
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
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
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

#[cfg(not(unix))]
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
    match std::fs::metadata(&bundle_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to stat enterprise isolation bundle '{}': {e}",
                bundle_path.display()
            ));
        }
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

impl EnforcedIsolationPolicy {
    /// Whether strict fail-closed hook and launch enforcement is active because
    /// an admin-owned signed enterprise posture floor was verified.
    pub fn is_enterprise_enforced(&self) -> bool {
        self.trust_level == FloorTrustLevel::EnterpriseEnforced
    }

    /// Whether this enterprise floor requires non-degraded containment because
    /// it mandates `allowed_domains_cap` or `mandatory_deny_read`.
    pub fn requires_non_degraded_launch(&self) -> bool {
        self.is_enterprise_enforced()
            && self.floor.as_ref().is_some_and(|floor| {
                !floor.allowed_domains_cap.is_empty() || !floor.mandatory_deny_read.is_empty()
            })
    }
}

/// Returns whether strict fail-closed hook mode is active for `config_dir`.
///
/// Activated automatically whenever `effective_isolation_policy_from_dir`
/// verifies a managed floor with [`FloorTrustLevel::EnterpriseEnforced`]. If a
/// managed enterprise floor file exists on disk and fails verification, this
/// fails closed into strict mode rather than silently degrading to open hooks.
pub fn strict_hook_mode_from_dir(config_dir: Option<&Path>) -> bool {
    match effective_isolation_policy_from_dir(config_dir) {
        Ok(enforced) => enforced.is_enterprise_enforced(),
        Err(_) => managed_enterprise_dirs().iter().any(|dir| {
            !matches!(
                std::fs::metadata(dir.join(ENTERPRISE_FLOOR_FILE)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
        }),
    }
}

/// Resolves whether strict fail-closed hook mode is active for the default config directory.
pub fn strict_hook_mode() -> bool {
    let config_dir = crate::tool_config::default_config_dir();
    strict_hook_mode_from_dir(config_dir.as_deref())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::IsolationPosture;

    fn sample_enforced(
        trust_level: FloorTrustLevel,
        floor: Option<EnterprisePostureFloor>,
    ) -> EnforcedIsolationPolicy {
        EnforcedIsolationPolicy {
            saved_policy: IsolationPolicy::default(),
            policy: IsolationPolicy::default(),
            violations: Vec::new(),
            floor,
            trust_level,
            org_id: (trust_level != FloorTrustLevel::None).then(|| "acme".to_owned()),
        }
    }

    #[test]
    fn enterprise_enforced_activates_strict_and_non_degraded_checks() {
        let none = sample_enforced(FloorTrustLevel::None, None);
        assert!(!none.is_enterprise_enforced());
        assert!(!none.requires_non_degraded_launch());

        let advisory = sample_enforced(
            FloorTrustLevel::LocalAdvisory,
            Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Contained,
                mandatory_deny_read: vec!["~/.ssh".into()],
                allowed_domains_cap: vec!["api.anthropic.com".into()],
                allow_break_glass_devcontainer: false,
            }),
        );
        assert!(!advisory.is_enterprise_enforced());
        assert!(!advisory.requires_non_degraded_launch());

        let enterprise_empty_caps = sample_enforced(
            FloorTrustLevel::EnterpriseEnforced,
            Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Contained,
                mandatory_deny_read: Vec::new(),
                allowed_domains_cap: Vec::new(),
                allow_break_glass_devcontainer: false,
            }),
        );
        assert!(enterprise_empty_caps.is_enterprise_enforced());
        assert!(!enterprise_empty_caps.requires_non_degraded_launch());

        let enterprise_domains = sample_enforced(
            FloorTrustLevel::EnterpriseEnforced,
            Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Contained,
                mandatory_deny_read: Vec::new(),
                allowed_domains_cap: vec!["api.anthropic.com".into()],
                allow_break_glass_devcontainer: false,
            }),
        );
        assert!(enterprise_domains.requires_non_degraded_launch());

        let enterprise_deny_read = sample_enforced(
            FloorTrustLevel::EnterpriseEnforced,
            Some(EnterprisePostureFloor {
                min_posture: IsolationPosture::Contained,
                mandatory_deny_read: vec!["~/.aws".into()],
                allowed_domains_cap: Vec::new(),
                allow_break_glass_devcontainer: false,
            }),
        );
        assert!(enterprise_deny_read.requires_non_degraded_launch());
    }

    #[test]
    fn strict_hook_mode_from_dir_is_false_without_managed_enterprise_floor() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!strict_hook_mode_from_dir(Some(dir.path())));
    }

    #[test]
    fn signed_local_advisory_bundle_does_not_activate_strict_hook_mode() {
        use crate::isolation::policy::SignedEnterpriseFloorBundle;
        use ed25519_dalek::{Signer as _, SigningKey};

        let dir = tempfile::tempdir().unwrap();
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            mandatory_deny_read: vec!["~/.ssh".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        };
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "acme".into(),
            floor,
            issued_at: unix_secs_now().saturating_sub(60),
            expires_at: unix_secs_now().saturating_add(3600),
            key_id: "key-1".into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = signing_key.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        std::fs::write(
            dir.path().join(ENTERPRISE_FLOOR_FILE),
            serde_json::to_string(&bundle).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(ENTERPRISE_PUBKEY_FILE),
            base64::engine::general_purpose::STANDARD.encode(verifying_key.to_bytes()),
        )
        .unwrap();

        let enforced = effective_isolation_policy_from_dir(Some(dir.path())).unwrap();
        assert_eq!(enforced.trust_level, FloorTrustLevel::LocalAdvisory);
        assert!(!enforced.is_enterprise_enforced());
        assert!(!strict_hook_mode_from_dir(Some(dir.path())));
    }
}
