import {
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalDecisionKind,
  type BiometricStepUpResult,
  type DecryptedPushPreview,
  type DenyOnlySignRequest,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeApprovalSheetRequest,
  type NativePtySignRequest,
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
   * Signs a single PTY command or control-signal payload with hardware P-256 biometrics,
   * producing a `SignedApprovalDecision` (`decision: "allow_once"`,
   * `ticket_id: consent_grant_id`, `input_sha256: sha256(payload)`) verified by
   * `PtyInputGate::authorize_input` on the host.
   */
  async signPtyInputPayload(
    request: NativePtySignRequest,
  ): Promise<NativeApprovalSheetOutcome> {
    if (!request.payload_b64 || request.payload_b64.trim().length === 0) {
      throw new Error("PTY input payload_b64 must be non-empty.");
    }
    if (!/^[0-9a-f]{64}$/.test(request.expected_payload_sha256)) {
      throw new Error(
        "SECURITY VIOLATION (Opus P0-7): expected_payload_sha256 must be a 64-char lowercase hex SHA-256.",
      );
    }
    const nowSec = Math.floor(Date.now() / 1000);
    if (request.expires_at <= nowSec) {
      return {
        status: "expired",
        error_message: "Desktop PTY consent token has expired.",
      };
    }

    const binding = resolveNativeBinding();
    const outcome =
      typeof binding.signPtyInputPayload === "function"
        ? await binding.signPtyInputPayload(request)
        : await binding.presentApprovalSheet({
            host_id: request.host_id,
            ticket_id: request.consent_grant_id,
            tool_name: "pty.input",
            tool_input_json: JSON.stringify({
              session_key: request.session_key,
              payload_b64: request.payload_b64,
              preview: request.preview_text,
            }),
            cwd: request.session_key,
            expected_input_sha256: request.expected_payload_sha256,
            repo_label: request.repo_label ?? request.session_key,
            harness_label: "pty",
            expires_at: request.expires_at,
          });

    assertNoRawKeyMaterial(outcome, "signPtyInputPayload");
    if (outcome.status === "signed") {
      if (!outcome.signed_decision) {
        throw new Error(
          "Native PTY signer returned status='signed' without signed_decision.",
        );
      }
      assertValidSignedApprovalDecision(outcome.signed_decision);
      const sd = outcome.signed_decision;
      if (sd.decision !== "allow_once") {
        throw new Error(
          `SECURITY VIOLATION (Opus P0-7): PTY input step-up decision must be "allow_once", got "${sd.decision}".`,
        );
      }
      if (sd.host_id !== request.host_id || sd.ticket_id !== request.consent_grant_id) {
        throw new Error(
          "SECURITY VIOLATION (Opus P0-7): SignedApprovalDecision host_id/ticket_id does not match PTY consent grant.",
        );
      }
      if (sd.input_sha256 !== request.expected_payload_sha256) {
        throw new Error(
          "SECURITY VIOLATION (Opus P0-7): SignedApprovalDecision input_sha256 does not match PTY payload SHA-256.",
        );
      }
    }
    return outcome;
  },
};
