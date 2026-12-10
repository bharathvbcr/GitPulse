import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const panelSource = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");
const diffViewerSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");

describe("TurnCheckpointsPanel handoff, per-file diff, and restore contracts", () => {
  it("mounts TurnCheckpointsPanel from DiffViewer with onCompare and onRestored callbacks", () => {
    const turnsIdx = diffViewerSource.indexOf("{#snippet turns()}");
    expect(turnsIdx).toBeGreaterThan(-1);
    const turnsSnippet = diffViewerSource.slice(turnsIdx, diffViewerSource.indexOf("{/snippet}", turnsIdx));
    expect(turnsSnippet).toContain("onCompare: compareCommits");
    expect(turnsSnippet).toContain("onRestored: refreshAfterTurnRestore");
    expect(diffViewerSource).toContain("repoStore.selectCompareDiff(base, target)");
    const refreshIdx = diffViewerSource.indexOf("async function refreshAfterTurnRestore()");
    expect(refreshIdx).toBeGreaterThan(-1);
    const refreshFn = diffViewerSource.slice(refreshIdx, refreshIdx + 550);
    expect(refreshFn).toContain('await repoStore.refresh(targetPath, "all")');
    expect(refreshFn).toContain(
      "repoStore.selectFileDiff($repoStore.selectedFilePath, $repoStore.selectedIsStaged)",
    );
  });

  it("uses per-file turn APIs instead of dumping the combined 256 KB patch", () => {
    expect(panelSource).toContain("listTurnCheckpointFiles(");
    expect(panelSource).toContain("diffTurnCheckpointFile(");
    expect(panelSource).not.toMatch(/\bdiffTurnCheckpoint\(/);
    // Paired rename rendering in the file list
    expect(panelSource).toContain("file.old_path");
  });

  it("provides Open in DiffViewer handoff with a redaction-bypass warning", () => {
    expect(panelSource).toContain("onCompare?: (base: string, target: string) => void");
    expect(panelSource).toContain("onCompare(fileListData.base_commit, fileListData.commit)");
    expect(panelSource).toContain("Open in DiffViewer");
    expect(panelSource).toMatch(/without sidebar secret redaction|bypasses sidebar secret redaction/i);
  });

  it("guards restore with force: false first, prompts before force: true on dirty worktree, and shows op_snapshot_ref", () => {
    expect(panelSource).toContain("Restore checkpoint");
    expect(panelSource).toContain("confirmRestore(false)");
    expect(panelSource).toContain("confirmRestore(true)");
    expect(panelSource).toContain('restoreState.phase === "confirm"');
    expect(panelSource).toContain('restoreState.phase === "confirm-dirty"');
    expect(panelSource).toContain("restoreState.result.op_snapshot_ref");
    expect(panelSource).toContain("await onRestored?.(next.result)");
  });
});
