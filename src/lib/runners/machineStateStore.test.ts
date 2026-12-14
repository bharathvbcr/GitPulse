import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  applyMachineStatusSnapshot,
  machineStateLabel,
  machineStates,
  machineStateTone,
  parseMachineStatusSnapshot,
  replaceMachineStatusSnapshots,
  resetMachineStatesForTest,
} from "./machineStateStore";

describe("machineStateStore", () => {
  beforeEach(() => {
    resetMachineStatesForTest();
  });

  it("parses valid snapshots and fails closed on unknown posture", () => {
    const parsed = parseMachineStatusSnapshot({
      machine_id: "r1",
      state: "needs_login",
      posture: "unknown",
      posture_badge: "Remote · Ungated",
      consecutive_network_failures: 0,
      consecutive_auth_failures: 1,
      next_retry_after_ms: 120000,
      last_disconnect_cause: "auth_denied",
      total_rx_bytes: 512,
    });
    expect(parsed).toEqual({
      machine_id: "r1",
      state: "needs_login",
      posture: "ungated",
      posture_badge: "Remote · Ungated",
      consecutive_network_failures: 0,
      consecutive_auth_failures: 1,
      next_retry_after_ms: 120000,
      last_disconnect_cause: "auth_denied",
      total_rx_bytes: 512,
    });
    expect(parseMachineStatusSnapshot({ machine_id: "", state: "connected" })).toBeNull();
    expect(parseMachineStatusSnapshot({ machine_id: "r1", state: "bogus" })).toBeNull();
  });

  it("updates and replaces machine status snapshots reactively", () => {
    const snap = parseMachineStatusSnapshot({
      machine_id: "r1",
      state: "connected",
      posture: "gated",
      posture_badge: "Remote · Gated",
    })!;
    applyMachineStatusSnapshot(snap);
    expect(get(machineStates).r1?.state).toBe("connected");
    expect(machineStateLabel("needs_login")).toBe("Needs login");
    expect(machineStateTone("needs_login")).toBe("warn");

    replaceMachineStatusSnapshots([]);
    expect(get(machineStates)).toEqual({});
  });
});
