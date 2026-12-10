import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  resolveSettingsSection,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("SETTINGS_SECTIONS", () => {
  it("exposes exactly 7 consolidated top-level domains", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "git",
      "terminal",
      "agents",
      "privacy",
      "system",
    ]);
  });
});

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId("layout")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSection", () => {
  it("resolves every canonical section id directly without a subsection group", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSection(id)).toEqual({ section: id });
    }
  });

  it.each([
    ["layout", "workspace", "Background and startup"],
    ["views", "workspace", "Header and views"],
    ["features", "workspace", "Feature toggles"],
    ["graph", "git", "Commit graph"],
    ["diff", "git", "Diff and code"],
    ["analysis", "git", "Repository analysis"],
    ["hygiene", "git", "Repository hygiene"],
    ["keybindings", "terminal", "Keybindings"],
    ["mods", "system", "Installed mods & Safe Mode"],
    ["profiles", "system", "Workspace presets"],
    ["updates", "system", "Releases"],
    ["permissions", "privacy", "Install & signing"],
    ["awake", "privacy", "Session status"],
  ] as const)("maps legacy alias %s to %s (%s)", (legacy, section, group) => {
    expect(resolveSettingsSection(legacy)).toEqual({ section, group });
  });

  it("returns null for unknown or non-string ids", () => {
    expect(resolveSettingsSection("nope")).toBeNull();
    expect(resolveSettingsSection("")).toBeNull();
    expect(resolveSettingsSection(null)).toBeNull();
    expect(resolveSettingsSection(undefined)).toBeNull();
    expect(resolveSettingsSection(42)).toBeNull();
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
