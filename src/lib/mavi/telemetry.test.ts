import { describe, expect, it } from "vitest";
import { buildContextMeter, formatBytes, formatCompactTokens, formatTurnTokens } from "./telemetry";

describe("telemetry formatting and context meter", () => {
  it("formats compact and per-turn token counts and byte sizes", () => {
    expect(formatCompactTokens(317)).toBe("317");
    expect(formatCompactTokens(53_930)).toBe("54k");
    expect(formatCompactTokens(980_000)).toBe("980k");
    expect(formatCompactTokens(1_250_000)).toBe("1.3M");

    expect(formatTurnTokens(317)).toBe("317");
    expect(formatTurnTokens(53_980)).toBe("54.0k");

    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(48 * 1024)).toBe("48 KB");
    expect(formatBytes(2.5 * 1024 * 1024)).toBe("2.5 MB");
  });

  it("computes normal, warn (amber), and danger tones around the autocompact threshold", () => {
    const low = buildContextMeter({
      used: 53_930,
      window: 980_000,
      threshold: 901_600,
      inputTokens: 6,
      cacheReadTokens: 133_980,
      cacheCreationTokens: 24_430,
      outputTokens: 317,
    });
    expect(low).not.toBeNull();
    expect(low?.label).toBe("54k / 980k (6%)");
    expect(low?.tone).toBe("normal");
    expect(low?.tooltip).toContain("Input: 6");
    expect(low?.tooltip).toContain("Cache read: 133,980");
    expect(low?.tooltip).toContain("Cache write: 24,430");
    expect(low?.tooltip).toContain("Output: 317");

    const nearThreshold = buildContextMeter({
      used: 800_000,
      window: 980_000,
      threshold: 901_600,
    });
    expect(nearThreshold?.tone).toBe("warn");

    const atThreshold = buildContextMeter({
      used: 905_000,
      window: 980_000,
      threshold: 901_600,
    });
    expect(atThreshold?.tone).toBe("danger");
  });
});
