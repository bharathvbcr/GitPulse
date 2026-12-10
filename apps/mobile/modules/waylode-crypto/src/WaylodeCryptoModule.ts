import {
  assertNoRawKeyMaterial,
  assertValid32BytePublicKeyB64,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalDecisionKind,
  type BiometricStepUpResult,
  type DecryptedPushPreview,
  type DenyOnlySignRequest,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeApprovalSheetRequest,
  type NativeWaylodeCryptoBinding,
  type NativeSteeringSheetOutcome,
  type NativeSteeringSheetRequest,
  type RelayAuthHeaders,
  type SignedApprovalDecision,
  type TunnelInitiatorParams,
  type VerifyApprovalDecisionParams,
} from "./WaylodeCrypto.types";
import {
  base64ToBytes,
  bytesToBase64,
  resolveWaylodeJsiModule,
} from "./WaylodeJsiBridge";

let injectedBindingForTests: NativeWaylodeCryptoBinding | null = null;

function resolveNativeBinding(): NativeWaylodeCryptoBinding {
  if (injectedBindingForTests) {
    return injectedBindingForTests;
  }
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const expoModules = require("expo") as {
      requireNativeModule: <T>(name: string) => T;
    };
    return expoModules.requireNativeModule<NativeWaylodeCryptoBinding>("WaylodeCrypto");
  } catch (err) {
    throw new Error(
      `WaylodeCrypto native module unavailable. Build with expo-dev-client and linked Rust UniFFI library. (${err instanceof Error ? err.message : String(err)})`,
    );
  }
}

/**
 * Test-only hook for injecting a mock native binding in Node/Vitest unit tests.
 */
export function __setWaylodeCryptoBindingForTests(
  binding: NativeWaylodeCryptoBinding | null,
): void {
  injectedBindingForTests = binding;
}

/**
 * Hardened TypeScript facade over the native `WaylodeCrypto` Expo Module (Opus M1–M4).
 *
 * Every boundary enforces:
 * - Zero raw private keys crossing the JS bridge (Opus M2)
 * - `allow_once` ONLY via the native full-bytes confirmation sheet (Opus M1 & M3)
 * - Strictly `allow_once | deny | deny_and_interrupt` with zero `updatedInput`/`updatedPermissions` (Opus P0-4)
 */
export const WaylodeCrypto = {
  async ensureDeviceKeys(): Promise<DevicePublicKeys> {
    const result = await resolveNativeBinding().ensureDeviceKeys();
    assertNoRawKeyMaterial(result, "ensureDeviceKeys");
    return result;
  },

  /**
   * Pins the 32-byte Account `IdentityKey` Ed25519 public key into iOS App Group Keychain
   * or Android Keystore-wrapped storage (Opus #15 trust boundary).
   */
  async pinAccountIdentityKey(identityPubEd25519B64: string): Promise<void> {
    assertValid32BytePublicKeyB64(identityPubEd25519B64, "identityPubEd25519B64");
    await resolveNativeBinding().pinAccountIdentityKey(identityPubEd25519B64);
  },

  /**
   * Pins a paired desktop host's 32-byte Ed25519 public key so iOS NSE and Android FCM
   * can authenticate and decrypt `<= 2 KiB` wake push previews offline.
   */
  async pinHostEd25519PubKey(hostDeviceId: string, hostEd25519PubB64: string): Promise<void> {
    if (typeof hostDeviceId !== "string" || hostDeviceId.trim().length === 0 || hostDeviceId.length > 64) {
      throw new Error("Invalid hostDeviceId: must be a non-empty string up to 64 characters.");
    }
    assertValid32BytePublicKeyB64(hostEd25519PubB64, "hostEd25519PubB64");
    await resolveNativeBinding().pinHostEd25519PubKey(hostDeviceId.trim(), hostEd25519PubB64);
  },

  async hashCanonical(toolName: string, toolInputJson: string, cwd: string): Promise<string> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      return jsi.hashCanonical(toolName, toolInputJson, cwd);
    }
    return resolveNativeBinding().hashCanonical(toolName, toolInputJson, cwd);
  },

  async renderCanonicalToolInput(
    toolName: string,
    toolInputJson: string,
    cwd: string,
  ): Promise<string> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      return jsi.renderCanonicalToolInput(toolName, toolInputJson, cwd);
    }
    return resolveNativeBinding().renderCanonicalToolInput(toolName, toolInputJson, cwd);
  },

  async signRelayRequest(
    method: string,
    requestUri: string,
    timestampMs: number,
    bodyBytesB64: string,
  ): Promise<RelayAuthHeaders> {
    const headers = await resolveNativeBinding().signRelayRequest(
      method,
      requestUri,
      timestampMs,
      bodyBytesB64,
    );
    assertNoRawKeyMaterial(headers, "signRelayRequest");
    return headers;
  },

  async openPreview(
    previewCtB64: string,
    senderEd25519PubB64: string,
    expectedSenderDeviceId: string,
  ): Promise<DecryptedPushPreview> {
    if (previewCtB64.length === 0) {
      throw new Error("preview_ct_b64 must be non-empty");
    }
    const preview = await resolveNativeBinding().openPreview(
      previewCtB64,
      senderEd25519PubB64,
      expectedSenderDeviceId,
    );
    assertNoRawKeyMaterial(preview, "openPreview");
    return preview;
  },

  async tunnelInitiatorNew(
    params: TunnelInitiatorParams,
  ): Promise<{ session_id: string; handshake_init_b64: string }> {
    const init = await resolveNativeBinding().tunnelInitiatorNew(params);
    assertNoRawKeyMaterial(init, "tunnelInitiatorNew");
    return init;
  },

  async tunnelHandshakeComplete(
    sessionId: string,
    msg2B64: string,
  ): Promise<{ session_id: string; handshake_hash_b64: string }> {
    if (!sessionId || !msg2B64) {
      throw new Error("tunnelHandshakeComplete requires non-empty sessionId and msg2B64.");
    }
    const binding = resolveNativeBinding();
    if (typeof binding.tunnelHandshakeComplete !== "function") {
      throw new Error("Fail-closed: Native tunnelHandshakeComplete unavailable in this build.");
    }
    const result = await binding.tunnelHandshakeComplete(sessionId, msg2B64);
    assertNoRawKeyMaterial(result, "tunnelHandshakeComplete");
    return result;
  },

  async tunnelEncrypt(sessionId: string, plaintextB64: string): Promise<string> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      const ct = jsi.tunnelEncrypt(sessionId, base64ToBytes(plaintextB64));
      return bytesToBase64(ct);
    }
    return resolveNativeBinding().tunnelEncrypt(sessionId, plaintextB64);
  },

  async tunnelDecrypt(sessionId: string, ciphertextB64: string): Promise<string> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      const pt = jsi.tunnelDecrypt(sessionId, base64ToBytes(ciphertextB64));
      return bytesToBase64(pt);
    }
    return resolveNativeBinding().tunnelDecrypt(sessionId, ciphertextB64);
  },

  /**
   * Zero-Base64 JSI fast path for high-throughput PTY and control-plane tunnel frames.
   * Uses the opaque `sessionId` created by native `tunnelInitiatorNew` / `tunnelHandshakeComplete`.
   */
  async tunnelEncryptBytes(sessionId: string, plaintext: Uint8Array): Promise<Uint8Array> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      return jsi.tunnelEncrypt(sessionId, plaintext);
    }
    const ctB64 = await resolveNativeBinding().tunnelEncrypt(sessionId, bytesToBase64(plaintext));
    return base64ToBytes(ctB64);
  },

  /**
   * Zero-Base64 JSI fast path for decrypting tunnel frames using an opaque `sessionId`.
   */
  async tunnelDecryptBytes(sessionId: string, ciphertext: Uint8Array): Promise<Uint8Array> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      return jsi.tunnelDecrypt(sessionId, ciphertext);
    }
    const ptB64 = await resolveNativeBinding().tunnelDecrypt(sessionId, bytesToBase64(ciphertext));
    return base64ToBytes(ptB64);
  },

  async tunnelClose(sessionId: string): Promise<void> {
    const jsi = resolveWaylodeJsiModule();
    if (jsi) {
      jsi.tunnelClose(sessionId);
      return;
    }
    return resolveNativeBinding().tunnelClose(sessionId);
  },

  /**
   * Presents the native/Rust full-bytes confirmation sheet (Opus M1 & M3).
   * JS NEVER signs `allow_once` directly; native calls Rust `render_canonical_tool_input`
   * + `hash_canonical`, verifies `expected_input_sha256`, renders the exact canonical bytes
   * natively, prompts FaceID/TouchID/BiometricPrompt, and signs with the hardware P-256 key.
   */
  async presentApprovalSheet(
    request: NativeApprovalSheetRequest,
  ): Promise<NativeApprovalSheetOutcome> {
    const nowSec = Math.floor(Date.now() / 1000);
    if (request.expires_at <= nowSec) {
      return {
        status: "expired",
        error_message: "Approval ticket has already expired.",
      };
    }
    const outcome = await resolveNativeBinding().presentApprovalSheet(request);
    assertNoRawKeyMaterial(outcome, "presentApprovalSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_decision) {
        throw new Error("Native approval sheet returned status='signed' without signed_decision.");
      }
      assertValidSignedApprovalDecision(outcome.signed_decision);
      if (outcome.signed_decision.input_sha256 !== request.expected_input_sha256) {
        throw new Error(
          "SECURITY VIOLATION (Opus M1): Signed input_sha256 does not match ticket expected_input_sha256.",
        );
      }
    }
    return outcome;
  },

  /**
   * Presents the native/Rust steering confirmation sheet (Opus #23 P1).
   * Native UI renders the exact steering text (isolated from compromised JS/OTA),
   * hashes UTF-8 text via Rust (`text_sha256`), prompts biometrics, and signs
   * `gitpulse-steering/v1\n` + canonical JSON using the hardware P-256 key.
   */
  async presentSteeringConfirmSheet(
    request: NativeSteeringSheetRequest,
  ): Promise<NativeSteeringSheetOutcome> {
    if (!request.text || request.text.trim().length === 0) {
      return {
        status: "error",
        error_message: "Steering text must be non-empty.",
      };
    }
    const outcome = await resolveNativeBinding().presentSteeringConfirmSheet(request);
    assertNoRawKeyMaterial(outcome, "presentSteeringConfirmSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_confirm) {
        throw new Error(
          "Native steering sheet returned status='signed' without signed_confirm.",
        );
      }
      assertValidSignedSteeringConfirm(outcome.signed_confirm);
      const sc = outcome.signed_confirm;
      if (
        sc.host_id !== request.host_id ||
        sc.session_key !== request.session_key ||
        sc.request_id !== request.request_id ||
        sc.expect_route !== request.expect_route
      ) {
        throw new Error(
          "SECURITY VIOLATION (Opus #23 P1): SignedSteeringConfirm metadata does not match requested steering envelope.",
        );
      }
      if (outcome.computed_text_sha256 && sc.text_sha256 !== outcome.computed_text_sha256) {
        throw new Error(
          "SECURITY VIOLATION (Opus #23 P1): SignedSteeringConfirm text_sha256 does not match computed hash.",
        );
      }
    }
    return outcome;
  },

  /**
   * Allows background / notification quick-action signing ONLY for `deny` or `deny_and_interrupt`.
   * Explicitly rejects `allow_once` (Opus M1).
   */
  async signDenyWithoutApprove(request: DenyOnlySignRequest): Promise<SignedApprovalDecision> {
    if (
      (request.decision as string) !== "deny" &&
      (request.decision as string) !== "deny_and_interrupt"
    ) {
      throw new Error(
        `SECURITY VIOLATION (Opus M1): signDenyWithoutApprove forbids "${String(request.decision)}". Approvals MUST open the native full-bytes confirmation sheet.`,
      );
    }
    const signed = await resolveNativeBinding().signDenyDecision(request);
    assertValidSignedApprovalDecision(signed);
    if (signed.decision === "allow_once") {
      throw new Error(
        "SECURITY VIOLATION (Opus M1): Native deny path unexpectedly returned allow_once.",
      );
    }
    return signed;
  },

  async verifyApprovalDecision(
    params: VerifyApprovalDecisionParams,
  ): Promise<ApprovalDecisionKind> {
    const parsed = JSON.parse(params.decision_json) as unknown;
    assertValidSignedApprovalDecision(parsed);
    return resolveNativeBinding().verifyApprovalDecision(params);
  },

  /**
   * Hardware biometric step-up required before unlocking opt-in `pty.input` (Opus P0-7).
   */
  async authenticateBiometricStepUp(reason: string): Promise<BiometricStepUpResult> {
    const result = await resolveNativeBinding().authenticateBiometricStepUp(reason);
    assertNoRawKeyMaterial(result, "authenticateBiometricStepUp");
    return result;
  },
};
