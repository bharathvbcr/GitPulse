// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the board fetches while a search or filter is active, and what it can
 * then say about coverage.
 *
 * Without one the board reads one page per column. With one it reads a
 * single status-less candidate set instead — the scope's tasks in board
 * order, 200 at a time — so the filters (`taskQuery.cardMatchesQuery`,
 * which the Filters bar writes) and the ranking (`taskRank.ts`) reach every
 * loaded task, not just each column's first page. Beside it, one full-text
 * request for each of the search's most selective words (`serverWords`, at
 * most `MAX_SERVER_WORDS`) finds tasks whose description says it, which no
 * card carries, so a task whose description alone holds two of the words is
 * still a full match. Each request has its own cursor and total; per-synonym
 * fan-out would multiply requests and make paging incoherent.
 *
 * Typing re-ranks without a request: the fetch key only changes with the
 * scope, the server word and a single-repository narrowing. A new server word
 * on the same scope re-reads only the full-text request (`retextCandidates`):
 * the scope's tasks do not depend on it, so they stay loaded.
 */
import type { Page, Repository, Scope, TaskCard } from "./client";
import { STATUSES, type TaskStatus } from "./vocabulary";
import { isEmptyQuery, repositoryMatches, type ParsedTaskQuery } from "./taskQuery";
import { fold, stem, STOPWORDS, words as lexiconWords } from "./taskLexicon";
import { MAX_COLUMN_PAGES, reloadPaged } from "./boardPaging";
import { plural } from "../format";

/**
 * One candidate page: the store's maximum. dc-store clamps `items.list` to
 * 200 rows (and about 2 MiB) a page, so every task past it is another
 * request with the cursor the page before it returned.
 */
export const CANDIDATE_PAGE = 200;
/**
 * Where loading more candidates stops; past it the reader narrows instead.
 * Every loaded card is drawn (the board does not virtualize) and re-ranked
 * on each keystroke; ranking is held to a frame budget at this size
 * (`taskRank.test.ts`), rendering beyond it is not measured.
 */
export const MAX_CANDIDATES = 2000;

export interface SearchPlan {
  mode: "browse" | "search";
  /** The scope the candidate requests read; narrower than the board's for a single repository. */
  scope: Scope;
  /** The words sent to the store's full-text index, one request each, most selective first. */
  words: string[];
  /** The words come from phrases alone, which must be in a title or a label: the reads find titles, not descriptions. */
  phraseWords: boolean;
  /** Changes exactly when the candidates must be fetched again. */
  key: string;
  /**
   * Changes when the scope's tasks must be read again: the read scope, not the
   * words. Under the same `broadKey` a new `key` reads only the new words.
   */
  broadKey: string;
}

/**
 * A word as the store's prefix search is best asked for it: the common prefix
 * of the word and its stem, so "dependencies" still finds "dependency" (at
 * least three letters, or the whole word when it is shorter).
 */
function storePrefix(word: string): string {
  const root = stem(word);
  let prefix = 0;
  while (prefix < root.length && prefix < word.length && root[prefix] === word[prefix]) prefix++;
  return word.slice(0, Math.max(prefix, Math.min(word.length, 3)));
}

/**
 * Every word a prefix-AND store search can be sent without losing a match:
 * the required words and the phrases' words (`ParsedTaskQuery.text`), split
 * the way the store splits them (letters and digits; "getUser" stays one
 * word, as the store's index keeps it), folded, each trimmed to its stem
 * prefix (`storePrefix`). Stopwords are left out — the store would demand
 * "the" of every row — unless they are all the search has. The archive
 * sends these; the board sends a few of them, one request each (`serverWords`).
 */
export function storeWords(parsed: ParsedTaskQuery): string[] {
  const tokens = [...fold(parsed.text).matchAll(/[\p{L}\p{N}]+/gu)].map((match) => match[0]);
  const meaningful = tokens.filter((token) => !STOPWORDS.has(token));
  return [...new Set((meaningful.length ? meaningful : tokens).map(storePrefix))].filter((word) => word.length >= 2);
}

/** The store words, space-joined: the archive's search text. */
export function storeText(parsed: ParsedTaskQuery): string {
  return storeWords(parsed).join(" ");
}

/**
 * The ranking words (`taskLexicon.words`, as `ParsedTaskQuery.words` holds
 * them) that every row of a `storeText` search already matched, descriptions
 * included: each word of the text sent, the stopwords it left out aside.
 */
export function storeCredited(parsed: ParsedTaskQuery): Set<string> {
  const all = lexiconWords(parsed.text);
  const meaningful = all.filter((word) => !STOPWORDS.has(word));
  return new Set(meaningful.length ? meaningful : all);
}

/** The most full-text requests one search makes beside the scope's own read. */
export const MAX_SERVER_WORDS = 3;

/**
 * The words the store is asked for, one request each, so its full-text index
 * can find tasks whose *description* says them — the board's cards do not
 * carry descriptions. Each request's hits are credited to its own word
 * (`taskRank`'s `storeMatched`), so a task whose description alone holds
 * "segfault" and "kernel" matches both.
 *
 * One request per word, not one for them all: the store ANDs what it is
 * given, and a task whose title says "sign-in" (a related word for "login")
 * while its description says "crash" must still be found for "login crash".
 * The longest required words are the most selective; each goes as the common
 * prefix of the word and its stem, so "dependencies" still finds
 * "dependency". An `OR` alternative is never one, since the other side may
 * be the one that holds. Without a required word, the phrases' words are
 * sent (`phrase`): a phrase must be in a title or a label, so those reads
 * find titles past what is loaded, not descriptions.
 */
export function serverWords(parsed: ParsedTaskQuery): { words: string[]; phrase: boolean } {
  const free = parsed.words;
  if (!free) return { words: [], phrase: false };
  const required = free.clauses.filter((clause) => clause.length === 1).map((clause) => clause[0]);
  const phrase = required.length === 0;
  const candidates = (phrase ? free.phrases.flatMap((text) => text.split(" ")) : required)
    .filter((word) => !STOPWORDS.has(word) && /^[\p{L}\p{N}]+$/u.test(word))
    .map((word, index) => ({ word, index }))
    // Longest first; on a tie, the word typed first.
    .sort((a, b) => b.word.length - a.word.length || a.index - b.index)
    .map((entry) => storePrefix(entry.word))
    .filter((word) => word.length >= 2);
  // A word that is a prefix of one already sent adds nothing the store would not return again.
  const words: string[] = [];
  for (const word of candidates) {
    if (words.length >= MAX_SERVER_WORDS) break;
    if (!words.some((sent) => sent.startsWith(word) || word.startsWith(sent))) words.push(word);
  }
  return { words, phrase: phrase && words.length > 0 };
}

/**
 * The repository a global search can be read from instead of every task: a
 * single positive `repo:` that is a loaded repository's id (the Filters bar's
 * select writes ids), or that exactly one repository of a fully loaded
 * catalog answers to (`repositoryMatches`, the filter's own test). Anything
 * less certain stays global and is filtered locally, because a narrower read
 * would silently drop matching tasks.
 */
function narrowedRepository(parsed: ParsedTaskQuery, repositories: readonly Pick<Repository, "id" | "name" | "identity_key">[], catalogComplete: boolean): string | null {
  const repos = parsed.terms.filter((term) => term.key === "repo");
  if (repos.length !== 1 || repos[0].negated) return null;
  const value = repos[0].value;
  const byId = repositories.find((repo) => repo.id.toLowerCase() === value);
  if (byId) return byId.id;
  if (!catalogComplete) return null;
  const named = repositories.filter((repo) => repositoryMatches(repo, value));
  return named.length === 1 ? named[0].id : null;
}

/**
 * The fetch a search needs. Inside a workspace or repository board the scope is kept: a repository read there could reach past the workspace.
 *
 * `hidingRepositories` is a filter like any other (`taskHiddenRepositories.ts`):
 * a column page that holds a hidden repository's tasks would count them in a
 * total the board cannot show, so the board reads candidates instead.
 */
export function planSearch(
  scope: Scope,
  parsed: ParsedTaskQuery,
  repositories: readonly Pick<Repository, "id" | "name" | "identity_key">[],
  catalogComplete: boolean,
  hidingRepositories = false,
): SearchPlan {
  if (isEmptyQuery(parsed) && !hidingRepositories) return { mode: "browse", scope, words: [], phraseWords: false, key: "browse", broadKey: "browse" };
  const narrowed = scope.kind === "global" ? narrowedRepository(parsed, repositories, catalogComplete) : null;
  const target: Scope = narrowed ? { kind: "repository", id: narrowed } : scope;
  const { words, phrase } = serverWords(parsed);
  return { mode: "search", scope: target, words, phraseWords: phrase, key: JSON.stringify(["search", target, [...words].sort()]), broadKey: JSON.stringify(["search", target]) };
}

/** One request's progress through its pages. */
export interface CandidateSource { total: number; loaded: number; cursor: string | null }

export interface CandidateSet {
  /** Every candidate, in board order, deduplicated by id. */
  cards: TaskCard[];
  /** The scope's tasks, paged. */
  broad: CandidateSource;
  /** Each server word's full-text request, by word. */
  text: Readonly<Record<string, CandidateSource>>;
  /** Ids each word's full-text request returned, by word. */
  textHits: ReadonlyMap<string, ReadonlySet<string>>;
  /** Ids the scope's own pages returned; a card outside it came only from a full-text request. */
  broadIds: ReadonlySet<string>;
}

/** Pages of full-text requests, by the word each was read for. */
export type TextPages = Readonly<Record<string, Page<TaskCard>>>;

function source(previous: CandidateSource | null, page: Page<TaskCard>): CandidateSource {
  return { total: page.total, loaded: (previous?.loaded ?? 0) + page.items.length, cursor: page.has_more ? page.next_cursor : null };
}

function boardOrder(a: TaskCard, b: TaskCard): number {
  return a.position - b.position || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/** `previous` with the next pages folded in; a source with no page stays as it was. */
export function mergeCandidates(previous: CandidateSet | null, broad: Page<TaskCard> | null, text: TextPages = {}): CandidateSet {
  const byId = new Map((previous?.cards ?? []).map((card) => [card.id, card]));
  for (const card of broad?.items ?? []) byId.set(card.id, card);
  const sources: Record<string, CandidateSource> = { ...(previous?.text ?? {}) };
  const hits = new Map<string, ReadonlySet<string>>(previous?.textHits ?? []);
  for (const [word, page] of Object.entries(text)) {
    sources[word] = source(previous?.text[word] ?? null, page);
    const ids = new Set(hits.get(word) ?? []);
    for (const card of page.items) { byId.set(card.id, card); ids.add(card.id); }
    hits.set(word, ids);
  }
  const broadIds = new Set(previous?.broadIds ?? []);
  for (const card of broad?.items ?? []) broadIds.add(card.id);
  return {
    cards: [...byId.values()].sort(boardOrder),
    broad: broad ? source(previous?.broad ?? null, broad) : previous?.broad ?? { total: 0, loaded: 0, cursor: null },
    text: sources,
    textHits: hits,
    broadIds,
  };
}

/** Whether the store's full-text search matched `typed` for this card: a hit of a sent word `typed` starts with. */
export function textMatched(set: CandidateSet, cardId: string, typed: string): boolean {
  for (const [word, ids] of set.textHits) if (typed.startsWith(word) && ids.has(cardId)) return true;
  return false;
}

/**
 * `set` asked for new server words: the scope's tasks kept as loaded (they
 * do not depend on the words), each word still asked for kept as read, the
 * others' requests and the cards only they found dropped, and each new
 * word's first page read. Typing another word on a board of thousands is one
 * request, not a re-read from page one that shrank the searched set to 200
 * until the fill caught up.
 */
export async function retextCandidates(set: CandidateSet, words: readonly string[], read: CandidateRead): Promise<CandidateSet> {
  const keep = words.filter((word) => word in set.text);
  const text: Record<string, CandidateSource> = {};
  const hits = new Map<string, ReadonlySet<string>>();
  for (const word of keep) { text[word] = set.text[word]; hits.set(word, set.textHits.get(word) ?? new Set()); }
  const found = new Set([...hits.values()].flatMap((ids) => [...ids]));
  const kept: CandidateSet = {
    cards: set.cards.filter((card) => set.broadIds.has(card.id) || found.has(card.id)),
    broad: set.broad,
    text,
    textHits: hits,
    broadIds: set.broadIds,
  };
  const fresh = words.filter((word) => !(word in set.text));
  if (!fresh.length) return kept;
  const pages = await Promise.all(fresh.map(async (word) => [word, await read(word, undefined)] as const));
  return mergeCandidates(kept, null, Object.fromEntries(pages));
}

/** Whether every task in the searched scope is loaded. */
export function candidatesComplete(set: CandidateSet): boolean {
  return set.broad.cursor === null;
}

function textCursors(set: CandidateSet): boolean {
  return Object.values(set.text).some((entry) => entry.cursor !== null);
}

/** Whether another page can be read without passing `MAX_CANDIDATES`. */
export function canLoadMore(set: CandidateSet): boolean {
  return (set.broad.cursor !== null || textCursors(set)) && set.cards.length < MAX_CANDIDATES;
}

/** One candidate page: `query` is "" for the scope's tasks, or a server word. */
export type CandidateRead = (query: string, cursor: string | undefined) => Promise<Page<TaskCard>>;

/**
 * The candidates read again as far as they were loaded (`reloadPaged`), so a
 * refresh after any write — an agent's over MCP included — keeps the pages
 * the reader asked for instead of snapping back to the first one.
 * `MAX_RELOAD_PAGES` pages of `CANDIDATE_PAGE` reach past `MAX_CANDIDATES`.
 */
export async function reloadCandidates(read: CandidateRead, words: readonly string[], previous: CandidateSet | null): Promise<CandidateSet> {
  const [broad, ...text] = await Promise.all([
    reloadPaged((cursor) => read("", cursor), previous?.broad.loaded ?? 0, CANDIDATE_PAGE),
    ...words.map(async (word) => [word, await reloadPaged((cursor) => read(word, cursor), previous?.text[word]?.loaded ?? 0, CANDIDATE_PAGE)] as const),
  ]);
  return mergeCandidates(null, broad, Object.fromEntries(text));
}

/** The next page of each source that has one, folded into `set`. */
export async function nextCandidates(set: CandidateSet, words: readonly string[], read: CandidateRead): Promise<CandidateSet> {
  const [broad, ...text] = await Promise.all([
    set.broad.cursor ? read("", set.broad.cursor) : null,
    ...words.map(async (word) => {
      const cursor = set.text[word]?.cursor;
      return cursor ? [[word, await read(word, cursor)] as const] : [];
    }),
  ]);
  return mergeCandidates(set, broad, Object.fromEntries(text.flat()));
}

function cursors(set: CandidateSet): string {
  return JSON.stringify([set.broad.cursor, Object.entries(set.text).map(([word, entry]) => [word, entry.cursor])]);
}

/**
 * Every remaining page, one after another, until the scope is loaded or
 * `MAX_CANDIDATES` is reached. Sequential by necessity — a cursor only comes
 * back with the page before it — and it keeps the load to one request per
 * source at a time. `onPage` sees each step as it lands, so the board fills
 * as it goes; it returns false to stop (the scope changed, or the reader
 * stopped). A store whose cursors stop advancing ends the walk, and so does
 * `MAX_COLUMN_PAGES`, so a misbehaving store cannot spin it.
 */
export async function readAllCandidates(set: CandidateSet, words: readonly string[], read: CandidateRead, onPage: (next: CandidateSet) => boolean): Promise<CandidateSet> {
  let current = set;
  for (let pages = 0; canLoadMore(current) && pages < MAX_COLUMN_PAGES; pages++) {
    const next = await nextCandidates(current, words, read);
    const advanced = cursors(next) !== cursors(current);
    current = next;
    if (!onPage(next) || !advanced) break;
  }
  return current;
}

/**
 * The candidates as the board's columns: each status's cards in board order.
 * Totals are the loaded counts; nothing pages per column in search mode.
 */
export function bucketByStatus(cards: readonly TaskCard[]): Partial<Record<TaskStatus, Page<TaskCard>>> {
  const columns: Partial<Record<TaskStatus, Page<TaskCard>>> = {};
  for (const status of STATUSES) {
    const items = cards.filter((card) => card.status === status);
    columns[status] = { items, total: items.length, shown: items.length, has_more: false, next_cursor: null };
  }
  return columns;
}

export interface SearchReport {
  matched: number;
  set: CandidateSet;
  /** The plan's server words (`SearchPlan.words`). */
  words: readonly string[];
  /** They come from phrases alone (`SearchPlan.phraseWords`). */
  phraseWords?: boolean;
  relaxed: boolean;
  /** Whether ranking reorders the board (a search with words, sorted by relevance). */
  ranked: boolean;
}

const fmt = (n: number) => n.toLocaleString("en-US");

/**
 * The coverage line under the search box. A partial answer always says it is
 * partial and how to widen it; it never reads as everything that matches.
 */
export function describeSearch(report: SearchReport): string {
  const { set } = report;
  const parts: string[] = [];
  const searched = candidatesComplete(set)
    ? `all ${plural(set.broad.total, "task")}`
    : `${fmt(set.broad.loaded)} of ${fmt(set.broad.total)} tasks`;
  parts.push(`${plural(report.matched, "match", "matches")} in ${searched}`);
  if (report.relaxed) parts.push("no task has every word, so these have some of them");
  if (report.words.length) {
    const each = report.words.map((word) => {
      const entry = set.text[word];
      const count = entry ? (entry.cursor ? `${fmt(entry.loaded)} of ${fmt(entry.total)}` : fmt(entry.total)) : "0";
      return `“${word}…” (${count})`;
    });
    // A phrase must be in a title or a label: a description hit alone is never one.
    parts.push(`${report.phraseWords ? "titles past the loaded tasks" : "descriptions"} searched for ${each.join(", ")}`);
  }
  if (report.ranked) parts.push("ranked by title, labels, type, owner and repository, with word forms, related words and close spellings");
  if (!candidatesComplete(set)) {
    parts.push(set.cards.length >= MAX_CANDIDATES
      ? `stopped at ${fmt(MAX_CANDIDATES)} loaded tasks — narrow with repo: or label: to reach the rest`
      : "more may match: load more tasks to search them");
  }
  return parts.join(" · ");
}
