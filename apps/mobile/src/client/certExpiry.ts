import type { PairedRelayHost } from "./noiseRelayTransport";

/** Non-retryable tunnel close reason emitted when a device or host certificate has expired. */
export const CERT_EXPIRED_CLOSE_REASON = "cert_expired";

/** WebSocket Policy Violation close code paired with `CERT_EXPIRED_CLOSE_REASON`. */
export const CERT_EXPIRED_CLOSE_CODE = 1008;

/** Seconds per calendar day. */
export const SECONDS_PER_DAY = 24 * 60 * 60;

/** Show a pre-expiry warning banner when fewer than 7 days remain before certificate expiry. */
export const CERT_EXPIRY_WARNING_WINDOW_SECS = 7 * SECONDS_PER_DAY;

export type CertExpiryTarget = "device" | "host";

export type CertExpiryCheckResult =
  | {
      readonly status: "expired";
      readonly target: CertExpiryTarget;
      readonly expiresAt: number;
      readonly remainingSec: number;
      readonly daysRemaining: 0;
    }
  | {
      readonly status: "expiring_soon";
      readonly target: CertExpiryTarget;
      readonly expiresAt: number;
      readonly remainingSec: number;
      readonly daysRemaining: number;
    }
  | {
      readonly status: "valid";
      readonly target: CertExpiryTarget;
      readonly expiresAt: number;
      readonly remainingSec: number;
      readonly daysRemaining: number;
    }
  | {
      readonly status: "unknown";
      readonly target: null;
      readonly expiresAt: null;
      readonly remainingSec: null;
      readonly daysRemaining: null;
    };

export interface CertExpiryWarning {
  readonly target: CertExpiryTarget;
  readonly expiresAt: number;
  readonly daysRemaining: number;
  readonly title: string;
  readonly message: string;
}

export interface DeviceCertExpiryBadge {
  readonly label: string;
  readonly tone: "danger" | "warning" | "neutral";
  readonly expired: boolean;
  readonly expiringSoon: boolean;
  readonly daysRemaining: number;
}

/**
 * Safely extracts `expires_at` (Unix seconds) from a JSON-serialized `DeviceCertificateV2`.
 * Returns `null` when the payload is absent, malformed, or omits a finite numeric `expires_at`.
 */
export function parseCertExpiresAt(certJson?: string | null): number | null {
  if (!certJson || typeof certJson !== "string") {
    return null;
  }
  try {
    const parsed = JSON.parse(certJson) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return null;
    }
    const expiresAt = (parsed as { expires_at?: unknown }).expires_at;
    if (typeof expiresAt !== "number" || !Number.isFinite(expiresAt)) {
      return null;
    }
    return expiresAt;
  } catch {
    return null;
  }
}

/**
 * Evaluates certificate expiry for the active paired host (`deviceCertJson` and `remoteCertJson`).
 *
 * Uses the same fail-closed boundary as `waylode-protocol::crypto::verify_device_certificate`
 * (`nowSec >= expires_at`). When unexpired, rounds partial remaining days upward via `Math.ceil`
 * so values inside the final 24 hours display as 1 day remaining rather than 0.
 */
export function checkPairedHostCertExpiry(
  host: Pick<PairedRelayHost, "remoteCertJson" | "deviceCertJson"> | null | undefined,
  nowMs: number = Date.now(),
): CertExpiryCheckResult {
  if (!host) {
    return {
      status: "unknown",
      target: null,
      expiresAt: null,
      remainingSec: null,
      daysRemaining: null,
    };
  }

  const nowSec = Math.floor(nowMs / 1000);
  const candidates: Array<{ target: CertExpiryTarget; expiresAt: number }> = [];

  const deviceExpiresAt = parseCertExpiresAt(host.deviceCertJson);
  if (deviceExpiresAt !== null) {
    candidates.push({ target: "device", expiresAt: deviceExpiresAt });
  }

  const hostExpiresAt = parseCertExpiresAt(host.remoteCertJson);
  if (hostExpiresAt !== null) {
    candidates.push({ target: "host", expiresAt: hostExpiresAt });
  }

  if (candidates.length === 0) {
    return {
      status: "unknown",
      target: null,
      expiresAt: null,
      remainingSec: null,
      daysRemaining: null,
    };
  }

  // Pick the earliest-expiring certificate (tie-breaks toward "device" because it is first).
  candidates.sort((a, b) => a.expiresAt - b.expiresAt);
  const earliest = candidates[0]!;
  const remainingSec = earliest.expiresAt - nowSec;

  if (remainingSec <= 0) {
    return {
      status: "expired",
      target: earliest.target,
      expiresAt: earliest.expiresAt,
      remainingSec,
      daysRemaining: 0,
    };
  }

  const daysRemaining = Math.ceil(remainingSec / SECONDS_PER_DAY);
  if (remainingSec < CERT_EXPIRY_WARNING_WINDOW_SECS) {
    return {
      status: "expiring_soon",
      target: earliest.target,
      expiresAt: earliest.expiresAt,
      remainingSec,
      daysRemaining,
    };
  }

  return {
    status: "valid",
    target: earliest.target,
    expiresAt: earliest.expiresAt,
    remainingSec,
    daysRemaining,
  };
}

/**
 * Classifies native crypto errors caused by an expired `DeviceCertificate`.
 *
 * Matches `waylode-protocol::ProtocolError::Expired("device certificate")` (Display:
 * `"expired: device certificate"`, Debug: `Expired("device certificate")`) while avoiding
 * false positives on revocation-list, approval-decision, or steering-confirm expiry errors.
 */
export function isCertificateExpiredError(err: unknown): boolean {
  const message =
    err instanceof Error
      ? err.message
      : typeof err === "string"
        ? err
        : err && typeof err === "object" && "message" in err && typeof err.message === "string"
          ? err.message
          : String(err ?? "");

  if (!message) {
    return false;
  }

  if (/revocation\s*list|approval\s*decision|steering\s*confirm/i.test(message)) {
    return false;
  }

  return (
    /expired:\s*device\s*certificate/i.test(message) ||
    /ProtocolError::Expired/i.test(message) ||
    /\bcert_expired\b/i.test(message) ||
    /(?:device|host)?\s*cert(?:ificate)?[^\n]*expired|expired[^\n]*(?:device|host)?\s*cert(?:ificate)?/i.test(
      message,
    )
  );
}

/**
 * Builds the 7-day pre-expiry warning model for the Unified Inbox banner.
 * Returns `null` when the certificate is healthy (>= 7 days remaining), already expired,
 * or has no parseable `expires_at`.
 */
export function buildCertExpiryWarning(
  host: Pick<PairedRelayHost, "remoteCertJson" | "deviceCertJson"> | null | undefined,
  nowMs: number = Date.now(),
): CertExpiryWarning | null {
  const check = checkPairedHostCertExpiry(host, nowMs);
  if (check.status !== "expiring_soon") {
    return null;
  }
  const dayUnit = check.daysRemaining === 1 ? "day" : "days";
  const subject = check.target === "host" ? "paired host" : "device";
  return {
    target: check.target,
    expiresAt: check.expiresAt,
    daysRemaining: check.daysRemaining,
    title: `Certificate Expiring in ${check.daysRemaining} ${dayUnit}`,
    message: `Your ${subject} certificate expires in ${check.daysRemaining} ${dayUnit}. Re-pair with your desktop soon to avoid losing remote control.`,
  };
}

/**
 * Derives a compact certificate expiry status badge for a device row on the Pair & Devices screen.
 */
export function deriveDeviceCertExpiryBadge(
  expiresAtSec: number,
  nowMs: number = Date.now(),
): DeviceCertExpiryBadge {
  const nowSec = Math.floor(nowMs / 1000);
  const remainingSec = expiresAtSec - nowSec;

  if (!Number.isFinite(expiresAtSec) || remainingSec <= 0) {
    return {
      label: "Expired",
      tone: "danger",
      expired: true,
      expiringSoon: false,
      daysRemaining: 0,
    };
  }

  const daysRemaining = Math.ceil(remainingSec / SECONDS_PER_DAY);
  if (remainingSec < CERT_EXPIRY_WARNING_WINDOW_SECS) {
    return {
      label: `Expires in ${daysRemaining}d`,
      tone: "warning",
      expired: false,
      expiringSoon: true,
      daysRemaining,
    };
  }

  return {
    label: `Expires in ${daysRemaining}d`,
    tone: "neutral",
    expired: false,
    expiringSoon: false,
    daysRemaining,
  };
}
