// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * In-thread search over loaded timeline rows (bounded to `MAX_ITEMS = 4,000`
 * items). Kept pure so matching, counting, and wrap-around navigation can be
 * verified directly without a DOM.
 */
import { MAX_ITEMS } from "./reduce";
import { describeTool, toolPath, type Row } from "./rows";
import { splitSharedContext } from "./sharedContext";

export interface FindMatchResult {
  /** Row keys that contain at least one match, in chronological order. */
  readonly rowKeys: readonly string[];
  /** Total non-overlapping substring matches across all searched rows. */
  readonly totalMatches: number;
  /** Number of matches per matching row key. */
  readonly countsByKey: ReadonlyMap<string, number>;
}

/** Extracts searchable text from one display row. */
export function rowSearchText(row: Row, root: string | null): string {
  if (row.kind === "tools") {
    const parts = [row.summary, ...row.editedFiles];
    for (const tool of [...row.tools, ...[...row.childrenByParent.values()].flat()]) {
      parts.push(tool.name, describeTool(tool, root));
      const p = toolPath(tool);
      if (p) parts.push(p);
      if (tool.result) parts.push(tool.result.slice(0, 2_000));
    }
    return parts.join("\n");
  }
  if (row.kind === "approval" || row.kind === "question") {
    const parts = [row.tool.name, describeTool(row.tool, root)];
    const p = toolPath(row.tool);
    if (p) parts.push(p);
    if (row.tool.approval?.reason) parts.push(row.tool.approval.reason);
    if (row.tool.result) parts.push(row.tool.result.slice(0, 2_000));
    return parts.join("\n");
  }
  const item = row.item;
  switch (item.kind) {
    case "user": {
      const { contexts, body } = splitSharedContext(item.text);
      const parts = [body];
      for (const c of contexts) parts.push(c.fromTitle, c.text);
      for (const a of item.attachments ?? []) parts.push(a.name, a.path ?? "");
      return parts.join("\n");
    }
    case "assistant":
    case "thinking":
    case "notice":
    case "delegation_results":
      return item.text;
    case "turn_end":
      return [item.summary?.category ?? "", item.summary?.detail ?? "", item.summary?.needsAction ?? ""].join("\n");
  }
}

/** Counts non-overlapping case-insensitive occurrences of `needle` in `haystack`. */
function countOccurrences(haystackLower: string, needleLower: string): number {
  let count = 0;
  let pos = 0;
  while (pos <= haystackLower.length - needleLower.length) {
    const idx = haystackLower.indexOf(needleLower, pos);
    if (idx === -1) break;
    count += 1;
    pos = idx + needleLower.length;
  }
  return count;
}

/** Searches up to `MAX_ITEMS` loaded rows for `query` (case-insensitive). */
export function findMatchingRows(rows: readonly Row[], query: string, root: string | null): FindMatchResult {
  const needle = query.trim().toLowerCase();
  if (!needle) return { rowKeys: [], totalMatches: 0, countsByKey: new Map() };
  const rowKeys: string[] = [];
  const countsByKey = new Map<string, number>();
  let totalMatches = 0;
  const limit = Math.min(rows.length, MAX_ITEMS);
  for (let i = 0; i < limit; i++) {
    const row = rows[i]!;
    const count = countOccurrences(rowSearchText(row, root).toLowerCase(), needle);
    if (count > 0) {
      rowKeys.push(row.key);
      countsByKey.set(row.key, count);
      totalMatches += count;
    }
  }
  return { rowKeys, totalMatches, countsByKey };
}

/** Moves the active match index forward or backward with wrap-around. */
export function stepMatchIndex(current: number, total: number, delta: 1 | -1): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) return delta > 0 ? 0 : total - 1;
  return (current + delta + total) % total;
}
