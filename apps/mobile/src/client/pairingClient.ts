import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
  type DevicePublicKeys,
} from "@waylode/crypto";
import {
  derivePairingSafetyCode,
  type PairingQrPayload,
} from "../protocol/types";
import {
  assertSecureRelayUrl,
  RelayHttpError,
  toHttpBaseUrl,
  utf8ToBase64,
  type PairedRelayHost,
  type RelayFetchImpl,
} from "./noiseRelayTransport";
import type { PairedHostStore } from "../state/pairedHostStore";

export const PAIRING_REDEEM_PATH = "/v1/pairing/redeem";

export interface PairingRedeemResponse {
  readonly device_cert_json: string;
  readonly host_cert_json?: string;
  readonly host_label?: string;
}

export type PairingCryptoFacade = Pick<
  typeof WaylodeCrypto,
  "signRelayRequest" | "setPinnedAccountIdentityPub" | "clearPinnedAccountIdentityPub"
>;

export interface RedeemPairingBundleOptions {
  readonly bundle: PairingQrPayload;
  readonly confirmedSafetyCode: string;
  readonly deviceKeys: DevicePublicKeys;
  readonly deviceName?: string;
  readonly fetchImpl?: RelayFetchImpl;
  readonly crypto?: Pick<typeof WaylodeCrypto, "signRelayRequest">;
  readonly now?: () => number;
}

function assertValidMobileDeviceCert(
  deviceCertJson: string,
  deviceKeys: DevicePublicKeys,
  nowMs: number,
): void {
  let parsed: unknown;
  try {
    parsed = JSON.parse(deviceCertJson);
  } catch {
    throw new Error("Invalid pairing response: device_cert_json is not valid JSON.");
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Invalid pairing response: device_cert_json must be a JSON object.");
  }
  assertNoRawKeyMaterial(parsed, "pairing.device_cert_json");
  const cert = parsed as Record<string, unknown>;
  if (cert.version !== 2) {
    throw new Error("Invalid pairing response: device_cert_json must be DeviceCertificate v2.");
  }
  if (cert.device_id !== deviceKeys.device_id) {
    throw new Error(
      "Invalid pairing response: device_cert_json device_id does not match this device.",
    );
  }
  if (cert.kind !== "mobile") {
    throw new Error('Invalid pairing response: device_cert_json kind must be "mobile".');
  }
  if (cert.x25519_pub_b64 !== deviceKeys.x25519_pub_b64) {
    throw new Error(
      "Invalid pairing response: device_cert_json x25519_pub_b64 does not match this device.",
    );
  }
  if (typeof cert.identity_sig_b64 !== "string" || cert.identity_sig_b64.length === 0) {
    throw new Error("Invalid pairing response: device_cert_json is missing identity_sig_b64.");
  }
  const nowSec = Math.floor(nowMs / 1000);
  if (typeof cert.expires_at !== "number" || cert.expires_at <= nowSec) {
    throw new Error("Invalid pairing response: returned DeviceCertificate v2 is expired.");
  }
}

/**
 * Redeems a single-use `pairing_token` against the relay in a single signed HTTP round-trip
 * to register this mobile device's public keys and receive its signed `DeviceCertificate` v2.
 *
 * Security invariants:
 * - Enforces `assertSecureRelayUrl` before sending any network request.
 * - Signs the HTTP request with `WaylodeCrypto.signRelayRequest`.
 * - Verifies bundle expiration and locally derived 6-digit safety code before redeeming.
 * - Sends ONLY public keys (never private key material).
 */
export async function redeemPairingBundle(
  options: RedeemPairingBundleOptions,
): Promise<PairedRelayHost> {
  const now = options.now ?? (() => Date.now());
  const nowMs = now();
  const { bundle, confirmedSafetyCode, deviceKeys } = options;

  if (bundle.v !== 2) {
    throw new Error("Fail-closed: Only version 2 signed pairing bundles are supported.");
  }
  if (bundle.expires_at_ms <= nowMs) {
    throw new Error("Pairing bundle has expired; generate a fresh QR code on Desktop.");
  }

  const derivedSafetyCode = derivePairingSafetyCode(
    bundle.host_x25519_pub_b64,
    bundle.account_identity_pub_ed25519_b64,
  );
  if (confirmedSafetyCode !== derivedSafetyCode || bundle.safety_code !== derivedSafetyCode) {
    throw new Error("Safety code mismatch; aborting pairing.");
  }

  assertNoRawKeyMaterial(deviceKeys, "redeemPairingBundle.deviceKeys");

  const httpBase = toHttpBaseUrl(bundle.relay_url);
  const targetUrl = `${httpBase}${PAIRING_REDEEM_PATH}`;
  assertSecureRelayUrl(targetUrl);

  const requestBody = {
    pairing_token: bundle.pairing_token,
    host_id: bundle.host_id,
    device_id: deviceKeys.device_id,
    device_name: options.deviceName ?? "Waylode Mobile",
    kind: "mobile" as const,
    ed25519_pub_b64: deviceKeys.ed25519_pub_b64,
    x25519_pub_b64: deviceKeys.x25519_pub_b64,
    approval_pub_p256_b64: deviceKeys.approval_pub_p256_b64,
    hardware_backed: deviceKeys.hardware_backed,
  };
  const bodyStr = JSON.stringify(requestBody);
  const bodyB64 = utf8ToBase64(bodyStr);

  const crypto = options.crypto ?? WaylodeCrypto;
  const authHeaders = await crypto.signRelayRequest("POST", PAIRING_REDEEM_PATH, nowMs, bodyB64);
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
      const errBody = (await resp.json()) as { error?: string; message?: string } | null;
      if (errBody && typeof errBody.error === "string") code = errBody.error;
      if (errBody && typeof errBody.message === "string") serverMsg = errBody.message;
    } catch {
      // Non-JSON error response
    }
    throw new RelayHttpError(
      serverMsg || `Pairing redemption failed (${resp.status})`,
      resp.status,
      code,
    );
  }

  const data = (await resp.json()) as Partial<PairingRedeemResponse> | null;
  assertNoRawKeyMaterial(data, "redeemPairingBundle.response");
  if (!data || typeof data.device_cert_json !== "string" || data.device_cert_json.length === 0) {
    throw new Error("Invalid pairing response: missing device_cert_json.");
  }
  assertValidMobileDeviceCert(data.device_cert_json, deviceKeys, nowMs);

  const hostLabel =
    typeof data.host_label === "string" && data.host_label.trim().length > 0
      ? data.host_label.trim()
      : bundle.host_label ?? bundle.host_id;

  return {
    hostId: bundle.host_id,
    hostLabel,
    relayUrl: bundle.relay_url,
    remoteCertJson: bundle.host_cert_json,
    deviceCertJson: data.device_cert_json,
  };
}

export interface ExecutePairingOptions {
  readonly bundle: PairingQrPayload;
  readonly confirmedSafetyCode: string;
  readonly deviceKeys: DevicePublicKeys;
  readonly store: PairedHostStore;
  readonly crypto?: PairingCryptoFacade;
  readonly fetchImpl?: RelayFetchImpl;
  readonly now?: () => number;
  readonly deviceName?: string;
}

/**
 * Full single-round-trip pairing workflow:
 * 1. Redeems `pairing_token` via signed HTTP POST to obtain mobile `DeviceCertificate` v2.
 * 2. Pins `account_identity_pub_ed25519_b64` natively (fails closed if already pinned).
 * 3. Persists `PairedRelayHost` to `expo-secure-store` (rolls back native pin on failure).
 */
export async function executePairingWithBundle(
  options: ExecutePairingOptions,
): Promise<PairedRelayHost> {
  const crypto = options.crypto ?? WaylodeCrypto;
  const pairedHost = await redeemPairingBundle({
    bundle: options.bundle,
    confirmedSafetyCode: options.confirmedSafetyCode,
    deviceKeys: options.deviceKeys,
    deviceName: options.deviceName,
    fetchImpl: options.fetchImpl,
    crypto,
    now: options.now,
  });

  await crypto.setPinnedAccountIdentityPub(options.bundle.account_identity_pub_ed25519_b64);
  try {
    await options.store.savePairedHost(pairedHost);
  } catch (err) {
    await crypto.clearPinnedAccountIdentityPub().catch(() => {});
    throw err;
  }

  return pairedHost;
}

/**
 * Unpairs the active host: disconnects the client, deletes the `expo-secure-store`
 * record, and clears the natively pinned account identity key.
 */
export async function executeUnpairHost(options: {
  readonly disconnect: () => void;
  readonly store: PairedHostStore;
  readonly crypto?: Pick<typeof WaylodeCrypto, "clearPinnedAccountIdentityPub">;
}): Promise<void> {
  const crypto = options.crypto ?? WaylodeCrypto;
  options.disconnect();
  await options.store.clearPairedHost();
  await crypto.clearPinnedAccountIdentityPub();
}
