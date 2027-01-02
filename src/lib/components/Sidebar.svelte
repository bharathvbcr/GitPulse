<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import { currentRepoPath, repoStore, type IndexFlaggedFile } from "../stores/repoStore";
  import { LAYERS } from "../ui/layers";
  import { displayName } from "../repos/paths";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { branchNames, pullRequestForBranch } from "../github/pullRequestMatch";
  import PullRequestChip from "./github/PullRequestChip.svelte";
  import { repoScope } from "../repos/repoScope.svelte";
  import TrustExtensionBanner from "./TrustExtensionBanner.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import VirtualList from "./VirtualList.svelte";
  import LazyMount from "./LazyMount.svelte";
  import LazyView from "./LazyView.svelte";
  import { loadAgentCommitMenu, loadBranchList, loadCommitComposer, loadSidebarFileMenu, loadSidebarPushMenu, loadSlotHost, loadWorktreesPanel } from "./lazyLoaders";
  import SidebarViewSwitch from "./SidebarViewSwitch.svelte";
  import { panelId, tabId } from "../dom/tablist";
  import { formatPathParts } from "../files/formatPath";
  import { hasUnstagedChanges, isUntrackedStatusCode, statusForSide, summarizeStatuses, understatedTotalTitle, uniqueRowKeys } from "../files/fileStatus";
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
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Archive from "@lucide/svelte/icons/archive";
  import ArrowDownToLine from "@lucide/svelte/icons/arrow-down-to-line";
  import ArrowUpFromLine from "@lucide/svelte/icons/arrow-up-from-line";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import DownloadCloud from "@lucide/svelte/icons/download-cloud";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import FolderTree from "@lucide/svelte/icons/folder-tree";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import GitGraph from "@lucide/svelte/icons/git-graph";
  import Minus from "@lucide/svelte/icons/minus";
  import PanelLeftClose from "@lucide/svelte/icons/panel-left-close";
  import PanelLeftOpen from "@lucide/svelte/icons/panel-left-open";
  import Pin from "@lucide/svelte/icons/pin";
  import PinOff from "@lucide/svelte/icons/pin-off";
  import Plus from "@lucide/svelte/icons/plus";
  import Search from "@lucide/svelte/icons/search";
  import X from "@lucide/svelte/icons/x";
  import ScrollCue from "./ScrollCue.svelte";
  import ScrollThumb from "./ScrollThumb.svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { prefersReducedMotion } from "../motion/easing";
  import { onDestroy, tick, untrack } from "svelte";
  import { motionExitMs, motionMs } from "../motion/tokens";
  import { slideDocked } from "../sidebar/dockedSlide";
  import { panelModes } from "../ui/panelMode";
  import { floatingPanelDismiss } from "../ui/panelDismiss";
  import { popover, type PopoverOptions } from "../ui/popover";
  import { springEasing } from "../ui/transitions";

  /* --- Mode, collapse and the slide ------------------------------------------ */

  let overlay = $derived($panelModes.sidebar === "overlay");
  let collapsed = $derived($layoutStore.collapsed);
  const statusViewState = repoStore.repoStatusViewState;
  const isLoadingStore = repoStore.isLoading;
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
  const CHANGE_ROW_HEIGHT = 30;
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
  let flaggedScroll = $state(0);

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
      fileMenu = null;
      pushMenuOpen = false;
      if (bodyScroller) bodyScroller.scrollTop = 0;
    },
  );

  /* --- Derived repo pulse --------------------------------------------------- */

  // Field stores: they notify when their value is replaced, not on every
  // publish, so the file lists below are not rebuilt by a click elsewhere.
  const statusesStore = repoStore.statuses;
  const flaggedFilesStore = repoStore.flaggedFiles;
  const branchesStore = repoStore.branches;
  let statuses = $derived($statusesStore);
  let flaggedFiles = $derived($flaggedFilesStore);

  $effect(() => {
    const path = $currentRepoPath;
    if (!path) return;
    void repoStore.listIndexFlaggedFiles(path).catch(() => {});
  });
  // One pass over the statuses for the counts and the change bar's segments.
  let statusSummary = $derived(summarizeStatuses(statuses));
  let dirtyCount = $derived(statusSummary.dirty);
  let totalAdditions = $derived(statusSummary.additions);
  let totalDeletions = $derived(statusSummary.deletions);
  /** Set when any row's count was flagged: the totals are then a lower bound. */
  let totalsUnderstated = $derived(understatedTotalTitle(statusSummary));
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
  // By name while the branch list has not loaded; never for a detached HEAD.
  let currentPr = $derived(
    pullRequestForBranch(
      $currentPullRequests.byHead,
      currentBranchInfo ?? ($repoStore.currentBranch ? { name: $repoStore.currentBranch } : null),
      {
        defaultBranch: $repoStore.defaultBranch,
        remote: $currentPullRequests.read?.remote,
        branchNames: branchNames($branchesStore),
      },
    ),
  );
  let aheadCount = $derived(currentBranchInfo?.ahead_count ?? 0);
  let behindCount = $derived(currentBranchInfo?.behind_count ?? 0);

  // A second press would not be refused, only queued behind the first and run
  // again, so each button is off while its own operation runs here.
  const mutationActivity = repoStore.mutationActivity;
  let running = $derived(($currentRepoPath && $mutationActivity[$currentRepoPath]) || []);
  let fetchBusy = $derived(running.includes("fetch"));
  let pullBusy = $derived(running.some((kind) => kind === "pull" || kind.startsWith("pull-")));
  let pushBusy = $derived(running.some((kind) => kind === "push" || kind.startsWith("push-")));
  let stashBusy = $derived(running.includes("stash"));

  let pushMenuOpen = $state(false);
  let pushMenuTrigger = $state<HTMLButtonElement | null>(null);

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
  let filteredFlagged = $derived(
    isFiltering
      ? flaggedFiles.filter((f) => f.path.toLowerCase().includes(query))
      : flaggedFiles,
  );
  // Row identity for VirtualList's keyed each, unique even if a status source
  // ever reports one path twice in a list (see uniqueRowKeys).
  let stagedKeys = $derived(uniqueRowKeys(filteredStaged.map((f) => f.path)));
  let unstagedKeys = $derived(uniqueRowKeys(filteredUnstaged.map((f) => f.path)));
  let flaggedKeys = $derived(uniqueRowKeys(filteredFlagged.map((f) => f.path)));

  async function clearFlaggedFile(file: IndexFlaggedFile) {
    if (file.assume_unchanged) {
      const outcome = await repoStore.setIndexFlag([file.path], "no-assume-unchanged");
      if (!reportFailure(outcome, "Couldn't clear assume-unchanged")) return;
    }
    if (file.skip_worktree) {
      const outcome = await repoStore.setIndexFlag([file.path], "no-skip-worktree");
      reportFailure(outcome, "Couldn't clear skip-worktree");
    }
  }

  // With a filter on, the lists show part of the files, and only that part is
  // staged or unstaged: the rest is out of sight.
  async function stageListed() {
    const outcome = isFiltering
      ? await repoStore.stageFiles(filteredUnstaged.map((f) => f.path))
      : await repoStore.stageAll();
    reportFailure(outcome, "Couldn't stage the files");
  }
  async function unstageListed() {
    const outcome = isFiltering
      ? await repoStore.unstageFiles(filteredStaged.map((f) => f.path))
      : await repoStore.unstageAll();
    reportFailure(outcome, "Couldn't unstage the files");
  }

  /** "2 files that match the filter", for the tooltips of the two actions above. */
  function matching(count: number): string {
    return `${count} file${count === 1 ? " that matches" : "s that match"} the filter`;
  }

  function pathClass(conflicted: boolean): string {
    return conflicted ? "text-warn font-semibold" : "text-textPrimary";
  }

  /* --- Menu of a changed file ----------------------------------------------- */

  let fileMenu = $state<{
    path: string;
    staged: boolean;
    untracked: boolean;
    x: number;
    y: number;
    opener: HTMLElement;
  } | null>(null);

  function openFileMenu(
    file: { path: string; status_code: string },
    staged: boolean,
    event: MouseEvent & { currentTarget: HTMLElement },
  ) {
    event.preventDefault();
    const opener = event.currentTarget;
    // The keyboard's own request can come without a pointer position.
    const box = opener.getBoundingClientRect();
    const pointed = event.clientX !== 0 || event.clientY !== 0;
    fileMenu = {
      path: file.path,
      staged,
      untracked: isUntrackedStatusCode(file.status_code),
      x: pointed ? event.clientX : box.left,
      y: pointed ? event.clientY : box.bottom,
      opener,
    };
  }

  /** The menu key and Shift+F10, which not every webview turns into `contextmenu`. */
  function fileMenuKey(event: KeyboardEvent & { currentTarget: HTMLElement }) {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    event.preventDefault();
    event.currentTarget.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  }

  function closeFileMenu(restoreFocus = false) {
    const opener = fileMenu?.opener;
    fileMenu = null;
    if (restoreFocus && opener?.isConnected) opener.focus();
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
            {#if currentPr}
              <PullRequestChip pr={currentPr} repoPath={$currentRepoPath ?? ""} inline />
            {/if}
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
          {#if $statusViewState === "error"}
            <div class="flex items-center justify-between gap-2 text-danger" role="status" data-testid="sidebar-pulse-error">
              <span class="inline-flex items-center gap-1.5 min-w-0 truncate">
                <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
                <span class="truncate">Status unavailable</span>
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => void repoStore.refresh()}
                disabled={$isLoadingStore}
                aria-busy={$isLoadingStore ? "true" : undefined}
              >
                Try again
              </button>
            </div>
          {:else if $statusViewState === "loading"}
            <div class="flex items-center gap-1.5 text-faint" role="status" data-testid="sidebar-pulse-loading">
              <span>Loading status…</span>
            </div>
          {:else if $statusViewState === "stale"}
            <div class="flex items-center justify-between gap-2 text-warn" role="status" data-testid="sidebar-pulse-stale">
              <span class="inline-flex items-center gap-1.5 min-w-0 truncate">
                <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
                <span class="truncate">Status stale</span>
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => void repoStore.refresh()}
                disabled={$isLoadingStore}
                aria-busy={$isLoadingStore ? "true" : undefined}
              >
                Refresh
              </button>
            </div>
            {#if dirtyCount > 0}
              <div class="flex items-center justify-between gap-1.5 min-w-0 w-full">
                <button type="button" onclick={() => void repoStore.previewUncommitted()} class="flex items-center gap-1.5 min-w-0 flex-1 text-left hover:text-accent" title="Preview uncommitted files and modifications">
                  <span
                    class="font-mono text-meta shrink-0"
                    title={totalsUnderstated ?? "Total added / deleted lines across all changed files"}
                  >
                    <span class={totalsUnderstated ? "text-warn" : "text-ok"}>{totalsUnderstated ? "~" : ""}+{totalAdditions}</span>
                    <span class={totalsUnderstated ? "text-warn" : "text-danger"}>−{totalDeletions}</span>
                  </span>
                  <span class="truncate" title={`${dirtyCount} file${dirtyCount === 1 ? "" : "s"} with uncommitted changes`}>
                    {dirtyCount} changed file{dirtyCount === 1 ? "" : "s"}
                  </span>
                  {#if conflictedCount > 0}
                    <span
                      class="ml-auto flex items-center gap-1 shrink-0 text-micro font-mono font-semibold px-1 py-0 rounded-full bg-warn/15 text-warn border border-warn/35"
                      title={`${conflictedCount} file${conflictedCount === 1 ? "" : "s"} with merge conflicts`}
                    >
                      <AlertTriangle size={10} class="shrink-0" />
                      {conflictedCount} conflict{conflictedCount === 1 ? "" : "s"}
                    </span>
                  {/if}
                </button>
                <LazyMount load={loadAgentCommitMenu} name="Agent commit menu" props={{ compact: true, align: "right" }} />
              </div>
            {/if}
          {:else if dirtyCount === 0}
            <div class="flex items-center gap-1.5 text-faint" title="No uncommitted changes">
              <CheckCircle2 size={12} class="text-ok/80 shrink-0" />
              <span>Working tree clean</span>
            </div>
          {:else}
            <div class="flex items-center justify-between gap-1.5 min-w-0 w-full">
              <button type="button" onclick={() => void repoStore.previewUncommitted()} class="flex items-center gap-1.5 min-w-0 flex-1 text-left hover:text-accent" title="Preview uncommitted files and modifications">
                <span
                  class="font-mono text-meta shrink-0"
                  title={totalsUnderstated ?? "Total added / deleted lines across all changed files"}
                >
                  <span class={totalsUnderstated ? "text-warn" : "text-ok"}>{totalsUnderstated ? "~" : ""}+{totalAdditions}</span>
                  <span class={totalsUnderstated ? "text-warn" : "text-danger"}>−{totalDeletions}</span>
                </span>
                <span class="truncate" title={`${dirtyCount} file${dirtyCount === 1 ? "" : "s"} with uncommitted changes`}>
                  {dirtyCount} changed file{dirtyCount === 1 ? "" : "s"}
                </span>
                {#if conflictedCount > 0}
                  <span
                    class="ml-auto flex items-center gap-1 shrink-0 text-micro font-mono font-semibold px-1 py-0 rounded-full bg-warn/15 text-warn border border-warn/35"
                    title={`${conflictedCount} file${conflictedCount === 1 ? "" : "s"} with merge conflicts`}
                  >
                    <AlertTriangle size={10} class="shrink-0" />
                    {conflictedCount} conflict{conflictedCount === 1 ? "" : "s"}
                  </span>
                {/if}
              </button>
              <LazyMount load={loadAgentCommitMenu} name="Agent commit menu" props={{ compact: true, align: "right" }} />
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
            disabled={$repoStore.isLoading || fetchBusy}
            aria-busy={fetchBusy || undefined}
            title="Fetch from remote"
            aria-label="Fetch from remote"
          >
            <DownloadCloud size={13} class="shrink-0" />
            <span class="@max-[279px]/actions:hidden">Fetch</span>
          </button>
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.pull()}
            disabled={$repoStore.isLoading || pullBusy}
            aria-busy={pullBusy || undefined}
            title="Pull from upstream"
            aria-label="Pull from upstream"
          >
            <ArrowDownToLine size={13} class="shrink-0" />
            <span class="@max-[279px]/actions:hidden">Pull</span>
          </button>
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.push()}
            disabled={$repoStore.isLoading || pushBusy}
            aria-busy={pushBusy || undefined}
            title="Push to upstream"
            aria-label="Push to upstream"
          >
            <ArrowUpFromLine size={13} class="shrink-0" />
            <span class="@max-[279px]/actions:hidden">Push</span>
          </button>
          {#if currentBranchInfo}
            <button
              bind:this={pushMenuTrigger}
              type="button"
              class="gp-btn shrink-0 justify-center px-1! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
              data-sidebar-push-trigger
              onclick={() => (pushMenuOpen = !pushMenuOpen)}
              disabled={$repoStore.isLoading || pullBusy || pushBusy}
              aria-haspopup="menu"
              aria-expanded={pushMenuOpen}
              title="Pull and push options"
              aria-label="Pull and push options"
            >
              <ChevronDown size={12} class="shrink-0" />
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn min-w-0 flex-1 justify-center gap-1 px-1.5! hover:text-accent disabled:cursor-not-allowed" data-size="sm"
            onclick={() => void repoStore.stashSave()}
            disabled={$repoStore.isLoading || stashBusy}
            aria-busy={stashBusy || undefined}
            title="Stash changes"
            aria-label="Stash changes"
          >
            <Archive size={13} class="shrink-0" />
            <span class="@max-[279px]/actions:hidden">Stash</span>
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
        <LazyMount load={loadBranchList} name="Branches" />
      </div>

      <div bind:this={worktreesSection}>
        <LazyMount load={loadWorktreesPanel} name="Worktrees" />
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
              onclick={() => void unstageListed()}
              disabled={filteredStaged.length === 0}
              title={isFiltering ? `Unstage the ${matching(filteredStaged.length)}` : "Unstage all files"}
              class="text-micro lowercase font-normal text-textMuted hover:text-danger disabled:pointer-events-none disabled:opacity-50 transition-colors"
            >
              {isFiltering ? `unstage ${filteredStaged.length} matching` : "unstage all"}
            </button>
          {/if}
        </div>
        {#if !sections.staged}
          {#if filteredStaged.length === 0}
            {#if $statusViewState === "loading" || $statusViewState === "error" || $statusViewState === "stale"}
              {@render statusNotice("staged")}
            {:else}
              <div class="text-meta text-faint px-2 py-1.5 italic">
                {isFiltering ? `No matches for '${fileFilter}'` : "No staged changes"}
              </div>
            {/if}
          {:else}
            <div style="height: {listHeight(filteredStaged.length)}px">
              <VirtualList
                items={filteredStaged}
                rowHeight={CHANGE_ROW_HEIGHT}
                bind:scrollTop={stagedScroll}
                key={(_, i) => stagedKeys[i]}
                listRole="list"
                listLabel="Staged changes"
                class="h-full"
              >
                {#snippet row(f)}
                  {#if f}
                    {@const parts = formatPathParts(f.path)}
                    <div role="listitem" class="pb-0.5" style="height: {CHANGE_ROW_HEIGHT}px">
                      <div class="h-full px-2 py-1.5 rounded-full flex items-center gap-1.5 hover:bg-surfaceHover group transition-colors">
                        <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                        <button
                          type="button"
                          draggable="true"
                          ondragstart={(e) => startSidebarFileDrag(e, f.path)}
                          ondragend={endSidebarFileDrag}
                          class="flex-1 min-w-0 truncate text-left font-mono text-meta {pathClass(f.is_conflicted)}"
                          onclick={() => repoStore.selectFileDiff(f.path, true)}
                          oncontextmenu={(e) => openFileMenu(f, true, e)}
                          onkeydown={fileMenuKey}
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
                          title="Unstage {f.path}"
                          aria-label="Unstage {f.path}"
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
              onclick={() => void stageListed()}
              disabled={filteredUnstaged.length === 0}
              title={isFiltering ? `Stage the ${matching(filteredUnstaged.length)}` : "Stage all files"}
              class="text-micro lowercase font-normal text-textMuted hover:text-ok disabled:pointer-events-none disabled:opacity-50 transition-colors"
            >
              {isFiltering ? `stage ${filteredUnstaged.length} matching` : "stage all"}
            </button>
          {/if}
        </div>
        {#if !sections.unstaged}
          {#if filteredUnstaged.length === 0}
            {#if $statusViewState === "loading" || $statusViewState === "error" || $statusViewState === "stale"}
              {@render statusNotice("unstaged")}
            {:else}
              <div class="text-meta text-faint px-2 py-1.5 italic">
                {isFiltering ? `No matches for '${fileFilter}'` : "Working tree clean"}
              </div>
            {/if}
          {:else}
            <div style="height: {listHeight(filteredUnstaged.length)}px">
              <VirtualList
                items={filteredUnstaged}
                rowHeight={CHANGE_ROW_HEIGHT}
                bind:scrollTop={unstagedScroll}
                key={(_, i) => unstagedKeys[i]}
                listRole="list"
                listLabel="Unstaged changes"
                class="h-full"
              >
                {#snippet row(f)}
                  {#if f}
                    {@const parts = formatPathParts(f.path)}
                    <div role="listitem" class="pb-0.5" style="height: {CHANGE_ROW_HEIGHT}px">
                      <div class="h-full px-2 py-1.5 rounded-full flex items-center gap-1.5 hover:bg-surfaceHover group transition-colors">
                        <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                        <button
                          type="button"
                          draggable="true"
                          ondragstart={(e) => startSidebarFileDrag(e, f.path)}
                          ondragend={endSidebarFileDrag}
                          class="flex-1 min-w-0 truncate text-left font-mono text-meta {pathClass(f.is_conflicted)}"
                          onclick={() => repoStore.selectFileDiff(f.path, false)}
                          oncontextmenu={(e) => openFileMenu(f, false, e)}
                          onkeydown={fileMenuKey}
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
                            void repoStore.stageFile(f.path);
                          }}
                          title="Stage {f.path}"
                          aria-label="Stage {f.path}"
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

      <!-- Index-Flagged Files (assume-unchanged / skip-worktree) -->
      {#if flaggedFiles.length > 0}
        <div data-testid="sidebar-flagged-section">
          <div class="flex items-center justify-between px-2 mb-1">
            <button
              type="button"
              onclick={() => toggleSection("flagged")}
              aria-expanded={!sections.flagged}
              title={sections.flagged ? "Expand flagged files" : "Collapse flagged files"}
              class="flex items-center gap-1 gp-label hover:text-textPrimary transition-colors"
            >
              {#if sections.flagged}
                <ChevronRight size={12} />
              {:else}
                <ChevronDown size={12} />
              {/if}
              <span>
                Flagged Files ({isFiltering
                  ? `${filteredFlagged.length} of ${flaggedFiles.length}`
                  : flaggedFiles.length})
              </span>
            </button>
          </div>
          {#if !sections.flagged}
            {#if filteredFlagged.length === 0}
              <div class="text-meta text-faint px-2 py-1.5 italic">
                No matches for '{fileFilter}'
              </div>
            {:else}
              <div style="height: {listHeight(filteredFlagged.length)}px">
                <VirtualList
                  items={filteredFlagged}
                  rowHeight={CHANGE_ROW_HEIGHT}
                  bind:scrollTop={flaggedScroll}
                  key={(_, i) => flaggedKeys[i]}
                  listRole="list"
                  listLabel="Flagged files"
                  class="h-full"
                >
                  {#snippet row(f)}
                    {#if f}
                      {@const parts = formatPathParts(f.path)}
                      <div role="listitem" class="pb-0.5" style="height: {CHANGE_ROW_HEIGHT}px">
                        <div class="h-full px-2 py-1.5 rounded-full flex items-center gap-1.5 hover:bg-surfaceHover group transition-colors">
                          <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                          <span
                            class="flex-1 min-w-0 truncate text-left font-mono text-meta text-textPrimary"
                            title={f.path}
                          >
                            {#if parts.dir}
                              <span class="text-faint text-micro">{parts.dir}</span>
                            {/if}
                            <span class="text-textPrimary font-medium">{parts.name}</span>
                          </span>
                          <span class="flex items-center gap-1 shrink-0">
                            {#if f.assume_unchanged}
                              <span
                                class="gp-chip text-micro font-mono"
                                data-tone="warn"
                                title="Marked --assume-unchanged"
                              >
                                assume-unchanged
                              </span>
                            {/if}
                            {#if f.skip_worktree}
                              <span
                                class="gp-chip text-micro font-mono"
                                data-tone="info"
                                title="Marked --skip-worktree"
                              >
                                skip-worktree
                              </span>
                            {/if}
                          </span>
                          <button
                            type="button"
                            onclick={(e) => {
                              e.stopPropagation();
                              void clearFlaggedFile(f);
                            }}
                            title="Clear index flags on {f.path}"
                            aria-label="Clear index flags on {f.path}"
                            data-testid="sidebar-flagged-clear"
                            class="p-0.5 rounded-full opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-background hover:text-danger shrink-0"
                          >
                            <X size={12} />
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
      {/if}
    </div>
    <ScrollThumb target={bodyScroller} />
    <ScrollCue target={bodyScroller} axis="y" endLabel={sectionBelow?.label} onEnd={sectionBelow ? revealSectionBelow : undefined} />
    </div>

    <LazyMount load={loadCommitComposer} name="Commit composer" />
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
    {/if}

    <!-- Mod contributions; takes no room while no mod shows anything here. -->
    <div class="hidden shrink-0 overflow-hidden px-3 py-1.5 has-[[data-waylode-slot-host]]:flex" data-testid="sidebar-footer-slot">
      <LazyMount load={loadSlotHost} name="Sidebar footer slots" props={{ slot: "sidebar:footer" }} />
    </div>
{/snippet}

{#snippet statusNotice(section: "staged" | "unstaged")}
  {#if $statusViewState === "loading"}
    <div class="text-meta text-faint px-2 py-1.5 italic" role="status" data-testid="sidebar-{section}-loading">
      Loading status…
    </div>
  {:else if $statusViewState === "error"}
    <div class="flex items-center justify-between gap-2 px-2 py-1.5 text-meta text-danger" role="status" data-testid="sidebar-{section}-error">
      <span class="inline-flex items-center gap-1.5 min-w-0 truncate">
        <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
        <span class="truncate">Status unavailable</span>
      </span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        onclick={() => void repoStore.refresh()}
        disabled={$isLoadingStore}
        aria-busy={$isLoadingStore ? "true" : undefined}
      >
        Try again
      </button>
    </div>
  {:else if $statusViewState === "stale"}
    <div class="flex items-center justify-between gap-2 px-2 py-1.5 text-meta text-warn" role="status" data-testid="sidebar-{section}-stale">
      <span class="inline-flex items-center gap-1.5 min-w-0 truncate">
        <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
        <span class="truncate">Status stale</span>
      </span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        onclick={() => void repoStore.refresh()}
        disabled={$isLoadingStore}
        aria-busy={$isLoadingStore ? "true" : undefined}
      >
        Refresh
      </button>
    </div>
  {/if}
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
          <LazyMount load={loadAgentCommitMenu} name="Agent commit menu" props={{ compact: true, iconOnly: true, align: "left" }} />
        {/if}
        <button
          type="button"
          class="gp-icon-btn hover:text-accent"
          onclick={() => void repoStore.fetch()}
          disabled={$repoStore.isLoading || fetchBusy}
          aria-busy={fetchBusy || undefined}
          title="Fetch from remote"
          aria-label="Fetch from remote"
        >
          <DownloadCloud size={14} />
        </button>
        <button
          type="button"
          class="gp-icon-btn hover:text-accent"
          onclick={() => void repoStore.pull()}
          disabled={$repoStore.isLoading || pullBusy}
          aria-busy={pullBusy || undefined}
          title="Pull from upstream"
          aria-label="Pull from upstream"
        >
          <ArrowDownToLine size={14} />
        </button>
        <button
          type="button"
          class="gp-icon-btn hover:text-accent"
          onclick={() => void repoStore.push()}
          disabled={$repoStore.isLoading || pushBusy}
          aria-busy={pushBusy || undefined}
          title="Push to upstream"
          aria-label="Push to upstream"
        >
          <ArrowUpFromLine size={14} />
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

{#if fileMenu}
  <LazyMount
    load={loadSidebarFileMenu}
    name="File menu"
    props={{
      path: fileMenu.path,
      staged: fileMenu.staged,
      untracked: fileMenu.untracked,
      x: fileMenu.x,
      y: fileMenu.y,
      onClose: closeFileMenu,
    }}
  />
{/if}

{#if pushMenuOpen && pushMenuTrigger}
  <LazyMount
    load={loadSidebarPushMenu}
    name="Pull and push options"
    props={{
      anchor: pushMenuTrigger,
      branch: currentBranchInfo,
      onClose: () => (pushMenuOpen = false),
    }}
  />
{/if}
