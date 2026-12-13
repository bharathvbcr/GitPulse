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
    load_cloud_vms_config_in_dir, ProvisionOutcome, ProvisionRequest, Provisioner, Registration,
    Teardown,
};
use super::registry;
use super::service::plain;
use super::ssh::{is_recorded_path, validate_alias};
use super::types::{CloudPreflight, CloudPreflightCheck};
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
    /// Every field that reaches the helper is checked here, so a hand-edited
    /// file cannot smuggle one in.
    pub fn validate(&self) -> Result<(), String> {
        let bad = |what: &str| Err(format!("{CONFIG_FILE}: {what}"));
        if self.version != CONFIG_VERSION {
            return bad("its version is not the one this build reads");
        }
        if !self.provider.trim().eq_ignore_ascii_case("aws") {
            return bad("only provider 'aws' is supported");
        }
        if let Some(profile) = &self.profile {
            let ok = (1..=128).contains(&profile.len())
                && profile.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'.' | b'@' | b':' | b'+' | b'=' | b',' | b'-')
                });
            if !ok {
                return bad("the profile name has unexpected characters");
            }
        }
        if !valid_region(&self.region) {
            return bad("the region is not a region name such as us-east-1");
        }
        if let Some(identity_file) = &self.identity_file {
            if !identity_file.starts_with('/')
                || !is_recorded_path(identity_file)
                || identity_file.split('/').any(|part| part == "..")
            {
                return bad("the identity file must be an absolute path of plain characters");
            }
        }
        if let Some(helper_path) = &self.helper_path {
            validate_helper_path_syntax(helper_path)
                .map_err(|msg| format!("{CONFIG_FILE}: {msg}"))?;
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
            if let (Some(arch), Some(expected)) = (
                self.arch.as_deref(),
                inferred_arch_for_instance_type(trimmed),
            ) {
                if arch != expected {
                    return bad("instance_type does not match configured arch");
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

/// Validates the syntax of a user-supplied `helper_path` in `cloud-vms.json`:
/// must be an absolute path of safe characters without `..` traversal or shell
/// metacharacters.
pub(crate) fn validate_helper_path_syntax(raw: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.len() > 1024
        || !raw.starts_with('/')
        || !is_recorded_path(raw)
        || raw.split('/').any(|part| part == "..")
    {
        return Err(
            "Cloud helper path must be an absolute path without shell metacharacters or '..'."
                .to_string(),
        );
    }
    Ok(())
}

/// Validates a user-supplied `helper_path` as an absolute, non-symlink regular
/// executable file without shell metacharacters.
pub(crate) fn validate_helper_executable(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    validate_helper_path_syntax(trimmed)?;
    let path = PathBuf::from(trimmed);
    let meta = std::fs::symlink_metadata(&path).map_err(|e| {
        format!(
            "Cloud helper path '{}' could not be accessed ({}).",
            plain(trimmed, 120),
            e.kind()
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err("Cloud helper path must not be a symlink.".to_string());
    }
    if !meta.file_type().is_file() {
        return Err("Cloud helper path must be a regular executable file.".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err("Cloud helper path must be executable (chmod +x).".to_string());
        }
    }
    Ok(path)
}

/// The helper binary: the file `WAYLODE_CLOUD_PATH` / `GITPULSE_CLOUD_PATH`
/// names when set (an explicit pointer at something that is not an executable
/// file finds nothing, it does not fall back), else the one beside the running
/// executable, else a validated `helper_path` configured in `cloud-vms.json`.
pub(crate) fn resolve_helper_with_config(
    env: Option<OsString>,
    exe: Option<&Path>,
    configured_helper_path: Option<&str>,
) -> Option<PathBuf> {
    if let Some(explicit) = env.filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(explicit);
        return is_executable_file(&candidate).then_some(candidate);
    }
    if let Some(beside) = exe.and_then(Path::parent).map(|dir| dir.join(HELPER_NAME)) {
        if is_executable_file(&beside) {
            return Some(beside);
        }
    }
    configured_helper_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|path| validate_helper_executable(path).ok())
}

/// [`resolve_helper_with_config`] without a configured `helper_path` fallback.
#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code))] // called by Unix-only tests
pub(crate) fn resolve_helper(env: Option<OsString>, exe: Option<&Path>) -> Option<PathBuf> {
    resolve_helper_with_config(env, exe, None)
}

/// [`resolve_helper_with_config`] for this process.
pub(crate) fn resolve_helper_here(configured_helper_path: Option<&str>) -> Option<PathBuf> {
    resolve_helper_with_config(
        crate::env_compat::var_os_compat(HELPER_ENV, LEGACY_HELPER_ENV),
        std::env::current_exe().ok().as_deref(),
        configured_helper_path,
    )
}

/// Evaluates the three Cloud VM preflight checks (helper executable,
/// `cloud-vms.json` config, and SSH `identity_file` + `.pub` key).
pub(crate) fn evaluate_preflight_with(
    config_dir: Option<&Path>,
    cap_set: bool,
    env: Option<OsString>,
    exe: Option<&Path>,
) -> CloudPreflight {
    let loaded = match config_dir {
        Some(dir) => load_cloud_vms_config_in_dir(dir),
        None => Err("Could not resolve configuration directory for cloud-vms.json.".to_string()),
    };
    let cfg = loaded.as_ref().ok().and_then(|opt| opt.as_ref());
    let configured_helper = cfg.and_then(|c| c.helper_path.as_deref());
    let env_non_empty = env.as_ref().filter(|v| !v.is_empty()).cloned();
    let resolved_helper = resolve_helper_with_config(env, exe, configured_helper);

    let helper_check = if let Some(ref path) = resolved_helper {
        CloudPreflightCheck {
            id: "helper".to_string(),
            label: "External helper".to_string(),
            passed: true,
            detail: format!("Found executable at {}", path.display()),
            hint: None,
        }
    } else if let Some(explicit) = env_non_empty {
        CloudPreflightCheck {
            id: "helper".to_string(),
            label: "External helper".to_string(),
            passed: false,
            detail: format!(
                "{HELPER_ENV}/{LEGACY_HELPER_ENV} points to '{}', which is not an executable file.",
                plain(&explicit.to_string_lossy(), 120)
            ),
            hint: Some(format!(
                "Update {HELPER_ENV} to an executable {HELPER_NAME} binary or unset it to use helper_path in cloud-vms.json."
            )),
        }
    } else if let Some(raw_helper) = configured_helper.map(str::trim).filter(|s| !s.is_empty()) {
        let reason = validate_helper_executable(raw_helper)
            .err()
            .unwrap_or_else(|| "Configured helper_path is not executable.".to_string());
        CloudPreflightCheck {
            id: "helper".to_string(),
            label: "External helper".to_string(),
            passed: false,
            detail: reason,
            hint: Some(format!(
                "Point helper_path in Configure Cloud VMs to a non-symlink executable {HELPER_NAME} binary, or set {HELPER_ENV}."
            )),
        }
    } else {
        CloudPreflightCheck {
            id: "helper".to_string(),
            label: "External helper".to_string(),
            passed: false,
            detail: format!("{HELPER_NAME} helper binary not found."),
            hint: Some(format!(
                "Open Configure Cloud VMs and set the {HELPER_NAME} executable path, or set {HELPER_ENV}."
            )),
        }
    };

    let config_check = match &loaded {
        Ok(Some(c)) => {
            let has_budget = c.monthly_budget_cap_cents > 0 || cap_set;
            if !has_budget {
                CloudPreflightCheck {
                    id: "config".to_string(),
                    label: "AWS config".to_string(),
                    passed: false,
                    detail: format!("{CONFIG_FILE} is missing a positive monthly budget cap."),
                    hint: Some(
                        "Open Configure Cloud VMs and set a monthly budget cap above $0.00."
                            .to_string(),
                    ),
                }
            } else {
                let profile = c.profile.as_deref().unwrap_or("default");
                CloudPreflightCheck {
                    id: "config".to_string(),
                    label: "AWS config".to_string(),
                    passed: true,
                    detail: format!("{} · {} · profile \"{profile}\"", c.provider, c.region),
                    hint: None,
                }
            }
        }
        Ok(None) => CloudPreflightCheck {
            id: "config".to_string(),
            label: "AWS config".to_string(),
            passed: false,
            detail: format!("{CONFIG_FILE} is not configured yet."),
            hint: Some(
                "Open Configure Cloud VMs to enter your AWS CLI profile, region, and monthly cap."
                    .to_string(),
            ),
        },
        Err(msg) => CloudPreflightCheck {
            id: "config".to_string(),
            label: "AWS config".to_string(),
            passed: false,
            detail: msg.clone(),
            hint: Some(format!(
                "Fix or re-save {CONFIG_FILE} in Configure Cloud VMs."
            )),
        },
    };

    let identity_check = match cfg
        .and_then(|c| c.identity_file.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => CloudPreflightCheck {
            id: "identity_key".to_string(),
            label: "SSH identity key".to_string(),
            passed: false,
            detail: format!("No SSH identity_file is set in {CONFIG_FILE}."),
            hint: Some(
                "Enter an absolute SSH private key path (e.g. /Users/you/.ssh/id_ed25519) with a readable .pub file in Configure Cloud VMs."
                    .to_string(),
            ),
        },
        Some(identity_file) => {
            if !Path::new(identity_file).is_file() {
                CloudPreflightCheck {
                    id: "identity_key".to_string(),
                    label: "SSH identity key".to_string(),
                    passed: false,
                    detail: format!("SSH identity_file '{identity_file}' does not exist."),
                    hint: Some(
                        "Verify the private key path exists and has a matching .pub public key."
                            .to_string(),
                    ),
                }
            } else {
                match read_public_key(identity_file) {
                    Ok(_) => CloudPreflightCheck {
                        id: "identity_key".to_string(),
                        label: "SSH identity key".to_string(),
                        passed: true,
                        detail: format!("{identity_file} (.pub readable)"),
                        hint: None,
                    },
                    Err(msg) => CloudPreflightCheck {
                        id: "identity_key".to_string(),
                        label: "SSH identity key".to_string(),
                        passed: false,
                        detail: msg,
                        hint: Some(
                            "Ensure a readable .pub public key sits beside your SSH identity_file."
                                .to_string(),
                        ),
                    },
                }
            }
        }
    };

    let checks = vec![helper_check, config_check, identity_check];
    let ready = checks.iter().all(|c| c.passed);
    CloudPreflight {
        ready,
        helper_path: resolved_helper.map(|p| p.display().to_string()),
        checks,
    }
}

/// [`evaluate_preflight_with`] for this process.
pub(crate) fn evaluate_preflight(config_dir: Option<&Path>, cap_set: bool) -> CloudPreflight {
    evaluate_preflight_with(
        config_dir,
        cap_set,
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

/// The provisioner to use right now, or `None` when the adapter cannot be used:
/// no helper binary, no state directory, or no valid `cloud-vms.json`. Called on
/// every provision and teardown, so configuring the adapter after launch takes
/// effect without a restart.
pub(crate) fn configured(
    state_path: Option<&Path>,
    helper: Option<PathBuf>,
) -> Option<Arc<dyn Provisioner>> {
    let helper = helper?;
    let state_path = state_path?.to_path_buf();
    load_config(&config_path(&state_path)).ok()?;
    Some(Arc::new(CloudProvisioner::new(helper, state_path)))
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

pub(crate) fn read_public_key(identity_file: &str) -> Result<String, String> {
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
                    .map_or(0, |b| b.current_spend_cents),
                hard_stop: Some(true),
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
            "current_spend_cents": budget.current_spend_cents,
        });
        if let Some(max_lifetime_s) = cfg.max_lifetime_s {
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
                identity_file: identity_file.to_string(),
                host_public_key: key,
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

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
