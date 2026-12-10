import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  enqueueTaskStatusSync,
  listTaskSources,
  saveTaskSourceConfig,
  syncTaskSource,
} from "./client";

describe("taskSource/client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("invokes all 4 task_source IPC commands with exact payload shapes", async () => {
    invokeMock.mockResolvedValueOnce({ sources: [], total_pending_outbox: 0 });
    await listTaskSources();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_list");

    const saveInput = {
      kind: "jira" as const,
      enabled: true,
      consent_accepted: true,
      base_url: "https://team.atlassian.net",
      project_key: "ENG",
      email: "dev@example.com",
      token: "secret-token",
    };
    invokeMock.mockResolvedValueOnce({ sources: [], total_pending_outbox: 0 });
    await saveTaskSourceConfig(saveInput);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_save_config", {
      input: saveInput,
    });

    const syncInput = {
      kind: "trello" as const,
      repo_path: "/repo",
      repository_id: "repo-1",
      limit: 50,
    };
    invokeMock.mockResolvedValueOnce({
      source_kind: "trello",
      account_id: "trello-1",
      fetched: 2,
      created: 1,
      updated: 1,
      failed: 0,
      synced_at: 1700000000,
    });
    await syncTaskSource(syncInput);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_sync", {
      input: syncInput,
    });

    const enqueueInput = {
      task_id: "ext-abc",
      source_kind: "linear" as const,
      external_id: "ENG-42",
      repo_slug: "ENG",
      target_state: "done",
      confirmed: true,
    };
    invokeMock.mockResolvedValueOnce({
      outbox_id: "outbox-1",
      state: "pending",
      source_kind: "linear",
      external_id: "ENG-42",
    });
    await enqueueTaskStatusSync(enqueueInput);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_task_source_enqueue_status_sync", {
      input: enqueueInput,
    });
  });
});
