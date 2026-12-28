// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NOTICE_MS, PANE_RECHECK_MS, createPaneWatch, paneFault, paneFaultText, type PaneFacts } from "./paneWatch";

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

describe("TerminalPanel's use of the watch", () => {
  const panel = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalPanel.svelte"), "utf8");
  it("is armed by the tab's creation as well as by an effect, and is stopped", () => {
    const made = panel.slice(panel.indexOf("function newTab("));
    expect(made.slice(0, made.indexOf("return created.id;"))).toContain("paneWatch.look();");
    expect(panel).toContain("onDestroy(() => paneWatch.stop());");
  });
});
