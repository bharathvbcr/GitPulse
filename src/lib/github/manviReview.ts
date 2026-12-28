// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { AddReviewCommentInput, ReviewCommentSide } from "../diff/reviewComments";

export type LappiMode = "off" | "shadow" | "enforce" | "local-only";

export interface PRReviewBudgetEnvelope {
  max_spend_nano_usd: number;
  envelope_token?: string;
  ledger_path?: string;
  run_id?: string;
}

export interface PRReviewEgressConsent {
  approved: boolean;
  provider?: "aws_bedrock" | "anthropic_api" | "loopback";
}

export interface PRReviewParams {
  checkout_path: string;
  base_sha: string;
  head_sha: string;
  budget_envelope: PRReviewBudgetEnvelope;
  egress_consent?: PRReviewEgressConsent;
  lappi_mode?: LappiMode;
  pull_number?: number;
  repository?: string;
  title?: string;
  description?: string;
}

export interface PRReviewComment {
  path: string;
  line: number;
  side?: string;
  body: string;
  severity: string;
  persona: string;
  category?: string;
  confidence?: string;
  quote?: string;
  source?: string;
}

export interface PRReviewDegraded {
  code: string;
  detail?: string;
  reviewer_id?: string;
}

export interface PRReviewFileOmitted {
  path: string;
  reason: string;
}

export interface PRReviewVerdict {
  recommendation: string;
  decided_by: string[];
}

export interface PRReviewBudget {
  ceiling_nano_usd: number;
  settled_nano_usd: number;
  retained_nano_usd?: number;
  review_nano_usd?: number;
  input_tokens: number;
  output_tokens: number;
  settled_calls: number;
  inference_tier: string;
  duration_ms?: number;
  unpriced?: boolean;
}

export interface PRReviewAttestation {
  schema: string;
  key_id: string;
  signature: string;
  record_signature: string;
  subject_hash: string;
  base_sha: string;
  head_sha: string;
  merge_base_sha: string;
  incremental_from_sha: string;
  acceptance_criterion_id: string;
  criterion_sha256: string;
  pr_gate_outcome: string;
  pr_gate_sha256: string;
  redaction?: string;
  review_kind?: string;
  repository?: string;
  pull_number?: number;
  verdict: PRReviewVerdict;
  degraded: PRReviewDegraded[];
  files_omitted: PRReviewFileOmitted[];
  files_skipped: string[];
  unanchored_findings: string[];
  findings_over_cap: number;
  reviewers_at_cap: number;
}

export interface PRReviewResult {
  ok: boolean;
  summary: string;
  reviewed_head_sha: string;
  budget: PRReviewBudget;
  comments: PRReviewComment[];
  unanchored_findings: string[];
  degraded: PRReviewDegraded[];
  files_omitted: PRReviewFileOmitted[];
  files_reviewed: string[];
  files_skipped: string[];
  redaction?: string;
  attestation?: PRReviewAttestation;
  verdict?: PRReviewVerdict;
  duration_ms?: number;
  findings_over_cap?: number;
  reviewers_at_cap?: number;
  review_kind?: string;
}

export const DEFAULT_MANVI_BUDGET_USD = 0.5;
export const NANO_USD_PER_USD = 1_000_000_000;

export function usdToNanoUsd(usd: number): number {
  if (!Number.isFinite(usd) || usd <= 0) return 0;
  return Math.round(usd * NANO_USD_PER_USD);
}

export function formatNanoUsd(nanoUsd: number): string {
  const usd = nanoUsd / NANO_USD_PER_USD;
  if (usd < 0.01 && usd > 0) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

export function manviFindingKey(finding: PRReviewComment): string {
  return `${finding.path}:${finding.line}:${finding.side ?? "RIGHT"}:${finding.persona}:${finding.severity}:${finding.body}`;
}

export function manviSeverityTone(severity: string): "danger" | "warn" | "accent" | "neutral" {
  const normalized = severity.trim().toLowerCase();
  if (normalized === "critical" || normalized === "high" || normalized === "error") return "danger";
  if (normalized === "medium" || normalized === "warn" || normalized === "warning") return "warn";
  if (normalized === "low" || normalized === "info") return "accent";
  return "neutral";
}

export function manviVerdictTone(recommendation: string | undefined): "ok" | "warn" | "danger" | "neutral" {
  if (recommendation === "no_concerns_found") return "ok";
  if (recommendation === "changes_required") return "danger";
  if (recommendation === "needs_review") return "warn";
  return "neutral";
}

export function manviSideToReviewSide(side?: string): ReviewCommentSide {
  return side?.toUpperCase() === "LEFT" ? "old" : "new";
}

export function findingToDraftComment(
  finding: PRReviewComment,
): Omit<AddReviewCommentInput, "scopeKey"> {
  const header = `[Manvi · ${finding.persona} · ${finding.severity}]`;
  return {
    filePath: finding.path,
    startLine: Math.max(1, finding.line),
    endLine: Math.max(1, finding.line),
    side: manviSideToReviewSide(finding.side),
    snippet: finding.quote ?? "",
    note: `${header} ${finding.body}`,
  };
}

export async function runManviPrReview(
  repoPath: string,
  params: PRReviewParams,
): Promise<PRReviewResult> {
  return invoke<PRReviewResult>("cmd_manvi_pr_review", { repoPath, params });
}
