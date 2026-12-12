//! Canonical wire types for Waylode's unified control plane (`GPTF` v1).
//!
//! All field names and enum tags are frozen across:
//! - `src-tauri/crates/waylode-protocol` (Rust desktop, daemon, iOS/Android UniFFI)
//! - `gitpulse-relay` (Go outer frame & wake push routing)
//! - `packages/waylode-core` & `apps/mobile` (TypeScript)
//!
//! Security invariants enforced at the type level (Opus review):
//! - `ApprovalDecisionKind` is strictly `allow_once | deny | deny_and_interrupt`
//!   — NEVER `updatedInput` or `updatedPermissions` (P0-4).
//! - `SignedApprovalDecision` uses `#[serde(deny_unknown_fields)]` so smuggling
//!   extra keys fails closed at deserialization.
//! - `DeviceCertificate` enforces `<= 30 day` TTL and binds optional hardware
//!   P-256 `approval_pub_p256` alongside Ed25519 + X25519 keys (M2, R3).
//! - `SignedRevocationList` enforces a monotonic `version` signed by Account
//!   `IdentityKey` (R3).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current `GPTF` outer tunnel frame protocol version.
pub const GPTF_VERSION: u8 = 1;

/// Maximum `DeviceCertificate` lifetime: 30 days in seconds (Opus R3/M2).
pub const MAX_CERT_TTL_SECS: i64 = 30 * 24 * 60 * 60;

/// Maximum clock skew tolerated when validating `created_at` / `issued_at` timestamps.
pub const CLOCK_SKEW_SECS: i64 = 300;

/// Maximum `GPTF` outer frame ciphertext payload for `control` and `approval` frames (64 KiB).
pub const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;

/// Maximum `GPTF` outer frame ciphertext payload for `pty` frames (16 KiB).
pub const MAX_PTY_FRAME_BYTES: usize = 16 * 1024;

/// Maximum `GPTF` outer frame ciphertext payload for `workspace` stream frames (64 KiB).
pub const MAX_WORKSPACE_FRAME_BYTES: usize = 64 * 1024;

/// Maximum raw payload bytes carried in a single [`WorkspaceStreamChunk`] before
/// base64 encoding and JSON framing, ensuring every serialized chunk stays well
/// below `MAX_TUNNEL_PLAINTEXT_BYTES` (65,500 B) and `MAX_WORKSPACE_FRAME_BYTES` (64 KiB).
pub const MAX_WORKSPACE_CHUNK_RAW_BYTES: usize = 36 * 1024;

/// Maximum total size of an encrypted `preview_ct` blob for APNs/FCM NSE wake pushes (2 KiB, Opus R8).
pub const MAX_PREVIEW_CT_BYTES: usize = 2048;

/// Maximum serialized byte budget for a single session's [`WorkspaceSummary`] (4 KiB).
pub const MAX_WORKSPACE_SUMMARY_BYTES: usize = 4 * 1024;

/// Maximum number of top modified file summaries carried in a [`WorkspaceSummary`].
pub const MAX_WORKSPACE_TOP_FILES: usize = 12;

/// Maximum number of impacted files or affected tests carried in a compact [`BlastRadiusSummary`].
pub const MAX_BLAST_RADIUS_ITEMS: usize = 8;

/// Maximum serialized byte budget for a [`SessionDiffResp`] payload (48 KiB, safely under [`MAX_CONTROL_FRAME_BYTES`]).
pub const MAX_SESSION_DIFF_RESP_BYTES: usize = 48 * 1024;

/// Maximum plaintext byte budget for an [`ControlPlaneEvent::InboxSnapshot`] frame (60 KiB, leaving headroom for Noise AEAD overhead within [`MAX_CONTROL_FRAME_BYTES`]).
pub const MAX_INBOX_SNAPSHOT_PLAINTEXT_BYTES: usize = 60 * 1024;

/// Traffic class carried by an opaque `GPTF` v1 [`OuterFrame`].
///
/// Visible to `gitpulse-relay` strictly for ring-buffer retention and rate-limiting:
/// `pty` frames are never buffered; `control`, `approval`, and `workspace` frames
/// may be buffered in memory with bounded TTL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FrameClass {
    /// Control-plane state snapshots, deltas, steering, and revocations.
    Control,
    /// Approval ticket announcements, signed decisions, and resolution outcomes.
    Approval,
    /// Lossy terminal screen/input frames (never buffered in relay ring).
    Pty,
    /// Resumable, chunked workspace inspection payloads (large diffs, DevMap impact).
    Workspace,
}

/// Zero-knowledge `GPTF` v1 outer routing envelope visible to `gitpulse-relay`.
///
/// Carries zero repository names, paths, commands, or diffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct OuterFrame {
    /// Protocol version (`1`).
    pub v: u8,
    /// Unique frame identifier (UUID / ULID).
    pub frame_id: String,
    /// Stream identifier formatted as `"<host_device_id>:<host_epoch>"`.
    pub stream_id: String,
    /// Per-epoch monotonic sequence number assigned by the sender.
    pub seq: u64,
    /// Sender device identifier.
    pub from_device: String,
    /// Recipient device identifiers (empty means broadcast to account peer devices).
    #[serde(default)]
    pub to_devices: Vec<String>,
    /// Relay memory retention TTL in seconds (`0` for non-buffered frames such as `pty`).
    pub ttl_sec: u32,
    /// Frame class (`control`, `approval`, or `pty`).
    pub class: FrameClass,
    /// Standard base64-encoded Noise `IK` handshake or transport ciphertext.
    pub ciphertext_b64: String,
}

/// Metadata-free APNs/FCM wake push descriptor emitted by host to relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WakePushFrame {
    /// Protocol version (`1`).
    pub v: u8,
    /// Generic wake kind (`"approval"` or `"attention"`).
    pub kind: WakePushKind,
    /// Host device identifier that originated the wake.
    pub host_device: String,
    /// Stream sequence number on the host's current epoch.
    pub stream_seq: u64,
    /// Unix epoch seconds after which the wake is stale.
    pub expires_at: i64,
    /// Optional `<= 2 KiB` sealed preview blob (`seal_preview`), standard base64.
    /// Never contains full command bodies (Opus R8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_ct_b64: Option<String>,
}

/// Generic wake notification kind visible to APNs/FCM (zero metadata leakage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WakePushKind {
    /// A pending tool approval ticket requires attention.
    Approval,
    /// General agent attention / steering notification.
    Attention,
}

/// Per-session runtime approval channel (Opus §4: never a static per-harness table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChannel {
    /// Universal presence-gated `PermissionRequest` bridge (Claude Code).
    PresenceGatedHook,
    /// Codex Tier 1 `codex app-server` item-bound approvals (no hook timeout).
    CodexAppServer,
    /// Codex Tier 2 TUI `PermissionRequest` hook (user-trusted natively).
    CodexTuiHook,
    /// Manvi policy engine authority (single-use hash-bound grants).
    ManviPolicy,
    /// Native terminal/IDE only — remote approval disabled (e.g. Antigravity `<= 2.32.1`).
    NativeOnly,
    /// Hosted CLI PTY where human types after explicit step-up consent.
    PtyHuman,
    /// Observe-only session with no remote approval or steering path.
    ObserveOnly,
}

/// Concrete host-side channel used to interrupt or stop a session remotely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StopChannel {
    /// Codex `codex app-server` `turn/interrupt` RPC.
    CodexTurnInterrupt,
    /// Mavi hosted session `interrupt` / `stop` control stream.
    MaviControl,
    /// No desktop control handle available (observe-only or ungated external session).
    Unsupported,
}

/// Runtime capability matrix advertised per session (Opus §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct CapabilitySet {
    /// Harness identifier (`"claude"`, `"agy"`, `"codex"`, `"manvi"`, etc.).
    pub harness: String,
    /// Active runtime approval channel for this session.
    pub approval_channel: ApprovalChannel,
    /// True when mobile can submit cryptographically signed `ApprovalDecisionKind`s.
    pub supports_remote_approval: bool,
    /// True when active steering messages can be delivered mid-session.
    pub supports_active_steering: bool,
    /// True when an idle session can be woken remotely without manual user action.
    pub supports_idle_wake: bool,
    /// True when tool calls are NOT gated by remote/Manvi approval (MUST render `"ungated"` badge on mobile, e.g. Antigravity).
    pub ungated: bool,
    /// Steering queue TTL in seconds when steering is queued for next turn (e.g. `7200` for idle Antigravity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_steering_ttl_sec: Option<u32>,
    /// True ONLY when Desktop has granted time-boxed `pty.input` RCE consent (Opus P0-7; default false).
    #[serde(default)]
    pub pty_input_enabled: bool,
    /// True when desktop has a control handle capable of remotely interrupting or stopping this session.
    #[serde(default)]
    pub supports_remote_stop: bool,
    /// Optional remote stop channel indicator so mobile renders honest stop availability per session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_channel: Option<StopChannel>,
}

/// Circuit-breaker status advertised for a session's observed spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SpendBreakerState {
    /// Observed spend is safely below configured caps (or breakers are disarmed).
    Ok,
    /// Observed spend is approaching a configured session or daily cap.
    Warning,
    /// Observed session spend reached or exceeded the configured per-session cap.
    TrippedSession,
    /// Observed daily spend reached or exceeded the configured daily cap.
    TrippedDaily,
}

/// Optional per-session spend, token usage, and circuit-breaker telemetry carried in [`SessionSnapshot`].
///
/// Monetary figures use integer nano-USD (`USD * 1e9`) for lossless, canonical wire serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionSpendSnapshot {
    /// Cumulative session cost in nano-USD (`USD * 1e9`).
    pub cost_nano_usd: u64,
    /// Cumulative input tokens recorded for this session.
    pub input_tokens: u64,
    /// Cumulative output tokens recorded for this session.
    pub output_tokens: u64,
    /// Cumulative prompt-cache read tokens recorded for this session.
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Cumulative prompt-cache creation/write tokens recorded for this session.
    #[serde(default)]
    pub cache_creation_tokens: u64,
    /// Cumulative host/repository daily cost in nano-USD (`USD * 1e9`).
    pub daily_cost_nano_usd: u64,
    /// Configured daily cap in nano-USD when armed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_cap_nano_usd: Option<u64>,
    /// Configured per-session cap in nano-USD when armed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cap_nano_usd: Option<u64>,
    /// Derived circuit-breaker status (`ok`, `warning`, `tripped_session`, `tripped_daily`).
    pub breaker_state: SpendBreakerState,
    /// Optional human-readable breaker detail when warning or tripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breaker_reason: Option<String>,
    /// Optional primary model identifier observed for this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Active sub-agent or swarm worker summary promoted from `alerts::bridge` into session snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SubagentSummary {
    /// Unique sub-agent identifier (`agent_id` from hook/bridge).
    pub agent_id: String,
    /// Parent session key or provider session identifier.
    pub parent_session_id: String,
    /// Sub-agent kind/role (`"claude"`, `"agy"`, `"worker"`, etc.).
    pub kind: String,
    /// Current observed status (`"running"`, `"waiting"`, `"idle"`, `"needs_you"`, `"error"`, `"completed"`).
    pub status: String,
    /// Human-readable short label or task title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Unix epoch milliseconds when the sub-agent was first observed.
    pub started_at_ms: i64,
    /// Unix epoch milliseconds of the last observed event.
    pub updated_at_ms: i64,
    /// Whether this sub-agent's attention stream is actively observed by host probes.
    /// `Some(false)` indicates unobserved sub-agent attention (surfaces in the `"gaps"` filter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_observed: Option<bool>,
}

/// Compact summary of a single dirty file in a session's working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceFileSummary {
    /// Repository-relative POSIX path.
    pub path: String,
    /// Short Git status code (e.g. `"M"`, `"A"`, `"D"`, `"??"`).
    pub status_code: String,
    /// Added line count.
    #[serde(default)]
    pub additions: u32,
    /// Deleted line count.
    #[serde(default)]
    pub deletions: u32,
    /// True when the file has staged changes in the index.
    #[serde(default)]
    pub staged: bool,
}

/// Compact DevMap blast-radius summary carried inside [`WorkspaceSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct BlastRadiusSummary {
    /// Primary modified symbol or module analyzed for blast radius.
    pub target_symbol: String,
    /// Bounded list of impacted repository-relative file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impacted_files: Vec<String>,
    /// Number of direct callers referencing `target_symbol`.
    #[serde(default)]
    pub direct_callers: u32,
    /// Bounded list of affected test identifiers or paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_tests: Vec<String>,
    /// Count of changed lines not attributed to a known symbol.
    #[serde(default)]
    pub unattributed_count: u32,
    /// True when the graph walk did not complete.
    #[serde(default)]
    pub walk_incomplete: bool,
    /// True when results were truncated to stay within budget.
    #[serde(default)]
    pub truncated: bool,
}

/// Strictly size-bounded workspace diff & blast-radius summary carried in [`SessionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceSummary {
    /// Total dirty files measured in the worktree.
    pub total_dirty_files: u32,
    /// Number of files with staged changes.
    #[serde(default)]
    pub staged_files: u32,
    /// Number of files with unstaged tracked modifications.
    #[serde(default)]
    pub unstaged_files: u32,
    /// Number of untracked files.
    #[serde(default)]
    pub untracked_files: u32,
    /// Bounded top modified file paths (sorted by churn/priority).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_files: Vec<WorkspaceFileSummary>,
    /// True when `top_files` or nested fields were trimmed to enforce the per-session byte budget.
    #[serde(default)]
    pub truncated: bool,
    /// Optional compact DevMap blast-radius summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_radius: Option<BlastRadiusSummary>,
}

impl WorkspaceSummary {
    /// Enforces the strict per-session byte budget (`<= max_bytes`, default [`MAX_WORKSPACE_SUMMARY_BYTES`]).
    ///
    /// Progressively trims `top_files`, `blast_radius` lists, and long paths so a single session
    /// can never bloat [`ControlPlaneEvent::InboxSnapshot`] past [`MAX_CONTROL_FRAME_BYTES`].
    pub fn enforce_budget(&mut self, max_bytes: usize) {
        const MAX_PATH_BYTES: usize = 160;
        const MAX_SYMBOL_BYTES: usize = 128;

        if self.top_files.len() > MAX_WORKSPACE_TOP_FILES {
            self.top_files.truncate(MAX_WORKSPACE_TOP_FILES);
            self.truncated = true;
        }
        for file in &mut self.top_files {
            if truncate_utf8_in_place(&mut file.path, MAX_PATH_BYTES) {
                self.truncated = true;
            }
        }
        if let Some(br) = &mut self.blast_radius {
            if truncate_utf8_in_place(&mut br.target_symbol, MAX_SYMBOL_BYTES) {
                br.truncated = true;
                self.truncated = true;
            }
            if br.impacted_files.len() > MAX_BLAST_RADIUS_ITEMS {
                br.impacted_files.truncate(MAX_BLAST_RADIUS_ITEMS);
                br.truncated = true;
                self.truncated = true;
            }
            for p in &mut br.impacted_files {
                if truncate_utf8_in_place(p, MAX_PATH_BYTES) {
                    br.truncated = true;
                    self.truncated = true;
                }
            }
            if br.affected_tests.len() > MAX_BLAST_RADIUS_ITEMS {
                br.affected_tests.truncate(MAX_BLAST_RADIUS_ITEMS);
                br.truncated = true;
                self.truncated = true;
            }
            for t in &mut br.affected_tests {
                if truncate_utf8_in_place(t, MAX_PATH_BYTES) {
                    br.truncated = true;
                    self.truncated = true;
                }
            }
        }

        // Iteratively shed detail until serialized JSON fits within `max_bytes`.
        while serde_json::to_vec(self)
            .map(|b| b.len() > max_bytes)
            .unwrap_or(true)
        {
            if !self.top_files.is_empty() {
                self.top_files.pop();
                self.truncated = true;
                continue;
            }
            if let Some(br) = &mut self.blast_radius {
                if !br.affected_tests.is_empty() {
                    br.affected_tests.pop();
                    br.truncated = true;
                    self.truncated = true;
                    continue;
                }
                if !br.impacted_files.is_empty() {
                    br.impacted_files.pop();
                    br.truncated = true;
                    self.truncated = true;
                    continue;
                }
                self.blast_radius = None;
                self.truncated = true;
                continue;
            }
            break;
        }
    }
}

fn truncate_utf8_in_place(s: &mut String, max_bytes: usize) -> bool {
    if s.len() <= max_bytes {
        return false;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    true
}

/// Bounds `workspace_summary` payloads across a list of [`SessionSnapshot`]s so that the
/// resulting [`ControlPlaneEvent::InboxSnapshot`] never exceeds [`MAX_INBOX_SNAPSHOT_PLAINTEXT_BYTES`].
pub fn bound_inbox_snapshot_sessions(sessions: &mut [SessionSnapshot]) {
    if sessions.is_empty() {
        return;
    }
    let per_session_budget = (MAX_INBOX_SNAPSHOT_PLAINTEXT_BYTES / 2 / sessions.len())
        .clamp(256, MAX_WORKSPACE_SUMMARY_BYTES);
    for session in sessions.iter_mut() {
        if let Some(summary) = &mut session.workspace_summary {
            summary.enforce_budget(per_session_budget);
        }
    }
    // Final pass: if total serialized sessions still exceed the snapshot plaintext budget,
    // strip `top_files` and `blast_radius` from summaries while keeping counts intact.
    let exceeds = |items: &[SessionSnapshot]| {
        serde_json::to_vec(items)
            .map(|b| b.len() > MAX_INBOX_SNAPSHOT_PLAINTEXT_BYTES)
            .unwrap_or(true)
    };
    if exceeds(sessions) {
        for session in sessions.iter_mut() {
            if let Some(summary) = &mut session.workspace_summary {
                if !summary.top_files.is_empty() || summary.blast_radius.is_some() {
                    summary.top_files.clear();
                    summary.blast_radius = None;
                    summary.truncated = true;
                }
            }
        }
    }
    if exceeds(sessions) {
        for session in sessions.iter_mut() {
            session.workspace_summary = None;
        }
    }
}

/// Wire summary of an agent session in `inbox_snapshot` / `session_delta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionSnapshot {
    /// Stable Waylode session key.
    pub session_key: String,
    /// Absolute repository root path on the host.
    pub repo_path: String,
    /// Disambiguated display label for the repository.
    pub repo_label: String,
    /// Active worktree path for this session.
    pub worktree_path: String,
    /// Current branch name, or `None` when detached/unread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Harness identifier (`"claude"`, `"agy"`, `"codex"`, `"manvi"`, ...).
    pub harness: String,
    /// Session title or checkout slug.
    pub title: String,
    /// Presence state (`"live"`, `"exited"`, `"on-disk"`, `"missing"`).
    pub presence: String,
    /// True when the agent reported full turn-idle (`NO_TOOL_CALL` / idle).
    #[serde(default)]
    pub fully_idle: bool,
    /// Provider-native session UUID when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    /// Primary standing attention reason (`"needs-you"`, `"error"`, `"idle-waiting"`, etc.), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// Short human-readable attention detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_detail: Option<String>,
    /// Runtime per-session capabilities (never static per harness).
    pub capabilities: CapabilitySet,
    /// Active sub-agents / swarm workers nested under this session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_subagents: Vec<SubagentSummary>,
    /// Currently open approval ticket IDs belonging to this session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_approval_ids: Vec<String>,
    /// Dirty file count if measured (`None` = unmeasured, never treated as 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_files: Option<u32>,
    /// Strictly size-bounded workspace diff & blast-radius summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_summary: Option<WorkspaceSummary>,
    /// Optional observed spend, token totals, and circuit-breaker status for this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<SessionSpendSnapshot>,
    /// Unix epoch milliseconds of the snapshot/update.
    pub updated_at_ms: i64,
}

/// Pending tool approval ticket emitted by `ApprovalBroker`.
///
/// Keyed and deduplicated by `(session_id, input_sha256)` — Claude's
/// `PermissionRequest` payload omits `tool_use_id` (Opus P0-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct ApprovalTicket {
    /// Unique ticket identifier minted by the host `ApprovalBroker`.
    pub ticket_id: String,
    /// Host device identifier that owns the pending hook/approval.
    pub host_id: String,
    /// Session identifier (Waylode session key or provider session id).
    pub session_id: String,
    /// Canonical deduplication key formatted as `"<session_id>:<input_sha256>"` (Opus P0-2).
    pub dedup_key: String,
    /// Harness identifier (`"claude"`, `"codex"`, `"manvi"`).
    pub harness: String,
    /// Approval channel that originated this ticket.
    pub channel: ApprovalChannel,
    /// Tool name requested by the agent (e.g. `"Bash"`, `"Edit"`).
    pub tool_name: String,
    /// Full unredacted tool input JSON rendered natively before signing (Opus P0-5/M1).
    pub tool_input: Value,
    /// Working directory in which the tool executes.
    pub cwd: String,
    /// Lowercase hex SHA-256 of canonical `{"cwd","tool_input","tool_name"}`.
    pub input_sha256: String,
    /// Short human-readable summary for list views (NOT what is signed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Repository display label when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_label: Option<String>,
    /// Unix epoch seconds when the ticket was created.
    pub issued_at: i64,
    /// Unix epoch seconds when the ticket expires.
    pub expires_at: i64,
}

/// Minimal approval verdict vocabulary permitted from mobile (Opus P0-4).
///
/// STRICTLY `allow_once | deny | deny_and_interrupt` — NEVER `updatedInput` or
/// `updatedPermissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionKind {
    /// Allow this exact canonical tool invocation once.
    AllowOnce,
    /// Deny this tool invocation and let the agent continue.
    Deny,
    /// Deny this tool invocation and interrupt the current turn.
    DenyAndInterrupt,
}

impl ApprovalDecisionKind {
    /// Canonical lowercase snake_case wire representation used in signing bytes.
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::Deny => "deny",
            Self::DenyAndInterrupt => "deny_and_interrupt",
        }
    }
}

/// Cryptographically signed mobile approval verdict (Opus P0-4, P0-5, R2).
///
/// Uses `#[serde(deny_unknown_fields)]` so any attempt to inject `updatedInput`,
/// `updatedPermissions`, or unrecognized keys is rejected at deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignedApprovalDecision {
    /// Target host device identifier.
    pub host_id: String,
    /// Target approval ticket identifier.
    pub ticket_id: String,
    /// Lowercase hex SHA-256 of the rendered canonical tool invocation bytes.
    pub input_sha256: String,
    /// Strictly one of `allow_once`, `deny`, or `deny_and_interrupt`.
    pub decision: ApprovalDecisionKind,
    /// Fresh per-decision nonce to prevent replay across retries.
    pub nonce: String,
    /// Unix epoch seconds when the decision was signed.
    pub issued_at: i64,
    /// Unix epoch seconds after which the decision is no longer valid.
    pub expires_at: i64,
    /// Mobile signer device identifier (must match verified `DeviceCertificate`).
    pub device_id: String,
    /// True when the mobile device performed biometric step-up verification.
    #[serde(default)]
    pub step_up_confirmed: bool,
    /// Standard base64-encoded ASN.1 DER ECDSA-P256-SHA256 signature from hardware key.
    pub sig_p256_der_b64: String,
}

/// Terminal disposition of an [`ApprovalTicket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// Verdict was applied to the waiting hook/harness.
    Applied,
    /// Late mobile decision arrived after user returned, answered locally, or interrupted (Opus P0-1).
    NotApplied,
    /// Ticket expired before any decision arrived.
    Expired,
    /// Ticket cancelled (e.g., Esc/Ctrl-C closed hook socket or user returned to desk).
    Cancelled,
    /// Decision failed cryptographic, policy, or binding verification.
    Rejected,
    /// Signer device certificate was revoked.
    Revoked,
}

/// Event emitted when an approval ticket resolves or a late decision is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct ApprovalResolvedEvent {
    /// Ticket identifier.
    pub ticket_id: String,
    /// Host device identifier.
    pub host_id: String,
    /// Outcome disposition.
    pub outcome: ApprovalOutcome,
    /// Decision that was applied (when `outcome == Applied`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_decision: Option<ApprovalDecisionKind>,
    /// Device or `"desktop"` that resolved the ticket, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    /// Human-readable reason (e.g., `"user_returned_to_desk"`, `"hook_eof"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Unix epoch seconds when resolved.
    pub resolved_at: i64,
}

/// Expected steering delivery route computed by step 1 (`steering_preview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SteeringDeliveryMode {
    /// Delivered immediately into an active turn or `codex app-server` `turn/start`.
    Immediate,
    /// Queued in `agent_mailbox` for the next turn (honest `"Queued (next turn)"` for idle Antigravity).
    QueuedNextTurn,
    /// Delivered via idle-wake hook (`asyncRewake`) or headless resume after liveness check.
    WakeResume,
    /// Session cannot accept remote steering.
    Unsupported,
}

/// Step 1 of two-step confirm steering: ask the host how a steering message would route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SteeringPreviewReq {
    /// Client-generated correlation identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Proposed steering message text.
    pub text: String,
}

/// Host response to [`SteeringPreviewReq`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SteeringPreviewResp {
    /// Correlation identifier echoing [`SteeringPreviewReq::request_id`].
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Concrete route string that [`SteeringConfirmReq::expect_route`] must echo.
    pub expect_route: String,
    /// Honest delivery mode classification.
    pub delivery_mode: SteeringDeliveryMode,
    /// Queue TTL in seconds when `delivery_mode == QueuedNextTurn` (e.g., `7200`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_ttl_sec: Option<u32>,
    /// Optional opaque preview confirmation token bound to `(session_key, expect_route, text)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
    /// Optional human-readable warning (e.g. `"Session is idle; message will wait until next turn."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Cryptographically signed mobile steering confirmation (Opus review #23).
///
/// Prevents a compromised JS/OTA layer from injecting steering text that the host
/// deposits as `HumanConfirmed` (which equals arbitrary execution in bypass/acceptEdits
/// modes). Mobile renders the exact UTF-8 steering `text` natively, computes
/// `text_sha256 = hex(sha256(text))`, prompts biometrics, and signs
/// `b"gitpulse-steering/v1\n" || canonical_json({expect_route, expires_at, host_id,
/// issued_at, nonce, request_id, session_key, text_sha256})` using the hardware P-256
/// approval key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignedSteeringConfirm {
    /// Target host device identifier.
    pub host_id: String,
    /// Target session key.
    pub session_key: String,
    /// Idempotent request identifier matching [`SteeringConfirmReq::request_id`].
    pub request_id: String,
    /// Expected route matching [`SteeringConfirmReq::expect_route`].
    pub expect_route: String,
    /// Lowercase 64-char hex SHA-256 of the exact UTF-8 steering `text`.
    pub text_sha256: String,
    /// Unix epoch seconds when the confirmation was signed.
    pub issued_at: i64,
    /// Unix epoch seconds after which the confirmation expires.
    pub expires_at: i64,
    /// Fresh per-confirmation nonce to prevent replay.
    pub nonce: String,
    /// Mobile signer device identifier (must match verified [`DeviceCertificate`]).
    pub device_id: String,
    /// Standard base64-encoded ASN.1 DER ECDSA-P256-SHA256 signature from hardware key.
    pub sig_p256_der_b64: String,
}

/// Step 2 of two-step confirm steering: commit the previewed steering delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SteeringConfirmReq {
    /// Idempotent client request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Expected route returned by [`SteeringPreviewResp::expect_route`].
    pub expect_route: String,
    /// Steering message text.
    pub text: String,
    /// Optional confirmation token returned by [`SteeringPreviewResp::confirm_token`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
    /// Hardware P-256 signed steering confirmation required before the host may
    /// deposit `text` with `HumanConfirmed` provenance (Opus review #23).
    /// Unverifiable or absent signatures MUST be refused or downgraded to untrusted framing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed: Option<SignedSteeringConfirm>,
}

/// Delivery status returned by [`SteeringConfirmResp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SteeringStatus {
    /// Delivered immediately to the target session.
    Delivered,
    /// Queued for the next turn (honest `"Queued"` state with TTL).
    Queued,
    /// Queued steering message expired before delivery.
    Expired,
    /// Delivery refused (route changed, session gone, or policy denied).
    Rejected,
}

/// Host response to [`SteeringConfirmReq`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SteeringConfirmResp {
    /// Echoed idempotent request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Resulting delivery status.
    pub status: SteeringStatus,
    /// Actual route taken, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_used: Option<String>,
    /// Unix epoch seconds when a `queued` message will expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Error or rejection reason when `status == Rejected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Unified diff hunks for a single changed file returned by [`SessionDiffResp`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct DiffHunkFile {
    /// Repository-relative POSIX path.
    pub path: String,
    /// Added line count.
    #[serde(default)]
    pub additions: u32,
    /// Deleted line count.
    #[serde(default)]
    pub deletions: u32,
    /// Unified diff text for this file (may be truncated to respect frame byte budgets).
    pub unified_diff: String,
    /// True when this file's diff was truncated to fit within the byte budget.
    #[serde(default)]
    pub truncated: bool,
}

/// Read-only on-demand request to fetch unified diff hunks for a session's worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionDiffReq {
    /// Client-generated correlation identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Optional single repository-relative file path to inspect. When `None`, fetches a bounded page of dirty files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// True to inspect staged (`--cached`) diff; false for unstaged worktree diff.
    #[serde(default)]
    pub staged: bool,
    /// True to ignore whitespace changes (`-w`).
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Zero-based file pagination offset when `file_path` is `None`.
    #[serde(default)]
    pub page_offset: u32,
    /// Optional client-requested maximum byte budget (clamped on host to [`MAX_SESSION_DIFF_RESP_BYTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
}

/// Host response to [`SessionDiffReq`] containing bounded read-only unified diff hunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionDiffResp {
    /// Correlation identifier echoing [`SessionDiffReq::request_id`].
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Bounded list of unified diff files for this request/page.
    #[serde(default)]
    pub files: Vec<DiffHunkFile>,
    /// Total dirty files available in the session worktree.
    #[serde(default)]
    pub total_files: u32,
    /// Echoed pagination offset.
    #[serde(default)]
    pub page_offset: u32,
    /// True when additional files remain beyond this page.
    #[serde(default)]
    pub has_more: bool,
    /// True when one or more diffs were truncated to stay under [`MAX_SESSION_DIFF_RESP_BYTES`].
    #[serde(default)]
    pub truncated: bool,
    /// Optional human-readable truncation reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_reason: Option<String>,
    /// Optional error string when the read-only diff could not be produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Standalone remote agent lifecycle action permitted without a pending approval ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleAction {
    /// Interrupt the agent's active turn while keeping the session alive.
    Interrupt,
    /// Stop/terminate the running agent process or runner session.
    Stop,
    /// Resume/wake a paused or idle session when supported by the harness.
    Resume,
}

impl AgentLifecycleAction {
    /// Canonical lowercase snake_case wire representation used in signing bytes.
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Stop => "stop",
            Self::Resume => "resume",
        }
    }
}

/// Hardware P-256 signed standalone agent lifecycle command.
///
/// Uses `#[serde(deny_unknown_fields)]` so smuggling extra keys fails closed at deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignedAgentLifecycle {
    /// Target host device identifier.
    pub host_id: String,
    /// Target session key.
    pub session_key: String,
    /// Idempotent client request identifier matching [`AgentLifecycleReq::request_id`].
    pub request_id: String,
    /// Requested lifecycle action (`interrupt`, `stop`, or `resume`).
    pub action: AgentLifecycleAction,
    /// Fresh per-request nonce to prevent replay.
    pub nonce: String,
    /// Unix epoch seconds when signed.
    pub issued_at: i64,
    /// Unix epoch seconds after which the signed request expires.
    pub expires_at: i64,
    /// Mobile signer device identifier (must match verified [`DeviceCertificate`]).
    pub device_id: String,
    /// Standard base64-encoded ASN.1 DER ECDSA-P256-SHA256 signature from hardware key.
    pub sig_p256_der_b64: String,
}

/// Hardware-signed request to interrupt, stop, or resume a host agent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct AgentLifecycleReq {
    /// Idempotent client request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Requested lifecycle action.
    pub action: AgentLifecycleAction,
    /// Mandatory hardware P-256 signature binding `(host_id, session_key, request_id, action)`.
    pub signed: SignedAgentLifecycle,
}

/// Result status of an [`AgentLifecycleReq`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentLifecycleStatus {
    /// Lifecycle action was applied on the host.
    Applied,
    /// Target session harness does not support this lifecycle action (e.g. idle resume on Antigravity).
    Unsupported,
    /// Target session was not found or already exited.
    NotFound,
    /// Request failed cryptographic, revocation, replay, or policy verification.
    Rejected,
}

/// Host response to [`AgentLifecycleReq`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct AgentLifecycleResp {
    /// Echoed idempotent request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Echoed lifecycle action.
    pub action: AgentLifecycleAction,
    /// Resulting execution status.
    pub status: AgentLifecycleStatus,
    /// Updated session presence state after applying the action, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<String>,
    /// Updated `fully_idle` flag after applying the action, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fully_idle: Option<bool>,
    /// Human-readable confirmation or error reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Unix epoch milliseconds when the host completed the lifecycle request.
    pub updated_at_ms: i64,
}

/// Requested standalone stop action for a remote controllable session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionStopMode {
    /// Cancel only the currently running turn while leaving the session alive.
    InterruptTurn,
    /// Stop/terminate the agent session completely.
    StopSession,
}

impl SessionStopMode {
    /// Canonical lowercase snake_case wire representation used in signing bytes.
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::InterruptTurn => "interrupt_turn",
            Self::StopSession => "stop_session",
        }
    }
}

/// Cryptographically signed mobile session stop envelope.
///
/// Uses `#[serde(deny_unknown_fields)]` so smuggling extra keys fails closed at
/// deserialization. Signed by the mobile hardware P-256 key over
/// `b"gitpulse-session-stop/v1\n" || canonical_json({expires_at, host_id,
/// issued_at, mode, nonce, request_id, session_key})`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignedSessionStop {
    /// Target host device identifier.
    pub host_id: String,
    /// Target session key.
    pub session_key: String,
    /// Idempotent request identifier matching [`SessionStopReq::request_id`].
    pub request_id: String,
    /// Stop action (`interrupt_turn` or `stop_session`).
    pub mode: SessionStopMode,
    /// Fresh single-use nonce to prevent replay across retries.
    pub nonce: String,
    /// Unix epoch seconds when the stop request was signed.
    pub issued_at: i64,
    /// Unix epoch seconds after which the stop request expires.
    pub expires_at: i64,
    /// Mobile signer device identifier (must match verified [`DeviceCertificate`]).
    pub device_id: String,
    /// Standard base64-encoded ASN.1 DER ECDSA-P256-SHA256 signature from hardware key.
    pub sig_p256_der_b64: String,
}

/// Standalone remote stop/interrupt request sent from mobile to host without
/// requiring an open approval ticket or Desktop `pty.input` consent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionStopReq {
    /// Client-generated idempotent request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Requested stop mode (`interrupt_turn` or `stop_session`).
    pub mode: SessionStopMode,
    /// Hardware P-256 signed stop envelope. Absent or invalid envelopes fail closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed: Option<SignedSessionStop>,
}

/// Disposition returned by the host for a [`SessionStopReq`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionStopOutcome {
    /// In-flight turn was interrupted.
    Interrupted,
    /// Agent session was stopped.
    Stopped,
    /// Session was already idle or exited when the stop arrived.
    AlreadyIdle,
    /// Host has no control handle for this session (observe-only or ungated).
    Unsupported,
    /// Request failed cryptographic, binding, freshness, or replay verification.
    Rejected,
    /// Signer device certificate was revoked.
    Revoked,
}

/// Host acknowledgment emitted in response to [`SessionStopReq`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SessionStopAck {
    /// Echoed request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Requested stop mode.
    pub mode: SessionStopMode,
    /// Resulting stop outcome.
    pub outcome: SessionStopOutcome,
    /// Optional human-readable detail or rejection reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Unix epoch seconds when the host resolved the request.
    pub resolved_at: i64,
}

/// Device category enrolled in a [`DeviceCertificate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// Desktop / headless host running `wayloded --relay`.
    Desktop,
    /// Mobile companion app (iOS / Android) carrying hardware P-256 approval key.
    Mobile,
}

/// Short-lived (`<= 30 day`) Account IdentityKey-signed device certificate (Opus M2, R3).
///
/// Binds `device_id`, `ed25519_pub` (relay HTTP/WS auth + preview signing),
/// `x25519_pub` (Noise `IK` static key + NSE `preview_ct` decryption), and
/// optional hardware `approval_pub_p256` (Secure Enclave / StrongBox P-256 key
/// used exclusively for `SignedApprovalDecision`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct DeviceCertificate {
    /// Certificate schema version (`2` supports optional P-256 approval key).
    pub version: u8,
    /// Stable device identifier.
    pub device_id: String,
    /// Device kind (`desktop` or `mobile`).
    pub kind: DeviceKind,
    /// Human-readable device name (`<= 128` bytes, no control chars).
    pub name: String,
    /// Base64-encoded 32-byte Ed25519 public key.
    pub ed25519_pub_b64: String,
    /// Base64-encoded 32-byte X25519 static public key (Noise `IK` pinned key).
    pub x25519_pub_b64: String,
    /// Optional base64-encoded SEC1 (33B compressed or 65B uncompressed) NIST P-256
    /// public key for hardware-backed approval signing (REQUIRED for mobile approvers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_pub_p256_b64: Option<String>,
    /// Unix epoch seconds when issued.
    pub created_at: i64,
    /// Unix epoch seconds when expired (`expires_at - created_at <= 30 days`).
    pub expires_at: i64,
    /// Base64-encoded 64-byte Ed25519 signature by the Account `IdentityKey`.
    pub identity_sig_b64: String,
}

/// Monotonic Account IdentityKey-signed device revocation list (Opus R3).
///
/// Prevents a compromised relay from hiding device revocations. Hosts cache the
/// latest verified list and bypass remote approval holds if it becomes stale past
/// `expires_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SignedRevocationList {
    /// Strictly monotonic revocation list version (rollback rejected).
    pub version: u64,
    /// Unix epoch seconds when issued.
    pub issued_at: i64,
    /// Unix epoch seconds after which hosts MUST refresh or fail closed (bypass remote holds).
    pub expires_at: i64,
    /// Sorted unique list of revoked `device_id` values.
    #[serde(default)]
    pub revoked_device_ids: Vec<String>,
    /// Base64-encoded 64-byte Ed25519 signature by the Account `IdentityKey`.
    pub identity_sig_b64: String,
}

// ---------------------------------------------------------------------------
// Workspace Stream & Transaction Broker wire types (`FrameClass::Workspace`)
// ---------------------------------------------------------------------------

// `DiffHunkFile` and `BlastRadiusSummary` (defined above for `SessionDiffResp` /
// `WorkspaceSummary`) are reused by the workspace stream payloads below.

/// Payload category transferred over a resumable [`FrameClass::Workspace`] stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStreamKind {
    /// Uncommitted unified diffs only.
    Diff,
    /// DevMap blast-radius summary only.
    BlastRadius,
    /// Combined uncommitted diffs and DevMap blast-radius summary.
    WorkspaceBundle,
}

/// Complete JSON payload carried across one or more [`WorkspaceStreamChunk`] frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceInspectionPayload {
    /// Target session key on the host.
    pub session_key: String,
    /// Absolute repository path on the host desktop.
    pub repo_path: String,
    /// Current branch name, if on a branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Dirty file count measured on the host.
    pub dirty_files: u32,
    /// Full list of uncommitted file diffs.
    #[serde(default)]
    pub diff_files: Vec<DiffHunkFile>,
    /// Optional DevMap blast-radius summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_radius: Option<BlastRadiusSummary>,
    /// Unix epoch milliseconds when inspected on the host.
    pub generated_at_ms: i64,
}

/// Client request to stream workspace diff / DevMap impact payloads from the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceInspectReq {
    /// Client-generated correlation identifier.
    pub request_id: String,
    /// Target session key on the host.
    pub session_key: String,
    /// Requested payload kind.
    pub kind: WorkspaceStreamKind,
    /// Optional prior stream ID when resuming an interrupted chunked transfer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_stream_id: Option<String>,
    /// Optional last successfully received 0-based chunk index to resume after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_after_chunk: Option<u32>,
}

/// Single chunk of a resumable [`FrameClass::Workspace`] payload transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceStreamChunk {
    /// Unique stream identifier minted by the host for this transfer.
    pub stream_id: String,
    /// Correlation identifier echoing [`WorkspaceInspectReq::request_id`].
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Payload kind carried by this stream.
    pub kind: WorkspaceStreamKind,
    /// Zero-based chunk index (`0..total_chunks`).
    pub chunk_index: u32,
    /// Total number of chunks in this stream (`>= 1`).
    pub total_chunks: u32,
    /// Total uncompressed UTF-8 JSON byte length of the full payload.
    pub total_bytes: u64,
    /// Lowercase 64-char hex SHA-256 of the full reassembled payload bytes.
    pub payload_sha256: String,
    /// Lowercase 64-char hex SHA-256 of this chunk's raw bytes.
    pub chunk_sha256: String,
    /// Standard base64-encoded chunk bytes (`<= MAX_WORKSPACE_CHUNK_RAW_BYTES` raw).
    pub data_b64: String,
}

/// Client acknowledgement for received [`WorkspaceStreamChunk`] progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceStreamAck {
    /// Stream identifier being acknowledged.
    pub stream_id: String,
    /// Correlation identifier.
    pub request_id: String,
    /// Highest contiguous 0-based chunk index received and verified.
    pub last_chunk_index: u32,
    /// True once all chunks have been reassembled and `payload_sha256` verified.
    pub complete: bool,
}

/// Named host workspace recipe combining agent lifecycle and Git mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceRecipeKind {
    /// Stop the running agent, stash uncommitted edits, and verify clean worktree.
    SafeStopAndStash,
    /// Stage all changes, commit with message, and switch to target branch.
    CommitAndSwitchBranch,
    /// Stash uncommitted edits and switch to target branch.
    StashAndSwitchBranch,
    /// Stop the running agent without modifying Git state.
    AgentStop,
    /// Restart the agent session cleanly on the host.
    AgentRestart,
}

impl WorkspaceRecipeKind {
    /// Canonical lowercase snake_case wire representation used in plan hashing.
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::SafeStopAndStash => "safe_stop_and_stash",
            Self::CommitAndSwitchBranch => "commit_and_switch_branch",
            Self::StashAndSwitchBranch => "stash_and_switch_branch",
            Self::AgentStop => "agent_stop",
            Self::AgentRestart => "agent_restart",
        }
    }
}

/// Individual atomic step inside a host workspace transaction plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStepKind {
    /// Stop active coding-agent / runner session.
    AgentStop,
    /// Restart coding-agent / runner session.
    AgentRestart,
    /// Stage all tracked and untracked worktree changes.
    GitStageAll,
    /// Create a Git commit with the requested message.
    GitCommit,
    /// Save worktree changes to the Git stash stack.
    GitStashSave,
    /// Switch to (or create and switch to) the target Git branch.
    GitCheckoutBranch,
    /// Verify the Git worktree has zero dirty files remaining.
    GitVerifyClean,
}

impl WorkspaceStepKind {
    /// Canonical lowercase snake_case wire representation used in plan hashing.
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::AgentStop => "agent_stop",
            Self::AgentRestart => "agent_restart",
            Self::GitStageAll => "git_stage_all",
            Self::GitCommit => "git_commit",
            Self::GitStashSave => "git_stash_save",
            Self::GitCheckoutBranch => "git_checkout_branch",
            Self::GitVerifyClean => "git_verify_clean",
        }
    }
}

/// Single step in a dry-run [`WorkspaceTxPlan`] shown to the user before biometric signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspacePlannedStep {
    /// Zero-based execution order index.
    pub step_index: u32,
    /// Step action kind.
    pub kind: WorkspaceStepKind,
    /// Short human-readable title.
    pub label: String,
    /// Exact host command / action preview.
    pub command_preview: String,
    /// Description of automatic rollback or recovery behavior if a later step fails.
    pub rollback_hint: String,
}

/// Mobile request for a host-computed dry-run [`WorkspaceTxPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceTxPlanReq {
    /// Client-generated correlation identifier.
    pub request_id: String,
    /// Target session key on the host.
    pub session_key: String,
    /// Recipe to plan.
    pub recipe: WorkspaceRecipeKind,
    /// Commit message (required for `commit_and_switch_branch`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<String>,
    /// Target branch name (required for branch-switching recipes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    /// When true, create `target_branch` if it does not yet exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_branch: Option<bool>,
    /// Optional stash message for stash recipes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stash_message: Option<String>,
    /// Whether `git stash push` should include untracked files (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,
}

/// Host-computed dry-run transaction plan bound by `plan_sha256` prior to P-256 signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceTxPlan {
    /// Unique transaction identifier minted by the host broker.
    pub tx_id: String,
    /// Correlation identifier echoing [`WorkspaceTxPlanReq::request_id`].
    pub request_id: String,
    /// Host device identifier.
    pub host_id: String,
    /// Target session key.
    pub session_key: String,
    /// Absolute repository root on the host desktop.
    pub repo_path: String,
    /// Active worktree path on the host desktop.
    pub worktree_path: String,
    /// Selected recipe kind.
    pub recipe: WorkspaceRecipeKind,
    /// Observed branch prior to execution (`None` if detached).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_branch: Option<String>,
    /// Observed `HEAD` commit OID prior to execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_head_oid: Option<String>,
    /// Observed dirty file count prior to execution.
    pub pre_dirty_files: u32,
    /// Ordered steps that will execute atomically on the host.
    pub steps: Vec<WorkspacePlannedStep>,
    /// Lowercase 64-char hex SHA-256 of the canonical dry-run plan bytes.
    pub plan_sha256: String,
    /// Unix epoch seconds when the plan was minted.
    pub created_at: i64,
    /// Unix epoch seconds after which the plan cannot be committed.
    pub expires_at: i64,
    /// Human-readable pre-flight warnings (e.g., dirty files or detached HEAD).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Single hardware P-256 signature over a canonical [`WorkspaceTxPlan`].
///
/// Uses `#[serde(deny_unknown_fields)]` so extra keys fail closed at deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignedWorkspaceTxCommit {
    /// Target host device identifier.
    pub host_id: String,
    /// Transaction identifier matching [`WorkspaceTxPlan::tx_id`].
    pub tx_id: String,
    /// Target session key matching [`WorkspaceTxPlan::session_key`].
    pub session_key: String,
    /// Lowercase 64-char hex SHA-256 matching [`WorkspaceTxPlan::plan_sha256`].
    pub plan_sha256: String,
    /// Fresh per-commit nonce to prevent replay.
    pub nonce: String,
    /// Unix epoch seconds when signed.
    pub issued_at: i64,
    /// Unix epoch seconds after which the signature expires.
    pub expires_at: i64,
    /// Mobile signer device identifier (must match verified [`DeviceCertificate`]).
    pub device_id: String,
    /// Standard base64-encoded ASN.1 DER ECDSA-P256-SHA256 signature from hardware key.
    pub sig_p256_der_b64: String,
}

/// Execution state of a single step inside a workspace transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStepStatus {
    /// Step has not yet started.
    Pending,
    /// Step is currently running on the host.
    Running,
    /// Step completed successfully.
    Succeeded,
    /// Step failed on the host.
    Failed,
    /// Step was aborted because an earlier step failed.
    Skipped,
    /// Step's mutation was safely rolled back after a later step failed.
    RolledBack,
    /// Automatic rollback could not safely complete; manual host recovery required.
    ManualRecoveryRequired,
}

/// Live per-step execution receipt streamed from the host broker to mobile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceStepReceipt {
    /// Transaction identifier.
    pub tx_id: String,
    /// Target session key.
    pub session_key: String,
    /// Zero-based step index matching [`WorkspacePlannedStep::step_index`].
    pub step_index: u32,
    /// Step kind.
    pub kind: WorkspaceStepKind,
    /// Current step status.
    pub status: WorkspaceStepStatus,
    /// Short human-readable summary of what happened.
    pub summary: String,
    /// Optional command stdout/result excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Optional exact error reason when `status == Failed` or `ManualRecoveryRequired`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix epoch milliseconds when recorded on the host.
    pub recorded_at_ms: i64,
}

/// Terminal outcome of a host workspace transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTxOutcome {
    /// Every planned step succeeded.
    Committed,
    /// A step failed and prior mutations were safely rolled back.
    RolledBack,
    /// A step failed and automatic rollback could not safely restore all state.
    ManualRecoveryRequired,
    /// Signature, revocation, nonce, or pre-condition check failed before execution.
    Rejected,
    /// Plan expired before a valid commit arrived.
    Expired,
}

/// Terminal audit record and result emitted by the host broker when a transaction finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct WorkspaceTxResult {
    /// Transaction identifier.
    pub tx_id: String,
    /// Original plan request identifier.
    pub request_id: String,
    /// Target session key.
    pub session_key: String,
    /// Terminal transaction outcome.
    pub outcome: WorkspaceTxOutcome,
    /// Zero-based index of the step that failed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_index: Option<u32>,
    /// Exact host failure reason, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// Summary of automatic rollback actions taken, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_summary: Option<String>,
    /// Explicit host recovery steps when `outcome == ManualRecoveryRequired`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_recovery_instructions: Option<String>,
    /// Complete ordered list of step receipts emitted during execution and rollback.
    #[serde(default)]
    pub step_receipts: Vec<WorkspaceStepReceipt>,
    /// Observed branch after execution/rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_branch: Option<String>,
    /// Observed dirty file count after execution/rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_dirty_files: Option<u32>,
    /// Unix epoch milliseconds when completed on the host.
    pub completed_at_ms: i64,
}

/// Inner E2EE control-plane event / RPC envelope carried inside Noise `IK` ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ControlPlaneEvent {
    /// Full state snapshot re-announcing every session and open approval ticket (Opus R6).
    InboxSnapshot {
        /// Host device identifier.
        host_id: String,
        /// Monotonic host epoch.
        host_epoch: u64,
        /// Sequence number of this snapshot on `host_epoch`.
        seq: u64,
        /// All visible sessions on this host.
        sessions: Vec<SessionSnapshot>,
        /// All currently open approval tickets (source of truth on reconnect).
        open_approvals: Vec<ApprovalTicket>,
        /// Unix epoch milliseconds when generated.
        generated_at_ms: i64,
    },
    /// Incremental session update.
    SessionDelta {
        /// Host device identifier.
        host_id: String,
        /// Updated session snapshot.
        session: SessionSnapshot,
    },
    /// Newly created or re-announced pending approval ticket.
    ApprovalCreated {
        /// Ticket payload.
        ticket: ApprovalTicket,
    },
    /// Signed mobile approval decision sent to host.
    ApprovalDecide {
        /// P-256 signed decision payload.
        decision: SignedApprovalDecision,
    },
    /// Resolution notification (including `not_applied` for late mobile decisions).
    ApprovalResolved {
        /// Resolution details.
        resolved: ApprovalResolvedEvent,
    },
    /// Request a two-step steering preview.
    SteeringPreviewReq {
        /// Preview request.
        req: SteeringPreviewReq,
    },
    /// Response to a steering preview request.
    SteeringPreviewResp {
        /// Preview response.
        resp: SteeringPreviewResp,
    },
    /// Confirm a previously previewed steering message.
    SteeringConfirmReq {
        /// Confirm request.
        req: SteeringConfirmReq,
    },
    /// Response to a steering confirmation.
    SteeringConfirmResp {
        /// Confirm response.
        resp: SteeringConfirmResp,
    },
    /// Notification that a queued steering message expired undelivered (Opus §4).
    SteeringExpired {
        /// Original request identifier.
        request_id: String,
        /// Target session key.
        session_key: String,
        /// Unix epoch seconds when expired.
        expired_at: i64,
    },
    /// Standalone hardware-signed request to interrupt or stop a remote session.
    SessionStopReq {
        /// Stop request payload.
        req: SessionStopReq,
    },
    /// Host acknowledgment for a [`SessionStopReq`].
    SessionStopAck {
        /// Stop acknowledgment payload.
        ack: SessionStopAck,
    },
    /// Relay/host signal that requested `(after_epoch, after_seq)` fell outside the ring buffer.
    CursorGap {
        /// Expected/current host epoch.
        current_epoch: u64,
        /// Oldest available sequence in the ring buffer.
        oldest_available_seq: u64,
        /// Latest sequence emitted on `current_epoch`.
        latest_seq: u64,
    },
    /// Request a fresh `inbox_snapshot` resync (sent by client after `cursor_gap` or reconnect).
    SnapshotResyncReq {
        /// Client-generated correlation identifier.
        request_id: String,
    },
    /// Subscribe to live PTY output and request bounded initial scrollback (`FrameClass::Pty`).
    PtySubscribe {
        /// Target session key.
        session_key: String,
        /// Optional upper bound on initial scrollback bytes requested from `waylode-ptyd`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_snapshot_bytes: Option<usize>,
    },
    /// Bounded initial PTY scrollback snapshot hydrated before live output chunks (`FrameClass::Pty`).
    PtySnapshot {
        /// Target session key.
        session_key: String,
        /// Standard base64-encoded UTF-8/VT100 scrollback bytes.
        data_b64: String,
        /// True when older transcript bytes were clipped or rotated out.
        #[serde(default)]
        truncated: bool,
        /// Optional terminal column count at snapshot time (0 if unknown).
        #[serde(default)]
        cols: u16,
        /// Optional terminal row count at snapshot time (0 if unknown).
        #[serde(default)]
        rows: u16,
    },
    /// Read-only PTY output chunk (`FrameClass::Pty`, never buffered).
    PtyOutput {
        /// Target session key.
        session_key: String,
        /// Monotonic PTY output chunk sequence.
        chunk_seq: u64,
        /// Standard base64-encoded UTF-8/VT100 bytes.
        data_b64: String,
    },
    /// Session-scoped hardware P-256 biometric unlock for an active Desktop consent window
    /// (`FrameClass::Pty`, Opus P0-7 / Review Board #23).
    PtyUnlockSession {
        /// Target session key.
        session_key: String,
        /// Consent grant identifier issued by Desktop.
        consent_grant_id: String,
        /// Hardware P-256 step-up authorization with single-use nonce.
        step_up: SignedApprovalDecision,
    },
    /// Opt-in PTY keyboard input (Opus P0-7: requires Desktop-granted time-boxed consent + step-up).
    ///
    /// Accepted residual risk (Opus review #23): individual `pty_input` keystrokes within
    /// an active Desktop-granted consent window are authenticated by the Noise `IK` tunnel
    /// rather than signed per keystroke by the hardware P-256 key.
    PtyInput {
        /// Target session key.
        session_key: String,
        /// Consent grant identifier issued by Desktop.
        consent_grant_id: String,
        /// Standard base64-encoded input bytes.
        data_b64: String,
    },
    /// Opt-in PTY terminal resize request (`FrameClass::Pty`).
    ///
    /// Read-only mobile viewers MUST NOT emit `pty_resize` frames that shrink the active
    /// Desktop terminal dimensions.
    PtyResize {
        /// Target session key.
        session_key: String,
        /// Consent grant identifier authorizing resize for this unlocked session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        consent_grant_id: Option<String>,
        /// Requested terminal columns.
        cols: u16,
        /// Requested terminal rows.
        rows: u16,
    },
    /// Updated IdentityKey-signed revocation list pushed over the tunnel.
    RevocationListUpdate {
        /// Signed revocation list.
        list: SignedRevocationList,
    },
    /// Read-only on-demand request for unified diff hunks in a session's worktree.
    SessionDiffReq {
        /// Diff request parameters.
        req: SessionDiffReq,
    },
    /// Bounded read-only unified diff response for a session's worktree.
    SessionDiffResp {
        /// Diff response payload.
        resp: SessionDiffResp,
    },
    /// Hardware-signed standalone agent lifecycle request (`interrupt`, `stop`, `resume`).
    AgentLifecycleReq {
        /// Lifecycle request payload.
        req: AgentLifecycleReq,
    },
    /// Host response to a standalone agent lifecycle request.
    AgentLifecycleResp {
        /// Lifecycle response payload.
        resp: AgentLifecycleResp,
    },
    /// Application-level keepalive ping.
    Ping {
        /// Monotonic ping nonce/timestamp in ms.
        ts_ms: i64,
    },
    /// Application-level keepalive pong.
    Pong {
        /// Echoed ping timestamp in ms.
        ts_ms: i64,
    },
    /// Request a resumable chunked workspace inspection stream (diffs + DevMap impact).
    WorkspaceInspectReq {
        /// Inspection request parameters.
        req: WorkspaceInspectReq,
    },
    /// Single chunk of a [`FrameClass::Workspace`] inspection stream.
    WorkspaceStreamChunk {
        /// Chunk payload and integrity hashes.
        chunk: WorkspaceStreamChunk,
    },
    /// Client acknowledgement for received workspace stream chunks.
    WorkspaceStreamAck {
        /// Stream acknowledgement.
        ack: WorkspaceStreamAck,
    },
    /// Request a host dry-run plan for a multi-step workspace recipe.
    WorkspaceTxPlanReq {
        /// Plan request parameters.
        req: WorkspaceTxPlanReq,
    },
    /// Host dry-run transaction plan response bound by `plan_sha256`.
    WorkspaceTxPlanResp {
        /// Computed dry-run plan.
        plan: WorkspaceTxPlan,
    },
    /// Hardware P-256 signed commitment authorizing host execution of a planned recipe.
    WorkspaceTxCommitReq {
        /// Hardware-signed transaction commit envelope.
        commit: SignedWorkspaceTxCommit,
    },
    /// Live per-step execution or rollback receipt streamed from the host broker.
    WorkspaceTxStepReceipt {
        /// Step receipt.
        receipt: WorkspaceStepReceipt,
    },
    /// Terminal workspace transaction outcome and rollback/recovery report.
    WorkspaceTxResult {
        /// Terminal transaction result.
        result: WorkspaceTxResult,
    },
}

impl ControlPlaneEvent {
    /// Returns the `GPTF` v1 [`FrameClass`] used for relay routing and buffering.
    pub fn frame_class(&self) -> FrameClass {
        match self {
            ControlPlaneEvent::ApprovalCreated { .. }
            | ControlPlaneEvent::ApprovalDecide { .. }
            | ControlPlaneEvent::ApprovalResolved { .. } => FrameClass::Approval,
            ControlPlaneEvent::PtySubscribe { .. }
            | ControlPlaneEvent::PtySnapshot { .. }
            | ControlPlaneEvent::PtyOutput { .. }
            | ControlPlaneEvent::PtyUnlockSession { .. }
            | ControlPlaneEvent::PtyInput { .. }
            | ControlPlaneEvent::PtyResize { .. } => FrameClass::Pty,
            _ => FrameClass::Control,
        }
    }
}

#[cfg(test)]
mod pty_wire_tests {
    use super::*;

    #[test]
    fn pty_events_serialize_with_canonical_fields_and_pty_frame_class() {
        let sub = ControlPlaneEvent::PtySubscribe {
            session_key: "term-1".into(),
            max_snapshot_bytes: Some(65536),
        };
        assert_eq!(sub.frame_class(), FrameClass::Pty);
        let sub_json = serde_json::to_value(&sub).unwrap();
        assert_eq!(sub_json["type"], "pty_subscribe");
        assert_eq!(sub_json["session_key"], "term-1");
        assert_eq!(sub_json["max_snapshot_bytes"], 65536);
        assert_eq!(
            serde_json::from_value::<ControlPlaneEvent>(sub_json).unwrap(),
            sub
        );

        let snap = ControlPlaneEvent::PtySnapshot {
            session_key: "term-1".into(),
            data_b64: "SGVsbG8=".into(),
            truncated: true,
            cols: 80,
            rows: 24,
        };
        assert_eq!(snap.frame_class(), FrameClass::Pty);
        let snap_json = serde_json::to_value(&snap).unwrap();
        assert_eq!(snap_json["type"], "pty_snapshot");
        assert_eq!(snap_json["data_b64"], "SGVsbG8=");
        assert_eq!(snap_json["truncated"], true);
        assert_eq!(
            serde_json::from_value::<ControlPlaneEvent>(snap_json).unwrap(),
            snap
        );

        let unlock = ControlPlaneEvent::PtyUnlockSession {
            session_key: "term-1".into(),
            consent_grant_id: "ptyc_abc".into(),
            step_up: SignedApprovalDecision {
                host_id: "host-1".into(),
                ticket_id: "ptyc_abc".into(),
                input_sha256: "a".repeat(64),
                decision: ApprovalDecisionKind::AllowOnce,
                nonce: "nonce-1".into(),
                issued_at: 100,
                expires_at: 200,
                device_id: "mob-1".into(),
                step_up_confirmed: true,
                sig_p256_der_b64: "MEUCIQ==".into(),
            },
        };
        assert_eq!(unlock.frame_class(), FrameClass::Pty);
        let unlock_json = serde_json::to_value(&unlock).unwrap();
        assert_eq!(unlock_json["type"], "pty_unlock_session");
        assert_eq!(unlock_json["consent_grant_id"], "ptyc_abc");
        assert_eq!(
            serde_json::from_value::<ControlPlaneEvent>(unlock_json).unwrap(),
            unlock
        );

        let resize = ControlPlaneEvent::PtyResize {
            session_key: "term-1".into(),
            consent_grant_id: Some("ptyc_abc".into()),
            cols: 120,
            rows: 40,
        };
        assert_eq!(resize.frame_class(), FrameClass::Pty);
        let resize_json = serde_json::to_value(&resize).unwrap();
        assert_eq!(resize_json["type"], "pty_resize");
        assert_eq!(resize_json["cols"], 120);
        assert_eq!(resize_json["rows"], 40);
        assert_eq!(
            serde_json::from_value::<ControlPlaneEvent>(resize_json).unwrap(),
            resize
        );

        let out = ControlPlaneEvent::PtyOutput {
            session_key: "term-1".into(),
            chunk_seq: 7,
            data_b64: "bHM=".into(),
        };
        assert_eq!(out.frame_class(), FrameClass::Pty);

        let input = ControlPlaneEvent::PtyInput {
            session_key: "term-1".into(),
            consent_grant_id: "ptyc_abc".into(),
            data_b64: "DQ==".into(),
        };
        assert_eq!(input.frame_class(), FrameClass::Pty);
    }
}

/// Deterministic JSON Schema bundle for every canonical wire type and constant in
/// `waylode-protocol` (`GPTF` v1).
///
/// Gated behind the opt-in `schema-export` Cargo feature so default mobile FFI
/// builds do not pull in `schemars`.
#[cfg(feature = "schema-export")]
pub fn export_wire_schema_json() -> String {
    use schemars::schema_for;
    use std::collections::BTreeMap;

    #[derive(Serialize)]
    struct WireConstants {
        gptf_version: u8,
        max_cert_ttl_secs: i64,
        clock_skew_secs: i64,
        max_control_frame_bytes: usize,
        max_pty_frame_bytes: usize,
        max_preview_ct_bytes: usize,
    }

    #[derive(Serialize)]
    struct WireSchemaExport {
        schema_format_version: u8,
        constants: WireConstants,
        schemas: BTreeMap<&'static str, schemars::Schema>,
    }

    let mut schemas = BTreeMap::new();
    schemas.insert("ApprovalChannel", schema_for!(ApprovalChannel));
    schemas.insert("ApprovalDecisionKind", schema_for!(ApprovalDecisionKind));
    schemas.insert("ApprovalOutcome", schema_for!(ApprovalOutcome));
    schemas.insert("ApprovalResolvedEvent", schema_for!(ApprovalResolvedEvent));
    schemas.insert("ApprovalTicket", schema_for!(ApprovalTicket));
    schemas.insert("CapabilitySet", schema_for!(CapabilitySet));
    schemas.insert("ControlPlaneEvent", schema_for!(ControlPlaneEvent));
    schemas.insert("DeviceCertificate", schema_for!(DeviceCertificate));
    schemas.insert("DeviceKind", schema_for!(DeviceKind));
    schemas.insert("FrameClass", schema_for!(FrameClass));
    schemas.insert("OuterFrame", schema_for!(OuterFrame));
    schemas.insert("SessionSnapshot", schema_for!(SessionSnapshot));
    schemas.insert(
        "SignedApprovalDecision",
        schema_for!(SignedApprovalDecision),
    );
    schemas.insert("SignedRevocationList", schema_for!(SignedRevocationList));
    schemas.insert("SignedSteeringConfirm", schema_for!(SignedSteeringConfirm));
    schemas.insert("SteeringConfirmReq", schema_for!(SteeringConfirmReq));
    schemas.insert("SteeringConfirmResp", schema_for!(SteeringConfirmResp));
    schemas.insert("SteeringDeliveryMode", schema_for!(SteeringDeliveryMode));
    schemas.insert("SteeringPreviewReq", schema_for!(SteeringPreviewReq));
    schemas.insert("SteeringPreviewResp", schema_for!(SteeringPreviewResp));
    schemas.insert("SteeringStatus", schema_for!(SteeringStatus));
    schemas.insert("SubagentSummary", schema_for!(SubagentSummary));
    schemas.insert("WakePushFrame", schema_for!(WakePushFrame));
    schemas.insert("WakePushKind", schema_for!(WakePushKind));

    let bundle = WireSchemaExport {
        schema_format_version: 1,
        constants: WireConstants {
            gptf_version: GPTF_VERSION,
            max_cert_ttl_secs: MAX_CERT_TTL_SECS,
            clock_skew_secs: CLOCK_SKEW_SECS,
            max_control_frame_bytes: MAX_CONTROL_FRAME_BYTES,
            max_pty_frame_bytes: MAX_PTY_FRAME_BYTES,
            max_preview_ct_bytes: MAX_PREVIEW_CT_BYTES,
        },
        schemas,
    };

    serde_json::to_string_pretty(&bundle).expect("wire schema bundle serializes to JSON")
}

#[cfg(all(test, feature = "schema-export"))]
mod schema_export_tests {
    use super::*;

    #[test]
    fn wire_schema_export_is_deterministic_and_complete() {
        let first = export_wire_schema_json();
        let second = export_wire_schema_json();
        assert_eq!(
            first, second,
            "wire schema export must be byte-deterministic"
        );

        let parsed: Value = serde_json::from_str(&first).expect("valid JSON");
        let schemas = parsed["schemas"].as_object().expect("schemas map");
        for expected in [
            "ApprovalChannel",
            "ApprovalDecisionKind",
            "ApprovalOutcome",
            "ApprovalResolvedEvent",
            "ApprovalTicket",
            "CapabilitySet",
            "ControlPlaneEvent",
            "DeviceCertificate",
            "DeviceKind",
            "FrameClass",
            "OuterFrame",
            "SessionSnapshot",
            "SignedApprovalDecision",
            "SignedRevocationList",
            "SignedSteeringConfirm",
            "SteeringConfirmReq",
            "SteeringConfirmResp",
            "SteeringDeliveryMode",
            "SteeringPreviewReq",
            "SteeringPreviewResp",
            "SteeringStatus",
            "SubagentSummary",
            "WakePushFrame",
            "WakePushKind",
        ] {
            assert!(
                schemas.contains_key(expected),
                "missing exported schema for {expected}"
            );
        }
        assert_eq!(
            schemas["SignedApprovalDecision"]["additionalProperties"],
            Value::Bool(false),
            "SignedApprovalDecision must deny unknown fields in exported schema"
        );
        assert_eq!(
            schemas["SignedSteeringConfirm"]["additionalProperties"],
            Value::Bool(false),
            "SignedSteeringConfirm must deny unknown fields in exported schema"
        );
    }
}
