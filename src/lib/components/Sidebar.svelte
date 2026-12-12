<script lang="ts" module>
  import type { StatusDashboard } from "../files/fileStatus";

  export type WorkingTreeSegmentKind = "staged" | "unstaged" | "untracked" | "conflict";

  export interface WorkingTreeSegment {
    kind: WorkingTreeSegmentKind;
    count: number;
    /** Share of the filled track. Zero-length when the tree is clean. */
    percent: number;
  }

  /** Staged, unstaged, untracked, then conflicts — the counts summarizeStatuses already publishes. */
  export function workingTreeSegments(
    summary: Pick<StatusDashboard, "staged" | "unstaged" | "untracked" | "conflicted">,
  ): WorkingTreeSegment[] {
    const parts: { kind: WorkingTreeSegmentKind; count: number }[] = [
      { kind: "staged", count: summary.staged },
      { kind: "unstaged", count: summary.unstaged },
      { kind: "untracked", count: summary.untracked },
      { kind: "conflict", count: summary.conflicted },
    ];
    const total = parts.reduce((sum, part) => sum + part.count, 0);
    if (total <= 0) return [];
    return parts
      .filter((part) => part.count > 0)
      .map((part) => ({ ...part, percent: (part.count / total) * 100 }));
  }

  /** Same hues as statusBadgeClass, solid so a 6px track stays readable. */
  export function workingTreeSegmentClass(kind: WorkingTreeSegmentKind): string {
    switch (kind) {
      case "staged":
        return "bg-ok";
      case "unstaged":
        return "bg-warn";
      case "untracked":
        return "bg-info";
      case "conflict":
        return "bg-danger";
    }
  }

  export function workingTreeSegmentLabel(kind: WorkingTreeSegmentKind, count: number): string {
    const name = kind === "conflict" ? (count === 1 ? "conflict" : "conflicts") : kind;
    return `${count} ${name}`;
  }
</script>

<script lang="ts">
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { LAYERS } from "../ui/layers";
  import { displayName } from "../repos/paths";
  import { repoScope } from "../repos/repoScope.svelte";
  import BranchList from "./BranchList.svelte";
  import CommitComposer from "./CommitComposer.svelte";
  import AgentCommitMenu from "./AgentCommitMenu.svelte";
  import WorktreesPanel from "./WorktreesPanel.svelte";
  import TrustExtensionBanner from "./TrustExtensionBanner.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import VirtualList from "./VirtualList.svelte";
  import LazyView from "./LazyView.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { loadGettingStartedChecklist } from "./lazyLoaders";
  import { gettingStartedStore } from "../tools/gettingStartedStore";
  import { loadSlotHost } from "./lazyLoaders";
  import SidebarViewSwitch from "./SidebarViewSwitch.svelte";
  import PaneResizeMenu from "./PaneResizeMenu.svelte";
  import { panelId, tabId } from "../dom/tablist";
  import { formatPathParts } from "../files/formatPath";
  import { hasUnstagedChanges, statusForSide, summarizeStatuses, uniqueRowKeys } from "../files/fileStatus";
  import {
    layoutStore,
    loadSections,
    readSectionsRaw,
    saveSections,
    setSidebarExplorerDocked,
    sidebarNavStore,
    type SidebarSections,
    type SidebarView,
  } from "../sidebar/layoutStore";
  import {
    SIDEBAR_COLLAPSED_WIDTH,
    SIDEBAR_DEFAULT_WIDTH,
    SIDEBAR_MAX_WIDTH,
    SIDEBAR_MIN_WIDTH,
    SIDEBAR_RESIZE_STEP,
  } from "../sidebar/metrics";
  import {
    TriangleAlert,
    Archive,
    ArrowDownToLine,
    ArrowUpFromLine,
    CircleCheck,
    ChevronDown,
    ChevronRight,
    CloudDownload,
    FolderGit2,
    FolderTree,
    GitBranch,
    GitGraph,
    LoaderCircle,
    Minus,
    PanelLeftClose,
    PanelLeftOpen,
    Pin,
    PinOff,
    Plus,
    Search,
    Undo2,
  } from "@lucide/svelte";
  import { askConfirm } from "../stores/modalStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import ScrollCue from "./ScrollCue.svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { resolveRowHeight } from "../ui/density";
  import { effectiveCssScale } from "../ui/uiScale";
  import { prefersReducedMotion } from "../motion/easing";
  import { onDestroy, tick, untrack } from "svelte";
  import { motionExitMs, motionMs } from "../motion/tokens";
  import { slideDocked } from "../sidebar/dockedSlide";
  import { panelModes } from "../ui/panelMode";
  import { floatingPanelDismiss } from "../ui/panelDismiss";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../ui/popover";
  import { portal } from "../dom/portal";
  import { focusAdjacentToMenuOpener } from "../ui/focusTrap";
  import { confirmAndDiscardFile } from "../files/discardFile";
  import { springEasing } from "../ui/transitions";

  /* --- Mode, collapse and the slide ------------------------------------------ */

  let overlay = $derived($panelModes.sidebar === "overlay");
  let collapsed = $derived($layoutStore.collapsed);
  async function handleForcePush() {
    pushMenuOpen = false;
    const target = repoStore.captureTarget();
    const branch = $repoStore.currentBranch ?? "current branch";
    const confirmed = await askConfirm({
      title: "Force push (with lease)",
      message: `Force push "${branch}" to its upstream using --force-with-lease --force-if-includes? This overwrites remote history if no unseen commits arrived on the remote.`,
      confirmLabel: "Force push",
      destructive: true,
    });
    if (!confirmed) return;
    const outcome = await repoStore.push(undefined, undefined, true, target);
    reportFailure(outcome, "Couldn't force push");
  }

  /**
   * What the docked column draws. It follows `collapsed` at once on an expand
   * (the column widens first, then the panel slides in) and a beat late on a
   * collapse (the panel slides out, then the column narrows), so the workspace
   * reflows once either way and never while the panel is moving. The slide is
   * transform and opacity only (dockedSlide.ts).
   */
  let shownCollapsed = $state($layoutStore.collapsed);
  let dockedAside = $state<HTMLElement | null>(null);
  let wasCollapsed = $layoutStore.collapsed;
  let activeSlide: Animation | null = null;
  /** Bumped whenever a slide is cancelled or replaced, so a late finish cannot act on a stale one. */
  let slideGeneration = 0;

  function endSlide() {
    slideGeneration += 1;
    activeSlide?.cancel();
    activeSlide = null;
  }

  function followCollapsed(next: boolean, floating: boolean) {
    const changed = next !== wasCollapsed;
    wasCollapsed = next;
    endSlide();
    // Nothing to play: no change, a floating panel (it has its own transition),
    // a column being dragged, or no column mounted yet.
    if (!changed || floating || dragging || !dockedAside) {
      shownCollapsed = next;
      return;
    }
    const generation = slideGeneration;
    const travel = $layoutStore.width - SIDEBAR_COLLAPSED_WIDTH;
    if (!next) {
      shownCollapsed = false;
      void tick().then(() => {
        if (generation === slideGeneration && dockedAside) {
          activeSlide = slideDocked(dockedAside, "in", travel, () => {});
        }
      });
      return;
    }
    activeSlide = slideDocked(dockedAside, "out", travel, () => {
      if (generation !== slideGeneration) return;
      shownCollapsed = true;
      void tick().then(() => {
        if (generation === slideGeneration && dockedAside) {
          activeSlide = slideDocked(dockedAside, "settle", 0, () => {});
        }
      });
    });
  }

  $effect(() => {
    const next = collapsed;
    const floating = overlay;
    untrack(() => followCollapsed(next, floating));
  });

  function toggleCollapsed() {
    layoutStore.toggleCollapsed();
  }

  function toggleMode() {
    panelModes.toggle("sidebar");
  }

  /** Escape closes a floating panel, unless something inside it (a menu) took the key. */
  function escapeCloses(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || !overlay || collapsed) return;
    const target = event.target;
    if (!(target instanceof Element) || !target.closest("[data-sidebar-panel]")) return;
    layoutStore.toggleCollapsed();
  }

  /*
   * A pointerdown outside the floating panel closes it. Menus the panel opened
   * are portaled to <body>, so "inside" is a selector over the panel and every
   * floating layer (ui/panelDismiss.ts), judged by the popover owner.
   */
  const panelDismissOptions: PopoverOptions = {
    dismiss: floatingPanelDismiss("[data-sidebar-panel]"),
    onDismiss: () => {
      if (overlay && !collapsed) layoutStore.toggleCollapsed();
    },
  };

  const slideEase = springEasing("spatial");

  /* --- Push split-button menu ------------------------------------------------ */

  let pushMenuOpen = $state(false);
  let pushMenuAnchorEl = $state<HTMLElement | null>(null);
  let expandedPushTriggerEl = $state<HTMLButtonElement | null>(null);
  let collapsedPushTriggerEl = $state<HTMLButtonElement | null>(null);

  $effect(() => {
    void $currentRepoPath;
    pushMenuOpen = false;
  });

  function openPushMenu(anchor: HTMLElement | null) {
    if ($repoStore.isLoading || !anchor) return;
    pushMenuAnchorEl = anchor;
    pushMenuOpen = true;
  }

  function closePushMenu(restoreFocus = false) {
    const anchor = pushMenuAnchorEl;
    pushMenuOpen = false;
    if (restoreFocus && anchor) restoreFocusTo(anchor);
  }

  function toggleExpandedPushMenu() {
    if (pushMenuOpen) closePushMenu();
    else openPushMenu(expandedPushTriggerEl);
  }

  const pushMenuPopover = $derived<PopoverOptions>({
    anchor: {
      kind: "element",
      element: pushMenuAnchorEl,
      gap: 4,
      place: "below",
      align: "end",
    },
    dismiss: {
      inside: "[data-push-menu], [data-push-menu-trigger]",
      pointer: "pointerdown",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture",
    },
    onDismiss: (reason) => closePushMenu(reason === "escape"),
  });

  /** The floating panel rises out of the rail's edge: transform and opacity only. */
  function panelIn(_node: Element) {
    return {
      duration: motionMs("base"),
      easing: slideEase,
      css: (t: number, u: number) => `opacity: ${t}; transform: translate3d(${-u * 100}%, 0, 0)`,
    };
  }

  /** Leaves in an exit: opacity only, shorter than the entrance. */
  function panelOut(_node: Element) {
    return { duration: motionExitMs("base"), css: (t: number) => `opacity: ${t}` };
  }

  onDestroy(() => {
    endSlide();
    setSidebarExplorerDocked(false);
  });

  // An agent can touch thousands of files in one pass. Each list is a
  // VirtualList over fixed-height rows inside a box that grows with the list up
  // to MAX_LIST_ROWS rows and then scrolls, so the DOM holds a window of rows
  // however many files changed. CHANGE_ROW_HEIGHT includes the 2px gap the rows
  // used to get from space-y-0.5; windowing positions rows by this number, so a
  // row must not wrap or grow past it.
  const CHANGE_ROW_HEIGHT = $derived(
    resolveRowHeight("sidebarChange", $interfaceStore.density, $effectiveCssScale),
  );
  const MAX_LIST_ROWS = 14;
  const listHeight = (count: number) => Math.min(count, MAX_LIST_ROWS) * CHANGE_ROW_HEIGHT;

  /* --- Persisted shell + section state ------------------------------------ */

  const loadSidebarExplorer = () => import("./SidebarExplorerPane.svelte");
  const loadSidebarGraph = () => import("./SidebarGraphPane.svelte");
  let sidebarView = $derived<SidebarView>($sidebarNavStore.view);
  let explorerMounted = $state($sidebarNavStore.view === "files");

  $effect(() => {
    if (sidebarView === "files") explorerMounted = true;
    setSidebarExplorerDocked(
      Boolean($currentRepoPath && !overlay && !collapsed && sidebarView === "files"),
      $currentRepoPath ?? null,
    );
  });

  function selectSidebarView(view: SidebarView) {
    sidebarNavStore.setView(view);
  }

  function selectRailView(view: SidebarView) {
    sidebarNavStore.setView(view);
    if (collapsed) layoutStore.toggleCollapsed();
  }

  let activeFileDragSeq = 0;
  let loadedDropZones: import("../terminal/dropZoneRegistry").DropZoneRegistry | null = null;

  $effect(() => {
    if ($currentRepoPath && !loadedDropZones) {
      void import("../terminal/dropZoneRegistry").then(({ terminalDropZones }) => {
        loadedDropZones = terminalDropZones;
      });
    }
  });

  function startSidebarFileDrag(event: DragEvent, relPath: string) {
    const base = ($repoStore.currentPath ?? "").replace(/[\\/]+$/, "");
    const sep = base.includes("\\") ? "\\" : "/";
    const fullPath = base ? `${base}${sep}${relPath}` : relPath;
    event.dataTransfer?.setData("application/x-waylode-filepath", fullPath);
    event.dataTransfer?.setData("text/plain", relPath);
    if (event.dataTransfer) event.dataTransfer.effectAllowed = "copy";
    const seq = ++activeFileDragSeq;
    if (loadedDropZones) {
      loadedDropZones.beginInAppDrag([fullPath], true);
      return;
    }
    void import("../terminal/dropZoneRegistry").then(({ terminalDropZones }) => {
      loadedDropZones = terminalDropZones;
      if (seq === activeFileDragSeq) {
        terminalDropZones.beginInAppDrag([fullPath], true);
      }
    });
  }

  function endSidebarFileDrag() {
    activeFileDragSeq += 1;
    if (loadedDropZones) {
      loadedDropZones.endInAppDrag();
      return;
    }
    void import("../terminal/dropZoneRegistry").then(({ terminalDropZones }) => {
      loadedDropZones = terminalDropZones;
      terminalDropZones.endInAppDrag();
    });
  }

  let sections = $state<SidebarSections>(loadSections(readSectionsRaw()));

  function toggleSection(key: keyof SidebarSections) {
    sections = { ...sections, [key]: !sections[key] };
    saveSections(sections);
  }

  /* --- File filter + windowed lists ---------------------------------------- */

  let fileFilter = $state("");
  let stagedScroll = $state(0);
  let unstagedScroll = $state(0);

  /* --- Resize drag ---------------------------------------------------------- */

  let dragging = $state(false);
  let dragStartX = 0;
  let dragStartWidth = 0;
  /** Set on pointerup after a real drag; dblclick inside the window is ignored. */
  let lastDragEndAt = 0;
  let bodyScroller: HTMLDivElement | undefined = $state();

  /* --- What waits below the branch list --------------------------------------
   * The branch list fills the body, so the worktrees and the change lists
   * under it start off-screen with nothing saying they exist. The body's end
   * cue names the first of them still below the fold, and choosing it brings
   * that section's heading to the top, clear of the top fade.
   */
  let worktreesSection: HTMLDivElement | undefined = $state();
  let changesSection: HTMLDivElement | undefined = $state();
  let sectionBelow = $state<{ label: string; el: HTMLElement } | null>(null);

  /** The body's cue band plus its ramp, in px: the strip a fade hides. */
  function cueReservePx(el: HTMLElement): number {
    const cs = getComputedStyle(el);
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
    const band = parseFloat(cs.getPropertyValue("--gp-sidebar-cue-band")) || 2;
    const ramp = parseFloat(cs.getPropertyValue("--gp-sidebar-cue-ramp")) || 0.5;
    return (band + ramp) * rem;
  }

  function measureSectionBelow() {
    const scroller = bodyScroller;
    if (!scroller) {
      sectionBelow = null;
      return;
    }
    const visibleEnd = scroller.getBoundingClientRect().bottom - cueReservePx(scroller);
    const sections: [string, HTMLElement | undefined][] = [
      ["Worktrees", worktreesSection],
      ["Changes", changesSection],
    ];
    const next = sections.find(([, el]) => el && el.getBoundingClientRect().top >= visibleEnd);
    const found = next ? { label: next[0], el: next[1] as HTMLElement } : null;
    if (found?.label !== sectionBelow?.label || found?.el !== sectionBelow?.el) sectionBelow = found;
  }

  $effect(() => {
    const scroller = bodyScroller;
    const watched = [worktreesSection, changesSection].filter((el): el is HTMLDivElement => !!el);
    if (!scroller) return;
    let frame = 0;
    const schedule = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        measureSectionBelow();
      });
    };
    // Sections move when anything above them changes height (the branch list
    // loading, a worktree row appearing), so their own sizes are watched too.
    const ro = new ResizeObserver(schedule);
    ro.observe(scroller);
    for (const el of watched) ro.observe(el);
    scroller.addEventListener("scroll", schedule, { passive: true });
    schedule();
    return () => {
      if (frame) cancelAnimationFrame(frame);
      ro.disconnect();
      scroller.removeEventListener("scroll", schedule);
    };
  });

  function revealSectionBelow() {
    const scroller = bodyScroller;
    const el = sectionBelow?.el;
    if (!scroller || !el) return;
    const top = scroller.scrollTop + el.getBoundingClientRect().top - scroller.getBoundingClientRect().top - cueReservePx(scroller);
    scroller.scrollTo({ top: Math.max(0, top), behavior: prefersReducedMotion() ? "auto" : "smooth" });
  }

  /* --- Repository switch -----------------------------------------------------
   * The sidebar is mounted once per window, so a tab switch re-points the store
   * it reads and nothing else. The filter text, how far each list was scrolled
   * and how far the body was scrolled belong to the repository being left; the
   * persisted section flags and the width are the person's, and stay.
   */
  repoScope(
    () => $currentRepoPath,
    () => {
      fileFilter = "";
      stagedScroll = 0;
      unstagedScroll = 0;
      if (bodyScroller) bodyScroller.scrollTop = 0;
    },
  );

  /* --- Derived repo pulse --------------------------------------------------- */

  // Field stores: they notify when their value is replaced, not on every
  // publish, so the file lists below are not rebuilt by a click elsewhere.
  const statusesStore = repoStore.statuses;
  const branchesStore = repoStore.branches;
  const activeActionGroups = repoStore.activeActionGroups;
  let isFetching = $derived($activeActionGroups.has("fetch"));
  let isPulling = $derived($activeActionGroups.has("pull"));
  let isPushing = $derived($activeActionGroups.has("push"));
  let isStashing = $derived($activeActionGroups.has("stash"));
  let statuses = $derived($statusesStore);
  // One pass over the statuses for the counts and the change bar's segments.
  let statusSummary = $derived(summarizeStatuses(statuses));
  let dirtyCount = $derived(statusSummary.dirty);
  let stashDisabled = $derived($repoStore.isLoading || isStashing || dirtyCount === 0);
  let stashTitle = $derived(
    isStashing
      ? "Stashing changes…"
      : dirtyCount === 0
        ? "No local changes to stash"
        : "Stash changes",
  );
  let totalAdditions = $derived(statusSummary.additions);
  let totalDeletions = $derived(statusSummary.deletions);
  let conflictedCount = $derived(statusSummary.conflicted);
  let changeSegments = $derived(workingTreeSegments(statusSummary));
  let changeBarLabel = $derived(
    changeSegments.length === 0
      ? "No uncommitted changes"
      : changeSegments.map((segment) => workingTreeSegmentLabel(segment.kind, segment.count)).join(", "),
  );

  // The pulse strip speaks only for the checked-out branch; a remote ref or a
  // missing match must never surface someone else's counts.
  let currentBranchInfo = $derived(
    $branchesStore.find((b) => b.is_current && !b.is_remote) ?? null,
  );
  let aheadCount = $derived(currentBranchInfo?.ahead_count ?? 0);
  let behindCount = $derived(currentBranchInfo?.behind_count ?? 0);

  let query = $derived(fileFilter.trim().toLowerCase());
  let isFiltering = $derived(query.length > 0);
  let stagedFiles = $derived(statuses.filter((s) => s.is_staged).map((s) => statusForSide(s, true)));
  let unstagedFiles = $derived(statuses.filter(hasUnstagedChanges).map((s) => statusForSide(s, false)));
  let filteredStaged = $derived(
    isFiltering ? stagedFiles.filter((f) => f.path.toLowerCase().includes(query)) : stagedFiles,
  );
  let filteredUnstaged = $derived(
    isFiltering
      ? unstagedFiles.filter((f) => f.path.toLowerCase().includes(query))
      : unstagedFiles,
  );
  // Row identity for VirtualList's keyed each, unique even if a status source
  // ever reports one path twice in a list (see uniqueRowKeys).
  let stagedKeys = $derived(uniqueRowKeys(filteredStaged.map((f) => f.path)));
  let unstagedKeys = $derived(uniqueRowKeys(filteredUnstaged.map((f) => f.path)));

  function stageAll() {
    void repoStore.stageAll();
  }
  function unstageAll() {
    void repoStore.unstageAll();
  }

  let unstagedMenuPath = $state<string | null>(null);
  let unstagedMenuAnchor = $state<{ x: number; y: number } | null>(null);
  let unstagedMenuEl = $state<HTMLDivElement | null>(null);
  let unstagedMenuOpener: HTMLElement | null = null;

  function openUnstagedMenu(path: string, event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    const active = document.activeElement;
    const anchor = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
    unstagedMenuOpener =
      active instanceof HTMLElement && active !== document.body ? active : anchor;
    unstagedMenuPath = path;
    unstagedMenuAnchor = { x: event.clientX, y: event.clientY };
  }

  function closeUnstagedMenu(options?: { restoreFocus?: boolean }) {
    const opener = unstagedMenuOpener;
    unstagedMenuPath = null;
    unstagedMenuAnchor = null;
    unstagedMenuOpener = null;
    if (options?.restoreFocus) restoreFocusTo(opener);
  }

  const unstagedMenuDismissal = $derived({
    anchor: { kind: "point" as const, x: unstagedMenuAnchor?.x ?? 0, y: unstagedMenuAnchor?.y ?? 0 },
    estimate: { width: 196, height: 112 },
    revision: unstagedMenuPath ?? undefined,
    dismiss: { inside: "[data-sidebar-unstaged-menu]", resize: true, escape: "none" as const },
    onDismiss: () => closeUnstagedMenu(),
  });

  $effect(() => {
    if (!unstagedMenuPath || !unstagedMenuEl) return;
    const timer = window.setTimeout(() => {
      unstagedMenuEl?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  });

  function handleUnstagedMenuKeydown(event: KeyboardEvent) {
    if (event.key === "Tab") {
      event.preventDefault();
      if (unstagedMenuEl) focusAdjacentToMenuOpener(unstagedMenuEl, unstagedMenuOpener, event.shiftKey);
      closeUnstagedMenu();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeUnstagedMenu({ restoreFocus: true });
      return;
    }
    const items = unstagedMenuEl
      ? [...unstagedMenuEl.querySelectorAll<HTMLElement>('[role="menuitem"]')]
      : [];
    if (items.length === 0) return;
    const current = items.findIndex((item) => item === document.activeElement);
    let next: number | null = null;
    if (event.key === "ArrowDown") next = (current + 1 + items.length) % items.length;
    else if (event.key === "ArrowUp") next = (current - 1 + items.length) % items.length;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = items.length - 1;
    if (next === null) return;
    event.preventDefault();
    items[next]?.focus();
  }

  function stageFromUnstagedMenu(path: string) {
    closeUnstagedMenu();
    void repoStore.stageFile(path);
  }

  function discardFromUnstagedMenu(path: string) {
    closeUnstagedMenu();
    void confirmAndDiscardFile(path);
  }

  function pathClass(conflicted: boolean): string {
    return conflicted ? "text-warn font-semibold" : "text-textPrimary";
  }

  /* --- Drag-to-resize (Pointer Events + capture) ---------------------------- */

  function startResize(event: PointerEvent) {
    if ($layoutStore.collapsed) return;
    event.preventDefault();
    const target = event.currentTarget as HTMLElement;
    target.setPointerCapture(event.pointerId);
    dragging = true;
    dragStartX = event.clientX;
    dragStartWidth = $layoutStore.width;
  }

  function moveResize(event: PointerEvent) {
    if (!dragging) return;
    // Main pane keeps min-w-0 flex-1, so even narrow windows tolerate the
    // full MIN..MAX range; clampSidebarWidth remains the single authority.
    // Live updates skip per-tick localStorage writes (~60Hz of wasted I/O);
    // endResize persists once.
    const dx = event.clientX - dragStartX;
    layoutStore.setWidthLive(dragStartWidth + dx);
  }

  function endResize(event: PointerEvent) {
    if (!dragging) return;
    dragging = false;
    lastDragEndAt = Date.now();
    // Persist the settled width exactly once per gesture. A dblclick lands
    // after this inside the suppression window (see ondblclick), so a
    // two-click fine-tune never snaps back to the default mid-gesture.
    layoutStore.setWidth($layoutStore.width);
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture?.(event.pointerId)) {
      target.releasePointerCapture(event.pointerId);
    }
  }

  function resizeKeydown(event: KeyboardEvent) {
    switch (event.key) {
      case "ArrowLeft":
        event.preventDefault();
        layoutStore.setWidth($layoutStore.width - SIDEBAR_RESIZE_STEP);
        break;
      case "ArrowRight":
        event.preventDefault();
        layoutStore.setWidth($layoutStore.width + SIDEBAR_RESIZE_STEP);
        break;
      case "Home":
        event.preventDefault();
        layoutStore.setWidth(SIDEBAR_MIN_WIDTH);
        break;
      case "End":
        event.preventDefault();
        layoutStore.setWidth(SIDEBAR_MAX_WIDTH);
        break;
    }
  }
</script>

{#snippet expanded()}
    <!-- Repository header. Opening another repository is the title bar's
         "Open" (decision D3, HEADER_SPEC §9): the sidebar no longer repeats it. -->
    <div class="p-3 flex items-center justify-between gap-1">
      <div class="flex items-center gap-2 truncate">
        <FolderGit2 size={15} class="text-accent shrink-0" />
        <span class="font-semibold text-textPrimary truncate" title={$repoStore.currentPath || "No repository"}>
          {$repoStore.currentPath ? displayName($repoStore.currentPath) : "No repository"}
        </span>
      </div>
      <div class="flex items-center shrink-0">
        <PaneResizeMenu
          label="Resize sidebar"
          value={$layoutStore.width}
          min={SIDEBAR_MIN_WIDTH}
          max={SIDEBAR_MAX_WIDTH}
          defaultValue={SIDEBAR_DEFAULT_WIDTH}
          step={SIDEBAR_RESIZE_STEP}
          orientation="horizontal"
          align="end"
          testid="sidebar-resize-menu"
          onChange={(next) => layoutStore.setWidth(next)}
        />
        <button
          type="button"
          onclick={toggleMode}
          title={overlay ? "Dock the sidebar beside the workspace" : "Float the sidebar over the workspace"}
          aria-label="Float sidebar over the workspace"
          aria-pressed={overlay}
          data-sidebar-mode-toggle
          class="gp-icon-btn hover:text-accent" data-size="sm"
        >
          {#if overlay}<PinOff size={14} />{:else}<Pin size={14} />{/if}
        </button>
        <button
          type="button"
          onclick={toggleCollapsed}
          title="Collapse sidebar"
          aria-label="Collapse sidebar"
          class="gp-icon-btn hover:text-accent" data-size="sm"
        >
          <PanelLeftClose size={14} />
        </button>
      </div>
    </div>

    {#if $repoStore.currentPath}
      <div class="px-3 pb-1 shrink-0">
        <SidebarViewSwitch view={sidebarView} onSelect={selectSidebarView} />
      </div>
    {/if}

    <!-- With no repository there is no switch, so the Git column is plain
         content rather than a tab's panel. -->
    <div
      class="flex-1 min-h-0 flex flex-col"
      class:hidden={$repoStore.currentPath !== null && sidebarView !== "git"}
      role={$repoStore.currentPath ? "tabpanel" : undefined}
      id={panelId("sidebar-view", "git")}
      aria-labelledby={$repoStore.currentPath ? tabId("sidebar-view", "git") : undefined}
    >
    {#if $repoStore.currentPath}
      <!-- At-a-glance repo pulse strip -->
      <div class="mx-3 mt-2 rounded-xl border border-edge bg-surface p-2.5 space-y-1.5">
        <div class="flex items-center gap-1.5 min-w-0">
          <GitBranch size={13} class="text-accent shrink-0" />
          <span
            class="font-semibold truncate"
            title={$repoStore.currentBranch
              ? `Current branch: ${$repoStore.currentBranch}`
              : "No branch is checked out (detached HEAD)"}
          >
            {$repoStore.currentBranch ?? "detached"}
          </span>
          <div class="ml-auto flex items-center gap-1 shrink-0">
            {#if aheadCount > 0}
              <span
                class="text-micro font-mono font-semibold px-1 py-0 rounded-full bg-ok/15 text-ok border border-ok/35"
                title={`${aheadCount} commit${aheadCount === 1 ? "" : "s"} ahead of upstream`}
              >
                ↑{aheadCount}
              </span>
            {/if}
            {#if behindCount > 0}
              <span
                class="text-micro font-mono font-semibold px-1 py-0 rounded-full bg-warn/15 text-warn border border-warn/35"
                title={`${behindCount} commit${behindCount === 1 ? "" : "s"} behind upstream`}
              >
                ↓{behindCount}
              </span>
            {/if}
            {#if currentBranchInfo?.is_default}
              <span
                class="text-micro font-semibold px-1.5 py-0 rounded-full border border-edge bg-surface text-textMuted"
                title="The current branch is this repository's default branch"
              >
                default
              </span>
            {/if}
          </div>
        </div>

        <div class="space-y-1">
          {#if dirtyCount === 0}
            <div class="flex items-center gap-1.5 text-faint" title="No uncommitted changes">
              <CircleCheck size={12} class="text-ok/80 shrink-0" />
              <span>Working tree clean</span>
            </div>
          {:else}
            <div class="flex items-center justify-between gap-1.5 min-w-0 w-full">
              <button type="button" onclick={() => void repoStore.previewUncommitted()} class="flex items-center gap-1.5 min-w-0 flex-1 text-left hover:text-accent" title="Preview uncommitted files and modifications">
                <span
                  class="font-mono text-meta shrink-0"
                  title="Total added / deleted lines across all changed files"
                >
                  <span class="text-ok">+{totalAdditions}</span>
                  <span class="text-danger">−{totalDeletions}</span>
                </span>
                <span class="truncate" title={`${dirtyCount} file${dirtyCount === 1 ? "" : "s"} with uncommitted changes`}>
                  {dirtyCount} changed file{dirtyCount === 1 ? "" : "s"}
                </span>
                {#if conflictedCount > 0}
                  <span
                    class="ml-auto flex items-center gap-1 shrink-0 text-micro font-mono font-semibold px-1 py-0 rounded-full bg-warn/15 text-warn border border-warn/35"
                    title={`${conflictedCount} file${conflictedCount === 1 ? "" : "s"} with merge conflicts`}
                  >
                    <TriangleAlert size={10} class="shrink-0" />
                    {conflictedCount} conflict{conflictedCount === 1 ? "" : "s"}
                  </span>
                {/if}
              </button>
              <AgentCommitMenu compact={true} align="right" />
            </div>
          {/if}
          <div
            class="flex h-1.5 w-full overflow-hidden rounded-full bg-textMuted/20"
            data-working-tree-bar
            role="img"
            aria-label={changeBarLabel}
            title={changeBarLabel}
          >
            {#each changeSegments as segment (segment.kind)}
              <span
                class="h-full {workingTreeSegmentClass(segment.kind)}"
                style:flex="{segment.count} 0 0px"
                data-segment={segment.kind}
                data-count={segment.count}
                title={workingTreeSegmentLabel(segment.kind, segment.count)}
              ></span>
            {/each}
          </div>
        </div>

        <!-- Quick actions -->
        <div class="@container/actions flex w-full min-w-0 gap-1 overflow-x-hidden pt-1.5 mt-2">
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.fetch()}
            disabled={$repoStore.isLoading || isFetching}
            aria-busy={isFetching}
            title={isFetching ? "Fetching…" : "Fetch from remote"}
            aria-label="Fetch from remote"
          >
            {#if isFetching}
              <LoaderCircle size={13} class="animate-spin shrink-0" aria-hidden="true" />
            {:else}
              <CloudDownload size={13} class="shrink-0" />
            {/if}
            <span class="truncate @max-[279px]/actions:hidden">{isFetching ? "Fetching…" : "Fetch"}</span>
          </button>
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.pull()}
            disabled={$repoStore.isLoading || isPulling}
            aria-busy={isPulling}
            title={isPulling ? "Pulling…" : "Pull from upstream"}
            aria-label="Pull from upstream"
          >
            {#if isPulling}
              <LoaderCircle size={13} class="animate-spin shrink-0" aria-hidden="true" />
            {:else}
              <ArrowDownToLine size={13} class="shrink-0" />
            {/if}
            <span class="truncate @max-[279px]/actions:hidden">{isPulling ? "Pulling…" : "Pull"}</span>
          </button>
          <span role="group" aria-label="Push actions" class="flex min-w-0 flex-[1.2] items-stretch">
            <button
              type="button"
              class="gp-btn min-w-0 flex-1 justify-center gap-1 pl-1.5! pr-1! rounded-r-none border-r-0 hover:text-accent disabled:cursor-not-allowed" data-size="sm"
              onclick={() => void repoStore.push()}
              disabled={$repoStore.isLoading || isPushing}
              aria-busy={isPushing}
              title={isPushing ? "Pushing…" : "Push to upstream"}
              aria-label="Push to upstream"
            >
              {#if isPushing}
                <LoaderCircle size={13} class="animate-spin shrink-0" aria-hidden="true" />
              {:else}
                <ArrowUpFromLine size={13} class="shrink-0" />
              {/if}
              <span class="truncate @max-[279px]/actions:hidden">{isPushing ? "Pushing…" : "Push"}</span>
            </button>
            <button
              bind:this={expandedPushTriggerEl}
              type="button"
              data-push-menu-trigger
              data-testid="sidebar-push-menu-btn"
              class="gp-btn shrink-0 px-1! rounded-l-none hover:text-accent disabled:cursor-not-allowed" data-size="sm"
              onclick={toggleExpandedPushMenu}
              disabled={$repoStore.isLoading || isPushing}
              title="Push options"
              aria-label="Push options"
              aria-haspopup="menu"
              aria-expanded={pushMenuOpen}
            >
              <ChevronDown size={11} class="shrink-0" />
            </button>
          </span>
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.stashSave()}
            disabled={stashDisabled}
            aria-busy={isStashing}
            title={stashTitle}
            aria-label="Stash changes"
          >
            {#if isStashing}
              <LoaderCircle size={13} class="animate-spin shrink-0" aria-hidden="true" />
            {:else}
              <Archive size={13} class="shrink-0" />
            {/if}
            <span class="truncate @max-[279px]/actions:hidden">{isStashing ? "Stashing…" : "Stash"}</span>
          </button>
        </div>
      </div>
    {/if}

    <!-- Main Scrollable Section -->
    <div class="relative flex-1 min-h-0 mt-2">
    <div bind:this={bodyScroller} class="h-full overflow-y-auto p-3 space-y-5 scroll-py-12">
      <!-- Above the branch list on purpose. This says why everything below it
           may be incomplete, and the branch list has no height cap in this
           scroller — under it, on a repository with many branches, the notice
           sat below the fold. It renders nothing when there is nothing to
           extend, so it costs no space on a repository that is already fine. -->
      <TrustExtensionBanner />

      <div class="gp-sidebar-branches">
        <BranchList />
      </div>

      <div bind:this={worktreesSection}>
        <WorktreesPanel />
      </div>

      <!-- Shared file filter -->
      <div bind:this={changesSection} class="relative">
        <Search
          size={13}
          class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none"
        />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter files"
          title="Filter both change lists by path"
          class="gp-field w-full pl-8 pr-2 py-1.5"
        />
      </div>

      <!-- Staged Changes -->
      <div>
        <div class="flex items-center justify-between px-2 mb-1">
          <button
            type="button"
            onclick={() => toggleSection("staged")}
            aria-expanded={!sections.staged}
            title={sections.staged ? "Expand staged changes" : "Collapse staged changes"}
            class="flex items-center gap-1 gp-label hover:text-textPrimary transition-colors"
          >
            {#if sections.staged}
              <ChevronRight size={12} />
            {:else}
              <ChevronDown size={12} />
            {/if}
            <span>
              Staged Changes ({isFiltering
                ? `${filteredStaged.length} of ${stagedFiles.length}`
                : stagedFiles.length})
            </span>
          </button>
          {#if !sections.staged && stagedFiles.length > 0}
            <button
              type="button"
              onclick={unstageAll}
              title="Unstage all files"
              class="text-micro lowercase font-normal text-textMuted hover:text-danger transition-colors"
            >
              unstage all
            </button>
          {/if}
        </div>
        {#if !sections.staged}
          {#if filteredStaged.length === 0}
            <div class="text-meta text-faint px-2 py-1.5 italic">
              {isFiltering ? `No matches for '${fileFilter}'` : "No staged changes"}
            </div>
          {:else}
            <div style="height: {listHeight(filteredStaged.length)}px">
              <VirtualList
                items={filteredStaged}
                rowHeight={CHANGE_ROW_HEIGHT}
                bind:scrollTop={stagedScroll}
                key={(_, i) => stagedKeys[i]}
                class="h-full"
              >
                {#snippet row(f)}
                  {#if f}
                    {@const parts = formatPathParts(f.path)}
                    <div class="pb-0.5" style="height: {CHANGE_ROW_HEIGHT}px">
                      <div class="h-full px-2 py-1.5 rounded-full flex items-center gap-1.5 hover:bg-surfaceHover group transition-colors">
                        <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                        <button
                          type="button"
                          draggable="true"
                          ondragstart={(e) => startSidebarFileDrag(e, f.path)}
                          ondragend={endSidebarFileDrag}
                          class="flex-1 min-w-0 truncate text-left font-mono text-meta {pathClass(f.is_conflicted)}"
                          onclick={() => repoStore.selectFileDiff(f.path, true)}
                          title={f.path}
                        >
                          {#if parts.dir}
                            <span class="text-faint text-micro">{parts.dir}</span>
                          {/if}
                          <span class="text-textPrimary font-medium">{parts.name}</span>
                        </button>
                        <button
                          type="button"
                          onclick={(e) => {
                            e.stopPropagation();
                            void repoStore.unstageFile(f.path);
                          }}
                          title="Unstage file"
                          aria-label="Unstage file"
                          class="p-0.5 rounded-full opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-background hover:text-danger shrink-0"
                        >
                          <Minus size={12} />
                        </button>
                      </div>
                    </div>
                  {/if}
                {/snippet}
              </VirtualList>
            </div>
          {/if}
        {/if}
      </div>

      <!-- Unstaged / Working Tree Changes -->
      <div>
        <div class="flex items-center justify-between px-2 mb-1">
          <button
            type="button"
            onclick={() => toggleSection("unstaged")}
            aria-expanded={!sections.unstaged}
            title={sections.unstaged ? "Expand working tree changes" : "Collapse working tree changes"}
            class="flex items-center gap-1 gp-label hover:text-textPrimary transition-colors"
          >
            {#if sections.unstaged}
              <ChevronRight size={12} />
            {:else}
              <ChevronDown size={12} />
            {/if}
            <span>
              Changes ({isFiltering
                ? `${filteredUnstaged.length} of ${unstagedFiles.length}`
                : unstagedFiles.length})
            </span>
          </button>
          {#if !sections.unstaged && unstagedFiles.length > 0}
            <button
              type="button"
              onclick={stageAll}
              title="Stage all files"
              class="text-micro lowercase font-normal text-textMuted hover:text-ok transition-colors"
            >
              stage all
            </button>
          {/if}
        </div>
        {#if !sections.unstaged}
          {#if filteredUnstaged.length === 0}
            <div class="text-meta text-faint px-2 py-1.5 italic">
              {isFiltering ? `No matches for '${fileFilter}'` : "Working tree clean"}
            </div>
          {:else}
            <div style="height: {listHeight(filteredUnstaged.length)}px">
              <VirtualList
                items={filteredUnstaged}
                rowHeight={CHANGE_ROW_HEIGHT}
                bind:scrollTop={unstagedScroll}
                key={(_, i) => unstagedKeys[i]}
                class="h-full"
              >
                {#snippet row(f)}
                  {#if f}
                    {@const parts = formatPathParts(f.path)}
                    <div class="pb-0.5" style="height: {CHANGE_ROW_HEIGHT}px">
                      <!-- svelte-ignore a11y_no_static_element_interactions -->
                      <!-- Justified: the row only adds a context menu; every action in it is
                           also reachable from the focusable buttons inside the row. -->
                      <div
                        class="h-full px-2 py-1.5 rounded-full flex items-center gap-1.5 hover:bg-surfaceHover group transition-colors"
                        oncontextmenu={(e) => openUnstagedMenu(f.path, e)}
                      >
                        <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                        <button
                          type="button"
                          draggable="true"
                          ondragstart={(e) => startSidebarFileDrag(e, f.path)}
                          ondragend={endSidebarFileDrag}
                          class="flex-1 min-w-0 truncate text-left font-mono text-meta {pathClass(f.is_conflicted)}"
                          onclick={() => repoStore.selectFileDiff(f.path, false)}
                          title={f.path}
                        >
                          {#if parts.dir}
                            <span class="text-faint text-micro">{parts.dir}</span>
                          {/if}
                          <span class="text-textPrimary font-medium">{parts.name}</span>
                        </button>
                        <button
                          type="button"
                          onclick={(e) => {
                            e.stopPropagation();
                            void confirmAndDiscardFile(f.path);
                          }}
                          title="Discard changes"
                          aria-label="Discard changes"
                          data-testid="sidebar-discard-file-btn"
                          class="p-0.5 rounded-full opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-background hover:text-danger shrink-0"
                        >
                          <Undo2 size={12} />
                        </button>
                        <button
                          type="button"
                          onclick={(e) => {
                            e.stopPropagation();
                            void repoStore.stageFile(f.path);
                          }}
                          title="Stage file"
                          aria-label="Stage file"
                          class="p-0.5 rounded-full opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-background hover:text-ok shrink-0"
                        >
                          <Plus size={12} />
                        </button>
                      </div>
                    </div>
                  {/if}
                {/snippet}
              </VirtualList>
            </div>
          {/if}
        {/if}
      </div>
    </div>
    <ScrollCue target={bodyScroller} axis="y" endLabel={sectionBelow?.label} onEnd={sectionBelow ? revealSectionBelow : undefined} />
    </div>

    <CommitComposer />
    </div>

    {#if $repoStore.currentPath}
      <!-- The panel exists as soon as its tab does, so the tab's
           aria-controls always resolves; only the Explorer itself waits until
           it is first shown. -->
      <div
        class="flex-1 min-h-0 flex flex-col"
        class:hidden={sidebarView !== "files"}
        role="tabpanel"
        id={panelId("sidebar-view", "files")}
        aria-labelledby={tabId("sidebar-view", "files")}
        data-testid="sidebar-explorer-container"
      >
        {#if explorerMounted}
          <LazyView
            load={loadSidebarExplorer}
            name="the file explorer"
            props={{ repoPath: $repoStore.currentPath }}
          />
        {/if}
      </div>

      <!-- Mounted only while shown: the graph pages history in and reads
           provenance for the rows in view, work nobody asked for while the
           tab is hidden. Its rows come from the graph store, so showing it
           again draws at once. -->
      <div
        class="flex-1 min-h-0 flex flex-col"
        class:hidden={sidebarView !== "graph"}
        role="tabpanel"
        id={panelId("sidebar-view", "graph")}
        aria-labelledby={tabId("sidebar-view", "graph")}
        data-testid="sidebar-graph-container"
      >
        {#if sidebarView === "graph"}
          <LazyView load={loadSidebarGraph} name="the commit graph" />
        {/if}
      </div>

      {#if !$gettingStartedStore.dismissed}
        <LazyMount load={loadGettingStartedChecklist} name="the getting started checklist" />
      {/if}
    {/if}
    <div
      class="shrink-0 flex flex-wrap items-center gap-1.5 px-2.5 py-1.5 min-w-0 overflow-hidden empty:hidden"
      data-waylode-slot="sidebar:footer"
    ><LazyMount load={loadSlotHost} name="Sidebar footer slots" props={{ slot: "sidebar:footer" }} /></div>
{/snippet}

{#snippet rail()}
    <!-- Collapsed rail: a 44 px column of icons. Everything the open sidebar
         does at a glance stays one click away. -->
    <div class="flex flex-col items-center gap-3 pt-3 pb-2 flex-1 overflow-hidden" data-sidebar-rail>
      <button
        type="button"
        onclick={toggleCollapsed}
        title="Expand sidebar"
        aria-label="Expand sidebar"
        class="gp-icon-btn hover:text-accent"
      >
        <PanelLeftOpen size={15} />
      </button>
      <button
        type="button"
        onclick={() => selectRailView("git")}
        title="Show Git in sidebar"
        aria-label="Show Git in sidebar"
        aria-pressed={sidebarView === "git"}
        data-testid="sidebar-rail-git"
        class="gp-icon-btn {sidebarView === 'git' ? 'text-accent bg-accent/15' : 'hover:text-accent'}"
      >
        <FolderGit2 size={15} />
      </button>
      {#if $repoStore.currentPath}
        <button
          type="button"
          onclick={() => selectRailView("graph")}
          title="Show the commit graph in sidebar"
          aria-label="Show the commit graph in sidebar"
          aria-pressed={sidebarView === "graph"}
          data-testid="sidebar-rail-graph"
          class="gp-icon-btn {sidebarView === 'graph' ? 'text-accent bg-accent/15' : 'hover:text-accent'}"
        >
          <GitGraph size={15} />
        </button>
        <button
          type="button"
          onclick={() => selectRailView("files")}
          title="Show Explorer in sidebar"
          aria-label="Show Explorer in sidebar"
          aria-pressed={sidebarView === "files"}
          data-testid="sidebar-rail-files"
          class="gp-icon-btn {sidebarView === 'files' ? 'text-accent bg-accent/15' : 'hover:text-accent'}"
        >
          <FolderTree size={15} />
        </button>
        <button type="button" onclick={() => void repoStore.previewUncommitted()}
          class="text-micro font-mono font-semibold px-1 py-0 rounded-full min-w-[18px] text-center {dirtyCount > 0
            ? 'bg-warn/15 text-warn border border-warn/35'
            : 'border border-edge bg-surface text-textMuted'}"
          title={`${dirtyCount} changed file${dirtyCount === 1 ? "" : "s"}`}
        >
          {dirtyCount}
        </button>
        {#if dirtyCount > 0}
          <AgentCommitMenu compact={true} iconOnly={true} align="left" />
        {/if}
        <button
          type="button"
          class="gp-icon-btn hover:text-accent disabled:cursor-not-allowed"
          onclick={() => void repoStore.fetch()}
          disabled={$repoStore.isLoading || isFetching}
          aria-busy={isFetching}
          title={isFetching ? "Fetching…" : "Fetch from remote"}
          aria-label="Fetch from remote"
        >
          {#if isFetching}
            <LoaderCircle size={14} class="animate-spin shrink-0" aria-hidden="true" />
          {:else}
            <CloudDownload size={14} />
          {/if}
        </button>
        <button
          type="button"
          class="gp-icon-btn hover:text-accent disabled:cursor-not-allowed"
          onclick={() => void repoStore.pull()}
          disabled={$repoStore.isLoading || isPulling}
          aria-busy={isPulling}
          title={isPulling ? "Pulling…" : "Pull from upstream"}
          aria-label="Pull from upstream"
        >
          {#if isPulling}
            <LoaderCircle size={14} class="animate-spin shrink-0" aria-hidden="true" />
          {:else}
            <ArrowDownToLine size={14} />
          {/if}
        </button>
        <button
          bind:this={collapsedPushTriggerEl}
          type="button"
          data-push-menu-trigger
          class="gp-icon-btn hover:text-accent"
          onclick={(e) => (e.shiftKey ? void handleForcePush() : void repoStore.push())}
          oncontextmenu={(e) => {
            e.preventDefault();
            if (isPushing) return;
            openPushMenu(collapsedPushTriggerEl);
          }}
          disabled={$repoStore.isLoading || isPushing}
          aria-busy={isPushing}
          title={isPushing ? "Pushing…" : "Push to upstream (Shift-click or right-click for Force Push with Lease)"}
          aria-label="Push to upstream"
        >
          {#if isPushing}
            <LoaderCircle size={14} class="animate-spin shrink-0" aria-hidden="true" />
          {:else}
            <ArrowUpFromLine size={14} />
          {/if}
        </button>
      {/if}
    </div>
{/snippet}

{#snippet resizer()}
    <!-- Resize handle: drag, double-click resets, arrow keys step.
         WAI-ARIA adjustable separator: focusable + keyboard-operable by design,
         so the div-with-role warnings are intentional. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <!-- Justified: this is the WAI-ARIA window-splitter pattern — a focusable
         `separator` with aria-valuenow/min/max, which the spec defines as
         interactive precisely when it is focusable. The rule treats every
         `separator` as non-interactive. -->
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize sidebar"
      tabindex="0"
      aria-valuemin={SIDEBAR_MIN_WIDTH}
      aria-valuemax={SIDEBAR_MAX_WIDTH}
      aria-valuenow={$layoutStore.width}
      style:z-index={LAYERS.STICKY} class="absolute top-0 right-[-3px] h-full w-[6px] cursor-col-resize hover:bg-accent/40 transition-colors"
      title="Drag to resize · double-click to reset · ←/→ to nudge"
      onpointerdown={startResize}
      onpointermove={moveResize}
      onpointerup={endResize}
      onpointercancel={endResize}
      onkeydown={resizeKeydown}
      ondblclick={() => {
        if (Date.now() - lastDragEndAt > 250) layoutStore.setWidth(SIDEBAR_DEFAULT_WIDTH);
      }}
    >
    </div>
{/snippet}

<!-- The window's one sidebar, in one of two modes (panelMode.ts).
     Docked: the aside owns a column and the workspace reflows once, at the
     start of an open or the end of a close, while the panel slides on
     transform and opacity (dockedSlide.ts); a drag writes the width live with
     no slide. Overlay: a 44 px rail keeps the column and the open panel floats
     over the workspace, sliding on transform and opacity. -->
<svelte:window onkeydown={escapeCloses} />

  {#if overlay}
  <aside
    class="gp-glass gp-sidebar relative bg-surface flex flex-col font-sans select-none text-xs shrink-0 h-full gp-pane"
    style="width:{SIDEBAR_COLLAPSED_WIDTH}px"
    data-waylode-moddable="true"
    data-waylode-region="sidebar"
    data-sidebar-mode="overlay"
    data-sidebar-rail-slot
    inert={!collapsed}
  >
    {@render rail()}
  </aside>
  {#if !collapsed}
    <aside
      class="gp-glass gp-sidebar bg-surface flex flex-col font-sans select-none text-xs h-full gp-pane shadow-float"
      style="position:absolute; top:0; bottom:0; {$interfaceStore.sidebarSide === 'right' ? 'right:0' : 'left:0'}; width:{$layoutStore.width}px; z-index:{LAYERS.STICKY}"
      data-waylode-moddable="true"
      data-waylode-region="sidebar"
      data-sidebar-mode="overlay"
      data-sidebar-panel
      use:popover={panelDismissOptions}
      in:panelIn
      out:panelOut
    >
      {@render expanded()}
      {@render resizer()}
    </aside>
  {/if}
{:else}
  <aside
    bind:this={dockedAside}
    class="gp-glass gp-sidebar relative bg-surface flex flex-col font-sans select-none text-xs shrink-0 h-full gp-pane"
    style="width:{shownCollapsed ? SIDEBAR_COLLAPSED_WIDTH : $layoutStore.width}px"
    data-waylode-moddable="true"
    data-waylode-region="sidebar"
    data-sidebar-mode="docked"
  >
    {#if !shownCollapsed}
      {@render expanded()}
      {@render resizer()}
    {:else}
      {@render rail()}
    {/if}
  </aside>
{/if}

{#if pushMenuOpen}
  <!-- `use:portal` precedes `use:popover` so measurement happens outside the clipping sidebar. -->
  <div
    use:portal={"body"}
    use:popover={pushMenuPopover}
    out:popoverExit
    data-push-menu
    data-testid="sidebar-push-menu"
    role="menu"
    aria-label="Push options"
    class="fixed gp-menu gp-pop p-1 min-w-44 font-sans text-xs"
    style="z-index: {LAYERS.MENU}"
  >
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => {
        closePushMenu();
        void repoStore.push();
      }}
    >
      <ArrowUpFromLine size={12} class="shrink-0" />
      <span>Push</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item text-warn"
      data-testid="sidebar-force-push-item"
      onclick={() => {
        closePushMenu();
        void handleForcePush();
      }}
    >
      <ArrowUpFromLine size={12} class="shrink-0" />
      <span>Force Push with Lease…</span>
    </button>
  </div>
{/if}

{#if unstagedMenuPath && unstagedMenuAnchor}
  {@const menuPath = unstagedMenuPath}
  <div
    bind:this={unstagedMenuEl}
    use:portal={"body"}
    use:popover={unstagedMenuDismissal}
    out:popoverExit
    data-sidebar-unstaged-menu
    role="menu"
    aria-label={`File actions for ${menuPath}`}
    tabindex="-1"
    onkeydown={handleUnstagedMenuKeydown}
    class="fixed min-w-48 max-h-[calc(100vh-1rem)] overflow-y-auto gp-menu gp-pop text-xs text-textPrimary py-1"
    style="z-index: {LAYERS.MENU}"
  >
    <div class="px-2.5 py-1 text-micro text-textMuted font-mono truncate max-w-xs font-semibold">
      {menuPath}
    </div>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item text-ok"
      onclick={() => stageFromUnstagedMenu(menuPath)}
    >
      <Plus size={13} />
      <span>Stage file</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item text-danger"
      onclick={() => discardFromUnstagedMenu(menuPath)}
    >
      <Undo2 size={13} />
      <span>Discard changes…</span>
    </button>
  </div>
{/if}
