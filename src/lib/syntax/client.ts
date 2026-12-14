/**
 * Thin client for Rust syntax highlighting (MarkDev Tree-sitter, deterministic
 * pure-Rust 29-family fallback lexer, and `syntect`).
 *
 * The owner of backend selection is `diff/highlight.ts`; this module owns
 * the IPC invokes so `check:ipc` sees production callers for
 * `cmd_syntax_highlight` and `cmd_syntax_highlight_batch`.
 */

import { invoke } from "../ipc/invoke";

/** UTF-16 span from `cmd_syntax_highlight` / `cmd_syntax_highlight_batch`. */
export interface TreeSitterSpan {
  start: number;
  end: number;
  kind: string;
}

/** One item sent to `cmd_syntax_highlight_batch`. */
export interface SyntaxHighlightBatchItem {
  id: string;
  filePath: string;
  code: string;
}

/** One item returned from `cmd_syntax_highlight_batch`. */
export interface SyntaxHighlightBatchResult {
  id: string;
  spans: TreeSitterSpan[];
}

export function syntaxHighlight(language: string, code: string): Promise<TreeSitterSpan[]> {
  return invoke<TreeSitterSpan[]>("cmd_syntax_highlight", { language, code });
}

export function syntaxHighlightBatch(
  items: readonly SyntaxHighlightBatchItem[],
): Promise<SyntaxHighlightBatchResult[]> {
  return invoke<SyntaxHighlightBatchResult[]>("cmd_syntax_highlight_batch", { items });
}
