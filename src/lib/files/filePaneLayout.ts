// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/** The narrowest an editor group is drawn beside another one. */
export const EDITOR_GROUP_MIN_WIDTH = 300;

export interface EditorGroupLayout {
  /** `"single"`: only the active group is drawn; the others keep their tabs. */
  mode: "split" | "single";
  /** Width of each group in px, in order; empty in `"single"`. */
  widths: number[];
}

/**
 * Widths for editor groups with these shares. Groups below the minimum are
 * raised to it at the expense of the wider ones; when the minimums do not fit,
 * one group is shown at a time.
 */
export function resolveEditorGroupLayout(containerWidth: number, sizes: readonly number[]): EditorGroupLayout {
  const single: EditorGroupLayout = { mode: "single", widths: [] };
  if (sizes.length < 2 || !Number.isFinite(containerWidth)) return single;
  if (containerWidth < sizes.length * EDITOR_GROUP_MIN_WIDTH) return single;
  const share = sizes.map((size) => (Number.isFinite(size) && size > 0 ? size : 0));
  const total = share.reduce((sum, size) => sum + size, 0);
  const pinned = new Set<number>();
  for (;;) {
    const room = containerWidth - pinned.size * EDITOR_GROUP_MIN_WIDTH;
    const free = share.reduce((sum, size, at) => (pinned.has(at) ? sum : sum + size), 0);
    const widths = share.map((size, at) =>
      pinned.has(at) ? EDITOR_GROUP_MIN_WIDTH : total > 0 && free > 0 ? (room * size) / free : room / (sizes.length - pinned.size),
    );
    const short = widths.findIndex((width, at) => !pinned.has(at) && width < EDITOR_GROUP_MIN_WIDTH);
    if (short < 0) return { mode: "split", widths };
    pinned.add(short);
  }
}
