import { describe, expect, it } from "vitest";
import {
  STATUS_POLL_COST_FACTOR,
  STATUS_POLL_IDLE_STEPS_MS,
  STATUS_POLL_INTERVAL_MS,
  STATUS_POLL_MAX_INTERVAL_MS,
  statusPollRequest,
  statusPollRestMs,
} from "./statusPoll";

describe("statusPollRequest", () => {
  it("is the only status read that lets the backend answer from a kept read", () => {
    expect(statusPollRequest("/repo")).toEqual({ repoPath: "/repo", skipIfUnchanged: true });
  });
});

describe("statusPollRestMs", () => {
  it("starts at 6 s and steps through 15 s to a 30 s cap on consecutive unchanged polls", () => {
    expect(STATUS_POLL_IDLE_STEPS_MS).toEqual([6_000, 15_000, 30_000]);
    expect(statusPollRestMs({ lastDurationMs: 40 })).toBe(6_000);
    expect(statusPollRestMs({ lastDurationMs: null })).toBe(6_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedCount: 0 })).toBe(6_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedCount: 1 })).toBe(15_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedCount: 2 })).toBe(30_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedCount: 10 })).toBe(30_000);
  });

  it("ignores non-positive or non-finite unchanged counts", () => {
    for (const bad of [-3, 0, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(statusPollRestMs({ lastDurationMs: 40, unchangedCount: bad })).toBe(STATUS_POLL_INTERVAL_MS);
    }
  });

  it("rests a multiple of what the last poll cost, so the duty cycle stays under 10%", () => {
    for (const cost of [1_000, 4_000, 9_400]) {
      const rest = statusPollRestMs({ lastDurationMs: cost });
      expect(rest).toBeGreaterThanOrEqual(STATUS_POLL_COST_FACTOR * cost);
      expect(cost / (cost + rest)).toBeLessThanOrEqual(0.1);
    }
  });

  it("is bounded however slow the last poll was, and ignores a reading that is not a duration", () => {
    expect(statusPollRestMs({ lastDurationMs: 10 * 60_000 })).toBe(STATUS_POLL_MAX_INTERVAL_MS);
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, -5, 0]) {
      expect(statusPollRestMs({ lastDurationMs: bad })).toBe(STATUS_POLL_INTERVAL_MS);
    }
  });
});
