import {
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedSessionStop,
  assertValidSignedSteeringConfirm,
  assertValidSignedWorkspaceTxCommit,
  type AgentLifecycleAction,
  type ApprovalDecisionKind,
  type DevicePublicKeys,
  type SignedAgentLifecycle,
  type SessionStopMode,
  type SignedApprovalDecision,
  type SignedSessionStop,
  type SignedSteeringConfirm,
  type SignedWorkspaceTxCommit,
} from "@waylode/crypto";
import {
  assertCleanSignedWorkspaceTxCommit,
  MAX_WORKSPACE_CHUNK_RAW_BYTES,
  MAX_WORKSPACE_FRAME_BYTES,
  type ApprovalChannel,
  type BlastRadiusSummary,
  type DiffHunkFile,
  type FrameClass,
  type OuterFrame,
  type PairedDeviceInfo,
  type ProbeGap,
  type ProbeGapKind,
  type PtyConsentGrant,
  type SignedRevocationList,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SubagentSummary,
  type WakePushFrame,
  type WorkspaceInspectReq,
  type WorkspaceInspectionPayload,
  type WorkspacePlannedStep,
  type WorkspaceRecipeKind,
  type WorkspaceStepKind,
  type WorkspaceStepReceipt,
  type WorkspaceStepStatus,
  type WorkspaceStreamAck,
  type WorkspaceStreamChunk,
  type WorkspaceStreamKind,
  type WorkspaceTxOutcome,
  type WorkspaceTxPlan,
  type WorkspaceTxPlanReq,
  type WorkspaceTxResult,
} from "@waylode/core/protocol";
import { derivePairingSafetyCode } from "./safetyCode";

export {
  assertCleanSignedWorkspaceTxCommit,
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedSessionStop,
  assertValidSignedSteeringConfirm,
  assertValidSignedWorkspaceTxCommit,
  derivePairingSafetyCode,
  MAX_WORKSPACE_CHUNK_RAW_BYTES,
  MAX_WORKSPACE_FRAME_BYTES,
  type AgentLifecycleAction,
  type ApprovalChannel,
  type ApprovalDecisionKind,
  type BlastRadiusSummary,
  type DevicePublicKeys,
  type DiffHunkFile,
  type FrameClass,
  type OuterFrame,
  type PairedDeviceInfo,
  type ProbeGap,
  type ProbeGapKind,
  type PtyConsentGrant,
  type SignedAgentLifecycle,
  type SessionStopMode,
  type SignedApprovalDecision,
  type SignedRevocationList,
  type SignedSessionStop,
  type SignedSteeringConfirm,
  type SignedWorkspaceTxCommit,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SubagentSummary,
  type WakePushFrame,
  type WorkspaceInspectReq,
  type WorkspaceInspectionPayload,
  type WorkspacePlannedStep,
  type WorkspaceRecipeKind,
  type WorkspaceStepKind,
  type WorkspaceStepReceipt,
  type WorkspaceStepStatus,
  type WorkspaceStreamAck,
  type WorkspaceStreamChunk,
  type WorkspaceStreamKind,
  type WorkspaceTxOutcome,
  type WorkspaceTxPlan,
  type WorkspaceTxPlanReq,
  type WorkspaceTxResult,
};

export type HarnessKind = "claude" | "agy" | "codex" | "manvi";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `StopChannel`. */
export type StopChannel = "codex_turn_interrupt" | "mavi_control" | "unsupported";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `CapabilitySet` (board #18). */
export interface CapabilitySet {
  readonly harness: HarnessKind;
  readonly approval_channel: ApprovalChannel;
  readonly supports_remote_approval: boolean;
  readonly supports_active_steering: boolean;
  readonly supports_idle_wake: boolean;
  readonly ungated: boolean;
  readonly queued_steering_ttl_sec?: number;
  readonly pty_input_enabled: boolean;
  readonly supports_remote_stop?: boolean;
  readonly stop_channel?: StopChannel;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SpendBreakerState`. */
export type SpendBreakerState = "ok" | "warning" | "tripped_session" | "tripped_daily";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SessionSpendSnapshot`. */
export interface SessionSpendSnapshot {
  readonly cost_nano_usd: number;
  readonly input_tokens: number;
  readonly output_tokens: number;
  readonly cache_read_tokens?: number;
  readonly cache_creation_tokens?: number;
  readonly daily_cost_nano_usd: number;
  readonly daily_cap_nano_usd?: number;
  readonly session_cap_nano_usd?: number;
  readonly breaker_state: SpendBreakerState;
  readonly breaker_reason?: string;
  readonly model?: string;
}

export type CapabilityBadgeLabel =
  | "Universal Presence-Gated"
  | "Ungated / Native Only"
  | "Queued — Next Turn"
  | "Codex App-Server"
  | "Codex TUI Hook"
  | "Manvi Policy Authority"
  | "PTY Human Step-Up"
  | "Observe Only";

export interface CapabilityBadge {
  readonly label: CapabilityBadgeLabel;
  readonly tone: "success" | "warning" | "info" | "neutral";
  readonly detail: string;
}

export interface WorkspaceFileSummary {
  readonly path: string;
  readonly status_code: string;
  readonly additions: number;
  readonly deletions: number;
  readonly staged: boolean;
}

export interface WorkspaceSummary {
  readonly total_dirty_files: number;
  readonly staged_files: number;
  readonly unstaged_files: number;
  readonly untracked_files: number;
  readonly top_files: readonly WorkspaceFileSummary[];
  readonly truncated: boolean;
  readonly blast_radius?: BlastRadiusSummary;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SessionSnapshot` (board #18). */
export interface SessionSnapshot {
  readonly session_key: string;
  readonly host_id?: string;
  readonly repo_path: string;
  readonly repo_label: string;
  readonly worktree_path: string;
  readonly branch?: string;
  readonly harness: HarnessKind;
  readonly title: string;
  readonly presence: "running" | "idle" | "parked" | "waiting_approval" | "exited" | string;
  readonly fully_idle: boolean;
  readonly provider_session_id?: string;
  readonly attention?: string;
  readonly attention_detail?: string;
  readonly capabilities: CapabilitySet;
  readonly active_subagents: readonly SubagentSummary[];
  readonly pending_approval_ids: readonly string[];
  readonly dirty_files?: number;
  readonly workspace_summary?: WorkspaceSummary;
  readonly spend?: SessionSpendSnapshot;
  readonly updated_at_ms: number;
  // Optional mobile detail enrichments hydrated on session detail view
  readonly blast_radius?: BlastRadiusSummary;
  readonly diff_files?: readonly DiffHunkFile[];
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `ApprovalTicket` (board #18). */
export interface ApprovalTicket {
  readonly ticket_id: string;
  readonly host_id: string;
  readonly session_id: string;
  readonly dedup_key: string;
  readonly harness: HarnessKind;
  readonly channel: ApprovalChannel;
  readonly tool_name: string;
  readonly tool_input: unknown;
  readonly cwd: string;
  readonly input_sha256: string;
  readonly summary?: string;
  readonly repo_label?: string;
  /** Unix seconds */
  readonly issued_at: number;
  /** Unix seconds */
  readonly expires_at: number;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `ApprovalResolvedEvent` (board #18). */
export interface ApprovalResolvedEvent {
  readonly ticket_id: string;
  readonly host_id: string;
  readonly outcome:
    | "applied"
    | "not_applied"
    | "expired"
    | "cancelled"
    | "rejected"
    | "revoked";
  readonly applied_decision?: ApprovalDecisionKind;
  readonly resolved_by?: string;
  readonly reason?: string;
  readonly resolved_at: number;
}

/**
 * Matches `SteeringConfirmReq` (board #18 + Opus #23 P1 steering authenticity).
 * Carries a hardware P-256 `SignedSteeringConfirm` signed from the native steering sheet
 * so the host verifies human confirmation before depositing `HumanConfirmed` into mailbox.
 */
export interface SteeringConfirmReq {
  readonly request_id: string;
  readonly session_key: string;
  readonly expect_route: string;
  readonly text: string;
  readonly confirm_token?: string;
  readonly signed: SignedSteeringConfirm;
}

export interface SessionDiffReq {
  readonly request_id: string;
  readonly session_key: string;
  readonly file_path?: string;
  readonly staged?: boolean;
  readonly ignore_whitespace?: boolean;
  readonly page_offset?: number;
  readonly max_bytes?: number;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SessionStopOutcome`. */
export type SessionStopOutcome =
  | "interrupted"
  | "stopped"
  | "already_idle"
  | "unsupported"
  | "rejected"
  | "revoked";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SessionStopReq`. */
export interface SessionStopReq {
  readonly request_id: string;
  readonly session_key: string;
  readonly mode: SessionStopMode;
  readonly signed: SignedSessionStop;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SessionStopAck`. */
export interface SessionStopAck {
  readonly request_id: string;
  readonly session_key: string;
  readonly mode: SessionStopMode;
  readonly outcome: SessionStopOutcome;
  readonly reason?: string;
  readonly resolved_at: number;
}

export interface SessionDiffResp {
  readonly request_id: string;
  readonly session_key: string;
  readonly files: readonly DiffHunkFile[];
  readonly total_files: number;
  readonly page_offset: number;
  readonly has_more: boolean;
  readonly truncated: boolean;
  readonly truncation_reason?: string;
  readonly error?: string;
}

export interface AgentLifecycleReq {
  readonly request_id: string;
  readonly session_key: string;
  readonly action: AgentLifecycleAction;
  readonly signed: SignedAgentLifecycle;
}

export type AgentLifecycleStatus = "applied" | "unsupported" | "not_found" | "rejected";

export interface AgentLifecycleResp {
  readonly request_id: string;
  readonly session_key: string;
  readonly action: AgentLifecycleAction;
  readonly status: AgentLifecycleStatus;
  readonly presence?: string;
  readonly fully_idle?: boolean;
  readonly reason?: string;
  readonly updated_at_ms: number;
}

/** Matches `DeviceCertificate` v2 (board #18). */
export interface DeviceCertificateV2 {
  readonly version: 2;
  readonly device_id: string;
  readonly kind: "desktop" | "mobile";
  readonly name: string;
  readonly ed25519_pub_b64: string;
  readonly x25519_pub_b64: string;
  readonly approval_pub_p256_b64?: string;
  readonly created_at: number;
  readonly expires_at: number;
  readonly identity_sig_b64: string;
}

export type PendingMutationStatus =
  | "pending_host"
  | "host_confirmed"
  | "rejected"
  | "expired"
  | "failed_disconnected"
  | "failed_timeout";

export type PendingMutationKind =
  | "steering_preview"
  | "steering_confirm"
  | "approval_decide"
  | "device_revoke"
  | "pty_input"
  | "device_enroll";

export interface PendingMutation {
  readonly id: string;
  readonly kind: PendingMutationKind;
  readonly status: PendingMutationStatus;
  readonly createdAtMs: number;
  readonly updatedAtMs: number;
  readonly sessionKey?: string;
  readonly ticketId?: string;
  readonly deviceId?: string;
  readonly decision?: ApprovalDecisionKind;
  readonly hostId?: string;
  readonly reason?: string;
}

export interface PairingEnrollmentRequest {
  readonly host_id: string;
  readonly relay_url: string;
  readonly host_x25519_pub_b64: string;
  readonly pairing_token: string;
  readonly device_x25519_pub_b64: string;
  readonly derived_safety_code: string;
}

export interface PairingEnrollmentResult {
  readonly status: "approved" | "pending" | "rejected";
  readonly certificate?: DeviceCertificateV2;
  readonly certificate_b64?: string;
  readonly reason?: string;
}

export interface PairingQrPayload {
  readonly v: 1;
  readonly host_id: string;
  readonly host_label?: string;
  readonly relay_url: string;
  readonly host_x25519_pub_b64: string;
  readonly host_ed25519_pub_b64?: string;
  readonly pairing_token: string;
  readonly safety_code: string;
  readonly expires_at_ms: number;
}

/**
 * Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `ControlPlaneEvent` (`tag = "type"`, snake_case, board #18).
 */
export type ControlPlaneEvent =
  | {
      readonly type: "inbox_snapshot";
      /** Host device identifier (`wire.rs` `InboxSnapshot.host_id`). */
      readonly host_id?: string;
      readonly host_epoch: number;
      readonly seq: number;
      readonly sessions: readonly SessionSnapshot[];
      /** Canonical `wire.rs` field name for the open approval tickets. */
      readonly open_approvals?: readonly ApprovalTicket[];
      /** Legacy mobile field name; accepted for older hosts and fixtures. */
      readonly open_tickets?: readonly ApprovalTicket[];
      readonly probe_gaps?: readonly ProbeGap[];
      readonly generated_at_ms?: number;
      readonly pty_grants?: readonly PtyConsentGrant[];
      readonly paired_devices?: readonly PairedDeviceInfo[];
    }
  | {
      readonly type: "session_delta";
      readonly host_epoch: number;
      readonly seq: number;
      readonly session: SessionSnapshot;
    }
  | {
      readonly type: "approval_created";
      readonly host_epoch: number;
      readonly seq: number;
      readonly ticket: ApprovalTicket;
    }
  | {
      readonly type: "approval_decide";
      readonly decision: SignedApprovalDecision;
    }
  | ({
      readonly type: "approval_resolved";
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly resolved?: ApprovalResolvedEvent;
    } & Partial<ApprovalResolvedEvent>)
  | {
      readonly type: "steering_preview_resp";
      readonly payload?: SteeringPreviewResp;
      readonly resp?: SteeringPreviewResp;
    }
  | {
      readonly type: "steering_confirm_resp";
      readonly payload?: SteeringConfirmResp;
      readonly resp?: SteeringConfirmResp;
    }
  | {
      readonly type: "steering_expired";
      readonly host_epoch: number;
      readonly seq: number;
      readonly request_id: string;
      readonly session_key: string;
      readonly harness?: HarnessKind;
      readonly message?: string;
      /** Unix epoch seconds when the queued request expired (`wire.rs` `SteeringExpired`). */
      readonly expired_at?: number;
    }
  | {
      readonly type: "session_stop_req";
      readonly req: SessionStopReq;
    }
  | {
      readonly type: "session_stop_ack";
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly ack: SessionStopAck;
    }
  | {
      readonly type: "cursor_gap";
      readonly current_epoch: number;
      readonly oldest_available_seq: number;
      readonly latest_seq: number;
    }
  | {
      readonly type: "snapshot_resync_req";
      /** Client-generated correlation identifier required by `wire.rs` `SnapshotResyncReq`. */
      readonly request_id?: string;
      readonly after_epoch?: number;
      readonly after_seq?: number;
    }
  | {
      readonly type: "pty_consent_granted";
      readonly host_epoch: number;
      readonly seq: number;
      readonly grant: PtyConsentGrant;
    }
  | {
      readonly type: "pty_consent_revoked";
      readonly host_epoch: number;
      readonly seq: number;
      readonly session_key: string;
      readonly reason: string;
    }
  | {
      readonly type: "pty_subscribe";
      readonly session_key: string;
      readonly max_snapshot_bytes?: number;
    }
  | {
      readonly type: "pty_snapshot";
      readonly session_key: string;
      readonly data_b64: string;
      readonly truncated?: boolean;
      readonly cols?: number;
      readonly rows?: number;
    }
  | {
      readonly type: "pty_output";
      readonly session_key: string;
      readonly chunk_seq?: number;
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly data_b64: string;
    }
  | {
      readonly type: "pty_unlock_session";
      readonly session_key: string;
      readonly consent_grant_id: string;
      readonly step_up: SignedApprovalDecision;
    }
  | {
      readonly type: "pty_input";
      readonly session_key: string;
      readonly consent_grant_id: string;
      readonly data_b64: string;
    }
  | {
      readonly type: "pty_resize";
      readonly session_key: string;
      readonly consent_grant_id?: string;
      readonly cols: number;
      readonly rows: number;
    }
  | {
      readonly type: "revocation_list_update";
      /** Canonical `wire.rs` field name. */
      readonly list?: SignedRevocationList;
      /** Legacy mobile field name; accepted for older hosts and fixtures. */
      readonly revocation_list?: SignedRevocationList;
    }
  | {
      readonly type: "session_diff_req";
      readonly req: SessionDiffReq;
    }
  | {
      readonly type: "session_diff_resp";
      readonly resp: SessionDiffResp;
    }
  | {
      readonly type: "agent_lifecycle_req";
      readonly req: AgentLifecycleReq;
    }
  | {
      readonly type: "agent_lifecycle_resp";
      readonly resp: AgentLifecycleResp;
    }
  | { readonly type: "ping"; readonly ts_ms: number }
  | { readonly type: "pong"; readonly ts_ms: number }
  | { readonly type: "workspace_inspect_req"; readonly req: WorkspaceInspectReq }
  | { readonly type: "workspace_stream_chunk"; readonly chunk: WorkspaceStreamChunk }
  | { readonly type: "workspace_stream_ack"; readonly ack: WorkspaceStreamAck }
  | { readonly type: "workspace_tx_plan_req"; readonly req: WorkspaceTxPlanReq }
  | { readonly type: "workspace_tx_plan_resp"; readonly plan: WorkspaceTxPlan }
  | { readonly type: "workspace_tx_commit_req"; readonly commit: SignedWorkspaceTxCommit }
  | { readonly type: "workspace_tx_step_receipt"; readonly receipt: WorkspaceStepReceipt }
  | { readonly type: "workspace_tx_result"; readonly result: WorkspaceTxResult };

export interface BannerAlert {
  readonly id: string;
  readonly severity: "info" | "warning" | "error";
  readonly kind:
    | "not_applied"
    | "steering_expired"
    | "cursor_gap"
    | "revoked"
    | "pty_locked"
    | "tx_rollback"
    | "tx_manual_recovery"
    | "spend_breaker"
    | "session_stop";
  readonly title: string;
  readonly message: string;
  readonly created_at_ms: number;
  readonly ticket_id?: string;
  readonly session_key?: string;
}

/**
 * Derives honest, runtime-grounded capability badges for a session (Opus Section 4).
 * Never pretends Antigravity is gated or has native idle wake.
 */
export function deriveCapabilityBadges(session: SessionSnapshot): CapabilityBadge[] {
  const badges: CapabilityBadge[] = [];
  const cap = session.capabilities;

  switch (cap.approval_channel) {
    case "presence_gated_hook":
      badges.push({
        label: "Universal Presence-Gated",
        tone: "success",
        detail: "Instant <1ms bypass while at desk; holds for mobile approval when away/locked.",
      });
      break;
    case "codex_app_server":
      badges.push({
        label: "Codex App-Server",
        tone: "info",
        detail: "Item-bound approvals with no hook timeout and true idle wake via turn/start.",
      });
      break;
    case "codex_tui_hook":
      badges.push({
        label: "Codex TUI Hook",
        tone: "info",
        detail: "User-trusted TUI PermissionRequest hook bridge.",
      });
      break;
    case "manvi_policy":
      badges.push({
        label: "Manvi Policy Authority",
        tone: "info",
        detail: "Single-use, hash-bound, TTL'd grants; hard denies remain non-overridable.",
      });
      break;
    case "pty_human":
      badges.push({
        label: "PTY Human Step-Up",
        tone: "warning",
        detail: "Hosted CLI session; requires explicit Desktop consent + biometric step-up.",
      });
      break;
    case "native_only":
      badges.push({
        label: "Ungated / Native Only",
        tone: "warning",
        detail:
          session.harness === "agy"
            ? "Antigravity tool calls are NOT gated remotely or by Manvi; approve natively in IDE."
            : "Approvals stay native on desktop.",
      });
      break;
    case "observe_only":
      badges.push({
        label: "Observe Only",
        tone: "neutral",
        detail: "Live telemetry and diffs only.",
      });
      break;
  }

  if (cap.ungated && !badges.some((b) => b.label === "Ungated / Native Only")) {
    badges.push({
      label: "Ungated / Native Only",
      tone: "warning",
      detail: "Tool calls are ungated remotely; approve natively on desktop.",
    });
  }

  if (!cap.supports_idle_wake && cap.queued_steering_ttl_sec && cap.queued_steering_ttl_sec > 0) {
    const hours = Math.round(cap.queued_steering_ttl_sec / 3600);
    badges.push({
      label: "Queued — Next Turn",
      tone: "warning",
      detail: `No native idle wake. Steering waits in mailbox (${hours}h TTL) until next turn or alerts on expiry.`,
    });
  }

  return badges;
}

export type InboxFilter = "all" | "approvals" | "attention" | "gaps" | HarnessKind;

/**
 * Filters inbox sessions according to the active filter chip.
 * For `"gaps"`, returns ONLY sessions affected by active probe gaps (matching `repo_path`
 * or `worktree_path`) or carrying a sub-agent with `attention_observed === false`.
 */
export function filterInboxSessions(
  sessions: readonly SessionSnapshot[],
  probeGaps: readonly ProbeGap[],
  filter: InboxFilter,
): readonly SessionSnapshot[] {
  if (filter === "all") return sessions;
  if (filter === "gaps") {
    const gapPaths = new Set(probeGaps.map((g) => g.repo_path));
    return sessions.filter(
      (s) =>
        gapPaths.has(s.repo_path) ||
        gapPaths.has(s.worktree_path) ||
        s.active_subagents.some((sub) => sub.attention_observed === false),
    );
  }
  if (filter === "approvals") {
    return sessions.filter((s) => s.pending_approval_ids.length > 0);
  }
  if (filter === "attention") {
    return sessions.filter(
      (s) => Boolean(s.attention) || s.pending_approval_ids.length > 0,
    );
  }
  return sessions.filter((s) => s.harness === filter);
}

/**
 * Returns the measured dirty file count for a session (`undefined` when unmeasured,
 * never coerced to `0`).
 */
export function getSessionDirtyFileCount(session: SessionSnapshot): number | undefined {
  if (session.workspace_summary !== undefined) {
    return session.workspace_summary.total_dirty_files;
  }
  return session.dirty_files;
}

/** A pairing QR is single-use and short-lived: reject anything valid for longer. */
export const PAIRING_QR_MAX_TTL_MS = 10 * 60 * 1000;
const PAIRING_TOKEN_RE = /^[A-Za-z0-9_-]{22,128}$/;
/** Canonical standard base64 of exactly 32 bytes: 43 chars plus one "=" (last char's low 2 bits are zero). */
const X25519_PUB_B64_RE = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;
const SAFETY_CODE_RE = /^\d{3}-\d{3}$/;

/**
 * Validates and parses a QR pairing payload scanned on Pair screen.
 *
 * SECURITY: derives the safety code deterministically from `(host_id, host_x25519_pub_b64)`
 * using `derivePairingSafetyCode` (matching `waylode-protocol`) and rejects any QR payload
 * whose `safety_code` does not match the derived value.
 * `nowMs` is injectable for tests.
 */
export function parsePairingQrPayload(raw: string, nowMs: number = Date.now()): PairingQrPayload {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("Invalid QR code: payload is not valid JSON.");
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Invalid QR code: expected JSON object.");
  }
  const obj = parsed as Record<string, unknown>;
  if (obj.v !== 1) {
    throw new Error(`Unsupported pairing QR version: ${String(obj.v)}`);
  }
  const required = [
    "host_id",
    "relay_url",
    "host_x25519_pub_b64",
    "pairing_token",
    "safety_code",
  ] as const;
  for (const field of required) {
    if (typeof obj[field] !== "string" || (obj[field] as string).length === 0) {
      throw new Error(`Invalid pairing QR payload: missing "${field}".`);
    }
  }
  const invalid = (field: string, why: string): Error =>
    new Error(`Invalid pairing QR payload: "${field}" ${why}.`);
  let relay: URL;
  try {
    relay = new URL(obj.relay_url as string);
  } catch {
    throw invalid("relay_url", "is not a valid URL");
  }
  if (relay.protocol !== "wss:" || !relay.hostname) {
    throw invalid("relay_url", "must be a wss:// URL");
  }
  if (relay.username || relay.password) {
    throw invalid("relay_url", "must not contain credentials");
  }
  if (!X25519_PUB_B64_RE.test(obj.host_x25519_pub_b64 as string)) {
    throw invalid("host_x25519_pub_b64", "must be base64 of exactly 32 bytes");
  }
  if (obj.host_ed25519_pub_b64 !== undefined) {
    if (
      typeof obj.host_ed25519_pub_b64 !== "string" ||
      !X25519_PUB_B64_RE.test(obj.host_ed25519_pub_b64)
    ) {
      throw invalid("host_ed25519_pub_b64", "must be base64 of exactly 32 bytes");
    }
  }
  if (!PAIRING_TOKEN_RE.test(obj.pairing_token as string)) {
    throw invalid("pairing_token", "must be base64url, 22 to 128 characters");
  }
  if (!SAFETY_CODE_RE.test(obj.safety_code as string)) {
    throw invalid("safety_code", "must look like 123-456");
  }
  const derivedSafetyCode = derivePairingSafetyCode(
    obj.host_id as string,
    obj.host_x25519_pub_b64 as string,
  );
  if (obj.safety_code !== derivedSafetyCode) {
    throw invalid(
      "safety_code",
      `does not match the key-derived safety code for host "${obj.host_id as string}"`,
    );
  }
  const exp = obj.expires_at_ms;
  if (typeof exp !== "number" || !Number.isSafeInteger(exp)) {
    throw new Error("Invalid pairing QR payload: missing integer expires_at_ms.");
  }
  if (exp <= nowMs) {
    throw invalid("expires_at_ms", "has expired; generate a fresh code on Desktop");
  }
  if (exp > nowMs + PAIRING_QR_MAX_TTL_MS) {
    throw invalid("expires_at_ms", "is more than 10 minutes in the future");
  }
  return obj as unknown as PairingQrPayload;
}

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function sha256Bytes(data: Uint8Array): Uint8Array {
  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

  const bitLen = data.length * 8;
  const paddedLen = Math.ceil((data.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(data);
  padded[data.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
  view.setUint32(paddedLen - 4, bitLen >>> 0, false);

  const w = new Uint32Array(64);
  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      w[i] = view.getUint32(offset + i * 4, false);
    }
    for (let i = 16; i < 64; i += 1) {
      const s0 =
        ((w[i - 15]! >>> 7) | (w[i - 15]! << 25)) ^
        ((w[i - 15]! >>> 18) | (w[i - 15]! << 14)) ^
        (w[i - 15]! >>> 3);
      const s1 =
        ((w[i - 2]! >>> 17) | (w[i - 2]! << 15)) ^
        ((w[i - 2]! >>> 19) | (w[i - 2]! << 13)) ^
        (w[i - 2]! >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0;
    }

    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;

    for (let i = 0; i < 64; i += 1) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + S1 + ch + SHA256_K[i]! + w[i]!) >>> 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;

      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }

    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }

  const out = new Uint8Array(32);
  const outView = new DataView(out.buffer);
  outView.setUint32(0, h0, false);
  outView.setUint32(4, h1, false);
  outView.setUint32(8, h2, false);
  outView.setUint32(12, h3, false);
  outView.setUint32(16, h4, false);
  outView.setUint32(20, h5, false);
  outView.setUint32(24, h6, false);
  outView.setUint32(28, h7, false);
  return out;
}

/**
 * Locally derives a 6-digit (`XXX-XXX`) pairing safety code from the scanned host X25519
 * public key and this mobile device's X25519 public key. Never trusts the untrusted
 * `safety_code` field from the QR payload alone.
 */
export function deriveDevicePairingSafetyCode(
  hostX25519PubB64: string,
  deviceX25519PubB64: string,
): string {
  const hostKey = hostX25519PubB64.trim();
  const deviceKey = deviceX25519PubB64.trim();
  if (!X25519_PUB_B64_RE.test(hostKey)) {
    throw new Error("Cannot derive safety code: invalid host X25519 public key.");
  }
  if (!deviceKey) {
    throw new Error("Cannot derive safety code: local device X25519 public key is missing.");
  }
  const preimage = new TextEncoder().encode(
    `waylode-pairing-safety-code/v1\0${hostKey}\0${deviceKey}`,
  );
  const digest = sha256Bytes(preimage);
  const num =
    (((digest[0]! << 24) | (digest[1]! << 16) | (digest[2]! << 8) | digest[3]!) >>> 0) %
    1_000_000;
  const padded = String(num).padStart(6, "0");
  return `${padded.slice(0, 3)}-${padded.slice(3)}`;
}

export interface ApprovalResolutionCopy {
  readonly title: string;
  readonly body: string;
  readonly tone: "success" | "info" | "warning" | "danger";
  readonly mobileConfirmed: boolean;
}

/**
 * Maps an authoritative `ApprovalResolvedEvent` to distinct operator copy so mobile
 * never conflates a mobile-applied decision with desktop resolution, cancellation, or expiry.
 */
export function describeApprovalResolution(
  resolved: ApprovalResolvedEvent,
  deviceId: string,
): ApprovalResolutionCopy {
  if (resolved.outcome === "applied" && resolved.resolved_by === deviceId) {
    return {
      title: "Confirmed by Host",
      body: `Desktop host ${resolved.host_id} applied your hardware-signed ${resolved.applied_decision ?? "decision"} from this device.${resolved.reason ? ` ${resolved.reason}` : ""}`,
      tone: "success",
      mobileConfirmed: true,
    };
  }
  if (resolved.outcome === "applied") {
    return {
      title: "Desktop Resolved",
      body: `Resolved on desktop (${resolved.resolved_by ?? resolved.host_id})${resolved.applied_decision ? ` with ${resolved.applied_decision}` : ""} before this phone's decision was applied.${resolved.reason ? ` ${resolved.reason}` : ""}`,
      tone: "info",
      mobileConfirmed: false,
    };
  }
  if (resolved.outcome === "not_applied") {
    return {
      title: "Decision Not Applied",
      body:
        resolved.reason ??
        "This approval ticket was already resolved or cancelled at your desktop before your signed decision arrived.",
      tone: "warning",
      mobileConfirmed: false,
    };
  }
  if (resolved.outcome === "expired") {
    return {
      title: "Ticket Expired",
      body:
        resolved.reason ??
        "This approval ticket expired before a decision could be applied by the host.",
      tone: "warning",
      mobileConfirmed: false,
    };
  }
  if (resolved.outcome === "cancelled") {
    return {
      title: "Ticket Cancelled",
      body:
        resolved.reason ??
        "This approval request was cancelled on desktop (user returned or pressed Esc/Ctrl-C).",
      tone: "warning",
      mobileConfirmed: false,
    };
  }
  if (resolved.outcome === "revoked") {
    return {
      title: "Device Revoked",
      body:
        resolved.reason ??
        "This device's approval certificate was revoked before the host could apply the decision.",
      tone: "danger",
      mobileConfirmed: false,
    };
  }
  return {
    title: "Decision Rejected",
    body: resolved.reason ?? "The host rejected this approval decision.",
    tone: "danger",
    mobileConfirmed: false,
  };
}