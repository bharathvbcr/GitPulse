// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// How Waylode communicates with a runner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunnerTransport {
    /// Pinned OpenSSH transport (default for legacy `runners.json` entries and
    /// remote hosts/VMs such as `aws_ec2`, `ssh_generic`, `cloud_init`).
    #[default]
    Ssh,
    /// Local OCI container reached directly over `podman exec -i` or `docker exec -i`
    /// stdio pipes without an in-container SSH daemon or published TCP ports.
    OciExec {
        /// Container runtime (`"podman"` or `"docker"`).
        runtime: String,
        /// Container name or ID.
        container: String,
        /// Optional unprivileged user inside the container.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        /// Optional working directory inside the container.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workdir: Option<String>,
    },
    /// OCI container on another host: pinned OpenSSH to that host (the
    /// runner's own `ssh_config` and `known_hosts`, as for [`Self::Ssh`]), then
    /// `podman exec -i` or `docker exec -i` into the container there. The
    /// container publishes no port and runs no SSH daemon; nothing runs on the
    /// host itself except the runtime's `exec`.
    OciRemoteExec {
        /// Container runtime on the host (`"podman"` or `"docker"`).
        runtime: String,
        /// The full container ID `run -d` printed on the host.
        container: String,
        /// Optional unprivileged user inside the container.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        /// Optional working directory inside the container.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workdir: Option<String>,
    },
}

impl RunnerTransport {
    /// Returns `true` when this runner uses pinned OpenSSH transport to run
    /// commands on the host itself (no container).
    pub fn is_ssh(&self) -> bool {
        matches!(self, Self::Ssh)
    }

    /// Returns `true` when reaching this runner needs ssh at all: a plain SSH
    /// runner, or a container on another host reached over pinned SSH.
    pub fn uses_ssh(&self) -> bool {
        match self {
            Self::Ssh | Self::OciRemoteExec { .. } => true,
            Self::OciExec { .. } => false,
        }
    }

    /// The validated container `exec` of an OCI transport, `None` for
    /// [`Self::Ssh`]. For [`Self::OciRemoteExec`] this is the `exec` *as run on
    /// the remote host*: it must only ever be sent there over the runner's
    /// pinned ssh (see [`super::ssh::ExecRoute`]), never run on this machine.
    pub fn container_via(&self) -> Result<Option<super::transport::via::ViaTransport>, String> {
        match self {
            Self::Ssh => Ok(None),
            Self::OciExec {
                runtime,
                container,
                user,
                workdir,
            }
            | Self::OciRemoteExec {
                runtime,
                container,
                user,
                workdir,
            } => super::transport::via::ViaTransport::oci_exec(
                runtime,
                container.clone(),
                user.clone(),
                workdir.clone(),
            )
            .map(Some)
            .map_err(|err| err.message),
        }
    }
}

/// What a provisioner hands over when a server or container is ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    /// The `Host` alias GitPulse will write into its own `ssh_config` (or the
    /// runner alias for exec-backed local containers).
    pub alias: String,
    pub user: String,
    /// The server's address (unused for local `OciExec` containers).
    pub host: String,
    /// SSH port on `host` (defaults to `22` when omitted; unused for `OciExec`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// A private key under `~/.ssh` that the server accepts (empty for `OciExec`).
    pub identity_file: String,
    /// The server's public host key, in `known_hosts` form, pinned out of band
    /// (empty for `OciExec`).
    pub host_public_key: String,
    /// Transport used to execute commands on this runner.
    #[serde(default)]
    pub transport: RunnerTransport,
}

impl Registration {
    /// Effective SSH port (`22` when [`Self::port`] is `None`).
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(22)
    }

    /// Whether the registration can be accepted: a valid alias and either a
    /// pinned SSH host key (never trust-on-first-use), a validated local OCI
    /// exec target, or both for a container on a pinned remote host.
    pub fn validate(&self) -> Result<(), String> {
        super::ssh::validate_alias(&self.alias).map_err(|error| error.message)?;
        match &self.transport {
            RunnerTransport::Ssh => self.validate_ssh_host(),
            RunnerTransport::OciRemoteExec { container, .. } => {
                // The host is reached exactly as an SSH runner is, and the
                // container is pinned by the full ID its runtime reported on
                // that host, never by a name another container could take.
                if !super::ssh::is_container_id(container) {
                    return Err(
                        "The remote container is not pinned by its full 64-character ID."
                            .to_string(),
                    );
                }
                self.transport.container_via()?;
                self.validate_ssh_host()
            }
            RunnerTransport::OciExec { .. } => {
                self.transport.container_via()?;
                if !self.user.is_empty()
                    && self
                        .user
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err("The registration contains invalid characters.".to_string());
                }
                Ok(())
            }
        }
    }

    /// The SSH half of a registration: a pinned host key and a usable login.
    fn validate_ssh_host(&self) -> Result<(), String> {
        validate_host_public_key(&self.host_public_key)?;
        if self.port == Some(0) {
            return Err("The registration port must be between 1 and 65535.".to_string());
        }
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

/// Maximum VM lifetime (24 hours) used when neither the request nor
/// `cloud-vms.json` sets one.
pub const DEFAULT_MAX_LIFETIME_S: u64 = 24 * 3600;
/// Longest VM lifetime a request may ask for (30 days), as in `cloud-vms.json`.
pub const MAX_LIFETIME_CAP_S: u64 = 30 * 24 * 3600;

/// Derives the UTC billing month (`YYYY-MM`) from a Unix millisecond timestamp.
pub fn utc_period_ym_from_ms(ms: i64) -> String {
    let clamped = u64::try_from(ms).unwrap_or(0);
    let iso = crate::ledger::ids::iso8601_utc(clamped);
    iso.get(0..7).unwrap_or("1970-01").to_string()
}

/// Rounds `max_lifetime_s` up to whole billable hours (at least 1 hour).
pub fn lifetime_hours_ceil(max_lifetime_s: u64) -> u64 {
    max_lifetime_s.div_ceil(3600).max(1)
}

/// The cost of a VM that runs for its whole lifetime, in cents:
/// `hourly_cost_cents * ceil(max_lifetime_s / 3600)`.
pub fn calculate_reserved_cents(hourly_cost_cents: u64, max_lifetime_s: u64) -> u64 {
    hourly_cost_cents.saturating_mul(lifetime_hours_ceil(max_lifetime_s))
}

/// The unused part of a reservation, in cents, when a VM is torn down.
/// Elapsed runtime is rounded up to whole billable hours (minimum 1 hour).
pub fn calculate_teardown_refund_cents(
    reserved_cents: u64,
    hourly_cost_cents: u64,
    created_at_ms: i64,
    now_ms: i64,
) -> u64 {
    let elapsed_ms = u64::try_from(now_ms.saturating_sub(created_at_ms)).unwrap_or(0);
    let actual_hours = elapsed_ms.div_ceil(3_600_000).max(1);
    let actual_cents = hourly_cost_cents.saturating_mul(actual_hours);
    reserved_cents.saturating_sub(actual_cents)
}

/// Explicit monthly Cloud VM budget cap stored in `runners.json` (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetCapConfig {
    pub monthly_cap_cents: u64,
    pub current_spend_cents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop: Option<bool>,
    /// UTC month (`YYYY-MM`) `current_spend_cents` was counted in. Absent in a
    /// file from an older build; that spend counts for the current month.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_ym: Option<String>,
}

impl BudgetCapConfig {
    /// Returns `current_spend_cents` for `current_period_ym`, treating spend
    /// recorded for another UTC month as `0`.
    pub fn effective_spend_cents(&self, current_period_ym: &str) -> u64 {
        match self.period_ym.as_deref() {
            Some(saved) if saved != current_period_ym => 0,
            _ => self.current_spend_cents,
        }
    }

    /// Resets `current_spend_cents` to `0` if the UTC calendar month changed,
    /// and stamps `period_ym` to `current_period_ym`. Returns `true` if modified.
    pub fn rollover_if_needed(&mut self, current_period_ym: &str) -> bool {
        match self.period_ym.as_deref() {
            Some(saved) if saved == current_period_ym => false,
            Some(_) => {
                self.current_spend_cents = 0;
                self.period_ym = Some(current_period_ym.to_string());
                true
            }
            None => {
                self.period_ym = Some(current_period_ym.to_string());
                true
            }
        }
    }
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
    /// When the VM is destroyed whatever it is doing. Absent: the
    /// `cloud-vms.json` value, else [`DEFAULT_MAX_LIFETIME_S`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_s: Option<u64>,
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
    if matches!(req.max_lifetime_s, Some(secs) if secs == 0 || secs > MAX_LIFETIME_CAP_S) {
        return Err("Cloud VM maximum lifetime must be between 1 second and 30 days.".to_string());
    }
    Ok(())
}

/// Enforces an explicit non-zero monthly budget cap before any Cloud VM is
/// provisioned, counting the VM's whole `max_lifetime_s`. Returns the cents to
/// reserve.
pub fn validate_budget_before_provision(
    cap: Option<&BudgetCapConfig>,
    estimated_hourly_cents: u64,
    max_lifetime_s: u64,
    current_period_ym: &str,
) -> Result<u64, String> {
    let Some(cap) = cap.filter(|c| c.monthly_cap_cents > 0) else {
        return Err(
            "Set an explicit monthly budget cap before provisioning a Cloud VM.".to_string(),
        );
    };
    let hours = lifetime_hours_ceil(max_lifetime_s);
    let reserved_cents = calculate_reserved_cents(estimated_hourly_cents, max_lifetime_s);
    let effective_spend = cap.effective_spend_cents(current_period_ym);
    let projected = effective_spend.saturating_add(reserved_cents);
    if projected > cap.monthly_cap_cents {
        return Err(format!(
            "Monthly Cloud VM budget cap exceeded: reserving {} cents ({}h max lifetime) brings projected spend to {} cents > cap {} cents.",
            reserved_cents, hours, projected, cap.monthly_cap_cents
        ));
    }
    Ok(reserved_cents)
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

/// Supported provider identifiers accepted in `cloud-vms.json`.
pub const PROVIDER_AWS: &str = "aws";
pub const PROVIDER_AWS_EC2: &str = "aws_ec2";
pub const PROVIDER_SSH_GENERIC: &str = "ssh_generic";
pub const PROVIDER_CLOUD_INIT: &str = "cloud_init";
pub const PROVIDER_OCI_LOCAL: &str = "oci_local";
pub const PROVIDER_OCI_REMOTE: &str = "oci_remote";

pub const SUPPORTED_PROVIDERS: [&str; 6] = [
    PROVIDER_AWS,
    PROVIDER_AWS_EC2,
    PROVIDER_SSH_GENERIC,
    PROVIDER_CLOUD_INIT,
    PROVIDER_OCI_LOCAL,
    PROVIDER_OCI_REMOTE,
];

/// Returns `true` when `provider` (already trimmed/lowercased) is an AWS EC2
/// provider (`aws` or `aws_ec2`).
pub fn is_aws_provider(provider: &str) -> bool {
    matches!(provider, PROVIDER_AWS | PROVIDER_AWS_EC2)
}

/// Returns `true` when `provider` (already trimmed/lowercased) is recognized by
/// the provisioner registry.
pub fn is_supported_provider(provider: &str) -> bool {
    SUPPORTED_PROVIDERS.contains(&provider)
}

/// Factory function registered in [`ProvisionerRegistry`] for a provider name.
pub type ProvisionerFactory = Box<
    dyn Fn(
            &CloudVmsConfig,
            &std::path::Path,
            Option<std::path::PathBuf>,
        ) -> Option<std::sync::Arc<dyn Provisioner>>
        + Send
        + Sync,
>;

/// Registry dispatching `cloud-vms.json` `provider` names to concrete
/// [`Provisioner`] driver implementations. Unregistered or incomplete drivers
/// fail closed to [`UnconfiguredProvisioner`].
#[derive(Default)]
pub struct ProvisionerRegistry {
    factories: std::collections::BTreeMap<String, ProvisionerFactory>,
}

impl ProvisionerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<F>(&mut self, provider: impl Into<String>, factory: F)
    where
        F: Fn(
                &CloudVmsConfig,
                &std::path::Path,
                Option<std::path::PathBuf>,
            ) -> Option<std::sync::Arc<dyn Provisioner>>
            + Send
            + Sync
            + 'static,
    {
        self.factories.insert(
            provider.into().trim().to_ascii_lowercase(),
            Box::new(factory),
        );
    }

    pub fn supports(&self, provider: &str) -> bool {
        self.factories
            .contains_key(&provider.trim().to_ascii_lowercase())
    }

    pub fn resolve(
        &self,
        cfg: &CloudVmsConfig,
        state_path: &std::path::Path,
        helper: Option<std::path::PathBuf>,
    ) -> Option<std::sync::Arc<dyn Provisioner>> {
        let key = cfg.provider.trim().to_ascii_lowercase();
        let factory = self.factories.get(&key)?;
        factory(cfg, state_path, helper)
    }

    pub fn resolve_or_unconfigured(
        &self,
        cfg: Option<&CloudVmsConfig>,
        state_path: Option<&std::path::Path>,
        helper: Option<std::path::PathBuf>,
    ) -> std::sync::Arc<dyn Provisioner> {
        match (cfg, state_path) {
            (Some(cfg), Some(state_path)) => self
                .resolve(cfg, state_path, helper)
                .unwrap_or_else(|| std::sync::Arc::new(UnconfiguredProvisioner)),
            _ => std::sync::Arc::new(UnconfiguredProvisioner),
        }
    }
}

/// On-disk runner provisioning configuration (`cloud-vms.json`).
///
/// Security invariant: `#[serde(deny_unknown_fields)]` guarantees provider
/// secret keys, API tokens, or SSH private keys can never be stored here.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_runtime: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_runtime: Option<String>,
}

fn default_provider() -> String {
    PROVIDER_AWS.to_string()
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_runtime: Option<String>,
}

impl Default for CloudVmsConfigView {
    fn default() -> Self {
        Self {
            configured: false,
            provider: PROVIDER_AWS.to_string(),
            region: "us-east-1".to_string(),
            profile: String::new(),
            owner_tag: String::new(),
            monthly_budget_cap_cents: 0,
            identity_file: None,
            user: None,
            arch: None,
            subnet_id: None,
            security_group_ids: Vec::new(),
            instance_type: Some("t3.large".to_string()),
            idle_destroy_after_s: Some(3600),
            max_lifetime_s: None,
            endpoint: None,
            host_public_key: None,
            oci_image: None,
            oci_runtime: None,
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
            identity_file: cfg.identity_file,
            user: cfg.user,
            arch: cfg.arch,
            subnet_id: cfg.subnet_id,
            security_group_ids: cfg.security_group_ids,
            instance_type: cfg.instance_type,
            idle_destroy_after_s: cfg.idle_destroy_after_s,
            max_lifetime_s: cfg.max_lifetime_s,
            endpoint: cfg.endpoint,
            host_public_key: cfg.host_public_key,
            oci_image: cfg.oci_image,
            oci_runtime: cfg.oci_runtime,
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

pub(crate) fn is_valid_generic_region(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && !trimmed.starts_with('-')
        && !trimmed.contains("..")
        && trimmed.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

pub(crate) fn looks_like_credential(raw: &str) -> bool {
    let upper = raw.to_ascii_uppercase();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("aws_secret")
        || lower.contains("secret_access_key")
        || lower.contains("access_key_id")
        || lower.contains("session_token")
        || lower.contains("private key")
        || lower.contains("bearer ")
        || lower.starts_with(concat!("gh", "p_"))
        || lower.starts_with(concat!("github_", "pat_"))
        || lower.starts_with(concat!("sk-", "ant-"))
        || lower.starts_with(concat!("sk-", "proj-"))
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

/// Validates and normalizes `cloud-vms.json` configuration across all supported
/// providers (`aws`, `aws_ec2`, `ssh_generic`, `cloud_init`, `oci_local`,
/// `oci_remote`). Refuses unknown providers, malformed regions, credential
/// strings, and unsafe field values.
pub fn validate_and_normalize_cloud_vms_config(
    input: &CloudVmsConfigInput,
) -> Result<CloudVmsConfig, String> {
    let provider = input.provider.trim().to_ascii_lowercase();
    if !is_supported_provider(&provider) {
        return Err(format!(
            "Unsupported provider '{}' in cloud-vms.json. Supported providers: aws_ec2, ssh_generic, cloud_init, oci_local, oci_remote.",
            input.provider.trim()
        ));
    }
    let is_aws = is_aws_provider(&provider);
    let region = input.region.trim().to_ascii_lowercase();
    if is_aws {
        if !is_valid_aws_region(&region) {
            return Err(
                "AWS region must be a valid region identifier (for example, us-east-1 or eu-west-2)."
                    .to_string(),
            );
        }
    } else if !is_valid_generic_region(&region) {
        return Err(
            "Region must be 1..=64 safe lowercase characters (letters, digits, '.', '_', '-')."
                .to_string(),
        );
    }

    let raw_profile = input.profile.trim().to_string();
    let profile = if is_aws {
        if raw_profile.is_empty()
            || raw_profile.len() > 64
            || raw_profile.starts_with('-')
            || !raw_profile
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(
                "AWS CLI profile name must be 1..=64 characters (letters, digits, '.', '_', '-') and must not start with '-'."
                    .to_string(),
            );
        }
        if looks_like_credential(&raw_profile) {
            return Err(
                "Enter an AWS CLI profile name, never an AWS access key ID or secret access key."
                    .to_string(),
            );
        }
        Some(raw_profile)
    } else if raw_profile.is_empty() {
        None
    } else {
        if raw_profile.len() > 64
            || raw_profile.starts_with('-')
            || !raw_profile
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(
                "Profile name must be 1..=64 safe characters and must not start with '-'."
                    .to_string(),
            );
        }
        if looks_like_credential(&raw_profile) {
            return Err(
                "Profile name must never contain credentials or secret tokens.".to_string(),
            );
        }
        Some(raw_profile)
    };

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
    if looks_like_credential(&owner_tag) {
        return Err(
            "Owner tag must not contain access keys, tokens, or secret strings.".to_string(),
        );
    }
    if is_aws {
        if input.monthly_budget_cap_cents == 0
            || input.monthly_budget_cap_cents > MAX_MONTHLY_BUDGET_CAP_CENTS
        {
            return Err(
                "Monthly budget cap must be greater than $0.00 and at most $1,000,000.00."
                    .to_string(),
            );
        }
    } else if input.monthly_budget_cap_cents > MAX_MONTHLY_BUDGET_CAP_CENTS {
        return Err("Monthly budget cap must be at most $1,000,000.00.".to_string());
    }
    let instance_type = match input.instance_type.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            if raw.len() > 32
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return Err(
                    "Instance type must be 1..=32 safe characters (for example, t3.large)."
                        .to_string(),
                );
            }
            Some(raw.to_string())
        }
    };
    let idle_destroy_after_s = match input.idle_destroy_after_s {
        None => None,
        Some(0) => {
            return Err("Idle auto-destroy TTL must be greater than zero seconds.".to_string());
        }
        Some(secs) if secs > 7 * 24 * 3600 => {
            return Err("Idle auto-destroy TTL must be at most 7 days.".to_string());
        }
        Some(secs) => Some(secs),
    };
    let max_lifetime_s = match input.max_lifetime_s {
        None => None,
        Some(0) => {
            return Err("Maximum VM lifetime must be greater than zero seconds.".to_string());
        }
        Some(secs) if secs > 30 * 24 * 3600 => {
            return Err("Maximum VM lifetime must be at most 30 days.".to_string());
        }
        Some(secs) => Some(secs),
    };
    let trim_opt = |opt: &Option<String>| -> Option<String> {
        opt.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let endpoint = trim_opt(&input.endpoint);
    let host_public_key = trim_opt(&input.host_public_key);
    let oci_image = trim_opt(&input.oci_image);
    let oci_runtime = trim_opt(&input.oci_runtime).map(|s| s.to_ascii_lowercase());
    for (name, val) in [
        ("endpoint", endpoint.as_deref()),
        ("host_public_key", host_public_key.as_deref()),
        ("oci_image", oci_image.as_deref()),
        ("oci_runtime", oci_runtime.as_deref()),
    ] {
        if let Some(v) = val {
            if looks_like_credential(v) {
                return Err(format!(
                    "{name} must never contain credentials, private keys, or secret tokens."
                ));
            }
        }
    }
    let cfg = CloudVmsConfig {
        version: 1,
        provider,
        region,
        profile,
        owner_tag,
        monthly_budget_cap_cents: input.monthly_budget_cap_cents,
        identity_file: trim_opt(&input.identity_file),
        user: trim_opt(&input.user),
        arch: trim_opt(&input.arch),
        subnet_id: trim_opt(&input.subnet_id),
        security_group_ids: input
            .security_group_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        instance_type,
        idle_destroy_after_s,
        max_lifetime_s,
        endpoint,
        host_public_key,
        oci_image,
        oci_runtime,
    };
    cfg.validate()?;
    Ok(cfg)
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
        if looks_like_credential(p) {
            return Err(
                "Enter a profile name, never an access key ID, secret key, or token.".to_string(),
            );
        }
    }
    if looks_like_credential(&cfg.owner_tag) {
        return Err(
            "Owner tag must not contain access keys, tokens, or secret strings.".to_string(),
        );
    }
    for (name, val) in [
        ("endpoint", cfg.endpoint.as_deref()),
        ("host_public_key", cfg.host_public_key.as_deref()),
        ("oci_image", cfg.oci_image.as_deref()),
        ("oci_runtime", cfg.oci_runtime.as_deref()),
    ] {
        if let Some(v) = val {
            if looks_like_credential(v) {
                return Err(format!(
                    "{name} must never contain credentials, private keys, or secret tokens."
                ));
            }
        }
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
    let cfg = validate_and_normalize_cloud_vms_config(input)?;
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
            port: None,
            identity_file: "/Users/a/.ssh/id_ed25519".into(),
            host_public_key: key.into(),
            transport: RunnerTransport::Ssh,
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

        let mut reg = registration("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample");
        assert_eq!(reg.effective_port(), 22);
        reg.port = Some(2222);
        assert_eq!(reg.effective_port(), 2222);
        assert!(reg.validate().is_ok());
        reg.port = Some(0);
        assert!(reg.validate().is_err());
    }

    #[test]
    fn budget_cap_is_mandatory_before_first_provision_and_blocks_overspend() {
        let missing = validate_budget_before_provision(None, 50, 3600, "2026-11").unwrap_err();
        assert!(missing.contains("budget cap"), "{missing}");

        let zero_cap = BudgetCapConfig {
            monthly_cap_cents: 0,
            current_spend_cents: 0,
            hard_stop: Some(true),
            period_ym: Some("2026-11".into()),
        };
        assert!(validate_budget_before_provision(Some(&zero_cap), 50, 3600, "2026-11").is_err());

        let tight_cap = BudgetCapConfig {
            monthly_cap_cents: 100,
            current_spend_cents: 80,
            hard_stop: Some(true),
            period_ym: Some("2026-11".into()),
        };
        assert_eq!(
            validate_budget_before_provision(Some(&tight_cap), 20, 3600, "2026-11").unwrap(),
            20
        );
        let over =
            validate_budget_before_provision(Some(&tight_cap), 21, 3600, "2026-11").unwrap_err();
        assert!(over.contains("exceeded"), "{over}");

        // Full-lifetime reservation: $0.10/hr for 10h = 100 cents.
        let fresh_cap = BudgetCapConfig {
            monthly_cap_cents: 100,
            current_spend_cents: 0,
            hard_stop: Some(true),
            period_ym: Some("2026-11".into()),
        };
        assert_eq!(
            validate_budget_before_provision(Some(&fresh_cap), 10, 10 * 3600, "2026-11").unwrap(),
            100
        );
        // Partial hour rounds up: 10h + 1s => 11h => 110 cents > 100 cap.
        let partial_over =
            validate_budget_before_provision(Some(&fresh_cap), 10, 10 * 3600 + 1, "2026-11")
                .unwrap_err();
        assert!(partial_over.contains("exceeded"), "{partial_over}");

        // Month rollover ignores prior month's spend.
        assert_eq!(
            validate_budget_before_provision(Some(&tight_cap), 10, 10 * 3600, "2026-12").unwrap(),
            100
        );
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
            max_lifetime_s: None,
        };
        assert!(validate_provision_request(&req).is_ok());
        for (secs, ok) in [
            (0, false),
            (1, true),
            (MAX_LIFETIME_CAP_S, true),
            (MAX_LIFETIME_CAP_S + 1, false),
        ] {
            let mut with_lifetime = req.clone();
            with_lifetime.max_lifetime_s = Some(secs);
            assert_eq!(
                validate_provision_request(&with_lifetime).is_ok(),
                ok,
                "{secs}"
            );
        }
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
                    port: None,
                    identity_file: "/Users/a/.ssh/id_ed25519".into(),
                    host_public_key: self.pinned_key.clone(),
                    transport: RunnerTransport::Ssh,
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
            max_lifetime_s: Some(3600),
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

    #[cfg(unix)]
    #[test]
    fn full_lifetime_reservation_teardown_refund_and_utc_month_rollover() {
        use crate::runner::error::Code;
        use crate::runner::registry;
        use crate::runner::service::{Deps, RunnerService};
        use crate::runner::ssh::SshEnv;
        use std::sync::atomic::{AtomicI64, Ordering};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("runners.json");
        let provisioner = Arc::new(MockProvisioner {
            pinned_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample".into(),
            teardown_fail: std::sync::Mutex::new(None),
        });
        // 2026-11-15T00:00:00Z
        let clock_ms = Arc::new(AtomicI64::new(1_794_700_800_000));
        let clock_ref = Arc::clone(&clock_ms);
        let svc = RunnerService::new(Deps {
            state_path: Some(state_path.clone()),
            ssh: SshEnv {
                ssh: std::path::PathBuf::from("/usr/bin/false"),
                config_file: None,
                known_hosts_file: None,
                control_dir: None,
            },
            multiplexing_note: None,
            confirm: Arc::new(|_, _| true),
            clock: Arc::new(move || clock_ref.load(Ordering::SeqCst)),
            max_bundle_bytes: 1024 * 1024,
            provisioner: Some(provisioner),
            tokens: Arc::new(crate::runner::mac_signin::NoTokens),
        });

        // Cap = 99 cents: $0.10/hr * 10h = 100 cents must fail with BudgetExceeded.
        svc.set_provision_budget(99).unwrap();
        let req = ProvisionRequest {
            alias: "gp-res-1".into(),
            label: "Reserved VM".into(),
            kind: "ephemeral_cloud".into(),
            size: "small".into(),
            region: "us-east".into(),
            idle_destroy_after_s: 3600,
            estimated_hourly_cents: 10,
            max_lifetime_s: Some(10 * 3600),
        };
        let err = svc.provision_vm(req.clone()).unwrap_err();
        assert_eq!(err.code(), Some(Code::BudgetExceeded));

        // Cap = 100 cents: $0.10/hr * 10h = 100 cents succeeds and reserves 100 cents.
        svc.set_provision_budget(100).unwrap();
        let vm = svc.provision_vm(req.clone()).unwrap();
        let status = svc.provision_budget_status().unwrap();
        assert_eq!(status.current_spend_cents, 100);
        assert_eq!(status.remaining_cents, 0);
        assert_eq!(status.period_ym, "2026-11");
        assert_eq!(status.vms[0].reserved_cents, 100);

        // Advance 2 hours within the same UTC month and tear down -> 80 cents refunded.
        clock_ms.fetch_add(2 * 3_600_000, Ordering::SeqCst);
        let td = svc.teardown_vm(&vm.id, true).unwrap();
        assert!(td.detail.contains("Refunded $0.80"), "{}", td.detail);
        let after_refund = svc.provision_budget_status().unwrap();
        assert_eq!(after_refund.current_spend_cents, 20);
        assert_eq!(after_refund.remaining_cents, 80);

        // Launch another VM in 2026-11 (8h * 10c = 80c -> total spend 100c),
        // then cross UTC month boundary to 2026-12-01T00:00:00Z.
        let mut req2 = req;
        req2.alias = "gp-res-2".into();
        req2.max_lifetime_s = Some(8 * 3600);
        let vm2 = svc.provision_vm(req2).unwrap();
        assert_eq!(
            svc.provision_budget_status().unwrap().current_spend_cents,
            100
        );

        // 2026-12-01T01:00:00Z (new UTC month)
        clock_ms.store(1_796_086_800_000, Ordering::SeqCst);
        let rolled = svc.provision_budget_status().unwrap();
        assert_eq!(rolled.period_ym, "2026-12");
        assert_eq!(rolled.current_spend_cents, 0);
        assert_eq!(rolled.remaining_cents, 100);
        let persisted = registry::load(Some(&state_path)).unwrap();
        let persisted_budget = persisted.provision_budget.unwrap();
        assert_eq!(persisted_budget.period_ym.as_deref(), Some("2026-12"));
        assert_eq!(persisted_budget.current_spend_cents, 0);

        // Tearing down the 2026-11 VM in 2026-12 must NOT refund into 2026-12.
        let td2 = svc.teardown_vm(&vm2.id, true).unwrap();
        assert!(!td2.detail.contains("Refunded"), "{}", td2.detail);
        assert_eq!(
            svc.provision_budget_status().unwrap().current_spend_cents,
            0
        );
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

    #[test]
    fn multi_provider_cloud_vms_config_validates_all_drivers_and_rejects_credentials() {
        for (provider, region) in [
            ("aws", "us-east-1"),
            ("aws_ec2", "eu-west-2"),
            ("ssh_generic", "on-prem"),
            ("cloud_init", "hetzner-fsn1"),
            ("oci_local", "local"),
            ("oci_remote", "dc-west"),
        ] {
            let input = CloudVmsConfigInput {
                provider: provider.into(),
                region: region.into(),
                profile: if is_aws_provider(provider) {
                    "dev-profile".into()
                } else {
                    String::new()
                },
                owner_tag: "team:core".into(),
                monthly_budget_cap_cents: if is_aws_provider(provider) { 2500 } else { 0 },
                endpoint: Some("runner.example.com".into()),
                host_public_key: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample".into()),
                oci_image: Some("ghcr.io/bharathvbcr/waylode-headless:latest".into()),
                oci_runtime: Some("podman".into()),
                ..Default::default()
            };
            let normalized = validate_and_normalize_cloud_vms_config(&input)
                .unwrap_or_else(|e| panic!("provider {provider} should validate: {e}"));
            assert_eq!(normalized.provider, provider);
        }

        // Unknown provider is rejected.
        let unknown = CloudVmsConfigInput {
            provider: "gcp_magic".into(),
            region: "us-central1".into(),
            owner_tag: "me".into(),
            ..Default::default()
        };
        assert!(validate_and_normalize_cloud_vms_config(&unknown).is_err());

        // Private keys or PATs in any field are rejected.
        let bad_key = CloudVmsConfigInput {
            provider: "ssh_generic".into(),
            region: "local".into(),
            owner_tag: "me".into(),
            host_public_key: Some("-----BEGIN OPENSSH PRIVATE KEY-----".into()),
            ..Default::default()
        };
        assert!(validate_and_normalize_cloud_vms_config(&bad_key).is_err());

        let bad_token = CloudVmsConfigInput {
            provider: "ssh_generic".into(),
            region: "local".into(),
            owner_tag: "me".into(),
            endpoint: Some(concat!("gh", "p_1234567890abcdef").into()),
            ..Default::default()
        };
        assert!(validate_and_normalize_cloud_vms_config(&bad_token).is_err());

        // Empty registry fails closed to UnconfiguredProvisioner.
        let empty = ProvisionerRegistry::new();
        let resolved = empty.resolve_or_unconfigured(None, None, None);
        assert_eq!(resolved.kind(), "unconfigured");
    }
}
