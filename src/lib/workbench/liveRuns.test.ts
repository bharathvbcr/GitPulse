import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  createLiveRunsStore,
  FALLBACK_POLL_MS,
  RECONCILE_POLL_MS,
  type LiveRunsDeps,
} from "./liveRuns";
import { WorkbenchError, type LiveRunsSnapshot, type TaskRun } from "./client";
import type { WorkbenchSubscriber } from "./changes";

const NOW = 1_800_000_000_000;
const SECONDS = NOW / 1000;

const run = (fields: Partial<TaskRun> & { id: string }): TaskRun => ({
  revision: 1,
  updated_at: SECONDS,
  kind: "external_terminal",
  task_id: "t1",
  source_revision: 1,
  task_title: "Fix",
  repository_id: "r1",
  provider: "claude",
  permission_mode: "ask",
  state: "running",
  cwd: "/work/repo",
  created_at: SECONDS,
  expires_at: SECONDS + 600,
  session_id: null,
  exit_code: null,
  reason: "",
  outcome_uncertain: false,
  ...fields,
});

function makeSnapshot(
  runs: TaskRun[],
  overrides: Partial<Omit<LiveRunsSnapshot, "runs">> = {},
): LiveRunsSnapshot {
  return {
    runs,
    complete: true,
    workingComplete: true,
    pending: new Map(),
    ...overrides,
  };
}

function harness(overrides: Partial<LiveRunsDeps> = {}) {
  let now = NOW;
  let background = false;
  let changeSubs = 0;
  let fgSubs = 0;
  const activeChangeSubscribers = new Set<WorkbenchSubscriber>();
  const activeFgCallbacks = new Set<() => void>();
  const reads: {
    resolve: (snapshot: LiveRunsSnapshot) => void;
    reject: (cause: unknown) => void;
  }[] = [];

  const deps: Partial<LiveRunsDeps> = {
    readSnapshot: () =>
      new Promise<LiveRunsSnapshot>((resolve, reject) => {
        reads.push({ resolve, reject });
      }),
    subscribeChanges: (subscriber) => {
      changeSubs += 1;
      activeChangeSubscribers.add(subscriber);
      return () => {
        activeChangeSubscribers.delete(subscriber);
      };
    },
    bindForeground: (onChange) => {
      fgSubs += 1;
      activeFgCallbacks.add(onChange);
      return () => {
        activeFgCallbacks.delete(onChange);
      };
    },
    clock: () => now,
    background: () => background,
    lag: () => 0,
    ...overrides,
  };

  const store = createLiveRunsStore(deps);
  const flush = async () => {
    await Promise.resolve();
    await Promise.resolve();
  };

  return {
    store,
    reads,
    get changeSubs() {
      return changeSubs;
    },
    get activeChangeCount() {
      return activeChangeSubscribers.size;
    },
    get fgSubs() {
      return fgSubs;
    },
    get activeFgCount() {
      return activeFgCallbacks.size;
    },
    advance(ms: number) {
      now += ms;
      vi.advanceTimersByTime(ms);
    },
    setBackground(value: boolean) {
      background = value;
      for (const cb of [...activeFgCallbacks]) cb();
    },
    emitChange(sequence = 1) {
      for (const sub of [...activeChangeSubscribers]) {
        sub.changed({ sequence, source: "local" });
      }
    },
    emitUnavailable(message = "event stream unavailable") {
      for (const sub of [...activeChangeSubscribers]) {
        sub.unavailable(message);
      }
    },
    async answer(runs: TaskRun[], extra: Partial<Omit<LiveRunsSnapshot, "runs">> = {}) {
      const next = reads.shift();
      if (!next) throw new Error("no pending read to answer");
      next.resolve(makeSnapshot(runs, extra));
      await flush();
    },
    async fail(cause: unknown) {
      const next = reads.shift();
      if (!next) throw new Error("no pending read to fail");
      next.reject(cause);
      await flush();
    },
  };
}

describe("createLiveRunsStore", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shares one subscription across multiple consumers and stops when the last releases", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();

    // TaskBoard, AgentsView, and TaskAgentPanel all acquire the shared store.
    const releaseBoard = host.store.acquire();
    const releaseAgents = host.store.acquire();
    const releasePanel = host.store.acquire();

    expect(host.changeSubs).toBe(1);
    expect(host.activeChangeCount).toBe(1);
    expect(host.fgSubs).toBe(1);
    expect(host.reads).toHaveLength(1);

    await host.answer([run({ id: "r1", task_id: "t1" })], {
      pending: new Map([["r1", { count: 2, more: false }]]),
    });
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["r1"]);
    expect(get(host.store).pending.get("r1")).toEqual({ count: 2, more: false });

    // Releasing two consumers keeps the subscription alive.
    releaseBoard();
    releaseAgents();
    expect(host.activeChangeCount).toBe(1);
    expect(host.activeFgCount).toBe(1);

    // Releasing the last consumer stops watching and discards in-flight reads.
    void host.store.refresh();
    expect(host.reads).toHaveLength(1);
    releasePanel();
    releasePanel(); // idempotent
    expect(host.activeChangeCount).toBe(0);
    expect(host.activeFgCount).toBe(0);

    // Stale in-flight response is discarded after last release.
    await host.answer([run({ id: "stale" })]);
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["r1"]);
  });

  it("coalesces a burst of workbench-changed events into at most one snapshot read", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();
    const release = host.store.acquire();

    await host.answer([run({ id: "r1" })]);
    expect(host.reads).toHaveLength(0);

    // Burst of 5 workbench-changed events within a few ms.
    host.emitChange(1);
    host.emitChange(2);
    host.emitChange(3);
    host.emitChange(4);
    host.emitChange(5);
    expect(host.reads).toHaveLength(0);

    // Advance past minGapMs (1500ms) -> exactly one snapshot read fires.
    host.advance(1_600);
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "r1" }), run({ id: "r2" })]);
    expect(get(host.store).runs).toHaveLength(2);
    expect(host.reads).toHaveLength(0);

    release();
  });

  it("uses slow reconciliation polling in foreground and refreshes immediately on foreground return", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();
    const release = host.store.acquire();

    await host.answer([run({ id: "r1" })]);

    // No 1,500 ms polling loop!
    host.advance(5_000);
    expect(host.reads).toHaveLength(0);

    // Slow reconciliation fires at RECONCILE_POLL_MS (20,000 ms).
    host.advance(RECONCILE_POLL_MS - 5_000);
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "r1" })]);

    // Going to background pauses reconciliation polling completely.
    host.setBackground(true);
    host.advance(RECONCILE_POLL_MS * 2);
    expect(host.reads).toHaveLength(0);

    // Returning to foreground refreshes immediately.
    host.setBackground(false);
    expect(host.reads).toHaveLength(1);
    await host.answer([]);

    // With no live runs, reconciliation timer does not run.
    host.advance(RECONCILE_POLL_MS * 2);
    expect(host.reads).toHaveLength(0);

    release();
  });

  it("expires prepared runs locally on schedule without issuing any IPC", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();
    const release = host.store.acquire();

    // Prepared run expiring in 4 seconds.
    await host.answer([
      run({ id: "prep-1", state: "prepared", expires_at: SECONDS + 4 }),
    ]);
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["prep-1"]);
    expect(host.reads).toHaveLength(0);

    // Before expiry: still holds checkout.
    host.advance(3_000);
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["prep-1"]);
    expect(host.reads).toHaveLength(0);

    // At expiry (4,000 ms): pruned locally with ZERO IPC calls!
    host.advance(1_000);
    expect(get(host.store).runs).toEqual([]);
    expect(host.reads).toHaveLength(0);

    // Since no live runs remain, reconciliation timer is also stopped.
    host.advance(RECONCILE_POLL_MS * 2);
    expect(host.reads).toHaveLength(0);

    release();
  });

  it("activates moderate fallback polling when workbench-changed is unavailable", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();
    const release = host.store.acquire();

    await host.answer([]);
    // With events healthy and no live runs, nothing polls.
    host.advance(RECONCILE_POLL_MS);
    expect(host.reads).toHaveLength(0);

    // Events become unavailable -> fallback poll activates at FALLBACK_POLL_MS.
    host.emitUnavailable("listen failed");
    host.advance(FALLBACK_POLL_MS - 100);
    expect(host.reads).toHaveLength(0);

    host.advance(100);
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "r-new" })]);
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["r-new"]);

    // Background still pauses fallback polling.
    host.setBackground(true);
    host.advance(FALLBACK_POLL_MS * 3);
    expect(host.reads).toHaveLength(0);

    release();
  });

  it("retains the last good snapshot across transient busy refusals during busyGrace", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const host = harness();
    const release = host.store.acquire();
    const busy = () => new WorkbenchError("busy", "Task storage is busy");

    await host.answer([run({ id: "r1" })]);

    // Trigger refresh -> first busy refusal keeps last good snapshot.
    void host.store.refresh();
    await host.fail(busy());
    expect(get(host.store).runs.map((r) => r.id)).toEqual(["r1"]);
    expect(get(host.store).error).toBeNull();

    // Advance past busy grace window (> 5,000 ms) and fail again -> clears runs and surfaces error.
    host.advance(6_000);
    // Loader retry or explicit refresh
    if (host.reads.length === 0) void host.store.refresh();
    await host.fail(busy());
    expect(get(host.store).runs).toEqual([]);
    expect(get(host.store).error).toContain("busy");

    release();
  });
});
