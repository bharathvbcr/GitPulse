import { invoke } from "../ipc/invoke";

export interface TranscriptFtsHit {
  doc_id: string;
  source_kind: string;
  session_id: string;
  file_path: string | null;
  timestamp: string;
  snippet: string;
  score: number;
}

export interface McpCallRecord {
  seq: number;
  timestamp: string;
  tool_name: string;
  repo_path: string | null;
  latency_ms: number;
  payload_bytes: number;
  ok: boolean;
  error: string | null;
  deadline_expired: boolean;
  walk_incomplete: boolean;
  truncated: boolean;
}

export interface McpInspectorSnapshot {
  total_recorded: number;
  error_count: number;
  truncated_count: number;
  entries: McpCallRecord[];
}

export interface ToolInspectorStats {
  calls: number;
  errors: number;
  avg_latency_ms: number;
  max_latency_ms: number;
  total_payload_bytes: number;
}

export interface McpInspectorStats {
  total_recorded: number;
  retained: number;
  error_count: number;
  deadline_expired_count: number;
  walk_incomplete_count: number;
  truncated_count: number;
  avg_latency_ms: number;
  p95_latency_ms: number;
  total_payload_bytes: number;
  by_tool: Record<string, ToolInspectorStats>;
}

export interface McpStatsRollup {
  recorded_at: string;
  session_id: string | null;
  run_id: string | null;
  stats: McpInspectorStats;
}

export interface McpInspectorStatsResponse {
  live: McpInspectorStats;
  historical: McpStatsRollup[];
}

export type SessionReplaySource = "turn" | "ledger" | "terminal" | "git_ref" | "mcp";

export interface CorrelatedRef {
  refname: string;
  namespace: string;
  object_id: string;
  timestamp: string | null;
  age_secs: number | null;
  matched_by: string;
}

export interface PartialDataBanner {
  code: string;
  severity: "warn" | "info" | string;
  message: string;
}

export interface SessionReplayEvent {
  event_id: string;
  timestamp: string;
  source: SessionReplaySource | string;
  title: string;
  summary: string;
  session_id: string;
  run_id: string | null;
  terminal_session_id: string | null;
  file_path: string | null;
  ref_name: string | null;
  ref_namespace: string | null;
  action: string | null;
  outcome: string | null;
  role: string | null;
  deadline_expired: boolean;
  walk_incomplete: boolean;
  truncated: boolean;
  latency_ms: number | null;
  ledger_id: number | null;
}

export interface SessionReplayTimelinePage {
  session_id: string;
  run_id: string | null;
  terminal_session_id: string | null;
  events: SessionReplayEvent[];
  next_cursor: string | null;
  total_estimated: number;
  truncated: boolean;
  partial_index: boolean;
  banners: PartialDataBanner[];
  linked_refs: CorrelatedRef[];
  terminal_status: string;
}

export interface SessionReplayQuery {
  repoPath: string;
  sessionId: string;
  runId?: string | null;
  cursor?: string | null;
  limit?: number;
  sources?: SessionReplaySource[];
  mcpFlagFilter?: "deadline_expired" | "walk_incomplete" | "error" | "truncated" | null;
}

export interface SnippetPart {
  text: string;
  highlighted: boolean;
}

export function searchTranscriptFts(
  repoPath: string,
  query: string,
  limit = 25,
): Promise<TranscriptFtsHit[]> {
  return invoke<TranscriptFtsHit[]>("cmd_transcript_fts_search", {
    repoPath,
    query,
    limit,
  });
}

export function getMcpInspectorRecent(
  toolFilter?: string | null,
  limit = 100,
): Promise<McpInspectorSnapshot> {
  return invoke<McpInspectorSnapshot>("cmd_mcp_inspector_recent", {
    toolFilter: toolFilter?.trim() ? toolFilter.trim() : null,
    limit,
  });
}

export function getMcpInspectorStats(
  repoPath?: string | null,
  sessionId?: string | null,
  limit = 20,
): Promise<McpInspectorStatsResponse> {
  return invoke<McpInspectorStatsResponse>("cmd_mcp_inspector_stats", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
    sessionId: sessionId?.trim() ? sessionId.trim() : null,
    limit,
  });
}

export function getSessionReplayTimeline(
  params: SessionReplayQuery,
): Promise<SessionReplayTimelinePage> {
  return invoke<SessionReplayTimelinePage>("cmd_session_replay_timeline", {
    repoPath: params.repoPath,
    sessionId: params.sessionId,
    runId: params.runId ?? null,
    cursor: params.cursor ?? null,
    limit: params.limit ?? 60,
    sources: params.sources && params.sources.length > 0 ? params.sources : null,
    mcpFlagFilter: params.mcpFlagFilter ?? null,
  });
}

/**
 * Splits an FTS5 snippet containing `<mark>...</mark>` or `[[...]]` markers
 * into plain-text segments so Svelte renders highlights safely without `{@html}`.
 */
export function parseHighlightedSnippet(snippet: string): SnippetPart[] {
  if (!snippet) return [];
  const parts: SnippetPart[] = [];
  const pattern = /<mark>([\s\S]*?)<\/mark>|\[\[([\s\S]*?)\]\]/g;
  let last = 0;
  for (const match of snippet.matchAll(pattern)) {
    const start = match.index ?? 0;
    if (start > last) {
      parts.push({ text: snippet.slice(last, start), highlighted: false });
    }
    const inner = match[1] ?? match[2] ?? "";
    if (inner) {
      parts.push({ text: inner, highlighted: true });
    }
    last = start + match[0].length;
  }
  if (last < snippet.length) {
    parts.push({ text: snippet.slice(last), highlighted: false });
  }
  return parts;
}

export function formatPayloadBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}
