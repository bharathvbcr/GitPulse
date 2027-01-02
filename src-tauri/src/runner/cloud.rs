// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `cloud_vms` AWS adapter: a [`Provisioner`] that runs the `gitpulse-cloud`
//! helper (a Go binary, `cloud/gitpulse-cloud`, contract in its `CONTRACT.md`)
//! over one JSON request on stdin and one JSON response on stdout.
//!
//! # Security-impact statement
//!
//! - **New capability.** Launching and terminating EC2 instances in the
//!   person's own AWS account, which they pay for.
//! - **Authority.** Only the person's own AWS credential chain (a named profile,
//!   possibly SSO, or their environment) as read by the helper. GitPulse stores
//!   a profile name, a region, an owner tag and the path of an ssh key that stays
//!   in `~/.ssh`, in `cloud-vms.json` beside `runners.json`: no key, no token.
//!   Only the *public* key leaves this process, and only into the helper's
//!   request.
//! - **Cost.** The monthly cap in `runners.json` is enforced by the service
//!   before the call and passed to the helper, which refuses a request without
//!   it. The hourly price is an estimate: from a small table for the
//!   instance types Waylode knows ([`HOURLY_CENTS`]), else the caller's own.
//!   Nothing here reads AWS pricing, and nothing accrues while a VM runs.
//! - **Host keys.** The instance generates its own; the helper reads its public
//!   half back through the EC2 API and the registry pins that (no
//!   trust-on-first-use). Nothing private is placed in user-data.
//! - **Process.** The helper runs with a bounded deadline, its stdout capped,
//!   `GITPULSE_*` removed from its environment, and is killed at the deadline.
//!   [`Provisioner`] carries no cancellation token, so a caller cannot abandon a
//!   call early; the helper itself terminates an instance it launched when its
//!   own deadline passes.
//! - **When it is used.** Never unless the `cloud_vms` feature gate passed (the
//!   service checks it before asking for a provisioner), the helper binary was
//!   found, and `cloud-vms.json` names a region and an identity file. Otherwise
//!   the provisioner is [`super::provision::UnconfiguredProvisioner`], which
//!   fails closed. That is decided on every call, not once at launch.

use super::provision::{
    is_aws_provider, is_supported_provider, is_valid_generic_region, looks_like_credential,
    validate_host_public_key, ProvisionOutcome, ProvisionRequest, Provisioner, ProvisionerRegistry,
    Registration, RunnerTransport, Teardown, PROVIDER_AWS, PROVIDER_AWS_EC2, PROVIDER_CLOUD_INIT,
    PROVIDER_OCI_LOCAL, PROVIDER_OCI_REMOTE, PROVIDER_SSH_GENERIC,
};
use super::registry;
use super::service::plain;
use super::ssh::{self, is_local_ssh_path, stderr_tail, validate_alias};
use crate::engine::process::run_bounded_capped;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Sits beside `runners.json`.
pub const CONFIG_FILE: &str = "cloud-vms.json";
/// Names the helper binary, overriding the one beside the executable.
pub const HELPER_ENV: &str = "WAYLODE_CLOUD_PATH";
pub const LEGACY_HELPER_ENV: &str = "GITPULSE_CLOUD_PATH";
pub const HELPER_NAME: &str = "gitpulse-cloud";
/// The contract version this build speaks (`cloud/gitpulse-cloud/CONTRACT.md`).
pub const CONTRACT_VERSION: u64 = 1;
pub const KIND: &str = "aws_ec2";

const CONFIG_VERSION: u32 = 1;
const MAX_CONFIG_BYTES: u64 = 16 * 1024;
const MAX_PUBKEY_BYTES: u64 = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_MESSAGE_CHARS: usize = 600;
/// The helper's own deadline for a launch; it must finish or terminate first.
const PROVISION_TIMEOUT_S: u64 = 600;
/// For every other operation.
const QUICK_TIMEOUT_S: u64 = 60;
/// The helper needs this long after its deadline to terminate what it launched
/// (45 s of its own bound); the process is killed only after it.
const KILL_MARGIN: Duration = Duration::from_secs(120);

/// Unified configuration schema persisted in `cloud-vms.json`.
pub type CloudConfig = super::provision::CloudVmsConfig;

fn is_plain(text: &str, max: usize) -> bool {
    !text.is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

fn id_like(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix).is_some_and(|rest| {
        (8..=17).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

/// A region name such as `us-east-1`.
pub(crate) fn valid_region(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() >= 3
        && parts.len() <= 4
        && parts.split_last().is_some_and(|(n, rest)| {
            (1..=2).contains(&n.len())
                && n.bytes().all(|b| b.is_ascii_digit())
                && rest
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        })
}

fn inferred_arch_for_instance_type(instance_type: &str) -> Option<&'static str> {
    let family = instance_type.split('.').next()?.to_ascii_lowercase();
    if matches!(
        family.as_str(),
        "t4g"
            | "c6g"
            | "c6gd"
            | "c6gn"
            | "c7g"
            | "c7gd"
            | "c7gn"
            | "m6g"
            | "m6gd"
            | "m7g"
            | "m7gd"
            | "r6g"
            | "r6gd"
            | "r7g"
            | "r7gd"
            | "a1"
            | "im4gn"
            | "is4gen"
    ) {
        Some("arm64")
    } else if matches!(
        family.as_str(),
        "t2" | "t3"
            | "t3a"
            | "c5"
            | "c5d"
            | "c5n"
            | "c6i"
            | "c6id"
            | "c6in"
            | "c6a"
            | "c7i"
            | "m5"
            | "m5d"
            | "m6i"
            | "m6id"
            | "m6a"
            | "m7i"
            | "r5"
            | "r5d"
            | "r6i"
            | "r6a"
            | "i3"
            | "i4i"
    ) {
        Some("x86_64")
    } else {
        None
    }
}

impl CloudConfig {
    /// Every field that reaches a provisioner driver is checked here, so a
    /// hand-edited file cannot smuggle one in.
    pub fn validate(&self) -> Result<(), String> {
        let bad = |what: &str| Err(format!("{CONFIG_FILE}: {what}"));
        if self.version != CONFIG_VERSION {
            return bad("its version is not the one this build reads");
        }
        let provider = self.provider.trim().to_ascii_lowercase();
        if !is_supported_provider(&provider) {
            return bad(
                "provider must be one of aws, aws_ec2, ssh_generic, cloud_init, oci_local, or oci_remote",
            );
        }
        let is_aws = is_aws_provider(&provider);
        if let Some(profile) = &self.profile {
            let ok = (1..=128).contains(&profile.len())
                && profile.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'.' | b'@' | b':' | b'+' | b'=' | b',' | b'-')
                });
            if !ok {
                return bad("the profile name has unexpected characters");
            }
            if looks_like_credential(profile) {
                return bad("the profile must not contain credentials or secret tokens");
            }
        }
        if is_aws {
            if !valid_region(&self.region) {
                return bad("the region is not a region name such as us-east-1");
            }
        } else if !is_valid_generic_region(&self.region) {
            return bad("the region must be 1..64 safe lowercase characters");
        }
        if let Some(identity_file) = &self.identity_file {
            let bytes = identity_file.as_bytes();
            let is_windows_drive_abs = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/');
            if !(identity_file.starts_with('/') || is_windows_drive_abs)
                || !is_local_ssh_path(identity_file)
                || identity_file.split(['/', '\\']).any(|part| part == "..")
            {
                return bad("the identity file must be an absolute path of plain characters");
            }
        }
        if let Some(user) = &self.user {
            let ok = (1..=32).contains(&user.len())
                && user != "root"
                && user
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
                && user.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                });
            if !ok {
                return bad("the login user must be a lowercase name other than root");
            }
        }
        if !is_plain(&self.owner_tag, 128) {
            return bad("the owner tag must be 1..128 plain characters");
        }
        if looks_like_credential(&self.owner_tag) {
            return bad("the owner tag must not contain credentials or secret tokens");
        }
        if let Some(arch) = &self.arch {
            if arch != "arm64" && arch != "x86_64" {
                return bad("the architecture must be arm64 or x86_64");
            }
        }
        if let Some(instance_type) = &self.instance_type {
            let trimmed = instance_type.trim();
            if trimmed.is_empty()
                || trimmed.len() > 32
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return bad("the instance type must be 1..32 safe characters");
            }
            if is_aws {
                if let (Some(arch), Some(expected)) = (
                    self.arch.as_deref(),
                    inferred_arch_for_instance_type(trimmed),
                ) {
                    if arch != expected {
                        return bad("instance_type does not match configured arch");
                    }
                }
            }
        }
        if matches!(self.idle_destroy_after_s, Some(0)) {
            return bad("idle_destroy_after_s must be greater than zero");
        }
        if let Some(max_life) = self.max_lifetime_s {
            if max_life == 0 || max_life > 30 * 24 * 3600 {
                return bad("max_lifetime_s must be between 1 and 2592000 seconds");
            }
        }
        if self
            .subnet_id
            .as_deref()
            .is_some_and(|s| !id_like(s, "subnet-"))
        {
            return bad("the subnet id is not a subnet id");
        }
        if self.security_group_ids.len() > 5
            || self.security_group_ids.iter().any(|g| !id_like(g, "sg-"))
        {
            return bad("the security groups must be at most five security group ids");
        }
        if let Some(endpoint) = &self.endpoint {
            let trimmed = endpoint.trim();
            if trimmed.is_empty()
                || trimmed.len() > 253
                || trimmed.starts_with('-')
                || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
                || looks_like_credential(trimmed)
            {
                return bad(
                    "the endpoint must be a valid hostname or IP address without whitespace",
                );
            }
        }
        if let Some(key) = &self.host_public_key {
            if looks_like_credential(key) {
                return bad("host_public_key must be a public key, never a private key or secret");
            }
            validate_host_public_key(key)?;
        }
        if let Some(image) = &self.oci_image {
            let trimmed = image.trim();
            let ok = !trimmed.is_empty()
                && trimmed.len() <= 256
                && !trimmed.starts_with('-')
                && !looks_like_credential(trimmed)
                && trimmed.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'.' | b'-' | b'_' | b'/' | b':' | b'@')
                });
            if !ok {
                return bad("oci_image must be a valid OCI image reference");
            }
        }
        if let Some(runtime) = &self.oci_runtime {
            if !matches!(runtime.as_str(), "podman" | "docker") {
                return bad("oci_runtime must be 'podman' or 'docker'");
            }
        }
        Ok(())
    }

    pub(crate) fn arch(&self) -> &str {
        self.arch
            .as_deref()
            .or_else(|| {
                self.instance_type
                    .as_deref()
                    .and_then(inferred_arch_for_instance_type)
            })
            .unwrap_or("arm64")
    }

    pub(crate) fn user(&self) -> &str {
        self.user.as_deref().unwrap_or("gitpulse")
    }

    /// Reconciles an explicit `instance_type` (if configured) with `arch` and
    /// requested `size`, rejecting mismatches and falling back to [`instance_type`]
    /// when `instance_type` is omitted.
    pub(crate) fn resolved_instance_type_and_arch(
        &self,
        size: &str,
    ) -> Result<(String, String), String> {
        if let Some(explicit) = self
            .instance_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(expected_arch) = inferred_arch_for_instance_type(explicit) {
                if let Some(configured_arch) = self.arch.as_deref() {
                    if configured_arch != expected_arch {
                        return Err(format!(
                            "Configured instance_type '{explicit}' requires arch '{expected_arch}', not '{configured_arch}'."
                        ));
                    }
                }
                return Ok((explicit.to_string(), expected_arch.to_string()));
            }
            return Ok((explicit.to_string(), self.arch().to_string()));
        }
        let arch = self.arch().to_string();
        let mapped = instance_type(size, &arch)?;
        Ok((mapped.to_string(), arch))
    }
}

/// Where the config lives: beside `runners.json`.
pub fn config_path(state_path: &Path) -> PathBuf {
    state_path.with_file_name(CONFIG_FILE)
}

/// Reads and checks the config. A file that exists but cannot be used is an
/// error with a sentence for the person, never "not configured".
pub fn load_config(path: &Path) -> Result<CloudConfig, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("{CONFIG_FILE} could not be opened ({})", e.kind()))?;
    let bytes = registry::read_bounded(file, MAX_CONFIG_BYTES)
        .map_err(|_| format!("{CONFIG_FILE} could not be read within 16 KiB"))?;
    let config: CloudConfig = serde_json::from_slice(&bytes)
        .map_err(|_| format!("{CONFIG_FILE} is not valid JSON of the expected shape"))?;
    config.validate()?;
    Ok(config)
}

/// Writes the config atomically (a private temp file, then a rename), after
/// checking it, so GitPulse never writes one it would refuse to read.
pub fn save_config(path: &Path, config: &CloudConfig) -> Result<(), String> {
    config.validate()?;
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|_| format!("{CONFIG_FILE} could not be serialised"))?;
    let dir = path
        .parent()
        .ok_or_else(|| format!("{CONFIG_FILE} has no folder"))?;
    std::fs::create_dir_all(dir)
        .map_err(|_| format!("the folder for {CONFIG_FILE} could not be created"))?;
    let mut random = [0u8; 6];
    getrandom::fill(&mut random).map_err(|_| "no randomness for a temp file".to_string())?;
    let temp = dir.join(format!(".{CONFIG_FILE}.{}.tmp", hex(&random)));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut handle = options.open(&temp)?;
        handle.write_all(&bytes)?;
        handle.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("{CONFIG_FILE} could not be written"));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The helper binary: the file `GITPULSE_CLOUD_PATH` names when it is set (an
/// explicit pointer at something that is not an executable file finds nothing,
/// it does not fall back), else the one beside the running executable.
pub(crate) fn resolve_helper(env: Option<OsString>, exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(explicit) = env.filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(explicit);
        return is_executable_file(&candidate).then_some(candidate);
    }
    let beside = exe?.parent()?.join(HELPER_NAME);
    is_executable_file(&beside).then_some(beside)
}

/// [`resolve_helper`] for this process.
pub(crate) fn resolve_helper_here() -> Option<PathBuf> {
    resolve_helper(
        crate::env_compat::var_os_compat(HELPER_ENV, LEGACY_HELPER_ENV),
        std::env::current_exe().ok().as_deref(),
    )
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Builds the default [`ProvisionerRegistry`] with all supported drivers:
/// `aws` / `aws_ec2`, `ssh_generic`, `cloud_init`, `oci_local`, and `oci_remote`.
pub fn default_registry() -> ProvisionerRegistry {
    let mut reg = ProvisionerRegistry::new();
    let aws_factory = |_cfg: &CloudConfig, state_path: &Path, helper: Option<PathBuf>| {
        let helper = helper?;
        Some(
            Arc::new(CloudProvisioner::new(helper, state_path.to_path_buf()))
                as Arc<dyn Provisioner>,
        )
    };
    reg.register(PROVIDER_AWS, aws_factory);
    reg.register(PROVIDER_AWS_EC2, aws_factory);
    reg.register(PROVIDER_SSH_GENERIC, |_cfg, state_path, _helper| {
        Some(Arc::new(SshGenericProvisioner::new(state_path.to_path_buf())) as Arc<dyn Provisioner>)
    });
    reg.register(PROVIDER_CLOUD_INIT, |_cfg, state_path, _helper| {
        Some(Arc::new(CloudInitProvisioner::new(state_path.to_path_buf())) as Arc<dyn Provisioner>)
    });
    reg.register(PROVIDER_OCI_LOCAL, |_cfg, state_path, _helper| {
        Some(Arc::new(OciProvisioner::new(state_path.to_path_buf(), false)) as Arc<dyn Provisioner>)
    });
    reg.register(PROVIDER_OCI_REMOTE, |_cfg, state_path, _helper| {
        Some(Arc::new(OciProvisioner::new(state_path.to_path_buf(), true)) as Arc<dyn Provisioner>)
    });
    reg
}

/// The provisioner to use right now, or `None` when no driver can be used:
/// no state directory, no valid `cloud-vms.json`, or (for `aws`/`aws_ec2`) no
/// helper binary. Called on every provision and teardown, so configuring a
/// driver after launch takes effect without a restart.
pub(crate) fn configured(
    state_path: Option<&Path>,
    helper: Option<PathBuf>,
) -> Option<Arc<dyn Provisioner>> {
    let state_path = state_path?;
    let cfg = load_config(&config_path(state_path)).ok()?;
    default_registry().resolve(&cfg, state_path, helper)
}

/// What Waylode counts one hour of an instance type as, in whole cents rounded
/// up. Linux on-demand, taken from instances.vantage.sh on 2026-11-29 at its
/// "starting at" price (the lowest region's), in dollars per hour: t4g.small
/// 0.0168, t4g.large 0.0672, t4g.xlarge 0.1344, t3.small 0.0208, t3.large
/// 0.0832, t3.xlarge 0.1664. Another region can cost more, so this is an
/// estimate that counts against the cap, not AWS billing. No live pricing
/// call is made; a type missing here needs the caller's own estimate.
const HOURLY_CENTS: [(&str, u64); 6] = [
    ("t4g.small", 2),
    ("t4g.large", 7),
    ("t4g.xlarge", 14),
    ("t3.small", 3),
    ("t3.large", 9),
    ("t3.xlarge", 17),
];

/// The table price of `instance_type`, when it has one.
pub(crate) fn priced_hourly_cents(instance_type: &str) -> Option<u64> {
    HOURLY_CENTS
        .iter()
        .find(|(name, _)| *name == instance_type)
        .map(|(_, cents)| *cents)
}

/// Maps the abstract `size` to an instance type: a small allowlist, never a
/// string passed through.
pub(crate) fn instance_type(size: &str, arch: &str) -> Result<&'static str, String> {
    match (size.trim(), arch) {
        ("small", "arm64") => Ok("t4g.small"),
        ("medium", "arm64") => Ok("t4g.large"),
        ("large", "arm64") => Ok("t4g.xlarge"),
        ("small", "x86_64") => Ok("t3.small"),
        ("medium", "x86_64") => Ok("t3.large"),
        ("large", "x86_64") => Ok("t3.xlarge"),
        (other, _) => Err(format!(
            "Cloud VM size '{}' is not one of small, medium or large.",
            plain(other, 40)
        )),
    }
}

/// An error the helper answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HelperError {
    code: String,
    message: String,
    instance_id: Option<String>,
    cleaned_up: Option<bool>,
}

#[derive(Debug)]
enum CallError {
    /// The helper could not be run, or its answer could not be used.
    Transport(String),
    /// The helper ran and refused or failed, with a typed error.
    Helper(HelperError),
}

impl CallError {
    fn describe(&self, region: &str) -> String {
        match self {
            Self::Transport(why) => {
                format!("The cloud helper could not complete the request: {why}")
            }
            Self::Helper(error) => {
                let mut text = format!("{} ({})", error.message, error.code);
                if let Some(id) = &error.instance_id {
                    if error.cleaned_up == Some(true) {
                        text.push_str(&format!(
                            " The instance {id} that was launched has been terminated."
                        ));
                    } else {
                        text.push_str(&format!(
                            " The instance {id} in {region} may still be running and billing: terminate it in the AWS console."
                        ));
                    }
                }
                text
            }
        }
    }
}

/// Runs the `gitpulse-cloud` helper for the registry's [`Provisioner`] seam.
pub struct CloudProvisioner {
    helper: PathBuf,
    state_path: PathBuf,
    provision_timeout_s: u64,
    quick_timeout_s: u64,
    kill_margin: Duration,
}

impl CloudProvisioner {
    pub fn new(helper: PathBuf, state_path: PathBuf) -> Self {
        Self {
            helper,
            state_path,
            provision_timeout_s: PROVISION_TIMEOUT_S,
            quick_timeout_s: QUICK_TIMEOUT_S,
            kill_margin: KILL_MARGIN,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeouts(
        mut self,
        provision_s: u64,
        quick_s: u64,
        margin: Duration,
    ) -> Self {
        self.provision_timeout_s = provision_s;
        self.quick_timeout_s = quick_s;
        self.kill_margin = margin;
        self
    }

    fn config(&self) -> Result<CloudConfig, String> {
        load_config(&config_path(&self.state_path))
    }

    /// One request, one response. `Ok` holds the `result` object.
    fn call(
        &self,
        op: &str,
        cfg: &CloudConfig,
        region: &str,
        timeout_s: u64,
        params: Value,
    ) -> Result<Value, CallError> {
        let mut request = json!({
            "v": CONTRACT_VERSION,
            "op": op,
            "region": region,
            "timeout_s": timeout_s,
            "params": params,
        });
        if let Some(profile) = &cfg.profile {
            request["profile"] = json!(profile);
        }
        let body = serde_json::to_vec(&request)
            .map_err(|_| CallError::Transport("the request could not be built".into()))?;

        // Through the process seam, like every other child: the descriptor gate,
        // the GUI fallback PATH and the capture defaults all apply.
        let helper = self
            .helper
            .to_str()
            .ok_or_else(|| CallError::Transport("the helper path is not UTF-8".into()))?;
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME");
        let mut cmd = crate::engine::process::build_capture_command(
            helper,
            &[],
            None,
            &[],
            path_var.as_deref(),
            home.as_deref(),
        );
        for (name, _) in std::env::vars_os() {
            let key = name.to_string_lossy();
            if key.starts_with("GITPULSE_") || key.starts_with("WAYLODE_") {
                cmd.env_remove(&name);
            }
        }
        let deadline = Duration::from_secs(timeout_s) + self.kill_margin;
        let out = run_bounded_capped(cmd, HELPER_NAME, deadline, Some(&body), MAX_RESPONSE_BYTES)
            .map_err(|error| {
            CallError::Transport(format!(
                "it did not finish: {}",
                plain(error.message(), MAX_MESSAGE_CHARS)
            ))
        })?;
        if let Some(reason) = out.incomplete {
            return Err(CallError::Transport(format!(
                "its answer was refused: it {}",
                reason.describe()
            )));
        }

        let text = String::from_utf8_lossy(&out.stdout);
        let Ok(answer) = serde_json::from_str::<Value>(text.trim()) else {
            let tail: String = String::from_utf8_lossy(&out.stderr)
                .chars()
                .rev()
                .take(200)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Err(CallError::Transport(format!(
                "its answer was not JSON (exit {}){}",
                out.status_code,
                if tail.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", plain(tail.trim(), 200))
                }
            )));
        };
        if answer.get("v").and_then(Value::as_u64) != Some(CONTRACT_VERSION) {
            return Err(CallError::Transport(
                "it speaks a different contract version than this build".into(),
            ));
        }
        match answer.get("ok").and_then(Value::as_bool) {
            Some(true) if out.status_code == 0 => answer
                .get("result")
                .cloned()
                .ok_or_else(|| CallError::Transport("its answer had no result".into())),
            Some(true) => Err(CallError::Transport(format!(
                "it exited {} though it reported success",
                out.status_code
            ))),
            Some(false) => {
                let error = answer.get("error");
                let field = |name: &str| {
                    error
                        .and_then(|e| e.get(name))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                Err(CallError::Helper(HelperError {
                    code: plain(&field("code").unwrap_or_else(|| "unknown".into()), 64),
                    message: plain(
                        &field("message").unwrap_or_else(|| "no message".into()),
                        MAX_MESSAGE_CHARS,
                    ),
                    instance_id: field("instance_id").map(|id| plain(&id, 32)),
                    cleaned_up: error
                        .and_then(|e| e.get("cleaned_up"))
                        .and_then(Value::as_bool),
                }))
            }
            None => Err(CallError::Transport("its answer had no ok field".into())),
        }
    }
}

fn read_public_key(identity_file: &str) -> Result<String, String> {
    let path = format!("{identity_file}.pub");
    let file = std::fs::File::open(&path)
        .map_err(|e| format!("The public key {path} could not be opened ({}).", e.kind()))?;
    let bytes = registry::read_bounded(file, MAX_PUBKEY_BYTES)
        .map_err(|_| format!("The public key {path} could not be read."))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("The public key {path} is not text."))?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("The public key {path} is empty."))
}

/// A fresh EC2 `ClientToken`: a retry of the same call reuses it, a new
/// provision never does.
fn client_token() -> Result<String, String> {
    let mut random = [0u8; 12];
    getrandom::fill(&mut random).map_err(|_| "No randomness for a launch token.".to_string())?;
    Ok(format!("gp-{}", hex(&random)))
}

/// `region/instance-id`, so a teardown always runs where the instance is,
/// whatever the config says by then.
fn resource_id(region: &str, instance_id: &str) -> String {
    format!("{region}/{instance_id}")
}

fn split_resource_id(id: &str) -> Option<(&str, &str)> {
    let (region, instance) = id.split_once('/')?;
    (valid_region(region) && id_like(instance, "i-")).then_some((region, instance))
}

fn str_field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

impl Provisioner for CloudProvisioner {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// From the instance type the request resolves to (the configured one when
    /// there is one, else the size), through [`HOURLY_CENTS`]. A type outside
    /// the table needs the caller's estimate and is refused without one, never
    /// priced at a default.
    fn hourly_cents(&self, req: &ProvisionRequest) -> Result<u64, String> {
        let cfg = self.config()?;
        let (instance, _) = cfg.resolved_instance_type_and_arch(&req.size)?;
        match priced_hourly_cents(&instance) {
            Some(cents) => Ok(cents),
            None if req.estimated_hourly_cents > 0 => Ok(req.estimated_hourly_cents),
            None => Err(format!(
                "Waylode has no price for instance type '{}'. Enter an estimated hourly cost in \
                 cents, or remove the configured instance type to use small, medium or large.",
                plain(&instance, 40)
            )),
        }
    }

    fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        let cfg = self.config()?;
        if req.region.trim() != cfg.region {
            return Err(format!(
                "Waylode provisions Cloud VMs only in the configured region ({}), not {}.",
                cfg.region,
                plain(&req.region, 40)
            ));
        }
        validate_alias(&req.alias).map_err(|e| e.message)?;
        let Some(identity_file) = cfg
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(
                "Configure an SSH identity_file in cloud-vms.json before provisioning a Cloud VM."
                    .to_string(),
            );
        };
        let (instance_type, effective_arch) = cfg.resolved_instance_type_and_arch(&req.size)?;
        let hourly_cents = self.hourly_cents(req)?;

        // The cap the service checked, passed on so the helper can refuse
        // without it. A missing one is a refusal here, not a zero.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
        let period_ym = super::provision::utc_period_ym_from_ms(now_ms);
        let file = registry::load(Some(self.state_path.as_path())).map_err(|e| e.0)?;
        let budget = if let Some(b) = file
            .provision_budget
            .as_ref()
            .filter(|b| b.monthly_cap_cents > 0)
            .cloned()
        {
            b
        } else if cfg.monthly_budget_cap_cents > 0 {
            super::provision::BudgetCapConfig {
                monthly_cap_cents: cfg.monthly_budget_cap_cents,
                current_spend_cents: file
                    .provision_budget
                    .as_ref()
                    .map_or(0, |b| b.effective_spend_cents(&period_ym)),
                hard_stop: Some(true),
                period_ym: Some(period_ym.clone()),
            }
        } else {
            return Err(
                "Set an explicit monthly budget cap before provisioning a Cloud VM.".to_string(),
            );
        };

        let mut params = json!({
            "alias": req.alias,
            "label": req.label.trim(),
            "user": cfg.user(),
            "public_key": read_public_key(identity_file)?,
            "arch": effective_arch,
            "instance_type": instance_type,
            "idle_destroy_after_s": req.idle_destroy_after_s,
            "owner_tag": cfg.owner_tag,
            "client_token": client_token()?,
            "estimated_hourly_cents": hourly_cents,
            "monthly_cap_cents": budget.monthly_cap_cents,
            "current_spend_cents": budget.effective_spend_cents(&period_ym),
        });
        if let Some(max_lifetime_s) = req.max_lifetime_s.or(cfg.max_lifetime_s) {
            params["max_lifetime_s"] = json!(max_lifetime_s);
        }
        if let Some(subnet) = &cfg.subnet_id {
            params["subnet_id"] = json!(subnet);
        }
        if !cfg.security_group_ids.is_empty() {
            params["security_group_ids"] = json!(cfg.security_group_ids);
        }

        let result = self
            .call(
                "provision",
                &cfg,
                &cfg.region,
                self.provision_timeout_s,
                params,
            )
            .map_err(|error| error.describe(&cfg.region))?;
        let field = |name: &str| str_field(&result, name).map(str::to_string);
        let (Some(alias), Some(user), Some(host), Some(key), Some(instance)) = (
            field("alias"),
            field("user"),
            field("host"),
            field("host_public_key"),
            field("instance_id"),
        ) else {
            return Err(
                "The cloud helper's answer was missing fields, so the VM was not registered."
                    .to_string(),
            );
        };
        if alias != req.alias || str_field(&result, "region") != Some(cfg.region.as_str()) {
            return Err(format!(
                "The cloud helper answered for a different VM than asked ({instance}); terminate it in the AWS console."
            ));
        }
        Ok(ProvisionOutcome {
            resource_id: resource_id(&cfg.region, &instance),
            registration: Registration {
                alias,
                user,
                host,
                port: None,
                identity_file: identity_file.to_string(),
                host_public_key: key,
                transport: RunnerTransport::Ssh,
            },
            hourly_cost_cents: result
                .get("hourly_cost_cents")
                .and_then(Value::as_u64)
                .unwrap_or(hourly_cents),
        })
    }

    fn teardown(&self, resource_id: &str) -> Teardown {
        let Some((region, instance)) = split_resource_id(resource_id) else {
            return Teardown::Failed(format!(
                "'{}' is not a region/instance id this adapter created, so nothing was terminated.",
                plain(resource_id, 80)
            ));
        };
        let cfg = match self.config() {
            Ok(cfg) => cfg,
            Err(why) => return Teardown::Failed(why),
        };
        match self.call(
            "teardown",
            &cfg,
            region,
            self.quick_timeout_s,
            json!({ "instance_id": instance }),
        ) {
            Ok(result) => match str_field(&result, "result") {
                Some("destroyed") => Teardown::Destroyed,
                Some("already_gone") => Teardown::AlreadyGone,
                _ => Teardown::Failed(
                    "The cloud helper's teardown answer was not understood.".to_string(),
                ),
            },
            Err(error) => Teardown::Failed(error.describe(region)),
        }
    }
}

/// Generic SSH host driver (`ssh_generic`): attaches a pre-existing Linux SSH
/// host configured in `cloud-vms.json` with an out-of-band pinned host public
/// key. Never performs trust-on-first-use and never destroys the user's host
/// on teardown (detaches cleanly).
pub struct SshGenericProvisioner {
    state_path: PathBuf,
}

impl SshGenericProvisioner {
    pub fn new(state_path: PathBuf) -> Self {
        Self { state_path }
    }

    fn config(&self) -> Result<CloudConfig, String> {
        load_config(&config_path(&self.state_path))
    }
}

impl Provisioner for SshGenericProvisioner {
    fn kind(&self) -> &'static str {
        PROVIDER_SSH_GENERIC
    }

    fn hourly_cents(&self, req: &ProvisionRequest) -> Result<u64, String> {
        Ok(req.estimated_hourly_cents)
    }

    fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        let cfg = self.config()?;
        validate_alias(&req.alias).map_err(|e| e.message)?;
        let endpoint = cfg
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Configure an endpoint hostname or IP in cloud-vms.json for ssh_generic."
                    .to_string()
            })?;
        let identity_file = cfg
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Configure an SSH identity_file in cloud-vms.json for ssh_generic.".to_string()
            })?;
        let host_public_key = cfg
            .host_public_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "The registration has no pinned host key, so it was refused: Waylode never trusts a server on its first connection."
                    .to_string()
            })?;
        let registration = Registration {
            alias: req.alias.clone(),
            user: cfg.user().to_string(),
            host: endpoint.to_string(),
            port: None,
            identity_file: identity_file.to_string(),
            host_public_key: host_public_key.to_string(),
            transport: RunnerTransport::Ssh,
        };
        registration.validate()?;
        Ok(ProvisionOutcome {
            resource_id: format!("ssh/{}/{}", cfg.region, req.alias),
            registration,
            hourly_cost_cents: req.estimated_hourly_cents,
        })
    }

    fn teardown(&self, resource_id: &str) -> Teardown {
        if resource_id.starts_with("ssh/") {
            Teardown::Destroyed
        } else {
            Teardown::Failed(format!(
                "'{}' is not an ssh_generic resource id.",
                plain(resource_id, 80)
            ))
        }
    }
}

/// Embedded POSIX bootstrap script delivered via cloud-init `write_files` so
/// rendered `user-data` bundles are completely self-contained.
const BOOTSTRAP_SCRIPT: &str = include_str!("../../../scripts/cloud/bootstrap.sh");

/// [`BOOTSTRAP_SCRIPT`] without its comment lines. EC2 refuses user-data over 16 KiB,
/// which the whole script passes together with an RSA key.
fn compact_bootstrap_script() -> String {
    BOOTSTRAP_SCRIPT
        .lines()
        .enumerate()
        .filter(|(index, line)| *index == 0 || !line.trim_start().starts_with('#'))
        .map(|(_, line)| format!("{line}\n"))
        .collect()
}

fn indent_yaml_block(text: &str, spaces: usize) -> String {
    let prefix = " ".repeat(spaces);
    let mut out = String::with_capacity(text.len() + 256);
    for line in text.lines() {
        if !line.is_empty() {
            out.push_str(&prefix);
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Resolves the staged cloud-init `user-data` path inside the runner state
/// directory (`<state_dir>/cloud-init/<alias>/user-data`).
pub fn cloud_init_user_data_path(state_path: &Path, alias: &str) -> Option<PathBuf> {
    Some(
        state_path
            .parent()?
            .join("cloud-init")
            .join(alias)
            .join("user-data"),
    )
}

/// Renders a declarative `cloud-init` user-data payload for any cloud or
/// hypervisor (Hetzner, GCP, Libvirt, etc.). Security invariant: only the
/// user's SSH *public* key is embedded — never private keys or provider tokens.
pub fn render_cloud_init_user_data(
    user: &str,
    ssh_public_key: &str,
    workspace_dir: Option<&str>,
) -> Result<String, String> {
    if user.is_empty()
        || user == "root"
        || user.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("cloud-init user must be a non-root username without whitespace.".to_string());
    }
    let pubkey = ssh_public_key.trim();
    if pubkey.is_empty() || pubkey.chars().any(char::is_control) || looks_like_credential(pubkey) {
        return Err(
            "cloud-init ssh_public_key must be a single-line public key, never a private key or secret."
                .to_string(),
        );
    }
    let trust_cmd = match workspace_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir)
            if dir.starts_with('/')
                && !dir
                    .chars()
                    .any(|c| c.is_control() || c == '\'' || c.is_whitespace()) =>
        {
            format!(" --trust-folder '{dir}'")
        }
        Some(_) => {
            return Err(
                "cloud-init workspace_dir must be an absolute path without whitespace.".to_string(),
            );
        }
        None => String::new(),
    };
    let bootstrap_block = indent_yaml_block(&compact_bootstrap_script(), 6);
    // One line per entry: a `\` line continuation drops the next line's indentation,
    // which in YAML turns a user's key and a file's content into unknown top-level keys.
    let head = [
        "#cloud-config",
        "package_update: true",
        "packages:",
        "  - bubblewrap",
        "  - ca-certificates",
        "  - curl",
        "  - git",
        "  - openssh-server",
        "  - tar",
        "  - xz-utils",
        "users:",
        &format!("  - name: {user}"),
        "    shell: /bin/sh",
        "    sudo: false",
        "    ssh_authorized_keys:",
        &format!("      - {pubkey}"),
        "write_files:",
        "  - path: /usr/local/share/waylode/bootstrap.sh",
        "    permissions: '0755'",
        "    owner: root:root",
        "    content: |",
    ]
    .join("\n");
    let tail = [
        "runcmd:",
        "  - [sh, -c, \"command -v apt-get >/dev/null 2>&1 && apt-cache show passt >/dev/null 2>&1 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends passt || true\"]",
        "  - [sh, -c, \"mkdir -p /usr/local/bin /var/lib/waylode\"]",
        &format!(
            "  - [sh, -c, \"su - {user} -c '/usr/local/share/waylode/bootstrap.sh{trust_cmd}'\"]"
        ),
    ]
    .join("\n");
    Ok(format!("{head}\n{bootstrap_block}{tail}\n"))
}

/// Renders a portable `NoCloud` `meta-data` payload for `alias`.
pub fn render_cloud_init_meta_data(alias: &str) -> Result<String, String> {
    validate_alias(alias).map_err(|e| e.message)?;
    Ok(format!(
        "instance-id: waylode-{alias}\nlocal-hostname: {alias}\n"
    ))
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    file.write_all(content)
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("Could not flush {}: {e}", path.display()))?;
    Ok(())
}

/// Declarative `cloud-init` provisioner (`cloud_init`): validates the
/// out-of-band pinned host public key and stages secret-free `user-data` and
/// `meta-data` files in the state directory alongside the runner registration.
pub struct CloudInitProvisioner {
    state_path: PathBuf,
}

impl CloudInitProvisioner {
    pub fn new(state_path: PathBuf) -> Self {
        Self { state_path }
    }

    fn config(&self) -> Result<CloudConfig, String> {
        load_config(&config_path(&self.state_path))
    }

    /// Directory where `user-data` and `meta-data` are staged for `alias`.
    pub fn seed_dir(&self, alias: &str) -> PathBuf {
        let base = self.state_path.parent().unwrap_or_else(|| Path::new("."));
        base.join("cloud-init").join(alias)
    }
}

impl Provisioner for CloudInitProvisioner {
    fn kind(&self) -> &'static str {
        PROVIDER_CLOUD_INIT
    }

    fn hourly_cents(&self, req: &ProvisionRequest) -> Result<u64, String> {
        Ok(req.estimated_hourly_cents)
    }

    fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        let cfg = self.config()?;
        validate_alias(&req.alias).map_err(|e| e.message)?;
        let endpoint = cfg
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Configure an endpoint hostname or IP in cloud-vms.json for cloud_init.".to_string()
            })?;
        let identity_file = cfg
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Configure an SSH identity_file in cloud-vms.json for cloud_init.".to_string()
            })?;
        let host_public_key = cfg
            .host_public_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "The registration has no pinned host key, so it was refused: Waylode never trusts a server on its first connection."
                    .to_string()
            })?;
        let pubkey = read_public_key(identity_file)?;
        let user_data = render_cloud_init_user_data(cfg.user(), &pubkey, None)?;
        let meta_data = render_cloud_init_meta_data(&req.alias)?;
        let registration = Registration {
            alias: req.alias.clone(),
            user: cfg.user().to_string(),
            host: endpoint.to_string(),
            port: None,
            identity_file: identity_file.to_string(),
            host_public_key: host_public_key.to_string(),
            transport: RunnerTransport::Ssh,
        };
        registration.validate()?;
        let seed = self.seed_dir(&req.alias);
        write_private_file(&seed.join("user-data"), user_data.as_bytes())?;
        write_private_file(&seed.join("meta-data"), meta_data.as_bytes())?;
        Ok(ProvisionOutcome {
            resource_id: format!("cloud-init/{}/{}", cfg.region, req.alias),
            registration,
            hourly_cost_cents: req.estimated_hourly_cents,
        })
    }

    fn teardown(&self, resource_id: &str) -> Teardown {
        let Some(rest) = resource_id.strip_prefix("cloud-init/") else {
            return Teardown::Failed(format!(
                "'{}' is not a cloud_init resource id.",
                plain(resource_id, 80)
            ));
        };
        if let Some((_, alias)) = rest.split_once('/') {
            if validate_alias(alias).is_ok() {
                let seed = self.seed_dir(alias);
                if seed.exists() {
                    let _ = std::fs::remove_dir_all(&seed);
                }
            }
        }
        Teardown::Destroyed
    }
}

/// Default minimal headless OCI image reference for `oci_local` and `oci_remote`.
pub const DEFAULT_OCI_IMAGE: &str = "ghcr.io/bharathvbcr/waylode-headless:latest";

/// Default workspace mount point inside local headless OCI containers.
pub const DEFAULT_OCI_WORKSPACE: &str = "/home/waylode/workspace";

/// The unprivileged user the headless image creates (`Containerfile.headless`),
/// which every `exec` into the container runs as.
pub const DEFAULT_OCI_USER: &str = "waylode";

/// That user's home in the headless image, and the directory every `exec`
/// starts in. The runner scripts keep their state under `$HOME/.waylode-runner`
/// and Waylode writes session files and git mirrors relative to the starting
/// directory, so the two must be the same folder.
pub const DEFAULT_OCI_HOME: &str = "/home/waylode";

/// Local or remote OCI container provisioner (`oci_local`, `oci_remote`) using
/// `podman` or `docker` with the minimal headless OCI image.
///
/// `oci_remote` reaches its host the way an SSH runner is reached: the host key
/// pinned in `cloud-vms.json` is written to a GitPulse-owned `known_hosts`
/// beside the configuration, and every call goes through [`ssh::batch_argv`]
/// and [`ssh::run`] with `StrictHostKeyChecking=yes` and batch mode. On the host
/// only the runtime runs (`podman run -d`, `podman rm -f <id>`); the container
/// publishes no port and runs no SSH daemon, and the runner it registers
/// reaches it with the same pinned ssh followed by `podman exec -i`.
///
/// Security impact: the identity in `cloud-vms.json` logs in to the host as
/// `user`, and that login must be able to drive the runtime (rootless podman,
/// or docker's socket, which is root-equivalent on that host). So the laptop's
/// key grants a shell on the host with runtime access, which is wider than
/// main's login into the container's own sshd on port 2222; in exchange the
/// container has no listener at all, and nothing on the network can reach it
/// except through SSH to the host and the runtime socket there. The container
/// is pinned by the full ID `run -d` printed, and teardown removes exactly that
/// ID over the host key pinned at provision, never a container found by name.
pub struct OciProvisioner {
    state_path: PathBuf,
    remote: bool,
    ssh: PathBuf,
}

/// A parsed `oci-local/…` or `oci-remote/…` resource id.
#[derive(Debug, PartialEq, Eq)]
enum OciResource<'a> {
    /// `<prefix>/<region>/<alias>/<runtime>/<container id>`: the container is
    /// pinned by its ID and the runtime that started it.
    Pinned {
        alias: &'a str,
        runtime: &'a str,
        container_id: &'a str,
    },
    /// `<prefix>/<region>/<alias>`, written before containers were pinned by
    /// ID: only the name `waylode-<alias>` is known.
    Named { alias: &'a str },
}

impl OciProvisioner {
    pub fn new(state_path: PathBuf, remote: bool) -> Self {
        Self {
            state_path,
            remote,
            ssh: super::transport::default_ssh_path(),
        }
    }

    /// The same provisioner with `ssh` as the ssh program (a test's fake).
    pub fn with_ssh(mut self, ssh: PathBuf) -> Self {
        self.ssh = ssh;
        self
    }

    fn config(&self) -> Result<CloudConfig, String> {
        load_config(&config_path(&self.state_path))
    }

    /// Host workspace directory bind-mounted into a local OCI container.
    pub fn workspace_dir(&self, container_name: &str) -> PathBuf {
        let base = self.state_path.parent().unwrap_or_else(|| Path::new("."));
        base.join("oci-workspaces").join(container_name)
    }

    fn oci_runtime(cfg: &CloudConfig) -> Result<&str, String> {
        let runtime = cfg.oci_runtime.as_deref().unwrap_or("podman");
        Self::check_runtime(runtime)?;
        Ok(runtime)
    }

    fn check_runtime(runtime: &str) -> Result<(), String> {
        if matches!(runtime, "podman" | "docker") {
            Ok(())
        } else {
            Err("oci_runtime must be 'podman' or 'docker'.".to_string())
        }
    }

    /// Builds a validated argv for launching the headless OCI container
    /// (no shell interpolation, strict runtime allowlist, no published TCP
    /// ports, explicit workspace mount for `oci_local`, long-lived process).
    pub fn run_argv(&self, cfg: &CloudConfig, container_name: &str) -> Result<Vec<String>, String> {
        let runtime = Self::oci_runtime(cfg)?;
        let image = cfg.oci_image.as_deref().unwrap_or(DEFAULT_OCI_IMAGE).trim();
        if image.is_empty()
            || image.starts_with('-')
            || image.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(
                "oci_image must be a valid image reference without whitespace.".to_string(),
            );
        }
        let mut argv = vec![
            runtime.to_string(),
            "run".to_string(),
            "-d".to_string(),
            "--name".to_string(),
            container_name.to_string(),
        ];
        if !self.remote {
            let ws = self.workspace_dir(container_name);
            let ws_str = ws
                .to_str()
                .ok_or_else(|| "OCI workspace path is not valid UTF-8.".to_string())?;
            argv.push("-v".to_string());
            argv.push(format!("{ws_str}:{DEFAULT_OCI_WORKSPACE}"));
        }
        argv.push(image.to_string());
        argv.push("sleep".to_string());
        argv.push("infinity".to_string());
        Ok(argv)
    }

    /// Builds a validated argv for stopping and removing one OCI container,
    /// named by its full ID (or, for a record written before IDs were pinned,
    /// by its name).
    pub fn rm_argv(runtime: &str, container: &str) -> Result<Vec<String>, String> {
        Self::check_runtime(runtime)?;
        if container.is_empty() || container.starts_with('-') {
            return Err("That is not a container to remove.".to_string());
        }
        Ok(vec![
            runtime.to_string(),
            "rm".to_string(),
            "-f".to_string(),
            container.to_string(),
        ])
    }

    /// Runs `argv` locally and returns its exit status, its stdout and the
    /// tail of its stderr.
    fn run_local_capture(
        argv: &[String],
        timeout: Duration,
    ) -> Result<(i32, String, String), String> {
        let Some((program, args)) = argv.split_first() else {
            return Err("OCI command argv cannot be empty.".to_string());
        };
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut cmd = crate::engine::process::build_capture_command(
            program,
            &arg_refs,
            None,
            &[],
            path_var.as_deref(),
            home.as_deref(),
        );
        super::transport::apply_no_window(&mut cmd);
        for (name, _) in std::env::vars_os() {
            let key = name.to_string_lossy();
            if key.starts_with("GITPULSE_") || key.starts_with("WAYLODE_") {
                cmd.env_remove(&name);
            }
        }
        let out = run_bounded_capped(cmd, program, timeout, None, MAX_RESPONSE_BYTES)
            .map_err(|err| format!("{program} did not finish: {}", plain(err.message(), 240)))?;
        if let Some(reason) = out.incomplete {
            return Err(format!("{program} output {}.", reason.describe()));
        }
        Ok((
            out.status_code,
            String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr_tail(&out.stderr),
        ))
    }

    /// The full container ID `run -d` printed: the last non-empty stdout line,
    /// which both podman and docker write as 64 lowercase hex digits.
    fn parse_container_id(stdout: &str) -> Result<String, String> {
        let id = stdout
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or_default();
        if ssh::is_container_id(id) {
            Ok(id.to_string())
        } else {
            Err(format!(
                "The container runtime did not report the new container's full ID (got '{}'), so the container cannot be pinned.",
                plain(id, 80)
            ))
        }
    }

    /// Whether `rm -f` failed only because the container is already gone.
    /// A bare "not found" is not enough: `sh: docker: not found` means the
    /// runtime is missing, and the container may still be running.
    fn is_missing_container(stderr: &str) -> bool {
        let lower = stderr.to_ascii_lowercase();
        lower.contains("no such container")
            || lower.contains("no container with name or id")
            || lower.contains("unable to find container")
    }

    fn parse_resource_id<'a>(&self, resource_id: &'a str) -> Result<OciResource<'a>, String> {
        let expected_prefix = if self.remote {
            "oci-remote/"
        } else {
            "oci-local/"
        };
        let invalid = || {
            format!(
                "'{}' is not a valid {} resource id.",
                plain(resource_id, 80),
                self.kind()
            )
        };
        let rest = resource_id
            .strip_prefix(expected_prefix)
            .ok_or_else(invalid)?;
        let parts: Vec<&str> = rest.split('/').collect();
        let resource = match parts.as_slice() {
            [_region, alias] => OciResource::Named { alias },
            [_region, alias, runtime, container_id] => {
                Self::check_runtime(runtime)?;
                if !ssh::is_container_id(container_id) {
                    return Err(invalid());
                }
                OciResource::Pinned {
                    alias,
                    runtime,
                    container_id,
                }
            }
            _ => return Err(invalid()),
        };
        let (OciResource::Named { alias } | OciResource::Pinned { alias, .. }) = &resource;
        validate_alias(alias).map_err(|e| e.message)?;
        Ok(resource)
    }

    /// The stem of the pinned `known_hosts` and `ssh_config` this provisioner
    /// writes for the host of the container `alias` names. Runner ids are
    /// `r-<hex>`, so this never names a runner's own files.
    fn pin_stem(alias: &str) -> String {
        format!("oci-remote-{alias}")
    }

    fn config_dir(&self) -> Result<&Path, String> {
        self.state_path
            .parent()
            .ok_or_else(|| "The Waylode configuration folder could not be resolved.".to_string())
    }

    /// The host of an `oci_remote` container, from `cloud-vms.json`: what the
    /// runner registration names, with the host key pinned (never trusted on
    /// first use).
    fn remote_host(cfg: &CloudConfig, alias: &str) -> Result<Registration, String> {
        let field = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let host = field(&cfg.endpoint).ok_or_else(|| {
            "Configure an endpoint hostname or IP in cloud-vms.json for oci_remote.".to_string()
        })?;
        let identity_file = field(&cfg.identity_file).ok_or_else(|| {
            "Configure an SSH identity_file in cloud-vms.json for oci_remote.".to_string()
        })?;
        let host_public_key = field(&cfg.host_public_key).ok_or_else(|| {
            "The registration has no pinned host key, so it was refused: Waylode never trusts a server on its first connection."
                .to_string()
        })?;
        let host = Registration {
            alias: alias.to_string(),
            user: cfg.user().to_string(),
            host,
            port: None,
            identity_file,
            host_public_key,
            transport: RunnerTransport::Ssh,
        };
        host.validate()?;
        Ok(host)
    }

    /// Writes this provisioner's pinned `known_hosts` and `ssh_config` for
    /// `host` and returns the ssh environment that uses only them.
    fn pin_remote_host(&self, host: &Registration) -> Result<ssh::SshEnv, String> {
        let (key_type, key_b64) = validate_host_public_key(&host.host_public_key)?;
        let base = self.config_dir()?;
        let stem = Self::pin_stem(&host.alias);
        // Pins already here belong to a container on `alias` that has not been
        // torn down; its teardown needs them, so they are never overwritten,
        // and never removed by this attempt's cleanup.
        let held = [
            base.join(ssh::KNOWN_HOSTS_DIR)
                .join(format!("{stem}.known_hosts")),
            base.join(ssh::SSH_CONFIGS_DIR)
                .join(format!("{stem}.ssh_config")),
        ];
        if held.iter().any(|path| path.symlink_metadata().is_ok()) {
            return Err(format!(
                "A container provisioned as '{}' has not been torn down; Waylode keeps \
                 its pinned host key and will not start another under that name until \
                 it is.",
                host.alias
            ));
        }
        let line = super::hostkey::host_key_line(
            &host.host,
            &host.effective_port().to_string(),
            &key_type,
            &key_b64,
        );
        let known_hosts =
            ssh::write_pinned_known_hosts(base, &stem, &line).map_err(|e| e.message)?;
        let config = match ssh::write_provisioned_ssh_config(base, &stem, host) {
            Ok(path) => path,
            Err(error) => {
                let _ = std::fs::remove_file(&known_hosts);
                return Err(error.message);
            }
        };
        Ok(self.pinned_env(config, known_hosts))
    }

    fn pinned_env(&self, config: PathBuf, known_hosts: PathBuf) -> ssh::SshEnv {
        ssh::SshEnv {
            ssh: self.ssh.clone(),
            config_file: Some(config),
            known_hosts_file: Some(known_hosts),
            control_dir: None,
        }
    }

    /// The ssh environment pinned when the container on `alias`'s host was
    /// provisioned, or a refusal when its files are gone: teardown never falls
    /// back to the host as `cloud-vms.json` names it now.
    fn pinned_remote_env(&self, alias: &str) -> Result<ssh::SshEnv, String> {
        let base = self.config_dir()?;
        let stem = Self::pin_stem(alias);
        let known_hosts = base
            .join(ssh::KNOWN_HOSTS_DIR)
            .join(format!("{stem}.known_hosts"));
        let config = base
            .join(ssh::SSH_CONFIGS_DIR)
            .join(format!("{stem}.ssh_config"));
        if !known_hosts.is_file() || !config.is_file() {
            return Err(format!(
                "The host key pinned when the container for '{alias}' was provisioned is missing, so Waylode will not connect to its host to remove it."
            ));
        }
        Ok(self.pinned_env(config, known_hosts))
    }

    fn remove_remote_pins(&self, alias: &str) {
        let Ok(base) = self.config_dir() else {
            return;
        };
        let stem = Self::pin_stem(alias);
        let _ = std::fs::remove_file(
            base.join(ssh::KNOWN_HOSTS_DIR)
                .join(format!("{stem}.known_hosts")),
        );
        let _ = std::fs::remove_file(
            base.join(ssh::SSH_CONFIGS_DIR)
                .join(format!("{stem}.ssh_config")),
        );
    }

    /// Runs `argv` (a runtime command) on the pinned host as one remote command
    /// of single-quoted words. An ssh-level failure (exit 255: a changed or
    /// unknown host key, a refused login) is a refusal in OpenSSH's own words;
    /// any other exit is the runtime's, returned with its stderr.
    fn run_on_host(
        env: &ssh::SshEnv,
        alias: &str,
        argv: &[String],
        timeout: Duration,
    ) -> Result<(i32, String, String), String> {
        let remote = super::transport::via::posix_exec_string(argv);
        let ssh_argv = ssh::batch_argv(env, alias, &remote).map_err(|e| e.message)?;
        let run =
            ssh::run(env, &ssh_argv, None, timeout, MAX_RESPONSE_BYTES).map_err(|e| e.message)?;
        if run.status == 255 {
            return Err(ssh::classify_failure(&run.stderr).message);
        }
        Ok((
            run.status,
            String::from_utf8_lossy(&run.stdout).into_owned(),
            run.stderr,
        ))
    }

    /// What a runtime command's exit says, when it is not success: exit 127 is
    /// the shell saying the runtime itself is not installed.
    fn runtime_failure(runtime: &str, place: &str, what: &str, code: i32, stderr: &str) -> String {
        if code == 127 {
            format!(
                "{runtime} is not installed {place} (exit 127), so the container could not be {what}: {}",
                plain(stderr, 160)
            )
        } else {
            format!(
                "{runtime} failed {place} (exit {code}), so the container could not be {what}: {}",
                plain(stderr, 240)
            )
        }
    }

    fn provision_local(
        &self,
        cfg: &CloudConfig,
        req: &ProvisionRequest,
        runtime: &str,
        container_name: &str,
        argv: &[String],
    ) -> Result<ProvisionOutcome, String> {
        let ws = self.workspace_dir(container_name);
        std::fs::create_dir_all(&ws)
            .map_err(|e| format!("Could not create OCI workspace {}: {e}", ws.display()))?;
        let (status, stdout, stderr) =
            Self::run_local_capture(argv, Duration::from_secs(QUICK_TIMEOUT_S))?;
        if status != 0 {
            // Nothing is removed here: a failed `run` (a name already in use,
            // for one) may name a container this call did not start.
            return Err(Self::runtime_failure(
                runtime, "here", "started", status, &stderr,
            ));
        }
        // The runner is pinned to the container this call started, by its ID,
        // the way an SSH runner is pinned to its host key: a container later
        // started under the same name is never adopted.
        let pinned = Self::parse_container_id(&stdout).and_then(|container_id| {
            let registration = Registration {
                alias: req.alias.clone(),
                user: cfg.user().to_string(),
                host: "127.0.0.1".to_string(),
                port: None,
                identity_file: String::new(),
                host_public_key: String::new(),
                transport: RunnerTransport::OciExec {
                    runtime: runtime.to_string(),
                    container: container_id,
                    user: Some(DEFAULT_OCI_USER.to_string()),
                    workdir: Some(DEFAULT_OCI_HOME.to_string()),
                },
            };
            registration.validate()?;
            Ok(registration)
        });
        let registration = match pinned {
            Ok(registration) => registration,
            Err(why) => {
                // This call started the container, so it removes it.
                let cleanup = Self::rm_argv(runtime, container_name).and_then(|rm| {
                    Self::run_local_capture(&rm, Duration::from_secs(QUICK_TIMEOUT_S))
                });
                return Err(Self::with_cleanup(why, container_name, cleanup));
            }
        };
        let RunnerTransport::OciExec { container, .. } = &registration.transport else {
            return Err("The local container registration lost its transport.".to_string());
        };
        Ok(ProvisionOutcome {
            resource_id: format!(
                "oci-local/{}/{}/{runtime}/{container}",
                cfg.region, req.alias
            ),
            registration,
            hourly_cost_cents: req.estimated_hourly_cents,
        })
    }

    /// `why`, and what removing the container this call started said.
    fn with_cleanup(
        why: String,
        container_name: &str,
        cleanup: Result<(i32, String, String), String>,
    ) -> String {
        match cleanup {
            Ok((0, _, _)) => why,
            Ok((code, _, stderr)) => format!(
                "{why} Removing container {container_name} also failed (exit {code}): {}",
                plain(&stderr, 160)
            ),
            Err(rm_err) => {
                format!("{why} Removing container {container_name} also failed: {rm_err}")
            }
        }
    }

    fn provision_remote(
        &self,
        cfg: &CloudConfig,
        req: &ProvisionRequest,
        runtime: &str,
        container_name: &str,
        argv: &[String],
    ) -> Result<ProvisionOutcome, String> {
        let host = Self::remote_host(cfg, &req.alias)?;
        let env = self.pin_remote_host(&host)?;
        let fail = |why: String| {
            self.remove_remote_pins(&req.alias);
            Err(why)
        };
        let (status, stdout, stderr) =
            match Self::run_on_host(&env, &req.alias, argv, Duration::from_secs(QUICK_TIMEOUT_S)) {
                Ok(result) => result,
                Err(why) => return fail(why),
            };
        if status != 0 {
            // As locally: a failed `run` may name a container this call did
            // not start, so nothing is removed.
            return fail(Self::runtime_failure(
                runtime,
                &format!("on {}", plain(&host.host, 80)),
                "started",
                status,
                &stderr,
            ));
        }
        let pinned = Self::parse_container_id(&stdout).and_then(|container_id| {
            let registration = Registration {
                transport: RunnerTransport::OciRemoteExec {
                    runtime: runtime.to_string(),
                    container: container_id,
                    user: Some(DEFAULT_OCI_USER.to_string()),
                    workdir: Some(DEFAULT_OCI_HOME.to_string()),
                },
                ..host.clone()
            };
            registration.validate()?;
            Ok(registration)
        });
        match pinned {
            Ok(registration) => {
                let RunnerTransport::OciRemoteExec { container, .. } = &registration.transport
                else {
                    return fail(
                        "The remote container registration lost its transport.".to_string(),
                    );
                };
                // The pins stay: teardown reaches the host through them.
                Ok(ProvisionOutcome {
                    resource_id: format!(
                        "oci-remote/{}/{}/{runtime}/{container}",
                        cfg.region, req.alias
                    ),
                    registration,
                    hourly_cost_cents: req.estimated_hourly_cents,
                })
            }
            Err(why) => {
                // This call started the container, so it removes it, by the
                // name it gave it, through the same pinned host.
                let cleanup = Self::rm_argv(runtime, container_name).and_then(|rm| {
                    Self::run_on_host(&env, &req.alias, &rm, Duration::from_secs(QUICK_TIMEOUT_S))
                });
                fail(Self::with_cleanup(why, container_name, cleanup))
            }
        }
    }
}

impl Provisioner for OciProvisioner {
    fn kind(&self) -> &'static str {
        if self.remote {
            PROVIDER_OCI_REMOTE
        } else {
            PROVIDER_OCI_LOCAL
        }
    }

    fn hourly_cents(&self, req: &ProvisionRequest) -> Result<u64, String> {
        Ok(req.estimated_hourly_cents)
    }

    fn provision(&self, req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        let cfg = self.config()?;
        validate_alias(&req.alias).map_err(|e| e.message)?;
        if cfg.region.is_empty()
            || cfg
                .region
                .chars()
                .any(|c| c == '/' || c.is_control() || c.is_whitespace())
        {
            return Err(
                "The region in cloud-vms.json cannot be part of a resource id.".to_string(),
            );
        }
        let runtime = Self::oci_runtime(&cfg)?;
        let container_name = format!("waylode-{}", req.alias);
        let argv = self.run_argv(&cfg, &container_name)?;
        if self.remote {
            self.provision_remote(&cfg, req, runtime, &container_name, &argv)
        } else {
            self.provision_local(&cfg, req, runtime, &container_name, &argv)
        }
    }

    fn teardown(&self, resource_id: &str) -> Teardown {
        let resource = match self.parse_resource_id(resource_id) {
            Ok(resource) => resource,
            Err(msg) => return Teardown::Failed(msg),
        };
        let timeout = Duration::from_secs(QUICK_TIMEOUT_S);
        let (alias, runtime, container) = match resource {
            OciResource::Pinned {
                alias,
                runtime,
                container_id,
            } => (alias, runtime.to_string(), container_id.to_string()),
            OciResource::Named { alias } if !self.remote => {
                // A local record from before IDs were pinned: removed by name,
                // as it was then, with the runtime configured now.
                let runtime = match self
                    .config()
                    .and_then(|cfg| Self::oci_runtime(&cfg).map(str::to_string))
                {
                    Ok(runtime) => runtime,
                    Err(why) => return Teardown::Failed(why),
                };
                (alias, runtime, format!("waylode-{alias}"))
            }
            OciResource::Named { alias } => {
                return Teardown::Failed(format!(
                    "'{}' does not record which container on the host to remove, so Waylode will not remove one by name. Remove container waylode-{alias} on its host yourself.",
                    plain(resource_id, 80)
                ));
            }
        };
        let argv = match Self::rm_argv(&runtime, &container) {
            Ok(argv) => argv,
            Err(why) => return Teardown::Failed(why),
        };
        let (result, place) = if self.remote {
            let env = match self.pinned_remote_env(alias) {
                Ok(env) => env,
                Err(why) => return Teardown::Failed(why),
            };
            (
                Self::run_on_host(&env, alias, &argv, timeout),
                "on its host",
            )
        } else {
            (Self::run_local_capture(&argv, timeout), "here")
        };
        let outcome = match result {
            Ok((0, _, _)) => Teardown::Destroyed,
            Ok((_, _, stderr)) if Self::is_missing_container(&stderr) => Teardown::AlreadyGone,
            Ok((code, _, stderr)) => Teardown::Failed(Self::runtime_failure(
                &runtime, place, "removed", code, &stderr,
            )),
            Err(why) => Teardown::Failed(why),
        };
        if self.remote && !matches!(outcome, Teardown::Failed(_)) {
            self.remove_remote_pins(alias);
        }
        outcome
    }
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
