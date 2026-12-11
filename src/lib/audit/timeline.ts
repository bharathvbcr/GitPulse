import type { AuditEntry, AuditSourceKind, BranchWatermark } from "./types";

export const AUDIT_SOURCES: readonly {
  readonly id: AuditSourceKind;
  readonly label: string;
}[] = [
  { id: "task_edit", label: "Task edits" },
  { id: "board_event", label: "Board events" },
  { id: "landing", label: "Landings" },
  { id: "green_ref", label: "Green refs" },
] as const;

export const AUDIT_ROW_HEIGHT = 40;
export const AUDIT_OVERSCAN_ROWS = 8;

/** Merges a subsequent page into `existing` while preserving order and preventing duplicates. */
export function mergeAuditEntries(
  existing: readonly AuditEntry[],
  incoming: readonly AuditEntry[],
): AuditEntry[] {
  const seen = new Set(existing.map((entry) => entry.id));
  const merged = [...existing];
  for (const entry of incoming) {
    if (!seen.has(entry.id)) {
      seen.add(entry.id);
      merged.push(entry);
    }
  }
  return merged;
}

/** Computes visible row slice bounds for a fixed-height virtualized timeline. */
export function virtualWindow(
  totalCount: number,
  scrollTop: number,
  viewportHeight: number,
  rowHeight = AUDIT_ROW_HEIGHT,
  overscan = AUDIT_OVERSCAN_ROWS,
): { start: number; end: number; padTop: number; padBottom: number } {
  if (totalCount <= 0) {
    return { start: 0, end: 0, padTop: 0, padBottom: 0 };
  }
  const safeHeight = Math.max(rowHeight, viewportHeight);
  const firstVisible = Math.max(0, Math.floor(scrollTop / rowHeight));
  const visibleCount = Math.ceil(safeHeight / rowHeight);
  const start = Math.max(0, firstVisible - overscan);
  const end = Math.min(totalCount, firstVisible + visibleCount + overscan);
  return {
    start,
    end,
    padTop: start * rowHeight,
    padBottom: Math.max(0, (totalCount - end) * rowHeight),
  };
}

/** Formats a UTC epoch-millisecond timestamp as HH:MM:SS (UTC). */
export function formatAuditClock(timestampMs: number): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "--:--:--";
  const date = new Date(timestampMs);
  const hh = String(date.getUTCHours()).padStart(2, "0");
  const mm = String(date.getUTCMinutes()).padStart(2, "0");
  const ss = String(date.getUTCSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}

/** Formats a UTC epoch-millisecond timestamp as YYYY-MM-DD HH:MM:SS UTC. */
export function formatAuditTimestamp(timestampMs: number): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "Unknown time";
  const date = new Date(timestampMs);
  const yyyy = date.getUTCFullYear();
  const mon = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${yyyy}-${mon}-${day} ${formatAuditClock(timestampMs)} UTC`;
}

/** Shortens a Git commit hash for compact badges. */
export function shortOid(oid: string | null | undefined): string {
  if (!oid) return "";
  return oid.slice(0, 7);
}

/** Formats a branch watermark's tip distance summary. */
export function formatWatermarkDistance(watermark: BranchWatermark): string {
  if (watermark.at_tip || watermark.ahead_count === 0) return "at tip";
  if (typeof watermark.ahead_count === "number" && watermark.ahead_count > 0) {
    return `tip +${watermark.ahead_count}`;
  }
  return "tip unknown";
}

/** Human-readable inspector header title for the selected entry's category. */
export function inspectorHeading(entry: AuditEntry | null): string {
  if (!entry) return "Event Inspector";
  switch (entry.source) {
    case "landing":
      return "Landing Inspector";
    case "task_edit":
      return "Task Revision Inspector";
    case "board_event":
      return "Board Event Inspector";
    case "green_ref":
      return "Watermark Inspector";
    default:
      return "Event Inspector";
  }
}

/** Human-readable status label for a badge. */
export function formatStatusBadge(entry: AuditEntry): string | null {
  if (entry.is_reverted) return "Reverted";
  switch (entry.status) {
    case "confirmed":
      return "Confirmed";
    case "verified":
      return "Verified";
    case "reverted":
      return "Reverted";
    case "intent":
      return "Pending";
    case "aborted":
      return "Aborted";
    default:
      return entry.status ? entry.status.charAt(0).toUpperCase() + entry.status.slice(1) : null;
  }
}
