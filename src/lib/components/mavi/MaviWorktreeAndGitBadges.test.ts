import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const readComponent = (name: string) => readFileSync(join(here, name), "utf8");

describe("Mavi worktree hooks, cleanup, and PR/CI badge contracts", () => {
  it("MaviNewThread previews .gitpulse/hooks, gates runHooks on approval + opt-in, and links unapproved hooks to WorktreesPanel", () => {
    const src = readComponent("MaviNewThread.svelte");
    expect(src).toContain('invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks"');
    expect(src).toContain("const shouldRunHooks = Boolean(runWorktreeHooks && hooksPreview?.approved)");
    expect(src).toContain("runHooks: shouldRunHooks");
    expect(src).not.toContain("runHooks: true");
    expect(src).toContain("gitpulse:review-worktree-hooks");
    expect(src).toContain("ownedByMavi: true");
  });

  it("WorktreesPanel handles direct navigation to review and approve hooks", () => {
    const src = readFileSync(join(here, "../WorktreesPanel.svelte"), "utf8");
    expect(src).toContain("gitpulse:review-worktree-hooks");
    expect(src).toContain("readHooksPreview()");
  });

  it("MaviEndSessionDialog, MaviView, and MaviRail offer safe worktree removal without force: true", () => {
    const endDialog = readComponent("MaviEndSessionDialog.svelte");
    const maviView = readComponent("MaviView.svelte");
    const maviRail = readComponent("MaviRail.svelte");

    expect(endDialog).toContain("ownedWorktree?.ownedByMavi");
    expect(endDialog).toContain('label="Remove worktree"');
    expect(maviView).toContain("removeOwnedThreadWorktree");
    expect(maviRail).toContain("removeOwnedThreadWorktree");
    expect(maviRail).toContain('label="Remove worktree"');

    // Guardrail: never pass force: true during Mavi teardown.
    for (const src of [endDialog, maviView, maviRail]) {
      expect(src).not.toMatch(/removeWorktree\([^)]*,\s*true/);
    }
  });

  it("MaviPane, MaviRail, and MaviAgentsTable project read-only branch/PR/CI badges without auto-polling", () => {
    const pane = readComponent("MaviPane.svelte");
    const rail = readComponent("MaviRail.svelte");
    const table = readComponent("MaviAgentsTable.svelte");

    for (const src of [pane, rail, table]) {
      expect(src).toContain("projectThreadGitStatus");
      expect(src).toContain("pullRequestReads");
      expect(src).not.toContain("cmd_github_context");
    }
    expect(pane).toContain("refreshMaviGitHubContext");
    expect(table).toContain("refreshMaviGitHubContext");
  });
});
