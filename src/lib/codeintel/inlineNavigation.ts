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
export type SymbolDefinitionResult =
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

/**
 * Extracts the exact identifier under a pointer event using
 * `document.caretPositionFromPoint` or `document.caretRangeFromPoint` and
 * passes the character offset to `extractIdentifierAt`.
 *
 * Returns `null` when the pointer lands on whitespace, punctuation, an ignored
 * keyword, or outside the clicked element's text node rather than falling back
 * to column 1.
 */
export function extractIdentifierFromPointerEvent(
  event: Pick<MouseEvent, "clientX" | "clientY" | "target" | "currentTarget">,
  doc: DocumentWithCaretApis | null = typeof document !== "undefined"
    ? (document as unknown as DocumentWithCaretApis)
    : null,
): { name: string; startCol: number; endCol: number } | null {
  if (!doc) return null;
  const hit = resolveCaretHit(doc, event.clientX, event.clientY);
  if (!hit) return null;

  // Text node (nodeType === 3) only; element nodes mean the caret landed on
  // container chrome or padding rather than code text.
  if (hit.node.nodeType !== 3) return null;

  const container = (event.currentTarget ?? event.target) as Node | null;
  if (container && typeof container.contains === "function" && !container.contains(hit.node)) {
    return null;
  }

  const text = hit.node.textContent ?? "";
  if (!text) return null;

  const { offset } = hit;
  // Caret APIs snap to the nearest character boundary: clicking the right half
  // of the last letter of `foo(` reports offset=3 (the `(`), while clicking the
  // left half of `(` also reports offset=3. Disambiguate using character bounds
  // when `createRange` is available so clicking punctuation returns null.
  if (offset < text.length && pointInsideCharRect(doc, hit.node, offset, event.clientX)) {
    return extractIdentifierAtCaret(text, offset, false);
  }
  if (offset > 0 && pointInsideCharRect(doc, hit.node, offset - 1, event.clientX)) {
    return extractIdentifierAtCaret(text, offset - 1, false);
  }
  return extractIdentifierAtCaret(text, offset, offset === text.length);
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
 * and returns a structured discriminated union preserving unavailability
 * reasons, `source_freshness`, `source_span`, and `source_unavailable_reason`.
 */
export async function resolveSymbolDefinitionDetailed(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
): Promise<SymbolDefinitionResult> {
  const query = symbolName.trim();
  if (!repoPath || !query) {
    return {
      status: "not_found",
      symbolName: query,
      sourceFreshness: unverifiedSourceFreshness("no repository or symbol query"),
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
      status: "unavailable",
      symbolName: query,
      reason,
      sourceFreshness: unverifiedSourceFreshness(reason),
    };
  }

  const sourceFreshness = searchRes.source_freshness ?? unverifiedSourceFreshness();

  if (!searchRes.available) {
    return {
      status: "unavailable",
      symbolName: query,
      reason: searchRes.reason?.trim() || "DevMap index is unavailable for this repository.",
      sourceFreshness,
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
      status: "not_found",
      symbolName: query,
      sourceFreshness,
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
        };
      }
    } catch {
      // Fall back to line 1 if file-symbol refinement fails.
    }
  }

  return {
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
