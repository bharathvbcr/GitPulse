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
  import { formatTimestamp } from "../ui/timestampStyle";
  import { acquireGpu2dContext } from "../canvas/gpuContext";
  import { diagnostics } from "../diagnostics/diagnostics";
  import {
    createGraphStaticCache,
    createOffscreenSurface,
  } from "../canvas/graphCache";
  import { paintGraphFrame } from "../canvas/graphComposite";
  import { createFrameScheduler } from "../motion/frameScheduler";
  import { observeResize } from "../dom/observeResize";
  import { watchDevicePixelRatio } from "../dom/devicePixelRatio";
  import { prefersReducedMotion } from "../motion/easing";
  import { INITIAL_GRAPH_PAINT, stepGraphPaint, type GraphPaintState } from "../motion/graphPaint";
  import { nextLoadLimit } from "../stores/graphLimits";
  import {
    resolveCurrentCommitId,
    scrollTopForNewFilter,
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

  /**
   * Rows drawn beyond the viewport on each side.
   *
   * The previous math used an asymmetric 5-above / 10-total band, which meant
   * scrolling up exposed an unpainted edge sooner than scrolling down. The
   * shared window applies this symmetrically.
   */
  const COMMIT_OVERSCAN = 8;
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Loader from "@lucide/svelte/icons/loader";
  import CommitRow from "./CommitRow.svelte";
  import EmptyState from "./EmptyState.svelte";
  import GraphNodeTooltip from "./GraphNodeTooltip.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { loadMergeBranchDialog } from "./lazyLoaders";
  import ScrollCue from "./ScrollCue.svelte";
  import GraphClipNotice from "./GraphClipNotice.svelte";
  import type { MergeRequest } from "../branches/mergeSelection";
  import {
    graphDragState,
    type GraphBranchPayload,
    type GraphDropAction,
    type GraphDropTarget,
  } from "../graph/graphDragState.svelte";
  import {
    routeBranchMergeDrop,
    routeBranchRebaseDrop,
    routeCommitCherryPickDrop,
  } from "../graph/graphDropActions";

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
  let rootWidth = $state(1_200);

  const renderer = new GraphRenderer(GRAPH_DENSITY_CONFIGS[get(interfaceStore).density]);
  const scheduler = createFrameScheduler();

  // Every store field the canvas, the windowing math or an effect below keys
  // on is read through a strictly-equal derived. graphStore, repoStore and
  // interfaceStore publish a fresh object per emission (repoStore on every
  // commit-message keystroke and status poll), so a bare `$store.field`
  // inside an effect or a derived re-runs it on every unrelated publish:
  // a repaint, a duplicate viewport IPC, or a lane-width re-measure.
  const uiDensity = $derived($interfaceStore.density);
  const graphWidthMode = $derived($interfaceStore.graphWidthMode);
  const timestampStyle = $derived($interfaceStore.timestampStyle);
  const graphHandle = $derived($graphStore.graphHandle);
  const graphMaxLane = $derived($graphStore.maxLane);
  const graphCrossingEdges = $derived($graphStore.crossingEdges);
  const graphHeadId = $derived($graphStore.headId);
  const graphLoading = $derived($graphStore.isLoading);
  const graphRefs = $derived($graphStore.refs);
  const repoTags = $derived($repoStore.tags);

  let rowHeight = $derived(GRAPH_DENSITY_CONFIGS[uiDensity].rowHeight);

  let gpuCtx: CanvasRenderingContext2D | null = null;
  let attachedCanvas: HTMLCanvasElement | null = null;
  let hoveredCommitId: string | null = null;
  let tooltipRow: (typeof filteredRows)[number] | null = $state(null);
  /** What the pointer landed on; shapes the tooltip's context strip. */
  let tooltipHitKind: GraphHitKind = $state("node");
  /** Connector hits: the merge point the hovered descent lands on. */
  let tooltipMergeTarget: VisualCommitRow | null = $state(null);
  /**
   * Who owns the open tooltip. Pointer cards are decorative duplicates of
   * on-screen content and stay aria-hidden; a keyboard-focus card IS the
   * user's UI, is exposed to assistive tech, and survives pointer misses
   * until the row blurs or Escape dismisses it.
   */
  let tooltipSource: "pointer" | "focus" = $state("pointer");
  /** Live-region text announcing the focused commit's graph context. */
  let focusAnnouncement = $state("");
  let tooltipLeft = $state(0);
  let tooltipTop = $state(0);
  let tooltipAnchorX = $state(16);
  let tooltipPlacement: TooltipPlacement = $state("below");
  // Measured box of the rendered tooltip; the old hardcoded 320×190 lied
  // about real height (wrapped summaries, ref-chip rows), so "fits below"
  // could pin a taller box against the pane bottom with its caret adrift.
  let tooltipBoxWidth = $state(320);
  let tooltipBoxHeight = $state(190);
  let tooltipPointer: { x: number; y: number } | null = null;
  let paintState: GraphPaintState = { ...INITIAL_GRAPH_PAINT };
  let lastSelectedId: string | null = null;
  let selectionSeen = false;
  let lastFrameTime = 0;

  // Theme is resolved from the stylesheet once per theme change, never inside
  // the per-frame paint path (getComputedStyle every frame thrashes style).
  let cachedTheme: GraphTheme | null = null;
  // Cached layout rects: getBoundingClientRect at pointer frequency forces
  // synchronous layout; they are re-read only after scroll/resize/theme flips.
  let gutterRect: DOMRect | null = null;
  let rootRect: DOMRect | null = null;
  // Pointer events are coalesced: the latest position wins, one hit test/frame.
  let pendingPointer: { x: number; y: number } | null = null;
  // Last seen cursor position, kept so a scroll can RE-hit instead of
  // killing the tooltip (wheel-over-gutter forwards here; a null→remount
  // cycle replayed the tooltip entrance on every scroll frame).
  let lastPointer: { x: number; y: number } | null = null;
  // Row-data version for the static-layer cache key: bumps when the filtered
  // array identity changes (new payload, filter edit, repo switch).
  let rowsVersion = 0;
  let versionedRows: VisualCommitRow[] | null = null;

  // The payload is the view: every filter term runs in the backend
  // (`cmd_get_commit_graph` applies it with git-style history
  // simplification, so survivors stay connected), and nothing is dropped
  // here after lanes were solved. The store keeps the array identity across
  // identical reloads (signature check), which is what keeps the strip cache
  // alive between watcher refreshes.
  let filteredRows = $derived($graphStore.rows);
  // Commits Graph's Suspects list ranked, chipped on their rows here.
  let suspectByCommit = $derived(suspectMarks($suspectsQuery, $currentRepoPath));

  /** Parents a row's stubs point at, so the spoken context can name them. */
  function missingParentsOf(row: VisualCommitRow): string[] {
    return (row.connections ?? []).flatMap((conn, k) => {
      const id = row.parent_ids?.[k];
      return conn?.is_dangling && typeof id === "string" && id.length > 0 ? [id] : [];
    });
  }

  /**
   * Author-avatar column (Settings → Commit Graph → "Author avatars").
   *
   * The column sits right of the lanes: rows align by node Y, so authorship
   * stays attributable at a glance without ever colliding with dense lane
   * traffic. The caller owns its geometry — the renderer only receives the
   * column centre X.
   */
  let showAvatars = $derived($interfaceStore.showGraphAvatars);
  let densityMode = $derived<DensityMode>($densityStore);
  let avatarSlot = $derived.by(() => {
    if (!showAvatars) return { gap: 0, radius: 0, width: 0 };
    const style = AVATAR_STYLES[densityMode];
    const gap = densityMode === "spacious" ? 12 : 9;
    return { gap, radius: style.radius, width: gap + style.radius * 2 };
  });

  // Single owner of gutter math (GraphRenderer.measureWidth): the highest
  // column occupied by a node, pass-through, or live connector. Lanes are
  // stable columns (the solver's interval allocation keeps width equal to
  // peak concurrent occupancy), so the gutter genuinely reaches every
  // branch — transient holes included — and never shifts under a hover.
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

  /**
   * Ref chips, taken from the graph payload rather than derived from the
   * branch list.
   *
   * The backend resolves them in one `for-each-ref` pass, which is the only
   * place two cases are answered correctly: an annotated tag has to be peeled
   * to the commit it points at before it can decorate a row, and a detached
   * HEAD belongs to no branch tip at all. A derivation from `branches` shows
   * the first on no row and the second nowhere.
   */
  /**
   * Commits per author identity across the loaded (filtered) history, for
   * the avatar-hover tooltip. Keyed by the canonical identity key (email
   * first, then name) so display-name changes do not split one person's
   * count. Memoized on `filteredRows` identity by `$derived`.
   */
  let authorCommitCounts = $derived(countCommitsByAuthor(filteredRows));

  /** Merge destination per closing commit; see `buildCloseTargets`. */
  let closeTargetById = $derived(buildCloseTargets(filteredRows));

  function authorCountFor(row: VisualCommitRow): number | null {
    return authorCountIn(authorCommitCounts, row);
  }

  /** One spoken sentence carrying what the tooltip card shows. */
  function composeFocusAnnouncement(row: VisualCommitRow): string {
    const kind = row.is_merge ? "Merge commit" : row.is_root ? "Root commit" : "Commit";
    const parts = [
      `${kind} ${row.id.slice(0, 7)}: ${row.summary || "no commit message"}.`,
      `By ${row.author_name || "unknown"}, ${
        formatTimestamp(row.timestamp, $interfaceStore.timestampStyle) || "unknown time"
      }.`,
    ];
    if (row.is_mainline) {
      // The straight column-0 rail; named so a screen reader hears which
      // branch's first-parent history the row belongs to, as the tooltip
      // chip shows sighted users.
      const name = $graphStore.mainlineName?.trim() || "the mainline";
      parts.push(`On ${name}, the first-parent line.`);
    }
    const target = closeTargetById.get(row.id);
    if (target) {
      parts.push(`Merges into ${target.id.slice(0, 7)}: ${target.summary || "no commit message"}.`);
    }
    const missing = missingParentsOf(row);
    if (missing.length > 0) {
      const which = missing.length === 1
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

  /**
   * Keyboard focus on a commit row shows the same tooltip card the pointer
   * gets — anchored beside the row — and announces its content. Click
   * focus (`keyboardVisible` false) only announces; the pointer already
   * has its own affordance and a second card would double the UI.
   */
  function handleRowFocus(
    row: VisualCommitRow,
    element: HTMLElement,
    keyboardVisible: boolean,
  ) {
    focusAnnouncement = composeFocusAnnouncement(row);
    if (!keyboardVisible || !root) return;
    tooltipSource = "focus";
    tooltipRow = row;
    tooltipHitKind = "node";
    tooltipMergeTarget = closeTargetById.get(row.id) ?? null;
    hoveredCommitId = row.id;
    schedulePaint();
    const rect = element.getBoundingClientRect();
    tooltipPointer = { x: rect.left + 24, y: rect.top + rect.height / 2 };
    placeTooltip(tooltipPointer.x, tooltipPointer.y);
  }

  function handleRowBlur() {
    focusAnnouncement = "";
    if (tooltipSource !== "focus") return;
    tooltipSource = "pointer";
    tooltipRow = null;
    tooltipMergeTarget = null;
    tooltipPointer = null;
    hoveredCommitId = null;
    schedulePaint();
  }

  let refsByCommit = $derived(buildRefsByCommit(graphRefs, repoTags));

  let totalCommits = $derived($graphStore.totalRows || filteredRows.length);

  /**
   * True when a reload for a NEW query, branch or scope failed: the rows on
   * screen belong to the previous filter while the filter box shows the new
   * one, so they are dimmed and the banner says so rather than letting stale
   * rows pass for the answer.
   */
  let previousFilterShown = $derived(
    $graphStore.error !== null && $graphStore.errorRequest?.refining === true,
  );

  /**
   * Windowing math from the shared owner rather than a third hand-rolled copy.
   *
   * This pane kept its own arithmetic and had drifted from it in two ways that
   * mattered: no `clampScrollTop`, so a filter change that shrinks the list
   * under a deep scroll anchor painted one frame of nothing before the
   * browser's async clamp round-tripped; and no `ensureNonEmptyWindow`, so the
   * residual float edge at the very bottom could yield an empty band. The
   * canvas overlay is still positioned from `startIndex`, which is why the
   * names stay — only their derivation moves.
   */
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
  let sliceStart = $derived($graphStore.sliceStart);
  let visibleStartIndex = $derived(
    sliceStart === 0 && filteredRows.length >= totalCommits
      ? startIndex
      : Math.max(startIndex, sliceStart),
  );
  let visibleRows = $derived.by(() => {
    if (sliceStart === 0 && filteredRows.length >= totalCommits) {
      return filteredRows.slice(startIndex, endIndex);
    }
    const localStart = Math.max(0, visibleStartIndex - sliceStart);
    const localEnd = Math.max(localStart, Math.min(filteredRows.length, endIndex - sliceStart));
    return filteredRows.slice(localStart, localEnd);
  });

  /**
   * The loaded GitHub picture for a row's author, or null for the initials
   * disc. Never waits on the network: an image still loading answers null and
   * the load callback below repaints when it lands.
   */
  function avatarImageFor(row: VisualCommitRow): HTMLImageElement | null {
    const url = avatarUrlFor(row.author_email);
    return url === null ? null : avatarImage(url);
  }

  /**
   * Offscreen static layer: connectors, nodes and decorations are tile-rendered
   * once per data/width/density/theme/dpr change; scroll frames just blit the
   * visible strips and stroke the live emphasis rings on top.
   */
  const graphCache = createGraphStaticCache(
    (req) => {
      // Prime with LOOKBACK_ROWS so short connectors crossing strip seams stay
      // continuous; render() culls to the strip's own height. Long connectors
      // are excluded here on purpose — paintGraphFrame draws them whole in the
      // live overlay, since a span beyond the primed lookback cannot be baked
      // into a tile without a mid-edge seam clip.
      const total = $graphStore.totalRows || filteredRows.length;
      const range = primedRowRange(req.firstRow, req.rowCount, total);
      renderer.render(
        req.ctx,
        filteredRows,
        range.from,
        range.to,
        req.stripTopCss,
        undefined,
        {
          theme: currentTheme(),
          viewportHeight: req.viewportCssHeight,
          skipLongConnectors: true,
          showAvatars,
          avatarX: avatarCenterX,
          avatarImageFor,
          crossingEdges: $graphStore.crossingEdges,
          rowOffset: $graphStore.sliceStart,
          totalRows: total,
        },
        null,
      );
    },
    createOffscreenSurface,
  );

  function currentTheme(): GraphTheme {
    if (!cachedTheme) cachedTheme = themeFromCss(canvas);
    return cachedTheme;
  }

  function currentRowsVersion(): number {
    if (filteredRows !== versionedRows) {
      versionedRows = filteredRows;
      rowsVersion += 1;
    }
    return rowsVersion;
  }

  function canvasRect(): DOMRect | null {
    // Viewport box, not the canvas: the canvas is the full content width and
    // its left edge moves with overflow pan. Caching that desynced hit-testing
    // from painted branch nodes after a horizontal scroll. The viewport box is
    // stable; scrollLeft is added at hit time.
    if (!graphViewport) return null;
    if (!gutterRect) gutterRect = graphViewport.getBoundingClientRect();
    return gutterRect;
  }

  function ensureContext(): CanvasRenderingContext2D | null {
    if (!canvas) return null;
    if (attachedCanvas !== canvas) {
      attachedCanvas = canvas;
      // An opaque backing store skips per-pixel blending, which is why it is
      // the default — but it also paints every pixel, so the graph cannot sit
      // on glass while it is on. The stylesheet decides, through the same
      // `--bg-main` the theme already reads.
      gpuCtx = acquireGpu2dContext(canvas, currentTheme().background !== null);
    }
    return gpuCtx;
  }

  /**
   * The commit every pane describes: row highlight, canvas ring, header and
   * diff all key on this one id (see graph/currentCommit.ts).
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

  function clearMultiSelection() {
    if (selectedCommitIds.size > 0 || selectionAnchorId !== null) {
      selectedCommitIds = new Set();
      selectionAnchorId = null;
    }
  }

  function selectedId(): string | null {
    return currentId;
  }

  function paintNow() {
    const ctx = ensureContext();
    if (!ctx || !canvas) return;

    // Layering (background → strip blits → dangling stubs → emphasis rings)
    // lives in paintGraphFrame; see graphComposite.ts.
    paintGraphFrame(ctx, canvas, renderer, graphCache, {
      rows: filteredRows,
      dataVersion: currentRowsVersion(),
      widthCss: graphContentWidth,
      heightCss: containerHeight,
      dpr: window.devicePixelRatio || 1,
      densitySignature: $densityStore,
      theme: currentTheme(),
      scrollTop,
      startIndex,
      endIndex,
      selectedCommitId: selectedId(),
      headCommitId: $graphStore.headId,
      hoveredCommitId: paintState.displayHoverId,
      hoverStrength: paintState.hoverStrength,
      selectionStrength: paintState.selectionStrength,
      showAvatars,
      avatarX: avatarCenterX,
      avatarImageFor,
      crossingEdges: $graphStore.crossingEdges,
      rowOffset: $graphStore.sliceStart,
      totalRows: totalCommits,
    });
  }

  function onFrame(now: number) {
    const dt = lastFrameTime ? Math.min(32, now - lastFrameTime) : 16;
    lastFrameTime = now;
    const pointer = pendingPointer;
    pendingPointer = null;
    if (pointer) processPointer(pointer.x, pointer.y);

    const currentSelected = selectedId();
    // The first observed frame only LEARNS the selection; treating it as a
    // change played a phantom grow-in pulse on every mount and repo switch.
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

  function handleScroll(e: Event) {
    const target = e.target as HTMLDivElement;
    scrollTop = target.scrollTop;
    gutterRect = null;
    if (lastPointer) {
      pendingPointer = lastPointer;
    } else {
      tooltipRow = null;
      tooltipMergeTarget = null;
      hoveredCommitId = null;
    }
    schedulePaint();
  }

  function handleGraphWheel(e: WheelEvent) {
    if (!container || !graphViewport) return;
    if (applyGraphGutterWheel(e, graphViewport, container, rowHeight)) {
      e.preventDefault();
    }
  }

  function hitAt(clientX: number, clientY: number) {
    const rect = canvasRect();
    if (!rect || !graphViewport) return null;
    const { x, y } = canvasPointFromClient(clientX, clientY, {
      left: rect.left,
      top: rect.top,
      scrollLeft: graphViewport.scrollLeft,
    });
    return renderer.getGraphHitAtPoint(
      x,
      y,
      filteredRows,
      startIndex,
      endIndex,
      scrollTop,
      showAvatars ? avatarCenterX : null,
      $graphStore.sliceStart,
      $graphStore.crossingEdges,
      totalCommits,
    );
  }

  function handleGraphScroll() {
    // Re-hit under the parked pointer so a newly revealed branch node gets
    // its tooltip instead of keeping a miss from the previous content offset.
    gutterRect = null;
    if (graphViewport) graphScrollLeft = graphViewport.scrollLeft;
    if (lastPointer && !gutterPan?.moved) {
      pendingPointer = lastPointer;
      schedulePaint();
    } else if (!gutterPan?.moved) {
      tooltipRow = null;
      tooltipMergeTarget = null;
      hoveredCommitId = null;
    }
  }

  function handleGraphPointerDown(e: PointerEvent) {
    if (e.button !== 0 || !graphViewport) return;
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

  function handleGraphPointerUp() {
    if (gutterPan?.moved) suppressGraphClick = true;
    gutterPan = null;
    graphPanning = false;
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

  function handleCanvasClick(e: MouseEvent) {
    if (suppressGraphClick) {
      suppressGraphClick = false;
      return;
    }
    // Connector hits attribute to the commit that owns the descent, so
    // clicking anywhere along a branch's closing line selects that commit.
    // Supernode pill hits expand the collapsed span in-place.
    const hit = hitAt(e.clientX, e.clientY);
    if (hit) {
      activateRow(hit.row, {
        shiftKey: e.shiftKey,
        metaKey: e.metaKey,
        ctrlKey: e.ctrlKey,
      });
    }
  }

  /**
   * Pointer moves only record the latest position; the frame callback below
   * performs at most one hit test per vsync (latest-wins). A drag that
   * exceeds the pan threshold pans extra lanes instead of selecting.
   */
  function handleCanvasMouseMove(e: PointerEvent) {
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

  function processPointer(x: number, y: number) {
    const hit = hitAt(x, y);
    if (!hit || !root) {
      if (canvas) canvas.style.cursor = "default";
      // A keyboard-focus card outlives pointer misses: an idle mouse over
      // empty gutter must not dismiss the UI a keyboard user is reading.
      if (tooltipSource === "focus") return;
      hoveredCommitId = null;
      tooltipRow = null;
      tooltipMergeTarget = null;
      tooltipPointer = null;
      return;
    }
    if (canvas) canvas.style.cursor = "pointer";
    tooltipSource = "pointer";
    hoveredCommitId = hit.row.id;
    tooltipPointer = { x, y };
    tooltipRow = hit.row;
    tooltipHitKind = hit.kind;
    tooltipMergeTarget = hit.connectorTarget;
    placeTooltip(x, y);
  }

  /** Positions the open tooltip from its MEASURED box, not assumed metrics. */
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

  // Late measurement re-placement: the box bindings land a frame after the
  // tooltip mounts, so the first placement used fallback metrics. Re-run the
  // placement with real ones (and on every resize of the box thereafter).
  $effect(() => {
    void tooltipBoxWidth;
    void tooltipBoxHeight;
    const pointer = tooltipPointer;
    if (tooltipRow && pointer) placeTooltip(pointer.x, pointer.y);
  });

  function handleCanvasMouseLeave() {
    if (gutterPan?.moved) return;
    if (canvas) canvas.style.cursor = "default";
    pendingPointer = null;
    lastPointer = null;
    // Leaving the canvas ends pointer hovers only; a keyboard-focus card
    // belongs to the focused row and dismisses on blur or Escape instead.
    if (tooltipSource === "focus") return;
    if (hoveredCommitId !== null) {
      hoveredCommitId = null;
      schedulePaint();
    }
    tooltipRow = null;
    tooltipMergeTarget = null;
  }

  $effect(() => {
    graphViewportWidth;
    graphContentWidth;
    const viewport = graphViewport;
    if (!viewport) return;
    // `graphViewport` is $state holding a DOM node. Svelte 5 proxies that
    // object, so reading and writing `scrollLeft` here is the same loop as
    // `scanned.path = path` — and subpixel rounding can keep the write live.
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
    // A reload that lands with the same handle still resets the loaded
    // window to the first slice; the rows' identity is what says so. The
    // store keeps that identity across selection and detail publishes, and a
    // slice already present costs no IPC (requestViewportRange skips it).
    void filteredRows;
    // A load aborts the slice in flight at its start, and a reload that finds
    // nothing changed keeps every row identity: only its settling says the
    // aborted range still needs asking for. Re-asking for a present range is
    // free (see above).
    void graphLoading;
    if (!handle || !path) return;
    const count = Math.max(1, endIndex - startIndex);
    void graphStore.requestViewportRange(startIndex, count, path);
  });

  $effect(() => {
    filteredRows;
    sliceStart;
    graphCrossingEdges;
    startIndex;
    endIndex;
    containerHeight;
    graphContentWidth;
    graphViewportWidth;
    selectedCommitId;
    currentId;
    // The canvas ring must not wait on the async diff round-trip: selecting
    // updates graphStore synchronously, repoStore's selectedCommitId only after
    // the diff resolves (or never, when it fails). Both are dependencies.
    // Every store field below is a strictly-equal derived, never a bare
    // store-field read: that tracks the whole store and repainted the canvas
    // on every keystroke-driven repoStore publish.
    graphSelectedId;
    graphHeadId;
    $densityStore;
    uiDensity;
    showAvatars;
    graphWidthMode;
    renderer.setGlobalDensity(uiDensity);
    // Density flips change the gutter width and can shift layout around it;
    // the cached pointer rects must not survive the shift or hit-testing
    // lands offset by exactly whatever moved. Same contract as the theme
    // effect below. The avatar toggle rides along: it resizes the gutter too.
    gutterRect = null;
    rootRect = null;
    // A filter edit or payload refresh can swap `filteredRows` while the
    // pointer rests over the gutter: mouseleave will never fire, so a tooltip
    // rendered from the PREVIOUS array would keep floating (possibly showing
    // a commit the new filter excludes). Re-validate instead of blindly
    // clearing, so a genuine re-hit under a stationary cursor stays put.
    //
    // Validity is judged BY COMMIT ID, never by object identity: `tooltipRow`
    // is $state, and Svelte 5 deep-proxies assigned objects, so the value
    // read back is never `===` the raw row inside `filteredRows`. The old
    // identity check silently destroyed every tooltip one frame after it
    // mounted — caught only by driving the real UI, because jsdom component
    // tests never run this effect loop.
    const tooltipStale = (row: VisualCommitRow | null) =>
      row !== null && !filteredRows.some((r) => r.id === row.id);
    if (tooltipStale(tooltipRow) || tooltipStale(tooltipMergeTarget)) {
      untrack(() => {
        tooltipRow = null;
        tooltipMergeTarget = null;
        hoveredCommitId = null;
      });
    }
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

  // The reconciler that keeps this list's selection and the diff's in
  // agreement lives in CommitReconciler.svelte, which History › Graph mounts
  // under both of its lists: this table is not on screen when Graph shows
  // HEAD's moves, and the diff must still follow the selection then.

  // A new query or branch lands a different, usually shorter, row set. The
  // scroll anchor of the old one would leave the user mid-list (or pinned to
  // the bottom) of it, reading as "the filter found almost nothing", so the
  // list returns to the top — or to the current commit, if it survived. Only a
  // landing under a CHANGED filter signature does this: watcher reloads and
  // load-more keep the signature and so keep the position, and a repository
  // switch only records the new baseline (the list is a different one).
  const listFilterSignature = $derived(
    `${normalizeGraphQuery($filterStore.searchQuery)}\u0000${$filterStore.selectedBranch ?? ""}`,
  );
  let landedPath: string | null | undefined;
  let landedRows: readonly VisualCommitRow[] | null = null;
  let landedSignature = "";
  let wasLoading = false;
  $effect(() => {
    const rows = filteredRows;
    const loading = graphLoading;
    const path = $currentRepoPath;
    const signature = listFilterSignature;
    untrack(() => {
      const fellIdle = wasLoading && !loading;
      wasLoading = loading;
      if (landedPath === undefined || path !== landedPath) {
        landedPath = path;
        landedRows = rows;
        landedSignature = signature;
        return;
      }
      if (loading) return;
      // A landing is new rows, or a load that finished with identical rows
      // (the signature check keeps the array when nothing changed).
      const landed = rows !== landedRows || fellIdle;
      landedRows = rows;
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

  // Theme changes are rare; drop everything keyed to the old palette and let
  // paintNow re-resolve the stylesheet at frame time. The store may flip the
  // html class inside a view-transition callback — i.e. after this effect
  // runs — so reading getComputedStyle here could cache the previous theme.
  //
  // The accent is the second input to that palette: the graph reads
  // `--accent-color` for its selection ring, and an accent change writes
  // `--c-accent` without touching the theme class. Listed here so picking a
  // new accent repaints the graph instead of leaving one blue ring behind. A
  // custom accent or theme rewrites the same tokens, also without a flip.
  //
  // Read through a strictly-equal derived: interfaceStore publishes a fresh
  // object for every preference write, and `$interfaceStore.accent` here would
  // throw away every cached graph tile on a dock resize or a surface switch.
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
    gutterRect = null;
    rootRect = null;
    graphCache.invalidate();
    schedulePaint();
  });

  // Avatars are baked into the cached strips, so a new URL, the setting
  // flipping, or an image finishing its load must drop them. Read the setting
  // through a strictly-equal derived (see graphAccent above): a bare
  // `$interfaceStore.showGithubAvatars` here would re-run on every unrelated
  // preference write and throw away every cached graph tile.
  const showGithubAvatars = $derived($interfaceStore.showGithubAvatars);
  $effect(() => {
    $githubAvatarsVersion;
    showGithubAvatars;
    graphCache.invalidate();
    schedulePaint();
  });

  // Clear stale multi-selection when the repository or filter changes, and
  // prune IDs that disappear after a graph reload (e.g. post-replay refresh).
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

  // Ask GitHub who the loaded authors are: debounced, and only when the rows,
  // the repository or the setting change, never per paint.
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
          // Distinguish "no measurement" from a real 0px measurement: a
          // collapsed pane must not become a phantom viewport.
          if (entry.target === container) containerHeight = entry.contentRect.height || 0;
          if (entry.target === root) rootWidth = entry.contentRect.width || 0;
        }
        gutterRect = null;
        rootRect = null;
      },
    );
    if (root) rootWidth = root.clientWidth || 0;

    // Display moves change devicePixelRatio without any resize event; watch the
    // current resolution and re-arm on each transition.
    const detachDpr = watchDevicePixelRatio(() => {
      graphCache.invalidate();
      schedulePaint();
    });

    // GPU pressure can revoke the 2D context mid-session; without handling,
    // every subsequent paint silently no-ops into the dead context and the
    // graph freezes. Dropping the cached context + geometry forces
    // ensureContext() to re-acquire (the browser fires contextrestored once
    // the context is usable again; until then paints stay cheap no-ops).
    const onContextLost = (event: Event) => {
      event.preventDefault();
      gpuCtx = null;
      attachedCanvas = null;
      gutterRect = null;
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
      detachDpr();
      canvas?.removeEventListener("contextlost", onContextLost);
      canvas?.removeEventListener("contextrestored", onContextRestored);
      stopResize();
      stopAvatarImages();
      scheduler.cancel();
      graphCache.dispose();
    };
  });
</script>

<div bind:this={root} class="flex-1 flex overflow-hidden relative bg-background">
  <!-- Loading and error states live above the panes: a graph load on a huge
       repository is seconds of work, and "nothing happened" is not an
       acceptable answer for it. -->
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
            // Repeat the request that failed, page size included: a bare
            // reload would ask for the old, smaller page.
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

  <div
    class="relative isolate flex min-w-0 shrink-0 flex-col self-stretch bg-background"
    style={graphViewportBoxStyle(graphViewportWidth)}
  >
    <div
      bind:this={graphViewport}
      class="min-h-0 min-w-0 flex-1 overflow-x-auto overflow-y-hidden gp-graph-hscroll cursor-pointer {graphPanning ? 'cursor-grabbing' : ''}"
      onclick={handleCanvasClick}
      onpointerdown={handleGraphPointerDown}
      onpointermove={handleCanvasMouseMove}
      onpointerup={handleGraphPointerUp}
      onpointercancel={handleGraphPointerUp}
      onpointerleave={handleCanvasMouseLeave}
      onwheel={handleGraphWheel}
      onscroll={handleGraphScroll}
      role="presentation"
    >
      <div style={graphContentBoxStyle(graphContentWidth)}>
        <canvas bind:this={canvas} class="gp-gpu w-full h-full block"></canvas>
      </div>
    </div>
    <ScrollCue target={graphViewport} axis="x" hint={graphOverflow} />
    <GraphClipNotice
      clippedWidth={graphLayout.clippedWidth}
      laneWidth={renderer.getConfig().laneWidth}
    />
  </div>

  <div
    bind:this={container}
    onscroll={handleScroll}
    aria-busy={$graphStore.isLoading}
    class="flex-1 overflow-y-auto overflow-x-hidden relative gp-scroll pl-2"
  >
    <div style="height: {totalCommits * rowHeight}px; width: 100%; position: relative;">
      <div
        class="gp-gpu {previousFilterShown ? 'opacity-60' : ''}"
        style="transform: translate3d(0, {visibleStartIndex * rowHeight}px, 0); width: 100%;"
      >
        {#each visibleRows as row (row.id)}
          <CommitRow
            {row}
            density={$densityStore}
            {timestampStyle}
            refs={refsByCommit.get(row.id) ?? []}
            isSelected={currentId === row.id}
            isMultiSelected={selectedCommitIds.size > 1 && selectedCommitIds.has(row.id)}
            batchReplayCommitIds={selectedCommitIds.size > 1 && selectedCommitIds.has(row.id) ? orderedSelectedCommitIds : []}
            mergeTarget={closeTargetById.get(row.id) ?? null}
            onFocusRow={(element, keyboardVisible) =>
              handleRowFocus(row, element, keyboardVisible)}
            onBlurRow={handleRowBlur}
            onSelect={(modifiers) => activateRow(row, modifiers)}
            suspect={suspectByCommit.get(row.id) ?? null}
            onExpandRun={(runId) => {
              const path = $repoStore.currentPath;
              if (path) void graphStore.expandLinearRun(path, runId);
            }}
            onGraphDrop={handleGraphDrop}
          />
        {/each}
      </div>
    </div>
    {#if totalCommits === 0 && !$graphStore.isLoading && !$graphStore.error}
      <div class="absolute inset-0 flex items-center justify-center pointer-events-none">
        {#if $filterStore.searchQuery.trim() === "" && !$filterStore.selectedBranch}
          <EmptyState icon={GitCommit} title="No commits yet" hint="This repository has no commits. Make one and it shows up here." compact />
        {:else}
          <!-- The overlay lets the pointer through; the card has a button to press. -->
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

  {#if tooltipRow}
    <!-- Portaled to body: main.gp-pane uses contain:paint, which clips
         position:absolute descendants and traps them under the composited
         graph scroller. Fixed + body matches BranchList / ViewTabBar menus.
         Translate3d avoids layout invalidation at pointer frequency. -->
    <!-- Pointer cards are aria-hidden: the canvas is role=presentation and
         a mouse hover duplicates content sighted users see; announcing it
         would reference a node AT cannot reach. A KEYBOARD-focus card is
         different — it is that user's UI, so it stays exposed and its
         content is additionally spoken through the live region below. -->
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

  <!-- Spoken mirror of the focus card: focusing a commit row announces the
       same graph context the pointer tooltip shows, merge destination and
       author stats included, so none of it is pointer-only. -->
  <div class="sr-only" role="status" aria-live="polite">{focusAnnouncement}</div>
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
