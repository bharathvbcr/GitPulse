import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

import {
  boardEvent,
  getTaskHistory,
  listBoardEvents,
  seriesPage,
  taskRevision,
} from "./client";

function sampleTaskBody(overrides: Record<string, unknown> = {}) {
  return {
    id: "task-1",
    revision: 2,
    updated_at: 1_700_000_000,
    title: "Add provenance drawer",
    kind: "task",
    status: "in_progress",
    priority: 1,
    severity: null,
    owner: "bharath",
    due_at: null,
    labels: ["audit"],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 10,
    archived: false,
    completed_at: null,
    description: "Expose provenance stores",
    acceptance_criteria: ["All four tabs work"],
    checklist: [],
    links: [],
    ...overrides,
  };
}

describe("workbench provenance client wrappers", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("getTaskHistory calls items.history with newest_first and before_revision cursor", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          sampleTaskBody({ revision: 3, title: "Updated title" }),
          sampleTaskBody({ revision: 2, title: "Initial title", deleted: true }),
        ],
        total: 4,
        total_exact: true,
        shown: 2,
        next_cursor: 2,
        has_more: true,
      }),
    );

    const page = await getTaskHistory("task-1", {
      limit: 2,
      newestFirst: true,
      beforeRevision: 4,
    });

    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_workbench_request",
      {
        method: "items.history",
        input: JSON.stringify({
          id: "task-1",
          limit: 2,
          newest_first: true,
          before_revision: 4,
        }),
      },
      undefined,
    );
    expect(page.items).toHaveLength(2);
    expect(page.items[0].revision).toBe(3);
    expect(page.items[1].deleted).toBe(true);
    expect(page.has_more).toBe(true);
    expect(page.next_cursor).toBe(2);
  });

  it("getTaskHistory supports ascending pagination with afterRevision", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [sampleTaskBody({ revision: 2 })],
        total: 1,
        total_exact: true,
        shown: 1,
        next_cursor: 2,
        has_more: false,
      }),
    );

    const page = await getTaskHistory("task-1", {
      newestFirst: false,
      afterRevision: 1,
    });

    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_workbench_request",
      {
        method: "items.history",
        input: JSON.stringify({
          id: "task-1",
          limit: 30,
          newest_first: false,
          after_revision: 1,
        }),
      },
      undefined,
    );
    expect(page.has_more).toBe(false);
    expect(page.items[0].id).toBe("task-1");
  });

  it("getTaskHistory rejects rows belonging to a different task id", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [sampleTaskBody({ id: "task-other" })],
        total: 1,
        total_exact: true,
        shown: 1,
        next_cursor: 2,
        has_more: false,
      }),
    );

    await expect(getTaskHistory("task-1")).rejects.toThrow();
  });

  it("listBoardEvents calls events.list with integer sequence cursor and decodes latest_sequence", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            sequence: 11,
            kind: "items.put",
            entity_id: "task-1",
            revision: 2,
            at: 1_700_000_100,
            payload: { item: { id: "task-1" } },
          },
          {
            sequence: 12,
            kind: "runs.finish",
            entity_id: "run-9",
            revision: 1,
            at: 1_700_000_200,
            payload: { state: "exited" },
          },
        ],
        total: 5,
        total_exact: true,
        shown: 2,
        next_cursor: 12,
        has_more: true,
        latest_sequence: 15,
      }),
    );

    const page = await listBoardEvents({ limit: 2, after: 10 });

    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_workbench_request",
      {
        method: "events.list",
        input: JSON.stringify({ limit: 2, after: 10 }),
      },
      undefined,
    );
    expect(page.items).toHaveLength(2);
    expect(page.items[0].kind).toBe("items.put");
    expect(page.items[1].sequence).toBe(12);
    expect(page.has_more).toBe(true);
    expect(page.next_cursor).toBe(12);
    expect(page.latest_sequence).toBe(15);
  });

  it("seriesPage and decoders reject malformed payloads", () => {
    expect(() =>
      seriesPage(
        { ok: true, items: [], total: 1, shown: 0, has_more: true, next_cursor: 0 },
        boardEvent,
      ),
    ).toThrow();
    expect(() =>
      boardEvent({ sequence: 0, kind: "items.put", entity_id: "task-1", revision: 1, at: 1, payload: {} }),
    ).toThrow();
    expect(taskRevision(sampleTaskBody({ deleted: false })).deleted).toBe(false);
  });
});
