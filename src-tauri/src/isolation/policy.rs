// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Core isolation policy types, monotonic tier enforcement, and enterprise floor evaluation.
//!
//! Aligns 1:1 with DevCouncil's canonical `protocols/isolation/v1.schema.json` contract so
//! Go (`manvi`, `dcverify`) and Rust (`waylode`) agree on every wire field and enum spelling.

use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static POLICY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Coarse runtime isolation posture selected for a terminal or agent lane.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum IsolationPosture {
    /// Host-native execution with existing Waylode command/hook gates only.
    #[default]
    Native,
    /// Process-level OS or provider-native containment on the host.
    Contained,
    /// Ephemeral OCI container, Apple microVM, or hardened remote SSH container.
    Container,
}

impl IsolationPosture {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Contained => "contained",
            Self::Container => "container",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Native => 0,
            Self::Contained => 1,
            Self::Container => 2,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" => Some(Self::Native),
            "contained" => Some(Self::Contained),
            "container" => Some(Self::Container),
            _ => None,
        }
    }
}

/// Which component enforces the sandbox for a launched session.
///
/// Enforces provider-first containment: provider-owned variants MUST NEVER be
/// wrapped in an outer Waylode Seatbelt or Bubblewrap sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SandboxOwner {
    #[default]
    None,
    ProviderCodex,
    ProviderClaude,
    ProviderAgy,
    WaylodeSeatbelt,
    WaylodeBwrap,
    OciContainer,
    AppleMicrovm,
    RemoteContainer,
}

impl SandboxOwner {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ProviderCodex => "provider_codex",
            Self::ProviderClaude => "provider_claude",
            Self::ProviderAgy => "provider_agy",
            Self::WaylodeSeatbelt => "waylode_seatbelt",
            Self::WaylodeBwrap => "waylode_bwrap",
            Self::OciContainer => "oci_container",
            Self::AppleMicrovm => "apple_microvm",
            Self::RemoteContainer => "remote_container",
        }
    }

    pub const fn is_provider_owned(self) -> bool {
        matches!(
            self,
            Self::ProviderCodex | Self::ProviderClaude | Self::ProviderAgy
        )
    }

    pub const fn is_waylode_os_sandbox(self) -> bool {
        matches!(self, Self::WaylodeSeatbelt | Self::WaylodeBwrap)
    }

    pub const fn is_container(self) -> bool {
        matches!(
            self,
            Self::OciContainer | Self::AppleMicrovm | Self::RemoteContainer
        )
    }

    /// The variables this provider signs in with, which it always keeps.
    const fn sign_in_env_vars(self) -> &'static [&'static str] {
        match self {
            Self::ProviderClaude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ],
            Self::ProviderCodex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            Self::ProviderAgy => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            _ => &[],
        }
    }
}

/// Container runtime preference for [`IsolationPosture::Container`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContainerRuntimeKind {
    #[default]
    Auto,
    Docker,
    Podman,
    Kiri,
    Orbstack,
    Colima,
    Rancher,
    AppleContainer,
    RemoteSsh,
}

impl ContainerRuntimeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Kiri => "kiri",
            Self::Orbstack => "orbstack",
            Self::Colima => "colima",
            Self::Rancher => "rancher",
            Self::AppleContainer => "apple_container",
            Self::RemoteSsh => "remote_ssh",
        }
    }

    pub const fn cli_binary(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Docker | Self::Orbstack | Self::Colima | Self::Rancher => Some("docker"),
            Self::Podman => Some("podman"),
            Self::Kiri => Some("kiri"),
            Self::AppleContainer => Some("container"),
            Self::RemoteSsh => Some("ssh"),
        }
    }
}

/// Outbound network egress posture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EgressMode {
    #[default]
    Open,
    Allowlist,
    DenyAll,
}

impl EgressMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Allowlist => "allowlist",
            Self::DenyAll => "deny_all",
        }
    }
}

/// Host-proxy credential injection rule bound to exact allowed origins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialBinding {
    /// Environment variable name stripped from child env (e.g. `ANTHROPIC_API_KEY`).
    pub env_var: String,
    /// Exact allowed origins (`https://api.anthropic.com`) that may receive this credential.
    pub allowed_origins: Vec<String>,
    /// HTTP header to inject (`x-api-key`, `authorization`).
    pub header_name: String,
    /// Optional prefix prepended to the secret value (e.g. `Bearer `).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_prefix: Option<String>,
}

/// Outbound network policy enforced by Claude's sandbox or Waylode's egress proxy.
///
/// Matches `#/$defs/egressPolicy` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressPolicy {
    #[serde(default)]
    pub mode: EgressMode,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default = "default_true")]
    pub deny_raw_ips: bool,
    #[serde(default)]
    pub inject_credential_origins: Vec<String>,
    /// Local host-only credential bindings (omitted on the wire when empty so `v1.schema.json`
    /// `additionalProperties: false` holds for standard policy documents).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_bindings: Vec<CredentialBinding>,
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            mode: EgressMode::Open,
            allowed_domains: Vec::new(),
            deny_raw_ips: true,
            inject_credential_origins: Vec::new(),
            credential_bindings: Vec::new(),
        }
    }
}

impl EgressPolicy {
    /// Sensible default allowlist for Contained / Container agent sessions.
    pub fn default_agent_allowlist() -> Self {
        Self {
            mode: EgressMode::Allowlist,
            allowed_domains: vec![
                "api.anthropic.com".into(),
                "api.openai.com".into(),
                "api.x.ai".into(),
                "generativelanguage.googleapis.com".into(),
                "github.com".into(),
                "api.github.com".into(),
                "registry.npmjs.org".into(),
                "crates.io".into(),
                "static.crates.io".into(),
                "proxy.golang.org".into(),
                "pypi.org".into(),
            ],
            deny_raw_ips: true,
            inject_credential_origins: vec![
                "https://api.anthropic.com".into(),
                "https://api.openai.com".into(),
                "https://api.x.ai".into(),
            ],
            credential_bindings: Vec::new(),
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn is_false(v: &bool) -> bool {
    !*v
}

pub const DEFAULT_MEMORY_MIB: u64 = 4096;
pub const DEFAULT_CPUS: u32 = 4;
pub const DEFAULT_PIDS_LIMIT: u32 = 512;

const fn default_memory_mib() -> u64 {
    DEFAULT_MEMORY_MIB
}

const fn default_cpus() -> u32 {
    DEFAULT_CPUS
}

const fn default_pids_limit() -> u32 {
    DEFAULT_PIDS_LIMIT
}

/// Cgroup v2 / microVM resource limits applied to container lanes.
///
/// Matches `#/$defs/resourceLimits` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    #[serde(default = "default_memory_mib")]
    pub memory_mib: u64,
    #[serde(default = "default_cpus")]
    pub cpus: u32,
    #[serde(default = "default_pids_limit")]
    pub pids_limit: u32,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_mib: DEFAULT_MEMORY_MIB,
            cpus: DEFAULT_CPUS,
            pids_limit: DEFAULT_PIDS_LIMIT,
        }
    }
}

impl ResourceLimits {
    /// Clamps limits to safe non-zero floors so malformed config cannot create a 0-RAM container.
    pub fn sanitized(&self) -> Self {
        Self {
            memory_mib: self.memory_mib.clamp(256, 256 * 1024),
            cpus: self.cpus.clamp(1, 128),
            pids_limit: self.pids_limit.clamp(32, 32_768),
        }
    }
}

/// Recommends container lane resource limits given available host memory and active lanes.
pub fn recommend_container_limits(
    available_ram_mib: u64,
    active_container_lanes: usize,
    requested: &ResourceLimits,
) -> ResourceLimits {
    let base = requested.sanitized();
    let lanes = (active_container_lanes.max(1)) as u64;
    let budget_per_lane = (available_ram_mib.saturating_mul(3) / 4 / lanes).max(512);
    ResourceLimits {
        memory_mib: base.memory_mib.min(budget_per_lane).max(256),
        cpus: base.cpus,
        pids_limit: base.pids_limit,
    }
}

/// Host Git signing format pinned in Waylode's isolation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SigningFormat {
    #[serde(rename = "ssh")]
    Ssh,
    #[serde(rename = "openpgp", alias = "open_pgp", alias = "gpg")]
    OpenPgp,
}

impl SigningFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::OpenPgp => "openpgp",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" => Some(Self::Ssh),
            "openpgp" | "open_pgp" | "gpg" => Some(Self::OpenPgp),
            _ => None,
        }
    }
}

/// Host-pinned Git signing profile stored in Waylode's host isolation policy.
///
/// The host's signing program and key are taken from here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSigningProfile {
    pub format: SigningFormat,
    /// SSH key file path (for `ssh`) or GPG key ID (for `openpgp`).
    #[serde(default)]
    pub signing_key: String,
    /// The signing program's real path (e.g. `/usr/bin/ssh-keygen`, or a
    /// `gpg` in Homebrew's `Cellar`). Without it nothing is signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// SHA-256 of the program as the person confirmed it, in hex. Set by
    /// [`crate::isolation::signing_profile::pin_profile`]; a profile without
    /// it signs nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_sha256: Option<String>,
}

/// User- or workspace-configured isolation policy.
///
/// Matches `#/$defs/isolationPolicy` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IsolationPolicy {
    #[serde(default)]
    pub posture: IsolationPosture,
    #[serde(default)]
    pub runtime: ContainerRuntimeKind,
    #[serde(default)]
    pub egress: EgressPolicy,
    #[serde(default)]
    pub limits: ResourceLimits,
    #[serde(default, alias = "extra_deny_read")]
    pub deny_read: Vec<String>,
    #[serde(default, alias = "extra_deny_write")]
    pub deny_write: Vec<String>,
    #[serde(default, alias = "extra_allow_write")]
    pub writable_roots: Vec<String>,
    #[serde(default)]
    pub allow_devcontainer: bool,
    #[serde(default, alias = "allow_break_glass_devcontainer")]
    pub break_glass_devcontainer: bool,
    /// Opt-in host-mediated Git signing broker for sandboxed/container lanes.
    /// Defaults to `false` (fail-closed: no signing broker, no extra sandbox socket rules).
    #[serde(default, skip_serializing_if = "is_false")]
    pub scoped_git_signing: bool,
    /// Host-pinned Git signing profile used when `scoped_git_signing` is enabled.
    /// Omitted on the wire when `None` so default policy documents retain strict
    /// `v1.schema.json` parity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_signing_profile: Option<HostSigningProfile>,
    /// Opt-in: hide the repository's `.env` files from Contained sessions.
    /// Omitted on the wire while off, as the next two are, for the same parity.
    #[serde(default, skip_serializing_if = "is_false")]
    pub protect_repo_env: bool,
    /// Shared Git directories of the repositories `protect_repo_env` leaves alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_env_readable: Vec<String>,
    /// Opt-in: a Contained Claude, Codex or Antigravity does not inherit
    /// credential variables other than its own sign-in ones.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scrub_agent_credentials: bool,
}

/// Effective isolation state resolved for a running or planned session.
///
/// Matches `#/$defs/effectiveIsolation` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveIsolation {
    pub owner: SandboxOwner,
    pub posture: IsolationPosture,
    #[serde(default)]
    pub runtime: ContainerRuntimeKind,
    pub egress_mode: EgressMode,
    #[serde(default)]
    pub limits: ResourceLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

/// Wire specification carried inside `terminal::SpawnRequest` (and `host::proto`).
///
/// Backward-compatible via `#[serde(default)]` on `SpawnRequest::isolation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationSpawnSpec {
    pub posture: IsolationPosture,
    pub owner: SandboxOwner,
    #[serde(default)]
    pub runtime: ContainerRuntimeKind,
    #[serde(default)]
    pub egress: EgressPolicy,
    #[serde(default)]
    pub limits: ResourceLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_common_dir: Option<String>,
    #[serde(default)]
    pub deny_read: Vec<String>,
    #[serde(default)]
    pub deny_write: Vec<String>,
    #[serde(default)]
    pub allow_write: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_settings_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devcontainer_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_proxy_addr: Option<String>,
    /// Host path to the per-session `0700`-protected Unix domain socket bound by
    /// the host egress proxy and bind-mounted into Linux `bwrap --unshare-net`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_proxy_bridge_socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    /// True only after Linux `slirp4netns` isolation has been configured and verified
    /// for a `WaylodeBwrap` allowlist session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slirp4netns_verified: bool,
    /// Opt-in flag enabling the per-lane host Git signing broker.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scoped_git_signing: bool,
    /// Validated per-lane signing broker endpoint (`unix:///...` or `tcp://127.0.0.1:<port>`)
    /// populated by the host spawn path when `scoped_git_signing` is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_broker_endpoint: Option<String>,
    /// `IsolationPolicy::scrub_agent_credentials`, for a provider's own sandbox.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scrub_agent_credentials: bool,
}

/// Why an `Allowlist` session's egress is not restricted to its allowed
/// domains: the proxy filters only programs that choose to use it, so the
/// allowlist holds only where something blocks every other connection.
const EGRESS_OPEN_CONTAINER: &str = "Network allowlist not enforced: the container's oci default bridge network lets a program connect directly, around the egress proxy.";
const EGRESS_OPEN_BWRAP: &str = "Network allowlist not enforced: the Linux sandbox requires either an egress proxy bridge socket or configured and verified slirp4netns isolation so a program cannot connect directly around the egress proxy.";
const EGRESS_OPEN_BWRAP_NO_PROXY_PORT: &str = "Network allowlist not enforced: the Linux sandbox has no egress proxy port to confine connections to.";
const EGRESS_OPEN_NO_PROXY_PORT: &str = "Network allowlist not enforced: the macOS sandbox has no egress proxy port to confine connections to.";
const EGRESS_OPEN_UNCONFINED: &str = "Network allowlist not enforced: nothing in this session blocks connections that go around the egress proxy.";

/// Returns the validated absolute path for a Linux `bwrap` egress proxy bridge
/// socket, or `None` when empty, relative, or containing a NUL byte.
pub fn valid_bridge_socket_path(socket_path: &str) -> Option<&Path> {
    let trimmed = socket_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let path = Path::new(trimmed);
    path.is_absolute().then_some(path)
}

/// The port of an egress proxy address (`127.0.0.1:4555`, `http://host:4555/`),
/// or `None` when it names none. One owner: the Seatbelt profile confines
/// connections to this port, and [`IsolationSpawnSpec::effective`] reports an
/// enforced allowlist only when it exists.
pub fn proxy_port(proxy_addr: &str) -> Option<u16> {
    proxy_addr
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
}

impl IsolationSpawnSpec {
    /// Whether credential variables are kept from this session because the
    /// person turned that on: the provider's own sandbox runs it. A session in
    /// Waylode's own sandbox is scrubbed whatever this says.
    pub(crate) fn withholds_credentials(&self) -> bool {
        self.scrub_agent_credentials
            && self.posture == IsolationPosture::Contained
            && self.owner.is_provider_owned()
    }

    /// Whether this session must not inherit the variable `name`: it is kept
    /// from credentials, and `name` holds one the provider does not sign in with.
    pub(crate) fn withholds_env(&self, name: &str) -> bool {
        self.withholds_credentials()
            && crate::engine::process::is_credential_env_name(name)
            && !self
                .owner
                .sign_in_env_vars()
                .iter()
                .any(|kept| kept.eq_ignore_ascii_case(name))
    }

    /// Whether the spawn path starts its own egress proxy for this session: it
    /// was handed none, and the session either filters egress by domain or
    /// injects credentials. Both sandbox branches of the spawn ask here.
    pub fn starts_egress_proxy(&self) -> bool {
        self.egress_proxy_addr.is_none()
            && self.egress_proxy_bridge_socket.is_none()
            && (self.egress.mode == EgressMode::Allowlist
                || !self.egress.credential_bindings.is_empty())
    }

    /// Why this session's `Allowlist` is not enforced, or `None` when it is.
    /// Mirrors the spawn path's branch order: a Waylode OS sandbox first, then
    /// any `Container` posture, then the provider's own sandbox.
    fn allowlist_unenforced(&self) -> Option<&'static str> {
        match self.owner {
            SandboxOwner::WaylodeSeatbelt => self
                .egress_proxy_addr
                .as_deref()
                .and_then(proxy_port)
                .is_none()
                .then_some(EGRESS_OPEN_NO_PROXY_PORT),
            SandboxOwner::WaylodeBwrap => {
                if self
                    .egress_proxy_bridge_socket
                    .as_deref()
                    .and_then(valid_bridge_socket_path)
                    .is_some()
                {
                    None
                } else if self.slirp4netns_verified {
                    self.egress_proxy_addr
                        .as_deref()
                        .and_then(proxy_port)
                        .is_none()
                        .then_some(EGRESS_OPEN_BWRAP_NO_PROXY_PORT)
                } else {
                    Some(EGRESS_OPEN_BWRAP)
                }
            }
            _ if self.posture == IsolationPosture::Container => Some(EGRESS_OPEN_CONTAINER),
            SandboxOwner::ProviderClaude => None,
            _ => Some(EGRESS_OPEN_UNCONFINED),
        }
    }

    /// The isolation this session actually runs under, judged from the spec
    /// as launched (with the proxy the spawn started, if any).
    ///
    /// An `Allowlist` is reported only where connections that ignore the proxy
    /// are blocked: Seatbelt confined to the proxy port, or Claude Code's own
    /// `sandbox.network.allowedDomains`. Everywhere else it is reported as
    /// `Open`, with the reason, after any reason the spec already carries.
    pub fn effective(&self) -> EffectiveIsolation {
        let mut egress_mode = self.egress.mode;
        let mut degraded_reason = self.degraded_reason.clone();
        if egress_mode == EgressMode::Allowlist {
            if let Some(reason) = self.allowlist_unenforced() {
                egress_mode = EgressMode::Open;
                degraded_reason = Some(match degraded_reason {
                    Some(prior) if !prior.trim().is_empty() => format!("{prior} {reason}"),
                    _ => reason.to_owned(),
                });
            }
        }
        EffectiveIsolation {
            owner: self.owner,
            posture: self.posture,
            runtime: self.runtime,
            egress_mode,
            limits: self.limits.sanitized(),
            degraded_reason,
        }
    }
}

/// Organization-mandated minimum isolation posture bundle.
///
/// Matches `#/$defs/enterprisePostureFloor` in `protocols/isolation/v1.schema.json`.
/// Local/free users have NO bundle (`Option<EnterprisePostureFloor>::None`) and
/// require zero sign-in or entitlement to choose Native, Contained, or Container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EnterprisePostureFloor {
    pub min_posture: IsolationPosture,
    #[serde(default)]
    pub mandatory_deny_read: Vec<String>,
    #[serde(default)]
    pub allowed_domains_cap: Vec<String>,
    #[serde(default)]
    pub allow_break_glass_devcontainer: bool,
}

/// Audit record describing one policy adjustment applied by [`enforce_posture_floor`].
///
/// Matches `#/$defs/floorViolation` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloorViolation {
    pub field: String,
    pub rule: String,
    pub message: String,
}

/// Monotonic containment check for child spawns and `WAYLODE_SESSION_TOKEN` callers.
///
/// A parent session in a stronger containment tier can NEVER spawn a weaker-tier
/// child (`Container` cannot spawn `Contained` or `Native`; `Contained` cannot
/// spawn `Native`).
pub const fn can_spawn_child(parent: IsolationPosture, child: IsolationPosture) -> bool {
    child.rank() >= parent.rank()
}

/// Returns whether a session at `posture` may invoke host-mutating operations
/// (e.g., host worktree mutations outside the sandbox).
pub const fn can_execute_host_mutation(posture: IsolationPosture) -> bool {
    matches!(posture, IsolationPosture::Native)
}

fn domain_within_cap(domain: &str, cap_list: &[String]) -> bool {
    let norm = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if norm.is_empty() {
        return false;
    }
    cap_list.iter().any(|cap| {
        let cap_norm = cap.trim().trim_end_matches('.').to_ascii_lowercase();
        if cap_norm.is_empty() {
            return false;
        }
        if let Some(suffix) = cap_norm.strip_prefix("*.") {
            norm == suffix || norm.ends_with(&format!(".{suffix}"))
        } else {
            norm == cap_norm
        }
    })
}

/// What follows the home directory in a `~`, `~/x` or `~\x` spelling, or `None`
/// for any other path (`~user` included: another account's home is not looked up).
fn tilde_rest(raw: &str) -> Option<&str> {
    if raw == "~" {
        return Some("");
    }
    let rest = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))?;
    // Joining a rest that starts with a separator (`~//x`) would replace the home.
    Some(rest.trim_start_matches(std::path::is_separator))
}

/// The home directory `~` in a policy path stands for.
pub(crate) fn policy_home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|home| home.is_absolute())
}

/// `raw` as a sandbox reads it: trimmed, with a leading `~` replaced by `home`.
///
/// The one owner of what `~` means in a policy path, so the path checked against
/// the floor is the path the sandbox is given.
fn expand_home_path(raw: &str, home: Option<&Path>) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some(rest) = tilde_rest(trimmed) else {
        return Ok(trimmed.to_owned());
    };
    let home = home.ok_or_else(|| {
        format!("isolation path '{trimmed}' cannot be expanded: no home directory is set")
    })?;
    let path = if rest.is_empty() {
        home.to_path_buf()
    } else {
        home.join(rest)
    };
    path.into_os_string()
        .into_string()
        .map_err(|_| format!("isolation path '{trimmed}' does not expand to valid UTF-8"))
}

/// Expands `~` in every path list of `policy`. The OS sandbox opens the paths
/// as they are written, so an unexpanded entry protects or allows nothing.
pub(crate) fn expand_policy_paths(
    policy: &mut IsolationPolicy,
    home: Option<&Path>,
) -> Result<(), String> {
    for path in policy
        .deny_read
        .iter_mut()
        .chain(&mut policy.deny_write)
        .chain(&mut policy.writable_roots)
    {
        *path = expand_home_path(path, home)?;
    }
    Ok(())
}

fn has_parent_component(path: &Path) -> bool {
    path.components()
        .any(|part| part == std::path::Component::ParentDir)
}

/// Refuses a floor with a mandatory path no sandbox rule could be written for,
/// rather than running sessions as if it were protected.
pub(crate) fn check_mandatory_paths(
    floor: &EnterprisePostureFloor,
    home: Option<&Path>,
) -> Result<(), String> {
    for raw in &floor.mandatory_deny_read {
        let expanded = expand_home_path(raw, home)
            .map_err(|why| format!("enterprise floor mandatory_deny_read: {why}"))?;
        let path = Path::new(&expanded);
        if !path.is_absolute() {
            return Err(format!(
                "enterprise floor mandatory_deny_read path '{raw}' is not absolute"
            ));
        }
        if has_parent_component(path) {
            return Err(format!(
                "enterprise floor mandatory_deny_read path '{raw}' contains '..'"
            ));
        }
    }
    Ok(())
}

/// `raw` in the form two policy paths are compared in, or `None` when where it
/// leads cannot be told from its text (relative, `..`, or `~` with no home).
fn comparable_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let expanded = expand_home_path(raw, home).ok()?;
    let path = Path::new(&expanded);
    // `components` drops `.`, repeated separators and a trailing one.
    (path.has_root() && !has_parent_component(path)).then(|| path.components().collect())
}

/// Whether a writable root is inside, equal to or above a mandatory path. A
/// path that cannot be compared counts as a conflict.
fn path_conflicts_with_deny_read(
    writable: &str,
    mandatory_deny_read: &[String],
    home: Option<&Path>,
) -> bool {
    let Some(writable) = comparable_path(writable, home) else {
        return !mandatory_deny_read.is_empty();
    };
    mandatory_deny_read
        .iter()
        .any(|denied| match comparable_path(denied, home) {
            Some(denied) => writable.starts_with(&denied) || denied.starts_with(&writable),
            None => true,
        })
}

/// Enforces an organization [`EnterprisePostureFloor`] over a requested [`IsolationPolicy`].
///
/// Fails closed by upgrading/clamping any weaker field to the org floor and returning
/// structured [`FloorViolation`] records matching `protocols/isolation/v1.schema.json`.
pub fn enforce_posture_floor(
    requested: &IsolationPolicy,
    floor: &EnterprisePostureFloor,
) -> (IsolationPolicy, Vec<FloorViolation>) {
    let mut effective = requested.clone();
    let mut violations = Vec::new();

    if effective.posture.rank() < floor.min_posture.rank() {
        violations.push(FloorViolation {
            field: "posture".into(),
            rule: "enterprise.posture_below_floor".into(),
            message: format!(
                "requested posture '{}' is below enterprise minimum '{}'",
                effective.posture.as_str(),
                floor.min_posture.as_str()
            ),
        });
        effective.posture = floor.min_posture;
    }

    if !floor.mandatory_deny_read.is_empty() {
        let mut seen: BTreeSet<String> = effective.deny_read.iter().cloned().collect();
        let mut added = Vec::new();
        for path in &floor.mandatory_deny_read {
            if seen.insert(path.clone()) {
                effective.deny_read.push(path.clone());
                added.push(path.clone());
            }
        }
        if !added.is_empty() {
            violations.push(FloorViolation {
                field: "deny_read".into(),
                rule: "enterprise.mandatory_deny_read_added".into(),
                message: format!(
                    "enterprise floor enforced mandatory deny_read paths: {}",
                    added.join(", ")
                ),
            });
        }
        if !effective.writable_roots.is_empty() {
            let home = policy_home_dir();
            let mut kept_roots = Vec::new();
            for root in effective.writable_roots {
                if path_conflicts_with_deny_read(&root, &floor.mandatory_deny_read, home.as_deref())
                {
                    violations.push(FloorViolation {
                        field: "writable_roots".into(),
                        rule: "enterprise.writable_root_conflicts_mandatory_deny_read".into(),
                        message: format!(
                            "writable root '{root}' conflicts with enterprise mandatory_deny_read"
                        ),
                    });
                } else {
                    kept_roots.push(root);
                }
            }
            effective.writable_roots = kept_roots;
        }
    }

    if !floor.allowed_domains_cap.is_empty() {
        match effective.egress.mode {
            EgressMode::Open => {
                violations.push(FloorViolation {
                    field: "egress.mode".into(),
                    rule: "enterprise.egress_exceeds_cap".into(),
                    message: "requested open egress exceeds enterprise allowed_domains_cap".into(),
                });
                effective.egress.mode = EgressMode::Allowlist;
                effective.egress.allowed_domains = floor.allowed_domains_cap.clone();
            }
            EgressMode::Allowlist => {
                let mut filtered = Vec::new();
                for domain in &effective.egress.allowed_domains {
                    if domain_within_cap(domain, &floor.allowed_domains_cap) {
                        filtered.push(domain.clone());
                    } else {
                        violations.push(FloorViolation {
                            field: "egress.allowed_domains".into(),
                            rule: "enterprise.domain_not_in_cap".into(),
                            message: format!(
                                "requested egress domain '{domain}' is outside enterprise allowed_domains_cap"
                            ),
                        });
                    }
                }
                let had_requested = !effective.egress.allowed_domains.is_empty();
                effective.egress.allowed_domains = filtered;
                if had_requested && effective.egress.allowed_domains.is_empty() {
                    effective.egress.mode = EgressMode::DenyAll;
                }
            }
            EgressMode::DenyAll => {}
        }
    }

    if !floor.allow_break_glass_devcontainer && effective.break_glass_devcontainer {
        violations.push(FloorViolation {
            field: "break_glass_devcontainer".into(),
            rule: "enterprise.break_glass_devcontainer_forbidden".into(),
            message: "enterprise floor forbids break_glass_devcontainer overrides".into(),
        });
        effective.break_glass_devcontainer = false;
    }

    (effective, violations)
}

/// Signed offline Enterprise isolation floor bundle (verified against a pinned org key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnterpriseFloorBundle {
    pub org_id: String,
    pub floor: EnterprisePostureFloor,
    pub issued_at: i64,
    pub expires_at: i64,
    pub key_id: String,
    pub sig_ed25519_b64: String,
}

const ISOLATION_FLOOR_DOMAIN: &[u8] = b"waylode-enterprise-isolation-floor/v1\0";
const FLOOR_CLOCK_SKEW_SECS: i64 = 300;
const MAX_FLOOR_TTL_SECS: i64 = 365 * 24 * 3600;

impl SignedEnterpriseFloorBundle {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut hasher = Sha256::new();
        hasher.update(ISOLATION_FLOOR_DOMAIN);
        let floor_json = serde_json::to_string(&self.floor).unwrap_or_default();
        let canonical = format!(
            "org_id={}\nfloor={}\nissued_at={}\nexpires_at={}\nkey_id={}\n",
            self.org_id, floor_json, self.issued_at, self.expires_at, self.key_id
        );
        hasher.update(canonical.as_bytes());
        let mut out = Vec::with_capacity(ISOLATION_FLOOR_DOMAIN.len() + 32);
        out.extend_from_slice(ISOLATION_FLOOR_DOMAIN);
        out.extend_from_slice(&hasher.finalize());
        out
    }

    pub fn verify(&self, pinned_org_key: &VerifyingKey, now_secs: i64) -> Result<(), String> {
        if self.org_id.trim().is_empty() || self.org_id.len() > 128 {
            return Err("enterprise isolation bundle has invalid org_id".into());
        }
        if self.key_id.trim().is_empty() || self.key_id.len() > 128 {
            return Err("enterprise isolation bundle has invalid key_id".into());
        }
        if self.expires_at <= self.issued_at {
            return Err("enterprise isolation bundle expires_at must be after issued_at".into());
        }
        if self.expires_at - self.issued_at > MAX_FLOOR_TTL_SECS {
            return Err("enterprise isolation bundle lifetime exceeds 365 days".into());
        }
        if self.issued_at > now_secs + FLOOR_CLOCK_SKEW_SECS {
            return Err("enterprise isolation bundle issued_at is in the future".into());
        }
        if now_secs >= self.expires_at {
            return Err("enterprise isolation bundle is expired".into());
        }
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(self.sig_ed25519_b64.trim())
            .map_err(|e| format!("invalid base64 signature: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "signature must be 64 bytes".to_string())?;
        let sig = Signature::from_bytes(&sig_arr);
        pinned_org_key
            .verify(&self.signing_bytes(), &sig)
            .map_err(|_| "enterprise isolation bundle signature verification failed".to_string())
    }
}

/// Home-relative paths protected from read/write inside Contained sandboxes.
///
/// Explicitly does NOT include `Library/Keychains` so outer provider processes
/// (such as Claude Code reading OAuth credentials on macOS) continue working.
pub fn default_protected_home_rel_paths() -> &'static [&'static str] {
    &[
        ".ssh",
        ".aws",
        ".gnupg",
        ".kube",
        ".claude-accounts",
        ".anthropic-accounts",
        ".config/gh",
        ".netrc",
        ".git-credentials",
        ".docker/config.json",
        ".npmrc",
        ".cargo/credentials.toml",
        ".pypirc",
        ".codex/auth.json",
        ".config/gcloud",
        ".config/git/credentials",
        ".claude/.credentials.json",
        ".local/share/keyrings",
        ".local/share/kwalletd",
        // Shell and REPL histories routinely hold pasted tokens and passwords;
        // pass(1)'s store is only as safe as the gpg-agent next to it.
        ".zsh_history",
        ".zsh_sessions",
        ".bash_history",
        ".local/share/fish/fish_history",
        ".python_history",
        ".node_repl_history",
        ".psql_history",
        ".mysql_history",
        ".password-store",
        "Library/Application Support/Waylode",
        "Library/Application Support/GitPulse",
        ".config/waylode",
        ".config/gitpulse",
    ]
}

/// Git administrative subpaths protected from writes in Contained mode.
pub fn protected_git_admin_rel_paths() -> &'static [&'static str] {
    &[
        ".git/hooks",
        ".git/config",
        ".git/commondir",
        ".git/modules",
        "hooks",
        "config",
        "commondir",
        "modules",
    ]
}

/// Walks up from `start_dir` to find the actual git repository/worktree root (containing `.git`).
///
/// Resolved with [`canonicalize_plain`](crate::engine::process::canonicalize_plain):
/// every path built on this root leaves the process (Claude Code's deny rules,
/// a sandbox profile, a lane's spawn spec), and on Windows `canonicalize` alone
/// answers `\\?\C:\...`, which is a different `PathBuf` from the `C:\...` the
/// same checkout has everywhere else and a spelling those consumers do not read.
pub fn resolve_git_toplevel(start_dir: &Path) -> Option<PathBuf> {
    let mut cur = crate::engine::process::canonicalize_plain(start_dir)
        .unwrap_or_else(|_| start_dir.to_path_buf());
    loop {
        if cur.join(".git").exists() {
            return Some(cur);
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Strips `#` or `;` INI comments outside quotes and returns the trimmed value.
fn strip_ini_comment_outside_quotes(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' && in_double {
            escaped = true;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if (b == b'#' || b == b';') && !in_single && !in_double {
            return line[..idx].trim();
        }
    }
    line.trim()
}

/// Resolves `(gitdir, common_dir)` from `<repo_root>/.git` pointer file without shelling out.
fn resolve_gitdir_and_common_from_dot_git(repo_root: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return (Some(dot_git.clone()), Some(dot_git));
    }
    if dot_git.is_file() {
        if let Ok(content) = std::fs::read_to_string(&dot_git) {
            if let Some(raw_gd) = content.strip_prefix("gitdir:") {
                let gd = raw_gd.trim();
                let gitdir = if Path::new(gd).is_absolute() {
                    PathBuf::from(gd)
                } else {
                    repo_root.join(gd)
                };
                let common = std::fs::read_to_string(gitdir.join("commondir"))
                    .ok()
                    .map(|rel| {
                        let r = rel.trim();
                        if Path::new(r).is_absolute() {
                            PathBuf::from(r)
                        } else {
                            gitdir.join(r)
                        }
                    })
                    .or_else(|| Some(gitdir.clone()));
                return (Some(gitdir), common);
            }
        }
    }
    (None, None)
}

pub(crate) fn expand_tilde_path(raw: &str) -> Option<PathBuf> {
    let rest = tilde_rest(raw)?;
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = PathBuf::from(home);
    Some(if rest.is_empty() {
        home
    } else {
        home.join(rest)
    })
}

/// Reads `core.hooksPath` from git config (`config.worktree` and `config`, resolving
/// worktree `.git` pointer files even when `git_common_dir` is `None`, stripping `;`/`#`
/// comments, and expanding `~/`) without shelling out to `git`.
pub fn resolve_core_hooks_path(repo_root: &Path, git_common_dir: Option<&Path>) -> Option<PathBuf> {
    let toplevel = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let (worktree_gitdir, detected_common) = resolve_gitdir_and_common_from_dot_git(&toplevel);
    let effective_common = git_common_dir.map(Path::to_path_buf).or(detected_common);

    // Worktree-specific `config.worktree` overrides shared `config`.
    let mut candidate_configs = Vec::new();
    if let Some(gd) = &worktree_gitdir {
        candidate_configs.push(gd.join("config.worktree"));
        candidate_configs.push(gd.join("config"));
    }
    if let Some(common) = &effective_common {
        candidate_configs.push(common.join("config.worktree"));
        candidate_configs.push(common.join("config"));
    }

    for cfg_path in candidate_configs {
        let Ok(raw) = std::fs::read_to_string(&cfg_path) else {
            continue;
        };
        let mut in_core = false;
        for line in raw.lines() {
            let trimmed = strip_ini_comment_outside_quotes(line);
            if trimmed.is_empty() {
                continue;
            }
            if let Some(section) = trimmed
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
            {
                in_core = section.trim().eq_ignore_ascii_case("core");
                continue;
            }
            if in_core {
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("hookspath") {
                        let val = v.trim().trim_matches('"').trim_matches('\'');
                        if !val.is_empty() {
                            if let Some(expanded) = expand_tilde_path(val) {
                                return Some(expanded);
                            }
                            let p = Path::new(val);
                            return Some(if p.is_absolute() {
                                p.to_path_buf()
                            } else {
                                toplevel.join(p)
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

/// Expands [`default_protected_home_rel_paths`] against `home_dir`.
pub fn expand_protected_home_paths(home_dir: &Path) -> Vec<PathBuf> {
    default_protected_home_rel_paths()
        .iter()
        .map(|rel| home_dir.join(rel))
        .collect()
}

/// Resolves the write-protected git administrative paths for a checkout (or subdir) and optional common-dir.
pub fn expand_protected_git_paths(repo_root: &Path, git_common_dir: Option<&Path>) -> Vec<PathBuf> {
    let toplevel = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let dot_git = toplevel.join(".git");
    let mut paths = Vec::new();

    if dot_git.is_file() {
        // Protect the `.git` pointer file itself from in-place `gitdir: /tmp/evil` overwrite.
        paths.push(dot_git.clone());
        if let Ok(content) = std::fs::read_to_string(&dot_git) {
            if let Some(raw_gd) = content.strip_prefix("gitdir:") {
                let gd = raw_gd.trim();
                let gd_path = if Path::new(gd).is_absolute() {
                    PathBuf::from(gd)
                } else {
                    toplevel.join(gd)
                };
                paths.push(gd_path.join("hooks"));
                paths.push(gd_path.join("config"));
                paths.push(gd_path.join("commondir"));
                paths.push(gd_path.join("config.worktree"));
            }
        }
    }

    paths.push(dot_git.join("hooks"));
    paths.push(dot_git.join("config"));
    paths.push(dot_git.join("commondir"));
    paths.push(dot_git.join("config.worktree"));
    paths.push(dot_git.join("modules"));

    let worktrees_dir = dot_git.join("worktrees");
    if let Ok(entries) = std::fs::read_dir(&worktrees_dir) {
        for entry in entries.flatten() {
            paths.push(entry.path().join("config.worktree"));
            paths.push(entry.path().join("commondir"));
        }
    }

    if let Some(common) = git_common_dir {
        paths.push(common.join("hooks"));
        paths.push(common.join("config"));
        paths.push(common.join("commondir"));
        paths.push(common.join("config.worktree"));
        paths.push(common.join("modules"));
        if let Ok(entries) = std::fs::read_dir(common.join("worktrees")) {
            for entry in entries.flatten() {
                paths.push(entry.path().join("config.worktree"));
                paths.push(entry.path().join("commondir"));
            }
        }
    }

    if let Some(hooks_path) = resolve_core_hooks_path(&toplevel, git_common_dir) {
        paths.push(hooks_path);
    }

    let mut seen = BTreeSet::new();
    paths.retain(|p| seen.insert(p.clone()));
    paths
}

/// The folders whose records Waylode acts on for a person: what a campaign may land, what a
/// race may promote, where a restack puts a branch back. A contained session may not write
/// them.
///
/// Under the shared Git directory these are three folders of `gitpulse` and not the whole of
/// it: the file claims, the agents' messages and the locks beside them are written by
/// Waylode's own programs inside a session. The other two are in [`state_dir`], wherever the
/// environment puts it. Only writing is denied here, because that folder also holds the
/// sockets a session may need.
///
/// [`state_dir`]: crate::path_layout::state_dir
pub(crate) fn protected_record_dirs(
    repo_root: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let own = repo_root.and_then(|root| {
        let toplevel = resolve_git_toplevel(root).unwrap_or_else(|| root.to_path_buf());
        shared_git_dir_of(&toplevel)
    });
    let mut dirs = Vec::new();
    for common in git_common_dir.map(Path::to_path_buf).into_iter().chain(own) {
        let records = common.join("gitpulse");
        // A folder that is no repository gets nothing put into it.
        if std::fs::symlink_metadata(common.join("HEAD")).is_ok() || records.is_dir() {
            dirs.extend(["campaigns", "races", "restacks"].map(|kind| records.join(kind)));
        }
    }
    if let Some(state) = crate::path_layout::state_dir() {
        dirs.extend(
            [
                crate::path_layout::CAMPAIGN_RECORDS,
                crate::path_layout::RESTACK_RECORDS,
                crate::repo_records_store::REPO_RECORDS_DB_FILE,
                crate::repo_records_store::REPO_RECORDS_DB_WAL_FILE,
                crate::repo_records_store::REPO_RECORDS_DB_SHM_FILE,
            ]
            .map(|kind| state.join(kind)),
        );
    }
    let mut seen = BTreeSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

/// The shared Git directory of a checkout, read from its own files.
fn shared_git_dir_of(toplevel: &Path) -> Option<PathBuf> {
    let dot_git = toplevel.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let pointer = std::fs::read_to_string(&dot_git).ok()?;
    let git_dir = toplevel.join(pointer.strip_prefix("gitdir:")?.trim());
    let shared = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(relative) => git_dir.join(relative.trim()),
        Err(_) => git_dir,
    };
    crate::engine::process::canonicalize_plain(&shared).ok()
}

/// Persists `IsolationPolicy` atomically to `<config_dir>/isolation-policy.json`
/// using a PID + atomic-sequence temp filename to avoid intra-process races.
pub fn save_policy(config_dir: &Path, policy: &IsolationPolicy) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| format!("failed to create config dir: {e}"))?;
    let target = config_dir.join("isolation-policy.json");
    let seq = POLICY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = config_dir.join(format!(
        ".isolation-policy.{}.{seq}.tmp",
        std::process::id()
    ));
    let json = serde_json::to_string_pretty(policy)
        .map_err(|e| format!("failed to serialize isolation policy: {e}"))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("failed to create temp policy file: {e}"))?;
    file.write_all(json.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("failed to write temp policy file: {e}")
        })?;
    drop(file);
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to rename isolation policy file: {e}")
    })?;
    Ok(())
}

/// Loads `IsolationPolicy` from `<config_dir>/isolation-policy.json`, returning `Default` if absent.
pub fn load_policy(config_dir: &Path) -> Result<IsolationPolicy, String> {
    let target = config_dir.join("isolation-policy.json");
    if !target.exists() {
        return Ok(IsolationPolicy::default());
    }
    let raw = std::fs::read_to_string(&target)
        .map_err(|e| format!("failed to read isolation policy: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("failed to parse isolation policy: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{json, Value};
    use std::collections::BTreeSet;

    #[test]
    fn monotonic_tier_enforcement_blocks_weaker_child_spawns() {
        assert!(can_spawn_child(
            IsolationPosture::Native,
            IsolationPosture::Native
        ));
        assert!(can_spawn_child(
            IsolationPosture::Native,
            IsolationPosture::Contained
        ));
        assert!(can_spawn_child(
            IsolationPosture::Native,
            IsolationPosture::Container
        ));

        assert!(!can_spawn_child(
            IsolationPosture::Contained,
            IsolationPosture::Native
        ));
        assert!(can_spawn_child(
            IsolationPosture::Contained,
            IsolationPosture::Contained
        ));
        assert!(can_spawn_child(
            IsolationPosture::Contained,
            IsolationPosture::Container
        ));

        assert!(!can_spawn_child(
            IsolationPosture::Container,
            IsolationPosture::Native
        ));
        assert!(!can_spawn_child(
            IsolationPosture::Container,
            IsolationPosture::Contained
        ));
        assert!(can_spawn_child(
            IsolationPosture::Container,
            IsolationPosture::Container
        ));
    }

    #[test]
    fn enterprise_floor_upgrades_weaker_posture_and_caps_domains() {
        // The floor's `~` is read from HOME, which other tests replace.
        let _env = crate::test_support::env::env_serial();
        let requested = IsolationPolicy {
            posture: IsolationPosture::Native,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.anthropic.com".into(), "evil.example.com".into()],
                ..Default::default()
            },
            writable_roots: vec!["~/.corporate-secrets/sub".into(), "/tmp/ok".into()],
            break_glass_devcontainer: true,
            ..Default::default()
        };
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Container,
            mandatory_deny_read: vec!["~/.corporate-secrets".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into(), "github.com".into()],
            allow_break_glass_devcontainer: false,
        };

        let (effective, violations) = enforce_posture_floor(&requested, &floor);
        assert_eq!(effective.posture, IsolationPosture::Container);
        assert!(!effective.break_glass_devcontainer);
        assert_eq!(effective.egress.allowed_domains, vec!["api.anthropic.com"]);
        assert_eq!(effective.writable_roots, vec!["/tmp/ok"]);
        assert!(effective
            .deny_read
            .contains(&"~/.corporate-secrets".to_string()));
        assert!(violations
            .iter()
            .any(|v| v.rule == "enterprise.posture_below_floor"));
        assert!(violations
            .iter()
            .any(|v| v.rule == "enterprise.writable_root_conflicts_mandatory_deny_read"));
        assert!(violations
            .iter()
            .any(|v| v.rule == "enterprise.domain_not_in_cap"));
        assert!(violations
            .iter()
            .any(|v| v.rule == "enterprise.break_glass_devcontainer_forbidden"));
    }

    #[test]
    fn enterprise_floor_forbids_open_egress_when_cap_is_set() {
        let requested = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::Open,
                ..Default::default()
            },
            ..Default::default()
        };
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            ..Default::default()
        };
        let (effective, violations) = enforce_posture_floor(&requested, &floor);
        assert_eq!(effective.egress.mode, EgressMode::Allowlist);
        assert_eq!(effective.egress.allowed_domains, vec!["api.anthropic.com"]);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].rule, "enterprise.egress_exceeds_cap");
    }

    #[test]
    fn v1_schema_wire_parity_holds_against_pinned_json_schema() {
        // Owner-controlled pinned copy of DevCouncil's `protocols/isolation/v1.schema.json`.
        let schema: Value = serde_json::from_str(include_str!("v1.schema.json")).unwrap();
        let defs = schema["$defs"].as_object().unwrap();

        let schema_props = |def_name: &str| -> BTreeSet<String> {
            defs[def_name]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        let schema_required = |def_name: &str| -> BTreeSet<String> {
            defs[def_name]["required"]
                .as_array()
                .map(|arr| arr.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
                .unwrap_or_default()
        };
        let schema_enum = |def_name: &str| -> Vec<String> {
            defs[def_name]["enum"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };

        // Enum parity
        let postures: Vec<String> = [
            IsolationPosture::Native,
            IsolationPosture::Contained,
            IsolationPosture::Container,
        ]
        .iter()
        .map(|p| {
            serde_json::to_value(p)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
        assert_eq!(postures, schema_enum("isolationPosture"));

        let owners: Vec<String> = [
            SandboxOwner::None,
            SandboxOwner::ProviderCodex,
            SandboxOwner::ProviderClaude,
            SandboxOwner::ProviderAgy,
            SandboxOwner::WaylodeSeatbelt,
            SandboxOwner::WaylodeBwrap,
            SandboxOwner::OciContainer,
            SandboxOwner::AppleMicrovm,
            SandboxOwner::RemoteContainer,
        ]
        .iter()
        .map(|o| {
            serde_json::to_value(o)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
        assert_eq!(owners, schema_enum("sandboxOwner"));

        let runtimes: Vec<String> = [
            ContainerRuntimeKind::Auto,
            ContainerRuntimeKind::Docker,
            ContainerRuntimeKind::Podman,
            ContainerRuntimeKind::Kiri,
            ContainerRuntimeKind::Orbstack,
            ContainerRuntimeKind::Colima,
            ContainerRuntimeKind::Rancher,
            ContainerRuntimeKind::AppleContainer,
            ContainerRuntimeKind::RemoteSsh,
        ]
        .iter()
        .map(|r| {
            serde_json::to_value(r)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
        assert_eq!(runtimes, schema_enum("containerRuntimeKind"));

        let egress_modes: Vec<String> =
            [EgressMode::Open, EgressMode::Allowlist, EgressMode::DenyAll]
                .iter()
                .map(|m| {
                    serde_json::to_value(m)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
        assert_eq!(egress_modes, schema_enum("egressMode"));

        // Struct property + required parity against $defs
        let policy = IsolationPolicy::default();
        let policy_val = serde_json::to_value(&policy).unwrap();
        let policy_keys: BTreeSet<String> =
            policy_val.as_object().unwrap().keys().cloned().collect();
        assert_eq!(policy_keys, schema_props("isolationPolicy"));
        assert!(schema_required("isolationPolicy").is_subset(&policy_keys));

        let egress_keys: BTreeSet<String> = policy_val["egress"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(egress_keys, schema_props("egressPolicy"));
        assert!(schema_required("egressPolicy").is_subset(&egress_keys));

        let limits_keys: BTreeSet<String> = policy_val["limits"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(limits_keys, schema_props("resourceLimits"));

        let floor_val = serde_json::to_value(EnterprisePostureFloor::default()).unwrap();
        let floor_keys: BTreeSet<String> = floor_val.as_object().unwrap().keys().cloned().collect();
        assert_eq!(floor_keys, schema_props("enterprisePostureFloor"));
        assert!(schema_required("enterprisePostureFloor").is_subset(&floor_keys));

        let violation_val = serde_json::to_value(FloorViolation {
            field: "posture".into(),
            rule: "enterprise.posture_below_floor".into(),
            message: "too low".into(),
        })
        .unwrap();
        let violation_keys: BTreeSet<String> =
            violation_val.as_object().unwrap().keys().cloned().collect();
        assert_eq!(violation_keys, schema_props("floorViolation"));
        assert_eq!(violation_keys, schema_required("floorViolation"));

        let eff_val = serde_json::to_value(EffectiveIsolation {
            owner: SandboxOwner::ProviderClaude,
            posture: IsolationPosture::Contained,
            runtime: ContainerRuntimeKind::Auto,
            egress_mode: EgressMode::Allowlist,
            limits: ResourceLimits::default(),
            degraded_reason: Some("note".into()),
        })
        .unwrap();
        let eff_keys: BTreeSet<String> = eff_val.as_object().unwrap().keys().cloned().collect();
        assert_eq!(eff_keys, schema_props("effectiveIsolation"));
        assert!(schema_required("effectiveIsolation").is_subset(&eff_keys));

        // Verify legacy field aliases still deserialize cleanly.
        let legacy: Value = serde_json::json!({
            "posture": "contained",
            "extra_deny_read": ["/tmp/secret"],
            "extra_deny_write": ["/tmp/ro"],
            "extra_allow_write": ["/tmp/rw"],
            "allow_break_glass_devcontainer": true
        });
        let parsed: IsolationPolicy = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.deny_read, vec!["/tmp/secret"]);
        assert_eq!(parsed.deny_write, vec!["/tmp/ro"]);
        assert_eq!(parsed.writable_roots, vec!["/tmp/rw"]);
        assert!(parsed.break_glass_devcontainer);
    }

    /// Files written before these switches existed read as off, and a policy
    /// with them off is written as before.
    #[test]
    fn the_env_and_token_switches_are_off_and_unwritten_until_turned_on() {
        let old: IsolationPolicy = serde_json::from_str(r#"{"posture":"contained"}"#).unwrap();
        assert!(!old.protect_repo_env && !old.scrub_agent_credentials);
        assert!(old.repo_env_readable.is_empty());
        let wire = serde_json::to_string(&old).unwrap();
        for key in [
            "protect_repo_env",
            "repo_env_readable",
            "scrub_agent_credentials",
        ] {
            assert!(!wire.contains(key), "{key}");
        }
        let on = IsolationPolicy {
            protect_repo_env: true,
            scrub_agent_credentials: true,
            repo_env_readable: vec!["/work/app/.git".into()],
            ..old
        };
        let read: IsolationPolicy =
            serde_json::from_str(&serde_json::to_string(&on).unwrap()).unwrap();
        assert_eq!(read, on);
    }

    #[test]
    fn a_provider_keeps_its_own_sign_in_and_loses_other_credentials_only_when_asked() {
        let spec = |owner: SandboxOwner, on: bool| -> IsolationSpawnSpec {
            serde_json::from_value(serde_json::json!({
                "posture": "contained",
                "owner": owner,
                "scrub_agent_credentials": on,
            }))
            .unwrap()
        };
        for (owner, kept) in [
            (SandboxOwner::ProviderClaude, "ANTHROPIC_API_KEY"),
            (SandboxOwner::ProviderClaude, "ANTHROPIC_AUTH_TOKEN"),
            (SandboxOwner::ProviderClaude, "CLAUDE_CODE_OAUTH_TOKEN"),
            (SandboxOwner::ProviderCodex, "OPENAI_API_KEY"),
            (SandboxOwner::ProviderCodex, "CODEX_API_KEY"),
            (SandboxOwner::ProviderAgy, "GEMINI_API_KEY"),
            (SandboxOwner::ProviderAgy, "GOOGLE_API_KEY"),
        ] {
            let on = spec(owner, true);
            assert!(!on.withholds_env(kept), "{kept}");
            assert!(!on.withholds_env("PATH"));
            for name in ["GH_TOKEN", "AWS_SECRET_ACCESS_KEY"] {
                assert!(on.withholds_env(name), "{name}");
                assert!(!spec(owner, false).withholds_env(name), "{name}");
            }
        }
        assert!(spec(SandboxOwner::ProviderClaude, true).withholds_env("OPENAI_API_KEY"));
        assert!(!spec(SandboxOwner::OciContainer, true).withholds_env("GH_TOKEN"));
    }

    #[test]
    fn oci_container_allowlist_degrades_effective_egress_to_open_honestly() {
        let spec = IsolationSpawnSpec {
            posture: IsolationPosture::Container,
            owner: SandboxOwner::OciContainer,
            runtime: ContainerRuntimeKind::Docker,
            egress: EgressPolicy::default_agent_allowlist(),
            limits: ResourceLimits::default(),
            repo_root: Some("/tmp/repo".into()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: Some("lane-1".into()),
            provider: Some("shell".into()),
            egress_proxy_addr: Some("127.0.0.1:49999".into()),
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        };
        let eff = spec.effective();
        assert_eq!(eff.egress_mode, EgressMode::Open);
        assert!(eff
            .degraded_reason
            .as_deref()
            .unwrap_or_default()
            .contains("oci default bridge"));
    }

    fn egress_spec(
        owner: SandboxOwner,
        posture: IsolationPosture,
        mode: EgressMode,
        proxy: Option<&str>,
    ) -> IsolationSpawnSpec {
        IsolationSpawnSpec {
            posture,
            owner,
            runtime: ContainerRuntimeKind::Auto,
            egress: EgressPolicy {
                mode,
                allowed_domains: vec!["api.example.com".into()],
                ..Default::default()
            },
            limits: ResourceLimits::default(),
            repo_root: Some("/tmp/repo".into()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: None,
            egress_proxy_addr: proxy.map(str::to_owned),
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        }
    }

    #[test]
    fn bwrap_allowlist_is_enforced_only_when_slirp4netns_is_verified_with_proxy_port() {
        let mut spec = egress_spec(
            SandboxOwner::WaylodeBwrap,
            IsolationPosture::Contained,
            EgressMode::Allowlist,
            Some("127.0.0.1:4555"),
        );
        // Unverified slirp4netns stays Open.
        assert_eq!(spec.effective().egress_mode, EgressMode::Open);
        assert!(spec
            .effective()
            .degraded_reason
            .unwrap_or_default()
            .contains("slirp4netns"));

        // Verified slirp4netns with a valid proxy port reports enforced Allowlist.
        spec.slirp4netns_verified = true;
        let eff = spec.effective();
        assert_eq!(eff.egress_mode, EgressMode::Allowlist);
        assert_eq!(eff.degraded_reason, None);

        // Verified slirp4netns without a proxy port still degrades to Open.
        spec.egress_proxy_addr = None;
        let eff_no_port = spec.effective();
        assert_eq!(eff_no_port.egress_mode, EgressMode::Open);
        assert!(eff_no_port
            .degraded_reason
            .unwrap_or_default()
            .contains("no egress proxy port"));
    }

    /// O1: an `Allowlist` is reported only where connections that go around
    /// the proxy are blocked. A proxy address alone proves nothing: bwrap,
    /// any container on the default bridge, and a provider sandbox without a
    /// domain allowlist all let a program connect directly.
    #[test]
    fn effective_egress_reports_an_allowlist_only_where_direct_connections_are_blocked() {
        use IsolationPosture::{Contained, Container, Native};
        use SandboxOwner as O;
        let port = Some("127.0.0.1:4555");
        // (owner, posture, proxy, enforced)
        let cases = [
            (O::WaylodeSeatbelt, Contained, port, true),
            (
                O::WaylodeSeatbelt,
                Contained,
                Some("http://127.0.0.1:4555/"),
                true,
            ),
            (O::WaylodeSeatbelt, Contained, None, false),
            (O::WaylodeSeatbelt, Contained, Some("127.0.0.1"), false),
            (O::WaylodeBwrap, Contained, port, false),
            (O::WaylodeBwrap, Contained, None, false),
            (O::ProviderClaude, Contained, None, true),
            (O::ProviderClaude, Contained, port, true),
            (O::ProviderClaude, Container, port, false),
            (O::ProviderCodex, Contained, port, false),
            (O::ProviderCodex, Contained, None, false),
            (O::ProviderAgy, Contained, port, false),
            (O::OciContainer, Container, port, false),
            (O::AppleMicrovm, Container, port, false),
            (O::RemoteContainer, Container, port, false),
            (O::None, Native, port, false),
        ];
        // Every row is judged before failing, so a red run names each owner
        // misreported rather than the first.
        let mut wrong_mode = Vec::new();
        let mut wrong_reason = Vec::new();
        for (owner, posture, proxy, enforced) in cases {
            let label = format!("{owner:?}/{posture:?}/{proxy:?}");
            let eff = egress_spec(owner, posture, EgressMode::Allowlist, proxy).effective();
            let expected = if enforced {
                EgressMode::Allowlist
            } else {
                EgressMode::Open
            };
            if eff.egress_mode != expected {
                wrong_mode.push(format!(
                    "{label}: {:?}, expected {expected:?}",
                    eff.egress_mode
                ));
            }
            let reason = eff.degraded_reason.unwrap_or_default();
            let reason_ok = if enforced {
                reason.is_empty()
            } else {
                reason.starts_with("Network allowlist not enforced: ")
            };
            if !reason_ok {
                wrong_reason.push(format!("{label}: {reason:?}"));
            }
            for mode in [EgressMode::Open, EgressMode::DenyAll] {
                let eff = egress_spec(owner, posture, mode, proxy).effective();
                assert_eq!(eff.egress_mode, mode, "{label} {mode:?} is passed through");
                assert_eq!(eff.degraded_reason, None, "{label} {mode:?}");
            }
        }
        assert!(
            wrong_mode.is_empty() && wrong_reason.is_empty(),
            "egress mode misreported: {wrong_mode:#?}\nreason misreported: {wrong_reason:#?}"
        );
    }

    /// A reason the provider strategy already gave is kept, and the egress
    /// one is added after it rather than hidden by it.
    #[test]
    fn effective_keeps_the_spec_reason_and_adds_the_egress_one() {
        let mut spec = egress_spec(
            SandboxOwner::ProviderCodex,
            IsolationPosture::Contained,
            EgressMode::Allowlist,
            None,
        );
        spec.degraded_reason = Some("codex enforces workspace-write containment only.".into());
        let reason = spec.effective().degraded_reason.unwrap_or_default();
        assert!(
            reason.starts_with("codex enforces workspace-write containment only. "),
            "{reason}"
        );
        assert!(
            reason.contains("Network allowlist not enforced: "),
            "{reason}"
        );
    }

    #[test]
    fn bwrap_allowlist_reports_enforced_only_with_valid_bridge_socket() {
        let mut spec = egress_spec(
            SandboxOwner::WaylodeBwrap,
            IsolationPosture::Contained,
            EgressMode::Allowlist,
            None,
        );
        // Without a bridge socket, WaylodeBwrap degrades to Open with a reason.
        let eff_missing = spec.effective();
        assert_eq!(eff_missing.egress_mode, EgressMode::Open);
        assert!(eff_missing
            .degraded_reason
            .as_deref()
            .unwrap_or_default()
            .starts_with("Network allowlist not enforced: "));

        // Relative or empty bridge socket paths are also rejected.
        for bad in ["", "   ", "relative/egress.sock"] {
            spec.egress_proxy_bridge_socket = Some(bad.into());
            let eff_bad = spec.effective();
            assert_eq!(eff_bad.egress_mode, EgressMode::Open, "{bad:?}");
            assert!(eff_bad.degraded_reason.is_some(), "{bad:?}");
        }

        // Valid absolute bridge socket path reports enforced Allowlist with no degradation.
        let socket = if cfg!(windows) {
            r"C:\wl-ep-1\egress.sock"
        } else {
            "/tmp/wl-ep-1/egress.sock"
        };
        spec.egress_proxy_bridge_socket = Some(socket.into());
        let eff_ok = spec.effective();
        assert_eq!(eff_ok.egress_mode, EgressMode::Allowlist);
        assert_eq!(eff_ok.degraded_reason, None);
        assert!(!spec.starts_egress_proxy());
    }

    #[test]
    fn the_spawn_starts_a_proxy_only_when_it_was_handed_none_and_needs_one() {
        let mut spec = egress_spec(
            SandboxOwner::WaylodeSeatbelt,
            IsolationPosture::Contained,
            EgressMode::Allowlist,
            None,
        );
        assert!(spec.starts_egress_proxy());
        spec.egress_proxy_addr = Some("127.0.0.1:4555".into());
        assert!(!spec.starts_egress_proxy());
        let mut open = egress_spec(
            SandboxOwner::WaylodeSeatbelt,
            IsolationPosture::Contained,
            EgressMode::Open,
            None,
        );
        assert!(!open.starts_egress_proxy());
        open.egress.credential_bindings.push(CredentialBinding {
            env_var: "API_KEY".into(),
            allowed_origins: vec!["https://api.example.com".into()],
            header_name: "authorization".into(),
            header_prefix: Some("Bearer ".into()),
        });
        assert!(
            open.starts_egress_proxy(),
            "credential injection needs the proxy too"
        );
    }

    #[test]
    fn save_policy_is_concurrent_safe() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for idx in 0..8 {
                let path = dir.path().to_path_buf();
                scope.spawn(move || {
                    let policy = IsolationPolicy {
                        posture: if idx % 2 == 0 {
                            IsolationPosture::Contained
                        } else {
                            IsolationPosture::Container
                        },
                        ..Default::default()
                    };
                    save_policy(&path, &policy).unwrap();
                });
            }
        });
        let loaded = load_policy(dir.path()).unwrap();
        assert!(matches!(
            loaded.posture,
            IsolationPosture::Contained | IsolationPosture::Container
        ));
    }

    #[test]
    fn resolve_core_hooks_path_handles_worktree_pointer_config_worktree_semicolons_and_tilde() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path().join("main/.git");
        let gd = common.join("worktrees/wt1");
        let wt = tmp.path().join("wt1");
        std::fs::create_dir_all(&gd).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gd.display())).unwrap();
        std::fs::write(gd.join("commondir"), "../..\n").unwrap();
        std::fs::write(
            common.join("config"),
            "[core]\n\thooksPath = .git/common-hooks ; trailing semicolon comment\n",
        )
        .unwrap();

        // Even with git_common_dir = None, resolves via `.git` pointer + commondir!
        let resolved = resolve_core_hooks_path(&wt, None).unwrap();
        assert_eq!(resolved, wt.join(".git/common-hooks"));

        // Worktree-specific `config.worktree` takes precedence and expands `~/`.
        std::fs::write(
            gd.join("config.worktree"),
            "[core]\n\thooksPath = \"~/custom-wt-hooks\" ; quoted\n",
        )
        .unwrap();
        let resolved_wt = resolve_core_hooks_path(&wt, None).unwrap();
        assert!(resolved_wt.ends_with("custom-wt-hooks"));
        assert!(!resolved_wt.to_string_lossy().contains('~'));
    }

    #[test]
    fn protected_home_paths_never_include_macos_keychains() {
        let paths = default_protected_home_rel_paths();
        assert!(paths.contains(&".ssh"));
        assert!(paths.contains(&".aws"));
        assert!(paths.contains(&"Library/Application Support/Waylode"));
        assert!(!paths.iter().any(|p| p.contains("Keychain")));
    }

    #[test]
    fn protected_home_paths_cover_linux_keyrings_and_stored_credentials() {
        let paths = default_protected_home_rel_paths();
        for rel in [
            ".local/share/keyrings",
            ".local/share/kwalletd",
            ".git-credentials",
            ".config/git/credentials",
            ".claude/.credentials.json",
        ] {
            assert!(paths.contains(&rel), "{rel} must be protected");
        }
    }

    #[test]
    fn protected_home_paths_cover_shell_histories_and_the_password_store() {
        let paths = default_protected_home_rel_paths();
        for rel in [
            ".zsh_history",
            ".zsh_sessions",
            ".bash_history",
            ".local/share/fish/fish_history",
            ".python_history",
            ".node_repl_history",
            ".psql_history",
            ".mysql_history",
            ".password-store",
        ] {
            assert!(paths.contains(&rel), "{rel} must be protected");
        }
    }

    #[test]
    fn signed_enterprise_bundle_verifies_and_rejects_tampering() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let vk = sk.verifying_key();
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            mandatory_deny_read: vec!["~/.ssh".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        };
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "acme".into(),
            floor,
            issued_at: 1_000,
            expires_at: 2_000,
            key_id: "k1".into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = sk.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        assert!(bundle.verify(&vk, 1_500).is_ok());

        bundle.floor.min_posture = IsolationPosture::Native;
        assert!(bundle.verify(&vk, 1_500).is_err());
    }

    #[test]
    fn a_floor_or_bundle_with_an_unknown_key_is_refused() {
        let floor = json!({"min_posture": "contained", "allow_break_glass_devcontainer": false});
        assert!(serde_json::from_value::<EnterprisePostureFloor>(floor.clone()).is_ok());
        let mut typo = floor.clone();
        typo["mandatory_deny_reads"] = json!(["~/.ssh"]);
        assert!(serde_json::from_value::<EnterprisePostureFloor>(typo).is_err());

        let mut bundle = json!({
            "org_id": "acme", "floor": floor, "issued_at": 1, "expires_at": 2,
            "key_id": "k1", "sig_ed25519_b64": "",
        });
        assert!(serde_json::from_value::<SignedEnterpriseFloorBundle>(bundle.clone()).is_ok());
        bundle["note"] = json!("unsigned");
        assert!(serde_json::from_value::<SignedEnterpriseFloorBundle>(bundle).is_err());

        // The person's own policy stays tolerant of keys from another version.
        assert!(serde_json::from_value::<IsolationPolicy>(json!({"later_field": 1})).is_ok());
    }

    /// A home directory that is absolute on the host running the test.
    fn test_home() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            r"C:\Users\someone"
        } else {
            "/home/someone"
        })
    }

    #[test]
    fn policy_paths_expand_the_home_and_nothing_else() {
        let home = test_home();
        let under = |rel: &str| home.join(rel).to_string_lossy().into_owned();
        let mut policy = IsolationPolicy {
            deny_read: vec!["~/.corp".into(), "~".into(), "~//etc".into()],
            deny_write: vec![" ~/ro ".into(), ".git/hooks".into()],
            writable_roots: vec!["~/work/".into(), "/tmp/ok".into(), "~other/x".into()],
            ..Default::default()
        };
        let written = policy.clone();
        expand_policy_paths(&mut policy, Some(&home)).unwrap();
        assert_eq!(
            policy.deny_read,
            vec![
                under(".corp"),
                home.to_string_lossy().into_owned(),
                under("etc")
            ]
        );
        assert_eq!(policy.deny_write, vec![under("ro"), ".git/hooks".into()]);
        assert_eq!(
            policy.writable_roots,
            vec![under("work/"), "/tmp/ok".into(), "~other/x".into()]
        );

        let mut homeless = written;
        assert!(expand_policy_paths(&mut homeless, None)
            .unwrap_err()
            .contains("no home directory"));
    }

    #[test]
    fn a_mandatory_path_without_a_sandbox_rule_is_an_error() {
        let home = test_home();
        let floor = |path: &str| EnterprisePostureFloor {
            mandatory_deny_read: vec![path.to_owned()],
            ..Default::default()
        };
        for good in ["~", "~/.ssh", home.to_str().unwrap()] {
            assert_eq!(check_mandatory_paths(&floor(good), Some(&home)), Ok(()));
        }
        for bad in ["", ".ssh", "./x", "~root/.ssh", "~/a/../.ssh"] {
            assert!(
                check_mandatory_paths(&floor(bad), Some(&home)).is_err(),
                "{bad:?}"
            );
        }
        assert!(check_mandatory_paths(&floor("~/.ssh"), None).is_err());
    }

    #[test]
    fn writable_roots_conflict_whatever_their_spelling() {
        let home = test_home();
        let deny = vec!["~/.corp".to_owned()];
        let conflicts = |root: &str| path_conflicts_with_deny_read(root, &deny, Some(&home));
        let spelled = |rel: &str| home.join(rel).to_string_lossy().into_owned();
        let root = home.ancestors().last().unwrap().to_string_lossy();
        for bad in [
            root.as_ref(),
            "~",
            "~/",
            "~/.corp/sub",
            "~/./.corp",
            "~//.corp/",
            &spelled(".corp"),
            &spelled(".corp/sub/"),
            &spelled("work/../.corp"),
            home.to_str().unwrap(),
            "relative",
            "",
        ] {
            assert!(conflicts(bad), "{bad:?} must conflict");
        }
        for ok in ["~/.corporate", "~/work", &spelled("work"), "/srv/shared"] {
            assert!(!conflicts(ok), "{ok:?} must not conflict");
        }
        // The whole file system as the mandatory path leaves nothing writable.
        assert!(path_conflicts_with_deny_read(
            "/srv/shared",
            &["/".to_owned()],
            Some(&home)
        ));
        // With no home, `~` could be anywhere.
        assert!(path_conflicts_with_deny_read("/srv/shared", &deny, None));
        assert!(!path_conflicts_with_deny_read("relative", &[], None));
    }

    /// The records are protected and the claims, messages and locks beside them are not:
    /// Waylode's own programs write those inside a contained session.
    #[test]
    fn only_the_record_folders_of_the_shared_git_directory_are_protected() {
        let tmp = tempfile::tempdir().unwrap();
        // As the folders are given: on Windows not behind `\\?\`, which would name each twice.
        let root = crate::engine::process::canonicalize_plain(tmp.path()).unwrap();
        let (main, linked) = (root.join("main"), root.join("linked"));
        std::fs::create_dir(&main).unwrap();
        crate::test_support::git_in(&main, &["init", "-q"]);
        crate::test_support::git_in(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        crate::test_support::git_in(&main, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        let common = main.join(".git");
        let shared: Vec<PathBuf> = ["campaigns", "races", "restacks"]
            .map(|kind| common.join("gitpulse").join(kind))
            .to_vec();
        let state = crate::path_layout::state_dir().unwrap();
        let all = [
            shared.clone(),
            vec![
                state.join("campaigns"),
                state.join("restacks"),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_FILE),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_WAL_FILE),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_SHM_FILE),
            ],
        ]
        .concat();
        for (checkout, named) in [
            (Some(&main), Some(&common)),
            (Some(&main), None),
            (Some(&linked), Some(&common)),
            (Some(&linked), None),
            (None, Some(&common)),
        ] {
            let found =
                protected_record_dirs(checkout.map(PathBuf::as_path), named.map(PathBuf::as_path));
            assert_eq!(found, all, "{checkout:?} {named:?}");
            if let Some(checkout) = checkout {
                let git = expand_protected_git_paths(checkout, named.map(PathBuf::as_path));
                assert!(
                    !git.iter().any(|path| path.ends_with("gitpulse")),
                    "{git:?}"
                );
            }
        }
        // A folder that is no repository has no records, and none are put there.
        let plain = root.join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(protected_record_dirs(Some(&plain), None), all[3..]);
    }

    /// Wherever the environment puts the state folder, and only against writing.
    #[test]
    fn the_records_in_a_state_folder_of_ones_own_are_protected() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("elsewhere");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &state);
        assert_eq!(
            protected_record_dirs(None, None),
            [
                state.join("campaigns"),
                state.join("restacks"),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_FILE),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_WAL_FILE),
                state.join(crate::repo_records_store::REPO_RECORDS_DB_SHM_FILE),
            ]
        );
        assert!(!default_protected_home_rel_paths()
            .iter()
            .any(|path| path.starts_with(".local/state")));
    }
}
