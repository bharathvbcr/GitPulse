import {
  getNeighbors,
  searchSymbols,
  symbolsForFile,
} from "./client";
import type {
  CodeintelEdge,
  CodeintelFileSymbol,
  CodeintelNeighbors,
} from "./types";

export interface ResolvedDefinition {
  symbolName: string;
  filePath: string;
  line: number;
  kind: string;
}

export interface ResolveSymbolOptions {
  /** Revision OID of the viewed diff/file to verify against DevMap `head_matches`. */
  headOid?: string | null;
  /** True when navigating from a remote diff (e.g., GitHub PR) backed by the local DevMap index. */
  isRemote?: boolean;
}

export type SymbolDefinitionOutcome =
  | {
      status: "found";
      definition: ResolvedDefinition;
      stale: boolean;
      staleReason: string | null;
      headMatches: boolean | null;
      usedLocalIndexForRemote: boolean;
    }
  | {
      status: "not_found";
      stale: boolean;
      staleReason: string | null;
      headMatches: boolean | null;
      usedLocalIndexForRemote: boolean;
    }
  | {
      status: "unavailable";
      reason: string;
    };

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
 * verifying `available`, `source_freshness`, and `head_matches` against
 * `options.headOid` so callers can distinguish between not found, unavailable
 * index, stale index, and remote-using-local-index jumps.
 */
export async function resolveSymbolDefinitionWithStatus(
  repoPath: string,
  symbolName: string,
  currentFilePath = "",
  options: ResolveSymbolOptions = {},
): Promise<SymbolDefinitionOutcome> {
  const query = symbolName.trim();
  const usedLocalIndexForRemote = Boolean(options.isRemote);
  if (!repoPath || !query) {
    return {
      status: "not_found",
      stale: false,
      staleReason: null,
      headMatches: null,
      usedLocalIndexForRemote,
    };
  }

  let searchRes;
  try {
    searchRes = await searchSymbols(repoPath, query);
  } catch (err) {
    return {
      status: "unavailable",
      reason: err instanceof Error ? err.message : "DevMap search failed.",
    };
  }

  if (!searchRes || !searchRes.available) {
    return {
      status: "unavailable",
      reason: searchRes?.reason?.trim() || "DevMap index is not built for this repository.",
    };
  }

  let stale = searchRes.source_freshness?.fresh === false;
  let staleReason: string | null = stale
    ? (searchRes.source_freshness?.reason?.trim() || "DevMap index is stale relative to the working tree.")
    : null;
  let headMatches: boolean | null = null;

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

  const targetHead = options.headOid?.trim() || null;

  if (candidates.length === 0) {
    if (targetHead && currentFilePath) {
      try {
        const fileSyms = await symbolsForFile(repoPath, currentFilePath, targetHead);
        if (!fileSyms.available) {
          return {
            status: "unavailable",
            reason: fileSyms.reason?.trim() || "DevMap index is not available for this file.",
          };
        }
        headMatches = fileSyms.head_matches;
        if (!fileSyms.head_matches) {
          stale = true;
          staleReason =
            fileSyms.reason?.trim() ||
            `Local DevMap index does not match revision ${targetHead.slice(0, 8)}.`;
        }
      } catch {
        // Keep search-level freshness verdict when per-file head check fails.
      }
    }
    return {
      status: "not_found",
      stale,
      staleReason,
      headMatches,
      usedLocalIndexForRemote,
    };
  }

  candidates.sort((a, b) => b.score - a.score);
  const best = candidates[0];
  let resolvedLine = best.line;
  let resolvedKind = best.kind;

  // Refine missing start lines or verify head_matches against the provider's headOid.
  if (best.line <= 1 || targetHead) {
    try {
      const fileSyms = await symbolsForFile(repoPath, best.filePath, targetHead ?? "HEAD");
      if (fileSyms && fileSyms.available) {
        headMatches = fileSyms.head_matches;
        if (targetHead && !fileSyms.head_matches) {
          stale = true;
          staleReason =
            fileSyms.reason?.trim() ||
            `Local DevMap index does not match revision ${targetHead.slice(0, 8)}.`;
        }
        if (best.line <= 1) {
          const matched = fileSyms.items.find(
            (item) =>
              item.symbol_name === best.symbolName ||
              item.qualified_name === best.symbolName ||
              symbolTail(item.symbol_name) === symbolTail(best.symbolName),
          );
          if (matched && matched.span_start_line >= 1) {
            resolvedLine = matched.span_start_line;
            resolvedKind = matched.kind || best.kind;
          }
        }
      } else if (fileSyms && !fileSyms.available && targetHead) {
        headMatches = false;
        stale = true;
        staleReason = fileSyms.reason?.trim() || "DevMap index is unavailable for this revision.";
      }
    } catch {
      // Fall back to line 1 / search-level freshness if file-symbol check fails.
    }
  }

  return {
    status: "found",
    definition: {
      symbolName: best.symbolName,
      filePath: best.filePath,
      line: resolvedLine,
      kind: resolvedKind,
    },
    stale,
    staleReason,
    headMatches,
    usedLocalIndexForRemote,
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
  options?: ResolveSymbolOptions,
): Promise<ResolvedDefinition | null> {
  const outcome = await resolveSymbolDefinitionWithStatus(
    repoPath,
    symbolName,
    currentFilePath,
    options,
  );
  return outcome.status === "found" ? outcome.definition : null;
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
