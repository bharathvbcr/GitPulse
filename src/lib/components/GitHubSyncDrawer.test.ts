import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import GitHubSyncDrawer from "./GitHubSyncDrawer.svelte";
import TaskGitHubSync from "./TaskGitHubSync.svelte";
import { createGitHubSyncStore } from "../workbench/githubSyncStore";
import type { IssueSyncLink, OutboxEntry } from "../workbench/githubSync";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const drawerSource = readFileSync(new URL("./GitHubSyncDrawer.svelte", import.meta.url), "utf8");
const taskSyncSource = readFileSync(new URL("./TaskGitHubSync.svelte", import.meta.url), "utf8");

function makeLink(overrides: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 2,
    task_id: "task-1",
    repo_slug: "acme/widgets",
    issue_number: 42,
    issue_url: "https://github.com/acme/widgets/issues/42",
    outbound_opt_in: false,
    last_seen: { title: "Old", body: "Old body", state: "open", labels: ["bug"] },
    pending_proposal: {
      observed_at: 1700000100,
      remote: { title: "New Remote Title", body: "Updated body", state: "open", labels: ["bug"] },
      remote_digest: "deadbeef",
      changed_fields: ["title", "body"],
      locked_skipped: ["title"],
      applicable_fields: ["body"],
      conflicting_fields: [],
      conflicts: {},
    },
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000100,
    ...overrides,
  };
}

function makeOutbox(overrides: Partial<OutboxEntry> = {}): OutboxEntry {
  return {
    id: "ob-1",
    revision: 1,
    sync_id: null,
    task_id: "task-1",
    op: "create_issue",
    repo_slug: "acme/widgets",
    issue_number: null,
    state: "outcome_unknown",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "task-task-1-r1-create",
    payload_digest: "abcdef1234567890",
    payload: {
      op: "create_issue",
      task_id: "task-1",
      repo_slug: "acme/widgets",
      issue_number: null,
      fields: ["title", "body", "state", "labels"],
      title: "Fix race",
      body: "Repro steps",
      state: "open",
      labels: [],
    },
    attempts: 1,
    max_attempts: 5,
    next_attempt_at: 1700000000,
    last_preflight_at: null,
    delivered_at: null,
    last_error: "Interrupted across restart",
    conflict: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

describe("GitHubSyncDrawer and TaskGitHubSync", () => {
  it("compile cleanly with zero Svelte warnings", () => {
    const d = compile(drawerSource, { generate: "client", filename: "GitHubSyncDrawer.svelte" });
    expect(d.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    const t = compile(taskSyncSource, { generate: "client", filename: "TaskGitHubSync.svelte" });
    expect(t.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders inbound proposals, startup-swept outcome_unknown entries, and resolution controls", async () => {
    const link1 = makeLink();
    const link2 = makeLink({ id: "sync-2", task_id: "task-2", issue_number: 43, outbound_opt_in: true });
    const swept = makeOutbox({ id: "ob-swept", state: "outcome_unknown" });
    const conflict = makeOutbox({
      id: "ob-conflict",
      state: "conflict",
      op: "update_issue",
      issue_number: 43,
      conflict: {
        detected_at: 1700000200,
        fields: ["body"],
        details: {},
        remote: { title: "Remote", body: "Remote body", state: "open", labels: [] },
      },
    });

    const store = createGitHubSyncStore({
      listLinks: vi.fn(async (filter?: { only_pending?: boolean }) => ({
        items: filter?.only_pending ? [link1, link2] : [link1, link2],
        total: 2,
        has_more: false,
        next_cursor: null,
      })),
      listOutbox: vi.fn(async () => ({
        items: [swept, conflict],
        total: 2,
        has_more: false,
        next_cursor: null,
      })),
      isTauriEnv: () => false,
      isOnScreen: () => true,
    });
    await store.refresh();

    const { body } = render(GitHubSyncDrawer, {
      props: {
        store,
        resolveRepoPath: () => "/repos/widgets",
        taskTitle: (id: string) => (id === "task-1" ? "Fix watcher" : "Update docs"),
      },
    });

    expect(body).toContain("GitHub Sync &amp; Outbox");
    expect(body).toContain("interrupted outbound write needs reconciliation after restart");
    expect(body).toContain("Accept all");
    expect(body).toContain("Dismiss all");
    expect(body).toContain("acme/widgets#42");
    expect(body).toContain("Reconcile &amp; deliver");
    expect(body).toContain("Preview &amp; retry");
    expect(body).toContain("Allow outbound GitHub updates");
    expect(body).toContain("Preview update");
  });

  it("renders TaskGitHubSync for a linked task and hides it when unlinked", async () => {
    const link = makeLink({ outbound_opt_in: true });
    const store = createGitHubSyncStore({
      listLinks: vi.fn(async () => ({ items: [link], total: 1, has_more: false, next_cursor: null })),
      listOutbox: vi.fn(async () => ({ items: [], total: 0, has_more: false, next_cursor: null })),
      isTauriEnv: () => false,
      isOnScreen: () => true,
    });
    await store.refresh();

    const linked = render(TaskGitHubSync, {
      props: { taskId: "task-1", repoPath: "/repos/widgets", store },
    });
    expect(linked.body).toContain("acme/widgets#42");
    expect(linked.body).toContain("Allow outbound GitHub updates");
    expect(linked.body).toContain("Preview outbound update");

    const unlinked = render(TaskGitHubSync, {
      props: { taskId: "task-other", repoPath: "/repos/widgets", store },
    });
    expect(unlinked.body).not.toContain("task-github-sync");
  });
});
