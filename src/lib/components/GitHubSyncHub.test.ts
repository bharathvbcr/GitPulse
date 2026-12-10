import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import GitHubSyncHub from "./GitHubSyncHub.svelte";
import { githubSyncStore } from "../stores/githubSyncStore";
import type { IssueSyncLink, OutboxEntry } from "../workbench/githubSync";

const source = readFileSync(new URL("./GitHubSyncHub.svelte", import.meta.url), "utf8");
const taskBoardSource = readFileSync(new URL("./TaskBoard.svelte", import.meta.url), "utf8");
const githubPanelSource = readFileSync(new URL("./GitHubPanel.svelte", import.meta.url), "utf8");

function sampleLinks(): IssueSyncLink[] {
  return [
    {
      id: "sync-142",
      revision: 2,
      task_id: "task-142",
      repo_slug: "acme/waylode",
      issue_number: 142,
      issue_url: "https://github.com/acme/waylode/issues/142",
      outbound_opt_in: true,
      last_seen: {
        title: "Fix OAuth token refresh on wake",
        body: "Local body",
        state: "open",
        labels: ["auth"],
      },
      pending_proposal: {
        observed_at: 1700000100,
        remote: {
          title: "Fix OAuth token refresh on wake",
          body: "Updated body",
          state: "closed",
          labels: ["auth", "priority:high"],
        },
        remote_digest: "digest-142",
        changed_fields: ["state", "labels"],
        locked_skipped: ["body"],
        applicable_fields: ["state", "labels"],
        conflicting_fields: [],
        conflicts: {},
      },
      last_dismissed_digest: null,
      created_at: 1700000000,
      updated_at: 1700000100,
    },
    {
      id: "sync-129",
      revision: 2,
      task_id: "task-129",
      repo_slug: "acme/waylode",
      issue_number: 129,
      issue_url: "https://github.com/acme/waylode/issues/129",
      outbound_opt_in: true,
      last_seen: {
        title: "CLI export drops empty tags",
        body: "Body",
        state: "open",
        labels: ["cli"],
      },
      pending_proposal: {
        observed_at: 1700000100,
        remote: {
          title: "CLI export drops empty tags (remote)",
          body: "Body",
          state: "open",
          labels: ["cli"],
        },
        remote_digest: "digest-129",
        changed_fields: ["title"],
        locked_skipped: [],
        applicable_fields: ["title"],
        conflicting_fields: ["title"],
        conflicts: {},
      },
      last_dismissed_digest: null,
      created_at: 1700000000,
      updated_at: 1700000100,
    },
  ];
}

function sampleOutbox(): OutboxEntry[] {
  return [
    {
      id: "ob-conflict",
      revision: 3,
      sync_id: "sync-129",
      task_id: "task-129",
      op: "update_issue",
      repo_slug: "acme/waylode",
      issue_number: 129,
      state: "conflict",
      confirmed: true,
      outbound_opt_in: true,
      idempotency_key: "idem-129",
      payload_digest: "abcdef1234567890",
      payload: {
        op: "update_issue",
        task_id: "task-129",
        repo_slug: "acme/waylode",
        issue_number: 129,
        fields: ["title"],
        title: "CLI export drops empty tags",
        body: "Local edit",
        state: "open",
        labels: ["cli"],
      },
      attempts: 1,
      max_attempts: 5,
      next_attempt_at: 1700000000,
      last_preflight_at: 1700000050,
      delivered_at: null,
      last_error: "3-way conflict",
      conflict: {
        detected_at: 1700000050,
        fields: ["title"],
        details: {},
        remote: { title: "Remote title", body: "", state: "open", labels: ["cli"] },
      },
      created_at: 1700000000,
      updated_at: 1700000050,
    },
    {
      id: "ob-unknown",
      revision: 2,
      sync_id: null,
      task_id: "task-155",
      op: "create_issue",
      repo_slug: "acme/waylode",
      issue_number: null,
      state: "outcome_unknown",
      confirmed: true,
      outbound_opt_in: true,
      idempotency_key: "idem-155",
      payload_digest: "9988776655443322",
      payload: {
        op: "create_issue",
        task_id: "task-155",
        repo_slug: "acme/waylode",
        issue_number: null,
        fields: ["title", "body"],
        title: "Follow-up imported from Linear",
        body: "Imported details",
        state: "open",
        labels: ["linear"],
      },
      attempts: 1,
      max_attempts: 5,
      next_attempt_at: 1700000000,
      last_preflight_at: null,
      delivered_at: null,
      last_error: "Process restarted during delivery",
      conflict: null,
      created_at: 1700000000,
      updated_at: 1700000040,
    },
  ];
}

beforeEach(() => {
  githubSyncStore.reset();
});

describe("GitHubSyncHub", () => {
  it("compiles with zero warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "GitHubSyncHub.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing when closed", () => {
    const { body } = render(GitHubSyncHub, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="github-sync-hub"');
  });

  it("renders inbound proposals with locked-field badges, conflict resolution link, and footer policy", () => {
    githubSyncStore.seedForPreview(sampleLinks(), sampleOutbox(), "acme/waylode");
    githubSyncStore.setTab("inbound");

    const { body } = render(GitHubSyncHub, {
      props: { isOpen: true, repoPath: "/repos/waylode", repoSlug: "acme/waylode" },
    });

    expect(body).toContain("GitHub Sync Hub");
    expect(body).toContain("acme/waylode");
    expect(body).toContain("Poll now");
    expect(body).toContain("Inbound proposals (2)");
    expect(body).toContain("Outbound queue (2)");
    expect(body).toContain("Accept selected");
    expect(body).toContain("#142");
    expect(body).toContain("Body locked");
    expect(body).toContain("#129");
    expect(body).toContain("Outbox conflict");
    expect(body).toContain("Resolve");
    expect(body).toContain(
      "Foreground polling pauses when window is hidden. Outbound writes always require confirmation.",
    );
  });

  it("renders outbound queue grouped by state with conflict and outcome_unknown recovery actions", () => {
    githubSyncStore.seedForPreview(sampleLinks(), sampleOutbox(), "acme/waylode");
    githubSyncStore.setTab("outbound");

    const { body } = render(GitHubSyncHub, {
      props: { isOpen: true, repoPath: "/repos/waylode", repoSlug: "acme/waylode" },
    });

    expect(body).toContain('data-testid="sync-outbox-group-conflict"');
    expect(body).toContain('data-testid="sync-outbox-group-outcome_unknown"');
    expect(body).toContain("Waylode will not silently overwrite remote changes");
    expect(body).toContain("Poll remote");
    expect(body).toContain("Reconcile &amp; deliver");
    expect(body).toContain("Cancel");
  });

  it("is mounted and reachable from both TaskBoard and GitHubPanel", () => {
    expect(taskBoardSource).toContain('data-testid="task-github-sync-btn"');
    expect(taskBoardSource).toContain("<GitHubSyncHub");
    expect(githubPanelSource).toContain('data-testid="github-panel-sync-btn"');
    expect(githubPanelSource).toContain("<GitHubSyncHub");
  });
});
