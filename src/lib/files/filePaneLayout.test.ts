import { describe, expect, it } from "vitest";
import {
  FILE_DASHBOARD_WIDTH,
  FILE_EDITOR_MIN_WIDTH,
  FILE_EXPLORER_WIDTH,
  FILE_SIDE_CARD_GUTTERS,
  resolveFilePaneLayout,
} from "./filePaneLayout";

describe("resolveFilePaneLayout", () => {
  it("keeps a usable editor at 900px instead of mounting both fixed rails", () => {
    expect(resolveFilePaneLayout({
      containerWidth: 900,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    })).toEqual({
      mode: "single",
      explorerVisible: true,
      dashboardVisible: false,
      editorVisible: true,
      secondaryEditorVisible: false,
    });
  });

  it("shows both requested rails only when their widths leave the editor minimum", () => {
    const exactWideWidth = FILE_EXPLORER_WIDTH + FILE_DASHBOARD_WIDTH + 2 * FILE_SIDE_CARD_GUTTERS + FILE_EDITOR_MIN_WIDTH;
    const input = {
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "explorer" as const,
      compactPane: null,
    };

    expect(resolveFilePaneLayout({ ...input, containerWidth: exactWideWidth - 1 }).mode).toBe("single");
    expect(resolveFilePaneLayout({ ...input, containerWidth: exactWideWidth })).toEqual({
      mode: "wide",
      explorerVisible: true,
      dashboardVisible: true,
      editorVisible: true,
      secondaryEditorVisible: false,
    });
  });

  it("counts each side card's margins, so the editor keeps its minimum beside two floating cards", () => {
    // Each side pane is a gp-float-card: 6px of margin on either side. At the
    // bare sum of the widths, two cards would leave the editor 24px short.
    const bareSum = FILE_EXPLORER_WIDTH + FILE_DASHBOARD_WIDTH + FILE_EDITOR_MIN_WIDTH;
    const layout = resolveFilePaneLayout({
      containerWidth: bareSum,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    });
    expect(layout.mode).toBe("single");
    expect(layout.dashboardVisible).toBe(false);
    // One card at its bare width would leave the editor 12px short as well.
    expect(resolveFilePaneLayout({
      containerWidth: FILE_EXPLORER_WIDTH + FILE_EDITOR_MIN_WIDTH,
      explorerRequested: true,
      dashboardRequested: false,
      preferredPane: "explorer",
      compactPane: null,
    }).explorerVisible).toBe(false);
  });

  it("honors the requested single-pane priority when either rail can fit", () => {
    const dashboardFirst = resolveFilePaneLayout({
      containerWidth: 900,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "dashboard",
      compactPane: null,
    });
    expect(dashboardFirst.dashboardVisible).toBe(true);
    expect(dashboardFirst.explorerVisible).toBe(false);
    expect(dashboardFirst.editorVisible).toBe(true);

    // The preferred dashboard cannot fit here, so fall back to the narrower
    // requested explorer instead of unnecessarily hiding every side pane.
    const explorerFallback = resolveFilePaneLayout({
      containerWidth: FILE_EXPLORER_WIDTH + FILE_SIDE_CARD_GUTTERS + FILE_EDITOR_MIN_WIDTH,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "dashboard",
      compactPane: null,
    });
    expect(explorerFallback.explorerVisible).toBe(true);
    expect(explorerFallback.dashboardVisible).toBe(false);
  });

  it("lets an explicitly selected wider pane replace the editor when only the narrower rail fits", () => {
    expect(resolveFilePaneLayout({
      containerWidth: FILE_EXPLORER_WIDTH + FILE_SIDE_CARD_GUTTERS + FILE_EDITOR_MIN_WIDTH,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "dashboard",
      compactPane: "dashboard",
    })).toEqual({
      mode: "compact",
      explorerVisible: false,
      dashboardVisible: true,
      editorVisible: false,
      secondaryEditorVisible: false,
    });
  });

  it("uses a full-workspace side pane when no fixed rail can coexist with the editor", () => {
    const narrowWidth = FILE_EXPLORER_WIDTH + FILE_SIDE_CARD_GUTTERS + FILE_EDITOR_MIN_WIDTH - 1;
    const base = {
      containerWidth: narrowWidth,
      explorerRequested: true,
      dashboardRequested: true,
      preferredPane: "explorer" as const,
    };

    expect(resolveFilePaneLayout({ ...base, compactPane: null })).toEqual({
      mode: "compact",
      explorerVisible: false,
      dashboardVisible: false,
      editorVisible: true,
      secondaryEditorVisible: false,
    });
    expect(resolveFilePaneLayout({ ...base, compactPane: "explorer" })).toEqual({
      mode: "compact",
      explorerVisible: true,
      dashboardVisible: false,
      editorVisible: false,
      secondaryEditorVisible: false,
    });
    expect(resolveFilePaneLayout({ ...base, compactPane: "dashboard" })).toEqual({
      mode: "compact",
      explorerVisible: false,
      dashboardVisible: true,
      editorVisible: false,
      secondaryEditorVisible: false,
    });
  });

  it("never reveals a compact pane whose persisted preference is closed", () => {
    expect(resolveFilePaneLayout({
      containerWidth: 500,
      explorerRequested: false,
      dashboardRequested: true,
      preferredPane: "dashboard",
      compactPane: "explorer",
    })).toEqual({
      mode: "compact",
      explorerVisible: false,
      dashboardVisible: false,
      editorVisible: true,
      secondaryEditorVisible: false,
    });
  });

  it("fails safely to an editor-only layout before a finite width is measured", () => {
    for (const containerWidth of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(resolveFilePaneLayout({
        containerWidth,
        explorerRequested: true,
        dashboardRequested: true,
        preferredPane: "explorer",
        compactPane: "explorer",
      })).toEqual({
        mode: "unmeasured",
        explorerVisible: false,
        dashboardVisible: false,
        editorVisible: true,
        secondaryEditorVisible: false,
      });
    }
  });

  it("allocates a secondary editor pane only when 2 * FILE_EDITOR_MIN_WIDTH plus visible rails fit", () => {
    const explorerFootprint = FILE_EXPLORER_WIDTH + FILE_SIDE_CARD_GUTTERS;
    const exactSplitWithExplorer = 2 * FILE_EDITOR_MIN_WIDTH + explorerFootprint;

    expect(resolveFilePaneLayout({
      containerWidth: exactSplitWithExplorer - 1,
      explorerRequested: true,
      dashboardRequested: false,
      splitRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    })).toEqual({
      mode: "wide",
      explorerVisible: true,
      dashboardVisible: false,
      editorVisible: true,
      secondaryEditorVisible: false,
    });

    expect(resolveFilePaneLayout({
      containerWidth: exactSplitWithExplorer,
      explorerRequested: true,
      dashboardRequested: false,
      splitRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    })).toEqual({
      mode: "wide",
      explorerVisible: true,
      dashboardVisible: false,
      editorVisible: true,
      secondaryEditorVisible: true,
    });

    expect(resolveFilePaneLayout({
      containerWidth: 2 * FILE_EDITOR_MIN_WIDTH,
      explorerRequested: false,
      dashboardRequested: false,
      splitRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    }).secondaryEditorVisible).toBe(true);

    expect(resolveFilePaneLayout({
      containerWidth: 2 * FILE_EDITOR_MIN_WIDTH - 1,
      explorerRequested: false,
      dashboardRequested: false,
      splitRequested: true,
      preferredPane: "explorer",
      compactPane: null,
    }).secondaryEditorVisible).toBe(false);
  });
});
