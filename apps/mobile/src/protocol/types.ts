import {
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalDecisionKind,
  type DevicePublicKeys,
  type SignedApprovalDecision,
  type SignedSteeringConfirm,
} from "@waylode/crypto";

export {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalDecisionKind,
  type DevicePublicKeys,
  type SignedApprovalDecision,
  type SignedSteeringConfirm,
};

export type HarnessKind = "claude" | "antigravity" | "codex" | "manvi";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `ApprovalChannel` (board #18). */
export type ApprovalChannel =
  | "presence_gated_hook"
  | "codex_app_server"
  | "codex_tui_hook"
  | "manvi_policy"
  | "native_only"
  | "pty_human"
  | "observe_only";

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

export type ProbeGapKind = "failed" | "skipped" | "truncated" | "stale";

export interface ProbeGap {
  readonly id: string;
  readonly repo_path: string;
  readonly label: string;
  readonly kind: ProbeGapKind;
  readonly reason: string;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SubagentSummary` (board #18). */
export interface SubagentSummary {
  readonly agent_id: string;
  readonly parent_session_id: string;
  readonly kind: string;
  readonly status: "working" | "waiting" | "idle" | "error" | string;
  readonly label?: string;
  readonly started_at_ms: number;
  readonly updated_at_ms: number;
  readonly attention_observed?: boolean;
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
  readonly presence: "running" | "idle" | "parked" | "waiting_approval" | string;
  readonly fully_idle: boolean;
  readonly provider_session_id?: string;
  readonly attention?: string;
  readonly attention_detail?: string;
  readonly capabilities: CapabilitySet;
  readonly active_subagents: readonly SubagentSummary[];
  readonly pending_approval_ids: readonly string[];
  readonly dirty_files?: number;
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

export type SteeringDeliveryMode =
  | "immediate"
  | "queued_next_turn"
  | "wake_resume"
  | "unsupported";

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SteeringPreviewReq/Resp` (board #18). */
export interface SteeringPreviewReq {
  readonly request_id: string;
  readonly session_key: string;
  readonly text: string;
}

export interface SteeringPreviewResp {
  readonly request_id: string;
  readonly session_key: string;
  readonly expect_route: string;
  readonly delivery_mode: SteeringDeliveryMode;
  readonly queued_ttl_sec?: number;
  readonly confirm_token?: string;
  readonly warning?: string;
}

/** Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SteeringConfirmReq/Resp` (board #18). */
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

export interface SteeringConfirmResp {
  readonly request_id: string;
  readonly session_key: string;
  readonly status: "delivered" | "queued" | "expired" | "rejected";
  readonly route_used?: string;
  readonly expires_at?: number;
  readonly reason?: string;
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

/** Matches `SignedRevocationList` (board #18). */
export interface SignedRevocationList {
  readonly version: number;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly revoked_device_ids: readonly string[];
  readonly identity_sig_b64: string;
}

export interface PairedDeviceInfo {
  readonly device_id: string;
  readonly name: string;
  readonly kind: "desktop" | "mobile";
  readonly approval_pub_p256_b64?: string;
  readonly hardware_backed: boolean;
  readonly expires_at: number;
  readonly revoked: boolean;
}

export interface PairingQrPayload {
  readonly v: 2;
  readonly host_id: string;
  readonly host_label?: string;
  readonly relay_url: string;
  readonly host_x25519_pub_b64: string;
  readonly account_identity_pub_ed25519_b64: string;
  readonly host_cert_json: string;
  readonly pairing_token: string;
  readonly bundle_sig_b64?: string;
  /** Locally derived 6-digit safety code (`DDD-DDD`) from host X25519 + account Ed25519 keys. */
  readonly safety_code: string;
  readonly expires_at_ms: number;
}

/** Matches `OuterFrame` (`GPTF` v1, board #18). */
export interface OuterFrame {
  readonly v: 1;
  readonly frame_id: string;
  readonly stream_id: string;
  readonly seq: number;
  readonly from_device: string;
  readonly to_devices: readonly string[];
  readonly ttl_sec: number;
  readonly class: "control" | "approval" | "pty";
  readonly ciphertext_b64: string;
}

/** Matches `WakePushFrame` (board #18). */
export interface WakePushFrame {
  readonly v: 1;
  readonly kind: "approval" | "attention";
  readonly host_device: string;
  readonly stream_seq: number;
  readonly expires_at: number;
  readonly preview_ct_b64?: string;
}

/**
 * Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `ControlPlaneEvent` (`tag = "type"`, snake_case, board #18).
 */
export type ControlPlaneEvent =
  | {
      readonly type: "inbox_snapshot";
      readonly host_epoch: number;
      readonly seq: number;
      readonly sessions: readonly SessionSnapshot[];
      readonly open_tickets: readonly ApprovalTicket[];
      readonly probe_gaps: readonly ProbeGap[];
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
      readonly host_epoch: number;
      readonly seq: number;
      readonly request_id: string;
      readonly session_key: string;
      readonly harness: HarnessKind;
      readonly message: string;
    }
  | {
      readonly type: "cursor_gap";
      readonly current_epoch: number;
      readonly oldest_available_seq: number;
      readonly latest_seq: number;
    }
  | {
      readonly type: "snapshot_resync_req";
      readonly after_epoch: number;
      readonly after_seq: number;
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
      readonly host_epoch: number;
      readonly seq: number;
      readonly session_key: string;
      readonly chunk_b64: string;
    }
  | {
      readonly type: "revocation_list_update";
      readonly revocation_list: SignedRevocationList;
    }
  | { readonly type: "ping"; readonly ts_ms: number }
  | { readonly type: "pong"; readonly ts_ms: number };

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
const CANONICAL_32_BYTE_B64_RE = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;
/** Canonical standard base64 of exactly 64 bytes: 86 chars plus "==" (last char's low 4 bits are zero). */
const CANONICAL_64_BYTE_B64_RE = /^[A-Za-z0-9+/]{85}[AQgw]==$/;
const SAFETY_CODE_RE = /^\d{3}-\d{3}$/;
const SAFETY_CODE_DOMAIN_PREFIX = "gitpulse-pairing-safety-code/v2\0";

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

function decodeStandardBase64ToBytes(b64: string): Uint8Array {
  const len = b64.length;
  if (len === 0 || len % 4 !== 0) {
    throw new Error("Invalid base64 length.");
  }
  let pad = 0;
  if (b64.endsWith("==")) pad = 2;
  else if (b64.endsWith("=")) pad = 1;

  const outLen = (len / 4) * 3 - pad;
  const out = new Uint8Array(outLen);
  let outIdx = 0;
  for (let i = 0; i < len; i += 4) {
    const c0 = BASE64_ALPHABET.indexOf(b64[i]!);
    const c1 = BASE64_ALPHABET.indexOf(b64[i + 1]!);
    const c2 = b64[i + 2] === "=" ? 0 : BASE64_ALPHABET.indexOf(b64[i + 2]!);
    const c3 = b64[i + 3] === "=" ? 0 : BASE64_ALPHABET.indexOf(b64[i + 3]!);
    if (c0 < 0 || c1 < 0 || c2 < 0 || c3 < 0) {
      throw new Error("Invalid base64 character.");
    }
    const triple = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
    if (outIdx < outLen) out[outIdx++] = (triple >>> 16) & 0xff;
    if (outIdx < outLen) out[outIdx++] = (triple >>> 8) & 0xff;
    if (outIdx < outLen) out[outIdx++] = triple & 0xff;
  }
  return out;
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

/** Synchronous FIPS 180-4 SHA-256 for runtime-independent safety-code derivation (Hermes + Node). */
function sha256Bytes(input: Uint8Array): Uint8Array {
  const bitLen = input.length * 8;
  const paddedLen = Math.ceil((input.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(input);
  padded[input.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
  view.setUint32(paddedLen - 4, bitLen >>> 0, false);

  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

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

  const digest = new Uint8Array(32);
  const outView = new DataView(digest.buffer);
  outView.setUint32(0, h0, false);
  outView.setUint32(4, h1, false);
  outView.setUint32(8, h2, false);
  outView.setUint32(12, h3, false);
  outView.setUint32(16, h4, false);
  outView.setUint32(20, h5, false);
  outView.setUint32(24, h6, false);
  outView.setUint32(28, h7, false);
  return digest;
}

/**
 * Derives the 6-digit pairing safety code (`DDD-DDD`) locally on the phone from
 * the host's static X25519 public key and the account's Ed25519 identity public key.
 */
export function derivePairingSafetyCode(
  hostX25519PubB64: string,
  accountIdentityPubEd25519B64: string,
): string {
  if (!CANONICAL_32_BYTE_B64_RE.test(hostX25519PubB64)) {
    throw new Error('Invalid pairing key: "host_x25519_pub_b64" must be base64 of exactly 32 bytes.');
  }
  if (!CANONICAL_32_BYTE_B64_RE.test(accountIdentityPubEd25519B64)) {
    throw new Error(
      'Invalid pairing key: "account_identity_pub_ed25519_b64" must be base64 of exactly 32 bytes.',
    );
  }
  const hostPub = decodeStandardBase64ToBytes(hostX25519PubB64);
  const accountPub = decodeStandardBase64ToBytes(accountIdentityPubEd25519B64);
  const prefix = new TextEncoder().encode(SAFETY_CODE_DOMAIN_PREFIX);
  const preimage = new Uint8Array(prefix.length + hostPub.length + accountPub.length);
  preimage.set(prefix, 0);
  preimage.set(hostPub, prefix.length);
  preimage.set(accountPub, prefix.length + hostPub.length);

  const digest = sha256Bytes(preimage);
  const raw = new DataView(digest.buffer).getUint32(0, false);
  const digits = String(raw % 1_000_000).padStart(6, "0");
  return `${digits.slice(0, 3)}-${digits.slice(3, 6)}`;
}

/**
 * Validates and parses a version 2 signed QR pairing bundle scanned on the Pair screen.
 *
 * Security invariants:
 * - Rejects v1 payloads that lack cryptographic safety-code verification.
 * - Derives the 6-digit safety code locally from `host_x25519_pub_b64` and
 *   `account_identity_pub_ed25519_b64` instead of trusting a raw `safety_code` field.
 * - Validates `host_cert_json` is a v2 desktop `DeviceCertificate` bound to `host_id`
 *   and `host_x25519_pub_b64`, and enforces `PAIRING_QR_MAX_TTL_MS` (10 minutes).
 * - `nowMs` is injectable for deterministic tests.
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
  if (obj.v === 1) {
    throw new Error(
      "Unsupported pairing QR version: 1 (v1 lacks cryptographic safety-code verification; generate a v2 QR code on Desktop).",
    );
  }
  if (obj.v !== 2) {
    throw new Error(`Unsupported pairing QR version: ${String(obj.v)}`);
  }
  assertNoRawKeyMaterial(obj, "PairingQrPayload");

  const required = [
    "host_id",
    "relay_url",
    "host_x25519_pub_b64",
    "account_identity_pub_ed25519_b64",
    "host_cert_json",
    "pairing_token",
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

  const hostX25519PubB64 = obj.host_x25519_pub_b64 as string;
  if (!CANONICAL_32_BYTE_B64_RE.test(hostX25519PubB64)) {
    throw invalid("host_x25519_pub_b64", "must be base64 of exactly 32 bytes");
  }

  const accountIdentityPubB64 = obj.account_identity_pub_ed25519_b64 as string;
  if (!CANONICAL_32_BYTE_B64_RE.test(accountIdentityPubB64)) {
    throw invalid("account_identity_pub_ed25519_b64", "must be base64 of exactly 32 bytes");
  }

  if (!PAIRING_TOKEN_RE.test(obj.pairing_token as string)) {
    throw invalid("pairing_token", "must be base64url, 22 to 128 characters");
  }

  if (obj.bundle_sig_b64 !== undefined) {
    if (
      typeof obj.bundle_sig_b64 !== "string" ||
      !CANONICAL_64_BYTE_B64_RE.test(obj.bundle_sig_b64)
    ) {
      throw invalid("bundle_sig_b64", "must be base64 of exactly 64 bytes");
    }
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

  // Validate host_cert_json structure and key/host bindings
  let hostCert: Record<string, unknown>;
  try {
    const parsedCert = JSON.parse(obj.host_cert_json as string) as unknown;
    if (!parsedCert || typeof parsedCert !== "object" || Array.isArray(parsedCert)) {
      throw new Error("not an object");
    }
    hostCert = parsedCert as Record<string, unknown>;
  } catch {
    throw invalid("host_cert_json", "must be a valid DeviceCertificate v2 JSON object");
  }
  assertNoRawKeyMaterial(hostCert, "PairingQrPayload.host_cert_json");

  if (hostCert.version !== 2) {
    throw invalid("host_cert_json", "must be a version 2 DeviceCertificate");
  }
  if (hostCert.device_id !== obj.host_id) {
    throw invalid("host_cert_json", "device_id does not match host_id");
  }
  if (hostCert.kind !== "desktop") {
    throw invalid("host_cert_json", 'kind must be "desktop"');
  }
  if (hostCert.x25519_pub_b64 !== hostX25519PubB64) {
    throw invalid("host_cert_json", "x25519_pub_b64 does not match host_x25519_pub_b64");
  }
  if (
    typeof hostCert.ed25519_pub_b64 !== "string" ||
    !CANONICAL_32_BYTE_B64_RE.test(hostCert.ed25519_pub_b64)
  ) {
    throw invalid("host_cert_json", "ed25519_pub_b64 must be base64 of exactly 32 bytes");
  }
  if (
    typeof hostCert.identity_sig_b64 !== "string" ||
    !CANONICAL_64_BYTE_B64_RE.test(hostCert.identity_sig_b64)
  ) {
    throw invalid("host_cert_json", "identity_sig_b64 must be base64 of exactly 64 bytes");
  }
  const nowSec = Math.floor(nowMs / 1000);
  if (
    typeof hostCert.expires_at !== "number" ||
    !Number.isSafeInteger(hostCert.expires_at) ||
    hostCert.expires_at <= nowSec
  ) {
    throw invalid("host_cert_json", "DeviceCertificate has expired");
  }

  const derivedSafetyCode = derivePairingSafetyCode(hostX25519PubB64, accountIdentityPubB64);
  if (obj.safety_code !== undefined) {
    if (typeof obj.safety_code !== "string" || !SAFETY_CODE_RE.test(obj.safety_code)) {
      throw invalid("safety_code", "must look like 123-456");
    }
    if (obj.safety_code !== derivedSafetyCode) {
      throw invalid(
        "safety_code",
        "does not match locally derived code from host_x25519_pub_b64 and account_identity_pub_ed25519_b64",
      );
    }
  }

  const hostLabel =
    typeof obj.host_label === "string" && obj.host_label.trim().length > 0
      ? obj.host_label.trim()
      : typeof hostCert.name === "string" && hostCert.name.trim().length > 0
        ? hostCert.name.trim()
        : undefined;

  return {
    v: 2,
    host_id: obj.host_id as string,
    ...(hostLabel ? { host_label: hostLabel } : {}),
    relay_url: obj.relay_url as string,
    host_x25519_pub_b64: hostX25519PubB64,
    account_identity_pub_ed25519_b64: accountIdentityPubB64,
    host_cert_json: obj.host_cert_json as string,
    pairing_token: obj.pairing_token as string,
    ...(typeof obj.bundle_sig_b64 === "string" ? { bundle_sig_b64: obj.bundle_sig_b64 } : {}),
    safety_code: derivedSafetyCode,
    expires_at_ms: exp,
  };
}