<script lang="ts">
  import {
    computeSplitRatioFromKey,
    computeSplitRatioFromPointer,
    PREVIEW_SPLIT_DEFAULT_RATIO,
    PREVIEW_SPLIT_MAX_RATIO,
    PREVIEW_SPLIT_MIN_RATIO,
    type PreviewSplitAxis,
  } from "../../files/previewSplit";

  let {
    axis,
    ratio,
    hostEl,
    ariaLabel,
    testId,
    onRatioChange,
    onDraggingChange,
  }: {
    axis: PreviewSplitAxis;
    ratio: number;
    hostEl: HTMLElement | undefined;
    ariaLabel: string;
    testId: string;
    onRatioChange: (nextRatio: number) => void;
    onDraggingChange?: (dragging: boolean) => void;
  } = $props();

  let stopSplitDrag: (() => void) | null = null;

  function startSplitDrag(event: PointerEvent) {
    if (event.button !== 0 || !hostEl) return;
    event.preventDefault();
    stopSplitDrag?.();
    const host = hostEl;
    const dragAxis = axis;
    onDraggingChange?.(true);
    const onMove = (moveEvent: PointerEvent) => {
      const next = computeSplitRatioFromPointer(
        dragAxis,
        moveEvent.clientX,
        moveEvent.clientY,
        host.getBoundingClientRect(),
      );
      if (next !== null) {
        onRatioChange(next);
      }
    };
    const cleanup = () => {
      onDraggingChange?.(false);
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", cleanup);
      window.removeEventListener("pointercancel", cleanup);
      if (stopSplitDrag === cleanup) stopSplitDrag = null;
    };
    stopSplitDrag = cleanup;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", cleanup);
    window.addEventListener("pointercancel", cleanup);
  }

  function handleKeydown(event: KeyboardEvent) {
    const next = computeSplitRatioFromKey(axis, event.key, ratio);
    if (next === null) return;
    event.preventDefault();
    onRatioChange(next);
  }

  $effect(() => {
    void axis;
    return () => {
      stopSplitDrag?.();
    };
  });
</script>

{#if axis === "horizontal"}
  <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    role="separator"
    tabindex="0"
    aria-orientation="vertical"
    aria-label={ariaLabel}
    aria-valuenow={Math.round(ratio)}
    aria-valuemin={PREVIEW_SPLIT_MIN_RATIO}
    aria-valuemax={PREVIEW_SPLIT_MAX_RATIO}
    data-testid={testId}
    class="w-1.5 shrink-0 flex items-center justify-center cursor-col-resize select-none group"
    onpointerdown={startSplitDrag}
    ondblclick={() => onRatioChange(PREVIEW_SPLIT_DEFAULT_RATIO)}
    onkeydown={handleKeydown}
  >
    <span class="pointer-events-none w-px h-full transition-colors bg-border group-hover:bg-accent/70 group-hover:w-0.5 group-focus-visible:bg-accent"></span>
  </div>
{:else}
  <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    role="separator"
    tabindex="0"
    aria-orientation="horizontal"
    aria-label={ariaLabel}
    aria-valuenow={Math.round(ratio)}
    aria-valuemin={PREVIEW_SPLIT_MIN_RATIO}
    aria-valuemax={PREVIEW_SPLIT_MAX_RATIO}
    data-testid={testId}
    class="h-1.5 shrink-0 flex items-center justify-center cursor-row-resize select-none group"
    onpointerdown={startSplitDrag}
    ondblclick={() => onRatioChange(PREVIEW_SPLIT_DEFAULT_RATIO)}
    onkeydown={handleKeydown}
  >
    <span class="pointer-events-none h-px w-full transition-colors bg-border group-hover:bg-accent/70 group-hover:h-0.5 group-focus-visible:bg-accent"></span>
  </div>
{/if}
