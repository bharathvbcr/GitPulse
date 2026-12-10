import { describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import type { PressureInput } from "../stores/hostLoadStore";
import {
  createBackgroundWarmingController,
  DEFAULT_WARM_BUDGET,
  isPressurePaused,
  selectWarmingQueue,
  type IdleScheduler,
  type WarmStepGuard,
  type WarmStepResult,
} from "./backgroundWarming";
import { createSession } from "./projection";
import type { RepoSession } from "./storeTypes";
import type { TabRecord } from "./tabModel";
import { WATCH_POOL_SIZE } from "./watchPool";

const OPTIONS = { caseInsensitive: false };

function makeTab(id: string, path: string, pinned = false): TabRecord {
  return { id, path, pinned, group: null };
}

function makeSession(
  id: string,
  path: string,
  overrides: Partial<RepoSession> = {},
): RepoSession {
  return createSession({ id, path, pinned: false }, overrides);
}

/** Deterministic manual idle queue for unit tests. */
function manualIdle() {
  const scheduled: Array<{ delayMs: number; run: () => void; cancelled: boolean }> = [];
  const scheduleIdle: IdleScheduler = (run, delayMs) => {
    const entry = { delayMs, run, cancelled: false };
    scheduled.push(entry);
    return () => {
      entry.cancelled = true;
    };
  };
  const flushNext = () => {
    const next = scheduled.find((entry) => !entry.cancelled);
    if (!next) return false;
    next.cancelled = true;
    next.run();
    return true;
  };
  const activeCount = () => scheduled.filter((entry) => !entry.cancelled).length;
  return { scheduleIdle, scheduled, flushNext, activeCount };
}

describe("isPressurePaused", () => {
  it("pauses on warn and critical, allows normal and unavailable", () => {
    expect(isPressurePaused("warn")).toBe(true);
    expect(isPressurePaused("critical")).toBe(true);
    expect(isPressurePaused("normal")).toBe(false);
    expect(isPressurePaused("unavailable")).toBe(false);
  });
});

describe("selectWarmingQueue", () => {
  it("prioritizes pinned tabs first, then most recently used, then strip order", () => {
    const tabs: TabRecord[] = [
      makeTab("t0", "/r/active", true),
      makeTab("t1", "/r/unpinned-old", false),
      makeTab("t2", "/r/pinned-b", true),
      makeTab("t3", "/r/unpinned-recent", false),
      makeTab("t4", "/r/pinned-recent", true),
      makeTab("t5", "/r/unpinned-strip", false),
    ];
    const sessions: Record<string, RepoSession> = Object.fromEntries(
      tabs.map((tab) => [tab.id, makeSession(tab.id, tab.path)]),
    );
    const queue = selectWarmingQueue({
      tabs,
      activeId: "t0",
      recents: ["/r/unpinned-recent", "/r/pinned-recent", "/r/unpinned-old"],
      sessions,
      options: OPTIONS,
      maxTabs: 10,
    });
    expect(queue).toEqual(["t4", "t2", "t3", "t1", "t5"]);
  });

  it("skips active, hydrated, trustRequired, missing, and errored sessions", () => {
    const tabs: TabRecord[] = [
      makeTab("active", "/r/active"),
      makeTab("hydrated", "/r/hydrated"),
      makeTab("untrusted", "/r/untrusted"),
      makeTab("missing", "/r/missing"),
      makeTab("errored", "/r/errored"),
      makeTab("eligible", "/r/eligible"),
    ];
    const sessions: Record<string, RepoSession> = {
      active: makeSession("active", "/r/active"),
      hydrated: makeSession("hydrated", "/r/hydrated", { hasHydrated: true }),
      untrusted: makeSession("untrusted", "/r/untrusted", { trustRequired: true }),
      missing: makeSession("missing", "/r/missing", { missing: true }),
      errored: makeSession("errored", "/r/errored", { error: "boom" }),
      eligible: makeSession("eligible", "/r/eligible"),
    };
    const queue = selectWarmingQueue({
      tabs,
      activeId: "active",
      recents: [],
      sessions,
      options: OPTIONS,
    });
    expect(queue).toEqual(["eligible"]);
  });

  it("clamps the cap strictly below WATCH_POOL_SIZE", () => {
    const tabs = Array.from({ length: 40 }, (_, i) => makeTab(`t${i}`, `/r/${i}`));
    const sessions = Object.fromEntries(
      tabs.map((tab) => [tab.id, makeSession(tab.id, tab.path)]),
    );
    const queue = selectWarmingQueue({
      tabs,
      activeId: "t0",
      recents: [],
      sessions,
      options: OPTIONS,
      maxTabs: WATCH_POOL_SIZE + 10,
    });
    expect(queue).toHaveLength(WATCH_POOL_SIZE - 1);
    expect(DEFAULT_WARM_BUDGET).toBeLessThan(WATCH_POOL_SIZE);
  });
});

describe("createBackgroundWarmingController", () => {
  it("warms queued tabs one at a time on idle callbacks", async () => {
    const pressure = writable<PressureInput>("normal");
    const idle = manualIdle();
    const warmed: string[] = [];
    const controller = createBackgroundWarmingController({
      pressure,
      scheduleIdle: idle.scheduleIdle,
      startDelayMs: 200,
      stepGapMs: 100,
      warmTab: async (id) => {
        warmed.push(id);
        return "done";
      },
    });

    controller.schedule(["a", "b", "c"]);
    expect(warmed).toEqual([]);
    expect(idle.activeCount()).toBe(1);
    expect(idle.scheduled[0].delayMs).toBe(200);

    idle.flushNext();
    await Promise.resolve();
    expect(warmed).toEqual(["a"]);
    expect(controller.pending()).toEqual(["b", "c"]);
    expect(idle.activeCount()).toBe(1);
    expect(idle.scheduled[1].delayMs).toBe(100);

    idle.flushNext();
    await Promise.resolve();
    idle.flushNext();
    await Promise.resolve();
    expect(warmed).toEqual(["a", "b", "c"]);
    expect(controller.pending()).toEqual([]);
    expect(idle.activeCount()).toBe(0);
  });

  it("pauses when hostPressure is warn or critical and resumes on normal", async () => {
    const pressure = writable<PressureInput>("warn");
    const idle = manualIdle();
    const warmed: string[] = [];
    const controller = createBackgroundWarmingController({
      pressure,
      scheduleIdle: idle.scheduleIdle,
      warmTab: async (id) => {
        warmed.push(id);
        return "done";
      },
    });

    controller.schedule(["a", "b"]);
    expect(controller.isPaused()).toBe(true);
    expect(idle.activeCount()).toBe(0);

    pressure.set("critical");
    expect(idle.activeCount()).toBe(0);

    pressure.set("normal");
    expect(controller.isPaused()).toBe(false);
    expect(idle.activeCount()).toBe(1);

    idle.flushNext();
    await Promise.resolve();
    expect(warmed).toEqual(["a"]);

    // Pressure rises before "b" starts: timer is cancelled and "b" waits.
    pressure.set("warn");
    expect(idle.activeCount()).toBe(0);

    pressure.set("normal");
    expect(idle.activeCount()).toBe(1);
    idle.flushNext();
    await Promise.resolve();
    expect(warmed).toEqual(["a", "b"]);
  });

  it("re-queues a tab that pauses mid-step due to rising pressure", async () => {
    const pressure = writable<PressureInput>("normal");
    const idle = manualIdle();
    const attempts: string[] = [];
    let releaseStep: (() => void) | null = null;
    const controller = createBackgroundWarmingController({
      pressure,
      scheduleIdle: idle.scheduleIdle,
      warmTab: async (id, guard: WarmStepGuard): Promise<WarmStepResult> => {
        attempts.push(id);
        if (attempts.length === 1) {
          await new Promise<void>((resolve) => {
            releaseStep = resolve;
          });
          if (guard.isPausedByPressure()) return "paused";
        }
        return "done";
      },
    });

    controller.schedule(["a", "b"]);
    idle.flushNext();
    pressure.set("critical");
    releaseStep!();
    await vi.waitFor(() => expect(controller.pending()).toEqual(["a", "b"]));
    expect(idle.activeCount()).toBe(0);

    pressure.set("normal");
    expect(idle.activeCount()).toBe(1);
    idle.flushNext();
    await Promise.resolve();
    expect(attempts).toEqual(["a", "a"]);
    expect(controller.pending()).toEqual(["b"]);
  });

  it("yields immediately to preempt and removes the activated tab from the queue", async () => {
    const pressure = writable<PressureInput>("normal");
    const idle = manualIdle();
    const warmed: string[] = [];
    const controller = createBackgroundWarmingController({
      pressure,
      scheduleIdle: idle.scheduleIdle,
      warmTab: async (id) => {
        warmed.push(id);
        return "done";
      },
    });

    controller.schedule(["a", "b", "c"]);
    expect(idle.activeCount()).toBe(1);

    const release = controller.preempt("b");
    expect(controller.pending()).toEqual(["a", "c"]);
    expect(idle.activeCount()).toBe(0);

    // Releasing interactive activation resumes warming for remaining tabs.
    release();
    expect(idle.activeCount()).toBe(1);
    idle.flushNext();
    await Promise.resolve();
    idle.flushNext();
    await Promise.resolve();
    expect(warmed).toEqual(["a", "c"]);
  });

  it("cancels cleanly on remove and cancel without running stale steps", async () => {
    const pressure = writable<PressureInput>("normal");
    const idle = manualIdle();
    let activeGuard: WarmStepGuard | null = null;
    let resolveInFlight: (() => void) | null = null;
    const controller = createBackgroundWarmingController({
      pressure,
      scheduleIdle: idle.scheduleIdle,
      warmTab: async (_id, guard) => {
        activeGuard = guard;
        await new Promise<void>((resolve) => {
          resolveInFlight = resolve;
        });
        return "done";
      },
    });

    controller.schedule(["a", "b"]);
    idle.flushNext();
    expect(activeGuard).not.toBeNull();
    expect(activeGuard!.isCancelled()).toBe(false);

    controller.cancel();
    expect(activeGuard!.isCancelled()).toBe(true);
    expect(controller.pending()).toEqual([]);
    expect(idle.activeCount()).toBe(0);
    resolveInFlight!();
    await Promise.resolve();
    expect(idle.activeCount()).toBe(0);
  });
});
