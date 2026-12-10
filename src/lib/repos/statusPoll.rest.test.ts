import { describe, expect, it } from "vitest";
import {
  STATUS_POLL_COST_FACTOR,
  STATUS_POLL_IDLE_CAP_MACOS_MS,
  STATUS_POLL_IDLE_CAP_MS,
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
  it("starts at the 6 s base interval when unchangedPolls is omitted or zero", () => {
    expect(statusPollRestMs({ lastDurationMs: 40 })).toBe(STATUS_POLL_INTERVAL_MS);
    expect(statusPollRestMs({ lastDurationMs: null })).toBe(STATUS_POLL_INTERVAL_MS);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 0 })).toBe(STATUS_POLL_INTERVAL_MS);
  });

  it("backs off progressively on unchanged polls up to 30 s on Linux/Windows", () => {
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 0, isMacOS: false })).toBe(6_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 1, isMacOS: false })).toBe(12_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 2, isMacOS: false })).toBe(24_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 3, isMacOS: false })).toBe(
      STATUS_POLL_IDLE_CAP_MS,
    );
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 20, isMacOS: false })).toBe(
      STATUS_POLL_IDLE_CAP_MS,
    );
  });

  it("backs off progressively on unchanged polls up to 60 s on macOS", () => {
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 0, isMacOS: true })).toBe(6_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 1, isMacOS: true })).toBe(12_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 2, isMacOS: true })).toBe(24_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 3, isMacOS: true })).toBe(48_000);
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 4, isMacOS: true })).toBe(
      STATUS_POLL_IDLE_CAP_MACOS_MS,
    );
    expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: 20, isMacOS: true })).toBe(
      STATUS_POLL_IDLE_CAP_MACOS_MS,
    );
  });

  it("rests a multiple of what the last poll cost, so the duty cycle stays under 10%", () => {
    for (const cost of [1_000, 4_000, 9_400]) {
      const rest = statusPollRestMs({ lastDurationMs: cost });
      expect(rest).toBeGreaterThanOrEqual(STATUS_POLL_COST_FACTOR * cost);
      expect(cost / (cost + rest)).toBeLessThanOrEqual(0.1);
    }
    // Even during idle backoff, a slow poll's cost-factor rest still wins.
    expect(statusPollRestMs({ lastDurationMs: 9_400, unchangedPolls: 2, isMacOS: false })).toBe(
      94_000,
    );
  });

  it("is bounded however slow the last poll was, and ignores a reading that is not a duration", () => {
    expect(statusPollRestMs({ lastDurationMs: 10 * 60_000 })).toBe(STATUS_POLL_MAX_INTERVAL_MS);
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, -5, 0]) {
      expect(statusPollRestMs({ lastDurationMs: bad })).toBe(STATUS_POLL_INTERVAL_MS);
      expect(statusPollRestMs({ lastDurationMs: 40, unchangedPolls: bad })).toBe(
        STATUS_POLL_INTERVAL_MS,
      );
    }
  });
});
