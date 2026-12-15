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
//! - Security-sensitive consumers (such as `desktop::updater`) fail closed on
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
    /// Pins the update channel (`"stable"` or `"labs"`) and rejects user
    /// channel changes. Legacy `"beta"` / `"preview"` values are mapped to
    /// `"labs"` only during read-only config migration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_channel: Option<String>,
    /// Optional HTTPS base URL for an enterprise update mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_update_base_url: Option<String>,
    /// Partial JSON object of `ToolConfig` fields locked by IT policy.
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
        let normalized = match raw_channel.trim().to_ascii_lowercase().as_str() {
            "stable" => "stable".to_string(),
            // Read-only legacy config migration: beta/preview -> labs.
            "labs" | "beta" | "preview" => "labs".to_string(),
            other => {
                return Err(format!(
                    "invalid pinned_channel '{other}' (expected 'stable' or 'labs')"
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
