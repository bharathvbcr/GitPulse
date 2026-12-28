// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Words in the messages of every thread. A timeline this run has loaded is
 * searched here, whichever agent it belongs to; the saved transcripts of the
 * other local Claude Code threads are searched by the host. A thread on an SSH
 * host, or another agent's thread that is not loaded, has nothing here that can
 * be read, and is counted rather than left out in silence.
 */
import { isSavedAs } from "./rail";
import { backendOf, type ThreadRecord } from "./threads";
import type { MaviMessageHit, MaviMessageSearch, MaviSearchSessionsRequest, MaviSessionSearchHit, ThreadState } from "./types";

export const MIN_SEARCH_CHARS = 2;
export const MAX_SEARCH_CHARS = 200;
/** The host's own bounds (message_search.rs). */
const MAX_HOST_THREADS = 60;
const MAX_HITS_PER_THREAD = 3;
const MAX_HITS = 50;
const CONTEXT_CHARS = 70;

export interface MessageSearchRequest {
  readonly query: string;
  readonly threads: readonly { readonly key: string; readonly repoPath: string; readonly conversationId: string }[];
}

export interface MessageSearchResult {
  readonly hits: readonly MaviMessageHit[];
  /** Threads that were not searched, over SSH or with nothing to read. */
  readonly skipped: number;
  /** A search that stopped before it had read everything. */
  readonly partial: boolean;
}

/** Whether `query` is long enough, and short enough, to look for. */
export function searchable(query: string): boolean {
  const length = [...query.trim()].length;
  return length >= MIN_SEARCH_CHARS && length <= MAX_SEARCH_CHARS;
}

const oneLine = (text: string) => text.replace(/[\s\p{Cc}]/gu, " ");

/** The newest hits of one loaded timeline, newest first. */
export function searchTimeline(key: string, timeline: ThreadState, query: string): MaviMessageHit[] {
  // A case-insensitive pattern keeps positions in the text it matched, which
  // lower-casing the text does not.
  const pattern = new RegExp(query.trim().replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "iu");
  const hits: MaviMessageHit[] = [];
  let at: number | null = null;
  for (const item of timeline.items) {
    if (item.kind === "user") at = item.at;
    if (item.kind !== "user" && item.kind !== "assistant") continue;
    const found = pattern.exec(item.text);
    if (!found) continue;
    const end = found.index + found[0].length;
    hits.unshift({
      key,
      turn: item.turn,
      role: item.kind,
      at,
      before: oneLine([...item.text.slice(0, found.index)].slice(-CONTEXT_CHARS).join("")),
      matched: oneLine(found[0]),
      after: oneLine([...item.text.slice(end, end + CONTEXT_CHARS * 2)].slice(0, CONTEXT_CHARS).join("")),
    });
    if (hits.length > MAX_HITS_PER_THREAD) hits.pop();
  }
  return hits;
}

/** `loaded` answers a thread's timeline only when it holds the conversation. */
export async function searchMessages(
  query: string,
  records: readonly ThreadRecord[],
  loaded: (key: string) => ThreadState | null,
  askHost: (request: MessageSearchRequest) => Promise<MaviMessageSearch>,
): Promise<MessageSearchResult> {
  const hits: MaviMessageHit[] = [];
  const saved: { key: string; repoPath: string; conversationId: string; at: number }[] = [];
  let skipped = 0;
  for (const record of records) {
    const timeline = loaded(record.key);
    if (timeline) {
      hits.push(...searchTimeline(record.key, timeline, query));
    } else if (record.target.kind === "local" && backendOf(record) === "claude" && record.conversationId) {
      saved.push({ key: record.key, repoPath: record.target.root, conversationId: record.conversationId, at: record.lastActivityAt });
    } else {
      skipped += 1;
    }
  }
  let partial = saved.length > MAX_HOST_THREADS;
  if (saved.length > 0) {
    const threads = saved
      .sort((a, b) => b.at - a.at)
      .slice(0, MAX_HOST_THREADS)
      .map(({ key, repoPath, conversationId }) => ({ key, repoPath, conversationId }));
    const answer = await askHost({ query: query.trim(), threads });
    hits.push(...answer.hits);
    skipped += answer.unread.length;
    partial ||= answer.partial;
  }
  hits.sort((a, b) => (b.at ?? 0) - (a.at ?? 0));
  return { hits: hits.slice(0, MAX_HITS), skipped, partial };
}

/**
 * The same words in the index of saved conversations, which the person has to
 * turn on. A conversation that is a thread already was searched as one.
 */
export async function searchSaved(
  query: string,
  repoPath: string,
  records: readonly ThreadRecord[],
  askHost: (request: MaviSearchSessionsRequest) => Promise<MaviSessionSearchHit[]>,
): Promise<MaviSessionSearchHit[]> {
  const hits = await askHost({ query: query.trim(), repoPath });
  return hits.filter((hit) => !records.some((record) => isSavedAs(record, hit)));
}
