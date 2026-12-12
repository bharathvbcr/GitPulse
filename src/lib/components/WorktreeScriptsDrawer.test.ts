import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorktreeScriptsDrawer from "./WorktreeScriptsDrawer.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorktreeScriptsDrawer.svelte"),
  "utf8",
);

describe("WorktreeScriptsDrawer", () => {
  it("renders the Repository Scripts drawer with all four tabs and starter templates", () => {
    const { body } = render(WorktreeScriptsDrawer, {
      props: {
        repoPath: "/tmp/repo",
        initialPreview: null,
        onClose: () => {},
        onSaved: () => {},
      },
    });
    expect(body).toContain("Repository Scripts");
    expect(body).toContain("Setup");
    expect(body).toContain("Run");
    expect(body).toContain("Teardown");
    expect(body).toContain("Included Files");
    expect(body).toContain("Node / pnpm");
    expect(body).toContain("Rust / Cargo");
    expect(body).toContain("Python");
    expect(body).toContain("Save and approve");
  });

  it("uses the dedicated save and worktreeinclude IPC commands and formats errors via reportPanelError", () => {
    expect(source).toContain('"cmd_save_worktree_hooks"');
    expect(source).toContain('"cmd_read_worktree_include"');
    expect(source).toContain('"cmd_save_worktree_include"');
    expect(source).toContain('reportPanelError("worktrees", err)');
    expect(source).not.toContain("String(err)");
  });
});
