// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { SETTINGS_CATALOG } from "../ui/settingsCatalog";
import { SETTINGS_GROUPS } from "../ui/settingsGroups";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const { default: SpendBreakerSettings } = await import("./SpendBreakerSettings.svelte");
const { parseOptionalUsd, spendApi, SPEND_BREAKERS_UPDATED_EVENT } = await import("../insights/spendHud");

describe("SpendBreakerSettings", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders spend circuit breaker toggle, daily/session cap inputs, and save action", () => {
    const body = render(SpendBreakerSettings, {
      props: { active: true, repoPath: "/tmp/demo-repo" },
    }).body;
    expect(body).toContain('data-testid="spend-breaker-settings"');
    expect(body).toContain("Spend circuit breakers");
    expect(body).toContain('data-testid="spend-daily-cap-input"');
    expect(body).toContain('data-testid="spend-session-cap-input"');
    expect(body).toContain('data-testid="spend-breakers-save"');
  });

  it("does not claim the caps block anything, because nothing enforces them yet", () => {
    const body = render(SpendBreakerSettings, {
      props: { active: true, repoPath: "/tmp/demo-repo" },
    }).body;
    expect(body).toContain("Nothing is blocked.");
    expect(body).not.toMatch(/refuse|fail-closed/i);
  });

  it("keeps saving disabled until the stored caps have been read", () => {
    const body = render(SpendBreakerSettings, { props: { active: true, repoPath: null } }).body;
    expect(body).toContain('data-testid="spend-breakers-no-repo"');
    expect(body).toMatch(/<button[^>]*data-testid="spend-breakers-save"[^>]*disabled|<button[^>]*disabled[^>]*data-testid="spend-breakers-save"/);
  });

  it("is canonically registered in SettingsModal agents section, SETTINGS_CATALOG, and SETTINGS_GROUPS", () => {
    const entry = SETTINGS_CATALOG.find((row) => row.id === "spend-breakers");
    expect(entry).toBeDefined();
    expect(entry?.section).toBe("agents");

    const group = SETTINGS_GROUPS.find(
      (g) => g.section === "agents" && g.settings.includes("spend-breakers"),
    );
    expect(group).toBeDefined();

    const modalSrc = readFileSync(new URL("./SettingsModal.svelte", import.meta.url), "utf8");
    expect(modalSrc).toContain('data-setting="spend-breakers"');
    expect(modalSrc).toContain("<SpendBreakerSettings");

    const componentSrc = readFileSync(
      new URL("./SpendBreakerSettings.svelte", import.meta.url),
      "utf8",
    );
    expect(componentSrc).toContain("spendApi.saveBreakers");
    expect(componentSrc).toContain("SPEND_BREAKERS_UPDATED_EVENT");
  });

  it("reads a cap field as the number an edited input binds, or null once cleared", () => {
    expect(parseOptionalUsd(12.5, "Cap")).toEqual({ ok: true, value: 12.5 });
    expect(parseOptionalUsd(null, "Cap")).toEqual({ ok: true, value: null });
    expect(parseOptionalUsd("25", "Cap")).toEqual({ ok: true, value: 25 });
    expect(parseOptionalUsd(" ", "Cap")).toEqual({ ok: true, value: null });
    for (const bad of [0, -1, 100_001, Number.NaN, "abc"]) {
      expect(parseOptionalUsd(bad, "Cap")).toEqual({
        ok: false,
        error: "Cap must be a positive USD amount up to 100,000.",
      });
    }
  });

  it("saves an edited daily cap and a cleared session cap", async () => {
    const daily = parseOptionalUsd(40, "Daily");
    const session = parseOptionalUsd(null, "Session");
    if (!daily.ok || !session.ok) throw new Error("valid caps were refused");
    const config = { enabled: true, daily_cap_usd: daily.value, session_cap_usd: session.value };
    invokeMock.mockResolvedValueOnce(config);
    await spendApi.saveBreakers(config);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_save", {
      config: { enabled: true, daily_cap_usd: 40, session_cap_usd: null },
    });
    const src = readFileSync(new URL("./SpendBreakerSettings.svelte", import.meta.url), "utf8");
    expect(src).toContain('parseOptionalUsd(dailyCapText, "Daily spend cap")');
    expect(src).toContain('parseOptionalUsd(sessionCapText, "Per-session spend cap")');
  });

  it("persists spend breaker caps through cmd_spend_breakers_save", async () => {
    const config = { enabled: true, daily_cap_usd: 15, session_cap_usd: 4.5 };
    invokeMock.mockResolvedValueOnce(config);
    const saved = await spendApi.saveBreakers(config);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_save", { config });
    expect(saved).toEqual(config);
    expect(SPEND_BREAKERS_UPDATED_EVENT).toBe("waylode:spend-breakers-updated");
  });
});
