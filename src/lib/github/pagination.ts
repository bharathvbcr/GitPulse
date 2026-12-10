/**
 * Pure pagination and structured-search helpers for the Remote panel.
 *
 * Kept pure so cursor transitions, deduplication, safety bounds, and
 * GitKraken-style qualifier parsing are unit-testable without a DOM or Tauri.
 */

/** Hard ceiling for "Show all" sequential page fetches so huge repos stay responsive. */
export const SHOW_ALL_SAFETY_LIMIT = 500;

/** Maximum sequential page requests allowed in a single "Show all" expansion. */
export const MAX_SHOW_ALL_PAGES = 10;

/** Debounce interval (ms) before issuing a server-side search query. */
export const SERVER_SEARCH_DEBOUNCE_MS = 300;

export interface ParsedLocalQuery {
  text: string;
  author: string | null;
  labels: string[];
  draft: boolean | null;
  base: string | null;
  head: string | null;
  hasQualifiers: boolean;
}

/**
 * Appends `incoming` items onto `existing`, dropping any item whose key already
 * exists in `existing` while preserving original order.
 */
export function mergeUniqueByKey<T, K>(
  existing: readonly T[],
  incoming: readonly T[],
  keyFn: (item: T) => K,
): T[] {
  const seen = new Set<K>();
  const merged: T[] = [];
  for (const item of existing) {
    const key = keyFn(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  for (const item of incoming) {
    const key = keyFn(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  return merged;
}

/**
 * Returns the true remote total when reported by the forge API, falling back
 * to the loaded item count (and never displaying a total smaller than what is
 * already loaded on screen).
 */
export function displayTotal(
  loadedCount: number,
  remoteTotal: number | null | undefined,
): number {
  if (typeof remoteTotal === "number" && Number.isFinite(remoteTotal) && remoteTotal >= 0) {
    return Math.max(loadedCount, remoteTotal);
  }
  return loadedCount;
}

/**
 * Computes whether a section can fetch more pages via "Load more" / "Show all".
 */
export function canLoadMore(
  truncated: boolean | undefined,
  cursor: string | null | undefined,
): boolean {
  return Boolean(truncated && typeof cursor === "string" && cursor.trim().length > 0);
}

/**
 * Computes whether a "Show all" loop should keep fetching another page.
 */
export function shouldContinueShowAll(
  loadedCount: number,
  pagesFetched: number,
  hasMore: boolean,
  nextCursor: string | null | undefined,
): boolean {
  if (!hasMore || !nextCursor || nextCursor.trim().length === 0) return false;
  if (loadedCount >= SHOW_ALL_SAFETY_LIMIT) return false;
  if (pagesFetched >= MAX_SHOW_ALL_PAGES) return false;
  return true;
}

function tokenizeLocalQuery(input: string): string[] {
  const tokens: string[] = [];
  let current = "";
  let inQuotes = false;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (ch === '"') {
      inQuotes = !inQuotes;
      continue;
    }
    if (ch === "\\" && inQuotes && i + 1 < input.length) {
      i += 1;
      current += input[i];
      continue;
    }
    if (/\s/.test(ch) && !inQuotes) {
      if (current.length > 0) {
        tokens.push(current);
        current = "";
      }
      continue;
    }
    current += ch;
  }
  if (current.length > 0) {
    tokens.push(current);
  }
  return tokens;
}

/**
 * Parses GitKraken-style structured qualifiers (`author:`, `label:`, `draft:`,
 * `is:draft`, `base:`, `head:`) alongside free-text search terms.
 */
export function parseLocalQuery(raw: string): ParsedLocalQuery {
  const trimmed = raw.trim();
  const parsed: ParsedLocalQuery = {
    text: "",
    author: null,
    labels: [],
    draft: null,
    base: null,
    head: null,
    hasQualifiers: false,
  };
  if (!trimmed) return parsed;

  const freeTerms: string[] = [];
  for (const token of tokenizeLocalQuery(trimmed)) {
    const colonIdx = token.indexOf(":");
    if (colonIdx > 0) {
      const key = token.slice(0, colonIdx).toLowerCase();
      const val = token.slice(colonIdx + 1).trim();
      if (key === "author" && val.length > 0) {
        const clean = val.replace(/^@+/, "").toLowerCase();
        if (clean) {
          parsed.author = clean;
          parsed.hasQualifiers = true;
          continue;
        }
      } else if (key === "label" && val.length > 0) {
        const clean = val.toLowerCase();
        if (!parsed.labels.includes(clean)) {
          parsed.labels.push(clean);
        }
        parsed.hasQualifiers = true;
        continue;
      } else if (key === "draft" && val.length > 0) {
        const lower = val.toLowerCase();
        if (lower === "true" || lower === "yes" || lower === "1") {
          parsed.draft = true;
          parsed.hasQualifiers = true;
          continue;
        }
        if (lower === "false" || lower === "no" || lower === "0") {
          parsed.draft = false;
          parsed.hasQualifiers = true;
          continue;
        }
      } else if (key === "is" && val.toLowerCase() === "draft") {
        parsed.draft = true;
        parsed.hasQualifiers = true;
        continue;
      } else if (key === "base" && val.length > 0) {
        parsed.base = val.toLowerCase();
        parsed.hasQualifiers = true;
        continue;
      } else if (key === "head" && val.length > 0) {
        parsed.head = val.toLowerCase();
        parsed.hasQualifiers = true;
        continue;
      }
    }
    freeTerms.push(token.toLowerCase());
  }

  parsed.text = freeTerms.join(" ");
  return parsed;
}

/**
 * Returns true when a search input should trigger a server-side forge search:
 * either the list is truncated (older items exist beyond the loaded rows) or
 * the user entered structured qualifiers that need remote resolution.
 */
export function shouldUseServerSearch(
  query: string,
  listTruncated: boolean | undefined,
): boolean {
  const trimmed = query.trim();
  if (!trimmed) return false;
  if (listTruncated) return true;
  return parseLocalQuery(trimmed).hasQualifiers;
}
