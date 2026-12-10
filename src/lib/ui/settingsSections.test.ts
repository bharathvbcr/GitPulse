import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_ALIASES,
  resolveSettingsSectionId,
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

describe("rail groups and legacy aliases", () => {
  it("organizes every section under one of the 4 domain rail groups", () => {
    expect(SETTINGS_RAIL_GROUPS.map((g) => g.label)).toEqual([
      "Interface",
      "Git & Terminal",
      "Agents & AI",
      "System",
    ]);
    const validGroups = new Set(SETTINGS_RAIL_GROUPS.map((g) => g.id));
    for (const section of SETTINGS_SECTIONS) {
      expect(validGroups, section.id).toContain(section.railGroup);
    }
    // Each rail group has at least one section and stays contiguous in catalog order.
    const groupOrder = SETTINGS_SECTIONS.map((s) => s.railGroup);
    for (const group of SETTINGS_RAIL_GROUPS) {
      const start = groupOrder.indexOf(group.id);
      const end = groupOrder.lastIndexOf(group.id);
      expect(start, group.id).toBeGreaterThan(-1);
      expect(groupOrder.slice(start, end + 1).every((id) => id === group.id), group.id).toBe(true);
    }
  });

  it("merges layout, views, and features into workspace and resolves legacy aliases", () => {
    expect(SETTINGS_SECTION_IDS).toContain("workspace");
    expect(SETTINGS_SECTION_IDS).not.toContain("layout");
    expect(SETTINGS_SECTION_IDS).not.toContain("views");
    expect(SETTINGS_SECTION_IDS).not.toContain("features");

    for (const legacy of ["layout", "views", "features"] as const) {
      expect(LEGACY_SETTINGS_SECTION_ALIASES[legacy]).toBe("workspace");
      expect(resolveSettingsSectionId(legacy)).toBe("workspace");
    }
    expect(resolveSettingsSectionId("agents")).toBe("agents");
    expect(resolveSettingsSectionId("unknown")).toBeNull();
    expect(resolveSettingsSectionId(null)).toBeNull();
  });

  it("relabels updates as System & Updates", () => {
    const updates = SETTINGS_SECTIONS.find((entry) => entry.id === "updates");
    expect(updates?.label).toBe("System & Updates");
    expect(updates?.railGroup).toBe("system");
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
