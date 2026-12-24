// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createGraphFetchScheduler, GRAPH_FETCH_DEBOUNCE_MS } from "./graphFetchScheduler";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

const ask = (query: string) => ({ path: "/work/repo", query, revision: "r1", refScope: "all" as const });

describe("the graph fetch scheduler on the window's own timers", () => {
  it("asks once, for the last query typed, when typing has stopped", () => {
    const load = vi.fn();
    const scheduler = createGraphFetchScheduler({ load });
    scheduler.sync(ask("f"));
    vi.advanceTimersByTime(GRAPH_FETCH_DEBOUNCE_MS - 1);
    scheduler.sync(ask("fix"));
    vi.advanceTimersByTime(GRAPH_FETCH_DEBOUNCE_MS - 1);
    expect(load).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(load.mock.calls.map(([request]) => request.query)).toEqual(["fix"]);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("asks nothing for a repository that was closed while it waited", () => {
    const load = vi.fn();
    const scheduler = createGraphFetchScheduler({ load });
    scheduler.sync(ask("fix"));
    scheduler.reset();
    expect([scheduler.armed, vi.getTimerCount()]).toEqual([false, 0]);
    vi.advanceTimersByTime(GRAPH_FETCH_DEBOUNCE_MS * 2);
    expect(load).not.toHaveBeenCalled();
  });
});
