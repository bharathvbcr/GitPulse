import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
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

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it now holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toBe(
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
    );
  });
});

describe("settingsSectionSummary", () => {
  it("keeps macOS summaries on macOS and omits macOS lead text on Windows and Linux", () => {
    const permissions = SETTINGS_SECTIONS.find((entry) => entry.id === "permissions")!;
    const awake = SETTINGS_SECTIONS.find((entry) => entry.id === "awake")!;
    const appearance = SETTINGS_SECTIONS.find((entry) => entry.id === "appearance")!;

    expect(settingsSectionSummary(permissions, "macos")).toContain("macOS privacy access");
    expect(settingsSectionSummary(awake, "macos")).toContain("Keep your Mac awake");

    for (const os of ["windows", "linux"] as const) {
      const permSummary = settingsSectionSummary(permissions, os);
      const awakeSummary = settingsSectionSummary(awake, os);
      expect(permSummary).not.toMatch(/\bmacOS\b|\bMac\b/);
      expect(awakeSummary).not.toMatch(/\bmacOS\b|\bMac\b/);
      expect(settingsSectionSummary(appearance, os)).toBe(appearance.summary);
    }
  });
});
