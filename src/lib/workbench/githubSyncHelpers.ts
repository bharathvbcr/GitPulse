/**
 * Shared pure helpers for wiring two-way GitHub issue synchronization
 * (`githubSync.ts`) into Remote import and the Tasks board.
 */

import type { IssueInfo } from "../ops/model";
import type { Repository, Task } from "./client";
import type { IssueSnapshot, IssueSyncLink, OutboxEntry, OutboxOp, OutboxPreview } from "./githubSync";

const SLUG_PART = /^[A-Za-z0-9._-]{1,100}$/;

/** Validates that a string is a clean `owner/repo` slug matching dc-store's rule. */
export function isValidRepoSlug(value: string | null | undefined): value is string {
  if (typeof value !== "string") return false;
  const trimmed = value.trim();
  const slash = trimmed.indexOf("/");
  if (slash <= 0 || trimmed.indexOf("/", slash + 1) !== -1) return false;
  const owner = trimmed.slice(0, slash);
  const repo = trimmed.slice(slash + 1);
  return SLUG_PART.test(owner) && SLUG_PART.test(repo);
}

/**
 * Extracts a GitHub `owner/repo` slug from a git remote URL or identity key,
 * returning null when the string does not name a valid `owner/repo`.
 */
export function repoSlugFromRemoteUrl(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;

  // Already a bare owner/repo slug
  if (isValidRepoSlug(trimmed)) return trimmed;

  // SSH SCP-like syntax: git@github.com:owner/repo(.git)
  const scp = /^[^@\s]+@[^:\s]+:([^/\s]+\/[^/\s]+?)(?:\.git)?\/?$/i.exec(trimmed);
  if (scp && isValidRepoSlug(scp[1])) return scp[1];

  // HTTPS / SSH URL: https://github.com/owner/repo(.git) or .../issues/N
  const urlMatch = /^(?:https?|ssh|git):\/\/(?:[^@\s]+@)?[^/\s]+\/([^/\s]+\/[^/\s]+?)(?:\.git)?(?:\/(?:issues|pull)\/\d+)?\/?$/i.exec(trimmed);
  if (urlMatch && isValidRepoSlug(urlMatch[1])) return urlMatch[1];

  // Identity key syntax: github.com/owner/repo or host/owner/repo
  const hostSlug = /^(?!local:)[^/\s:]+\.[^/\s:]+\/([^/\s]+\/[^/\s]+?)(?:\.git)?\/?$/i.exec(trimmed);
  if (hostSlug && isValidRepoSlug(hostSlug[1])) return hostSlug[1];

  return null;
}

/**
 * Resolves the GitHub `owner/repo` slug for a repository, falling back to any
 * GitHub issue URL recorded in a legacy task's description or links.
 */
export function repoSlugFromRepository(
  repo: Pick<Repository, "remote_url" | "identity_key"> | null | undefined,
  task?: Pick<Task, "description" | "links"> | null,
): string | null {
  const fromRemote = repoSlugFromRemoteUrl(repo?.remote_url);
  if (fromRemote) return fromRemote;

  const fromIdentity = repoSlugFromRemoteUrl(repo?.identity_key);
  if (fromIdentity) return fromIdentity;

  if (task) {
    for (const link of Array.isArray(task.links) ? task.links : []) {
      const fromLink = repoSlugFromRemoteUrl(link?.url);
      if (fromLink) return fromLink;
    }
    if (typeof task.description === "string") {
      const match = /https?:\/\/[^\s/]+\/([A-Za-z0-9._-]+\/[A-Za-z0-9._-]+)\/issues\/\d+/i.exec(task.description);
      if (match && isValidRepoSlug(match[1])) return match[1];
    }
  }

  return null;
}

/**
 * Converts a Remote pane `IssueInfo` record into the canonical 5-key
 * `IssueSnapshot` expected by `github_sync.link` (`last_seen`).
 */
export function issueSnapshotFromInfo(issue: IssueInfo): IssueSnapshot {
  const state: "open" | "closed" =
    typeof issue.state === "string" && issue.state.trim().toLowerCase() === "closed"
      ? "closed"
      : "open";
  const labels = Array.isArray(issue.labels)
    ? Array.from(new Set(issue.labels.filter((l): l is string => typeof l === "string" && l.trim().length > 0).map((l) => l.trim()))).sort()
    : [];
  const updatedAt = typeof issue.updated_at === "string" && issue.updated_at.trim() ? issue.updated_at.trim() : null;
  return {
    title: typeof issue.title === "string" ? issue.title : "",
    body: typeof issue.body === "string" ? issue.body : "",
    state,
    labels,
    updated_at: updatedAt,
  };
}

/**
 * Builds a deterministic, valid `8..=128` ASCII identifier idempotency key for
 * `outbox.enqueue`, scoped to the operation, task, and payload digest.
 */
export function outboxIdempotencyKey(op: OutboxOp, taskId: string, payloadDigest: string): string {
  const cleanTask = taskId.replace(/[^A-Za-z0-9._:-]/g, "-").slice(0, 48) || "task";
  const cleanDigest = payloadDigest.replace(/[^A-Za-z0-9]/g, "").slice(0, 24) || "00000000";
  const key = `${op}:${cleanTask}:${cleanDigest}`;
  return key.length >= 8 ? key.slice(0, 128) : `${key}-00000000`.slice(0, 128);
}

/** Outbox states that need user attention or recovery on the board / detail panel. */
export function isAttentionOutboxState(state: OutboxEntry["state"]): boolean {
  return state === "outcome_unknown" || state === "conflict" || state === "failed" || state === "pending";
}

export interface SyncCardBadge {
  label: string;
  tone: "neutral" | "accent" | "warn" | "danger";
  title: string;
}

/**
 * Summarizes a task's GitHub sync and outbox status into a compact board badge,
 * or null when the task has neither a sync link nor an attention-needing outbox row.
 */
export function syncCardBadge(
  link: IssueSyncLink | undefined,
  outboxEntries: readonly OutboxEntry[] | undefined,
): SyncCardBadge | null {
  const attention = (outboxEntries ?? []).filter((e) => isAttentionOutboxState(e.state));
  const unknown = attention.find((e) => e.state === "outcome_unknown");
  const conflict = attention.find((e) => e.state === "conflict");
  const failed = attention.find((e) => e.state === "failed");

  if (link) {
    const tag = `GH #${link.issue_number}`;
    if (unknown) {
      return {
        label: `${tag} · Recovery`,
        tone: "warn",
        title: `GitHub #${link.issue_number} (${link.repo_slug}): interrupted delivery needs reconciliation.`,
      };
    }
    if (conflict) {
      return {
        label: `${tag} · Conflict`,
        tone: "danger",
        title: `GitHub #${link.issue_number} (${link.repo_slug}): outbound update conflicts with remote changes.`,
      };
    }
    if (failed) {
      return {
        label: `${tag} · Outbox failed`,
        tone: "danger",
        title: `GitHub #${link.issue_number} (${link.repo_slug}): ${failed.last_error || "outbound delivery failed."}`,
      };
    }
    if (link.pending_proposal) {
      const count = link.pending_proposal.changed_fields.length;
      return {
        label: `${tag} · Update`,
        tone: "accent",
        title: `GitHub #${link.issue_number} (${link.repo_slug}): ${count} remote ${count === 1 ? "field" : "fields"} changed. Open task to review.`,
      };
    }
    return {
      label: tag,
      tone: "neutral",
      title: `Linked to GitHub ${link.repo_slug}#${link.issue_number}${link.outbound_opt_in ? " (outbound enabled)" : ""}`,
    };
  }

  if (unknown) {
    return {
      label: "GH · Recovery",
      tone: "warn",
      title: `Interrupted GitHub ${unknown.op} for ${unknown.repo_slug}. Open task to reconcile.`,
    };
  }
  if (conflict) {
    return {
      label: "GH · Conflict",
      tone: "danger",
      title: `GitHub ${conflict.op} conflict for ${conflict.repo_slug}. Open task to resolve.`,
    };
  }
  if (failed) {
    return {
      label: "GH · Failed",
      tone: "danger",
      title: `GitHub ${failed.op} failed for ${failed.repo_slug}: ${failed.last_error || "open task to review."}`,
    };
  }
  return null;
}

/**
 * Formats an explicit confirmation message for pushing an update to a linked
 * GitHub issue through the durable outbox, naming the exact payload and digest.
 */
export function formatOutboxUpdateConfirmation(preview: OutboxPreview): string {
  const shortDigest = preview.payload_digest.slice(0, 12);
  const bodySnippet = preview.payload.body.trim();
  const excerpt = bodySnippet.length > 240 ? `${bodySnippet.slice(0, 240)}…` : (bodySnippet || "(empty)");
  const lines = [
    `Push local updates to ${preview.repo_slug}#${preview.issue_number ?? "?"}?`,
    "",
    `Title: ${preview.payload.title}`,
    `State: ${preview.payload.state}`,
    `Fields: ${preview.payload.fields.join(", ")}`,
    preview.payload.labels.length > 0 ? `Labels: ${preview.payload.labels.join(", ")}` : "Labels: (none)",
    `Body: ${excerpt}`,
    "",
    `Payload digest: ${shortDigest}…`,
  ];
  return lines.join("\n");
}
