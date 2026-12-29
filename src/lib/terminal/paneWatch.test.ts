// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NOTICE_MS, PANE_RECHECK_MS, createPaneWatch, paneFault, paneFaultText, reopenShellTab, type PaneFacts } from "./paneWatch";
import { leafPaneIds, splitPane, type SplitGroup } from "./splitTree";
import { MAX_STRIP_TABS, createTab, type TabState } from "./tabs";

const FINE: PaneFacts = { inDocument: true, hasBox: true, mounted: true };
const ABSENT: PaneFacts = { inDocument: false, hasBox: false, mounted: false };

function setup(initial: Record<string, PaneFacts>) {
  const state = { panes: initial };
  const onFault = vi.fn();
  const watch = createPaneWatch({ shown: () => Object.keys(state.panes), facts: (id) => state.panes[id], onFault });
  return { state, onFault, watch };
}

describe("paneFault", () => {
  it("tells a session that never mounted from a pane that is not laid out", () => {
    expect(paneFault(FINE)).toBeNull();
    expect(paneFault(ABSENT)).toBe("unopened");
    // The pane was drawn, the session in it was not.
    expect(paneFault({ ...FINE, mounted: false })).toBe("unopened");
    expect(paneFault({ ...FINE, hasBox: false })).toBe("hidden");
    expect(paneFault({ inDocument: false, hasBox: false, mounted: true })).toBe("hidden");
  });
});

describe("createPaneWatch", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("tells once of a tab on show that has no pane, with what it saw", () => {
    const { onFault, watch } = setup({ a: FINE, b: ABSENT });
    watch.look();
    vi.advanceTimersByTime(PANE_NOTICE_MS + PANE_RECHECK_MS - 1);
    expect(onFault).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(onFault.mock.calls).toEqual([["b", "unopened", ABSENT]]);
    watch.look();
    vi.advanceTimersByTime(60_000);
    expect(onFault).toHaveBeenCalledTimes(1);
  });

  // A shell split beside an agent whose title text changes all the time.
  it("tells of a missing pane however often it is asked to look meanwhile", () => {
    const { onFault, watch } = setup({ agent: FINE, shell: ABSENT });
    for (let at = 0; at < PANE_NOTICE_MS + PANE_RECHECK_MS; at += 250) {
      watch.look();
      vi.advanceTimersByTime(250);
    }
    expect(onFault.mock.calls).toEqual([["shell", "unopened", ABSENT]]);
  });

  it("gives a tab that comes on show later its own time", () => {
    const { state, onFault, watch } = setup({ a: FINE });
    watch.look();
    vi.advanceTimersByTime(PANE_NOTICE_MS - 1);
    state.panes = { a: FINE, b: ABSENT };
    watch.look();
    vi.advanceTimersByTime(PANE_NOTICE_MS + PANE_RECHECK_MS - 1);
    expect(onFault).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(onFault).toHaveBeenCalledTimes(1);
  });

  it("says nothing while the panel is not laid out", () => {
    const onFault = vi.fn();
    const watch = createPaneWatch({ shown: () => ["a"], facts: () => null, onFault });
    watch.look();
    vi.advanceTimersByTime(60_000);
    expect(onFault).not.toHaveBeenCalled();
  });

  it("says nothing when the pane mounts between the two looks, as after a frozen page", () => {
    const { state, onFault, watch } = setup({ a: ABSENT });
    watch.look();
    vi.advanceTimersByTime(PANE_NOTICE_MS);
    state.panes = { a: FINE };
    vi.advanceTimersByTime(60_000);
    expect(onFault).not.toHaveBeenCalled();
  });

  it("says nothing of a tab that is no longer on show, or after stop", () => {
    const { state, onFault, watch } = setup({ a: ABSENT });
    watch.look();
    vi.advanceTimersByTime(PANE_NOTICE_MS);
    state.panes = {};
    vi.advanceTimersByTime(PANE_RECHECK_MS);
    state.panes = { a: ABSENT };
    watch.look();
    watch.stop();
    vi.advanceTimersByTime(60_000);
    expect(onFault).not.toHaveBeenCalled();
  });
});

describe("paneFaultText", () => {
  it("offers a retry once, and claims nothing is running only when it can", () => {
    expect(paneFaultText("unopened", "Shell 2", { retry: true, retried: false })).toContain("Nothing is running");
    // An attached or agent tab may stand for a process elsewhere.
    expect(paneFaultText("unopened", "Claude", { retry: false, retried: false })).not.toContain("Nothing is running");
    expect(paneFaultText("unopened", "Shell 3", { retry: false, retried: true })).toContain("Restart Waylode");
    expect(paneFaultText("hidden", "Shell 2", { retry: false, retried: false })).toContain("isn't showing it");
  });
});

describe("opening a shell again where it stands", () => {
  const strip = (count: number): TabState => {
    const tabs = Array.from({ length: count }, () => createTab("shell"));
    return { tabs, activeId: tabs[0]!.id };
  };

  it("keeps its place in the strip and in the split", () => {
    const state = strip(3);
    const [first, missing, last] = state.tabs;
    state.activeId = missing!.id;
    const group: SplitGroup = { id: "g", name: "pair", activePaneId: missing!.id, tree: splitPane(null, first!.id, missing!.id, "col", "after", 0.3)! as SplitGroup["tree"] };
    const next = reopenShellTab(state, [group], missing!.id)!;
    expect(next.id).not.toBe(missing!.id);
    expect(next.state.tabs.map((tab) => tab.id)).toEqual([first!.id, next.id, last!.id]);
    expect(next.state.activeId).toBe(next.id);
    expect(next.groups[0]).toMatchObject({ id: "g", name: "pair", activePaneId: next.id });
    expect(leafPaneIds(next.groups[0]!.tree)).toEqual([first!.id, next.id]);
    expect(next.groups[0]!.tree).toMatchObject({ kind: "branch", direction: "col", ratio: 0.3 });
  });

  it("keeps the checkout, the folder and what the person gave it, and not the old title", () => {
    const state = strip(2);
    Object.assign(state.tabs[1]!, { title: "vim", checkout: "/r/lane", startDir: "src", name: "logs", userNamed: true, pinned: true });
    const next = reopenShellTab(state, [], state.tabs[1]!.id)!;
    expect(next.state.tabs[1]).toEqual({ id: next.id, launcher: "shell", title: null, checkout: "/r/lane", startDir: "src", name: "logs", userNamed: true, pinned: true });
    // The tab the person was on stays the one they are on.
    expect(next.state.activeId).toBe(state.activeId);
  });

  it("works in a full strip, and not for a tab that is gone", () => {
    const state = strip(MAX_STRIP_TABS);
    expect(reopenShellTab(state, [], state.tabs[4]!.id)!.state.tabs).toHaveLength(MAX_STRIP_TABS);
    expect(reopenShellTab(state, [], "gone")).toBeNull();
  });
});

describe("TerminalPanel's use of the watch", () => {
  const panel = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalPanel.svelte"), "utf8");
  it("is armed by the tab's creation as well as by an effect, and is stopped", () => {
    const made = panel.slice(panel.indexOf("function newTab("));
    expect(made.slice(0, made.indexOf("return created.id;"))).toContain("paneWatch.look();");
    expect(panel).toContain("onDestroy(() => paneWatch.stop());");
  });

  it("looks when the tabs on show change, not when one of them gets a new title", () => {
    const effect = panel.slice(panel.indexOf("onDestroy(() => paneWatch.stop());"));
    const body = effect.slice(0, effect.indexOf("});") + 3);
    expect(body).toContain("void watchedPanesKey;");
    expect(body).not.toContain("tabState");
  });

  it("does not take the tab away when no session is free for another one", () => {
    const made = panel.slice(panel.indexOf("function reopenShell("));
    const body = made.slice(0, made.indexOf("\n  }\n"));
    const refused = body.slice(body.indexOf("if (sessionsFull) {"), body.indexOf("reopenShellTab("));
    expect(refused).toContain("sessionsFullTitle");
    expect(refused).toContain('label: "Try again"');
    expect(refused).toContain("return;");
    expect(refused).not.toContain("dropTab(");
    expect(body.indexOf("dropTab(id)")).toBeGreaterThan(body.indexOf("reopenShellTab("));
  });
});
