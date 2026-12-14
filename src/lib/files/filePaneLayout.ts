export const FILE_EXPLORER_WIDTH = 288;
export const FILE_DASHBOARD_WIDTH = 320;
export const FILE_EDITOR_MIN_WIDTH = 420;
/**
 * Each side pane is a floating card (`gp-float-card`, app.css) with a 6px
 * margin on either side, so it takes its width plus this much from the row.
 */
export const FILE_SIDE_CARD_GUTTERS = 12;
const EXPLORER_FOOTPRINT = FILE_EXPLORER_WIDTH + FILE_SIDE_CARD_GUTTERS;
const DASHBOARD_FOOTPRINT = FILE_DASHBOARD_WIDTH + FILE_SIDE_CARD_GUTTERS;

export type FileSidePane = "explorer" | "dashboard";
export type FilePaneLayoutMode = "unmeasured" | "wide" | "single" | "compact";

export interface FilePaneLayoutInput {
  containerWidth: number;
  explorerRequested: boolean;
  dashboardRequested: boolean;
  /** The side pane most recently requested by the user at an intermediate width. */
  preferredPane: FileSidePane;
  /** A side pane temporarily occupying the workspace when no rail can fit. */
  compactPane: FileSidePane | null;
}

export interface FilePaneLayout {
  mode: FilePaneLayoutMode;
  explorerVisible: boolean;
  dashboardVisible: boolean;
  editorVisible: boolean;
}

const editorOnly = (mode: "unmeasured" | "compact"): FilePaneLayout => ({
  mode,
  explorerVisible: false,
  dashboardVisible: false,
  editorVisible: true,
});

/**
 * Keep the editor usable before allocating either fixed-width side pane.
 * User preferences are inputs, not mutations: resizing never overwrites them.
 */
export function resolveFilePaneLayout(input: FilePaneLayoutInput): FilePaneLayout {
  const {
    containerWidth,
    explorerRequested,
    dashboardRequested,
    preferredPane,
    compactPane,
  } = input;
  if (!Number.isFinite(containerWidth) || containerWidth <= 0) {
    return editorOnly("unmeasured");
  }

  const requestedWidth =
    (explorerRequested ? EXPLORER_FOOTPRINT : 0) +
    (dashboardRequested ? DASHBOARD_FOOTPRINT : 0);
  if (containerWidth >= FILE_EDITOR_MIN_WIDTH + requestedWidth) {
    return {
      mode: "wide",
      explorerVisible: explorerRequested,
      dashboardVisible: dashboardRequested,
      editorVisible: true,
    };
  }

  const canFitExplorer =
    explorerRequested && containerWidth >= FILE_EDITOR_MIN_WIDTH + EXPLORER_FOOTPRINT;
  const canFitDashboard =
    dashboardRequested && containerWidth >= FILE_EDITOR_MIN_WIDTH + DASHBOARD_FOOTPRINT;
  const compactPaneRequested = compactPane === "explorer"
    ? explorerRequested
    : compactPane === "dashboard" ? dashboardRequested : false;
  const compactPaneCanFit = compactPane === "explorer" ? canFitExplorer : canFitDashboard;
  if (compactPane && compactPaneRequested && !compactPaneCanFit) {
    return {
      mode: "compact",
      explorerVisible: compactPane === "explorer",
      dashboardVisible: compactPane === "dashboard",
      editorVisible: false,
    };
  }
  const preferenceOrder: readonly FileSidePane[] =
    preferredPane === "explorer" ? ["explorer", "dashboard"] : ["dashboard", "explorer"];
  const singlePane = preferenceOrder.find((pane) =>
    pane === "explorer" ? canFitExplorer : canFitDashboard,
  );
  if (singlePane) {
    return {
      mode: "single",
      explorerVisible: singlePane === "explorer",
      dashboardVisible: singlePane === "dashboard",
      editorVisible: true,
    };
  }

  if (!compactPane || !compactPaneRequested) return editorOnly("compact");
  return {
    mode: "compact",
    explorerVisible: compactPane === "explorer",
    dashboardVisible: compactPane === "dashboard",
    editorVisible: false,
  };
}

/**
 * Available width for the editor region after deducting visible side panes.
 */
export function availableEditorWidth(
  containerWidth: number,
  layout: Pick<FilePaneLayout, "explorerVisible" | "dashboardVisible" | "editorVisible">,
): number {
  if (!layout.editorVisible || !Number.isFinite(containerWidth) || containerWidth <= 0) {
    return 0;
  }
  const rails =
    (layout.explorerVisible ? EXPLORER_FOOTPRINT : 0) +
    (layout.dashboardVisible ? DASHBOARD_FOOTPRINT : 0);
  return Math.max(0, containerWidth - rails);
}

/**
 * Maximum horizontal editor panes that can sit side-by-side while each pane
 * respects `FILE_EDITOR_MIN_WIDTH`. Always returns at least 1 when the editor
 * is visible (or unmeasured) so narrow windows collapse gracefully to the
 * focused group.
 */
export function maxVisibleEditorSplits(
  containerWidth: number,
  layout: Pick<FilePaneLayout, "mode" | "explorerVisible" | "dashboardVisible" | "editorVisible">,
): number {
  if (!layout.editorVisible) return 0;
  if (layout.mode === "unmeasured") return 1;
  const width = availableEditorWidth(containerWidth, layout);
  return Math.max(1, Math.floor(width / FILE_EDITOR_MIN_WIDTH));
}

