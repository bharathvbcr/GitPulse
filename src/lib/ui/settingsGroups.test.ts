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
    const groups = visibleGroups("git-code", () => true);
    expect(groups.map((group) => group.label)).toEqual([
      "Graph",
      "Authors",
      "Opening a diff",
      "Code display",
      "Analysis",
      "Hygiene",
    ]);
    expect(groups[0].settings.map((entry) => entry.label)).toEqual(["Graph width", "Refs drawn"]);
  });

  it("omits Terminal from Appearance groups and keeps features-hide in Workspace Visibility", () => {
    const appearanceLabels = visibleGroups("appearance", () => true).map((group) => group.label);
    expect(appearanceLabels).not.toContain("Terminal");
    const visibility = visibleGroups("workspace", () => true).find(
      (group) => group.label === "Visibility",
    );
    expect(visibility?.settings.map((entry) => entry.id)).toEqual([
      "view-visibility",
      "features-hide",
    ]);
  });

  it("drops hidden members, and a group left with none", () => {
    const groups = visibleGroups("git-code", (id) => id === "github-avatars");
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
    const [graph] = visibleGroups("git-code", () => true);
    expect(groupTooltip(graph)).toBe("Graph\n• Graph width\n• Refs drawn");
  });

  it("summarises a page by group", () => {
    const text = sectionTooltip("Git & Code", visibleGroups("git-code", (id) =>
      ["graph-width", "ref-scope", "graph-avatars", "github-avatars"].includes(id),
    ));
    expect(text.split("\n")).toEqual([
      "Git & Code",
      "Graph: Graph width, Refs drawn",
      "Authors: Author avatars, GitHub profile pictures",
    ]);
  });

  it("names a group of one by its setting alone, never as a heading over itself", () => {
    const [density] = visibleGroups("appearance", (id) => id === "density");
    expect(groupTooltip(density)).toBe("Density");
    expect(
      sectionTooltip(
        "Terminal",
        visibleGroups("terminal", () => true),
      ),
    ).toBe("Terminal\nTerminal dock & default new tab\nDisplay & palette\nTerminal font size & scrollback\nTerminal input & rendering");
    expect(
      visibleGroups("git-code", () => true)
        .find((group) => group.label === "Hygiene")
        ?.settings.map((entry) => entry.id),
    ).toEqual(["default-clone-dir", "hygiene-defaults", "global-cleaner"]);
    // A label the pill shortens still shows the setting's full name on hover.
    const [hide] = visibleGroups("workspace", (id) => id === "features-hide");
    expect(groupTooltip(hide)).toBe("Hide interface elements");
    for (const group of visibleGroups("agents", () => true)) {
      const text = groupTooltip(group);
      expect(text.split("\n").length, group.label).toBe(group.settings.length === 1 ? 1 : group.settings.length + 1);
    }
  });

  it("is just the page name when a search leaves the page nothing", () => {
    expect(sectionTooltip("Git & Code", [])).toBe("Git & Code");
  });
});
