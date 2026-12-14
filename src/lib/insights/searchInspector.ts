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

export interface GlobalSearchHit {
  doc_id: string;
  repo_anchor: string;
  worktree_path: string;
  launcher: string;
  source_kind: string;
  session_id: string;
  file_path: string | null;
  checkpoint_ref: string | null;
  timestamp: string;
  snippet: string;
  score: number;
}

export interface GlobalSearchResponse {
  hits: GlobalSearchHit[];
  repos: string[];
  excluded_repos: string[];
  total_docs: number;
}

export interface GlobalSearchContextTurn {
  doc_id: string;
  launcher: string;
  source_kind: string;
  file_path: string | null;
  timestamp: string;
  body: string;
  is_selected: boolean;
}

export interface GlobalSearchPreview {
  doc_id: string;
  repo_anchor: string;
  worktree_path: string;
  launcher: string;
  source_kind: string;
  session_id: string;
  file_path: string | null;
  checkpoint_ref: string | null;
  timestamp: string;
  body: string;
  surrounding_turns: GlobalSearchContextTurn[];
}

export interface GlobalSearchQueryOptions {
  repoAnchor?: string | null;
  launcher?: string | null;
  sourceKind?: string | null;
  activeRepoPath?: string | null;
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

/**
 * Queries the user-level global FTS5 catalog (`~/.devcouncil/search_index.sqlite`)
 * across all trusted repositories and linked worktrees.
 */
export function searchGlobalCatalog(
  query: string,
  options: GlobalSearchQueryOptions = {},
): Promise<GlobalSearchResponse> {
  return invoke<GlobalSearchResponse>("cmd_global_search_query", {
    query,
    repoAnchor: options.repoAnchor?.trim() ? options.repoAnchor.trim() : null,
    launcher: options.launcher?.trim() ? options.launcher.trim() : null,
    sourceKind: options.sourceKind?.trim() ? options.sourceKind.trim() : null,
    activeRepoPath: options.activeRepoPath?.trim() ? options.activeRepoPath.trim() : null,
    limit: options.limit ?? 40,
  });
}

/**
 * Loads the full dual-scrubbed document body and surrounding session turns
 * for the split preview pane.
 */
export function getGlobalSearchPreview(
  docId: string,
  activeRepoPath?: string | null,
): Promise<GlobalSearchPreview> {
  return invoke<GlobalSearchPreview>("cmd_global_search_preview", {
    docId,
    activeRepoPath: activeRepoPath?.trim() ? activeRepoPath.trim() : null,
  });
}

/**
 * Excludes or re-includes a repository anchor in the global search catalog.
 */
export function setGlobalSearchRepoExcluded(
  repoAnchor: string,
  excluded: boolean,
): Promise<string[]> {
  return invoke<string[]>("cmd_global_search_set_repo_excluded", {
    repoAnchor,
    excluded,
  });
}

/** Returns a compact display label for a repository anchor path. */
export function repoDisplayName(repoPath: string): string {
  const trimmed = repoPath.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? repoPath;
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
