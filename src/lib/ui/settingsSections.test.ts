import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  SETTINGS_RAIL_GROUPS,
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

  it("organizes all 16 sections under the four rail groups in catalog order", () => {
    expect(SETTINGS_RAIL_GROUPS).toEqual(["Interface", "Repository", "Agents & Terminal", "System"]);
    expect(SETTINGS_SECTIONS).toHaveLength(16);
    expect(SETTINGS_SECTIONS.map((entry) => entry.id)).toEqual([...SETTINGS_SECTION_IDS]);
    for (const group of SETTINGS_RAIL_GROUPS) {
      expect(SETTINGS_SECTIONS.some((entry) => entry.group === group)).toBe(true);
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
