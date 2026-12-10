import { describe, expect, it } from "vitest";
import {
  categoryForSection,
  isSettingsSectionId,
  SETTINGS_CATEGORIES,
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
  it("organizes all 16 legacy settings sections into 5 non-overlapping categories", () => {
    expect(SETTINGS_CATEGORIES).toHaveLength(5);
    const flattened = SETTINGS_CATEGORIES.flatMap((category) => [...category.sections]);
    expect(flattened).toHaveLength(SETTINGS_SECTION_IDS.length);
    expect(new Set(flattened).size).toBe(SETTINGS_SECTION_IDS.length);
    for (const id of SETTINGS_SECTION_IDS) {
      expect(flattened).toContain(id);
      const category = categoryForSection(id);
      expect(category.sections).toContain(id);
    }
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
