import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  WorkbenchError,
  WORKBENCH_REQUEST_TIMEOUT_MS,
  explainError,
  getTask,
  getWorkspace,
  listRepositories,
  listTasks,
  listWorkspaces,
  putTask,
  putWorkspace,
  registerRepository,
  request,
  taskDraft,
  taskWrite,
  workspaceDraft,
  getEnhancement,
  listEnhancements,
  latestEnhancement,
  LIVE_ENHANCEMENT_STATES,
  ACTIVE_ENHANCEMENT_STATES,
  changeEnhancement,
  enhancementConfiguration,
  deleteTask,
  deleteWorkspace,
  mergeTasks,
  restoreDeletedTask,
} from "./client";
import type { Task, Workspace } from "./client";
import { selectionWire } from "./taskModel";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);
const repo = {
  id: "repo_1",
  revision: 1,
  updated_at: 100,
  name: "Manvi",
  identity_key: "local:/code/Manvi/.git",
  remote_url: null,
};
const group: Workspace = {
  id: "workspace_1",
  revision: 3,
  updated_at: 120,
  name: "Agentic tools",
  description: "Shared tooling",
  icon: "layers",
  color: "blue",
  position: 1,
  pinned: true,
  archived: false,
  repository_ids: ["repo_1", "repo_2"],
};
const item: Task = {
  id: "task_1",
  revision: 7,
  updated_at: 130,
  title: "Preserve repository scope",
  description: "Keep the original error E42 and both repository links.",
  acceptance_criteria: ["Both repository checks pass"],
  kind: "bug",
  status: "review",
  priority: 1,
  severity: "high",
  owner: "Bharath",
  due_at: 2_000,
  labels: ["regression"],
  repository_ids: ["repo_1", "repo_2"],
  primary_repository_id: "repo_1",
  home_workspace_id: "workspace_1",
  position: 2,
  archived: false,
  completed_at: null,
  checklist: [],
  links: [],
};

function reply(items: unknown[], total = items.length, cursor: string | null = null): string {
  return JSON.stringify({
    ok: true,
    items,
    shown: items.length,
    total,
    has_more: cursor !== null,
    next_cursor: cursor,
  });
}

beforeEach(() => {
  native.mockReset();
});

describe("native workbench boundary", () => {
  it("registers a path as data with independent record and request identities", async () => {
    native.mockResolvedValue(JSON.stringify({ repository: repo }));
    const path = "/tmp/repository with spaces/$(touch NEVER_EXECUTE)";
    expect(await registerRepository(path)).toEqual(repo);
    const call = native.mock.calls[0];
    expect(call?.[0]).toBe("cmd_workbench_register_repository");
    const args = call?.[1];
    expect(args).toMatchObject({
      repoPath: path,
      id: expect.any(String),
      requestId: expect.any(String),
    });
    if (typeof args !== "object" || args === null || !("id" in args) || !("requestId" in args))
      throw new Error("Missing registration identity");
    expect(args.id).not.toBe(args.requestId);
  });

  it("paginates repositories and archived groups without replacing server totals", async () => {
    native.mockResolvedValueOnce(reply([repo], 401, "repo-cursor"));
    expect(await listRepositories()).toMatchObject({
      total: 401,
      shown: 1,
      next_cursor: "repo-cursor",
    });
    native.mockResolvedValueOnce(reply([], 401));
    await listRepositories("repo-cursor");
    native.mockResolvedValueOnce(reply([{ ...group, repository_count: 2 }], 301, "group-cursor"));
    expect(await listWorkspaces()).toMatchObject({
      total: 301,
      items: [{ pinned: true, repository_count: 2 }],
    });
    native.mockResolvedValueOnce(reply([], 301));
    await listWorkspaces("group-cursor");
    expect(native.mock.calls.map((call) => call[1])).toEqual([
      { method: "repositories.list", input: JSON.stringify({ limit: 200 }) },
      { method: "repositories.list", input: JSON.stringify({ limit: 200, cursor: "repo-cursor" }) },
      { method: "workspaces.list", input: JSON.stringify({ limit: 200, include_archived: true }) },
      {
        method: "workspaces.list",
        input: JSON.stringify({ limit: 200, include_archived: true, cursor: "group-cursor" }),
      },
    ]);
  });

  it("keeps opaque cursors, search text and scope through task pagination", async () => {
    native.mockResolvedValueOnce(reply([item], 101, "opaque:cursor"));
    const first = await listTasks({ kind: "workspace", id: group.id }, "review", '"E42" path:foo');
    expect(first).toMatchObject({ total: 101, shown: 1, next_cursor: "opaque:cursor" });
    expect(first.items[0]).not.toHaveProperty("description");
    native.mockResolvedValueOnce(reply([], 101));
    await listTasks(
      { kind: "workspace", id: group.id },
      "review",
      '"E42" path:foo',
      first.next_cursor ?? undefined,
    );
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "items.list",
      input: JSON.stringify({
        workspace_id: group.id,
        status: "review",
        query: '"E42" path:foo',
        limit: 30,
        cursor: "opaque:cursor",
      }),
    });
  });

  it("loads complete records before edits and retains membership in group replacements", async () => {
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item }));
    expect(await getTask(item.id)).toEqual(item);
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: group }));
    const loaded = await getWorkspace(group.id);
    expect(loaded).toEqual(group);
    const draft = workspaceDraft(loaded);
    expect(draft).not.toHaveProperty("revision");
    const input = {
      ...draft,
      name: "Developer tools",
      id: group.id,
      expected_revision: group.revision,
      request_id: "group-write-1",
    };
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...group, name: input.name, revision: 4 } }),
    );
    expect(await putWorkspace(input)).toMatchObject({
      revision: 4,
      name: input.name,
      repository_ids: ["repo_1", "repo_2"],
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "workspaces.put",
      input: JSON.stringify(input),
    });
  });

  it("preserves full evidence and the identical receipt on an uncertain write retry", async () => {
    const body = taskWrite(item.id, item.revision, { ...taskDraft(item), status: "done" });
    native.mockRejectedValueOnce(new Error("Connection closed after write"));
    await expect(putTask(body)).rejects.toMatchObject({ code: "transport_error" });
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...item, status: "done", revision: 8 } }),
    );
    expect(await putTask(body)).toMatchObject({
      revision: 8,
      description: item.description,
      due_at: item.due_at,
      repository_ids: item.repository_ids,
    });
    expect(native.mock.calls[0]).toEqual(native.mock.calls[1]);
    expect(body).toMatchObject({
      expected_revision: 7,
      request_id: expect.any(String),
      acceptance_criteria: item.acceptance_criteria,
      primary_repository_id: item.primary_repository_id,
    });
  });

  it("wakes only committed text saves and keeps a worker failure separate from the saved task", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item, automatic_enhancement_queued: true }),
    );
    native.mockRejectedValueOnce({ code: "not_installed", message: "Manvi is unavailable" });
    expect(await putTask({ request_id: "save-once" })).toEqual(item);
    await vi.waitFor(() => expect(native).toHaveBeenCalledTimes(2));
    expect(native.mock.calls[1]).toEqual([
      "cmd_workbench_request",
      { method: "enhancements.wake", input: "{}" },
    ]);
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item, automatic_enhancement_queued: false }),
    );
    expect(await putTask({ request_id: "move-once" })).toEqual(item);
    expect(native).toHaveBeenCalledTimes(3);
  });

  it("deletes a task with the caller-supplied request identity and refuses a failed receipt", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...item, deleted: true, revision: 8 }, sequence: 1 }),
    );
    await deleteTask(item.id, item.revision, "del-1");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "items.delete",
      input: JSON.stringify({ id: item.id, expected_revision: item.revision, request_id: "del-1" }),
    });
    native.mockResolvedValueOnce(JSON.stringify({ ok: false }));
    await expect(deleteTask(item.id, item.revision, "del-1")).rejects.toMatchObject({
      code: "protocol_error",
    });
  });

  it("deletes a workspace through the same receipt gate", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...group, deleted: true }, sequence: 2 }),
    );
    await deleteWorkspace(group.id, group.revision, "ws-del");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "workspaces.delete",
      input: JSON.stringify({
        id: group.id,
        expected_revision: group.revision,
        request_id: "ws-del",
      }),
    });
  });

  it.each(["revision_conflict", "not_found", "busy", "store_error"])(
    "preserves native %s errors for recovery decisions",
    async (code) => {
      native.mockRejectedValueOnce({ code, message: "A specific storage failure" });
      await expect(getTask(item.id)).rejects.toMatchObject({
        code,
        message: "A specific storage failure",
      });
      expect(native).toHaveBeenCalledTimes(1);
    },
  );

  it.each([undefined, null, 5, { ok: true }, "{truncated", "x".repeat(2 * 1024 * 1024 + 1)])(
    "rejects malformed or oversized native envelopes %#",
    async (value) => {
      native.mockResolvedValueOnce(value);
      await expect(request("items.get", { id: item.id })).rejects.toMatchObject({
        code: "protocol_error",
      });
    },
  );

  it.each([
    { ok: false, item },
    { ok: true, item: { ...item, revision: 0 } },
    { ok: true, item: { ...item, description: undefined } },
    { ok: true, item: { ...item, due_at: -1 } },
    { ok: true, item: { ...item, acceptance_criteria: [42] } },
    { ok: true, item: { ...item, repository_ids: ["repo_1", "repo_1"] } },
  ])(
    "refuses failed or incomplete records even when JSON parsing succeeds %#",
    async (response) => {
      native.mockResolvedValueOnce(JSON.stringify(response));
      await expect(getTask(item.id)).rejects.toBeInstanceOf(WorkbenchError);
    },
  );

  it("shows truthful error messages when a transport has no structured error code", () => {
    expect(explainError(new Error("Disconnected"))).toBe("Disconnected");
    expect(explainError({ message: "Unavailable" })).toBe("Unavailable");
    expect(explainError("Timed out")).toBe("Timed out");
    expect(explainError(null)).toBe("Task storage is unavailable. Try again.");
  });

  it("loads review details separately from bounded enhancement history and reuses uncertain acceptance identities", async () => {
    const proposal = {
      id: "e",
      revision: 3,
      updated_at: 140,
      created_at: 135,
      expires_at: 255,
      task_id: item.id,
      source_revision: item.revision,
      source: item,
      fields: ["title"],
      state: "ready",
      provider: "local",
      model: "saved-model",
      automatic: false,
      proposed: { title: "Preserve scope across both repositories" },
    };
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: proposal }));
    expect(await getEnhancement("e")).toMatchObject({ source: item, state: "ready" });
    native.mockResolvedValueOnce(reply([proposal], 42, "next"));
    const first = await listEnhancements(item.id);
    expect(first).toMatchObject({ total: 42, shown: 1, next_cursor: "next" });
    expect(first.items[0]).not.toHaveProperty("source");
    native.mockResolvedValueOnce(reply([], 42));
    await listEnhancements(item.id, "next");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "enhancements.list",
      input: JSON.stringify({ task_id: item.id, newest: true, limit: 30, cursor: "next" }),
    });
    const input = {
      id: "e",
      request_id: "accept-once",
      expected_revision: 3,
      expected_task_revision: 7,
      fields: ["title"],
    };
    native.mockRejectedValueOnce({ code: "transport_error", message: "Reply lost after commit" });
    await expect(changeEnhancement("enhancements.accept", input)).rejects.toMatchObject({
      code: "transport_error",
    });
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: { ...proposal, state: "accepted", revision: 4, accepted_fields: ["title"] },
      }),
    );
    expect(await changeEnhancement("enhancements.accept", input)).toMatchObject({
      state: "accepted",
      accepted_fields: ["title"],
    });
    expect(native.mock.calls[3]).toEqual(native.mock.calls[4]);
    // The newest attempt in given states is one filtered read, whatever page it is on. It reads a page, not one row: a stored refinement newer than the text proposal is skipped, not mistaken for it.
    native.mockResolvedValueOnce(reply([{ ...proposal, state: "running", worker_id: "w" }], 1));
    expect(await latestEnhancement(item.id, LIVE_ENHANCEMENT_STATES)).toMatchObject({
      state: "running",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "enhancements.list",
      input: JSON.stringify({
        task_id: item.id,
        newest: true,
        limit: 30,
        states: ["pending", "running", "cancel_requested"],
      }),
    });
    native.mockResolvedValueOnce(reply([], 0));
    expect(await latestEnhancement(item.id, ACTIVE_ENHANCEMENT_STATES)).toBeNull();
  });

  it("reads explicit configuration without inferring provider health or initiating generation", async () => {
    const settings = {
      ok: true,
      provider: "local",
      model: "",
      model_source: "none",
      providers: ["local", "anthropic"],
    };
    native.mockResolvedValueOnce(JSON.stringify(settings));
    expect(await enhancementConfiguration()).toEqual({
      provider: "local",
      model: "",
      model_source: "none",
      providers: settings.providers,
    });
    expect(native.mock.calls).toEqual([
      ["cmd_workbench_request", { method: "enhancements.configuration", input: "{}" }],
    ]);
    for (const change of [
      { ok: false },
      { providers: [] },
      { providers: ["local", "local"] },
      { provider: "missing" },
      { model: "x".repeat(513) },
      { providers: [42] },
      { model_source: null },
    ]) {
      native.mockResolvedValueOnce(JSON.stringify({ ...settings, ...change }));
      await expect(enhancementConfiguration()).rejects.toMatchObject({ code: "protocol_error" });
    }
  });

  it("threads the local model selection into configuration and generate host calls", async () => {
    const selection = { base_url: "http://127.0.0.1:11434/v1", model: "qwen" };
    const settings = {
      ok: true,
      provider: "local",
      model: "qwen",
      model_source: "env",
      providers: ["local"],
    };
    native.mockResolvedValueOnce(JSON.stringify(settings));
    expect(await enhancementConfiguration(selection)).toMatchObject({
      model: "qwen",
      model_source: "env",
    });
    expect(
      JSON.parse(String((native.mock.calls[0]?.[1] as { input: string } | undefined)?.input)),
    ).toEqual({ model: selection });

    const proposal = {
      id: "e",
      revision: 2,
      updated_at: 140,
      created_at: 135,
      expires_at: 255,
      task_id: item.id,
      source_revision: item.revision,
      source: item,
      fields: ["title"],
      state: "running",
      provider: "local",
      model: "qwen",
      automatic: false,
      worker_id: "worker-1",
      failure: "",
      accepted_fields: [],
      edited_fields: [],
      outcome_uncertain: false,
      rationale: "",
    };
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: proposal }));
    await changeEnhancement("enhancements.generate", {
      id: "e",
      request_id: "r",
      expected_revision: 1,
      ...selectionWire(selection),
    });
    expect(
      JSON.parse(String((native.mock.calls[1]?.[1] as { input: string } | undefined)?.input)),
    ).toMatchObject({
      id: "e",
      request_id: "r",
      expected_revision: 1,
      model: selection,
    });
  });
});

describe("schema 11 board calls", () => {
  const sent = (call = 0) =>
    JSON.parse(String((native.mock.calls[call]?.[1] as { input: string } | undefined)?.input));
  const source = (id: string, outcome: string, detail: string | null = null) => ({
    task_id: id,
    item_id: id,
    title: `Task ${id}`,
    outcome,
    copied_revision: 1,
    detail,
  });

  it("sends the board read's filter and refuses a page that ignored it", async () => {
    native.mockResolvedValueOnce(reply([item]));
    await listTasks({ kind: "repository", id: "repo_1" }, "review", "", undefined, 30, {
      archived: false,
      order: "board",
    });
    // `board` is the store's default order, so it is not spelled out.
    expect(sent()).toMatchObject({ repository_id: "repo_1", status: "review", archived: false });
    expect(sent()).not.toHaveProperty("order");
    native.mockResolvedValueOnce(reply([item]));
    await listTasks({ kind: "global" }, null, "", undefined, 30, {
      deleted: true,
      order: "updated",
    });
    expect(sent(1)).toMatchObject({ deleted: true, order: "updated" });
    expect(sent(1)).not.toHaveProperty("archived");
    // A store that ignored `archived:true` would hand the archive live cards.
    native.mockResolvedValueOnce(reply([item]));
    await expect(
      listTasks({ kind: "global" }, null, "", undefined, 30, { archived: true }),
    ).rejects.toMatchObject({ code: "protocol_error" });
  });

  it("restores a deleted task at the next revision and refuses any other reply", async () => {
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...item, revision: 8 } }));
    expect((await restoreDeletedTask("task_1", 7, "restore-1")).revision).toBe(8);
    expect(sent()).toEqual({ id: "task_1", expected_revision: 7, request_id: "restore-1" });
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...item, revision: 7 } }));
    await expect(restoreDeletedTask("task_1", 7, "restore-2")).rejects.toMatchObject({
      code: "protocol_error",
    });
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...item, id: "other", revision: 8 } }),
    );
    await expect(restoreDeletedTask("task_1", 7, "restore-3")).rejects.toMatchObject({
      code: "protocol_error",
    });
  });

  it("merges through the host with every card's drawn revision, and reads a partial merge as a result", async () => {
    const card = (id: string, revision: number) => ({ ...item, id, revision });
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: false,
        outcome: "partial",
        item_id: "keep",
        revision: 3,
        sources: [source("a", "merged"), source("b", "not_merged", "deleting it failed")],
        next_step: "Run the same merge again to finish it.",
      }),
    );
    const result = await mergeTasks(
      "repo_1",
      card("keep", 2),
      [card("a", 4), card("b", 5)],
      "Same bug",
    );
    expect(native.mock.calls[0]?.[0]).toBe("cmd_workbench_request");
    expect(sent()).toEqual({
      repository_id: "repo_1",
      into: { id: "keep", expected_revision: 2 },
      sources: [
        { id: "a", expected_revision: 4 },
        { id: "b", expected_revision: 5 },
      ],
      reason: "Same bug",
    });
    expect(result).toEqual({
      ok: false,
      outcome: "partial",
      item_id: "keep",
      next_step: "Run the same merge again to finish it.",
      sources: [
        { item_id: "a", title: "Task a", outcome: "merged", detail: null },
        { item_id: "b", title: "Task b", outcome: "not_merged", detail: "deleting it failed" },
      ],
    });
  });

  it("refuses a merge reply that does not account for every source, or names an outcome it does not know", async () => {
    const card = (id: string) => ({ ...item, id });
    for (const reply of [
      {
        ok: true,
        outcome: "merged",
        item_id: "keep",
        sources: [source("a", "merged")],
        next_step: null,
      },
      {
        ok: true,
        outcome: "done",
        item_id: "keep",
        sources: [source("a", "merged"), source("b", "merged")],
        next_step: null,
      },
      {
        ok: true,
        outcome: "merged",
        item_id: "keep",
        sources: [source("a", "merged"), source("b", "gone")],
        next_step: null,
      },
    ]) {
      native.mockResolvedValueOnce(JSON.stringify(reply));
      await expect(
        mergeTasks("repo_1", card("keep"), [card("a"), card("b")], "why"),
        JSON.stringify(reply),
      ).rejects.toMatchObject({ code: "protocol_error" });
    }
  });
});

describe("workbench request deadlines and cancellation (ft-3b404cb4)", () => {
  it("exports WORKBENCH_REQUEST_TIMEOUT_MS set to 30,000 ms", () => {
    expect(WORKBENCH_REQUEST_TIMEOUT_MS).toBe(30_000);
  });

  it("passes deadlineMs: 30_000 to invoke by default in listTasks() and times out with WorkbenchError('transport_error')", async () => {
    vi.useFakeTimers();
    try {
      native.mockImplementation(() => new Promise(() => {}));
      let settled: "pending" | "rejected" = "pending";
      let error: unknown = null;
      listTasks({ kind: "global" }).then(
        () => {},
        (e) => {
          settled = "rejected";
          error = e;
        },
      );
      await vi.advanceTimersByTimeAsync(29_999);
      expect(settled).toBe("pending");
      await vi.advanceTimersByTimeAsync(2);
      expect(settled).toBe("rejected");
      expect(error).toBeInstanceOf(WorkbenchError);
      expect((error as WorkbenchError).code).toBe("transport_error");
      expect((error as WorkbenchError).message).toMatch(
        /cmd_workbench_request timed out after 30 s/,
      );
    } finally {
      native.mockReset();
      vi.useRealTimers();
    }
  });

  it("times out request('items.list', ..., { deadlineMs: 30_000 }) with WorkbenchError('transport_error')", async () => {
    vi.useFakeTimers();
    try {
      native.mockImplementation(() => new Promise(() => {}));
      let settled: "pending" | "rejected" = "pending";
      let error: unknown = null;
      request("items.list", { limit: 1 }, { deadlineMs: 30_000 }).then(
        () => {},
        (e) => {
          settled = "rejected";
          error = e;
        },
      );
      await vi.advanceTimersByTimeAsync(29_999);
      expect(settled).toBe("pending");
      await vi.advanceTimersByTimeAsync(2);
      expect(settled).toBe("rejected");
      expect(error).toBeInstanceOf(WorkbenchError);
      expect((error as WorkbenchError).code).toBe("transport_error");
      expect((error as WorkbenchError).message).toMatch(
        /cmd_workbench_request timed out after 30 s/,
      );
    } finally {
      native.mockReset();
      vi.useRealTimers();
    }
  });

  it("forwards options allowing custom deadlines and cancellation", async () => {
    vi.useFakeTimers();
    try {
      native.mockImplementation(() => new Promise(() => {}));
      let requestError: unknown = null;
      request("items.list", {}, { deadlineMs: 5_000 }).catch((e) => {
        requestError = e;
      });
      await vi.advanceTimersByTimeAsync(5_001);
      expect(requestError).toBeInstanceOf(WorkbenchError);
      expect((requestError as WorkbenchError).code).toBe("transport_error");
      expect((requestError as WorkbenchError).message).toMatch(/timed out after 5 s/);

      let customListError: unknown = null;
      listTasks({ kind: "global" }, null, "", undefined, 30, {}, { deadlineMs: 10_000 }).catch(
        (e) => {
          customListError = e;
        },
      );
      await vi.advanceTimersByTimeAsync(9_999);
      expect(customListError).toBeNull();
      await vi.advanceTimersByTimeAsync(2);
      expect(customListError).toBeInstanceOf(WorkbenchError);
      expect((customListError as WorkbenchError).code).toBe("transport_error");
      expect((customListError as WorkbenchError).message).toMatch(/timed out after 10 s/);

      const controller = new AbortController();
      let abortError: unknown = null;
      listTasks(
        { kind: "global" },
        null,
        "",
        undefined,
        30,
        {},
        { signal: controller.signal },
      ).catch((e) => {
        abortError = e;
      });
      controller.abort();
      await vi.advanceTimersByTimeAsync(0);
      expect(abortError).toBeInstanceOf(WorkbenchError);
      expect((abortError as WorkbenchError).code).toBe("transport_error");
    } finally {
      native.mockReset();
      vi.useRealTimers();
    }
  });
});
