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

/// Resolves the Windows managed enterprise floor directory (`%ProgramData%\Waylode\managed`).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_managed_enterprise_dir(program_data: Option<&std::ffi::OsStr>) -> PathBuf {
    let base = program_data
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Waylode").join("managed")
}

/// Bitmask of NTFS file/directory access rights that allow writing, mutating, deleting,
/// or taking ownership / changing ACLs on a managed policy file or directory.
#[cfg(any(windows, test))]
pub(crate) const WINDOWS_WRITE_OR_MUTATE_MASK: u32 = 0x0000_0002 // FILE_WRITE_DATA / FILE_ADD_FILE
    | 0x0000_0004 // FILE_APPEND_DATA / FILE_ADD_SUBDIRECTORY
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE

/// Pure policy check for Windows NTFS ownership and DACL entries so the decision
/// logic is unit-tested on every host OS.
///
/// Requires:
/// - `owner_is_admin`: owner SID is `BUILTIN\Administrators` or `NT AUTHORITY\SYSTEM`.
/// - `dacl_present`: a non-NULL DACL exists (NULL DACL grants Everyone full control).
/// - `allow_aces`: every `(trustee_is_admin, access_mask)` `ACCESS_ALLOWED_ACE` granting
///   any bit in [`WINDOWS_WRITE_OR_MUTATE_MASK`] must belong to an admin/system SID.
#[cfg(any(windows, test))]
pub(crate) fn evaluate_windows_dacl_policy(
    owner_is_admin: bool,
    dacl_present: bool,
    allow_aces: &[(bool, u32)],
) -> bool {
    if !owner_is_admin || !dacl_present {
        return false;
    }
    for &(trustee_is_admin, mask) in allow_aces {
        if !trustee_is_admin && (mask & WINDOWS_WRITE_OR_MUTATE_MASK) != 0 {
            return false;
        }
    }
    true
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
        let program_data = std::env::var_os("ProgramData");
        vec![windows_managed_enterprise_dir(program_data.as_deref())]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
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

#[cfg(windows)]
pub(crate) fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, CreateWellKnownSid, EqualSid, GetAce, GetAclInformation,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE,
        ACCESS_ALLOWED_ACE_TYPE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE,
    };
    use windows_sys::Win32::System::Memory::LocalFree;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Ok(false);
    }

    struct LocalFreeGuard(HLOCAL);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    let mut admin_buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut admin_len = admin_buf.len() as u32;
    let mut system_buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut system_len = system_buf.len() as u32;
    unsafe {
        if CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            admin_buf.as_mut_ptr().cast(),
            &mut admin_len,
        ) == 0
        {
            return Err("failed to construct BUILTIN\\Administrators SID".to_owned());
        }
        if CreateWellKnownSid(
            WinLocalSystemSid,
            std::ptr::null_mut(),
            system_buf.as_mut_ptr().cast(),
            &mut system_len,
        ) == 0
        {
            return Err("failed to construct NT AUTHORITY\\SYSTEM SID".to_owned());
        }
    }
    let admin_sid: PSID = admin_buf.as_mut_ptr().cast();
    let system_sid: PSID = system_buf.as_mut_ptr().cast();
    let is_admin_sid = |sid: PSID| -> bool {
        if sid.is_null() {
            return false;
        }
        unsafe { EqualSid(sid, admin_sid) != 0 || EqualSid(sid, system_sid) != 0 }
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner_sid,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    let _guard = LocalFreeGuard(sd);
    if status != ERROR_SUCCESS {
        return Err(format!(
            "GetNamedSecurityInfoW failed for '{}' with Win32 error {status}",
            path.display()
        ));
    }

    let owner_is_admin = is_admin_sid(owner_sid);
    if dacl.is_null() {
        return Ok(evaluate_windows_dacl_policy(owner_is_admin, false, &[]));
    }

    let mut size_info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    let ok = unsafe {
        GetAclInformation(
            dacl,
            (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(format!("GetAclInformation failed for '{}'", path.display()));
    }

    let mut allow_aces = Vec::with_capacity(size_info.AceCount as usize);
    for idx in 0..size_info.AceCount {
        let mut ace_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            return Err(format!("GetAce({idx}) failed for '{}'", path.display()));
        }
        let header = unsafe { &*(ace_ptr as *const ACE_HEADER) };
        if header.AceType as u32 == ACCESS_ALLOWED_ACE_TYPE {
            let allow = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
            let sid_ptr = std::ptr::addr_of!(allow.SidStart) as PSID;
            allow_aces.push((is_admin_sid(sid_ptr), allow.Mask));
        }
    }

    Ok(evaluate_windows_dacl_policy(
        owner_is_admin,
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
    use std::ffi::OsStr;

    #[test]
    fn windows_managed_enterprise_dir_uses_program_data_or_fallback() {
        let custom = windows_managed_enterprise_dir(Some(OsStr::new(r"D:\ProgramData")));
        assert_eq!(
            custom,
            PathBuf::from(r"D:\ProgramData")
                .join("Waylode")
                .join("managed")
        );

        let fallback = windows_managed_enterprise_dir(None);
        assert_eq!(
            fallback,
            PathBuf::from(r"C:\ProgramData")
                .join("Waylode")
                .join("managed")
        );

        let empty = windows_managed_enterprise_dir(Some(OsStr::new("")));
        assert_eq!(
            empty,
            PathBuf::from(r"C:\ProgramData")
                .join("Waylode")
                .join("managed")
        );
    }

    #[test]
    fn windows_dacl_policy_accepts_admin_owned_read_only_for_users() {
        // Admin/SYSTEM full control + standard Users read-only (FILE_READ_DATA | FILE_READ_EA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE)
        const READ_ONLY_MASK: u32 = 0x0012_0089;
        assert!(evaluate_windows_dacl_policy(
            true,
            true,
            &[(true, 0x001F_01FF), (false, READ_ONLY_MASK)],
        ));
    }

    #[test]
    fn windows_dacl_policy_rejects_non_admin_owner_null_dacl_or_user_write_ace() {
        const READ_ONLY_MASK: u32 = 0x0012_0089;
        const FILE_WRITE_DATA: u32 = 0x0000_0002;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const WRITE_DAC: u32 = 0x0004_0000;

        // Non-admin owner
        assert!(!evaluate_windows_dacl_policy(
            false,
            true,
            &[(true, 0x001F_01FF)],
        ));
        // Null DACL (world-writable)
        assert!(!evaluate_windows_dacl_policy(true, false, &[]));
        // Non-admin write ACE
        assert!(!evaluate_windows_dacl_policy(
            true,
            true,
            &[
                (true, 0x001F_01FF),
                (false, READ_ONLY_MASK | FILE_WRITE_DATA)
            ],
        ));
        // Non-admin generic write ACE
        assert!(!evaluate_windows_dacl_policy(
            true,
            true,
            &[(true, 0x001F_01FF), (false, GENERIC_WRITE)],
        ));
        // Non-admin WRITE_DAC ACE (could grant themselves write later)
        assert!(!evaluate_windows_dacl_policy(
            true,
            true,
            &[(true, 0x001F_01FF), (false, WRITE_DAC)],
        ));
    }
}
