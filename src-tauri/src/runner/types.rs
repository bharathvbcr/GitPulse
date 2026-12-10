//! The wire payloads of the `cmd_runner_*` commands, and the probe result the
//! registry stores.

use super::bundle::SnapshotReview;
use serde::{Deserialize, Serialize};

/// How a runner was added. Stored in `runners.json` and sent as `RunnerView.origin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    User,
    Provisioned,
}

/// Where a started session stands. Stored in `runners.json` and sent as
/// `RunnerSession.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Starting,
    Active,
    StopPending,
    Ended,
}

/// Where a task attempt runs: on this device, or on one of the user's runners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptTarget {
    #[default]
    Local,
    Runner,
}

/// The state of one probe check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    NotRun,
}

/// One line of a probe result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeCheck {
    pub id: String,
    pub status: CheckStatus,
    pub detail: String,
    pub required: bool,
}

/// What probing a runner found. `ready` is true only when every required check passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerProbe {
    /// RFC 3339.
    pub at: String,
    pub ready: bool,
    pub checks: Vec<ProbeCheck>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub free_bytes: Option<u64>,
}

/// `cmd_runner_status`: where remote runners stand on this machine, from local state only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerStatus {
    /// Always `"present"`.
    pub build: &'static str,
    /// True in Primary: remote runners require no sign-in or paywall.
    pub primary: bool,
    /// Problem reading `runners.json`, if any.
    pub problem: Option<String>,
    /// False on Windows: there is no `/usr/bin/ssh` contract there.
    pub platform_supported: bool,
    /// Whether SSH connection sharing is on.
    pub multiplexing: bool,
    /// Why multiplexing is off, when it is.
    pub multiplexing_note: Option<String>,
    /// Set while the cleanup/retry tick cannot read `runners.json`.
    pub kill_switch_problem: Option<String>,
}

/// One registered runner, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerView {
    pub id: String,
    pub alias: String,
    pub label: String,
    pub origin: Origin,
    /// RFC 3339.
    pub added_at: String,
    pub target: String,
    pub last_probe: Option<RunnerProbe>,
    /// RFC 3339.
    pub last_used_at: Option<String>,
    pub sessions: usize,
}

/// Advisory local preflight of an `~/.ssh/config` host alias (`cmd_runner_preflight_alias`).
///
/// Computed strictly from local `ssh -G` and `ssh-keygen -F` calls — never opens
/// a network connection, runs `ssh-keyscan`, or writes to `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerAliasPreflight {
    pub host: String,
    pub port: String,
    pub known_hosts_present: bool,
    pub scan_blocked_reason: Option<String>,
}

/// One tracked session on a runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerSession {
    pub id: String,
    pub runner_id: String,
    pub runner_label: String,
    pub repo_path: String,
    pub launcher: String,
    pub mode: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    pub head: String,
    pub state: SessionState,
    pub liveness: String,
    pub brought_back: bool,
    pub ungated: bool,
    pub run_id: Option<String>,
}

/// `cmd_runner_start`: the session and the terminal tab that is attached to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerStarted {
    pub session: RunnerSession,
    pub terminal: crate::terminal::TerminalSpawned,
}

/// `cmd_runner_stop`: what a stop found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StopOutcome {
    pub result: String,
    pub detail: String,
}

/// One provisioned Cloud VM entry shown in `Fleet -> Machines`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudVmView {
    pub id: String,
    pub alias: String,
    pub label: String,
    pub kind: String,
    pub resource_id: String,
    pub region: Option<String>,
    pub size: Option<String>,
    pub hourly_cost_cents: u64,
    pub hourly_cost_usd: String,
    pub idle_destroy_after_s: u64,
    pub live_sessions: usize,
    pub not_brought_back: usize,
    pub ungated: bool,
}

/// One check in the optional Cloud VMs preflight readiness report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudPreflightCheck {
    pub id: String,
    pub label: String,
    pub passed: bool,
    pub detail: String,
    pub hint: Option<String>,
}

/// Structured preflight readiness report for optional BYOK AWS Cloud VMs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudPreflight {
    pub ready: bool,
    pub helper_path: Option<String>,
    pub checks: Vec<CloudPreflightCheck>,
}

/// Explicit monthly budget status and provisioned Cloud VMs (`cmd_provision_status` / `cmd_provision_budget_set`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvisionBudgetView {
    pub cap_set: bool,
    pub monthly_cap_cents: u64,
    pub current_spend_cents: u64,
    pub remaining_cents: u64,
    pub vms: Vec<CloudVmView>,
    pub preflight: CloudPreflight,
}

/// Outcome of `cmd_provision_teardown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeardownOutcome {
    pub runner_id: String,
    pub resource_id: String,
    pub result: String,
    pub detail: String,
}

/// What the periodic cleanup/retry tick returns.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    pub stopped: usize,
    pub pending: usize,
    pub unusable: Option<String>,
}

/// Result of bringing remote runner work back into a local quarantine ref.
pub type RunnerBringBackReview = SnapshotReview;

/// Outcome of a consent-gated remote Linux helper bootstrap (`waylode-ptyd` or `devmap`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapOutcome {
    pub tool: super::transport::remote_ops::BootstrapTool,
    pub target_triple: String,
    pub remote_binary_path: String,
    pub expected_sha256: String,
    pub fallback: super::transport::remote_ops::BootstrapFallback,
}

/// Outcome of a mid-session incremental sync (`collect.v1.sh peek` and optional
/// incremental delta fetch into `refs/gitpulse/quarantine/`).
#[derive(Debug, Clone, Serialize)]
pub struct IncrementalSyncResult {
    pub session_id: String,
    pub head: String,
    pub tree: String,
    pub changed: bool,
    pub checkpoint_ref: Option<String>,
    pub review: Option<SnapshotReview>,
}

/// One approval of a host or folder, as the list shows it (`cmd_runner_approval_*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalView {
    /// Names the record in `cmd_runner_approval_revoke` and `cmd_runner_approval_set_mac_signin`.
    pub id: String,
    pub runner_id: String,
    pub runner_label: String,
    /// `host` (plain shells) or `folder` (agents in `remote_path`).
    pub tier: super::approval::Tier,
    pub remote_path: String,
    /// RFC 3339.
    pub granted_at: String,
    /// RFC 3339.
    pub last_used_at: String,
    /// RFC 3339: when it ends if it is not used again.
    pub expires_at: String,
    /// `valid`, or `unverified` when the host's key and address could not be
    /// read just now, so nothing says the approval still holds.
    pub status: String,
    /// Whether Claude agents Waylode starts here get the Mac's Claude sign-in.
    pub use_mac_signin: bool,
    /// "uses your Mac's sign-in" while the switch is on and the approval holds,
    /// with the named account after it when it is one.
    pub mac_signin_label: Option<String>,
    /// The named sign-in account the switch hands over; `None` for the
    /// unnamed token, or while the switch is off.
    pub mac_signin_account: Option<String>,
}

/// A named sign-in account, as the approvals list shows it. Never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SigninAccountView {
    pub name: String,
    /// Whether its token is in the Keychain; `None` when the Keychain could
    /// not be asked.
    pub saved: Option<bool>,
}

/// An approval that was deleted because the host it named is no longer that host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EndedApproval {
    pub id: String,
    pub runner_id: String,
    pub remote_path: String,
    /// `expired`, `host_key_changed` or `target_changed`.
    pub reason: String,
}

/// `cmd_runner_approval_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalList {
    pub approvals: Vec<ApprovalView>,
    /// Approvals this call ended because the host changed or they expired.
    pub ended: Vec<EndedApproval>,
    /// Entries in the approvals folder that were not usable records.
    pub refused: usize,
    /// More approvals than are read at once: this is not all of them.
    pub truncated: bool,
    /// Whether the unnamed Mac sign-in token is saved in the Keychain; `None`
    /// when the Keychain could not be asked.
    pub mac_signin_token_saved: Option<bool>,
    /// The named sign-in accounts; `None` when their list could not be read,
    /// which is not the same as there being none.
    pub signin_accounts: Option<Vec<SigninAccountView>>,
}

/// One `~/.ssh/config` host entry returned by `cmd_runner_discover_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredSshHost {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub proxy_jump: Option<String>,
    pub registered: bool,
    pub registered_runner_id: Option<String>,
    pub registered_runner_label: Option<String>,
}

/// One Tailscale peer returned by `cmd_runner_discover_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredTailscalePeer {
    pub alias: String,
    pub hostname: String,
    pub dns_name: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub os: Option<String>,
    pub online: bool,
    pub registered: bool,
    pub registered_runner_id: Option<String>,
    pub registered_runner_label: Option<String>,
}

/// `cmd_runner_discover_hosts`: Include-aware SSH config hosts and read-only Tailscale peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredHosts {
    pub ssh_hosts: Vec<DiscoveredSshHost>,
    pub ssh_truncated: bool,
    pub tailscale_available: bool,
    pub tailscale_note: Option<String>,
    pub tailscale_peers: Vec<DiscoveredTailscalePeer>,
}
