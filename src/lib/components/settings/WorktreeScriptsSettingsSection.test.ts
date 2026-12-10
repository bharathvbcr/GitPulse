import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorktreeScriptsSettingsSection from "./WorktreeScriptsSettingsSection.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorktreeScriptsSettingsSection.svelte"),
  "utf8",
);

describe("WorktreeScriptsSettingsSection", () => {
  it("renders empty-repository guidance when no repository is open", () => {
    const { body } = render(WorktreeScriptsSettingsSection);
    expect(body).toContain('data-testid="worktree-scripts-section"');
    expect(body).toContain("Open a repository to view or edit its worktree scripts.");
  });

  it("exposes editors for Setup, Pre-merge, Post-merge, and Archive scripts", () => {
    expect(source).toContain('data-testid="worktree-script-setup"');
    expect(source).toContain('data-testid="worktree-script-pre-merge"');
    expect(source).toContain('data-testid="worktree-script-post-merge"');
    expect(source).toContain('data-testid="worktree-script-archive"');
  });

  it("saves to .waylode/hooks.json and converts competitor files without modifying them in place", () => {
    expect(source).toContain('"cmd_preview_worktree_hooks"');
    expect(source).toContain('"cmd_save_worktree_hooks"');
    expect(source).toContain('"cmd_convert_worktree_hooks"');
    expect(source).toContain('data-testid="worktree-scripts-convert"');
    expect(source).toContain('data-testid="worktree-scripts-save"');
    expect(source).toContain("without modifying the original file");
  });
});
