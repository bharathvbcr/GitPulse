/**
 * Mavi threads as rows of the Agents window.
 *
 * The plane's rows come from terminals, worktrees and task runs through a
 * closed projection (`agents/plane.ts`) whose invariants are about processes
 * GitPulse hosts in PTYs. A Mavi thread is neither, so it is not forced into
 * that union: it gets rows of its own, in the same columns, under the same
 * filter and repository scope, so the window counts every agent at work.
 *
 * Filter meanings, matched to the plane's:
 * - **Needs action**: waiting for an answer, failed, or ready for review.
 * - **Notifications**: unseen finished (`done`) threads.
 * - **Gaps**: never. Mavi threads do not produce plane scan gaps.
 * - **Live**: its agent process is running.
 * - **Parallel**: never. One live thread per worktree is the host's rule, and
 *   a thread on an SSH host shares no checkout here.
 */
import type { AgentFilter } from "../agents/plane";
import type { MaviSummary } from "./types";
import { STATUS_LABEL, STATUS_PRIORITY, targetLabel, type ThreadRecord, type ThreadStatus } from "./threads";

export interface MaviAgentRow {
  readonly key: string;
  readonly title: string;
  /** The repository (local) or `host:dir` (SSH) it runs in. */
  readonly where: string;
  readonly root: string | null;
  readonly repoPath?: string | null;
  readonly branch?: string | null;
  readonly ssh: boolean;
  /** Whether its agent process is running now. */
  readonly live: boolean;
  readonly presence: string;
  readonly status: ThreadStatus;
  /** "" when nothing is asked of the person and the thread is not done. */
  readonly attention: string;
  readonly needsAction: boolean;
  /** Files the agent edited with its own tools; null when no host session is known. */
  readonly edited: number | null;
  /** Cumulative USD spend from the live summary or persisted thread record; null when unknown/zero. */
  readonly costUsd: number | null;
  readonly lastActivityAt: number;
}

const ACTION: ReadonlySet<ThreadStatus> = new Set(["needs_you", "failed", "review"]);

/**
 * Matches a Mavi row against all six Agents plane filters so filter counts,
 * search totals, and visible rows stay aligned across plane and Mavi entries.
 */
export function matchesMaviFilter(
  row: Pick<MaviAgentRow, "live" | "needsAction" | "status">,
  filter: AgentFilter,
): boolean {
  switch (filter) {
    case "all":
      return true;
    case "attention":
      return row.needsAction;
    case "notifications":
      return row.status === "done";
    case "live":
      return row.live;
    case "gaps":
    case "parallel":
      return false;
  }
}

function presenceOf(record: ThreadRecord, summary: Pick<MaviSummary, "phase"> | null): string {
  if (record.movedToTerminalAt) return "In a terminal tab";
  switch (summary?.phase) {
    case "working":
      return "Working";
    case "approval":
      return "Waiting for you";
    case "rate_limited":
      return "Rate limited";
    case "reconnecting":
      return "Reconnecting…";
    case "idle":
    case "ready":
      return "Running, idle";
    default:
      return record.conversationId ? "Not running (can resume)" : "Not running";
  }
}

export function maviAgentRows(
  records: readonly ThreadRecord[],
  summaryOf: (record: ThreadRecord) => (Pick<MaviSummary, "phase" | "touched"> & { cost_usd?: number }) | null,
  statusOf: (record: ThreadRecord) => ThreadStatus,
  options: { filter: AgentFilter; scope: string | null; sameRepo: (a: string, b: string) => boolean },
): MaviAgentRow[] {
  const rows: MaviAgentRow[] = [];
  for (const record of records) {
    const summary = summaryOf(record);
    const root = record.target.kind === "local" ? record.target.root : null;
    if (options.scope && (!root || !options.sameRepo(root, options.scope))) continue;
    const status = statusOf(record);
    const live = !!summary && summary.phase !== "ended";
    const needsAction = ACTION.has(status);
    if (!matchesMaviFilter({ live, needsAction, status }, options.filter)) continue;
    const summaryCost =
      summary && typeof summary.cost_usd === "number" && Number.isFinite(summary.cost_usd) && summary.cost_usd > 0
        ? summary.cost_usd
        : null;
    const recordCost =
      typeof record.costUsd === "number" && Number.isFinite(record.costUsd) && record.costUsd > 0
        ? record.costUsd
        : null;
    const costUsd = summaryCost !== null && recordCost !== null ? Math.max(summaryCost, recordCost) : (summaryCost ?? recordCost);
    rows.push({
      key: record.key,
      title: record.title,
      where: targetLabel(record.target),
      root,
      repoPath: record.target.kind === "local" ? (record.parentRepo || record.target.root) : null,
      branch: record.branch ?? null,
      ssh: record.target.kind === "ssh",
      live,
      presence: presenceOf(record, summary),
      status,
      attention: needsAction || status === "done" ? STATUS_LABEL[status] : "",
      needsAction,
      edited: summary ? summary.touched.length : null,
      costUsd,
      lastActivityAt: record.lastActivityAt,
    });
  }
  return rows.sort(
    (a, b) => STATUS_PRIORITY.indexOf(a.status) - STATUS_PRIORITY.indexOf(b.status) || b.lastActivityAt - a.lastActivityAt,
  );
}

/** The headline's clause for Mavi threads, or "" when there are none. */
export function maviHeadline(rows: readonly MaviAgentRow[]): string {
  if (rows.length === 0) return "";
  const live = rows.filter((r) => r.live).length;
  const waiting = rows.filter((r) => r.status === "needs_you").length;
  const parts = [`${rows.length} Mavi ${rows.length === 1 ? "thread" : "threads"}`];
  if (live > 0) parts.push(`${live} running`);
  if (waiting > 0) parts.push(`${waiting} waiting for you`);
  return parts.join(", ");
}
