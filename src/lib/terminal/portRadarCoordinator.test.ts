import { describe, expect, it, vi } from "vitest";
import { createPortRadarCoordinator } from "./portRadarCoordinator";
import { createPortRadarGate, PROBE_BASE_MS } from "./portRadarGate";
import { RECHECK_MS } from "./devServerPreview";

function createFakeTimerFactory() {
  const timers: Array<{ tick: () => void; baseMs: number; stopped: boolean }> = [];
  const createTimer = vi.fn((tick: () => void, baseMs: number) => {
    const entry = { tick, baseMs, stopped: false };
    timers.push(entry);
    return () => {
      entry.stopped = true;
    };
  });
  return {
    timers,
    createTimer,
    fireActiveTicks() {
      for (const timer of timers) {
        if (!timer.stopped) timer.tick();
      }
    },
  };
}

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("portRadarCoordinator", () => {
  it("schedules one shared timer across four mounted onscreen panes and issues one batched IPC call when due", async () => {
    let clock = 10_000;
    const { timers, createTimer, fireActiveTicks } = createFakeTimerFactory();
    const invokeBatch = vi.fn(async (sessionIds: string[]) => {
      const result: Record<string, number[]> = {};
      for (const id of sessionIds) {
        result[id] = id === "sess-2" ? [5173] : [];
      }
      return result;
    });

    const coordinator = createPortRadarCoordinator({
      invokeBatch,
      createTimer,
      now: () => clock,
    });

    const received: Record<string, number[][]> = {
      "sess-1": [],
      "sess-2": [],
      "sess-3": [],
      "sess-4": [],
    };
    const gates = [0, 1, 2, 3].map(() => createPortRadarGate());
    for (const gate of gates) {
      gate.mark("command_executed", clock);
    }

    const unsubs = ["sess-1", "sess-2", "sess-3", "sess-4"].map((sessionId, idx) =>
      coordinator.register({
        sessionId,
        isDue: (now) => gates[idx].due(now),
        onDispatched: (now) => gates[idx].probed(now),
        onPorts: (ports) => received[sessionId].push(ports),
      }),
    );

    expect(coordinator.size).toBe(4);
    expect(createTimer).toHaveBeenCalledTimes(1);
    expect(timers).toHaveLength(1);
    expect(timers[0].baseMs).toBe(PROBE_BASE_MS);
    expect(timers[0].stopped).toBe(false);

    // Advance past PROBE_BASE_MS so all 4 panes are due on the same tick.
    clock += PROBE_BASE_MS;
    fireActiveTicks();
    await flushMicrotasks();

    expect(invokeBatch).toHaveBeenCalledTimes(1);
    expect(invokeBatch).toHaveBeenCalledWith(["sess-1", "sess-2", "sess-3", "sess-4"]);
    expect(received["sess-1"]).toEqual([[]]);
    expect(received["sess-2"]).toEqual([[5173]]);
    expect(received["sess-3"]).toEqual([[]]);
    expect(received["sess-4"]).toEqual([[]]);

    // Unmounting 3 panes keeps the shared timer running; unmounting the 4th stops it.
    unsubs[0]();
    unsubs[1]();
    unsubs[2]();
    expect(timers[0].stopped).toBe(false);
    unsubs[3]();
    expect(coordinator.size).toBe(0);
    expect(timers[0].stopped).toBe(true);
  });

  it("batches only due panes and skips IPC completely when no pane is due", async () => {
    let clock = 1_000;
    const { createTimer, fireActiveTicks } = createFakeTimerFactory();
    const invokeBatch = vi.fn<() => Promise<Record<string, number[]>>>(async () => ({
      "sess-a": [3000],
      "sess-b": [4000],
    }));

    const coordinator = createPortRadarCoordinator({
      invokeBatch,
      createTimer,
      now: () => clock,
    });

    const gateA = createPortRadarGate();
    gateA.mark("prompt_start", clock); // idle at prompt -> never due
    const gateB = createPortRadarGate();
    gateB.mark("command_executed", clock);

    let recheckDueAt = clock + RECHECK_MS;
    const portsA: number[][] = [];
    const portsB: number[][] = [];
    const portsC: number[][] = [];

    const u1 = coordinator.register({
      sessionId: "sess-a",
      isDue: (now) => gateA.due(now),
      onDispatched: (now) => gateA.probed(now),
      onPorts: (ports) => portsA.push(ports),
    });
    const u2 = coordinator.register({
      sessionId: "sess-b",
      isDue: (now) => gateB.due(now),
      onDispatched: (now) => gateB.probed(now),
      onPorts: (ports) => portsB.push(ports),
    });
    const u3 = coordinator.register({
      sessionId: "sess-c",
      isDue: (now) => now >= recheckDueAt,
      onDispatched: (now) => {
        recheckDueAt = now + RECHECK_MS;
      },
      onPorts: (ports) => portsC.push(ports),
    });

    // At t = 1_000 neither gateB (due at 4_000) nor recheck (due at 16_000) is due.
    fireActiveTicks();
    expect(invokeBatch).not.toHaveBeenCalled();

    // At t = 4_000 only sess-b is due.
    clock = 4_000;
    fireActiveTicks();
    await flushMicrotasks();
    expect(invokeBatch).toHaveBeenCalledTimes(1);
    expect(invokeBatch).toHaveBeenCalledWith(["sess-b"]);
    expect(portsA).toEqual([]);
    expect(portsB).toEqual([[4000]]);
    expect(portsC).toEqual([]);

    // At t = 16_000 both sess-b (backed off to 4_000 + 3_000 = 7_000) and sess-c (recheck) are due.
    clock = 16_000;
    invokeBatch.mockResolvedValueOnce({ "sess-b": [4000], "sess-c": [8080] });
    fireActiveTicks();
    await flushMicrotasks();
    expect(invokeBatch).toHaveBeenCalledTimes(2);
    expect(invokeBatch).toHaveBeenLastCalledWith(["sess-b", "sess-c"]);
    expect(portsC).toEqual([[8080]]);

    u1();
    u2();
    u3();
  });

  it("prevents overlapping in-flight probes and ignores results for unregistered panes", async () => {
    let clock = 5_000;
    const { createTimer, fireActiveTicks } = createFakeTimerFactory();
    let resolveBatch!: (value: Record<string, number[]>) => void;
    const invokeBatch = vi.fn(
      () =>
        new Promise<Record<string, number[]>>((resolve) => {
          resolveBatch = resolve;
        }),
    );

    const coordinator = createPortRadarCoordinator({
      invokeBatch,
      createTimer,
      now: () => clock,
    });

    const onPorts = vi.fn();
    const unsub = coordinator.register({
      sessionId: "sess-1",
      isDue: () => true,
      onPorts,
    });

    fireActiveTicks();
    expect(invokeBatch).toHaveBeenCalledTimes(1);

    // Second tick while still in-flight must not dispatch a duplicate probe.
    fireActiveTicks();
    expect(invokeBatch).toHaveBeenCalledTimes(1);

    // Unregister while in-flight, then resolve: callback must not fire.
    unsub();
    resolveBatch({ "sess-1": [5173] });
    await flushMicrotasks();
    expect(onPorts).not.toHaveBeenCalled();
  });

  it("recovers cleanly after a rejected batch IPC call without reporting ports", async () => {
    const { createTimer, fireActiveTicks } = createFakeTimerFactory();
    const invokeBatch = vi
      .fn<() => Promise<Record<string, number[]>>>()
      .mockRejectedValueOnce(new Error("host disconnected"))
      .mockResolvedValueOnce({ "sess-1": [3000] });

    const coordinator = createPortRadarCoordinator({
      invokeBatch,
      createTimer,
      now: () => 10_000,
    });

    const onPorts = vi.fn();
    const unsub = coordinator.register({
      sessionId: "sess-1",
      isDue: () => true,
      onPorts,
    });

    fireActiveTicks();
    await flushMicrotasks();
    expect(onPorts).not.toHaveBeenCalled();

    // Next tick should retry cleanly because inFlightSessions was cleared in finally.
    fireActiveTicks();
    await flushMicrotasks();
    expect(onPorts).toHaveBeenCalledWith([3000]);

    unsub();
  });
});
