/**
 * Unified agent session projection across all runtimes.
 *
 * Normalizes and merges:
 * - Plane rows (`AgentRow` from `agentPlaneStore`, `terminalSessions`, and workbench task runs)
 * - Mavi conversation threads (`ThreadRecord` / `MaviSummary` from `maviStore`)
 * - AgentInbox triage threads (`AgentInboxThread` from the inter-agent bus)
 *
 * Produces one sorted, filterable, searchable list for the master-detail
 * Agents workspace so users monitor and steer every runtime in one roster.
 */
import type { AgentRow, AttentionReason } from "./plane";
import { NOTIFICATION_REASONS } from "./plane";
import type { AgentInboxThread } from "./inboxTypes";
import { agentKindLabel } from "../work/agentWorktree";
import { displayName, sameRepo, type PathIdentityOptions } from "../repos/paths";
import {
  STATUS_LABEL,
  STATUS_PRIORITY,
  targetLabel,
  type ThreadRecord,
  type ThreadStatus,
} from "../mavi/threads";
import type { MaviSummary } from "../mavi/types";

export type UnifiedAgentFilter = "all" | "needs_action" | "live" | "idle";

export type UnifiedRuntimeKind = "mavi" | "checkout" | "terminal" | "task" | "session" | "inbox";

export type UnifiedStatusTone = "warn" | "danger" | "ok" | "accent" | "neutral";

export interface UnifiedAgentItem {
  /** Globally unique id across all runtimes (`mavi:<key>`, `plane:<id>`, `inbox:<thread_key>`). */
  readonly id: string;
  readonly runtime: UnifiedRuntimeKind;
  readonly title: string;
  readonly repoPath: string | null;
  readonly repoLabel: string;
  /** Secondary runtime/agent descriptor (e.g. "Claude Code", "Mavi", "Inbox ask"). */
  readonly runtimeLabel: string;
  /** Short model/branch/checkout tag when known. */
  readonly subtitle: string;
  /** Human-readable status pill text (e.g. "Needs you", "Running", "Git operation parked", "Idle"). */
  readonly statusLabel: string;
  readonly statusTone: UnifiedStatusTone;
  /** Urgency bucket for filtering and sorting. */
  readonly needsAction: boolean;
  readonly live: boolean;
  readonly idle: boolean;
  /** Lower rank sorts higher inside the same bucket. */
  readonly urgencyRank: number;
  readonly lastActivityAt: number;
  readonly detailPreview: string | null;
  /** Source payloads for the right detail pane. */
  readonly planeRow?: AgentRow;
  readonly maviRecord?: ThreadRecord;
  readonly maviStatus?: ThreadStatus;
  readonly inboxThread?: AgentInboxThread;
}

export interface UnifiedFilterCounts {
  readonly all: number;
  readonly needs_action: number;
  readonly live: number;
  readonly idle: number;
}

const BLOCKING_PLANE_REASONS: ReadonlySet<AttentionReason> = new Set([
  "needs-you",
  "error",
  "pending",
  "blocked",
  "collision",
  "disconnected",
  "unstarted",
  "signalled",
  "unscanned",
  "unprobed",
  "unmeasured",
]);

const MAVI_ACTION_STATUSES: ReadonlySet<ThreadStatus> = new Set(["needs_you", "failed", "review"]);

export function isUnifiedAgentFilter(value: unknown): value is UnifiedAgentFilter {
  return value === "all" || value === "needs_action" || value === "live" || value === "idle";
}

function planeNeedsAction(row: AgentRow): boolean {
  return (
    row.attention.some((r) => BLOCKING_PLANE_REASONS.has(r)) ||
    row.rollup.attention.some((r) => BLOCKING_PLANE_REASONS.has(r))
  );
}

function planeStatusDisplay(row: AgentRow): {
  label: string;
  tone: UnifiedStatusTone;
  urgencyRank: number;
} {
  const primary = row.attention[0] ?? row.rollup.attention[0] ?? null;
  if (primary === "error") {
    return { label: row.attentionLabel || "Stopped on an error", tone: "danger", urgencyRank: 1 };
  }
  if (primary === "blocked") {
    return { label: row.attentionLabel || "Git operation parked", tone: "danger", urgencyRank: 2 };
  }
  if (primary === "needs-you" || primary === "pending" || primary === "signalled") {
    return { label: row.attentionLabel || "Needs you", tone: "warn", urgencyRank: 0 };
  }
  if (primary === "collision" || primary === "disconnected" || primary === "unstarted") {
    return { label: row.attentionLabel || "Needs attention", tone: "warn", urgencyRank: 3 };
  }
  if (primary === "unscanned" || primary === "unprobed" || primary === "unmeasured") {
    return { label: row.attentionLabel || "Unread", tone: "warn", urgencyRank: 4 };
  }
  if (row.presence === "live") {
    if (row.fullyIdle) {
      return { label: "Idle", tone: "neutral", urgencyRank: 20 };
    }
    return { label: "Running", tone: "ok", urgencyRank: 10 };
  }
  if (primary && NOTIFICATION_REASONS.has(primary)) {
    return { label: row.attentionLabel || "Finished", tone: "neutral", urgencyRank: 22 };
  }
  if (row.presence === "exited") {
    return { label: "Exited", tone: "neutral", urgencyRank: 25 };
  }
  return { label: "Idle", tone: "neutral", urgencyRank: 30 };
}

function maviStatusDisplay(
  record: ThreadRecord,
  status: ThreadStatus,
  summary: Pick<MaviSummary, "phase"> | null,
): { label: string; tone: UnifiedStatusTone; urgencyRank: number } {
  const priority = STATUS_PRIORITY.indexOf(status);
  const rank = priority >= 0 ? priority : 30;
  if (status === "needs_you") {
    return { label: STATUS_LABEL.needs_you, tone: "warn", urgencyRank: 0 };
  }
  if (status === "failed") {
    return { label: STATUS_LABEL.failed, tone: "danger", urgencyRank: 1 };
  }
  if (status === "review") {
    return { label: STATUS_LABEL.review, tone: "warn", urgencyRank: 3 };
  }
  if (summary?.phase === "working" || status === "working") {
    return { label: "Running", tone: "ok", urgencyRank: 10 };
  }
  if (record.movedToTerminalAt) {
    return { label: "In terminal", tone: "neutral", urgencyRank: 24 };
  }
  return { label: "Idle", tone: "neutral", urgencyRank: 20 + rank };
}

function normalizePlaneRow(row: AgentRow): UnifiedAgentItem {
  const needsAction = planeNeedsAction(row);
  const live = row.presence === "live" && !row.fullyIdle;
  const idle = !needsAction && !live;
  const status = planeStatusDisplay(row);
  const runtimeLabel = agentKindLabel(row.kind) || (row.origin === "terminal" ? "Terminal" : row.origin === "task" ? "Task run" : "Checkout");
  const repoLabel = row.repoLabel || (row.repoPath ? displayName(row.repoPath) : "Workspace");
  const title = row.session || row.checkout || runtimeLabel;
  return {
    id: `plane:${row.id}`,
    runtime: row.origin,
    title,
    repoPath: row.repoPath || null,
    repoLabel,
    runtimeLabel,
    subtitle: row.checkout || row.worktreePath || "",
    statusLabel: status.label,
    statusTone: status.tone,
    needsAction,
    live,
    idle,
    urgencyRank: status.urgencyRank,
    lastActivityAt: row.attentionAt ?? 0,
    detailPreview: row.attentionDetail || row.presenceDetail || null,
    planeRow: row,
  };
}

function normalizeMaviRecord(
  record: ThreadRecord,
  summary: Pick<MaviSummary, "phase" | "touched"> | null,
  status: ThreadStatus,
): UnifiedAgentItem {
  const root = record.target.kind === "local" ? record.target.root : null;
  const repoLabel = root ? displayName(root) : targetLabel(record.target);
  const needsAction = MAVI_ACTION_STATUSES.has(status);
  const live = Boolean(summary && (summary.phase === "working" || summary.phase === "approval"));
  const idle = !needsAction && !live;
  const display = maviStatusDisplay(record, status, summary);
  const runtimeLabel = record.model || "Mavi";
  return {
    id: `mavi:${record.key}`,
    runtime: "mavi",
    title: record.title || "Untitled conversation",
    repoPath: root,
    repoLabel,
    runtimeLabel,
    subtitle: record.target.kind === "ssh" ? targetLabel(record.target) : record.model || "Mavi thread",
    statusLabel: display.label,
    statusTone: display.tone,
    needsAction,
    live,
    idle,
    urgencyRank: display.urgencyRank,
    lastActivityAt: record.lastActivityAt,
    detailPreview: null,
    maviRecord: record,
    maviStatus: status,
  };
}

function normalizeInboxThread(thread: AgentInboxThread, repoPath: string | null): UnifiedAgentItem {
  const isOpen = thread.status === "open";
  const askKind = thread.latest_msg?.ask?.kind;
  const title =
    thread.latest_msg?.subject?.trim() ||
    thread.latest_msg?.body?.split("\n")[0]?.trim() ||
    thread.thread_key;
  const statusLabel = isOpen
    ? askKind === "review"
      ? "Review requested"
      : askKind === "decide"
        ? "Decision needed"
        : "Needs you"
    : thread.status === "answered"
      ? "Answered"
      : "Withdrawn";
  const ts = Date.parse(thread.updated_at || thread.created_at || "") || 0;
  return {
    id: `inbox:${thread.thread_key}`,
    runtime: "inbox",
    title,
    repoPath,
    repoLabel: repoPath ? displayName(repoPath) : "Inbox",
    runtimeLabel: thread.latest_msg?.from_agent || "Agent ask",
    subtitle: thread.thread_key,
    statusLabel,
    statusTone: isOpen ? "warn" : "neutral",
    needsAction: isOpen,
    live: false,
    idle: !isOpen,
    urgencyRank: isOpen ? 0 : 35,
    lastActivityAt: ts,
    detailPreview: thread.latest_msg?.body || null,
    inboxThread: thread,
  };
}

export interface ProjectUnifiedRosterInput {
  readonly planeRows: readonly AgentRow[];
  readonly maviRecords: readonly ThreadRecord[];
  readonly maviSummaryOf: (record: ThreadRecord) => Pick<MaviSummary, "phase" | "touched"> | null;
  readonly maviStatusOf: (record: ThreadRecord) => ThreadStatus;
  readonly inboxThreads?: readonly AgentInboxThread[];
  readonly inboxRepoPath?: string | null;
  readonly repoScope?: string | null;
  readonly paths?: PathIdentityOptions;
}

/**
 * Merges plane rows, Mavi threads, and AgentInbox threads into one sorted roster.
 * Optionally scopes to a single repository path.
 */
export function projectUnifiedRoster(input: ProjectUnifiedRosterInput): UnifiedAgentItem[] {
  const items: UnifiedAgentItem[] = [];
  const scope = input.repoScope?.trim() || null;
  const pathOpts: PathIdentityOptions = input.paths ?? { caseInsensitive: false };
  const matchesScope = (repoPath: string | null): boolean => {
    if (!scope) return true;
    if (!repoPath) return false;
    return sameRepo(repoPath, scope, pathOpts);
  };

  for (const row of input.planeRows) {
    if (!matchesScope(row.repoPath || null)) continue;
    items.push(normalizePlaneRow(row));
  }

  for (const record of input.maviRecords) {
    const root = record.target.kind === "local" ? record.target.root : null;
    if (!matchesScope(root)) continue;
    items.push(normalizeMaviRecord(record, input.maviSummaryOf(record), input.maviStatusOf(record)));
  }

  if (input.inboxThreads && input.inboxThreads.length > 0) {
    const inboxRepo = input.inboxRepoPath?.trim() || null;
    if (matchesScope(inboxRepo)) {
      for (const thread of input.inboxThreads) {
        // Fold open triage items (and recently answered asks) into the unified queue.
        if (thread.status === "withdrawn") continue;
        items.push(normalizeInboxThread(thread, inboxRepo));
      }
    }
  }

  return items.sort(compareUnifiedItems);
}

function bucketOf(item: UnifiedAgentItem): number {
  if (item.needsAction) return 0;
  if (item.live) return 1;
  return 2;
}

export function compareUnifiedItems(a: UnifiedAgentItem, b: UnifiedAgentItem): number {
  const bucketDiff = bucketOf(a) - bucketOf(b);
  if (bucketDiff !== 0) return bucketDiff;
  const rankDiff = a.urgencyRank - b.urgencyRank;
  if (rankDiff !== 0) return rankDiff;
  const timeDiff = b.lastActivityAt - a.lastActivityAt;
  if (timeDiff !== 0) return timeDiff;
  return a.title.localeCompare(b.title) || a.id.localeCompare(b.id);
}

export function countUnifiedFilters(items: readonly UnifiedAgentItem[]): UnifiedFilterCounts {
  let needsAction = 0;
  let live = 0;
  let idle = 0;
  for (const item of items) {
    if (item.needsAction) needsAction += 1;
    if (item.live) live += 1;
    if (item.idle) idle += 1;
  }
  return {
    all: items.length,
    needs_action: needsAction,
    live,
    idle,
  };
}

export function filterUnifiedRoster(
  items: readonly UnifiedAgentItem[],
  filter: UnifiedAgentFilter,
  query = "",
): UnifiedAgentItem[] {
  const q = query.trim().toLowerCase();
  return items.filter((item) => {
    if (filter === "needs_action" && !item.needsAction) return false;
    if (filter === "live" && !item.live) return false;
    if (filter === "idle" && !item.idle) return false;
    if (!q) return true;
    return (
      item.title.toLowerCase().includes(q) ||
      item.repoLabel.toLowerCase().includes(q) ||
      item.runtimeLabel.toLowerCase().includes(q) ||
      item.subtitle.toLowerCase().includes(q) ||
      item.statusLabel.toLowerCase().includes(q) ||
      (item.detailPreview?.toLowerCase().includes(q) ?? false)
    );
  });
}
