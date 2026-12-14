import { describe, expect, it } from "vitest";
import {
  computeLiveSpendHud,
  formatCompactTokens,
  formatUsd,
  inferContextWindowTokens,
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

  it("computes live HUD metrics and warning badges from backend summary and single-turn context fill", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-11",
      pricing_source: "manvi_embedded",
      today_cost_usd: 4.5,
      today_cost_nano_usd: 4_500_000_000,
      month_cost_usd: 12.0,
      month_cost_nano_usd: 12_000_000_000,
      today_input_tokens: 120_000,
      today_output_tokens: 18_000,
      today_cache_read_tokens: 50_000,
      today_cache_creation_tokens: 10_000,
      month_input_tokens: 400_000,
      month_output_tokens: 60_000,
      month_cache_read_tokens: 200_000,
      month_cache_creation_tokens: 40_000,
      total_input_tokens: 400_000,
      total_output_tokens: 60_000,
      total_cache_read_tokens: 200_000,
      total_cache_creation_tokens: 40_000,
      sessions: [
        {
          session_id: "s1",
          agent_kind: "claude",
          model: "claude-sonnet-4",
          input_tokens: 400_000,
          output_tokens: 60_000,
          cache_read_tokens: 200_000,
          cache_creation_tokens: 40_000,
          last_turn_prompt_tokens: 180_000,
          cost_usd: 12.0,
          cost_nano_usd: 12_000_000_000,
          tripped: false,
        },
      ],
      worktrees: [],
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

    const todayHud = computeLiveSpendHud({ summary, scope: "today" });
    expect(todayHud.scope).toBe("today");
    expect(todayHud.totalTokens).toBe(198_000);
    expect(todayHud.costUsd).toBe(4.5);
    // Uses last_turn_prompt_tokens (180k / 200k = 90%) instead of cumulative 640k (which would saturate to 100%).
    expect(todayHud.contextPercent).toBe(90);
    expect(todayHud.alertLevel).toBe("warn");
    expect(todayHud.alertReason).toContain("90%");

    const monthHud = computeLiveSpendHud({ summary, scope: "month" });
    expect(monthHud.scope).toBe("month");
    expect(monthHud.totalTokens).toBe(700_000);
    expect(monthHud.costUsd).toBe(12.0);
    expect(monthHud.contextPercent).toBe(90);
  });

  it("flags tripped breakers immediately and infers 1M model windows", () => {
    expect(inferContextWindowTokens("gemini-2.5-pro")).toBe(1_000_000);
    const hud = computeLiveSpendHud({
      summary: {
        repo_path: "/repo",
        period_ym: "2026-11",
        pricing_source: "manvi_embedded",
        today_cost_usd: 26,
        today_cost_nano_usd: 26_000_000_000,
        month_cost_usd: 26,
        month_cost_nano_usd: 26_000_000_000,
        today_input_tokens: 1000,
        today_output_tokens: 500,
        today_cache_read_tokens: 0,
        today_cache_creation_tokens: 0,
        month_input_tokens: 1000,
        month_output_tokens: 500,
        month_cache_read_tokens: 0,
        month_cache_creation_tokens: 0,
        total_input_tokens: 1000,
        total_output_tokens: 500,
        total_cache_read_tokens: 0,
        total_cache_creation_tokens: 0,
        sessions: [],
        worktrees: [],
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

  it("never synthesizes fallback USD estimates when only raw runTokens are provided", () => {
    const hud = computeLiveSpendHud({
      runTokens: {
        input: 50_000,
        output: 10_000,
        cacheRead: 0,
        cacheCreation: 0,
        total: 60_000,
        responses: 2,
      },
      model: "claude-sonnet-4",
    });
    expect(hud.scope).toBe("run");
    expect(hud.totalTokens).toBe(60_000);
    expect(hud.costUsd).toBe(0);
    expect(hud.contextPercent).toBe(25);
  });
});
