<script module lang="ts">
  export const MAX_HOSTED_IDLE_PANELS = 4;

  /**
   * Bounds hidden session-less TerminalPanel mounts via LRU order so switching across
   * many repository tabs does not retain idle panels forever. The active tab, awaited
   * task tabs, and tabs hosting open terminal/agent sessions stay pinned.
   */
  export function pruneHostedTerminalsLru(
    candidates: ReadonlySet<string>,
    previousOrder: readonly string[],
    activeTabId: string | null,
    activeDockOpen: boolean,
    pinnedIds: ReadonlySet<string>,
    maxIdle = MAX_HOSTED_IDLE_PANELS,
  ): { hosted: Set<string>; order: string[] } {
    const nextOrder: string[] = [];
    if (activeDockOpen && activeTabId && candidates.has(activeTabId)) {
      nextOrder.push(activeTabId);
    }
    for (const id of previousOrder) {
      if (candidates.has(id) && !nextOrder.includes(id)) nextOrder.push(id);
    }
    for (const id of candidates) {
      if (!nextOrder.includes(id)) nextOrder.push(id);
    }

    const hosted = new Set<string>();
    let idleKept = 0;
    for (const id of nextOrder) {
      if (id === activeTabId || pinnedIds.has(id)) {
        hosted.add(id);
      } else if (idleKept < maxIdle) {
        hosted.add(id);
        idleKept += 1;
      }
    }

    return {
      hosted,
      order: nextOrder.filter((id) => hosted.has(id)),
    };
  }
</script>

<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { get } from "svelte/store";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { ChevronDown, ChevronRight, PanelBottom, PanelRight } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import type { MutationTarget } from "../repos/storeTypes";
  import { reportFailure } from "../stores/mutationOutcome";
  import { toastStore } from "../stores/toastStore";
  import { formatError } from "../ui/formatError";
  import { clearExplorerBrowseFolder, setExplorerBrowseFolder } from "../files/explorerFolder";
  import { listFolderFiles } from "../files/repoListing";
  import { worktreeSetupNotices } from "../branches/types";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import {
    TERMINAL_DOCK_BOUNDS,
    TERMINAL_DOCK_DEFAULT_WIDTH,
    TERMINAL_DOCK_MAX_HEIGHT,
    TERMINAL_DOCK_MAX_WIDTH,
    TERMINAL_DOCK_MIN_HEIGHT,
    TERMINAL_DOCK_MIN_VIEW_WIDTH,
    TERMINAL_DOCK_MIN_WIDTH,
    TERMINAL_DOCK_PRESETS_MIN_WIDTH,
    TERMINAL_DOCK_RESIZE_STEP,
    TERMINAL_DOCK_SPLIT_WIDTH,
    activeTerminalDockPreset,
    clampTerminalDockHeight,
    clampTerminalDockWidth,
    fitTerminalDockHeight,
    fitTerminalDockWidth,
    nudgedTerminalDockWidth,
    renderedTerminalDockCssHeight,
    renderedTerminalDockCssWidth,
    resolveTerminalDockWidth,
    snapTerminalDockWidth,
    terminalDockPresetWidth,
    terminalDockWidthRatioFor,
    type TerminalDockWidthPreset,
  } from "../terminal/dockMetrics";
  import { nextHostedTerminals } from "../terminal/repoHosts";
  import { awaitedTabIds, taskTerminalRequests } from "../terminal/taskLaunches";
  import { pendingChildSpawns } from "../terminal/agentEvents";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { focusTerminalSession } from "../terminal/sessionFocus";
  import { terminalSessions, type TerminalSessionRecord } from "../terminal/sessionRegistry";
  import { requestReveal } from "../files/revealRequests";
  import { observeResize } from "../dom/observeResize";
  import { motionMs } from "../motion/tokens";
  import { nudgedPaneHeight, startPaneDrag } from "../ui/paneHeight";
  import { panelModes } from "../ui/panelMode";
  import { LAYERS } from "../ui/layers";
  import { floatingPanelDismiss, isWindowDragDoubleClick, pageDoubleClickHidesPanel } from "../ui/panelDismiss";
  import { popover, type PopoverOptions } from "../ui/popover";

  /**
   * The dock, docked beneath the active view: shell, agents, files and console.
   *
   * Two things this shape gets right that a view could not. A PTY has to
   * outlive a view switch, so the pane was already mounted once and hidden
   * thereafter — never really a page. And a command's output is worth reading
   * *against* something: a Health remediation, a failing test, the diff you
   * are about to commit. A full-screen terminal hid all of it.
   *
   * Mounted on first open and kept mounted after, because unmounting loses
   * the scrollback (and detaches anything running). Closing hides it. Switching repository tabs also hides rather
   * than unmounts: one panel per visited tab, bound to that tab's path, so
   * the scrollback is still there when you come back. Closing the repository
   * tab is what drops the panel; what was still running there is detached,
   * not killed, and stays under Sessions.
   */

  let {
    open,
    onClose,
    load,
    expanded = $bindable(false),
  }: {
    open: boolean;
    onClose: () => void;
    /** Loader for TerminalPanel, declared at module scope by the caller. */
    load: ViewLoader;
    /**
     * The dock fills its column, leaving the view above it no height. Bound
     * by the host, which must then hide that view: a zero-height view still
     * paints whatever it positions over the terminal, and keeps those
     * controls in the tab order.
     */
    expanded?: boolean;
  } = $props();

  // svelte-ignore state_referenced_locally
  // Justified: capturing only the initial value of `open` is the intent. This
  // latch answers "has the dock ever been open" — a one-way question. The
  // effect below handles every later open, and nothing may set it back to
  // false while a shell is running.
  let mounted = $state(open);
  /**
   * Repository tabs a queued task terminal is waiting for. They are hosted
   * with the dock closed, so an agent launched from a task sheet starts
   * without taking the reader to the repository surface.
   */
  const openTabs = $derived($repoStore.openTabs);
  const awaited = $derived.by(() => {
    const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
    const next = new Set(
      awaitedTabIds($repoStore.openTabs, $taskTerminalRequests, { caseInsensitive: isCaseInsensitiveFs() }),
    );
    for (const spawn of $pendingChildSpawns) {
      for (const tab of openTabs) {
        if (sameRepo(tab.path, spawn.repo_path, pathOpts)) next.add(tab.id);
      }
    }
    return next;
  });
  $effect(() => {
    if (open || awaited.size > 0) mounted = true;
  });

  /**
   * Repository tabs whose terminal panel has been created. The derived below
   * also includes the active tab while the dock is open so the first paint
   * has a host without waiting for this latch; the latch is what keeps a
   * panel alive after the user leaves it.
   */
  let hostedIds = $state(new Set<string>());
  let hostedOrder: string[] = [];
  // The tab ids and paths as a value: repoStore rebuilds openTabs on every publish.
  const openTabIdsKey = $derived($repoStore.openTabs.map((tab) => `${tab.id}\u0000${tab.path}`).join("\n"));
  const activeTabId = $derived($repoStore.activeTabId);
  $effect(() => {
    const entries = openTabIdsKey === "" ? [] : openTabIdsKey.split("\n").map((line) => line.split("\u0000"));
    const ids = entries.map(([id]) => id);
    const candidates = nextHostedTerminals(hostedIds, ids, activeTabId, open, awaited);
    const liveSessions = $terminalSessions;
    const options = { caseInsensitive: isCaseInsensitiveFs() };
    const pinned = new Set<string>(awaited);
    for (const [id, path] of entries) {
      if (
        liveSessions.some(
          (session) =>
            sameRepo(session.repoPath, path, options) ||
            (session.checkout ? sameRepo(session.checkout, path, options) : false),
        )
      ) {
        pinned.add(id);
      }
    }
    const pruned = pruneHostedTerminalsLru(candidates, hostedOrder, activeTabId, open, pinned);
    hostedOrder = pruned.order;
    const same =
      pruned.hosted.size === hostedIds.size && [...pruned.hosted].every((id) => hostedIds.has(id));
    if (!same) untrack(() => { hostedIds = pruned.hosted; });
  });

  const hostedTabs = $derived(
    $repoStore.openTabs.filter(
      (tab) => hostedIds.has(tab.id) || (open && tab.id === $repoStore.activeTabId),
    ),
  );

  /**
   * Bringing a session from another repository on screen.
   *
   * The dock owns this, not the panel: a panel is bound to the single path it
   * was handed and must never consult the live `currentPath`, so it cannot be
   * the thing that switches repository tabs. The dock already spans them.
   */
  function goToSession(session: TerminalSessionRecord) {
    return focusTerminalSession(session);
  }

  /*
   * Docked or overlay (panelMode.ts). Either way the dock is a sheet that
   * slides: up out of the bottom edge when it opens, back down when it
   * closes. Docked, its row takes the final height at once and the sheet
   * rises inside it, clipped by the row; the row collapses only after the
   * sheet has gone. Overlay, it floats over the bottom of the view and the
   * view keeps the full column.
   *
   * Transform only: the sheet never changes size while it moves, so no
   * shell is re-fitted (and no PTY told a new size) by the motion. The dock
   * is never unmounted: hiding is display:none, so it is held for its exit
   * and only then hidden.
   */
  let overlay = $derived($panelModes.dock === "overlay");
  let isRightDocked = $derived(!overlay && $interfaceStore.terminalDockPosition === "right");
  let leaving = $state(false);
  let leaveTimer: ReturnType<typeof setTimeout> | null = null;
  // svelte-ignore state_referenced_locally
  // Justified: the previous value of `open` is only ever compared, never
  // rendered, so capturing the initial one is the intent.
  let wasOpen = open;
  // Read when the dock closes, not memoized: the reduced-motion preference is
  // not reactive state, and a stale value would hold an exit the reader refused.
  //
  // The `fast` duration, not the shared exit token: exits are capped at 70 ms
  // so a closing dialog's blurred backdrop never stacks under the next one.
  // The dock has no backdrop, and a full-height sheet sliding down in 70 ms
  // reads as a blink, not a slide. 140 ms on the exit curve still yields
  // faster than the 320 ms entrance.
  let exitMs = $state(motionMs("fast"));
  const phase = $derived(leaving ? "slide-out" : "slide-in");

  let sheet: HTMLDivElement | undefined = $state();
  /**
   * Where an interrupted slide resumes from. Toggling the dock mid-slide
   * (⌃` twice, or Hide while it is still rising) swaps the animation, which
   * would restart from its keyframe's own start: a fully hidden sheet
   * snapping back into view, or a rising one snapping open before it sinks.
   * Instead the next slide starts where the sheet is (`--gp-dock-from`).
   */
  let slideFrom = $state<number | null>(null);
  let pendingSlideFrom: number | null = null;

  /** The sheet's offset while a slide is in flight, or null when it is at rest. */
  function inFlightOffset(): number | null {
    const el = sheet;
    if (!el || !el.getClientRects().length) return null;
    if (!el.getAnimations().some((animation) => animation.playState === "running")) return null;
    const matrix = new DOMMatrixReadOnly(getComputedStyle(el).transform);
    if (isRightDocked) {
      const x = matrix.m41;
      return x > 0.5 && x < el.offsetWidth - 0.5 ? Math.round(x) : null;
    }
    const y = matrix.m42;
    return y > 0.5 && y < el.offsetHeight - 0.5 ? Math.round(y) : null;
  }

  /**
   * Focus the dock took is given back when it closes. Hidden is display:none,
   * so focus left on the shell (or the Hide button) would sit in an invisible
   * subtree: the browser drops it to <body> and the reader loses their place.
   * The status-bar pill is never the target: focusing it opens its menu.
   */
  let returnFocusTo: HTMLElement | null = null;
  // svelte-ignore state_referenced_locally
  // Justified: like `wasOpen`, only ever compared with the next value.
  let preWasOpen = open;

  // Before the DOM changes: once `open` flips the sheet may already be
  // display:none, with no position left to read and focus already dropped.
  $effect.pre(() => {
    const isOpen = open;
    untrack(() => {
      if (isOpen === preWasOpen) return;
      preWasOpen = isOpen;
      pendingSlideFrom = inFlightOffset();
      const active = document.activeElement;
      if (isOpen) {
        returnFocusTo =
          active instanceof HTMLElement && active !== document.body && !host?.contains(active) && !active.closest(DOCK_TRIGGER)
            ? active
            : null;
        return;
      }
      if (!(active instanceof HTMLElement) || !host?.contains(active)) return;
      const target = returnFocusTo;
      returnFocusTo = null;
      if (target?.isConnected && target.getClientRects().length && !target.closest(DOCK_TRIGGER)) {
        target.focus({ preventScroll: true });
      } else {
        active.blur();
      }
    });
  });

  $effect(() => {
    const isOpen = open;
    untrack(() => {
      if (isOpen === wasOpen) return;
      wasOpen = isOpen;
      slideFrom = pendingSlideFrom;
      pendingSlideFrom = null;
      if (leaveTimer) clearTimeout(leaveTimer);
      leaveTimer = null;
      exitMs = motionMs("fast");
      if (isOpen || exitMs === 0) {
        leaving = false;
        return;
      }
      leaving = true;
      leaveTimer = setTimeout(() => {
        leaving = false;
        leaveTimer = null;
      }, exitMs);
    });
  });

  /*
   * A floating dock closes on a pointerdown outside it. Only while it floats
   * and is open: docked, it owns a row and a click elsewhere is no reason to
   * hide a running shell. Menus the panel opened are portaled to <body>, and
   * the status bar's terminal pill is the dock's own trigger, so both count as
   * inside (ui/panelDismiss.ts); the popover owner does the judging.
   */
  /** The dock's own toggle: the terminal pill in the view bar and its menu. */
  const DOCK_TRIGGER = "[data-terminal-pill], [data-terminal-pill-menu]";

  const dockDismissOptions = $derived<PopoverOptions>({
    dismiss: {
      ...floatingPanelDismiss("[data-terminal-dock]", DOCK_TRIGGER),
      pointer: overlay && open && !leaving ? "pointerdown" : "none",
    },
    onDismiss: () => onClose(),
  });

  function openInCodeView(path: string, line: number | null) {
    clearExplorerBrowseFolder();
    requestReveal(path, line, null);
    repoStore.selectFilePath(path);
    repoStore.setActiveTab("code");
  }

  /**
   * Opens a cross-repo or read-only browse-folder file from a split pane in
   * the main Code view. Owned by the dock so TerminalPanel stays decoupled
   * from `repoStore`.
   */
  async function openExternalInCodeView(
    rootPath: string,
    filePath: string,
    line: number | null,
    folderMode: boolean,
  ): Promise<void> {
    if (!rootPath || !filePath) return;
    if (folderMode) {
      try {
        const listing = await listFolderFiles(rootPath);
        repoStore.selectFilePath(null);
        setExplorerBrowseFolder({
          folderPath: listing.folderPath,
          sourceRepoPath: $currentRepoPath,
          truncated: listing.truncated,
        });
        if (line !== null) requestReveal(filePath, line, null);
        repoStore.selectFilePath(filePath);
        repoStore.setActiveTab("code", "explorer");
      } catch (err: unknown) {
        toastStore.error(formatError(err));
      }
      return;
    }
    const opened = await repoStore.openRepo(rootPath);
    if (!opened) return;
    const activePath = get(currentRepoPath);
    if (!activePath || !sameRepo(activePath, rootPath, { caseInsensitive: isCaseInsensitiveFs() })) {
      return;
    }
    clearExplorerBrowseFolder();
    if (line !== null) requestReveal(filePath, line, null);
    repoStore.selectFilePath(filePath);
    repoStore.setActiveTab("code", "explorer");
  }

  /** The docked Explorer's way to the full Explorer page. */
  function openExplorerPage() {
    repoStore.setActiveTab("code", "explorer");
  }

  async function addAgentWorktree(
    target: MutationTarget,
    targetPath: string,
    newBranch: string,
  ): Promise<{ ok: true; path: string } | { ok: false; error: string | null }> {
    const outcome = await repoStore.addWorktree(
      {
        targetPath,
        newBranch,
        startPoint: null,
        detach: false,
        cowCaches: true,
        runHooks: false,
        zeroCopyDevmap: false,
        seedDevmap: true,
        sparsePaths: null,
      },
      target,
      true,
    );
    if (!outcome.ok) {
      if (outcome.refused) {
        reportFailure(outcome, "Couldn't create the isolated worktree");
        return { ok: false, error: null };
      }
      return { ok: false, error: outcome.error ?? "it did not complete." };
    }
    for (const notice of worktreeSetupNotices(outcome.output ?? {}, "create")) {
      toastStore.warning(notice);
    }
    return { ok: true, path: outcome.output?.path ?? targetPath };
  }

  let host: HTMLDivElement | undefined = $state();
  let dragging = $state(false);
  /** Height and width of the workspace container the dock shares with the view, for ceilings. */
  let containerHeight = $state(0);
  let containerWidth = $state(0);
  /**
   * The height a pointer drag is asking for, held locally until the drag ends.
   *
   * Writing the store per pointermove meant a synchronous localStorage write
   * and an interfaceStore publish per frame — and every subscriber of that
   * store (App's zoom, the graph's palette, …) re-ran with it. The drag
   * renders from this value and commits once on pointerup/pointercancel.
   * Null whenever no drag is in flight; the keyboard path never uses it.
   */
  let dragHeight = $state<number | null>(null);
  let dragWidth = $state<number | null>(null);
  let snappedDetent = $state<number | null>(null);
  let lastWidthDragMovedAt = 0;

  // The stored height is a request; what renders also respects the room the
  // window actually has, so a dock sized on a large display cannot swallow
  // the view when the same preference is restored on a small one.
  let heightCeiling = $derived(
    fitTerminalDockHeight(TERMINAL_DOCK_MAX_HEIGHT, containerHeight, expanded ? 0 : 160),
  );
  let height = $derived(
    expanded
      ? fitTerminalDockHeight(TERMINAL_DOCK_MAX_HEIGHT, containerHeight, 0)
      : dragHeight !== null
        ? fitTerminalDockHeight(dragHeight, containerHeight)
        : fitTerminalDockHeight($interfaceStore.terminalDockHeight, containerHeight),
  );

  // What the box is given: the same height as CSS, resolved against the column in
  // the layout pass, so a window resize moves its height with its width (one fit).
  let cssHeight = $derived(
    renderedTerminalDockCssHeight(expanded, dragHeight, $interfaceStore.terminalDockHeight),
  );

  let widthCeiling = $derived(
    fitTerminalDockWidth(
      TERMINAL_DOCK_MAX_WIDTH,
      containerWidth,
      expanded ? 0 : TERMINAL_DOCK_MIN_VIEW_WIDTH,
    ),
  );
  let width = $derived(
    expanded
      ? fitTerminalDockWidth(TERMINAL_DOCK_MAX_WIDTH, containerWidth, 0)
      : dragWidth !== null
        ? fitTerminalDockWidth(dragWidth, containerWidth)
        : resolveTerminalDockWidth(
            $interfaceStore.terminalDockWidth,
            $interfaceStore.terminalDockWidthRatio,
            containerWidth,
          ),
  );
  let cssWidth = $derived(
    renderedTerminalDockCssWidth(
      expanded,
      dragWidth,
      $interfaceStore.terminalDockWidth,
      $interfaceStore.terminalDockWidthRatio,
      containerWidth,
    ),
  );
  let activeWidthPreset = $derived(
    expanded ? null : activeTerminalDockPreset(width, containerWidth),
  );
  const EMPTY_WIDTH_PRESETS: readonly { id: TerminalDockWidthPreset; label: string; title: string }[] = [
    { id: "compact", label: "Compact", title: "Compact width (360px)" },
    { id: "split", label: "Split", title: "Split-pane width (720px)" },
    { id: "wide", label: "Wide", title: "Wide width (60% of workspace)" },
  ];

  /*
   * A double-click on the page above the dock, or on the page tab bar, hides
   * the dock, so the page is one gesture away in either mode; the shell keeps
   * running, as with the hide button. Heard on the document in the capture
   * phase, so a page that stops its own double-click cannot keep the dock up,
   * and scoped to the column the dock shares with the view plus the view bar
   * (`data-viewbar`). The dock, its pill, menus, text fields and the sidebar
   * do not count, and neither does the empty space of the tab bar: that is a
   * window drag region, where the double-click zooms the window instead
   * (ui/panelDismiss.ts).
   */
  $effect(() => {
    const column = host?.parentElement;
    if (!column || !open) return;
    const scope = { panel: "[data-terminal-dock]", trigger: DOCK_TRIGGER, column, page: "[data-viewbar]" };
    const onDoubleClick = (event: MouseEvent) => {
      if (isWindowDragDoubleClick(event.composedPath())) return;
      if (pageDoubleClickHidesPanel(event.target, scope)) onClose();
    };
    document.addEventListener("dblclick", onDoubleClick, true);
    return () => document.removeEventListener("dblclick", onDoubleClick, true);
  });

  $effect(() => {
    const parent = host?.parentElement;
    if (!parent || typeof ResizeObserver === "undefined") return;
    return observeResize(parent, ([entry]) => {
      containerHeight = entry.contentRect.height;
      containerWidth = entry.contentRect.width;
    });
  });

  function startDrag(event: PointerEvent) {
    const startHeight = height;
    // The capture, the inverted delta and the clamp are ui/paneHeight's, shared
    // with the commit details pane; the release commits what the drag showed.
    const started = startPaneDrag(event, startHeight, TERMINAL_DOCK_BOUNDS, {
      onHeight: (px) => (dragHeight = px),
      onEnd: () => {
        commitDragHeight();
        dragging = false;
      },
    });
    if (!started) return;
    // Collapsing out of the expanded state starts the drag from what was on
    // screen; like every other drag height, it reaches the store on release.
    dragHeight = expanded ? clampTerminalDockHeight(startHeight) : null;
    expanded = false;
    dragging = true;
  }

  /** One store write per drag, not one per pointermove. */
  function commitDragHeight() {
    if (dragHeight === null) return;
    interfaceStore.setTerminalDockHeight(dragHeight);
    dragHeight = null;
  }

  function handleSeparatorKey(event: KeyboardEvent) {
    const currentHeight = height;
    const next = nudgedPaneHeight(event.key, currentHeight, TERMINAL_DOCK_RESIZE_STEP);
    if (next === null) return;
    if (expanded) expanded = false;
    event.preventDefault();
    interfaceStore.setTerminalDockHeight(next);
  }

  /** Commit right-dock width and workspace proportion in a single store write. */
  function commitDockWidth(px: number) {
    const fitted = fitTerminalDockWidth(px, containerWidth);
    interfaceStore.setTerminalDockWidth(fitted, terminalDockWidthRatioFor(fitted, containerWidth));
  }

  /** One store write per horizontal drag, not one per pointermove. */
  function commitDragWidth() {
    if (dragWidth === null) return;
    const finalWidth = dragWidth;
    dragWidth = null;
    snappedDetent = null;
    commitDockWidth(finalWidth);
  }

  function startWidthDrag(event: PointerEvent) {
    if (event.button !== 0) return;
    event.preventDefault();
    const startX = event.clientX;
    const startWidth = width;
    const handle = event.currentTarget as HTMLElement;
    handle.setPointerCapture(event.pointerId);
    let moved = false;

    dragWidth = expanded ? clampTerminalDockWidth(startWidth) : startWidth;
    snappedDetent = null;
    expanded = false;
    dragging = true;

    const move = (moveEvent: PointerEvent) => {
      const delta = startX - moveEvent.clientX;
      if (Math.abs(delta) > 2) moved = true;
      const raw = fitTerminalDockWidth(startWidth + delta, containerWidth);
      const snapped = snapTerminalDockWidth(raw, { bypass: moveEvent.altKey });
      dragWidth = fitTerminalDockWidth(snapped.width, containerWidth);
      snappedDetent = snapped.snappedTo;
    };
    const end = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", end);
      handle.removeEventListener("pointercancel", end);
      if (handle.hasPointerCapture?.(event.pointerId)) {
        handle.releasePointerCapture(event.pointerId);
      }
      if (moved) {
        lastWidthDragMovedAt = Date.now();
        commitDragWidth();
      } else {
        dragWidth = null;
        snappedDetent = null;
      }
      dragging = false;
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", end);
    handle.addEventListener("pointercancel", end);
  }

  function resetDockWidth() {
    if (Date.now() - lastWidthDragMovedAt <= 250) return;
    if (expanded) expanded = false;
    dragWidth = null;
    snappedDetent = null;
    commitDockWidth(TERMINAL_DOCK_DEFAULT_WIDTH);
  }

  function handleWidthSeparatorKey(event: KeyboardEvent) {
    const next = nudgedTerminalDockWidth(event.key, width, TERMINAL_DOCK_RESIZE_STEP);
    if (next === null) return;
    if (expanded) expanded = false;
    event.preventDefault();
    commitDockWidth(next);
  }

  function selectWidthPreset(preset: TerminalDockWidthPreset) {
    if (expanded) expanded = false;
    dragWidth = null;
    snappedDetent = null;
    commitDockWidth(terminalDockPresetWidth(preset, containerWidth));
  }

  function toggleDockPosition() {
    const next = $interfaceStore.terminalDockPosition === "right" ? "bottom" : "right";
    interfaceStore.setTerminalDockPosition(next);
  }

  onDestroy(() => {
    if (leaveTimer) clearTimeout(leaveTimer);
    // A dock torn down mid-drag still keeps the size the reader chose.
    commitDragHeight();
    commitDragWidth();
    dragging = false;
  });
</script>

{#if mounted}
  <!-- Hidden, never unmounted: display:none pauses rendering, not the shell. -->
  <!-- The row (or, floating, the frame) holds the dock's height; the sheet
       inside carries the surface and does the sliding. The row does not clip:
       the workspace column around it already does (App.svelte), so the
       floating sheet keeps its shadow while the slide still ends at the
       column's bottom edge rather than over the status bar. -->
  <div
    bind:this={host}
    use:popover={dockDismissOptions}
    class="flex flex-col {overlay ? 'absolute inset-x-0 bottom-0' : 'shrink-0'}"
    class:h-full={isRightDocked}
    class:gp-pane={isRightDocked}
    class:hidden={!open && !leaving}
    style="{isRightDocked ? `width: ${cssWidth}` : `height: ${cssHeight}`}; --gp-dock-exit-ms: {exitMs}ms;{overlay ? ` z-index: ${LAYERS.STICKY};` : ''}"
    data-waylode-moddable="true"
    data-waylode-region="terminal-dock"
    data-terminal-dock
    data-dock-mode={overlay ? "overlay" : "docked"}
    data-dock-position={overlay ? "overlay" : $interfaceStore.terminalDockPosition}
  >
  <div
    bind:this={sheet}
    class="gp-dock-motion relative flex flex-col flex-1 min-h-0 overflow-hidden {isRightDocked ? 'rounded-l-lg' : 'rounded-t-lg'} bg-surfaceHover {overlay ? 'shadow-float' : ''}"
    style:--gp-dock-from={slideFrom === null ? undefined : `${slideFrom}px`}
    data-dock-sheet
    data-phase={phase}
  >
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <!-- Justified: the WAI-ARIA window-splitter pattern, the same one the
         sidebar's resize handle uses — a focusable `separator` carrying
         aria-valuenow/min/max, which the spec defines as interactive
         precisely because it is focusable. The rule treats every `separator`
         as non-interactive. -->
    {#if isRightDocked}
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the dock"
        aria-valuenow={width}
        aria-valuemin={TERMINAL_DOCK_MIN_WIDTH}
        aria-valuemax={widthCeiling}
        data-testid="terminal-dock-width-separator"
        title="Drag to resize · double-click to reset · ←/→ to nudge · hold Alt to bypass snap"
        tabindex="0"
        onpointerdown={startWidthDrag}
        ondblclick={resetDockWidth}
        onkeydown={handleWidthSeparatorKey}
        style:z-index={LAYERS.STICKY}
        class="absolute inset-y-0 left-0 w-1.5 cursor-col-resize select-none hover:bg-accent/40 focus-visible:bg-accent/50 focus-visible:outline-hidden transition-colors {dragging
          ? 'bg-accent/50'
          : ''}"
      ></div>
      {#if dragging && dragWidth !== null}
        <div
          data-testid="terminal-dock-width-readout"
          style:z-index={LAYERS.STICKY}
          class="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 px-2 py-0.5 rounded-full bg-surface border border-border shadow-float text-micro font-mono tabular-nums text-textPrimary flex items-center gap-1.5 select-none"
        >
          <span>{width}px</span>
          {#if snappedDetent === TERMINAL_DOCK_DEFAULT_WIDTH}
            <span class="text-accent font-sans">Default</span>
          {:else if snappedDetent === TERMINAL_DOCK_SPLIT_WIDTH}
            <span class="text-accent font-sans">Split</span>
          {/if}
        </div>
      {/if}
    {:else}
      <div
        role="separator"
        aria-orientation="horizontal"
        aria-label="Resize the dock"
        aria-valuenow={height}
        aria-valuemin={TERMINAL_DOCK_MIN_HEIGHT}
        aria-valuemax={heightCeiling}
        title="Drag to resize · ↑/↓ to nudge"
        tabindex="0"
        onpointerdown={startDrag}
        onkeydown={handleSeparatorKey}
        class="h-1.5 shrink-0 cursor-row-resize hover:bg-accent/40 focus-visible:bg-accent/50 focus-visible:outline-hidden transition-colors {dragging
          ? 'bg-accent/50'
          : ''}"
      ></div>
    {/if}

    {#if hostedTabs.length === 0}
    <div class="h-7 shrink-0 px-2.5 flex items-center gap-2 select-none">
      {#if isRightDocked}
        <PanelRight size={12} class="text-accent shrink-0" />
      {:else}
        <PanelBottom size={12} class="text-accent shrink-0" />
      {/if}
      <span class="text-meta font-medium text-textPrimary">Dock</span>
      <div class="flex-1"></div>
      {#if isRightDocked && width >= TERMINAL_DOCK_PRESETS_MIN_WIDTH}
        <div
          class="gp-segmented shrink-0"
          role="group"
          aria-label="Dock width presets"
          data-testid="dock-width-presets"
        >
          {#each EMPTY_WIDTH_PRESETS as preset (preset.id)}
            <button
              type="button"
              aria-pressed={activeWidthPreset === preset.id}
              data-active={activeWidthPreset === preset.id ? "true" : "false"}
              data-testid="dock-width-preset-{preset.id}"
              class="gp-seg-btn text-micro!"
              title={preset.title}
              onclick={() => selectWidthPreset(preset.id)}
            >{preset.label}</button>
          {/each}
        </div>
      {/if}
      {#if !overlay}
        <button
          type="button"
          onclick={toggleDockPosition}
          class="gp-icon-btn" data-size="sm"
          data-testid="dock-position-toggle"
          title={isRightDocked ? "Move dock to bottom" : "Move dock to right"}
          aria-label={isRightDocked ? "Move dock to bottom" : "Move dock to right"}
        >
          {#if isRightDocked}<PanelBottom size={13} />{:else}<PanelRight size={13} />{/if}
        </button>
      {/if}
      <button
        type="button"
        onclick={onClose}
        class="gp-icon-btn" data-size="sm"
        title="Hide the dock ({shortcutTextLabel('⌃`', $hostPlatform.os)}) — sessions keep running"
        aria-label="Hide the dock"
      >
        {#if isRightDocked}<ChevronRight size={13} />{:else}<ChevronDown size={13} />{/if}
      </button>
    </div>
    {/if}

    <div class="flex-1 min-h-0 relative">
      {#each hostedTabs as tab (tab.id)}
        <!-- Absolute so a hidden sibling keeps its box: a panel laid out at
             zero height would reflow its xterm to a 1-row grid. -->
        <div
          class="absolute inset-0 flex flex-col"
          class:hidden={tab.id !== $repoStore.activeTabId}
          data-terminal-host={tab.id}
        >
          <LazyView
            {load}
            name="the terminal"
            props={{
              repoPath: tab.path,
              visible: open && tab.id === $repoStore.activeTabId,
              dockDragging: dragging,
              onClose,
              expanded,
              onToggleExpanded: () => (expanded = !expanded),
              dockMode: overlay ? "overlay" : "docked",
              onToggleDockMode: () => panelModes.toggle("dock"),
              dockPosition: overlay ? "overlay" : $interfaceStore.terminalDockPosition,
              onToggleDockPosition: overlay ? undefined : toggleDockPosition,
              dockWidth: isRightDocked ? width : undefined,
              activeWidthPreset: isRightDocked ? activeWidthPreset : null,
              onSelectWidthPreset: isRightDocked ? selectWidthPreset : undefined,
              onGoToSession: goToSession,
              onOpenInCodeView: openInCodeView,
              onOpenExternalInCodeView: openExternalInCodeView,
              onOpenExplorerPage: openExplorerPage,
              onCreateAgentWorktree: (targetPath: string, newBranch: string) =>
                addAgentWorktree({ tabId: tab.id, path: tab.path }, targetPath, newBranch),
              checkouts: $repoStore.openTabs,
            }}
          />
        </div>
      {/each}
    </div>
  </div>
  </div>
{/if}
