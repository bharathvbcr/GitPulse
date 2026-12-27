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

  it("says nothing is blocked until stopping agents is turned on, and offers that switched off", () => {
    const body = render(SpendBreakerSettings, {
      props: { active: true, repoPath: "/tmp/demo-repo" },
    }).body;
    expect(body).toContain("Nothing is blocked.");
    expect(body).toMatch(/<button[^>]*aria-checked="false"[^>]*aria-label="Stop agents at these caps"|<button[^>]*aria-label="Stop agents at these caps"[^>]*aria-checked="false"/);
    expect(body).toContain("Off by default. On, Waylode refuses new agent runs");
    const src = readFileSync(new URL("./SpendBreakerSettings.svelte", import.meta.url), "utf8");
    // The claim goes away only with both switches on, as the backend enforces.
    expect(src).toContain('{#if !(enabled && enforce)}{" "}Nothing is blocked.{/if}');
    expect(src).toContain("disabled={!loaded || !enabled}");
    // With no cap set nothing is stopped, so a save does not say it is.
    expect(src).toMatch(
      /saved\.enforce && \(saved\.daily_cap_usd !== null \|\| saved\.session_cap_usd !== null\)\s+\? "Saved\. Agents stop at these caps\."/,
    );
  });

  it("can turn stopping agents off with an unreadable usage record or no repository", () => {
    const src = readFileSync(new URL("./SpendBreakerSettings.svelte", import.meta.url), "utf8");
    const load = src.slice(src.indexOf("export async function load()"), src.indexOf("async function save()"));
    const caps = load.indexOf("spendApi.breakers()");
    const loaded = load.indexOf("loaded = true;");
    const usage = load.indexOf("spendApi.summary(repoPath)");
    expect(caps).toBeGreaterThan(-1);
    expect(loaded).toBeGreaterThan(caps);
    expect(usage).toBeGreaterThan(loaded);
    expect(load.slice(usage)).toContain("summaryError = describeError(");
  });

  it("mentions Manvi's caps only while agents stop at them, and never says Manvi enforces them", () => {
    const body = render(SpendBreakerSettings, { props: { active: true, repoPath: "/tmp/demo-repo" } }).body;
    expect(body).not.toContain("Manvi");
    const src = readFileSync(new URL("./SpendBreakerSettings.svelte", import.meta.url), "utf8");
    const at = src.indexOf('data-testid="spend-breakers-manvi"');
    expect(src.lastIndexOf("{#if enabled && enforce}", at)).toBeGreaterThan(-1);
    expect(src.slice(at, at + 400)).toContain("an older Manvi may ignore them");
  });

  it("reads the caps without naming a repository", async () => {
    const settings = { config: { enabled: true, daily_cap_usd: 25, session_cap_usd: 5, enforce: true } };
    invokeMock.mockResolvedValueOnce(settings);
    await expect(spendApi.breakers()).resolves.toEqual(settings);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_get");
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
    const config = { enabled: true, daily_cap_usd: daily.value, session_cap_usd: session.value, enforce: false };
    invokeMock.mockResolvedValueOnce(config);
    await spendApi.saveBreakers(config);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_save", {
      config: { enabled: true, daily_cap_usd: 40, session_cap_usd: null, enforce: false },
    });
    const src = readFileSync(new URL("./SpendBreakerSettings.svelte", import.meta.url), "utf8");
    expect(src).toContain('parseOptionalUsd(dailyCapText, "Daily spend cap")');
    expect(src).toContain('parseOptionalUsd(sessionCapText, "Per-session spend cap")');
  });

  it("persists spend breaker caps through cmd_spend_breakers_save", async () => {
    const config = { enabled: true, daily_cap_usd: 15, session_cap_usd: 4.5, enforce: false };
    invokeMock.mockResolvedValueOnce(config);
    const saved = await spendApi.saveBreakers(config);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_save", { config });
    expect(saved).toEqual(config);
    expect(SPEND_BREAKERS_UPDATED_EVENT).toBe("waylode:spend-breakers-updated");
  });
});
