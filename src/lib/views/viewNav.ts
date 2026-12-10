import { isViewTab, VIEW_TABS, type ViewTab } from "../repos/persist";
import { DEFAULT_TERMINOLOGY_MODE, type TerminologyMode } from "../ui/copy/productCopy";
import { REGISTERED_VIEWS, viewLabel } from "./viewRegistry";

export interface ViewNavItem {
  id: ViewTab;
  label: string;
}

/**
 * Header view catalog, derived from the view registry — a flat list, because
 * there are five views and every one of them is a tab.
 *
 * It used to be groups: a "Work" strip of tabs plus "Inspect" and "More"
 * dropdowns, because fifteen views could not fit a title bar and something
 * had to fold. The consolidation removed the pressure rather than managing
 * it — a new panel is a *section* of the view that owns its subject now, not
 * a fifth top-level entry — so the grouping layer had one group left and the
 * dropdown branch had become unreachable. Both are gone: the header is the
 * five views, in registry order.
 */
export const VIEW_NAV: readonly ViewNavItem[] = REGISTERED_VIEWS.map((view) => ({
  id: view.id,
  label: view.label,
}));

export function viewNavTabs(items: readonly ViewNavItem[] = VIEW_NAV): ViewTab[] {
  return items.map((item) => item.id);
}

/**
 * Sanitizes a user-preferred header order: keeps valid unique ViewTab ids and
 * appends any remaining tabs in canonical registry order so every view stays
 * representable even after upgrades.
 */
export function sanitizeViewOrder(value: unknown): ViewTab[] {
  const ordered: ViewTab[] = [];
  const seen = new Set<ViewTab>();
  if (Array.isArray(value)) {
    for (const entry of value) {
      if (isViewTab(entry) && !seen.has(entry)) {
        seen.add(entry);
        ordered.push(entry);
      }
    }
  }
  for (const tab of VIEW_TABS) {
    if (!seen.has(tab)) {
      seen.add(tab);
      ordered.push(tab);
    }
  }
  return ordered;
}

/** Orders `items` according to `order`, appending unmentioned items in input order. */
export function orderedViewNav(
  order?: readonly ViewTab[],
  items: readonly ViewNavItem[] = VIEW_NAV,
): ViewNavItem[] {
  if (!order || order.length === 0) return [...items];
  const byId = new Map(items.map((item) => [item.id, item]));
  const result: ViewNavItem[] = [];
  const placed = new Set<ViewTab>();
  for (const id of order) {
    const item = byId.get(id);
    if (item && !placed.has(id)) {
      placed.add(id);
      result.push(item);
    }
  }
  for (const item of items) {
    if (!placed.has(item.id)) {
      result.push(item);
    }
  }
  return result;
}

/** True when the header lists every registered view exactly once. */
export function viewNavCoversAllTabs(items: readonly ViewNavItem[] = VIEW_NAV): boolean {
  const ids = viewNavTabs(items);
  if (ids.length !== VIEW_TABS.length) return false;
  const unique = new Set(ids);
  if (unique.size !== ids.length) return false;
  return VIEW_TABS.every((tab) => unique.has(tab));
}

export function viewNavItemFor(
  tab: ViewTab,
  items: readonly ViewNavItem[] = VIEW_NAV,
): ViewNavItem | undefined {
  return items.find((item) => item.id === tab);
}

/**
 * The header label, with the unresolved-conflict count on the tab that now
 * owns the resolver.
 *
 * The count used to hang off Resolve, which was its own view. Resolve is a
 * section of Work now, and the count moved with it rather than being dropped:
 * a merge parked mid-conflict has to be visible from the header, not only
 * after you open Work and read its section bar.
 */
export function formatViewTabLabel(
  item: ViewNavItem,
  conflictedCount = 0,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  const label = viewLabel(item.id, mode);
  if (item.id !== "work" || conflictedCount <= 0) return label;
  return `${label} (${conflictedCount})`;
}
