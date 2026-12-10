/**
 * Mobile protocol types unified with canonical `@waylode/core/protocol` wire definitions
 * (`packages/waylode-core/src/protocol/types.ts` <-> `src-tauri/crates/waylode-protocol/src/wire.rs`).
 *
 * Mobile-only UI/pairing helper types (`CapabilityBadge`, `ProbeGap`, `PtyConsentGrant`,
 * `PairedDeviceInfo`, `PairingQrPayload`, `BannerAlert`) and helpers remain here without
 * duplicating wire structs.
 */
import {
  AGENT_LIFECYCLE_ACTIONS,
  APPROVAL_DECISION_KINDS,
  GIT_ACTION_KINDS,
  GPTF_VERSION,
  MAX_CERT_TTL_SECS,
  MAX_CONTROL_FRAME_BYTES,
  MAX_PREVIEW_CT_BYTES,
  MAX_PTY_FRAME_BYTES,
  assertCleanSignedAgentLifecycle,
  assertCleanSignedApprovalDecision,
  assertCleanSignedGitActionConfirm,
  assertCleanSignedSteeringConfirm,
  isValidAgentLifecycleAction,
  isValidApprovalDecisionKind,
  isValidGitActionKind,
  type AgentLifecycleAction,
  type AgentLifecycleReq,
  type AgentLifecycleResp,
  type AgentLifecycleStatus,
  type ApprovalChannel,
  type ApprovalDecisionKind,
  type ApprovalOutcome,
  type ApprovalResolvedEvent,
  type ApprovalTicket,
  type BlastRadiusReq,
  type BlastRadiusResp,
  type BlastRadiusSummary,
  type CapabilitySet,
  type ControlPlaneEvent as CoreControlPlaneEvent,
  type DeviceCertificate,
  type DeviceKind,
  type DiffHunkFile,
  type FrameClass,
  type GitActionConfirmReq,
  type GitActionConfirmResp,
  type GitActionKind,
  type GitActionPreviewReq,
  type GitActionPreviewResp,
  type GitActionStatus,
  type OuterFrame,
  type SessionSnapshot as CoreSessionSnapshot,
  type SignedAgentLifecycle,
  type SignedApprovalDecision,
  type SignedGitActionConfirm,
  type SignedRevocationList,
  type SignedSteeringConfirm,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SteeringStatus,
  type SubagentSummary,
  type WakePushFrame,
  type WakePushKind,
  type WorkspaceDiffReq,
  type WorkspaceDiffResp,
} from "@waylode/core/protocol";
import {
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedGitActionConfirm,
  assertValidSignedSteeringConfirm,
  type DevicePublicKeys,
} from "@waylode/crypto";

export {
  AGENT_LIFECYCLE_ACTIONS,
  APPROVAL_DECISION_KINDS,
  GIT_ACTION_KINDS,
  GPTF_VERSION,
  MAX_CERT_TTL_SECS,
  MAX_CONTROL_FRAME_BYTES,
  MAX_PREVIEW_CT_BYTES,
  MAX_PTY_FRAME_BYTES,
  assertCleanSignedAgentLifecycle,
  assertCleanSignedApprovalDecision,
  assertCleanSignedGitActionConfirm,
  assertCleanSignedSteeringConfirm,
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedGitActionConfirm,
  assertValidSignedSteeringConfirm,
  isValidAgentLifecycleAction,
  isValidApprovalDecisionKind,
  isValidGitActionKind,
  type AgentLifecycleAction,
  type AgentLifecycleReq,
  type AgentLifecycleResp,
  type AgentLifecycleStatus,
  type ApprovalChannel,
  type ApprovalDecisionKind,
  type ApprovalOutcome,
  type ApprovalResolvedEvent,
  type ApprovalTicket,
  type BlastRadiusReq,
  type BlastRadiusResp,
  type BlastRadiusSummary,
  type CapabilitySet,
  type CoreControlPlaneEvent,
  type DeviceCertificate,
  type DeviceKind,
  type DevicePublicKeys,
  type DiffHunkFile,
  type FrameClass,
  type GitActionConfirmReq,
  type GitActionConfirmResp,
  type GitActionKind,
  type GitActionPreviewReq,
  type GitActionPreviewResp,
  type GitActionStatus,
  type OuterFrame,
  type SignedAgentLifecycle,
  type SignedApprovalDecision,
  type SignedGitActionConfirm,
  type SignedRevocationList,
  type SignedSteeringConfirm,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SteeringStatus,
  type SubagentSummary,
  type WakePushFrame,
  type WakePushKind,
  type WorkspaceDiffReq,
  type WorkspaceDiffResp,
};

export type HarnessKind = "claude" | "antigravity" | "codex" | "manvi" | string;

/**
 * Lightweight session snapshot derived from canonical `@waylode/core/protocol` `SessionSnapshot`
 * with optional mobile host attribution (`host_id`). Diff hunks and blast-radius summaries are
 * never embedded in `SessionSnapshot` — they are fetched on demand via `workspace_diff_req` and
 * `blast_radius_req`.
 */
export type SessionSnapshot = CoreSessionSnapshot & {
  readonly host_id?: string;
};

export type DeviceCertificateV2 = DeviceCertificate;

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

export type ProbeGapKind = "failed" | "skipped" | "truncated" | "stale";

export interface ProbeGap {
  readonly id: string;
  readonly repo_path: string;
  readonly label: string;
  readonly kind: ProbeGapKind;
  readonly reason: string;
}

export interface PtyConsentGrant {
  readonly session_key: string;
  readonly host_id: string;
  readonly device_id: string;
  readonly scope: "pty.input";
  readonly granted_at_ms: number;
  readonly expires_at_ms: number;
  readonly audit_id: string;
}

export interface PairedDeviceInfo {
  readonly device_id: string;
  readonly name: string;
  readonly kind: DeviceKind;
  readonly approval_pub_p256_b64?: string;
  readonly hardware_backed: boolean;
  readonly expires_at: number;
  readonly revoked: boolean;
}

export interface PairingQrPayload {
  readonly v: 1;
  readonly host_id: string;
  readonly relay_url: string;
  readonly host_x25519_pub_b64: string;
  readonly pairing_token: string;
  readonly safety_code: string;
  readonly expires_at_ms: number;
}

/**
 * Mobile control-plane event union: canonical `@waylode/core/protocol` `ControlPlaneEvent`
 * plus mobile-specific PTY consent & legacy snapshot extensions.
 */
export type ControlPlaneEvent =
  | CoreControlPlaneEvent
  | {
      readonly type: "inbox_snapshot";
      readonly host_id?: string;
      readonly host_epoch: number;
      readonly seq: number;
      readonly sessions: readonly SessionSnapshot[];
      readonly open_approvals?: readonly ApprovalTicket[];
      readonly open_tickets?: readonly ApprovalTicket[];
      readonly probe_gaps?: readonly ProbeGap[];
      readonly pty_grants?: readonly PtyConsentGrant[];
      readonly paired_devices?: readonly PairedDeviceInfo[];
      readonly generated_at_ms?: number;
    }
  | {
      readonly type: "session_delta";
      readonly host_id?: string;
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly session: SessionSnapshot;
    }
  | {
      readonly type: "approval_created";
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly ticket: ApprovalTicket;
    }
  | ({
      readonly type: "approval_resolved";
      readonly host_epoch?: number;
      readonly seq?: number;
    } & ApprovalResolvedEvent)
  | {
      readonly type: "steering_preview_resp";
      readonly payload: SteeringPreviewResp;
    }
  | {
      readonly type: "steering_confirm_resp";
      readonly payload: SteeringConfirmResp;
    }
  | {
      readonly type: "steering_expired";
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly request_id: string;
      readonly session_key: string;
      readonly harness?: HarnessKind;
      readonly message?: string;
      readonly expired_at?: number;
    }
  | {
      readonly type: "snapshot_resync_req";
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
      readonly type: "pty_output";
      readonly host_epoch?: number;
      readonly seq?: number;
      readonly session_key: string;
      readonly chunk_b64?: string;
      readonly data_b64?: string;
    }
  | {
      readonly type: "revocation_list_update";
      readonly revocation_list: SignedRevocationList;
    };

export interface BannerAlert {
  readonly id: string;
  readonly severity: "info" | "warning" | "error";
  readonly kind:
    | "not_applied"
    | "steering_expired"
    | "cursor_gap"
    | "revoked"
    | "pty_locked";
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
          session.harness === "antigravity"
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

/** A pairing QR is single-use and short-lived: reject anything valid for longer. */
export const PAIRING_QR_MAX_TTL_MS = 10 * 60 * 1000;
const PAIRING_TOKEN_RE = /^[A-Za-z0-9_-]{22,128}$/;
/** Canonical standard base64 of exactly 32 bytes: 43 chars plus one "=" (last char's low 2 bits are zero). */
const X25519_PUB_B64_RE = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;
const SAFETY_CODE_RE = /^\d{3}-\d{3}$/;

/**
 * Validates and parses a QR pairing payload scanned on Pair screen.
 *
 * SECURITY: pairing must not be wired to enrollment until the phone derives the
 * safety code itself from the host key (host_x25519_pub_b64). Today safety_code
 * is read from the same untrusted payload, so showing it proves nothing.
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
  if (!PAIRING_TOKEN_RE.test(obj.pairing_token as string)) {
    throw invalid("pairing_token", "must be base64url, 22 to 128 characters");
  }
  if (!SAFETY_CODE_RE.test(obj.safety_code as string)) {
    throw invalid("safety_code", "must look like 123-456");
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
