/**
 * Wire and domain types for the unified read-only Agent history section
 * (`History → Agent history`).
 *
 * Kept in a `.ts` module (never inside `.svelte`) to honor the
 * `wire-type-locality-contract`.
 */
import type { LedgerEvent } from "../ledger/types";

export type AgentHistoryCategory =
  | "terminal-logs"
  | "action-log"
  | "conversations"
  | "git-refs"
  | "mcp-stats";

export interface SavedTranscriptEntry {
  session_id: string;
  run_id: string | null;
  bytes: number;
  modified_ms: number;
  has_previous: boolean;
  has_error: boolean;
  live: boolean;
  archived_run: boolean;
}

export interface SavedTranscriptList {
  available: boolean;
  reason: string | null;
  truncated: boolean;
  entries: SavedTranscriptEntry[];
}

export interface PastTranscriptSummary {
  session_id: string;
  source: string;
  bytes: number;
  modified_ms: number;
  preview: string | null;
  in_checkout_project: boolean;
}

export interface PastTranscriptList {
  entries: PastTranscriptSummary[];
  truncated: boolean;
  warnings: string[];
}

export interface ReadOnlyTranscriptEntry {
  role: string;
  text: string;
  tool_name: string | null;
  is_error: boolean;
  timestamp: string | null;
}

export interface ReadOnlyTranscript {
  session_id: string;
  source: string;
  found: boolean;
  in_checkout_project: boolean;
  truncated: boolean;
  bytes: number;
  total_lines: number;
  entries: ReadOnlyTranscriptEntry[];
  notice: string | null;
}

export interface ActionLogSessionGroup {
  sessionId: string;
  unassigned: boolean;
  events: LedgerEvent[];
  latestId: number;
  earliestId: number;
  latestTimestamp: string;
  errorCount: number;
}
