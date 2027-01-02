<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowRight from "@lucide/svelte/icons/arrow-right";
  import Brain from "@lucide/svelte/icons/brain";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import CircleCheck from "@lucide/svelte/icons/circle-check";
  import CircleStop from "@lucide/svelte/icons/circle-stop";
  import CircleX from "@lucide/svelte/icons/circle-x";
  import Info from "@lucide/svelte/icons/info";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import MarkdownBody from "../MarkdownBody.svelte";
  import PullRequestText from "../github/PullRequestText.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviDelegationResults from "./MaviDelegationResults.svelte";
  import MaviToolGroup from "./MaviToolGroup.svelte";
  import MaviApproval from "./MaviApproval.svelte";
  import MaviSessionSummary from "./MaviSessionSummary.svelte";
  import MaviQuestion from "./MaviQuestion.svelte";
  import { answerHandle } from "../../mavi/answerHandle";
  import { ASK_TOOL, encodeAnswers, parseQuestions } from "../../mavi/questions";
  import { findMatchingRows, stepMatchIndex } from "../../mavi/find";
  import { elapsed, turnWait } from "../../mavi/progress";
  import { toRows } from "../../mavi/rows";
  import { sharedContextLabel, splitSharedContext } from "../../mavi/sharedContext";
  import { allTurnTotals } from "../../mavi/changes";
  import {
    DEFAULT_OVERSCAN_PX,
    DEFAULT_VIEWPORT_HEIGHT_PX,
    VirtualTimelineIndex,
  } from "../../mavi/virtualTimeline";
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
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { LAYERS } from "../../ui/layers";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import Search from "@lucide/svelte/icons/search";
  import X from "@lucide/svelte/icons/x";
  import type { MaviApprovalDecision, MaviHistoryStatus, ThreadState, ThreadWorkSummary, TurnEndItem } from "../../mavi/types";

  let {
    thread,
    root,
    working,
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
    onShowTurn,
    onOpenFile,
    onOpenAttachment,
    onRegenerateSummary,
    onDismissSummary,
    focused = true,
  }: {
    thread: ThreadState;
    root: string | null;
    working: boolean;
    /** No agent is running: an empty thread says why instead of inviting a message. */
    readOnly?: boolean;
    /** How reading the saved transcript went, for a stopped thread. */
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
    onAnswer: (requestId: string, decision: MaviApprovalDecision, message?: string) => Promise<void>;
    onShowTurn: (turn: number) => void;
    onOpenFile: (path: string) => void;
    onOpenAttachment?: (relPath: string) => void;
    onRegenerateSummary?: () => void;
    onDismissSummary?: () => void;
    /** Whether this pane is the focused one. */
    focused?: boolean;
  } = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let lane: HTMLDivElement | undefined = $state();
  let findInputEl: HTMLInputElement | undefined = $state();
  let pin = $state(createScrollPinState({ autoScroll: untrack(() => autoScroll) }));
  let openThinking = $state<Record<string, boolean>>({});
  let findOpen = $state(false);
  let findQuery = $state("");
  let activeMatchIdx = $state(0);
  /** Ticks once a second while a turn runs and the page is visible. */
  let now = $state(Date.now());

  $effect(() => {
    if (!working) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let wait = $derived(turnWait(thread, now));

  let rows = $derived.by(() => {
    void thread.lastSeq;
    return toRows(thread.items, root);
  });

  const virtualIndex = new VirtualTimelineIndex();
  let viewportHeight = $state(DEFAULT_VIEWPORT_HEIGHT_PX);
  let scrollTop = $state(0);
  let hasMeasuredScroll = $state(false);
  let measureVersion = $state(0);

  let virtualSlice = $derived.by(() => {
    void measureVersion;
    virtualIndex.syncRows(rows);
    const effectiveScrollTop = hasMeasuredScroll
      ? scrollTop
      : pin.pinned && autoScroll
        ? Math.max(0, virtualIndex.totalHeight() - viewportHeight)
        : 0;
    return virtualIndex.slice(effectiveScrollTop, viewportHeight, DEFAULT_OVERSCAN_PX);
  });
  let visibleRows = $derived(rows.slice(virtualSlice.start, virtualSlice.end));
  /** Hidden thinking is not on screen, so a match in it could not be shown. */
  let searchable = $derived(showThinking ? rows : rows.filter((row) => row.kind !== "item" || row.item.kind !== "thinking"));
  let findResult = $derived(
    findOpen && findQuery.trim()
      ? findMatchingRows(searchable, findQuery, root)
      : { rowKeys: [] as readonly string[], totalMatches: 0, countsByKey: new Map<string, number>() },
  );
  let matchedKeys = $derived(new Set(findResult.rowKeys));
  /** The match being shown, kept inside a list that may have shrunk since; -1 when nothing matches. */
  let activeMatch = $derived(Math.min(activeMatchIdx, findResult.rowKeys.length - 1));
  let activeMatchKey = $derived(findResult.rowKeys[activeMatch] ?? null);
  let emptyReadOnlyNotice = $derived.by(() => {
    if (historyStatus?.reason) return historyStatus.reason;
    return historyStatus?.status === "found" ? "The saved transcript has nothing to show." : "This thread has no saved conversation.";
  });

  /** Opens the find field, on `words` when they are given. */
  export function openFind(words?: string) {
    findOpen = true;
    if (words !== undefined) {
      findQuery = words;
      activeMatchIdx = 0;
    }
    void tick().then(() => {
      findInputEl?.focus();
      findInputEl?.select();
    });
  }

  function closeFind() {
    findOpen = false;
    findQuery = "";
    activeMatchIdx = 0;
  }

  async function scrollToRowKey(key: string | null) {
    if (!key || !scroller) return;
    // Going to a match is the reader leaving the latest line: new output must not pull them back.
    initialSettlingUntil = 0;
    pin = reduceUserIntent(pin, { kind: "key", key: "PageUp" }, performance.now());
    clearJumpTimer();

    const findDomTarget = () => {
      if (!scroller) return null;
      for (const el of scroller.querySelectorAll<HTMLElement>("[data-row-key]")) {
        if (el.dataset.rowKey === key) return el;
      }
      return null;
    };

    let target = findDomTarget();
    if (!target) {
      const vp = scroller.clientHeight || viewportHeight || DEFAULT_VIEWPORT_HEIGHT_PX;
      const estimatedTop = virtualIndex.scrollOffsetForRowKey(key, vp);
      if (estimatedTop === null) return;
      pin = markProgrammaticScroll(pin, estimatedTop, performance.now(), readMetrics(scroller));
      scroller.scrollTop = estimatedTop;
      scrollTop = estimatedTop;
      viewportHeight = vp;
      hasMeasuredScroll = true;
      await tick();
      target = findDomTarget();
    }
    if (!target || !scroller) return;
    target.scrollIntoView({ block: "center", behavior: "smooth" });
  }

  function stepFind(delta: 1 | -1) {
    showMatch(stepMatchIndex(activeMatch, findResult.rowKeys.length, delta));
  }

  function showMatch(index: number) {
    activeMatchIdx = Math.max(0, index);
    void tick().then(() => scrollToRowKey(activeMatchKey));
  }

  function onFindKeydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      closeFind();
    } else if (event.key === "Enter") {
      event.preventDefault();
      stepFind(event.shiftKey ? -1 : 1);
    }
  }

  /** Every turn's footer totals, in one pass. */
  let totals = $derived.by(() => {
    void thread.lastSeq;
    return allTurnTotals(thread, root);
  });
  let showLatestPill = $derived(shouldShowLatestPill(pin));
  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");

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

  function clearJumpTimer() {
    if (jumpTimer !== undefined) {
      clearTimeout(jumpTimer);
      jumpTimer = undefined;
    }
  }

  function scheduleJumpTimer(delayMs: number) {
    clearJumpTimer();
    jumpTimer = setTimeout(() => {
      jumpTimer = undefined;
      pin = onJumpTimeout(pin, scroller ? readMetrics(scroller) : null, performance.now(), autoScroll);
    }, Math.max(16, delayMs));
  }

  const rowElements = new WeakMap<HTMLElement, string>();
  let rowObserver: ResizeObserver | null = null;
  let pendingMeasureRaf = 0;
  const pendingMeasureNodes = new Set<HTMLElement>();

  function flushMeasuredRows() {
    pendingMeasureRaf = 0;
    if (pendingMeasureNodes.size === 0) return;
    let changed = false;
    let totalScrollAdjust = 0;
    const pinnedNow = pin.pinned && autoScroll;
    const currentTop = scroller ? scroller.scrollTop : scrollTop;
    for (const el of pendingMeasureNodes) {
      const key = rowElements.get(el);
      if (!key) continue;
      const h = el.offsetHeight;
      if (h <= 0) continue;
      const result = virtualIndex.measure(key, h);
      if (result.delta !== 0) {
        changed = true;
        totalScrollAdjust += virtualIndex.scrollAdjustmentForMeasure(result, currentTop + totalScrollAdjust, pinnedNow);
      }
    }
    pendingMeasureNodes.clear();
    if (!changed) return;
    if (scroller && totalScrollAdjust !== 0) {
      const nextTop = Math.max(0, scroller.scrollTop + totalScrollAdjust);
      pin = markProgrammaticScroll(pin, nextTop, performance.now(), readMetrics(scroller));
      scroller.scrollTop = nextTop;
      scrollTop = nextTop;
    }
    measureVersion += 1;
    if (scroller && pin.pinned && autoScroll && !pin.pointerActive && !pin.jumping) {
      const now = performance.now();
      const tailRecentlyGrew = now - lastTailGrowthAt < 300 || now < initialSettlingUntil;
      if (shouldAutoScrollOnResize(pin, autoScroll, working, tailRecentlyGrew)) {
        void toBottom();
      }
    }
  }

  function scheduleMeasureNode(el: HTMLElement) {
    pendingMeasureNodes.add(el);
    if (pendingMeasureRaf !== 0) return;
    if (typeof requestAnimationFrame === "function") {
      pendingMeasureRaf = requestAnimationFrame(flushMeasuredRows);
    } else {
      flushMeasuredRows();
    }
  }

  function ensureRowObserver(): ResizeObserver | null {
    if (rowObserver || typeof ResizeObserver === "undefined") return rowObserver;
    rowObserver = new ResizeObserver((entries) => {
      for (const entry of entries) {
        scheduleMeasureNode(entry.target as HTMLElement);
      }
    });
    return rowObserver;
  }

  function measureRow(node: HTMLElement, key: string) {
    let currentKey = key;
    rowElements.set(node, currentKey);
    const observer = ensureRowObserver();
    observer?.observe(node);
    scheduleMeasureNode(node);
    return {
      update(nextKey: string) {
        if (nextKey !== currentKey) {
          currentKey = nextKey;
          rowElements.set(node, currentKey);
          scheduleMeasureNode(node);
        }
      },
      destroy() {
        rowObserver?.unobserve(node);
        pendingMeasureNodes.delete(node);
        rowElements.delete(node);
      },
    };
  }

  onDestroy(() => {
    clearJumpTimer();
    if (pendingMeasureRaf !== 0 && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(pendingMeasureRaf);
      pendingMeasureRaf = 0;
    }
    pendingMeasureNodes.clear();
    rowObserver?.disconnect();
    rowObserver = null;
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
    scrollTop = scroller.scrollTop;
    if (scroller.clientHeight > 0) viewportHeight = scroller.clientHeight;
    hasMeasuredScroll = true;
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
    scrollTop = scroller.scrollTop;
    if (scroller.clientHeight > 0) viewportHeight = scroller.clientHeight;
    hasMeasuredScroll = true;
    pin = reduceScrollEnd(pin, readMetrics(scroller), autoScroll);
    if (!pin.pinned) initialSettlingUntil = 0;
    clearJumpTimer();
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

  async function toBottom() {
    await tick();
    if (!scroller) return;
    // Re-check after tick: user may have scrolled up, grabbed the scrollbar, or disabled autoScroll.
    if (!pin.pinned || !autoScroll || pin.pointerActive || pin.jumping) {
      pin = syncMetrics(pin, readMetrics(scroller), autoScroll);
      return;
    }
    const metrics = readMetrics(scroller);
    const targetTop = Math.max(0, metrics.scrollHeight - metrics.clientHeight);
    if (Math.abs(scroller.scrollTop - targetTop) <= 1) {
      pin = syncMetrics(pin, metrics, autoScroll);
      return;
    }
    pin = markProgrammaticScroll(pin, targetTop, performance.now(), metrics);
    scroller.scrollTop = targetTop;
    scrollTop = targetTop;
    if (metrics.clientHeight > 0) viewportHeight = metrics.clientHeight;
    hasMeasuredScroll = true;
  }

  $effect(() => {
    const nextAutoScroll = autoScroll;
    if (nextAutoScroll === prevAutoScroll) return;
    prevAutoScroll = nextAutoScroll;
    untrack(() => {
      pin = setAutoScroll(pin, nextAutoScroll, scroller ? readMetrics(scroller) : undefined);
      if (nextAutoScroll && pin.pinned && !pin.pointerActive) void toBottom();
    });
  });

  $effect(() => {
    const nextKey = tailKey;
    const shouldFollow = autoScroll;
    if (nextKey === prevTailKey) return;
    prevTailKey = nextKey;
    lastTailGrowthAt = performance.now();
    untrack(() => {
      if (shouldFollow && pin.pinned && !pin.pointerActive && !pin.jumping) {
        void toBottom();
      } else {
        void tick().then(() => {
          if (scroller) pin = syncMetrics(pin, readMetrics(scroller), shouldFollow);
        });
      }
    });
  });

  // Content also grows after it is added (Markdown renders asynchronously):
  // follow only while pinned, not dragging, autoScroll is enabled, and the
  // agent is working or the tail just grew (never when expanding an old block).
  function handleLaneResize() {
    if (!scroller) return;
    const now = performance.now();
    if (!pin.pinned) initialSettlingUntil = 0;
    const tailRecentlyGrew = now - lastTailGrowthAt < 300 || now < initialSettlingUntil;
    if (shouldAutoScrollOnResize(pin, autoScroll, working, tailRecentlyGrew)) {
      void toBottom();
    } else {
      pin = syncMetrics(pin, readMetrics(scroller), autoScroll);
    }
  }

  $effect(() => {
    if (!lane || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(handleLaneResize);
    observer.observe(lane);
    return () => observer.disconnect();
  });

  $effect(() => {
    if (!scroller) return;
    if (scroller.clientHeight > 0) viewportHeight = scroller.clientHeight;
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (scroller && scroller.clientHeight > 0) {
        viewportHeight = scroller.clientHeight;
      }
    });
    observer.observe(scroller);
    return () => observer.disconnect();
  });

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
        oninput={() => showMatch(0)}
        onkeydown={onFindKeydown}
      />
      {#if findQuery.trim()}
        <span class="text-micro text-textMuted tabular-nums shrink-0" aria-live="polite" data-testid="mavi-find-count">
          {#if findResult.rowKeys.length > 0}
            {activeMatch + 1} / {findResult.rowKeys.length} ({findResult.totalMatches})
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
  <!-- Justified: the wheel, touch, pointer and key listeners only observe the
       reader's intent to scroll up or cancel an active jump; they handle nothing themselves. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    bind:this={scroller}
    class="mavi-timeline h-full overflow-y-auto"
    style:overflow-anchor={pin.pinned ? "none" : "auto"}
    onscroll={onScroll}
    onscrollend={onScrollEnd}
    onwheel={onUserIntent}
    onkeydown={onUserIntent}
    onpointerdown={onUserIntent}
    ontouchstart={onUserIntent}
    role="log"
    aria-live="off"
    aria-label="Conversation"
  >
    <div class="mavi-lane" bind:this={lane}>
      {#if rows.length === 0}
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
      {#if rows.length > 0}
        <div class="mavi-virtual-spacer" style:height="{virtualSlice.topSpacerPx}px" aria-hidden="true"></div>
      {/if}
      {#each visibleRows as row (row.key)}
        <div
          class="mavi-row-shell"
          data-row-key={row.key}
          class:mavi-row-match={matchedKeys.has(row.key)}
          class:mavi-row-match-active={activeMatchKey === row.key}
          use:measureRow={row.key}
        >
        {#if row.kind === "tools"}
          <div class="mavi-row">
            <MaviToolGroup
              tools={row.tools}
              childrenByParent={row.childrenByParent}
              summary={row.summary}
              failed={row.failed}
              running={row.running}
              editedFiles={row.editedFiles}
              {root}
              activity={row.running ? thread.activity : null}
              runningFor={row.running && working ? elapsed(row.running.startedAt, now) : ""}
              defaultExpanded={expandTools}
              {onOpenFile}
            />
          </div>
        {:else if row.kind === "approval"}
          <div class="mavi-row">
            <!-- A new request is a new card: nothing chosen or typed for the
                 one before carries over, and its Allow waits again. -->
            {#key answerHandle(row.tool.approval!)}
              {#if row.tool.name === ASK_TOOL && parseQuestions(row.tool.input)}
                <MaviQuestion
                  tool={row.tool}
                  onSubmit={(answers) => onAnswer(answerHandle(row.tool.approval!), "allow", encodeAnswers(answers))}
                  onDecline={() => onAnswer(answerHandle(row.tool.approval!), "deny")}
                />
              {:else}
                <MaviApproval
                  tool={row.tool}
                  {root}
                  bypass={thread.permissionMode === "bypassPermissions" || thread.permissionMode === "bypass"}
                  {focused}
                  onAnswer={(decision, message) => onAnswer(answerHandle(row.tool.approval!), decision, message)}
                />
              {/if}
            {/key}
          </div>
        {:else if row.kind === "question"}
          <div class="mavi-row"><MaviQuestion tool={row.tool} /></div>
        {:else if row.item.kind === "user"}
          {@const parts = splitSharedContext(row.item.text)}
          {#snippet sharedFrom()}
            {#each parts.contexts as context, i (i)}
              <details class="mavi-user-shared text-meta">
                <summary class="cursor-pointer text-textMuted">Shared {sharedContextLabel(context.kind)} from “{context.fromTitle}”</summary>
                <pre class="whitespace-pre-wrap select-text text-micro text-textMuted">{context.text}</pre>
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
                <div class="whitespace-pre-wrap select-text"><PullRequestText text={parts.body} repoPath={root} /></div>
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
                  <div class="whitespace-pre-wrap select-text"><PullRequestText text={parts.body} repoPath={root} /></div>
                {/if}
              </div>
            </div>
          {/if}
        {:else if row.item.kind === "delegation_results"}
          <div class="mavi-row"><MaviDelegationResults text={row.item.text} /></div>
        {:else if row.item.kind === "assistant"}
          <div class="mavi-row {textClass} text-textPrimary">
            {#if row.item.final && !row.item.streaming}
              <MarkdownBody source={row.item.text} repoPath={root} class="{textClass} text-textPrimary select-text" />
            {:else}
              <div class="whitespace-pre-wrap select-text">{row.item.text}<span class="mavi-caret animate-pulse" aria-hidden="true"></span></div>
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
                <div class="mavi-thinking-body text-meta text-textMuted whitespace-pre-wrap select-text mt-1">
                  <PullRequestText text={row.item.text} repoPath={root} />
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
              <span><PullRequestText text={row.item.text} repoPath={root} /></span>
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
            {#if showTurnMeta && end.costUsd !== null && end.costUsd > 0}<span>· ${end.costUsd.toFixed(2)}</span>{/if}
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
                <span class="text-textPrimary"><span class="font-medium text-accent">Next:</span> <PullRequestText text={end.summary.needsAction} repoPath={root} /></span>
              </div>
            {/if}
          </div>
        {/if}
        </div>
      {/each}
      {#if rows.length > 0}
        <div class="mavi-virtual-spacer" style:height="{virtualSlice.bottomSpacerPx}px" aria-hidden="true"></div>
      {/if}
      {#if working && (wait.held || thread.items[thread.items.length - 1]?.kind !== "tool")}
        <div class="mavi-row">
          <span class="gp-chip" data-tone={wait.limited ? "warn" : "accent"} role="status" data-testid="mavi-working">
            <LoaderCircle size={11} class="shrink-0 animate-spin" aria-hidden="true" />
            <span class="truncate">{wait.label}</span>
            <!-- Hidden from screen readers: this status would be read out every second. -->
            {#if wait.timer}<span class="shrink-0 tabular-nums" aria-hidden="true">{wait.timer}</span>{/if}
          </span>
        </div>
      {/if}
      {#if summarizing || summaryError || workSummary}
        <div class="mavi-row">
          <MaviSessionSummary
            summary={workSummary}
            {root}
            loading={summarizing}
            error={summaryError}
            onRegenerate={() => onRegenerateSummary?.()}
            onDismiss={() => onDismissSummary?.()}
          />
        </div>
      {/if}
    </div>
  </div>
  <div class="sr-only" aria-live="polite">{announcement}</div>
  {#if showLatestPill}
    <button
      class="mavi-latest gp-btn shadow-float [--gp-shadow-base:var(--shadow-float)]"
      data-variant="secondary"
      style:z-index={LAYERS.STICKY}
      onclick={jump}
    >
      <ArrowDown size={12} aria-hidden="true" /> Latest
    </button>
  {/if}
</div>

<style>
  .mavi-timeline {
    overscroll-behavior-y: contain;
    scrollbar-gutter: stable;
  }
  .mavi-lane {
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
  .mavi-user-shared pre {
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
  .mavi-virtual-spacer {
    width: 100%;
    pointer-events: none;
  }
  .mavi-row-shell {
    display: flow-root;
    border-radius: var(--gp-r-md);
    transition: background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-row-match {
    background: rgb(var(--c-accent) / 0.08);
    box-shadow: 0 0 0 4px rgb(var(--c-accent) / 0.08);
  }
  .mavi-row-match-active {
    background: rgb(var(--c-accent) / 0.16);
    box-shadow: 0 0 0 4px rgb(var(--c-accent) / 0.16);
    outline: 1px solid rgb(var(--c-accent) / 0.65);
    outline-offset: 4px;
  }
</style>
