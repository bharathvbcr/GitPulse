//! File-based enterprise policy overlay (`policy.json`) loaded from the
//! OS-managed, admin-owned directory:
//!
//! - macOS: `/Library/Application Support/Waylode/managed/policy.json`
//! - Linux: `/etc/waylode/policy.json`
//! - Windows: `Waylode\managed\policy.json` in the machine's `ProgramData`. A
//!   file there that is not an administrator's is passed over.
//!
//! Security model:
//! - Symlinks and non-admin-owned or non-admin-writable files/directories are
//!   rejected with a warning log.
//! - Unmanaged installs (where no `policy.json` exists) return
//!   [`PolicyLoadOutcome::Absent`] and preserve existing user-config behavior.
//! - Security-sensitive consumers (such as `desktop::updater`) fail closed on
//!   [`PolicyLoadOutcome::Rejected`] so a tampered or misconfigured managed
//!   policy cannot silently re-enable updates or unlock channels.
//!   `tool_config` does the same: with a rejected policy its settings cannot be
//!   read, and the gated MCP tools are refused.
//! - Settings locked by `locked_tool_config` are enforced by [`locks`].

use crate::isolation::effective::{
    is_admin_owned_non_writable, managed_dirs_for, verify_managed_paths_ownership,
};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use url::Url;

pub mod locks;

/// Managed enterprise policy file name inside the managed directories.
pub const ENTERPRISE_POLICY_FILE: &str = "policy.json";

/// Supported `policy.json` schema version.
pub const POLICY_SCHEMA_VERSION: u32 = 1;

/// The channels `pinned_channel` can name, without the legacy names it also takes.
pub const PINNABLE_CHANNELS: &[&str] = &["oss-stable", "oss-beta", "labs-stable", "labs-beta"];

/// Maximum bytes read from `policy.json` (1 MiB) to bound startup I/O.
const MAX_POLICY_BYTES: u64 = 1024 * 1024;

fn default_schema_version() -> u32 {
    POLICY_SCHEMA_VERSION
}

/// Admin-managed enterprise policy parsed from `policy.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnterprisePolicy {
    /// Policy schema version (must be `1`).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// When `true`, disables automatic and manual update checks and restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates_disabled: Option<bool>,
    /// Pins the update channel (`"oss-stable"`, `"oss-beta"`, `"labs-stable"`,
    /// `"labs-beta"`, or legacy `"stable"`, `"beta"`, `"labs"`, `"preview"`,
    /// `"nightly"`) and rejects user channel changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_channel: Option<String>,
    /// Optional HTTPS base URL for an enterprise update mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_update_base_url: Option<String>,
    /// Settings of the user-writable `tools.json` that the policy decides, in the
    /// shape they have there. Only those in [`locks::LOCKABLE`] can be locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_tool_config: Option<serde_json::Map<String, serde_json::Value>>,
    /// Keys this build does not know. They are reported, not refused: refusing
    /// the file would also block updates over a key a newer build understands.
    #[serde(flatten)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

impl Default for EnterprisePolicy {
    fn default() -> Self {
        Self {
            schema_version: POLICY_SCHEMA_VERSION,
            updates_disabled: None,
            pinned_channel: None,
            custom_update_base_url: None,
            locked_tool_config: None,
            unknown: serde_json::Map::new(),
        }
    }
}

/// Result of inspecting the OS managed enterprise directory for `policy.json`.
#[derive(Debug, Clone, PartialEq)]
pub enum PolicyLoadOutcome {
    /// No `policy.json` exists in any managed directory (unmanaged install).
    Absent,
    /// A valid, admin-owned, non-writable `policy.json` was loaded.
    Loaded {
        policy: EnterprisePolicy,
        path: PathBuf,
    },
    /// A `policy.json` (or symlink) was found in a managed directory, but
    /// failed ownership, permissions, symlink, or schema validation.
    Rejected { path: PathBuf, reason: String },
}

impl PolicyLoadOutcome {
    /// Returns the loaded policy when valid, or `None` when absent or rejected.
    pub fn loaded(&self) -> Option<&EnterprisePolicy> {
        match self {
            Self::Loaded { policy, .. } => Some(policy),
            Self::Absent | Self::Rejected { .. } => None,
        }
    }
}

/// Validates and normalizes `custom_update_base_url` (HTTPS-only, no userinfo,
/// non-empty host, no whitespace/control characters).
pub fn validate_custom_update_base_url(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("custom_update_base_url is empty or contains whitespace/control chars".into());
    }
    let parsed = Url::parse(raw).map_err(|e| format!("invalid custom_update_base_url: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "custom_update_base_url must use https://, got '{}'",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("custom_update_base_url must not contain userinfo".into());
    }
    let Some(host) = parsed.host_str() else {
        return Err("custom_update_base_url is missing host".into());
    };
    if host.is_empty() {
        return Err("custom_update_base_url has empty host".into());
    }
    Ok(parsed.to_string())
}

fn validate_policy(mut policy: EnterprisePolicy) -> Result<EnterprisePolicy, String> {
    if policy.schema_version != POLICY_SCHEMA_VERSION {
        return Err(format!(
            "unsupported policy.json schema_version {} (expected {POLICY_SCHEMA_VERSION})",
            policy.schema_version
        ));
    }
    if let Some(ref raw_channel) = policy.pinned_channel {
        let normalized = match raw_channel.trim().to_ascii_lowercase().as_str() {
            "oss-stable" => "oss-stable".to_string(),
            "oss-beta" => "oss-beta".to_string(),
            "labs-stable" => "labs-stable".to_string(),
            "labs-beta" => "labs-beta".to_string(),
            "stable" => "stable".to_string(),
            "labs" | "preview" => "labs".to_string(),
            "beta" => "beta".to_string(),
            "nightly" => "nightly".to_string(),
            _ => {
                return Err(format!(
                    "invalid pinned_channel '{raw_channel}' (expected 'oss-stable', 'oss-beta', 'labs-stable', 'labs-beta', or legacy 'stable', 'beta', 'labs', 'nightly')"
                ));
            }
        };
        policy.pinned_channel = Some(normalized);
    }
    if let Some(ref raw_url) = policy.custom_update_base_url {
        let normalized = validate_custom_update_base_url(raw_url)?;
        policy.custom_update_base_url = Some(normalized);
    }
    Ok(policy)
}

/// Loads `policy.json` from the OS managed directories, enforcing symlink
/// refusal and admin-ownership / non-writable checks.
pub fn load_enterprise_policy() -> PolicyLoadOutcome {
    #[cfg(test)]
    if let Some(dir) = test_managed::dir() {
        return load_enterprise_policy_in_dirs(&[dir], |_| Ok(true));
    }
    let outcome = load_enterprise_policy_in_dirs(
        &managed_dirs_for(ENTERPRISE_POLICY_FILE),
        is_admin_owned_non_writable,
    );
    warn_once_per_reason(&outcome);
    outcome
}

/// Logs a rejection when it is new. Settings reads load the policy every few
/// seconds, and the same line each time would bury the rest of the log.
fn warn_once_per_reason(outcome: &PolicyLoadOutcome) {
    static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let reason = match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => Some(reason.clone()),
        PolicyLoadOutcome::Absent | PolicyLoadOutcome::Loaded { .. } => None,
    };
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *last != reason {
        if let Some(reason) = &reason {
            log::warn!(target: "enterprise_policy", "rejecting managed policy: {reason}");
        }
        *last = reason;
    }
}

/// Reads the text of a policy file, refusing one over [`MAX_POLICY_BYTES`].
pub fn read_policy_text(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path)
        .map_err(|err| format!("failed to open '{}': {err}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_POLICY_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|err| format!("failed to read '{}': {err}", path.display()))?;
    if (text.len() as u64) > MAX_POLICY_BYTES {
        return Err(format!(
            "enterprise policy '{}' exceeds {MAX_POLICY_BYTES} bytes",
            path.display()
        ));
    }
    Ok(text)
}

/// Parses and validates the text of a `policy.json`, as [`load_enterprise_policy`]
/// does once the file's ownership has been checked.
pub fn parse_policy(text: &str) -> Result<EnterprisePolicy, String> {
    validate_policy(serde_json::from_str(text).map_err(|err| format!("malformed JSON: {err}"))?)
}

/// The verdict on a policy that is not installed.
#[derive(Debug, Serialize)]
pub struct PolicyCheck {
    pub ok: bool,
    pub error: Option<String>,
    pub locked_settings: Vec<locks::LockedSetting>,
    pub problems: Vec<String>,
}

/// What [`parse_policy`]'s answer would mean once installed.
pub fn check_policy(parsed: Result<EnterprisePolicy, String>) -> PolicyCheck {
    match parsed {
        Ok(policy) => {
            let problems = policy_problems(&policy);
            let outcome = PolicyLoadOutcome::Loaded {
                policy,
                path: PathBuf::new(),
            };
            PolicyCheck {
                ok: problems.is_empty(),
                error: None,
                locked_settings: locks::ActiveLocks::from_outcome(&outcome).settings(),
                problems,
            }
        }
        Err(error) => PolicyCheck {
            ok: false,
            error: Some(error),
            locked_settings: Vec::new(),
            problems: Vec::new(),
        },
    }
}

/// Every entry of `policy` that is not in force, with the reason.
pub fn policy_problems(policy: &EnterprisePolicy) -> Vec<String> {
    policy
        .unknown
        .keys()
        .map(|key| format!("\"{key}\" is not a policy key this version knows"))
        .chain(locks::locks_of(policy).1)
        .collect()
}

/// Testable core of [`load_enterprise_policy`] accepting explicit directories
/// and an ownership/permission predicate.
pub fn load_enterprise_policy_in_dirs<F>(dirs: &[PathBuf], ownership_check: F) -> PolicyLoadOutcome
where
    F: Fn(&Path) -> Result<bool, String>,
{
    for dir in dirs {
        let path = dir.join(ENTERPRISE_POLICY_FILE);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                let reason = format!("failed to stat '{}': {err}", path.display());
                return PolicyLoadOutcome::Rejected { path, reason };
            }
        };

        if meta.file_type().is_symlink() {
            let reason = format!(
                "enterprise policy '{}' is a symlink and is refused",
                path.display()
            );
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        if !meta.file_type().is_file() {
            let reason = format!(
                "enterprise policy '{}' is not a regular file",
                path.display()
            );
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        if let Err(reason) = verify_managed_paths_ownership(dir, &[&path], &ownership_check) {
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        return match read_policy_text(&path).and_then(|text| {
            parse_policy(&text).map_err(|err| format!("'{}': {err}", path.display()))
        }) {
            Ok(policy) => PolicyLoadOutcome::Loaded { policy, path },
            Err(reason) => PolicyLoadOutcome::Rejected { path, reason },
        };
    }

    PolicyLoadOutcome::Absent
}

/// Which managed `policy.json` there is, with its modification time and
/// length, so a cached reading of it is dropped once it is added, changed or
/// removed. `None` when there is none; one that cannot be examined still counts.
pub(crate) type PolicyStamp = Option<(PathBuf, Option<(std::time::SystemTime, u64)>)>;

pub(crate) fn managed_policy_stamp() -> PolicyStamp {
    #[cfg(test)]
    if let Some(dir) = test_managed::dir() {
        return policy_stamp_in_dirs(&[dir]);
    }
    policy_stamp_in_dirs(&managed_dirs_for(ENTERPRISE_POLICY_FILE))
}

fn policy_stamp_in_dirs(dirs: &[PathBuf]) -> PolicyStamp {
    dirs.iter().find_map(|dir| {
        let path = dir.join(ENTERPRISE_POLICY_FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                let stamp = meta.modified().ok().map(|at| (at, meta.len()));
                Some((path, stamp))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some((path, None)),
        }
    })
}

/// Lays the admin-locked fields of `locked` over `base`. Objects merge key by
/// key, so locking one field leaves its neighbours to the user; any other value
/// replaces the user's.
pub(crate) fn merge_json_overlay(
    base: &mut serde_json::Map<String, serde_json::Value>,
    locked: &serde_json::Map<String, serde_json::Value>,
) {
    use serde_json::Value::Object;
    for (key, value) in locked {
        match (base.get_mut(key), value) {
            (Some(Object(base)), Object(locked)) => merge_json_overlay(base, locked),
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The reverse of [`merge_json_overlay`], for a save: puts what `saved` holds
/// for each locked field back into `next`, so a policy's values are not written
/// into the user's own file, where they would outlast the policy.
pub(crate) fn keep_saved_fields(
    next: &mut serde_json::Map<String, serde_json::Value>,
    saved: &serde_json::Map<String, serde_json::Value>,
    locked: &serde_json::Map<String, serde_json::Value>,
) {
    use serde_json::Value::Object;
    let empty = serde_json::Map::new();
    for (key, value) in locked {
        // A block left out of either side is one at its defaults.
        let saved_block = match saved.get(key) {
            Some(Object(block)) => Some(block),
            None => Some(&empty),
            Some(_) => None,
        };
        if let (Object(locked), Some(saved_block)) = (value, saved_block) {
            let block = next
                .entry(key.clone())
                .or_insert_with(|| Object(serde_json::Map::new()));
            if let Object(block) = block {
                keep_saved_fields(block, saved_block, locked);
                if block.is_empty() && !saved.contains_key(key) {
                    next.remove(key);
                }
                continue;
            }
        }
        match saved.get(key) {
            Some(kept) => next.insert(key.clone(), kept.clone()),
            None => next.remove(key),
        };
    }
}

/// A managed directory for the current test thread, in place of the machine's,
/// which only an administrator can write.
#[cfg(test)]
pub(crate) mod test_managed {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn dir() -> Option<PathBuf> {
        DIR.with_borrow(Clone::clone)
    }

    /// Puts the machine's own directory back when dropped.
    pub(crate) struct Managed;

    impl Managed {
        pub(crate) fn at(dir: &Path) -> Self {
            DIR.set(Some(dir.to_path_buf()));
            Self
        }
    }

    impl Drop for Managed {
        fn drop(&mut self) {
            DIR.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_locked_field_leaves_its_neighbours_and_a_save_puts_the_users_value_back() {
        let saved = object(json!({
            "devmap": { "binary": "/opt/devmap", "disabled": false },
            "list": [1, 2]
        }));
        let locked = object(json!({
            "devmap": { "disabled": true },
            "list": [3],
            "left_out": { "switch": true },
            "scalar": "x"
        }));
        let mut in_force = saved.clone();
        merge_json_overlay(&mut in_force, &locked);
        assert_eq!(
            in_force,
            object(json!({
                "devmap": { "binary": "/opt/devmap", "disabled": true },
                "list": [3],
                "left_out": { "switch": true },
                "scalar": "x"
            }))
        );

        let mut next = in_force;
        keep_saved_fields(&mut next, &saved, &locked);
        assert_eq!(next, saved);

        // The user's own change beside a locked field is kept, also in a block
        // the file did not have.
        let mut next = object(json!({
            "devmap": { "binary": "/new/devmap", "disabled": true },
            "list": [3],
            "left_out": { "switch": true, "mine": 1 }
        }));
        keep_saved_fields(&mut next, &saved, &locked);
        assert_eq!(
            next,
            object(json!({
                "devmap": { "binary": "/new/devmap", "disabled": false },
                "list": [1, 2],
                "left_out": { "mine": 1 }
            }))
        );
    }

    #[test]
    fn the_stamp_follows_the_policy_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = [dir.path().join("none"), dir.path().to_path_buf()];
        assert_eq!(policy_stamp_in_dirs(&dirs), None);
        let path = dir.path().join(ENTERPRISE_POLICY_FILE);
        std::fs::write(&path, "{}").unwrap();
        let first = policy_stamp_in_dirs(&dirs);
        assert!(first.is_some());
        std::fs::write(&path, "{   }").unwrap();
        assert_ne!(policy_stamp_in_dirs(&dirs), first);
    }

    #[test]
    fn absent_policy_returns_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcome = load_enterprise_policy_in_dirs(&[dir.path().to_path_buf()], |_| Ok(true));
        assert_eq!(outcome, PolicyLoadOutcome::Absent);
    }

    #[test]
    fn loads_valid_admin_owned_policy_and_canonical_channels() {
        let root = tempfile::tempdir().expect("tempdir");
        let managed = root.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let policy_path = managed.join(ENTERPRISE_POLICY_FILE);
        for (input, expected) in [
            ("oss-stable", "oss-stable"),
            ("oss-beta", "oss-beta"),
            ("labs-stable", "labs-stable"),
            ("labs-beta", "labs-beta"),
            ("stable", "stable"),
            ("preview", "labs"),
            ("labs", "labs"),
            ("beta", "beta"),
            ("nightly", "nightly"),
        ] {
            std::fs::write(
                &policy_path,
                serde_json::to_string_pretty(&json!({
                    "schema_version": 1,
                    "updates_disabled": false,
                    "pinned_channel": input,
                    "custom_update_base_url": "https://updates.corp.example.com/waylode/",
                }))
                .unwrap(),
            )
            .unwrap();
            match load_enterprise_policy_in_dirs(std::slice::from_ref(&managed), |_| Ok(true)) {
                PolicyLoadOutcome::Loaded { policy, .. } => {
                    assert_eq!(policy.pinned_channel.as_deref(), Some(expected));
                }
                other => panic!("expected Loaded for {input}, got {other:?}"),
            }
        }
    }

    #[test]
    fn rejects_invalid_schema_channel_and_non_https_url() {
        let root = tempfile::tempdir().expect("tempdir");
        let managed = root.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let policy_path = managed.join(ENTERPRISE_POLICY_FILE);

        for bad in [
            r#"{"schema_version": 2}"#,
            r#"{"schema_version": 1, "pinned_channel": "canary"}"#,
            r#"{"schema_version": 1, "custom_update_base_url": "http://insecure.example.com"}"#,
            r#"not valid json"#,
        ] {
            std::fs::write(&policy_path, bad).unwrap();
            let outcome =
                load_enterprise_policy_in_dirs(std::slice::from_ref(&managed), |_| Ok(true));
            assert!(
                matches!(outcome, PolicyLoadOutcome::Rejected { .. }),
                "expected Rejected for {bad}, got {outcome:?}"
            );
        }
    }
}
