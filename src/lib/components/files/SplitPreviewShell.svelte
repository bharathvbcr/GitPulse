<script module lang="ts">
  import type {
    PreviewLayout,
    PreviewSplitDirection,
    PreviewViewMode,
  } from "../../files/previewLayout";

  export interface SplitPreviewShellContext {
    readonly viewMode: PreviewViewMode;
    readonly liveAutoUpdate: boolean;
    readonly hasPendingPausedEdit: boolean;
    readonly layout: PreviewLayout;
    readonly effectiveSplitDirection: PreviewSplitDirection;
    readonly canToggleSplitDirection: boolean;
    readonly splitRatio: number;
    readonly splitVerticalRatio: number;
    readonly isDraggingSplit: boolean;
    readonly viewportWidth: number;
    readonly viewportHeight: number;
    setMode: (next: PreviewViewMode, fromUser?: boolean) => void;
    toggleLiveUpdates: () => void;
    refreshPreview: () => void;
  }
</script>

<script lang="ts">
  import { tick, untrack, type Snippet } from "svelte";
  import { get } from "svelte/store";
  import {
    Eye,
    Code,
    Columns,
    Rows2,
    RotateCw,
    Pause,
    Play,
  } from "@lucide/svelte";
  import { observeResize } from "../../dom/observeResize";
  import { consumeReveal, REVEAL_TTL_MS, revealRequest } from "../../files/revealRequests";
  import {
    fileSearchControl,
    triggerFileSearch,
    type FileSearchController,
  } from "../../files/fileSearchTarget";
  import {
    resolvePreviewLayout,
    resolvePreviewSplitDirection,
  } from "../../files/previewLayout";
  import type { PreviewModeStore, PreviewViewModeRequest } from "../../files/previewModeStore";
  import type { LineEnding } from "../../files/types";
  import CodeViewer from "./CodeViewer.svelte";
  import ScrollCue from "../ScrollCue.svelte";

  const CONTAINER_CLASSES = {
    html: {
      root: "@container/htmlview",
      toolbarRow:
        "flex items-center justify-between gap-1.5 @md/htmlview:gap-2 px-2 @md/htmlview:px-3 py-1.5 min-w-max w-full",
      toolbarRight: "flex items-center gap-1 @md/htmlview:gap-1.5 shrink-0",
      modeBtnInline:
        "gp-seg-btn flex items-center gap-1 @md/htmlview:gap-1.5 px-2! @md/htmlview:px-2.5!",
      modeLabelStacked: "hidden @3xs/htmlview:inline truncate",
    },
    svg: {
      root: "@container/svgview",
      toolbarRow:
        "flex items-center justify-between gap-1.5 @md/svgview:gap-2 px-2 @md/svgview:px-3 py-1.5 min-w-max w-full",
      toolbarRight: "flex items-center gap-1 @md/svgview:gap-1.5 shrink-0",
      modeBtnInline:
        "gp-seg-btn flex items-center gap-1 @md/svgview:gap-1.5 px-2! @md/svgview:px-2.5!",
      modeLabelStacked: "hidden @3xs/svgview:inline truncate",
    },
  } as const;

  let {
    prefix,
    formatLabel,
    previewTitle,
    splitVerticalTitle,
    splitHorizontalTitle,
    codeTitle,
    refreshAriaLabel,
    refreshTitle,
    isRefreshing = false,
    filePath,
    repoPath,
    sourceContent,
    rawContent,
    eol = null,
    invalidUtf8Bytes = 0,
    diskBase = null,
    readOnly = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    onSendSelectionToAgent,
    modeStore,
    initialSplitDirection = "horizontal",
    onFileSwitch,
    onSplitDirectionChange,
    onRefresh,
    previewedContent = $bindable(""),
    viewMode = $bindable<PreviewViewMode>("preview"),
    liveAutoUpdate = $bindable(true),
    viewportWidth = $bindable(0),
    viewportHeight = $bindable(0),
    splitRatio = $bindable(50),
    splitVerticalRatio = $bindable(50),
    isDraggingSplit = $bindable(false),
    viewerRootEl = $bindable<HTMLDivElement | undefined>(undefined),
    toolbarLeft,
    toolbarRight,
    inspector,
    previewPane,
  }: {
    prefix: "html" | "svg";
    formatLabel: string;
    previewTitle: string;
    splitVerticalTitle: string;
    splitHorizontalTitle: string;
    codeTitle: string;
    refreshAriaLabel: string;
    refreshTitle: string;
    isRefreshing?: boolean;
    filePath: string;
    repoPath: string | null;
    sourceContent: string;
    rawContent: string;
    eol?: LineEnding | null;
    invalidUtf8Bytes?: number;
    diskBase?: string | null;
    readOnly?: boolean;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    onSendSelectionToAgent?: (reference: string) => void;
    modeStore: PreviewModeStore;
    initialSplitDirection?: PreviewSplitDirection;
    onFileSwitch?: (info: {
      repo: string | null;
      filePath: string;
      mode: PreviewViewMode;
      explicit: boolean;
    }) => void;
    onSplitDirectionChange?: (direction: PreviewSplitDirection) => void;
    onRefresh?: () => void;
    previewedContent?: string;
    viewMode?: PreviewViewMode;
    liveAutoUpdate?: boolean;
    viewportWidth?: number;
    viewportHeight?: number;
    splitRatio?: number;
    splitVerticalRatio?: number;
    isDraggingSplit?: boolean;
    viewerRootEl?: HTMLDivElement | undefined;
    toolbarLeft: Snippet<[SplitPreviewShellContext]>;
    toolbarRight: Snippet<[SplitPreviewShellContext]>;
    inspector?: Snippet<[SplitPreviewShellContext]>;
    previewPane: Snippet<[SplitPreviewShellContext]>;
  } = $props();

  const RERENDER_DELAY_MS = 150;
  let lastHandledModeNonce = 0;

  function resolveInitialMode(
    repo: string | null,
    path: string,
  ): { mode: PreviewViewMode; explicit: boolean } {
    const matched = modeStore.matchViewMode(get(modeStore.request), repo, path);
    if (matched) {
      lastHandledModeNonce = matched.nonce;
      modeStore.rememberViewMode(repo, path, matched.mode);
      return { mode: matched.mode, explicit: true };
    }
    const recalled = modeStore.recalledViewMode(repo, path);
    if (recalled) return { mode: recalled, explicit: false };
    return { mode: "preview", explicit: false };
  }

  const initialChoice = untrack(() => resolveInitialMode(repoPath, filePath));
  viewMode = initialChoice.mode;
  previewedContent = untrack(() => rawContent);

  let lastHandledRevealSeq = untrack(() =>
    initialChoice.explicit && initialChoice.mode === "preview" ? (revealTarget?.seq ?? 0) : 0,
  );
  let preferredSplitDirection = $state<PreviewSplitDirection>(untrack(() => initialSplitDirection));
  let pendingModeRequest = $state<PreviewViewModeRequest | null>(
    untrack(() => get(modeStore.request)),
  );

  let toolbarEl: HTMLDivElement | undefined = $state();
  let viewportEl: HTMLDivElement | undefined = $state();
  let splitHostEl: HTMLDivElement | undefined = $state();
  let stopSplitDrag: (() => void) | null = null;
  let shownFileKey: string | null = null;

  const hasPendingPausedEdit = $derived(!liveAutoUpdate && previewedContent !== rawContent);
  const containerClasses = $derived(CONTAINER_CLASSES[prefix]);

  function setMode(next: PreviewViewMode, fromUser = true) {
    viewMode = next;
    modeStore.rememberViewMode(repoPath, filePath, next);
    if (fromUser) {
      modeStore.clearViewModeIfMatches(repoPath, filePath);
    }
  }

  function toggleSplitDirection() {
    const next: PreviewSplitDirection =
      preferredSplitDirection === "horizontal" ? "vertical" : "horizontal";
    preferredSplitDirection = next;
    onSplitDirectionChange?.(next);
  }

  function refreshPreview() {
    previewedContent = rawContent;
    onRefresh?.();
  }

  function toggleLiveUpdates() {
    liveAutoUpdate = !liveAutoUpdate;
    if (liveAutoUpdate && previewedContent !== rawContent) {
      previewedContent = rawContent;
    }
  }

  $effect(() => {
    const store = modeStore.request;
    return store.subscribe((value) => {
      pendingModeRequest = value;
    });
  });

  // Apply one-shot mode overrides (right-click "Open as Preview" / "Open Code & Preview" /
  // "Open in editor") non-destructively via nonce tracking so concurrently mounted hosts
  // (FileViewer + TerminalFilePane) never steal a right-click request from one another.
  $effect(() => {
    const req = pendingModeRequest;
    const repo = repoPath;
    const file = filePath;
    if (!req) return;
    untrack(() => {
      const matched = modeStore.matchViewMode(req, repo, file);
      if (matched && matched.nonce > lastHandledModeNonce) {
        lastHandledModeNonce = matched.nonce;
        setMode(matched.mode, false);
        if (matched.mode === "preview") {
          lastHandledRevealSeq = Math.max(lastHandledRevealSeq, revealTarget?.seq ?? 0);
          consumeReveal(file);
        }
      }
    });
  });

  // Switching to a different file or repository recalls its last mode (or defaults to preview)
  // unless an explicit mode request is waiting for it.
  let trackedFileKey = untrack(() => `${repoPath ?? ""}\0${filePath}`);
  $effect(() => {
    const repo = repoPath;
    const file = filePath;
    const key = `${repo ?? ""}\0${file}`;
    if (key === trackedFileKey) return;
    trackedFileKey = key;
    untrack(() => {
      const choice = resolveInitialMode(repo, file);
      viewMode = choice.mode;
      modeStore.rememberViewMode(repo, file, choice.mode);
      lastHandledRevealSeq =
        choice.explicit && choice.mode === "preview" ? (revealTarget?.seq ?? 0) : 0;
      onFileSwitch?.({ repo, filePath: file, mode: choice.mode, explicit: choice.explicit });
    });
  });

  // A fresh line reveal (terminal link with `:line` or search jump) switches out of
  // pure Preview so CodeViewer can scroll to the requested line; Split already mounts it.
  // Stale `revealTarget` objects whose `seq` was already handled or superseded by an
  // explicit "Open as Preview" request do not hijack Preview mode.
  $effect(() => {
    const req = $revealRequest;
    const target = revealTarget;
    const file = filePath;
    untrack(() => {
      const hasFreshTarget =
        target !== null && target.line !== null && target.seq > lastHandledRevealSeq;
      const now = Date.now();
      const isStoreRevealExpired = req !== null && now - req.at > REVEAL_TTL_MS;
      if (isStoreRevealExpired) {
        consumeReveal(file, now);
      }
      const hasStoreReveal = req !== null && !isStoreRevealExpired && req.path === file;
      if (!hasFreshTarget && !hasStoreReveal) return;
      if (hasFreshTarget && target) {
        lastHandledRevealSeq = target.seq;
      }
      if (viewMode === "preview") {
        modeStore.clearViewModeIfMatches(repoPath, file);
        setMode("code", false);
      }
    });
  });

  // Debounce live preview updates while typing in Split mode; update immediately on
  // file/worktree switch, first load, or manual Refresh.
  $effect(() => {
    const content = rawContent;
    const repo = repoPath;
    const file = filePath;
    const live = liveAutoUpdate;
    const fileKey = `${repo ?? ""}\0${file}`;
    if (shownFileKey !== fileKey) {
      shownFileKey = fileKey;
      previewedContent = content;
      return;
    }
    if (!live) return;
    const timer = setTimeout(() => {
      previewedContent = content;
    }, RERENDER_DELAY_MS);
    return () => clearTimeout(timer);
  });

  $effect(() => {
    const el = viewportEl;
    if (!el) return;
    const sync = (w: number, h: number) => {
      viewportWidth = Number.isFinite(w) && w > 0 ? w : 0;
      viewportHeight = Number.isFinite(h) && h > 0 ? h : 0;
    };
    sync(el.clientWidth, el.clientHeight);
    return observeResize(el, (entries) => {
      const rect = entries.find((entry) => entry.target === el)?.contentRect ?? entries[0]?.contentRect;
      if (rect) sync(rect.width, rect.height);
    });
  });

  // In Preview mode, ⌘F / ⌘G opens Split mode (keeping live preview beside source)
  // and delegates immediately to CodeViewer's inline Find / Go-to-Line bar.
  const previewSearchController = $derived<FileSearchController | null>(
    viewMode === "preview"
      ? {
          canGoToLine: true,
          openFind(seed?: string) {
            setMode("split");
            void tick().then(() => {
              if (viewerRootEl) triggerFileSearch(viewerRootEl, "find", seed);
            });
          },
          openLine() {
            setMode("split");
            void tick().then(() => {
              if (viewerRootEl) triggerFileSearch(viewerRootEl, "line");
            });
          },
        }
      : null,
  );

  const layout = $derived(resolvePreviewLayout(viewportWidth));
  const splitChoice = $derived(
    resolvePreviewSplitDirection(viewportWidth, preferredSplitDirection),
  );
  const effectiveSplitDirection = $derived(splitChoice.direction);
  const canToggleSplitDirection = $derived(splitChoice.canToggle);
  const modeButtonClass = $derived(
    layout.toolbar === "stacked"
      ? "gp-seg-btn flex flex-1 min-w-0 items-center justify-center gap-1 px-2!"
      : containerClasses.modeBtnInline,
  );
  const modeLabelClass = $derived(
    layout.toolbar === "stacked" ? containerClasses.modeLabelStacked : "",
  );

  const shellContext = $derived<SplitPreviewShellContext>({
    viewMode,
    liveAutoUpdate,
    hasPendingPausedEdit,
    layout,
    effectiveSplitDirection,
    canToggleSplitDirection,
    splitRatio,
    splitVerticalRatio,
    isDraggingSplit,
    viewportWidth,
    viewportHeight,
    setMode,
    toggleLiveUpdates,
    refreshPreview,
  });

  function startSplitDrag(event: PointerEvent, axis: "horizontal" | "vertical") {
    if (event.button !== 0 || !splitHostEl) return;
    event.preventDefault();
    stopSplitDrag?.();
    const host = splitHostEl;
    isDraggingSplit = true;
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
      isDraggingSplit = false;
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

  function handleSplitSashKeydown(event: KeyboardEvent, axis: "horizontal" | "vertical") {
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

{#snippet modeSwitch()}
  <div
    class="gp-segmented"
    role="group"
    aria-label={`${formatLabel} view mode`}
    {...{ [`data-${prefix}-modes`]: layout.toolbar }}
  >
    <button
      type="button"
      onclick={() => setMode("preview")}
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
      onclick={() => setMode("split")}
      aria-pressed={viewMode === "split"}
      aria-label="Code and Preview"
      class={modeButtonClass}
      data-active={viewMode === "split"}
      data-testid={`${prefix}-mode-split`}
      title={effectiveSplitDirection === "vertical" ? splitVerticalTitle : splitHorizontalTitle}
    >
      {#if effectiveSplitDirection === "vertical"}
        <Rows2 size={12} />
      {:else}
        <Columns size={12} />
      {/if}
      <span class={modeLabelClass}>Split</span>
    </button>

    <button
      type="button"
      onclick={() => setMode("code")}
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
{/snippet}

<div
  bind:this={viewerRootEl}
  use:fileSearchControl={previewSearchController}
  class="{containerClasses.root} flex-1 flex flex-col h-full w-full bg-background font-sans text-xs min-h-0 min-w-0 overflow-hidden select-text relative"
  {...{ [`data-${prefix}-viewer-layout`]: layout.mode }}
  data-testid={`${prefix}-preview-viewer`}
>
  <!-- Top Toolbar (sits on page ground, matches MarkDevViewer) -->
  <div
    class="relative shrink-0 select-none"
    data-tip-place="above"
    data-split-preview-toolbar
    {...{ [`data-${prefix}-toolbar`]: "" }}
  >
    <div bind:this={toolbarEl} class="gp-header-scroll">
      <div class={containerClasses.toolbarRow}>
        {@render toolbarLeft(shellContext)}

        <!-- Center: Mode Switcher when wide enough -->
        {#if layout.toolbar === "inline"}
          {@render modeSwitch()}
        {/if}

        <!-- Right: Split Orientation, Live Toggle, Refresh & Format Actions -->
        <div class={containerClasses.toolbarRight}>
          {#if viewMode === "split" && canToggleSplitDirection}
            <button
              type="button"
              onclick={toggleSplitDirection}
              aria-pressed={effectiveSplitDirection === "vertical"}
              aria-label={effectiveSplitDirection === "horizontal"
                ? "Stack split panes vertically (code above preview)"
                : "Place split panes side by side (code beside preview)"}
              title={effectiveSplitDirection === "horizontal"
                ? "Stack panes vertically for a full-width preview"
                : "Place code and preview side by side"}
              data-testid={`${prefix}-split-orientation-toggle`}
              class="gp-icon-btn {effectiveSplitDirection === 'vertical' ? 'text-accent bg-accent/15' : ''}"
              data-size="sm"
            >
              {#if effectiveSplitDirection === "horizontal"}
                <Rows2 size={12} />
              {:else}
                <Columns size={12} />
              {/if}
            </button>
          {/if}

          {#if viewMode !== "code"}
            <button
              type="button"
              onclick={toggleLiveUpdates}
              aria-pressed={liveAutoUpdate}
              aria-label={liveAutoUpdate ? "Pause live preview updates" : "Resume live preview updates"}
              title={liveAutoUpdate ? "Pause live updates while editing" : "Resume live updates while editing"}
              data-testid={`${prefix}-live-toggle`}
              class="gp-icon-btn {liveAutoUpdate ? 'text-ok bg-ok/10' : 'text-warn bg-warn/10'}"
              data-size="sm"
            >
              {#if liveAutoUpdate}
                <Pause size={12} />
              {:else}
                <Play size={12} />
              {/if}
            </button>

            <button
              type="button"
              onclick={refreshPreview}
              aria-label={refreshAriaLabel}
              title={refreshTitle}
              data-testid={`${prefix}-refresh-btn`}
              class="gp-icon-btn"
              data-size="sm"
            >
              <RotateCw size={12} class={isRefreshing ? "animate-spin" : ""} />
            </button>
          {/if}

          {@render toolbarRight(shellContext)}
        </div>
      </div>
    </div>
    <ScrollCue target={toolbarEl} axis="x" />
    {#if layout.toolbar === "stacked"}
      <div
        class="grid px-2 pb-1.5"
        data-split-preview-mode-row
        {...{ [`data-${prefix}-mode-row`]: "" }}
      >
        {@render modeSwitch()}
      </div>
    {/if}
  </div>

  <!-- Optional Collapsible Inspector -->
  {#if inspector}
    {@render inspector(shellContext)}
  {/if}

  <!-- Main Workspace -->
  <div
    bind:this={viewportEl}
    class="flex-1 flex flex-row min-h-0 min-w-0 overflow-hidden relative"
  >
    {#if viewMode === "preview"}
      {@render previewPane(shellContext)}
    {:else if viewMode === "code"}
      <div class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] flex-1 min-h-0 min-w-0 overflow-hidden">
        <CodeViewer
          {filePath}
          content={sourceContent}
          {eol}
          {invalidUtf8Bytes}
          {diskBase}
          {readOnly}
          {draftContent}
          {dirty}
          {onSave}
          {onDraftChange}
          {onRequestDiscard}
          {revealTarget}
          {onSendSelectionToAgent}
        />
      </div>
    {:else}
      <!-- Split View: Side-by-side or stacked (user-toggleable when wide, stacked when narrow) — both with draggable split sash -->
      <div
        bind:this={splitHostEl}
        class="flex-1 flex {effectiveSplitDirection === 'vertical'
          ? 'flex-col overflow-hidden'
          : 'flex-row overflow-hidden'} min-h-0 min-w-0"
        {...{ [`data-${prefix}-split`]: effectiveSplitDirection }}
      >
        <div
          class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] overflow-hidden {effectiveSplitDirection === 'vertical'
            ? 'w-full min-w-0 min-h-0 shrink-0'
            : 'h-full min-h-0 min-w-0 shrink-0'}"
          style={effectiveSplitDirection === "horizontal"
            ? `width: ${splitRatio}%;`
            : `height: ${splitVerticalRatio}%;`}
          {...{ [`data-${prefix}-split-code`]: "" }}
        >
          <CodeViewer
            {filePath}
            content={sourceContent}
            {eol}
            {invalidUtf8Bytes}
            {diskBase}
            {readOnly}
            {draftContent}
            {dirty}
            {onSave}
            {onDraftChange}
            {onRequestDiscard}
            {revealTarget}
            {onSendSelectionToAgent}
          />
        </div>

        {#if effectiveSplitDirection === "horizontal"}
          <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            role="separator"
            tabindex="0"
            aria-orientation="vertical"
            aria-label={`Resize ${formatLabel} code and preview panes (double-click to reset)`}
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
            aria-label={`Resize ${formatLabel} code and preview panes vertically (double-click to reset)`}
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
          class="flex flex-col overflow-hidden {effectiveSplitDirection === 'vertical'
            ? 'flex-1 w-full min-w-0 min-h-0'
            : 'flex-1 h-full min-h-0 min-w-0'}"
          {...{ [`data-${prefix}-split-preview`]: "" }}
        >
          {@render previewPane(shellContext)}
        </div>
      </div>
    {/if}
  </div>
</div>
