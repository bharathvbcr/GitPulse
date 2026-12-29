// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The isolation policy a spawn is held to: the saved policy, tightened by a
//! verified enterprise posture floor.
//!
//! This lives beside the isolation engine, not under `commands/`, because the
//! terminal, the orchestrator and the managed-run launcher all read it, and
//! those run in the headless binaries where the desktop's command layer does not
//! exist. `commands::isolation` re-exports it so the IPC surface is unchanged.

use crate::isolation::egress_proxy::{EgressAuditEntry, EgressAuditLog};
use crate::isolation::git_signing_broker::{SigningAuditEntry, SigningAuditLog};
use crate::isolation::policy::{
    check_mandatory_paths, enforce_posture_floor, expand_policy_paths, load_policy,
    policy_home_dir, EnterprisePostureFloor, FloorViolation, IsolationPolicy,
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

/// What the brokers of the sessions a process holds recorded, newest first.
/// Here rather than with the terminal host, which only Unix builds have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationAudit {
    pub egress: Vec<EgressAuditEntry>,
    pub signing: Vec<SigningAuditEntry>,
}

impl IsolationAudit {
    /// The newest `limit` entries of each log of this process.
    pub fn of_this_process(limit: usize) -> Self {
        Self {
            egress: global_egress_audit_log().snapshot(limit),
            signing: global_signing_audit_log().snapshot(limit),
        }
    }

    /// Drops the oldest entries until the JSON is at most `max_bytes` long. Each
    /// log has half of that, so a long one never empties the other, and keeps
    /// its newest entry, which the logs hold to a size that fits.
    pub fn bounded(mut self, max_bytes: usize) -> Self {
        fn keep_newest<T: Serialize>(entries: &mut Vec<T>, max_bytes: usize) {
            while entries.len() > 1
                && serde_json::to_vec(entries).is_ok_and(|json| json.len() > max_bytes)
            {
                entries.truncate(entries.len() / 2);
            }
        }
        let each = max_bytes.saturating_sub(64) / 2; // 64: the keys around them
        keep_newest(&mut self.egress, each);
        keep_newest(&mut self.signing, each);
        self
    }

    /// This process's entries and the host's, newest first.
    pub fn merged(mut self, other: Self, limit: usize) -> Self {
        self.egress.extend(other.egress);
        self.egress
            .sort_by_key(|entry| std::cmp::Reverse(entry.timestamp_secs));
        self.egress.truncate(limit);
        self.signing.extend(other.signing);
        self.signing
            .sort_by_key(|entry| std::cmp::Reverse(entry.timestamp_secs));
        self.signing.truncate(limit);
        self
    }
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

/// The managed `file`s that [`managed_dirs_for`] passes over.
pub(crate) fn ignored_managed_files(file: &str) -> Vec<PathBuf> {
    managed_enterprise_dirs()
        .into_iter()
        .map(|dir| dir.join(file))
        .filter(|path| is_a_users_file(path))
        .collect()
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
    let root_owned = meta.uid() == 0 || is_hidden_root(path, meta.uid());
    Ok(root_owned && (meta.mode() & 0o022) == 0)
}

/// Whether `uid` is how root's files look from inside a contained session.
///
/// Unprivileged `bwrap` starts a user namespace that knows only the person's
/// own id, so root's files show the overflow id there. Without this, every
/// policy would be rejected in the sessions it is meant for. The mount has to be
/// read-only too, which the sandbox's view of the system is.
#[cfg(target_os = "linux")]
fn is_hidden_root(path: &Path, uid: u32) -> bool {
    static OVERFLOW: OnceLock<Option<u32>> = OnceLock::new();
    let overflow = OVERFLOW.get_or_init(|| {
        let uid_map = std::fs::read_to_string("/proc/self/uid_map").ok()?;
        let overflow = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok()?;
        overflow_uid_hiding_root(&uid_map, &overflow)
    });
    *overflow == Some(uid) && on_read_only_mount(path)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_hidden_root(_path: &Path, _uid: u32) -> bool {
    false
}

/// The id that stands for owners this user namespace does not know. `None` where
/// that id is mapped, so a file can really belong to it (as outside a sandbox,
/// where every id is), or where the map cannot be read.
///
/// The outer ids say nothing: `bwrap` nests two namespaces, so the person's own
/// id reads as mapped from 0.
#[cfg(target_os = "linux")]
fn overflow_uid_hiding_root(uid_map: &str, overflow: &str) -> Option<u32> {
    let overflow: u32 = overflow.trim().parse().ok()?;
    let mut ranges = 0;
    for line in uid_map.lines() {
        let mut fields = line.split_whitespace().map(str::parse::<u64>);
        let (inside, _outside, count) = (
            fields.next()?.ok()?,
            fields.next()?.ok()?,
            fields.next()?.ok()?,
        );
        if (inside..inside + count).contains(&u64::from(overflow)) {
            return None;
        }
        ranges += 1;
    }
    (ranges > 0).then_some(overflow)
}

#[cfg(target_os = "linux")]
fn on_read_only_mount(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is NUL-terminated and `stat` is a plain C struct the call
    // fills in; it is read only after the call reported success.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        libc::statvfs(path.as_ptr(), &raw mut stat) == 0 && stat.f_flag & libc::ST_RDONLY != 0
    }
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
            "managed directory '{}' has no parent directory",
            dir.display()
        ));
    };
    if !check(parent)? {
        return Err(format!(
            "managed parent directory '{}' is not root-owned/non-writable",
            parent.display()
        ));
    }
    if !check(dir)? {
        return Err(format!(
            "managed directory '{}' is not root-owned/non-writable",
            dir.display()
        ));
    }
    for file in files {
        if !check(file)? {
            return Err(format!(
                "managed file '{}' is not root-owned/non-writable",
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

/// Whether a file of the floor is there. Only a name that does not exist is
/// absent: anything else that cannot be read must not pass for "no floor".
///
/// A managed directory may not lead elsewhere through a symbolic link. The
/// person's own may, but a link to nothing is an error there too.
fn floor_file_present(path: &Path, managed: bool) -> Result<bool, String> {
    let stat_error = |e: std::io::Error| {
        format!(
            "failed to stat enterprise isolation file '{}': {e}",
            path.display()
        )
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(stat_error(e)),
    };
    if meta.file_type().is_symlink() {
        if managed {
            return Err(format!(
                "managed enterprise isolation path '{}' is a symbolic link",
                path.display()
            ));
        }
        std::fs::metadata(path).map_err(stat_error)?;
    }
    Ok(true)
}

pub(crate) fn read_and_verify_floor_in_dir(
    dir: &Path,
    require_admin_ownership: bool,
) -> Result<Option<VerifiedFloor>, String> {
    // The directory first: a link to nothing would hide a floor as a missing file.
    if require_admin_ownership && !floor_file_present(dir, true)? {
        return Ok(None);
    }
    let bundle_path = dir.join(ENTERPRISE_FLOOR_FILE);
    if !floor_file_present(&bundle_path, require_admin_ownership)? {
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
    if !floor_file_present(&pubkey_path, require_admin_ownership)? {
        return Err("enterprise isolation bundle present without pinned verifying key".to_owned());
    }
    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[&pubkey_path], is_admin_owned_non_writable)?;
    }
    let pubkey_raw = std::fs::read_to_string(&pubkey_path)
        .map_err(|e| format!("failed to read enterprise isolation pubkey: {e}"))?;

    let key_id_path = dir.join(ENTERPRISE_KEY_ID_FILE);
    let (pinned_key_id, pubkey_b64) = if floor_file_present(&key_id_path, require_admin_ownership)?
    {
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
    check_mandatory_paths(&bundle.floor, policy_home_dir().as_deref())?;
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
pub(crate) fn load_active_verified_floor_in_dirs(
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
    Ok(enforced(saved_policy, verified_floor))
}

/// `saved_policy` raised to `verified_floor`.
pub(crate) fn enforced(
    saved_policy: IsolationPolicy,
    verified_floor: Option<VerifiedFloor>,
) -> EnforcedIsolationPolicy {
    match verified_floor {
        Some(vf) => {
            let (effective, violations) = enforce_posture_floor(&saved_policy, &vf.floor);
            EnforcedIsolationPolicy {
                saved_policy,
                policy: effective,
                violations,
                floor: Some(vf.floor),
                trust_level: vf.trust_level,
                org_id: Some(vf.org_id),
            }
        }
        None => EnforcedIsolationPolicy {
            saved_policy: saved_policy.clone(),
            policy: saved_policy,
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        },
    }
}

/// Resolves the active isolation policy along with any verified posture floor.
pub fn effective_isolation_policy_with_floor() -> Result<EnforcedIsolationPolicy, String> {
    let config_dir = crate::path_layout::config_dir();
    effective_isolation_policy_from_dir(config_dir.as_deref())
}

/// Resolves the effective isolation policy for spawning new terminals and agent runs.
///
/// Its paths are expanded for the sandbox that opens them. What Settings shows
/// and saves comes from [`effective_isolation_policy_with_floor`], where every
/// path keeps the spelling it was written in.
pub fn effective_isolation_policy() -> Result<IsolationPolicy, String> {
    spawn_policy(
        effective_isolation_policy_with_floor()?,
        policy_home_dir().as_deref(),
    )
}

fn spawn_policy(
    enforced: EnforcedIsolationPolicy,
    home: Option<&Path>,
) -> Result<IsolationPolicy, String> {
    let mut policy = enforced.policy;
    expand_policy_paths(&mut policy, home)?;
    Ok(policy)
}

/// The policy in force on this host, for what is about to run on it outside any
/// sandbox because an agent asked.
#[cfg(not(test))]
pub(crate) fn host_isolation_policy() -> Result<IsolationPolicy, String> {
    effective_isolation_policy()
}

#[cfg(test)]
thread_local! {
    pub(crate) static ISOLATION_CONFIG_DIR_OVERRIDE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// A test never reads the machine's saved policy, and never the process
/// environment that names it: the policy comes from the directory the test set
/// on its own thread, or is the default when it set none. So a test that
/// installs a non-Native policy cannot be seen by a handler running in another
/// test, and no handler here waits on the environment lock for this read. The
/// evaluation is the one the build outside tests reaches through
/// `effective_isolation_policy`; only where the directories come from differs.
/// The managed enterprise directories are left out as well: they are fixed
/// machine paths (`/etc/waylode` on Linux), so a floor an administrator
/// installed on the machine running the tests would otherwise raise the posture
/// under a test that expects Native.
#[cfg(test)]
pub(crate) fn host_isolation_policy() -> Result<IsolationPolicy, String> {
    let dir = ISOLATION_CONFIG_DIR_OVERRIDE.with(|cell| cell.borrow().clone());
    Ok(effective_isolation_policy_in_dirs(&[], dir.as_deref())?.policy)
}

/// Holds the policy file a test saved for its own thread. Dropping it puts the
/// thread back to the default policy.
#[cfg(test)]
pub(crate) struct SavedPolicyForTest {
    _dir: tempfile::TempDir,
}

#[cfg(test)]
impl SavedPolicyForTest {
    /// `text` as the saved policy, whatever it holds.
    pub(crate) fn text(text: &str) -> Self {
        let dir = tempfile::tempdir().expect("policy dir");
        std::fs::write(dir.path().join("isolation-policy.json"), text).expect("write policy");
        ISOLATION_CONFIG_DIR_OVERRIDE.with(|cell| *cell.borrow_mut() = Some(dir.path().into()));
        Self { _dir: dir }
    }

    pub(crate) fn posture(posture: &str) -> Self {
        Self::text(&format!(r#"{{"posture":"{posture}"}}"#))
    }
}

#[cfg(test)]
impl Drop for SavedPolicyForTest {
    fn drop(&mut self) {
        ISOLATION_CONFIG_DIR_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    pub(crate) fn write_signed_floor(dir: &Path, floor: EnterprisePostureFloor) {
        use ed25519_dalek::Signer as _;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5u8; 32]);
        let now = unix_secs_now();
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "acme".into(),
            floor,
            issued_at: now - 60,
            expires_at: now + 3600,
            key_id: "k1".into(),
            sig_ed25519_b64: String::new(),
        };
        bundle.sig_ed25519_b64 = b64(&sk.sign(&bundle.signing_bytes()).to_bytes());
        std::fs::write(
            dir.join(ENTERPRISE_FLOOR_FILE),
            serde_json::to_string(&bundle).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join(ENTERPRISE_PUBKEY_FILE),
            b64(&sk.verifying_key().to_bytes()),
        )
        .unwrap();
    }

    fn refusal(result: Result<Option<VerifiedFloor>, String>) -> String {
        match result {
            Err(why) => why,
            Ok(found) => panic!("expected a refusal, floor present: {}", found.is_some()),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_overflow_owner_counts_as_root_only_where_root_is_hidden() {
        // Outside a sandbox.
        assert_eq!(
            overflow_uid_hiding_root("0 0 4294967295\n", "65534\n"),
            None
        );
        // As read inside `bwrap` run by uid 1000, and with `--uid 0`.
        for map in ["      1000          0          1\n", "0 1000 1\n"] {
            assert_eq!(
                overflow_uid_hiding_root(map, "65534\n"),
                Some(65534),
                "{map}"
            );
        }
        for unreadable in ["", "nonsense\n"] {
            assert_eq!(overflow_uid_hiding_root(unreadable, "65534\n"), None);
        }
    }

    #[test]
    fn a_missing_floor_is_absent_in_both_kinds_of_directory() {
        let parent = tempfile::tempdir().unwrap();
        for managed in [true, false] {
            for dir in [parent.path().to_path_buf(), parent.path().join("nowhere")] {
                assert!(read_and_verify_floor_in_dir(&dir, managed)
                    .unwrap()
                    .is_none());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_floor_that_cannot_be_read_is_not_an_absent_floor() {
        use std::os::unix::fs::symlink;
        let parent = tempfile::tempdir().unwrap();

        // A stat error that is not NotFound (ENOTDIR here, which root gets too).
        let not_a_dir = parent.path().join("file");
        std::fs::write(&not_a_dir, "").unwrap();
        for managed in [true, false] {
            assert!(
                refusal(read_and_verify_floor_in_dir(&not_a_dir, managed)).contains("stat"),
                "managed: {managed}"
            );
        }

        // A dangling link, as the file and as the managed directory.
        let dir = parent.path().join("managed");
        std::fs::create_dir(&dir).unwrap();
        symlink(parent.path().join("gone"), dir.join(ENTERPRISE_FLOOR_FILE)).unwrap();
        assert!(refusal(read_and_verify_floor_in_dir(&dir, true)).contains("symbolic link"));
        assert!(refusal(read_and_verify_floor_in_dir(&dir, false)).contains("stat"));
        let linked = parent.path().join("linked");
        symlink(parent.path().join("gone"), &linked).unwrap();
        assert!(refusal(read_and_verify_floor_in_dir(&linked, true)).contains("symbolic link"));
    }

    #[cfg(unix)]
    #[test]
    fn a_users_floor_follows_links_but_never_drops_a_key_id_pin() {
        use std::os::unix::fs::symlink;
        let real = tempfile::tempdir().unwrap();
        write_signed_floor(real.path(), EnterprisePostureFloor::default());
        let dir = tempfile::tempdir().unwrap();
        for file in [ENTERPRISE_FLOOR_FILE, ENTERPRISE_PUBKEY_FILE] {
            symlink(real.path().join(file), dir.path().join(file)).unwrap();
        }
        assert!(read_and_verify_floor_in_dir(dir.path(), false)
            .unwrap()
            .is_some());

        let key_id = dir.path().join(ENTERPRISE_KEY_ID_FILE);
        symlink(real.path().join("gone"), &key_id).unwrap();
        assert!(refusal(read_and_verify_floor_in_dir(dir.path(), false)).contains("stat"));
        assert!(floor_file_present(&key_id, true)
            .unwrap_err()
            .contains("symbolic link"));
    }

    /// The sandbox gets absolute paths; what Settings shows and what the floor's
    /// signature covers keep the spelling they were written in.
    #[test]
    fn only_the_policy_for_spawns_is_expanded() {
        let _env = crate::test_support::env::env_serial();
        let home = policy_home_dir().expect("test home");
        let cfg = tempfile::tempdir().unwrap();
        write_signed_floor(
            cfg.path(),
            EnterprisePostureFloor {
                mandatory_deny_read: vec!["~/.corp".into()],
                ..Default::default()
            },
        );
        let saved = IsolationPolicy {
            deny_write: vec!["~/ro".into()],
            writable_roots: vec![
                "~/work".into(),
                home.join(".corp/x").to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };
        crate::isolation::policy::save_policy(cfg.path(), &saved).unwrap();

        let enforced = effective_isolation_policy_in_dirs(&[], Some(cfg.path())).unwrap();
        assert_eq!(enforced.saved_policy, saved);
        assert_eq!(enforced.policy.deny_read, vec!["~/.corp"]);
        assert_eq!(enforced.policy.writable_roots, vec!["~/work"]);
        assert_eq!(
            enforced.floor.as_ref().unwrap().mandatory_deny_read,
            vec!["~/.corp"]
        );

        let spawn = spawn_policy(enforced, Some(&home)).unwrap();
        let under = |rel: &str| vec![home.join(rel).to_string_lossy().into_owned()];
        assert_eq!(spawn.deny_read, under(".corp"));
        assert_eq!(spawn.deny_write, under("ro"));
        assert_eq!(spawn.writable_roots, under("work"));
    }

    #[test]
    fn a_signed_floor_with_a_relative_mandatory_path_is_refused() {
        let cfg = tempfile::tempdir().unwrap();
        write_signed_floor(
            cfg.path(),
            EnterprisePostureFloor {
                mandatory_deny_read: vec![".ssh".into()],
                ..Default::default()
            },
        );
        assert!(refusal(read_and_verify_floor_in_dir(cfg.path(), false)).contains("not absolute"));
    }
}
