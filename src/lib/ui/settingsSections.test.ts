import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_ALIASES,
  resolveSettingsSection,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("exposes the 7 consolidated top-level sections", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "git",
      "terminal",
      "agents",
      "system",
      "profiles",
    ]);
    expect(SETTINGS_SECTIONS).toHaveLength(7);
  });

  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSection", () => {
  it("resolves every current section id directly", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSection(id)).toEqual({ section: id });
    }
  });

  it("maps every retired legacy section id to a valid current section and group", () => {
    const legacyIds = [
      "layout",
      "views",
      "features",
      "mods",
      "keybindings",
      "graph",
      "diff",
      "analysis",
      "hygiene",
      "permissions",
      "awake",
      "updates",
    ] as const;
    for (const legacy of legacyIds) {
      const target = resolveSettingsSection(legacy);
      expect(target, legacy).not.toBeNull();
      expect(SETTINGS_SECTION_IDS).toContain(target!.section);
      expect(target).toEqual(LEGACY_SETTINGS_SECTION_ALIASES[legacy]);
    }
  });

  it("returns null for unknown or non-string inputs", () => {
    expect(resolveSettingsSection("nope")).toBeNull();
    expect(resolveSettingsSection("")).toBeNull();
    expect(resolveSettingsSection(1)).toBeNull();
    expect(resolveSettingsSection(null)).toBeNull();
    expect(resolveSettingsSection(undefined)).toBeNull();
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
