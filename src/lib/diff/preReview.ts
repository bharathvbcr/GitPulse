/**
 * Structured AI pre-review types and helpers shared by DiffViewer,
 * PullRequestDetail, UnifiedPatchView, and harnessStore.
 */

import type { AiGeneration } from "../stores/harnessStore";
import {
  reviewCommentsStore,
  type ReviewComment,
  type ReviewCommentSide,
} from "./reviewComments";

export type PreReviewTarget =
  | { kind: "working_tree" }
  | { kind: "commit_id"; commit_id: string }
  | { kind: "raw_patch"; patch: string };

export type PreReviewSeverity = "critical" | "high" | "medium" | "low";

export type PreReviewAnchorStatus = "line" | "file" | "unanchored";

export interface PreReviewFinding {
  readonly id: string;
  readonly file_path: string;
  readonly start_line: number | null;
  readonly end_line: number | null;
  readonly side: ReviewCommentSide;
  readonly severity: PreReviewSeverity;
  readonly category: string;
  readonly title: string;
  readonly body: string;
  readonly suggestion?: string | null;
  readonly anchor_status: PreReviewAnchorStatus;
}

export interface PreReviewResult {
  readonly findings: PreReviewFinding[];
  readonly generation: AiGeneration;
  readonly skipped_files: number;
  readonly skipped_file_names: string[];
  readonly parse_warning?: string | null;
  readonly downgraded_count: number;
}

export type PreReviewSeverityFilter = "all" | PreReviewSeverity;

const SEVERITY_ORDER: Record<PreReviewSeverity, number> = {
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
};

export function severityRank(severity: PreReviewSeverity): number {
  return SEVERITY_ORDER[severity] ?? 3;
}

export function severityLabel(severity: PreReviewSeverity): string {
  switch (severity) {
    case "critical":
      return "Critical";
    case "high":
      return "High";
    case "medium":
      return "Medium";
    case "low":
      return "Low";
  }
}

export function severityTone(severity: PreReviewSeverity): "danger" | "warn" | "accent" | "neutral" {
  switch (severity) {
    case "critical":
    case "high":
      return "danger";
    case "medium":
      return "accent";
    case "low":
      return "neutral";
  }
}

export function findingBasename(filePath: string): string {
  if (!filePath) return "General";
  const idx = filePath.lastIndexOf("/");
  return idx >= 0 ? filePath.slice(idx + 1) : filePath;
}

export function findingLocationLabel(finding: PreReviewFinding): string {
  if (finding.anchor_status === "line" && finding.start_line != null) {
    return finding.end_line != null && finding.end_line > finding.start_line
      ? `L${finding.start_line}-${finding.end_line}`
      : `L${finding.start_line}`;
  }
  if (finding.anchor_status === "file") {
    return "File";
  }
  return "General";
}

export function formatPreReviewBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function filterPreReviewFindings(
  findings: readonly PreReviewFinding[],
  severity: PreReviewSeverityFilter,
  dismissedIds: ReadonlySet<string>,
): PreReviewFinding[] {
  return findings.filter((f) => {
    if (dismissedIds.has(f.id)) return false;
    if (severity === "all") return true;
    return f.severity === severity;
  });
}

export function formatPreReviewFindingAsCommentNote(finding: PreReviewFinding): string {
  const severityTag = `[${severityLabel(finding.severity)}]`;
  const scopeTag =
    finding.anchor_status === "file"
      ? " (file-level)"
      : finding.anchor_status === "unanchored"
        ? " (general)"
        : "";
  const lines = [`${severityTag}${scopeTag} ${finding.title}`, "", finding.body];
  if (finding.suggestion && finding.suggestion.trim().length > 0) {
    lines.push("", `Suggestion: ${finding.suggestion.trim()}`);
  }
  return lines.join("\n");
}

/**
 * Promotes a pre-review finding into `reviewCommentsStore` so it appears in
 * the review queue and enables `dispatchReviewCommentsToAgent`.
 */
export function promoteFindingToReviewComment(
  scopeKey: string,
  finding: PreReviewFinding,
  snippet = "",
): ReviewComment | null {
  const filePath = finding.file_path.trim() || "(general)";
  const startLine = finding.start_line && finding.start_line > 0 ? finding.start_line : 1;
  const endLine =
    finding.end_line && finding.end_line >= startLine ? finding.end_line : startLine;
  return reviewCommentsStore.add({
    scopeKey,
    filePath,
    startLine,
    endLine,
    side: finding.side ?? "new",
    snippet,
    note: formatPreReviewFindingAsCommentNote(finding),
  });
}
