/**
 * Helpers for composing and inspecting unified `CommitFilter` search queries
 * (`path:"..."`, `follow:true`, `pickaxe:"..."`, `regex:"..."`, `lines:"start,end:path"`).
 *
 * Kept pure and shared across `fileHistory.ts`, `FileHistoryMenu.svelte`,
 * `BlameViewer.svelte`, and `CommitTable.svelte` so quoting and token merging
 * stay identical everywhere a user triggers a history investigation.
 */

/** Escapes backslashes and double quotes for embedding inside `"..."`. */
export function escapeQuotedValue(value: string): string {
  return value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

/**
 * Formats a value for a `key:value` filter token. Wraps in double quotes when
 * `alwaysQuote` is true or the value contains whitespace, quotes, or backslashes.
 */
export function formatFilterValue(value: string, alwaysQuote = false): string {
  if (alwaysQuote || /[\s"\\]/.test(value)) {
    return `"${escapeQuotedValue(value)}"`;
  }
  return value;
}

/** Builds a `path:...` token, quoting paths that contain spaces or quotes. */
export function buildPathToken(path: string): string {
  return `path:${formatFilterValue(path)}`;
}

/** Builds a `pickaxe:"..."` (`git log -S`) token. */
export function buildPickaxeToken(term: string): string {
  return `pickaxe:${formatFilterValue(term, true)}`;
}

/** Builds a `regex:"..."` (`git log -G`) token. */
export function buildRegexToken(pattern: string): string {
  return `regex:${formatFilterValue(pattern, true)}`;
}

/** Builds a `lines:"start,end:path"` (`git log -L`) token. */
export function buildLinesToken(start: number, end: number, path: string): string {
  const s = Math.max(1, Math.trunc(start));
  const e = Math.max(s, Math.trunc(end));
  return `lines:${formatFilterValue(`${s},${e}:${path}`, true)}`;
}

/** Splits a query string into raw tokens preserving quoted values. */
export function splitQueryTokens(query: string): string[] {
  const tokens: string[] = [];
  let current = "";
  let inQuotes = false;
  let escaped = false;
  let sawToken = false;

  for (const ch of query) {
    if (inQuotes) {
      current += ch;
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inQuotes = false;
      }
    } else if (/\s/.test(ch)) {
      if (sawToken) {
        tokens.push(current);
        current = "";
        sawToken = false;
      }
    } else if (ch === '"') {
      inQuotes = true;
      current += ch;
      sawToken = true;
    } else {
      current += ch;
      sawToken = true;
    }
  }
  if (sawToken) {
    tokens.push(current);
  }
  return tokens;
}

/**
 * Inserts or replaces a prefixed filter token (e.g. `pickaxe:"..."`,
 * `regex:"..."`, `lines:"..."`) inside an existing search query while
 * preserving unrelated tokens such as `author:` and `date:`.
 */
export function upsertFilterToken(currentQuery: string, prefix: string, token: string): string {
  const tokens = splitQueryTokens(currentQuery).filter((t) => !t.startsWith(prefix));
  tokens.push(token);
  return tokens.join(" ");
}

/** True when a search query currently contains a `lines:` token. */
export function hasLinesFilter(query: string): boolean {
  return splitQueryTokens(query).some((t) => t.startsWith("lines:") && t.length > "lines:".length);
}
