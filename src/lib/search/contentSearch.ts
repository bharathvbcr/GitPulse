import type { ContentMatch, ContentReplaceFileSpec, ContentSearchReport, SearchTruncation } from "./types";
import { plural, shortHash } from "../format";

export const DEFAULT_MAX_MATCHES = 500;
export const MAX_MATCHES_CEILING = 5_000;

/** Splits a comma- or newline-delimited glob input into trimmed non-empty patterns. */
export function parseGlobList(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

/** Stable key for per-match opt-out selection in staged repository replace. */
export function matchSelectionKey(path: string, line: number): string {
  return `${path}\u0000${line}`;
}

/**
 * Builds the `cmd_replace_content` target list from a search report's matches,
 * omitting any `(path, line)` keys present in `excluded`.
 */
export function buildReplaceTargets(
  matches: readonly ContentMatch[],
  excluded: ReadonlySet<string>,
): ContentReplaceFileSpec[] {
  const byFile = new Map<string, number[]>();
  for (const match of matches) {
    if (excluded.has(matchSelectionKey(match.path, match.line))) continue;
    let lines = byFile.get(match.path);
    if (!lines) {
      lines = [];
      byFile.set(match.path, lines);
    }
    if (!lines.includes(match.line)) lines.push(match.line);
  }
  return [...byFile].map(([path, lines]) => ({ path, lines }));
}

/** Matches grouped by file, in the order the search engine reported the files. */
export function groupByFile(matches: readonly ContentMatch[]): { path: string; matches: ContentMatch[] }[] {
  const groups = new Map<string, ContentMatch[]>();
  for (const match of matches) {
    const group = groups.get(match.path);
    if (group) group.push(match);
    else groups.set(match.path, [match]);
  }
  return [...groups].map(([path, grouped]) => ({ path, matches: grouped }));
}

const TRUNCATION_REASON = {
  match_limit: "the match limit was reached",
  output_cap: "the output budget was reached",
  deadline: "the search hit its time limit",
  cancelled: "the search was canceled",
} as const;

/** Narrows the wire's free-form reason to one this build can name. */
function isTruncation(value: string | null): value is SearchTruncation {
  return value !== null && Object.hasOwn(TRUNCATION_REASON, value);
}

/**
 * The one line that states what a result covers. A partial answer names the
 * reason and says plainly that more may exist, so it never reads as complete.
 */
export function describeSearchReport(report: ContentSearchReport): string {
  const where = report.revision ? `at ${shortHash(report.revision)}` : "in the working tree";
  const counted = `${plural(report.matches.length, "match", "matches")} in ${plural(report.files, "file")} ${where}`;
  if (!report.truncated) return counted;
  const reason = isTruncation(report.truncated_reason)
    ? TRUNCATION_REASON[report.truncated_reason]
    : "the search stopped early";
  return `${counted} — partial: ${reason}; more matches may exist.`;
}
