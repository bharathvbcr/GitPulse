import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  publishHostLoadPulseForTests,
  resetHostLoadForTests,
  type HostLoadPulse,
} from "./hostLoadStore";
import {
  REPLAY_STAGGER_MS,
  cancelLaunchWait,
  enqueueLaunchWait,
  formatElapsed,
  formatWaitCause,
  getLaunchWait,
  isAdmissionOpen,
  resetLaunchWaitForTests,
  verifyRevisionForReplay,
  waitingLaunches,
} from "./launchWaitStore";
import type { RunPreparation } from "../workbench/client";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("../platform", async (importOriginal) => ({
  // Partial: platformStore reads fallbackHostPlatform at module load.
  ...(await importOriginal<typeof import("../platform")>()),
  isTauri: () => false,
}));

function makePulse(over: Partial<HostLoadPulse> = {}, govOver: Partial<HostLoadPulse["governor"]> = {}): HostLoadPulse {
  return {
    state: "fresh",
    pressure: "critical",
    level: "critical",
    age_ms: 200,
    enabled: true,
    compressor_thrash: false,
    role: "writer",
    governor: {
      admit: false,
      shed_background: true,
      shed_reactive: true,
      binding: "memory_pressure",
      refusing_for_s: 14,
      notice: false,
      overridden: false,
      largest_foreign: null,
      ...govOver,
    },
    ...over,
  };
}

function makePrep(id: string, taskId = "task-1", sourceRevision = 4): RunPreparation {
  return {
    kind: "external_terminal",
    id,
    request_id: `req-${id}`,
    task_id: taskId,
    source_revision: sourceRevision,
    repository_id: "repo-1",
    repository_revision: 1,
    repo_path: "/Users/dev/repos/waylode",
    provider: "claude",
    permission_mode: "ask",
    acknowledge_bypass: false,
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  resetLaunchWaitForTests();
  resetHostLoadForTests();
});

afterEach(() => {
  resetLaunchWaitForTests();
  resetHostLoadForTests();
  vi.useRealTimers();
});

describe("launchWaitStore", () => {
  it("does not immediately replay on a stale pre-enqueue open pulse, then replays once when a new open pulse arrives", async () => {
    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    const onReplay = vi.fn();
    const prep = makePrep("prep-1");

    enqueueLaunchWait({
      preparation: prep,
      expectedRevision: 4,
      refusalMessage: "Host load refused",
      onReplay,
    });

    await Promise.resolve();
    expect(onReplay).not.toHaveBeenCalled();
    expect(get(waitingLaunches).size).toBe(1);

    // Still refusing -> does not replay.
    publishHostLoadPulseForTests(makePulse());
    await Promise.resolve();
    expect(onReplay).not.toHaveBeenCalled();

    // Admission opens -> replays once with identical id and request_id.
    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(onReplay).toHaveBeenCalledTimes(1);
    expect(onReplay).toHaveBeenCalledWith(prep);
    expect(get(waitingLaunches).size).toBe(0);

    // Subsequent open pulses do not replay again.
    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(onReplay).toHaveBeenCalledTimes(1);
  });

  it("triggers replay when governor.overridden becomes true", async () => {
    const onReplay = vi.fn();
    enqueueLaunchWait({
      preparation: makePrep("prep-override"),
      expectedRevision: 2,
      refusalMessage: "Host load refused",
      onReplay,
    });

    publishHostLoadPulseForTests(makePulse({}, { admit: false, overridden: true }));
    await Promise.resolve();
    expect(onReplay).toHaveBeenCalledTimes(1);
  });

  it("stops auto-retry cleanly when cancelled before admission opens", async () => {
    const onReplay = vi.fn();
    enqueueLaunchWait({
      preparation: makePrep("prep-cancel"),
      expectedRevision: 3,
      refusalMessage: "Host load refused",
      onReplay,
    });

    expect(getLaunchWait("prep-cancel")).not.toBeNull();
    expect(cancelLaunchWait("prep-cancel")).toBe(true);
    expect(getLaunchWait("prep-cancel")).toBeNull();

    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(onReplay).not.toHaveBeenCalled();
  });

  it("serializes multiple waiting forms with a stagger delay and pauses if pressure returns", async () => {
    const order: string[] = [];
    enqueueLaunchWait({
      preparation: makePrep("prep-a", "task-a"),
      expectedRevision: 1,
      refusalMessage: "refused",
      onReplay: (p) => { order.push(p.id); },
    });
    enqueueLaunchWait({
      preparation: makePrep("prep-b", "task-b"),
      expectedRevision: 1,
      refusalMessage: "refused",
      onReplay: (p) => { order.push(p.id); },
    });
    enqueueLaunchWait({
      preparation: makePrep("prep-c", "task-c"),
      expectedRevision: 1,
      refusalMessage: "refused",
      onReplay: (p) => { order.push(p.id); },
    });

    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(order).toEqual(["prep-a"]);

    // Before stagger delay elapses, second form has not fired yet.
    await vi.advanceTimersByTimeAsync(REPLAY_STAGGER_MS - 1);
    expect(order).toEqual(["prep-a"]);

    // After stagger delay, second form fires.
    await vi.advanceTimersByTimeAsync(1);
    expect(order).toEqual(["prep-a", "prep-b"]);

    // Pressure returns before third form's stagger elapses -> third form pauses.
    publishHostLoadPulseForTests(makePulse({}, { admit: false, overridden: false }));
    await vi.advanceTimersByTimeAsync(REPLAY_STAGGER_MS * 2);
    expect(order).toEqual(["prep-a", "prep-b"]);
    expect(get(waitingLaunches).has("prep-c")).toBe(true);

    // Next open pulse drains the third form.
    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(order).toEqual(["prep-a", "prep-b", "prep-c"]);
  });

  it("waits for the next pulse when a replayed preparation is refused again and re-enqueued", async () => {
    const prep = makePrep("prep-requeue");
    let calls = 0;
    const onReplay = vi.fn(() => {
      calls += 1;
      if (calls === 1) {
        enqueueLaunchWait({
          preparation: prep,
          expectedRevision: 4,
          refusalMessage: "refused again",
          onReplay,
        });
      }
    });

    enqueueLaunchWait({
      preparation: prep,
      expectedRevision: 4,
      refusalMessage: "refused",
      onReplay,
    });

    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await vi.advanceTimersByTimeAsync(REPLAY_STAGGER_MS * 3);
    expect(calls).toBe(1);
    expect(get(waitingLaunches).has("prep-requeue")).toBe(true);

    // Next pulse replays it a second time.
    publishHostLoadPulseForTests(makePulse({ pressure: "normal", level: "normal" }, { admit: true, binding: null }));
    await Promise.resolve();
    expect(calls).toBe(2);
    expect(get(waitingLaunches).size).toBe(0);
  });

  it("formats live binding causes, elapsed timers, and admission state", () => {
    expect(isAdmissionOpen(null)).toBe(false);
    expect(isAdmissionOpen(makePulse())).toBe(false);
    expect(isAdmissionOpen(makePulse({}, { admit: true }))).toBe(true);
    expect(isAdmissionOpen(makePulse({}, { overridden: true }))).toBe(true);

    expect(formatWaitCause(null)).toBeNull();
    expect(formatWaitCause(makePulse({ level: "critical" }, { binding: "memory_pressure" }))).toBe("memory pressure: critical");
    expect(formatWaitCause(makePulse({ level: "normal" }, { binding: "swap" }))).toBe("swap");
    expect(formatWaitCause(makePulse({ level: "normal" }, { binding: "low_disk" }))).toBe("low disk");

    expect(formatElapsed(0)).toBe("0:00");
    expect(formatElapsed(14_200)).toBe("0:14");
    expect(formatElapsed(65_000)).toBe("1:05");
  });

  it("verifies task revision before replaying and rejects moved revisions or dirty state", async () => {
    await expect(
      verifyRevisionForReplay({
        taskId: "task-1",
        expectedRevision: 4,
        sourceRevision: 4,
        dirty: false,
        readTask: async () => ({ revision: 4 }),
      }),
    ).resolves.toBeUndefined();

    await expect(
      verifyRevisionForReplay({
        taskId: "task-1",
        expectedRevision: 4,
        sourceRevision: 4,
        dirty: false,
        readTask: async () => ({ revision: 5 }),
      }),
    ).rejects.toThrow("This task changed since it was loaded");

    await expect(
      verifyRevisionForReplay({
        taskId: "task-1",
        expectedRevision: 4,
        sourceRevision: 4,
        dirty: true,
        readTask: async () => ({ revision: 4 }),
      }),
    ).rejects.toThrow("Save your task edits");
  });
});
