import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));
vi.mock("../platform", () => ({ isTauri: () => true }));

import { spendStore } from "./spendStore.svelte";
import type { SpendSummary } from "./spendHud";

function makeSummary(overrides: Partial<SpendSummary> = {}): SpendSummary {
  return {
    repo_path: "/repo",
    period_ym: "2026-11",
    pricing_source: "manvi_embedded",
    today_cost_usd: 1.25,
    today_cost_nano_usd: 1_250_000_000,
    month_cost_usd: 5.5,
    month_cost_nano_usd: 5_500_000_000,
    today_input_tokens: 10_000,
    today_output_tokens: 2_000,
    today_cache_read_tokens: 5_000,
    today_cache_creation_tokens: 1_000,
    month_input_tokens: 50_000,
    month_output_tokens: 10_000,
    month_cache_read_tokens: 20_000,
    month_cache_creation_tokens: 5_000,
    total_input_tokens: 50_000,
    total_output_tokens: 10_000,
    total_cache_read_tokens: 20_000,
    total_cache_creation_tokens: 5_000,
    sessions: [],
    worktrees: [
      {
        worktree_path: "/repo/.gitpulse/wt-a",
        model: "claude-sonnet-4-6",
        input_tokens: 8_000,
        output_tokens: 1_500,
        cache_read_tokens: 4_000,
        cache_creation_tokens: 500,
        cost_usd: 0.42,
        cost_nano_usd: 420_000_000,
        responses: 3,
      },
    ],
    breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null },
    breaker_status: {
      armed: false,
      tripped: false,
      daily_tripped: false,
      tripped_sessions: [],
    },
    ...overrides,
  };
}

describe("spendStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    spendStore.reset();
  });

  it("refreshes summary for a repo and exposes worktree spend lookup", async () => {
    invoke.mockResolvedValueOnce(makeSummary());
    const result = await spendStore.refresh("/repo");
    expect(result?.today_cost_usd).toBe(1.25);
    expect(spendStore.summary?.pricing_source).toBe("manvi_embedded");
    expect(spendStore.spendForWorktree("/repo/.gitpulse/wt-a")?.cost_usd).toBe(0.42);
    expect(spendStore.spendForWorktree("/repo/.gitpulse/wt-missing")).toBeNull();
  });

  it("calls cmd_spend_pricing_refresh and re-fetches summary when a repo is active", async () => {
    invoke
      .mockResolvedValueOnce(makeSummary())
      .mockResolvedValueOnce({
        pricing_source: "models.dev_cache",
        model_count: 32,
        updated_at_ms: 1763208000000,
      })
      .mockResolvedValueOnce(makeSummary({ pricing_source: "models.dev_cache" }));

    await spendStore.refresh("/repo");
    const refreshRes = await spendStore.refreshPricing();
    expect(refreshRes?.model_count).toBe(32);
    expect(spendStore.summary?.pricing_source).toBe("models.dev_cache");
    expect(spendStore.pricingNotice).toBe("Updated 32 models");
    expect(invoke).toHaveBeenNthCalledWith(2, "cmd_spend_pricing_refresh", { sourceUrl: null });
  });

  it("switches active scope between today, month, and run", () => {
    expect(spendStore.scope).toBe("today");
    spendStore.setScope("month");
    expect(spendStore.scope).toBe("month");
    spendStore.setScope("run");
    expect(spendStore.scope).toBe("run");
  });
});
