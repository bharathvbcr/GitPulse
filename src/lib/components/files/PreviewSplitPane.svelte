<script lang="ts">
  import type { Snippet } from "svelte";
  import type { PreviewSplitDirection } from "../../files/previewState";

  let {
    prefix,
    direction,
    splitRatio = $bindable(50),
    splitVerticalRatio = $bindable(50),
    isDragging = $bindable(false),
    horizontalAriaLabel,
    verticalAriaLabel,
    codePane,
    previewPane,
  }: {
    prefix: "html" | "svg";
    direction: PreviewSplitDirection;
    splitRatio?: number;
    splitVerticalRatio?: number;
    isDragging?: boolean;
    horizontalAriaLabel?: string;
    verticalAriaLabel?: string;
    codePane: Snippet;
    previewPane: Snippet;
  } = $props();

  const formatLabel = $derived(prefix === "html" ? "HTML" : "SVG");
  const effectiveHorizontalLabel = $derived(
    horizontalAriaLabel ?? `Resize ${formatLabel} code and preview panes (double-click to reset)`,
  );
  const effectiveVerticalLabel = $derived(
    verticalAriaLabel ??
      `Resize ${formatLabel} code and preview panes vertically (double-click to reset)`,
  );

  let splitHostEl: HTMLDivElement | undefined = $state();
  let stopSplitDrag: (() => void) | null = null;

  function startSplitDrag(event: PointerEvent, axis: PreviewSplitDirection) {
    if (event.button !== 0 || !splitHostEl) return;
    event.preventDefault();
    stopSplitDrag?.();
    const host = splitHostEl;
    isDragging = true;
    const onMove = (moveEvent: PointerEvent) => {
      const rect = host.getBoundingClientRect();
      if (axis === "horizontal") {
        if (rect.width <= 0) return;
        const pct = ((moveEvent.clientX - rect.left) / rect.width) * 100;
        splitRatio = Math.max(25, Math.min(75, Math.round(pct * 10) / 10));
      } else {
        if (rect.height <= 0) return;
        const pct = ((moveEvent.clientY - rect.top) / rect.height) * 100;
        splitVerticalRatio = Math.max(25, Math.min(75, Math.round(pct * 10) / 10));
      }
    };
    const cleanup = () => {
      isDragging = false;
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

  $effect(() => {
    return () => {
      stopSplitDrag?.();
    };
  });

  function handleSplitSashKeydown(event: KeyboardEvent, axis: PreviewSplitDirection) {
    if (axis === "horizontal") {
      if (event.key === "ArrowLeft") {
        event.preventDefault();
        splitRatio = Math.max(25, splitRatio - 5);
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        splitRatio = Math.min(75, splitRatio + 5);
      } else if (event.key === "Home") {
        event.preventDefault();
        splitRatio = 25;
      } else if (event.key === "End") {
        event.preventDefault();
        splitRatio = 75;
      }
    } else {
      if (event.key === "ArrowUp") {
        event.preventDefault();
        splitVerticalRatio = Math.max(25, splitVerticalRatio - 5);
      } else if (event.key === "ArrowDown") {
        event.preventDefault();
        splitVerticalRatio = Math.min(75, splitVerticalRatio + 5);
      } else if (event.key === "Home") {
        event.preventDefault();
        splitVerticalRatio = 25;
      } else if (event.key === "End") {
        event.preventDefault();
        splitVerticalRatio = 75;
      }
    }
  }
</script>

<!-- Split View: Side-by-side or stacked with draggable split sash -->
<div
  bind:this={splitHostEl}
  class="flex-1 flex {direction === 'vertical'
    ? 'flex-col overflow-hidden'
    : 'flex-row overflow-hidden'} min-h-0 min-w-0"
  data-html-split={prefix === "html" ? direction : undefined}
  data-svg-split={prefix === "svg" ? direction : undefined}
>
  <div
    class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] overflow-hidden {direction === 'vertical'
      ? 'w-full min-w-0 min-h-0 shrink-0'
      : 'h-full min-h-0 min-w-0 shrink-0'}"
    style={direction === "horizontal"
      ? `width: ${splitRatio}%;`
      : `height: ${splitVerticalRatio}%;`}
    data-html-split-code={prefix === "html" ? "" : undefined}
    data-svg-split-code={prefix === "svg" ? "" : undefined}
  >
    {@render codePane()}
  </div>

  {#if direction === "horizontal"}
    <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      role="separator"
      tabindex="0"
      aria-orientation="vertical"
      aria-label={effectiveHorizontalLabel}
      aria-valuenow={Math.round(splitRatio)}
      aria-valuemin={25}
      aria-valuemax={75}
      data-testid={`${prefix}-split-sash`}
      class="w-1.5 shrink-0 flex items-center justify-center cursor-col-resize select-none group"
      onpointerdown={(e) => startSplitDrag(e, "horizontal")}
      ondblclick={() => (splitRatio = 50)}
      onkeydown={(e) => handleSplitSashKeydown(e, "horizontal")}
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
      aria-label={effectiveVerticalLabel}
      aria-valuenow={Math.round(splitVerticalRatio)}
      aria-valuemin={25}
      aria-valuemax={75}
      data-testid={`${prefix}-split-sash`}
      class="h-1.5 shrink-0 flex items-center justify-center cursor-row-resize select-none group"
      onpointerdown={(e) => startSplitDrag(e, "vertical")}
      ondblclick={() => (splitVerticalRatio = 50)}
      onkeydown={(e) => handleSplitSashKeydown(e, "vertical")}
    >
      <span class="pointer-events-none h-px w-full transition-colors bg-border group-hover:bg-accent/70 group-hover:h-0.5 group-focus-visible:bg-accent"></span>
    </div>
  {/if}

  <div
    class="flex flex-col overflow-hidden {direction === 'vertical'
      ? 'flex-1 w-full min-w-0 min-h-0'
      : 'flex-1 h-full min-h-0 min-w-0'}"
    data-html-split-preview={prefix === "html" ? "" : undefined}
    data-svg-split-preview={prefix === "svg" ? "" : undefined}
  >
    {@render previewPane()}
  </div>
</div>
