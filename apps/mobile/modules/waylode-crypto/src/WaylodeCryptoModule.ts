import {
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  DEFAULT_X25519_GRACE_WINDOW_SECS,
  MAX_X25519_GRACE_WINDOW_SECS,
  type ApprovalDecisionKind,
  type BiometricStepUpResult,
  type CommittedX25519KeyRotation,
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
  type StagedX25519KeyRotation,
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

  /**
   * Generates a staged X25519 static keypair inside native Keychain/Keystore without
   * overwriting the active X25519 keypair, and returns ONLY the new public key + possession
   * proof signed by the device's Ed25519 or hardware P-256 key.
   */
  async stageX25519KeyRotation(requestId: string): Promise<StagedX25519KeyRotation> {
    if (!requestId || requestId.trim().length === 0) {
      throw new Error("stageX25519KeyRotation requires a non-empty requestId.");
    }
    const binding = resolveNativeBinding();
    if (typeof binding.stageX25519KeyRotation !== "function") {
      throw new Error(
        "Fail-closed: Native stageX25519KeyRotation unavailable in this build.",
      );
    }
    const staged = await binding.stageX25519KeyRotation(requestId);
    assertNoRawKeyMaterial(staged, "stageX25519KeyRotation");
    return staged;
  },

  /**
   * Atomically promotes the staged X25519 keypair to active inside native Keychain/Keystore
   * after receiving a valid `CertRenewResp` and relay acknowledgement, while retaining the
   * previous X25519 private key for a bounded grace window (default & max 15 minutes) so
   * in-flight APNs/FCM `preview_ct` wake notifications decrypt cleanly.
   */
  async commitStagedX25519KeyRotation(
    expectedNewX25519PubB64: string,
    gracePeriodSecs: number = DEFAULT_X25519_GRACE_WINDOW_SECS,
  ): Promise<CommittedX25519KeyRotation> {
    if (!expectedNewX25519PubB64 || expectedNewX25519PubB64.trim().length === 0) {
      throw new Error(
        "commitStagedX25519KeyRotation requires non-empty expectedNewX25519PubB64.",
      );
    }
    const boundedGrace = Math.max(
      1,
      Math.min(Math.floor(gracePeriodSecs), MAX_X25519_GRACE_WINDOW_SECS),
    );
    const binding = resolveNativeBinding();
    if (typeof binding.commitStagedX25519KeyRotation !== "function") {
      throw new Error(
        "Fail-closed: Native commitStagedX25519KeyRotation unavailable in this build.",
      );
    }
    const committed = await binding.commitStagedX25519KeyRotation(
      expectedNewX25519PubB64,
      boundedGrace,
    );
    assertNoRawKeyMaterial(committed, "commitStagedX25519KeyRotation");
    return committed;
  },

  /**
   * Discards and zeroizes any staged X25519 keypair without modifying the active keypair.
   * Called on mid-flight renewal failures before relay acknowledgement.
   */
  async discardStagedX25519KeyRotation(): Promise<void> {
    const binding = resolveNativeBinding();
    if (typeof binding.discardStagedX25519KeyRotation === "function") {
      await binding.discardStagedX25519KeyRotation();
    }
  },

  /**
   * Zeroizes and deletes the previous X25519 private key if its bounded grace window has expired.
   */
  async purgeExpiredPreviousX25519Key(): Promise<boolean> {
    const binding = resolveNativeBinding();
    if (typeof binding.purgeExpiredPreviousX25519Key !== "function") {
      return false;
    }
    return binding.purgeExpiredPreviousX25519Key();
  },
};
