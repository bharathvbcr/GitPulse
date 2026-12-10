import { assertNoRawKeyMaterial, type DevicePublicKeys } from "@waylode/crypto";
import {
  assertSecureRelayUrl,
  base64ToUtf8,
  RelayHttpError,
  type PairedRelayHost,
} from "./noiseRelayTransport";
import { derivePairingSafetyCode, type PairingQrPayload } from "../protocol/types";
import type { ControlPlaneTransport } from "./ControlPlaneClient";

export type EnrollmentStep =
  | "idle"
  | "registering"
  | "awaiting_approval"
  | "connecting"
  | "connected"
  | "error";

export interface PairingStatus {
  readonly step: EnrollmentStep;
  readonly hostId?: string;
  readonly hostLabel?: string;
  readonly relayUrl?: string;
  readonly safetyCode?: string;
  readonly error?: string;
}

export interface EnrolmentSelfResponse {
  readonly status: "pending" | "approved" | "expired" | "rejected" | string;
  readonly certificate?: string;
  readonly host_certificate?: string;
  readonly payload?: string;
  readonly reason?: string;
}

interface RegisterDeviceResponse {
  readonly device_id?: string;
}

interface IdentityResponse {
  readonly certificate?: string;
}

export interface EnrollMobileDeviceOptions {
  readonly payload: PairingQrPayload;
  readonly deviceKeys: DevicePublicKeys;
  readonly fetchJson: NonNullable<ControlPlaneTransport["fetchJson"]>;
  readonly deviceName?: string;
  readonly pollIntervalMs?: number;
  readonly signal?: AbortSignal;
  readonly now?: () => number;
  readonly sleep?: (ms: number, signal?: AbortSignal) => Promise<void>;
  readonly onStep?: (step: EnrollmentStep) => void;
}

const DEFAULT_POLL_INTERVAL_MS = 1500;

function defaultSleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new Error("Pairing cancelled."));
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(new Error("Pairing cancelled."));
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new Error("Pairing cancelled.");
  }
}

function decodeBase64JsonString(b64: string, fieldName: string): string {
  let decoded: string;
  try {
    decoded = base64ToUtf8(b64.trim());
  } catch (err) {
    throw new Error(
      `Invalid ${fieldName} base64 from relay: ${err instanceof Error ? err.message : String(err)}`,
    );
  }
  try {
    const parsed = JSON.parse(decoded) as unknown;
    assertNoRawKeyMaterial(parsed, fieldName);
  } catch (err) {
    if (err instanceof Error && err.message.includes("Opus M2")) {
      throw err;
    }
    throw new Error(`Invalid ${fieldName} JSON from relay.`);
  }
  return decoded;
}

function tryExtractHostCertFromPayload(payloadB64: string | undefined): string | null {
  if (!payloadB64 || !payloadB64.trim()) return null;
  try {
    const decoded = base64ToUtf8(payloadB64.trim());
    const parsed = JSON.parse(decoded) as Record<string, unknown> | null;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return null;
    }
    assertNoRawKeyMaterial(parsed, "enrolment.payload");
    // Direct DeviceCertificate JSON
    if (typeof parsed.device_id === "string" && typeof parsed.x25519_pub_b64 === "string") {
      return decoded;
    }
    // Wrapped envelope: { host_certificate_json | remote_cert_json | host_certificate }
    if (typeof parsed.remote_cert_json === "string" && parsed.remote_cert_json.trim()) {
      return parsed.remote_cert_json;
    }
    if (typeof parsed.host_certificate_json === "string" && parsed.host_certificate_json.trim()) {
      return parsed.host_certificate_json;
    }
    if (typeof parsed.host_certificate === "string" && parsed.host_certificate.trim()) {
      return decodeBase64JsonString(parsed.host_certificate, "host_certificate");
    }
  } catch (err) {
    if (err instanceof Error && err.message.includes("Opus M2")) {
      throw err;
    }
    // Opaque non-JSON payload blob; caller will fall back to GET /v1/identity.
  }
  return null;
}

/**
 * Executes the end-to-end mobile relay enrollment workflow over `relayTransport.fetchJson`:
 * 1. Verifies `payload.safety_code` matches the locally key-derived code from `host_x25519_pub_b64`.
 * 2. Registers device identity via `POST /v1/devices` (tolerating 409 already-registered).
 * 3. Publishes X25519 Noise static key via `PUT /v1/devices/me/enc-key`.
 * 4. Submits pairing enrollment request via `POST /v1/enrolments`.
 * 5. Polls `GET /v1/enrolments/self` until desktop approves, rejects, or the QR expires.
 * 6. Returns a validated public-only `PairedRelayHost` ready for OS-backed secure storage.
 */
export async function enrollMobileDevice(
  options: EnrollMobileDeviceOptions,
): Promise<PairedRelayHost> {
  const {
    payload,
    deviceKeys,
    fetchJson,
    deviceName = `Waylode Mobile (${deviceKeys.device_id})`,
    pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
    signal,
    now = () => Date.now(),
    sleep = defaultSleep,
    onStep,
  } = options;

  assertSecureRelayUrl(payload.relay_url);
  assertNoRawKeyMaterial(deviceKeys, "deviceKeys");

  const derivedCode = derivePairingSafetyCode(payload.host_id, payload.host_x25519_pub_b64);
  if (payload.safety_code !== derivedCode) {
    throw new Error(
      `Safety code mismatch: expected ${derivedCode} derived from host X25519 key, got ${payload.safety_code}.`,
    );
  }
  if (now() >= payload.expires_at_ms) {
    throw new Error("Pairing QR payload has expired. Generate a fresh code on Desktop.");
  }

  throwIfAborted(signal);
  onStep?.("registering");

  const pairingHeaders: Record<string, string> = {
    "X-GitPulse-Pairing-Token": payload.pairing_token,
  };

  // 1. Register mobile device identity on the relay (idempotent on 409 Conflict).
  try {
    await fetchJson<RegisterDeviceResponse>(
      "POST",
      "/v1/devices",
      {
        name: deviceName,
        kind: "mobile",
        ed25519_public_key: deviceKeys.ed25519_pub_b64,
      },
      pairingHeaders,
    );
  } catch (err) {
    if (!(err instanceof RelayHttpError && err.status === 409)) {
      throw err;
    }
  }

  throwIfAborted(signal);

  // 2. Publish mobile X25519 static encryption key.
  await fetchJson<Record<string, unknown>>(
    "PUT",
    "/v1/devices/me/enc-key",
    {
      x25519_public_key: deviceKeys.x25519_pub_b64,
    },
    pairingHeaders,
  );

  throwIfAborted(signal);

  // 3. Submit enrollment request for desktop approval.
  await fetchJson<Record<string, unknown>>(
    "POST",
    "/v1/enrolments",
    {
      x25519_public_key: deviceKeys.x25519_pub_b64,
      approval_pub_p256: deviceKeys.approval_pub_p256_b64,
      host_id: payload.host_id,
      pairing_token: payload.pairing_token,
    },
    pairingHeaders,
  );

  throwIfAborted(signal);
  onStep?.("awaiting_approval");

  // 4. Poll GET /v1/enrolments/self until desktop approves or QR expires.
  let approved: EnrolmentSelfResponse | null = null;
  while (true) {
    throwIfAborted(signal);
    if (now() >= payload.expires_at_ms) {
      throw new Error("Pairing enrollment timed out waiting for desktop approval.");
    }

    const poll = await fetchJson<EnrolmentSelfResponse>("GET", "/v1/enrolments/self");
    if (poll.status === "approved") {
      approved = poll;
      break;
    }
    if (poll.status === "expired") {
      throw new Error("Pairing enrollment expired on the relay. Generate a fresh QR on Desktop.");
    }
    if (poll.status === "rejected" || poll.status === "denied") {
      throw new Error(poll.reason || "Desktop host rejected the pairing enrollment request.");
    }

    const remainingMs = payload.expires_at_ms - now();
    if (remainingMs <= 0) {
      throw new Error("Pairing enrollment timed out waiting for desktop approval.");
    }
    await sleep(Math.min(pollIntervalMs, remainingMs), signal);
  }

  if (!approved.certificate || !approved.certificate.trim()) {
    throw new Error("Relay approved enrollment without returning a signed DeviceCertificate v2.");
  }

  const deviceCertJson = decodeBase64JsonString(approved.certificate, "enrolment.certificate");

  // Resolve desktop host DeviceCertificate v2 from enrolment response or GET /v1/identity.
  let remoteCertJson: string | null = null;
  if (approved.host_certificate && approved.host_certificate.trim()) {
    remoteCertJson = decodeBase64JsonString(
      approved.host_certificate,
      "enrolment.host_certificate",
    );
  }
  if (!remoteCertJson) {
    remoteCertJson = tryExtractHostCertFromPayload(approved.payload);
  }
  if (!remoteCertJson) {
    const identity = await fetchJson<IdentityResponse>("GET", "/v1/identity");
    if (identity.certificate && identity.certificate.trim()) {
      remoteCertJson = decodeBase64JsonString(identity.certificate, "identity.certificate");
    }
  }
  if (!remoteCertJson) {
    throw new Error(
      "Enrollment approved, but desktop host DeviceCertificate v2 was not available from relay.",
    );
  }

  const pairedHost: PairedRelayHost = {
    hostId: payload.host_id,
    hostLabel: payload.host_label ?? payload.host_id,
    relayUrl: payload.relay_url,
    remoteCertJson,
    deviceCertJson,
  };
  assertNoRawKeyMaterial(pairedHost, "PairedRelayHost");
  return pairedHost;
}
