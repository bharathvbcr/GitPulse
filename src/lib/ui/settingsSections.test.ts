import { describe, expect, it } from "vitest";
import {
  categoryForSection,
  isSettingsCategoryId,
  isSettingsSectionId,
  resolveSettingsTarget,
  SETTINGS_CATEGORIES,
  SETTINGS_CATEGORY_IDS,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("SETTINGS_CATEGORIES", () => {
  it("groups all 16 settings sections into exactly 5 primary categories with no duplicates or omissions", () => {
    expect(SETTINGS_CATEGORIES).toHaveLength(5);
    expect(SETTINGS_CATEGORIES.map((c) => c.label)).toEqual([
      "Appearance & Layout",
      "Views & Features",
      "Git & Code",
      "Agents & Terminal",
      "System & Security",
    ]);
    const grouped = SETTINGS_CATEGORIES.flatMap((c) => c.sections);
    expect(new Set(grouped).size).toBe(grouped.length);
    expect(new Set(grouped)).toEqual(new Set(SETTINGS_SECTION_IDS));
  });

  it("resolves both top-level category ids and all 16 legacy section ids", () => {
    for (const id of SETTINGS_CATEGORY_IDS) {
      expect(isSettingsCategoryId(id)).toBe(true);
      const resolved = resolveSettingsTarget(id);
      expect(resolved?.category).toBe(id);
      expect(isSettingsSectionId(resolved?.section)).toBe(true);
    }
    for (const section of SETTINGS_SECTION_IDS) {
      const resolved = resolveSettingsTarget(section);
      expect(resolved).toEqual({
        category: categoryForSection(section).id,
        section,
      });
    }
    expect(resolveSettingsTarget("unknown")).toBeNull();
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it now holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toBe(
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
    );
  });
});
