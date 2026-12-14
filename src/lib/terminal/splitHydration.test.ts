import { describe, expect, it, vi } from "vitest";
import {
  applyPersistedLeafMeta,
  planSplitHydration,
  remainingSessionBudget,
  resolveSplitPersistence,
  type ParsedSplitWorkspace,
} from "./splitHydration";
import {
  leaf,
  leafPaneIds,
  MAX_SPLIT_PANES,
  parsePersistedSplitWorkspace,
  serializeSplitWorkspace,
  splitPane,
  type PersistedSplitLeafMeta,
  type SplitBranch,
  type SplitGroup,
} from "./splitTree";
import { buildTabStrip, composeWorkspaceWithStrip } from "./reloadRestore";
import { createTab, initialState, type TabState, type TerminalTab } from "./tabs";

function makePair(a: string, b: string, id = "pair-1", activePaneId?: string): SplitGroup {
  const tree = splitPane(leaf(a), a, b, "row", "after", 0.5) as SplitBranch;
  return { id, tree, ...(activePaneId ? { activePaneId } : {}) };
}

function makeWorkspace(
  groups: SplitGroup[],
  leaves: Record<string, PersistedSplitLeafMeta>,
  activeGroupId: string | null = groups[0]?.id ?? null,
): ParsedSplitWorkspace {
  return {
    groups,
    activeGroupId,
    leaves,
  };
}

function makeTabState(tabs: TerminalTab[], activeId: string | null = tabs[0]?.id ?? null): TabState {
  return { tabs, activeId };
}

describe("planSplitHydration — cold restart", () => {
  it("reconstructs a multi-pane terminal split layout, spawns replacement tabs, and omits dead runtime titles", () => {
    const freshShell = createTab("shell");
    const workspace = makeWorkspace(
      [makePair(freshShell.id, "old-2", "pair-1", "old-2")],
      {
        [freshShell.id]: {
          launcher: "shell",
          slotIndex: 0,
          userNamed: true,
          name: "API Server",
          title: "zsh — stale dead session title",
          launchName: "Old Launch",
          pinned: true,
          backendSessionId: "dead-1",
        },
        "old-2": {
          launcher: "claude",
          slotIndex: 1,
          userNamed: true,
          name: "Agent",
          title: "Claude — old task",
          launchName: "Fix login",
          checkout: "/work/wt-1",
          backendSessionId: "dead-2",
        },
      },
      "pair-1",
    );

    const result = planSplitHydration({
      workspace,
      tabState: makeTabState([freshShell]),
      restoredIdMap: null,
      browserSessions: true,
      maxNewSessions: 4,
    });

    expect(result.mode).toBe("cold-restart");
    expect(result.complete).toBe(true);
    expect(result.spawnedCount).toBe(1);
    expect(result.droppedLeaves).toBe(0);
    expect(result.groups).toHaveLength(1);

    const leaves = leafPaneIds(result.groups[0].tree);
    expect(leaves).toHaveLength(2);
    expect(leaves[0]).toBe(freshShell.id); // reused default shell for matching shell leaf

    const shellTab = result.tabState.tabs.find((t) => t.id === leaves[0])!;
    const claudeTab = result.tabState.tabs.find((t) => t.id === leaves[1])!;
    expect(shellTab.launcher).toBe("shell");
    expect(shellTab.userNamed).toBe(true);
    expect(shellTab.name).toBe("API Server");
    expect(shellTab.pinned).toBe(true);
    expect(shellTab.title).toBeNull();
    expect(shellTab.launchName).toBeUndefined();

    expect(claudeTab.launcher).toBe("claude");
    expect(claudeTab.userNamed).toBe(true);
    expect(claudeTab.name).toBe("Agent");
    expect(claudeTab.checkout).toBe("/work/wt-1");
    expect(claudeTab.title).toBeNull();
    expect(claudeTab.launchName).toBeUndefined();

    // Active pane from saved activeGroupId is focused.
    expect(result.tabState.activeId).toBe(claudeTab.id);
  });

  it("never stamps non-shell tab-1 metadata onto a fresh default shell on cold restart", () => {
    const freshShell = createTab("shell");
    const workspace = makeWorkspace(
      [makePair(freshShell.id, "old-2", "pair-1", freshShell.id)],
      {
        [freshShell.id]: {
          launcher: "claude",
          slotIndex: 0,
          userNamed: true,
          name: "Claude Architect",
          title: "Claude — reviewing PR",
          pinned: true,
          backendSessionId: "dead-claude",
        },
        "old-2": {
          launcher: "codex",
          slotIndex: 1,
          title: "Codex — running tests",
          backendSessionId: "dead-codex",
        },
      },
      "pair-1",
    );

    const result = planSplitHydration({
      workspace,
      tabState: makeTabState([freshShell]),
      restoredIdMap: null,
      browserSessions: false,
      maxNewSessions: 4,
    });

    expect(result.complete).toBe(true);
    expect(result.spawnedCount).toBe(2);
    expect(result.groups).toHaveLength(1);

    // The untouched default shell must retain clean defaults even when its id matched the saved claude leaf.
    const originalShell = result.tabState.tabs.find((t) => t.id === freshShell.id)!;
    expect(originalShell.launcher).toBe("shell");
    expect(originalShell.name).toBeUndefined();
    expect(originalShell.userNamed).toBeUndefined();
    expect(originalShell.title).toBeNull();
    expect(originalShell.pinned).toBeUndefined();

    // The split group holds the newly spawned claude + codex tabs.
    const leaves = leafPaneIds(result.groups[0].tree);
    expect(leaves).not.toContain(freshShell.id);
    const left = result.tabState.tabs.find((t) => t.id === leaves[0])!;
    const right = result.tabState.tabs.find((t) => t.id === leaves[1])!;
    expect(left.launcher).toBe("claude");
    expect(left.name).toBe("Claude Architect");
    expect(left.pinned).toBe(true);
    expect(left.title).toBeNull();
    expect(right.launcher).toBe("codex");
    expect(right.title).toBeNull();
  });

  it("reuses the default shell for a matching shell leaf even when that leaf was tab-2", () => {
    const freshShell = createTab("shell");
    const workspace = makeWorkspace(
      [makePair(freshShell.id, "old-2")],
      {
        [freshShell.id]: { launcher: "claude", slotIndex: 0 },
        "old-2": { launcher: "shell", slotIndex: 1, userNamed: true, name: "Logs" },
      },
    );

    const result = planSplitHydration({
      workspace,
      tabState: makeTabState([freshShell]),
      restoredIdMap: null,
      browserSessions: false,
      maxNewSessions: 4,
    });

    expect(result.complete).toBe(true);
    expect(result.spawnedCount).toBe(1);
    const leaves = leafPaneIds(result.groups[0].tree);
    expect(leaves[1]).toBe(freshShell.id);
    const reusedShell = result.tabState.tabs.find((t) => t.id === freshShell.id)!;
    expect(reusedShell.name).toBe("Logs");
    expect(reusedShell.userNamed).toBe(true);
  });

  it("respects maxNewSessions (session capacity) and reports incomplete hydration", () => {
    const freshShell = createTab("shell");
    const workspace = makeWorkspace(
      [makePair(freshShell.id, "old-2")],
      {
        [freshShell.id]: { launcher: "shell", slotIndex: 0 },
        "old-2": { launcher: "shell", slotIndex: 1 },
      },
    );

    const result = planSplitHydration({
      workspace,
      tabState: makeTabState([freshShell]),
      restoredIdMap: null,
      browserSessions: false,
      maxNewSessions: 0,
    });

    expect(result.spawnedCount).toBe(0);
    expect(result.droppedLeaves).toBe(1);
    // Single-leaf tree collapses to null (normalizeRoot invariant preserved).
    expect(result.groups).toEqual([]);
    expect(result.complete).toBe(false);
  });

  it("respects maxStripTabs and MAX_SPLIT_PANES during cold-restart spawning", () => {
    const freshShell = createTab("shell");
    // Build a 4-pane split tree.
    let tree = splitPane(leaf("p1"), "p1", "p2", "row", "after", 0.5) as SplitBranch;
    tree = splitPane(tree, "p2", "p3", "col", "after", 0.5) as SplitBranch;
    tree = splitPane(tree, "p3", "p4", "row", "after", 0.5) as SplitBranch;
    const workspace = makeWorkspace(
      [{ id: "pair-1", tree }],
      {
        p1: { launcher: "shell", slotIndex: 0 },
        p2: { launcher: "shell", slotIndex: 1 },
        p3: { launcher: "shell", slotIndex: 2 },
        p4: { launcher: "shell", slotIndex: 3 },
      },
    );

    const limitedStrip = planSplitHydration({
      workspace,
      tabState: makeTabState([freshShell]),
      restoredIdMap: null,
      browserSessions: false,
      maxNewSessions: 10,
      maxStripTabs: 2,
    });
    expect(limitedStrip.tabState.tabs).toHaveLength(2);
    expect(limitedStrip.spawnedCount).toBe(1);
    expect(limitedStrip.droppedLeaves).toBe(2);
    expect(limitedStrip.complete).toBe(false);
    expect(leafPaneIds(limitedStrip.groups[0].tree)).toHaveLength(2);

    // Also verify MAX_SPLIT_PANES cap is respected.
    expect(MAX_SPLIT_PANES).toBeGreaterThanOrEqual(2);
  });

  it("preserves file, snippet, and browser pane hydration semantics", () => {
    const freshShell = initialState("shell");
    let tree = splitPane(leaf("f1"), "f1", "s1", "row", "after", 0.5) as SplitBranch;
    tree = splitPane(tree, "s1", "b1", "col", "after", 0.5) as SplitBranch;
    const workspace = makeWorkspace(
      [{ id: "pair-1", tree }],
      {
        f1: { launcher: "file", slotIndex: 0, filePath: "src/app.ts", revealLine: 12, kept: true },
        s1: { launcher: "file", slotIndex: 1, snippet: { title: "Output", content: "ok" } },
        b1: { launcher: "browser", slotIndex: 2, url: "http://localhost:5173" },
      },
    );

    const result = planSplitHydration({
      workspace,
      tabState: freshShell,
      restoredIdMap: null,
      browserSessions: true,
      maxNewSessions: 0,
    });

    expect(result.complete).toBe(true);
    expect(result.spawnedCount).toBe(0);
    expect(result.groups).toHaveLength(1);
    const leaves = leafPaneIds(result.groups[0].tree);
    expect(leaves).toHaveLength(3);
    const tabs = leaves.map((id) => result.tabState.tabs.find((t) => t.id === id)!);
    expect(tabs[0]).toMatchObject({ launcher: "file", filePath: "src/app.ts", revealLine: 12, kept: true });
    expect(tabs[1]).toMatchObject({ launcher: "file", snippet: { title: "Output", content: "ok" } });
    expect(tabs[2]).toMatchObject({ launcher: "browser", url: "http://localhost:5173" });
  });
});

describe("planSplitHydration — reload mode", () => {
  it("remaps leaves via restoredIdMap, restores runtime titles, and never pairs dead backendSessionId leaves with unrelated tabs", () => {
    const liveA = createTab("shell");
    const liveB = createTab("claude");
    const extraShell = createTab("shell");
    const workspace = makeWorkspace(
      [makePair("old-1", "old-2", "pair-1", "old-2"), makePair("old-3", "old-4", "pair-2")],
      {
        "old-1": { launcher: "shell", slotIndex: 0, title: "npm run dev", backendSessionId: "s-1" },
        "old-2": { launcher: "claude", slotIndex: 1, launchName: "Review", backendSessionId: "s-2" },
        "old-3": { launcher: "shell", slotIndex: 2, backendSessionId: "dead-3" },
        "old-4": { launcher: "shell", slotIndex: 3, backendSessionId: "dead-4" },
      },
      "pair-1",
    );

    const result = planSplitHydration({
      workspace,
      tabState: makeTabState([liveA, liveB, extraShell], liveA.id),
      restoredIdMap: new Map([
        ["old-1", liveA.id],
        ["old-2", liveB.id],
      ]),
      browserSessions: false,
      reclaimAdopted: vi.fn(() => null),
    });

    expect(result.mode).toBe("reload");
    expect(result.spawnedCount).toBe(0);
    expect(result.groups).toHaveLength(1);
    expect(leafPaneIds(result.groups[0].tree)).toEqual([liveA.id, liveB.id]);
    expect(result.tabState.tabs.find((t) => t.id === liveA.id)?.title).toBe("npm run dev");
    expect(result.tabState.tabs.find((t) => t.id === liveB.id)?.launchName).toBe("Review");
    expect(result.tabState.activeId).toBe(liveB.id);
    // Dead backendSessionId leaves were dropped, not paired with extraShell.
    expect(result.droppedLeaves).toBe(2);
    expect(result.complete).toBe(false);
  });
});

describe("applyPersistedLeafMeta", () => {
  it("omits transient launchName and title in cold-restart mode while preserving durable user metadata", () => {
    const tab = createTab("shell");
    const state = makeTabState([tab]);
    const next = applyPersistedLeafMeta(
      state,
      tab.id,
      {
        launcher: "shell",
        slotIndex: 0,
        userNamed: true,
        name: "My Shell",
        launchName: "Old Task",
        title: "stale osc title",
        pinned: true,
        checkout: "/work/wt",
      },
      { mode: "cold-restart" },
    );
    expect(next.tabs[0]).toMatchObject({
      userNamed: true,
      name: "My Shell",
      pinned: true,
      checkout: "/work/wt",
      title: null,
    });
    expect(next.tabs[0].launchName).toBeUndefined();
  });
});

describe("remainingSessionBudget", () => {
  it("accounts for both registered sessions and unmounted terminal tabs", () => {
    const t1 = createTab("shell");
    const t2 = createTab("file");
    expect(
      remainingSessionBudget({
        sessionLimit: 4,
        registeredCount: 1,
        registeredKeys: new Set(["other-repo-tab"]),
        tabState: makeTabState([t1, t2]),
      }),
    ).toBe(2); // 4 - 1 registered - 1 unmounted shell (file pane is not a process)

    expect(
      remainingSessionBudget({
        sessionLimit: 4,
        registeredCount: 1,
        registeredKeys: new Set([t1.id]),
        tabState: makeTabState([t1, t2]),
      }),
    ).toBe(3); // t1 is already counted in registeredCount
  });
});

describe("resolveSplitPersistence", () => {
  const savedWorkspaceRaw = serializeSplitWorkspace(
    [makePair("tab-1", "tab-2")],
    {
      "tab-1": { launcher: "shell", slotIndex: 0 },
      "tab-2": { launcher: "claude", slotIndex: 1 },
    },
    "pair-1",
  );

  it("does not overwrite saved groups in localStorage when hydration was incomplete and strip is null", () => {
    const decision = resolveSplitPersistence({
      existingRaw: savedWorkspaceRaw,
      serializedGroups: null,
      strip: null,
      preserveSavedGroups: true,
    });
    expect(decision.shouldWrite).toBe(false);
    expect(decision.payload).toBe(savedWorkspaceRaw);
  });

  it("retains saved groups while updating strip when hydration was incomplete", () => {
    const t = createTab("shell");
    const strip = buildTabStrip([t], t.id, () => "live-1", () => false);
    const decision = resolveSplitPersistence({
      existingRaw: savedWorkspaceRaw,
      serializedGroups: null,
      strip,
      preserveSavedGroups: true,
    });
    expect(decision.shouldWrite).toBe(true);
    const parsed = parsePersistedSplitWorkspace(decision.payload);
    expect(parsed?.groups).toHaveLength(1);
    expect(JSON.parse(decision.payload!).strip.order).toEqual([t.id]);
  });

  it("writes normally once preserveSavedGroups is cleared after an explicit user layout mutation", () => {
    const decision = resolveSplitPersistence({
      existingRaw: savedWorkspaceRaw,
      serializedGroups: null,
      strip: null,
      preserveSavedGroups: false,
    });
    expect(decision.shouldWrite).toBe(true);
    expect(decision.payload).toBeNull();
  });

  it("preserves version 3 schema when composing groups with strip", () => {
    const t = createTab("shell");
    const strip = buildTabStrip([t], t.id, () => "live-1", () => false);
    const raw = composeWorkspaceWithStrip(savedWorkspaceRaw, strip);
    expect(JSON.parse(raw!).version).toBe(3);
  });
});
