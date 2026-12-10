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

export interface ResolvedSymbolPeek extends ResolvedDefinition {
  status: "resolved";
  endLine: number;
  sourceSpan: string;
  sourceUnavailableReason: string | null;
  sourceSpanOmittedBytes: number;
  sourceFreshness: SourceFreshness;
  overlayNote?: string;
}

export interface NotFoundSymbolPeek {
  status: "not_found";
  symbolName: string;
  sourceFreshness: SourceFreshness;
}

export interface UnavailableSymbolPeek {
  status: "unavailable";
  symbolName: string;
  reason: string;
  sourceFreshness: SourceFreshness;
}

/**
 * Discriminated result of resolving a symbol definition for inline diff peeks.
 * Preserves DevMap unavailability reasons, freshness verdicts, and source spans
 * so callers never collapse missing or stale indexes into a generic not-found toast.
 */
export type SymbolPeekResult =
  | ResolvedSymbolPeek
  | NotFoundSymbolPeek
  | UnavailableSymbolPeek;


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

/** Extracts candidate identifier from a line using a column or first non-keyword symbol. */
export function pickIdentifierOnLine(lineText: string, preferredCol = 1): string | null {
  const direct = extractIdentifierAt(lineText, preferredCol);
  if (direct) return direct.name;
  for (const match of lineText.matchAll(/[A-Za-z_$][A-Za-z0-9_$]{1,}/g)) {
    if (!IGNORED_KEYWORDS.has(match[0])) return match[0];
  }
  return null;
}

/**
 * Extracts the identifier strictly at a 0-based character `offset` inside a
 * text node without stepping back onto a neighbouring identifier when the
 * pointer landed on punctuation or whitespace.
 */
export function extractIdentifierAtCaret(
  text: string,
  offset: number,
  allowTrailingEdge = false,
): { name: string; startCol: number; endCol: number } | null {
  if (!text) return null;
  if (!Number.isInteger(offset) || offset < 0 || offset > text.length) return null;
  if (offset < text.length && IDENT_CHAR.test(text[offset])) {
    return extractIdentifierAt(text, offset, true);
  }
  if (allowTrailingEdge && offset > 0 && IDENT_CHAR.test(text[offset - 1])) {
    return extractIdentifierAt(text, offset - 1, true);
  }
  return null;
}

interface CaretPositionLike {
  offsetNode: Node | null;
  offset: number;
}

interface DocumentWithCaretApis {
  caretPositionFromPoint?: (x: number, y: number) => CaretPositionLike | null;
  caretRangeFromPoint?: (x: number, y: number) => Range | null;
  createRange?: () => Range;
}

function defaultCaretDocument(): DocumentWithCaretApis | null {
  return typeof document !== "undefined" ? (document as unknown as DocumentWithCaretApis) : null;
}

function resolveCaretHit(
  doc: DocumentWithCaretApis,
  x: number,
  y: number,
): { node: Node; offset: number } | null {
  if (typeof doc.caretPositionFromPoint === "function") {
    const pos = doc.caretPositionFromPoint(x, y);
    if (pos?.offsetNode) {
      return { node: pos.offsetNode, offset: pos.offset };
    }
  }
  if (typeof doc.caretRangeFromPoint === "function") {
    const range = doc.caretRangeFromPoint(x, y);
    if (range?.startContainer) {
      return { node: range.startContainer, offset: range.startOffset };
    }
  }
  return null;
}

function pointInsideCharRect(
  doc: DocumentWithCaretApis,
  node: Node,
  charIndex: number,
  x: number,
): boolean {
  if (typeof doc.createRange !== "function") return false;
  try {
    const range = doc.createRange();
    range.setStart(node, charIndex);
    range.setEnd(node, charIndex + 1);
    const rect = range.getBoundingClientRect();
    if (!rect || rect.width <= 0) return false;
    return x >= rect.left && x <= rect.right;
  } catch {
    return false;
  }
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

type PointerEventLike = Pick<MouseEvent, "clientX" | "clientY" | "currentTarget" | "target">;
type IdentifierHit = { name: string; startCol: number; endCol: number };

/**
 * Extracts the exact identifier under the pointer coordinates of a MouseEvent
 * using `document.caretPositionFromPoint` or `document.caretRangeFromPoint`.
 *
 * - Caret boundaries are disambiguated with character bounds (`createRange`)
 *   so clicking punctuation right after an identifier returns `null`.
 * - Hits outside the clicked element are rejected.
 * - When a line container (e.g. `.gp-diff-text` or `[data-diff-line-text]`)
 *   wraps multiple syntax or word-diff spans, the caret offset is projected
 *   onto the full container text so identifiers split across spans still
 *   resolve cleanly.
 * - Never falls back to column 1 of a multi-token line; a bare single
 *   identifier `fallbackTokenText` is only used when the host has no
 *   caret-from-point API (e.g. non-layout DOM tests).
 *
 * Call as `(event)`, `(event, doc)`, or `(event, fallbackTokenText, doc)`.
 */
export function extractIdentifierFromPointerEvent(
  event: PointerEventLike,
  doc?: DocumentWithCaretApis | Document | null,
): IdentifierHit | null;
export function extractIdentifierFromPointerEvent(
  event: PointerEventLike,
  fallbackTokenText: string | undefined,
  doc?: DocumentWithCaretApis | Document | null,
): IdentifierHit | null;
export function extractIdentifierFromPointerEvent(
  event: PointerEventLike,
  fallbackOrDoc?: string | DocumentWithCaretApis | Document | null,
  maybeDoc?: DocumentWithCaretApis | Document | null,
): IdentifierHit | null {
  let fallbackTokenText: string | undefined;
  let doc: DocumentWithCaretApis | null;
  if (typeof fallbackOrDoc === "string" || fallbackOrDoc === undefined) {
    fallbackTokenText = fallbackOrDoc;
    doc = maybeDoc === undefined ? defaultCaretDocument() : (maybeDoc as DocumentWithCaretApis | null);
  } else {
    doc = fallbackOrDoc as DocumentWithCaretApis | null;
  }

  const hit = doc ? resolveCaretHit(doc, event.clientX, event.clientY) : null;
  if (!hit || !doc) {
    // Only allow a bare single-identifier token fallback when the host environment
    // has no caret-from-point API. Multi-token lines, punctuation, and language
    // keywords are rejected.
    const trimmed = fallbackTokenText?.trim() ?? "";
    if (trimmed && SINGLE_IDENT_TOKEN.test(trimmed)) {
      return extractIdentifierAt(trimmed, 1);
    }
    return null;
  }

  const container = (event.currentTarget ?? event.target) as Node | null;
  if (container && typeof container.contains === "function" && !container.contains(hit.node)) {
    return null;
  }

  // Caret APIs snap to the nearest character boundary: clicking the right half
  // of the last letter of `foo(` reports offset=3 (the `(`), while clicking the
  // left half of `(` also reports offset=3. Disambiguate using character bounds
  // when `createRange` is available so clicking punctuation returns null.
  let charIndex = hit.offset;
  let allowTrailingEdge = false;
  if (hit.node.nodeType === 3) {
    const nodeText = hit.node.textContent ?? "";
    if (hit.offset < nodeText.length && pointInsideCharRect(doc, hit.node, hit.offset, event.clientX)) {
      charIndex = hit.offset;
    } else if (hit.offset > 0 && pointInsideCharRect(doc, hit.node, hit.offset - 1, event.clientX)) {
      charIndex = hit.offset - 1;
    } else {
      allowTrailingEdge = hit.offset === nodeText.length;
    }
  }

  const isElement = (v: unknown): v is Element =>
    typeof Element !== "undefined" && v instanceof Element;
  const targetEl =
    (isElement(event.currentTarget) ? event.currentTarget : null) ??
    (isElement(event.target) ? event.target : null);
  const lineContainer = targetEl?.closest?.(".gp-diff-text, [data-diff-line-text]") ?? targetEl;

  if (lineContainer && lineContainer.contains(hit.node)) {
    const containerText = lineContainer.textContent ?? "";
    const offset = offsetWithinContainer(lineContainer, hit.node, charIndex);
    if (offset !== null) {
      return extractIdentifierAtCaret(containerText, offset, allowTrailingEdge);
    }
  }

  // Text node (nodeType === 3) only; element nodes outside a line container
  // mean the caret landed on container chrome or padding rather than code text.
  if (hit.node.nodeType !== 3) return null;
  const text = hit.node.textContent ?? "";
  if (!text) return null;
  return extractIdentifierAtCaret(text, charIndex, allowTrailingEdge);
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
 * Shared DevMap lookup behind both structured resolvers. Returns the detailed
 * peek result plus the search envelope's `reason`, so each public projection
 * keeps the metadata its callers rely on.
 */
async function resolveSymbolDefinitionCore(
  repoPath: string,
  symbolName: string,
  currentFilePath: string,
): Promise<{ result: SymbolPeekResult; searchReason: string | null }> {
  const query = symbolName.trim();
  if (!repoPath || !query) {
    return {
      result: {
        status: "not_found",
        symbolName: query,
        sourceFreshness: unverifiedSourceFreshness("no repository or symbol query"),
      },
      searchReason: null,
    };
  }

  let searchRes;
  try {
    searchRes = await searchSymbols(repoPath, query);
  } catch (err) {
    const reason =
      err instanceof Error && err.message.trim()
        ? err.message.trim()
        : "DevMap symbol search failed.";
    return {
      result: {
        status: "unavailable",
        symbolName: query,
        reason,
        sourceFreshness: unverifiedSourceFreshness(reason),
      },
      searchReason: reason,
    };
  }

  const sourceFreshness = searchRes.source_freshness ?? unverifiedSourceFreshness();
  const searchReason = searchRes.reason ?? null;

  if (!searchRes.available) {
    return {
      result: {
        status: "unavailable",
        symbolName: query,
        reason: searchRes.reason?.trim() || "DevMap index is unavailable for this repository.",
        sourceFreshness,
      },
      searchReason,
    };
  }

  const candidates: Array<{
    symbolName: string;
    filePath: string;
    line: number;
    endLine: number;
    kind: string;
    sourceSpan: string;
    sourceUnavailableReason: string | null;
    sourceSpanOmittedBytes: number;
    score: number;
  }> = [];

  for (const hit of searchRes.items) {
    if (
      hit.symbol_name === query ||
      symbolTail(hit.symbol_name) === query ||
      hit.symbol_name.toLowerCase() === query.toLowerCase()
    ) {
      const startLine = Math.max(1, hit.span_start_line || 1);
      const endLine = Math.max(startLine, hit.span_end_line || startLine);
      candidates.push({
        symbolName: hit.symbol_name,
        filePath: hit.file_path,
        line: startLine,
        endLine,
        kind: hit.kind,
        sourceSpan: hit.source_span ?? "",
        sourceUnavailableReason: hit.source_unavailable_reason ?? null,
        sourceSpanOmittedBytes: hit.source_span_omitted_bytes ?? 0,
        score: rankDefinitionMatch(hit.symbol_name, hit.file_path, query, currentFilePath) + 10,
      });
    }
  }

  if (candidates.length === 0) {
    return {
      result: {
        status: "not_found",
        symbolName: query,
        sourceFreshness,
      },
      searchReason,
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
          result: {
            status: "resolved",
            symbolName: best.symbolName,
            filePath: best.filePath,
            line: matched.span_start_line,
            endLine: Math.max(matched.span_start_line, matched.span_end_line || matched.span_start_line),
            kind: matched.kind || best.kind,
            sourceSpan: best.sourceSpan,
            sourceUnavailableReason: best.sourceUnavailableReason,
            sourceSpanOmittedBytes: best.sourceSpanOmittedBytes,
            sourceFreshness,
            ...(searchRes.overlay_note ? { overlayNote: searchRes.overlay_note } : {}),
          },
          searchReason,
        };
      }
    } catch {
      // Fall back to line 1 if file-symbol refinement fails.
    }
  }

  return {
    result: {
      status: "resolved",
      symbolName: best.symbolName,
      filePath: best.filePath,
      line: best.line,
      endLine: best.endLine,
      kind: best.kind,
      sourceSpan: best.sourceSpan,
      sourceUnavailableReason: best.sourceUnavailableReason,
      sourceSpanOmittedBytes: best.sourceSpanOmittedBytes,
      sourceFreshness,
      ...(searchRes.overlay_note ? { overlayNote: searchRes.overlay_note } : {}),
    },
    searchReason,
  };
}

/**
 * Resolves Go-to-Definition for `symbolName` via DevMap `cmd_codeintel_search`
 * and returns a structured discriminated union preserving unavailability
 * reasons, `source_freshness`, `source_span`, and `source_unavailable_reason`.
 */
export async function resolveSymbolDefinitionDetailed(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
): Promise<SymbolPeekResult> {
  return (await resolveSymbolDefinitionCore(repoPath, symbolName, currentFilePath)).result;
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
  const { result, searchReason } = await resolveSymbolDefinitionCore(repoPath, symbolName, currentFilePath);
  switch (result.status) {
    case "resolved":
      return {
        status: "resolved",
        definition: {
          symbolName: result.symbolName,
          filePath: result.filePath,
          line: result.line,
          kind: result.kind,
        },
        source_freshness: result.sourceFreshness,
        reason: searchReason,
      };
    case "not_found":
      return {
        status: "not_found",
        symbolName: result.symbolName,
        source_freshness: result.sourceFreshness,
        reason: searchReason,
      };
    case "unavailable":
      return {
        status: "unavailable",
        symbolName: result.symbolName,
        source_freshness: result.sourceFreshness,
        reason: result.reason,
      };
  }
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
  const result = await resolveSymbolDefinitionDetailed(repoPath, symbolName, currentFilePath);
  if (result.status !== "resolved") return null;
  return {
    symbolName: result.symbolName,
    filePath: result.filePath,
    line: result.line,
    kind: result.kind,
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
