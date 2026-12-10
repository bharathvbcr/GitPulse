import { describe, expect, it } from "vitest";
import { BRAND, CATALOG_LOCALE } from "./brand";
import { CATALOG_EN, getCatalogLocaleLabel, t, type CatalogKey } from "./catalog";
import { BANNED_UI_TERMS, VOICE_TERMS, findBannedTerms } from "./vocabulary";

describe("terminology catalog", () => {
  it("exposes canonical brand tokens and locale metadata", () => {
    expect(BRAND.app).toBe("Waylode");
    expect(BRAND.maviChat).toBe("Mavi Chat");
    expect(BRAND.manviPolicy).toBe("Manvi Policy");
    expect(CATALOG_LOCALE.code).toBe("en");
    expect(getCatalogLocaleLabel()).toBe("English (US)");
  });

  it("resolves plain and interpolated catalog entries", () => {
    expect(t("tools.confirmUninstall.title", { tool: "devmap" })).toBe("Remove devmap?");
    expect(t("tools.confirmUninstall.message", { tool: "manvi" })).toContain("Waylode-owned manvi binary");
    expect(t("agents.handoff.unknownConversation")).toBe(
      "Waylode cannot tell which Claude Code conversation this tab is running.",
    );
    expect(t("settings.steward.active", { mode: "local", model: "qwen2.5-coder:14b" })).toBe(
      "Manvi Policy active (local · qwen2.5-coder:14b)",
    );
    expect(t("settings.customLaunchers.mode.terminal")).toBe("Interactive terminal");
  });

  it("rejects unknown keys and mismatched params at compile time", () => {
    // Compile-time checks verified by `bun run check`:
    const _validNoParams: string = t("settings.commitTypeHelper.heading");
    const _validWithParams: string = t("tools.confirmUninstall.title", { tool: "devmap" });
    expect(_validNoParams).toBe("Commit type helper");
    expect(_validWithParams).toBe("Remove devmap?");

    if (false as boolean) {
      // @ts-expect-error unknown catalog key must fail type checking
      t("nonexistent.catalog.key");
      // @ts-expect-error missing required interpolation params must fail type checking
      t("tools.confirmUninstall.title");
      // @ts-expect-error wrong interpolation param name must fail type checking
      t("tools.confirmUninstall.title", { wrong: "devmap" });
    }
  });

  it("contains zero legacy GitPulse, ODB, PTY, Lappi, SQLite, or banned vocabulary terms", () => {
    const legacyPattern = /\b(?:GitPulse|Pure-ODB|ODB|PTY|Lappi|LAPPI_COLLECT|SQLite)\b|refs\/gitpulse/;
    for (const key of Object.keys(CATALOG_EN) as CatalogKey[]) {
      const value = CATALOG_EN[key];
      expect(legacyPattern.test(value), `legacy term in ${key}: ${value}`).toBe(false);
      expect(findBannedTerms(value, BANNED_UI_TERMS), `banned term in ${key}: ${value}`).toEqual([]);
      expect(findBannedTerms(value, VOICE_TERMS), `voice issue in ${key}: ${value}`).toEqual([]);
    }
  });
});
