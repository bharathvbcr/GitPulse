import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { Task } from "../workbench/client";
import type { IssueSyncLink, OutboxEntry } from "../workbench/githubSync";
import TaskGitHubSyncPanel from "./TaskGitHubSyncPanel.svelte";

function sampleTask(over: Partial<Task> = {}): Task {
  return {
    id: "task-1",
    revision: 2,
    updated_at: 100,
    title: "[#42] Fix watcher race",
    kind: "bug",
    status: "ready",
    priority: 1,
    severity: null,
    owner: null,
    due_at: null,
    labels: ["github-issue", "issue-42"],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 1,
    archived: false,
    completed_at: null,
    description: "Initial body",
    acceptance_criteria: [],
    checklist: [],
    links: [],
    locked_fields: ["title"],
    ...over,
  };
}

function sampleLink(over: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 3,
    task_id: "task-1",
    repo_slug: "acme/widgets",
    issue_number: 42,
    issue_url: "https://github.com/acme/widgets/issues/42",
    outbound_opt_in: false,
    last_seen: {
      title: "Fix watcher race",
      body: "Initial body",
      state: "open",
      labels: ["bug"],
      updated_at: "2026-12-01T00:00:00Z",
    },
    pending_proposal: null,
    last_dismissed_digest: null,
    created_at: 1,
    updated_at: 2,
    ...over,
  };
}

function sampleOutbox(over: Partial<OutboxEntry> = {}): OutboxEntry {
  return {
    id: "ob-1",
    revision: 2,
    sync_id: "sync-1",
    task_id: "task-1",
    op: "create_issue",
    repo_slug: "acme/widgets",
    issue_number: null,
    state: "outcome_unknown",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "create_issue:task-1:deadbeef",
    payload_digest: "deadbeef",
    payload: {
      op: "create_issue",
      task_id: "task-1",
      repo_slug: "acme/widgets",
      issue_number: null,
      fields: ["title", "body", "state", "labels"],
      title: "Fix watcher race",
      body: "Initial body",
      state: "open",
      labels: ["bug"],
    },
    attempts: 1,
    max_attempts: 5,
    next_attempt_at: 1,
    last_preflight_at: null,
    delivered_at: null,
    last_error: "Interrupted during process restart",
    conflict: null,
    created_at: 1,
    updated_at: 2,
    ...over,
  };
}

describe("TaskGitHubSyncPanel rendering", () => {
  it("renders linked controls and hides Push update when outbound_opt_in is false", () => {
    const { body } = render(TaskGitHubSyncPanel, {
      props: {
        task: sampleTask(),
        syncLink: sampleLink({ outbound_opt_in: false }),
        outboxEntries: [],
        checkoutPath: "/repo",
        repoSlug: "acme/widgets",
        onSyncChanged: () => {},
        onTaskReloaded: () => {},
      },
    });
    expect(body).toContain("acme/widgets#42");
    expect(body).toContain("Sync from GitHub");
    expect(body).toContain("Outbound: Off");
    expect(body).not.toContain("Push update to GitHub");
  });

  it("renders Push update to GitHub when outbound_opt_in is enabled", () => {
    const { body } = render(TaskGitHubSyncPanel, {
      props: {
        task: sampleTask(),
        syncLink: sampleLink({ outbound_opt_in: true }),
        outboxEntries: [],
        checkoutPath: "/repo",
        repoSlug: "acme/widgets",
        onSyncChanged: () => {},
        onTaskReloaded: () => {},
      },
    });
    expect(body).toContain("Outbound: On");
    expect(body).toContain("Push update to GitHub");
  });

  it("renders pending InboundProposal diffs with locked_skipped and conflicting_fields warnings", () => {
    const { body } = render(TaskGitHubSyncPanel, {
      props: {
        task: sampleTask(),
        syncLink: sampleLink({
          pending_proposal: {
            observed_at: 100,
            remote: {
              title: "Remote title",
              body: "Remote updated body",
              state: "closed",
              labels: ["bug", "urgent"],
            },
            remote_digest: "abc123",
            changed_fields: ["title", "body", "state", "labels"],
            locked_skipped: ["title"],
            applicable_fields: ["body", "state", "labels"],
            conflicting_fields: ["body"],
            conflicts: { body: { local: "Initial body", remote: "Remote updated body" } },
          },
        }),
        outboxEntries: [],
        checkoutPath: "/repo",
        repoSlug: "acme/widgets",
        onSyncChanged: () => {},
        onTaskReloaded: () => {},
      },
    });
    expect(body).toContain("Remote changes from GitHub #42");
    expect(body).toContain("Remote updated body");
    expect(body).toContain("Locked fields skipped: title.");
    expect(body).toContain("Conflicting local &amp; remote edits on: body.");
    expect(body).toContain("Accept changes");
    expect(body).toContain("Dismiss");
  });

  it("renders one-click Link for sync for legacy tasks with issue-N labels", () => {
    const { body } = render(TaskGitHubSyncPanel, {
      props: {
        task: sampleTask({ labels: ["issue-42"] }),
        syncLink: null,
        outboxEntries: [],
        checkoutPath: "/repo",
        repoSlug: "acme/widgets",
        onSyncChanged: () => {},
        onTaskReloaded: () => {},
      },
    });
    expect(body).toContain("GitHub Issue #42");
    expect(body).toContain("Link for sync");
  });

  it("surfaces outcome_unknown and conflict outbox entries with recovery and cancel controls", () => {
    const { body } = render(TaskGitHubSyncPanel, {
      props: {
        task: sampleTask(),
        syncLink: sampleLink(),
        outboxEntries: [
          sampleOutbox({ id: "ob-unknown", state: "outcome_unknown" }),
          sampleOutbox({
            id: "ob-conflict",
            state: "conflict",
            op: "update_issue",
            issue_number: 42,
            last_error: "3-way conflict",
            conflict: {
              detected_at: 10,
              fields: ["body"],
              details: {},
              remote: { title: "T", body: "R", state: "open", labels: [] },
            },
          }),
        ],
        checkoutPath: "/repo",
        repoSlug: "acme/widgets",
        onSyncChanged: () => {},
        onTaskReloaded: () => {},
      },
    });
    expect(body).toContain("outcome_unknown");
    expect(body).toContain("Reconcile &amp; deliver");
    expect(body).toContain("conflict");
    expect(body).toContain("Conflict on: body.");
    expect(body).toContain("Cancel");
  });
});
