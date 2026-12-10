import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { buildCommands } from "../palette/catalog";
import type { RepoState } from "../stores/repoStore";

function readSource(relativePath: string): string {
  return readFileSync(new URL(relativePath, import.meta.url), "utf8");
}

function functionBody(source: string, name: string): string {
  const start = source.indexOf(`async function ${name}(`);
  expect(start, `expected async function ${name}`).toBeGreaterThan(-1);
  const open = source.indexOf("{", start);
  let depth = 1;
  let i = open + 1;
  for (; i < source.length && depth > 0; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") depth -= 1;
  }
  return source.slice(open, i);
}

describe("working-tree discard surfaces", () => {
  it("Sidebar.svelte exposes single-file discard with target capture, askConfirm, Mavi warning, and reportFailure", () => {
    const source = readSource("./Sidebar.svelte");
    const discard = functionBody(source, "discardFile");
    expect(discard.indexOf("repoStore.captureTarget()")).toBeGreaterThan(-1);
    expect(discard.indexOf("repoStore.captureTarget()")).toBeLessThan(
      discard.indexOf("await askConfirm("),
    );
    expect(discard).toContain("discardFileConfirmOptions(path, $currentRepoPath)");
    expect(discard).toContain("repoStore.discardChanges(path, target)");
    expect(discard).toContain("reportFailure(");
    expect(source).toContain('data-testid="sidebar-discard-file"');
  });

  it("DiffFileRail.svelte renders discard only for unstaged worktree rows", () => {
    const source = readSource("./DiffFileRail.svelte");
    expect(source).toContain('rail.source === "worktree" && !row.entry.isStaged');
    expect(source).toContain('data-testid="rail-file-discard"');
  });

  it("DiffViewer.svelte guards partial discard to unstaged tracked text diffs, clears selection, and refreshes on failure", () => {
    const source = readSource("./DiffViewer.svelte");
    expect(source).toContain(
      "isWorkingTreeFile && !isStaged && !isUntrackedFile && !isBinaryDiff",
    );
    expect(source).toContain('data-testid="diff-discard-file-btn"');
    expect(source).toContain('data-testid="diff-discard-hunk-btn"');
    expect(source).toContain('data-testid="diff-discard-selected-btn"');
    expect(source).toContain("onDiscard={(entry) => void discardFile(entry.path)}");

    for (const fn of ["discardHunk", "discardSelected"]) {
      const body = functionBody(source, fn);
      expect(body.indexOf("repoStore.captureTarget()")).toBeGreaterThan(-1);
      expect(body.indexOf("repoStore.captureTarget()")).toBeLessThan(
        body.indexOf("await askConfirm("),
      );
      expect(body).toContain("discardPatchConfirmOptions(");
      expect(body).toContain("repoStore.discardSelectivePatch(patch, target)");
      expect(body).toContain("reportFailure(outcome,");
      expect(body).toContain('repoStore.refresh(undefined, "worktree")');
      expect(body).toContain("selectedLines = new Set()");
    }
  });

  it("Command Palette exposes discard_file enabled only when the selected file has unstaged changes", () => {
    const baseState = {
      currentPath: "/repo",
      isLoading: false,
      isBare: false,
      operation: { operation: null, probeFailed: false },
      statuses: [
        { path: "src/edited.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 2, deletions: 1 },
        { path: "src/staged.ts", status_code: "M ", is_staged: true, is_conflicted: false, additions: 1, deletions: 0 },
      ],
      selectedFilePath: "src/edited.ts",
      currentBranch: "main",
      stashEntries: [],
      stashFailed: false,
      openTabs: [],
      recentRepos: [],
      lastClosed: [],
      collapsedGroups: [],
    } as unknown as RepoState;

    const getDiscardCmd = (state: RepoState) =>
      buildCommands(state, () => {}, {}).find((item) => item.id === "discard_file");

    const unstagedCmd = getDiscardCmd(baseState);
    expect(unstagedCmd).toBeDefined();
    expect(unstagedCmd?.disabledReason).toBeUndefined();

    const stagedOnlyCmd = getDiscardCmd({ ...baseState, selectedFilePath: "src/staged.ts" });
    expect(stagedOnlyCmd?.disabledReason).toContain("no unstaged changes");

    const noSelectionCmd = getDiscardCmd({ ...baseState, selectedFilePath: null });
    expect(noSelectionCmd?.disabledReason).toContain("Select a changed file");
  });
});
