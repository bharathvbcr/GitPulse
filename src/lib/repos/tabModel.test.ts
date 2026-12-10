import { describe, expect, it } from "vitest";
import {
  activateAt,
  activateTab,
  assertWorkspaceInvariants,
  closeOtherTabs,
  closeTab,
  closeTabsToTheRight,
  emptyWorkspace,
  MAX_OPEN_TABS,
  openTab,
  pinTab,
  rememberRecent,
  removeRecent,
  reopenLastClosed,
  reorderTab,
  moveTabTo,
  setTabGroup,
  setTabColor,
  setGroupColor,
  setGroupCollapsed,
  toggleGroupCollapsed,
  isGroupCollapsed,
  renameGroup,
  ungroupTabs,
  closeGroup,
  groupByParentFolder,
  collapseAllGroups,
  collapseInactiveGroups,
  expandAllGroups,
  type WorkspaceTabs,
} from "./tabModel";
import { mulberry32Uint32 } from "../__tests__/prng";

const opts = { caseInsensitive: true };

function mustOpen(ws: WorkspaceTabs, path: string, pinned = false) {
  const result = openTab(ws, path, opts, { pinned });
  expect(result.ok).toBe(true);
  if (!result.ok) throw new Error("open failed");
  assertWorkspaceInvariants(result.workspace, opts);
  return result;
}

describe("openTab", () => {
  it("rejects invalid paths without mutating the workspace", () => {
    const ws = emptyWorkspace();
    const result = openTab(ws, "   ", opts);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.reason).toBe("invalid");
    expect(result.workspace).toBe(ws);
  });

  it("activates an existing tab instead of duplicating slash/case variants", () => {
    let ws = emptyWorkspace();
    ws = mustOpen(ws, "/Users/acme/gitpulse").workspace;
    const again = mustOpen(ws, "/Users/acme/gitpulse/");
    expect(again.created).toBe(false);
    expect(again.workspace.tabs).toHaveLength(1);
    expect(again.workspace.activeId).toBe(again.id);
  });

  it("fails closed at the tab cap instead of evicting", () => {
    let ws = emptyWorkspace();
    for (let i = 0; i < MAX_OPEN_TABS; i += 1) {
      ws = mustOpen(ws, `/repos/project-${i}`).workspace;
    }
    const overflow = openTab(ws, "/repos/overflow", opts);
    expect(overflow.ok).toBe(false);
    if (overflow.ok) return;
    expect(overflow.reason).toBe("capacity");
    expect(overflow.workspace.tabs).toHaveLength(MAX_OPEN_TABS);
  });
});

describe("closeTab", () => {
  it("activates the right neighbor, then the left, then empties", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    const c = mustOpen(b.workspace, "/r/c");
    const closedB = closeTab(c.workspace, b.id);
    expect(closedB.workspace.activeId).toBe(c.id);
    const closedC = closeTab(closedB.workspace, c.id);
    expect(closedC.workspace.activeId).toBe(a.id);
    const closedA = closeTab(closedC.workspace, a.id);
    expect(closedA.workspace.tabs).toHaveLength(0);
    expect(closedA.workspace.activeId).toBeNull();
    expect(closedA.workspace.lastClosed[0]).toBe("/r/a");
  });

  it("is a no-op for an unknown id", () => {
    const ws = mustOpen(emptyWorkspace(), "/r/a").workspace;
    const result = closeTab(ws, "missing");
    expect(result.reason).toBe("missing");
    expect(result.workspace).toBe(ws);
  });
});

describe("activate and reorder", () => {
  it("activates by index and clamps activateAt", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    const c = mustOpen(b.workspace, "/r/c");
    ws = c.workspace;
    expect(activateAt(ws, 0).activeId).toBe(a.id);
    ws = activateAt(ws, 1);
    expect(ws.activeId).toBe(b.id);
    expect(activateAt(ws, 99).activeId).toBe(c.id);
    expect(activateAt(ws, -4).activeId).toBe(a.id);
    expect(activateTab(ws, "nope")).toBe(ws);
  });

  it("reorders within bounds and ignores out-of-range indexes", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    const c = mustOpen(b.workspace, "/r/c");
    ws = reorderTab(c.workspace, 0, 2);
    expect(ws.tabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/c", "/r/a"]);
    expect(reorderTab(ws, -1, 1)).toBe(ws);
    expect(reorderTab(ws, 0, 0)).toBe(ws);
  });

  it("moves a tab by id to an index", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    const c = mustOpen(b.workspace, "/r/c");
    ws = c.workspace;
    ws = moveTabTo(ws, a.id, 2);
    expect(ws.tabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/c", "/r/a"]);
    expect(ws.activeId).toBe(c.id);
    ws = moveTabTo(ws, a.id, 1);
    expect(ws.tabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/a", "/r/c"]);
    expect(moveTabTo(ws, "missing", 0)).toBe(ws);
    expect(moveTabTo(ws, a.id, 1)).toBe(ws);
    expect(moveTabTo(ws, a.id, 8)).toBe(ws);
  });

});

describe("pin close-others and recents", () => {
  it("close others keeps the requested tab and records the rest", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    const c = mustOpen(b.workspace, "/r/c");
    ws = closeOtherTabs(c.workspace, b.id);
    expect(ws.tabs).toHaveLength(1);
    expect(ws.tabs[0].id).toBe(b.id);
    expect(ws.lastClosed).toEqual(["/r/c", "/r/a"]);
  });

  it("close to the right drops trailing tabs and keeps the pivot active", () => {
    let ws = emptyWorkspace();
    const a = mustOpen(ws, "/r/a");
    const b = mustOpen(a.workspace, "/r/b");
    ws = mustOpen(b.workspace, "/r/c").workspace;
    ws = activateTab(ws, a.id);
    ws = closeTabsToTheRight(ws, a.id);
    expect(ws.tabs.map((tab) => tab.path)).toEqual(["/r/a"]);
    expect(ws.activeId).toBe(a.id);
    expect(ws.lastClosed).toEqual(["/r/c", "/r/b"]);
  });

  it("pin is a no-op for unknown ids and recents dedupe by identity", () => {
    let ws = mustOpen(emptyWorkspace(), "/r/GitPulse").workspace;
    expect(pinTab(ws, "missing", true)).toBe(ws);
    ws = pinTab(ws, ws.tabs[0].id, true);
    expect(ws.tabs[0].pinned).toBe(true);
    ws = rememberRecent(ws, "/r/gitpulse/", opts);
    expect(ws.recents).toEqual(["/r/gitpulse"]);
    ws = removeRecent(ws, "/R/GITPULSE", opts);
    expect(ws.recents).toEqual([]);
  });

  it("reopens the most recently closed tab", () => {
    let ws = mustOpen(emptyWorkspace(), "/r/a").workspace;
    const closed = closeTab(ws, ws.tabs[0].id);
    const reopened = reopenLastClosed(closed.workspace, opts);
    expect(reopened.ok).toBe(true);
    if (!reopened.ok) return;
    expect(reopened.workspace.tabs[0].path).toBe("/r/a");
    expect(reopened.workspace.lastClosed).toEqual([]);
  });
});

describe("tab grouping and folder heads", () => {
  it("sets, updates, and clears tab groups", () => {
    let ws = emptyWorkspace();
    const t1 = mustOpen(ws, "/code/devtools/repo1");
    const t2 = mustOpen(t1.workspace, "/code/devtools/repo2");
    ws = setTabGroup(t2.workspace, t1.id, "devtools");
    expect(ws.tabs.find((t) => t.id === t1.id)?.group).toBe("devtools");
    expect(ws.tabs.find((t) => t.id === t2.id)?.group).toBeNull();

    ws = setTabGroup(ws, t1.id, "   ");
    expect(ws.tabs.find((t) => t.id === t1.id)?.group).toBeNull();
  });

  it("automatically groups tabs by parent folder", () => {
    let ws = emptyWorkspace();
    ws = mustOpen(ws, "/Users/dev/code/devtools/GitPulse").workspace;
    ws = mustOpen(ws, "/Users/dev/code/web/frontend").workspace;
    ws = mustOpen(ws, "/Users/dev/code/devtools/cli").workspace;
    ws = mustOpen(ws, "/Users/dev/code/web/backend").workspace;

    ws = groupByParentFolder(ws);
    const groups = ws.tabs.map((t) => t.group);
    expect(groups).toEqual(["devtools", "devtools", "web", "web"]);
    assertWorkspaceInvariants(ws, opts);
  });

  it("collapses and toggles group collapse state, expanding when active tab is activated", () => {
    let ws = emptyWorkspace();
    const t1 = mustOpen(ws, "/code/devtools/r1");
    const t2 = mustOpen(t1.workspace, "/code/devtools/r2");
    ws = setTabGroup(t2.workspace, t1.id, "devtools");
    ws = setTabGroup(ws, t2.id, "devtools");

    ws = setGroupCollapsed(ws, "devtools", true);
    expect(isGroupCollapsed(ws, "devtools")).toBe(true);

    ws = toggleGroupCollapsed(ws, "devtools");
    expect(isGroupCollapsed(ws, "devtools")).toBe(false);

    ws = setGroupCollapsed(ws, "devtools", true);
    expect(isGroupCollapsed(ws, "devtools")).toBe(true);

    // Activating t1 should auto-expand "devtools"
    ws = activateTab(ws, t1.id);
    expect(isGroupCollapsed(ws, "devtools")).toBe(false);
  });

  it("renames group and closes group", () => {
    let ws = emptyWorkspace();
    const t1 = mustOpen(ws, "/code/devtools/r1");
    const t2 = mustOpen(t1.workspace, "/code/devtools/r2");
    const t3 = mustOpen(t2.workspace, "/code/web/r3");
    ws = setTabGroup(t3.workspace, t1.id, "devtools");
    ws = setTabGroup(ws, t2.id, "devtools");
    ws = setTabGroup(ws, t3.id, "web");

    ws = renameGroup(ws, "devtools", "core-tools");
    expect(ws.tabs.find((t) => t.id === t1.id)?.group).toBe("core-tools");
    expect(ws.tabs.find((t) => t.id === t2.id)?.group).toBe("core-tools");

    const closed = closeGroup(ws, "core-tools");
    expect(closed.closedPaths).toHaveLength(2);
    expect(closed.workspace.tabs).toHaveLength(1);
    expect(closed.workspace.tabs[0].id).toBe(t3.id);
    assertWorkspaceInvariants(closed.workspace, opts);
  });

  it("ungroups tabs", () => {
    let ws = emptyWorkspace();
    const t1 = mustOpen(ws, "/code/devtools/r1");
    const t2 = mustOpen(t1.workspace, "/code/web/r2");
    ws = setTabGroup(t2.workspace, t1.id, "devtools");
    ws = setTabGroup(ws, t2.id, "web");

    ws = ungroupTabs(ws, "devtools");
    expect(ws.tabs.find((t) => t.id === t1.id)?.group).toBeNull();
    expect(ws.tabs.find((t) => t.id === t2.id)?.group).toBe("web");

    ws = ungroupTabs(ws);
    expect(ws.tabs.find((t) => t.id === t2.id)?.group).toBeNull();
  });

  it("collapses and expands all groups at once", () => {
    let ws = emptyWorkspace();
    const t1 = mustOpen(ws, "/code/devtools/r1");
    const t2 = mustOpen(t1.workspace, "/code/web/r2");
    const t3 = mustOpen(t2.workspace, "/code/infra/r3");
    ws = setTabGroup(t3.workspace, t1.id, "devtools");
    ws = setTabGroup(ws, t2.id, "web");
    ws = setTabGroup(ws, t3.id, "infra");

    ws = collapseAllGroups(ws);
    expect(ws.collapsedGroups).toEqual(expect.arrayContaining(["devtools", "web", "infra"]));
    expect(ws.collapsedGroups).toHaveLength(3);

    ws = expandAllGroups(ws);
    expect(ws.collapsedGroups).toEqual([]);

    // Collapse inactive groups leaves the group of active tab open
    ws = collapseInactiveGroups(ws);
    // Active tab is r3 (infra group), so devtools and web should be collapsed
    expect(ws.collapsedGroups).toEqual(expect.arrayContaining(["devtools", "web"]));
    expect(ws.collapsedGroups).not.toContain("infra");
    expect(ws.collapsedGroups).toHaveLength(2);
  });
});

describe("tab and group colors", () => {
  function grouped(): { ws: WorkspaceTabs; first: string; second: string; third: string } {
    let ws = emptyWorkspace();
    const first = mustOpen(ws, "/code/devtools/r1");
    const second = mustOpen(first.workspace, "/code/devtools/r2");
    const third = mustOpen(second.workspace, "/code/web/r3");
    ws = setTabGroup(third.workspace, first.id, "devtools");
    ws = setTabGroup(ws, second.id, "devtools");
    ws = setTabGroup(ws, third.id, "web");
    return { ws, first: first.id, second: second.id, third: third.id };
  }

  it("sets and clears a tab color, and refuses a value outside the palette", () => {
    const { ws, first } = grouped();
    const colored = setTabColor(ws, first, " Blue ");
    expect(colored.tabs.find((tab) => tab.id === first)?.color).toBe("blue");
    expect(setTabColor(colored, first, "nope")).toBe(colored);
    expect(setTabColor(colored, "missing", "red")).toBe(colored);
    const cleared = setTabColor(colored, first, null);
    expect(cleared.tabs.find((tab) => tab.id === first)?.color).toBeNull();
    expect(setTabColor(cleared, first, null)).toBe(cleared);
    assertWorkspaceInvariants(colored, opts);
  });

  it("colors a live group, carries the color on rename, and keeps the destination when groups fold", () => {
    const { ws, first } = grouped();
    const teal = setGroupColor(ws, "devtools", "teal");
    expect(teal.groupColors).toEqual([{ group: "devtools", color: "teal" }]);
    expect(setGroupColor(teal, "devtools", "chartreuse")).toBe(teal);
    expect(setGroupColor(teal, "absent", "red")).toBe(teal);

    const renamed = renameGroup(teal, "devtools", "core");
    expect(renamed.groupColors).toEqual([{ group: "core", color: "teal" }]);

    const web = setGroupColor(renamed, "web", "violet");
    const folded = renameGroup(web, "core", "web");
    expect(folded.tabs.find((tab) => tab.id === first)?.group).toBe("web");
    expect(folded.groupColors).toEqual([{ group: "web", color: "violet" }]);
    assertWorkspaceInvariants(folded, opts);
  });

  it("drops a group color when the group loses its last tab, including a prototype-shaped name", () => {
    let ws = emptyWorkspace();
    const opened = mustOpen(ws, "/code/odd/r1");
    ws = setTabGroup(opened.workspace, opened.id, "__proto__");
    ws = setGroupColor(ws, "__proto__", "pink");
    expect(ws.groupColors).toEqual([{ group: "__proto__", color: "pink" }]);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();

    ws = closeTab(ws, opened.id).workspace;
    expect(ws.groupColors).toEqual([]);

    const again = mustOpen(emptyWorkspace(), "/code/devtools/r1");
    ws = setGroupColor(setTabGroup(again.workspace, again.id, "devtools"), "devtools", "green");
    ws = ungroupTabs(ws, "devtools");
    expect(ws.groupColors).toEqual([]);
  });

  it("keeps a color whose group name survives parent-folder grouping", () => {
    let ws = emptyWorkspace();
    const dev = mustOpen(ws, "/code/devtools/GitPulse");
    const web = mustOpen(dev.workspace, "/code/web/frontend");
    ws = setTabGroup(web.workspace, dev.id, "devtools");
    ws = setTabGroup(ws, web.id, "custom");
    ws = setGroupColor(ws, "devtools", "blue");
    ws = setGroupColor(ws, "custom", "amber");
    ws = groupByParentFolder(ws);
    expect(ws.tabs.map((tab) => tab.group)).toEqual(["devtools", "web"]);
    expect(ws.groupColors).toEqual([{ group: "devtools", color: "blue" }]);
    assertWorkspaceInvariants(ws, opts);
  });
});

describe("adversarial stress", () => {
  it("keeps invariants across 5_000 random open/close/reorder/pin/group operations", () => {
    let ws = emptyWorkspace();
    const rng = mulberry32Uint32(0x51f1e7);
    for (let i = 0; i < 5_000; i += 1) {
      const roll = rng() % 16;
      if (roll === 0 || ws.tabs.length === 0) {
        const result = openTab(ws, `/stress/repo-${rng() % 40}`, opts, {
          pinned: rng() % 5 === 0,
          group: rng() % 3 === 0 ? `group-${rng() % 5}` : null,
        });
        if (result.ok) ws = result.workspace;
      } else if (roll === 1) {
        const victim = ws.tabs[rng() % ws.tabs.length];
        ws = closeTab(ws, victim.id).workspace;
      } else if (roll === 2 && ws.tabs.length > 0) {
        ws = activateAt(ws, rng() % ws.tabs.length);
      } else if (roll === 3 && ws.tabs.length > 0) {
        ws = activateAt(ws, ws.tabs.length - 1 - (rng() % ws.tabs.length));
      } else if (roll === 4 && ws.tabs.length > 1) {
        ws = reorderTab(ws, rng() % ws.tabs.length, rng() % ws.tabs.length);
      } else if (roll === 5 && ws.tabs.length > 0) {
        const tab = ws.tabs[rng() % ws.tabs.length];
        ws = pinTab(ws, tab.id, !tab.pinned);
      } else if (roll === 6 && ws.tabs.length > 0) {
        ws = closeOtherTabs(ws, ws.tabs[rng() % ws.tabs.length].id);
      } else if (roll === 7 && ws.tabs.length > 0) {
        ws = closeTabsToTheRight(ws, ws.tabs[rng() % ws.tabs.length].id);
      } else if (roll === 8 && ws.tabs.length > 0) {
        const tab = ws.tabs[rng() % ws.tabs.length];
        ws = setTabGroup(ws, tab.id, rng() % 2 === 0 ? `group-${rng() % 4}` : null);
      } else if (roll === 9) {
        ws = groupByParentFolder(ws);
      } else if (roll === 10) {
        ws = toggleGroupCollapsed(ws, `group-${rng() % 5}`);
      } else if (roll === 11 && ws.tabs.length > 0) {
        ws = closeGroup(ws, `group-${rng() % 5}`).workspace;
      } else if (roll === 12 && ws.tabs.length > 0) {
        const tab = ws.tabs[rng() % ws.tabs.length];
        const palette = ["red", "blue", "teal", "nope", null] as const;
        ws = setTabColor(ws, tab.id, palette[rng() % palette.length]);
      } else if (roll === 13) {
        ws = setGroupColor(ws, `group-${rng() % 5}`, rng() % 3 === 0 ? null : "violet");
      } else if (roll === 14) {
        ws = renameGroup(ws, `group-${rng() % 5}`, `group-${rng() % 5}`);
      } else if (ws.lastClosed.length > 0) {
        const reopened = reopenLastClosed(ws, opts);
        if (reopened.ok) ws = reopened.workspace;
      }
      assertWorkspaceInvariants(ws, opts);
    }
  });
});


describe("pinned tabs in collapsed groups", () => {
  function collapsedWithPin() {
    const a = mustOpen(emptyWorkspace(), "/code/devtools/r1");
    const b = mustOpen(a.workspace, "/code/devtools/r2", true);
    const c = mustOpen(b.workspace, "/code/other/r3");
    let ws = setTabGroup(c.workspace, a.id, "devtools");
    ws = setTabGroup(ws, b.id, "devtools");
    ws = setGroupCollapsed(ws, "devtools", true);
    return { ws, plain: a.id, pinned: b.id };
  }

  it("activating a pinned tab leaves its group collapsed: the tab is already on screen", () => {
    const { ws, pinned } = collapsedWithPin();
    const next = activateTab(ws, pinned);
    expect(next.activeId).toBe(pinned);
    expect(next.collapsedGroups).toEqual(["devtools"]);
    const reopened = openTab(ws, "/code/devtools/r2", opts);
    expect(reopened.workspace.collapsedGroups).toEqual(["devtools"]);
  });

  it("activating a hidden tab still opens its group", () => {
    const { ws, plain } = collapsedWithPin();
    expect(activateTab(ws, plain).collapsedGroups).toEqual([]);
    expect(openTab(ws, "/code/devtools/r1", opts).workspace.collapsedGroups).toEqual([]);
  });
});

describe("per-tab layout profile pinning", () => {
  it("sets, updates, clears, and bulk-removes profileId while keeping workspace invariants", async () => {
    const { setTabProfile, clearProfileFromTabs } = await import("./tabModel");
    const a = mustOpen(emptyWorkspace(), "/repos/a");
    const b = mustOpen(a.workspace, "/repos/b");

    let ws = setTabProfile(b.workspace, a.id, "minimal");
    ws = setTabProfile(ws, b.id, "minimal");
    expect(ws.tabs.map((t) => t.profileId)).toEqual(["minimal", "minimal"]);
    assertWorkspaceInvariants(ws, opts);

    ws = setTabProfile(ws, a.id, "  ");
    expect(ws.tabs.find((t) => t.id === a.id)?.profileId).toBe("minimal");

    ws = setTabProfile(ws, a.id, null);
    expect(ws.tabs.find((t) => t.id === a.id)?.profileId).toBeNull();

    ws = clearProfileFromTabs(ws, "minimal");
    expect(ws.tabs.every((t) => t.profileId === null)).toBe(true);
    assertWorkspaceInvariants(ws, opts);
  });
});
