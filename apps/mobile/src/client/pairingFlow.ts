import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
  type DevicePublicKeys,
} from "@waylode/crypto";
import { parsePairingQrPayload, type PairingQrPayload } from "../protocol/types";
import { assertSecureRelayUrl, type PairedRelayHost } from "./noiseRelayTransport";

export interface VerifiedPendingPairing {
  readonly qr: PairingQrPayload;
  readonly derivedSafetyCode: string;
}

/**
 * Parses a desktop pairing QR payload and derives the 6-digit safety code
 * locally via Rust `waylode-protocol` (`WaylodeCrypto.derivePairingSafetyCode`)
 * from `(host_x25519_pub_b64, deviceKeys.x25519_pub_b64, pairing_token)`.
 *
 * Never trusts any `safety_code` field supplied inside the untrusted QR JSON.
 */
export async function preparePairingFromQr(
  rawQr: string,
  deviceKeys: DevicePublicKeys,
  nowMs: number = Date.now(),
): Promise<VerifiedPendingPairing> {
  const parsed = parsePairingQrPayload(rawQr, nowMs);
  const derivedSafetyCode = await WaylodeCrypto.derivePairingSafetyCode(
    parsed.host_x25519_pub_b64,
    deviceKeys.x25519_pub_b64,
    parsed.pairing_token,
  );
  // Strip any untrusted QR-supplied safety_code so downstream UI can only read derivedSafetyCode.
  const qr: PairingQrPayload = {
    v: parsed.v,
    host_id: parsed.host_id,
    relay_url: parsed.relay_url,
    host_x25519_pub_b64: parsed.host_x25519_pub_b64,
    pairing_token: parsed.pairing_token,
    expires_at_ms: parsed.expires_at_ms,
  };
  return { qr, derivedSafetyCode };
}

function serializeCertObject(value: unknown, fieldName: string): string {
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) {
      throw new Error(`Invalid pairing enrollment: "${fieldName}" must be non-empty.`);
    }
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;
    assertNoRawKeyMaterial(parsed, fieldName);
    if (parsed.version !== 2) {
      throw new Error(`Invalid pairing enrollment: "${fieldName}" must be DeviceCertificate v2.`);
    }
    return trimmed;
  }
  if (value && typeof value === "object" && !Array.isArray(value)) {
    const rec = value as Record<string, unknown>;
    assertNoRawKeyMaterial(rec, fieldName);
    if (rec.version !== 2) {
      throw new Error(`Invalid pairing enrollment: "${fieldName}" must be DeviceCertificate v2.`);
    }
    return JSON.stringify(rec);
  }
  throw new Error(`Invalid pairing enrollment: missing "${fieldName}".`);
}

/**
 * Validates a desktop `CompletePairingResponse` (or pre-formatted `PairedRelayHost` JSON)
 * and normalizes it into a `PairedRelayHost` ready for Keychain/Keystore persistence.
 */
export function parsePairingEnrollmentResponse(
  raw: string,
  expectedHostId: string,
  fallbackRelayUrl: string,
): PairedRelayHost {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("Invalid enrollment response: payload is not valid JSON.");
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Invalid enrollment response: expected JSON object.");
  }
  const obj = parsed as Record<string, unknown>;
  assertNoRawKeyMaterial(obj, "enrollmentResponse");

  const hostId =
    typeof obj.host_id === "string"
      ? obj.host_id
      : typeof obj.hostId === "string"
        ? obj.hostId
        : "";
  if (!hostId || hostId !== expectedHostId) {
    throw new Error(
      `Invalid enrollment response: host_id "${hostId}" does not match expected host "${expectedHostId}".`,
    );
  }

  const relayUrlRaw =
    typeof obj.relay_url === "string" && obj.relay_url.trim().length > 0
      ? obj.relay_url
      : typeof obj.relayUrl === "string" && obj.relayUrl.trim().length > 0
        ? obj.relayUrl
        : fallbackRelayUrl;
  assertSecureRelayUrl(relayUrlRaw);

  const remoteCertJson = serializeCertObject(
    obj.host_cert ?? obj.remoteCertJson,
    "host_cert",
  );
  const deviceCertJson = serializeCertObject(
    obj.device_cert ?? obj.deviceCertJson,
    "device_cert",
  );

  return {
    hostId,
    relayUrl: relayUrlRaw,
    remoteCertJson,
    deviceCertJson,
  };
}

/**
 * Completes enrollment for a safety-code-verified pairing session and persists
 * `PairedRelayHost` inside native Keychain / Keystore via `persistHost`.
 */
export async function confirmPairingEnrollment(
  pending: VerifiedPendingPairing,
  enrollmentInput: string | PairedRelayHost,
  persistHost: (host: PairedRelayHost) => Promise<void>,
  nowMs: number = Date.now(),
): Promise<PairedRelayHost> {
  if (pending.qr.expires_at_ms <= nowMs) {
    throw new Error("Pairing token has expired; generate a fresh QR code on Desktop.");
  }
  const pairedHost: PairedRelayHost =
    typeof enrollmentInput === "string"
      ? parsePairingEnrollmentResponse(
          enrollmentInput,
          pending.qr.host_id,
          pending.qr.relay_url,
        )
      : enrollmentInput;

  if (pairedHost.hostId !== pending.qr.host_id) {
    throw new Error(
      `Paired host mismatch: got "${pairedHost.hostId}", expected "${pending.qr.host_id}".`,
    );
  }
  if (pairedHost.relayUrl) {
    assertSecureRelayUrl(pairedHost.relayUrl);
  }
  assertNoRawKeyMaterial(pairedHost, "PairedRelayHost");

  await persistHost(pairedHost);
  return pairedHost;
}
