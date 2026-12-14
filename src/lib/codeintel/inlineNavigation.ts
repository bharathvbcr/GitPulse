import { writable, type Readable } from "svelte/store";
import {
  cancelCodeintelQuery,
  getNeighbors,
  getSymbolPreview,
  newCodeintelCancelToken,
  searchSymbols,
  symbolsForFile,
} from "./client";
import type {
  CodeintelEdge,
  CodeintelFileSymbol,
  CodeintelNeighbors,
  CodeintelSymbolPreview,
} from "./types";

export interface ResolvedDefinition {
  symbolName: string;
  filePath: string;
  line: number;
  kind: string;
}

export interface SymbolIntelligenceEntry {
  symbol: CodeintelFileSymbol;
  callerCount: number;
  calleeCount: number;
  callersWalkIncomplete: boolean;
  calleesWalkIncomplete: boolean;
  sampleCallers: CodeintelEdge[];
  sampleCallees: CodeintelEdge[];
}

export interface FileSymbolIntelligence {
  available: boolean;
  headMatches: boolean;
  reason: string | null;
  entries: SymbolIntelligenceEntry[];
  byStartLine: ReadonlyMap<number, SymbolIntelligenceEntry>;
}

const IDENT_CHAR = /[A-Za-z0-9_$]/;
const IDENT_START = /[A-Za-z_$]/;

const IGNORED_KEYWORDS = new Set([
  "if",
  "else",
  "for",
  "while",
  "do",
  "switch",
  "case",
  "break",
  "continue",
  "return",
  "const",
  "let",
  "var",
  "function",
  "async",
  "await",
  "import",
  "export",
  "from",
  "default",
  "type",
  "interface",
  "class",
  "extends",
  "implements",
  "new",
  "true",
  "false",
  "null",
  "undefined",
  "void",
  "fn",
  "pub",
  "mut",
  "impl",
  "struct",
  "enum",
  "match",
  "use",
  "mod",
  "crate",
  "self",
  "super",
  "func",
  "package",
  "defer",
  "go",
  "def",
  "elif",
  "pass",
  "with",
  "as",
  "in",
  "not",
  "and",
  "or",
]);

/**
 * Extracts the identifier at a 1-based column (or 0-based index when
 * `zeroBased = true`) in `lineText`. Returns null on whitespace, punctuation,
 * numbers, or common language keywords.
 */
export function extractIdentifierAt(
  lineText: string,
  column: number,
  zeroBased = false,
): { name: string; startCol: number; endCol: number } | null {
  if (!lineText) return null;
  let idx = zeroBased ? column : column - 1;
  if (idx < 0) idx = 0;
  if (idx >= lineText.length) idx = lineText.length - 1;
  if (idx < 0) return null;

  if (!IDENT_CHAR.test(lineText[idx])) {
    if (idx > 0 && IDENT_CHAR.test(lineText[idx - 1])) {
      idx -= 1;
    } else {
      return null;
    }
  }

  let start = idx;
  while (start > 0 && IDENT_CHAR.test(lineText[start - 1])) start -= 1;
  let end = idx + 1;
  while (end < lineText.length && IDENT_CHAR.test(lineText[end])) end += 1;

  const candidate = lineText.slice(start, end);
  if (!candidate || !IDENT_START.test(candidate[0])) return null;
  if (candidate.length < 2 || IGNORED_KEYWORDS.has(candidate)) return null;
  return { name: candidate, startCol: start + 1, endCol: end };
}

/** Extracts candidate identifier from a line using a column or first non-keyword symbol. */
export function pickIdentifierOnLine(lineText: string, preferredCol = 1): string | null {
  const direct = extractIdentifierAt(lineText, preferredCol);
  if (direct) return direct.name;
  for (const match of lineText.matchAll(/[A-Za-z_$][A-Za-z0-9_$]{1,}/g)) {
    if (!IGNORED_KEYWORDS.has(match[0])) return match[0];
  }
  return null;
}

function symbolTail(name: string): string {
  const parts = name.split(/::|\./);
  return parts[parts.length - 1] ?? name;
}

function rankDefinitionMatch(
  candidateName: string,
  candidatePath: string,
  query: string,
  currentFilePath: string,
): number {
  let score = 0;
  if (candidateName === query) score += 100;
  else if (symbolTail(candidateName) === query) score += 70;
  else if (candidateName.toLowerCase() === query.toLowerCase()) score += 40;
  if (candidatePath === currentFilePath) score += 20;
  return score;
}

/**
 * Resolves Go-to-Definition for `symbolName` via DevMap `cmd_codeintel_search`,
 * refining a hit that carries no start line through the file's symbol list at
 * `targetRef` (defaulting to `"HEAD"` when omitted).
 */
export async function resolveSymbolDefinition(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
  targetRef?: string | null,
): Promise<ResolvedDefinition | null> {
  const query = symbolName.trim();
  if (!repoPath || !query) return null;

  const ref = targetRef?.trim() || undefined;
  const searchRes = await searchSymbols(repoPath, query, undefined, ref).catch(() => null);

  const candidates: Array<ResolvedDefinition & { score: number }> = [];

  if (searchRes?.available) {
    for (const hit of searchRes.items) {
      if (
        hit.symbol_name === query ||
        symbolTail(hit.symbol_name) === query ||
        hit.symbol_name.toLowerCase() === query.toLowerCase()
      ) {
        candidates.push({
          symbolName: hit.symbol_name,
          filePath: hit.file_path,
          line: Math.max(1, hit.span_start_line || 1),
          kind: hit.kind,
          score: rankDefinitionMatch(hit.symbol_name, hit.file_path, query, currentFilePath) + 10,
        });
      }
    }
  }

  if (candidates.length === 0) return null;
  candidates.sort((a, b) => b.score - a.score);
  const best = candidates[0];

  // A search hit with no start line takes its line from the file's symbols.
  if (best.line <= 1) {
    try {
      const fileSyms = await symbolsForFile(repoPath, best.filePath, ref ?? "HEAD");
      const matched = fileSyms.items.find(
        (item) =>
          item.symbol_name === best.symbolName ||
          item.qualified_name === best.symbolName ||
          symbolTail(item.symbol_name) === symbolTail(best.symbolName),
      );
      if (matched && matched.span_start_line >= 1) {
        return {
          symbolName: best.symbolName,
          filePath: best.filePath,
          line: matched.span_start_line,
          kind: matched.kind || best.kind,
        };
      }
    } catch {
      // Fall back to line 1 if file-symbol refinement fails.
    }
  }

  return {
    symbolName: best.symbolName,
    filePath: best.filePath,
    line: best.line,
    kind: best.kind,
  };
}

/** Required dwell delay before fetching a symbol hover preview. */
export const SYMBOL_HOVER_DELAY_MS = 250;
const SYMBOL_HOVER_CACHE_CAPACITY = 128;

export interface SymbolHoverTarget {
  repoPath: string;
  symbolName: string;
  currentFilePath?: string;
  targetRef?: string | null;
}

export type SymbolHoverState =
  | { state: "loading"; target: SymbolHoverTarget }
  | { state: "ready"; target: SymbolHoverTarget; preview: CodeintelSymbolPreview }
  | { state: "error"; target: SymbolHoverTarget; error: string };

export interface SymbolHoverDeps {
  fetchPreview?: (
    repoPath: string,
    symbol: string,
    options?: { currentFilePath?: string; headSha?: string | null; cancelToken?: string },
  ) => Promise<CodeintelSymbolPreview>;
  cancelQuery?: (cancelToken: string) => Promise<boolean>;
  mintCancelToken?: () => string;
  delayMs?: number;
  capacity?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface SymbolHoverController extends Readable<SymbolHoverState | null> {
  show(target: SymbolHoverTarget): void;
  hide(): void;
  reset(): void;
}

/**
 * Debounced, cancellable symbol hover preview controller (250 ms dwell delay).
 * Cancels superseded in-flight queries via `cmd_codeintel_cancel`.
 */
export function createSymbolHoverController(deps: SymbolHoverDeps = {}): SymbolHoverController {
  const fetchPreviewFn = deps.fetchPreview ?? getSymbolPreview;
  const cancelQueryFn = deps.cancelQuery ?? cancelCodeintelQuery;
  const mintToken = deps.mintCancelToken ?? newCodeintelCancelToken;
  const delayMs = deps.delayMs ?? SYMBOL_HOVER_DELAY_MS;
  const capacity = Math.max(1, deps.capacity ?? SYMBOL_HOVER_CACHE_CAPACITY);
  const setTimer = deps.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const { subscribe, set } = writable<SymbolHoverState | null>(null);
  const cache = new Map<string, CodeintelSymbolPreview>();
  let timer: unknown = null;
  let epoch = 0;
  let inflightToken: string | null = null;
  let currentKey: string | null = null;

  const keyOf = (t: SymbolHoverTarget) =>
    `${t.repoPath}\u0000${t.targetRef ?? ""}\u0000${t.currentFilePath ?? ""}\u0000${t.symbolName}`;

  function remember(key: string, preview: CodeintelSymbolPreview): void {
    cache.delete(key);
    cache.set(key, preview);
    while (cache.size > capacity) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }

  function cancelPending(): void {
    if (timer !== null) clearTimer(timer);
    timer = null;
    if (inflightToken !== null) {
      const token = inflightToken;
      inflightToken = null;
      void Promise.resolve(cancelQueryFn(token)).catch(() => {});
    }
  }

  return {
    subscribe,
    show(target) {
      const symbolName = target.symbolName.trim();
      if (!target.repoPath || !symbolName) return;
      const normalized: SymbolHoverTarget = {
        repoPath: target.repoPath,
        symbolName,
        currentFilePath: target.currentFilePath,
        targetRef: target.targetRef ?? null,
      };
      const key = keyOf(normalized);
      if (currentKey === key) return;
      cancelPending();
      const mine = ++epoch;
      currentKey = key;

      const cached = cache.get(key);
      if (cached) {
        set({ state: "ready", target: normalized, preview: cached });
        return;
      }

      set({ state: "loading", target: normalized });
      timer = setTimer(() => {
        timer = null;
        if (mine !== epoch || currentKey !== key) return;
        const cancelToken = mintToken();
        inflightToken = cancelToken;
        fetchPreviewFn(normalized.repoPath, normalized.symbolName, {
          currentFilePath: normalized.currentFilePath,
          headSha: normalized.targetRef,
          cancelToken,
        }).then(
          (preview) => {
            if (inflightToken === cancelToken) inflightToken = null;
            if (preview.available && preview.found) {
              remember(key, preview);
            }
            if (mine === epoch && currentKey === key) {
              set({ state: "ready", target: normalized, preview });
            }
          },
          (err: unknown) => {
            if (inflightToken === cancelToken) inflightToken = null;
            if (mine === epoch && currentKey === key) {
              const message = err instanceof Error ? err.message : String(err);
              set({ state: "error", target: normalized, error: message });
            }
          },
        );
      }, delayMs);
    },
    hide() {
      cancelPending();
      epoch += 1;
      currentKey = null;
      set(null);
    },
    reset() {
      cancelPending();
      epoch += 1;
      cache.clear();
      currentKey = null;
      set(null);
    },
  };
}

const MAX_OUTLINE_NEIGHBOR_TARGETS = 24;

/**
 * Loads file symbol outline and bounded caller/callee counts for symbols in
 * `filePath`.
 */
export async function loadFileSymbolIntelligence(
  repoPath: string,
  filePath: string,
  headSha = "HEAD",
): Promise<FileSymbolIntelligence> {
  const empty: FileSymbolIntelligence = {
    available: false,
    headMatches: false,
    reason: null,
    entries: [],
    byStartLine: new Map(),
  };
  if (!repoPath || !filePath) return empty;

  const page = await symbolsForFile(repoPath, filePath, headSha);
  if (!page.available) {
    return { ...empty, reason: page.reason ?? null };
  }

  const sorted = [...page.items].sort((a, b) => a.span_start_line - b.span_start_line);
  const targets = sorted
    .slice(0, MAX_OUTLINE_NEIGHBOR_TARGETS)
    .map((item) => item.qualified_name || item.symbol_name);

  let neighborsByTarget = new Map<string, CodeintelNeighbors>();
  if (targets.length > 0) {
    try {
      const neighborRows = await getNeighbors(repoPath, targets);
      neighborsByTarget = new Map(neighborRows.map((row) => [row.target, row]));
    } catch {
      neighborsByTarget = new Map();
    }
  }

  const byStartLine = new Map<number, SymbolIntelligenceEntry>();
  const entries: SymbolIntelligenceEntry[] = sorted.map((symbol) => {
    const neighbor =
      neighborsByTarget.get(symbol.qualified_name) ??
      neighborsByTarget.get(symbol.symbol_name);
    const entry: SymbolIntelligenceEntry = {
      symbol,
      callerCount: neighbor?.callers.total ?? 0,
      calleeCount: neighbor?.callees.total ?? 0,
      callersWalkIncomplete: Boolean(neighbor?.callers.walk_incomplete || neighbor?.callers.truncated),
      calleesWalkIncomplete: Boolean(neighbor?.callees.walk_incomplete || neighbor?.callees.truncated),
      sampleCallers: neighbor?.callers.items.slice(0, 5) ?? [],
      sampleCallees: neighbor?.callees.items.slice(0, 5) ?? [],
    };
    if (!byStartLine.has(symbol.span_start_line)) {
      byStartLine.set(symbol.span_start_line, entry);
    }
    return entry;
  });

  return {
    available: true,
    headMatches: page.head_matches,
    reason: page.reason ?? null,
    entries,
    byStartLine,
  };
}
