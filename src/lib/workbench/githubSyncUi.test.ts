import { describe, expect, it, vi } from "vitest";
import type { IssueInfo } from "../ops/model";
import type { TaskCard } from "./client";
import type { IssueSyncLink, OutboxEntry } from "./githubSync";
import {
  buildOutboxIdempotencyKey,
  describeSyncField,
  findLinkedTaskForIssue,
  isActiveOutboxEntry,
  issueInfoToSnapshot,
  parseGitHubRepoSlug,
  pollLinkedIssuesBatch,
  summarizeOutboxConflicts,
  syncChipForCard,
} from "./githubSyncUi";

function makeLink(overrides: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 1,
    task_id: "task-1",
    repo_slug: "acme/waylode",
    issue_number: 142,
    issue_url: "https://github.com/acme/waylode/issues/142",
    outbound_opt_in: false,
    last_seen: {
      title: "Fix OAuth token refresh on restart",
      body: "",
      state: "open",
      labels: ["auth", "bug"],
      updated_at: "2026-12-01T10:00:00Z",
    },
    pending_proposal: null,
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

function makeOutbox(overrides: Partial<OutboxEntry> = {}): OutboxEntry {
  return {
    id: "ob-1",
    revision: 1,
    sync_id: "sync-1",
    task_id: "task-1",
    op: "update_issue",
    repo_slug: "acme/waylode",
    issue_number: 142,
    state: "pending",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "task1-update-abc",
    payload_digest: "deadbeef1234",
    payload: {
      op: "update_issue",
      task_id: "task-1",
      repo_slug: "acme/waylode",
      issue_number: 142,
      fields: ["title"],
      title: "Updated title",
      body: "",
      state: "open",
      labels: ["auth"],
    },
    attempts: 1,
    max_attempts: 5,
    next_attempt_at: 1700000000,
    last_preflight_at: null,
    delivered_at: null,
    last_error: null,
    conflict: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

describe("parseGitHubRepoSlug", () => {
  it("extracts owner/repo from GitHub issue URLs and remotes", () => {
    expect(parseGitHubRepoSlug("https://github.com/acme/waylode/issues/142")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("https://ghe.internal.example/org/app/issues/9?foo=1")).toBe("org/app");
    expect(parseGitHubRepoSlug("https://github.com/acme/waylode.git")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("git@github.com:acme/waylode.git")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("ssh://git@github.com/acme/waylode.git")).toBe("acme/waylode");
  });

  it("returns null for empty or invalid URLs", () => {
    expect(parseGitHubRepoSlug("")).toBeNull();
    expect(parseGitHubRepoSlug(null)).toBeNull();
    expect(parseGitHubRepoSlug(undefined)).toBeNull();
    expect(parseGitHubRepoSlug("not-a-url")).toBeNull();
  });
});

describe("issueInfoToSnapshot", () => {
  it("normalizes IssueInfo into a 5-key IssueSnapshot", () => {
    const issue: IssueInfo = {
      number: 42,
      title: "Fix refresh",
      state: "CLOSED",
      url: "https://github.com/acme/waylode/issues/42",
      labels: ["bug", ""],
      updated_at: "2026-12-09T12:00:00Z",
      author: "alice",
    };
    expect(issueInfoToSnapshot(issue)).toEqual({
      title: "Fix refresh",
      body: "",
      state: "closed",
      labels: ["bug"],
      updated_at: "2026-12-09T12:00:00Z",
    });
  });

  it("defaults non-closed states to open and empty updated_at to null", () => {
    const issue: IssueInfo = {
      number: 7,
      title: "Open issue",
      state: "OPEN",
      url: "https://github.com/acme/waylode/issues/7",
      labels: [],
      updated_at: "",
      author: "bob",
    };
    expect(issueInfoToSnapshot(issue)).toEqual({
      title: "Open issue",
      body: "",
      state: "open",
      labels: [],
      updated_at: null,
    });
  });
});

describe("syncChipForCard", () => {
  it("returns null for unlinked tasks with no active outbox entries", () => {
    expect(syncChipForCard(undefined, undefined)).toBeNull();
    expect(syncChipForCard(undefined, [makeOutbox({ state: "delivered" })])).toBeNull();
    expect(syncChipForCard(undefined, [makeOutbox({ state: "cancelled" })])).toBeNull();
  });

  it("returns one concise Synced chip for a clean linked task", () => {
    const chip = syncChipForCard(makeLink({ issue_number: 138 }), []);
    expect(chip).toMatchObject({
      label: "#138 Synced",
      tone: "ok",
      state: "synced",
      issueNumber: 138,
    });
  });

  it("returns Update pending when an inbound proposal is waiting", () => {
    const chip = syncChipForCard(
      makeLink({
        issue_number: 142,
        pending_proposal: {
          observed_at: 1700000100,
          remote: { title: "New title", body: "", state: "open", labels: ["auth"] },
          remote_digest: "abc",
          changed_fields: ["title", "labels"],
          locked_skipped: [],
          applicable_fields: ["title", "labels"],
          conflicting_fields: [],
          conflicts: {},
        },
      }),
    );
    expect(chip).toMatchObject({
      label: "#142 Update pending",
      tone: "warn",
      state: "pending_proposal",
    });
  });

  it("prioritizes conflict > outcome_unknown > failed > pushing over inbound proposals", () => {
    const linkWithProposal = makeLink({
      pending_proposal: {
        observed_at: 1700000100,
        remote: { title: "New", body: "", state: "open", labels: [] },
        remote_digest: "abc",
        changed_fields: ["title"],
        locked_skipped: [],
        applicable_fields: ["title"],
        conflicting_fields: [],
        conflicts: {},
      },
    });

    expect(
      syncChipForCard(linkWithProposal, [
        makeOutbox({ state: "outcome_unknown" }),
        makeOutbox({
          id: "ob-2",
          state: "conflict",
          conflict: {
            detected_at: 1700000200,
            fields: ["title"],
            details: {},
            remote: { title: "Remote", body: "", state: "open", labels: [] },
          },
        }),
      ]),
    ).toMatchObject({ label: "#142 Sync conflict", tone: "danger", state: "conflict" });

    expect(syncChipForCard(linkWithProposal, [makeOutbox({ state: "outcome_unknown" })])).toMatchObject({
      label: "#142 Delivery unknown",
      tone: "warn",
      state: "outcome_unknown",
    });

    expect(syncChipForCard(linkWithProposal, [makeOutbox({ state: "failed", last_error: "502" })])).toMatchObject({
      label: "#142 Push failed",
      tone: "danger",
      state: "failed",
    });

    expect(syncChipForCard(linkWithProposal, [makeOutbox({ state: "delivering" })])).toMatchObject({
      label: "#142 Pushing",
      tone: "accent",
      state: "pushing",
    });
  });

  it("reports Outbox stale instead of Synced when outboxUnavailable is true and no active entry is known", () => {
    expect(syncChipForCard(makeLink({ issue_number: 142 }), [], { outboxUnavailable: true })).toMatchObject({
      label: "#142 Outbox stale",
      tone: "warn",
      state: "outbox_unavailable",
    });
    // Preserved outcome_unknown entry still takes precedence over outboxUnavailable
    expect(
      syncChipForCard(makeLink({ issue_number: 142 }), [makeOutbox({ state: "outcome_unknown" })], { outboxUnavailable: true }),
    ).toMatchObject({
      label: "#142 Delivery unknown",
      tone: "warn",
      state: "outcome_unknown",
    });
  });
});

describe("findLinkedTaskForIssue", () => {
  const makeCard = (id: string, title: string): TaskCard => ({
    id,
    revision: 1,
    updated_at: 1700000000,
    title,
    kind: "bug",
    status: "ready",
    priority: 2,
    severity: null,
    owner: null,
    due_at: null,
    labels: [],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 0,
    parent_item_id: null,
    archived: false,
    completed_at: null,
  });

  it("resolves a task from durable sync links even when title/label markers were replaced", () => {
    const renamed = makeCard("task-1", "Renamed after accepting inbound title");
    const links = new Map<string, IssueSyncLink>([
      ["task-1", makeLink({ task_id: "task-1", repo_slug: "acme/waylode", issue_number: 142 })],
    ]);

    expect(findLinkedTaskForIssue([renamed], links, 142, "acme/waylode")).toBe(renamed);
    expect(findLinkedTaskForIssue([renamed], links, 142, "ACME/WAYLODE")).toBe(renamed);
    expect(findLinkedTaskForIssue([renamed], links, 142, "other/repo")).toBeUndefined();
    expect(findLinkedTaskForIssue([renamed], links, 999, "acme/waylode")).toBeUndefined();
  });
});

describe("pollLinkedIssuesBatch", () => {
  it("enforces bounded concurrency, reports progress, and isolates per-item errors", async () => {
    const targets = Array.from({ length: 7 }, (_, i) => ({
      link: makeLink({ id: `sync-${i}`, task_id: `task-${i}`, issue_number: i + 1 }),
      repoPath: "/repos/waylode",
    }));

    let inFlight = 0;
    let peak = 0;
    const progressCalls: number[] = [];

    const result = await pollLinkedIssuesBatch(
      targets,
      async ({ link }) => {
        inFlight += 1;
        peak = Math.max(peak, inFlight);
        await new Promise((resolve) => setTimeout(resolve, 5));
        inFlight -= 1;
        if (link.issue_number === 3) {
          throw new Error("gh rate limit");
        }
        if (link.issue_number === 2) {
          return {
            ...link,
            pending_proposal: {
              observed_at: 1,
              remote: { title: "Changed", body: "", state: "open", labels: [] },
              remote_digest: "d",
              changed_fields: ["title"],
              locked_skipped: [],
              applicable_fields: ["title"],
              conflicting_fields: [],
              conflicts: {},
            },
          };
        }
        return link;
      },
      {
        concurrency: 2,
        onProgress: (p) => progressCalls.push(p.completed),
      },
    );

    expect(peak).toBeLessThanOrEqual(2);
    expect(result.updated).toHaveLength(6);
    expect(result.proposals).toBe(1);
    expect(result.errors).toHaveLength(1);
    expect(result.errors[0]?.link.issue_number).toBe(3);
    expect(progressCalls).toEqual([1, 2, 3, 4, 5, 6, 7]);
  });

  it("handles an empty target list without calling pollFn", async () => {
    const pollFn = vi.fn();
    const result = await pollLinkedIssuesBatch([], pollFn);
    expect(pollFn).not.toHaveBeenCalled();
    expect(result).toEqual({ updated: [], proposals: 0, errors: [] });
  });
});

describe("helpers", () => {
  it("identifies active vs terminal outbox states", () => {
    expect(isActiveOutboxEntry({ state: "pending" })).toBe(true);
    expect(isActiveOutboxEntry({ state: "delivering" })).toBe(true);
    expect(isActiveOutboxEntry({ state: "outcome_unknown" })).toBe(true);
    expect(isActiveOutboxEntry({ state: "conflict" })).toBe(true);
    expect(isActiveOutboxEntry({ state: "failed" })).toBe(true);
    expect(isActiveOutboxEntry({ state: "delivered" })).toBe(false);
    expect(isActiveOutboxEntry({ state: "cancelled" })).toBe(false);
  });

  it("builds bounded idempotency keys and formats fields and conflicts", () => {
    const key = buildOutboxIdempotencyKey("task-123", "update_issue", "sha256:abcdef0123456789", "abc99");
    expect(key).toBe("task-123-update_issue-sha256abcdef-abc99");
    expect(describeSyncField("title")).toBe("Title");
    expect(describeSyncField("body")).toBe("Body");
    expect(
      summarizeOutboxConflicts({
        title: "Remote title changed",
        labels: { reason: "Diverged labels" },
        ignored: false,
      }),
    ).toEqual(["title: Remote title changed", "labels: Diverged labels"]);
  });
});
