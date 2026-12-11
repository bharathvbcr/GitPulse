import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";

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
  applyInterfaceFeatureClamp,
  clampGlobalSurface,
  clampSession,
  clampView,
  elementHidden,
  enabledSectionIds,
  fallbackSurfaceStop,
  featureReason,
  featureReasonForItem,
  reconcileDisabled,
  surfaceDisabled,
  viewDisabled,
  withFeatureState,
} from "./clamp";
import { buildMenuState, canDispatchMenuEvent } from "../desktop/menuState";
import { emptyProjected } from "../repos/projection";
import { createInterfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
import { buildCommands } from "../palette/catalog";
import { isShortcutCategoryEnabled } from "../components/ShortcutsModal.svelte";
import { requestTaskOpen, taskOpenRequest } from "../workbench/taskOpen";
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

describe("global surface clamping and central door gates", () => {
  it("clampGlobalSurface and applyInterfaceFeatureClamp are pure and preserve identity when unchanged", () => {
    expect(clampGlobalSurface("repository", ["surface:fleet", "surface:tasks", "surface:agents"])).toBe("repository");
    expect(clampGlobalSurface("fleet", ["surface:fleet"])).toBe("repository");
    expect(clampGlobalSurface("tasks", ["surface:tasks"])).toBe("repository");
    expect(clampGlobalSurface("agents", ["surface:agents"])).toBe("repository");
    expect(clampGlobalSurface("fleet", ["surface:agents"])).toBe("fleet");

    const raw = Object.freeze({ globalSurface: "fleet" as const, density: "comfortable" });
    expect(applyInterfaceFeatureClamp(raw, [])).toBe(raw);
    expect(applyInterfaceFeatureClamp(raw, ["surface:agents"])).toBe(raw);
    const clamped = applyInterfaceFeatureClamp(raw, ["surface:fleet"]);
    expect(clamped).toEqual({ globalSurface: "repository", density: "comfortable" });
    expect(raw.globalSurface).toBe("fleet");
  });

  it("interfaceStore clamps published globalSurface without overwriting localStorage and restores on re-enable", () => {
    const storeMap = new Map<string, string>();
    const prevWindow = (globalThis as { window?: unknown }).window;
    (globalThis as { window?: unknown }).window = {
      localStorage: {
        getItem: (key: string) => storeMap.get(key) ?? null,
        setItem: (key: string, value: string) => { storeMap.set(key, value); },
        removeItem: (key: string) => { storeMap.delete(key); },
      },
    };
    try {
      const features = writable<{ disabled: readonly string[] }>({ disabled: [] });
      const store = createInterfaceStore({ features });

      store.setGlobalSurface("fleet");
      store.flush();
      expect(get(store).globalSurface).toBe("fleet");
      const savedBefore = JSON.parse(storeMap.get("gitpulse_interface_prefs") ?? "{}");
      expect(savedBefore.globalSurface).toBe("fleet");

      // Disabling surface:fleet clamps subscribers to repository without touching persisted state.
      features.set({ disabled: ["surface:fleet"] });
      expect(get(store).globalSurface).toBe("repository");

      // Writes targeting disabled surfaces are ignored.
      store.setGlobalSurface("fleet");
      store.setFleetOpen(true);
      store.toggleFleet();
      expect(get(store).globalSurface).toBe("repository");

      features.set({ disabled: ["surface:fleet", "surface:tasks", "surface:agents"] });
      store.setTasksOpen(true);
      store.setAgentsOpen(true);
      expect(get(store).globalSurface).toBe("repository");

      store.flush();
      const savedWhileDisabled = JSON.parse(storeMap.get("gitpulse_interface_prefs") ?? "{}");
      expect(savedWhileDisabled.globalSurface).toBe("fleet");

      // Re-enabling surface:fleet restores the saved preference automatically.
      features.set({ disabled: [] });
      expect(get(store).globalSurface).toBe("fleet");
    } finally {
      if (prevWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        (globalThis as { window?: unknown }).window = prevWindow;
      }
    }
  });

  it("file-reveal-in-explorer is gated by view:code in featureReasonForItem and buildCommands", () => {
    expect(featureReasonForItem("file-reveal-in-explorer", ["view:code"])).toBe(DISABLED_REASON);
    expect(featureReasonForItem("file-reveal-in-explorer", [])).toBeUndefined();

    live.disabled = ["view:code"];
    const item = buildCommands(repoState("work"), () => {}).find((entry) => entry.id === "file-reveal-in-explorer");
    live.disabled = [];
    expect(item?.disabledReason).toBe(DISABLED_REASON);
  });

  it("canDispatchMenuEvent rejects focus-agent when surface:agents is disabled", () => {
    const repo = repoState("work");
    const enabledState = buildMenuState(repo, prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, []);
    const disabledState = buildMenuState(
      repo, prefs, "system", {}, false, undefined, undefined, 0, 0, undefined, ["surface:agents"],
    );
    expect(canDispatchMenuEvent({ id: "focus-agent", path: "term:s-1" }, enabledState, repo)).toBe(true);
    expect(canDispatchMenuEvent({ id: "focus-agent", path: "term:s-1" }, disabledState, repo)).toBe(false);
    expect(canDispatchMenuEvent({ id: "focus-agent" }, enabledState, repo)).toBe(false);
  });

  it("ShortcutsModal omits Diff, Tasks Board, and Fleet categories when their features are disabled", () => {
    expect(isShortcutCategoryEnabled("Diff", [])).toBe(true);
    expect(isShortcutCategoryEnabled("Diff", ["section:history:diff"])).toBe(false);
    expect(isShortcutCategoryEnabled("Diff", ["view:history"])).toBe(false);

    expect(isShortcutCategoryEnabled("Tasks Board", [])).toBe(true);
    expect(isShortcutCategoryEnabled("Tasks Board", ["surface:tasks"])).toBe(false);

    expect(isShortcutCategoryEnabled("Fleet", [])).toBe(true);
    expect(isShortcutCategoryEnabled("Fleet", ["surface:fleet"])).toBe(false);

    expect(isShortcutCategoryEnabled("Workspace & Tabs", ["surface:fleet", "surface:tasks", "view:history"])).toBe(true);
  });

  it("RepoTabBar fallbackStop picks the first enabled and visible surface tab or null", () => {
    expect(fallbackSurfaceStop([], [])).toBe("fleet");
    expect(fallbackSurfaceStop(["surface:fleet"], [])).toBe("agents");
    expect(fallbackSurfaceStop(["surface:fleet", "surface:agents"], [])).toBe("tasks");
    expect(fallbackSurfaceStop(["surface:fleet"], ["agents"])).toBe("tasks");
    expect(fallbackSurfaceStop(["surface:fleet", "surface:agents", "surface:tasks"], [])).toBeNull();
    expect(fallbackSurfaceStop([], ["fleet", "agents", "tasks"])).toBeNull();
  });

  it("requestTaskOpen rejects without queueing when surface:tasks is disabled", () => {
    live.disabled = ["surface:tasks"];
    try {
      expect(() => requestTaskOpen("task_123")).toThrow(DISABLED_REASON);
      expect(get(taskOpenRequest)).toBeNull();
    } finally {
      live.disabled = [];
    }
  });
});
