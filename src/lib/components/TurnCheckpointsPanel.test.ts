import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import { turnCheckpointSettingsStore } from "../stores/turnCheckpointSettingsStore";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");
const diffViewerSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("renders repository prompt when no repo is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("renders filter and refresh controls when a repository is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain('aria-label="Filter turn checkpoints"');
    expect(body).toContain('aria-label="Refresh turn checkpoints"');
  });

  it("wires enable CTA, Restore button, in-flight guard, and inline restore error without clearing diff", () => {
    expect(source).toContain("getTurnCheckpointSettings");
    expect(source).toContain("saveTurnCheckpointSettings");
    expect(source).toContain("executeTurnCheckpointRestore");
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("askConfirm");
    expect(source).toContain("repoStore.refresh");
    expect(source).toContain("toastStore.success");
    expect(source).toContain('data-testid="turn-checkpoints-enable"');
    expect(source).toContain('data-testid="turn-checkpoint-restore"');
    expect(source).toContain("disabled={restoring}");
    expect(source).toContain('data-testid="turn-checkpoint-restore-error"');
    expect(source).toContain("Restoring saves an undoable snapshot before updating files.");
    // Ensure handleRestore catches errors into restoreError without clearing selected or diffData.
    const handleRestore = source.slice(
      source.indexOf("async function handleRestore()"),
      source.indexOf("async function loadDiffForSelected("),
    );
    expect(handleRestore).toContain("if (!repoPath || !selected || restoring) return;");
    expect(handleRestore).toContain('restoreError = describeError(err, "restore")');
    expect(handleRestore).not.toContain("selected = null");
    expect(handleRestore).not.toContain("diffData = null");
  });

  it("renders compact status pill with per-repo scope label", () => {
    turnCheckpointSettingsStore.set({
      repoPath: "/tmp/repo",
      view: {
        default_enabled: false,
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
    expect(body).toContain("Checkpoints: On (This repository)");
    expect(body).toContain('data-testid="turn-checkpoints-status-pill"');
    expect(body).toContain('data-testid="turn-checkpoints-scope-btn"');
  });

  it("wires inline rewind preview, dirty-worktree checkbox gating, and narrow-rail wrapping", () => {
    expect(source).toContain("previewTurnCheckpointRestore");
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("Overwrite uncommitted changes");
    expect(source).toContain('testId="rewind-overwrite-checkbox"');
    expect(source).toContain('data-testid="rewind-apply-btn"');
    expect(source).toContain("disabled={!applyAllowed}");
    expect(source).toContain("flex-wrap items-center justify-end");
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

describe("TurnCheckpointsPanel pagination and preview contract", () => {
  it("loads older checkpoints with offset, deduplicates by id, and collapses long lists behind ListPreviewToggle", () => {
    expect(source).toContain("listTurnCheckpoints(repoPath, PAGE_SIZE, listData.next_offset)");
    expect(source).toContain("new Set(listData.entries.map((entry) => entry.id))");
    expect(source).toContain("Load older checkpoints");
    expect(source).toContain("<ListPreviewToggle");
    expect(source).toContain("previewSlice(filtered, expanded, LIST_PREVIEW_ROWS)");
    expect(source).not.toContain("Showing {listData.entries.length} of {listData.total} checkpoints.");
  });
});
