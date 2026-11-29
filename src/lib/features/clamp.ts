import { isPinned, sectionFeatureId, viewFeatureId, isKnownFeature } from "./catalog";
import type { ViewTab } from "../repos/persist";
import {
  defaultSectionFor,
  REGISTERED_VIEWS,
  resolveSection,
} from "../views/viewRegistry";

/** The reason every door gives for a feature that is off. */
export const DISABLED_REASON = "Turned off in Settings → Features";

/** A disabled list is user data and may carry pinned ids; those never count. */
export function isFeatureDisabled(id: string, disabled: readonly string[]): boolean {
  return !isPinned(id) && disabled.includes(id);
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
 * their view without a list that can drift.
 */
export function featureReasonForItem(
  itemId: string,
  disabled: readonly string[],
): string | undefined {
  if (disabled.length === 0) return undefined;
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
