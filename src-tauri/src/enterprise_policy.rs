//! File-based enterprise policy overlay (`policy.json`) loaded from the
//! OS-managed, admin-owned directory:
//!
//! - macOS: `/Library/Application Support/Waylode/managed/policy.json`
//! - Windows: `%ProgramData%\Waylode\managed\policy.json`
//! - Linux: `/etc/waylode/policy.json`
//!
//! Security model:
//! - Symlinks and non-admin-owned or non-admin-writable files/directories are
//!   rejected with a warning log.
//! - Unmanaged installs (where no `policy.json` exists) return
//!   [`PolicyLoadOutcome::Absent`] and preserve existing user-config behavior.
//! - Security-sensitive consumers (such as the updater) fail closed on
//!   [`PolicyLoadOutcome::Rejected`] so a tampered or misconfigured managed
//!   policy cannot silently re-enable updates or unlock channels.

use crate::isolation::effective::{
    is_admin_owned_non_writable, managed_enterprise_dirs, verify_managed_paths_ownership,
};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use url::Url;

/// Managed enterprise policy file name inside [`managed_enterprise_dirs`].
pub const ENTERPRISE_POLICY_FILE: &str = "policy.json";

/// Supported `policy.json` schema version.
pub const POLICY_SCHEMA_VERSION: u32 = 1;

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
    /// Pins the update channel (`"stable"` or `"preview"`) and rejects user
    /// channel changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_channel: Option<String>,
    /// Optional HTTPS base URL for an enterprise update mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_update_base_url: Option<String>,
    /// Partial JSON object of `ToolConfig` fields locked by IT policy and
    /// overlaid onto user-writable `tools.json` during `tool_config::load()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_tool_config: Option<serde_json::Map<String, serde_json::Value>>,
}

impl Default for EnterprisePolicy {
    fn default() -> Self {
        Self {
            schema_version: POLICY_SCHEMA_VERSION,
            updates_disabled: None,
            pinned_channel: None,
            custom_update_base_url: None,
            locked_tool_config: None,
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
        let normalized = raw_channel.trim().to_ascii_lowercase();
        if normalized != "stable" && normalized != "preview" {
            return Err(format!(
                "invalid pinned_channel '{raw_channel}' (expected 'stable' or 'preview')"
            ));
        }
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
    load_enterprise_policy_in_dirs(&managed_enterprise_dirs(), is_admin_owned_non_writable)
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
                log::warn!(target: "enterprise_policy", "rejecting managed policy: {reason}");
                return PolicyLoadOutcome::Rejected { path, reason };
            }
        };

        if meta.file_type().is_symlink() {
            let reason = format!(
                "enterprise policy '{}' is a symlink and is refused",
                path.display()
            );
            log::warn!(target: "enterprise_policy", "{reason}");
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        if !meta.file_type().is_file() {
            let reason = format!(
                "enterprise policy '{}' is not a regular file",
                path.display()
            );
            log::warn!(target: "enterprise_policy", "{reason}");
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        if let Err(reason) = verify_managed_paths_ownership(dir, &[&path], &ownership_check) {
            log::warn!(
                target: "enterprise_policy",
                "rejecting enterprise policy '{}': {reason}",
                path.display()
            );
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                let reason = format!("failed to open '{}': {err}", path.display());
                log::warn!(target: "enterprise_policy", "rejecting managed policy: {reason}");
                return PolicyLoadOutcome::Rejected { path, reason };
            }
        };

        let mut buf = String::new();
        if let Err(err) = file.take(MAX_POLICY_BYTES + 1).read_to_string(&mut buf) {
            let reason = format!("failed to read '{}': {err}", path.display());
            log::warn!(target: "enterprise_policy", "rejecting managed policy: {reason}");
            return PolicyLoadOutcome::Rejected { path, reason };
        }
        if (buf.len() as u64) > MAX_POLICY_BYTES {
            let reason = format!(
                "enterprise policy '{}' exceeds {MAX_POLICY_BYTES} bytes",
                path.display()
            );
            log::warn!(target: "enterprise_policy", "{reason}");
            return PolicyLoadOutcome::Rejected { path, reason };
        }

        let parsed: EnterprisePolicy = match serde_json::from_str(&buf) {
            Ok(p) => p,
            Err(err) => {
                let reason = format!("malformed JSON in '{}': {err}", path.display());
                log::warn!(target: "enterprise_policy", "rejecting managed policy: {reason}");
                return PolicyLoadOutcome::Rejected { path, reason };
            }
        };

        match validate_policy(parsed) {
            Ok(policy) => return PolicyLoadOutcome::Loaded { policy, path },
            Err(reason) => {
                log::warn!(
                    target: "enterprise_policy",
                    "rejecting invalid enterprise policy '{}': {reason}",
                    path.display()
                );
                return PolicyLoadOutcome::Rejected { path, reason };
            }
        }
    }

    PolicyLoadOutcome::Absent
}

/// File stamp (`(path, mtime_nanos, len)`) for cache invalidation in
/// `tool_config::load()` whenever a managed `policy.json` is added, modified,
/// or removed.
pub(crate) fn managed_policy_stamp() -> Option<(PathBuf, Option<(u128, u64)>)> {
    for dir in managed_enterprise_dirs() {
        let path = dir.join(ENTERPRISE_POLICY_FILE);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| (d.as_nanos(), meta.len()));
            return Some((path, mtime));
        }
    }
    None
}

/// Recursively overlays admin-locked JSON fields from `overlay` onto `base`.
///
/// Object values merge key-by-key so locking one field in a sub-object does not
/// erase unrelated user settings in that sub-object; scalar and array values
/// replace the user value directly. The top-level `version` key is skipped so
/// policy overlays never corrupt `tools.json` schema versioning.
pub fn merge_json_overlay(
    base: &mut serde_json::Value,
    overlay: &serde_json::Map<String, serde_json::Value>,
) {
    let Some(base_obj) = base.as_object_mut() else {
        return;
    };
    for (key, value) in overlay {
        if key == "version" {
            continue;
        }
        match (base_obj.get_mut(key), value) {
            (Some(serde_json::Value::Object(base_map)), serde_json::Value::Object(over_map)) => {
                merge_json_map(base_map, over_map);
            }
            _ => {
                base_obj.insert(key.clone(), value.clone());
            }
        }
    }
}

fn merge_json_map(
    base: &mut serde_json::Map<String, serde_json::Value>,
    overlay: &serde_json::Map<String, serde_json::Value>,
) {
    for (key, value) in overlay {
        match (base.get_mut(key), value) {
            (Some(serde_json::Value::Object(base_map)), serde_json::Value::Object(over_map)) => {
                merge_json_map(base_map, over_map);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_policy_returns_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcome = load_enterprise_policy_in_dirs(&[dir.path().to_path_buf()], |_| Ok(true));
        assert_eq!(outcome, PolicyLoadOutcome::Absent);
    }

    #[test]
    fn loads_valid_admin_owned_policy() {
        let root = tempfile::tempdir().expect("tempdir");
        let managed = root.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let policy_path = managed.join(ENTERPRISE_POLICY_FILE);
        std::fs::write(
            &policy_path,
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "updates_disabled": true,
                "pinned_channel": "STABLE",
                "custom_update_base_url": "https://updates.corp.example.com/waylode/",
                "locked_tool_config": {
                    "devmap": { "disabled": true },
                    "mcp": { "worktrees": false }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let outcome = load_enterprise_policy_in_dirs(&[managed], |_| Ok(true));
        match outcome {
            PolicyLoadOutcome::Loaded { policy, path } => {
                assert_eq!(path, policy_path);
                assert_eq!(policy.updates_disabled, Some(true));
                assert_eq!(policy.pinned_channel.as_deref(), Some("stable"));
                assert_eq!(
                    policy.custom_update_base_url.as_deref(),
                    Some("https://updates.corp.example.com/waylode/")
                );
                assert!(policy.locked_tool_config.is_some());
            }
            other => panic!("expected Loaded, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_admin_owned_or_writable_policy() {
        let root = tempfile::tempdir().expect("tempdir");
        let managed = root.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let policy_path = managed.join(ENTERPRISE_POLICY_FILE);
        std::fs::write(
            &policy_path,
            r#"{"schema_version": 1, "updates_disabled": false}"#,
        )
        .unwrap();

        let outcome = load_enterprise_policy_in_dirs(&[managed.clone()], |_| Ok(false));
        assert!(matches!(outcome, PolicyLoadOutcome::Rejected { .. }));

        // Real Unix ownership/permission check also rejects world-writable / non-root files.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o666)).unwrap();
            let real_outcome =
                load_enterprise_policy_in_dirs(&[managed], is_admin_owned_non_writable);
            assert!(matches!(real_outcome, PolicyLoadOutcome::Rejected { .. }));
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_policy() {
        let root = tempfile::tempdir().expect("tempdir");
        let managed = root.path().join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        let real_file = root.path().join("real.json");
        std::fs::write(
            &real_file,
            r#"{"schema_version": 1, "updates_disabled": true}"#,
        )
        .unwrap();
        let link = managed.join(ENTERPRISE_POLICY_FILE);
        std::os::unix::fs::symlink(&real_file, &link).unwrap();

        let outcome = load_enterprise_policy_in_dirs(&[managed], |_| Ok(true));
        match outcome {
            PolicyLoadOutcome::Rejected { reason, .. } => {
                assert!(reason.contains("symlink"), "unexpected reason: {reason}");
            }
            other => panic!("expected Rejected for symlink, got {other:?}"),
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
            r#"{"schema_version": 1, "pinned_channel": "nightly"}"#,
            r#"{"schema_version": 1, "custom_update_base_url": "http://insecure.example.com"}"#,
            r#"not valid json"#,
        ] {
            std::fs::write(&policy_path, bad).unwrap();
            let outcome = load_enterprise_policy_in_dirs(&[managed.clone()], |_| Ok(true));
            assert!(
                matches!(outcome, PolicyLoadOutcome::Rejected { .. }),
                "expected Rejected for {bad}, got {outcome:?}"
            );
        }
    }

    #[test]
    fn merge_json_overlay_preserves_unlocked_fields_and_version() {
        let mut base = json!({
            "version": 1,
            "devmap": { "binary": "/usr/local/bin/devmap", "disabled": false },
            "mcp": { "devmap": true, "worktrees": true }
        });
        let overlay = json!({
            "version": 99,
            "devmap": { "disabled": true },
            "mcp": { "worktrees": false }
        })
        .as_object()
        .unwrap()
        .clone();

        merge_json_overlay(&mut base, &overlay);
        assert_eq!(base["version"], 1);
        assert_eq!(base["devmap"]["binary"], "/usr/local/bin/devmap");
        assert_eq!(base["devmap"]["disabled"], true);
        assert_eq!(base["mcp"]["devmap"], true);
        assert_eq!(base["mcp"]["worktrees"], false);
    }
}
