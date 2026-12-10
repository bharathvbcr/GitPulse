import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
  type DevicePublicKeys,
} from "@waylode/crypto";
import {
  PAIRING_QR_MAX_TTL_MS,
  deriveSafetyCodeFromHostKey,
  type DeviceCertificateV2,
  type PairingQrPayload,
} from "../protocol/types";
import {
  RelayHttpError,
  assertSecureRelayUrl,
  base64ToUtf8,
  toHttpBaseUrl,
  utf8ToBase64,
  type PairedRelayHost,
  type RelayFetchImpl,
} from "./noiseRelayTransport";

export const PAIRING_CLAIM_PATH = "/v1/enrolments/claim";

export type PairingClaimCryptoFacade = Pick<typeof WaylodeCrypto, "signRelayRequest">;

export interface PairingClaimRequestOptions {
  readonly qr: PairingQrPayload;
  readonly deviceKeys: DevicePublicKeys;
  readonly deviceName?: string;
  readonly fetchImpl?: RelayFetchImpl;
  readonly crypto?: PairingClaimCryptoFacade;
  readonly now?: () => number;
}

interface RawPairingClaimResponse {
  readonly host_certificate_b64?: unknown;
  readonly host_certificate?: unknown;
  readonly device_certificate_b64?: unknown;
  readonly device_certificate?: unknown;
  readonly host_label?: unknown;
}

function parseCertificateCandidate(
  b64Candidate: unknown,
  objCandidate: unknown,
  label: string,
): DeviceCertificateV2 {
  let raw: unknown = objCandidate;
  if (typeof b64Candidate === "string" && b64Candidate.trim().length > 0) {
    try {
      raw = JSON.parse(base64ToUtf8(b64Candidate.trim()));
    } catch {
      throw new Error(`Invalid pairing claim response: "${label}" is not valid base64 JSON.`);
    }
  } else if (typeof objCandidate === "string" && objCandidate.trim().length > 0) {
    try {
      raw = JSON.parse(objCandidate);
    } catch {
      throw new Error(`Invalid pairing claim response: "${label}" is not valid JSON.`);
    }
  }

  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`Invalid pairing claim response: missing "${label}".`);
  }
  assertNoRawKeyMaterial(raw, label);

  const cert = raw as Partial<DeviceCertificateV2>;
  if (cert.version !== 2) {
    throw new Error(
      `Invalid pairing claim response: "${label}" must be DeviceCertificate v2 (got ${String(cert.version)}).`,
    );
  }
  if (cert.kind !== "desktop" && cert.kind !== "mobile") {
    throw new Error(`Invalid pairing claim response: "${label}" has invalid kind.`);
  }
  const requiredStrings = [
    "device_id",
    "name",
    "ed25519_pub_b64",
    "x25519_pub_b64",
    "identity_sig_b64",
  ] as const;
  for (const field of requiredStrings) {
    if (typeof cert[field] !== "string" || cert[field]!.trim().length === 0) {
      throw new Error(`Invalid pairing claim response: "${label}" missing "${field}".`);
    }
  }
  if (
    typeof cert.created_at !== "number" ||
    typeof cert.expires_at !== "number" ||
    cert.expires_at <= cert.created_at
  ) {
    throw new Error(`Invalid pairing claim response: "${label}" has invalid validity window.`);
  }

  return cert as DeviceCertificateV2;
}

/**
 * Single-step authenticated pairing claim (`POST /v1/enrolments/claim`).
 *
 * Registers this phone's public-only keys (Opus M2) and exchanges the short-lived,
 * single-use `pairing_token` from the desktop QR for both the host and mobile
 * `DeviceCertificate` v2 pair immediately — deferring asynchronous
 * `GET /v1/enrolments/self` polling to a later phase.
 *
 * Security checks enforced before returning `PairedRelayHost`:
 * - QR expiry is re-checked against `PAIRING_QR_MAX_TTL_MS` (10 minutes).
 * - `qr.safety_code` is re-verified against `deriveSafetyCodeFromHostKey(qr.host_x25519_pub_b64)`.
 * - `assertNoRawKeyMaterial` guards both outbound `deviceKeys` and inbound certificates.
 * - Returned host `DeviceCertificate` v2 MUST bind to `qr.host_id` and `qr.host_x25519_pub_b64`.
 * - Returned mobile `DeviceCertificate` v2 MUST bind to this device's public keys.
 */
export async function claimDesktopPairing(
  options: PairingClaimRequestOptions,
): Promise<PairedRelayHost> {
  const now = options.now ?? (() => Date.now());
  const nowMs = now();
  const { qr, deviceKeys } = options;

  assertNoRawKeyMaterial(deviceKeys, "claimDesktopPairing.deviceKeys");

  if (qr.expires_at_ms <= nowMs) {
    throw new Error("Pairing QR code has expired; generate a fresh code on Desktop.");
  }
  if (qr.expires_at_ms > nowMs + PAIRING_QR_MAX_TTL_MS) {
    throw new Error("Pairing QR code exceeds maximum 10-minute lifetime.");
  }

  const expectedCode = deriveSafetyCodeFromHostKey(qr.host_x25519_pub_b64);
  if (qr.safety_code !== expectedCode) {
    throw new Error(
      "SECURITY VIOLATION: Pairing QR safety_code does not match key-derived safety code.",
    );
  }

  assertSecureRelayUrl(qr.relay_url);
  const httpBase = toHttpBaseUrl(qr.relay_url);
  const targetUrl = `${httpBase}${PAIRING_CLAIM_PATH}`;
  assertSecureRelayUrl(targetUrl);

  const crypto = options.crypto ?? WaylodeCrypto;
  if (typeof crypto.signRelayRequest !== "function") {
    throw new Error(
      "Fail-closed: Native WaylodeCrypto.signRelayRequest is unavailable. Pairing claim aborted.",
    );
  }

  const requestBody = {
    v: 1,
    host_id: qr.host_id,
    pairing_token: qr.pairing_token,
    safety_code: expectedCode,
    host_x25519_pub_b64: qr.host_x25519_pub_b64,
    device: {
      device_id: deviceKeys.device_id,
      name: options.deviceName?.trim() || "Waylode Mobile",
      kind: "mobile" as const,
      ed25519_pub_b64: deviceKeys.ed25519_pub_b64,
      x25519_pub_b64: deviceKeys.x25519_pub_b64,
      approval_pub_p256_b64: deviceKeys.approval_pub_p256_b64,
      hardware_backed: deviceKeys.hardware_backed,
    },
  };
  assertNoRawKeyMaterial(requestBody, "claimDesktopPairing.requestBody");

  const bodyStr = JSON.stringify(requestBody);
  const authHeaders = await crypto.signRelayRequest(
    "POST",
    PAIRING_CLAIM_PATH,
    nowMs,
    utf8ToBase64(bodyStr),
  );
  assertNoRawKeyMaterial(authHeaders, "signRelayRequest");

  const fetchFn =
    options.fetchImpl ??
    ((globalThis as unknown as { fetch?: RelayFetchImpl }).fetch as RelayFetchImpl | undefined);
  if (!fetchFn) {
    throw new Error("Fetch API unavailable in current runtime.");
  }

  const resp = await fetchFn(targetUrl, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...authHeaders,
    },
    body: bodyStr,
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
      serverMsg || `Pairing claim failed (${resp.status})`,
      resp.status,
      code,
    );
  }

  const payload = (await resp.json()) as RawPairingClaimResponse | null;
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    throw new Error("Invalid pairing claim response: expected JSON object.");
  }

  const hostCert = parseCertificateCandidate(
    payload.host_certificate_b64,
    payload.host_certificate,
    "host_certificate",
  );
  const deviceCert = parseCertificateCandidate(
    payload.device_certificate_b64,
    payload.device_certificate,
    "device_certificate",
  );

  if (hostCert.kind !== "desktop") {
    throw new Error('SECURITY VIOLATION: Host certificate must have kind "desktop".');
  }
  if (hostCert.device_id !== qr.host_id) {
    throw new Error(
      `SECURITY VIOLATION: Host certificate device_id "${hostCert.device_id}" does not match QR host_id "${qr.host_id}".`,
    );
  }
  if (hostCert.x25519_pub_b64 !== qr.host_x25519_pub_b64) {
    throw new Error(
      "SECURITY VIOLATION: Host certificate x25519_pub_b64 does not match the QR key whose safety code was verified.",
    );
  }

  if (deviceCert.kind !== "mobile") {
    throw new Error('SECURITY VIOLATION: Device certificate must have kind "mobile".');
  }
  if (deviceCert.device_id !== deviceKeys.device_id) {
    throw new Error(
      `SECURITY VIOLATION: Mobile certificate device_id "${deviceCert.device_id}" does not match this device.`,
    );
  }
  if (
    deviceCert.ed25519_pub_b64 !== deviceKeys.ed25519_pub_b64 ||
    deviceCert.x25519_pub_b64 !== deviceKeys.x25519_pub_b64 ||
    deviceCert.approval_pub_p256_b64 !== deviceKeys.approval_pub_p256_b64
  ) {
    throw new Error(
      "SECURITY VIOLATION: Mobile certificate public keys do not match this device's hardware keys.",
    );
  }

  const hostLabel =
    typeof payload.host_label === "string" && payload.host_label.trim().length > 0
      ? payload.host_label.trim()
      : hostCert.name || qr.host_id;

  const pairedHost: PairedRelayHost = {
    hostId: hostCert.device_id,
    hostLabel,
    relayUrl: qr.relay_url,
    remoteCertJson: JSON.stringify(hostCert),
    deviceCertJson: JSON.stringify(deviceCert),
  };
  assertNoRawKeyMaterial(pairedHost, "PairedRelayHost");
  return pairedHost;
}
