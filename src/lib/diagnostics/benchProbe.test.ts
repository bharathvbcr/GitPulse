import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn().mockResolvedValue(undefined);
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  emitBenchProbe,
  isBenchProbeEnabled,
  markColdStartMounted,
  markGraphFirstPaint,
  markStatusRefresh,
  recordScrollRafFrame,
  resetBenchProbeStateForTests,
} from "./benchProbe";

describe("benchProbe", () => {
  beforeEach(() => {
    invokeMock.mockClear();
    resetBenchProbeStateForTests();
    delete (globalThis as { window?: { __WAYLODE_BENCH_PROBE__?: boolean } }).window?.__WAYLODE_BENCH_PROBE__;
  });

  afterEach(() => {
    delete (globalThis as { window?: { __WAYLODE_BENCH_PROBE__?: boolean } }).window?.__WAYLODE_BENCH_PROBE__;
  });

  it("is disabled by default and emits zero IPC calls in production", () => {
    expect(isBenchProbeEnabled()).toBe(false);
    emitBenchProbe("cold_start_mounted");
    markColdStartMounted();
    markGraphFirstPaint(500);
    markStatusRefresh(12.5, 4);
    for (let i = 0; i < 40; i++) recordScrollRafFrame(i * 16.67);
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("emits graph_first_paint once and status_refresh / scroll_raf_cadence when enabled", () => {
    const win = (globalThis as { window?: Record<string, unknown> }).window ?? {};
    win.__WAYLODE_BENCH_PROBE__ = true;
    (globalThis as { window?: Record<string, unknown> }).window = win;

    expect(isBenchProbeEnabled()).toBe(true);
    markGraphFirstPaint(0);
    expect(invokeMock).not.toHaveBeenCalled();

    markGraphFirstPaint(120);
    markGraphFirstPaint(240);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_bench_probe_event",
      expect.objectContaining({
        event: "graph_first_paint",
        meta: { rowCount: 120 },
      }),
    );

    markStatusRefresh(8.25, 3);
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_bench_probe_event",
      expect.objectContaining({
        event: "status_refresh",
        meta: { durationMs: 8.25, fileCount: 3 },
      }),
    );

    for (let i = 0; i <= 30; i++) {
      recordScrollRafFrame(1000 + i * 16);
    }
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_bench_probe_event",
      expect.objectContaining({
        event: "scroll_raf_cadence",
        meta: expect.objectContaining({ frames: 30 }),
      }),
    );
  });
});
