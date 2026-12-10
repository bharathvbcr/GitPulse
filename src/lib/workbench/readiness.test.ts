import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { WorkbenchError } from "./client";
import { checkTasksReadiness, getTaskReadiness } from "./readiness";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);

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

  it("surfaces typed WorkbenchError failures from host or store", async () => {
    native.mockRejectedValueOnce({ code: "repository_mismatch", message: "wrong repo checkout" });
    await expect(getTaskReadiness("t-single")).rejects.toMatchObject({
      code: "repository_mismatch",
    });

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: false, code: "store_error", message: "readiness lookup failed" }),
    );
    await expect(getTaskReadiness("t-single")).rejects.toBeInstanceOf(WorkbenchError);
  });
});
