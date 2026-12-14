import { afterEach, describe, expect, it, vi } from "vitest";
import {
  captureSplitRecipe,
  createSplitRecipesStore,
  materializeRecipeTree,
  sanitizeSavedSplitRecipes,
  splitRecipesStore,
  type SavedSplitRecipe,
  type SplitRecipesBackend,
} from "./splitRecipes";
import type { SplitNode } from "./splitTree";
import type { TerminalTab } from "./tabs";

afterEach(() => {
  splitRecipesStore.clear();
});

describe("splitRecipes", () => {
  it("captures a split tree with pane launchers, labels, and initial commands", () => {
    const root: SplitNode = {
      kind: "branch",
      id: "b1",
      direction: "row",
      ratio: 0.6,
      a: { kind: "leaf", paneId: "tab-1" },
      b: {
        kind: "branch",
        id: "b2",
        direction: "col",
        ratio: 0.5,
        a: { kind: "leaf", paneId: "tab-2" },
        b: { kind: "leaf", paneId: "tab-3" },
      },
    };
    const tabs: TerminalTab[] = [
      { id: "tab-1", launcher: "claude", title: "Planner", checkout: "/repo" },
      { id: "tab-2", launcher: "shell", title: "Tests", initialCommand: "cargo test", checkout: "/repo" },
      { id: "tab-3", launcher: "shell", title: "Logs", checkout: "/repo" },
    ];

    const recipe = captureSplitRecipe("Dev + Tests", root, tabs);
    expect(recipe).not.toBeNull();
    expect(recipe?.name).toBe("Dev + Tests");
    expect(recipe?.panes).toEqual([
      { slot: 0, label: "Planner", launcher: "claude" },
      { slot: 1, label: "Tests", launcher: "shell", initialCommand: "cargo test" },
      { slot: 2, label: "Logs", launcher: "shell" },
    ]);

    let seq = 0;
    const materialized = materializeRecipeTree(recipe!.tree, ["new-1", "new-2", "new-3"], () => `m-${++seq}`);
    expect(materialized).toEqual({
      kind: "branch",
      id: "m-1",
      direction: "row",
      ratio: 0.6,
      a: { kind: "leaf", paneId: "new-1" },
      b: {
        kind: "branch",
        id: "m-2",
        direction: "col",
        ratio: 0.5,
        a: { kind: "leaf", paneId: "new-2" },
        b: { kind: "leaf", paneId: "new-3" },
      },
    });
  });

  it("persists and sanitizes imported recipes", () => {
    const clean = sanitizeSavedSplitRecipes([
      {
        id: "r1",
        name: "Pair",
        tree: { kind: "branch", direction: "row", ratio: 0.5, a: { kind: "leaf", slot: 0 }, b: { kind: "leaf", slot: 1 } },
        panes: [
          { slot: 0, label: "Shell", launcher: "shell" },
          { slot: 1, label: "Claude", launcher: "claude" },
        ],
        createdAt: 1000,
      },
      { id: "bad", name: "Broken", tree: { kind: "leaf", slot: 99 }, panes: [] },
    ]);
    expect(clean).toHaveLength(1);
    splitRecipesStore.save(clean[0]);
    expect(splitRecipesStore.getAll()).toHaveLength(1);
    splitRecipesStore.remove("r1");
    expect(splitRecipesStore.getAll()).toHaveLength(0);
  });

  it("persists through the host backend across store restarts without touching localStorage", async () => {
    const getItemSpy = vi.fn();
    const setItemSpy = vi.fn();
    const originalDescriptor = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: { getItem: getItemSpy, setItem: setItemSpy },
    });
    try {
      let hostRecipes: SavedSplitRecipe[] = [];
      const backend: SplitRecipesBackend = {
        list: async () => [...hostRecipes],
        save: async (recipe) => {
          hostRecipes = [
            recipe,
            ...hostRecipes.filter((r) => r.name.toLowerCase() !== recipe.name.toLowerCase()),
          ];
        },
        remove: async (id) => {
          hostRecipes = hostRecipes.filter((r) => r.id !== id);
        },
        replaceAll: async (recipes) => {
          hostRecipes = [...recipes];
        },
      };

      const first = createSplitRecipesStore(backend);
      const recipe: SavedSplitRecipe = {
        id: "r-host",
        name: "Host Pair",
        tree: {
          kind: "branch",
          direction: "row",
          ratio: 0.5,
          a: { kind: "leaf", slot: 0 },
          b: { kind: "leaf", slot: 1 },
        },
        panes: [
          { slot: 0, label: "Shell", launcher: "shell" },
          { slot: 1, label: "Claude", launcher: "claude" },
        ],
        createdAt: 2000,
      };
      first.save(recipe);
      await Promise.resolve();

      // Simulate frontend restart: fresh store hydrates from host backend.
      const second = createSplitRecipesStore(backend);
      await second.hydrate();
      expect(second.getAll()).toEqual([recipe]);

      second.remove("r-host");
      await Promise.resolve();

      const third = createSplitRecipesStore(backend);
      await third.hydrate();
      expect(third.getAll()).toEqual([]);

      expect(getItemSpy).not.toHaveBeenCalled();
      expect(setItemSpy).not.toHaveBeenCalled();
    } finally {
      if (originalDescriptor) {
        Object.defineProperty(globalThis, "localStorage", originalDescriptor);
      } else {
        delete (globalThis as Record<string, unknown>).localStorage;
      }
    }
  });
});
