/**
 * Pure UI helpers for two-way GitHub issue synchronization and the durable outbox.
 *
 * Keeps slug extraction, snapshot shaping, single-chip board summaries,
 * bounded-concurrency polling, and conflict formatting out of Svelte templates
 * so every decision is deterministic and unit-tested.
 */

import type { IssueInfo } from "../ops/model";
import type { TaskCard } from "./client";
import {
  listGitHubIssueSync,
  listOutboxEntries,
  type IssueSnapshot,
  type IssueSyncLink,
  type OutboxEntry,
  type OutboxOp,
  type OutboxState,
  type SyncField,
} from "./githubSync";

export type SyncChipTone = "ok" | "warn" | "danger" | "accent" | "neutral";

export interface SyncCardChip {
  /** Single concise label shown on a TaskBoard card or list row (e.g. `#142 Update pending`). */
  label: string;
  /** Semantic `gp-chip` tone. */
  tone: SyncChipTone;
  /** Tooltip describing the sync or outbox state in full. */
  title: string;
  /** Machine-readable state for styling and tests. */
  state: "conflict" | "outcome_unknown" | "failed" | "pushing" | "pending_proposal" | "outbox_unavailable" | "synced";
  issueNumber: number | null;
}

const ACTIVE_OUTBOX_STATES: ReadonlySet<OutboxState> = new Set([
  "pending",
  "delivering",
  "outcome_unknown",
  "conflict",
  "failed",
]);

const FIELD_LABELS: Readonly<Record<SyncField, string>> = Object.freeze({
  title: "Title",
  body: "Body",
  state: "State",
  labels: "Labels",
});

/** Human-readable name for a synced GitHub issue field. */
export function describeSyncField(field: SyncField): string {
  return FIELD_LABELS[field] ?? field;
}

/**
 * Extracts `owner/repo` from a GitHub issue URL or Git remote URL.
 *
 * Accepts HTTPS issue URLs (`https://github.com/owner/repo/issues/42`),
 * HTTPS clone URLs (`https://github.com/owner/repo.git`), and SSH remotes
 * (`git@github.com:owner/repo.git`). Returns `null` for non-matching strings.
 */
export function parseGitHubRepoSlug(url: string | null | undefined): string | null {
  if (typeof url !== "string") return null;
  const trimmed = url.trim();
  if (!trimmed) return null;

  const issueMatch = /^https?:\/\/[^/\s]+\/([^/\s]+\/[^/\s]+)\/issues\/\d+(?:[/?#].*)?$/i.exec(trimmed);
  if (issueMatch?.[1]) return issueMatch[1];

  const sshMatch = /^(?:ssh:\/\/)?git@[^:/\s]+[:/]([^/\s]+\/[^/\s]+?)(?:\.git)?\/?$/i.exec(trimmed);
  if (sshMatch?.[1]) return sshMatch[1];

  const httpsMatch = /^https?:\/\/[^/\s]+\/([^/\s]+\/[^/\s]+?)(?:\.git)?\/?$/i.exec(trimmed);
  if (httpsMatch?.[1]) return httpsMatch[1];

  return null;
}

/** Converts a Remote-pane `IssueInfo` into the 5-key `IssueSnapshot` stored as `last_seen`. */
export function issueInfoToSnapshot(issue: IssueInfo): IssueSnapshot {
  const normalizedState = typeof issue.state === "string" && issue.state.trim().toLowerCase() === "closed"
    ? "closed"
    : "open";
  const labels = Array.isArray(issue.labels)
    ? issue.labels.filter((label): label is string => typeof label === "string" && label.trim().length > 0)
    : [];
  const updatedAt = typeof issue.updated_at === "string" && issue.updated_at.trim().length > 0
    ? issue.updated_at.trim()
    : null;
  return {
    title: typeof issue.title === "string" ? issue.title : "",
    body: "",
    state: normalizedState,
    labels,
    updated_at: updatedAt,
  };
}

/** Whether an outbox entry is still active or requires user recovery. */
export function isActiveOutboxEntry(entry: Pick<OutboxEntry, "state">): boolean {
  return ACTIVE_OUTBOX_STATES.has(entry.state);
}

/**
 * Resolves a task for a GitHub issue from loaded durable sync links first,
 * matching the link's issue number and repository slug before falling back
 * to title/label marker heuristics.
 */
export function findLinkedTaskForIssue(
  tasks: readonly TaskCard[] | null,
  syncLinksByTask: ReadonlyMap<string, IssueSyncLink>,
  issueNumber: number,
  repoSlug?: string | null,
): TaskCard | undefined {
  if (!Array.isArray(tasks) || issueNumber <= 0 || syncLinksByTask.size === 0) return undefined;
  const normalizedSlug = typeof repoSlug === "string" && repoSlug.trim() ? repoSlug.trim().toLowerCase() : null;
  for (const task of tasks) {
    const link = syncLinksByTask.get(task.id);
    if (!link || link.issue_number !== issueNumber) continue;
    if (normalizedSlug && link.repo_slug.trim().toLowerCase() !== normalizedSlug) continue;
    return task;
  }
  return undefined;
}

/**
 * Selects the single concise sync status chip to show on a TaskBoard card.
 *
 * Enforces the one-chip-per-card rule by prioritizing actionable outbox states
 * over inbound proposals over clean synced links. When `outboxUnavailable` is
 * true and no active outbox entry is already known, surfaces a stale warning
 * instead of falsely reporting a healthy "Synced" state.
 */
export function syncChipForCard(
  link: IssueSyncLink | undefined,
  outboxEntries: readonly OutboxEntry[] | undefined = undefined,
  options: { outboxUnavailable?: boolean } = {},
): SyncCardChip | null {
  const activeEntries = (outboxEntries ?? []).filter(isActiveOutboxEntry);
  const issueNum = link?.issue_number ?? activeEntries.find((e) => e.issue_number !== null)?.issue_number ?? null;
  const prefix = issueNum !== null ? `#${issueNum} ` : "";

  const conflict = activeEntries.find((e) => e.state === "conflict");
  if (conflict) {
    const fields = conflict.conflict?.fields?.join(", ");
    return {
      label: `${prefix}Sync conflict`,
      tone: "danger",
      title: fields
        ? `Outbound GitHub update conflicted on: ${fields}. Open the task to resolve.`
        : "Outbound GitHub update hit a three-way conflict. Open the task to resolve.",
      state: "conflict",
      issueNumber: issueNum,
    };
  }

  const unknown = activeEntries.find((e) => e.state === "outcome_unknown");
  if (unknown) {
    return {
      label: `${prefix}Delivery unknown`,
      tone: "warn",
      title: "A previous GitHub push was interrupted. Open the task to reconcile and retry or cancel.",
      state: "outcome_unknown",
      issueNumber: issueNum,
    };
  }

  const failed = activeEntries.find((e) => e.state === "failed");
  if (failed) {
    return {
      label: `${prefix}Push failed`,
      tone: "danger",
      title: failed.last_error
        ? `Outbound GitHub push failed: ${failed.last_error}`
        : "Outbound GitHub push failed. Open the task to inspect or cancel.",
      state: "failed",
      issueNumber: issueNum,
    };
  }

  const inFlight = activeEntries.find((e) => e.state === "delivering" || e.state === "pending");
  if (inFlight) {
    return {
      label: `${prefix}${inFlight.state === "delivering" ? "Pushing" : "Push queued"}`,
      tone: "accent",
      title: inFlight.state === "delivering"
        ? "Delivering confirmed update to GitHub."
        : "Confirmed GitHub update is queued for delivery.",
      state: "pushing",
      issueNumber: issueNum,
    };
  }

  if (!link) return null;

  if (link.pending_proposal) {
    const count = link.pending_proposal.changed_fields.length;
    return {
      label: `${prefix}Update pending`,
      tone: "warn",
      title: `${link.repo_slug} #${link.issue_number} has ${count} changed field${count === 1 ? "" : "s"} waiting for review.`,
      state: "pending_proposal",
      issueNumber: link.issue_number,
    };
  }

  if (options.outboxUnavailable) {
    return {
      label: `${prefix}Outbox stale`,
      tone: "warn",
      title: `Linked to ${link.repo_slug} #${link.issue_number}, but outbox status is currently unavailable. Refreshing automatically.`,
      state: "outbox_unavailable",
      issueNumber: link.issue_number,
    };
  }

  return {
    label: `${prefix}Synced`,
    tone: "ok",
    title: `Linked to ${link.repo_slug} #${link.issue_number}${link.outbound_opt_in ? " (outbound enabled)" : ""}.`,
    state: "synced",
    issueNumber: link.issue_number,
  };
}

/**
 * Generates an idempotency key for an outbound write that is stable per
 * task + operation + digest attempt and stays well within store bounds.
 */
export function buildOutboxIdempotencyKey(
  taskId: string,
  op: OutboxOp,
  payloadDigest: string,
  nonce = Date.now().toString(36),
): string {
  const cleanTask = taskId.replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 24) || "task";
  const cleanDigest = payloadDigest.replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 12) || "digest";
  const cleanNonce = nonce.replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 12) || "1";
  return `${cleanTask}-${op}-${cleanDigest}-${cleanNonce}`;
}

/** Summarizes conflict keys from `OutboxPreview.conflicts` into readable strings. */
export function summarizeOutboxConflicts(conflicts: Record<string, unknown> | null | undefined): string[] {
  if (!conflicts || typeof conflicts !== "object") return [];
  const lines: string[] = [];
  for (const [key, value] of Object.entries(conflicts)) {
    if (value === null || value === undefined || value === false) continue;
    if (typeof value === "string" && value.trim()) {
      lines.push(`${key}: ${value.trim()}`);
    } else if (typeof value === "object") {
      const rec = value as Record<string, unknown>;
      const reason = typeof rec.reason === "string" ? rec.reason : typeof rec.message === "string" ? rec.message : "";
      lines.push(reason ? `${key}: ${reason}` : `${key} changed on GitHub since last sync`);
    } else {
      lines.push(`${key} changed on GitHub since last sync`);
    }
  }
  return lines;
}

/** Paginates `listGitHubIssueSync` up to `maxPages` to load all linked issues. */
export async function listAllGitHubIssueSync(
  filter: { only_pending?: boolean; task_id?: string } = {},
  maxPages = 10,
): Promise<IssueSyncLink[]> {
  const items: IssueSyncLink[] = [];
  let cursor: string | null = null;
  for (let page = 0; page < maxPages; page += 1) {
    const res = await listGitHubIssueSync({ ...filter, limit: 100, cursor });
    items.push(...res.items);
    if (!res.has_more || !res.next_cursor || res.items.length === 0) break;
    cursor = res.next_cursor;
  }
  return items;
}

/** Paginates `listOutboxEntries` up to `maxPages` to load outbox entries. */
export async function listAllOutboxEntries(
  filter: { state?: OutboxState; task_id?: string } = {},
  maxPages = 10,
): Promise<OutboxEntry[]> {
  const items: OutboxEntry[] = [];
  let cursor: string | null = null;
  for (let page = 0; page < maxPages; page += 1) {
    const res = await listOutboxEntries({ ...filter, limit: 100, cursor });
    items.push(...res.items);
    if (!res.has_more || !res.next_cursor || res.items.length === 0) break;
    cursor = res.next_cursor;
  }
  return items;
}

export interface PollTarget {
  link: IssueSyncLink;
  repoPath: string;
}

export interface BatchPollProgress {
  completed: number;
  total: number;
  proposals: number;
  failed: number;
}

export interface BatchPollResult {
  updated: IssueSyncLink[];
  proposals: number;
  errors: Array<{ link: IssueSyncLink; cause: unknown }>;
}

/**
 * Polls linked GitHub issues with bounded concurrency so toolbar bulk-sync
 * never floods `gh` or the SQLite workbench store.
 */
export async function pollLinkedIssuesBatch(
  targets: readonly PollTarget[],
  pollFn: (target: PollTarget) => Promise<IssueSyncLink>,
  options: {
    concurrency?: number;
    onProgress?: (progress: BatchPollProgress) => void;
  } = {},
): Promise<BatchPollResult> {
  const total = targets.length;
  const updated: IssueSyncLink[] = [];
  const errors: Array<{ link: IssueSyncLink; cause: unknown }> = [];
  let completed = 0;
  let proposals = 0;

  if (total === 0) {
    return { updated, proposals, errors };
  }

  const concurrency = Math.max(1, Math.min(options.concurrency ?? 4, total));
  let nextIndex = 0;

  async function worker() {
    while (nextIndex < total) {
      const idx = nextIndex++;
      const target = targets[idx];
      if (!target) break;
      try {
        const result = await pollFn(target);
        updated.push(result);
        if (result.pending_proposal) proposals += 1;
      } catch (cause) {
        errors.push({ link: target.link, cause });
      } finally {
        completed += 1;
        options.onProgress?.({
          completed,
          total,
          proposals,
          failed: errors.length,
        });
      }
    }
  }

  await Promise.all(Array.from({ length: concurrency }, () => worker()));
  return { updated, proposals, errors };
}
