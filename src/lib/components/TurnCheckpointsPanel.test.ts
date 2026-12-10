import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import { resetTurnCheckpointSettingsStoreForTests } from "../diff/turnCheckpoints";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { fallbackHostPlatform } from "../platform";

const panelSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TurnCheckpointsPanel.svelte"),
  "utf8",
);

const diffViewerSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "DiffViewer.svelte"),
  "utf8",
);

function platformFor(os: "macos" | "linux" | "windows") {
  return { ...fallbackHostPlatform(), os };
}

describe("TurnCheckpointsPanel", () => {
  afterEach(() => {
    resetTurnCheckpointSettingsStoreForTests();
    resetHostPlatformForTests();
  });

  it("prompts to open a repository when repoPath is null", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
    expect(body).not.toContain("refs/gitpulse/turns/");
  });

  it("hides raw refs/gitpulse/turns/ and offers inline enablement on macOS when off", () => {
    resetHostPlatformForTests(platformFor("macos"));
    resetTurnCheckpointSettingsStoreForTests({ enabled: false, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Turn checkpoints are off.");
    expect(body).toContain("Enable turn checkpoints");
    expect(body).toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(body).not.toContain("refs/gitpulse/turns/");
  });

  it("shows plain-language waiting copy on macOS when capture is enabled", () => {
    resetHostPlatformForTests(platformFor("macos"));
    resetTurnCheckpointSettingsStoreForTests({ enabled: true, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("No turn checkpoints recorded yet.");
    expect(body).toContain("Snapshots will appear here automatically after an agent completes a turn.");
    expect(body).not.toContain("Enable turn checkpoints");
    expect(body).not.toContain("refs/gitpulse/turns/");
  });

  it("explains macOS availability without an enable button on non-macOS hosts", () => {
    resetHostPlatformForTests(platformFor("linux"));
    resetTurnCheckpointSettingsStoreForTests({ enabled: false, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("No turn checkpoints recorded yet.");
    expect(body).toContain("Automatic agent turn snapshots are available on macOS.");
    expect(body).not.toContain("Enable turn checkpoints");
    expect(body).not.toContain("refs/gitpulse/turns/");
  });

  it("wires guarded restore, dirty-tree escalation, error handling, undo toast, and DiffViewer refresh", () => {
    // No raw Git plumbing ref path in the panel template.
    expect(panelSource).not.toContain("refs/gitpulse/turns/");
    // Guarded restore uses restoreTurnCheckpoint with force: false first, then dirty-tree escalation with force: true.
    expect(panelSource).toContain("restoreTurnCheckpoint(repoPath, selected.ref_name, { force })");
    expect(panelSource).toContain("isDirtyWorktreeRestoreError(err)");
    expect(panelSource).toContain('data-testid="turn-checkpoint-restore-btn"');
    expect(panelSource).toContain('data-testid="turn-checkpoint-restore-confirm"');
    expect(panelSource).toContain('data-testid="turn-checkpoint-restore-dirty"');
    expect(panelSource).toContain('data-testid="turn-checkpoint-restore-error"');
    expect(panelSource).toContain("runRestore(false)");
    expect(panelSource).toContain("runRestore(true)");
    // Notifies user with recorded op_snapshot_ref and invokes onRestored callback.
    expect(panelSource).toContain("result.op_snapshot_ref");
    expect(panelSource).toContain("await onRestored?.(result)");
    // DiffViewer wires onRestored to refresh repoStore and reload working-tree diff.
    expect(diffViewerSource).toContain("onRestored: handleTurnCheckpointRestored");
    expect(diffViewerSource).toContain("await repoStore.refresh(path)");
    expect(diffViewerSource).toContain("await repoStore.previewUncommitted(path)");
  });
});
