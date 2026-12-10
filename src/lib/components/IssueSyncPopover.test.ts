import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import IssueSyncPopover from "./IssueSyncPopover.svelte";
import type { IssueInfo } from "../ops/model";
import type { TaskCard } from "../workbench/client";
import type { IssueSyncLink, OutboxEntry } from "../workbench/githubSync";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "IssueSyncPopover.svelte"), "utf8");

const baseIssue: IssueInfo = {
  number: 142,
  title: "Fix OAuth token refresh on wake",
  state: "OPEN",
  url: "https://github.com/acme/dev-workspace/issues/142",
  labels: ["bug", "auth"],
  updated_at: "2026-12-09T15:00:00Z",
  author: "octocat",
};

const baseTask: TaskCard = {
  id: "task-142",
  revision: 2,
  updated_at: 1700000000,
  title: "[#142] Fix OAuth token refresh on wake",
  kind: "bug",
  status: "in_progress",
  priority: 1,
  severity: null,
  owner: null,
  due_at: null,
  labels: ["github-issue", "issue-142", "bug", "auth"],
  repository_ids: ["repo-1"],
  primary_repository_id: "repo-1",
  home_workspace_id: null,
  position: 0,
  archived: false,
  completed_at: null,
};

const baseLink: IssueSyncLink = {
  id: "sync-142",
  revision: 3,
  task_id: "task-142",
  repo_slug: "acme/dev-workspace",
  issue_number: 142,
  issue_url: "https://github.com/acme/dev-workspace/issues/142",
  outbound_opt_in: false,
  last_seen: {
    title: "Fix OAuth token refresh on wake",
    body: "Original body",
    state: "open",
    labels: ["bug", "auth"],
    updated_at: "2026-12-09T14:00:00Z",
  },
  pending_proposal: null,
  last_dismissed_digest: null,
  created_at: 1700000000,
  updated_at: 1700000010,
};

const noop = () => {};

describe("IssueSyncPopover rendering", () => {
  it("offers one-click Link existing task for legacy unlinked tasks", () => {
    const { body } = render(IssueSyncPopover, {
      props: {
        issue: baseIssue,
        task: baseTask,
        link: null,
        repoPath: "/repos/dev-workspace",
        onClose: noop,
        onLinkUpdated: noop,
        onOutboxUpdated: noop,
        onOpenTask: noop,
      },
    });
    expect(body).toContain("Issue #142 · In tasks");
    expect(body).toContain("Link existing task");
    expect(body).toContain("Open task on board");
    expect(body).not.toContain("Preview and push");
  });

  it("renders Check GitHub, Allow push to GitHub, and Preview and push when linked", () => {
    const { body } = render(IssueSyncPopover, {
      props: {
        issue: baseIssue,
        task: baseTask,
        link: baseLink,
        repoPath: "/repos/dev-workspace",
        onClose: noop,
        onLinkUpdated: noop,
        onOutboxUpdated: noop,
        onOpenTask: noop,
      },
    });
    expect(body).toContain("Issue #142 · Linked to task");
    expect(body).toContain("Check GitHub");
    expect(body).toContain("Allow push to GitHub");
    expect(body).toContain("Preview and push");
    expect(body).toMatch(/<button[^>]*disabled[^>]*>[\s\S]*?Preview and push/);
  });

  it("renders pending inbound proposal field diff with Accept and Dismiss buttons", () => {
    const linkWithProposal: IssueSyncLink = {
      ...baseLink,
      outbound_opt_in: true,
      pending_proposal: {
        observed_at: 1700000050,
        remote: {
          title: "Fix OAuth token refresh on wake",
          body: "Original body",
          state: "open",
          labels: ["bug", "auth", "priority:high"],
          updated_at: "2026-12-09T15:00:00Z",
        },
        remote_digest: "abc123",
        changed_fields: ["labels"],
        locked_skipped: [],
        applicable_fields: ["labels"],
        conflicting_fields: [],
        conflicts: {},
      },
    };
    const { body } = render(IssueSyncPopover, {
      props: {
        issue: baseIssue,
        task: baseTask,
        link: linkWithProposal,
        repoPath: "/repos/dev-workspace",
        onClose: noop,
        onLinkUpdated: noop,
        onOutboxUpdated: noop,
        onOpenTask: noop,
      },
    });
    expect(body).toContain("1 remote update ready");
    expect(body).toContain("Labels");
    expect(body).toContain("+priority:high");
    expect(body).toContain("Accept");
    expect(body).toContain("Dismiss");
  });

  it("renders conflict and outcome_unknown recovery actions", () => {
    const conflictOutbox: OutboxEntry = {
      id: "ob-1",
      revision: 2,
      sync_id: "sync-142",
      task_id: "task-142",
      op: "update_issue",
      repo_slug: "acme/dev-workspace",
      issue_number: 142,
      state: "conflict",
      confirmed: true,
      outbound_opt_in: true,
      idempotency_key: "push-sync142-digest",
      payload_digest: "deadbeef",
      payload: {
        op: "update_issue",
        task_id: "task-142",
        repo_slug: "acme/dev-workspace",
        issue_number: 142,
        fields: ["title"],
        title: "Updated",
        body: "",
        state: "open",
        labels: [],
      },
      attempts: 1,
      max_attempts: 5,
      next_attempt_at: 0,
      last_preflight_at: 1700000060,
      delivered_at: null,
      last_error: null,
      conflict: {
        detected_at: 1700000060,
        fields: ["title"],
        details: {},
        remote: { title: "Remote", body: "", state: "open", labels: [] },
      },
      created_at: 1700000050,
      updated_at: 1700000060,
    };

    const conflictRender = render(IssueSyncPopover, {
      props: {
        issue: baseIssue,
        task: baseTask,
        link: { ...baseLink, outbound_opt_in: true },
        outboxEntry: conflictOutbox,
        repoPath: "/repos/dev-workspace",
        onClose: noop,
        onLinkUpdated: noop,
        onOutboxUpdated: noop,
        onOpenTask: noop,
      },
    });
    expect(conflictRender.body).toContain("Push blocked by remote conflict");
    expect(conflictRender.body).toContain("Conflicting fields: title");
    expect(conflictRender.body).toContain("Cancel push");

    const unknownRender = render(IssueSyncPopover, {
      props: {
        issue: baseIssue,
        task: baseTask,
        link: { ...baseLink, outbound_opt_in: true },
        outboxEntry: { ...conflictOutbox, state: "outcome_unknown", conflict: null },
        repoPath: "/repos/dev-workspace",
        onClose: noop,
        onLinkUpdated: noop,
        onOutboxUpdated: noop,
        onOpenTask: noop,
      },
    });
    expect(unknownRender.body).toContain("Previous push outcome unknown");
    expect(unknownRender.body).toContain("Reconcile &amp; deliver");
  });

  it("enforces explicit opt-in, confirmed payload digest, and shared popover exit contract", () => {
    expect(source).toContain("use:portal");
    expect(source).toContain("use:popover");
    expect(source).toContain("out:popoverExit");
    expect(source).toContain("outbound_opt_in: true");
    expect(source).toContain("confirmed: true");
    expect(source).toContain("confirm_payload_digest: digest");
  });
});
