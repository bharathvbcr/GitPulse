import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createBoardAgents, createSharedBoardAgents, type BoardAgentsDeps } from "./boardAgents";
import { monitorAttempt, taskAgentSummaries, type MonitorContext } from "./taskSessions";
import { TASK_RUN_FALLBACK_POLL_MS, TASK_RUN_POLL_MS } from "./runPoll";
import { WorkbenchError, type TaskRun, type WorkbenchSubscriber } from "./client";
import type { SessionActivity } from "../terminal/sessionActivity";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

const NOW = 1_800_000_000_000;
const SECONDS = NOW / 1000;
const run = (fields: Partial<TaskRun> & { id: string }): TaskRun => ({
  revision: 1, updated_at: SECONDS, kind: "external_terminal", task_id: "t1", source_revision: 1, task_title: "Fix",
  repository_id: "r1", provider: "claude", permission_mode: "ask", state: "running", cwd: "/work/repo", created_at: SECONDS,
  expires_at: SECONDS + 600, session_id: null, exit_code: null, reason: "", outcome_uncertain: false, ...fields,
});
const record = (fields: Partial<TerminalSessionRecord> & { key: string }): TerminalSessionRecord =>
  ({ repoPath: "/work/repo", label: "Claude Code", status: "running", close: async () => {}, ...fields });
const context = (fields: Partial<MonitorContext> = {}): MonitorContext => ({
  records: [], requests: [], capacityFull: false, activity: () => undefined, pending: () => undefined, now: NOW, clock: NOW, ...fields,
});
const asking = (label = "Needs your permission"): SessionActivity =>
  ({ lastOutputAt: NOW, title: null, attention: { kind: "needs-you", label, detail: null, at: NOW } });

describe("taskAgentSummaries", () => {
  it("counts each task's working attempts and the ones that need the reader", () => {
    const runs = [
      run({ id: "a", task_id: "t1" }),
      run({ id: "b", task_id: "t1", kind: "managed", session_id: "managed-1" }),
      run({ id: "c", task_id: "t2" }),
      run({ id: "d", task_id: "t2", state: "exited" }),
      run({ id: "e", task_id: "t3", state: "prepared", expires_at: SECONDS - 1 }),
    ];
    const summaries = taskAgentSummaries(runs, context({
      records: [record({ key: "k-a", taskRunId: "a", sessionId: "term-a" }), record({ key: "k-c", taskRunId: "c", sessionId: "term-c" })],
      activity: (id) => (id === "term-a" ? asking() : undefined),
      pending: (id) => (id === "b" ? { count: 2, more: false } : undefined),
    }));
    expect(summaries.get("t1")).toEqual({ working: 2, asking: 2, tone: "needs-you" });
    expect(summaries.get("t2")).toEqual({ working: 1, asking: 0, tone: "quiet" });
    // Ended and expired attempts are not working on anything.
    expect(summaries.has("t3")).toBe(false);
  });

  it("judges an attempt exactly as the task's own pane does", () => {
    const disconnected = run({ id: "x" });
    expect(monitorAttempt(disconnected, context())).toMatchObject({ disconnected: true, tone: "problem" });
    expect(taskAgentSummaries([disconnected], context()).get("t1")).toEqual({ working: 1, asking: 0, tone: "problem" });
    const failing: SessionActivity = { lastOutputAt: NOW, title: null, attention: { kind: "error", label: "Stopped on an error", detail: null, at: NOW } };
    const ctx = context({ records: [record({ key: "k", taskRunId: "x", sessionId: "s" })], activity: () => failing });
    expect(taskAgentSummaries([disconnected], ctx).get("t1")).toEqual({ working: 1, asking: 1, tone: "error" });
  });
});

/** A fake host: reads resolve when the test says, timers fire when it says. */
function harness(fields: Partial<BoardAgentsDeps> = {}) {
  const timers: { run: () => void; ms: number; id: number }[] = [];
  let next = 0;
  let background = false;
  let changeSubscriber: WorkbenchSubscriber | null = null;
  let subscribeCalls = 0;
  let unsubscribeCalls = 0;
  const reads: { resolve: (value: { runs: TaskRun[]; complete: boolean }) => void; reject: (cause: unknown) => void }[] = [];
  const deps: Partial<BoardAgentsDeps> = {
    listRuns: () => new Promise((resolve, reject) => { reads.push({ resolve, reject }); }),
    listPending: async () => ({ items: [], has_more: false }),
    subscribeChanges: (subscriber) => {
      subscribeCalls += 1;
      changeSubscriber = subscriber;
      return () => {
        unsubscribeCalls += 1;
        if (changeSubscriber === subscriber) changeSubscriber = null;
      };
    },
    bindForeground: () => () => {},
    clock: () => NOW,
    background: () => background,
    lag: () => 0,
    setTimer: (fn, ms) => { const id = ++next; timers.push({ run: fn, ms, id }); return id as unknown as ReturnType<typeof setTimeout>; },
    clearTimer: (handle) => { const index = timers.findIndex((timer) => timer.id === (handle as unknown as number)); if (index !== -1) timers.splice(index, 1); },
    ...fields,
  };
  const watch = createBoardAgents(deps);
  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
  return {
    watch, timers, reads, flush,
    get subscribeCalls() { return subscribeCalls; },
    get unsubscribeCalls() { return unsubscribeCalls; },
    emitChange(sequence: number | null = 1) { changeSubscriber?.changed({ sequence, source: sequence === null ? "external" : "local" }); },
    emitUnavailable(message = "listener failed") { changeSubscriber?.unavailable(message); },
    setBackground(value: boolean) { background = value; },
    async answer(runs: TaskRun[], complete = true) { reads.shift()?.resolve({ runs, complete }); await flush(); },
    async fail(cause: unknown) { reads.shift()?.reject(cause); await flush(); },
    async tick() { const timer = timers.shift(); timer?.run(); await flush(); },
  };
}

describe("createBoardAgents", () => {
  it("reads on start, keeps reading while an agent works, and stops when none does", async () => {
    const host = harness();
    host.watch.start();
    host.watch.start();
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "a" }), run({ id: "z", state: "exited" })]);
    const first = get(host.watch);
    expect(first.runs.map((item) => item.id)).toEqual(["a"]);
    expect(first.readAt).toBe(NOW);
    expect(host.timers).toHaveLength(1);
    expect(host.timers[0].ms).toBeGreaterThanOrEqual(TASK_RUN_POLL_MS);
    await host.tick();
    expect(host.reads).toHaveLength(1);
    await host.answer([]);
    expect(get(host.watch).runs).toEqual([]);
    expect(host.timers).toHaveLength(0);
  });

  it("does not poll behind the reader's back, and reads when the window comes forward", async () => {
    const host = harness();
    host.watch.start();
    host.setBackground(true);
    await host.answer([run({ id: "a" })]);
    expect(host.timers).toHaveLength(0);
    host.watch.wake();
    expect(host.reads).toHaveLength(0);
    host.setBackground(false);
    host.watch.wake();
    expect(host.reads).toHaveLength(1);
  });

  it("folds changes during a read into one more read, not one per change", async () => {
    const host = harness();
    host.watch.start();
    void host.watch.refresh();
    void host.watch.refresh();
    void host.watch.refresh();
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "a" })]);
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "a" }), run({ id: "b" })]);
    expect(get(host.watch).runs).toHaveLength(2);
    expect(host.reads).toHaveLength(0);
  });

  it("discards a read that finishes after stop, and a restart reads again", async () => {
    const host = harness();
    host.watch.start();
    host.watch.stop();
    host.watch.start();
    await host.answer([run({ id: "stale" })]);
    expect(get(host.watch).runs).toEqual([]);
    expect(host.reads).toHaveLength(1);
    await host.answer([run({ id: "fresh" })]);
    expect(get(host.watch).runs.map((item) => item.id)).toEqual(["fresh"]);
  });

  it("clears every card when a read fails, rather than keep claiming agents nobody checked", async () => {
    const host = harness();
    host.watch.start();
    await host.answer([run({ id: "a" })]);
    await host.tick();
    await host.fail(new Error("store unavailable"));
    const state = get(host.watch);
    expect(state.runs).toEqual([]);
    expect(state.error).toContain("store unavailable");
    expect(host.timers).toHaveLength(0);
  });

  it("keeps the marks through a busy refusal, and clears them once the refusals are repeated and the reading is old", async () => {
    let now = NOW;
    const host = harness({ clock: () => now });
    const busy = () => new WorkbenchError("busy", "Task storage is busy");
    host.watch.start();
    await host.answer([run({ id: "a" })]);
    await host.tick();
    await host.fail(busy());
    // One refusal: the marks stay, nothing is said.
    expect(get(host.watch).runs.map((item) => item.id)).toEqual(["a"]);
    expect(get(host.watch).error).toBeNull();
    expect(host.timers).toHaveLength(1);
    // Refusals keep coming, but the reading is still recent: still held.
    await host.tick();
    await host.fail(busy());
    expect(get(host.watch).runs).toHaveLength(1);
    expect(get(host.watch).error).toBeNull();
    // Old enough, and refused again: said, and cleared, as for any other failure.
    now += 6_000;
    await host.tick();
    await host.fail(busy());
    expect(get(host.watch).runs).toEqual([]);
    expect(get(host.watch).error).toContain("busy");
  });

  it("does not keep the marks through a refusal that is not busy, or before any reading", async () => {
    const host = harness();
    host.watch.start();
    await host.fail(new WorkbenchError("busy", "Task storage is busy"));
    expect(get(host.watch).error).toContain("busy");
    void host.watch.refresh();
    await host.answer([run({ id: "a" })]);
    await host.tick();
    await host.fail(new WorkbenchError("store_error", "Task storage offline"));
    expect(get(host.watch).runs).toEqual([]);
    expect(get(host.watch).error).toContain("offline");
  });

  it("reads requests only for managed attempts with a session, and omits a count it could not read", async () => {
    const asked: string[] = [];
    const host = harness({
      listPending: async (id) => { asked.push(id); if (id === "m2") throw new Error("denied"); return { items: [{ state: "pending", actionable: true }], has_more: false }; },
    });
    host.watch.start();
    await host.answer([
      run({ id: "m1", kind: "managed", session_id: "s1" }),
      run({ id: "m2", kind: "managed", session_id: "s2" }),
      run({ id: "m3", kind: "managed", session_id: null, state: "prepared" }),
      run({ id: "t1" }),
    ]);
    expect(asked.sort()).toEqual(["m1", "m2"]);
    const { pending } = get(host.watch);
    expect(pending.get("m1")).toEqual({ count: 1, more: false });
    expect(pending.has("m2")).toBe(false);
  });

  it("says when the read was a floor", async () => {
    const host = harness();
    host.watch.start();
    await host.answer([run({ id: "a" })], false);
    expect(get(host.watch).complete).toBe(false);
  });

  it("uses slow reconciliation polling while workbench-changed is connected and falls back to 5,000 ms when unavailable", async () => {
    const host = harness();
    host.watch.start();
    expect(host.subscribeCalls).toBe(1);
    await host.answer([run({ id: "a" })]);
    expect(TASK_RUN_POLL_MS).toBeGreaterThanOrEqual(10_000);
    expect(TASK_RUN_POLL_MS).toBeLessThanOrEqual(15_000);
    expect(host.timers).toHaveLength(1);
    expect(host.timers[0].ms).toBe(TASK_RUN_POLL_MS);

    host.emitUnavailable("disconnected");
    expect(host.timers).toHaveLength(1);
    expect(host.timers[0].ms).toBe(TASK_RUN_FALLBACK_POLL_MS);
    expect(TASK_RUN_FALLBACK_POLL_MS).toBe(5_000);

    host.watch.stop();
    expect(host.unsubscribeCalls).toBe(1);
    expect(host.timers).toHaveLength(0);
  });

  it("coalesces bursts of workbench-changed events into one read via createLiveLoader", async () => {
    vi.useFakeTimers();
    try {
      const host = harness();
      host.watch.start();
      expect(host.reads).toHaveLength(1);
      host.reads.shift()?.resolve({ runs: [run({ id: "a" })], complete: true });
      await vi.advanceTimersByTimeAsync(0);
      expect(host.reads).toHaveLength(0);

      // Emit a burst of change events; liveLoader coalesces them into a single read.
      host.emitChange(1);
      host.emitChange(2);
      host.emitChange(3);
      expect(host.reads).toHaveLength(0);

      await vi.advanceTimersByTimeAsync(1_500);
      expect(host.reads).toHaveLength(1);
      host.reads.shift()?.resolve({ runs: [run({ id: "a" }), run({ id: "b" })], complete: true });
      await vi.advanceTimersByTimeAsync(0);
      expect(get(host.watch).runs.map((item) => item.id)).toEqual(["a", "b"]);
      expect(host.reads).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears expired prepared rows via a local expiry timer without waiting for the next poll", async () => {
    let now = NOW;
    const host = harness({ clock: () => now });
    host.watch.start();
    // Prepared row expires in 3 seconds — well before the 12s fallback poll.
    await host.answer([run({ id: "prep", state: "prepared", expires_at: SECONDS + 3 })]);
    expect(get(host.watch).runs.map((item) => item.id)).toEqual(["prep"]);
    expect(host.timers.map((t) => t.ms).sort((a, b) => a - b)).toEqual([3_000, TASK_RUN_POLL_MS]);

    // Advance clock to expiry and fire the 3s expiry timer.
    now = NOW + 3_000;
    const expiryIndex = host.timers.findIndex((t) => t.ms === 3_000);
    const [expiryTimer] = host.timers.splice(expiryIndex, 1);
    expiryTimer.run();
    await host.flush();

    expect(get(host.watch).runs).toEqual([]);
    expect(get(host.watch).readAt).toBe(NOW + 3_000);
    // No live runs left, so the fallback poll timer was also cancelled without issuing any IPC read.
    expect(host.reads).toHaveLength(0);
    expect(host.timers).toHaveLength(0);
  });
});

describe("createSharedBoardAgents", () => {
  it("shares one underlying watch across multiple consumers and reference-counts start/stop", async () => {
    let factoryCalls = 0;
    let host!: ReturnType<typeof harness>;
    const acquire = createSharedBoardAgents(() => {
      factoryCalls += 1;
      host = harness();
      return host.watch;
    });

    const board = acquire();
    const agentsView = acquire();
    const panel = acquire();

    board.start();
    board.start(); // idempotent per consumer
    agentsView.start();
    panel.start();

    expect(factoryCalls).toBe(1);
    expect(host.subscribeCalls).toBe(1);
    expect(host.reads).toHaveLength(1);

    await host.answer([run({ id: "r1" })]);
    expect(get(board).runs.map((r) => r.id)).toEqual(["r1"]);
    expect(get(agentsView).runs.map((r) => r.id)).toEqual(["r1"]);
    expect(get(panel).runs.map((r) => r.id)).toEqual(["r1"]);
    expect(host.timers).toHaveLength(1);

    // Stopping two consumers keeps the shared store active.
    panel.stop();
    panel.stop(); // idempotent per consumer
    agentsView.stop();
    expect(host.unsubscribeCalls).toBe(0);
    expect(host.timers).toHaveLength(1);

    // Stopping the last consumer stops the shared store and clears timers.
    board.stop();
    expect(host.unsubscribeCalls).toBe(1);
    expect(host.timers).toHaveLength(0);
  });
});
