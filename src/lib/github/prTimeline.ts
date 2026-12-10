/**
 * Pure helpers for the unified pull-request conversation timeline:
 * filtering, bounded 3-line diff hunk previews, in-place thread state
 * synchronization across Conversation and Files tabs, inline review
 * payload mapping, and agent prompt formatting.
 */

import type { ReviewComment } from "../diff/reviewComments";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import type {
  PrInlineReviewComment,
  PrReviewThread,
  PrTimelineEvent,
  PullRequestTimeline,
} from "./types";

export type TimelineFilter = "all" | "unresolved" | "resolved" | "checks";

/** Filters chronological timeline events by the active filter chip. */
export function filterTimelineEvents(
  timeline: PullRequestTimeline,
  filter: TimelineFilter,
): PrTimelineEvent[] {
  if (filter === "all") return timeline.events;
  if (filter === "checks") {
    return timeline.events.filter((e) => e.kind === "check");
  }
  const byId = new Map(timeline.review_threads.map((t) => [t.id, t]));
  return timeline.events.filter((e) => {
    if (e.kind !== "review_thread" || !e.thread_id) return false;
    const thread = byId.get(e.thread_id);
    if (!thread) return false;
    return filter === "unresolved" ? !thread.is_resolved : thread.is_resolved;
  });
}

/**
 * Returns the trailing `maxLines` (default 3) of a GitHub review thread's
 * `diff_hunk`, where the anchored line sits.
 */
export function diffHunkPreview(diffHunk: string, maxLines = 3): string[] {
  const trimmed = diffHunk.trimEnd();
  if (!trimmed) return [];
  const lines = trimmed.split(/\r?\n/).filter((line) => !line.startsWith("@@"));
  if (lines.length <= maxLines) return lines;
  return lines.slice(lines.length - maxLines);
}

/**
 * Updates one thread's resolution state in-place so both Conversation and
 * Files tabs reflect the change immediately without reloading the panel.
 */
export function applyThreadResolved(
  timeline: PullRequestTimeline,
  threadId: string,
  resolved: boolean,
): PullRequestTimeline {
  const review_threads = timeline.review_threads.map((t) =>
    t.id === threadId ? { ...t, is_resolved: resolved } : t,
  );
  const events = timeline.events.map((e) =>
    e.kind === "review_thread" && e.thread_id === threadId
      ? { ...e, state: resolved ? "RESOLVED" : "UNRESOLVED" }
      : e,
  );
  const resolved_thread_count = review_threads.filter((t) => t.is_resolved).length;
  const unresolved_thread_count = review_threads.length - resolved_thread_count;
  return {
    ...timeline,
    events,
    review_threads,
    resolved_thread_count,
    unresolved_thread_count,
  };
}

/**
 * Appends a newly published reply to a thread in-place so both Conversation
 * and Files tabs display it immediately.
 */
export function applyThreadReply(
  timeline: PullRequestTimeline,
  threadId: string,
  body: string,
  author = "you",
): PullRequestTimeline {
  const now = new Date().toISOString();
  const reply = {
    id: `local-reply-${Date.now()}`,
    author,
    body: body.trim(),
    created_at: now,
    url: "",
  };
  const review_threads = timeline.review_threads.map((t) =>
    t.id === threadId ? { ...t, comments: [...t.comments, reply] } : t,
  );
  return { ...timeline, review_threads };
}

/** Appends a newly published top-level PR conversation comment in-place. */
export function applyTopLevelComment(
  timeline: PullRequestTimeline,
  body: string,
  author = "you",
): PullRequestTimeline {
  const now = new Date().toISOString();
  const nextEvent: PrTimelineEvent = {
    id: `local-comment-${Date.now()}`,
    kind: "comment",
    created_at: now,
    author,
    title: "Commented",
    body: body.trim(),
    oid: null,
    state: null,
    url: null,
    thread_id: null,
  };
  return {
    ...timeline,
    events: [...timeline.events, nextEvent],
  };
}

/**
 * Maps local `ReviewComment` entries anchored in `UnifiedPatchView` to the
 * wire shape expected by `PrAction::InlineReview` (GitHub REST review API).
 */
export function toInlineReviewComments(
  comments: readonly ReviewComment[],
): PrInlineReviewComment[] {
  return comments.map((c) => {
    const side: "LEFT" | "RIGHT" = c.side === "old" ? "LEFT" : "RIGHT";
    const wire: PrInlineReviewComment = {
      path: c.filePath,
      line: c.endLine,
      side,
      body: c.note,
    };
    if (c.startLine < c.endLine) {
      wire.start_line = c.startLine;
      wire.start_side = side;
    }
    return wire;
  });
}

/**
 * Formats one GitHub review thread (file anchor, diff hunk excerpt, and all
 * replies) into a bounded, control-char-safe prompt for an agent session.
 */
export function formatReviewThreadForAgent(
  thread: PrReviewThread,
  prNumber: number,
): string {
  const line = thread.line ?? thread.original_line;
  const anchor = line ? `${safeText(thread.path)}:${line}` : safeText(thread.path);
  const status = thread.is_resolved ? "resolved" : "unresolved";
  const parts: string[] = [
    `Please address this ${status} GitHub review thread on PR #${prNumber} at ${anchor}:`,
  ];

  const preview = diffHunkPreview(thread.diff_hunk, 6);
  if (preview.length > 0) {
    parts.push(["```diff", ...preview.map((l) => safeText(l)), "```"].join("\n"));
  }

  const encoder = new TextEncoder();
  for (const comment of thread.comments) {
    const who = safeText(comment.author || "reviewer");
    const block = `@${who}: ${safeText(comment.body)}`;
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    if (encoder.encode(candidate).length <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(block);
    } else {
      break;
    }
  }
  return parts.join("\n\n");
}
