import { describe, expect, it, vi } from "vitest";
import {
  buildOutboxIdempotencyKey,
  cardSyncBadge,
  formatLockedSkipped,
  formatRelativeSyncTime,
  formatSyncValue,
  parseGitHubRepoSlug,
  parseOutboxConflicts,
  pollLinkedIssuesSequentially,
  snapshotFromIssueInfo,
  snapshotFromTask,
  syncFieldLabel,
} from "./githubSyncUi";
import type { IssueSyncLink, OutboxEntry } from "./githubSync";

function makeLink(overrides: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 1,
    task_id: "task-1",
    repo_slug: "bharathvbcr/GitPulse",
    issue_number: 142,
    issue_url: "https://github.com/bharathvbcr/GitPulse/issues/142",
    outbound_opt_in: false,
    last_seen: {
      title: "Fix OAuth token refresh on wake",
      body: "Original body",
      state: "open",
      labels: ["auth"],
      updated_at: "2026-12-09T10:00:00Z",
    },
    pending_proposal: null,
    last_dismissed_digest: null,
    created_at: 1000,
    updated_at: 1200,
    ...overrides,
  };
}

function makeOutbox(overrides: Partial<OutboxEntry> = {}): OutboxEntry {
  return {
    id: "outbox-1",
    revision: 1,
    sync_id: "sync-1",
    task_id: "task-1",
    op: "update_issue",
    repo_slug: "bharathvbcr/GitPulse",
    issue_number: 142,
    state: "pending",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "gh-push:task-1:abcdef12",
    payload_digest: "abcdef1234567890",
    payload: {
      op: "update_issue",
      task_id: "task-1",
      repo_slug: "bharathvbcr/GitPulse",
      issue_number: 142,
      fields: ["title", "body", "state", "labels"],
      title: "Fix OAuth token refresh on wake",
      body: "Updated body",
      state: "open",
      labels: ["auth"],
    },
    attempts: 0,
    max_attempts: 5,
    next_attempt_at: 1200,
    last_preflight_at: null,
    delivered_at: null,
    last_error: null,
    conflict: null,
    created_at: 1200,
    updated_at: 1200,
    ...overrides,
  };
}

describe("parseGitHubRepoSlug", () => {
  it("extracts owner/repo from GitHub and GHE issue URLs", () => {
    expect(parseGitHubRepoSlug("https://github.com/bharathvbcr/GitPulse/issues/42")).toBe("bharathvbcr/GitPulse");
    expect(parseGitHubRepoSlug("https://ghe.example.com/org-1/repo.name/issues/9")).toBe("org-1/repo.name");
  });

  it("extracts owner/repo from HTTPS and SSH git remotes", () => {
    expect(parseGitHubRepoSlug("https://github.com/bharathvbcr/GitPulse.git")).toBe("bharathvbcr/GitPulse");
    expect(parseGitHubRepoSlug("git@github.com:bharathvbcr/GitPulse.git")).toBe("bharathvbcr/GitPulse");
    expect(parseGitHubRepoSlug("ssh://git@github.com/bharathvbcr/GitPulse.git")).toBe("bharathvbcr/GitPulse");
  });

  it("returns null for non-repo or invalid URLs", () => {
    expect(parseGitHubRepoSlug("")).toBeNull();
    expect(parseGitHubRepoSlug(null)).toBeNull();
    expect(parseGitHubRepoSlug("https://example.invalid/1")).toBeNull();
    expect(parseGitHubRepoSlug("javascript:alert(1)")).toBeNull();
  });
});

describe("snapshot builders", () => {
  it("normalizes IssueInfo into a canonical IssueSnapshot", () => {
    expect(
      snapshotFromIssueInfo({
        title: "Bug",
        state: "CLOSED",
        labels: ["bug", ""],
        updated_at: "2026-12-09T10:00:00Z",
      }),
    ).toEqual({
      title: "Bug",
      body: "",
      state: "closed",
      labels: ["bug"],
      updated_at: "2026-12-09T10:00:00Z",
    });
  });

  it("maps done task status to closed issue state", () => {
    expect(
      snapshotFromTask({
        title: "Ship it",
        description: "Details",
        status: "done",
        labels: ["release"],
      }),
    ).toEqual({
      title: "Ship it",
      body: "Details",
      state: "closed",
      labels: ["release"],
      updated_at: null,
    });
  });
});

describe("cardSyncBadge", () => {
  it("returns synced badge for clean linked tasks", () => {
    const badge = cardSyncBadge(makeLink(), []);
    expect(badge).toMatchObject({ issueNumber: 142, state: "synced", tone: "ok", label: "#142" });
  });

  it("prioritizes conflict over inbound proposal and queued writes", () => {
    const link = makeLink({
      pending_proposal: {
        observed_at: 1300,
        remote: { title: "New", body: "", state: "open", labels: [] },
        remote_digest: "dig-1",
        changed_fields: ["title"],
        locked_skipped: [],
        applicable_fields: ["title"],
        conflicting_fields: [],
        conflicts: {},
      },
    });
    const outbox = [
      makeOutbox({ state: "pending" }),
      makeOutbox({
        id: "outbox-2",
        state: "conflict",
        conflict: {
          detected_at: 1350,
          fields: ["title"],
          details: {},
          remote: { title: "Remote", body: "", state: "open", labels: [] },
        },
      }),
    ];
    expect(cardSyncBadge(link, outbox)).toMatchObject({ state: "conflict", tone: "danger" });
  });

  it("highlights inbound proposals with warn tone and queued writes with accent tone", () => {
    const linkWithProposal = makeLink({
      pending_proposal: {
        observed_at: 1300,
        remote: { title: "New", body: "", state: "open", labels: [] },
        remote_digest: "dig-1",
        changed_fields: ["title", "labels"],
        locked_skipped: ["body"],
        applicable_fields: ["title", "labels"],
        conflicting_fields: [],
        conflicts: {},
      },
    });
    expect(cardSyncBadge(linkWithProposal, [])).toMatchObject({ state: "inbound", tone: "warn" });
    expect(cardSyncBadge(makeLink(), [makeOutbox({ state: "pending" })])).toMatchObject({
      state: "queued",
      tone: "accent",
    });
    expect(cardSyncBadge(makeLink(), [makeOutbox({ state: "outcome_unknown" })])).toMatchObject({
      state: "uncertain",
      tone: "danger",
    });
  });
});

describe("copy and conflict formatting", () => {
  it("formats locked skipped fields and relative sync times", () => {
    expect(syncFieldLabel("body")).toBe("Description");
    expect(formatLockedSkipped(["body"])).toBe("Description is locked and skipped");
    expect(formatLockedSkipped(["title", "body"])).toBe("Title and Description are locked and skipped");
    expect(formatRelativeSyncTime(1000, 1020)).toBe("Last checked just now");
    expect(formatRelativeSyncTime(1000, 1120)).toBe("Last checked 2m ago");
    expect(formatRelativeSyncTime(null, 1120)).toBe("Not checked yet");
  });

  it("parses both array and record conflict payloads", () => {
    expect(
      parseOutboxConflicts([{ field: "title", base: "A", local: "B", remote: "C" }]),
    ).toEqual([{ field: "title", base: "A", local: "B", remote: "C" }]);
    expect(
      parseOutboxConflicts({ body: { base: "1", local: "2", remote: "3" } }),
    ).toEqual([{ field: "body", base: "1", local: "2", remote: "3" }]);
    expect(formatSyncValue(["auth", "bug"])).toBe("auth, bug");
    expect(buildOutboxIdempotencyKey("task-1", "a".repeat(64)).length).toBeGreaterThanOrEqual(8);
  });
});

describe("pollLinkedIssuesSequentially", () => {
  it("polls sequentially, counts inbound proposals, isolates errors, and honors cancellation", async () => {
    const links = [
      makeLink({ id: "sync-1", task_id: "t1", issue_number: 1 }),
      makeLink({ id: "sync-2", task_id: "t2", issue_number: 2 }),
      makeLink({ id: "sync-3", task_id: "t3", issue_number: 3 }),
    ];
    let cancel = false;
    const order: string[] = [];
    const poll = vi.fn(async ({ id }: { id: string; repo_path: string }) => {
      order.push(id);
      if (id === "sync-1") {
        return makeLink({
          id,
          task_id: "t1",
          issue_number: 1,
          pending_proposal: {
            observed_at: 1500,
            remote: { title: "Updated", body: "", state: "open", labels: [] },
            remote_digest: "new-digest",
            changed_fields: ["title"],
            locked_skipped: [],
            applicable_fields: ["title"],
            conflicting_fields: [],
            conflicts: {},
          },
        });
      }
      if (id === "sync-2") {
        cancel = true;
        throw new Error("gh rate limit");
      }
      return makeLink({ id, task_id: "t3", issue_number: 3 });
    });

    const result = await pollLinkedIssuesSequentially({
      links,
      repoPath: "/repo",
      poll,
      isCancelled: () => cancel,
    });

    expect(order).toEqual(["sync-1", "sync-2"]);
    expect(result.polled).toBe(1);
    expect(result.proposals).toBe(1);
    expect(result.newProposals).toBe(1);
    expect(result.errors).toHaveLength(1);
    expect(result.errors[0]?.issueNumber).toBe(2);
    expect(result.cancelled).toBe(true);
  });
});
