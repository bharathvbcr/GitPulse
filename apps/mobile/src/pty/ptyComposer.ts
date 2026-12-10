import { WaylodeCrypto, type SignedApprovalDecision } from "@waylode/crypto";
import type { PtyConsentGrant } from "../protocol/types";
import { decodeBase64ToUint8Array } from "./ansiParser";

/** Maximum PTY payload bytes matching `waylode_protocol::wire::MAX_PTY_FRAME_BYTES`. */
export const MAX_PTY_INPUT_BYTES = 16 * 1024;

export interface PtyQuickSignal {
  readonly label: string;
  readonly seq: string;
  readonly description: string;
}

/** Quick single-tap control signals exposed in the staged PTY composer. */
export const PTY_QUICK_SIGNALS: readonly PtyQuickSignal[] = [
  { label: "Esc", seq: "\x1b", description: "Send Esc" },
  { label: "Tab", seq: "\t", description: "Send Tab" },
  { label: "Enter", seq: "\r", description: "Send Enter" },
  { label: "Ctrl-C", seq: "\x03", description: "Send Ctrl-C (SIGINT)" },
  { label: "Ctrl-D", seq: "\x04", description: "Send Ctrl-D (EOF)" },
];

/** Encodes a UTF-8 string into raw UTF-8 bytes (`Uint8Array`). */
export function encodeUtf8ToBytes(input: string): Uint8Array {
  return new TextEncoder().encode(input);
}

/** Encodes raw bytes (`Uint8Array`) into standard base64. */
export function encodeBytesToBase64(bytes: Uint8Array): string {
  const g = globalThis as unknown as {
    Buffer?: { from(b: Uint8Array): { toString(enc: string): string } };
    btoa?: (s: string) => string;
  };
  if (g.Buffer) {
    return g.Buffer.from(bytes).toString("base64");
  }
  if (g.btoa) {
    let binary = "";
    for (let i = 0; i < bytes.length; i += 1) {
      binary += String.fromCharCode(bytes[i]!);
    }
    return g.btoa(binary);
  }
  throw new Error("Base64 encoder unavailable in current runtime.");
}

/** Encodes a UTF-8 string directly to standard base64. */
export function encodeUtf8ToBase64(input: string): string {
  return encodeBytesToBase64(encodeUtf8ToBytes(input));
}

/**
 * Pure-JS FIPS 180-4 SHA-256 returning lowercase 64-char hex.
 * Works identically in Hermes (React Native) and Node/Vitest without native/WebCrypto drift.
 */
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

export function sha256Hex(bytes: Uint8Array): string {
  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

  const bitLenHi = Math.floor((bytes.length * 8) / 0x100000000);
  const bitLenLo = (bytes.length * 8) >>> 0;
  const paddedLen = Math.ceil((bytes.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, bitLenHi, false);
  view.setUint32(paddedLen - 4, bitLenLo, false);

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

  return [h0, h1, h2, h3, h4, h5, h6, h7]
    .map((v) => v.toString(16).padStart(8, "0"))
    .join("");
}

/** Computes lowercase SHA-256 hex digest of a base64-encoded payload. */
export function sha256HexOfBase64(dataB64: string): string {
  return sha256Hex(decodeBase64ToUint8Array(dataB64));
}

/**
 * Converts a single ASCII character with the `Ctrl` modifier armed into its
 * single-byte control code (`0x00`–`0x1f`, e.g. `c`/`C` -> `\x03`, `d` -> `\x04`,
 * `z` -> `\x1a`, `[` -> `\x1b`). Returns `null` if input is not a single
 * control-mappable character.
 */
export function applyCtrlPrefix(input: string): string | null {
  if (input.length !== 1) {
    return null;
  }
  const code = input.charCodeAt(0);
  if (code >= 0x61 && code <= 0x7a) {
    // 'a'..'z' -> 0x01..0x1a
    return String.fromCharCode(code - 0x60);
  }
  if (code >= 0x40 && code <= 0x5f) {
    // '@', 'A'..'Z', '[', '\', ']', '^', '_' -> 0x00..0x1f
    return String.fromCharCode(code - 0x40);
  }
  return null;
}

/**
 * Builds the raw terminal payload for a staged command submission.
 * - When `ctrlArmed` is true and `draft` is a single control-mappable char, returns
 *   the single control byte without appending Enter.
 * - Otherwise appends `\r` (Enter) unless `appendEnter` is false.
 */
export function buildStagedCommandPayload(params: {
  draft: string;
  ctrlArmed: boolean;
  appendEnter?: boolean;
}): { payload: string; description: string } | null {
  const { draft, ctrlArmed, appendEnter = true } = params;
  if (ctrlArmed) {
    const trimmed = draft.trim();
    const ctrlByte = applyCtrlPrefix(trimmed);
    if (ctrlByte !== null) {
      return {
        payload: ctrlByte,
        description: `Ctrl-${trimmed.toUpperCase()}`,
      };
    }
  }
  if (draft.length === 0) {
    return null;
  }
  const payload = appendEnter ? `${draft}\r` : draft;
  return {
    payload,
    description: draft.length > 64 ? `${draft.slice(0, 61)}...` : draft,
  };
}

export interface SignedPtyPayloadResult {
  readonly status: "signed" | "cancelled" | "expired" | "error";
  readonly dataB64?: string;
  readonly payloadSha256?: string;
  readonly stepUp?: SignedApprovalDecision;
  readonly errorMessage?: string;
}

/**
 * Signs a PTY input payload with hardware P-256 via `WaylodeCrypto.presentApprovalSheet`,
 * binding `ticket_id == grant.audit_id` and `input_sha256 == sha256(rawBytes)` so the
 * resulting `SignedApprovalDecision` satisfies `PtyInputGate::authorize_input`.
 */
export async function signPtyInputPayload(params: {
  grant: PtyConsentGrant;
  sessionKey: string;
  payload: string;
  description: string;
  repoLabel?: string;
}): Promise<SignedPtyPayloadResult> {
  const bytes = encodeUtf8ToBytes(params.payload);
  if (bytes.length === 0) {
    return { status: "error", errorMessage: "PTY input payload cannot be empty." };
  }
  if (bytes.length > MAX_PTY_INPUT_BYTES) {
    return {
      status: "error",
      errorMessage: `PTY input payload exceeds ${MAX_PTY_INPUT_BYTES} byte limit.`,
    };
  }

  const dataB64 = encodeBytesToBase64(bytes);
  const payloadSha256 = sha256Hex(bytes);

  const outcome = await WaylodeCrypto.presentApprovalSheet({
    host_id: params.grant.host_id,
    ticket_id: params.grant.audit_id,
    tool_name: "pty.input",
    tool_input_json: JSON.stringify({
      session_key: params.sessionKey,
      description: params.description,
      bytes: bytes.length,
    }),
    cwd: params.sessionKey,
    expected_input_sha256: payloadSha256,
    repo_label: params.repoLabel ?? params.sessionKey,
    harness_label: "pty",
    expires_at: Math.floor(params.grant.expires_at_ms / 1000),
  });

  if (outcome.status === "signed" && outcome.signed_decision) {
    if (outcome.signed_decision.decision !== "allow_once") {
      return {
        status: "error",
        errorMessage: "PTY input step-up signature must be allow_once.",
      };
    }
    return {
      status: "signed",
      dataB64,
      payloadSha256,
      stepUp: outcome.signed_decision,
    };
  }

  if (outcome.status === "cancelled") {
    return { status: "cancelled" };
  }
  if (outcome.status === "expired") {
    return {
      status: "expired",
      errorMessage: outcome.error_message ?? "PTY consent grant expired.",
    };
  }
  return {
    status: "error",
    errorMessage: outcome.error_message ?? "Hardware P-256 signing failed.",
  };
}
