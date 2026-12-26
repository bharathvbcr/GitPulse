// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { checkTasksReadiness, getTaskReadiness, readinessFailureMessage, sameReadiness, type ReadinessCheck, type TaskReadiness } from "./readiness";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const reply = (value: unknown) => vi.mocked(invoke).mockResolvedValueOnce(JSON.stringify(value));
const sentInput = (call: number) =>
  JSON.parse((vi.mocked(invoke).mock.calls[call]?.[1] as { input: string }).input) as { id?: string; ids?: string[] };

beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("getTaskReadiness", () => {
  it("reads one task, dropping links without an id and defaulting what the store left out", async () => {
    reply({ item: { id: "t1", ready: false, readiness_reason: "blocked_by_tasks", blocked_by: [{ id: "b", title: "Blocker", status: "open" }, { title: "no id" }, null, { id: "c" }] } });
    await expect(getTaskReadiness("t1")).resolves.toEqual({
      id: "t1", ready: false, ready_with_subtasks: false, readiness_reason: "blocked_by_tasks",
      blocked_by: [{ id: "b", title: "Blocker", status: "open" }, { id: "c", title: "", status: "" }],
      blocking: [], open_subtasks: [], open_subtask_count: 0, total_subtask_count: 0,
    });
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe("cmd_workbench_request");
    expect(vi.mocked(invoke).mock.calls[0]?.[1]).toMatchObject({ method: "items.readiness" });
    expect(sentInput(0)).toEqual({ id: "t1" });
  });

  it.each([null, [], { id: "t1" }, { ready: true }])("refuses an unreadable record instead of calling it ready: %j", async (item) => {
    reply({ item });
    await expect(getTaskReadiness("t1")).rejects.toMatchObject({ code: "protocol_error" });
  });
});

describe("checkTasksReadiness", () => {
  it("asks nothing for no ids", async () => {
    await expect(checkTasksReadiness(["", ""])).resolves.toEqual(new Map());
    expect(invoke).not.toHaveBeenCalled();
  });

  it("asks once per unique id in batches of 100 and marks what was not returned", async () => {
    const ids = Array.from({ length: 101 }, (_, i) => `t${i}`);
    reply({ items: [{ id: "t0", ready: true, open_subtask_count: 2, total_subtask_count: 3 }, { id: 5 }], truncated: true });
    reply({ items: [] });
    const results = await checkTasksReadiness([...ids, "t0"]);
    expect(sentInput(0).ids).toEqual(ids.slice(0, 100));
    expect(sentInput(1).ids).toEqual(["t100"]);
    expect(results.get("t0")).toMatchObject({ ok: true, readiness: { ready_with_subtasks: false, open_subtask_count: 2 } });
    expect(results.get("t1")).toEqual({ ok: false, error: "readiness batch response was truncated" });
    expect(results.get("t100")).toEqual({ ok: false, error: "task readiness was not returned by the store" });
    expect(results.size).toBe(101);
  });

  it("fails the whole check when the reply has no items array", async () => {
    reply({ ok: true });
    await expect(checkTasksReadiness(["t1"])).rejects.toThrow("omitted the items array");
  });
});

const checked = (over: Partial<TaskReadiness> = {}): ReadinessCheck => ({
  ok: true,
  readiness: {
    id: "t1", ready: false, ready_with_subtasks: false, readiness_reason: "blocked_by_tasks",
    blocked_by: [{ id: "b", title: "Blocker", status: "ready" }], blocking: [], open_subtasks: [], open_subtask_count: 0, total_subtask_count: 0, ...over,
  },
});
const unread: ReadinessCheck = { ok: false, error: "readiness batch response was truncated" };

describe("sameReadiness", () => {
  it("holds for equal reads whatever order they answered in", () => {
    expect(sameReadiness(new Map(), new Map())).toBe(true);
    expect(sameReadiness(new Map([["t1", checked()], ["t2", unread]]), new Map([["t2", unread], ["t1", checked()]]))).toBe(true);
  });

  it.each([
    ["a missing card", new Map<string, ReadinessCheck>()],
    ["another card", new Map([["t2", checked()]])],
    ["a card that could not be read", new Map([["t1", unread]])],
    ["a card that is now ready", new Map([["t1", checked({ ready: true, readiness_reason: "ready", blocked_by: [] })]])],
    ["a renamed blocker", new Map([["t1", checked({ blocked_by: [{ id: "b", title: "Renamed", status: "ready" }] })]])],
    ["a new subtask count", new Map([["t1", checked({ open_subtask_count: 1 })]])],
  ])("does not hold for %s", (_, next) => {
    expect(sameReadiness(new Map([["t1", checked()]]), next)).toBe(false);
  });
});

describe("readinessFailureMessage", () => {
  it("says nothing when every task was read", () => {
    expect(readinessFailureMessage(new Map())).toBeNull();
    expect(readinessFailureMessage(new Map([["t1", checked()]]))).toBeNull();
  });

  it("says why, and how many when only some were missed", () => {
    expect(readinessFailureMessage(new Map([["t1", unread], ["t2", unread]]))).toBe("readiness batch response was truncated");
    expect(readinessFailureMessage(new Map([["t1", checked()], ["t2", unread]]))).toBe("readiness batch response was truncated (1 of 2 tasks)");
  });
});
