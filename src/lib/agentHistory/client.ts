/**
 * Read-only IPC wrappers and pure projections for `History → Agent history`.
 */
import { invoke } from "../ipc/invoke";
import type { LedgerEvent } from "../ledger/types";
import type {
  ActionLogSessionGroup,
  PastTranscriptList,
  ReadOnlyTranscript,
  SavedTranscriptList,
} from "./types";

export const ALL_NON_STANDARD_NAMESPACES = [
  "refs/backup",
  "refs/codex",
  "refs/gitpulse",
  "refs/integration",
  "refs/rewrite",
] as const;

export const DEFAULT_ACTION_LOG_PAGE_SIZE = 200;

export function listSavedTranscripts(): Promise<SavedTranscriptList> {
  return invoke<SavedTranscriptList>("cmd_terminal_transcripts_list");
}

export interface ActionLogPageRequest {
  repoPath: string;
  before?: number | null;
  limit?: number;
  sessionId?: string | null;
  action?: string | null;
}

export function fetchActionLogPage(request: ActionLogPageRequest): Promise<LedgerEvent[]> {
  const trimmedSession = request.sessionId?.trim() ?? "";
  const trimmedAction = request.action?.trim() ?? "";
  return invoke<LedgerEvent[]>("cmd_ledger_tail", {
    repoPath: request.repoPath,
    cursor: 0,
    limit: request.limit ?? DEFAULT_ACTION_LOG_PAGE_SIZE,
    newest: true,
    sessionIds: trimmedSession ? [trimmedSession] : null,
    action: trimmedAction || null,
    before: request.before ?? null,
  });
}

export function listPastTranscripts(repoPath: string): Promise<PastTranscriptList> {
  return invoke<PastTranscriptList>("cmd_mavi_transcript_list", { repoPath });
}

export function readPastTranscript(
  repoPath: string,
  sessionId: string,
  source?: string | null,
): Promise<ReadOnlyTranscript> {
  return invoke<ReadOnlyTranscript>("cmd_mavi_transcript_read", {
    repoPath,
    sessionId,
    source: source?.trim() ? source.trim() : null,
  });
}

/**
 * Merges an older page of ledger events into existing loaded events,
 * deduplicating by `id` and keeping newest-first display order.
 */
export function mergeActionLogPages(
  existing: readonly LedgerEvent[],
  incoming: readonly LedgerEvent[],
): LedgerEvent[] {
  const byId = new Map<number, LedgerEvent>();
  for (const event of existing) byId.set(event.id, event);
  for (const event of incoming) byId.set(event.id, event);
  return [...byId.values()].sort((a, b) => b.id - a.id);
}

/**
 * Groups durable action ledger rows by `session_id`, ordered by newest event id
 * per session so recent runs appear first.
 */
export function groupEventsBySession(events: readonly LedgerEvent[]): ActionLogSessionGroup[] {
  const groups = new Map<string, LedgerEvent[]>();
  for (const event of events) {
    const key = event.session_id?.trim() || "";
    const bucket = groups.get(key);
    if (bucket) {
      bucket.push(event);
    } else {
      groups.set(key, [event]);
    }
  }

  const out: ActionLogSessionGroup[] = [];
  for (const [key, list] of groups.entries()) {
    const sorted = [...list].sort((a, b) => b.id - a.id);
    const latest = sorted[0];
    const earliest = sorted[sorted.length - 1];
    const errorCount = sorted.filter(
      (e) => e.outcome === "failed" || e.outcome === "blocked" || e.outcome === "error",
    ).length;
    out.push({
      sessionId: key || "Unassigned session",
      unassigned: key.length === 0,
      events: sorted,
      latestId: latest.id,
      earliestId: earliest.id,
      latestTimestamp: latest.ts_utc,
      errorCount,
    });
  }

  return out.sort((a, b) => b.latestId - a.latestId);
}

export function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

export function formatRelativeAge(ageSecs: number | null | undefined): string {
  if (ageSecs === null || ageSecs === undefined || !Number.isFinite(ageSecs) || ageSecs < 0) {
    return "Unknown age";
  }
  if (ageSecs < 60) return `${Math.round(ageSecs)}s ago`;
  if (ageSecs < 3600) return `${Math.floor(ageSecs / 60)}m ago`;
  if (ageSecs < 86_400) return `${Math.floor(ageSecs / 3600)}h ago`;
  return `${Math.floor(ageSecs / 86_400)}d ago`;
}

export function formatEpochMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "—";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return "—";
  }
}
