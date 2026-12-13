import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

/** Wire-safe summary of a parsed & trust-checked deep link from Rust `desktop::deep_link`. */
export interface DeepLinkRouteSummary {
  kind: string;
  scheme: string;
  legacy_scheme: boolean;
  repo_path: string | null;
  file: string | null;
  line: number | null;
  column: number | null;
  task_id: string | null;
  session_id: string | null;
  pr_owner: string | null;
  pr_repo: string | null;
  pr_number: number | null;
  invite_code: string | null;
  admin_fp: string | null;
  referral_code: string | null;
  trusted: boolean;
  trust_required: boolean;
  trust_reason: string | null;
}

/** Exact 5-field canonical JSON proof signed by the installation's Ed25519 key. */
export interface ReferralProofPayload {
  app_version: string;
  code: string;
  install_pubkey: string;
  nonce: string;
  timestamp: string;
}

export interface ClaimedReferralRecord {
  code: string;
  claimed_at: string;
  install_pubkey: string;
}

export interface ReferralStatus {
  claimed: ClaimedReferralRecord[];
  dismissed_codes: string[];
  dismissed_permanently: boolean;
  install_pubkey: string | null;
  app_version: string;
  endpoint: string;
}

export interface ReferralClaimResult {
  accepted: boolean;
  already_claimed: boolean;
  record: ClaimedReferralRecord;
  proof: ReferralProofPayload;
  signature: string;
}

const REFERRAL_CODE_RE = /^[A-Za-z0-9_-]{4,64}$/;

export function validateReferralCodeInput(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return "Enter a referral code.";
  if (trimmed.length < 4) return "Referral code must be at least 4 characters.";
  if (trimmed.length > 64) return "Referral code exceeds 64 characters.";
  if (!REFERRAL_CODE_RE.test(trimmed)) {
    return "Referral code may only contain ASCII letters, digits, '-' or '_'.";
  }
  return null;
}

export function formatPubkeyPreview(pubkey: string | null): string {
  if (!pubkey) return "ed25519:<generated on confirm>";
  const raw = pubkey.startsWith("ed25519:") ? pubkey.slice("ed25519:".length) : pubkey;
  if (raw.length <= 12) return `ed25519:${raw}`;
  return `ed25519:${raw.slice(0, 6)}...${raw.slice(-6)}`;
}

export function buildReferralPayloadPreview(
  code: string,
  status: ReferralStatus | null,
  timestampIso = new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
): string {
  const preview = {
    code: code.trim(),
    install_pubkey: formatPubkeyPreview(status?.install_pubkey ?? null),
    app_version: status?.app_version ?? "0.2.0-beta.2",
    nonce: "<128-bit random nonce>",
    timestamp: timestampIso,
  };
  return JSON.stringify(preview, null, 2);
}

export async function takePendingDeepLink(): Promise<DeepLinkRouteSummary | null> {
  if (!isTauri()) return null;
  try {
    return await invoke<DeepLinkRouteSummary | null>("cmd_take_pending_deep_link");
  } catch {
    return null;
  }
}

export async function getReferralStatus(): Promise<ReferralStatus> {
  return invoke<ReferralStatus>("cmd_referral_status");
}

export async function submitReferralClaim(code: string): Promise<ReferralClaimResult> {
  return invoke<ReferralClaimResult>("cmd_referral_claim_submit", { code });
}

export async function dismissReferralClaim(
  code: string | null = null,
  permanent = false,
): Promise<ReferralStatus> {
  return invoke<ReferralStatus>("cmd_referral_claim_dismiss", { code, permanent });
}
