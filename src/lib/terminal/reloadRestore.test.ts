import { describe, expect, it } from "vitest";
import {
  belongsHere as belongsHereHelper,
  buildRestoredStrip,
  buildTabStrip,
  collectUnhydratedSplitPlacements,
  composeWorkspaceWithStrip,
  mergeRestoredTabs,
  parsePersistedTabStrip,
  reseatIntoSavedSplitGroup,
  restoreStep,
  planReloadRestore,
  stripWorthWaitingFor,
  type AdoptedFact,
  type PersistedTabStrip,
} from "./reloadRestore";
import { leafPaneIds, parsePersistedSplitWorkspace, serializeSplitWorkspace, leaf, splitPane, type SplitBranch, type SplitGroup } from "./splitTree";
import { createTab, openBrowserTab, openFileTab, openSnippetTab, type TerminalTab } from "./tabs";

const REPO = "/work/repo";
const belongsHere = (fact: AdoptedFact, meta: { checkout?: string }) =>
  fact.repoPath === REPO || (meta.checkout !== undefined && fact.repoPath === meta.checkout);

function fact(sessionId: string, over: Partial<AdoptedFact> = {}): AdoptedFact {
  return { sessionId, repoPath: REPO, launcher: "shell", ...over };
}

function strip(entries: Array<{ id: string; session: string; launcher?: "shell" | "claude"; checkout?: string; parent?: string }>, activeId: string | null = null): PersistedTabStrip {
  const leaves: PersistedTabStrip["leaves"] = {};
  entries.forEach((e, i) => {
    leaves[e.id] = {
      launcher: e.launcher ?? "shell",
      slotIndex: i,
      backendSessionId: e.session,
      ...(e.checkout ? { checkout: e.checkout } : {}),
      ...(e.parent ? { parentSessionId: e.parent } : {}),
    };
  });
  return { activeId, order: entries.map((e) => e.id), leaves };
}

const plan = (s: PersistedTabStrip | null, available: AdoptedFact[], splitLeafIds: string[] = []) =>
  planReloadRestore({ strip: s, available, belongsHere, splitLeafIds: new Set(splitLeafIds), maxTabs: 32 });

describe("planReloadRestore", () => {
  it("restores every saved tab in order with the saved active tab", () => {
    const s = strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "b", launcher: "claude" }, { id: "tab-3", session: "c" }], "tab-2");
    const p = plan(s, [fact("a"), fact("b", { launcher: "claude" }), fact("c")]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["a", "b", "c"]);
    expect(p.activeOldId).toBe("tab-2");
    expect(p.tabs.map((t) => t.eager)).toEqual([false, true, false]);
  });

  it("drops a saved id the host no longer has, silently, and keeps the rest", () => {
    const p = plan(strip([{ id: "tab-1", session: "gone" }, { id: "tab-2", session: "b" }], "tab-1"), [fact("b")]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["b"]);
    expect(p.dropped).toEqual(["tab-1"]);
    expect(p.activeOldId).toBe("tab-2");
  });

  it("restores nothing when every id is gone, so the caller opens its fresh shell", () => {
    const p = plan(strip([{ id: "tab-1", session: "x" }]), []);
    expect(p.tabs).toEqual([]);
    expect(p.activeOldId).toBeNull();
  });

  it("restores nothing without a strip", () => {
    expect(plan(null, [fact("a")]).tabs).toEqual([]);
  });

  it("never restores a session nobody had a tab for", () => {
    const p = plan(strip([{ id: "tab-1", session: "a" }]), [fact("a"), fact("background-task"), fact("agent-child")]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["a"]);
  });

  it("leaves a session another dock showed to Sessions: wrong repository, no recorded checkout", () => {
    const p = plan(strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "sib" }]), [fact("a"), fact("sib", { repoPath: "/work/sibling" })]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["a"]);
    expect(p.dropped).toEqual(["tab-2"]);
  });

  it("restores a session this dock hosted in a recorded sibling checkout", () => {
    const p = plan(strip([{ id: "tab-1", session: "h", checkout: "/work/wt" }]), [fact("h", { repoPath: "/work/wt" })]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["h"]);
  });

  it("restores a session once when the strip names it twice", () => {
    const s = strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "a" }]);
    expect(plan(s, [fact("a")]).tabs).toHaveLength(1);
  });

  it("focuses the first restored tab when the saved active tab was dropped", () => {
    const p = plan(strip([{ id: "tab-1", session: "gone" }, { id: "tab-2", session: "b" }, { id: "tab-3", session: "c" }], "tab-1"), [fact("b"), fact("c")]);
    expect(p.activeOldId).toBe("tab-2");
  });

  it("attaches split leaves eagerly along with the active tab; the rest wait", () => {
    const s = strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "b" }, { id: "tab-3", session: "c" }, { id: "tab-4", session: "d" }], "tab-1");
    const p = plan(s, [fact("a"), fact("b"), fact("c"), fact("d")], ["tab-3", "tab-4"]);
    expect(p.tabs.map((t) => [t.oldId, t.eager])).toEqual([
      ["tab-1", true],
      ["tab-2", false],
      ["tab-3", true],
      ["tab-4", true],
    ]);
  });

  it("bounds the restored strip", () => {
    const entries = Array.from({ length: 10 }, (_, i) => ({ id: `tab-${i}`, session: `s${i}` }));
    const p = planReloadRestore({
      strip: strip(entries),
      available: entries.map((e) => fact(e.session)),
      belongsHere,
      splitLeafIds: new Set(),
      maxTabs: 4,
    });
    expect(p.tabs).toHaveLength(4);
    expect(p.dropped).toHaveLength(6);
  });

  it("drops entries with no backend id or a non-terminal launcher", () => {
    const s = strip([{ id: "tab-1", session: "a" }]);
    (s.leaves as Record<string, unknown>)["tab-2"] = { launcher: "browser", slotIndex: 1, backendSessionId: "b" };
    (s.leaves as Record<string, unknown>)["tab-3"] = { launcher: "shell", slotIndex: 2 };
    const p = plan({ ...s, order: ["tab-1", "tab-2", "tab-3"] }, [fact("a"), fact("b")]);
    expect(p.tabs.map((t) => t.sessionId)).toEqual(["a"]);
  });
});

describe("buildRestoredStrip", () => {
  it("builds attach tabs in order, focuses the saved tab, and defers background ones", () => {
    const s = strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "b", launcher: "claude" }, { id: "tab-3", session: "c" }], "tab-2");
    const built = buildRestoredStrip(plan(s, [fact("a", { title: "build" }), fact("b", { launcher: "claude" }), fact("c")]));
    expect(built.state.tabs.map((t) => t.attachSessionId)).toEqual(["a", "b", "c"]);
    expect(built.state.tabs.map((t) => t.launcher)).toEqual(["shell", "claude", "shell"]);
    expect(built.state.activeId).toBe(built.idMap.get("tab-2"));
    expect([...built.deferred].sort()).toEqual([built.idMap.get("tab-1"), built.idMap.get("tab-3")].sort() as string[]);
    expect(built.state.tabs[0].title).toBe("build");
  });

  it("an empty plan builds no tabs", () => {
    const built = buildRestoredStrip(plan(null, []));
    expect(built.state.tabs).toEqual([]);
    expect(built.state.activeId).toBeNull();
  });
});

describe("restoreStep (the timeout may only release the fallback shell)", () => {
  const base = { pending: true, settled: false, failed: false, timedOut: false, hasTabs: false, requestWillOpenFirstTab: false, fallbackOpened: false };

  it("settled before the timeout: restores, with no fallback shell ever opened", () => {
    expect(restoreStep(base)).toBe("wait");
    expect(restoreStep({ ...base, settled: true })).toBe("restore");
  });

  it("settled after the timeout: the shell opens first, then the restore still runs", () => {
    expect(restoreStep({ ...base, timedOut: true })).toBe("open-fallback-shell");
    expect(restoreStep({ ...base, timedOut: true, hasTabs: true, fallbackOpened: true })).toBe("wait");
    expect(restoreStep({ ...base, timedOut: true, hasTabs: true, fallbackOpened: true, settled: true })).toBe("restore");
  });

  it("timeout with nothing ever settling keeps the shell and never restores or gives up", () => {
    const steps = [
      restoreStep({ ...base, timedOut: true }),
      restoreStep({ ...base, timedOut: true, hasTabs: true, fallbackOpened: true }),
      restoreStep({ ...base, timedOut: true, hasTabs: true, fallbackOpened: true }),
    ];
    expect(steps).toEqual(["open-fallback-shell", "wait", "wait"]);
  });

  it("opens no fallback shell when a request will open the first tab", () => {
    expect(restoreStep({ ...base, timedOut: true, requestWillOpenFirstTab: true })).toBe("wait");
  });

  it("does nothing when no restore is pending", () => {
    expect(restoreStep({ ...base, pending: false, settled: true, timedOut: true })).toBe("wait");
  });
});

describe("mergeRestoredTabs", () => {
  const tabs = (...ids: string[]) => ids.map((id) => ({ id, launcher: "shell" as const, title: null }));

  it("puts restored tabs ahead of the fallback shell, kept after them, and focuses the restored active tab", () => {
    const merged = mergeRestoredTabs({ tabs: tabs("r1", "r2"), activeId: "r2" }, { tabs: tabs("fb"), activeId: "fb" }, "fb", 32);
    expect(merged.tabs.map((t) => t.id)).toEqual(["r1", "r2", "fb"]);
    expect(merged.activeId).toBe("r2");
  });

  it("leaves focus on a tab a request opened", () => {
    const merged = mergeRestoredTabs({ tabs: tabs("r1"), activeId: "r1" }, { tabs: tabs("req"), activeId: "req" }, null, 32);
    expect(merged.tabs.map((t) => t.id)).toEqual(["r1", "req"]);
    expect(merged.activeId).toBe("req");
  });

  it("is bounded, with restored tabs first, and never focuses a cut tab", () => {
    const merged = mergeRestoredTabs({ tabs: tabs("r1", "r2"), activeId: "r1" }, { tabs: tabs("a", "b"), activeId: "b" }, null, 3);
    expect(merged.tabs.map((t) => t.id)).toEqual(["r1", "r2", "a"]);
    expect(merged.activeId).toBe("r1");
  });
});

describe("strip persistence", () => {
  function tab(launcher: TerminalTab["launcher"]): TerminalTab {
    return createTab(launcher);
  }

  it("saves live session tabs alongside standalone file, snippet, and browser tabs in order, and skips ended or id-less session tabs", () => {
    const [a, b, c, e] = [tab("shell"), tab("claude"), tab("shell"), tab("shell")];
    const fileTab = openFileTab({ tabs: [], activeId: null }, { filePath: "src/main.ts", checkout: "/work/wt", line: 12 }).state.tabs[0];
    const snippetTab = openSnippetTab({ tabs: [], activeId: null }, { title: "Build log", content: "ok" }).state.tabs[0];
    const browserTab = openBrowserTab({ tabs: [], activeId: null }, "http://localhost:3000").state.tabs[0];
    const ids: Record<string, string> = { [a.id]: "sa", [b.id]: "sb", [c.id]: "sc" };
    const saved = buildTabStrip(
      [a, fileTab, b, snippetTab, c, browserTab, e],
      fileTab.id,
      (t) => ids[t.id],
      (t) => t.id === c.id,
    );
    expect(saved?.order).toEqual([a.id, fileTab.id, b.id, snippetTab.id, browserTab.id]);
    expect(saved?.activeId).toBe(fileTab.id);
    expect(saved?.leaves[b.id].backendSessionId).toBe("sb");
    expect(saved?.leaves[fileTab.id]).toMatchObject({ launcher: "file", filePath: "src/main.ts", checkout: "/work/wt", revealLine: 12 });
    expect(saved?.leaves[snippetTab.id]).toMatchObject({ launcher: "file", snippet: { title: "Build log", content: "ok" } });
    expect(saved?.leaves[browserTab.id]).toMatchObject({ launcher: "browser", url: "http://localhost:3000" });
    expect(saved?.leaves[browserTab.id].backendSessionId).toBeUndefined();
  });

  it("saves nothing, not an empty strip, when no tab has a session", () => {
    expect(buildTabStrip([tab("shell")], null, () => null, () => false)).toBeNull();
  });

  it("round-trips through the split storage value without inventing a split", () => {
    const a = tab("shell");
    const saved = buildTabStrip([a], a.id, () => "sa", () => false)!;
    const raw = composeWorkspaceWithStrip(null, saved)!;
    expect(parsePersistedTabStrip(raw)).toEqual(saved);
    expect(parsePersistedSplitWorkspace(raw)).toBeNull();
  });

  it("keeps split groups and the strip side by side", () => {
    const groups = [{ id: "pair-1", tree: splitPane(leaf("tab-1"), "tab-1", "tab-2", "row", "after", 0.5) as never }];
    const split = serializeSplitWorkspace(groups as never, { "tab-1": { launcher: "shell", slotIndex: 0 }, "tab-2": { launcher: "shell", slotIndex: 1 } }, "pair-1");
    const s = strip([{ id: "tab-1", session: "a" }, { id: "tab-2", session: "b" }, { id: "tab-3", session: "c" }]);
    const raw = composeWorkspaceWithStrip(split, s)!;
    expect(parsePersistedSplitWorkspace(raw)?.groups).toHaveLength(1);
    expect(parsePersistedTabStrip(raw)?.order).toEqual(["tab-1", "tab-2", "tab-3"]);
  });

  it("an old value with no strip parses as no strip", () => {
    const split = serializeSplitWorkspace([{ id: "pair-1", tree: splitPane(leaf("a"), "a", "b", "row", "after", 0.5) as never }] as never, {}, null);
    expect(parsePersistedTabStrip(split)).toBeNull();
    expect(parsePersistedTabStrip("not json")).toBeNull();
    expect(parsePersistedTabStrip(null)).toBeNull();
  });

  it("drops malformed strip entries instead of trusting them", () => {
    const raw = JSON.stringify({
      version: 3,
      groups: [],
      strip: {
        activeId: "ghost",
        order: ["tab-1", "tab-1", 7, "", "tab-9", "tab-2"],
        leaves: { "tab-1": { launcher: "shell", slotIndex: 0, backendSessionId: "a" }, "tab-2": { launcher: "claude" } },
      },
    });
    const parsed = parsePersistedTabStrip(raw)!;
    expect(parsed.order).toEqual(["tab-1", "tab-2"]);
    expect(parsed.activeId).toBeNull();
  });

  it("only holds the dock open for a strip that names a session, not file/browser-only strips", () => {
    expect(stripWorthWaitingFor(null)).toBe(false);
    expect(stripWorthWaitingFor(strip([{ id: "tab-1", session: "a" }]))).toBe(true);
    const fileTab = openFileTab({ tabs: [], activeId: null }, { filePath: "README.md" }).state.tabs[0];
    const browserTab = openBrowserTab({ tabs: [], activeId: null }, "http://localhost:5173").state.tabs[0];
    const nonSessionOnly = buildTabStrip([fileTab, browserTab], fileTab.id, () => null, () => false);
    expect(nonSessionOnly).not.toBeNull();
    expect(stripWorthWaitingFor(nonSessionOnly)).toBe(false);
  });
});

describe("belongsHere shared ownership predicate", () => {
  it("accepts sessions in repoPath or recorded meta.checkout and rejects other repos", () => {
    expect(belongsHereHelper({ repoPath: "/work/repo" }, {}, "/work/repo")).toBe(true);
    expect(belongsHereHelper({ repoPath: "/work/wt-1" }, { checkout: "/work/wt-1" }, "/work/repo")).toBe(true);
    expect(belongsHereHelper({ repoPath: "/work/other" }, { checkout: "/work/wt-1" }, "/work/repo")).toBe(false);
    expect(belongsHereHelper({ repoPath: "/work/other" }, {}, "/work/repo")).toBe(false);
    expect(belongsHereHelper({ repoPath: "/work/repo" }, {}, null)).toBe(false);
    expect(
      belongsHereHelper({ repoPath: "/Work/WT-1" }, { checkout: "/work/wt-1" }, "/work/repo", { caseInsensitive: true }),
    ).toBe(true);
  });
});

describe("unified strip restore for non-session tabs and repeated worktree reloads", () => {
  it("restores standalone file, snippet, and browser tabs in order (gating browser by platform support)", () => {
    const shell = createTab("shell");
    const fileTab = openFileTab({ tabs: [], activeId: null }, { filePath: "src/app.ts", checkout: "/work/wt", line: 7, column: 3 }).state.tabs[0];
    const snippetTab = openSnippetTab({ tabs: [], activeId: null }, { title: "Test output", content: "all green" }).state.tabs[0];
    const browserTab = openBrowserTab({ tabs: [], activeId: null }, "http://localhost:4173").state.tabs[0];
    const saved = buildTabStrip(
      [shell, fileTab, snippetTab, browserTab],
      snippetTab.id,
      (t) => (t.id === shell.id ? "s1" : null),
      () => false,
    )!;

    const withBrowser = planReloadRestore({
      strip: saved,
      available: [fact("s1")],
      belongsHere: (f, m) => belongsHereHelper(f, m, REPO),
      splitLeafIds: new Set(),
      maxTabs: 32,
      browserSessions: true,
    });
    expect(withBrowser.tabs.map((t) => t.launcher)).toEqual(["shell", "file", "file", "browser"]);
    expect(withBrowser.activeOldId).toBe(snippetTab.id);
    const built = buildRestoredStrip(withBrowser);
    expect(built.state.tabs.map((t) => t.launcher)).toEqual(["shell", "file", "file", "browser"]);
    expect(built.state.tabs[1]).toMatchObject({ filePath: "src/app.ts", checkout: "/work/wt", revealLine: 7, revealColumn: 3 });
    expect(built.state.tabs[2]).toMatchObject({ snippet: { title: "Test output", content: "all green" } });
    expect(built.state.tabs[3]).toMatchObject({ url: "http://localhost:4173" });
    expect(built.state.activeId).toBe(built.idMap.get(snippetTab.id));
    // Non-session tabs are never deferred.
    expect([...built.deferred]).toEqual([built.idMap.get(shell.id)]);

    const withoutBrowser = planReloadRestore({
      strip: saved,
      available: [fact("s1")],
      belongsHere: (f, m) => belongsHereHelper(f, m, REPO),
      splitLeafIds: new Set(),
      maxTabs: 32,
      browserSessions: false,
    });
    expect(withoutBrowser.tabs.map((t) => t.launcher)).toEqual(["shell", "file", "file"]);
    expect(withoutBrowser.dropped).toEqual([browserTab.id]);
  });

  it("preserves worktree checkout across two consecutive reloads", () => {
    const mainTab = createTab("shell");
    const wtTab = { ...createTab("claude"), checkout: "/work/wt-feature" };
    const ids: Record<string, string> = { [mainTab.id]: "s-main", [wtTab.id]: "s-wt" };
    const available = [
      fact("s-main", { repoPath: REPO }),
      fact("s-wt", { repoPath: "/work/wt-feature", launcher: "claude" }),
    ];

    // Reload 1
    const saved1 = buildTabStrip([mainTab, wtTab], wtTab.id, (t) => ids[t.id], () => false)!;
    const raw1 = composeWorkspaceWithStrip(null, saved1)!;
    const plan1 = planReloadRestore({
      strip: parsePersistedTabStrip(raw1),
      available,
      belongsHere: (f, m) => belongsHereHelper(f, m, REPO),
      splitLeafIds: new Set(),
      maxTabs: 32,
    });
    const built1 = buildRestoredStrip(plan1);
    expect(built1.state.tabs.map((t) => [t.attachSessionId, t.checkout])).toEqual([
      ["s-main", undefined],
      ["s-wt", "/work/wt-feature"],
    ]);

    // Reload 2 (persisting directly from built1 without losing checkout)
    const saved2 = buildTabStrip(
      built1.state.tabs,
      built1.state.activeId,
      (t) => t.attachSessionId,
      () => false,
    )!;
    expect(saved2.leaves[built1.state.tabs[1].id].checkout).toBe("/work/wt-feature");
    const raw2 = composeWorkspaceWithStrip(null, saved2)!;
    const plan2 = planReloadRestore({
      strip: parsePersistedTabStrip(raw2),
      available,
      belongsHere: (f, m) => belongsHereHelper(f, m, REPO),
      splitLeafIds: new Set(),
      maxTabs: 32,
    });
    const built2 = buildRestoredStrip(plan2);
    expect(built2.state.tabs.map((t) => [t.attachSessionId, t.checkout])).toEqual([
      ["s-main", undefined],
      ["s-wt", "/work/wt-feature"],
    ]);
  });
});

describe("unhydrated split placements and manual Go to re-seating", () => {
  it("re-seats a detached worktree session back into its surviving 3-pane split group", () => {
    const t1 = splitPane(leaf("old-1"), "old-1", "old-2", "row", "after", 0.5) as SplitBranch;
    const t2 = splitPane(t1, "old-2", "old-3", "col", "after", 0.5) as SplitBranch;
    const savedGroups: SplitGroup[] = [{ id: "pair-1", name: "Agents", tree: t2 }];
    const leaves = {
      "old-1": { launcher: "shell" as const, slotIndex: 0, backendSessionId: "s1" },
      "old-2": { launcher: "claude" as const, slotIndex: 1, backendSessionId: "s2" },
      "old-3": { launcher: "claude" as const, slotIndex: 2, backendSessionId: "s3", checkout: "/work/wt" },
    };
    const paneIdMap = new Map([
      ["old-1", "new-1"],
      ["old-2", "new-2"],
    ]);
    const placements = collectUnhydratedSplitPlacements(savedGroups, leaves, paneIdMap);
    const placement = placements.get("s3")!;
    expect(placement).toBeDefined();
    expect(placement.groupId).toBe("pair-1");
    expect(placement.peerPaneIds).toContain("new-2");
    expect(placement.meta.checkout).toBe("/work/wt");

    const liveGroup: SplitGroup = {
      id: "pair-1",
      name: "Agents",
      tree: splitPane(leaf("new-1"), "new-1", "new-2", "row", "after", 0.5) as SplitBranch,
    };
    const reseated = reseatIntoSavedSplitGroup(
      [liveGroup],
      [{ id: "new-1" }, { id: "new-2" }, { id: "new-3" }],
      "new-3",
      placement,
    );
    expect(reseated.seated).toBe(true);
    expect(reseated.groups).toHaveLength(1);
    expect(leafPaneIds(reseated.groups[0].tree)).toEqual(["new-1", "new-2", "new-3"]);
  });

  it("recreates a collapsed 2-pane split group when its surviving peer is still open", () => {
    const savedGroups: SplitGroup[] = [
      { id: "pair-wt", name: "Worktree", tree: splitPane(leaf("old-1"), "old-1", "old-2", "row", "after", 0.6) as SplitBranch },
    ];
    const leaves = {
      "old-1": { launcher: "shell" as const, slotIndex: 0, backendSessionId: "s1" },
      "old-2": { launcher: "claude" as const, slotIndex: 1, backendSessionId: "s2", checkout: "/work/wt" },
    };
    const paneIdMap = new Map([["old-1", "new-1"]]);
    const placements = collectUnhydratedSplitPlacements(savedGroups, leaves, paneIdMap);
    const placement = placements.get("s2")!;
    expect(placement.peerPaneIds).toEqual(["new-1"]);

    // 2-pane group collapsed on reload so splitGroups is currently empty
    const reseated = reseatIntoSavedSplitGroup(
      [],
      [{ id: "new-1" }, { id: "new-2" }],
      "new-2",
      placement,
    );
    expect(reseated.seated).toBe(true);
    expect(reseated.groups).toHaveLength(1);
    expect(reseated.groups[0].id).toBe("pair-wt");
    expect(reseated.groups[0].name).toBe("Worktree");
    expect(leafPaneIds(reseated.groups[0].tree)).toEqual(["new-1", "new-2"]);
  });

  it("leaves the tab flat when neither the saved group nor any peer still exists", () => {
    const savedGroups: SplitGroup[] = [
      { id: "pair-gone", tree: splitPane(leaf("old-1"), "old-1", "old-2", "row", "after", 0.5) as SplitBranch },
    ];
    const leaves = {
      "old-1": { launcher: "shell" as const, slotIndex: 0, backendSessionId: "s1" },
      "old-2": { launcher: "claude" as const, slotIndex: 1, backendSessionId: "s2", checkout: "/work/wt" },
    };
    const placements = collectUnhydratedSplitPlacements(savedGroups, leaves, new Map([["old-1", "new-1"]]));
    const reseated = reseatIntoSavedSplitGroup(
      [],
      [{ id: "new-2" }], // new-1 was closed
      "new-2",
      placements.get("s2")!,
    );
    expect(reseated.seated).toBe(false);
    expect(reseated.groups).toEqual([]);
  });
});

describe("a failed listing is not an empty one", () => {
  const base = { pending: true, settled: false, failed: false, timedOut: false, hasTabs: false, requestWillOpenFirstTab: false, fallbackOpened: false };

  it("failed: opens the fallback shell at once and never restores from nothing", () => {
    expect(restoreStep({ ...base, failed: true })).toBe("open-fallback-shell");
    // Before: the failure set `settled`, so this was "restore" with no session to find.
    const steps = [
      restoreStep({ ...base, failed: true, hasTabs: true, fallbackOpened: true }),
      restoreStep({ ...base, failed: true, timedOut: true, hasTabs: true, fallbackOpened: true }),
    ];
    expect(steps).toEqual(["wait", "wait"]);
  });

  it("failed, then listed: the strip is restored", () => {
    expect(restoreStep({ ...base, failed: true, hasTabs: true, fallbackOpened: true })).toBe("wait");
    expect(restoreStep({ ...base, failed: false, settled: true, hasTabs: true, fallbackOpened: true })).toBe("restore");
    expect(restoreStep({ ...base, failed: true, settled: true, hasTabs: true, fallbackOpened: true })).toBe("restore");
  });

  it("failed with a request opening the first tab: no shell is added", () => {
    expect(restoreStep({ ...base, failed: true, requestWillOpenFirstTab: true })).toBe("wait");
  });
});
