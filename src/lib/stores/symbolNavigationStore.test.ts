import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  createSymbolNavigationStore,
  MAX_SYMBOL_NAV_HISTORY,
} from "./symbolNavigationStore";

describe("symbolNavigationStore", () => {
  it("pushes and pops origins in LIFO order and emits pendingRestore", () => {
    const store = createSymbolNavigationStore();

    store.push({
      repoPath: "/repo-a",
      tab: "history",
      section: "diff",
      filePath: "src/a.ts",
      lineNumber: 42,
      symbolName: "alpha",
      unifiedScroll: 320,
      splitScroll: 180,
      viewMode: "unified",
      selectedLines: [10, 11],
      sourceFreshness: { fresh: true },
    });

    store.push({
      repoPath: "/repo-a",
      tab: "work",
      section: "remote",
      filePath: "src/b.ts",
      lineNumber: 99,
      symbolName: "beta",
      prContext: { prNumber: 7, slug: "o/r", prTab: "files", scrollTop: 640 },
      sourceFreshness: { fresh: false, reason: "worktree modified" },
      staleReason: "worktree modified",
    });

    expect(get(store.top)?.symbolName).toBe("beta");
    expect(store.getState().stack).toHaveLength(2);

    const firstPop = store.pop();
    expect(firstPop?.symbolName).toBe("beta");
    expect(firstPop?.prContext?.scrollTop).toBe(640);
    expect(store.getState().pendingRestore?.origin.symbolName).toBe("beta");
    const firstNonce = store.getState().pendingRestore!.nonce;
    store.consumeRestore(firstNonce);
    expect(store.getState().pendingRestore).toBeNull();

    const secondPop = store.pop();
    expect(secondPop?.symbolName).toBe("alpha");
    expect(secondPop?.unifiedScroll).toBe(320);
    expect(secondPop?.selectedLines).toEqual([10, 11]);
    expect(store.getState().stack).toHaveLength(0);
    expect(store.pop()).toBeNull();
  });

  it("bounds history stack to 20 entries", () => {
    const store = createSymbolNavigationStore();
    for (let i = 1; i <= MAX_SYMBOL_NAV_HISTORY + 5; i += 1) {
      store.push({
        repoPath: "/repo-a",
        tab: "history",
        section: "diff",
        filePath: `src/f${i}.ts`,
        symbolName: `sym${i}`,
      });
    }
    const state = store.getState();
    expect(state.stack).toHaveLength(MAX_SYMBOL_NAV_HISTORY);
    expect(state.stack[0].symbolName).toBe("sym6");
    expect(state.stack[state.stack.length - 1].symbolName).toBe(`sym${MAX_SYMBOL_NAV_HISTORY + 5}`);
  });

  it("clears stack and pendingRestore on repository switch", () => {
    const store = createSymbolNavigationStore();
    store.push({
      repoPath: "/repo-a",
      tab: "history",
      section: "diff",
      filePath: "src/a.ts",
      symbolName: "alpha",
    });
    store.pop();
    expect(store.getState().pendingRestore).not.toBeNull();

    store.push({
      repoPath: "/repo-a",
      tab: "history",
      section: "diff",
      filePath: "src/a.ts",
      symbolName: "alpha2",
    });

    store.clearForRepoChange("/repo-b");
    expect(store.getState().repoPath).toBe("/repo-b");
    expect(store.getState().stack).toHaveLength(0);
    expect(store.getState().pendingRestore).toBeNull();
  });

  it("marks top entry fresh after DevMap refresh", () => {
    const store = createSymbolNavigationStore();
    store.push({
      repoPath: "/repo-a",
      tab: "history",
      section: "diff",
      filePath: "src/a.ts",
      symbolName: "alpha",
      sourceFreshness: { fresh: false, reason: "behind HEAD" },
      staleReason: "behind HEAD",
    });

    store.markFresh();
    expect(get(store.top)?.sourceFreshness).toEqual({ fresh: true });
    expect(get(store.top)?.staleReason).toBeNull();
  });
});
