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
    #[cfg(target_os = "windows")]
    {
        let program_data = std::env::var_os("ProgramData")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        vec![program_data.join("Waylode").join("managed")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Classification of a Windows security identifier for managed enterprise floor checks.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsSidClass {
    /// `NT AUTHORITY\SYSTEM` (`S-1-5-18`) or `BUILTIN\Administrators` (`S-1-5-32-544`).
    AdminOrSystem,
    /// Any non-admin principal (standard user, Everyone, Authenticated Users, etc.).
    Other,
}

/// Windows file/directory access mask bits that permit modifying file contents,
/// metadata, ownership, or DACL entries.
#[cfg(any(windows, test))]
pub(crate) const WINDOWS_WRITE_ACCESS_MASK: u32 = 0x0000_0002 // FILE_WRITE_DATA / FILE_ADD_FILE
    | 0x0000_0004 // FILE_APPEND_DATA / FILE_ADD_SUBDIRECTORY
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE

/// Pure evaluator for Windows NTFS ownership and DACL invariants so the security
/// rules are unit-tested on every host OS.
///
/// Returns `true` ONLY when:
/// - `is_reparse_point` is `false` (no symlinks, junctions, or mount-point reparse points),
/// - `owner` is `SYSTEM` or `BUILTIN\Administrators`,
/// - a DACL is explicitly present (a NULL DACL grants Everyone full control), and
/// - no `ACCESS_ALLOWED_ACE` grants any write/delete/ACL-mutation bit to a non-admin SID.
#[cfg(any(windows, test))]
pub(crate) fn evaluate_windows_acl_security(
    is_reparse_point: bool,
    owner: WindowsSidClass,
    dacl_present: bool,
    allow_aces: &[(WindowsSidClass, u32)],
) -> bool {
    if is_reparse_point || owner != WindowsSidClass::AdminOrSystem || !dacl_present {
        return false;
    }
    for &(sid_class, mask) in allow_aces {
        if sid_class != WindowsSidClass::AdminOrSystem && (mask & WINDOWS_WRITE_ACCESS_MASK) != 0 {
            return false;
        }
    }
    true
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
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, CreateWellKnownSid, EqualSid, GetAce, GetAclInformation,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE,
        ACCESS_ALLOWED_ACE_TYPE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use windows_sys::Win32::System::Memory::LocalFree;

    struct LocalFreeGuard(HLOCAL);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `GetNamedSecurityInfoW`.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    let is_reparse_point = meta.file_type().is_symlink()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    if is_reparse_point {
        return Ok(false);
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut owner_sid: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();

    // SAFETY: `wide` is NUL-terminated; output pointers are valid stack locals.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner_sid,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    let _guard = LocalFreeGuard(sd as HLOCAL);
    if status != ERROR_SUCCESS {
        return Err(format!(
            "GetNamedSecurityInfoW failed for '{}' with Win32 error {status}",
            path.display()
        ));
    }

    let mut system_sid_buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut system_sid_len = system_sid_buf.len() as u32;
    let mut admin_sid_buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut admin_sid_len = admin_sid_buf.len() as u32;

    // SAFETY: Buffers are sized to `SECURITY_MAX_SID_SIZE`.
    let system_ok = unsafe {
        CreateWellKnownSid(
            WinLocalSystemSid,
            ptr::null_mut(),
            system_sid_buf.as_mut_ptr() as PSID,
            &mut system_sid_len,
        )
    };
    let admin_ok = unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            ptr::null_mut(),
            admin_sid_buf.as_mut_ptr() as PSID,
            &mut admin_sid_len,
        )
    };
    if system_ok == 0 || admin_ok == 0 {
        return Err("failed to construct well-known Windows admin/SYSTEM SIDs".to_owned());
    }

    let classify_sid = |sid: PSID| -> WindowsSidClass {
        if sid.is_null() {
            return WindowsSidClass::Other;
        }
        // SAFETY: `sid` comes from a valid security descriptor / ACE and well-known SIDs succeeded.
        let is_system = unsafe { EqualSid(sid, system_sid_buf.as_mut_ptr() as PSID) } != 0;
        let is_admin = unsafe { EqualSid(sid, admin_sid_buf.as_mut_ptr() as PSID) } != 0;
        if is_system || is_admin {
            WindowsSidClass::AdminOrSystem
        } else {
            WindowsSidClass::Other
        }
    };

    let owner_class = classify_sid(owner_sid);
    let dacl_present = !dacl.is_null();
    if !dacl_present {
        return Ok(evaluate_windows_acl_security(
            false,
            owner_class,
            false,
            &[],
        ));
    }

    let mut acl_info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `dacl` is non-null and `acl_info` matches `AclSizeInformation`.
    let info_ok = unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION) as *mut c_void,
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if info_ok == 0 {
        return Err(format!("GetAclInformation failed for '{}'", path.display()));
    }

    let mut allow_aces = Vec::with_capacity(acl_info.AceCount as usize);
    for idx in 0..acl_info.AceCount {
        let mut ace_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `idx < acl_info.AceCount` and `dacl` is valid.
        if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            return Ok(false);
        }
        // SAFETY: Every ACE starts with an `ACE_HEADER`.
        let header = unsafe { *(ace_ptr as *const ACE_HEADER) };
        if header.AceType as u32 == ACCESS_ALLOWED_ACE_TYPE {
            // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` guarantees layout of `ACCESS_ALLOWED_ACE`
            // with the trustee SID starting at `SidStart`.
            let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
            let sid_ptr = (&ace.SidStart as *const u32) as PSID;
            allow_aces.push((classify_sid(sid_ptr), ace.Mask));
        }
    }

    Ok(evaluate_windows_acl_security(
        false,
        owner_class,
        true,
        &allow_aces,
    ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{
        EnterprisePostureFloor, IsolationPosture, SignedEnterpriseFloorBundle,
    };
    use base64::Engine as _;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn windows_acl_evaluator_accepts_admin_only_write_and_rejects_unsafe_acls() {
        const FILE_GENERIC_READ: u32 = 0x0012_0089;
        const FILE_WRITE_DATA: u32 = 0x0000_0002;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const WRITE_DAC: u32 = 0x0004_0000;

        // Valid: owned by SYSTEM/Administrators, non-reparse, DACL present,
        // Admins have full control, standard users have read-only.
        assert!(evaluate_windows_acl_security(
            false,
            WindowsSidClass::AdminOrSystem,
            true,
            &[
                (WindowsSidClass::AdminOrSystem, 0x1F_01FF),
                (WindowsSidClass::Other, FILE_GENERIC_READ),
            ],
        ));

        // Reject reparse points / symlinks / junctions.
        assert!(!evaluate_windows_acl_security(
            true,
            WindowsSidClass::AdminOrSystem,
            true,
            &[(WindowsSidClass::AdminOrSystem, 0x1F_01FF)],
        ));

        // Reject non-admin owner.
        assert!(!evaluate_windows_acl_security(
            false,
            WindowsSidClass::Other,
            true,
            &[(WindowsSidClass::AdminOrSystem, 0x1F_01FF)],
        ));

        // Reject NULL DACL (grants Everyone full access).
        assert!(!evaluate_windows_acl_security(
            false,
            WindowsSidClass::AdminOrSystem,
            false,
            &[],
        ));

        // Reject user-writable ACEs.
        for bad_mask in [FILE_WRITE_DATA, GENERIC_WRITE, WRITE_DAC] {
            assert!(
                !evaluate_windows_acl_security(
                    false,
                    WindowsSidClass::AdminOrSystem,
                    true,
                    &[
                        (WindowsSidClass::AdminOrSystem, 0x1F_01FF),
                        (WindowsSidClass::Other, FILE_GENERIC_READ | bad_mask),
                    ],
                ),
                "expected write mask {bad_mask:#x} for non-admin SID to be rejected"
            );
        }
    }

    #[test]
    fn verify_managed_paths_ownership_rejects_untrusted_parent_dir_or_file() {
        let dir = tempfile::tempdir().unwrap();
        let managed = dir.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let bundle = managed.join(ENTERPRISE_FLOOR_FILE);
        std::fs::write(&bundle, "{}").unwrap();

        assert!(verify_managed_paths_ownership(&managed, &[&bundle], |_| Ok(true)).is_ok());
        assert!(verify_managed_paths_ownership(&managed, &[&bundle], |p| Ok(p != bundle)).is_err());
        assert!(
            verify_managed_paths_ownership(&managed, &[&bundle], |p| Ok(p != managed)).is_err()
        );
        assert!(
            verify_managed_paths_ownership(&managed, &[&bundle], |p| Ok(p != dir.path())).is_err()
        );
    }

    #[test]
    fn verified_signed_floor_reports_local_advisory_from_user_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sk = SigningKey::from_bytes(&[11u8; 32]);
        let vk = sk.verifying_key();
        let now = unix_secs_now();
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Container,
            mandatory_deny_read: vec!["~/.ssh".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        };
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "contoso-win".into(),
            floor,
            issued_at: now - 60,
            expires_at: now + 3600,
            key_id: "key-win-1".into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = sk.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        std::fs::write(
            dir.path().join(ENTERPRISE_FLOOR_FILE),
            serde_json::to_string(&bundle).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(ENTERPRISE_PUBKEY_FILE),
            base64::engine::general_purpose::STANDARD.encode(vk.to_bytes()),
        )
        .unwrap();
        std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "key-win-1").unwrap();

        let enforced = effective_isolation_policy_from_dir(Some(dir.path())).unwrap();
        assert_eq!(enforced.trust_level, FloorTrustLevel::LocalAdvisory);
        assert_eq!(enforced.org_id.as_deref(), Some("contoso-win"));
        assert_eq!(enforced.policy.posture, IsolationPosture::Container);
    }
}
