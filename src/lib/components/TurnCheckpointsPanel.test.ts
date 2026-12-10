import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import TurnCheckpointSettings from "./TurnCheckpointSettings.svelte";
import { turnCheckpointSettingsStore } from "../stores/turnCheckpointSettingsStore";

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

const here = dirname(fileURLToPath(import.meta.url));
const panelSource = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");
const diffViewerSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("renders empty repo prompt when no repository is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("renders compact status pill with per-repo scope label", () => {
    turnCheckpointSettingsStore.set({
      repoPath: "/tmp/repo",
      view: {
        global_enabled: false,
        repo_common_dir: "/tmp/repo/.git",
        repo_override: true,
        effective_enabled: true,
        repos: { "/tmp/repo/.git": true },
      },
      loading: false,
      saving: false,
      error: null,
    });
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Checkpoints: On (This repo)");
    expect(body).toContain('data-testid="turn-checkpoints-status-pill"');
    expect(body).toContain('data-testid="turn-checkpoints-scope-btn"');
  });

  it("wires inline rewind preview, dirty-worktree checkbox gating, and narrow-rail wrapping", () => {
    expect(panelSource).toContain("previewTurnCheckpointRestore");
    expect(panelSource).toContain("restoreTurnCheckpoint");
    expect(panelSource).toContain("Overwrite uncommitted changes");
    expect(panelSource).toContain('data-testid="rewind-overwrite-checkbox"');
    expect(panelSource).toContain('data-testid="rewind-apply-btn"');
    expect(panelSource).toContain("disabled={!applyAllowed}");
    expect(panelSource).toContain("flex-wrap items-center justify-end");
  });
});

describe("TurnCheckpointSettings", () => {
  it("renders global default switch and current-repo override controls", () => {
    turnCheckpointSettingsStore.set({
      repoPath: "/tmp/my-app",
      view: {
        global_enabled: false,
        repo_common_dir: "/tmp/my-app/.git",
        repo_override: true,
        effective_enabled: true,
        repos: { "/tmp/my-app/.git": true },
      },
      loading: false,
      saving: false,
      error: null,
    });
    const { body } = render(TurnCheckpointSettings, {
      props: { active: true, repoPath: "/tmp/my-app" },
    });
    expect(body).toContain("Turn checkpoints");
    expect(body).toContain("Capture turn checkpoints by default");
    expect(body).toContain("Current repository (my-app)");
    expect(body).toContain("Overridden on for this repository");
  });
});

describe("DiffViewer rewind undo banner wiring", () => {
  it("exposes inline Undo rewind banner backed by undoTurnCheckpointRestore and repoStore.refresh", () => {
    expect(diffViewerSource).toContain("undoTurnCheckpointRestore");
    expect(diffViewerSource).toContain('data-testid="turn-rewind-undo-banner"');
    expect(diffViewerSource).toContain('data-testid="turn-rewind-undo-btn"');
    expect(diffViewerSource).toContain("onRestored: handleTurnCheckpointRestored");
    expect(diffViewerSource).toContain("repoStore.refresh(repo)");
  });
});
