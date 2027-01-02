<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The commit graph at rail size, fed from the stores: what the Diff view's
   * History tab and the sidebar's Graph view both show.
   *
   * `DiffHistoryGraph` is the renderer and takes everything as props; this is
   * the one place those props are read. Both columns draw the rows, refs and
   * decorations the Graph view already holds (`graphStore`), page older
   * history through the same store, and read the hover card's message body,
   * git note and provenance the same way, so the two cannot disagree about a
   * commit. What a pick does stays with the caller: the Diff view brings its
   * Files tab forward, the sidebar brings the Diff view forward.
   */
  import { untrack } from "svelte";
  import { get } from "svelte/store";
  import DiffHistoryGraph from "./DiffHistoryGraph.svelte";
  import { commitNoteChanges, createCommitHover } from "../diff/commitHover";
  import type { CommitBody, CommitNote } from "../diff/compareTypes";
  import { buildCloseTargets, buildRefsByCommit, countCommitsByAuthor } from "../graph/graphDecorations";
  import { invoke } from "../ipc/invoke";
  import { freshnessStore } from "../provenance/store";
  import { filterStore } from "../stores/filterStore";
  import { graphStore } from "../stores/graphStore";
  import { nextLoadLimit } from "../stores/graphLimits";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { formatError } from "../ui/formatError";

  let {
    consumer,
    idPrefix,
    width,
    selectedCommitId,
    compareBase = null,
    onOpenCommit,
    onCompare,
    onExitCompare,
    onPickWorkingTree,
  }: {
    /** This column's name with the shared freshness table, so two columns' reads never cancel each other. */
    consumer: string;
    /** Prefix of the row element ids; unique per mounted column. */
    idPrefix: string;
    /** The column's width, which bounds how wide the lane gutter may grow. */
    width: number;
    /** The commit on screen (a comparison's target), or null for uncommitted work. */
    selectedCommitId: string | null;
    /** The base of the comparison on screen, when one is. */
    compareBase?: string | null;
    onOpenCommit: (commitId: string) => void;
    onCompare: (base: string, target: string) => void;
    onExitCompare: () => void;
    onPickWorkingTree: () => void;
  } = $props();

  const rows = $derived($graphStore.rows);
  // Every store field handed to the graph is read through a strictly-equal
  // derived. A member read passed as a prop (`headId={$graphStore.headId}`) is
  // not memoized: DiffHistoryGraph's paint effect reads it, so the canvas
  // repainted, and the ref map was rebuilt, on every graph or repo publish.
  const graphHandle = $derived($graphStore.graphHandle);
  const totalRows = $derived($graphStore.totalRows || rows.length);
  const sliceStart = $derived($graphStore.sliceStart);
  const rowWindow = $derived($graphStore.rowWindow);
  const crossingEdges = $derived($graphStore.crossingEdges);
  const maxLane = $derived($graphStore.maxLane);
  const graphRefs = $derived($graphStore.refs);
  const repoTags = $derived($repoStore.tags);
  const headId = $derived($graphStore.headId);
  const mainlineName = $derived($graphStore.mainlineName);
  const workingTreeCount = $derived($repoStore.statuses.length);
  const freshnessByRevision = $derived($freshnessStore.byRevision);
  const refsByCommit = $derived(buildRefsByCommit(graphRefs, repoTags));
  const closeTargets = $derived(buildCloseTargets(rows));
  const authorCounts = $derived(countCommitsByAuthor(rows));
  const loading = $derived($graphStore.isLoading);
  const error = $derived($graphStore.error);
  const filtered = $derived(
    $filterStore.searchQuery.trim() !== "" || Boolean($filterStore.selectedBranch),
  );
  const hasMore = $derived($graphStore.hasMore && nextLoadLimit($graphStore.maxCommits) !== null);
  let loadingMore = $state(false);
  let loadError = $state<string | null>(null);

  /** Repeats the load that failed, page size included, as the Graph view's banner does. */
  function retryLoad(): void {
    const path = $currentRepoPath;
    if (!path) return;
    loadError = null;
    const limit = $graphStore.errorRequest?.limit;
    void graphStore.loadGraph(
      path,
      $filterStore.searchQuery,
      $filterStore.selectedBranch,
      limit === undefined ? {} : { forceLimit: limit },
    );
  }

  async function loadOlderHistory(): Promise<void> {
    const path = $repoStore.currentPath;
    if (!path || loadingMore) return;
    loadingMore = true;
    loadError = null;
    try {
      await graphStore.loadMore(path, $filterStore.searchQuery, $filterStore.selectedBranch);
      // The store records a failed load on itself rather than throwing.
      const failed = get(graphStore).error;
      if (failed) loadError = failed;
    } catch (error) {
      loadError = formatError(error);
    } finally {
      loadingMore = false;
    }
  }

  /**
   * The hover card's reads beyond the row: the message body (the details
   * read the Graph view's pane uses, shared when both ask at once) and the
   * plain git note.
   */
  const commitHover = createCommitHover({
    // The message alone: the details read walks the whole patch, which on a
    // commit of thousands of files is seconds spent to show a paragraph.
    readBody: async (repoPath, commitId) => {
      const answer = await invoke<CommitBody[]>("cmd_get_commit_bodies", {
        repoPath,
        commitIds: [commitId],
      });
      if (answer.length !== 1) throw new Error(`asked for 1 message and got ${answer.length}`);
      return answer[0].body;
    },
    readNote: async (repoPath, commitId) => {
      const answer = await invoke<CommitNote[]>("cmd_get_commit_notes", {
        repoPath,
        commitIds: [commitId],
      });
      // One row per id asked, in order; anything else is a malformed answer,
      // never "no note".
      if (answer.length !== 1) throw new Error(`asked for 1 note and got ${answer.length}`);
      return answer[0].note;
    },
  });
  // A reload (a watcher event, a write, a page of older history) may have
  // changed a note: answers are dropped with the rows they were read beside.
  $effect(() => {
    rows;
    $currentRepoPath;
    untrack(() => commitHover.reset());
  });
  // An in-app note edit or removal invalidates that commit's cached note
  // immediately without waiting for a full graph reload.
  $effect(() => {
    const change = $commitNoteChanges;
    if (!change) return;
    untrack(() => commitHover.invalidateNote(change.repoPath, change.commitId));
  });

  const freshness = untrack(() => freshnessStore.consumer(consumer));

  function hoverCommit(commitId: string | null): void {
    const repo = $repoStore.currentPath;
    if (!repo || !commitId) commitHover.hide();
    else commitHover.show(repo, commitId);
  }

  function visible(commitIds: string[]): void {
    const repo = $repoStore.currentPath;
    if (repo) void freshness.load(repo, commitIds);
  }

  let requestedRange = $state<{ start: number; count: number }>({ start: 0, count: 1 });
  function handleViewportRange(start: number, count: number): void {
    requestedRange = { start, count };
  }

  $effect(() => {
    const handle = graphHandle;
    const path = $currentRepoPath;
    void rows;
    void loading;
    if (!handle || !path) return;
    void graphStore.requestViewportRange(requestedRange.start, requestedRange.count, path);
  });
</script>

<DiffHistoryGraph
  {rows}
  {totalRows}
  {sliceStart}
  {rowWindow}
  {crossingEdges}
  {maxLane}
  {refsByCommit}
  {closeTargets}
  {authorCounts}
  {idPrefix}
  {headId}
  {mainlineName}
  {loading}
  {error}
  {filtered}
  {hasMore}
  {loadingMore}
  {loadError}
  {selectedCommitId}
  {compareBase}
  {workingTreeCount}
  {width}
  hover={$commitHover}
  freshness={freshnessByRevision}
  onHover={hoverCommit}
  onVisible={visible}
  onViewportRange={handleViewportRange}
  onLoadMore={() => void loadOlderHistory()}
  onRetry={retryLoad}
  onClearFilters={() => filterStore.clear()}
  {onOpenCommit}
  {onCompare}
  {onExitCompare}
  {onPickWorkingTree}
/>
