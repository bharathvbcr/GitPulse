<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import { onMount, tick, untrack } from "svelte";
  import { toastStore } from "../../stores/toastStore";
  import { MAX_MAVI_PANES, maviStore } from "../../mavi/store.svelte";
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
  import MaviRail from "./MaviRail.svelte";
  import MaviPane, { type EndRequest } from "./MaviPane.svelte";
  import MaviChanges from "./MaviChanges.svelte";
  import MaviMcpDrawer from "./MaviMcpDrawer.svelte";
  import MaviRemoteFilePreview from "./MaviRemoteFilePreview.svelte";
  import MaviCustomizePopover from "./MaviCustomizePopover.svelte";
  import MaviEndSessionDialog from "./MaviEndSessionDialog.svelte";
  import MaviDelegateForm, { type DelegateFormRequest } from "./MaviDelegateForm.svelte";
  import MaviContinueDialog from "./MaviContinueDialog.svelte";
  import { canRestartAgent, openShellHere, restartAgent } from "../../mavi/handoff";
  import { canResumeConversation } from "../../mavi/providers";
  import type { RemoteFileTarget } from "../../mavi/composerTriggers";
  import { backendOf } from "../../mavi/threads";
  import { acpLaunchers } from "../../mavi/launchers.svelte";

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
  let mcpOpen = $state(false);
  let customizeOpen = $state(false);
  let focusPath = $state<string | null>(null);
  let focusTurn = $state<number | null>(null);
  let initError = $state<string | null>(null);
  let endDialogOpen = $state(false);
  let endDialogTarget = $state<EndRequest | null>(null);
  let delegateOpen = $state(false);
  let delegateRequest = $state<DelegateFormRequest | null>(null);
  let continueOpen = $state(false);
  let continueTarget = $state<{ key: string; paneId: string } | null>(null);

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

  onMount(() => {
    // Threads are named by their agent, and a custom one's name is in the config.
    void acpLaunchers.load();
    maviStore.initMetadata().catch((e) => (initError = e instanceof Error ? e.message : String(e)));
    // The threads in the panes count as seen only while this view is on
    // screen: the window visible, and not covered by an expanded terminal
    // dock (which keeps the view mounted but inert underneath it).
    const covered = () => !!viewEl?.closest("[inert]");
    const visible = () => {
      const isVisible = document.visibilityState === "visible";
      maviStore.setViewing(isVisible && !covered());
      if (isVisible) maviStore.reconnectDisconnected();
    };
    const onOnline = () => maviStore.reconnectDisconnected();
    visible();
    document.addEventListener("visibilitychange", visible);
    window.addEventListener("online", onOnline);
    const pane = viewEl?.closest(".gp-view");
    const watch = typeof MutationObserver === "undefined" || !pane ? null : new MutationObserver(visible);
    if (pane) watch?.observe(pane, { attributes: true, attributeFilter: ["inert"] });
    return () => {
      document.removeEventListener("visibilitychange", visible);
      window.removeEventListener("online", onOnline);
      watch?.disconnect();
      maviStore.setViewing(false);
    };
  });

  /** Pane components by pane id, for the requests the page routes to the focused one. */
  const paneRefs: Record<string, ReturnType<typeof MaviPane> | undefined> = {};
  /** Panes currently showing the new-thread form, so the changes column steps aside for it. */
  let composingPanes = $state<Record<string, boolean>>({});

  // "New Mavi thread" from the palette, the dock, Explorer, or `&` handoff:
  // the new-thread form opens in the focused pane.
  $effect(() => {
    const request = maviStore.composeRequest;
    if (!request) return;
    const target = paneRefs[maviStore.focusedPaneId];
    if (!target) return;
    untrack(() => {
      maviStore.takeCompose(request.id);
      target.compose(request);
    });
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

  /** A thread the message search found, at the words it was found by. */
  async function openHit(key: string, query: string) {
    maviStore.pendingFind = null;
    await open(key);
    if (maviStore.openKey === key) maviStore.pendingFind = { key, query };
  }

  async function openInSplit(key: string | null = null) {
    const id = await maviStore.split(key);
    if (id === null) {
      toastStore.info(`Close a pane first: Manvi shows at most ${MAX_MAVI_PANES} conversations side by side.`);
      return;
    }
    focusPath = null;
    focusTurn = null;
    paneRefs[id]?.resetView();
  }

  /**
   * Shows a delegated thread beside its parent. One that needs an answer is
   * shown even when every pane is taken, in place of the parent: the request
   * is answered there and nowhere else.
   */
  async function openChild(paneId: string, key: string, toRequest: boolean) {
    maviStore.focusPane(paneId);
    let id = await maviStore.split(key);
    if (id === null) {
      if (!toRequest) {
        toastStore.info(`Close a pane first: Manvi shows at most ${MAX_MAVI_PANES} conversations side by side.`);
        return;
      }
      await maviStore.open(key, paneId);
      id = paneId;
    }
    await tick();
    paneRefs[id]?.resetView();
    if (!toRequest) return;
    await tick();
    paneRefs[id]?.reviewApproval();
  }

  /** From a child to the thread that delegated it: where it is shown, else in the child's pane. */
  async function openThread(paneId: string, key: string) {
    await maviStore.open(key, paneId);
    await tick();
    paneRefs[maviStore.focusedPaneId]?.resetView();
  }

  function closePane(paneId: string) {
    maviStore.closePane(paneId);
    delete composingPanes[paneId];
  }

  let record = $derived(maviStore.openKey ? maviStore.record(maviStore.openKey) : undefined);
  let summary = $derived(record ? maviStore.summaryOf(record) : null);
  let thread = $derived(record ? maviStore.timelines[record.key] : undefined);
  let root = $derived(record?.target.kind === "local" ? record.target.root : null);
  let running = $derived(!!summary && summary.phase !== "ended");
  let remoteTarget = $derived<RemoteFileTarget | null>(
    record?.target.kind === "ssh"
      ? { host: record.target.host, dir: record.target.dir, runnerId: record.target.runner_id ?? null }
      : null,
  );
  /** The file of the thread's ssh host shown beside it. */
  let previewPath = $state<string | null>(null);
  $effect(() => {
    // It belongs to the thread it was opened from.
    void record?.key;
    previewPath = null;
  });
  let hasChanges = $derived(thread ? hasAnyChange(thread) : false);
  let endRecord = $derived(endDialogTarget ? maviStore.record(endDialogTarget.key) : undefined);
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
      if (!hiddenByReader && !mcpOpen && maviPrefs.autoOpenChanges) changesOpen = true;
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
  });

  function hideChanges() {
    hiddenByReader = true;
    changesOpen = false;
  }

  function openChanges() {
    mcpOpen = false;
    changesOpen = true;
  }

  function toggleChanges() {
    if (changesOpen) hideChanges();
    else openChanges();
  }

  function openMcp() {
    changesOpen = false;
    mcpOpen = true;
  }

  function toggleMcp() {
    if (mcpOpen) mcpOpen = false;
    else openMcp();
  }

  function hideMcp() {
    mcpOpen = false;
  }

  let restartCheck = $derived(record ? canRestartAgent(record) : null);

  async function openShellForFocused() {
    if (!record) return;
    const result = await openShellHere(record.key);
    if (!result.ok) toastStore.warning(result.reason);
  }

  $effect(() => writeFlag(RAIL_KEY, railOpen));
  $effect(() => writeFlag(CHANGES_KEY, changesOpen));

  function showFile(path: string) {
    focusPath = path;
    openChanges();
  }

  function showTurn(turn: number) {
    focusTurn = turn;
    focusPath = null;
    openChanges();
  }

  async function confirmEndSession(
    key: string,
    opts: { summarize: boolean; engine: MaviSummaryEngine; model: string },
  ) {
    try {
      await maviStore.stop(key);
    } catch (e) {
      toastStore.warning(`Couldn't end the agent: ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    if (opts.summarize) {
      void maviStore.summarize(key, { engine: opts.engine, model: opts.model });
    }
  }
</script>

<div
  class="mavi-view flex-1 flex min-h-0"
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
      <MaviRail onNew={startFreshThread} onOpen={open} onOpenSplit={openInSplit} onOpenHit={openHit} />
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
    {#if initError}
      <p class="gp-notice gp-notice-error text-meta" role="alert">Manvi couldn't reach its host: {initError}</p>
    {/if}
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
          {mcpOpen}
          headerExtra={index === maviStore.panes.length - 1 ? customize : undefined}
          onFocus={() => maviStore.focusPane(pane.id)}
          onToggleRail={() => (railOpen = !railOpen)}
          onSplit={() => {
            maviStore.focusPane(pane.id);
            void openInSplit(null);
          }}
          onClose={() => closePane(pane.id)}
          onShowChanges={openChanges}
          onToggleChanges={toggleChanges}
          onOpenMcp={openMcp}
          onToggleMcp={toggleMcp}
          onShowFile={showFile}
          onShowTurn={showTurn}
          onOpenCustomize={() => (customizeOpen = true)}
          onRequestEnd={(target) => {
            endDialogTarget = target;
            endDialogOpen = true;
          }}
          onOpenChild={(key, toRequest) => void openChild(pane.id, key, toRequest)}
          onOpenThread={(key) => void openThread(pane.id, key)}
          onDelegate={(request) => {
            delegateRequest = request;
            delegateOpen = true;
          }}
          onContinueWith={(key) => {
            continueTarget = { key, paneId: pane.id };
            continueOpen = true;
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

  {#if mcpOpen && record && thread && !focusedComposing}
    <div class="mavi-changes-col relative shrink-0" style:width="{maviPrefs.changesWidth}px">
      <!-- Justified: WAI-ARIA window-splitter pattern — a focusable `separator` with aria-valuenow/min/max is interactive by spec, though the linter treats every `separator` as non-interactive. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize MCP panel"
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
        <MaviMcpDrawer
          {thread}
          {record}
          sessionId={record.sessionId}
          {running}
          onClose={hideMcp}
          onOpenShell={record.target.kind === "local" ? () => void openShellForFocused() : undefined}
          onRestart={() => restartAgent(record.key)}
          restartBlocked={restartCheck && !restartCheck.ok ? restartCheck.reason : null}
        />
      {/key}
    </div>
  {:else if changesOpen && record && thread && !focusedComposing}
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
          onPreviewRemote={remoteTarget ? (path) => (previewPath = path) : undefined}
          threadKey={record.key}
          sessionId={record.sessionId}
          bind:focus={focusPath}
          bind:turn={focusTurn}
          onHide={hideChanges}
        />
      {/key}
    </div>
  {/if}


  {#if remoteTarget && previewPath !== null}
    <MaviRemoteFilePreview
      target={remoteTarget}
      path={previewPath}
      sessionId={record?.sessionId ?? null}
      onclose={() => (previewPath = null)}
    />
  {/if}
  <MaviEndSessionDialog
    bind:open={endDialogOpen}
    title={endDialogTarget?.title ?? ""}
    working={endDialogTarget?.working ?? false}
    hasActivity={endDialogTarget?.hasActivity ?? false}
    delegated={endDialogTarget ? maviStore.unfinishedDelegations(endDialogTarget.key).length : 0}
    delegatedUnknown={!!endDialogTarget && maviStore.delegationsUnknown(endDialogTarget.key)}
    canResume={endRecord ? canResumeConversation(backendOf(endRecord), maviStore.summaryOf(endRecord)?.capabilities ?? endRecord.capabilities) : true}
    onConfirm={(opts) => {
      const target = endDialogTarget;
      endDialogTarget = null;
      if (target) void confirmEndSession(target.key, opts);
    }}
    onclose={() => {
      endDialogTarget = null;
    }}
  />
  <MaviDelegateForm
    bind:open={delegateOpen}
    request={delegateRequest}
    onDone={(request) => {
      const pane = maviStore.paneShowing(request.parentKey);
      if (pane && !request.reviewOf) paneRefs[pane.id]?.taskDelegated(request.task);
    }}
  />
  <MaviContinueDialog
    bind:open={continueOpen}
    threadKey={continueTarget?.key ?? null}
    paneId={continueTarget?.paneId}
    onDone={() => {
      if (continueTarget) paneRefs[continueTarget.paneId]?.resetView();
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
