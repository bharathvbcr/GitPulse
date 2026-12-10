import { describe, expect, it } from "vitest";
import type { IssueInfo } from "../ops/model";
import type { IssueSyncLink, OutboxEntry, OutboxPreview } from "./githubSync";
import {
  formatOutboxUpdateConfirmation,
  isValidRepoSlug,
  issueSnapshotFromInfo,
  outboxIdempotencyKey,
  repoSlugFromRemoteUrl,
  repoSlugFromRepository,
  syncCardBadge,
} from "./githubSyncHelpers";

describe("githubSyncHelpers", () => {
  it("validates owner/repo slugs and parses HTTPS, SSH, and identity keys", () => {
    expect(isValidRepoSlug("acme/widgets")).toBe(true);
    expect(isValidRepoSlug("acme/widgets/extra")).toBe(false);
    expect(isValidRepoSlug("local:/path/to/repo")).toBe(false);

    expect(repoSlugFromRemoteUrl("https://github.com/acme/widgets.git")).toBe("acme/widgets");
    expect(repoSlugFromRemoteUrl("git@github.com:acme/widgets.git")).toBe("acme/widgets");
    expect(repoSlugFromRemoteUrl("ssh://git@github.com/acme/widgets.git")).toBe("acme/widgets");
    expect(repoSlugFromRemoteUrl("github.com/acme/widgets")).toBe("acme/widgets");
    expect(repoSlugFromRemoteUrl("https://github.com/acme/widgets/issues/42")).toBe("acme/widgets");
    expect(repoSlugFromRemoteUrl("local:/Users/me/repo/.git")).toBeNull();
  });

  it("falls back to GitHub issue URLs in legacy task descriptions when repo has no remote_url", () => {
    expect(
      repoSlugFromRepository(
        { remote_url: null, identity_key: "local:/Users/me/repo/.git" },
        { description: "- **Issue URL**: https://github.com/bharathvbcr/GitPulse/issues/77", links: [] },
      ),
    ).toBe("bharathvbcr/GitPulse");
  });

  it("converts IssueInfo into a canonical IssueSnapshot", () => {
    const info: IssueInfo = {
      number: 9,
      title: "Sync body",
      body: "Full problem context",
      state: "OPEN",
      url: "https://github.com/acme/widgets/issues/9",
      labels: ["bug", "sync", "bug"],
      updated_at: "2026-12-01T00:00:00Z",
      author: "octocat",
    };
    expect(issueSnapshotFromInfo(info)).toEqual({
      title: "Sync body",
      body: "Full problem context",
      state: "open",
      labels: ["bug", "sync"],
      updated_at: "2026-12-01T00:00:00Z",
    });
  });

  it("produces valid deterministic outbox idempotency keys", () => {
    const key = outboxIdempotencyKey("create_issue", "task_123", "abcdef0123456789abcdef0123456789");
    expect(key).toMatch(/^[A-Za-z0-9._:-]{8,128}$/);
    expect(key).toBe("create_issue:task_123:abcdef0123456789abcdef01");
  });

  it("computes sync card badges for linked, proposal, and recovery states", () => {
    const baseLink: IssueSyncLink = {
      id: "sync-1",
      revision: 1,
      task_id: "t1",
      repo_slug: "acme/widgets",
      issue_number: 42,
      issue_url: "https://github.com/acme/widgets/issues/42",
      outbound_opt_in: false,
      last_seen: null,
      pending_proposal: null,
      last_dismissed_digest: null,
      created_at: 1,
      updated_at: 1,
    };
    const baseEntry: OutboxEntry = {
      id: "ob-1",
      revision: 1,
      sync_id: "sync-1",
      task_id: "t1",
      op: "update_issue",
      repo_slug: "acme/widgets",
      issue_number: 42,
      state: "outcome_unknown",
      confirmed: true,
      outbound_opt_in: true,
      idempotency_key: "update_issue:t1:deadbeef",
      payload_digest: "deadbeef",
      payload: {
        op: "update_issue",
        task_id: "t1",
        repo_slug: "acme/widgets",
        issue_number: 42,
        fields: ["title"],
        title: "Title",
        body: "Body",
        state: "open",
        labels: [],
      },
      attempts: 1,
      max_attempts: 5,
      next_attempt_at: 1,
      last_preflight_at: null,
      delivered_at: null,
      last_error: "timed out",
      conflict: null,
      created_at: 1,
      updated_at: 1,
    };

    expect(syncCardBadge(undefined, undefined)).toBeNull();
    expect(syncCardBadge(baseLink, [])).toMatchObject({ label: "GH #42", tone: "neutral" });
    expect(syncCardBadge(baseLink, [baseEntry])).toMatchObject({ label: "GH #42 · Recovery", tone: "warn" });
    expect(syncCardBadge(undefined, [baseEntry])).toMatchObject({ label: "GH · Recovery", tone: "warn" });
  });

  it("formats outbound update confirmation with target repo, payload, and digest", () => {
    const preview: OutboxPreview = {
      sync_id: "sync-1",
      op: "update_issue",
      repo_slug: "acme/widgets",
      issue_number: 42,
      outbound_opt_in: true,
      can_enqueue: true,
      payload_digest: "0123456789abcdef0123456789abcdef",
      conflicts: {},
      payload: {
        op: "update_issue",
        task_id: "t1",
        repo_slug: "acme/widgets",
        issue_number: 42,
        fields: ["title", "body"],
        title: "Fix sync",
        body: "Updated body",
        state: "open",
        labels: ["bug"],
      },
    };
    const msg = formatOutboxUpdateConfirmation(preview);
    expect(msg).toContain("acme/widgets#42");
    expect(msg).toContain("Fix sync");
    expect(msg).toContain("0123456789ab");
  });
});
