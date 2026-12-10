/**
 * Canonical wire types mirroring `src-tauri/crates/waylode-protocol/src/wire.rs` (`GPTF` v1).
 *
 * Pure TypeScript — zero Svelte, DOM, or Tauri imports.
 */

export const GPTF_VERSION = 1 as const;
export const MAX_CERT_TTL_SECS = 30 * 24 * 60 * 60;
export const MAX_CONTROL_FRAME_BYTES = 64 * 1024;
export const MAX_PTY_FRAME_BYTES = 16 * 1024;
export const MAX_PREVIEW_CT_BYTES = 2048;

export type FrameClass = "control" | "approval" | "pty";

export interface OuterFrame {
  v: 1;
  frame_id: string;
  stream_id: string;
  seq: number;
  from_device: string;
  to_devices: string[];
  ttl_sec: number;
  class: FrameClass;
  ciphertext_b64: string;
}

export type WakePushKind = "approval" | "attention";

export interface WakePushFrame {
  v: 1;
  kind: WakePushKind;
  host_device: string;
  stream_seq: number;
  expires_at: number;
  preview_ct_b64?: string;
}

export type ApprovalChannel =
  | "presence_gated_hook"
  | "codex_app_server"
  | "codex_tui_hook"
  | "manvi_policy"
  | "native_only"
  | "pty_human"
  | "observe_only";

export interface CapabilitySet {
  harness: string;
  approval_channel: ApprovalChannel;
  supports_remote_approval: boolean;
  supports_active_steering: boolean;
  supports_idle_wake: boolean;
  /** True when the host can interrupt an active turn for this session. */
  supports_interrupt?: boolean;
  /** True when the host can stop this session or its sub-agents. */
  supports_stop?: boolean;
  /** True when the host can pause this session. */
  supports_pause?: boolean;
  /** True when the host can resume a paused session. */
  supports_resume?: boolean;
  /** True when curated host Git actions are available for this session's worktree. */
  supports_git_actions?: boolean;
  /** True when tool calls are not remotely gated (must show `"ungated"` badge on mobile). */
  ungated: boolean;
  queued_steering_ttl_sec?: number;
  /** Default false; true only after explicit Desktop-granted time-boxed RCE consent (Opus P0-7). */
  pty_input_enabled: boolean;
}

export type ControlCapability = CapabilitySet;

export interface SubagentSummary {
  agent_id: string;
  parent_session_id: string;
  kind: string;
  status: string;
  label?: string;
  /** False when the sub-agent runs without live attention telemetry (surfaces under "Gaps"). */
  attention_observed?: boolean;
  started_at_ms: number;
  updated_at_ms: number;
}

export interface SessionSnapshot {
  session_key: string;
  repo_path: string;
  repo_label: string;
  worktree_path: string;
  branch?: string;
  harness: string;
  title: string;
  presence: string;
  fully_idle: boolean;
  provider_session_id?: string;
  attention?: string;
  attention_detail?: string;
  capabilities: CapabilitySet;
  active_subagents: SubagentSummary[];
  pending_approval_ids: string[];
  dirty_files?: number;
  updated_at_ms: number;
}

export interface ApprovalTicket {
  ticket_id: string;
  host_id: string;
  session_id: string;
  /** Canonical deduplication key `"<session_id>:<input_sha256>"` (Opus P0-2). */
  dedup_key: string;
  harness: string;
  channel: ApprovalChannel;
  tool_name: string;
  tool_input: unknown;
  cwd: string;
  input_sha256: string;
  summary?: string;
  repo_label?: string;
  issued_at: number;
  expires_at: number;
}

/**
 * STRICTLY `allow_once | deny | deny_and_interrupt` (Opus P0-4).
 * Never `updatedInput` or `updatedPermissions`.
 */
export const APPROVAL_DECISION_KINDS = [
  "allow_once",
  "deny",
  "deny_and_interrupt",
] as const;

export type ApprovalDecisionKind = (typeof APPROVAL_DECISION_KINDS)[number];

export interface SignedApprovalDecision {
  host_id: string;
  ticket_id: string;
  input_sha256: string;
  decision: ApprovalDecisionKind;
  nonce: string;
  issued_at: number;
  expires_at: number;
  device_id: string;
  sig_p256_der_b64: string;
}

const ALLOWED_DECISION_KEYS = new Set<string>([
  "host_id",
  "ticket_id",
  "input_sha256",
  "decision",
  "nonce",
  "issued_at",
  "expires_at",
  "device_id",
  "sig_p256_der_b64",
]);

export function isValidApprovalDecisionKind(
  value: unknown,
): value is ApprovalDecisionKind {
  return (
    value === "allow_once" ||
    value === "deny" ||
    value === "deny_and_interrupt"
  );
}

/**
 * Defense-in-depth boundary check rejecting `updatedInput`, `updatedPermissions`,
 * or any unknown key on a `SignedApprovalDecision` before transmission (Opus P0-4).
 */
export function assertCleanSignedApprovalDecision(
  candidate: unknown,
): asserts candidate is SignedApprovalDecision {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SignedApprovalDecision must be a plain object");
  }
  const obj = candidate as Record<string, unknown>;
  for (const key of Object.keys(obj)) {
    if (!ALLOWED_DECISION_KEYS.has(key)) {
      throw new Error(`Forbidden field on SignedApprovalDecision: ${key}`);
    }
  }
  if (!isValidApprovalDecisionKind(obj.decision)) {
    throw new Error(`Invalid ApprovalDecisionKind: ${String(obj.decision)}`);
  }
}

export type ApprovalOutcome =
  | "applied"
  | "not_applied"
  | "expired"
  | "cancelled"
  | "rejected"
  | "revoked";

export interface ApprovalResolvedEvent {
  ticket_id: string;
  host_id: string;
  outcome: ApprovalOutcome;
  applied_decision?: ApprovalDecisionKind;
  resolved_by?: string;
  reason?: string;
  resolved_at: number;
}

export type SteeringDeliveryMode =
  | "immediate"
  | "queued_next_turn"
  | "wake_resume"
  | "unsupported";

export interface SteeringPreviewReq {
  request_id: string;
  session_key: string;
  text: string;
}

export interface SteeringPreviewResp {
  request_id: string;
  session_key: string;
  expect_route: string;
  delivery_mode: SteeringDeliveryMode;
  queued_ttl_sec?: number;
  confirm_token?: string;
  warning?: string;
}

export interface SignedSteeringConfirm {
  host_id: string;
  session_key: string;
  request_id: string;
  expect_route: string;
  text_sha256: string;
  issued_at: number;
  expires_at: number;
  nonce: string;
  device_id: string;
  sig_p256_der_b64: string;
}

const ALLOWED_STEERING_SIGN_KEYS = new Set<string>([
  "host_id",
  "session_key",
  "request_id",
  "expect_route",
  "text_sha256",
  "issued_at",
  "expires_at",
  "nonce",
  "device_id",
  "sig_p256_der_b64",
]);

/**
 * Defense-in-depth boundary check rejecting unexpected keys on `SignedSteeringConfirm`
 * before transmission (Opus review #23).
 */
export function assertCleanSignedSteeringConfirm(
  candidate: unknown,
): asserts candidate is SignedSteeringConfirm {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SignedSteeringConfirm must be a plain object");
  }
  const obj = candidate as Record<string, unknown>;
  for (const key of Object.keys(obj)) {
    if (!ALLOWED_STEERING_SIGN_KEYS.has(key)) {
      throw new Error(`Forbidden field on SignedSteeringConfirm: ${key}`);
    }
  }
  if (
    typeof obj.text_sha256 !== "string" ||
    !/^[0-9a-f]{64}$/.test(obj.text_sha256)
  ) {
    throw new Error("SignedSteeringConfirm.text_sha256 must be 64 lowercase hex chars");
  }
}

export interface SteeringConfirmReq {
  request_id: string;
  session_key: string;
  expect_route: string;
  text: string;
  confirm_token?: string;
  /** Hardware P-256 signed steering confirmation required for `HumanConfirmed` provenance. */
  signed?: SignedSteeringConfirm;
}

export type SteeringStatus = "delivered" | "queued" | "expired" | "rejected";

export interface SteeringConfirmResp {
  request_id: string;
  session_key: string;
  status: SteeringStatus;
  route_used?: string;
  expires_at?: number;
  reason?: string;
}

export interface DiffHunkFile {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  hunk: string;
  truncated: boolean;
  binary: boolean;
}

export interface WorkspaceDiffReq {
  request_id: string;
  session_key: string;
  cursor?: string;
  max_files?: number;
  max_bytes?: number;
}

export interface WorkspaceDiffResp {
  request_id: string;
  session_key: string;
  files: DiffHunkFile[];
  total_files: number;
  next_cursor?: string;
  truncated: boolean;
  truncation_reason?: string;
}

export interface BlastRadiusSummary {
  target_files: string[];
  impacted_files: string[];
  impacted_count: number;
  high_risk_files: string[];
  summary_text: string;
}

export interface BlastRadiusReq {
  request_id: string;
  session_key: string;
  target_files?: string[];
}

export interface BlastRadiusResp {
  request_id: string;
  session_key: string;
  available: boolean;
  summary?: BlastRadiusSummary;
  reason?: string;
}

export const AGENT_LIFECYCLE_ACTIONS = [
  "interrupt",
  "stop",
  "pause",
  "resume",
] as const;

export type AgentLifecycleAction = (typeof AGENT_LIFECYCLE_ACTIONS)[number];

export type AgentLifecycleStatus =
  | "applied"
  | "rejected"
  | "unsupported"
  | "expired"
  | "revoked";

export interface SignedAgentLifecycle {
  host_id: string;
  session_key: string;
  subagent_id?: string;
  request_id: string;
  action: AgentLifecycleAction;
  issued_at: number;
  expires_at: number;
  nonce: string;
  device_id: string;
  sig_p256_der_b64: string;
}

const ALLOWED_LIFECYCLE_SIGN_KEYS = new Set<string>([
  "host_id",
  "session_key",
  "subagent_id",
  "request_id",
  "action",
  "issued_at",
  "expires_at",
  "nonce",
  "device_id",
  "sig_p256_der_b64",
]);

export function isValidAgentLifecycleAction(
  value: unknown,
): value is AgentLifecycleAction {
  return (
    value === "interrupt" ||
    value === "stop" ||
    value === "pause" ||
    value === "resume"
  );
}

/**
 * Defense-in-depth boundary check rejecting unexpected keys or invalid actions
 * on `SignedAgentLifecycle` before transmission.
 */
export function assertCleanSignedAgentLifecycle(
  candidate: unknown,
): asserts candidate is SignedAgentLifecycle {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SignedAgentLifecycle must be a plain object");
  }
  const obj = candidate as Record<string, unknown>;
  for (const key of Object.keys(obj)) {
    if (!ALLOWED_LIFECYCLE_SIGN_KEYS.has(key)) {
      throw new Error(`Forbidden field on SignedAgentLifecycle: ${key}`);
    }
  }
  if (!isValidAgentLifecycleAction(obj.action)) {
    throw new Error(`Invalid AgentLifecycleAction: ${String(obj.action)}`);
  }
  if (typeof obj.nonce !== "string" || obj.nonce.length === 0) {
    throw new Error("SignedAgentLifecycle.nonce must be a non-empty string");
  }
  if (
    typeof obj.sig_p256_der_b64 !== "string" ||
    obj.sig_p256_der_b64.length === 0
  ) {
    throw new Error(
      "SignedAgentLifecycle.sig_p256_der_b64 must be a non-empty string",
    );
  }
}

export interface AgentLifecycleReq {
  request_id: string;
  session_key: string;
  subagent_id?: string;
  action: AgentLifecycleAction;
  signed: SignedAgentLifecycle;
}

export interface AgentLifecycleResp {
  request_id: string;
  session_key: string;
  subagent_id?: string;
  action: AgentLifecycleAction;
  status: AgentLifecycleStatus;
  presence?: string;
  reason?: string;
}

export const GIT_ACTION_KINDS = [
  "stash_save",
  "quick_commit",
  "branch_checkout",
  "branch_create",
] as const;

export type GitActionKind = (typeof GIT_ACTION_KINDS)[number];

export type GitActionStatus = "applied" | "rejected" | "expired" | "revoked";

export interface GitActionPreviewReq {
  request_id: string;
  session_key: string;
  action: GitActionKind;
  message?: string;
  branch_name?: string;
  start_point?: string;
}

export interface GitActionPreviewResp {
  request_id: string;
  session_key: string;
  action: GitActionKind;
  allowed: boolean;
  confirm_token?: string;
  params_sha256: string;
  current_branch?: string;
  dirty_files: number;
  affected_files: string[];
  warning?: string;
  reason?: string;
}

export interface SignedGitActionConfirm {
  host_id: string;
  session_key: string;
  request_id: string;
  action: GitActionKind;
  params_sha256: string;
  issued_at: number;
  expires_at: number;
  nonce: string;
  device_id: string;
  sig_p256_der_b64: string;
}

const ALLOWED_GIT_ACTION_SIGN_KEYS = new Set<string>([
  "host_id",
  "session_key",
  "request_id",
  "action",
  "params_sha256",
  "issued_at",
  "expires_at",
  "nonce",
  "device_id",
  "sig_p256_der_b64",
]);

export function isValidGitActionKind(value: unknown): value is GitActionKind {
  return (
    value === "stash_save" ||
    value === "quick_commit" ||
    value === "branch_checkout" ||
    value === "branch_create"
  );
}

/**
 * Defense-in-depth boundary check rejecting unexpected keys, invalid actions,
 * or malformed `params_sha256` on `SignedGitActionConfirm` before transmission.
 */
export function assertCleanSignedGitActionConfirm(
  candidate: unknown,
): asserts candidate is SignedGitActionConfirm {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SignedGitActionConfirm must be a plain object");
  }
  const obj = candidate as Record<string, unknown>;
  for (const key of Object.keys(obj)) {
    if (!ALLOWED_GIT_ACTION_SIGN_KEYS.has(key)) {
      throw new Error(`Forbidden field on SignedGitActionConfirm: ${key}`);
    }
  }
  if (!isValidGitActionKind(obj.action)) {
    throw new Error(`Invalid GitActionKind: ${String(obj.action)}`);
  }
  if (
    typeof obj.params_sha256 !== "string" ||
    !/^[0-9a-f]{64}$/.test(obj.params_sha256)
  ) {
    throw new Error(
      "SignedGitActionConfirm.params_sha256 must be 64 lowercase hex chars",
    );
  }
  if (typeof obj.nonce !== "string" || obj.nonce.length === 0) {
    throw new Error("SignedGitActionConfirm.nonce must be a non-empty string");
  }
  if (
    typeof obj.sig_p256_der_b64 !== "string" ||
    obj.sig_p256_der_b64.length === 0
  ) {
    throw new Error(
      "SignedGitActionConfirm.sig_p256_der_b64 must be a non-empty string",
    );
  }
}

export interface GitActionConfirmReq {
  request_id: string;
  session_key: string;
  action: GitActionKind;
  message?: string;
  branch_name?: string;
  start_point?: string;
  confirm_token?: string;
  signed: SignedGitActionConfirm;
}

export interface GitActionConfirmResp {
  request_id: string;
  session_key: string;
  action: GitActionKind;
  status: GitActionStatus;
  branch?: string;
  dirty_files?: number;
  output?: string;
  reason?: string;
}

export type DeviceKind = "desktop" | "mobile";

export interface DeviceCertificate {
  version: number;
  device_id: string;
  kind: DeviceKind;
  name: string;
  ed25519_pub_b64: string;
  x25519_pub_b64: string;
  approval_pub_p256_b64?: string;
  created_at: number;
  expires_at: number;
  identity_sig_b64: string;
}

export interface SignedRevocationList {
  version: number;
  issued_at: number;
  expires_at: number;
  revoked_device_ids: string[];
  identity_sig_b64: string;
}

export type ControlPlaneEvent =
  | {
      type: "inbox_snapshot";
      host_id: string;
      host_epoch: number;
      seq: number;
      sessions: SessionSnapshot[];
      open_approvals: ApprovalTicket[];
      generated_at_ms: number;
    }
  | {
      type: "session_delta";
      host_id: string;
      session: SessionSnapshot;
    }
  | {
      type: "approval_created";
      ticket: ApprovalTicket;
    }
  | {
      type: "approval_decide";
      decision: SignedApprovalDecision;
    }
  | {
      type: "approval_resolved";
      resolved: ApprovalResolvedEvent;
    }
  | {
      type: "steering_preview_req";
      req: SteeringPreviewReq;
    }
  | {
      type: "steering_preview_resp";
      resp: SteeringPreviewResp;
    }
  | {
      type: "steering_confirm_req";
      req: SteeringConfirmReq;
    }
  | {
      type: "steering_confirm_resp";
      resp: SteeringConfirmResp;
    }
  | {
      type: "steering_expired";
      request_id: string;
      session_key: string;
      expired_at: number;
    }
  | {
      type: "workspace_diff_req";
      req: WorkspaceDiffReq;
    }
  | {
      type: "workspace_diff_resp";
      resp: WorkspaceDiffResp;
    }
  | {
      type: "blast_radius_req";
      req: BlastRadiusReq;
    }
  | {
      type: "blast_radius_resp";
      resp: BlastRadiusResp;
    }
  | {
      type: "agent_lifecycle_req";
      req: AgentLifecycleReq;
    }
  | {
      type: "agent_lifecycle_resp";
      resp: AgentLifecycleResp;
    }
  | {
      type: "git_action_preview_req";
      req: GitActionPreviewReq;
    }
  | {
      type: "git_action_preview_resp";
      resp: GitActionPreviewResp;
    }
  | {
      type: "git_action_confirm_req";
      req: GitActionConfirmReq;
    }
  | {
      type: "git_action_confirm_resp";
      resp: GitActionConfirmResp;
    }
  | {
      type: "cursor_gap";
      current_epoch: number;
      oldest_available_seq: number;
      latest_seq: number;
    }
  | {
      type: "snapshot_resync_req";
      request_id: string;
    }
  | {
      type: "pty_output";
      session_key: string;
      chunk_seq: number;
      data_b64: string;
    }
  | {
      type: "pty_input";
      session_key: string;
      consent_grant_id: string;
      data_b64: string;
    }
  | {
      type: "revocation_list_update";
      list: SignedRevocationList;
    }
  | {
      type: "ping";
      ts_ms: number;
    }
  | {
      type: "pong";
      ts_ms: number;
    };
