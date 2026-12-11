import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import { getTaskHistory, listBoardEvents } from "./client";

describe("workbench client audit wrappers", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("wraps items.history in getTaskHistory with strict decoding", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            id: "task-42",
            revision: 2,
            updated_at: 1_700_000_200,
            title: "Auth retry",
            kind: "feature",
            status: "review",
            priority: 1,
            severity: null,
            owner: "alice",
            due_at: null,
            labels: ["auth"],
            repository_ids: ["repo-1"],
            primary_repository_id: "repo-1",
            home_workspace_id: null,
            position: 1,
            archived: false,
            completed_at: null,
            description: "Retry expired tokens",
            acceptance_criteria: ["Passes CI"],
            checklist: [],
            links: [],
          },
        ],
        total: 2,
        total_exact: true,
        shown: 1,
        next_cursor: 2,
        has_more: true,
      }),
    );

    const page = await getTaskHistory("task-42", { limit: 10, newest_first: true });
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_workbench_request",
      {
        method: "items.history",
        input: JSON.stringify({ id: "task-42", limit: 10, newest_first: true }),
      },
      undefined,
    );
    expect(page.items).toHaveLength(1);
    expect(page.items[0].id).toBe("task-42");
    expect(page.items[0].revision).toBe(2);
    expect(page.has_more).toBe(true);
    expect(page.next_cursor).toBe(2);
  });

  it("wraps events.list in listBoardEvents with latest_sequence", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            sequence: 9,
            kind: "item.updated",
            entity_id: "task-42",
            revision: 2,
            at: 1_700_000_250,
            payload: { status: "review" },
          },
        ],
        total: 1,
        total_exact: true,
        shown: 1,
        next_cursor: 9,
        has_more: false,
        latest_sequence: 9,
      }),
    );

    const page = await listBoardEvents({ limit: 50, after: 5 });
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_workbench_request",
      {
        method: "events.list",
        input: JSON.stringify({ limit: 50, after: 5 }),
      },
      undefined,
    );
    expect(page.items).toHaveLength(1);
    expect(page.items[0].sequence).toBe(9);
    expect(page.items[0].kind).toBe("item.updated");
    expect(page.latest_sequence).toBe(9);
  });
});
