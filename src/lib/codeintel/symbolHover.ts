/**
 * Debounced, LRU-cached, epoch-guarded DevMap symbol hover and in-place
 * definition peek controller.
 *
 * Modeled on `createCommitHover` (`src/lib/diff/commitHover.ts`):
 * - Debounced (`SYMBOL_HOVER_DELAY_MS = 250`) so fast pointer sweeps over diff
 *   tokens never trigger DevMap IPC reads.
 * - LRU-cached per `(repoPath, targetRef, currentFilePath, symbolName)`.
 * - Failed or unavailable reads are never cached so the next hover retries.
 * - Epoch-guarded so late responses from previous tokens or refs are dropped.
 * - Supports both unpinned hover cards (`show`) and pinned definition peek
 *   popovers (`peek`), where `hide()` only dismisses unpinned hover cards and
 *   `close()` dismisses either.
 */
import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { formatError } from "../ui/formatError";
import { getNeighbors, searchSymbols, symbolsForFile } from "./client";
import type {
  CodeintelEdge,
  CodeintelFileSymbols,
  CodeintelNeighbors,
  CodeintelResponse,
  CodeintelSymbolHit,
} from "./types";

/** Minimum pointer dwell before a DevMap symbol hover query fires. */
export const SYMBOL_HOVER_DELAY_MS = 250;
/** Maximum cached symbol hover entries before oldest-first eviction. */
export const SYMBOL_HOVER_CACHE_CAPACITY = 200;
/** Maximum lines shown in a fallback or source_span snippet. */
export const SYMBOL_SNIPPET_MAX_LINES = 14;
/** Maximum characters shown in a snippet. */
export const SYMBOL_SNIPPET_MAX_CHARS = 1800;

export interface SymbolHoverAnchor {
  x: number;
  y: number;
  width?: number;
  height?: number;
}

export interface SymbolHoverRequest {
  repoPath: string;
  symbolName: string;
  currentFilePath: string;
  targetRef: string;
  anchor: SymbolHoverAnchor;
}

export interface SymbolHoverData {
  symbolName: string;
  qualifiedName: string;
  kind: string;
  filePath: string;
  startLine: number;
  endLine: number;
  snippet: string;
  snippetTruncated: boolean;
  callerCount: number;
  calleeCount: number;
  callersIncomplete: boolean;
  calleesIncomplete: boolean;
  sampleCallers: CodeintelEdge[];
  sampleCallees: CodeintelEdge[];
  /** `false` when DevMap's indexed head does not match `requestedRef`. */
  headMatches: boolean | null;
  requestedRef: string;
  indexedHeadSha: string | null;
}

export type SymbolHoverResult =
  | { status: "loading" }
  | { status: "ready"; data: SymbolHoverData }
  | { status: "not_found"; symbolName: string }
  | { status: "unavailable"; reason: string }
  | { status: "error"; error: string };

export interface SymbolHoverState {
  repoPath: string;
  symbolName: string;
  currentFilePath: string;
  targetRef: string;
  anchor: SymbolHoverAnchor;
  pinned: boolean;
  result: SymbolHoverResult;
}

export interface SymbolHoverDeps {
  searchSymbols?: (repoPath: string, query: string) => Promise<CodeintelResponse<CodeintelSymbolHit>>;
  symbolsForFile?: (repoPath: string, filePath: string, headSha: string) => Promise<CodeintelFileSymbols>;
  getNeighbors?: (repoPath: string, targets: string[]) => Promise<CodeintelNeighbors[]>;
  readFileContent?: (repoPath: string, filePath: string, commitId: string | null) => Promise<string>;
  delayMs?: number;
  capacity?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface SymbolHoverController extends Readable<SymbolHoverState | null> {
  /** Debounced hover preview for a symbol token. Ignored while a peek is pinned. */
  show(request: SymbolHoverRequest): void;
  /** Immediate pinned definition peek (`Cmd/Ctrl+Click`, `F12`, `gd`). */
  peek(request: SymbolHoverRequest): Promise<SymbolHoverResult>;
  /** Dismisses an unpinned hover card and cancels any pending dwell timer. */
  hide(): void;
  /** Dismisses both hover cards and pinned peek popovers and cancels any timer. */
  close(): void;
  /** Clears the LRU cache and cancels pending timers (repo switch / index revision change). */
  reset(): void;
}

function symbolTail(name: string): string {
  const parts = name.split(/::|\./);
  return parts[parts.length - 1] ?? name;
}

function rankHit(hit: CodeintelSymbolHit, query: string, currentFilePath: string): number {
  let score = 0;
  if (hit.symbol_name === query) score += 100;
  else if (symbolTail(hit.symbol_name) === query) score += 70;
  else if (hit.symbol_name.toLowerCase() === query.toLowerCase()) score += 40;
  if (hit.file_path === currentFilePath) score += 20;
  return score + (Number.isFinite(hit.score) ? Math.min(10, Math.max(0, hit.score / 100)) : 0);
}

export function boundSnippet(raw: string): { snippet: string; truncated: boolean } {
  const normalized = raw.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  let truncated = false;
  let kept = lines;
  if (lines.length > SYMBOL_SNIPPET_MAX_LINES) {
    kept = lines.slice(0, SYMBOL_SNIPPET_MAX_LINES);
    truncated = true;
  }
  let text = kept.join("\n");
  if (text.length > SYMBOL_SNIPPET_MAX_CHARS) {
    text = text.slice(0, SYMBOL_SNIPPET_MAX_CHARS);
    truncated = true;
  }
  return { snippet: text, truncated };
}

export function extractFileSnippet(
  fileContent: string,
  startLine: number,
  endLine: number,
): { snippet: string; truncated: boolean } {
  const lines = fileContent.replace(/\r\n/g, "\n").split("\n");
  const startIdx = Math.max(0, startLine - 1);
  const desiredEnd = Math.max(startLine, endLine || startLine + SYMBOL_SNIPPET_MAX_LINES - 1);
  const cappedEndIdx = Math.min(lines.length, startIdx + SYMBOL_SNIPPET_MAX_LINES, desiredEnd);
  const slice = lines.slice(startIdx, Math.max(startIdx + 1, cappedEndIdx)).join("\n");
  const bounded = boundSnippet(slice);
  return {
    snippet: bounded.snippet,
    truncated: bounded.truncated || desiredEnd - startLine + 1 > SYMBOL_SNIPPET_MAX_LINES,
  };
}

function defaultReadFileContent(
  repoPath: string,
  filePath: string,
  commitId: string | null,
): Promise<string> {
  return invoke<string>("cmd_get_file_content", {
    repoPath,
    filePath,
    commitId,
  });
}

export function createSymbolHover(deps: SymbolHoverDeps = {}): SymbolHoverController {
  const doSearch = deps.searchSymbols ?? searchSymbols;
  const doSymbolsForFile = deps.symbolsForFile ?? symbolsForFile;
  const doGetNeighbors = deps.getNeighbors ?? getNeighbors;
  const doReadFileContent = deps.readFileContent ?? defaultReadFileContent;
  const delayMs = Math.max(SYMBOL_HOVER_DELAY_MS, deps.delayMs ?? SYMBOL_HOVER_DELAY_MS);
  const capacity = Math.max(1, deps.capacity ?? SYMBOL_HOVER_CACHE_CAPACITY);
  const setTimer = deps.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const { subscribe, set } = writable<SymbolHoverState | null>(null);
  const cache = new Map<string, SymbolHoverData>();
  let timer: unknown = null;
  let epoch = 0;
  let current: SymbolHoverState | null = null;

  const keyOf = (repoPath: string, targetRef: string, currentFilePath: string, symbolName: string) =>
    `${repoPath}\u0000${targetRef}\u0000${currentFilePath}\u0000${symbolName}`;

  function cancelTimer(): void {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
  }

  function remember(key: string, data: SymbolHoverData): void {
    cache.delete(key);
    cache.set(key, data);
    while (cache.size > capacity) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }

  function publish(next: SymbolHoverState | null): void {
    current = next;
    set(next);
  }

  async function resolveHoverData(request: SymbolHoverRequest): Promise<SymbolHoverResult> {
    const query = request.symbolName.trim();
    const ref = request.targetRef.trim() || "HEAD";
    if (!request.repoPath || !query) {
      return { status: "not_found", symbolName: query };
    }

    let searchRes: CodeintelResponse<CodeintelSymbolHit>;
    try {
      searchRes = await doSearch(request.repoPath, query);
    } catch (error) {
      return { status: "error", error: formatError(error) };
    }

    if (!searchRes.available) {
      return {
        status: "unavailable",
        reason: searchRes.reason?.trim() || "DevMap index is unavailable for this repository.",
      };
    }

    const matchingHits = searchRes.items.filter(
      (hit) =>
        hit.symbol_name === query ||
        symbolTail(hit.symbol_name) === query ||
        hit.symbol_name.toLowerCase() === query.toLowerCase(),
    );

    if (matchingHits.length === 0) {
      return { status: "not_found", symbolName: query };
    }

    matchingHits.sort(
      (a, b) => rankHit(b, query, request.currentFilePath) - rankHit(a, query, request.currentFilePath),
    );
    const best = matchingHits[0];

    let startLine = Math.max(1, best.span_start_line || 1);
    let endLine = Math.max(startLine, best.span_end_line || startLine);
    let kind = best.kind || "symbol";
    let qualifiedName = best.symbol_name;
    let headMatches: boolean | null = null;
    let indexedHeadSha: string | null = null;

    try {
      const fileSyms = await doSymbolsForFile(request.repoPath, best.file_path, ref);
      if (fileSyms.available) {
        headMatches = fileSyms.head_matches;
        indexedHeadSha = fileSyms.generation_head_sha ?? null;
        const matched = fileSyms.items.find(
          (item) =>
            item.symbol_name === best.symbol_name ||
            item.qualified_name === best.symbol_name ||
            symbolTail(item.symbol_name) === symbolTail(best.symbol_name),
        );
        if (matched) {
          if (best.span_start_line <= 1 && matched.span_start_line >= 1) {
            startLine = matched.span_start_line;
          }
          if (matched.span_end_line >= startLine) {
            endLine = matched.span_end_line;
          }
          if (matched.qualified_name) {
            qualifiedName = matched.qualified_name;
          }
          if (matched.kind) {
            kind = matched.kind;
          }
        }
      }
    } catch {
      // Best-effort: keep search hit span and unknown head match state.
    }

    let callerCount = 0;
    let calleeCount = 0;
    let callersIncomplete = false;
    let calleesIncomplete = false;
    let sampleCallers: CodeintelEdge[] = [];
    let sampleCallees: CodeintelEdge[] = [];

    try {
      const neighborRows = await doGetNeighbors(request.repoPath, [qualifiedName || best.symbol_name]);
      const row =
        neighborRows.find((r) => r.target === qualifiedName) ??
        neighborRows.find((r) => r.target === best.symbol_name) ??
        neighborRows[0];
      if (row) {
        callerCount = row.callers.total;
        calleeCount = row.callees.total;
        callersIncomplete = Boolean(row.callers.walk_incomplete || row.callers.truncated);
        calleesIncomplete = Boolean(row.callees.walk_incomplete || row.callees.truncated);
        sampleCallers = row.callers.items.slice(0, 5);
        sampleCallees = row.callees.items.slice(0, 5);
      }
    } catch {
      // Best-effort: neighbor counts degrade to 0.
    }

    let snippet = "";
    let snippetTruncated = false;

    if (best.source_span && best.source_span.trim().length > 0) {
      const bounded = boundSnippet(best.source_span);
      snippet = bounded.snippet;
      snippetTruncated = bounded.truncated || Boolean(best.source_span_omitted_bytes);
    } else {
      try {
        const commitId = ref === "HEAD" ? null : ref;
        const content = await doReadFileContent(request.repoPath, best.file_path, commitId);
        const extracted = extractFileSnippet(content, startLine, endLine);
        snippet = extracted.snippet;
        snippetTruncated = extracted.truncated;
      } catch {
        // Fallback snippet is optional; header + location still render cleanly.
      }
    }

    return {
      status: "ready",
      data: {
        symbolName: best.symbol_name,
        qualifiedName,
        kind,
        filePath: best.file_path,
        startLine,
        endLine,
        snippet,
        snippetTruncated,
        callerCount,
        calleeCount,
        callersIncomplete,
        calleesIncomplete,
        sampleCallers,
        sampleCallees,
        headMatches,
        requestedRef: ref,
        indexedHeadSha,
      },
    };
  }

  return {
    subscribe,
    show(request) {
      // Do not disturb a pinned peek popover while hovering other tokens.
      if (current?.pinned) return;
      const ref = request.targetRef.trim() || "HEAD";
      const key = keyOf(request.repoPath, ref, request.currentFilePath, request.symbolName);
      if (
        current &&
        !current.pinned &&
        current.repoPath === request.repoPath &&
        current.targetRef === ref &&
        current.currentFilePath === request.currentFilePath &&
        current.symbolName === request.symbolName
      ) {
        return;
      }

      cancelTimer();
      const mine = ++epoch;
      const cached = cache.get(key);
      if (cached) {
        // Refresh LRU order on cache hit.
        remember(key, cached);
        publish({
          ...request,
          targetRef: ref,
          pinned: false,
          result: { status: "ready", data: cached },
        });
        return;
      }

      // Wait for the dwell delay before firing any DevMap read or showing a card.
      timer = setTimer(() => {
        timer = null;
        if (mine !== epoch || current?.pinned) return;
        publish({
          ...request,
          targetRef: ref,
          pinned: false,
          result: { status: "loading" },
        });
        void resolveHoverData({ ...request, targetRef: ref }).then((result) => {
          if (result.status === "ready") {
            remember(key, result.data);
          }
          if (mine !== epoch || current?.pinned) return;
          publish({
            ...request,
            targetRef: ref,
            pinned: false,
            result,
          });
        });
      }, delayMs);
    },

    async peek(request) {
      cancelTimer();
      const mine = ++epoch;
      const ref = request.targetRef.trim() || "HEAD";
      const key = keyOf(request.repoPath, ref, request.currentFilePath, request.symbolName);
      const cached = cache.get(key);
      if (cached) {
        remember(key, cached);
        const ready: SymbolHoverResult = { status: "ready", data: cached };
        publish({
          ...request,
          targetRef: ref,
          pinned: true,
          result: ready,
        });
        return ready;
      }

      publish({
        ...request,
        targetRef: ref,
        pinned: true,
        result: { status: "loading" },
      });

      const result = await resolveHoverData({ ...request, targetRef: ref });
      if (result.status === "ready") {
        remember(key, result.data);
      }
      if (mine === epoch) {
        publish({
          ...request,
          targetRef: ref,
          pinned: true,
          result,
        });
      }
      return result;
    },

    hide() {
      cancelTimer();
      if (current?.pinned) return;
      epoch += 1;
      publish(null);
    },

    close() {
      cancelTimer();
      epoch += 1;
      publish(null);
    },

    reset() {
      cancelTimer();
      epoch += 1;
      cache.clear();
      publish(null);
    },
  };
}
