import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  LEGACY_SETTINGS_SECTION_ALIASES,
  resolveSettingsSection,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("SETTINGS_SECTIONS", () => {
  it("exposes exactly the 6 flat domain sections", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "git",
      "terminal",
      "agents",
      "system",
    ]);
    expect(SETTINGS_SECTIONS).toHaveLength(6);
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
  it("resolves all 16 legacy section IDs plus canonical IDs to the 6 domain sections", () => {
    const legacyIds = [
      "appearance",
      "layout",
      "views",
      "features",
      "mods",
      "terminal",
      "profiles",
      "graph",
      "diff",
      "analysis",
      "keybindings",
      "agents",
      "permissions",
      "hygiene",
      "awake",
      "updates",
    ] as const;
    const aliasKeys = Object.keys(LEGACY_SETTINGS_SECTION_ALIASES);
    for (const legacy of legacyIds) {
      expect(aliasKeys, `missing legacy alias for "${legacy}"`).toContain(legacy);
    }

    for (const legacy of legacyIds) {
      const resolved = resolveSettingsSection(legacy);
      expect(resolved, `legacy section "${legacy}" did not resolve`).not.toBeNull();
      expect(isSettingsSectionId(resolved)).toBe(true);
    }

    expect(resolveSettingsSection("layout")).toBe("workspace");
    expect(resolveSettingsSection("views")).toBe("workspace");
    expect(resolveSettingsSection("features")).toBe("workspace");
    expect(resolveSettingsSection("mods")).toBe("workspace");
    expect(resolveSettingsSection("profiles")).toBe("workspace");
    expect(resolveSettingsSection("keybindings")).toBe("workspace");
    expect(resolveSettingsSection("graph")).toBe("git");
    expect(resolveSettingsSection("diff")).toBe("git");
    expect(resolveSettingsSection("analysis")).toBe("git");
    expect(resolveSettingsSection("hygiene")).toBe("git");
    expect(resolveSettingsSection("permissions")).toBe("system");
    expect(resolveSettingsSection("awake")).toBe("system");
    expect(resolveSettingsSection("updates")).toBe("system");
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
