import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const panelPath = path.resolve(import.meta.dirname, "TurnCheckpointsPanel.svelte");
const settingPath = path.resolve(import.meta.dirname, "TurnCheckpointSetting.svelte");
const diffViewerPath = path.resolve(import.meta.dirname, "DiffViewer.svelte");

describe("TurnCheckpointsPanel restore & confirmation contract", () => {
  const source = readFileSync(panelPath, "utf8");

  it("compiles cleanly with Svelte 5", () => {
    const out = compile(source, { filename: "TurnCheckpointsPanel.svelte" });
    expect(out.js.code.length).toBeGreaterThan(0);
  });

  it("wires restoreTurnCheckpoint with force: false first and explicit dirty-worktree overwrite confirmation", () => {
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("isDirtyWorktreeRestoreError");
    expect(source).toContain("requestRestore(false)");
    expect(source).toContain("requestRestore(true)");
    expect(source).toContain("Uncommitted changes in worktree");
    expect(source).toContain("Overwrite and restore");
    expect(source).toContain("restoreResult.op_snapshot_ref");
    expect(source).toContain("onRestored?.(result)");
  });
});

describe("TurnCheckpointSetting & DiffViewer gating contract", () => {
  const settingSource = readFileSync(settingPath, "utf8");
  const diffViewerSource = readFileSync(diffViewerPath, "utf8");

  it("TurnCheckpointSetting compiles cleanly and uses SettingToggle", () => {
    const out = compile(settingSource, { filename: "TurnCheckpointSetting.svelte" });
    expect(out.js.code.length).toBeGreaterThan(0);
    expect(settingSource).toContain("SettingToggle");
    expect(settingSource).toContain("updateTurnCheckpointSettings");
    expect(settingSource).toContain("refs/gitpulse/turns/");
  });

  it("DiffViewer hides Turns tab when turn_checkpoints is disabled with zero saved checkpoints", () => {
    expect(diffViewerSource).toContain("showTurnsTab");
    expect(diffViewerSource).toContain("turnCheckpointSettings");
    expect(diffViewerSource).toContain("hasSavedTurnCheckpoints");
    expect(diffViewerSource).toContain("turns={showTurnsTab ? turnsPanel : undefined}");
    expect(diffViewerSource).toContain("repoStore.refresh");
  });
});
