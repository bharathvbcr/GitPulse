import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly without Svelte compiler warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders the opt-in capture switch bar and empty-repo state", () => {
    const { body } = render(TurnCheckpointsPanel, {
      props: { repoPath: null },
    });
    expect(body).toContain("Turn checkpoints");
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-label="Enable automatic turn checkpoints"');
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("uses Toggle and Checkbox components and exposes Rewind and Fork actions", () => {
    expect(source).toContain('import Toggle from "./Toggle.svelte"');
    expect(source).toContain('import Checkbox from "./Checkbox.svelte"');
    expect(source).toContain("refs/gitpulse/ops/*");
    expect(source).toContain("Overwrite uncommitted changes");
    expect(source).toContain("Fork instead");
    expect(source).toContain("New branch");
    expect(source).toContain("New worktree");
  });
});
