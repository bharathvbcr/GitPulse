import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LiveSpendHud from "./LiveSpendHud.svelte";
import type { SpendSummary } from "../insights/spendHud";

const hudSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "LiveSpendHud.svelte"),
  "utf8",
);
const popoverSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "LiveSpendPopover.svelte"),
  "utf8",
);

function sampleSummary(overrides: Partial<SpendSummary> = {}): SpendSummary {
  return {
    repo_path: "/repo",
    period_ym: "2026-12",
    pricing_source: "models.dev_baseline",
    today_cost_usd: 6.25,
    today_cost_nano_usd: 6_250_000_000,
    today_input_tokens: 150_000,
    today_output_tokens: 30_000,
    today_cache_read_tokens: 0,
    today_cache_creation_tokens: 0,
    month_cost_usd: 18.4,
    month_cost_nano_usd: 18_400_000_000,
    total_input_tokens: 150_000,
    total_output_tokens: 30_000,
    total_cache_read_tokens: 0,
    total_cache_creation_tokens: 0,
    sessions: [
      {
        session_id: "sess-1",
        agent_kind: "claude",
        model: "claude-sonnet-4-6",
        input_tokens: 150_000,
        output_tokens: 30_000,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cost_usd: 6.25,
        cost_nano_usd: 6_250_000_000,
        tripped: true,
        last_activity_ts: "2026-12-10T12:00:00Z",
        last_turn_context_tokens: 0,
      },
    ],
    breakers: {
      enabled: true,
      daily_cap_usd: 25,
      session_cap_usd: 5,
      active_waivers: [],
    },
    breaker_status: {
      armed: true,
      tripped: true,
      daily_tripped: false,
      tripped_sessions: ["sess-1"],
      reason: "1 session(s) reached the $5.00 per-session runaway cap.",
      waived: false,
      daily_waived: false,
      waived_sessions: [],
      active_waivers: [],
      effective_daily_cap_usd: 25,
    },
    recent_audit_events: [],
    ...overrides,
  };
}

describe("LiveSpendHud", () => {
  it("renders an interactive button with variant testids and CAP badge when tripped", () => {
    for (const [variant, expectedTestId] of [
      ["statusbar", "statusbar-spend-hud"],
      ["terminal", "terminal-spend-hud"],
    ] as const) {
      const { body } = render(LiveSpendHud, {
        props: { variant, repoPath: "/repo", initialSummary: sampleSummary() },
      });
      expect(body).toContain("<button");
      expect(body).toContain(`data-testid="${expectedTestId}"`);
      expect(body).toContain('aria-haspopup="dialog"');
      expect(body).toContain('data-tone="danger"');
      expect(body).toContain(">CAP<");
    }
  });

  it("renders distinct WAIVED badge state when an active waiver is present", () => {
    const futureUtc = new Date(Date.now() + 45 * 60_000).toISOString();
    const { body } = render(LiveSpendHud, {
      props: {
        variant: "statusbar",
        repoPath: "/repo",
        initialSummary: sampleSummary({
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
                id: "wvr_active_1",
                scope: "daily",
                expires_at_utc: futureUtc,
                reason: "finishing refactor",
              },
            ],
            effective_daily_cap_usd: 25,
          },
        }),
      },
    });
    expect(body).toContain('data-tone="info"');
    expect(body).toContain(">WAIVED<");
    expect(body).not.toContain(">CAP<");
  });

  it("uses LAYERS.MENU, portal, popover exit, cross-HUD sync event, and Settings navigation", () => {
    expect(hudSource).toContain("SPEND_BREAKERS_CHANGED_EVENT");
    expect(hudSource).toContain('import("./LiveSpendPopover.svelte")');
    expect(popoverSource).toContain("LAYERS.MENU");
    expect(popoverSource).toContain('use:portal={"body"}');
    expect(popoverSource).toContain("use:popover={popoverConfig}");
    expect(popoverSource).toContain("out:popoverExit");
    expect(popoverSource).toContain("notifySpendBreakersChanged");
    expect(popoverSource).toContain(
      'new CustomEvent("waylode:open-settings", { detail: { section: "agents" } })',
    );
    expect(popoverSource).toContain("Snooze 30m");
    expect(popoverSource).toContain("Snooze 1h");
    expect(popoverSource).toContain("Rest of day");
    expect(popoverSource).toContain("+$10 today");
    expect(popoverSource).toContain("Revoke waiver");
  });
});
