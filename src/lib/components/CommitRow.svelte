<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { VisualCommitRow } from "../canvas/GraphRenderer";
  import { getBranchColor } from "../canvas/Palette";
  import {
    formatTimestamp,
    timestampTitle,
    type TimestampStyle,
  } from "../ui/timestampStyle";
  import AuthorAvatar from "../authors/AuthorAvatar.svelte";
  import { isKeyboardFocus } from "../dom/focusVisibility";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Cloud from "@lucide/svelte/icons/cloud";
  import Tag from "@lucide/svelte/icons/tag";
  import Compass from "@lucide/svelte/icons/compass";
  import Copy from "@lucide/svelte/icons/copy";
  import Check from "@lucide/svelte/icons/check";
  import Plus from "@lucide/svelte/icons/plus";
  import Filter from "@lucide/svelte/icons/filter";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import Hash from "@lucide/svelte/icons/hash";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import SearchCode from "@lucide/svelte/icons/search-code";
  import UnfoldVertical from "@lucide/svelte/icons/unfold-vertical";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { filterStore } from "../stores/filterStore";
  import { createBranchAt, forceMoveBranchTo, replayCommit, resetKeepTo, startBisectFrom } from "../branches/commitActions";
  import { shortRefLabel } from "../graph/refScope";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";

  import { themeStore } from "../stores/themeStore";
  import type { RefItem } from "../graph/graphDecorations";
  import { wrappedChildren } from "../dom/wrappedChildren";
  import type { SuspectMark } from "../codeintel/suspectsQuery";
  import {
    MAX_REPLAY_COMMITS,
    type SelectionModifiers,
  } from "../graph/commitSelection";
  import {
    GRAPH_DRAG_MIME,
    dropTargetKey,
    graphDragState,
    isDraggableBranchRef,
    parseGraphDragPayload,
    serializeGraphDragPayload,
    type GraphBranchKind,
    type GraphDropAction,
    type GraphDropTarget,
  } from "../graph/graphDragState.svelte";

  let {
    row,
    isSelected = false,
    isMultiSelected = false,
    batchReplayCommitIds = [],
    density = "spacious",
    timestampStyle = "relative",
    refs = [],
    onSelect,
    mergeTarget = null,
    onFocusRow,
    onBlurRow,
    suspect = null,
    onExpandRun,
    onGraphDrop,
  }: {
    row: VisualCommitRow;
    isSelected?: boolean;
    /** Whether this row is part of an active multi-commit selection (2+ commits). */
    isMultiSelected?: boolean;
    /** Ordered oldest-first commit IDs for batch replay when this row is in a multi-selection. */
    batchReplayCommitIds?: string[];
    density?: "spacious" | "compact";
    /**
     * Relative ("3d ago") or absolute ("2026-09-06"). A prop rather than a
     * store read: this component renders once per visible row, and it already
     * takes `density` — the other preference that changes its geometry — the
     * same way.
     */
    timestampStyle?: TimestampStyle;
    refs?: RefItem[];
    onSelect?: (modifiers?: SelectionModifiers) => void;
    /**
     * The merge point this commit's closing line lands on, when it closes
     * into another branch. Rendered as screen-reader-only text so the
     * relationship the graph draws is part of the row's accessible content
     * — the accessible path must carry what the pointer tooltip shows.
     */
    mergeTarget?: Pick<VisualCommitRow, "id" | "summary"> | null;
    /**
     * Row focus, with whether it is keyboard-driven (`:focus-visible`).
     * The table shows the graph tooltip card for keyboard focus so the
     * hover affordance is not pointer-only.
     */
    onFocusRow?: (element: HTMLElement, keyboardVisible: boolean) => void;
    onBlurRow?: () => void;
    /**
     * Where Graph's Suspects list ranked this commit, if it did. A chip, not a
     * row colour: the rank belongs to one answer (its title names the symptom
     * and window), and it goes when that answer does.
     */
    suspect?: SuspectMark | null;
    /** Called when the user clicks to expand a collapsed linear run on this row. */
    onExpandRun?: (runId: string) => void;
    /** Called when a dragged or keyboard-picked branch/commit is dropped onto a valid branch chip. */
    onGraphDrop?: (action: GraphDropAction, anchor: { x: number; y: number }) => void;
  } = $props();

  let isCopied = $state(false);
  let isMenuOpen = $state(false);
  let menuAnchor = $state<{ x: number; y: number }>({ x: 0, y: 0 });

  /**
   * Placement and dismissal, from the shared popover owner.
   *
   * `click` rather than `pointerdown`, on the bubble phase, because that is
   * what this menu has always used — and every item closes the menu itself
   * before acting, so an outside-only click is the same dismissal the old
   * `<svelte:window onclick>` provided without also firing on the way through
   * the menu. The estimate is the size the menu used to be *assumed* to have;
   * the owner now measures the real one and re-clamps, so a menu whose items
   * make it taller than 280px can no longer paint off the bottom edge.
   */
  const dismissal = $derived({
    anchor: { kind: "point" as const, x: menuAnchor.x, y: menuAnchor.y },
    estimate: { width: 200, height: 280 },
    dismiss: { pointer: "click" as const, escape: "capture" as const },
    menuKeyboard: true,
    onDismiss: closeMenu,
  });

  const isCompact = $derived(density === "compact");
  const isAbsoluteTime = $derived(timestampStyle === "absolute");

  type ChipTone = "neutral" | "accent" | "ok" | "warn" | "danger" | "info" | "unknown";

  /** The role tone a conventional-commit type wears. The word says what it is; the tone only groups it. */
  const CONVENTIONAL_TONES: ReadonlyMap<string, ChipTone> = new Map<string, ChipTone>([
    ["feat", "ok"],
    ["fix", "danger"],
    ["refactor", "accent"],
    ["docs", "info"],
    ["chore", "neutral"],
    ["perf", "warn"],
    ["test", "warn"],
    ["build", "info"],
    ["ci", "info"],
  ]);

  function getConventionalType(msg: string): { type: string; tone: ChipTone } | null {
    const match = msg.match(/^([a-zA-Z]+)(\([^\)]+\))?(!)?:\s/);
    if (!match) return null;
    const type = match[1].toLowerCase();
    return { type, tone: CONVENTIONAL_TONES.get(type) ?? "neutral" };
  }

  async function handleCopySha(e: MouseEvent) {
    e.stopPropagation();
    if (!(await copyText(row.id))) {
      toastStore.error("Couldn't copy the commit SHA.");
      return;
    }
    isCopied = true;
    toastStore.info(`Copied SHA ${row.id.slice(0, 7)}`, undefined, 2000);
    setTimeout(() => {
      isCopied = false;
    }, 1500);
  }

  function openContextMenu(clientX: number, clientY: number) {
    menuAnchor = { x: clientX, y: clientY };
    isMenuOpen = true;
  }

  function handleContextMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    openContextMenu(e.clientX, e.clientY);
  }

  function closeMenu() {
    isMenuOpen = false;
  }

  // One owner for both (branches/commitActions.ts), shared with the details
  // pane under every Graph list.
  async function createBranchHere() {
    closeMenu();
    await createBranchAt(row.id);
  }

  async function moveBranchHere() {
    closeMenu();
    await forceMoveBranchTo(row.id);
  }

  async function resetHere() {
    closeMenu();
    await resetKeepTo(row.id);
  }

  async function bisectHere() {
    closeMenu();
    await startBisectFrom(row.id);
  }

  async function checkoutHere() {
    closeMenu();
    const outcome = await repoStore.checkoutDetached(row.id);
    reportFailure(outcome, "Couldn't check out the commit");
  }

  const replayCommitIds = $derived(
    batchReplayCommitIds.length > 1 ? batchReplayCommitIds : [row.id],
  );
  const isBatchReplay = $derived(replayCommitIds.length > 1);

  function cherryPickSelection(recordOrigin = false) {
    closeMenu();
    if (replayCommitIds.length > MAX_REPLAY_COMMITS) {
      toastStore.error(
        `Too many commits selected (${replayCommitIds.length}); the limit is ${MAX_REPLAY_COMMITS}.`,
      );
      return;
    }
    if (!isBatchReplay) {
      void replayCommit("cherry-pick", row.id, recordOrigin);
      return;
    }
    void repoStore.cherryPick(replayCommitIds, false, recordOrigin);
  }

  function revertSelection() {
    closeMenu();
    if (replayCommitIds.length > MAX_REPLAY_COMMITS) {
      toastStore.error(
        `Too many commits selected (${replayCommitIds.length}); the limit is ${MAX_REPLAY_COMMITS}.`,
      );
      return;
    }
    if (!isBatchReplay) {
      void replayCommit("revert", row.id);
      return;
    }
    void repoStore.revertCommits(replayCommitIds);
  }

  function handleRowClick(e: MouseEvent) {
    onSelect?.({
      shiftKey: e.shiftKey,
      metaKey: e.metaKey,
      ctrlKey: e.ctrlKey,
    });
  }

  function filterByAuthor() {
    closeMenu();
    if (row.author_name) {
      filterStore.setSearch(`author:${row.author_name}`);
    }
  }

  const isCommitPicked = $derived(
    graphDragState.payload?.kind === "commit" && graphDragState.payload.commitId === row.id,
  );

  function branchDropTarget(ref: RefItem): GraphDropTarget | null {
    if (!isDraggableBranchRef(ref)) return null;
    return {
      name: ref.name,
      branchKind: ref.kind as GraphBranchKind,
      commitId: row.id,
    };
  }

  function isBranchPicked(ref: RefItem): boolean {
    const active = graphDragState.payload;
    return (
      active?.kind === "branch" &&
      active.name === ref.name &&
      active.branchKind === ref.kind &&
      active.commitId === row.id
    );
  }

  function isBranchValidDropTarget(ref: RefItem): boolean {
    const target = branchDropTarget(ref);
    return target !== null && graphDragState.canDropOn(target);
  }

  function isBranchDropHovered(ref: RefItem): boolean {
    return (
      isBranchValidDropTarget(ref) &&
      graphDragState.hoveredTargetKey === dropTargetKey(row.id, ref)
    );
  }

  function branchChipDragClass(ref: RefItem): string {
    if (isBranchDropHovered(ref)) {
      return "cursor-grab ring-2 ring-accent bg-accent/20";
    }
    if (isBranchPicked(ref)) {
      return "cursor-grabbing ring-2 ring-accent opacity-75";
    }
    if (isBranchValidDropTarget(ref)) {
      return "cursor-copy ring-1 ring-accent/55";
    }
    return "cursor-grab focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-accent";
  }

  function branchChipAriaLabel(ref: RefItem): string {
    if (isBranchPicked(ref)) {
      return `Branch ${ref.name}, picked. Navigate to a target branch and press Enter to drop, or Escape to cancel.`;
    }
    if (isBranchValidDropTarget(ref)) {
      return `Branch ${ref.name}, valid drop target. Press Enter to drop here.`;
    }
    return `Branch ${ref.name}. Press G or Space to pick for merge or rebase.`;
  }

  function handleCommitDragStart(e: DragEvent) {
    if (row.supernode) {
      e.preventDefault();
      return;
    }
    const payload = {
      kind: "commit" as const,
      commitId: row.id,
      summary: row.summary || "",
    };
    if (e.dataTransfer) {
      e.dataTransfer.effectAllowed = "copyMove";
      e.dataTransfer.setData(GRAPH_DRAG_MIME, serializeGraphDragPayload(payload));
      e.dataTransfer.setData("text/plain", row.id.slice(0, 7));
    }
    graphDragState.startPointerDrag(payload);
  }

  function handleBranchDragStart(e: DragEvent, ref: RefItem) {
    if (!isDraggableBranchRef(ref)) return;
    e.stopPropagation();
    const payload = {
      kind: "branch" as const,
      name: ref.name,
      branchKind: ref.kind as GraphBranchKind,
      commitId: row.id,
    };
    if (e.dataTransfer) {
      e.dataTransfer.effectAllowed = "copyMove";
      e.dataTransfer.setData(GRAPH_DRAG_MIME, serializeGraphDragPayload(payload));
      e.dataTransfer.setData("text/plain", ref.name);
    }
    graphDragState.startPointerDrag(payload);
  }

  function handleDragEnd() {
    graphDragState.cancel("dragend");
  }

  function handleBranchDragOver(e: DragEvent, ref: RefItem) {
    const target = branchDropTarget(ref);
    if (!target) return;
    const key = dropTargetKey(row.id, ref);
    if (!graphDragState.canDropOn(target)) {
      if (graphDragState.hoveredTargetKey === key) {
        graphDragState.setHoveredTarget(null);
      }
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (e.dataTransfer) {
      e.dataTransfer.dropEffect = graphDragState.payload?.kind === "commit" ? "copy" : "move";
    }
    if (graphDragState.hoveredTargetKey !== key) {
      graphDragState.setHoveredTarget(key);
    }
  }

  function handleBranchDragLeave(e: DragEvent, ref: RefItem) {
    const key = dropTargetKey(row.id, ref);
    if (graphDragState.hoveredTargetKey !== key) return;
    const next = e.relatedTarget;
    if (next instanceof Node && e.currentTarget instanceof Node && e.currentTarget.contains(next)) {
      return;
    }
    graphDragState.setHoveredTarget(null);
  }

  function handleBranchDrop(e: DragEvent, ref: RefItem) {
    const target = branchDropTarget(ref);
    if (!target) return;
    e.preventDefault();
    e.stopPropagation();
    const fallback = parseGraphDragPayload(e.dataTransfer?.getData(GRAPH_DRAG_MIME));
    const action = graphDragState.resolveDrop(target, fallback);
    if (!action) {
      graphDragState.cancel("dragend");
      return;
    }
    const anchor =
      e.clientX > 0 || e.clientY > 0
        ? { x: e.clientX, y: e.clientY }
        : e.currentTarget instanceof HTMLElement
          ? (() => {
              const rect = e.currentTarget.getBoundingClientRect();
              return { x: rect.left + rect.width / 2, y: rect.bottom };
            })()
          : { x: 0, y: 0 };
    graphDragState.cancel("complete");
    onGraphDrop?.(action, anchor);
  }

  function handleBranchKeydown(e: KeyboardEvent, ref: RefItem) {
    if (!isDraggableBranchRef(ref)) return;
    if (e.key === "Escape") {
      if (graphDragState.isActive) {
        e.preventDefault();
        e.stopPropagation();
        graphDragState.cancel("escape");
      }
      return;
    }
    if (graphDragState.isKeyboardPicking) {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        e.stopPropagation();
        const target = branchDropTarget(ref);
        const action = target ? graphDragState.resolveDrop(target) : null;
        if (!action) {
          graphDragState.announce(`Cannot drop onto ${ref.name}. Choose a different branch or press Escape to cancel.`);
          return;
        }
        const rect =
          e.currentTarget instanceof HTMLElement
            ? e.currentTarget.getBoundingClientRect()
            : { left: 0, width: 0, bottom: 0 };
        graphDragState.cancel("complete");
        graphDragState.announce(`Dropped onto branch ${ref.name}.`);
        onGraphDrop?.(action, { x: rect.left + rect.width / 2, y: rect.bottom });
      }
      return;
    }
    if ((e.key === "g" || e.key === "G" || e.key === " ") && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      e.stopPropagation();
      graphDragState.startKeyboardPick({
        kind: "branch",
        name: ref.name,
        branchKind: ref.kind as GraphBranchKind,
        commitId: row.id,
      });
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
      e.preventDefault();
      const target = e.currentTarget;
      if (target instanceof HTMLElement) {
        const bounds = target.getBoundingClientRect();
        openContextMenu(bounds.left + Math.min(bounds.width, 32), bounds.bottom);
      }
      return;
    }
    if (e.key === "Escape") {
      if (graphDragState.isActive) {
        e.preventDefault();
        graphDragState.cancel("escape");
        return;
      }
      closeMenu();
      onBlurRow?.();
      return;
    }
    if (e.target !== e.currentTarget) return;
    if ((e.key === "g" || e.key === "G") && !e.metaKey && !e.ctrlKey && !e.altKey && !row.supernode) {
      e.preventDefault();
      graphDragState.startKeyboardPick({
        kind: "commit",
        commitId: row.id,
        summary: row.summary || "",
      });
      return;
    }
    if (e.key !== "Enter" && e.key !== " ") return;
    e.preventDefault();
    onSelect?.({
      shiftKey: e.shiftKey,
      metaKey: e.metaKey,
      ctrlKey: e.ctrlKey,
    });
  }

  function handleFocus(e: FocusEvent) {
    const el = e.currentTarget;
    if (!(el instanceof HTMLElement)) return;
    onFocusRow?.(el, isKeyboardFocus(el));
  }

  let conventional = $derived(getConventionalType(row.summary || ""));

  /**
   * How a ref chip gives way when the chips alone overflow the row. A short
   * label (`main`, `v2`) never shrinks: squeezed, it became a bare icon.
   * A long one ellipsizes, but no narrower than its icon plus a few glyphs:
   * the floor sits below any label past the cut-off, so it never pads one.
   * `max-w-none` lifts the chip's own `max-width: 100%`: clamped to a strip
   * narrower than itself, a short chip shrank to its icon with nothing to say
   * it no longer fit (see wrappedChildren).
   */
  const SHORT_REF_LABEL = 12;
  function refChipFit(label: string): string {
    return label.length <= SHORT_REF_LABEL ? "shrink-0 max-w-none" : "min-w-[4.5rem] max-w-[11rem]";
  }
  /** Ref chips the strip moved off its one visible line (see wrappedChildren). */
  let wrappedRefs = $state(0);
  const hiddenRefs = $derived(wrappedRefs > 0 ? refs.slice(Math.max(0, refs.length - wrappedRefs)) : []);
</script>

<div
  role="button"
  tabindex="0"
  draggable={!row.supernode}
  ondragstart={handleCommitDragStart}
  ondragend={handleDragEnd}
  onclick={handleRowClick}
  onkeydown={handleKeydown}
  onfocus={handleFocus}
  onblur={() => onBlurRow?.()}
  oncontextmenu={handleContextMenu}
  aria-pressed={isSelected || isMultiSelected}
  data-commit-id={row.id}
  data-drag-picked={isCommitPicked ? "true" : undefined}
  data-multi-selected={isMultiSelected ? "true" : undefined}
  aria-haspopup="menu"
  aria-expanded={isMenuOpen}
  class="{isCompact ? 'h-[26px] px-2.5 gap-2 text-meta' : 'h-9 px-3 gap-3 text-xs'} flex items-center cursor-pointer select-none transition-colors rounded-lg group {isCommitPicked ? 'ring-2 ring-inset ring-accent bg-accent/15 text-textPrimary' : isSelected ? 'bg-accent/15 text-textPrimary font-medium ring-1 ring-inset ring-accent/35' : isMultiSelected ? 'bg-accent/10 text-textPrimary ring-1 ring-inset ring-accent/25' : 'hover:bg-surfaceHover text-textPrimary'}"
>
  <!-- Short SHA with interactive Copy Button, or Supernode expand pill -->
  {#if row.supernode}
    <span
      class="shrink-0 flex items-center {isCompact ? 'w-16' : 'w-20'}"
      data-supernode-pill
      title="Expand {row.supernode.commit_count} collapsed commits"
    >
      <span
        class="gp-chip font-mono font-semibold"
        data-tone="accent"
        data-kind="count"
      >
        +{row.supernode.commit_count}
      </span>
    </span>
  {:else}
    <button
      type="button"
      onclick={handleCopySha}
      class="font-mono text-accent hover:underline focus-visible:underline shrink-0 tracking-tight flex items-center gap-1 group/sha {isCompact ? 'text-micro w-16' : 'text-meta w-20'}"
      title="Click to copy full SHA ({row.id})"
      aria-label="Copy full SHA {row.id}"
    >
      <span>{row.id.substring(0, 7)}</span>
      {#if isCopied}
        <Check size={11} class="text-ok shrink-0" />
      {:else}
        <Copy size={10} class="opacity-0 group-hover/sha:opacity-100 group-focus-within/sha:opacity-100 text-textMuted transition-opacity shrink-0" />
      {/if}
    </button>
  {/if}

  <!-- Commit Summary, Badges & Ref Pills.
       The chips hold their width and the summary takes what is left: the
       summary's basis is 0, so a long message ellipsizes instead of
       squeezing every chip to a sliver ("fea", "mai"). Chips shrink only when
       they overflow the row's other three quarters (the summary keeps a
       quarter): a long ref name ellipsizes (see refChipFit), and a chip that
       still does not fit leaves the row whole (see data-row-refs). -->
  <div class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
    {#if row.supernode}
      <span
        class="gp-chip shrink-0 font-medium"
        data-tone="accent"
        title="Click to expand {row.supernode.commit_count} commits ({row.supernode.head_commit_id.slice(0, 7)}..{row.supernode.tail_commit_id.slice(0, 7)})"
      >
        {row.supernode.kind === "merged_side_branch" ? "collapsed branch" : "collapsed run"}
      </span>
    {/if}

    {#if conventional}
      <span class="gp-chip shrink-0 font-semibold" data-tone={conventional.tone}>
        {conventional.type}
      </span>
    {/if}

    {#if suspect}
      <span class="gp-chip shrink-0" data-tone="danger" title={suspect.title}>suspect #{suspect.rank}</span>
    {/if}

    {#if row.is_merge}
      <span class="gp-chip shrink-0 font-medium" data-tone="accent">
        <GitMerge size={10} class="shrink-0" />
        merge
      </span>
    {/if}

    {#if refs.length > 0}
      <!-- The refs give way as a group, and a chip is whole or gone, never
           cut: the strip wraps onto lines it clips, so a chip that does not
           fit leaves the row entirely, and the "+N" chip after the strip
           counts the ones that left and names them in its title. -->
      <span
        class="flex h-5 min-w-0 flex-wrap items-center gap-x-2 overflow-hidden"
        data-row-refs
        use:wrappedChildren={{ key: refs, onCount: (n) => (wrappedRefs = n) }}
      >
        {#each refs as r}
          {#if r.kind === "head"}
            <span class="gp-chip {refChipFit("HEAD")} font-mono font-semibold" data-tone="accent">
              <Compass size={10} class="shrink-0" />
              HEAD
            </span>
          {:else if r.kind === "current-branch"}
            <!-- The branch colour is the graph's own lane colour (canvas palette),
                 so it is handed through as a style, not mapped to a role tone. -->
            <span
              role="button"
              tabindex="0"
              draggable={true}
              ondragstart={(e) => handleBranchDragStart(e, r)}
              ondragend={handleDragEnd}
              ondragover={(e) => handleBranchDragOver(e, r)}
              ondragleave={(e) => handleBranchDragLeave(e, r)}
              ondrop={(e) => handleBranchDrop(e, r)}
              onkeydown={(e) => handleBranchKeydown(e, r)}
              aria-label={branchChipAriaLabel(r)}
              aria-pressed={isBranchPicked(r) || undefined}
              data-branch-chip={r.name}
              data-branch-kind={r.kind}
              data-drag-picked={isBranchPicked(r) ? "true" : undefined}
              data-drop-target={isBranchDropHovered(r) ? "hover" : isBranchValidDropTarget(r) ? "valid" : undefined}
              class="gp-chip {refChipFit(r.name)} font-mono font-semibold {branchChipDragClass(r)}"
              style="border-color: {getBranchColor(row.color_index, $themeStore === 'light' ? 'light' : 'dark')}; color: {getBranchColor(row.color_index, $themeStore === 'light' ? 'light' : 'dark')};"
              title={r.name}
            >
              <GitBranch size={10} class="shrink-0" />
              <span class="min-w-0 truncate">{r.name}</span>
            </span>
          {:else if r.kind === "remote-branch"}
            <span
              role="button"
              tabindex="0"
              draggable={true}
              ondragstart={(e) => handleBranchDragStart(e, r)}
              ondragend={handleDragEnd}
              ondragover={(e) => handleBranchDragOver(e, r)}
              ondragleave={(e) => handleBranchDragLeave(e, r)}
              ondrop={(e) => handleBranchDrop(e, r)}
              onkeydown={(e) => handleBranchKeydown(e, r)}
              aria-label={branchChipAriaLabel(r)}
              aria-pressed={isBranchPicked(r) || undefined}
              data-branch-chip={r.name}
              data-branch-kind={r.kind}
              data-drag-picked={isBranchPicked(r) ? "true" : undefined}
              data-drop-target={isBranchDropHovered(r) ? "hover" : isBranchValidDropTarget(r) ? "valid" : undefined}
              class="gp-chip {refChipFit(r.name)} font-mono {branchChipDragClass(r)}"
              data-tone="info"
              title={r.name}
            >
              <Cloud size={10} class="shrink-0" />
              <span class="min-w-0 truncate">{r.name}</span>
            </span>
          {:else if r.kind === "tag"}
            <span
              class="gp-chip {refChipFit(r.name)} font-mono"
              data-tone="warn"
              title={r.comparedTo
                ? r.aheadOfBase && r.aheadOfBase > 0
                  ? `Tag ${r.name} — ${r.aheadOfBase} commits not in ${r.comparedTo}`
                  : `Tag ${r.name} — every commit is already in ${r.comparedTo}`
                : `Tag ${r.name}`}
            >
              <Tag size={10} class="shrink-0" />
              <span class="min-w-0 truncate">{r.name}</span>
              {#if r.comparedTo && r.aheadOfBase && r.aheadOfBase > 0}
                <span class="shrink-0 opacity-80">+{r.aheadOfBase}</span>
              {/if}
            </span>
          {:else if r.kind === "other"}
            <!--
              A ref outside branches, remotes and tags, drawn only under the "all
              refs" scope. Muted and marked with its full path so it reads as
              "some other ref" rather than as a branch: an agent-harness
              checkpoint wearing a branch chip is exactly the mislabelling that
              made these lanes unreadable.
            -->
            <span
              class="gp-chip {refChipFit(shortRefLabel(r.name))} font-mono"
              data-tone="neutral"
              title="refs/{r.name} — outside branches, remotes and tags"
            >
              <Hash size={10} class="shrink-0" />
              <span class="min-w-0 truncate">{shortRefLabel(r.name)}</span>
            </span>
          {:else}
            <span
              role="button"
              tabindex="0"
              draggable={true}
              ondragstart={(e) => handleBranchDragStart(e, r)}
              ondragend={handleDragEnd}
              ondragover={(e) => handleBranchDragOver(e, r)}
              ondragleave={(e) => handleBranchDragLeave(e, r)}
              ondrop={(e) => handleBranchDrop(e, r)}
              onkeydown={(e) => handleBranchKeydown(e, r)}
              aria-label={branchChipAriaLabel(r)}
              aria-pressed={isBranchPicked(r) || undefined}
              data-branch-chip={r.name}
              data-branch-kind={r.kind}
              data-drag-picked={isBranchPicked(r) ? "true" : undefined}
              data-drop-target={isBranchDropHovered(r) ? "hover" : isBranchValidDropTarget(r) ? "valid" : undefined}
              class="gp-chip {refChipFit(r.name)} font-mono text-textPrimary {branchChipDragClass(r)}"
              data-tone="neutral"
              title={r.name}
            >
              <GitBranch size={10} class="shrink-0 text-textMuted" />
              <span class="min-w-0 truncate">{r.name}</span>
            </span>
          {/if}
        {/each}
      </span>
    {/if}
    {#if hiddenRefs.length > 0}
      <span
        class="gp-chip shrink-0 font-mono"
        data-tone="neutral"
        data-kind="count"
        title={hiddenRefs.map((r) => (r.kind === "other" ? `refs/${r.name}` : r.name)).join("\n")}
        data-row-refs-hidden
      >
        +{hiddenRefs.length}
      </span>
    {/if}

    {#if row.collapsed_run}
      <button
        type="button"
        class="gp-chip shrink-0 font-mono cursor-pointer hover:brightness-110"
        data-tone="info"
        data-collapsed-run={row.collapsed_run.start_id}
        title="Expand {row.collapsed_run.count} collapsed linear commits ({row.collapsed_run.start_id.slice(0, 7)}..{row.collapsed_run.end_id.slice(0, 7)})"
        onclick={(e) => {
          e.stopPropagation();
          if (row.collapsed_run) onExpandRun?.(row.collapsed_run.start_id);
        }}
      >
        <UnfoldVertical size={10} class="shrink-0" />
        <span>+{row.collapsed_run.count} linear</span>
      </button>
    {/if}

    <span class="min-w-[25%] flex-1 basis-0 truncate select-text" title={row.summary || undefined}>{row.summary || "No commit message"}</span>

    {#if mergeTarget}
      <span class="sr-only">
        Merges into {mergeTarget.id.slice(0, 7)} — {mergeTarget.summary || "no commit message"}
      </span>
    {/if}
  </div>

  <!-- Author Name & Relative Date -->
  <span class="{isCompact ? 'text-micro w-24' : 'text-meta w-28'} text-textMuted shrink-0 truncate text-right font-medium select-text">
    {row.author_name}
  </span>
  <!-- Widened for the absolute style: "2026-09-06" does not fit the column a
       relative "3d ago" needs, and a truncated date is a wrong date. The
       title carries whichever form is not on screen. -->
  <span
    class="{isCompact
      ? isAbsoluteTime
        ? 'text-micro w-[4.6rem]'
        : 'text-micro w-14'
      : isAbsoluteTime
        ? 'text-meta w-[5.2rem]'
        : 'text-meta w-16'} text-textMuted shrink-0 text-right"
    title={timestampTitle(row.timestamp, timestampStyle)}
  >
    {formatTimestamp(row.timestamp, timestampStyle)}
  </span>

  <!-- Author Initials Avatar -->
  <AuthorAvatar
    name={row.author_name}
    email={row.author_email}
    class="{isCompact ? 'w-4 h-4' : 'w-5 h-5'} text-micro rounded-full flex items-center justify-center text-white font-semibold shrink-0 ring-1 ring-background"
    title="{row.author_name || 'Unknown'}{row.author_email ? ` <${row.author_email}>` : ''}"
  />
</div>

<!-- Context Menu -->
{#if isMenuOpen}
  <div
    use:portal={"body"}
    use:popover={dismissal} out:popoverExit
    class="fixed min-w-48 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden shadow-float"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-label="Commit actions"
    aria-orientation="vertical"
    tabindex="-1"
  >
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={(e) => { closeMenu(); handleCopySha(e); }}
    >
      <Copy size={12} class="text-textMuted" />
      <span>Copy full SHA</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={async () => {
        closeMenu();
        if (row.summary) {
          if (await copyText(row.summary)) {
            toastStore.info("Copied commit message", undefined, 2000);
          } else {
            toastStore.error("Couldn't copy the commit message.");
          }
        }
      }}
    >
      <Copy size={12} class="text-textMuted" />
      <span>Copy message</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={createBranchHere}
    >
      <Plus size={12} class="text-textMuted" />
      <span>Create branch here…</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void moveBranchHere()}
    >
      <GitBranch size={12} class="text-textMuted" />
      <span>Move branch here…</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void resetHere()}
    >
      <RotateCcw size={12} class="text-textMuted" />
      <span>Reset Branch Here (keep changes)…</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void checkoutHere()}
    >
      <GitBranch size={12} class="text-textMuted" />
      <span>Check out commit</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => {
        closeMenu();
        repoStore.setCommitTarget({ kind: "fixup", commitId: row.id, summary: row.summary });
      }}
    >
      <GitCommit size={12} class="text-textMuted" />
      <span>Create fixup! commit</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => {
        closeMenu();
        repoStore.setCommitTarget({ kind: "squash", commitId: row.id, summary: row.summary });
      }}
    >
      <GitMerge size={12} class="text-textMuted" />
      <span>Create squash! commit</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => cherryPickSelection(false)}
    >
      <GitCommit size={12} class="text-textMuted" />
      <span>{isBatchReplay ? `Cherry-pick ${replayCommitIds.length} commits` : "Cherry-pick onto current branch"}</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => cherryPickSelection(true)}
    >
      <GitCommit size={12} class="text-textMuted" />
      <span>{isBatchReplay ? `Cherry-pick ${replayCommitIds.length} commits with origin (-x)` : "Cherry-pick with origin (-x)"}</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={revertSelection}
    >
      <Undo2 size={12} class="text-textMuted" />
      <span>{isBatchReplay ? `Revert ${replayCommitIds.length} commits` : "Revert this commit"}</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void bisectHere()}
    >
      <SearchCode size={12} class="text-textMuted" />
      <span>Start bisect from here…</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={filterByAuthor}
    >
      <Filter size={12} class="text-textMuted" />
      <span>Filter by this author</span>
    </button>
  </div>
{/if}
