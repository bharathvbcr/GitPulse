// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import { splitRecipesStore, type SavedSplitRecipe } from "./splitRecipes";

const recipe = (id: string, name: string): SavedSplitRecipe => ({
  id,
  name,
  tree: { kind: "leaf", slot: 0 },
  panes: [{ slot: 0, label: "Shell", launcher: "shell" }],
  createdAt: 1,
});

describe("removing a saved split recipe", () => {
  afterEach(() => {
    for (const saved of splitRecipesStore.getAll()) splitRecipesStore.remove(saved.id);
  });

  it("removes only the recipe with that id, and nothing for an unknown id", () => {
    splitRecipesStore.save(recipe("r1", "Review"));
    splitRecipesStore.save(recipe("r2", "Build"));
    splitRecipesStore.remove("r1");
    expect(splitRecipesStore.getAll().map((r) => r.id)).toEqual(["r2"]);
    splitRecipesStore.remove("missing");
    expect(splitRecipesStore.getAll().map((r) => r.id)).toEqual(["r2"]);
  });
});
