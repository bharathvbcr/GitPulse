import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TaskGitHubSync from "./TaskGitHubSync.svelte";
import type { Task } from "../workbench/client";

const here = dirname(fileURLToPath(import.meta.url));
const syncSource = readFileSync(join(here, "TaskGitHubSync.svelte"), "utf8");
const editorSource = readFileSync(join(here, "TaskEditor.svelte"), "utf8");
const boardSource = readFileSync(join(here, "TaskBoard.svelte"), "utf8");

const sampleTask: Task = {
  id: "task-142",
  revision: 4,
  updated_at: 1700000000,
  title: "Fix OAuth token refresh on restart",
  description: "Ensure keychain read completes before scheduler init.",
  kind: "bug",
  status: "in_progress",
  priority: 1,
  severity: "high",
  owner: null,
  due_at: null,
  labels: ["auth", "bug", "issue-142"],
  acceptance_criteria: [],
  repository_ids: ["repo-1"],
  primary_repository_id: "repo-1",
  home_workspace_id: null,
  position: 1,
  locked_fields: ["description"],
  logs: "",
  checklist: [],
  links: [],
  parent_item_id: null,
  archived: false,
  completed_at: null,
};

describe("TaskGitHubSync component & guardrails", () => {
  it("renders cleanly during SSR without throwing when unlinked", () => {
    const { body } = render(TaskGitHubSync, {
      props: {
        task: sampleTask,
        repoPath: "/repos/waylode",
        onTaskUpdated: () => {},
      },
    });
    expect(typeof body).toBe("string");
  });

  it("wires link metadata, outbound opt-in toggle, Poll now, and inbound proposal controls", () => {
    expect(syncSource).toContain("getGitHubIssueSync({ task_id: taskId })");
    expect(syncSource).toContain("listAllOutboxEntries({ task_id: taskId })");
    expect(syncSource).toContain("linkGitHubIssue({");
    expect(syncSource).toContain("outbound_opt_in: nextValue");
    expect(syncSource).toContain("pollGitHubIssue({");
    expect(syncSource).toContain("proposal.changed_fields");
    expect(syncSource).toContain("proposal.locked_skipped");
    expect(syncSource).toContain("proposal.applicable_fields");
    expect(syncSource).toContain("proposal.conflicting_fields");
    expect(syncSource).toContain("locked locally");
  });

  it("passes expected_revision and expected_task_revision when accepting proposals, and expected_revision when dismissing", () => {
    expect(syncSource).toContain("acceptGitHubProposal({");
    expect(syncSource).toContain("expected_revision: link.revision");
    expect(syncSource).toContain("expected_task_revision: task.revision");
    expect(syncSource).toContain("fields: selectedFields");
    expect(syncSource).toContain("dismissGitHubProposal({");
  });

  it("enforces opt-in, preview, explicit digest confirmation, enqueue, and deliver for outbound writes", () => {
    expect(syncSource).toContain("previewOutboxWrite({");
    expect(syncSource).toContain("preview.payload_digest");
    expect(syncSource).toContain("preview?.conflicts");
    expect(syncSource).toContain("pushConfirmed");
    expect(syncSource).toContain("enqueueOutboxWrite({");
    expect(syncSource).toContain("outbound_opt_in: true");
    expect(syncSource).toContain("confirmed: true");
    expect(syncSource).toContain("confirm_payload_digest: preview.payload_digest");
    expect(syncSource).toContain("idempotency_key: idempotencyKey");
    expect(syncSource).toContain("deliverOutboxEntry({");
  });

  it("surfaces recovery controls for outcome_unknown and conflict outbox entries", () => {
    expect(syncSource).toContain('entry.state === "outcome_unknown"');
    expect(syncSource).toContain('entry.state === "conflict"');
    expect(syncSource).toContain("Retry delivery");
    expect(syncSource).toContain("Cancel entry");
    expect(syncSource).toContain("cancelOutboxEntry({");
    expect(syncSource).toContain("entry.conflict.fields");
  });

  it("never bypasses host-only workbench guards", () => {
    for (const hostOnly of [
      "github_sync.observe",
      "outbox.claim",
      "outbox.sweep_restart",
      "outbox.mark_unknown",
      "outbox.preflight",
      "outbox.complete",
      "outbox.fail",
    ]) {
      expect(syncSource).not.toContain(hostOnly);
      expect(boardSource).not.toContain(hostOnly);
      expect(editorSource).not.toContain(hostOnly);
    }
  });
});

describe("TaskEditor and TaskBoard GitHub sync wiring", () => {
  it("mounts TaskGitHubSync in TaskEditor for saved tasks without marking the form dirty", () => {
    expect(editorSource).toContain('import TaskGitHubSync from "./TaskGitHubSync.svelte"');
    expect(editorSource).toContain("<TaskGitHubSync");
    expect(editorSource).toContain("onTaskUpdated={applied}");
    expect(editorSource).toContain("onAcceptingChange={(busy) => { syncAccepting = busy; }}");
    expect(syncSource).toContain("data-ephemeral");
  });

  it("renders a single concise sync chip in both boardCard and listRow and exposes Sync issues in TaskBoard toolbar", () => {
    expect(boardSource).toContain("listAllGitHubIssueSync");
    expect(boardSource).toContain("listAllOutboxEntries");
    expect(boardSource).toContain("syncChipForCard(syncLinks.get(card.id), outboxByTask.get(card.id), { outboxUnavailable })");
    expect(boardSource.match(/data-testid="card-github-sync"/g)?.length).toBe(2);
    expect(boardSource).toContain('data-testid="task-sync-issues-btn"');
    expect(boardSource).toContain("pollLinkedIssuesBatch(");
    expect(boardSource).toContain("pollGitHubIssue({ id: link.id, repo_path: repoPath })");
  });
});
