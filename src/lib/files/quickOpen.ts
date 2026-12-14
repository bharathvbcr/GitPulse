/**
 * Ranking and path-boundary fuzzy matching for the dedicated Quick Open modal
 * (`Cmd+P` / `Ctrl+P`).
 *
 * Open tabs are ranked ahead of repository files. Matching runs directly on
 * repository-relative paths without requiring a leading `/` prefix, rewarding
 * filename matches, segment boundaries (`/`), word separators (`-`, `_`, `.`),
 * camelCase transitions, and consecutive character runs.
 */

import { formatPathParts } from "./formatPath";

export interface QuickOpenCandidate {
  path: string;
  name: string;
  dir: string;
  isOpenTab: boolean;
  score: number;
  /** Character indices in `path` that matched the query, for highlighting. */
  matchIndices: number[];
}

export const QUICK_OPEN_MAX_RESULTS = 80;

function isWordBoundary(path: string, index: number): boolean {
  if (index <= 0) return true;
  const prev = path[index - 1] ?? "";
  const curr = path[index] ?? "";
  if (prev === "/" || prev === "-" || prev === "_" || prev === "." || prev === " ") {
    return true;
  }
  return prev >= "a" && prev <= "z" && curr >= "A" && curr <= "Z";
}

/**
 * Scores a single whitespace-free token against `path` using a greedy
 * boundary-preferring subsequence match. Returns null when the token cannot
 * match `path`.
 */
function scoreToken(
  path: string,
  lowerPath: string,
  nameStart: number,
  token: string,
): { score: number; indices: number[] } | null {
  if (!token) return { score: 0, indices: [] };

  // Prefer an exact substring match in the filename first, then anywhere in path.
  const lowerName = lowerPath.slice(nameStart);
  const nameExactIdx = lowerName.indexOf(token);
  if (nameExactIdx >= 0) {
    const absStart = nameStart + nameExactIdx;
    const indices = Array.from({ length: token.length }, (_, i) => absStart + i);
    let score = 160;
    if (lowerName === token) score += 120;
    else if (nameExactIdx === 0) score += 80;
    else if (isWordBoundary(path, absStart)) score += 45;
    score -= nameExactIdx * 0.5;
    return { score, indices };
  }

  const pathExactIdx = lowerPath.indexOf(token);
  if (pathExactIdx >= 0) {
    const indices = Array.from({ length: token.length }, (_, i) => pathExactIdx + i);
    let score = 95;
    if (isWordBoundary(path, pathExactIdx)) score += 40;
    score -= pathExactIdx * 0.25;
    return { score, indices };
  }

  // Fuzzy subsequence matching with path-boundary and consecutive-run bonuses.
  const indices: number[] = [];
  let score = 0;
  let cursor = 0;
  let prevMatch = -2;

  for (let i = 0; i < token.length; i += 1) {
    const ch = token[i]!;
    let found = -1;
    let bestBoundary = -1;

    // Look ahead for a boundary match if one exists before falling back to first match.
    for (let pos = cursor; pos < lowerPath.length; pos += 1) {
      if (lowerPath[pos] !== ch) continue;
      if (found === -1) found = pos;
      if (pos === prevMatch + 1 || isWordBoundary(path, pos)) {
        bestBoundary = pos;
        break;
      }
    }

    const chosen = bestBoundary !== -1 ? bestBoundary : found;
    if (chosen === -1) return null;

    indices.push(chosen);
    let charScore = 10;
    if (chosen === prevMatch + 1) charScore += 18;
    if (chosen >= nameStart) charScore += 12;
    if (chosen === nameStart) charScore += 28;
    else if (isWordBoundary(path, chosen)) charScore += 20;
    else if (prevMatch >= 0) charScore -= Math.min(8, chosen - prevMatch - 1);

    score += charScore;
    prevMatch = chosen;
    cursor = chosen + 1;
  }

  return { score, indices };
}

/**
 * Scores a repository-relative path against a Quick Open query (unordered
 * whitespace-separated tokens, no `/` prefix required).
 */
export function scoreQuickOpenPath(
  path: string,
  query: string,
): { score: number; matchIndices: number[] } | null {
  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return { score: 0, matchIndices: [] };

  const tokens = trimmed.split(/\s+/).filter(Boolean);
  const lowerPath = path.toLowerCase();
  const slashIdx = path.lastIndexOf("/");
  const nameStart = slashIdx >= 0 ? slashIdx + 1 : 0;

  let totalScore = 0;
  const matchedSet = new Set<number>();
  for (const token of tokens) {
    const res = scoreToken(path, lowerPath, nameStart, token);
    if (!res) return null;
    totalScore += res.score;
    for (const idx of res.indices) matchedSet.add(idx);
  }

  // Prefer shorter paths on ties so `src/App.svelte` ranks above deeply nested lookalikes.
  totalScore -= path.length * 0.05;
  const matchIndices = [...matchedSet].sort((a, b) => a - b);
  return { score: totalScore, matchIndices };
}

/**
 * Ranks open tabs first, followed by fuzzy-matched repository files.
 */
export function rankQuickOpenFiles(
  repoFiles: readonly string[],
  openTabPaths: readonly string[],
  query: string,
  limit: number = QUICK_OPEN_MAX_RESULTS,
): QuickOpenCandidate[] {
  const openOrder = new Map<string, number>();
  openTabPaths.forEach((path, index) => {
    if (path && !openOrder.has(path)) openOrder.set(path, index);
  });

  const seen = new Set<string>();
  const allPaths: string[] = [];
  for (const path of openTabPaths) {
    if (path && !seen.has(path)) {
      seen.add(path);
      allPaths.push(path);
    }
  }
  for (const path of repoFiles) {
    if (path && !seen.has(path)) {
      seen.add(path);
      allPaths.push(path);
    }
  }

  const trimmed = query.trim();
  const ranked: QuickOpenCandidate[] = [];

  for (const path of allPaths) {
    const isOpenTab = openOrder.has(path);
    if (!trimmed) {
      const parts = formatPathParts(path);
      ranked.push({
        path,
        name: parts.name,
        dir: parts.dir,
        isOpenTab,
        score: isOpenTab ? 10_000 - (openOrder.get(path) ?? 0) : 0,
        matchIndices: [],
      });
      if (ranked.length >= limit && !isOpenTab && openOrder.size <= ranked.length) {
        break;
      }
      continue;
    }

    const match = scoreQuickOpenPath(path, trimmed);
    if (!match) continue;
    const parts = formatPathParts(path);
    ranked.push({
      path,
      name: parts.name,
      dir: parts.dir,
      isOpenTab,
      // Open tabs get a clear boost so active working-set files surface first.
      score: match.score + (isOpenTab ? 500 : 0),
      matchIndices: match.matchIndices,
    });
  }

  ranked.sort((a, b) => {
    if (a.isOpenTab !== b.isOpenTab) return a.isOpenTab ? -1 : 1;
    if (b.score !== a.score) return b.score - a.score;
    if (a.path.length !== b.path.length) return a.path.length - b.path.length;
    return a.path.localeCompare(b.path);
  });

  return ranked.slice(0, limit);
}
