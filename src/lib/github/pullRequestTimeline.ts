// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the Conversation tab shows, worked out from one
 * `cmd_github_pr_conversation` answer: the merged timeline, the inline threads
 * by file, and what has to be said about anything GitHub did not return.
 *
 * Nothing here may turn missing data into silence. A section that failed, a
 * list that was cut and a count over a cut list each get their own words.
 */

import type { PrFact, PrTone } from "./prPresentation";
import { parseTimestamp } from "./prVelocity";
import type { PrIssueComment, PrReviewEntry, PrReviewThread, PullRequestConversation } from "./types";

/** Bodies drawn before "Show more": each one is its own render over IPC. */
export const BODIES_AT_ONCE = 20;
/** Replies of a thread drawn before the middle ones fold. */
const THREAD_REPLIES = 6;
const THREAD_TAIL = 4;
/** Lines of a diff hunk shown above a thread: GitHub ends the hunk on the line it is about. */
const HUNK_LINES = 6;

interface TimelineBase {
  /** Unique within the timeline even when GitHub repeats or omits an id. */
  readonly key: string;
  /** Epoch ms, or null when GitHub gave no usable time (a pending review). */
  readonly at: number | null;
}

export type TimelineEntry =
  | (TimelineBase & { readonly kind: "comment"; readonly comment: PrIssueComment })
  | (TimelineBase & { readonly kind: "review"; readonly review: PrReviewEntry })
  | (TimelineBase & { readonly kind: "envelopes"; readonly reviews: readonly PrReviewEntry[] });

/**
 * A "commented" review with no text of its own: only the wrapper GitHub puts
 * around inline comments, which the threads already show.
 */
export function isReviewEnvelope(review: PrReviewEntry): boolean {
  return review.state.trim().toUpperCase() === "COMMENTED" && !review.body.trim() && !review.body_truncated;
}

/**
 * Keys that survive a re-read, so a comment that arrives does not move what
 * the reader opened. The position is added only when an id is missing or repeats.
 */
function keyer(): (kind: string, id: string, index: number) => string {
  const seen = new Set<string>();
  return (kind, id, index) => {
    const plain = `${kind}:${id}`;
    const key = id && !seen.has(plain) ? plain : `${plain}:${index}`;
    seen.add(key);
    return key;
  };
}

/** Oldest first. Entries without a time go last, in the order GitHub gave them. */
export function buildTimeline(conversation: PullRequestConversation): TimelineEntry[] {
  const keyOf = keyer();
  const entries: TimelineEntry[] = [
    ...conversation.comments.map((comment, index) => ({
      kind: "comment" as const,
      key: keyOf("comment", comment.id, index),
      at: parseTimestamp(comment.created_at),
      comment,
    })),
    ...conversation.reviews.map((review, index) => ({
      kind: "review" as const,
      key: keyOf("review", review.id, index),
      at: parseTimestamp(review.submitted_at),
      review,
    })),
  ];
  // `sort` is stable, so equal and missing times keep their order.
  entries.sort((a, b) => {
    if (a.at === null || b.at === null) return a.at === b.at ? 0 : a.at === null ? 1 : -1;
    return a.at - b.at;
  });
  const folded: TimelineEntry[] = [];
  for (const entry of entries) {
    if (entry.kind !== "review" || !isReviewEnvelope(entry.review)) {
      folded.push(entry);
      continue;
    }
    const last = folded.at(-1);
    if (last?.kind === "envelopes") folded[folded.length - 1] = { ...last, reviews: [...last.reviews, entry.review] };
    else folded.push({ kind: "envelopes", key: entry.key, at: entry.at, reviews: [entry.review] });
  }
  return folded;
}

/** Whether drawing the entry renders a body: a hidden comment or a bare verdict does not. */
function drawsBody(entry: TimelineEntry): boolean {
  if (entry.kind === "comment") return !entry.comment.minimized_reason;
  return entry.kind === "review" && entry.review.body.trim() !== "";
}

/**
 * The newest entries that need at most `bodies` renders, still oldest first,
 * and how many earlier ones were left out. The end is what a reader comes for.
 */
export function latestEntries(
  entries: readonly TimelineEntry[],
  bodies: number,
): { readonly hidden: number; readonly shown: readonly TimelineEntry[] } {
  let start = entries.length;
  let used = 0;
  while (start > 0) {
    if (drawsBody(entries[start - 1])) {
      if (used >= bodies) break;
      used += 1;
    }
    start -= 1;
  }
  return { hidden: start, shown: entries.slice(start) };
}

/** Resolved and outdated threads start folded; both still say which they are. */
export function startsFolded(thread: PrReviewThread): boolean {
  return thread.resolved || thread.outdated;
}

export interface ThreadItem {
  readonly key: string;
  readonly thread: PrReviewThread;
}

export interface ThreadFile {
  readonly path: string;
  readonly unresolved: number;
  readonly threads: readonly ThreadItem[];
}

/** Threads by file, each file's in line order. Files with something open come first. */
export function groupThreads(threads: readonly PrReviewThread[]): ThreadFile[] {
  const keyOf = keyer();
  const files = new Map<string, ThreadItem[]>();
  threads.forEach((thread, index) => {
    const item = { key: keyOf("thread", thread.id, index), thread };
    const held = files.get(thread.path);
    if (held) held.push(item);
    else files.set(thread.path, [item]);
  });
  const open = (items: readonly ThreadItem[]) => items.some((item) => !startsFolded(item.thread));
  return [...files]
    .sort(([a, inA], [b, inB]) => Number(open(inB)) - Number(open(inA)) || (a < b ? -1 : a > b ? 1 : 0))
    .map(([path, items]) => ({
      path,
      unresolved: items.filter((item) => !item.thread.resolved).length,
      threads: [...items].sort((a, b) => (a.thread.line ?? 0) - (b.thread.line ?? 0)),
    }));
}

/** The first files and threads that need at most `bodies` renders, and how many threads that leaves out. */
export function threadsWithin(
  files: readonly ThreadFile[],
  bodies: number,
): { readonly hidden: number; readonly shown: readonly ThreadFile[] } {
  const shown: ThreadFile[] = [];
  let used = 0;
  let hidden = 0;
  for (const file of files) {
    const kept: ThreadItem[] = [];
    for (const item of file.threads) {
      const { head, tail } = replyWindow(item.thread.comments, false);
      const cost = startsFolded(item.thread) ? 0 : head.length + tail.length;
      // Once one is held back, so is everything after it: a gap would not be visible.
      if (hidden > 0 || (used > 0 && used + cost > bodies)) hidden += 1;
      else {
        used += cost;
        kept.push(item);
      }
    }
    if (kept.length > 0) shown.push({ ...file, threads: kept });
  }
  return { hidden, shown };
}

/** Which replies of a thread to draw: the question and the latest answers, unless opened in full. */
export function replyWindow<T>(
  comments: readonly T[],
  whole: boolean,
): { readonly head: readonly T[]; readonly hidden: number; readonly tail: readonly T[] } {
  if (whole || comments.length <= THREAD_REPLIES) return { head: comments, hidden: 0, tail: [] };
  return {
    head: comments.slice(0, 1),
    hidden: comments.length - 1 - THREAD_TAIL,
    tail: comments.slice(-THREAD_TAIL),
  };
}

export interface HunkLine {
  readonly text: string;
  readonly kind: "add" | "del" | "context";
}

/** The end of a thread's diff hunk, without its `@@` header. */
export function hunkTail(hunk: string, max = HUNK_LINES): HunkLine[] {
  const lines = hunk.replace(/\r?\n$/, "").split(/\r?\n/);
  if (lines[0]?.startsWith("@@") || lines[0] === "") lines.shift();
  return lines.slice(-max).map((text) => ({
    text,
    kind: text.startsWith("+") ? "add" : text.startsWith("-") ? "del" : "context",
  }));
}

export function threadLineLabel(thread: PrReviewThread): string {
  if (thread.line === null) return "Whole file";
  if (thread.start_line !== null && thread.start_line !== thread.line) return `Lines ${thread.start_line}–${thread.line}`;
  return `Line ${thread.line}`;
}

const REVIEW_STATES: Readonly<Record<string, readonly [string, PrTone]>> = {
  APPROVED: ["Approved", "ok"],
  CHANGES_REQUESTED: ["Changes requested", "danger"],
  COMMENTED: ["Reviewed", "neutral"],
  DISMISSED: ["Review dismissed", "neutral"],
  PENDING: ["Not submitted, only you can see it", "warn"],
};

export function reviewStateFact(state: string): PrFact {
  const known = REVIEW_STATES[state.trim().toUpperCase()];
  return known ? { label: known[0], tone: known[1] } : { label: "Review state unknown", tone: "unknown" };
}

const ASSOCIATIONS: Readonly<Record<string, string>> = {
  OWNER: "Owner",
  MEMBER: "Member",
  COLLABORATOR: "Collaborator",
  CONTRIBUTOR: "Contributor",
  FIRST_TIME_CONTRIBUTOR: "First-time contributor",
  FIRST_TIMER: "First-time contributor",
};

/** How the author relates to the repository; empty when GitHub names no relation. */
export function associationLabel(association: string): string {
  return ASSOCIATIONS[association.trim().toUpperCase()] ?? "";
}

/** "Hidden on GitHub as off topic". */
export function hiddenLabel(reason: string): string {
  return `Hidden on GitHub as ${reason.trim().toLowerCase().replace(/[_-]+/g, " ")}`;
}

const SECTION_NAMES: Readonly<Record<string, string>> = {
  comments: "Comments",
  reviews: "Reviews",
  threads: "Inline threads",
};

/** Everything the reader is not being shown, one sentence each. Empty only for a complete answer. */
export function conversationNotices(conversation: PullRequestConversation): string[] {
  const notices = conversation.partial_sections.map(
    (section) => `${SECTION_NAMES[section] ?? "Part of the conversation"} couldn't be read, so this is not everything.`,
  );
  if (notices.length > 0 && conversation.error) notices.push(conversation.error);
  let named = false;
  const cut = (shown: number, total: number, what: string) => {
    if (total <= shown) return;
    named = true;
    notices.push(`Showing the latest ${shown} of ${total} ${what}.`);
  };
  cut(conversation.comments.length, conversation.comments_total, "comments");
  cut(conversation.reviews.length, conversation.reviews_total, "reviews");
  cut(conversation.threads.length, conversation.threads_total, "inline threads");
  if (conversation.truncated && !named) {
    notices.push("Some of the text or replies were left out. Open the pull request on GitHub for the rest.");
  }
  return notices;
}

/** True only when everything was read and there was nothing in it. */
export function isConversationEmpty(conversation: PullRequestConversation): boolean {
  return (
    conversation.available &&
    !conversation.truncated &&
    conversation.partial_sections.length === 0 &&
    conversation.comments.length + conversation.reviews.length + conversation.threads.length === 0 &&
    conversation.comments_total + conversation.reviews_total + conversation.threads_total === 0
  );
}

/** The unresolved count in words; null when there are no threads to count. */
export function unresolvedFact(conversation: PullRequestConversation): PrFact | null {
  if (conversation.partial_sections.includes("threads")) return { label: "Unresolved threads unknown", tone: "unknown" };
  const count = conversation.unresolved_threads;
  if (conversation.threads_total > conversation.threads.length) {
    return count > 0
      ? { label: `At least ${count} unresolved`, tone: "warn" }
      : { label: "None unresolved in the latest threads", tone: "unknown" };
  }
  if (conversation.threads.length === 0) return null;
  return count > 0 ? { label: `${count} unresolved`, tone: "warn" } : { label: "All threads resolved", tone: "ok" };
}
