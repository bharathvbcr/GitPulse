/**
 * Frontend IPC client for Waylode Primary's offline Ed25519 referral activation receipts.
 *
 * Strictly opt-in and air-gapped:
 * - `getReferralReceiptStatus` is read-only and never creates keys or sends network requests.
 * - `generateReferralReceipt` is invoked only on explicit user action to generate a local
 *   `wlr1.<payload>.<signature>` receipt string.
 */
import { invoke } from "../ipc/invoke";

/** External claim portal opened only when the user explicitly clicks Open claim portal. */
export const REFERRAL_CLAIM_PORTAL_URL = "https://waylode.dev/referrals/claim";

export const MIN_REFERRAL_CODE_LEN = 4;
export const MAX_REFERRAL_CODE_LEN = 64;

/** Mirrors `ReferralReceiptStatus` in `src-tauri/src/desktop/referral_receipt.rs`. */
export interface ReferralReceiptStatus {
  readonly local_activation_verified: boolean;
  readonly has_installation_key: boolean;
  readonly app_version: string;
}

/** Mirrors `ReferralReceiptPayload` in `src-tauri/src/desktop/referral_receipt.rs`. */
export interface ReferralReceiptPayload {
  readonly app_version: string;
  readonly installation_public_key: string;
  readonly nonce: string;
  readonly referral_code: string;
  readonly timestamp_utc: string;
}

/** Mirrors `GeneratedReferralReceipt` in `src-tauri/src/desktop/referral_receipt.rs`. */
export interface GeneratedReferralReceipt {
  readonly receipt: string;
  readonly payload: ReferralReceiptPayload;
  readonly canonical_payload_json: string;
}

/**
 * Client-side preflight validation matching `validate_referral_code` in Rust.
 * Returns `null` when valid, or an actionable error message when invalid.
 */
export function validateReferralCodeInput(raw: string): string | null {
  const trimmed = raw.trim();
  if (trimmed.length < MIN_REFERRAL_CODE_LEN || trimmed.length > MAX_REFERRAL_CODE_LEN) {
    return `Referral code must be between ${MIN_REFERRAL_CODE_LEN} and ${MAX_REFERRAL_CODE_LEN} characters.`;
  }
  if (!/^[A-Za-z0-9].*[A-Za-z0-9]$/.test(trimmed)) {
    return "Referral code must start and end with a letter or digit.";
  }
  if (!/^[A-Za-z0-9_-]+$/.test(trimmed)) {
    return "Referral code may contain only ASCII letters, digits, hyphens (-), and underscores (_).";
  }
  const alnumCount = (trimmed.match(/[A-Za-z0-9]/g) ?? []).length;
  if (alnumCount < MIN_REFERRAL_CODE_LEN) {
    return `Referral code must contain at least ${MIN_REFERRAL_CODE_LEN} letters or digits.`;
  }
  return null;
}

/** Formats the exact signed payload fields as indented JSON for pre-copy inspection. */
export function formatReceiptPayloadJson(payload: ReferralReceiptPayload): string {
  return JSON.stringify(
    {
      app_version: payload.app_version,
      installation_public_key: payload.installation_public_key,
      nonce: payload.nonce,
      referral_code: payload.referral_code,
      timestamp_utc: payload.timestamp_utc,
    },
    null,
    2,
  );
}

/** Reads local referral receipt readiness without generating keys or touching the network. */
export async function getReferralReceiptStatus(): Promise<ReferralReceiptStatus> {
  return invoke<ReferralReceiptStatus>("cmd_referral_receipt_status");
}

/** Generates an offline Ed25519-signed `wlr1.` activation receipt for `referralCode`. */
export async function generateReferralReceipt(
  referralCode: string,
): Promise<GeneratedReferralReceipt> {
  return invoke<GeneratedReferralReceipt>("cmd_referral_generate_receipt", {
    referralCode: referralCode.trim(),
  });
}
