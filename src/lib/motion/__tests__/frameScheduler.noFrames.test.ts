// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createFrameScheduler } from "../frameScheduler";

beforeEach(() => {
  vi.stubGlobal("requestAnimationFrame", undefined);
  vi.stubGlobal("cancelAnimationFrame", undefined);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("a frame scheduler where there are no animation frames", () => {
  it("runs the last job about a frame later, with the time of that moment", () => {
    const scheduler = createFrameScheduler();
    const before = performance.now();
    const first = vi.fn();
    const last = vi.fn();
    scheduler.schedule(first);
    scheduler.schedule(last);
    vi.advanceTimersByTime(15);
    expect([last.mock.calls.length, scheduler.isScheduled()]).toEqual([0, true]);
    vi.advanceTimersByTime(1);
    expect(last).toHaveBeenCalledExactlyOnceWith(before + 16);
    expect(first).not.toHaveBeenCalled();
    expect(scheduler.isScheduled()).toBe(false);
  });

  it("leaves no timer behind when it is cancelled", () => {
    const scheduler = createFrameScheduler();
    const job = vi.fn();
    scheduler.schedule(job);
    scheduler.cancel();
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(100);
    expect(job).not.toHaveBeenCalled();
  });
});
