//! The seam for provisioned runners: a cloud server the person rents with
//! their own account (BYOK). The one provider is the AWS adapter in
//! [`super::cloud`], which runs the `gitpulse-cloud` helper under the person's
//! own AWS profile; without it (no helper binary, or no `cloud-vms.json`) the
//! provisioner is [`UnconfiguredProvisioner`] and every call fails closed. No
//! provider token has a place in `runners.json` or `cloud-vms.json`: a profile
//! name replaces the token the first design would have kept in the Keychain.
//!
//! The contract a provisioner meets:
//!
//! - A provisioner hands the registry a [`Registration`] whose host key was
//!   pinned out of band (the instance generates its own, and the public half is
//!   read back through the provider's API; never a private key through
//!   cloud-init). A registration without one is refused, and the VM it came
//!   with is destroyed: there is no trust-on-first-use.
//! - The registry then writes a GitPulse-owned `ssh_config` and `known_hosts`
//!   used with `-F`, and stores a [`super::registry::ProvisionerRecord`].
//! - The runner layer reports activity and refuses teardown while sessions are
//!   live or work has not been brought back, unless the person confirms.
//! - After [`Provisioner::teardown`] the registry drops the runner and its
//!   `known_hosts` line.

use serde::{Deserialize, Serialize};

/// Validates an out-of-band SSH host public key (`<type> <base64>`).
/// Refuses empty, malformed, or control-character-bearing strings so GitPulse
/// never relies on trust-on-first-use.
pub(crate) fn validate_host_public_key(raw: &str) -> Result<(String, String), String> {
    let key = raw.trim();
    if key.is_empty() || key.len() > 4096 || key.chars().any(char::is_control) {
        return Err("The registration has no pinned host key, so it was refused: Waylode never trusts a server on its first connection.".to_string());
    }
    let parts: Vec<&str> = key.split_whitespace().collect();
    let known_kind = parts
        .first()
        .is_some_and(|kind| kind.starts_with("ssh-") || kind.starts_with("ecdsa-"));
    let data_ok = parts.get(1).is_some_and(|b64| {
        !b64.is_empty()
            && b64
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    });
    if parts.len() < 2 || !known_kind || !data_ok {
        return Err("The registration has no pinned host key, so it was refused: Waylode never trusts a server on its first connection.".to_string());
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

/// What a provisioner hands over when a server is ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    /// The `Host` alias GitPulse will write into its own `ssh_config`.
    pub alias: String,
    pub user: String,
    /// The server's address.
    pub host: String,
    /// A private key under `~/.ssh` that the server accepts.
    pub identity_file: String,
    /// The server's public host key, in `known_hosts` form, pinned out of band.
    pub host_public_key: String,
}

impl Registration {
    /// Whether the registration can be accepted: a valid alias and a host key
    /// that was pinned. Never a registration that would rely on trusting the
    /// first connection.
    pub fn validate(&self) -> Result<(), String> {
        super::ssh::validate_alias(&self.alias).map_err(|error| error.message)?;
        validate_host_public_key(&self.host_public_key)?;
        if self.user.is_empty() || self.host.is_empty() || self.identity_file.is_empty() {
            return Err("The registration is missing its user, host or identity file.".to_string());
        }
        if self
            .user
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
            || self
                .host
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || self.identity_file.chars().any(char::is_control)
        {
            return Err("The registration contains invalid characters.".to_string());
        }
        Ok(())
    }
}

/// Explicit monthly Cloud VM budget cap stored in `runners.json` (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetCapConfig {
    pub monthly_cap_cents: u64,
    pub current_spend_cents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop: Option<bool>,
}

/// Request to provision a Cloud VM via a configured [`Provisioner`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionRequest {
    pub alias: String,
    pub label: String,
    pub kind: String,
    pub size: String,
    pub region: String,
    pub idle_destroy_after_s: u64,
    pub estimated_hourly_cents: u64,
}

/// Result returned by a [`Provisioner`] when a VM is ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionOutcome {
    pub resource_id: String,
    pub registration: Registration,
    pub hourly_cost_cents: u64,
}

pub fn validate_provision_request(req: &ProvisionRequest) -> Result<(), String> {
    super::ssh::validate_alias(&req.alias).map_err(|error| error.message)?;
    let label = req.label.trim();
    if label.is_empty() || label.len() > 80 || label.chars().any(char::is_control) {
        return Err("Cloud VM label must be 1..=80 plain characters.".to_string());
    }
    for (field, val) in [
        ("kind", req.kind.as_str()),
        ("size", req.size.as_str()),
        ("region", req.region.as_str()),
    ] {
        let trimmed = val.trim();
        if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
            return Err(format!("Cloud VM {field} must be 1..=64 plain characters."));
        }
    }
    if req.idle_destroy_after_s == 0 {
        return Err("Cloud VM idle auto-destroy TTL must be greater than zero.".to_string());
    }
    Ok(())
}

/// Enforces an explicit non-zero monthly budget cap before any Cloud VM is provisioned.
pub fn validate_budget_before_provision(
    cap: Option<&BudgetCapConfig>,
    estimated_hourly_cents: u64,
) -> Result<(), String> {
    let Some(cap) = cap.filter(|c| c.monthly_cap_cents > 0) else {
        return Err(
            "Set an explicit monthly budget cap before provisioning a Cloud VM.".to_string(),
        );
    };
    let projected = cap
        .current_spend_cents
        .saturating_add(estimated_hourly_cents);
    if projected > cap.monthly_cap_cents {
        return Err(format!(
            "Monthly Cloud VM budget cap exceeded: projected {} cents > cap {} cents.",
            projected, cap.monthly_cap_cents
        ));
    }
    Ok(())
}

/// How a teardown ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Teardown {
    Destroyed,
    /// The server was already gone; the registry may drop the runner.
    AlreadyGone,
    /// The provider refused or could not be reached; the runner stays.
    Failed(String),
}

/// Implemented by the provisioning lane or test adapter.
pub trait Provisioner: Send + Sync {
    /// The provider kind recorded in `runners.json`.
    fn kind(&self) -> &'static str;
    /// What one hour of the VM `req` asks for is counted as, in cents, for the
    /// budget check. The default is the caller's own estimate and refuses a
    /// missing one; an adapter that knows the prices overrides it.
    fn hourly_cents(&self, req: &ProvisionRequest) -> Result<u64, String> {
        if req.estimated_hourly_cents == 0 {
            return Err("Enter an estimated hourly cost in cents (at least 1).".to_string());
        }
        Ok(req.estimated_hourly_cents)
    }
    /// Provisions a new VM for `req` and returns its out-of-band pinned [`Registration`].
    fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        let _ = req;
        Err("No cloud VM provider adapter is configured in this build.".to_string())
    }
    /// Destroys the server `resource_id` named.
    fn teardown(&self, resource_id: &str) -> Teardown;
}

/// Fail-closed default provisioner when no cloud VM provider adapter is configured.
pub struct UnconfiguredProvisioner;

impl Provisioner for UnconfiguredProvisioner {
    fn kind(&self) -> &'static str {
        "unconfigured"
    }

    fn teardown(&self, _resource_id: &str) -> Teardown {
        Teardown::Failed("No cloud VM provider adapter is configured in this build.".to_string())
    }
}

pub const CLOUD_VMS_CONFIG_FILE: &str = "cloud-vms.json";
const MAX_CLOUD_VMS_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_MONTHLY_BUDGET_CAP_CENTS: u64 = 100_000_000; // $1,000,000/mo ceiling

/// On-disk BYOK AWS Cloud VMs configuration (`cloud-vms.json`).
///
/// Security invariant: `#[serde(deny_unknown_fields)]` guarantees AWS secret
/// Security invariant: `#[serde(deny_unknown_fields)]` guarantees AWS secret
/// access keys or session tokens can never be stored here; Waylode relies on
/// the user's local AWS CLI `profile` credential chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudVmsConfig {
    pub version: u32,
    #[serde(default = "default_provider")]
    pub provider: String,
    pub region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub owner_tag: String,
    #[serde(default)]
    pub monthly_budget_cap_cents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_group_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_destroy_after_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_s: Option<u64>,
}

/// Webview input for `cmd_save_cloud_vms_config`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudVmsConfigInput {
    #[serde(default = "default_provider")]
    pub provider: String,
    pub region: String,
    #[serde(default)]
    pub profile: String,
    pub owner_tag: String,
    pub monthly_budget_cap_cents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_group_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_destroy_after_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_s: Option<u64>,
}

fn default_provider() -> String {
    "aws".to_string()
}

/// Webview view returned by `cmd_get_cloud_vms_config` and `cmd_save_cloud_vms_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudVmsConfigView {
    pub configured: bool,
    pub provider: String,
    pub region: String,
    pub profile: String,
    pub owner_tag: String,
    pub monthly_budget_cap_cents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_group_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_destroy_after_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_s: Option<u64>,
}

impl Default for CloudVmsConfigView {
    fn default() -> Self {
        Self {
            configured: false,
            provider: "aws".to_string(),
            region: "us-east-1".to_string(),
            profile: String::new(),
            owner_tag: String::new(),
            monthly_budget_cap_cents: 0,
            helper_path: None,
            identity_file: None,
            user: None,
            arch: None,
            subnet_id: None,
            security_group_ids: Vec::new(),
            instance_type: Some("t3.large".to_string()),
            idle_destroy_after_s: Some(3600),
            max_lifetime_s: None,
        }
    }
}

impl From<CloudVmsConfig> for CloudVmsConfigView {
    fn from(cfg: CloudVmsConfig) -> Self {
        Self {
            configured: true,
            provider: cfg.provider,
            region: cfg.region,
            profile: cfg.profile.unwrap_or_default(),
            owner_tag: cfg.owner_tag,
            monthly_budget_cap_cents: cfg.monthly_budget_cap_cents,
            helper_path: cfg.helper_path,
            identity_file: cfg.identity_file,
            user: cfg.user,
            arch: cfg.arch,
            subnet_id: cfg.subnet_id,
            security_group_ids: cfg.security_group_ids,
            instance_type: cfg.instance_type,
            idle_destroy_after_s: cfg.idle_destroy_after_s,
            max_lifetime_s: cfg.max_lifetime_s,
        }
    }
}

fn is_valid_aws_region(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() < 3 || parts.len() > 4 {
        return false;
    }
    let Some((country, rest)) = parts.split_first() else {
        return false;
    };
    let Some((number, middle)) = rest.split_last() else {
        return false;
    };
    country.len() == 2
        && country.bytes().all(|b| b.is_ascii_lowercase())
        && !number.is_empty()
        && number.len() <= 2
        && number.bytes().all(|b| b.is_ascii_digit())
        && middle
            .iter()
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_lowercase()))
}

fn looks_like_aws_credential(raw: &str) -> bool {
    let upper = raw.to_ascii_uppercase();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("aws_secret")
        || lower.contains("secret_access_key")
        || lower.contains("access_key_id")
        || lower.contains("session_token")
    {
        return true;
    }
    // Reject AWS access key IDs (`AKIA...`, `ASIA...`, `ABIA...`, `ACCA...` 20 chars).
    if raw.len() == 20
        && (upper.starts_with("AKIA")
            || upper.starts_with("ASIA")
            || upper.starts_with("ABIA")
            || upper.starts_with("ACCA"))
        && raw.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return true;
    }
    // Reject 40-char base64-like strings resembling an AWS secret access key.
    if raw.len() == 40
        && raw.bytes().any(|b| b == b'/' || b == b'+')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return true;
    }
    false
}

/// Merges an optional incoming string field onto an existing value:
/// - `None` (field omitted by caller) preserves `existing`.
/// - `Some("")` (explicitly cleared) becomes `None`.
/// - `Some(non_empty)` becomes `Some(trimmed)`.
fn merge_opt_string(incoming: &Option<String>, existing: Option<&String>) -> Option<String> {
    match incoming.as_deref().map(str::trim) {
        None => existing.cloned(),
        Some("") => None,
        Some(value) => Some(value.to_string()),
    }
}

/// Validates and normalizes BYOK `cloud-vms.json` configuration, merging
/// omitted optional fields onto `existing` so manual or advanced settings stay
/// intact. Refuses non-AWS providers, malformed regions, unsafe profiles/owner
/// tags, AWS secrets/keys, invalid helper paths, and non-positive monthly caps.
pub fn validate_and_normalize_cloud_vms_config_with_existing(
    input: &CloudVmsConfigInput,
    existing: Option<&CloudVmsConfig>,
) -> Result<CloudVmsConfig, String> {
    let provider = input.provider.trim().to_ascii_lowercase();
    if provider != "aws" {
        return Err("Only BYOK provider 'aws' is supported in cloud-vms.json.".to_string());
    }
    let region = input.region.trim().to_ascii_lowercase();
    if !is_valid_aws_region(&region) {
        return Err(
            "AWS region must be a valid region identifier (for example, us-east-1 or eu-west-2)."
                .to_string(),
        );
    }
    let profile = input.profile.trim().to_string();
    if profile.is_empty()
        || profile.len() > 64
        || profile.starts_with('-')
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(
            "AWS CLI profile name must be 1..=64 characters (letters, digits, '.', '_', '-') and must not start with '-'."
                .to_string(),
        );
    }
    if looks_like_aws_credential(&profile) {
        return Err(
            "Enter an AWS CLI profile name, never an AWS access key ID or secret access key."
                .to_string(),
        );
    }
    let owner_tag = input.owner_tag.trim().to_string();
    if owner_tag.is_empty()
        || owner_tag.len() > 64
        || !owner_tag.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':' | b'/')
        })
    {
        return Err(
            "Owner tag must be 1..=64 safe characters (letters, digits, '.', '_', '-', '@', ':', '/')."
                .to_string(),
        );
    }
    if looks_like_aws_credential(&owner_tag) {
        return Err(
            "Owner tag must not contain AWS access keys or secret access keys.".to_string(),
        );
    }
    if input.monthly_budget_cap_cents == 0
        || input.monthly_budget_cap_cents > MAX_MONTHLY_BUDGET_CAP_CENTS
    {
        return Err(
            "Monthly budget cap must be greater than $0.00 and at most $1,000,000.00.".to_string(),
        );
    }
    let helper_path = merge_opt_string(
        &input.helper_path,
        existing.and_then(|e| e.helper_path.as_ref()),
    );
    if let Some(ref helper) = helper_path {
        super::cloud::validate_helper_executable(helper)?;
    }
    let instance_type = match input.instance_type.as_deref().map(str::trim) {
        None => existing.and_then(|e| e.instance_type.clone()),
        Some("") => None,
        Some(raw) => {
            if raw.len() > 32
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return Err(
                    "AWS instance type must be 1..=32 safe characters (for example, t3.large)."
                        .to_string(),
                );
            }
            Some(raw.to_string())
        }
    };
    let idle_destroy_after_s = match input.idle_destroy_after_s {
        None => existing.and_then(|e| e.idle_destroy_after_s),
        Some(0) => {
            return Err("Idle auto-destroy TTL must be greater than zero seconds.".to_string());
        }
        Some(secs) if secs > 7 * 24 * 3600 => {
            return Err("Idle auto-destroy TTL must be at most 7 days.".to_string());
        }
        Some(secs) => Some(secs),
    };
    let max_lifetime_s = match input.max_lifetime_s {
        None => existing.and_then(|e| e.max_lifetime_s),
        Some(0) => {
            return Err("Maximum VM lifetime must be greater than zero seconds.".to_string());
        }
        Some(secs) if secs > 30 * 24 * 3600 => {
            return Err("Maximum VM lifetime must be at most 30 days.".to_string());
        }
        Some(secs) => Some(secs),
    };
    let security_group_ids: Vec<String> = if input.security_group_ids.is_empty() {
        existing
            .map(|e| e.security_group_ids.clone())
            .unwrap_or_default()
    } else {
        input
            .security_group_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let cfg = CloudVmsConfig {
        version: 1,
        provider,
        region,
        profile: Some(profile),
        owner_tag,
        monthly_budget_cap_cents: input.monthly_budget_cap_cents,
        helper_path,
        identity_file: merge_opt_string(
            &input.identity_file,
            existing.and_then(|e| e.identity_file.as_ref()),
        ),
        user: merge_opt_string(&input.user, existing.and_then(|e| e.user.as_ref())),
        arch: merge_opt_string(&input.arch, existing.and_then(|e| e.arch.as_ref())),
        subnet_id: merge_opt_string(
            &input.subnet_id,
            existing.and_then(|e| e.subnet_id.as_ref()),
        ),
        security_group_ids,
        instance_type,
        idle_destroy_after_s,
        max_lifetime_s,
    };
    cfg.validate()?;
    Ok(cfg)
}

/// Validates and normalizes BYOK `cloud-vms.json` configuration without merging
/// an existing file.
pub fn validate_and_normalize_cloud_vms_config(
    input: &CloudVmsConfigInput,
) -> Result<CloudVmsConfig, String> {
    validate_and_normalize_cloud_vms_config_with_existing(input, None)
}

pub fn load_cloud_vms_config_in_dir(
    dir: &std::path::Path,
) -> Result<Option<CloudVmsConfig>, String> {
    use std::io::Read as _;
    let path = dir.join(CLOUD_VMS_CONFIG_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read {CLOUD_VMS_CONFIG_FILE}: {e}")),
    };
    if !meta.is_file() || meta.len() > MAX_CLOUD_VMS_CONFIG_BYTES {
        return Err(format!(
            "{CLOUD_VMS_CONFIG_FILE} must be a regular file under 64 KiB."
        ));
    }
    let file = std::fs::File::open(&path)
        .map_err(|e| format!("Could not open {CLOUD_VMS_CONFIG_FILE}: {e}"))?;
    let mut buf = Vec::new();
    file.take(MAX_CLOUD_VMS_CONFIG_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Could not read {CLOUD_VMS_CONFIG_FILE}: {e}"))?;
    if buf.len() as u64 > MAX_CLOUD_VMS_CONFIG_BYTES {
        return Err(format!("{CLOUD_VMS_CONFIG_FILE} exceeds 64 KiB."));
    }
    let mut cfg: CloudVmsConfig = serde_json::from_slice(&buf).map_err(|_| {
        format!("{CLOUD_VMS_CONFIG_FILE} is invalid or contains unsupported fields.")
    })?;
    cfg.provider = cfg.provider.trim().to_ascii_lowercase();
    cfg.region = cfg.region.trim().to_ascii_lowercase();
    cfg.owner_tag = cfg.owner_tag.trim().to_string();
    if let Some(p) = cfg.profile.as_mut() {
        *p = p.trim().to_string();
    }
    if let Some(p) = cfg.profile.as_deref() {
        if looks_like_aws_credential(p) {
            return Err(
                "Enter an AWS CLI profile name, never an AWS access key ID or secret access key."
                    .to_string(),
            );
        }
    }
    if looks_like_aws_credential(&cfg.owner_tag) {
        return Err(
            "Owner tag must not contain AWS access keys or secret access keys.".to_string(),
        );
    }
    if cfg.monthly_budget_cap_cents > MAX_MONTHLY_BUDGET_CAP_CENTS {
        return Err("Monthly budget cap must be at most $1,000,000.00.".to_string());
    }
    cfg.validate()?;
    Ok(Some(cfg))
}

/// Atomically writes `bytes` to `path` with mode 0600 using a random sibling
/// temporary file opened with `O_CREAT | O_EXCL | O_NOFOLLOW`, `sync_all`,
/// `rename`, and parent-directory `fsync`. Refuses symlinked targets and never
/// follows a pre-planted `*.tmp` symlink.
pub(crate) fn write_private_file_atomic(
    path: &std::path::Path,
    bytes: &[u8],
    label: &str,
) -> Result<(), String> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .ok_or_else(|| format!("{label} has no parent directory."))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create config directory for {label}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("Refusing to overwrite symlinked {label}."));
        }
    }
    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand)
        .map_err(|_| format!("Could not generate random temp suffix for {label}."))?;
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("state");
    let tmp = dir.join(format!(".{file_name}.{suffix}.tmp"));

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("Could not create temp file for {label}: {e}"))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not write {label}: {e}"));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not save {label}: {e}"));
    }
    #[cfg(unix)]
    if let Ok(parent_fd) = std::fs::File::open(dir) {
        let _ = parent_fd.sync_all();
    }
    Ok(())
}

pub fn save_cloud_vms_config_in_dir(
    dir: &std::path::Path,
    input: &CloudVmsConfigInput,
) -> Result<CloudVmsConfig, String> {
    let existing = load_cloud_vms_config_in_dir(dir).ok().flatten();
    let cfg = validate_and_normalize_cloud_vms_config_with_existing(input, existing.as_ref())?;
    let path = dir.join(CLOUD_VMS_CONFIG_FILE);
    let bytes = serde_json::to_vec_pretty(&cfg)
        .map_err(|e| format!("Could not serialize {CLOUD_VMS_CONFIG_FILE}: {e}"))?;
    write_private_file_atomic(&path, &bytes, CLOUD_VMS_CONFIG_FILE)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(key: &str) -> Registration {
        Registration {
            alias: "gp-cloud-1".into(),
            user: "gitpulse".into(),
            host: "203.0.113.7".into(),
            identity_file: "/Users/a/.ssh/id_ed25519".into(),
            host_public_key: key.into(),
        }
    }

    #[test]
    fn a_registration_without_a_pinned_host_key_is_refused() {
        assert!(registration("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample")
            .validate()
            .is_ok());
        for missing in [
            "",
            "   ",
            "ssh-ed25519",
            "garbage",
            "ssh-ed25519 not$base64",
        ] {
            let error = registration(missing).validate().unwrap_err();
            assert!(error.contains("first connection"), "{missing:?}: {error}");
        }
        let mut bad_alias = registration("ssh-ed25519 AAAA");
        bad_alias.alias = "-oProxyCommand=x".into();
        assert!(bad_alias.validate().is_err());
    }

    #[test]
    fn budget_cap_is_mandatory_before_first_provision_and_blocks_overspend() {
        let missing = validate_budget_before_provision(None, 50).unwrap_err();
        assert!(missing.contains("budget cap"), "{missing}");

        let zero_cap = BudgetCapConfig {
            monthly_cap_cents: 0,
            current_spend_cents: 0,
            hard_stop: Some(true),
        };
        assert!(validate_budget_before_provision(Some(&zero_cap), 50).is_err());

        let tight_cap = BudgetCapConfig {
            monthly_cap_cents: 100,
            current_spend_cents: 80,
            hard_stop: Some(true),
        };
        assert!(validate_budget_before_provision(Some(&tight_cap), 20).is_ok());
        let over = validate_budget_before_provision(Some(&tight_cap), 21).unwrap_err();
        assert!(over.contains("exceeded"), "{over}");
    }

    #[test]
    fn unconfigured_provisioner_fails_closed() {
        let req = ProvisionRequest {
            alias: "gp-cloud-1".into(),
            label: "Cloud Box".into(),
            kind: "ephemeral_cloud".into(),
            size: "small".into(),
            region: "us-east".into(),
            idle_destroy_after_s: 3600,
            estimated_hourly_cents: 12,
        };
        assert!(validate_provision_request(&req).is_ok());
        let p = UnconfiguredProvisioner;
        assert!(p.provision(&req).is_err());
        assert!(matches!(p.teardown("vm-1"), Teardown::Failed(_)));
    }

    // Used only by the `#[cfg(unix)]` provisioning test below.
    #[cfg(unix)]
    struct MockProvisioner {
        pinned_key: String,
        teardown_fail: std::sync::Mutex<Option<String>>,
    }

    #[cfg(unix)]
    impl Provisioner for MockProvisioner {
        fn kind(&self) -> &'static str {
            "mock_cloud"
        }

        fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
            Ok(ProvisionOutcome {
                resource_id: format!("vm-{}", req.alias),
                registration: Registration {
                    alias: req.alias.clone(),
                    user: "gitpulse".into(),
                    host: "203.0.113.42".into(),
                    identity_file: "/Users/a/.ssh/id_ed25519".into(),
                    host_public_key: self.pinned_key.clone(),
                },
                hourly_cost_cents: req.estimated_hourly_cents,
            })
        }

        fn teardown(&self, _resource_id: &str) -> Teardown {
            if let Some(msg) = self.teardown_fail.lock().unwrap().clone() {
                Teardown::Failed(msg)
            } else {
                Teardown::Destroyed
            }
        }
    }

    // Windows: pinning a known_hosts file refuses a backslash path
    // (`is_recorded_path`), and remote runners are unsupported there
    // (`service::platform_supported`, and `provision_vm` refuses there).
    #[cfg(unix)]
    #[test]
    fn provision_works_without_sign_in_and_enforces_budget_and_teardown_guards() {
        use crate::runner::error::Code;
        use crate::runner::registry::{self, Session, SessionState};
        use crate::runner::service::{Deps, RunnerService};
        use crate::runner::ssh::SshEnv;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("runners.json");
        let provisioner = Arc::new(MockProvisioner {
            pinned_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample".into(),
            teardown_fail: std::sync::Mutex::new(None),
        });

        let make_svc = |prov: Arc<dyn Provisioner>| {
            RunnerService::new(Deps {
                state_path: Some(state_path.clone()),
                ssh: SshEnv {
                    ssh: std::path::PathBuf::from("/usr/bin/false"),
                    config_file: None,
                    known_hosts_file: None,
                    control_dir: None,
                },
                multiplexing_note: None,
                confirm: Arc::new(|_, _| true),
                clock: Arc::new(|| 1_700_000_000_000),
                max_bundle_bytes: 1024 * 1024,
                provisioner: Some(prov),
                tokens: Arc::new(crate::runner::mac_signin::NoTokens),
            })
        };

        let req = ProvisionRequest {
            alias: "gp-cloud-vm".into(),
            label: "Cloud Sandbox".into(),
            kind: "ephemeral_cloud".into(),
            size: "small".into(),
            region: "us-east".into(),
            idle_destroy_after_s: 3600,
            estimated_hourly_cents: 25,
        };

        // 1. Without budget cap refuses provision
        let svc = make_svc(provisioner.clone());
        let no_budget = svc.provision_vm(req.clone()).unwrap_err();
        assert_eq!(no_budget.code(), Some(Code::BudgetRequired));

        // 2. Explicit budget cap enables provision; overspend refuses
        let budget = svc.set_provision_budget(30).unwrap();
        assert!(budget.cap_set);
        assert_eq!(budget.monthly_cap_cents, 30);

        let vm = svc.provision_vm(req.clone()).unwrap();
        assert_eq!(vm.origin, crate::runner::types::Origin::Provisioned);

        let mut second = req.clone();
        second.alias = "gp-cloud-vm-2".into();
        let over = svc.provision_vm(second).unwrap_err();
        assert_eq!(over.code(), Some(Code::BudgetExceeded));

        // 3. Unpinned host key refused even with budget
        let bad_prov = Arc::new(MockProvisioner {
            pinned_key: "garbage".into(),
            teardown_fail: std::sync::Mutex::new(None),
        });
        let bad_svc = make_svc(bad_prov);
        bad_svc.set_provision_budget(10_000).unwrap();
        let mut third = req;
        third.alias = "gp-cloud-vm-3".into();
        let key_err = bad_svc.provision_vm(third).unwrap_err();
        assert_eq!(key_err.code(), Some(Code::HostKeyUnknown));

        // 4. Teardown refused while live session or unreturned work exists unless confirmed == true
        let mut file = registry::load(Some(&state_path)).unwrap();
        file.runners[0].sessions.push(Session {
            id: "0123456789abcdef".into(),
            repo_path: "/tmp/repo".into(),
            repo_key: "a".repeat(40),
            head: "b".repeat(40),
            launcher: "claude".into(),
            mode: Some("ask".into()),
            created_at: 1_700_000_000_000,
            state: SessionState::Active,
            brought_back_tree: None,
            run_id: None,
            active_since: None,
            missed: 0,
            last_missed_at: None,
        });
        registry::save(Some(&state_path), &file).unwrap();

        let status = svc.provision_budget_status().unwrap();
        assert_eq!(status.vms.len(), 1);
        assert_eq!(status.vms[0].live_sessions, 1);
        assert_eq!(status.vms[0].not_brought_back, 1);
        assert_eq!(status.vms[0].hourly_cost_usd, "$0.25/hr");

        let blocked = svc.teardown_vm(&vm.id, false).unwrap_err();
        assert_eq!(blocked.code(), Some(Code::SessionRunning));

        // 5. Failed provider teardown keeps runner in registry
        *provisioner.teardown_fail.lock().unwrap() = Some("provider timeout".into());
        let failed = svc.teardown_vm(&vm.id, true).unwrap_err();
        assert_eq!(failed.code(), Some(Code::ProvisionFailed));
        assert_eq!(svc.provision_budget_status().unwrap().vms.len(), 1);

        // 6. Confirmed teardown removes runner & cleans owned ssh files
        *provisioner.teardown_fail.lock().unwrap() = None;
        let done = svc.teardown_vm(&vm.id, true).unwrap();
        assert_eq!(done.result, "destroyed");
        assert!(svc.provision_budget_status().unwrap().vms.is_empty());
    }

    #[test]
    fn cloud_vms_config_validates_fields_rejects_aws_secrets_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_cloud_vms_config_in_dir(dir.path()).unwrap(), None);

        let valid = CloudVmsConfigInput {
            provider: "aws".into(),
            region: "us-east-1".into(),
            profile: "gitpulse-runner-prod".into(),
            owner_tag: "team:platform".into(),
            monthly_budget_cap_cents: 5000,
            instance_type: Some("t3.large".into()),
            idle_destroy_after_s: Some(3600),
            ..Default::default()
        };
        let saved = save_cloud_vms_config_in_dir(dir.path(), &valid).unwrap();
        assert_eq!(saved.region, "us-east-1");
        assert_eq!(saved.monthly_budget_cap_cents, 5000);
        let loaded = load_cloud_vms_config_in_dir(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, saved);

        // Reject invalid region, zero budget cap, and AWS access key / secret strings.
        let mut bad_region = valid.clone();
        bad_region.region = "not-a-region".into();
        assert!(validate_and_normalize_cloud_vms_config(&bad_region).is_err());

        let mut zero_cap = valid.clone();
        zero_cap.monthly_budget_cap_cents = 0;
        assert!(validate_and_normalize_cloud_vms_config(&zero_cap).is_err());

        let mut leading_dash = valid.clone();
        leading_dash.profile = "-evil-flag".into();
        assert!(validate_and_normalize_cloud_vms_config(&leading_dash).is_err());

        let mut akia_profile = valid.clone();
        akia_profile.profile = "AKIAIOSFODNN7EXAMPLE".into();
        assert!(validate_and_normalize_cloud_vms_config(&akia_profile).is_err());

        let mut secret_tag = valid.clone();
        secret_tag.owner_tag = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into();
        assert!(validate_and_normalize_cloud_vms_config(&secret_tag).is_err());

        // Unknown fields (like aws_secret_access_key) in JSON are denied.
        let smuggled = r#"{"version":1,"provider":"aws","region":"us-east-1","profile":"dev","owner_tag":"me","monthly_budget_cap_cents":1000,"aws_secret_access_key":"nope"}"#;
        std::fs::write(dir.path().join(CLOUD_VMS_CONFIG_FILE), smuggled).unwrap();
        assert!(load_cloud_vms_config_in_dir(dir.path()).is_err());

        // Pre-planted legacy `.tmp` symlink must not be followed on atomic save.
        #[cfg(unix)]
        {
            let victim = dir.path().join("victim.txt");
            std::fs::write(&victim, "keep-me").unwrap();
            std::os::unix::fs::symlink(&victim, dir.path().join("cloud-vms.json.tmp")).unwrap();
            save_cloud_vms_config_in_dir(dir.path(), &valid).unwrap();
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");
        }
    }

    #[cfg(unix)]
    #[test]
    fn save_cloud_vms_config_merges_omitted_advanced_fields_and_validates_helper_path() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("gitpulse-cloud");
        std::fs::write(&helper, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Seed an existing config containing advanced manual fields and identity_file.
        let initial = CloudVmsConfig {
            version: 1,
            provider: "aws".into(),
            region: "us-east-1".into(),
            profile: Some("dev".into()),
            owner_tag: "solo".into(),
            monthly_budget_cap_cents: 5000,
            helper_path: Some(helper.to_str().unwrap().into()),
            identity_file: Some("/Users/dev/.ssh/id_ed25519".into()),
            user: Some("ubuntu".into()),
            arch: Some("x86_64".into()),
            subnet_id: Some("subnet-0123456789abcdef0".into()),
            security_group_ids: vec!["sg-0123456789abcdef0".into()],
            instance_type: Some("t3.large".into()),
            idle_destroy_after_s: Some(3600),
            max_lifetime_s: Some(86_400),
        };
        let bytes = serde_json::to_vec_pretty(&initial).unwrap();
        std::fs::write(dir.path().join(CLOUD_VMS_CONFIG_FILE), bytes).unwrap();

        // Saving from the UI drawer omits subnet_id, security_group_ids, user, arch, max_lifetime_s,
        // and even if identity_file/helper_path are omitted (None), existing values are preserved.
        let update = CloudVmsConfigInput {
            provider: "aws".into(),
            region: "us-west-2".into(),
            profile: "prod".into(),
            owner_tag: "team:core".into(),
            monthly_budget_cap_cents: 10_000,
            instance_type: Some("t3.xlarge".into()),
            idle_destroy_after_s: Some(7200),
            ..Default::default()
        };
        let merged = save_cloud_vms_config_in_dir(dir.path(), &update).unwrap();
        assert_eq!(merged.region, "us-west-2");
        assert_eq!(merged.profile.as_deref(), Some("prod"));
        assert_eq!(merged.owner_tag, "team:core");
        assert_eq!(merged.monthly_budget_cap_cents, 10_000);
        assert_eq!(merged.instance_type.as_deref(), Some("t3.xlarge"));
        assert_eq!(merged.idle_destroy_after_s, Some(7200));
        // Preserved fields:
        assert_eq!(merged.helper_path.as_deref(), helper.to_str());
        assert_eq!(
            merged.identity_file.as_deref(),
            Some("/Users/dev/.ssh/id_ed25519")
        );
        assert_eq!(merged.user.as_deref(), Some("ubuntu"));
        assert_eq!(merged.arch.as_deref(), Some("x86_64"));
        assert_eq!(
            merged.subnet_id.as_deref(),
            Some("subnet-0123456789abcdef0")
        );
        assert_eq!(
            merged.security_group_ids,
            vec!["sg-0123456789abcdef0".to_string()]
        );
        assert_eq!(merged.max_lifetime_s, Some(86_400));

        // Explicitly passing Some("") clears helper_path without wiping other fields.
        let mut clear_helper = update.clone();
        clear_helper.helper_path = Some(String::new());
        let cleared = save_cloud_vms_config_in_dir(dir.path(), &clear_helper).unwrap();
        assert_eq!(cleared.helper_path, None);
        assert_eq!(
            cleared.subnet_id.as_deref(),
            Some("subnet-0123456789abcdef0")
        );

        // Symlinked helper_path is rejected on save.
        let link = dir.path().join("helper-link");
        std::os::unix::fs::symlink(&helper, &link).unwrap();
        let mut symlink_input = update;
        symlink_input.helper_path = Some(link.to_str().unwrap().into());
        assert!(save_cloud_vms_config_in_dir(dir.path(), &symlink_input)
            .unwrap_err()
            .contains("symlink"));
    }
}
