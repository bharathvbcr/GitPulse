// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What somebody meant by what they typed: other words for the same action,
 * other forms of the same verb, words that carry no meaning, and misspellings.
 *
 * None of it is consulted while the literal words find something better: a
 * synonym scores below any literal match, filler is dropped only when keeping
 * it found no row with every word whole, and spelling is repaired only after
 * that.
 */
import { fold } from "./match";

const SYNONYMS: Readonly<Record<string, readonly string[]>> = {
  amend: ["commit"],
  annotate: ["blame"],
  bindings: ["shortcuts"],
  changes: ["diff"],
  cli: ["terminal"],
  config: ["settings"],
  configure: ["settings"],
  console: ["terminal"],
  delete: ["clean", "remove", "close"],
  download: ["fetch", "pull", "clone"],
  grep: ["search"],
  hotkeys: ["shortcuts"],
  keybindings: ["shortcuts"],
  kanban: ["tasks"],
  log: ["history"],
  mode: ["appearance", "theme"],
  options: ["settings"],
  preferences: ["settings"],
  prefs: ["settings"],
  prs: ["pull requests"],
  project: ["repository"],
  reorder: ["interactive rebase"],
  repo: ["repository"],
  revert: ["reflog", "recovery"],
  save: ["commit", "stash"],
  shelve: ["stash"],
  squash: ["interactive rebase"],
  submit: ["commit", "push"],
  switch: ["checkout"],
  sync: ["pull", "fetch", "push"],
  undo: ["reflog", "recovery"],
  update: ["pull", "fetch"],
  upload: ["push"],
};

const FILLER = new Set("a an and can do for how i in is it me my of on please that the this to want with you".split(" "));

/** `committing`, `commits` and `committed` are also `commit`. */
function baseForms(word: string): string[] {
  const forms: string[] = [];
  const stem = /^(.{3,})(?:ing|ed)$/.exec(word)?.[1];
  if (stem) {
    forms.push(stem, `${stem}e`);
    if (stem.at(-1) === stem.at(-2)) forms.push(stem.slice(0, -1));
  }
  if (/^.{2,}(?:ch|sh|s|x|z)es$/.test(word)) forms.push(word.slice(0, -2));
  else if (/^.{3,}[^s]s$/.test(word)) forms.push(word.slice(0, -1));
  return forms;
}

/** Other words that ask for the same thing as `word`, which is folded. */
export function alternatives(word: string): string[] {
  const forms = baseForms(word);
  const found = new Set(forms);
  for (const form of [word, ...forms]) {
    if (Object.hasOwn(SYNONYMS, form)) for (const synonym of SYNONYMS[form]) found.add(synonym);
  }
  found.delete(word);
  return [...found];
}

/** `words` without filler, or null when that changes nothing or leaves nothing. */
export function withoutFiller(words: readonly string[]): string[] | null {
  const kept = words.filter((word) => !FILLER.has(word));
  return kept.length > 0 && kept.length < words.length ? kept : null;
}

/** How many edits a word of `length` letters may be from what was meant. The native index uses the same rule. */
export function allowedEdits(length: number): number {
  return length < 4 ? 0 : length < 6 ? 1 : 2;
}

/**
 * The edits from `typed` to the nearest prefix of `word`, a swap of neighbours
 * counting as one; null past `limit`. The twin of `edits_to_prefix` in
 * `src-tauri/src/palette/spelling.rs`: both are held to `spelling_cases.json`.
 */
export function editsToPrefix(typed: string, word: string, limit: number): number | null {
  return distances(typed, word, limit)?.prefix ?? null;
}

/** The edits to the nearest prefix of `word`, and to all of it (`Infinity` when that is out of reach). */
function distances(typed: string, word: string, limit: number): { prefix: number; all: number } | null {
  const from = Array.from(typed);
  const whole = Array.from(word);
  const to = whole.slice(0, from.length + limit);
  if (from.length > to.length + limit) return null;
  let before: number[] = [];
  let previous = Array.from({ length: to.length + 1 }, (_, index) => index);
  for (let i = 1; i <= from.length; i++) {
    const row = [i];
    for (let j = 1; j <= to.length; j++) {
      let cost = Math.min(previous[j - 1] + (from[i - 1] === to[j - 1] ? 0 : 1), previous[j] + 1, row[j - 1] + 1);
      if (i > 1 && j > 1 && from[i - 1] === to[j - 2] && from[i - 2] === to[j - 1]) cost = Math.min(cost, before[j - 2] + 1);
      row.push(cost);
    }
    if (Math.min(...row) > limit && Math.min(...previous) > limit) return null;
    before = previous;
    previous = row;
  }
  const prefix = Math.min(...previous);
  return prefix <= limit ? { prefix, all: to.length < whole.length ? Infinity : previous[to.length] } : null;
}

/** The distinct words of some labels, most used first. */
export function vocabularyOf(texts: Iterable<string>): string[] {
  const counts = new Map<string, number>();
  for (const text of texts) {
    for (const word of fold(text).split(/[^\p{L}\p{N}]+/u)) {
      if (word.length >= 4) counts.set(word, (counts.get(word) ?? 0) + 1);
    }
  }
  return [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1)).map(([word]) => word);
}

/** Whether `typed` is one of `words` and then more, as `pusher` is `push`: another word. A doubled last letter is a slip. */
export function goesPast(typed: string, words: readonly string[]): boolean {
  return words.some((word) => word.length >= 4 && typed.length > word.length && typed.startsWith(word) && typed.slice(word.length) !== word.at(-1));
}

/** Whether `typed` is `word` with letters left out, two swapped, or one doubled. */
function isSlip(typed: string, word: string): boolean {
  const sorted = (text: string) => [...text].sort().join("");
  let at = 0;
  for (const letter of word) if (letter === typed[at]) at++;
  return at === typed.length || sorted(word) === sorted(typed)
    || (typed.length === word.length + 1 && [...typed].some((letter, at) => letter === typed[at + 1] && typed.slice(0, at) + typed.slice(at + 1) === word));
}

/**
 * `words` with each unknown one replaced by the nearest known word, or null
 * when none was. A word that goes on past a known one (`pusher`, `stager`) is
 * another word unless it is plainly a slip, and one with a synonym was
 * understood already. `strict` wants
 * one edit, the same first letter and a whole word: what was typed also reads
 * as an abbreviation.
 */
export function repairWords(words: readonly string[], vocabulary: readonly string[], strict = false): string[] | null {
  let changed = false;
  const repaired = words.map((typed) => {
    const letters = Array.from(typed).length;
    const limit = Math.min(allowedEdits(letters), strict ? 1 : 2);
    if (limit === 0 || letters > 40 || Object.hasOwn(SYNONYMS, typed) || vocabulary.some((word) => word.includes(typed))) return typed;
    const past = goesPast(typed, vocabulary);
    let best: { word: string; rank: number } | null = null;
    for (const word of vocabulary) {
      const near = distances(typed, word, limit);
      if (!near || (near.prefix > 1 && word[0] !== typed[0]) || (past && !isSlip(typed, word))) continue;
      if (strict && !(near.all <= limit && word[0] === typed[0])) continue;
      // `puhs` is `push` with two letters swapped before it is the start of `pulse`.
      const rank = near.prefix * 100 + (word[0] === typed[0] ? 0 : 50) + Math.min(near.all, 40);
      if (!best || rank < best.rank) best = { word, rank };
    }
    if (!best) return typed;
    changed = true;
    return best.word;
  });
  return changed ? repaired : null;
}
