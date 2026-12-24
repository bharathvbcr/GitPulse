// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { granularityLabel } from "./blameTimeline";
import { createMetric } from "./freshness";

const REPO = "/work/repo";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

function measured() {
  const measure = vi.fn(async () => measure.mock.calls.length);
  return { measure, metric: createMetric({ name: "lines", measure, debounceMs: 100, minIntervalMs: 0 }) };
}

describe("a metric on the window's own timers", () => {
  it("measures once for a burst of changes, after the last of them", async () => {
    const { measure, metric } = measured();
    metric.subscribe(REPO, () => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(measure).toHaveBeenCalledTimes(1);
    metric.invalidate(REPO);
    await vi.advanceTimersByTimeAsync(99);
    metric.invalidate(REPO);
    await vi.advanceTimersByTimeAsync(99);
    expect(measure).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(measure).toHaveBeenCalledTimes(2);
    expect(metric.snapshot(REPO).value).toBe(2);
    metric.dispose();
  });

  it("does nothing for anyone who subscribes after it was disposed", async () => {
    const { measure, metric } = measured();
    metric.subscribe(REPO, () => {});
    await vi.advanceTimersByTimeAsync(0);
    metric.invalidate(REPO);
    metric.dispose();
    expect(vi.getTimerCount()).toBe(0);
    const late = vi.fn();
    const stop = metric.subscribe(REPO, late);
    await vi.runAllTimersAsync();
    expect(() => stop()).not.toThrow();
    expect(late).not.toHaveBeenCalled();
    expect(measure).toHaveBeenCalledTimes(1);
    expect(metric.trackedRepos).toEqual([]);
  });
});

describe("granularityLabel", () => {
  it("is a word for each step of the axis", () => {
    expect((["day", "week", "month", "quarter", "year"] as const).map(granularityLabel)).toEqual([
      "daily",
      "weekly",
      "monthly",
      "quarterly",
      "yearly",
    ]);
  });
});
