// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { reconnectRunnerTab, replaceEndedTab } from "./runnerReconnect";
import { leafPaneIds, type SplitGroup } from "./splitTree";
import { MAX_STRIP_TABS, createTab, type TabState } from "./tabs";

const terminal = { id: "term-2", shell: "ssh", cwd: "/r" };
const strip = (count: number): TabState => {
  const tabs = Array.from({ length: count }, () => createTab("claude"));
  return { tabs, activeId: tabs[0]!.id };
};

describe("replacing a runner's ended tab", () => {
  it("puts the new tab in the ended one's place, split and name, and leaves the rest alone", () => {
    const state = strip(3);
    const [first, ended, last] = state.tabs;
    ended!.name = "claude · box";
    const groups: SplitGroup[] = [{
      id: "g",
      activePaneId: ended!.id,
      tree: { kind: "branch", id: "b", dir: "row", ratio: 0.5, a: { kind: "leaf", paneId: first!.id }, b: { kind: "leaf", paneId: ended!.id } } as unknown as SplitGroup["tree"],
    }];
    const next = replaceEndedTab(state, groups, ended!.id, terminal, { launcher: "claude", focus: true })!;
    expect(next.state.tabs.map((tab) => tab.id)).toEqual([first!.id, next.id, last!.id]);
    expect(next.state.tabs[1]).toMatchObject({ attachSessionId: "term-2", attachSpawned: terminal, name: "claude · box" });
    expect(next.state.activeId).toBe(next.id);
    expect(leafPaneIds(next.groups[0]!.tree)).toEqual([first!.id, next.id]);
    expect(next.groups[0]!.activePaneId).toBe(next.id);
  });

  it("keeps the person's name and pin", () => {
    const state = strip(2);
    Object.assign(state.tabs[1]!, { name: "prod fix", userNamed: true, pinned: true, checkout: "/r/lane" });
    const next = replaceEndedTab(state, [], state.tabs[1]!.id, terminal, { focus: true })!;
    expect(next.state.tabs[1]).toMatchObject({ id: next.id, name: "prod fix", userNamed: true, pinned: true, checkout: "/r/lane" });
  });

  it("works in a full strip, because the ended tab's place is free", () => {
    const state = strip(MAX_STRIP_TABS);
    const next = replaceEndedTab(state, [], state.tabs[2]!.id, terminal, { focus: true })!;
    expect(next.state.tabs).toHaveLength(MAX_STRIP_TABS);
    expect(next.state.tabs[2]!.id).toBe(next.id);
  });

  it("replaces nothing when the ended tab is already gone", () => {
    expect(replaceEndedTab(strip(1), [], "gone", terminal, {})).toBeNull();
  });
});

describe("reconnecting a runner's session from its ended tab", () => {
  const describeCause = (cause: unknown) => (cause as Error).message;

  it("opens the tab on the terminal the runner handed back", async () => {
    const reconnect = vi.fn(async () => terminal);
    const open = vi.fn(async () => {});
    await reconnectRunnerTab({ runnerSessionId: "run-1", reconnect, open, describe: describeCause });
    expect(reconnect).toHaveBeenCalledWith({ sessionId: "run-1" });
    expect(open).toHaveBeenCalledWith(terminal);
  });

  it("opens nothing on a refusal, so the ended tab stays", async () => {
    const refusal = new Error("[runner_unreachable] no route");
    const open = vi.fn(async () => {});
    const outcome = reconnectRunnerTab({ runnerSessionId: "run-1", reconnect: () => Promise.reject(refusal), open, describe: describeCause });
    await expect(outcome).rejects.toBe(refusal);
    expect(open).not.toHaveBeenCalled();
  });

  it("says the session is connected when only its tab failed", async () => {
    const outcome = reconnectRunnerTab({ runnerSessionId: "run-1", reconnect: async () => terminal, open: () => Promise.reject(new Error("busy")), describe: describeCause });
    await expect(outcome).rejects.toThrow("The session is reconnected, but its terminal tab did not open: busy");
  });
});
