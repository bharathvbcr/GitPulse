import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { Task } from "../workbench/client";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const { default: TaskGitHubSyncPanel } = await import("./TaskGitHubSyncPanel.svelte");
const { enqueueOutboxWrite, previewOutboxWrite } = await import("../workbench/githubSync");

const SAMPLE_TASK: Task = {
  id: "task-1",
  revision: 3,
  title: "Wire GitHub issue sync",
  description: "Link and sync task updates safely.",
  kind: "feature",
  status: "in_progress",
  priority: 1,
  severity: "medium",
  owner: null,
  due_at: null,
  labels: ["sync"],
  acceptance_criteria: [],
  repository_ids: ["repo-1"],
  primary_repository_id: "repo-1",
  home_workspace_id: null,
  position: 1,
  archived: false,
  completed_at: null,
  checklist: [],
  links: [],
  locked_fields: [],
  logs: "",
  updated_at: 1_700_000_100,
};

const ALL_12_GITHUB_SYNC_METHODS = [
  "linkGitHubIssue",
  "getGitHubIssueSync",
  "listGitHubIssueSync",
  "pollGitHubIssue",
  "acceptGitHubProposal",
  "dismissGitHubProposal",
  "previewOutboxWrite",
  "enqueueOutboxWrite",
  "getOutboxEntry",
  "listOutboxEntries",
  "deliverOutboxEntry",
  "cancelOutboxEntry",
] as const;

describe("TaskGitHubSyncPanel", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders GitHub issue sync and outbound outbox controls", () => {
    const body = render(TaskGitHubSyncPanel, {
      props: {
        task: SAMPLE_TASK,
        repositoryPath: "/tmp/demo-repo",
      },
    }).body;
    expect(body).toContain('data-testid="task-github-sync-panel"');
    expect(body).toContain("GitHub issue sync");
    expect(body).toContain('data-testid="github-sync-link-btn"');
    expect(body).toContain('data-testid="github-outbox-preview-btn"');
  });

  it("wires all 12 githubSync methods in TaskGitHubSyncPanel, mounts inside TaskEditor, and exposes pending sync indicators in IssueTaskActions", () => {
    const panelSrc = readFileSync(new URL("./TaskGitHubSyncPanel.svelte", import.meta.url), "utf8");
    for (const method of ALL_12_GITHUB_SYNC_METHODS) {
      expect(panelSrc, `missing ${method}`).toContain(method);
    }
    expect(panelSrc).toContain("preview.payload_digest");
    expect(panelSrc).toContain("outboundOptIn");
    expect(panelSrc).toContain("confirmedPreview");

    const editorSrc = readFileSync(new URL("./TaskEditor.svelte", import.meta.url), "utf8");
    expect(editorSrc).toContain("<TaskGitHubSyncPanel");

    const issueActionsSrc = readFileSync(
      new URL("./IssueTaskActions.svelte", import.meta.url),
      "utf8",
    );
    expect(issueActionsSrc).toContain("listGitHubIssueSync");
    expect(issueActionsSrc).toContain('data-testid="issue-pending-sync-badge"');
  });

  it("enforces preview-before-enqueue and explicit opt-in/confirmation guardrails", async () => {
    await expect(
      enqueueOutboxWrite({
        task_id: SAMPLE_TASK.id,
        op: "update_issue",
        repo_slug: "owner/repo",
        outbound_opt_in: false,
        confirmed: true,
        confirm_payload_digest: "sha256:abc",
        idempotency_key: "k1",
      }),
    ).rejects.toThrow("explicit opt-in");

    await expect(
      enqueueOutboxWrite({
        task_id: SAMPLE_TASK.id,
        op: "update_issue",
        repo_slug: "owner/repo",
        outbound_opt_in: true,
        confirmed: false,
        confirm_payload_digest: "sha256:abc",
        idempotency_key: "k2",
      }),
    ).rejects.toThrow("explicit confirmation");

    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        preview: {
          sync_id: "sync-1",
          op: "update_issue",
          repo_slug: "owner/repo",
          issue_number: 42,
          outbound_opt_in: true,
          can_enqueue: true,
          payload: {
            op: "update_issue",
            task_id: SAMPLE_TASK.id,
            repo_slug: "owner/repo",
            issue_number: 42,
            fields: ["title"],
            title: SAMPLE_TASK.title,
            body: SAMPLE_TASK.description,
            state: "open",
            labels: ["sync"],
          },
          payload_digest: "sha256:deadbeef",
          conflicts: {},
        },
      }),
    );

    const preview = await previewOutboxWrite({
      task_id: SAMPLE_TASK.id,
      op: "update_issue",
      repo_slug: "owner/repo",
      fields: ["title"],
    });
    expect(preview.payload_digest).toBe("sha256:deadbeef");
  });
});
