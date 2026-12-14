<script lang="ts">
  import { AlertTriangle, Code2, ExternalLink, GitCommitHorizontal, X } from "@lucide/svelte";
  import { shortHash } from "../format";
  import {
    detectLanguageFromPath,
    tokenClass,
    tokenizeLineWithCarry,
    type LineCarry,
    type SyntaxToken,
  } from "../files/syntaxHighlight";
  import type { SymbolHoverState } from "../codeintel/symbolHover";
  import { LAYERS } from "../ui/layers";
  import Skeleton from "./Skeleton.svelte";

  interface Props {
    state: SymbolHoverState;
    onClose: () => void;
    onOpenInCode?: (filePath: string, line: number) => void;
    onPointerEnter?: () => void;
    onPointerLeave?: () => void;
  }

  let { state, onClose, onOpenInCode, onPointerEnter, onPointerLeave }: Props = $props();

  const CARD_WIDTH = 440;
  const CARD_EST_HEIGHT = 280;
  const VIEWPORT_PAD = 12;

  const position = $derived.by(() => {
    const vw = typeof window !== "undefined" ? window.innerWidth : 1280;
    const vh = typeof window !== "undefined" ? window.innerHeight : 800;
    const width = Math.min(CARD_WIDTH, Math.max(260, vw - VIEWPORT_PAD * 2));
    const anchorHeight = state.anchor.height ?? 18;
    const left = Math.max(VIEWPORT_PAD, Math.min(state.anchor.x, vw - width - VIEWPORT_PAD));
    const belowY = state.anchor.y + anchorHeight + 6;
    const fitsBelow = belowY + CARD_EST_HEIGHT <= vh - VIEWPORT_PAD;
    const top = fitsBelow
      ? belowY
      : Math.max(VIEWPORT_PAD, state.anchor.y - CARD_EST_HEIGHT - 6);
    return { left, top, width };
  });

  const tokenizedSnippet = $derived.by((): Array<{ lineNo: number; tokens: SyntaxToken[] }> => {
    if (state.result.status !== "ready" || !state.result.data.snippet) return [];
    const { data } = state.result;
    const lang = detectLanguageFromPath(data.filePath);
    const rawLines = data.snippet.split("\n");
    let carry: LineCarry = null;
    return rawLines.map((lineText, idx) => {
      const res = tokenizeLineWithCarry(lineText, lang, carry);
      carry = res.carry;
      return {
        lineNo: data.startLine + idx,
        tokens: res.tokens,
      };
    });
  });

  function formatRefLabel(ref: string): string {
    if (!ref || ref === "HEAD") return "HEAD";
    return /^[0-9a-f]{12,40}$/i.test(ref) ? shortHash(ref) : ref;
  }
</script>

<!-- Justified: pointerenter/pointerleave keep the hover card open while the pointer moves over it, and Escape dismissal is also available via the close button and window keydown. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  role={state.pinned ? "dialog" : "tooltip"}
  aria-label={state.pinned
    ? `Definition peek for ${state.symbolName}`
    : `Symbol preview for ${state.symbolName}`}
  data-testid={state.pinned ? "symbol-peek-popover" : "symbol-hover-card"}
  class="fixed rounded-xl border border-edge bg-surface text-textPrimary shadow-pop overflow-hidden"
  style="left: {position.left}px; top: {position.top}px; width: {position.width}px; z-index: {state.pinned ? LAYERS.MENU : LAYERS.TOOLTIP};"
  onpointerenter={onPointerEnter}
  onpointerleave={onPointerLeave}
  onkeydown={(e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  }}
>
  {#if state.result.status === "loading"}
    <div class="p-3 space-y-2">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-1.5 min-w-0 font-mono text-xs font-semibold">
          <Code2 size={13} class="shrink-0 text-accent" />
          <span class="truncate">{state.symbolName}</span>
        </div>
        {#if state.pinned}
          <button
            type="button"
            class="gp-icon-btn shrink-0"
            data-size="sm"
            aria-label="Close definition peek"
            onclick={onClose}
          >
            <X size={13} />
          </button>
        {/if}
      </div>
      <Skeleton variant="text" count={3} />
    </div>
  {:else if state.result.status === "ready"}
    {@const data = state.result.data}
    <div class="flex items-start justify-between gap-2 px-3 py-2 bg-background/60">
      <div class="min-w-0 flex-1 space-y-0.5">
        <div class="flex items-center gap-1.5 flex-wrap">
          <Code2 size={13} class="shrink-0 text-accent" />
          <span class="font-mono text-xs font-semibold text-textPrimary break-all">
            {data.symbolName}
          </span>
          <span class="gp-chip" data-tone="neutral">{data.kind}</span>
        </div>
        <div class="font-mono text-micro text-textMuted truncate" title={`${data.filePath}:${data.startLine}`}>
          {data.filePath}:{data.startLine}{data.endLine > data.startLine ? `-${data.endLine}` : ""}
        </div>
      </div>
      <div class="flex items-center gap-1 shrink-0">
        {#if onOpenInCode}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="symbol-peek-open-code"
            onclick={() => onOpenInCode?.(data.filePath, data.startLine)}
          >
            <ExternalLink size={11} />
            <span>Open in Code tab</span>
          </button>
        {/if}
        {#if state.pinned}
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Close definition peek"
            data-testid="symbol-peek-close"
            onclick={onClose}
          >
            <X size={13} />
          </button>
        {/if}
      </div>
    </div>

    {#if data.headMatches === false}
      <div
        class="flex items-center gap-1.5 bg-warn/10 px-3 py-1.5 text-micro text-textPrimary"
        data-testid="symbol-peek-stale-notice"
      >
        <AlertTriangle size={12} class="shrink-0 text-warn" />
        <span class="min-w-0">
          {#if data.indexedHeadSha}
            Index is at <span class="font-mono">{formatRefLabel(data.indexedHeadSha)}</span>, not
            <span class="font-mono">{formatRefLabel(data.requestedRef)}</span> — showing best indexed match.
          {:else}
            Index does not match <span class="font-mono">{formatRefLabel(data.requestedRef)}</span> — showing best indexed match.
          {/if}
        </span>
      </div>
    {/if}

    {#if tokenizedSnippet.length > 0}
      <div class="max-h-52 overflow-auto bg-background px-2 py-1.5 font-mono text-micro leading-[18px]">
        {#each tokenizedSnippet as row (row.lineNo)}
          <div class="flex items-baseline whitespace-pre">
            <span class="w-9 shrink-0 select-none pr-2 text-right tabular-nums text-faint">{row.lineNo}</span>
            <span class="min-w-0 flex-1">
              {#each row.tokens as tok}
                <span class={tokenClass(tok.type)}>{tok.text}</span>
              {/each}
            </span>
          </div>
        {/each}
        {#if data.snippetTruncated}
          <div class="pl-9 pt-1 text-micro italic text-textMuted">… snippet truncated</div>
        {/if}
      </div>
    {:else}
      <div class="px-3 py-2 text-micro italic text-textMuted">
        No source snippet available for this symbol.
      </div>
    {/if}

    <div class="flex flex-wrap items-center justify-between gap-2 bg-surface px-3 py-1.5 text-micro text-textMuted">
      <div class="flex items-center gap-1.5 flex-wrap">
        <span class="gp-chip" data-tone={data.callerCount > 0 ? "accent" : "neutral"} data-testid="symbol-peek-callers">
          {data.callerCount}{data.callersIncomplete ? "+" : ""} {data.callerCount === 1 ? "caller" : "callers"}
        </span>
        <span class="gp-chip" data-tone="neutral" data-testid="symbol-peek-callees">
          {data.calleeCount}{data.calleesIncomplete ? "+" : ""} {data.calleeCount === 1 ? "callee" : "callees"}
        </span>
      </div>
      {#if !state.pinned}
        <span class="text-micro text-textMuted">Cmd/Ctrl+click to pin</span>
      {/if}
    </div>

    {#if state.pinned && data.sampleCallers.length > 0}
      <div class="bg-background/50 px-3 py-1.5 space-y-1">
        <div class="text-micro font-medium text-textMuted">Sample callers</div>
        <div class="space-y-0.5 max-h-24 overflow-auto">
          {#each data.sampleCallers as edge}
            <div class="flex items-center gap-1.5 font-mono text-micro text-textPrimary/90 truncate">
              <GitCommitHorizontal size={11} class="shrink-0 text-textMuted" />
              <span class="truncate">{edge.source_symbol}</span>
              <span class="text-textMuted truncate">({edge.source_file})</span>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {:else if state.result.status === "not_found"}
    <div class="flex items-center justify-between gap-2 px-3 py-2 text-micro text-textMuted">
      <span>No DevMap definition found for <span class="font-mono text-textPrimary">{state.result.symbolName}</span>.</span>
      {#if state.pinned}
        <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label="Close definition peek" onclick={onClose}>
          <X size={13} />
        </button>
      {/if}
    </div>
  {:else if state.result.status === "unavailable"}
    <div class="flex items-center justify-between gap-2 px-3 py-2 text-micro text-textMuted">
      <span>{state.result.reason}</span>
      {#if state.pinned}
        <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label="Close definition peek" onclick={onClose}>
          <X size={13} />
        </button>
      {/if}
    </div>
  {:else if state.result.status === "error"}
    <div class="flex items-center justify-between gap-2 px-3 py-2 text-micro text-danger">
      <span class="min-w-0 truncate">{state.result.error}</span>
      {#if state.pinned}
        <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label="Close definition peek" onclick={onClose}>
          <X size={13} />
        </button>
      {/if}
    </div>
  {/if}
</div>
