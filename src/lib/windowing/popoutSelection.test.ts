// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  openPopoutSelection,
  popoutSelectionFrom,
  readSelectionParams,
  showPopoutSelection,
  writeSelectionParams,
  type DiffSelectionState,
} from "./popoutSelection";

const nothing: DiffSelectionState = {
  selectionKind: "file",
  selectedFilePath: null,
  selectedCommitId: null,
  selectedCommitParentIndex: null,
  selectedCompareBase: null,
  selectedRangeFrom: null,
  selectedRangeTo: null,
  selectedStash: null,
  selectedIsStaged: false,
};

function fakeStore() {
  return {
    openRepo: vi.fn(async (_path: string) => true),
    selectFileDiff: vi.fn(async () => {}),
    selectCommitDiff: vi.fn(async () => {}),
    selectCommitFileDiff: vi.fn(async () => {}),
    selectRangeDiff: vi.fn(async () => {}),
    selectRangeFileDiff: vi.fn(async () => {}),
    selectStashDiff: vi.fn(async () => {}),
    selectStashFileDiff: vi.fn(async () => {}),
    selectCompareDiff: vi.fn(async () => {}),
    selectCompareFileDiff: vi.fn(async () => {}),
  };
}

type Call = Exclude<keyof ReturnType<typeof fakeStore>, "openRepo">;

const SELECTIONS: Array<[string, Partial<DiffSelectionState>, Call, unknown[]]> = [
  ["a changed file", { selectedFilePath: "src/a b&c.ts" }, "selectFileDiff", ["src/a b&c.ts", false]],
  ["a staged file", { selectedFilePath: "a.ts", selectedIsStaged: true }, "selectFileDiff", ["a.ts", true]],
  ["a commit", { selectionKind: "commit", selectedCommitId: "abc" }, "selectCommitDiff", ["abc", null]],
  [
    "a file against a merge's second parent",
    { selectionKind: "commit", selectedCommitId: "abc", selectedFilePath: "a.ts", selectedCommitParentIndex: 2 },
    "selectCommitFileDiff",
    ["abc", "a.ts", 2],
  ],
  [
    "a range",
    { selectionKind: "range", selectedRangeFrom: "main", selectedRangeTo: "feat/x" },
    "selectRangeDiff",
    ["main", "feat/x"],
  ],
  [
    "one file of a range",
    { selectionKind: "range", selectedRangeFrom: "main", selectedRangeTo: "feat/x", selectedFilePath: "a.ts" },
    "selectRangeFileDiff",
    ["main", "feat/x", "a.ts"],
  ],
  ["a stash entry", { selectionKind: "stash", selectedStash: "abc" }, "selectStashDiff", ["abc"]],
  [
    "one file of a stash entry",
    { selectionKind: "stash", selectedStash: "abc", selectedFilePath: "a.ts" },
    "selectStashFileDiff",
    ["abc", "a.ts"],
  ],
  [
    "a comparison",
    { selectionKind: "compare", selectedCompareBase: "old", selectedCommitId: "new" },
    "selectCompareDiff",
    ["old", "new"],
  ],
  [
    "one file of a comparison",
    { selectionKind: "compare", selectedCompareBase: "old", selectedCommitId: "new", selectedFilePath: "a.ts" },
    "selectCompareFileDiff",
    ["old", "new", "a.ts"],
  ],
];

describe("the diff a detached window opens on", () => {
  it.each(SELECTIONS)("shows %s again after the trip through the address", async (_name, state, call, args) => {
    const params = new URLSearchParams();
    writeSelectionParams(params, popoutSelectionFrom({ ...nothing, ...state })!);
    const read = readSelectionParams(new URLSearchParams(params.toString()));
    const store = fakeStore();
    await showPopoutSelection(store, read!);
    expect(store[call]).toHaveBeenCalledExactlyOnceWith(...args);
    const calls = Object.values(store).reduce((sum, fn) => sum + fn.mock.calls.length, 0);
    expect(calls).toBe(1);
  });

  it("carries nothing when nothing is selected or the address names no diff", () => {
    expect(popoutSelectionFrom(nothing)).toBeNull();
    for (const query of [
      "",
      "file=a.ts",
      "select=elsewhere&file=a.ts",
      "select=file",
      "select=commit&file=a.ts",
      "select=range&file=a.ts",
      "select=range&base=main",
      "select=range&commit=feat",
      "select=compare&commit=new",
      "select=stash&file=a.ts",
    ]) {
      expect(readSelectionParams(new URLSearchParams(query)), query).toBeNull();
    }
    expect(readSelectionParams(new URLSearchParams("select=commit&commit=abc&parent=-1"))?.parentIndex).toBeNull();
  });
});

describe("opening a detached diff", () => {
  const selection = popoutSelectionFrom({ ...nothing, selectedFilePath: "a.ts" })!;

  it("waits for the window's own boot, then opens the repository, then selects", async () => {
    const store = fakeStore();
    let boot = () => {};
    const done = openPopoutSelection(store, selection, {
      repoPath: "/work/app",
      currentPath: () => "/work/other",
      ready: () => new Promise((resolve) => (boot = resolve)),
      cancelled: () => false,
    });
    await Promise.resolve();
    expect(store.openRepo).not.toHaveBeenCalled();
    boot();
    await done;
    expect(store.openRepo).toHaveBeenCalledExactlyOnceWith("/work/app");
    expect(store.selectFileDiff).toHaveBeenCalledExactlyOnceWith("a.ts", false);
  });

  it("does not open a repository already on screen", async () => {
    const store = fakeStore();
    await openPopoutSelection(store, selection, {
      repoPath: "/work/app",
      currentPath: () => "/work/app",
      ready: async () => {},
      cancelled: () => false,
    });
    expect(store.openRepo).not.toHaveBeenCalled();
    expect(store.selectFileDiff).toHaveBeenCalledTimes(1);
  });

  it("selects nothing in another repository, or after the window closed", async () => {
    const refused = fakeStore();
    refused.openRepo.mockResolvedValue(false);
    await openPopoutSelection(refused, selection, {
      repoPath: "/work/app",
      currentPath: () => null,
      ready: async () => {},
      cancelled: () => false,
    });
    expect(refused.selectFileDiff).not.toHaveBeenCalled();

    const closed = fakeStore();
    await openPopoutSelection(closed, selection, {
      repoPath: "/work/app",
      currentPath: () => null,
      ready: async () => {},
      cancelled: () => true,
    });
    expect(closed.openRepo).not.toHaveBeenCalled();
    expect(closed.selectFileDiff).not.toHaveBeenCalled();
  });
});
