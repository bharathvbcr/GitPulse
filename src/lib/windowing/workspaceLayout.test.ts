import { describe, expect, it } from "vitest";
import {
  MAX_DETACHED_PANES,
  MIN_PANE_RATIO,
  addPaneToLayout,
  createSinglePaneLayout,
  deleteSavedWorkspace,
  equalizeRatios,
  getSavedWorkspace,
  listActiveWorkspaces,
  listSavedWorkspaces,
  loadInitialWorkspaceLayout,
  normalizeRatios,
  registerActiveWorkspace,
  removePaneFromLayout,
  resizeAdjacentPanes,
  sanitizeLayout,
  saveWorkspaceLayout,
  switchPaneSurface,
  unregisterActiveWorkspace,
} from "./workspaceLayout";

function createMemoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear() {
      map.clear();
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null;
    },
    key(index: number) {
      return Array.from(map.keys())[index] ?? null;
    },
    removeItem(key: string) {
      map.delete(key);
    },
    setItem(key: string, value: string) {
      map.set(key, value);
    },
  };
}

describe("detached workspace layout model", () => {
  it("caps detached windows at three panes and equalizes ratios on add", () => {
    const one = createSinglePaneLayout("mavi", "/repo/app");
    expect(one.panes).toHaveLength(1);
    expect(one.ratios).toEqual([1]);

    const two = addPaneToLayout(one, "terminal");
    expect(two).not.toBeNull();
    expect(two!.panes.map((p) => p.surface)).toEqual(["mavi", "terminal"]);
    expect(two!.ratios).toEqual([0.5, 0.5]);

    const three = addPaneToLayout(two!, "files");
    expect(three).not.toBeNull();
    expect(three!.panes).toHaveLength(MAX_DETACHED_PANES);
    expect(three!.ratios.reduce((a, b) => a + b, 0)).toBeCloseTo(1, 5);

    const fourth = addPaneToLayout(three!, "diff");
    expect(fourth).toBeNull();
  });

  it("resizes adjacent panes while clamping both sides to MIN_PANE_RATIO", () => {
    const start = equalizeRatios(3);
    const nudged = resizeAdjacentPanes(start, 0, 0.1);
    expect(nudged[0]).toBeGreaterThan(start[0]);
    expect(nudged[1]).toBeLessThan(start[1]);
    expect(nudged[2]).toBeCloseTo(start[2], 5);
    expect(nudged.reduce((a, b) => a + b, 0)).toBeCloseTo(1, 5);

    const clamped = resizeAdjacentPanes(start, 0, -5);
    expect(clamped[0]).toBeGreaterThanOrEqual(MIN_PANE_RATIO - 1e-6);
    expect(clamped[1]).toBeGreaterThanOrEqual(MIN_PANE_RATIO - 1e-6);
    expect(clamped.reduce((a, b) => a + b, 0)).toBeCloseTo(1, 5);
  });

  it("removes panes and switches surfaces cleanly", () => {
    const one = createSinglePaneLayout("html-preview", "/repo/app", { filePath: "docs/index.html" });
    const two = addPaneToLayout(one, "diff")!;
    const switched = switchPaneSurface(two, two.panes[1].id, "repo-map");
    expect(switched.panes.map((p) => p.surface)).toEqual(["html-preview", "repo-map"]);

    const remaining = removePaneFromLayout(switched, switched.panes[0].id);
    expect(remaining).not.toBeNull();
    expect(remaining!.panes).toHaveLength(1);
    expect(remaining!.panes[0].surface).toBe("repo-map");
    expect(remaining!.ratios).toEqual([1]);

    const empty = removePaneFromLayout(remaining!, remaining!.panes[0].id);
    expect(empty).toBeNull();
  });

  it("persists and restores named layouts keyed by repository path", () => {
    const storage = createMemoryStorage();
    let layout = createSinglePaneLayout("mavi", "/repo/alpha", {
      id: "ws-agent-preview",
      name: "Agent + Preview",
    });
    layout = addPaneToLayout(layout, "terminal")!;
    layout = addPaneToLayout(layout, "files")!;
    layout = { ...layout, ratios: [0.45, 0.3, 0.25] };

    saveWorkspaceLayout(layout, storage);

    const alphaList = listSavedWorkspaces("/repo/alpha", storage);
    expect(alphaList).toHaveLength(1);
    expect(alphaList[0].name).toBe("Agent + Preview");
    expect(alphaList[0].panes.map((p) => p.surface)).toEqual(["mavi", "terminal", "files"]);
    expect(alphaList[0].ratios).toEqual([0.45, 0.3, 0.25]);

    expect(listSavedWorkspaces("/repo/beta", storage)).toEqual([]);

    const restored = loadInitialWorkspaceLayout(
      { kind: "workspace", layoutId: "ws-agent-preview", repoPath: "/repo/alpha" },
      storage,
    );
    expect(restored.id).toBe("ws-agent-preview");
    expect(restored.panes).toHaveLength(3);
    expect(restored.ratios).toEqual([0.45, 0.3, 0.25]);

    expect(getSavedWorkspace("ws-agent-preview", "/repo/alpha", storage)).not.toBeNull();
    deleteSavedWorkspace("ws-agent-preview", "/repo/alpha", storage);
    expect(getSavedWorkspace("ws-agent-preview", "/repo/alpha", storage)).toBeNull();
  });

  it("sanitizes corrupted or oversized persisted layouts", () => {
    const sanitized = sanitizeLayout({
      id: "ws-1",
      name: "Oversized",
      repoPath: "/repo/a",
      panes: [
        { id: "p1", surface: "diff" },
        { id: "p2", surface: "invalid-surface" },
        { id: "p3", surface: "terminal" },
        { id: "p4", surface: "files" },
        { id: "p5", surface: "tasks" },
      ],
      ratios: [0.9, 0.01, 0.01],
    });
    expect(sanitized).not.toBeNull();
    expect(sanitized!.panes).toHaveLength(MAX_DETACHED_PANES);
    expect(sanitized!.panes.map((p) => p.surface)).toEqual(["diff", "terminal", "files"]);
    expect(normalizeRatios(sanitized!.ratios, 3).every((r) => r >= MIN_PANE_RATIO - 1e-6)).toBe(true);
  });

  it("tracks active detached workspaces for cross-window docking", () => {
    const storage = createMemoryStorage();
    registerActiveWorkspace(
      {
        windowLabel: "waylode-popout-workspace-1",
        layoutId: "ws-1",
        name: "Monitor 2",
        repoPath: "/repo/alpha",
        paneCount: 2,
        surfaces: ["mavi", "terminal"],
      },
      storage,
    );
    const active = listActiveWorkspaces("/repo/alpha", storage);
    expect(active).toHaveLength(1);
    expect(active[0].windowLabel).toBe("waylode-popout-workspace-1");

    unregisterActiveWorkspace("waylode-popout-workspace-1", storage);
    expect(listActiveWorkspaces("/repo/alpha", storage)).toEqual([]);
  });
});
