import { describe, expect, it } from "vitest";
import {
  LEGACY_SETTINGS_SECTION_ALIASES,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
  isSettingsSectionId,
  resolveSettingsSection,
} from "./settingsSections";
import { SETTINGS_GROUPS } from "./settingsGroups";

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    expect(SETTINGS_SECTION_IDS).toHaveLength(8);
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSection", () => {
  it("resolves every canonical section id directly", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSection(id)).toEqual({ section: id });
    }
  });

  it("maps every legacy section id to a valid consolidated section and group", () => {
    for (const [legacy, target] of Object.entries(LEGACY_SETTINGS_SECTION_ALIASES)) {
      expect(resolveSettingsSection(legacy)).toEqual(target);
      expect(isSettingsSectionId(target.section)).toBe(true);
      if (target.group) {
        const hasGroup = SETTINGS_GROUPS.some(
          (g) => g.section === target.section && g.label === target.group,
        );
        expect(hasGroup, `legacy "${legacy}" -> ${target.section}/${target.group}`).toBe(true);
      }
    }
  });

  it("returns null for unknown inputs", () => {
    expect(resolveSettingsSection("unknown")).toBeNull();
    expect(resolveSettingsSection(null)).toBeNull();
    expect(resolveSettingsSection(42)).toBeNull();
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toContain("Manvi policy");
    expect(agents?.summary).toContain("local model servers");
  });
});
