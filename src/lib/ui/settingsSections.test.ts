import { describe, expect, it } from "vitest";
import {
  ADVANCED_SETTINGS_SECTION_IDS,
  ADVANCED_SETTINGS_SECTIONS,
  isAdvancedSettingsSection,
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_MAP,
  PRIMARY_SETTINGS_SECTION_IDS,
  PRIMARY_SETTINGS_SECTIONS,
  resolveSettingsSection,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
  settingsSectionBadge,
  settingsSectionSummary,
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

describe("consolidated 7 + 4 section taxonomy", () => {
  it("exposes 7 primary categories and 4 advanced categories", () => {
    expect(PRIMARY_SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "git-code",
      "terminal",
      "agents",
      "keybindings-sync",
      "system-privacy",
    ]);
    expect(ADVANCED_SETTINGS_SECTION_IDS).toEqual(["awake", "mods", "host-load", "remote"]);
    expect(PRIMARY_SETTINGS_SECTIONS).toHaveLength(7);
    expect(ADVANCED_SETTINGS_SECTIONS).toHaveLength(4);
    expect(SETTINGS_SECTION_IDS).toEqual([
      ...PRIMARY_SETTINGS_SECTION_IDS,
      ...ADVANCED_SETTINGS_SECTION_IDS,
    ]);
  });

  it("identifies advanced sections", () => {
    for (const id of PRIMARY_SETTINGS_SECTION_IDS) {
      expect(isAdvancedSettingsSection(id)).toBe(false);
    }
    for (const id of ADVANCED_SETTINGS_SECTION_IDS) {
      expect(isAdvancedSettingsSection(id)).toBe(true);
    }
  });

  it("resolves every current and legacy section id to a valid consolidated section", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(resolveSettingsSection(id)).toEqual({ section: id });
    }
    for (const [legacy, expected] of Object.entries(LEGACY_SETTINGS_SECTION_MAP)) {
      const resolved = resolveSettingsSection(legacy);
      expect(resolved, legacy).not.toBeNull();
      expect(resolved?.section, legacy).toBe(expected.section);
      expect(isSettingsSectionId(resolved?.section)).toBe(true);
    }
    expect(resolveSettingsSection("layout")).toEqual({
      section: "workspace",
      targetSetting: "status-icon",
    });
    expect(resolveSettingsSection("views")).toEqual({
      section: "workspace",
      targetSetting: "view-visibility",
    });
    expect(resolveSettingsSection("features")).toEqual({
      section: "workspace",
      targetSetting: "features-views",
    });
    expect(resolveSettingsSection("graph")).toEqual({
      section: "git-code",
      targetSetting: "graph-width",
    });
    expect(resolveSettingsSection("diff")).toEqual({
      section: "git-code",
      targetSetting: "diff-layout",
    });
    expect(resolveSettingsSection("analysis")).toEqual({
      section: "git-code",
      targetSetting: "auto-github-alerts",
    });
    expect(resolveSettingsSection("hygiene")).toEqual({
      section: "git-code",
      targetSetting: "hygiene-defaults",
    });
    expect(resolveSettingsSection("keybindings")).toEqual({
      section: "keybindings-sync",
      targetSetting: "keybindings-editor",
    });
    expect(resolveSettingsSection("profiles")).toEqual({
      section: "keybindings-sync",
      targetSetting: "profiles-presets",
    });
    expect(resolveSettingsSection("updates")).toEqual({
      section: "keybindings-sync",
      targetSetting: "update-check",
    });
    expect(resolveSettingsSection("permissions")).toEqual({
      section: "system-privacy",
      targetSetting: "permissions-environment",
    });
    expect(resolveSettingsSection("awake")).toEqual({ section: "awake" });
    expect(resolveSettingsSection("mods")).toEqual({ section: "mods" });
    expect(resolveSettingsSection("unknown")).toBeNull();
    expect(resolveSettingsSection(null)).toBeNull();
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

describe("host-aware section summaries and rail badges", () => {
  it("preserves macOS summaries and omits the Keep Awake rail badge on macOS", () => {
    const mac = { os: "macos" as const, keep_awake: true, macos_bundle_trust: true };
    expect(settingsSectionSummary("system-privacy", mac)).toContain("macOS privacy access");
    expect(settingsSectionSummary("awake", mac)).toContain("Keep your Mac awake");
    expect(settingsSectionBadge("awake", mac)).toBeNull();
  });

  it.each(["windows", "linux"] as const)(
    "computes OS-aware summaries and marks Keep Awake as macOS only on %s",
    (os) => {
      const host = { os, keep_awake: false, macos_bundle_trust: false };
      const permissions = settingsSectionSummary("system-privacy", host);
      expect(permissions).not.toContain("macOS");
      expect(permissions).toContain("notification availability");
      expect(settingsSectionSummary("awake", host)).toContain("only available on macOS");
      expect(settingsSectionBadge("awake", host)).toBe("macOS only");
      expect(settingsSectionBadge("system-privacy", host)).toBeNull();
    },
  );
});
