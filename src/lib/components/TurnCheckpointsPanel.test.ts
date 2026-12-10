import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const panelSource = readFileSync(
  new URL("./TurnCheckpointsPanel.svelte", import.meta.url),
  "utf8",
);

describe("TurnCheckpointsPanel per-file accordion and restore", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(panelSource, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("loads changed file list on turn selection and lazily diffs individual files on expand", () => {
    expect(panelSource).toContain("listTurnCheckpointFiles(repoPath, selected.id, against)");
    expect(panelSource).toContain("diffTurnCheckpoint(repoPath, selected.id, against, filePath)");
    expect(panelSource).toContain('data-testid="turn-file-accordion"');
    expect(panelSource).toContain('data-testid="turn-file-toggle"');
    expect(panelSource).toContain('data-testid="turn-file-status"');
    expect(panelSource).toContain("file.old_path");
    expect(panelSource).toContain("UnifiedPatchView");
  });

  it("requires confirmation, always calls restore with force: false first, and prompts before force: true on dirty worktree", () => {
    expect(panelSource).toContain('data-testid="turn-restore-btn"');
    expect(panelSource).toContain('data-testid="turn-restore-confirm"');
    expect(panelSource).toContain("executeRestore(false)");
    expect(panelSource).toContain("isDirtyWorktreeRestoreError(err)");
    expect(panelSource).toContain('data-testid="turn-restore-dirty"');
    expect(panelSource).toContain('data-testid="turn-force-restore-btn"');
    expect(panelSource).toContain("executeRestore(true)");
    expect(panelSource).toContain("restoreState.result.op_snapshot_ref");
  });
});
