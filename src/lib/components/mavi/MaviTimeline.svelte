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
    ChevronRight,
    CircleCheck,
    CircleStop,
    CircleX,
    Info,
    LoaderCircle,
    TriangleAlert,
  } from "@lucide/svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviToolGroup from "./MaviToolGroup.svelte";
  import MaviApproval from "./MaviApproval.svelte";
  import MaviSessionSummary from "./MaviSessionSummary.svelte";
  import MaviQuestion from "./MaviQuestion.svelte";
  import { ASK_TOOL, encodeAnswers, parseQuestions } from "../../mavi/questions";
  import { toRows, type Row } from "../../mavi/rows";
  import { sharedContextLabel, splitSharedContext } from "../../mavi/sharedContext";
  import { allTurnTotals } from "../../mavi/changes";
  import { buildVariableOffsets, clampVariableScrollTop, computeVariableWindow } from "../../dom/virtualWindow";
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
  import type { ThreadState, ThreadWorkSummary, TurnEndItem } from "../../mavi/types";

  let {
    thread,
    root,
    working,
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
    onMountedApprovalsChange,
  }: {
    thread: ThreadState;
    root: string | null;
    working: boolean;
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
    onShowTurn: (turn: number) => void;
    onOpenFile: (path: string) => void;
    onOpenAttachment?: (relPath: string) => void;
    onRegenerateSummary?: () => void;
    onDismissSummary?: () => void;
    onMountedApprovalsChange?: (requestIds: string) => void;
  } = $props();

  const DEFAULT_VIEWPORT_HEIGHT = 800;
  const OVERSCAN = 8;

  let scroller: HTMLDivElement | undefined = $state();
  let lane: HTMLDivElement | undefined = $state();
  let pin = $state(createScrollPinState({ autoScroll: untrack(() => autoScroll) }));
  let openThinking = $state<Record<string, boolean>>({});

  let rows = $derived(toRows(thread.items, root));
  /** Every turn's footer totals, in one pass. */
  let totals = $derived(allTurnTotals(thread, root));
  let showLatestPill = $derived(shouldShowLatestPill(pin));
  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");

  /** Measured outer height (including row margin) per `row.key`. */
  const measuredHeights = new Map<string, number>();
  let heightsVersion = $state(0);
  let viewportHeight = $state(0);
  let virtualScrollTop = $state(0);
  let hasMeasuredScroll = false;

  function estimateRowHeight(row: Row): number {
    if (row.kind === "tools") return 48;
    if (row.kind === "approval" || row.kind === "question") return 140;
    switch (row.item.kind) {
      case "user":
        return 56;
      case "assistant":
        return 72;
      case "thinking":
        return 28;
      case "notice":
        return 40;
      case "turn_end":
        return 36;
    }
  }

  let offsets = $derived.by(() => {
    void heightsVersion;
    return buildVariableOffsets(
      rows.length,
      (i) => {
        const row = rows[i]!;
        return measuredHeights.get(row.key) ?? estimateRowHeight(row);
      },
      56,
    );
  });

  let totalRowHeight = $derived(offsets[rows.length] ?? 0);
  let effectiveViewport = $derived(viewportHeight > 0 ? viewportHeight : DEFAULT_VIEWPORT_HEIGHT);
  let effectiveScrollTop = $derived.by(() => {
    const raw = !hasMeasuredScroll && pin.pinned ? Math.max(0, totalRowHeight - effectiveViewport) : virtualScrollTop;
    return clampVariableScrollTop(raw, totalRowHeight, effectiveViewport);
  });
  let win = $derived(computeVariableWindow(offsets, effectiveScrollTop, effectiveViewport, OVERSCAN));
  let visibleRows = $derived(rows.slice(win.start, win.end));

  let mountedApprovalIds = $derived(
    visibleRows
      .filter((r): r is Extract<Row, { kind: "approval" }> => r.kind === "approval")
      .map((r) => r.tool.approval?.requestId ?? "")
      .join(","),
  );

  $effect(() => {
    onMountedApprovalsChange?.(mountedApprovalIds);
  });

  // Prune stale height measurements after `TRIM_CHUNK` eviction drops old rows.
  $effect(() => {
    const count = rows.length;
    if (measuredHeights.size <= count + 500) return;
    const liveKeys = new Set(rows.map((r) => r.key));
    for (const key of measuredHeights.keys()) {
      if (!liveKeys.has(key)) measuredHeights.delete(key);
    }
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

  // Single-frame coalescing for layout reads (`readMetrics`) and auto-scroll snaps.
  let frameHandle: { kind: "raf"; id: number } | { kind: "timeout"; id: ReturnType<typeof setTimeout> } | null = null;
  let pendingScroll = false;
  let pendingScrollNow = 0;
  let pendingFollow = false;
  let pendingSync = false;
  let pendingHeightBump = false;
  let pendingAnchorDelta = 0;

  function cancelFrame() {
    if (!frameHandle) return;
    if (frameHandle.kind === "raf") {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(frameHandle.id);
    } else {
      clearTimeout(frameHandle.id);
    }
    frameHandle = null;
  }

  function scheduleFrame() {
    if (frameHandle !== null) return;
    if (typeof requestAnimationFrame === "function") {
      const id = requestAnimationFrame(() => {
        frameHandle = null;
        flushFrame();
      });
      frameHandle = { kind: "raf", id };
    } else {
      const id = setTimeout(() => {
        frameHandle = null;
        flushFrame();
      }, 16);
      frameHandle = { kind: "timeout", id };
    }
  }

  function flushFrame() {
    const doScroll = pendingScroll;
    const scrollNow = pendingScrollNow;
    const doFollow = pendingFollow;
    const doSync = pendingSync;
    const doHeightBump = pendingHeightBump;
    const anchorDelta = pendingAnchorDelta;

    pendingScroll = false;
    pendingScrollNow = 0;
    pendingFollow = false;
    pendingSync = false;
    pendingHeightBump = false;
    pendingAnchorDelta = 0;

    if (doHeightBump) heightsVersion += 1;
    if (!scroller) return;

    if (anchorDelta !== 0 && !pin.pinned && !pin.jumping && !pin.pointerActive) {
      scroller.scrollTop = Math.max(0, scroller.scrollTop + anchorDelta);
    }

    // One layout read per animation frame per pane.
    const metrics = readMetrics(scroller);
    hasMeasuredScroll = true;
    if (metrics.clientHeight > 0 && metrics.clientHeight !== viewportHeight) {
      viewportHeight = metrics.clientHeight;
    }
    virtualScrollTop = metrics.scrollTop;

    if (doScroll) {
      const now = scrollNow || performance.now();
      pin = reduceScroll(pin, metrics, now, autoScroll);
      if (!pin.pinned) initialSettlingUntil = 0;
      if (pin.jumping) {
        scheduleJumpTimer(pin.jumpExpiresAt - now);
      } else {
        clearJumpTimer();
      }
    }

    if (doFollow) {
      if (!pin.pinned || !autoScroll || pin.pointerActive || pin.jumping) {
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
      virtualScrollTop = targetTop;
      return;
    }

    if (doSync || anchorDelta !== 0) {
      pin = syncMetrics(pin, metrics, autoScroll);
    }
  }

  const rowObserver =
    typeof ResizeObserver === "undefined"
      ? null
      : new ResizeObserver((entries) => {
          let dirty = false;
          let anchorDelta = 0;
          const rowIndexByKey = new Map<string, number>();
          for (let i = win.start; i < win.end; i++) {
            const row = rows[i];
            if (row) rowIndexByKey.set(row.key, i);
          }
          for (const entry of entries) {
            const el = entry.target as HTMLElement;
            const key = el.dataset.rowKey;
            if (!key) continue;
            const height = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect.height;
            if (!Number.isFinite(height) || height <= 0) continue;
            const prev = measuredHeights.get(key);
            if (prev !== undefined && Math.abs(prev - height) <= 0.5) continue;
            const idx = rowIndexByKey.get(key);
            const baseline = prev ?? (idx !== undefined && rows[idx] ? estimateRowHeight(rows[idx]!) : 56);
            measuredHeights.set(key, height);
            dirty = true;
            if (!pin.pinned && !pin.jumping && !pin.pointerActive && idx !== undefined) {
              const rowTop = offsets[idx] ?? 0;
              if (rowTop < virtualScrollTop) anchorDelta += height - baseline;
            }
          }
          if (dirty) {
            pendingHeightBump = true;
            if (anchorDelta !== 0) pendingAnchorDelta += anchorDelta;
            scheduleFrame();
          }
        });

  function measureRow(node: HTMLElement, key: string) {
    node.dataset.rowKey = key;
    rowObserver?.observe(node);
    return {
      update(nextKey: string) {
        node.dataset.rowKey = nextKey;
      },
      destroy() {
        rowObserver?.unobserve(node);
      },
    };
  }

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

  onDestroy(() => {
    clearJumpTimer();
    cancelFrame();
    rowObserver?.disconnect();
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
    pendingScroll = true;
    pendingScrollNow = performance.now();
    scheduleFrame();
  }

  function onScrollEnd() {
    if (!scroller) return;
    const metrics = readMetrics(scroller);
    hasMeasuredScroll = true;
    virtualScrollTop = metrics.scrollTop;
    pin = reduceScrollEnd(pin, metrics, autoScroll);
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

  function requestToBottom() {
    pendingFollow = true;
    scheduleFrame();
  }

  function requestSyncMetrics() {
    pendingSync = true;
    scheduleFrame();
  }

  /** Scrolls a virtualized approval card into view and focuses it. */
  export async function scrollToApproval(requestId: string): Promise<void> {
    if (!scroller) return;
    const idx = rows.findIndex((r) => r.kind === "approval" && r.tool.approval?.requestId === requestId);
    if (idx < 0) return;
    const rowTop = offsets[idx] ?? 0;
    const rowHeight = (offsets[idx + 1] ?? rowTop + 140) - rowTop;
    const targetTop = Math.max(0, rowTop - Math.max(0, (effectiveViewport - rowHeight) / 2));
    pin = reduceUserIntent(pin, { kind: "key", key: "PageUp" }, performance.now());
    scroller.scrollTop = targetTop;
    hasMeasuredScroll = true;
    virtualScrollTop = targetTop;
    await tick();
    if (!scroller) return;
    const selector = `.mavi-approval[data-request="${typeof CSS !== "undefined" && CSS.escape ? CSS.escape(requestId) : requestId}"]`;
    const el = scroller.querySelector<HTMLElement>(selector);
    el?.scrollIntoView({ block: "center", behavior: "smooth" });
    el?.focus({ preventScroll: true });
    requestSyncMetrics();
  }

  $effect(() => {
    const nextAutoScroll = autoScroll;
    if (nextAutoScroll === prevAutoScroll) return;
    prevAutoScroll = nextAutoScroll;
    untrack(() => {
      pin = setAutoScroll(pin, nextAutoScroll, scroller ? readMetrics(scroller) : undefined);
      if (nextAutoScroll && pin.pinned && !pin.pointerActive) requestToBottom();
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
        requestToBottom();
      } else {
        requestSyncMetrics();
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
      requestToBottom();
    } else {
      requestSyncMetrics();
    }
  }

  $effect(() => {
    if (!lane || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(handleLaneResize);
    observer.observe(lane);
    return () => observer.disconnect();
  });

  $effect(() => {
    if (!scroller || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => requestSyncMetrics());
    observer.observe(scroller);
    requestSyncMetrics();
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
        <p class="text-xs text-textMuted py-8 text-center">The conversation starts with your first message.</p>
      {/if}
      {#if win.topPadding > 0}
        <div class="mavi-virtual-spacer" aria-hidden="true" style:height="{win.topPadding}px"></div>
      {/if}
      {#each visibleRows as row (row.key)}
        <div class="mavi-virtual-item" use:measureRow={row.key}>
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
              {onOpenFile}
            />
          </div>
        {:else if row.kind === "approval"}
          <div class="mavi-row">
            {#if row.tool.name === ASK_TOOL && parseQuestions(row.tool.input)}
              <MaviQuestion
                tool={row.tool}
                onSubmit={(answers) => onAnswer(row.tool.approval!.requestId, "allow", encodeAnswers(answers))}
                onDecline={() => onAnswer(row.tool.approval!.requestId, "deny")}
              />
            {:else}
              <MaviApproval
                tool={row.tool}
                {root}
                bypass={thread.permissionMode === "bypassPermissions" || thread.permissionMode === "bypass"}
                onAnswer={(decision, message) => onAnswer(row.tool.approval!.requestId, decision, message)}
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
                <div class="whitespace-pre-wrap select-text">{parts.body}</div>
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
                  <div class="whitespace-pre-wrap select-text">{parts.body}</div>
                {/if}
              </div>
            </div>
          {/if}
        {:else if row.item.kind === "assistant"}
          <div class="mavi-row {textClass} text-textPrimary">
            {#if row.item.final && !row.item.streaming}
              <MarkdownBody source={row.item.text} class="{textClass} text-textPrimary select-text" />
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
                  {row.item.text}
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
                <span class="text-textPrimary"><span class="font-medium text-accent">Next:</span> {end.summary.needsAction}</span>
              </div>
            {/if}
          </div>
        {/if}
        </div>
      {/each}
      {#if win.bottomPadding > 0}
        <div class="mavi-virtual-spacer" aria-hidden="true" style:height="{win.bottomPadding}px"></div>
      {/if}
      {#if working && thread.items[thread.items.length - 1]?.kind !== "tool"}
        <div class="mavi-row">
          <span class="gp-chip" data-tone="accent" role="status">
            <LoaderCircle size={11} class="shrink-0 animate-spin" aria-hidden="true" />
            <span class="truncate">{thread.activity ?? "Working…"}</span>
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
    </div>
  </div>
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
  .mavi-timeline {
    overscroll-behavior-y: contain;
    scrollbar-gutter: stable;
  }
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 16px 20px 40px;
  }
  .mavi-virtual-item {
    display: flow-root;
  }
  .mavi-virtual-spacer {
    width: 100%;
    pointer-events: none;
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
</style>
