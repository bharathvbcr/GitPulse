import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const COMPONENTS = path.resolve(import.meta.dirname);
const readComponent = (name: string) => readFileSync(path.join(COMPONENTS, name), "utf8");

describe("History and provenance UI surfaces", () => {
  it("TaskEditor lazily mounts TaskHistoryPane only for saved tasks and restores without auto-saving", () => {
    const src = readComponent("TaskEditor.svelte");
    expect(src).toContain("loadTaskHistoryPane");
    expect(src).toContain('tab === "history"');
    expect(src).toContain("restoreRevisionToDraft");
    // Restore populates draft and sets dirty without invoking save()
    const restoreIdx = src.indexOf("function restoreRevisionToDraft");
    const nextFnIdx = src.indexOf("async function save", restoreIdx);
    const restoreBody = src.slice(restoreIdx, nextFnIdx);
    expect(restoreBody).toContain("dirty = true");
    expect(restoreBody).not.toContain("save(");
  });

  it("TaskBoard exposes Activity button and lazily mounts BoardActivityDrawer", () => {
    const src = readComponent("TaskBoard.svelte");
    expect(src).toContain('data-testid="task-activity-toggle"');
    expect(src).toContain("loadBoardActivityDrawer");
    expect(src).toContain("openTask(taskId)");
  });

  it("WorktreesPanel renders green_ref_note and lazily mounts LandedCommitsSection", () => {
    const src = readComponent("WorktreesPanel.svelte");
    expect(src).toContain("out.green_ref_note");
    expect(src).toContain('data-testid="worktrees-green-ref-note"');
    expect(src).toContain('data-testid="worktrees-landed-commits-toggle"');
    expect(src).toContain("loadLandedCommitsSection");
  });

  it("BranchList and CommitDetails display green-ref watermarks beside FreshnessBadge", () => {
    const branchSrc = readComponent("BranchList.svelte");
    expect(branchSrc).toContain("greenRefsStore.forRepo($currentRepoPath)");
    expect(branchSrc).toContain('data-testid="branch-green-watermark"');

    const commitSrc = readComponent("CommitDetails.svelte");
    expect(commitSrc).toContain("greenRefsStore");
    expect(commitSrc).toContain('data-testid="commit-green-watermark"');
  });

  it("LandedCommitsSection invokes cmd_list_land_identities and renders revert badges", () => {
    const src = readComponent("LandedCommitsSection.svelte");
    expect(src).toContain('"cmd_list_land_identities"');
    expect(src).toContain("Reverted by");
    expect(src).toContain("Confirmed");
  });
});
