import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SpendBreakersSettings from "./SpendBreakersSettings.svelte";
import LiveSpendHud from "../LiveSpendHud.svelte";
import LiveSpendHudDrawer from "../LiveSpendHudDrawer.svelte";

describe("SpendBreakersSettings", () => {
  it("renders spend circuit breaker cap inputs, enable toggle, save button, and active overrides panel", () => {
    const { body } = render(SpendBreakersSettings, {
      props: { active: true, repoPath: "/repo" },
    });
    expect(body).toContain('data-testid="spend-breakers-settings"');
    expect(body).toContain('data-testid="spend-breakers-enabled-toggle"');
    expect(body).toContain('data-testid="spend-daily-cap-input"');
    expect(body).toContain('data-testid="spend-session-cap-input"');
    expect(body).toContain('data-testid="spend-breakers-save-btn"');
    expect(body).toContain('data-testid="spend-active-overrides"');
  });
});

describe("LiveSpendHud clickable override badge and drawer", () => {
  it("renders a clickable button with dialog popup semantics", () => {
    const { body } = render(LiveSpendHud, {
      props: { variant: "statusbar", repoPath: "/repo" },
    });
    expect(body).toContain("<button");
    expect(body).toContain('data-testid="statusbar-spend-hud"');
    expect(body).toContain('aria-haspopup="dialog"');
    expect(body).toContain('aria-expanded="false"');
  });

  it("renders LiveSpendHudDrawer with burn rate, active override countdown, quick boost presets, and Settings link", () => {
    const now = Date.UTC(2026, 11, 14, 12, 0, 0);
    const { body } = render(LiveSpendHudDrawer, {
      props: {
        variant: "statusbar",
        hud: {
          totalTokens: 120_000,
          costUsd: 6.25,
          contextPercent: 60,
          contextWindowTokens: 200_000,
          alertLevel: "tripped",
          alertReason: "Session cap reached ($6.25 / $5.00).",
          source: "combined",
        },
        effectiveDailyCap: 25,
        effectiveSessionCap: 5,
        burnRateUsdPerHour: 12.5,
        activeOverrides: [
          {
            id: "ovr-1",
            expires_at_utc: new Date(now + 15 * 60_000).toISOString(),
            extra_daily_usd: 5,
            extra_session_usd: 5,
            reason: "Finish refactor",
          },
        ],
        nowMs: now,
        onClose: () => {},
        onGrantPreset: () => {},
        onRevokeOverride: () => {},
        onOpenSettings: () => {},
      },
    });
    expect(body).toContain('data-testid="spend-hud-drawer"');
    expect(body).toContain("$12.50/hr");
    expect(body).toContain("15m 0s");
    expect(body).toContain('data-testid="spend-hud-boost-5-30m"');
    expect(body).toContain('data-testid="spend-hud-open-settings"');
    expect(body).toContain("Settings → Agents");
  });
});
