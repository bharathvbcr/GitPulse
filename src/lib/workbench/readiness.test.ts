import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { WorkbenchError } from "./client";
import {
  checkTasksReadiness,
  getTaskReadiness,
  readinessFailureMessage,
  sameReadiness,
  type ReadinessCheck,
  type TaskReadiness,
} from "./readiness";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);

const answer = (value: unknown) => native.mockResolvedValue(JSON.stringify(value));

beforeEach(() => native.mockReset());

describe("readiness", () => {
  it("queries single-task readiness via items.readiness and rejects malformed replies", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: {
          id: "t-single",
          ready: false,
          ready_with_subtasks: false,
          readiness_reason: "blocked_by_tasks",
          blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }],
          blocking: [],
          open_subtasks: [],
          open_subtask_count: 0,
          total_subtask_count: 0,
        },
      }),
    );

    const single = await getTaskReadiness("t-single");
    expect(native).toHaveBeenCalledWith("cmd_workbench_request", {
      method: "items.readiness",
      input: JSON.stringify({ id: "t-single" }),
    });
    expect(single.ready).toBe(false);
    expect(single.blocked_by).toEqual([{ id: "t-0", title: "Root blocker", status: "ready" }]);

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: null }));
    await expect(getTaskReadiness("t-single")).rejects.toThrow(WorkbenchError);
  });

  it("chunks batches above 100 and fails closed on missing or truncated entries", async () => {
    const ids = Array.from({ length: 105 }, (_, i) => `t-${i}`);
    native
      .mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          items: ids.slice(0, 99).map((id) => ({
            id,
            ready: true,
            ready_with_subtasks: true,
            readiness_reason: "ready",
            blocked_by: [],
            blocking: [],
            open_subtasks: [],
            open_subtask_count: 0,
            total_subtask_count: 0,
          })),
          truncated: true,
        }),
      )
      .mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          items: ids.slice(100).map((id) => ({
            id,
            ready: false,
            ready_with_subtasks: false,
            readiness_reason: "blocked_by_tasks",
            blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }],
            blocking: [],
            open_subtasks: [],
            open_subtask_count: 0,
            total_subtask_count: 0,
          })),
          truncated: false,
        }),
      );

    const map = await checkTasksReadiness(ids);
    expect(native).toHaveBeenCalledTimes(2);
    expect(map.get("t-0")).toMatchObject({ ok: true, readiness: { ready: true } });
    expect(map.get("t-99")).toEqual({ ok: false, error: "readiness batch response was truncated" });
    expect(map.get("t-104")).toMatchObject({
      ok: true,
      readiness: { ready: false, blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }] },
    });
  });
});

function makeReadiness(overrides: Partial<TaskReadiness> = {}): TaskReadiness {
  return {
    id: "task-1",
    ready: true,
    ready_with_subtasks: true,
    readiness_reason: "ready",
    blocked_by: [],
    blocking: [],
    open_subtasks: [],
    open_subtask_count: 0,
    total_subtask_count: 0,
    ...overrides,
  };
}

describe("checkTasksReadiness", () => {
  it("returns an empty map without calling the host for empty ids", async () => {
    const out = await checkTasksReadiness([]);
    expect(out.size).toBe(0);
    expect(native).not.toHaveBeenCalled();
  });

  it("marks returned items as ok: true and missing items as ok: false", async () => {
    answer({
      ok: true,
      items: [makeReadiness({ id: "task-1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "task-0", title: "Blocker", status: "ready" }] })],
      truncated: false,
    });
    const out = await checkTasksReadiness(["task-1", "task-2"]);
    expect(out.get("task-1")?.ok).toBe(true);
    expect(out.get("task-2")).toEqual({ ok: false, error: "task readiness was not returned by the store" });
  });

  it("marks truncated items with a truncated error message", async () => {
    answer({
      ok: true,
      items: [makeReadiness({ id: "task-1" })],
      truncated: true,
    });
    const out = await checkTasksReadiness(["task-1", "task-2"]);
    expect(out.get("task-1")?.ok).toBe(true);
    expect(out.get("task-2")).toEqual({ ok: false, error: "readiness batch response was truncated" });
  });
});

describe("sameReadiness", () => {
  it("returns true for identical maps and empty maps", () => {
    expect(sameReadiness(new Map(), new Map())).toBe(true);
    const a = new Map<string, ReadinessCheck>([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "task-0", title: "Dep", status: "ready" }] }) }],
      ["task-2", { ok: false, error: "readiness batch response was truncated" }],
    ]);
    const b = new Map<string, ReadinessCheck>([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "task-0", title: "Dep", status: "ready" }] }) }],
      ["task-2", { ok: false, error: "readiness batch response was truncated" }],
    ]);
    expect(sameReadiness(a, b)).toBe(true);
  });

  it("returns false when size, ok flag, error, scalar fields, or linked refs differ", () => {
    const base = new Map<string, ReadinessCheck>([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "task-0", title: "Dep", status: "ready" }] }) }],
    ]);
    expect(sameReadiness(base, new Map())).toBe(false);
    expect(sameReadiness(base, new Map([["task-1", { ok: false, error: "truncated" }]]))).toBe(false);
    expect(sameReadiness(
      new Map([["task-1", { ok: false, error: "a" }]]),
      new Map([["task-1", { ok: false, error: "b" }]]),
    )).toBe(false);
    expect(sameReadiness(base, new Map([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1", ready: true, readiness_reason: "ready", blocked_by: [] }) }],
    ]))).toBe(false);
    expect(sameReadiness(base, new Map([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "task-0", title: "Renamed", status: "ready" }] }) }],
    ]))).toBe(false);
  });
});

describe("readinessFailureMessage", () => {
  it("returns null when all entries are ok: true or map is empty", () => {
    expect(readinessFailureMessage(new Map())).toBeNull();
    expect(readinessFailureMessage(new Map([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1" }) }],
    ]))).toBeNull();
  });

  it("returns the error directly when all entries fail", () => {
    const read = new Map<string, ReadinessCheck>([
      ["task-1", { ok: false, error: "readiness batch response was truncated" }],
      ["task-2", { ok: false, error: "readiness batch response was truncated" }],
    ]);
    expect(readinessFailureMessage(read)).toBe("readiness batch response was truncated");
  });

  it("includes the count when only a subset of entries fail", () => {
    const read = new Map<string, ReadinessCheck>([
      ["task-1", { ok: true, readiness: makeReadiness({ id: "task-1" }) }],
      ["task-2", { ok: false, error: "readiness batch response was truncated" }],
    ]);
    expect(readinessFailureMessage(read)).toBe("readiness batch response was truncated (1 of 2 tasks)");
  });
});
