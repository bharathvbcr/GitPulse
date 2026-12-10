import { describe, expect, it } from "vitest";
import {
  LEGACY_SETTINGS_SECTION_IDS,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
  defaultSubTabFor,
  isSettingsSectionId,
  isSubTabOf,
  resolveSettingsTarget,
} from "./settingsSections";

describe("SETTINGS_SECTIONS 6-domain taxonomy", () => {
  it("defines exactly 6 core domains in rail order", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "code",
      "terminal",
      "agents",
      "system",
    ]);
    expect(SETTINGS_SECTIONS.map((entry) => entry.id)).toEqual([...SETTINGS_SECTION_IDS]);
  });

  it("gives every domain at least one unique sub-tab", () => {
    for (const section of SETTINGS_SECTIONS) {
      expect(section.subTabs.length, section.id).toBeGreaterThan(0);
      const ids = section.subTabs.map((tab) => tab.id);
      expect(new Set(ids).size, section.id).toBe(ids.length);
      expect(defaultSubTabFor(section.id)).toBe(section.subTabs[0].id);
      for (const tab of section.subTabs) {
        expect(isSubTabOf(section.id, tab.id)).toBe(true);
      }
    }
  });
});

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId("features")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsTarget", () => {
  it("maps every one of the 16 legacy section IDs to a valid (section, subTab)", () => {
    expect(LEGACY_SETTINGS_SECTION_IDS).toHaveLength(16);
    for (const legacy of LEGACY_SETTINGS_SECTION_IDS) {
      const target = resolveSettingsTarget(legacy);
      expect(target, `legacy id "${legacy}" failed to resolve`).not.toBeNull();
      expect(isSettingsSectionId(target!.section)).toBe(true);
      expect(isSubTabOf(target!.section, target!.subTab)).toBe(true);
    }
    expect(resolveSettingsTarget("features")).toEqual({ section: "workspace", subTab: "views" });
    expect(resolveSettingsTarget("mods")).toEqual({
      section: "workspace",
      subTab: "views",
      disclosure: "mods",
    });
    expect(resolveSettingsTarget("updates")).toEqual({ section: "system", subTab: "updates" });
    expect(resolveSettingsTarget("permissions")).toEqual({ section: "system", subTab: "permissions" });
    expect(resolveSettingsTarget("awake")).toEqual({ section: "system", subTab: "awake" });
    expect(resolveSettingsTarget("hygiene")).toEqual({ section: "code", subTab: "hygiene" });
  });

  it("accepts current domains with optional explicit subTab and rejects unknown ids", () => {
    expect(resolveSettingsTarget("system", "resources")).toEqual({
      section: "system",
      subTab: "resources",
    });
    expect(resolveSettingsTarget("system", "not-a-tab")).toEqual({
      section: "system",
      subTab: "diagnostics",
    });
    expect(resolveSettingsTarget("unknown")).toBeNull();
    expect(resolveSettingsTarget(null)).toBeNull();
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toContain("Manvi policy connection");
    expect(agents?.summary).toContain("local model servers");
  });
});
