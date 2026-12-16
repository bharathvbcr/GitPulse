import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "TurnCheckpointsPanel.svelte"), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("renders empty-repository guidance when no repo is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("renders filter and refresh controls when a repository is open", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Filter turn checkpoints");
    expect(body).toContain("Refresh turn checkpoints");
  });

  it("wires restoreTurnCheckpoint with explicit confirmation, omission warning, force option, and refresh", () => {
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("formatRestoreNotice");
    expect(source).toContain("isDirtyWorktreeRestoreError");
    expect(source).toContain("confirmingRestore");
    expect(source).toContain("forceOverwrite");
    expect(source).toContain("Omitted files will not be restored");
    expect(source).toContain("Overwrite uncommitted local changes");
    expect(source).toContain("Overwrite uncommitted changes and retry");
    expect(source).toContain("await refresh()");
    // Errors must go through describeError rather than raw String(err).
    expect(source).toContain('describeError(err, "history")');
    expect(source).not.toMatch(/String\(\s*(err|reason|error|e)\s*\)/);
  });
});
