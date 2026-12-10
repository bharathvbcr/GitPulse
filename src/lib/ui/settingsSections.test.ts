import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_ALIASES,
  resolveSettingsSectionId,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("accepts every canonical id and refuses others", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "general",
      "appearance",
      "git_terminal",
      "agents",
      "system_power",
    ]);
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSectionId", () => {
  it("resolves all 5 canonical ids and all 16 legacy aliases", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSectionId(id)).toBe(id);
    }
    expect(Object.keys(LEGACY_SETTINGS_SECTION_ALIASES)).toHaveLength(16);
    for (const [legacy, canonical] of Object.entries(LEGACY_SETTINGS_SECTION_ALIASES)) {
      expect(resolveSettingsSectionId(legacy), legacy).toBe(canonical);
    }
    expect(resolveSettingsSectionId("unknown")).toBeNull();
    expect(resolveSettingsSectionId(null)).toBeNull();
    expect(resolveSettingsSectionId(42)).toBeNull();
  });
});

describe("Agents section summary", () => {
  it("describes the streamlined Agents domain", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toBe(
      "Core agent defaults, session limits, model routing, and host load.",
    );
  });
});
