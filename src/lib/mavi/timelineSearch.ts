/**
 * Pure search matching across prepared Mavi timeline rows, so the in-thread
 * find bar in `MaviTimeline.svelte` can match user turns, assistant replies,
 * tool calls, notices, and turn summaries deterministically and be unit-tested
 * without a DOM.
 */
import { describeTool, toolPath, type Row } from "./rows";
import { splitSharedContext } from "./sharedContext";

function rowSearchText(row: Row, root: string | null): string {
  switch (row.kind) {
    case "tools": {
      const parts: string[] = [row.summary];
      for (const tool of row.tools) {
        parts.push(tool.name, describeTool(tool, root));
        const path = toolPath(tool);
        if (path) parts.push(path);
      }
      return parts.join("\n");
    }
    case "approval":
    case "question": {
      const parts = [row.tool.name, describeTool(row.tool, root)];
      const path = toolPath(row.tool);
      if (path) parts.push(path);
      if (row.tool.approval?.reason) parts.push(row.tool.approval.reason);
      return parts.join("\n");
    }
    case "item": {
      const item = row.item;
      if (item.kind === "user") {
        const { contexts, body } = splitSharedContext(item.text);
        const parts = [body, ...contexts.map((c) => `${c.fromTitle} ${c.text}`)];
        if (item.attachments?.length) {
          parts.push(...item.attachments.map((a) => a.name));
        }
        return parts.join("\n");
      }
      if (item.kind === "assistant" || item.kind === "thinking" || item.kind === "notice") {
        return item.text;
      }
      if (item.kind === "turn_end") {
        return [item.summary?.category ?? "", item.summary?.detail ?? "", item.summary?.needsAction ?? ""].join("\n");
      }
      return "";
    }
  }
}

/** Returns the keys of all rows matching `query` (case-insensitive substring). */
export function findMatchingRowKeys(rows: readonly Row[], query: string, root: string | null): string[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  const hits: string[] = [];
  for (const row of rows) {
    if (rowSearchText(row, root).toLowerCase().includes(needle)) {
      hits.push(row.key);
    }
  }
  return hits;
}

/** Steps an active match index forward (`+1`) or backward (`-1`) with wrap-around. */
export function stepMatchIndex(current: number, total: number, delta: 1 | -1): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) return delta > 0 ? 0 : total - 1;
  return (current + delta + total) % total;
}
