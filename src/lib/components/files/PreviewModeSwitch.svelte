<script lang="ts">
  import { Eye, Code, Columns2, Rows2 } from "@lucide/svelte";
  import { extendVisibleLabel } from "../../ui/accessibleLabel";
  import type {
    PreviewSplitDirection,
    PreviewToolbarLayout,
    PreviewViewMode,
  } from "../../files/previewState";

  let {
    prefix,
    viewMode,
    toolbarLayout,
    effectiveSplitDirection,
    onSelect,
    groupAriaLabel,
    previewTitle,
    splitVerticalTitle,
    splitHorizontalTitle,
    codeTitle,
  }: {
    prefix: "html" | "svg";
    viewMode: PreviewViewMode;
    toolbarLayout: PreviewToolbarLayout;
    effectiveSplitDirection: PreviewSplitDirection;
    onSelect: (mode: PreviewViewMode) => void;
    groupAriaLabel: string;
    previewTitle: string;
    splitVerticalTitle: string;
    splitHorizontalTitle: string;
    codeTitle: string;
  } = $props();

  const modeButtonClass = $derived(
    toolbarLayout === "stacked"
      ? "gp-seg-btn flex flex-1 min-w-0 items-center justify-center gap-1 px-2!"
      : prefix === "html"
        ? "gp-seg-btn flex items-center gap-1 @md/htmlview:gap-1.5 px-2! @md/htmlview:px-2.5!"
        : "gp-seg-btn flex items-center gap-1 @md/svgview:gap-1.5 px-2! @md/svgview:px-2.5!",
  );
  const modeLabelClass = $derived(
    toolbarLayout === "stacked"
      ? prefix === "html"
        ? "hidden @3xs/htmlview:inline truncate"
        : "hidden @3xs/svgview:inline truncate"
      : "",
  );
</script>

<div
  class="gp-segmented"
  role="group"
  aria-label={groupAriaLabel}
  data-html-modes={prefix === "html" ? toolbarLayout : undefined}
  data-svg-modes={prefix === "svg" ? toolbarLayout : undefined}
>
  <button
    type="button"
    onclick={() => onSelect("preview")}
    aria-pressed={viewMode === "preview"}
    aria-label="Preview"
    class={modeButtonClass}
    data-active={viewMode === "preview"}
    data-testid={`${prefix}-mode-preview`}
    title={previewTitle}
  >
    <Eye size={12} />
    <span class={modeLabelClass}>Preview</span>
  </button>

  <button
    type="button"
    onclick={() => onSelect("split")}
    aria-pressed={viewMode === "split"}
    aria-label={extendVisibleLabel("Split", "— code and preview")}
    class={modeButtonClass}
    data-active={viewMode === "split"}
    data-testid={`${prefix}-mode-split`}
    title={effectiveSplitDirection === "vertical" ? splitVerticalTitle : splitHorizontalTitle}
  >
    {#if effectiveSplitDirection === "vertical"}
      <Rows2 size={12} />
    {:else}
      <Columns2 size={12} />
    {/if}
    <span class={modeLabelClass}>Split</span>
  </button>

  <button
    type="button"
    onclick={() => onSelect("code")}
    aria-pressed={viewMode === "code"}
    aria-label="Code"
    class={modeButtonClass}
    data-active={viewMode === "code"}
    data-testid={`${prefix}-mode-code`}
    title={codeTitle}
  >
    <Code size={12} />
    <span class={modeLabelClass}>Code</span>
  </button>
</div>
