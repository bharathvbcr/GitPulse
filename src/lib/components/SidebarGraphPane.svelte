<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The sidebar's Graph view: the Diff view's History graph (`CommitGraphRail`)
   * in the sidebar column, so the branches stay in sight while the terminal
   * dock or another view fills the workspace. What a pick does is
   * `sidebar/graphPicks.ts`; a pick also shrinks an expanded terminal dock
   * so the diff it opened is on screen. The column is too narrow for subjects
   * and ref chips, so its rows are the lanes and the time; the hover card
   * carries the rest.
   */
  import { get } from "svelte/store";
  import CommitGraphRail from "./CommitGraphRail.svelte";
  import { createSidebarGraphPicks } from "../sidebar/graphPicks";
  import { revealViewUnderDock } from "../terminal/dockExpansion";
  import { currentRepoPath, repoStore } from "../stores/repoStore";

  let width = $state(0);

  // Compared by value: passed as `{$repoStore.selectedCommitId}` the prop was a
  // whole-store read, and the graph's paint effect repainted on every publish.
  const selectedCommitId = $derived($repoStore.selectedCommitId);
  const compareBase = $derived(
    $repoStore.selectionKind === "compare" ? $repoStore.selectedCompareBase : null,
  );

  const picks = createSidebarGraphPicks({
    selectHistoryCommit: (commitId) => repoStore.selectHistoryCommit(commitId),
    showDiff: () => repoStore.setActiveTab("history", "diff"),
    selectCompareDiff: (base, target) => repoStore.selectCompareDiff(base, target),
    previewUncommitted: () => repoStore.previewUncommitted(),
    selectedCommitId: () => get(repoStore).selectedCommitId,
    revealView: revealViewUnderDock,
  });
</script>

<div class="flex min-h-0 flex-1 flex-col pt-1" bind:clientWidth={width} data-testid="sidebar-graph-pane">
  <!-- The sidebar is mounted once per window, not per repository tab, so the
       list is keyed by repository: another repository starts at its own top,
       with no cursor, armed pick or failed page carried over from this one. -->
  {#key $currentRepoPath}
  <CommitGraphRail
    consumer="sidebar-graph"
    idPrefix="sidebar-graph"
    {width}
    lanesOnly
    {selectedCommitId}
    {compareBase}
    onOpenCommit={picks.openCommit}
    onCompare={picks.compare}
    onExitCompare={picks.exitCompare}
    onPickWorkingTree={picks.pickWorkingTree}
  />
  {/key}
</div>
