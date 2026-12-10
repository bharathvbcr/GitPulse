import { describe, expect, it } from "vitest";
import {
  computeLiveSpendHud,
  formatCompactTokens,
  formatRemainingWaiver,
  formatUsd,
  inferContextWindowTokens,
  validateCapUsdInput,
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

  it("surfaces waived state with soonest waiver expiry and validates cap bounds", () => {
    const hud = computeLiveSpendHud({
      summary: {
        repo_path: "/repo",
        period_ym: "2026-12",
        pricing_source: "models.dev_baseline",
        today_cost_usd: 26,
        today_cost_nano_usd: 26_000_000_000,
        month_cost_usd: 26,
        month_cost_nano_usd: 26_000_000_000,
        total_input_tokens: 1000,
        total_output_tokens: 500,
        total_cache_read_tokens: 0,
        total_cache_creation_tokens: 0,
        sessions: [],
        breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 5 },
        breaker_status: {
          armed: true,
          tripped: false,
          daily_tripped: false,
          tripped_sessions: [],
          waived: true,
          daily_waived: true,
          waived_sessions: [],
          active_waivers: [
            {
              id: "wvr_late",
              scope: "daily",
              expires_at_utc: "2026-12-10T18:00:00.000Z",
            },
            {
              id: "wvr_soon",
              scope: "daily",
              expires_at_utc: "2026-12-10T15:30:00.000Z",
              reason: "finish migration",
            },
          ],
          reason: "2 temporary spend waivers active.",
        },
      },
    });
    expect(hud.alertLevel).toBe("waived");
    expect(hud.activeWaiverCount).toBe(2);
    expect(hud.soonestWaiverExpiryUtc).toBe("2026-12-10T15:30:00.000Z");

    const nowMs = Date.parse("2026-12-10T15:00:00.000Z");
    expect(formatRemainingWaiver("2026-12-10T15:30:00.000Z", nowMs)).toBe("30m left");
    expect(formatRemainingWaiver("2026-12-10T16:15:00.000Z", nowMs)).toBe("1h 15m left");
    expect(formatRemainingWaiver("2026-12-10T14:59:00.000Z", nowMs)).toBe("expired");

    expect(validateCapUsdInput("")).toEqual({ value: null, error: null });
    expect(validateCapUsdInput("25.50")).toEqual({ value: 25.5, error: null });
    expect(validateCapUsdInput("0").error).toContain("$0.01");
    expect(validateCapUsdInput("-1").error).toContain("$0.01");
    expect(validateCapUsdInput("200000").error).toContain("$100,000");
  });
});
