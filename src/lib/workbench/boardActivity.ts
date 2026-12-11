import type { BoardEvent } from "./client";

export type ActivityFilter = "all" | "items" | "runs" | "enhancements" | "workspaces" | "other";

export const ACTIVITY_FILTER_LABELS: Record<ActivityFilter, string> = {
  all: "All activity",
  items: "Tasks",
  runs: "Agents",
  enhancements: "Suggestions",
  workspaces: "Workspaces",
  other: "Other",
};

const KNOWN_EVENT_LABELS: Record<string, string> = {
  "items.put": "Task saved",
  "items.delete": "Task deleted",
  "items.restore": "Task restored",
  "items.merge": "Tasks merged",
  "runs.prepare_managed": "Agent run prepared",
  "runs.launch_managed": "Agent run started",
  "runs.stop_managed": "Agent run stopped",
  "runs.prepare_terminal": "Terminal agent prepared",
  "runs.cancel": "Agent run canceled",
  "runs.release": "Agent run released",
  "enhancements.generate": "Suggestion requested",
  "enhancements.complete": "Suggestion completed",
  "enhancements.accept": "Suggestion accepted",
  "enhancements.dismiss": "Suggestion dismissed",
  "enhancements.undo": "Suggestion undone",
  "workspaces.put": "Workspace updated",
  "workspaces.delete": "Workspace deleted",
  "repositories.put": "Repository updated",
  "decisions.decide": "Decision recorded",
};

export function eventCategory(kind: string): Exclude<ActivityFilter, "all"> {
  if (kind.startsWith("items.")) return "items";
  if (kind.startsWith("runs.")) return "runs";
  if (kind.startsWith("enhancements.")) return "enhancements";
  if (kind.startsWith("workspaces.") || kind.startsWith("repositories.")) return "workspaces";
  return "other";
}

export function matchesActivityFilter(event: BoardEvent, filter: ActivityFilter): boolean {
  if (filter === "all") return true;
  return eventCategory(event.kind) === filter;
}

/** Human-readable label for a `work_events.kind` value without exposing raw identifiers. */
export function formatEventKind(kind: string): string {
  const known = KNOWN_EVENT_LABELS[kind];
  if (known) return known;
  return kind
    .replace(/[._-]+/g, " ")
    .trim()
    .replace(/^\w/, (ch) => ch.toUpperCase());
}

/** Extracts a human-readable title/subject from an event payload when available. */
export function eventSubject(event: BoardEvent): string {
  const item = event.payload?.item;
  if (item && typeof item === "object") {
    const rec = item as Record<string, unknown>;
    if (typeof rec.title === "string" && rec.title.trim()) return rec.title.trim();
    if (typeof rec.task_title === "string" && rec.task_title.trim()) return rec.task_title.trim();
    if (typeof rec.name === "string" && rec.name.trim()) return rec.name.trim();
  }
  return event.entity_id;
}

/** Returns the navigable task ID for an event if one can be determined, or null. */
export function eventTaskId(event: BoardEvent): string | null {
  if (event.kind.startsWith("items.") && event.entity_id.trim()) {
    return event.entity_id;
  }
  const item = event.payload?.item;
  if (item && typeof item === "object") {
    const rec = item as Record<string, unknown>;
    if (typeof rec.task_id === "string" && rec.task_id.trim()) return rec.task_id;
  }
  if (typeof event.payload?.task_id === "string" && event.payload.task_id.trim()) {
    return event.payload.task_id;
  }
  return null;
}

/** Merges a newly fetched page of events into an existing list without duplicates. */
export function mergeBoardEvents(existing: readonly BoardEvent[], incoming: readonly BoardEvent[]): BoardEvent[] {
  const bySeq = new Map<number, BoardEvent>();
  for (const row of existing) bySeq.set(row.sequence, row);
  for (const row of incoming) bySeq.set(row.sequence, row);
  return [...bySeq.values()].sort((a, b) => b.sequence - a.sequence);
}
