import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  cancelTaskRun,
  checkoutIdentity,
  findConversation,
  listAllLiveRuns,
  listHoldingRuns,
  listLiveTaskRuns,
  releaseTaskRun,
  getRepository,
  getTaskRun,
  launchManagedRun,
  stopManagedRun,
  listTaskRuns,
  prepareTaskRun,
  taskRun,
  type RunPreparation,
  type TaskRun,
} from "./client";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);
const run: TaskRun = {
  kind: "external_terminal",
  id: "run",
  revision: 1,
  updated_at: 100,
  task_id: "task",
  source_revision: 2,
  task_title: "Preserve E42",
  repository_id: "repo",
  provider: "codex",
  permission_mode: "ask",
  state: "prepared",
  cwd: "/checkout with spaces",
  created_at: 100,
  expires_at: 400,
  session_id: null,
  exit_code: null,
  reason: "",
  outcome_uncertain: false,
};
const preparation: RunPreparation = {
  id: run.id,
  request_id: "prepare",
  task_id: run.task_id,
  source_revision: run.source_revision,
  repository_id: run.repository_id,
  repository_revision: 3,
  repo_path: run.cwd,
  provider: run.provider,
  permission_mode: run.permission_mode,
  acknowledge_bypass: false,
};
beforeEach(() => native.mockReset());
describe("task attempt transport", () => {
  it("renders a managed initialization failure without inventing a provider identity", () => {
    const failed = {
      ...run,
      kind: "managed",
      state: "exited",
      provider_state: "failed",
      reason: "Handshake rejected; process reaped",
    };
    expect(taskRun(failed)).toMatchObject(failed);
    expect(taskRun(failed).provider_thread_id).toBeUndefined();
    for (const provider_state of ["ready", "running", "completed"]) {
      expect(() => taskRun({ ...failed, provider_state })).toThrow();
    }
    for (const provider_state of ["running", "completed"]) {
      expect(() =>
        taskRun({
          ...failed,
          provider_state,
          provider_thread_id: "thread",
          provider_turn_id: null,
        }),
      ).toThrow();
    }
  });
  it("routes managed launches through native identity observation and rejects terminal or foreign receipts", async () => {
    const managed = {
      ...run,
      kind: "managed" as const,
      state: "running" as const,
      session_id: "session",
      provider_state: "running" as const,
      provider_thread_id: "thread",
      provider_turn_id: "turn",
    };
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: managed }));
    expect(await launchManagedRun("run")).toMatchObject(managed);
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.launch_managed",
      input: '{"id":"run"}',
    });
    // A provider with no adapter in the harness, not merely a different one:
    // Claude Code and Antigravity are managed providers now, and a receipt
    // naming either must be accepted rather than read as a foreign one.
    for (const change of [{ id: "other" }, { kind: "external_terminal" }, { provider: "grok" }]) {
      native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...managed, ...change } }));
      await expect(launchManagedRun("run")).rejects.toMatchObject({ code: "protocol_error" });
    }
    for (const provider of ["codex", "claude", "agy"]) {
      native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...managed, provider } }));
      expect(await launchManagedRun("run")).toMatchObject({ provider });
    }
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...managed, provider: "claude" } }),
    );
    expect(await launchManagedRun("run", { maxContinuations: 8 })).toMatchObject({
      provider: "claude",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.launch_managed",
      input: '{"id":"run","max_continuations":8}',
    });
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...managed, provider: "agy" } }),
    );
    expect(await launchManagedRun("run", { maxContinuations: 0 })).toMatchObject({
      provider: "agy",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.launch_managed",
      input: '{"id":"run"}',
    });
    for (const bad of [-1, 9, 1.5, Number.NaN]) {
      await expect(launchManagedRun("run", { maxContinuations: bad })).rejects.toMatchObject({
        code: "invalid_input",
      });
    }
    native.mockResolvedValueOnce('{"ok":true}');
    await stopManagedRun("run");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.stop_managed",
      input: '{"id":"run"}',
    });
    native.mockResolvedValueOnce('{"ok":false}');
    await expect(stopManagedRun("run")).rejects.toMatchObject({ code: "protocol_error" });
  });
  it("preserves the exact preparation request and rejects mismatched native identity or policy", async () => {
    native.mockResolvedValue(JSON.stringify({ ok: true, item: run }));
    expect(await prepareTaskRun(preparation)).toEqual(run);
    expect(native).toHaveBeenCalledWith("cmd_workbench_request", {
      method: "runs.prepare_terminal",
      input: JSON.stringify(preparation),
    });
    for (const change of [
      { id: "other" },
      { task_id: "other" },
      { source_revision: 3 },
      { repository_id: "other" },
      { provider: "claude" },
      { permission_mode: "bypass" },
      { state: "running" },
    ]) {
      native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { ...run, ...change } }));
      await expect(prepareTaskRun(preparation)).rejects.toMatchObject({ code: "protocol_error" });
    }
  });
  it("refuses malformed states, revisions and process outcomes", () => {
    for (const change of [
      { state: "done" },
      { provider: "shell" },
      { permission_mode: "skip" },
      { source_revision: 0 },
      { exit_code: -1 },
      { outcome_uncertain: "false" },
      { session_id: 12 },
      { reason: null },
    ])
      expect(() => taskRun({ ...run, ...change })).toThrow();
    expect(taskRun({ ...run, state: "unresolved", outcome_uncertain: true })).toMatchObject({
      state: "unresolved",
      outcome_uncertain: true,
    });
  });
  it("accepts Grok and Antigravity terminal runs", () => {
    expect(taskRun({ ...run, provider: "grok" })).toMatchObject({ provider: "grok" });
    expect(taskRun({ ...run, provider: "agy" })).toMatchObject({ provider: "agy" });
  });
  it("checks repository and task-run identity in single-record reads", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: {
          id: "repo",
          revision: 3,
          updated_at: 1,
          name: "GitPulse",
          identity_key: "local",
          remote_url: null,
        },
      }),
    );
    await expect(getRepository("other")).rejects.toMatchObject({ code: "protocol_error" });
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: run }));
    await expect(getTaskRun("other")).rejects.toMatchObject({ code: "protocol_error" });
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: run }));
    expect(await getTaskRun(run.id)).toEqual(run);
  });
  it("loads bounded newest-first history and checks every task identity", async () => {
    const page = {
      ok: true,
      items: [run],
      shown: 1,
      total: 41,
      has_more: true,
      next_cursor: "1:99:older",
    };
    native.mockResolvedValueOnce(JSON.stringify(page));
    expect(await listTaskRuns("task", "1:100:run")).toMatchObject({ total: 41, shown: 1 });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.list",
      input: '{"task_id":"task","limit":30,"newest":true,"cursor":"1:100:run"}',
    });
    native.mockResolvedValueOnce(JSON.stringify(page));
    await expect(listTaskRuns("other")).rejects.toMatchObject({ code: "protocol_error" });
  });
  it("cancels only the requested preparation and retains provider errors", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...run, revision: 2, state: "cancelled" } }),
    );
    expect(await cancelTaskRun(run)).toMatchObject({ id: "run", state: "cancelled" });
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...run, id: "other", revision: 2, state: "cancelled" } }),
    );
    await expect(cancelTaskRun(run)).rejects.toMatchObject({ code: "protocol_error" });
    native.mockRejectedValueOnce({ code: "repository_changed", message: "Checkout moved" });
    await expect(prepareTaskRun(preparation)).rejects.toMatchObject({ code: "repository_changed" });
  });
  it("lists every holding state of one repository and refuses rows from elsewhere", async () => {
    native.mockImplementation(async (_command, args) => {
      const input = JSON.parse((args as { input: string }).input) as {
        state: string;
        repository_id: string;
      };
      const item = {
        ...run,
        id: input.state,
        state: input.state,
        repository_id: input.repository_id,
      };
      return JSON.stringify({
        ok: true,
        items: [item],
        total: 1,
        shown: 1,
        has_more: false,
        next_cursor: null,
      });
    });
    expect((await listHoldingRuns("repo")).map((item) => item.state).sort()).toEqual([
      "prepared",
      "running",
      "starting",
      "unresolved",
    ]);
    for (const call of native.mock.calls)
      expect(JSON.parse((call[1] as { input: string }).input)).toMatchObject({
        repository_id: "repo",
        newest: true,
      });
    native.mockImplementation(async () =>
      JSON.stringify({
        ok: true,
        items: [{ ...run, repository_id: "other" }],
        total: 1,
        shown: 1,
        has_more: false,
        next_cursor: null,
      }),
    );
    await expect(listHoldingRuns("repo")).rejects.toMatchObject({ code: "protocol_error" });
  });
  it("lists every agent working on one task, whatever the history's paging, and says when a state overflowed", async () => {
    native.mockImplementation(async (_command, args) => {
      const input = JSON.parse((args as { input: string }).input) as {
        state: string;
        task_id: string;
        limit: number;
      };
      expect(input.limit).toBeGreaterThan(64);
      const item = { ...run, id: input.state, state: input.state, task_id: input.task_id };
      const more = input.state === "prepared";
      return JSON.stringify({
        ok: true,
        items: [item],
        total: more ? 101 : 1,
        shown: 1,
        has_more: more,
        next_cursor: more ? "next" : null,
      });
    });
    const live = await listLiveTaskRuns("task");
    expect(live.runs.map((item) => item.state).sort()).toEqual([
      "prepared",
      "running",
      "starting",
      "unresolved",
    ]);
    expect(live.complete).toBe(false);
    for (const call of native.mock.calls)
      expect(JSON.parse((call[1] as { input: string }).input)).toMatchObject({
        task_id: "task",
        newest: true,
      });
    native.mockImplementation(async () =>
      JSON.stringify({
        ok: true,
        items: [{ ...run, task_id: "other" }],
        total: 1,
        shown: 1,
        has_more: false,
        next_cursor: null,
      }),
    );
    await expect(listLiveTaskRuns("task")).rejects.toMatchObject({ code: "protocol_error" });
  });
  it("judges a listing's completeness over the working states apart from a prepared backlog", async () => {
    const overflowing = (full: string) =>
      native.mockImplementation(async (command, args) => {
        if (command !== "cmd_workbench_request") return null; // vitest calls the mock returned by beforeEach as a cleanup hook
        const input = JSON.parse((args as { input: string }).input) as { state: string };
        const more = input.state === full;
        return JSON.stringify({
          ok: true,
          items: [{ ...run, id: input.state, state: input.state }],
          total: more ? 101 : 1,
          shown: 1,
          has_more: more,
          next_cursor: more ? "next" : null,
        });
      });
    // A long prepared backlog says nothing about whether the working runs were all seen.
    overflowing("prepared");
    expect(await listAllLiveRuns()).toMatchObject({ complete: false, workingComplete: true });
    // A working state that overflowed does.
    overflowing("running");
    expect(await listAllLiveRuns()).toMatchObject({ complete: false, workingComplete: false });
  });
  it("releases only what the host says it released, and passes a refusal's reason through", async () => {
    const released = {
      ...run,
      state: "exited",
      outcome_uncertain: true,
      reason: "Reconciled: agent process 42 is no longer running",
    };
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, released: true, reason: released.reason, item: released }),
    );
    expect(await releaseTaskRun("run")).toMatchObject({
      released: true,
      run: { state: "exited", outcome_uncertain: true },
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.release",
      input: '{"id":"run"}',
    });
    const live = { ...run, state: "running", session_id: "term-1" };
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        released: false,
        reason: "The agent process is still running as pid 42.",
        item: live,
      }),
    );
    expect(await releaseTaskRun("run")).toEqual({
      released: false,
      reason: "The agent process is still running as pid 42.",
      run: taskRun(live),
    });
    // A "released" reply whose row still holds the checkout, or is a clean
    // exit, or names another run, is not believed.
    for (const item of [
      { ...released, state: "running" },
      { ...released, outcome_uncertain: false },
      { ...released, id: "other" },
    ]) {
      native.mockResolvedValueOnce(JSON.stringify({ ok: true, released: true, reason: "x", item }));
      await expect(releaseTaskRun("run")).rejects.toMatchObject({ code: "protocol_error" });
    }
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, released: "yes", reason: "x", item: released }),
    );
    await expect(releaseTaskRun("run")).rejects.toMatchObject({ code: "protocol_error" });
  });
});

describe("the Git identity of a checkout", () => {
  it("keeps a run's Git directories when recorded, and refuses ones that are not text", () => {
    expect(taskRun({ ...run, git_dir: "/r/.git", git_common_dir: "/r/.git" })).toMatchObject({
      git_dir: "/r/.git",
      git_common_dir: "/r/.git",
    });
    expect(taskRun(run)).not.toHaveProperty("git_dir");
    for (const git_dir of [7, null, ["/r/.git"]])
      expect(() => taskRun({ ...run, git_dir })).toThrow();
  });
  it("asks the host for a checkout's identity and believes only a complete answer", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, cwd: "/r/pkg", git_dir: "/r/.git", git_common_dir: "/r/.git" }),
    );
    expect(await checkoutIdentity("/r/pkg")).toEqual({
      cwd: "/r/pkg",
      git_dir: "/r/.git",
      git_common_dir: "/r/.git",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.checkout_identity",
      input: '{"repo_path":"/r/pkg"}',
    });
    for (const change of [{ git_dir: "" }, { git_dir: 7 }, { cwd: null }, { ok: false }]) {
      native.mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          cwd: "/r/pkg",
          git_dir: "/r/.git",
          git_common_dir: "/r/.git",
          ...change,
        }),
      );
      await expect(checkoutIdentity("/r/pkg")).rejects.toMatchObject({ code: "protocol_error" });
    }
  });
});

describe("resuming a conversation", () => {
  const SESSION = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";
  it("believes only a well-formed answer naming a session Claude Code accepts", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        resumable: true,
        session_id: SESSION,
        cwd: "/checkout",
        permission_mode: "inspect",
        reason: "saved",
      }),
    );
    expect(await findConversation("run")).toEqual({
      resumable: true,
      sessionId: SESSION,
      cwd: "/checkout",
      mode: "inspect",
      reason: "saved",
    });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "runs.conversation",
      input: '{"id":"run"}',
    });
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        resumable: true,
        provider: "agy",
        session_id: SESSION,
        cwd: "/checkout",
        permission_mode: "inspect",
        reason: "Antigravity saved this conversation.",
      }),
    );
    expect(await findConversation("run")).toEqual({
      resumable: true,
      provider: "agy",
      sessionId: SESSION,
      cwd: "/checkout",
      mode: "inspect",
      reason: "Antigravity saved this conversation.",
    });
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        resumable: false,
        reason: "Claude Code has no saved conversation for this attempt.",
      }),
    );
    expect(await findConversation("run")).toEqual({
      resumable: false,
      reason: "Claude Code has no saved conversation for this attempt.",
    });
    for (const change of [
      { session_id: "run" },
      { session_id: null },
      { permission_mode: "everything" },
      { provider: "unknown" },
      { cwd: 7 },
      { resumable: "yes" },
      { ok: false },
    ]) {
      native.mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          resumable: true,
          session_id: SESSION,
          cwd: "/checkout",
          permission_mode: "edit",
          reason: "saved",
          ...change,
        }),
      );
      await expect(findConversation("run")).rejects.toMatchObject({ code: "protocol_error" });
    }
  });
});

describe("the clock a run carries", () => {
  it("keeps the store's claimed, started and finished times, and refuses a malformed one", () => {
    // The body is shaped as the store writes it: a finished attempt has all three.
    const stored = {
      ...run,
      state: "exited",
      exit_code: 0,
      claimed_at: 100,
      started_at: 102,
      finished_at: 160,
    };
    expect(taskRun(stored)).toMatchObject({ claimed_at: 100, started_at: 102, finished_at: 160 });
    // An uncertain outcome is stored as finished_at NULL: that is kept as null, not dropped.
    expect(taskRun({ ...stored, finished_at: null }).finished_at).toBeNull();
    // Never happened, or not recorded: the keys stay absent rather than becoming zero.
    for (const key of ["claimed_at", "started_at", "finished_at"])
      expect(taskRun(run), key).not.toHaveProperty(key);
    // A present value that is not a time is a protocol error, not coerced.
    for (const key of ["claimed_at", "started_at", "finished_at"]) {
      for (const bad of ["160", -1, 1.5, true, [160]])
        expect(() => taskRun({ ...run, [key]: bad }), `${key}=${JSON.stringify(bad)}`).toThrow();
    }
    // The store never writes null for the first two; if one arrives it is "not recorded", not zero.
    for (const key of ["claimed_at", "started_at"])
      expect(taskRun({ ...run, [key]: null }), key).not.toHaveProperty(key);
  });
});

describe("the model a run was launched with", () => {
  it("reads the recorded fields, keeps a run from before schema 11 as having none, and refuses a malformed record", () => {
    expect(
      taskRun({ ...run, model_choice: { model: "opus", effort: "high" } }).model_choice,
    ).toEqual({ model: "opus", effort: "high" });
    // Recorded as null: the launcher's own default, not "unknown".
    expect(taskRun({ ...run, model_choice: null }).model_choice).toBeNull();
    // Stored before runs recorded one: the key stays absent rather than null.
    expect("model_choice" in taskRun(run)).toBe(false);
    for (const bad of [
      { Model: "opus" },
      { model: 7 },
      ["opus"],
      "opus",
      Object.fromEntries(Array.from({ length: 9 }, (_, i) => [`f${"a".repeat(i)}`, "x"])),
    ]) {
      expect(() => taskRun({ ...run, model_choice: bad }), JSON.stringify(bad)).toThrow();
    }
  });

  it("sends a launch's model with the preparation it belongs to", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...run, model_choice: { model: "opus" } } }),
    );
    const prepared = await prepareTaskRun({ ...preparation, model_choice: { model: "opus" } });
    expect(prepared.model_choice).toEqual({ model: "opus" });
    const sent = JSON.parse(
      String((native.mock.calls[0]?.[1] as { input: string } | undefined)?.input),
    );
    expect(sent.model_choice).toEqual({ model: "opus" });
  });
});
