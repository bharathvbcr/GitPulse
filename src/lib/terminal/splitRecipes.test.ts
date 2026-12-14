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

  it("restores recipes from protocol-7 host even when localStorage is cleared", async () => {
    const hostRecipes = [
      {
        id: "host-r1",
        name: "Host Layout",
        tree: { kind: "branch", direction: "row", ratio: 0.5, a: { kind: "leaf", slot: 0 }, b: { kind: "leaf", slot: 1 } },
        panes: [
          { slot: 0, label: "Claude", launcher: "claude" },
          { slot: 1, label: "Tests", launcher: "shell" },
        ],
        createdAt: 2000,
      },
    ];
    splitRecipesStore.clear();
    expect(splitRecipesStore.getAll()).toEqual([]);

    const savedToHost: string[] = [];
    const hydrated = await splitRecipesStore.hydrateFromHost(
      async () => JSON.stringify(hostRecipes),
      async (json) => {
        savedToHost.push(json);
      },
    );

    expect(hydrated).toHaveLength(1);
    expect(hydrated[0].id).toBe("host-r1");
    expect(splitRecipesStore.getAll()[0].name).toBe("Host Layout");
    expect(savedToHost).toEqual([]);
  });

  it("migrates existing localStorage recipes to protocol-7 host on first connect when host is empty", async () => {
    const localRecipe = {
      id: "local-r1",
      name: "Migrated Pair",
      tree: { kind: "branch" as const, direction: "col" as const, ratio: 0.5, a: { kind: "leaf" as const, slot: 0 }, b: { kind: "leaf" as const, slot: 1 } },
      panes: [
        { slot: 0, label: "Shell", launcher: "shell" as const },
        { slot: 1, label: "Agent", launcher: "claude" as const },
      ],
      createdAt: 3000,
    };
    splitRecipesStore.save(localRecipe);

    const migrated: string[] = [];
    const hydrated = await splitRecipesStore.hydrateFromHost(
      async () => null,
      async (json) => {
        migrated.push(json);
      },
    );

    expect(hydrated).toHaveLength(1);
    expect(migrated).toHaveLength(1);
    expect(JSON.parse(migrated[0])[0].id).toBe("local-r1");
  });
});
