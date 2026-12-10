/**
 * The review an agent attempt's commits need before they are merged, when the
 * repository has the review gate on (`docs/AGENT_OUTPUT_REVIEW.md`).
 *
 * The record lives in the workbench store beside the run; the host creates
 * and decides it in one step on the person's action, so these calls name only
 * the run and the decision. The gate that consults it runs on every guarded
 * merge or cherry-pick, so the attempt's Merge button meets it like any other.
 */
import { invoke } from "../ipc/invoke";
import type { ReviewComment } from "../diff/reviewComments";

export type ReviewDecision = "approve" | "request_changes" | "deny" | "merge_unreviewed";

export type PreReviewSeverity = "critical" | "high" | "medium" | "low";

export type PreReviewStatus = "queued" | "running" | "completed" | "failed" | "stale";

export interface PreReviewFinding {
  id: string;
  file_path: string;
  line: number;
  end_line?: number | null;
  severity: PreReviewSeverity;
  title: string;
  detail: string;
  acknowledged: boolean;
}

export interface AttemptPreReview {
  run_id: string;
  base_oid: string;
  head_oid: string;
  status: PreReviewStatus;
  summary: string | null;
  findings: PreReviewFinding[];
  model: string | null;
  warnings: string[];
  error: string | null;
  updated_at_ms: number;
}

export type ReviewStatus =
  | { status: "approved"; note: string | null }
  | { status: "overridden"; note: string }
  | { status: "changes_requested"; note: string | null }
  | { status: "denied"; note: string | null }
  | { status: "stale"; reviewed_head: string }
  | { status: "unreviewed" };

export interface AttemptReview {
  run_id: string;
  branch: string;
  base_oid: string;
  head_oid: string;
  files_changed: number;
  ended: boolean;
  review: ReviewStatus;
  /** `null` when the setting could not be read; `gate_error` says why. */
  gate_on: boolean | null;
  gate_error: string | null;
  /** Whether automatic background pre-review is enabled for this repository. */
  pre_review_on: boolean | null;
  /** Persisted or in-flight automated pre-review for `(run_id, base_oid, head_oid)`. */
  pre_review: AttemptPreReview | null;
}

export function readAttemptReview(runId: string): Promise<AttemptReview> {
  return invoke<AttemptReview>("cmd_attempt_review", { runId });
}

/** `merge_unreviewed` needs a note: the store refuses an override without one. */
export function recordAttemptReview(runId: string, decision: ReviewDecision, note: string): Promise<AttemptReview> {
  const trimmed = note.trim();
  return invoke<AttemptReview>("cmd_attempt_review_record", { runId, decision, note: trimmed ? trimmed : null });
}

export function setReviewGate(repoPath: string, enabled: boolean): Promise<void> {
  return invoke<void>("cmd_review_gate_save", { repoPath, enabled });
}

/** Turns automatic background pre-review on or off for ended attempts in `repoPath`. */
export function setPreReviewGate(repoPath: string, enabled: boolean): Promise<void> {
  return invoke<void>("cmd_pre_review_gate_save", { repoPath, enabled });
}

/** Queues a fresh automated pre-review for the attempt's current commit range. */
export function retryAttemptPreReview(runId: string): Promise<AttemptReview> {
  return invoke<AttemptReview>("cmd_attempt_pre_review_retry", { runId });
}

/** Acknowledges or unacknowledges one finding (or all findings when `findingId` is null). */
export function acknowledgeAttemptPreReview(
  runId: string,
  findingId: string | null,
  acknowledged = true,
): Promise<AttemptReview> {
  return invoke<AttemptReview>("cmd_attempt_pre_review_acknowledge", { runId, findingId, acknowledged });
}

/** Counts unacknowledged critical findings on a completed pre-review for the active range. */
export function unacknowledgedCriticalCount(preReview: AttemptPreReview | null): number {
  if (!preReview || preReview.status !== "completed") return 0;
  return preReview.findings.filter((f) => f.severity === "critical" && !f.acknowledged).length;
}

/** Summarizes finding counts by severity in descending severity order. */
export function severityCounts(
  findings: readonly PreReviewFinding[],
): { severity: PreReviewSeverity; label: string; count: number }[] {
  const order: { severity: PreReviewSeverity; label: string }[] = [
    { severity: "critical", label: "Critical" },
    { severity: "high", label: "High" },
    { severity: "medium", label: "Medium" },
    { severity: "low", label: "Low" },
  ];
  return order
    .map(({ severity, label }) => ({
      severity,
      label,
      count: findings.filter((f) => f.severity === severity).length,
    }))
    .filter((entry) => entry.count > 0);
}

/** Converts structured pre-review findings into `ReviewComment` records for `formatReviewCommentsForAgent`. */
export function preReviewFindingsToComments(
  findings: readonly PreReviewFinding[],
  scopeKey: string,
): ReviewComment[] {
  return findings.map((finding) => ({
    id: finding.id,
    scopeKey,
    filePath: finding.file_path,
    startLine: Math.max(1, finding.line),
    endLine: Math.max(finding.line, finding.end_line ?? finding.line),
    side: "new",
    snippet: "",
    note: finding.detail
      ? `[${finding.severity.toUpperCase()}] ${finding.title}: ${finding.detail}`
      : `[${finding.severity.toUpperCase()}] ${finding.title}`,
    createdAt: 0,
  }));
}

const short = (oid: string) => oid.slice(0, 12);

/** One sentence for where the review stands, for the attempt's row. */
export function reviewSummary(view: AttemptReview): string {
  const range = `${view.branch} @ ${short(view.head_oid)} (${view.files_changed} file${view.files_changed === 1 ? "" : "s"} since ${short(view.base_oid)})`;
  const note = (text: string | null) => (text ? ` Note: ${text}` : "");
  switch (view.review.status) {
    case "approved": return `Approved for merge: ${range}.${note(view.review.note)}`;
    case "overridden": return `Recorded as merged without review: ${range}.${note(view.review.note)}`;
    case "changes_requested": return `Changes requested on ${range}.${note(view.review.note)}`;
    case "denied": return `Denied in review: ${range}.${note(view.review.note)}`;
    case "stale": return `Approved at ${short(view.review.reviewed_head)}, but the branch has moved: ${range} needs a new review.`;
    case "unreviewed": return view.ended ? `Not reviewed: ${range}.` : `Reviewable once the run ends: ${range}.`;
  }
}
