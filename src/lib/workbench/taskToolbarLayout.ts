import type { AutomaticStatus } from "./client";

/**
 * Minimum available board width (workbench width minus any open side docks)
 * required to keep the 188px scope rail docked beside the board.
 *
 * Computing rail collapse from `workbenchWidth - dockWidth` instead of
 * `.board-main` width prevents collapse/expand oscillation because neither
 * term changes when the scope rail mounts or unmounts.
 */
export const RAIL_MIN_BOARD_PX = 860;

/**
 * Minimum `.board-main` width required to show the five Manvi toolbar
 * controls inline beside the board display controls on a single toolbar row.
 * Measured inline widths are ~421px (display group) + ~586px (Manvi group) +
 * gap/padding (~40px) ≈ 1047px, so 1060px keeps 1280×800 closed (~1080px)
 * inline while folding before any wrapping occurs at narrower widths.
 */
export const TOOLBAR_COMPACT_PX = 1060;

/**
 * Width available to the board area (scope rail + `.board-main`) after
 * subtracting any open side docks (`.editor-dock`, `WorkspaceEditor`).
 */
export function availableBoardWidth(workbenchWidth: number, dockWidth: number): number {
  if (!Number.isFinite(workbenchWidth) || workbenchWidth <= 0) return 0;
  const dock = Number.isFinite(dockWidth) && dockWidth > 0 ? dockWidth : 0;
  return Math.max(0, workbenchWidth - dock);
}

/**
 * Whether the scope rail must collapse into the header overlay toggle.
 * Returns `false` until the workbench has been measured (`workbenchWidth > 0`).
 */
export function isRailNarrow(workbenchWidth: number, dockWidth: number): boolean {
  if (!Number.isFinite(workbenchWidth) || workbenchWidth <= 0) return false;
  return availableBoardWidth(workbenchWidth, dockWidth) < RAIL_MIN_BOARD_PX;
}

/**
 * Whether `.board-main` is narrow enough that the secondary Manvi toolbar
 * controls should fold into the overflow menu trigger.
 * Returns `false` until `.board-main` has been measured (`boardMainWidth > 0`).
 */
export function isToolbarCompact(boardMainWidth: number): boolean {
  if (!Number.isFinite(boardMainWidth) || boardMainWidth <= 0) return false;
  return boardMainWidth < TOOLBAR_COMPACT_PX;
}

/**
 * Whether automatic Manvi enhancements are actively enabled or need attention
 * (as opposed to unstarted, disabled, or stopped).
 */
export function isAutomaticEnhancementsActive(status: AutomaticStatus | null): boolean {
  if (!status) return false;
  return status.state !== "disabled" && status.state !== "not_started" && status.state !== "stopped";
}

export interface ManviToolActivity {
  showCampaigns: boolean;
  showSuggest: boolean;
  showOrganize: boolean;
  /** Routines panel toggle; optional so older callers keep compiling. */
  showRoutines?: boolean;
  automaticStatus: AutomaticStatus | null;
}

/**
 * Counts how many folded Manvi tools are currently active so the overflow
 * trigger can surface an active indicator badge.
 */
export function countActiveManviTools(state: ManviToolActivity): number {
  return (
    (state.showCampaigns ? 1 : 0) +
    (state.showSuggest ? 1 : 0) +
    (state.showOrganize ? 1 : 0) +
    (state.showRoutines ? 1 : 0) +
    (isAutomaticEnhancementsActive(state.automaticStatus) ? 1 : 0)
  );
}
