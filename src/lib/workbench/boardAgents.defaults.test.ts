// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The host's change events, and the clock and timers the board's watch runs on by default. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createBoardAgents } from "./boardAgents";

beforeEach(() => { vi.useFakeTimers(); vi.setSystemTime(1_800_000_000_000); });
afterEach(() => vi.useRealTimers());

describe("board agent watch with real clock and timers", () => {
  it("stamps each read, reads again on the poll timer, and stops it", async () => {
    const live = { id: "a", task_id: "t", state: "running", kind: "external_terminal", expires_at: 1_800_000_600 } as never;
    const listRuns = vi.fn(async () => ({ runs: [live], complete: true }));
    const watch = createBoardAgents({ listRuns, listPending: vi.fn(async () => ({ items: [], has_more: false })) });
    watch.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(get(watch).readAt).toBe(1_800_000_000_000);
    expect(listRuns).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(listRuns.mock.calls.length).toBeGreaterThan(1);
    expect(get(watch).readAt).toBeGreaterThan(1_800_000_000_000);
    watch.stop();
    expect(vi.getTimerCount()).toBe(0);
    const reads = listRuns.mock.calls.length;
    await vi.advanceTimersByTimeAsync(600_000);
    expect(listRuns).toHaveBeenCalledTimes(reads);
  });
});
