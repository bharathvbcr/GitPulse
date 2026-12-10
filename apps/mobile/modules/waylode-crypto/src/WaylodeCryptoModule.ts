import {
  assertNoRawKeyMaterial,
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedSessionStop,
  assertValidSignedSteeringConfirm,
  assertValidSignedWorkspaceTxCommit,
  type ApprovalDecisionKind,
  type BiometricStepUpResult,
  type DecryptedPushPreview,
  type DenyOnlySignRequest,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeApprovalSheetRequest,
  type NativeLifecycleSheetOutcome,
  type NativeLifecycleSheetRequest,
  type NativeStopSheetOutcome,
  type NativeStopSheetRequest,
  type NativeWaylodeCryptoBinding,
  type NativeSteeringSheetOutcome,
  type NativeSteeringSheetRequest,
  type PendingDenialEntry,
  type NativeWorkspaceTxSheetOutcome,
  type NativeWorkspaceTxSheetRequest,
  type RelayAuthHeaders,
  type SignedApprovalDecision,
  type TunnelInitiatorParams,
  type VerifyApprovalDecisionParams,
  type VerifyRevocationListParams,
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

  /**
   * Persists a paired host's 32-byte Ed25519 public key into the iOS App Group Keychain
   * (`gitpulse.host.<id>.ed25519_pub`) or Android `gitpulse_pinned_hosts` SharedPreferences
   * (`ed25519_pub_<id>`) so push extensions can verify and decrypt previews locally.
   */
  async pinHostEd25519PubKey(hostId: string, ed25519PubB64: string): Promise<void> {
    const trimmedHost = hostId.trim();
    const trimmedPub = ed25519PubB64.trim();
    if (!trimmedHost) {
      throw new Error("pinHostEd25519PubKey requires a non-empty hostId.");
    }
    if (!/^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/.test(trimmedPub)) {
      throw new Error(
        "pinHostEd25519PubKey requires canonical base64 of a 32-byte Ed25519 public key.",
      );
    }
    const binding = resolveNativeBinding();
    if (typeof binding.pinHostEd25519PubKey !== "function") {
      throw new Error("Fail-closed: Native pinHostEd25519PubKey unavailable in this build.");
    }
    await binding.pinHostEd25519PubKey(trimmedHost, trimmedPub);
  },

  /**
   * Reads queued Android lock-screen Deny actions from `gitpulse_pending_denials`.
   * Strictly filters to `deny` and `deny_and_interrupt` (Opus M1).
   */
  async getPendingDenials(): Promise<PendingDenialEntry[]> {
    const binding = resolveNativeBinding();
    if (typeof binding.getPendingDenials !== "function") {
      return [];
    }
    const entries = await binding.getPendingDenials();
    assertNoRawKeyMaterial(entries, "getPendingDenials");
    return entries.filter(
      (entry) =>
        (entry.decision === "deny" || entry.decision === "deny_and_interrupt") &&
        typeof entry.ticket_id === "string" &&
        entry.ticket_id.length > 0,
    );
  },

  /**
   * Removes a processed entry from `gitpulse_pending_denials` after signing & dispatch.
   */
  async clearPendingDenial(ticketId: string): Promise<void> {
    if (!ticketId.trim()) return;
    const binding = resolveNativeBinding();
    if (typeof binding.clearPendingDenial !== "function") {
      return;
    }
    await binding.clearPendingDenial(ticketId);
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
   * Presents the native biometric confirmation sheet for standalone agent lifecycle
   * controls (`interrupt`, `stop`, `resume`), signing `gitpulse-lifecycle/v1\n` +
   * canonical JSON with the hardware P-256 key.
   */
  async presentLifecycleConfirmSheet(
    request: NativeLifecycleSheetRequest,
  ): Promise<NativeLifecycleSheetOutcome> {
    const binding = resolveNativeBinding();
    if (typeof binding.presentLifecycleConfirmSheet !== "function") {
      return {
        status: "error",
        error_message:
          "Native hardware P-256 lifecycle signing sheet is unavailable in this build.",
      };
    }
    const outcome = await binding.presentLifecycleConfirmSheet(request);
    assertNoRawKeyMaterial(outcome, "presentLifecycleConfirmSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_lifecycle) {
        throw new Error(
          "Native lifecycle sheet returned status='signed' without signed_lifecycle.",
        );
      }
      assertValidSignedAgentLifecycle(outcome.signed_lifecycle);
      const sl = outcome.signed_lifecycle;
      if (
        sl.host_id !== request.host_id ||
        sl.session_key !== request.session_key ||
        sl.request_id !== request.request_id ||
        sl.action !== request.action
      ) {
        throw new Error(
          "SECURITY VIOLATION: SignedAgentLifecycle metadata does not match requested lifecycle envelope.",
        );
      }
    }
    return outcome;
  },

  /**
   * Presents the native/Rust hardware P-256 signing sheet for a planned host workspace transaction.
   * One biometric signature authorizes the canonical `plan_sha256` (`gitpulse-workspace-tx/v1\n`).
   */
  async presentWorkspaceTxSheet(
    request: NativeWorkspaceTxSheetRequest,
  ): Promise<NativeWorkspaceTxSheetOutcome> {
    const nowSec = Math.floor(Date.now() / 1000);
    if (request.expires_at <= nowSec) {
      return {
        status: "expired",
        error_message: "Workspace transaction plan has expired; re-plan on host.",
      };
    }
    if (!/^[0-9a-f]{64}$/.test(request.plan_sha256)) {
      return {
        status: "error",
        error_message: "Invalid workspace transaction plan_sha256.",
      };
    }
    const binding = resolveNativeBinding();
    if (typeof binding.presentWorkspaceTxSheet !== "function") {
      return {
        status: "error",
        error_message:
          "Native presentWorkspaceTxSheet unavailable in this build. Rebuild expo-dev-client with Rust UniFFI.",
      };
    }
    const outcome = await binding.presentWorkspaceTxSheet(request);
    assertNoRawKeyMaterial(outcome, "presentWorkspaceTxSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_commit) {
        throw new Error(
          "Native workspace tx sheet returned status='signed' without signed_commit.",
        );
      }
      assertValidSignedWorkspaceTxCommit(outcome.signed_commit);
      const sc = outcome.signed_commit;
      if (
        sc.host_id !== request.host_id ||
        sc.tx_id !== request.tx_id ||
        sc.session_key !== request.session_key ||
        sc.plan_sha256 !== request.plan_sha256
      ) {
        throw new Error(
          "SECURITY VIOLATION: SignedWorkspaceTxCommit metadata does not match planned workspace transaction.",
        );
      }
    }
    return outcome;
  },

  /**
   * Presents the native biometric confirmation sheet for a standalone remote
   * session interrupt or stop (`SignedSessionStop`).
   * Fails closed if the native signer is unavailable or returns mismatched metadata.
   */
  async presentStopConfirmSheet(
    request: NativeStopSheetRequest,
  ): Promise<NativeStopSheetOutcome> {
    if (!request.session_key || !request.request_id || !request.host_id) {
      return {
        status: "error",
        error_message: "Stop request requires host_id, session_key, and request_id.",
      };
    }
    const binding = resolveNativeBinding();
    if (typeof binding.presentStopConfirmSheet !== "function") {
      return {
        status: "error",
        error_message:
          "Hardware P-256 stop signing is unavailable in this build. Update the native client.",
      };
    }
    const outcome = await binding.presentStopConfirmSheet(request);
    assertNoRawKeyMaterial(outcome, "presentStopConfirmSheet");
    if (outcome.status === "signed") {
      if (!outcome.signed_stop) {
        throw new Error(
          "Native stop confirmation sheet returned status='signed' without signed_stop.",
        );
      }
      assertValidSignedSessionStop(outcome.signed_stop);
      const ss = outcome.signed_stop;
      if (
        ss.host_id !== request.host_id ||
        ss.session_key !== request.session_key ||
        ss.request_id !== request.request_id ||
        ss.mode !== request.mode
      ) {
        throw new Error(
          "SECURITY VIOLATION: SignedSessionStop metadata does not match requested stop envelope.",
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

  async verifyRevocationList(params: VerifyRevocationListParams): Promise<number> {
    if (!params.revocations_json || params.revocations_json.trim().length === 0) {
      throw new Error("Fail-closed: revocations_json must be non-empty.");
    }
    if (!Number.isInteger(params.min_revocation_version) || params.min_revocation_version < 0) {
      throw new Error("Fail-closed: min_revocation_version must be a non-negative integer.");
    }
    const binding = resolveNativeBinding();
    if (typeof binding.verifyRevocationList !== "function") {
      throw new Error("Fail-closed: Native verifyRevocationList unavailable in this build.");
    }
    const verifiedVersion = await binding.verifyRevocationList(params);
    if (!Number.isInteger(verifiedVersion) || verifiedVersion < params.min_revocation_version) {
      throw new Error(
        `Fail-closed: Verified revocation list version (${String(verifiedVersion)}) regressed below minimum (${params.min_revocation_version}).`,
      );
    }
    return verifiedVersion;
  },

  async getMinRevocationVersion(accountKey: string): Promise<number> {
    const trimmed = accountKey.trim();
    if (!trimmed) {
      throw new Error("Fail-closed: accountKey must be non-empty.");
    }
    const binding = resolveNativeBinding();
    if (typeof binding.getMinRevocationVersion !== "function") {
      return 0;
    }
    const value = await binding.getMinRevocationVersion(trimmed);
    return Number.isInteger(value) && value >= 0 ? value : 0;
  },

  async setMinRevocationVersion(accountKey: string, version: number): Promise<void> {
    const trimmed = accountKey.trim();
    if (!trimmed) {
      throw new Error("Fail-closed: accountKey must be non-empty.");
    }
    if (!Number.isInteger(version) || version < 0) {
      throw new Error("Fail-closed: min_revocation_version must be a non-negative integer.");
    }
    const binding = resolveNativeBinding();
    if (typeof binding.setMinRevocationVersion !== "function") {
      return;
    }
    await binding.setMinRevocationVersion(trimmed, version);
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
