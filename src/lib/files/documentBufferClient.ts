/**
 * Frontend IPC client for the Rust `DocumentBufferService`.
 *
 * Opens files through `cmd_open_document` (no 8 MiB or 80,000-line ceiling),
 * fetches visible line windows with overscan prefetching via
 * `cmd_get_document_lines`, runs native full-file search via
 * `cmd_search_document`, and releases Rust handles via `cmd_close_document`.
 */

import { invoke } from "../ipc/invoke";
import type { LineEnding } from "./types";

export interface ViewportDocumentInfo {
  handle_id: number;
  line_count: number;
  byte_size: number;
  editable: boolean;
  edit_blocked_reason: string | null;
}

export interface OpenDocumentResponse {
  handle_id: number;
  path: string;
  line_count: number;
  byte_size: number;
  is_binary: boolean;
  eol: LineEnding | null;
  invalid_utf8_bytes: number;
  disk_base: string | null;
  editable: boolean;
  edit_blocked_reason: string | null;
}

export interface DocumentLinesResponse {
  start_line: number;
  total_lines: number;
  lines: string[];
}

export interface DocumentSearchMatch {
  line_index: number;
  col_start: number;
  length: number;
}

export interface DocumentSearchResponse {
  matches: DocumentSearchMatch[];
  truncated: boolean;
  invalid: boolean;
  reason: "syntax" | "unbounded" | null;
}

export function openDocumentBuffer(
  repoPath: string,
  filePath: string,
  folderMode = false,
): Promise<OpenDocumentResponse> {
  return invoke<OpenDocumentResponse>("cmd_open_document", {
    repoPath,
    filePath,
    folderMode,
  });
}

export function getDocumentLines(
  handleId: number,
  startLine: number,
  count: number,
): Promise<DocumentLinesResponse> {
  return invoke<DocumentLinesResponse>("cmd_get_document_lines", {
    handleId,
    startLine,
    count,
  });
}

export function searchDocumentBuffer(
  handleId: number,
  query: string,
  options: {
    caseSensitive?: boolean;
    regex?: boolean;
    maxMatches?: number;
    cancelToken?: string | null;
  } = {},
): Promise<DocumentSearchResponse> {
  return invoke<DocumentSearchResponse>("cmd_search_document", {
    handleId,
    query,
    caseSensitive: options.caseSensitive ?? false,
    regex: options.regex ?? false,
    maxMatches: options.maxMatches ?? null,
    cancelToken: options.cancelToken ?? null,
  });
}

export function closeDocumentBuffer(handleId: number): Promise<boolean> {
  return invoke<boolean>("cmd_close_document", { handleId });
}
