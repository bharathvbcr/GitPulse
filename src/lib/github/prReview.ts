/**
 * Automated pull request review client (`work.review.pr` via `cmd_github_pr_review`),
 * explicit third-party egress consent gate, and `PRReviewAttestation` verification.
 *
 * Waylode never sends PR diffs or code context to a third-party model without
 * redaction and explicit per-action user consent, and never marks a review
 * verdict as trusted until its signed attestation and redaction metadata verify.
 */
import { shortHash } from "../format";
import { invoke } from "../ipc/invoke";
import { askConfirm } from "../stores/modalStore";
import type { PullRequestDetail } from "./types";

export const PR_REVIEW_ATTESTATION_SCHEMA = "manvi.pr_review_attestation/v1";
export const EPHEMERAL_REVIEW_KEY_ID = "manvi-pr-review-ephemeral";

/** Mirrors `PrReviewFileOmission` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewFileOmission {
  path: string;
  reason: string;
}

/** Mirrors `PrReviewVerdict` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewVerdict {
  recommendation: string;
  decided_by: string[];
}

/** Mirrors `PrReviewProviderInfo` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewProviderInfo {
  name: string;
  endpoint_class: string;
}

/** Mirrors `PrReviewFinding` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewFinding {
  id: string;
  severity: string;
  persona: string;
  path: string;
  line: number | null;
  title: string;
  detail: string;
  evidence: string;
  unanchored: boolean;
}

/** Mirrors `PrReviewAttestation` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewAttestation {
  schema: string;
  record_signature: string;
  repository?: string;
  pull_number?: number;
  base_sha: string;
  merge_base_sha: string;
  head_sha: string;
  pr_gate_sha256: string;
  pr_gate_outcome: string;
  verdict: PrReviewVerdict;
  files_omitted: PrReviewFileOmission[];
  unanchored_findings: string[];
  findings_over_cap: number;
  reviewers_at_cap: number;
  incremental_from_sha: string;
  files_skipped: string[];
  key_id: string;
  signature: string;
}

/** Mirrors `PrReviewAttestationVerification` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewAttestationVerification {
  verified: boolean;
  reason: string;
  redaction_mode: string;
  is_ephemeral_key: boolean;
}

/** Mirrors `PrReviewResponse` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewResponse {
  ok: boolean;
  summary: string;
  reviewed_head_sha: string;
  redaction: string;
  provider: PrReviewProviderInfo | null;
  verdict: PrReviewVerdict | null;
  findings: PrReviewFinding[];
  unanchored_findings: string[];
  files_reviewed: string[];
  files_omitted: PrReviewFileOmission[];
  files_skipped: string[];
  findings_over_cap: number;
  reviewers_at_cap: number;
  review_record_signature: string;
  signing_public_key: string;
  pr_gate_outcome: string;
  pr_gate_sha256: string;
  attestation: PrReviewAttestation | null;
  verification: PrReviewAttestationVerification;
  elapsed_ms: number;
}

export interface PrReviewConsentOptions {
  providerLabel?: string;
  redactionMode?: "dcredact" | "builtin";
  maxSpendNanoUsd?: number;
}

export interface PrReviewConsentPrompt {
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel: string;
  destructive: boolean;
}

/**
 * Fail-closed UI tone mapping for CI check and rollup statuses.
 * Only an explicit `"success"` renders as green (`"ok"`). Skipped, neutral,
 * unknown, and empty states never render as passing.
 */
export function ciStatusTone(status: string): "ok" | "danger" | "warn" | "neutral" {
  switch (status.trim().toLowerCase()) {
    case "success":
      return "ok";
    case "failure":
      return "danger";
    case "pending":
      return "warn";
    default:
      return "neutral";
  }
}

/**
 * Builds the explicit third-party egress consent dialog shown before invoking
 * `work.review.pr`. Names the remote provider, redaction mode, and head commit.
 */
export function describePrReviewConsent(
  pr: Pick<PullRequestDetail, "number" | "title" | "head_oid" | "head_ref" | "base_ref">,
  slug: string,
  options: PrReviewConsentOptions = {},
): PrReviewConsentPrompt {
  const provider = options.providerLabel ?? "Configured Manvi provider (AWS Bedrock / Anthropic API / loopback)";
  const redaction = options.redactionMode ?? "dcredact (fallback: builtin)";
  return {
    title: "Confirm AI PR Review Egress",
    message: [
      `Send redacted diff and code context for #${pr.number} (${slug}) to a remote AI reviewer?`,
      `Pull request: ${pr.title}`,
      `Head commit: ${shortHash(pr.head_oid)} (${pr.head_ref} → ${pr.base_ref})`,
      `Remote provider: ${provider}`,
      `Redaction mode: ${redaction}`,
      "Secret paths and credentials are withheld or scrubbed before egress. Waylode will NOT auto-merge this pull request or auto-submit a GitHub review.",
    ].join("\n\n"),
    confirmLabel: "Consent & Run AI Review",
    cancelLabel: "Cancel",
    destructive: false,
  };
}

/**
 * Prompts the user for explicit third-party egress consent and invokes
 * `cmd_github_pr_review` (`work.review.pr`) only if the user confirms.
 * Returns `null` when the user cancels.
 */
export async function confirmAndRunPrReview(
  repoPath: string,
  pr: PullRequestDetail,
  slug: string,
  options: PrReviewConsentOptions = {},
): Promise<PrReviewResponse | null> {
  const prompt = describePrReviewConsent(pr, slug, options);
  const confirmed = await askConfirm(prompt);
  if (!confirmed) return null;

  return invoke<PrReviewResponse>("cmd_github_pr_review", {
    repoPath,
    number: pr.number,
    baseRef: pr.base_ref,
    headOid: pr.head_oid,
    repository: slug,
    title: pr.title,
    description: pr.body,
    consentGranted: true,
    maxSpendNanoUsd: options.maxSpendNanoUsd ?? null,
  });
}

function decodeBase64(b64: string): Uint8Array | null {
  try {
    const bin = atob(b64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) {
      out[i] = bin.charCodeAt(i);
    }
    return out;
  } catch {
    return null;
  }
}

/**
 * Canonical signing payload matching `Manvi/manvi/serve/pr_review_attest.go`
 * (`attestationSigningBytes`): struct fields in declaration order with
 * `signature` set to `""`.
 */
export function buildAttestationSigningBytes(a: PrReviewAttestation): Uint8Array {
  const payload: Record<string, unknown> = {
    schema: a.schema,
    record_signature: a.record_signature,
  };
  if (a.repository) payload.repository = a.repository;
  if (a.pull_number) payload.pull_number = a.pull_number;
  payload.base_sha = a.base_sha;
  payload.merge_base_sha = a.merge_base_sha;
  payload.head_sha = a.head_sha;
  payload.pr_gate_sha256 = a.pr_gate_sha256;
  payload.pr_gate_outcome = a.pr_gate_outcome;
  payload.verdict = {
    recommendation: a.verdict.recommendation,
    decided_by: a.verdict.decided_by,
  };
  payload.files_omitted = a.files_omitted.map((o) => ({ path: o.path, reason: o.reason }));
  payload.unanchored_findings = a.unanchored_findings;
  payload.findings_over_cap = a.findings_over_cap;
  payload.reviewers_at_cap = a.reviewers_at_cap;
  payload.incremental_from_sha = a.incremental_from_sha;
  payload.files_skipped = a.files_skipped;
  payload.key_id = a.key_id;
  payload.signature = "";
  return new TextEncoder().encode(JSON.stringify(payload));
}

function stringArraysEqual(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

/**
 * Verifies `PRReviewAttestation` and `redaction` metadata before the UI marks
 * a review verdict as trusted. Fails closed on any missing field, mismatch,
 * backend verification failure, or invalid Ed25519 signature.
 */
export async function verifyPrReviewResult(
  result: PrReviewResponse,
): Promise<PrReviewAttestationVerification> {
  const redaction = result.redaction?.trim() ?? "";
  const isEphemeral = result.attestation?.key_id === EPHEMERAL_REVIEW_KEY_ID;
  const fail = (reason: string): PrReviewAttestationVerification => ({
    verified: false,
    reason,
    redaction_mode: redaction,
    is_ephemeral_key: isEphemeral,
  });

  if (redaction !== "dcredact" && redaction !== "builtin") {
    return fail("Missing or unrecognized egress redaction metadata.");
  }

  if (result.verification && !result.verification.verified) {
    return fail(result.verification.reason || "Backend attestation verification failed.");
  }

  const att = result.attestation;
  if (!att) {
    return fail("Missing PRReviewAttestation; review verdict is unverified.");
  }

  if (att.schema !== PR_REVIEW_ATTESTATION_SCHEMA) {
    return fail(`Unsupported attestation schema "${att.schema}".`);
  }

  if (!att.key_id || !att.signature) {
    return fail("Attestation is missing a key ID or signature.");
  }

  if (!att.record_signature || att.record_signature !== result.review_record_signature) {
    return fail("Attestation record signature does not match the review record signature.");
  }

  if (result.reviewed_head_sha && att.head_sha !== result.reviewed_head_sha) {
    return fail("Attestation head commit does not match the reviewed head commit.");
  }

  if (result.verdict) {
    if (
      att.verdict.recommendation !== result.verdict.recommendation ||
      !stringArraysEqual(att.verdict.decided_by, result.verdict.decided_by)
    ) {
      return fail("Attestation verdict does not match the returned review verdict.");
    }
  }

  if (result.pr_gate_sha256 && att.pr_gate_sha256 !== result.pr_gate_sha256) {
    return fail("Attestation gate digest does not match the returned PR gate digest.");
  }

  if (result.pr_gate_outcome && att.pr_gate_outcome !== result.pr_gate_outcome) {
    return fail("Attestation gate outcome does not match the returned PR gate outcome.");
  }

  if (!result.signing_public_key) {
    return fail("Missing signing public key to verify attestation signature.");
  }

  const pubBytes = decodeBase64(result.signing_public_key);
  const sigBytes = decodeBase64(att.signature);
  if (!pubBytes || pubBytes.length !== 32 || !sigBytes || sigBytes.length !== 64) {
    return fail("Attestation key or signature is not valid base64 Ed25519 material.");
  }

  try {
    const subtle = globalThis.crypto?.subtle;
    if (!subtle) {
      return fail("WebCrypto subtle API is unavailable to verify Ed25519 attestation.");
    }
    const key = await subtle.importKey(
      "raw",
      pubBytes as BufferSource,
      { name: "Ed25519" },
      false,
      ["verify"],
    );
    const msg = buildAttestationSigningBytes(att);
    const ok = await subtle.verify("Ed25519", key, sigBytes as BufferSource, msg as BufferSource);
    if (!ok) {
      return fail("PRReviewAttestation Ed25519 signature does not verify.");
    }
  } catch (err) {
    return fail(
      `PRReviewAttestation cryptographic verification failed: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  return {
    verified: true,
    reason: isEphemeral
      ? "Signature verified (ephemeral Manvi key); redaction confirmed."
      : "Signature verified; redaction confirmed.",
    redaction_mode: redaction,
    is_ephemeral_key: isEphemeral,
  };
}
