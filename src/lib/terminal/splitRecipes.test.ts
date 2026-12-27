// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import {
  captureSplitRecipe,
  materializeRecipeTree,
  sanitizeSavedSplitRecipes,
  splitRecipesStore,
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
      { slot: 1, label: "Tests", launcher: "shell", initialCommand: "cargo test", runs: true },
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

  it("does not take a command for a known one in a recipe that does not say so", () => {
    // Saved before: the command may have been read from a screen.
    const pane = (slot: number, extra: object) => ({ slot, label: "a", launcher: "shell", initialCommand: "make", ...extra });
    const [recipe] = sanitizeSavedSplitRecipes([{
      id: "r", name: "old", createdAt: 1, panes: [pane(0, {}), pane(1, { runs: true }), pane(2, { runs: "yes" })],
      tree: { kind: "branch", direction: "row", ratio: 0.5, a: { kind: "leaf", slot: 0 }, b: { kind: "leaf", slot: 1 } },
    }]);
    expect(recipe.panes.map((p) => p.runs)).toEqual([undefined, true, undefined]);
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
});

describe("a saved launcher in a recipe", () => {
  it("is captured and read back, so replay starts it and not a login shell", () => {
    const customLauncher = { id: "goose", label: "Goose" };
    const root: SplitNode = {
      kind: "branch",
      id: "b1",
      direction: "row",
      ratio: 0.5,
      a: { kind: "leaf", paneId: "tab-1" },
      b: { kind: "leaf", paneId: "tab-2" },
    };
    const recipe = captureSplitRecipe("Goose + Shell", root, [
      { id: "tab-1", launcher: "shell", title: null, launchName: "Goose", customLauncher },
      { id: "tab-2", launcher: "shell", title: null },
    ]);
    const [read] = sanitizeSavedSplitRecipes(JSON.parse(JSON.stringify([recipe])));
    expect(read?.panes[0]?.customLauncher).toEqual(customLauncher);
    expect(read?.panes[1]).not.toHaveProperty("customLauncher");
  });
});
