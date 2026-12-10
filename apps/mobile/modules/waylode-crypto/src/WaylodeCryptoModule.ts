import {
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedBreakerPolicyUpdateReq,
  assertValidSignedEmergencyStopAllReq,
  assertValidSignedSessionStopReq,
  assertValidSignedSteeringConfirm,
  MAX_SPEND_CAP_NANO_USD,
  type ApprovalDecisionKind,
  type BiometricStepUpResult,
  type DecryptedPushPreview,
  type DenyOnlySignRequest,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeApprovalSheetRequest,
  type NativeBreakerPolicySheetOutcome,
  type NativeBreakerPolicySheetRequest,
  type NativeEmergencyStopAllSheetOutcome,
  type NativeEmergencyStopAllSheetRequest,
  type NativeSessionStopSheetOutcome,
  type NativeSessionStopSheetRequest,
  type NativeWaylodeCryptoBinding,
  type NativeSteeringSheetOutcome,
  type NativeSteeringSheetRequest,
  type RelayAuthHeaders,
  type SignedApprovalDecision,
  type TunnelInitiatorParams,
  type VerifyApprovalDecisionParams,
} from "./WaylodeCrypto.types";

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

  async hashCanonical(toolName: string, toolInputJson: string, cwd: string): Promise<string> {
    return resolveNativeBinding().hashCanonical(toolName, toolInputJson, cwd);
  },

  async renderCanonicalToolInput(
    toolName: string,
    toolInputJson: string,
    cwd: string,
  ): Promise<string> {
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
    return resolveNativeBinding().tunnelEncrypt(sessionId, plaintextB64);
  },

  async tunnelDecrypt(sessionId: string, ciphertextB64: string): Promise<string> {
    return resolveNativeBinding().tunnelDecrypt(sessionId, ciphertextB64);
  },

  async tunnelClose(sessionId: string): Promise<void> {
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
   * Presents the native biometric confirmation sheet for stopping a single session.
   */
  async presentSessionStopSheet(
    request: NativeSessionStopSheetRequest,
  ): Promise<NativeSessionStopSheetOutcome> {
    if (!request.request_id.trim() || !request.session_key.trim()) {
      return {
        status: "error",
        error_message: "Session stop requires non-empty request_id and session_key.",
      };
    }
    const binding = resolveNativeBinding();
    if (typeof binding.presentSessionStopSheet !== "function") {
      throw new Error(
        "Fail-closed: Native presentSessionStopSheet unavailable in this build.",
      );
    }
    const outcome = await binding.presentSessionStopSheet(request);
    assertNoRawKeyMaterial(outcome, "presentSessionStopSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_request) {
        throw new Error(
          "Native session stop sheet returned status='signed' without signed_request.",
        );
      }
      assertValidSignedSessionStopReq(outcome.signed_request);
      const sr = outcome.signed_request;
      if (
        sr.host_id !== request.host_id ||
        sr.request_id !== request.request_id ||
        sr.session_key !== request.session_key
      ) {
        throw new Error(
          "SECURITY VIOLATION: SignedSessionStopReq metadata does not match requested session stop.",
        );
      }
    }
    return outcome;
  },

  /**
   * Presents the native biometric confirmation sheet for emergency kill-all across the host.
   */
  async presentEmergencyStopAllSheet(
    request: NativeEmergencyStopAllSheetRequest,
  ): Promise<NativeEmergencyStopAllSheetOutcome> {
    if (!request.request_id.trim()) {
      return {
        status: "error",
        error_message: "Emergency stop-all requires a non-empty request_id.",
      };
    }
    const binding = resolveNativeBinding();
    if (typeof binding.presentEmergencyStopAllSheet !== "function") {
      throw new Error(
        "Fail-closed: Native presentEmergencyStopAllSheet unavailable in this build.",
      );
    }
    const outcome = await binding.presentEmergencyStopAllSheet(request);
    assertNoRawKeyMaterial(outcome, "presentEmergencyStopAllSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_request) {
        throw new Error(
          "Native emergency stop-all sheet returned status='signed' without signed_request.",
        );
      }
      assertValidSignedEmergencyStopAllReq(outcome.signed_request);
      const sr = outcome.signed_request;
      if (sr.host_id !== request.host_id || sr.request_id !== request.request_id) {
        throw new Error(
          "SECURITY VIOLATION: SignedEmergencyStopAllReq metadata does not match requested host/request_id.",
        );
      }
    }
    return outcome;
  },

  /**
   * Presents the native biometric confirmation sheet for updating desktop spend circuit-breaker caps.
   */
  async presentBreakerPolicySheet(
    request: NativeBreakerPolicySheetRequest,
  ): Promise<NativeBreakerPolicySheetOutcome> {
    if (!request.request_id.trim()) {
      return {
        status: "error",
        error_message: "Breaker policy update requires a non-empty request_id.",
      };
    }
    for (const [label, cap] of [
      ["daily_cap_nano_usd", request.daily_cap_nano_usd],
      ["session_cap_nano_usd", request.session_cap_nano_usd],
    ] as const) {
      if (cap !== undefined) {
        if (!Number.isSafeInteger(cap) || cap <= 0 || cap > MAX_SPEND_CAP_NANO_USD) {
          return {
            status: "error",
            error_message: `${label} must be a positive integer <= ${MAX_SPEND_CAP_NANO_USD}.`,
          };
        }
      }
    }
    const binding = resolveNativeBinding();
    if (typeof binding.presentBreakerPolicySheet !== "function") {
      throw new Error(
        "Fail-closed: Native presentBreakerPolicySheet unavailable in this build.",
      );
    }
    const outcome = await binding.presentBreakerPolicySheet(request);
    assertNoRawKeyMaterial(outcome, "presentBreakerPolicySheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_request) {
        throw new Error(
          "Native breaker policy sheet returned status='signed' without signed_request.",
        );
      }
      assertValidSignedBreakerPolicyUpdateReq(outcome.signed_request);
      const sr = outcome.signed_request;
      if (
        sr.host_id !== request.host_id ||
        sr.request_id !== request.request_id ||
        sr.enabled !== request.enabled ||
        sr.daily_cap_nano_usd !== request.daily_cap_nano_usd ||
        sr.session_cap_nano_usd !== request.session_cap_nano_usd
      ) {
        throw new Error(
          "SECURITY VIOLATION: SignedBreakerPolicyUpdateReq fields do not match requested policy.",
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
