/**
 * JSI-safe TurboModule bridge for `src-tauri/crates/waylode-protocol` (`--features jsi-ffi`).
 *
 * Generated C++/JSI bindings (`uniffi-bindgen-react-native`) expose ONLY stateless
 * canonicalization/hashing and opaque-handle tunnel transport operations so high-throughput
 * PTY and control-plane streams avoid Base64 Expo bridge serialization churn.
 *
 * Security Invariant (Opus M2 & M4):
 * - ZERO functions on this interface accept or return raw private keys, seeds, or
 *   Keychain/Keystore secrets.
 * - `tunnelEncrypt` / `tunnelDecrypt` / `tunnelClose` accept ONLY opaque `session_id`
 *   handles created and authenticated inside native Swift/Kotlin via `tunnelInitiatorNew`
 *   and `tunnelHandshakeComplete`.
 * - The iOS Notification Service Extension NEVER loads React Native, Hermes, or this JSI layer.
 */

export const JSI_SAFE_ALLOWED_EXPORTS = [
  "hashCanonical",
  "renderCanonicalToolInput",
  "hashSteeringText",
  "tunnelEncrypt",
  "tunnelDecrypt",
  "tunnelClose",
] as const;

export const JSI_FORBIDDEN_KEY_BEARING_EXPORTS = [
  "signRelayRequest",
  "sign_relay_request",
  "openPreview",
  "open_preview",
  "sealPreview",
  "seal_preview",
  "tunnelInitiatorNew",
  "tunnel_initiator_new",
  "tunnelResponderNew",
  "tunnel_responder_new",
  "tunnelResponderAccept",
  "tunnel_responder_accept",
  "tunnelHandshakeComplete",
  "tunnel_handshake_complete",
  "verifyApprovalDecision",
  "verify_approval_decision",
  "verifySteeringConfirm",
  "verify_steering_confirm",
  "deriveEd25519Public",
  "derive_ed25519_public",
  "deriveX25519Public",
  "derive_x25519_public",
  "buildApprovalSigningBytes",
  "build_approval_signing_bytes",
  "buildSteeringSigningBytes",
  "build_steering_signing_bytes",
] as const;

export interface WaylodeJsiTurboModule {
  hashCanonical(toolName: string, toolInputJson: string, cwd: string): string;
  renderCanonicalToolInput(toolName: string, toolInputJson: string, cwd: string): string;
  hashSteeringText(text: string): string;
  tunnelEncrypt(sessionId: string, plaintext: Uint8Array): Uint8Array;
  tunnelDecrypt(sessionId: string, ciphertext: Uint8Array): Uint8Array;
  tunnelClose(sessionId: string): void;
}

let injectedJsiModuleForTests: WaylodeJsiTurboModule | null = null;

/**
 * Test-only hook for injecting a mock JSI TurboModule in Node/Vitest unit tests.
 */
export function __setWaylodeJsiModuleForTests(module: WaylodeJsiTurboModule | null): void {
  injectedJsiModuleForTests = module;
}

/**
 * Asserts that a JSI module object exposes ZERO forbidden key-bearing native functions.
 */
export function assertJsiBoundaryClean(candidate: Record<string, unknown>): void {
  for (const forbidden of JSI_FORBIDDEN_KEY_BEARING_EXPORTS) {
    if (forbidden in candidate) {
      throw new Error(
        `SECURITY VIOLATION (Opus M2): Key-bearing Rust function "${forbidden}" must NEVER be exposed on the JSI TurboModule surface.`,
      );
    }
  }
}

/**
 * Resolves the React Native New Architecture JSI TurboModule (`WaylodeProtocolJsi`)
 * when running in Hermes with linked `uniffi-bindgen-react-native` C++ bindings.
 * Returns `null` if unavailable (e.g. Node/Vitest or Expo bridge fallback).
 */
export function resolveWaylodeJsiModule(): WaylodeJsiTurboModule | null {
  if (injectedJsiModuleForTests) {
    assertJsiBoundaryClean(injectedJsiModuleForTests as unknown as Record<string, unknown>);
    return injectedJsiModuleForTests;
  }

  const g = globalThis as unknown as {
    __turboModuleProxy?: (name: string) => unknown;
    WaylodeProtocolJsi?: unknown;
  };

  const candidate =
    g.WaylodeProtocolJsi ??
    (typeof g.__turboModuleProxy === "function"
      ? g.__turboModuleProxy("WaylodeProtocolJsi")
      : null);

  if (!candidate || typeof candidate !== "object") {
    return null;
  }

  const record = candidate as Record<string, unknown>;
  assertJsiBoundaryClean(record);

  for (const required of JSI_SAFE_ALLOWED_EXPORTS) {
    if (typeof record[required] !== "function") {
      return null;
    }
  }

  return candidate as WaylodeJsiTurboModule;
}

export function bytesToBase64(bytes: Uint8Array): string {
  const g = globalThis as unknown as {
    Buffer?: { from(b: Uint8Array): { toString(enc: string): string } };
    btoa?: (s: string) => string;
  };
  if (g.Buffer) {
    return g.Buffer.from(bytes).toString("base64");
  }
  let binary = "";
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]!);
  }
  if (typeof g.btoa === "function") {
    return g.btoa(binary);
  }
  throw new Error("Base64 encoder unavailable in this JS runtime.");
}

export function base64ToBytes(b64: string): Uint8Array {
  const g = globalThis as unknown as {
    Buffer?: { from(s: string, enc: string): Uint8Array };
    atob?: (s: string) => string;
  };
  if (g.Buffer) {
    const buf = g.Buffer.from(b64, "base64");
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
  }
  if (typeof g.atob === "function") {
    const binary = g.atob(b64);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      out[i] = binary.charCodeAt(i);
    }
    return out;
  }
  throw new Error("Base64 decoder unavailable in this JS runtime.");
}
