<script lang="ts">
  import { untrack } from "svelte";
  import {
    Code,
    ExternalLink,
    Copy,
    Check,
    Monitor,
    Tablet,
    Smartphone,
    Maximize2,
    Minimize2,
    Sun,
    Moon,
    Grid3x3,
    Info,
    Shield,
    Globe,
    RotateCcw,
    AlertTriangle,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { getFolderFileBlob, isExplorerBrowseFolder } from "../../files/explorerFolder";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { openInDefaultApp } from "../../desktop/openInShell";
  import { copyText } from "../../desktop/clipboard";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import type { FileBlob, LineEnding } from "../../files/types";
  import {
    HTML_VIEWPORT_PRESETS,
    HTML_ZOOM_MAX,
    HTML_ZOOM_MIN,
    HTML_ZOOM_STEP,
    htmlPreviewModeStore,
    inlineLocalHtmlAssets,
    MAX_HTML_PREVIEW_BYTES,
    prepareHtmlPreviewDocument,
    type HtmlCanvasSurface,
    type HtmlViewportPreset,
    type InlinedAssetResult,
    type PreparedHtmlDocument,
  } from "../../files/htmlPreview";
  import ScrollCue from "../ScrollCue.svelte";
  import SplitPreviewShell, { type SplitPreviewShellContext } from "./SplitPreviewShell.svelte";

  let {
    filePath,
    blob,
    repoPathOverride = null,
    readOnly = false,
    folderMode = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    onSendSelectionToAgent,
  }: {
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
    folderMode?: boolean;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    onSendSelectionToAgent?: (reference: string) => void;
  } = $props();

  const repoPath = $derived(repoPathOverride ?? $currentRepoPath);
  const sourceContent = $derived(blob.text || "");
  const rawContent = $derived(draftContent ?? sourceContent);

  const EMPTY_ASSETS: InlinedAssetResult = {
    stylesheets: {},
    images: {},
    inlinedStylesheetCount: 0,
    inlinedImageCount: 0,
    missingAssets: [],
    skippedCapCount: 0,
  };

  let viewportPreset = $state<HtmlViewportPreset>("responsive");
  let landscape = $state(false);
  let zoom = $state(100);
  let canvasSurface = $state<HtmlCanvasSurface>("light");
  let showInspector = $state(false);
  let copiedSource = $state(false);
  let refreshNonce = $state(0);
  let isRefreshing = $state(false);

  let subBar: HTMLDivElement | undefined = $state();
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;

  let previewedContent = $state(untrack(() => rawContent));
  let inlinedAssets = $state<InlinedAssetResult>(EMPTY_ASSETS);
  let lastAssetKey = "";
  let assetGuard: AsyncGuard | null = null;

  // Key the sandboxed `<iframe>` by file identity + `refreshNonce` so clicking
  // Refresh (or switching between two files with identical HTML) always mounts
  // a fresh document context, resetting scroll, form inputs, `<details>`, and
  // `#fragment` state even when `prepared.srcdoc` is unchanged.
  const iframeKey = $derived(`${repoPath ?? ""}\0${filePath}\0${refreshNonce}`);

  // Prepare the sanitized `srcdoc` reactively from `previewedContent`, canvas, and inlined assets.
  const prepared = $derived<PreparedHtmlDocument>(
    prepareHtmlPreviewDocument(previewedContent, {
      canvas: canvasSurface,
      inlinedStylesheets: inlinedAssets.stylesheets,
      inlinedImages: inlinedAssets.images,
    }),
  );

  // Include `blob.disk_base` so saves and disk reloads (e.g. Follow Agent)
  // re-read local CSS & images automatically without re-fetching per keystroke.
  const assetSignature = $derived(
    `${repoPath ?? ""}\0${filePath}\0${folderMode ? "1" : "0"}\0${blob.disk_base ?? ""}\0${refreshNonce}\0${prepared.stats.localStylesheetRefs.join("|")}\0${prepared.stats.localImageRefs.join("|")}`,
  );

  // Resolve repo-local CSS and images only when their reference set, file, disk revision, or Refresh changes.
  $effect(() => {
    const sig = assetSignature;
    const repo = repoPath;
    const file = filePath;
    const html = previewedContent;
    const useFolderBlob = folderMode;
    const hasLocalRefs =
      prepared.stats.localStylesheetRefs.length > 0 || prepared.stats.localImageRefs.length > 0;
    if (!hasLocalRefs || !repo || !file || prepared.tooLarge) {
      assetGuard?.cancel();
      if (lastAssetKey !== sig) {
        lastAssetKey = sig;
        inlinedAssets = EMPTY_ASSETS;
      }
      isRefreshing = false;
      return;
    }
    if (sig === lastAssetKey) return;
    lastAssetKey = sig;
    assetGuard?.cancel();
    const guard = createAsyncGuard();
    assetGuard = guard;
    isRefreshing = true;
    void inlineLocalHtmlAssets(
      html,
      { repoPath: repo, filePath: file },
      async (r, p) => {
        try {
          if (useFolderBlob || isExplorerBrowseFolder(r)) {
            return await getFolderFileBlob(r, p, false);
          }
          return await invoke<FileBlob>("cmd_get_file_blob", {
            repoPath: r,
            filePath: p,
            commitId: null,
            withDigest: false,
          });
        } catch {
          return null;
        }
      },
    ).then((result) => {
      if (!guard.isLive()) return;
      inlinedAssets = result;
      isRefreshing = false;
    });
    return () => guard.cancel();
  });

  $effect(() => {
    return () => {
      assetGuard?.cancel();
      if (copiedTimer) clearTimeout(copiedTimer);
    };
  });

  const activePresetSpec = $derived(
    HTML_VIEWPORT_PRESETS.find((preset) => preset.id === viewportPreset) ?? HTML_VIEWPORT_PRESETS[0],
  );
  const frameDimensions = $derived.by(() => {
    const w = activePresetSpec.width;
    const h = activePresetSpec.height;
    if (w === null || h === null) return null;
    return landscape ? { width: h, height: w } : { width: w, height: h };
  });

  const totalInlinedImages = $derived(
    Math.max(prepared.inlinedImageCount, inlinedAssets.inlinedImageCount),
  );

  const sandboxNoticeCount = $derived(
    prepared.stats.scriptCount +
      prepared.stats.externalStylesheetCount +
      inlinedAssets.missingAssets.length +
      inlinedAssets.skippedCapCount,
  );

  function computeAvailablePreviewWidth(shell: SplitPreviewShellContext): number {
    if (shell.viewportWidth <= 0) return 0;
    if (shell.viewMode === "split" && shell.effectiveSplitDirection === "horizontal") {
      return Math.max(0, Math.round(shell.viewportWidth * ((100 - shell.splitRatio) / 100)) - 40);
    }
    return Math.max(0, shell.viewportWidth - 40);
  }

  function computeAvailablePreviewHeight(shell: SplitPreviewShellContext): number {
    if (shell.viewportHeight <= 0) return 0;
    const bodyHeight =
      shell.viewMode === "split" && shell.effectiveSplitDirection === "vertical"
        ? Math.round(shell.viewportHeight * ((100 - shell.splitVerticalRatio) / 100))
        : shell.viewportHeight;
    return Math.max(240, bodyHeight - 96);
  }

  function fitPresetToPane(availablePreviewWidth: number) {
    if (!frameDimensions || availablePreviewWidth <= 0) {
      zoom = 100;
      return;
    }
    const fitPct = Math.floor((availablePreviewWidth / frameDimensions.width) * 100);
    zoom = Math.max(HTML_ZOOM_MIN, Math.min(100, fitPct));
  }

  function handleFileSwitch() {
    inlinedAssets = EMPTY_ASSETS;
    lastAssetKey = "";
  }

  function handleRefresh() {
    lastAssetKey = "";
    refreshNonce += 1;
  }

  function stepZoom(delta: number) {
    zoom = Math.max(HTML_ZOOM_MIN, Math.min(HTML_ZOOM_MAX, zoom + delta));
  }

  async function handleCopySource() {
    if (!(await copyText(rawContent))) {
      repoStore.setError("Couldn't copy to clipboard");
      return;
    }
    copiedSource = true;
    if (copiedTimer) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      copiedSource = false;
    }, 1800);
  }

  async function openInBrowser() {
    const repo = repoPath;
    if (!repo) return;
    try {
      await openInDefaultApp(repo, filePath);
    } catch (err) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

  function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }
</script>

<SplitPreviewShell
  prefix="html"
  formatLabel="HTML"
  previewTitle="Live HTML preview"
  splitVerticalTitle="Split view: HTML code above live preview"
  splitHorizontalTitle="Split view: HTML code and live preview side by side"
  codeTitle="HTML source editor with line numbers and find"
  refreshAriaLabel="Refresh HTML preview and local assets"
  refreshTitle="Refresh preview and re-read local CSS & images from disk"
  {isRefreshing}
  {filePath}
  {repoPath}
  {sourceContent}
  {rawContent}
  eol={blob.eol ?? null}
  invalidUtf8Bytes={blob.invalid_utf8_bytes ?? 0}
  diskBase={blob.disk_base ?? null}
  {readOnly}
  {draftContent}
  {dirty}
  {onSave}
  {onDraftChange}
  {onRequestDiscard}
  {revealTarget}
  {onSendSelectionToAgent}
  modeStore={htmlPreviewModeStore}
  onFileSwitch={handleFileSwitch}
  onRefresh={handleRefresh}
  bind:previewedContent
>
  {#snippet toolbarLeft(shell)}
    <!-- Left: HTML Live Brand, Document Title & Inspector Toggle -->
    <div class="flex items-center gap-1.5 @md/htmlview:gap-2 shrink-0">
      <div class="hidden @3xs/htmlview:flex items-center gap-1.5 py-0.5 px-2 rounded-full bg-surface border border-edge shadow-xs">
        <Globe size={13} class="text-accent shrink-0" />
        <span class="hidden @2xl/htmlview:inline font-semibold text-textPrimary text-meta">HTML Preview</span>
        <span class="hidden @3xl/htmlview:inline-flex gp-chip font-mono" data-tone="accent" data-kind="count">.HTML</span>
        {#if shell.viewMode !== "code"}
          <span
            class="w-1.5 h-1.5 rounded-full shrink-0 {shell.liveAutoUpdate ? 'bg-ok' : 'bg-warn'}"
            title={shell.liveAutoUpdate ? "Live auto-update active" : "Live auto-update paused"}
            aria-hidden="true"
          ></span>
        {/if}
      </div>

      {#if prepared.stats.title}
        <span
          class="hidden @4xl/htmlview:inline text-meta text-textMuted max-w-44 truncate"
          title={`Document title: ${prepared.stats.title}`}
        >{prepared.stats.title}</span>
      {/if}

      <button
        type="button"
        onclick={() => (showInspector = !showInspector)}
        aria-pressed={showInspector}
        aria-label="{showInspector ? 'Hide' : 'Show'} HTML document inspector"
        title="Inspect document metadata, inlined local assets, and sandbox status"
        data-testid="html-inspector-toggle"
        class="gp-btn text-meta {showInspector
          ? 'border-accent/65 bg-accent/15 text-accent font-semibold'
          : sandboxNoticeCount > 0
            ? 'text-warn'
            : ''}"
        data-size="sm"
      >
        <Info size={12} />
        <span class="hidden @xl/htmlview:inline">Details</span>
        {#if sandboxNoticeCount > 0}
          <span class="text-micro font-mono tabular-nums">({sandboxNoticeCount})</span>
        {/if}
      </button>
    </div>
  {/snippet}

  {#snippet toolbarRight()}
    <button
      type="button"
      onclick={handleCopySource}
      aria-label="Copy HTML source"
      title="Copy raw HTML source"
      class="gp-btn text-meta"
      data-size="sm"
    >
      {#if copiedSource}
        <Check size={11} class="text-ok" />
        <span class="hidden @xl/htmlview:inline text-ok font-semibold">Copied</span>
      {:else}
        <Copy size={11} />
        <span class="hidden @xl/htmlview:inline">Copy</span>
      {/if}
    </button>

    {#if !readOnly}
      <button
        type="button"
        onclick={openInBrowser}
        aria-label="Open in browser"
        title="Open HTML file in your default web browser"
        data-testid="html-open-browser"
        class="gp-btn text-meta"
        data-variant="primary"
        data-size="sm"
      >
        <ExternalLink size={11} />
        <span class="hidden @3xl/htmlview:inline">Open in browser</span>
      </button>
    {/if}
  {/snippet}

  {#snippet inspector()}
    <!-- Collapsible Document & Sandbox Inspector -->
    {#if showInspector}
      <div
        class="shrink-0 mx-2.5 mb-2 gp-card p-2.5 text-meta space-y-1.5 select-text"
        data-testid="html-inspector-panel"
      >
        <div class="flex flex-wrap items-center gap-2">
          <span class="gp-chip font-mono" data-tone="neutral">{formatBytes(prepared.stats.byteCount)}</span>
          <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.lineCount} lines</span>
          {#if prepared.stats.hasDoctype}
            <span class="gp-chip font-mono" data-tone="ok">DOCTYPE</span>
          {/if}
          {#if prepared.inlinedStylesheetCount > 0}
            <span class="gp-chip font-mono" data-tone="accent">{prepared.inlinedStylesheetCount} local CSS inlined</span>
          {/if}
          {#if totalInlinedImages > 0}
            <span class="gp-chip font-mono" data-tone="accent">{totalInlinedImages} local {totalInlinedImages === 1 ? "image" : "images"} inlined</span>
          {/if}
          {#if prepared.stats.inlineStyleCount > 0}
            <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.inlineStyleCount} inline style {prepared.stats.inlineStyleCount === 1 ? "block" : "blocks"}</span>
          {/if}
        </div>

        {#if prepared.stats.scriptCount > 0}
          <p class="text-micro text-warn flex items-center gap-1.5">
            <Shield size={11} class="shrink-0" />
            <span>
              {prepared.stats.scriptCount} {prepared.stats.scriptCount === 1 ? "script" : "scripts"} disabled in the sandboxed preview for security.
              Use <strong>Open in browser</strong> to run interactive JavaScript.
            </span>
          </p>
        {/if}

        {#if prepared.stats.externalStylesheetCount > 0}
          <p class="text-micro text-textMuted">
            {prepared.stats.externalStylesheetCount} external stylesheet {prepared.stats.externalStylesheetCount === 1 ? "link is" : "links are"} blocked in offline sandboxed preview.
          </p>
        {/if}

        {#if inlinedAssets.missingAssets.length > 0}
          <p class="text-micro text-warn">
            Couldn't inline {inlinedAssets.missingAssets.length} local {inlinedAssets.missingAssets.length === 1 ? "asset" : "assets"}:
            <span class="font-mono">{inlinedAssets.missingAssets.slice(0, 4).join(", ")}{inlinedAssets.missingAssets.length > 4 ? "…" : ""}</span>
          </p>
        {/if}

        {#if inlinedAssets.skippedCapCount > 0}
          <p class="text-micro text-textMuted">
            {inlinedAssets.skippedCapCount} additional local {inlinedAssets.skippedCapCount === 1 ? "asset exceeded" : "assets exceeded"} the inline preview cap.
          </p>
        {/if}
      </div>
    {/if}
  {/snippet}

  {#snippet previewPane(shell)}
    {@const availablePreviewWidth = computeAvailablePreviewWidth(shell)}
    {@const availablePreviewHeight = computeAvailablePreviewHeight(shell)}
    <div
      class="flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden bg-background relative"
      data-html-preview-pane
    >
      <!-- Compact Preview Controls Bar (viewport, zoom, canvas surface) -->
      <div class="relative shrink-0 select-none" data-tip-place="above" data-html-controls-bar>
        <div bind:this={subBar} class="gp-header-scroll">
          <div class="flex items-center justify-between gap-2 px-2.5 py-1 min-w-max w-full">
            <!-- Responsive Device Presets -->
            <div class="flex items-center gap-1" role="group" aria-label="Preview viewport size">
              {#each HTML_VIEWPORT_PRESETS as preset (preset.id)}
                <button
                  type="button"
                  onclick={() => {
                    viewportPreset = preset.id;
                    if (preset.id === "responsive") landscape = false;
                  }}
                  aria-pressed={viewportPreset === preset.id}
                  aria-label={`${preset.label} viewport${preset.width ? ` (${preset.width}px)` : ""}`}
                  title={preset.width ? `${preset.label} (${preset.width} × ${preset.height})` : "Fit available pane width"}
                  data-testid={`html-viewport-${preset.id}`}
                  class="gp-btn px-1.5! py-0.5! text-micro flex items-center gap-1 {viewportPreset === preset.id
                    ? 'border-accent/65 bg-accent/15 text-accent font-medium'
                    : ''}"
                  data-size="sm"
                >
                  {#if preset.id === "responsive"}
                    <Maximize2 size={11} />
                  {:else if preset.id === "desktop"}
                    <Monitor size={11} />
                  {:else if preset.id === "tablet"}
                    <Tablet size={11} />
                  {:else}
                    <Smartphone size={11} />
                  {/if}
                  <span>{preset.label}</span>
                </button>
              {/each}

              {#if frameDimensions}
                <button
                  type="button"
                  onclick={() => (landscape = !landscape)}
                  aria-pressed={landscape}
                  aria-label="Rotate device orientation"
                  title={landscape ? "Switch to portrait orientation" : "Switch to landscape orientation"}
                  data-testid="html-viewport-rotate"
                  class="gp-icon-btn {landscape ? 'text-accent bg-accent/15' : ''}"
                  data-size="sm"
                >
                  <RotateCcw size={11} />
                </button>
                {#if availablePreviewWidth > 0 && frameDimensions.width > availablePreviewWidth}
                  <button
                    type="button"
                    onclick={() => fitPresetToPane(availablePreviewWidth)}
                    aria-label="Scale device frame to fit pane width"
                    title="Scale device frame to fit this pane"
                    data-testid="html-viewport-fit-scale"
                    class="gp-icon-btn"
                    data-size="sm"
                  >
                    <Minimize2 size={11} />
                  </button>
                {/if}
              {/if}
            </div>

            <!-- Right: Zoom, Surface, Sandbox Badge -->
            <div class="flex items-center gap-1.5 shrink-0">
              <div class="flex items-center rounded-full border border-edge bg-surface px-1 gap-0.5" role="group" aria-label="Preview zoom">
                <button
                  type="button"
                  onclick={() => stepZoom(-HTML_ZOOM_STEP)}
                  disabled={zoom <= HTML_ZOOM_MIN}
                  aria-label="Zoom out preview"
                  title="Zoom out"
                  data-testid="html-zoom-out"
                  class="gp-icon-btn text-xs"
                  data-size="sm"
                >−</button>
                <button
                  type="button"
                  onclick={() => (zoom = 100)}
                  aria-label="Reset preview zoom to 100%"
                  title="Reset zoom to 100%"
                  data-testid="html-zoom-reset"
                  class="text-micro font-mono text-textMuted hover:text-textPrimary min-w-9 text-center tabular-nums"
                >{zoom}%</button>
                <button
                  type="button"
                  onclick={() => stepZoom(HTML_ZOOM_STEP)}
                  disabled={zoom >= HTML_ZOOM_MAX}
                  aria-label="Zoom in preview"
                  title="Zoom in"
                  data-testid="html-zoom-in"
                  class="gp-icon-btn text-xs"
                  data-size="sm"
                >+</button>
              </div>

              <div class="flex items-center rounded-full border border-edge bg-surface p-0.5 gap-0.5" role="group" aria-label="Preview canvas surface">
                <button
                  type="button"
                  onclick={() => (canvasSurface = "light")}
                  aria-pressed={canvasSurface === "light"}
                  aria-label="Light preview canvas"
                  title="Light paper canvas"
                  data-testid="html-canvas-light"
                  class="gp-icon-btn {canvasSurface === 'light' ? 'text-accent bg-accent/15' : ''}"
                  data-size="sm"
                >
                  <Sun size={11} />
                </button>
                <button
                  type="button"
                  onclick={() => (canvasSurface = "dark")}
                  aria-pressed={canvasSurface === "dark"}
                  aria-label="Dark preview canvas"
                  title="Dark preview canvas"
                  data-testid="html-canvas-dark"
                  class="gp-icon-btn {canvasSurface === 'dark' ? 'text-accent bg-accent/15' : ''}"
                  data-size="sm"
                >
                  <Moon size={11} />
                </button>
                <button
                  type="button"
                  onclick={() => (canvasSurface = "grid")}
                  aria-pressed={canvasSurface === "grid"}
                  aria-label="Transparency grid canvas"
                  title="Transparency grid canvas"
                  data-testid="html-canvas-grid"
                  class="gp-icon-btn {canvasSurface === 'grid' ? 'text-accent bg-accent/15' : ''}"
                  data-size="sm"
                >
                  <Grid3x3 size={11} />
                </button>
              </div>

              {#if prepared.stats.scriptCount > 0}
                <button
                  type="button"
                  onclick={() => (showInspector = !showInspector)}
                  class="gp-chip font-mono cursor-pointer"
                  data-tone="warn"
                  data-testid="html-scripts-sandboxed-badge"
                  title="Scripts are disabled in sandboxed preview for safety. Click for details or open in browser."
                >
                  <Shield size={10} />
                  <span>{prepared.stats.scriptCount} {prepared.stats.scriptCount === 1 ? "script" : "scripts"} off</span>
                </button>
              {/if}
            </div>
          </div>
        </div>
        <ScrollCue target={subBar} axis="x" />
      </div>

      {#if shell.hasPendingPausedEdit}
        <div class="shrink-0 mx-2.5 mb-1.5 gp-notice text-meta flex items-center justify-between gap-2" data-tone="warn" role="status" data-testid="html-paused-banner">
          <span>Live preview is paused — edits are not yet reflected.</span>
          <div class="flex items-center gap-1 shrink-0">
            <button type="button" class="gp-btn text-micro" data-size="sm" data-testid="html-paused-refresh" onclick={shell.refreshPreview}>
              Refresh now
            </button>
            <button type="button" class="gp-btn text-micro" data-variant="primary" data-size="sm" data-testid="html-paused-resume" onclick={shell.toggleLiveUpdates}>
              Resume live
            </button>
          </div>
        </div>
      {/if}

      <!-- Preview Stage -->
      {#if prepared.tooLarge}
        <div class="flex-1 min-h-0 flex flex-col items-center justify-center p-6 text-center gap-3">
          <AlertTriangle size={24} class="text-warn" />
          <div class="space-y-1 max-w-md">
            <p class="text-sm font-semibold text-textPrimary">This HTML file is too large for inline live preview</p>
            <p class="text-meta text-textMuted">
              File size is {formatBytes(prepared.stats.byteCount)} (limit {formatBytes(MAX_HTML_PREVIEW_BYTES)}).
              Inspect it in Code view or open it in your browser.
            </p>
          </div>
          <div class="flex items-center gap-2">
            <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => shell.setMode("code")}>
              <Code size={12} />
              <span>Open Code</span>
            </button>
            {#if !readOnly}
              <button type="button" class="gp-btn text-meta" data-variant="primary" data-size="sm" onclick={openInBrowser}>
                <ExternalLink size={12} />
                <span>Open in browser</span>
              </button>
            {/if}
          </div>
        </div>
      {:else if !frameDimensions && zoom === 100}
        <!-- Full-bleed Responsive Fit Stage -->
        <div
          class="flex-1 min-h-0 min-w-0 p-2 overflow-hidden flex flex-col"
          data-html-stage="responsive"
        >
          <div
            class="flex-1 min-h-0 min-w-0 rounded-xl border border-edgeStrong shadow-card overflow-hidden {canvasSurface === 'grid'
              ? 'html-grid-surface'
              : ''}"
            data-html-canvas={canvasSurface}
          >
            {#key iframeKey}
              <iframe
                title={`HTML preview of ${filePath}`}
                srcdoc={prepared.srcdoc}
                sandbox="allow-forms"
                referrerpolicy="no-referrer"
                data-testid="html-preview-iframe"
                class="w-full h-full border-0 block html-preview-frame {shell.isDraggingSplit ? 'pointer-events-none' : ''}"
                data-canvas={canvasSurface}
              ></iframe>
            {/key}
          </div>
        </div>
      {:else}
        <!-- Framed / Zoomed Viewport Stage: `mx-auto` on the card (not `items-center` on
             the scroll container) centers when it fits and keeps `scrollLeft = 0` at the
             card's left edge when a wide preset overflows a narrow pane. -->
        {@const targetW = frameDimensions ? frameDimensions.width : (availablePreviewWidth > 0 ? availablePreviewWidth : 960)}
        {@const targetH = frameDimensions ? frameDimensions.height : (availablePreviewHeight > 0 ? availablePreviewHeight : 640)}
        {@const scale = zoom / 100}
        <div
          class="flex-1 min-h-0 min-w-0 overflow-auto gp-scroll p-4 flex flex-col bg-background/80"
          data-html-stage="framed"
        >
          <div class="mx-auto rounded-xl border border-edgeStrong shadow-card overflow-hidden shrink-0" data-testid="html-device-frame">
            <div class="flex items-center justify-between gap-3 px-3 py-1.5 text-micro font-mono text-textMuted select-none bg-surface">
              <span class="font-medium text-textPrimary">
                {frameDimensions ? `${activePresetSpec.label}${landscape ? " (landscape)" : ""}` : "Responsive"}
              </span>
              <span class="tabular-nums">{targetW} × {targetH} px · {zoom}%</span>
            </div>
            <div
              class="overflow-hidden {canvasSurface === 'grid' ? 'html-grid-surface' : ''}"
              style="width: {Math.round(targetW * scale)}px; height: {Math.round(targetH * scale)}px;"
              data-html-canvas={canvasSurface}
            >
              {#key iframeKey}
                <iframe
                  title={`HTML preview of ${filePath}`}
                  srcdoc={prepared.srcdoc}
                  sandbox="allow-forms"
                  referrerpolicy="no-referrer"
                  data-testid="html-preview-iframe"
                  class="border-0 block origin-top-left html-preview-frame {shell.isDraggingSplit ? 'pointer-events-none' : ''}"
                  data-canvas={canvasSurface}
                  style="width: {targetW}px; height: {targetH}px; transform: scale({scale});"
                ></iframe>
              {/key}
            </div>
          </div>
        </div>
      {/if}
    </div>
  {/snippet}
</SplitPreviewShell>

<style>
  .html-preview-frame[data-canvas="light"] {
    color-scheme: light;
    background-color: Canvas;
  }
  .html-preview-frame[data-canvas="dark"] {
    color-scheme: dark;
    background-color: Canvas;
  }
  .html-preview-frame[data-canvas="grid"] {
    color-scheme: light;
    background-color: transparent;
  }
  .html-grid-surface {
    background-color: Canvas;
    color-scheme: light;
    background-image:
      linear-gradient(45deg, rgb(var(--c-border) / 0.25) 25%, transparent 25%),
      linear-gradient(-45deg, rgb(var(--c-border) / 0.25) 25%, transparent 25%),
      linear-gradient(45deg, transparent 75%, rgb(var(--c-border) / 0.25) 75%),
      linear-gradient(-45deg, transparent 75%, rgb(var(--c-border) / 0.25) 75%);
    background-size: 16px 16px;
    background-position:
      0 0,
      0 8px,
      8px -8px,
      -8px 0;
  }
</style>
