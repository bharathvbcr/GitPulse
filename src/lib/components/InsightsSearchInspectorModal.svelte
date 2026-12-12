<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Activity, X } from "@lucide/svelte";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { LAYERS } from "../ui/layers";
  import InsightsSearchInspector from "./insights/InsightsSearchInspector.svelte";

  let {
    isOpen = false,
    initialTab = "fts",
    onClose,
  }: {
    isOpen?: boolean;
    initialTab?: "fts" | "mcp";
    onClose?: () => void;
  } = $props();

  function handleWindowKeydown(e: KeyboardEvent) {
    if (!isOpen || e.key !== "Escape") return;
    e.stopPropagation();
    onClose?.();
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="inspector-modal-title"
    tabindex="-1"
    data-testid="insights-inspector-modal"
    onclick={(e) => e.target === e.currentTarget && onClose?.()}
    onkeydown={(e) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose?.();
      }
    }}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-4xl max-h-[calc(100vh-2rem)] min-h-0 gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-5 py-3.5 gp-section-edge flex items-center justify-between gap-3 shrink-0">
        <div class="flex items-center gap-2 text-sm font-semibold text-textPrimary min-w-0">
          <Activity size={16} class="text-accent shrink-0" />
          <h2 id="inspector-modal-title" class="truncate">Provenance &amp; MCP Inspector</h2>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <kbd class="px-1.5 py-0.5 rounded bg-surfaceHover border border-edge text-textMuted font-mono text-micro">Esc</kbd>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Close Provenance & MCP Inspector"
            data-testid="inspector-modal-close"
            onclick={() => onClose?.()}
          >
            <X size={14} />
          </button>
        </div>
      </div>

      <div class="min-h-0 flex-1 overflow-y-auto p-5 select-text" data-dialog-body use:scrollEdgeFade>
        <InsightsSearchInspector {initialTab} embedded />
      </div>
    </div>
  </div>
{/if}
