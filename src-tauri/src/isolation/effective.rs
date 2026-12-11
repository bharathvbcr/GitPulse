//! The isolation policy a spawn is held to: the saved policy, tightened by a
//! verified enterprise posture floor.
//!
//! This lives beside the isolation engine, not under `commands/`, because the
//! terminal, the orchestrator and the managed-run launcher all read it, and
//! those run in the headless binaries where the desktop's command layer does not
//! exist. `commands::isolation` re-exports it so the IPC surface is unchanged.

use crate::isolation::egress_proxy::EgressAuditLog;
use crate::isolation::policy::{
    domain_within_cap, enforce_posture_floor, expand_tilde_path, load_policy,
    path_conflicts_with_deny_read, resolve_git_toplevel, EgressMode, EnterprisePostureFloor,
    FloorViolation, IsolationPolicy, IsolationPosture, IsolationSpawnSpec, SandboxOwner,
    SignedEnterpriseFloorBundle,
};
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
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

fn policy_path_variants(raw: &str, canonicalize_existing: bool) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return out;
    }
    let norm = normalize_policy_path(trimmed);
    if !norm.is_empty() {
        out.push(norm);
    }
    if let Some(expanded) = expand_tilde_path(trimmed) {
        let exp_str = normalize_policy_path(&expanded.to_string_lossy());
        if !exp_str.is_empty() && !out.contains(&exp_str) {
            out.push(exp_str);
        }
        if canonicalize_existing {
            if let Ok(canon) = crate::engine::process::canonicalize_plain(&expanded) {
                let canon_str = normalize_policy_path(&canon.to_string_lossy());
                if !canon_str.is_empty() && !out.contains(&canon_str) {
                    out.push(canon_str);
                }
            }
        }
    } else if canonicalize_existing {
        let path = Path::new(trimmed);
        if let Ok(canon) = crate::engine::process::canonicalize_plain(path) {
            let canon_str = normalize_policy_path(&canon.to_string_lossy());
            if !canon_str.is_empty() && !out.contains(&canon_str) {
                out.push(canon_str);
            }
        }
    }
    out
}

fn is_same_or_subpath(child: &str, parent: &str) -> bool {
    if child.is_empty() || parent.is_empty() {
        return false;
    }
    if parent == "/" {
        return child.starts_with('/');
    }
    child == parent || child.starts_with(&format!("{parent}/"))
}

fn deny_list_covers(spec_deny: &[String], required: &str) -> bool {
    let req_variants = policy_path_variants(required, false);
    if req_variants.is_empty() {
        return true;
    }
    spec_deny.iter().any(|entry| {
        let entry_variants = policy_path_variants(entry, false);
        req_variants.iter().any(|req_v| {
            entry_variants
                .iter()
                .any(|entry_v| is_same_or_subpath(req_v, entry_v))
        })
    })
}

fn allow_write_conflicts_with_deny_list(writable: &str, deny_list: &[String]) -> bool {
    if deny_list.is_empty() {
        return false;
    }
    let w_variants = policy_path_variants(writable, true);
    if w_variants.is_empty() {
        return false;
    }
    let mut expanded_deny = Vec::new();
    for entry in deny_list {
        expanded_deny.extend(policy_path_variants(entry, true));
    }
    w_variants.iter().any(|w_v| {
        if w_v == "/" {
            return expanded_deny.iter().any(|d| d.starts_with('/'));
        }
        path_conflicts_with_deny_read(w_v, &expanded_deny)
    })
}

fn canonical_policy_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = expand_tilde_path(trimmed).unwrap_or_else(|| PathBuf::from(trimmed));
    let canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(&expanded);
    let norm = normalize_policy_path(&canon.to_string_lossy());
    if norm.is_empty() {
        None
    } else {
        Some(norm)
    }
}

/// Normalizes an OS-sandbox `IsolationSpawnSpec`'s `repo_root` and `allow_write`
/// paths to their canonical resolved targets bound to the server-resolved `repo`.
pub(crate) fn canonicalize_os_sandbox_spec_paths(
    spec: &mut IsolationSpawnSpec,
    resolved_repo: &Path,
) {
    let repo_canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(resolved_repo);
    spec.repo_root = Some(repo_canon.to_string_lossy().into_owned());
    spec.allow_write = spec
        .allow_write
        .iter()
        .filter_map(|raw| canonical_policy_path(raw))
        .collect();
}

/// Validates a `SpawnRequest`'s optional [`IsolationSpawnSpec`] against the
/// enforced isolation policy and any verified [`EnterprisePostureFloor`].
///
/// Called centrally inside `terminal::start_session_with` so neither direct
/// `waylode-ptyd` RPC clients nor in-process callers can bypass or downgrade
/// configured containment.
pub fn validate_spawn_isolation_against_policy(
    spec: Option<&IsolationSpawnSpec>,
    enforced: &EnforcedIsolationPolicy,
    repo_root: Option<&Path>,
    program: Option<&str>,
    args: Option<&[String]>,
) -> Result<(), String> {
    let required_posture = enforced.policy.posture;
    let requested_posture = spec.map_or(IsolationPosture::Native, |s| s.posture);

    if requested_posture.rank() < required_posture.rank() {
        return Err(format!(
            "Isolation policy requires '{}' posture, but spawn request asked for '{}'",
            required_posture.as_str(),
            requested_posture.as_str()
        ));
    }

    let floor_requires_restrictions = enforced
        .floor
        .as_ref()
        .is_some_and(|f| !f.mandatory_deny_read.is_empty() || !f.allowed_domains_cap.is_empty());
    let requires_containment =
        required_posture != IsolationPosture::Native || floor_requires_restrictions;

    if requires_containment {
        let Some(spec) = spec else {
            return Err(if required_posture != IsolationPosture::Native {
                format!(
                    "Isolation policy requires '{}' posture, but spawn request omitted isolation spec",
                    required_posture.as_str()
                )
            } else {
                "Enterprise posture floor requires mandatory restrictions, but spawn request omitted isolation spec"
                    .to_owned()
            });
        };
        if spec.owner == SandboxOwner::None {
            return Err(if required_posture != IsolationPosture::Native {
                format!(
                    "Isolation policy requires '{}' posture, but spawn request specified sandbox owner 'none'",
                    required_posture.as_str()
                )
            } else {
                "Enterprise posture floor requires mandatory restrictions, but spawn request specified sandbox owner 'none'"
                    .to_owned()
            });
        }
        match spec.posture {
            IsolationPosture::Container if !spec.owner.is_container() => {
                return Err(format!(
                    "Isolation policy requires a container sandbox owner for 'container' posture, got '{}'",
                    spec.owner.as_str()
                ));
            }
            IsolationPosture::Contained
                if !(spec.owner.is_waylode_os_sandbox() || spec.owner.is_provider_owned()) =>
            {
                return Err(format!(
                    "Isolation policy requires an OS or provider sandbox owner for 'contained' posture, got '{}'",
                    spec.owner.as_str()
                ));
            }
            IsolationPosture::Native
                if !(spec.owner.is_waylode_os_sandbox()
                    || spec.owner.is_provider_owned()
                    || spec.owner.is_container()) =>
            {
                return Err(format!(
                    "Enterprise posture floor requires an enforcing sandbox owner, got '{}'",
                    spec.owner.as_str()
                ));
            }
            _ => {}
        }
        if spec.owner.is_provider_owned() {
            if !crate::isolation::provider_sandbox::owner_matches_program(
                spec.owner, program, repo_root,
            ) {
                return Err(format!(
                    "Isolation policy rejected sandbox owner '{}' for program '{}'",
                    spec.owner.as_str(),
                    program.unwrap_or("<default shell>")
                ));
            }
            crate::isolation::provider_sandbox::validate_provider_sandbox_args(spec.owner, args)?;
        }
        if let Some(raw_args) = args {
            crate::isolation::provider_sandbox::reject_bypass_args(raw_args)?;
        }
    }

    let Some(spec) = spec else {
        return Ok(());
    };

    // 1. Verify deny_read covers enforced policy + enterprise floor mandatory_deny_read.
    let mut required_deny_read = enforced.policy.deny_read.clone();
    if let Some(floor) = &enforced.floor {
        for path in &floor.mandatory_deny_read {
            if !required_deny_read.contains(path) {
                required_deny_read.push(path.clone());
            }
        }
    }

    // ProviderCodex and ProviderAgy do not enforce deny_read, deny_write, or egress
    // restrictions; reject spoofed or incompatible claims under active containment.
    if requires_containment
        && matches!(
            spec.owner,
            SandboxOwner::ProviderCodex | SandboxOwner::ProviderAgy
        )
    {
        if !required_deny_read.is_empty() {
            return Err(format!(
                "Isolation policy rejected sandbox owner '{}': provider sandbox cannot enforce required deny_read rules",
                spec.owner.as_str()
            ));
        }
        if !enforced.policy.deny_write.is_empty() {
            return Err(format!(
                "Isolation policy rejected sandbox owner '{}': provider sandbox cannot enforce required deny_write rules",
                spec.owner.as_str()
            ));
        }
        if enforced.policy.egress.mode != EgressMode::Open
            || enforced
                .floor
                .as_ref()
                .is_some_and(|f| !f.allowed_domains_cap.is_empty())
        {
            return Err(format!(
                "Isolation policy rejected sandbox owner '{}': provider sandbox cannot enforce restricted egress",
                spec.owner.as_str()
            ));
        }
    }

    for req_path in &required_deny_read {
        if !deny_list_covers(&spec.deny_read, req_path) {
            return Err(format!(
                "Isolation policy rejected spawn spec: missing required deny_read path '{req_path}'"
            ));
        }
    }

    // 2. Verify deny_write covers enforced policy deny_write.
    for req_path in &enforced.policy.deny_write {
        if !deny_list_covers(&spec.deny_write, req_path) {
            return Err(format!(
                "Isolation policy rejected spawn spec: missing required deny_write path '{req_path}'"
            ));
        }
    }

    // 3. Verify egress complies with enforced policy and enterprise floor allowed_domains_cap.
    if spec.egress.mode.rank() < enforced.policy.egress.mode.rank() {
        return Err(format!(
            "Isolation policy requires egress mode '{}' or stricter, but spawn spec requested '{}'",
            enforced.policy.egress.mode.as_str(),
            spec.egress.mode.as_str()
        ));
    }
    if enforced.policy.egress.deny_raw_ips && !spec.egress.deny_raw_ips {
        return Err(
            "Isolation policy requires deny_raw_ips=true, but spawn spec disabled it".to_owned(),
        );
    }
    if enforced.policy.egress.mode == EgressMode::Allowlist
        && spec.egress.mode == EgressMode::Allowlist
    {
        for domain in &spec.egress.allowed_domains {
            if !domain_within_cap(domain, &enforced.policy.egress.allowed_domains) {
                return Err(format!(
                    "Isolation policy rejected spawn spec: egress domain '{domain}' is not in allowed_domains"
                ));
            }
        }
    }
    if let Some(floor) = &enforced.floor {
        if !floor.allowed_domains_cap.is_empty() {
            if spec.egress.mode == EgressMode::Open {
                return Err(
                    "Enterprise posture floor forbids open egress when allowed_domains_cap is set"
                        .to_owned(),
                );
            }
            if spec.egress.mode == EgressMode::Allowlist {
                for domain in &spec.egress.allowed_domains {
                    if !domain_within_cap(domain, &floor.allowed_domains_cap) {
                        return Err(format!(
                            "Enterprise posture floor rejected spawn spec: egress domain '{domain}' exceeds allowed_domains_cap"
                        ));
                    }
                }
            }
        }
    }

    // 4. Bind spec.repo_root to the resolved repository so callers cannot widen OS sandbox mounts.
    let mut allowed_repo_canons: Vec<String> = Vec::new();
    if let Some(repo) = repo_root {
        if let Some(c) = canonical_policy_path(&repo.to_string_lossy()) {
            allowed_repo_canons.push(c);
        }
        if let Some(toplevel) = resolve_git_toplevel(repo) {
            if let Some(c) = canonical_policy_path(&toplevel.to_string_lossy()) {
                if !allowed_repo_canons.contains(&c) {
                    allowed_repo_canons.push(c);
                }
            }
        }
    }
    if let Some(raw_spec_repo) = &spec.repo_root {
        let trimmed = raw_spec_repo.trim();
        if trimmed.is_empty() {
            return Err("Isolation policy rejected spawn spec: empty repo_root".to_owned());
        }
        if Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!(
                "Isolation policy rejected spawn spec: repo_root '{trimmed}' cannot contain '..'"
            ));
        }
        if allow_write_conflicts_with_deny_list(trimmed, &required_deny_read) {
            return Err(format!(
                "Isolation policy rejected spawn spec: repo_root '{trimmed}' conflicts with deny_read"
            ));
        }
        if requires_containment && !allowed_repo_canons.is_empty() {
            let Some(spec_repo_canon) = canonical_policy_path(trimmed) else {
                return Err(format!(
                    "Isolation policy rejected spawn spec: invalid repo_root '{trimmed}'"
                ));
            };
            let spec_toplevel_canon = resolve_git_toplevel(Path::new(&spec_repo_canon))
                .and_then(|t| canonical_policy_path(&t.to_string_lossy()))
                .unwrap_or_else(|| spec_repo_canon.clone());
            let matches_resolved = allowed_repo_canons.iter().any(|r| r == &spec_repo_canon)
                && allowed_repo_canons
                    .iter()
                    .any(|r| r == &spec_toplevel_canon);
            if !matches_resolved {
                return Err(format!(
                    "Isolation policy rejected spawn spec: repo_root '{trimmed}' does not match resolved repository"
                ));
            }
        }
    }

    // 5. Verify allow_write does not traverse via '..', does not conflict with deny_read,
    //    and (under active containment) its resolved canonical target stays within
    //    repo_root and enforced writable_roots (preventing symlink escapes).
    let mut allowed_write_roots_canon: Vec<String> = allowed_repo_canons;
    for root in &enforced.policy.writable_roots {
        if let Some(c) = canonical_policy_path(root) {
            if !allowed_write_roots_canon.contains(&c) {
                allowed_write_roots_canon.push(c);
            }
        }
    }

    for raw_write in &spec.allow_write {
        let trimmed = raw_write.trim();
        if trimmed.is_empty() {
            return Err("Isolation policy rejected spawn spec: empty allow_write entry".to_owned());
        }
        if Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!(
                "Isolation policy rejected spawn spec: allow_write path '{trimmed}' cannot contain '..'"
            ));
        }
        let Some(resolved_write) = canonical_policy_path(trimmed) else {
            return Err(format!(
                "Isolation policy rejected spawn spec: invalid allow_write path '{trimmed}'"
            ));
        };
        if allow_write_conflicts_with_deny_list(trimmed, &required_deny_read)
            || allow_write_conflicts_with_deny_list(&resolved_write, &required_deny_read)
        {
            return Err(format!(
                "Isolation policy rejected spawn spec: allow_write path '{trimmed}' conflicts with deny_read"
            ));
        }
        if requires_containment {
            let permitted = allowed_write_roots_canon
                .iter()
                .any(|allowed_v| is_same_or_subpath(&resolved_write, allowed_v));
            if !permitted {
                return Err(format!(
                    "Isolation policy rejected spawn spec: allow_write path '{trimmed}' resolves outside repository and policy writable_roots"
                ));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{ContainerRuntimeKind, EgressPolicy, ResourceLimits};

    fn enforced_from(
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

    fn base_contained_spec(repo: &Path) -> IsolationSpawnSpec {
        IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: SandboxOwner::WaylodeBwrap,
            runtime: ContainerRuntimeKind::Auto,
            egress: EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            limits: ResourceLimits::default(),
            repo_root: Some(repo.to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec!["/etc/secret".into()],
            deny_write: Vec::new(),
            allow_write: vec![repo.to_string_lossy().into_owned()],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("shell".into()),
            egress_proxy_addr: None,
            degraded_reason: None,
        }
    }

    #[test]
    fn native_policy_allows_none_and_stronger_specs() {
        let repo = Path::new("/tmp/test-repo");
        let enforced = enforced_from(IsolationPolicy::default(), None);
        assert!(validate_spawn_isolation_against_policy(
            None,
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_ok());

        let spec = base_contained_spec(repo);
        assert!(validate_spawn_isolation_against_policy(
            Some(&spec),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_ok());
    }

    #[test]
    fn contained_policy_rejects_none_and_sandbox_owner_none() {
        let repo = Path::new("/tmp/test-repo");
        let enforced = enforced_from(
            IsolationPolicy {
                posture: IsolationPosture::Contained,
                egress: EgressPolicy {
                    mode: EgressMode::DenyAll,
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        );

        let err = validate_spawn_isolation_against_policy(
            None,
            &enforced,
            Some(repo),
            Some("/usr/bin/touch"),
            None,
        )
        .unwrap_err();
        assert!(err.contains("contained"), "unexpected error: {err}");

        let mut none_owner = base_contained_spec(repo);
        none_owner.owner = SandboxOwner::None;
        let err = validate_spawn_isolation_against_policy(
            Some(&none_owner),
            &enforced,
            Some(repo),
            Some("/usr/bin/touch"),
            None,
        )
        .unwrap_err();
        assert!(err.contains("none"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_posture_owner_mismatch_and_spoofed_provider_owner() {
        let repo = Path::new("/tmp/test-repo");
        let contained_enforced = enforced_from(
            IsolationPolicy {
                posture: IsolationPosture::Contained,
                ..Default::default()
            },
            None,
        );

        // Spoofing ProviderCodex for /usr/bin/touch must be rejected.
        let mut spoofed = base_contained_spec(repo);
        spoofed.owner = SandboxOwner::ProviderCodex;
        spoofed.egress = EgressPolicy::default();
        spoofed.deny_read.clear();
        assert!(validate_spawn_isolation_against_policy(
            Some(&spoofed),
            &contained_enforced,
            Some(repo),
            Some("/usr/bin/touch"),
            None,
        )
        .is_err());

        // Matching program '/usr/local/bin/codex' without '--sandbox' is rejected.
        assert!(validate_spawn_isolation_against_policy(
            Some(&spoofed),
            &contained_enforced,
            Some(repo),
            Some("/usr/local/bin/codex"),
            None,
        )
        .is_err());

        // Matching program '/usr/local/bin/codex' with '--sandbox workspace-write' passes
        // under default Contained (open egress, no deny_read).
        let codex_args = vec!["--sandbox".to_owned(), "workspace-write".to_owned()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&spoofed),
            &contained_enforced,
            Some(repo),
            Some("/usr/local/bin/codex"),
            Some(&codex_args),
        )
        .is_ok());

        // Untrusted path '/tmp/codex' with matching basename must be rejected.
        assert!(validate_spawn_isolation_against_policy(
            Some(&spoofed),
            &contained_enforced,
            Some(repo),
            Some("/tmp/codex"),
            Some(&codex_args),
        )
        .is_err());

        // ProviderCodex cannot satisfy a policy that requires deny_read or restricted egress.
        let strict_contained = enforced_from(
            IsolationPolicy {
                posture: IsolationPosture::Contained,
                deny_read: vec!["/etc/secret".into()],
                ..Default::default()
            },
            None,
        );
        let mut fake_strict_codex = spoofed.clone();
        fake_strict_codex.deny_read = vec!["/etc/secret".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&fake_strict_codex),
            &strict_contained,
            Some(repo),
            Some("/usr/local/bin/codex"),
            Some(&codex_args),
        )
        .is_err());

        // ProviderClaude requires '--settings' JSON with sandbox.enabled and failIfUnavailable.
        let mut claude_spec = base_contained_spec(repo);
        claude_spec.owner = SandboxOwner::ProviderClaude;
        claude_spec.egress = EgressPolicy::default();
        claude_spec.deny_read = vec!["/etc/secret".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&claude_spec),
            &strict_contained,
            Some(repo),
            Some("/usr/local/bin/claude"),
            None,
        )
        .is_err());
        let claude_args = vec![
            "--settings".to_owned(),
            r#"{"sandbox":{"enabled":true,"failIfUnavailable":true}}"#.to_owned(),
        ];
        assert!(validate_spawn_isolation_against_policy(
            Some(&claude_spec),
            &strict_contained,
            Some(repo),
            Some("/usr/local/bin/claude"),
            Some(&claude_args),
        )
        .is_ok());

        // Contained posture with OciContainer owner would fall through to inner_pty.cmd -> rejected.
        let mut bad_owner = base_contained_spec(repo);
        bad_owner.owner = SandboxOwner::OciContainer;
        assert!(validate_spawn_isolation_against_policy(
            Some(&bad_owner),
            &contained_enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Container policy with WaylodeBwrap owner must be rejected.
        let container_enforced = enforced_from(
            IsolationPolicy {
                posture: IsolationPosture::Container,
                ..Default::default()
            },
            None,
        );
        let mut fake_container = base_contained_spec(repo);
        fake_container.posture = IsolationPosture::Container;
        fake_container.owner = SandboxOwner::WaylodeBwrap;
        assert!(validate_spawn_isolation_against_policy(
            Some(&fake_container),
            &container_enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());
    }

    #[test]
    fn enforces_deny_read_egress_and_allow_write_against_policy_and_floor() {
        let repo = Path::new("/tmp/test-repo");
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.anthropic.com".into(), "github.com".into()],
                deny_raw_ips: true,
                ..Default::default()
            },
            deny_read: vec!["/etc/shadow".into()],
            writable_roots: vec!["/tmp/extra-ok".into()],
            ..Default::default()
        };
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            mandatory_deny_read: vec!["~/.corp-keys".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        };
        let enforced = enforced_from(policy, Some(floor));

        // Compliant spec passes.
        let mut compliant = base_contained_spec(repo);
        compliant.egress = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into()],
            deny_raw_ips: true,
            ..Default::default()
        };
        compliant.deny_read = vec!["/etc/shadow".into(), "~/.corp-keys".into()];
        compliant.allow_write = vec![repo.to_string_lossy().into_owned(), "/tmp/extra-ok".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&compliant),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_ok());

        // Missing mandatory_deny_read from floor is rejected.
        let mut missing_deny = compliant.clone();
        missing_deny.deny_read = vec!["/etc/shadow".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&missing_deny),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Domain outside floor cap is rejected.
        let mut bad_domain = compliant.clone();
        bad_domain.egress.allowed_domains = vec!["github.com".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&bad_domain),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Open egress under allowlist/cap is rejected.
        let mut open_egress = compliant.clone();
        open_egress.egress.mode = EgressMode::Open;
        assert!(validate_spawn_isolation_against_policy(
            Some(&open_egress),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Disabling deny_raw_ips is rejected.
        let mut raw_ips = compliant.clone();
        raw_ips.egress.deny_raw_ips = false;
        assert!(validate_spawn_isolation_against_policy(
            Some(&raw_ips),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Unauthorized allow_write outside repo + writable_roots is rejected.
        let mut bad_write = compliant.clone();
        bad_write.allow_write.push("/etc".into());
        assert!(validate_spawn_isolation_against_policy(
            Some(&bad_write),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // allow_write conflicting with mandatory_deny_read is rejected.
        let mut conflict_write = compliant.clone();
        conflict_write.allow_write.push("~/.corp-keys/sub".into());
        assert!(validate_spawn_isolation_against_policy(
            Some(&conflict_write),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Parent traversal '..' in allow_write is rejected.
        let mut traversal_write = compliant.clone();
        traversal_write.allow_write = vec!["/tmp/test-repo/../outside".into()];
        assert!(validate_spawn_isolation_against_policy(
            Some(&traversal_write),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());

        // Forged spec.repo_root outside the resolved repository is rejected.
        let mut forged_repo = compliant.clone();
        forged_repo.repo_root = Some("/etc".into());
        assert!(validate_spawn_isolation_against_policy(
            Some(&forged_repo),
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_allow_write_escaping_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let escape_link = repo.join("escape");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();

        let enforced = enforced_from(
            IsolationPolicy {
                posture: IsolationPosture::Contained,
                ..Default::default()
            },
            None,
        );
        let mut spec = base_contained_spec(&repo);
        spec.deny_read.clear();
        spec.egress = EgressPolicy::default();
        spec.allow_write = vec![escape_link.to_string_lossy().into_owned()];
        let err = validate_spawn_isolation_against_policy(
            Some(&spec),
            &enforced,
            Some(&repo),
            Some("/bin/sh"),
            None,
        )
        .expect_err("symlink pointing outside repository must be rejected");
        assert!(
            err.contains("resolves outside repository"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn native_posture_floor_with_mandatory_restrictions_requires_isolation_spec() {
        let repo = Path::new("/tmp/test-repo");
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Native,
            mandatory_deny_read: vec!["~/.corp-keys".into()],
            allowed_domains_cap: Vec::new(),
            allow_break_glass_devcontainer: false,
        };
        let enforced = enforced_from(IsolationPolicy::default(), Some(floor));
        assert!(validate_spawn_isolation_against_policy(
            None,
            &enforced,
            Some(repo),
            Some("/bin/sh"),
            None,
        )
        .is_err());
    }
}
