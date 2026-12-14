import { describe, expect, it } from "vitest";
import {
  buildTimedOverrideLease,
  computeBurnRateUsdPerHour,
  computeLiveSpendHud,
  formatCompactTokens,
  formatRemainingTime,
  formatUsd,
  getActiveOverrides,
  inferContextWindowTokens,
  SPEND_BOOST_PRESETS,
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

  it("filters active timed overrides, formats countdowns, and builds preset leases", () => {
    const now = Date.UTC(2026, 11, 14, 12, 0, 0);
    const activeLease = buildTimedOverrideLease({
      extraDailyUsd: 5,
      extraSessionUsd: 5,
      durationMinutes: 30,
      sessionId: "sess-1",
      reason: "HUD boost",
      nowMs: now,
    });
    const expiredLease = {
      ...activeLease,
      id: "ovr-expired",
      expires_at_utc: new Date(now - 10_000).toISOString(),
    };

    expect(SPEND_BOOST_PRESETS.length).toBeGreaterThanOrEqual(3);
    expect(getActiveOverrides([activeLease, expiredLease], now)).toEqual([activeLease]);
    expect(formatRemainingTime(activeLease.expires_at_utc, now)).toBe("30m 0s");
    expect(formatRemainingTime(expiredLease.expires_at_utc, now)).toBeNull();
    expect(activeLease.session_id).toBe("sess-1");
  });

  it("computes live burn rate in USD/hr from active Mavi sessions", () => {
    const now = Date.UTC(2026, 11, 14, 12, 30, 0);
    const rate = computeBurnRateUsdPerHour(
      [
        {
          id: "m1",
          backend: "claude",
          target: { kind: "local", root: "/repo" },
          mode: "edit",
          model: "claude-sonnet-4-6",
          phase: "working",
          conversation_id: null,
          pending: 0,
          turns: 2,
          cost_usd: 2.5,
          touched: [],
          background_tasks: 0,
          started_at_ms: now - 30 * 60_000,
          last_activity_ms: now,
          exit: null,
          exit_ok: false,
          last_turn: null,
        },
      ],
      now,
    );
    expect(rate).toBeCloseTo(5.0, 4);
  });
});
