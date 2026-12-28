// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type DevicePublicKeys,
} from "@waylode/crypto";
import {
  DEFAULT_QUEUED_STEERING_TTL_SEC,
  describeControlCapabilities,
} from "@waylode/core/capabilities";

export {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type DevicePublicKeys,
};

/**
 * Wire types come from `@waylode/core`, which mirrors
 * `src-tauri/crates/waylode-protocol/src/wire.rs`. They used to be written out
 * again here, had drifted, and the phone could not read a desktop's first
 * message. `__tests__/wire-vectors.test.ts` decodes the Rust crate's own
 * vectors, so a field may only change in `wire.rs` first.
 */
import type {
  SessionSnapshot as WireSessionSnapshot,
  SignedSteeringConfirm,
  SteeringConfirmReq as WireSteeringConfirmReq,
} from "@waylode/core/protocol";

export { MAX_MAVI_CONTROL_PAYLOAD_BYTES } from "@waylode/core/protocol";

export type {
  ApprovalChannel,
  ApprovalDecisionKind,
  ApprovalOutcome,
  ApprovalResolvedEvent,
  ApprovalTicket,
  CapabilitySet,
  ControlPlaneEvent,
  DeviceCertificate,
  MaviPhaseWire,
  MaviTargetWire,
  MaviThreadSummary,
  MaviWireEntry,
  OuterFrame,
  PairedDeviceInfo,
  HostProbeGap as ProbeGap,
  HostProbeGapKind as ProbeGapKind,
  PtyConsentGrant,
  SignedApprovalDecision,
  SignedRevocationList,
  SignedSteeringConfirm,
  SteeringConfirmResp,
  SteeringDeliveryMode,
  SteeringPreviewReq,
  SteeringPreviewResp,
  SubagentSummary,
  WakePushFrame,
} from "@waylode/core/protocol";

/** The harness id the host sends for Antigravity (`agy`), and its older spelling. */
export function isAntigravity(harness: string): boolean {
  return harness === "agy" || harness === "antigravity";
}

/** A session, plus details the phone may add on its own detail screen. */
export interface SessionSnapshot extends WireSessionSnapshot {
  readonly blast_radius?: BlastRadiusSummary;
  readonly diff_files?: readonly DiffHunkFile[];
}

/** The phone never sends an unsigned confirmation (Opus #23 P1). */
export type SteeringConfirmReq = WireSteeringConfirmReq & {
  readonly signed: SignedSteeringConfirm;
};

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
    | "pty_locked"
    | "decision_queued"
    | "decision_unsent"
    | "mavi_incomplete"
    | "protocol_error";
  readonly title: string;
  readonly message: string;
  readonly created_at_ms: number;
  readonly ticket_id?: string;
  readonly session_key?: string;
}

/**
 * Derives honest, runtime-grounded capability badges for a session (Opus Section 4),
 * delegating capability classification to `@waylode/core/capabilities`.
 * Never pretends Antigravity (`"agy"`) is gated or has native idle wake.
 */
export function deriveCapabilityBadges(session: SessionSnapshot): CapabilityBadge[] {
  const badges: CapabilityBadge[] = [];
  const cap = session.capabilities;
  const descriptor = describeControlCapabilities(cap, { fullyIdle: session.fully_idle });

  switch (descriptor.channel) {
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
          isAntigravity(session.harness)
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

  if (descriptor.isUngated && !badges.some((b) => b.label === "Ungated / Native Only")) {
    badges.push({
      label: "Ungated / Native Only",
      tone: "warning",
      detail: "Tool calls are ungated remotely; approve natively on desktop.",
    });
  }

  if (
    descriptor.isQueuedNextTurn ||
    (!cap.supports_idle_wake && cap.queued_steering_ttl_sec && cap.queued_steering_ttl_sec > 0)
  ) {
    const ttlSec = cap.queued_steering_ttl_sec ?? DEFAULT_QUEUED_STEERING_TTL_SEC;
    const hours = Math.round(ttlSec / 3600);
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