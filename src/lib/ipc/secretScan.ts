import { readIpcError } from "./invoke";

export type SecretOverrideGate = "commit" | "push" | "release";

export interface SecretOverrideApproval {
  gate: SecretOverrideGate;
  object_digest: string;
  finding_fingerprints: string[];
  skip_fingerprints: string[];
  reason?: string;
}

export interface SecretScanRefusalDetail {
  gate: SecretOverrideGate;
  overrideAllowed: boolean;
  overrideRequiresReason: boolean;
  approval: SecretOverrideApproval | null;
}

function isGate(value: unknown): value is SecretOverrideGate {
  return value === "commit" || value === "push" || value === "release";
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function parseApproval(raw: unknown): SecretOverrideApproval | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (
    !isGate(obj.gate) ||
    typeof obj.object_digest !== "string" ||
    obj.object_digest.length === 0 ||
    !isStringArray(obj.finding_fingerprints) ||
    !isStringArray(obj.skip_fingerprints)
  ) {
    return null;
  }
  const approval: SecretOverrideApproval = {
    gate: obj.gate,
    object_digest: obj.object_digest,
    finding_fingerprints: obj.finding_fingerprints,
    skip_fingerprints: obj.skip_fingerprints,
  };
  if (typeof obj.reason === "string" && obj.reason.trim().length > 0) {
    approval.reason = obj.reason;
  }
  return approval;
}

/**
 * Extract the structured refusal detail (override eligibility, reason policy,
 * and finding-bound approval digest) from a `secret_scan_blocked` IPC error.
 */
export function readSecretScanRefusal(cause: unknown): SecretScanRefusalDetail | null {
  const err = readIpcError(cause);
  if (!err || err.kind !== "secret_scan_blocked") return null;
  const detail =
    err.detail && typeof err.detail === "object"
      ? (err.detail as Record<string, unknown>)
      : null;
  if (!detail) return null;
  const gate: SecretOverrideGate = isGate(detail.gate) ? detail.gate : "commit";
  const approval = parseApproval(detail.override_approval);
  const overrideAllowed = detail.override_allowed === true && approval !== null;
  const overrideRequiresReason = detail.override_requires_reason === true;
  return {
    gate,
    overrideAllowed,
    overrideRequiresReason,
    approval: overrideAllowed ? approval : null,
  };
}
