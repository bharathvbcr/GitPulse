import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import { elapsed, planHeadline, progressHeadline, PROGRESS_ROWS, threadProgress } from "./progress";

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

  it("derives execution plan checklist progress alongside running subagents", () => {
    const state = emptyThread();
    applyLine(state, taskCall("t1", "subagent/diff-parser"), 1, T0);
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_plan",
        steps: [
          { id: "1", text: "Inspect schema", status: "completed" },
          { id: "2", text: "Parse diffs", status: "in_progress" },
          { id: "3", text: "Verify tests", status: "pending" },
        ],
      }),
      2,
      T0 + 5_000,
    );
    const progress = threadProgress(state);
    expect(progress.subagents).toBe(1);
    expect(progress.plan).not.toBeNull();
    expect(progress.plan?.completed).toBe(1);
    expect(progress.plan?.total).toBe(3);
    expect(progress.plan?.active?.text).toBe("Parse diffs");
    expect(planHeadline(progress.plan!)).toBe("Execution plan · 1 of 3");
    expect(progressHeadline(progress)).toBe("1 subagent running");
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
