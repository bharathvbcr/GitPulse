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

fn normalize_policy_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        return "/".to_owned();
    }
    trimmed.trim_end_matches('/').to_owned()
}

fn expand_home_prefix(raw: &str) -> Option<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home_str = home.to_string_lossy();
    let home_norm = normalize_policy_path(&home_str);
    if raw == "~" {
        return Some(home_norm);
    }
    raw.strip_prefix("~/")
        .or_else(|| raw.strip_prefix("~\\"))
        .map(|rest| {
            let rest_norm = rest.trim_end_matches('/');
            if rest_norm.is_empty() {
                home_norm
            } else {
                format!("{home_norm}/{rest_norm}")
            }
        })
}

fn path_covered_by(required: &str, candidate: &str) -> bool {
    let req_norm = normalize_policy_path(required);
    let cand_norm = normalize_policy_path(candidate);
    if req_norm.is_empty() || cand_norm.is_empty() {
        return false;
    }
    let pairs = [
        (Some(req_norm.clone()), Some(cand_norm.clone())),
        (expand_home_prefix(&req_norm), Some(cand_norm.clone())),
        (Some(req_norm), expand_home_prefix(&cand_norm)),
        (
            expand_home_prefix(required.trim()),
            expand_home_prefix(candidate.trim()),
        ),
    ];
    pairs.into_iter().any(|(req, cand)| match (req, cand) {
        (Some(r), Some(c)) if !r.is_empty() && !c.is_empty() => {
            r == c || c == "/" || r.starts_with(&format!("{c}/"))
        }
        _ => false,
    })
}

fn provider_binary_matches_owner(
    owner: crate::isolation::policy::SandboxOwner,
    program: Option<&str>,
) -> bool {
    use crate::isolation::policy::SandboxOwner;
    let Some(raw) = program.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let base = crate::isolation::provider_sandbox::normalize_provider_name(Some(raw));
    let stem = if cfg!(windows) {
        base.strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".cmd"))
            .or_else(|| base.strip_suffix(".bat"))
            .or_else(|| base.strip_suffix(".ps1"))
            .unwrap_or(base.as_str())
    } else {
        base.as_str()
    };
    match owner {
        SandboxOwner::ProviderClaude => stem == "claude",
        SandboxOwner::ProviderCodex => stem == "codex",
        SandboxOwner::ProviderAgy => stem == "agy",
        _ => false,
    }
}

/// Validates a client-supplied [`crate::isolation::policy::IsolationSpawnSpec`] against the
/// host's enforced isolation policy and any verified enterprise posture floor.
///
/// Enforced on the daemon/engine side (`start_session_with`) so a same-UID local client talking
/// directly to `waylode-ptyd` cannot bypass `Contained`/`Container` postures or enterprise floors
/// by sending `isolation: None` or a downgraded spec.
pub fn validate_spawn_spec_against_policy(
    spec: Option<&crate::isolation::policy::IsolationSpawnSpec>,
    program: Option<&str>,
    enforced: &EnforcedIsolationPolicy,
) -> Result<(), String> {
    use crate::isolation::policy::{domain_within_cap, EgressMode, IsolationPosture, SandboxOwner};

    if enforced.policy.posture == IsolationPosture::Native {
        return Ok(());
    }

    let Some(spec) = spec else {
        return Err(format!(
            "isolation policy violation: effective posture '{}' requires an isolation spec, but request supplied none",
            enforced.policy.posture.as_str()
        ));
    };

    if spec.posture.rank() < enforced.policy.posture.rank() {
        return Err(format!(
            "isolation policy violation: requested posture '{}' is below effective posture '{}'",
            spec.posture.as_str(),
            enforced.policy.posture.as_str()
        ));
    }

    if spec.owner == SandboxOwner::None {
        return Err(format!(
            "isolation policy violation: sandbox owner 'none' is not permitted under '{}' posture",
            spec.posture.as_str()
        ));
    }

    match spec.posture {
        IsolationPosture::Native => {
            return Err(format!(
                "isolation policy violation: requested posture 'native' is below effective posture '{}'",
                enforced.policy.posture.as_str()
            ));
        }
        IsolationPosture::Contained => {
            if !spec.owner.is_provider_owned() && !spec.owner.is_waylode_os_sandbox() {
                return Err(format!(
                    "isolation policy violation: sandbox owner '{}' is not valid for 'contained' posture",
                    spec.owner.as_str()
                ));
            }
            if spec.owner.is_provider_owned() && !provider_binary_matches_owner(spec.owner, program)
            {
                return Err(format!(
                    "isolation policy violation: provider sandbox owner '{}' does not match requested program '{}'",
                    spec.owner.as_str(),
                    program.unwrap_or("<default-shell>")
                ));
            }
        }
        IsolationPosture::Container => {
            if !spec.owner.is_container() {
                return Err(format!(
                    "isolation policy violation: sandbox owner '{}' is not valid for 'container' posture",
                    spec.owner.as_str()
                ));
            }
        }
    }

    // Verify all mandatory deny_read paths from effective policy and enterprise floor.
    let floor_deny_read = enforced
        .floor
        .as_ref()
        .map(|f| f.mandatory_deny_read.as_slice())
        .unwrap_or(&[]);
    for required in enforced
        .policy
        .deny_read
        .iter()
        .chain(floor_deny_read.iter())
    {
        if required.trim().is_empty() {
            continue;
        }
        let covered = spec
            .deny_read
            .iter()
            .any(|candidate| path_covered_by(required, candidate));
        if !covered {
            return Err(format!(
                "isolation policy violation: missing mandatory deny_read path '{required}'"
            ));
        }
    }

    // Verify egress mode is at least as strict as the effective policy.
    if spec.egress.mode.rank() < enforced.policy.egress.mode.rank() {
        return Err(format!(
            "isolation policy violation: requested egress mode '{}' is weaker than effective policy '{}'",
            spec.egress.mode.as_str(),
            enforced.policy.egress.mode.as_str()
        ));
    }

    // Verify enterprise floor domain cap when configured.
    if let Some(floor) = &enforced.floor {
        if !floor.allowed_domains_cap.is_empty() {
            if spec.egress.mode == EgressMode::Open {
                return Err(
                    "isolation policy violation: open egress exceeds enterprise allowed_domains_cap"
                        .to_owned(),
                );
            }
            if spec.egress.mode == EgressMode::Allowlist {
                for domain in &spec.egress.allowed_domains {
                    if !domain_within_cap(domain, &floor.allowed_domains_cap) {
                        return Err(format!(
                            "isolation policy violation: egress domain '{domain}' is outside enterprise allowed_domains_cap"
                        ));
                    }
                }
            }
        }
    }

    // Verify local/effective policy allowlist domains and deny_raw_ips are not widened.
    if enforced.policy.egress.mode == EgressMode::Allowlist
        && spec.egress.mode == EgressMode::Allowlist
    {
        for domain in &spec.egress.allowed_domains {
            if !domain_within_cap(domain, &enforced.policy.egress.allowed_domains) {
                return Err(format!(
                    "isolation policy violation: egress domain '{domain}' is outside effective policy allowed_domains"
                ));
            }
        }
        if enforced.policy.egress.deny_raw_ips && !spec.egress.deny_raw_ips {
            return Err(
                "isolation policy violation: spec cannot disable deny_raw_ips under allowlist policy"
                    .to_owned(),
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{
        ContainerRuntimeKind, EgressMode, EgressPolicy, IsolationPosture, IsolationSpawnSpec,
        ResourceLimits, SandboxOwner,
    };

    fn enforced_with(
        policy: IsolationPolicy,
        floor: Option<EnterprisePostureFloor>,
    ) -> EnforcedIsolationPolicy {
        match floor {
            Some(f) => {
                let (effective, violations) = enforce_posture_floor(&policy, &f);
                EnforcedIsolationPolicy {
                    saved_policy: policy,
                    policy: effective,
                    violations,
                    floor: Some(f),
                    trust_level: FloorTrustLevel::EnterpriseEnforced,
                    org_id: Some("acme".into()),
                }
            }
            None => EnforcedIsolationPolicy {
                saved_policy: policy.clone(),
                policy,
                violations: Vec::new(),
                floor: None,
                trust_level: FloorTrustLevel::None,
                org_id: None,
            },
        }
    }

    fn base_contained_spec(owner: SandboxOwner) -> IsolationSpawnSpec {
        IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner,
            runtime: ContainerRuntimeKind::Auto,
            egress: EgressPolicy::default(),
            limits: ResourceLimits::default(),
            repo_root: Some("/tmp/repo".into()),
            git_common_dir: None,
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            allow_write: Vec::new(),
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: None,
            egress_proxy_addr: None,
            degraded_reason: None,
        }
    }

    #[test]
    fn native_policy_allows_none_and_isolated_specs() {
        let enforced = enforced_with(IsolationPolicy::default(), None);
        assert!(validate_spawn_spec_against_policy(None, Some("/bin/sh"), &enforced).is_ok());
        let spec = base_contained_spec(SandboxOwner::WaylodeBwrap);
        assert!(
            validate_spawn_spec_against_policy(Some(&spec), Some("/bin/sh"), &enforced).is_ok()
        );
    }

    #[test]
    fn contained_policy_rejects_none_and_downgraded_posture_or_owner() {
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            ..Default::default()
        };
        let enforced = enforced_with(policy, None);

        let err = validate_spawn_spec_against_policy(None, Some("/usr/bin/touch"), &enforced)
            .unwrap_err();
        assert!(err.contains("isolation policy violation"), "{err}");

        let mut native_spec = base_contained_spec(SandboxOwner::WaylodeBwrap);
        native_spec.posture = IsolationPosture::Native;
        native_spec.egress.mode = EgressMode::DenyAll;
        assert!(
            validate_spawn_spec_against_policy(Some(&native_spec), Some("/bin/sh"), &enforced)
                .is_err()
        );

        let mut none_owner = base_contained_spec(SandboxOwner::None);
        none_owner.egress.mode = EgressMode::DenyAll;
        let err = validate_spawn_spec_against_policy(Some(&none_owner), Some("/bin/sh"), &enforced)
            .unwrap_err();
        assert!(err.contains("owner 'none'"), "{err}");

        let mut container_owner_in_contained = base_contained_spec(SandboxOwner::OciContainer);
        container_owner_in_contained.egress.mode = EgressMode::DenyAll;
        assert!(validate_spawn_spec_against_policy(
            Some(&container_owner_in_contained),
            Some("/bin/sh"),
            &enforced
        )
        .is_err());

        // Spoofed provider owner on an arbitrary binary must be rejected.
        let mut spoofed_claude = base_contained_spec(SandboxOwner::ProviderClaude);
        spoofed_claude.egress.mode = EgressMode::DenyAll;
        let err = validate_spawn_spec_against_policy(
            Some(&spoofed_claude),
            Some("/usr/bin/touch"),
            &enforced,
        )
        .unwrap_err();
        assert!(err.contains("does not match requested program"), "{err}");

        // Genuine claude binary with compliant spec succeeds without double-sandboxing.
        assert!(validate_spawn_spec_against_policy(
            Some(&spoofed_claude),
            Some("/usr/local/bin/claude"),
            &enforced
        )
        .is_ok());

        // Compliant OS sandbox spec succeeds.
        let mut compliant = base_contained_spec(SandboxOwner::WaylodeBwrap);
        compliant.egress.mode = EgressMode::DenyAll;
        assert!(
            validate_spawn_spec_against_policy(Some(&compliant), Some("/bin/sh"), &enforced)
                .is_ok()
        );
    }

    #[test]
    fn enterprise_floor_enforces_mandatory_deny_read_and_egress_caps() {
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            mandatory_deny_read: vec!["/corp/secrets".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into(), "*.example.org".into()],
            allow_break_glass_devcontainer: false,
        };
        let enforced = enforced_with(IsolationPolicy::default(), Some(floor));

        // Missing mandatory_deny_read must fail.
        let mut missing_deny = base_contained_spec(SandboxOwner::WaylodeBwrap);
        missing_deny.egress.mode = EgressMode::Allowlist;
        missing_deny.egress.allowed_domains = vec!["api.anthropic.com".into()];
        let err =
            validate_spawn_spec_against_policy(Some(&missing_deny), Some("/bin/sh"), &enforced)
                .unwrap_err();
        assert!(err.contains("mandatory deny_read"), "{err}");

        // Widened egress mode (Open) must fail.
        let mut open_egress = base_contained_spec(SandboxOwner::WaylodeBwrap);
        open_egress.deny_read = vec!["/corp/secrets".into()];
        open_egress.egress.mode = EgressMode::Open;
        let err =
            validate_spawn_spec_against_policy(Some(&open_egress), Some("/bin/sh"), &enforced)
                .unwrap_err();
        assert!(err.contains("egress mode"), "{err}");

        // Out-of-cap domain must fail.
        let mut bad_domain = base_contained_spec(SandboxOwner::WaylodeBwrap);
        bad_domain.deny_read = vec!["/corp/secrets".into()];
        bad_domain.egress.mode = EgressMode::Allowlist;
        bad_domain.egress.allowed_domains = vec!["evil.com".into()];
        let err = validate_spawn_spec_against_policy(Some(&bad_domain), Some("/bin/sh"), &enforced)
            .unwrap_err();
        assert!(err.contains("allowed_domains_cap"), "{err}");

        // Weakening deny_raw_ips under allowlist must fail.
        let mut raw_ips = base_contained_spec(SandboxOwner::WaylodeBwrap);
        raw_ips.deny_read = vec!["/corp/secrets".into()];
        raw_ips.egress.mode = EgressMode::Allowlist;
        raw_ips.egress.allowed_domains = vec!["sub.example.org".into()];
        raw_ips.egress.deny_raw_ips = false;
        assert!(
            validate_spawn_spec_against_policy(Some(&raw_ips), Some("/bin/sh"), &enforced).is_err()
        );

        // Compliant spec passes.
        let mut ok_spec = base_contained_spec(SandboxOwner::WaylodeBwrap);
        ok_spec.deny_read = vec!["/corp/secrets/".into()];
        ok_spec.egress.mode = EgressMode::Allowlist;
        ok_spec.egress.allowed_domains = vec!["sub.example.org".into()];
        assert!(
            validate_spawn_spec_against_policy(Some(&ok_spec), Some("/bin/sh"), &enforced).is_ok()
        );
    }

    #[test]
    fn container_policy_requires_container_posture_and_owner() {
        let policy = IsolationPolicy {
            posture: IsolationPosture::Container,
            ..Default::default()
        };
        let enforced = enforced_with(policy, None);

        let contained = base_contained_spec(SandboxOwner::WaylodeBwrap);
        assert!(
            validate_spawn_spec_against_policy(Some(&contained), Some("/bin/sh"), &enforced)
                .is_err()
        );

        let mut wrong_owner = base_contained_spec(SandboxOwner::WaylodeBwrap);
        wrong_owner.posture = IsolationPosture::Container;
        assert!(
            validate_spawn_spec_against_policy(Some(&wrong_owner), Some("/bin/sh"), &enforced)
                .is_err()
        );

        let mut ok_container = base_contained_spec(SandboxOwner::OciContainer);
        ok_container.posture = IsolationPosture::Container;
        assert!(validate_spawn_spec_against_policy(
            Some(&ok_container),
            Some("/bin/sh"),
            &enforced
        )
        .is_ok());
    }
}
