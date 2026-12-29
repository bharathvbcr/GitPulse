// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * "Review with AI": what one review of a diff is asked for and what it answers.
 * The backend (`ai/review.rs`) reads the diff itself; the page only names it.
 */

import { describeAiTarget, type AiGeneration, type AiReadiness } from "../stores/harnessStore";
import { plural } from "../format";

/** The diff to review, by name. Never the patch itself. */
export type ReviewTarget =
  | { kind: "working_tree" }
  | { kind: "commit"; commit_id: string }
  | { kind: "range"; base: string; head: string }
  | { kind: "pull_request"; number: number; head_oid: string };

export type AiReviewSeverity = "critical" | "high" | "medium" | "low";

/** How exactly a finding's place was confirmed against the diff. */
export type AiReviewAnchor = "line" | "file" | "general";

export interface AiReviewFinding {
  id: string;
  file_path: string;
  start_line: number | null;
  end_line: number | null;
  side: string;
  severity: AiReviewSeverity;
  category: string;
  title: string;
  body: string;
  suggestion: string | null;
  anchor: AiReviewAnchor;
}

export interface AiReview {
  summary: string;
  findings: AiReviewFinding[];
  generation: AiGeneration;
  skipped_files: string[];
  skipped_total: number;
  /** The reply was not readable as findings. Not the same as none. */
  unparsed: boolean;
}

export const SEVERITY_LABELS: Record<AiReviewSeverity, string> = {
  critical: "Critical",
  high: "High",
  medium: "Medium",
  low: "Low",
};

export function severityTone(severity: AiReviewSeverity): "danger" | "warn" | "neutral" {
  if (severity === "critical" || severity === "high") return "danger";
  return severity === "medium" ? "warn" : "neutral";
}

/** Where a finding is, as text: "src/a.ts:12-14", "src/a.ts", or "General". */
export function findingPlace(finding: AiReviewFinding): string {
  if (finding.anchor === "general") {
    return finding.file_path ? `General (${finding.file_path} is not in this diff)` : "General";
  }
  if (finding.anchor === "file" || finding.start_line === null) return finding.file_path;
  const end = finding.end_line !== null && finding.end_line > finding.start_line ? `-${finding.end_line}` : "";
  return `${finding.file_path}:${finding.start_line}${end}${finding.side === "old" ? " (removed)" : ""}`;
}

/** One string per diff, so results of one are never shown for another. */
export function reviewTargetKey(repoPath: string | null, target: ReviewTarget | null): string {
  return JSON.stringify([repoPath, target]);
}

/** "Not sent: a.ts, b.ts and 3 more files.", or "" when everything was. */
export function skippedNote(review: Pick<AiReview, "skipped_files" | "skipped_total">, shown = 4): string {
  if (review.skipped_total === 0) return "";
  const named = review.skipped_files.slice(0, shown);
  const rest = review.skipped_total - named.length;
  return `Not reviewed: ${named.join(", ")}${rest > 0 ? ` and ${plural(rest, "more file")}` : ""}.`;
}

/** What the person is asked before a diff leaves the computer. */
export function cloudReviewQuestion(readiness: AiReadiness) {
  return {
    title: "Send this diff to Claude?",
    message: `Send this diff to ${describeAiTarget(readiness)}? It goes to the Claude API and uses your credits. It is checked for secrets first.`,
    confirmLabel: "Send and review",
  };
}

/**
 * Runs one review. A cloud model is asked about every time, and the model
 * agreed to is passed on, so the backend can refuse to send it anywhere else.
 * Answers null, with nothing sent, when the person says no.
 */
export async function requestAiReview<T>(
  readiness: AiReadiness,
  ask: (question: ReturnType<typeof cloudReviewQuestion>) => Promise<boolean>,
  send: (confirmedModel: string | null) => Promise<T>,
): Promise<T | null> {
  if (readiness.target !== "cloud") return send(null);
  if (!(await ask(cloudReviewQuestion(readiness)))) return null;
  return send(readiness.model);
}
