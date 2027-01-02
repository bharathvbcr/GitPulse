// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The decisions the pull-request detail makes about what it holds: how checks
 * are ordered, whether preflight stands in the way of a merge, and whether the
 * commit on screen is still the pull request's head.
 */

import type { PrBranchProtectionSummary, PrPreflightReport, PullRequestCheckRun, PullRequestDetail } from "./types";
import type { PrTone } from "./prPresentation";

export interface CheckRow {
  readonly check: PullRequestCheckRun;
  /** Stable for one detail: its name and place in gh's order. */
  readonly key: string;
}

export interface BranchProtectionCheckItem {
  readonly id: "checks" | "approvals" | "codeowners" | "threads" | "merge_state";
  readonly label: string;
  readonly detail: string;
  readonly tone: PrTone;
  readonly blocking: boolean;
}

export interface BranchProtectionChecklist {
  readonly items: readonly BranchProtectionCheckItem[];
  readonly fallbackNotice: string | null;
}

const CHECK_ORDER: Readonly<Record<string, number>> = { fail: 0, pending: 1, pass: 3 };

/**
 * Failing, running, then anything with no clear result, with the passing ones
 * apart so they can be folded. A bucket nobody named is never among them.
 */
export function arrangeChecks(checks: readonly PullRequestCheckRun[]): {
  readonly attention: readonly CheckRow[];
  readonly passing: readonly CheckRow[];
} {
  const rows = checks.map((check, index) => ({
    check,
    key: `${check.check_run_id ?? "ctx"}:${check.name}:${index}`,
  }));
  const rank = (row: CheckRow) => CHECK_ORDER[row.check.bucket] ?? 2;
  return {
    attention: rows.filter((row) => row.check.bucket !== "pass").sort((a, b) => rank(a) - rank(b)),
    passing: rows.filter((row) => row.check.bucket === "pass"),
  };
}

/** "1 failing, 2 running, 1 other, 12 passed", leaving out what there is none of. */
export function checksSummary(checks: readonly PullRequestCheckRun[]): string {
  const counts = { failing: 0, running: 0, other: 0, passed: 0 };
  for (const { bucket } of checks) {
    if (bucket === "fail") counts.failing += 1;
    else if (bucket === "pending") counts.running += 1;
    else if (bucket === "pass") counts.passed += 1;
    else counts.other += 1;
  }
  return Object.entries(counts)
    .filter(([, count]) => count > 0)
    .map(([word, count]) => `${count} ${word}`)
    .join(", ");
}

/**
 * Whether the required approvals are missing, by the rule the host's gates use:
 * where the details could not be read in full, the count may be short, and
 * GitHub's own approved decision counts.
 */
function approvalsMissing(reviewDecision: string, bp: PrBranchProtectionSummary): boolean {
  if (!bp.available && reviewDecision === "APPROVED") return false;
  return bp.approving_review_count < (bp.required_approving_review_count ?? 0);
}

/**
 * Whether branch-protection, merge state, review decision, CODEOWNERS, or
 * unresolved review threads block merging.
 */
export function branchProtectionBlocks(
  mergeState: string | null | undefined,
  reviewDecision: string | null | undefined,
  bp: PrBranchProtectionSummary | null | undefined,
): boolean {
  const ms = (mergeState ?? "").trim().toUpperCase();
  if (ms === "BLOCKED" || ms === "BEHIND" || ms === "DIRTY") return true;
  const rd = (reviewDecision ?? "").trim().toUpperCase();
  if (rd === "REVIEW_REQUIRED" || rd === "CHANGES_REQUESTED") return true;
  if (!bp) return false;
  if (approvalsMissing(rd, bp)) return true;
  if (bp.requires_code_owner_reviews === true && bp.code_owner_approval_satisfied !== true) return true;
  return bp.requires_conversation_resolution === true && bp.unresolved_thread_count > 0;
}

/**
 * Whether the loaded PR detail itself indicates merge is blocked before/without
 * preflight. The repository's gate policy can make branch protection advisory,
 * so a state the host's gate has judged and let through does not block here.
 */
export function detailBlocksMerge(
  detail: Pick<PullRequestDetail, "mergeable" | "merge_state" | "review_decision">,
  preflight: PrPreflightReport | null = null,
): boolean {
  if (detail.mergeable.trim().toUpperCase() === "CONFLICTING") return true;
  if (
    preflight?.merge_gate_passes === true &&
    preflight.merge_state === detail.merge_state &&
    preflight.review_decision === detail.review_decision
  ) {
    return false;
  }
  return branchProtectionBlocks(detail.merge_state, detail.review_decision, null);
}

/**
 * Whether preflight, run for `headOid`, says this must not be merged without an override.
 *
 * Mirrors the fail-closed backend merge gate (`evaluate_preflight_gate`), which
 * blocks any non-`"clean"` mergeability state (including `"unknown"`) and any
 * report whose `merge_gate_passes` is `false`.
 */
export function preflightBlocks(preflight: PrPreflightReport, headOid: string): boolean {
  if (preflight.head_oid !== "" && preflight.head_oid !== headOid) return true;
  // The host applies the repository's gate policy; what it lets through is advisory.
  if (preflight.merge_gate_passes === true) return false;
  if (preflight.merge_gate_passes === false) return true;
  return (
    (preflight.verdict !== "ready" && preflight.verdict !== "warn") ||
    preflight.mergeability?.state !== "clean" ||
    preflight.failing_checks.length > 0 ||
    preflight.ci_note.status === "failed" ||
    branchProtectionBlocks(preflight.merge_state, preflight.review_decision, preflight.branch_protection)
  );
}

/**
 * Whether the loaded PR detail itself has a hard blocker that GitHub
 * auto-merge cannot wait out (conflicts or requested changes). Waiting states
 * like BLOCKED, BEHIND, or REVIEW_REQUIRED do not block enabling auto-merge.
 */
export function detailBlocksAutoMerge(
  detail: Pick<PullRequestDetail, "mergeable" | "merge_state" | "review_decision">,
  preflight: PrPreflightReport | null = null,
): boolean {
  const mergeable = detail.mergeable.trim().toUpperCase();
  const mergeState = detail.merge_state.trim().toUpperCase();
  if (mergeable === "CONFLICTING" || mergeState === "DIRTY") return true;
  if (
    preflight?.auto_merge_gate_passes === true &&
    preflight.merge_state === detail.merge_state &&
    preflight.review_decision === detail.review_decision
  ) {
    return false;
  }
  return detail.review_decision.trim().toUpperCase() === "CHANGES_REQUESTED";
}

/**
 * Whether preflight, run for `headOid`, blocks enabling GitHub auto-merge
 * without an override. Trusts `auto_merge_gate_passes` for matching head, and
 * otherwise blocks only on hard blockers rather than branch-protection waiting
 * states.
 */
export function preflightBlocksAutoMerge(preflight: PrPreflightReport, headOid: string): boolean {
  if (preflight.head_oid !== "" && preflight.head_oid !== headOid) return true;
  if (preflight.auto_merge_gate_passes === true) return false;
  if (preflight.auto_merge_gate_passes === false) return true;
  const ms = (preflight.merge_state ?? "").trim().toUpperCase();
  const rd = (preflight.review_decision ?? "").trim().toUpperCase();
  return (
    (preflight.verdict !== "ready" && preflight.verdict !== "warn") ||
    preflight.mergeability.state !== "clean" ||
    preflight.failing_checks.length > 0 ||
    preflight.ci_note.status === "failed" ||
    ms === "DIRTY" ||
    rd === "CHANGES_REQUESTED"
  );
}

/**
 * Explains why an unverified/unknown local preflight blocks merge so the UI can
 * tell the reviewer why Merge is disabled and why Override preflight is offered.
 */
export function preflightUnknownMergeabilityReason(preflight: PrPreflightReport): string | null {
  if (preflight.merge_gate_passes === true) return null;
  const state = preflight.mergeability?.state;
  const unverifiedState = state !== "clean" && state !== "conflict";
  if (preflight.verdict !== "unknown" && !unverifiedState) return null;
  const detail = preflight.mergeability?.reason?.trim();
  const stateLabel = state && state !== "clean" ? state : "unknown";
  return detail
    ? `Local preflight could not verify mergeability (${stateLabel}: ${detail}). Re-run preflight or check "Override preflight" to merge.`
    : `Local preflight could not verify mergeability (${stateLabel}). Re-run preflight or check "Override preflight" to merge.`;
}

/**
 * Builds the structured branch-protection checklist displayed inside the Local
 * Preflight panel, degrading gracefully to `merge_state` and `review_decision`
 * when GraphQL ruleset details are unavailable.
 */
export function buildBranchProtectionChecklist(
  detail: Pick<PullRequestDetail, "merge_state" | "review_decision" | "ci_status" | "checks">,
  preflight: PrPreflightReport | null,
): BranchProtectionChecklist {
  const bp = preflight?.branch_protection ?? null;
  const mergeState = (preflight?.merge_state || detail.merge_state || "").trim().toUpperCase();
  const reviewDecision = (preflight?.review_decision || detail.review_decision || "").trim().toUpperCase();
  const checks = detail.checks ?? [];
  const items: BranchProtectionCheckItem[] = [];

  // 1. Required status checks
  if (bp && bp.required_checks.length > 0) {
    // GitHub counts a skipped required check as met.
    const met = (name: string) => checks.some((c) => c.name === name && (c.bucket === "pass" || c.bucket === "skipping"));
    const unmet = bp.required_checks.filter((name) => !met(name));
    items.push({
      id: "checks",
      label: "Required status checks",
      detail:
        unmet.length === 0
          ? `${bp.required_checks.length}/${bp.required_checks.length} passing`
          : `Missing/failing: ${unmet.slice(0, 3).join(", ")}${unmet.length > 3 ? ` (+${unmet.length - 3})` : ""}`,
      tone: unmet.length === 0 ? "ok" : "danger",
      blocking: unmet.length > 0,
    });
  } else {
    const ci = (preflight?.ci_status || detail.ci_status || "").trim().toLowerCase();
    items.push({
      id: "checks",
      label: "Required status checks",
      detail:
        ci === "success"
          ? "Passing"
          : ci === "failure"
            ? "Failing checks"
            : ci === "pending"
              ? "Checks pending"
              : ci === "none"
                ? "None configured"
                : "Unknown",
      tone: ci === "success" ? "ok" : ci === "failure" ? "danger" : ci === "pending" ? "warn" : "neutral",
      blocking: ci === "failure",
    });
  }

  // 2. Required approvals
  if (bp && bp.required_approving_review_count !== null && bp.required_approving_review_count > 0) {
    const met = !approvalsMissing(reviewDecision, bp) && reviewDecision !== "CHANGES_REQUESTED";
    const uncounted = met && bp.approving_review_count < bp.required_approving_review_count;
    items.push({
      id: "approvals",
      label: "Required approvals",
      detail:
        reviewDecision === "CHANGES_REQUESTED"
          ? `Changes requested (${bp.approving_review_count}/${bp.required_approving_review_count} approved)`
          : uncounted
            ? "Approved"
            : `${bp.approving_review_count}/${bp.required_approving_review_count} approved`,
      tone: reviewDecision === "CHANGES_REQUESTED" ? "danger" : met ? "ok" : "warn",
      blocking: !met,
    });
  } else {
    const blocking = reviewDecision === "REVIEW_REQUIRED" || reviewDecision === "CHANGES_REQUESTED";
    items.push({
      id: "approvals",
      label: "Required approvals",
      detail:
        reviewDecision === "APPROVED"
          ? "Approved"
          : reviewDecision === "CHANGES_REQUESTED"
            ? "Changes requested"
            : reviewDecision === "REVIEW_REQUIRED"
              ? "Review required"
              : "No review required",
      tone:
        reviewDecision === "APPROVED"
          ? "ok"
          : reviewDecision === "CHANGES_REQUESTED"
            ? "danger"
            : reviewDecision === "REVIEW_REQUIRED"
              ? "warn"
              : "neutral",
      blocking,
    });
  }

  // 3. CODEOWNERS approval
  if (bp?.requires_code_owner_reviews === true) {
    const satisfied = bp.code_owner_approval_satisfied === true;
    items.push({
      id: "codeowners",
      label: "CODEOWNERS approval",
      detail: satisfied ? "Approved" : "Approval required",
      tone: satisfied ? "ok" : "warn",
      blocking: !satisfied,
    });
  } else if (bp?.requires_code_owner_reviews === false) {
    items.push({
      id: "codeowners",
      label: "CODEOWNERS approval",
      detail: "Not required",
      tone: "neutral",
      blocking: false,
    });
  } else {
    items.push({
      id: "codeowners",
      label: "CODEOWNERS approval",
      detail: bp?.available ? "No rule found" : "Not checked",
      tone: "neutral",
      blocking: false,
    });
  }

  // 4. Unresolved review threads
  if (bp?.available) {
    const required = bp.requires_conversation_resolution === true;
    const count = bp.unresolved_thread_count;
    const plus = bp.unresolved_threads_truncated ? "+" : "";
    items.push({
      id: "threads",
      label: "Unresolved review threads",
      detail: count === 0 ? "All resolved" : `${count}${plus} unresolved${required ? "" : ", not required"}`,
      tone: count === 0 ? "ok" : required ? "danger" : "warn",
      blocking: required && count > 0,
    });
  } else {
    items.push({
      id: "threads",
      label: "Unresolved review threads",
      detail: "Not checked",
      tone: "neutral",
      blocking: false,
    });
  }

  // 5. Branch protection / merge state
  if (mergeState) {
    const blocked = mergeState === "BLOCKED" || mergeState === "BEHIND" || mergeState === "DIRTY";
    items.push({
      id: "merge_state",
      label: "Branch protection state",
      detail:
        mergeState === "CLEAN" || mergeState === "HAS_HOOKS"
          ? "Clean"
          : mergeState === "BLOCKED"
            ? "Blocked by branch rules"
            : mergeState === "BEHIND"
              ? "Behind base branch"
              : mergeState === "DIRTY"
                ? "Merge conflicts"
                : mergeState.toLowerCase().replaceAll("_", " "),
      tone: mergeState === "CLEAN" || mergeState === "HAS_HOOKS" ? "ok" : blocked ? "danger" : "warn",
      blocking: blocked,
    });
  }

  const fallbackNotice =
    bp && !bp.available
      ? (bp.fallback_notice ?? "Branch-protection ruleset details unavailable via GraphQL; falling back to merge state and review decision.")
      : !bp && (mergeState === "BLOCKED" || mergeState === "BEHIND" || reviewDecision === "REVIEW_REQUIRED" || reviewDecision === "CHANGES_REQUESTED")
        ? "Branch-protection ruleset details unavailable; enforcing merge state and review decision."
        : null;

  return { items, fallbackNotice };
}

/**
 * Whether the list has since seen another head than the one on screen.
 *
 * `listAtRead` is the head the list held when the detail was asked for. A
 * detail read after the list can be the newer of the two, and then the list's
 * old head must not be announced as new commits.
 */
export function newCommitsArrived(
  listHead: string | undefined,
  shownHead: string,
  listAtRead: string | undefined,
): boolean {
  return Boolean(listHead && shownHead) && listHead !== shownHead && listHead !== listAtRead;
}

/**
 * Whether line numbers taken from the patch belong to the commit a review
 * would be pinned to. `unknown` when the head the patch was read at is missing.
 */
export function patchHeadState(patchHead: string | undefined, shownHead: string): "same" | "other" | "unknown" {
  if (!patchHead || !shownHead) return "unknown";
  return patchHead === shownHead ? "same" : "other";
}
