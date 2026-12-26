// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the Dashboard's cards say, as pure functions over data the app already
 * holds: how a pull request ranks, how old things are, which deadline is next.
 *
 * Every count here is a count of the list it is given. Whether that list is
 * all there is (truncated, not read yet, failed) belongs to the source, and
 * the card states it.
 */
import type { LiveSessionFacet } from "../insights/types";
import type { AgentRow, AttentionReason } from "../agents/plane";
import type { BranchInfo } from "../branches/types";
import type { PullRequestInfo } from "../github/types";
import { parseTimestamp } from "../github/prVelocity";
import { prIsFailing } from "../github/remoteFilter";
import type { IssueInfo } from "../ops/model";
import type { TaskCard } from "../workbench/client";
import { dueState } from "../workbench/taskOrganize";
import type { TaskStatus } from "../workbench/vocabulary";
import { measuredDirty, type WorkRow, type WorktreeBinding } from "./projection";

/**
 * How a segment is painted. State uses the status roles; an order (age,
 * progress) uses one hue in four steps, `step4` the strongest.
 */
export type SegmentFill =
  | "danger" | "warn" | "ok" | "info" | "accent" | "neutral" | "unknown"
  | "step1" | "step2" | "step3" | "step4";

export interface Segment {
  key: string;
  label: string;
  count: number;
  fill: SegmentFill;
}

export const SEGMENT_CLASS: Readonly<Record<SegmentFill, string>> = {
  danger: "bg-danger",
  warn: "bg-warn",
  ok: "bg-ok",
  info: "bg-info",
  accent: "bg-accent",
  neutral: "bg-edgeStrong",
  unknown: "bg-unknown",
  step1: "bg-accent/25",
  step2: "bg-accent/50",
  step3: "bg-accent/75",
  step4: "bg-accent",
};

/** `label count, label count`: the bar in words, for its accessible name. */
export function segmentSummary(segments: readonly Segment[]): string {
  const shown = segments.filter((segment) => segment.count > 0);
  return shown.length === 0 ? "Nothing to show" : shown.map((s) => `${s.label} ${s.count}`).join(", ");
}

/* --- pull requests ------------------------------------------------------- */

export type PrBucket = "failing" | "changes" | "ready" | "review" | "draft";

/** Most important first: this is both the bar's order and the list's. */
const PR_BUCKETS: readonly { key: PrBucket; label: string; fill: SegmentFill }[] = [
  { key: "failing", label: "Checks failing", fill: "danger" },
  { key: "changes", label: "Changes requested", fill: "warn" },
  { key: "ready", label: "Ready to merge", fill: "ok" },
  { key: "review", label: "In review", fill: "info" },
  { key: "draft", label: "Draft", fill: "neutral" },
];

/**
 * Where one pull request stands.
 *
 * "Ready" needs an approval and checks that passed or do not exist. Checks
 * still running, or whose result is unknown, keep an approved pull request in
 * review: neither is a pass. A draft is a draft whatever its checks say.
 */
export function prBucket(pr: PullRequestInfo): PrBucket {
  if (pr.is_draft) return "draft";
  if (prIsFailing(pr)) return "failing";
  if (pr.review_decision === "CHANGES_REQUESTED") return "changes";
  if (pr.review_decision === "APPROVED" && (pr.ci_status === "success" || pr.ci_status === "none")) return "ready";
  return "review";
}

export function prSegments(prs: readonly PullRequestInfo[]): Segment[] {
  const counts = new Map<PrBucket, number>();
  for (const pr of prs) counts.set(prBucket(pr), (counts.get(prBucket(pr)) ?? 0) + 1);
  return PR_BUCKETS.map((bucket) => ({ ...bucket, count: counts.get(bucket.key) ?? 0 }));
}

/** Whether `viewer` is among the logins assigned; logins ignore case. An unknown viewer is assigned nothing. */
export function assignedTo(item: { assignees?: readonly string[] }, viewer: string | null | undefined): boolean {
  if (!viewer) return false;
  const login = viewer.toLowerCase();
  return (item.assignees ?? []).some((name) => name.toLowerCase() === login);
}

/** "assigned to you", "assigned to ada and 2 more", or "" when nobody is. */
export function assigneeText(item: { assignees?: readonly string[] }, viewer: string | null | undefined): string {
  const names = item.assignees ?? [];
  if (names.length === 0) return "";
  const first = assignedTo(item, viewer) ? "you" : names[0];
  return `assigned to ${first}${names.length > 1 ? ` and ${names.length - 1} more` : ""}`;
}

/** The reader's own first, then what needs someone, then the most recently updated. */
export function rankPullRequests(prs: readonly PullRequestInfo[], viewer: string | null = null): PullRequestInfo[] {
  const rank = (pr: PullRequestInfo) => PR_BUCKETS.findIndex((bucket) => bucket.key === prBucket(pr));
  return [...prs].sort(
    (a, b) =>
      Number(assignedTo(b, viewer)) - Number(assignedTo(a, viewer)) ||
      rank(a) - rank(b) ||
      (parseTimestamp(b.updated_at) ?? 0) - (parseTimestamp(a.updated_at) ?? 0) ||
      b.number - a.number,
  );
}

export function prBucketInfo(pr: PullRequestInfo): { label: string; fill: SegmentFill } {
  const key = prBucket(pr);
  return PR_BUCKETS.find((bucket) => bucket.key === key) ?? PR_BUCKETS[3];
}

const CI_TEXT: Readonly<Record<string, string>> = {
  success: "checks passed",
  failure: "checks failed",
  pending: "checks running",
  none: "no checks",
};

const REVIEW_TEXT: Readonly<Record<string, string>> = {
  APPROVED: "approved",
  CHANGES_REQUESTED: "changes requested",
  REVIEW_REQUIRED: "review required",
};

/** The two facts behind the bucket, in words. */
export function prDetail(pr: PullRequestInfo): string {
  const review = REVIEW_TEXT[pr.review_decision];
  return [review, CI_TEXT[pr.ci_status] ?? "checks unknown"].filter(Boolean).join(" · ");
}

/** Issues, the reader's own first, then the most recently updated; an unreadable date sorts last. */
export function recentIssues(issues: readonly IssueInfo[], viewer: string | null = null): IssueInfo[] {
  return [...issues].sort(
    (a, b) =>
      Number(assignedTo(b, viewer)) - Number(assignedTo(a, viewer)) ||
      (parseTimestamp(b.updated_at) ?? 0) - (parseTimestamp(a.updated_at) ?? 0) ||
      b.number - a.number,
  );
}

/** Epoch seconds of an RFC 3339 time, 0 when it is absent or unreadable. */
export function epochSeconds(iso: string): number {
  const ms = parseTimestamp(iso);
  return ms === null ? 0 : Math.floor(ms / 1000);
}

/* --- age ------------------------------------------------------------------ */

const DAY = 86_400;

/** How a list of times (epoch seconds) spreads over age. 0 is "no date", never "very old". */
export function ageSegments(timestamps: readonly number[], nowSec: number): Segment[] {
  const counts = [0, 0, 0, 0, 0];
  for (const at of timestamps) {
    if (!Number.isFinite(at) || at <= 0) { counts[4] += 1; continue; }
    const days = (nowSec - at) / DAY;
    counts[days <= 7 ? 0 : days <= 30 ? 1 : days <= 90 ? 2 : 3] += 1;
  }
  return [
    { key: "week", label: "Past 7 days", count: counts[0], fill: "step4" },
    { key: "month", label: "8–30 days", count: counts[1], fill: "step3" },
    { key: "quarter", label: "31–90 days", count: counts[2], fill: "step2" },
    { key: "older", label: "Over 90 days", count: counts[3], fill: "step1" },
    { key: "undated", label: "No date", count: counts[4], fill: "unknown" },
  ];
}

/* --- branches -------------------------------------------------------------- */

/** One side's branches, the most recently committed first; unknown dates last. */
export function recentBranches(branches: readonly BranchInfo[], remote: boolean): BranchInfo[] {
  return branches
    .filter((branch) => branch.is_remote === remote)
    .sort((a, b) => b.last_commit_timestamp - a.last_commit_timestamp || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
}

/* --- worktrees ------------------------------------------------------------- */

/** Each checkout once, by what it needs. An unscanned one is never "clean". */
export function worktreeSegments(rows: readonly WorkRow[]): Segment[] {
  const seen = new Map<string, WorktreeBinding>();
  for (const row of rows) for (const binding of row.worktrees) seen.set(binding.worktree.path, binding);
  let blocked = 0, changed = 0, clean = 0, unknown = 0;
  for (const { worktree, operation, operationChecked } of seen.values()) {
    if (operation) blocked += 1;
    else if (measuredDirty(worktree.dirty_files) && worktree.dirty_files > 0) changed += 1;
    else if (worktree.is_bare) continue;
    else if (measuredDirty(worktree.dirty_files) && operationChecked !== false) clean += 1;
    else unknown += 1;
  }
  return [
    { key: "blocked", label: "Blocked", count: blocked, fill: "danger" },
    { key: "changed", label: "Uncommitted changes", count: changed, fill: "warn" },
    { key: "clean", label: "Clean", count: clean, fill: "ok" },
    { key: "unknown", label: "Not checked", count: unknown, fill: "unknown" },
  ];
}

/* --- tasks ------------------------------------------------------------------ */

export const OPEN_STATUSES = ["in_progress", "review", "ready", "backlog"] as const satisfies readonly TaskStatus[];
export type OpenStatus = (typeof OPEN_STATUSES)[number];

/** Whether a task's free-text owner names this Git identity. False when either is unknown. */
export function ownedBy(
  owner: string | null,
  identity: { name: string | null; email: string | null } | null,
): boolean {
  const who = owner?.trim().replace(/^@/, "").toLowerCase();
  if (!who || !identity) return false;
  const email = identity.email?.trim().toLowerCase() ?? "";
  const names = [identity.name?.trim().toLowerCase(), email, email.split("@")[0]];
  return names.some((name) => Boolean(name) && name === who);
}

/**
 * What to do next: dated tasks by deadline, then the undated, the reader's own
 * first, then by how far along they are and by priority.
 */
export function rankTasks(tasks: readonly TaskCard[], mine: (task: TaskCard) => boolean): TaskCard[] {
  const dated = (task: TaskCard) => dueState(task.due_at, 0) !== "none";
  const stage = (task: TaskCard) => {
    const index = (OPEN_STATUSES as readonly TaskStatus[]).indexOf(task.status);
    return index < 0 ? OPEN_STATUSES.length : index;
  };
  return [...tasks].sort((a, b) => {
    const [da, db] = [dated(a), dated(b)];
    if (da !== db) return da ? -1 : 1;
    if (da && a.due_at !== b.due_at) return (a.due_at ?? 0) - (b.due_at ?? 0);
    return Number(mine(b)) - Number(mine(a)) || stage(a) - stage(b) || a.priority - b.priority || a.position - b.position;
  });
}

export interface DeadlineDay {
  key: string;
  /** Midnight, local, in epoch ms. */
  at: number;
  count: number;
}

/** How many days the deadline strip looks ahead, today included. */
export const DEADLINE_DAYS = 14;

/**
 * Deadlines per local calendar day, from today. A task that is already overdue
 * is not on the strip even when it was due earlier today: `overdue` counts it,
 * so no deadline is counted twice.
 */
export function deadlineDays(
  tasks: readonly TaskCard[],
  nowMs: number,
): { days: DeadlineDay[]; overdue: number; later: number } {
  const now = new Date(nowMs);
  const days: DeadlineDay[] = Array.from({ length: DEADLINE_DAYS }, (_, index) => {
    // The date constructor, not a sum of 24-hour days: some days have 23 or 25 hours.
    const date = new Date(now.getFullYear(), now.getMonth(), now.getDate() + index);
    return { key: `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`, at: date.getTime(), count: 0 };
  });
  const byKey = new Map(days.map((day) => [day.key, day]));
  let overdue = 0, later = 0;
  for (const task of tasks) {
    const state = dueState(task.due_at, Math.floor(nowMs / 1000));
    if (state === "none" || task.due_at === null) continue;
    if (state === "overdue") { overdue += 1; continue; }
    const date = new Date(task.due_at * 1000);
    const day = byKey.get(`${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`);
    if (day) day.count += 1;
    else later += 1;
  }
  return { days, overdue, later };
}

/* --- agents ------------------------------------------------------------------ */

/** Reasons a row asks for a person, as the header's agents pill reads them (`agents/repoAttention.ts`). */
const ASKS: ReadonlySet<AttentionReason> = new Set(["needs-you", "error", "pending", "blocked", "signalled"]);

export type AgentState = "needs" | "running" | "idle";

/** Where an agent row stands, or null when it is neither running nor asking. */
export function agentState(row: AgentRow): AgentState | null {
  if (row.origin === "session") return null;
  if (row.attention.some((reason) => ASKS.has(reason))) return "needs";
  if (row.presence !== "live") return null;
  return row.fullyIdle ? "idle" : "running";
}

/** Where a live Mavi thread stands. One whose turn ended is idle, read or not. */
export function threadState(thread: { needsAction: boolean; status: string }): AgentState {
  if (thread.needsAction) return "needs";
  return thread.status === "working" || thread.status === "background" ? "running" : "idle";
}

/** Why the read of agents started elsewhere is only a floor, or null when it saw them all. */
export function liveShortfall(live: LiveSessionFacet | null, label: (kind: string) => string): string | null {
  if (!live || live.ok) return null;
  const names = (kinds: LiveSessionFacet["kinds"]) => kinds.map((kind) => label(kind.kind) || kind.kind).join(", ");
  const unseen = live.kinds.filter((kind) => !kind.ok);
  if (unseen.length > 0) return `Couldn't check for ${names(unseen)} sessions started outside Waylode.`;
  const unsure = live.kinds.filter((kind) => kind.unverified > 0 || kind.truncated);
  if (unsure.length > 0) return `Some ${names(unsure)} sessions started outside Waylode couldn't be confirmed.`;
  return "Some sessions started outside Waylode couldn't be matched to a checkout.";
}

/** The rows and their nested rows that are running or asking for a person. */
export function currentAgents(roots: readonly AgentRow[]): { row: AgentRow; state: AgentState }[] {
  const out: { row: AgentRow; state: AgentState }[] = [];
  const walk = (row: AgentRow) => {
    const state = agentState(row);
    if (state) out.push({ row, state });
    row.children.forEach(walk);
  };
  roots.forEach(walk);
  return out;
}
