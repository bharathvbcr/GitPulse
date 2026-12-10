/**
 * Minimal stable TypeScript types for the native `WaylodeCrypto` Expo Module (Opus M1–M4).
 * Aligned 100% with `src-tauri/crates/waylode-protocol/src/uniffi_api.rs` & `wire.rs` (board #18).
 *
 * Security Invariants:
 * - Opus M2: Raw private key bytes (Ed25519, X25519, or P-256) NEVER cross the JS bridge.
 *   Only public keys, opaque tunnel handles, signatures, and decrypted application payloads
 *   are returned to JS.
 * - Opus M1 & M3: `allow_once` decisions may ONLY be produced by the native/Rust
 *   `WaylodeApprovalSheet`, which calls Rust `render_canonical_tool_input` + `hash_canonical`,
 *   renders the exact canonical bytes natively, and signs with hardware P-256 under biometrics.
 * - Opus P0-4: `ApprovalDecisionKind` is strictly `"allow_once" | "deny" | "deny_and_interrupt"`.
 *   `updatedInput` and `updatedPermissions` are forbidden.
 */

export const ALLOWED_APPROVAL_DECISIONS = [
  "allow_once",
  "deny",
  "deny_and_interrupt",
] as const;

export type ApprovalDecisionKind = (typeof ALLOWED_APPROVAL_DECISIONS)[number];
export type DenyOnlyDecisionKind = "deny" | "deny_and_interrupt";

export const ALLOWED_AGENT_LIFECYCLE_ACTIONS = ["interrupt", "stop", "resume"] as const;
export type AgentLifecycleAction = (typeof ALLOWED_AGENT_LIFECYCLE_ACTIONS)[number];

/**
 * Public-only device key material returned by native Keychain/Keystore + Secure Enclave/StrongBox.
 * Notice: ZERO private key or seed properties exist on this interface.
 */
export interface DevicePublicKeys {
  readonly device_id: string;
  readonly ed25519_pub_b64: string;
  readonly x25519_pub_b64: string;
  /** Uncompressed SEC1 P-256 public key (base64) enrolled in DeviceCertificate v2. */
  readonly approval_pub_p256_b64: string;
  /** True if backed by iOS Secure Enclave or Android StrongBox; false if TEE fallback. */
  readonly hardware_backed: boolean;
  readonly key_storage_backend: "ios_secure_enclave" | "android_strongbox" | "android_tee";
}

export interface RelayAuthHeaders {
  readonly "X-GitPulse-Device": string;
  readonly "X-GitPulse-Timestamp": string;
  readonly "X-GitPulse-Signature": string;
}

export interface DecryptedPushPreview {
  readonly ticket_id: string;
  readonly title: string;
  readonly subtitle: string;
  readonly body: string;
}

export interface NativeApprovalSheetRequest {
  readonly host_id: string;
  readonly ticket_id: string;
  readonly tool_name: string;
  /** Raw JSON of tool_input; native calls Rust `render_canonical_tool_input` & `hash_canonical`. */
  readonly tool_input_json: string;
  readonly cwd: string;
  readonly expected_input_sha256: string;
  readonly repo_label: string;
  readonly worktree_label?: string;
  readonly harness_label: string;
  /** Unix timestamp in seconds (matches `ApprovalTicket.expires_at`). */
  readonly expires_at: number;
}

/**
 * Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SignedApprovalDecision` (`#[serde(deny_unknown_fields)]`).
 */
export interface SignedApprovalDecision {
  readonly host_id: string;
  readonly ticket_id: string;
  readonly input_sha256: string;
  readonly decision: ApprovalDecisionKind;
  readonly nonce: string;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly device_id: string;
  readonly step_up_confirmed?: boolean;
  readonly sig_p256_der_b64: string;
}

export interface NativeApprovalSheetOutcome {
  readonly status: "signed" | "cancelled" | "hash_mismatch" | "biometric_failed" | "expired";
  readonly signed_decision?: SignedApprovalDecision;
  readonly computed_input_sha256?: string;
  readonly error_message?: string;
  /** True when Android Keystore regenerated a biometric-invalidated P-256 key; Desktop must re-pair/rotate. */
  readonly key_regenerated?: boolean;
}

export interface DenyOnlySignRequest {
  readonly host_id: string;
  readonly ticket_id: string;
  readonly input_sha256: string;
  readonly decision: DenyOnlyDecisionKind;
  readonly expires_at: number;
}

export interface PendingDenialEntry {
  readonly ticket_id: string;
  readonly host_id: string;
  readonly input_sha256: string;
  readonly decision: DenyOnlyDecisionKind;
  readonly expires_at: number;
  readonly created_at_ms: number;
}

/**
 * Hardware P-256 signed steering confirmation (Opus #23 P1 steering authenticity).
 * Domain: `gitpulse-steering/v1\n` + canonical sorted JSON.
 * Signed exclusively from the native steering sheet after rendering the exact steering text
 * natively and authenticating with Secure Enclave / StrongBox biometrics.
 */
export interface SignedSteeringConfirm {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly expect_route: string;
  readonly text_sha256: string;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly nonce: string;
  readonly device_id: string;
  readonly sig_p256_der_b64: string;
}

export interface NativeSteeringSheetRequest {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly expect_route: string;
  readonly delivery_mode: string;
  /** Exact steering text rendered natively and SHA-256 hashed in Rust before P-256 signing. */
  readonly text: string;
  readonly repo_label: string;
  readonly harness_label: string;
  readonly warning?: string;
  /** Validity window in seconds for the signed confirmation envelope (default 300s). */
  readonly ttl_sec?: number;
}

export interface NativeSteeringSheetOutcome {
  readonly status: "signed" | "cancelled" | "biometric_failed" | "error";
  readonly signed_confirm?: SignedSteeringConfirm;
  readonly computed_text_sha256?: string;
  readonly error_message?: string;
  /** True when Android Keystore regenerated a biometric-invalidated P-256 key; Desktop must re-pair/rotate. */
  readonly key_regenerated?: boolean;
}

/**
 * Hardware P-256 signed standalone agent lifecycle command (`interrupt` | `stop` | `resume`).
 * Domain: `gitpulse-lifecycle/v1\n` + canonical sorted JSON.
 */
export interface SignedAgentLifecycle {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly action: AgentLifecycleAction;
  readonly nonce: string;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly device_id: string;
  readonly sig_p256_der_b64: string;
}

export interface NativeLifecycleSheetRequest {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly action: AgentLifecycleAction;
  readonly repo_label: string;
  readonly harness_label: string;
  readonly session_title: string;
  /** Validity window in seconds for the signed lifecycle envelope (default 120s). */
  readonly ttl_sec?: number;
}

export interface NativeLifecycleSheetOutcome {
  readonly status: "signed" | "cancelled" | "biometric_failed" | "error";
  readonly signed_lifecycle?: SignedAgentLifecycle;
  readonly error_message?: string;
}

/**
 * Hardware P-256 signed workspace transaction commit.
 * Domain: `gitpulse-workspace-tx/v1\n` + canonical sorted JSON.
 * One hardware P-256 signature authorizes the entire host-planned multi-step recipe
 * bound to its canonical `plan_sha256`.
 */
export interface SignedWorkspaceTxCommit {
  readonly host_id: string;
  readonly tx_id: string;
  readonly session_key: string;
  readonly plan_sha256: string;
  readonly nonce: string;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly device_id: string;
  readonly sig_p256_der_b64: string;
}

export interface NativeWorkspaceTxSheetRequest {
  readonly host_id: string;
  readonly tx_id: string;
  readonly session_key: string;
  readonly recipe: string;
  readonly plan_sha256: string;
  readonly repo_label: string;
  readonly step_summaries: readonly string[];
  readonly warnings: readonly string[];
  readonly expires_at: number;
}

export interface NativeWorkspaceTxSheetOutcome {
  readonly status: "signed" | "cancelled" | "biometric_failed" | "expired" | "error";
  readonly signed_commit?: SignedWorkspaceTxCommit;
  readonly error_message?: string;
}

export const ALLOWED_SESSION_STOP_MODES = ["interrupt_turn", "stop_session"] as const;
export type SessionStopMode = (typeof ALLOWED_SESSION_STOP_MODES)[number];

/**
 * Hardware P-256 signed standalone session stop envelope.
 * Matches `src-tauri/crates/waylode-protocol/src/wire.rs` `SignedSessionStop` (`#[serde(deny_unknown_fields)]`).
 * Domain: `gitpulse-session-stop/v1\n` + canonical sorted JSON.
 */
export interface SignedSessionStop {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly mode: SessionStopMode;
  readonly nonce: string;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly device_id: string;
  readonly sig_p256_der_b64: string;
}

export interface NativeStopSheetRequest {
  readonly host_id: string;
  readonly session_key: string;
  readonly request_id: string;
  readonly mode: SessionStopMode;
  readonly repo_label: string;
  readonly session_title: string;
  readonly harness_label: string;
  /** Validity window in seconds for the signed stop envelope (default 120s). */
  readonly ttl_sec?: number;
}

export interface NativeStopSheetOutcome {
  readonly status: "signed" | "cancelled" | "biometric_failed" | "error";
  readonly signed_stop?: SignedSessionStop;
  readonly error_message?: string;
}

export interface VerifyApprovalDecisionParams {
  readonly decision_json: string;
  readonly cert_json: string;
  readonly expected_host_id: string;
  readonly expected_ticket_id: string;
  readonly expected_input_sha256: string;
  readonly revocations_json: string;
  readonly min_revocation_version: number;
  readonly now_sec: number;
}

export interface VerifyRevocationListParams {
  readonly revocations_json: string;
  readonly min_revocation_version: number;
  readonly now_sec: number;
}

export interface TunnelInitiatorParams {
  readonly remote_cert_json: string;
  readonly revocations_json: string;
  readonly min_revocation_version: number;
  readonly now_sec: number;
  readonly stream_id: string;
  readonly host_epoch: number;
}

export interface BiometricStepUpResult {
  readonly ok: boolean;
  readonly attested_at_ms?: number;
  readonly signed_decision?: SignedApprovalDecision;
  readonly error_message?: string;
}

export interface NativeWaylodeCryptoBinding {
  ensureDeviceKeys(): Promise<DevicePublicKeys>;
  hashCanonical(toolName: string, toolInputJson: string, cwd: string): Promise<string>;
  renderCanonicalToolInput(toolName: string, toolInputJson: string, cwd: string): Promise<string>;
  signRelayRequest(
    method: string,
    requestUri: string,
    timestampMs: number,
    bodyBytesB64: string,
  ): Promise<RelayAuthHeaders>;
  openPreview(
    previewCtB64: string,
    senderEd25519PubB64: string,
    expectedSenderDeviceId: string,
  ): Promise<DecryptedPushPreview>;
  pinHostEd25519PubKey?(hostId: string, ed25519PubB64: string): Promise<void>;
  getPendingDenials?(): Promise<PendingDenialEntry[]>;
  clearPendingDenial?(ticketId: string): Promise<void>;
  tunnelInitiatorNew(params: TunnelInitiatorParams): Promise<{
    session_id: string;
    handshake_init_b64: string;
  }>;
  tunnelHandshakeComplete(
    sessionId: string,
    msg2B64: string,
  ): Promise<{ session_id: string; handshake_hash_b64: string }>;
  tunnelEncrypt(sessionId: string, plaintextB64: string): Promise<string>;
  tunnelDecrypt(sessionId: string, ciphertextB64: string): Promise<string>;
  tunnelClose(sessionId: string): Promise<void>;
  presentApprovalSheet(request: NativeApprovalSheetRequest): Promise<NativeApprovalSheetOutcome>;
  presentSteeringConfirmSheet(
    request: NativeSteeringSheetRequest,
  ): Promise<NativeSteeringSheetOutcome>;
  presentLifecycleConfirmSheet?(
    request: NativeLifecycleSheetRequest,
  ): Promise<NativeLifecycleSheetOutcome>;
  presentWorkspaceTxSheet?(
    request: NativeWorkspaceTxSheetRequest,
  ): Promise<NativeWorkspaceTxSheetOutcome>;
  presentStopConfirmSheet?(
    request: NativeStopSheetRequest,
  ): Promise<NativeStopSheetOutcome>;
  signDenyDecision(request: DenyOnlySignRequest): Promise<SignedApprovalDecision>;
  verifyApprovalDecision(params: VerifyApprovalDecisionParams): Promise<ApprovalDecisionKind>;
  verifyRevocationList(params: VerifyRevocationListParams): Promise<number>;
  getMinRevocationVersion?(accountKey: string): Promise<number>;
  setMinRevocationVersion?(accountKey: string, version: number): Promise<void>;
  authenticateBiometricStepUp(reason: string): Promise<BiometricStepUpResult>;
}

const FORBIDDEN_KEY_FIELD_PATTERNS = [
  "private",
  "secret",
  "seed",
  "raw_key",
  "rawkey",
  "priv_key",
  "privkey",
  "signing_key",
  "signingkey",
  "pkcs8",
] as const;

const FORBIDDEN_APPROVAL_KEYS = new Set([
  "updatedInput",
  "updated_input",
  "updatedPermissions",
  "updated_permissions",
]);

const ALLOWED_SIGNED_DECISION_KEYS = new Set([
  "host_id",
  "ticket_id",
  "input_sha256",
  "decision",
  "nonce",
  "issued_at",
  "expires_at",
  "device_id",
  "step_up_confirmed",
  "sig_p256_der_b64",
]);

/**
 * Opus M2 guard: Ensures no native bridge return value ever leaks private/raw key bytes to JS.
 */
export function assertNoRawKeyMaterial(payload: unknown, path = "root"): void {
  if (payload === null || payload === undefined || typeof payload !== "object") {
    return;
  }
  if (payload instanceof Uint8Array || payload instanceof ArrayBuffer) {
    throw new Error(
      `SECURITY VIOLATION (Opus M2): Binary key buffer crossed JS bridge at ${path}.`,
    );
  }
  for (const [key, value] of Object.entries(payload as Record<string, unknown>)) {
    const keyLower = key.toLowerCase();
    for (const pattern of FORBIDDEN_KEY_FIELD_PATTERNS) {
      if (keyLower.includes(pattern)) {
        throw new Error(
          `SECURITY VIOLATION (Opus M2): Forbidden private/raw key field "${path}.${key}" crossed JS bridge.`,
        );
      }
    }
    if (value && typeof value === "object") {
      assertNoRawKeyMaterial(value, `${path}.${key}`);
    }
  }
}

/**
 * Opus P0-4 guard: Mirrors `#[serde(deny_unknown_fields)]` on Rust `SignedApprovalDecision`.
 * Strictly accepts ONLY `allow_once | deny | deny_and_interrupt` and rejects
 * `updatedInput`, `updatedPermissions`, or any unknown field.
 */
export function assertValidSignedApprovalDecision(
  candidate: unknown,
): asserts candidate is SignedApprovalDecision {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SECURITY VIOLATION (Opus P0-4): ApprovalDecision must be a JSON object.");
  }

  const record = candidate as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (FORBIDDEN_APPROVAL_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION (Opus P0-4): Forbidden field "${key}" in ApprovalDecision. Mobile may only emit allow_once, deny, or deny_and_interrupt.`,
      );
    }
    if (!ALLOWED_SIGNED_DECISION_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION (Opus P0-4): Unknown field "${key}" rejected by SignedApprovalDecision deny_unknown_fields contract.`,
      );
    }
  }

  const decision = record.decision;
  if (
    typeof decision !== "string" ||
    !(ALLOWED_APPROVAL_DECISIONS as readonly string[]).includes(decision)
  ) {
    throw new Error(
      `SECURITY VIOLATION (Opus P0-4): Invalid approval decision "${String(decision)}". Allowed: allow_once | deny | deny_and_interrupt.`,
    );
  }

  const requiredStringFields = [
    "host_id",
    "ticket_id",
    "input_sha256",
    "nonce",
    "device_id",
    "sig_p256_der_b64",
  ] as const;
  for (const field of requiredStringFields) {
    if (typeof record[field] !== "string" || (record[field] as string).length === 0) {
      throw new Error(`Invalid SignedApprovalDecision: missing non-empty "${field}".`);
    }
  }

  if (typeof record.issued_at !== "number" || typeof record.expires_at !== "number") {
    throw new Error("Invalid SignedApprovalDecision: issued_at and expires_at must be numbers.");
  }

  if (record.step_up_confirmed !== undefined && typeof record.step_up_confirmed !== "boolean") {
    throw new Error("Invalid SignedApprovalDecision: step_up_confirmed must be a boolean.");
  }

  assertNoRawKeyMaterial(record, "SignedApprovalDecision");
}

const ALLOWED_SIGNED_STEERING_KEYS = new Set([
  "host_id",
  "session_key",
  "request_id",
  "expect_route",
  "text_sha256",
  "issued_at",
  "expires_at",
  "nonce",
  "device_id",
  "sig_p256_der_b64",
]);

/**
 * Opus #23 P1 guard: Strictly validates a hardware-signed `SignedSteeringConfirm`
 * (`#[serde(deny_unknown_fields)]` parity) before sending over the tunnel.
 */
export function assertValidSignedSteeringConfirm(
  candidate: unknown,
): asserts candidate is SignedSteeringConfirm {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error(
      "SECURITY VIOLATION (Opus #23 P1): SignedSteeringConfirm must be a JSON object.",
    );
  }
  const record = candidate as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!ALLOWED_SIGNED_STEERING_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION (Opus #23 P1): Unknown field "${key}" rejected in SignedSteeringConfirm.`,
      );
    }
  }

  const requiredStringFields = [
    "host_id",
    "session_key",
    "request_id",
    "expect_route",
    "text_sha256",
    "nonce",
    "device_id",
    "sig_p256_der_b64",
  ] as const;
  for (const field of requiredStringFields) {
    if (typeof record[field] !== "string" || (record[field] as string).length === 0) {
      throw new Error(`Invalid SignedSteeringConfirm: missing non-empty "${field}".`);
    }
  }

  if (!/^[0-9a-f]{64}$/.test(record.text_sha256 as string)) {
    throw new Error(
      "Invalid SignedSteeringConfirm: text_sha256 must be a 64-char lowercase hex SHA-256.",
    );
  }
  if (typeof record.issued_at !== "number" || typeof record.expires_at !== "number") {
    throw new Error("Invalid SignedSteeringConfirm: issued_at and expires_at must be numbers.");
  }
  if (record.expires_at <= record.issued_at) {
    throw new Error("Invalid SignedSteeringConfirm: expires_at must be after issued_at.");
  }

  assertNoRawKeyMaterial(record, "SignedSteeringConfirm");
}

const ALLOWED_SIGNED_LIFECYCLE_KEYS = new Set([
  "host_id",
  "session_key",
  "request_id",
  "action",
  "nonce",
  "issued_at",
  "expires_at",
  "device_id",
  "sig_p256_der_b64",
]);

/**
 * Strictly validates a hardware-signed `SignedAgentLifecycle` (`#[serde(deny_unknown_fields)]` parity)
 * before transmitting an `agent_lifecycle_req` over the encrypted tunnel.
 */
export function assertValidSignedAgentLifecycle(
  candidate: unknown,
): asserts candidate is SignedAgentLifecycle {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SECURITY VIOLATION: SignedAgentLifecycle must be a JSON object.");
  }
  const record = candidate as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!ALLOWED_SIGNED_LIFECYCLE_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION: Unknown field "${key}" rejected in SignedAgentLifecycle.`,
      );
    }
  }
  if (
    typeof record.action !== "string" ||
    !(ALLOWED_AGENT_LIFECYCLE_ACTIONS as readonly string[]).includes(record.action)
  ) {
    throw new Error(
      `SECURITY VIOLATION: Invalid AgentLifecycleAction "${String(record.action)}". Allowed: interrupt | stop | resume.`,
    );
  }
  const requiredStringFields = [
    "host_id",
    "session_key",
    "request_id",
    "nonce",
    "device_id",
    "sig_p256_der_b64",
  ] as const;
  for (const field of requiredStringFields) {
    if (typeof record[field] !== "string" || (record[field] as string).length === 0) {
      throw new Error(`Invalid SignedAgentLifecycle: missing non-empty "${field}".`);
    }
  }
  if (typeof record.issued_at !== "number" || typeof record.expires_at !== "number") {
    throw new Error("Invalid SignedAgentLifecycle: issued_at and expires_at must be numbers.");
  }
  if (record.expires_at <= record.issued_at) {
    throw new Error("Invalid SignedAgentLifecycle: expires_at must be after issued_at.");
  }

  assertNoRawKeyMaterial(record, "SignedAgentLifecycle");
}

const ALLOWED_SIGNED_WORKSPACE_TX_KEYS = new Set([
  "host_id",
  "tx_id",
  "session_key",
  "plan_sha256",
  "nonce",
  "issued_at",
  "expires_at",
  "device_id",
  "sig_p256_der_b64",
]);

/**
 * Strictly validates a hardware-signed `SignedWorkspaceTxCommit`
 * (`#[serde(deny_unknown_fields)]` parity) before sending over the tunnel.
 */
export function assertValidSignedWorkspaceTxCommit(
  candidate: unknown,
): asserts candidate is SignedWorkspaceTxCommit {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SECURITY VIOLATION: SignedWorkspaceTxCommit must be a JSON object.");
  }
  const record = candidate as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!ALLOWED_SIGNED_WORKSPACE_TX_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION: Unknown field "${key}" rejected in SignedWorkspaceTxCommit.`,
      );
    }
  }
  const requiredStringFields = [
    "host_id",
    "tx_id",
    "session_key",
    "plan_sha256",
    "nonce",
    "device_id",
    "sig_p256_der_b64",
  ] as const;
  for (const field of requiredStringFields) {
    if (typeof record[field] !== "string" || (record[field] as string).length === 0) {
      throw new Error(`Invalid SignedWorkspaceTxCommit: missing non-empty "${field}".`);
    }
  }
  if (!/^[0-9a-f]{64}$/.test(record.plan_sha256 as string)) {
    throw new Error(
      "Invalid SignedWorkspaceTxCommit: plan_sha256 must be a 64-char lowercase hex SHA-256.",
    );
  }
  if (typeof record.issued_at !== "number" || typeof record.expires_at !== "number") {
    throw new Error("Invalid SignedWorkspaceTxCommit: issued_at and expires_at must be numbers.");
  }
  if (record.expires_at <= record.issued_at) {
    throw new Error("Invalid SignedWorkspaceTxCommit: expires_at must be after issued_at.");
  }
  assertNoRawKeyMaterial(record, "SignedWorkspaceTxCommit");
}

const ALLOWED_SIGNED_STOP_KEYS = new Set([
  "host_id",
  "session_key",
  "request_id",
  "mode",
  "nonce",
  "issued_at",
  "expires_at",
  "device_id",
  "sig_p256_der_b64",
]);

/**
 * Strictly validates a hardware-signed `SignedSessionStop`
 * (`#[serde(deny_unknown_fields)]` parity) before sending over the tunnel.
 */
export function assertValidSignedSessionStop(
  candidate: unknown,
): asserts candidate is SignedSessionStop {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("SECURITY VIOLATION: SignedSessionStop must be a JSON object.");
  }
  const record = candidate as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!ALLOWED_SIGNED_STOP_KEYS.has(key)) {
      throw new Error(
        `SECURITY VIOLATION: Unknown field "${key}" rejected by SignedSessionStop deny_unknown_fields contract.`,
      );
    }
  }

  const mode = record.mode;
  if (
    typeof mode !== "string" ||
    !(ALLOWED_SESSION_STOP_MODES as readonly string[]).includes(mode)
  ) {
    throw new Error(
      `SECURITY VIOLATION: Invalid SessionStopMode "${String(mode)}". Allowed: interrupt_turn | stop_session.`,
    );
  }

  const requiredStringFields = [
    "host_id",
    "session_key",
    "request_id",
    "nonce",
    "device_id",
    "sig_p256_der_b64",
  ] as const;
  for (const field of requiredStringFields) {
    if (typeof record[field] !== "string" || (record[field] as string).length === 0) {
      throw new Error(`Invalid SignedSessionStop: missing non-empty "${field}".`);
    }
  }

  if (typeof record.issued_at !== "number" || typeof record.expires_at !== "number") {
    throw new Error("Invalid SignedSessionStop: issued_at and expires_at must be numbers.");
  }
  if (record.expires_at <= record.issued_at) {
    throw new Error("Invalid SignedSessionStop: expires_at must be after issued_at.");
  }

  assertNoRawKeyMaterial(record, "SignedSessionStop");
}
