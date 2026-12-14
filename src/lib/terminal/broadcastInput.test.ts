import { describe, expect, it, vi } from "vitest";
import {
  createBroadcastState,
  disableBroadcast,
  dispatchBroadcastInput,
  enableBroadcast,
  planBroadcastTargets,
  summarizeBroadcastExclusions,
  toggleBroadcast,
  toggleBroadcastPaneSelection,
  type BroadcastPaneDescriptor,
} from "./broadcastInput";

const SAMPLE_PANES: readonly BroadcastPaneDescriptor[] = [
  { id: "term-1", kind: "terminal", state: "working", label: "Agent A" },
  { id: "term-2", kind: "terminal", state: "idle", label: "Shell B" },
  { id: "term-blocked", kind: "terminal", state: "blocked", label: "Permission Prompt" },
  { id: "term-ended", kind: "terminal", state: "ended", label: "Finished" },
  { id: "term-ro", kind: "terminal", state: "working", readOnly: true, label: "Observer" },
  { id: "browser-1", kind: "browser", state: "idle", label: "Preview" },
  { id: "file-1", kind: "file", state: "idle", label: "README.md" },
];

describe("broadcastInput safety controller", () => {
  it("defaults to opt-in disabled and suppresses all sends while disabled", () => {
    const state = createBroadcastState();
    expect(state.enabled).toBe(false);

    const send = vi.fn();
    const res = dispatchBroadcastInput(state, SAMPLE_PANES, "y\n", send);
    expect(res.suppressed).toBe(true);
    expect(res.sentTo).toEqual([]);
    expect(res.blockedCount).toBe(1);
    expect(send).not.toHaveBeenCalled();
  });

  it("always excludes blocked, non-terminal, ended, and read-only panes", () => {
    const state = enableBroadcast(createBroadcastState());
    const plan = planBroadcastTargets(state, SAMPLE_PANES);

    expect(plan.targets).toEqual(["term-1", "term-2"]);
    expect(plan.blockedCount).toBe(1);
    expect(plan.excluded).toEqual([
      { paneId: "term-blocked", reason: "blocked_permission" },
      { paneId: "term-ended", reason: "ended" },
      { paneId: "term-ro", reason: "read_only" },
      { paneId: "browser-1", reason: "non_terminal" },
      { paneId: "file-1", reason: "non_terminal" },
    ]);
    expect(summarizeBroadcastExclusions(plan.excluded)).toEqual([
      "1 blocked awaiting approval",
      "1 ended",
      "1 read-only",
      "2 non-terminal",
    ]);
  });

  it("never sends broadcast input to a blocked pane even when explicitly selected", () => {
    let state = createBroadcastState();
    state = toggleBroadcastPaneSelection(state, "term-1");
    state = toggleBroadcastPaneSelection(state, "term-blocked");
    state = enableBroadcast(state);

    const send = vi.fn();
    const res = dispatchBroadcastInput(state, SAMPLE_PANES, "yes\n", send);

    expect(res.suppressed).toBe(false);
    expect(res.sentTo).toEqual(["term-1"]);
    expect(res.blockedCount).toBe(1);
    expect(send).toHaveBeenCalledTimes(1);
    expect(send).toHaveBeenCalledWith("term-1", "yes\n");
    expect(res.excluded).toContainEqual({
      paneId: "term-blocked",
      reason: "blocked_permission",
    });
  });

  it("isolates per-pane send failures and supports clean toggle/disable", () => {
    const state = toggleBroadcast(createBroadcastState());
    expect(state.enabled).toBe(true);

    const send = vi.fn((paneId: string) => {
      if (paneId === "term-1") throw new Error("pty closed");
    });
    const res = dispatchBroadcastInput(state, SAMPLE_PANES, "ls\n", send);
    expect(res.sentTo).toEqual(["term-2"]);
    expect(res.failures).toEqual([{ paneId: "term-1", error: "pty closed" }]);

    expect(disableBroadcast(state).enabled).toBe(false);
  });

  it("skips source pane cleanly when used as fan-out from handlePanePtyInput", () => {
    const state = enableBroadcast(createBroadcastState());
    const delivered: Array<[string, string]> = [];
    const sourceTabId = "term-1";

    const res = dispatchBroadcastInput(state, SAMPLE_PANES, "echo ok\n", (paneId, payload) => {
      if (paneId === sourceTabId) return;
      delivered.push([paneId, payload]);
    });

    expect(res.suppressed).toBe(false);
    expect(res.blockedCount).toBe(1);
    expect(delivered).toEqual([["term-2", "echo ok\n"]]);
    expect(delivered.map(([id]) => id)).not.toContain("term-blocked");
    expect(delivered.map(([id]) => id)).not.toContain("term-ended");
    expect(delivered.map(([id]) => id)).not.toContain("term-ro");
    expect(delivered.map(([id]) => id)).not.toContain("browser-1");
    expect(delivered.map(([id]) => id)).not.toContain("file-1");
  });
});
