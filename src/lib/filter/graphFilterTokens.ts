/**
 * Quote-aware token helpers for reading, toggling, updating, and removing
 * commit-graph filter tokens (`no-merges`, `first-parent`, `since:`, `until:`,
 * `grep:`) inside `$filterStore.searchQuery` without disturbing unrelated terms
 * such as `author:`, `path:`, `date:YYYY-MM-DD`, or free text.
 */

export type GraphFilterFlag = "no-merges" | "first-parent";
export type GraphFilterValueKey = "since" | "until" | "grep";
export type GraphFilterTokenKey = GraphFilterFlag | GraphFilterValueKey;

export interface GraphFilterTokens {
  noMerges: boolean;
  firstParent: boolean;
  since: string;
  until: string;
  grep: string;
}

interface ParsedToken {
  /** Original token text as written in the query (quotes preserved). */
  raw: string;
  /** Unquoted token text for prefix / flag matching. */
  value: string;
}

/**
 * Splits a query into raw + unquoted tokens while keeping single- and
 * double-quoted spans intact. Unclosed quotes consume the rest of the input.
 */
function splitQueryTokens(query: string): ParsedToken[] {
  const tokens: ParsedToken[] = [];
  let raw = "";
  let value = "";
  let quote: '"' | "'" | null = null;

  for (let i = 0; i < query.length; i += 1) {
    const ch = query[i]!;
    if (quote !== null) {
      raw += ch;
      if (ch === quote) {
        quote = null;
      } else {
        value += ch;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      raw += ch;
      continue;
    }
    if (/\s/.test(ch)) {
      if (raw.length > 0) {
        tokens.push({ raw, value });
        raw = "";
        value = "";
      }
      continue;
    }
    raw += ch;
    value += ch;
  }

  if (raw.length > 0) {
    tokens.push({ raw, value });
  }

  return tokens;
}

function matchesFlag(token: string, flag: GraphFilterFlag): boolean {
  return token === flag || token === `--${flag}`;
}

function extractValue(token: string, key: GraphFilterValueKey): string | null {
  const prefixes =
    key === "since"
      ? ["since:", "after:"]
      : key === "until"
        ? ["until:", "before:"]
        : ["grep:", "body:"];
  for (const prefix of prefixes) {
    if (token.startsWith(prefix)) {
      return token.slice(prefix.length);
    }
  }
  return null;
}

function formatToken(key: GraphFilterValueKey, value: string): string {
  const trimmed = value.trim();
  if (!trimmed) return "";
  if (!/\s/.test(trimmed) && !trimmed.includes('"') && !trimmed.includes("'")) {
    return `${key}:${trimmed}`;
  }
  if (!trimmed.includes('"')) {
    return `${key}:"${trimmed}"`;
  }
  if (!trimmed.includes("'")) {
    return `${key}:'${trimmed}'`;
  }
  // Fallback: replace double quotes so the serialized token stays balanced.
  return `${key}:"${trimmed.replace(/"/g, "'")}"`;
}

/** Reads the active push-down range, body-grep, and topology tokens from a query. */
export function readGraphFilterTokens(query: string): GraphFilterTokens {
  const state: GraphFilterTokens = {
    noMerges: false,
    firstParent: false,
    since: "",
    until: "",
    grep: "",
  };

  for (const token of splitQueryTokens(query)) {
    if (matchesFlag(token.value, "no-merges")) {
      state.noMerges = true;
      continue;
    }
    if (matchesFlag(token.value, "first-parent")) {
      state.firstParent = true;
      continue;
    }
    const since = extractValue(token.value, "since");
    if (since !== null && since.length > 0) {
      state.since = since;
      continue;
    }
    const until = extractValue(token.value, "until");
    if (until !== null && until.length > 0) {
      state.until = until;
      continue;
    }
    const grep = extractValue(token.value, "grep");
    if (grep !== null && grep.length > 0) {
      state.grep = grep;
    }
  }

  return state;
}

/** Toggles a boolean topology flag (`no-merges` or `first-parent`) in the query. */
export function toggleGraphFilterFlag(query: string, flag: GraphFilterFlag): string {
  const tokens = splitQueryTokens(query);
  const present = tokens.some((token) => matchesFlag(token.value, flag));
  const kept = tokens.filter((token) => !matchesFlag(token.value, flag)).map((token) => token.raw);
  if (!present) {
    kept.push(flag);
  }
  return kept.join(" ");
}

/** Sets or clears a keyed filter token (`since:`, `until:`, or `grep:`) in the query. */
export function setGraphFilterToken(
  query: string,
  key: GraphFilterValueKey,
  value: string,
): string {
  const tokens = splitQueryTokens(query);
  const kept = tokens
    .filter((token) => extractValue(token.value, key) === null)
    .map((token) => token.raw);
  const formatted = formatToken(key, value);
  if (formatted) {
    kept.push(formatted);
  }
  return kept.join(" ");
}

/** Removes any occurrence of the given flag or keyed token from the query. */
export function removeGraphFilterToken(query: string, key: GraphFilterTokenKey): string {
  const tokens = splitQueryTokens(query);
  const kept = tokens.filter((token) => {
    if (key === "no-merges" || key === "first-parent") {
      return !matchesFlag(token.value, key);
    }
    return extractValue(token.value, key) === null;
  });
  return kept.map((token) => token.raw).join(" ");
}
