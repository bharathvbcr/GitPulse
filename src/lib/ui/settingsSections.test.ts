import { describe, expect, it } from "vitest";
import {
  isLegacySettingsSectionId,
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_ALIASES,
  resolveSettingsSectionTarget,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("accepts every canonical catalog id and refuses others", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "code",
      "terminal",
      "keybindings",
      "agents",
      "system",
      "permissions",
    ]);
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("updates")).toBe(false);
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSectionTarget", () => {
  it("resolves every canonical section id directly", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSectionTarget(id)).toEqual({ section: id });
    }
  });

  it("maps every legacy section alias to its consolidated section and target setting", () => {
    expect(resolveSettingsSectionTarget("features")).toEqual({
      section: "workspace",
      targetSetting: "features-views",
    });
    expect(resolveSettingsSectionTarget("updates")).toEqual({
      section: "system",
      targetSetting: "update-check",
    });
    expect(resolveSettingsSectionTarget("awake")).toEqual({
      section: "system",
      targetSetting: "awake-session-control",
    });
    for (const [legacy, expected] of Object.entries(LEGACY_SETTINGS_SECTION_ALIASES)) {
      expect(isLegacySettingsSectionId(legacy)).toBe(true);
      expect(resolveSettingsSectionTarget(legacy)).toEqual(expected);
      expect(SETTINGS_SECTION_IDS).toContain(expected.section);
    }
  });

  it("returns null for unknown or non-string values", () => {
    expect(resolveSettingsSectionTarget("unknown")).toBeNull();
    expect(resolveSettingsSectionTarget("")).toBeNull();
    expect(resolveSettingsSectionTarget(null)).toBeNull();
    expect(resolveSettingsSectionTarget(42)).toBeNull();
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
