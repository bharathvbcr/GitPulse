<script lang="ts">
  import { ArrowLeft, ArrowRight, ExternalLink, FileCode2, X, AlertTriangle } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    detectLanguageFromPath,
    tokenizeLineWithCarry,
    type LineCarry,
    type SupportedLanguage,
  } from "../files/syntaxHighlight";
  import {
    createSymbolHoverController,
    pickIdentifierOnLine,
    resolveSymbolDefinition,
    type SymbolHoverState,
  } from "../codeintel/inlineNavigation";
  import {
    canGoDrawerBack,
    canGoDrawerForward,
    currentDrawerLocation,
    type DrawerHistoryState,
    type DrawerLocation,
  } from "../codeintel/drawerHistory";
  import { requestReveal } from "../files/revealRequests";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { shortHash } from "../format";
  import { formatError } from "../ui/formatError";
  import { LAYERS } from "../ui/layers";
  import TokenizedCodeLine from "./TokenizedCodeLine.svelte";
  import SymbolHoverCard from "./SymbolHoverCard.svelte";
  import type { DiffSpan } from "../diff/highlight";

  interface Props {
    repoPath: string;
    history: DrawerHistoryState;
    /** Whether the parent workspace is narrower than the split threshold (collapses to overlay sheet). */
    overlay?: boolean;
    /** Initial width in px when rendered as a side-by-side split pane. */
    initialWidth?: number;
    onNavigate: (next: DrawerLocation) => void;
    onBack: () => void;
    onForward: () => void;
    onClose: () => void;
  }

  let {
    repoPath,
    history,
    overlay = false,
    initialWidth = 440,
    onNavigate,
    onBack,
    onForward,
    onClose,
  }: Props = $props();

  const location = $derived(currentDrawerLocation(history));
  const canBack = $derived(canGoDrawerBack(history));
  const canForward = $derived(canGoDrawerForward(history));

  let widthPx = $state(440);
  $effect(() => {
    widthPx = Math.max(280, Math.min(760, initialWidth));
  });

  let resizing = $state(false);
  let dragStartX = 0;
  let dragStartWidth = 440;

  function onResizePointerDown(event: PointerEvent): void {
    if (overlay) return;
    event.preventDefault();
    resizing = true;
    dragStartX = event.clientX;
    dragStartWidth = widthPx;
    const target = event.currentTarget;
    if (target instanceof HTMLElement) {
      target.setPointerCapture?.(event.pointerId);
    }
  }

  function onResizePointerMove(event: PointerEvent): void {
    if (!resizing) return;
    const delta = dragStartX - event.clientX;
    const maxW = typeof window !== "undefined" ? Math.floor(window.innerWidth * 0.65) : 760;
    widthPx = Math.max(280, Math.min(maxW, dragStartWidth + delta));
  }

  function onResizePointerUp(): void {
    resizing = false;
  }

  let content = $state<string | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let fallbackNotice = $state<string | null>(null);
  let activeLine = $state<number | null>(null);
  let scrollContainer: HTMLDivElement | undefined = $state();
  let loadGuard: AsyncGuard | null = null;
  let lastLoadedKey = "";

  // Symbol hover card inside the drawer (250 ms dwell + cancel token).
  const hoverCtrl = createSymbolHoverController();
  let hoverState = $state<SymbolHoverState | null>(null);
  let hoverAnchorRect = $state<DOMRect | null>(null);
  let hoverLeaveTimer: ReturnType<typeof setTimeout> | null = null;
  let pointerInHoverCard = false;

  $effect(() => {
    const unsub = hoverCtrl.subscribe((value) => {
      hoverState = value;
    });
    return () => {
      unsub();
      hoverCtrl.hide();
      if (hoverLeaveTimer !== null) clearTimeout(hoverLeaveTimer);
    };
  });

  function clearHoverTimer(): void {
    if (hoverLeaveTimer !== null) {
      clearTimeout(hoverLeaveTimer);
      hoverLeaveTimer = null;
    }
  }

  function handleSymbolHover(symbolName: string, anchorEl: HTMLElement): void {
    if (!location || !repoPath) return;
    clearHoverTimer();
    hoverAnchorRect = anchorEl.getBoundingClientRect();
    hoverCtrl.show({
      repoPath,
      symbolName,
      currentFilePath: location.filePath,
      targetRef: location.targetRef,
    });
  }

  function handleSymbolLeave(): void {
    clearHoverTimer();
    hoverLeaveTimer = setTimeout(() => {
      if (!pointerInHoverCard) {
        hoverCtrl.hide();
        hoverAnchorRect = null;
      }
    }, 120);
  }

  async function jumpToSymbol(symbolName: string): Promise<void> {
    if (!location || !repoPath || !symbolName) return;
    const resolved = await resolveSymbolDefinition(
      repoPath,
      symbolName,
      location.filePath,
      location.targetRef,
    );
    if (!resolved) {
      toastStore.info(`No DevMap definition found for "${symbolName}".`);
      return;
    }
    hoverCtrl.hide();
    hoverAnchorRect = null;
    onNavigate({
      filePath: resolved.filePath,
      line: resolved.line,
      symbolName: resolved.symbolName,
      targetRef: location.targetRef,
    });
  }

  function openInCodeTab(): void {
    if (!location) return;
    requestReveal(location.filePath, location.line, 1);
    repoStore.selectFilePath(location.filePath);
    repoStore.setActiveTab("code");
  }

  // Load file content whenever location's (repoPath, filePath, targetRef) changes.
  $effect(() => {
    const loc = location;
    const repo = repoPath;
    if (!loc || !repo) {
      content = null;
      loadError = null;
      fallbackNotice = null;
      lastLoadedKey = "";
      return;
    }
    activeLine = loc.line;
    const key = `${repo}\u0000${loc.filePath}\u0000${loc.targetRef ?? ""}`;
    if (key === lastLoadedKey) {
      scrollToLine(loc.line);
      return;
    }
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    loading = true;
    loadError = null;
    fallbackNotice = null;

    void (async () => {
      try {
        const text = await invoke<string>("cmd_get_file_content", {
          repoPath: repo,
          filePath: loc.filePath,
          commitId: loc.targetRef || null,
        });
        if (!guard.isLive()) return;
        content = text;
        lastLoadedKey = key;
        scrollToLine(loc.line);
      } catch (err) {
        if (!guard.isLive()) return;
        // If a remote PR head commit is not fetched locally, degrade gracefully to working tree.
        if (loc.targetRef) {
          try {
            const fallbackText = await invoke<string>("cmd_get_file_content", {
              repoPath: repo,
              filePath: loc.filePath,
              commitId: null,
            });
            if (!guard.isLive()) return;
            content = fallbackText;
            lastLoadedKey = key;
            fallbackNotice = `Ref ${shortHash(loc.targetRef)} is not available locally; showing working tree.`;
            scrollToLine(loc.line);
            return;
          } catch {
            // Fall through to original error.
          }
        }
        content = null;
        loadError = formatError(err);
      } finally {
        if (guard.isLive()) loading = false;
      }
    })();

    return () => {
      guard.cancel();
    };
  });

  function scrollToLine(lineNo: number): void {
    if (typeof requestAnimationFrame === "undefined") return;
    requestAnimationFrame(() => {
      const container = scrollContainer;
      if (!container) return;
      const rowEl = container.querySelector(`[data-drawer-line="${lineNo}"]`);
      if (rowEl instanceof HTMLElement) {
        rowEl.scrollIntoView({ block: "center", behavior: "auto" });
      }
    });
  }

  const language = $derived<SupportedLanguage>(
    location ? detectLanguageFromPath(location.filePath) : "plaintext",
  );

  const MAX_DRAWER_LINES = 6000;

  const tokenizedLines = $derived.by(() => {
    if (content === null) return [];
    const raw = content.split(/\r?\n/);
    const capped = raw.slice(0, MAX_DRAWER_LINES);
    let carry: LineCarry = null;
    return capped.map((text, idx) => {
      const res = tokenizeLineWithCarry(text, language, carry);
      carry = res.carry;
      const spans: DiffSpan[] = res.tokens.map((tok) => ({
        text: tok.text,
        token: tok.type,
        changed: false,
        match: false,
      }));
      return { lineNo: idx + 1, text, spans };
    });
  });

  let pendingGd = false;
  let pendingGdTimer: ReturnType<typeof setTimeout> | null = null;

  function handleDrawerKeydown(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key === "F12") {
      const targetLineNo = activeLine ?? location?.line ?? 1;
      const row = tokenizedLines[targetLineNo - 1];
      const ident = row ? pickIdentifierOnLine(row.text, 1) : null;
      if (ident) {
        event.preventDefault();
        event.stopPropagation();
        void jumpToSymbol(ident);
      }
      return;
    }
    if (!event.metaKey && !event.ctrlKey && !event.altKey && event.key === "g") {
      pendingGd = true;
      if (pendingGdTimer !== null) clearTimeout(pendingGdTimer);
      pendingGdTimer = setTimeout(() => {
        pendingGd = false;
        pendingGdTimer = null;
      }, 800);
      return;
    }
    if (pendingGd && !event.metaKey && !event.ctrlKey && !event.altKey && event.key === "d") {
      pendingGd = false;
      if (pendingGdTimer !== null) {
        clearTimeout(pendingGdTimer);
        pendingGdTimer = null;
      }
      const targetLineNo = activeLine ?? location?.line ?? 1;
      const row = tokenizedLines[targetLineNo - 1];
      const ident = row ? pickIdentifierOnLine(row.text, 1) : null;
      if (ident) {
        event.preventDefault();
        event.stopPropagation();
        void jumpToSymbol(ident);
      }
    }
  }
</script>

{#if location}
  <!-- Justified: drawer container listens for F12 / gd / Escape keyboard navigation while focused. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <aside
    class="flex flex-col min-h-0 bg-surface text-xs {overlay
      ? 'absolute inset-y-0 right-0 w-full max-w-[92%] shadow-2xl'
      : 'relative shrink-0 h-full shadow-sm'}"
    style={overlay
      ? `z-index: ${LAYERS.MODAL};`
      : `width: ${widthPx}px;`}
    aria-label="In-diff code inspector drawer"
    data-testid="in-diff-code-drawer"
    data-mode={overlay ? "overlay" : "split"}
    tabindex="-1"
    onkeydown={handleDrawerKeydown}
  >
    {#if !overlay}
      <!-- Justified: pointer resize handle for split pane width. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="absolute inset-y-0 -left-1 w-2 cursor-col-resize hover:bg-accent/40 transition-colors"
        style="z-index: {LAYERS.STICKY};"
        title="Drag to resize inspector drawer"
        data-testid="drawer-resize-handle"
        onpointerdown={onResizePointerDown}
        onpointermove={onResizePointerMove}
        onpointerup={onResizePointerUp}
        onpointercancel={onResizePointerUp}
      ></div>
    {/if}

    <div class="shrink-0 flex items-center justify-between gap-2 px-2.5 py-1.5 bg-surfaceHover/60">
      <div class="flex items-center gap-1 min-w-0">
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          disabled={!canBack}
          title="Back in drawer history"
          aria-label="Navigate back in code drawer"
          data-testid="drawer-back-btn"
          onclick={onBack}
        >
          <ArrowLeft size={13} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          disabled={!canForward}
          title="Forward in drawer history"
          aria-label="Navigate forward in code drawer"
          data-testid="drawer-forward-btn"
          onclick={onForward}
        >
          <ArrowRight size={13} />
        </button>
        <FileCode2 size={13} class="shrink-0 text-accent ml-1" />
        <span class="font-mono text-micro text-textPrimary truncate" title={`${location.filePath}:${location.line}`}>
          {location.filePath}:{location.line}
        </span>
        {#if location.targetRef}
          <span class="gp-chip shrink-0 font-mono" data-tone="neutral">
            @{shortHash(location.targetRef)}
          </span>
        {/if}
      </div>

      <div class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          title="Promote this file to the full Code tab"
          data-testid="drawer-open-code-tab"
          onclick={openInCodeTab}
        >
          <ExternalLink size={12} />
          <span>Open in Code tab</span>
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          title="Close inspector drawer (Esc)"
          aria-label="Close inspector drawer"
          data-testid="drawer-close-btn"
          onclick={onClose}
        >
          <X size={13} />
        </button>
      </div>
    </div>

    {#if fallbackNotice}
      <div class="shrink-0 flex items-center gap-1.5 px-2.5 py-1 bg-warn/10 text-micro text-warn">
        <AlertTriangle size={12} class="shrink-0" />
        <span class="truncate">{fallbackNotice}</span>
      </div>
    {/if}

    <div
      bind:this={scrollContainer}
      class="flex-1 min-h-0 overflow-auto bg-background font-mono text-micro leading-[18px] py-1"
    >
      {#if loading}
        <div class="px-3 py-3 text-textMuted">Loading {location.filePath}…</div>
      {:else if loadError}
        <div class="m-2 gp-notice" data-tone="danger" role="alert">{loadError}</div>
      {:else if tokenizedLines.length === 0}
        <div class="px-3 py-3 text-textMuted italic">File is empty.</div>
      {:else}
        {#each tokenizedLines as row (row.lineNo)}
          <!-- Justified: clicking a line marks it active for F12 / gd multi-hop navigation. -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <div
            data-drawer-line={row.lineNo}
            class="flex items-baseline px-1 {row.lineNo === activeLine
              ? 'bg-accent/15 ring-1 ring-inset ring-accent/40'
              : 'hover:bg-surfaceHover/40'}"
            onclick={() => (activeLine = row.lineNo)}
          >
            <span class="w-10 shrink-0 pr-2 text-right select-none text-textMuted/60">{row.lineNo}</span>
            <TokenizedCodeLine
              spans={row.spans}
              lineText={row.text}
              className="flex-1 min-w-0"
              onSymbolClick={(sym) => void jumpToSymbol(sym)}
              onSymbolHover={handleSymbolHover}
              onSymbolLeave={handleSymbolLeave}
            />
          </div>
        {/each}
      {/if}
    </div>
  </aside>

  <SymbolHoverCard
    state={hoverState}
    anchorRect={hoverAnchorRect}
    onInspect={(sym) => void jumpToSymbol(sym)}
    onPointerEnter={() => {
      pointerInHoverCard = true;
      clearHoverTimer();
    }}
    onPointerLeave={() => {
      pointerInHoverCard = false;
      handleSymbolLeave();
    }}
  />
{/if}
