import { describe, expect, it } from "vitest";
import { DEFAULT_ISOLATION_POLICY } from "../stores/isolationStore";
import {
  getSurfaceEnforcementRows,
  isBypassBlockedByPosture,
  isLocalMaviBlockedByPosture,
  isSshBlockedByFloor,
} from "./surfaceEnforcement";
import type { EnterprisePostureFloor, IsolationPolicy } from "./types";

function policyWith(posture: IsolationPolicy["posture"]): IsolationPolicy {
  return { ...DEFAULT_ISOLATION_POLICY, posture };
}

function floorWith(min_posture: EnterprisePostureFloor["min_posture"]): EnterprisePostureFloor {
  return {
    min_posture,
    mandatory_deny_read: [],
    allowed_domains_cap: [],
    allow_break_glass_devcontainer: false,
  };
}

describe("surfaceEnforcement", () => {
  it("keeps Native posture without floor open across all surfaces", () => {
    expect(isSshBlockedByFloor(null)).toBe(false);
    expect(isSshBlockedByFloor(floorWith("native"))).toBe(false);
    expect(isLocalMaviBlockedByPosture("native")).toBe(false);
    expect(isBypassBlockedByPosture("native")).toBe(false);

    const rows = getSurfaceEnforcementRows(policyWith("native"), null);
    expect(rows.map((r) => [r.id, r.status])).toEqual([
      ["terminals", "native"],
      ["mavi_claude", "native"],
      ["mavi_codex", "native"],
      ["mavi_acp", "native"],
      ["mavi_ssh", "limited"],
    ]);
  });

  it("sandboxes local Claude and Codex and blocks ACP/SSH under a Contained floor", () => {
    const floor = floorWith("contained");
    expect(isSshBlockedByFloor(floor)).toBe(true);
    expect(isLocalMaviBlockedByPosture("contained")).toBe(false);
    expect(isBypassBlockedByPosture("contained")).toBe(true);

    const rows = getSurfaceEnforcementRows(policyWith("contained"), floor);
    expect(rows.map((r) => [r.id, r.status])).toEqual([
      ["terminals", "sandboxed"],
      ["mavi_claude", "sandboxed"],
      ["mavi_codex", "sandboxed"],
      ["mavi_acp", "blocked"],
      ["mavi_ssh", "blocked"],
    ]);
  });

  it("blocks all local Mavi surfaces and remote SSH under a Container floor", () => {
    const floor = floorWith("container");
    expect(isSshBlockedByFloor(floor)).toBe(true);
    expect(isLocalMaviBlockedByPosture("container")).toBe(true);
    expect(isBypassBlockedByPosture("container")).toBe(true);

    const rows = getSurfaceEnforcementRows(policyWith("container"), floor);
    expect(rows.map((r) => [r.id, r.status])).toEqual([
      ["terminals", "sandboxed"],
      ["mavi_claude", "blocked"],
      ["mavi_codex", "blocked"],
      ["mavi_acp", "blocked"],
      ["mavi_ssh", "blocked"],
    ]);
  });
});
