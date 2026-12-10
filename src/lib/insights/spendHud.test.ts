import { describe, expect, it } from "vitest";
import {
  computeLiveSpendHud,
  computeRunSpendBadge,
  formatCompactTokens,
  formatRemainingWaiver,
  formatUsd,
  inferContextWindowTokens,
  type RunSpendSummary,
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

  it("computes repo-wide live HUD metrics using today-only tokens and latest-session turn context", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-11",
      pricing_source: "models.dev",
      today_cost_usd: 4.5,
      today_cost_nano_usd: 4_500_000_000,
      today_input_tokens: 120_000,
      today_output_tokens: 18_000,
      today_cache_read_tokens: 50_000,
      today_cache_creation_tokens: 10_000,
      month_cost_usd: 12.0,
      month_cost_nano_usd: 12_000_000_000,
      total_input_tokens: 900_000,
      total_output_tokens: 120_000,
      total_cache_read_tokens: 400_000,
      total_cache_creation_tokens: 80_000,
      sessions: [
        {
          session_id: "s-older-expensive",
          agent_kind: "claude",
          model: "claude-opus-4-6",
          input_tokens: 600_000,
          output_tokens: 80_000,
          cache_read_tokens: 200_000,
          cache_creation_tokens: 40_000,
          cost_usd: 9.0,
          cost_nano_usd: 9_000_000_000,
          tripped: false,
          last_activity_ts: "2026-11-10T10:00:00.000Z",
          last_turn_context_tokens: 40_000,
        },
        {
          session_id: "s-latest",
          agent_kind: "claude",
          model: "claude-sonnet-4",
          input_tokens: 120_000,
          output_tokens: 18_000,
          cache_read_tokens: 50_000,
          cache_creation_tokens: 10_000,
          cost_usd: 4.5,
          cost_nano_usd: 4_500_000_000,
          tripped: false,
          last_activity_ts: "2026-11-15T14:30:00.000Z",
          last_turn_context_tokens: 180_000,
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
    // Paired with today_cost_usd, NOT month-wide total_*_tokens.
    expect(hud.totalTokens).toBe(198_000);
    expect(hud.costUsd).toBe(4.5);
    // Uses s-latest (by last_activity_ts) and its last_turn_context_tokens (180k / 200k = 90%).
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
        today_input_tokens: 1000,
        today_output_tokens: 500,
        today_cache_read_tokens: 0,
        today_cache_creation_tokens: 0,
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

  it("projects single-run spend badge from RunSpendSummary without cross-session bleed", () => {
    const run: RunSpendSummary = {
      session_ids: ["run-1", "pty-1"],
      model: "claude-sonnet-4-6",
      pricing_source: "models.dev_baseline",
      input_tokens: 100_000,
      output_tokens: 20_000,
      cache_read_tokens: 60_000,
      cache_creation_tokens: 10_000,
      responses: 4,
      cost_usd: 0.6555,
      cost_nano_usd: 655_500_000,
      last_turn_context_tokens: 170_000,
      session_cap_usd: 5.0,
      session_tripped: false,
    };

    const badge = computeRunSpendBadge(run);
    expect(badge.totalTokens).toBe(190_000);
    expect(badge.costUsd).toBe(0.6555);
    expect(badge.model).toBe("claude-sonnet-4-6");
    expect(badge.contextPercent).toBe(85);
    expect(badge.alertLevel).toBe("warn");
    expect(badge.alertReason).toContain("85%");

    const tripped = computeRunSpendBadge({
      ...run,
      cost_usd: 5.2,
      cost_nano_usd: 5_200_000_000,
      session_tripped: true,
    });
    expect(tripped.alertLevel).toBe("tripped");
    expect(tripped.alertReason).toContain("$5.20");
  });

  it("surfaces waived state with soonest waiver expiry and validates cap bounds", () => {
    const hud = computeLiveSpendHud({
      summary: {
        repo_path: "/repo",
        period_ym: "2026-12",
        pricing_source: "models.dev_baseline",
        today_cost_usd: 26,
        today_cost_nano_usd: 26_000_000_000,
        today_input_tokens: 1000,
        today_output_tokens: 500,
        today_cache_read_tokens: 0,
        today_cache_creation_tokens: 0,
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
