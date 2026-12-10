import { isViewTab, type ViewTab } from "../repos/persist";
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
 * Resolves a tab against `disabledFeatures`, falling back to `"work"` (which
 * is pinned and never disableable) when the requested tab is disabled.
 */
export function resolveFocusTab(
  tab: ViewTab,
  disabledFeatures: readonly string[] = [],
): ViewTab {
  return viewDisabled(tab, disabledFeatures) ? "work" : tab;
}

/**
 * Enters Agent Focus mode, snapshotting the current layout so it can be
 * restored in one click. If the user is currently on a secondary view, moves
 * focus to `preferredTab` (default `"work"`), guarded against `disabledFeatures`.
 */
export function enterAgentFocus(
  state: FocusPresetState,
  preferredTab: "work" | "mavi" = "work",
  disabledFeatures: readonly string[] = [],
): FocusPresetState {
  if (state.active) return state;
  const safePreferred = resolveFocusTab(preferredTab, disabledFeatures);
  const keepCurrent =
    (state.activeTab === "work" || state.activeTab === "mavi") &&
    !viewDisabled(state.activeTab, disabledFeatures);
  return {
    active: true,
    hiddenViews: [...AGENT_FOCUS_HIDDEN_VIEWS],
    activeTab: keepCurrent ? state.activeTab : safePreferred,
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
 * active tab (guarded against `disabledFeatures`), and dock state.
 */
export function exitAgentFocus(
  state: FocusPresetState,
  disabledFeatures: readonly string[] = [],
): FocusPresetState {
  if (!state.active) return state;
  const restored = state.snapshot;
  const targetTab = restored?.previousActiveTab ?? state.activeTab;
  return {
    active: false,
    hiddenViews: restored ? sanitizeHiddenViews(restored.previousHiddenViews) : [],
    activeTab: resolveFocusTab(targetTab, disabledFeatures),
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
    ? exitAgentFocus(state, disabledFeatures)
    : enterAgentFocus(state, preferredTab, disabledFeatures);
}

/** Defensively parses a persisted FocusPresetState snapshot from storage. */
export function parseFocusPresetState(raw: string | null): FocusPresetState | null {
  if (!raw) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  const rec = parsed as Record<string, unknown>;
  if (rec.active !== true) return null;
  const rawSnap =
    rec.snapshot && typeof rec.snapshot === "object" && !Array.isArray(rec.snapshot)
      ? (rec.snapshot as Record<string, unknown>)
      : null;
  if (!rawSnap) return null;
  const snapshot: FocusPresetSnapshot = {
    previousHiddenViews: sanitizeHiddenViews(rawSnap.previousHiddenViews),
    previousActiveTab: isViewTab(rawSnap.previousActiveTab) ? rawSnap.previousActiveTab : "work",
    previousDockExpanded: rawSnap.previousDockExpanded === true,
  };
  return {
    active: true,
    hiddenViews: sanitizeHiddenViews(
      Array.isArray(rec.hiddenViews) ? rec.hiddenViews : AGENT_FOCUS_HIDDEN_VIEWS,
    ),
    activeTab: isViewTab(rec.activeTab) ? rec.activeTab : "work",
    dockExpanded: rec.dockExpanded !== false,
    snapshot,
  };
}

export function serializeFocusPresetState(state: FocusPresetState): string | null {
  if (!state.active || !state.snapshot) return null;
  return JSON.stringify({
    active: true,
    hiddenViews: state.hiddenViews,
    activeTab: state.activeTab,
    dockExpanded: state.dockExpanded,
    snapshot: state.snapshot,
  });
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
