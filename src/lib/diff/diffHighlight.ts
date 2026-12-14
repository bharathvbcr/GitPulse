/**
 * Shared diff-highlighting coordinator for `DiffViewer.svelte` and
 * `UnifiedPatchView.svelte`.
 *
 * A unified diff interleaves removed (`del`), added (`add`), and unchanged
 * (`ctx`) lines. Highlighting each line in isolation breaks multi-line
 * constructs (block comments, template literals, raw strings) and cannot
 * reach the 100+ languages handled by Rust's `cmd_syntax_highlight`.
 *
 * This coordinator reconstructs the contiguous old-side (`del` + `ctx`) and
 * new-side (`add` + `ctx`) text buffers for a file, sends each side to
 * {@link highlightDocument} (which enforces `MAX_HIGHLIGHT_DOCUMENT_BYTES`),
 * maps the returned per-line `SyntaxToken[]` back onto the original diff line
 * indices, and caches results in a bounded LRU cache.
 */

import type { AsyncGuard } from "../async/guard";
import { detectLanguageHintFromPath, type SyntaxToken } from "../files/syntaxHighlight";
import { highlightDocument, MAX_HIGHLIGHT_CHARS, usesBackendHighlight } from "./highlight";

export type DiffHighlightLineKind = "add" | "del" | "ctx" | "other";

export interface DiffHighlightInputLine {
  kind: DiffHighlightLineKind;
  text: string;
}

export interface DiffSideBuffers {
  oldCode: string;
  newCode: string;
  /** Original input indices represented by each line of `oldCode`. */
  oldIndices: number[];
  /** Original input indices represented by each line of `newCode`. */
  newIndices: number[];
}

export type HighlightDocumentFn = (
  language: string | null | undefined,
  code: string,
) => Promise<SyntaxToken[][] | null>;

export interface DiffHighlightCoordinatorOptions {
  /** Maximum cached file highlight results before least-recently-used eviction. */
  maxEntries?: number;
  /** Injectable document highlighter for tests; defaults to {@link highlightDocument}. */
  highlight?: HighlightDocumentFn;
}

export interface DiffHighlightCoordinator {
  /** Synchronous LRU cache lookup so already-highlighted files paint without flicker. */
  getCached(
    filePath: string,
    lines: readonly DiffHighlightInputLine[],
  ): readonly (readonly SyntaxToken[] | undefined)[] | null;
  /** Highlights one file's diff lines asynchronously via Rust, with LRU caching and deduplication. */
  highlightFile(
    filePath: string,
    lines: readonly DiffHighlightInputLine[],
    options?: { guard?: AsyncGuard },
  ): Promise<readonly (readonly SyntaxToken[] | undefined)[] | null>;
  clear(): void;
  size(): number;
}

export const DEFAULT_DIFF_HIGHLIGHT_CACHE_ENTRIES = 64;

/**
 * Splits a file's diff lines into contiguous old-side (`del` + `ctx`) and
 * new-side (`add` + `ctx`) source buffers.
 *
 * Lines longer than `MAX_HIGHLIGHT_CHARS` are replaced with `""` in the
 * buffer so a single minified line cannot stall highlighting or blow the
 * document byte budget; those lines remain unhighlighted on map-back.
 */
export function buildDiffSideBuffers(lines: readonly DiffHighlightInputLine[]): DiffSideBuffers {
  const oldLines: string[] = [];
  const newLines: string[] = [];
  const oldIndices: number[] = [];
  const newIndices: number[] = [];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.kind === "del" || line.kind === "ctx") {
      oldIndices.push(i);
      oldLines.push(line.text.length <= MAX_HIGHLIGHT_CHARS ? line.text : "");
    }
    if (line.kind === "add" || line.kind === "ctx") {
      newIndices.push(i);
      newLines.push(line.text.length <= MAX_HIGHLIGHT_CHARS ? line.text : "");
    }
  }

  return {
    oldCode: oldLines.join("\n"),
    newCode: newLines.join("\n"),
    oldIndices,
    newIndices,
  };
}

function tokensReconstruct(tokens: readonly SyntaxToken[], expected: string): boolean {
  let offset = 0;
  for (const token of tokens) {
    const len = token.text.length;
    if (len === 0) continue;
    if (offset + len > expected.length) return false;
    if (!expected.startsWith(token.text, offset)) return false;
    offset += len;
  }
  return offset === expected.length;
}

/**
 * Maps old-side and new-side document highlight lines back onto original diff
 * line indices. `del` lines take old-side tokens, `add` lines take new-side
 * tokens, and `ctx` lines prefer new-side tokens with fallback to old-side.
 */
export function mapSideTokensToDiffLines(
  lines: readonly DiffHighlightInputLine[],
  buffers: DiffSideBuffers,
  oldLineTokens: readonly (readonly SyntaxToken[])[] | null,
  newLineTokens: readonly (readonly SyntaxToken[])[] | null,
): (SyntaxToken[] | undefined)[] | null {
  if (!oldLineTokens && !newLineTokens) return null;

  const mapped: (SyntaxToken[] | undefined)[] = new Array(lines.length);
  let assignedCount = 0;

  const assign = (lineIndex: number, candidate: readonly SyntaxToken[] | undefined) => {
    if (!candidate) return;
    const line = lines[lineIndex];
    if (!line || line.text.length > MAX_HIGHLIGHT_CHARS) return;
    if (line.text.length === 0) {
      if (mapped[lineIndex] === undefined) assignedCount += 1;
      mapped[lineIndex] = [];
      return;
    }
    if (!tokensReconstruct(candidate, line.text)) return;
    if (mapped[lineIndex] === undefined) assignedCount += 1;
    mapped[lineIndex] = [...candidate];
  };

  if (oldLineTokens) {
    for (let oldIdx = 0; oldIdx < buffers.oldIndices.length; oldIdx += 1) {
      if (oldIdx >= oldLineTokens.length) break;
      assign(buffers.oldIndices[oldIdx], oldLineTokens[oldIdx]);
    }
  }

  if (newLineTokens) {
    for (let newIdx = 0; newIdx < buffers.newIndices.length; newIdx += 1) {
      if (newIdx >= newLineTokens.length) break;
      assign(buffers.newIndices[newIdx], newLineTokens[newIdx]);
    }
  }

  return assignedCount > 0 ? mapped : null;
}

function makeCacheKey(hint: string, buffers: DiffSideBuffers): string {
  return `${hint}\u0000${buffers.oldCode}\u0000${buffers.newCode}`;
}

/** Creates a diff-highlighting coordinator with its own bounded LRU cache. */
export function createDiffHighlightCoordinator(
  options: DiffHighlightCoordinatorOptions = {},
): DiffHighlightCoordinator {
  const maxEntries = Math.max(1, Math.floor(options.maxEntries ?? DEFAULT_DIFF_HIGHLIGHT_CACHE_ENTRIES));
  const highlight = options.highlight ?? highlightDocument;
  const cache = new Map<string, (SyntaxToken[] | undefined)[]>();
  const inFlight = new Map<string, Promise<(SyntaxToken[] | undefined)[] | null>>();

  const touch = (key: string, value: (SyntaxToken[] | undefined)[]) => {
    cache.delete(key);
    cache.set(key, value);
  };

  const put = (key: string, value: (SyntaxToken[] | undefined)[]) => {
    if (cache.has(key)) {
      cache.delete(key);
    }
    cache.set(key, value);
    while (cache.size > maxEntries) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  };

  return {
    getCached(filePath, lines) {
      const hint = detectLanguageHintFromPath(filePath);
      if (!hint || !usesBackendHighlight(hint) || lines.length === 0) return null;
      const buffers = buildDiffSideBuffers(lines);
      if (buffers.oldCode.length === 0 && buffers.newCode.length === 0) return null;
      const key = makeCacheKey(hint, buffers);
      const hit = cache.get(key);
      if (!hit) return null;
      touch(key, hit);
      return hit;
    },

    async highlightFile(filePath, lines, requestOptions) {
      const guard = requestOptions?.guard;
      if (guard && !guard.isLive()) return null;

      const hint = detectLanguageHintFromPath(filePath);
      if (!hint || !usesBackendHighlight(hint) || lines.length === 0) return null;

      const buffers = buildDiffSideBuffers(lines);
      if (buffers.oldCode.length === 0 && buffers.newCode.length === 0) return null;

      const key = makeCacheKey(hint, buffers);
      const cached = cache.get(key);
      if (cached) {
        touch(key, cached);
        return cached;
      }

      let pending = inFlight.get(key);
      if (!pending) {
        pending = (async () => {
          let oldTokens: SyntaxToken[][] | null = null;
          let newTokens: SyntaxToken[][] | null = null;

          if (buffers.oldCode === buffers.newCode) {
            const shared = buffers.newCode.length > 0 ? await highlight(hint, buffers.newCode) : null;
            oldTokens = shared;
            newTokens = shared;
          } else {
            [oldTokens, newTokens] = await Promise.all([
              buffers.oldCode.length > 0 ? highlight(hint, buffers.oldCode) : Promise.resolve(null),
              buffers.newCode.length > 0 ? highlight(hint, buffers.newCode) : Promise.resolve(null),
            ]);
          }

          const mapped = mapSideTokensToDiffLines(lines, buffers, oldTokens, newTokens);
          if (mapped) {
            put(key, mapped);
          }
          return mapped;
        })().finally(() => {
          inFlight.delete(key);
        });
        inFlight.set(key, pending);
      }

      const result = await pending;
      if (guard && !guard.isLive()) return null;
      return result;
    },

    clear() {
      cache.clear();
      inFlight.clear();
    },

    size() {
      return cache.size;
    },
  };
}

/** Shared default coordinator reused across diff surfaces. */
export const diffHighlightCoordinator = createDiffHighlightCoordinator();
