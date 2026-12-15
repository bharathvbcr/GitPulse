/**
 * Thin client for Rust syntax highlighting (Tree-sitter + syntect 100+ languages).
 *
 * The owner of backend selection is `diff/highlight.ts`; this module owns
 * the IPC invokes so `check:ipc` sees production callers for
 * `cmd_syntax_highlight`, `cmd_highlight_diff_files`, and
 * `cmd_syntax_highlight_batch`.
 */

import { invoke } from "../ipc/invoke";

/** UTF-16 span from `cmd_syntax_highlight` and batch highlight commands. */
export interface SyntaxHighlightSpan {
  start: number;
  end: number;
  kind: string;
}

/** Backwards-compatible alias for {@link SyntaxHighlightSpan}. */
export type TreeSitterSpan = SyntaxHighlightSpan;

/** Line-local UTF-16 spans returned by batch highlight commands. */
export interface HighlightedLine {
  line: number;
  spans: SyntaxHighlightSpan[];
}

/** One patch-fragment entry in `cmd_syntax_highlight_batch`. */
export interface BatchHighlightEntry {
  file_key: string;
  language_hint: string;
  code: string;
}

/** Per-file line-indexed spans returned by `cmd_syntax_highlight_batch`. */
export interface BatchHighlightResult {
  file_key: string;
  lines: HighlightedLine[];
}

/** One file in a local diff batch request (`cmd_highlight_diff_files`). */
export interface DiffFileHighlightRequest {
  file_key: string;
  file_path: string;
  old_file_path?: string;
  old_rev?: string;
  new_rev?: string;
  old_lines: number[];
  new_lines: number[];
  fallback_old_code?: string;
  fallback_new_code?: string;
}

/** Per-file old/new line spans returned by `cmd_highlight_diff_files`. */
export interface DiffFileHighlightResult {
  file_key: string;
  old_lines: HighlightedLine[];
  new_lines: HighlightedLine[];
  used_fallback: boolean;
}

export function syntaxHighlight(language: string, code: string): Promise<SyntaxHighlightSpan[]> {
  return invoke<SyntaxHighlightSpan[]>("cmd_syntax_highlight", { language, code });
}

export function highlightDiffFiles(
  repoPath: string,
  requests: DiffFileHighlightRequest[],
): Promise<DiffFileHighlightResult[]> {
  return invoke<DiffFileHighlightResult[]>("cmd_highlight_diff_files", { repoPath, requests });
}

export function syntaxHighlightBatch(
  entries: BatchHighlightEntry[],
): Promise<BatchHighlightResult[]> {
  return invoke<BatchHighlightResult[]>("cmd_syntax_highlight_batch", { entries });
}
