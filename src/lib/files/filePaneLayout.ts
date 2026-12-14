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
  /** Whether the user requested a side-by-side secondary editor pane. */
  splitRequested?: boolean;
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
  secondaryEditorVisible: boolean;
}

const editorOnly = (mode: "unmeasured" | "compact", secondaryEditorVisible = false): FilePaneLayout => ({
  mode,
  explorerVisible: false,
  dashboardVisible: false,
  editorVisible: true,
  secondaryEditorVisible,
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
    splitRequested = false,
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
      secondaryEditorVisible:
        splitRequested && containerWidth >= 2 * FILE_EDITOR_MIN_WIDTH + requestedWidth,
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
      secondaryEditorVisible: false,
    };
  }
  const preferenceOrder: readonly FileSidePane[] =
    preferredPane === "explorer" ? ["explorer", "dashboard"] : ["dashboard", "explorer"];
  const singlePane = preferenceOrder.find((pane) =>
    pane === "explorer" ? canFitExplorer : canFitDashboard,
  );
  if (singlePane) {
    const railWidth = singlePane === "explorer" ? EXPLORER_FOOTPRINT : DASHBOARD_FOOTPRINT;
    return {
      mode: "single",
      explorerVisible: singlePane === "explorer",
      dashboardVisible: singlePane === "dashboard",
      editorVisible: true,
      secondaryEditorVisible:
        splitRequested && containerWidth >= 2 * FILE_EDITOR_MIN_WIDTH + railWidth,
    };
  }

  if (!compactPane || !compactPaneRequested) {
    return editorOnly("compact", splitRequested && containerWidth >= 2 * FILE_EDITOR_MIN_WIDTH);
  }
  return {
    mode: "compact",
    explorerVisible: compactPane === "explorer",
    dashboardVisible: compactPane === "dashboard",
    editorVisible: false,
    secondaryEditorVisible: false,
  };
}
