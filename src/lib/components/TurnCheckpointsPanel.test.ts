import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("wires restore triggers on list rows and detail header plus confirmation modal and receipt", () => {
    expect(source).toContain('data-testid="turn-row-restore-btn"');
    expect(source).toContain('data-testid="turn-detail-restore-btn"');
    expect(source).toContain('data-testid="turn-restore-modal"');
    expect(source).toContain('data-testid="turn-restore-dirty-warning"');
    expect(source).toContain('testId="turn-restore-force-checkbox"');
    expect(source).toContain('data-testid="turn-restore-confirm-btn"');
    expect(source).toContain('data-testid="turn-restore-receipt"');
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("isDirtyWorktreeError");
    expect(source).toContain("Force overwrite dirty worktree");
    expect(source).toContain("Force restore checkpoint");
    expect(source).toContain("op_snapshot_ref");
  });

  it("renders empty-repo prompt when repoPath is null", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });
});
