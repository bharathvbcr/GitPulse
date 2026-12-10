import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SpendBreakersSetting from "./SpendBreakersSetting.svelte";
import type { SpendSummary } from "../insights/spendHud";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "SpendBreakersSetting.svelte"), "utf8");

function makeSummary(overrides: Partial<SpendSummary> = {}): SpendSummary {
  return {
    repo_path: "/repo",
    period_ym: "2026-12",
    pricing_source: "models.dev_baseline",
    today_cost_usd: 12.5,
    today_cost_nano_usd: 12_500_000_000,
    month_cost_usd: 42.0,
    month_cost_nano_usd: 42_000_000_000,
    total_input_tokens: 100_000,
    total_output_tokens: 20_000,
    total_cache_read_tokens: 0,
    total_cache_creation_tokens: 0,
    sessions: [
      {
        session_id: "sess-runaway",
        agent_kind: "claude",
        model: "claude-sonnet-4-6",
        input_tokens: 100_000,
        output_tokens: 20_000,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cost_usd: 6.25,
        cost_nano_usd: 6_250_000_000,
        tripped: true,
      },
    ],
    breakers: {
      enabled: true,
      daily_cap_usd: 25,
      session_cap_usd: 5,
      waived_sessions: [],
    },
    breaker_status: {
      armed: true,
      tripped: false,
      daily_tripped: false,
      tripped_sessions: [],
    },
    ...overrides,
  };
}

describe("SpendBreakersSetting", () => {
  it("renders default spend breaker controls and totals", () => {
    const { body } = render(SpendBreakersSetting, {
      props: { active: true, repoPath: "/repo", initialSummary: makeSummary() },
    });
    expect(body).toContain('data-testid="spend-breakers-card"');
    expect(body).toContain('data-testid="spend-daily-cap-input"');
    expect(body).toContain('data-testid="spend-session-cap-input"');
    expect(body).toContain('data-testid="spend-breakers-save-btn"');
    expect(body).toContain('data-testid="spend-breakers-restore-btn"');
    expect(body).toContain('data-testid="spend-snooze-1h-btn"');
    expect(body).toContain('data-testid="spend-snooze-day-btn"');
    expect(body).toContain("$12.50");
    expect(body).toContain("$42.00");
    expect(body).toContain("Armed");
  });

  it("renders tripped banner and one-click waive button for tripped sessions", () => {
    const { body } = render(SpendBreakersSetting, {
      props: {
        active: true,
        repoPath: "/repo",
        initialSummary: makeSummary({
          breaker_status: {
            armed: true,
            tripped: true,
            daily_tripped: false,
            tripped_sessions: ["sess-runaway"],
            reason: "1 session(s) reached the $5.00 per-session runaway cap.",
          },
        }),
      },
    });
    expect(body).toContain("Tripped");
    expect(body).toContain('data-testid="spend-breakers-tripped-banner"');
    expect(body).toContain('data-testid="spend-tripped-sessions"');
    expect(body).toContain('data-testid="spend-waive-session-sess-runaway"');
    expect(body).toContain("Waive session");
  });

  it("renders active daily snooze badge and waived sessions with revoke controls", () => {
    const future = new Date(Date.now() + 3_600_000).toISOString();
    const { body } = render(SpendBreakersSetting, {
      props: {
        active: true,
        repoPath: "/repo",
        initialSummary: makeSummary({
          breakers: {
            enabled: true,
            daily_cap_usd: 25,
            session_cap_usd: 5,
            daily_override_until_utc: future,
            waived_sessions: ["sess-waived-1"],
          },
        }),
      },
    });
    expect(body).toContain("Override active");
    expect(body).toContain('data-testid="spend-daily-override-badge"');
    expect(body).toContain('data-testid="spend-daily-override-clear-btn"');
    expect(body).toContain('data-testid="spend-waived-sessions"');
    expect(body).toContain('data-testid="spend-revoke-waiver-sess-waived-1"');
    expect(body).toContain('data-testid="spend-breakers-clear-overrides-btn"');
  });

  it("wires spendApi.saveBreakers, validation, and HUD refresh notifications", () => {
    expect(source).toContain("spendApi.summary(");
    expect(source).toContain("spendApi.saveBreakers(");
    expect(source).toContain("validateSpendCapInput(");
    expect(source).toContain("SPEND_BREAKERS_UPDATED_EVENT");
  });
});
