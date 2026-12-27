// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the suggestion popup offers: snippets for the language, then words already in the file. */

import type { ExtensionSnippet } from "../../vscode/types";

export interface Suggestion {
  kind: "snippet" | "word" | "choice";
  label: string;
  detail: string;
  /** Where the text it replaces starts; that text ends at the caret. */
  from: number;
  snippet: ExtensionSnippet | null;
}

export interface SuggestionList {
  items: Suggestion[];
  /** How many matched, of which `items` are the best. */
  total: number;
  /** Words were read from only part of the file, around the caret. */
  partial: boolean;
}

export const MAX_SUGGESTIONS = 50;
/** Characters of the file read for words, centred on the caret. */
export const WORD_SCAN_CHARS = 200_000;
/** What is typed before the popup opens by itself. */
export const MIN_AUTO_PREFIX = 2;

const WORDS = /[\p{L}_$][\p{L}\p{N}_$]*/gu;
const WORD_BEFORE = /[\p{L}_$][\p{L}\p{N}_$]*$/u;

/** The word the caret is at the end of. */
export function wordBefore(text: string, caret: number): string {
  return WORD_BEFORE.exec(text.slice(Math.max(0, caret - 200), caret))?.[0] ?? "";
}

/** 0 for no match; higher is better: exact case, then any case, then letters in order. */
export function matchScore(candidate: string, typed: string): number {
  if (typed === "") return 1;
  if (candidate.startsWith(typed)) return 4;
  const low = candidate.toLowerCase();
  const want = typed.toLowerCase();
  if (low.startsWith(want)) return 3;
  if (low[0] !== want[0]) return 0;
  let i = 0;
  for (const char of low) if (char === want[i]) i += 1;
  return i === want.length ? 2 : 0;
}

export function suggestions(
  text: string,
  caret: number,
  snippets: readonly ExtensionSnippet[],
  max = MAX_SUGGESTIONS,
): SuggestionList {
  const word = wordBefore(text, caret);
  // A prefix like `!doc` or `#inc` is not a word, so it is matched on the whole run.
  const run = /\S*$/.exec(text.slice(Math.max(0, caret - 200), caret))?.[0] ?? "";
  const scored: { item: Suggestion; score: number }[] = [];

  for (const snippet of snippets) {
    let best: { label: string; from: number; score: number } | null = null;
    for (const prefix of snippet.prefixes) {
      const byRun = run.length > word.length && prefix.toLowerCase().startsWith(run.toLowerCase());
      const score = byRun ? 4 : run.length > word.length && word === "" ? 0 : matchScore(prefix, word);
      if (score > (best?.score ?? 0)) {
        best = { label: prefix, from: caret - (byRun ? run.length : word.length), score };
      }
    }
    if (best) {
      scored.push({
        score: best.score + 0.5,
        item: { kind: "snippet", label: best.label, detail: snippet.name, from: best.from, snippet },
      });
    }
  }

  let partial = false;
  if (word !== "" || run === "") {
    const half = WORD_SCAN_CHARS / 2;
    const start = Math.max(0, Math.min(caret - half, text.length - WORD_SCAN_CHARS));
    const end = Math.min(text.length, start + WORD_SCAN_CHARS);
    partial = start > 0 || end < text.length;
    const seen = new Set<string>();
    for (const match of text.slice(start, end).matchAll(WORDS)) {
      const found = match[0];
      const at = start + match.index;
      // The word being typed is not a suggestion for itself; the same word elsewhere is not either.
      if (found.length < 3 || found === word || seen.has(found) || (at < caret && at + found.length >= caret)) continue;
      seen.add(found);
      const score = matchScore(found, word);
      if (score > 0) {
        scored.push({ score, item: { kind: "word", label: found, detail: "", from: caret - word.length, snippet: null } });
      }
    }
  }

  scored.sort((a, b) => b.score - a.score || a.item.label.length - b.item.label.length || (a.item.label < b.item.label ? -1 : 1));
  return { items: scored.slice(0, max).map((entry) => entry.item), total: scored.length, partial };
}
