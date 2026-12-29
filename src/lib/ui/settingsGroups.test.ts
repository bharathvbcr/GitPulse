// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { SETTINGS_CATALOG } from "./settingsCatalog";
import { SETTINGS_SECTIONS } from "./settingsSections";
import {
  SETTINGS_GROUPS,
  groupTooltip,
  sectionTooltip,
  visibleGroups,
} from "./settingsGroups";

describe("SETTINGS_GROUPS", () => {
  it("puts every catalog entry in exactly one group, on its own page", () => {
    const seen = new Map<string, string>();
    for (const group of SETTINGS_GROUPS) {
      for (const id of group.settings) {
        expect(seen.has(id), `${id} is in "${seen.get(id)}" and "${group.label}"`).toBe(false);
        seen.set(id, group.label);
      }
    }
    for (const entry of SETTINGS_CATALOG) {
      expect(seen.has(entry.id), `${entry.id} is in no group`).toBe(true);
    }
    const sections = new Map(SETTINGS_CATALOG.map((entry) => [entry.id, entry.section]));
    for (const group of SETTINGS_GROUPS) {
      for (const id of group.settings) {
        expect(sections.get(id), `${id} in group "${group.label}"`).toBe(group.section);
      }
    }
  });

  it("gives every page at least one group, and no page two groups of one name", () => {
    for (const section of SETTINGS_SECTIONS) {
      const labels = SETTINGS_GROUPS.filter((group) => group.section === section.id).map(
        (group) => group.label,
      );
      expect(labels.length, section.id).toBeGreaterThan(0);
      expect(new Set(labels).size, section.id).toBe(labels.length);
    }
  });

  it("lists a page's groups contiguously, so the pills read in page order", () => {
    const order = SETTINGS_GROUPS.map((group) => group.section);
    const firsts = order.filter((section, index) => order.indexOf(section) === index);
    for (const section of firsts) {
      const start = order.indexOf(section);
      const end = order.lastIndexOf(section);
      expect(order.slice(start, end + 1).every((s) => s === section), section).toBe(true);
    }
  });
});

describe("visibleGroups", () => {
  it("keeps every group and member when everything is shown", () => {
    const groups = visibleGroups("graph", () => true);
    expect(groups.map((group) => group.label)).toEqual(["Graph", "Authors"]);
    expect(groups[0].settings.map((entry) => entry.label)).toEqual([
      "Graph width",
      "Refs drawn",
      "Commit order",
      "Branch columns",
      "Branch & remote cap",
      "Collapse linear runs",
    ]);
  });

  it("drops hidden members, and a group left with none", () => {
    const groups = visibleGroups("graph", (id) => id === "github-avatars");
    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("Authors");
    expect(groups[0].settings.map((entry) => entry.id)).toEqual(["github-avatars"]);
  });

  it("returns nothing for a page whose every setting is hidden", () => {
    expect(visibleGroups("awake", () => false)).toEqual([]);
  });
});

describe("tooltips", () => {
  it("names each setting of a group on its own line", () => {
    const [graph] = visibleGroups("graph", () => true);
    expect(groupTooltip(graph)).toBe(
      "Graph\n• Graph width\n• Refs drawn\n• Commit order\n• Branch columns\n• Branch & remote cap\n• Collapse linear runs",
    );
  });

  it("summarises a page by group", () => {
    const text = sectionTooltip("Commit graph", visibleGroups("graph", () => true));
    expect(text.split("\n")).toEqual([
      "Commit graph",
      "Graph: Graph width, Refs drawn, Commit order, Branch columns, Branch & remote cap, Collapse linear runs",
      "Authors: Author avatars, GitHub profile pictures",
    ]);
  });

  it("names a group of one by its setting alone, never as a heading over itself", () => {
    const [density] = visibleGroups("appearance", (id) => id === "density");
    expect(groupTooltip(density)).toBe("Density");
    expect(sectionTooltip("Repository hygiene", visibleGroups("hygiene", () => true))).toBe(
      "Repository hygiene\nHygiene defaults\nGlobal build cleaner",
    );
    // A label the pill shortens still shows the setting's full name on hover.
    const [hide] = visibleGroups("features", (id) => id === "features-hide");
    expect(groupTooltip(hide)).toBe("Hide interface elements");
    for (const group of visibleGroups("agents", () => true)) {
      const text = groupTooltip(group);
      expect(text.split("\n").length, group.label).toBe(group.settings.length === 1 ? 1 : group.settings.length + 1);
    }
  });

  it("is just the page name when a search leaves the page nothing", () => {
    expect(sectionTooltip("Commit graph", [])).toBe("Commit graph");
  });
});
