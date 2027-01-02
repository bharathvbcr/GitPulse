<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { get } from "svelte/store";
  import { graphStore } from "../stores/graphStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { commitPullRequest, commitPullRequestLine } from "../github/commitPullRequest";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { suspectsQuery, suspectMarks } from "../codeintel/suspectsQuery";
  import { filterStore } from "../stores/filterStore";
  import { themeStore } from "../stores/themeStore";
  import { densityStore } from "../stores/densityStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import { isMacOS } from "../platform";
  import { isSurfaceShortcutVisible } from "../ui/shortcutGuards";
  import { avatarUrlFor, githubAvatarsVersion, requestAuthorAvatars } from "../authors/githubAvatars";
  import { avatarImage, onAvatarImagesLoaded } from "../authors/avatarImages";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import {
    AVATAR_STYLES,
    GRAPH_DENSITY_CONFIGS,
    GraphRenderer,
    primedRowRange,
    themeFromCss,
    type DensityMode,
    type GraphHitKind,
    type GraphTheme,
    type VisualCommitRow,
  } from "../canvas/GraphRenderer";
  import {
    authorCountFor as authorCountIn,
    buildCloseTargets,
    buildRefsByCommit,
    countCommitsByAuthor,
  } from "../graph/graphDecorations";
  import { resolveGraphRowAt } from "../graph/rowLookup";
  import { formatTimestamp } from "../ui/timestampStyle";
  import { acquireGpu2dContext } from "../canvas/gpuContext";
  import { diagnostics } from "../diagnostics/diagnostics";
  import {
    createGraphStaticCache,
    createOffscreenSurface,
  } from "../canvas/graphCache";
  import { paintGraphFrame } from "../canvas/graphComposite";
  import {
    computeCommitRowLayout,
    createTextMeasureCache,
    hitTestCommitRow,
    paintBranchChipOverlay,
    paintCommitRowOverlay,
    paintCommitRowStatic,
    paintCommitSkeletonRow,
    type CommitRowHit,
    type PaintedRowsSummary,
  } from "../canvas/commitRowCanvas";
  import { createFrameScheduler } from "../motion/frameScheduler";
  import { observeResize } from "../dom/observeResize";
  import { watchDevicePixelRatio } from "../dom/devicePixelRatio";
  import { isKeyboardFocus } from "../dom/focusVisibility";
  import { prefersReducedMotion } from "../motion/easing";
  import { INITIAL_GRAPH_PAINT, stepGraphPaint, type GraphPaintState } from "../motion/graphPaint";
  import { nextLoadLimit } from "../stores/graphLimits";
  import {
    resolveCurrentCommitId,
    scrollTopForNewFilter,
    scrollTopForOrderTransition,
    scrollTopForSteppedCommit,
  } from "../graph/currentCommit";
  import {
    applyCommitSelection,
    orderedReplayCommitIds,
    pruneCommitSelection,
    type SelectionModifiers,
  } from "../graph/commitSelection";
  import { normalizeGraphQuery } from "../graph/graphFetchScheduler";
  import {
    clampGraphScrollLeft,
    graphContentBoxStyle,
    graphViewportBoxStyle,
    resolveGraphLayout,
    resolveGraphOverflow,
  } from "../graph/graphLayout";
  import {
    applyGraphGutterWheel,
    canvasPointFromClient,
    graphDragScrollLeft,
    isGraphPanGesture,
    panGraphHorizontally,
    positionGraphTooltip,
    type TooltipPlacement,
  } from "../canvas/graphInteraction";
  import { portal } from "../dom/portal";
  import {
    clampScrollTop,
    computeWindow,
    ensureNonEmptyWindow,
  } from "../dom/virtualWindow";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Loader from "@lucide/svelte/icons/loader";
  import CommitContextMenu from "./CommitContextMenu.svelte";
  import EmptyState from "./EmptyState.svelte";
  import GraphNodeTooltip from "./GraphNodeTooltip.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { loadMergeBranchDialog } from "./lazyLoaders";
  import ScrollCue from "./ScrollCue.svelte";
  import GraphClipNotice from "./GraphClipNotice.svelte";
  import type { MergeRequest } from "../branches/mergeSelection";
  import {
    GRAPH_DRAG_MIME,
    dropTargetKey,
    graphDragState,
    isDraggableBranchRef,
    parseGraphDragPayload,
    serializeGraphDragPayload,
    type GraphBranchPayload,
    type GraphDragPayload,
    type GraphDropAction,
    type GraphDropTarget,
  } from "../graph/graphDragState.svelte";
  import {
    routeBranchMergeDrop,
    routeBranchRebaseDrop,
    routeCommitCherryPickDrop,
  } from "../graph/graphDropActions";

  /** Rows drawn beyond the viewport on each side. */
  const COMMIT_OVERSCAN = 8;
  /** Gap between the graph gutter and the commit row text region (matches `pl-2`). */
  const ROW_LEFT_PADDING = 8;

  let isLoadingMore = $state(false);
  let dropChooser = $state<{
    source: GraphBranchPayload;
    target: GraphDropTarget;
    anchor: { x: number; y: number };
  } | null>(null);
  let mergeRequest = $state<MergeRequest | null>(null);

  function closeDropChooser() {
    dropChooser = null;
  }

  function dispatchRebaseDialog(initialOnto: string) {
    if (typeof window === "undefined") return;
    window.dispatchEvent(new CustomEvent("gitpulse:rebase", { detail: { initialOnto } }));
  }

  function handleGraphDrop(action: GraphDropAction, anchor: { x: number; y: number }) {
    if (action.kind === "branch-onto-branch") {
      dropChooser = { source: action.source, target: action.target, anchor };
      return;
    }
    closeDropChooser();
    void routeCommitCherryPickDrop(action.commit, action.target);
  }

  function chooseDropMerge() {
    const current = dropChooser;
    if (!current) return;
    closeDropChooser();
    void routeBranchMergeDrop(current.source, current.target, {
      openMergeDialog: (req) => {
        mergeRequest = req;
      },
      openRebaseDialog: dispatchRebaseDialog,
    });
  }

  function chooseDropRebase() {
    const current = dropChooser;
    if (!current) return;
    closeDropChooser();
    void routeBranchRebaseDrop(current.source, current.target, {
      openMergeDialog: (req) => {
        mergeRequest = req;
      },
      openRebaseDialog: dispatchRebaseDialog,
    });
  }

  const dropChooserDismissal = $derived({
    anchor: {
      kind: "point" as const,
      x: dropChooser?.anchor.x ?? 0,
      y: dropChooser?.anchor.y ?? 0,
    },
    estimate: { width: 240, height: 112 },
    dismiss: { pointer: "click" as const, escape: "capture" as const },
    menuKeyboard: true,
    onDismiss: closeDropChooser,
  });

  let loadMoreLabel = $derived.by(() => {
    const next = nextLoadLimit($graphStore.maxCommits);
    if (next === null) return "All loaded history shown";
    return `Load older history (${next.toLocaleString()} commits)`;
  });

  async function loadMore() {
    const path = $repoStore.currentPath;
    if (!path || isLoadingMore) return;
    isLoadingMore = true;
    try {
      await graphStore.loadMore(path, $filterStore.searchQuery, $filterStore.selectedBranch);
    } finally {
      isLoadingMore = false;
    }
  }

  let root: HTMLDivElement | null = $state(null);
  let container: HTMLDivElement | null = $state(null);
  let graphViewport: HTMLDivElement | null = $state(null);
  let canvas: HTMLCanvasElement | null = $state(null);
  let scrollTop = $state(0);
  let containerHeight = $state(600);
  let containerWidth = $state(1_200);
  let rootWidth = $state(1_200);

  const renderer = new GraphRenderer(GRAPH_DENSITY_CONFIGS[get(interfaceStore).density]);
  const scheduler = createFrameScheduler();
  const textMeasureCache = createTextMeasureCache();

  // Every store field the canvas, the windowing math or an effect below keys
  // on is read through a strictly-equal derived.
  const uiDensity = $derived($interfaceStore.density);
  const graphWidthMode = $derived($interfaceStore.graphWidthMode);
  const timestampStyle = $derived($interfaceStore.timestampStyle);
  const graphHandle = $derived($graphStore.graphHandle);
  const graphMaxLane = $derived($graphStore.maxLane);
  const graphCrossingEdges = $derived($graphStore.crossingEdges);
  const graphHeadId = $derived($graphStore.headId);
  const graphLoading = $derived($graphStore.isLoading);
  const graphTopoRefinedSeq = $derived($graphStore.topoRefinedSeq);
  const graphTotalRows = $derived($graphStore.totalRows);
  const graphRefs = $derived($graphStore.refs);
  const graphRowWindow = $derived($graphStore.rowWindow);
  const repoTags = $derived($repoStore.tags);

  let rowHeight = $derived(GRAPH_DENSITY_CONFIGS[uiDensity].rowHeight);

  let gpuCtx: CanvasRenderingContext2D | null = null;
  let attachedCanvas: HTMLCanvasElement | null = null;
  let hoveredCommitId: string | null = null;
  let hoveredShaCommitId: string | null = null;
  let copiedShaCommitId = $state<string | null>(null);
  let copiedShaTimer: ReturnType<typeof setTimeout> | null = null;
  let listHasKeyboardFocus = $state(false);
  let activeCursorIndex = $state(-1);
  /** The commit at `activeCursorIndex`; null while that row is not loaded. */
  let activeCursorId: string | null = null;

  let contextMenuOpen = $state(false);
  /**
   * What the row menu is about. Kept when the menu closes: an item closes the
   * menu first and then reads the row it acts on through this.
   */
  let contextMenuState = $state<{
    row: VisualCommitRow;
    anchor: { x: number; y: number };
  } | null>(null);

  let tooltipRow: VisualCommitRow | null = $state(null);
  /** What the pointer landed on; shapes the tooltip's context strip. */
  let tooltipHitKind: GraphHitKind = $state("node");
  /** Connector hits: the merge point the hovered descent lands on. */
  let tooltipMergeTarget: VisualCommitRow | null = $state(null);
  let tooltipSource: "pointer" | "focus" = $state("pointer");
  /** Live-region text announcing the focused commit's graph context. */
  let focusAnnouncement = $state("");
  let tooltipLeft = $state(0);
  let tooltipTop = $state(0);
  let tooltipAnchorX = $state(16);
  let tooltipPlacement: TooltipPlacement = $state("below");
  let tooltipBoxWidth = $state(320);
  let tooltipBoxHeight = $state(190);
  let tooltipPointer: { x: number; y: number } | null = null;
  let paintState: GraphPaintState = { ...INITIAL_GRAPH_PAINT };
  let lastSelectedId: string | null = null;
  let selectionSeen = false;
  let lastFrameTime = 0;

  // Theme is resolved from the stylesheet once per theme change, never inside
  // the per-frame paint path.
  let cachedTheme: GraphTheme | null = null;
  // Cached layout rects: re-read only after scroll/resize/theme flips.
  let containerRect: DOMRect | null = null;
  let rootRect: DOMRect | null = null;
  // Pointer events are coalesced: the latest position wins, one hit test/frame.
  let pendingPointer: { x: number; y: number } | null = null;
  let lastPointer: { x: number; y: number } | null = null;
  // Row-data & decoration versions for the static-layer cache key.
  let rowsVersion = 0;
  let versionedRows: VisualCommitRow[] | null = null;
  let versionedSliceStart = -1;
  let versionedRowWindowSize = -1;
  let decorationsVersion = 0;
  let versionedRefs: unknown = null;
  let versionedSuspects: unknown = null;

  // The payload is the view: every filter term runs in the backend.
  let filteredRows = $derived($graphStore.rows);
  let suspectByCommit = $derived(suspectMarks($suspectsQuery, $currentRepoPath));

  /** Parents a row's stubs point at, so the spoken context can name them. */
  function missingParentsOf(row: VisualCommitRow): string[] {
    return (row.connections ?? []).flatMap((conn, k) => {
      const id = row.parent_ids?.[k];
      return conn?.is_dangling && typeof id === "string" && id.length > 0 ? [id] : [];
    });
  }

  let showAvatars = $derived($interfaceStore.showGraphAvatars);
  let densityMode = $derived<DensityMode>($densityStore);
  let avatarSlot = $derived.by(() => {
    if (!showAvatars) return { gap: 0, radius: 0, width: 0 };
    const style = AVATAR_STYLES[densityMode];
    const gap = densityMode === "spacious" ? 12 : 9;
    return { gap, radius: style.radius, width: gap + style.radius * 2 };
  });

  let laneAreaWidth = $derived(renderer.measureWidth(filteredRows, graphMaxLane));
  let graphLayout = $derived(
    resolveGraphLayout({
      measuredLaneWidth: laneAreaWidth,
      avatarSlotWidth: avatarSlot.width,
      availableWidth: rootWidth,
      widthMode: graphWidthMode,
    }),
  );
  let graphContentWidth = $derived(graphLayout.contentWidth);
  let graphViewportWidth = $derived(graphLayout.viewportWidth);
  let graphScrollLeft = $state(0);
  let graphOverflow = $derived(
    resolveGraphOverflow(graphScrollLeft, graphViewportWidth, graphContentWidth),
  );
  let canvasWidth = $derived(Math.max(1, containerWidth || rootWidth));
  let rowContentX = $derived(graphViewportWidth + ROW_LEFT_PADDING);
  let rowContentWidth = $derived(Math.max(0, canvasWidth - rowContentX));

  let gutterPan: {
    x: number;
    y: number;
    scrollLeft: number;
    moved: boolean;
  } | null = null;
  let suppressGraphClick = false;
  let graphPanning = $state(false);
  /** Centre X of the avatar column; null when the option is off. */
  let avatarCenterX = $derived(
    showAvatars && avatarSlot.width > 0
      ? graphContentWidth - renderer.getConfig().originX - avatarSlot.radius
      : null,
  );

  let authorCommitCounts = $derived(countCommitsByAuthor(filteredRows));
  let closeTargetById = $derived(buildCloseTargets(filteredRows));

  function authorCountFor(row: VisualCommitRow): number | null {
    return authorCountIn(authorCommitCounts, row);
  }

  let refsByCommit = $derived(buildRefsByCommit(graphRefs, repoTags));
  let totalCommits = $derived($graphStore.totalRows || filteredRows.length);
  let sliceStart = $derived($graphStore.sliceStart);

  function rowAt(absIndex: number): VisualCommitRow | null {
    return resolveGraphRowAt(absIndex, filteredRows, sliceStart, graphRowWindow);
  }

  /** One spoken sentence carrying what the tooltip card shows. */
  function composeFocusAnnouncement(row: VisualCommitRow): string {
    const kind = row.is_merge ? "Merge commit" : row.is_root ? "Root commit" : "Commit";
    const parts = [
      `${kind} ${row.id.slice(0, 7)}: ${row.summary || "no commit message"}.`,
      `By ${row.author_name || "unknown"}, ${
        formatTimestamp(row.timestamp, timestampStyle) || "unknown time"
      }.`,
    ];
    if (row.is_mainline) {
      const name = $graphStore.mainlineName?.trim() || "the mainline";
      parts.push(`On ${name}, the first-parent line.`);
    }
    const target = closeTargetById.get(row.id);
    if (target) {
      parts.push(`Merges into ${target.id.slice(0, 7)}: ${target.summary || "no commit message"}.`);
    }
    const missing = missingParentsOf(row);
    if (missing.length > 0) {
      const which =
        missing.length === 1
          ? `Parent ${missing[0].slice(0, 7)} is`
          : `Parent ${missing[0].slice(0, 7)} and ${missing.length - 1} more are`;
      parts.push(
        `${which} outside the loaded history${$graphStore.hasMore ? "; load older history to follow it" : ""}.`,
      );
    }
    const pullRequest = commitPullRequest($currentPullRequests.read, row.id, row.summary);
    if (pullRequest) parts.push(`${commitPullRequestLine(pullRequest).replace(/\.$/, "")}.`);
    const count = authorCountFor(row);
    if (count !== null && count > 0) {
      parts.push(`${count} ${count === 1 ? "commit" : "commits"} by this author in the loaded history.`);
    }
    return parts.join(" ");
  }

  /** Accessible label for the single active-row ARIA option proxy. */
  function composeAccessibleRowLabel(row: VisualCommitRow): string {
    const refs = refsByCommit.get(row.id) ?? [];
    const parts: string[] = [];
    if (row.supernode) {
      parts.push(`+${row.supernode.commit_count} collapsed commits`);
    } else {
      parts.push(row.id.slice(0, 7));
    }
    if (refs.length > 0) {
      parts.push(`refs: ${refs.map((r) => r.name).join(", ")}`);
    }
    const suspect = suspectByCommit.get(row.id) ?? null;
    if (suspect) {
      parts.push(`suspect #${suspect.rank} (${suspect.title})`);
    }
    if (row.collapsed_run) {
      parts.push(`${row.collapsed_run.count} collapsed linear commits, press Right Arrow to expand`);
    }
    parts.push(row.summary || "No commit message");
    if (row.author_name) parts.push(`by ${row.author_name}`);
    const ts = formatTimestamp(row.timestamp, timestampStyle);
    if (ts) parts.push(ts);
    const mergeTarget = closeTargetById.get(row.id);
    if (mergeTarget) {
      parts.push(`Merges into ${mergeTarget.id.slice(0, 7)} — ${mergeTarget.summary || "no commit message"}`);
    }
    if (selectedCommitIds.size > 1 && selectedCommitIds.has(row.id)) {
      parts.push(`multi-selected (${selectedCommitIds.size} commits)`);
    } else if (currentId === row.id) {
      parts.push("selected");
    }
    return parts.join(", ");
  }

  function handleRowFocus(row: VisualCommitRow, absIndex: number, keyboardVisible: boolean) {
    focusAnnouncement = composeFocusAnnouncement(row);
    if (!keyboardVisible || !root || !container) return;
    tooltipSource = "focus";
    tooltipRow = row;
    tooltipHitKind = "node";
    tooltipMergeTarget = closeTargetById.get(row.id) ?? null;
    hoveredCommitId = row.id;
    schedulePaint();
    const rect = getContainerRect();
    if (!rect) return;
    const rowY = absIndex * rowHeight - scrollTop + rowHeight / 2;
    tooltipPointer = { x: rect.left + rowContentX + 24, y: rect.top + rowY };
    placeTooltip(tooltipPointer.x, tooltipPointer.y);
  }

  function handleRowBlur() {
    focusAnnouncement = "";
    listHasKeyboardFocus = false;
    if (tooltipSource !== "focus") return;
    tooltipSource = "pointer";
    tooltipRow = null;
    tooltipMergeTarget = null;
    tooltipPointer = null;
    hoveredCommitId = null;
    schedulePaint();
  }

  let previousFilterShown = $derived(
    $graphStore.error !== null && $graphStore.errorRequest?.refining === true,
  );

  let commitWindow = $derived.by(() => {
    const clamped = clampScrollTop(scrollTop, totalCommits, rowHeight, containerHeight);
    return ensureNonEmptyWindow(
      computeWindow(clamped, containerHeight, totalCommits, rowHeight, COMMIT_OVERSCAN),
      totalCommits,
      rowHeight,
      containerHeight,
    );
  });
  let startIndex = $derived(commitWindow.start);
  let endIndex = $derived(commitWindow.end);

  function avatarImageFor(row: VisualCommitRow): HTMLImageElement | null {
    const url = avatarUrlFor(row.author_email);
    return url === null ? null : avatarImage(url);
  }

  function measureCanvasText(ctx: CanvasRenderingContext2D | null): (font: string, text: string) => number {
    return (font, text) => textMeasureCache.measure(ctx, font, text);
  }

  function layoutForRow(
    ctx: CanvasRenderingContext2D | null,
    row: VisualCommitRow,
    rowY: number,
    theme: GraphTheme,
  ) {
    return computeCommitRowLayout({
      row,
      rowX: rowContentX,
      rowY,
      rowWidth: rowContentWidth,
      rowHeight,
      density: densityMode,
      timestampStyle,
      refs: refsByCommit.get(row.id) ?? [],
      suspect: suspectByCommit.get(row.id) ?? null,
      theme,
      measure: measureCanvasText(ctx),
    });
  }

  function paintStaticRowsRange(
    ctx: CanvasRenderingContext2D,
    fromAbsRow: number,
    toAbsRowExcl: number,
    yOffsetCss: number,
    theme: GraphTheme,
  ): void {
    const total = totalCommits;
    const end = Math.min(total, toAbsRowExcl);
    const measure = measureCanvasText(ctx);
    for (let absIdx = Math.max(0, fromAbsRow); absIdx < end; absIdx++) {
      const rowY = absIdx * rowHeight - yOffsetCss;
      const row = rowAt(absIdx);
      if (!row) {
        paintCommitSkeletonRow(
          ctx,
          absIdx,
          rowContentX,
          rowY,
          rowContentWidth,
          rowHeight,
          densityMode,
          theme,
        );
        continue;
      }
      const layout = computeCommitRowLayout({
        row,
        rowX: rowContentX,
        rowY,
        rowWidth: rowContentWidth,
        rowHeight,
        density: densityMode,
        timestampStyle,
        refs: refsByCommit.get(row.id) ?? [],
        suspect: suspectByCommit.get(row.id) ?? null,
        theme,
        measure,
      });
      paintCommitRowStatic(ctx, {
        row,
        layout,
        density: densityMode,
        theme,
        measure,
        avatarImage: avatarImageFor(row),
      });
    }
  }

  /**
   * Offscreen static layer: graph lanes, gutter avatars, and static commit row
   * strips are tile-rendered once per data/width/density/theme/timestamp/dpr
   * change; scroll frames blit cached strips with zero per-row DOM mounts or
   * text re-measurement.
   */
  const graphCache = createGraphStaticCache(
    (req) => {
      const theme = currentTheme();
      const total = totalCommits;
      const range = primedRowRange(req.firstRow, req.rowCount, total);

      // 1. Paint graph lanes & gutter avatars clipped to `[0, graphViewportWidth)`.
      req.ctx.save();
      req.ctx.beginPath();
      req.ctx.rect(0, 0, graphViewportWidth, req.viewportCssHeight);
      req.ctx.clip();
      const sx = Math.max(0, Math.round(graphScrollLeft));
      if (sx > 0) req.ctx.translate(-sx, 0);
      renderer.render(
        req.ctx,
        filteredRows,
        range.from,
        range.to,
        req.stripTopCss,
        undefined,
        {
          theme,
          viewportHeight: req.viewportCssHeight,
          skipLongConnectors: true,
          showAvatars,
          avatarX: avatarCenterX,
          avatarImageFor,
          crossingEdges: graphCrossingEdges,
          rowOffset: sliceStart,
          totalRows: total,
        },
        null,
      );
      req.ctx.restore();

      // 2. Paint static commit rows (or skeleton bars for rows still loading) across the row area.
      paintStaticRowsRange(req.ctx, req.firstRow, req.firstRow + req.rowCount, req.stripTopCss, theme);
    },
    createOffscreenSurface,
  );

  function currentTheme(): GraphTheme {
    if (!cachedTheme) cachedTheme = themeFromCss(canvas);
    return cachedTheme;
  }

  function currentRowsVersion(): number {
    const rwSize = graphRowWindow?.size ?? 0;
    if (
      filteredRows !== versionedRows ||
      sliceStart !== versionedSliceStart ||
      rwSize !== versionedRowWindowSize
    ) {
      versionedRows = filteredRows;
      versionedSliceStart = sliceStart;
      versionedRowWindowSize = rwSize;
      rowsVersion += 1;
    }
    return rowsVersion;
  }

  function currentDecorationsVersion(): number {
    if (refsByCommit !== versionedRefs || suspectByCommit !== versionedSuspects) {
      versionedRefs = refsByCommit;
      versionedSuspects = suspectByCommit;
      decorationsVersion += 1;
    }
    return decorationsVersion;
  }

  function getContainerRect(): DOMRect | null {
    if (!container) return null;
    if (!containerRect) containerRect = container.getBoundingClientRect();
    return containerRect;
  }

  function ensureContext(): CanvasRenderingContext2D | null {
    if (!canvas) return null;
    if (attachedCanvas !== canvas) {
      attachedCanvas = canvas;
      gpuCtx = acquireGpu2dContext(canvas, currentTheme().background !== null);
    }
    return gpuCtx;
  }

  /**
   * The commit every pane describes: row highlight, canvas ring, header and
   * diff all key on this one id.
   */
  const repoSelectedId = $derived($repoStore.selectedCommitId);
  const graphSelectedId = $derived($graphStore.selectedCommit?.id ?? null);
  let currentId = $derived(
    resolveCurrentCommitId(repoSelectedId, graphSelectedId, filteredRows),
  );
  let selectedCommitIds = $state<ReadonlySet<string>>(new Set());
  let selectionAnchorId = $state<string | null>(null);
  let orderedSelectedCommitIds = $derived(
    selectedCommitIds.size > 1
      ? orderedReplayCommitIds(filteredRows, selectedCommitIds)
      : [],
  );

  function setActiveCursor(absIndex: number) {
    activeCursorIndex = absIndex;
    activeCursorId = rowAt(absIndex)?.id ?? null;
  }

  // The keyboard row is a commit, not a place in the list: new history, a
  // filter and the topological order all move rows under the index, and Enter
  // or the menu would act on another commit. Before the DOM update, so
  // `aria-activedescendant` never names that other commit either.
  let cursorRepoPath: string | null | undefined;
  $effect.pre(() => {
    const path = $currentRepoPath;
    const rows = filteredRows;
    const start = sliceStart;
    void graphRowWindow;
    untrack(() => {
      const switched = cursorRepoPath !== undefined && path !== cursorRepoPath;
      cursorRepoPath = path;
      if (switched) {
        setActiveCursor(-1);
        return;
      }
      if (activeCursorIndex < 0) return;
      const there = rowAt(activeCursorIndex);
      if (there && there.id === activeCursorId) return;
      if (activeCursorId === null) {
        activeCursorId = there?.id ?? null;
        return;
      }
      const local = rows.findIndex((r) => r.id === activeCursorId);
      if (local >= 0) setActiveCursor(start + local);
      // A row that is not loaded may still hold it: only its index is known.
      else if (there) setActiveCursor(-1);
    });
  });

  // Active row for the minimal accessible DOM overlay (`aria-activedescendant`).
  let activeRowAbsIndex = $derived.by(() => {
    if (activeCursorIndex >= 0 && activeCursorIndex < totalCommits) {
      return activeCursorIndex;
    }
    if (currentId) {
      const local = filteredRows.findIndex((r) => r.id === currentId);
      if (local >= 0) return sliceStart + local;
    }
    return totalCommits > 0 ? startIndex : -1;
  });
  let activeRow = $derived(activeRowAbsIndex >= 0 ? rowAt(activeRowAbsIndex) : null);
  let activeMergeTarget = $derived(
    activeRow ? (closeTargetById.get(activeRow.id) ?? null) : null,
  );

  /** The branch chip the keyboard is on, within the active row. */
  let chipCursor = $state<{ commitId: string; key: string } | null>(null);

  /** The active row's branches, "+N" ones included: the keyboard reaches what the strip hides. */
  let activeBranches = $derived(activeRow ? branchesOf(activeRow) : []);
  let activeChip = $derived(
    activeBranches.find(
      (b) => b.commitId === chipCursor?.commitId && branchKey(b) === chipCursor?.key,
    ) ?? null,
  );

  function branchesOf(row: VisualCommitRow): GraphBranchPayload[] {
    return (refsByCommit.get(row.id) ?? []).flatMap((ref) =>
      isDraggableBranchRef(ref)
        ? [{ kind: "branch" as const, name: ref.name, branchKind: ref.kind, commitId: row.id }]
        : [],
    );
  }

  function branchKey(b: GraphBranchPayload): string {
    return dropTargetKey(b.commitId, { name: b.name, kind: b.branchKind });
  }

  function isPicked(b: GraphBranchPayload): boolean {
    const active = graphDragState.payload;
    return active?.kind === "branch" && active.commitId === b.commitId && branchKey(active) === branchKey(b);
  }

  function chipLabel(b: GraphBranchPayload): string {
    if (isPicked(b)) {
      return `Branch ${b.name}, picked. Move to a target branch and press Enter to drop, or Escape to cancel.`;
    }
    if (graphDragState.canDropOn(b)) {
      return `Branch ${b.name}, valid drop target. Press Enter to drop here.`;
    }
    if (graphDragState.isActive) return `Branch ${b.name}, not a drop target.`;
    return `Branch ${b.name}. Press G or Space to pick for merge or rebase.`;
  }

  /** What a press on this row lifts: the branch chip under it, or else the commit. */
  function payloadFor(hit: CommitRowHit): GraphDragPayload | null {
    if (hit.row.supernode) return null;
    const ref = hit.kind === "ref" ? hit.ref : undefined;
    if (ref && isDraggableBranchRef(ref)) {
      return { kind: "branch", name: ref.name, branchKind: ref.kind, commitId: hit.row.id };
    }
    return { kind: "commit", commitId: hit.row.id, summary: hit.row.summary || "" };
  }

  function dropTargetAt(clientX: number, clientY: number): GraphBranchPayload | null {
    const hit = hitRowAt(clientX, clientY);
    const payload = hit ? payloadFor(hit) : null;
    return payload?.kind === "branch" ? payload : null;
  }

  /**
   * The rows are pixels, so the list is the one draggable element and the hit
   * test says what was lifted. In the gutter a press pans the lanes instead.
   */
  function handleTableDragStart(e: DragEvent) {
    const hit = hitRowAt(e.clientX, e.clientY);
    const payload = hit ? payloadFor(hit) : null;
    if (!payload) {
      e.preventDefault();
      return;
    }
    const label = payload.kind === "branch" ? payload.name : payload.commitId.slice(0, 7);
    if (e.dataTransfer) {
      e.dataTransfer.effectAllowed = "copyMove";
      e.dataTransfer.setData(GRAPH_DRAG_MIME, serializeGraphDragPayload(payload));
      e.dataTransfer.setData("text/plain", label);
      // The list itself would be the image: a full pane with no text in it.
      const image = document.createElement("span");
      image.className = "gp-chip font-mono";
      image.dataset.tone = "accent";
      image.style.cssText = "position: fixed; left: 0; top: -100px;";
      image.textContent = label;
      document.body.append(image);
      e.dataTransfer.setDragImage(image, -10, -8);
      setTimeout(() => image.remove(), 0);
    }
    closeDropChooser();
    handleTablePointerLeave();
    graphDragState.startPointerDrag(payload);
  }

  function handleTableDragOver(e: DragEvent) {
    if (!graphDragState.isActive) return;
    const target = dropTargetAt(e.clientX, e.clientY);
    if (!target || !graphDragState.canDropOn(target)) {
      if (graphDragState.hoveredTargetKey !== null) graphDragState.setHoveredTarget(null);
      return;
    }
    e.preventDefault();
    if (e.dataTransfer) {
      e.dataTransfer.dropEffect = graphDragState.payload?.kind === "commit" ? "copy" : "move";
    }
    const key = branchKey(target);
    if (graphDragState.hoveredTargetKey !== key) graphDragState.setHoveredTarget(key);
  }

  function handleTableDragLeave(e: DragEvent) {
    const next = e.relatedTarget;
    if (next instanceof Node && container?.contains(next)) return;
    graphDragState.setHoveredTarget(null);
  }

  function handleTableDrop(e: DragEvent) {
    const target = dropTargetAt(e.clientX, e.clientY);
    if (!target) return;
    const action = graphDragState.resolveDrop(
      target,
      parseGraphDragPayload(e.dataTransfer?.getData(GRAPH_DRAG_MIME)),
    );
    if (!action) return;
    e.preventDefault();
    graphDragState.cancel("complete");
    handleGraphDrop(action, { x: e.clientX, y: e.clientY });
  }

  function handleTableDragEnd() {
    graphDragState.cancel("dragend");
  }

  function setChipCursor(b: GraphBranchPayload | null) {
    chipCursor = b ? { commitId: b.commitId, key: branchKey(b) } : null;
    if (b) focusAnnouncement = chipLabel(b);
    else if (activeRow) focusAnnouncement = composeFocusAnnouncement(activeRow);
    schedulePaint();
  }

  /** Left and Right walk the active row's branch chips; the row itself comes before the first. */
  function stepChip(delta: 1 | -1): boolean {
    const at = activeChip ? activeBranches.indexOf(activeChip) : -1;
    const next = at + delta;
    if (next < -1 || next >= activeBranches.length) return false;
    setChipCursor(next < 0 ? null : activeBranches[next]);
    return true;
  }

  /** Under the chip the keyboard is on, or under the row when the strip hides it. */
  function activeChipAnchor(): { x: number; y: number } {
    const rect = getContainerRect();
    if (!rect || !activeRow) return { x: 0, y: 0 };
    const rowY = activeRowAbsIndex * rowHeight - scrollTop;
    const chip = activeChip;
    const layout = layoutForRow(ensureContext(), activeRow, rowY, currentTheme());
    const box = chip
      ? (layout.chips.find((c) => c.ref?.name === chip.name && c.ref.kind === chip.branchKind)?.rect ??
        layout.hiddenRefsChip?.rect)
      : undefined;
    return {
      x: rect.left + (box ? box.x + box.w / 2 : rowContentX + 32),
      y: rect.top + (box ? box.y + box.h : rowY + rowHeight),
    };
  }

  /** The keyboard's pick and drop. True when the key was spent on it. */
  function handlePickKeydown(e: KeyboardEvent): boolean {
    if (e.metaKey || e.ctrlKey || e.altKey) return false;
    if (e.key === "Escape") {
      if (graphDragState.isActive) graphDragState.cancel("escape");
      else if (activeChip) setChipCursor(null);
      else return false;
      return true;
    }
    if (e.key === "ArrowLeft") return stepChip(-1);
    if (e.key === "ArrowRight") return stepChip(1);
    if (graphDragState.isKeyboardPicking) {
      if (e.key !== "Enter" && e.key !== " ") return false;
      const target = activeChip;
      const action = target ? graphDragState.resolveDrop(target) : null;
      if (!target || !action) {
        graphDragState.announce(
          target
            ? `Cannot drop onto ${target.name}. Choose a different branch or press Escape to cancel.`
            : "No branch here to drop onto. Move to a row with a branch, or press Escape to cancel.",
        );
        return true;
      }
      const anchor = activeChipAnchor();
      graphDragState.cancel("complete");
      graphDragState.announce(`Dropped onto branch ${target.name}.`);
      handleGraphDrop(action, anchor);
      return true;
    }
    const hit = keymapStore.resolve(e, "view:history", isMacOS());
    const picks = (hit?.kind === "action" && hit.action === "git.graph_pick") || (e.key === " " && activeChip !== null);
    if (!picks || !activeRow || activeRow.supernode) return false;
    graphDragState.startKeyboardPick(
      activeChip ?? { kind: "commit", commitId: activeRow.id, summary: activeRow.summary || "" },
    );
    return true;
  }

  function clearMultiSelection() {
    if (selectedCommitIds.size > 0 || selectionAnchorId !== null) {
      selectedCommitIds = new Set();
      selectionAnchorId = null;
    }
  }

  function selectedId(): string | null {
    return currentId;
  }

  function paintLiveRowsOverlay(ctx: CanvasRenderingContext2D, theme: GraphTheme): void {
    const firstVis = Math.max(0, Math.floor(scrollTop / Math.max(1, rowHeight)));
    const lastVis = Math.min(
      totalCommits,
      Math.ceil((scrollTop + containerHeight) / Math.max(1, rowHeight)),
    );

    let paintedRowCount = 0;
    let skeletonRowCount = 0;
    const samples: PaintedRowsSummary["samples"] = [];
    const curSel = selectedId();
    const multiCount = selectedCommitIds.size;
    const hoverId = paintState.displayHoverId;
    const picked = graphDragState.payload;
    const overKey = graphDragState.hoveredTargetKey;

    for (let absIdx = firstVis; absIdx < lastVis; absIdx++) {
      const rowY = absIdx * rowHeight - scrollTop;
      const row = rowAt(absIdx);
      if (!row) {
        skeletonRowCount += 1;
        if (samples.length < 32) {
          samples.push({ index: absIdx, id: null, sha: null, summary: null, skeleton: true });
        }
        continue;
      }

      paintedRowCount += 1;
      if (samples.length < 32) {
        const suspectMark = suspectByCommit.get(row.id) ?? null;
        samples.push({
          index: absIdx,
          id: row.id,
          sha: row.supernode ? `+${row.supernode.commit_count}` : row.id.slice(0, 7),
          summary: row.summary || "No commit message",
          skeleton: false,
          suspect: suspectMark
            ? { label: `suspect #${suspectMark.rank}`, title: suspectMark.title }
            : null,
        });
      }

      const isSelected = curSel === row.id;
      const isMultiSelected = multiCount > 1 && selectedCommitIds.has(row.id);
      const isHovered = hoverId === row.id;
      const isFocused = listHasKeyboardFocus && absIdx === activeRowAbsIndex;
      const isShaHovered = hoveredShaCommitId === row.id;
      const isShaCopied = copiedShaCommitId === row.id;

      if (isSelected || isMultiSelected || isHovered || isFocused || isShaHovered || isShaCopied) {
        const shaW = densityMode === "compact" ? 64 : 80;
        const padX = densityMode === "compact" ? 10 : 12;
        paintCommitRowOverlay(ctx, {
          rowRect: { x: rowContentX, y: rowY, w: rowContentWidth, h: rowHeight },
          shaRect: row.supernode
            ? null
            : { x: rowContentX + padX, y: rowY + 3, w: shaW, h: Math.max(12, rowHeight - 6) },
          theme,
          isSelected,
          isMultiSelected,
          isHovered,
          isFocused,
          isShaHovered,
          isShaCopied,
        });
      }

      const isPickedCommit = picked?.kind === "commit" && picked.commitId === row.id;
      if (isPickedCommit) {
        const rect = { x: rowContentX + 1, y: rowY + 2, w: rowContentWidth - 2, h: rowHeight - 4 };
        paintBranchChipOverlay(ctx, rect, "picked", theme);
      }
      const onChip = isFocused && activeChip !== null;
      if ((picked || onChip) && refsByCommit.has(row.id)) {
        const layout = layoutForRow(ctx, row, rowY, theme);
        const painted = new Set<string>();
        for (const chip of layout.chips) {
          if (!chip.ref || !isDraggableBranchRef(chip.ref)) continue;
          const branch: GraphBranchPayload = {
            kind: "branch",
            name: chip.ref.name,
            branchKind: chip.ref.kind,
            commitId: row.id,
          };
          const key = branchKey(branch);
          painted.add(key);
          const state =
            key === overKey || (onChip && key === chipCursor?.key)
              ? "active"
              : isPicked(branch)
                ? "picked"
                : graphDragState.canDropOn(branch)
                  ? "valid"
                  : null;
          if (state) paintBranchChipOverlay(ctx, chip.rect, state, theme);
        }
        // The keyboard is on a branch the strip folded into "+N".
        if (onChip && layout.hiddenRefsChip && chipCursor && !painted.has(chipCursor.key)) {
          paintBranchChipOverlay(ctx, layout.hiddenRefsChip.rect, "active", theme);
        }
      }
    }

    if (root) {
      const summary: PaintedRowsSummary = {
        startIndex: firstVis,
        endIndex: lastVis,
        paintedRowCount,
        skeletonRowCount,
        emptyRowCount: Math.max(0, lastVis - firstVis - paintedRowCount - skeletonRowCount),
        samples,
      };
      (root as unknown as { __gpCommitTableFrame?: PaintedRowsSummary }).__gpCommitTableFrame =
        summary;
    }
  }

  function paintNow() {
    const ctx = ensureContext();
    if (!ctx || !canvas) return;
    const theme = currentTheme();
    const clampedScroll = clampScrollTop(scrollTop, totalCommits, rowHeight, containerHeight);

    paintGraphFrame(ctx, canvas, renderer, graphCache, {
      rows: filteredRows,
      dataVersion: currentRowsVersion(),
      widthCss: canvasWidth,
      heightCss: containerHeight,
      dpr: window.devicePixelRatio || 1,
      densitySignature: $densityStore,
      theme,
      scrollTop: clampedScroll,
      startIndex,
      endIndex,
      selectedCommitId: selectedId(),
      headCommitId: graphHeadId,
      hoveredCommitId: paintState.displayHoverId,
      hoverStrength: paintState.hoverStrength,
      selectionStrength: paintState.selectionStrength,
      showAvatars,
      avatarX: avatarCenterX,
      avatarImageFor,
      crossingEdges: graphCrossingEdges,
      rowOffset: sliceStart,
      totalRows: totalCommits,
      graphViewportWidth,
      graphScrollLeft,
      timestampStyle,
      decorationsVersion: currentDecorationsVersion(),
      paintStaticRowsBypass: (bypassCtx) => {
        paintStaticRowsRange(bypassCtx, startIndex, endIndex, clampedScroll, theme);
      },
      paintLiveRowOverlay: (overlayCtx) => {
        paintLiveRowsOverlay(overlayCtx, theme);
      },
    });
  }

  function onFrame(now: number) {
    const dt = lastFrameTime ? Math.min(32, now - lastFrameTime) : 16;
    lastFrameTime = now;
    const pointer = pendingPointer;
    pendingPointer = null;
    if (pointer) processPointer(pointer.x, pointer.y);

    const currentSelected = selectedId();
    const selectionReset = selectionSeen && currentSelected !== lastSelectedId;
    selectionSeen = true;
    lastSelectedId = currentSelected;

    const { next, animating } = stepGraphPaint(paintState, {
      hoveredCommitId,
      selectionReset,
      deltaMs: dt,
      reducedMotion: prefersReducedMotion(),
    });
    paintState = next;
    paintNow();
    if (animating) scheduler.schedule(onFrame);
  }

  function schedulePaint() {
    scheduler.schedule(onFrame);
  }

  // Scroll-only path: zero DOM mounts, zero layout reads, only schedules a canvas repaint.
  function handleScroll(e: Event) {
    const target = e.target as HTMLDivElement;
    scrollTop = target.scrollTop;
    containerRect = null;
    if (lastPointer) {
      pendingPointer = lastPointer;
    } else {
      tooltipRow = null;
      tooltipMergeTarget = null;
      hoveredCommitId = null;
      hoveredShaCommitId = null;
    }
    schedulePaint();
  }

  function handleTableWheel(e: WheelEvent) {
    if (!container || !graphViewport) return;
    const rect = getContainerRect();
    if (!rect) return;
    const localX = e.clientX - rect.left;
    if (localX < graphViewportWidth && graphLayout.isHorizontallyScrollable) {
      if (applyGraphGutterWheel(e, graphViewport, container, rowHeight)) {
        e.preventDefault();
      }
    }
  }

  function hitGraphAt(clientX: number, clientY: number) {
    const rect = getContainerRect();
    if (!rect) return null;
    const scrollLeft = graphViewport?.scrollLeft ?? graphScrollLeft;
    const { x, y } = canvasPointFromClient(clientX, clientY, {
      left: rect.left,
      top: rect.top,
      scrollLeft,
    });
    if (clientX - rect.left >= graphViewportWidth) return null;
    return renderer.getGraphHitAtPoint(
      x,
      y,
      filteredRows,
      startIndex,
      endIndex,
      scrollTop,
      showAvatars ? avatarCenterX : null,
      sliceStart,
      graphCrossingEdges,
      totalCommits,
    );
  }

  function hitRowAt(clientX: number, clientY: number): CommitRowHit | null {
    const rect = getContainerRect();
    if (!rect || rowHeight <= 0) return null;
    const x = clientX - rect.left;
    const y = clientY - rect.top;
    if (x < graphViewportWidth || x > canvasWidth || y < 0 || y > containerHeight) return null;
    const absIdx = Math.floor((y + scrollTop) / rowHeight);
    if (absIdx < 0 || absIdx >= totalCommits) return null;
    const row = rowAt(absIdx);
    if (!row) return null;
    const rowY = absIdx * rowHeight - scrollTop;
    const layout = layoutForRow(ensureContext(), row, rowY, currentTheme());
    return hitTestCommitRow(x, y, row, absIdx, layout, timestampStyle);
  }

  function handleGraphScroll() {
    containerRect = null;
    if (graphViewport) graphScrollLeft = graphViewport.scrollLeft;
    if (lastPointer && !gutterPan?.moved) {
      pendingPointer = lastPointer;
    } else if (!gutterPan?.moved) {
      tooltipRow = null;
      tooltipMergeTarget = null;
      hoveredCommitId = null;
    }
    schedulePaint();
  }

  function handleTablePointerDown(e: PointerEvent) {
    if (e.button !== 0 || !graphViewport) return;
    const rect = getContainerRect();
    if (!rect || e.clientX - rect.left >= graphViewportWidth) return;
    if (graphViewport.scrollWidth <= graphViewport.clientWidth + 0.5) return;
    suppressGraphClick = false;
    gutterPan = {
      x: e.clientX,
      y: e.clientY,
      scrollLeft: graphViewport.scrollLeft,
      moved: false,
    };
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
  }

  function handleTablePointerUp() {
    if (gutterPan?.moved) suppressGraphClick = true;
    gutterPan = null;
    graphPanning = false;
  }

  async function copyRowSha(row: VisualCommitRow) {
    if (!(await copyText(row.id))) {
      toastStore.error("Couldn't copy the commit SHA.");
      return;
    }
    copiedShaCommitId = row.id;
    toastStore.info(`Copied SHA ${row.id.slice(0, 7)}`, undefined, 2000);
    if (copiedShaTimer) clearTimeout(copiedShaTimer);
    copiedShaTimer = setTimeout(() => {
      copiedShaCommitId = null;
      schedulePaint();
    }, 1500);
    schedulePaint();
  }

  function activateRow(row: VisualCommitRow, modifiers?: SelectionModifiers) {
    if (row.supernode) {
      const path = $repoStore.currentPath;
      if (!path) return;
      void graphStore.expandSpan(
        path,
        row.supernode.span_id,
        $filterStore.searchQuery,
        $filterStore.selectedBranch,
      );
      return;
    }
    const next = applyCommitSelection(
      { selectedIds: selectedCommitIds, anchorId: selectionAnchorId },
      filteredRows,
      row.id,
      modifiers,
      currentId,
    );
    selectedCommitIds = next.selectedIds;
    selectionAnchorId = next.anchorId;
    repoStore.selectHistoryCommit(row.id);
  }

  function handleTableClick(e: MouseEvent) {
    if (suppressGraphClick) {
      suppressGraphClick = false;
      return;
    }
    const rect = getContainerRect();
    if (!rect) return;
    const localX = e.clientX - rect.left;
    const modifiers: SelectionModifiers = {
      shiftKey: e.shiftKey,
      metaKey: e.metaKey,
      ctrlKey: e.ctrlKey,
    };

    if (localX < graphViewportWidth) {
      const hit = hitGraphAt(e.clientX, e.clientY);
      if (hit) {
        const localIdx = filteredRows.findIndex((r) => r.id === hit.row.id);
        if (localIdx >= 0) setActiveCursor(sliceStart + localIdx);
        activateRow(hit.row, modifiers);
      }
      return;
    }

    const rowHit = hitRowAt(e.clientX, e.clientY);
    if (!rowHit) return;
    setActiveCursor(rowHit.rowIndex);
    chipCursor = null;

    if (rowHit.kind === "sha") {
      void copyRowSha(rowHit.row);
      return;
    }
    if (rowHit.kind === "collapsed-run" && rowHit.row.collapsed_run) {
      const path = $repoStore.currentPath;
      if (path) void graphStore.expandLinearRun(path, rowHit.row.collapsed_run.start_id);
      return;
    }
    activateRow(rowHit.row, modifiers);
  }

  function handleTableContextMenu(e: MouseEvent) {
    const rect = getContainerRect();
    if (!rect) return;
    const y = e.clientY - rect.top;
    const absIdx = Math.floor((y + scrollTop) / Math.max(1, rowHeight));
    const row = rowAt(absIdx);
    if (!row) return;
    e.preventDefault();
    e.stopPropagation();
    tooltipRow = null;
    tooltipMergeTarget = null;
    tooltipPointer = null;
    setActiveCursor(absIdx);
    contextMenuState = { row, anchor: { x: e.clientX, y: e.clientY } };
    contextMenuOpen = true;
  }

  function handleTablePointerMove(e: PointerEvent) {
    lastPointer = { x: e.clientX, y: e.clientY };
    if (gutterPan && graphViewport && (e.buttons & 1) !== 0) {
      if (
        !gutterPan.moved &&
        isGraphPanGesture(gutterPan.x, gutterPan.y, e.clientX, e.clientY)
      ) {
        gutterPan.moved = true;
        graphPanning = true;
        tooltipRow = null;
        tooltipMergeTarget = null;
        hoveredCommitId = null;
        hoveredShaCommitId = null;
      }
      if (gutterPan.moved) {
        const next = graphDragScrollLeft(
          gutterPan.scrollLeft,
          gutterPan.x,
          e.clientX,
        );
        panGraphHorizontally(graphViewport, next - graphViewport.scrollLeft);
        return;
      }
    }
    pendingPointer = lastPointer;
    schedulePaint();
  }

  /** What the painted text under the pointer cuts short or leaves out, as the browser's own tip. */
  function setNativeTitle(title: string) {
    if (container && container.title !== title) container.title = title;
  }

  function processPointer(x: number, y: number) {
    const rect = getContainerRect();
    if (!rect || !root) return;
    const localX = x - rect.left;

    if (localX < graphViewportWidth) {
      setNativeTitle("");
      hoveredShaCommitId = null;
      const hit = hitGraphAt(x, y);
      if (!hit) {
        if (container) container.style.cursor = "default";
        if (tooltipSource === "focus") return;
        hoveredCommitId = null;
        tooltipRow = null;
        tooltipMergeTarget = null;
        tooltipPointer = null;
        return;
      }
      if (container) container.style.cursor = "pointer";
      tooltipSource = "pointer";
      hoveredCommitId = hit.row.id;
      tooltipPointer = { x, y };
      tooltipRow = hit.row;
      tooltipHitKind = hit.kind;
      tooltipMergeTarget = hit.connectorTarget;
      placeTooltip(x, y);
      return;
    }

    const rowHit = hitRowAt(x, y);
    if (!rowHit) {
      setNativeTitle("");
      if (container) container.style.cursor = "default";
      hoveredShaCommitId = null;
      if (tooltipSource === "focus") return;
      hoveredCommitId = null;
      tooltipRow = null;
      tooltipMergeTarget = null;
      tooltipPointer = null;
      return;
    }

    if (container) container.style.cursor = "pointer";
    hoveredCommitId = rowHit.row.id;
    hoveredShaCommitId = rowHit.kind === "sha" ? rowHit.row.id : null;

    // The commit card names the refs and the author; the rest has only its title.
    const named = ["ref", "hidden-refs", "avatar", "supernode"].includes(rowHit.kind);
    setNativeTitle(named ? "" : (rowHit.title ?? ""));

    // Show the rich commit tooltip when hovering interactive badges, avatars, or refs.
    if (
      rowHit.kind === "ref" ||
      rowHit.kind === "hidden-refs" ||
      rowHit.kind === "suspect" ||
      rowHit.kind === "avatar" ||
      rowHit.kind === "supernode"
    ) {
      tooltipSource = "pointer";
      tooltipPointer = { x, y };
      tooltipRow = rowHit.row;
      tooltipHitKind = rowHit.kind === "avatar" ? "avatar" : "node";
      tooltipMergeTarget = closeTargetById.get(rowHit.row.id) ?? null;
      placeTooltip(x, y);
    } else if (tooltipSource !== "focus") {
      tooltipRow = null;
      tooltipMergeTarget = null;
      tooltipPointer = null;
    }
  }

  function placeTooltip(pointerX: number, pointerY: number) {
    if (!root) return;
    if (!rootRect) rootRect = root.getBoundingClientRect();
    const position = positionGraphTooltip(
      pointerX - rootRect.left,
      pointerY - rootRect.top,
      root.clientWidth,
      root.clientHeight,
      Math.max(32, tooltipBoxWidth),
      Math.max(32, tooltipBoxHeight),
    );
    tooltipLeft = position.left + rootRect.left;
    tooltipTop = position.top + rootRect.top;
    tooltipAnchorX = position.anchorX;
    tooltipPlacement = position.placement;
  }

  $effect(() => {
    void tooltipBoxWidth;
    void tooltipBoxHeight;
    const pointer = tooltipPointer;
    if (tooltipRow && pointer) placeTooltip(pointer.x, pointer.y);
  });

  function handleTablePointerLeave() {
    if (gutterPan?.moved) return;
    if (container) container.style.cursor = "default";
    setNativeTitle("");
    pendingPointer = null;
    lastPointer = null;
    hoveredShaCommitId = null;
    if (tooltipSource === "focus") return;
    if (hoveredCommitId !== null) {
      hoveredCommitId = null;
      schedulePaint();
    }
    tooltipRow = null;
    tooltipMergeTarget = null;
  }

  function handleListboxFocus(e: FocusEvent) {
    const el = e.currentTarget;
    if (!(el instanceof HTMLElement)) return;
    const keyboardVisible = isKeyboardFocus(el);
    listHasKeyboardFocus = keyboardVisible;
    if (activeCursorIndex < 0 && totalCommits > 0) {
      const curLocal = currentId ? filteredRows.findIndex((r) => r.id === currentId) : -1;
      setActiveCursor(curLocal >= 0 ? sliceStart + curLocal : startIndex);
    }
    const row = activeCursorIndex >= 0 ? rowAt(activeCursorIndex) : null;
    if (row) handleRowFocus(row, activeCursorIndex, keyboardVisible);
    schedulePaint();
  }

  function handleListboxBlur() {
    handleRowBlur();
    schedulePaint();
  }

  function moveActiveCursor(nextAbsIndex: number, keyboardVisible = true): boolean {
    if (totalCommits === 0) return false;
    const clamped = Math.max(0, Math.min(totalCommits - 1, nextAbsIndex));
    setActiveCursor(clamped);
    if (container) {
      const targetTop = clamped * rowHeight;
      if (targetTop < container.scrollTop) {
        container.scrollTop = targetTop;
      } else if (targetTop + rowHeight > container.scrollTop + containerHeight) {
        container.scrollTop = Math.max(0, targetTop + rowHeight - containerHeight);
      }
    }
    const row = rowAt(clamped);
    if (row) handleRowFocus(row, clamped, keyboardVisible);
    // With something picked, a row is a stop on the way to a branch it can land on.
    const target =
      row && graphDragState.isKeyboardPicking
        ? branchesOf(row).find((b) => graphDragState.canDropOn(b))
        : undefined;
    setChipCursor(target ?? null);
    return true;
  }

  function handleListboxKeydown(e: KeyboardEvent) {
    // "Load older history" and "Clear filters" sit in the scroll box: their keys
    // are theirs, and a prevented Enter would never press them.
    if (e.target !== e.currentTarget) return;
    if (handlePickKeydown(e)) {
      e.preventDefault();
      return;
    }
    if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
      const row = activeRow;
      const rect = getContainerRect();
      if (row && rect) {
        e.preventDefault();
        const rowY = activeRowAbsIndex * rowHeight - scrollTop + rowHeight;
        contextMenuState = {
          row,
          anchor: { x: rect.left + rowContentX + 32, y: rect.top + rowY },
        };
        contextMenuOpen = true;
      }
      return;
    }
    if (e.key === "Escape") {
      if (contextMenuOpen) {
        contextMenuOpen = false;
        e.preventDefault();
        return;
      }
      if (selectedCommitIds.size > 1) {
        clearMultiSelection();
        e.preventDefault();
        return;
      }
      handleRowBlur();
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveActiveCursor((activeRowAbsIndex < 0 ? 0 : activeRowAbsIndex) + 1, true);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      moveActiveCursor((activeRowAbsIndex <= 0 ? 0 : activeRowAbsIndex - 1), true);
      return;
    }
    if (e.key === "Home") {
      e.preventDefault();
      moveActiveCursor(0, true);
      return;
    }
    if (e.key === "End") {
      e.preventDefault();
      moveActiveCursor(totalCommits - 1, true);
      return;
    }
    if (e.key === "ArrowRight" && activeRow?.collapsed_run) {
      // The pointer's "+N linear" pill, for the keyboard.
      e.preventDefault();
      const path = $repoStore.currentPath;
      if (path) void graphStore.expandLinearRun(path, activeRow.collapsed_run.start_id);
      return;
    }
    if (e.key === "PageDown" || e.key === "PageUp") {
      e.preventDefault();
      const page = Math.max(1, Math.floor(containerHeight / Math.max(1, rowHeight)) - 1);
      const base = activeRowAbsIndex < 0 ? 0 : activeRowAbsIndex;
      moveActiveCursor(e.key === "PageDown" ? base + page : base - page, true);
      return;
    }
    if (e.key === "Enter" || e.key === " ") {
      const row = activeRow;
      if (!row) return;
      e.preventDefault();
      activateRow(row, {
        shiftKey: e.shiftKey,
        metaKey: e.metaKey,
        ctrlKey: e.ctrlKey,
      });
    }
  }

  $effect(() => {
    graphViewportWidth;
    graphContentWidth;
    const viewport = graphViewport;
    if (!viewport) return;
    untrack(() => {
      const next = clampGraphScrollLeft(
        viewport.scrollLeft,
        graphViewportWidth,
        graphContentWidth,
      );
      if (viewport.scrollLeft !== next) viewport.scrollLeft = next;
      if (graphScrollLeft !== next) graphScrollLeft = next;
    });
  });

  const selectedCommitId = $derived($repoStore.selectedCommitId);
  $effect(() => {
    const handle = graphHandle;
    const path = $currentRepoPath;
    void filteredRows;
    void graphLoading;
    if (!handle || !path) return;
    const count = Math.max(1, endIndex - startIndex);
    void graphStore.requestViewportRange(startIndex, count, path);
  });

  // Split effects: none of these track `scrollTop`, `startIndex`, or `endIndex`,
  // so scroll frames only run `handleScroll -> schedulePaint()`.

  // 1. Density & geometry changes.
  $effect(() => {
    $densityStore;
    uiDensity;
    showAvatars;
    graphWidthMode;
    graphContentWidth;
    graphViewportWidth;
    containerHeight;
    containerWidth;
    renderer.setGlobalDensity(uiDensity);
    containerRect = null;
    rootRect = null;
    schedulePaint();
  });

  // 2. Data / slice / rowWindow updates & tooltip staleness check.
  $effect(() => {
    filteredRows;
    sliceStart;
    graphRowWindow;
    graphCrossingEdges;
    const rowExists = (row: VisualCommitRow | null) =>
      row === null ||
      filteredRows.some((r) => r.id === row.id) ||
      Array.from(graphRowWindow.values()).some((r) => r.id === row.id);
    if (!rowExists(tooltipRow) || !rowExists(tooltipMergeTarget)) {
      untrack(() => {
        tooltipRow = null;
        tooltipMergeTarget = null;
        hoveredCommitId = null;
      });
    }
    schedulePaint();
  });

  // 3. Selection, HEAD, timestamp style, and chip decorations.
  $effect(() => {
    selectedCommitId;
    currentId;
    graphSelectedId;
    graphHeadId;
    selectedCommitIds;
    timestampStyle;
    refsByCommit;
    suspectByCommit;
    graphDragState.payload;
    graphDragState.hoveredTargetKey;
    schedulePaint();
  });

  function stepCommitSelection(delta: 1 | -1): boolean {
    if (filteredRows.length === 0) return false;
    const activeId = selectedCommitId ?? graphSelectedId;
    const currentIndex = activeId ? filteredRows.findIndex((r) => r.id === activeId) : -1;
    const nextIndex =
      currentIndex === -1
        ? delta > 0
          ? 0
          : filteredRows.length - 1
        : Math.max(0, Math.min(filteredRows.length - 1, currentIndex + delta));
    const nextRow = filteredRows[nextIndex];
    if (!nextRow) return false;
    clearMultiSelection();
    setActiveCursor(sliceStart + nextIndex);
    repoStore.selectHistoryCommit(nextRow.id);
    if (container) {
      const nextScrollTop = scrollTopForSteppedCommit({
        sliceStart,
        nextIndex,
        rowHeight,
        scrollTop: container.scrollTop,
        containerHeight,
      });
      if (nextScrollTop !== null) {
        container.scrollTop = nextScrollTop;
      }
    }
    return true;
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      if (rawEvent.defaultPrevented || !isSurfaceShortcutVisible(container)) return;
      const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
      if (action === "git.graph_next" && stepCommitSelection(1)) {
        rawEvent.preventDefault();
      } else if (action === "git.graph_prev" && stepCommitSelection(-1)) {
        rawEvent.preventDefault();
      }
    };
    const onKeydown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !isSurfaceShortcutVisible(container)) return;
      const macos = isMacOS();
      if (keymapStore.getState().leaderActive || keymapStore.isLeaderTrigger(event, macos)) return;
      const target = event.target as HTMLElement | null;
      const tag = target?.tagName;
      if (target?.isContentEditable || tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
      if (event.key === "Escape" && graphDragState.isActive) {
        graphDragState.cancel("escape");
        event.preventDefault();
        return;
      }
      if (event.key === "Escape" && dropChooser) {
        closeDropChooser();
        event.preventDefault();
        return;
      }
      if (event.key === "Escape" && selectedCommitIds.size > 1) {
        clearMultiSelection();
        event.preventDefault();
        return;
      }
      const hit = keymapStore.resolve(event, "view:history", macos);
      if (hit?.kind === "action") {
        if (hit.action === "git.graph_next" && stepCommitSelection(1)) {
          event.preventDefault();
        } else if (hit.action === "git.graph_prev" && stepCommitSelection(-1)) {
          event.preventDefault();
        }
      }
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    window.addEventListener("keydown", onKeydown);
    return () => {
      window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
      window.removeEventListener("keydown", onKeydown);
    };
  });

  const listFilterSignature = $derived(
    `${normalizeGraphQuery($filterStore.searchQuery)}\u0000${$filterStore.selectedBranch ?? ""}`,
  );
  let landedPath: string | null | undefined;
  let landedRows: readonly VisualCommitRow[] | null = null;
  let landedSignature = "";
  let wasLoading = false;
  let lastTopoRefinedSeq = 0;
  $effect(() => {
    const rows = filteredRows;
    const loading = graphLoading;
    const path = $currentRepoPath;
    const signature = listFilterSignature;
    const refinedSeq = graphTopoRefinedSeq;
    const totalRows = graphTotalRows;
    untrack(() => {
      const fellIdle = wasLoading && !loading;
      wasLoading = loading;
      if (landedPath === undefined || path !== landedPath) {
        landedPath = path;
        landedRows = rows;
        landedSignature = signature;
        lastTopoRefinedSeq = refinedSeq;
        return;
      }
      if (loading) return;
      const prevRows = landedRows;
      // A landing is new rows, or a load that finished with identical rows
      // (the signature check keeps the array when nothing changed).
      const landed = rows !== landedRows || fellIdle;
      landedRows = rows;
      if (refinedSeq !== lastTopoRefinedSeq) {
        lastTopoRefinedSeq = refinedSeq;
        if (signature === landedSignature && prevRows !== null && prevRows.length > 0) {
          const next = scrollTopForOrderTransition({
            prevRows,
            nextRows: rows,
            anchorId: currentId,
            prevScrollTop: scrollTop,
            rowHeight,
            viewportHeight: containerHeight,
            totalRows,
          });
          if (container) container.scrollTop = next;
          scrollTop = next;
          return;
        }
      }
      if (!landed || signature === landedSignature) return;
      landedSignature = signature;
      const next = scrollTopForNewFilter({
        rows,
        currentId,
        rowHeight,
        viewportHeight: containerHeight,
      });
      if (container) container.scrollTop = next;
      scrollTop = next;
    });
  });

  // Theme changes are rare; drop everything keyed to the old palette.
  const graphAccent = $derived($interfaceStore.accent);
  const graphCustomAccent = $derived($interfaceStore.customAccent);
  const graphCustomTheme = $derived($interfaceStore.customTheme);
  const graphCustomThemeByAppearance = $derived($interfaceStore.customThemeByAppearance);
  $effect(() => {
    $themeStore;
    graphAccent;
    graphCustomAccent;
    graphCustomTheme;
    graphCustomThemeByAppearance;
    cachedTheme = null;
    containerRect = null;
    rootRect = null;
    textMeasureCache.clear();
    graphCache.invalidate();
    schedulePaint();
  });

  const showGithubAvatars = $derived($interfaceStore.showGithubAvatars);
  $effect(() => {
    $githubAvatarsVersion;
    showGithubAvatars;
    graphCache.invalidate();
    schedulePaint();
  });

  let selectionRepoPath: string | null | undefined;
  let selectionFilterSignature = "";
  $effect(() => {
    const path = $currentRepoPath;
    const signature = listFilterSignature;
    const rows = filteredRows;
    untrack(() => {
      if (
        selectionRepoPath !== undefined &&
        (path !== selectionRepoPath || signature !== selectionFilterSignature)
      ) {
        clearMultiSelection();
        if (path !== selectionRepoPath) {
          graphDragState.cancel("repo-switch");
          dropChooser = null;
          mergeRequest = null;
        }
      }
      selectionRepoPath = path;
      selectionFilterSignature = signature;
      if (selectedCommitIds.size > 0 || selectionAnchorId !== null) {
        const pruned = pruneCommitSelection(
          { selectedIds: selectedCommitIds, anchorId: selectionAnchorId },
          rows,
        );
        if (
          pruned.selectedIds !== selectedCommitIds ||
          pruned.anchorId !== selectionAnchorId
        ) {
          selectedCommitIds = pruned.selectedIds;
          selectionAnchorId = pruned.anchorId;
        }
      }
    });
  });

  $effect(() => {
    const rows = filteredRows;
    const path = $currentRepoPath;
    if (!showGithubAvatars || !path || rows.length === 0) return;
    const timer = setTimeout(() => void requestAuthorAvatars(path, rows), 400);
    return () => clearTimeout(timer);
  });

  onMount(() => {
    const stopAvatarImages = onAvatarImagesLoaded(() => {
      graphCache.invalidate();
      schedulePaint();
    });
    const stopResize = observeResize(
      [container, root].filter((el): el is HTMLDivElement => el != null),
      (entries) => {
        for (const entry of entries) {
          if (entry.target === container) {
            containerHeight = entry.contentRect.height || 0;
            containerWidth = entry.contentRect.width || 0;
          }
          if (entry.target === root) rootWidth = entry.contentRect.width || 0;
        }
        containerRect = null;
        rootRect = null;
      },
    );
    if (root) rootWidth = root.clientWidth || 0;
    if (container) {
      containerWidth = container.clientWidth || rootWidth;
      containerHeight = container.clientHeight || 600;
    }

    const detachDpr = watchDevicePixelRatio(() => {
      textMeasureCache.clear();
      graphCache.invalidate();
      schedulePaint();
    });

    const onContextLost = (event: Event) => {
      event.preventDefault();
      gpuCtx = null;
      attachedCanvas = null;
      containerRect = null;
      rootRect = null;
      graphCache.invalidate();
      schedulePaint();
      diagnostics.warn("canvas", "2D context lost; re-acquiring on next paint");
    };
    const onContextRestored = () => {
      graphCache.invalidate();
      schedulePaint();
      diagnostics.warn("canvas", "2D context restored");
    };
    canvas?.addEventListener("contextlost", onContextLost);
    canvas?.addEventListener("contextrestored", onContextRestored);

    schedulePaint();

    const onWindowBlur = () => {
      if (graphDragState.isActive) {
        graphDragState.cancel("blur");
      }
      if (dropChooser) {
        dropChooser = null;
      }
    };
    window.addEventListener("blur", onWindowBlur);

    return () => {
      window.removeEventListener("blur", onWindowBlur);
      graphDragState.cancel("blur");
      if (copiedShaTimer) clearTimeout(copiedShaTimer);
      detachDpr();
      canvas?.removeEventListener("contextlost", onContextLost);
      canvas?.removeEventListener("contextrestored", onContextRestored);
      stopResize();
      stopAvatarImages();
      scheduler.cancel();
      graphCache.dispose();
      textMeasureCache.clear();
    };
  });
</script>

<div
  bind:this={root}
  class="flex-1 flex overflow-hidden relative bg-background"
  data-canvas-commit-table="true"
  data-commit-row-dom-count="0"
>
  {#if $graphStore.isLoading}
    <div
      class="absolute top-0 inset-x-0 h-0.5 overflow-hidden"
      style="z-index: {LAYERS.STICKY};"
      role="status"
      aria-label="Loading commits"
    >
      <div class="h-full w-1/3 bg-accent gp-indeterminate"></div>
    </div>
  {/if}
  {#if $graphStore.error && !$graphStore.isLoading}
    <div
      class="gp-notice absolute top-1 left-1/2 max-w-[90%] -translate-x-1/2 flex-col gap-0.5 text-meta shadow-pop"
      data-tone="danger"
      style="z-index: {LAYERS.STICKY};"
      role="alert"
    >
      <div class="flex w-full min-w-0 items-center gap-2">
        <span class="truncate" title={$graphStore.error}>Couldn't load commits. {$graphStore.error}</span>
        <button
          class="gp-btn shrink-0"
          data-size="sm"
          onclick={() => {
            const path = $repoStore.currentPath;
            if (!path) return;
            const limit = $graphStore.errorRequest?.limit;
            void graphStore.loadGraph(
              path,
              $filterStore.searchQuery,
              $filterStore.selectedBranch,
              limit === undefined ? {} : { forceLimit: limit },
            );
          }}
        >
          Try again
        </button>
      </div>
      {#if previousFilterShown}
        <span class="text-textMuted">
          Showing the previous filter's results — the new filter failed to load.
        </span>
      {/if}
    </div>
  {/if}

  <!-- Unified full-width 2D canvas: paints graph lanes, gutter avatars, badges,
       ref chips, summaries, authors, timestamps, and skeleton placeholders in
       lockstep with scrollTop. -->
  <canvas
    bind:this={canvas}
    class="gp-gpu pointer-events-none absolute left-0 top-0 block {previousFilterShown ? 'opacity-60' : ''}"
    style="width: {canvasWidth}px; height: {containerHeight}px;"
    aria-hidden="true"
  ></canvas>

  <!-- Vertical scroll container + minimal ARIA listbox overlay. Zero CommitRow
       DOM nodes are mounted during scroll. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- Justified: ARIA listbox pattern with aria-activedescendant; keyboard
       navigation is handled directly on the listbox container. -->
  <div
    bind:this={container}
    onscroll={handleScroll}
    onwheel={handleTableWheel}
    onclick={handleTableClick}
    oncontextmenu={handleTableContextMenu}
    onpointerdown={handleTablePointerDown}
    onpointermove={handleTablePointerMove}
    onpointerup={handleTablePointerUp}
    onpointercancel={handleTablePointerUp}
    onpointerleave={handleTablePointerLeave}
    draggable="true"
    ondragstart={handleTableDragStart}
    ondragover={handleTableDragOver}
    ondragleave={handleTableDragLeave}
    ondrop={handleTableDrop}
    ondragend={handleTableDragEnd}
    onkeydown={handleListboxKeydown}
    onfocus={handleListboxFocus}
    onblur={handleListboxBlur}
    role="listbox"
    tabindex="0"
    aria-label="Commit history"
    aria-describedby="commit-graph-keys"
    aria-multiselectable="true"
    aria-activedescendant={activeRow ? `commit-row-${activeRow.id}` : undefined}
    aria-busy={$graphStore.isLoading}
    class="flex-1 overflow-y-auto overflow-x-hidden relative gp-scroll outline-hidden focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent/60 {graphPanning ? 'cursor-grabbing' : ''}"
  >
    <div style="height: {totalCommits * rowHeight}px; width: 100%; position: relative;">
      {#if activeRow}
        <div
          id="commit-row-{activeRow.id}"
          role="option"
          tabindex="-1"
          aria-selected={currentId === activeRow.id || selectedCommitIds.has(activeRow.id)}
          aria-label={composeAccessibleRowLabel(activeRow)}
          data-active-commit-row
          data-commit-id={activeRow.id}
          data-drag-picked={graphDragState.payload?.commitId === activeRow.id ? "true" : undefined}
          data-active-branch={activeChip?.name}
          data-multi-selected={selectedCommitIds.size > 1 && selectedCommitIds.has(activeRow.id) ? "true" : undefined}
          class="sr-only"
          style="position: absolute; top: {activeRowAbsIndex * rowHeight}px; left: 0; height: {rowHeight}px; width: 1px;"
        >
          {activeRow.id.slice(0, 7)} {activeRow.summary || "No commit message"}
          {#if activeMergeTarget}
            Merges into {activeMergeTarget.id.slice(0, 7)} — {activeMergeTarget.summary || "no commit message"}
          {/if}
        </div>
      {/if}
    </div>
    {#if totalCommits === 0 && !$graphStore.isLoading && !$graphStore.error}
      <div class="absolute inset-0 flex items-center justify-center pointer-events-none">
        {#if $filterStore.searchQuery.trim() === "" && !$filterStore.selectedBranch}
          <EmptyState icon={GitCommit} title="No commits yet" hint="This repository has no commits. Make one and it shows up here." compact />
        {:else}
          <div class="pointer-events-auto">
            <EmptyState
              icon={GitCommit}
              title="No commits match the filters"
              hint="Clear the search or the branch filter to see the full history."
              compact
              action={{ label: "Clear filters", onClick: () => filterStore.clear(), variant: "secondary" }}
            />
          </div>
        {/if}
      </div>
    {/if}
    {#if $graphStore.hasMore}
      <div class="flex justify-center py-2">
        <button
          onclick={loadMore}
          disabled={isLoadingMore || nextLoadLimit($graphStore.maxCommits) === null}
          class="gp-btn"
          data-size="sm"
        >
          {#if isLoadingMore}
            <Loader size={12} class="animate-spin" />Loading older history…
          {:else}
            {loadMoreLabel}
          {/if}
        </button>
      </div>
    {/if}
  </div>

  <!-- Horizontal overflow scrollbar & cues for wide branch topologies. -->
  <div
    class="pointer-events-none absolute left-0 bottom-0 flex min-w-0 shrink-0 flex-col"
    style={graphViewportBoxStyle(graphViewportWidth)}
  >
    <div
      bind:this={graphViewport}
      class="pointer-events-auto overflow-x-auto overflow-y-hidden gp-graph-hscroll"
      style="height: {graphLayout.isHorizontallyScrollable ? 12 : 0}px;"
      onscroll={handleGraphScroll}
      role="presentation"
    >
      <div style={graphContentBoxStyle(graphContentWidth)}></div>
    </div>
    <ScrollCue target={graphViewport} axis="x" hint={graphOverflow} />
    <GraphClipNotice
      clippedWidth={graphLayout.clippedWidth}
      laneWidth={renderer.getConfig().laneWidth}
    />
  </div>

  {#if contextMenuOpen && contextMenuState}
    <CommitContextMenu
      row={contextMenuState.row}
      anchor={contextMenuState.anchor}
      batchReplayCommitIds={selectedCommitIds.size > 1 && selectedCommitIds.has(contextMenuState.row.id) ? orderedSelectedCommitIds : []}
      onClose={() => (contextMenuOpen = false)}
      onCopySha={copyRowSha}
    />
  {/if}

  {#if tooltipRow}
    <div
      use:portal={"body"}
      bind:clientWidth={tooltipBoxWidth}
      bind:clientHeight={tooltipBoxHeight}
      aria-hidden={tooltipSource === "focus" ? undefined : true}
      class="pointer-events-none fixed left-0 top-0 w-80 max-w-[calc(100vw-1rem)]"
      style="transform: translate3d({tooltipLeft}px, {tooltipTop}px, 0); z-index: {LAYERS.TOOLTIP};"
    >
      <GraphNodeTooltip
        row={tooltipRow}
        refs={refsByCommit.get(tooltipRow.id) ?? []}
        placement={tooltipPlacement}
        caretX={tooltipAnchorX}
        hitKind={tooltipHitKind}
        mergeTarget={tooltipMergeTarget ?? closeTargetById.get(tooltipRow.id) ?? null}
        authorCommitCount={authorCountFor(tooltipRow)}
        mainlineName={$graphStore.mainlineName}
        hasMore={$graphStore.hasMore}
        pullRequest={commitPullRequest($currentPullRequests.read, tooltipRow.id, tooltipRow.summary)}
      />
    </div>
  {/if}

  <div class="sr-only" role="status" aria-live="polite">{focusAnnouncement}</div>
  <p class="sr-only" id="commit-graph-keys">
    Press G to pick the commit. Left and Right move through its branches, where G or Space picks the
    branch instead. Then move to a target branch and press Enter to drop.
  </p>
  <div class="sr-only" role="status" aria-live="polite" data-testid="graph-drag-live-region">{graphDragState.announcement}</div>

  {#if dropChooser}
    {@const mergeDisabled = dropChooser.target.branchKind === "remote-branch"}
    {@const rebaseDisabled = dropChooser.source.branchKind === "remote-branch"}
    <div
      use:portal={"body"}
      use:popover={dropChooserDismissal}
      out:popoverExit
      class="fixed min-w-56 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden shadow-float"
      style="z-index: {LAYERS.MENU};"
      role="menu"
      aria-label="Branch drop actions"
      aria-orientation="vertical"
      data-testid="graph-drop-chooser"
      tabindex="-1"
    >
      <div class="px-2.5 py-1.5 text-micro text-textMuted font-mono truncate">
        {dropChooser.source.name} → {dropChooser.target.name}
      </div>
      <div class="gp-menu-sep" role="separator"></div>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item disabled:opacity-50 disabled:cursor-not-allowed"
        data-testid="graph-drop-merge"
        disabled={mergeDisabled}
        title={mergeDisabled ? "Remote branches cannot be merge targets directly." : undefined}
        onclick={chooseDropMerge}
      >
        <GitMerge size={12} class="text-accent shrink-0" />
        <span class="truncate">Merge {dropChooser.source.name} into {dropChooser.target.name}…</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item disabled:opacity-50 disabled:cursor-not-allowed"
        data-testid="graph-drop-rebase"
        disabled={rebaseDisabled}
        title={rebaseDisabled ? "Remote branches cannot be rebased directly." : undefined}
        onclick={chooseDropRebase}
      >
        <GitBranch size={12} class="text-accent shrink-0" />
        <span class="truncate">Rebase {dropChooser.source.name} onto {dropChooser.target.name}…</span>
      </button>
    </div>
  {/if}

  {#if mergeRequest}
    <LazyMount
      load={loadMergeBranchDialog}
      name="The merge dialog"
      props={{ request: mergeRequest, onClose: () => { mergeRequest = null; } }}
    />
  {/if}
</div>
