import { afterEach, describe, expect, it, vi } from "vitest";
import {
  computeLiveSpendHud,
  estimateUsdFromTokens,
  formatCompactTokens,
  formatUsd,
  inferContextWindowTokens,
  startSpendPolling,
  type SpendSummary,
} from "./spendHud";
import type { MaviSummary } from "../mavi/types";

function makeMavi(overrides: Partial<MaviSummary>): MaviSummary {
  return {
    id: "m1",
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "edit",
    model: "claude-sonnet-4",
    phase: "working",
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 0,
    last_activity_ms: 0,
    exit: null,
    exit_ok: false,
    last_turn: null,
    ...overrides,
  };
}

describe("spendHud", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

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

  it("scopes variant='run' strictly to matched sessionIds and computes latest-turn context", () => {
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
          // 6 turns of 30k tokens each = 180k cumulative, 30k latest turn -> 15% of 200k
          last_turn_context_tokens: 30_000,
          cost_usd: 0.69,
          cost_nano_usd: 690_000_000,
          tripped: false,
        },
      ],
      breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 10 },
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
      maviSummaries: [makeMavi({ id: "unrelated-mavi", cost_usd: 4.25 })],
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

    // Uses uncapped backend row for run-agent-1 only, excluding repo-wide and Mavi spend.
    expect(hud.totalTokens).toBe(190_000);
    expect(hud.costUsd).toBeCloseTo(0.69, 6);
    expect(hud.contextPercent).toBe(15);
    expect(hud.alertLevel).toBe("ok");
    expect(hud.source).toBe("backend");
  });

  it("falls back to runTokens with model-aware pricing when no backend session row matches", () => {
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
      breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null },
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
    const hud = computeLiveSpendHud({
      variant: "run",
      sessionIds: ["brand-new-run"],
      summary,
      maviSummaries: [makeMavi({ id: "m-other", cost_usd: 9.0 })],
      runTokens,
      model: "claude-opus-4-6",
    });

    // Opus pricing: 100k * $15/M + 10k * $75/M = $1.50 + $0.75 = $2.25
    expect(estimateUsdFromTokens(runTokens, "claude-opus-4-6")).toBeCloseTo(2.25, 6);
    expect(hud.totalTokens).toBe(110_000);
    expect(hud.costUsd).toBeCloseTo(2.25, 6);
    expect(hud.contextPercent).toBe(15);
    expect(hud.source).toBe("live_sessions");
  });

  it("pairs today-only tokens with today_cost_usd, picks latest by last_activity_ts, and deduplicates Mavi", () => {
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
          // Higher cost (sorted first by backend), but older activity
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
          // Lower cost, but most recently active
          session_id: "mavi-counted",
          agent_kind: "mavi",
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
      breakers: { enabled: true, daily_cap_usd: 20, session_cap_usd: null },
      breaker_status: { armed: true, tripped: false, daily_tripped: false, tripped_sessions: [] },
    };

    const hud = computeLiveSpendHud({
      variant: "statusbar",
      summary,
      maviSummaries: [
        makeMavi({ id: "mavi-counted", cost_usd: 1.5 }),
        makeMavi({ id: "mavi-uncounted", cost_usd: 0.75 }),
      ],
    });

    // Today-only tokens (65k), not month-to-date (2.8M).
    expect(hud.totalTokens).toBe(65_000);
    // today_cost_usd ($1.50) + uncounted Mavi ($0.75); already-counted mavi-counted is excluded.
    expect(hud.costUsd).toBeCloseTo(2.25, 6);
    // Latest session by last_activity_ts is mavi-counted (40k / 200k = 20%), not s-expensive-old (90%).
    expect(hud.contextPercent).toBe(20);
    expect(hud.source).toBe("combined");
  });

  it("polls while active and visible, skips when hidden, and cleans up on teardown", () => {
    vi.useFakeTimers();
    const onRefresh = vi.fn();
    let hidden = false;
    let triggerVisibility: (() => void) | null = null;
    const removeListener = vi.fn();

    // Disabled poller does nothing.
    const stopDisabled = startSpendPolling({ enabled: false, intervalMs: 10_000, onRefresh });
    vi.advanceTimersByTime(30_000);
    expect(onRefresh).not.toHaveBeenCalled();
    stopDisabled();

    // Active poller fetches immediately, polls every 10s, skips while hidden, refreshes on visible, and stops cleanly.
    const stop = startSpendPolling({
      enabled: true,
      intervalMs: 10_000,
      onRefresh,
      isHidden: () => hidden,
      addVisibilityListener: (cb) => {
        triggerVisibility = cb;
        return removeListener;
      },
    });
    expect(onRefresh).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(10_000);
    expect(onRefresh).toHaveBeenCalledTimes(2);

    hidden = true;
    vi.advanceTimersByTime(20_000);
    expect(onRefresh).toHaveBeenCalledTimes(2);

    hidden = false;
    triggerVisibility?.();
    expect(onRefresh).toHaveBeenCalledTimes(3);

    stop();
    expect(removeListener).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(30_000);
    expect(onRefresh).toHaveBeenCalledTimes(3);
  });
});
