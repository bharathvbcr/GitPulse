import { describe, expect, it } from "vitest";
import { formatRateLimitCountdown, formatResetClock } from "./rateLimit";

describe("rateLimit formatting helpers", () => {
  it("formats countdown durations with tabular minutes/seconds or hours/minutes", () => {
    expect(formatRateLimitCountdown(-5000)).toBe("0s");
    expect(formatRateLimitCountdown(0)).toBe("0s");
    expect(formatRateLimitCountdown(4200)).toBe("5s");
    expect(formatRateLimitCountdown(42_000)).toBe("42s");
    expect(formatRateLimitCountdown((14 * 60 + 19) * 1000)).toBe("14m 19s");
    expect(formatRateLimitCountdown((14 * 60 + 5) * 1000)).toBe("14m 05s");
    expect(formatRateLimitCountdown((3600 + 5 * 60) * 1000)).toBe("1h 05m");
  });

  it("formats epoch timestamps into non-empty clock strings", () => {
    const out = formatResetClock(1_700_000_000_000);
    expect(out.length).toBeGreaterThan(0);
  });
});
