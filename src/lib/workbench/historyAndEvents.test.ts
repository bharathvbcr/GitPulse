import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  boardEvent,
  getTaskHistory,
  listBoardEvents,
  seriesPage,
  type Task,
} from "./client";

function sampleTask(revision: number): Task {
  return {
    id: "task-112",
    revision,
    updated_at: 1_700_000_000_000 + revision * 60_000,
    archived: false,
    completed_at: null,
    title: `Title rev ${revision}`,
    description: `Description rev ${revision}`,
    kind: "feature",
    status: revision >= 3 ? "in_progress" : "backlog",
    priority: 2,
    severity: null,
    owner: null,
    due_at: null,
    labels: ["ui"],
    acceptance_criteria: ["criterion 1"],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 100,
    locked_fields: [],
    logs: "",
    checklist: [],
    links: [],
    parent_item_id: null,
    children: { total: 0, done: 0 },
  };
}

describe("seriesPage & boardEvent decoders", () => {
  it("validates a well-formed series page", () => {
    const parsed = seriesPage(
      {
        ok: true,
        items: [
          {
            sequence: 5,
            kind: "items.put",
            entity_id: "task-112",
            revision: 4,
            at: 1_700_000_000_000,
            payload: { item: { title: "Hello" } },
          },
        ],
        total: 10,
        total_exact: true,
        shown: 1,
        next_cursor: 5,
        has_more: true,
      },
      boardEvent,
    );
    expect(parsed.items).toHaveLength(1);
    expect(parsed.items[0].sequence).toBe(5);
    expect(parsed.next_cursor).toBe(5);
    expect(parsed.has_more).toBe(true);
  });

  it("rejects malformed series pages", () => {
    expect(() =>
      seriesPage(
        {
          ok: true,
          items: [],
          total: 5,
          total_exact: true,
          shown: 0,
          next_cursor: 0,
          has_more: true,
        },
        boardEvent,
      ),
    ).toThrow();
    expect(() => boardEvent({ sequence: 0, kind: "items.put", entity_id: "x", revision: 1, at: 1 })).toThrow();
  });
});

describe("getTaskHistory & listBoardEvents", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("requests items.history newest-first with bounded limit and before_revision", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [sampleTask(3), sampleTask(2)],
        total: 3,
        total_exact: true,
        shown: 2,
        next_cursor: 2,
        has_more: true,
      }),
    );

    const page = await getTaskHistory("task-112", { limit: 999, beforeRevision: 4 });
    expect(page.items.map((t) => t.revision)).toEqual([3, 2]);
    expect(page.next_cursor).toBe(2);
    expect(page.has_more).toBe(true);

    const [, payload] = invokeMock.mock.calls[0];
    expect(payload.method).toBe("items.history");
    expect(JSON.parse(payload.input)).toEqual({
      id: "task-112",
      limit: 200,
      newest_first: true,
      before_revision: 4,
    });
  });

  it("requests events.list with after cursor and parses latest_sequence", async () => {
    invokeMock.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        items: [
          {
            sequence: 11,
            kind: "items.put",
            entity_id: "task-112",
            revision: 4,
            at: 1_700_000_000_000,
            payload: { item: { title: "Task revision history" } },
          },
        ],
        total: 1,
        total_exact: true,
        shown: 1,
        next_cursor: 11,
        has_more: false,
        latest_sequence: 11,
      }),
    );

    const page = await listBoardEvents({ limit: 25, after: 10 });
    expect(page.items).toHaveLength(1);
    expect(page.latest_sequence).toBe(11);

    const [, payload] = invokeMock.mock.calls[0];
    expect(payload.method).toBe("events.list");
    expect(JSON.parse(payload.input)).toEqual({ limit: 25, after: 10 });
  });
});
