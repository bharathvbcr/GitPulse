import {
  getNeighbors,
  searchSymbols,
  symbolsForFile,
} from "./client";
import {
  unverifiedSourceFreshness,
  type CodeintelEdge,
  type CodeintelFileSymbol,
  type CodeintelNeighbors,
  type SourceFreshness,
} from "./types";

export interface ResolvedDefinition {
  symbolName: string;
  filePath: string;
  line: number;
  kind: string;
}

export type SymbolDefinitionStatus = "resolved" | "not_found" | "unavailable";

export type SymbolDefinitionResult =
  | {
      status: "resolved";
      definition: ResolvedDefinition;
      source_freshness: SourceFreshness;
      reason: string | null;
    }
  | {
      status: "not_found";
      symbolName: string;
      source_freshness: SourceFreshness;
      reason: string | null;
    }
  | {
      status: "unavailable";
      symbolName: string;
      source_freshness: SourceFreshness;
      reason: string;
    };

/**
 * Returns true when DevMap explicitly verified that the index is stale relative
 * to the working tree (`fresh === false`). `fresh === null` means unverified.
 */
export function isStaleSourceFreshness(freshness: SourceFreshness | null | undefined): boolean {
  return freshness?.fresh === false;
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

const SINGLE_IDENT_TOKEN = /^[A-Za-z_$][A-Za-z0-9_$]+$/;

interface CaretPositionLike {
  offsetNode: Node | null;
  offset: number;
}

interface DocumentWithCaret extends Document {
  caretPositionFromPoint?: (x: number, y: number) => CaretPositionLike | null;
  caretRangeFromPoint?: (x: number, y: number) => Range | null;
}

function caretPointFromEvent(
  event: Pick<MouseEvent, "clientX" | "clientY">,
  doc: DocumentWithCaret | null = typeof document !== "undefined" ? (document as DocumentWithCaret) : null,
): { node: Node; offset: number } | null {
  if (!doc) return null;
  if (typeof doc.caretPositionFromPoint === "function") {
    const pos = doc.caretPositionFromPoint(event.clientX, event.clientY);
    if (pos?.offsetNode) {
      return { node: pos.offsetNode, offset: pos.offset };
    }
  }
  if (typeof doc.caretRangeFromPoint === "function") {
    const range = doc.caretRangeFromPoint(event.clientX, event.clientY);
    if (range?.startContainer) {
      return { node: range.startContainer, offset: range.startOffset };
    }
  }
  return null;
}

function offsetWithinContainer(container: Node, targetNode: Node, targetOffset: number): number | null {
  if (targetNode === container) {
    if (targetNode.nodeType === 3) return targetOffset;
    let total = 0;
    const limit = Math.min(targetOffset, container.childNodes.length);
    for (let i = 0; i < limit; i += 1) {
      total += container.childNodes[i]?.textContent?.length ?? 0;
    }
    return total;
  }

  let total = 0;
  let found = false;
  const walk = (node: Node): void => {
    if (found) return;
    if (node === targetNode) {
      if (node.nodeType === 3) {
        total += targetOffset;
      } else {
        const limit = Math.min(targetOffset, node.childNodes.length);
        for (let i = 0; i < limit; i += 1) {
          total += node.childNodes[i]?.textContent?.length ?? 0;
        }
      }
      found = true;
      return;
    }
    if (node.nodeType === 3) {
      total += node.textContent?.length ?? 0;
      return;
    }
    for (let i = 0; i < node.childNodes.length; i += 1) {
      walk(node.childNodes[i]);
      if (found) return;
    }
  };
  walk(container);
  return found ? total : null;
}

/**
 * Extracts the exact identifier under the pointer coordinates of a MouseEvent
 * using `document.caretPositionFromPoint` or `document.caretRangeFromPoint`
 * combined with `extractIdentifierAt`.
 *
 * When a line container (e.g. `.gp-diff-text` or `[data-diff-line-text]`) wraps
 * multiple syntax or word-diff spans, the caret offset is projected onto the
 * full container text so identifiers split across spans still resolve cleanly.
 * Never falls back to column 1 of a multi-token line, so clicking keywords,
 * whitespace, or punctuation returns `null`.
 */
export function extractIdentifierFromPointerEvent(
  event: Pick<MouseEvent, "clientX" | "clientY" | "currentTarget" | "target">,
  fallbackTokenText?: string,
  doc: DocumentWithCaret | null = typeof document !== "undefined" ? (document as DocumentWithCaret) : null,
): { name: string; startCol: number; endCol: number } | null {
  const caret = caretPointFromEvent(event, doc);
  if (caret) {
    const isElement = (v: unknown): v is Element =>
      typeof Element !== "undefined" && v instanceof Element;
    const targetEl =
      (isElement(event.currentTarget) ? event.currentTarget : null) ??
      (isElement(event.target) ? event.target : null);
    const lineContainer =
      targetEl?.closest?.(".gp-diff-text, [data-diff-line-text]") ?? targetEl;

    if (lineContainer && lineContainer.contains(caret.node)) {
      const containerText = lineContainer.textContent ?? "";
      const offset = offsetWithinContainer(lineContainer, caret.node, caret.offset);
      if (offset !== null) {
        return extractIdentifierAt(containerText, offset, true);
      }
    }

    if (caret.node.nodeType === 3) {
      const text = caret.node.textContent ?? "";
      return extractIdentifierAt(text, caret.offset, true);
    }
    return null;
  }

  // Only allow a bare single-identifier token fallback when the host environment
  // has no caret-from-point API (e.g. non-layout DOM tests). Multi-token lines,
  // punctuation, and language keywords are rejected.
  const trimmed = fallbackTokenText?.trim() ?? "";
  if (trimmed && SINGLE_IDENT_TOKEN.test(trimmed)) {
    return extractIdentifierAt(trimmed, 1);
  }
  return null;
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
 * Resolves Go-to-Definition for `symbolName` via DevMap `cmd_codeintel_search`
 * and preserves the structured status (`resolved`, `not_found`, or
 * `unavailable`), backend `reason`, and `source_freshness` metadata so callers
 * can surface actionable build/refresh controls instead of generic toasts.
 */
export async function resolveSymbolDefinitionResult(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
): Promise<SymbolDefinitionResult> {
  const query = symbolName.trim();
  if (!repoPath || !query) {
    return {
      status: "not_found",
      symbolName: query,
      source_freshness: unverifiedSourceFreshness("no symbol query provided"),
      reason: null,
    };
  }

  let searchRes;
  try {
    searchRes = await searchSymbols(repoPath, query);
  } catch (err) {
    const reason = err instanceof Error && err.message ? err.message : "DevMap search request failed.";
    return {
      status: "unavailable",
      symbolName: query,
      source_freshness: unverifiedSourceFreshness(reason),
      reason,
    };
  }

  const sourceFreshness = searchRes.source_freshness ?? unverifiedSourceFreshness();

  if (!searchRes.available) {
    return {
      status: "unavailable",
      symbolName: query,
      source_freshness: sourceFreshness,
      reason: searchRes.reason?.trim() || "DevMap index is unavailable for this repository.",
    };
  }

  const candidates: Array<ResolvedDefinition & { score: number }> = [];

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

  if (candidates.length === 0) {
    return {
      status: "not_found",
      symbolName: query,
      source_freshness: sourceFreshness,
      reason: searchRes.reason ?? null,
    };
  }

  candidates.sort((a, b) => b.score - a.score);
  const best = candidates[0];

  // A search hit with no start line takes its line from the file's symbols.
  if (best.line <= 1) {
    try {
      const fileSyms = await symbolsForFile(repoPath, best.filePath, "HEAD");
      const matched = fileSyms.items.find(
        (item) =>
          item.symbol_name === best.symbolName ||
          item.qualified_name === best.symbolName ||
          symbolTail(item.symbol_name) === symbolTail(best.symbolName),
      );
      if (matched && matched.span_start_line >= 1) {
        return {
          status: "resolved",
          definition: {
            symbolName: best.symbolName,
            filePath: best.filePath,
            line: matched.span_start_line,
            kind: matched.kind || best.kind,
          },
          source_freshness: sourceFreshness,
          reason: searchRes.reason ?? null,
        };
      }
    } catch {
      // Fall back to line 1 if file-symbol refinement fails.
    }
  }

  return {
    status: "resolved",
    definition: {
      symbolName: best.symbolName,
      filePath: best.filePath,
      line: best.line,
      kind: best.kind,
    },
    source_freshness: sourceFreshness,
    reason: searchRes.reason ?? null,
  };
}

/**
 * Resolves Go-to-Definition for `symbolName` via DevMap `cmd_codeintel_search`,
 * refining a hit that carries no start line through the file's symbol list.
 */
export async function resolveSymbolDefinition(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
): Promise<ResolvedDefinition | null> {
  const result = await resolveSymbolDefinitionResult(repoPath, symbolName, currentFilePath);
  return result.status === "resolved" ? result.definition : null;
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
