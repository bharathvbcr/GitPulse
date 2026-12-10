import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  SETTINGS_CLUSTERS,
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

describe("SETTINGS_CLUSTERS and labels", () => {
  it("groups every section under one of the four domain clusters in rail order", () => {
    expect(SETTINGS_CLUSTERS.map((cluster) => cluster.label)).toEqual([
      "Interface",
      "Workspace",
      "Agents & AI",
      "System",
    ]);
    const clusterOrder = SETTINGS_CLUSTERS.map((cluster) => cluster.id);
    let lastClusterIndex = -1;
    for (const section of SETTINGS_SECTIONS) {
      const idx = clusterOrder.indexOf(section.cluster);
      expect(idx, `unknown cluster for ${section.id}`).toBeGreaterThan(-1);
      expect(idx, `${section.id} appears out of cluster order`).toBeGreaterThanOrEqual(lastClusterIndex);
      lastClusterIndex = idx;
    }
  });

  it("uses consistent sentence case for sidebar labels", () => {
    const labelById = new Map(SETTINGS_SECTIONS.map((entry) => [entry.id, entry.label]));
    expect(labelById.get("profiles")).toBe("Profiles & sync");
    expect(labelById.get("system")).toBe("System & support");
    expect(labelById.get("permissions")).toBe("Privacy & permissions");
    expect(labelById.get("awake")).toBe("Keep awake");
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
