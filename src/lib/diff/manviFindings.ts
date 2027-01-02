// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure filtering and diff-anchoring helpers for Manvi review findings.
 * Indexing findings by path and line in derived Maps keeps diff rendering O(1)
 * per row without scanning all findings during scroll.
 */
import { severityTone, type AiReviewSeverity } from "../diff/aiReview";
import type { UnifiedPatchFile } from "./unifiedPatch";
import { findingPlace, type ManviReviewFinding } from "../github/manviReview";

const SEVERITY_ORDER: readonly AiReviewSeverity[] = ["critical", "high", "medium", "low"];

export interface SeverityCount {
  severity: AiReviewSeverity;
  count: number;
}

/** Filters findings by dismissed IDs, severity filter, and persona filter. */
export function filterManviFindings(
  findings: readonly ManviReviewFinding[],
  dismissedIds?: ReadonlySet<string>,
  severityFilter: AiReviewSeverity | "all" = "all",
  personaFilter = "all",
): ManviReviewFinding[] {
  return findings.filter((finding) => {
    if (dismissedIds?.has(finding.id)) return false;
    if (severityFilter !== "all" && finding.severity !== severityFilter) return false;
    if (personaFilter !== "all" && finding.persona !== personaFilter) return false;
    return true;
  });
}

/** Counts non-dismissed findings per severity in canonical order. */
export function severityCounts(
  findings: readonly ManviReviewFinding[],
  dismissedIds?: ReadonlySet<string>,
): SeverityCount[] {
  const counts = new Map<AiReviewSeverity, number>();
  for (const finding of findings) {
    if (dismissedIds?.has(finding.id)) continue;
    counts.set(finding.severity, (counts.get(finding.severity) ?? 0) + 1);
  }
  return SEVERITY_ORDER.filter((severity) => (counts.get(severity) ?? 0) > 0).map((severity) => ({
    severity,
    count: counts.get(severity) ?? 0,
  }));
}

/** Distinct non-empty personas present in non-dismissed findings. */
export function distinctPersonas(
  findings: readonly ManviReviewFinding[],
  dismissedIds?: ReadonlySet<string>,
): string[] {
  const set = new Set<string>();
  for (const finding of findings) {
    if (dismissedIds?.has(finding.id)) continue;
    if (finding.persona) set.add(finding.persona);
  }
  return [...set].sort((a, b) => a.localeCompare(b));
}

/** Collects the set of new-side line numbers present in a parsed patch file's hunks. */
function newLinesInFile(file: UnifiedPatchFile): Set<number> | null {
  if (file.binary || file.hunks.length === 0) return null;
  const lines = new Set<number>();
  for (const hunk of file.hunks) {
    for (const line of hunk.lines) {
      if (line.kind !== "del" && line.newLine !== null) {
        lines.add(line.newLine);
      }
    }
  }
  return lines;
}

export interface PartitionedManviFindings {
  anchored: ManviReviewFinding[];
  unanchored: ManviReviewFinding[];
  /** Anchored findings grouped by file path. */
  byPath: Map<string, ManviReviewFinding[]>;
  /** Anchored findings grouped by file path, then by new-side line number. */
  byPathAndLine: Map<string, Map<number, ManviReviewFinding[]>>;
}

/**
 * Splits findings into anchored (matching a visible diff file and line) and
 * unanchored (flagged by Manvi, missing path/line, or outside the file's hunks).
 */
export function partitionManviFindings(
  findings: readonly ManviReviewFinding[],
  unanchoredIds: readonly string[],
  files: readonly UnifiedPatchFile[],
): PartitionedManviFindings {
  const unanchoredSet = new Set(unanchoredIds);
  const fileByPath = new Map<string, UnifiedPatchFile>();
  const linesByPath = new Map<string, Set<number> | null>();
  for (const file of files) {
    fileByPath.set(file.path, file);
  }

  const anchored: ManviReviewFinding[] = [];
  const unanchored: ManviReviewFinding[] = [];
  const byPath = new Map<string, ManviReviewFinding[]>();
  const byPathAndLine = new Map<string, Map<number, ManviReviewFinding[]>>();

  for (const finding of findings) {
    const file = finding.path ? fileByPath.get(finding.path) : undefined;
    // A line of the old file, of another commit or only guessed is not a line here.
    const line = findingPlace(finding)?.line;
    if (!file || !line || unanchoredSet.has(finding.id)) {
      unanchored.push(finding);
      continue;
    }
    let knownLines = linesByPath.get(file.path);
    if (knownLines === undefined) {
      knownLines = newLinesInFile(file);
      linesByPath.set(file.path, knownLines);
    }
    if (!knownLines || !knownLines.has(line)) {
      unanchored.push(finding);
      continue;
    }
    anchored.push(finding);
    const list = byPath.get(file.path);
    if (list) list.push(finding);
    else byPath.set(file.path, [finding]);

    let lineMap = byPathAndLine.get(file.path);
    if (!lineMap) {
      lineMap = new Map();
      byPathAndLine.set(file.path, lineMap);
    }
    const atLine = lineMap.get(line);
    if (atLine) atLine.push(finding);
    else lineMap.set(line, [finding]);
  }

  return { anchored, unanchored, byPath, byPathAndLine };
}

/** Most serious chip tone among a list of findings. */
export function worstFindingTone(findings: readonly ManviReviewFinding[]): "danger" | "warn" | "neutral" {
  let tone: "danger" | "warn" | "neutral" = "neutral";
  for (const finding of findings) {
    const next = severityTone(finding.severity);
    if (next === "danger") return "danger";
    if (next === "warn") tone = "warn";
  }
  return tone;
}
