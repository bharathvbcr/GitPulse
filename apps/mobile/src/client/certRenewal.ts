import {
  DEFAULT_X25519_GRACE_WINDOW_SECS,
  type CommittedX25519KeyRotation,
  type StagedX25519KeyRotation,
} from "@waylode/crypto";
import { base64ToUtf8, type PairedRelayHost } from "./noiseRelayTransport";
import type {
  CertRenewReqEvent,
  CertRenewRespEvent,
  DeviceCertificateV2,
} from "../protocol/types";

/** Mobile clients proactively rotate X25519 keys and renew certificates when < 7 days remain. */
export const CERT_RENEW_WINDOW_SECS = 7 * 24 * 60 * 60;

export type CertRenewalStep =
  | "idle"
  | "staging_key"
  | "cosigning_host"
  | "registering_relay"
  | "reconnecting"
  | "completed"
  | "failed";

export interface CertRenewalProgress {
  readonly status: CertRenewalStep;
  readonly stepIndex: 0 | 1 | 2 | 3;
  readonly totalSteps: 3;
  readonly stepLabel: string;
  readonly daysRemaining: number | null;
  readonly error?: string;
}

export const IDLE_CERT_RENEWAL_PROGRESS: CertRenewalProgress = {
  status: "idle",
  stepIndex: 0,
  totalSteps: 3,
  stepLabel: "",
  daysRemaining: null,
};

export interface CertRenewalCryptoAdapter {
  stageX25519KeyRotation(requestId: string): Promise<StagedX25519KeyRotation>;
  commitStagedX25519KeyRotation(
    expectedNewX25519PubB64: string,
    gracePeriodSecs?: number,
  ): Promise<CommittedX25519KeyRotation>;
  discardStagedX25519KeyRotation(): Promise<void>;
}

/** Parses `expires_at` (unix seconds) from a serialized `DeviceCertificate` v2 JSON string. */
export function parseDeviceCertExpiry(certJson: string | undefined): number | null {
  if (!certJson) return null;
  try {
    const parsed = JSON.parse(certJson) as { expires_at?: unknown };
    if (typeof parsed.expires_at === "number" && Number.isFinite(parsed.expires_at)) {
      return parsed.expires_at;
    }
    return null;
  } catch {
    return null;
  }
}

/** Returns true when `deviceCertJson` is already at or past its 30-day `expires_at`. */
export function isDeviceCertExpired(
  certJson: string | undefined,
  nowSec: number = Math.floor(Date.now() / 1000),
): boolean {
  const expiresAt = parseDeviceCertExpiry(certJson);
  return expiresAt !== null && nowSec >= expiresAt;
}

/**
 * Returns true when `deviceCertJson` is still valid (`expires_at > nowSec`) and has
 * strictly fewer than 7 days (`CERT_RENEW_WINDOW_SECS`) remaining.
 */
export function shouldRenewDeviceCert(
  certJson: string | undefined,
  nowSec: number = Math.floor(Date.now() / 1000),
): boolean {
  const expiresAt = parseDeviceCertExpiry(certJson);
  if (expiresAt === null) return false;
  const remaining = expiresAt - nowSec;
  return remaining > 0 && remaining < CERT_RENEW_WINDOW_SECS;
}

export function daysUntilCertExpiry(
  certJson: string | undefined,
  nowSec: number = Math.floor(Date.now() / 1000),
): number | null {
  const expiresAt = parseDeviceCertExpiry(certJson);
  if (expiresAt === null) return null;
  const remaining = expiresAt - nowSec;
  if (remaining <= 0) return 0;
  return Math.max(1, Math.ceil(remaining / 86_400));
}

function validateRenewedCertificate(
  raw: unknown,
  expectedDeviceId: string,
  expectedNewX25519PubB64: string,
  nowSec: number,
): DeviceCertificateV2 {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("Renewed DeviceCertificate payload is not a JSON object.");
  }
  const cert = raw as Partial<DeviceCertificateV2>;
  if (cert.version !== 2) {
    throw new Error(`Unsupported renewed DeviceCertificate version: ${String(cert.version)}`);
  }
  if (cert.device_id !== expectedDeviceId) {
    throw new Error("Renewed DeviceCertificate device_id does not match this device.");
  }
  if (cert.x25519_pub_b64 !== expectedNewX25519PubB64) {
    throw new Error("Renewed DeviceCertificate x25519_pub_b64 does not match staged X25519 key.");
  }
  if (
    typeof cert.created_at !== "number" ||
    typeof cert.expires_at !== "number" ||
    cert.expires_at <= nowSec ||
    cert.expires_at <= cert.created_at
  ) {
    throw new Error("Renewed DeviceCertificate has invalid or expired timestamps.");
  }
  if (typeof cert.identity_sig_b64 !== "string" || cert.identity_sig_b64.length === 0) {
    throw new Error("Renewed DeviceCertificate is missing identity_sig_b64.");
  }
  return cert as DeviceCertificateV2;
}

export interface RotateAndRenewResult {
  readonly updatedHost: PairedRelayHost;
  readonly renewedCert: DeviceCertificateV2;
  readonly committed: CommittedX25519KeyRotation;
}

/**
 * Orchestrates fail-safe `< 7 day` X25519 key rotation + in-tunnel certificate renewal:
 * 1. Stages a new X25519 static keypair inside native Keychain/Keystore and signs a possession
 *    proof (active X25519 keypair remains untouched).
 * 2. Sends `CertRenewReq` over the encrypted Noise `IK` tunnel and validates `CertRenewResp`.
 * 3. Registers the renewed certificate with the relay via `POST /v1/devices/me/cert-renew`.
 * 4. ONLY AFTER relay acknowledgement, atomically promotes the staged X25519 keypair to active
 *    (keeping the previous key for a bounded 15-minute grace window for in-flight wake pushes),
 *    persists the new `deviceCertJson`, and triggers a clean Noise `IK` tunnel re-handshake.
 *
 * If any step before relay acknowledgement fails (e.g. network drop or desktop refusal),
 * the staged key is discarded and the active keypair, certificate, and tunnel remain intact.
 */
export async function rotateKeyAndRenewDeviceCertificate(params: {
  pairedHost: PairedRelayHost;
  deviceId: string;
  crypto: CertRenewalCryptoAdapter;
  requestCertRenew: (req: Omit<CertRenewReqEvent, "type">) => Promise<CertRenewRespEvent>;
  fetchJson: <T>(
    method: "POST",
    path: string,
    body: unknown,
  ) => Promise<T>;
  onUpdateHost?: (updated: PairedRelayHost) => Promise<void> | void;
  reconnectTunnel?: () => void;
  onProgress?: (progress: CertRenewalProgress) => void;
  gracePeriodSecs?: number;
  requestId?: string;
  nowSec?: number;
}): Promise<RotateAndRenewResult | null> {
  const nowSec = params.nowSec ?? Math.floor(Date.now() / 1000);
  if (!shouldRenewDeviceCert(params.pairedHost.deviceCertJson, nowSec)) {
    return null;
  }

  const daysRemaining = daysUntilCertExpiry(params.pairedHost.deviceCertJson, nowSec);
  const requestId = params.requestId ?? `cert-renew-${nowSec}-${Math.random().toString(36).slice(2, 10)}`;
  let staged: StagedX25519KeyRotation | null = null;

  try {
    params.onProgress?.({
      status: "staging_key",
      stepIndex: 1,
      totalSteps: 3,
      stepLabel: "Staging X25519 key in Keychain",
      daysRemaining,
    });
    staged = await params.crypto.stageX25519KeyRotation(requestId);
    if (staged.device_id !== params.deviceId) {
      throw new Error("Staged X25519 key rotation device_id mismatch.");
    }

    params.onProgress?.({
      status: "cosigning_host",
      stepIndex: 2,
      totalSteps: 3,
      stepLabel: "Co-signing with host",
      daysRemaining,
    });
    const resp = await params.requestCertRenew({
      request_id: requestId,
      device_id: params.deviceId,
      new_x25519_pub_b64: staged.new_x25519_pub_b64,
      proof_kind: staged.proof_kind,
      key_rotation_proof_b64: staged.key_rotation_proof_b64,
    });
    if (
      !resp.ok ||
      !resp.certificate_b64 ||
      typeof resp.issued_at !== "number" ||
      typeof resp.expires_at !== "number" ||
      !resp.identity_sig_b64
    ) {
      throw new Error(resp.error || "Desktop refused certificate renewal.");
    }

    const decodedJson = base64ToUtf8(resp.certificate_b64);
    const renewedCert = validateRenewedCertificate(
      JSON.parse(decodedJson),
      params.deviceId,
      staged.new_x25519_pub_b64,
      nowSec,
    );

    params.onProgress?.({
      status: "registering_relay",
      stepIndex: 3,
      totalSteps: 3,
      stepLabel: "Confirming with relay & re-handshaking",
      daysRemaining,
    });
    const relayReply = await params.fetchJson<{ renewed?: boolean }>(
      "POST",
      "/v1/devices/me/cert-renew",
      {
        certificate: resp.certificate_b64,
        issued_at: resp.issued_at,
        expires_at: resp.expires_at,
        identity_sig_b64: resp.identity_sig_b64,
      },
    );
    if (relayReply && relayReply.renewed === false) {
      throw new Error("Relay did not acknowledge certificate renewal.");
    }

    // Atomic promotion ONLY after valid CertRenewResp AND relay acknowledgement.
    const committed = await params.crypto.commitStagedX25519KeyRotation(
      staged.new_x25519_pub_b64,
      params.gracePeriodSecs ?? DEFAULT_X25519_GRACE_WINDOW_SECS,
    );
    staged = null;

    const updatedHost: PairedRelayHost = {
      ...params.pairedHost,
      deviceCertJson: JSON.stringify(renewedCert),
    };
    await params.onUpdateHost?.(updatedHost);

    params.onProgress?.({
      status: "reconnecting",
      stepIndex: 3,
      totalSteps: 3,
      stepLabel: "Re-establishing Noise IK tunnel",
      daysRemaining: 30,
    });
    params.reconnectTunnel?.();

    params.onProgress?.({
      status: "completed",
      stepIndex: 3,
      totalSteps: 3,
      stepLabel: "Rotated & renewed for 30 days",
      daysRemaining: 30,
    });

    return { updatedHost, renewedCert, committed };
  } catch (err) {
    if (staged !== null) {
      await params.crypto.discardStagedX25519KeyRotation().catch(() => {});
    }
    params.onProgress?.({
      status: "failed",
      stepIndex: 0,
      totalSteps: 3,
      stepLabel: "Rotation paused — keeping active session",
      daysRemaining,
      error: err instanceof Error ? err.message : String(err),
    });
    throw err;
  }
}
