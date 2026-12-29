// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { buildTabStrip, composeWorkspaceWithStrip, parsePersistedTabStrip } from "./reloadRestore";
import { leafPaneIds, parsePersistedSplitWorkspace, type PersistedSplitLeafMeta, type SplitGroup, type SplitNode } from "./splitTree";
import {
  captureLostGroups,
  composeWithLost,
  describeLost,
  LOST_SPLIT_DAYS,
  lostGroupNote,
  opensByItself,
  parseLostGroups,
  planReopen,
  reusableFileTabs,
  withoutLostGroup,
  type LostSplits,
} from "./splitRecovery";
import { openFileTab, openTab, type TabState } from "./tabs";

const NOW = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;

function group(id: string, ids: readonly string[], name?: string): SplitGroup {
  const node = (rest: readonly string[], at: number): SplitNode =>
    rest.length === 1
      ? { kind: "leaf", paneId: rest[0] }
      : { kind: "branch", id: `${id}-${at}`, direction: "row", ratio: 0.5, a: { kind: "leaf", paneId: rest[0] }, b: node(rest.slice(1), at + 1) };
  return { id, tree: node(ids, 0) as SplitGroup["tree"], ...(name ? { name } : {}) };
}

function meta(launcher: PersistedSplitLeafMeta["launcher"], extra: Partial<PersistedSplitLeafMeta> = {}): PersistedSplitLeafMeta {
  return { launcher, slotIndex: 0, ...extra };
}

const ended = (launcher: PersistedSplitLeafMeta["launcher"], id: string, extra: Partial<PersistedSplitLeafMeta> = {}) =>
  meta(launcher, { backendSessionId: id, ...extra });

function lose(leaves: Record<string, PersistedSplitLeafMeta>, cameBack: readonly string[] = [], name?: string): LostSplits | null {
  return captureLostGroups(
    { groups: [group("pair-1", Object.keys(leaves), name)], leaves },
    new Map(cameBack.map((id) => [id, `new-${id}`])),
    NOW,
  );
}

const room = {
  tabs: 10,
  sessions: 10,
  browser: true,
  launchers: new Set<string>(),
  reusable: () => [] as string[],
};

/** The value a page writes when its dock holds one fresh shell and no split. */
function freshShellWrite(lost: LostSplits | null, now = NOW): string {
  const state = openTab({ tabs: [], activeId: null }, "shell");
  const strip = buildTabStrip(state.tabs, state.activeId, () => "fresh-session", () => false);
  return composeWithLost(composeWorkspaceWithStrip(null, strip), lost, now)!;
}

describe("splitRecovery", () => {
  it("keeps a split whose sessions are gone through a strip-only write and a second restart", () => {
    const lost = lose({ "tab-1": ended("claude", "s1"), "tab-2": ended("shell", "s2") });
    expect(lost).not.toBeNull();

    const saved = freshShellWrite(lost);
    // The live layout reads as it always did: a strip and no split.
    expect(parsePersistedSplitWorkspace(saved)).toBeNull();
    expect(parsePersistedTabStrip(saved)?.order).toHaveLength(1);

    const second = parseLostGroups(saved, NOW + DAY)!;
    const third = parseLostGroups(freshShellWrite(second, NOW + DAY), NOW + 2 * DAY)!;
    expect(describeLost(third, third.groups[0])).toBe("Claude, shell");
    // Restarting does not start the days again.
    expect(third.savedAt).toBe(NOW);
  });

  it("keeps no title, session id, snippet text or page address, and only a name the person typed", () => {
    const lost = lose({
      "tab-1": ended("claude", "session-id", { title: "agent-title", launchName: "launch-name", name: "launch-name" }),
      "tab-2": ended("shell", "session-id", { name: "mine", userNamed: true, pinned: true, checkout: "/shell-checkout" }),
      "tab-3": meta("file", { snippet: { title: "snippet-title", content: "snippet-text" } }),
      "tab-4": meta("browser", { url: "https://page.example/address" }),
      "tab-5": meta("file", { filePath: "src/a.ts", checkout: "/wt", revealLine: 4 }),
      "tab-6": ended("claude", "session-id", { parentSessionId: "parent-id" }),
    })!;
    const text = composeWithLost(null, lost, NOW)!;
    for (const gone of ["agent-title", "launch-name", "session-id", "snippet", "page.example", "parent-id", "shell-checkout", "revealLine"]) {
      expect(text, gone).not.toContain(gone);
    }
    expect(parseLostGroups(text, NOW)!.leaves).toEqual({
      "tab-1": { launcher: "claude" },
      "tab-2": { launcher: "shell", name: "mine", userNamed: true, pinned: true },
      "tab-4": { launcher: "browser" },
      "tab-5": { launcher: "file", filePath: "src/a.ts", checkout: "/wt" },
    });
  });

  it("cuts a value that holds more down on the way in too", () => {
    const raw = JSON.stringify({
      lost: {
        savedAt: NOW,
        groups: [group("g", ["a", "b"])],
        leaves: { a: ended("shell", "session-id", { title: "t" }), b: meta("browser", { url: "https://page.example/" }) },
      },
    });
    expect(parseLostGroups(raw, NOW)!.leaves).toEqual({ a: { launcher: "shell" }, b: { launcher: "browser" } });
  });

  it("records nothing when every terminal came back, or a split held none", () => {
    expect(lose({ a: ended("claude", "s1"), b: ended("shell", "s2") }, ["a", "b"])).toBeNull();
    expect(lose({ a: meta("file", { filePath: "a" }), b: meta("browser") })).toBeNull();
    expect(lose({ a: meta("shell"), b: meta("shell") })).toBeNull();
  });

  it("leaves out the terminals that did come back, so none is offered twice", () => {
    expect(lose({ a: ended("claude", "s1"), b: ended("shell", "s2"), c: meta("file", { filePath: "x" }) }, ["a", "c"])).toBeNull();
    const lost = lose({ a: ended("claude", "s1"), b: ended("shell", "s2"), c: ended("shell", "s3") }, ["a"])!;
    expect(describeLost(lost, lost.groups[0])).toBe("2 shells");
  });

  it("reads a malformed value as nothing", () => {
    const good = { savedAt: NOW, groups: [group("g", ["a", "b"])], leaves: { a: meta("shell"), b: meta("shell") } };
    expect(parseLostGroups(JSON.stringify({ lost: good }), NOW)).not.toBeNull();
    for (const bad of [
      null, 1, "x", [], {},
      { ...good, savedAt: "now" }, { ...good, groups: {} }, { ...good, leaves: [] },
      { ...good, leaves: { a: meta("shell"), b: { launcher: "rm" } } },
    ]) {
      expect(parseLostGroups(JSON.stringify({ lost: bad }), NOW)).toBeNull();
    }
    for (const raw of [null, "", "{", "null", "[]"]) expect(parseLostGroups(raw, NOW)).toBeNull();
  });

  it("expires after 14 days, on read and on the next write", () => {
    const lost = lose({ a: ended("shell", "s1"), b: ended("shell", "s2") });
    const last = NOW + LOST_SPLIT_DAYS * DAY;
    const saved = composeWithLost(null, lost, NOW);
    expect(LOST_SPLIT_DAYS).toBe(14);
    expect(parseLostGroups(saved, last)).not.toBeNull();
    expect(parseLostGroups(saved, last + 1)).toBeNull();
    expect(composeWithLost("{}", lost, last)).toContain("lost");
    expect(composeWithLost("{}", lost, last + 1)).toBe("{}");
  });

  it("does not change what is saved when nothing was lost", () => {
    expect(composeWithLost(null, null, NOW)).toBeNull();
    expect(composeWithLost('{"version":3}', null, NOW)).toBe('{"version":3}');
  });

  it("keeps at most eight splits", () => {
    const groups = Array.from({ length: 10 }, (_, at) => group(`g${at}`, [`a${at}`, `b${at}`]));
    const leaves = Object.fromEntries(groups.flatMap((g) => leafPaneIds(g.tree)).map((id) => [id, ended("shell", id)]));
    const lost = captureLostGroups({ groups, leaves }, new Map(), NOW)!;
    expect(lost.groups).toHaveLength(8);
    expect(Object.keys(lost.leaves)).toHaveLength(16);
  });

  it("plans every pane in tree order, or none when there is room for all but one", () => {
    const lost = lose({ a: ended("claude", "s1"), b: ended("shell", "s2"), c: meta("file", { filePath: "x" }) })!;
    const [g] = lost.groups;
    const plan = planReopen(lost, g, { ...room, tabs: 3, sessions: 2 });
    expect(plan.ok && plan.panes.map((pane) => pane.leaf.launcher)).toEqual(["claude", "shell", "file"]);
    expect(planReopen(lost, g, { ...room, tabs: 2 })).toEqual({ ok: false, reason: "tabs" });
    expect(planReopen(lost, g, { ...room, sessions: 1 })).toEqual({ ok: false, reason: "sessions" });
    // An open file takes no new tab, and only one pane may have it.
    const reused = planReopen(lost, g, { ...room, tabs: 2, reusable: (leaf) => (leaf.launcher === "file" ? ["tab-9"] : []) });
    expect(reused.ok && reused.panes.map((pane) => pane.reuseTabId)).toEqual([null, null, "tab-9"]);
  });

  it("refuses a saved launcher that is gone, and pages this computer cannot show", () => {
    const custom = lose({ a: ended("shell", "s1", { customLauncher: { id: "mine", label: "My tool" } }), b: ended("shell", "s2") })!;
    expect(planReopen(custom, custom.groups[0], room)).toEqual({ ok: false, reason: "launcher", label: "My tool" });
    expect(planReopen(custom, custom.groups[0], { ...room, launchers: new Set(["mine"]) }).ok).toBe(true);
    const page = lose({ a: ended("shell", "s1"), b: meta("browser", { url: "https://page.example/" }) })!;
    expect(planReopen(page, page.groups[0], { ...room, browser: false })).toEqual({ ok: false, reason: "browser" });
  });

  it("lets only plain shells and files open by themselves", () => {
    const by = (other: PersistedSplitLeafMeta) => {
      const lost = lose({ a: ended("shell", "s1"), b: other })!;
      return opensByItself(lost, lost.groups[0]);
    };
    expect(by(ended("shell", "s2"))).toBe(true);
    expect(by(meta("file", { filePath: "x" }))).toBe(true);
    expect(by(ended("claude", "s2"))).toBe(false);
    expect(by(ended("shell", "s2", { customLauncher: { id: "mine", label: "My tool" } }))).toBe(false);
    expect(by(meta("browser"))).toBe(false);
  });

  it("says what the split held and what does not come back", () => {
    const agents = lose({ a: ended("claude", "s1"), b: ended("shell", "s2"), c: ended("shell", "s3"), d: meta("browser") })!;
    expect(describeLost(agents, agents.groups[0])).toBe("Claude, 2 shells, page");
    expect(lostGroupNote(agents, agents.groups[0])).toBe(
      "Agents start fresh; earlier conversations are not resumed. Pages are not restored.",
    );
    const shells = lose({ a: ended("shell", "s1"), b: ended("shell", "s2") }, [], "Build")!;
    expect(describeLost(shells, shells.groups[0])).toBe("Build (2 shells)");
    expect(lostGroupNote(shells, shells.groups[0])).toBe("");
  });

  it("drops one split and its panes, and the whole record with the last", () => {
    const groups = [group("g1", ["a", "b"]), group("g2", ["c", "d"])];
    const leaves = Object.fromEntries(["a", "b", "c", "d"].map((id) => [id, ended("shell", id)]));
    const lost = captureLostGroups({ groups, leaves }, new Map(), NOW)!;
    const left = withoutLostGroup(lost, "g1")!;
    expect(Object.keys(left.leaves)).toEqual(["c", "d"]);
    expect(withoutLostGroup(left, "g2")).toBeNull();
  });

  it("reuses an open file, but not one in a split with a terminal, in another checkout or on another path", () => {
    let state: TabState = openTab({ tabs: [], activeId: null }, "shell");
    const shell = state.tabs[0].id;
    const open = (filePath: string, checkout?: string) => {
      const opened = openFileTab(state, { filePath, checkout, reuseExisting: false, focus: false });
      state = opened.state;
      return opened.id!;
    };
    const free = open("a.ts");
    const beside = open("b.ts");
    open("a.ts", "/wt");
    const reusable = reusableFileTabs(state, [group("live", [shell, beside])]);
    expect(reusable({ launcher: "file", filePath: "a.ts" })).toEqual([free]);
    expect(reusable({ launcher: "file", filePath: "b.ts" })).toEqual([]);
    expect(reusable({ launcher: "file" })).toEqual([]);
    expect(reusable({ launcher: "shell" })).toEqual([]);
  });
});
