<script lang="ts">
  import { tick, untrack, type Snippet } from "svelte";
  import { get } from "svelte/store";
  import {
    Eye,
    Code,
    Columns,
    Rows2,
    ExternalLink,
    Copy,
    Check,
    RotateCw,
    Pause,
    Play,
  } from "@lucide/svelte";
  import { observeResize } from "../../dom/observeResize";
  import { openInDefaultApp } from "../../desktop/openInShell";
  import { copyText } from "../../desktop/clipboard";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import { consumeReveal, REVEAL_TTL_MS, revealRequest } from "../../files/revealRequests";
  import {
    fileSearchControl,
    triggerFileSearch,
    type FileSearchController,
  } from "../../files/fileSearchTarget";
  import type { LineEnding } from "../../files/types";
  import {
    resolvePreviewLayout,
    resolvePreviewSplitDirection,
    type PreviewLayout,
    type PreviewSplitDirection,
    type PreviewViewMode,
    type PreviewViewModeStore,
  } from "../../files/previewState";
  import CodeViewer from "./CodeViewer.svelte";
  import ScrollCue from "../ScrollCue.svelte";

  export type MarkupPrefix = "html" | "svg";

  export interface MarkupShellToolbarContext {
    readonly viewMode: PreviewViewMode;
    readonly liveAutoUpdate: boolean;
    readonly showInspector: boolean;
    toggleInspector(): void;
  }

  export interface MarkupShellRightActionsContext {
    clearCopiedSource(): void;
  }

  export interface MarkupShellPreviewContext {
    readonly viewMode: PreviewViewMode;
    readonly effectiveSplitDirection: PreviewSplitDirection;
    readonly layout: PreviewLayout;
    readonly isDraggingSplit: boolean;
    readonly hasPendingPausedEdit: boolean;
    readonly viewportWidth: number;
    readonly viewportHeight: number;
    readonly splitRatio: number;
    readonly splitVerticalRatio: number;
    readonly showInspector: boolean;
    setMode(next: PreviewViewMode, fromUser?: boolean): void;
    toggleInspector(): void;
    refreshPreview(): void;
    toggleLiveUpdates(): void;
    openExternally(): Promise<void>;
  }

  export interface MarkupShellLabels {
    readonly formatName: string;
    readonly previewTitle: string;
    readonly splitVerticalTitle: string;
    readonly splitHorizontalTitle: string;
    readonly codeTitle: string;
    readonly refreshAriaLabel: string;
    readonly refreshTitle: string;
    readonly copyAriaLabel: string;
    readonly copyTitle: string;
    readonly openExternalLabel: string;
    readonly openExternalAriaLabel: string;
    readonly openExternalTitle: string;
    readonly openExternalTestId: string;
  }

  // Static class maps ensure Tailwind generates every container-query class at build time.
  const CONTAINER_CLASSES: Record<
    MarkupPrefix,
    {
      readonly root: string;
      readonly toolbarRow: string;
      readonly leftGroup: string;
      readonly rightGroup: string;
      readonly modeInlineBtn: string;
      readonly modeStackedLabel: string;
      readonly copyLabel: string;
      readonly openExternalLabel: string;
    }
  > = {
    html: {
      root: "@container/htmlview",
      toolbarRow: "gap-1.5 @md/htmlview:gap-2 px-2 @md/htmlview:px-3",
      leftGroup: "gap-1.5 @md/htmlview:gap-2",
      rightGroup: "gap-1 @md/htmlview:gap-1.5",
      modeInlineBtn:
        "gp-seg-btn flex items-center gap-1 @md/htmlview:gap-1.5 px-2! @md/htmlview:px-2.5!",
      modeStackedLabel: "hidden @3xs/htmlview:inline truncate",
      copyLabel: "hidden @xl/htmlview:inline",
      openExternalLabel: "hidden @3xl/htmlview:inline",
    },
    svg: {
      root: "@container/svgview",
      toolbarRow: "gap-1.5 @md/svgview:gap-2 px-2 @md/svgview:px-3",
      leftGroup: "gap-1.5 @md/svgview:gap-2",
      rightGroup: "gap-1 @md/svgview:gap-1.5",
      modeInlineBtn:
        "gp-seg-btn flex items-center gap-1 @md/svgview:gap-1.5 px-2! @md/svgview:px-2.5!",
      modeStackedLabel: "hidden @3xs/svgview:inline truncate",
      copyLabel: "hidden @xl/svgview:inline",
      openExternalLabel: "hidden @3xl/svgview:inline",
    },
  };

  let {
    prefix,
    modeStore,
    labels,
    filePath,
    blob,
    repoPathOverride = null,
    readOnly = false,
    codeReadOnly,
    sourceContent,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    onSendSelectionToAgent,
    isRefreshing = false,
    initialSplitDirection = "horizontal",
    onSplitDirectionChange,
    onFileChange,
    onRefresh,
    onRootKeydown,
    onCopiedSource,
    onChromeLayoutChange,
    previewedContent = $bindable(""),
    refreshNonce = $bindable(0),
    showInspector = $bindable(false),
    leftToolbar,
    extraRightActions,
    inspectorBody,
    previewControls,
    previewStage,
  }: {
    prefix: MarkupPrefix;
    modeStore: PreviewViewModeStore;
    labels: MarkupShellLabels;
    filePath: string;
    blob: {
      path: string;
      is_binary: boolean;
      is_image: boolean;
      mime: string;
      text?: string | null;
      base64?: string | null;
      invalid_utf8_bytes?: number;
      disk_base?: string | null;
      eol?: LineEnding | null;
    };
    repoPathOverride?: string | null;
    readOnly?: boolean;
    codeReadOnly?: boolean;
    sourceContent?: string;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    onSendSelectionToAgent?: (reference: string) => void;
    isRefreshing?: boolean;
    initialSplitDirection?: PreviewSplitDirection;
    onSplitDirectionChange?: (next: PreviewSplitDirection) => void;
    onFileChange?: () => void;
    onRefresh?: () => void;
    onRootKeydown?: (event: KeyboardEvent, viewMode: PreviewViewMode) => void;
    onCopiedSource?: () => void;
    onChromeLayoutChange?: () => void;
    previewedContent?: string;
    refreshNonce?: number;
    showInspector?: boolean;
    leftToolbar: Snippet<[MarkupShellToolbarContext]>;
    extraRightActions?: Snippet<[MarkupShellRightActionsContext]>;
    inspectorBody: Snippet;
    previewControls: Snippet<[MarkupShellPreviewContext]>;
    previewStage: Snippet<[MarkupShellPreviewContext]>;
  } = $props();

  const repoPath = $derived(repoPathOverride ?? $currentRepoPath);
  const resolvedSourceContent = $derived(sourceContent ?? blob.text ?? "");
  const rawContent = $derived(draftContent ?? resolvedSourceContent);
  const effectiveCodeReadOnly = $derived(codeReadOnly ?? readOnly);
  const cq = $derived(CONTAINER_CLASSES[prefix]);

  const RERENDER_DELAY_MS = 150;

  let lastHandledModeNonce = 0;

  function resolveInitialMode(
    repo: string | null,
    path: string,
  ): { mode: PreviewViewMode; explicit: boolean } {
    const matched = modeStore.match(get(modeStore.request), repo, path);
    if (matched) {
      lastHandledModeNonce = matched.nonce;
      modeStore.remember(repo, path, matched.mode);
      return { mode: matched.mode, explicit: true };
    }
    const recalled = modeStore.recall(repo, path);
    if (recalled) return { mode: recalled, explicit: false };
    return { mode: "preview", explicit: false };
  }

  const initialChoice = untrack(() => resolveInitialMode(repoPath, filePath));
  let viewMode = $state<PreviewViewMode>(initialChoice.mode);
  let lastHandledRevealSeq = untrack(() =>
    initialChoice.explicit && initialChoice.mode === "preview" ? (revealTarget?.seq ?? 0) : 0,
  );
  let liveAutoUpdate = $state(true);
  let copiedSource = $state(false);
  let splitRatio = $state(50);
  let splitVerticalRatio = $state(50);
  let preferredSplitDirection = $state<PreviewSplitDirection>(
    untrack(() => initialSplitDirection),
  );
  let isDraggingSplit = $state(false);

  let viewerRootEl: HTMLDivElement | undefined = $state();
  let toolbarEl: HTMLDivElement | undefined = $state();
  let viewportEl: HTMLDivElement | undefined = $state();
  let splitHostEl: HTMLDivElement | undefined = $state();
  let viewportWidth = $state(0);
  let viewportHeight = $state(0);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  let stopSplitDrag: (() => void) | null = null;
  let shownFileKey: string | null = null;

  const hasPendingPausedEdit = $derived(!liveAutoUpdate && previewedContent !== rawContent);

  function setMode(next: PreviewViewMode, fromUser = true) {
    viewMode = next;
    modeStore.remember(repoPath, filePath, next);
    if (fromUser) {
      modeStore.clearIfMatches(repoPath, filePath);
    }
  }

  function toggleInspector() {
    showInspector = !showInspector;
  }

  function toggleSplitDirection() {
    const next: PreviewSplitDirection =
      preferredSplitDirection === "horizontal" ? "vertical" : "horizontal";
    preferredSplitDirection = next;
    onSplitDirectionChange?.(next);
  }

  // Apply one-shot mode overrides (right-click "Open as Preview" / "Open Code & Preview" /
  // "Open in editor") non-destructively via nonce tracking so concurrently mounted hosts
  // never steal a right-click request from one another.
  $effect(() => {
    const store = modeStore;
    const repo = repoPath;
    const file = filePath;
    return store.request.subscribe((req) => {
      if (!req) return;
      untrack(() => {
        const matched = store.match(req, repo, file);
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
      modeStore.remember(repo, file, choice.mode);
      lastHandledRevealSeq =
        choice.explicit && choice.mode === "preview" ? (revealTarget?.seq ?? 0) : 0;
      onFileChange?.();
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
        modeStore.clearIfMatches(repoPath, file);
        setMode("code", false);
      }
    });
  });

  // Debounce live updates while typing in Split mode; update immediately on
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
      const rect =
        entries.find((entry) => entry.target === el)?.contentRect ?? entries[0]?.contentRect;
      if (rect) sync(rect.width, rect.height);
    });
  });

  $effect(() => {
    const root = viewerRootEl;
    const handler = onRootKeydown;
    if (!root || !handler) return;
    const onKeydown = (event: KeyboardEvent) => {
      handler(event, viewMode);
    };
    root.addEventListener("keydown", onKeydown);
    return () => root.removeEventListener("keydown", onKeydown);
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
      : cq.modeInlineBtn,
  );
  const modeLabelClass = $derived(layout.toolbar === "stacked" ? cq.modeStackedLabel : "");

  $effect(() => {
    const notify = onChromeLayoutChange;
    if (!notify) return;
    void showInspector;
    void hasPendingPausedEdit;
    void layout.toolbar;
    void effectiveSplitDirection;
    void splitRatio;
    void splitVerticalRatio;
    untrack(notify);
  });

  function refreshPreview() {
    previewedContent = rawContent;
    onRefresh?.();
    refreshNonce += 1;
  }

  function toggleLiveUpdates() {
    liveAutoUpdate = !liveAutoUpdate;
    if (liveAutoUpdate && previewedContent !== rawContent) {
      previewedContent = rawContent;
    }
  }

  function clearCopiedSource() {
    if (copiedTimer) {
      clearTimeout(copiedTimer);
      copiedTimer = null;
    }
    copiedSource = false;
  }

  async function handleCopySource() {
    if (!(await copyText(rawContent))) {
      repoStore.setError("Couldn't copy to clipboard");
      return;
    }
    onCopiedSource?.();
    copiedSource = true;
    if (copiedTimer) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      copiedSource = false;
    }, 1800);
  }

  async function openExternally() {
    const repo = repoPath;
    if (!repo) return;
    try {
      await openInDefaultApp(repo, filePath);
    } catch (err) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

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
      if (copiedTimer) clearTimeout(copiedTimer);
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

  const rootDataAttrs = $derived(
    prefix === "html"
      ? { "data-html-viewer-layout": layout.mode }
      : { "data-svg-viewer-layout": layout.mode },
  );
  const toolbarDataAttrs = $derived(
    prefix === "html" ? { "data-html-toolbar": "" } : { "data-svg-toolbar": "" },
  );
  const modeGroupDataAttrs = $derived(
    prefix === "html" ? { "data-html-modes": layout.toolbar } : { "data-svg-modes": layout.toolbar },
  );
  const modeRowDataAttrs = $derived(
    prefix === "html" ? { "data-html-mode-row": "" } : { "data-svg-mode-row": "" },
  );
  const previewPaneDataAttrs = $derived(
    prefix === "html" ? { "data-html-preview-pane": "" } : { "data-svg-preview-pane": "" },
  );
  const splitDataAttrs = $derived(
    prefix === "html"
      ? { "data-html-split": effectiveSplitDirection }
      : { "data-svg-split": effectiveSplitDirection },
  );
  const splitCodeDataAttrs = $derived(
    prefix === "html" ? { "data-html-split-code": "" } : { "data-svg-split-code": "" },
  );
  const splitPreviewDataAttrs = $derived(
    prefix === "html" ? { "data-html-split-preview": "" } : { "data-svg-split-preview": "" },
  );

  const toolbarCtx = $derived<MarkupShellToolbarContext>({
    viewMode,
    liveAutoUpdate,
    showInspector,
    toggleInspector,
  });

  const rightActionsCtx: MarkupShellRightActionsContext = {
    clearCopiedSource,
  };

  const previewCtx = $derived<MarkupShellPreviewContext>({
    viewMode,
    effectiveSplitDirection,
    layout,
    isDraggingSplit,
    hasPendingPausedEdit,
    viewportWidth,
    viewportHeight,
    splitRatio,
    splitVerticalRatio,
    showInspector,
    setMode,
    toggleInspector,
    refreshPreview,
    toggleLiveUpdates,
    openExternally,
  });
</script>

{#snippet modeSwitch()}
  <div
    class="gp-segmented"
    role="group"
    aria-label={`${labels.formatName} view mode`}
    {...modeGroupDataAttrs}
  >
    <button
      type="button"
      onclick={() => setMode("preview")}
      aria-pressed={viewMode === "preview"}
      aria-label="Preview"
      class={modeButtonClass}
      data-active={viewMode === "preview"}
      data-testid={`${prefix}-mode-preview`}
      title={labels.previewTitle}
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
      title={effectiveSplitDirection === "vertical"
        ? labels.splitVerticalTitle
        : labels.splitHorizontalTitle}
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
      title={labels.codeTitle}
    >
      <Code size={12} />
      <span class={modeLabelClass}>Code</span>
    </button>
  </div>
{/snippet}

{#snippet previewPane()}
  <div
    class="flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden bg-background relative"
    {...previewPaneDataAttrs}
  >
    {@render previewControls(previewCtx)}

    {#if hasPendingPausedEdit}
      <div
        class="shrink-0 mx-2.5 mb-1.5 gp-notice text-meta flex items-center justify-between gap-2"
        data-tone="warn"
        role="status"
        data-testid={`${prefix}-paused-banner`}
      >
        <span>Live preview is paused — edits are not yet reflected.</span>
        <div class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="gp-btn text-micro"
            data-size="sm"
            data-testid={`${prefix}-paused-refresh`}
            onclick={refreshPreview}
          >
            Refresh now
          </button>
          <button
            type="button"
            class="gp-btn text-micro"
            data-variant="primary"
            data-size="sm"
            data-testid={`${prefix}-paused-resume`}
            onclick={toggleLiveUpdates}
          >
            Resume live
          </button>
        </div>
      </div>
    {/if}

    {@render previewStage(previewCtx)}
  </div>
{/snippet}

<div
  bind:this={viewerRootEl}
  use:fileSearchControl={previewSearchController}
  class="{cq.root} flex-1 flex flex-col h-full w-full bg-background font-sans text-xs min-h-0 min-w-0 overflow-hidden select-text relative"
  {...rootDataAttrs}
  data-testid={`${prefix}-preview-viewer`}
>
  <!-- Top Toolbar (sits on page ground, matches MarkDevViewer) -->
  <div class="relative shrink-0 select-none" data-tip-place="above" data-markup-toolbar {...toolbarDataAttrs}>
    <div bind:this={toolbarEl} class="gp-header-scroll">
      <div class="flex items-center justify-between {cq.toolbarRow} py-1.5 min-w-max w-full">
        <!-- Left: Format Brand, Document Title & Inspector Toggle -->
        <div class="flex items-center {cq.leftGroup} shrink-0">
          {@render leftToolbar(toolbarCtx)}
        </div>

        <!-- Center: Mode Switcher when wide enough -->
        {#if layout.toolbar === "inline"}
          {@render modeSwitch()}
        {/if}

        <!-- Right: Split Orientation, Live Toggle, Refresh, Copy, Format Actions & Open Externally -->
        <div class="flex items-center {cq.rightGroup} shrink-0">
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
              aria-label={labels.refreshAriaLabel}
              title={labels.refreshTitle}
              data-testid={`${prefix}-refresh-btn`}
              class="gp-icon-btn"
              data-size="sm"
            >
              <RotateCw size={12} class={isRefreshing ? "animate-spin" : ""} />
            </button>
          {/if}

          <button
            type="button"
            onclick={handleCopySource}
            aria-label={labels.copyAriaLabel}
            title={labels.copyTitle}
            data-testid={`${prefix}-copy-btn`}
            class="gp-btn text-meta"
            data-size="sm"
          >
            {#if copiedSource}
              <Check size={11} class="text-ok" />
              <span class="{cq.copyLabel} text-ok font-semibold">Copied</span>
            {:else}
              <Copy size={11} />
              <span class={cq.copyLabel}>Copy</span>
            {/if}
          </button>

          {#if extraRightActions}
            {@render extraRightActions(rightActionsCtx)}
          {/if}

          {#if !readOnly}
            <button
              type="button"
              onclick={openExternally}
              aria-label={labels.openExternalAriaLabel}
              title={labels.openExternalTitle}
              data-testid={labels.openExternalTestId}
              class="gp-btn text-meta"
              data-variant="primary"
              data-size="sm"
            >
              <ExternalLink size={11} />
              <span class={cq.openExternalLabel}>{labels.openExternalLabel}</span>
            </button>
          {/if}
        </div>
      </div>
    </div>
    <ScrollCue target={toolbarEl} axis="x" />
    {#if layout.toolbar === "stacked"}
      <div class="grid px-2 pb-1.5" data-markup-mode-row {...modeRowDataAttrs}>
        {@render modeSwitch()}
      </div>
    {/if}
  </div>

  <!-- Collapsible Document & Safety Inspector -->
  {#if showInspector}
    <div
      class="shrink-0 mx-2.5 mb-2 gp-card p-2.5 text-meta space-y-1.5 select-text"
      data-testid={`${prefix}-inspector-panel`}
    >
      {@render inspectorBody()}
    </div>
  {/if}

  <!-- Main Workspace -->
  <div
    bind:this={viewportEl}
    class="flex-1 flex flex-row min-h-0 min-w-0 overflow-hidden relative"
  >
    {#if viewMode === "preview"}
      {@render previewPane()}
    {:else if viewMode === "code"}
      <div class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] flex-1 min-h-0 min-w-0 overflow-hidden">
        <CodeViewer
          {filePath}
          content={resolvedSourceContent}
          eol={blob.eol ?? null}
          invalidUtf8Bytes={blob.invalid_utf8_bytes ?? 0}
          diskBase={blob.disk_base ?? null}
          readOnly={effectiveCodeReadOnly}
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
      <!-- Split View: Side-by-side or stacked with draggable split sash -->
      <div
        bind:this={splitHostEl}
        class="flex-1 flex {effectiveSplitDirection === 'vertical'
          ? 'flex-col overflow-hidden'
          : 'flex-row overflow-hidden'} min-h-0 min-w-0"
        {...splitDataAttrs}
      >
        <div
          class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] overflow-hidden {effectiveSplitDirection === 'vertical'
            ? 'w-full min-w-0 min-h-0 shrink-0'
            : 'h-full min-h-0 min-w-0 shrink-0'}"
          style={effectiveSplitDirection === "horizontal"
            ? `width: ${splitRatio}%;`
            : `height: ${splitVerticalRatio}%;`}
          {...splitCodeDataAttrs}
        >
          <CodeViewer
            {filePath}
            content={resolvedSourceContent}
            eol={blob.eol ?? null}
            invalidUtf8Bytes={blob.invalid_utf8_bytes ?? 0}
            diskBase={blob.disk_base ?? null}
            readOnly={effectiveCodeReadOnly}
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
            aria-label={`Resize ${labels.formatName} code and preview panes (double-click to reset)`}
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
            aria-label={`Resize ${labels.formatName} code and preview panes vertically (double-click to reset)`}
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
          {...splitPreviewDataAttrs}
        >
          {@render previewPane()}
        </div>
      </div>
    {/if}
  </div>
</div>
