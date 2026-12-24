// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import { loadPinnedIndex, pinnedKey, saveRepoPins } from "../branches/pins";
import { clearEditorDraftRegistryForTests, recordEditorDrafts } from "../files/editorDraftRegistry";
import { loadPersistedEditorTabs, savePersistedEditorTabs } from "../files/editorTabPersist";
import type { TabRecord } from "../repos/tabModel";
import { reviewCommentsStore } from "../diff/reviewComments";
import { composerDraftStore, prReviewDraftKey } from "../stores/composerDraftStore";
import { splitLayoutKey } from "../terminal/reloadRestore";
import { followRelocation, notFollowedNotice, repairQuestion, unsavedIn, type TabHost } from "./relocate";

function memory() {
  const kept = new Map<string, string>();
  return {
    getItem: (key: string) => kept.get(key) ?? null,
    setItem: (key: string, value: string) => void kept.set(key, value),
    removeItem: (key: string) => void kept.delete(key),
  };
}

const tab = (id: string, path: string, rest: Partial<TabRecord> = {}): TabRecord => ({ id, path, pinned: false, ...rest });

/** Tabs that open and close as the store's do. */
function workspace(openTabs: TabRecord[], activeId: string | null, keepsOpen = false) {
  const state = { openTabs, activeId };
  const log: unknown[] = [];
  const messages = new Map<string, string>();
  const host: TabHost = {
    closeTab: async (id) => {
      log.push(["close", id]);
      if (keepsOpen) return;
      state.openTabs = state.openTabs.filter((open) => open.id !== id);
      messages.delete(id);
    },
    openRepo: async (path, extras) => {
      log.push(["open", path, extras]);
      state.openTabs = [...state.openTabs, tab(`at ${path}`, path)];
      return true;
    },
    commitDraft: { read: (id) => messages.get(id) ?? "", keep: (id, text) => void messages.set(id, text) },
  };
  return { host, tabs: () => state, log, messages };
}

const moved = { moved: [{ from: "/w/a", to: "/w/b" }], not_followed: [] };

afterEach(clearEditorDraftRegistryForTests);

describe("a worktree that moved", () => {
  it("keeps its tab as it was, in front or in the background", async () => {
    for (const active of ["t1", "t2"]) {
      const at = workspace([tab("t1", "/w/a", { pinned: true, group: "lanes", color: "blue" as TabRecord["color"] }), tab("t2", "/r")], active);
      await followRelocation(moved, at.host, at.tabs, null);
      expect(at.log).toEqual([
        ["close", "t1"],
        ["open", "/w/b", { activate: active === "t1", pinned: true, group: "lanes", color: "blue" }],
      ]);
    }
  });

  it("opens no tab where none was", async () => {
    const at = workspace([tab("t2", "/w/ab")], "t2");
    await followRelocation(moved, at.host, at.tabs, null);
    expect(at.log).toEqual([]);
  });

  it("takes its pinned branches, open files and terminal layout along", async () => {
    const storage = memory();
    saveRepoPins(storage, "/w/a", '["main"]');
    savePersistedEditorTabs("/w/a", { tabs: [{ path: "src/x.ts", preview: false }], active: "src/x.ts" }, true, storage);
    storage.setItem(splitLayoutKey("/w/a"), "{}");
    const at = workspace([], null);
    await followRelocation(moved, at.host, at.tabs, storage);
    expect(storage.getItem(splitLayoutKey("/w/b"))).toBe("{}");
    expect(storage.getItem(splitLayoutKey("/w/a"))).toBeNull();
    expect(storage.getItem(pinnedKey("/w/b"))).toBe('["main"]');
    expect(storage.getItem(pinnedKey("/w/a"))).toBeNull();
    expect(loadPinnedIndex(storage)).toEqual(["/w/b"]);
    expect(loadPersistedEditorTabs("/w/b", storage)?.active).toBe("src/x.ts");
    expect(loadPersistedEditorTabs("/w/a", storage)).toBeNull();
  });

  it("keeps what the person typed and has not sent", async () => {
    const at = workspace([tab("t1", "/w/a")], "t1");
    at.messages.set("t1", "half a commit message");
    composerDraftStore.set(prReviewDraftKey("/w/a", 7), { kind: "pr-review", body: "half a review" });
    reviewCommentsStore.add({ scopeKey: "diff:/w/a\u0000\u0000", filePath: "src/x.ts", startLine: 1, note: "why?" });
    await followRelocation(moved, at.host, at.tabs, null);
    expect([...at.messages]).toEqual([["at /w/b", "half a commit message"]]);
    expect(composerDraftStore.get(prReviewDraftKey("/w/b", 7))).toMatchObject({ body: "half a review" });
    expect(composerDraftStore.has(prReviewDraftKey("/w/a", 7))).toBe(false);
    expect(reviewCommentsStore.forScope("diff:/w/b\u0000\u0000").map((c) => [c.note, c.scopeKey])).toEqual([["why?", "diff:/w/b\u0000\u0000"]]);
    composerDraftStore.clear();
    reviewCommentsStore.clearScope("diff:/w/b\u0000\u0000");
  });

  it("leaves everything when the person keeps the tab", async () => {
    const storage = memory();
    saveRepoPins(storage, "/w/a", '["main"]');
    const at = workspace([tab("t1", "/w/a")], "t1", true);
    await followRelocation(moved, at.host, at.tabs, storage);
    expect(at.log).toEqual([["close", "t1"]]);
    expect(storage.getItem(pinnedKey("/w/a"))).toBe('["main"]');
  });
});

describe("what a person is told about a move", () => {
  it("names what still points to the old folder", () => {
    expect(notFollowedNotice(moved)).toBeNull();
    const notice = notFollowedNotice({ ...moved, not_followed: [{ what: "its race", why: "the disk is full" }] });
    expect(notice).toContain("its race (the disk is full)");
  });

  it("names every folder a repair writes into", () => {
    const mends = (gets_git_file: string[] = [], link_gets_absolute = false) => ({ gets_git_file, link_gets_absolute });
    expect(repairQuestion(null, mends())).toBeNull();
    const byHand = repairQuestion({ recorded: "/w/old", now_at: "/w/new" }, mends([], true));
    expect(byHand).not.toContain("submodule");
    expect(repairQuestion(null, mends([], true))).toContain("git submodule absorbgitdirs");
    for (const part of ["/w/old", "/w/new", "has to be this repository's"]) expect(byHand).toContain(part);
    const both = repairQuestion({ recorded: "/w/old", now_at: "/w/new" }, mends(["/w/x", "/w/y"]));
    for (const part of ["/w/new", "/w/x", "/w/y"]) expect(both).toContain(part);
  });

  it("finds unsaved edits of this worktree only", () => {
    recordEditorDrafts("/w/a", ["src/x.ts"]);
    recordEditorDrafts("/w/ab", ["src/y.ts"]);
    expect(unsavedIn("/w/a")).toEqual(["src/x.ts"]);
    expect(unsavedIn("/w/c")).toEqual([]);
  });
});
