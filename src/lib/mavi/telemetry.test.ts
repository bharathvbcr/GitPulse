import { describe, expect, it } from "vitest";
import {
  contextUsageRatio,
  formatCompactTokens,
  formatContextHeader,
  isHighContext,
  isRateLimited,
  isRateLimitWarning,
  railTelemetryBadge,
} from "./telemetry";

describe("mavi telemetry helpers", () => {
  it("computes context usage ratio safely using autocompact threshold or context window", () => {
    expect(contextUsageRatio(null)).toBeNull();
    expect(contextUsageRatio({ used_tokens: 1000, context_window: null })).toBeNull();
    expect(contextUsageRatio({ used_tokens: 1000, context_window: 0 })).toBeNull();
    expect(contextUsageRatio({ used_tokens: 50_000, context_window: 200_000 })).toBeCloseTo(0.25);
    expect(contextUsageRatio({ used_tokens: 250_000, context_window: 200_000 })).toBeCloseTo(1.25);
    expect(contextUsageRatio({ used_tokens: 80_000, context_window: 200_000, autocompact_threshold: 160_000 })).toBeCloseTo(0.5);
  });

  it("detects high context via >=80% autocompact threshold or >=75% context window", () => {
    expect(isHighContext(null)).toBe(false);
    expect(isHighContext({ used_tokens: 100_000, context_window: 200_000 })).toBe(false);
    expect(isHighContext({ used_tokens: 150_000, context_window: 200_000 })).toBe(true);
    expect(isHighContext({ used_tokens: 96_000, context_window: 200_000, autocompact_threshold: 120_000 })).toBe(true);
    expect(isHighContext({ used_tokens: 90_000, context_window: 200_000, autocompact_threshold: 120_000 })).toBe(false);
  });

  it("classifies rate-limit statuses cleanly", () => {
    expect(isRateLimited(null)).toBe(false);
    expect(isRateLimited({ rate_limit_status: "allowed" })).toBe(false);
    expect(isRateLimited({ rate_limit_status: "allowed_warning" })).toBe(true);
    expect(isRateLimitWarning({ rate_limit_status: "allowed_warning" })).toBe(true);
    expect(isRateLimited({ rate_limit_status: "rejected" })).toBe(true);
    expect(isRateLimitWarning({ rate_limit_status: "rejected" })).toBe(false);
  });

  it("formats compact token counts", () => {
    expect(formatCompactTokens(0)).toBe("0");
    expect(formatCompactTokens(850)).toBe("850");
    expect(formatCompactTokens(1_500)).toBe("1.5k");
    expect(formatCompactTokens(12_500)).toBe("13k");
    expect(formatCompactTokens(150_000)).toBe("150k");
    expect(formatCompactTokens(1_250_000)).toBe("1.3M");
  });

  it("prioritizes rate-limit warnings over high-context badges and hides badge when normal", () => {
    expect(railTelemetryBadge(null)).toBeNull();
    expect(railTelemetryBadge({ used_tokens: 100_000, context_window: 200_000 })).toBeNull();
    expect(railTelemetryBadge({ used_tokens: 170_000, context_window: 200_000 })).toEqual({
      label: "85% ctx",
      tone: "warn",
      title: "Context usage: 170k / 200k tokens (85%)",
    });
    expect(railTelemetryBadge({ used_tokens: 170_000, context_window: 200_000, rate_limit_status: "allowed_warning" })).toMatchObject({
      label: "85% · Limit",
      tone: "warn",
    });
    expect(railTelemetryBadge({ rate_limit_status: "allowed_warning" })).toMatchObject({
      label: "Limit warn",
      tone: "warn",
    });
    expect(railTelemetryBadge({ rate_limit_status: "rejected" })).toMatchObject({
      label: "Rate limited",
      tone: "danger",
    });
  });

  it("formats context header strings", () => {
    expect(formatContextHeader(null)).toBeNull();
    expect(formatContextHeader({ used_tokens: 45_000, context_window: 200_000 })).toBe("45k / 200k (23%)");
    expect(formatContextHeader({ used_tokens: 45_000 })).toBe("45k tok");
  });
});
