import {
  hideFeatureId,
  isKnownFeature,
  isPinned,
  sectionFeatureId,
  surfaceFeatureId,
  viewFeatureId,
  type GlobalSurfaceName,
  type HideName,
} from "./catalog";
import type { ViewTab } from "../repos/persist";
import {
  defaultSectionFor,
  REGISTERED_VIEWS,
  resolveSection,
} from "../views/viewRegistry";

/** The reason every door gives for a feature that is off. */
export const DISABLED_REASON = "Turned off in Settings → Features";

/** The reason a door gives for an element hidden by a `hide:*` feature. */
export const HIDDEN_REASON = "Hidden in Settings → Features";

/** Palette items that open a global surface, by the surface they open. */
const SURFACE_ITEMS: Readonly<Record<string, GlobalSurfaceName>> = {
  fleet: "fleet",
  tasks: "tasks",
  agents: "agents",
};

/** Palette items that target a view without using a `<view>:` prefix. */
const VIEW_ITEMS: Readonly<Record<string, ViewTab>> = {
  "file-reveal-in-explorer": "code",
};

/** Global surface values: the repository workspace or one of the optional planes. */
export type ClampedGlobalSurface = "repository" | GlobalSurfaceName;

/** Surface tabs in header order, for keyboard focus fallback. */
const SURFACE_TAB_ORDER: readonly GlobalSurfaceName[] = ["fleet", "agents", "tasks"];

/**
 * Why a door for `id` is closed, or undefined when it is open. A `hide:*` id
 * says "hidden"; everything else says "turned off".
 */
export function featureReason(id: string, disabled: readonly string[]): string | undefined {
  if (!isFeatureDisabled(id, disabled)) return undefined;
  return id.startsWith("hide:") ? HIDDEN_REASON : DISABLED_REASON;
}

/** A disabled list is user data and may carry pinned ids; those never count. */
export function isFeatureDisabled(id: string, disabled: readonly string[]): boolean {
  return !isPinned(id) && disabled.includes(id);
}

/** True when a global surface (Fleet, Tasks, Agents) is turned off. */
export function surfaceDisabled(name: GlobalSurfaceName, disabled: readonly string[]): boolean {
  return isFeatureDisabled(surfaceFeatureId(name), disabled);
}

/** True when an interface element is hidden by a `hide:*` feature. */
export function elementHidden(name: HideName, disabled: readonly string[]): boolean {
  return isFeatureDisabled(hideFeatureId(name), disabled);
}

export function viewDisabled(view: ViewTab, disabled: readonly string[]): boolean {
  return isFeatureDisabled(viewFeatureId(view), disabled);
}

/** True when the section itself is off (not when only its view is). */
export function sectionOff(view: ViewTab, section: string, disabled: readonly string[]): boolean {
  return isFeatureDisabled(sectionFeatureId(view, section), disabled);
}

/** True when the section is unreachable: its view is off, or the section is. */
export function sectionDisabled(
  view: ViewTab,
  section: string,
  disabled: readonly string[],
): boolean {
  return viewDisabled(view, disabled) || sectionOff(view, section, disabled);
}

/** Views still on, in registry order. */
export function enabledViews(disabled: readonly string[]): ViewTab[] {
  return REGISTERED_VIEWS.map((view) => view.id).filter((id) => !viewDisabled(id, disabled));
}

/** The sections of `view` still on, in registry order. */
export function enabledSectionIds(view: ViewTab, disabled: readonly string[]): string[] {
  const entry = REGISTERED_VIEWS.find((candidate) => candidate.id === view);
  return (entry?.sections ?? [])
    .map((section) => section.id)
    .filter((id) => !sectionOff(view, id, disabled));
}

/**
 * A remembered section, moved to the view's landing section when it is off.
 * Null for a view that has no sections.
 */
export function clampSection(
  view: ViewTab,
  section: unknown,
  disabled: readonly string[],
): string | null {
  const resolved = resolveSection(view, section);
  if (resolved === null) return null;
  return sectionOff(view, resolved, disabled) ? defaultSectionFor(view) : resolved;
}

/**
 * Where a (view, section) pair lands once disabled features are subtracted.
 * A disabled view becomes Work → Overview; a disabled section becomes its
 * view's landing section. Pure: nothing it is given is mutated, so the
 * persisted value survives and re-enabling restores it.
 */
export function clampView(
  tab: ViewTab,
  section: unknown,
  disabled: readonly string[],
): { tab: ViewTab; section: string | null } {
  if (viewDisabled(tab, disabled)) {
    return { tab: "work", section: defaultSectionFor("work") };
  }
  return { tab, section: clampSection(tab, section, disabled) };
}

/**
 * The session's view state as it should be read: the active tab and the
 * per-view section map, both clamped. Returns the inputs themselves when
 * nothing changes, so an unchanged projection keeps its identity.
 */
export function clampSession(
  activeTab: ViewTab,
  viewSections: Readonly<Record<string, string>>,
  disabled: readonly string[],
): { activeTab: ViewTab; viewSections: Readonly<Record<string, string>> } {
  if (disabled.length === 0) return { activeTab, viewSections };
  let sections = viewSections;
  const put = (view: ViewTab, value: string) => {
    if (sections[view] === value) return;
    if (sections === viewSections) sections = { ...viewSections };
    (sections as Record<string, string>)[view] = value;
  };
  for (const view of REGISTERED_VIEWS) {
    const stored = viewSections[view.id];
    if (stored === undefined) continue;
    const clamped = clampSection(view.id, stored, disabled);
    if (clamped !== null) put(view.id, clamped);
  }
  const tab = viewDisabled(activeTab, disabled) ? "work" : activeTab;
  if (tab !== activeTab) put("work", defaultSectionFor("work") ?? "overview");
  return { activeTab: tab, viewSections: sections };
}

/**
 * Where a global surface lands once disabled features are subtracted.
 * Pure: returns `"repository"` when a non-repository surface is disabled so
 * persisted preferences stay intact and re-enabling restores them.
 */
export function clampGlobalSurface(
  surface: ClampedGlobalSurface,
  disabled: readonly string[],
): ClampedGlobalSurface {
  if (surface !== "repository" && surfaceDisabled(surface, disabled)) {
    return "repository";
  }
  return surface;
}

/**
 * First global surface tab that is both enabled and visible in the header,
 * or `null` when none remain. Used as the roving tabindex entry point when no
 * repository is open.
 */
export function fallbackSurfaceStop(
  disabled: readonly string[],
  hiddenSurfaces: readonly string[] = [],
): GlobalSurfaceName | null {
  for (const name of SURFACE_TAB_ORDER) {
    if (!surfaceDisabled(name, disabled) && !hiddenSurfaces.includes(name)) {
      return name;
    }
  }
  return null;
}

/**
 * A projected interface preference object with `globalSurface` clamped;
 * returns the input object unchanged when nothing is clamped.
 */
export function applyInterfaceFeatureClamp<
  T extends { globalSurface: ClampedGlobalSurface },
>(prefs: T, disabled: readonly string[]): T {
  const clamped = clampGlobalSurface(prefs.globalSurface, disabled);
  if (clamped === prefs.globalSurface) return prefs;
  return { ...prefs, globalSurface: clamped };
}

/** `disabled` with `id` turned on or off; pinned ids are never added. */
export function withFeatureState(
  disabled: readonly string[],
  id: string,
  on: boolean,
): string[] {
  const rest = disabled.filter((entry) => entry !== id);
  return on || isPinned(id) ? rest : [...rest, id];
}

/**
 * Why a palette item is unavailable because of Settings → Features, or
 * undefined. Item ids that start with a view id belong to that view; when the
 * next segment is one of its sections they belong to the section too, so the
 * hand-added doors (`history:head-moves`, `code:blame`, `mavi:new`) follow
 * their view without a list that can drift. The global surfaces and the dock
 * toggle are the only ids named here, because they belong to no view.
 */
export function featureReasonForItem(
  itemId: string,
  disabled: readonly string[],
): string | undefined {
  if (disabled.length === 0) return undefined;
  const surface = SURFACE_ITEMS[itemId];
  if (surface !== undefined) return surfaceDisabled(surface, disabled) ? DISABLED_REASON : undefined;
  const mappedView = VIEW_ITEMS[itemId];
  if (mappedView !== undefined) return viewDisabled(mappedView, disabled) ? DISABLED_REASON : undefined;
  if (itemId === "terminal-dock") return elementHidden("terminal", disabled) ? HIDDEN_REASON : undefined;
  const [head, next] = itemId.split(":");
  const view = REGISTERED_VIEWS.find((entry) => entry.id === head);
  if (!view) return undefined;
  if (viewDisabled(view.id, disabled)) return DISABLED_REASON;
  if (next !== undefined && sectionOff(view.id, next, disabled)) return DISABLED_REASON;
  return undefined;
}

/**
 * A projected state with its view fields clamped; the same object when nothing
 * is turned off for it. The session behind it is never touched.
 */
export function applyFeatureClamp<
  T extends { activeTab: ViewTab; viewSections: Readonly<Record<string, string>> },
>(state: T, disabled: readonly string[]): T {
  const clamped = clampSession(state.activeTab, state.viewSections, disabled);
  if (clamped.activeTab === state.activeTab && clamped.viewSections === state.viewSections) {
    return state;
  }
  return { ...state, ...clamped };
}

/**
 * Drops what cannot be a disabled feature: anything this build does not know
 * and anything pinned. Order follows the input, duplicates collapse.
 */
export function reconcileDisabled(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  for (const entry of raw) {
    if (typeof entry === "string" && isKnownFeature(entry) && !isPinned(entry)) seen.add(entry);
  }
  return [...seen];
}

/** Ids a build does not know. Rust keeps them on write, so a save must too. */
export function unknownDisabled(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  for (const entry of raw) {
    if (typeof entry === "string" && !isKnownFeature(entry) && !isPinned(entry)) seen.add(entry);
  }
  return [...seen];
}
