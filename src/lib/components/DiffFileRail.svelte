<script lang="ts">
  /**
   * The file list that stays beside the diff.
   *
   * Presentational on purpose: it takes a built rail and reports which entry
   * was clicked. The Diff view owns which store call that turns into, because
   * a commit file and a working-tree file open through different commands and
   * only the view knows which selection is live.
   *
   * What changed, and why: the old rail printed the basename of every entry
   * into a fixed 224px column with no filter and no grouping. On this
   * repository's own head commit that is `marketplace.json` twice,
   * `plugin.json` three times and `mod.rs` eight times — two hundred rows
   * that cannot be told apart, every one of them a tab stop in the DOM. Rows
   * are labelled by `railRows` now (shortest unique path suffix, or the
   * shared explorer's tree), filtered, and windowed.
   *
   * Two tabs share the column: Files (which file of this change) and History
   * (which change: the commit graph, rendered by the caller's `history`
   * snippet). One tab at a time owns the whole height, so the column never
   * holds two scrollers competing for one wheel event.
   */
  import { onDestroy, type Snippet } from "svelte";
  import {
    Check,
    ChevronDown,
    ChevronRight,
    EyeOff,
    FileCode,
    Filter,
    GitBranch,
    GitCommitHorizontal,
    GitCompareArrows,
    ListTree,
    MessageSquare,
    PanelLeftClose,
    Rows3,
    X,
  } from "@lucide/svelte";
  import { churnLabel, truncationNote, type FileRail, type RailEntry } from "../diff/fileRail";
  import {
    activeRowIndex,
    assembleTreeRailRows,
    buildRailRows,
    filterNote,
    filterRailEntries,
    prepareTreeRailEntries,
    type PreparedTreeRailEntries,
    type RailMode,
    type RailRow,
    type RailRowsResult,
  } from "../diff/railRows";
  import {
    createFileTreeWorkerClient,
    FILE_TREE_WORKER_THRESHOLD,
  } from "../files/fileTreeWorkerClient";
  import type { RailTab } from "../diff/historyRail";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../platform";
  import { liquidSelection } from "../ui/transitions";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { LAYERS } from "../ui/layers";
  import EmptyState from "./EmptyState.svelte";
  import VirtualList from "./VirtualList.svelte";
  import ScrollCue from "./ScrollCue.svelte";
  import type { PreviewMarker } from "../codeintel/previewSummary";

  let {
    rail,
    currentPath,
    currentIsStaged,
    changeLabel,
    comparing = null,
    onExitCompare,
    onOpen,
    onCollapse,
    width = 248,
    onResize,
    tab = $bindable<RailTab>("files"),
    history,
    turns,
    /** A1 markers from the shared preview store — not a second query path. */
    previewMarkers = null,
    viewedPaths = null,
    collapseViewed = $bindable(false),
    commentCounts = null,
  }: {
    rail: FileRail;
    currentPath: string | null;
    currentIsStaged: boolean;
    /** What is on screen, in words: a commit's summary, or uncommitted work. */
    changeLabel: string;
    /** `base..target` while a comparison is on screen; null otherwise. */
    comparing?: string | null;
    /** Leaves the comparison for its target commit. */
    onExitCompare?: () => void;
    onOpen: (entry: RailEntry) => void;
    onCollapse: () => void;
    width?: number;
    onResize?: (next: number) => void;
    /**
     * Which tab is showing. Owned by the caller so it survives a file switch
     * and so a shortcut outside the rail can flip it.
     */
    tab?: RailTab;
    /** The History tab's body; the tab is offered only when one is given. */
    history?: Snippet;
    /** The Turns tab's body; the tab is offered only when one is given. */
    turns?: Snippet;
    previewMarkers?: Map<string, PreviewMarker> | null;
    /** Paths marked as viewed for the active diff scope. */
    viewedPaths?: ReadonlySet<string> | null;
    /** When true, hide entries already marked as viewed. */
    collapseViewed?: boolean;
    /** Optional count of inline review comments keyed by file path. */
    commentCounts?: ReadonlyMap<string, number> | null;
  } = $props();

  /** Row height for the windowed file list; must match the row's own height. */
  const ROW_HEIGHT = 22;
  /**
   * Below this the list fits on screen and windowing only costs a wrapper.
   * Above it, every row is a DOM node and a tab stop.
   */
  const VIRTUALIZE_ABOVE = 60;

  /** The tab strip wears the header's glass pill on macOS, like every other tablist. */
  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let query = $state("");
  let mode = $state<RailMode>("list");
  let collapsed = $state<Set<string>>(new Set());
  let listScroll = $state(0);
  let fileListEl: HTMLUListElement | undefined = $state();

  const note = $derived(truncationNote(rail));
  const showingHistory = $derived(tab === "history" && history !== undefined);
  const showingTurns = $derived(tab === "turns" && turns !== undefined);
  const showingFiles = $derived(!showingHistory && !showingTurns);
  const filesHeading = $derived(
    rail.source === "commit"
      ? "Commit files"
      : rail.source === "compare"
        ? "Compared files"
        : "Changed files",
  );

  const viewedCount = $derived(
    viewedPaths ? rail.entries.filter((entry) => viewedPaths.has(entry.path)).length : 0,
  );
  const visibleEntries = $derived(
    collapseViewed && viewedPaths
      ? rail.entries.filter((entry) => !viewedPaths.has(entry.path))
      : rail.entries,
  );
  const treeWorker = createFileTreeWorkerClient();
  onDestroy(() => treeWorker.terminate());

  const filteredEntries = $derived(filterRailEntries(visibleEntries, query));
  const useTreeWorker = $derived(
    mode === "tree" && filteredEntries.length >= FILE_TREE_WORKER_THRESHOLD,
  );
  const syncResult = $derived<RailRowsResult | null>(
    useTreeWorker
      ? null
      : buildRailRows({
          entries: visibleEntries,
          mode,
          query,
          isCollapsed: (dir) => collapsed.has(dir),
        }),
  );
  const preparedTree = $derived<PreparedTreeRailEntries | null>(
    useTreeWorker ? prepareTreeRailEntries(filteredEntries) : null,
  );
  let asyncResult = $state<RailRowsResult | null>(null);
  /** Plain `let` (never $state) so tracking does not create a self-dependency. */
  let lastPreparedTree: PreparedTreeRailEntries | null = null;
  let lastSyncResult: RailRowsResult = { rows: [], matched: 0, total: 0 };

  $effect(() => {
    if (syncResult) {
      lastSyncResult = syncResult;
      treeWorker.cancelPending();
      lastPreparedTree = null;
      if (syncResult.matched === 0) {
        asyncResult = null;
      }
      return;
    }
    const prepared = preparedTree;
    if (!prepared) return;
    const collapsedDirs = [...collapsed];
    const total = visibleEntries.length;
    const matched = filteredEntries.length;
    const needsBuild = prepared !== lastPreparedTree;
    if (needsBuild) lastPreparedTree = prepared;
    const request = needsBuild
      ? treeWorker.buildAndFlatten(prepared.validPaths, collapsedDirs)
      : treeWorker.flatten(collapsedDirs);
    void request.then((flat) => {
      if (flat !== null) {
        asyncResult = {
          rows: assembleTreeRailRows(flat, prepared),
          matched,
          total,
        };
      }
    });
  });

  const result = $derived<RailRowsResult>(
    syncResult ?? asyncResult ?? lastSyncResult,
  );
  const rows = $derived(result.rows);
  const activeIndex = $derived(
    activeRowIndex(rows, currentPath, currentIsStaged, rail.source === "worktree"),
  );
  const searchNote = $derived(filterNote(result, query));
  const virtualize = $derived(rows.length > VIRTUALIZE_ABOVE);

  /**
   * Keeps the open file in view when the selection moves without a click —
   * the Alt+Arrow stepper, or a jump from another pane. Only follows the
   * selection, never the reader's own scrolling.
   */
  /** Last followed row. A plain `let`, never $state: the follow
   *  effect reads and writes it, and a reactive read there would
   *  recreate a self-dependency. */
  let lastFollowed = -1;
  $effect(() => {
    const index = activeIndex;
    if (index < 0 || index === lastFollowed) return;
    lastFollowed = index;
    if (!virtualize) return;
    listScroll = Math.max(0, index * ROW_HEIGHT - ROW_HEIGHT * 4);
  });

  function toggleDir(path: string): void {
    const next = new Set(collapsed);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    collapsed = next;
  }

  /**
   * Status letters get a colour so the list scans without reading every row.
   * Unknown letters fall through to muted rather than to a colour that would
   * assert a meaning this build does not know.
   */
  function statusTone(code: string): string {
    switch (code.charAt(0)) {
      case "A":
        return "text-ok";
      case "D":
        return "text-danger";
      case "R":
      case "C":
        return "text-info";
      case "M":
        return "text-warn";
      case "?":
        return "text-textMuted";
      default:
        return "text-textMuted";
    }
  }

  function isActiveRow(row: RailRow, index: number): boolean {
    return row.kind === "file" && index === activeIndex;
  }

  // --- resize handle -------------------------------------------------------
  const MIN_WIDTH = 180;
  const MAX_WIDTH = 520;
  let dragging = $state(false);

  function startResize(event: PointerEvent): void {
    if (!onResize) return;
    dragging = true;
    const startX = event.clientX;
    const startWidth = width;
    const target = event.currentTarget as HTMLElement;
    target.setPointerCapture?.(event.pointerId);
    const move = (e: PointerEvent) => {
      const next = Math.round(startWidth + (e.clientX - startX));
      onResize?.(Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, next)));
    };
    const stop = () => {
      dragging = false;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  }

  /** Keyboard resizing, because a drag handle alone is a pointer-only control. */
  function resizeKey(event: KeyboardEvent): void {
    if (!onResize) return;
    const step = event.shiftKey ? 40 : 12;
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      onResize(Math.max(MIN_WIDTH, width - step));
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      onResize(Math.min(MAX_WIDTH, width + step));
    } else if (event.key === "Home") {
      // Home/End jump to the extremes: the window-splitter pattern's answer to
      // "narrowest" and "widest", which arrow-stepping alone makes a chore.
      event.preventDefault();
      onResize(MIN_WIDTH);
    } else if (event.key === "End") {
      event.preventDefault();
      onResize(MAX_WIDTH);
    }
  }
</script>

<aside
  class="relative flex shrink-0 flex-col bg-surface font-sans"
  style="width: {width}px"
  aria-label="Files in this diff"
>
  <!-- Which tab, and which change is on screen. The change line answers
       "what am I looking at" from either tab, so neither has to be opened to
       find out. -->
  <div class="gp-header">
    {#if history}
      <div class="gp-segmented p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="File rail">
        <button
          type="button"
          role="tab"
          class="gp-seg-btn flex items-center gap-1 px-1.5! text-micro"
          aria-selected={showingFiles}
          data-active={showingFiles ? "true" : "false"}
          title="Files in this change"
          onclick={() => (tab = "files")}
        >
          {#if macos && showingFiles}
            <span
              class="gp-liquid-selection gp-gpu"
              aria-hidden="true"
              in:receiveSelection={{ key: "rail-tab" }}
              out:sendSelection={{ key: "rail-tab" }}
            ></span>
          {/if}
          <span class="flex items-center gap-1">
            <FileCode size={11} />
            Files
            <span class="tabular-nums opacity-70">{rail.entries.length}</span>
          </span>
        </button>
        <button
          type="button"
          role="tab"
          class="gp-seg-btn flex items-center gap-1 px-1.5! text-micro"
          aria-selected={showingHistory}
          data-active={showingHistory ? "true" : "false"}
          title="Commit history — pick or compare commits ({shortcutTextLabel('⌥H', $hostPlatform.os)})"
          onclick={() => (tab = "history")}
          data-history-tab
        >
          {#if macos && showingHistory}
            <span
              class="gp-liquid-selection gp-gpu"
              aria-hidden="true"
              in:receiveSelection={{ key: "rail-tab" }}
              out:sendSelection={{ key: "rail-tab" }}
            ></span>
          {/if}
          <span class="flex items-center gap-1">
            <GitBranch size={11} />
            History
          </span>
        </button>
        {#if turns}
          <button
            type="button"
            role="tab"
            class="gp-seg-btn flex items-center gap-1 px-1.5! text-micro"
            aria-selected={showingTurns}
            data-active={showingTurns ? "true" : "false"}
            title="Agent turn checkpoints"
            onclick={() => (tab = "turns")}
            data-turns-tab
          >
            {#if macos && showingTurns}
              <span
                class="gp-liquid-selection gp-gpu"
                aria-hidden="true"
                in:receiveSelection={{ key: "rail-tab" }}
                out:sendSelection={{ key: "rail-tab" }}
              ></span>
            {/if}
            <span class="flex items-center gap-1">
              <GitCommitHorizontal size={11} />
              Turns
            </span>
          </button>
        {/if}
      </div>
    {:else}
      <FileCode size={12} class="shrink-0 text-accent" />
      <span class="text-meta font-semibold text-textPrimary">{filesHeading}</span>
    {/if}
    <span class="flex-1"></span>
    <button
      type="button"
      class="gp-icon-btn"
      data-size="sm"
      onclick={onCollapse}
      title="Hide the file list"
      aria-label="Hide the file list"
    >
      <PanelLeftClose size={12} />
    </button>
  </div>

  <div
    class="flex items-center gap-1.5 px-2.5 py-1 text-meta"
    data-change-line
  >
    {#if comparing}
      <GitCompareArrows size={11} class="shrink-0 text-accent" />
      <span class="min-w-0 flex-1 truncate text-textPrimary" title="Comparing {comparing}">
        Comparing <span class="font-mono">{comparing}</span>
      </span>
      {#if onExitCompare}
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          title="Stop comparing and show the newer commit alone"
          aria-label="Stop comparing"
          onclick={onExitCompare}
          data-exit-compare
        >
          <X size={11} />
        </button>
      {/if}
    {:else}
      <GitCommitHorizontal size={11} class="shrink-0 text-accent" />
      <span class="min-w-0 flex-1 truncate text-textMuted" title={changeLabel}>{changeLabel}</span>
    {/if}
  </div>

  {#if showingHistory && history}
    {@render history()}
  {:else if showingTurns && turns}
    {@render turns()}
  {:else}
  <div class="flex items-center gap-1.5 px-2.5 py-1.5">
    <FileCode size={12} class="shrink-0 text-accent" />
    <span class="text-meta font-semibold text-textPrimary">
      {filesHeading}
    </span>
    <span class="ml-auto text-micro tabular-nums text-textMuted">{rail.entries.length}</span>
    {#if viewedCount > 0 || collapseViewed}
      <button
        type="button"
        class="gp-btn px-1.5! text-micro flex items-center gap-1 {collapseViewed ? 'border-accent bg-accent/10 text-accent' : 'text-textMuted'}"
        data-size="sm"
        aria-pressed={collapseViewed}
        data-testid="rail-collapse-viewed"
        title={collapseViewed ? "Show all viewed files" : "Collapse all viewed files"}
        onclick={() => (collapseViewed = !collapseViewed)}
      >
        <EyeOff size={11} />
        <span>{collapseViewed ? `Show viewed (${viewedCount})` : "Collapse all viewed"}</span>
      </button>
    {/if}
    <div class="gp-segmented p-0.5!" role="group" aria-label="File list layout">
      <button
        type="button"
        class="gp-seg-btn px-1.5!"
        aria-pressed={mode === "list"}
        data-active={mode === "list" ? "true" : "false"}
        title="Flat list, in the order git reports"
        onclick={() => (mode = "list")}
      >
        <Rows3 size={11} />
      </button>
      <button
        type="button"
        class="gp-seg-btn px-1.5!"
        aria-pressed={mode === "tree"}
        data-active={mode === "tree" ? "true" : "false"}
        title="Group by directory"
        onclick={() => (mode = "tree")}
      >
        <ListTree size={11} />
      </button>
    </div>
  </div>

  <div class="flex items-center gap-1 px-2 py-1">
    <Filter size={11} class="shrink-0 text-textMuted" />
    <input
      bind:value={query}
      type="text"
      class="gp-field min-w-0 flex-1 text-meta!" data-size="sm"
      placeholder="Filter files…"
      aria-label="Filter files in this diff"
      onkeydown={(e) => {
        if (e.key === "Escape" && query) {
          e.stopPropagation();
          query = "";
        }
      }}
    />
    {#if query}
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        onclick={() => (query = "")}
        title="Clear the filter"
        aria-label="Clear the filter"
      >
        <X size={11} />
      </button>
    {/if}
  </div>

  <!-- A cut-short list must say so. Rendering the first fifty of three hundred
       as though they were all of them tells the reader they have seen the
       whole commit. -->
  {#if note}
    <p class="px-2.5 py-1 text-meta text-warn">
      {note}
    </p>
  {/if}
  {#if searchNote}
    <p class="px-2.5 py-1 text-meta text-textMuted">{searchNote}</p>
  {/if}

  {#snippet railRow(row: RailRow | undefined, index: number)}
    {#if row?.kind === "dir"}
      <button
        type="button"
        class="flex w-full items-center gap-1 py-0.5 pr-2 text-left text-meta text-textMuted hover:bg-surfaceHover"
        style="height: {ROW_HEIGHT}px; padding-left: {8 + row.depth * 10}px"
        aria-expanded={!collapsed.has(row.path)}
        title={row.path}
        onclick={() => toggleDir(row.path)}
      >
        {#if collapsed.has(row.path)}
          <ChevronRight size={11} class="shrink-0" />
        {:else}
          <ChevronDown size={11} class="shrink-0" />
        {/if}
        <span class="min-w-0 flex-1 truncate font-medium">{row.name}</span>
        <span class="shrink-0 font-mono text-micro opacity-70">{row.fileCount}</span>
      </button>
    {:else if row?.kind === "file"}
      {@const active = isActiveRow(row, index)}
      {@const churn = churnLabel(row.entry)}
      {@const marker = previewMarkers?.get(row.entry.path) ?? null}
      {@const isViewed = viewedPaths?.has(row.entry.path) ?? false}
      {@const commentCount = commentCounts?.get(row.entry.path) ?? 0}
      <button
        type="button"
        class="flex w-full items-center gap-1.5 py-0.5 pr-2 text-left text-meta hover:bg-surfaceHover {active
          ? 'bg-accent/10 text-accent'
          : isViewed ? 'text-textMuted/65' : 'text-textMuted'}"
        style="height: {ROW_HEIGHT}px; padding-left: {8 + row.depth * 10}px"
        aria-current={active ? "true" : undefined}
        title={marker ? `${row.title} — ${marker.title}` : row.title}
        onclick={() => onOpen(row.entry)}
      >
        <span class="w-3 shrink-0 font-mono text-micro {statusTone(row.entry.statusCode)}">
          {row.entry.statusCode.charAt(0) || "?"}
        </span>
        <span class="flex min-w-0 flex-1 items-baseline gap-0.5 truncate">
          {#if row.dir}
            <span class="min-w-0 shrink truncate text-micro opacity-55">{row.dir}/</span>
          {/if}
          <span class="shrink-0 truncate">{row.name}</span>
        </span>
        {#if isViewed}
          <span
            class="shrink-0 text-ok"
            title="Viewed"
            aria-label="Viewed"
            data-testid="rail-file-viewed"
          >
            <Check size={11} />
          </span>
        {/if}
        {#if commentCount > 0}
          <span
            class="shrink-0 inline-flex items-center gap-0.5 rounded px-1 font-mono text-micro tabular-nums bg-accent/15 text-accent"
            title={`${commentCount} review comment${commentCount === 1 ? "" : "s"}`}
            data-testid="rail-file-comments"
          >
            <MessageSquare size={9} />
            {commentCount}
          </span>
        {/if}
        {#if marker && marker.kind !== "clean"}
          <span
            class="shrink-0 rounded px-0.5 font-mono text-micro tabular-nums {marker.kind === 'breaks'
              ? 'bg-danger/15 text-danger'
              : 'bg-warn/15 text-warn'}"
            title={marker.title}
            data-preview-marker={marker.kind}
          >
            {marker.label}
          </span>
        {/if}
        {#if rail.source === "worktree" && row.entry.isStaged}
          <span class="shrink-0 text-micro text-ok">staged</span>
        {/if}
        {#if churn}
          <span class="shrink-0 font-mono text-micro tabular-nums text-textMuted">{churn}</span>
        {/if}
      </button>
    {/if}
  {/snippet}

  {#if rows.length === 0 && rail.entries.length === 0}
    <EmptyState icon={FileCode} title="No files in this change." compact />
  {:else if rows.length === 0}
    <p class="px-2.5 py-3 text-meta text-textMuted">No file matches the filter.</p>
  {:else if virtualize}
    <VirtualList
      items={rows}
      rowHeight={ROW_HEIGHT}
      overscan={12}
      bind:scrollTop={listScroll}
      scrollCue
      class="min-h-0 flex-1 py-1"
    >
      {#snippet row(item, index)}
        {@render railRow(item, index)}
      {/snippet}
    </VirtualList>
  {:else}
    <div class="relative min-h-0 flex-1">
    <ul bind:this={fileListEl} class="min-h-0 h-full overflow-y-auto gp-scroll py-1">
      {#each rows as row, index (row.key)}
        <li>{@render railRow(row, index)}</li>
      {/each}
    </ul>
    <ScrollCue target={fileListEl} axis="y" />
    </div>
  {/if}
  {/if}

  {#if onResize}
    <!-- Sits on the border, so a 224px column stops being a fixed cost for
         every repository whose paths are longer than 224px. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <!-- Justified: a focusable `separator` IS the ARIA window-splitter
         pattern — it takes focus, reports aria-valuenow/min/max, moves on the
         arrow keys and jumps to its extremes on Home/End. svelte-check
         classifies every separator as non-interactive, which is true only of
         the decorative kind. -->
    <div
      class="absolute inset-y-0 -right-1 w-2 cursor-col-resize {dragging
        ? 'bg-accent/40'
        : 'hover:bg-accent/25'}"
      style="z-index: {LAYERS.STICKY}"
      role="separator"
      aria-label="Resize the file list"
      aria-orientation="vertical"
      aria-valuenow={width}
      aria-valuemin={MIN_WIDTH}
      aria-valuemax={MAX_WIDTH}
      tabindex="0"
      onpointerdown={startResize}
      onkeydown={resizeKey}
    ></div>
  {/if}
</aside>
