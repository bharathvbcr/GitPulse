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

export interface TranscriptFtsSearchResponse {
  hits: TranscriptFtsHit[];
  anchor_path: string;
  backfill_pending: boolean;
}

export interface ScopedTranscriptFtsHit extends TranscriptFtsHit {
  /** Repository checkout path used to execute the search. */
  repoPath: string;
  /** Canonical repository anchor resolved by the backend. */
  anchorPath: string;
  /** Human-readable repository label for multi-repo result cards. */
  repoLabel: string;
}

export type SearchScope = "current" | "all";
export type SourceKindFilter = "all" | "transcript" | "ledger" | "turn_checkpoint";

export interface RepoSearchTarget {
  path: string;
  label?: string;
  family?: string | null;
}

export interface MultiRepoSearchResult {
  hits: ScopedTranscriptFtsHit[];
  backfillPending: boolean;
  searchedAnchors: string[];
  errors: Array<{ repoPath: string; error: unknown }>;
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

export interface SnippetPart {
  text: string;
  highlighted: boolean;
}

function normalizeSearchResponse(
  repoPath: string,
  raw: TranscriptFtsSearchResponse | TranscriptFtsHit[],
): TranscriptFtsSearchResponse {
  if (Array.isArray(raw)) {
    return {
      hits: raw,
      anchor_path: repoPath,
      backfill_pending: false,
    };
  }
  return {
    hits: Array.isArray(raw?.hits) ? raw.hits : [],
    anchor_path: typeof raw?.anchor_path === "string" && raw.anchor_path ? raw.anchor_path : repoPath,
    backfill_pending: Boolean(raw?.backfill_pending),
  };
}

export async function searchTranscriptFts(
  repoPath: string,
  query: string,
  limit = 25,
): Promise<TranscriptFtsSearchResponse> {
  const raw = await invoke<TranscriptFtsSearchResponse | TranscriptFtsHit[]>(
    "cmd_transcript_fts_search",
    {
      repoPath,
      query,
      limit,
    },
  );
  return normalizeSearchResponse(repoPath, raw);
}

function repoBaseLabel(repoPath: string, label?: string): string {
  if (label && label.trim()) return label.trim();
  const trimmed = repoPath.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || repoPath;
}

/**
 * Searches one or more open repositories, deduplicating worktrees that share
 * a repository family before invoking IPC and deduplicating merged hits by
 * resolved `anchor_path` + `doc_id`.
 */
export async function searchTranscriptFtsAcrossRepos(
  targets: readonly RepoSearchTarget[],
  query: string,
  limit = 30,
): Promise<MultiRepoSearchResult> {
  const uniqueTargets: RepoSearchTarget[] = [];
  const seenFamilies = new Set<string>();
  const seenPaths = new Set<string>();

  for (const target of targets) {
    if (!target.path) continue;
    if (target.family) {
      if (seenFamilies.has(target.family)) continue;
      seenFamilies.add(target.family);
    }
    if (seenPaths.has(target.path)) continue;
    seenPaths.add(target.path);
    uniqueTargets.push(target);
  }

  const settled = await Promise.all(
    uniqueTargets.map(async (target) => {
      try {
        const response = await searchTranscriptFts(target.path, query, limit);
        return { ok: true as const, target, response };
      } catch (error) {
        return { ok: false as const, target, error };
      }
    }),
  );

  const merged: ScopedTranscriptFtsHit[] = [];
  const seenHits = new Set<string>();
  const searchedAnchors = new Set<string>();
  const errors: Array<{ repoPath: string; error: unknown }> = [];
  let backfillPending = false;

  for (const entry of settled) {
    if (!entry.ok) {
      errors.push({ repoPath: entry.target.path, error: entry.error });
      continue;
    }
    const anchorPath = entry.response.anchor_path;
    searchedAnchors.add(anchorPath);
    if (entry.response.backfill_pending) {
      backfillPending = true;
    }
    const repoLabel = repoBaseLabel(entry.target.path, entry.target.label);
    for (const hit of entry.response.hits) {
      const dedupeKey = `${anchorPath}\u0000${hit.doc_id}`;
      if (seenHits.has(dedupeKey)) continue;
      seenHits.add(dedupeKey);
      merged.push({
        ...hit,
        repoPath: entry.target.path,
        anchorPath,
        repoLabel,
      });
    }
  }

  merged.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return b.timestamp.localeCompare(a.timestamp);
  });

  return {
    hits: merged.slice(0, limit),
    backfillPending,
    searchedAnchors: [...searchedAnchors],
    errors,
  };
}

/** Filters search hits by source kind (`"all"` keeps every hit). */
export function filterHitsBySourceKind<T extends { source_kind: string }>(
  hits: readonly T[],
  filter: SourceKindFilter,
): T[] {
  if (filter === "all") return [...hits];
  return hits.filter((hit) => hit.source_kind === filter);
}

/** Extracts the checkpoint stamp ID from a `turn:<id>` FTS document ID. */
export function checkpointIdFromDocId(docId: string): string | null {
  if (!docId.startsWith("turn:")) return null;
  const id = docId.slice("turn:".length).trim();
  return id.length > 0 ? id : null;
}

/** Converts an absolute file path inside `repoPath` into a repo-relative path for `selectFileDiff`. */
export function relativeFilePathForRepo(repoPath: string, filePath: string): string {
  const normalizedRepo = repoPath.replace(/\\/g, "/").replace(/\/+$/, "");
  const normalizedFile = filePath.replace(/\\/g, "/");
  if (normalizedRepo && normalizedFile.startsWith(`${normalizedRepo}/`)) {
    return normalizedFile.slice(normalizedRepo.length + 1);
  }
  return filePath;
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
 * Fetches aggregate latency and per-tool call metrics from the shared MCP Call Inspector store.
 */
export function getMcpInspectorStats(): Promise<McpInspectorStats> {
  return invoke<McpInspectorStats>("cmd_mcp_inspector_stats");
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
