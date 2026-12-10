import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SpendBreakersSettings from "./SpendBreakersSettings.svelte";
import { matchSettings } from "../ui/settingsCatalog";
import type { SpendSummary } from "../insights/spendHud";

describe("SpendBreakersSettings", () => {
  it("renders persistent cap inputs, active waivers, and local ledger override history", () => {
    const futureUtc = new Date(Date.now() + 30 * 60_000).toISOString();
    const initialSummary: SpendSummary = {
      repo_path: "/repo",
      period_ym: "2026-12",
      pricing_source: "models.dev_baseline",
      today_cost_usd: 12.5,
      today_cost_nano_usd: 12_500_000_000,
      today_input_tokens: 100_000,
      today_output_tokens: 20_000,
      today_cache_read_tokens: 0,
      today_cache_creation_tokens: 0,
      month_cost_usd: 42.0,
      month_cost_nano_usd: 42_000_000_000,
      total_input_tokens: 100_000,
      total_output_tokens: 20_000,
      total_cache_read_tokens: 0,
      total_cache_creation_tokens: 0,
      sessions: [],
      breakers: {
        enabled: true,
        daily_cap_usd: 25,
        session_cap_usd: 5,
        active_waivers: [
          {
            id: "wvr_1",
            scope: "daily",
            expires_at_utc: futureUtc,
            reason: "release hotfix",
          },
        ],
      },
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
            id: "wvr_1",
            scope: "daily",
            expires_at_utc: futureUtc,
            reason: "release hotfix",
          },
        ],
        effective_daily_cap_usd: 25,
      },
      recent_audit_events: [
        {
          id: 7,
          ts_utc: "2026-12-10T12:00:00.000Z",
          action: "spend.breaker_waived",
          object: "wvr_1",
          detail_json: JSON.stringify({ scope: "daily", reason: "release hotfix" }),
        },
      ],
    };

    const { body } = render(SpendBreakersSettings, {
      props: { active: true, repoPath: "/repo", initialSummary },
    });

    expect(body).toContain('data-testid="spend-breakers-settings"');
    expect(body).toContain('data-testid="spend-daily-cap-input"');
    expect(body).toContain('data-testid="spend-session-cap-input"');
    expect(body).toContain('data-testid="spend-breakers-save-btn"');
    expect(body).toContain('data-testid="spend-settings-active-waivers"');
    expect(body).toContain("release hotfix");
    expect(body).toContain("Revoke waiver");
    expect(body).toContain('data-testid="spend-settings-audit-history"');
    expect(body).toContain("Waiver granted");
  });

  it("documents per-repository daily cap scoping and asynchronous CLI transcript ingestion", () => {
    const { body } = render(SpendBreakersSettings, {
      props: { active: false, repoPath: null },
    });
    expect(body).toContain('data-testid="spend-breaker-scope-note"');
    expect(body).toMatch(/scoped per\s+repository/i);
    expect(body).toContain(".devcouncil/ledger.sqlite");
    expect(body).toMatch(/asynchronously/i);
    expect(body).toMatch(/transcript/i);
  });

  it("is indexed in SETTINGS_CATALOG under agents for spend and waiver search queries", () => {
    for (const q of ["spend breakers", "waiver", "runaway"]) {
      const hit = matchSettings(q);
      expect(hit.settings, q).toContain("spend-breakers");
      expect(hit.sections, q).toContain("agents");
    }
  });
});
