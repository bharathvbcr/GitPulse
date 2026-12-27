// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import type { PopoutDiffSelection } from "../windowing/popoutSelection";
import {
  createSymbolNavigationStore,
  isOriginSelection,
  type SymbolJumpOrigin,
} from "./symbolNavigationStore";

const selection: PopoutDiffSelection = {
  kind: "commit",
  filePath: "src/a.ts",
  commitId: "abc",
  parentIndex: 2,
  compareBase: null,
  staged: false,
};

const from = (symbolName: string): SymbolJumpOrigin => ({
  repoPath: "/repo",
  selection,
  filePath: "src/a.ts",
  symbolName,
  viewMode: "split",
  unifiedScroll: 0,
  splitScroll: 640,
});

describe("symbolNavigationStore", () => {
  it("offers the diff a jump left, once", () => {
    const store = createSymbolNavigationStore();
    expect(store.goBack()).toBeNull();
    store.leave(from("alpha"));
    expect(get(store.origin)?.symbolName).toBe("alpha");
    expect(store.goBack()?.splitScroll).toBe(640);
    expect(get(store.origin)).toBeNull();
    expect(store.goBack()).toBeNull();
    expect(store.consumeRestore()?.selection).toEqual(selection);
    expect(store.consumeRestore()).toBeNull();
  });

  it("keeps only the newest jump, and a jump cancels a return still on its way", () => {
    const store = createSymbolNavigationStore();
    store.leave(from("alpha"));
    store.goBack();
    store.leave(from("beta"));
    store.leave(from("gamma"));
    expect(get(store.restore)).toBeNull();
    expect(store.goBack()?.symbolName).toBe("gamma");
    expect(store.goBack()).toBeNull();
  });

  it("forgets the way back without touching a return in progress", () => {
    const store = createSymbolNavigationStore();
    store.leave(from("alpha"));
    store.goBack();
    store.forget();
    expect(get(store.restore)?.symbolName).toBe("alpha");
    store.leave(from("beta"));
    store.forget();
    expect(store.goBack()).toBeNull();
  });

  it("matches the exact diff only", () => {
    const origin = from("alpha");
    expect(isOriginSelection(origin, "/repo", { ...selection })).toBe(true);
    expect(isOriginSelection(origin, "/other", selection)).toBe(false);
    expect(isOriginSelection(origin, "/repo", null)).toBe(false);
    for (const change of [
      { kind: "file" as const },
      { filePath: "src/b.ts" },
      { commitId: "def" },
      { parentIndex: null },
      { compareBase: "base" },
      { staged: true },
    ]) {
      expect(isOriginSelection(origin, "/repo", { ...selection, ...change })).toBe(false);
    }
  });
});

describe("the way back is wired at both ends", () => {
  const read = (name: string) => readFileSync(new URL(`../components/${name}`, import.meta.url), "utf8");
  const diff = read("DiffViewer.svelte");
  const file = read("FileViewer.svelte");

  it("records the diff before the jump replaces its selection", () => {
    const jump = diff.slice(diff.indexOf("async function jumpToDiffSymbol"));
    const leave = jump.indexOf("symbolNavigationStore.leave(");
    expect(leave).toBeGreaterThan(-1);
    expect(leave).toBeLessThan(jump.indexOf("repoStore.selectFilePath(resolved.filePath)"));
  });

  it("restores after the effect that resets the scroll for a new selection", () => {
    const reset = diff.indexOf("void viewSelectionKey;");
    const restore = diff.indexOf("symbolNavigationStore.consumeRestore()");
    expect(reset).toBeGreaterThan(-1);
    expect(restore).toBeGreaterThan(reset);
  });

  it("selects the diff again and shows it, from the Code page", () => {
    expect(file).toContain('data-testid="file-return-to-diff"');
    expect(file).toContain("symbolNavigationStore.goBack()");
    expect(file).toContain("showPopoutSelection(repoStore, from.selection)");
  });
});
