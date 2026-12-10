import { describe, expect, it, vi } from "vitest";
import {
  computeDailySnoozeUntilUtc,
  computeLiveSpendHud,
  formatCompactTokens,
  formatUsd,
  inferContextWindowTokens,
  isDailyOverrideActive,
  nextDailyOverrideExpiryDelayMs,
  openSpendBreakersSettings,
  SPEND_BREAKERS_SETTING_ID,
  validateSpendCapInput,
  type SpendSummary,
} from "./spendHud";

describe("spendHud", () => {
  it("formats USD and compact token counts cleanly", () => {
    expect(formatUsd(0)).toBe("$0.00");
    expect(formatUsd(0.0042)).toBe("$0.0042");
    expect(formatUsd(1.234)).toBe("$1.23");
    expect(formatCompactTokens(850)).toBe("850");
    expect(formatCompactTokens(14_200)).toBe("14.2k");
    expect(formatCompactTokens(1_500_000)).toBe("1.5M");
  });

  it("computes live HUD metrics and warning badges from backend summary and run tokens", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-11",
      pricing_source: "models.dev",
      today_cost_usd: 4.5,
      today_cost_nano_usd: 4_500_000_000,
      month_cost_usd: 12.0,
      month_cost_nano_usd: 12_000_000_000,
      total_input_tokens: 120_000,
      total_output_tokens: 18_000,
      total_cache_read_tokens: 50_000,
      total_cache_creation_tokens: 10_000,
      sessions: [
        {
          session_id: "s1",
          agent_kind: "claude",
          model: "claude-sonnet-4",
          input_tokens: 120_000,
          output_tokens: 18_000,
          cache_read_tokens: 50_000,
          cache_creation_tokens: 10_000,
          cost_usd: 4.5,
          cost_nano_usd: 4_500_000_000,
          tripped: false,
        },
      ],
      breakers: {
        enabled: true,
        daily_cap_usd: 5.0,
        session_cap_usd: 2.0,
      },
      breaker_status: {
        armed: true,
        tripped: false,
        daily_tripped: false,
        tripped_sessions: [],
      },
    };

    const hud = computeLiveSpendHud({ summary });
    expect(hud.totalTokens).toBe(198_000);
    expect(hud.costUsd).toBe(4.5);
    expect(hud.contextPercent).toBe(90);
    expect(hud.alertLevel).toBe("warn");
    expect(hud.alertReason).toContain("90%");
  });

  it("flags tripped breakers immediately and infers 1M model windows", () => {
    expect(inferContextWindowTokens("gemini-2.5-pro")).toBe(1_000_000);
    const hud = computeLiveSpendHud({
      summary: {
        repo_path: "/repo",
        period_ym: "2026-11",
        pricing_source: "models.dev",
        today_cost_usd: 26,
        today_cost_nano_usd: 0,
        month_cost_usd: 26,
        month_cost_nano_usd: 0,
        total_input_tokens: 1000,
        total_output_tokens: 500,
        total_cache_read_tokens: 0,
        total_cache_creation_tokens: 0,
        sessions: [],
        breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 5 },
        breaker_status: {
          armed: true,
          tripped: true,
          daily_tripped: true,
          tripped_sessions: [],
          reason: "Daily $25.00 cap reached",
        },
      },
    });
    expect(hud.alertLevel).toBe("tripped");
    expect(hud.alertReason).toBe("Daily $25.00 cap reached");
  });

  it("validates USD cap inputs matching Rust validate_breaker_config bounds", () => {
    expect(validateSpendCapInput("", "Daily USD cap")).toEqual({ value: null, error: null });
    expect(validateSpendCapInput("   ", "Daily USD cap")).toEqual({ value: null, error: null });
    expect(validateSpendCapInput("25.5", "Daily USD cap")).toEqual({ value: 25.5, error: null });
    expect(validateSpendCapInput("100000", "Daily USD cap")).toEqual({ value: 100_000, error: null });

    for (const invalid of ["0", "-5", "100000.01", "NaN", "Infinity", "abc"]) {
      const res = validateSpendCapInput(invalid, "Daily USD cap");
      expect(res.value, invalid).toBeNull();
      expect(res.error, invalid).toContain("Daily USD cap must be greater than $0.00 and at most $100000.");
    }
  });

  it("computes UTC snooze timestamps and evaluates active daily overrides", () => {
    const now = Date.UTC(2026, 11, 10, 14, 30, 0);
    const oneHour = computeDailySnoozeUntilUtc("1h", now);
    expect(oneHour).toBe("2026-12-10T15:30:00.000Z");
    const utcDay = computeDailySnoozeUntilUtc("utc_day", now);
    expect(utcDay).toBe("2026-12-11T00:00:00.000Z");

    expect(isDailyOverrideActive({ daily_override_until_utc: oneHour }, now)).toBe(true);
    expect(isDailyOverrideActive({ daily_override_until_utc: oneHour }, now + 3_600_000)).toBe(false);
    expect(isDailyOverrideActive({}, now)).toBe(false);
    expect(isDailyOverrideActive({ daily_override_until_utc: "not-a-date" }, now)).toBe(false);

    expect(nextDailyOverrideExpiryDelayMs({ daily_override_until_utc: oneHour }, now)).toBe(3_600_250);
    expect(nextDailyOverrideExpiryDelayMs({ daily_override_until_utc: oneHour }, now + 3_600_000)).toBeNull();
    expect(nextDailyOverrideExpiryDelayMs({}, now)).toBeNull();
  });

  it("suppresses daily 80% warning while daily snooze is active and resumes warning after expiry", () => {
    const now = Date.UTC(2026, 11, 10, 14, 0, 0);
    const until = new Date(now + 60_000).toISOString();
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-12",
      today_utc: "2026-12-10",
      today_cost_usd: 22.0,
      month_cost_usd: 22.0,
      total_input_tokens: 100_000,
      total_output_tokens: 20_000,
      total_cache_read_tokens: 0,
      total_cache_creation_tokens: 0,
      sessions: [],
      breakers: {
        enabled: true,
        daily_cap_usd: 25,
        session_cap_usd: 5,
        daily_override_until_utc: until,
        waived_sessions: [],
      },
      breaker_status: {
        armed: true,
        tripped: false,
        daily_tripped: false,
        tripped_sessions: [],
      },
    };
    expect(computeLiveSpendHud({ summary, nowMs: now }).alertLevel).toBe("ok");
    expect(computeLiveSpendHud({ summary, nowMs: now + 60_001 }).alertLevel).toBe("warn");
  });

  it("dispatches waylode:open-settings targeting agents and spend-breakers", () => {
    const dispatchEvent = vi.fn();
    vi.stubGlobal("window", { dispatchEvent });
    try {
      openSpendBreakersSettings();
      expect(dispatchEvent).toHaveBeenCalledOnce();
      const event = dispatchEvent.mock.calls[0][0] as CustomEvent;
      expect(event.type).toBe("waylode:open-settings");
      expect(event.detail).toEqual({
        section: "agents",
        setting: SPEND_BREAKERS_SETTING_ID,
      });
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
