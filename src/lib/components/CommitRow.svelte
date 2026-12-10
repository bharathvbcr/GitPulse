<script lang="ts">
  import { GRAPH_DENSITY_CONFIGS, type VisualCommitRow } from "../canvas/GraphRenderer";
  import type { Density } from "../ui/appearance/density";
  import { getBranchColor } from "../canvas/Palette";
  import {
    formatTimestamp,
    timestampTitle,
    type TimestampStyle,
  } from "../ui/timestampStyle";
  import AuthorAvatar from "../authors/AuthorAvatar.svelte";
  import { isKeyboardFocus } from "../dom/focusVisibility";
  import {
    GitMerge,
    GitBranch,
    Cloud,
    Tag,
    Compass,
    Copy,
    Check,
    Plus,
    Funnel,
    GitCommitHorizontal,
    Undo2,
    Hash,
    RotateCcw,
    FileCode2,
    SkipForward,
    X,
    Pencil,
    Layers,
    Trash2,
  } from "@lucide/svelte";
  import { openPatchDrawer } from "../patches/types";
  import type { QuickRebaseAction } from "../rebase/planner";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { filterStore } from "../stores/filterStore";
  import { formatFilterToken } from "../filter/queryTokens";
  import {
    cherryPickCommit,
    createBranchAt,
    resetToCommit,
    revertCommit,
  } from "../branches/commitActions";
  import { bisectMark, openBisect, type BisectVerdict } from "../bisect/bisectStore";
  import { shortRefLabel } from "../graph/refScope";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { accessibleName } from "../ui/accessibleName";
  import { popover, popoverExit } from "../ui/popover";

  import { themeStore } from "../stores/themeStore";
  import type { RefItem } from "../graph/graphDecorations";
  import { wrappedChildren } from "../dom/wrappedChildren";
  import type { SuspectMark } from "../codeintel/suspectsQuery";
  import type { BisectRowBadge } from "../repos/bisect";

  let {
    row,
    isSelected = false,
    density = "comfortable",
    rowHeight,
    timestampStyle = "relative",
    refs = [],
    onSelect,
    mergeTarget = null,
    onFocusRow,
    onBlurRow,
    suspect = null,
    bisectBadges = [],
    bisectActive = false,
    canRebaseFromHere = false,
    canRewriteCommit = false,
    canFoldIntoParent = false,
    onRebaseAction,
  }: {
    row: VisualCommitRow;
    isSelected?: boolean;
    density?: Density;
    /** Explicit resolved pixel height from CommitTable so DOM and canvas rows stay in lockstep. */
    rowHeight?: number;
    /**
     * Relative ("3d ago") or absolute ("2026-09-06"). A prop rather than a
     * store read: this component renders once per visible row, and it already
     * takes `density` — the other preference that changes its geometry — the
     * same way.
     */
    timestampStyle?: TimestampStyle;
    refs?: RefItem[];
    onSelect?: () => void;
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
    /** Inline bisect window markers (`good`, `bad`, `skip`, `bisect HEAD`, `culprit`). */
    bisectBadges?: BisectRowBadge[];
    /** True when a `git bisect` session is active in this repository. */
    bisectActive?: boolean;
    /** True when this commit is strictly behind HEAD on the current HEAD lineage. */
    canRebaseFromHere?: boolean;
    /** True when this commit is on HEAD lineage and has a parent (can Reword/Edit/Drop). */
    canRewriteCommit?: boolean;
    /** True when this commit is on HEAD lineage and its parent has a parent (can Squash/Fixup). */
    canFoldIntoParent?: boolean;
    /** Launches the interactive rebase dialog pre-targeted to this commit. */
    onRebaseAction?: (action: QuickRebaseAction) => void;
  } = $props();

  let isCopied = $state(false);
  let isMenuOpen = $state(false);
  let menuAnchor = $state<{ x: number; y: number }>({ x: 0, y: 0 });
  let menuEl = $state<HTMLDivElement | undefined>();
  let rowEl = $state<HTMLDivElement | undefined>();
  let selectButtonEl = $state<HTMLButtonElement | undefined>();
  let menuReturnFocusEl = $state<HTMLElement | undefined>();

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
   *
   * Escape stays with `handleMenuKeydown`, which the menu element owns.
   */
  const dismissal = $derived({
    anchor: { kind: "point" as const, x: menuAnchor.x, y: menuAnchor.y },
    estimate: { width: 200, height: 280 },
    dismiss: { pointer: "click" as const, escape: "none" as const },
    onDismiss: closeMenu,
  });

  const isCompact = $derived(density === "compact");
  const isSpacious = $derived(density === "spacious");
  const resolvedRowHeight = $derived(
    rowHeight ?? (GRAPH_DENSITY_CONFIGS[density] ?? GRAPH_DENSITY_CONFIGS.comfortable).rowHeight,
  );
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

  async function resetHere() {
    closeMenu();
    await resetToCommit(row.id);
  }

  async function checkoutHere() {
    closeMenu();
    const outcome = await repoStore.checkoutDetached(row.id);
    reportFailure(outcome, "Couldn't check out the commit");
  }

  async function cherryPickHere(noCommit = false) {
    closeMenu();
    await cherryPickCommit(row.id, {
      parentIds: row.parent_ids,
      summary: row.summary,
      noCommit,
    });
  }

  async function revertHere(noCommit = false) {
    closeMenu();
    await revertCommit(row.id, {
      parentIds: row.parent_ids,
      summary: row.summary,
      noCommit,
    });
  }

  async function markBisectHere(verdict: BisectVerdict) {
    closeMenu();
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    const outcome = await bisectMark(repoPath, verdict, row.id);
    reportFailure(outcome, `Couldn't mark commit as ${verdict}`);
  }

  function bisectBadgeTone(kind: BisectRowBadge["kind"]): ChipTone {
    switch (kind) {
      case "good":
        return "ok";
      case "bad":
      case "culprit":
        return "danger";
      case "skip":
        return "warn";
      case "bisect-head":
        return "accent";
    }
  }

  function filterByAuthor() {
    closeMenu();
    if (row.author_name) {
      filterStore.setSearch(formatFilterToken("author", row.author_name));
    }
  }

  function handleMenuKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      closeMenu();
      (menuReturnFocusEl ?? selectButtonEl)?.focus();
      menuReturnFocusEl = undefined;
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
      e.preventDefault();
      menuReturnFocusEl =
        document.activeElement instanceof HTMLElement
          ? document.activeElement
          : selectButtonEl;
      const target = rowEl ?? (e.currentTarget instanceof HTMLElement ? e.currentTarget : null);
      if (target) {
        const bounds = target.getBoundingClientRect();
        openContextMenu(bounds.left + Math.min(bounds.width, 32), bounds.bottom);
      }
      return;
    }
    if (e.key === "Escape") {
      closeMenu();
      onBlurRow?.();
    }
  }

  function handleFocus(e: FocusEvent) {
    const el = e.currentTarget;
    if (!(el instanceof HTMLElement)) return;
    onFocusRow?.(rowEl ?? el, isKeyboardFocus(el));
  }

  $effect(() => {
    if (!isMenuOpen) return;
    const focusTimer = setTimeout(() => {
      menuEl?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    }, 0);
    return () => clearTimeout(focusTimer);
  });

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
  const instanceId = $props.id();
  const shaDescId = `${instanceId}-sha`;
  let shortSha = $derived(row.id.substring(0, 7));
</script>

<!-- Justified: handles bubbled Shift+F10 / ContextMenu / Escape keys and right-click context menu for the row's two sibling native buttons; the wrapper itself is not a focus stop and carries no interactive role. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  bind:this={rowEl}
  onkeydown={handleKeydown}
  oncontextmenu={handleContextMenu}
  style="height: {resolvedRowHeight}px"
  class="{isCompact ? 'px-2.5 gap-2 text-meta' : isSpacious ? 'px-3.5 gap-3.5 text-xs' : 'px-3 gap-3 text-xs'} flex items-center select-none transition-colors rounded-lg group {isSelected ? 'bg-accent/15 text-textPrimary font-medium ring-1 ring-inset ring-accent/35' : 'hover:bg-surfaceHover text-textPrimary'}"
>
  <!-- Short SHA with interactive Copy Button -->
  <button
    type="button"
    onclick={handleCopySha}
    class="font-mono text-accent hover:underline focus-visible:underline shrink-0 tracking-tight flex items-center gap-1 min-h-6 group/sha cursor-pointer {isCompact ? 'text-micro w-16' : 'text-meta w-20'}"
    title="Click to copy full SHA ({row.id})"
    aria-label={accessibleName(shortSha, "copy full SHA")}
    aria-describedby={shaDescId}
  >
    <span>{shortSha}</span>
    {#if isCopied}
      <Check size={11} class="text-ok shrink-0" aria-hidden="true" />
    {:else}
      <Copy size={10} class="opacity-0 group-hover/sha:opacity-100 group-focus-within/sha:opacity-100 text-textMuted transition-opacity shrink-0" aria-hidden="true" />
    {/if}
  </button>
  <span id={shaDescId} class="sr-only">Full SHA {row.id}</span>

  <!-- Commit Summary, Badges, Ref Pills, Author & Timestamp -->
  <button
    bind:this={selectButtonEl}
    type="button"
    onclick={onSelect}
    onfocus={handleFocus}
    onblur={() => onBlurRow?.()}
    aria-pressed={isSelected}
    aria-haspopup="menu"
    aria-expanded={isMenuOpen}
    class="flex min-w-0 flex-1 h-full items-center {isCompact ? 'gap-2' : 'gap-3'} text-left cursor-pointer rounded-md"
  >
    <!-- The chips hold their width and the summary takes what is left: the
         summary's basis is 0, so a long message ellipsizes instead of
         squeezing every chip to a sliver ("fea", "mai"). Chips shrink only when
         they overflow the row's other three quarters (the summary keeps a
         quarter): a long ref name ellipsizes (see refChipFit), and a chip that
         still does not fit leaves the row whole (see data-row-refs). -->
    <span class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
    {#if conventional}
      <span class="gp-chip shrink-0 font-semibold" data-tone={conventional.tone}>
        {conventional.type}
      </span>
    {/if}

    {#if suspect}
      <span class="gp-chip shrink-0" data-tone="danger" title={suspect.title}>suspect #{suspect.rank}</span>
    {/if}

    {#each bisectBadges as badge (badge.kind)}
      <span
        class="gp-chip shrink-0 font-mono font-semibold"
        data-tone={bisectBadgeTone(badge.kind)}
        data-bisect-badge={badge.kind}
        title={badge.title}
      >
        {badge.label}
      </span>
    {/each}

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
              class="gp-chip {refChipFit(r.name)} font-mono font-semibold"
              style="border-color: {getBranchColor(row.color_index, $themeStore === 'light' ? 'light' : 'dark')}; color: {getBranchColor(row.color_index, $themeStore === 'light' ? 'light' : 'dark')};"
              title={r.name}
            >
              <GitBranch size={10} class="shrink-0" />
              <span class="min-w-0 truncate">{r.name}</span>
            </span>
          {:else if r.kind === "remote-branch"}
            <span class="gp-chip {refChipFit(r.name)} font-mono" data-tone="info" title={r.name}>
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
            <span class="gp-chip {refChipFit(r.name)} font-mono text-textPrimary" data-tone="neutral" title={r.name}>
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

    <span class="min-w-[25%] flex-1 basis-0 truncate select-text" title={row.summary || undefined}>{row.summary || "No commit message"}</span>

    {#if mergeTarget}
      <span class="sr-only">
        Merges into {mergeTarget.id.slice(0, 7)} — {mergeTarget.summary || "no commit message"}
      </span>
    {/if}
    </span>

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
  </button>
</div>

<!-- Context Menu -->
{#if isMenuOpen}
  <div
    bind:this={menuEl}
    use:portal={"body"}
    use:popover={dismissal} out:popoverExit
    class="fixed min-w-48 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden shadow-float"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-orientation="vertical"
    tabindex="-1"
    onkeydown={handleMenuKeydown}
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
      onclick={() => void cherryPickHere(false)}
    >
      <GitCommitHorizontal size={12} class="text-textMuted" />
      <span>Cherry-pick onto current branch</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void cherryPickHere(true)}
    >
      <GitCommitHorizontal size={12} class="text-textMuted" />
      <span>Cherry-pick without committing</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void revertHere(false)}
    >
      <Undo2 size={12} class="text-textMuted" />
      <span>Revert this commit</span>
    </button>
    {#if onRebaseAction && (canRebaseFromHere || canRewriteCommit)}
      <div class="gp-menu-sep" role="separator"></div>
      {#if canRebaseFromHere}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => { closeMenu(); onRebaseAction("Interactive"); }}
        >
          <GitMerge size={12} class="text-textMuted" />
          <span>Interactive rebase from here…</span>
        </button>
      {/if}
      {#if canRewriteCommit}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => { closeMenu(); onRebaseAction("Reword"); }}
        >
          <Pencil size={12} class="text-textMuted" />
          <span>Reword commit…</span>
        </button>
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => { closeMenu(); onRebaseAction("Edit"); }}
        >
          <Pencil size={12} class="text-textMuted" />
          <span>Edit commit…</span>
        </button>
        {#if canFoldIntoParent}
          <button
            role="menuitem"
            class="gp-menu-item"
            onclick={() => { closeMenu(); onRebaseAction("Squash"); }}
          >
            <Layers size={12} class="text-textMuted" />
            <span>Squash into parent…</span>
          </button>
          <button
            role="menuitem"
            class="gp-menu-item"
            onclick={() => { closeMenu(); onRebaseAction("Fixup"); }}
          >
            <Layers size={12} class="text-textMuted" />
            <span>Fixup into parent…</span>
          </button>
        {/if}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => { closeMenu(); onRebaseAction("Drop"); }}
        >
          <Trash2 size={12} class="text-textMuted" />
          <span>Drop commit…</span>
        </button>
      {/if}
    {/if}
    <div class="gp-menu-sep" role="separator"></div>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void revertHere(true)}
    >
      <Undo2 size={12} class="text-textMuted" />
      <span>Revert without committing</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => { closeMenu(); openBisect({ badRef: row.id }); }}
    >
      <Compass size={12} class="text-textMuted" />
      <span>Start bisect here</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => { closeMenu(); openPatchDrawer({ tab: "export", commitId: row.id }); }}
    >
      <FileCode2 size={12} class="text-textMuted" />
      <span>Export as patch…</span>
    </button>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={filterByAuthor}
    >
      <Funnel size={12} class="text-textMuted" />
      <span>Filter by this author</span>
    </button>
    {#if bisectActive}
      <!-- Mark this row directly while a bisect is running; starting one
           goes through the Bisect workspace ("Start bisect here" above). -->
      <div class="gp-menu-sep" role="separator"></div>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => void markBisectHere("good")}
      >
        <Check size={12} class="text-ok" />
        <span>Mark as good</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => void markBisectHere("bad")}
      >
        <X size={12} class="text-danger" />
        <span>Mark as bad</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => void markBisectHere("skip")}
      >
        <SkipForward size={12} class="text-warn" />
        <span>Skip commit</span>
      </button>
    {/if}
  </div>
{/if}
