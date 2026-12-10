/**
 * Pure UI and coordination helpers for two-way GitHub issue synchronization.
 *
 * Keeps slug parsing, snapshot shaping, card sync badge prioritization,
 * sequential polling with cancellation, conflict normalization, and
 * human-readable copy isolated from Svelte components so they are directly
 * unit-tested without a DOM or Tauri runtime.
 */

import type { IssueInfo } from "../ops/model";
import { explainError, type Task } from "./client";
import {
  listGitHubIssueSync,
  listOutboxEntries,
  type IssueSnapshot,
  type IssueSyncLink,
  type OutboxEntry,
  type SyncField,
} from "./githubSync";

const SLUG_PART = /^[A-Za-z0-9_.-]{1,100}$/;

function validSlug(owner: string, repo: string): string | null {
  const cleanRepo = repo.replace(/\.git$/i, "");
  if (!SLUG_PART.test(owner) || !SLUG_PART.test(cleanRepo)) return null;
  return `${owner}/${cleanRepo}`;
}

/**
 * Extracts a canonical `owner/repo` slug accepted by `dc-store`'s
 * `validate_repo_slug` from a GitHub/GHE issue URL, HTTPS remote URL,
 * or SSH remote URL. Returns `null` for non-GitHub or malformed strings.
 */
export function parseGitHubRepoSlug(url: string | null | undefined): string | null {
  if (typeof url !== "string") return null;
  const trimmed = url.trim();
  if (!trimmed) return null;

  // SSH remote: git@github.com:owner/repo(.git) or ssh://git@host/owner/repo(.git)
  const sshScp = /^[^@\s]+@[^:\s/]+:([^/\s]+)\/([^/\s?#]+?)(?:\.git)?\/?$/.exec(trimmed);
  if (sshScp) {
    return validSlug(sshScp[1], sshScp[2]);
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:" && parsed.protocol !== "ssh:") {
    return null;
  }

  const segments = parsed.pathname.split("/").filter(Boolean);
  // Issue URL: /<owner>/<repo>/issues/<number>
  if (segments.length >= 4 && segments[2] === "issues" && /^\d+$/.test(segments[3])) {
    return validSlug(segments[0], segments[1]);
  }
  // Repository URL: /<owner>/<repo>(.git)
  if (segments.length === 2) {
    return validSlug(segments[0], segments[1]);
  }
  return null;
}

/**
 * Builds the canonical 5-key `IssueSnapshot` expected by `github_sync.link`
 * from a fetched `IssueInfo` record.
 */
export function snapshotFromIssueInfo(
  issue: Partial<IssueInfo> & { body?: string | null },
): IssueSnapshot {
  const state =
    typeof issue.state === "string" && issue.state.trim().toLowerCase() === "closed"
      ? "closed"
      : "open";
  const labels = Array.isArray(issue.labels)
    ? issue.labels.filter((l): l is string => typeof l === "string" && l.trim().length > 0)
    : [];
  const updated =
    typeof issue.updated_at === "string" && issue.updated_at.trim().length > 0
      ? issue.updated_at.trim()
      : null;
  return {
    title: typeof issue.title === "string" ? issue.title : "",
    body: typeof issue.body === "string" ? issue.body : "",
    state,
    labels,
    updated_at: updated,
  };
}

/** Builds a baseline `IssueSnapshot` from a local saved task. */
export function snapshotFromTask(
  task: Pick<Task, "title" | "description" | "status" | "labels">,
): IssueSnapshot {
  return {
    title: task.title,
    body: task.description ?? "",
    state: task.status === "done" ? "closed" : "open",
    labels: Array.isArray(task.labels) ? [...task.labels] : [],
    updated_at: null,
  };
}

export type CardSyncBadgeState =
  | "conflict"
  | "uncertain"
  | "failed"
  | "inbound"
  | "queued"
  | "synced";

export interface CardSyncBadge {
  issueNumber: number;
  repoSlug: string;
  state: CardSyncBadgeState;
  tone: "danger" | "warn" | "accent" | "ok";
  label: string;
  title: string;
}

/**
 * Derives the compact sync status chip shown on linked task cards.
 * Priority: outbox error/conflict/uncertain > pending inbound proposal >
 * queued outbox write > clean synced link.
 */
export function cardSyncBadge(
  link: IssueSyncLink | undefined,
  outbox: readonly OutboxEntry[] | undefined,
): CardSyncBadge | null {
  if (!link) return null;
  const issueNumber = link.issue_number;
  const repoSlug = link.repo_slug;
  const label = `#${issueNumber}`;
  const entries = outbox ?? [];

  const conflictEntry = entries.find((e) => e.state === "conflict");
  if (conflictEntry) {
    const fields = conflictEntry.conflict?.fields?.map(syncFieldLabel).join(", ");
    return {
      issueNumber,
      repoSlug,
      state: "conflict",
      tone: "danger",
      label,
      title: fields
        ? `GitHub #${issueNumber} (${repoSlug}) has an outbound push conflict on ${fields}`
        : `GitHub #${issueNumber} (${repoSlug}) has an outbound push conflict`,
    };
  }

  const uncertainEntry = entries.find((e) => e.state === "outcome_unknown");
  if (uncertainEntry) {
    return {
      issueNumber,
      repoSlug,
      state: "uncertain",
      tone: "danger",
      label,
      title: `GitHub #${issueNumber} (${repoSlug}) push outcome is uncertain — open task to reconcile`,
    };
  }

  const failedEntry = entries.find((e) => e.state === "failed");
  if (failedEntry) {
    return {
      issueNumber,
      repoSlug,
      state: "failed",
      tone: "danger",
      label,
      title: `GitHub #${issueNumber} (${repoSlug}) push failed${failedEntry.last_error ? `: ${failedEntry.last_error}` : ""}`,
    };
  }

  if (link.pending_proposal) {
    const count = link.pending_proposal.changed_fields.length;
    return {
      issueNumber,
      repoSlug,
      state: "inbound",
      tone: "warn",
      label,
      title: `GitHub #${issueNumber} (${repoSlug}) has ${count === 1 ? "1 remote change" : `${count} remote changes`} to review`,
    };
  }

  const queuedEntry = entries.find((e) => e.state === "pending" || e.state === "delivering");
  if (queuedEntry) {
    return {
      issueNumber,
      repoSlug,
      state: "queued",
      tone: "accent",
      label,
      title:
        queuedEntry.state === "delivering"
          ? `Pushing updates to GitHub #${issueNumber} (${repoSlug})`
          : `GitHub #${issueNumber} (${repoSlug}) has a queued outbound push`,
    };
  }

  return {
    issueNumber,
    repoSlug,
    state: "synced",
    tone: "ok",
    label,
    title: `Linked to GitHub #${issueNumber} (${repoSlug})`,
  };
}

/** Human-readable label for a GitHub sync field. */
export function syncFieldLabel(field: SyncField | string): string {
  switch (field) {
    case "title":
      return "Title";
    case "body":
      return "Description";
    case "state":
      return "Status";
    case "labels":
      return "Labels";
    default:
      return field;
  }
}

/** Formats locked-field skip notices, e.g. `Description is locked and skipped`. */
export function formatLockedSkipped(fields: readonly SyncField[]): string {
  if (!fields.length) return "";
  const names = fields.map(syncFieldLabel);
  if (names.length === 1) return `${names[0]} is locked and skipped`;
  if (names.length === 2) return `${names[0]} and ${names[1]} are locked and skipped`;
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]} are locked and skipped`;
}

/** Formats a relative timestamp for the GitHub Sync header (`Last checked 2m ago`). */
export function formatRelativeSyncTime(
  epochSeconds: number | null | undefined,
  nowSeconds: number = Math.floor(Date.now() / 1000),
): string {
  if (typeof epochSeconds !== "number" || !Number.isFinite(epochSeconds) || epochSeconds <= 0) {
    return "Not checked yet";
  }
  const delta = Math.max(0, Math.floor(nowSeconds - epochSeconds));
  if (delta < 45) return "Last checked just now";
  if (delta < 3600) return `Last checked ${Math.floor(delta / 60)}m ago`;
  if (delta < 86400) return `Last checked ${Math.floor(delta / 3600)}h ago`;
  return `Last checked ${Math.floor(delta / 86400)}d ago`;
}

export interface ConflictRow {
  field: string;
  base: unknown;
  local: unknown;
  remote: unknown;
}

/**
 * Normalizes `outbox.preview` or `outbox.conflict.details` into an array of
 * field-level conflict rows. `dc-store` encodes `conflicts` as a JSON array of
 * `{ field, base, local, remote }`, while typed wrappers may treat it as a record.
 */
export function parseOutboxConflicts(raw: unknown): ConflictRow[] {
  if (!raw) return [];
  if (Array.isArray(raw)) {
    return raw
      .filter((entry): entry is Record<string, unknown> => typeof entry === "object" && entry !== null)
      .map((entry) => ({
        field: typeof entry.field === "string" ? entry.field : "unknown",
        base: entry.base ?? null,
        local: entry.local ?? null,
        remote: entry.remote ?? null,
      }));
  }
  if (typeof raw === "object") {
    return Object.entries(raw as Record<string, unknown>).map(([field, value]) => {
      if (typeof value === "object" && value !== null && !Array.isArray(value)) {
        const rec = value as Record<string, unknown>;
        return {
          field: typeof rec.field === "string" ? rec.field : field,
          base: rec.base ?? null,
          local: rec.local ?? null,
          remote: rec.remote ?? null,
        };
      }
      return { field, base: null, local: null, remote: value };
    });
  }
  return [];
}

/** Formats a single conflict/preview field value concisely for inline display. */
export function formatSyncValue(value: unknown, maxLen = 160): string {
  if (value === null || value === undefined) return "—";
  if (Array.isArray(value)) {
    return value.length ? value.map(String).join(", ") : "(none)";
  }
  const text = String(value).replace(/\s+/g, " ").trim();
  if (!text) return "(empty)";
  return text.length <= maxLen ? text : `${text.slice(0, maxLen - 1)}…`;
}

/** Builds a valid `dc-store` idempotency key (8..=128 ASCII identifier chars). */
export function buildOutboxIdempotencyKey(taskId: string, payloadDigest: string): string {
  const cleanTask = taskId.replace(/[^A-Za-z0-9_.:-]/g, "-").slice(0, 48) || "task";
  const cleanDigest = payloadDigest.replace(/[^A-Za-z0-9_.:-]/g, "").slice(0, 32) || "digest";
  return `gh-push:${cleanTask}:${cleanDigest}`.slice(0, 128);
}

export interface SequentialPollResult {
  polled: number;
  proposals: number;
  newProposals: number;
  updated: IssueSyncLink[];
  errors: Array<{ issueNumber: number; taskId: string; error: string }>;
  cancelled: boolean;
}

/**
 * Polls linked GitHub issues one by one with cancellation support so board-level
 * manual sync never saturates `gh` CLI rate limits.
 */
export async function pollLinkedIssuesSequentially(input: {
  links: readonly IssueSyncLink[];
  repoPath: string;
  poll: (params: { id: string; repo_path: string }) => Promise<IssueSyncLink>;
  isCancelled?: () => boolean;
  onProgress?: (done: number, total: number, link: IssueSyncLink) => void;
}): Promise<SequentialPollResult> {
  const updated: IssueSyncLink[] = [];
  const errors: SequentialPollResult["errors"] = [];
  let polled = 0;
  let proposals = 0;
  let newProposals = 0;
  let cancelled = false;

  for (let i = 0; i < input.links.length; i += 1) {
    if (input.isCancelled?.()) {
      cancelled = true;
      break;
    }
    const link = input.links[i]!;
    input.onProgress?.(i + 1, input.links.length, link);
    try {
      const next = await input.poll({ id: link.id, repo_path: input.repoPath });
      polled += 1;
      updated.push(next);
      if (next.pending_proposal) {
        proposals += 1;
        if (next.pending_proposal.remote_digest !== link.pending_proposal?.remote_digest) {
          newProposals += 1;
        }
      }
    } catch (cause) {
      errors.push({
        issueNumber: link.issue_number,
        taskId: link.task_id,
        error: explainError(cause),
      });
    }
  }

  return { polled, proposals, newProposals, updated, errors, cancelled };
}

/** Paginates `github_sync.list` up to a safe ceiling for board badge rendering. */
export async function listAllGitHubIssueSync(maxItems = 1000): Promise<IssueSyncLink[]> {
  const items: IssueSyncLink[] = [];
  let cursor: string | null = null;
  while (items.length < maxItems) {
    const page = await listGitHubIssueSync({ limit: 200, cursor });
    items.push(...page.items);
    if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
    cursor = page.next_cursor;
  }
  return items.slice(0, maxItems);
}

/** Paginates `outbox.list` up to a safe ceiling for board badge rendering. */
export async function listAllOutboxEntries(maxItems = 1000): Promise<OutboxEntry[]> {
  const items: OutboxEntry[] = [];
  let cursor: string | null = null;
  while (items.length < maxItems) {
    const page = await listOutboxEntries({ limit: 200, cursor });
    items.push(...page.items);
    if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
    cursor = page.next_cursor;
  }
  return items.slice(0, maxItems);
}
