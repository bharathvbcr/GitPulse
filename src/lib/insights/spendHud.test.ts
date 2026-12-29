// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { MaviSummary } from "../mavi/types";
import {
  computeLiveSpendHud,
  estimateUsdFromTokens,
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
        enforce: false,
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
        breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 5, enforce: false },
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

  it("scopes the run variant to the run's own sessions and its latest-turn context", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-12",
      pricing_source: "models.dev_baseline",
      today_cost_usd: 18.75,
      today_cost_nano_usd: 18_750_000_000,
      month_cost_usd: 95.0,
      month_cost_nano_usd: 95_000_000_000,
      today_input_tokens: 900_000,
      today_output_tokens: 100_000,
      today_cache_read_tokens: 0,
      today_cache_creation_tokens: 0,
      total_input_tokens: 5_000_000,
      total_output_tokens: 500_000,
      total_cache_read_tokens: 0,
      total_cache_creation_tokens: 0,
      sessions: [
        {
          session_id: "other-busy-session",
          agent_kind: "claude",
          model: "claude-opus-4-6",
          input_tokens: 700_000,
          output_tokens: 80_000,
          cache_read_tokens: 0,
          cache_creation_tokens: 0,
          last_activity_ts: "2026-12-10T14:00:00Z",
          last_turn_context_tokens: 190_000,
          cost_usd: 16.5,
          cost_nano_usd: 16_500_000_000,
          tripped: true,
        },
        {
          session_id: "run-agent-1",
          agent_kind: "claude",
          model: "claude-sonnet-4-6",
          input_tokens: 180_000,
          output_tokens: 10_000,
          cache_read_tokens: 0,
          cache_creation_tokens: 0,
          last_activity_ts: "2026-12-10T13:55:00Z",
          // Six turns of 30k: 180k cumulative, 30k on the latest turn (15% of 200k).
          last_turn_context_tokens: 30_000,
          cost_usd: 0.69,
          cost_nano_usd: 690_000_000,
          tripped: false,
        },
      ],
      breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 10, enforce: false },
      breaker_status: {
        armed: true,
        tripped: true,
        daily_tripped: false,
        tripped_sessions: ["other-busy-session"],
        reason: "1 session(s) reached the $10.00 per-session runaway cap.",
      },
    };

    const hud = computeLiveSpendHud({
      variant: "run",
      sessionIds: ["run-agent-1", "run-terminal-1"],
      summary,
      maviSummaries: [{ id: "unrelated-mavi", cost_usd: 4.25, model: "claude-opus-4-6", phase: "working" } as MaviSummary],
      runTokens: {
        input: 60_000,
        output: 3_000,
        cacheRead: 0,
        cacheCreation: 0,
        total: 63_000,
        responses: 2,
        lastTurnContextTokens: 30_000,
      },
    });

    // The run's own row alone: not the repository's day, another session's trip, or a Mavi thread.
    expect(hud.totalTokens).toBe(190_000);
    expect(hud.costUsd).toBeCloseTo(0.69, 6);
    expect(hud.contextPercent).toBe(15);
    expect(hud.contextWindowTokens).toBe(200_000);
    expect(hud.alertLevel).toBe("ok");
    expect(hud.source).toBe("backend");

    // A trip of one of the run's own sessions is the run's.
    const tripped = computeLiveSpendHud({ variant: "run", sessionIds: ["other-busy-session"], summary });
    expect(tripped.alertLevel).toBe("tripped");
    expect(tripped.alertReason).toContain("$10.00");
  });

  it("falls back to the run's own tokens when no backend session row matches", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-12",
      pricing_source: "models.dev_baseline",
      today_cost_usd: 12.0,
      today_cost_nano_usd: 12_000_000_000,
      month_cost_usd: 40.0,
      month_cost_nano_usd: 40_000_000_000,
      today_input_tokens: 500_000,
      today_output_tokens: 50_000,
      today_cache_read_tokens: 0,
      today_cache_creation_tokens: 0,
      total_input_tokens: 2_000_000,
      total_output_tokens: 200_000,
      total_cache_read_tokens: 0,
      total_cache_creation_tokens: 0,
      sessions: [],
      breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null, enforce: false },
      breaker_status: { armed: false, tripped: false, daily_tripped: false, tripped_sessions: [] },
    };
    const runTokens = {
      input: 100_000,
      output: 10_000,
      cacheRead: 0,
      cacheCreation: 0,
      total: 110_000,
      responses: 3,
      lastTurnContextTokens: 30_000,
    };

    const hud = computeLiveSpendHud({ variant: "run", sessionIds: ["brand-new-run"], summary, runTokens });

    expect(hud.totalTokens).toBe(110_000);
    expect(hud.costUsd).toBeCloseTo(estimateUsdFromTokens(runTokens), 6);
    // The latest turn (30k of 200k), not the 100k the run has read in total.
    expect(hud.contextPercent).toBe(15);
    expect(hud.source).toBe("live_sessions");
  });

  it("pairs today's tokens with today's cost and reads context from the most recently active session", () => {
    const summary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-12",
      pricing_source: "models.dev_baseline",
      today_cost_usd: 1.5,
      today_cost_nano_usd: 1_500_000_000,
      month_cost_usd: 50.0,
      month_cost_nano_usd: 50_000_000_000,
      today_input_tokens: 50_000,
      today_output_tokens: 5_000,
      today_cache_read_tokens: 10_000,
      today_cache_creation_tokens: 0,
      total_input_tokens: 2_000_000,
      total_output_tokens: 300_000,
      total_cache_read_tokens: 400_000,
      total_cache_creation_tokens: 100_000,
      sessions: [
        {
          // Costliest, so the backend sorts it first, but its activity is older.
          session_id: "s-expensive-old",
          agent_kind: "claude",
          model: "claude-opus-4-6",
          input_tokens: 500_000,
          output_tokens: 50_000,
          cache_read_tokens: 0,
          cache_creation_tokens: 0,
          last_activity_ts: "2026-12-09T10:00:00Z",
          last_turn_context_tokens: 180_000,
          cost_usd: 48.5,
          cost_nano_usd: 48_500_000_000,
          tripped: false,
        },
        {
          session_id: "s-recent",
          agent_kind: "claude",
          model: "claude-sonnet-4-6",
          input_tokens: 50_000,
          output_tokens: 5_000,
          cache_read_tokens: 10_000,
          cache_creation_tokens: 0,
          last_activity_ts: "2026-12-10T15:00:00Z",
          last_turn_context_tokens: 40_000,
          cost_usd: 1.5,
          cost_nano_usd: 1_500_000_000,
          tripped: false,
        },
      ],
      breakers: { enabled: true, daily_cap_usd: 20, session_cap_usd: null, enforce: false },
      breaker_status: { armed: true, tripped: false, daily_tripped: false, tripped_sessions: [] },
    };

    const hud = computeLiveSpendHud({ variant: "statusbar", summary });

    // Today's 65k, not the month's 2.8M.
    expect(hud.totalTokens).toBe(65_000);
    expect(hud.costUsd).toBe(1.5);
    // s-recent's latest turn (40k of 200k), not s-expensive-old's lifetime 500k (100%).
    expect(hud.contextPercent).toBe(20);
    expect(hud.alertLevel).toBe("ok");
  });
});
