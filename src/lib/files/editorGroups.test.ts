// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { diffTabKey, openDiffTab, openPinned, openPreview, emptyEditorTabs, editorTabKey } from "./editorTabs";
import {
  activeEditorGroup,
  closeInGroup,
  createDocumentHolds,
  editorGroupHolder,
  editorTabMenuItems,
  filePathsOf,
  focusEditorGroup,
  groupById,
  moveEditorTab,
  moveTabToNextGroup,
  openFileToSide,
  rememberClosed,
  reopenClosedTab,
  resizeEditorGroups,
  shownFilePath,
  singleEditorGroup,
  splitEditorGroup,
  tabsToClose,
  withGroupTabs,
  type EditorGroupsState,
  type EditorTabAction,
} from "./editorGroups";

function open(...paths: string[]): EditorGroupsState {
  return singleEditorGroup(paths.reduce((tabs, path) => openPinned(tabs, path), emptyEditorTabs()));
}
const paths = (state: EditorGroupsState) => state.groups.map((group) => group.tabs.tabs.map((tab) => tab.path).join(" "));
const share = (state: EditorGroupsState) => state.groups.reduce((sum, group) => sum + group.size, 0);

describe("splitting", () => {
  it("shows the same file in a new active group to the right, up to three", () => {
    let state = splitEditorGroup(open("a", "b"), "1", "b");
    expect(paths(state)).toEqual(["a b", "b"]);
    expect(state.activeId).toBe("2");
    // Splitting the left one lands between the two, not at the end.
    state = splitEditorGroup(state, "1", "a");
    expect(state.groups.map((group) => group.id)).toEqual(["1", "3", "2"]);
    expect(share(state)).toBeCloseTo(1);
    expect(splitEditorGroup(state, "1", "a")).toBe(state);
  });

  it("keeps the split file as a tab, not a preview the next click would replace", () => {
    const state = splitEditorGroup(singleEditorGroup(openPreview(emptyEditorTabs(), "a")), "1", "a");
    expect(state.groups[1].tabs.tabs[0].preview).toBe(false);
    expect(state.groups[0].tabs.tabs[0].preview).toBe(true);
  });
});

describe("opening to the side", () => {
  it("makes a group on the right, then uses the next one, and leaves the file where it was", () => {
    let state = openFileToSide(open("a"), "a");
    expect(paths(state)).toEqual(["a", "a"]);
    expect(state.activeId).toBe("2");
    state = openFileToSide(focusEditorGroup(state, "1"), "b");
    expect(paths(state)).toEqual(["a", "a b"]);
    expect(state.activeId).toBe("2");
    state = openFileToSide(state, "c");
    expect(paths(state)).toEqual(["a", "a b", "c"]);
    // The last of three has nothing to its right, so it goes round.
    state = openFileToSide(state, "d");
    expect(paths(state)).toEqual(["a d", "a b", "c"]);
    expect(share(state)).toBeCloseTo(1);
  });

  it("opens in place in an empty editor", () => {
    expect(paths(openFileToSide(singleEditorGroup(), "a"))).toEqual(["a"]);
    expect(openFileToSide(open("a"), "")).toEqual(open("a"));
  });
});

describe("closing", () => {
  it("removes a group with its last tab, gives its room to the neighbour, and always keeps one", () => {
    let state = splitEditorGroup(open("a", "b"), "1", "b");
    state = closeInGroup(state, "2", ["b"]);
    expect(paths(state)).toEqual(["a b"]);
    expect(state.activeId).toBe("1");
    expect(share(state)).toBeCloseTo(1);
    state = closeInGroup(state, "1", ["a", "b"]);
    expect(paths(state)).toEqual([""]);
  });

  it("names the tabs each close action takes, in tab order", () => {
    const tabs = openDiffTab(activeEditorGroup(open("a", "b", "c")).tabs, "b");
    const dirty = (path: string) => path === "b";
    const taken = (action: EditorTabAction, key: string) => tabsToClose(tabs, action, key, dirty);
    const order = tabs.tabs.map(editorTabKey);
    expect(taken("close", "a")).toEqual(["a"]);
    expect(taken("close-others", "b")).toEqual(order.filter((key) => key !== "b"));
    expect(taken("close-right", "a")).toEqual(order.slice(order.indexOf("a") + 1));
    // The dirty file stays; its diff tab holds no edits, so it goes.
    expect(taken("close-saved", "a").sort()).toEqual(["a", "c", diffTabKey("b")].sort());
    expect(taken("close-all", "a")).toEqual(order);
    expect(taken("close", "gone")).toEqual([]);
  });

  it("reopens closed tabs last first, where they were", () => {
    const before = open("a", "b", "c");
    let closed = rememberClosed([], before.groups[0], ["a"]);
    let state = closeInGroup(before, "1", ["a"]);
    closed = rememberClosed(closed, state.groups[0], ["c"]);
    state = closeInGroup(state, "1", ["c"]);
    ({ state, closed } = reopenClosedTab(state, closed));
    expect(paths(state)).toEqual(["b c"]);
    ({ state, closed } = reopenClosedTab(state, closed));
    expect(paths(state)).toEqual(["a b c"]);
    expect(state.groups[0].tabs.active).toBe("a");
    expect(closed).toEqual([]);
    expect(reopenClosedTab(state, closed).state).toBe(state);
  });

  it("reopens into the active group when the tab's own group is gone", () => {
    const split = splitEditorGroup(open("a", "b"), "1", "b");
    const closed = rememberClosed([], split.groups[1], ["b"]);
    const alone = closeInGroup(closeInGroup(split, "2", ["b"]), "1", ["b"]);
    expect(paths(reopenClosedTab(alone, closed).state)).toEqual(["a b"]);
  });
});

describe("moving", () => {
  it("reorders within a strip by the gap the tab was dropped in", () => {
    const state = open("a", "b", "c");
    expect(paths(moveEditorTab(state, "1", "a", "1", 3))).toEqual(["b c a"]);
    expect(paths(moveEditorTab(state, "1", "c", "1", 0))).toEqual(["c a b"]);
    // Either gap beside the tab is where it already is.
    expect(paths(moveEditorTab(state, "1", "b", "1", 1))).toEqual(["a b c"]);
    expect(paths(moveEditorTab(state, "1", "b", "1", 2))).toEqual(["a b c"]);
  });

  it("moves between groups, merging with the same file and dropping a group it empties", () => {
    let state = splitEditorGroup(open("a", "b"), "1", "b");
    state = moveEditorTab(state, "1", "a", "2", 0);
    expect(paths(state)).toEqual(["b", "a b"]);
    expect(state.activeId).toBe("2");
    state = moveEditorTab(state, "1", "b", "2", 0);
    expect(paths(state)).toEqual(["b a"]);
    expect(state.groups[0].tabs.active).toBe("b");
  });

  it("moves to the next group, wrapping, and makes one when there is only one", () => {
    let state = moveTabToNextGroup(open("a", "b"), "1", "a");
    expect(paths(state)).toEqual(["b", "a"]);
    state = moveTabToNextGroup(state, "2", "a");
    expect(paths(state)).toEqual(["b a"]);
    const lone = open("a");
    expect(moveTabToNextGroup(lone, "1", "a")).toBe(lone);
  });
});

describe("resizing", () => {
  it("moves one divider, keeps both sides at the minimum and leaves the third group alone", () => {
    const state = splitEditorGroup(splitEditorGroup(open("a"), "1", "a"), "2", "a");
    const wide = resizeEditorGroups(state, 0, 9999, [400, 400, 400], 300);
    expect(wide.groups.map((group) => Math.round(group.size * 1200))).toEqual([500, 300, 400]);
    expect(resizeEditorGroups(state, 2, 400, [400, 400, 400], 300)).toBe(state);
  });
});

describe("what a group shows", () => {
  it("counts a diff tab as no file: it holds no document", () => {
    const state = withGroupTabs(open("a"), "1", (tabs) => openDiffTab(tabs, "b"));
    expect(shownFilePath(state.groups[0])).toBeNull();
    expect(filePathsOf(state.groups[0])).toEqual(["a"]);
  });

  it("focus names an existing group only", () => {
    const state = open("a");
    expect(focusEditorGroup(state, "3")).toBe(state);
    expect(groupById(state, "3")).toBeUndefined();
  });
});

describe("tab menu", () => {
  const ids = (items: { id: string; disabled?: boolean }[], off = false) =>
    items.filter((item) => !off || item.disabled).map((item) => item.id);
  const context = { groupId: "1", key: "a", isDirty: () => false, hasChanges: true, browsing: false, canReopen: true };

  it("offers every action, off where it would do nothing", () => {
    const items = editorTabMenuItems({ ...context, state: open("a"), hasChanges: false, canReopen: false });
    expect(ids(items)).toEqual([
      "close", "close-others", "close-right", "close-saved", "close-all", "reopen", "pin", "split-right",
      "move-next-group", "copy-path", "reveal", "open-changes", "send-file", "add-to-tray", "send-diff",
    ]);
    expect(ids(items, true)).toEqual([
      "close-others", "close-right", "reopen", "pin", "move-next-group", "open-changes", "send-diff",
    ]);
  });

  it("says why a fourth group is refused", () => {
    const three = splitEditorGroup(splitEditorGroup(open("a"), "1", "a"), "1", "a");
    const split = editorTabMenuItems({ ...context, state: three }).find((item) => item.id === "split-right");
    expect(split).toMatchObject({ disabled: true, hint: "3 groups at most" });
  });

  it("has no Git or agent rows for a browsed folder, and the file for a diff", () => {
    expect(ids(editorTabMenuItems({ ...context, state: open("a"), browsing: true })).at(-1)).toBe("reveal");
    const state = withGroupTabs(open("a"), "1", (tabs) => openDiffTab(tabs, "a"));
    const items = ids(editorTabMenuItems({ ...context, state, key: diffTabKey("a") }));
    expect(items).toContain("open-file");
    expect(items).not.toContain("open-changes");
  });
});

describe("document holds", () => {
  it("takes the new hold before letting the old one go, so a moved file is never unheld", () => {
    const log: string[] = [];
    const count = new Map<string, number>();
    let lowest = Infinity;
    const holds = createDocumentHolds((repo, path, holder) => {
      const key = `${repo}/${path}`;
      count.set(key, (count.get(key) ?? 0) + 1);
      log.push(`+${holder}`);
      return () => {
        count.set(key, count.get(key)! - 1);
        lowest = Math.min(lowest, count.get(key)!);
        log.push(`-${holder}`);
      };
    });
    holds.sync("/r", [{ groupId: "1", path: "a" }]);
    holds.sync("/r", [{ groupId: "1", path: "a" }]);
    holds.sync("/r", [{ groupId: "2", path: "a" }]);
    expect(log).toEqual([`+${editorGroupHolder("1")}`, `+${editorGroupHolder("2")}`, `-${editorGroupHolder("1")}`]);
    expect(lowest).toBe(1);
    holds.sync(null, []);
    expect(count.get("/r/a")).toBe(0);
  });
});
