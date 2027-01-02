<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { harnessStore } from "../stores/harnessStore";
  import { onMount, tick, untrack } from "svelte";
  import { currentRepoPath, repoStore, type BranchInfo, type TagInfo } from "../stores/repoStore";
  import { askConfirm, askText } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { offerBranchUndo } from "../repos/branchUndo";
  import {
    exportArchiveAction,
    offerForceMoveUndo,
    suggestedArchiveName,
  } from "../branches/commitActions";
  import { confirmForcePush, planForcePush } from "../branches/forcePush";
  import { pushNamedBranch } from "../branches/pushBranch";
  import {
    canDeleteRemoteBranch,
    chooseUpstream,
    clearUpstream,
    deleteRemoteBranch,
    deleteRemoteTag,
    pushTag,
  } from "../branches/remoteRefActions";
  import { filterStore } from "../stores/filterStore";
  import { debounce } from "../async/debounce";
  import { describeError } from "../ui/copy/describeFailure";
  import { copyText as copyToClipboard } from "../desktop/clipboard";
  import { mergeRef, type MergeMode, type MergeRequest } from "../branches/mergeSelection";
  import LazyMount from "./LazyMount.svelte";
  import { loadMergeBranchDialog } from "./lazyLoaders";
  import { focusAdjacentToMenuOpener } from "../ui/focusTrap";
  import {
    branchLeafName,
    countFolder,
    filterBranchSections,
    groupBranches,
    highlightMatches,
    isStaleBranch,
    checkoutNameFor,
  } from "../branches/groupBranches";
  import {
    flattenRows,
    folderToggleAction,
    type FolderHeaderRow,
    type SectionHeaderRow,
    type TagRow,
  } from "../branches/flattenRows";
  import type { BranchFilterTab, BranchSection } from "../branches/types";
  import { escalateDeleteDecision } from "../branches/deleteEscalation";
  import { branchTooltip, tagTooltip } from "../branches/branchTooltip";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { openPullRequest } from "../github/openPullRequest";
  import { branchNames, pullRequestForBranch } from "../github/pullRequestMatch";
  import PullRequestChip from "./github/PullRequestChip.svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { LAYERS } from "../ui/layers";
  import BranchHealthDot from "./BranchHealthDot.svelte";
  import ScrollCue from "./ScrollCue.svelte";
  import { ownScroll } from "../dom/ownedScroll";
  import ScrollThumb from "./ScrollThumb.svelte";
  import EmptyState from "./EmptyState.svelte";
  import FreshnessBadge from "./FreshnessBadge.svelte";
  import { freshnessStore } from "../provenance/store";
  import {
    buildRowOffsets,
    clampScrollTopToOffsets,
    rowTop,
    scrollOffsetToCenter,
    scrollOffsetToReveal,
    totalRowHeight,
    windowFromOffsets,
  } from "../sidebar/rowWindow";
  import { popover, popoverExit, restoreFocusTo, type DismissReason } from "../ui/popover";
  import { parsePinned, pinnedKey, prunePinnedIndex, saveRepoPins, serializePinned } from "../branches/pins";
  import { browserStorage } from "../repos/persist";
  import { repoScope } from "../repos/repoScope.svelte";
  import {
    branchRowHeight,
    branchRowLines,
    sidebarRowHeight,
    BRANCH_OVERSCAN,
  } from "../sidebar/metrics";
  import { formatTimestamp, timestampTitle } from "../ui/timestampStyle";
  import { plural, signatureLabel } from "../format";
  import { densityStore } from "../stores/densityStore";
  import { portal } from "../dom/portal";
  import Checkbox from "./Checkbox.svelte";
  import ChurnBar from "./ChurnBar.svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Archive from "@lucide/svelte/icons/archive";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Cloud from "@lucide/svelte/icons/cloud";
  import Copy from "@lucide/svelte/icons/copy";
  import Crosshair from "@lucide/svelte/icons/crosshair";
  import Download from "@lucide/svelte/icons/download";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import GitCompare from "@lucide/svelte/icons/git-compare";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import Loader2 from "@lucide/svelte/icons/loader-2";
  import Link from "@lucide/svelte/icons/link";
  import Link2 from "@lucide/svelte/icons/link-2";
  import MoreHorizontal from "@lucide/svelte/icons/more-horizontal";
  import Pencil from "@lucide/svelte/icons/pencil";
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Search from "@lucide/svelte/icons/search";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Star from "@lucide/svelte/icons/star";
  import Tag from "@lucide/svelte/icons/tag";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import Unlink from "@lucide/svelte/icons/unlink-2";
  import Upload from "@lucide/svelte/icons/upload";
  import X from "@lucide/svelte/icons/x";

  const FILTER_DEBOUNCE_MS = 80;
  // First-paint estimates for the context menu before the portaled node
  // reports its real offsetWidth/offsetHeight (conditional items make any
  // guess wrong, so these are only a flash-length placeholder).
  const MENU_ESTIMATED_W = 176; // min-w-44
  const MENU_ESTIMATED_H = 260;

  let query = $state("");
  let debouncedQuery = $state("");
  const applyFilter = debounce((q: string) => (debouncedQuery = q), FILTER_DEBOUNCE_MS);
  const statusViewState = repoStore.repoStatusViewState;
  const isLoadingStore = repoStore.isLoading;
  const tagSignatures = repoStore.tagSignatures;
  const verifyingTags = repoStore.verifyingTags;

  interface CreateTagRequest {
    at?: { name: string; commitId: string };
    target: ReturnType<typeof repoStore.captureTarget>;
  }
  let createTagRequest = $state<CreateTagRequest | null>(null);
  let createTagName = $state("");
  let createTagMessage = $state("");
  let createTagSign = $state(false);
  let createTagSigningKey = $state("");
  let creatingTag = $state(false);

  // Row heights follow the density store AND the row-layout preference, so
  // window math, row styles, and app.css's content-visibility hint can never
  // drift apart. Both helpers fail-close unknown values to the roomier
  // height: a row drawn too tall is untidy, a row drawn too short clips its
  // own content and desynchronises the window.
  let rowLayout = $derived($interfaceStore.branchRowLayout);
  /** Section headers, folder headers and tag rows: always one line. */
  let HEADER_HEIGHT = $derived(branchRowHeight($densityStore));
  /** Branch rows: three lines unless the reader asked for a denser list. */
  let BRANCH_HEIGHT = $derived(sidebarRowHeight("branch", $densityStore, rowLayout));
  /** The same answer `sidebarRowHeight` reads, so markup and height agree. */
  let rowLines = $derived(branchRowLines(rowLayout));
  let multiLine = $derived(rowLines > 1);
  // Spacious mode breathes: slightly larger gaps between the chrome bands.
  // Compact stays genuinely tight. Class literals are spelled out in full so
  // Tailwind's scanner sees every variant.
  let gapBand = $derived(
    $densityStore === "compact"
      ? "mb-1"
      : $interfaceStore.density === "spacious"
        ? "mb-2"
        : "mb-1.5",
  );
  // Equal icon pills: one literal so Tailwind keeps every utility.
  const headerActionClass =
    "gp-chip h-6 min-w-0 flex-1 basis-0 justify-center bg-surface font-medium text-textMuted hover:bg-surfaceHover hover:text-textPrimary";
  // Hover motion for every row in the list: what the `gp-row` primitive
  // animates, on its tokens. The ring is box-shadow, which design-lint rule 9
  // keeps out of transitions, so it changes on the instant. On Tailwind's
  // 150ms slow-start default the fill trailed that ring by a visible beat;
  // on the 80ms fast-out curve it lands with it. The `transition-[…]`
  // spelling is the one the reduced-motion rules in app.css switch off.
  const ROW_MOTION =
    "transition-[color,background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)";
  // The hover-revealed controls and the status dots they replace crossfade in
  // one spot, so they share one timing, and a revealed button's own hover
  // fill moves with its fade instead of snapping.
  const REVEAL_MOTION =
    "transition-[opacity,color,background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)";
  // Fill and ring of a branch or tag row, at rest and under the pointer. Every
  // state takes one step on hover: the checked-out, selected and keyboard rows
  // used to change nothing, and they are the rows hovered most. Text colour
  // stays with the caller (a selected tag reads in accent, a branch does not).
  function rowSurface(current: boolean, selected: boolean, keyboard: boolean): string {
    if (current) return "bg-accent/15 ring-accent/40 hover:bg-accent/20 hover:ring-accent/60";
    if (selected) return "bg-accent/10 ring-accent/20 hover:bg-accent/15 hover:ring-accent/40";
    if (keyboard) return "bg-surfaceHover ring-border hover:ring-accent/30";
    return "ring-border/60 hover:bg-surfaceHover hover:ring-border";
  }
  let gapChips = $derived(
    $densityStore === "compact"
      ? "mb-1.5"
      : $interfaceStore.density === "spacious"
        ? "mb-2.5"
        : "mb-2",
  );
  // The list's bottom padding clears the last row off the edge once the fade
  // is gone at the end of the list.
  let scrollerAir = $derived(
    $densityStore === "compact"
      ? "pb-1"
      : $interfaceStore.density === "spacious"
        ? "pb-3"
        : "pb-2",
  );
  /** The chevron band and fade ramp at a scroll edge (`--gp-sidebar-cue-band` + `-ramp` in app.css, 2rem + 0.5rem). */
  const CUE_CLEAR_PX = 40;

  let activeTab = $state<BranchFilterTab>("all");
  let pinnedNames = $state<Set<string>>(new Set());
  let creating = $state(false);
  let createName = $state("");
  let createOrphan = $state(false);
  let suggesting = $state(false);
  let collapsed = $state<Record<string, boolean>>({});
  let selectedIndex = $state<number>(-1);
  let locateName = $state<string | null>(null);
  let menu = $state<{ x: number; y: number; branch?: BranchInfo; tag?: TagInfo } | null>(null);
  let menuEl: HTMLDivElement | undefined = $state();
  /** Header Create pill. Separate from the row context menu so opening it cannot run both actions. */
  let createMenuOpen = $state(false);
  let createMenuTrigger = $state<HTMLButtonElement | null>(null);
  let createMenuEl = $state<HTMLDivElement | null>(null);
  /** Element focused when the menu opened; Escape/Tab hand focus back to it. */
  let openerEl: HTMLElement | null = null;
  /** Roving index among [role=menuitem] children for arrow-key cycling. */
  let menuIndex = $state(-1);
  let mergeRequest = $state<MergeRequest | null>(null);

  let containerEl: HTMLDivElement | undefined = $state();
  let chipScroller: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let viewportHeight = $state(450);

  // The lists are read through identity-compared deriveds: repoStore
  // publishes a fresh object on every commit-message keystroke and status
  // poll, and a walk of `$repoStore.branches` here regrouped, refiltered and
  // re-measured the whole branch list on each one. The store keeps each
  // array's identity until its contents change.
  const listStatuses = $derived($repoStore.statuses);
  const listBranches = $derived($repoStore.branches);
  const listTags = $derived($repoStore.tags);
  let workAdd = $derived(listStatuses.reduce((n, s) => n + (s.additions || 0), 0));
  let workDel = $derived(listStatuses.reduce((n, s) => n + (s.deletions || 0), 0));
  let statsPending = $derived($repoStore.statsPending ?? false);
  let statsFailed = $derived($repoStore.statsFailed ?? false);

  // Grouping, filtering, and flattening pipeline
  let groupedSections = $derived(groupBranches(listBranches, listTags, pinnedNames));
  let filteredSections = $derived(filterBranchSections(groupedSections, debouncedQuery, activeTab));
  let allRows = $derived(flattenRows(filteredSections, isCollapsed));

  // Virtual windowing over rows of DIFFERENT heights: a multi-line branch row
  // is taller than the headers around it, so `index * one height` is no
  // longer where row `index` starts. rowOffsets is the prefix-sum array every
  // position question is answered from — it rebuilds O(n) on the same
  // dependencies flattenRows already walks, and each lookup is O(log n).
  //
  // Every scroll position in this component reads it: the window, the
  // spacer, the slice transform, keyboard navigation and "locate branch".
  // A second source of geometry is exactly how a variable-height list starts
  // scrolling to the wrong row.
  let rowHeights = $derived(
    allRows.map((row) => sidebarRowHeight(row.kind, $densityStore, rowLayout))
  );
  let rowOffsets = $derived(buildRowOffsets(rowHeights));

  // clampScrollTopToOffsets mirrors VirtualList: after a filter/density
  // change shrinks the list under a deep anchor, the raw scrollTop would
  // paint one frame of tail-only rows until the browser's async clamp
  // round-trips; clamping here keeps that frame correct too. The empty-band
  // guarantee lives inside windowFromOffsets.
  let win = $derived.by(() =>
    windowFromOffsets(
      clampScrollTopToOffsets(scrollTop, rowOffsets, viewportHeight),
      viewportHeight,
      rowOffsets,
      BRANCH_OVERSCAN
    )
  );
  let visibleRows = $derived(allRows.slice(win.start, win.end));
  let totalHeight = $derived(totalRowHeight(rowOffsets));
  let offsetY = $derived(rowTop(rowOffsets, win.start));

  // Counts for quick filter tabs. The pinned chip mirrors the Pinned SECTION,
  // which only lists names that still resolve to live branches — counting the
  // stored set would advertise pins whose branches were deleted elsewhere.
  let localCount = $derived(listBranches.filter((b) => !b.is_remote).length);
  let remoteCount = $derived(listBranches.filter((b) => b.is_remote).length);
  let pinnedCount = $derived(
    groupedSections.find((s) => s.kind === "pinned")?.branchCount ?? 0
  );
  let staleCount = $derived(
    listBranches.filter((b) => isStaleBranch(b.last_commit_timestamp)).length
  );
  let activeCount = $derived(listBranches.length - staleCount);

  function isCollapsed(id: string, kind: BranchSection["kind"]): boolean {
    if (id in collapsed) return collapsed[id];
    return kind === "remote" || kind === "tags";
  }

  // Same lookup the rows use. A last-click flag would stay on Expand after
  // the reader opened the one folder that was closed.
  let folderToggle = $derived(folderToggleAction(groupedSections, isCollapsed));
  let offerExpand = $derived(folderToggle.action === "expand");

  function toggle(id: string, kind: BranchSection["kind"]) {
    collapsed = { ...collapsed, [id]: !isCollapsed(id, kind) };
  }

  function collapseAll() {
    const next: Record<string, boolean> = {};
    for (const section of groupedSections) {
      next[section.id] = true;
      const walk = (folders: typeof section.folders) => {
        for (const f of folders) {
          next[f.id] = true;
          walk(f.folders);
        }
      };
      walk(section.folders);
    }
    collapsed = next;
  }

  function expandAll() {
    const next: Record<string, boolean> = {};
    for (const section of groupedSections) {
      next[section.id] = false;
      const walk = (folders: typeof section.folders) => {
        for (const f of folders) {
          next[f.id] = false;
          walk(f.folders);
        }
      };
      walk(section.folders);
    }
    collapsed = next;
  }

  function togglePin(branchName: string, e?: MouseEvent) {
    e?.stopPropagation();
    const next = new Set(pinnedNames);
    if (next.has(branchName)) {
      next.delete(branchName);
    } else {
      next.add(branchName);
    }
    pinnedNames = next;
    savePinned();
  }

  /**
   * Unpin from a row's star. The star is drawn only while the branch is
   * pinned, so unpinning removes the very button that was activated: without
   * this, a keyboard user's focus falls to <body>. Focus goes to the row's
   * name button when the row survives (the branch's own row under Local),
   * and to the list when it does not (its copy under Pinned is gone).
   */
  async function unpinFromRow(branchName: string, e: MouseEvent) {
    const star = e.currentTarget instanceof HTMLElement ? e.currentTarget : null;
    const row = star?.parentElement ?? null;
    const hadFocus = star !== null && document.activeElement === star;
    togglePin(branchName, e);
    if (!hadFocus) return;
    await tick();
    const next = row?.isConnected
      ? row.querySelector<HTMLElement>(":scope > button")
      : (containerEl ?? null);
    next?.focus();
  }

  /** Sorted serialization of the pin list last applied to `pinnedNames`.
   * repoStore republishes a fresh object on every status poll (~6s), so
   * rebuilding the Set per emission would recompute grouping, filtering,
   * and the virtual window each tick; keep the Set's identity stable until
   * the stored pin LIST value genuinely changes. */
  let pinnedSignature: string | null = null;

  function loadPinned() {
    const path = $repoStore.currentPath;
    if (!path) return;
    let raw: string | null = null;
    try {
      raw = localStorage.getItem(pinnedKey(path));
    } catch {}
    // Apply the parsed result UNCONDITIONALLY: a repo with no stored entry
    // parses to an empty set that must overwrite whatever pins the previous
    // repo left in state — otherwise they leak across repos and later get
    // persisted into this repo's key.
    const names = parsePinned(raw);
    const signature = names.join("\u0000");
    if (signature !== pinnedSignature) {
      pinnedSignature = signature;
      pinnedNames = new Set(names);
    }
  }

  function savePinned() {
    const path = $repoStore.currentPath;
    if (!path) return;
    // saveRepoPins writes the blob and bumps the repo to the front of the
    // pinned-index (MRU), which is what lets prunePinnedIndex later evict
    // stale repos' keys without knowing their paths up front.
    saveRepoPins(browserStorage(), path, serializePinned(pinnedNames));
  }

  function locateCurrentBranch() {
    const curr = $repoStore.currentBranch;
    if (!curr) return;

    const nextCollapsed: Record<string, boolean> = { ...collapsed, local: false };
    const parts = curr.split("/").filter(Boolean);
    let path = "local";
    for (let i = 0; i < parts.length - 1; i++) {
      path += `/${parts[i]}`;
      nextCollapsed[path] = false;
    }
    collapsed = nextCollapsed;
    locateName = curr;
  }

  $effect(() => {
    const name = locateName;
    if (!name) return;
    const idx = allRows.findIndex((r) => r.kind === "branch" && r.branch.name === name);
    if (idx < 0) {
      untrack(() => {
        if (allRows.length > 0) locateName = null;
      });
      return;
    }
    untrack(() => {
      locateName = null;
      if (!containerEl) return;
      selectedIndex = idx;
      containerEl.scrollTo({
        top: scrollOffsetToCenter(rowOffsets, idx, viewportHeight),
        behavior: "smooth",
      });
    });
  });

  $effect(() => {
    if (selectedIndex >= allRows.length) {
      untrack(() => {
        selectedIndex = allRows.length > 0 ? allRows.length - 1 : -1;
      });
    }
  });

  /**
   * Provenance freshness for every branch tip, in one batched call.
   *
   * Keyed by tip sha rather than branch name so two refs at the same commit —
   * a local branch and its remote — cost one measurement and always agree.
   *
   * The base is the repository's default branch, because that is what the
   * badge is claiming: not that the verified tree changed (it cannot), but how
   * far the mainline has moved past the point where it was checked. Without a
   * default branch we send null and the backend measures against HEAD.
   *
   * Both effects read only the repository key and these derived values, never
   * `$repoStore` itself: reading the store makes an effect re-run on every
   * emission — a status poll, a diff selection, a loading flag — and each
   * re-run here was a batch. These notify only when they change, so the batch
   * is asked again when the branches are re-read (a refresh, which is also
   * when a new note can have been written) or the repository changes, and not
   * otherwise. The reset depends on the repository alone.
   */
  const freshness = freshnessStore.consumer("branches");
  const branchInfos = $derived($repoStore.branches);
  const branchTips = $derived([...new Set(branchInfos.map((b) => b.tip_commit_id))]);
  const defaultBranchName = $derived(
    branchInfos.find((b) => b.is_default && !b.is_remote)?.name ?? null,
  );

  $effect(() => {
    const path = $currentRepoPath;
    const tips = branchTips;
    const base = defaultBranchName;
    if (!path || tips.length === 0) return;
    void freshness.load(path, tips, base);
  });

  $effect(() => {
    // A repository switch must not leave the previous repository's
    // verifications painted onto this one's branches. Idempotent, so it
    // cannot drop a load already made for this repository.
    freshnessStore.forRepo($currentRepoPath);
  });

  function selectRef(name: string) {
    const next = $filterStore.selectedBranch === name ? null : name;
    filterStore.selectBranch(next);
  }

  function checkoutName(name: string) {
    void repoStore.checkoutBranch(name);
  }

  function handleKeydown(e: KeyboardEvent) {
    // Native buttons own Enter/Space. The list must not turn a copy or merge
    // click into history selection just because a row was previously selected.
    if (e.target instanceof HTMLButtonElement && (e.key === "Enter" || e.key === " ")) return;
    if (e.key === "Escape") {
      if (query || menu) {
        e.preventDefault();
        query = "";
        debouncedQuery = "";
        // Tree-level Escape: focus is already in the list, so no restore.
        closeMenu();
      }
      return;
    }
    if (e.target instanceof HTMLInputElement) return;

    if (e.key === "ArrowDown") {
      e.preventDefault();
      selectedIndex = Math.min(allRows.length - 1, selectedIndex + 1);
      ensureVisible(selectedIndex);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      selectedIndex = Math.max(0, selectedIndex - 1);
      ensureVisible(selectedIndex);
    } else if (e.key === "Enter" || e.key === " ") {
      if (selectedIndex >= 0 && selectedIndex < allRows.length) {
        e.preventDefault();
        const row = allRows[selectedIndex];
        if (row.kind === "section-header") {
          toggle(row.sectionId, row.section.kind);
        } else if (row.kind === "folder-header") {
          toggle(row.folderId, "local");
        } else if (row.kind === "branch") {
          if (e.metaKey || e.ctrlKey) {
            checkoutName(checkoutNameFor(row.branch));
          } else {
            selectRef(row.branch.name);
          }
        } else if (row.kind === "tag") {
          selectRef(row.tag.name);
        }
      }
    } else if (e.key === "ArrowRight") {
      if (selectedIndex >= 0 && selectedIndex < allRows.length) {
        const row = allRows[selectedIndex];
        if (row.kind === "section-header" && isCollapsed(row.sectionId, row.section.kind)) {
          toggle(row.sectionId, row.section.kind);
        } else if (row.kind === "folder-header" && isCollapsed(row.folderId, "local")) {
          toggle(row.folderId, "local");
        }
      }
    } else if (e.key === "ArrowLeft") {
      if (selectedIndex >= 0 && selectedIndex < allRows.length) {
        const row = allRows[selectedIndex];
        if (row.kind === "section-header" && !isCollapsed(row.sectionId, row.section.kind)) {
          toggle(row.sectionId, row.section.kind);
        } else if (row.kind === "folder-header" && !isCollapsed(row.folderId, "local")) {
          toggle(row.folderId, "local");
        }
      }
    }
  }

  function ensureVisible(index: number) {
    if (!containerEl) return;
    // Reads the same offsets the window does, so a list of mixed row heights
    // reveals the row the reader actually selected. null means "already fully
    // visible" — distinct from "scroll to 0", which is why it is not a number.
    // The scroller's own position, not the `scrollTop` state: that state only
    // follows `scroll` events, which a busy frame delivers late, so a second
    // arrow key pressed before the first scroll's event landed was measured
    // against a stale offset and left its row clipped at the edge.
    const top = scrollOffsetToReveal(rowOffsets, index, containerEl.scrollTop, containerEl.clientHeight, CUE_CLEAR_PX);
    if (top !== null) containerEl.scrollTo({ top });
  }

  async function submitCreate() {
    const name = createName.trim();
    if (!name) return;
    // Captured at submit, before any prompt: the branch lands in the
    // repository the form was filled in for, whichever path runs.
    const target = repoStore.captureTarget();
    if (createOrphan) {
      const confirmed = await askConfirm({
        title: "Create orphan branch?",
        message: `Create and switch to orphan branch "${name}"? Tracked files will be cleared from the working tree and index for a new root commit.`,
        confirmLabel: "Create orphan",
        destructive: true,
      });
      if (!confirmed) return;
      const outcome = await repoStore.createOrphanBranch(name, target);
      if (!reportFailure(outcome, "Couldn't create the orphan branch")) return;
      createName = "";
      createOrphan = false;
      creating = false;
      return;
    }
    const outcome = await repoStore.createBranch(name, undefined, target);
    // F14: a failed create keeps the form open and the typed name intact.
    if (!outcome.ok) return;
    createName = "";
    creating = false;
  }

  async function suggestName() {
    // In-flight flag guards same-tick double clicks: the disabled attribute
    // only updates after Svelte flushes, so two rapid clicks could both pass.
    if (suggesting) return;
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const epoch = tabScope.epoch;
    suggesting = true;
    try {
      const gen = await harnessStore.suggestBranchName(repo);
      // The suggestion raced a tab switch: it belongs to another repo now,
      // even when the person has since switched back (the epoch counts
      // switches, the path only compares endpoints).
      if (!tabScope.isCurrent(epoch)) return;
      const raw = (gen?.text || "").trim().split(/\s+/)[0] || "";
      if (raw) createName = raw.replace(/^[#`]+/, "").replace(/[`]+$/, "");
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      repoStore.setError(describeError(err, "repo"));
    } finally {
      // A switch already cleared the flag; a stale request must not clear the
      // new repository's own in-flight one.
      if (tabScope.isCurrent(epoch)) suggesting = false;
    }
  }

  function trackOpener(event: MouseEvent) {
    const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    openerEl = event.currentTarget instanceof HTMLElement ? event.currentTarget : active;
    menuIndex = -1;
  }

  function openBranchMenu(e: MouseEvent, branch: BranchInfo) {
    e.preventDefault();
    e.stopPropagation();
    createMenuOpen = false;
    trackOpener(e);
    menu = { x: e.clientX, y: e.clientY, branch };
  }

  function openTagMenu(e: MouseEvent, tag: TagInfo) {
    e.preventDefault();
    e.stopPropagation();
    createMenuOpen = false;
    trackOpener(e);
    menu = { x: e.clientX, y: e.clientY, tag };
  }

  /**
   * Single close path so every dismissal also drops the opener reference.
   * Escape passes restoreFocus to hand keyboard users back to where they
   * came from; Tab advances outside the menu and pointer dismissals leave
   * focus wherever the click landed.
   */
  function closeMenu(opts: { restoreFocus?: boolean } = {}) {
    const opener = openerEl;
    menu = null;
    openerEl = null;
    menuIndex = -1;
    // A refresh can delete the branch whose row opened this menu; focusing a
    // detached node silently drops keyboard focus to <body>.
    if (opts.restoreFocus && opener?.isConnected) opener.focus();
  }

  function closeCreateMenu(opts: { restoreFocus?: boolean } = {}) {
    if (!createMenuOpen) return;
    createMenuOpen = false;
    if (opts.restoreFocus) restoreFocusTo(createMenuTrigger);
  }

  async function toggleCreateMenu() {
    if (createMenuOpen) {
      closeCreateMenu({ restoreFocus: true });
      return;
    }
    // One menu at a time. The pill only opens this menu; Branch and Tag run later.
    closeMenu();
    createMenuOpen = true;
    await tick();
    createMenuEl?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
  }

  function chooseCreateBranch() {
    closeCreateMenu();
    creating = !creating;
    if (!creating) createOrphan = false;
  }

  function chooseCreateTag() {
    closeCreateMenu();
    void runCreateTag();
  }

  /** Live item query: conditional gating (is_current/is_remote) changes the
   * list while the menu is open, so it must never be captured once. */
  function menuItemEls(): HTMLButtonElement[] {
    if (!menuEl) return [];
    return [...menuEl.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  }

  function handleMenuKeydown(e: KeyboardEvent) {
    if (e.key === "Tab") {
      e.preventDefault();
      if (menuEl) focusAdjacentToMenuOpener(menuEl, openerEl, e.shiftKey);
      closeMenu();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      closeMenu({ restoreFocus: true });
      return;
    }
    const items = menuItemEls();
    if (items.length === 0) return;
    let next = -1;
    if (e.key === "ArrowDown") next = menuIndex < 0 ? 0 : (menuIndex + 1) % items.length;
    else if (e.key === "ArrowUp") {
      next = menuIndex < 0 ? items.length - 1 : (menuIndex - 1 + items.length) % items.length;
    } else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = items.length - 1;
    else return;
    e.preventDefault();
    menuIndex = next;
    items[menuIndex]?.focus();
  }

  // A background refresh can land while the menu is open; actions must run
  // against the branch as it exists NOW (is_current/is_remote gating), not
  // the snapshot captured at right-click time.
  function liveBranch(stale: BranchInfo): BranchInfo {
    return $repoStore.branches.find((b) => b.name === stale.name && b.is_remote === stale.is_remote) ?? stale;
  }

  async function copyText(value: string) {
    closeMenu({ restoreFocus: true });
    if (!(await copyToClipboard(value))) {
      repoStore.setError("Couldn't copy to clipboard");
    } else {
      toastStore.success(`Copied ${value}`);
    }
  }

  function runMerge(branch?: BranchInfo, mode: MergeMode = "default") {
    closeMenu({ restoreFocus: true });
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    mergeRequest = {
      repoPath,
      targetBranch: $repoStore.currentBranch,
      sourceRef: branch ? mergeRef(branch) : "",
      mode,
    };
  }

  function runCreateTag(at?: { name: string; commitId: string }) {
    closeMenu();
    // The repository this was asked about, held across the dialog.
    const target = repoStore.captureTarget();
    createTagName = "";
    createTagMessage = "";
    createTagSign = false;
    createTagSigningKey = "";
    createTagRequest = { at, target };
  }

  async function submitCreateTag(e: SubmitEvent) {
    e.preventDefault();
    if (!createTagRequest || creatingTag) return;
    const trimmed = createTagName.trim();
    if (!trimmed) return;
    const req = createTagRequest;
    const rawMsg = createTagMessage.trim();
    const message = rawMsg || (createTagSign ? `Tag ${trimmed}` : undefined);
    const signingKey = createTagSigningKey.trim() || undefined;
    creatingTag = true;
    try {
      const outcome = createTagSign
        ? await repoStore.createTag(trimmed, req.at?.commitId, message, req.target, {
            sign: true,
            signingKey,
          })
        : await repoStore.createTag(trimmed, req.at?.commitId, message, req.target);
      createTagRequest = null;
      reportFailure(outcome, "Couldn't create the tag");
    } finally {
      creatingTag = false;
    }
  }

  async function runVerifyTagSignature(tag: TagInfo) {
    closeMenu({ restoreFocus: true });
    const check = await repoStore.verifyTagSignature(tag.name);
    const label = signatureLabel(check);
    if (check && label.ok) {
      toastStore.success(`${tag.name}: ${label.text}${check.signer ? ` (${check.signer})` : ""}`);
    } else if (check) {
      toastStore.info(`${tag.name}: ${label.text}`);
    } else {
      toastStore.error(`Couldn't verify signature for ${tag.name}`);
    }
  }

  async function runDeleteTag(tag: TagInfo) {
    closeMenu();
    const target = repoStore.captureTarget();
    const ok = await askConfirm({
      title: "Delete tag",
      message: `Delete tag ${tag.name}? The commit it points at is untouched.`,
      confirmLabel: "Delete",
    });
    if (!ok) return;
    const outcome = await repoStore.deleteTag(tag.name, target);
    reportFailure(outcome, "Couldn't delete the tag");
  }

  function runPushTag(tag: TagInfo) {
    closeMenu();
    void pushTag(tag);
  }

  function runDeleteRemoteTag(tag: TagInfo) {
    closeMenu();
    void deleteRemoteTag(tag);
  }

  async function runRename(branch: BranchInfo) {
    closeMenu();
    const target = repoStore.captureTarget();
    const next = await askText({
      title: "Rename branch",
      message: branch.name,
      initialValue: branch.name,
      confirmLabel: "Rename",
    });
    const trimmed = next?.trim();
    if (!trimmed || trimmed === branch.name) return;
    const outcome = await repoStore.renameBranch(branch.name, trimmed, target);
    reportFailure(outcome, "Couldn't rename the branch");
  }

  async function runForcePush(branch: BranchInfo) {
    closeMenu();
    const outcome = await confirmForcePush(branch);
    if (outcome) reportFailure(outcome, "Couldn't force push the branch");
  }

  async function runForceMove(branch: BranchInfo) {
    closeMenu();
    const target = repoStore.captureTarget();
    const destination = await askText({
      title: "Move branch to commit",
      message: `Target commit or revision for "${branch.name}"`,
      placeholder: "HEAD or commit SHA",
      confirmLabel: "Next",
      validate: (value) => (value.trim() ? null : "Enter a commit SHA or revision."),
    });
    const trimmed = destination?.trim();
    if (!trimmed) return;
    const confirmed = await askConfirm({
      title: "Move branch pointer?",
      message: `Force-move "${branch.name}" to ${trimmed}? Commits unique to "${branch.name}" may become unreachable until undone.`,
      confirmLabel: "Move branch",
      destructive: true,
    });
    if (!confirmed) return;
    const outcome = await repoStore.forceMoveBranch(branch.name, trimmed, target);
    if (!reportFailure(outcome, "Couldn't move the branch")) return;
    offerForceMoveUndo(branch.name, outcome.output, trimmed, target);
  }

  async function runDelete(branch: BranchInfo) {
    closeMenu();
    // Both confirms and the Undo run against the repository this was asked in.
    const target = repoStore.captureTarget();
    // Two-step escalation (WorktreesPanel's armed remove is the house style):
    // the first confirm runs the SAFE delete. Only an explicit second confirm
    // — shown when git refused because the branch is unmerged — retries with
    // force. The backend still refuses force-deletes of the default branch or
    // any worktree-checked-out branch regardless of what this dialog offers.
    const ok = await askConfirm({
      title: "Delete branch",
      message: `Delete branch ${branch.name}?`,
      confirmLabel: "Delete",
    });
    if (!ok) return;
    const branchSha = branch.tip_commit_id;
    const branchName = branch.name;
    const tips = branchSha ? [{ name: branchName, tip: branchSha }] : [];
    const outcome = await repoStore.deleteBranch(branch.name, false, target);
    if (outcome.ok) {
      offerBranchUndo(`Deleted branch "${branchName}"`, tips, target);
      return;
    }
    const decision = escalateDeleteDecision(outcome.error ?? "", branch);
    if (!decision.canRetryForce || !decision.message) {
      reportFailure(outcome, "Couldn't delete the branch");
      return;
    }
    const forceOk = await askConfirm({
      title: "Force-delete branch",
      message: decision.message,
      confirmLabel: "Force delete",
    });
    if (!forceOk) return;
    const forceOutcome = await repoStore.deleteBranch(branch.name, true, target);
    if (!reportFailure(forceOutcome, "Couldn't force-delete the branch")) return;
    offerBranchUndo(`Force deleted branch "${branchName}"`, tips, target);
  }

  function runSetUpstream(branch: BranchInfo) {
    closeMenu();
    void chooseUpstream(branch);
  }

  function runUnsetUpstream(branch: BranchInfo) {
    closeMenu();
    void clearUpstream(branch);
  }

  function runDeleteRemote(branch: BranchInfo) {
    closeMenu();
    void deleteRemoteBranch(branch);
  }

  async function runCompare(branch: BranchInfo) {
    closeMenu();
    const from = $repoStore.currentBranch || $repoStore.defaultBranch || "main";
    // The row's own ref. A remote row is sent fully qualified
    // (`refs/remotes/origin/feat`): its local name would compare a same-named
    // local branch, and the short `origin/feat` resolves to a local branch
    // literally named `origin/feat` before the remote-tracking one.
    await repoStore.selectRangeDiff(from, branch.is_remote ? mergeRef(branch) : branch.name);
  }

  // Which items the open menu renders. A background refresh can flip
  // is_current/is_remote while the menu is up; the item list then changes
  // height under the old clamp, so the measure effect must re-run on this
  // signature — not just on mount.
  // Once per read, not per row.
  const pullRequestScope = $derived({
    defaultBranch: $repoStore.defaultBranch,
    remote: $currentPullRequests.read?.remote,
    branchNames: branchNames($repoStore.branches),
  });
  function pullRequestOf(branch: BranchInfo) {
    return pullRequestForBranch($currentPullRequests.byHead, branch, pullRequestScope);
  }

  let menuShape = $derived.by(() => {
    if (!menu) return "";
    const b = menu.branch ? liveBranch(menu.branch) : null;
    return b
      ? `${pinnedNames.has(b.name)}|${b.is_current}|${b.is_remote}|${!!b.upstream}|${pullRequestOf(b)?.number ?? ""}`
      : menu.tag
        ? "tag"
        : "";
  });

  /**
   * Placement and dismissal, from the shared popover owner.
   *
   * `click` on the bubble phase, not `pointerdown` on capture: the menu
   * container stops propagation on its own clicks, and that is what keeps
   * "Copy name" from closing the menu it was invoked from. Capture would
   * silently take that away. A right-click elsewhere dismisses too — row
   * handlers stop propagation when they open their own menu, so opening a
   * second menu is not a dismissal of the first.
   *
   * `revision` is the menu's item signature, because a background refresh can
   * flip is_current/is_remote while the menu is up and change its height
   * under an already-clamped position. Conditional items are also why the
   * estimate below is only a flash-length placeholder — the owner measures
   * the real box. Escape stays with `handleMenuKeydown`.
   */
  const dismissal = $derived({
    anchor: { kind: "point" as const, x: menu?.x ?? 0, y: menu?.y ?? 0 },
    estimate: { width: MENU_ESTIMATED_W, height: MENU_ESTIMATED_H },
    revision: menuShape,
    dismiss: {
      pointer: "click" as const,
      contextmenu: true,
      resize: true,
      escape: "none" as const,
    },
    // A resize invalidates the clamped position; closing beats repositioning
    // a menu the user has almost certainly abandoned.
    onDismiss: () => closeMenu(),
  });

  const createMenuPopover = $derived({
    anchor: {
      kind: "element" as const,
      element: createMenuTrigger,
      gap: 6,
      place: "below" as const,
    },
    estimate: { width: 168, height: 76 },
    inset: 8,
    dismiss: {
      inside: "[data-branch-create-trigger], [data-branch-create-menu]",
      pointer: "pointerdown" as const,
      escape: "capture" as const,
      scroll: true,
      resize: true,
    },
    menuKeyboard: true,
    onDismiss: (reason: DismissReason) => closeCreateMenu({ restoreFocus: reason === "escape" }),
  });

  $effect(() => {
    menuShape;
    const el = menuEl;
    if (!menu || !el) return;
    // Initial open (or a refresh that left focus outside) routes keys into
    // the menu; never steal focus back from an item mid-navigation.
    if (!el.contains(document.activeElement)) el.focus();
  });

  $effect(() => {
    if ($currentRepoPath) untrack(loadPinned);
  });

  /**
   * The list is mounted once per window, so a tab switch re-points the store
   * and nothing else. Everything below is the repository being left: what was
   * typed, which folders were opened, the highlighted row, an open context menu
   * (an open context menu included), a half-typed new branch name, and how far
   * the list was scrolled. The merge dialog is NOT closed here: it carries the
   * repository it was opened for and owns this case itself, staying up with
   * "The repository changed" and refusing to merge (`mergeBlockedReason`,
   * pinned by the `branches` harness). Closing it from under that contract
   * would also take away the one place that says why. The pins are re-read for
   * the new repository here rather than waiting for the effect above, which
   * runs after the first paint. `freshnessStore` is reset by its own effect.
   */
  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      applyFilter.cancel();
      query = "";
      debouncedQuery = "";
      activeTab = "all";
      creating = false;
      createName = "";
      suggesting = false;
      collapsed = {};
      selectedIndex = -1;
      locateName = null;
      closeMenu();
      closeCreateMenu();
      scrollTop = 0;
      if (containerEl) containerEl.scrollTop = 0;
      pinnedSignature = null;
      loadPinned();
    },
  );

  onMount(() => {
    // One-shot eviction sweep: bounds the per-repo pin keys on disk even if
    // the user never pins anything this session (a lazy first-save hook
    // would leave stale repos' keys accumulating forever).
    prunePinnedIndex(browserStorage());
    return () => {
      applyFilter.cancel();
    };
  });
</script>

{#snippet highlightedLabel(text: string, q: string)}
  {#if !q}
    <span class="truncate">{text}</span>
  {:else}
    <span class="truncate inline-flex items-center gap-0">
      {#each highlightMatches(text, q) as chunk, i (`${i}:${chunk.matched}:${chunk.text}`)}
        {#if chunk.matched}
          <mark class="bg-accent/30 text-accent font-semibold rounded-(--gp-r-xs) px-0.5 leading-none">{chunk.text}</mark>
        {:else}
          <span>{chunk.text}</span>
        {/if}
      {/each}
    </span>
  {/if}
{/snippet}

{#snippet branchGlyph(branch: BranchInfo)}
  <GitBranch size={13} class={branch.is_current ? "text-accent shrink-0" : "text-textMuted shrink-0"} />
{/snippet}

{#snippet branchIdentity(branch: BranchInfo, leaf: string, showStale: boolean, withGlyph: boolean)}
  {#if withGlyph}{@render branchGlyph(branch)}{/if}
  {@render highlightedLabel(leaf, debouncedQuery)}
  {#if branch.is_default}
    <span class="gp-chip font-mono shrink-0" data-size="inline" data-tone="neutral">default</span>
  {/if}
  {#if branch.is_gone}
    <span class="gp-chip font-mono shrink-0" data-size="inline" data-tone="danger">gone</span>
  {/if}
  <!-- The multi-line rows print the actual commit age and tint it when
       stale, so a separate "stale" chip would say the same thing twice and
       less precisely — and it would say it in the one place that costs the
       branch name its width. The one-line row has no age to tint, so it
       keeps the chip. -->
  {#if showStale && isStaleBranch(branch.last_commit_timestamp)}
    <span class="gp-chip font-mono shrink-0" data-size="inline" data-tone="neutral">stale</span>
  {/if}
{/snippet}

<!-- Every measured number for one branch, in one owner, so the one-, two- and
     three-line rows cannot drift into showing different facts. Each item stays
     shrink-0: these are the values the reader came for, and a half-rendered
     "+33" is worse than a name that had to give up a character. -->
{#snippet branchNumbers(branch: BranchInfo, statsMissing: boolean)}
  {#if statsPending && statsMissing}
    <span class="inline-block w-6 h-1 rounded-full bg-border/70 animate-pulse shrink-0" aria-hidden="true"></span>
  {:else if statsFailed && statsMissing}
    <!-- Stats fetch failed outright: a dimmed static marker instead of zeros pretending "no churn". -->
    <span class="inline-block w-6 h-1 rounded-full bg-danger/20 opacity-60 shrink-0" title="Churn unavailable (stats failed)" aria-hidden="true"></span>
  {/if}
  {#if branch.additions > 0 || branch.deletions > 0}
    <ChurnBar additions={branch.additions} deletions={branch.deletions} />
  {/if}
  {#if branch.is_current && (workAdd > 0 || workDel > 0)}
    <span class="text-micro text-textMuted font-mono shrink-0" title="Uncommitted working tree">wt</span>
    <ChurnBar additions={workAdd} deletions={workDel} />
  {/if}
  <!-- Only ever a measured positive count. A zero here would be
       indistinguishable from "stats never arrived", which the markers above
       are the honest answer to. -->
  {#if branch.files_changed > 0}
    <span
      class="shrink-0 inline-flex items-center gap-0.5 text-micro font-mono text-textMuted"
      title="{plural(branch.files_changed, 'file')} changed vs {branch.compared_to || 'base'}"
      >
      <FileDiff size={9} aria-hidden="true" />{branch.files_changed}
    </span>
  {/if}
  {#if branch.ahead_count > 0}
    <span class="gp-chip font-mono font-semibold shrink-0" data-kind="count" data-size="inline" data-tone="ok" title="{branch.ahead_count} ahead of upstream">↑{branch.ahead_count}</span>
  {/if}
  {#if branch.behind_count > 0}
    <span class="gp-chip font-mono font-semibold shrink-0" data-kind="count" data-size="inline" data-tone="warn" title="{branch.behind_count} behind upstream">↓{branch.behind_count}</span>
  {/if}
  {#if branch.commits_ahead_of_base > 0 && !branch.is_current}
    <span
      class="text-micro font-mono text-textMuted shrink-0"
      title="{branch.commits_ahead_of_base} commits ahead of {branch.compared_to || 'base'}{branch.commits_behind_base > 0
        ? `, ${branch.commits_behind_base} behind`
        : ''}"
      >+{branch.commits_ahead_of_base}</span
    >
  {/if}
{/snippet}

<!--
  Who touched the branch and when — the two facts the sidebar already held on
  every row and showed on none of them, because the one-line layout had no
  room left. The age comes first and the author after it, and the author is
  the only shrinkable item: whatever line this snippet lands on, a narrow
  sidebar costs the author's surname before it costs the age. On the
  three-line row it has line three to itself, so it is rarely asked to; on the
  two-line row it trails the numbers and gives way to them.

  The age carries staleness itself: `isStaleBranch`'s verdict as a tint on the
  exact figure it was computed from, instead of a chip beside it.
-->
{#snippet branchAge(branch: BranchInfo)}
  {@const stale = isStaleBranch(branch.last_commit_timestamp)}
  {@const age = formatTimestamp(branch.last_commit_timestamp, $interfaceStore.timestampStyle)}
  {@const author = branch.last_author?.trim() ?? ""}
  <!-- The separator lives INSIDE the author span, at its start. The author
       is the only shrinkable item, and it follows the age, so the separator
       must belong to it: owned by the age it would survive the author's
       removal and read as "3d ago ·", a dot joining the time to nothing.
       Owned by the author it is clipped with it, and the ellipsis marks
       whatever was cut: the line degrades "3d ago · Alex" → "3d ago · Al…"
       → "3d ago" as the width goes. Having no age, the author starts bare. -->
  {#if age}
    <span
      class="shrink-0 text-micro font-mono {stale ? 'text-warn' : 'text-textMuted'}"
      title="Last commit {timestampTitle(branch.last_commit_timestamp, $interfaceStore.timestampStyle)}{stale
        ? ' — stale'
        : ''}">{age}</span
    >
  {/if}
  {#if author}
    <span class="truncate text-micro text-textMuted" title="Last commit by {author}"
      >{age ? "· " : ""}{author}</span
    >
  {/if}
{/snippet}

<!-- Per-row buttons. Hover/focus revealed in the multi-line rows, where they sit
     in a right-edge rail over reserved space, so they never take width from
     the name and never shift the layout when they appear. -->
{#snippet branchActions(branch: BranchInfo, reveal: boolean)}
  <button
    type="button"
    class="rounded-full text-textMuted hover:text-accent hover:bg-background focus-visible:outline-2 focus-visible:outline-accent shrink-0 {REVEAL_MOTION} {reveal
      ? 'p-0.5 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'
      : 'p-1'}"
    onclick={() => void copyText(branch.name)}
    title="Copy branch name"
    aria-label="Copy branch name {branch.name}"
  ><Copy size={12} /></button>
  <button
    type="button"
    class="p-0.5 rounded-full opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 hover:bg-background text-textMuted {REVEAL_MOTION} shrink-0"
    onclick={(e) => {
      e.stopPropagation();
      openBranchMenu(e, branch);
    }}
    title="Branch actions"
    aria-label="Branch actions"
    aria-haspopup="menu"
    aria-expanded={menu?.branch?.name === branch.name && !menu?.tag}
  >
    <MoreHorizontal size={12} />
  </button>
{/snippet}

{#snippet branchRow(branch: BranchInfo, depth: number, isRowSelected: boolean)}
  {@const selected = $filterStore.selectedBranch === branch.name}
  {@const isPinned = pinnedNames.has(branch.name)}
  {@const leaf = branchLeafName(branch)}
  {@const pr = pullRequestOf(branch)}
  {@const statsMissing =
    branch.additions === 0 &&
    branch.deletions === 0 &&
    branch.commits_ahead_of_base === 0 &&
    !branch.is_current &&
    !branch.is_default}
  <div
    class="gp-cv-row relative w-full flex items-center gap-1.5 group {ROW_MOTION} select-none border-y border-transparent bg-clip-padding ring-1 ring-inset {multiLine
      ? 'rounded-2xl'
      : 'rounded-full pr-1'} {branch.is_current
      ? 'text-accent font-semibold'
      : 'text-textPrimary'} {rowSurface(branch.is_current, selected, isRowSelected)}"
    style="height: {BRANCH_HEIGHT}px; contain-intrinsic-size: auto {BRANCH_HEIGHT}px; padding-left: {8 +
      depth * 12}px;"
  >
    <!-- Only a pinned branch carries the star. It used to be drawn on every
         row, invisible until hover, and an invisible flex item still takes
         its 15px and the gap after it: every card began with a 21px blank
         band and the name started a fifth of the way across a 264px sidebar.
         Pinning an unpinned branch is "Pin branch" in the row's menu. -->
    {#if isPinned}
      <button
        type="button"
        onclick={(e) => void unpinFromRow(branch.name, e)}
        title="Unpin branch"
        aria-label="Unpin branch"
        class="p-0.5 rounded-full text-warn hover:text-textMuted {REVEAL_MOTION} shrink-0"
      >
        <Star size={11} class="fill-warn" />
      </button>
    {/if}
    <button
      type="button"
      onclick={() => selectRef(branch.name)}
      ondblclick={() => checkoutName(checkoutNameFor(branch))}
      onkeydown={(event) => {
        if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
          event.preventDefault();
          event.stopPropagation();
          checkoutName(checkoutNameFor(branch));
        }
      }}
      oncontextmenu={(e) => openBranchMenu(e, branch)}
      title={branchTooltip(branch, undefined, $interfaceStore.timestampStyle, pr)}
      class={rowLines === 3
        ? "flex-1 min-w-0 flex items-start gap-1.5 text-left pr-1"
        : rowLines === 2
          ? "flex-1 min-w-0 flex items-center gap-1.5 text-left pr-1"
          : "flex-1 min-w-0 flex items-center gap-1.5 text-left truncate"}
    >
      {#if multiLine}
        <!-- The glyph sits level with the name. Beside two lines it centres
             on the pair; beside three, centred would float it level with
             line two, so the three-line button top-aligns it instead. -->
        {@render branchGlyph(branch)}
        <span
          class="flex-1 min-w-0 flex flex-col justify-center {rowLines === 3 ? 'gap-1' : 'gap-0.5'}"
        >
          <!-- Line one is the name's alone. Nothing after it can outgrow a
               chip, so the name truncates at the width of the sidebar rather
               than at whatever a row of buttons and counters left over.
               Only this line reserves the action rail (`pr-11`): the rail sits
               level with the name, so the reservation is constant and the name
               never re-truncates when the actions appear on hover. -->
          <span class="w-full flex items-center gap-1.5 min-w-0 leading-none pr-11">
            {@render branchIdentity(branch, leaf, false, false)}
          </span>
          <!-- Line two, flush left under the name, in descending order of
               what a reader would miss: churn, divergence, files, then the
               freshness badge. On the two-line row the attribution follows
               on this same line; on the three-line row it has line three.
               An `ml-auto` here would right-align the tail,
               which on the common branch — no churn, no divergence — leaves
               it floating alone across an empty row. It runs the full width
               of the row: the action rail is on line one, so nothing here
               needs to make room for it.
               `overflow-hidden` is load-bearing, not tidiness: the numbers
               are all shrink-0, so on a sidebar dragged near its 264px
               minimum they would otherwise paint straight through the row's
               edge. The mask fades only the 10px of right padding, so it
               touches nothing but content that has already overflowed: a
               clipped number looks clipped instead of looking smaller, while
               the author's ellipsis — the normal way this line gives up
               width — ends before the fade and stays crisp. -->
          <span
            class="w-full flex items-center gap-1 min-w-0 min-h-lh text-micro overflow-hidden pr-2.5"
            style="mask-image: linear-gradient(to right, black calc(100% - 10px), transparent); -webkit-mask-image: linear-gradient(to right, black calc(100% - 10px), transparent);"
          >
            <!-- First, so a narrow sidebar never clips it. A span: it is inside
                 the row's button, whose menu holds the way to open it. -->
            {#if pr}<PullRequestChip {pr} repoPath={$currentRepoPath ?? ""} interactive={false} inline />{/if}
            {@render branchNumbers(branch, statsMissing)}
            <FreshnessBadge freshness={$freshnessStore.byRevision[branch.tip_commit_id] ?? null} compact />
            {#if rowLines === 2}
              {@render branchAge(branch)}
            {/if}
          </span>
          {#if rowLines === 3}
            <!-- Line three: the last commit's age, then its author. It has the
                 whole row, so the only thing that can give is the author's
                 ellipsis. `min-h-lh` on a `text-micro` line keeps one line
                 of height when a branch has nothing to show there (no
                 churn on line two, no commit time on line three), so the
                 stack is the same height on every row. -->
            <span class="w-full flex items-center gap-1 min-w-0 min-h-lh text-micro overflow-hidden pr-2.5">
              {@render branchAge(branch)}
            </span>
          {/if}
        </span>
      {:else}
        {@render branchIdentity(branch, leaf, true, true)}
      {/if}
    </button>
    {#if multiLine}
      <!-- Level with line one and clear of line two: 16px buttons (the copy
           button drops to the menu button's p-0.5 here) centred on the name,
           y 5–21, above line two's top at ~21.5 (~24.5 on three lines). At rest the status dots sit
           at the row's right edge; on hover or focus they fade and the actions
           take their place, so neither ever pushes the name. `top` is
           measured inside the row's 1px transparent border (the gap that
           keeps neighbouring outlines apart), so 4px here is y 5. -->
      <div class="absolute right-1 top-[4px] h-4 flex items-center">
        <span
          class="absolute right-1.5 flex items-center gap-1 {REVEAL_MOTION} group-hover:opacity-0 group-focus-within:opacity-0"
        >
          <BranchHealthDot {branch} />
          {#if branch.is_current}
            <span class="w-1.5 h-1.5 rounded-full bg-accent animate-pulse shadow-xs"></span>
          {/if}
        </span>
        <span class="relative flex items-center gap-0.5">
          {@render branchActions(branch, true)}
        </span>
      </div>
    {:else}
      <div class="flex items-center gap-1 shrink-0 opacity-90">
        {#if pr}<PullRequestChip {pr} repoPath={$currentRepoPath ?? ""} iconOnly inline />{/if}
        {@render branchNumbers(branch, statsMissing)}
        <BranchHealthDot {branch} />
        <FreshnessBadge freshness={$freshnessStore.byRevision[branch.tip_commit_id] ?? null} compact />
        {#if branch.is_current}
          <span class="w-1.5 h-1.5 rounded-full bg-accent animate-pulse shadow-xs shrink-0"></span>
        {/if}
        {@render branchActions(branch, false)}
      </div>
    {/if}
  </div>
{/snippet}

{#snippet tagRow(row: TagRow, isRowSelected: boolean)}
  {@const tagCheck = $tagSignatures[row.tag.name]}
  {@const tagVerifying = Boolean($verifyingTags[row.tag.name])}
  {@const tagSig = tagCheck !== undefined || tagVerifying ? signatureLabel(tagCheck, tagVerifying) : null}
  <button
    type="button"
    onclick={() => selectRef(row.tag.name)}
    oncontextmenu={(e) => openTagMenu(e, row.tag)}
    title={tagTooltip(row.tag)}
    class="gp-cv-row w-full px-2 rounded-full flex items-center gap-1.5 text-left {ROW_MOTION} select-none border-y border-transparent bg-clip-padding ring-1 ring-inset {$filterStore.selectedBranch === row.tag.name
      ? 'text-accent'
      : 'text-textPrimary'} {rowSurface(false, $filterStore.selectedBranch === row.tag.name, isRowSelected)}"
    style="height: {HEADER_HEIGHT}px; contain-intrinsic-size: auto {HEADER_HEIGHT}px;"
  >
    <Tag size={12} class="text-textMuted shrink-0" />
    {@render highlightedLabel(row.tag.name, debouncedQuery)}
    {#if tagSig}
      <span
        class="shrink-0 inline-flex items-center gap-0.5 text-micro {tagSig.ok ? 'text-ok' : 'text-textMuted'}"
        data-testid="sidebar-tag-signature"
        title={tagCheck
          ? `${tagSig.text}${tagCheck.signer ? ` (${tagCheck.signer})` : ""}${tagCheck.key ? ` · ${tagCheck.key}` : ""}`
          : tagSig.text}
      >
        {#if tagSig.ok}
          <ShieldCheck size={11} />
        {:else}
          <ShieldAlert size={11} />
        {/if}
        <span class="truncate max-w-20">{tagSig.text}</span>
      </span>
    {/if}
    {#if row.tag.compared_to && row.tag.commits_ahead_of_base > 0}
      <!-- Only shown for a tag that was compared AND holds work the base does
           not: a release tag sitting on main needs no chip, and a tag that
           could not be compared must not imply it was. -->
      <span
        class="ml-auto shrink-0 text-micro font-mono text-textMuted"
        title="{row.tag.commits_ahead_of_base} commits not in {row.tag.compared_to}"
        >+{row.tag.commits_ahead_of_base}</span
      >
    {/if}
  </button>
{/snippet}

{#snippet folderHeader(row: FolderHeaderRow, isRowSelected: boolean)}
  {@const closed = isCollapsed(row.folderId, "local")}
  <button
    type="button"
    onclick={() => toggle(row.folderId, "local")}
    aria-expanded={!closed}
    class="gp-cv-row gp-label w-full flex items-center gap-1.5 hover:text-textPrimary {ROW_MOTION} select-none {isRowSelected ? 'bg-surfaceHover text-textPrimary' : ''}"
    style="height: {HEADER_HEIGHT}px; contain-intrinsic-size: auto {HEADER_HEIGHT}px; padding-left: {8 + row.depth * 12}px"
  >
    {#if closed}
      <ChevronRight size={12} class="shrink-0" />
    {:else}
      <ChevronDown size={12} class="shrink-0" />
    {/if}
    {@render highlightedLabel(row.folder.label, debouncedQuery)}
    <span class="text-faint font-normal text-micro">({countFolder(row.folder)})</span>
  </button>
{/snippet}

{#snippet sectionHeader(row: SectionHeaderRow, isRowSelected: boolean)}
  {@const closed = isCollapsed(row.sectionId, row.section.kind)}
  <button
    type="button"
    onclick={() => toggle(row.sectionId, row.section.kind)}
    aria-expanded={!closed}
    class="gp-label w-full flex items-center gap-1 px-2 py-1 hover:text-textPrimary select-none {isRowSelected ? 'bg-surfaceHover text-textPrimary' : ''}"
    style="height: {HEADER_HEIGHT}px; contain-intrinsic-size: auto {HEADER_HEIGHT}px;"
  >
    {#if closed}
      <ChevronRight size={11} class="shrink-0" />
    {:else}
      <ChevronDown size={11} class="shrink-0" />
    {/if}
    {#if row.section.kind === "pinned"}
      <Star size={11} class="text-warn fill-warn shrink-0" />
    {:else if row.section.kind === "remote"}
      <Cloud size={11} class="shrink-0" />
    {:else if row.section.kind === "tags"}
      <Tag size={11} class="shrink-0" />
    {:else}
      <GitBranch size={11} class="shrink-0" />
    {/if}
    <span class="truncate">{row.section.label}</span>
    <span class="font-normal text-faint">({row.section.branchCount})</span>
  </button>
{/snippet}

<!-- Container with full keyboard navigation support -->
<!--
  Deliberately NOT a strict ARIA tree: correct semantics need treeitem/group
  children with roving tabindex; faking it announces broken structure to
  screen readers. Rows stay real buttons so native semantics carry instead.
-->
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<!-- Justified: the region is one tab stop whose arrow keys move through a
     virtualized list, where most rows are not in the page. Removing the
     tabindex would leave those rows unreachable from the keyboard. -->
<div
  class="flex flex-col h-full focus:outline-hidden"
  role="region"
  aria-label="Branches"
  tabindex="0"
  onkeydown={handleKeydown}
>
  <!-- Header Bar -->
  <div class="flex flex-col gap-1 px-2 min-w-0 {gapBand}">
    <div class="gp-label">
      Branches ({$repoStore.branches.length})
    </div>
    <div class="flex flex-nowrap gap-1 min-w-0">
      <button
        type="button"
        onclick={locateCurrentBranch}
        title="Locate checked-out branch"
        aria-label="Locate checked-out branch"
        class={headerActionClass}
      >
        <Crosshair size={12} aria-hidden="true" class="shrink-0" />
      </button>
      <button
        type="button"
        onclick={() => (offerExpand ? expandAll() : collapseAll())}
        title={offerExpand ? "Expand all folders" : "Collapse all folders"}
        aria-label={offerExpand ? "Expand all folders" : "Collapse all folders"}
        disabled={!folderToggle.enabled}
        class="{headerActionClass} disabled:cursor-not-allowed disabled:opacity-40"
      >
        {#if offerExpand}
          <ChevronDown size={12} aria-hidden="true" class="shrink-0" />
        {:else}
          <ChevronRight size={12} aria-hidden="true" class="shrink-0" />
        {/if}
      </button>
      <button
        bind:this={createMenuTrigger}
        type="button"
        onclick={toggleCreateMenu}
        title="Create branch"
        aria-label="Create branch"
        aria-haspopup="menu"
        aria-expanded={createMenuOpen}
        aria-controls="branch-create-menu"
        data-branch-create-trigger
        class={headerActionClass}
      >
        <Plus size={12} aria-hidden="true" class="shrink-0" />
        <ChevronDown size={10} aria-hidden="true" class="shrink-0" />
      </button>
      <button
        type="button"
        onclick={() => window.dispatchEvent(new CustomEvent("gitpulse:branch-cleanup"))}
        title="Clean stale branches (Deadbranch)"
        aria-label="Clean stale branches"
        class={headerActionClass}
      >
        <Sparkles size={12} aria-hidden="true" class="shrink-0" />
      </button>
    </div>
  </div>

  <div class="px-1 {gapBand}">
    <button type="button" class="gp-btn w-full justify-center gap-1.5" data-size="sm" aria-label="Merge branches" disabled={!$repoStore.currentPath} onclick={() => runMerge()}>
      <GitMerge size={13} /> Merge…
    </button>
  </div>

  {#if $repoStore.tagsFailed}
    <!-- An unreadable tag list must not render as "no tags". -->
    <p class="px-2 {gapBand} flex items-start gap-1.5 text-meta text-unknown">
      <AlertTriangle size={11} class="mt-0.5 shrink-0" />
      <span>The tag list couldn't be read, so this may not be complete.</span>
    </p>
  {:else if $repoStore.tagsTruncated}
    <p class="px-2 {gapBand} flex items-start gap-1.5 text-meta text-warn">
      <AlertTriangle size={11} class="mt-0.5 shrink-0" />
      <span>Showing the newest {$repoStore.tags.length} tags. Older tags exist and are not listed.</span>
    </p>
  {/if}

  <!-- Search Box -->
  <div class="px-1 {gapBand}">
    <div class="gp-field flex items-center gap-1 px-2! focus-within:border-(--field-focus-edge)">
      <Search size={11} class="text-textMuted shrink-0" />
      <input
        type="text"
        bind:value={query}
        oninput={(e) => applyFilter(e.currentTarget.value)}
        aria-label="Filter branches"
        placeholder="Filter branches…"
        class="w-full bg-transparent text-xs text-textPrimary placeholder:text-faint focus:outline-hidden"
      />
      {#if query}
        <button
          type="button"
          onclick={() => { query = ""; debouncedQuery = ""; }}
          title="Clear filter"
          aria-label="Clear branch filter"
          class="text-textMuted hover:text-textPrimary p-0.5"
        >
          <X size={10} />
        </button>
      {/if}
    </div>
  </div>

  <!-- Quick Filter Chips -->
  <div class="relative min-w-0">
  <div bind:this={chipScroller} {@attach (el: HTMLDivElement) => ownScroll(el, "x")} class="chip-strip flex items-center gap-1 px-1 {gapChips} overflow-x-auto">
    <button
      type="button"
      onclick={() => (activeTab = "all")}
      aria-pressed={activeTab === "all"}
      data-tone={activeTab === "all" ? "accent" : "neutral"}
      class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary {activeTab === 'all' ? 'font-semibold' : ''}"
    >
      All
    </button>
    <button
      type="button"
      onclick={() => (activeTab = "local")}
      aria-pressed={activeTab === "local"}
      data-tone={activeTab === "local" ? "accent" : "neutral"}
      class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary {activeTab === 'local' ? 'font-semibold' : ''}"
    >
      Local ({localCount})
    </button>
    <button
      type="button"
      onclick={() => (activeTab = "remote")}
      aria-pressed={activeTab === "remote"}
      data-tone={activeTab === "remote" ? "accent" : "neutral"}
      class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary {activeTab === 'remote' ? 'font-semibold' : ''}"
    >
      Remote ({remoteCount})
    </button>
    {#if pinnedCount > 0}
      <button
        type="button"
        onclick={() => (activeTab = "pinned")}
        aria-pressed={activeTab === "pinned"}
        data-tone={activeTab === "pinned" ? "warn" : "neutral"}
        class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary gap-0.5 {activeTab === 'pinned' ? 'font-semibold' : ''}"
      >
        <Star size={9} class="fill-warn text-warn" />
        {pinnedCount}
      </button>
    {/if}
    <button
      type="button"
      onclick={() => (activeTab = "active")}
      aria-pressed={activeTab === "active"}
      data-tone={activeTab === "active" ? "accent" : "neutral"}
      class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary {activeTab === 'active' ? 'font-semibold' : ''}"
    >
      Active ({activeCount})
    </button>
    <button
      type="button"
      onclick={() => (activeTab = "stale")}
      aria-pressed={activeTab === "stale"}
      data-tone={activeTab === "stale" ? "accent" : "neutral"}
      class="gp-chip shrink-0 cursor-pointer hover:text-textPrimary {activeTab === 'stale' ? 'font-semibold' : ''}"
    >
      Stale ({staleCount})
    </button>
  </div>
  <ScrollCue target={chipScroller} axis="x" />
  </div>

  <!-- Create branch form -->
  {#if creating}
    <form
      class="px-1 mb-2 flex flex-col gap-1.5"
      onsubmit={(e) => {
        e.preventDefault();
        void submitCreate();
      }}
    >
      <div class="flex items-center gap-1">
        <input
          bind:value={createName}
          placeholder="feat/name"
          aria-label="New branch name"
          class="gp-field flex-1 min-w-0 text-meta! font-mono"
        />
        <button
          type="button"
          onclick={() => void suggestName()}
          title="Suggest name"
          aria-label="Suggest branch name"
          class="p-1 rounded-full hover:bg-surfaceHover text-textMuted transition-colors"
          disabled={suggesting}
        >
          <Sparkles size={12} class={suggesting ? "animate-pulse text-accent" : ""} />
        </button>
        <button type="submit" class="gp-btn" data-variant="primary" data-size="sm">Create</button>
      </div>
      <div class="flex items-center">
        <Checkbox
          label="Orphan"
          ariaLabel="Create orphan branch"
          checked={createOrphan}
          onchange={(next) => (createOrphan = next)}
        />
      </div>
    </form>
  {/if}

  <!-- Virtual Scroller Container -->
  <div class="relative flex-1 min-h-0">
  <div
    bind:this={containerEl}
    bind:clientHeight={viewportHeight}
    onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
    class="h-full overflow-y-auto min-h-0 relative select-none will-change-scroll {scrollerAir}"
  >
    {#if allRows.length === 0}
      {#if $statusViewState === "loading"}
        <EmptyState
          compact
          icon={Loader2}
          title="Loading branches…"
          hint="Reading local and remote branches."
        />
      {:else if $statusViewState === "error"}
        <EmptyState
          compact
          icon={AlertTriangle}
          title="Branches unavailable"
          hint={$repoStore.error ?? "The branch list couldn't be read."}
          action={{
            label: "Try again",
            icon: RefreshCw,
            busy: $isLoadingStore,
            disabled: $isLoadingStore,
            onClick: () => void repoStore.refresh(),
          }}
        />
      {:else if $statusViewState === "stale"}
        <EmptyState
          compact
          icon={AlertTriangle}
          title="Status stale"
          hint="Repository status stopped answering, so this list may be out of date."
          action={{
            label: "Refresh",
            icon: RefreshCw,
            busy: $isLoadingStore,
            disabled: $isLoadingStore,
            onClick: () => void repoStore.refresh(),
          }}
        />
      {:else}
        <EmptyState compact icon={GitBranch} title={query ? `No branches match "${query}"` : "No branches found"} />
      {/if}
    {:else}
      <!-- Total Virtual Spacer -->
      <div style="height: {totalHeight}px; position: relative; width: 100%;">
        <!-- Rendered Slice Container -->
        <div
          style="transform: translate3d(0, {offsetY}px, 0); position: absolute; top: 0; left: 0; right: 0; will-change: transform;"
        >
          {#each visibleRows as row, i (row.key)}
            {@const globalIdx = win.start + i}
            {@const isRowSelected = selectedIndex === globalIdx}
            {#if row.kind === "section-header"}
              {@render sectionHeader(row, isRowSelected)}
            {:else if row.kind === "folder-header"}
              {@render folderHeader(row, isRowSelected)}
            {:else if row.kind === "branch"}
              {@render branchRow(row.branch, row.depth, isRowSelected)}
            {:else}
              {@render tagRow(row, isRowSelected)}
            {/if}
          {/each}
        </div>
      </div>
    {/if}
  </div>
  <ScrollThumb target={containerEl} />
  <ScrollCue target={containerEl} axis="y" />
  </div>
</div>

{#if mergeRequest}
  <LazyMount
    load={loadMergeBranchDialog}
    name="The merge dialog"
    props={{ request: mergeRequest, onClose: () => { mergeRequest = null; } }}
  />
{/if}

{#if createTagRequest}
  <div
    use:portal={"body"}
    class="gp-scrim flex items-center justify-center bg-black/50 p-4"
    style="z-index: {LAYERS.MODAL};"
    role="dialog"
    aria-modal="true"
    aria-label={createTagRequest.at ? `Create tag at ${createTagRequest.at.name}` : "Create tag at HEAD"}
    data-testid="create-tag-dialog"
  >
    <form
      onsubmit={submitCreateTag}
      class="gp-card w-full max-w-sm space-y-3 p-4 shadow-xl"
    >
      <div class="flex items-center justify-between gap-2">
        <h2 class="text-sm font-semibold text-textPrimary">
          {createTagRequest.at ? `Create tag at ${createTagRequest.at.name}` : "Create tag at HEAD"}
        </h2>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close"
          onclick={() => { createTagRequest = null; }}
        >
          <X size={14} />
        </button>
      </div>
      <p class="text-meta text-textMuted">
        {createTagRequest.at
          ? `Tag pointing at ${createTagRequest.at.commitId.slice(0, 7)}:`
          : "Tag for the current HEAD:"}
      </p>
      <input
        class="gp-field w-full font-mono"
        placeholder="v1.0.0"
        aria-label="Tag name"
        bind:value={createTagName}
        required
      />
      <input
        class="gp-field w-full"
        maxlength="4096"
        placeholder={createTagSign ? "Tag message (required for signed tags)" : "Tag message (optional, creates annotated tag)"}
        aria-label="Tag message"
        bind:value={createTagMessage}
      />
      <div class="rounded-lg bg-surfaceHover p-2 space-y-2">
        <Checkbox
          checked={createTagSign}
          onchange={(next) => (createTagSign = next)}
          label="Sign tag"
          description="Sign this tag with Git's configured GPG or SSH key."
        />
        {#if createTagSign}
          <input
            class="gp-field w-full font-mono"
            placeholder="Signing key ID or path (optional)"
            aria-label="Signing key"
            bind:value={createTagSigningKey}
          />
        {/if}
      </div>
      <div class="flex justify-end gap-2 pt-1">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => { createTagRequest = null; }}
        >
          Cancel
        </button>
        <button
          type="submit"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          disabled={!createTagName.trim() || creatingTag}
        >
          Create tag
        </button>
      </div>
    </form>
  </div>
{/if}

{#if createMenuOpen}
  <div
    bind:this={createMenuEl}
    id="branch-create-menu"
    data-branch-create-menu
    use:portal={"body"}
    use:popover={createMenuPopover} out:popoverExit
    class="fixed gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-label="Create"
    tabindex="-1"
  >
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      title="Create branch"
      aria-label="Create branch"
      onclick={chooseCreateBranch}
    >
      <GitBranch size={12} aria-hidden="true" />
      Branch
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      title="Create tag at HEAD"
      aria-label="Create tag"
      onclick={chooseCreateTag}
    >
      <Tag size={12} aria-hidden="true" />
      Tag
    </button>
  </div>
{/if}

{#if menu}
  <!-- svelte-ignore a11y_no_static_element_interactions a11y_click_events_have_key_events -->
  <!-- Justified: `menu` is an interactive role the rule does not model. The
       menu is keyboard-operable — it is opened from the tree's keydown
       handler and closes on Escape; each item is a real <button>. -->
  <div
    bind:this={menuEl}
    use:portal={"body"}
    use:popover={dismissal} out:popoverExit
    class="fixed min-w-44 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-label="Branch actions"
    aria-orientation="vertical"
    tabindex="-1"
    onclick={(e) => e.stopPropagation()}
    onkeydown={handleMenuKeydown}
  >
    {#if menu.branch}
      {@const b = liveBranch(menu.branch)}
      {@const menuPr = pullRequestOf(b)}
      <button role="menuitem" class="gp-menu-item" onclick={() => { const name = b.name; closeMenu({ restoreFocus: true }); togglePin(name); }}>
        <Star size={12} class={pinnedNames.has(b.name) ? "fill-warn text-warn" : ""} />
        {pinnedNames.has(b.name) ? "Unpin branch" : "Pin branch"}
      </button>
      {#if !b.is_current}
        <button role="menuitem" class="gp-menu-item" onclick={() => { const name = checkoutNameFor(b); closeMenu(); checkoutName(name); }}>
          <GitBranch size={12} /> Checkout
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => void runMerge(b, "default")}>
          <GitMerge size={12} /> Merge into current…
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => void runMerge(b, "ff-only")}>
          <GitMerge size={12} /> Fast-forward merge…
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => void runMerge(b, "squash")}>
          <GitMerge size={12} /> Squash merge…
        </button>
      {/if}
      <button role="menuitem" class="gp-menu-item" onclick={() => void runCompare(b)}>
        <GitCompare size={12} /> Compare with current
      </button>
      {#if menuPr}
        <button role="menuitem" class="gp-menu-item" onclick={() => { const { number, url } = menuPr; const repoPath = $currentRepoPath; closeMenu(); void openPullRequest(number, { repoPath, url }); }}>
          <GitPullRequest size={12} /> Open pull request #{menuPr.number}
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => void copyText(menuPr.url)}>
          <Link size={12} /> Copy pull request link
        </button>
      {/if}
      {#if !b.is_remote}
        <button role="menuitem" class="gp-menu-item" onclick={() => void runRename(b)}>
          <Pencil size={12} /> Rename…
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => { const name = b.name; closeMenu(); void pushNamedBranch(name); }}>
          <Upload size={12} /> Push
        </button>
        {#if planForcePush(b).ok}
          <button role="menuitem" class="gp-menu-item text-danger" onclick={() => void runForcePush(b)}>
            <AlertTriangle size={12} /> Force push…
          </button>
        {/if}
        <button role="menuitem" class="gp-menu-item" onclick={() => { const name = b.name; closeMenu(); void repoStore.pull(undefined, name); }}>
          <Download size={12} /> Pull
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => runSetUpstream(b)}>
          <Link2 size={12} /> Set upstream…
        </button>
        {#if b.upstream}
          <button role="menuitem" class="gp-menu-item" onclick={() => runUnsetUpstream(b)}>
            <Unlink size={12} /> Unset upstream
          </button>
        {/if}
        {#if !b.is_current}
          <button role="menuitem" class="gp-menu-item" onclick={() => void runForceMove(b)}>
            <Crosshair size={12} /> Move branch to commit…
          </button>
          <button role="menuitem" class="gp-menu-item text-danger" onclick={() => void runDelete(b)}>
            <Trash2 size={12} /> Delete…
          </button>
        {/if}
      {:else if canDeleteRemoteBranch(b)}
        <button role="menuitem" class="gp-menu-item text-danger" onclick={() => runDeleteRemote(b)}>
          <Trash2 size={12} /> Delete from {b.remote_name}…
        </button>
      {/if}
      <button role="menuitem" class="gp-menu-item" onclick={() => void copyText(b.name)}>
        <Copy size={12} /> Copy name
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          const name = b.name;
          const repoPath = $currentRepoPath;
          closeMenu();
          void exportArchiveAction(name, suggestedArchiveName(repoPath, name));
        }}
      >
        <Archive size={12} /> Export archive…
      </button>
      {#if !b.is_remote && b.tip_commit_id}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => void runCreateTag({ name: b.name, commitId: b.tip_commit_id })}
        >
          <Tag size={12} /> Create tag here…
        </button>
      {/if}
    {:else if menu.tag}
      {@const t = menu.tag}
      <button role="menuitem" class="gp-menu-item" onclick={() => { const name = t.name; closeMenu(); void repoStore.checkoutDetached(name); }}>
        <GitBranch size={12} /> Checkout (detached)
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { const name = t.name; closeMenu(); selectRef(name); }}>
        <Tag size={12} /> Filter history
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => runPushTag(t)}>
        <Upload size={12} /> Push tag…
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => void runVerifyTagSignature(t)}>
        <ShieldCheck size={12} /> Verify signature
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => void copyText(t.name)}>
        <Copy size={12} /> Copy name
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          const name = t.name;
          const repoPath = $currentRepoPath;
          closeMenu();
          void exportArchiveAction(name, suggestedArchiveName(repoPath, name));
        }}
      >
        <Archive size={12} /> Export archive…
      </button>
      <button
        role="menuitem"
        class="gp-menu-item text-danger"
        onclick={() => void runDeleteTag(t)}
      >
        <Trash2 size={12} /> Delete…
      </button>
      <button role="menuitem" class="gp-menu-item text-danger" onclick={() => runDeleteRemoteTag(t)}>
        <Trash2 size={12} /> Delete from remote…
      </button>
    {/if}
  </div>
{/if}

<style>
  /* Overlay scrollbars (and this hidden track) do not advertise overflow;
     ScrollCue's end chevron is the cue. */
  .chip-strip {
    scrollbar-width: none;
  }
  .chip-strip::-webkit-scrollbar {
    display: none;
  }
</style>
