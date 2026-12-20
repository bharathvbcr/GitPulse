// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a pick in the sidebar's Graph view does.
 *
 * The sidebar is beside every view, so a pick cannot assume the Diff view is
 * on screen the way the Diff view's own History tab can. Opening a commit
 * therefore selects it everywhere (the Graph view and its details pane
 * follow) and brings History → Diff forward, as the command palette's commit
 * entries do. A comparison and the uncommitted-work entry go through the same
 * store entry points the Diff view uses; both already raise History → Diff.
 *
 * Every pick shows something in the view, so each one first reveals the view:
 * with the terminal dock expanded over it, a pick would otherwise change a
 * diff nobody can see.
 */
export interface SidebarGraphPickDeps {
  selectHistoryCommit: (commitId: string) => void;
  showDiff: () => void;
  selectCompareDiff: (base: string, target: string) => Promise<void>;
  previewUncommitted: () => Promise<void>;
  /** Brings the view on screen: shrinks a terminal dock expanded over it. */
  revealView: () => void;
  /** The commit on screen now (a comparison's target), or null. */
  selectedCommitId: () => string | null;
}

export function createSidebarGraphPicks(deps: SidebarGraphPickDeps) {
  function openCommit(commitId: string): void {
    if (!commitId) return;
    deps.revealView();
    deps.selectHistoryCommit(commitId);
    deps.showDiff();
  }
  return {
    openCommit,
    compare(base: string, target: string): void {
      deps.revealView();
      void deps.selectCompareDiff(base, target);
    },
    /** Leaves a comparison for its newer commit on its own. */
    exitCompare(): void {
      const target = deps.selectedCommitId();
      if (target) openCommit(target);
    },
    pickWorkingTree(): void {
      deps.revealView();
      void deps.previewUncommitted();
    },
  };
}
