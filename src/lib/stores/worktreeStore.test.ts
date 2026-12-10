import { get } from "svelte/store";
import { beforeEach, describe, expect, it } from "vitest";
import type { WorktreeInfo } from "../branches/types";
import { linkedWorktreesByBranch, linkedWorktreesForRepo, worktreeStore } from "./worktreeStore";

function wt(overrides: Partial<WorktreeInfo> & Pick<WorktreeInfo, "path" | "name">): WorktreeInfo {
  return {
    head: "a".repeat(40),
    branch: null,
    is_bare: false,
    is_detached: false,
    is_main: false,
    is_locked: false,
    is_prunable: false,
    dirty_files: 0,
    diff_stat: null,
    main_divergence: null,
    active_routes: [],
    ...overrides,
  };
}

describe("worktreeStore", () => {
  beforeEach(() => {
    worktreeStore.clear();
  });

  it("maps only linked non-bare worktrees with a branch name", () => {
    const list: WorktreeInfo[] = [
      wt({ path: "/repo", name: "repo", branch: "main", is_main: true }),
      wt({ path: "/repo/.bare", name: "bare", branch: "bare-branch", is_bare: true }),
      wt({ path: "/repo-wt/detached", name: "detached", branch: null, is_detached: true }),
      wt({ path: "/repo-wt/feat", name: "feat", branch: "feat/overflow" }),
    ];

    const map = linkedWorktreesByBranch(list);
    expect([...map.keys()]).toEqual(["feat/overflow"]);
    expect(map.get("feat/overflow")?.path).toBe("/repo-wt/feat");
  });

  it("publishes worktrees for the active repo and clears on switch", () => {
    const linked = wt({ path: "/repo-wt/a", name: "a", branch: "claude/a" });
    worktreeStore.setForRepo("/repo", [
      wt({ path: "/repo", name: "repo", branch: "main", is_main: true }),
      linked,
    ]);

    const state = get(worktreeStore);
    expect(linkedWorktreesForRepo(state, "/repo").get("claude/a")).toEqual(linked);
    expect(linkedWorktreesForRepo(state, "/other-repo").size).toBe(0);

    worktreeStore.clear("/other-repo");
    expect(get(worktreeStore).worktrees).toEqual([]);
    expect(linkedWorktreesForRepo(get(worktreeStore), "/repo").size).toBe(0);
  });
});
