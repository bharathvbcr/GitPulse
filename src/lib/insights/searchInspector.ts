// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
  /** Ledger rows newer than those searched are not indexed yet; searching again indexes more. */
  backfill_pending: boolean;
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
): Promise<TranscriptFtsSearchResponse> {
  return invoke<TranscriptFtsSearchResponse>("cmd_transcript_fts_search", {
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
