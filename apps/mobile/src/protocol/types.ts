import {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type DevicePublicKeys,
} from "@waylode/crypto";
import {
  APPROVAL_CHANNELS,
  APPROVAL_DECISION_KINDS,
  APPROVAL_OUTCOMES,
  CLOCK_SKEW_SECS,
  CONTROL_PLANE_EVENT_TYPES,
  DEVICE_KINDS,
  FRAME_CLASSES,
  GPTF_VERSION,
  MAX_CERT_TTL_SECS,
  MAX_CONTROL_FRAME_BYTES,
  MAX_PREVIEW_CT_BYTES,
  MAX_PTY_FRAME_BYTES,
  STEERING_DELIVERY_MODES,
  STEERING_STATUSES,
  WAKE_PUSH_KINDS,
  WireSchemaValidationError,
  assertCleanSignedApprovalDecision,
  assertCleanSignedSteeringConfirm,
  assertControlPlaneEvent,
  isApprovalChannel,
  isApprovalDecisionKind,
  isApprovalOutcome,
  isApprovalResolvedEvent,
  isApprovalTicket,
  isCapabilitySet,
  isControlPlaneEvent,
  isDeviceCertificate,
  isDeviceKind,
  isFrameClass,
  isOuterFrame,
  isSessionSnapshot,
  isSignedApprovalDecision,
  isSignedRevocationList,
  isSignedSteeringConfirm,
  isSteeringConfirmReq,
  isSteeringConfirmResp,
  isSteeringDeliveryMode,
  isSteeringPreviewReq,
  isSteeringPreviewResp,
  isSteeringStatus,
  isSubagentSummary,
  isValidApprovalDecisionKind,
  isWakePushFrame,
  isWakePushKind,
  parseApprovalChannel,
  parseApprovalDecisionKind,
  parseApprovalOutcome,
  parseApprovalResolvedEvent,
  parseApprovalTicket,
  parseCapabilitySet,
  parseControlPlaneEvent,
  parseDeviceCertificate,
  parseDeviceKind,
  parseFrameClass,
  parseOuterFrame,
  parseSessionSnapshot,
  parseSignedApprovalDecision,
  parseSignedRevocationList,
  parseSignedSteeringConfirm,
  parseSteeringConfirmReq,
  parseSteeringConfirmResp,
  parseSteeringDeliveryMode,
  parseSteeringPreviewReq,
  parseSteeringPreviewResp,
  parseSteeringStatus,
  parseSubagentSummary,
  parseWakePushFrame,
  parseWakePushKind,
  type ApprovalChannel,
  type ApprovalDecisionKind,
  type ApprovalOutcome,
  type ApprovalResolvedEvent,
  type ApprovalTicket,
  type CapabilitySet,
  type ControlPlaneEvent,
  type DeviceCertificate,
  type DeviceKind,
  type FrameClass,
  type OuterFrame,
  type SessionSnapshot as WireSessionSnapshot,
  type SignedApprovalDecision,
  type SignedRevocationList,
  type SignedSteeringConfirm,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SteeringStatus,
  type SubagentSummary as WireSubagentSummary,
  type WakePushFrame,
  type WakePushKind,
} from "@waylode/core/protocol";

export {
  APPROVAL_CHANNELS,
  APPROVAL_DECISION_KINDS,
  APPROVAL_OUTCOMES,
  CLOCK_SKEW_SECS,
  CONTROL_PLANE_EVENT_TYPES,
  DEVICE_KINDS,
  FRAME_CLASSES,
  GPTF_VERSION,
  MAX_CERT_TTL_SECS,
  MAX_CONTROL_FRAME_BYTES,
  MAX_PREVIEW_CT_BYTES,
  MAX_PTY_FRAME_BYTES,
  STEERING_DELIVERY_MODES,
  STEERING_STATUSES,
  WAKE_PUSH_KINDS,
  WireSchemaValidationError,
  assertCleanSignedApprovalDecision,
  assertCleanSignedSteeringConfirm,
  assertControlPlaneEvent,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  isApprovalChannel,
  isApprovalDecisionKind,
  isApprovalOutcome,
  isApprovalResolvedEvent,
  isApprovalTicket,
  isCapabilitySet,
  isControlPlaneEvent,
  isDeviceCertificate,
  isDeviceKind,
  isFrameClass,
  isOuterFrame,
  isSessionSnapshot,
  isSignedApprovalDecision,
  isSignedRevocationList,
  isSignedSteeringConfirm,
  isSteeringConfirmReq,
  isSteeringConfirmResp,
  isSteeringDeliveryMode,
  isSteeringPreviewReq,
  isSteeringPreviewResp,
  isSteeringStatus,
  isSubagentSummary,
  isValidApprovalDecisionKind,
  isWakePushFrame,
  isWakePushKind,
  parseApprovalChannel,
  parseApprovalDecisionKind,
  parseApprovalOutcome,
  parseApprovalResolvedEvent,
  parseApprovalTicket,
  parseCapabilitySet,
  parseControlPlaneEvent,
  parseDeviceCertificate,
  parseDeviceKind,
  parseFrameClass,
  parseOuterFrame,
  parseSessionSnapshot,
  parseSignedApprovalDecision,
  parseSignedRevocationList,
  parseSignedSteeringConfirm,
  parseSteeringConfirmReq,
  parseSteeringConfirmResp,
  parseSteeringDeliveryMode,
  parseSteeringPreviewReq,
  parseSteeringPreviewResp,
  parseSteeringStatus,
  parseSubagentSummary,
  parseWakePushFrame,
  parseWakePushKind,
  type ApprovalChannel,
  type ApprovalDecisionKind,
  type ApprovalOutcome,
  type ApprovalResolvedEvent,
  type ApprovalTicket,
  type CapabilitySet,
  type ControlPlaneEvent,
  type DeviceCertificate,
  type DeviceKind,
  type DevicePublicKeys,
  type FrameClass,
  type OuterFrame,
  type SignedApprovalDecision,
  type SignedRevocationList,
  type SignedSteeringConfirm,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringDeliveryMode,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type SteeringStatus,
  type WakePushFrame,
  type WakePushKind,
  type WireSessionSnapshot,
  type WireSubagentSummary,
};

/** Canonical harness identifiers matching `src-tauri/crates/waylode-protocol/src/wire.rs`. */
export type HarnessKind = "claude" | "agy" | "codex" | "manvi";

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

export interface BlastRadiusSummary {
  readonly target_symbol: string;
  readonly impacted_files: readonly string[];
  readonly direct_callers: number;
  readonly affected_tests: readonly string[];
  readonly unattributed_count: number;
  readonly walk_incomplete: boolean;
  readonly truncated: boolean;
}

export interface DiffHunkFile {
  readonly path: string;
  readonly additions: number;
  readonly deletions: number;
  readonly unified_diff: string;
}

/**
 * Generated wire `SubagentSummary` with optional mobile UI attention metadata.
 */
export type SubagentSummary = WireSubagentSummary & {
  readonly attention_observed?: boolean;
};

/**
 * Generated wire `SessionSnapshot` optionally hydrated with mobile detail-view enrichments.
 */
export type SessionSnapshot = Omit<WireSessionSnapshot, "active_subagents"> & {
  readonly active_subagents: SubagentSummary[];
  readonly host_id?: string;
  readonly blast_radius?: BlastRadiusSummary;
  readonly diff_files?: readonly DiffHunkFile[];
};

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
 * Never pretends Antigravity (`"agy"`) is gated or has native idle wake.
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
