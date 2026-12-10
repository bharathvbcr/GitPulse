/**
 * Quote-aware query token helpers for the History commit filter.
 *
 * The query string in `filterStore.searchQuery` is the single canonical filter
 * state: inline toolbar controls (Date, Topology, More) and PageSearch toggles
 * (`Aa`, `.*`) read from and write back to this string so keyboard power users
 * can type, copy, and edit every filter directly.
 */

export type MergeFilterValue = "only" | "no";
export type SignedFilterValue = "good" | "bad" | "unsigned";

export interface ParsedFilterState {
  since: string;
  until: string;
  date: string;
  merges: MergeFilterValue | null;
  firstParent: boolean;
  grep: string;
  body: string;
  pickaxe: string;
  diffRegex: string;
  signed: SignedFilterValue | null;
  regex: boolean;
  caseSensitive: boolean;
}

interface RawQueryToken {
  key: string | null;
  value: string;
  raw: string;
}

/**
 * Splits a query string into tokens while preserving whitespace inside double
 * quotes and honoring `\"` / `\\` escapes inside quotes.
 */
function scanQueryTokens(query: string): RawQueryToken[] {
  const tokens: RawQueryToken[] = [];
  let i = 0;
  const n = query.length;

  while (i < n) {
    while (i < n && /\s/.test(query[i]!)) i += 1;
    if (i >= n) break;

    const start = i;
    let inQuotes = false;
    let sawQuote = false;
    let key: string | null = null;
    let value = "";

    while (i < n) {
      const ch = query[i]!;
      if (!inQuotes && /\s/.test(ch)) break;
      i += 1;

      if (inQuotes) {
        if (ch === "\\" && i < n) {
          const next = query[i]!;
          if (next === '"' || next === "\\") {
            value += next;
            i += 1;
            continue;
          }
        }
        if (ch === '"') {
          inQuotes = false;
        } else {
          value += ch;
        }
      } else if (ch === '"') {
        inQuotes = true;
        sawQuote = true;
      } else if (ch === "\\" && i < n && (query[i] === " " || query[i] === '"')) {
        value += query[i]!;
        i += 1;
      } else if (ch === ":" && key === null && !sawQuote && value.length > 0) {
        key = value.toLowerCase();
        value = "";
      } else {
        value += ch;
      }
    }

    const raw = query.slice(start, i);
    if (raw.length > 0) {
      tokens.push({ key, value, raw });
    }
  }

  return tokens;
}

/**
 * Formats a filter value for the canonical query string, wrapping it in double
 * quotes when it contains whitespace or quotes.
 */
export function formatFilterValue(value: string): string {
  const trimmed = value.trim();
  if (!trimmed) return "";
  if (/[\s"]/.test(trimmed)) {
    const escaped = trimmed.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
    return `"${escaped}"`;
  }
  return trimmed;
}

/** Formats a `key:value` token with automatic quoting when needed. */
export function formatFilterToken(key: string, value: string): string {
  const formatted = formatFilterValue(value);
  return formatted ? `${key}:${formatted}` : "";
}

/** Reads structured filter control state out of the canonical query string. */
export function readFilterTokens(query: string): ParsedFilterState {
  const state: ParsedFilterState = {
    since: "",
    until: "",
    date: "",
    merges: null,
    firstParent: false,
    grep: "",
    body: "",
    pickaxe: "",
    diffRegex: "",
    signed: null,
    regex: false,
    caseSensitive: false,
  };

  for (const token of scanQueryTokens(query)) {
    switch (token.key) {
      case "since":
        state.since = token.value;
        break;
      case "until":
        state.until = token.value;
        break;
      case "date":
        state.date = token.value;
        break;
      case "merges": {
        const lower = token.value.toLowerCase();
        if (lower === "only") state.merges = "only";
        else if (lower === "no" || lower === "none" || lower === "false") state.merges = "no";
        break;
      }
      case "first-parent": {
        const lower = token.value.toLowerCase();
        if (lower === "true" || lower === "1" || lower === "yes") state.firstParent = true;
        else if (lower === "false" || lower === "0" || lower === "no") state.firstParent = false;
        break;
      }
      case "grep":
        state.grep = token.value;
        break;
      case "body":
        state.body = token.value;
        break;
      case "pickaxe":
        state.pickaxe = token.value;
        break;
      case "diff-regex":
        state.diffRegex = token.value;
        break;
      case "signed": {
        const lower = token.value.toLowerCase();
        if (lower === "good" || lower === "valid") state.signed = "good";
        else if (lower === "bad" || lower === "invalid") state.signed = "bad";
        else if (lower === "unsigned" || lower === "none" || lower === "no") state.signed = "unsigned";
        break;
      }
      case "regex": {
        const lower = token.value.toLowerCase();
        if (lower === "true" || lower === "1" || lower === "yes") state.regex = true;
        else if (lower === "false" || lower === "0" || lower === "no") state.regex = false;
        break;
      }
      case "case": {
        const lower = token.value.toLowerCase();
        if (lower === "sensitive" || lower === "true" || lower === "exact") state.caseSensitive = true;
        else if (lower === "insensitive" || lower === "false" || lower === "ignore") state.caseSensitive = false;
        break;
      }
    }
  }

  return state;
}

/**
 * Inserts, replaces, or removes a keyed token in the canonical query string
 * while preserving all other tokens verbatim.
 */
export function upsertFilterToken(query: string, key: string, value: string | null): string {
  const target = key.toLowerCase();
  const tokens = scanQueryTokens(query);
  const replacement = value !== null && value.trim() !== "" ? formatFilterToken(target, value) : null;
  const out: string[] = [];
  let replaced = false;

  for (const token of tokens) {
    if (token.key === target) {
      if (!replaced && replacement !== null) {
        out.push(replacement);
        replaced = true;
      }
      continue;
    }
    out.push(token.raw);
  }

  if (!replaced && replacement !== null) {
    out.push(replacement);
  }

  return out.join(" ");
}

/** Formats a local Date as `YYYY-MM-DD`. */
export function formatLocalIsoDate(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}
