import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LiveSpendHudPopover from "./LiveSpendHudPopover.svelte";
import { computeLiveSpendHud } from "../insights/spendHud";

describe("LiveSpendHudPopover", () => {
  it("renders Today / MTD / Run scope switcher and opt-in Refresh pricing button", () => {
    const hud = computeLiveSpendHud({
      summary: {
        repo_path: "/repo",
        period_ym: "2026-11",
        pricing_source: "manvi_embedded",
        today_cost_usd: 1.25,
        today_cost_nano_usd: 1_250_000_000,
        month_cost_usd: 4.5,
        month_cost_nano_usd: 4_500_000_000,
        today_input_tokens: 10_000,
        today_output_tokens: 2_000,
        today_cache_read_tokens: 4_000,
        today_cache_creation_tokens: 1_000,
        month_input_tokens: 40_000,
        month_output_tokens: 8_000,
        month_cache_read_tokens: 16_000,
        month_cache_creation_tokens: 4_000,
        total_input_tokens: 40_000,
        total_output_tokens: 8_000,
        total_cache_read_tokens: 16_000,
        total_cache_creation_tokens: 4_000,
        sessions: [
          {
            session_id: "s1",
            agent_kind: "claude",
            model: "claude-sonnet-4-6",
            input_tokens: 40_000,
            output_tokens: 8_000,
            cache_read_tokens: 16_000,
            cache_creation_tokens: 4_000,
            last_turn_prompt_tokens: 15_000,
            cost_usd: 4.5,
            cost_nano_usd: 4_500_000_000,
            tripped: false,
          },
        ],
        worktrees: [],
        breakers: { enabled: false, daily_cap_usd: null, session_cap_usd: null },
        breaker_status: {
          armed: false,
          tripped: false,
          daily_tripped: false,
          tripped_sessions: [],
        },
      },
      scope: "today",
    });

    const { body } = render(LiveSpendHudPopover, {
      props: {
        hud,
        effectiveScope: "today",
        scopeLabel: "Today",
        onSelectScope: () => {},
      },
    });

    expect(body).toContain('data-testid="spend-hud-popover"');
    expect(body).toContain('data-testid="spend-scope-today"');
    expect(body).toContain('data-testid="spend-scope-month"');
    expect(body).toContain('data-testid="spend-scope-run"');
    expect(body).toContain('data-testid="spend-refresh-pricing-btn"');
    expect(body).toContain("Refresh pricing");
    expect(body).toContain("$1.25");
    expect(body).toContain("claude-sonnet-4-6");
    expect(body).toContain("Manvi offline");
  });
});
