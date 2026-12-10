import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
import { SETTINGS_CATALOG, matchSettings } from "../ui/settingsCatalog";

const here = dirname(fileURLToPath(import.meta.url));
const panelSource = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");
const settingSource = readFileSync(join(here, "TurnCheckpointsSetting.svelte"), "utf8");
const modalSource = readFileSync(join(here, "SettingsModal.svelte"), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("renders empty prompt when no repository is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("renders filter bar when a repository is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Filter turn checkpoints");
  });

  it("wires guarded restore with force=false first, explicit force=true retry on dirty worktree, and undo notice", () => {
    expect(panelSource).toContain("restoreTurnCheckpoint");
    expect(panelSource).toContain("isDirtyWorktreeRestoreError");
    expect(panelSource).toContain("repoStore");

    // Header restore button opens inline confirmation bar
    expect(panelSource).toContain('data-testid="turn-restore-btn"');
    expect(panelSource).toContain("onclick={openRestoreConfirm}");
    expect(panelSource).toContain("Restore working tree to this checkpoint?");
    expect(panelSource).toContain("Waylode saves an automatic undo snapshot before changing files.");

    // Initial confirmation invokes restore with force=false
    expect(panelSource).toContain('data-testid="turn-restore-confirm-btn"');
    expect(panelSource).toContain("onclick={() => void runRestore(false)}");

    // Dirty worktree refusal offers an explicit Force restore retry with force=true
    expect(panelSource).toContain('data-testid="turn-restore-dirty"');
    expect(panelSource).toContain('data-testid="turn-restore-force-btn"');
    expect(panelSource).toContain("onclick={() => void runRestore(true)}");

    // Non-dirty errors (e.g. parked rebase/merge) render cleanly without clearing diffData
    expect(panelSource).toContain('data-testid="turn-restore-error"');
    const runRestoreStart = panelSource.indexOf("async function runRestore(");
    const runRestoreEnd = panelSource.indexOf("function selectTurn(", runRestoreStart);
    const runRestoreBody = panelSource.slice(runRestoreStart, runRestoreEnd);
    expect(runRestoreBody).not.toContain("diffData = null");
    expect(runRestoreBody).not.toContain("selected = null");

    // Success shows op_snapshot_ref undo notice, refreshes checkpoints and repoStore
    expect(panelSource).toContain('data-testid="turn-restore-success"');
    expect(panelSource).toContain("restoreResult.op_snapshot_ref");
    expect(runRestoreBody).toContain("void refresh();");
    expect(runRestoreBody).toContain("void repoStore.refresh(targetRepo);");
  });
});

describe("TurnCheckpointsSetting & Settings catalog parity", () => {
  it("renders the opt-in turn checkpoints toggle off by default", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Record agent turn checkpoints");
    expect(body).toContain('data-testid="turn-checkpoints-note"');
    expect(body).toContain('aria-checked="false"');
  });

  it("loads and persists turn checkpoint settings via Tauri IPC helpers", () => {
    expect(settingSource).toContain("getTurnCheckpointSettings");
    expect(settingSource).toContain("saveTurnCheckpointSettings");
    expect(settingSource).toContain("SettingToggle");
  });

  it("registers turn-checkpoints in SETTINGS_CATALOG and mounts it in SettingsModal agents section", () => {
    const entry = SETTINGS_CATALOG.find((item) => item.id === "turn-checkpoints");
    expect(entry).toBeDefined();
    expect(entry?.section).toBe("agents");
    expect(matchSettings("turn checkpoint").settings).toContain("turn-checkpoints");
    expect(matchSettings("rewind").settings).toContain("turn-checkpoints");
    expect(modalSource).toContain(
      'data-setting="turn-checkpoints" hidden={!shown("turn-checkpoints")}',
    );
    expect(modalSource).toContain("<TurnCheckpointsSetting");
  });
});
