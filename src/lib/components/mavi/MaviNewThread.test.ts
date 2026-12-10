import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");

describe("MaviNewThread target popover & worktree dispatch", () => {
  it("compiles MaviNewThread and MaviPane without warnings", () => {
    for (const [name, source] of [
      ["MaviNewThread", newThreadSource],
      ["MaviPane", paneSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename: `${name}.svelte` });
      expect(warnings.filter((w) => w.code !== "css-unused-selector"), name).toEqual([]);
    }
  });

  it("renders prefilled target repository and branch name from dispatch hints", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: () => {},
        prefill: "Implement feature",
        preferWorktree: true,
        initialRepoPath: "/work/secondary-repo",
        initialBaseBranch: "origin/main",
        initialBranchName: "mavi/implement-feature-ab12",
      },
    }).body;

    expect(html).toContain("secondary-repo");
    expect(html).toContain("mavi/implement-feature-ab12");
    expect(html).toContain("Implement feature");
  });

  it("forwards custom branch, startPoint, and MutationTarget to repoStore.addWorktree and uses listing depth", () => {
    expect(newThreadSource).toContain('invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: repo, depth: "listing" })');
    expect(newThreadSource).toContain('invoke<BranchInfo[]>("cmd_list_branches", { repoPath: repo })');
    expect(newThreadSource).toContain("buildAddWorktreeRequest(plan, baseBranch)");
    expect(newThreadSource).toContain("resolveMutationTarget(repo, $openTabs, repoStore.captureTarget(), pathOpts)");
    expect(newThreadSource).toContain("repoStore.addWorktree(");
  });
});
