// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Quote-aware parser and lossless updater for pushdown commit-graph filter
 * tokens (`no-merges`, `first-parent`, `since:`, `until:`, `grep:`,
 * `grep-regex`, `grep-case`, `invert-grep`, `-S:`, and `-G:`).
 *
 * Unrelated tokens (`author:`, `path:`, `sha:`, `type:`, `date:`, and free
 * text) keep their exact original spelling and quoting across edits.
 */

export type GraphFilterFlag =
  | "no-merges"
  | "first-parent"
  | "grep-regex"
  | "grep-case"
  | "invert-grep";

export type GraphFilterValuePrefix =
  | "since:"
  | "until:"
  | "grep:"
  | "-S:"
  | "-G:";

export type PickaxeMode = "string" | "regex";

export interface ParsedGraphFilterTokens {
  noMerges: boolean;
  firstParent: boolean;
  since: string;
  until: string;
  grep: string;
  grepRegex: boolean;
  grepCase: boolean;
  invertGrep: boolean;
  pickaxeString: string;
  pickaxeRegex: string;
}

interface RawToken {
  /** Exact slice from the original query so untouched tokens round-trip verbatim. */
  raw: string;
  /** Unquoted logical token text matching Rust `tokenize_query`. */
  value: string;
}

/**
 * Splits a query into quote-aware tokens, preserving both each token's raw
 * source slice and its unquoted logical value (mirroring Rust `tokenize_query`).
 */
export function tokenizeFilterQuery(query: string): RawToken[] {
  const tokens: RawToken[] = [];
  let i = 0;
  const len = query.length;

  while (i < len) {
    while (i < len && /\s/.test(query[i]!)) i += 1;
    if (i >= len) break;

    const start = i;
    let value = "";
    let inQuote: '"' | "'" | null = null;

    while (i < len) {
      const ch = query[i]!;
      if (inQuote !== null) {
        if (inQuote === '"' && ch === "\\" && i + 1 < len) {
          const next = query[i + 1]!;
          if (next === '"' || next === "\\") {
            value += next;
            i += 2;
            continue;
          }
        }
        if (ch === inQuote) {
          inQuote = null;
        } else {
          value += ch;
        }
        i += 1;
      } else if (/\s/.test(ch)) {
        break;
      } else if (ch === '"' || ch === "'") {
        inQuote = ch;
        i += 1;
      } else {
        value += ch;
        i += 1;
      }
    }

    tokens.push({ raw: query.slice(start, i), value });
  }

  return tokens;
}

/**
 * Quotes a filter token value when it contains whitespace or quote characters
 * so Rust `tokenize_query` parses it back as a single token.
 */
export function formatFilterValue(value: string): string {
  if (/[\s"']/.test(value)) {
    const escaped = value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
    return `"${escaped}"`;
  }
  return value;
}

/** Parses pushdown filter tokens from a commit-graph search query. */
export function parseGraphFilterTokens(query: string): ParsedGraphFilterTokens {
  const parsed: ParsedGraphFilterTokens = {
    noMerges: false,
    firstParent: false,
    since: "",
    until: "",
    grep: "",
    grepRegex: false,
    grepCase: false,
    invertGrep: false,
    pickaxeString: "",
    pickaxeRegex: "",
  };

  for (const { value } of tokenizeFilterQuery(query)) {
    if (value === "no-merges") {
      parsed.noMerges = true;
    } else if (value === "first-parent") {
      parsed.firstParent = true;
    } else if (value === "grep-regex") {
      parsed.grepRegex = true;
    } else if (value === "grep-case") {
      parsed.grepCase = true;
    } else if (value === "invert-grep") {
      parsed.invertGrep = true;
    } else if (value.startsWith("since:")) {
      const v = value.slice("since:".length);
      if (v) parsed.since = v;
    } else if (value.startsWith("until:")) {
      const v = value.slice("until:".length);
      if (v) parsed.until = v;
    } else if (value.startsWith("grep:")) {
      const v = value.slice("grep:".length);
      if (v) parsed.grep = v;
    } else if (value.startsWith("-S:")) {
      const v = value.slice("-S:".length);
      if (v) parsed.pickaxeString = v;
    } else if (value.startsWith("S:")) {
      const v = value.slice("S:".length);
      if (v) parsed.pickaxeString = v;
    } else if (value.startsWith("-G:")) {
      const v = value.slice("-G:".length);
      if (v) parsed.pickaxeRegex = v;
    } else if (value.startsWith("G:")) {
      const v = value.slice("G:".length);
      if (v) parsed.pickaxeRegex = v;
    }
  }

  return parsed;
}

const GREP_MODE_FLAG_SET = new Set<string>(["grep-regex", "grep-case", "invert-grep"]);

const STANDALONE_FLAG_SET = new Set<string>(["no-merges", "first-parent"]);

const COMMIT_TYPE_SHORTHANDS = new Set<string>([
  "feat",
  "fix",
  "chore",
  "docs",
  "refactor",
  "perf",
  "test",
  "build",
  "ci",
]);

const NON_GREP_VALUE_PREFIXES = [
  "path:",
  "sha:",
  "type:",
  "date:",
  "since:",
  "until:",
  "-S:",
  "S:",
  "-G:",
  "G:",
];

function isGrepTargetToken(value: string): boolean {
  if (GREP_MODE_FLAG_SET.has(value) || STANDALONE_FLAG_SET.has(value)) {
    return false;
  }
  if (value.startsWith("grep:")) {
    return value.length > "grep:".length;
  }
  if (value.startsWith("author:")) {
    return value.length > "author:".length;
  }
  if (NON_GREP_VALUE_PREFIXES.some((prefix) => value.startsWith(prefix))) {
    return false;
  }
  if (value.endsWith(":")) {
    const kind = value.slice(0, -1).toLowerCase();
    if (COMMIT_TYPE_SHORTHANDS.has(kind)) {
      return false;
    }
  }
  return value.length > 0;
}

/**
 * Strips inert grep mode flags (`grep-regex`, `grep-case`, `invert-grep`) when
 * `query` has no target free text, `grep:`, or `author:` token.
 *
 * Keeps toggling grep mode buttons on an empty query from triggering redundant
 * graph reloads or displaying bogus standing filter chips.
 */
export function stripInertGrepFlags(query: string): string {
  const tokens = tokenizeFilterQuery(query);
  if (tokens.length === 0) return "";
  const hasTarget = tokens.some((t) => isGrepTargetToken(t.value));
  const kept = hasTarget
    ? tokens
    : tokens.filter((t) => !GREP_MODE_FLAG_SET.has(t.value));
  return kept.map((t) => t.raw).join(" ");
}

/**
 * Toggles (or explicitly sets) a boolean flag token in `query` while leaving
 * all other tokens untouched.
 */
export function toggleFilterFlag(
  query: string,
  flag: GraphFilterFlag,
  enabled?: boolean,
): string {
  const tokens = tokenizeFilterQuery(query);
  const exists = tokens.some((t) => t.value === flag);
  const nextEnabled = enabled ?? !exists;

  if (nextEnabled) {
    if (exists) return tokens.map((t) => t.raw).join(" ");
    return [...tokens.map((t) => t.raw), flag].join(" ");
  }
  return tokens
    .filter((t) => t.value !== flag)
    .map((t) => t.raw)
    .join(" ");
}

function matchesPrefix(value: string, prefix: GraphFilterValuePrefix): boolean {
  if (prefix === "-S:") return value.startsWith("-S:") || value.startsWith("S:");
  if (prefix === "-G:") return value.startsWith("-G:") || value.startsWith("G:");
  return value.startsWith(prefix);
}

/**
 * Updates or removes a keyed filter token (`since:`, `until:`, `grep:`, `-S:`,
 * `-G:`) in `query` without disturbing unrelated tokens.
 */
export function setFilterTokenValue(
  query: string,
  prefix: GraphFilterValuePrefix,
  nextValue: string,
): string {
  const tokens = tokenizeFilterQuery(query);
  const trimmed = prefix === "since:" || prefix === "until:" ? nextValue.trim() : nextValue;
  const formatted = trimmed.length > 0 ? `${prefix}${formatFilterValue(trimmed)}` : null;

  const out: string[] = [];
  let replaced = false;

  for (const token of tokens) {
    if (matchesPrefix(token.value, prefix)) {
      if (!replaced && formatted !== null) {
        out.push(formatted);
        replaced = true;
      }
      continue;
    }
    out.push(token.raw);
  }

  if (!replaced && formatted !== null) {
    out.push(formatted);
  }
  return out.join(" ");
}

/** Returns the active pickaxe mode and value parsed from `query`. */
export function getActivePickaxe(query: string): { mode: PickaxeMode; value: string } {
  const parsed = parseGraphFilterTokens(query);
  if (parsed.pickaxeRegex) {
    return { mode: "regex", value: parsed.pickaxeRegex };
  }
  return { mode: "string", value: parsed.pickaxeString };
}

/**
 * Sets or switches the repository-wide pickaxe filter (`-S:` for string, `-G:`
 * for regex), clearing the opposite pickaxe token while preserving `author:`,
 * `path:`, `grep:`, and free text.
 */
export function setPickaxeFilter(
  query: string,
  mode: PickaxeMode,
  value: string,
): string {
  const targetPrefix: GraphFilterValuePrefix = mode === "regex" ? "-G:" : "-S:";
  const otherPrefix: GraphFilterValuePrefix = mode === "regex" ? "-S:" : "-G:";
  const clearedOther = setFilterTokenValue(query, otherPrefix, "");
  return setFilterTokenValue(clearedOther, targetPrefix, value);
}
