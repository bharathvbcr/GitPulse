<script lang="ts">
  import { ArrowDownLeft, ArrowUpRight, AlertTriangle } from "@lucide/svelte";
  import type { SymbolHoverState } from "../codeintel/inlineNavigation";
  import { detectLanguageFromPath, tokenClass, tokenizeLine } from "../files/syntaxHighlight";
  import { shortHash } from "../format";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";

  interface Props {
    state: SymbolHoverState | null;
    anchorRect: DOMRect | null;
    onInspect?: (symbolName: string) => void;
    onPointerEnter?: () => void;
    onPointerLeave?: () => void;
  }

  let {
    state: hoverState,
    anchorRect,
    onInspect,
    onPointerEnter,
    onPointerLeave,
  }: Props = $props();

  const CARD_WIDTH = 440;
  const VIEWPORT_MARGIN = 12;

  const positionStyle = $derived.by(() => {
    if (!anchorRect || typeof window === "undefined") {
      return "top: 16px; left: 16px;";
    }
    const maxLeft = Math.max(VIEWPORT_MARGIN, window.innerWidth - CARD_WIDTH - VIEWPORT_MARGIN);
    const left = Math.min(Math.max(VIEWPORT_MARGIN, anchorRect.left), maxLeft);
    const belowSpace = window.innerHeight - anchorRect.bottom;
    const placeAbove = belowSpace < 220 && anchorRect.top > 220;
    const top = placeAbove
      ? Math.max(VIEWPORT_MARGIN, anchorRect.top - 8)
      : Math.min(window.innerHeight - VIEWPORT_MARGIN, anchorRect.bottom + 6);
    const transform = placeAbove ? "translateY(-100%)" : "none";
    return `top: ${Math.round(top)}px; left: ${Math.round(left)}px; transform: ${transform}; z-index: ${LAYERS.TOOLTIP};`;
  });

  const preview = $derived(hoverState?.state === "ready" ? hoverState.preview : null);
  const snippetLang = $derived(preview ? detectLanguageFromPath(preview.file_path) : "plaintext");
  const snippetLines = $derived.by(() => {
    if (!preview || !preview.snippet) return [];
    const start = Math.max(1, preview.snippet_start_line || preview.span_start_line || 1);
    return preview.snippet.split("\n").map((text, idx) => ({
      lineNo: start + idx,
      tokens: tokenizeLine(text, snippetLang),
    }));
  });
</script>

{#if hoverState && anchorRect}
  <!-- Justified: hover card listens for pointer enter/leave so moving onto the card keeps it open. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    use:portal
    class="fixed w-[440px] max-w-[calc(100vw-24px)] rounded-xl border border-edge bg-surface shadow-xl text-xs font-sans overflow-hidden"
    style={positionStyle}
    role="tooltip"
    data-testid="symbol-hover-card"
    onpointerenter={() => onPointerEnter?.()}
    onpointerleave={() => onPointerLeave?.()}
  >
    {#if hoverState.state === "loading"}
      <div class="px-3 py-2 text-meta text-textMuted font-mono">
        Inspecting <span class="text-textPrimary">{hoverState.target.symbolName}</span>…
      </div>
    {:else if hoverState.state === "error"}
      <div class="px-3 py-2 text-meta text-danger">
        {hoverState.error}
      </div>
    {:else if preview && (!preview.available || !preview.found)}
      <div class="px-3 py-2 text-meta text-textMuted">
        {#if !preview.available}
          {preview.reason || "DevMap index unavailable for symbol preview."}
        {:else}
          No DevMap definition found for <span class="font-mono text-textPrimary">{hoverState.target.symbolName}</span>.
        {/if}
      </div>
    {:else if preview}
      <div class="px-3 py-2 bg-surfaceHover/60 space-y-1">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-1.5 min-w-0">
            <span class="font-mono font-semibold text-textPrimary truncate">{preview.symbol_name}</span>
            {#if preview.kind}
              <span class="gp-chip shrink-0" data-tone="neutral">{preview.kind}</span>
            {/if}
          </div>
          <div class="flex items-center gap-2 shrink-0 font-mono text-micro text-textMuted">
            <span class="inline-flex items-center gap-0.5" title="Callers">
              <ArrowDownLeft size={11} class="text-accent" />
              {preview.caller_count}{preview.callers_walk_incomplete ? "+" : ""}
            </span>
            <span class="inline-flex items-center gap-0.5" title="Callees">
              <ArrowUpRight size={11} class="text-accent" />
              {preview.callee_count}{preview.callees_walk_incomplete ? "+" : ""}
            </span>
          </div>
        </div>
        <div class="flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
          <span class="truncate">{preview.file_path}:{preview.span_start_line}</span>
          {#if !preview.head_matches}
            <span
              class="inline-flex items-center gap-1 shrink-0 text-warn"
              title={preview.reason ?? "Indexed generation differs from requested ref"}
              data-testid="symbol-hover-head-mismatch"
            >
              <AlertTriangle size={11} />
              {#if preview.generation_head_sha}
                idx @{shortHash(preview.generation_head_sha)}
              {:else}
                ref differs
              {/if}
            </span>
          {/if}
        </div>
      </div>

      {#if snippetLines.length > 0}
        <div class="max-h-52 overflow-auto bg-background px-2 py-1.5 font-mono text-micro leading-[17px]">
          {#each snippetLines as row (row.lineNo)}
            <div class="flex items-baseline whitespace-pre">
              <span class="w-9 shrink-0 pr-2 text-right select-none text-textMuted/60">{row.lineNo}</span>
              <span class="min-w-0 flex-1"
                >{#each row.tokens as tok, tokIdx (tokIdx)}<span class={tokenClass(tok.type)}>{tok.text}</span>{/each}</span
              >
            </div>
          {/each}
          {#if preview.snippet_truncated}
            <div class="pl-9 pt-0.5 text-micro text-textMuted italic">… truncated</div>
          {/if}
        </div>
      {/if}

      <div class="px-3 py-1.5 bg-surfaceHover/40 flex items-center justify-between gap-2 text-micro text-textMuted">
        <span>Click with Ctrl/Cmd or press F12 to inspect in drawer</span>
        {#if onInspect}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            onclick={() => onInspect(preview.symbol_name)}
          >
            Inspect
          </button>
        {/if}
      </div>
    {/if}
  </div>
{/if}
