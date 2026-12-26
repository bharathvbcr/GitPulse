// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { memoryStorage } from "../repos/persist";
import { createRepoStore, type InvokeFn } from "./repoStore";

/**
 * A detached popout window loads the same bundle and the same localStorage as
 * the main window, but opens a single repository. Its store must not write
 * that one-tab workspace over the main window's saved one, nor push its
 * recents to the native menu (`cmd_set_recent_menu` is main-only).
 */
function harness(persistWorkspace?: boolean) {
  const calls: string[] = [];
  const invoke: InvokeFn = async (cmd, args) => {
    calls.push(cmd);
    switch (cmd) {
      case "cmd_resolve_repo": return { path: String(args?.repoPath), name: "r", is_bare: false } as never;
      case "cmd_list_branches": return [] as never;
      case "cmd_get_status": return [] as never;
      case "cmd_list_tags": return { tags: [], truncated: false } as never;
      case "cmd_stash_list": return { entries: [], truncated: false } as never;
      case "cmd_repo_operation": return null as never;
      case "cmd_watch_repo": return String(args?.repoPath) as never;
      case "cmd_unwatch_repo": case "cmd_note_tab_activated": case "cmd_set_recent_menu": return undefined as never;
      default: throw new Error(`unexpected command ${cmd}`);
    }
  };
  const storage = memoryStorage();
  const writes: string[] = [];
  const setItem = storage.setItem.bind(storage);
  storage.setItem = (key: string, value: string) => {
    writes.push(key);
    setItem(key, value);
  };
  const store = createRepoStore({
    invoke,
    storage,
    persistWorkspace,
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
  });
  return { store, calls, writes };
}

describe("repoStore workspace persistence", () => {
  it("saves the workspace and sends the recents by default", async () => {
    const { store, calls, writes } = harness();
    await store.openRepo("/r/main");
    store.flushPersistedWorkspace();
    expect(writes.length).toBeGreaterThan(0);
    expect(calls).toContain("cmd_set_recent_menu");
  });

  it("a popout's store neither saves the workspace nor sends the recents", async () => {
    const { store, calls, writes } = harness(false);
    await store.openRepo("/r/popout");
    store.flushPersistedWorkspace();
    expect(writes).toEqual([]);
    expect(calls).not.toContain("cmd_set_recent_menu");
  });
});
