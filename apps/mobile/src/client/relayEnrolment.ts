import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
  type DevicePublicKeys,
  type PinPairedHostParams,
} from "@waylode/crypto";
import {
  PAIRING_QR_MAX_TTL_MS,
  assertPairingSafetyCodeMatch,
  type PairingQrPayload,
} from "../protocol/types";
import {
  RelayHttpError,
  assertSecureRelayUrl,
  base64ToUtf8,
  toHttpBaseUrl,
  utf8ToBase64,
  type RelayFetchImpl,
} from "./noiseRelayTransport";

export type EnrolmentPhase =
  | "publishing_key"
  | "submitting_enrolment"
  | "awaiting_approval"
  | "pinning_keys"
  | "connecting"
  | "paired";

export type EnrolmentCryptoFacade = Pick<
  typeof WaylodeCrypto,
  "derivePairingSafetyCode" | "signRelayRequest"
>;

export interface EnrolMobileDeviceOptions {
  readonly qr: PairingQrPayload;
  readonly deviceKeys: DevicePublicKeys;
  /** Safety code confirmed by the user; must match locally derived Rust safety code. */
  readonly confirmedSafetyCode: string;
  readonly signal?: AbortSignal;
  readonly onProgress?: (phase: EnrolmentPhase) => void;
  readonly pollIntervalMs?: number;
  /** Bounded timeout in ms; always capped at `PAIRING_QR_MAX_TTL_MS` (10 minutes). */
  readonly maxTimeoutMs?: number;
  readonly fetchImpl?: RelayFetchImpl;
  readonly crypto?: EnrolmentCryptoFacade;
  readonly now?: () => number;
  readonly sleep?: (ms: number, signal?: AbortSignal) => Promise<void>;
}

export interface EnrolmentBundle {
  readonly hostId: string;
  readonly hostLabel?: string;
  readonly relayUrl: string;
  readonly accountIdentityPubEd25519B64: string;
  readonly remoteCertJson: string;
  readonly deviceCertJson: string;
  readonly derivedSafetyCode: string;
  readonly pinParams: PinPairedHostParams;
}

export class EnrolmentCancelledError extends Error {
  constructor(message = "Pairing enrolment was cancelled.") {
    super(message);
    this.name = "EnrolmentCancelledError";
  }
}

export class EnrolmentTimeoutError extends Error {
  constructor(
    message = "Pairing timed out waiting for Desktop approval. Generate a fresh QR code on Desktop and try again.",
  ) {
    super(message);
    this.name = "EnrolmentTimeoutError";
  }
}

export class EnrolmentRejectedError extends Error {
  constructor(message = "Pairing enrolment was rejected by the Desktop host.") {
    super(message);
    this.name = "EnrolmentRejectedError";
  }
}

interface SelfEnrolmentResponse {
  readonly status?: string;
  readonly certificate?: string;
  readonly payload?: string;
  readonly identity_public_key?: string;
  readonly host_certificate?: string;
  readonly host_label?: string;
  readonly reason?: string;
}

interface RelayIdentityResponse {
  readonly identity_public_key?: string;
  readonly certificate?: string;
}

const DEFAULT_POLL_INTERVAL_MS = 1_500;
const CANONICAL_32_BYTE_B64_RE = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;

function checkAborted(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new EnrolmentCancelledError();
  }
}

function defaultSleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) {
    return Promise.reject(new EnrolmentCancelledError());
  }
  return new Promise<void>((resolve, reject) => {
    const onAbort = () => {
      clearTimeout(timer);
      reject(new EnrolmentCancelledError());
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function decodeJsonBase64(b64: string, label: string): { rawJson: string; parsed: Record<string, unknown> } {
  let rawJson: string;
  try {
    rawJson = base64ToUtf8(b64);
  } catch {
    throw new Error(`Fail-closed: Invalid base64 in ${label}.`);
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch {
    throw new Error(`Fail-closed: Decoded ${label} is not valid JSON.`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`Fail-closed: Decoded ${label} must be a JSON object.`);
  }
  return { rawJson, parsed: parsed as Record<string, unknown> };
}

function tryDecodeBundlePayload(payloadB64: string | undefined): {
  identity_public_key?: string;
  host_certificate?: string;
  remote_cert_json?: string;
  host_label?: string;
} {
  if (!payloadB64) return {};
  try {
    const { parsed } = decodeJsonBase64(payloadB64, "enrolment payload");
    return {
      identity_public_key:
        typeof parsed.identity_public_key === "string" ? parsed.identity_public_key : undefined,
      host_certificate:
        typeof parsed.host_certificate === "string" ? parsed.host_certificate : undefined,
      remote_cert_json:
        typeof parsed.remote_cert_json === "string" ? parsed.remote_cert_json : undefined,
      host_label: typeof parsed.host_label === "string" ? parsed.host_label : undefined,
    };
  } catch {
    // Opaque non-JSON pairing payload (e.g., sealed blob in relay e2e test); fall back to GET /v1/identity.
    return {};
  }
}

/**
 * Executes the end-to-end mobile relay enrolment protocol against the existing relay HTTP endpoints
 * verified in `src-tauri/tests/remote_relay_e2e.rs:L787-L875`:
 *
 * 1. Re-derives the 6-digit safety code locally via Rust (`WaylodeCrypto.derivePairingSafetyCode`)
 *    and fails closed unless it matches `confirmedSafetyCode` and the QR is unexpired.
 * 2. Publishes the mobile X25519 public key via `PUT /v1/devices/me/enc-key`.
 * 3. Submits the pairing enrolment request via `POST /v1/enrolments`.
 * 4. Polls `GET /v1/enrolments/self` until desktop approval returns the signed `DeviceCertificate` v2
 *    and host certificate bundle (falling back to `GET /v1/identity` when the host certificate /
 *    Account IdentityKey are not embedded in the enrolment payload).
 *
 * Every HTTP request passes `assertSecureRelayUrl` and carries Ed25519 auth headers from
 * `WaylodeCrypto.signRelayRequest`.
 */
export async function enrolMobileDevice(
  options: EnrolMobileDeviceOptions,
): Promise<EnrolmentBundle> {
  const crypto = (options.crypto ?? WaylodeCrypto) as EnrolmentCryptoFacade;
  const now = options.now ?? (() => Date.now());
  const sleep = options.sleep ?? defaultSleep;
  const pollIntervalMs = Math.max(50, options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS);
  const { qr, deviceKeys, confirmedSafetyCode, signal, onProgress } = options;

  checkAborted(signal);

  const startMs = now();
  if (qr.expires_at_ms <= startMs) {
    throw new Error("Pairing QR code has expired. Generate a fresh code on Desktop.");
  }

  // Re-derive safety code locally from (host_x25519_pub_b64, mobile_x25519_pub_b64) — never trust QR JSON.
  const derivedSafetyCode = await crypto.derivePairingSafetyCode(
    qr.host_x25519_pub_b64,
    deviceKeys.x25519_pub_b64,
  );
  assertPairingSafetyCodeMatch(derivedSafetyCode, confirmedSafetyCode);

  const httpBase = toHttpBaseUrl(qr.relay_url);
  assertSecureRelayUrl(qr.relay_url);

  const fetchFn =
    options.fetchImpl ??
    ((globalThis as unknown as { fetch?: RelayFetchImpl }).fetch as RelayFetchImpl | undefined);
  if (!fetchFn) {
    throw new Error("Fetch API unavailable in current runtime.");
  }

  async function signedRequest<TResponse>(
    method: "GET" | "POST" | "PUT",
    path: string,
    body?: unknown,
  ): Promise<TResponse> {
    checkAborted(signal);
    const normalizedPath = path.startsWith("/") ? path : `/${path}`;
    const targetUrl = `${httpBase}${normalizedPath}`;
    assertSecureRelayUrl(targetUrl);

    const bodyStr = body !== undefined ? JSON.stringify(body) : "";
    const bodyB64 = bodyStr ? utf8ToBase64(bodyStr) : "";
    const signedHeaders = await crypto.signRelayRequest(method, normalizedPath, now(), bodyB64);
    assertNoRawKeyMaterial(signedHeaders, "signRelayRequest");

    const resp = await fetchFn!(targetUrl, {
      method,
      headers: {
        "Content-Type": "application/json",
        ...signedHeaders,
      },
      body: bodyStr || undefined,
    });

    if (!resp.ok) {
      let code: string | null = null;
      let serverMsg: string | null = null;
      try {
        const parsed = (await resp.json()) as { error?: string; message?: string } | null;
        if (parsed && typeof parsed.error === "string") code = parsed.error;
        if (parsed && typeof parsed.message === "string") serverMsg = parsed.message;
      } catch {
        // Non-JSON error response
      }
      throw new RelayHttpError(
        serverMsg || `Relay ${method} ${normalizedPath} failed (${resp.status})`,
        resp.status,
        code,
      );
    }
    return (await resp.json()) as TResponse;
  }

  // Step 1: Publish mobile X25519 public key
  onProgress?.("publishing_key");
  await signedRequest<unknown>("PUT", "/v1/devices/me/enc-key", {
    x25519_public_key: deviceKeys.x25519_pub_b64,
  });

  // Step 2: Submit enrolment request
  onProgress?.("submitting_enrolment");
  await signedRequest<unknown>("POST", "/v1/enrolments", {
    x25519_public_key: deviceKeys.x25519_pub_b64,
    ed25519_public_key: deviceKeys.ed25519_pub_b64,
    approval_pub_p256_b64: deviceKeys.approval_pub_p256_b64,
    pairing_token: qr.pairing_token,
    host_id: qr.host_id,
    safety_code: derivedSafetyCode,
  });

  // Step 3: Poll GET /v1/enrolments/self with bounded timeout capped at PAIRING_QR_MAX_TTL_MS
  onProgress?.("awaiting_approval");
  const boundedTimeoutMs = Math.min(
    options.maxTimeoutMs ?? PAIRING_QR_MAX_TTL_MS,
    PAIRING_QR_MAX_TTL_MS,
  );
  const deadlineMs = Math.min(qr.expires_at_ms, startMs + boundedTimeoutMs);

  let approvedResp: SelfEnrolmentResponse | null = null;
  while (true) {
    checkAborted(signal);
    if (now() >= deadlineMs) {
      throw new EnrolmentTimeoutError();
    }

    const pollResp = await signedRequest<SelfEnrolmentResponse>("GET", "/v1/enrolments/self");
    const status = pollResp.status?.toLowerCase();

    if (status === "approved") {
      approvedResp = pollResp;
      break;
    }
    if (status === "rejected" || status === "denied") {
      throw new EnrolmentRejectedError(
        pollResp.reason || "Pairing enrolment was rejected on the Desktop host.",
      );
    }
    if (status === "expired") {
      throw new EnrolmentTimeoutError(
        "Pairing enrolment expired on the relay. Generate a fresh QR code on Desktop.",
      );
    }

    const remainingMs = deadlineMs - now();
    if (remainingMs <= 0) {
      throw new EnrolmentTimeoutError();
    }
    await sleep(Math.min(pollIntervalMs, remainingMs), signal);
  }

  // Step 4: Decode and validate DeviceCertificate v2 and host certificate bundle
  if (!approvedResp.certificate) {
    throw new Error("Fail-closed: Approved enrolment response is missing signed DeviceCertificate v2.");
  }
  const { rawJson: deviceCertJson } = decodeJsonBase64(
    approvedResp.certificate,
    "enrolment device certificate",
  );

  const payloadMeta = tryDecodeBundlePayload(approvedResp.payload);
  let accountIdentityPubB64 =
    approvedResp.identity_public_key ?? payloadMeta.identity_public_key ?? "";
  let remoteCertJson = payloadMeta.remote_cert_json ?? "";
  if (!remoteCertJson) {
    const encodedHostCert = approvedResp.host_certificate ?? payloadMeta.host_certificate;
    if (encodedHostCert) {
      remoteCertJson = decodeJsonBase64(encodedHostCert, "host certificate").rawJson;
    }
  }
  const hostLabel = approvedResp.host_label ?? payloadMeta.host_label;

  // Fallback to GET /v1/identity if identity_public_key or host certificate wasn't in the enrolment payload.
  if (!accountIdentityPubB64 || !remoteCertJson) {
    const identityResp = await signedRequest<RelayIdentityResponse>("GET", "/v1/identity");
    if (!accountIdentityPubB64 && typeof identityResp.identity_public_key === "string") {
      accountIdentityPubB64 = identityResp.identity_public_key;
    }
    if (!remoteCertJson && typeof identityResp.certificate === "string") {
      remoteCertJson = decodeJsonBase64(identityResp.certificate, "relay host certificate").rawJson;
    }
  }

  if (!CANONICAL_32_BYTE_B64_RE.test(accountIdentityPubB64)) {
    throw new Error(
      "Fail-closed: Missing or invalid 32-byte Account IdentityKey Ed25519 public key in enrolment bundle.",
    );
  }
  if (!remoteCertJson) {
    throw new Error("Fail-closed: Missing host DeviceCertificate v2 in enrolment bundle.");
  }

  let parsedHostCert: Record<string, unknown>;
  try {
    parsedHostCert = JSON.parse(remoteCertJson) as Record<string, unknown>;
  } catch {
    throw new Error("Fail-closed: Host DeviceCertificate v2 is not valid JSON.");
  }
  if (typeof parsedHostCert.device_id === "string" && parsedHostCert.device_id !== qr.host_id) {
    throw new Error(
      `Fail-closed: Host certificate device_id "${parsedHostCert.device_id}" does not match scanned QR host_id "${qr.host_id}".`,
    );
  }
  if (
    typeof parsedHostCert.x25519_pub_b64 === "string" &&
    parsedHostCert.x25519_pub_b64 !== qr.host_x25519_pub_b64
  ) {
    throw new Error(
      "Fail-closed: Host certificate X25519 public key does not match scanned QR host_x25519_pub_b64.",
    );
  }

  const pinParams: PinPairedHostParams = {
    host_id: qr.host_id,
    host_label: hostLabel ?? (typeof parsedHostCert.name === "string" ? parsedHostCert.name : undefined),
    relay_url: qr.relay_url,
    remote_cert_json: remoteCertJson,
    device_cert_json: deviceCertJson,
    account_identity_pub_ed25519_b64: accountIdentityPubB64,
    paired_at_ms: now(),
  };

  return {
    hostId: qr.host_id,
    hostLabel: pinParams.host_label,
    relayUrl: qr.relay_url,
    accountIdentityPubEd25519B64: accountIdentityPubB64,
    remoteCertJson,
    deviceCertJson,
    derivedSafetyCode,
    pinParams,
  };
}
