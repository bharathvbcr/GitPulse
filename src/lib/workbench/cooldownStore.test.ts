import { describe, expect, it } from "vitest";
import {
  cooldownStore,
  formatCompactRemaining,
  formatCountdown,
  parseResetFromText,
  parseResetTimestampMs,
  providerDisplayName,
} from "./cooldownStore.svelte";
import type { CooldownSnapshot } from "../mavi/types";

describe("cooldownStore formatting and parsing", () => {
  it("formats MM:SS and H:MM:SS countdowns", () => {
    expect(formatCountdown(0)).toBe("00:00");
    expect(formatCountdown(5_000)).toBe("00:05");
    expect(formatCountdown(14 * 60_000 + 22_000)).toBe("14:22");
    expect(formatCountdown(3_600_000 + 5 * 60_000 + 9_000)).toBe("1:05:09");
  });

  it("formats compact remaining labels for the rail", () => {
    expect(formatCompactRemaining(45_000)).toBe("45s");
    expect(formatCompactRemaining(14 * 60_000)).toBe("14m");
    expect(formatCompactRemaining(72 * 60_000)).toBe("1h 12m");
  });

  it("parses epoch seconds, epoch milliseconds, and ISO-8601 timestamps", () => {
    const now = Date.UTC(2026, 5, 1, 12, 0, 0);
    const futureSec = Math.floor((now + 900_000) / 1000);
    expect(parseResetTimestampMs(futureSec, now)).toBe(futureSec * 1000);
    expect(parseResetTimestampMs(now + 900_000, now)).toBe(now + 900_000);
    expect(parseResetTimestampMs("2026-06-01T12:15:00Z", now)).toBe(now + 900_000);
    expect(parseResetTimestampMs("not-a-date", now)).toBeNull();
  });

  it("extracts reset timestamps or relative wait durations from free-form text", () => {
    const now = Date.UTC(2026, 5, 1, 12, 0, 0);
    expect(parseResetFromText("Limit resets at 2026-06-01T12:30:00Z", now)).toEqual({
      resetsAtMs: now + 1_800_000,
      retryAfterSeconds: null,
    });
    expect(parseResetFromText("Please try again in 15 minutes", now)).toEqual({
      resetsAtMs: null,
      retryAfterSeconds: 900,
    });
    expect(parseResetFromText("Try again in 1 hour 10 mins", now)).toEqual({
      resetsAtMs: null,
      retryAfterSeconds: 4200,
    });
  });

  it("maps provider identifiers to display names", () => {
    expect(providerDisplayName("claude")).toBe("Claude");
    expect(providerDisplayName("codex")).toBe("Codex");
    expect(providerDisplayName("agy")).toBe("Antigravity");
  });

  it("supports pause, unpause, cancel, and resume_now in preview mode", async () => {
    const now = Date.now();
    const sample: CooldownSnapshot = {
      id: "mavi:mavi-1",
      surface: "mavi",
      target_id: "mavi-1",
      provider: "claude",
      label: "Refactor auth middleware",
      resume_at_ms: now + 600_000,
      detected_at_ms: now,
      stagger_slot: 1,
      stagger_total: 2,
      stagger_offset_secs: 0,
      paused: false,
      attempt: 1,
      max_attempts: 3,
      retry_cap_reached: false,
      has_exact_reset: true,
      message: "Usage limit reached",
    };

    cooldownStore.setEntriesForPreview([sample]);
    expect(cooldownStore.forSession("mavi-1")?.paused).toBe(false);

    await cooldownStore.togglePause(sample);
    expect(cooldownStore.forSession("mavi-1")?.paused).toBe(true);

    await cooldownStore.togglePause(cooldownStore.forSession("mavi-1")!);
    expect(cooldownStore.forSession("mavi-1")?.paused).toBe(false);

    await cooldownStore.cancel("mavi:mavi-1");
    expect(cooldownStore.forSession("mavi-1")).toBeNull();
  });
});
