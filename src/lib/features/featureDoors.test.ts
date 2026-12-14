import { describe, expect, it, vi } from "vitest";

const live = vi.hoisted(() => ({ disabled: [] as string[] }));
vi.mock("./featureStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./featureStore")>()),
  disabledFeatures: () => live.disabled,
}));
import { FEATURE_CATALOG, PINNED_FEATURES, isPinned } from "./catalog";
import {
  DISABLED_REASON,
  applyFeatureClamp,
  clampSession,
  clampView,
  enabledSectionIds,
  featureReason,
  featureReasonForItem,
  reconcileDisabled,
  surfaceDisabled,
  viewDisabled,
  withFeatureState,
} from "./clamp";
import { buildMenuState } from "../desktop/menuState";
import { emptyProjected } from "../repos/projection";
import type { InterfacePrefs } from "../stores/interfaceStore";
import { buildCommands } from "../palette/catalog";
import { VIEW_NAV } from "../views/viewNav";
import { sectionForChord, sectionShortcutRows, viewShortcutRows } from "../views/viewShortcuts";
import { visibleViewNav } from "../views/viewVisibility";
import { runRegisteredAction } from "../palette/actionRegistry";
import { resolveKeymap } from "../keyboard/keymap";
import { defaultSectionFor, sectionsFor, VIEW_REGISTRY } from "../views/viewRegistry";
import { isViewTab, type ViewTab } from "../repos/persist";

// Views and sections are derived from the registry; surfaces and hides have
// their own door tests below, and background work has Rust's.
const OPTIONAL = FEATURE_CATALOG.filter(
  (entry) => entry.kind === "view" || entry.kind === "section",
);

function viewAndSection(id: string): { view: ViewTab; section: string | null } {
  const [kind, view, section] = id.split(":");
  if (!isViewTab(view)) throw new Error(`bad view in ${id}`);
  return { view, section: kind === "section" ? section : null };
}

function repoState(activeTab: ViewTab) {
  return {
    ...emptyProjected(),
    currentPath: "/tmp/repo",
    activeTab,
    openTabs: [],
  };
}

const prefs = { globalSurface: "repository" } as unknown as InterfacePrefs;

function menuEnabled(disabled: string[], tab: ViewTab = "work"): string[] {
  return buildMenuState(
    repoState(tab), prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, disabled,
  ).enabled;
}

describe("every catalog id closes every door (SC-001)", () => {
  it("covers the registry: each non-pinned view and each non-pinned section", () => {
    const expected = Object.values(VIEW_REGISTRY).flatMap((view) => [
      ...(isPinned(`view:${view.id}`) ? [] : [`view:${view.id}`]),
      ...sectionsFor(view.id)
        .filter((section) => !isPinned(`section:${view.id}:${section.id}`))
        .map((section) => `section:${view.id}:${section.id}`),
    ]);
    expect(OPTIONAL.map((entry) => entry.id)).toEqual(expected);
    expect(OPTIONAL.length).toBeGreaterThan(0);
  });

  it.each(OPTIONAL.map((entry) => [entry.id]))("%s", (id) => {
    const { view, section } = viewAndSection(id);
    const disabled = [id];

    // clamp
    if (section === null) {
      expect(clampView(view, null, disabled)).toEqual({ tab: "work", section: "overview" });
    } else {
      expect(clampView(view, section, disabled)).toEqual({
        tab: view,
        section: defaultSectionFor(view),
      });
    }

    // palette
    const paletteId = section === null ? view : `${view}:${section}`;
    expect(featureReasonForItem(paletteId, disabled)).toBe(DISABLED_REASON);
    live.disabled = disabled;
    const item = buildCommands(repoState("work"), () => {}).find((entry) => entry.id === paletteId);
    live.disabled = [];
    expect(item, `palette item ${paletteId}`).toBeDefined();
    expect(item?.disabledReason).toBe(DISABLED_REASON);
    const open = buildCommands(repoState("work"), () => {}).find((entry) => entry.id === paletteId);
    expect(open?.disabledReason).not.toBe(DISABLED_REASON);

    // native menu
    const enabled = menuEnabled(disabled);
    if (section === null) {
      expect(enabled).not.toContain(`tab-${view}`);
      for (const s of sectionsFor(view)) expect(enabled).not.toContain(`section:${view}:${s.id}`);
    } else {
      expect(enabled).not.toContain(id);
      expect(enabled).toContain(`tab-${view}`);
    }
    expect(menuEnabled([])).toContain(section === null ? `tab-${view}` : id);

    // header
    const header = visibleViewNav([], { activeTab: "work" }, VIEW_NAV, disabled).map((i) => i.id);
    expect(header.includes(view)).toBe(section !== null);

    // shortcuts
    const label = VIEW_REGISTRY[view].label;
    const rows = viewShortcutRows("macos", disabled).map((row) => row.description);
    expect(rows.includes(`Open ${label}`)).toBe(section !== null);
    const sectionLabel = sectionsFor(view).find((s) => s.id === section)?.label;
    const sectionRows = sectionShortcutRows(disabled).map((row) => row.description).join("\n");
    if (sectionLabel) expect(sectionRows).not.toContain(sectionLabel);
    if (section === null) expect(sectionRows).not.toContain(`${label} sections`);
  });
});

describe("pinned ids (Tier 1 Core Capabilities) are never disableable", () => {
  it.each(PINNED_FEATURES.map((entry) => [entry.id]))("%s", (id) => {
    expect(isPinned(id)).toBe(true);
    expect(reconcileDisabled([id])).toEqual([]);
    expect(withFeatureState([], id, false)).toEqual([]);
    expect(featureReason(id, [id])).toBeUndefined();
    if (id.startsWith("view:") || id.startsWith("section:")) {
      const { view, section } = viewAndSection(id);
      expect(viewDisabled(view, [id])).toBe(false);
      expect(clampView(view, section, [id])).toEqual({
        tab: view,
        section: section ?? clampView(view, null, []).section,
      });
      expect(menuEnabled([id])).toContain(section === null ? `tab-${view}` : id);
    } else if (id === "surface:agents") {
      expect(surfaceDisabled("agents", [id])).toBe(false);
      expect(featureReasonForItem("agents", [id])).toBeUndefined();
      expect(menuEnabled([id])).toContain("agents");
      expect(runRegisteredAction("surface.agents", [id])).toBe(true);
    } else if (id === "hide:terminal") {
      expect(featureReasonForItem("terminal-dock", [id])).toBeUndefined();
      expect(menuEnabled([id])).toContain("terminal-dock");
      expect(runRegisteredAction("dock.toggle", [id])).toBe(true);
    }
  });
});

describe("clamp keeps the persisted value", () => {
  it("never mutates its input and returns identity when nothing changes", () => {
    const sections = Object.freeze({ code: "map", insights: "coverage" });
    const out = clampSession("code", sections, ["section:code:map"]);
    expect(out.viewSections).toEqual({ code: "explorer", insights: "coverage" });
    expect(sections).toEqual({ code: "map", insights: "coverage" });
    expect(clampSession("code", sections, [])).toEqual({ activeTab: "code", viewSections: sections });
    expect(clampSession("code", sections, ["bg:ci-watch"]).viewSections).toBe(sections);
  });

  it("sends a disabled active view to Work → Overview, even from a remembered Work section", () => {
    const out = clampSession("code", { work: "remote" }, ["view:code"]);
    expect(out).toEqual({ activeTab: "work", viewSections: { work: "overview" } });
  });

  it("projects a restored session without mounting a disabled pane", () => {
    const state = { ...emptyProjected(), activeTab: "code" as const, viewSections: { code: "map" } };
    const clamped = applyFeatureClamp(state, ["view:code"]);
    expect(clamped.activeTab).toBe("work");
    expect(state.activeTab).toBe("code");
    expect(applyFeatureClamp(state, [])).toBe(state);
  });

  it("chords count the sections the bar shows", () => {
    const chord = (code: string) => ({ alt: true, ctrl: false, meta: false, shift: false, code });
    const off = ["section:insights:coverage"];
    expect(enabledSectionIds("insights", off)).toEqual(["pulse", "health", "storage"]);
    expect(sectionForChord("insights", chord("Digit2"), off)?.id).toBe("health");
    expect(sectionForChord("insights", chord("Digit2"))?.id).toBe("coverage");
    expect(sectionForChord("insights", chord("Digit4"), off)).toBeNull();
  });
});

describe("tray and Go fallbacks", () => {
  it("keeps History doors open even when a legacy disabled list names view:history", () => {
    const state = buildMenuState(
      repoState("work"), prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, ["view:history"],
    );
    expect(state.enabled).toContain("tab-history");
    expect(state.enabled).toContain("section:history:graph");
    expect(state.enabled).toContain("section:history:diff");
  });

  it("removes Insights doors when view:insights is turned off", () => {
    const state = buildMenuState(
      repoState("work"), prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, ["view:insights"],
    );
    expect(state.enabled).not.toContain("section:insights:pulse");
    const clean = buildMenuState(repoState("work"), prefs, "system", {}, false);
    expect(clean.enabled).toContain("section:insights:pulse");
  });
});

describe("reconcileDisabled", () => {
  it("drops unknown, pinned (Tier 1), duplicate and non-string entries", () => {
    expect(
      reconcileDisabled([
        "view:insights",
        "view:insights",
        "view:work",
        "view:history",
        "section:history:diff",
        "view:mavi",
        "surface:agents",
        "hide:terminal",
        "view:nope",
        3,
        "bg:ci-watch",
      ]),
    ).toEqual(["view:insights", "bg:ci-watch"]);
    expect(reconcileDisabled("view:insights")).toEqual([]);
  });
});

describe("hand-added palette doors follow their view", () => {
  it.each([
    ["code:search", "view:code"],
    ["code:blame", "view:code"],
  ])("%s is off with %s", (itemId, feature) => {
    live.disabled = [feature];
    const items = buildCommands(repoState("work"), () => {});
    live.disabled = [];
    expect(items.find((entry) => entry.id === itemId)?.disabledReason).toBe(DISABLED_REASON);
  });

  it.each([
    ["work:conflicts", "view:work"],
    ["history:head-moves", "view:history"],
    ["history:suspects", "view:history"],
    ["mavi:new", "view:mavi"],
    ["mavi:ask-file", "view:mavi"],
  ])("leaves Tier 1 door %s open even if the list names %s", (itemId, feature) => {
    live.disabled = [feature];
    const items = buildCommands(repoState("work"), () => {});
    live.disabled = [];
    expect(items.find((entry) => entry.id === itemId)?.disabledReason).not.toBe(DISABLED_REASON);
  });
});

describe("optional surface ids close the door to their plane", () => {
  it.each([["fleet"], ["tasks"]])("surface:%s", (name) => {
    const id = `surface:${name}`;
    expect(surfaceDisabled(name as "fleet", [id])).toBe(true);
    expect(surfaceDisabled(name as "fleet", [])).toBe(false);

    // palette
    expect(featureReasonForItem(name, [id])).toBe(DISABLED_REASON);
    expect(featureReasonForItem(name, [])).toBeUndefined();
    live.disabled = [id];
    const item = buildCommands(repoState("work"), () => {}).find((entry) => entry.id === name);
    live.disabled = [];
    expect(item?.disabledReason).toBe(DISABLED_REASON);

    // native menu (Tasks has no menu item of its own)
    if (name !== "tasks") {
      expect(menuEnabled([id])).not.toContain(name);
      expect(menuEnabled([])).toContain(name);
    }

    // shortcut cheat sheet and rebindable keys
    const binding = resolveKeymap({}, "macos").find((entry) => entry.id === `surface.${name}`);
    if (binding) expect(featureReason(binding.feature ?? "", [id])).toBe(DISABLED_REASON);

    // the action registry (palette mods, slot buttons, keymap) refuses it
    expect(runRegisteredAction(`surface.${name}`, [id])).toBe(false);
  });
});

describe("hide ids only hide, and terminal dock stays always open", () => {
  it("hide:terminal never closes any terminal dock door", () => {
    const disabled = ["hide:terminal"];
    expect(featureReason("hide:terminal", disabled)).toBeUndefined();
    expect(featureReasonForItem("terminal-dock", disabled)).toBeUndefined();
    expect(menuEnabled(disabled)).toContain("terminal-dock");
    expect(runRegisteredAction("dock.toggle", disabled)).toBe(true);
    const binding = resolveKeymap({}, "macos").find((entry) => entry.id === "dock.toggle");
    expect(binding?.feature).toBeUndefined();
  });

  it("hide:manvi and hide:host-load take no door away from any view, section or surface", () => {
    for (const hidden of [["hide:manvi"], ["hide:host-load"]]) {
      const enabled = menuEnabled(hidden);
      expect(enabled).toEqual(menuEnabled([]));
      for (const view of Object.values(VIEW_REGISTRY)) {
        expect(viewDisabled(view.id, hidden)).toBe(false);
      }
      expect(surfaceDisabled("agents", hidden)).toBe(false);
    }
  });
});
