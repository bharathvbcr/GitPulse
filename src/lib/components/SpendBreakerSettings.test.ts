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
const { spendApi, SPEND_BREAKERS_UPDATED_EVENT } = await import("../insights/spendHud");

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

  it("persists spend breaker caps through cmd_spend_breakers_save", async () => {
    const config = { enabled: true, daily_cap_usd: 15, session_cap_usd: 4.5 };
    invokeMock.mockResolvedValueOnce(config);
    const saved = await spendApi.saveBreakers(config);
    expect(invokeMock).toHaveBeenCalledWith("cmd_spend_breakers_save", { config });
    expect(saved).toEqual(config);
    expect(SPEND_BREAKERS_UPDATED_EVENT).toBe("waylode:spend-breakers-updated");
  });
});
