import { invoke } from "../ipc/invoke";

export interface TranscriptFtsHit {
  doc_id: string;
  repo_anchor: string;
  source_kind: string;
  session_id: string;
  file_path: string | null;
  touched_files: string[];
  timestamp: string;
  snippet: string;
  body_excerpt: string;
  score: number;
}

export interface TranscriptFtsSearchResponse {
  hits: TranscriptFtsHit[];
  indexed_repos: string[];
  total_docs: number;
  last_synced_at: string | null;
  indexing: boolean;
}

export interface TranscriptFtsSearchOptions {
  query: string;
  repoPath?: string | null;
  repoAnchor?: string | null;
  sourceKind?: string | null;
  limit?: number;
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

export interface SnippetPart {
  text: string;
  highlighted: boolean;
}

export const SOURCE_KIND_FILTERS = [
  { id: "", label: "All sources" },
  { id: "transcript", label: "Agent Transcripts" },
  { id: "terminal_transcript", label: "Terminal" },
  { id: "ledger", label: "Ledger" },
  { id: "turn_checkpoint", label: "Checkpoints" },
] as const;

export function searchTranscriptFts(
  options: TranscriptFtsSearchOptions,
): Promise<TranscriptFtsSearchResponse> {
  return invoke<TranscriptFtsSearchResponse>("cmd_transcript_fts_search", {
    repoPath: options.repoPath?.trim() ? options.repoPath.trim() : null,
    repoAnchor: options.repoAnchor?.trim() ? options.repoAnchor.trim() : null,
    sourceKind: options.sourceKind?.trim() ? options.sourceKind.trim() : null,
    query: options.query,
    limit: options.limit ?? 30,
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

/** Extracts a concise repository label from a canonical `repo_anchor` path. */
export function repoDisplayName(repoAnchor: string): string {
  const cleaned = repoAnchor.replace(/[\\/]+$/, "");
  if (!cleaned) return "workspace";
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? cleaned;
}

/** Human-readable label for a provenance `source_kind`. */
export function sourceKindLabel(kind: string): string {
  switch (kind) {
    case "transcript":
      return "Agent Transcript";
    case "terminal_transcript":
      return "Terminal";
    case "ledger":
      return "Ledger";
    case "turn_checkpoint":
      return "Checkpoint";
    default:
      return kind || "Event";
  }
}

/** Extracts the turn-checkpoint stamp id from a `turn:<anchor>:<id>` or `turn:<id>` doc_id. */
export function checkpointIdFromHit(hit: Pick<TranscriptFtsHit, "doc_id" | "source_kind">): string | null {
  if (hit.source_kind !== "turn_checkpoint") return null;
  if (!hit.doc_id.startsWith("turn:")) return null;
  const tail = hit.doc_id.slice("turn:".length);
  const lastColon = tail.lastIndexOf(":");
  const id = lastColon >= 0 ? tail.slice(lastColon + 1) : tail;
  return id.trim() ? id.trim() : null;
}

/** Summarizes workspace index freshness and watermark status for the search header. */
export function formatSyncFreshness(
  status: Pick<TranscriptFtsSearchResponse, "indexed_repos" | "total_docs" | "last_synced_at" | "indexing">,
): string {
  const repoCount = status.indexed_repos.length;
  const repoLabel = `${repoCount} ${repoCount === 1 ? "repo" : "repos"}`;
  const docLabel = `${status.total_docs.toLocaleString()} ${status.total_docs === 1 ? "doc" : "docs"}`;
  if (status.indexing) {
    return `Indexing… · ${repoLabel} · ${docLabel}`;
  }
  if (!status.last_synced_at) {
    return `Index ready · ${repoLabel} · ${docLabel}`;
  }
  return `Synced · ${repoLabel} · ${docLabel}`;
}
