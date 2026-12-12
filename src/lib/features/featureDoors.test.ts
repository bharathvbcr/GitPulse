import { describe, expect, it, vi } from "vitest";

const live = vi.hoisted(() => ({ disabled: [] as string[] }));
vi.mock("./featureStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./featureStore")>()),
  disabledFeatures: () => live.disabled,
}));
import { FEATURE_CATALOG, PINNED_FEATURES, isPinned } from "./catalog";
import {
  DISABLED_REASON,
  HIDDEN_REASON,
  applyFeatureClamp,
  clampSession,
  clampView,
  elementHidden,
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
  it("covers the registry: each non-work view and each non-landing section", () => {
    const expected = Object.values(VIEW_REGISTRY).flatMap((view) => [
      ...(view.id === "work" ? [] : [`view:${view.id}`]),
      ...sectionsFor(view.id)
        .filter((section) => section.id !== defaultSectionFor(view.id))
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

describe("pinned ids are never disableable", () => {
  it.each(PINNED_FEATURES.map((entry) => [entry.id]))("%s", (id) => {
    expect(isPinned(id)).toBe(true);
    expect(reconcileDisabled([id])).toEqual([]);
    const { view, section } = viewAndSection(id);
    expect(viewDisabled(view, [id])).toBe(false);
    expect(clampView(view, section, [id])).toEqual({ tab: view, section: section ?? clampView(view, null, []).section });
    expect(menuEnabled([id])).toContain(section === null ? `tab-${view}` : id);
    expect(withFeatureState([], id, false)).toEqual([]);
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
  it("falls back to Work → Overview when History is off", () => {
    const state = buildMenuState(
      repoState("work"), prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, ["view:history"],
    );
    expect(state.enabled).not.toContain("section:history:graph");
    const clean = buildMenuState(repoState("work"), prefs, "system", {}, false);
    expect(clean.enabled).toContain("section:history:graph");
  });
});

describe("reconcileDisabled", () => {
  it("drops unknown, pinned, duplicate and non-string entries", () => {
    expect(
      reconcileDisabled(["view:mavi", "view:mavi", "view:work", "view:nope", 3, "bg:ci-watch"]),
    ).toEqual(["view:mavi", "bg:ci-watch"]);
    expect(reconcileDisabled("view:mavi")).toEqual([]);
  });
});

describe("hand-added palette doors follow their view", () => {
  it.each([
    ["history:head-moves", "view:history"],
    ["history:suspects", "view:history"],
    ["code:search", "view:code"],
    ["code:blame", "view:code"],
    ["mavi:new", "view:mavi"],
    ["mavi:ask-file", "view:mavi"],
  ])("%s is off with %s", (itemId, feature) => {
    live.disabled = [feature];
    const items = buildCommands(repoState("work"), () => {});
    live.disabled = [];
    expect(items.find((entry) => entry.id === itemId)?.disabledReason).toBe(DISABLED_REASON);
  });

  it("leaves Work's conflict door open even if the list names it", () => {
    live.disabled = ["view:work"];
    const items = buildCommands(repoState("work"), () => {});
    live.disabled = [];
    expect(items.find((entry) => entry.id === "work:conflicts")?.disabledReason).not.toBe(DISABLED_REASON);
  });
});

describe("surface ids close the door to their plane", () => {
  it.each([["fleet"], ["agents"], ["tasks"]])("surface:%s", (name) => {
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

  it("surface:browser disables terminal-new-browser with DISABLED_REASON", () => {
    const id = "surface:browser";
    expect(surfaceDisabled("browser", [id])).toBe(true);
    expect(surfaceDisabled("browser", [])).toBe(false);
    expect(featureReasonForItem("terminal-new-browser", [id])).toBe(DISABLED_REASON);
    expect(featureReasonForItem("terminal-new-browser", [])).toBeUndefined();

    live.disabled = [id];
    const item = buildCommands(repoState("work"), () => {}).find(
      (entry) => entry.id === "terminal-new-browser",
    );
    live.disabled = [];
    expect(item?.disabledReason).toBe(DISABLED_REASON);
  });
});

describe("hide ids only hide, and say so", () => {
  it("hide:terminal removes the dock toggle's doors with a hidden reason, not a turned-off one", () => {
    const disabled = ["hide:terminal"];
    expect(elementHidden("terminal", disabled)).toBe(true);
    expect(featureReason("hide:terminal", disabled)).toBe(HIDDEN_REASON);
    expect(featureReasonForItem("terminal-dock", disabled)).toBe(HIDDEN_REASON);
    expect(menuEnabled(disabled)).not.toContain("terminal-dock");
    expect(menuEnabled([])).toContain("terminal-dock");
    expect(runRegisteredAction("dock.toggle", disabled)).toBe(false);
    const binding = resolveKeymap({}, "macos").find((entry) => entry.id === "dock.toggle");
    expect(featureReason(binding?.feature ?? "", disabled)).toBe(HIDDEN_REASON);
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
