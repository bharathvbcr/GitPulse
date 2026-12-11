import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly without Svelte warnings and wires settings + restore controls", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("getTurnCheckpointSettings");
    expect(source).toContain("saveTurnCheckpointSettings");
    expect(source).toContain("restoreTurnCheckpoint");
    expect(source).toContain("isDirtyWorktreeRestoreError");
    expect(source).toContain("Force overwrite dirty worktree");
    expect(source).toContain("op_snapshot_ref");
  });

  it("renders empty-repo guidance when repoPath is null", () => {
    const { body } = render(TurnCheckpointsPanel, {
      props: { repoPath: null },
    });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });
});
