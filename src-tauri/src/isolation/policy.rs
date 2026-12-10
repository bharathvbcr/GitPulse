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

/// Minimum safe memory floor (MiB) required to admit a container lane.
pub const MIN_CONTAINER_MEMORY_MIB: u64 = 256;
/// Minimum safe logical CPU floor required to admit a container lane.
pub const MIN_CONTAINER_CPUS: u32 = 1;

/// Live host resource pool available across all concurrent container lanes.
///
/// Computed from host load telemetry (or static physical RAM/core fallbacks) so
/// admission budgeting bounds total committed container resources without
/// overcommitting the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerPoolCapacity {
    /// Maximum combined memory (MiB) all concurrent container lanes may commit.
    pub memory_mib: u64,
    /// Maximum combined vCPUs all concurrent container lanes may commit.
    pub cpus: u32,
}

/// Sum of resources currently committed by active and in-flight container lanes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommittedContainerResources {
    pub memory_mib: u64,
    pub cpus: u32,
    pub active_lanes: usize,
}

/// Reason a container lane cannot be admitted against the remaining host pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerCapacityError {
    /// Remaining uncommitted pool memory is below [`MIN_CONTAINER_MEMORY_MIB`].
    InsufficientMemory {
        pool_memory_mib: u64,
        committed_memory_mib: u64,
        remaining_memory_mib: u64,
    },
    /// Remaining uncommitted pool CPUs are below [`MIN_CONTAINER_CPUS`].
    InsufficientCpus {
        pool_cpus: u32,
        committed_cpus: u32,
        remaining_cpus: u32,
    },
}

impl std::fmt::Display for ContainerCapacityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InsufficientMemory {
                pool_memory_mib,
                committed_memory_mib,
                remaining_memory_mib,
            } => write!(
                f,
                "insufficient container memory headroom: {remaining_memory_mib} MiB remaining ({committed_memory_mib}/{pool_memory_mib} MiB committed; minimum {MIN_CONTAINER_MEMORY_MIB} MiB required)"
            ),
            Self::InsufficientCpus {
                pool_cpus,
                committed_cpus,
                remaining_cpus,
            } => write!(
                f,
                "insufficient container CPU headroom: {remaining_cpus} CPU(s) remaining ({committed_cpus}/{pool_cpus} CPUs committed; minimum {MIN_CONTAINER_CPUS} CPU required)"
            ),
        }
    }
}

impl std::error::Error for ContainerCapacityError {}

/// Recommends container lane resource limits against remaining uncommitted host pool capacity.
///
/// Subtracts already committed active and in-flight lanes from `pool` before sizing the new
/// lane, clamping both `memory_mib` and `cpus` to a bounded share of the remaining headroom
/// so sequential or concurrent launches cannot overcommit the host pool. Refuses admission
/// when remaining memory drops below [`MIN_CONTAINER_MEMORY_MIB`] or remaining CPUs drop
/// below [`MIN_CONTAINER_CPUS`].
pub fn recommend_container_limits(
    pool: ContainerPoolCapacity,
    committed: CommittedContainerResources,
    requested: &ResourceLimits,
) -> Result<ResourceLimits, ContainerCapacityError> {
    let base = requested.sanitized();
    let remaining_memory_mib = pool.memory_mib.saturating_sub(committed.memory_mib);
    if remaining_memory_mib < MIN_CONTAINER_MEMORY_MIB {
        return Err(ContainerCapacityError::InsufficientMemory {
            pool_memory_mib: pool.memory_mib,
            committed_memory_mib: committed.memory_mib,
            remaining_memory_mib,
        });
    }

    let remaining_cpus = pool.cpus.saturating_sub(committed.cpus);
    if remaining_cpus < MIN_CONTAINER_CPUS {
        return Err(ContainerCapacityError::InsufficientCpus {
            pool_cpus: pool.cpus,
            committed_cpus: committed.cpus,
            remaining_cpus,
        });
    }

    let divisor = (committed.active_lanes.saturating_add(1)) as u64;
    let memory_share = (remaining_memory_mib / divisor)
        .max(MIN_CONTAINER_MEMORY_MIB)
        .min(remaining_memory_mib);
    let cpu_divisor = u32::try_from(divisor).unwrap_or(u32::MAX);
    let cpu_share = (remaining_cpus / cpu_divisor)
        .max(MIN_CONTAINER_CPUS)
        .min(remaining_cpus);

    Ok(ResourceLimits {
        memory_mib: base.memory_mib.min(memory_share),
        cpus: base.cpus.min(cpu_share),
        pids_limit: base.pids_limit,
    })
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
}

/// Effective isolation state resolved for a running or planned session.
///
/// Matches `#/$defs/effectiveIsolation` in `protocols/isolation/v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveIsolation {
    pub owner: SandboxOwner,
    pub posture: IsolationPosture,
    pub runtime: ContainerRuntimeKind,
    pub egress_mode: EgressMode,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    /// When true (from an enterprise posture floor), downstream spawn/container
    /// backends must refuse degraded isolation instead of falling back.
    #[serde(default)]
    pub reject_degraded_isolation: bool,
}

/// Why an `Allowlist` session's egress is not restricted to its allowed
/// domains: the proxy filters only programs that choose to use it, so the
/// allowlist holds only where something blocks every other connection.
const EGRESS_OPEN_CONTAINER: &str = "Network allowlist not enforced: the container's oci default bridge network lets a program connect directly, around the egress proxy.";
const EGRESS_OPEN_BWRAP: &str = "Network allowlist not enforced: the Linux sandbox cuts network access only for deny-all, so a program can connect directly, around the egress proxy.";
const EGRESS_OPEN_NO_PROXY_PORT: &str = "Network allowlist not enforced: the macOS sandbox has no egress proxy port to confine connections to.";
const EGRESS_OPEN_UNCONFINED: &str = "Network allowlist not enforced: nothing in this session blocks connections that go around the egress proxy.";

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
    /// Whether the spawn path starts its own egress proxy for this session: it
    /// was handed none, and the session either filters egress by domain or
    /// injects credentials. Both sandbox branches of the spawn ask here.
    pub fn starts_egress_proxy(&self) -> bool {
        self.egress_proxy_addr.is_none()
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
            SandboxOwner::WaylodeBwrap => Some(EGRESS_OPEN_BWRAP),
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
/// Default non-Bash tools intercepted by `PreToolUse` when `require_strict_hooks`
/// is enabled on an [`EnterprisePostureFloor`].
pub const DEFAULT_STRICT_GATED_TOOL_PATTERNS: &[&str] = &["WebFetch", "WebSearch", "mcp__.*"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EnterprisePostureFloor {
    pub min_posture: IsolationPosture,
    #[serde(default)]
    pub mandatory_deny_read: Vec<String>,
    #[serde(default)]
    pub allowed_domains_cap: Vec<String>,
    #[serde(default)]
    pub allow_break_glass_devcontainer: bool,
    /// When true, Claude Code launches fail closed on missing `waylode-hook` or
    /// unreadable caller `--settings`, and `waylode-hook` denies on timeouts,
    /// harness failures, unreadable constructs, `PolicyStatus::Unchecked`, and
    /// `bypassPermissions` refusals.
    #[serde(default)]
    pub require_strict_hooks: bool,
    /// When true, launches and container starts fail closed whenever effective
    /// isolation degrades (non-empty `degraded_reason` or `EgressMode::Allowlist`
    /// downgraded to `EgressMode::Open`).
    #[serde(default)]
    pub reject_degraded_isolation: bool,
    /// Additional tool name regex patterns intercepted by `PreToolUse` in
    /// addition to `Bash` (and `WebFetch`, `WebSearch`, `mcp__.*` in strict mode).
    #[serde(default)]
    pub gated_tool_patterns: Vec<String>,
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

fn path_conflicts_with_deny_read(writable: &str, mandatory_deny_read: &[String]) -> bool {
    let w = writable.trim().trim_end_matches('/');
    if w.is_empty() {
        return false;
    }
    mandatory_deny_read.iter().any(|d| {
        let d = d.trim().trim_end_matches('/');
        !d.is_empty()
            && (w == d || w.starts_with(&format!("{d}/")) || d.starts_with(&format!("{w}/")))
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
            let mut kept_roots = Vec::new();
            for root in effective.writable_roots {
                if path_conflicts_with_deny_read(&root, &floor.mandatory_deny_read) {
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

fn expand_tilde_path(raw: &str) -> Option<PathBuf> {
    if raw == "~" {
        return std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        return Some(PathBuf::from(home).join(rest));
    }
    None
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

/// Whether `name` is a repository dotenv file (`.env` or `.env.*`) that may
/// hold secrets and should be blocked from reads in `Contained` mode.
///
/// Template/documentation files (`.env.example`, `.env.sample`, `.env.template`)
/// are intentionally excluded so agents can inspect schema placeholders.
pub fn is_protected_dotenv_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == ".env" {
        return true;
    }
    if !lower.starts_with(".env.") {
        return false;
    }
    !matches!(
        lower.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    )
}

/// Discovers repository `.env` and `.env.*` files under `repo_root` (and its
/// resolved git toplevel when `repo_root` is a subdirectory) that should be
/// denied for reads in `Contained` mode, excluding `.env.example`,
/// `.env.sample`, and `.env.template`.
///
/// Returned paths are deduplicated and sorted for deterministic sandbox rules.
pub fn expand_protected_repo_dotenv_paths(repo_root: &Path) -> Vec<PathBuf> {
    let toplevel = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let mut dirs = vec![toplevel.clone()];
    if repo_root != toplevel {
        dirs.push(repo_root.to_path_buf());
    }
    let mut paths = BTreeSet::new();
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(is_protected_dotenv_filename)
                {
                    paths.insert(path);
                }
            }
        }
    }
    paths.into_iter().collect()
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
    use serde_json::Value;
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
            ..Default::default()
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
            degraded_reason: None,
            reject_degraded_isolation: false,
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
            degraded_reason: None,
            reject_degraded_isolation: false,
        }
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
            ..Default::default()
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
    fn recommend_container_limits_subtracts_committed_and_clamps_ram_and_cpus() {
        let pool = ContainerPoolCapacity {
            memory_mib: 8192,
            cpus: 6,
        };
        let requested = ResourceLimits {
            memory_mib: 4096,
            cpus: 4,
            pids_limit: 512,
        };
        // First lane sees full pool and gets requested limits.
        let first =
            recommend_container_limits(pool, CommittedContainerResources::default(), &requested)
                .unwrap();
        assert_eq!(first.memory_mib, 4096);
        assert_eq!(first.cpus, 4);

        // Second lane subtracts first lane's commitment (4096 MiB / 4 CPUs), leaving 4096 MiB / 2 CPUs.
        let committed_after_first = CommittedContainerResources {
            memory_mib: first.memory_mib,
            cpus: first.cpus,
            active_lanes: 1,
        };
        let second = recommend_container_limits(pool, committed_after_first, &requested).unwrap();
        assert!(second.memory_mib < requested.memory_mib);
        assert!(second.cpus < requested.cpus);
        assert!(first.memory_mib + second.memory_mib <= pool.memory_mib);
        assert!(first.cpus + second.cpus <= pool.cpus);
    }

    #[test]
    fn recommend_container_limits_four_sequential_launches_never_exceed_pool() {
        let pool = ContainerPoolCapacity {
            memory_mib: 12288,
            cpus: 8,
        };
        let requested = ResourceLimits {
            memory_mib: 4096,
            cpus: 4,
            pids_limit: 512,
        };
        let mut committed = CommittedContainerResources::default();
        for _ in 0..4 {
            let admitted = recommend_container_limits(pool, committed, &requested).unwrap();
            assert!(admitted.memory_mib >= MIN_CONTAINER_MEMORY_MIB);
            assert!(admitted.cpus >= MIN_CONTAINER_CPUS);
            committed.memory_mib += admitted.memory_mib;
            committed.cpus += admitted.cpus;
            committed.active_lanes += 1;
            assert!(committed.memory_mib <= pool.memory_mib);
            assert!(committed.cpus <= pool.cpus);
        }
        // Fifth launch exceeds remaining CPUs (8/8 committed) and is refused.
        assert!(matches!(
            recommend_container_limits(pool, committed, &requested),
            Err(ContainerCapacityError::InsufficientCpus { .. })
        ));
    }

    #[test]
    fn recommend_container_limits_refuses_when_memory_or_cpu_below_floor() {
        let pool = ContainerPoolCapacity {
            memory_mib: 2048,
            cpus: 4,
        };
        let requested = ResourceLimits::default();
        assert!(matches!(
            recommend_container_limits(
                pool,
                CommittedContainerResources {
                    memory_mib: 1850,
                    cpus: 1,
                    active_lanes: 1,
                },
                &requested,
            ),
            Err(ContainerCapacityError::InsufficientMemory {
                remaining_memory_mib: 198,
                ..
            })
        ));
        assert!(matches!(
            recommend_container_limits(
                pool,
                CommittedContainerResources {
                    memory_mib: 1024,
                    cpus: 4,
                    active_lanes: 2,
                },
                &requested,
            ),
            Err(ContainerCapacityError::InsufficientCpus {
                remaining_cpus: 0,
                ..
            })
        ));
    }

    #[test]
    fn legacy_v1_enterprise_floor_deserializes_with_safe_defaults() {
        let raw = serde_json::json!({
            "min_posture": "contained",
            "mandatory_deny_read": ["~/.ssh"],
            "allowed_domains_cap": ["api.anthropic.com"],
            "allow_break_glass_devcontainer": false
        });
        let floor: EnterprisePostureFloor = serde_json::from_value(raw).unwrap();
        assert_eq!(floor.min_posture, IsolationPosture::Contained);
        assert!(!floor.require_strict_hooks);
        assert!(!floor.reject_degraded_isolation);
        assert!(floor.gated_tool_patterns.is_empty());
    }

    #[test]
    fn signed_enterprise_bundle_covers_fail_closed_floor_fields() {
        let sk = SigningKey::from_bytes(&[9u8; 32]);
        let vk = sk.verifying_key();
        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Contained,
            mandatory_deny_read: vec!["~/.ssh".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
            require_strict_hooks: true,
            reject_degraded_isolation: true,
            gated_tool_patterns: vec!["WebFetch".into(), "mcp__.*".into()],
        };
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "acme".into(),
            floor,
            issued_at: 1_000,
            expires_at: 2_000,
            key_id: "k2".into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = sk.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        assert!(bundle.verify(&vk, 1_500).is_ok());

        // Tampering with any of the three fail-closed fields invalidates the signature.
        let mut t1 = bundle.clone();
        t1.floor.require_strict_hooks = false;
        assert!(t1.verify(&vk, 1_500).is_err());

        let mut t2 = bundle.clone();
        t2.floor.reject_degraded_isolation = false;
        assert!(t2.verify(&vk, 1_500).is_err());

        let mut t3 = bundle.clone();
        t3.floor.gated_tool_patterns.clear();
        assert!(t3.verify(&vk, 1_500).is_err());
    }
}
