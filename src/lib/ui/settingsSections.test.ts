import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  LEGACY_SECTION_ALIASES,
  resolveSettingsSection,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("SETTINGS_SECTIONS", () => {
  it("consolidates the rail into 9 sentence-case categories", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "git",
      "terminal",
      "keybindings",
      "agents",
      "system",
      "permissions",
      "updates",
    ]);
    expect(SETTINGS_SECTIONS.map((entry) => entry.label)).toEqual([
      "Appearance",
      "Workspace",
      "Git & code",
      "Terminal",
      "Keybindings",
      "Agents",
      "System & performance",
      "Privacy & permissions",
      "Updates & support",
    ]);
  });

  it("defines horizontal sub-tabs on the four multi-domain categories", () => {
    const byId = new Map(SETTINGS_SECTIONS.map((entry) => [entry.id, entry]));
    expect(byId.get("workspace")?.subTabs?.map((t) => t.id)).toEqual([
      "layout",
      "views",
      "features",
      "mods",
      "profiles",
    ]);
    expect(byId.get("git")?.subTabs?.map((t) => t.id)).toEqual([
      "graph",
      "diff",
      "analysis",
      "hygiene",
    ]);
    expect(byId.get("system")?.subTabs?.map((t) => t.id)).toEqual([
      "host-load",
      "awake",
    ]);
    expect(byId.get("updates")?.subTabs?.map((t) => t.id)).toEqual([
      "releases",
      "support",
    ]);
    for (const flat of ["appearance", "terminal", "keybindings", "agents", "permissions"] as const) {
      expect(byId.get(flat)?.subTabs).toBeUndefined();
    }
  });
});

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("layout")).toBe(false);
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("resolveSettingsSection & LEGACY_SECTION_ALIASES", () => {
  it("resolves every legacy section id to its merged category and sub-tab", () => {
    const expected = [
      ["layout", "workspace", "layout"],
      ["views", "workspace", "views"],
      ["features", "workspace", "features"],
      ["mods", "workspace", "mods"],
      ["profiles", "workspace", "profiles"],
      ["graph", "git", "graph"],
      ["diff", "git", "diff"],
      ["analysis", "git", "analysis"],
      ["hygiene", "git", "hygiene"],
      ["awake", "system", "awake"],
    ] as const;

    for (const [legacy, section, subTab] of expected) {
      expect(LEGACY_SECTION_ALIASES[legacy]).toEqual({ section, subTab });
      expect(resolveSettingsSection(legacy)).toEqual({ section, subTab });
    }
  });

  it("resolves current section ids, defaulting multi-domain categories to their first sub-tab", () => {
    expect(resolveSettingsSection("appearance")).toEqual({ section: "appearance" });
    expect(resolveSettingsSection("workspace")).toEqual({ section: "workspace", subTab: "layout" });
    expect(resolveSettingsSection("git")).toEqual({ section: "git", subTab: "graph" });
    expect(resolveSettingsSection("system")).toEqual({ section: "system", subTab: "host-load" });
    expect(resolveSettingsSection("updates")).toEqual({ section: "updates", subTab: "releases" });
    expect(resolveSettingsSection("unknown")).toBeNull();
    expect(resolveSettingsSection(null)).toBeNull();
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toBe(
      "Agent defaults, sessions, models, launchers, Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
    );
  });
});
