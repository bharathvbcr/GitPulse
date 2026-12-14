import { describe, expect, it } from "vitest";
import {
  createBroadcastState,
  disableBroadcast,
  dispatchBroadcastInput,
  enableBroadcast,
  planBroadcastTargets,
  toggleBroadcast,
  toggleBroadcastPaneSelection,
  type BroadcastPaneDescriptor,
} from "./broadcastInput";

describe("broadcastInput", () => {
  const panes: BroadcastPaneDescriptor[] = [
    { id: "p-work", kind: "terminal", state: "working" },
    { id: "p-idle", kind: "terminal", state: "idle" },
    { id: "p-blocked", kind: "terminal", state: "blocked" },
    { id: "p-ended", kind: "terminal", state: "ended" },
    { id: "p-ro", kind: "terminal", state: "idle", readOnly: true },
    { id: "p-file", kind: "file", state: "idle" },
    { id: "p-browser", kind: "browser", state: "idle" },
  ];

  it("is disabled by default and toggles cleanly", () => {
    const initial = createBroadcastState();
    expect(initial.enabled).toBe(false);
    const on = toggleBroadcast(initial);
    expect(on.enabled).toBe(true);
    const off = disableBroadcast(on);
    expect(off.enabled).toBe(false);
  });

  it("unconditionally excludes blocked, ended, readOnly, and non-terminal panes", () => {
    const state = enableBroadcast(
      createBroadcastState({
        scope: "selected",
        selectedPaneIds: ["p-work", "p-blocked", "p-ended", "p-ro", "p-file"],
      }),
    );
    const plan = planBroadcastTargets(state, panes);
    expect(plan.targets).toEqual(["p-work"]);
    expect(plan.blockedCount).toBe(1);
    expect(plan.excluded).toEqual([
      { paneId: "p-idle", reason: "not_selected" },
      { paneId: "p-blocked", reason: "blocked_permission" },
      { paneId: "p-ended", reason: "ended" },
      { paneId: "p-ro", reason: "read_only" },
      { paneId: "p-file", reason: "non_terminal" },
      { paneId: "p-browser", reason: "non_terminal" },
    ]);
  });

  it("suppresses dispatch when disabled or empty, and delivers only to safe targets when enabled", () => {
    const sent: Array<[string, string]> = [];
    const disabled = dispatchBroadcastInput(
      createBroadcastState(),
      panes,
      "ls\n",
      (id, payload) => sent.push([id, payload]),
    );
    expect(disabled.suppressed).toBe(true);
    expect(sent).toEqual([]);

    const enabled = enableBroadcast(createBroadcastState());
    const result = dispatchBroadcastInput(enabled, panes, "ls\n", (id, payload) =>
      sent.push([id, payload]),
    );
    expect(result.suppressed).toBe(false);
    expect(result.sentTo).toEqual(["p-work", "p-idle"]);
    expect(result.blockedCount).toBe(1);
    expect(sent).toEqual([
      ["p-work", "ls\n"],
      ["p-idle", "ls\n"],
    ]);
  });

  it("toggles per-pane selection in selected scope", () => {
    let state = createBroadcastState();
    state = toggleBroadcastPaneSelection(state, "p-work");
    expect(state.scope).toBe("selected");
    expect(state.selectedPaneIds).toEqual(["p-work"]);
    state = toggleBroadcastPaneSelection(state, "p-work");
    expect(state.selectedPaneIds).toEqual([]);
  });
});
