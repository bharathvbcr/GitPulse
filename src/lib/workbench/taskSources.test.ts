import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import {
  configureTaskSource,
  getTaskSourcesStatus,
  syncTaskSource,
} from "./taskSources";

describe("taskSources IPC client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("queries status via cmd_task_sources_status", async () => {
    invokeMock.mockResolvedValueOnce([]);
    const result = await getTaskSourcesStatus();
    expect(result).toEqual([]);
    expect(invokeMock).toHaveBeenCalledWith("cmd_task_sources_status");
  });

  it("configures a local BYOK source via cmd_task_sources_configure", async () => {
    const input = {
      kind: "jira" as const,
      enabled: true,
      consent: true,
      account_id: "jira-local",
      base_url: "https://acme.atlassian.net",
      project_or_board: "GP",
      email: "dev@acme.com",
      token: null,
    };
    invokeMock.mockResolvedValueOnce({
      kind: "jira",
      label: "Jira",
      state: "ready",
      reason: "Configured",
      enabled: true,
      configured: true,
      account_id: "jira-local",
      base_url: "https://acme.atlassian.net",
      project_or_board: "GP",
      email: "dev@acme.com",
    });
    const status = await configureTaskSource(input);
    expect(status.configured).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_task_sources_configure", { input });
  });

  it("syncs tasks via cmd_task_sources_sync", async () => {
    invokeMock.mockResolvedValueOnce({
      source_kind: "github",
      account_id: "gh-local",
      fetched: 0,
      imported: 0,
      skipped_existing: 0,
      tasks: [],
    });
    const report = await syncTaskSource("github", "/tmp/repo", { limit: 25 });
    expect(report.source_kind).toBe("github");
    expect(invokeMock).toHaveBeenCalledWith("cmd_task_sources_sync", {
      sourceKind: "github",
      repoPath: "/tmp/repo",
      filter: {
        state: null,
        labels: [],
        assignee: null,
        limit: 25,
        since_cursor: null,
      },
    });
  });
});
