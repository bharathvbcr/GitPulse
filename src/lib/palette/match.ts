// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How well a typed word matches a label held in the page: a command, a branch,
 * a commit. Files are ranked natively (`src-tauri/src/palette/`), on the same
 * scale, so a mixed list can order the two against each other: tiers are
 * `TIER` apart, and what orders rows inside a tier stays under one step.
 */
import type { MatchChunk } from "../branches/groupBranches";

export const TIER = 100;
export const LABEL_EXACT = 13 * TIER;
export const LABEL_PREFIX = 10 * TIER;
const LABEL_WORD = 9 * TIER;
const LABEL_SUBSTRING = 8 * TIER;
export const DETAIL = 6 * TIER;
/** Scattered letters land in `[SCATTERED, SCATTERED + 2 * TIER)`, by quality. */
const SCATTERED = 3 * TIER;

/** A word scored under this was found only as scattered letters, which a misspelt word often is somewhere. */
export const SCATTERED_CEILING = SCATTERED + 2 * TIER;
/** From here up, scattered letters read as an abbreviation, which a spelling repair has to be sure of itself to replace. */
export const ABBREVIATION = SCATTERED + TIER;
/** From here up they are one, all but every letter on a word start. */
export const SURE_ABBREVIATION = SCATTERED + 1.8 * TIER;
/** Scattered letters scored under this are noise beside a row that has the words whole. */
export const SCATTERED_NOISE = SCATTERED + 1.6 * TIER;

/** Percent of a perfect match under which scattered letters are a coincidence. */
const QUALITY_FLOOR = 45;
const MAX_SCATTERED_WORD = 32;
const MAX_SCATTERED_TEXT = 200;

const isWordChar = (char: string) => /[\p{L}\p{N}]/u.test(char);

/** Whether a word starts at `index`: after a separator, or at a capital that ends a lowercase run. */
function startsWord(text: string, index: number): boolean {
  if (index === 0) return true;
  const previous = text[index - 1];
  const here = text[index];
  if (!isWordChar(previous)) return isWordChar(here);
  return here !== here.toLowerCase() && previous === previous.toLowerCase();
}

/** The first occurrence at the start of a word, else the first one. */
function findWord(folded: string, text: string, word: string): { index: number; start: boolean } | null {
  const first = folded.indexOf(word);
  if (first < 0) return null;
  for (let index = first; index >= 0; index = folded.indexOf(word, index + 1)) {
    if (startsWord(text, index)) return { index, start: true };
  }
  return { index: first, start: false };
}

/**
 * The best way to pick `word`'s letters out of `text` in order, preferring word
 * starts and runs: "qckcmt" picks Q, ck, C, m, t out of "Quick commit".
 */
export function scatteredMatch(word: string, folded: string, text: string): { quality: number; positions: number[] } | null {
  const letters = word.length;
  const width = Math.min(folded.length, MAX_SCATTERED_TEXT);
  if (letters === 0 || letters > width || letters > MAX_SCATTERED_WORD) return null;
  let next = 0;
  for (let index = 0; index < width && next < letters; index++) if (folded[index] === word[next]) next++;
  if (next < letters) return null;
  const from: Int16Array[] = [];
  let previous = new Float64Array(width).fill(-Infinity);
  for (let letter = 0; letter < letters; letter++) {
    const row = new Float64Array(width).fill(-Infinity);
    const origin = new Int16Array(width).fill(-1);
    let best = -Infinity;
    let bestAt = -1;
    for (let index = letter; index < width; index++) {
      if (index >= 2 && previous[index - 2] > best) {
        best = previous[index - 2];
        bestAt = index - 2;
      }
      if (folded[index] !== word[letter]) continue;
      const place = startsWord(text, index) ? 10 : 1;
      if (letter === 0) row[index] = place;
      else {
        const joined = index > 0 ? previous[index - 1] + Math.max(place, 8) : -Infinity;
        const jumped = best + place;
        row[index] = Math.max(joined, jumped);
        origin[index] = joined >= jumped ? index - 1 : bestAt;
      }
    }
    from.push(origin);
    previous = row;
  }
  let end = 0;
  for (let index = 1; index < width; index++) if (previous[index] > previous[end]) end = index;
  if (previous[end] === -Infinity) return null;
  const positions: number[] = [];
  for (let letter = letters - 1, at = end; letter >= 0; at = from[letter][at], letter--) positions.push(at);
  return { quality: (previous[end] * 100) / (10 * letters), positions: positions.reverse() };
}

/** Lowercases without moving any offset: a letter that would change length stays as it is. */
export function fold(text: string): string {
  const lower = text.toLowerCase();
  if (lower.length === text.length) return lower;
  return Array.from(text, (char) => (char.toLowerCase().length === char.length ? char.toLowerCase() : char)).join("");
}

/** One folded word against a label and the words around it, or null. `scatter` allows letters off word starts, at many times the cost. */
export function scoreWord(word: string, label: string, foldedLabel: string, foldedDetail: string, scatter = true): number | null {
  if (foldedLabel === word) return LABEL_EXACT;
  const found = findWord(foldedLabel, label, word);
  if (found) {
    if (found.index === 0) return LABEL_PREFIX;
    // A destination named first beats a view that mentions the word later.
    return (found.start ? LABEL_WORD : LABEL_SUBSTRING) - Math.min(30, found.index / 2);
  }
  if (foldedDetail.includes(word)) return DETAIL;
  if (!scatter) return null;
  const scattered = scatteredMatch(word, foldedLabel, label);
  return scattered && scattered.quality >= QUALITY_FLOOR ? SCATTERED + Math.min(99, scattered.quality) * 2 : null;
}

/** The offsets in `text` that `query`'s words matched, for emphasis. */
export function matchPositions(text: string, query: string): number[] {
  const folded = fold(text);
  const marked = new Set<number>();
  for (const word of fold(query).split(/\s+/).filter(Boolean)) {
    const found = findWord(folded, text, word);
    if (found) for (let index = 0; index < word.length; index++) marked.add(found.index + index);
    else {
      const scattered = scatteredMatch(word, folded, text);
      if (scattered && scattered.quality >= QUALITY_FLOOR) for (const index of scattered.positions) marked.add(index);
    }
  }
  return [...marked].sort((a, b) => a - b);
}

/** Splits `text` into emphasised and plain runs. `positions` ascend; ones outside `text` are ignored. */
export function markedChunks(text: string, positions: readonly number[]): MatchChunk[] {
  const chunks: MatchChunk[] = [];
  let at = 0;
  for (let i = 0; i < positions.length; ) {
    const start = positions[i];
    let end = start + 1;
    for (i++; i < positions.length && positions[i] === end; i++) end++;
    if (start < at || end > text.length) continue;
    if (start > at) chunks.push({ text: text.slice(at, start), matched: false });
    chunks.push({ text: text.slice(start, end), matched: true });
    at = end;
  }
  if (at < text.length || chunks.length === 0) chunks.push({ text: text.slice(at), matched: false });
  return chunks;
}
