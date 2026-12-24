// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildRestoredStrip,
  buildTabStrip,
  composeWorkspaceWithStrip,
  leafKeepsTab,
  mergeRestoredTabs,
  parsePersistedTabStrip,
  restoreStep,
  planReloadRestore,
  stripWorthWaitingFor,
  type AdoptedFact,
  type PersistedTabStrip,
} from "./reloadRestore";
import { parsePersistedSplitWorkspace, serializeSplitWorkspace, leaf, splitPane } from "./splitTree";
import { createTab, type TerminalTab } from "./tabs";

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

  it("drops entries with no backend id or a non-terminal launcher, and keeps file tabs", () => {
    const s = strip([{ id: "tab-1", session: "a" }]);
    (s.leaves as Record<string, unknown>)["tab-2"] = { launcher: "browser", slotIndex: 1, backendSessionId: "b" };
    (s.leaves as Record<string, unknown>)["tab-3"] = { launcher: "shell", slotIndex: 2 };
    (s.leaves as Record<string, unknown>)["tab-4"] = { launcher: "file", slotIndex: 3, filePath: "README.md" };
    (s.leaves as Record<string, unknown>)["tab-5"] = { launcher: "unknown", slotIndex: 4, backendSessionId: "u" };
    const order = ["tab-1", "tab-2", "tab-3", "tab-4", "tab-5"];
    const p = plan({ ...s, order }, [fact("a"), fact("b"), fact("u")]);
    // A tab with no session has nothing to take over later, so it is never deferred.
    expect(p.tabs.map((t) => [t.oldId, t.launcher, t.sessionId, t.eager])).toEqual([
      ["tab-1", "shell", "a", true],
      ["tab-4", "file", null, true],
    ]);
    expect(p.dropped).toEqual(["tab-2", "tab-3", "tab-5"]);
  });

  it("counts file tabs against the bound too", () => {
    const s = strip([{ id: "tab-1", session: "a" }]);
    (s.leaves as Record<string, unknown>)["tab-0"] = { launcher: "file", slotIndex: 0, filePath: "a.ts" };
    const p = planReloadRestore({
      strip: { ...s, order: ["tab-0", "tab-1"] },
      available: [fact("a")],
      belongsHere,
      splitLeafIds: new Set(),
      maxTabs: 1,
    });
    expect(p.tabs.map((t) => t.oldId)).toEqual(["tab-0"]);
    expect(p.dropped).toEqual(["tab-1"]);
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

  it("keeps a worktree-hosted tab's checkout across two reloads in a row", () => {
    const wt = "/work/wt-feature";
    const initial = createTab("claude");
    initial.checkout = wt;
    const available = [fact("s-wt", { repoPath: wt, launcher: "claude" })];

    const saved1 = buildTabStrip([initial], initial.id, () => "s-wt", () => false)!;
    expect(saved1.leaves[initial.id].checkout).toBe(wt);
    const built1 = buildRestoredStrip(plan(saved1, available));
    expect(built1.state.tabs).toHaveLength(1);
    expect(built1.state.tabs[0].checkout).toBe(wt);

    // The restored tab is what the second reload saves: without its checkout the
    // session, which runs in the worktree, would no longer be this dock's.
    const saved2 = buildTabStrip(built1.state.tabs, built1.state.activeId, (t) => t.attachSessionId, () => false)!;
    expect(saved2.leaves[built1.state.tabs[0].id].checkout).toBe(wt);
    const built2 = buildRestoredStrip(plan(saved2, available));
    expect(built2.state.tabs).toHaveLength(1);
    expect(built2.state.tabs[0].attachSessionId).toBe("s-wt");
    expect(built2.state.tabs[0].checkout).toBe(wt);
  });

  it("reopens file and snippet tabs where they were, never deferred", () => {
    const shell = createTab("shell");
    const file = createTab("file");
    file.filePath = "src/main.ts";
    file.checkout = "/work/wt-a";
    file.revealLine = 42;
    file.revealColumn = 7;
    const snippet = createTab("file");
    snippet.snippet = { title: "git status", content: "On branch main\n" };

    const saved = buildTabStrip(
      [shell, file, snippet],
      file.id,
      (t) => (t.id === shell.id ? "s-shell" : null),
      () => false,
    )!;
    expect(saved.order).toEqual([shell.id, file.id, snippet.id]);
    expect(saved.activeId).toBe(file.id);

    const built = buildRestoredStrip(plan(saved, [fact("s-shell")]));
    expect(built.state.tabs.map((t) => t.launcher)).toEqual(["shell", "file", "file"]);
    expect(built.state.activeId).toBe(built.idMap.get(file.id));
    expect(built.state.tabs[1]).toMatchObject({ filePath: "src/main.ts", checkout: "/work/wt-a", revealLine: 42, revealColumn: 7 });
    expect(built.state.tabs[2]).toMatchObject({ snippet: { title: "git status", content: "On branch main\n" } });
    // The file tab is focused, so the shell behind it waits; the others have no session to wait for.
    expect([...built.deferred]).toEqual([built.idMap.get(shell.id)]);
  });

  it("restores file tabs alone when every session has ended", () => {
    const shell = createTab("shell");
    const file = createTab("file");
    file.filePath = "README.md";
    const saved = buildTabStrip([shell, file], shell.id, (t) => (t.id === shell.id ? "gone" : null), () => false)!;
    const p = plan(saved, []);
    expect(p.dropped).toEqual([shell.id]);
    const built = buildRestoredStrip(p);
    expect(built.state.tabs.map((t) => t.launcher)).toEqual(["file"]);
    expect(built.state.activeId).toBe(built.idMap.get(file.id));
    expect(built.idMap.has(shell.id)).toBe(false);
  });
});

describe("leafKeepsTab (tab numbers start over with each page)", () => {
  const agent = { launcher: "claude", slotIndex: 0, backendSessionId: "s-old", checkout: "/work/wt-a" } as const;
  it("refuses a fresh tab that only carries a dead session's number", () => {
    expect(leafKeepsTab(agent, undefined)).toBe(false);
    expect(leafKeepsTab(agent, null)).toBe(false);
    expect(leafKeepsTab(agent, "s-new")).toBe(false);
  });
  it("keeps the tab holding the same session, and a leaf that saved none", () => {
    expect(leafKeepsTab(agent, "s-old")).toBe(true);
    expect(leafKeepsTab({ launcher: "shell", slotIndex: 0 }, "s-new")).toBe(true);
    expect(leafKeepsTab(undefined, "s-new")).toBe(true);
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

  it("saves terminal tabs with a live backend id beside file and snippet tabs, in order, and skips ended, id-less and browser tabs", () => {
    const [a, b, c, d, e, f, g, h] = [
      tab("shell"),
      tab("claude"),
      tab("shell"),
      tab("browser"),
      tab("shell"),
      tab("file"),
      tab("file"),
      tab("file"),
    ];
    d.url = "http://localhost:3000";
    f.filePath = "src/app.ts";
    g.snippet = { title: "Output", content: "ok" };
    // A folder pane's record does not say it is one, so it could only come back as something else.
    h.folderMode = true;
    const ids: Record<string, string> = { [a.id]: "sa", [b.id]: "sb", [c.id]: "sc", [d.id]: "sd" };
    const saved = buildTabStrip([a, b, c, d, e, f, g, h], b.id, (t) => ids[t.id], (t) => t.id === c.id);
    expect(saved?.order).toEqual([a.id, b.id, f.id, g.id]);
    expect(saved?.activeId).toBe(b.id);
    expect(saved?.leaves[b.id].backendSessionId).toBe("sb");
    expect(saved?.leaves[f.id]).not.toHaveProperty("backendSessionId");
    expect(saved?.leaves[f.id]).toMatchObject({ launcher: "file", filePath: "src/app.ts" });
    expect(saved?.leaves[g.id]).toMatchObject({ launcher: "file", snippet: { title: "Output", content: "ok" } });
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

  it("only holds the dock open for a strip that names a session or a file tab", () => {
    expect(stripWorthWaitingFor(null)).toBe(false);
    expect(stripWorthWaitingFor(strip([{ id: "tab-1", session: "a" }]))).toBe(true);
    const only = (meta: PersistedTabStrip["leaves"][string]): PersistedTabStrip => ({ activeId: "tab-1", order: ["tab-1"], leaves: { "tab-1": meta } });
    expect(stripWorthWaitingFor(only({ launcher: "file", slotIndex: 0, filePath: "README.md" }))).toBe(true);
    expect(stripWorthWaitingFor(only({ launcher: "browser", slotIndex: 0, url: "http://localhost:3000" }))).toBe(false);
    expect(stripWorthWaitingFor(only({ launcher: "shell", slotIndex: 0 }))).toBe(false);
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
