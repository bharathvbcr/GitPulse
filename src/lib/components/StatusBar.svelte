<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { openConflicts } from "../ui/workConflicts";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { LAYERS } from "../ui/layers";
  import { graphStore } from "../stores/graphStore";
  import CommitCadence from "./CommitCadence.svelte";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import HelpCircle from "@lucide/svelte/icons/help-circle";
  import Bell from "@lucide/svelte/icons/bell";
  import BellOff from "@lucide/svelte/icons/bell-off";
  import { notificationRoutingStore } from "../notifications/routing";
  import { tabMarker, tabTooltip } from "../repos/operation";
  import { describeWatch, watchMarker } from "../repos/watchState";
  import RadioTower from "@lucide/svelte/icons/radio-tower";
  import { interfaceStore } from "../stores/interfaceStore";
  import { featureStore } from "../features/featureStore";
  import { elementHidden } from "../features/clamp";
  import { resolveStatusBarMode } from "../ui/statusBarMode";
  import { hostLoadPulse, startHostLoad } from "../stores/hostLoadStore";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { onMount } from "svelte";
  import { deferUntilMainReadyIdle } from "../boot/postReady";
  import LazyMount from "./LazyMount.svelte";
  import ExtensionSlot from "./ExtensionSlot.svelte";
  import { loadHarnessBadge, loadHostLoadSegment, loadLanguageSegment, loadLiveSpendHud, loadSlotHost } from "./lazyLoaders";
  import RemoteOpCancelPill from "./RemoteOpCancelPill.svelte";
  import type { UIExtensionSlotId } from "../ui/slotRegistry";

  let {
    onOpenShortcuts,
    shown = $bindable(false),
  }: {
    onOpenShortcuts?: () => void;
    /**
     * Whether the bar is on screen, for the host. The bar owns its visibility
     * (see `resolved`), and it carries the Manvi pill, so a host that keeps a
     * title-bar chip for the surfaces without a bar needs the answer from here
     * rather than a second copy of the rule. False again when the bar unmounts.
     */
    shown?: boolean;
  } = $props();

  // Field stores rather than the whole store: each notifies only when its own value is
  // replaced, so a publish that touches none of what the bar renders (a file
  // click, another tab's poll) re-runs none of the derivations below. The
  // counts come from the projection, which takes them once per statuses array.
  const currentBranchStore = repoStore.currentBranch;
  const branchesStore = repoStore.branches;
  const statusesStore = repoStore.statuses;
  const stagedCountStore = repoStore.stagedCount;
  const conflictedCountStore = repoStore.conflictedCount;
  const watchStore = repoStore.watch;
  const operationStore = repoStore.operation;
  const statusUnavailableSinceStore = repoStore.statusUnavailableSince;
  const isLoadingStore = repoStore.isLoading;

  // Identity-compared: the status bar lives for the whole app, and handing
  // CommitCadence `{$graphStore.commits}` (a prop getter reading the whole
  // store) re-bucketed every loaded commit on each graphStore publish.
  const graphCommits = $derived($graphStore.commits);
  let currentBranch = $derived($currentBranchStore || "HEAD");
  let branchInfo = $derived(
    $branchesStore.find((b) => b.is_current || b.name === currentBranch)
  );

  let dirtyCount = $derived($statusesStore.length);
  let stagedCount = $derived($stagedCountStore);
  let conflictedCount = $derived($conflictedCountStore);

  let aheadCount = $derived(branchInfo?.ahead_count ?? 0);
  let behindCount = $derived(branchInfo?.behind_count ?? 0);

  /**
   * A parked merge/rebase/cherry-pick is the highest-stakes thing the status
   * bar can say, so it renders first and it is a button: a user who has
   * wandered to Code or the graph mid-merge has no other cue that the repository
   * is mid-operation, and one click takes them to where they can finish it.
   */
  /**
   * Surfaced only when live updates are actually degraded. A repository whose
   * watcher failed keeps refreshing on a timer, so this is a "slower than
   * usual" notice, not an error — but leaving it unsaid is what makes a stale
   * branch name look current.
   */
  let watchState = $derived($watchStore);
  let statusUnavailableSince = $derived($statusUnavailableSinceStore ?? null);

  onMount(() =>
    deferUntilMainReadyIdle(() => {
      startHostLoad();
      // Loaded, not imported: the wiring reaches the terminal's GPU renderer,
      // which otherwise loads only with the terminal panel, and would put it in
      // the entry chunk. Until it binds, the pool and the graph cache hold the
      // compact budgets they were created with, as before the first status.
      void import("../stores/resourceBudgetWiring")
        .then(({ startResourceBudgets }) => startResourceBudgets())
        .catch((error) => diagnostics.warn("hostLoad", `couldn't size caches from the resource profile: ${String(error)}`));
    }),
  );
  let watchLabel = $derived(watchMarker(watchState));

  let operationState = $derived($operationStore);
  let operationMarker = $derived(tabMarker(operationState));
  let operationTip = $derived(tabTooltip(operationState));

  /**
   * The bar owns its own visibility rather than App.svelte, because only it
   * knows the five signals that override a hidden preference: a parked
   * operation, unresolved conflicts, a degraded watcher, a status poll that
   * stopped answering, and the host-load governor actively refusing launches.
   */
  let hostLoadRefusing = $derived(
    Boolean(
      $hostLoadPulse &&
        $hostLoadPulse.enabled &&
        ($hostLoadPulse.state === "fresh" || $hostLoadPulse.state === "stale_recent") &&
        $hostLoadPulse.role !== "unsupported" &&
        $hostLoadPulse.role !== "not_sampling" &&
        !$hostLoadPulse.governor.admit &&
        !$hostLoadPulse.governor.overridden,
    ),
  );
  let resolved = $derived(
    resolveStatusBarMode($interfaceStore.statusBarMode, {
      operationParked: Boolean(operationMarker),
      conflictedCount,
      watchDegraded: Boolean(watchLabel),
      statusUnavailable: statusUnavailableSince !== null,
      hostLoadRefusing,
    }),
  );
  let detail = $derived(resolved.mode);
  let forcedTip = $derived(
    resolved.forced
      ? hostLoadRefusing &&
        !(
          Boolean(operationMarker) ||
          conflictedCount > 0 ||
          Boolean(watchLabel) ||
          statusUnavailableSince !== null
        )
        ? "Shown despite the hidden status-bar setting: agent launches are paused under host load."
        : "Shown despite the hidden status-bar setting: this repository needs attention."
      : undefined,
  );

  $effect(() => {
    shown = detail !== "hidden";
    return () => {
      shown = false;
    };
  });

  function openShortcuts() {
    if (onOpenShortcuts) {
      onOpenShortcuts();
    } else {
      window.dispatchEvent(new CustomEvent("gitpulse:shortcuts"));
    }
  }

  function openCommandPalette() {
    window.dispatchEvent(new CustomEvent("gitpulse:palette"));
  }
</script>

{#snippet modSlot(slot: UIExtensionSlotId)}
  <LazyMount load={loadSlotHost} name="Status-bar slots" props={{ slot }} />
{/snippet}


{#if detail !== "hidden"}
<!-- Justified: a footer is implicitly contentinfo only as a child of body. The
     app mounts this inside its shell, so the role is stated to keep the landmark. -->
<!-- svelte-ignore a11y_no_redundant_roles -->
<footer
  title={forcedTip}
  data-waylode-moddable="true"
  data-waylode-region="statusbar"
  class="gp-glass gp-status-bar h-6 shrink-0 bg-background gp-section-edge px-3 flex items-center justify-between text-meta font-sans text-textMuted select-none"
  style:z-index={LAYERS.SCROLL_CUE}
  role="contentinfo"
  aria-label="Repository status bar"
>
  <!-- Left Segment: Branch, Ahead/Behind, Dirty & Conflicts -->
  <div class="flex items-center gap-3 min-w-0">
    <!-- Branch Pill -->
    <div
      class="inline-flex items-center gap-1.5 font-medium text-textPrimary truncate"
      title="Current Branch: {currentBranch}"
    >
      <GitBranch size={12} class="text-accent shrink-0" />
      <span class="truncate max-w-[140px] font-mono text-meta">{currentBranch}</span>
    </div>
    {@render modSlot("statusbar:left")}
    <ExtensionSlot slot="statusbar:left-overlay" props={{ repoPath: $currentRepoPath }} />

    <!-- Live-update health. Absent when the watcher is working, which is
         the overwhelmingly common case. -->
    {#if watchLabel}
      <span
        class="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded border border-warn/65 bg-warn/10 px-1.5 py-0.2 font-medium text-warn"
        role="status"
        title={describeWatch(watchState)}
      >
        <RadioTower size={11} class="shrink-0" />
        <span>{watchLabel}</span>
      </span>
    {/if}

    <!-- The status poll has stopped answering, so the file list and counts
         below are the last ones read, not current ones. Absent while it answers. -->
    {#if statusUnavailableSince !== null}
      <span
        class="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded border border-warn/65 bg-warn/10 px-1.5 py-0.2 font-medium text-warn"
        title="git status has not answered since {statusUnavailableSince
          ? new Date(statusUnavailableSince).toLocaleTimeString()
          : ''}; the file list and counts may be out of date. The Diagnostics log has the error."
        role="status"
        data-testid="status-unavailable"
      >
        <AlertTriangle size={11} class="shrink-0" />
        <span>Status unavailable</span>
      </span>
    {/if}

    <!-- Parked operation: merge / rebase / cherry-pick / revert / bisect -->
    {#if operationMarker}
      <button
        type="button"
        onclick={openConflicts}
        class="inline-flex items-center gap-1 px-1.5 py-0.2 rounded border font-medium transition-colors {operationState.probeFailed
          ? 'border-warn/65 bg-warn/10 text-warn hover:bg-warn/20'
          : 'border-accent/35 bg-accent/10 text-accent hover:bg-accent/20'}"
        title={operationTip}
      >
        {#if operationState.probeFailed}
          <HelpCircle size={11} class="shrink-0" />
        {:else}
          <GitMerge size={11} class="shrink-0" />
        {/if}
        <span class="font-mono text-micro">{operationMarker}</span>
      </button>
    {/if}

    <!-- Sync status (Ahead / Behind) -->
    {#if aheadCount > 0 || behindCount > 0}
      <div
        class="inline-flex items-center gap-1 font-mono text-micro text-textMuted px-1.5 py-0.2 rounded bg-surfaceHover border border-edge"
        title="{aheadCount} commits ahead, {behindCount} commits behind upstream"
      >
        {#if aheadCount > 0}
          <span class="flex items-center text-ok">
            <ArrowUp size={10} />{aheadCount}
          </span>
        {/if}
        {#if behindCount > 0}
          <span class="flex items-center text-info">
            <ArrowDown size={10} />{behindCount}
          </span>
        {/if}
      </div>
    {/if}

    <!-- Ambient readouts below are what "Compact" drops: they say nothing is
         wrong, which is exactly the noise a decluttered bar should lose. -->
    {#if detail === "full"}
      <span class="inline-block h-2.5 w-0.5 rounded-full bg-border/50 align-middle" aria-hidden="true"></span>
    {/if}

    <!-- Working Tree Changes / Dirty Files -->
    {#if dirtyCount > 0}
      <button
        type="button"
        onclick={() => void repoStore.previewUncommitted()}
        class="inline-flex items-center gap-1 text-textMuted hover:text-textPrimary transition-colors"
        title="View {dirtyCount} changed file{dirtyCount === 1 ? '' : 's'} ({stagedCount} staged)"
      >
        <FileDiff size={12} class="text-warn shrink-0" />
        <span>{dirtyCount} modified</span>
        {#if stagedCount > 0}
          <span class="text-micro text-ok font-mono">
            ({stagedCount} staged)
          </span>
        {/if}
      </button>
    {:else if detail === "full"}
      <span class="inline-flex items-center gap-1 text-faint">
        <CheckCircle2 size={11} class="text-ok/80" />
        <span>Clean</span>
      </span>
    {/if}

    <!-- Conflicts Indicator -->
    {#if conflictedCount > 0}
      <button
        type="button"
        onclick={openConflicts}
        class="inline-flex items-center gap-1 font-semibold text-danger hover:brightness-110 transition-colors animate-pulse"
        title="{conflictedCount} unresolved conflict{conflictedCount === 1 ? '' : 's'}"
      >
        <AlertTriangle size={12} class="shrink-0" />
        <span>{conflictedCount} conflict{conflictedCount === 1 ? '' : 's'}</span>
      </button>
    {/if}
  </div>

  <!-- Center Segment: Language mix and background activity -->
  <div class="hidden sm:flex items-center gap-3 text-micro min-w-0" data-waylode-slot="statusbar:center">
    <!-- The language breakdown used to be its own 32px strip. It is reference
         material, not a control, so it rides here and expands on demand. -->
    {#if detail === "full" && $interfaceStore.showLanguageBar && $interfaceStore.statusBarWidgets.language}
      <LazyMount load={loadLanguageSegment} name="The language mix" />
    {/if}
    <!-- Cadence reads the commits already loaded for the graph, so it costs
         no additional fetch. Hidden while syncing, when the window would be
         drawn from a partially loaded history. -->
    {#if detail === "full" && $interfaceStore.statusBarWidgets.cadence && !$isLoadingStore && graphCommits.length > 0}
      <CommitCadence commits={graphCommits} days={30} />
    {/if}
    {@render modSlot("statusbar:center")}
    <RemoteOpCancelPill />
    {#if $isLoadingStore}
      <div class="flex items-center gap-1.5 text-accent font-medium" role="status">
        <RefreshCw size={10} class="animate-spin shrink-0" />
        <span>Syncing…</span>
      </div>
    {/if}
  </div>

  <!-- Right Segment: Manvi, then the quick shortcuts. The Manvi pill stays in
       the minimal bar too: a failing policy gate is not an ambient readout.
       Its menu opens upward, since below is off the bottom of the window. -->
  <div class="flex items-center gap-3" data-waylode-slot="statusbar:right">
    <button
      type="button"
      onclick={() => notificationRoutingStore.toggleFocusDnd()}
      aria-pressed={$notificationRoutingStore.focusDnd}
      data-testid="statusbar-dnd-toggle"
      class="inline-flex items-center gap-1 transition-colors text-micro {$notificationRoutingStore.focusDnd ? 'text-warn font-semibold' : 'text-textMuted hover:text-textPrimary'}"
      title={$notificationRoutingStore.focusDnd ? "Focus / DND active — click to resume notifications" : "Enable Focus / Do Not Disturb mode"}
    >
      {#if $notificationRoutingStore.focusDnd}
        <BellOff size={11} class="shrink-0" />
        <span class="hidden md:inline">DND</span>
      {:else}
        <Bell size={11} class="shrink-0" />
      {/if}
    </button>

    <!-- Chips, like the Manvi pill beside them. data-waylode-protected paints
         an opaque surface fill and text colour on the button itself (app.css),
         so the chip outline is what makes that fill read as designed rather
         than as a box behind a link. Colour sits on the spans: the protected
         rule's colour outranks a utility on the button, and a mod's selectors
         never reach these children. -->
    {#if detail === "full" && $interfaceStore.statusBarWidgets.palette}
    <button
      type="button"
      data-tour="palette"
      data-waylode-protected="true"
      onclick={openCommandPalette}
      class="gp-chip group cursor-pointer gap-1.5 text-micro"
      title="Open command palette"
    >
      <span class="font-mono text-textMuted">{shortcutTextLabel("⌘K", $hostPlatform.os)}</span>
      <span class="hidden md:inline text-textMuted group-hover:text-textPrimary transition-colors">Palette</span>
    </button>
    {/if}

    {#if detail === "full" && $interfaceStore.statusBarWidgets.shortcuts}
    <button
      type="button"
      data-waylode-protected="true"
      onclick={openShortcuts}
      class="gp-chip group cursor-pointer gap-1.5 text-micro"
      title="Open keyboard shortcuts"
    >
      <span class="font-mono text-textMuted">?</span>
      <span class="hidden md:inline text-textMuted group-hover:text-textPrimary transition-colors">Shortcuts</span>
    </button>
    {/if}
    <!-- Only on the repository surface: under Fleet, Agents and Tasks this bar
         stays mounted at zero height, and a pill left in it would be a second,
         invisible but focusable Manvi chip beside the title bar's. -->
    {#if $interfaceStore.globalSurface === "repository"}
      <LazyMount load={loadLiveSpendHud} name="The AI spend pill" props={{ variant: "statusbar", repoPath: $currentRepoPath }} />
      {#if $interfaceStore.statusBarWidgets.host_load && !elementHidden("host-load", $featureStore.disabled)}
        <!-- Loaded, not imported: the strip and its metrics are about 19 KB, and
             as a static import they pushed the entry chunk past its 640 KB budget.
             Until the chunk lands the bar draws nothing here, as it does before
             the first host-load status. -->
        <LazyMount
          load={loadHostLoadSegment}
          name="The host load strip"
          props={{ detail: detail === "full" ? "full" : "minimal" }}
        />
      {/if}
      {#if $interfaceStore.showHarnessBadges && $interfaceStore.statusBarWidgets.manvi && !elementHidden("manvi", $featureStore.disabled)}
        <LazyMount load={loadHarnessBadge} name="Manvi status" props={{ variant: "full" }} />
      {/if}
    {/if}
    {@render modSlot("statusbar:right")}
    <ExtensionSlot slot="statusbar:right-overlay" props={{ repoPath: $currentRepoPath }} />
  </div>
</footer>
{/if}
