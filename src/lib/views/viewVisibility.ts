// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { isViewTab, type ViewTab } from "../repos/persist";
import { sectionDisabled, viewDisabled } from "../features/clamp";
import { orderedViewNav, VIEW_NAV, type ViewNavItem } from "./viewNav";
import { sectionsFor, type ViewSection } from "./viewRegistry";

/**
 * Which views and sections the header nav / section strip lists.
 *
 * The header and section bar are shortcut surfaces for *cosmetically hidden*
 * views/sections (`hiddenViews`, `hiddenSections`); *disabled* features
 * (Settings → Features, `features.disabled`) are removed from navigation,
 * shortcuts, menus, and palette entirely.
 */
export interface ViewVisibilityContext {
  /** The view currently on screen. */
  activeTab: ViewTab;
  /** Files still carrying conflict markers. */
  conflictedCount?: number;
  /** Preferred view tab ordering. */
  viewOrder?: readonly ViewTab[];
}

export interface SectionVisibilityContext {
  /** Currently active section inside `tab`. */
  activeSection?: string | null;
  /** Files still carrying conflict markers. */
  conflictedCount?: number;
}

/** Persisted hidden lists are user data: drop anything that is not a view. */
export function sanitizeHiddenViews(value: unknown): ViewTab[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<ViewTab>();
  for (const entry of value) {
    if (isViewTab(entry)) seen.add(entry);
  }
  return [...seen];
}

const MAX_HIDDEN_SECTIONS = 64;

/**
 * Sanitizes persisted `hiddenSections` (`"<view>:<section>"`), keeping only
 * real sections registered on a current view.
 */
export function sanitizeHiddenSections(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  for (const entry of value) {
    if (typeof entry !== "string") continue;
    const sep = entry.indexOf(":");
    if (sep <= 0) continue;
    const view = entry.slice(0, sep);
    const section = entry.slice(sep + 1);
    if (!isViewTab(view)) continue;
    if (!sectionsFor(view).some((s) => s.id === section)) continue;
    seen.add(`${view}:${section}`);
    if (seen.size >= MAX_HIDDEN_SECTIONS) break;
  }
  return [...seen];
}

/**
 * Why a view is on screen despite being hidden, or null when the preference
 * applies. Disabled views are never pinned unless they are currently active.
 */
export function pinnedVisibleReason(
  id: ViewTab,
  context: ViewVisibilityContext,
  disabled: readonly string[] = [],
): "active" | "conflicts" | null {
  if (id === context.activeTab) return "active";
  if (id === "work" && (context.conflictedCount ?? 0) > 0 && !viewDisabled(id, disabled)) {
    return "conflicts";
  }
  return null;
}

export function isViewVisible(
  id: ViewTab,
  hidden: readonly ViewTab[],
  context: ViewVisibilityContext,
  disabled: readonly string[] = [],
): boolean {
  // Turned off is not hidden: no pin brings a disabled view back.
  if (viewDisabled(id, disabled)) return false;
  if (pinnedVisibleReason(id, context, disabled)) return true;
  return !hidden.includes(id);
}

/** The header list with hidden and disabled views removed, in user order (or registry order). */
export function visibleViewNav(
  hidden: readonly ViewTab[],
  context: ViewVisibilityContext,
  items: readonly ViewNavItem[] = VIEW_NAV,
  disabled: readonly string[] = [],
): ViewNavItem[] {
  const ordered = orderedViewNav(context.viewOrder, items);
  return ordered.filter((item) => isViewVisible(item.id, hidden, context, disabled));
}

/** Why a section stays listed in the section bar even when cosmetically hidden. */
export function pinnedSectionReason(
  tab: ViewTab,
  sectionId: string,
  context: SectionVisibilityContext = {},
): "active" | "conflicts" | null {
  if (sectionId === context.activeSection) return "active";
  if (tab === "work" && sectionId === "overview" && (context.conflictedCount ?? 0) > 0) {
    return "conflicts";
  }
  return null;
}

/**
 * Whether a section is listed in the section bar. A section turned off in
 * Settings → Features (`disabled`) is never listed, whatever pins it; a
 * cosmetically hidden one is still listed while it is active or holds conflicts.
 */
export function isSectionVisible(
  tab: ViewTab,
  sectionId: string,
  hiddenSections: readonly string[],
  context: SectionVisibilityContext = {},
  disabled: readonly string[] = [],
): boolean {
  if (sectionDisabled(tab, sectionId, disabled)) return false;
  if (pinnedSectionReason(tab, sectionId, context)) return true;
  return !hiddenSections.includes(`${tab}:${sectionId}`);
}

export function visibleSectionsFor(
  tab: ViewTab,
  hiddenSections: readonly string[],
  context: SectionVisibilityContext = {},
  disabled: readonly string[] = [],
): ViewSection[] {
  return sectionsFor(tab).filter((section) =>
    isSectionVisible(tab, section.id, hiddenSections, context, disabled),
  );
}
