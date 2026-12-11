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
});

describe("SETTINGS_RAIL_GROUPS", () => {
  it("assigns every one of the 16 sections to one of the 4 contiguous rail groups", () => {
    expect(SETTINGS_SECTIONS).toHaveLength(16);
    expect(SETTINGS_RAIL_GROUPS).toEqual(["Interface", "Git & Editor", "Agents", "System"]);
    const seenGroups: string[] = [];
    for (const section of SETTINGS_SECTIONS) {
      expect(SETTINGS_RAIL_GROUPS).toContain(section.railGroup);
      if (seenGroups.at(-1) !== section.railGroup) {
        expect(seenGroups).not.toContain(section.railGroup);
        seenGroups.push(section.railGroup);
      }
    }
    expect(seenGroups).toEqual([...SETTINGS_RAIL_GROUPS]);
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
