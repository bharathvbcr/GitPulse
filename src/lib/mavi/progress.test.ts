// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { applyLine, continueInNewSession, emptyThread } from "./reduce";
import { elapsed, planHeadline, planRows, progressHeadline, PROGRESS_ROWS, threadProgress, turnWait } from "./progress";

const T0 = 1_795_890_000_000;

function taskCall(id: string, description: string): string {
  return JSON.stringify({
    type: "assistant",
    message: { id: `m-${id}`, role: "assistant", content: [{ type: "tool_use", id, name: "Task", input: { description, subagent_type: "general-purpose", prompt: "x" } }] },
  });
}

function taskDone(id: string): string {
  return JSON.stringify({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: "done" }] } });
}

function backgroundList(tasks: { task_id: string; description: string; task_type?: string }[]): string {
  return JSON.stringify({ type: "system", subtype: "background_tasks_changed", tasks });
}

describe("threadProgress", () => {
  it("lists a background command with the time the host first saw it, kept across later lists", () => {
    const state = emptyThread();
    applyLine(state, backgroundList([{ task_id: "b1", description: "agy on Gemini 4 Hydrogen", task_type: "local_bash" }]), 1, T0);
    applyLine(state, backgroundList([
      { task_id: "b1", description: "agy on Gemini 4 Hydrogen", task_type: "local_bash" },
      { task_id: "b2", description: "Wait for 30 seconds", task_type: "local_bash" },
    ]), 2, T0 + 60_000);
    const progress = threadProgress(state);
    expect(progress.background).toBe(2);
    expect(progress.items.map((i) => [i.label, i.since])).toEqual([
      ["agy on Gemini 4 Hydrogen", T0],
      ["Wait for 30 seconds", T0 + 60_000],
    ]);
    expect(progressHeadline(progress)).toBe("2 background tasks running");
  });

  it("counts running subagents, drops finished ones, and dates each by its call", () => {
    const state = emptyThread();
    applyLine(state, taskCall("t1", "Audit docs"), 1, T0);
    applyLine(state, taskCall("t2", "Check links"), 2, T0 + 5_000);
    applyLine(state, taskDone("t1"), 3, T0 + 9_000);
    const progress = threadProgress(state);
    expect(progress.subagents).toBe(1);
    expect(progress.items).toEqual([{ id: "t2", kind: "subagent", label: "Check links", since: T0 + 5_000 }]);
    expect(progressHeadline(progress)).toBe("1 subagent running");
  });

  it("holds 40 parallel subagents: all counted, oldest first, unknown starts last", () => {
    const state = emptyThread();
    for (let i = 0; i < 40; i++) applyLine(state, taskCall(`t${i}`, `Lane ${i}`), i + 1, i === 7 ? null : T0 + (40 - i) * 1000);
    const progress = threadProgress(state);
    expect(progress.subagents).toBe(40);
    expect(progress.items).toHaveLength(40);
    expect(progress.items[0]!.label).toBe("Lane 39");
    expect(progress.items[39]!.label).toBe("Lane 7");
    expect(progress.items[39]!.since).toBeNull();
    expect(PROGRESS_ROWS).toBeLessThan(progress.items.length);
  });

  it("shows nothing once the agent has ended, and the exit clears the background list", () => {
    const state = emptyThread();
    applyLine(state, backgroundList([{ task_id: "b1", description: "long build" }]), 1, T0);
    applyLine(state, taskCall("t1", "Audit"), 2, T0);
    applyLine(state, JSON.stringify({ type: "mavi_exit", exit: "exited with code 1", ok: false, stderr: [] }), 3, T0 + 1);
    expect(state.backgroundTasks).toEqual([]);
    expect(threadProgress(state).items).toEqual([]);
    expect(threadProgress(null).items).toEqual([]);
  });

  it("an older host without times still lists the work, with no elapsed time", () => {
    const state = emptyThread();
    applyLine(state, backgroundList([{ task_id: "b1", description: "long build" }]), 1);
    const [row] = threadProgress(state).items;
    expect(row!.since).toBeNull();
    expect(elapsed(row!.since, T0)).toBe("");
  });
});

describe("elapsed", () => {
  it("reads like a stopwatch and never goes negative", () => {
    expect(elapsed(T0, T0 + 45_000)).toBe("45s");
    expect(elapsed(T0, T0 + 185_000)).toBe("3m 05s");
    expect(elapsed(T0, T0 + 3_720_000)).toBe("1h 02m");
    expect(elapsed(T0 + 5_000, T0)).toBe("0s");
  });
});

describe("turnWait", () => {
  const status = (value: string | null) => JSON.stringify({ type: "system", subtype: "status", status: value });
  const said = (parent: string | null = null) =>
    JSON.stringify({ type: "assistant", parent_tool_use_id: parent, message: { id: "m", content: [{ type: "text", text: "hi" }] } });
  const limit = (info: Record<string, unknown>) => JSON.stringify({ type: "rate_limit_event", rate_limit_info: info });

  function turn() {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }), 1, T0);
    return state;
  }

  it("times the turn from when it was sent, and stops when it ends", () => {
    const state = turn();
    expect(turnWait(state, T0 + 65_000)).toEqual({ label: "Working…", timer: "1m 05s", held: false, limited: false });
    applyLine(state, JSON.stringify({ type: "system", subtype: "task_summary", detail: "Reading files" }));
    expect(turnWait(state, T0).label).toBe("Reading files");
    applyLine(state, JSON.stringify({ type: "result", subtype: "success" }));
    expect(turnWait(state, T0 + 65_000).timer).toBe("");
  });

  it("counts down to the reset a Codex limit reports", () => {
    const state = turn();
    applyLine(state, JSON.stringify({ type: "mavi_usage_limit", resets_at: T0 / 1000 + 60 }));
    expect(turnWait(state, T0)).toMatchObject({ limited: true, timer: "resets in 1m 00s" });
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", text: expect.stringContaining("The agent hit its usage limit. It resets ") });
  });

  it("does not put the turn sent after a limit in the person's words", () => {
    const state = turn();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "Continue from where you left off.", turn: 2, origin: "auto_resume" }));
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", turn: 2, text: "The usage limit reset, and Waylode asked the agent to continue." });
    expect(state.items.filter((item) => item.kind === "user")).toHaveLength(1);
  });

  it("says the agent is compacting until that ends or it writes again", () => {
    const compacting = { label: "Compacting the conversation…", held: true, limited: false };
    const state = turn();
    applyLine(state, status("compacting"));
    expect(turnWait(state, T0)).toMatchObject(compacting);
    // A request, or a subagent at work, is not the end of it.
    applyLine(state, status("requesting"));
    applyLine(state, said("task-1"));
    expect(turnWait(state, T0)).toMatchObject(compacting);
    applyLine(state, status(null));
    expect(turnWait(state, T0)).toMatchObject({ label: "Working…", held: false });

    for (const end of [said(), JSON.stringify({ type: "system", subtype: "compact_boundary" })]) {
      applyLine(state, status("compacting"));
      applyLine(state, end);
      expect(state.compacting).toBe(false);
    }
  });

  it("counts down to a usage limit's reset, which Claude Code sends in Unix seconds", () => {
    const state = turn();
    const resetsAt = T0 + 125_000;
    applyLine(state, limit({ status: "rejected", resetsAt: resetsAt / 1000, rateLimitType: "five_hour" }));
    expect(turnWait(state, T0)).toEqual({
      label: "Waiting: the 5-hour usage limit was reached",
      timer: "resets in 2m 05s",
      held: true,
      limited: true,
    });
    const at = new Date(resetsAt).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "warn", text: `The agent hit its 5-hour usage limit. It resets ${at}.` });
    // Past its reset it holds nothing.
    expect(turnWait(state, resetsAt)).toMatchObject({ label: "Working…", limited: false });
    applyLine(state, said());
    expect(state.usageLimit).toBeNull();
  });

  it("promises no time for a limit that names none, and drops it once a request is allowed", () => {
    const state = turn();
    applyLine(state, limit({ status: "rejected", rateLimitType: "some_new_limit" }));
    expect(turnWait(state, T0)).toEqual({ label: "Waiting: the usage limit was reached", timer: "", held: true, limited: true });
    expect(state.items.at(-1)).toMatchObject({ text: "The agent hit its usage limit." });
    applyLine(state, limit({ status: "allowed_warning" }));
    expect(state.usageLimit).toBeNull();
    expect(state.items).toHaveLength(2);
  });
});

describe("the agent's plan", () => {
  function call(state: ReturnType<typeof emptyThread>, name: string, input: Record<string, unknown>, result: Record<string, unknown> = {}, parent: string | null = null) {
    const id = `t${state.items.length}`;
    applyLine(state, JSON.stringify({ type: "assistant", parent_tool_use_id: parent, message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] } }));
    const { meta, ...block } = result;
    applyLine(state, JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: id, content: "ok", ...block }] }, ...(meta ? { tool_use_result: meta } : {}) }));
  }
  const steps = (state: ReturnType<typeof emptyThread>) => threadProgress(state).plan.map((s) => [s.text, s.status]);
  const create = (state: ReturnType<typeof emptyThread>, n: number, subject: string) =>
    call(state, "TaskCreate", { subject, description: "x" }, { content: `Task #${n} created successfully: ${subject}` });

  it("is TodoWrite's latest list, until all of it is done", () => {
    const state = emptyThread();
    call(state, "TodoWrite", { todos: [{ content: "Read", status: "completed", activeForm: "Reading" }, { content: "Write", status: "in_progress", activeForm: "Writing" }, { content: "Test", status: "pending" }] });
    const { plan } = threadProgress(state);
    expect(plan[1]).toMatchObject({ text: "Write", activeText: "Writing", status: "in_progress" });
    expect(planHeadline(plan)).toBe("Plan: 1 of 3 steps done");
    expect(planRows(plan, false).map((s) => s.text)).toEqual(["Write", "Test"]);
    expect(planRows(plan, true)).toHaveLength(3);
    // A subagent's list is its own, and a refused write changes nothing.
    call(state, "TodoWrite", { todos: [{ content: "Sub", status: "pending" }] }, {}, "task-1");
    call(state, "TodoWrite", { todos: [] }, { is_error: true });
    expect(steps(state)).toHaveLength(3);
    call(state, "TodoWrite", { todos: [{ content: "Read", status: "completed" }] });
    expect(steps(state)).toEqual([]);
  });

  it("follows tasks by the number their result gave them", () => {
    const state = emptyThread();
    create(state, 1, "Read");
    call(state, "TaskCreate", { subject: "Write" }, { content: "x", meta: { task: { id: "2", subject: "Write" } } });
    call(state, "TaskCreate", { subject: "Refused" }, { content: "No.", is_error: true });
    create(state, 3, "Drop me");
    call(state, "TaskUpdate", { taskId: "1", status: "completed" });
    call(state, "TaskUpdate", { taskId: "2", status: "in_progress", activeForm: "Writing it" });
    call(state, "TaskUpdate", { taskId: "2", subject: "Write it" });
    call(state, "TaskUpdate", { taskId: "3", status: "deleted" });
    call(state, "TaskUpdate", { taskId: "9", status: "completed" });
    expect(steps(state)).toEqual([["Read", "completed"], ["Write it", "in_progress"]]);
    expect(threadProgress(state).plan[1]!.activeText).toBe("Writing it");
    // All done, then more work: the finished tasks are not part of the new plan.
    call(state, "TaskUpdate", { taskId: "2", status: "completed" });
    create(state, 4, "Next");
    expect(steps(state)).toEqual([["Next", "pending"]]);
  });

  it("is an ACP agent's plan too, and goes when the agent ends or starts over", () => {
    const state = emptyThread();
    const plan = JSON.stringify({ type: "mavi_acp_plan", entries: [{ content: "Look", priority: "high", status: "in_progress" }, { priority: "low" }] });
    applyLine(state, plan);
    expect(steps(state)).toEqual([["Look", "in_progress"]]);
    applyLine(state, JSON.stringify({ type: "mavi_exit", exit: "exited", ok: true }));
    expect(steps(state)).toEqual([]);
    continueInNewSession(state);
    expect(steps(state)).toEqual([]);
  });
});
