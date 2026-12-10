import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { resetTurnCheckpointSettingsStoreForTests } from "../diff/turnCheckpoints";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TurnCheckpointsPanel.svelte"),
  "utf8",
);

const MAC = {
  os: "macos",
  dock_hiding: true,
  browser_sessions: true,
  native_material: true,
  liquid_glass: true,
  high_refresh: true,
} as const;

const LINUX = {
  os: "linux",
  dock_hiding: false,
  browser_sessions: false,
  native_material: false,
  liquid_glass: false,
  high_refresh: false,
} as const;

describe("TurnCheckpointsPanel", () => {
  afterEach(() => {
    resetHostPlatformForTests();
    resetTurnCheckpointSettingsStoreForTests();
  });

  it("renders plain-language empty state with Enable button and no raw refs/gitpulse/turns/ path when off on macOS", () => {
    resetHostPlatformForTests({ ...MAC });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: false });
    const html = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } }).body;
    expect(html).toContain('data-testid="turn-checkpoints-empty"');
    expect(html).toContain("Turn checkpoints are off.");
    expect(html).toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(html).toContain("Enable turn checkpoints");
    expect(html).not.toContain("refs/gitpulse/turns/");
  });

  it("renders macOS-only note and hides enable button on non-macOS hosts", () => {
    resetHostPlatformForTests({ ...LINUX });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: false });
    const html = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } }).body;
    expect(html).toContain("available on macOS only");
    expect(html).not.toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(html).not.toContain("refs/gitpulse/turns/");
  });

  it("renders a two-pane master-detail layout in split mode", () => {
    resetHostPlatformForTests({ ...MAC });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: true });
    const html = render(TurnCheckpointsPanel, {
      props: { repoPath: "/tmp/repo", layout: "split" },
    }).body;
    expect(html).toContain('data-layout="split"');
    expect(html).toContain('data-testid="checkpoints-master"');
    expect(html).toContain('data-testid="checkpoints-detail"');
    expect(html).toContain("Select a checkpoint to inspect its diff and restore.");
  });

  it("wires guarded restore with dirty-tree overwrite confirmation, undo snapshot notice, and repo refresh", () => {
    // Clean restore calls restoreTurnCheckpoint with force: false first.
    expect(source).toContain('data-testid="checkpoint-restore-btn"');
    expect(source).toContain('data-testid="checkpoint-restore-confirm"');
    expect(source).toContain("executeRestore(false)");
    expect(source).toContain("restoreTurnCheckpoint(targetRepo, targetRef, { force })");

    // Dirty-worktree refusal transitions to explicit overwrite checkbox + force: true retry.
    expect(source).toContain("if (!force && isDirtyWorktreeError(err))");
    expect(source).toContain('data-testid="checkpoint-restore-dirty-warning"');
    expect(source).toContain('testId="checkpoint-restore-force-checkbox"');
    expect(source).toContain('data-testid="checkpoint-restore-force-submit"');
    expect(source).toContain("disabled={restoring || !forceOverwriteChecked}");
    expect(source).toContain("executeRestore(true)");

    // Successful restore surfaces op_snapshot_ref confirmation notice and refreshes repo status.
    expect(source).toContain('data-testid="checkpoint-restore-notice"');
    expect(source).toContain("{lastRestore.op_snapshot_ref}");
    expect(source).toContain("repoStore.refresh(targetRepo)");
    expect(source).toContain("toastStore.success(");
  });
});
