/**
 * Two-tier PR gate & opt-in Manvi agentic pre-review client and wire types.
 *
 * Mirrors:
 * - `src-tauri/src/github/pr_gate.rs` (`PrGateLocalReport`, `cmd_pr_gate_local`)
 * - `src-tauri/src/workbench/pre_review.rs` (`PreReviewReport`, `cmd_pre_review_scan`)
 * - `src-tauri/src/github/manvi_pr_review.rs` (`ManviPrReviewReport`, `cmd_manvi_pr_review`)
 */

import { invoke } from "../ipc/invoke";
import type { AddReviewCommentInput } from "../diff/reviewComments";

export const PRE_REVIEW_SEVERITIES = ["info", "warning", "error", "critical"] as const;
export type PreReviewSeverity = (typeof PRE_REVIEW_SEVERITIES)[number];

export const PRE_REVIEW_CATEGORIES = [
  "correctness",
  "security",
  "tests",
  "scope",
  "performance",
  "style",
] as const;
export type PreReviewCategory = (typeof PRE_REVIEW_CATEGORIES)[number];

export const PRE_REVIEW_RECOMMENDATIONS = ["approve", "request_changes", "deny"] as const;
export type PreReviewRecommendation = (typeof PRE_REVIEW_RECOMMENDATIONS)[number];

export interface PreReviewFinding {
  file: string;
  line: number;
  severity: PreReviewSeverity;
  category: PreReviewCategory;
  message: string;
  suggestion?: string;
  redacted: boolean;
}

export interface PreReviewReport {
  mode: string;
  read_only: boolean;
  branch: string;
  base_oid: string;
  head_oid: string;
  findings: PreReviewFinding[];
  counts: Record<string, number>;
  recommendation: PreReviewRecommendation;
  truncated: boolean;
  redactions_applied: number;
  degraded: boolean;
  degraded_reason?: string;
}

export interface PrGateSummaryCounts {
  changed_files: number;
  blocking_findings: number;
  advisory_findings: number;
  hard_safety: number;
  stub_allowed: number;
  degraded: number;
  notices: number;
  sensitive_paths: number;
  dependency_paths: number;
  affected_tests: number;
}

export interface PrGateCoverageSummary {
  measured: boolean;
  status: string;
}

export interface PrGateDegradedItem {
  code: string;
  path: string;
  message: string;
}

export interface PrGateNoticeItem {
  code: string;
  path: string;
  message: string;
}

export interface PrGateBlastQualification {
  available: boolean;
  complete: boolean;
  head_sha: string;
  error: boolean;
  error_code: string;
  changed_files_count: number;
  seeds_count: number;
  impacted_count: number;
  affected_tests: string[];
  unattributed_count: number;
  degraded: PrGateDegradedItem[];
  notices: PrGateNoticeItem[];
}

export interface PrGateFindingItem {
  id: string;
  gap_type: string;
  severity: string;
  blocking: boolean;
  hard_safety: boolean;
  path: string;
  line: number;
  message: string;
  evidence_redacted: string;
}

export interface PrGateStubAllowedItem {
  path: string;
  line: number;
}

export interface PrGateLocalReport {
  schema: string;
  outcome: string;
  exit_code: number;
  should_post: boolean;
  status_context: string;
  status_state: string;
  status_description: string;
  mode: string;
  base_sha: string;
  head_sha: string;
  merge_base_sha: string;
  error_code: string;
  summary: PrGateSummaryCounts;
  gates_run: string[];
  coverage: PrGateCoverageSummary;
  blast: PrGateBlastQualification;
  findings: PrGateFindingItem[];
  stub_allowed: PrGateStubAllowedItem[];
  degraded: PrGateDegradedItem[];
  notices: PrGateNoticeItem[];
  sensitive_paths: string[];
  dependency_paths: string[];
  binary_available: boolean;
}

export interface ManviPrInlineComment {
  path: string;
  line: number;
  side: string;
  severity: string;
  persona: string;
  body: string;
}

export interface ManviPrFileOmission {
  path: string;
  reason: string;
}

export interface ManviPrVerdict {
  recommendation: string;
  decided_by: string[];
}

export interface ManviPrBudgetSummary {
  ceiling_nano_usd: number;
  settled_nano_usd: number;
  review_nano_usd?: number;
  retained_nano_usd: number;
  settled_calls: number;
  input_tokens: number;
  output_tokens: number;
  inference_tier: string;
}

export interface ManviPrReviewFindingRecord {
  id: string;
  severity: string;
  summary: string;
  location: string;
  resolution: string;
}

export interface ManviPrReviewReport {
  ok: boolean;
  attestation_verified: boolean;
  attestation_error?: string;
  attestation_key_id: string;
  ephemeral_key: boolean;
  degraded: boolean;
  degraded_reason?: string;
  summary: string;
  reviewed_head_sha: string;
  incremental_from_sha?: string;
  files_reviewed: string[];
  files_omitted: ManviPrFileOmission[];
  files_skipped: string[];
  unanchored_findings: string[];
  findings_over_cap: number;
  reviewers_at_cap: number;
  redaction: string;
  verdict: ManviPrVerdict;
  budget: ManviPrBudgetSummary;
  comments: ManviPrInlineComment[];
  findings: ManviPrReviewFindingRecord[];
  pr_gate?: PrGateLocalReport;
  pre_review_report: PreReviewReport;
}

export function runPrGateLocal(
  repoPath: string,
  baseSha: string,
  headSha: string,
): Promise<PrGateLocalReport> {
  return invoke<PrGateLocalReport>("cmd_pr_gate_local", {
    repoPath,
    baseSha,
    headSha,
  });
}

export function runPreReviewScan(args: {
  branch: string;
  baseOid: string;
  headOid: string;
  diffText: string;
  repoPath?: string | null;
}): Promise<PreReviewReport> {
  return invoke<PreReviewReport>("cmd_pre_review_scan", {
    branch: args.branch,
    baseOid: args.baseOid,
    headOid: args.headOid,
    diffText: args.diffText,
    repoPath: args.repoPath ?? null,
  });
}

export function runManviPrReview(args: {
  repoPath: string;
  baseSha: string;
  headSha: string;
  maxSpendNanoUsd: number;
  branch?: string | null;
  repository?: string | null;
  pullNumber?: number | null;
  title?: string | null;
  description?: string | null;
  lastReviewedSha?: string | null;
}): Promise<ManviPrReviewReport> {
  return invoke<ManviPrReviewReport>("cmd_manvi_pr_review", {
    repoPath: args.repoPath,
    baseSha: args.baseSha,
    headSha: args.headSha,
    maxSpendNanoUsd: args.maxSpendNanoUsd,
    branch: args.branch ?? null,
    repository: args.repository ?? null,
    pullNumber: args.pullNumber ?? null,
    title: args.title ?? null,
    description: args.description ?? null,
    lastReviewedSha: args.lastReviewedSha ?? null,
  });
}

export function isPrGateDegraded(report: PrGateLocalReport): boolean {
  return (
    !report.binary_available ||
    report.exit_code === 2 ||
    report.outcome === "error" ||
    report.degraded.length > 0 ||
    report.blast.degraded.length > 0
  );
}

/** Fail-closed: degraded or non-zero reports never read as passed. */
export function isPrGatePassed(report: PrGateLocalReport): boolean {
  return (
    report.binary_available &&
    report.exit_code === 0 &&
    report.outcome === "success" &&
    !isPrGateDegraded(report)
  );
}

export function usdToNanoUsd(usd: number): number {
  if (!Number.isFinite(usd) || usd <= 0) return 0;
  return Math.round(usd * 1_000_000_000);
}

export function formatNanoUsd(nanoUsd: number): string {
  const usd = nanoUsd / 1_000_000_000;
  if (usd === 0) return "$0.00";
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

export function isBlockingPrGateFinding(finding: PrGateFindingItem): boolean {
  return (
    finding.blocking ||
    finding.hard_safety ||
    finding.severity.toLowerCase() === "critical" ||
    finding.severity.toLowerCase() === "error"
  );
}

export function isBlockingPreReviewFinding(finding: PreReviewFinding): boolean {
  return finding.severity === "critical" || finding.severity === "error";
}

export function isBlockingManviComment(comment: ManviPrInlineComment): boolean {
  const sev = comment.severity.toLowerCase();
  return sev === "blocker" || sev === "critical" || sev === "major";
}

export function prGateFindingToCommentInput(
  finding: PrGateFindingItem,
): Omit<AddReviewCommentInput, "scopeKey"> {
  const tag = finding.hard_safety
    ? "hard-safety"
    : finding.blocking
      ? "blocking"
      : finding.severity || "finding";
  return {
    filePath: finding.path || "(pull request)",
    startLine: Math.max(1, finding.line || 1),
    endLine: Math.max(1, finding.line || 1),
    side: "new",
    snippet: finding.evidence_redacted || "",
    note: `[PR Gate · ${tag}${finding.gap_type ? ` · ${finding.gap_type}` : ""}] ${finding.message}`,
  };
}

export function preReviewFindingToCommentInput(
  finding: PreReviewFinding,
): Omit<AddReviewCommentInput, "scopeKey"> {
  const suggestion = finding.suggestion ? ` Suggestion: ${finding.suggestion}` : "";
  return {
    filePath: finding.file || "(pull request)",
    startLine: Math.max(1, finding.line || 1),
    endLine: Math.max(1, finding.line || 1),
    side: "new",
    snippet: "",
    note: `[Pre-Review · ${finding.severity} · ${finding.category}] ${finding.message}${suggestion}`,
  };
}

export function manviCommentToCommentInput(
  comment: ManviPrInlineComment,
): Omit<AddReviewCommentInput, "scopeKey"> {
  return {
    filePath: comment.path || "(pull request)",
    startLine: Math.max(1, comment.line || 1),
    endLine: Math.max(1, comment.line || 1),
    side: comment.side.toUpperCase() === "LEFT" ? "old" : "new",
    snippet: "",
    note: comment.body,
  };
}

/** Converts a Tier 1 `PrGateLocalReport` into a `PreReviewReport` for `change_review` attachment. */
export function prGateToPreReviewReport(
  branch: string,
  gate: PrGateLocalReport,
): PreReviewReport {
  const findings: PreReviewFinding[] = gate.findings.map((item) => {
    const gap = item.gap_type.toLowerCase();
    const category: PreReviewCategory =
      item.hard_safety || gap.includes("secret") || gap.includes("security") || gap.includes("cred")
        ? "security"
        : gap.includes("test") || gap.includes("coverage")
          ? "tests"
          : gap.includes("perf")
            ? "performance"
            : gap.includes("style") || gap.includes("lint")
              ? "style"
              : "correctness";
    const severity: PreReviewSeverity =
      item.hard_safety || item.severity.toLowerCase() === "critical"
        ? "critical"
        : item.blocking || item.severity.toLowerCase() === "error"
          ? "error"
          : item.severity.toLowerCase() === "info"
            ? "info"
            : "warning";
    return {
      file: item.path || "(pull request)",
      line: Math.max(1, item.line || 1),
      severity,
      category,
      message: item.message,
      redacted: Boolean(item.evidence_redacted),
    };
  });

  const counts: Record<string, number> = { info: 0, warning: 0, error: 0, critical: 0 };
  let hasDeny = false;
  let hasError = false;
  for (const f of findings) {
    counts[f.severity] = (counts[f.severity] ?? 0) + 1;
    if (f.severity === "critical" || (f.severity === "error" && f.category === "security")) {
      hasDeny = true;
    }
    if (f.severity === "error") hasError = true;
  }
  const degraded = isPrGateDegraded(gate);
  const degradedReason = degraded
    ? gate.degraded.map((d) => `${d.code}: ${d.message}`).join("; ") ||
      gate.status_description ||
      `devcouncil pr-gate exited with code ${gate.exit_code} (degraded).`
    : undefined;
  const recommendation: PreReviewRecommendation = hasDeny
    ? "deny"
    : hasError || degraded
      ? "request_changes"
      : "approve";

  return {
    mode: "inspect",
    read_only: true,
    branch,
    base_oid: gate.base_sha,
    head_oid: gate.head_sha,
    findings,
    counts,
    recommendation,
    truncated: false,
    redactions_applied: findings.filter((f) => f.redacted).length,
    degraded,
    ...(degradedReason ? { degraded_reason: degradedReason } : {}),
  };
}
