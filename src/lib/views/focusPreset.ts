import type { ViewTab } from "../repos/persist";
import { viewDisabled } from "../features/clamp";
import { VIEW_NAV, type ViewNavItem } from "./viewNav";
import {
  sanitizeHiddenViews,
  visibleViewNav,
  type ViewVisibilityContext,
} from "./viewVisibility";

/**
 * One-click "Agent Focus" layout preset over `viewVisibility.ts`.
 *
 * Keeps Work and Mavi (Agents) plus the Terminal dock front and center while
 * hiding secondary Code, History, and Insights tabs from the header bar.
 * Exiting restores the user's exact pre-focus hidden-view list, active tab,
 * and dock state in one click.
 */
export const AGENT_FOCUS_VISIBLE_VIEWS: readonly ViewTab[] = ["work", "mavi"] as const;
export const AGENT_FOCUS_HIDDEN_VIEWS: readonly ViewTab[] = [
  "code",
  "history",
  "insights",
] as const;

export interface FocusPresetSnapshot {
  readonly previousHiddenViews: readonly ViewTab[];
  readonly previousActiveTab: ViewTab;
  readonly previousDockExpanded: boolean;
}

export interface FocusPresetState {
  readonly active: boolean;
  readonly hiddenViews: readonly ViewTab[];
  readonly activeTab: ViewTab;
  readonly dockExpanded: boolean;
  readonly snapshot: FocusPresetSnapshot | null;
}

export function createFocusPresetState(initial: {
  hiddenViews?: readonly ViewTab[];
  activeTab?: ViewTab;
  dockExpanded?: boolean;
}): FocusPresetState {
  return {
    active: false,
    hiddenViews: sanitizeHiddenViews(initial.hiddenViews ?? []),
    activeTab: initial.activeTab ?? "work",
    dockExpanded: initial.dockExpanded ?? true,
    snapshot: null,
  };
}

export function isAgentFocusActive(state: FocusPresetState): boolean {
  return state.active;
}

/**
 * Enters Agent Focus mode, snapshotting the current layout so it can be
 * restored in one click. If the user is currently on a secondary view, moves
 * focus to `preferredTab` (default `"work"`), falling back to `"work"` when
 * `view:mavi` is disabled in Rust's feature store. Never writes cosmetic
 * `hiddenViews` for views already disabled in `disabledFeatures`.
 */
export function enterAgentFocus(
  state: FocusPresetState,
  preferredTab: "work" | "mavi" = "work",
  disabledFeatures: readonly string[] = [],
): FocusPresetState {
  if (state.active) return state;
  const maviDisabled = viewDisabled("mavi", disabledFeatures);
  const resolvedPreferred: "work" | "mavi" =
    preferredTab === "mavi" && maviDisabled ? "work" : preferredTab;
  const keepCurrent =
    state.activeTab === "work" || (state.activeTab === "mavi" && !maviDisabled);
  const hiddenViews = AGENT_FOCUS_HIDDEN_VIEWS.filter(
    (tab) => !viewDisabled(tab, disabledFeatures),
  );
  return {
    active: true,
    hiddenViews,
    activeTab: keepCurrent ? state.activeTab : resolvedPreferred,
    dockExpanded: true,
    snapshot: {
      previousHiddenViews: sanitizeHiddenViews(state.hiddenViews),
      previousActiveTab: state.activeTab,
      previousDockExpanded: state.dockExpanded,
    },
  };
}

/**
 * Exits Agent Focus mode and restores the exact pre-focus hidden views,
 * active tab, and dock state.
 */
export function exitAgentFocus(state: FocusPresetState): FocusPresetState {
  if (!state.active) return state;
  const restored = state.snapshot;
  return {
    active: false,
    hiddenViews: restored ? sanitizeHiddenViews(restored.previousHiddenViews) : [],
    activeTab: restored?.previousActiveTab ?? state.activeTab,
    dockExpanded: restored?.previousDockExpanded ?? state.dockExpanded,
    snapshot: null,
  };
}

/** One-click toggle between Agent Focus and the user's normal layout. */
export function toggleAgentFocus(
  state: FocusPresetState,
  preferredTab: "work" | "mavi" = "work",
  disabledFeatures: readonly string[] = [],
): FocusPresetState {
  return state.active
    ? exitAgentFocus(state)
    : enterAgentFocus(state, preferredTab, disabledFeatures);
}

/**
 * Projects the visible header navigation items using `viewVisibility.ts`
 * so active-tab and conflict-pin invariants remain strictly enforced.
 */
export function getFocusVisibleNav(
  state: FocusPresetState,
  context: Partial<ViewVisibilityContext> = {},
  items: readonly ViewNavItem[] = VIEW_NAV,
): ViewNavItem[] {
  return visibleViewNav(
    state.hiddenViews,
    {
      activeTab: context.activeTab ?? state.activeTab,
      conflictedCount: context.conflictedCount ?? 0,
    },
    items,
  );
}
