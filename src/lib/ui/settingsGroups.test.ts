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

  it("lists a page's groups contiguously, so the groups read in page order", () => {
    const order = SETTINGS_GROUPS.map((group) => group.section);
    const firsts = order.filter((section, index) => order.indexOf(section) === index);
    for (const section of firsts) {
      const start = order.indexOf(section);
      const end = order.lastIndexOf(section);
      expect(order.slice(start, end + 1).every((s) => s === section), section).toBe(true);
    }
  });

  it("removes the duplicated Terminal group from appearance", () => {
    const appearanceLabels = SETTINGS_GROUPS.filter((g) => g.section === "appearance").map(
      (g) => g.label,
    );
    expect(appearanceLabels).not.toContain("Terminal");
  });
});

describe("visibleGroups", () => {
  it("keeps every group and member when everything is shown, optionally scoped by sub-tab", () => {
    const groups = visibleGroups("git", () => true, "graph");
    expect(groups.map((group) => group.label)).toEqual(["Graph", "Authors"]);
    expect(groups[0].settings.map((entry) => entry.label)).toEqual(["Graph width", "Refs drawn"]);
  });

  it("drops hidden members, and a group left with none", () => {
    const groups = visibleGroups("git", (id) => id === "github-avatars", "graph");
    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("Authors");
    expect(groups[0].settings.map((entry) => entry.id)).toEqual(["github-avatars"]);
  });

  it("returns nothing for a page whose every setting is hidden", () => {
    expect(visibleGroups("system", () => false)).toEqual([]);
  });
});

describe("tooltips", () => {
  it("names each setting of a group on its own line", () => {
    const [graph] = visibleGroups("git", () => true, "graph");
    expect(groupTooltip(graph)).toBe("Graph\n• Graph width\n• Refs drawn");
  });

  it("summarises a page by group", () => {
    const text = sectionTooltip("Commit graph", visibleGroups("git", () => true, "graph"));
    expect(text.split("\n")).toEqual([
      "Commit graph",
      "Graph: Graph width, Refs drawn",
      "Authors: Author avatars, GitHub profile pictures",
    ]);
  });

  it("names a group of one by its setting alone, never as a heading over itself", () => {
    const [density] = visibleGroups("appearance", (id) => id === "density");
    expect(groupTooltip(density)).toBe("Density");
    expect(sectionTooltip("Repository hygiene", visibleGroups("git", () => true, "hygiene"))).toBe(
      "Repository hygiene\nHygiene defaults\nGlobal build cleaner",
    );
    // A shortened group label still shows the setting's full name on hover.
    const [hide] = visibleGroups("workspace", (id) => id === "features-hide", "features");
    expect(groupTooltip(hide)).toBe("Hide interface elements");
    for (const group of visibleGroups("agents", () => true)) {
      const text = groupTooltip(group);
      expect(text.split("\n").length, group.label).toBe(group.settings.length === 1 ? 1 : group.settings.length + 1);
    }
  });

  it("is just the page name when a search leaves the page nothing", () => {
    expect(sectionTooltip("Git & code", [])).toBe("Git & code");
  });
});
