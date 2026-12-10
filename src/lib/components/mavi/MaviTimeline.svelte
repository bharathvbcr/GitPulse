<script lang="ts">
  /**
   * The conversation. Follows new output while the reader is at the bottom,
   * and lets go the moment they scroll up or drag the scrollbar: streaming
   * text must never drag a reader away from what they are reading. A "Latest"
   * pill brings them back. A smooth jump to the latest line is not mistaken
   * for the reader scrolling up while it is under way.
   *
   * Assistant prose streams as plain text and is rendered as Markdown once
   * its block is complete: rendering crosses IPC, and doing it per delta
   * would re-parse the whole message on every token.
   */
  import { onDestroy, tick, untrack } from "svelte";
  import {
    ArrowDown,
    ArrowRight,
    Brain,
    ChevronDown,
    ChevronRight,
    ChevronUp,
    CircleCheck,
    CircleStop,
    CircleX,
    Info,
    LoaderCircle,
    Search,
    TriangleAlert,
    X,
  } from "@lucide/svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import VirtualList from "../VirtualList.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviToolGroup from "./MaviToolGroup.svelte";
  import MaviApproval from "./MaviApproval.svelte";
  import MaviSessionSummary from "./MaviSessionSummary.svelte";
  import MaviQuestion from "./MaviQuestion.svelte";
  import { ASK_TOOL, encodeAnswers, parseQuestions } from "../../mavi/questions";
  import { openApprovals } from "../../mavi/reduce";
  import { formatCompactTokens } from "../../mavi/telemetry";
  import { findMatchingRows, stepMatchIndex } from "../../mavi/find";
  import { toRows, type Row } from "../../mavi/rows";
  import { sharedContextLabel, splitSharedContext } from "../../mavi/sharedContext";
  import { allTurnTotals } from "../../mavi/changes";
  import { formatUsd } from "../../insights/spendHud";
  import { elapsed } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import {
    JUMP_TIMEOUT_MS,
    createScrollPinState,
    markProgrammaticScroll,
    onJumpTimeout,
    onPointerEnd as reducePointerEnd,
    onScroll as reduceScroll,
    onScrollEnd as reduceScrollEnd,
    onUserIntent as reduceUserIntent,
    setAutoScroll,
    shouldAutoScrollOnResize,
    shouldShowLatestPill,
    startJump,
    syncMetrics,
    type ScrollMetrics,
  } from "../../mavi/scrollPin";
  import { LAYERS } from "../../ui/layers";
  import type { MaviModeId } from "../../mavi/client";
  import type { MaviHistoryStatus, ThreadState, ThreadWorkSummary, TurnEndItem } from "../../mavi/types";

  let {
    thread,
    root,
    working,
    paneFocused = true,
    mode = null,
    remote = false,
    readOnly = false,
    historyStatus = null,
    autoScroll = true,
    showThinking = true,
    expandTools = false,
    showTurnMeta = true,
    textSize = "md",
    messageStyle = "bubbles",
    workSummary = null,
    summarizing = false,
    summaryError = null,
    onAnswer,
    onSwitchMode,
    onShowTurn,
    onOpenFile,
    onOpenAttachment,
    onRegenerateSummary,
    onDismissSummary,
  }: {
    thread: ThreadState;
    root: string | null;
    working: boolean;
    paneFocused?: boolean;
    mode?: MaviModeId | string | null;
    remote?: boolean;
    readOnly?: boolean;
    historyStatus?: { status: MaviHistoryStatus; reason: string | null } | null;
    autoScroll?: boolean;
    showThinking?: boolean;
    expandTools?: boolean;
    showTurnMeta?: boolean;
    textSize?: "sm" | "md" | "lg";
    messageStyle?: "bubbles" | "editorial";
    workSummary?: ThreadWorkSummary | null;
    summarizing?: boolean;
    summaryError?: string | null;
    onAnswer: (requestId: string, decision: "allow" | "deny", message?: string) => Promise<void>;
    onSwitchMode?: (mode: MaviModeId) => Promise<void>;
    onShowTurn: (turn: number) => void;
    onOpenFile: (path: string) => void;
    onOpenAttachment?: (relPath: string) => void;
    onRegenerateSummary?: () => void;
    onDismissSummary?: () => void;
  } = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let listRef: VirtualList<Row> | undefined = $state();
  let findInputEl: HTMLInputElement | undefined = $state();
  let pin = $state(createScrollPinState({ autoScroll: untrack(() => autoScroll) }));
  let openThinking = $state<Record<string, boolean>>({});
  let expandedToolGroups = $state<Record<string, boolean>>({});
  let openToolCalls = $state<Record<string, string | null>>({});
  let findOpen = $state(false);
  let findQuery = $state("");
  let activeMatchIdx = $state(-1);

  let rows = $derived(toRows(thread.items, root));
  let openRequests = $derived(openApprovals(thread));
  let visibleRows = $derived(
    showThinking ? rows : rows.filter((r) => !(r.kind === "item" && r.item.kind === "thinking"))
  );
  let findResult = $derived(
    findOpen && findQuery.trim()
      ? findMatchingRows(visibleRows, findQuery, root)
      : { rowKeys: [] as readonly string[], totalMatches: 0, countsByKey: new Map<string, number>() },
  );
  let matchedKeys = $derived(new Set(findResult.rowKeys));
  let activeMatchKey = $derived(
    activeMatchIdx >= 0 && activeMatchIdx < findResult.rowKeys.length ? findResult.rowKeys[activeMatchIdx]! : null,
  );
  let emptyReadOnlyNotice = $derived.by(() => {
    if (historyStatus?.reason) return historyStatus.reason;
    if (historyStatus?.status === "elsewhere") return "This thread's saved transcript belongs to another directory.";
    if (historyStatus?.status === "unavailable") return "Couldn't load the saved transcript for this stopped thread.";
    return "No saved transcript was found on disk for this stopped thread.";
  });

  export function openFind() {
    findOpen = true;
    void tick().then(() => {
      findInputEl?.focus();
      findInputEl?.select();
    });
  }

  function closeFind() {
    findOpen = false;
    findQuery = "";
    activeMatchIdx = -1;
  }

  /** Scrolls the virtualized timeline to a matching row, mounted or not. */
  function scrollToRowKey(key: string | null) {
    if (!key || !listRef) return;
    const index = visibleRows.findIndex((r) => r.key === key);
    if (index < 0) return;
    // Unpin auto-scroll so navigating to an earlier match stays put.
    const now = performance.now();
    pin = reduceUserIntent(pin, { kind: "key", key: "PageUp" }, now);
    listRef.scrollToIndex(index, { align: "center", behavior: "smooth" });
  }

  function stepFind(delta: 1 | -1) {
    const next = stepMatchIndex(activeMatchIdx, findResult.rowKeys.length, delta);
    activeMatchIdx = next;
    void tick().then(() => scrollToRowKey(findResult.rowKeys[next] ?? null));
  }

  function onFindKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeFind();
    } else if (event.key === "Enter") {
      event.preventDefault();
      stepFind(event.shiftKey ? -1 : 1);
    }
  }

  let prevFindQuery = "";
  $effect(() => {
    const q = findQuery;
    const count = findResult.rowKeys.length;
    if (q !== prevFindQuery) {
      prevFindQuery = q;
      activeMatchIdx = count > 0 ? 0 : -1;
      if (count > 0) void tick().then(() => scrollToRowKey(findResult.rowKeys[0] ?? null));
    } else if (count === 0) {
      activeMatchIdx = -1;
    } else if (activeMatchIdx >= count) {
      activeMatchIdx = count - 1;
    }
  });
  /** Every turn's footer totals, in one pass. */
  let totals = $derived(allTurnTotals(thread, root));
  let showLatestPill = $derived(shouldShowLatestPill(pin));
  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");
  let showWorkingChip = $derived(working && thread.items[thread.items.length - 1]?.kind !== "tool");
  let workingSince = $derived.by(() => {
    if (!working) return null;
    for (let i = thread.items.length - 1; i >= 0; i--) {
      const item = thread.items[i]!;
      if (item.kind === "turn_end") return null;
      if (item.kind === "user") return item.at;
    }
    return null;
  });
  let workingNow = $state(Date.now());
  let workingElapsed = $derived(workingSince !== null ? elapsed(workingSince, workingNow) : "");

  $effect(() => {
    if (!showWorkingChip || workingSince === null) return;
    workingNow = Date.now();
    return createAdaptiveTimer(() => {
      workingNow = Date.now();
    }, 1000);
  });

  /** Changes whenever the visible tail grows: a new row, more streamed text, or session summary state. */
  let tailKey = $derived.by(() => {
    const last = thread.items[thread.items.length - 1];
    const size = last && (last.kind === "assistant" || last.kind === "thinking") ? last.text.length : 0;
    return `${thread.items.length}:${size}:${working}:${summarizing}:${workSummary?.createdAt ?? 0}:${workSummary?.text.length ?? 0}:${summaryError ?? ""}`;
  });

  let prevTailKey = "";
  let lastTailGrowthAt = 0;
  let initialSettlingUntil = untrack(() => autoScroll) ? performance.now() + 1200 : 0;
  let prevAutoScroll = untrack(() => autoScroll);
  let jumpTimer: ReturnType<typeof setTimeout> | undefined;
  let metricsFrame: number | null = null;
  let pendingScrollToBottom = false;
  let jumpResnapped = false;

  function estimateRowHeight(row: Row | undefined): number {
    if (!row) return 48;
    if (row.kind === "tools") {
      const expanded = expandedToolGroups[row.key] ?? expandTools;
      if (expanded) return 44 + Math.min(480, row.tools.length * 28);
      return 36 + (row.editedFiles.length > 0 ? 28 : 0);
    }
    if (row.kind === "approval") return 160;
    if (row.kind === "question") return 140;
    switch (row.item.kind) {
      case "user":
        return 64 + Math.min(240, Math.ceil(row.item.text.length / 80) * 20);
      case "assistant":
        return 44 + Math.min(480, Math.ceil(row.item.text.length / 90) * 20);
      case "thinking":
        return openThinking[row.item.id] ? 160 : 32;
      case "notice":
        return 48;
      case "turn_end":
        return 40 + (row.item.summary?.needsAction ? 40 : 0);
    }
  }

  function clearJumpTimer() {
    if (jumpTimer !== undefined) {
      clearTimeout(jumpTimer);
      jumpTimer = undefined;
    }
  }

  function cancelMetricsFrame() {
    if (metricsFrame !== null) {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(metricsFrame);
      metricsFrame = null;
    }
    pendingScrollToBottom = false;
  }

  function scheduleJumpTimer(delayMs: number) {
    clearJumpTimer();
    jumpTimer = setTimeout(() => {
      jumpTimer = undefined;
      pin = onJumpTimeout(pin, scroller ? readMetrics(scroller) : null, performance.now(), autoScroll);
    }, Math.max(16, delayMs));
  }

  onDestroy(() => {
    clearJumpTimer();
    cancelMetricsFrame();
  });

  function readMetrics(el: HTMLElement): ScrollMetrics {
    return {
      scrollTop: el.scrollTop,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
    };
  }

  function onScroll() {
    if (!scroller) return;
    const now = performance.now();
    pin = reduceScroll(pin, readMetrics(scroller), now, autoScroll);
    if (!pin.pinned) initialSettlingUntil = 0;
    if (pin.jumping) {
      scheduleJumpTimer(pin.jumpExpiresAt - now);
    } else {
      clearJumpTimer();
    }
  }

  function onScrollEnd() {
    if (!scroller) return;
    const wasJumping = pin.jumping;
    const metrics = readMetrics(scroller);
    pin = reduceScrollEnd(pin, metrics, autoScroll);
    clearJumpTimer();
    // During a smooth jump to the bottom of a long virtualized timeline, newly
    // mounted tail rows may measure taller than estimated; re-snap once so the
    // viewport lands at the true tail without unpinning.
    if (wasJumping && !jumpResnapped) {
      const targetTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
      if (targetTop - scroller.scrollTop > 1) {
        jumpResnapped = true;
        const now = performance.now();
        const snappedMetrics: ScrollMetrics = {
          scrollTop: targetTop,
          scrollHeight: scroller.scrollHeight,
          clientHeight: scroller.clientHeight,
        };
        pin = reduceScrollEnd(startJump(pin, now), snappedMetrics, autoScroll);
        pin = markProgrammaticScroll(pin, targetTop, now, snappedMetrics);
        scroller.scrollTop = targetTop;
      }
    }
    if (!pin.pinned) initialSettlingUntil = 0;
  }

  function onUserIntent(event: WheelEvent | KeyboardEvent | PointerEvent | TouchEvent) {
    const now = performance.now();
    initialSettlingUntil = 0;
    if (event instanceof WheelEvent) {
      pin = reduceUserIntent(pin, { kind: "wheel", deltaY: event.deltaY }, now);
    } else if (event instanceof KeyboardEvent) {
      pin = reduceUserIntent(pin, { kind: "key", key: event.key }, now);
    } else if (typeof TouchEvent !== "undefined" && event instanceof TouchEvent) {
      pin = reduceUserIntent(pin, { kind: "touch" }, now);
    } else {
      pin = reduceUserIntent(pin, { kind: "pointer" }, now);
    }
    if (!pin.jumping) clearJumpTimer();
  }

  function onPointerRelease() {
    if (!pin.pointerActive) return;
    pin = reducePointerEnd(pin, scroller ? readMetrics(scroller) : null, performance.now(), autoScroll);
  }

  function flushMetricsFrame() {
    metricsFrame = null;
    const wantBottom = pendingScrollToBottom;
    pendingScrollToBottom = false;
    if (!scroller) return;
    const metrics = readMetrics(scroller);
    // Re-check inside the frame: user may have scrolled up, grabbed the scrollbar, or disabled autoScroll.
    if (!wantBottom || !pin.pinned || !autoScroll || pin.pointerActive || pin.jumping) {
      pin = syncMetrics(pin, metrics, autoScroll);
      return;
    }
    const targetTop = Math.max(0, metrics.scrollHeight - metrics.clientHeight);
    if (Math.abs(metrics.scrollTop - targetTop) <= 1) {
      pin = syncMetrics(pin, metrics, autoScroll);
      return;
    }
    pin = markProgrammaticScroll(pin, targetTop, performance.now(), metrics);
    scroller.scrollTop = targetTop;
  }

  /**
   * Coalesces `toBottom`, `tailKey`, and `handleLaneResize` metric reads into
   * at most one layout read (`readMetrics`) per animation frame.
   */
  function scheduleMetrics(scrollToBottom: boolean) {
    if (scrollToBottom) pendingScrollToBottom = true;
    if (metricsFrame !== null) return;
    if (typeof requestAnimationFrame === "function") {
      metricsFrame = requestAnimationFrame(flushMetricsFrame);
    } else {
      void tick().then(flushMetricsFrame);
    }
  }

  function toBottom() {
    scheduleMetrics(true);
  }

  $effect(() => {
    const nextAutoScroll = autoScroll;
    if (nextAutoScroll === prevAutoScroll) return;
    prevAutoScroll = nextAutoScroll;
    untrack(() => {
      pin = setAutoScroll(pin, nextAutoScroll, scroller ? readMetrics(scroller) : undefined);
      if (nextAutoScroll && pin.pinned && !pin.pointerActive) toBottom();
    });
  });

  $effect(() => {
    const nextKey = tailKey;
    const shouldFollow = autoScroll;
    if (nextKey === prevTailKey) return;
    prevTailKey = nextKey;
    lastTailGrowthAt = performance.now();
    untrack(() => {
      scheduleMetrics(shouldFollow && pin.pinned && !pin.pointerActive && !pin.jumping);
    });
  });

  // Content also grows after it is added (Markdown renders asynchronously, or
  // virtualized rows measure taller than estimated): follow only while pinned,
  // not dragging, autoScroll is enabled, and the agent is working or the tail
  // just grew (never when expanding an old block).
  function handleLaneResize() {
    if (!scroller) return;
    const now = performance.now();
    if (!pin.pinned) initialSettlingUntil = 0;
    const tailRecentlyGrew = now - lastTailGrowthAt < 300 || now < initialSettlingUntil;
    scheduleMetrics(shouldAutoScrollOnResize(pin, autoScroll, working, tailRecentlyGrew));
  }

  /**
   * Scrolls the virtualized timeline to an open approval/question request (even
   * if currently unmounted), waits for Svelte to mount it, and focuses the card.
   */
  export async function scrollToApproval(requestId: string): Promise<boolean> {
    const index = visibleRows.findIndex(
      (r) => (r.kind === "approval" || r.kind === "question") && r.tool.approval?.requestId === requestId
    );
    if (index < 0 || !listRef) return false;
    listRef.scrollToIndex(index, { align: "center", behavior: "auto" });
    await tick();
    const escaped = typeof CSS !== "undefined" && typeof CSS.escape === "function"
      ? CSS.escape(requestId)
      : requestId.replace(/["\\]/g, "\\$&");
    const target =
      scroller?.querySelector<HTMLElement>(`.mavi-approval[data-request="${escaped}"]`) ??
      scroller?.querySelector<HTMLElement>(`[data-request="${escaped}"]`);
    if (!target) return false;
    target.scrollIntoView({ block: "center", behavior: "smooth" });
    target.focus({ preventScroll: true });
    return true;
  }

  /**
   * The one thing a screen reader hears unprompted: the thread's state when it
   * changes (working, waiting for an answer, done), never each tool or token,
   * which the visible activity lines show.
   */
  let announcement = $derived.by(() => {
    if (thread.items.some((i) => i.kind === "tool" && i.approval?.state === "open")) return "The agent is waiting for your answer.";
    if (working) return "The agent is working.";
    if (thread.ended) return "The agent ended.";
    return thread.turn > 0 ? "The agent finished the turn." : "";
  });

  function jump() {
    if (!scroller) return;
    const now = performance.now();
    jumpResnapped = false;
    pin = startJump(pin, now);
    scheduleJumpTimer(JUMP_TIMEOUT_MS);
    const targetTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
    scroller.scrollTo({ top: targetTop, behavior: "smooth" });
  }

  function firstThoughtLine(text: string): string {
    return text.split("\n").map((line) => line.trim()).find(Boolean) ?? "";
  }

  function formatDuration(ms: number | null): string {
    if (ms === null) return "";
    if (ms < 1000) return `${ms} ms`;
    const s = Math.round(ms / 1000);
    return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`;
  }

  function endLabel(end: TurnEndItem): string {
    if (end.interrupted) return "Stopped";
    // From the transcript: it finished, but when and at what cost is not recorded per turn.
    if (end.history) return "Earlier turn";
    if (!end.ok) return end.subtype === "error_max_turns" ? "Hit the turn limit" : "Ended with an error";
    return end.summary?.category === "review_ready" ? "Ready for review" : end.summary?.category === "blocked" ? "Blocked" : "Done";
  }
</script>

<svelte:window onpointerup={onPointerRelease} onpointercancel={onPointerRelease} ontouchend={onPointerRelease} />

<div class="mavi-timeline-wrap relative flex-1 min-h-0">
  {#if findOpen}
    <div
      class="mavi-find-bar gp-card shadow-float flex items-center gap-1.5"
      style:z-index={LAYERS.STICKY}
      role="search"
      aria-label="Find in conversation"
      data-testid="mavi-find-bar"
    >
      <Search size={12} class="text-textMuted shrink-0" aria-hidden="true" />
      <input
        bind:this={findInputEl}
        bind:value={findQuery}
        type="search"
        class="mavi-find-input text-xs text-textPrimary bg-transparent outline-none min-w-0 flex-1"
        placeholder="Find in conversation…"
        aria-label="Find in conversation"
        data-testid="mavi-find-input"
        onkeydown={onFindKeydown}
      />
      {#if findQuery.trim()}
        <span class="text-micro text-textMuted tabular-nums shrink-0" data-testid="mavi-find-count">
          {#if findResult.rowKeys.length > 0}
            {activeMatchIdx + 1} / {findResult.rowKeys.length} ({findResult.totalMatches})
          {:else}
            No matches
          {/if}
        </span>
      {/if}
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Previous match"
        title="Previous match (Shift+Enter)"
        disabled={findResult.rowKeys.length === 0}
        data-testid="mavi-find-prev"
        onclick={() => stepFind(-1)}
      >
        <ChevronUp size={13} aria-hidden="true" />
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Next match"
        title="Next match (Enter)"
        disabled={findResult.rowKeys.length === 0}
        data-testid="mavi-find-next"
        onclick={() => stepFind(1)}
      >
        <ChevronDown size={13} aria-hidden="true" />
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Close find"
        title="Close find (Esc)"
        data-testid="mavi-find-close"
        onclick={closeFind}
      >
        <X size={13} aria-hidden="true" />
      </button>
    </div>
  {/if}
  <VirtualList
    bind:this={listRef}
    bind:scroller
    items={visibleRows}
    key={(r) => r.key}
    {estimateRowHeight}
    overscan={8}
    anchorScroll={!pin.pinned}
    onContentResize={handleLaneResize}
    class="mavi-timeline h-full"
    contentClass="mavi-lane"
    scrollerStyle="overflow-anchor: {pin.pinned ? 'none' : 'auto'};"
    role="log"
    ariaLive="off"
    ariaLabel="Conversation"
    onscroll={onScroll}
    onscrollend={onScrollEnd}
    onwheel={onUserIntent}
    onkeydown={onUserIntent}
    onpointerdown={onUserIntent}
    ontouchstart={onUserIntent}
  >
    {#snippet row(row)}
      {#if row}
        <div
          class="mavi-row-shell"
          data-row-key={row.key}
          class:mavi-row-match={matchedKeys.has(row.key)}
          class:mavi-row-match-active={activeMatchKey === row.key}
        >
        {#if row.kind === "tools"}
          <div class="mavi-row">
            <MaviToolGroup
              tools={row.tools}
              summary={row.summary}
              failed={row.failed}
              running={row.running}
              editedFiles={row.editedFiles}
              {root}
              activity={row.running ? thread.activity : null}
              defaultExpanded={expandTools}
              expanded={expandedToolGroups[row.key] ?? expandTools}
              onToggleExpanded={(next) => (expandedToolGroups[row.key] = next)}
              openCall={openToolCalls[row.key] ?? null}
              onToggleCall={(callId) => (openToolCalls[row.key] = callId)}
              {onOpenFile}
            />
          </div>
        {:else if row.kind === "approval"}
          {@const queueIndex = openRequests.findIndex((item) => item.approval?.requestId === row.tool.approval?.requestId)}
          {@const queuePosition = queueIndex >= 0 ? queueIndex + 1 : 1}
          {@const queueTotal = Math.max(openRequests.length, 1)}
          <div class="mavi-row">
            {#if row.tool.name === ASK_TOOL && parseQuestions(row.tool.input)}
              <MaviQuestion
                tool={row.tool}
                {paneFocused}
                {queuePosition}
                {queueTotal}
                onSubmit={(answers) => onAnswer(row.tool.approval!.requestId, "allow", encodeAnswers(answers))}
                onDecline={() => onAnswer(row.tool.approval!.requestId, "deny")}
              />
            {:else}
              <MaviApproval
                tool={row.tool}
                {root}
                {paneFocused}
                {queuePosition}
                {queueTotal}
                mode={mode ?? thread.permissionMode}
                {remote}
                bypass={thread.permissionMode === "bypassPermissions" || thread.permissionMode === "bypass"}
                onAnswer={(decision, message) => onAnswer(row.tool.approval!.requestId, decision, message)}
                {onOpenFile}
                {onSwitchMode}
              />
            {/if}
          </div>
        {:else if row.kind === "question"}
          <div class="mavi-row"><MaviQuestion tool={row.tool} /></div>
        {:else if row.item.kind === "user"}
          {@const parts = splitSharedContext(row.item.text)}
          {#snippet sharedFrom()}
            {#each parts.contexts as context, i (i)}
              <details class="mavi-user-shared text-meta">
                <summary class="cursor-pointer text-textMuted">Shared {sharedContextLabel(context.kind)} from “{context.fromTitle}”</summary>
                <div class="mavi-user-shared-body text-micro text-textMuted">
                  <MarkdownBody source={context.text} density="dense" class="text-micro text-textMuted select-text" />
                </div>
              </details>
            {/each}
          {/snippet}
          {#if messageStyle === "editorial"}
            <div class="mavi-row mavi-user-editorial flex flex-col gap-2 {textClass} text-textPrimary">
              {#if row.item.attachments?.length}
                <MaviAttachmentBar attachments={row.item.attachments} readonly {root} onOpenFile={onOpenAttachment ?? onOpenFile} />
              {/if}
              {@render sharedFrom()}
              {#if parts.body}
                <MarkdownBody source={parts.body} density="dense" class="{textClass} text-textPrimary select-text" />
              {/if}
            </div>
          {:else}
            <div class="mavi-row mavi-user-row">
              <div class="mavi-user flex flex-col gap-2 {textClass} text-textPrimary">
                {#if row.item.attachments?.length}
                  <MaviAttachmentBar attachments={row.item.attachments} readonly {root} onOpenFile={onOpenAttachment ?? onOpenFile} />
                {/if}
                {@render sharedFrom()}
                {#if parts.body}
                  <MarkdownBody source={parts.body} density="dense" class="{textClass} text-textPrimary select-text" />
                {/if}
              </div>
            </div>
          {/if}
        {:else if row.item.kind === "assistant"}
          {@const isStreaming = !row.item.final || !!row.item.streaming}
          <div class="mavi-row {textClass} text-textPrimary">
            <MarkdownBody
              source={row.item.text}
              streaming={isStreaming}
              class="{textClass} text-textPrimary select-text"
            />
            {#if isStreaming}
              <span class="mavi-caret animate-pulse" aria-hidden="true"></span>
            {/if}
          </div>
        {:else if row.item.kind === "thinking" && showThinking}
          {#if row.item.streaming}
            <div class="mavi-row flex items-center gap-1.5 text-meta text-textMuted">
              <Brain size={12} class="shrink-0" aria-hidden="true" />
              <span class="animate-pulse">Thinking…</span>
            </div>
          {:else if row.item.text.trim()}
            {@const thoughtOpen = !!openThinking[row.item.id]}
            <div class="mavi-row">
              <button
                type="button"
                class="mavi-thinking-head flex items-center gap-1.5 w-full text-left text-meta text-textMuted"
                aria-expanded={thoughtOpen}
                onclick={() => (openThinking[row.item.id] = !thoughtOpen)}
              >
                <ChevronRight size={12} class="mavi-chevron shrink-0 {thoughtOpen ? 'mavi-chevron-open' : ''}" aria-hidden="true" />
                <Brain size={12} class="shrink-0" aria-hidden="true" />
                <span class="truncate">{firstThoughtLine(row.item.text)}</span>
              </button>
              {#if thoughtOpen}
                <div class="mavi-thinking-body text-meta text-textMuted mt-1">
                  <MarkdownBody source={row.item.text} density="dense" class="text-meta text-textMuted select-text" />
                </div>
              {/if}
            </div>
          {/if}
        {:else if row.item.kind === "notice"}
          <div
            class="mavi-row gp-notice whitespace-pre-wrap"
            data-tone={row.item.tone === "error" ? "danger" : row.item.tone === "warn" ? "warn" : "info"}
            role={row.item.tone === "error" ? "alert" : "status"}
          >
            <span class="inline-flex items-start gap-1.5">
              {#if row.item.tone === "info"}<Info size={12} class="mt-0.5 shrink-0" aria-hidden="true" />{:else}<TriangleAlert size={12} class="mt-0.5 shrink-0" aria-hidden="true" />{/if}
              <span>{row.item.text}</span>
            </span>
          </div>
        {:else if row.item.kind === "turn_end"}
          {@const end = row.item}
          {@const turnTotal = totals.get(end.turn)}
          {@const files = thread.turnFiles[end.turn]}
          <div class="mavi-row mavi-turn-end flex flex-wrap items-center gap-2 text-meta text-textMuted">
            {#if end.interrupted}
              <CircleStop size={12} class="text-warn shrink-0" aria-hidden="true" />
            {:else if end.ok}
              <CircleCheck size={12} class="text-ok shrink-0" aria-hidden="true" />
            {:else}
              <CircleX size={12} class="text-danger shrink-0" aria-hidden="true" />
            {/if}
            <span class="font-medium text-textPrimary">{endLabel(end)}</span>
            {#if showTurnMeta && end.durationMs !== null}<span>· {formatDuration(end.durationMs)}</span>{/if}
            {#if showTurnMeta && end.costUsd !== null && end.costUsd > 0}<span>· {formatUsd(end.costUsd)}</span>{/if}
            {#if showTurnMeta && (end.inputTokens || end.outputTokens)}
              <span data-testid="mavi-turn-tokens">
                · {end.inputTokens ? `${formatCompactTokens(end.inputTokens)} in` : ""}{end.inputTokens && end.outputTokens ? " / " : ""}{end.outputTokens ? `${formatCompactTokens(end.outputTokens)} out` : ""}
              </span>
            {/if}
            {#if turnTotal && turnTotal.files > 0}
              <button class="gp-chip" data-tone="accent" onclick={() => onShowTurn(end.turn)} title="Review what this turn changed">
                {turnTotal.files} {turnTotal.files === 1 ? "file" : "files"}
                {#if turnTotal.added > 0}<span class="text-ok">+{turnTotal.added}</span>{/if}
                {#if turnTotal.removed > 0}<span class="text-danger">−{turnTotal.removed}</span>{/if}
              </button>
            {:else if files && !files.available}
              <span>· changes outside edit tools not tracked</span>
            {/if}
            {#if end.summary?.needsAction}
              <div class="mavi-next w-full flex items-start gap-1.5 text-meta">
                <ArrowRight size={12} class="text-accent shrink-0 mt-0.5" aria-hidden="true" />
                <span class="text-textPrimary"><span class="font-medium text-accent">Next:</span> {end.summary.needsAction}</span>
              </div>
            {/if}
          </div>
        {/if}
        </div>
      {/if}
    {/snippet}

    {#snippet footer()}
      {#if visibleRows.length === 0}
        {#if readOnly}
          <div class="mavi-row gp-notice text-center" data-tone="info" role="status" data-testid="mavi-empty-readonly">
            <span class="inline-flex items-center justify-center gap-1.5">
              <Info size={12} class="shrink-0" aria-hidden="true" />
              <span>{emptyReadOnlyNotice}</span>
            </span>
          </div>
        {:else}
          <p class="text-xs text-textMuted py-8 text-center">The conversation starts with your first message.</p>
        {/if}
      {/if}
      {#if showWorkingChip}
        <div class="mavi-row">
          <span class="gp-chip" data-tone="accent" role="status">
            <LoaderCircle size={11} class="shrink-0 animate-spin" aria-hidden="true" />
            <span class="truncate">{thread.activity ?? "Working…"}</span>
            {#if workingElapsed}
              <span class="shrink-0 tabular-nums text-textMuted">{workingElapsed}</span>
            {/if}
          </span>
        </div>
      {/if}
      {#if summarizing || summaryError || workSummary}
        <div class="mavi-row">
          <MaviSessionSummary
            summary={workSummary}
            loading={summarizing}
            error={summaryError}
            onRegenerate={() => onRegenerateSummary?.()}
            onDismiss={() => onDismissSummary?.()}
          />
        </div>
      {/if}
    {/snippet}
  </VirtualList>
  <div class="sr-only" aria-live="polite">{announcement}</div>
  {#if showLatestPill}
    <button
      class="mavi-latest gp-btn shadow-float"
      data-variant="secondary"
      style:z-index={LAYERS.STICKY}
      onclick={jump}
    >
      <ArrowDown size={12} aria-hidden="true" /> Latest
    </button>
  {/if}
</div>

<style>
  .mavi-timeline-wrap :global(.mavi-timeline) {
    overscroll-behavior-y: contain;
    scrollbar-gutter: stable;
  }
  .mavi-timeline-wrap :global(.mavi-lane) {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 16px 20px 40px;
  }
  .mavi-row {
    margin-top: var(--mavi-row-gap, 10px);
  }
  .mavi-user-row {
    display: flex;
    justify-content: flex-end;
    margin-top: var(--mavi-turn-gap, 24px);
  }
  .mavi-user {
    max-width: 85%;
    padding: var(--mavi-bubble-pad, 10px 14px);
    border-radius: var(--gp-r-lg);
    background: rgb(var(--c-surface) / 0.9);
    border: 1px solid var(--gp-edge);
  }
  .mavi-user-editorial {
    margin-top: var(--mavi-turn-gap, 24px);
    padding: var(--mavi-bubble-pad, 10px 14px);
    border-left: 2px solid rgb(var(--c-accent) / 0.65);
    border-radius: 0 var(--gp-r-md) var(--gp-r-md) 0;
    background: rgb(var(--c-surface) / 0.55);
  }
  .mavi-thinking-head {
    padding: 2px 6px;
    margin-left: -6px;
    border-radius: var(--gp-r-sm);
    transition: color var(--gp-dur-fast) var(--gp-ease-effect), background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-thinking-head:hover {
    color: rgb(var(--c-text));
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-thinking-head :global(.mavi-chevron) {
    transition: transform var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-thinking-head :global(.mavi-chevron-open) {
    transform: rotate(90deg);
  }
  .mavi-thinking-body {
    padding: 8px 12px;
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-surface) / 0.65);
    border: 1px solid var(--gp-edge-soft);
    max-height: 18rem;
    overflow-y: auto;
  }
  .mavi-turn-end {
    padding-bottom: 8px;
    border-bottom: 1px dashed var(--gp-edge-soft);
  }
  .mavi-next {
    padding: 6px 10px;
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-accent) / 0.08);
    border: 1px solid rgb(var(--c-accent) / 0.35);
  }
  .mavi-caret {
    display: inline-block;
    width: 0.45em;
    height: 1em;
    margin-left: 1px;
    vertical-align: text-bottom;
    background: rgb(var(--c-accent) / 0.65);
  }
  .mavi-latest {
    position: absolute;
    bottom: 12px;
    left: 50%;
    transform: translateX(-50%);
  }
  .mavi-user-shared summary {
    list-style-position: inside;
  }
  .mavi-user-shared-body {
    max-height: 14rem;
    overflow-y: auto;
    margin: 4px 0 0;
  }
  .mavi-find-bar {
    position: absolute;
    top: 10px;
    right: 16px;
    width: min(22rem, calc(100% - 32px));
    padding: 4px 6px 4px 10px;
    border-radius: var(--gp-r-md);
  }
  .mavi-find-input::-webkit-search-cancel-button {
    display: none;
  }
  .mavi-row-shell {
    border-radius: var(--gp-r-md);
    transition: background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-row-match {
    background: rgb(var(--c-accent) / 0.08);
    box-shadow: inset 2px 0 0 rgb(var(--c-accent) / 0.55);
  }
  .mavi-row-match-active {
    background: rgb(var(--c-accent) / 0.16);
    box-shadow: 0 0 0 1px rgb(var(--c-accent) / 0.65), inset 3px 0 0 rgb(var(--c-accent));
  }
</style>
