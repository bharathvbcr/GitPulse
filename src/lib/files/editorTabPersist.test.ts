// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { memoryStorage } from "../repos/persist";
import { moveTabToNextGroup, resizeEditorGroups, singleEditorGroup, splitEditorGroup, withGroupTabs } from "./editorGroups";
import { emptyEditorTabs, openDiffTab, openPinned } from "./editorTabs";
import {
  EDITOR_TAB_STORAGE_KEY,
  loadPersistedEditorGroups,
  loadPersistedEditorTabs,
  savePersistedEditorGroups,
  MAX_EDITOR_TABS,
  savePersistedEditorTabs,
} from "./editorTabPersist";

const repo = "/Users/dev/Code/GitPulse";

function files(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    path: `src/file-${index}.ts`,
    preview: index === count - 1,
  }));
}

describe("editor tab persistence", () => {
  it("restores open files and ignores a same-generation snapshot that drops half of them", () => {
    const storage = memoryStorage();
    expect(savePersistedEditorTabs(repo, { tabs: files(8), active: "src/file-3.ts" }, false, storage)).toBe(true);
    expect(savePersistedEditorTabs(repo, { tabs: files(4), active: "src/file-0.ts" }, false, storage)).toBe(false);
    const loaded = loadPersistedEditorTabs(repo, storage);
    expect(loaded?.tabs).toHaveLength(8);
    expect(loaded?.active).toBe("src/file-3.ts");
    expect(loaded?.tabs.filter((tab) => tab.preview).map((tab) => tab.path)).toEqual(["src/file-7.ts"]);
    // Draft text is never persisted; the open-file store holds it for the session.
    expect(loaded).not.toHaveProperty("drafts");
  });

  it("commits an explicit close", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, { tabs: files(6), active: "src/file-1.ts" }, false, storage);
    expect(savePersistedEditorTabs(repo, { tabs: files(2), active: "src/file-1.ts" }, true, storage)).toBe(true);
    expect(loadPersistedEditorTabs(repo, storage)?.tabs.map((tab) => tab.path)).toEqual([
      "src/file-0.ts",
      "src/file-1.ts",
    ]);
  });

  it("drops hostile paths and keeps one preview", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, {
      tabs: [
        { path: "../secrets.env", preview: false },
        { path: "/etc/passwd", preview: true },
        { path: "src/ok.ts", preview: true },
        { path: "src/also.ts", preview: true },
        { path: "bad\u0000name.ts", preview: false },
      ],
      active: "src/ok.ts",
    }, true, storage);
    const loaded = loadPersistedEditorTabs(repo, storage);
    expect(loaded?.tabs.map((tab) => tab.path)).toEqual(["src/ok.ts", "src/also.ts"]);
    expect(loaded?.tabs.filter((tab) => tab.preview)).toHaveLength(1);
  });

  it("does not adopt a prototype-polluting blob as tabs", () => {
    const storage = memoryStorage({
      [EDITOR_TAB_STORAGE_KEY]:
        '{"version":1,"repos":{"__proto__":{"polluted":true},"/Users/dev/Code/GitPulse":{"epoch":1,"tabs":[{"path":"src/a.ts","preview":false}],"active":"src/a.ts"}}}',
    });
    expect(({} as { polluted?: boolean }).polluted).toBeUndefined();
    expect(loadPersistedEditorTabs(repo, storage)?.tabs).toHaveLength(1);
  });

  it("caps a burst of files instead of growing without a bound", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, { tabs: files(MAX_EDITOR_TABS + 30), active: null }, true, storage);
    expect(loadPersistedEditorTabs(repo, storage)?.tabs).toHaveLength(MAX_EDITOR_TABS);
  });
});

describe("editor group persistence", () => {
  const open = (...paths: string[]) =>
    singleEditorGroup(paths.reduce((tabs, path) => openPinned(tabs, path), emptyEditorTabs()));

  it("restores groups, shares, the active group and diff tabs", () => {
    const storage = memoryStorage();
    let state = splitEditorGroup(open("a.ts", "b.ts"), "1", "b.ts");
    state = withGroupTabs(state, "2", (tabs) => openDiffTab(tabs, "a.ts"));
    state = resizeEditorGroups(state, 0, 700, [500, 500], 300);
    expect(savePersistedEditorGroups(repo, state, false, storage)).toEqual({ saved: true, omitted: 0 });
    expect(loadPersistedEditorGroups(repo, storage)).toEqual(state);
    // The flat list an older build reads still names every open file.
    expect(loadPersistedEditorTabs(repo, storage)?.tabs.map((tab) => tab.path)).toEqual(["a.ts", "b.ts"]);
  });

  it("reads a record from before groups as one group", () => {
    const storage = memoryStorage();
    storage.setItem(EDITOR_TAB_STORAGE_KEY, JSON.stringify({
      version: 1,
      repos: { [repo]: { epoch: 2, tabs: [{ path: "a.ts", preview: false }, { path: "b.ts", preview: true }], active: "b.ts" } },
    }));
    const loaded = loadPersistedEditorGroups(repo, storage);
    expect(loaded?.groups).toHaveLength(1);
    expect(loaded?.groups[0].tabs.active).toBe("b.ts");
    expect(loaded?.groups[0].tabs.tabs.map((tab) => tab.preview)).toEqual([false, true]);
  });

  it("does not let a snapshot that lost files from the groups close them, unless it is a close", () => {
    const storage = memoryStorage();
    const both = moveTabToNextGroup(open("a.ts", "b.ts"), "1", "b.ts");
    savePersistedEditorGroups(repo, both, false, storage);
    expect(savePersistedEditorGroups(repo, open("a.ts"), false, storage).saved).toBe(false);
    expect(loadPersistedEditorGroups(repo, storage)).toEqual(both);
    expect(savePersistedEditorGroups(repo, open("a.ts"), true, storage).saved).toBe(true);
    expect(loadPersistedEditorGroups(repo, storage)?.groups).toHaveLength(1);
  });

  it("saves a file that only moved to another group: nothing was closed", () => {
    const storage = memoryStorage();
    savePersistedEditorGroups(repo, open("a.ts", "b.ts"), false, storage);
    const moved = moveTabToNextGroup(open("a.ts", "b.ts"), "1", "b.ts");
    expect(savePersistedEditorGroups(repo, moved, false, storage).saved).toBe(true);
  });

  it("counts the tabs it could not keep", () => {
    const many = open(...Array.from({ length: MAX_EDITOR_TABS + 3 }, (_, index) => `f${index}.ts`));
    expect(savePersistedEditorGroups(repo, many, true, memoryStorage()).omitted).toBe(3);
  });

  it("drops damaged groups and keeps the rest", () => {
    const storage = memoryStorage();
    storage.setItem(EDITOR_TAB_STORAGE_KEY, JSON.stringify({
      version: 1,
      repos: { [repo]: { epoch: 0, tabs: [{ path: "a.ts" }], active: "a.ts", activeGroup: 9, groups: [
        { tabs: [{ path: "../../etc/passwd" }], active: 0, size: 0.5 },
        { tabs: [{ path: "a.ts" }], active: 7, size: "wide" },
      ] } },
    }));
    const loaded = loadPersistedEditorGroups(repo, storage);
    expect(loaded?.groups.map((group) => [group.tabs.active, group.size])).toEqual([["a.ts", 1]]);
    expect(loaded?.activeId).toBe(loaded?.groups[0].id);
  });
});
