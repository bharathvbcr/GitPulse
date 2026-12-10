import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");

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
});
