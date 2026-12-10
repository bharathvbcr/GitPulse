<script module lang="ts">
  import type { ViewLoader } from "../LazyView.svelte";

  /**
   * Stable module-scope loader for the multi-file review overlay so `LazyView`
   * caches the resolved component and keeps diff/patch code out of the entry
   * bundle (`vite.config.ts`).
   */
  const loadMaviReviewWorkspace: ViewLoader = () => import("./MaviReviewWorkspace.svelte");
</script>

<script lang="ts">
  /**
   * Mavi: coding agents as conversations instead of terminals.
   *
   * Threads on the left, one or more conversations side by side, and what the
   * focused one changed on the right. Each conversation is a `MaviPane`; the
   * header's split button opens another beside it (up to `MAX_MAVI_PANES`),
   * so several agents can be read and steered at once, and any pane can take
   * context shared from another thread. The rail, the changes column, the
   * customize popover and the end-agent dialog exist once and act on the
   * focused pane: the one last clicked or typed in.
   *
   * The rail and the changes column fold away and resize smoothly via WAI-ARIA
   * splitters, so the conversation lanes keep their chosen width. The changes
   * column opens by itself the first time a thread changes a file when enabled
   * in Mavi preferences, and from any file chip or turn footer.
   */
  import { onMount } from "svelte";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { MAX_HOST_AUTO_RETRIES, MAX_MAVI_PANES, maviStore } from "../../mavi/store.svelte";
  import { describeError } from "../../ui/copy/describeFailure";
  import { hasAnyChange } from "../../mavi/changes";
  import {
    MAVI_CHANGES_WIDTH_BOUNDS,
    MAVI_CHAT_WIDTH_CSS,
    MAVI_DENSITY_CSS,
    MAVI_RAIL_WIDTH_BOUNDS,
    MAVI_RESIZE_STEP,
    maviPrefs,
    type MaviSummaryEngine,
  } from "../../mavi/prefs.svelte";
  import { LAYERS } from "../../ui/layers";
  import { formatError } from "../../ui/formatError";
  import ErrorNotice from "../ErrorNotice.svelte";
  import LazyView from "../LazyView.svelte";
  import MaviRail from "./MaviRail.svelte";
  import MaviPane, { type EndRequest } from "./MaviPane.svelte";
  import MaviChanges from "./MaviChanges.svelte";
  import MaviCustomizePopover from "./MaviCustomizePopover.svelte";
  import MaviEndSessionDialog from "./MaviEndSessionDialog.svelte";
  import MaviErrorNotice from "./MaviErrorNotice.svelte";
  import PaneResizeMenu from "../PaneResizeMenu.svelte";
  import OptionalToolsSetupBanner from "../onboarding/OptionalToolsSetupBanner.svelte";

  const RAIL_KEY = "gitpulse.mavi.rail";
  const CHANGES_KEY = "gitpulse.mavi.changes";

  function readFlag(key: string, fallback: boolean): boolean {
    try {
      const v = localStorage.getItem(key);
      return v === null ? fallback : v === "1";
    } catch {
      return fallback;
    }
  }
  function writeFlag(key: string, value: boolean) {
    try {
      localStorage.setItem(key, value ? "1" : "0");
    } catch {
      /* in memory only */
    }
  }

  let railOpen = $state(readFlag(RAIL_KEY, true));
  let changesOpen = $state(readFlag(CHANGES_KEY, true));
  let customizeOpen = $state(false);
  let focusPath = $state<string | null>(null);
  let focusTurn = $state<number | null>(null);
  let initError = $state<string | null>(null);
  let retryingInit = $state(false);
  let endDialogOpen = $state(false);
  let endDialogTarget = $state<EndRequest | null>(null);
  let reviewOverlayOpen = $state(false);
  let reviewInitialWholeThread = $state(false);
  let reviewInitialTurn = $state<number | null>(null);
  let reviewInitialFocusPath = $state<string | null>(null);

  let hostRetryNote = $derived(
    maviStore.hostStatus === "connecting" && maviStore.hostError
      ? "Reconnecting to the Mavi host…"
      : maviStore.hostRetryAttempt > 0
        ? `Retrying automatically (attempt ${maviStore.hostRetryAttempt} of ${MAX_HOST_AUTO_RETRIES})…`
        : null,
  );

  let viewEl: HTMLDivElement | undefined = $state();

  // Left rail splitter state
  let draggingRail = $state(false);
  let railDragStartX = 0;
  let railDragStartWidth = 0;
  let lastRailDragEndAt = 0;

  // Right changes splitter state
  let draggingChanges = $state(false);
  let changesDragStartX = 0;
  let changesDragStartWidth = 0;
  let lastChangesDragEndAt = 0;

  function startRailResize(event: PointerEvent) {
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    draggingRail = true;
    railDragStartX = event.clientX;
    railDragStartWidth = maviPrefs.railWidth;
  }

  function moveRailResize(event: PointerEvent) {
    if (!draggingRail) return;
    maviPrefs.setRailWidthLive(railDragStartWidth + (event.clientX - railDragStartX));
  }

  function endRailResize(event: PointerEvent) {
    if (!draggingRail) return;
    draggingRail = false;
    lastRailDragEndAt = Date.now();
    maviPrefs.setRailWidth(maviPrefs.railWidth);
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture?.(event.pointerId)) target.releasePointerCapture(event.pointerId);
  }

  function railResizeKeydown(event: KeyboardEvent) {
    switch (event.key) {
      case "ArrowLeft":
        event.preventDefault();
        maviPrefs.setRailWidth(maviPrefs.railWidth - MAVI_RESIZE_STEP);
        break;
      case "ArrowRight":
        event.preventDefault();
        maviPrefs.setRailWidth(maviPrefs.railWidth + MAVI_RESIZE_STEP);
        break;
      case "Home":
        event.preventDefault();
        maviPrefs.setRailWidth(MAVI_RAIL_WIDTH_BOUNDS.min);
        break;
      case "End":
        event.preventDefault();
        maviPrefs.setRailWidth(MAVI_RAIL_WIDTH_BOUNDS.max);
        break;
    }
  }

  function startChangesResize(event: PointerEvent) {
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    draggingChanges = true;
    changesDragStartX = event.clientX;
    changesDragStartWidth = maviPrefs.changesWidth;
  }

  function moveChangesResize(event: PointerEvent) {
    if (!draggingChanges) return;
    // Moving the left edge of the right column leftwards widens it.
    maviPrefs.setChangesWidthLive(changesDragStartWidth + (changesDragStartX - event.clientX));
  }

  function endChangesResize(event: PointerEvent) {
    if (!draggingChanges) return;
    draggingChanges = false;
    lastChangesDragEndAt = Date.now();
    maviPrefs.setChangesWidth(maviPrefs.changesWidth);
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture?.(event.pointerId)) target.releasePointerCapture(event.pointerId);
  }

  function changesResizeKeydown(event: KeyboardEvent) {
    switch (event.key) {
      case "ArrowLeft":
        event.preventDefault();
        maviPrefs.setChangesWidth(maviPrefs.changesWidth + MAVI_RESIZE_STEP);
        break;
      case "ArrowRight":
        event.preventDefault();
        maviPrefs.setChangesWidth(maviPrefs.changesWidth - MAVI_RESIZE_STEP);
        break;
      case "Home":
        event.preventDefault();
        maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.min);
        break;
      case "End":
        event.preventDefault();
        maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.max);
        break;
    }
  }

  async function retryInit() {
    if (retryingInit) return;
    retryingInit = true;
    try {
      await maviStore.init();
      initError = null;
    } catch (e) {
      initError = formatError(e, "mavi");
    } finally {
      retryingInit = false;
    }
  }

  onMount(() => {
    // The store records `hostError` (and schedules bounded retries) itself;
    // `initError` is the fallback banner when no store error is recorded.
    maviStore.init().catch((e) => (initError = formatError(e, "mavi")));
    // The threads in the panes count as seen only while this view is on
    // screen: the window visible, and not covered by an expanded terminal
    // dock (which keeps the view mounted but inert underneath it).
    const covered = () => !!viewEl?.closest("[inert]");
    const visible = () => maviStore.setViewing(document.visibilityState === "visible" && !covered());
    visible();
    document.addEventListener("visibilitychange", visible);
    const pane = viewEl?.closest(".gp-view");
    const watch = typeof MutationObserver === "undefined" || !pane ? null : new MutationObserver(visible);
    if (pane) watch?.observe(pane, { attributes: true, attributeFilter: ["inert"] });
    return () => {
      document.removeEventListener("visibilitychange", visible);
      watch?.disconnect();
      maviStore.cancelHostRetry();
      maviStore.setViewing(false);
    };
  });

  /** Pane components by pane id, for the requests the page routes to the focused one. */
  const paneRefs: Record<string, ReturnType<typeof MaviPane> | undefined> = {};
  /** Panes currently showing the new-thread form, so the changes column steps aside for it. */
  let composingPanes = $state<Record<string, boolean>>({});

  // "New Mavi thread" from the palette, the dock, Explorer, or `&` handoff:
  // the new-thread form opens in the focused pane.
  /** The last request taken; plain, so the effect never reads what it writes. */
  let handledCompose = 0;
  $effect(() => {
    const request = maviStore.composeRequest;
    if (!request || request.id === handledCompose) return;
    const target = paneRefs[maviStore.focusedPaneId];
    if (!target) return;
    handledCompose = request.id;
    target.compose(request);
  });

  function startFreshThread() {
    paneRefs[maviStore.focusedPaneId]?.startFreshThread();
  }

  async function open(key: string) {
    focusPath = null;
    focusTurn = null;
    await maviStore.open(key);
    paneRefs[maviStore.focusedPaneId]?.resetView();
  }

  async function openInSplit(key: string | null = null) {
    const id = await maviStore.split(key);
    if (id === null) {
      toastStore.info(`Close a pane first: Mavi shows at most ${MAX_MAVI_PANES} conversations side by side.`);
      return;
    }
    focusPath = null;
    focusTurn = null;
    paneRefs[id]?.resetView();
  }

  function closePane(paneId: string) {
    maviStore.closePane(paneId);
    delete composingPanes[paneId];
  }

  let record = $derived(maviStore.openKey ? maviStore.record(maviStore.openKey) : undefined);
  let thread = $derived(record ? maviStore.timelines[record.key] : undefined);
  let root = $derived(record?.target.kind === "local" ? record.target.root : null);
  let hasChanges = $derived(thread ? hasAnyChange(thread) : false);
  let focusedComposing = $derived(!!composingPanes[maviStore.focusedPaneId]);

  let laneMax = $derived(MAVI_CHAT_WIDTH_CSS[maviPrefs.chatWidth]);
  let densityCss = $derived(MAVI_DENSITY_CSS[maviPrefs.density]);

  // The changes column opens itself the first time a thread changes a file,
  // unless the reader closed it this run or turned off auto-open.
  let announced = new Set<string>();
  let hiddenByReader = false;
  $effect(() => {
    if (record && hasChanges && !announced.has(record.key)) {
      announced.add(record.key);
      if (!hiddenByReader && maviPrefs.autoOpenChanges) changesOpen = true;
    }
  });

  // The changes column follows the focused pane: a file or turn it was
  // pointed at belongs to the thread it showed before.
  let changesFor: string | null = null;
  $effect(() => {
    const key = record?.key ?? null;
    if (key === changesFor) return;
    changesFor = key;
    focusPath = null;
    focusTurn = null;
    reviewOverlayOpen = false;
  });

  function openReviewOverlay(opts: { wholeThread: boolean; turn: number | null; focusPath: string | null }) {
    reviewInitialWholeThread = opts.wholeThread;
    reviewInitialTurn = opts.turn;
    reviewInitialFocusPath = opts.focusPath;
    reviewOverlayOpen = true;
  }

  function hideChanges() {
    hiddenByReader = true;
    changesOpen = false;
  }

  function toggleChanges() {
    if (changesOpen) hideChanges();
    else changesOpen = true;
  }

  $effect(() => writeFlag(RAIL_KEY, railOpen));
  $effect(() => writeFlag(CHANGES_KEY, changesOpen));

  function showFile(path: string) {
    focusPath = path;
    changesOpen = true;
  }

  function showTurn(turn: number) {
    focusTurn = turn;
    focusPath = null;
    changesOpen = true;
  }

  async function confirmEndSession(
    key: string,
    opts: {
      summarize: boolean;
      engine: MaviSummaryEngine;
      model: string;
      removeWorktree: boolean;
      deleteBranch: boolean;
    },
  ) {
    if (opts.removeWorktree) {
      const result = await maviStore.forget(key, {
        removeWorktree: true,
        deleteBranch: opts.deleteBranch,
        forceWorktree: false,
      });
      if (result.ok) {
        for (const notice of result.notices) toastStore.warning(notice);
        return;
      }
      if (result.dirtyBlocked) {
        const force = await askConfirm({
          title: "Uncommitted changes blocked worktree removal",
          message:
            `${result.error ?? "This worktree has uncommitted or untracked files."} ` +
            "The thread and worktree were kept. Choose Cancel to keep them, or Force remove to permanently discard uncommitted files and delete the worktree.",
          confirmLabel: "Force remove worktree",
          destructive: true,
        });
        if (!force) return;
        const forced = await maviStore.forget(key, {
          removeWorktree: true,
          deleteBranch: opts.deleteBranch,
          forceWorktree: true,
        });
        if (!forced.ok) {
          toastStore.warning(forced.error ?? "Couldn't force-remove the worktree; the thread was kept.");
          return;
        }
        for (const notice of forced.notices) toastStore.warning(notice);
        return;
      }
      toastStore.warning(result.error ?? "Couldn't remove the worktree; the thread was kept.");
      return;
    }
    try {
      await maviStore.stop(key);
    } catch (e) {
      toastStore.warning(`Couldn't end the agent: ${describeError(e, "mavi")}`);
      return;
    }
    if (opts.summarize) {
      void maviStore.summarize(key, { engine: opts.engine, model: opts.model });
    }
  }
</script>

<div
  class="mavi-view relative flex-1 flex min-h-0"
  class:select-none={draggingRail || draggingChanges}
  data-testid="mavi-view"
  bind:this={viewEl}
  style:--mavi-lane-max={laneMax}
  style:--mavi-turn-gap={densityCss.turnGap}
  style:--mavi-row-gap={densityCss.rowGap}
  style:--mavi-bubble-pad={densityCss.bubblePad}
>
  {#if railOpen}
    <div class="mavi-rail-col relative shrink-0" style:width="{maviPrefs.railWidth}px">
      <MaviRail onNew={startFreshThread} onOpen={open} onOpenSplit={openInSplit}>
        {#snippet headerActions()}
          <PaneResizeMenu
            label="Resize threads panel"
            value={maviPrefs.railWidth}
            min={MAVI_RAIL_WIDTH_BOUNDS.min}
            max={MAVI_RAIL_WIDTH_BOUNDS.max}
            defaultValue={MAVI_RAIL_WIDTH_BOUNDS.default}
            step={MAVI_RESIZE_STEP}
            orientation="horizontal"
            align="end"
            testid="mavi-rail-resize-menu"
            onChange={(next) => maviPrefs.setRailWidth(next)}
          />
        {/snippet}
      </MaviRail>
      <!-- Justified: WAI-ARIA window-splitter pattern — a focusable `separator` with aria-valuenow/min/max is interactive by spec, though the linter treats every `separator` as non-interactive. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize threads panel"
        tabindex="0"
        aria-valuemin={MAVI_RAIL_WIDTH_BOUNDS.min}
        aria-valuemax={MAVI_RAIL_WIDTH_BOUNDS.max}
        aria-valuenow={maviPrefs.railWidth}
        style:z-index={LAYERS.STICKY}
        class="absolute top-0 right-[-3px] h-full w-[6px] cursor-col-resize hover:bg-accent/40 transition-colors"
        title="Drag to resize · double-click to reset · ←/→ to nudge"
        onpointerdown={startRailResize}
        onpointermove={moveRailResize}
        onpointerup={endRailResize}
        onpointercancel={endRailResize}
        onkeydown={railResizeKeydown}
        ondblclick={() => {
          if (Date.now() - lastRailDragEndAt > 250) maviPrefs.setRailWidth(MAVI_RAIL_WIDTH_BOUNDS.default);
        }}
      ></div>
    </div>
  {/if}


  <div class="mavi-panes flex-1 flex flex-col min-w-0 min-h-0">
    {#if maviStore.hostError}
      <div class="px-3 pt-2">
        <MaviErrorNotice
          error={maviStore.hostError}
          statusNote={hostRetryNote}
          retrying={maviStore.hostStatus === "connecting"}
          testId="mavi-host-error"
          onRetry={() => maviStore.retryHost()}
        />
      </div>
    {:else if initError && maviStore.hostStatus !== "ready"}
      <div class="mx-3 mt-2 shrink-0">
        <ErrorNotice
          message={`Mavi couldn't reach its host: ${initError}`}
          retrying={retryingInit}
          onRetry={() => void retryInit()}
          testId="mavi-init-error"
        />
      </div>
    {/if}
    <OptionalToolsSetupBanner class="mx-3 mt-2" />
    <div class="flex-1 flex min-w-0 min-h-0 overflow-x-auto" data-testid="mavi-pane-row">
      {#each maviStore.panes as pane, index (pane.id)}
        <MaviPane
          bind:this={paneRefs[pane.id]}
          paneId={pane.id}
          threadKey={pane.key}
          focused={pane.id === maviStore.focusedPaneId}
          paneCount={maviStore.panes.length}
          showRailToggle={index === 0}
          {railOpen}
          {changesOpen}
          headerExtra={index === maviStore.panes.length - 1 ? customize : undefined}
          onFocus={() => maviStore.focusPane(pane.id)}
          onToggleRail={() => (railOpen = !railOpen)}
          onSplit={() => {
            maviStore.focusPane(pane.id);
            void openInSplit(null);
          }}
          onClose={() => closePane(pane.id)}
          onShowChanges={() => (changesOpen = true)}
          onToggleChanges={toggleChanges}
          onShowFile={showFile}
          onShowTurn={showTurn}
          onOpenCustomize={() => (customizeOpen = true)}
          onRequestEnd={(target) => {
            endDialogTarget = target;
            endDialogOpen = true;
          }}
          onComposing={(on) => {
            if (!!composingPanes[pane.id] !== on) composingPanes[pane.id] = on;
          }}
        />
      {/each}
    </div>
  </div>

  {#snippet customize()}
    <MaviCustomizePopover bind:open={customizeOpen} />
  {/snippet}

  {#if changesOpen && record && thread && !focusedComposing}
    <div class="mavi-changes-col relative shrink-0" style:width="{maviPrefs.changesWidth}px">
      <!-- Justified: WAI-ARIA window-splitter pattern — a focusable `separator` with aria-valuenow/min/max is interactive by spec, though the linter treats every `separator` as non-interactive. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize changes panel"
        tabindex="0"
        aria-valuemin={MAVI_CHANGES_WIDTH_BOUNDS.min}
        aria-valuemax={MAVI_CHANGES_WIDTH_BOUNDS.max}
        aria-valuenow={maviPrefs.changesWidth}
        style:z-index={LAYERS.STICKY}
        class="absolute top-0 left-[-3px] h-full w-[6px] cursor-col-resize hover:bg-accent/40 transition-colors"
        title="Drag to resize · double-click to reset · ←/→ to nudge"
        onpointerdown={startChangesResize}
        onpointermove={moveChangesResize}
        onpointerup={endChangesResize}
        onpointercancel={endChangesResize}
        onkeydown={changesResizeKeydown}
        ondblclick={() => {
          if (Date.now() - lastChangesDragEndAt > 250) maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.default);
        }}
      ></div>
      {#key record.key}
        <MaviChanges
          {thread}
          {root}
          threadKey={record.key}
          sessionId={record.sessionId}
          remote={record.target.kind === "ssh"}
          bind:focus={focusPath}
          bind:turn={focusTurn}
          onHide={hideChanges}
          onReviewAll={openReviewOverlay}
        >
          {#snippet headerActions()}
            <PaneResizeMenu
              label="Resize changes panel"
              value={maviPrefs.changesWidth}
              min={MAVI_CHANGES_WIDTH_BOUNDS.min}
              max={MAVI_CHANGES_WIDTH_BOUNDS.max}
              defaultValue={MAVI_CHANGES_WIDTH_BOUNDS.default}
              step={MAVI_RESIZE_STEP}
              orientation="horizontal"
              align="end"
              testid="mavi-changes-resize-menu"
              onChange={(next) => maviPrefs.setChangesWidth(next)}
            />
          {/snippet}
        </MaviChanges>
      {/key}
    </div>
  {/if}

  {#if reviewOverlayOpen && record && thread}
    <div
      class="absolute inset-0 flex flex-col min-h-0 min-w-0 bg-background"
      style:z-index={LAYERS.MODAL}
      data-testid="mavi-review-overlay-host"
    >
      <LazyView
        load={loadMaviReviewWorkspace}
        name="Mavi review workspace"
        props={{
          threadKey: record.key,
          thread,
          target: record.target,
          sessionId: record.sessionId,
          initialTurn: reviewInitialTurn,
          initialWholeThread: reviewInitialWholeThread,
          initialFocusPath: reviewInitialFocusPath,
          onClose: () => (reviewOverlayOpen = false),
        }}
      />
    </div>
  {/if}


  <MaviEndSessionDialog
    bind:open={endDialogOpen}
    title={endDialogTarget?.title ?? ""}
    working={endDialogTarget?.working ?? false}
    hasActivity={endDialogTarget?.hasActivity ?? false}
    ownedWorktree={endDialogTarget?.ownedWorktree ?? null}
    onConfirm={(opts) => {
      const target = endDialogTarget;
      endDialogTarget = null;
      if (target) void confirmEndSession(target.key, opts);
    }}
    onclose={() => {
      endDialogTarget = null;
    }}
  />
</div>

<style>
  .mavi-view {
    container-type: inline-size;
  }
  .mavi-rail-col {
    max-width: 42cqi;
    min-height: 0;
  }
  .mavi-changes-col {
    max-width: 52cqi;
    min-height: 0;
    border-left: 1px solid var(--gp-edge-soft);
  }
</style>
