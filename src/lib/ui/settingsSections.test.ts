import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  SETTINGS_DOMAINS,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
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

describe("SETTINGS_DOMAINS", () => {
  it("groups every section into one of the four domains in rail order", () => {
    const domainIds = SETTINGS_DOMAINS.map((domain) => domain.id);
    expect(domainIds).toEqual(["interface", "workflow", "automation", "system"]);
    for (const section of SETTINGS_SECTIONS) {
      expect(domainIds).toContain(section.domain);
    }
    for (const domainId of domainIds) {
      expect(SETTINGS_SECTIONS.some((section) => section.domain === domainId)).toBe(true);
    }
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
