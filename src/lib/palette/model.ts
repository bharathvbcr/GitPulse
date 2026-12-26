// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type Search from "@lucide/svelte/icons/search";
import { isRecord } from "../record";
import { ABBREVIATION, DETAIL, fold, LABEL_EXACT, LABEL_PREFIX, SCATTERED_CEILING, SCATTERED_NOISE, scoreWord, SURE_ABBREVIATION, TIER } from "./match";
import { MAX_QUERY_LENGTH, type PaletteMode } from "./modes";
import { alternatives, goesPast, repairWords, vocabularyOf, withoutFiller } from "./wording";

export { MAX_QUERY_LENGTH, PALETTE_MODES, modeLandsOnRepositoryPage, parsePaletteQuery, type PaletteMode } from "./modes";

export interface PaletteItem {
  id: string;
  label: string;
  description?: string;
  keywords?: string;
  icon: typeof Search;
  filePath?: string;
  shortcut?: string;
  category: string;
  badge?: string;
  disabledReason?: string;
  /** A mode change stays open; a dialog handoff closes before taking focus. */
  keepOpen?: boolean;
  closeBefore?: boolean;
  /** The mode this row came from, when it is shown in a list of another. */
  source?: PaletteMode;
  /** The heading this row is listed under, in a list that has headings. */
  group?: string;
  /** UTF-16 offsets to emphasise, when the row's own search says which matched. */
  labelMarks?: readonly number[];
  descriptionMarks?: readonly number[];
  /** What ⇧↵ copies. */
  copy?: { text: string; what: string };
  /** What ⌘↵ does: opens the row in the external editor. */
  openInEditor?: () => Promise<unknown>;
  action: () => unknown | Promise<unknown>;
}

export const PAGE_SIZE = 50;

export interface Usage { count: number; lastUsed: number }
export type Frecency = ReadonlyMap<string, Usage>;
export interface PaletteStorage { getItem(key: string): string | null; setItem(key: string, value: string): void }
export const FRECENCY_KEY = "gitpulse_palette_frecency";
const MAX_HISTORY = 120;

/** Accept the old count-only format, but never trust persisted value types. */
export function readFrecency(storage: PaletteStorage | null, now = Date.now()): Frecency {
  try {
    const raw = storage?.getItem(FRECENCY_KEY);
    if (!raw || raw.length > 100_000) return new Map();
    const data: unknown = JSON.parse(raw);
    if (!isRecord(data)) return new Map();
    const entries: Array<[string, Usage]> = [];
    for (const [id, value] of Object.entries(data)) {
      const count = typeof value === "number" ? value : isRecord(value) ? value.count : null;
      const lastUsed = isRecord(value) ? value.lastUsed : 0;
      if (!id || id.length > 2048 || typeof count !== "number" || !Number.isFinite(count) || count <= 0 ||
        typeof lastUsed !== "number" || !Number.isFinite(lastUsed) || lastUsed < 0) continue;
      entries.push([id, { count: Math.min(Math.floor(count), 10_000), lastUsed: Math.min(lastUsed, now) }]);
    }
    return new Map(entries.sort((a, b) => b[1].lastUsed - a[1].lastUsed).slice(0, MAX_HISTORY));
  } catch { return new Map(); }
}

export function recordFrecency(history: Frecency, id: string, storage: PaletteStorage | null, now = Date.now()): Frecency {
  const next = new Map(history);
  next.set(id, { count: Math.min((history.get(id)?.count ?? 0) + 1, 10_000), lastUsed: now });
  const bounded = new Map([...next].sort((a, b) => b[1].lastUsed - a[1].lastUsed).slice(0, MAX_HISTORY));
  // History is optional. Unavailable storage must not prevent an action.
  try { storage?.setItem(FRECENCY_KEY, JSON.stringify(Object.fromEntries(bounded))); } catch { /* keep the session history */ }
  return bounded;
}

function usageScore(usage: Usage | undefined, now: number): number {
  if (!usage) return 0;
  const days = Math.max(0, now - usage.lastUsed) / 86_400_000;
  return Math.log2(usage.count + 1) + 12 / (1 + days);
}

type Rankable = Pick<PaletteItem, "id" | "label" | "description" | "keywords" | "category" | "badge" | "disabledReason">;

export interface RankOptions {
  /** Whether a synonym, a dropped filler word or a repaired spelling may match (commands), or only what was typed (names). */
  meaning?: boolean;
  /** Whether letters off word starts match. Off for long lists searched along with others. */
  scatter?: boolean;
  now?: number;
}

export interface Ranking<T> {
  rows: Array<{ item: T; score: number }>;
  /** The spelling the first rows are for, when nothing has what was typed in one piece. */
  corrected: string | null;
}

/** The category of the commands that act on the repository rather than show it. */
export const CHANGES_REPOSITORY = "Git actions";

/** The most a row's own use adds: under one tier, so usage never beats relevance. */
const MAX_USAGE = 0.6 * TIER;
/** Synonyms sit below every literal match and above scattered letters. */
const MEANT_LABEL = DETAIL - 0.5 * TIER;
const MEANT_DETAIL = DETAIL - 0.9 * TIER;

/** Lists are rebuilt far less often than they are searched, so folding is kept per row. */
const foldedText = new WeakMap<Rankable, { label: string; detail: string }>();
function folded(item: Rankable) {
  let held = foldedText.get(item);
  if (!held) {
    held = { label: fold(item.label), detail: fold(`${item.description ?? ""} ${item.keywords ?? ""} ${item.category} ${item.badge ?? ""}`) };
    foldedText.set(item, held);
  }
  return held;
}

function scoreMeant(others: readonly string[], text: { label: string; detail: string }): number | null {
  let best: number | null = null;
  for (const other of others) {
    if (text.label.includes(other)) return MEANT_LABEL;
    if (text.detail.includes(other)) best = MEANT_DETAIL;
  }
  return best;
}

/** Every item matching all of `query`'s words, best first, with how well. Nothing typed ranks by use. */
export function rankScored<T extends Rankable>(
  items: readonly T[], query: string, history: Frecency = new Map(), { meaning = false, scatter = true, now = Date.now() }: RankOptions = {},
): Ranking<T> {
  const text = fold(query.trim().slice(0, MAX_QUERY_LENGTH));
  const typed = text.split(/\s+/).filter(Boolean);
  const seen = new Set<string>();
  const unique = items.filter((item) => !seen.has(item.id) && seen.add(item.id));

  const whole = ({ weakest }: { weakest: number }) => weakest >= SCATTERED_CEILING;
  const attempt = (words: readonly string[]) => {
    const phrase = words.join(" ");
    const others = meaning ? words.map(alternatives) : [];
    const ranked: Array<{ item: T; score: number; order: number; weakest: number }> = [];
    unique.forEach((item, order) => {
      const usage = usageScore(history.get(item.id), now);
      if (words.length === 0) {
        // Suggestions prefer what can run. Search keeps the rest findable, so
        // the reason they cannot run can be read.
        ranked.push({ item, score: usage - (item.disabledReason ? 1000 : 0), order, weakest: Infinity });
        return;
      }
      const own = folded(item);
      let sum = 0;
      let weakest = Infinity;
      for (let i = 0; i < words.length; i++) {
        let literal = scoreWord(words[i], item.label, own.label, own.detail, scatter);
        // `pusher` is not an abbreviation of "Push current branch".
        if (meaning && literal !== null && literal < SCATTERED_NOISE && goesPast(words[i], own.label.split(/[^\p{L}\p{N}]+/u))) literal = null;
        const meant = meaning && (literal === null || literal < MEANT_LABEL) ? scoreMeant(others[i], own) : null;
        if (literal === null && meant === null) return;
        const best = Math.max(literal ?? 0, meant ?? 0);
        weakest = Math.min(weakest, best);
        sum += best;
      }
      let score = sum / words.length;
      if (own.label === phrase) score = LABEL_EXACT;
      else if (words.length > 1 && own.label.includes(phrase)) score += TIER;
      // What changes the repository is named by its verb: "changes" asks to
      // see them before it asks to stage them.
      if (meaning && item.category === CHANGES_REPOSITORY && score < LABEL_PREFIX) score -= TIER / 10;
      ranked.push({ item, score: score + Math.min(MAX_USAGE, usage * 4), order, weakest });
    });
    const kept = ranked.some(whole) ? ranked.filter(({ weakest }) => weakest >= SCATTERED_NOISE) : ranked;
    return kept.sort((a, b) => b.score - a.score || a.order - b.order);
  };

  let ranked = attempt(typed);
  let corrected: string | null = null;
  // Letters scattered over a long label are the weakest evidence there is: the
  // words without their filler, or spelt right, come first where they match.
  if (meaning && typed.length > 0 && !ranked.some(whole)) {
    const bare = withoutFiller(typed);
    if (bare) ranked = attempt(bare);
    if (!ranked.some(({ weakest }) => weakest >= SURE_ABBREVIATION)) {
      const repaired = repairWords(bare ?? typed, vocabularyOf(unique.map((item) => `${item.label} ${item.keywords ?? ""}`)), ranked.some(({ weakest }) => weakest >= ABBREVIATION));
      if (repaired) {
        // A guess scores under what was typed outright, wherever lists are mixed.
        const found = attempt(repaired).filter(whole).map((row) => ({ ...row, score: row.score / 2 }));
        if (found.length > 0) {
          const named = new Set(found.map(({ item }) => item.id));
          ranked = [...found, ...ranked.filter(({ item, weakest }) => !named.has(item.id) && weakest >= ABBREVIATION)];
          corrected = repaired.join(" ");
        }
      }
    }
  }
  return { rows: ranked.map(({ item, score }) => ({ item, score })), corrected };
}

/** The items of {@link rankScored}, for a list that only needs the order. */
export function rankItems<T extends Rankable>(items: readonly T[], query: string, history: Frecency = new Map(), now = Date.now()): T[] {
  return rankScored(items, query, history, { now }).rows.map(({ item }) => item);
}

export function actionFailure(result: unknown): string | null {
  if (isRecord(result) && result.ok === false) {
    return typeof result.error === "string" && result.error ? result.error : "The action was canceled or didn't complete.";
  }
  return null;
}
