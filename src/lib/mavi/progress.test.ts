import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import {
  elapsed,
  formatPhaseHeader,
  progressHeadline,
  PROGRESS_ROWS,
  threadProgress,
  unexplainedStallSecs,
} from "./progress";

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

  it("includes running foreground tools alongside subagents and background tasks in deterministic order and excludes completed tools", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          id: "m1",
          role: "assistant",
          content: [
            { type: "tool_use", id: "done-1", name: "Read", input: { file_path: "/repo/a.ts" } },
            { type: "tool_use", id: "tool-1", name: "Bash", input: { command: "bun test" } },
          ],
        },
      }),
      1,
      T0 + 2_000,
    );
    applyLine(state, taskDone("done-1"), 2, T0 + 2_500);
    applyLine(state, taskCall("sub-1", "Inspect parser"), 3, T0 + 2_000);
    applyLine(state, backgroundList([{ task_id: "bg-1", description: "dev server", task_type: "local_bash" }]), 4, T0 + 2_000);

    const progress = threadProgress(state, { working: true, root: "/repo" });
    expect(progress.tools).toBe(1);
    expect(progress.subagents).toBe(1);
    expect(progress.background).toBe(1);
    // Same timestamp tie-break: tool -> subagent -> background
    expect(progress.items.map((i) => [i.kind, i.id])).toEqual([
      ["tool", "tool-1"],
      ["subagent", "sub-1"],
      ["background", "bg:bg-1"],
    ]);
    expect(progressHeadline(progress)).toBe("1 tool, 1 subagent and 1 background task running");
  });

  it("formats wait countdowns and suppresses unexplained stall during expected waits", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1, at: T0 }), 1, T0);
    applyLine(
      state,
      JSON.stringify({ type: "system", subtype: "status", status: "retrying", attempt: 2, max_attempts: 4, retry_after_ms: 14_000 }),
      2,
      T0 + 1_000,
    );

    const progress = threadProgress(state, { working: true });
    expect(formatPhaseHeader(progress, true, T0 + 1_000)).toBe("Retrying in 14s (2/4)");
    expect(unexplainedStallSecs(progress, true, T0 + 10_000)).toBeNull();
    // 35s past the retry deadline with no new event surfaces unexplained stall.
    expect(unexplainedStallSecs(progress, true, T0 + 50_000)).toBe(35);

    // Compaction has no deadline and suppresses stall.
    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: "compacting" }), 3, T0 + 51_000);
    const compacting = threadProgress(state, { working: true });
    expect(formatPhaseHeader(compacting, true, T0 + 90_000)).toBe("Compacting context");
    expect(unexplainedStallSecs(compacting, true, T0 + 170_000)).toBeNull();

    // Rate limit formats resets countdown.
    applyLine(
      state,
      JSON.stringify({ type: "rate_limit_event", rate_limit_info: { status: "rejected", resetsAt: Math.floor((T0 + 212_000) / 1000) } }),
      4,
      T0 + 170_000,
    );
    const limited = threadProgress(state, { working: true });
    expect(formatPhaseHeader(limited, true, T0 + 170_000)).toBe("Rate limited · resets in 42s");

    // Normal working turn with >= 30s silence surfaces unexplained stall.
    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: null }), 5, T0 + 220_000);
    const silent = threadProgress(state, { working: true });
    expect(unexplainedStallSecs(silent, true, T0 + 249_000)).toBeNull();
    expect(unexplainedStallSecs(silent, true, T0 + 250_000)).toBe(30);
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
